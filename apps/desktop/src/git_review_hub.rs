//! B9 中继客户端：桌面端作为 WebSocket 客户端连到公网中继（`server/review-hub/`），
//! 让不在同一局域网的同事也能共享同一仓库的评论，并让浏览器访客经中继访问 Web 审查端。
//!
//! 协议（JSON 文本帧，`review-hub/server.mjs` 是对端实现）：
//! - 连接：`wss://HOST/hub?token=TEAM&role=desktop`，令牌由中继校验（不合法直接关闭）。
//! - `hello`（本端 → 中继）：`{ t:'hello', role:'desktop', protocol, instanceId, name,
//!   repositories:[{identity, identities, name}] }`；中继回 `peers`，成员变化时再推 `peers`。
//! - `req` / `res`：HTTP 语义的中继。桌面 A 把对桌面 B 的同步请求
//!   （`GET /branchline/review/v1/info`、`POST .../repos/{identity}`）包成
//!   `req{ id, to, method, path, query, headers:[[k,v]], body(base64) }` 发给中继，中继转给 B，
//!   B 用与局域网端点相同的 `dispatch` 处理并回 `res{ id, status, contentType, body(base64) }`。
//! - 浏览器访客走中继的 HTTP 代理（`POST /review/api?token=TEAM`），中继同样转成 `req` 发给
//!   持有该仓库的桌面端（`from:'web'`）；桌面端标记 `trusted` 跳过本地 token 校验。
//!
//! 线程模型：单条 `hub_loop` 线程持有 socket，250 ms 读超时轮询读 + 外发队列；断线按
//! 2 s → 30 s 指数退避重连；同步请求经 `HubLink::request` 跨线程发出并同步等待响应。

use crate::git_review_web::{percent_encode, ApiRequest, ApiResponse};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{client_tls, Message, WebSocket};

const PROTOCOL: u32 = 1;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_millis(250);
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// 中继上的另一位桌面端（来自 `peers` 消息）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubPeer {
    pub instance_id: String,
    pub name: String,
    pub identities: Vec<String>,
}

/// 中继线程外发队列里的条目。
pub(crate) enum HubOut {
    /// 重新广播 hello（登记仓库变化后）。
    Hello,
    /// 发出中继请求并等待 `reply` 收到响应。
    Request {
        id: u64,
        to: Option<String>,
        request: ApiRequest,
        reply: SyncSender<ApiResponse>,
    },
    Stop,
}

/// 由运行时提供的宿主回调，让中继模块不依赖具体运行时类型（也便于测试注入）。
pub(crate) struct HubHost {
    /// 当前 hello 负载（每次发送时重新生成，携带最新登记仓库）。
    pub hello: Box<dyn Fn() -> Value + Send + Sync>,
    /// 处理中继转来的 HTTP 语义请求（与局域网端点共用 `dispatch`）。
    pub dispatch: Box<dyn Fn(&ApiRequest) -> ApiResponse + Send + Sync>,
    /// 连接建立 / 成员变化后回调（触发全量对账）。
    pub on_connected: Box<dyn Fn() + Send + Sync>,
}

struct HubState {
    connected: bool,
    error: Option<String>,
    next_id: u64,
}

/// 中继连接句柄：运行时持有 `Arc<HubLink>`，各线程通过它发请求 / 读状态。
pub(crate) struct HubLink {
    pub url: String,
    pub token: String,
    out: Sender<HubOut>,
    peers: Mutex<Vec<HubPeer>>,
    pending: Mutex<HashMap<u64, SyncSender<ApiResponse>>>,
    state: Mutex<HubState>,
}

impl HubLink {
    /// 创建句柄与中继线程的接收端（`hub_loop` 消费 `Receiver`）。
    pub fn new(url: &str, token: &str) -> (Arc<Self>, Receiver<HubOut>) {
        let (sender, receiver) = std::sync::mpsc::channel();
        (
            Arc::new(Self {
                url: normalize_hub_url(url),
                token: token.trim().to_string(),
                out: sender,
                peers: Mutex::new(Vec::new()),
                pending: Mutex::new(HashMap::new()),
                state: Mutex::new(HubState {
                    connected: false,
                    error: None,
                    next_id: 1,
                }),
            }),
            receiver,
        )
    }

    pub fn connected(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .connected
    }

    pub fn last_error(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .error
            .clone()
    }

    pub fn peers(&self) -> Vec<HubPeer> {
        self.peers.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 中继托管的 Web 页面基地址：`https://HOST/review/`（令牌与仓库由链接其余部分携带）。
    pub fn web_base(&self) -> Option<String> {
        let (scheme, rest) = self.url.split_once("://")?;
        let scheme = match scheme {
            "wss" => "https",
            "ws" => "http",
            _ => return None,
        };
        let authority = rest.split(['/', '?']).next().unwrap_or(rest);
        Some(format!("{scheme}://{authority}/review/"))
    }

    /// 中继分享链接：`<web_base>?token=TEAM#identity`。
    pub fn web_link(&self, identity: &str) -> Option<String> {
        Some(format!(
            "{}?token={}#{}",
            self.web_base()?,
            percent_encode(&self.token),
            percent_encode(identity)
        ))
    }

    /// 重新广播 hello（仓库登记变化后调用；未连接时忽略，重连首条 hello 会带上最新列表）。
    pub fn announce(&self) {
        let _ = self.out.send(HubOut::Hello);
    }

    /// 通知中继线程退出（运行时停止时调用）。
    pub fn stop(&self) {
        let _ = self.out.send(HubOut::Stop);
    }

    fn next_id(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.next_id += 1;
        state.next_id
    }

    /// 经中继向 `to`（实例 id；None = 由中继按 path/query 选择）发请求并等待响应。
    pub fn request(&self, to: Option<&str>, request: ApiRequest) -> Result<ApiResponse, String> {
        if !self.connected() {
            return Err("中继未连接".to_string());
        }
        let (reply, receiver) = std::sync::mpsc::sync_channel(1);
        let id = self.next_id();
        let sent = self.out.send(HubOut::Request {
            id,
            to: to.map(str::to_string),
            request,
            reply,
        });
        if sent.is_err() {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            return Err("中继线程已退出".to_string());
        }
        match receiver.recv_timeout(REQUEST_TIMEOUT) {
            Ok(response) => Ok(response),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err("中继请求超时".to_string())
            }
        }
    }
}

/// 规范化中继地址：接受 `wss://`/`ws://`（`https://`/`http://` 自动换成对应 ws 协议），
/// 裸域名补成 `wss://域名/hub`，去掉空白与末尾斜杠；无法识别的协议原样返回（由校验拒绝）。
pub(crate) fn normalize_hub_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let (scheme, rest) = match trimmed.split_once("://") {
        Some(("wss", rest)) => ("wss", rest),
        Some(("ws", rest)) => ("ws", rest),
        Some(("https", rest)) => ("wss", rest),
        Some(("http", rest)) => ("ws", rest),
        Some(_) => return trimmed.to_string(),
        None => ("wss", trimmed),
    };
    if rest.contains('/') || rest.contains('?') {
        format!("{scheme}://{rest}")
    } else {
        format!("{scheme}://{rest}/hub")
    }
}

pub(crate) fn validate_hub_url(url: &str) -> Result<(), String> {
    if url.trim().is_empty() {
        return Ok(());
    }
    let normalized = normalize_hub_url(url);
    if normalized.starts_with("wss://") || normalized.starts_with("ws://") {
        Ok(())
    } else {
        Err("中继地址必须以 ws:// 或 wss:// 开头".to_string())
    }
}

/// 连接地址：在 URL 上附加令牌与角色。
fn connection_url(url: &str, token: &str) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!(
        "{url}{separator}token={}&role=desktop",
        percent_encode(token)
    )
}

/// 解析 host/port，带超时的 TCP 连接（tungstenite 的 `connect` 不设超时，断网时会卡很久）。
fn connect_stream(url: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let (scheme, rest) = url.split_once("://").ok_or("中继地址缺少协议")?;
    let authority = rest.split(['/', '?']).next().unwrap_or(rest);
    let (host, port) = split_authority(authority, scheme)?;
    let addresses: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|error| format!("解析中继地址失败：{error}"))?
        .collect();
    let mut last_error = "无可用地址".to_string();
    let mut stream = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(socket) => {
                stream = Some(socket);
                break;
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    let stream = stream.ok_or_else(|| format!("连接中继失败：{last_error}"))?;
    stream.set_nodelay(true).ok();
    let (socket, _response) =
        client_tls(url.to_string(), stream).map_err(|error| format!("中继握手失败：{error}"))?;
    Ok(socket)
}

fn split_authority(authority: &str, scheme: &str) -> Result<(String, u16), String> {
    let default_port = if scheme == "wss" { 443 } else { 80 };
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest.split_once(']').ok_or("IPv6 地址缺少 ]")?;
        let port = port
            .strip_prefix(':')
            .map(|value| value.parse::<u16>())
            .transpose()
            .map_err(|_| "端口无效".to_string())?
            .unwrap_or(default_port);
        return Ok((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => port
            .parse::<u16>()
            .map(|value| (host.to_string(), value))
            .map_err(|_| "端口无效".to_string()),
        None => Ok((authority.to_string(), default_port)),
    }
}

fn set_read_timeout(socket: &WebSocket<MaybeTlsStream<TcpStream>>) {
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => {
            let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        }
        MaybeTlsStream::Rustls(stream) => {
            let _ = stream.get_ref().set_read_timeout(Some(READ_TIMEOUT));
        }
        _ => {}
    }
}

fn encode_response(id: u64, response: &ApiResponse) -> Value {
    json!({
        "t": "res",
        "id": id,
        "status": response.status,
        "contentType": response.content_type,
        "body": BASE64.encode(&response.body),
    })
}

fn string_map(value: Option<&Value>) -> HashMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn decode_request(value: &Value) -> Option<(u64, ApiRequest)> {
    let id = value.get("id")?.as_u64()?;
    let body = match value.get("body").and_then(Value::as_str) {
        Some(text) if !text.is_empty() => BASE64.decode(text).ok()?,
        _ => Vec::new(),
    };
    let headers: Vec<(String, String)> = value
        .get("headers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|pair| {
                    let mut pair = pair.as_array()?.iter();
                    let key = pair.next()?.as_str()?.to_string();
                    let value = pair.next()?.as_str()?.to_string();
                    Some((key, value))
                })
                .collect()
        })
        .unwrap_or_default();
    Some((
        id,
        ApiRequest {
            method: value.get("method")?.as_str()?.to_string(),
            path: value.get("path")?.as_str()?.to_string(),
            query: string_map(value.get("query")),
            headers,
            body,
            trusted: true,
        },
    ))
}

fn decode_response(value: &Value) -> Option<ApiResponse> {
    Some(ApiResponse {
        status: value.get("status")?.as_u64()? as u16,
        content_type: value.get("contentType")?.as_str()?.to_string(),
        body: BASE64.decode(value.get("body")?.as_str()?).ok()?,
    })
}

fn fail_pending(link: &HubLink, message: &str) {
    let pending: Vec<SyncSender<ApiResponse>> = link
        .pending
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .drain()
        .map(|(_, sender)| sender)
        .collect();
    for sender in pending {
        let _ = sender.send(ApiResponse::error(503, message));
    }
}

/// 中继线程主体：连接 → hello → 轮询读写 → 断线退避重连，直到 `running` 为 false 或收到 Stop。
pub(crate) fn hub_loop(
    link: Arc<HubLink>,
    host: Arc<HubHost>,
    running: Arc<AtomicBool>,
    receiver: Receiver<HubOut>,
) {
    let mut backoff = MIN_BACKOFF;
    while running.load(Ordering::SeqCst) {
        let outcome = run_connection(&link, &host, &running, &receiver);
        {
            let mut state = link.state.lock().unwrap_or_else(|p| p.into_inner());
            state.connected = false;
            if let Err(error) = &outcome {
                state.error = Some(error.clone());
            }
        }
        link.peers.lock().unwrap_or_else(|p| p.into_inner()).clear();
        fail_pending(&link, "中继连接中断");
        if outcome.is_ok() || !running.load(Ordering::SeqCst) {
            break;
        }
        let deadline = Instant::now() + backoff;
        while Instant::now() < deadline && running.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
    fail_pending(&link, "中继已停止");
}

/// 一次连接的生命周期；返回 Ok 表示收到 Stop / 运行时停止，Err 表示连接异常（应重连）。
fn run_connection(
    link: &Arc<HubLink>,
    host: &Arc<HubHost>,
    running: &Arc<AtomicBool>,
    receiver: &Receiver<HubOut>,
) -> Result<(), String> {
    let url = connection_url(&link.url, &link.token);
    let mut socket = connect_stream(&url)?;
    set_read_timeout(&socket);
    {
        let mut state = link.state.lock().unwrap_or_else(|p| p.into_inner());
        state.connected = true;
        state.error = None;
    }
    send_hello(&mut socket, host)?;
    (host.on_connected)();
    let mut stopped = false;
    while !stopped && running.load(Ordering::SeqCst) {
        match receiver.try_recv() {
            Ok(HubOut::Hello) => send_hello(&mut socket, host)?,
            Ok(HubOut::Request {
                id,
                to,
                request,
                reply,
            }) => {
                link.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(id, reply);
                let frame = json!({
                    "t": "req",
                    "id": id,
                    "to": to,
                    "method": request.method,
                    "path": request.path,
                    "query": request.query,
                    "headers": request.headers.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
                    "body": BASE64.encode(&request.body),
                });
                socket
                    .send(Message::Text(frame.to_string().into()))
                    .map_err(|error| error.to_string())?;
            }
            Ok(HubOut::Stop) => stopped = true,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => stopped = true,
        }
        if stopped {
            break;
        }
        match socket.read() {
            Ok(Message::Text(text)) => match handle_incoming(link, host, text.as_str()) {
                Ok(Some(reply)) => socket
                    .send(Message::Text(reply.to_string().into()))
                    .map_err(|error| error.to_string())?,
                Ok(None) => {}
                Err(error) => return Err(error),
            },
            Ok(Message::Binary(_)) => {}
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) | Ok(Message::Frame(_)) => {}
            Ok(Message::Close(_)) => return Err("中继关闭了连接".to_string()),
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let _ = socket.close(None);
    Ok(())
}

fn send_hello(
    socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    host: &Arc<HubHost>,
) -> Result<(), String> {
    let mut hello = (host.hello)();
    hello["t"] = json!("hello");
    hello["role"] = json!("desktop");
    hello["protocol"] = json!(PROTOCOL);
    socket
        .send(Message::Text(hello.to_string().into()))
        .map_err(|error| error.to_string())
}

/// 处理中继发来的一帧；返回 Some(需要回写的帧)。
fn handle_incoming(
    link: &Arc<HubLink>,
    host: &Arc<HubHost>,
    text: &str,
) -> Result<Option<Value>, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| format!("中继消息无法解析：{error}"))?;
    match value.get("t").and_then(Value::as_str) {
        Some("peers") => {
            let peers: Vec<HubPeer> = value
                .get("peers")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| {
                            let instance_id = item.get("instanceId")?.as_str()?;
                            // 对端列表由中继转发、内容不可信：不合格的 instanceId 既会被拼进
                            // 显示名（按字节截断会 panic），也会被当作转发目标。
                            if !crate::git_review_lan::is_valid_instance_id(instance_id) {
                                return None;
                            }
                            Some(HubPeer {
                                instance_id: instance_id.to_string(),
                                name: item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                identities: item
                                    .get("identities")
                                    .and_then(Value::as_array)
                                    .map(|list| {
                                        list.iter()
                                            .filter_map(|v| v.as_str().map(str::to_string))
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut slot = link.peers.lock().unwrap_or_else(|p| p.into_inner());
            let changed = *slot != peers;
            *slot = peers;
            drop(slot);
            if changed {
                // 成员变化：让宿主做一次全量对账，把本地评论推给新上线的同事。
                (host.on_connected)();
            }
            Ok(None)
        }
        Some("res") => {
            let id = value
                .get("id")
                .and_then(Value::as_u64)
                .ok_or("res 缺少 id")?;
            let sender = link
                .pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            if let Some(sender) = sender {
                let response = decode_response(&value)
                    .unwrap_or_else(|| ApiResponse::error(502, "中继响应无法解析"));
                let _ = sender.send(response);
            }
            Ok(None)
        }
        Some("req") => {
            let (id, request) = decode_request(&value).ok_or("req 无法解析")?;
            let response = (host.dispatch)(&request);
            Ok(Some(encode_response(id, &response)))
        }
        Some("error") => Err(value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("中继返回错误")
            .to_string()),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn api_request(method: &str, path: &str, body: &[u8]) -> ApiRequest {
        let (path, query) = crate::git_review_web::parse_url(path);
        ApiRequest {
            method: method.to_string(),
            path,
            query,
            headers: vec![("X-Branchline-Room".to_string(), "team".to_string())],
            body: body.to_vec(),
            trusted: false,
        }
    }

    #[test]
    fn normalizes_and_validates_hub_urls() {
        assert_eq!(
            normalize_hub_url("wss://hub.example.com"),
            "wss://hub.example.com/hub"
        );
        assert_eq!(
            normalize_hub_url(" wss://hub.example.com/ "),
            "wss://hub.example.com/hub"
        );
        assert_eq!(
            normalize_hub_url("wss://hub.example.com/hub/"),
            "wss://hub.example.com/hub"
        );
        assert_eq!(
            normalize_hub_url("ws://127.0.0.1:8787/hub"),
            "ws://127.0.0.1:8787/hub"
        );
        assert_eq!(
            normalize_hub_url("hub.example.com"),
            "wss://hub.example.com/hub"
        );
        assert_eq!(
            normalize_hub_url("https://hub.example.com"),
            "wss://hub.example.com/hub"
        );
        assert_eq!(
            normalize_hub_url("http://127.0.0.1:8787"),
            "ws://127.0.0.1:8787/hub"
        );
        assert_eq!(normalize_hub_url("ftp://x"), "ftp://x");
        assert_eq!(normalize_hub_url(""), "");
        assert!(validate_hub_url("").is_ok());
        assert!(validate_hub_url("wss://x").is_ok());
        assert!(validate_hub_url("ftp://x").is_err());
        assert_eq!(
            connection_url("wss://h/hub", "a b&c"),
            "wss://h/hub?token=a%20b%26c&role=desktop"
        );
        assert_eq!(
            connection_url("wss://h/hub?x=1", "t"),
            "wss://h/hub?x=1&token=t&role=desktop"
        );
    }

    #[test]
    fn splits_authorities_and_builds_web_links() {
        assert_eq!(
            split_authority("hub.example.com", "wss").unwrap(),
            ("hub.example.com".to_string(), 443)
        );
        assert_eq!(
            split_authority("127.0.0.1:8787", "ws").unwrap(),
            ("127.0.0.1".to_string(), 8787)
        );
        assert_eq!(
            split_authority("[::1]:9000", "ws").unwrap(),
            ("::1".to_string(), 9000)
        );
        assert!(split_authority("host:notaport", "ws").is_err());
        let (link, _receiver) = HubLink::new("wss://hub.example.com", "team");
        assert_eq!(
            link.web_base().as_deref(),
            Some("https://hub.example.com/review/")
        );
        assert_eq!(
            link.web_link("abc123").as_deref(),
            Some("https://hub.example.com/review/?token=team#abc123")
        );
        assert_eq!(
            HubLink::new("ws://127.0.0.1:8787/hub", "t")
                .0
                .web_base()
                .as_deref(),
            Some("http://127.0.0.1:8787/review/")
        );
        assert!(!link.connected());
        assert!(link.request(None, api_request("GET", "/x", b"")).is_err());
    }

    /// 中继回环：用 tungstenite 服务端扮演中继，验证 hello / peers / req→res / 跨线程请求。
    #[test]
    fn hub_loop_round_trips_hello_requests_and_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(stream).unwrap();
            let hello = socket.read().unwrap();
            let hello: Value = serde_json::from_str(hello.to_text().unwrap()).unwrap();
            assert_eq!(hello["t"], "hello");
            assert_eq!(hello["role"], "desktop");
            assert_eq!(hello["repositories"][0]["identity"], "abc123");
            socket
                .send(Message::Text(
                    json!({ "t": "peers", "peers": [
                        { "instanceId": "deadbeef", "name": "Peer", "identities": ["abc123", "other"] },
                        // 多字节 instanceId：按字节截断会 panic，必须在入口丢弃。
                        { "instanceId": "abcdefg日", "name": "Evil", "identities": ["abc123"] }
                    ] })
                        .to_string()
                        .into(),
                ))
                .unwrap();
            // 中继转来浏览器请求 → 桌面端应回 res。
            socket
                .send(Message::Text(
                    json!({ "t": "req", "id": 7, "from": "web", "method": "POST", "path": "/branchline/review/web/api/threads", "query": { "identity": "abc123" }, "headers": [["X-Branchline-Room", "team"]], "body": BASE64.encode(br#"{"body":"hi"}"#) })
                        .to_string()
                        .into(),
                ))
                .unwrap();
            let response = socket.read().unwrap();
            let response: Value = serde_json::from_str(response.to_text().unwrap()).unwrap();
            assert_eq!(response["t"], "res");
            assert_eq!(response["id"], 7);
            assert_eq!(response["status"], 201);
            assert_eq!(
                BASE64.decode(response["body"].as_str().unwrap()).unwrap(),
                br#"{"ok":true}"#
            );
            // 桌面端先重发 hello（announce），然后发来 req（同步请求）→ 中继回 res。
            let request = loop {
                let frame = socket.read().unwrap();
                let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if frame["t"] == "req" {
                    break frame;
                }
            };
            assert_eq!(request["t"], "req");
            assert_eq!(request["to"], "deadbeef");
            assert_eq!(request["path"], "/branchline/review/v1/info");
            assert_eq!(request["query"]["identity"], "abc123");
            assert_eq!(request["headers"][0], json!(["X-Branchline-Room", "team"]));
            assert_eq!(
                BASE64.decode(request["body"].as_str().unwrap()).unwrap(),
                b"payload"
            );
            socket
                .send(Message::Text(
                    json!({ "t": "res", "id": request["id"], "status": 200, "contentType": "application/json; charset=utf-8", "body": BASE64.encode(br#"{"echo":true}"#) })
                        .to_string()
                        .into(),
                ))
                .unwrap();
            // 收到 Stop 后客户端会关闭连接。
            let closing = socket.read();
            assert!(matches!(closing, Ok(Message::Close(_))) || closing.is_err());
        });

        let (link, receiver) = HubLink::new(&format!("ws://{address}/hub"), "team");
        let host = Arc::new(HubHost {
            hello: Box::new(
                || json!({ "instanceId": "me", "repositories": [{ "identity": "abc123", "identities": ["abc123"], "name": "repo" }] }),
            ),
            dispatch: Box::new(|request: &ApiRequest| {
                assert!(request.trusted);
                assert_eq!(request.method, "POST");
                assert_eq!(request.path, "/branchline/review/web/api/threads");
                assert_eq!(
                    request.query.get("identity").map(String::as_str),
                    Some("abc123")
                );
                assert_eq!(request.header("x-branchline-room"), Some("team"));
                assert_eq!(request.body, br#"{"body":"hi"}"#);
                ApiResponse::json(201, &json!({ "ok": true }))
            }),
            on_connected: Box::new(|| {}),
        });
        let running = Arc::new(AtomicBool::new(true));
        let worker = {
            let link = link.clone();
            let running = running.clone();
            std::thread::spawn(move || hub_loop(link, host, running, receiver))
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        while link.peers().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(link.peers().len(), 1, "非法 instanceId 的对端被丢弃");
        assert_eq!(link.peers()[0].name, "Peer");
        assert!(link.connected());
        link.announce();
        let request = api_request(
            "POST",
            "/branchline/review/v1/info?identity=abc123",
            b"payload",
        );
        let response = link.request(Some("deadbeef"), request).unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, "application/json; charset=utf-8");
        assert_eq!(response.body, br#"{"echo":true}"#);
        running.store(false, Ordering::SeqCst);
        link.stop();
        worker.join().unwrap();
        server.join().unwrap();
        assert!(!link.connected());
        assert!(link.request(None, api_request("GET", "/x", b"")).is_err());
    }

    /// 中继不可达：退避重连，直到运行时停止；期间请求立即失败。
    #[test]
    fn unreachable_hub_keeps_retrying_until_stopped() {
        // 绑定后立刻释放端口，保证连接被拒。
        let address = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap()
        };
        let (link, receiver) = HubLink::new(&format!("ws://{address}/hub"), "team");
        let host = Arc::new(HubHost {
            hello: Box::new(|| json!({})),
            dispatch: Box::new(|_| ApiResponse::error(500, "unused")),
            on_connected: Box::new(|| {}),
        });
        let running = Arc::new(AtomicBool::new(true));
        let worker = {
            let link = link.clone();
            let running = running.clone();
            std::thread::spawn(move || hub_loop(link, host, running, receiver))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while link.last_error().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let error = link.last_error().unwrap();
        assert!(
            error.contains("连接中继失败") || error.contains("握手失败"),
            "{error}"
        );
        running.store(false, Ordering::SeqCst);
        link.stop();
        worker.join().unwrap();
    }
}
