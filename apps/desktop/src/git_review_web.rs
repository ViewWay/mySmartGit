//! B8 Web 审查端：受邀者通过浏览器查看仓库代码并发表行级 / 块级评论。
//!
//! - 页面：`apps/review-web/`（纯静态 HTML/JS/CSS，`include_str!` 嵌入二进制，随局域网端点
//!   在 `/branchline/review/web/` 提供；中继服务器用同一目录托管互联网入口）。
//! - API：`/branchline/review/web/api/*`，返回 JSON。鉴权靠分享链接里的随机 token
//!   （`?token=` 或 `X-Branchline-Token`）；经中继转发的请求由中继按团队令牌鉴权，
//!   `ApiRequest.trusted` 为 true 时跳过本地 token 校验。
//! - 数据：与桌面端共用 git_review 存储（`read_store_in` 等显式目录版本，测试可注入临时
//!   目录）；写操作后触发 `review-threads-changed` 事件 + 局域网 / 中继推送，桌面端与其他
//!   访客会自动看到新评论。
//! - 锚点约定与桌面端一致：`reference` = `'worktree'`（工作区文件）或完整提交哈希（提交
//!   diff），`line/endLine` 为对应侧（`side: 'new' | 'old'`）的行号。
//!
//! 安全：文件读取限制在仓库目录内（拒绝 `..`/绝对路径，canonicalize 后校验前缀），
//! 单文件最多返回 1 MiB；提交号只接受 7–40 位十六进制。

use crate::error::CommandError;
use crate::git_review::{self as review, ReviewComment, ReviewThread};
use crate::git_review_lan::{
    git_output, git_output_bytes_capped, random_hex_id, RegisteredRepository,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub(crate) const WEB_PREFIX: &str = "/branchline/review/web";
pub(crate) const API_PREFIX: &str = "/branchline/review/web/api";
pub(crate) const TOKEN_HEADER: &str = "X-Branchline-Token";
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_AUTHOR_CHARS: usize = 64;
const MAX_COMMITS: usize = 200;
const DEFAULT_COMMITS: usize = 50;

// ---------------------------------------------------------------------------
// 传输无关的请求 / 响应（局域网 HTTP 适配器与中继适配器共用）
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub(crate) struct ApiRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// 由可信中继转发（已鉴权），跳过本地 token 校验。
    pub trusted: bool,
}

impl ApiRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn query(&self, name: &str) -> Option<&str> {
        self.query
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    fn json_body<T: DeserializeOwned>(&self) -> Result<T, ApiResponse> {
        let text = std::str::from_utf8(&self.body)
            .map_err(|_| ApiResponse::error(400, "body must be UTF-8 JSON"))?;
        serde_json::from_str(text)
            .map_err(|error| ApiResponse::error(400, format!("invalid JSON body: {error}")))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ApiResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl ApiResponse {
    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8".to_string(),
            body: value.to_string().into_bytes(),
        }
    }

    pub fn text(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            content_type: content_type.to_string(),
            body: body.into(),
        }
    }

    pub fn error(status: u16, message: impl Into<String>) -> Self {
        Self::json(status, &json!({ "error": message.into() }))
    }
}

/// 拆分 `path?query`，查询参数做百分号解码（`+` 视为空格）。
pub(crate) fn parse_url(url: &str) -> (String, HashMap<String, String>) {
    let (path, raw_query) = url.split_once('?').unwrap_or((url, ""));
    let mut query = HashMap::new();
    for pair in raw_query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        query.insert(percent_decode(key), percent_decode(value));
    }
    (path.to_string(), query)
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = &input[index + 1..index + 3];
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        output.push(byte);
                        index += 3;
                    }
                    Err(_) => {
                        output.push(bytes[index]);
                        index += 1;
                    }
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

pub(crate) fn percent_encode(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                output.push(byte as char)
            }
            _ => output.push_str(&format!("%{byte:02X}")),
        }
    }
    output
}

// ---------------------------------------------------------------------------
// 静态页面
// ---------------------------------------------------------------------------

pub(crate) fn static_asset(path: &str) -> Option<ApiResponse> {
    let (content_type, body): (&'static str, &'static str) = match path {
        "/branchline/review/web" | "/branchline/review/web/" => (
            "text/html; charset=utf-8",
            include_str!("../../review-web/index.html"),
        ),
        "/branchline/review/web/app.js" => (
            "application/javascript; charset=utf-8",
            include_str!("../../review-web/app.js"),
        ),
        "/branchline/review/web/app.css" => (
            "text/css; charset=utf-8",
            include_str!("../../review-web/app.css"),
        ),
        _ => return None,
    };
    Some(ApiResponse::text(200, content_type, body))
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

/// 处理 Web API 请求所需的上下文（由局域网运行时提供）。
pub(crate) struct WebContext<'a> {
    pub reviews_dir: &'a Path,
    pub repositories: Vec<RegisteredRepository>,
    /// 写操作完成后回调（仓库路径）：发事件 + 推送给对端。
    pub on_change: &'a (dyn Fn(&str) + Sync),
}

/// 分享链接 token 校验：可信中继转发，或 token 与本机持久化的随机 token 一致。
pub(crate) fn is_authorized(request: &ApiRequest, token: &str) -> bool {
    if request.trusted {
        return true;
    }
    if token.is_empty() {
        return false;
    }
    request.query.get("token").map(String::as_str) == Some(token)
        || request.header(TOKEN_HEADER) == Some(token)
}

pub(crate) fn handle_api(request: &ApiRequest, ctx: &WebContext) -> ApiResponse {
    let Some(resource) = request.path.strip_prefix(API_PREFIX) else {
        return ApiResponse::error(404, "not found");
    };
    let segments: Vec<&str> = resource
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let method = request.method.as_str();
    let result: Result<Value, ApiResponse> = match segments.as_slice() {
        ["context"] if method == "GET" => context(ctx),
        ["tree"] if method == "GET" => with_repo(ctx, request, |repo| tree(repo, request)),
        ["file"] if method == "GET" => with_repo(ctx, request, |repo| file(repo, request)),
        ["commits"] if method == "GET" => with_repo(ctx, request, |repo| commits(repo, request)),
        ["diff"] if method == "GET" => with_repo(ctx, request, |repo| diff(repo, request)),
        ["threads"] if method == "GET" => {
            with_repo(ctx, request, |repo| threads(ctx, repo, request))
        }
        ["threads"] if method == "POST" => {
            with_repo(ctx, request, |repo| create_thread(ctx, repo, request))
        }
        ["threads", thread_id, "comments"] if method == "POST" => {
            with_repo(ctx, request, |repo| reply(ctx, repo, thread_id, request))
        }
        ["threads", thread_id, "resolved"] if method == "POST" => {
            with_repo(ctx, request, |repo| resolve(ctx, repo, thread_id, request))
        }
        ["threads", thread_id] if method == "DELETE" => {
            with_repo(ctx, request, |repo| delete(ctx, repo, thread_id))
        }
        ["context" | "tree" | "file" | "commits" | "diff" | "threads"] | ["threads", ..] => {
            Err(ApiResponse::error(405, "method not allowed"))
        }
        _ => Err(ApiResponse::error(404, "not found")),
    };
    match result {
        Ok(value) => ApiResponse::json(200, &value),
        Err(response) => response,
    }
}

/// 按 `identity` 查询参数定位仓库；只有一个已登记仓库时允许省略。
fn resolve_repo<'a>(
    ctx: &'a WebContext,
    request: &ApiRequest,
) -> Result<&'a RegisteredRepository, ApiResponse> {
    if let Some(identity) = request.query("identity") {
        return ctx
            .repositories
            .iter()
            .find(|repo| repo.identities.iter().any(|item| item == identity))
            .ok_or_else(|| ApiResponse::error(404, "unknown repository"));
    }
    if ctx.repositories.len() == 1 {
        return Ok(&ctx.repositories[0]);
    }
    Err(ApiResponse::error(400, "identity required"))
}

fn with_repo<R: serde::Serialize>(
    ctx: &WebContext,
    request: &ApiRequest,
    action: impl FnOnce(&RegisteredRepository) -> Result<R, ApiResponse>,
) -> Result<Value, ApiResponse> {
    let repository = resolve_repo(ctx, request)?;
    let value = action(repository)?;
    Ok(serde_json::to_value(value)
        .map_err(|error| ApiResponse::error(500, format!("encode failed: {error}")))?)
}

fn git(repo: &RegisteredRepository, args: &[&str]) -> Result<String, ApiResponse> {
    git_output(&repo.path, args).map_err(|error| ApiResponse::error(500, error))
}

fn store_error(error: CommandError) -> ApiResponse {
    let status = match error.code.as_str() {
        "review.invalidThread" | "review.threadNotFound" => 400,
        _ => 500,
    };
    ApiResponse::error(status, error.to_string())
}

/// 把 `CommandError` 转成 API 错误的便捷映射。
fn api<T>(result: Result<T, CommandError>) -> Result<T, ApiResponse> {
    result.map_err(store_error)
}

fn context(ctx: &WebContext) -> Result<Value, ApiResponse> {
    let repositories: Vec<Value> = ctx
        .repositories
        .iter()
        .map(|repo| json!({ "identity": repo.identities.first(), "identities": repo.identities, "name": repo.name }))
        .collect();
    Ok(json!({
        "app": "branchline",
        "protocol": 1,
        "repositories": repositories,
    }))
}

/// 相对路径只允许普通路径段：拒绝绝对路径 / `..` / 空字节 / 任何 `.git` 段。
///
/// `.git` 必须在这里拦掉：目录列表虽然跳过了它，但 `file` 的 ref 分支只过 `safe_relative`
/// 就交给 `git show`，`git show HEAD:.git/config` 会把凭据原样吐给浏览器访客。
fn safe_relative(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.contains('\0') {
        return None;
    }
    let mut candidate = root.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => {
                if part.eq_ignore_ascii_case(".git") {
                    return None;
                }
                candidate.push(part)
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(candidate)
}

/// 在 `safe_relative` 之上再做 canonicalize 前缀校验，解析符号链接后仍须落在仓库目录内。
/// 不存在的路径 → 404；格式非法 / 越界 → 400。
fn inside_path(root: &Path, relative: &str) -> Result<PathBuf, ApiResponse> {
    let candidate =
        safe_relative(root, relative).ok_or_else(|| ApiResponse::error(400, "invalid path"))?;
    let root = std::fs::canonicalize(root)
        .map_err(|error| ApiResponse::error(404, format!("目录不可读：{error}")))?;
    let candidate = std::fs::canonicalize(&candidate)
        .map_err(|error| ApiResponse::error(404, format!("文件不可读：{error}")))?;
    if candidate == root || candidate.starts_with(&root) {
        Ok(candidate)
    } else {
        Err(ApiResponse::error(400, "invalid path"))
    }
}

fn sort_entries(entries: &mut [Value]) {
    entries.sort_by(|a, b| {
        let kind = a["kind"]
            .as_str()
            .unwrap_or("")
            .cmp(b["kind"].as_str().unwrap_or(""));
        kind.then_with(|| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        })
    });
}

fn tree(repo: &RegisteredRepository, request: &ApiRequest) -> Result<Value, ApiResponse> {
    let relative = request.query("path").unwrap_or("");
    let root = Path::new(&repo.path);
    let directory = inside_path(root, relative)?;
    let entries = std::fs::read_dir(&directory)
        .map_err(|error| ApiResponse::error(404, format!("目录不可读：{error}")))?;
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let file_type = entry.file_type().ok();
        let is_dir = match &file_type {
            Some(file_type) if file_type.is_symlink() => {
                entry.metadata().map(|meta| meta.is_dir()).unwrap_or(false)
            }
            Some(file_type) => file_type.is_dir(),
            None => continue,
        };
        let size = if is_dir {
            0
        } else {
            entry.metadata().map(|meta| meta.len()).unwrap_or(0)
        };
        items.push(
            json!({ "name": name, "kind": if is_dir { "dir" } else { "file" }, "size": size }),
        );
    }
    sort_entries(&mut items);
    Ok(json!({ "path": relative, "entries": items }))
}

fn validate_ref(reference: &str) -> Result<(), ApiResponse> {
    let valid =
        (7..=40).contains(&reference.len()) && reference.chars().all(|c| c.is_ascii_hexdigit());
    if valid {
        Ok(())
    } else {
        Err(ApiResponse::error(400, "invalid ref"))
    }
}

fn file(repo: &RegisteredRepository, request: &ApiRequest) -> Result<Value, ApiResponse> {
    let relative = request
        .query("path")
        .ok_or_else(|| ApiResponse::error(400, "path required"))?;
    let root = Path::new(&repo.path);
    let reference = request.query("ref");
    // 三条读取路径都先定上限再读：预览只需要开头 1 MiB，整读会把大文件整个搬进内存。
    let (bytes, size, truncated): (Vec<u8>, usize, bool) = match reference {
        Some(reference) => {
            validate_ref(reference)?;
            if safe_relative(root, relative).is_none() {
                return Err(ApiResponse::error(400, "invalid path"));
            }
            let spec = format!("{reference}:{relative}");
            let size = git_output(&repo.path, &["cat-file", "-s", &spec])
                .ok()
                .and_then(|text| text.trim().parse::<usize>().ok());
            let (blob, truncated) =
                git_output_bytes_capped(&repo.path, &["show", &spec], MAX_FILE_BYTES)
                    .map_err(|error| ApiResponse::error(404, error))?;
            (blob, size.unwrap_or(MAX_FILE_BYTES), truncated)
        }
        None => {
            let path = inside_path(root, relative)?;
            let metadata = std::fs::metadata(&path)
                .map_err(|error| ApiResponse::error(404, format!("文件不可读：{error}")))?;
            let mut handle = std::fs::File::open(&path)
                .map_err(|error| ApiResponse::error(404, format!("文件不可读：{error}")))?;
            let mut bytes = Vec::new();
            (&mut handle)
                .take(MAX_FILE_BYTES as u64)
                .read_to_end(&mut bytes)
                .map_err(|error| ApiResponse::error(404, format!("文件不可读：{error}")))?;
            (
                bytes,
                metadata.len() as usize,
                metadata.len() > MAX_FILE_BYTES as u64,
            )
        }
    };
    let binary = bytes.iter().take(8192).any(|&byte| byte == 0);
    let bytes = &bytes[..bytes.len().min(MAX_FILE_BYTES)];
    let content = if binary {
        Value::Null
    } else {
        json!(String::from_utf8_lossy(bytes))
    };
    Ok(json!({
        "path": relative,
        "ref": reference,
        "size": size,
        "truncated": truncated,
        "binary": binary,
        "content": content,
    }))
}

fn commits(repo: &RegisteredRepository, request: &ApiRequest) -> Result<Value, ApiResponse> {
    let limit = request
        .query("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_COMMITS)
        .clamp(1, MAX_COMMITS);
    let output = git(
        repo,
        &[
            "log",
            &format!("-n{limit}"),
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%at%x1f%s",
        ],
    )?;
    let commits: Vec<Value> = output
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let full_hash = fields.next()?;
            let short_hash = fields.next()?;
            let author = fields.next()?;
            let email = fields.next()?;
            let time = fields.next().and_then(|value| value.parse::<i64>().ok())?;
            let subject: String = fields.collect::<Vec<_>>().join("\u{1f}");
            Some(json!({ "hash": full_hash, "shortHash": short_hash, "author": author, "email": email, "time": time, "subject": subject }))
        })
        .collect();
    let branch = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let head = git(repo, &["rev-parse", "HEAD"]).unwrap_or_default();
    Ok(json!({ "branch": branch.trim(), "head": head.trim(), "commits": commits }))
}

/// 把 `git diff` 文本按文件切分；每个文件只保留 hunk 部分（头部元数据转成字段）。
/// 纯重命名（无 hunk）/ 二进制文件没有 `@@`，仍以空 `diff` 输出一条记录。
pub(crate) fn parse_diff_files(text: &str) -> Vec<Value> {
    let mut files = Vec::new();
    for section in text.split("\ndiff --git ") {
        let section = section.strip_prefix("diff --git ").unwrap_or(section);
        let lines: Vec<&str> = section.lines().collect();
        if lines.is_empty() {
            continue;
        }
        let mut path: Option<String> = None;
        let mut old_path: Option<String> = None;
        let mut status = "modified";
        let mut hunks: Vec<&str> = Vec::new();
        let mut in_hunks = false;
        for line in &lines {
            if in_hunks {
                hunks.push(line);
                continue;
            }
            if line.starts_with("@@") {
                in_hunks = true;
                hunks.push(line);
            } else if line.starts_with("new file mode") {
                status = "added";
            } else if line.starts_with("deleted file mode") {
                status = "deleted";
            } else if let Some(value) = line.strip_prefix("rename from ") {
                old_path = Some(value.to_string());
                status = "renamed";
            } else if let Some(value) = line.strip_prefix("rename to ") {
                path = Some(value.to_string());
            } else if let Some(value) = line.strip_prefix("--- ") {
                let value = value.strip_prefix("a/").unwrap_or(value);
                if value != "/dev/null" {
                    old_path = Some(value.to_string());
                }
            } else if let Some(value) = line.strip_prefix("+++ ") {
                let value = value.strip_prefix("b/").unwrap_or(value);
                if value != "/dev/null" {
                    path = Some(value.to_string());
                }
            }
        }
        let resolved = path.or_else(|| old_path.clone()).unwrap_or_default();
        if resolved.is_empty() {
            // 二进制文件只有 `diff --git a/x b/x` 头：按头部最后一个 " b/" 切。
            if let Some(index) = lines[0].rfind(" b/") {
                files.push(json!({ "path": &lines[0][index + 3..], "status": status, "oldPath": Value::Null, "diff": "", "binary": true }));
            }
            continue;
        }
        let old_path = if status == "renamed" {
            json!(old_path.unwrap_or_default())
        } else {
            Value::Null
        };
        files.push(json!({ "path": resolved, "status": status, "oldPath": old_path, "diff": hunks.join("\n") }));
    }
    files
}

fn diff(repo: &RegisteredRepository, request: &ApiRequest) -> Result<Value, ApiResponse> {
    let reference = request
        .query("ref")
        .ok_or_else(|| ApiResponse::error(400, "ref required"))?;
    validate_ref(reference)?;
    let subject = git(repo, &["log", "-1", "--format=%s", reference]).unwrap_or_default();
    let parent = git(repo, &["rev-parse", "--verify", &format!("{reference}^1")]).ok();
    let text = match parent {
        Some(parent) => git(
            repo,
            &[
                "diff",
                "--no-color",
                "--find-renames",
                "--find-copies",
                parent.trim(),
                reference,
            ],
        )?,
        None => git(
            repo,
            &[
                "diff-tree",
                "--no-commit-id",
                "--no-color",
                "-p",
                "-r",
                "--root",
                "--find-renames",
                reference,
            ],
        )?,
    };
    Ok(json!({ "ref": reference, "subject": subject.trim(), "files": parse_diff_files(&text) }))
}

fn threads(
    ctx: &WebContext,
    repo: &RegisteredRepository,
    request: &ApiRequest,
) -> Result<Value, ApiResponse> {
    let store = api(review::read_store_in(ctx.reviews_dir, &repo.path))?;
    let threads: Vec<&ReviewThread> = store
        .threads
        .iter()
        .filter(|thread| {
            request
                .query("reference")
                .map_or(true, |reference| thread.reference == reference)
        })
        .collect();
    Ok(json!(threads))
}

fn clean_author(author: &str) -> String {
    let trimmed = author.trim();
    if trimmed.is_empty() {
        return "匿名".to_string();
    }
    trimmed.chars().take(MAX_AUTHOR_CHARS).collect()
}

fn clean_body(body: &str) -> Result<String, ApiResponse> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(ApiResponse::error(400, "body required"));
    }
    if trimmed.chars().count() > review::MAX_BODY_CHARS {
        return Err(ApiResponse::error(413, "body too large"));
    }
    Ok(trimmed.to_string())
}

fn new_comment(author: &str, body: &str) -> Result<ReviewComment, ApiResponse> {
    let body = clean_body(body)?;
    let now = review::now_rfc3339();
    Ok(ReviewComment {
        id: random_hex_id(),
        author: clean_author(author),
        body,
        created_at: now,
    })
}

#[derive(Deserialize)]
struct NewThread {
    #[serde(rename = "filePath")]
    file_path: String,
    #[serde(default)]
    reference: String,
    line: u32,
    #[serde(rename = "endLine", default)]
    end_line: Option<u32>,
    #[serde(default)]
    side: Option<String>,
    body: String,
    #[serde(default)]
    author: String,
}

fn create_thread(
    ctx: &WebContext,
    repo: &RegisteredRepository,
    request: &ApiRequest,
) -> Result<Value, ApiResponse> {
    let input: NewThread = request.json_body()?;
    let comment = new_comment(&input.author, &input.body)?;
    let side = match input.side.as_deref() {
        None | Some("new") => "new",
        Some("old") => "old",
        Some(_) => return Err(ApiResponse::error(400, "side must be new or old")),
    };
    let now = review::now_rfc3339();
    let thread = ReviewThread {
        id: random_hex_id(),
        file_path: input.file_path.replace('\\', "/").trim().to_string(),
        reference: input.reference.trim().to_string(),
        line: input.line,
        end_line: input.end_line.filter(|end| *end > input.line),
        side: side.to_string(),
        resolved: false,
        created_at: now.clone(),
        updated_at: now,
        comments: vec![comment],
        remote: None,
    };
    let thread = api(review::store_thread_in(ctx.reviews_dir, &repo.path, thread))?;
    (ctx.on_change)(&repo.path);
    Ok(serde_json::to_value(&thread)
        .map_err(|error| ApiResponse::error(500, format!("encode failed: {error}")))?)
}

#[derive(Deserialize)]
struct NewReply {
    body: String,
    #[serde(default)]
    author: String,
}

fn reply(
    ctx: &WebContext,
    repo: &RegisteredRepository,
    thread_id: &str,
    request: &ApiRequest,
) -> Result<Value, ApiResponse> {
    let input: NewReply = request.json_body()?;
    let comment = new_comment(&input.author, &input.body)?;
    let store = api(review::read_store_in(ctx.reviews_dir, &repo.path))?;
    let mut thread = store
        .threads
        .iter()
        .find(|thread| thread.id == thread_id)
        .cloned()
        .ok_or_else(|| ApiResponse::error(404, "thread not found"))?;
    thread.comments.push(comment);
    thread.updated_at = review::now_rfc3339();
    let thread = api(review::store_thread_in(ctx.reviews_dir, &repo.path, thread))?;
    (ctx.on_change)(&repo.path);
    Ok(serde_json::to_value(&thread)
        .map_err(|error| ApiResponse::error(500, format!("encode failed: {error}")))?)
}

#[derive(Deserialize)]
struct ResolveInput {
    resolved: bool,
}

fn resolve(
    ctx: &WebContext,
    repo: &RegisteredRepository,
    thread_id: &str,
    request: &ApiRequest,
) -> Result<Value, ApiResponse> {
    let input: ResolveInput = request.json_body()?;
    let thread = api(review::set_thread_resolved_in(
        ctx.reviews_dir,
        &repo.path,
        thread_id,
        input.resolved,
    ))?;
    (ctx.on_change)(&repo.path);
    Ok(serde_json::to_value(&thread)
        .map_err(|error| ApiResponse::error(500, format!("encode failed: {error}")))?)
}

fn delete(
    ctx: &WebContext,
    repo: &RegisteredRepository,
    thread_id: &str,
) -> Result<Value, ApiResponse> {
    let store = api(review::read_store_in(ctx.reviews_dir, &repo.path))?;
    if !store.threads.iter().any(|thread| thread.id == thread_id) {
        return Err(ApiResponse::error(404, "thread not found"));
    }
    api(review::delete_thread_in(
        ctx.reviews_dir,
        &repo.path,
        thread_id,
    ))?;
    (ctx.on_change)(&repo.path);
    Ok(json!({ "ok": true, "id": thread_id }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn unique_dir(label: &str) -> TempDir {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "branchline-review-web-{label}-{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args([
                "-C",
                &dir.to_string_lossy(),
                "-c",
                "user.name=Tester",
                "-c",
                "user.email=t@example.com",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// 两次提交的临时仓库：第一次提交 src/app.txt，第二次修改一行并新增 README.md。
    fn sample_repo() -> (TempDir, RegisteredRepository) {
        let dir = unique_dir("repo");
        git_in(&dir.0, &["init", "-q"]);
        std::fs::create_dir_all(dir.0.join("src")).unwrap();
        std::fs::write(dir.0.join("src/app.txt"), "one\ntwo\nthree\n").unwrap();
        git_in(&dir.0, &["add", "."]);
        git_in(&dir.0, &["commit", "-q", "-m", "first"]);
        std::fs::write(dir.0.join("src/app.txt"), "one\nTWO\nthree\nfour\n").unwrap();
        std::fs::write(dir.0.join("README.md"), "hello\n").unwrap();
        git_in(&dir.0, &["add", "."]);
        git_in(&dir.0, &["commit", "-q", "-m", "second"]);
        let path = dir.0.to_string_lossy().into_owned();
        let repo = RegisteredRepository {
            path,
            name: "repo".to_string(),
            identities: vec!["abc123".to_string()],
        };
        (dir, repo)
    }

    fn request(method: &str, path: &str) -> ApiRequest {
        let (path, query) = parse_url(path);
        ApiRequest {
            method: method.to_string(),
            path,
            query,
            headers: Vec::new(),
            body: Vec::new(),
            trusted: false,
        }
    }

    static TEST_CHANGES: AtomicUsize = AtomicUsize::new(0);

    fn record_change(_: &str) {
        TEST_CHANGES.fetch_add(1, Ordering::SeqCst);
    }

    fn ctx<'a>(repo: &'a RegisteredRepository, reviews: &'a Path) -> WebContext<'a> {
        WebContext {
            reviews_dir: reviews,
            repositories: vec![repo.clone()],
            on_change: &record_change,
        }
    }

    fn json_of(response: &ApiResponse) -> Value {
        serde_json::from_slice(&response.body).unwrap()
    }

    #[test]
    fn parses_urls_and_decodes_queries() {
        let (path, query) =
            parse_url("/branchline/review/web/api/file?path=src/a%20b.txt&ref=&q=x+y");
        assert_eq!(path, "/branchline/review/web/api/file");
        assert_eq!(query.get("path").map(String::as_str), Some("src/a b.txt"));
        assert_eq!(query.get("ref").map(String::as_str), Some(""));
        assert_eq!(query.get("q").map(String::as_str), Some("x y"));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_encode("a b&c"), "a%20b%26c");
    }

    #[test]
    fn token_check_accepts_query_header_or_trusted_relay() {
        let mut direct = request("GET", "/x?token=secret");
        assert!(is_authorized(&direct, "secret"));
        assert!(!is_authorized(&direct, "other"));
        direct.query.clear();
        assert!(!is_authorized(&direct, "secret"));
        direct
            .headers
            .push((TOKEN_HEADER.to_string(), "secret".to_string()));
        assert!(is_authorized(&direct, "secret"));
        assert!(!is_authorized(&direct, ""));
        direct.trusted = true;
        assert!(is_authorized(&direct, ""));
    }

    #[test]
    fn tree_lists_worktree_entries_with_directories_first() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/tree?path="),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(response.status, 200);
        let value = json_of(&response);
        let entries = value["entries"].as_array().unwrap();
        let names: Vec<&str> = entries
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["src", "README.md"]);
        assert_eq!(entries[0]["kind"], "dir");
        assert_eq!(entries[1]["kind"], "file");
        let nested = handle_api(
            &request("GET", "/branchline/review/web/api/tree?path=src"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(json_of(&nested)["entries"][0]["name"], "app.txt");
    }

    #[test]
    fn path_traversal_is_rejected() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let response = handle_api(
            &request(
                "GET",
                "/branchline/review/web/api/file?path=../../etc/passwd",
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(response.status, 400);
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/file?path=/etc/passwd"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(response.status, 400);
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/tree?path=.."),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(response.status, 400);
    }

    #[test]
    fn file_reads_worktree_and_commit_blobs() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let worktree = handle_api(
            &request("GET", "/branchline/review/web/api/file?path=src/app.txt"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(worktree.status, 200);
        let value = json_of(&worktree);
        assert_eq!(value["content"], "one\nTWO\nthree\nfour\n");
        assert_eq!(value["binary"], false);
        let first = git_in(Path::new(&repo.path), &["rev-parse", "HEAD~1"]);
        let first = first.trim().to_string();
        let blob = handle_api(
            &request(
                "GET",
                &format!("/branchline/review/web/api/file?path=src/app.txt&ref={first}"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(json_of(&blob)["content"], "one\ntwo\nthree\n");
        let bad = handle_api(
            &request(
                "GET",
                "/branchline/review/web/api/file?path=src/app.txt&ref=HEAD;rm",
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(bad.status, 400);
        let missing = handle_api(
            &request("GET", "/branchline/review/web/api/file?path=nope.txt"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(missing.status, 404);
    }

    /// S5：`.git` 里的凭据不能被文件接口读到——目录列表跳过了它，但 ref 分支只过
    /// `safe_relative` 就交给 `git show`，`HEAD:.git/config` 会被原样吐给浏览器访客。
    #[test]
    fn refuses_to_read_git_internals() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        for path in [".git", ".git/config", "src/../.git/config", ".GIT/config"] {
            let response = handle_api(
                &request(
                    "GET",
                    &format!("/branchline/review/web/api/file?path={path}"),
                ),
                &ctx(&repo, &reviews.0),
            );
            assert_eq!(response.status, 400, "工作区路径 {path} 必须被拒绝");
        }
        let head = git_in(Path::new(&repo.path), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        for path in [".git/config", "src/../.git/config"] {
            let response = handle_api(
                &request(
                    "GET",
                    &format!("/branchline/review/web/api/file?path={path}&ref={head}"),
                ),
                &ctx(&repo, &reviews.0),
            );
            assert_eq!(response.status, 400, "提交 blob 路径 {path} 必须被拒绝");
        }
        let tree = handle_api(
            &request("GET", "/branchline/review/web/api/tree?path=.git"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(tree.status, 400);
    }

    /// S5：预览只需要开头 1 MiB，工作区与提交 blob 两条路径都不能整读。
    #[test]
    fn large_files_are_capped_on_both_read_paths() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let size = MAX_FILE_BYTES + 4096;
        std::fs::write(Path::new(&repo.path).join("big.txt"), "x".repeat(size)).unwrap();

        let worktree = handle_api(
            &request("GET", "/branchline/review/web/api/file?path=big.txt"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(worktree.status, 200);
        let value = json_of(&worktree);
        assert_eq!(value["truncated"], true);
        assert_eq!(value["size"], size);
        assert_eq!(value["content"].as_str().unwrap().len(), MAX_FILE_BYTES);

        git_in(Path::new(&repo.path), &["add", "big.txt"]);
        git_in(Path::new(&repo.path), &["commit", "-q", "-m", "big"]);
        let head = git_in(Path::new(&repo.path), &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let blob = handle_api(
            &request(
                "GET",
                &format!("/branchline/review/web/api/file?path=big.txt&ref={head}"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(blob.status, 200);
        let value = json_of(&blob);
        assert_eq!(value["truncated"], true, "提交 blob 也要按上限截断");
        assert_eq!(
            value["size"], size,
            "size 来自 cat-file -s，不是截断后的长度"
        );
        assert_eq!(value["content"].as_str().unwrap().len(), MAX_FILE_BYTES);
    }

    #[test]
    fn commits_and_diff_are_shaped_for_the_page() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let log = handle_api(
            &request("GET", "/branchline/review/web/api/commits"),
            &ctx(&repo, &reviews.0),
        );
        let value = json_of(&log);
        let commits = value["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0]["subject"], "second");
        let head = commits[0]["hash"].as_str().unwrap().to_string();
        let diff = handle_api(
            &request(
                "GET",
                &format!("/branchline/review/web/api/diff?ref={head}"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(diff.status, 200);
        let value = json_of(&diff);
        let files = value["files"].as_array().unwrap();
        assert_eq!(files.len(), 2);
        let app = files.iter().find(|f| f["path"] == "src/app.txt").unwrap();
        assert_eq!(app["status"], "modified");
        assert!(app["diff"].as_str().unwrap().starts_with("@@ -1,3 +1,4 @@"));
        let readme = files.iter().find(|f| f["path"] == "README.md").unwrap();
        assert_eq!(readme["status"], "added");
        // 根提交没有父提交：退回 diff-tree --root。
        let root = commits[1]["hash"].as_str().unwrap().to_string();
        let root_diff = handle_api(
            &request(
                "GET",
                &format!("/branchline/review/web/api/diff?ref={root}"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(json_of(&root_diff)["files"][0]["status"], "added");
    }

    #[test]
    fn parses_rename_and_delete_sections() {
        let text = "diff --git a/old.txt b/new.txt\nsimilarity index 100%\nrename from old.txt\nrename to new.txt\n\
                    diff --git a/gone.txt b/gone.txt\ndeleted file mode 100644\n--- a/gone.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n";
        let files = parse_diff_files(text);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0]["status"], "renamed");
        assert_eq!(files[0]["path"], "new.txt");
        assert_eq!(files[0]["oldPath"], "old.txt");
        assert_eq!(files[0]["diff"], "");
        assert_eq!(files[1]["status"], "deleted");
        assert_eq!(files[1]["path"], "gone.txt");
        assert_eq!(files[1]["diff"], "@@ -1 +0,0 @@\n-bye");
    }

    #[test]
    fn thread_lifecycle_round_trips_through_the_store() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let mut create = request("POST", "/branchline/review/web/api/threads");
        create.body = r#"{"filePath":"src/app.txt","reference":"worktree","line":2,"endLine":3,"body":"  这个块有问题\n","author":"  小明  "}"#
            .as_bytes()
            .to_vec();
        let created = handle_api(&create, &ctx(&repo, &reviews.0));
        assert_eq!(
            created.status,
            200,
            "{}",
            String::from_utf8_lossy(&created.body)
        );
        let thread = json_of(&created);
        assert_eq!(thread["comments"][0]["author"], "小明");
        assert_eq!(thread["comments"][0]["body"], "这个块有问题");
        assert_eq!(thread["endLine"], 3);
        assert_eq!(thread["reference"], "worktree");
        let id = thread["id"].as_str().unwrap().to_string();

        let listed = handle_api(
            &request(
                "GET",
                "/branchline/review/web/api/threads?reference=worktree",
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(json_of(&listed).as_array().unwrap().len(), 1);
        let other_ref = handle_api(
            &request(
                "GET",
                "/branchline/review/web/api/threads?reference=deadbeef",
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(json_of(&other_ref).as_array().unwrap().len(), 0);

        let mut reply = request(
            "POST",
            &format!("/branchline/review/web/api/threads/{id}/comments"),
        );
        reply.body = r#"{"body":"+1","author":" 小红 "}"#.as_bytes().to_vec();
        let replied = handle_api(&reply, &ctx(&repo, &reviews.0));
        assert_eq!(replied.status, 200);
        let thread = json_of(&replied);
        assert_eq!(thread["comments"].as_array().unwrap().len(), 2);
        assert_eq!(thread["comments"][1]["author"], "小红");
        assert!(thread["updatedAt"].as_str().unwrap() >= thread["createdAt"].as_str().unwrap());

        let mut resolve = request(
            "POST",
            &format!("/branchline/review/web/api/threads/{id}/resolved"),
        );
        resolve.body = br#"{"resolved":true}"#.to_vec();
        let resolved = handle_api(&resolve, &ctx(&repo, &reviews.0));
        assert_eq!(json_of(&resolved)["resolved"], true);

        let empty = handle_api(
            &request(
                "POST",
                &format!("/branchline/review/web/api/threads/{id}/comments"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(empty.status, 400);
        let missing = handle_api(
            &request("DELETE", "/branchline/review/web/api/threads/nope"),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(missing.status, 404);

        let deleted = handle_api(
            &request(
                "DELETE",
                &format!("/branchline/review/web/api/threads/{id}"),
            ),
            &ctx(&repo, &reviews.0),
        );
        assert_eq!(deleted.status, 200);
        let store = review::read_store_in(&reviews.0, &repo.path).unwrap();
        assert!(store.threads.is_empty());
        assert_eq!(store.tombstones.len(), 1);
        // 新建 / 回复 / 解决 / 删除各触发一次变更通知。
        assert_eq!(TEST_CHANGES.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn requires_identity_when_several_repositories_are_registered() {
        let (_dir, repo) = sample_repo();
        let reviews = unique_dir("reviews");
        let mut repositories = vec![repo.clone()];
        repositories.push(RegisteredRepository {
            path: "/nonexistent".to_string(),
            name: "other".to_string(),
            identities: vec!["fff000".to_string()],
        });
        let multi = WebContext {
            reviews_dir: &reviews.0,
            repositories,
            on_change: &|_| {},
        };
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/context"),
            &multi,
        );
        assert_eq!(
            json_of(&response)["repositories"].as_array().unwrap().len(),
            2
        );
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/commits"),
            &multi,
        );
        assert_eq!(response.status, 400);
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/commits?identity=fff000"),
            &multi,
        );
        assert_eq!(response.status, 500);
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/commits?identity=abc123"),
            &multi,
        );
        assert_eq!(response.status, 200);
        let response = handle_api(
            &request("GET", "/branchline/review/web/api/unknown"),
            &multi,
        );
        assert_eq!(response.status, 404);
        let response = handle_api(
            &request("POST", "/branchline/review/web/api/commits"),
            &multi,
        );
        assert_eq!(response.status, 405);
    }
}
