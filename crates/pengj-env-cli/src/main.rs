//! `pengj-env` 跨 Windows 与 Linux 的统一命令行与运行时入口。

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

mod windows_scm;

use pengj_env_core::bootstrap::{
    BootstrapExecutionReport, BootstrapMode, BootstrapOptions, BootstrapStatusReport,
    SystemCommandExecutor, execute_install, execute_start, execute_stop, execute_uninstall,
    query_bootstrap_status,
};
use pengj_env_core::broker::{
    CallerIdentity, ElevationBroker, SystemElevatedLauncher, current_principal_id,
    load_or_create_ipc_token, read_ipc_token,
};
use pengj_env_core::config::{LoadContext, load_from_dir};
use pengj_env_core::env_sync::{
    EnvChangeKind, EnvScope, EnvSyncPlan, EnvSyncReport, SystemEnvStore, apply_env_sync,
    import_legacy_yaml_to_toml, plan_env_sync,
};
use pengj_env_core::ipc::{
    IpcRequest, IpcResponse, default_ipc_endpoint, dispatch_agent_request,
    dispatch_service_request, send_ipc_request, spawn_ipc_server,
};
use pengj_env_core::log_rotator::read_tail_lines;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_core::repo_sync::{
    DEFAULT_PUSH_COMMIT_MESSAGE, DEFAULT_REPO_BRANCH, RepoStatusReport, RepoSyncReport, bind_repo,
    pull_repo, push_repo, query_repo_status,
};
use pengj_env_core::runtime::AgentRuntime;
use pengj_env_core::shims::{
    DiscoveryReport, ShimActionKind, ShimSyncReport, SystemShimBackend, apply_shim_sync,
    discover_apps,
};
use pengj_env_core::updater::{
    DEFAULT_GITHUB_REPO, SelfUpdateOptions, SelfUpdateReport, SystemArchiveExtractor,
    SystemReleaseTransport, check_for_update, current_release_target, execute_self_update,
};

/// 常驻 Agent/Service 主循环的单步调度间隔。
const AGENT_STEP_INTERVAL: Duration = Duration::from_millis(50);

/// 支持的一级子命令及其参数。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Status {
        config_dir: Option<PathBuf>,
        ipc: Option<String>,
        json: bool,
    },
    Validate {
        config_dir: Option<PathBuf>,
    },
    Plan {
        config_dir: Option<PathBuf>,
        json: bool,
    },
    Logs {
        task: String,
        lines: usize,
        state_dir: Option<PathBuf>,
        ipc: Option<String>,
    },
    Restart {
        task: String,
        ipc: Option<String>,
    },
    Stop {
        task: String,
        ipc: Option<String>,
    },
    Reload {
        ipc: Option<String>,
    },
    Shutdown {
        ipc: Option<String>,
    },
    LaunchElevated {
        task: String,
        ipc: Option<String>,
    },
    Install {
        dry_run: bool,
        mode: BootstrapMode,
        root: Option<PathBuf>,
        json: bool,
        user: Option<String>,
    },
    Uninstall {
        dry_run: bool,
        mode: BootstrapMode,
        root: Option<PathBuf>,
        json: bool,
    },
    BootstrapStatus {
        root: Option<PathBuf>,
        json: bool,
    },
    BootstrapStart {
        dry_run: bool,
        mode: BootstrapMode,
        root: Option<PathBuf>,
        json: bool,
    },
    BootstrapStop {
        dry_run: bool,
        mode: BootstrapMode,
        root: Option<PathBuf>,
        json: bool,
    },
    Service {
        config_dir: Option<PathBuf>,
        system_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        ipc: Option<String>,
    },
    Agent {
        config_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        ipc: Option<String>,
    },
    Ui {
        args: Vec<String>,
    },
    CheckUpdate {
        json: bool,
    },
    SelfUpdate {
        version: Option<String>,
        force: bool,
        dry_run: bool,
        restart: bool,
        ipc: Option<String>,
    },
    EnvPlan {
        config_dir: Option<PathBuf>,
        scope: EnvScope,
        json: bool,
    },
    EnvSync {
        config_dir: Option<PathBuf>,
        scope: EnvScope,
        dry_run: bool,
        json: bool,
    },
    EnvImport {
        yaml_path: PathBuf,
    },
    ShimsScan {
        config_dir: Option<PathBuf>,
        explain: bool,
        json: bool,
    },
    ShimsSync {
        config_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        dry_run: bool,
        json: bool,
    },
    RepoStatus {
        config_dir: Option<PathBuf>,
        json: bool,
    },
    RepoBind {
        target: String,
        branch: String,
        config_dir: Option<PathBuf>,
        dry_run: bool,
        json: bool,
    },
    RepoPull {
        config_dir: Option<PathBuf>,
        dry_run: bool,
        reload: bool,
        ipc: Option<String>,
        json: bool,
    },
    RepoPush {
        message: String,
        config_dir: Option<PathBuf>,
        dry_run: bool,
        json: bool,
    },
    Doctor,
}

/// 解析命令行参数为内部子命令结构。
fn parse_command(args: &[&str]) -> Result<Command, String> {
    let Some(&head) = args.first() else {
        return Ok(Command::Help);
    };
    let rest = &args[1..];

    match head {
        "help" | "-h" | "--help" => Ok(Command::Help),
        "version" | "-V" | "--version" => Ok(Command::Version),
        "status" => {
            let (config_dir, ipc, json) = parse_status_flags(rest)?;
            Ok(Command::Status {
                config_dir,
                ipc,
                json,
            })
        }
        "validate" => {
            let (config_dir, _) = parse_config_and_json_flags(rest)?;
            Ok(Command::Validate { config_dir })
        }
        "plan" => {
            let (config_dir, json) = parse_config_and_json_flags(rest)?;
            Ok(Command::Plan { config_dir, json })
        }
        "logs" => parse_logs_flags(rest),
        "restart" => {
            let (task, ipc) = parse_task_ipc_flags("restart", rest)?;
            Ok(Command::Restart { task, ipc })
        }
        "stop" => {
            let (task, ipc) = parse_task_ipc_flags("stop", rest)?;
            Ok(Command::Stop { task, ipc })
        }
        "reload" => {
            let ipc = parse_optional_ipc_flag(rest)?;
            Ok(Command::Reload { ipc })
        }
        "shutdown" => {
            let ipc = parse_optional_ipc_flag(rest)?;
            Ok(Command::Shutdown { ipc })
        }
        "launch-elevated" => {
            let (task, ipc) = parse_task_ipc_flags("launch-elevated", rest)?;
            Ok(Command::LaunchElevated { task, ipc })
        }
        "install" => {
            let flags = parse_bootstrap_flags(rest)?;
            Ok(Command::Install {
                dry_run: flags.dry_run,
                mode: flags.mode,
                root: flags.root,
                json: flags.json,
                user: flags.user,
            })
        }
        "uninstall" => {
            let flags = parse_bootstrap_flags(rest)?;
            Ok(Command::Uninstall {
                dry_run: flags.dry_run,
                mode: flags.mode,
                root: flags.root,
                json: flags.json,
            })
        }
        "bootstrap" => parse_bootstrap_subcommand(rest),
        "service" => parse_service_flags(rest),
        "agent" => {
            let (config_dir, state_dir, ipc) = parse_agent_flags(rest)?;
            Ok(Command::Agent {
                config_dir,
                state_dir,
                ipc,
            })
        }
        "ui" => Ok(Command::Ui {
            args: rest.iter().map(|s| (*s).to_string()).collect(),
        }),
        "check-update" => parse_check_update_flags(rest),
        "self" => parse_self_subcommand(rest),
        "env" => parse_env_subcommand(rest),
        "shims" => parse_shims_subcommand(rest),
        "repo" => parse_repo_subcommand(rest),
        "doctor" => Ok(Command::Doctor),
        other => Err(format!("unknown subcommand: {other}")),
    }
}

/// 解析 `pengj-env repo <status|bind|pull|push>` 子命令参数。
fn parse_repo_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "repo requires a subcommand: status, bind, pull, or push",
        ));
    };
    let rest = &args[1..];
    match sub {
        "status" => {
            let (config_dir, json) = parse_config_and_json_flags(rest)?;
            Ok(Command::RepoStatus { config_dir, json })
        }
        "bind" => {
            let mut target: Option<String> = None;
            let mut branch = String::from(DEFAULT_REPO_BRANCH);
            let mut config_dir = None;
            let mut dry_run = false;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--branch" | "-b" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--branch requires a branch name"))?;
                        branch = (*val).to_owned();
                        i += 2;
                    }
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown flag: {other}"));
                    }
                    positional => {
                        if target.is_some() {
                            return Err(format!("unexpected argument: {positional}"));
                        }
                        target = Some((*positional).to_owned());
                        i += 1;
                    }
                }
            }
            let target = target
                .ok_or_else(|| String::from("repo bind requires `<owner/repo>` or a Git URL"))?;
            Ok(Command::RepoBind {
                target,
                branch,
                config_dir,
                dry_run,
                json,
            })
        }
        "pull" => {
            let mut config_dir = None;
            let mut dry_run = false;
            let mut reload = true;
            let mut ipc = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--ipc" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                        ipc = Some((*val).to_owned());
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--no-reload" => {
                        reload = false;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            Ok(Command::RepoPull {
                config_dir,
                dry_run,
                reload,
                ipc,
                json,
            })
        }
        "push" => {
            let mut message = String::from(DEFAULT_PUSH_COMMIT_MESSAGE);
            let mut config_dir = None;
            let mut dry_run = false;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "-m" | "--message" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--message requires a commit message"))?;
                        message = (*val).to_owned();
                        i += 2;
                    }
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            Ok(Command::RepoPush {
                message,
                config_dir,
                dry_run,
                json,
            })
        }
        other => Err(format!(
            "unknown repo subcommand `{other}` (expected: status, bind, pull, push)"
        )),
    }
}

fn parse_status_flags(args: &[&str]) -> Result<(Option<PathBuf>, Option<String>, bool), String> {
    let mut config_dir = None;
    let mut ipc = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--config" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--config requires a directory path"))?;
                config_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok((config_dir, ipc, json))
}

fn parse_config_and_json_flags(args: &[&str]) -> Result<(Option<PathBuf>, bool), String> {
    let mut config_dir = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--config" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--config requires a directory path"))?;
                config_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok((config_dir, json))
}

fn parse_logs_flags(args: &[&str]) -> Result<Command, String> {
    let Some(&task) = args.first() else {
        return Err(String::from("logs requires a <task> name"));
    };
    let mut lines = 50usize;
    let mut state_dir = None;
    let mut ipc = None;
    let mut i = 1;
    while i < args.len() {
        match args[i] {
            "--lines" | "-n" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--lines requires an integer"))?;
                lines = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --lines value: {raw}"))?;
                i += 2;
            }
            "--state-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                state_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other => return Err(format!("unknown flag for logs: {other}")),
        }
    }
    Ok(Command::Logs {
        task: task.to_string(),
        lines,
        state_dir,
        ipc,
    })
}

fn parse_task_ipc_flags(cmd_name: &str, args: &[&str]) -> Result<(String, Option<String>), String> {
    let mut task: Option<String> = None;
    let mut ipc = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag for {cmd_name}: {other}"));
            }
            positional => {
                if task.is_some() {
                    return Err(format!(
                        "unexpected extra argument for {cmd_name}: {positional}"
                    ));
                }
                task = Some(positional.to_string());
                i += 1;
            }
        }
    }
    let task = task.ok_or_else(|| format!("{cmd_name} requires a <task> name"))?;
    Ok((task, ipc))
}

fn parse_optional_ipc_flag(args: &[&str]) -> Result<Option<String>, String> {
    let mut ipc = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(ipc)
}

fn parse_service_flags(args: &[&str]) -> Result<Command, String> {
    let mut config_dir = None;
    let mut system_dir = None;
    let mut state_dir = None;
    let mut ipc = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--config" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--config requires a directory path"))?;
                config_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--system-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--system-dir requires a directory path"))?;
                system_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--state-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                state_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other => return Err(format!("unknown flag for service: {other}")),
        }
    }
    Ok(Command::Service {
        config_dir,
        system_dir,
        state_dir,
        ipc,
    })
}

type AgentFlags = (Option<PathBuf>, Option<PathBuf>, Option<String>);

fn parse_agent_flags(args: &[&str]) -> Result<AgentFlags, String> {
    let mut config_dir = None;
    let mut state_dir = None;
    let mut ipc = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--config" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--config requires a directory path"))?;
                config_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--state-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                state_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other => return Err(format!("unknown flag for agent: {other}")),
        }
    }
    Ok((config_dir, state_dir, ipc))
}

struct BootstrapFlags {
    dry_run: bool,
    mode: BootstrapMode,
    root: Option<PathBuf>,
    json: bool,
    user: Option<String>,
}

fn parse_bootstrap_flags(args: &[&str]) -> Result<BootstrapFlags, String> {
    let mut dry_run = false;
    let mut mode = BootstrapMode::User;
    let mut root = None;
    let mut json = false;
    let mut user = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--system" => {
                mode = BootstrapMode::System;
                i += 1;
            }
            "--mode" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--mode requires user|system|both"))?;
                mode = BootstrapMode::parse_mode(val)?;
                i += 2;
            }
            "--root" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--root requires a directory path"))?;
                root = Some(PathBuf::from(val));
                i += 2;
            }
            "--user" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--user requires a username"))?;
                user = Some((*val).to_string());
                i += 2;
            }
            "--json" => {
                json = true;
                i += 1;
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(BootstrapFlags {
        dry_run,
        mode,
        root,
        json,
        user,
    })
}

fn parse_bootstrap_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "bootstrap requires a subcommand: status, start, or stop",
        ));
    };
    let rest = &args[1..];
    match sub {
        "status" => {
            let mut root = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--root" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--root requires a directory path"))?;
                        root = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for bootstrap status: {other}")),
                }
            }
            Ok(Command::BootstrapStatus { root, json })
        }
        "start" => {
            let flags = parse_bootstrap_flags(rest)?;
            Ok(Command::BootstrapStart {
                dry_run: flags.dry_run,
                mode: flags.mode,
                root: flags.root,
                json: flags.json,
            })
        }
        "stop" => {
            let flags = parse_bootstrap_flags(rest)?;
            Ok(Command::BootstrapStop {
                dry_run: flags.dry_run,
                mode: flags.mode,
                root: flags.root,
                json: flags.json,
            })
        }
        other => Err(format!(
            "unknown bootstrap subcommand: {other} (expected: status, start, or stop)"
        )),
    }
}

fn parse_check_update_flags(args: &[&str]) -> Result<Command, String> {
    let mut json = false;
    for &arg in args {
        match arg {
            "--json" => json = true,
            other => return Err(format!("unknown flag for check-update: {other}")),
        }
    }
    Ok(Command::CheckUpdate { json })
}

fn parse_self_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from("self requires a subcommand: update"));
    };
    if sub != "update" {
        return Err(format!("unknown self subcommand: {sub} (expected: update)"));
    }
    let mut version = None;
    let mut force = false;
    let mut dry_run = false;
    let mut restart = false;
    let mut ipc = None;
    let mut i = 1;
    while i < args.len() {
        match args[i] {
            "--version" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--version requires a version or tag"))?;
                version = Some((*val).to_string());
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--restart" => {
                restart = true;
                i += 1;
            }
            "--ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--ipc requires an endpoint"))?;
                ipc = Some((*val).to_string());
                i += 2;
            }
            other => return Err(format!("unknown flag for self update: {other}")),
        }
    }
    Ok(Command::SelfUpdate {
        version,
        force,
        dry_run,
        restart,
        ipc,
    })
}

fn parse_env_scope_value(raw: &str) -> Result<EnvScope, String> {
    match raw {
        "user" => Ok(EnvScope::User),
        "system" => Ok(EnvScope::System),
        "all" => Ok(EnvScope::All),
        other => Err(format!(
            "invalid --scope value `{other}` (expected: user, system, or all)"
        )),
    }
}

fn parse_env_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "env requires a subcommand: plan, sync, or import",
        ));
    };
    let rest = &args[1..];
    match sub {
        "plan" => {
            let mut config_dir = None;
            let mut scope = EnvScope::All;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--scope" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--scope requires user|system|all"))?;
                        scope = parse_env_scope_value(val)?;
                        i += 2;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for env plan: {other}")),
                }
            }
            Ok(Command::EnvPlan {
                config_dir,
                scope,
                json,
            })
        }
        "sync" => {
            let mut config_dir = None;
            let mut scope = EnvScope::All;
            let mut dry_run = false;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--scope" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--scope requires user|system|all"))?;
                        scope = parse_env_scope_value(val)?;
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for env sync: {other}")),
                }
            }
            Ok(Command::EnvSync {
                config_dir,
                scope,
                dry_run,
                json,
            })
        }
        "import" => {
            let Some(&path) = rest.first() else {
                return Err(String::from("env import requires a <yaml-file> path"));
            };
            if rest.len() > 1 {
                return Err(format!(
                    "unexpected extra argument for env import: {}",
                    rest[1]
                ));
            }
            Ok(Command::EnvImport {
                yaml_path: PathBuf::from(path),
            })
        }
        other => Err(format!(
            "unknown env subcommand: {other} (expected: plan, sync, or import)"
        )),
    }
}

fn parse_shims_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from("shims requires a subcommand: scan or sync"));
    };
    let rest = &args[1..];
    match sub {
        "scan" => {
            let mut config_dir = None;
            let mut explain = false;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--explain" => {
                        explain = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for shims scan: {other}")),
                }
            }
            Ok(Command::ShimsScan {
                config_dir,
                explain,
                json,
            })
        }
        "sync" => {
            let mut config_dir = None;
            let mut state_dir = None;
            let mut dry_run = false;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--config" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--config requires a directory path"))?;
                        config_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--state-dir" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                        state_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--dry-run" => {
                        dry_run = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for shims sync: {other}")),
                }
            }
            Ok(Command::ShimsSync {
                config_dir,
                state_dir,
                dry_run,
                json,
            })
        }
        other => Err(format!(
            "unknown shims subcommand: {other} (expected: scan or sync)"
        )),
    }
}

fn format_env_plan(plan: &EnvSyncPlan, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(plan).map_err(|e| e.to_string());
    }
    let mut lines = vec![format!(
        "env plan (platform={:?} scope={:?} changes={} unchanged={}):",
        plan.platform,
        plan.scope_filter,
        plan.changes.len(),
        plan.unchanged_count
    )];
    for ch in &plan.changes {
        let tag = match ch.kind {
            EnvChangeKind::Add => "ADD",
            EnvChangeKind::Update => "SET",
            EnvChangeKind::UpdatePath => "PATH",
            EnvChangeKind::RemoveShadow => "DEL-SHADOW",
        };
        let detail = ch.new_value.as_deref().unwrap_or("<removed>");
        lines.push(format!(
            "- [{tag}][{}] {} = {detail}",
            ch.scope.as_str(),
            ch.key
        ));
    }
    for warn in &plan.warnings {
        lines.push(format!("warning: {warn}"));
    }
    Ok(lines.join(
        "
",
    ))
}

fn format_env_report(report: &EnvSyncReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let mode = if report.dry_run { " (dry-run)" } else { "" };
    let mut out = format!(
        "env sync{mode}: applied={} broadcasted={}
",
        report.applied_count, report.broadcasted
    );
    out.push_str(&format_env_plan(&report.plan, false)?);
    Ok(out)
}

fn format_discovery_report(
    report: &DiscoveryReport,
    explain: bool,
    json: bool,
) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let mut lines = vec![format!(
        "shims scan: {} app(s) across {} root(s)",
        report.apps.len(),
        report.roots.len()
    )];
    for app in &report.apps {
        lines.push(format!(
            "- {} -> {} (score={})",
            app.shim_name,
            app.executable.display(),
            app.score
        ));
        if explain {
            if !app.reasons.is_empty() {
                lines.push(format!("    reasons: {}", app.reasons.join(", ")));
            }
            for ru in &app.runner_ups {
                lines.push(format!(
                    "    runner-up: {} (score={}, {})",
                    ru.path.display(),
                    ru.total,
                    ru.reasons.join(", ")
                ));
            }
        }
    }
    for warn in &report.warnings {
        lines.push(format!("warning: {warn}"));
    }
    Ok(lines.join(
        "
",
    ))
}

fn format_shims_report(report: &ShimSyncReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let mode = if report.dry_run { " (dry-run)" } else { "" };
    let mut lines = vec![format!(
        "shims sync{mode} (output={} type={:?}): create={} update={} remove={} keep={} skip={}",
        report.plan.output_dir.display(),
        report.plan.launcher_type,
        report.created,
        report.updated,
        report.removed,
        report.kept,
        report.skipped
    )];
    for item in &report.plan.items {
        let tag = match item.action {
            ShimActionKind::Create => "CREATE",
            ShimActionKind::Update => "UPDATE",
            ShimActionKind::Remove => "REMOVE",
            ShimActionKind::Keep => "KEEP",
            ShimActionKind::SkipStartMenu => "SKIP",
        };
        lines.push(format!("- [{tag}] {} ({})", item.file_name, item.reason));
    }
    for warn in &report.plan.warnings {
        lines.push(format!("warning: {warn}"));
    }
    Ok(lines.join(
        "
",
    ))
}

/// 返回命令行帮助文案。
fn usage() -> &'static str {
    "pengj-env - Cross-platform environment orchestrator\n\
     \n\
     USAGE:\n\
       pengj-env <COMMAND> [OPTIONS]\n\
     \n\
     COMMANDS:\n\
       status [--config <dir>] [--ipc <endpoint>] [--json]\n\
                                                     Show live agent status or offline config view\n\
       validate [--config <dir>]                     Validate config.toml, config.d/*.toml, and DAG\n\
       plan [--config <dir>] [--json]                Print topologically ordered startup plan\n\
       logs <task> [--lines N] [--state-dir <dir>] [--ipc <endpoint>]\n\
                                                     Show live or offline rotated logs for a task\n\
       restart <task> [--ipc <endpoint>]             Restart a managed task in the running agent\n\
       stop <task> [--ipc <endpoint>]                Stop a managed task in the running agent\n\
       reload [--ipc <endpoint>]                     Trigger hot reload in the running agent\n\
       shutdown [--ipc <endpoint>]                   Gracefully stop the running agent\n\
       launch-elevated <task> [--ipc <endpoint>]\n\
                                                     Delegate an allowlisted elevated task to service\n\
       install [--dry-run] [--system] [--user <name>] [--root <dir>] [--json]\n\
                                                     Install or preview OS service/agent bootstrap\n\
       uninstall [--dry-run] [--system] [--root <dir>] [--json]\n\
                                                     Remove or preview OS service/agent bootstrap\n\
       service [--config <dir>] [--system-dir <dir>] [--state-dir <dir>] [--ipc <endpoint>]\n\
                                                     Run system-scoped background service with broker\n\
       agent [--config <dir>] [--state-dir <dir>] [--ipc <endpoint>]\n\
                                                     Run user-scoped session agent loop with IPC\n\
       ui                                            Launch desktop UI shell (unbound-ui)\n\
       check-update [--json]                         Check GitHub Releases for a newer version\n\
       self update [--version <tag>] [--force] [--dry-run] [--restart]\n\
                                                     Verify SHA-256 and atomically upgrade binaries\n\
       env plan [--config <dir>] [--scope user|system|all] [--json]\n\
                                                     Preview declarative [env] changes and PATH cleanup\n\
       env sync [--config <dir>] [--scope user|system|all] [--dry-run] [--json]\n\
                                                     Apply declarative [env] variables and PATH cleanup\n\
       env import <yaml-file>                        Convert legacy environment_variables.yaml to TOML\n\
       shims scan [--config <dir>] [--explain] [--json]\n\
                                                     Discover portable app executables with PE scoring\n\
       shims sync [--config <dir>] [--state-dir <dir>] [--dry-run] [--json]\n\
                                                     Incrementally reconcile managed shims and shortcuts\n\
       doctor                                        Verify host environment readiness\n\
       version                                       Print version information\n\
       help                                          Print this help message"
}

/// 向运行中的 Agent 或 Service 发送控制命令并格式化响应。
fn send_control_command(
    default_scope: &str,
    ipc: Option<String>,
    req: IpcRequest,
) -> Result<String, String> {
    let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint(default_scope));
    let resp = send_ipc_request(&endpoint, &req)
        .map_err(|e| format!("failed to contact {default_scope} at {endpoint}: {e}"))?;
    match resp {
        IpcResponse::Ack { message } => Ok(message),
        IpcResponse::Error { code, message } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected IPC response: {other:?}")),
    }
}

/// 格式化原生开机引导安装/卸载报告（纯文本或 JSON）。
fn format_bootstrap_report(
    action: &str,
    report: &BootstrapExecutionReport,
    json: bool,
) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let dry = if report.dry_run { " (dry-run)" } else { "" };
    let mut lines = vec![format!(
        "{action} plan{dry} (platform={:?}, mode={}):",
        report.platform,
        report.mode.as_str()
    )];
    for path in &report.written_files {
        lines.push(format!("- write: {}", path.display()));
    }
    for path in &report.removed_files {
        lines.push(format!("- remove: {}", path.display()));
    }
    for cmd in &report.commands {
        lines.push(format!("- run: {} {}", cmd.program, cmd.args.join(" ")));
    }
    Ok(lines.join("\n"))
}

/// 格式化双模式开机引导的当前安装与运行状态（纯文本或 JSON）。
fn format_bootstrap_status(report: &BootstrapStatusReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let fmt_row = |label: &str, unit: &pengj_env_core::bootstrap::BootstrapUnitStatus| {
        format!(
            "- {label} ({}): installed={} running={} ({})",
            unit.unit_name, unit.installed, unit.running, unit.detail
        )
    };
    Ok(format!(
        "bootstrap status (platform={:?}):\n{}\n{}",
        report.platform,
        fmt_row("user", &report.user),
        fmt_row("system", &report.system)
    ))
}

/// 运行 System 作用域常驻服务主循环（可由 Windows SCM 或命令行前台驱动）。
fn run_service_loop(
    cfg_dir: PathBuf,
    system_dir: Option<PathBuf>,
    st_dir: PathBuf,
    endpoint: String,
    stop: Arc<AtomicBool>,
) -> Result<String, String> {
    let log_dir = st_dir.join("logs");
    let token = load_or_create_ipc_token(&st_dir).map_err(|e| e.to_string())?;
    let ctx = LoadContext::from_host(cfg_dir, st_dir.clone());
    let handle = AgentRuntime::new_system(ctx, system_dir, st_dir)
        .map_err(|e| e.to_string())?
        .into_handle();
    let principal = current_principal_id();
    let broker = Arc::new(ElevationBroker::new(
        principal.clone(),
        SystemElevatedLauncher::with_log_dir(log_dir),
    ));
    let caller = CallerIdentity {
        principal_id: principal,
    };

    let ipc_handle = handle.clone();
    let ipc_broker = Arc::clone(&broker);
    let ipc_stop = Arc::clone(&stop);
    let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> = Arc::new(move |req| {
        dispatch_service_request(
            &ipc_handle,
            &ipc_broker,
            &caller,
            Some(token.as_str()),
            req,
            &ipc_stop,
        )
    });

    let server =
        spawn_ipc_server(&endpoint, handler, Arc::clone(&stop)).map_err(|e| e.to_string())?;
    let bound = server.bound_endpoint().to_string();

    while !stop.load(Ordering::SeqCst) {
        if let Err(err) = handle.step() {
            eprintln!("warning: service step failed: {err}");
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(AGENT_STEP_INTERVAL);
    }

    let _ = handle.shutdown_daemons();
    server.join();
    Ok(format!("service stopped gracefully (ipc={bound})"))
}

/// 执行对应子命令并返回标准输出文本。
fn execute(command: Command) -> Result<String, String> {
    let backend = HostBackend;
    let caps = backend.capabilities();
    let paths = backend.default_paths();

    match command {
        Command::Help => Ok(usage().to_string()),
        Command::Version => Ok(format!("pengj-env {}", env!("CARGO_PKG_VERSION"))),
        Command::Status {
            config_dir,
            ipc,
            json,
        } => {
            let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));
            match send_ipc_request(&endpoint, &IpcRequest::Status) {
                Ok(IpcResponse::Status { tasks }) => {
                    if json {
                        let payload = serde_json::json!({
                            "mode": "live",
                            "backend": backend.name(),
                            "capabilities": caps,
                            "ipc": endpoint,
                            "task_count": tasks.len(),
                            "tasks": tasks,
                        });
                        return serde_json::to_string_pretty(&payload).map_err(|e| e.to_string());
                    }
                    let mut lines = vec![format!(
                        "mode=live platform={:?} backend={} ipc={} tasks={}",
                        caps.platform,
                        backend.name(),
                        endpoint,
                        tasks.len()
                    )];
                    for task in &tasks {
                        let pid = task
                            .pid
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| String::from("-"));
                        lines.push(format!(
                            "- {} state={:?} kind={:?} pid={} restarts={}",
                            task.name, task.state, task.kind, pid, task.restart_count
                        ));
                    }
                    return Ok(lines.join("\n"));
                }
                Ok(IpcResponse::Error { code, message }) => {
                    return Err(format!("{code}: {message}"));
                }
                Ok(_) | Err(_) => {}
            }

            // 本机 Agent 未运行或无法连接时，优雅回退至离线配置视图
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir.clone(), paths.state_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            if json {
                let payload = serde_json::json!({
                    "mode": "offline",
                    "backend": backend.name(),
                    "capabilities": caps,
                    "config_dir": cfg_dir,
                    "ipc_user": default_ipc_endpoint("agent"),
                    "ipc_system": default_ipc_endpoint("service"),
                    "task_count": loaded.tasks.len(),
                });
                return serde_json::to_string_pretty(&payload).map_err(|e| e.to_string());
            }
            Ok(format!(
                "platform={:?} backend={} system_service={} user_agent={} elevated_broker={} tasks={}",
                caps.platform,
                backend.name(),
                caps.supports_system_service,
                caps.supports_user_agent,
                caps.supports_elevated_broker,
                loaded.tasks.len()
            ))
        }
        Command::Validate { config_dir } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir, paths.state_dir);
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            Ok(format!(
                "config valid: {} active task(s), strict_elevated_acl={}",
                loaded.tasks.len(),
                loaded.runtime.strict_elevated_acl
            ))
        }
        Command::Plan { config_dir, json } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir, paths.state_dir);
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            if json {
                let items: Vec<_> = loaded
                    .tasks
                    .iter()
                    .map(|t| {
                        serde_json::json!({
                            "name": t.name,
                            "kind": t.kind,
                            "scope": t.scope,
                            "privilege": t.privilege,
                            "fingerprint": t.fingerprint(),
                        })
                    })
                    .collect();
                return serde_json::to_string_pretty(&items).map_err(|e| e.to_string());
            }
            if loaded.tasks.is_empty() {
                return Ok(String::from("startup plan is empty"));
            }
            let lines: Vec<String> = loaded
                .tasks
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    format!(
                        "{}. {} [kind={:?} scope={:?} priv={:?} fp={}]",
                        i + 1,
                        t.name,
                        t.kind,
                        t.scope,
                        t.privilege,
                        t.fingerprint().as_str()
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        Command::Logs {
            task,
            lines,
            state_dir,
            ipc,
        } => {
            let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));
            let req = IpcRequest::Logs {
                task: task.clone(),
                lines,
            };
            match send_ipc_request(&endpoint, &req) {
                Ok(IpcResponse::Logs {
                    task: resp_task,
                    lines: content,
                }) => {
                    if content.is_empty() {
                        return Ok(format!("no logs found for `{resp_task}`"));
                    }
                    return Ok(content.join("\n"));
                }
                Ok(IpcResponse::Error { code, message }) => {
                    return Err(format!("{code}: {message}"));
                }
                Ok(_) | Err(_) => {}
            }

            // 本机 Agent 不可连时，优雅回退至本地日志文件尾部读取
            let base = state_dir.unwrap_or(paths.state_dir);
            let log_path = base.join("logs").join(format!("{task}.log"));
            let content = read_tail_lines(&log_path, lines).map_err(|e| e.to_string())?;
            if content.is_empty() {
                Ok(format!("no logs found for `{task}`"))
            } else {
                Ok(content.join("\n"))
            }
        }
        Command::Restart { task, ipc } => {
            send_control_command("agent", ipc, IpcRequest::Restart { task })
        }
        Command::Stop { task, ipc } => {
            send_control_command("agent", ipc, IpcRequest::Stop { task })
        }
        Command::Reload { ipc } => send_control_command("agent", ipc, IpcRequest::Reload),
        Command::Shutdown { ipc } => send_control_command("agent", ipc, IpcRequest::Shutdown),
        Command::LaunchElevated { task, ipc } => {
            let auth_token = read_ipc_token(&paths.state_dir);
            send_control_command(
                "service",
                ipc,
                IpcRequest::LaunchElevated { task, auth_token },
            )
        }
        Command::Install {
            dry_run,
            mode,
            root,
            json,
            user,
        } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let opts = BootstrapOptions {
                binary_path: exe,
                mode,
                dry_run,
                root_override: root,
                config_dir: None,
                state_dir: None,
                target_user: user,
            };
            let executor = SystemCommandExecutor;
            let report =
                execute_install(caps.platform, &opts, &executor).map_err(|e| e.to_string())?;
            format_bootstrap_report("install", &report, json)
        }
        Command::Uninstall {
            dry_run,
            mode,
            root,
            json,
        } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let opts = BootstrapOptions {
                binary_path: exe,
                mode,
                dry_run,
                root_override: root,
                config_dir: None,
                state_dir: None,
                target_user: None,
            };
            let executor = SystemCommandExecutor;
            let report =
                execute_uninstall(caps.platform, &opts, &executor).map_err(|e| e.to_string())?;
            format_bootstrap_report("uninstall", &report, json)
        }
        Command::BootstrapStatus { root, json } => {
            let executor = SystemCommandExecutor;
            let report = query_bootstrap_status(caps.platform, root.as_deref(), &executor);
            format_bootstrap_status(&report, json)
        }
        Command::BootstrapStart {
            dry_run,
            mode,
            root,
            json,
        } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let opts = BootstrapOptions {
                binary_path: exe,
                mode,
                dry_run,
                root_override: root,
                config_dir: None,
                state_dir: None,
                target_user: None,
            };
            let executor = SystemCommandExecutor;
            let report =
                execute_start(caps.platform, &opts, &executor).map_err(|e| e.to_string())?;
            format_bootstrap_report("bootstrap start", &report, json)
        }
        Command::BootstrapStop {
            dry_run,
            mode,
            root,
            json,
        } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let opts = BootstrapOptions {
                binary_path: exe,
                mode,
                dry_run,
                root_override: root,
                config_dir: None,
                state_dir: None,
                target_user: None,
            };
            let executor = SystemCommandExecutor;
            let report =
                execute_stop(caps.platform, &opts, &executor).map_err(|e| e.to_string())?;
            format_bootstrap_report("bootstrap stop", &report, json)
        }
        Command::Service {
            config_dir,
            system_dir,
            state_dir,
            ipc,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("service"));

            let scm_cfg = cfg_dir.clone();
            let scm_sys = system_dir.clone();
            let scm_st = st_dir.clone();
            let scm_ep = endpoint.clone();
            match windows_scm::try_run_as_windows_service(move |stop| {
                run_service_loop(scm_cfg, scm_sys, scm_st, scm_ep, stop).map(|_| ())
            })? {
                windows_scm::ScmLaunchOutcome::HandledByScm => Ok(format!(
                    "service stopped gracefully via SCM (ipc={endpoint})"
                )),
                windows_scm::ScmLaunchOutcome::NotStartedByScm => {
                    let stop = Arc::new(AtomicBool::new(false));
                    run_service_loop(cfg_dir, system_dir, st_dir, endpoint, stop)
                }
            }
        }
        Command::Agent {
            config_dir,
            state_dir,
            ipc,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));

            let ctx = LoadContext::from_host(cfg_dir, st_dir.clone());
            let handle = AgentRuntime::new(ctx, st_dir)
                .map_err(|e| e.to_string())?
                .into_handle();
            let stop = Arc::new(AtomicBool::new(false));

            let ipc_handle = handle.clone();
            let ipc_stop = Arc::clone(&stop);
            let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> =
                Arc::new(move |req| dispatch_agent_request(&ipc_handle, req, &ipc_stop));

            let server = spawn_ipc_server(&endpoint, handler, Arc::clone(&stop))
                .map_err(|e| e.to_string())?;
            let bound = server.bound_endpoint().to_string();

            while !stop.load(Ordering::SeqCst) {
                if let Err(err) = handle.step() {
                    eprintln!("warning: agent step failed: {err}");
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(AGENT_STEP_INTERVAL);
            }

            let _ = handle.shutdown_daemons();
            server.join();
            Ok(format!("agent stopped gracefully (ipc={bound})"))
        }
        Command::Ui { args } => launch_gui_binary(&args),
        Command::CheckUpdate { json } => {
            let result = check_for_update(
                &SystemReleaseTransport,
                DEFAULT_GITHUB_REPO,
                env!("CARGO_PKG_VERSION"),
            )
            .map_err(|e| e.to_string())?;
            if json {
                serde_json::to_string_pretty(&result).map_err(|e| e.to_string())
            } else if result.update_available {
                Ok(format!(
                    "update available: {} -> {} ({})\nrun `pengj-env self update` to upgrade",
                    result.current, result.latest, result.release_url
                ))
            } else {
                Ok(format!(
                    "pengj-env {} is up to date (latest: {})",
                    result.current, result.latest
                ))
            }
        }
        Command::SelfUpdate {
            version,
            force,
            dry_run,
            restart,
            ipc,
        } => {
            let exe = env::current_exe()
                .map_err(|e| format!("failed to locate current executable: {e}"))?;
            let install_dir = exe
                .parent()
                .ok_or_else(|| String::from("cannot determine installation directory"))?
                .to_path_buf();
            let target = current_release_target().map_err(|e| e.to_string())?;
            let report = execute_self_update(
                &SystemReleaseTransport,
                &SystemArchiveExtractor,
                target,
                &SelfUpdateOptions {
                    repo: String::from(DEFAULT_GITHUB_REPO),
                    current_version: String::from(env!("CARGO_PKG_VERSION")),
                    target_version: version,
                    force,
                    dry_run,
                    install_dir,
                },
            )
            .map_err(|e| e.to_string())?;
            let agent_endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));
            let service_endpoint = default_ipc_endpoint("service");
            Ok(finalize_self_update_output(
                &report,
                restart,
                &agent_endpoint,
                &service_endpoint,
            ))
        }
        Command::EnvPlan {
            config_dir,
            scope,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir, paths.state_dir);
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let store = SystemEnvStore::new();
            let plan = plan_env_sync(&loaded.env, &loaded.expansion_vars, scope, &store)
                .map_err(|e| e.to_string())?;
            format_env_plan(&plan, json)
        }
        Command::EnvSync {
            config_dir,
            scope,
            dry_run,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir, paths.state_dir);
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let store = SystemEnvStore::new();
            let report =
                apply_env_sync(&loaded.env, &loaded.expansion_vars, scope, dry_run, &store)
                    .map_err(|e| e.to_string())?;
            format_env_report(&report, json)
        }
        Command::EnvImport { yaml_path } => {
            let raw = std::fs::read_to_string(&yaml_path)
                .map_err(|e| format!("failed to read `{}`: {e}", yaml_path.display()))?;
            import_legacy_yaml_to_toml(&raw).map_err(|e| e.to_string())
        }
        Command::ShimsScan {
            config_dir,
            explain,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir, paths.state_dir);
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let report = discover_apps(&loaded.shims, &loaded.expansion_vars, caps.platform)
                .map_err(|e| e.to_string())?;
            format_discovery_report(&report, explain, json)
        }
        Command::ShimsSync {
            config_dir,
            state_dir,
            dry_run,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let ctx = LoadContext::from_host(cfg_dir, st_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let shim_backend = SystemShimBackend::new();
            let report = apply_shim_sync(
                &loaded.shims,
                &loaded.expansion_vars,
                &st_dir,
                dry_run,
                &shim_backend,
            )
            .map_err(|e| e.to_string())?;
            format_shims_report(&report, json)
        }
        Command::RepoStatus { config_dir, json } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let executor = SystemCommandExecutor;
            let report = query_repo_status(&cfg_dir, &executor);
            format_repo_status(&report, json)
        }
        Command::RepoBind {
            target,
            branch,
            config_dir,
            dry_run,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let executor = SystemCommandExecutor;
            let report = bind_repo(&cfg_dir, &target, &branch, dry_run, &executor)
                .map_err(|e| e.to_string())?;
            format_repo_sync(&report, json)
        }
        Command::RepoPull {
            config_dir,
            dry_run,
            reload,
            ipc,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let executor = SystemCommandExecutor;
            let report = pull_repo(&cfg_dir, dry_run, &executor).map_err(|e| e.to_string())?;
            if reload && !dry_run {
                let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));
                let _ = send_ipc_request(&endpoint, &IpcRequest::Reload);
                let svc_ep = default_ipc_endpoint("service");
                if svc_ep != endpoint {
                    let _ = send_ipc_request(&svc_ep, &IpcRequest::Reload);
                }
            }
            format_repo_sync(&report, json)
        }
        Command::RepoPush {
            message,
            config_dir,
            dry_run,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let executor = SystemCommandExecutor;
            let report =
                push_repo(&cfg_dir, &message, dry_run, &executor).map_err(|e| e.to_string())?;
            format_repo_sync(&report, json)
        }
        Command::Doctor => Ok(format!(
            "doctor ok: backend={} config_dir={} state_dir={}",
            backend.name(),
            paths.config_dir.display(),
            paths.state_dir.display()
        )),
    }
}

/// 格式化 `pengj-env repo status` 输出。
fn format_repo_status(report: &RepoStatusReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let mut lines = vec![format!("repo status: {}", report.summary)];
    lines.push(format!("  config_dir: {}", report.config_dir.display()));
    if let Some(remote) = &report.remote_url {
        lines.push(format!("  remote: {remote}"));
    }
    lines.push(format!(
        "  local.toml: exists={} ignored={}",
        report.local_toml_exists, report.local_toml_ignored
    ));
    if !report.dirty_files.is_empty() {
        lines.push(format!("  dirty: {}", report.dirty_files.join(", ")));
    }
    Ok(lines.join("\n"))
}

/// 格式化 `pengj-env repo bind/pull/push` 输出。
fn format_repo_sync(report: &RepoSyncReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    Ok(report.summary.clone())
}

/// 按平台查找与 `pengj-env` 同目录的独立桌面二进制 `pengj-env-gui`，找不到时回退 PATH 名称。
fn resolve_gui_binary(current_exe: Option<&Path>) -> PathBuf {
    let bin_name = if cfg!(target_os = "windows") {
        "pengj-env-gui.exe"
    } else {
        "pengj-env-gui"
    };
    if let Some(exe) = current_exe
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(bin_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(bin_name)
}

/// 按需拉起独立桌面二进制 `pengj-env-gui` 并透传全部参数（ADR-0006）。
fn launch_gui_binary(pass_args: &[String]) -> Result<String, String> {
    let current = env::current_exe().ok();
    let gui_bin = resolve_gui_binary(current.as_deref());
    let output = std::process::Command::new(&gui_bin)
        .args(pass_args)
        .output()
        .map_err(|err| {
            format!(
                "failed to launch desktop client `{}`: {err} (build with `cargo build -p pengj-env-ui --bin pengj-env-gui`)",
                gui_bin.display()
            )
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(if stderr.is_empty() {
            format!("pengj-env-gui exited with status {}", output.status)
        } else {
            stderr
        })
    }
}

/// 根据自更新报告与后台运行态生成最终输出；默认不打断运行中的 Agent/Service，
/// 若传入 `--restart` 则向在线的用户态 Agent 发送优雅关闭信号以便拉起新版本。
fn finalize_self_update_output(
    report: &SelfUpdateReport,
    restart: bool,
    agent_endpoint: &str,
    service_endpoint: &str,
) -> String {
    if report.skipped_up_to_date {
        return format!(
            "pengj-env {} is already up to date (target: {})",
            report.current_version, report.target_tag
        );
    }
    if report.dry_run {
        return format!(
            "dry-run: would update pengj-env {} -> {} in {} (asset={}, files={})",
            report.current_version,
            report.target_tag,
            report.install_dir.display(),
            report.asset_name,
            report.replaced_files.join(", ")
        );
    }

    let mut lines = vec![format!(
        "updated pengj-env {} -> {} in {} (files={}, sha256={})",
        report.current_version,
        report.target_tag,
        report.install_dir.display(),
        report.replaced_files.join(", "),
        report.sha256.as_deref().unwrap_or("<none>")
    )];

    let agent_online = send_ipc_request(agent_endpoint, &IpcRequest::Status).is_ok();
    let service_online = send_ipc_request(service_endpoint, &IpcRequest::Status).is_ok();

    if agent_online {
        if restart {
            match send_ipc_request(agent_endpoint, &IpcRequest::Shutdown) {
                Ok(IpcResponse::Ack { .. }) => lines.push(String::from(
                    "restarted running agent (sent graceful shutdown; supervisor/login session will launch the new binary)",
                )),
                Ok(IpcResponse::Error { code, message }) => lines.push(format!(
                    "warning: failed to restart running agent ({code}: {message})"
                )),
                Ok(_) => lines.push(String::from(
                    "warning: unexpected IPC response while restarting agent",
                )),
                Err(err) => lines.push(format!(
                    "warning: failed to contact running agent for restart: {err}"
                )),
            }
        } else {
            lines.push(String::from(
                "note: running user agent detected; restart it to activate the new version (or re-run with --restart)",
            ));
        }
    }

    if service_online {
        lines.push(String::from(
            "note: running system service detected; restart the system service with elevated privileges to activate the new version",
        ));
    }

    lines.join("\n")
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();

    match parse_command(&arg_refs).and_then(execute) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn short_echo_command_toml() -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "command = \"cmd\"\nargs = [\"/C\", \"echo ok\"]"
        }
        #[cfg(not(target_os = "windows"))]
        {
            "command = \"sh\"\nargs = [\"-c\", \"echo ok\"]"
        }
    }

    #[test]
    fn parses_all_cli_subcommands_and_flags() {
        assert_eq!(parse_command(&[]), Ok(Command::Help));
        assert_eq!(parse_command(&["--version"]), Ok(Command::Version));
        assert_eq!(
            parse_command(&[
                "status",
                "--config",
                "/tmp/cfg",
                "--ipc",
                "tcp://127.0.0.1:41234",
                "--json"
            ]),
            Ok(Command::Status {
                config_dir: Some(PathBuf::from("/tmp/cfg")),
                ipc: Some(String::from("tcp://127.0.0.1:41234")),
                json: true,
            })
        );
        assert_eq!(
            parse_command(&["validate", "--config", "/tmp/cfg"]),
            Ok(Command::Validate {
                config_dir: Some(PathBuf::from("/tmp/cfg"))
            })
        );
        assert_eq!(
            parse_command(&[
                "logs",
                "example-daemon",
                "--lines",
                "20",
                "--ipc",
                "tcp://127.0.0.1:41234"
            ]),
            Ok(Command::Logs {
                task: String::from("example-daemon"),
                lines: 20,
                state_dir: None,
                ipc: Some(String::from("tcp://127.0.0.1:41234")),
            })
        );
        assert_eq!(
            parse_command(&["restart", "example-daemon", "--ipc", "tcp://127.0.0.1:9001"]),
            Ok(Command::Restart {
                task: String::from("example-daemon"),
                ipc: Some(String::from("tcp://127.0.0.1:9001")),
            })
        );
        assert_eq!(
            parse_command(&["stop", "example-daemon"]),
            Ok(Command::Stop {
                task: String::from("example-daemon"),
                ipc: None,
            })
        );
        assert_eq!(
            parse_command(&["reload", "--ipc", "tcp://127.0.0.1:9001"]),
            Ok(Command::Reload {
                ipc: Some(String::from("tcp://127.0.0.1:9001")),
            })
        );
        assert_eq!(
            parse_command(&["shutdown", "--ipc", "tcp://127.0.0.1:9001"]),
            Ok(Command::Shutdown {
                ipc: Some(String::from("tcp://127.0.0.1:9001")),
            })
        );
        assert_eq!(
            parse_command(&[
                "launch-elevated",
                "example-admin",
                "--ipc",
                "tcp://127.0.0.1:9002"
            ]),
            Ok(Command::LaunchElevated {
                task: String::from("example-admin"),
                ipc: Some(String::from("tcp://127.0.0.1:9002")),
            })
        );
        assert_eq!(
            parse_command(&["launch-elevated", "example-admin"]),
            Ok(Command::LaunchElevated {
                task: String::from("example-admin"),
                ipc: None,
            })
        );
        assert_eq!(
            parse_command(&[
                "install",
                "--dry-run",
                "--system",
                "--root",
                "/tmp/root",
                "--json"
            ]),
            Ok(Command::Install {
                dry_run: true,
                mode: BootstrapMode::System,
                root: Some(PathBuf::from("/tmp/root")),
                json: true,
                user: None,
            })
        );
        assert_eq!(
            parse_command(&["install", "--mode", "both", "--dry-run"]),
            Ok(Command::Install {
                dry_run: true,
                mode: BootstrapMode::Both,
                root: None,
                json: false,
                user: None,
            })
        );
        assert_eq!(
            parse_command(&[
                "install",
                "--mode",
                "user",
                "--user",
                "Development",
                "--dry-run"
            ]),
            Ok(Command::Install {
                dry_run: true,
                mode: BootstrapMode::User,
                root: None,
                json: false,
                user: Some(String::from("Development")),
            })
        );
        assert!(parse_command(&["install", "--user"]).is_err());
        assert_eq!(
            parse_command(&["uninstall", "--dry-run", "--root", "/tmp/root"]),
            Ok(Command::Uninstall {
                dry_run: true,
                mode: BootstrapMode::User,
                root: Some(PathBuf::from("/tmp/root")),
                json: false,
            })
        );
        assert_eq!(
            parse_command(&["bootstrap", "status", "--json"]),
            Ok(Command::BootstrapStatus {
                root: None,
                json: true,
            })
        );
        assert_eq!(
            parse_command(&["bootstrap", "start", "--mode", "system", "--dry-run"]),
            Ok(Command::BootstrapStart {
                dry_run: true,
                mode: BootstrapMode::System,
                root: None,
                json: false,
            })
        );
        assert_eq!(
            parse_command(&["bootstrap", "stop", "--mode", "both", "--dry-run"]),
            Ok(Command::BootstrapStop {
                dry_run: true,
                mode: BootstrapMode::Both,
                root: None,
                json: false,
            })
        );
        assert_eq!(
            parse_command(&["service"]),
            Ok(Command::Service {
                config_dir: None,
                system_dir: None,
                state_dir: None,
                ipc: None,
            })
        );
        assert_eq!(
            parse_command(&[
                "service",
                "--config",
                "/tmp/cfg",
                "--system-dir",
                "/tmp/sys",
                "--state-dir",
                "/tmp/state",
                "--ipc",
                "tcp://127.0.0.1:0"
            ]),
            Ok(Command::Service {
                config_dir: Some(PathBuf::from("/tmp/cfg")),
                system_dir: Some(PathBuf::from("/tmp/sys")),
                state_dir: Some(PathBuf::from("/tmp/state")),
                ipc: Some(String::from("tcp://127.0.0.1:0")),
            })
        );
        assert_eq!(
            parse_command(&[
                "agent",
                "--config",
                "/tmp/cfg",
                "--state-dir",
                "/tmp/state",
                "--ipc",
                "tcp://127.0.0.1:0"
            ]),
            Ok(Command::Agent {
                config_dir: Some(PathBuf::from("/tmp/cfg")),
                state_dir: Some(PathBuf::from("/tmp/state")),
                ipc: Some(String::from("tcp://127.0.0.1:0")),
            })
        );
        assert!(parse_command(&["unknown"]).is_err());
        assert!(parse_command(&["restart"]).is_err());
        assert!(parse_command(&["stop"]).is_err());
        assert!(parse_command(&["launch-elevated"]).is_err());
    }

    #[test]
    fn validates_and_plans_temp_config_end_to_end() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::write(
            tmp.path().join("config.toml"),
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"

[[tasks]]
name = "example-app"
command = "example-app"
kind = "gui_app"
after = ["example-daemon"]
"#,
        )
        .expect("write config");

        let validate_out = execute(Command::Validate {
            config_dir: Some(tmp.path().to_path_buf()),
        })
        .expect("validate succeeds");
        assert!(validate_out.contains("2 active task(s)"));

        let plan_out = execute(Command::Plan {
            config_dir: Some(tmp.path().to_path_buf()),
            json: false,
        })
        .expect("plan succeeds");
        assert!(plan_out.contains("1. example-daemon"));
        assert!(plan_out.contains("2. example-app"));
    }

    #[test]
    fn reads_task_logs_and_renders_bootstrap_dry_run_with_root() {
        let tmp = TempDir::new().expect("create temp dir");
        let logs_dir = tmp.path().join("logs");
        fs::create_dir_all(&logs_dir).expect("create logs dir");
        fs::write(logs_dir.join("example-daemon.log"), "line1\nline2\nline3\n").expect("write log");

        let out = execute(Command::Logs {
            task: String::from("example-daemon"),
            lines: 2,
            state_dir: Some(tmp.path().to_path_buf()),
            ipc: None,
        })
        .expect("logs succeeds");
        assert_eq!(out, "line2\nline3");

        let bootstrap_root = tmp.path().join("bootstrap-root");
        let install_out = execute(Command::Install {
            dry_run: true,
            mode: BootstrapMode::Both,
            root: Some(bootstrap_root.clone()),
            json: false,
            user: None,
        })
        .expect("install dry-run succeeds");
        assert!(install_out.contains("install plan (dry-run)"));

        let install_json = execute(Command::Install {
            dry_run: true,
            mode: BootstrapMode::User,
            root: Some(bootstrap_root.clone()),
            json: true,
            user: None,
        })
        .expect("install dry-run json succeeds");
        let parsed: serde_json::Value =
            serde_json::from_str(&install_json).expect("valid install json");
        assert_eq!(parsed["dry_run"], true);
        assert_eq!(parsed["mode"], "user");
        assert!(
            !parsed["commands"]
                .as_array()
                .expect("commands array")
                .is_empty()
        );

        let start_out = execute(Command::BootstrapStart {
            dry_run: true,
            mode: BootstrapMode::System,
            root: Some(bootstrap_root.clone()),
            json: false,
        })
        .expect("bootstrap start dry-run succeeds");
        assert!(start_out.contains("bootstrap start plan (dry-run)"));

        let stop_out = execute(Command::BootstrapStop {
            dry_run: true,
            mode: BootstrapMode::User,
            root: Some(bootstrap_root.clone()),
            json: false,
        })
        .expect("bootstrap stop dry-run succeeds");
        assert!(stop_out.contains("bootstrap stop plan (dry-run)"));

        let uninstall_out = execute(Command::Uninstall {
            dry_run: true,
            mode: BootstrapMode::User,
            root: Some(bootstrap_root.clone()),
            json: false,
        })
        .expect("uninstall dry-run succeeds");
        assert!(uninstall_out.contains("uninstall plan (dry-run)"));

        // dry-run 绝不应实际创建单元文件
        assert!(!bootstrap_root.exists());
    }

    /// CLI 与真实 `AgentRuntime` + 本机 IPC 的端到端控制流及离线回退验证。
    #[test]
    fn cli_controls_live_agent_over_ipc_and_falls_back_offline() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        let logs_dir = state_dir.join("logs");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::create_dir_all(&logs_dir).expect("create logs dir");

        let main_cfg = cfg_dir.join("config.toml");
        fs::write(
            &main_cfg,
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
"#,
        )
        .expect("write initial config");
        fs::write(
            logs_dir.join("example-daemon.log"),
            "[1][stdout] alpha\n[2][stdout] beta\n[3][stdout] gamma\n",
        )
        .expect("write log file");

        let ctx = LoadContext::from_host(cfg_dir.clone(), state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir)
            .expect("create agent runtime")
            .into_handle();
        let stop = Arc::new(AtomicBool::new(false));

        let ipc_handle = handle.clone();
        let ipc_stop = Arc::clone(&stop);
        let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> =
            Arc::new(move |req| dispatch_agent_request(&ipc_handle, req, &ipc_stop));

        let server = spawn_ipc_server("tcp://127.0.0.1:0", handler, Arc::clone(&stop))
            .expect("spawn ipc server");
        let endpoint = server.bound_endpoint().to_string();

        // 实时 status（纯文本与 JSON）
        let live_status = execute(Command::Status {
            config_dir: None,
            ipc: Some(endpoint.clone()),
            json: false,
        })
        .expect("live status succeeds");
        assert!(live_status.contains("mode=live"));
        assert!(live_status.contains("example-daemon"));

        let live_status_json = execute(Command::Status {
            config_dir: None,
            ipc: Some(endpoint.clone()),
            json: true,
        })
        .expect("live status json succeeds");
        let status_val: serde_json::Value =
            serde_json::from_str(&live_status_json).expect("valid status json");
        assert_eq!(status_val["mode"], "live");
        assert_eq!(status_val["task_count"], 1);

        // 实时 logs
        let live_logs = execute(Command::Logs {
            task: String::from("example-daemon"),
            lines: 2,
            state_dir: None,
            ipc: Some(endpoint.clone()),
        })
        .expect("live logs succeeds");
        assert_eq!(live_logs, "[2][stdout] beta\n[3][stdout] gamma");

        // 实时 reload / stop / restart / shutdown
        let reload_out = execute(Command::Reload {
            ipc: Some(endpoint.clone()),
        })
        .expect("reload succeeds");
        assert_eq!(reload_out, "no changes");

        let stop_out = execute(Command::Stop {
            task: String::from("example-daemon"),
            ipc: Some(endpoint.clone()),
        })
        .expect("stop succeeds");
        assert!(stop_out.contains("stopped"));

        let restart_out = execute(Command::Restart {
            task: String::from("example-daemon"),
            ipc: Some(endpoint.clone()),
        })
        .expect("restart succeeds");
        assert!(restart_out.contains("restarted"));

        let shutdown_out = execute(Command::Shutdown {
            ipc: Some(endpoint.clone()),
        })
        .expect("shutdown succeeds");
        assert!(shutdown_out.contains("shutting down"));
        assert!(stop.load(Ordering::SeqCst));
        server.join();

        // Agent 退出后，status 应优雅回退至离线配置视图
        let offline_status = execute(Command::Status {
            config_dir: Some(cfg_dir),
            ipc: Some(endpoint),
            json: false,
        })
        .expect("offline fallback status succeeds");
        assert!(offline_status.contains("tasks=1"));
        assert!(!offline_status.contains("mode=live"));
    }

    /// CLI `launch-elevated` 与真实 `service` 作用域 + `ElevationBroker` 的端到端委托验证。
    #[test]
    fn cli_delegates_elevated_launch_to_live_service_over_ipc() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let sys_dir = tmp.path().join("system");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::create_dir_all(&sys_dir).expect("create system dir");

        let short_cmd = short_echo_command_toml();
        fs::write(
            cfg_dir.join("config.toml"),
            format!(
                r#"
[runtime]
strict_elevated_acl = true

[[tasks]]
name = "example-daemon"
{short_cmd}
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#
            ),
        )
        .expect("write user config");

        fs::write(
            sys_dir.join("config.toml"),
            format!(
                r#"
[[tasks]]
name = "example-admin"
{short_cmd}
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#
            ),
        )
        .expect("write system config");

        let ctx = LoadContext::from_host(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new_system(ctx, Some(sys_dir), state_dir.clone())
            .expect("create system runtime")
            .into_handle();
        let principal = current_principal_id();
        let broker = Arc::new(ElevationBroker::new(
            principal.clone(),
            SystemElevatedLauncher::with_log_dir(state_dir.join("logs")),
        ));
        let caller = CallerIdentity {
            principal_id: principal,
        };
        let stop = Arc::new(AtomicBool::new(false));

        let ipc_handle = handle.clone();
        let ipc_broker = Arc::clone(&broker);
        let ipc_stop = Arc::clone(&stop);
        let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> = Arc::new(move |req| {
            dispatch_service_request(&ipc_handle, &ipc_broker, &caller, None, req, &ipc_stop)
        });

        let server = spawn_ipc_server("tcp://127.0.0.1:0", handler, Arc::clone(&stop))
            .expect("spawn service ipc server");
        let endpoint = server.bound_endpoint().to_string();

        // 1. system-only 目录声明的提权任务放行并返回 pid
        let launch_ok = execute(Command::LaunchElevated {
            task: String::from("example-admin"),
            ipc: Some(endpoint.clone()),
        })
        .expect("elevated launch should succeed");
        assert!(launch_ok.contains("launched elevated task `example-admin` pid="));

        // 2. 开启 strict_elevated_acl 时用户目录中的任务必须被拒绝
        let launch_denied = execute(Command::LaunchElevated {
            task: String::from("example-daemon"),
            ipc: Some(endpoint.clone()),
        })
        .expect_err("user-dir elevated task must be denied under strict acl");
        assert!(launch_denied.contains("elevation_denied"));

        // 3. 优雅关闭服务
        let shutdown_out = execute(Command::Shutdown {
            ipc: Some(endpoint),
        })
        .expect("service shutdown succeeds");
        assert!(shutdown_out.contains("shutting down"));
        assert!(stop.load(Ordering::SeqCst));
        server.join();
    }

    #[test]
    fn resolves_sibling_gui_binary_and_passes_through_ui_args() {
        let parsed =
            parse_command(&["ui", "--headless-check", "--theme", "light"]).expect("parse ui");
        assert_eq!(
            parsed,
            Command::Ui {
                args: vec![
                    String::from("--headless-check"),
                    String::from("--theme"),
                    String::from("light"),
                ]
            }
        );

        let tmp = TempDir::new().expect("create temp dir");
        let fake_cli = tmp.path().join("pengj-env");
        let bin_name = if cfg!(target_os = "windows") {
            "pengj-env-gui.exe"
        } else {
            "pengj-env-gui"
        };
        let fake_gui = tmp.path().join(bin_name);
        fs::write(&fake_gui, b"placeholder").expect("write sibling gui");

        let resolved = resolve_gui_binary(Some(&fake_cli));
        assert_eq!(resolved, fake_gui);
    }

    #[test]
    fn parses_check_update_and_self_update_flags() {
        assert_eq!(
            parse_command(&["check-update"]),
            Ok(Command::CheckUpdate { json: false })
        );
        assert_eq!(
            parse_command(&["check-update", "--json"]),
            Ok(Command::CheckUpdate { json: true })
        );
        assert_eq!(
            parse_command(&[
                "self",
                "update",
                "--version",
                "v0.3.0",
                "--force",
                "--dry-run",
                "--restart",
                "--ipc",
                "tcp://127.0.0.1:19999",
            ]),
            Ok(Command::SelfUpdate {
                version: Some(String::from("v0.3.0")),
                force: true,
                dry_run: true,
                restart: true,
                ipc: Some(String::from("tcp://127.0.0.1:19999")),
            })
        );
        assert!(parse_command(&["self"]).is_err());
        assert!(parse_command(&["self", "unknown"]).is_err());
    }

    #[test]
    fn self_update_finalizer_hints_or_restarts_live_agent_over_ipc() {
        let tmp = TempDir::new().expect("temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create cfg");
        fs::write(cfg_dir.join("config.toml"), "").expect("write empty config");

        let ctx = LoadContext::from_host(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir)
            .expect("create agent")
            .into_handle();
        let stop = Arc::new(AtomicBool::new(false));
        let ipc_handle = handle.clone();
        let ipc_stop = Arc::clone(&stop);
        let server = spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(move |req| dispatch_agent_request(&ipc_handle, req, &ipc_stop)),
            Arc::clone(&stop),
        )
        .expect("spawn ipc");
        let endpoint = server.bound_endpoint().to_string();

        let report = SelfUpdateReport {
            current_version: String::from("0.2.0"),
            target_tag: String::from("v0.3.0"),
            target_version: String::from("0.3.0"),
            asset_name: String::from("pengj-env-linux-x86_64.tar.gz"),
            sha256: Some(String::from("deadbeef")),
            install_dir: tmp.path().to_path_buf(),
            replaced_files: vec![String::from("pengj-env"), String::from("pengj-env-gui")],
            skipped_up_to_date: false,
            dry_run: false,
        };

        // 默认不打断在线 Agent，仅输出重启提示
        let hint_out = finalize_self_update_output(&report, false, &endpoint, "tcp://127.0.0.1:1");
        assert!(hint_out.contains("running user agent detected"));
        assert!(!stop.load(Ordering::SeqCst));

        // 传入 --restart 时向在线 Agent 发送优雅关闭信号
        let restart_out =
            finalize_self_update_output(&report, true, &endpoint, "tcp://127.0.0.1:1");
        assert!(restart_out.contains("restarted running agent"));
        assert!(stop.load(Ordering::SeqCst));

        server.join();
    }

    #[test]
    fn parses_and_executes_env_and_shims_subcommands() {
        assert_eq!(
            parse_command(&["env", "plan", "--scope", "user", "--json"]),
            Ok(Command::EnvPlan {
                config_dir: None,
                scope: EnvScope::User,
                json: true,
            })
        );
        assert_eq!(
            parse_command(&["env", "sync", "--scope", "system", "--dry-run"]),
            Ok(Command::EnvSync {
                config_dir: None,
                scope: EnvScope::System,
                dry_run: true,
                json: false,
            })
        );
        assert_eq!(
            parse_command(&["env", "import", "legacy.yaml"]),
            Ok(Command::EnvImport {
                yaml_path: PathBuf::from("legacy.yaml"),
            })
        );
        assert_eq!(
            parse_command(&["shims", "scan", "--explain", "--json"]),
            Ok(Command::ShimsScan {
                config_dir: None,
                explain: true,
                json: true,
            })
        );
        assert_eq!(
            parse_command(&["shims", "sync", "--dry-run"]),
            Ok(Command::ShimsSync {
                config_dir: None,
                state_dir: None,
                dry_run: true,
                json: false,
            })
        );
        assert!(parse_command(&["env"]).is_err());
        assert!(parse_command(&["shims"]).is_err());

        let tmp = TempDir::new().expect("temp dir");
        let app_dir = tmp.path().join("Apps").join("DemoApp");
        fs::create_dir_all(&app_dir).expect("create app dir");
        let exe_path = app_dir.join("DemoApp.sh");
        fs::write(
            &exe_path,
            "#!/usr/bin/env sh
echo hi
",
        )
        .expect("write app");

        let cfg_dir = tmp.path().join("cfg");
        fs::create_dir_all(&cfg_dir).expect("create cfg");
        fs::write(
            cfg_dir.join("config.toml"),
            format!(
                r#"
[env.user]
vars = {{ DEMO_ROOT = "{}" }}

[shims]
roots = ["{}"]
output_dir = "{}"
"#,
                tmp.path().display().to_string().replace('\\', "\\\\"),
                tmp.path()
                    .join("Apps")
                    .display()
                    .to_string()
                    .replace('\\', "\\\\"),
                tmp.path()
                    .join("_Shims")
                    .display()
                    .to_string()
                    .replace('\\', "\\\\"),
            ),
        )
        .expect("write config");

        let env_plan_out = execute(Command::EnvPlan {
            config_dir: Some(cfg_dir.clone()),
            scope: EnvScope::User,
            json: false,
        })
        .expect("env plan succeeds");
        assert!(env_plan_out.contains("DEMO_ROOT"));

        let shims_dry = execute(Command::ShimsSync {
            config_dir: Some(cfg_dir.clone()),
            state_dir: Some(tmp.path().join("state")),
            dry_run: true,
            json: false,
        })
        .expect("shims sync dry-run succeeds");
        assert!(shims_dry.contains("shims sync (dry-run)"));

        let shims_scan_json = execute(Command::ShimsScan {
            config_dir: Some(cfg_dir),
            explain: true,
            json: true,
        })
        .expect("shims scan json succeeds");
        let scan_val: serde_json::Value =
            serde_json::from_str(&shims_scan_json).expect("valid scan json");
        assert!(scan_val["apps"].is_array());

        let legacy_yaml = tmp.path().join("legacy.yaml");
        fs::write(
            &legacy_yaml,
            "HKEY_CURRENT_USER:\n  REG_SZ:\n    FOO: 'bar'\n",
        )
        .expect("write legacy yaml");
        let imported = execute(Command::EnvImport {
            yaml_path: legacy_yaml,
        })
        .expect("env import succeeds");
        assert!(imported.contains("FOO = 'bar'"));
    }

    #[test]
    fn parse_repo_subcommands_cover_status_bind_pull_push() {
        assert_eq!(
            parse_command(&["repo", "status", "--json"]).unwrap(),
            Command::RepoStatus {
                config_dir: None,
                json: true,
            }
        );
        assert_eq!(
            parse_command(&["repo", "bind", "pengjiaxusz/pengj-env-config", "--dry-run"]).unwrap(),
            Command::RepoBind {
                target: String::from("pengjiaxusz/pengj-env-config"),
                branch: String::from("main"),
                config_dir: None,
                dry_run: true,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["repo", "pull", "--dry-run", "--no-reload"]).unwrap(),
            Command::RepoPull {
                config_dir: None,
                dry_run: true,
                reload: false,
                ipc: None,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["repo", "push", "-m", "chore: sync"]).unwrap(),
            Command::RepoPush {
                message: String::from("chore: sync"),
                config_dir: None,
                dry_run: false,
                json: false,
            }
        );
    }
}
