//! GitHub 配置仓库同步引擎（绑定、安全拉取、校验推送与状态探测）。
//!
//! 遵循 ADR-0005，所有外部 `git` 命令调用统一收口在 [`CommandExecutor`] trait 边界之后，
//! 并在拉取远端更新前通过临时 staging 目录结合当前本机 `local.toml` 执行完整的
//! [`load_from_dir`] 校验，防止错误提交通过热重载破坏运行中的系统服务。

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::bootstrap::{CommandExecutor, CommandInvocation};
use crate::config::{LoadContext, load_from_dir};

/// 默认远端名称。
const DEFAULT_REMOTE: &str = "origin";
/// 默认配置仓库分支。
pub const DEFAULT_REPO_BRANCH: &str = "main";
/// 默认提交信息。
pub const DEFAULT_PUSH_COMMIT_MESSAGE: &str = "chore(config): sync pengj-env configuration";

/// 本机配置目录当前的 Git 仓库同步状态快照。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatusReport {
    pub config_dir: PathBuf,
    pub is_git_repo: bool,
    pub remote_url: Option<String>,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub dirty_files: Vec<String>,
    pub ahead: u32,
    pub behind: u32,
    pub local_toml_exists: bool,
    pub local_toml_ignored: bool,
    pub summary: String,
}

/// 单次仓库绑定、拉取或推送操作的执行与预演报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSyncReport {
    pub action: String,
    pub config_dir: PathBuf,
    pub remote_url: String,
    pub branch: String,
    pub before_commit: Option<String>,
    pub after_commit: Option<String>,
    pub validated_tasks: usize,
    pub changed_files: Vec<String>,
    pub dry_run: bool,
    pub summary: String,
}

/// 规范化 GitHub 简写（`owner/repo`）或完整 Git URL，并拒绝携带明文凭据的链接。
pub fn normalize_repo_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Process(String::from(
            "repository slug or URL cannot be empty",
        )));
    }

    // 严禁在持久化 remote URL 中内嵌明文账号密码或 Token
    if let Some(after_scheme) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        let authority = after_scheme.split('/').next().unwrap_or_default();
        if authority.contains('@') {
            return Err(CoreError::Process(String::from(
                "repository URL must not embed credentials; use credential helper instead",
            )));
        }
        if trimmed.starts_with("https://github.com/") && !trimmed.ends_with(".git") {
            return Ok(format!("{}.git", trimmed.trim_end_matches('/')));
        }
        return Ok(trimmed.to_owned());
    }

    if trimmed.starts_with("git@")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("file://")
    {
        return Ok(trimmed.to_owned());
    }

    // 支持直接传入本地路径（主要用于测试或内网裸仓库）
    if Path::new(trimmed).exists()
        || trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || (trimmed.len() >= 3 && trimmed.as_bytes()[1] == b':')
    {
        return Ok(trimmed.to_owned());
    }

    // 识别 `owner/repo` 简写并自动补全为 GitHub HTTPS 地址
    let mut parts = trimmed.split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    if parts.next().is_none()
        && !owner.is_empty()
        && !repo.is_empty()
        && is_valid_slug_segment(owner)
        && is_valid_slug_segment(repo.trim_end_matches(".git"))
    {
        let clean_repo = repo.trim_end_matches(".git");
        return Ok(format!("https://github.com/{owner}/{clean_repo}.git"));
    }

    Err(CoreError::Process(format!(
        "invalid repository specifier `{trimmed}` (expected `owner/repo` or Git URL)"
    )))
}

fn is_valid_slug_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// 探测指定配置目录的 Git 同步状态与 `local.toml` 忽略状态。
pub fn query_repo_status(config_dir: &Path, executor: &dyn CommandExecutor) -> RepoStatusReport {
    let local_toml_exists = config_dir.join("local.toml").exists();
    if !config_dir.join(".git").exists() {
        return RepoStatusReport {
            config_dir: config_dir.to_path_buf(),
            is_git_repo: false,
            remote_url: None,
            branch: None,
            head_commit: None,
            dirty_files: Vec::new(),
            ahead: 0,
            behind: 0,
            local_toml_exists,
            local_toml_ignored: false,
            summary: String::from("Not bound to a Git repository"),
        };
    }

    let remote_url = run_git_trim(config_dir, &["remote", "get-url", DEFAULT_REMOTE], executor);
    let branch = run_git_trim(config_dir, &["rev-parse", "--abbrev-ref", "HEAD"], executor);
    let head_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);

    let (ahead, behind, dirty_files) =
        match run_git(config_dir, &["status", "--porcelain=v1", "-b"], executor) {
            Ok(out) => parse_porcelain_status(&out),
            Err(_) => (0, 0, Vec::new()),
        };

    let local_toml_ignored = run_git(config_dir, &["check-ignore", "local.toml"], executor).is_ok();

    let branch_label = branch.as_deref().unwrap_or("detached");
    let commit_label = head_commit.as_deref().unwrap_or("none");
    let summary = if dirty_files.is_empty() && ahead == 0 && behind == 0 {
        format!("{branch_label} @ {commit_label} (clean)")
    } else {
        format!(
            "{branch_label} @ {commit_label} (dirty={}, ahead={ahead}, behind={behind})",
            dirty_files.len()
        )
    };

    RepoStatusReport {
        config_dir: config_dir.to_path_buf(),
        is_git_repo: true,
        remote_url,
        branch,
        head_commit,
        dirty_files,
        ahead,
        behind,
        local_toml_exists,
        local_toml_ignored,
        summary,
    }
}

/// 将指定配置目录绑定到目标 GitHub/Git 配置仓库，并在切换前执行临时目录配置校验。
pub fn bind_repo(
    config_dir: &Path,
    slug_or_url: &str,
    branch: &str,
    dry_run: bool,
    executor: &dyn CommandExecutor,
) -> Result<RepoSyncReport, CoreError> {
    let remote_url = normalize_repo_url(slug_or_url)?;
    let target_branch = if branch.trim().is_empty() {
        DEFAULT_REPO_BRANCH
    } else {
        branch.trim()
    };
    let before_commit = if config_dir.join(".git").exists() {
        run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor)
    } else {
        None
    };

    if dry_run {
        return Ok(RepoSyncReport {
            action: String::from("bind"),
            config_dir: config_dir.to_path_buf(),
            remote_url: remote_url.clone(),
            branch: target_branch.to_owned(),
            before_commit,
            after_commit: None,
            validated_tasks: 0,
            changed_files: Vec::new(),
            dry_run: true,
            summary: format!(
                "Dry-run: would bind `{}` to `{remote_url}` ({target_branch})",
                config_dir.display()
            ),
        });
    }

    fs::create_dir_all(config_dir)?;
    ensure_git_safe_directory(config_dir, executor);

    if !config_dir.join(".git").exists() {
        run_git(config_dir, &["init", "-b", target_branch], executor)?;
    }

    if run_git(config_dir, &["remote", "get-url", DEFAULT_REMOTE], executor).is_ok() {
        run_git(
            config_dir,
            &["remote", "set-url", DEFAULT_REMOTE, &remote_url],
            executor,
        )?;
    } else {
        run_git(
            config_dir,
            &["remote", "add", DEFAULT_REMOTE, &remote_url],
            executor,
        )?;
    }

    let refspec = format!("{target_branch}:refs/remotes/{DEFAULT_REMOTE}/{target_branch}");
    run_git(
        config_dir,
        &["fetch", "--prune", DEFAULT_REMOTE, &refspec],
        executor,
    )?;

    let upstream_ref = format!("{DEFAULT_REMOTE}/{target_branch}");
    let validated_tasks = validate_ref_in_staging(config_dir, &upstream_ref, executor)?;

    run_git(
        config_dir,
        &["checkout", "-f", "-B", target_branch, &upstream_ref],
        executor,
    )?;
    run_git(
        config_dir,
        &["branch", "--set-upstream-to", &upstream_ref, target_branch],
        executor,
    )?;

    let after_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);
    let summary = format!(
        "Bound to {remote_url} ({target_branch} @ {}, {validated_tasks} active task(s))",
        after_commit.as_deref().unwrap_or("unknown")
    );

    Ok(RepoSyncReport {
        action: String::from("bind"),
        config_dir: config_dir.to_path_buf(),
        remote_url,
        branch: target_branch.to_owned(),
        before_commit,
        after_commit,
        validated_tasks,
        changed_files: Vec::new(),
        dry_run: false,
        summary,
    })
}

/// 从远端安全拉取配置更新：先在临时 staging 目录结合当前 `local.toml` 校验通过，再快进合并。
pub fn pull_repo(
    config_dir: &Path,
    dry_run: bool,
    executor: &dyn CommandExecutor,
) -> Result<RepoSyncReport, CoreError> {
    if !config_dir.join(".git").exists() {
        return Err(CoreError::Process(format!(
            "`{}` is not bound to a Git repository; run `pengj-env repo bind <owner/repo>` first",
            config_dir.display()
        )));
    }

    ensure_git_safe_directory(config_dir, executor);
    let remote_url = run_git_trim(config_dir, &["remote", "get-url", DEFAULT_REMOTE], executor)
        .ok_or_else(|| CoreError::Process(String::from("git remote `origin` is not configured")))?;
    let branch = run_git_trim(config_dir, &["rev-parse", "--abbrev-ref", "HEAD"], executor)
        .unwrap_or_else(|| String::from(DEFAULT_REPO_BRANCH));
    let before_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);

    run_git(config_dir, &["fetch", "--prune", DEFAULT_REMOTE], executor)?;
    let upstream_ref = format!("{DEFAULT_REMOTE}/{branch}");
    let target_commit = run_git_trim(
        config_dir,
        &["rev-parse", "--short", &upstream_ref],
        executor,
    );
    let changed_files = run_git(
        config_dir,
        &["diff", "--name-only", "HEAD", &upstream_ref],
        executor,
    )
    .map(|out| {
        out.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();

    // 无论是否 dry-run，均先在临时目录结合本机 local.toml 校验目标提交
    let validated_tasks = validate_ref_in_staging(config_dir, &upstream_ref, executor)?;

    if dry_run {
        let summary = if before_commit == target_commit {
            format!(
                "Already up to date ({branch} @ {}, {validated_tasks} active task(s))",
                before_commit.as_deref().unwrap_or("unknown")
            )
        } else {
            format!(
                "Preview pull: {} -> {} ({} file(s), {validated_tasks} validated task(s))",
                before_commit.as_deref().unwrap_or("none"),
                target_commit.as_deref().unwrap_or("unknown"),
                changed_files.len()
            )
        };
        return Ok(RepoSyncReport {
            action: String::from("pull"),
            config_dir: config_dir.to_path_buf(),
            remote_url,
            branch,
            before_commit,
            after_commit: target_commit,
            validated_tasks,
            changed_files,
            dry_run: true,
            summary,
        });
    }

    run_git(config_dir, &["merge", "--ff-only", &upstream_ref], executor)?;
    let after_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);
    let summary = if before_commit == after_commit {
        format!(
            "Already up to date ({branch} @ {}, {validated_tasks} active task(s))",
            after_commit.as_deref().unwrap_or("unknown")
        )
    } else {
        format!(
            "Pulled {} -> {} ({} file(s), {validated_tasks} validated task(s))",
            before_commit.as_deref().unwrap_or("none"),
            after_commit.as_deref().unwrap_or("unknown"),
            changed_files.len()
        )
    };

    Ok(RepoSyncReport {
        action: String::from("pull"),
        config_dir: config_dir.to_path_buf(),
        remote_url,
        branch,
        before_commit,
        after_commit,
        validated_tasks,
        changed_files,
        dry_run: false,
        summary,
    })
}

/// 校验当前配置并通过 Git 提交推送共享配置变更（禁止提交 `local.toml`）。
pub fn push_repo(
    config_dir: &Path,
    message: &str,
    dry_run: bool,
    executor: &dyn CommandExecutor,
) -> Result<RepoSyncReport, CoreError> {
    if !config_dir.join(".git").exists() {
        return Err(CoreError::Process(format!(
            "`{}` is not bound to a Git repository; run `pengj-env repo bind <owner/repo>` first",
            config_dir.display()
        )));
    }

    ensure_git_safe_directory(config_dir, executor);
    let loaded = load_from_dir(&LoadContext::from_host(
        config_dir.to_path_buf(),
        config_dir.to_path_buf(),
    ))?;
    let validated_tasks = loaded.tasks.len();

    let remote_url = run_git_trim(config_dir, &["remote", "get-url", DEFAULT_REMOTE], executor)
        .ok_or_else(|| CoreError::Process(String::from("git remote `origin` is not configured")))?;
    let branch = run_git_trim(config_dir, &["rev-parse", "--abbrev-ref", "HEAD"], executor)
        .unwrap_or_else(|| String::from(DEFAULT_REPO_BRANCH));
    let before_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);

    let status_out = run_git(config_dir, &["status", "--porcelain=v1", "-b"], executor)?;
    let (ahead, _behind, dirty_files) = parse_porcelain_status(&status_out);

    // 安全守卫：拒绝将 local.toml 纳入版本控制
    if dirty_files
        .iter()
        .any(|f| f.eq_ignore_ascii_case("local.toml"))
    {
        return Err(CoreError::Process(String::from(
            "refusing to push `local.toml`; ensure `local.toml` is listed in `.gitignore`",
        )));
    }

    if dry_run {
        let summary = if dirty_files.is_empty() && ahead == 0 {
            format!(
                "Nothing to push ({branch} @ {})",
                before_commit.as_deref().unwrap_or("unknown")
            )
        } else {
            format!(
                "Preview push: {} dirty file(s), ahead={ahead} ({validated_tasks} validated task(s))",
                dirty_files.len()
            )
        };
        return Ok(RepoSyncReport {
            action: String::from("push"),
            config_dir: config_dir.to_path_buf(),
            remote_url,
            branch,
            before_commit: before_commit.clone(),
            after_commit: before_commit,
            validated_tasks,
            changed_files: dirty_files,
            dry_run: true,
            summary,
        });
    }

    if !dirty_files.is_empty() {
        run_git(config_dir, &["add", "-A"], executor)?;
        let commit_msg = if message.trim().is_empty() {
            DEFAULT_PUSH_COMMIT_MESSAGE
        } else {
            message.trim()
        };
        run_git(config_dir, &["commit", "-m", commit_msg], executor)?;
    }

    if !dirty_files.is_empty() || ahead > 0 {
        run_git(config_dir, &["push", DEFAULT_REMOTE, "HEAD"], executor)?;
    }

    let after_commit = run_git_trim(config_dir, &["rev-parse", "--short", "HEAD"], executor);
    let summary = if dirty_files.is_empty() && ahead == 0 {
        format!(
            "Nothing to push ({branch} @ {})",
            after_commit.as_deref().unwrap_or("unknown")
        )
    } else {
        format!(
            "Pushed {} -> {} ({} file(s), {validated_tasks} validated task(s))",
            before_commit.as_deref().unwrap_or("none"),
            after_commit.as_deref().unwrap_or("unknown"),
            dirty_files.len()
        )
    };

    Ok(RepoSyncReport {
        action: String::from("push"),
        config_dir: config_dir.to_path_buf(),
        remote_url,
        branch,
        before_commit,
        after_commit,
        validated_tasks,
        changed_files: dirty_files,
        dry_run: false,
        summary,
    })
}

/// 在临时目录检出目标 Git 引用并复制当前 `local.toml`，执行完整的配置加载与变量展开校验。
fn validate_ref_in_staging(
    config_dir: &Path,
    git_ref: &str,
    executor: &dyn CommandExecutor,
) -> Result<usize, CoreError> {
    let stage = tempfile::Builder::new()
        .prefix("pengj-env-repo-stage-")
        .tempdir()?;
    let stage_path = stage.path();
    let dir_str = config_dir.to_string_lossy().into_owned();
    let stage_str = stage_path.to_string_lossy().into_owned();

    // 先解析目标引用的精确提交哈希，再在临时仓库按 SHA 检出，兼容尚无本地分支的初次绑定场景
    let target_sha = run_git_trim(config_dir, &["rev-parse", git_ref], executor)
        .ok_or_else(|| CoreError::Process(format!("failed to resolve git ref `{git_ref}`")))?;
    let _ = stage_str;
    run_git(stage_path, &["init", "--quiet"], executor)?;
    run_git(
        stage_path,
        &[
            "fetch",
            "--quiet",
            "--depth",
            "1",
            dir_str.as_str(),
            target_sha.as_str(),
        ],
        executor,
    )?;
    run_git(stage_path, &["checkout", "--quiet", "FETCH_HEAD"], executor)?;

    let local_toml = config_dir.join("local.toml");
    if local_toml.exists() {
        fs::copy(&local_toml, stage_path.join("local.toml"))?;
    }

    let loaded = load_from_dir(&LoadContext::from_host(
        stage_path.to_path_buf(),
        stage_path.to_path_buf(),
    ))?;
    // 检查展开结果中是否残留未解析的 `${...}` 变量占位符
    for task in &loaded.tasks {
        if task.command.contains("${") {
            return Err(CoreError::Process(format!(
                "task `{}` command contains unexpanded variable placeholder: {}",
                task.name, task.command
            )));
        }
        for arg in &task.args {
            if arg.contains("${") {
                return Err(CoreError::Process(format!(
                    "task `{}` arg contains unexpanded variable placeholder: {arg}",
                    task.name
                )));
            }
        }
    }

    Ok(loaded.tasks.len())
}

/// 幂等登记 Git `safe.directory`，避免 Windows `LocalSystem` 与普通用户跨身份操作报 dubious ownership。
fn ensure_git_safe_directory(config_dir: &Path, executor: &dyn CommandExecutor) {
    let normalized = config_dir.to_string_lossy().replace('\\', "/");
    let check_sys =
        CommandInvocation::new("git", ["config", "--system", "--get-all", "safe.directory"]);
    if let Ok(out) = executor.run(&check_sys)
        && out.stdout.lines().any(|l| l.trim() == normalized)
    {
        return;
    }
    let add_sys = CommandInvocation::new(
        "git",
        ["config", "--system", "--add", "safe.directory", &normalized],
    );
    if executor.run(&add_sys).is_ok() {
        return;
    }
    // 非管理员环境降级到 --global
    let check_global =
        CommandInvocation::new("git", ["config", "--global", "--get-all", "safe.directory"]);
    if let Ok(out) = executor.run(&check_global)
        && out.stdout.lines().any(|l| l.trim() == normalized)
    {
        return;
    }
    let _ = executor.run(&CommandInvocation::new(
        "git",
        ["config", "--global", "--add", "safe.directory", &normalized],
    ));
}

fn run_git(dir: &Path, args: &[&str], executor: &dyn CommandExecutor) -> Result<String, CoreError> {
    let dir_str = dir.to_string_lossy().into_owned();
    let safe_dir = dir_str.replace('\\', "/");
    let mut full_args = Vec::with_capacity(args.len() + 4);
    full_args.push(String::from("-c"));
    full_args.push(format!("safe.directory={safe_dir}"));
    full_args.push(String::from("-C"));
    full_args.push(dir_str);
    full_args.extend(args.iter().map(|s| (*s).to_owned()));
    let cmd = CommandInvocation::new("git", full_args);
    executor.run(&cmd).map(|out| out.stdout)
}

fn run_git_trim(dir: &Path, args: &[&str], executor: &dyn CommandExecutor) -> Option<String> {
    run_git(dir, args, executor)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// 解析 `git status --porcelain=v1 -b` 输出，提取 ahead/behind 计数与变更文件列表。
fn parse_porcelain_status(output: &str) -> (u32, u32, Vec<String>) {
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut dirty = Vec::new();

    for line in output.lines() {
        if let Some(header) = line.strip_prefix("## ") {
            if let Some(bracket_start) = header.find('[')
                && let Some(bracket_end) = header[bracket_start + 1..].find(']')
            {
                let meta = &header[bracket_start + 1..bracket_start + 1 + bracket_end];
                for part in meta.split(',') {
                    let p = part.trim();
                    if let Some(val) = p.strip_prefix("ahead ") {
                        ahead = val.trim().parse().unwrap_or(0);
                    } else if let Some(val) = p.strip_prefix("behind ") {
                        behind = val.trim().parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        if line.len() >= 4 {
            let path_part = line[3..].trim();
            if !path_part.is_empty() {
                dirty.push(path_part.to_owned());
            }
        }
    }

    (ahead, behind, dirty)
}

#[cfg(test)]
mod tests {
    use super::{
        bind_repo, normalize_repo_url, parse_porcelain_status, pull_repo, push_repo,
        query_repo_status,
    };
    use crate::bootstrap::{CommandExecutor, CommandInvocation, SystemCommandExecutor};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn normalize_repo_url_handles_slug_https_and_rejects_credentials() {
        assert_eq!(
            normalize_repo_url("pengjiaxusz/pengj-env-config").unwrap(),
            "https://github.com/pengjiaxusz/pengj-env-config.git"
        );
        assert_eq!(
            normalize_repo_url("https://github.com/pengjiaxusz/pengj-env-config").unwrap(),
            "https://github.com/pengjiaxusz/pengj-env-config.git"
        );
        assert_eq!(
            normalize_repo_url("git@github.com:pengjiaxusz/pengj-env-config.git").unwrap(),
            "git@github.com:pengjiaxusz/pengj-env-config.git"
        );
        assert!(normalize_repo_url("https://user:secret@github.com/a/b.git").is_err());
        assert!(normalize_repo_url("").is_err());
    }

    #[test]
    fn parse_porcelain_status_extracts_ahead_behind_and_dirty_files() {
        let sample =
            "## main...origin/main [ahead 2, behind 1]\n M config.d/dagu.toml\n?? new.toml\n";
        let (ahead, behind, dirty) = parse_porcelain_status(sample);
        assert_eq!(ahead, 2);
        assert_eq!(behind, 1);
        assert_eq!(dirty, vec!["config.d/dagu.toml", "new.toml"]);
    }

    #[test]
    fn local_bare_repo_bind_pull_reject_bad_and_push_end_to_end() {
        let exec = SystemCommandExecutor;
        // 若测试环境缺少 git，则直接跳过
        if exec
            .run(&CommandInvocation::new("git", ["--version"]))
            .is_err()
        {
            return;
        }

        let tmp = tempdir().unwrap();
        let bare = tmp.path().join("remote.git");
        let seed = tmp.path().join("seed");
        let host_cfg = tmp.path().join("host-cfg");

        exec.run(&CommandInvocation::new(
            "git",
            ["init", "--bare", "-b", "main", bare.to_str().unwrap()],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["clone", bare.to_str().unwrap(), seed.to_str().unwrap()],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "config", "user.name", "Test"],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            [
                "-C",
                seed.to_str().unwrap(),
                "config",
                "user.email",
                "test@example.com",
            ],
        ))
        .unwrap();

        fs::write(seed.join(".gitignore"), "local.toml\n").unwrap();
        fs::create_dir_all(seed.join("config.d")).unwrap();
        fs::write(
            seed.join("config.d/demo.toml"),
            "[[tasks]]\nname = \"demo\"\ncommand = \"${DEMO_BIN}\"\nkind = \"oneshot_script\"\n",
        )
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "add", "-A"],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "commit", "-m", "init"],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "push", "-u", "origin", "main"],
        ))
        .unwrap();

        // 预先写入本机 local.toml
        fs::create_dir_all(&host_cfg).unwrap();
        fs::write(host_cfg.join("local.toml"), "[vars]\nDEMO_BIN = \"echo\"\n").unwrap();

        let bound = bind_repo(&host_cfg, bare.to_str().unwrap(), "main", false, &exec).unwrap();
        assert_eq!(bound.validated_tasks, 1);

        let st = query_repo_status(&host_cfg, &exec);
        assert!(st.is_git_repo);
        assert!(st.local_toml_exists);
        assert!(st.local_toml_ignored);
        assert!(st.dirty_files.is_empty());

        // 远端推送破坏性未展开变量，pull 必须在 staging 阶段拦截且不污染工作区
        fs::write(
            seed.join("config.d/demo.toml"),
            "[[tasks]]\nname = \"demo\"\ncommand = \"${MISSING_VAR}\"\nkind = \"oneshot_script\"\n",
        )
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "commit", "-am", "broken"],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "push", "origin", "main"],
        ))
        .unwrap();
        assert!(pull_repo(&host_cfg, false, &exec).is_err());

        // 远端修复配置后，pull 应校验通过并快进
        fs::write(
            seed.join("config.d/demo.toml"),
            "[[tasks]]\nname = \"demo\"\ncommand = \"${DEMO_BIN}\"\nargs = [\"ok\"]\nkind = \"oneshot_script\"\n",
        )
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "commit", "-am", "fix"],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            ["-C", seed.to_str().unwrap(), "push", "origin", "main"],
        ))
        .unwrap();
        let pulled = pull_repo(&host_cfg, false, &exec).unwrap();
        assert_eq!(pulled.validated_tasks, 1);
        assert!(pulled.changed_files.iter().any(|f| f.contains("demo.toml")));

        // 配置本机 git 作者后测试 push
        exec.run(&CommandInvocation::new(
            "git",
            [
                "-C",
                host_cfg.to_str().unwrap(),
                "config",
                "user.name",
                "Host",
            ],
        ))
        .unwrap();
        exec.run(&CommandInvocation::new(
            "git",
            [
                "-C",
                host_cfg.to_str().unwrap(),
                "config",
                "user.email",
                "host@example.com",
            ],
        ))
        .unwrap();
        fs::write(host_cfg.join("README.md"), "# demo\n").unwrap();
        let pushed = push_repo(&host_cfg, "docs: add readme", false, &exec).unwrap();
        assert_eq!(pushed.validated_tasks, 1);
        assert_eq!(pushed.changed_files, vec!["README.md"]);
    }
}
