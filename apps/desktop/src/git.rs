use crate::models::{
    BlameLine, CommandLogEntry, ConflictFileContent, DiffLine, FileHistoryEntry, GitUserConfig,
    MergeCandidate, MergeQueueSnapshot, RebasePreview, RepositoryBranchTracking, RepositoryCommit,
    RepositoryCommitStats, RepositoryCommitTemplate, RepositoryComparison, RepositoryFile,
    RepositoryHistoryPage, RepositoryOperationState, RepositoryOperationStep, RepositorySnapshot,
    RepositoryStash, RepositorySubmodule, RepositoryWorktree,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    hash::{Hash, Hasher},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

const LANE_COLORS: [&str; 6] = [
    "#36cfc9", "#9254de", "#fa8c16", "#52c41a", "#f759ab", "#597ef7",
];

static COMMAND_LOGS: OnceLock<Mutex<Vec<CommandLogEntry>>> = OnceLock::new();
static COMMAND_LOG_ID: OnceLock<Mutex<u64>> = OnceLock::new();

fn command_logs() -> &'static Mutex<Vec<CommandLogEntry>> {
    COMMAND_LOGS.get_or_init(|| Mutex::new(Vec::new()))
}

fn next_command_log_id() -> u64 {
    let mut id = COMMAND_LOG_ID
        .get_or_init(|| Mutex::new(0))
        .lock()
        .expect("command log id lock");
    *id += 1;
    *id
}

fn redact_log_urls(value: &str) -> String {
    let mut result = String::new();
    let mut remaining = value;
    while let Some(scheme_end) = remaining.find("://") {
        let authority_start = scheme_end + 3;
        let url_end = remaining[authority_start..]
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '\'' | '"' | '<' | '>')
            })
            .map(|index| authority_start + index)
            .unwrap_or(remaining.len());
        let authority_end = remaining[authority_start..url_end]
            .find(['/', '?', '#'])
            .map(|index| authority_start + index)
            .unwrap_or(url_end);
        result.push_str(&remaining[..authority_start]);
        let authority = &remaining[authority_start..authority_end];
        if let Some(at) = authority.rfind('@') {
            result.push_str("[redacted]@");
            result.push_str(&authority[at + 1..]);
        } else {
            result.push_str(authority);
        }
        let suffix = &remaining[authority_end..url_end];
        if let Some(query) = suffix.find('?') {
            result.push_str(&suffix[..query]);
            result.push_str("?[redacted]");
        } else {
            result.push_str(suffix);
        }
        remaining = &remaining[url_end..];
    }
    result.push_str(remaining);
    result
}

fn sanitize_command(args: &[String]) -> String {
    let mut redact_next = false;
    args.iter()
        .map(|part| {
            let value = if redact_next {
                "[redacted]".to_string()
            } else {
                let safe = redact_log_urls(part);
                let shortened: String = safe.chars().take(180).collect();
                if shortened.chars().count() < safe.chars().count() {
                    format!("{shortened}…")
                } else {
                    shortened
                }
            };
            redact_next = matches!(
                part.as_str(),
                "-m" | "--message" | "user.email" | "user.name"
            );
            value
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn limit_log_output(value: String) -> String {
    let value = redact_log_urls(&value);
    let shortened: String = value.chars().take(20_000).collect();
    if shortened.chars().count() < value.chars().count() {
        format!("{shortened}\n… 输出已截断")
    } else {
        shortened
    }
}

#[cfg(test)]
mod command_log_redaction_tests {
    use super::*;

    #[test]
    fn hides_url_credentials_and_queries_in_commands_and_output() {
        let source = "https://user:secret@example.com/team/repo.git?token=private";
        let command = sanitize_command(&["clone".into(), source.into()]);
        let output = limit_log_output(format!(
            "Cloning {source}\nssh://git@example.com/team/repo.git"
        ));
        for value in [command, output] {
            assert!(!value.contains("secret"));
            assert!(!value.contains("private"));
            assert!(value.contains("example.com/team/repo.git"));
        }
        assert_eq!(
            limit_log_output("plain output\nhttps://example.com/repo.git".into()),
            "plain output\nhttps://example.com/repo.git"
        );
    }
}

fn record_command(
    path: &Path,
    args: &[String],
    output: &std::process::Output,
    started: SystemTime,
) {
    let stdout = limit_log_output(String::from_utf8_lossy(&output.stdout).trim().to_string());
    let stderr = limit_log_output(String::from_utf8_lossy(&output.stderr).trim().to_string());
    let entry = CommandLogEntry {
        id: next_command_log_id(),
        started_at: started
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        duration_ms: started.elapsed().unwrap_or(Duration::ZERO).as_millis(),
        command: if path.as_os_str().is_empty() {
            format!("git {}", sanitize_command(args))
        } else {
            format!("git -C {} {}", path.display(), sanitize_command(args))
        },
        working_directory: path.to_string_lossy().to_string(),
        success: output.status.success(),
        exit_code: output.status.code(),
        stdout,
        stderr,
    };
    if let Ok(mut logs) = command_logs().lock() {
        logs.push(entry);
        if logs.len() > 500 {
            let excess = logs.len() - 500;
            logs.drain(0..excess);
        }
    }
}

pub fn load_command_logs() -> Vec<CommandLogEntry> {
    command_logs()
        .lock()
        .map(|logs| logs.clone())
        .unwrap_or_default()
}

pub fn clear_command_logs() {
    if let Ok(mut logs) = command_logs().lock() {
        logs.clear();
    }
}

/// 隔离夹具里的提交身份：测试仓库不得借用开发机的 user.name/user.email，
/// 否则提交作者、`--author` 过滤、签名相关断言都会随机器变化。
#[cfg(test)]
pub(crate) const TEST_GIT_USER_NAME: &str = "Branchline Test";
#[cfg(test)]
pub(crate) const TEST_GIT_USER_EMAIL: &str = "branchline@example.com";
/// 夹具固定的新仓库默认分支名（`git init` 在无夹具时是 master，本机全局配置是 main，
/// 两种取值都会让「基线分支名」这类断言随机器/全局配置漂移，故显式钉死）。
#[cfg(test)]
pub(crate) const TEST_DEFAULT_BRANCH: &str = "main";
/// 夹具固定的冲突风格。
///
/// 注意：这里必须写 `merge`，不能写 `normal`。Git 只接受 `merge`/`diff3`/`zdiff3`，
/// 本机实测 `git 2.56.0` 在配置文件里读到 `normal` 会让**任何**用到合并命令的路径
/// 直接失败：`错误：'merge.conflictstyle' 的未知风格取值 'normal'` +
/// `致命错误：在文件 '...' 发现错误的配置变量`，比基线更糟。
/// `merge` 是官方文档中的默认值，语义就是「两段冲突、无 `|||||||` 基线段」，
/// 与需求里的「normal」等价。
#[cfg(test)]
pub(crate) const TEST_CONFLICT_STYLE: &str = "merge";

/// 测试专用：把本测试进程的 Git 全局/系统配置与开发机隔离。
///
/// 集成测试创建的临时仓库若继承开发机用户级配置（本机实测全局值：pull.rebase=true、
/// merge.conflictstyle=diff3、commit.template、core.excludesfile、core.autocrlf=input、
/// core.pager=delta、interactive.difffilter=delta、init.defaultBranch、个人 user 身份、
/// credential.helper、filter.lfs.*），同一批测试在不同机器/开发者上会得出不同结论
/// （第一波各轨道报告的「基线失败数」不一致，3 个 vs 8 个，部分正源于此：
/// 例如 diff3 会改变冲突标记结构、delta 会污染 diff 解析、autocrlf 会改写行尾）。
///
/// 实现方式：测试进程内所有 git 子进程都经由本文件的 spawn 函数启动，每个 spawn 点
/// 先调用本函数；OnceLock 保证只初始化一次，且并发线程在初始化完成前会被阻塞，
/// 因此不存在「某个子进程带着未隔离的环境起跑」的窗口。
/// GIT_CONFIG_GLOBAL 指向内容固定的夹具文件、GIT_CONFIG_SYSTEM 指向空文件——
/// 这是整体屏蔽（真实 ~/.gitconfig 与 /etc/gitconfig 不再被读取），比逐项 `-c` 覆盖
/// 更可靠，因为它连开发机将来新增的未知配置项一起挡掉了。
/// 另外清除 GIT_CONFIG_COUNT / GIT_CONFIG（环境变量注入通道与旧式配置路径），
/// 并设 GIT_TERMINAL_PROMPT=0 防止任何凭据/编辑器提问把并行测试挂住。
///
/// 刻意不覆盖 LANG/LC_ALL：产品逻辑不应依赖 Git 错误文案的语言，保留中文环境
/// 运行正是对该约束的持续验证（基线 3 个失败里就有 2 个是文案耦合导致的）。
#[cfg(test)]
pub(crate) fn isolate_test_git_environment() {
    static INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("branchline-git-env-{}", std::process::id()));
        reap_stale_test_directories(&dir);
        fs::create_dir_all(&dir).expect("create isolated git environment directory");
        let fixture = format!(
            "[user]\n\tname = {TEST_GIT_USER_NAME}\n\temail = {TEST_GIT_USER_EMAIL}\n\
             [commit]\n\tgpgsign = false\n\
             [merge]\n\tconflictstyle = {TEST_CONFLICT_STYLE}\n\
             [pull]\n\trebase = false\n\
             [init]\n\tdefaultBranch = {TEST_DEFAULT_BRANCH}\n\
             [core]\n\texcludesfile = /dev/null\n\
             \tattributesfile = /dev/null\n\
             \tautocrlf = false\n"
        );
        fs::write(dir.join("config"), fixture).expect("write isolated global gitconfig");
        fs::write(dir.join("system-config"), "").expect("write empty system gitconfig");
        std::env::set_var("GIT_CONFIG_GLOBAL", dir.join("config"));
        std::env::set_var("GIT_CONFIG_SYSTEM", dir.join("system-config"));
        std::env::set_var("GIT_TERMINAL_PROMPT", "0");
        std::env::remove_var("GIT_CONFIG_COUNT");
        std::env::remove_var("GIT_CONFIG");
    });
}

/// 跨模块共享的测试环境锁：任何会改写 `BRANCHLINE_HOME` 的用例都必须持有它。
///
/// 每个模块都有自己的隔离目录，但 `BRANCHLINE_HOME` 是进程级环境变量：
/// 各模块私有的锁无法阻止彼此覆盖，必须共用同一把锁。
#[cfg(test)]
pub(crate) fn test_environment_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
/// 清理崩溃/强杀遗留的测试临时目录（超过 24 小时的 branchline-* 条目），
/// 防止磁盘堆积；正在进行中的进程目录（含其他并行测试进程）不会被误删——
/// 活跃用例的目录 mtime 一直在变，24 小时阈值只会命中真正的残留。
#[cfg(test)]
fn reap_stale_test_directories(current: &Path) {
    let parent = match current.parent() {
        Some(parent) => parent,
        None => return,
    };
    let entries = match fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    let deadline = SystemTime::now() - Duration::from_secs(24 * 3600);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("branchline-") {
            continue;
        }
        let path = entry.path();
        if path == current {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map(|modified| modified < deadline)
            .unwrap_or(false);
        if stale {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

fn command_output<I, S>(path: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|value| value.as_ref().to_string_lossy().to_string())
        .collect();
    let started = SystemTime::now();
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args(&args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = command
        .output()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    record_command(path, &args, &output, started);
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            "Git 命令执行失败".into()
        } else {
            message
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn command_output_bytes<I, S>(path: &Path, args: I) -> Result<Vec<u8>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let args: Vec<String> = args
        .into_iter()
        .map(|value| value.as_ref().to_string_lossy().to_string())
        .collect();
    let started = SystemTime::now();
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args(&args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = command
        .output()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    record_command(path, &args, &output, started);
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            "Git 命令执行失败".into()
        } else {
            message
        });
    }
    Ok(output.stdout)
}

pub fn git_output(path: &Path, args: &[&str]) -> Result<String, String> {
    command_output(path, args)
}

fn optional_git_output(path: &Path, args: &[&str]) -> String {
    git_output(path, args).unwrap_or_default()
}

fn global_git_output(args: &[&str]) -> Result<String, String> {
    let args: Vec<String> = args.iter().map(|value| (*value).to_string()).collect();
    let started = SystemTime::now();
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.args(&args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = command
        .output()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    record_command(Path::new(""), &args, &output, started);
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            "Git 命令执行失败".into()
        } else {
            message
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn global_git_config_value(key: &str) -> String {
    global_git_output(&["config", "--global", "--get", key]).unwrap_or_default()
}

fn unset_global_git_config(key: &str) {
    let _ = global_git_output(&["config", "--global", "--unset-all", key]);
}

fn configured_global_commit_template_path() -> Option<PathBuf> {
    let value = global_git_output(&["config", "--global", "--path", "--get", "commit.template"])
        .ok()?
        .trim()
        .to_string();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

fn default_global_commit_template_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|value| PathBuf::from(value).join(".config")));
    base.map(|path| path.join("Branchline").join("commit-template.txt"))
        .ok_or_else(|| "无法确定用户配置目录".into())
}

fn resolved_git_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let value = git_output(root, &["rev-parse", "--git-path", name])?;
    let path = PathBuf::from(value.trim());
    Ok(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

pub fn load_git_user_config() -> GitUserConfig {
    let autocrlf = match global_git_config_value("core.autocrlf").as_str() {
        "true" => "true",
        "input" => "input",
        _ => "false",
    };
    let pull_strategy = if global_git_config_value("pull.ff") == "only" {
        "ff-only"
    } else if matches!(
        global_git_config_value("pull.rebase").as_str(),
        "true" | "merges" | "interactive"
    ) {
        "rebase"
    } else {
        "merge"
    };
    GitUserConfig {
        user_name: global_git_config_value("user.name"),
        user_email: global_git_config_value("user.email"),
        default_branch: {
            let configured = global_git_config_value("init.defaultBranch");
            if configured.is_empty() {
                "main".into()
            } else {
                configured
            }
        },
        autocrlf: autocrlf.into(),
        pull_strategy: pull_strategy.into(),
        commit_template_path: configured_global_commit_template_path()
            .map(|path| path.to_string_lossy().to_string()),
        commit_template_content: configured_global_commit_template_path()
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default(),
    }
}

pub fn update_git_user_config(
    user_name: &str,
    user_email: &str,
    default_branch: &str,
    autocrlf: &str,
    pull_strategy: &str,
    commit_template_content: &str,
) -> Result<GitUserConfig, String> {
    let user_name = user_name.trim();
    let user_email = user_email.trim();
    let default_branch = default_branch.trim();
    if user_name.is_empty() {
        return Err("Git 用户名不能为空".into());
    }
    if user_email.is_empty() || !user_email.contains('@') {
        return Err("请输入有效的 Git 邮箱".into());
    }
    if !matches!(autocrlf, "true" | "input" | "false") {
        return Err("无效的换行符策略".into());
    }
    if !matches!(pull_strategy, "merge" | "rebase" | "ff-only") {
        return Err("无效的拉取策略".into());
    }
    global_git_output(&["check-ref-format", "--branch", default_branch])?;
    global_git_output(&["config", "--global", "user.name", user_name])?;
    global_git_output(&["config", "--global", "user.email", user_email])?;
    global_git_output(&["config", "--global", "init.defaultBranch", default_branch])?;
    global_git_output(&["config", "--global", "core.autocrlf", autocrlf])?;
    match pull_strategy {
        "rebase" => {
            global_git_output(&["config", "--global", "pull.rebase", "true"])?;
            unset_global_git_config("pull.ff");
        }
        "ff-only" => {
            global_git_output(&["config", "--global", "pull.rebase", "false"])?;
            global_git_output(&["config", "--global", "pull.ff", "only"])?;
        }
        _ => {
            global_git_output(&["config", "--global", "pull.rebase", "false"])?;
            unset_global_git_config("pull.ff");
        }
    }
    let template_content = commit_template_content.replace("\r\n", "\n");
    if template_content.trim().is_empty() {
        unset_global_git_config("commit.template");
    } else {
        let template_path = configured_global_commit_template_path()
            .unwrap_or(default_global_commit_template_path()?);
        if let Some(parent) = template_path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("创建全局模板目录失败：{error}"))?;
        }
        fs::write(&template_path, template_content.as_bytes())
            .map_err(|error| format!("写入全局提交模板失败：{error}"))?;
        let template_path = template_path.to_string_lossy().to_string();
        global_git_output(&["config", "--global", "commit.template", &template_path])?;
    }
    Ok(load_git_user_config())
}

pub fn update_repository_commit_template(
    repository_path: &str,
    content: &str,
) -> Result<RepositorySnapshot, String> {
    let root = repository_root(repository_path)?;
    let template_path = resolved_git_path(&root, "branchline-commit-template.txt")?;
    let template_content = content.replace("\r\n", "\n");
    if template_content.trim().is_empty() {
        let _ = git_output(
            &root,
            &["config", "--local", "--unset-all", "commit.template"],
        );
        let _ = fs::remove_file(&template_path);
    } else {
        if let Some(parent) = template_path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("创建仓库模板目录失败：{error}"))?;
        }
        fs::write(&template_path, template_content.as_bytes())
            .map_err(|error| format!("写入仓库提交模板失败：{error}"))?;
        let template_path = template_path.to_string_lossy().to_string();
        git_output(
            &root,
            &["config", "--local", "commit.template", &template_path],
        )?;
    }
    read_repository(repository_path)
}

pub fn clear_repository_commit_template(
    repository_path: &str,
) -> Result<RepositorySnapshot, String> {
    update_repository_commit_template(repository_path, "")
}

pub fn git_output_owned(path: &Path, args: &[String]) -> Result<String, String> {
    command_output(path, args)
}

fn git_apply_cached(path: &Path, patch: &str, reverse: bool) -> Result<(), String> {
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args([
        "apply",
        "--cached",
        "--recount",
        "--whitespace=nowarn",
        "-",
    ]);
    if reverse {
        command.arg("--reverse");
    }
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写入 Git patch".to_string())?
        .write_all(patch.as_bytes())
        .map_err(|error| format!("无法写入 Git patch：{error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("等待 Git 完成失败：{error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if message.is_empty() {
            "Git 无法应用所选修改块".into()
        } else {
            message
        })
    }
}

fn git_apply_reverse(path: &Path, patch: &str) -> Result<(), String> {
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args([
        "apply",
        "--reverse",
        "--recount",
        "--whitespace=nowarn",
        "-",
    ]);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| "无法写入 Git patch".to_string())?
        .write_all(patch.as_bytes())
        .map_err(|error| format!("无法写入 Git patch：{error}"))?;
    let output = child
        .wait_with_output()
        .map_err(|error| format!("等待 Git 完成失败：{error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if message.is_empty() {
            "Git 无法还原所选修改块".into()
        } else {
            message
        })
    }
}

fn git_success(path: &Path, args: &[&str]) -> bool {
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(path).args(args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    command.status().is_ok_and(|status| status.success())
}

fn initials(author: &str) -> String {
    let parts: Vec<&str> = author
        .split_whitespace()
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() >= 2 {
        return format!(
            "{}{}",
            parts[0].chars().next().unwrap_or('G'),
            parts[1].chars().next().unwrap_or('T')
        )
        .to_uppercase();
    }
    author.chars().take(2).collect::<String>().to_uppercase()
}

fn decorations(value: &str) -> Vec<String> {
    let mut result = Vec::new();
    for item in value.split(',') {
        let mut label = item.trim();
        if let Some((_, branch)) = label.split_once(" -> ") {
            label = branch.trim();
        }
        label = label.strip_prefix("tag: ").unwrap_or(label);
        label = label
            .strip_prefix("refs/heads/")
            .or_else(|| label.strip_prefix("refs/remotes/"))
            .or_else(|| label.strip_prefix("heads/"))
            .unwrap_or(label);
        if label.is_empty() || label == "HEAD" || label.contains("/HEAD") {
            continue;
        }
        if !result.iter().any(|item| item == label) {
            result.push(label.to_string());
        }
    }
    result
}

fn normalize_branch_name(value: &str) -> String {
    value
        .trim()
        .strip_prefix("refs/heads/")
        .or_else(|| value.trim().strip_prefix("heads/"))
        .unwrap_or(value.trim())
        .to_string()
}

pub(crate) fn assign_lanes(commits: &mut [RepositoryCommit]) {
    let known: HashSet<String> = commits
        .iter()
        .map(|commit| commit.full_hash.clone())
        .collect();
    let mut active: HashMap<String, usize> = HashMap::new();
    for commit in commits.iter_mut() {
        let occupied: HashSet<usize> = active.values().copied().collect();
        let lane = active.remove(&commit.full_hash).unwrap_or_else(|| {
            (0..)
                .find(|candidate| !occupied.contains(candidate))
                .unwrap_or(0)
        });
        commit.lane = lane;
        commit.color = LANE_COLORS[lane % LANE_COLORS.len()].into();

        let mut reserved: HashSet<usize> = active.values().copied().collect();
        for (index, parent) in commit
            .parents
            .iter()
            .filter(|parent| known.contains(*parent))
            .enumerate()
        {
            if active.contains_key(parent) {
                continue;
            }
            let parent_lane = if index == 0 && !reserved.contains(&lane) {
                lane
            } else {
                (0..)
                    .find(|candidate| !reserved.contains(candidate))
                    .unwrap_or(0)
            };
            active.insert(parent.clone(), parent_lane);
            reserved.insert(parent_lane);
        }
    }
}

pub(crate) const COMMIT_GRAPH_LIMIT: usize = 2_000;
pub(crate) const MAX_COMMIT_GRAPH_LIMIT: usize = 20_000;

/// 图谱记录的 `--pretty` 字段布局（W3-3：批读与流式分页共用一套格式）。
const HISTORY_GRAPH_FORMAT: &str =
    "--pretty=format:%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%aI%x1f%cI%x1f%D%x1f%B";

/// 单条图谱记录 → RepositoryCommit。`truncated` 出参标记 title/正文超出
/// 字符预算被显式截断（README 红线：不得静默丢内容，超限必须可见）。
pub(crate) fn commit_from_record(record: &str, truncated: &mut bool) -> Option<RepositoryCommit> {
    let record = record.trim_matches(&['\r', '\n'][..]);
    if record.is_empty() {
        return None;
    }
    let fields: Vec<&str> = record.split('\x1f').collect();
    if fields.len() < 10 {
        return None;
    }
    let full_hash = fields[0].to_string();
    let parents: Vec<String> = fields[1]
        .split_whitespace()
        .map(ToString::to_string)
        .collect();
    let raw_message = fields[9].trim().to_string();
    let mut message = raw_message;
    if message.chars().count() > HISTORY_MAX_MESSAGE_CHARS {
        message = message.chars().take(HISTORY_MAX_MESSAGE_CHARS).collect();
        message.push('\u{2026}');
        *truncated = true;
    }
    let raw_title = message.lines().next().unwrap_or("无提交信息").to_string();
    let mut title = raw_title;
    if title.chars().count() > HISTORY_MAX_TITLE_CHARS {
        title = title.chars().take(HISTORY_MAX_TITLE_CHARS).collect();
        title.push('\u{2026}');
        *truncated = true;
    }
    let branches = decorations(fields[8]);
    let is_stash = branches.iter().any(|reference| reference == "refs/stash");
    Some(RepositoryCommit {
        id: full_hash.chars().take(7).collect(),
        full_hash,
        parent: parents.first().cloned(),
        parents: parents.clone(),
        lane: 0,
        color: LANE_COLORS[0].into(),
        title,
        message,
        author: fields[2].to_string(),
        email: fields[3].to_string(),
        committer: fields[4].to_string(),
        committer_email: fields[5].to_string(),
        avatar: initials(fields[2]),
        time: fields[7].to_string(),
        author_time: fields[6].to_string(),
        commit_time: fields[7].to_string(),
        branches,
        status: if is_stash {
            Some("stash".into())
        } else if parents.len() > 1 {
            Some("merge".into())
        } else {
            None
        },
        files: 0,
        additions: 0,
        deletions: 0,
    })
}

/// stash 辅助提交（index/未跟踪残留）的流式剪枝判定：
/// 返回 Some(true) 表示该提交应剪枝跳过。`stash_helper_parents` 在遇到
/// stash 提交时登记其第二父，之后凡命中集合且无分支装饰的提交都被剔除——
/// 与批读模型「先全量收集再 retain」的语义等价，但可以逐条流式执行。
pub(crate) fn stash_prune_decision(
    commit: &RepositoryCommit,
    stash_helper_parents: &mut HashSet<String>,
) -> bool {
    if commit.status.as_deref() == Some("stash") {
        stash_helper_parents.extend(commit.parents.iter().skip(1).cloned());
        return false;
    }
    stash_helper_parents.contains(&commit.full_hash) && commit.branches.is_empty()
}

/// 跨页一致的流式 lane 分配：等价于对「全量历史」执行 `assign_lanes`。
/// 依据：`git log --date-order` 保证父提交排在子提交之后，因此处理任意
/// 前缀时，为本条全部父预留轨道与全量视图里「父在 known 集合中」的语义
/// 一致；`active` 状态跨页携带，已发行的 lane 永不随翻页漂移。
/// stash 提交只为第一父预留（index 父已被剪枝），与批读 retain 后再分道等价。
fn assign_lane_streaming(active: &mut HashMap<String, usize>, commit: &mut RepositoryCommit) {
    let occupied: HashSet<usize> = active.values().copied().collect();
    let lane = active.remove(&commit.full_hash).unwrap_or_else(|| {
        (0..)
            .find(|candidate| !occupied.contains(candidate))
            .unwrap_or(0)
    });
    commit.lane = lane;
    commit.color = LANE_COLORS[lane % LANE_COLORS.len()].into();

    let mut reserved: HashSet<usize> = active.values().copied().collect();
    let parents: &[String] = if commit.status.as_deref() == Some("stash") {
        commit
            .parents
            .first()
            .map(|_| &commit.parents[..1])
            .unwrap_or(&[])
    } else {
        &commit.parents
    };
    for (index, parent) in parents.iter().enumerate() {
        if active.contains_key(parent) {
            continue;
        }
        let parent_lane = if index == 0 && !reserved.contains(&lane) {
            lane
        } else {
            (0..)
                .find(|candidate| !reserved.contains(candidate))
                .unwrap_or(0)
        };
        active.insert(parent.clone(), parent_lane);
        reserved.insert(parent_lane);
    }
}

/// 提交图谱批读入口：优先 gix 进程内遍历（Phase 2 P2c），失败回退 Git CLI。
/// 两侧产出经同一套 `commit_from_record`/stash 剪枝/分道后处理，保证字段级一致。
pub(crate) fn parse_commits(path: &Path, limit: usize) -> Vec<RepositoryCommit> {
    if let Ok(commits) = crate::git_gix::parse_commits(path, limit) {
        return commits;
    }
    parse_commits_cli(path, limit)
}

pub(crate) fn parse_commits_cli(path: &Path, limit: usize) -> Vec<RepositoryCommit> {
    let max_count = format!(
        "--max-count={}",
        limit.clamp(COMMIT_GRAPH_LIMIT, MAX_COMMIT_GRAPH_LIMIT)
    );
    let output = optional_git_output(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "log",
            "--all",
            // Keep parents below their children while otherwise preferring
            // commit-date order. Unlike --topo-order, this does not move an
            // older side-branch commit ahead of a newer independent merge.
            "--date-order",
            &max_count,
            "--date=iso-strict",
            HISTORY_GRAPH_FORMAT,
        ],
    );

    let mut truncation_seen = false;
    let mut commits: Vec<RepositoryCommit> = output
        .split('\x1e')
        .filter_map(|record| commit_from_record(record, &mut truncation_seen))
        .collect();
    let mut stash_helper_parents: HashSet<String> = HashSet::new();
    commits.retain(|commit| !stash_prune_decision(commit, &mut stash_helper_parents));
    assign_lanes(&mut commits);
    commits
}

// ---------------------------------------------------------------------------
// W3-3 游标式流式历史：分页续读 / 跨页 lane 一致 / 有界 / 可取消
//
// 模型：一次「开始」= 一个持续读取中的 `git log` 子进程会话（不带 --max-count）。
// `git log` 在启动时解析引用并锁定遍历快照，因此翻页期间新产生的提交不会插入
// 已发行部分——游标即「同一进程已读到的位置」，天然稳定、不重不漏。取消 = kill
// 子进程并 wait 回收（不留僵尸）。有界性：每页受条数上限与字节预算双控；字节
// 预算只推迟记录（留在管道里，下一页继续读），绝不丢数据；单条记录的
// title/message 超字符预算时显式截断并置 `truncated` + `notice`。
// ---------------------------------------------------------------------------

const HISTORY_PAGE_DEFAULT: usize = 500;
const HISTORY_PAGE_MAX: usize = 2_000;
/// 单次 IPC 响应的字节预算（README：缓存条数与字节双上限）。
const HISTORY_PAGE_MAX_BYTES: usize = 1024 * 1024;
const HISTORY_MAX_TITLE_CHARS: usize = 400;
const HISTORY_MAX_MESSAGE_CHARS: usize = 4_000;
/// 全仓库并存的流会话上限：超限按最早创建淘汰（kill + wait）。
/// 取 24：桌面端同时最多 4 仓库 × 3 类流 = 12，再留一倍余量给并行集成测试，
/// 避免淘汰误伤其他会话。
const HISTORY_MAX_SESSIONS: usize = 24;

const HISTORY_FILE_FORMAT: &str =
    "--pretty=format:%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%cn%x1f%ce%x1f%cI%x1f%s%x1f%B%x1d";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HistoryStreamKind {
    Graph,
    File,
    Line,
}

impl HistoryStreamKind {
    fn label(self) -> &'static str {
        match self {
            HistoryStreamKind::Graph => "graph",
            HistoryStreamKind::File => "file",
            HistoryStreamKind::Line => "line",
        }
    }
}

struct HistoryStream {
    id: String,
    sequence: u64,
    root: PathBuf,
    kind: HistoryStreamKind,
    child: std::process::Child,
    reader: BufReader<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    /// Graph 流跨页 lane 状态（等价于对全量历史执行 `assign_lanes`）。
    lanes: HashMap<String, usize>,
    /// Graph 流式剪枝：stash 辅助提交集合。
    stash_helper_parents: HashSet<String>,
    emitted: usize,
    finished: bool,
    exit_notice: Option<String>,
}

impl HistoryStream {
    /// 读取下一条 `\x1e` 分隔记录（不含分隔符）。None = EOF 且无残留记录。
    /// 未读的字节留在管道/BufReader 中，因此「按预算停页」不丢任何数据。
    fn read_record(&mut self) -> Option<Vec<u8>> {
        if self.finished {
            return None;
        }
        enum Step {
            End,
            Take(usize),
            Keep(usize),
        }
        let mut record: Vec<u8> = Vec::new();
        loop {
            let step = match self.reader.fill_buf() {
                Ok(chunk) if chunk.is_empty() => Step::End,
                Ok(chunk) => match chunk.iter().position(|byte| *byte == b'\x1e') {
                    Some(position) => Step::Take(position),
                    None => Step::Keep(chunk.len()),
                },
                Err(_) => Step::End,
            };
            match step {
                Step::Take(position) => {
                    if let Ok(chunk) = self.reader.fill_buf() {
                        record.extend_from_slice(&chunk[..position]);
                        self.reader.consume(position + 1);
                    }
                    return Some(record);
                }
                Step::Keep(length) => {
                    let mut consumed = false;
                    if let Ok(chunk) = self.reader.fill_buf() {
                        record.extend_from_slice(chunk);
                        self.reader.consume(length);
                        consumed = true;
                    }
                    if !consumed {
                        return if record.is_empty() {
                            None
                        } else {
                            Some(record)
                        };
                    }
                }
                Step::End => {
                    self.finish();
                    return if record.is_empty() {
                        None
                    } else {
                        Some(record)
                    };
                }
            }
        }
    }

    /// EOF 收尾：先抽干 stderr（防子进程被写满的 stderr 管道卡住），再 wait 回收。
    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let stderr_text = self
            .stderr
            .take()
            .map(|mut pipe| {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text.trim().to_string()
            })
            .unwrap_or_default();
        let exited = self.child.wait();
        let failed = exited.map(|status| !status.success()).unwrap_or(false);
        if failed && self.emitted == 0 && !stderr_text.is_empty() {
            self.exit_notice = Some(format!("无法读取提交历史：{stderr_text}"));
        }
    }

    /// 中止：kill + wait，确保子进程被回收、不留僵尸。
    fn abort(&mut self) {
        let already_reaped = self.finished;
        self.finished = true;
        let _ = self.child.kill();
        if !already_reaped {
            let _ = self.child.wait();
        }
    }

    fn page_shell(&self) -> RepositoryHistoryPage {
        RepositoryHistoryPage {
            session_id: self.id.clone(),
            kind: self.kind.label().to_string(),
            commits: Vec::new(),
            entries: Vec::new(),
            emitted: self.emitted,
            has_more: !self.finished,
            truncated: false,
            notice: None,
            page_bytes: 0,
        }
    }
}

impl Drop for HistoryStream {
    fn drop(&mut self) {
        self.abort();
    }
}

static HISTORY_STREAM_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static HISTORY_STREAMS: OnceLock<Mutex<HashMap<String, HistoryStream>>> = OnceLock::new();

fn history_streams() -> &'static Mutex<HashMap<String, HistoryStream>> {
    HISTORY_STREAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn clamp_history_page(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(HISTORY_PAGE_DEFAULT)
        .clamp(1, HISTORY_PAGE_MAX)
}

/// 启动（或替换）一个历史流会话：同仓库同类型的旧流先被 kill+wait——
/// 「发新请求即中止旧任务」的落点；再按创建序淘汰超限的最老会话。
fn begin_history_stream(
    root: PathBuf,
    kind: HistoryStreamKind,
    args: &[String],
) -> Result<String, String> {
    #[cfg(test)]
    isolate_test_git_environment();
    let mut command = Command::new("git");
    command.arg("-C").arg(&root).args(args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Git 历史流：{error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法接管 Git 历史流输出".to_string())?;
    let stderr = child.stderr.take();
    let sequence = HISTORY_STREAM_SEQUENCE.fetch_add(1, Ordering::SeqCst);
    let id = format!("hist-{sequence}");
    let stream = HistoryStream {
        id: id.clone(),
        sequence,
        root: root.clone(),
        kind,
        child,
        reader: BufReader::new(stdout),
        stderr,
        lanes: HashMap::new(),
        stash_helper_parents: HashSet::new(),
        emitted: 0,
        finished: false,
        exit_notice: None,
    };
    let mut registry = history_streams()
        .lock()
        .map_err(|_| "历史流注册表锁失效".to_string())?;
    let stale: Vec<String> = registry
        .iter()
        .filter(|(_, existing)| existing.root == root && existing.kind == kind)
        .map(|(key, _)| key.clone())
        .collect();
    for key in stale {
        if let Some(mut old) = registry.remove(&key) {
            old.abort();
        }
    }
    while registry.len() >= HISTORY_MAX_SESSIONS {
        let oldest = registry
            .iter()
            .min_by_key(|(_, existing)| existing.sequence)
            .map(|(key, _)| key.clone());
        match oldest {
            Some(key) => {
                if let Some(mut evicted) = registry.remove(&key) {
                    evicted.abort();
                }
            }
            None => break,
        }
    }
    registry.insert(id.clone(), stream);
    Ok(id)
}

/// 从会话续取一页（Graph 流：流式剪枝 + 跨页 lane + 字节预算）。
fn fill_graph_page(stream: &mut HistoryStream, page_size: usize) -> RepositoryHistoryPage {
    let mut page = stream.page_shell();
    let mut truncated = false;
    let mut bytes = 0usize;
    let target = stream.emitted + page_size;
    while stream.emitted < target && bytes < HISTORY_PAGE_MAX_BYTES {
        let Some(record) = stream.read_record() else {
            page.has_more = false;
            page.notice = stream.exit_notice.clone();
            break;
        };
        bytes += record.len();
        let Some(mut commit) =
            commit_from_record(&String::from_utf8_lossy(&record), &mut truncated)
        else {
            continue;
        };
        if stash_prune_decision(&commit, &mut stream.stash_helper_parents) {
            continue;
        }
        assign_lane_streaming(&mut stream.lanes, &mut commit);
        stream.emitted += 1;
        page.commits.push(commit);
    }
    page.emitted = stream.emitted;
    page.truncated = truncated;
    if truncated && page.notice.is_none() {
        page.notice =
            Some("部分提交标题/正文超出字符预算，已显式截断（单条上限 400/4000 字符）".into());
    }
    page.page_bytes = bytes;
    page
}

/// 从会话续取一页（File/Line 流：无 lane，保留 --follow / -L 语义）。
fn fill_entry_page(stream: &mut HistoryStream, page_size: usize) -> RepositoryHistoryPage {
    let mut page = stream.page_shell();
    let mut truncated = false;
    let mut bytes = 0usize;
    let target = stream.emitted + page_size;
    while stream.emitted < target && bytes < HISTORY_PAGE_MAX_BYTES {
        let Some(record) = stream.read_record() else {
            page.has_more = false;
            page.notice = stream.exit_notice.clone();
            break;
        };
        bytes += record.len();
        let text = String::from_utf8_lossy(&record).to_string();
        let Some(entry) = file_history_entry_from_record(&text, &mut truncated) else {
            continue;
        };
        stream.emitted += 1;
        page.entries.push(entry);
    }
    page.emitted = stream.emitted;
    page.truncated = truncated;
    if truncated && page.notice.is_none() {
        page.notice =
            Some("部分提交标题/正文超出字符预算，已显式截断（单条上限 400/4000 字符）".into());
    }
    page.page_bytes = bytes;
    page
}

fn history_page(
    session_id: &str,
    expected: HistoryStreamKind,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    let limit = clamp_history_page(page_size);
    let mut registry = history_streams()
        .lock()
        .map_err(|_| "历史流注册表锁失效".to_string())?;
    let stream = registry
        .get_mut(session_id)
        .ok_or_else(|| format!("历史流会话 {session_id} 不存在或已结束"))?;
    if stream.kind != expected {
        return Err(format!(
            "历史流类型不匹配：会话是 {}，翻页接口要求 {}",
            stream.kind.label(),
            expected.label()
        ));
    }
    Ok(match stream.kind {
        HistoryStreamKind::Graph => fill_graph_page(stream, limit),
        HistoryStreamKind::File | HistoryStreamKind::Line => fill_entry_page(stream, limit),
    })
}

pub fn start_repository_history_stream(
    repository_path: &str,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    let root = repository_root(repository_path)?;
    let args: Vec<String> = [
        "-c".into(),
        "core.quotepath=false".into(),
        "log".into(),
        "--all".into(),
        // 与批读模型同一排序不变量：父提交一定排在子提交之后（游标与 lane 前提）。
        "--date-order".into(),
        "--date=iso-strict".into(),
        HISTORY_GRAPH_FORMAT.into(),
    ]
    .to_vec();
    let id = begin_history_stream(root, HistoryStreamKind::Graph, &args)?;
    history_page(&id, HistoryStreamKind::Graph, page_size)
}

pub fn load_repository_history_next_page(
    session_id: &str,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    history_page(session_id, HistoryStreamKind::Graph, page_size)
}

pub fn start_repository_file_history_stream(
    repository_path: &str,
    file_path: &str,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let args: Vec<String> = [
        "-c".into(),
        "core.quotepath=false".into(),
        "log".into(),
        "--all".into(),
        "--date-order".into(),
        // --follow 保留：重命名跨越页边界时仍可继续追踪。
        "--follow".into(),
        "--date=iso-strict".into(),
        HISTORY_FILE_FORMAT.into(),
        "--".into(),
        file_path,
    ]
    .to_vec();
    let id = begin_history_stream(root, HistoryStreamKind::File, &args)?;
    history_page(&id, HistoryStreamKind::File, page_size)
}

pub fn load_repository_file_history_next_page(
    session_id: &str,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    history_page(session_id, HistoryStreamKind::File, page_size)
}

pub fn start_repository_line_history_stream(
    repository_path: &str,
    file_path: &str,
    line: usize,
    revision: Option<&str>,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    if line == 0 || line > 10_000_000 {
        return Err("行号必须在 1 到 10000000 之间".into());
    }
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let revision = resolve_commit(&root, revision.unwrap_or("HEAD").trim())?;
    let line_range = format!("{line},{line}:{file_path}");
    let args: Vec<String> = [
        "-c".into(),
        "core.quotepath=false".into(),
        "log".into(),
        "--date=iso-strict".into(),
        "--no-color".into(),
        HISTORY_FILE_FORMAT.into(),
        revision,
        "-L".into(),
        line_range,
    ]
    .to_vec();
    let id = begin_history_stream(root, HistoryStreamKind::Line, &args)?;
    history_page(&id, HistoryStreamKind::Line, page_size)
}

pub fn load_repository_line_history_next_page(
    session_id: &str,
    page_size: Option<usize>,
) -> Result<RepositoryHistoryPage, String> {
    history_page(session_id, HistoryStreamKind::Line, page_size)
}

/// 取消单个流会话：kill + wait（不留僵尸），返回会话是否存在过。
pub fn cancel_repository_history_stream(session_id: &str) -> bool {
    if let Ok(mut registry) = history_streams().lock() {
        if let Some(mut stream) = registry.remove(session_id) {
            stream.abort();
            return true;
        }
    }
    false
}

/// 取消该仓库的全部流会话（切仓库/换分支时前端必须先调用）。
pub fn cancel_repository_history(repository_path: &str) -> usize {
    let Ok(root) = repository_root(repository_path) else {
        return 0;
    };
    let Ok(mut registry) = history_streams().lock() else {
        return 0;
    };
    let stale: Vec<String> = registry
        .iter()
        .filter(|(_, stream)| stream.root == root)
        .map(|(key, _)| key.clone())
        .collect();
    let count = stale.len();
    for key in stale {
        if let Some(mut stream) = registry.remove(&key) {
            stream.abort();
        }
    }
    count
}

fn collect_numstat(path: &Path, args: &[&str], stats: &mut HashMap<String, (usize, usize)>) {
    for line in optional_git_output(path, args).lines() {
        let columns: Vec<&str> = line.splitn(3, '\t').collect();
        if columns.len() != 3 {
            continue;
        }
        let value = stats.entry(columns[2].to_string()).or_default();
        value.0 += columns[0].parse().unwrap_or(0);
        value.1 += columns[1].parse().unwrap_or(0);
    }
}

fn porcelain_file_type(code: &str) -> &'static str {
    if matches!(code, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU") {
        "U"
    } else if code == "??" || code.contains('A') {
        "A"
    } else if code.contains('D') {
        "D"
    } else if code.contains('R') {
        "R"
    } else {
        "M"
    }
}

fn parse_changed_files(path: &Path) -> Vec<RepositoryFile> {
    let mut stats: HashMap<String, (usize, usize)> = HashMap::new();
    collect_numstat(
        path,
        &["-c", "core.quotepath=false", "diff", "--numstat", "--"],
        &mut stats,
    );
    collect_numstat(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--numstat",
            "--",
        ],
        &mut stats,
    );

    let status = optional_git_output(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ],
    );
    status
        .lines()
        .filter_map(|line| {
            if line.len() < 3 {
                return None;
            }
            let code = &line[..2];
            let raw_path = line[3..].trim();
            let file_path = raw_path
                .rsplit_once(" -> ")
                .map(|(_, next)| next)
                .unwrap_or(raw_path)
                .trim_matches('"')
                .to_string();
            let file_type = porcelain_file_type(code);
            let bytes = code.as_bytes();
            let staged = code != "??" && bytes.first().is_some_and(|value| *value != b' ');
            let unstaged = code == "??" || bytes.get(1).is_some_and(|value| *value != b' ');
            let (add, del) = stats.get(&file_path).copied().unwrap_or((0, 0));
            Some(RepositoryFile {
                path: file_path,
                r#type: file_type.into(),
                add,
                del,
                staged,
                unstaged,
                incoming: false,
            })
        })
        .collect()
}

fn incoming_changed_paths(path: &Path) -> HashSet<String> {
    optional_git_output(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--name-only",
            "--no-renames",
            "HEAD...@{upstream}",
            "--",
        ],
    )
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .map(|line| line.trim_matches('"').to_string())
    .collect()
}

fn index_entries(
    path: &Path,
) -> (
    HashMap<String, (String, String)>,
    HashSet<String>,
    HashSet<String>,
) {
    let mut entries = HashMap::new();
    let mut gitlinks = HashSet::new();
    let mut conflicts = HashSet::new();
    for line in optional_git_output(
        path,
        &["-c", "core.quotepath=false", "ls-files", "--stage", "--"],
    )
    .lines()
    {
        let Some((metadata, file_path)) = line.split_once('\t') else {
            continue;
        };
        let fields: Vec<&str> = metadata.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let file_path = file_path.trim_matches('"').to_string();
        if fields[0] == "160000" {
            gitlinks.insert(file_path.clone());
        }
        if fields[2] == "0" {
            entries.insert(file_path, (fields[0].to_string(), fields[1].to_string()));
        } else {
            conflicts.insert(file_path);
        }
    }
    (entries, gitlinks, conflicts)
}

fn head_gitlink_paths(path: &Path) -> HashSet<String> {
    optional_git_output(
        path,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--full-tree",
            "HEAD",
        ],
    )
    .lines()
    .filter_map(|line| {
        let (metadata, file_path) = line.split_once('\t')?;
        metadata
            .starts_with("160000 ")
            .then(|| file_path.trim_matches('"').to_string())
    })
    .collect()
}

fn gitlink_paths(path: &Path) -> HashSet<String> {
    let (_, mut gitlinks, _) = index_entries(path);
    gitlinks.extend(head_gitlink_paths(path));
    gitlinks
}

fn stashable_changed_paths(path: &Path) -> Vec<String> {
    let gitlinks = gitlink_paths(path);
    parse_changed_files(path)
        .into_iter()
        .filter(|file| !gitlinks.contains(&file.path))
        .map(|file| file.path)
        .collect()
}

fn with_gitlinks_excluded_from_stash<T>(
    path: &Path,
    action: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let changed: HashSet<String> = parse_changed_files(path)
        .into_iter()
        .map(|file| file.path)
        .collect();
    let (index, index_gitlinks, conflicts) = index_entries(path);
    let mut gitlinks = head_gitlink_paths(path);
    gitlinks.extend(index_gitlinks);
    let changed_gitlinks: Vec<String> = gitlinks
        .into_iter()
        .filter(|file_path| changed.contains(file_path))
        .collect();
    if changed_gitlinks
        .iter()
        .any(|file_path| conflicts.contains(file_path))
    {
        return Err("Gitlink 存在未解决冲突，无法安全创建 Stash".into());
    }
    if changed_gitlinks.is_empty() {
        return action();
    }

    let states: Vec<(String, Option<(String, String)>)> = changed_gitlinks
        .iter()
        .map(|file_path| (file_path.clone(), index.get(file_path).cloned()))
        .collect();
    let mut reset_args = vec!["reset".to_string(), "-q".into(), "HEAD".into(), "--".into()];
    reset_args.extend(changed_gitlinks);
    git_output_owned(path, &reset_args)?;
    let result = action();

    let mut restore_error = None;
    for (file_path, state) in states {
        let restored = if let Some((mode, hash)) = state {
            git_output_owned(
                path,
                &[
                    "update-index".into(),
                    "--add".into(),
                    "--cacheinfo".into(),
                    mode,
                    hash,
                    file_path,
                ],
            )
        } else {
            git_output_owned(
                path,
                &[
                    "update-index".into(),
                    "--force-remove".into(),
                    "--".into(),
                    file_path,
                ],
            )
        };
        if let Err(error) = restored {
            restore_error = Some(error);
            break;
        }
    }
    match (result, restore_error) {
        (Ok(value), None) => Ok(value),
        (Err(error), None) => Err(error),
        (Ok(_), Some(error)) => Err(format!(
            "Stash 已创建，但恢复 Gitlink 索引状态失败：{error}"
        )),
        (Err(error), Some(restore_error)) => Err(format!(
            "{error}\n同时恢复 Gitlink 索引状态失败：{restore_error}"
        )),
    }
}

fn hunk_start(header: &str, marker: char) -> Option<usize> {
    header
        .split_whitespace()
        .find(|part| part.starts_with(marker))
        .and_then(|part| part.trim_start_matches(marker).split(',').next())
        .and_then(|value| value.parse::<usize>().ok())
}

fn parse_diff_text(diff: &str, show_whitespace: bool) -> Vec<DiffLine> {
    let mut rows: Vec<DiffLine> = Vec::new();
    let mut old_line = 0usize;
    let mut next_line = 0usize;
    let mut in_hunk = false;
    // Git separates patch records with LF. A preceding CR belongs to the file
    // content and must survive round trips through partial staging patches.
    for line in diff.split_terminator('\n') {
        if line.starts_with("@@") {
            old_line = hunk_start(line, '-').unwrap_or(1);
            next_line = hunk_start(line, '+').unwrap_or(1);
            in_hunk = true;
            continue;
        }
        if line.starts_with("\\ No newline") {
            if let Some(row) = rows.last_mut() {
                row.old_no_newline = row.kind != "add";
                row.new_no_newline = row.kind != "del";
            }
            continue;
        }
        if !in_hunk {
            continue;
        }
        let mut chars = line.chars();
        let prefix = chars.next().unwrap_or(' ');
        let code = chars.collect::<String>();
        let display_code = code.strip_suffix('\r').unwrap_or(&code).to_string();
        match prefix {
            '+' => {
                rows.push(DiffLine {
                    old: None,
                    next: Some(next_line),
                    kind: "add".into(),
                    code: display_code,
                    old_code: None,
                    new_code: Some(code),
                    old_no_newline: false,
                    new_no_newline: false,
                });
                next_line += 1;
            }
            '-' => {
                rows.push(DiffLine {
                    old: Some(old_line),
                    next: None,
                    kind: "del".into(),
                    code: display_code,
                    old_code: Some(code),
                    new_code: None,
                    old_no_newline: false,
                    new_no_newline: false,
                });
                old_line += 1;
            }
            ' ' => {
                rows.push(DiffLine {
                    old: Some(old_line),
                    next: Some(next_line),
                    kind: "same".into(),
                    code: display_code,
                    old_code: Some(code.clone()),
                    new_code: Some(code),
                    old_no_newline: false,
                    new_no_newline: false,
                });
                old_line += 1;
                next_line += 1;
            }
            _ => {}
        }
    }

    if show_whitespace {
        return rows;
    }

    let mut normalized = Vec::with_capacity(rows.len());
    let mut index = 0;
    while index < rows.len() {
        if rows[index].kind == "same" {
            normalized.push(rows[index].clone());
            index += 1;
            continue;
        }
        let start = index;
        while index < rows.len() && rows[index].kind != "same" {
            index += 1;
        }
        let deletions: Vec<(usize, DiffLine)> = rows[start..index]
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind == "del")
            .map(|(offset, row)| (start + offset, row.clone()))
            .collect();
        let additions: Vec<(usize, DiffLine)> = rows[start..index]
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind == "add")
            .map(|(offset, row)| (start + offset, row.clone()))
            .collect();
        let mut pending_deletions = Vec::new();
        let mut pending_additions = Vec::new();
        for pair_index in 0..deletions.len().max(additions.len()) {
            let deletion = deletions.get(pair_index).map(|(_, row)| row);
            let addition = additions.get(pair_index).map(|(_, row)| row);
            if let (Some(deletion), Some(addition)) = (deletion, addition) {
                if deletion.code.trim() == addition.code.trim() {
                    normalized.append(&mut pending_deletions);
                    normalized.append(&mut pending_additions);
                    normalized.push(DiffLine {
                        old: deletion.old,
                        next: addition.next,
                        kind: "same".into(),
                        code: addition.code.clone(),
                        old_code: deletion.old_code.clone(),
                        new_code: addition.new_code.clone(),
                        old_no_newline: deletion.old_no_newline,
                        new_no_newline: addition.new_no_newline,
                    });
                    continue;
                }
            }
            if let Some(row) = deletion {
                pending_deletions.push(row.clone());
            }
            if let Some(row) = addition {
                pending_additions.push(row.clone());
            }
        }
        normalized.append(&mut pending_deletions);
        normalized.append(&mut pending_additions);
    }
    normalized
}

pub fn parse_diff(
    path: &Path,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let mut args = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-color",
        "--unified=100000",
        "HEAD",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    args.push("--".into());
    args.push(file_path.into());
    let diff = optional_git_output(path, &args.iter().map(String::as_str).collect::<Vec<_>>());
    let mut rows = parse_diff_text(&diff, show_whitespace);
    if rows.is_empty() && !git_success(path, &["ls-files", "--error-unmatch", "--", file_path]) {
        let root = path
            .canonicalize()
            .map_err(|error| format!("无法访问仓库：{error}"))?;
        let candidate = path.join(file_path);
        if candidate.exists() {
            let resolved = candidate
                .canonicalize()
                .map_err(|error| format!("无法访问文件：{error}"))?;
            if !resolved.starts_with(&root) {
                return Err("文件路径超出仓库范围".into());
            }
            let content = std::fs::read_to_string(&resolved)
                .map_err(|_| "暂不支持预览二进制文件".to_string())?;
            let line_count = content.lines().count();
            rows = content
                .lines()
                .enumerate()
                .map(|(index, code)| DiffLine {
                    old: None,
                    next: Some(index + 1),
                    kind: "add".into(),
                    code: code.to_string(),
                    old_code: None,
                    new_code: Some(code.to_string()),
                    old_no_newline: false,
                    new_no_newline: !content.ends_with('\n') && index + 1 == line_count,
                })
                .collect();
        }
    }
    Ok(rows)
}

pub fn parse_unstaged_diff(
    path: &Path,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let file_path = validated_file_path(file_path)?;
    let mut args = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-color",
        "--unified=100000",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    args.push("--".into());
    args.push(file_path.clone());
    let diff = optional_git_output(path, &args.iter().map(String::as_str).collect::<Vec<_>>());
    let mut rows = parse_diff_text(&diff, show_whitespace);
    if rows.is_empty() && !git_success(path, &["ls-files", "--error-unmatch", "--", &file_path]) {
        let root = path
            .canonicalize()
            .map_err(|error| format!("无法访问仓库：{error}"))?;
        let candidate = root.join(&file_path);
        if candidate.exists() {
            let resolved = candidate
                .canonicalize()
                .map_err(|error| format!("无法访问文件：{error}"))?;
            if !resolved.starts_with(&root) {
                return Err("文件路径超出仓库范围".into());
            }
            let content = std::fs::read_to_string(&resolved)
                .map_err(|_| "暂不支持预览二进制文件".to_string())?;
            let line_count = content.lines().count();
            rows = content
                .lines()
                .enumerate()
                .map(|(index, code)| DiffLine {
                    old: None,
                    next: Some(index + 1),
                    kind: "add".into(),
                    code: code.to_string(),
                    old_code: None,
                    new_code: Some(code.to_string()),
                    old_no_newline: false,
                    new_no_newline: !content.ends_with('\n') && index + 1 == line_count,
                })
                .collect();
        }
    }
    Ok(rows)
}

pub fn parse_staged_diff(
    path: &Path,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let file_path = validated_file_path(file_path)?;
    let mut args = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--cached",
        "--no-color",
        "--unified=100000",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    args.push("--".into());
    args.push(file_path);
    let diff = optional_git_output(path, &args.iter().map(String::as_str).collect::<Vec<_>>());
    Ok(parse_diff_text(&diff, show_whitespace))
}

fn resolve_commit(path: &Path, reference: &str) -> Result<String, String> {
    let object = git_output_owned(
        path,
        &[
            "rev-parse".into(),
            "--verify".into(),
            "--end-of-options".into(),
            reference.into(),
        ],
    )?
    .trim()
    .to_string();
    if object.len() != 40 || !object.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("无效的提交或分支：{reference}"));
    }
    let commit = git_output_owned(
        path,
        &[
            "rev-parse".into(),
            "--verify".into(),
            format!("{object}^{{commit}}"),
        ],
    )?
    .trim()
    .to_string();
    if commit.len() != 40 || !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("无效的提交或分支：{reference}"));
    }
    Ok(commit)
}

pub fn parse_compare_diff(
    repository_path: &str,
    base: &str,
    target: &str,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let base_hash = resolve_commit(&root, base)?;
    let target_hash = resolve_commit(&root, target)?;
    let range = format!("{base_hash}..{target_hash}");
    let mut args = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "diff".into(),
        "--no-color".into(),
        range,
        "--unified=100000".into(),
    ];
    args.push("--".into());
    args.push(file_path);
    let diff = git_output_owned(&root, &args)?;
    Ok(parse_diff_text(&diff, show_whitespace))
}

fn parse_worktrees(path: &Path) -> Vec<RepositoryWorktree> {
    optional_git_output(path, &["worktree", "list", "--porcelain"])
        .split("\n\n")
        .filter_map(|record| {
            let mut worktree = RepositoryWorktree {
                path: String::new(),
                branch: None,
                head: None,
                bare: false,
                locked: None,
                prunable: None,
            };
            for line in record.lines() {
                if let Some(value) = line.strip_prefix("worktree ") {
                    worktree.path = value.to_string();
                } else if let Some(value) = line.strip_prefix("HEAD ") {
                    worktree.head = Some(value.to_string());
                } else if let Some(value) = line.strip_prefix("branch ") {
                    worktree.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_string(),
                    );
                } else if line == "bare" {
                    worktree.bare = true;
                } else if let Some(value) = line.strip_prefix("locked") {
                    worktree.locked = Some(value.trim().to_string());
                } else if let Some(value) = line.strip_prefix("prunable") {
                    worktree.prunable = Some(value.trim().to_string());
                }
            }
            (!worktree.path.is_empty()).then_some(worktree)
        })
        .collect()
}

pub(crate) fn parse_submodules(path: &Path) -> Vec<RepositorySubmodule> {
    optional_git_output(path, &["submodule", "status", "--recursive"])
        .lines()
        .filter_map(|line| {
            let marker = line.chars().next()?;
            let fields: Vec<&str> = line[marker.len_utf8()..].split_whitespace().collect();
            if fields.len() < 2 {
                return None;
            }
            let status = match marker {
                ' ' => "ok",
                '+' => "modified",
                '-' => "uninitialized",
                'U' => "missing",
                _ => "unknown",
            };
            let branch = fields
                .get(2)
                .map(|value| value.trim_matches(&['(', ')'][..]).to_string());
            Some(RepositorySubmodule {
                path: fields[1].to_string(),
                hash: fields[0].to_string(),
                status: status.into(),
                branch,
            })
        })
        .collect()
}

fn normalized_path_key(path: &Path) -> String {
    // `git worktree list --porcelain` 返回的是 Git 解析符号链接后的真实路径（macOS 的
    // TMPDIR /var/… 实为 /private/var/… 的链接），而调用方手里的路径往往仍带符号链接段。
    // 直接做字符串比较会把同一个 worktree 判成“不存在”，导致：
    //   1) 面板列出 worktree 后，锁定/移除报「Worktree 不存在」；
    //   2) create_repository_worktree 的重复注册检查失效（该目录已经是 Worktree 判不出来）；
    //   3) remove_repository_worktree 的「不能移除当前 Worktree」护栏失效——这条最危险，
    //      用户能在主仓库里移除自身 worktree 目录。
    // 先尝试 canonicalize：路径本身不存在时（尚未创建或已被删除）退化为对父目录解析后
    // 再拼接文件名，全部失败才回退到原始字符串归一化。
    // 写法与本文件既有的 superproject_working_tree 保持一致，用 display_path 收口：
    // Windows 上 canonicalize 会加 \\?\ 前缀，而 Git 输出的是 C:/… 形式，
    // 不剥前缀就永远不相等（会把这个 macOS 修复变成 Windows 回归）。
    let resolved = path.canonicalize().unwrap_or_else(|_| {
        match (
            path.file_name(),
            path.parent().and_then(|parent| parent.canonicalize().ok()),
        ) {
            (Some(name), Some(parent)) => parent.join(name),
            _ => path.to_path_buf(),
        }
    });
    display_path(&resolved)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn worktree_entry<'a>(
    root: &Path,
    requested_path: &str,
    worktrees: &'a [RepositoryWorktree],
) -> Result<&'a RepositoryWorktree, String> {
    let requested = PathBuf::from(requested_path.trim());
    let requested = if requested.is_absolute() {
        requested
    } else {
        root.join(requested)
    };
    let key = normalized_path_key(&requested);
    worktrees
        .iter()
        .find(|worktree| normalized_path_key(Path::new(&worktree.path)) == key)
        .ok_or_else(|| format!("Worktree 不存在：{}", requested.display()))
}

fn validated_submodule_path(root: &Path, requested_path: &str) -> Result<String, String> {
    let requested = requested_path
        .trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    if requested.is_empty() {
        return Err("Submodule 路径不能为空".into());
    }
    parse_submodules(root)
        .into_iter()
        .find(|submodule| submodule.path.replace('\\', "/") == requested)
        .map(|submodule| submodule.path)
        .ok_or_else(|| format!("Submodule 不存在：{requested}"))
}

pub fn create_repository_worktree(
    repository_path: &str,
    worktree_path: &str,
    branch: &str,
    create_branch: bool,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let requested = worktree_path.trim();
    if requested.is_empty() {
        return Err("Worktree 目录不能为空".into());
    }
    let destination = PathBuf::from(requested);
    let destination = if destination.is_absolute() {
        destination
    } else {
        root.join(destination)
    };
    if parse_worktrees(&root).iter().any(|worktree| {
        normalized_path_key(Path::new(&worktree.path)) == normalized_path_key(&destination)
    }) {
        return Err(format!("该目录已经是 Worktree：{}", destination.display()));
    }

    let branch = branch.trim();
    if branch.is_empty() {
        return Err("Worktree 分支不能为空".into());
    }
    git_output_owned(
        &root,
        &["check-ref-format".into(), "--branch".into(), branch.into()],
    )?;
    let branch_exists = parse_local_branches(&root)
        .iter()
        .any(|item| item == branch);
    if create_branch && branch_exists {
        return Err(format!("分支已存在：{branch}"));
    }
    if !create_branch && !branch_exists {
        return Err(format!("本地分支不存在：{branch}"));
    }

    let mut args = vec!["worktree".into(), "add".into()];
    if create_branch {
        args.extend(["-b".into(), branch.into()]);
    }
    args.push(destination.to_string_lossy().to_string());
    args.push(if create_branch {
        "HEAD".into()
    } else {
        branch.into()
    });
    git_output_owned(&root, &args).map(|_| ())
}

pub fn remove_repository_worktree(
    repository_path: &str,
    worktree_path: &str,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let worktrees = parse_worktrees(&root);
    let worktree = worktree_entry(&root, worktree_path, &worktrees)?;
    if normalized_path_key(Path::new(&worktree.path)) == normalized_path_key(&root) {
        return Err("不能移除当前 Worktree".into());
    }
    git_output_owned(
        &root,
        &["worktree".into(), "remove".into(), worktree.path.clone()],
    )
    .map(|_| ())
}

pub fn set_repository_worktree_lock(
    repository_path: &str,
    worktree_path: &str,
    locked: bool,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let worktrees = parse_worktrees(&root);
    let worktree = worktree_entry(&root, worktree_path, &worktrees)?;
    let args = if locked {
        vec![
            "worktree".into(),
            "lock".into(),
            "--reason".into(),
            "Branchline".into(),
            worktree.path.clone(),
        ]
    } else {
        vec!["worktree".into(), "unlock".into(), worktree.path.clone()]
    };
    git_output_owned(&root, &args).map(|_| ())
}

pub fn prune_repository_worktrees(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    git_output(&root, &["worktree", "prune"]).map(|_| ())
}

pub fn initialize_repository_submodule(
    repository_path: &str,
    submodule_path: &str,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let submodule = validated_submodule_path(&root, submodule_path)?;
    git_output_owned(
        &root,
        &["submodule".into(), "init".into(), "--".into(), submodule],
    )
    .map(|_| ())
}

pub fn update_repository_submodule(
    repository_path: &str,
    submodule_path: Option<&str>,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let mut args = vec![
        "submodule".into(),
        "update".into(),
        "--init".into(),
        "--recursive".into(),
    ];
    if let Some(submodule_path) = submodule_path {
        args.extend([
            "--".into(),
            validated_submodule_path(&root, submodule_path)?,
        ]);
    }
    git_output_owned(&root, &args).map(|_| ())
}

pub fn sync_repository_submodules(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    git_output(&root, &["submodule", "sync", "--recursive"]).map(|_| ())
}

pub fn deinitialize_repository_submodule(
    repository_path: &str,
    submodule_path: &str,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let submodule = validated_submodule_path(&root, submodule_path)?;
    git_output_owned(
        &root,
        &["submodule".into(), "deinit".into(), "--".into(), submodule],
    )
    .map(|_| ())
}

pub(crate) fn parse_branches(path: &Path) -> Vec<String> {
    let mut branches: Vec<String> = optional_git_output(
        path,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .lines()
    .map(str::trim)
    .filter(|branch| !branch.is_empty() && !branch.ends_with("/HEAD"))
    .map(ToString::to_string)
    .collect();
    branches.sort();
    branches.dedup();
    branches
}

pub(crate) fn parse_remote_branches(path: &Path) -> Vec<String> {
    optional_git_output(
        path,
        &["for-each-ref", "--format=%(refname:short)", "refs/remotes"],
    )
    .lines()
    .map(str::trim)
    .filter(|branch| !branch.is_empty() && !branch.ends_with("/HEAD"))
    .map(ToString::to_string)
    .collect()
}

pub(crate) fn parse_local_branches(path: &Path) -> Vec<String> {
    optional_git_output(
        path,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .lines()
    .map(str::trim)
    .filter(|branch| !branch.is_empty())
    .map(ToString::to_string)
    .collect()
}

fn parse_branch_tracking(path: &Path) -> HashMap<String, RepositoryBranchTracking> {
    let mut result = HashMap::new();
    let refs = optional_git_output(
        path,
        &[
            "for-each-ref",
            "--format=%(refname:short)\t%(upstream:short)",
            "refs/heads",
        ],
    );
    for record in refs.lines() {
        let Some((branch, upstream)) = record.split_once('\t') else {
            continue;
        };
        let branch = branch.trim();
        let upstream = upstream.trim();
        if branch.is_empty() {
            continue;
        }
        let (ahead, behind) = if upstream.is_empty() {
            (0, 0)
        } else {
            let range = format!("{branch}...{upstream}");
            let counts = git_output_owned(
                path,
                &[
                    "rev-list".into(),
                    "--left-right".into(),
                    "--count".into(),
                    range,
                ],
            )
            .unwrap_or_default();
            let values: Vec<usize> = counts
                .split_whitespace()
                .take(2)
                .map(|value| value.parse().unwrap_or(0))
                .collect();
            (
                values.first().copied().unwrap_or(0),
                values.get(1).copied().unwrap_or(0),
            )
        };
        result.insert(
            branch.to_string(),
            RepositoryBranchTracking {
                upstream: (!upstream.is_empty()).then_some(upstream.to_string()),
                ahead,
                behind,
            },
        );
    }
    result
}

pub(crate) fn parse_tags(path: &Path) -> Vec<String> {
    optional_git_output(path, &["tag", "--list", "--sort=-creatordate"])
        .lines()
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn parse_stashes(path: &Path) -> Vec<RepositoryStash> {
    optional_git_output(
        path,
        &[
            "stash",
            "list",
            "--pretty=format:%x1e%gd%x1f%H%x1f%gs%x1f%an%x1f%aI",
        ],
    )
    .split('\x1e')
    .filter_map(|record| {
        let fields: Vec<&str> = record.trim().split('\x1f').collect();
        (fields.len() >= 5).then(|| RepositoryStash {
            reference: fields[0].to_string(),
            hash: fields[1].to_string(),
            message: fields[2].to_string(),
            author: fields[3].to_string(),
            time: fields[4].to_string(),
        })
    })
    .collect()
}

fn parse_commit_template(path: &Path) -> Option<RepositoryCommitTemplate> {
    let configured = optional_git_output(path, &["config", "--path", "--get", "commit.template"])
        .trim()
        .to_string();
    if configured.is_empty() {
        return None;
    }
    let configured_path = PathBuf::from(&configured);
    let resolved = if configured_path.is_absolute() {
        configured_path
    } else {
        path.join(configured_path)
    };
    Some(RepositoryCommitTemplate {
        path: resolved.to_string_lossy().to_string(),
        content: std::fs::read_to_string(&resolved).unwrap_or_default(),
    })
}

// `canonicalize` answers with the extended-length form on Windows (`\\?\E:\repo`), which is not what
// the user typed and not what the rest of the app compares against. `\\?\UNC\server\share` maps back
// to the ordinary `\\server\share` spelling.
pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

fn superproject_working_tree(path: &Path) -> Option<String> {
    let value = optional_git_output(path, &["rev-parse", "--show-superproject-working-tree"])
        .trim()
        .to_string();
    if value.is_empty() {
        return None;
    }
    let resolved = std::fs::canonicalize(&value).unwrap_or_else(|_| PathBuf::from(value));
    Some(display_path(&resolved))
}

pub fn repository_root(selected_path: &str) -> Result<PathBuf, String> {
    let selected = Path::new(selected_path);
    if !selected.exists() || !selected.is_dir() {
        return Err("选择的目录不存在".into());
    }
    let root_output = git_output(selected, &["rev-parse", "--show-toplevel"])
        .map_err(|_| "该目录不是 Git 仓库，也不在 Git Worktree 中".to_string())?;
    Ok(PathBuf::from(root_output.trim()))
}

fn git_internal_path(root: &Path, name: &str) -> PathBuf {
    let value = optional_git_output(root, &["rev-parse", "--git-path", name])
        .trim()
        .to_string();
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn operation_steps(root: &Path, range: &str, current_step: usize) -> Vec<RepositoryOperationStep> {
    let output = optional_git_output(
        root,
        &[
            "log",
            "--reverse",
            "--topo-order",
            "--no-merges",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1e",
            range,
        ],
    );
    output
        .split('\x1e')
        .enumerate()
        .filter_map(|(index, record)| {
            let fields: Vec<&str> = record.trim().split('\x1f').collect();
            if fields.len() < 4 || fields[0].is_empty() {
                return None;
            }
            Some(RepositoryOperationStep {
                hash: fields[0].into(),
                short_hash: fields[1].into(),
                title: fields[2].into(),
                author: fields[3].into(),
                status: if index + 1 < current_step {
                    "applied".into()
                } else if index + 1 == current_step {
                    "current".into()
                } else {
                    "pending".into()
                },
            })
        })
        .collect()
}

fn unresolved_paths(root: &Path) -> Vec<String> {
    optional_git_output(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    )
    .lines()
    .map(str::trim)
    .filter(|path| !path.is_empty())
    .map(ToString::to_string)
    .collect()
}

fn sequencer_todo_hashes(todo_path: &Path) -> Vec<String> {
    std::fs::read_to_string(todo_path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            // 行格式为 `<command> [flags] <hash> <subject>`；命令后的第一个非 flag 词元即 hash。
            let mut tokens = line.split_whitespace();
            tokens.next()?;
            tokens
                .find(|token| !token.starts_with('-'))
                .map(ToString::to_string)
        })
        .collect()
}

/// 多提交还原（`git revert A B`）冲突时 Git 只写 REVERT_HEAD + `.git/sequencer/`
/// （todo 含当前条目、head 记原始 HEAD、opts 记 edit 标志）；单提交还原冲突则没有
/// sequencer 目录。这里把两种形态统一折算成步数与步骤列表。
fn revert_steps(
    root: &Path,
    sequencer_dir: &Path,
    todo_hashes: &[String],
    current_step: usize,
) -> Vec<RepositoryOperationStep> {
    let mut steps = Vec::new();
    if let Some(sequence_head) = read_trimmed(&sequencer_dir.join("head")) {
        steps.extend(operation_steps(
            root,
            &format!("{sequence_head}..HEAD"),
            current_step,
        ));
    }
    for (offset, hash) in todo_hashes.iter().enumerate() {
        let full = git_output(root, &["rev-parse", hash])
            .unwrap_or_else(|_| hash.clone())
            .trim()
            .to_string();
        let (title, author) =
            git_output(root, &["show", "-s", "--format=%s%x1f%an", full.as_str()])
                .map(|value| {
                    let mut fields = value.trim().split('\x1f');
                    (
                        fields.next().unwrap_or_default().to_string(),
                        fields.next().unwrap_or_default().to_string(),
                    )
                })
                .unwrap_or_default();
        steps.push(RepositoryOperationStep {
            short_hash: full.chars().take(7).collect(),
            hash: full,
            title,
            author,
            status: if offset == 0 { "current" } else { "pending" }.into(),
        });
    }
    steps
}

fn repository_operation(root: &Path) -> Option<RepositoryOperationState> {
    let conflicts = unresolved_paths(root);
    let merge_head = git_internal_path(root, "MERGE_HEAD");
    let cherry_pick_head = git_internal_path(root, "CHERRY_PICK_HEAD");
    let revert_head = git_internal_path(root, "REVERT_HEAD");
    let rebase_merge = git_internal_path(root, "rebase-merge");
    let rebase_apply = git_internal_path(root, "rebase-apply");
    let (kind, current_step, total_steps, original_branch, onto, current_commit, message, steps) =
        if rebase_merge.is_dir() || rebase_apply.is_dir() {
            let directory = if rebase_merge.is_dir() {
                rebase_merge
            } else {
                rebase_apply
            };
            let current_step = read_trimmed(&directory.join("msgnum"))
                .or_else(|| read_trimmed(&directory.join("next")))
                .and_then(|value| value.parse().ok())
                .unwrap_or(1);
            let total_steps = read_trimmed(&directory.join("end"))
                .or_else(|| read_trimmed(&directory.join("last")))
                .and_then(|value| value.parse().ok())
                .unwrap_or(current_step);
            let onto = read_trimmed(&directory.join("onto"));
            let original_head = read_trimmed(&directory.join("orig-head"))
                .or_else(|| read_trimmed(&git_internal_path(root, "ORIG_HEAD")));
            let original_branch = read_trimmed(&directory.join("head-name"))
                .map(|value| value.trim_start_matches("refs/heads/").to_string());
            let range = match (&onto, &original_head) {
                (Some(onto), Some(head)) => format!("{onto}..{head}"),
                _ => "HEAD".into(),
            };
            let current_commit = read_trimmed(&git_internal_path(root, "REBASE_HEAD"));
            let message = current_commit.as_ref().and_then(|hash| {
                git_output_owned(
                    root,
                    &[
                        "show".into(),
                        "-s".into(),
                        "--format=%s".into(),
                        hash.clone(),
                    ],
                )
                .ok()
                .map(|value| value.trim().to_string())
            });
            (
                "rebase",
                current_step,
                total_steps,
                original_branch,
                onto,
                current_commit,
                message,
                operation_steps(root, &range, current_step),
            )
        } else if merge_head.is_file() {
            let current_commit = read_trimmed(&merge_head);
            let message = read_trimmed(&git_internal_path(root, "MERGE_MSG"));
            (
                "merge",
                1,
                1,
                None,
                None,
                current_commit,
                message,
                Vec::new(),
            )
        } else if revert_head.is_file() {
            // revert 冲突态：Git 留下 REVERT_HEAD 与 MERGE_MSG（首行 `Revert "原标题"`），
            // 但不写 MERGE_HEAD / CHERRY_PICK_HEAD；多提交还原时另有 sequencer 目录。
            let current_commit = read_trimmed(&revert_head);
            let message = read_trimmed(&git_internal_path(root, "MERGE_MSG"))
                .map(|value| value.lines().next().unwrap_or_default().trim().to_string())
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    current_commit.as_ref().and_then(|hash| {
                        git_output_owned(
                            root,
                            &[
                                "show".into(),
                                "-s".into(),
                                "--format=%s".into(),
                                hash.clone(),
                            ],
                        )
                        .ok()
                        .map(|value| value.trim().to_string())
                    })
                });
            let sequencer_dir = git_internal_path(root, "sequencer");
            let todo_hashes = if sequencer_dir.is_dir() {
                sequencer_todo_hashes(&sequencer_dir.join("todo"))
            } else {
                Vec::new()
            };
            let (current_step, total_steps) = if todo_hashes.is_empty() {
                (1, 1)
            } else {
                let done = read_trimmed(&sequencer_dir.join("head"))
                    .map(|head| {
                        optional_git_output(
                            root,
                            &["rev-list", "--count", &format!("{head}..HEAD")],
                        )
                        .trim()
                        .parse::<usize>()
                        .unwrap_or(0)
                    })
                    .unwrap_or(0);
                (done + 1, done + todo_hashes.len())
            };
            let steps = if todo_hashes.is_empty() {
                Vec::new()
            } else {
                revert_steps(root, &sequencer_dir, &todo_hashes, current_step)
            };
            (
                "revert",
                current_step,
                total_steps,
                None,
                None,
                current_commit,
                message,
                steps,
            )
        } else if cherry_pick_head.is_file() {
            let current_commit = read_trimmed(&cherry_pick_head);
            let message = current_commit.as_ref().and_then(|hash| {
                git_output_owned(
                    root,
                    &[
                        "show".into(),
                        "-s".into(),
                        "--format=%s".into(),
                        hash.clone(),
                    ],
                )
                .ok()
                .map(|value| value.trim().to_string())
            });
            (
                "cherry-pick",
                1,
                1,
                None,
                None,
                current_commit,
                message,
                Vec::new(),
            )
        } else if !conflicts.is_empty() {
            (
                "conflict",
                0,
                0,
                None,
                None,
                None,
                Some("工作区存在未解决冲突".into()),
                Vec::new(),
            )
        } else {
            return None;
        };
    Some(RepositoryOperationState {
        kind: kind.into(),
        label: match kind {
            "rebase" => "变基进行中",
            "merge" => "合并进行中",
            "revert" => "还原进行中",
            "cherry-pick" => "Cherry-pick 进行中",
            _ => "冲突待处理",
        }
        .into(),
        original_branch,
        onto,
        current_step,
        total_steps,
        current_commit,
        message,
        conflicts,
        steps,
    })
}

pub fn repository_state_token(selected_path: &str) -> Result<String, String> {
    let root = repository_root(selected_path)?;
    let status = command_output_bytes(
        &root,
        [
            "status",
            "--porcelain=v1",
            "--branch",
            "-z",
            "--untracked-files=all",
        ],
    )?;
    let references = command_output_bytes(
        &root,
        [
            "for-each-ref",
            "--format=%(refname):%(objectname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
            "refs/stash",
        ],
    )?;
    let worktrees = command_output_bytes(&root, ["worktree", "list", "--porcelain"])?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    status.hash(&mut hasher);
    references.hash(&mut hasher);
    worktrees.hash(&mut hasher);

    for record in status
        .split(|byte| *byte == 0)
        .filter(|record| record.len() > 3)
    {
        let relative_path = String::from_utf8_lossy(&record[3..]);
        let path = root.join(relative_path.as_ref());
        path.hash(&mut hasher);
        if let Ok(metadata) = fs::metadata(path) {
            metadata.len().hash(&mut hasher);
            if let Ok(modified) = metadata.modified() {
                if let Ok(elapsed) = modified.duration_since(UNIX_EPOCH) {
                    elapsed.as_nanos().hash(&mut hasher);
                }
            }
        }
    }
    Ok(format!("{:016x}", hasher.finish()))
}

pub fn read_repository(selected_path: &str) -> Result<RepositorySnapshot, String> {
    read_repository_with_commit_limit(selected_path, COMMIT_GRAPH_LIMIT)
}

pub fn read_repository_with_commit_limit(
    selected_path: &str,
    commit_limit: usize,
) -> Result<RepositorySnapshot, String> {
    let root = repository_root(selected_path)?;
    let root_path = root.as_path();
    let root_text = root.to_string_lossy();
    let name = root_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(&root_text)
        .to_string();

    let (metadata, commits, files, structure, refs, stashes, commit_template) =
        std::thread::scope(|scope| {
            let metadata = scope.spawn(|| {
                let mut branch =
                    optional_git_output(root_path, &["symbolic-ref", "--short", "-q", "HEAD"])
                        .trim()
                        .to_string();
                if branch.is_empty() {
                    let short_hash =
                        optional_git_output(root_path, &["rev-parse", "--short", "HEAD"])
                            .trim()
                            .to_string();
                    branch = if short_hash.is_empty() {
                        "无提交".into()
                    } else {
                        let exact_refs = optional_git_output(
                            root_path,
                            &[
                                "for-each-ref",
                                "--points-at",
                                "HEAD",
                                "--format=%(refname:short)",
                                "refs/heads",
                                "refs/remotes",
                            ],
                        );
                        exact_refs
                            .lines()
                            .map(str::trim)
                            .map(normalize_branch_name)
                            .find(|name| !name.is_empty())
                            .unwrap_or_else(|| format!("Detached @ {short_hash}"))
                    };
                }
                let remote = optional_git_output(root_path, &["remote", "get-url", "origin"])
                    .trim()
                    .to_string();
                let counts = optional_git_output(
                    root_path,
                    &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
                );
                let values: Vec<&str> = counts.split_whitespace().collect();
                let (ahead, behind) = values
                    .get(0..2)
                    .map(|values| {
                        (
                            values[0].parse().unwrap_or(0),
                            values[1].parse().unwrap_or(0),
                        )
                    })
                    .unwrap_or((0, 0));
                let superproject_path = superproject_working_tree(root_path);
                (branch, remote, ahead, behind, superproject_path)
            });
            let commits = scope.spawn(|| parse_commits(root_path, commit_limit));
            let files = scope.spawn(|| {
                let incoming = incoming_changed_paths(root_path);
                let mut files = parse_changed_files(root_path);
                files.iter_mut().for_each(|file| {
                    file.incoming = incoming.contains(&file.path);
                });
                files
            });
            let structure =
                scope.spawn(|| (parse_worktrees(root_path), parse_submodules(root_path)));
            let refs = scope.spawn(|| {
                // gix 快路径：分支/标签枚举进程内直读，替代 3 个 for-each-ref/tag
                // 子进程；ahead/behind 仍走 CLI rev-list（parse_branch_tracking）。
                // gix 失败（非标准仓库布局等）整体回退 CLI 实现。
                if let Ok(gix_refs) = crate::git_gix::read_refs(root_path) {
                    let tracking = parse_branch_tracking(root_path);
                    return (
                        gix_refs.branches,
                        gix_refs.remote_branches,
                        tracking,
                        gix_refs.tags,
                    );
                }
                (
                    parse_branches(root_path),
                    parse_remote_branches(root_path),
                    parse_branch_tracking(root_path),
                    parse_tags(root_path),
                )
            });
            let stashes = scope.spawn(|| parse_stashes(root_path));
            let commit_template = scope.spawn(|| parse_commit_template(root_path));
            (
                metadata.join().expect("repository metadata task panicked"),
                commits.join().expect("commit loading task panicked"),
                files.join().expect("working tree task panicked"),
                structure
                    .join()
                    .expect("repository structure task panicked"),
                refs.join().expect("repository refs task panicked"),
                stashes.join().expect("stash loading task panicked"),
                commit_template
                    .join()
                    .expect("commit template task panicked"),
            )
        });
    let (branch, remote_text, ahead, behind, superproject_path) = metadata;
    let (worktrees, submodules) = structure;
    let (branches, remote_branches, branch_tracking, tags) = refs;

    Ok(RepositorySnapshot {
        name,
        path: root_text.to_string(),
        superproject_path,
        branch,
        remote: (!remote_text.is_empty()).then_some(remote_text),
        ahead,
        behind,
        worktree_count: worktrees.len(),
        submodule_count: submodules.len(),
        commits,
        files,
        worktrees,
        submodules,
        branches,
        remote_branches,
        branch_tracking,
        tags,
        stashes,
        commit_template,
        undo_commit_message: None,
        operation: repository_operation(root_path),
    })
}

pub fn switch_repository_branch(repository_path: &str, branch: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let branch = branch.trim();
    if branch.is_empty() || !parse_branches(&root).iter().any(|item| item == branch) {
        return Err(format!("分支不存在：{branch}"));
    }

    let locals = parse_local_branches(&root);
    if locals.iter().any(|item| item == branch) {
        return git_output_owned(&root, &["switch".into(), "--".into(), branch.into()]).map(|_| ());
    }

    let local_name = branch
        .split_once('/')
        .map(|(_, value)| value)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("无法从远程分支创建本地分支：{branch}"))?;
    if locals.iter().any(|item| item == local_name) {
        git_output_owned(
            &root,
            &["switch".into(), "--".into(), local_name.to_string()],
        )
        .map(|_| ())
    } else {
        git_output_owned(
            &root,
            &[
                "switch".into(),
                "--track".into(),
                "-c".into(),
                local_name.to_string(),
                branch.into(),
            ],
        )
        .map(|_| ())
    }
}

pub fn create_repository_branch(repository_path: &str, branch: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let branch = branch.trim();
    if branch.is_empty() {
        return Err("分支名不能为空".into());
    }
    git_output_owned(
        &root,
        &["check-ref-format".into(), "--branch".into(), branch.into()],
    )?;
    if parse_branches(&root).iter().any(|item| item == branch) {
        return Err(format!("分支已存在：{branch}"));
    }
    git_output_owned(
        &root,
        &["branch".into(), "--".into(), branch.into(), "HEAD".into()],
    )
    .map(|_| ())
}

fn ensure_clean_worktree(root: &Path, action: &str) -> Result<(), String> {
    if git_output(root, &["status", "--porcelain"])?
        .trim()
        .is_empty()
    {
        Ok(())
    } else {
        Err(format!(
            "工作区存在未提交变更，请先提交或 Stash 后再{action}"
        ))
    }
}

pub fn merge_repository_reference(repository_path: &str, reference: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let reference = reference.trim();
    resolve_commit(&root, reference)?;
    let merge_result = git_output_owned(
        &root,
        &[
            "merge".into(),
            "--no-edit".into(),
            "--".into(),
            reference.into(),
        ],
    );
    // Git treats submodule pointers as unmerged index entries. Resolve only
    // those entries automatically; regular file conflicts remain for review.
    match merge_result {
        Ok(_) => Ok(()),
        Err(merge_error) => match resolve_gitlink_conflicts_local(repository_path) {
            Ok(resolved) if resolved > 0 && unresolved_paths(&root).is_empty() => {
                continue_repository_operation(repository_path)
            }
            Ok(_) => Err(merge_error),
            Err(gitlink_error) => Err(format!(
                "{merge_error}\n自动处理 Gitlink 冲突失败：{gitlink_error}"
            )),
        },
    }
}

/// 结构性判定“cherry-pick 落入了空提交状态”，刻意不解析 Git 的人话错误文案：
/// Git 的提示跟随执行环境的 locale（中文机器输出「之前的拣选操作现在是一个空提交…」），
/// 按英文文案做字符串匹配会在非英文环境必然失效——这是本项目的通用原则。
///
/// 三个结构信号缺一不可：
/// 1. `.git/CHERRY_PICK_HEAD` 存在（拣选状态正在进行，由 git rev-parse --git-path 定位，
///    兼容 worktree/common dir 等非常规 .git 布局）；
/// 2. 索引中没有任何未合并路径（排除“真冲突”失败）；
/// 3. 索引与 HEAD 完全一致（`git diff --cached --quiet` 退出码 0），即确实无内容可提交。
fn is_empty_cherry_pick_state(root: &Path) -> bool {
    if !git_internal_path(root, "CHERRY_PICK_HEAD").exists() {
        return false;
    }
    if !unresolved_paths(root).is_empty() {
        return false;
    }
    git_output(root, &["diff", "--cached", "--quiet"]).is_ok()
}

/// revert 的空结果判定与 cherry-pick 同一结构信号原则（不解析 Git 的本地化文案）：
/// REVERT_HEAD 存在、索引无未合并路径、索引与 HEAD 完全一致——即用户把冲突
/// 解决成了与当前提交相同的内容，`revert --continue` 必然失败，按 Git 语义视作跳过。
fn is_empty_revert_state(root: &Path) -> bool {
    if !git_internal_path(root, "REVERT_HEAD").exists() {
        return false;
    }
    if !unresolved_paths(root).is_empty() {
        return false;
    }
    git_output(root, &["diff", "--cached", "--quiet"]).is_ok()
}

pub fn cherry_pick_repository_commit(repository_path: &str, commit: &str) -> Result<(), String> {
    cherry_pick_repository_commit_with_mainline(repository_path, commit, None)
}

pub fn cherry_pick_repository_commit_with_mainline(
    repository_path: &str,
    commit: &str,
    mainline: Option<usize>,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let commit = resolve_commit(&root, commit.trim())?;
    let parent_count = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--parents".into(),
            "-n".into(),
            "1".into(),
            commit.clone(),
        ],
    )?
    .split_whitespace()
    .count()
    .saturating_sub(1);
    let mut args = vec!["cherry-pick".into()];
    if parent_count > 1 {
        let mainline = mainline.ok_or_else(|| {
            "合并提交需要选择主线父提交（-m），请指定 1 到父提交数量之间的编号".to_string()
        })?;
        if !(1..=parent_count).contains(&mainline) {
            return Err(format!(
                "主线父提交编号无效：请输入 1 到 {parent_count} 之间的编号"
            ));
        }
        args.push("-m".into());
        args.push(mainline.to_string());
    } else if mainline.is_some() {
        return Err("普通提交不能指定主线父提交".into());
    }
    args.extend(["--".into(), commit]);
    match git_output_owned(&root, &args) {
        Ok(_) => Ok(()),
        // 重复拣选/已应用的提交会留下空拣选状态：没有任何内容可提交，但 CHERRY_PICK_HEAD
        // 仍挂在那里。判定必须走结构信号（见 is_empty_cherry_pick_state），不能匹配错误文案。
        Err(_) if is_empty_cherry_pick_state(&root) => {
            git_output_owned(&root, &["cherry-pick".into(), "--skip".into()]).map(|_| ())
        }
        Err(error) => {
            // A gitlink has no mergeable file content. Keep the current branch's
            // checked-out pointer and stage it, while leaving regular conflicts
            // unresolved for the operation panel.
            match resolve_gitlink_conflicts_local(repository_path) {
                Ok(_) => Err(error),
                Err(gitlink_error) => Err(format!(
                    "{error}\n自动处理 Gitlink 冲突失败：{gitlink_error}"
                )),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PullStrategy {
    FastForwardOnly,
    Merge,
    Rebase,
}

/// 按 Git 自身的配置优先级（仓库本地覆盖全局）读取生效值，与设置界面写入的
/// `pull.rebase` / `pull.ff` 取值域保持一致，语义对齐 `load_git_user_config`。
fn effective_git_config_value(root: &Path, key: &str) -> String {
    git_output(root, &["config", "--get", key])
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// 解析设置里保存的拉取策略；未配置时回落到 Git 默认的 merge 行为。
fn resolve_pull_strategy(root: &Path) -> PullStrategy {
    if effective_git_config_value(root, "pull.ff") == "only" {
        return PullStrategy::FastForwardOnly;
    }
    if matches!(
        effective_git_config_value(root, "pull.rebase").as_str(),
        "true" | "merges" | "interactive"
    ) {
        return PullStrategy::Rebase;
    }
    PullStrategy::Merge
}

pub fn pull_repository_branch(repository_path: &str, branch: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let branch = branch.trim();
    if branch.is_empty() || !parse_branches(&root).iter().any(|item| item == branch) {
        return Err(format!("分支不存在：{branch}"));
    }

    let locals = parse_local_branches(&root);
    if !locals.iter().any(|item| item == branch) {
        let (remote, remote_branch) = branch
            .split_once('/')
            .filter(|(remote, remote_branch)| !remote.is_empty() && !remote_branch.is_empty())
            .ok_or_else(|| format!("无法识别远程分支：{branch}"))?;
        return git_output_owned(
            &root,
            &["fetch".into(), remote.into(), remote_branch.into()],
        )
        .map(|_| ());
    }

    let ref_name = format!("refs/heads/{branch}");
    let upstream = git_output_owned(
        &root,
        &[
            "for-each-ref".into(),
            "--format=%(upstream:short)".into(),
            ref_name,
        ],
    )?
    .trim()
    .to_string();
    let (remote, remote_branch) = upstream
        .split_once('/')
        .filter(|(remote, remote_branch)| !remote.is_empty() && !remote_branch.is_empty())
        .ok_or_else(|| format!("分支 {branch} 尚未配置上游分支"))?;
    git_output_owned(
        &root,
        &["fetch".into(), remote.into(), remote_branch.into()],
    )?;

    let current = optional_git_output(&root, &["branch", "--show-current"])
        .trim()
        .to_string();
    if current == branch {
        let incoming = incoming_changed_paths(&root);
        let stash_paths = stashable_changed_paths(&root);
        let has_overlap = stash_paths.iter().any(|path| incoming.contains(path));
        let mut auto_stashed = false;
        if has_overlap {
            let stash_count =
                optional_git_output(&root, &["reflog", "show", "--format=%H", "refs/stash"])
                    .lines()
                    .count();
            let args = vec![
                "stash".into(),
                "push".into(),
                "--include-untracked".into(),
                "-m".into(),
                format!("Branchline 自动 Stash：拉取 {branch}"),
            ];
            with_gitlinks_excluded_from_stash(&root, || git_output_owned(&root, &args))?;
            auto_stashed =
                optional_git_output(&root, &["reflog", "show", "--format=%H", "refs/stash"])
                    .lines()
                    .count()
                    > stash_count;
            if !auto_stashed {
                return Err("检测到本地修改，但 Git 未能创建自动 Stash；为避免覆盖文件，拉取已取消。请手动处理 Submodule 或特殊工作区变更后重试。".into());
            }
        }
        let strategy = resolve_pull_strategy(&root);
        let pull_args = match strategy {
            PullStrategy::FastForwardOnly => vec![
                "merge".into(),
                "--ff-only".into(),
                "--".into(),
                upstream.clone(),
            ],
            PullStrategy::Merge => vec![
                "merge".into(),
                "--no-edit".into(),
                "--".into(),
                upstream.clone(),
            ],
            PullStrategy::Rebase => vec!["rebase".into(), "--".into(), upstream.clone()],
        };
        let merge_result = git_output_owned(&root, &pull_args);
        if let Err(error) = merge_result {
            if auto_stashed {
                // merge/rebase 冲突会留下进行中状态，此时工作区尚未稳定，
                // 直接 stash pop 会把本地改动叠在未解决的冲突上；
                // 统一保留自动 Stash，并明确告知用户恢复方式，绝不丢弃改动。
                if repository_operation(&root).is_some() {
                    return Err(format!(
                        "{error}\n拉取未完成且存在进行中的 Git 操作；本地修改已保留在自动 Stash（stash@{{0}}）。请先完成或中止该操作，再执行 `git stash pop` 手动恢复。"
                    ));
                }
                return match git_output_owned(
                    &root,
                    &[
                        "stash".into(),
                        "pop".into(),
                        "--index".into(),
                        "stash@{0}".into(),
                    ],
                ) {
                    Ok(_) => Err(format!("{error}\n本地修改已从自动 Stash 恢复。")),
                    Err(restore_error) => Err(format!(
                        "{error}\n恢复自动 Stash 失败：{restore_error}\n本地修改仍保留在 stash@{{0}}。"
                    )),
                };
            }
            return Err(error);
        }
        if auto_stashed {
            git_output_owned(
                &root,
                &[
                    "stash".into(),
                    "pop".into(),
                    "--index".into(),
                    "stash@{0}".into(),
                ],
            )
            .map_err(|error| format!(
                "拉取已完成，但恢复本地修改时产生冲突或失败：{error}\n自动 Stash 已保留在 stash@{{0}}，请解决工作区冲突后再处理该 Stash。"
            ))?;
        }
        return Ok(());
    }
    if !git_success(&root, &["merge-base", "--is-ancestor", branch, &upstream]) {
        return Err(format!(
            "分支 {branch} 包含尚未推送的提交，无法在后台快进；请先切换到该分支"
        ));
    }
    git_output_owned(
        &root,
        &[
            "branch".into(),
            "-f".into(),
            "--".into(),
            branch.into(),
            upstream,
        ],
    )
    .map(|_| ())
}

pub fn push_repository(repository_path: &str) -> Result<(), String> {
    push_repository_inner(repository_path, false)
}

/// 以 `--force-with-lease` 强推当前分支：覆盖远端同名分支，
/// 但若远端自上次 fetch 后又被他人推进（lease 过期），Git 会拒绝推送，
/// 从而避免静默覆盖协作者的提交。调用方（前端）必须先做危险操作二次确认。
pub fn push_repository_with_lease(repository_path: &str) -> Result<(), String> {
    push_repository_inner(repository_path, true)
}

fn push_repository_inner(repository_path: &str, force_with_lease: bool) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let branch = git_output(&root, &["branch", "--show-current"])?
        .trim()
        .to_string();
    if branch.is_empty() {
        return Err("当前处于 Detached HEAD，无法直接推送".into());
    }
    let ref_name = format!("refs/heads/{branch}");
    let upstream = git_output_owned(
        &root,
        &[
            "for-each-ref".into(),
            "--format=%(upstream:short)".into(),
            ref_name,
        ],
    )?
    .trim()
    .to_string();
    if upstream.is_empty() {
        if optional_git_output(&root, &["remote", "get-url", "origin"])
            .trim()
            .is_empty()
        {
            return Err("当前仓库没有 origin 远程仓库".into());
        }
        let mut args = vec!["push".into(), "--set-upstream".into()];
        if force_with_lease {
            args.push("--force-with-lease".into());
        }
        args.extend(["origin".into(), branch]);
        return git_output_owned(&root, &args).map(|_| ());
    }
    if force_with_lease {
        return git_output(&root, &["push", "--force-with-lease"]).map(|_| ());
    }
    git_output(&root, &["push"]).map(|_| ())
}

pub fn reset_repository_to_commit(repository_path: &str, commit: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let commit = resolve_commit(&root, commit.trim())?;
    if repository_operation(&root).is_some() {
        return Err("当前存在未完成的 Git 操作，请先完成或中止后再回退".into());
    }
    git_output_owned(&root, &["reset".into(), "--hard".into(), commit]).map(|_| ())
}

pub fn undo_last_commit(repository_path: &str) -> Result<String, String> {
    let root = repository_root(repository_path)?;
    let message = git_output(&root, &["show", "-s", "--format=%B", "HEAD"])?;
    let parent = git_output(&root, &["rev-parse", "HEAD^"])
        .map_err(|_| "当前提交没有父提交，无法撤回".to_string())?
        .trim()
        .to_string();
    git_output_owned(&root, &["reset".into(), "--mixed".into(), parent]).map(|_| message)
}

pub fn revert_repository_commit(
    repository_path: &str,
    commit: &str,
    mainline: Option<usize>,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let commit = resolve_commit(&root, commit.trim())?;
    // 已有未完成操作（含上一个 revert 自己的冲突态）时先给出明确指引：
    // 否则 Git 只会报“您有未合并的文件”，用户不知道要去冲突面板处理。
    if let Some(operation) = repository_operation(&root) {
        return Err(format!(
            "当前存在未完成的 {} 操作，请先在冲突面板继续或中止后再还原",
            operation.kind
        ));
    }
    let parent_count = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--parents".into(),
            "-n".into(),
            "1".into(),
            commit.clone(),
        ],
    )?
    .split_whitespace()
    .count()
    .saturating_sub(1);
    let mut args = vec!["revert".into(), "--no-edit".into()];
    // mainline 只参与首次冲突 diff 的计算；一旦进入冲突态，三方结果已固化在索引与
    // REVERT_HEAD 中，`revert --continue` 实测无需（也无法）重新指定 -m，主线不会丢失。
    if parent_count > 1 {
        let mainline = mainline.ok_or_else(|| {
            "合并提交需要选择主线父提交（-m），请指定 1 到父提交数量之间的编号".to_string()
        })?;
        if !(1..=parent_count).contains(&mainline) {
            return Err(format!(
                "主线父提交编号无效：请输入 1 到 {parent_count} 之间的编号"
            ));
        }
        args.push("-m".into());
        args.push(mainline.to_string());
    } else if mainline.is_some() {
        return Err("普通提交不能指定主线父提交".into());
    }
    args.extend(["--".into(), commit]);
    git_output_owned(&root, &args).map(|_| ())
}

pub fn rebase_repository_onto(repository_path: &str, commit: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let commit = resolve_commit(&root, commit.trim())?;
    ensure_clean_worktree(&root, "变基")?;
    git_output_owned(&root, &["rebase".into(), commit]).map(|_| ())
}

pub fn create_repository_tag(repository_path: &str, tag: &str, commit: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let tag = tag.trim();
    if tag.is_empty() {
        return Err("标签名称不能为空".into());
    }
    git_output_owned(
        &root,
        &["check-ref-format".into(), format!("refs/tags/{tag}")],
    )?;
    if git_success(
        &root,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/tags/{tag}"),
        ],
    ) {
        return Err(format!("标签已存在：{tag}"));
    }
    let commit = resolve_commit(&root, commit.trim())?;
    git_output_owned(&root, &["tag".into(), tag.into(), commit]).map(|_| ())
}

pub fn delete_repository_branch(repository_path: &str, branch: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let branch = branch.trim();
    if branch.is_empty() || !parse_branches(&root).iter().any(|item| item == branch) {
        return Err(format!("分支不存在：{branch}"));
    }
    let locals = parse_local_branches(&root);
    if locals.iter().any(|item| item == branch) {
        let current = optional_git_output(&root, &["branch", "--show-current"])
            .trim()
            .to_string();
        if current == branch {
            return Err(format!("不能删除当前分支：{branch}"));
        }
        return git_output_owned(
            &root,
            &["branch".into(), "-D".into(), "--".into(), branch.into()],
        )
        .map(|_| ());
    }
    let (remote, remote_branch) = branch
        .split_once('/')
        .filter(|(remote, remote_branch)| !remote.is_empty() && !remote_branch.is_empty())
        .ok_or_else(|| format!("无法识别远程分支：{branch}"))?;
    git_output_owned(
        &root,
        &[
            "push".into(),
            "--delete".into(),
            remote.into(),
            remote_branch.into(),
        ],
    )
    .map(|_| ())
}

fn parse_comparison_files(path: &Path, range: &str) -> Result<Vec<RepositoryFile>, String> {
    let numstat = git_output_owned(
        path,
        &[
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--numstat".into(),
            range.into(),
            "--".into(),
        ],
    )?;
    let status = git_output_owned(
        path,
        &[
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--name-status".into(),
            range.into(),
            "--".into(),
        ],
    )?;
    Ok(parse_repository_files(&numstat, &status))
}

fn parse_repository_files(numstat: &str, status: &str) -> Vec<RepositoryFile> {
    let mut stats = HashMap::new();
    for line in numstat.lines() {
        let columns: Vec<&str> = line.splitn(3, '\t').collect();
        if columns.len() == 3 {
            stats.insert(
                columns[2].to_string(),
                (
                    columns[0].parse::<usize>().unwrap_or(0),
                    columns[1].parse::<usize>().unwrap_or(0),
                ),
            );
        }
    }
    status
        .lines()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            if columns.len() < 2 {
                return None;
            }
            let status = columns[0];
            let file_path = if status.starts_with('R') || status.starts_with('C') {
                columns.get(2).copied().unwrap_or(columns[1])
            } else {
                columns[1]
            };
            let kind = status.chars().next().unwrap_or('M').to_string();
            let (add, del) = stats.get(file_path).copied().unwrap_or((0, 0));
            Some(RepositoryFile {
                path: file_path.to_string(),
                r#type: kind,
                add,
                del,
                staged: false,
                unstaged: false,
                incoming: false,
            })
        })
        .collect()
}

pub fn compare_repository_refs(
    repository_path: &str,
    base: &str,
    target: &str,
) -> Result<RepositoryComparison, String> {
    let root = repository_root(repository_path)?;
    let base_hash = resolve_commit(&root, base)?;
    let target_hash = resolve_commit(&root, target)?;
    let commit_range = format!("{base_hash}...{target_hash}");
    let diff_range = format!("{base_hash}..{target_hash}");
    let counts = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--left-right".into(),
            "--count".into(),
            commit_range,
        ],
    )?;
    let values: Vec<usize> = counts
        .split_whitespace()
        .map(|value| value.parse().unwrap_or(0))
        .collect();
    Ok(RepositoryComparison {
        base: base.to_string(),
        target: target.to_string(),
        ahead: values.get(1).copied().unwrap_or(0),
        behind: values.first().copied().unwrap_or(0),
        files: parse_comparison_files(&root, &diff_range)?,
    })
}

pub fn load_merge_queue(repository_path: &str) -> Result<MergeQueueSnapshot, String> {
    let root = repository_root(repository_path)?;
    let current_branch = git_output(&root, &["branch", "--show-current"])?
        .trim()
        .to_string();
    if current_branch.is_empty() {
        return Err("Detached HEAD 状态下无法计算合并队列".into());
    }

    let mut candidates = Vec::new();
    for branch in parse_local_branches(&root) {
        if branch == current_branch {
            continue;
        }
        let range = format!("{current_branch}...{branch}");
        let counts = git_output_owned(
            &root,
            &[
                "rev-list".into(),
                "--left-right".into(),
                "--count".into(),
                range,
            ],
        )?;
        let values: Vec<usize> = counts
            .split_whitespace()
            .map(|value| value.parse().unwrap_or(0))
            .collect();
        candidates.push(MergeCandidate {
            branch: branch.clone(),
            ahead: values.get(1).copied().unwrap_or(0),
            behind: values.first().copied().unwrap_or(0),
            merged: git_success(
                &root,
                &["merge-base", "--is-ancestor", &branch, &current_branch],
            ),
        });
    }
    candidates.sort_by(|left, right| {
        right
            .ahead
            .cmp(&left.ahead)
            .then_with(|| left.branch.cmp(&right.branch))
    });

    let conflicts = optional_git_output(
        &root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--name-only",
            "--diff-filter=U",
        ],
    )
    .lines()
    .map(str::trim)
    .filter(|path| !path.is_empty())
    .map(ToString::to_string)
    .collect();
    Ok(MergeQueueSnapshot {
        current_branch,
        conflicts,
        candidates,
    })
}

fn validated_stash_reference(reference: &str) -> Result<&str, String> {
    let reference = reference.trim();
    let index = reference
        .strip_prefix("stash@{")
        .and_then(|value| value.strip_suffix('}'))
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()));
    index
        .map(|_| reference)
        .ok_or_else(|| "无效的 Stash 引用".to_string())
}

pub fn create_repository_stash(
    repository_path: &str,
    message: &str,
    include_untracked: bool,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let stash_paths = stashable_changed_paths(&root);
    if stash_paths.is_empty() {
        return Err("除 Gitlink 外没有可 Stash 的变更".into());
    }
    let mut args = vec!["stash".to_string(), "push".to_string()];
    if include_untracked {
        args.push("--include-untracked".into());
    }
    if !message.trim().is_empty() {
        args.push("-m".into());
        args.push(message.trim().to_string());
    }
    with_gitlinks_excluded_from_stash(&root, || git_output_owned(&root, &args)).map(|_| ())
}

pub fn create_scoped_repository_stash(
    repository_path: &str,
    scope: &str,
    message: &str,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let gitlinks = gitlink_paths(&root);
    let stash_paths: Vec<String> = parse_changed_files(&root)
        .into_iter()
        .filter(|file| !gitlinks.contains(&file.path))
        .filter(|file| match scope.trim() {
            "staged" => file.staged,
            "unstaged" => file.unstaged,
            _ => false,
        })
        .map(|file| file.path)
        .collect();
    let mut args = vec!["stash".to_string(), "push".to_string()];
    match scope.trim() {
        "staged" => {
            if stash_paths.is_empty() {
                return Err("除 Gitlink 外没有可 Stash 的已暂存变更".into());
            }
            args.push("--staged".into());
        }
        "unstaged" => {
            if stash_paths.is_empty() {
                return Err("除 Gitlink 外没有可 Stash 的未暂存变更".into());
            }
            args.push("--keep-index".into());
            args.push("--include-untracked".into());
        }
        _ => return Err("不支持的 Stash 范围".into()),
    }
    if !message.trim().is_empty() {
        args.push("-m".into());
        args.push(message.trim().to_string());
    }
    with_gitlinks_excluded_from_stash(&root, || git_output_owned(&root, &args)).map(|_| ())
}

pub fn apply_repository_stash(
    repository_path: &str,
    reference: &str,
    pop: bool,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let reference = validated_stash_reference(reference)?;
    git_output_owned(
        &root,
        &[
            "stash".into(),
            if pop { "pop" } else { "apply" }.into(),
            "--index".into(),
            reference.into(),
        ],
    )
    .map(|_| ())
}

pub fn drop_repository_stash(repository_path: &str, reference: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let reference = validated_stash_reference(reference)?;
    git_output_owned(&root, &["stash".into(), "drop".into(), reference.into()]).map(|_| ())
}

fn files_from_diff_outputs(numstat: &str, status: &str) -> Vec<RepositoryFile> {
    let mut stats: HashMap<String, (usize, usize)> = HashMap::new();
    for line in numstat.lines() {
        let columns: Vec<&str> = line.splitn(3, '\t').collect();
        if columns.len() == 3 {
            stats.insert(
                columns[2].to_string(),
                (
                    columns[0].parse::<usize>().unwrap_or(0),
                    columns[1].parse::<usize>().unwrap_or(0),
                ),
            );
        }
    }
    status
        .lines()
        .filter_map(|line| {
            let columns: Vec<&str> = line.split('\t').collect();
            if columns.len() < 2 {
                return None;
            }
            let status = columns[0];
            let file_path = if status.starts_with('R') || status.starts_with('C') {
                columns.get(2).copied().unwrap_or(columns[1])
            } else {
                columns[1]
            };
            let (add, del) = stats.get(file_path).copied().unwrap_or((0, 0));
            Some(RepositoryFile {
                path: file_path.to_string(),
                r#type: status.chars().next().unwrap_or('M').to_string(),
                add,
                del,
                staged: false,
                unstaged: false,
                incoming: false,
            })
        })
        .collect()
}

pub fn load_stash_files(
    repository_path: &str,
    reference: &str,
) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let reference = validated_stash_reference(reference)?;
    resolve_commit(&root, reference)?;
    let base = format!("{reference}^1");
    let tracked_numstat = git_output_owned(
        &root,
        &[
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--numstat".into(),
            base.clone(),
            reference.into(),
            "--".into(),
        ],
    )?;
    let tracked_status = git_output_owned(
        &root,
        &[
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--name-status".into(),
            base,
            reference.into(),
            "--".into(),
        ],
    )?;
    let mut files = files_from_diff_outputs(&tracked_numstat, &tracked_status);

    let untracked = format!("{reference}^3");
    if resolve_commit(&root, &untracked).is_ok() {
        let untracked_numstat = git_output_owned(
            &root,
            &[
                "-c".into(),
                "core.quotepath=false".into(),
                "show".into(),
                "--format=".into(),
                "--numstat".into(),
                untracked.clone(),
                "--".into(),
            ],
        )?;
        let untracked_status = git_output_owned(
            &root,
            &[
                "-c".into(),
                "core.quotepath=false".into(),
                "show".into(),
                "--format=".into(),
                "--name-status".into(),
                untracked,
                "--".into(),
            ],
        )?;
        for file in files_from_diff_outputs(&untracked_numstat, &untracked_status) {
            if !files.iter().any(|existing| existing.path == file.path) {
                files.push(file);
            }
        }
    }
    Ok(files)
}

pub fn load_stash_file_diff(
    repository_path: &str,
    reference: &str,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let root = repository_root(repository_path)?;
    let reference = validated_stash_reference(reference)?;
    let file_path = validated_file_path(file_path)?;
    resolve_commit(&root, reference)?;
    let base = format!("{reference}^1");
    let mut tracked_args = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "diff".into(),
        "--no-color".into(),
        base,
        reference.into(),
        "--unified=100000".into(),
    ];
    tracked_args.push("--".into());
    tracked_args.push(file_path.clone());
    let tracked = git_output_owned(&root, &tracked_args)?;
    let rows = parse_diff_text(&tracked, show_whitespace);
    if !rows.is_empty() {
        return Ok(rows);
    }

    let untracked = format!("{reference}^3");
    if resolve_commit(&root, &untracked).is_err() {
        return Ok(Vec::new());
    }
    let mut untracked_args = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "show".into(),
        "--format=".into(),
        "--no-color".into(),
        untracked,
        "--unified=100000".into(),
    ];
    untracked_args.push("--".into());
    untracked_args.push(file_path);
    let diff = git_output_owned(&root, &untracked_args)?;
    Ok(parse_diff_text(&diff, show_whitespace))
}

fn validated_file_args(file_paths: &[String]) -> Result<Vec<String>, String> {
    if file_paths.is_empty() {
        return Err("没有选择文件".into());
    }
    for file_path in file_paths {
        let path = Path::new(file_path);
        if path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err(format!("文件路径超出仓库范围：{file_path}"));
        }
    }
    Ok(file_paths.to_vec())
}

fn validated_file_path(file_path: &str) -> Result<String, String> {
    validated_file_args(&[file_path.to_string()]).map(|mut values| values.remove(0))
}

pub fn stage_files(
    repository_path: &str,
    file_paths: &[String],
    force: bool,
) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let file_paths = validated_file_args(file_paths)?;
    for file_path in &file_paths {
        if !unresolved_paths(&root).iter().any(|path| path == file_path) {
            continue;
        }
        let target = repository_file_target(&root, file_path)?;
        if !force
            && std::fs::read_to_string(&target)
                .ok()
                .is_some_and(|content| has_conflict_markers(&content))
        {
            return Err(format!("请先处理文件中的全部冲突块：{file_path}"));
        }
    }
    let mut args = vec!["add".to_string(), "--".to_string()];
    args.extend(file_paths);
    git_output_owned(&root, &args)?;
    Ok(parse_changed_files(&root))
}

pub fn stage_patch(repository_path: &str, patch: &str) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let mut patch = patch.trim_start_matches('\u{feff}').to_string();
    if patch.trim().is_empty() {
        return Err("没有选择要暂存的修改".into());
    }
    if patch.contains("new file mode 100644") {
        if let Some(path) = patch.lines().find_map(|line| line.strip_prefix("+++ b/")) {
            if git_success(&root, &["ls-files", "--error-unmatch", "--", path]) {
                patch = patch
                    .replace("new file mode 100644\n", "")
                    .replace("--- /dev/null\n", &format!("--- a/{path}\n"));
            }
        }
    }
    let mut file_count = 0;
    for line in patch.lines() {
        let path = line
            .strip_prefix("+++ b/")
            .or_else(|| line.strip_prefix("--- a/"));
        if let Some(path) = path {
            validated_file_path(path)?;
            file_count += 1;
        }
    }
    if file_count == 0 {
        return Err("暂存 patch 缺少有效文件路径".into());
    }
    git_apply_cached(&root, &patch, false)?;
    Ok(parse_changed_files(&root))
}

pub fn restore_patch(repository_path: &str, patch: &str) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let patch = patch.trim_start_matches('\u{feff}');
    if patch.trim().is_empty() {
        return Err("没有选择要还原的修改".into());
    }
    let mut file_path = None;
    for line in patch.lines() {
        if let Some(path) = line.strip_prefix("+++ b/") {
            validated_file_path(path)?;
            file_path = Some(path.to_string());
        } else if let Some(path) = line.strip_prefix("--- a/") {
            validated_file_path(path)?;
            file_path = Some(path.to_string());
        }
    }
    let file_path = file_path.ok_or_else(|| "还原 patch 缺少有效文件路径".to_string())?;
    git_apply_reverse(&root, patch)?;
    let tracked = git_success(&root, &["ls-files", "--error-unmatch", "--", &file_path]);
    if !tracked {
        let target = root.join(&file_path);
        if target.is_file()
            && std::fs::read_to_string(&target)
                .map(|content| content.is_empty())
                .unwrap_or(false)
        {
            let _ = std::fs::remove_file(target);
        }
    }
    Ok(parse_changed_files(&root))
}

pub fn unstage_patch(repository_path: &str, patch: &str) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let patch = patch.trim_start_matches('\u{feff}');
    if patch.trim().is_empty() {
        return Err("没有选择要取消暂存的修改".into());
    }
    let mut file_count = 0;
    for line in patch.lines() {
        if let Some(path) = line
            .strip_prefix("+++ b/")
            .or_else(|| line.strip_prefix("--- a/"))
        {
            validated_file_path(path)?;
            file_count += 1;
        }
    }
    if file_count == 0 {
        return Err("取消暂存 patch 缺少有效文件路径".into());
    }
    // Reversing a deletion recreates the index entry with its committed mode.
    let mut patch = patch.to_string();
    if patch.contains("deleted file mode 100644\n") {
        if let Some(path) = patch.lines().find_map(|line| line.strip_prefix("--- a/")) {
            if let Ok(entry) = git_output(&root, &["ls-tree", "HEAD", "--", path]) {
                if let Some(mode @ ("100644" | "100755" | "120000")) =
                    entry.split_whitespace().next()
                {
                    patch = patch.replace(
                        "deleted file mode 100644\n",
                        &format!("deleted file mode {mode}\n"),
                    );
                }
            }
        }
    }
    git_apply_cached(&root, &patch, true)?;
    Ok(parse_changed_files(&root))
}

pub fn unstage_files(
    repository_path: &str,
    file_paths: &[String],
) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let mut args = vec![
        "restore".to_string(),
        "--staged".to_string(),
        "--".to_string(),
    ];
    args.extend(validated_file_args(file_paths)?);
    if git_output_owned(&root, &args).is_ok() {
        return Ok(parse_changed_files(&root));
    }
    let mut fallback = vec!["reset".to_string(), "HEAD".to_string(), "--".to_string()];
    fallback.extend(file_paths.iter().cloned());
    git_output_owned(&root, &fallback)?;
    Ok(parse_changed_files(&root))
}

pub fn discard_worktree_files(
    repository_path: &str,
    file_paths: &[String],
) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let file_paths = validated_file_args(file_paths)?;
    let mut tracked_args = vec![
        "-c".to_string(),
        "core.quotepath=false".to_string(),
        "ls-files".to_string(),
        "-z".to_string(),
        "--".to_string(),
    ];
    tracked_args.extend(file_paths.iter().cloned());
    let tracked: HashSet<String> = git_output_owned(&root, &tracked_args)?
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(ToString::to_string)
        .collect();
    let (tracked_paths, untracked_paths): (Vec<_>, Vec<_>) = file_paths
        .into_iter()
        .partition(|path| tracked.contains(path));

    if !tracked_paths.is_empty() {
        let mut restore_args = vec![
            "restore".to_string(),
            "--worktree".to_string(),
            "--".to_string(),
        ];
        restore_args.extend(tracked_paths);
        git_output_owned(&root, &restore_args)?;
    }
    if !untracked_paths.is_empty() {
        let mut clean_args = vec![
            "clean".to_string(),
            "-f".to_string(),
            "-d".to_string(),
            "--".to_string(),
        ];
        clean_args.extend(untracked_paths);
        git_output_owned(&root, &clean_args)?;
    }

    Ok(parse_changed_files(&root))
}

pub fn load_commit_stats(
    repository_path: &str,
    commit: &str,
) -> Result<RepositoryCommitStats, String> {
    let root = repository_root(repository_path)?;
    let hash = resolve_commit(&root, commit.trim())?;
    let parent_line = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--parents".into(),
            "-n".into(),
            "1".into(),
            hash.clone(),
        ],
    )?;
    let parent = parent_line
        .split_whitespace()
        .nth(1)
        .map(ToString::to_string);
    let output = if let Some(parent) = parent {
        git_output_owned(
            &root,
            &[
                "diff".into(),
                "--numstat".into(),
                "--no-renames".into(),
                parent,
                hash.clone(),
                "--".into(),
            ],
        )?
    } else {
        git_output_owned(
            &root,
            &[
                "show".into(),
                "--format=".into(),
                "--numstat".into(),
                "--no-renames".into(),
                hash.clone(),
                "--".into(),
            ],
        )?
    };
    let mut files = 0usize;
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for line in output.lines() {
        let columns: Vec<&str> = line.splitn(3, '\t').collect();
        if columns.len() != 3 {
            continue;
        }
        files += 1;
        additions += columns[0].parse::<usize>().unwrap_or(0);
        deletions += columns[1].parse::<usize>().unwrap_or(0);
    }
    Ok(RepositoryCommitStats {
        hash,
        files,
        additions,
        deletions,
    })
}

pub fn load_commit_files(
    repository_path: &str,
    commit: &str,
) -> Result<Vec<RepositoryFile>, String> {
    let root = repository_root(repository_path)?;
    let hash = resolve_commit(&root, commit.trim())?;
    let parent_line = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--parents".into(),
            "-n".into(),
            "1".into(),
            hash.clone(),
        ],
    )?;
    let parent = parent_line
        .split_whitespace()
        .nth(1)
        .map(ToString::to_string);
    let (numstat, status) = if let Some(parent) = parent {
        (
            git_output_owned(
                &root,
                &[
                    "-c".into(),
                    "core.quotepath=false".into(),
                    "diff".into(),
                    "--numstat".into(),
                    "--find-renames".into(),
                    parent.clone(),
                    hash.clone(),
                    "--".into(),
                ],
            )?,
            git_output_owned(
                &root,
                &[
                    "-c".into(),
                    "core.quotepath=false".into(),
                    "diff".into(),
                    "--name-status".into(),
                    "--find-renames".into(),
                    parent,
                    hash,
                    "--".into(),
                ],
            )?,
        )
    } else {
        (
            git_output_owned(
                &root,
                &[
                    "-c".into(),
                    "core.quotepath=false".into(),
                    "show".into(),
                    "--format=".into(),
                    "--numstat".into(),
                    "--find-renames".into(),
                    hash.clone(),
                    "--".into(),
                ],
            )?,
            git_output_owned(
                &root,
                &[
                    "-c".into(),
                    "core.quotepath=false".into(),
                    "show".into(),
                    "--format=".into(),
                    "--name-status".into(),
                    "--find-renames".into(),
                    hash,
                    "--".into(),
                ],
            )?,
        )
    };
    Ok(parse_repository_files(&numstat, &status))
}

pub fn commit_repository(
    repository_path: &str,
    message: &str,
    amend: bool,
    sign: bool,
) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("提交信息不能为空".into());
    }
    let root = repository_root(repository_path)?;
    let mut args = vec!["commit".to_string()];
    if amend {
        args.push("--amend".into());
    }
    if sign {
        args.push("-S".into());
    }
    args.push("-m".into());
    args.push(message.to_string());
    git_output_owned(&root, &args).map(|_| ())
}

pub fn fetch_repository(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    git_output(&root, &["fetch", "--all", "--prune"]).map(|_| ())
}

/// 后台自动任务的 Fetch：非交互 + 超时熔断。
///
/// 生产命令路径不带 GIT_TERMINAL_PROMPT=0（交互命令允许 askpass/终端提问），
/// 自动任务则必须排除一切提问通道——凭据未缓存时 `git fetch` 会挂起等输入，
/// 占死单飞锁饿死该仓库的后续自动任务。剥离 askpass 环境变量并设
/// GIT_TERMINAL_PROMPT=0，任何提问都会立刻以「无法读取用户名」失败；再配
/// 超时兜底，网络停滞等残余挂起也会在超时后被 kill。
pub fn fetch_repository_for_automation(
    repository_path: &str,
    timeout: Duration,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let args: Vec<String> = ["fetch", "--all", "--prune"]
        .into_iter()
        .map(String::from)
        .collect();
    let started = SystemTime::now();
    let mut command = Command::new("git");
    command.arg("-C").arg(&root).args(&args);
    command.env("GIT_TERMINAL_PROMPT", "0");
    command.env_remove("GIT_ASKPASS");
    command.env_remove("SSH_ASKPASS");
    command.env_remove("SSH_ASKPASS_REQUIRE");
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = run_command_with_timeout(command, Some(timeout), None)?;
    record_command(&root, &args, &output, started);
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            "Git 命令执行失败".into()
        } else {
            message
        });
    }
    Ok(())
}

/// 手动 Fetch 的可取消版本：环境保持交互（askpass 可用），超时不设——挂起
/// 场景交给用户点取消（kill 即退），不引入任何提问抑制。
pub fn fetch_repository_cancellable(
    repository_path: &str,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let args: Vec<String> = ["fetch", "--all", "--prune"]
        .into_iter()
        .map(String::from)
        .collect();
    let started = SystemTime::now();
    let mut command = Command::new("git");
    command.arg("-C").arg(&root).args(&args);
    #[cfg(target_os = "windows")]
    command.creation_flags(0x08000000);
    let output = run_command_with_timeout(command, None, Some(cancel))?;
    record_command(&root, &args, &output, started);
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            "Git 命令执行失败".into()
        } else {
            message
        });
    }
    Ok(())
}

/// 带可选超时与可选取消标志的进程执行：管道边读边攒（防子进程写满管道阻
/// 塞），主线程 50ms 轮询 try_wait，超时或取消即 kill + wait 回收（不留僵
/// 尸）。不引第三方 wait-timeout 依赖，50ms 轮询对秒级场景开销可忽略。
fn run_command_with_timeout(
    mut command: Command,
    timeout: Option<Duration>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<std::process::Output, String> {
    use std::io::Read;
    use std::process::Stdio;

    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动 Git：{error}"))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stdout_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });

    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Relaxed))
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Fetch 已取消".into());
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let seconds = timeout.map_or(0, |timeout| timeout.as_secs());
                    return Err(format!("后台 Fetch 超时（超过 {seconds} 秒）已被中止"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(format!("等待 Git 进程失败：{error}")),
        }
    };
    // kill 分支已返回；此处进程已退出，读线程随即自然收尾。
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn unresolved_gitlink_paths(root: &Path) -> Result<HashSet<String>, String> {
    let entries = git_output(root, &["ls-files", "-u"])?;
    Ok(entries
        .lines()
        .filter_map(|line| {
            let (metadata, path) = line.split_once('\t')?;
            metadata.starts_with("160000 ").then(|| path.to_string())
        })
        .collect())
}

pub fn resolve_gitlink_conflicts_local(repository_path: &str) -> Result<usize, String> {
    let root = repository_root(repository_path)?;
    let paths = unresolved_gitlink_paths(&root)?;
    for path in &paths {
        git_output_owned(&root, &["add".into(), "--".into(), path.clone()])?;
    }
    Ok(paths.len())
}

fn repository_file_target(root: &Path, file_path: &str) -> Result<PathBuf, String> {
    let file_path = validated_file_path(file_path)?;
    let target = root.join(&file_path);
    let canonical_root =
        std::fs::canonicalize(root).map_err(|error| format!("无法定位仓库：{error}"))?;
    let mut parent = target.clone();
    while !parent.exists() {
        if !parent.pop() {
            return Err(format!("文件路径超出仓库范围：{file_path}"));
        }
    }
    let canonical_parent =
        std::fs::canonicalize(&parent).map_err(|error| format!("无法定位文件路径：{error}"))?;
    if !canonical_parent.starts_with(&canonical_root) {
        return Err(format!("文件路径超出仓库范围：{file_path}"));
    }
    Ok(target)
}

fn conflict_stage_text(root: &Path, stage: usize, file_path: &str) -> (Option<String>, bool) {
    let reference = format!(":{stage}:{file_path}");
    match command_output_bytes(root, ["show", reference.as_str()]) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(value) if !value.contains('\0') => (Some(value), false),
            Ok(_) => (None, true),
            Err(_) => (None, true),
        },
        Err(_) => (None, false),
    }
}

fn has_conflict_markers(content: &str) -> bool {
    content.lines().any(|line| {
        line.starts_with("<<<<<<<") || line.starts_with("=======") || line.starts_with(">>>>>>>")
    })
}

fn write_conflict_result(root: &Path, file_path: &str, content: &str) -> Result<(), String> {
    let target = repository_file_target(root, file_path)?;
    std::fs::write(&target, content.as_bytes())
        .map_err(|error| format!("写入合并结果失败：{error}"))
}

/// 冲突文件在索引里的分侧记录：stage 号 ->（模式，对象号）。
/// stage 1/2/3 分别是基线、当前侧、对方侧；增删改冲突时对应侧会缺失。
/// 这是"某一侧是否存在"的唯一可靠口径：二进制侧的文本读不出来，但索引记录仍在。
fn conflict_index_stages(root: &Path, file_path: &str) -> HashMap<usize, (String, String)> {
    git_output_owned(
        root,
        &[
            "ls-files".into(),
            "-u".into(),
            "-z".into(),
            "--".into(),
            file_path.to_string(),
        ],
    )
    .unwrap_or_default()
    .split('\0')
    .filter_map(|entry| {
        // -z 输出形如 `mode hash stage\tpath`，用 -z 是为了让带空格/中文的路径不被引用转义。
        let metadata = entry.split_once('\t').map(|(head, _)| head)?;
        let mut fields = metadata.split_whitespace();
        let mode = fields.next()?.to_string();
        let hash = fields.next()?.to_string();
        let stage = fields.next()?.parse::<usize>().ok()?;
        Some((stage, (mode, hash)))
    })
    .collect()
}

fn conflict_stages_are_gitlink(stages: &HashMap<usize, (String, String)>) -> bool {
    stages.values().any(|(mode, _)| mode == "160000")
}

/// 工作区文件的当前内容与"是否二进制"判定，与 load_conflict_file 共用一套口径，
/// 避免前端按钮可用性与后端实际能否按文本写入出现两套判断。
fn conflict_worktree_text(root: &Path, file_path: &str) -> (String, bool) {
    let target = match repository_file_target(root, file_path) {
        Ok(target) => target,
        Err(_) => return (String::new(), false),
    };
    match std::fs::read(&target) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(value) if !value.contains('\0') => (value, false),
            Ok(_) => (String::new(), true),
            Err(_) => (String::new(), true),
        },
        Err(_) => (String::new(), false),
    }
}

/// 把解决结果真正纳入暂存区。Git 的 `checkout --ours/--theirs` 只改工作区、
/// 不会消解索引里的 unmerged 记录，必须补一次 `git add`。
fn stage_conflict_resolution(root: &Path, file_path: &str) -> Result<(), String> {
    git_output_owned(root, &["add".into(), "--".into(), file_path.to_string()])
        .map(|_| ())
        .map_err(|error| format!("解决结果落暂存失败：{error}"))
}

/// 去掉冲突段里的基线区（diff3 的 `|||||||` 段在"当前侧"之后，
/// zdiff3 的在"对方侧"之后），只留下该侧真正的改动内容。
fn strip_conflict_base_section<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let base_marker = lines
        .iter()
        .position(|line| *line == "|||||||" || line.starts_with("||||||| "));
    match base_marker {
        Some(index) => lines[..index].to_vec(),
        None => lines.to_vec(),
    }
}

pub fn resolve_conflict_block(
    repository_path: &str,
    file_path: &str,
    block_index: usize,
    strategy: &str,
) -> Result<String, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    if !unresolved_paths(&root)
        .iter()
        .any(|path| path == &file_path)
    {
        return Err(format!("文件当前没有未解决冲突：{file_path}"));
    }
    if !matches!(strategy, "current" | "incoming" | "both") {
        return Err("未知的冲突块解决方式".into());
    }
    let target = repository_file_target(&root, &file_path)?;
    let content =
        std::fs::read_to_string(&target).map_err(|error| format!("无法读取冲突文件：{error}"))?;
    let lines: Vec<&str> = content.lines().collect();
    let mut blocks = Vec::new();
    let mut cursor = 0;
    while cursor < lines.len() {
        if !lines[cursor].starts_with("<<<<<<<") {
            cursor += 1;
            continue;
        }
        let start = cursor;
        if cursor + 1 >= lines.len() {
            return Err("冲突标记不完整，无法解析冲突块".into());
        }
        let Some(separator_offset) = lines[cursor + 1..]
            .iter()
            .position(|line| line.starts_with("======="))
        else {
            return Err("冲突标记不完整，无法解析冲突块".into());
        };
        let separator = cursor + 1 + separator_offset;
        if separator + 1 >= lines.len() {
            return Err("冲突标记不完整，无法解析冲突块".into());
        }
        let Some(end_offset) = lines[separator + 1..]
            .iter()
            .position(|line| line.starts_with(">>>>>>>"))
        else {
            return Err("冲突标记不完整，无法解析冲突块".into());
        };
        let end = separator + 1 + end_offset;
        blocks.push((start, separator, end));
        cursor = end + 1;
    }
    let Some(&(start, separator, end)) = blocks.get(block_index) else {
        return Err(format!("未找到第 {} 个冲突块", block_index + 1));
    };
    let current = strip_conflict_base_section(&lines[start + 1..separator]).join("\n");
    let incoming = strip_conflict_base_section(&lines[separator + 1..end]).join("\n");
    let replacement = match strategy {
        "current" => current,
        "incoming" => incoming,
        _ if current.is_empty() => incoming,
        _ if incoming.is_empty() => current,
        _ => format!("{current}\n{incoming}"),
    };
    let mut next = Vec::with_capacity(lines.len());
    next.extend_from_slice(&lines[..start]);
    if !replacement.is_empty() {
        next.extend(replacement.split('\n'));
    }
    next.extend_from_slice(&lines[end + 1..]);
    let mut output = next.join("\n");
    if content.ends_with('\n') {
        output.push('\n');
    }
    write_conflict_result(&root, &file_path, &output)?;
    Ok(output)
}

pub fn load_conflict_file(
    repository_path: &str,
    file_path: &str,
) -> Result<ConflictFileContent, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    if !unresolved_paths(&root)
        .iter()
        .any(|path| path == &file_path)
    {
        return Err(format!("文件当前没有未解决冲突：{file_path}"));
    }
    let (base, base_binary) = conflict_stage_text(&root, 1, &file_path);
    let (current, current_binary) = conflict_stage_text(&root, 2, &file_path);
    let (incoming, incoming_binary) = conflict_stage_text(&root, 3, &file_path);
    let (result, result_binary) = conflict_worktree_text(&root, &file_path);
    let operation = repository_operation(&root);
    let rebase = operation.as_ref().is_some_and(|item| item.kind == "rebase");
    let gitlink = conflict_stages_are_gitlink(&conflict_index_stages(&root, &file_path));
    Ok(ConflictFileContent {
        path: file_path,
        base,
        current,
        incoming,
        result,
        current_label: if rebase {
            "变基目标（当前）".into()
        } else {
            "当前分支".into()
        },
        incoming_label: if rebase {
            "正在应用的提交".into()
        } else {
            "对方分支".into()
        },
        binary: gitlink || base_binary || current_binary || incoming_binary || result_binary,
        gitlink,
    })
}

pub fn resolve_conflict_file(
    repository_path: &str,
    file_path: &str,
    strategy: &str,
    content: Option<&str>,
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    if !unresolved_paths(&root)
        .iter()
        .any(|path| path == &file_path)
    {
        return Err(format!("文件当前没有未解决冲突：{file_path}"));
    }
    let target = repository_file_target(&root, &file_path)?;
    let stages = conflict_index_stages(&root, &file_path);
    let gitlink = conflict_stages_are_gitlink(&stages);
    // 统一语义：一次策略调用之后，文件要么"解决完成并已落暂存"，
    // 要么明确保持未解决（结果里还剩冲突标记，属于阶段性保存）。
    match strategy {
        "current" | "incoming" => {
            let stage = if strategy == "current" { 2 } else { 3 };
            let side_name = if strategy == "current" {
                "当前"
            } else {
                "对方"
            };
            if gitlink {
                // gitlink 不能用 `checkout --ours/--theirs` + `add`：那条路径不会移动子模块的
                // 工作区指针，随后 `git add` 记录的是子模块当前 HEAD，会静默选到另一侧。
                // 这里直接把索引里该侧的对象号写回，选侧结果与记录内容必然一致。
                let (_, hash) = stages.get(&stage).cloned().ok_or_else(|| {
                    format!("{side_name}侧没有子模块引用记录，无法采用；请改用“删除文件”或手动记录子模块提交")
                })?;
                git_output_owned(
                    &root,
                    &[
                        "update-index".into(),
                        "--add".into(),
                        "--cacheinfo".into(),
                        "160000".into(),
                        hash,
                        file_path.clone(),
                    ],
                )?;
                // 子模块工作区尽力同步到已记录的引用；对象没取到也不影响本次解决结果。
                let _ = git_output_owned(
                    &root,
                    &[
                        "submodule".into(),
                        "update".into(),
                        "--checkout".into(),
                        "--".into(),
                        file_path.clone(),
                    ],
                );
            } else {
                let side = if strategy == "current" {
                    "ours"
                } else {
                    "theirs"
                };
                if let Err(error) = git_output_owned(
                    &root,
                    &[
                        "checkout".into(),
                        format!("--{side}"),
                        "--".into(),
                        file_path.clone(),
                    ],
                ) {
                    // 增删改类冲突里被删的那一侧没有 stage 记录，git 会直接报错，
                    // 这里补一句可执行的建议，而不是让用户面对裸文案。
                    return Err(format!(
                        "无法采用{side_name}版本：{error}；该侧已被删除时请改用“删除文件”"
                    ));
                }
                // checkout 只改工作区，索引里的 unmerged 记录还在：
                // 文本与二进制都必须补 add，二进制没有冲突标记、按整侧采用正是它的正确解法。
                stage_conflict_resolution(&root, &file_path)?;
            }
        }
        "both" => {
            if gitlink {
                return Err("Gitlink / 子模块引用不能“保留双方”，请选择一侧".into());
            }
            let (current, current_binary) = conflict_stage_text(&root, 2, &file_path);
            let (incoming, incoming_binary) = conflict_stage_text(&root, 3, &file_path);
            if current_binary || incoming_binary {
                return Err("二进制文件不能“保留双方”，请选择一侧或使用外部合并工具".into());
            }
            let mut combined = current.unwrap_or_default();
            if let Some(incoming) = incoming.filter(|value| !value.is_empty()) {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&incoming);
            }
            std::fs::write(&target, combined.as_bytes())
                .map_err(|error| format!("写入合并结果失败：{error}"))?;
            if !has_conflict_markers(&combined) {
                stage_conflict_resolution(&root, &file_path)?;
            }
        }
        "result" => {
            let content = content.ok_or_else(|| "缺少待保存的合并结果".to_string())?;
            if gitlink {
                return Err("Gitlink / 子模块引用不能按文本保存结果，请选择一侧".into());
            }
            let (_, worktree_binary) = conflict_worktree_text(&root, &file_path);
            if worktree_binary {
                return Err(
                    "二进制文件不能按文本保存合并结果，请选择一侧或使用外部合并工具".into(),
                );
            }
            write_conflict_result(&root, &file_path, content)?;
            // 这是"标记已解决"真正落暂存的地方：结果里已经没有冲突标记才算解决完成。
            // 仍带标记时只是阶段性保存，必须保持 unmerged，否则会被误当成已解决提交进去。
            if has_conflict_markers(content) {
                return Ok(());
            }
            stage_conflict_resolution(&root, &file_path)?;
        }
        "delete" => {
            git_output_owned(&root, &["rm".into(), "-f".into(), "--".into(), file_path])?;
        }
        _ => return Err("未知的冲突解决方式".into()),
    }
    Ok(())
}

pub fn launch_conflict_mergetool(repository_path: &str, file_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    if !unresolved_paths(&root)
        .iter()
        .any(|path| path == &file_path)
    {
        return Err(format!("文件当前没有未解决冲突：{file_path}"));
    }
    if optional_git_output(&root, &["config", "--get", "merge.tool"])
        .trim()
        .is_empty()
    {
        return Err("尚未配置 merge.tool，请先在 Git 配置中选择外部合并工具".into());
    }
    // 两个配置项必须各自带一个 -c：缺 -c 时 git 会把 `mergetool.trustExitCode=true`
    // 当成子命令名解析，直接报"不是 git 命令"，外部合并工具永远起不来。
    // trustExitCode=true 还让 git mergetool 在工具正常退出后自行把结果落暂存。
    git_output_owned(
        &root,
        &[
            "-c".into(),
            "mergetool.prompt=false".into(),
            "-c".into(),
            "mergetool.trustExitCode=true".into(),
            "mergetool".into(),
            "--no-prompt".into(),
            "--".into(),
            file_path,
        ],
    )
    .map(|_| ())
}

pub fn preview_repository_rebase(
    repository_path: &str,
    onto: &str,
) -> Result<RebasePreview, String> {
    let root = repository_root(repository_path)?;
    let onto_hash = resolve_commit(&root, onto.trim())?;
    let branch = git_output(&root, &["branch", "--show-current"])?
        .trim()
        .to_string();
    if branch.is_empty() {
        return Err("Detached HEAD 状态下无法开始变基".into());
    }
    let head = resolve_commit(&root, "HEAD")?;
    let merge_base = git_output_owned(&root, &["merge-base".into(), head, onto_hash.clone()])?
        .trim()
        .to_string();
    let steps = operation_steps(&root, &format!("{onto_hash}..HEAD"), 0)
        .into_iter()
        .map(|mut step| {
            step.status = "pending".into();
            step
        })
        .collect();
    Ok(RebasePreview {
        branch,
        onto: onto_hash.clone(),
        onto_short_hash: onto_hash.chars().take(8).collect(),
        merge_base,
        steps,
    })
}

pub fn continue_repository_operation(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let operation =
        repository_operation(&root).ok_or_else(|| "当前没有正在进行的 Git 操作".to_string())?;
    if !operation.conflicts.is_empty() {
        return Err(format!(
            "仍有 {} 个文件未解决冲突",
            operation.conflicts.len()
        ));
    }
    let args = match operation.kind.as_str() {
        "merge" => vec![
            "-c".into(),
            "core.editor=true".into(),
            "merge".into(),
            "--continue".into(),
        ],
        "rebase" => vec![
            "-c".into(),
            "core.editor=true".into(),
            "rebase".into(),
            "--continue".into(),
        ],
        "cherry-pick" => vec![
            "-c".into(),
            "core.editor=true".into(),
            "cherry-pick".into(),
            "--continue".into(),
        ],
        // revert 冲突后的 --continue 默认会弹编辑器确认还原信息（首次调用的 --no-edit
        // 不会传递到这里），与 merge 同样用 core.editor=true 抑制。
        "revert" => vec![
            "-c".into(),
            "core.editor=true".into(),
            "revert".into(),
            "--continue".into(),
        ],
        _ => return Err("当前操作不支持继续".into()),
    };
    match git_output_owned(&root, &args) {
        Ok(_) => Ok(()),
        // 与 cherry_pick_repository_commit_with_mainline 同一原则：空拣选状态用
        // CHERRY_PICK_HEAD + 索引结构判定，不依赖 Git 错误文案的语言。
        Err(_) if operation.kind == "cherry-pick" && is_empty_cherry_pick_state(&root) => {
            git_output_owned(&root, &["cherry-pick".into(), "--skip".into()]).map(|_| ())
        }
        // revert 被解决成空结果时同理：按 Git 语义跳过该还原并推进 sequencer 序列。
        Err(_) if operation.kind == "revert" && is_empty_revert_state(&root) => {
            git_output_owned(&root, &["revert".into(), "--skip".into()]).map(|_| ())
        }
        Err(error) => Err(error),
    }
}

pub fn skip_repository_operation(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let operation =
        repository_operation(&root).ok_or_else(|| "当前没有正在进行的 Git 操作".to_string())?;
    let command = match operation.kind.as_str() {
        "rebase" => "rebase",
        "cherry-pick" => "cherry-pick",
        "revert" => "revert",
        _ => return Err("合并操作不能跳过提交".into()),
    };
    git_output_owned(&root, &[command.into(), "--skip".into()]).map(|_| ())
}

pub fn abort_repository_operation(repository_path: &str) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let operation =
        repository_operation(&root).ok_or_else(|| "当前没有正在进行的 Git 操作".to_string())?;
    let command = match operation.kind.as_str() {
        "merge" => "merge",
        "rebase" => "rebase",
        "cherry-pick" => "cherry-pick",
        "revert" => "revert",
        _ => return Err("当前冲突不是由可中止的 Git 操作产生".into()),
    };
    git_output_owned(&root, &[command.into(), "--abort".into()]).map(|_| ())
}

/// 单条文件/行历史记录 → FileHistoryEntry（W3-3：批读与流式分页共用）。
/// 记录格式 `%x1e…%x1d<diff>`：元数据段在 `\x1d` 之前，`-L` 输出附带的 diff
/// 不进入 IPC 响应，只在流内被消费掉。超预算的 title/正文显式截断并标记。
fn file_history_entry_from_record(record: &str, truncated: &mut bool) -> Option<FileHistoryEntry> {
    let metadata = record
        .split_once('\x1d')
        .map(|(metadata, _)| metadata)
        .unwrap_or(record);
    let fields: Vec<&str> = metadata.trim().split('\x1f').collect();
    if fields.len() < 10 {
        return None;
    }
    let mut title = fields[8].to_string();
    if title.chars().count() > HISTORY_MAX_TITLE_CHARS {
        title = title.chars().take(HISTORY_MAX_TITLE_CHARS).collect();
        title.push('\u{2026}');
        *truncated = true;
    }
    let mut message = fields[9].trim().to_string();
    if message.chars().count() > HISTORY_MAX_MESSAGE_CHARS {
        message = message.chars().take(HISTORY_MAX_MESSAGE_CHARS).collect();
        message.push('\u{2026}');
        *truncated = true;
    }
    Some(FileHistoryEntry {
        hash: fields[0].to_string(),
        short_hash: fields[0].chars().take(7).collect(),
        parents: fields[1]
            .split_whitespace()
            .map(ToString::to_string)
            .collect(),
        author: fields[2].to_string(),
        email: fields[3].to_string(),
        time: fields[4].to_string(),
        committer: fields[5].to_string(),
        committer_email: fields[6].to_string(),
        commit_time: fields[7].to_string(),
        title,
        message,
    })
}

fn parse_file_history_entries(output: &str) -> Vec<FileHistoryEntry> {
    let mut truncated = false;
    output
        .split('\x1e')
        .filter_map(|record| file_history_entry_from_record(record, &mut truncated))
        .collect()
}

pub fn load_line_history(
    repository_path: &str,
    file_path: &str,
    line: usize,
    revision: Option<&str>,
) -> Result<Vec<FileHistoryEntry>, String> {
    if line == 0 || line > 10_000_000 {
        return Err("行号必须在 1 到 10000000 之间".into());
    }
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let revision = resolve_commit(&root, revision.unwrap_or("HEAD").trim())?;
    let line_range = format!("{line},{line}:{file_path}");
    let args = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "log".into(),
        "--max-count=200".into(),
        "--date=iso-strict".into(),
        "--no-color".into(),
        "--pretty=format:%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%cn%x1f%ce%x1f%cI%x1f%s%x1f%B%x1d"
            .into(),
        revision,
        "-L".into(),
        line_range,
    ];
    Ok(parse_file_history_entries(&git_output_owned(&root, &args)?))
}

pub fn load_file_commit_diff(
    repository_path: &str,
    commit: &str,
    file_path: &str,
    show_whitespace: bool,
) -> Result<Vec<DiffLine>, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let commit = resolve_commit(&root, commit.trim())?;
    let parent_line = git_output_owned(
        &root,
        &[
            "rev-list".into(),
            "--parents".into(),
            "-n".into(),
            "1".into(),
            commit.clone(),
        ],
    )?;
    let parent = parent_line
        .split_whitespace()
        .nth(1)
        .map(ToString::to_string);
    let mut args = if let Some(parent) = parent {
        vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "diff".into(),
            "--no-color".into(),
            parent,
            commit,
            "--unified=100000".into(),
        ]
    } else {
        vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "show".into(),
            "--format=".into(),
            "--no-color".into(),
            commit,
            "--unified=100000".into(),
        ]
    };
    args.push("--".into());
    args.push(file_path);
    let diff = git_output_owned(&root, &args)?;
    Ok(parse_diff_text(&diff, show_whitespace))
}

pub fn load_file_blame(
    repository_path: &str,
    file_path: &str,
    revision: Option<&str>,
) -> Result<Vec<BlameLine>, String> {
    let root = repository_root(repository_path)?;
    let file_path = validated_file_path(file_path)?;
    let mut args = vec![
        "-c".into(),
        "core.quotepath=false".into(),
        "blame".into(),
        "--line-porcelain".into(),
    ];
    if let Some(revision) = revision.filter(|value| !value.trim().is_empty()) {
        args.push(resolve_commit(&root, revision.trim())?);
    }
    args.extend(["--".into(), file_path]);
    let output = git_output_owned(&root, &args)?;
    let mut result = Vec::new();
    let mut lines = output.lines();
    while let Some(header) = lines.next() {
        let fields: Vec<&str> = header.split_whitespace().collect();
        if fields.len() < 3 || fields[0].len() < 7 {
            continue;
        }
        let hash = fields[0].to_string();
        let original_line = fields[1].parse().unwrap_or(0);
        let line = fields[2].parse().unwrap_or(0);
        let mut author = String::new();
        let mut email = String::new();
        let mut time = String::new();
        let mut content = String::new();
        for metadata in lines.by_ref() {
            if let Some(value) = metadata.strip_prefix("author ") {
                author = value.to_string();
            } else if let Some(value) = metadata.strip_prefix("author-mail ") {
                email = value.trim_matches(&['<', '>'][..]).to_string();
            } else if let Some(value) = metadata.strip_prefix("author-time ") {
                time = value.to_string();
            } else if let Some(value) = metadata.strip_prefix('\t') {
                content = value.to_string();
                break;
            }
        }
        result.push(BlameLine {
            line,
            original_line,
            short_hash: hash.chars().take(7).collect(),
            hash,
            author,
            email,
            time,
            content,
        });
    }
    Ok(result)
}

pub fn preview_branch_prefix(repository_path: &str, prefix: &str) -> Result<Vec<String>, String> {
    let root = repository_root(repository_path)?;
    let prefix = prefix.trim().trim_end_matches('/');
    if prefix.is_empty() {
        return Err("分支前缀不能为空".into());
    }
    let mut branches: Vec<String> = optional_git_output(
        &root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .lines()
    .map(str::trim)
    .filter(|branch| *branch == prefix || branch.starts_with(&format!("{prefix}/")))
    .map(ToString::to_string)
    .collect();
    branches.sort();
    Ok(branches)
}

pub fn delete_branch_prefix(
    repository_path: &str,
    prefix: &str,
    expected_branches: &[String],
) -> Result<(), String> {
    let root = repository_root(repository_path)?;
    let mut actual = preview_branch_prefix(repository_path, prefix)?;
    let mut expected = expected_branches.to_vec();
    actual.sort();
    expected.sort();
    if actual.is_empty() {
        return Err("该前缀下没有本地分支".into());
    }
    if actual != expected {
        return Err("分支列表已变化，请重新确认删除范围".into());
    }
    // Checked-out branches are skipped rather than rejected, so a group that happens to contain the
    // current branch still deletes everything else the confirmation dialog listed.
    let mut checked_out: HashSet<String> = parse_worktrees(&root)
        .into_iter()
        .filter_map(|worktree| worktree.branch)
        .collect();
    let current = optional_git_output(&root, &["branch", "--show-current"])
        .trim()
        .to_string();
    if !current.is_empty() {
        checked_out.insert(current);
    }
    actual.retain(|branch| !checked_out.contains(branch));
    // Every remaining branch was confirmed by the caller, and the checked-out ones are skipped, so an
    // empty list here just means the dialog already reported that nothing could be deleted.
    if actual.is_empty() {
        return Ok(());
    }
    let mut args = vec!["branch".into(), "-D".into(), "--".into()];
    args.extend(actual);
    git_output_owned(&root, &args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    /// 超时熔断 runner：超时路径 kill 并报错（sleep 挂起 5s，200ms 熔断），
    /// 快速退出的命令正常返回且 stderr 可读。
    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_kills_on_deadline_and_collects_output() {
        let mut hung = Command::new("sleep");
        hung.arg("5");
        let error = run_command_with_timeout(hung, Some(Duration::from_millis(200)), None)
            .expect_err("挂起命令应被超时中止");
        assert!(error.contains("超时"), "超时报错应可辨识：{error}");

        let mut failing = Command::new("git");
        failing.arg("--no-such-flag");
        let output = run_command_with_timeout(failing, Some(Duration::from_secs(5)), None)
            .expect("快速退出的命令应正常返回");
        assert!(!output.status.success(), "git --no-such-flag 应以非零退出");
        assert!(
            !String::from_utf8_lossy(&output.stderr).trim().is_empty(),
            "stderr 应被完整收集"
        );
    }

    /// 取消标志置位后 runner 立即 kill 并报「已取消」；无标志的超长命令不受
    /// 影响（timeout=None 时仅由取消驱动退出）。
    #[cfg(unix)]
    #[test]
    fn run_command_with_timeout_honours_cancel_flag() {
        let cancel = Arc::new(AtomicBool::new(true));
        let mut hung = Command::new("sleep");
        hung.arg("5");
        let error = run_command_with_timeout(hung, None, Some(Arc::clone(&cancel)))
            .expect_err("已取消的命令应立即中止");
        assert!(error.contains("已取消"), "取消报错应可辨识：{error}");
    }

    /// .0 = 仓库目录，.1 = 本次用例独占的基目录（内含仓库及其同级派生目录，
    /// 例如 worktree 用例的 repository.linked-worktree），Drop 时整体删除避免堆积。
    struct TestRepository(PathBuf, PathBuf);

    impl TestRepository {
        /// bare remote / peer clone / submodule 源这类辅助仓库没有派生的同级目录，
        /// 基目录即其自身。
        fn standalone(path: PathBuf) -> Self {
            let base = path.clone();
            Self(path, base)
        }

        /// 在本用例基目录内再开一个唯一子目录（远端 bare 库、协作者克隆等）。
        /// 放在基目录内部意味着即使句柄泄漏，也会被所属用例的 Drop 一起清掉。
        fn scratch_dir(&self, label: &str) -> PathBuf {
            unique_scratch_dir_under(&self.1, label)
        }
    }

    impl Drop for TestRepository {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.1);
        }
    }

    /// 测试临时目录的**唯一**分配器（全轨道只此一套，请勿再新增第二套序号/命名）。
    ///
    /// 命名：`branchline-<label>-<pid>-<纳秒>-<自增序号>`；抢占方式：`fs::create_dir`
    /// （目录已存在即报 AlreadyExists）——撞名就换下一个候选名重试，绝不复用已存在目录。
    /// 三个维度分别覆盖：跨进程（pid）、同进程并发线程（纳秒 + 自增序号）。
    /// 只用时间戳不够：本机 SystemTime 粒度到微秒级，并行用例曾拿到完全相同的
    /// pid+时间戳，`create_dir_all` 会静默复用同一目录，表现为随机 `git init` 失败
    /// （hooks/*.sample: File exists）与 Drop 互删他人工作目录。
    /// 清理：正常路径由 TestRepository::drop 删除；进程被强杀的残留由
    /// isolate_test_git_environment 里的 reap_stale_test_directories 兜底。
    static SCRATCH_DIRECTORY_SEQUENCE: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    fn unique_scratch_dir_under(parent: &Path, label: &str) -> PathBuf {
        // 配置隔离必须在任何 git 子进程起跑前完成（本函数是绝大多数用例的第一站）。
        isolate_test_git_environment();
        loop {
            let sequence =
                SCRATCH_DIRECTORY_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let candidate = parent.join(format!(
                "branchline-{label}-{}-{nanos}-{sequence}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => return candidate,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create scratch directory for {label}: {error}"),
            }
        }
    }

    /// 直接在系统临时目录下分配一个独立用例级目录（没有宿主 TestRepository 时用，
    /// 例如协作者克隆、子模组源仓库）。
    fn unique_scratch_dir(label: &str) -> PathBuf {
        unique_scratch_dir_under(&std::env::temp_dir(), label)
    }

    fn test_repository() -> TestRepository {
        let base = unique_scratch_dir("repo");
        let path = base.join("repository");
        // 目录建好之后所有可能失败的步骤都收在 prepare_test_repository 里返回 Result：
        // 失败时立刻把基目录删掉，绝不留下「有目录没句柄」的游离残留
        // （负向对照实验里那种先建目录再 expect(git init) 的写法，一批失败就会堆一批目录）。
        if let Err(error) = prepare_test_repository(&path) {
            let _ = fs::remove_dir_all(&base);
            panic!("prepare test repository at {}: {error}", path.display());
        }
        TestRepository(path, base)
    }

    fn prepare_test_repository(path: &Path) -> Result<(), String> {
        fs::create_dir_all(path).map_err(|error| format!("create directory: {error}"))?;
        git_output(path, &["init"]).map_err(|error| format!("git init: {error}"))?;
        git_output(path, &["config", "user.name", TEST_GIT_USER_NAME])
            .map_err(|error| format!("git user name: {error}"))?;
        git_output(path, &["config", "user.email", TEST_GIT_USER_EMAIL])
            .map_err(|error| format!("git user email: {error}"))?;
        // 仓库本地兜底显式覆盖（即便夹具文件意外缺失也不受开发机全局配置影响）：
        // 无 GPG 签名、默认（merge 两段）冲突风格、不自动 rebase，保证提交/冲突断言稳定。
        for (key, value) in [
            ("commit.gpgsign", "false"),
            ("merge.conflictstyle", TEST_CONFLICT_STYLE),
            ("pull.rebase", "false"),
        ] {
            git_output(path, &["config", key, value])
                .map_err(|error| format!("git config {key}: {error}"))?;
        }
        fs::write(path.join("README.md"), "first\n")
            .map_err(|error| format!("write README: {error}"))?;
        git_output(path, &["add", "README.md"]).map_err(|error| format!("git add: {error}"))?;
        git_output(path, &["commit", "-m", "初始提交"])
            .map_err(|error| format!("git commit: {error}"))?;
        Ok(())
    }

    #[test]
    fn commit_graph_retains_deeper_history_for_older_branches() {
        assert!(COMMIT_GRAPH_LIMIT >= 2_000);
    }

    #[test]
    fn normalizes_head_decorations_and_infers_only_an_exact_detached_branch() {
        assert_eq!(
            decorations("HEAD -> heads/feature/demo, refs/remotes/origin/feature/demo, tag: v1"),
            vec!["feature/demo", "origin/feature/demo", "v1"]
        );

        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read current branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["checkout", "--detach"]).expect("detach at local branch head");

        assert_eq!(
            read_repository(&path)
                .expect("read detached repository")
                .branch,
            branch
        );
    }

    #[test]
    fn repository_state_token_changes_with_worktree_and_history() {
        let repository = test_repository();
        let clean = repository_state_token(&repository.0.to_string_lossy())
            .expect("read clean repository token");

        fs::write(repository.0.join("README.md"), "first\nsecond\n").expect("modify tracked file");
        let modified = repository_state_token(&repository.0.to_string_lossy())
            .expect("read modified repository token");
        assert_ne!(modified, clean);

        git_output(&repository.0, &["add", "README.md"]).expect("stage update");
        git_output(&repository.0, &["commit", "-m", "second commit"]).expect("commit update");
        let committed = repository_state_token(&repository.0.to_string_lossy())
            .expect("read committed repository token");
        assert_ne!(committed, modified);
    }

    #[test]
    fn ignores_leading_and_trailing_whitespace_changes_when_requested() {
        let repository = test_repository();
        fs::write(repository.0.join("README.md"), "  first   \nsec ond\n")
            .expect("change whitespace and add a substantive line");

        let rows = parse_unstaged_diff(&repository.0, "README.md", false)
            .expect("read whitespace-filtered diff");

        assert!(
            rows.iter()
                .all(|row| row.code.trim() != "first" || row.kind == "same"),
            "{:?}",
            rows.iter()
                .map(|row| (&row.kind, &row.code))
                .collect::<Vec<_>>()
        );
        assert!(rows
            .iter()
            .any(|row| row.code == "sec ond" && row.kind == "add"));
        assert!(parse_unstaged_diff(&repository.0, "README.md", true)
            .expect("read regular diff")
            .iter()
            .any(|row| row.code.trim() == "first" && row.kind != "same"));
    }

    #[test]
    fn preserves_both_whitespace_variants_for_line_patch_context() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "first\nsecond\nthird\n")
            .expect("write patch context baseline");
        git_output(&repository.0, &["add", "README.md"]).expect("stage patch context baseline");
        git_output(&repository.0, &["commit", "-m", "patch context baseline"])
            .expect("commit patch context baseline");
        fs::write(
            repository.0.join("README.md"),
            "  first  \nsecond!\nthird\n",
        )
        .expect("modify whitespace and substantive content");

        let rows = parse_unstaged_diff(&repository.0, "README.md", false)
            .expect("read whitespace-filtered diff");
        let hidden_whitespace_row = rows
            .iter()
            .find(|row| row.kind == "same" && row.old_code.is_some() && row.new_code.is_some())
            .expect("retain old and new forms for the hidden whitespace change");
        assert_eq!(hidden_whitespace_row.old_code.as_deref(), Some("first"));
        assert_eq!(hidden_whitespace_row.new_code.as_deref(), Some("  first  "));

        let stage_patch_text = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,3 +1,3 @@\n first\n-second\n+second!\n third\n";
        stage_patch(&path, stage_patch_text).expect("stage substantive line with old-side context");
        let restore_patch_text = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,3 +1,3 @@\n   first  \n-second\n+second!\n third\n";
        restore_patch(&path, restore_patch_text)
            .expect("restore substantive line with new-side context");

        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read restored file"),
            "  first  \nsecond\nthird\n"
        );
        assert!(
            git_output(&repository.0, &["diff", "--cached", "--", "README.md"])
                .expect("read staged diff")
                .contains("+second!")
        );
    }

    #[test]
    fn restores_an_insertion_only_worktree_patch() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "first\ninserted\n")
            .expect("modify tracked file");
        let patch = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,0 +2,1 @@\n+inserted\n";

        restore_patch(&path, patch).expect("restore insertion-only patch");

        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read restored file"),
            "first\n"
        );
    }

    #[test]
    fn unstages_a_selected_patch_without_changing_the_worktree() {
        let repository = test_repository();
        git_output(&repository.0, &["config", "core.autocrlf", "false"]).unwrap();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "first!\nsecond\n").unwrap();
        git_output(&repository.0, &["add", "README.md"]).unwrap();
        fs::write(repository.0.join("README.md"), "first!\nsecond\nlocal\n").unwrap();
        let patch = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,1 +1,2 @@\n first!\n+second\n";
        unstage_patch(&path, patch).expect("unstage selected insertion");
        assert_eq!(
            git_output(&repository.0, &["show", ":README.md"]).unwrap(),
            "first!\n"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).unwrap(),
            "first!\nsecond\nlocal\n"
        );
        assert!(unstage_patch(&path, "").is_err());
        assert!(unstage_patch(&path, "--- a/../outside\n+++ b/../outside\n").is_err());
    }

    #[test]
    fn unstages_a_new_file_patch_without_head() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        git_output(&repository.0, &["checkout", "--orphan", "empty"]).unwrap();
        git_output(&repository.0, &["rm", "--cached", "README.md"]).unwrap();
        fs::write(repository.0.join("new.txt"), "new\n").unwrap();
        git_output(&repository.0, &["add", "new.txt"]).unwrap();
        let patch = "diff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,1 @@\n+new\n";
        unstage_patch(&path, patch).expect("unstage added file without HEAD");
        assert!(git_output(&repository.0, &["ls-files", "--", "new.txt"])
            .unwrap()
            .is_empty());
        assert_eq!(
            fs::read_to_string(repository.0.join("new.txt")).unwrap(),
            "new\n"
        );
    }

    #[test]
    fn unstaging_a_deleted_executable_preserves_its_head_mode() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        git_output(&repository.0, &["update-index", "--chmod=+x", "README.md"]).unwrap();
        git_output(&repository.0, &["commit", "-m", "make executable"]).unwrap();
        git_output(&repository.0, &["rm", "-f", "README.md"]).unwrap();
        let patch = "diff --git a/README.md b/README.md\ndeleted file mode 100644\n--- a/README.md\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-first\n";
        unstage_patch(&path, patch).expect("restore deleted executable to index");
        let index_entry =
            git_output(&repository.0, &["ls-files", "--stage", "--", "README.md"]).unwrap();
        assert!(index_entry.starts_with("100755 "), "{index_entry}");
        assert!(!repository.0.join("README.md").exists());
    }

    #[test]
    fn crlf_diff_rows_keep_patch_content_separate_from_display_text() {
        let rows = parse_diff_text(
            "@@ -1,3 +1,3 @@\n context\r\n-old\r\n+new\r\n tail\r\n",
            true,
        );
        assert_eq!(rows[0].old_code.as_deref(), Some("context\r"));
        assert_eq!(rows[1].old_code.as_deref(), Some("old\r"));
        assert_eq!(rows[2].new_code.as_deref(), Some("new\r"));
        assert_eq!(rows[2].code, "new");
        let hidden = parse_diff_text(
            "@@ -1,2 +1,2 @@\n-old\r\n-tail\r\n+new\r\n+  tail  \r\n",
            false,
        );
        assert_eq!(hidden[2].old_code.as_deref(), Some("tail\r"));
        assert_eq!(hidden[2].new_code.as_deref(), Some("  tail  \r"));
    }

    #[test]
    fn parsed_crlf_block_can_be_staged_unstaged_and_restored() {
        let repository = test_repository();
        let root = &repository.0;
        let path = root.to_string_lossy().to_string();
        git_output(root, &["config", "core.autocrlf", "false"]).unwrap();
        let before = "context\r\nold\r\ntail\r\n";
        let after = "context\r\nnew\r\ntail\r\n";
        fs::write(root.join("README.md"), before).unwrap();
        git_output(root, &["add", "README.md"]).unwrap();
        git_output(root, &["commit", "-m", "CRLF baseline"]).unwrap();
        // Reproduce repositories whose existing index retains CRLF even with input conversion.
        git_output(root, &["config", "core.autocrlf", "input"]).unwrap();
        fs::write(root.join("README.md"), after).unwrap();
        let rows = parse_unstaged_diff(root, "README.md", true).unwrap();
        let body: String = rows
            .iter()
            .map(|row| {
                let (prefix, code) = match row.kind.as_str() {
                    "del" => ('-', row.old_code.as_ref().unwrap()),
                    "add" => ('+', row.new_code.as_ref().unwrap()),
                    _ => (' ', row.old_code.as_ref().unwrap()),
                };
                format!("{prefix}{code}\n")
            })
            .collect();
        let patch = format!("diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,3 +1,3 @@\n{body}");
        stage_patch(&path, &patch).expect("stage parsed CRLF block");
        assert_eq!(git_output(root, &["show", ":README.md"]).unwrap(), after);
        unstage_patch(&path, &patch).expect("unstage CRLF block");
        assert_eq!(git_output(root, &["show", ":README.md"]).unwrap(), before);
        assert_eq!(fs::read_to_string(root.join("README.md")).unwrap(), after);
        restore_patch(&path, &patch).expect("restore CRLF block");
        assert_eq!(fs::read_to_string(root.join("README.md")).unwrap(), before);
    }

    #[test]
    fn retains_missing_newline_markers_in_diff_rows() {
        let rows = parse_diff_text(
            "@@ -1 +1 @@\n-old\n\\ No newline at end of file\n+new\n\\ No newline at end of file\n",
            true,
        );
        assert!(rows[0].old_no_newline);
        assert!(rows[1].new_no_newline);
    }

    #[test]
    fn hidden_whitespace_context_keeps_replacements_in_file_order() {
        let rows = parse_diff_text("@@ -1,2 +1,2 @@\n-old\n-tail\n+new\n+  tail  \n", false);
        assert_eq!(
            rows.iter()
                .map(|row| (row.kind.as_str(), row.code.as_str()))
                .collect::<Vec<_>>(),
            vec![("del", "old"), ("add", "new"), ("same", "  tail  ")]
        );
    }

    #[test]
    fn undoes_last_commit_while_preserving_changes_as_unstaged() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "second\n").expect("write second commit");
        git_output(&repository.0, &["add", "README.md"]).expect("stage second commit");
        let parent = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read parent commit")
            .trim()
            .to_string();
        git_output(&repository.0, &["commit", "-m", "第二次提交"]).expect("create second commit");

        let message = undo_last_commit(&path).expect("undo latest commit");

        assert_eq!(message.trim(), "第二次提交");
        assert_eq!(
            git_output(&repository.0, &["rev-parse", "HEAD"])
                .expect("read restored head")
                .trim(),
            parent
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read preserved changes"),
            "second\n"
        );
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read undo status")
            .lines()
            .any(|line| line.starts_with(" M README.md")));
    }

    #[test]
    fn undoes_last_commit_without_rejecting_existing_worktree_changes() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "second\n").expect("write second commit");
        git_output(&repository.0, &["add", "README.md"]).expect("stage second commit");
        git_output(&repository.0, &["commit", "-m", "第二次提交"]).expect("create second commit");
        fs::write(repository.0.join("README.md"), "second\nlocal\n")
            .expect("write existing worktree change");

        let message = undo_last_commit(&path).expect("undo latest commit with dirty worktree");

        assert_eq!(message.trim(), "第二次提交");
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read preserved changes"),
            "second\nlocal\n"
        );
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read undo status")
            .lines()
            .any(|line| line.starts_with(" M README.md")));
    }

    #[test]
    fn reverts_a_regular_commit_into_a_new_commit() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "second\n").expect("write second commit");
        git_output(&repository.0, &["add", "README.md"]).expect("stage second commit");
        git_output(&repository.0, &["commit", "-m", "第二次提交"]).expect("create second commit");
        let reverted = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read reverted source")
            .trim()
            .to_string();

        revert_repository_commit(&path, &reverted, None).expect("revert latest commit");

        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read reverted file"),
            "first\n"
        );
        assert_eq!(
            git_output(&repository.0, &["log", "-1", "--format=%s"])
                .expect("read revert subject")
                .trim(),
            "Revert \"第二次提交\""
        );
    }

    /// revert 冲突夹具：base(first) → 待还原提交(second) → 后续提交(third)。
    /// 还原待还原提交要求把行内容恢复为 first，但该行已被后续提交改为 third → 必然冲突。
    /// 返回 (仓库, 路径, 被还原提交哈希)。
    fn conflicted_revert_repository() -> (TestRepository, String, String) {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "second\n").expect("write revert target");
        git_output(&repository.0, &["add", "README.md"]).expect("stage revert target");
        git_output(&repository.0, &["commit", "-m", "待还原提交"]).expect("commit revert target");
        let target = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read revert target hash")
            .trim()
            .to_string();
        fs::write(repository.0.join("README.md"), "third\n").expect("write follow-up");
        git_output(&repository.0, &["add", "README.md"]).expect("stage follow-up");
        git_output(&repository.0, &["commit", "-m", "后续提交"]).expect("commit follow-up");
        revert_repository_commit(&path, &target, None).expect_err("revert should conflict");
        (repository, path, target)
    }

    #[test]
    fn reports_a_conflicted_revert_as_a_resumable_revert_operation() {
        let (repository, path, target) = conflicted_revert_repository();

        let snapshot = read_repository(&path).expect("read revert conflict state");
        let operation = snapshot.operation.expect("revert stays in progress");

        assert_eq!(operation.kind, "revert");
        assert_eq!(operation.label, "还原进行中");
        assert_eq!(operation.conflicts, vec!["README.md"]);
        assert_eq!(operation.current_commit.as_deref(), Some(target.as_str()));
        assert_eq!(operation.message.as_deref(), Some("Revert \"待还原提交\""));
        assert_eq!(operation.current_step, 1);
        assert_eq!(operation.total_steps, 1);
        assert!(git_internal_path(&repository.0, "REVERT_HEAD").is_file());
    }

    #[test]
    fn continues_a_conflicted_revert_into_a_revert_commit() {
        let (repository, path, _) = conflicted_revert_repository();
        fs::write(repository.0.join("README.md"), "first\n").expect("resolve revert conflict");
        stage_files(&path, &["README.md".into()], false).expect("stage resolved revert file");

        continue_repository_operation(&path).expect("continue conflicted revert");

        let snapshot = read_repository(&path).expect("read completed revert");
        assert!(snapshot.operation.is_none(), "REVERT_HEAD must be cleared");
        assert_eq!(
            git_output(&repository.0, &["log", "-1", "--format=%s"])
                .expect("read revert subject")
                .trim(),
            "Revert \"待还原提交\""
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read reverted file"),
            "first\n"
        );
    }

    #[test]
    fn aborts_a_conflicted_revert_back_to_the_pre_revert_state() {
        let (repository, path, _) = conflicted_revert_repository();
        let before = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read pre-revert head")
            .trim()
            .to_string();

        abort_repository_operation(&path).expect("abort conflicted revert");

        assert_eq!(
            git_output(&repository.0, &["rev-parse", "HEAD"])
                .expect("read restored head")
                .trim(),
            before
        );
        assert!(read_repository(&path)
            .expect("read aborted revert")
            .operation
            .is_none());
        assert!(!git_internal_path(&repository.0, "REVERT_HEAD").exists());
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read aborted status")
            .trim()
            .is_empty());
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read restored file"),
            "third\n"
        );
    }

    #[test]
    fn skips_a_conflicted_revert_and_leaves_no_revert_commit() {
        let (repository, path, _) = conflicted_revert_repository();
        let before = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read pre-revert head")
            .trim()
            .to_string();

        // Git 语义：revert --skip 丢弃当前还原并结束序列（单提交场景即彻底退出 revert）。
        skip_repository_operation(&path).expect("skip conflicted revert");

        assert_eq!(
            git_output(&repository.0, &["rev-parse", "HEAD"])
                .expect("read head after skip")
                .trim(),
            before
        );
        assert!(read_repository(&path)
            .expect("read repository after skip")
            .operation
            .is_none());
    }

    #[test]
    fn continues_an_emptied_revert_by_skipping_it() {
        let (repository, path, _) = conflicted_revert_repository();
        // 把冲突解决成与 HEAD 完全一致（third）：还原结果为空提交，
        // git revert --continue 必然失败，应像 cherry-pick 一样按结构信号转为跳过。
        fs::write(repository.0.join("README.md"), "third\n").expect("resolve to unchanged");
        stage_files(&path, &["README.md".into()], false).expect("stage unchanged resolution");
        let before = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read head before empty continue")
            .trim()
            .to_string();

        continue_repository_operation(&path).expect("continue should skip the emptied revert");

        assert!(!is_empty_revert_state(&repository.0));
        assert_eq!(
            git_output(&repository.0, &["rev-parse", "HEAD"])
                .expect("read head after emptied revert")
                .trim(),
            before,
            "an empty revert must not create a commit"
        );
        assert!(read_repository(&path)
            .expect("read repository after emptied revert")
            .operation
            .is_none());
    }

    #[test]
    fn continues_a_conflicted_merge_revert_without_asking_for_the_mainline_again() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        fs::write(repository.0.join("README.md"), "A\nB\nC\nD\nE\n").expect("write five-line base");
        git_output(&repository.0, &["commit", "-am", "五线基线"]).expect("commit five-line base");
        git_output(&repository.0, &["switch", "-c", "feat/mainline"])
            .expect("create feature branch");
        fs::write(repository.0.join("README.md"), "AFEAT\nB\nC\nD\nE\n")
            .expect("feature edits first line");
        git_output(&repository.0, &["commit", "-am", "功能侧改动"]).expect("commit feature edit");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch back to base");
        fs::write(repository.0.join("README.md"), "A\nB\nC\nD\nEMAIN\n")
            .expect("main edits last line");
        git_output(&repository.0, &["commit", "-am", "主线侧改动"]).expect("commit main edit");
        git_output(
            &repository.0,
            &["merge", "--no-edit", "-m", "合并功能", "feat/mainline"],
        )
        .expect("merge feature cleanly");
        let merge_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read merge commit hash")
            .trim()
            .to_string();
        fs::write(repository.0.join("README.md"), "AFEAT\nB\nC\nD\nEMAIN\nF\n")
            .expect("append after merge");
        git_output(&repository.0, &["commit", "-am", "合并之后的追加"]).expect("commit append");
        fs::write(
            repository.0.join("README.md"),
            "AFEAT2\nB\nC\nD\nEMAIN\nF\n",
        )
        .expect("rewrite merged line afterwards");
        git_output(&repository.0, &["commit", "-am", "合并之后的改写"]).expect("commit rewrite");

        revert_repository_commit(&path, &merge_hash, Some(1))
            .expect_err("merge revert should conflict");

        let snapshot = read_repository(&path).expect("read merge revert conflict");
        let operation = snapshot.operation.expect("merge revert in progress");
        assert_eq!(operation.kind, "revert");
        assert_eq!(
            operation.current_commit.as_deref(),
            Some(merge_hash.as_str())
        );
        assert_eq!(operation.message.as_deref(), Some("Revert \"合并功能\""));
        assert_eq!(operation.conflicts, vec!["README.md"]);

        // 主线只参与首次 diff：解决后 continue 无需重新指定 -m，主线信息不会丢失。
        fs::write(repository.0.join("README.md"), "A\nB\nC\nD\nEMAIN\nF\n")
            .expect("resolve reverting the feature line");
        stage_files(&path, &["README.md".into()], false).expect("stage merge revert resolution");
        continue_repository_operation(&path).expect("continue merge revert without mainline");

        let snapshot = read_repository(&path).expect("read completed merge revert");
        assert!(snapshot.operation.is_none());
        assert_eq!(
            git_output(&repository.0, &["log", "-1", "--format=%s"])
                .expect("read merge revert subject")
                .trim(),
            "Revert \"合并功能\""
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read reverted file"),
            "A\nB\nC\nD\nEMAIN\nF\n"
        );
    }

    #[test]
    fn tracks_a_multi_commit_revert_sequence_with_step_progress() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        for (content, message) in [
            ("one\n", "还原目标一"),
            ("two\n", "还原目标二"),
            ("three\n", "无关最新提交"),
        ] {
            fs::write(repository.0.join("README.md"), content).expect("write step commit");
            git_output(&repository.0, &["add", "README.md"]).expect("stage step commit");
            git_output(&repository.0, &["commit", "-m", message]).expect("create step commit");
        }
        let second = git_output(&repository.0, &["rev-parse", "HEAD~1"])
            .expect("read second commit")
            .trim()
            .to_string();
        let first = git_output(&repository.0, &["rev-parse", "HEAD~2"])
            .expect("read first commit")
            .trim()
            .to_string();

        // 序列还原（先还原较新的 HEAD~1，再还原 HEAD~2）：首个还原与无关最新提交冲突。
        git_output_owned(
            &repository.0,
            &[
                "revert".into(),
                "--no-edit".into(),
                second.clone(),
                first.clone(),
            ],
        )
        .expect_err("first revert of the sequence should conflict");

        let snapshot = read_repository(&path).expect("read sequence revert conflict");
        let operation = snapshot.operation.expect("revert sequence in progress");
        assert_eq!(operation.kind, "revert");
        assert_eq!(operation.current_step, 1);
        assert_eq!(operation.total_steps, 2);
        assert_eq!(operation.steps.len(), 2);
        assert_eq!(operation.steps[0].hash, second);
        assert_eq!(operation.steps[0].status, "current");
        assert_eq!(operation.steps[1].hash, first);
        assert_eq!(operation.steps[1].status, "pending");

        // 解决首个还原：冲突三方是 base=two / ours=three / theirs=one，取 one
        // 让第二个还原（one→first）能干净应用，continue 自动推进 sequencer 收尾。
        fs::write(repository.0.join("README.md"), "one\n")
            .expect("resolve to the reverted content");
        stage_files(&path, &["README.md".into()], false).expect("stage sequence resolution");
        continue_repository_operation(&path).expect("continue the revert sequence");

        let snapshot = read_repository(&path).expect("read completed revert sequence");
        assert!(snapshot.operation.is_none());
        let subjects = git_output(&repository.0, &["log", "-2", "--format=%s"])
            .expect("read sequence subjects");
        assert_eq!(
            subjects.lines().map(str::trim).collect::<Vec<_>>(),
            vec!["Revert \"还原目标一\"", "Revert \"还原目标二\""]
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read fully reverted file"),
            "first\n"
        );
    }

    #[test]
    fn rejects_a_second_revert_while_an_operation_is_in_progress() {
        let (repository, path, target) = conflicted_revert_repository();
        let head = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read head")
            .trim()
            .to_string();

        let error = revert_repository_commit(&path, &head, None)
            .expect_err("revert must refuse during the pending revert");

        assert!(
            error.contains("revert"),
            "error should name the pending kind: {error}"
        );
        assert!(
            error.contains("冲突面板"),
            "error should point at the panel: {error}"
        );
        // 冲突态本身不能被二次调用破坏。
        let snapshot = read_repository(&path).expect("re-read after refused revert");
        let operation = snapshot.operation.expect("still reverting");
        assert_eq!(
            operation.kind, "revert",
            "the pending REVERT_HEAD state must survive"
        );
        assert_eq!(operation.current_commit.as_deref(), Some(target.as_str()));
    }

    #[test]
    fn classifies_idle_revert_and_merge_operation_states() {
        // 无操作：空闲仓库不产出任何操作状态。
        let idle = test_repository();
        let idle_path = idle.0.to_string_lossy().to_string();
        assert!(read_repository(&idle_path)
            .expect("read idle repository")
            .operation
            .is_none());

        // revert 中：REVERT_HEAD 必须被识别为 revert，而不是 merge/cherry-pick/conflict。
        let (_revert_repository, revert_path, _) = conflicted_revert_repository();
        let revert_operation = read_repository(&revert_path)
            .expect("read reverting repository")
            .operation
            .expect("revert detected");
        assert_eq!(revert_operation.kind, "revert");

        // 其他操作中：merge 冲突不能被误判成 revert。
        let (merge_repository, merge_path) = conflicted_repository();
        assert_eq!(
            repository_operation(&merge_repository.0)
                .expect("merge detected")
                .kind,
            "merge"
        );
    }

    #[test]
    fn saves_and_clears_a_repository_commit_template() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();

        let snapshot = update_repository_commit_template(
            &path,
            "feat: complete message\n\nIssue: BL-42\n# editor hint\n",
        )
        .expect("save repository template");
        let template = snapshot.commit_template.expect("read saved template");
        assert_eq!(
            template.content,
            "feat: complete message\n\nIssue: BL-42\n# editor hint\n"
        );
        assert_eq!(
            git_output(
                &repository.0,
                &["config", "--local", "--get", "commit.template"]
            )
            .expect("read local template setting")
            .trim(),
            template.path
        );

        let snapshot = clear_repository_commit_template(&path).expect("clear repository template");
        assert!(git_output(
            &repository.0,
            &["config", "--local", "--get", "commit.template"]
        )
        .is_err());
        assert!(
            snapshot.commit_template.is_none()
                || snapshot.commit_template.unwrap().path != template.path
        );
        assert!(!Path::new(&template.path).exists());
    }

    #[test]
    fn reads_repository_and_updates_staging_state() {
        let repository = test_repository();
        fs::write(
            repository.0.join(".git").join("commit-template.txt"),
            "feat: 默认标题\n\n默认正文\n# 提交时删除此注释\n",
        )
        .expect("write commit template");
        git_output(
            &repository.0,
            &["config", "commit.template", ".git/commit-template.txt"],
        )
        .expect("configure commit template");
        fs::write(repository.0.join("README.md"), "first\nsecond\n").expect("update file");
        let path = repository.0.to_string_lossy().to_string();

        let snapshot = read_repository(&path).expect("read repository");
        assert_eq!(snapshot.commits.len(), 1);
        assert_eq!(snapshot.commits[0].title, "初始提交");
        assert_eq!(snapshot.files.len(), 1);
        assert!(snapshot.files[0].unstaged);
        let template = snapshot.commit_template.expect("read commit template");
        assert_eq!(
            Path::new(&template.path)
                .file_name()
                .and_then(|value| value.to_str()),
            Some("commit-template.txt")
        );
        assert!(template.content.contains("feat: 默认标题"));

        let staged_files = stage_files(&path, &["README.md".into()], false).expect("stage file");
        assert!(staged_files[0].staged);
        let snapshot = read_repository(&path).expect("read staged repository");
        assert!(snapshot.files[0].staged);

        fs::write(repository.0.join("README.md"), "first\nsecond\nthird\n")
            .expect("add unstaged update after staging");
        let discarded_files = discard_worktree_files(&path, &["README.md".into()])
            .expect("discard unstaged tracked update");
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md"))
                .expect("read restored file")
                .replace("\r\n", "\n"),
            "first\nsecond\n"
        );
        assert!(discarded_files[0].staged);
        assert!(!discarded_files[0].unstaged);

        fs::write(repository.0.join("untracked.txt"), "temporary\n").expect("write untracked file");
        discard_worktree_files(&path, &["untracked.txt".into()]).expect("discard untracked file");
        assert!(!repository.0.join("untracked.txt").exists());
        assert!(discard_worktree_files(&path, &["../outside.txt".into()]).is_err());

        let unstaged_files = unstage_files(&path, &["README.md".into()]).expect("unstage file");
        assert!(unstaged_files[0].unstaged);
        let snapshot = read_repository(&path).expect("read unstaged repository");
        assert!(snapshot.files[0].unstaged);

        git_output(&repository.0, &["add", "README.md"]).expect("stage history update");
        git_output(
            &repository.0,
            &["commit", "-m", "更新说明", "-m", "完整提交正文"],
        )
        .expect("commit history update");
        let history = drain_file_history(&path, "README.md");
        assert_eq!(history.len(), 2);
        assert!(history[0].message.contains("完整提交正文"));
        let stats = load_commit_stats(&path, &history[0].hash).expect("load commit stats");
        assert_eq!(stats.files, 1);
        assert_eq!(stats.additions, 1);
        let commit_files = load_commit_files(&path, &history[0].hash).expect("load commit files");
        assert_eq!(commit_files.len(), 1);
        assert_eq!(commit_files[0].path, "README.md");
        assert_eq!(commit_files[0].r#type, "M");
        let root_files = load_commit_files(&path, &history[1].hash).expect("load root files");
        assert_eq!(root_files.len(), 1);
        assert_eq!(root_files[0].r#type, "A");
        assert!(
            !load_file_commit_diff(&path, &history[0].hash, "README.md", true)
                .expect("load historical file diff")
                .is_empty()
        );
        let blame = load_file_blame(&path, "README.md", None).expect("load file blame");
        assert_eq!(blame.len(), 2);
        let historical_blame = load_file_blame(&path, "README.md", Some(&history[1].hash))
            .expect("load blame at historical revision");
        assert_eq!(historical_blame.len(), 1);
        let line_history =
            load_line_history(&path, "README.md", 2, None).expect("load selected line history");
        assert_eq!(line_history.len(), 1);
        assert_eq!(line_history[0].title, "更新说明");

        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", "-c", "history/unmerged"])
            .expect("create unmerged history branch");
        fs::write(
            repository.0.join("README.md"),
            "first\nsecond\nbranch only\n",
        )
        .expect("write unmerged file update");
        git_output(&repository.0, &["add", "README.md"]).expect("stage unmerged file update");
        git_output(&repository.0, &["commit", "-m", "未合入文件修改"])
            .expect("commit unmerged file update");
        git_output(&repository.0, &["switch", &base_branch]).expect("return to base branch");
        let all_ref_history = drain_file_history(&path, "README.md");
        assert!(all_ref_history
            .iter()
            .any(|entry| entry.title == "未合入文件修改"));

        git_output(&repository.0, &["branch", "feat/one"]).expect("create first branch");
        git_output(&repository.0, &["branch", "feat/two"]).expect("create second branch");
        let branches = preview_branch_prefix(&path, "feat").expect("preview prefix");
        assert_eq!(branches, vec!["feat/one", "feat/two"]);
        delete_branch_prefix(&path, "feat", &branches).expect("delete prefix");
        assert!(preview_branch_prefix(&path, "feat")
            .expect("preview deleted prefix")
            .is_empty());
    }

    #[test]
    fn separates_staged_and_unstaged_diff_for_the_same_file() {
        let repository = test_repository();
        fs::write(repository.0.join("README.md"), "first\nstaged\n").expect("write staged change");
        git_output(&repository.0, &["add", "README.md"]).expect("stage change");
        fs::write(repository.0.join("README.md"), "first\nstaged\nunstaged\n")
            .expect("write unstaged change");

        let staged = parse_staged_diff(&repository.0, "README.md", true).expect("read staged diff");
        let unstaged =
            parse_unstaged_diff(&repository.0, "README.md", true).expect("read unstaged diff");

        assert!(staged
            .iter()
            .any(|line| line.code == "staged" && line.kind == "add"));
        assert!(!staged
            .iter()
            .any(|line| line.code == "unstaged" && line.kind == "add"));
        assert!(unstaged
            .iter()
            .any(|line| line.code == "unstaged" && line.kind == "add"));
        assert!(!unstaged
            .iter()
            .any(|line| line.code == "staged" && line.kind == "add"));
    }

    #[test]
    fn stages_a_context_anchored_deletion_patch_at_the_original_location() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("README.md"), "top\nremove\nbottom\n").expect("write baseline");
        git_output(&repository.0, &["add", "README.md"]).expect("stage baseline");
        git_output(&repository.0, &["commit", "-m", "baseline"]).expect("commit baseline");
        fs::write(repository.0.join("README.md"), "top\nbottom\n").expect("remove line");
        let patch = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1,3 +1,2 @@\n top\n-remove\n bottom\n";

        stage_patch(&path, patch).expect("stage deletion patch");

        let cached = git_output(&repository.0, &["diff", "--cached", "--", "README.md"])
            .expect("read cached diff");
        assert!(cached.contains("-remove"));
        assert!(!cached.contains("+remove"));
    }

    #[test]
    fn deletes_available_prefix_branches_and_skips_worktree_branches() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let worktree_path = repository.0.with_file_name(format!(
            "{}-linked",
            repository
                .0
                .file_name()
                .and_then(|name| name.to_str())
                .expect("repository name")
        ));
        git_output(&repository.0, &["branch", "feature/free"]).expect("create free branch");
        git_output(&repository.0, &["branch", "feature/linked"]).expect("create linked branch");
        git_output(
            &repository.0,
            &[
                "worktree",
                "add",
                worktree_path.to_str().expect("worktree path"),
                "feature/linked",
            ],
        )
        .expect("add linked worktree");

        let branches = preview_branch_prefix(&path, "feature").expect("preview prefix");
        delete_branch_prefix(&path, "feature", &branches)
            .expect("checked out worktree branch is skipped");
        assert_eq!(
            preview_branch_prefix(&path, "feature").expect("preview remaining prefix"),
            vec!["feature/linked"]
        );
        let _ = fs::remove_dir_all(worktree_path);
    }

    #[test]
    fn skips_the_current_branch_instead_of_rejecting_the_prefix() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        git_output(&repository.0, &["branch", "feature/other"]).expect("create other branch");
        git_output(&repository.0, &["checkout", "-b", "feature/current"])
            .expect("checkout current branch");

        let branches = preview_branch_prefix(&path, "feature").expect("preview prefix");
        delete_branch_prefix(&path, "feature", &branches).expect("current branch is skipped");
        assert_eq!(
            preview_branch_prefix(&path, "feature").expect("preview remaining prefix"),
            vec!["feature/current"]
        );
    }

    #[test]
    fn reports_the_immediate_superproject_for_a_submodule() {
        let repository = test_repository();
        let submodule_source = test_repository();
        let source_path = submodule_source.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &source_path,
                "vendor/module",
            ],
        )
        .expect("add test submodule");

        let submodule_path = repository.0.join("vendor/module");
        let snapshot = read_repository(&submodule_path.to_string_lossy()).expect("read submodule");
        let expected_parent = display_path(&repository.0.canonicalize().expect("canonical parent"))
            .replace('\\', "/");
        let actual_parent = snapshot
            .superproject_path
            .expect("submodule should expose its superproject");
        assert!(
            !actual_parent.contains(r"\\?\"),
            "superproject path should be displayable: {actual_parent}"
        );

        assert_eq!(actual_parent.replace('\\', "/"), expected_parent);
    }

    #[test]
    fn strips_the_windows_extended_length_prefix() {
        assert_eq!(
            display_path(Path::new(r"\\?\E:\code\Branchline")),
            r"E:\code\Branchline"
        );
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\server\share\repo")),
            r"\\server\share\repo"
        );
        assert_eq!(
            display_path(Path::new(r"E:\code\Branchline")),
            r"E:\code\Branchline"
        );
    }

    #[test]
    fn supports_branch_compare_merge_queue_tags_and_stashes() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read current branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["tag", "v0.1.0"]).expect("create tag");
        git_output(&repository.0, &["branch", "feat/compare"]).expect("create feature branch");
        switch_repository_branch(&path, "feat/compare").expect("switch feature branch");
        fs::write(repository.0.join("README.md"), "first\nfeature\n").expect("write feature");
        git_output(&repository.0, &["add", "README.md"]).expect("add feature");
        git_output(&repository.0, &["commit", "-m", "功能提交"]).expect("commit feature");

        let comparison =
            compare_repository_refs(&path, &base_branch, "feat/compare").expect("compare branches");
        assert_eq!(comparison.ahead, 1);
        assert_eq!(comparison.behind, 0);
        assert_eq!(comparison.files.len(), 1);
        assert!(
            !parse_compare_diff(&path, &base_branch, "feat/compare", "README.md", true)
                .expect("compare diff")
                .is_empty()
        );
        let reverse_comparison =
            compare_repository_refs(&path, "feat/compare", &base_branch).expect("reverse compare");
        assert_eq!(reverse_comparison.files.len(), 1);
        assert!(
            !parse_compare_diff(&path, "feat/compare", &base_branch, "README.md", true)
                .expect("reverse compare diff")
                .is_empty()
        );

        switch_repository_branch(&path, &base_branch).expect("switch base branch");
        let queue = load_merge_queue(&path).expect("load merge queue");
        let candidate = queue
            .candidates
            .iter()
            .find(|candidate| candidate.branch == "feat/compare")
            .expect("feature candidate");
        assert_eq!(candidate.ahead, 1);
        assert!(!candidate.merged);

        fs::write(repository.0.join("README.md"), "first\nstashed\n").expect("write stash");
        fs::write(repository.0.join("untracked.txt"), "untracked\n")
            .expect("write untracked stash file");
        create_repository_stash(&path, "测试暂存节点", true).expect("create stash");
        let snapshot = read_repository(&path).expect("read stashes and tags");
        assert_eq!(snapshot.tags, vec!["v0.1.0"]);
        assert_eq!(snapshot.stashes.len(), 1);
        assert!(snapshot.stashes[0].message.contains("测试暂存节点"));
        let stash_commit = snapshot
            .commits
            .iter()
            .find(|commit| commit.status.as_deref() == Some("stash"))
            .expect("stash commit in graph");
        assert!(stash_commit
            .branches
            .iter()
            .any(|reference| reference == "refs/stash"));
        assert!(stash_commit.parents.len() >= 2);
        assert!(snapshot
            .commits
            .iter()
            .any(|commit| commit.full_hash == stash_commit.parents[0]));
        for helper_parent in stash_commit.parents.iter().skip(1) {
            assert!(!snapshot
                .commits
                .iter()
                .any(|commit| &commit.full_hash == helper_parent));
        }

        let reference = snapshot.stashes[0].reference.clone();
        assert_eq!(snapshot.stashes[0].hash, stash_commit.full_hash);
        let stash_files = load_stash_files(&path, &reference).expect("load stash files");
        assert!(stash_files.iter().any(|file| file.path == "README.md"));
        assert!(stash_files.iter().any(|file| file.path == "untracked.txt"));
        assert!(!load_stash_file_diff(&path, &reference, "README.md", true)
            .expect("load tracked stash diff")
            .is_empty());
        assert!(
            !load_stash_file_diff(&path, &reference, "untracked.txt", true)
                .expect("load untracked stash diff")
                .is_empty()
        );
        apply_repository_stash(&path, &reference, false).expect("apply stash");
        assert!(fs::read_to_string(repository.0.join("README.md"))
            .expect("read applied stash")
            .contains("stashed"));
        git_output(&repository.0, &["restore", "README.md"]).expect("restore file");
        drop_repository_stash(&path, &reference).expect("drop stash");
        assert!(read_repository(&path)
            .expect("read dropped stash")
            .stashes
            .is_empty());
    }

    #[test]
    fn loads_stash_without_untracked_parent() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();

        fs::write(repository.0.join("README.md"), "first\ntracked stash\n")
            .expect("write tracked stash change");
        create_repository_stash(&path, "仅跟踪文件", false).expect("create tracked-only stash");
        assert!(git_output(&repository.0, &["rev-parse", "--verify", "stash@{0}^3"]).is_err());

        let files = load_stash_files(&path, "stash@{0}").expect("load tracked-only stash files");
        assert!(files.iter().any(|file| file.path == "README.md"));
        assert!(!load_stash_file_diff(&path, "stash@{0}", "README.md", true)
            .expect("load tracked-only stash diff")
            .is_empty());
    }

    #[test]
    fn test_repositories_are_isolated_from_developer_git_config() {
        // 质量门禁：测试仓库必须只看到隔离夹具的配置，而不是开发机的用户级配置。
        // 本机实测的全局配置有 pull.rebase=true、merge.conflictstyle=diff3、
        // core.excludesfile=~/.gitignore_global、commit.template、core.autocrlf=input、
        // core.pager=delta + interactive.difffilter=delta、个人 user 身份……
        // 任一项泄漏进临时仓库，都会让同一批用例在不同机器上给出不同结论
        // （第一波各轨道「基线失败数」从 3 到 8 不等，部分正源于此）。
        // 断言分两层：先证明「读到的配置值」是夹具值，再证明「git 的实际行为」
        // 也确实是夹具语义（配置读对不等于行为对）。
        // 隔离是惰性初始化的（每个 git spawn 点前都会调用），单独跑本用例时它是进程里
        // 第一个碰 git 的线程，所以这里显式触发一次——不能依赖别的用例先跑过。
        isolate_test_git_environment();
        let global_fixture =
            std::env::var("GIT_CONFIG_GLOBAL").expect("isolation sets GIT_CONFIG_GLOBAL");
        let system_fixture =
            std::env::var("GIT_CONFIG_SYSTEM").expect("isolation sets GIT_CONFIG_SYSTEM");
        assert!(
            Path::new(&global_fixture).is_file(),
            "global 夹具文件必须真实存在"
        );
        assert!(
            Path::new(&system_fixture).is_file(),
            "system 夹具文件必须真实存在"
        );
        assert!(
            fs::read_to_string(&system_fixture)
                .expect("read system fixture")
                .trim()
                .is_empty(),
            "system 夹具必须是空文件（屏蔽 /etc/gitconfig）"
        );
        assert!(
            std::env::var("GIT_CONFIG_COUNT").is_err(),
            "GIT_CONFIG_COUNT 注入通道必须关闭，否则 -c 级配置会从宿主环境漏进来"
        );
        assert_eq!(
            std::env::var("GIT_TERMINAL_PROMPT").as_deref(),
            Ok("0"),
            "禁止任何 git 子进程向终端提问（凭据/编辑器）挂住并行用例"
        );

        let repository = test_repository();
        let config = |key: &str| -> Option<String> {
            git_output(&repository.0, &["config", "--get", key])
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| value.trim().to_string())
        };

        // 1) 关键配置逐项钉死。
        assert_eq!(config("pull.rebase").as_deref(), Some("false"));
        assert_eq!(
            config("merge.conflictstyle").as_deref(),
            Some(TEST_CONFLICT_STYLE)
        );
        assert_eq!(config("commit.gpgsign").as_deref(), Some("false"));
        assert_eq!(config("core.excludesfile").as_deref(), Some("/dev/null"));
        assert_eq!(config("core.autocrlf").as_deref(), Some("false"));
        assert_eq!(
            config("init.defaultBranch").as_deref(),
            Some(TEST_DEFAULT_BRANCH)
        );
        assert_eq!(config("user.name").as_deref(), Some(TEST_GIT_USER_NAME));
        assert_eq!(config("user.email").as_deref(), Some(TEST_GIT_USER_EMAIL));
        for leaked in [
            "commit.template",
            "core.pager",
            "interactive.difffilter",
            "credential.helper",
        ] {
            assert!(
                config(leaked).is_none(),
                "{leaked} 不应从开发机全局配置泄漏进测试仓库"
            );
        }

        // 2) 全局作用域的每一行配置都必须来自夹具文件（origin 即证据），
        //    而不是开发机的 ~/.gitconfig 或 ~/.config/git/config。
        let global_listing = git_output(
            &repository.0,
            &["config", "--list", "--global", "--show-origin"],
        )
        .expect("list global scope with origins");
        for line in global_listing.lines() {
            let (origin, _) = line
                .split_once('\t')
                .unwrap_or_else(|| panic!("配置行应带 origin：{line}"));
            let reported = origin.strip_prefix("file:").unwrap_or(origin);
            // 逐字比较会因为 macOS 的 /var -> /private/var 符号链接失真，
            // 这里只关心「origin 是不是那个夹具文件」，所以两边都解析后比较。
            assert_eq!(
                Path::new(reported).canonicalize().ok(),
                Some(
                    Path::new(&global_fixture)
                        .canonicalize()
                        .expect("fixture readable")
                ),
                "全局配置行应只来自夹具文件，实际 origin 异常：{line}"
            );
        }

        // 3) 行为级证据 a：新建仓库的默认分支由夹具决定，不随机器（无夹具时是 master）。
        let fresh = repository.scratch_dir("fresh-init");
        git_output(&fresh, &["init"]).expect("init fresh repository");
        assert_eq!(
            git_output(&fresh, &["symbolic-ref", "--short", "HEAD"])
                .expect("read fresh head")
                .trim(),
            TEST_DEFAULT_BRANCH
        );

        // 4) 行为级证据 b：提交身份来自配置而不是开发机个人身份。
        assert_eq!(
            git_output(&repository.0, &["log", "-1", "--format=%an <%ae>"])
                .expect("read author")
                .trim(),
            format!("{TEST_GIT_USER_NAME} <{TEST_GIT_USER_EMAIL}>")
        );

        // 5) 行为级证据 c：core.excludesfile=/dev/null 真的生效——
        //    macOS 开发机几乎都在全局 ignore 里写 .DS_Store，泄漏时它会凭空消失。
        fs::write(repository.0.join(".DS_Store"), "junk\n").expect("write ignored-name file");
        assert!(
            git_output(&repository.0, &["status", "--porcelain"])
                .expect("read status")
                .lines()
                .any(|line| line.trim_end().ends_with(".DS_Store")),
            "全局 ignore 泄漏会让未跟踪文件从状态里消失"
        );

        // 6) 行为级证据 d：冲突是两段式（无 diff3 的 ||||||| 基线段），
        //    这是冲突面板/解析类用例最容易被开发机配置打翻的一项。
        let (conflicted, _) = conflicted_repository();
        let markers =
            fs::read_to_string(conflicted.0.join("README.md")).expect("read conflicted file");
        assert!(
            markers.contains("<<<<<<<") && markers.contains("=======\n"),
            "应存在两段冲突标记：{markers}"
        );
        assert!(
            !markers.contains("|||||||"),
            "开发机 merge.conflictstyle=diff3 泄漏会改变标记结构，冲突解析类断言会整体漂移：{markers}"
        );
    }

    #[test]
    fn empty_cherry_pick_detection_uses_index_state_not_message_text() {
        // 回归护栏：空拣选判定只许看结构化状态（CHERRY_PICK_HEAD + 索引 + 冲突表），
        // 不许看 Git 的人话文案——文案随 locale 变化，本机是中文环境，基线的 2 个失败
        // 正是这么坏的。逐个状态钉住：无拣选进行中 / 停在空拣选 / skip 之后 / 产品函数收敛。
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        // 状态一：没有拣选在进行 —— 即便索引与 HEAD 完全一致也不能判成「空拣选」。
        assert!(!is_empty_cherry_pick_state(&repository.0));

        // 造一个可挑选的提交。
        git_output(&repository.0, &["switch", "-c", "feat/empty-detect"])
            .expect("create detect branch");
        fs::write(repository.0.join("detect.txt"), "detect\n").expect("write detect file");
        git_output(&repository.0, &["add", "detect.txt"]).expect("stage detect file");
        git_output(&repository.0, &["commit", "-m", "可挑选提交"]).expect("commit detect file");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read detect hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch back to base");

        // 状态二：重复挑选 → CHERRY_PICK_HEAD 在、无未合并路径、索引==HEAD。
        // 先用原始 CLI 复现「停在空拣选状态」的现场（实测：退出码 1、
        // CHERRY_PICK_HEAD 存在、git diff --cached --quiet 通过），
        // 因为产品函数在该现场会自行收敛，直接调它是看不到中间态的。
        cherry_pick_repository_commit(&path, &cherry_hash).expect("first pick should apply");
        git_output(&repository.0, &["cherry-pick", &cherry_hash])
            .expect_err("an already applied pick must fail with an empty commit");
        assert!(
            is_empty_cherry_pick_state(&repository.0),
            "空拣选状态必须由结构信号识别（CHERRY_PICK_HEAD + 索引 + 冲突表），而不是错误文案"
        );
        git_output(&repository.0, &["cherry-pick", "--skip"]).expect("clear the empty state");
        assert!(!is_empty_cherry_pick_state(&repository.0));

        // 同一现场交给产品函数：必须收敛成 no-op 并清空操作状态，
        // 而不是把 Git 的人话（本机是中文）当作失败抛给用户。
        cherry_pick_repository_commit(&path, &cherry_hash)
            .expect("duplicate pick must resolve as an empty no-op");
        assert!(
            read_repository(&path)
                .expect("read after duplicate pick")
                .operation
                .is_none(),
            "空拣选收敛后不应残留操作状态"
        );
    }

    #[test]
    fn conflicted_cherry_pick_is_not_mistaken_for_an_empty_pick() {
        // 异常分支护栏：真冲突时 CHERRY_PICK_HEAD 也在，但存在未合并路径，
        // 绝不能被判成「空拣选」而被 --skip 悄悄吃掉用户的冲突。
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", "-c", "feat/pick-conflict"])
            .expect("create pick conflict branch");
        fs::write(repository.0.join("README.md"), "feature\n").expect("write feature version");
        git_output(&repository.0, &["commit", "-am", "功能侧冲突"]).expect("commit feature side");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read conflict hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch back to base");
        fs::write(repository.0.join("README.md"), "main\n").expect("write main version");
        git_output(&repository.0, &["commit", "-am", "主线侧冲突"]).expect("commit main side");

        let error = cherry_pick_repository_commit(&path, &cherry_hash)
            .expect_err("conflicting pick must surface the conflict");
        assert!(
            !unresolved_paths(&repository.0).is_empty(),
            "冲突必须保留给用户处理：{error}"
        );
        assert!(
            git_internal_path(&repository.0, "CHERRY_PICK_HEAD").is_file(),
            "冲突中的拣选状态应仍在进行：{error}"
        );
        assert!(
            !is_empty_cherry_pick_state(&repository.0),
            "有未合并路径时不得判为空拣选（否则 --skip 会吞掉冲突）"
        );
        abort_repository_operation(&path).expect("abort the conflicted pick");
        assert!(!is_empty_cherry_pick_state(&repository.0));
    }

    #[test]
    fn manages_repository_worktree_lifecycle() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let worktree_path = repository.0.with_extension("linked-worktree");
        let worktree = worktree_path.to_string_lossy().to_string();

        create_repository_worktree(&path, &worktree, "feat/linked", true)
            .expect("create linked worktree");
        assert!(parse_worktrees(&repository.0)
            .iter()
            .any(|item| normalized_path_key(Path::new(&item.path))
                == normalized_path_key(&worktree_path)
                && item.branch.as_deref() == Some("feat/linked")));

        set_repository_worktree_lock(&path, &worktree, true).expect("lock linked worktree");
        assert!(parse_worktrees(&repository.0)
            .iter()
            .find(|item| normalized_path_key(Path::new(&item.path))
                == normalized_path_key(&worktree_path))
            .and_then(|item| item.locked.as_ref())
            .is_some());
        set_repository_worktree_lock(&path, &worktree, false).expect("unlock linked worktree");
        assert!(remove_repository_worktree(&path, &path).is_err());

        remove_repository_worktree(&path, &worktree).expect("remove linked worktree");
        prune_repository_worktrees(&path).expect("prune linked worktrees");
        assert!(!worktree_path.exists());
    }

    #[test]
    fn manages_repository_submodule_lifecycle() {
        let repository = test_repository();
        let submodule_source = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let source_path = submodule_source.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &source_path,
                "vendor/module",
            ],
        )
        .expect("add lifecycle submodule");
        git_output(&repository.0, &["commit", "-am", "添加生命周期 Submodule"])
            .expect("commit lifecycle submodule");
        git_output(&repository.0, &["config", "protocol.file.allow", "always"])
            .expect("allow local submodule update");

        deinitialize_repository_submodule(&path, "vendor/module").expect("deinitialize submodule");
        assert_eq!(parse_submodules(&repository.0)[0].status, "uninitialized");
        initialize_repository_submodule(&path, "vendor/module").expect("initialize submodule");
        update_repository_submodule(&path, Some("vendor/module")).expect("update submodule");
        assert_eq!(parse_submodules(&repository.0)[0].status, "ok");
        sync_repository_submodules(&path).expect("sync submodules");
        assert!(initialize_repository_submodule(&path, "vendor/missing").is_err());
    }

    #[test]
    fn supports_scoped_stashes() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();

        fs::write(repository.0.join("staged.txt"), "staged\n").expect("write staged file");
        git_output(&repository.0, &["add", "staged.txt"]).expect("stage file");
        fs::write(repository.0.join("unstaged.txt"), "unstaged\n").expect("write unstaged file");
        create_scoped_repository_stash(&path, "staged", "仅已暂存").expect("stash staged");
        let snapshot = read_repository(&path).expect("read staged stash result");
        assert!(!snapshot.files.iter().any(|file| file.path == "staged.txt"));
        assert!(snapshot
            .files
            .iter()
            .any(|file| file.path == "unstaged.txt" && file.unstaged));

        fs::write(repository.0.join("index.txt"), "index\n").expect("write index file");
        git_output(&repository.0, &["add", "index.txt"]).expect("stage index file");
        create_scoped_repository_stash(&path, "unstaged", "仅未暂存").expect("stash unstaged");
        let snapshot = read_repository(&path).expect("read unstaged stash result");
        assert!(snapshot
            .files
            .iter()
            .any(|file| file.path == "index.txt" && file.staged));
        assert!(!snapshot
            .files
            .iter()
            .any(|file| file.path == "unstaged.txt"));
        assert_eq!(snapshot.stashes.len(), 2);
    }

    #[test]
    fn supports_commit_and_branch_context_actions() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        create_repository_branch(&path, "feat/created").expect("create branch from context menu");
        assert!(parse_local_branches(&repository.0)
            .iter()
            .any(|branch| branch == "feat/created"));
        assert!(create_repository_branch(&path, "feat/created").is_err());
        delete_repository_branch(&path, "feat/created").expect("delete created branch");

        git_output(&repository.0, &["switch", "-c", "feat/cherry"]).expect("create cherry branch");
        fs::write(repository.0.join("cherry.txt"), "cherry\n").expect("write cherry file");
        git_output(&repository.0, &["add", "cherry.txt"]).expect("add cherry file");
        git_output(&repository.0, &["commit", "-m", "待挑选提交"]).expect("commit cherry file");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read cherry hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        cherry_pick_repository_commit(&path, &cherry_hash).expect("cherry-pick commit");
        assert!(repository.0.join("cherry.txt").exists());

        git_output(&repository.0, &["switch", "-c", "feat/merge"]).expect("create merge branch");
        fs::write(repository.0.join("merge.txt"), "merge\n").expect("write merge file");
        git_output(&repository.0, &["add", "merge.txt"]).expect("add merge file");
        git_output(&repository.0, &["commit", "-m", "待合并提交"]).expect("commit merge file");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch again");
        merge_repository_reference(&path, "feat/merge").expect("merge branch");
        assert!(repository.0.join("merge.txt").exists());

        let current_head = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read current head")
            .trim()
            .to_string();
        create_repository_tag(&path, "context-actions", &current_head).expect("create commit tag");
        assert!(parse_tags(&repository.0)
            .iter()
            .any(|tag| tag == "context-actions"));
        assert!(create_repository_tag(&path, "context-actions", &current_head).is_err());
        rebase_repository_onto(&path, &current_head).expect("rebase onto selected commit");

        fs::write(repository.0.join("reset.txt"), "reset\n").expect("write reset file");
        git_output(&repository.0, &["add", "reset.txt"]).expect("add reset file");
        git_output(&repository.0, &["commit", "-m", "待回退提交"]).expect("commit reset file");
        reset_repository_to_commit(&path, &current_head).expect("hard reset to selected commit");
        assert!(!repository.0.join("reset.txt").exists());
        assert!(!git_output(&repository.0, &["status", "--porcelain"])
            .expect("read reset status")
            .contains("reset.txt"));
        git_output(&repository.0, &["reset", "--hard", "HEAD"]).expect("clean reset result");
        let _ = fs::remove_file(repository.0.join("reset.txt"));

        delete_repository_branch(&path, "feat/merge").expect("delete merged branch");
        assert!(!parse_local_branches(&repository.0)
            .iter()
            .any(|branch| branch == "feat/merge"));
        assert!(delete_repository_branch(&path, &base_branch).is_err());
    }

    #[test]
    fn cherry_picks_merge_commit_with_selected_mainline() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let base = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read base commit")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/merge-pick", &base])
            .expect("create merge feature branch");
        fs::write(repository.0.join("merge-pick.txt"), "from feature\n")
            .expect("write merge feature file");
        git_output(&repository.0, &["add", "merge-pick.txt"]).expect("stage merge feature file");
        git_output(&repository.0, &["commit", "-m", "merge feature change"])
            .expect("commit merge feature change");

        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("base-only.txt"), "from base\n").expect("write base-only file");
        git_output(&repository.0, &["add", "base-only.txt"]).expect("stage base-only file");
        git_output(&repository.0, &["commit", "-m", "base-only change"])
            .expect("commit base-only change");
        let first_parent = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read first merge parent")
            .trim()
            .to_string();
        git_output(
            &repository.0,
            &[
                "merge",
                "--no-ff",
                "feat/merge-pick",
                "-m",
                "create merge commit",
            ],
        )
        .expect("create merge commit");
        let merge_commit = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read merge commit")
            .trim()
            .to_string();
        let parents = git_output(
            &repository.0,
            &["rev-list", "--parents", "-n", "1", &merge_commit],
        )
        .expect("read merge parents")
        .split_whitespace()
        .count();
        assert_eq!(parents, 3);

        git_output(
            &repository.0,
            &["branch", "cherry-pick-merge-target", &first_parent],
        )
        .expect("create cherry-pick target branch");
        git_output(&repository.0, &["switch", "cherry-pick-merge-target"])
            .expect("switch cherry-pick target branch");
        assert!(cherry_pick_repository_commit(&path, &merge_commit).is_err());
        cherry_pick_repository_commit_with_mainline(&path, &merge_commit, Some(1))
            .expect("cherry-pick merge commit with first mainline");
        assert_eq!(
            fs::read_to_string(repository.0.join("merge-pick.txt"))
                .expect("read cherry-picked merge file")
                .replace("\r\n", "\n"),
            "from feature\n"
        );
        assert!(
            cherry_pick_repository_commit_with_mainline(&path, &merge_commit, Some(3)).is_err()
        );
    }

    #[test]
    fn cherry_pick_preserves_unrelated_worktree_changes() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/cherry-dirty"])
            .expect("create cherry feature branch");
        fs::write(repository.0.join("cherry.txt"), "cherry\n").expect("write cherry file");
        git_output(&repository.0, &["add", "cherry.txt"]).expect("stage cherry file");
        git_output(&repository.0, &["commit", "-m", "待挑选的独立修改"])
            .expect("commit cherry file");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read cherry hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");

        fs::write(repository.0.join("local.txt"), "local\n").expect("write local change");
        cherry_pick_repository_commit(&path, &cherry_hash)
            .expect("cherry-pick with unrelated local change");
        assert_eq!(
            fs::read_to_string(repository.0.join("local.txt"))
                .expect("read local change")
                .replace("\r\n", "\n"),
            "local\n"
        );
        assert!(repository.0.join("cherry.txt").exists());

        // Picking the same commit again creates Git's empty cherry-pick state;
        // the command should resolve it as a no-op instead of leaving the user
        // in an operation that has nothing to edit.
        cherry_pick_repository_commit(&path, &cherry_hash)
            .expect("empty cherry-pick should be skipped");
        assert!(read_repository(&path)
            .expect("read after empty cherry-pick")
            .operation
            .is_none());
    }

    #[test]
    fn continues_empty_cherry_pick_by_skipping_it() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", "-c", "feat/empty-continue"])
            .expect("create empty continue branch");
        fs::write(repository.0.join("empty.txt"), "empty\n").expect("write empty test file");
        git_output(&repository.0, &["add", "empty.txt"]).expect("stage empty test file");
        git_output(&repository.0, &["commit", "-m", "empty continue source"])
            .expect("commit empty continue source");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read empty continue hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch empty continue base");
        cherry_pick_repository_commit(&path, &cherry_hash).expect("initial empty continue pick");
        git_output(&repository.0, &["cherry-pick", &cherry_hash])
            .expect_err("second pick should be empty");
        assert_eq!(
            read_repository(&path)
                .expect("read empty operation")
                .operation
                .as_ref()
                .map(|operation| operation.kind.as_str()),
            Some("cherry-pick")
        );
        continue_repository_operation(&path).expect("continue should skip empty cherry-pick");
        assert!(read_repository(&path)
            .expect("read completed empty operation")
            .operation
            .is_none());
    }

    #[test]
    fn cherry_pick_conflict_exposes_cherry_pick_operation() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/cherry-conflict"])
            .expect("create cherry conflict branch");
        fs::write(repository.0.join("README.md"), "feature version\n")
            .expect("write feature version");
        git_output(&repository.0, &["commit", "-am", "feature conflict"])
            .expect("commit feature conflict");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read conflict cherry hash")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("README.md"), "main version\n").expect("write main version");
        git_output(&repository.0, &["commit", "-am", "main conflict"])
            .expect("commit main conflict");

        cherry_pick_repository_commit(&path, &cherry_hash)
            .expect_err("cherry-pick should conflict");
        let snapshot = read_repository(&path).expect("read cherry-pick conflict state");
        assert!(snapshot.files.iter().any(|file| file.path == "README.md"));
        let operation = snapshot.operation.expect("cherry-pick operation");
        assert_eq!(operation.kind, "cherry-pick");
        assert_eq!(operation.conflicts, vec!["README.md"]);
        abort_repository_operation(&path).expect("abort cherry-pick conflict");
    }

    #[test]
    fn cherry_pick_automatically_keeps_current_gitlink_on_conflict() {
        let repository = test_repository();
        let submodule = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let initial = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read initial submodule commit")
            .trim()
            .to_string();
        let submodule_path = submodule.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &submodule_path,
                "apps/planning",
            ],
        )
        .expect("add submodule");
        let checkout = repository.0.join("apps/planning");
        git_output(&checkout, &["checkout", &initial]).expect("checkout initial submodule commit");
        git_output(&repository.0, &["add", ".gitmodules", "apps/planning"])
            .expect("stage initial submodule");
        git_output(&repository.0, &["commit", "-m", "add planning submodule"])
            .expect("commit initial submodule");

        git_output(&repository.0, &["switch", "-c", "feat/planning-pick"])
            .expect("create cherry-pick source branch");
        fs::write(submodule.0.join("feature.txt"), "feature\n")
            .expect("write feature submodule change");
        git_output(&submodule.0, &["add", "feature.txt"]).expect("stage feature submodule change");
        git_output(&submodule.0, &["commit", "-m", "feature planning"])
            .expect("commit feature submodule change");
        let feature_pointer = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read feature submodule commit")
            .trim()
            .to_string();
        git_output(&checkout, &["fetch", "origin"]).expect("fetch feature submodule commit");
        git_output(&checkout, &["checkout", &feature_pointer]).expect("checkout feature pointer");
        git_output(&repository.0, &["add", "apps/planning"]).expect("stage feature pointer");
        git_output(&repository.0, &["commit", "-m", "update feature planning"])
            .expect("commit feature pointer");
        let cherry_hash = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read cherry-pick commit")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", &base_branch]).expect("switch current branch");
        git_output(
            &submodule.0,
            &["switch", "-c", "current-planning", &initial],
        )
        .expect("create divergent current submodule branch");
        fs::write(submodule.0.join("current.txt"), "current\n")
            .expect("write current submodule change");
        git_output(&submodule.0, &["add", "current.txt"]).expect("stage current submodule change");
        git_output(&submodule.0, &["commit", "-m", "current planning"])
            .expect("commit current submodule change");
        let current_pointer = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read current submodule commit")
            .trim()
            .to_string();
        git_output(&checkout, &["fetch", "origin"]).expect("fetch current submodule commit");
        git_output(&checkout, &["checkout", &current_pointer]).expect("checkout current pointer");
        git_output(&repository.0, &["add", "apps/planning"]).expect("stage current pointer");
        git_output(&repository.0, &["commit", "-m", "update current planning"])
            .expect("commit current pointer");

        cherry_pick_repository_commit(&path, &cherry_hash)
            .expect_err("cherry-pick should conflict");

        assert!(!unresolved_paths(&repository.0)
            .iter()
            .any(|conflict| conflict == "apps/planning"));
        let stage = git_output(
            &repository.0,
            &["ls-files", "--stage", "--", "apps/planning"],
        )
        .expect("read staged current pointer");
        assert_eq!(
            stage.trim(),
            format!("160000 {current_pointer} 0\tapps/planning")
        );
    }

    #[test]
    fn merge_preserves_unrelated_worktree_changes() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/unrelated-merge"])
            .expect("create merge branch");
        fs::write(repository.0.join("merged.txt"), "merged\n").expect("write merged file");
        git_output(&repository.0, &["add", "merged.txt"]).expect("add merged file");
        git_output(&repository.0, &["commit", "-m", "新增合并文件"]).expect("commit merged file");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");

        fs::write(repository.0.join("README.md"), "local change\n")
            .expect("write unrelated local change");
        merge_repository_reference(&path, "feat/unrelated-merge")
            .expect("merge with unrelated local change");

        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read local change"),
            "local change\n"
        );
        assert!(repository.0.join("merged.txt").exists());
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read status")
            .contains("README.md"));
    }

    #[test]
    fn merge_automatically_stages_gitlink_conflicts_with_current_reference() {
        let repository = test_repository();
        let submodule = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let initial_gitlink = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read initial gitlink")
            .trim()
            .to_string();

        git_output(&submodule.0, &["switch", "-c", "left"]).expect("create left source branch");
        fs::write(submodule.0.join("left.txt"), "left\n").expect("write left source change");
        git_output(&submodule.0, &["add", "left.txt"]).expect("stage left source change");
        git_output(&submodule.0, &["commit", "-m", "left source commit"])
            .expect("commit left source change");
        let left_gitlink = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read left gitlink")
            .trim()
            .to_string();

        git_output(&submodule.0, &["switch", "-c", "right", &initial_gitlink])
            .expect("create right source branch");
        fs::write(submodule.0.join("right.txt"), "right\n").expect("write right source change");
        git_output(&submodule.0, &["add", "right.txt"]).expect("stage right source change");
        git_output(&submodule.0, &["commit", "-m", "right source commit"])
            .expect("commit right source change");
        let right_gitlink = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read right gitlink")
            .trim()
            .to_string();

        let submodule_path = submodule.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &submodule_path,
                "vendor/module",
            ],
        )
        .expect("add test submodule");
        let checkout = repository.0.join("vendor/module");
        git_output(&checkout, &["checkout", &initial_gitlink]).expect("checkout initial gitlink");
        git_output(&repository.0, &["add", ".gitmodules", "vendor/module"])
            .expect("stage initial submodule");
        git_output(&repository.0, &["commit", "-m", "添加 Submodule 引用"])
            .expect("commit initial gitlink");

        git_output(&repository.0, &["switch", "-c", "feat/gitlink"])
            .expect("create feature branch");
        git_output(&checkout, &["checkout", &left_gitlink]).expect("checkout feature gitlink");
        git_output(&repository.0, &["add", "vendor/module"]).expect("stage feature gitlink");
        git_output(&repository.0, &["commit", "-m", "更新 feature Gitlink"])
            .expect("commit feature gitlink");

        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        git_output(&checkout, &["checkout", &right_gitlink]).expect("checkout current gitlink");
        git_output(&repository.0, &["add", "vendor/module"]).expect("stage current gitlink");
        git_output(&repository.0, &["commit", "-m", "更新 current Gitlink"])
            .expect("commit current gitlink");

        merge_repository_reference(&path, "feat/gitlink")
            .expect("gitlink-only merge should complete automatically");

        let snapshot = read_repository(&path).expect("read completed gitlink merge");
        assert!(
            snapshot.operation.is_none(),
            "merge operation should be complete"
        );
        let parents = git_output(&repository.0, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .expect("read merge parents");
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "HEAD must be a merge commit"
        );

        assert!(
            unresolved_paths(&repository.0)
                .iter()
                .all(|conflict| conflict != "vendor/module"),
            "gitlink conflict should be staged automatically"
        );
        let stage = git_output(
            &repository.0,
            &["ls-files", "--stage", "--", "vendor/module"],
        )
        .expect("read staged gitlink");
        assert_eq!(
            stage.trim(),
            format!("160000 {right_gitlink} 0\tvendor/module"),
            "current branch gitlink must remain staged"
        );
    }

    #[test]
    fn pulls_current_and_background_branches_with_fast_forward_only() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let remote = TestRepository::standalone(repository.scratch_dir("remote"));
        git_output(&remote.0, &["init", "--bare"]).expect("init bare remote");
        let remote_path = remote.0.to_string_lossy().to_string();
        git_output(&repository.0, &["remote", "add", "origin", &remote_path]).expect("add origin");
        // 钉住拉取策略为仅快进，保证本用例语义不受开发机全局 git 配置影响。
        git_output(&repository.0, &["config", "pull.rebase", "false"])
            .expect("pin pull strategy to ff-only");
        git_output(&repository.0, &["config", "pull.ff", "only"])
            .expect("pin pull fast-forward to only");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");
        assert!(read_repository(&path)
            .expect("read remote branches")
            .remote_branches
            .iter()
            .any(|branch| branch == &format!("origin/{base_branch}")));
        fs::write(repository.0.join("pushed.txt"), "pushed\n").expect("write pushed file");
        git_output(&repository.0, &["add", "pushed.txt"]).expect("add pushed file");
        git_output(&repository.0, &["commit", "-m", "推送测试"]).expect("commit pushed file");
        push_repository(&path).expect("push current branch");
        let local_head =
            git_output(&repository.0, &["rev-parse", "HEAD"]).expect("read local pushed head");
        let remote_head =
            git_output(&remote.0, &["rev-parse", &base_branch]).expect("read remote pushed head");
        assert_eq!(local_head.trim(), remote_head.trim());

        let peer = TestRepository::standalone(repository.scratch_dir("peer"));
        let peer_path = peer.0.to_string_lossy().to_string();
        git_output(&std::env::temp_dir(), &["clone", &remote_path, &peer_path])
            .expect("clone peer");
        git_output(&peer.0, &["config", "user.name", "Branchline Peer"]).expect("peer user name");
        git_output(&peer.0, &["config", "user.email", "peer@example.com"])
            .expect("peer user email");
        fs::write(peer.0.join("README.md"), "first\nremote\n").expect("write remote update");
        git_output(&peer.0, &["add", "README.md"]).expect("add remote update");
        git_output(&peer.0, &["commit", "-m", "远程更新"]).expect("commit remote update");
        git_output(&peer.0, &["push"]).expect("push remote update");

        fs::write(repository.0.join("README.md"), "first\nlocal\n")
            .expect("write overlapping local update");
        fetch_repository(&path).expect("fetch incoming file state");
        let incoming_snapshot = read_repository(&path).expect("read incoming file state");
        assert!(incoming_snapshot
            .files
            .iter()
            .any(|file| file.path == "README.md" && file.incoming));
        git_output(&repository.0, &["restore", "README.md"])
            .expect("restore incoming marker fixture");
        fs::write(repository.0.join("pushed.txt"), "pushed\nlocal staged\n")
            .expect("write staged local update");
        git_output(&repository.0, &["add", "pushed.txt"]).expect("stage local update");
        fs::write(repository.0.join("pull-draft.txt"), "untracked draft\n")
            .expect("write untracked local update");
        let stash_count = parse_stashes(&repository.0).len();
        pull_repository_branch(&path, &base_branch).expect("pull current branch");
        assert!(fs::read_to_string(repository.0.join("README.md"))
            .expect("read pulled file")
            .contains("remote"));
        let restored_status = git_output(&repository.0, &["status", "--porcelain"])
            .expect("read restored auto stash status");
        assert!(restored_status.lines().any(|line| line == "M  pushed.txt"));
        assert!(restored_status
            .lines()
            .any(|line| line == "?? pull-draft.txt"));
        assert_eq!(parse_stashes(&repository.0).len(), stash_count);
        git_output(&repository.0, &["reset", "--hard", "HEAD"])
            .expect("clean staged auto stash fixture");
        fs::remove_file(repository.0.join("pull-draft.txt"))
            .expect("clean untracked auto stash fixture");

        fs::write(peer.0.join("README.md"), "first\nremote\nremote second\n")
            .expect("write second remote update");
        git_output(&peer.0, &["add", "README.md"]).expect("add second remote update");
        git_output(&peer.0, &["commit", "-m", "远程追加更新"])
            .expect("commit second remote update");
        git_output(&peer.0, &["push"]).expect("push second remote update");
        fs::write(
            repository.0.join("README.md"),
            "local first\nfirst\nremote\n",
        )
        .expect("write cleanly mergeable local overlap");
        git_output(&repository.0, &["add", "README.md"])
            .expect("stage cleanly mergeable local overlap");
        pull_repository_branch(&path, &base_branch).expect("pull with automatic stash");
        let merged_content = fs::read_to_string(repository.0.join("README.md"))
            .expect("read automatically restored overlap");
        assert!(merged_content.contains("local first"));
        assert!(merged_content.contains("remote second"));
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read automatically restored staged overlap")
            .lines()
            .any(|line| line == "M  README.md"));
        assert_eq!(parse_stashes(&repository.0).len(), stash_count);
        git_output(&repository.0, &["reset", "--hard", "HEAD"])
            .expect("clean overlapping auto stash fixture");

        git_output(&repository.0, &["switch", "-c", "feat/pull"]).expect("create pull branch");
        fs::write(repository.0.join("branch.txt"), "local\n").expect("write branch file");
        git_output(&repository.0, &["add", "branch.txt"]).expect("add branch file");
        git_output(&repository.0, &["commit", "-m", "分支初始提交"]).expect("commit branch file");
        git_output(&repository.0, &["push", "-u", "origin", "feat/pull"])
            .expect("push pull branch");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");

        git_output(&peer.0, &["fetch", "origin"]).expect("peer fetch branch");
        git_output(&peer.0, &["switch", "--track", "origin/feat/pull"])
            .expect("peer switch pull branch");
        fs::write(peer.0.join("branch.txt"), "local\nremote\n").expect("write branch update");
        git_output(&peer.0, &["add", "branch.txt"]).expect("add branch update");
        git_output(&peer.0, &["commit", "-m", "分支远程更新"]).expect("commit branch update");
        git_output(&peer.0, &["push"]).expect("push branch update");

        pull_repository_branch(&path, "feat/pull").expect("pull background branch");
        let local_hash =
            git_output(&repository.0, &["rev-parse", "feat/pull"]).expect("read local branch hash");
        let remote_hash = git_output(&repository.0, &["rev-parse", "origin/feat/pull"])
            .expect("read remote branch hash");
        assert_eq!(local_hash.trim(), remote_hash.trim());
        assert_eq!(
            git_output(&repository.0, &["branch", "--show-current"])
                .expect("read branch after background pull")
                .trim(),
            base_branch
        );

        git_output(&peer.0, &["switch", &base_branch]).expect("switch peer to base branch");
        fs::write(peer.0.join("README.md"), "first\nremote conflict\n")
            .expect("write conflicting remote update");
        git_output(&peer.0, &["add", "README.md"]).expect("add conflicting remote update");
        git_output(&peer.0, &["commit", "-m", "远程冲突更新"])
            .expect("commit conflicting remote update");
        git_output(&peer.0, &["push"]).expect("push conflicting remote update");
        fs::write(repository.0.join("README.md"), "first\nlocal conflict\n")
            .expect("write conflicting local update");
        let error = pull_repository_branch(&path, &base_branch)
            .expect_err("auto stash restore should report conflict");
        assert!(error.contains("拉取已完成"));
        assert!(error.contains("自动 Stash 已保留"));
        assert_eq!(parse_stashes(&repository.0).len(), stash_count + 1);
        assert!(git_output(&repository.0, &["status", "--porcelain"])
            .expect("read auto stash conflict status")
            .contains("README.md"));
    }

    #[test]
    fn filters_gitlinks_from_stash_paths() {
        let repository = test_repository();
        let submodule_source = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let source_path = submodule_source.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &source_path,
                "vendor/module",
            ],
        )
        .expect("add test submodule");
        git_output(&repository.0, &["add", ".gitmodules", "vendor/module"])
            .expect("stage test submodule");
        git_output(&repository.0, &["commit", "-m", "添加 Gitlink"]).expect("commit gitlink entry");

        let submodule = repository.0.join("vendor/module");
        git_output(&submodule, &["config", "user.name", "Branchline Submodule"])
            .expect("configure submodule user name");
        git_output(
            &submodule,
            &["config", "user.email", "submodule@example.com"],
        )
        .expect("configure submodule user email");
        fs::write(submodule.join("submodule.txt"), "gitlink change\n")
            .expect("write submodule change");
        git_output(&submodule, &["add", "submodule.txt"]).expect("stage submodule change");
        git_output(&submodule, &["commit", "-m", "更新 Submodule"])
            .expect("commit submodule change");
        git_output(&repository.0, &["add", "vendor/module"]).expect("stage changed gitlink");
        fs::write(repository.0.join("README.md"), "first\nlocal change\n")
            .expect("write stashable file");

        let paths = stashable_changed_paths(&repository.0);
        assert!(paths.iter().any(|path| path == "README.md"));
        assert!(!paths.iter().any(|path| path == "vendor/module"));
        create_repository_stash(&path, "过滤 Gitlink", true).expect("create filtered stash");
        let status = git_output(&repository.0, &["status", "--porcelain"])
            .expect("read filtered stash status");
        assert!(status.contains("vendor/module"));
        assert!(!status.contains("README.md"));
        let stash_files = load_stash_files(&path, "stash@{0}").expect("read filtered stash files");
        assert!(stash_files.iter().any(|file| file.path == "README.md"));
        assert!(!stash_files.iter().any(|file| file.path == "vendor/module"));
    }

    #[test]
    fn preserves_merge_parents_and_branch_decorations_for_graph_layout() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/graph"]).expect("create feature branch");
        fs::write(repository.0.join("feature.txt"), "feature\n").expect("write feature file");
        git_output(&repository.0, &["add", "feature.txt"]).expect("add feature file");
        git_output(&repository.0, &["commit", "-m", "功能分支提交"])
            .expect("commit feature branch");

        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("main.txt"), "main\n").expect("write main file");
        git_output(&repository.0, &["add", "main.txt"]).expect("add main file");
        git_output(&repository.0, &["commit", "-m", "主线提交"]).expect("commit main branch");
        git_output(
            &repository.0,
            &["merge", "--no-ff", "feat/graph", "-m", "合并功能分支"],
        )
        .expect("create merge commit");

        let snapshot = read_repository(&path).expect("read merge graph");
        let merge = snapshot
            .commits
            .iter()
            .find(|commit| commit.title == "合并功能分支")
            .expect("merge commit");
        assert_eq!(merge.parents.len(), 2);
        assert_eq!(merge.status.as_deref(), Some("merge"));
        assert!(merge.branches.iter().any(|branch| branch == &base_branch));

        let feature = snapshot
            .commits
            .iter()
            .find(|commit| commit.title == "功能分支提交")
            .expect("feature commit");
        assert!(feature.branches.iter().any(|branch| branch == "feat/graph"));
        assert_ne!(feature.lane, merge.lane);
    }

    #[test]
    fn supports_conflict_resolution_and_stepwise_rebase() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        git_output(&repository.0, &["switch", "-c", "feat/conflict"])
            .expect("create conflict branch");
        fs::write(repository.0.join("README.md"), "feature version\n")
            .expect("write feature version");
        git_output(&repository.0, &["add", "README.md"]).expect("add feature version");
        git_output(&repository.0, &["commit", "-m", "功能冲突提交"])
            .expect("commit feature version");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("README.md"), "main version\n").expect("write main version");
        git_output(&repository.0, &["add", "README.md"]).expect("add main version");
        git_output(&repository.0, &["commit", "-m", "主线冲突提交"]).expect("commit main version");

        merge_repository_reference(&path, "feat/conflict").expect_err("merge should conflict");
        let snapshot = read_repository(&path).expect("read merge conflict state");
        let operation = snapshot.operation.expect("merge operation");
        assert_eq!(operation.kind, "merge");
        assert_eq!(operation.conflicts, vec!["README.md"]);
        let conflict = load_conflict_file(&path, "README.md").expect("load conflict content");
        assert!(conflict
            .base
            .as_deref()
            .is_some_and(|value| value.contains("first")));
        assert!(conflict
            .current
            .as_deref()
            .is_some_and(|value| value.contains("main version")));
        assert!(conflict
            .incoming
            .as_deref()
            .is_some_and(|value| value.contains("feature version")));
        let resolved = resolve_conflict_block(&path, "README.md", 0, "current")
            .expect("choose current merge conflict block");
        assert_eq!(resolved.replace("\r\n", "\n"), "main version\n");
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md"))
                .expect("read resolved merge file")
                .replace("\r\n", "\n"),
            "main version\n"
        );
        assert!(read_repository(&path)
            .expect("read unresolved but edited merge file")
            .operation
            .is_some());
        stage_files(&path, &["README.md".into()], false).expect("stage resolved merge file");
        continue_repository_operation(&path).expect("continue merge");
        assert!(read_repository(&path)
            .expect("read completed merge")
            .operation
            .is_none());

        git_output(&repository.0, &["switch", "-c", "feat/rebase"]).expect("create rebase branch");
        fs::write(repository.0.join("route.txt"), "topic\n").expect("write topic route");
        git_output(&repository.0, &["add", "route.txt"]).expect("add topic route");
        git_output(&repository.0, &["commit", "-m", "待变基提交"]).expect("commit topic route");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base for rebase");
        fs::write(repository.0.join("route.txt"), "base\n").expect("write base route");
        git_output(&repository.0, &["add", "route.txt"]).expect("add base route");
        git_output(&repository.0, &["commit", "-m", "变基目标提交"]).expect("commit base route");
        git_output(&repository.0, &["switch", "feat/rebase"]).expect("switch rebase branch");

        let preview = preview_repository_rebase(&path, &base_branch).expect("preview rebase");
        assert_eq!(preview.branch, "feat/rebase");
        assert_eq!(preview.steps.len(), 1);
        assert_eq!(preview.steps[0].title, "待变基提交");
        rebase_repository_onto(&path, &base_branch).expect_err("rebase should conflict");
        let snapshot = read_repository(&path).expect("read rebase conflict state");
        let operation = snapshot.operation.expect("rebase operation");
        assert_eq!(operation.kind, "rebase");
        assert_eq!(operation.current_step, 1);
        assert_eq!(operation.total_steps, 1);
        assert_eq!(operation.steps.len(), 1);
        assert_eq!(operation.steps[0].status, "current");
        let conflict = load_conflict_file(&path, "route.txt").expect("load rebase conflict");
        assert_eq!(conflict.current_label, "变基目标（当前）");
        assert!(conflict
            .incoming
            .as_deref()
            .is_some_and(|value| value.contains("topic")));
        resolve_conflict_file(&path, "route.txt", "incoming", None)
            .expect("choose replayed commit");
        stage_files(&path, &["route.txt".into()], false).expect("stage resolved rebase file");
        continue_repository_operation(&path).expect("continue rebase");
        assert!(read_repository(&path)
            .expect("read completed rebase")
            .operation
            .is_none());
    }

    fn conflicted_repository() -> (TestRepository, String) {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["switch", "-c", "feat/conflict"])
            .expect("create conflict branch");
        fs::write(repository.0.join("README.md"), "feature\n").expect("write feature version");
        git_output(&repository.0, &["commit", "-am", "功能冲突提交"]).expect("commit feature");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("README.md"), "main\n").expect("write main version");
        git_output(&repository.0, &["commit", "-am", "主线冲突提交"]).expect("commit main");
        merge_repository_reference(&path, "feat/conflict").expect_err("merge should conflict");
        (repository, path)
    }

    #[test]
    fn saving_a_conflict_result_without_markers_stages_the_resolution() {
        let (repository, path) = conflicted_repository();
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);

        resolve_conflict_file(&path, "README.md", "result", Some("resolved\n"))
            .expect("save conflict result");

        assert!(
            unresolved_paths(&repository.0).is_empty(),
            "a result without conflict markers should be staged"
        );
        let staged = git_output(&repository.0, &["diff", "--cached", "--name-only"])
            .expect("read staged files");
        assert!(staged.lines().any(|line| line == "README.md"));
        continue_repository_operation(&path).expect("continue merge after automatic staging");
        assert!(read_repository(&path)
            .expect("read completed merge")
            .operation
            .is_none());
    }

    #[test]
    fn saving_a_conflict_result_with_markers_keeps_the_file_unresolved() {
        let (repository, path) = conflicted_repository();

        resolve_conflict_file(
            &path,
            "README.md",
            "result",
            Some("<<<<<<< HEAD\nmain\n=======\nfeature\n>>>>>>> feat\n"),
        )
        .expect("save partial conflict result");

        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);
        // 阶段性保存不能碰索引：`--diff-filter=U` 仍要报出这个 unmerged 记录，
        // 且三个 stage 都还在。注意 `git diff --cached --name-only` 不带 filter 时
        // unmerged 文件同样会出现，用它判断"是否已落暂存"是错的。
        let unmerged = git_output(
            &repository.0,
            &["diff", "--cached", "--name-only", "--diff-filter=U"],
        )
        .expect("read unmerged index entries");
        assert!(unmerged.lines().any(|line| line == "README.md"));
        assert_eq!(
            git_output(&repository.0, &["ls-files", "-u", "--", "README.md"])
                .expect("read unmerged stages")
                .lines()
                .count(),
            3,
            "a result with conflict markers must stay unmerged in the index"
        );
    }

    #[test]
    fn launches_an_external_mergetool_with_both_config_flags() {
        let (repository, path) = conflicted_repository();
        git_output(&repository.0, &["config", "merge.tool", "branchline-test"])
            .expect("configure merge tool");
        git_output(
            &repository.0,
            &["config", "mergetool.branchline-test.cmd", "git --version"],
        )
        .expect("configure merge tool command");
        git_output(
            &repository.0,
            &["config", "mergetool.branchline-test.trustExitCode", "true"],
        )
        .expect("configure merge tool exit code");

        launch_conflict_mergetool(&path, "README.md").expect("launch configured mergetool");

        assert!(
            unresolved_paths(&repository.0).is_empty(),
            "the mergetool should stage the file it resolved"
        );
    }

    #[test]
    fn choosing_a_side_or_keeping_both_records_the_resolution_in_the_index() {
        let (repository, path) = conflicted_repository();

        // git checkout --ours 只改工作区，索引里的 unmerged 记录必须靠 git add 消掉。
        resolve_conflict_file(&path, "README.md", "current", None).expect("choose current side");
        assert!(
            unresolved_paths(&repository.0).is_empty(),
            "选侧之后必须真正落暂存，否则继续合并仍会被判定为未解决"
        );
        assert!(git_output(
            &repository.0,
            &["diff", "--cached", "--name-only", "--diff-filter=U"],
        )
        .expect("read unmerged index entries")
        .lines()
        .all(|line| line != "README.md"));
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read chosen file"),
            "main\n"
        );
        continue_repository_operation(&path).expect("continue merge after choosing a side");
        assert!(read_repository(&path)
            .expect("read finished merge")
            .operation
            .is_none());

        // 回到合并前重新造一次冲突，验证"采用对方"落暂存的就是对方侧内容。
        git_output(&repository.0, &["reset", "--hard", "HEAD~1"]).expect("reset before the merge");
        git_output(
            &repository.0,
            &["merge", "--no-edit", "--", "feat/conflict"],
        )
        .expect_err("merge should conflict again");
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);
        resolve_conflict_file(&path, "README.md", "incoming", None).expect("choose their side");
        assert!(unresolved_paths(&repository.0).is_empty());
        assert_eq!(
            git_output(&repository.0, &["show", ":README.md"]).expect("read staged blob"),
            "feature\n"
        );

        git_output(&repository.0, &["merge", "--abort"]).expect("abort to test keeping both");
        git_output(
            &repository.0,
            &["merge", "--no-edit", "--", "feat/conflict"],
        )
        .expect_err("merge should conflict once more");
        resolve_conflict_file(&path, "README.md", "both", None).expect("keep both sides");
        assert!(
            unresolved_paths(&repository.0).is_empty(),
            "拼接结果已无冲突标记，应该落暂存"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("README.md")).expect("read combined file"),
            "main\nfeature\n"
        );
    }

    #[test]
    fn saving_a_clean_result_after_a_partial_save_stages_the_file() {
        let (repository, path) = conflicted_repository();

        resolve_conflict_file(
            &path,
            "README.md",
            "result",
            Some("<<<<<<< HEAD\nmain\n=======\nfeature\n>>>>>>> feat\n"),
        )
        .expect("save partial result");
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);

        resolve_conflict_file(&path, "README.md", "result", Some("main + feature\n"))
            .expect("标记已解决");
        assert!(
            unresolved_paths(&repository.0).is_empty(),
            "干净的保存结果就是解决完成，必须落暂存"
        );
        assert_eq!(
            git_output(&repository.0, &["show", ":README.md"]).expect("read staged blob"),
            "main + feature\n"
        );
    }

    #[test]
    fn side_choice_reports_the_missing_side_instead_of_a_bare_git_error() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();

        // 一侧删除、一侧修改：被删的那一侧没有 stage 记录，选侧应当给出可执行的建议。
        git_output(&repository.0, &["switch", "-c", "feat/removes"])
            .expect("create removing branch");
        fs::remove_file(repository.0.join("README.md")).expect("delete readme");
        git_output(&repository.0, &["commit", "-am", "删除说明文件"]).expect("commit deletion");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("README.md"), "main\n").expect("modify readme");
        git_output(&repository.0, &["commit", "-am", "修改说明文件"]).expect("commit modification");
        merge_repository_reference(&path, "feat/removes").expect_err("merge should conflict");
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);

        let error = resolve_conflict_file(&path, "README.md", "incoming", None)
            .expect_err("deleted side cannot be chosen");
        assert!(error.contains("无法采用对方版本"), "{error}");
        assert!(error.contains("删除文件"), "{error}");
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);

        resolve_conflict_file(&path, "README.md", "delete", None)
            .expect("delete the conflicted file");
        assert!(unresolved_paths(&repository.0).is_empty());
    }

    fn conflicted_binary_repository() -> (TestRepository, String) {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        fs::write(repository.0.join("image.bin"), b"BASE\x00\x00".as_slice()).expect("base binary");
        git_output(&repository.0, &["add", "image.bin"]).expect("add base binary");
        git_output(&repository.0, &["commit", "-m", "加入二进制文件"]).expect("commit base binary");

        git_output(&repository.0, &["switch", "-c", "feat/binary"]).expect("create binary branch");
        fs::write(repository.0.join("image.bin"), b"THEIRS\x00\x00".as_slice())
            .expect("their binary");
        git_output(&repository.0, &["commit", "-am", "对方二进制改动"])
            .expect("commit their binary");
        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        fs::write(repository.0.join("image.bin"), b"OURS\x00\x00".as_slice()).expect("our binary");
        git_output(&repository.0, &["commit", "-am", "当前二进制改动"]).expect("commit our binary");
        merge_repository_reference(&path, "feat/binary").expect_err("binary merge should conflict");
        (repository, path)
    }

    #[test]
    fn binary_conflict_is_resolved_by_choosing_a_side_only() {
        let (repository, path) = conflicted_binary_repository();
        assert_eq!(unresolved_paths(&repository.0), vec!["image.bin"]);

        let conflict = load_conflict_file(&path, "image.bin").expect("load binary conflict");
        assert!(conflict.binary, "二进制冲突要标记 binary");
        // 二进制侧读不出文本，但整侧采用依然可用：不能因此把选侧判成不可用。
        assert!(conflict.current.is_none() && conflict.incoming.is_none());

        // 文本类策略会写坏二进制文件：必须先拒绝，而且一点都不能改。
        let result_error =
            resolve_conflict_file(&path, "image.bin", "result", Some("hand written\n"))
                .expect_err("二进制不允许按文本保存结果");
        assert!(result_error.contains("二进制"), "{result_error}");
        let both_error = resolve_conflict_file(&path, "image.bin", "both", None)
            .expect_err("二进制不允许保留双方");
        assert!(both_error.contains("二进制"), "{both_error}");
        assert_eq!(unresolved_paths(&repository.0), vec!["image.bin"]);
        assert_eq!(
            fs::read(repository.0.join("image.bin")).expect("binary untouched"),
            b"OURS\x00\x00".as_slice()
        );

        resolve_conflict_file(&path, "image.bin", "current", None).expect("二进制按当前侧解决");
        assert!(unresolved_paths(&repository.0).is_empty());
        assert_eq!(
            fs::read(repository.0.join("image.bin")).expect("read resolved binary"),
            b"OURS\x00\x00".as_slice()
        );
        continue_repository_operation(&path).expect("continue merge after binary resolution");
    }

    #[test]
    fn gitlink_conflict_records_the_reference_of_the_chosen_side() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let submodule = TestRepository::standalone(repository.scratch_dir("gitlink-conflict"));
        git_output(&submodule.0, &["init"]).expect("init submodule");
        git_output(&submodule.0, &["config", "user.name", TEST_GIT_USER_NAME])
            .expect("submodule user");
        git_output(&submodule.0, &["config", "user.email", TEST_GIT_USER_EMAIL])
            .expect("submodule email");
        fs::write(submodule.0.join("plan.md"), "base\n").expect("write submodule base");
        git_output(&submodule.0, &["add", "plan.md"]).expect("stage submodule base");
        git_output(&submodule.0, &["commit", "-m", "子模组基线"]).expect("commit submodule base");
        let initial = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read submodule base hash")
            .trim()
            .to_string();
        let submodule_path = submodule.0.to_string_lossy().to_string();
        git_output(
            &repository.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &submodule_path,
                "apps/planning",
            ],
        )
        .expect("add submodule");
        let checkout = repository.0.join("apps/planning");
        git_output(&checkout, &["checkout", &initial]).expect("checkout initial submodule commit");
        git_output(&repository.0, &["add", ".gitmodules", "apps/planning"])
            .expect("stage initial submodule");
        git_output(&repository.0, &["commit", "-m", "加入子模组"])
            .expect("commit initial submodule");

        git_output(&repository.0, &["switch", "-c", "feat/gitlink"])
            .expect("create gitlink branch");
        fs::write(submodule.0.join("theirs.md"), "theirs\n").expect("write their submodule file");
        git_output(&submodule.0, &["add", "theirs.md"]).expect("stage their submodule file");
        git_output(&submodule.0, &["commit", "-m", "对方子模组提交"])
            .expect("commit their submodule change");
        let their_pointer = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read their submodule pointer")
            .trim()
            .to_string();
        git_output(&checkout, &["fetch", "origin"]).expect("fetch their submodule pointer");
        git_output(&checkout, &["checkout", &their_pointer]).expect("checkout their pointer");
        git_output(&repository.0, &["add", "apps/planning"]).expect("stage their pointer");
        git_output(&repository.0, &["commit", "-m", "对方更新子模组"])
            .expect("commit their pointer");

        git_output(&repository.0, &["switch", &base_branch]).expect("switch base branch");
        // 子模组里的"当前侧"提交必须与"对方侧"分叉（同以 initial 为父），
        // 否则 gitlink 是快进关系，Git 会自行解出结果、不会产生引用冲突。
        git_output(&submodule.0, &["switch", "-c", "ours-side", &initial])
            .expect("create divergent submodule side");
        fs::write(submodule.0.join("ours.md"), "ours\n").expect("write our submodule file");
        git_output(&submodule.0, &["add", "ours.md"]).expect("stage our submodule file");
        git_output(&submodule.0, &["commit", "-m", "当前子模组提交"])
            .expect("commit our submodule change");
        let our_pointer = git_output(&submodule.0, &["rev-parse", "HEAD"])
            .expect("read our submodule pointer")
            .trim()
            .to_string();
        git_output(&checkout, &["fetch", "origin"]).expect("fetch our submodule pointer");
        git_output(&checkout, &["checkout", &our_pointer]).expect("checkout our pointer");
        git_output(&repository.0, &["add", "apps/planning"]).expect("stage our pointer");
        git_output(&repository.0, &["commit", "-m", "当前更新子模组"]).expect("commit our pointer");

        // 这里绕开 merge_repository_reference：它在发现只剩 gitlink 冲突时会按产品策略
        // 自动用当前引用解掉（见 merge_automatically_stages_gitlink_conflicts_... 用例），
        // 而本用例要验证的是用户手动选侧时索引里记录的到底是哪一侧。
        git_output(&repository.0, &["merge", "--no-edit", "--", "feat/gitlink"])
            .expect_err("gitlink merge should conflict");
        assert_eq!(unresolved_paths(&repository.0), vec!["apps/planning"]);
        assert_ne!(their_pointer, our_pointer);
        let conflict = load_conflict_file(&path, "apps/planning").expect("load gitlink conflict");
        assert!(conflict.gitlink, "子模组引用冲突要标记 gitlink");

        // 文本类策略对 gitlink 无意义，必须在改动任何东西之前拒绝掉。
        let both_error = resolve_conflict_file(&path, "apps/planning", "both", None)
            .expect_err("gitlink cannot keep both sides");
        assert!(both_error.contains("子模块引用"), "{both_error}");
        let result_error = resolve_conflict_file(&path, "apps/planning", "result", Some("x\n"))
            .expect_err("gitlink cannot hold a text result");
        assert!(result_error.contains("子模块引用"), "{result_error}");
        assert_eq!(unresolved_paths(&repository.0), vec!["apps/planning"]);

        // 旧实现 checkout --theirs 不会移动子模组工作区指针，随后的 git add 会把"当前侧"
        // 当成"对方侧"记录进去；现在按索引里的对象号写回，记录的必然是所选一侧。
        resolve_conflict_file(&path, "apps/planning", "incoming", None)
            .expect("choose their submodule reference");
        assert!(unresolved_paths(&repository.0).is_empty());
        let stage = git_output(
            &repository.0,
            &["ls-files", "--stage", "--", "apps/planning"],
        )
        .expect("read staged gitlink");
        assert_eq!(
            stage.trim(),
            format!("160000 {their_pointer} 0\tapps/planning")
        );

        git_output(&repository.0, &["merge", "--abort"]).expect("abort to test the other side");
        git_output(&repository.0, &["merge", "--no-edit", "--", "feat/gitlink"])
            .expect_err("gitlink merge should conflict again");
        resolve_conflict_file(&path, "apps/planning", "current", None)
            .expect("choose our submodule reference");
        let stage = git_output(
            &repository.0,
            &["ls-files", "--stage", "--", "apps/planning"],
        )
        .expect("read staged gitlink");
        assert_eq!(
            stage.trim(),
            format!("160000 {our_pointer} 0\tapps/planning")
        );
    }

    #[test]
    fn block_resolution_drops_the_diff3_and_zdiff3_base_sections() {
        let (repository, path) = conflicted_repository();
        git_output(&repository.0, &["merge", "--abort"]).expect("abort diff3 merge");
        git_output(&repository.0, &["config", "merge.conflictStyle", "zdiff3"])
            .expect("switch to zdiff3");
        merge_repository_reference(&path, "feat/conflict")
            .expect_err("zdiff3 merge should conflict");
        let conflict = load_conflict_file(&path, "README.md").expect("load zdiff3 conflict");
        assert!(
            conflict.result.contains("|||||||"),
            "zdiff3 结果应带基线段：{}",
            conflict.result
        );

        let resolved = resolve_conflict_block(&path, "README.md", 0, "current")
            .expect("resolve zdiff3 block with current side");
        assert_eq!(resolved.replace("\r\n", "\n"), "main\n");
        assert!(!resolved.contains("first"), "基线内容不该被当成当前侧保留");

        git_output(&repository.0, &["merge", "--abort"]).expect("abort zdiff3 merge");
        git_output(&repository.0, &["config", "merge.conflictStyle", "diff3"])
            .expect("switch to diff3");
        merge_repository_reference(&path, "feat/conflict")
            .expect_err("diff3 merge should conflict");
        let resolved = resolve_conflict_block(&path, "README.md", 0, "incoming")
            .expect("resolve diff3 block with incoming side");
        assert_eq!(resolved.replace("\r\n", "\n"), "feature\n");

        // 基线段处理完仍然只剩一个块，块级解决是阶段性动作，不该顺手落暂存。
        assert_eq!(unresolved_paths(&repository.0), vec!["README.md"]);
    }

    #[test]
    fn honors_rebase_pull_strategy_for_a_diverged_branch() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["config", "pull.rebase", "true"]).expect("set rebase pull");
        git_output(&repository.0, &["config", "pull.ff", "true"]).expect("reset fast-forward pull");

        let remote = TestRepository::standalone(repository.scratch_dir("remote"));
        git_output(&remote.0, &["init", "--bare"]).expect("init bare remote");
        let remote_path = remote.0.to_string_lossy().to_string();
        git_output(&repository.0, &["remote", "add", "origin", &remote_path]).expect("add origin");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");

        let peer = TestRepository::standalone(repository.scratch_dir("peer"));
        let peer_path = peer.0.to_string_lossy().to_string();
        git_output(&std::env::temp_dir(), &["clone", &remote_path, &peer_path])
            .expect("clone peer");
        git_output(&peer.0, &["config", "user.name", "Branchline Peer"]).expect("peer user name");
        git_output(&peer.0, &["config", "user.email", "peer@example.com"])
            .expect("peer user email");
        fs::write(peer.0.join("remote.txt"), "remote\n").expect("write remote file");
        git_output(&peer.0, &["add", "remote.txt"]).expect("add remote file");
        git_output(&peer.0, &["commit", "-m", "远程更新"]).expect("commit remote file");
        git_output(&peer.0, &["push"]).expect("push remote update");

        fs::write(repository.0.join("local.txt"), "local\n").expect("write local file");
        git_output(&repository.0, &["add", "local.txt"]).expect("add local file");
        git_output(&repository.0, &["commit", "-m", "本地提交"]).expect("commit local file");

        pull_repository_branch(&path, &base_branch).expect("rebase diverged branch");

        let parents = git_output(&repository.0, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .expect("read rebased parents");
        assert_eq!(
            parents.split_whitespace().count(),
            2,
            "rebase must not merge"
        );
        let history = git_output(&repository.0, &["log", "--pretty=%s"]).expect("read history");
        let titles: Vec<&str> = history.lines().take(3).collect();
        assert_eq!(titles, vec!["本地提交", "远程更新", "初始提交"]);
    }

    #[test]
    fn classifies_all_porcelain_unmerged_statuses_as_conflicts() {
        for status in ["DD", "AU", "UD", "UA", "DU", "AA", "UU"] {
            assert_eq!(porcelain_file_type(status), "U", "status {status}");
        }
        assert_eq!(porcelain_file_type("A "), "A");
        assert_eq!(porcelain_file_type(" D"), "D");
        assert_eq!(porcelain_file_type(" M"), "M");
    }

    /// 建一个本地 bare 仓库作为 origin，并挂到被测仓库上。
    /// 目录建在被测仓库的基目录内（见 TestRepository::scratch_dir），所以随宿主一起清理。
    fn linked_bare_remote(repository: &TestRepository, label: &str) -> (TestRepository, String) {
        let remote = TestRepository::standalone(repository.scratch_dir(&format!("{label}-remote")));
        git_output(&remote.0, &["init", "--bare"]).expect("init bare remote");
        let remote_path = remote.0.to_string_lossy().to_string();
        git_output(&repository.0, &["remote", "add", "origin", &remote_path]).expect("add origin");
        (remote, remote_path)
    }

    /// 从 bare origin 克隆一个协作者仓库，用于制造真实的远端新提交。
    /// 同样落在宿主用例的基目录内，避免游离临时目录。
    fn clone_peer(repository: &TestRepository, remote_path: &str, label: &str) -> TestRepository {
        let peer = TestRepository::standalone(repository.scratch_dir(&format!("{label}-peer")));
        let peer_path = peer.0.to_string_lossy().to_string();
        git_output(&std::env::temp_dir(), &["clone", remote_path, &peer_path]).expect("clone peer");
        git_output(&peer.0, &["config", "user.name", "Branchline Peer"]).expect("peer user name");
        git_output(&peer.0, &["config", "user.email", "peer@example.com"])
            .expect("peer user email");
        peer
    }

    #[test]
    fn honors_ff_only_pull_strategy_and_rejects_diverged_branch() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["config", "pull.ff", "only"]).expect("set ff-only pull");
        git_output(&repository.0, &["config", "pull.rebase", "false"])
            .expect("disable rebase pull");

        let (remote, remote_path) = linked_bare_remote(&repository, "ffonly");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");
        let peer = clone_peer(&repository, &remote_path, "ffonly");
        fs::write(peer.0.join("remote.txt"), "remote\n").expect("write remote file");
        git_output(&peer.0, &["add", "remote.txt"]).expect("add remote file");
        git_output(&peer.0, &["commit", "-m", "远程更新"]).expect("commit remote file");
        git_output(&peer.0, &["push"]).expect("push remote update");

        fs::write(repository.0.join("local.txt"), "local\n").expect("write local file");
        git_output(&repository.0, &["add", "local.txt"]).expect("add local file");
        git_output(&repository.0, &["commit", "-m", "本地提交"]).expect("commit local file");

        let head_before =
            git_output(&repository.0, &["rev-parse", "HEAD"]).expect("read head before pull");
        let remote_before = git_output(&remote.0, &["rev-parse", &base_branch])
            .expect("read remote head before pull");
        let stash_before = parse_stashes(&repository.0).len();
        let error = pull_repository_branch(&path, &base_branch)
            .expect_err("ff-only strategy must reject a diverged branch");
        assert!(!error.is_empty(), "ff-only rejection must carry a message");
        let head_after =
            git_output(&repository.0, &["rev-parse", "HEAD"]).expect("read head after pull");
        assert_eq!(
            head_before.trim(),
            head_after.trim(),
            "ff-only pull must move nothing"
        );
        assert!(
            repository_operation(&repository.0).is_none(),
            "a rejected ff-only pull must not leave an operation behind"
        );
        assert_eq!(
            parse_stashes(&repository.0).len(),
            stash_before,
            "a clean diverged tree must not be stashed"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("local.txt")).expect("local commit intact"),
            "local\n"
        );
        let remote_after = git_output(&remote.0, &["rev-parse", &base_branch])
            .expect("read remote head after pull");
        assert_eq!(
            remote_before.trim(),
            remote_after.trim(),
            "a rejected ff-only pull must leave the remote untouched"
        );
    }

    #[test]
    fn honors_merge_pull_strategy_for_a_diverged_branch() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["config", "pull.rebase", "false"])
            .expect("disable rebase pull");
        git_output(&repository.0, &["config", "pull.ff", "false"]).expect("allow merge commits");

        let (_remote, remote_path) = linked_bare_remote(&repository, "mergepull");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");
        let peer = clone_peer(&repository, &remote_path, "mergepull");
        fs::write(peer.0.join("remote.txt"), "remote\n").expect("write remote file");
        git_output(&peer.0, &["add", "remote.txt"]).expect("add remote file");
        git_output(&peer.0, &["commit", "-m", "远程更新"]).expect("commit remote file");
        git_output(&peer.0, &["push"]).expect("push remote update");

        fs::write(repository.0.join("local.txt"), "local\n").expect("write local file");
        git_output(&repository.0, &["add", "local.txt"]).expect("add local file");
        git_output(&repository.0, &["commit", "-m", "本地提交"]).expect("commit local file");

        pull_repository_branch(&path, &base_branch).expect("merge pull on diverged branch");

        let parents = git_output(&repository.0, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .expect("read merged parents");
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "merge strategy must create a merge commit"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("remote.txt")).expect("remote file pulled"),
            "remote\n"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("local.txt")).expect("local commit kept"),
            "local\n"
        );
        let history = git_output(&repository.0, &["log", "--pretty=%s"]).expect("read history");
        assert!(
            history.contains("远程更新"),
            "remote commit must stay in history"
        );
        assert!(
            history.contains("本地提交"),
            "local commit must stay in history"
        );
    }

    #[test]
    fn restores_local_changes_after_successful_rebase_pull() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["config", "pull.rebase", "true"]).expect("set rebase pull");
        git_output(&repository.0, &["config", "pull.ff", "true"])
            .expect("keep pull.ff unset-as-only");
        fs::write(repository.0.join("README.md"), "line1\nline2\nline3\n")
            .expect("seed multi line readme");
        git_output(&repository.0, &["add", "README.md"]).expect("stage readme seed");
        git_output(&repository.0, &["commit", "-m", "整理 README"]).expect("commit readme seed");

        let (_remote, remote_path) = linked_bare_remote(&repository, "rebase-stash");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");
        let peer = clone_peer(&repository, &remote_path, "rebase-stash");
        fs::write(peer.0.join("README.md"), "line1-remote\nline2\nline3\n")
            .expect("peer edits first line");
        git_output(&peer.0, &["add", "README.md"]).expect("stage peer edit");
        git_output(&peer.0, &["commit", "-m", "远程改首行"]).expect("commit peer edit");
        git_output(&peer.0, &["push"]).expect("push peer edit");

        // 本地已提交改动（造成分叉）+ README 未提交改动（与远端同文件，触发自动 Stash）。
        fs::write(repository.0.join("notes.txt"), "notes\n").expect("write local notes");
        git_output(&repository.0, &["add", "notes.txt"]).expect("stage local notes");
        git_output(&repository.0, &["commit", "-m", "本地提交"]).expect("commit local notes");
        fs::write(
            repository.0.join("README.md"),
            "line1\nline2\nline3-local\n",
        )
        .expect("local uncommitted edit");

        let stash_before = parse_stashes(&repository.0).len();
        pull_repository_branch(&path, &base_branch)
            .expect("rebase pull must restore clean local edits");

        let readme =
            fs::read_to_string(repository.0.join("README.md")).expect("read restored file");
        assert!(
            readme.contains("line1-remote"),
            "remote change must be pulled"
        );
        assert!(
            readme.contains("line3-local"),
            "auto stashed local change must be restored"
        );
        assert_eq!(
            fs::read_to_string(repository.0.join("notes.txt")).expect("local commit survives"),
            "notes\n"
        );
        assert_eq!(
            parse_stashes(&repository.0).len(),
            stash_before,
            "auto stash must be popped"
        );
        let parents = git_output(&repository.0, &["rev-list", "--parents", "-n", "1", "HEAD"])
            .expect("read rebased head parents");
        assert_eq!(
            parents.split_whitespace().count(),
            2,
            "rebase must not create a merge commit"
        );
    }

    #[test]
    fn keeps_auto_stash_when_rebase_pull_conflicts() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        git_output(&repository.0, &["config", "pull.rebase", "true"]).expect("set rebase pull");
        git_output(&repository.0, &["config", "pull.ff", "true"])
            .expect("keep pull.ff unset-as-only");

        let (_remote, remote_path) = linked_bare_remote(&repository, "rebase-conflict");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");
        let peer = clone_peer(&repository, &remote_path, "rebase-conflict");
        fs::write(peer.0.join("README.md"), "line1-remote\n").expect("peer rewrites line1");
        git_output(&peer.0, &["add", "README.md"]).expect("stage peer rewrite");
        git_output(&peer.0, &["commit", "-m", "远程改首行"]).expect("commit peer rewrite");
        git_output(&peer.0, &["push"]).expect("push peer rewrite");

        fs::write(repository.0.join("README.md"), "line1-local\n").expect("local rewrite");
        git_output(&repository.0, &["add", "README.md"]).expect("stage local rewrite");
        git_output(&repository.0, &["commit", "-m", "本地改首行"]).expect("commit local rewrite");
        // 同一文件的未提交改动，与远端变更重叠 → 必须触发自动 Stash 保护。
        fs::write(repository.0.join("README.md"), "line1-local\nextra-local\n")
            .expect("write overlapping uncommitted edit");

        let stash_before = parse_stashes(&repository.0).len();
        let error = pull_repository_branch(&path, &base_branch)
            .expect_err("conflicting rebase must surface the failure");
        assert!(
            error.contains("自动 Stash"),
            "the failure must tell the user the auto stash was preserved: {error}"
        );
        assert!(
            error.contains("stash@{0}"),
            "the failure must point at the retained stash entry: {error}"
        );
        assert_eq!(
            parse_stashes(&repository.0).len(),
            stash_before + 1,
            "the user's local changes must remain in the stash"
        );
        let operation = repository_operation(&repository.0).expect("rebase stays in progress");
        assert_eq!(
            operation.kind, "rebase",
            "the conflict must be resumable as a rebase"
        );
        let stashed_diff = git_output(&repository.0, &["stash", "show", "-p", "stash@{0}"])
            .expect("read preserved auto stash diff");
        assert!(
            stashed_diff.contains("extra-local"),
            "the user's uncommitted change must survive inside the stash"
        );
    }

    #[test]
    fn pushes_rewritten_history_with_force_with_lease() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let (remote, _remote_path) = linked_bare_remote(&repository, "lease-ok");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");

        fs::write(repository.0.join("a.txt"), "v1\n").expect("write a.txt");
        git_output(&repository.0, &["add", "a.txt"]).expect("stage a.txt");
        git_output(&repository.0, &["commit", "-m", "功能提交"]).expect("commit feature");
        push_repository(&path).expect("push feature commit");

        // 改写已推送的历史：普通推送会被拒绝，force-with-lease 应成功。
        git_output(
            &repository.0,
            &["commit", "--amend", "-m", "改写后的功能提交"],
        )
        .expect("amend pushed commit");
        push_repository(&path).expect_err("plain push must refuse non-fast-forward");
        push_repository_with_lease(&path).expect("force-with-lease push accepted");

        let local_head =
            git_output(&repository.0, &["rev-parse", "HEAD"]).expect("read local head");
        let remote_head =
            git_output(&remote.0, &["rev-parse", &base_branch]).expect("read remote head");
        assert_eq!(
            local_head.trim(),
            remote_head.trim(),
            "remote must adopt the rewritten head"
        );
        let remote_message = git_output(&remote.0, &["show", "-s", "--format=%s", &base_branch])
            .expect("read remote message");
        assert!(
            remote_message.contains("改写后的功能提交"),
            "rewritten message must be on remote"
        );
    }

    #[test]
    fn force_with_lease_push_rejects_stale_remote_state() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let base_branch = git_output(&repository.0, &["branch", "--show-current"])
            .expect("read base branch")
            .trim()
            .to_string();
        let (remote, remote_path) = linked_bare_remote(&repository, "lease-stale");
        git_output(&repository.0, &["push", "-u", "origin", &base_branch])
            .expect("push base branch");

        fs::write(repository.0.join("mine.txt"), "mine\n").expect("write mine.txt");
        git_output(&repository.0, &["add", "mine.txt"]).expect("stage mine.txt");
        git_output(&repository.0, &["commit", "-m", "本地工作"]).expect("commit local work");
        push_repository(&path).expect("push local work");

        // 协作者推进了远端，而本地 remote-tracking 仍停留在旧值 → lease 过期。
        let peer = clone_peer(&repository, &remote_path, "lease-stale");
        fs::write(peer.0.join("theirs.txt"), "theirs\n").expect("write theirs.txt");
        git_output(&peer.0, &["add", "theirs.txt"]).expect("stage theirs.txt");
        git_output(&peer.0, &["commit", "-m", "协作者提交"]).expect("commit collaborator work");
        git_output(&peer.0, &["push"]).expect("push collaborator work");

        // 本地改写历史后强推：lease 校验必须拒绝，绝不覆盖协作者提交。
        git_output(&repository.0, &["commit", "--amend", "-m", "改写本地工作"])
            .expect("amend local commit");
        let error = push_repository_with_lease(&path)
            .expect_err("a stale lease must refuse the forced push");
        assert!(
            !error.is_empty(),
            "stale lease rejection must carry a message"
        );
        let peer_head = git_output(&peer.0, &["rev-parse", "HEAD"]).expect("read peer head");
        let remote_head =
            git_output(&remote.0, &["rev-parse", &base_branch]).expect("read remote head");
        assert_eq!(
            peer_head.trim(),
            remote_head.trim(),
            "remote must keep the collaborator commit after a refused forced push"
        );
    }

    // ---------------------------------------------------------------------
    // W3-3 流式历史：游标分页不重不漏 / 并发新提交下稳定 / 跨页 lane 一致 /
    // 取消不留僵尸 / 文件与行历史去硬上限 / 截断显式标记
    // ---------------------------------------------------------------------

    fn stream_commit_file(path: &Path, name: &str, content: &str, message: &str) {
        fs::write(path.join(name), content).expect("write tracked file");
        git_output(path, &["add", "--", name]).expect("stage file");
        git_output(path, &["commit", "-m", message]).expect("commit file");
    }

    fn current_branch(path: &Path) -> String {
        git_output(path, &["branch", "--show-current"])
            .expect("read branch")
            .trim()
            .to_string()
    }

    /// 多分支 + --no-ff 合并 + stash 的混合拓扑夹具（约 30+ 条提交）。
    fn merge_heavy_repository() -> TestRepository {
        let repository = test_repository();
        let path = repository.0.as_path();
        let base = current_branch(path);
        for round in 0..5 {
            stream_commit_file(
                path,
                "main.txt",
                &format!("main {round}\n"),
                &format!("主线第 {round} 步"),
            );
            let feature = format!("feature/{round}");
            git_output(path, &["checkout", "-b", feature.as_str()]).expect("create feature branch");
            stream_commit_file(
                path,
                "feature.txt",
                &format!("f{round} a\n"),
                &format!("{feature} 第一步"),
            );
            stream_commit_file(
                path,
                "feature.txt",
                &format!("f{round} b\n"),
                &format!("{feature} 第二步"),
            );
            git_output(path, &["checkout", base.as_str()]).expect("back to base branch");
            git_output(path, &["merge", "--no-ff", "--no-edit", feature.as_str()])
                .expect("merge feature branch");
        }
        // stash 提交：验证流式剪枝（index 辅助提交必须被剔除且 lane 只跟第一父）。
        // 保留 refs/stash 引用本身——drop 会让 stash 提交脱离 --all，夹具就失去意义了。
        fs::write(path.join("dirty.txt"), "dirty\n").expect("write dirty.txt");
        git_output(path, &["add", "dirty.txt"]).expect("stage dirty.txt");
        git_output(path, &["stash", "push", "-m", "草稿"]).expect("stash work in progress");
        repository
    }

    fn drain_graph_stream(first: RepositoryHistoryPage) -> Vec<(String, usize)> {
        let mut rows: Vec<(String, usize)> = first
            .commits
            .iter()
            .map(|commit| (commit.full_hash.clone(), commit.lane))
            .collect();
        let mut page = first;
        while page.has_more {
            page = load_repository_history_next_page(&page.session_id, Some(7))
                .expect("continue graph stream");
            for commit in &page.commits {
                rows.push((commit.full_hash.clone(), commit.lane));
            }
        }
        rows
    }

    fn drain_file_stream(first: RepositoryHistoryPage) -> Vec<String> {
        let mut hashes: Vec<String> = first
            .entries
            .iter()
            .map(|entry| entry.hash.clone())
            .collect();
        let mut page = first;
        while page.has_more {
            page = load_repository_file_history_next_page(&page.session_id, Some(5))
                .expect("continue file stream");
            hashes.extend(page.entries.iter().map(|entry| entry.hash.clone()));
        }
        hashes
    }

    #[test]
    fn history_stream_pages_cover_history_without_dupes_or_gaps() {
        let repository = merge_heavy_repository();
        let path = repository.0.to_string_lossy().to_string();
        let first = start_repository_history_stream(&path, Some(7)).expect("start graph stream");
        assert_eq!(first.kind, "graph");
        assert_eq!(first.emitted, first.commits.len());
        assert!(first.has_more, "fixture must be deeper than one page");
        let streamed = drain_graph_stream(first);
        // 基线：单次全量批读（窗口远大于夹具规模），序列必须完全一致。
        // 基线走 parse_commits_cli：本测试验证的是流式子进程与批读的同一
        // CLI 数据源一致性（夹具存在同秒提交，gix 与 CLI 的组内 tie 顺序
        // 不一致属 git 实现细节，字段级对拍由 git_gix 的 A/B 测试承担）。
        let baseline = parse_commits_cli(&repository.0, MAX_COMMIT_GRAPH_LIMIT);
        let expected: Vec<String> = baseline
            .iter()
            .map(|commit| commit.full_hash.clone())
            .collect();
        let actual: Vec<String> = streamed.iter().map(|row| row.0.clone()).collect();
        assert!(
            actual.len() >= 20,
            "fixture too small to prove paging: {actual:?}"
        );
        assert_eq!(
            actual, expected,
            "pages must reproduce the full log order exactly"
        );
        let unique: HashSet<&String> = actual.iter().collect();
        assert_eq!(
            unique.len(),
            actual.len(),
            "no duplicated commit across pages"
        );
    }

    #[test]
    fn history_stream_lanes_match_the_full_history_lane_assignment() {
        let repository = merge_heavy_repository();
        let path = repository.0.to_string_lossy().to_string();
        let first = start_repository_history_stream(&path, Some(3)).expect("start graph stream");
        let streamed = drain_graph_stream(first);
        // 基线走 parse_commits_cli：与流式子进程同源（见上一个测试的注释）。
        let baseline = parse_commits_cli(&repository.0, MAX_COMMIT_GRAPH_LIMIT);
        let actual: Vec<(String, usize)> = streamed;
        let expected: Vec<(String, usize)> = baseline
            .iter()
            .map(|commit| (commit.full_hash.clone(), commit.lane))
            .collect();
        assert_eq!(
            actual, expected,
            "per-page streaming lanes must equal one-shot assign_lanes over the whole history"
        );
    }

    #[test]
    fn history_stream_cursor_is_stable_under_concurrent_new_commits() {
        let repository = merge_heavy_repository();
        let path_str = repository.0.to_string_lossy().to_string();
        let page = start_repository_history_stream(&path_str, Some(4)).expect("start graph stream");
        let head_snapshot: Vec<String> = page
            .commits
            .iter()
            .map(|commit| commit.full_hash.clone())
            .collect();
        // 翻页期间并发写入新提交：进程快照已锁定引用，新提交不得插入已发行部分。
        stream_commit_file(&repository.0, "late.txt", "late\n", "翻页期间的新提交");
        let late_head = git_output(&repository.0, &["rev-parse", "HEAD"])
            .expect("read late head")
            .trim()
            .to_string();
        let all = drain_graph_stream(page);
        let hashes: Vec<String> = all.iter().map(|row| row.0.clone()).collect();
        assert!(
            !hashes.contains(&late_head),
            "new commits must not leak into the snapshot"
        );
        assert_eq!(
            &hashes[..4],
            head_snapshot.as_slice(),
            "already-emitted prefix must stay identical"
        );
        let unique: HashSet<&String> = hashes.iter().collect();
        assert_eq!(unique.len(), hashes.len());
    }

    #[cfg(unix)]
    #[test]
    fn history_stream_cancel_kills_and_reaps_the_git_child_process() {
        let repository = merge_heavy_repository();
        let path = repository.0.to_string_lossy().to_string();
        let page = start_repository_history_stream(&path, Some(1)).expect("start graph stream");
        let session_id = page.session_id.clone();
        let pid = {
            let registry = history_streams().lock().expect("registry lock");
            registry
                .get(&session_id)
                .expect("session present")
                .child
                .id()
        };
        assert!(cancel_repository_history_stream(&session_id));
        // kill -0 成功意味着进程仍存在（含僵尸态）；必须已被 wait 回收。
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        assert!(
            !alive,
            "cancelled stream must not leave a running or zombie git process"
        );
        assert!(
            !cancel_repository_history_stream(&session_id),
            "second cancel is a no-op"
        );
        assert!(
            load_repository_history_next_page(&session_id, None).is_err(),
            "reading a cancelled session must fail explicitly"
        );
    }

    #[test]
    fn starting_a_new_stream_replaces_the_previous_session_for_the_same_repository() {
        let repository = merge_heavy_repository();
        let path = repository.0.to_string_lossy().to_string();
        let old = start_repository_history_stream(&path, Some(2)).expect("first stream");
        let new = start_repository_history_stream(&path, Some(2)).expect("second stream");
        assert_ne!(old.session_id, new.session_id);
        assert!(
            load_repository_history_next_page(&old.session_id, None).is_err(),
            "superseded session must be gone"
        );
        assert!(!cancel_repository_history_stream(&old.session_id));
        assert!(cancel_repository_history_stream(&new.session_id));
    }

    #[test]
    fn cancel_repository_history_stops_graph_and_file_streams_together() {
        let repository = merge_heavy_repository();
        let path = repository.0.to_string_lossy().to_string();
        let graph = start_repository_history_stream(&path, Some(2)).expect("graph stream");
        let file =
            start_repository_file_history_stream(&path, "main.txt", Some(2)).expect("file stream");
        assert_eq!(graph.has_more, true);
        let cancelled = cancel_repository_history(&path);
        assert!(
            cancelled >= 2,
            "both sessions must be cancelled, got {cancelled}"
        );
        assert!(load_repository_history_next_page(&graph.session_id, None).is_err());
        assert!(load_repository_file_history_next_page(&file.session_id, None).is_err());
    }

    #[test]
    fn file_history_stream_pages_through_followed_renames_without_limits() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        for index in 0..12 {
            stream_commit_file(
                &repository.0,
                "old-name.txt",
                &format!("before rename {index}\n"),
                &format!("重命名前 {index}"),
            );
        }
        git_output(&repository.0, &["mv", "old-name.txt", "new-name.txt"]).expect("git mv");
        git_output(&repository.0, &["commit", "-m", "重命名文件"]).expect("commit rename");
        for index in 0..12 {
            stream_commit_file(
                &repository.0,
                "new-name.txt",
                &format!("after rename {index}\n"),
                &format!("重命名后 {index}"),
            );
        }
        let first = start_repository_file_history_stream(&path, "new-name.txt", Some(5))
            .expect("file stream");
        assert_eq!(first.kind, "file");
        let hashes = drain_file_stream(first);
        // 去硬上限契约：全量覆盖、无重复、跨重命名（--follow 语义保留）。
        let expected: Vec<String> = git_output(
            &repository.0,
            &[
                "-c",
                "core.quotepath=false",
                "log",
                "--all",
                "--date-order",
                "--follow",
                "--format=%H",
                "--",
                "new-name.txt",
            ],
        )
        .expect("baseline follow log")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();
        assert_eq!(
            hashes, expected,
            "file history pages must equal the full --follow log"
        );
        assert_eq!(
            hashes.len(),
            25,
            "25 commits touch this file across the rename"
        );
        let unique: HashSet<&String> = hashes.iter().collect();
        assert_eq!(unique.len(), hashes.len());
        let mut probe =
            start_repository_file_history_stream(&path, "new-name.txt", Some(5)).expect("probe");
        let mut titles: Vec<String> = probe
            .entries
            .iter()
            .map(|entry| entry.title.clone())
            .collect();
        while probe.has_more {
            probe =
                load_repository_file_history_next_page(&probe.session_id, Some(5)).expect("cont");
            titles.extend(probe.entries.iter().map(|entry| entry.title.clone()));
        }
        assert!(titles.iter().any(|title| title.contains("重命名前 11")));
        assert!(titles.iter().any(|title| title.contains("重命名后 0")));
    }

    #[test]
    fn line_history_stream_pages_beyond_the_old_hard_limit() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        fs::write(repository.0.join("trace.txt"), "v0\nsecond\n").expect("write trace.txt");
        git_output(&repository.0, &["add", "trace.txt"]).expect("stage");
        git_output(&repository.0, &["commit", "-m", "引入 trace.txt"]).expect("commit");
        for index in 1..=20 {
            fs::write(
                repository.0.join("trace.txt"),
                format!("v{index}\nsecond\n"),
            )
            .expect("edit line 1");
            git_output(
                &repository.0,
                &["commit", "-am", &format!("修改第 1 行 {index}")],
            )
            .expect("commit edit");
        }
        let mut page = start_repository_line_history_stream(&path, "trace.txt", 1, None, Some(6))
            .expect("line stream");
        assert_eq!(page.kind, "line");
        let mut hashes = page
            .entries
            .iter()
            .map(|entry| entry.hash.clone())
            .collect::<Vec<_>>();
        let mut rounds = 1;
        while page.has_more {
            page = load_repository_line_history_next_page(&page.session_id, Some(6)).expect("cont");
            hashes.extend(page.entries.iter().map(|entry| entry.hash.clone()));
            rounds += 1;
        }
        assert!(
            rounds >= 4,
            "21+ line-history commits must span at least 4 pages of 6"
        );
        let unique: HashSet<&String> = hashes.iter().collect();
        assert_eq!(
            unique.len(),
            hashes.len(),
            "line history pages must not repeat commits"
        );
        assert!(
            hashes.len() >= 20,
            "expected >=20 commits touching line 1, got {}",
            hashes.len()
        );
    }

    #[test]
    fn history_page_marks_oversized_messages_as_truncated() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let huge = "长正文测试。".repeat(2_000); // 12000 字符 > 4000 预算
        fs::write(repository.0.join("MSG.txt"), &huge).expect("write message file");
        git_output(&repository.0, &["commit", "--allow-empty", "-F", "MSG.txt"])
            .expect("huge commit");
        let page = start_repository_history_stream(&path, Some(50)).expect("graph stream");
        assert!(page.truncated, "oversized body must be flagged explicitly");
        assert!(page.notice.as_deref().unwrap_or_default().contains("截断"));
        let longest = page
            .commits
            .iter()
            .map(|commit| commit.message.chars().count())
            .max()
            .unwrap_or_default();
        assert!(
            longest <= HISTORY_MAX_MESSAGE_CHARS + 1,
            "message must be capped, got {longest}"
        );
    }

    #[test]
    fn history_byte_budget_defers_records_instead_of_dropping_them() {
        let repository = test_repository();
        let path = repository.0.to_string_lossy().to_string();
        let fat = "字节预算测试".repeat(1_500); // 每条 raw 记录 ~27KB，远超单页预算均摊
        for index in 0..150 {
            // -F 与 -m 互斥：标题写进消息文件首行，保证每条提交可区分。
            fs::write(
                repository.0.join("FAT.txt"),
                format!("肥记录 {index}\n\n{fat}\n"),
            )
            .expect("write fat body");
            git_output(&repository.0, &["commit", "--allow-empty", "-F", "FAT.txt"])
                .expect("fat commit");
        }
        let mut page = start_repository_history_stream(&path, Some(2_000)).expect("big first page");
        let mut total = page.commits.len();
        assert!(
            total < 150,
            "byte budget must cap the response below the full 151 commits, got {total}"
        );
        assert!(
            page.has_more,
            "budget stop must report continuation, not end"
        );
        while page.has_more {
            page = load_repository_history_next_page(&page.session_id, Some(2_000)).expect("cont");
            total += page.commits.len();
        }
        assert_eq!(
            total, 151,
            "every commit must arrive eventually: nothing dropped by budget"
        );
    }

    // ---------------------------------------------------------------------
    // W3-3 大仓库基准（#[ignore]：手动 `cargo test --release -- --ignored
    // --nocapture` 运行，用 git fast-import 现造上万提交临时仓库，出真实数字）
    // ---------------------------------------------------------------------

    fn commit_payload_bytes(commits: &[RepositoryCommit]) -> usize {
        commits
            .iter()
            .map(|commit| {
                commit.full_hash.len()
                    + commit.title.len()
                    + commit.message.len()
                    + commit.author.len()
                    + commit.email.len()
                    + commit.committer.len()
                    + commit.committer_email.len()
                    + commit.time.len()
                    + commit.author_time.len()
                    + commit.commit_time.len()
                    + commit.avatar.len()
                    + commit.color.len()
                    + commit.branches.iter().map(String::len).sum::<usize>()
                    + commit.parents.iter().map(String::len).sum::<usize>()
            })
            .sum()
    }

    /// 测试用：排空流式文件历史（替代已删除的旧 200 条硬上限单批接口）。
    fn drain_file_history(path: &str, file: &str) -> Vec<FileHistoryEntry> {
        let mut page =
            start_repository_file_history_stream(path, file, Some(500)).expect("start file stream");
        let mut entries = std::mem::take(&mut page.entries);
        while page.has_more {
            page = load_repository_file_history_next_page(&page.session_id, Some(500))
                .expect("file page");
            entries.append(&mut page.entries);
        }
        cancel_repository_history_stream(&page.session_id);
        entries
    }

    fn entry_payload_bytes(entries: &[FileHistoryEntry]) -> usize {
        entries
            .iter()
            .map(|entry| {
                entry.hash.len()
                    + entry.title.len()
                    + entry.message.len()
                    + entry.author.len()
                    + entry.email.len()
                    + entry.committer.len()
                    + entry.committer_email.len()
                    + entry.time.len()
                    + entry.commit_time.len()
                    + entry.parents.iter().map(String::len).sum::<usize>()
            })
            .sum()
    }

    /// fast-import 的 `data` 语法：`data <字节数> LF <原文> LF`（原文不带尾换行）。
    fn fi_data(writer: &mut impl Write, text: &str) {
        writeln!(writer, "data {}\n{}", text.len(), text).unwrap();
    }

    fn fi_blob(writer: &mut impl Write, mark_no: usize, text: &str) {
        writeln!(writer, "blob\nmark :{mark_no}").unwrap();
        // blob 记录在 data 内容后直接结束（不留空行）；commit 记录才以空行收尾。
        fi_data(writer, text);
    }

    #[allow(clippy::too_many_arguments)]
    fn fi_commit(
        writer: &mut impl Write,
        branch: &str,
        mark_no: usize,
        message: &str,
        from: Option<usize>,
        merge: Option<usize>,
        file_mark: usize,
        file_path: &str,
    ) {
        writeln!(writer, "commit {branch}\nmark :{mark_no}").unwrap();
        writeln!(
            writer,
            "committer Benchmark Bot <bench@example.com> 1760000000 +0800"
        )
        .unwrap();
        fi_data(writer, message);
        if let Some(parent) = from {
            writeln!(writer, "from :{parent}").unwrap();
        }
        if let Some(other) = merge {
            writeln!(writer, "merge :{other}").unwrap();
        }
        writeln!(writer, "M 100644 :{file_mark} {file_path}\n").unwrap();
    }

    /// `git fast-import` 生成线性主干 + 每 100 提交一次 feature 分支合并的夹具；
    /// 每个主干提交都改 f.txt，文件历史与提交数同规模，直接压测分页链路。
    fn fast_import_repository(path: &Path, count: usize) {
        let mut command = Command::new("git");
        command.arg("-C").arg(path).args(["fast-import", "--quiet"]);
        command.stdin(Stdio::piped());
        #[cfg(target_os = "windows")]
        command.creation_flags(0x08000000);
        let mut child = command.spawn().expect("spawn git fast-import");
        {
            use std::io::BufWriter;
            let mut writer = BufWriter::new(child.stdin.take().expect("fast-import stdin"));
            let mut mark: usize = 0;
            let mut alloc = || {
                mark += 1;
                mark
            };
            let mut main_tip: Option<usize> = None;
            for index in 0..count {
                let blob = alloc();
                let commit = alloc();
                fi_blob(&mut writer, blob, &format!("v{index} benchmark payload"));
                if index % 100 == 99 && index + 1 < count {
                    let feature_blob = alloc();
                    let feature_commit = alloc();
                    fi_blob(&mut writer, feature_blob, "feature payload");
                    // 每段 feature 从当时主干顶端重新开线；reset 记录以 `from` 行 +
                    // 恰好一个空行收尾（多一个空行会被当成空命令而崩溃）。
                    writeln!(
                        writer,
                        "reset refs/heads/feature\nfrom :{}\n",
                        main_tip.unwrap_or(0)
                    )
                    .unwrap();
                    fi_commit(
                        &mut writer,
                        "refs/heads/feature",
                        feature_commit,
                        &format!("feature {index:06}"),
                        main_tip,
                        None,
                        feature_blob,
                        "g.txt",
                    );
                    fi_commit(
                        &mut writer,
                        "refs/heads/main",
                        commit,
                        &format!("merge feature at {index:06}"),
                        main_tip,
                        Some(feature_commit),
                        blob,
                        "f.txt",
                    );
                } else {
                    fi_commit(
                        &mut writer,
                        "refs/heads/main",
                        commit,
                        &format!("c{index:06} 常规提交 benchmark"),
                        main_tip,
                        None,
                        blob,
                        "f.txt",
                    );
                }
                main_tip = Some(commit);
            }
            writer.flush().unwrap();
        }
        let status = child.wait().expect("wait fast-import");
        assert!(status.success(), "git fast-import failed");
    }

    #[test]
    #[ignore = "大仓库基准：cargo test --release -- --ignored --nocapture"]
    fn large_repository_history_stream_benchmark() {
        const COUNT: usize = 20_000;
        let base = unique_scratch_dir("bench");
        let repo = base.join("repository");
        fs::create_dir_all(&repo).expect("create bench repo dir");
        git_output(&repo, &["init"]).expect("git init");
        git_output(&repo, &["config", "user.name", "bench"]).expect("config name");
        git_output(&repo, &["config", "user.email", "bench@example.com"]).expect("config email");

        let build_start = std::time::Instant::now();
        fast_import_repository(&repo, COUNT);
        let total_head =
            git_output(&repo, &["rev-list", "--count", "--all"]).expect("count commits");
        let total: usize = total_head.trim().parse().expect("count");
        println!(
            "[bench] fixture: {total} commits built in {:?}",
            build_start.elapsed()
        );

        // ---- 改造前：单次批读模型（旧首次可读 = 2000 窗口；旧最深 = 20000） ----
        let old_first_start = std::time::Instant::now();
        let old_window = parse_commits(&repo, COMMIT_GRAPH_LIMIT);
        let old_first = old_first_start.elapsed();
        let old_first_bytes = commit_payload_bytes(&old_window);
        let old_deep_start = std::time::Instant::now();
        let old_deep = parse_commits(&repo, MAX_COMMIT_GRAPH_LIMIT);
        let old_deep_elapsed = old_deep_start.elapsed();
        let old_deep_bytes = commit_payload_bytes(&old_deep);
        println!(
            "[bench] OLD  single-read first window: {} commits in {old_first:?}, payload {old_first_bytes} bytes",
            old_window.len()
        );
        println!(
            "[bench] OLD  deepest ×5 expansion (20000 cap): {} commits in {old_deep_elapsed:?}, payload {old_deep_bytes} bytes — 超过 20000 条的历史永远读不到",
            old_deep.len()
        );

        // ---- 改造后：流式分页 ----
        let stream_start = std::time::Instant::now();
        let mut page = start_repository_history_stream(&repo.to_string_lossy(), Some(500))
            .expect("bench stream");
        let new_first = stream_start.elapsed();
        let first_page_count = page.commits.len();
        let first_page_payload = commit_payload_bytes(&page.commits);
        let mut total_count = page.commits.len();
        let mut max_page_bytes = page.page_bytes;
        let mut max_payload = first_page_payload;
        let mut pages = 1usize;
        let drain_start = std::time::Instant::now();
        while page.has_more {
            page =
                load_repository_history_next_page(&page.session_id, Some(500)).expect("bench page");
            total_count += page.commits.len();
            max_page_bytes = max_page_bytes.max(page.page_bytes);
            max_payload = max_payload.max(commit_payload_bytes(&page.commits));
            pages += 1;
        }
        let drain_elapsed = drain_start.elapsed();
        println!(
            "[bench] NEW  first page: {first_page_count} commits in {new_first:?}, payload {first_page_payload} bytes; all-page peak raw {max_page_bytes} / payload {max_payload} bytes"
        );
        println!(
            "[bench] NEW  full drain: {total_count} commits via {pages} pages in {drain_elapsed:?}; per-page avg {:?}",
            drain_elapsed / pages as u32
        );
        assert_eq!(total_count, total, "stream must cover the whole history");
        // 时钟断言不放进契约（机器噪声大）；这里断言确定性更强的载荷边界：
        // 有界首页必须显著小于旧 2000 条批读窗口，而全量覆盖不再有 20000 天花板。
        assert!(
            first_page_payload < old_first_bytes,
            "bounded first page ({first_page_payload}B) should be smaller than old 2000-window ({old_first_bytes}B)"
        );
        assert!(
            old_deep.len() < total,
            "old model hard-caps depth at MAX_COMMIT_GRAPH_LIMIT"
        );

        // ---- 规模线性度：半量仓库的首屏耗时对比（首屏只付一次启动成本） ----
        let half = base.join("half");
        fs::create_dir_all(&half).expect("create half dir");
        git_output(&half, &["init"]).expect("git init half");
        git_output(&half, &["config", "user.name", "bench"]).expect("config");
        git_output(&half, &["config", "user.email", "bench@example.com"]).expect("config");
        fast_import_repository(&half, COUNT / 4);
        let old_small_start = std::time::Instant::now();
        let old_small = parse_commits(&half, COMMIT_GRAPH_LIMIT);
        let old_small_elapsed = old_small_start.elapsed();
        let new_small_start = std::time::Instant::now();
        let new_small = start_repository_history_stream(&half.to_string_lossy(), Some(500))
            .expect("half stream");
        let new_small_elapsed = new_small_start.elapsed();
        println!(
            "[bench] SCALE 2k-repo OLD window({} commits): {old_small_elapsed:?}; NEW first page({} commits): {new_small_elapsed:?} — 首屏耗时不随仓库规模恶化",
            old_small.len(), new_small.commits.len()
        );
        cancel_repository_history_stream(&new_small.session_id);
        cancel_repository_history_stream(&page.session_id);

        // ---- 文件历史：流式全覆盖（旧 200 条硬上限单批接口已删除） ----
        let file_start = std::time::Instant::now();
        let mut file_page =
            start_repository_file_history_stream(&repo.to_string_lossy(), "f.txt", Some(500))
                .expect("file stream");
        let file_first = file_start.elapsed();
        let mut file_count = file_page.entries.len();
        let mut file_bytes = entry_payload_bytes(&file_page.entries);
        while file_page.has_more {
            file_page = load_repository_file_history_next_page(&file_page.session_id, Some(500))
                .expect("file page");
            file_count += file_page.entries.len();
            file_bytes = file_bytes.max(entry_payload_bytes(&file_page.entries));
        }
        let expected_file = git_output(
            &repo,
            &["log", "--all", "--follow", "--format=%H", "--", "f.txt"],
        )
        .expect("baseline file log")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
        println!(
            "[bench] FILE baseline full log: {expected_file} entries; stream drained {file_count} in pages of 500 (first page {file_first:?}, peak payload {file_bytes} bytes)"
        );
        assert_eq!(
            file_count, expected_file,
            "file history stream must equal the full --follow log"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
