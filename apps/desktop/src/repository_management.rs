use crate::{git, git_submodule, models::RepositorySubmodule};
use serde::Serialize;
use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    thread,
};

const README_LIMIT: usize = 1024 * 1024;
/// 浅克隆深度上限：再深就没意义，且明显是误填（比如把提交数当深度）。
const MAX_CLONE_DEPTH: usize = 10_000;

/// 递归 / 浅克隆的开关集合。每一项都必须先过校验才进入 Git 参数数组，
/// 前端对话框只允许布尔与数字，不存在把命令片段传进来的通道。
#[derive(Clone, Default)]
pub struct CloneOptions {
    /// `--recurse-submodules`：克隆父仓库的同时把子模块（含嵌套）拉到工作区。
    pub recurse_submodules: bool,
    /// `--depth N`：父仓库（递归时连同子模块）只取最近 N 个提交。
    pub depth: Option<usize>,
    /// `--branch`：检出的分支或标签。
    pub branch: Option<String>,
    /// `--single-branch`：只取该分支的历史，不抓其他分支引用。
    pub single_branch: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryRemote {
    pub name: String,
    pub fetch_urls: Vec<String>,
    pub push_urls: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryDetails {
    pub name: String,
    pub path: String,
    pub branch: String,
    pub branches: Vec<String>,
    pub remote_branches: Vec<String>,
    pub submodules: Vec<RepositorySubmodule>,
    pub remotes: Vec<RepositoryRemote>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryReadme {
    pub name: String,
    pub content: String,
    pub truncated: bool,
}

pub fn load_repository_details(path: &str) -> Result<RepositoryDetails, String> {
    let root = git::repository_root(path)?;
    let branch =
        git::git_output(&root, &["symbolic-ref", "--short", "-q", "HEAD"]).unwrap_or_else(|_| {
            git::git_output(&root, &["rev-parse", "--short", "HEAD"])
                .map(|hash| format!("Detached @ {}", hash.trim()))
                .unwrap_or_default()
        });
    let mut remotes = Vec::new();
    for name in git::git_output(&root, &["remote"])?.lines() {
        let fetch_urls = git::git_output(&root, &["remote", "get-url", "--all", name])?
            .lines()
            .map(str::to_string)
            .collect();
        let push_urls = git::git_output(&root, &["remote", "get-url", "--push", "--all", name])?
            .lines()
            .map(str::to_string)
            .collect();
        remotes.push(RepositoryRemote {
            name: name.to_string(),
            fetch_urls,
            push_urls,
        });
    }
    Ok(RepositoryDetails {
        name: root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        path: git::display_path(&root),
        branch: branch.trim().to_string(),
        branches: git::parse_local_branches(&root),
        remote_branches: git::parse_remote_branches(&root),
        submodules: git::parse_submodules(&root),
        remotes,
    })
}

pub fn load_repository_readme(path: &str) -> Result<Option<RepositoryReadme>, String> {
    let root = git::repository_root(path)?
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let priority = [
        "readme.md",
        "readme.markdown",
        "readme.mdx",
        "readme",
        "readme.txt",
        "readme.rst",
    ];
    let mut candidates = fs::read_dir(&root)
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            priority
                .iter()
                .position(|candidate| name.eq_ignore_ascii_case(candidate))
                .map(|rank| (rank, name, entry.path()))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    for (_, name, candidate) in candidates {
        let resolved = candidate
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if !resolved.starts_with(&root) || !resolved.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        fs::File::open(resolved)
            .map_err(|error| format!("无法读取 README：{error}"))?
            .take((README_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        let truncated = bytes.len() > README_LIMIT;
        bytes.truncate(README_LIMIT);
        return Ok(Some(RepositoryReadme {
            name,
            content: String::from_utf8_lossy(&bytes)
                .trim_start_matches('\u{feff}')
                .to_string(),
            truncated,
        }));
    }
    Ok(None)
}

/// 克隆 / 初始化的目标目录校验：必须是绝对路径，且只能是新目录或空目录。
/// 抽出来给 create_repository 与 clone_repository 共用，保证两条入口的拒绝行为一致。
fn validated_destination(destination: &str) -> Result<PathBuf, String> {
    let target = PathBuf::from(destination.trim());
    if !target.is_absolute() || target.file_name().is_none() {
        return Err("请选择仓库的绝对路径".into());
    }
    if target.exists() {
        if !target.is_dir()
            || fs::read_dir(&target)
                .map_err(|error| error.to_string())?
                .next()
                .is_some()
        {
            return Err("目标目录必须为空，请选择新目录或空目录".into());
        }
    }
    let parent = target.parent().ok_or("目标目录无效")?;
    if !parent.is_dir() {
        return Err("目标目录的父目录不存在".into());
    }
    Ok(target)
}

pub fn create_repository(
    destination: &str,
    source: Option<&str>,
) -> Result<RepositoryDetails, String> {
    let target = validated_destination(destination)?;
    if let Some(source) = source {
        if source.trim().is_empty()
            || source.trim().starts_with('-')
            || source.contains(['\0', '\n', '\r'])
        {
            return Err("请输入有效的远程地址或本地仓库路径".into());
        }
    }
    let destination = target.to_string_lossy().to_string();
    let parent = target.parent().ok_or("目标目录无效")?;
    if let Some(source) = source {
        git::git_output(parent, &["clone", "--", source.trim(), &destination])?;
    } else {
        git::git_output(parent, &["init", "--", &destination])?;
    }
    load_repository_details(&destination)
}

/// 带选项的克隆（W2-10）：递归子模块 + 浅克隆 + 指定分支。
///
/// 与 `create_repository` 的分工：那条是「最小可用的克隆/初始化」入口（既有对话框、
/// 且被别的轨道依赖），这条是能力补齐，只加不减 —— 不改变旧入口的任何行为。
///
/// 两个必须知道的细节：
/// 1. 浅克隆依赖 `--depth` 真正生效。对**裸本地路径**，Git 会走硬链接优化并警告
///    「--depth 在本地克隆时被忽略」，于是用户以为是浅仓库、实际是全量仓库。
///    因此这里把 POSIX 绝对路径改写成 `file:///...` 再克隆（同一份内容，只是不走硬链接），
///    让深度如实生效；Windows 盘符路径不做改写，交由 Git 自己决定。
/// 2. 递归克隆的子模块若使用 file 协议，需要为该条命令临时放开
///    `protocol.file.allow`（Git 自 CVE-2022-39253 起默认拒绝），由 git_submodule 统一判定。
pub fn clone_repository(
    destination: &str,
    source: &str,
    options: &CloneOptions,
) -> Result<RepositoryDetails, String> {
    let target = validated_destination(destination)?;
    let parent = target.parent().ok_or("目标目录无效")?;
    let mut source = git_submodule::validate_clone_source(source)?;
    if options.depth.is_some() && source.starts_with('/') {
        source = format!("file://{source}");
    }
    if let Some(depth) = options.depth {
        if depth == 0 || depth > MAX_CLONE_DEPTH {
            return Err(format!("浅克隆深度需要是 1..={MAX_CLONE_DEPTH}"));
        }
    }
    let branch = options
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            if value.starts_with('-') {
                return Err("分支名不能以 - 开头，否则会被 Git 当成命令选项".to_string());
            }
            if value
                .chars()
                .any(|character| character.is_control() || character.is_whitespace())
            {
                return Err("分支名不能包含空白或控制字符".to_string());
            }
            git::git_output(parent, &["check-ref-format", "--branch", value])
                .map_err(|_| format!("分支名称不符合 Git 规则：{value}"))?;
            Ok(value.to_string())
        })
        .transpose()?;

    let mut args: Vec<String> = Vec::new();
    if options.recurse_submodules {
        args.extend(git_submodule::file_transport_args(&source));
    }
    args.push("clone".into());
    if options.recurse_submodules {
        args.push("--recurse-submodules".into());
        if options.depth.is_some() {
            // 子模块同样只取最近 N 个提交，否则深度只对父仓库生效。
            args.push("--shallow-submodules".into());
        }
    }
    if let Some(depth) = options.depth {
        args.extend(["--depth".into(), depth.to_string()]);
    }
    if options.single_branch {
        args.push("--single-branch".into());
    }
    if let Some(branch) = &branch {
        args.extend(["--branch".into(), branch.clone()]);
    }
    args.extend([
        "--".into(),
        source.clone(),
        target.to_string_lossy().to_string(),
    ]);

    let destination = target.to_string_lossy().to_string();
    if let Err(error) = git::git_output_owned(parent, &args) {
        // 递归克隆的失败常发生在子模块阶段，Git 会把地址原样回显；出口一律脱敏。
        let reason = git_submodule::redact_error_text(&error);
        let hint = if options.recurse_submodules {
            "（递归克隆可能在子模块阶段失败：可先不勾选递归，克隆后在 Submodule 面板逐个初始化）"
        } else {
            ""
        };
        return Err(format!("克隆仓库失败：{reason}{hint}"));
    }
    load_repository_details(&destination)
}

/// 供 commands.rs 直接把布尔/数字参数转成选项结构，避免前端传对象带来的反序列化面。
pub fn clone_options(
    recurse_submodules: bool,
    depth: Option<usize>,
    branch: Option<String>,
    single_branch: bool,
) -> CloneOptions {
    CloneOptions {
        recurse_submodules,
        depth,
        branch,
        single_branch,
    }
}

#[cfg(any(target_os = "windows", test))]
fn find_windows_vscode(
    path_directories: &[PathBuf],
    installation_roots: &[PathBuf],
) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for directory in path_directories {
        candidates.push(directory.join("Code.exe"));
        if let Some(parent) = directory.parent() {
            candidates.push(parent.join("Code.exe"));
        }
    }
    for base in installation_roots {
        candidates.push(base.join("Programs/Microsoft VS Code/Code.exe"));
        candidates.push(base.join("Microsoft VS Code/Code.exe"));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

pub fn open_repository_in_vscode(path: &str) -> Result<(), String> {
    let root = git::repository_root(path)?;
    let mut candidates = Vec::new();
    #[cfg(target_os = "windows")]
    {
        let installation_roots: Vec<_> = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        let path_directories: Vec<_> = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).collect())
            .unwrap_or_default();
        candidates.extend(find_windows_vscode(&path_directories, &installation_roots));
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(paths) = std::env::var_os("PATH") {
            candidates
                .extend(std::env::split_paths(&paths).map(|directory| directory.join("code")));
        }
        candidates.push(PathBuf::from(
            "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
        ));
    }
    let executable = candidates
        .into_iter()
        .find(|candidate| candidate.is_file())
        .ok_or("未找到 VS Code，请先安装 VS Code 并启用 code 命令")?;
    let mut command = Command::new(executable);
    command
        .arg("--new-window")
        .arg(root)
        .env_remove("ELECTRON_RUN_AS_NODE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .spawn()
        .map_err(|error| format!("无法打开 VS Code：{error}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 仓库管理 · 主动扫描本地 Git 仓库
// ---------------------------------------------------------------------------

/// 扫描默认深度与结果上限：3 层覆盖 `~/code/团队/仓库` 这类常见布局，
/// 200 条防止误选家目录时卡死 UI（超限时返回错误提示换更具体的文件夹）。
pub const SCAN_DEFAULT_DEPTH: u32 = 3;
pub const SCAN_MAX_RESULTS: usize = 200;

/// node_modules/target/dist 这类重目录整棵剪掉；隐藏目录（`.foo`）同理。
fn scan_skipped_directory(name: &str) -> bool {
    matches!(
        name,
        "node_modules" | "target" | "dist" | "build" | "vendor" | ".venv" | "venv"
    ) || name.starts_with('.')
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ScannedRepository {
    /// 仓库目录名（最短展示名）。
    pub name: String,
    /// 仓库根的展示路径（与 `git::display_path` 同一规范化口径）。
    pub path: String,
}

/// 在 root 下递归找「目录含 `.git` 条目」的 Git 仓库（`.git` 是文件也命中，
/// 覆盖 worktree）。手写 `fs::read_dir` 递归不引 walkdir：深度与上限双重约束
/// 目录数，命中即不再下钻（仓库内部的嵌套 .git 不重复报）。
pub fn scan_git_repositories(root: &str, max_depth: u32) -> Result<Vec<ScannedRepository>, String> {
    let start = PathBuf::from(root.trim());
    if !start.is_dir() {
        return Err("请选择一个已存在的文件夹".into());
    }
    let mut found = Vec::new();
    scan_directory(&start, max_depth, &mut found);
    found.sort_by(|left, right| left.path.cmp(&right.path));
    if found.len() > SCAN_MAX_RESULTS {
        // 排序后统一检查：超限不截断而是报错，提示用户收敛扫描范围。
        return Err(format!(
            "扫描结果超过 {} 条，请选择更具体的文件夹",
            SCAN_MAX_RESULTS
        ));
    }
    Ok(found)
}

/// 深度优先下钻：当前目录命中即记入并停止下钻；未命中则继续往子目录走。
/// 达到上限即提前停止遍历（顶层统一报超限错误）。
fn scan_directory(
    directory: &std::path::Path,
    remaining_depth: u32,
    found: &mut Vec<ScannedRepository>,
) {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        // 无权限/已被删的目录静默跳过：扫描尽力而为，不因单个目录中断。
        Err(_) => return,
    };
    if has_git_entry(entries) {
        found.push(ScannedRepository {
            name: directory
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default(),
            path: crate::git::display_path(directory),
        });
        return;
    }
    if remaining_depth == 0 {
        return;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if scan_skipped_directory(&name) {
            continue;
        }
        scan_directory(&path, remaining_depth - 1, found);
        if found.len() >= SCAN_MAX_RESULTS {
            return;
        }
    }
}

/// 目录的直接条目里是否有 `.git`（文件或目录均可，worktree 的 .git 是文件）。
fn has_git_entry(mut entries: fs::ReadDir) -> bool {
    entries.any(|entry| {
        entry
            .map(|entry| entry.file_name() == ".git")
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// 项目页徽标：一批仓库的轻量状态汇总
// ---------------------------------------------------------------------------

/// 单次请求最多汇总的仓库数：项目页一屏几十个足够，超出按传入顺序截断。
pub const STATUS_SUMMARY_MAX_REPOSITORIES: usize = 200;
/// 并发 git 子进程上限：每个仓库都要跑一次 status，过多会让磁盘与 CPU 抖动。
const STATUS_SUMMARY_WORKERS: usize = 6;

/// `git status --porcelain=v1 -b -z` 一条记录的解析结果（纯数据，便于单测）。
#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedStatus {
    branch: String,
    detached_head: String,
    upstream: Option<String>,
    ahead: Option<usize>,
    behind: Option<usize>,
    changed_files: usize,
}

/// 项目页一行仓库的汇总；`error` 非空表示 status 失败（目录已删、不是仓库等），
/// 其余字段此时为默认值，前端据此显示灰态而不是误报「干净」。
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryStatusSummary {
    /// 仓库根的展示路径（与请求路径同一口径：`git::display_path`）。
    pub path: String,
    /// 仓库目录名。
    pub name: String,
    /// HEAD 所在分支；游离 HEAD 时为空。
    pub branch: String,
    /// 游离 HEAD 的短哈希；非游离时为空。
    pub detached_head: String,
    /// 上游分支简名（`branch...upstream` 的右半）；未设置上游时为 None。
    pub upstream: Option<String>,
    /// 领先 / 落后上游的提交数；无上游或未报告时为 None。
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    /// 工作区变更条目数（暂存 + 未暂存 + 未跟踪，重命名按 1 条计）。
    pub changed_files: usize,
    pub error: Option<String>,
}

/// 解析 `## header` 行：`main...origin/main [ahead 1, behind 2]`、`## main`、
/// `## HEAD (no branch)`、`## No commits yet on main`。
fn parse_status_header(
    header: &str,
) -> (String, String, Option<String>, Option<usize>, Option<usize>) {
    let mut rest = header;
    if let Some(stripped) = rest.strip_prefix("No commits yet on ") {
        rest = stripped;
    }
    if rest == "HEAD (no branch)" {
        return (String::new(), String::new(), None, None, None);
    }
    let (names, tracking) = match rest.split_once(" [") {
        Some((names, tracking)) => (names, Some(tracking.trim_end_matches(']'))),
        None => (rest, None),
    };
    let (branch, upstream) = match names.split_once("...") {
        Some((branch, upstream)) => (branch.to_string(), Some(upstream.to_string())),
        None => (names.to_string(), None),
    };
    let mut ahead = None;
    let mut behind = None;
    for token in tracking.into_iter().flat_map(|text| text.split(", ")) {
        match token.split_once(' ') {
            Some(("ahead", count)) => ahead = count.parse().ok(),
            Some(("behind", count)) => behind = count.parse().ok(),
            _ => {}
        }
    }
    (branch, String::new(), upstream, ahead, behind)
}

/// 解析 `git status --porcelain=v1 -b -z` 的完整输出。
/// `-z` 下记录以 NUL 分隔；重命名/复制条目占两条记录（`XY 新路径\0旧路径`）。
fn parse_status_output(output: &str) -> ParsedStatus {
    let mut records = output.split('\0').filter(|record| !record.is_empty());
    let mut parsed = ParsedStatus::default();
    if let Some(header) = records.next() {
        let header = header.strip_prefix("## ").unwrap_or(header);
        let (branch, detached_head, upstream, ahead, behind) = parse_status_header(header);
        parsed.branch = branch;
        parsed.detached_head = detached_head;
        parsed.upstream = upstream;
        parsed.ahead = ahead;
        parsed.behind = behind;
    }
    while let Some(record) = records.next() {
        let bytes = record.as_bytes();
        if bytes.len() < 3 {
            continue;
        }
        parsed.changed_files += 1;
        let renamed = matches!(bytes[0], b'R' | b'C') || matches!(bytes[1], b'R' | b'C');
        if renamed {
            // 跳过紧随其后的原路径记录，避免把它当成另一条变更。
            records.next();
        }
    }
    parsed
}

/// 单个仓库的状态汇总；失败时返回带 `error` 的条目而不是中断整批。
fn repository_status_summary(path: &str) -> RepositoryStatusSummary {
    let root = PathBuf::from(path);
    let mut summary = RepositoryStatusSummary {
        path: crate::git::display_path(&root),
        name: root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default(),
        ..RepositoryStatusSummary::default()
    };
    if !root.is_dir() {
        summary.error = Some("目录不存在或已被移动".to_string());
        return summary;
    }
    // --no-optional-locks：只读探测，不抢索引锁，避免与用户并发的 git 操作互斥。
    match git::git_output(
        &root,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-b",
            "-z",
            "--untracked-files=normal",
        ],
    ) {
        Ok(output) => {
            let parsed = parse_status_output(&output);
            // 游离 HEAD：补一个短哈希让徽标有东西可显示。
            let detached = parsed.branch.is_empty() && parsed.detached_head.is_empty();
            summary.branch = parsed.branch;
            summary.detached_head = parsed.detached_head;
            summary.upstream = parsed.upstream;
            summary.ahead = parsed.ahead;
            summary.behind = parsed.behind;
            summary.changed_files = parsed.changed_files;
            if detached {
                summary.detached_head = git::git_output(&root, &["rev-parse", "--short", "HEAD"])
                    .map(|hash| hash.trim().to_string())
                    .unwrap_or_default();
            }
        }
        Err(error) => summary.error = Some(error),
    }
    summary
}

/// 并发汇总一批仓库；顺序与输入一致，去重、去空、截断到 [`STATUS_SUMMARY_MAX_REPOSITORIES`]。
pub fn repository_status_summaries(paths: &[String]) -> Vec<RepositoryStatusSummary> {
    let mut queue: Vec<String> = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() || queue.iter().any(|known| known == trimmed) {
            continue;
        }
        queue.push(trimmed.to_string());
        if queue.len() >= STATUS_SUMMARY_MAX_REPOSITORIES {
            break;
        }
    }
    let results: Mutex<Vec<Option<RepositoryStatusSummary>>> =
        Mutex::new((0..queue.len()).map(|_| None).collect());
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..STATUS_SUMMARY_WORKERS.min(queue.len().max(1)) {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                if index >= queue.len() {
                    return;
                }
                let summary = repository_status_summary(&queue[index]);
                if let Ok(mut slot) = results.lock() {
                    slot[index] = Some(summary);
                }
            });
        }
    });
    let slots = results.into_inner().unwrap_or_default();
    (0..queue.len())
        .map(|index| {
            slots
                .get(index)
                .cloned()
                .flatten()
                .unwrap_or_else(|| RepositoryStatusSummary {
                    path: queue[index].clone(),
                    error: Some("状态汇总未完成".to_string()),
                    ..RepositoryStatusSummary::default()
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::git_output;
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Sandbox(PathBuf);
    impl Sandbox {
        fn new() -> Self {
            // 这台机器的 SystemTime 只有微秒级粒度：并行用例可能拿到完全相同的
            // pid+时间戳，于是一个用例的 Drop 会把另一个仍在用的沙箱整个删掉
            // （表现为一堆 "无法读取当前工作目录" 的假失败）。补一个进程内自增序号。
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst);
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "branchline-manager-{}-{unique}-{sequence}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_finds_nested_repositories_and_dedups_by_hit() {
        let sandbox = Sandbox::new();
        let workspace = sandbox.0.join("workspace");
        // 两层嵌套布局：workspace/alpha（浅）与 workspace/team/beta（深一层）。
        for repo in ["alpha", "team/beta"] {
            let path = workspace.join(repo);
            fs::create_dir_all(&path).unwrap();
            git_at(&path, &["init", "-q"]);
        }
        // 干扰项：空目录、重目录下的"伪仓库"应整棵剪掉、隐藏目录同理。
        fs::create_dir_all(workspace.join("empty")).unwrap();
        let vendor = workspace.join("node_modules/lib");
        fs::create_dir_all(&vendor).unwrap();
        git_at(&vendor, &["init", "-q"]);
        let hidden = workspace.join(".secrets");
        fs::create_dir_all(&hidden).unwrap();
        git_at(&hidden, &["init", "-q"]);

        let found =
            super::scan_git_repositories(workspace.to_str().unwrap(), super::SCAN_DEFAULT_DEPTH)
                .unwrap();
        let paths: Vec<&str> = found.iter().map(|repo| repo.path.as_str()).collect();
        assert_eq!(found.len(), 2, "只应命中 alpha 与 team/beta：{paths:?}");
        assert!(paths.iter().any(|path| path.ends_with("alpha")));
        assert!(paths.iter().any(|path| path.ends_with("team/beta")));
        // name 是目录名
        assert_eq!(found[0].name, "alpha");
    }

    #[test]
    fn scan_respects_depth_limit_and_reports_missing_root() {
        let sandbox = Sandbox::new();
        let workspace = sandbox.0.join("workspace");
        // deep/g1（第 2 层）与 deep/other/g2（第 3 层）：深度不足时深层够不到。
        // 不把 g2 放进 g1 内部——命中仓库即停止下钻，仓库里的嵌套 .git 本来就不报。
        for repo in ["deep/g1", "deep/other/g2"] {
            let path = workspace.join(repo);
            fs::create_dir_all(&path).unwrap();
            git_at(&path, &["init", "-q"]);
        }
        let shallow_only = super::scan_git_repositories(workspace.to_str().unwrap(), 2).unwrap();
        assert_eq!(shallow_only.len(), 1, "深度 2 只命中第 2 层的 deep/g1");
        assert!(shallow_only[0].path.ends_with("g1"));

        let both = super::scan_git_repositories(workspace.to_str().unwrap(), 3).unwrap();
        assert_eq!(both.len(), 2, "深度 3 命中两层仓库");

        let error = super::scan_git_repositories(sandbox.0.join("missing").to_str().unwrap(), 3)
            .unwrap_err();
        assert!(error.contains("已存在的文件夹"), "{error}");
    }

    #[test]
    fn scan_hits_worktree_where_git_is_a_file() {
        let sandbox = Sandbox::new();
        let repo = sandbox.0.join("worktree-checkout");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join(".git"), "gitdir: /nonexistent/real.git\n").unwrap();
        let found = super::scan_git_repositories(repo.to_str().unwrap(), 1).unwrap();
        assert_eq!(found.len(), 1, "worktree 的 .git 文件也要命中");
        assert_eq!(found[0].name, "worktree-checkout");
    }

    #[test]
    fn vscode_prefers_path_installation_over_stale_default_installation() {
        let sandbox = Sandbox::new();
        let old_install = sandbox.0.join("local/Programs/Microsoft VS Code");
        let active_install = sandbox.0.join("active/Microsoft VS Code");
        fs::create_dir_all(&old_install).unwrap();
        fs::create_dir_all(active_install.join("bin")).unwrap();
        fs::write(old_install.join("Code.exe"), "old version").unwrap();
        fs::write(active_install.join("Code.exe"), "active version").unwrap();
        fs::write(active_install.join("bin/code.cmd"), "launcher").unwrap();
        assert_eq!(
            find_windows_vscode(&[active_install.join("bin")], &[sandbox.0.join("local")]),
            Some(active_install.join("Code.exe"))
        );
    }

    #[test]
    fn vscode_falls_back_to_default_installation_when_path_has_no_editor() {
        let sandbox = Sandbox::new();
        let install = sandbox.0.join("Programs/Microsoft VS Code");
        fs::create_dir_all(&install).unwrap();
        fs::write(install.join("Code.exe"), "editor").unwrap();
        assert_eq!(
            find_windows_vscode(&[sandbox.0.join("missing/bin")], &[sandbox.0.clone()]),
            Some(install.join("Code.exe"))
        );
        assert_eq!(find_windows_vscode(&[], &[]), None);
    }

    #[test]
    fn manager_initializes_empty_repository_and_reads_metadata_without_commits() {
        let sandbox = Sandbox::new();
        let target = sandbox.0.join("new repo 中文");
        let details = create_repository(&target.to_string_lossy(), None).unwrap();
        assert!(target.join(".git").is_dir());
        assert_eq!(details.name, "new repo 中文");
        assert!(!details.branch.is_empty());
        assert!(details.branches.is_empty());
        assert!(details.remotes.is_empty());
        assert!(load_repository_readme(&details.path).unwrap().is_none());
        assert!(create_repository(&target.to_string_lossy(), None).is_err());
    }

    #[test]
    fn manager_preserves_nonempty_directories_and_rejects_option_like_clone_sources() {
        let sandbox = Sandbox::new();
        fs::write(sandbox.0.join("keep.txt"), "keep").unwrap();
        assert!(create_repository(&sandbox.0.to_string_lossy(), None).is_err());
        assert!(!sandbox.0.join(".git").exists());
        assert!(create_repository(
            &sandbox.0.join("target").to_string_lossy(),
            Some("--upload-pack=evil")
        )
        .is_err());
        assert!(!sandbox.0.join("target").exists());
        assert_eq!(
            fs::read_to_string(sandbox.0.join("keep.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn manager_clones_local_repository_and_exposes_all_remote_urls_and_readme() {
        let sandbox = Sandbox::new();
        let source = sandbox.0.join("source");
        create_repository(&source.to_string_lossy(), None).unwrap();
        git_output(&source, &["config", "user.name", "Test"]).unwrap();
        git_output(&source, &["config", "user.email", "test@example.com"]).unwrap();
        fs::write(source.join("readme.MD"), "# 中文 README\nhello").unwrap();
        git_output(&source, &["add", "."]).unwrap();
        git_output(&source, &["commit", "-m", "initial"]).unwrap();
        git_output(&source, &["branch", "feature/test"]).unwrap();
        let target = sandbox.0.join("cloned repo");
        let details =
            create_repository(&target.to_string_lossy(), Some(&source.to_string_lossy())).unwrap();
        assert!(details
            .remote_branches
            .iter()
            .any(|branch| branch == "origin/feature/test"));
        assert_eq!(details.remotes.len(), 1);
        assert_eq!(details.remotes[0].name, "origin");
        assert!(!details.remotes[0].fetch_urls.is_empty());
        assert!(!details.remotes[0].push_urls.is_empty());
        let readme = load_repository_readme(&details.path).unwrap().unwrap();
        assert_eq!(readme.name, "readme.MD");
        assert!(readme.content.contains("中文 README"));
        assert!(!readme.truncated);
    }

    #[test]
    fn manager_prioritizes_markdown_readme_and_bounds_large_files() {
        let sandbox = Sandbox::new();
        let details = create_repository(&sandbox.0.join("repo").to_string_lossy(), None).unwrap();
        let root = PathBuf::from(&details.path);
        fs::write(root.join("README.txt"), "plain text").unwrap();
        fs::write(root.join("README.md"), "a".repeat(README_LIMIT + 100)).unwrap();
        let readme = load_repository_readme(&details.path).unwrap().unwrap();
        assert_eq!(readme.name, "README.md");
        assert_eq!(readme.content.len(), README_LIMIT);
        assert!(readme.truncated);
    }

    // -----------------------------------------------------------------------------------------
    // 递归 / 浅克隆（W2-10）。夹具直接调用被测的 add 入口，顺带验证两条能力的衔接。
    // -----------------------------------------------------------------------------------------

    fn git_at(dir: &std::path::Path, args: &[&str]) -> String {
        git::git_output(dir, args).expect("fixture git command")
    }

    fn init_repo(dir: &std::path::Path, file: &str, message: &str) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_at(dir, &["init", "--quiet"]);
        git_at(dir, &["config", "user.name", "Branchline Test"]);
        git_at(dir, &["config", "user.email", "branchline@example.com"]);
        git_at(dir, &["config", "commit.gpgsign", "false"]);
        fs::write(dir.join(file), "内容\n").expect("write seed");
        git_at(dir, &["add", "--", file]);
        git_at(dir, &["commit", "--quiet", "-m", message]);
    }

    fn commit_more(dir: &std::path::Path, file: &str, message: &str) {
        fs::write(dir.join(file), format!("{message}\n")).expect("write extra");
        git_at(dir, &["add", "--", file]);
        git_at(dir, &["commit", "--quiet", "-m", message]);
    }

    /// clone_repository 的返回值没有 Debug（内含 RepositoryDetails 的嵌套结构），
    /// 用这个辅助取错误信息，避免 expect_err 的 trait 约束。
    trait RejectedClone {
        fn rejected_clone(self) -> String;
    }
    impl RejectedClone for Result<RepositoryDetails, String> {
        fn rejected_clone(self) -> String {
            match self {
                Err(error) => error,
                Ok(details) => panic!("预期被拒绝，实际克隆到 {}", details.path),
            }
        }
    }

    /// 造一个「已登记子模块并已提交」的父仓库。
    fn parent_with_submodule(sandbox: &Sandbox, label: &str, extra_commits: usize) -> PathBuf {
        let parent = sandbox.0.join(format!("{label}-parent"));
        let library = sandbox.0.join(format!("{label}-library"));
        init_repo(&library, "lib.md", "子模块初始提交");
        init_repo(&parent, "README.md", "父仓库初始提交");
        let report = crate::git_submodule::add_repository_submodule(
            &parent.to_string_lossy(),
            &library.to_string_lossy(),
            Some("vendor/lib"),
            None,
            None,
            false,
        )
        .expect("夹具添加子模块");
        assert!(report.executed, "{}", report.summary);
        git_at(&parent, &["add", ".gitmodules", "vendor/lib"]);
        git_at(&parent, &["commit", "--quiet", "-m", "登记子模块"]);
        for index in 0..extra_commits {
            commit_more(
                &parent,
                &format!("note{index}.md"),
                &format!("补充提交 {index}"),
            );
        }
        parent
    }

    #[test]
    fn manager_recursive_clone_fetches_submodule_content() {
        let sandbox = Sandbox::new();
        let parent = parent_with_submodule(&sandbox, "recurse", 0);
        let target = sandbox.0.join("递归克隆");
        let details = clone_repository(
            &target.to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions {
                recurse_submodules: true,
                ..CloneOptions::default()
            },
        )
        .expect("递归克隆");
        // 子模块内容真的落地，而不是留一个空目录。
        assert!(target.join("vendor/lib/lib.md").is_file());
        assert_eq!(
            git_at(
                &target.join("vendor/lib"),
                &["rev-parse", "--verify", "HEAD"]
            )
            .trim()
            .len(),
            40
        );
        let listed =
            crate::git_submodule::list_repository_submodule_details(&details.path).expect("读明细");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "vendor/lib");
        assert!(listed[0].initialized);

        // 不勾选递归时行为不变：父仓库到位，子模块目录为空。
        let plain = sandbox.0.join("普通克隆");
        clone_repository(
            &plain.to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions::default(),
        )
        .expect("普通克隆");
        assert!(plain.join("README.md").is_file());
        assert!(!plain.join("vendor/lib/lib.md").exists());
    }

    #[test]
    fn manager_shallow_recursive_clone_bounds_history_of_both_levels() {
        let sandbox = Sandbox::new();
        let parent = parent_with_submodule(&sandbox, "shallow", 3);
        let library = sandbox.0.join("shallow-library");
        assert_eq!(
            git_at(&parent, &["rev-list", "--count", "HEAD"]).trim(),
            "5"
        );
        // 子模块地址改成 file://：Git 对「裸本地路径」的克隆会忽略 --depth
        // （硬链接优化），只有 file:// 才真的受浅克隆约束 —— 这是 Git 的既定行为，
        // 用例把它写出来，免得以后误以为是实现缺陷。
        git_at(
            &parent,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.vendor/lib.url",
                &format!("file://{}", library.to_string_lossy()),
            ],
        );
        git_at(&parent, &["add", ".gitmodules"]);
        git_at(
            &parent,
            &["commit", "--quiet", "-m", "子模块地址改为 file://"],
        );

        let target = sandbox.0.join("浅克隆");
        clone_repository(
            &target.to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions {
                recurse_submodules: true,
                depth: Some(1),
                ..CloneOptions::default()
            },
        )
        .expect("浅递归克隆");
        // 本地绝对路径被改写成 file:// 才让 --depth 真正生效（否则 Git 走硬链接并忽略深度）。
        assert_eq!(
            git_at(&target, &["rev-list", "--count", "HEAD"]).trim(),
            "1"
        );
        assert_eq!(
            git_at(&target, &["rev-parse", "--is-shallow-repository"]).trim(),
            "true"
        );
        assert!(target.join("vendor/lib/lib.md").is_file());
        assert_eq!(
            git_at(
                &target.join("vendor/lib"),
                &["rev-parse", "--is-shallow-repository"]
            )
            .trim(),
            "true",
            "--shallow-submodules 必须让子模块同样变浅"
        );
    }

    #[test]
    fn manager_recursive_clone_still_fetches_content_from_plain_local_submodule_urls() {
        let sandbox = Sandbox::new();
        // 裸本地路径的子模块：浅克隆对它不生效（Git 忽略 --depth），但内容必须照样落地。
        let parent = parent_with_submodule(&sandbox, "plainurl", 0);
        let target = sandbox.0.join("本地地址浅克隆");
        clone_repository(
            &target.to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions {
                recurse_submodules: true,
                depth: Some(1),
                ..CloneOptions::default()
            },
        )
        .expect("带深度的递归克隆");
        assert_eq!(
            git_at(&target, &["rev-parse", "--is-shallow-repository"]).trim(),
            "true"
        );
        assert!(target.join("vendor/lib/lib.md").is_file());
        assert_eq!(
            git_at(&target.join("vendor/lib"), &["rev-list", "--count", "HEAD"]).trim(),
            "1"
        );
    }

    #[test]
    fn manager_recursive_clone_redacts_credentials_from_clone_errors() {
        let sandbox = Sandbox::new();
        // 必须是「真 gitlink + 坏地址」：只有 .gitmodules 而没有指针记录时，
        // Git 的递归克隆会静默跳过子模块并以 0 退出，那样根本走不到错误出口，
        // 这个用例就会假绿。
        let parent = parent_with_submodule(&sandbox, "cred", 0);
        git_at(
            &parent,
            &[
                "config",
                "-f",
                ".gitmodules",
                "submodule.vendor/lib.url",
                "https://user:SECRETTOK@127.0.0.1:1/team/missing.git",
            ],
        );
        git_at(&parent, &["add", ".gitmodules"]);
        git_at(
            &parent,
            &[
                "commit",
                "--quiet",
                "-m",
                "把子模块地址改成带凭据的不可达地址",
            ],
        );

        let error = clone_repository(
            &sandbox.0.join("cred-target").to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions {
                recurse_submodules: true,
                ..CloneOptions::default()
            },
        )
        .rejected_clone();
        assert!(
            !error.contains("SECRETTOK"),
            "克隆错误泄漏凭据（Git 会把带凭据的地址原样回显）：{error}"
        );
        assert!(!error.contains("user:"), "克隆错误泄漏凭据：{error}");
        // 失败原因仍要可读：既点名地址主机，也给出可操作的下一步。
        assert!(error.contains("127.0.0.1:1"), "克隆错误不可读：{error}");
        assert!(error.contains("递归"), "克隆错误缺少引导：{error}");
    }

    #[test]
    fn manager_clone_validates_options_before_reaching_git() {
        let sandbox = Sandbox::new();
        let parent = parent_with_submodule(&sandbox, "opts", 0);
        let target = sandbox.0.join("opts-target");
        // 源地址：可执行传输与选项注入一律拒绝，且不落盘。
        for source in [
            "ext::sh -c touch% /tmp/branchline-clone-pwned",
            "--upload-pack=evil",
        ] {
            let error =
                clone_repository(&target.to_string_lossy(), source, &CloneOptions::default())
                    .rejected_clone();
            assert!(!error.is_empty());
        }
        assert!(!target.exists());
        assert!(!std::path::Path::new("/tmp/branchline-clone-pwned").exists());

        // 深度：0 与超大值都是误填，直接拒绝。
        for depth in [0usize, 10_001] {
            assert!(clone_repository(
                &sandbox.0.join(format!("depth-{depth}")).to_string_lossy(),
                &parent.to_string_lossy(),
                &CloneOptions {
                    depth: Some(depth),
                    ..CloneOptions::default()
                },
            )
            .is_err());
        }
        // 合法分支 + --single-branch 正常克隆。
        let branch = git_at(&parent, &["branch", "--show-current"])
            .trim()
            .to_string();
        let ok = clone_repository(
            &sandbox.0.join("branch-ok").to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions {
                branch: Some(branch.clone()),
                single_branch: true,
                ..CloneOptions::default()
            },
        )
        .expect("按分支克隆");
        assert_eq!(ok.branch, branch);
    }

    #[test]
    fn manager_clone_rejects_bad_branch_names_and_destinations() {
        let sandbox = Sandbox::new();
        let parent = parent_with_submodule(&sandbox, "dest", 0);
        for branch in ["-b", "feat branch"] {
            let error = clone_repository(
                &sandbox
                    .0
                    .join(format!("bad-{}", branch.len()))
                    .to_string_lossy(),
                &parent.to_string_lossy(),
                &CloneOptions {
                    branch: Some(branch.to_string()),
                    ..CloneOptions::default()
                },
            )
            .rejected_clone();
            assert!(error.contains("分支"), "分支错误文案不明确：{error}");
        }
        // 非空目录、相对路径都必须先被拒，且不动磁盘。
        fs::write(sandbox.0.join("keep.txt"), "keep").unwrap();
        assert!(clone_repository(
            &sandbox.0.to_string_lossy(),
            &parent.to_string_lossy(),
            &CloneOptions::default()
        )
        .is_err());
        assert!(clone_repository(
            "relative/target",
            &parent.to_string_lossy(),
            &CloneOptions::default()
        )
        .is_err());
        assert_eq!(
            fs::read_to_string(sandbox.0.join("keep.txt")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn status_header_covers_tracking_detached_and_unborn() {
        // 常规：带上游、领先且落后。
        let (branch, detached, upstream, ahead, behind) =
            parse_status_header("main...origin/main [ahead 2, behind 1]");
        assert_eq!(branch, "main");
        assert_eq!(detached, "");
        assert_eq!(upstream.as_deref(), Some("origin/main"));
        assert_eq!((ahead, behind), (Some(2), Some(1)));
        // 无上游：只有分支名。
        let (branch, _, upstream, ahead, behind) = parse_status_header("feature/x");
        assert_eq!(branch, "feature/x");
        assert_eq!((upstream, ahead, behind), (None, None, None));
        // 游离 HEAD。
        let (branch, _, upstream, _, _) = parse_status_header("HEAD (no branch)");
        assert_eq!((branch.as_str(), upstream), ("", None));
        // 初始提交尚未产生的分支。
        let (branch, _, _, _, _) = parse_status_header("No commits yet on main");
        assert_eq!(branch, "main");
    }

    #[test]
    fn status_output_counts_entries_and_skips_rename_source_records() {
        let output = "## main...origin/main [ahead 1]\0 M src/a.rs\0A  src/b.rs\0?? c.txt\0R  new.rs\0old.rs\0";
        let parsed = parse_status_output(output);
        assert_eq!(parsed.branch, "main");
        assert_eq!(parsed.upstream.as_deref(), Some("origin/main"));
        assert_eq!(parsed.ahead, Some(1));
        assert_eq!(parsed.behind, None);
        // 修改 + 新增 + 未跟踪 + 重命名 = 4；重命名的旧路径记录不重复计数。
        assert_eq!(parsed.changed_files, 4);
    }

    #[test]
    fn status_summary_reflects_worktree_changes_and_errors_for_non_repositories() {
        let sandbox = Sandbox::new();
        let repo = sandbox.0.join("repo");
        fs::create_dir_all(&repo).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            git_output(&repo, &args).unwrap();
        }
        fs::write(repo.join("tracked.txt"), "one\n").unwrap();
        git_output(&repo, &["add", "."]).unwrap();
        git_output(&repo, &["commit", "-q", "-m", "init"]).unwrap();
        fs::write(repo.join("tracked.txt"), "two\n").unwrap();
        fs::write(repo.join("untracked.txt"), "x\n").unwrap();

        let plain = sandbox.0.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let missing = sandbox.0.join("missing");
        let summaries = repository_status_summaries(&[
            repo.to_string_lossy().to_string(),
            plain.to_string_lossy().to_string(),
            missing.to_string_lossy().to_string(),
            // 重复路径去重。
            repo.to_string_lossy().to_string(),
        ]);
        assert_eq!(summaries.len(), 3);
        assert_eq!(summaries[0].name, "repo");
        assert_eq!(summaries[0].branch, "main");
        assert_eq!(summaries[0].error, None);
        assert_eq!(summaries[0].upstream, None);
        assert_eq!(summaries[0].changed_files, 2);
        assert!(summaries[1].error.is_some(), "普通目录应报错而不是显示干净");
        assert!(summaries[2].error.is_some(), "不存在的目录应报错");
    }

    #[test]
    fn status_summary_reports_detached_head_and_tracking_counts() {
        let sandbox = Sandbox::new();
        let origin = sandbox.0.join("origin");
        let clone = sandbox.0.join("clone");
        fs::create_dir_all(&origin).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            git_output(&origin, &args).unwrap();
        }
        fs::write(origin.join("file.txt"), "1\n").unwrap();
        git_output(&origin, &["add", "."]).unwrap();
        git_output(&origin, &["commit", "-q", "-m", "one"]).unwrap();
        git_output(
            &origin,
            &[
                "clone",
                "-q",
                origin.to_string_lossy().as_ref(),
                clone.to_string_lossy().as_ref(),
            ],
        )
        .unwrap();
        fs::write(clone.join("file.txt"), "2\n").unwrap();
        git_output(&clone, &["add", "."]).unwrap();
        git_output(&clone, &["commit", "-q", "-m", "two"]).unwrap();

        let summaries = repository_status_summaries(&[clone.to_string_lossy().to_string()]);
        assert_eq!(summaries[0].branch, "main");
        assert_eq!(summaries[0].upstream.as_deref(), Some("origin/main"));
        // git 只报告非零方向：落后 0 不出现。
        assert_eq!((summaries[0].ahead, summaries[0].behind), (Some(1), None));
        assert_eq!(summaries[0].changed_files, 0);

        git_output(&clone, &["checkout", "-q", "--detach", "HEAD"]).unwrap();
        let summaries = repository_status_summaries(&[clone.to_string_lossy().to_string()]);
        assert_eq!(summaries[0].branch, "");
        assert_eq!(
            summaries[0].detached_head.len() >= 7,
            true,
            "游离 HEAD 应带短哈希"
        );
        assert_eq!(summaries[0].upstream, None);
    }
}
