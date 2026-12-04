//! 应用自更新：可暂停、可断点续传的下载，验签与安装仍由官方 updater 插件完成。
//!
//! 插件自带的 `Update::download` 一次性把包流进内存，既不能暂停也无法续传；
//! 前端卸载设置面板时还会把 pending 的 Update 关掉，于是切页即中断。这里改为
//! 自己用 Range 请求把安装包落到缓存目录的 `.part` 分片，下载完再交给插件的
//! `Update::verify` / `Update::install`——签名不匹配的包永远装不上，安全边界没变。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::UpdaterExt;

/// 前端订阅的进度事件名；载荷是 `UpdateProgress`。
pub const PROGRESS_EVENT: &str = "app-update-progress";

/// 进度事件节流间隔：按 chunk 推送会把 IPC 打满，UI 也只需要十几帧。
const EMIT_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DownloadStatus {
    Idle,
    Downloading,
    Paused,
    Completed,
    Error,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub status: DownloadStatus,
    pub version: Option<String>,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub error: Option<String>,
}

impl Default for UpdateProgress {
    fn default() -> Self {
        Self {
            status: DownloadStatus::Idle,
            version: None,
            downloaded: 0,
            total: None,
            error: None,
        }
    }
}

/// 下载循环在每个 chunk 之前读一次的控制信号。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Signal {
    #[default]
    Run,
    Pause,
    Cancel,
}

#[derive(Default)]
pub struct UpdateDownloadState {
    progress: Mutex<UpdateProgress>,
    signal: Mutex<Signal>,
    running: AtomicBool,
}

impl UpdateDownloadState {
    pub fn new() -> Self {
        Self::default()
    }

    fn snapshot(&self) -> UpdateProgress {
        self.progress
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn signal(&self) -> Signal {
        self.signal
            .lock()
            .map(|guard| *guard)
            .unwrap_or(Signal::Run)
    }

    fn set_signal(&self, signal: Signal) {
        if let Ok(mut guard) = self.signal.lock() {
            *guard = signal;
        }
    }

    fn patch(&self, apply: impl FnOnce(&mut UpdateProgress)) -> UpdateProgress {
        match self.progress.lock() {
            Ok(mut guard) => {
                apply(&mut guard);
                guard.clone()
            }
            Err(_) => UpdateProgress::default(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub version: String,
    pub current_version: String,
    pub date: Option<String>,
    pub body: Option<String>,
}

/// 分片归属记录：续传与离线安装都要靠它确认「这份字节属于哪个版本的哪个地址」。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadRecord {
    version: String,
    url: String,
    target: String,
    /// 完整的更新清单，安装时用它重建 Update，避免装到一半还要联网。
    raw_json: serde_json::Value,
}

pub fn range_header(offset: u64) -> String {
    format!("bytes={offset}-")
}

/// 解析 `Content-Range: bytes 100-199/200` → (起点, 总长)；总长未知时为 None。
pub fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let start = range.split_once('-')?.0.parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((start, total))
}

/// 续传判定：只有记录与当前更新（版本 + 地址）一致才沿用已有字节。
pub fn resume_offset(record_matches: bool, existing_len: u64) -> u64 {
    if record_matches {
        existing_len
    } else {
        0
    }
}

/// 版本号与 target 会进文件名，只保留安全字符。
fn sanitize_segment(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn updates_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(|error| format!("读取缓存目录失败：{error}"))?
        .join("updates");
    fs::create_dir_all(&dir).map_err(|error| format!("创建更新目录失败：{error}"))?;
    Ok(dir)
}

fn part_path(dir: &Path, version: &str, target: &str) -> PathBuf {
    dir.join(format!(
        "{}-{}.part",
        sanitize_segment(version),
        sanitize_segment(target)
    ))
}

fn record_path(dir: &Path) -> PathBuf {
    dir.join("download.json")
}

fn read_record(path: &Path) -> Option<DownloadRecord> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn emit(app: &AppHandle, progress: &UpdateProgress) {
    let _ = app.emit(PROGRESS_EVENT, progress.clone());
}

/// 复用更新清单里的超时、代理与请求头，避免自建客户端绕开用户的网络配置。
fn download_client(update: &tauri_plugin_updater::Update) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder().user_agent("Branchline-Updater");
    if let Some(timeout) = update.timeout {
        builder = builder.timeout(timeout);
    }
    if update.no_proxy {
        builder = builder.no_proxy();
    } else if let Some(proxy) = &update.proxy {
        let proxy = reqwest::Proxy::all(proxy.as_str())
            .map_err(|error| format!("初始化下载失败：{error}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .default_headers(update.headers.clone())
        .build()
        .map_err(|error| format!("初始化下载失败：{error}"))
}

/// 打开下载流：带 Range 请求；若服务端忽略 Range 或起点对不上，就退回整包重下。
async fn open_stream(
    client: &reqwest::Client,
    url: &str,
    offset: u64,
) -> Result<(reqwest::Response, u64, Option<u64>), String> {
    let mut request = client.get(url);
    if offset > 0 {
        request = request.header(reqwest::header::RANGE, range_header(offset));
    }
    let response = request
        .send()
        .await
        .map_err(|error| format!("下载失败：{error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("下载失败：HTTP {}", status.as_u16()));
    }
    if offset == 0 {
        let total = response.content_length();
        return Ok((response, 0, total));
    }
    if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let range = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range);
        if let Some((start, total)) = range {
            if start == offset {
                return Ok((response, offset, total));
            }
        }
    }
    // 服务端没按 Range 响应：分片作废，整包重下。
    let fresh = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("下载失败：{error}"))?;
    let status = fresh.status();
    if !status.is_success() {
        return Err(format!("下载失败：HTTP {}", status.as_u16()));
    }
    let total = fresh.content_length();
    Ok((fresh, 0, total))
}

async fn run_download(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<UpdateDownloadState>();
    let updater = app
        .updater()
        .map_err(|error| format!("更新器不可用：{error}"))?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("检查更新失败：{error}"))?
        .ok_or_else(|| "没有可用的更新".to_string())?;
    let url = update.download_url.to_string();
    if update.download_url.scheme() != "https" {
        return Err("更新地址不是 HTTPS，已拒绝下载".to_string());
    }
    let dir = updates_dir(app)?;
    let part = part_path(&dir, &update.version, &update.target);
    let record_file = record_path(&dir);
    let existing = fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    let record_matches = read_record(&record_file)
        .map(|record| record.version == update.version && record.url == url)
        .unwrap_or(false);
    let wanted = resume_offset(record_matches, existing);

    let client = download_client(&update)?;
    let (mut response, offset, total) = open_stream(&client, &url, wanted).await?;
    if offset == 0 && existing > 0 {
        let _ = fs::remove_file(&part);
    }
    let record = DownloadRecord {
        version: update.version.clone(),
        url: url.clone(),
        target: update.target.clone(),
        raw_json: update.raw_json.clone(),
    };
    fs::write(
        &record_file,
        serde_json::to_vec(&record).map_err(|error| format!("写入下载记录失败：{error}"))?,
    )
    .map_err(|error| format!("写入下载记录失败：{error}"))?;

    let mut file: File = OpenOptions::new()
        .create(true)
        .write(true)
        .append(offset > 0)
        .truncate(offset == 0)
        .open(&part)
        .map_err(|error| format!("写入安装包失败：{error}"))?;

    let mut downloaded = offset;
    let mut last_emit = Instant::now();
    let mut progress = state.patch(|value| {
        value.status = DownloadStatus::Downloading;
        value.version = Some(update.version.clone());
        value.downloaded = downloaded;
        value.total = total;
        value.error = None;
    });
    emit(app, &progress);

    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("下载失败：{error}"))?
    {
        match state.signal() {
            Signal::Cancel => {
                drop(file);
                let _ = fs::remove_file(&part);
                let _ = fs::remove_file(&record_file);
                progress = state.patch(|value| *value = UpdateProgress::default());
                emit(app, &progress);
                return Ok(());
            }
            Signal::Pause => {
                file.flush()
                    .map_err(|error| format!("写入安装包失败：{error}"))?;
                progress = state.patch(|value| {
                    value.status = DownloadStatus::Paused;
                    value.downloaded = downloaded;
                });
                emit(app, &progress);
                return Ok(());
            }
            Signal::Run => {}
        }
        file.write_all(&chunk)
            .map_err(|error| format!("写入安装包失败：{error}"))?;
        downloaded += chunk.len() as u64;
        if last_emit.elapsed() >= EMIT_INTERVAL {
            progress = state.patch(|value| {
                value.downloaded = downloaded;
                value.total = total;
            });
            emit(app, &progress);
            last_emit = Instant::now();
        }
    }
    file.flush()
        .map_err(|error| format!("写入安装包失败：{error}"))?;
    drop(file);

    // 落盘后立刻验签：签名不对的包不进「可安装」状态，也不留在磁盘上。
    let bytes = fs::read(&part).map_err(|error| format!("读取安装包失败：{error}"))?;
    if let Err(error) = update.verify(&bytes) {
        let _ = fs::remove_file(&part);
        let _ = fs::remove_file(&record_file);
        return Err(format!("安装包签名校验失败：{error}"));
    }
    drop(bytes);

    progress = state.patch(|value| {
        value.status = DownloadStatus::Completed;
        value.downloaded = downloaded;
        value.total = total.or(Some(downloaded));
        value.error = None;
    });
    emit(app, &progress);
    Ok(())
}

#[tauri::command]
pub async fn check_app_update(app: AppHandle) -> Result<Option<AppUpdateInfo>, String> {
    let updater = app
        .updater()
        .map_err(|error| format!("更新器不可用：{error}"))?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("检查更新失败：{error}"))?;
    Ok(update.map(|update| AppUpdateInfo {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        date: update
            .raw_json
            .get("pub_date")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        body: update.body.clone(),
    }))
}

/// 开始或继续下载。已在下载中时是幂等的，直接回当前进度。
#[tauri::command]
pub async fn start_app_update_download(app: AppHandle) -> Result<UpdateProgress, String> {
    let state = app.state::<UpdateDownloadState>();
    if state.running.swap(true, Ordering::SeqCst) {
        return Ok(state.snapshot());
    }
    state.set_signal(Signal::Run);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<UpdateDownloadState>();
        let result = run_download(&handle).await;
        state.running.store(false, Ordering::SeqCst);
        if let Err(error) = result {
            let progress = state.patch(|value| {
                value.status = DownloadStatus::Error;
                value.error = Some(error);
            });
            emit(&handle, &progress);
        }
    });
    Ok(state.snapshot())
}

/// 暂停：下载循环在下一个 chunk 边界停下并保留分片，随时可以继续。
#[tauri::command]
pub fn pause_app_update_download(app: AppHandle) -> UpdateProgress {
    let state = app.state::<UpdateDownloadState>();
    state.set_signal(Signal::Pause);
    state.snapshot()
}

/// 取消：丢弃分片与记录，进度归零。没有任务在跑时由命令自己清理。
#[tauri::command]
pub fn cancel_app_update_download(app: AppHandle) -> Result<UpdateProgress, String> {
    let state = app.state::<UpdateDownloadState>();
    if state.running.load(Ordering::SeqCst) {
        state.set_signal(Signal::Cancel);
        return Ok(state.snapshot());
    }
    let dir = updates_dir(&app)?;
    if let Some(record) = read_record(&record_path(&dir)) {
        let _ = fs::remove_file(part_path(&dir, &record.version, &record.target));
    }
    let _ = fs::remove_file(record_path(&dir));
    state.set_signal(Signal::Run);
    let progress = state.patch(|value| *value = UpdateProgress::default());
    emit(&app, &progress);
    Ok(progress)
}

/// 进度快照。内存里没有任务但磁盘上留着分片时（重启应用后），报成「已暂停」以便续传。
#[tauri::command]
pub fn app_update_download_state(app: AppHandle) -> Result<UpdateProgress, String> {
    let state = app.state::<UpdateDownloadState>();
    let current = state.snapshot();
    if current.status != DownloadStatus::Idle {
        return Ok(current);
    }
    let dir = updates_dir(&app)?;
    let Some(record) = read_record(&record_path(&dir)) else {
        return Ok(current);
    };
    let downloaded = fs::metadata(part_path(&dir, &record.version, &record.target))
        .map(|meta| meta.len())
        .unwrap_or(0);
    if downloaded == 0 {
        return Ok(current);
    }
    Ok(UpdateProgress {
        status: DownloadStatus::Paused,
        version: Some(record.version),
        downloaded,
        total: None,
        error: None,
    })
}

/// 安装已下载的包：`Update::install` 内部先验签，签名不匹配不会安装。
#[tauri::command]
pub async fn install_app_update(app: AppHandle) -> Result<(), String> {
    let dir = updates_dir(&app)?;
    let record = read_record(&record_path(&dir)).ok_or_else(|| "没有已下载的更新包".to_string())?;
    let part = part_path(&dir, &record.version, &record.target);
    let bytes = fs::read(&part).map_err(|error| format!("读取安装包失败：{error}"))?;
    let updater = app
        .updater()
        .map_err(|error| format!("更新器不可用：{error}"))?;
    let update = match updater.restore_update(record.raw_json.clone()) {
        Ok(Some(update)) => update,
        _ => updater
            .check()
            .await
            .map_err(|error| format!("检查更新失败：{error}"))?
            .ok_or_else(|| "没有可用的更新".to_string())?,
    };
    if update.version != record.version {
        return Err("已下载的更新包与当前更新不一致，请重新下载".to_string());
    }
    update
        .install(&bytes)
        .map_err(|error| format!("安装失败：{error}"))?;
    let _ = fs::remove_file(&part);
    let _ = fs::remove_file(record_path(&dir));
    let state = app.state::<UpdateDownloadState>();
    let progress = state.patch(|value| *value = UpdateProgress::default());
    emit(&app, &progress);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_range_header_from_the_offset() {
        assert_eq!(range_header(0), "bytes=0-");
        assert_eq!(range_header(1_048_576), "bytes=1048576-");
    }

    #[test]
    fn parses_content_range_with_and_without_total() {
        assert_eq!(
            parse_content_range("bytes 100-199/200"),
            Some((100, Some(200)))
        );
        assert_eq!(parse_content_range("bytes 0-99/*"), Some((0, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes 100-199"), None);
    }

    #[test]
    fn resumes_only_when_the_record_matches() {
        assert_eq!(resume_offset(true, 4_096), 4_096);
        assert_eq!(resume_offset(false, 4_096), 0);
    }

    #[test]
    fn sanitizes_version_and_target_for_file_names() {
        assert_eq!(sanitize_segment("0.8.0"), "0.8.0");
        assert_eq!(sanitize_segment("darwin/aarch64"), "darwin_aarch64");
        assert_eq!(sanitize_segment("../etc"), ".._etc");
    }
}
