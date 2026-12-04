//! 局域网评论同步：同一仓库的同事在局域网内共享行级 / 块级（范围）评论。
//!
//! 组成：
//! - 发现：mDNS（`_branchline-review._tcp.local.`），TXT 携带协议版本 / 实例 id / 昵称 / 房间。
//! - 传输：每个实例内嵌一个 HTTP 端点（tiny_http，`0.0.0.0:<port>`，默认 41952，端口被占
//!   时退让到临时端口并以实际端口广播）。`POST /branchline/review/v1/repos/{identity}`
//!   一次请求双向收敛：服务端把请求体合并进本地存储并响应合并后的全量，客户端再合并响应。
//! - 身份：仓库身份 = 根提交集合哈希 + 各远端规范化 URL 哈希（任一相同即同一仓库，
//!   因此 clone / worktree / 不同磁盘路径都能对上）；可选 `room` 把局域网分区。
//! - 存储：复用 git_review.rs 的 JSON 存储（schemaVersion 2 含墓碑），合并规则见
//!   `git_review::merge_store`；UI 操作与合并共用存储锁。
//!
//! - 手动对端（方案 A）：设置里填 `host:port`（Tailscale / ZeroTier 虚拟网卡地址或固定 IP），
//!   不依赖 mDNS 多播；与 mDNS 发现的对端走同一条 HTTP 同步链路。
//! - 中继（方案 B，`git_review_hub.rs`）：填 `wss://中继/hub` + 团队令牌后，同样一对
//!   `/info` + `/repos/{identity}` 请求经中继转发给持有同一仓库的桌面端；同步逻辑不变。
//! - Web 审查端（B8，`git_review_web.rs`）：同一端口在 `/branchline/review/web/` 提供静态页面与
//!   JSON API，分享链接带随机 token；经中继访问时由中继按团队令牌鉴权。
//!
//! 边界：局域网内是明文 HTTP，房间名是分区不是鉴权；互联网走中继时以中继的 TLS + 团队令牌
//! 为准。评论内容应按团队内部可见对待。
//!
//! **局域网端点没有鉴权**：只要知道仓库身份（可从 mDNS TXT 与 `/info` 直接读到），
//! 同网段任何主机都能读写评论。`room` 只用于筛选"和谁同步"（mDNS 发现层、手动对端的
//! `/info` 比对），请求里不带房间校验——房间名本身经 mDNS 明文广播，校验它只会制造
//! "有鉴权"的错觉。真正的访问控制只有两处：关掉「局域网同步」后同步端点整体 404
//! （见 `dispatch`），以及中继链路上的团队令牌。
//!
//! 集成约定：`LanReviewState` 由 lib.rs `manage`；命令包装在文件末尾。

use crate::error::CommandError;
use crate::git_review::{self as review, ReviewThread, ReviewTombstone};
use crate::git_review_hub::{HubLink, HubOut, HubPeer};
use crate::git_review_web::{self as web, ApiRequest, ApiResponse};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tiny_http::{Header, Request, Response, Server, StatusCode};

const SERVICE_TYPE: &str = "_branchline-review._tcp.local.";
const PROTOCOL_VERSION: u32 = 1;
const PATH_PREFIX: &str = "/branchline/review/v1";
const ROOM_HEADER: &str = "X-Branchline-Room";
const DEFAULT_PORT: u16 = 41_952;
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 64;
const MAX_ROOM_CHARS: usize = 64;
const MAX_MANUAL_PEERS: usize = 16;
const MAX_HUB_TOKEN_CHARS: usize = 256;
const MAX_RECENT_REPOSITORIES: usize = 16;
/// 本地改动后推迟推送，合并连续编辑（新建 + 立刻回复）为一次。
const PUSH_DEBOUNCE: Duration = Duration::from_millis(400);
/// 周期性对账，补发丢包 / 错过发现事件时的差异。
const RECONCILE_INTERVAL: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const IO_TIMEOUT: Duration = Duration::from_secs(20);
/// 合并后本地存储有变化 → 前端刷新线程列表。payload: { repositoryPath }
const EVENT_THREADS_CHANGED: &str = "review-threads-changed";
/// 运行时启停 / 设置变化 → 前端重新登记仓库。payload: { enabled }
const EVENT_LAN_CHANGED: &str = "review-lan-changed";

// ---------------------------------------------------------------------------
// 前端契约（与 packages/git-models 的 LanReview* 类型同构，camelCase）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LanReviewSettings {
    pub enabled: bool,
    pub display_name: String,
    pub room: String,
    pub port: u16,
    /// 手动对端 `host:port` 列表（方案 A：mDNS 不可达的虚拟网卡 / 固定 IP 场景）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manual_peers: Vec<String>,
    /// 中继地址 `wss://host/hub`（方案 B）；为空表示不使用中继。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hub_url: String,
    /// 团队令牌：同一令牌的桌面端 / 浏览器访客互通。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hub_token: String,
    /// 是否开放 Web 审查页（手动开关；关闭时 `/branchline/review/web/` 返回 404）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub web_review_enabled: bool,
}

impl Default for LanReviewSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            display_name: String::new(),
            room: String::new(),
            port: DEFAULT_PORT,
            manual_peers: Vec::new(),
            hub_url: String::new(),
            hub_token: String::new(),
            web_review_enabled: false,
        }
    }
}

impl LanReviewSettings {
    fn validate(&self) -> Result<(), CommandError> {
        let invalid =
            |detail: String| CommandError::new("review.lanSettingsInvalid").detail(detail);
        if self.display_name.chars().count() > MAX_NAME_CHARS {
            return Err(invalid("昵称过长".to_string()));
        }
        if self.room.chars().count() > MAX_ROOM_CHARS {
            return Err(invalid("房间名过长".to_string()));
        }
        if self.display_name.contains('\n') || self.display_name.contains('\r') {
            return Err(invalid("昵称不能包含换行".to_string()));
        }
        if self.manual_peers.len() > MAX_MANUAL_PEERS {
            return Err(invalid(format!("手动对端最多 {MAX_MANUAL_PEERS} 个")));
        }
        for peer in &self.manual_peers {
            if !is_manual_peer_address(peer) {
                return Err(invalid(format!("手动对端格式应为 host:port（{peer}）")));
            }
        }
        if let Err(error) = crate::git_review_hub::validate_hub_url(&self.hub_url) {
            return Err(invalid(error));
        }
        if self.hub_token.chars().count() > MAX_HUB_TOKEN_CHARS
            || self.hub_token.contains(['\n', '\r'])
        {
            return Err(invalid("团队令牌过长或包含换行".to_string()));
        }
        if !self.hub_token.is_empty() && self.hub_url.is_empty() {
            return Err(invalid("填写了团队令牌但没有中继地址".to_string()));
        }
        Ok(())
    }

    /// 任意一项需要监听端口：局域网同步、Web 审查页或中继（中继请求由本端点处理）。
    fn requires_runtime(&self) -> bool {
        self.enabled || self.web_review_enabled || !self.hub_url.is_empty()
    }

    fn effective_display_name(&self, instance_id: &str) -> String {
        let trimmed = self.display_name.trim();
        if trimmed.is_empty() {
            format!("Branchline-{}", short_id(instance_id, 6))
        } else {
            trimmed.to_string()
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LanReviewPeer {
    pub instance_id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LanReviewStatus {
    pub enabled: bool,
    pub instance_id: String,
    pub display_name: String,
    pub room: String,
    pub port: u16,
    pub bound_address: Option<String>,
    pub peers: Vec<LanReviewPeer>,
    pub registered_repositories: Vec<String>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
    /// Web 审查页开关与分享令牌（令牌持久化，重新打开仍是同一链接）。
    pub web_review_enabled: bool,
    pub web_review_token: String,
    /// 本机各网卡地址拼出的分享链接：`http://IP:PORT/branchline/review/web/?token=…#identity`。
    pub share_links: Vec<String>,
    /// 中继托管的互联网分享链接：`https://HUB/review/?token=TEAM#identity`。
    pub hub_links: Vec<String>,
    pub hub_url: String,
    pub hub_connected: bool,
    pub hub_error: Option<String>,
    pub hub_peers: Vec<HubPeer>,
    pub manual_peers: Vec<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LanReviewSyncReport {
    pub repository_path: String,
    pub identities: Vec<String>,
    pub peers: usize,
    pub reached: usize,
    pub changed: bool,
    pub errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// 持久化：<settings>/review-lan.json
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PersistedState {
    settings: LanReviewSettings,
    instance_id: String,
    recent_repositories: Vec<String>,
    /// Web 审查页的分享令牌（首次打开 Web 审查页时生成）。
    #[serde(skip_serializing_if = "String::is_empty")]
    web_review_token: String,
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            settings: LanReviewSettings::default(),
            instance_id: String::new(),
            recent_repositories: Vec::new(),
            web_review_token: String::new(),
        }
    }
}

fn lan_error(code: &'static str, detail: impl std::fmt::Display) -> CommandError {
    CommandError::new(code).detail(detail.to_string())
}

fn state_path() -> Result<PathBuf, CommandError> {
    let base = crate::git_hosting::settings_directory()
        .map_err(|error| lan_error("review.lanUnavailable", error))?;
    Ok(base.join("review-lan.json"))
}

fn load_persisted() -> Result<PersistedState, CommandError> {
    let path = state_path()?;
    if !path.exists() {
        return Ok(PersistedState::default());
    }
    let raw = std::fs::read_to_string(&path).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("读取局域网同步设置失败：{error}"),
        )
    })?;
    if raw.trim().is_empty() {
        return Ok(PersistedState::default());
    }
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

fn save_persisted(state: &PersistedState) -> Result<(), CommandError> {
    let path = state_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            lan_error(
                "review.lanUnavailable",
                format!("创建配置目录失败：{error}"),
            )
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            path.parent().unwrap_or(Path::new(".")),
            std::fs::Permissions::from_mode(0o700),
        );
    }
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("序列化局域网同步设置失败：{error}"),
        )
    })?;
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, &bytes).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("保存局域网同步设置失败：{error}"),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temp, &path).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("替换局域网同步设置失败：{error}"),
        )
    })?;
    Ok(())
}

pub(crate) fn random_hex_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    let seed = format!(
        "{}-{}-{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    review::sha256_hex_prefix(seed.as_bytes())
}

/// 取前 `count` 个字符。instance_id 可能来自 mDNS TXT 或中继的对端列表（都是外部输入），
/// 按字节切片会在多字节字符边界 panic。
fn short_id(instance_id: &str, count: usize) -> String {
    instance_id.chars().take(count).collect()
}

/// 对端自报的实例 id 必须是 1-128 位小写十六进制（与本机 `random_hex_id` 同形）。
/// mDNS TXT 与中继对端列表都不可信，不合格的 id 直接丢弃：它既会被拼进显示名与
/// mDNS 实例名，也会作为中继转发的目标地址。
pub(crate) fn is_valid_instance_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Web 审查页分享令牌：32 字节系统 CSPRNG → 64 位 hex。
///
/// 不能用 `random_hex_id`：它是 sha256(pid·纳秒·计数器)，只保证"进程内不重复"，
/// 熵全部来自可预测量，拿到令牌就等于拿到评论的读写权限。
fn random_web_token() -> Result<String, CommandError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("生成 Web 审查页令牌失败：{error}"),
        )
    })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn is_strong_web_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

// ---------------------------------------------------------------------------
// 仓库身份
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
struct IdentityCache {
    identities: Vec<String>,
    roots: Vec<String>,
    remotes: Vec<(String, String)>,
}

pub(crate) fn git_output(repository_path: &str, args: &[&str]) -> Result<String, String> {
    let bytes = git_output_bytes(repository_path, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn git_output_bytes(repository_path: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository_path)
        .args(args)
        .output()
        .map_err(|error| format!("启动 git 失败：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} 失败：{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(output.stdout)
}

/// 与 `git_output_bytes` 相同，但最多读 `limit` 字节 stdout，返回 (内容, 是否被截断)。
///
/// 用于"只要开头一段"的场景（Web 审查页的文件预览）：`git show` 会把整个 blob 读进内存，
/// 一个 500 MB 的生成文件就足以把桌面端撑爆。
pub(crate) fn git_output_bytes_capped(
    repository_path: &str,
    args: &[&str],
    limit: usize,
) -> Result<(Vec<u8>, bool), String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(repository_path)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("启动 git 失败：{error}"))?;
    let mut stdout = child.stdout.take().ok_or("git 没有 stdout")?;
    let mut bytes = Vec::new();
    // 多读 1 字节以区分"刚好 limit"与"被截断"。
    (&mut stdout)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取 git 输出失败：{error}"))?;
    if bytes.len() > limit {
        // 只要开头一段：直接结束子进程，不必排空管道。
        bytes.truncate(limit);
        let _ = child.kill();
        let _ = child.wait();
        return Ok((bytes, true));
    }
    let mut stderr = child.stderr.take().ok_or("git 没有 stderr")?;
    let mut message = Vec::new();
    let _ = stderr.read_to_end(&mut message);
    let status = child
        .wait()
        .map_err(|error| format!("等待 git 失败：{error}"))?;
    if !status.success() {
        return Err(format!(
            "git {} 失败：{}",
            args.join(" "),
            String::from_utf8_lossy(&message).trim()
        ));
    }
    Ok((bytes, false))
}

/// 手动对端地址：`host:port`，host 可为域名 / IPv4 / `[IPv6]`；端口 1–65535。
pub(crate) fn is_manual_peer_address(text: &str) -> bool {
    parse_manual_peer_port(text).is_some()
}

fn parse_manual_peer_port(text: &str) -> Option<u16> {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) || text.starts_with(':') {
        return None;
    }
    let (host, port) = if let Some(rest) = text.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if !host.contains(':') || !tail.starts_with(':') {
            return None;
        }
        (host, &tail[1..])
    } else {
        let (host, port) = text.rsplit_once(':')?;
        if host.contains(':') || host.is_empty() {
            return None;
        }
        (host, port)
    };
    let _ = host;
    port.parse::<u16>().ok().filter(|port| *port > 0)
}

/// 远端 URL 规范化：去凭据 / 协议 / 默认端口 / `.git` / 尾斜杠，主机与路径小写，
/// scp 风格 `user@host:path` 归一到 `host/path`。不同写法指向同一远端 → 同一字符串。
pub(crate) fn normalize_remote_url(url: &str) -> String {
    let mut text = url.trim().to_string();
    // 依次剥掉尾部 '/' 与 '.git'（两种顺序都可能出现：…/repo.git/ 与 …/repo/.git）。
    loop {
        let before = text.len();
        while text.ends_with('/') {
            text.pop();
        }
        if text.len() > 4 && text.to_ascii_lowercase().ends_with(".git") {
            text.truncate(text.len() - 4);
        }
        if text.len() == before {
            break;
        }
    }
    let lower = text.to_ascii_lowercase();
    if let Some((scheme, rest)) = lower.split_once("://") {
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let mut authority = rest[..authority_end].to_string();
        let path = &rest[authority_end..];
        if let Some((_user, host)) = authority.rsplit_once('@') {
            authority = host.to_string();
        }
        let default_port = match scheme {
            "http" => Some(80),
            "https" => Some(443),
            "ssh" | "git+ssh" => Some(22),
            "git" => Some(9418),
            _ => None,
        };
        if let Some((host, port)) = authority.rsplit_once(':') {
            if let Ok(number) = port.parse::<u16>() {
                if default_port == Some(number) {
                    authority = host.to_string();
                }
            }
        }
        let path = path.trim_start_matches('/');
        if path.is_empty() {
            authority
        } else {
            format!("{authority}/{path}")
        }
    } else if let Some((user_host, path)) = lower.split_once(':') {
        let host = user_host
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(user_host);
        let path = path.trim_start_matches('/');
        if path.is_empty() {
            host.to_string()
        } else {
            format!("{host}/{path}")
        }
    } else {
        format!("path:{}", text.trim_start_matches('/').to_ascii_lowercase())
    }
}

fn compute_identities(roots: &[String], remotes: &[(String, String)]) -> Vec<String> {
    let mut identities: Vec<String> = Vec::new();
    if !roots.is_empty() {
        let joined = roots.join(",");
        identities.push(review::sha256_hex_prefix(
            format!("roots:{joined}").as_bytes(),
        ));
    }
    let mut seen: HashSet<String> = HashSet::new();
    for (_, url) in remotes {
        let identity =
            review::sha256_hex_prefix(format!("remote:{}", normalize_remote_url(url)).as_bytes());
        if seen.insert(identity.clone()) {
            identities.push(identity);
        }
    }
    identities
}

fn identity_cache_path(repository_path: &str) -> Result<PathBuf, CommandError> {
    let base = crate::git_hosting::settings_directory()
        .map_err(|error| lan_error("review.lanUnavailable", error))?;
    Ok(base.join("reviews").join(format!(
        "{}.identities.json",
        review::repository_key(repository_path)
    )))
}

/// 计算仓库身份集合：根提交集合哈希（非 shallow 时）+ 每个远端规范化 URL 的哈希。
/// 结果按根提交 / 远端列表缓存到 `<settings>/reviews/<key>.identities.json`，
/// 用 `git cat-file -e` 廉价校验，避免每次同步都遍历历史。
pub(crate) fn repository_identities(repository_path: &str) -> Result<Vec<String>, String> {
    let shallow = git_output(repository_path, &["rev-parse", "--is-shallow-repository"])
        .map(|value| value.trim() == "true")
        .unwrap_or(true);
    let mut roots: Vec<String> = Vec::new();
    if !shallow {
        if let Ok(output) = git_output(repository_path, &["rev-list", "--max-parents=0", "--all"]) {
            roots = output
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            roots.sort();
            roots.dedup();
            roots.truncate(256);
        }
    }
    let mut remotes: Vec<(String, String)> = Vec::new();
    if let Ok(names) = git_output(repository_path, &["remote"]) {
        for name in names.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if let Ok(url) = git_output(repository_path, &["remote", "get-url", name]) {
                remotes.push((name.to_string(), url.trim().to_string()));
            }
        }
    }
    remotes.sort();

    let cache_path = identity_cache_path(repository_path).map_err(|error| error.to_string())?;
    let cache_valid = std::fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<IdentityCache>(&raw).ok())
        .filter(|cache: &IdentityCache| {
            !cache.identities.is_empty()
                && cache.roots == roots
                && cache.remotes == remotes
                && roots.iter().all(|root| {
                    git_output(
                        repository_path,
                        &["cat-file", "-e", &format!("{root}^{{commit}}")],
                    )
                    .is_ok()
                })
        });
    if let Some(cache) = cache_valid {
        return Ok(cache.identities);
    }
    let identities = compute_identities(&roots, &remotes);
    let cache = IdentityCache {
        identities: identities.clone(),
        roots,
        remotes,
    };
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
        if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
            let _ = std::fs::write(&cache_path, bytes);
        }
    }
    Ok(identities)
}

// ---------------------------------------------------------------------------
// 运行时
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Peer {
    instance_id: String,
    name: String,
    address: SocketAddr,
}

#[derive(Clone, Debug)]
pub(crate) struct RegisteredRepository {
    pub path: String,
    pub name: String,
    pub identities: Vec<String>,
}

enum Job {
    Push(String),
    SyncAll,
    Stop,
}

struct Runtime {
    app: AppHandle,
    settings: LanReviewSettings,
    instance_id: String,
    /// 仅在局域网同步开启时存在；只用 Web / 中继时为 None。
    daemon: Option<Arc<ServiceDaemon>>,
    server: Arc<Server>,
    port: u16,
    bound_address: Option<SocketAddr>,
    service_fullname: String,
    peers: Mutex<HashMap<String, Peer>>,
    repositories: Mutex<HashMap<String, RegisteredRepository>>,
    last_sync_at: Mutex<Option<String>>,
    last_error: Mutex<Option<String>>,
    /// 中继连接（设置里填了中继地址时存在）。
    hub: Mutex<Option<Arc<HubLink>>>,
    /// Web 审查页分享令牌（持久化）。
    web_review_token: String,
    running: Arc<AtomicBool>,
    /// 仍在运行的后台线程数；停止时据此等待端点真正释放端口。
    active: Arc<AtomicUsize>,
    jobs: Sender<Job>,
}

/// 线程退出时递减 `active`，配合 stop_runtime 等待端口释放。
struct ThreadGuard {
    active: Arc<AtomicUsize>,
}

impl ThreadGuard {
    fn enter(runtime: &Runtime) -> Self {
        runtime.active.fetch_add(1, Ordering::SeqCst);
        Self {
            active: runtime.active.clone(),
        }
    }
}

impl Drop for ThreadGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Runtime {
    fn record_error(&self, message: impl Into<String>) {
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(message.into());
    }

    fn record_sync(&self) {
        *self.last_sync_at.lock().unwrap_or_else(|p| p.into_inner()) = Some(review::now_rfc3339());
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn snapshot_peers(&self) -> Vec<LanReviewPeer> {
        let peers = self.peers.lock().unwrap_or_else(|p| p.into_inner());
        let mut list: Vec<LanReviewPeer> = peers
            .values()
            .map(|peer| LanReviewPeer {
                instance_id: peer.instance_id.clone(),
                name: peer.name.clone(),
                address: peer.address.ip().to_string(),
                port: peer.address.port(),
            })
            .collect();
        list.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        list
    }

    fn status(&self) -> LanReviewStatus {
        let repositories = self.repositories.lock().unwrap_or_else(|p| p.into_inner());
        let mut registered: Vec<String> = repositories
            .values()
            .map(|repo| repo.path.clone())
            .collect();
        registered.sort();
        let (hub_url, hub_connected, hub_error, hub_peers, hub_links) = match self.hub_link() {
            Some(hub) => (
                hub.web_base().unwrap_or_else(|| hub.url.clone()),
                hub.connected(),
                hub.last_error(),
                hub.peers(),
                repositories
                    .values()
                    .filter_map(|repo| hub.web_link(repo.identities.first()?))
                    .collect(),
            ),
            None => (String::new(), false, None, Vec::new(), Vec::new()),
        };
        LanReviewStatus {
            enabled: self.settings.enabled,
            instance_id: self.instance_id.clone(),
            display_name: self.settings.effective_display_name(&self.instance_id),
            room: self.settings.room.clone(),
            port: self.port,
            bound_address: self.bound_address.map(|addr| addr.to_string()),
            peers: self.snapshot_peers(),
            registered_repositories: registered,
            last_sync_at: self
                .last_sync_at
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone(),
            web_review_enabled: self.settings.web_review_enabled,
            web_review_token: self.web_review_token.clone(),
            share_links: if self.settings.web_review_enabled {
                self.share_links(None)
            } else {
                Vec::new()
            },
            hub_links: if self.settings.web_review_enabled {
                hub_links
            } else {
                Vec::new()
            },
            hub_url,
            hub_connected,
            hub_error,
            hub_peers,
            manual_peers: self.settings.manual_peers.clone(),
        }
    }

    fn emit_threads_changed(&self, repository_path: &str) {
        let _ = self.app.emit(
            EVENT_THREADS_CHANGED,
            serde_json::json!({ "repositoryPath": repository_path }),
        );
    }

    /// 本地存储变化（桌面 UI / Web 访客 / 合并）后的统一出口：通知前端刷新并推送给所有对端。
    fn notify_change(&self, repository_path: &str) {
        self.emit_threads_changed(repository_path);
        self.push_job(Job::Push(repository_path.to_string()));
    }

    /// 分享链接：每个非回环网卡地址一条，按仓库身份各一条（已登记时）。
    /// 局域网分享链接；`path` 指定仓库（None = 全部已登记仓库）。
    fn share_links(&self, path: Option<&str>) -> Vec<String> {
        let mut links = Vec::new();
        let identities: Vec<Option<String>> = {
            let repositories = self.repositories.lock().unwrap_or_else(|p| p.into_inner());
            let mut list: Vec<&RegisteredRepository> = repositories
                .values()
                .filter(|repo| path.map_or(true, |path| repo.path == path))
                .collect();
            list.sort_by(|a, b| a.path.cmp(&b.path));
            if list.is_empty() {
                if path.is_some() {
                    return links;
                }
                vec![None]
            } else {
                list.iter()
                    .map(|repo| repo.identities.first().cloned())
                    .collect()
            }
        };
        for address in local_addresses() {
            let host = match address {
                IpAddr::V6(ip) => format!("[{ip}]"),
                IpAddr::V4(ip) => ip.to_string(),
            };
            for identity in &identities {
                let suffix = identity
                    .as_deref()
                    .map(|value| format!("#{value}"))
                    .unwrap_or_default();
                links.push(format!(
                    "http://{host}:{}/branchline/review/web/?token={}{}",
                    self.port,
                    web::percent_encode(&self.web_review_token),
                    suffix
                ));
            }
        }
        links
    }

    /// 指定仓库的全部分享链接：局域网直连在前，中继托管在后。
    fn links_for(&self, path: Option<&str>) -> Vec<String> {
        let mut links = self.share_links(path);
        if let Some(hub) = self.hub_link() {
            let repositories = self.repositories.lock().unwrap_or_else(|p| p.into_inner());
            for repo in repositories.values() {
                if path.map_or(true, |path| repo.path == path) {
                    if let Some(identity) = repo.identities.first() {
                        links.extend(hub.web_link(identity));
                    }
                }
            }
        }
        links
    }

    fn hub_link(&self) -> Option<Arc<HubLink>> {
        self.hub.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// 发给中继的 hello 负荷（不带 t/role/protocol，由中继线程补齐）。
    fn hello_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "instanceId": self.instance_id,
            "name": self.settings.effective_display_name(&self.instance_id),
            "repositories": self.registered_snapshot()
                .iter()
                .map(|repo| serde_json::json!({ "identity": repo.identities.first(), "identities": repo.identities, "name": repo.name }))
                .collect::<Vec<_>>(),
        })
    }

    /// 路由入口：局域网 HTTP、中继转发的请求、Web 页面 / API 都从这里进。
    fn dispatch(&self, request: &ApiRequest) -> ApiResponse {
        dispatch(self, request)
    }

    fn register_repository(&self, path: &str, identities: Vec<String>) {
        let name = Path::new(path)
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        self.repositories
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                path.to_string(),
                RegisteredRepository {
                    path: path.to_string(),
                    name,
                    identities,
                },
            );
        if let Some(hub) = self.hub_link() {
            hub.announce();
        }
    }

    pub(crate) fn registered_snapshot(&self) -> Vec<RegisteredRepository> {
        let repositories = self.repositories.lock().unwrap_or_else(|p| p.into_inner());
        let mut list: Vec<RegisteredRepository> = repositories.values().cloned().collect();
        list.sort_by(|a, b| a.path.cmp(&b.path));
        list
    }

    fn find_by_identity(&self, identity: &str) -> Option<RegisteredRepository> {
        self.repositories
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .find(|repo| repo.identities.iter().any(|item| item == identity))
            .cloned()
    }

    fn push_job(&self, job: Job) {
        let _ = self.jobs.send(job);
    }
}

/// 进程级运行时的唯一持有者（lib.rs `manage` 的 `LanReviewState` 只是它的命令注入句柄）。
static STATE_RUNTIME: Mutex<Option<Arc<Runtime>>> = Mutex::new(None);

/// 运行时启停的进程级互斥。`ensure_runtime` 的"先查后启"在并发调用（前端同时读状态、
/// 保存设置、登记仓库）下会各自拉起一个 Runtime：先启动的那个占住端口，后启动的退让到
/// 临时端口并覆盖 `STATE_RUNTIME`，旧的成为孤儿——白占监听与 mDNS 注册，且重启后端口漂移。
/// std 的 Mutex 不可重入：持锁的函数只能调用 `*_locked` 版本。
static RUNTIME_LIFECYCLE: Mutex<()> = Mutex::new(());

fn with_runtime_lifecycle<T>(action: impl FnOnce() -> T) -> T {
    let _guard = RUNTIME_LIFECYCLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    action()
}

fn current_runtime() -> Option<Arc<Runtime>> {
    STATE_RUNTIME
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn replace_runtime(runtime: Option<Arc<Runtime>>) {
    *STATE_RUNTIME.lock().unwrap_or_else(|p| p.into_inner()) = runtime;
}

/// 槽位单飞：槽里已有就复用，没有才由 `start` 启动一次并写回槽位。
///
/// 调用方必须已持有 `RUNTIME_LIFECYCLE`——否则两个调用者会同时看到"槽是空的"并各启一个，
/// 先启动的占住端口，后启动的退让到临时端口并覆盖槽位，前者成为孤儿。
fn ensure_singleton_locked<T>(
    slot: &Mutex<Option<Arc<T>>>,
    start: impl FnOnce() -> Result<Arc<T>, CommandError>,
) -> Result<Arc<T>, CommandError> {
    if let Some(existing) = slot.lock().unwrap_or_else(|p| p.into_inner()).clone() {
        return Ok(existing);
    }
    let created = start()?;
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(created.clone());
    Ok(created)
}

/// 由 lib.rs `manage`；未启用时所有通知静默忽略。
pub struct LanReviewState;

impl LanReviewState {
    pub fn new() -> Self {
        Self
    }

    /// 本地评论变化（新建 / 回复 / 删除 / 标记解决）后调用：已登记的仓库延迟推送给对端。
    pub fn notify_local_change(&self, repository_path: &str) {
        if let Some(runtime) = current_runtime() {
            let registered = runtime
                .repositories
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(repository_path);
            if registered {
                runtime.push_job(Job::Push(repository_path.to_string()));
            }
        }
    }
}

impl Default for LanReviewState {
    fn default() -> Self {
        Self::new()
    }
}

fn local_hostname() -> String {
    let raw = Command::new("hostname")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let base = raw.strip_suffix(".local").unwrap_or(&raw).to_string();
    let sanitized: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let sanitized = sanitized.trim_matches('-').to_string();
    if sanitized.is_empty() {
        "branchline.local.".to_string()
    } else {
        format!("{sanitized}.local.")
    }
}

/// 非回环网卡地址（IPv4 优先、排序稳定），用于拼 Web 审查页的分享链接。
fn local_addresses() -> Vec<IpAddr> {
    let mut v4: Vec<IpAddr> = Vec::new();
    let mut v6: Vec<IpAddr> = Vec::new();
    if let Ok(interfaces) = if_addrs::get_if_addrs() {
        for interface in interfaces {
            if interface.is_loopback() {
                continue;
            }
            match interface.ip() {
                IpAddr::V4(ip) => v4.push(IpAddr::V4(ip)),
                IpAddr::V6(ip) => v6.push(IpAddr::V6(ip)),
            }
        }
    }
    v4.sort();
    v6.sort();
    v4.extend(v6);
    v4
}

fn bind_server(
    preferred_port: u16,
) -> Result<(Arc<Server>, u16, Option<SocketAddr>), CommandError> {
    let try_bind = |port: u16| -> Result<Server, String> {
        Server::http(("0.0.0.0", port)).map_err(|error| error.to_string())
    };
    let server = match try_bind(preferred_port) {
        Ok(server) => server,
        Err(error) => {
            if preferred_port == 0 {
                return Err(lan_error("review.lanBindFailed", error));
            }
            try_bind(0).map_err(|fallback| {
                lan_error(
                    "review.lanBindFailed",
                    format!(
                        "端口 {preferred_port} 不可用（{error}），临时端口也不可用：{fallback}"
                    ),
                )
            })?
        }
    };
    let bound_address = server.server_addr().to_ip();
    let port = bound_address
        .map(|addr| addr.port())
        .unwrap_or(preferred_port);
    Ok((Arc::new(server), port, bound_address))
}

fn service_properties(settings: &LanReviewSettings, instance_id: &str) -> HashMap<String, String> {
    let mut properties = HashMap::new();
    properties.insert("v".to_string(), PROTOCOL_VERSION.to_string());
    properties.insert("id".to_string(), instance_id.to_string());
    properties.insert(
        "name".to_string(),
        settings.effective_display_name(instance_id),
    );
    properties.insert("room".to_string(), settings.room.clone());
    properties
}

fn register_service(
    daemon: &ServiceDaemon,
    settings: &LanReviewSettings,
    instance_id: &str,
    port: u16,
) -> Result<String, CommandError> {
    let instance_name = format!("branchline-{}", short_id(instance_id, 8));
    let info = ServiceInfo::new(
        SERVICE_TYPE,
        &instance_name,
        &local_hostname(),
        (),
        port,
        service_properties(settings, instance_id),
    )
    .map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("mDNS 服务信息无效：{error}"),
        )
    })?;
    let fullname = info.get_fullname().to_string();
    daemon.register(info).map_err(|error| {
        lan_error(
            "review.lanUnavailable",
            format!("注册 mDNS 服务失败：{error}"),
        )
    })?;
    Ok(fullname)
}

fn start_runtime(app: AppHandle, persisted: &PersistedState) -> Result<Arc<Runtime>, CommandError> {
    let settings = persisted.settings.clone();
    let (server, port, bound_address) = bind_server(settings.port)?;
    // mDNS 只在局域网同步开启时需要；只用 Web / 中继时不碰多播。
    let (daemon, service_fullname) = if settings.enabled {
        let daemon = ServiceDaemon::new().map_err(|error| {
            lan_error(
                "review.lanUnavailable",
                format!("启动 mDNS 守护线程失败：{error}"),
            )
        })?;
        let daemon = Arc::new(daemon);
        let fullname = register_service(&daemon, &settings, &persisted.instance_id, port)?;
        (Some(daemon), fullname)
    } else {
        (None, String::new())
    };
    let (hub, hub_receiver) = if settings.hub_url.trim().is_empty() {
        (None, None)
    } else {
        let (link, receiver) = HubLink::new(&settings.hub_url, &settings.hub_token);
        (Some(link), Some(receiver))
    };
    let (jobs, job_receiver) = std::sync::mpsc::channel::<Job>();
    let runtime = Arc::new(Runtime {
        app: app.clone(),
        settings,
        instance_id: persisted.instance_id.clone(),
        daemon,
        server,
        port,
        bound_address,
        service_fullname,
        peers: Mutex::new(HashMap::new()),
        repositories: Mutex::new(HashMap::new()),
        last_sync_at: Mutex::new(None),
        last_error: Mutex::new(None),
        hub: Mutex::new(hub),
        web_review_token: persisted.web_review_token.clone(),
        running: Arc::new(AtomicBool::new(true)),
        active: Arc::new(AtomicUsize::new(0)),
        jobs,
    });
    if let Err(error) = spawn_runtime_threads(&runtime, job_receiver, hub_receiver) {
        let _ = stop_runtime(runtime);
        return Err(error);
    }
    Ok(runtime)
}

fn spawn_named(
    name: &str,
    runtime: &Arc<Runtime>,
    body: impl FnOnce(Arc<Runtime>) + Send + 'static,
) -> Result<(), CommandError> {
    let runtime = runtime.clone();
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || body(runtime))
        .map(|_| ())
        .map_err(|error| {
            lan_error(
                "review.lanUnavailable",
                format!("启动 {name} 线程失败：{error}"),
            )
        })
}

/// 启动全部后台线程；任何一步失败由调用方整体回滚（停掉已启动的线程，释放端口）。
fn spawn_runtime_threads(
    runtime: &Arc<Runtime>,
    job_receiver: Receiver<Job>,
    hub_receiver: Option<Receiver<HubOut>>,
) -> Result<(), CommandError> {
    // 恢复最近登记的仓库（身份计算可能较慢，放到工作线程里做）。
    let recent = load_recent_repositories();
    spawn_named("branchline-review-lan-restore", runtime, move |runtime| {
        let _guard = ThreadGuard::enter(&runtime);
        for path in recent {
            if !runtime.running.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(identities) = repository_identities(&path) {
                if !identities.is_empty() {
                    runtime.register_repository(&path, identities);
                    runtime.push_job(Job::Push(path));
                }
            }
        }
    })?;
    spawn_named("branchline-review-lan-jobs", runtime, move |runtime| {
        let _guard = ThreadGuard::enter(&runtime);
        job_loop(runtime, job_receiver)
    })?;
    spawn_named("branchline-review-lan-http", runtime, |runtime| {
        http_loop(runtime)
    })?;
    if let Some(daemon) = runtime.daemon.as_ref() {
        let receiver = daemon.browse(SERVICE_TYPE).map_err(|error| {
            lan_error(
                "review.lanUnavailable",
                format!("浏览 mDNS 服务失败：{error}"),
            )
        })?;
        spawn_named("branchline-review-lan-browse", runtime, move |runtime| {
            browse_loop(runtime, receiver)
        })?;
    }
    if let (Some(hub), Some(receiver)) = (runtime.hub_link(), hub_receiver) {
        let host = Arc::new(crate::git_review_hub::HubHost {
            hello: Box::new({
                let runtime = runtime.clone();
                move || runtime.hello_payload()
            }),
            dispatch: Box::new({
                let runtime = runtime.clone();
                move |request| runtime.dispatch(request)
            }),
            on_connected: Box::new({
                let runtime = runtime.clone();
                move || runtime.push_job(Job::SyncAll)
            }),
        });
        spawn_named("branchline-review-hub", runtime, move |runtime| {
            let _guard = ThreadGuard::enter(&runtime);
            crate::git_review_hub::hub_loop(hub, host, runtime.running.clone(), receiver)
        })?;
    }
    Ok(())
}

/// 等后台线程计数归零；`timeout` 内没归零返回 false（端口可能仍被占用）。
fn wait_for_threads(active: &AtomicUsize, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    active.load(Ordering::SeqCst) == 0
}

/// 停止并等待后台线程退出（端点监听随之释放），这样同一端口可以立刻重新绑定。
///
/// 超时返回 Err：此时端口可能仍被占用，调用方必须放弃重启并把错误交给用户，
/// 否则新运行时会静默退让到临时端口，分享链接与手动对端配置全部失效。
fn stop_runtime(runtime: Arc<Runtime>) -> Result<(), CommandError> {
    runtime.running.store(false, Ordering::SeqCst);
    let _ = runtime.jobs.send(Job::Stop);
    runtime.server.unblock();
    if let Some(daemon) = runtime.daemon.as_ref() {
        if !runtime.service_fullname.is_empty() {
            let _ = daemon.unregister(&runtime.service_fullname);
        }
        let _ = daemon.shutdown();
    }
    if let Some(hub) = runtime.hub_link() {
        hub.stop();
    }
    if !wait_for_threads(&runtime.active, Duration::from_secs(3)) {
        return Err(lan_error(
            "review.lanUnavailable",
            "后台线程未能在 3 秒内退出，端口可能仍被占用；本次设置未生效，请稍后重试",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// mDNS 浏览
// ---------------------------------------------------------------------------

fn browse_loop(runtime: Arc<Runtime>, receiver: mdns_sd::Receiver<ServiceEvent>) {
    let _guard = ThreadGuard::enter(&runtime);
    while runtime.running.load(Ordering::SeqCst) {
        match receiver.recv_timeout(Duration::from_secs(1)) {
            Ok(ServiceEvent::SearchStarted(_)) | Ok(ServiceEvent::SearchStopped(_)) => {}
            Ok(ServiceEvent::ServiceFound(_, _)) => {}
            Ok(ServiceEvent::ServiceResolved(service)) => {
                let txt = &service.txt_properties;
                let Some(instance_id) = txt.get_property_val_str("id").map(str::to_string) else {
                    continue;
                };
                if instance_id == runtime.instance_id {
                    continue;
                }
                if !is_valid_instance_id(&instance_id) {
                    runtime.record_error(format!("对端 {instance_id} 的实例 id 格式非法，已跳过"));
                    continue;
                }
                let Some(room) = txt.get_property_val_str("room").map(str::to_string) else {
                    continue;
                };
                if room != runtime.settings.room {
                    continue;
                }
                let version = txt
                    .get_property_val_str("v")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(0);
                if version != PROTOCOL_VERSION {
                    runtime.record_error(format!(
                        "对端 {} 协议版本 {} 与本机 {} 不一致，已跳过",
                        txt.get_property_val_str("name").unwrap_or(&instance_id),
                        version,
                        PROTOCOL_VERSION
                    ));
                    continue;
                }
                let address = pick_address(
                    service.get_addresses().iter().map(|ip| ip.to_ip_addr()),
                    service.port,
                );
                let Some(address) = address else { continue };
                let fullname = service.fullname.clone();
                let peer = Peer {
                    instance_id,
                    name: txt.get_property_val_str("name").unwrap_or("").to_string(),
                    address,
                };
                let inserted = runtime
                    .peers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(fullname, peer);
                if inserted.is_none() {
                    // 新对端出现：立即对账，让它拿到我们的全量、我们拿到它的。
                    runtime.push_job(Job::SyncAll);
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                runtime
                    .peers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&fullname);
            }
            Ok(_) => {}
            Err(mdns_sd::RecvTimeoutError::Timeout) => {}
            Err(mdns_sd::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn pick_address<'a>(addresses: impl Iterator<Item = IpAddr>, port: u16) -> Option<SocketAddr> {
    let mut fallback: Option<IpAddr> = None;
    for address in addresses {
        match address {
            IpAddr::V4(v4) if !v4.is_link_local() => return Some(SocketAddr::new(address, port)),
            IpAddr::V4(_) => fallback = Some(address),
            IpAddr::V6(_) => {
                if fallback.is_none() {
                    fallback = Some(address)
                }
            }
        }
    }
    fallback.map(|address| SocketAddr::new(address, port))
}

// ---------------------------------------------------------------------------
// HTTP 端点
// ---------------------------------------------------------------------------

#[cfg(test)]
fn json_header() -> Header {
    Header::from_bytes(
        &b"Content-Type"[..],
        &b"application/json; charset=utf-8"[..],
    )
    .expect("static header")
}

fn info_payload(runtime: &Runtime) -> serde_json::Value {
    let repositories: Vec<serde_json::Value> = runtime
        .registered_snapshot()
        .iter()
        .map(|repo| serde_json::json!({ "identity": repo.identities.first(), "identities": repo.identities, "name": repo.name }))
        .collect();
    serde_json::json!({
        "app": "branchline",
        "protocol": PROTOCOL_VERSION,
        "instanceId": runtime.instance_id,
        "name": runtime.settings.effective_display_name(&runtime.instance_id),
        "room": runtime.settings.room,
        "repositories": repositories,
    })
}

/// 路由错误：(HTTP 状态码, 给对端看的说明)。
type RouteError = (u16, String);

fn route_error(status: u16, message: impl Into<String>) -> RouteError {
    (status, message.into())
}

fn encode_payload(payload: &SyncPayload) -> Result<ApiResponse, RouteError> {
    let value = serde_json::to_value(payload)
        .map_err(|error| route_error(500, format!("encode failed: {error}")))?;
    Ok(ApiResponse::json(200, &value))
}

/// 一次 POST 的请求体：对端实例 + 它当前的全量线程与墓碑。
#[derive(Serialize, Deserialize)]
struct SyncPayload {
    #[serde(rename = "instanceId")]
    instance_id: String,
    #[serde(default)]
    threads: Vec<ReviewThread>,
    #[serde(default)]
    tombstones: Vec<ReviewTombstone>,
}

impl SyncPayload {
    fn of(instance_id: &str, store: &review::ReviewStoreFile) -> Self {
        Self {
            instance_id: instance_id.to_string(),
            threads: store.threads.clone(),
            tombstones: store.tombstones.clone(),
        }
    }
}

fn body_too_large(len: usize) -> bool {
    len > MAX_BODY_BYTES
}

/// 关掉「局域网同步」后，同步端点整体不再对局域网开放。局域网接口没有鉴权，开着就等于
/// 把评论的读写交给同网段任何主机，所以开关必须真的切断路由。中继转发的请求（trusted）
/// 由中继的团队令牌鉴权，不受这个开关影响。
fn sync_endpoint_rejected(settings_enabled: bool, trusted: bool, path: &str) -> bool {
    !trusted && !settings_enabled && path.starts_with(PATH_PREFIX)
}

/// 局域网端点与中继共用的路由：`/branchline/review/v1/*` 同步协议 + `/branchline/review/web/*` 页面与 API。
fn dispatch(runtime: &Runtime, request: &ApiRequest) -> ApiResponse {
    if sync_endpoint_rejected(runtime.settings.enabled, request.trusted, &request.path) {
        return ApiResponse::error(404, "not found");
    }
    let response = if let Some(prefix) = request.path.strip_prefix(PATH_PREFIX) {
        route_sync(runtime, request, prefix)
    } else if request.path.starts_with(web::WEB_PREFIX) {
        route_web(runtime, request)
    } else {
        Err(route_error(404, "not found"))
    };
    match response {
        Ok(response) => response,
        Err((status, message)) => ApiResponse::error(status, message),
    }
}

/// 同步请求体的体量与墓碑校验。墓碑没有上限时，对端可以用一堆垃圾 id 把合并拖成
/// O(N×M)，也能靠不可解析的 deletedAt 压制掉本地全部线程。
fn validate_sync_payload(payload: &SyncPayload) -> Result<(), RouteError> {
    if payload.threads.len() > review::MAX_THREADS {
        return Err(route_error(413, "too many threads"));
    }
    if payload.tombstones.len() > review::MAX_TOMBSTONES {
        return Err(route_error(413, "too many tombstones"));
    }
    if payload
        .tombstones
        .iter()
        .any(|item| !review::is_valid_tombstone(item))
    {
        return Err(route_error(400, "invalid tombstone"));
    }
    Ok(())
}

fn route_sync(
    runtime: &Runtime,
    request: &ApiRequest,
    prefix: &str,
) -> Result<ApiResponse, RouteError> {
    let method = request.method.as_str();
    if prefix == "/info" {
        return if method == "GET" {
            Ok(ApiResponse::json(200, &info_payload(runtime)))
        } else {
            Err(route_error(405, "method not allowed"))
        };
    }
    let Some(identity) = prefix.strip_prefix("/repos/") else {
        return Err(route_error(404, "not found"));
    };
    let identity = identity.trim_end_matches('/');
    if identity.is_empty() || !identity.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(route_error(404, "not found"));
    }
    let Some(repository) = runtime.find_by_identity(identity) else {
        return Err(route_error(404, "unknown repository"));
    };
    match method {
        "GET" => {
            let store = review::read_store(&repository.path)
                .map_err(|error| route_error(500, format!("store unavailable: {error}")))?;
            encode_payload(&SyncPayload::of(&runtime.instance_id, &store))
        }
        "POST" => {
            if body_too_large(request.body.len()) {
                return Err(route_error(413, "payload too large"));
            }
            let payload: SyncPayload = serde_json::from_slice(&request.body)
                .map_err(|error| route_error(400, format!("invalid payload: {error}")))?;
            validate_sync_payload(&payload)?;
            let (store, changed) =
                review::merge_remote_store(&repository.path, payload.threads, payload.tombstones)
                    .map_err(|error| route_error(500, format!("store unavailable: {error}")))?;
            if changed {
                // 把合并结果继续传播给其他对端（含发送方，届时为无变化）。
                runtime.notify_change(&repository.path);
            }
            encode_payload(&SyncPayload::of(&runtime.instance_id, &store))
        }
        _ => Err(route_error(405, "method not allowed")),
    }
}

fn route_web(runtime: &Runtime, request: &ApiRequest) -> Result<ApiResponse, RouteError> {
    if !runtime.settings.web_review_enabled {
        return Err(route_error(404, "not found"));
    }
    if let Some(asset) = web::static_asset(&request.path) {
        return if request.method == "GET" {
            Ok(asset)
        } else {
            Err(route_error(405, "method not allowed"))
        };
    }
    if !request.path.starts_with(web::API_PREFIX) {
        return Err(route_error(404, "not found"));
    }
    if !web::is_authorized(request, &runtime.web_review_token) {
        return Err(route_error(403, "invalid token"));
    }
    let reviews_dir = review::reviews_directory()
        .map_err(|error| route_error(500, format!("store unavailable: {error}")))?;
    let on_change = |path: &str| runtime.notify_change(path);
    let context = web::WebContext {
        reviews_dir: &reviews_dir,
        repositories: runtime.registered_snapshot(),
        on_change: &on_change,
    };
    Ok(web::handle_api(request, &context))
}

fn content_type_header(response: &ApiResponse) -> Header {
    Header::from_bytes(&b"Content-Type"[..], response.content_type.as_bytes())
        .expect("content type header")
}

/// tiny_http 适配器：把 `Request` 拍平成传输无关的 `ApiRequest`，再把 `ApiResponse` 写回。
fn handle_request(runtime: &Runtime, mut request: Request) {
    let (path, query) = web::parse_url(request.url());
    let headers: Vec<(String, String)> = request
        .headers()
        .iter()
        .map(|header| (header.field.to_string(), header.value.to_string()))
        .collect();
    let method = request.method().as_str().to_string();
    let body = if request.body_length().unwrap_or(0) > MAX_BODY_BYTES {
        None
    } else {
        let mut buffer = Vec::new();
        match request
            .as_reader()
            .take(MAX_BODY_BYTES as u64 + 1)
            .read_to_end(&mut buffer)
        {
            Ok(_) => Some(buffer),
            Err(_) => None,
        }
    };
    let api_request = ApiRequest {
        method,
        path,
        query,
        headers,
        body: body.clone().unwrap_or_default(),
        trusted: false,
    };
    let response = match body {
        Some(_) if !body_too_large(api_request.body.len()) => dispatch(runtime, &api_request),
        Some(_) => ApiResponse::error(413, "payload too large"),
        None => ApiResponse::error(400, "read body failed"),
    };
    let builder = Response::new(
        StatusCode(response.status),
        vec![content_type_header(&response)],
        std::io::Cursor::new(response.body),
        None,
        None,
    );
    let _ = request.respond(builder);
}

/// 单线程接受连接；每个请求同步处理（请求体上限 32 MiB，局域网内耗时可接受）。
fn http_loop(runtime: Arc<Runtime>) {
    let _guard = ThreadGuard::enter(&runtime);
    while runtime.running.load(Ordering::SeqCst) {
        match runtime.server.recv_timeout(Duration::from_millis(300)) {
            Ok(Some(request)) => handle_request(&runtime, request),
            Ok(None) => {}
            Err(error) => {
                runtime.record_error(format!("同步端点异常：{error}"));
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP 客户端（标准库 TcpStream，Connection: close）
// ---------------------------------------------------------------------------

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "chunked 编码不完整".to_string())?;
        let header = String::from_utf8_lossy(&data[..line_end]).to_string();
        let size_text = header.split(';').next().unwrap_or("").trim();
        let size =
            usize::from_str_radix(size_text, 16).map_err(|_| "chunked 长度无效".to_string())?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(body);
        }
        if data.len() < size {
            return Err("chunked 数据不足".to_string());
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "响应缺少头部结束标记".to_string())?;
    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = head.lines();
    let status_line = lines.next().ok_or_else(|| "响应缺少状态行".to_string())?;
    let mut parts = status_line.splitn(3, ' ');
    let _version = parts.next().unwrap_or("");
    let status: u16 = parts
        .next()
        .unwrap_or("")
        .parse()
        .map_err(|_| "响应状态码无效".to_string())?;
    let mut chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            } else if name == "content-length" {
                content_length = value.parse().ok();
            }
        }
    }
    let body = &raw[header_end + 4..];
    if chunked {
        return Ok((status, decode_chunked(body)?));
    }
    if let Some(length) = content_length {
        return Ok((status, body[..length.min(body.len())].to_vec()));
    }
    Ok((status, body.to_vec()))
}

fn host_header(address: SocketAddr) -> String {
    match address.ip() {
        IpAddr::V6(ip) => format!("[{ip}]:{}", address.port()),
        IpAddr::V4(ip) => format!("{ip}:{}", address.port()),
    }
}

/// 读满 `limit` 字节或到 EOF，超出即报错；`deadline` 是整个读取过程的总时限。
///
/// 不能用 `read_to_end`：它会把对端发来的任意长度响应整个读进内存，等读完再判长度
/// 等于没判；对端只要慢慢滴数据，就能把同步线程一直挂住。
fn read_capped(stream: &mut TcpStream, limit: usize, deadline: Instant) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| "读取响应超时".to_string())?;
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|error| format!("设置读超时失败：{error}"))?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                if raw.len() + count > limit {
                    return Err("响应体过大".to_string());
                }
                raw.extend_from_slice(&chunk[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err("读取响应超时".to_string())
            }
            Err(error) => return Err(format!("读取响应失败：{error}")),
        }
    }
    Ok(raw)
}

fn http_json(
    address: SocketAddr,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), String> {
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .map_err(|error| format!("连接 {} 失败：{error}", host_header(address)))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|error| format!("设置读超时失败：{error}"))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|error| format!("设置写超时失败：{error}"))?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json\r\n",
        host_header(address)
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(bytes) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            bytes.len()
        ));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|error| format!("发送请求失败：{error}"))?;
    if let Some(bytes) = body {
        stream
            .write_all(bytes)
            .map_err(|error| format!("发送请求体失败：{error}"))?;
    }
    let raw = read_capped(&mut stream, MAX_BODY_BYTES * 2, Instant::now() + IO_TIMEOUT)?;
    parse_http_response(&raw)
}

#[derive(Deserialize)]
struct PeerInfo {
    #[serde(default, rename = "instanceId")]
    instance_id: Option<String>,
    #[serde(default)]
    room: Option<String>,
    #[serde(default)]
    repositories: Vec<PeerRepository>,
}

#[derive(Deserialize)]
struct PeerRepository {
    #[serde(default)]
    identities: Vec<String>,
}

/// 一次同步请求的传输方式：局域网直连（mDNS 发现 / 手动对端）或经中继转发到对端实例。
enum Transport {
    Lan(SocketAddr),
    Hub(String),
}

impl Transport {
    fn json(
        &self,
        runtime: &Runtime,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String> {
        match self {
            Transport::Lan(address) => http_json(*address, method, path, headers, body),
            Transport::Hub(instance_id) => {
                let hub = runtime.hub_link().ok_or("中继未连接")?;
                let (path, query) = web::parse_url(path);
                let request = ApiRequest {
                    method: method.to_string(),
                    path,
                    query,
                    headers: headers
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect(),
                    body: body.map(|body| body.to_vec()).unwrap_or_default(),
                    trusted: false,
                };
                let response = hub.request(Some(instance_id), request)?;
                Ok((response.status, response.body))
            }
        }
    }
}

/// 本次同步可达的对端清单：(显示名, 传输方式, 无法解析的错误)。
/// mDNS 对端 + 手动对端（去重、按地址跳过已发现的）+ 中继上的同团队桌面端。
fn sync_transports(runtime: &Runtime) -> (Vec<(String, Transport)>, Vec<String>) {
    let mut list: Vec<(String, Transport)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let peers: Vec<Peer> = {
        let peers = runtime.peers.lock().unwrap_or_else(|p| p.into_inner());
        let mut peers: Vec<Peer> = peers.values().cloned().collect();
        peers.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        peers
    };
    let mut known: HashSet<SocketAddr> = peers.iter().map(|peer| peer.address).collect();
    for peer in peers {
        list.push((peer.name.clone(), Transport::Lan(peer.address)));
    }
    for entry in &runtime.settings.manual_peers {
        match entry
            .trim()
            .to_socket_addrs()
            .ok()
            .and_then(|mut addresses| addresses.next())
        {
            Some(address) => {
                if known.insert(address) {
                    list.push((entry.trim().to_string(), Transport::Lan(address)));
                }
            }
            None => errors.push(format!("手动对端 {entry}：无法解析地址")),
        }
    }
    if let Some(hub) = runtime.hub_link() {
        if hub.connected() {
            for peer in hub.peers() {
                if !is_valid_instance_id(&peer.instance_id) {
                    continue;
                }
                let name = if peer.name.trim().is_empty() {
                    format!("中继·{}", short_id(&peer.instance_id, 8))
                } else {
                    format!("中继·{}", peer.name)
                };
                list.push((name, Transport::Hub(peer.instance_id)));
            }
        }
    }
    (list, errors)
}

fn sync_repository(runtime: &Runtime, repository: &RegisteredRepository) -> LanReviewSyncReport {
    let mut report = LanReviewSyncReport {
        repository_path: repository.path.clone(),
        identities: repository.identities.clone(),
        peers: 0,
        reached: 0,
        changed: false,
        errors: Vec::new(),
    };
    let (transports, mut errors) = sync_transports(runtime);
    report.errors.append(&mut errors);
    if transports.is_empty() {
        if !report.errors.is_empty() {
            runtime.record_error(report.errors.join("；"));
        }
        return report;
    }
    let store = match review::read_store(&repository.path) {
        Ok(store) => store,
        Err(error) => {
            report.errors.push(error.to_string());
            return report;
        }
    };
    let payload = SyncPayload {
        instance_id: runtime.instance_id.clone(),
        threads: store.threads,
        tombstones: store.tombstones,
    };
    let body = match serde_json::to_vec(&payload) {
        Ok(body) => body,
        Err(error) => {
            report.errors.push(format!("序列化失败：{error}"));
            return report;
        }
    };
    for (peer_name, transport) in &transports {
        // 停止过程中不要再发起新请求：否则旧运行时的线程会在端口已被新运行时占用后
        // 继续读写，甚至把已经停掉的端点当成可达对端。
        if !runtime.running.load(Ordering::SeqCst) {
            break;
        }
        report.peers += 1;
        let info_path = format!("{PATH_PREFIX}/info");
        let info = match transport.json(runtime, "GET", &info_path, &[], None) {
            Ok((200, bytes)) => serde_json::from_slice::<PeerInfo>(&bytes).ok(),
            Ok((status, _)) => {
                report
                    .errors
                    .push(format!("{peer_name}：/info 返回 {status}"));
                None
            }
            Err(error) => {
                report.errors.push(format!("{peer_name}：{error}"));
                None
            }
        };
        let Some(info) = info else { continue };
        // 手动对端填了自己：/info 会暴露实例 id，直接跳过。
        if info.instance_id.as_deref() == Some(runtime.instance_id.as_str()) {
            report.peers -= 1;
            continue;
        }
        // 房间是"和谁同步"的筛选条件（mDNS 已在发现层过滤；手动对端与中继对端在这里比对），
        // 不是鉴权——服务端不再校验房间头，理由见模块文档。
        if info.room.as_deref().unwrap_or("") != runtime.settings.room {
            continue;
        }
        report.reached += 1;
        let shared: Vec<String> = repository
            .identities
            .iter()
            .filter(|identity| {
                info.repositories
                    .iter()
                    .any(|repo| repo.identities.contains(identity))
            })
            .cloned()
            .collect();
        let Some(identity) = shared.first() else {
            continue;
        };
        let path = format!("{PATH_PREFIX}/repos/{identity}");
        match transport.json(
            runtime,
            "POST",
            &path,
            &[(ROOM_HEADER, runtime.settings.room.as_str())],
            Some(&body),
        ) {
            Ok((200, bytes)) => match serde_json::from_slice::<SyncPayload>(&bytes) {
                Ok(response) => match review::merge_remote_store(
                    &repository.path,
                    response.threads,
                    response.tombstones,
                ) {
                    Ok((_store, changed)) => {
                        if changed {
                            report.changed = true;
                            runtime.emit_threads_changed(&repository.path);
                            // 从该对端学到的新内容再传播给其他对端。
                            runtime.push_job(Job::Push(repository.path.clone()));
                        }
                    }
                    Err(error) => report
                        .errors
                        .push(format!("{peer_name}：合并失败：{error}")),
                },
                Err(error) => report
                    .errors
                    .push(format!("{peer_name}：响应无法解析：{error}")),
            },
            Ok((status, bytes)) => report.errors.push(format!(
                "{peer_name}：{} 返回 {status} {}",
                path,
                String::from_utf8_lossy(&bytes)
                    .chars()
                    .take(120)
                    .collect::<String>()
            )),
            Err(error) => report.errors.push(format!("{peer_name}：{error}")),
        }
    }
    if report.errors.is_empty() {
        runtime.record_sync();
    } else {
        runtime.record_error(report.errors.join("；"));
    }
    report
}

fn sync_all(runtime: &Runtime) {
    for repository in runtime.registered_snapshot() {
        if !runtime.running.load(Ordering::SeqCst) {
            break;
        }
        sync_repository(runtime, &repository);
    }
}

// ---------------------------------------------------------------------------
// 工作线程（去抖推送 + 周期对账）
// ---------------------------------------------------------------------------

/// 后台任务循环：推送按仓库去重并做去抖合并；空闲超过 RECONCILE_INTERVAL 做一次全量对账。
fn job_loop(runtime: Arc<Runtime>, jobs: Receiver<Job>) {
    let _guard = ThreadGuard::enter(&runtime);
    loop {
        let first = match jobs.recv_timeout(RECONCILE_INTERVAL) {
            Ok(job) => job,
            Err(RecvTimeoutError::Timeout) => {
                if !runtime.running.load(Ordering::SeqCst) {
                    break;
                }
                sync_all(&runtime);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut pending = PendingJobs::default();
        if pending.absorb(first) {
            break;
        }
        std::thread::sleep(PUSH_DEBOUNCE);
        loop {
            match jobs.try_recv() {
                Ok(job) => {
                    if pending.absorb(job) {
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if pending.stop || !runtime.running.load(Ordering::SeqCst) {
            break;
        }
        if pending.sync_all {
            sync_all(&runtime);
            continue;
        }
        for path in pending.pushes {
            if !runtime.running.load(Ordering::SeqCst) {
                break;
            }
            let repository = runtime
                .repositories
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&path)
                .cloned();
            if let Some(repository) = repository {
                sync_repository(&runtime, &repository);
            }
        }
    }
}

/// 去抖窗口内攒下的任务。
#[derive(Default)]
struct PendingJobs {
    pushes: Vec<String>,
    sync_all: bool,
    stop: bool,
}

impl PendingJobs {
    /// 返回 true 表示收到停止指令。
    fn absorb(&mut self, job: Job) -> bool {
        match job {
            Job::Push(path) => {
                if !self.pushes.contains(&path) {
                    self.pushes.push(path);
                }
                false
            }
            Job::SyncAll => {
                self.sync_all = true;
                false
            }
            Job::Stop => {
                self.stop = true;
                true
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 设置应用 / 命令包装（由 lib.rs 注册）
// ---------------------------------------------------------------------------

fn disabled_status(persisted: &PersistedState) -> LanReviewStatus {
    LanReviewStatus {
        enabled: false,
        instance_id: persisted.instance_id.clone(),
        display_name: persisted
            .settings
            .effective_display_name(&persisted.instance_id),
        room: persisted.settings.room.clone(),
        port: persisted.settings.port,
        bound_address: None,
        peers: Vec::new(),
        registered_repositories: Vec::new(),
        last_sync_at: None,
        last_error: None,
        web_review_enabled: false,
        web_review_token: persisted.web_review_token.clone(),
        share_links: Vec::new(),
        hub_links: Vec::new(),
        hub_url: String::new(),
        hub_connected: false,
        hub_error: None,
        hub_peers: Vec::new(),
        manual_peers: persisted.settings.manual_peers.clone(),
    }
}

fn load_state() -> Result<(PersistedState, Option<Arc<Runtime>>), CommandError> {
    let mut persisted = load_persisted()?;
    let mut dirty = false;
    if persisted.instance_id.trim().is_empty() {
        persisted.instance_id = random_hex_id();
        dirty = true;
    }
    // 旧版本用可预测的 random_hex_id 当分享令牌：发现即轮换，否则历史链接永久有效。
    if !persisted.web_review_token.is_empty() && !is_strong_web_token(&persisted.web_review_token) {
        persisted.web_review_token = random_web_token()?;
        dirty = true;
    }
    if dirty {
        save_persisted(&persisted)?;
    }
    let runtime = current_runtime();
    Ok((persisted, runtime))
}

/// 让运行时与设置保持一致：设置已启用但尚未运行（应用启动、上次启动失败）时尝试拉起。
fn ensure_runtime(
    app: &AppHandle,
    persisted: &PersistedState,
) -> Result<Option<Arc<Runtime>>, CommandError> {
    with_runtime_lifecycle(|| ensure_runtime_locked(app, persisted))
}

/// `ensure_runtime` 的持锁实现：调用方必须已持有 `RUNTIME_LIFECYCLE`。
fn ensure_runtime_locked(
    app: &AppHandle,
    persisted: &PersistedState,
) -> Result<Option<Arc<Runtime>>, CommandError> {
    if !persisted.settings.requires_runtime() {
        return Ok(None);
    }
    ensure_singleton_locked(&STATE_RUNTIME, || start_runtime(app.clone(), persisted)).map(Some)
}

fn status_for(persisted: &PersistedState, runtime: Option<Arc<Runtime>>) -> LanReviewStatus {
    runtime
        .map(|runtime| runtime.status())
        .unwrap_or_else(|| disabled_status(persisted))
}

/// 应用启动时调用：按持久化设置自动拉起局域网同步（失败只记录，不打断启动）。
pub fn bootstrap(app: &AppHandle) {
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("branchline-review-lan-bootstrap".to_string())
        .spawn(move || {
            match load_state().and_then(|(persisted, _)| ensure_runtime(&app, &persisted)) {
                Ok(runtime) => emit_lan_changed(&app, runtime.is_some()),
                Err(error) => {
                    if let Ok(persisted) = load_persisted() {
                        let _ = persisted;
                    }
                    if let Ok(mut persisted) = load_persisted() {
                        persisted.settings.enabled = false;
                        let _ = save_persisted(&persisted);
                    }
                    eprintln!("branchline: 局域网评论同步未能在启动时启用：{error}");
                }
            }
        });
}

fn emit_lan_changed(app: &AppHandle, enabled: bool) {
    let _ = app.emit(EVENT_LAN_CHANGED, serde_json::json!({ "enabled": enabled }));
}

fn load_recent_repositories() -> Vec<String> {
    load_persisted()
        .map(|state| state.recent_repositories)
        .unwrap_or_default()
}

fn persist_repositories(
    persisted: &mut PersistedState,
    paths: &[String],
) -> Result<(), CommandError> {
    let mut recent = persisted.recent_repositories.clone();
    for path in paths {
        recent.retain(|item| item != path);
        recent.push(path.clone());
    }
    while recent.len() > MAX_RECENT_REPOSITORIES {
        recent.remove(0);
    }
    persisted.recent_repositories = recent;
    save_persisted(persisted)
}

fn task_error(action: &str, error: impl std::fmt::Display) -> CommandError {
    lan_error("review.lanUnavailable", format!("{action}失败：{error}"))
}

#[tauri::command]
pub async fn load_lan_review_settings() -> Result<LanReviewSettings, CommandError> {
    tauri::async_runtime::spawn_blocking(move || Ok(load_persisted()?.settings))
        .await
        .map_err(|error| task_error("读取局域网同步设置", error))?
}

/// 保存设置并即时生效：需要端点的任一开关（局域网 / Web / 中继）开启 → 保证运行时在跑；
/// 全部关闭 → 停止；任一字段变化 → 重启运行时（mDNS 重注册、中继重连、端口重绑，
/// 百毫秒级；浏览器访客期间的轮询会自动重试）。
#[tauri::command]
pub async fn save_lan_review_settings(
    app: AppHandle,
    settings: LanReviewSettings,
) -> Result<LanReviewStatus, CommandError> {
    settings.validate()?;
    tauri::async_runtime::spawn_blocking(move || {
        let (mut persisted, _) = load_state()?;
        let previous = persisted.settings.clone();
        persisted.settings = settings.clone();
        if settings.web_review_enabled && persisted.web_review_token.trim().is_empty() {
            persisted.web_review_token = random_web_token()?;
        }
        // 启停全程持锁：否则并发的状态读取 / 登记仓库会在"已停未启"的空档里各自拉起一个
        // 运行时，端口被先启动的占住，后启动的退让到临时端口。
        with_runtime_lifecycle(|| -> Result<(), CommandError> {
            // 锁内重读：load_state 拿到的运行时可能已被别的命令换掉。
            let current = current_runtime();
            let needs_restart = current.is_some() && previous != settings;
            if settings.requires_runtime() {
                if needs_restart {
                    if let Some(runtime) = current {
                        // 停不掉就整体放弃：既不落盘新设置，也不重启，避免端口漂移。
                        stop_runtime(runtime)?;
                    }
                    replace_runtime(None);
                }
                save_persisted(&persisted)?;
                ensure_runtime_locked(&app, &persisted)?;
            } else {
                if let Some(runtime) = current {
                    stop_runtime(runtime)?;
                }
                replace_runtime(None);
                save_persisted(&persisted)?;
            }
            Ok(())
        })?;
        let status = status_for(&persisted, current_runtime());
        emit_lan_changed(
            &app,
            status.enabled || status.web_review_enabled || !status.hub_url.is_empty(),
        );
        Ok(status)
    })
    .await
    .map_err(|error| task_error("应用局域网同步设置", error))?
}

#[tauri::command]
pub async fn get_lan_review_status(app: AppHandle) -> Result<LanReviewStatus, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let (persisted, _) = load_state()?;
        let runtime = ensure_runtime(&app, &persisted)?;
        Ok(status_for(&persisted, runtime))
    })
    .await
    .map_err(|error| task_error("读取局域网同步状态", error))?
}

/// 登记仓库（计算身份）；未启用时为空操作但记住路径，启用后自动登记。重复登记幂等，身份变化时更新。
/// 指定仓库（None = 全部）的 Web 审查页分享链接；Web 页未开启时返回空列表。
#[tauri::command]
pub fn get_lan_review_share_links(
    repository_path: Option<String>,
) -> Result<Vec<String>, CommandError> {
    let runtime = load_state()?.1;
    let Some(runtime) = runtime else {
        return Ok(Vec::new());
    };
    if !runtime.settings.web_review_enabled {
        return Ok(Vec::new());
    }
    Ok(runtime.links_for(repository_path.as_deref()))
}

#[tauri::command]
pub async fn lan_review_register_repository(
    app: AppHandle,
    repository_path: String,
) -> Result<Vec<String>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let (mut persisted, _) = load_state()?;
        persist_repositories(&mut persisted, &[repository_path.clone()])?;
        let Some(runtime) = ensure_runtime(&app, &persisted)? else {
            return Ok(Vec::new());
        };
        let identities = repository_identities(&repository_path).map_err(|error| {
            CommandError::new("review.lanUnavailable")
                .param("repositoryPath", repository_path.clone())
                .detail(error)
        })?;
        runtime.register_repository(&repository_path, identities.clone());
        runtime.push_job(Job::Push(repository_path));
        Ok(identities)
    })
    .await
    .map_err(|error| task_error("登记仓库", error))?
}

/// 立即同步：指定仓库（未登记则先登记）或全部已登记仓库。未启用时返回 `review.lanUnavailable`。
#[tauri::command]
pub async fn lan_review_sync_now(
    app: AppHandle,
    repository_path: Option<String>,
) -> Result<Vec<LanReviewSyncReport>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let (mut persisted, _) = load_state()?;
        let runtime = ensure_runtime(&app, &persisted)?
            .ok_or_else(|| CommandError::new("review.lanUnavailable").detail("局域网同步未启用"))?;
        if let Some(path) = repository_path.as_ref() {
            persist_repositories(&mut persisted, std::slice::from_ref(path))?;
            let registered = runtime
                .repositories
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(path);
            if !registered {
                let identities = repository_identities(path).map_err(|error| {
                    CommandError::new("review.lanUnavailable")
                        .param("repositoryPath", path.clone())
                        .detail(error)
                })?;
                runtime.register_repository(path, identities);
            }
        }
        let repositories = match repository_path.as_ref() {
            Some(path) => runtime
                .repositories
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(path)
                .cloned()
                .into_iter()
                .collect(),
            None => runtime.registered_snapshot(),
        };
        Ok(repositories
            .iter()
            .map(|repo| sync_repository(&runtime, repo))
            .collect())
    })
    .await
    .map_err(|error| task_error("同步评论", error))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_remote_urls_to_the_same_identity() {
        let cases = [
            "git@github.com:ViewWay/mySmartGit.git",
            "https://github.com/ViewWay/mySmartGit.git/",
            "https://user:token@GitHub.com:443/ViewWay/mySmartGit",
            "ssh://git@github.com:22/ViewWay/mySmartGit.git",
        ];
        let normalized: Vec<String> = cases.iter().map(|url| normalize_remote_url(url)).collect();
        assert!(
            normalized
                .iter()
                .all(|value| *value == "github.com/viewway/mysmartgit"),
            "{normalized:?}"
        );
        assert_eq!(
            normalize_remote_url("git://code.org:9418/team/repo.git"),
            "code.org/team/repo"
        );
        assert_eq!(
            normalize_remote_url("/Volumes/Data/repos/demo/.git"),
            "path:volumes/data/repos/demo"
        );
        assert_eq!(
            normalize_remote_url("https://gitlab.com:8443/a/b.git"),
            "gitlab.com:8443/a/b"
        );
    }

    #[test]
    fn identities_depend_on_roots_and_remotes() {
        let a = compute_identities(
            &["aaa".to_string()],
            &[("origin".to_string(), "git@x.org:a/b.git".to_string())],
        );
        let b = compute_identities(
            &["aaa".to_string()],
            &[("upstream".to_string(), "https://x.org/a/b".to_string())],
        );
        assert_eq!(a, b, "同一远端的不同写法应得到相同身份集合");
        let c = compute_identities(&["bbb".to_string()], &[]);
        assert_ne!(a, c);
        let duplicate = compute_identities(
            &[],
            &[
                ("o".to_string(), "x.org:a/b".to_string()),
                ("u".to_string(), "https://x.org/a/b.git".to_string()),
            ],
        );
        assert_eq!(duplicate.len(), 1, "重复远端去重");
    }

    #[test]
    fn parses_http_responses_with_and_without_chunks() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n{\"a\":1}x";
        assert_eq!(parse_http_response(plain), Ok((200, b"{\"a\":1}".to_vec())));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;ext=1\r\nde\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(chunked), Ok((200, b"abcde".to_vec())));
        let no_length = b"HTTP/1.1 404 Not Found\r\n\r\nnope";
        assert_eq!(parse_http_response(no_length), Ok((404, b"nope".to_vec())));
        assert!(parse_http_response(b"garbage").is_err());
    }

    #[test]
    fn host_header_brackets_ipv6() {
        let v6: SocketAddr = "[fd00::1]:41952".parse().unwrap();
        let v4: SocketAddr = "192.168.1.9:41952".parse().unwrap();
        assert_eq!(host_header(v6), "[fd00::1]:41952");
        assert_eq!(host_header(v4), "192.168.1.9:41952");
    }

    #[test]
    fn validates_settings() {
        let mut settings = LanReviewSettings {
            enabled: true,
            ..LanReviewSettings::default()
        };
        assert!(settings.validate().is_ok());
        settings.display_name = "x".repeat(65);
        assert_eq!(
            settings.validate().unwrap_err().code,
            "review.lanSettingsInvalid"
        );
        settings.display_name = "dev\n".to_string();
        assert!(settings.validate().is_err());
        assert_eq!(settings.effective_display_name("abcdef12"), "dev");
        assert_eq!(
            LanReviewSettings::default().effective_display_name("abcdef12"),
            "Branchline-abcdef"
        );
    }

    #[test]
    fn picks_non_link_local_ipv4_first() {
        let addresses = vec![
            "fe80::1".parse::<IpAddr>().unwrap(),
            "169.254.10.10".parse::<IpAddr>().unwrap(),
            "192.168.1.20".parse::<IpAddr>().unwrap(),
        ];
        assert_eq!(
            pick_address(addresses.into_iter(), 1234),
            Some("192.168.1.20:1234".parse().unwrap())
        );
        let only_v6 = vec!["fe80::1".parse::<IpAddr>().unwrap()];
        assert_eq!(
            pick_address(only_v6.into_iter(), 80),
            Some("[fe80::1]:80".parse().unwrap())
        );
        assert_eq!(pick_address(std::iter::empty(), 80), None);
    }

    #[test]
    fn service_properties_carry_protocol_fields() {
        let settings = LanReviewSettings {
            enabled: true,
            display_name: " 阿明 ".to_string(),
            room: "core".to_string(),
            port: 1,
            ..LanReviewSettings::default()
        };
        let properties = service_properties(&settings, "0123456789abcdef");
        assert_eq!(properties.get("v").map(String::as_str), Some("1"));
        assert_eq!(
            properties.get("id").map(String::as_str),
            Some("0123456789abcdef")
        );
        assert_eq!(properties.get("name").map(String::as_str), Some("阿明"));
        assert_eq!(properties.get("room").map(String::as_str), Some("core"));
    }

    /// 本机回环：tiny_http 服务端 + http_json 客户端往返，覆盖定长与分块两种响应，以及请求体/房间头透传。
    #[test]
    fn http_json_round_trips_against_a_local_server() {
        let server = Server::http(("127.0.0.1", 0)).expect("bind loopback");
        let address = server.server_addr().to_ip().expect("ip");
        let server = std::thread::spawn(move || {
            let mut seen_room = String::new();
            for mut request in server.incoming_requests() {
                let path = request.url().to_string();
                let method = request.method().as_str().to_string();
                if method == "POST" {
                    seen_room = request
                        .headers()
                        .iter()
                        .find(|header| header.field.equiv(ROOM_HEADER))
                        .map(|header| header.value.to_string())
                        .unwrap_or_default();
                    let mut body = Vec::new();
                    request
                        .as_reader()
                        .read_to_end(&mut body)
                        .expect("read body");
                    let echoed = serde_json::json!({ "len": body.len(), "room": seen_room });
                    let mut response =
                        Response::from_string(echoed.to_string()).with_header(json_header());
                    response = response.with_status_code(StatusCode(201));
                    request.respond(response).expect("respond");
                    break;
                }
                if path == "/chunked" {
                    let payload = serde_json::json!({ "chunked": true }).to_string();
                    let response = Response::new(
                        StatusCode(200),
                        vec![json_header()],
                        std::io::Cursor::new(payload.into_bytes()),
                        None,
                        None,
                    );
                    request.respond(response).expect("respond chunked");
                    continue;
                }
                request
                    .respond(
                        Response::from_string(serde_json::json!({ "path": path }).to_string())
                            .with_header(json_header()),
                    )
                    .expect("respond");
            }
        });

        let (status, bytes) =
            http_json(address, "GET", "/branchline/review/v1/info", &[], None).expect("get");
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).expect("json"),
            serde_json::json!({ "path": "/branchline/review/v1/info" })
        );

        let (status, bytes) =
            http_json(address, "GET", "/chunked", &[], None).expect("get chunked");
        assert_eq!(status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).expect("json"),
            serde_json::json!({ "chunked": true })
        );

        let (status, bytes) = http_json(
            address,
            "POST",
            "/repos/abc",
            &[(ROOM_HEADER, "core")],
            Some(br#"{"hello":1}"#),
        )
        .expect("post");
        assert_eq!(status, 201);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).expect("json"),
            serde_json::json!({ "len": 11, "room": "core" })
        );

        server.join().expect("server thread");
    }

    /// B3：关掉「局域网同步」后同步端点整体 404；中继转发的请求与 Web 审查页不受影响。
    #[test]
    fn sync_endpoints_close_when_lan_sync_is_off() {
        let info = format!("{PATH_PREFIX}/info");
        let repo = format!("{PATH_PREFIX}/repos/abc123");
        assert!(
            sync_endpoint_rejected(false, false, &info),
            "关闭后 /info 不再对局域网开放"
        );
        assert!(
            sync_endpoint_rejected(false, false, &repo),
            "关闭后读写端点不再对局域网开放"
        );
        assert!(
            !sync_endpoint_rejected(true, false, &info),
            "开启时照常服务"
        );
        assert!(
            !sync_endpoint_rejected(false, true, &info),
            "中继转发的请求由团队令牌鉴权，不受此开关影响"
        );
        assert!(
            !sync_endpoint_rejected(false, false, "/branchline/review/web/api/threads"),
            "Web 审查页由自己的开关控制"
        );
    }

    /// S3：墓碑数量与格式都必须有上限，否则对端能用垃圾数据把合并拖成 O(N×M) 或压制全部线程。
    #[test]
    fn rejects_oversized_and_malformed_sync_payloads() {
        let payload = |tombstones: Vec<ReviewTombstone>| SyncPayload {
            instance_id: "abc".to_string(),
            threads: Vec::new(),
            tombstones,
        };
        let tombstone = |id: &str, deleted_at: &str| ReviewTombstone {
            id: id.to_string(),
            deleted_at: deleted_at.to_string(),
        };
        assert!(validate_sync_payload(&payload(Vec::new())).is_ok());
        assert!(
            validate_sync_payload(&payload(vec![tombstone("x", "2027-01-01T00:00:00Z")])).is_ok()
        );
        assert_eq!(
            validate_sync_payload(&payload(vec![tombstone("x", "not a time")]))
                .unwrap_err()
                .0,
            400,
            "不可解析的 deletedAt 会让比较退化成字符串序"
        );
        assert_eq!(
            validate_sync_payload(&payload(vec![tombstone("  ", "2027-01-01T00:00:00Z")]))
                .unwrap_err()
                .0,
            400
        );
        let too_many: Vec<ReviewTombstone> = (0..=review::MAX_TOMBSTONES)
            .map(|index| tombstone(&format!("t{index}"), "2027-01-01T00:00:00Z"))
            .collect();
        assert_eq!(
            validate_sync_payload(&payload(too_many)).unwrap_err().0,
            413
        );
    }

    /// B6：外部可控的 instance_id 不能按字节截断，也不能原样进入对端列表。
    #[test]
    fn instance_ids_are_truncated_by_char_and_validated() {
        assert_eq!(short_id("0123456789abcdef", 8), "01234567");
        // 旧实现 `&id[..8]` 会在多字节字符中间切开并 panic。
        assert_eq!(short_id("abcdefg日", 8), "abcdefg日");
        assert_eq!(short_id("日abcdefg", 6), "日abcde");
        assert_eq!(
            LanReviewSettings::default().effective_display_name("abcdefg日"),
            "Branchline-abcdef"
        );

        assert!(is_valid_instance_id("0123456789abcdef"));
        assert!(is_valid_instance_id(&"a".repeat(128)));
        assert!(!is_valid_instance_id(""));
        assert!(!is_valid_instance_id(&"a".repeat(129)));
        assert!(!is_valid_instance_id("ABCDEF"), "本机只生成小写 hex");
        assert!(!is_valid_instance_id("peer-1"));
        assert!(!is_valid_instance_id("abcdefg日"));
    }

    /// S4：分享令牌是唯一凭据，必须来自系统 CSPRNG；旧的可预测 id 一律视为无效。
    #[test]
    fn web_tokens_come_from_the_system_csprng() {
        let first = random_web_token().expect("token");
        let second = random_web_token().expect("token");
        assert_eq!(first.len(), 64);
        assert!(is_strong_web_token(&first));
        assert!(is_strong_web_token(&second));
        assert_ne!(first, second);
        // 旧实现是 16 位 hex（sha256(pid·纳秒·计数器)），熵全部来自可预测量。
        assert!(!is_strong_web_token(&random_hex_id()));
        assert!(!is_strong_web_token(""));
    }

    /// S2 / B5：响应读取必须同时有长度上限与总时限。
    #[test]
    fn read_capped_stops_at_the_limit_and_at_the_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let writer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.write_all(&vec![b'x'; 64 * 1024]);
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(300));
        });
        let mut client = TcpStream::connect(address).expect("connect");
        let error =
            read_capped(&mut client, 1024, Instant::now() + Duration::from_secs(5)).unwrap_err();
        assert_eq!(error, "响应体过大", "超出上限立刻放弃，而不是读完再判");
        writer.join().expect("writer");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let writer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(600));
        });
        let mut client = TcpStream::connect(address).expect("connect");
        let started = Instant::now();
        let error = read_capped(
            &mut client,
            1024 * 1024,
            Instant::now() + Duration::from_millis(150),
        )
        .unwrap_err();
        assert_eq!(error, "读取响应超时");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "总时限必须生效"
        );
        writer.join().expect("writer");
    }

    /// B4：并发调用只能启动一次运行时，且所有调用者拿到同一个实例。
    ///
    /// `Runtime` 持有 Wry 的 `AppHandle`，单测里造不出来，所以用同构的槽位驱动
    /// `ensure_singleton_locked`；生产路径 `with_runtime_lifecycle(|| ensure_runtime_locked(..))`
    /// 的查槽 / 启动 / 写回都由被测代码执行，锁用的是真的那一把。
    #[test]
    fn concurrent_ensure_starts_exactly_one_runtime() {
        let slot = Arc::new(Mutex::new(None::<Arc<usize>>));
        let starts = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let (slot, starts, barrier) = (slot.clone(), starts.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    with_runtime_lifecycle(|| {
                        ensure_singleton_locked(&slot, || {
                            starts.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(20));
                            Ok(Arc::new(index))
                        })
                    })
                    .expect("ensure")
                })
            })
            .collect();
        let runtimes: Vec<Arc<usize>> = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect();
        assert_eq!(starts.load(Ordering::SeqCst), 1, "并发调用只能启动一次");
        assert!(
            runtimes.iter().all(|item| Arc::ptr_eq(item, &runtimes[0])),
            "所有调用者复用同一个运行时"
        );
    }

    /// B5：停止必须等后台线程真的退出；超时即失败，调用方据此放弃重启（不落盘、不换端口）。
    #[test]
    fn wait_for_threads_reports_stuck_threads() {
        let stuck = AtomicUsize::new(1);
        let started = Instant::now();
        assert!(
            !wait_for_threads(&stuck, Duration::from_millis(120)),
            "线程没退出必须报失败"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "必须真的等到超时"
        );

        let active = Arc::new(AtomicUsize::new(1));
        let counter = active.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            counter.store(0, Ordering::SeqCst);
        });
        let started = Instant::now();
        assert!(
            wait_for_threads(&active, Duration::from_secs(5)),
            "线程退出即成功"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "线程退出后立刻返回，不睡满超时"
        );
    }
}
