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
    CommandExecutor, CommandInvocation, SystemCommandExecutor, WINDOWS_AGENT_TASK_NAME,
    WINDOWS_SERVICE_NAME, execute_install, execute_start, execute_stop, execute_uninstall,
    query_bootstrap_status,
};
use pengj_env_core::broker::{
    CallerIdentity, ElevationBroker, SystemElevatedLauncher, current_principal_id,
    load_or_create_ipc_token, read_ipc_token,
};
use pengj_env_core::config::{LoadContext, load_from_dir};
use pengj_env_core::credentials::{list_credentials, remove_credential, store_credential};
use pengj_env_core::dotfiles::{
    DotfilesCollectReport, DotfilesPlan, DotfilesSyncReport, SystemDotfileStore,
    apply_dotfiles_sync, collect_dotfiles, plan_dotfiles_sync,
};
use pengj_env_core::env_sync::{
    EnvChangeKind, EnvScope, EnvSyncPlan, EnvSyncReport, SystemEnvStore, apply_env_sync,
    import_legacy_yaml_to_toml, plan_env_sync,
};
use pengj_env_core::ipc::{
    IpcRequest, IpcResponse, default_ipc_endpoint, dispatch_agent_request,
    dispatch_service_request, send_ipc_request, spawn_ipc_server,
};
use pengj_env_core::log_rotator::read_tail_lines;
use pengj_env_core::platform::{HostBackend, PlatformBackend, resolve_system_paths};
use pengj_env_core::repo_sync::{
    DEFAULT_PUSH_COMMIT_MESSAGE, DEFAULT_REPO_BRANCH, RepoStatusReport, RepoSyncReport, bind_repo,
    pull_repo, push_repo, query_repo_status,
};
use pengj_env_core::runtime::{AgentRuntime, clear_preserve_marker, write_preserve_marker};
use pengj_env_core::shims::{
    DiscoveryReport, ShimActionKind, ShimSyncReport, SystemShimBackend, apply_shim_sync,
    discover_apps,
};
use pengj_env_core::updater::{
    DEFAULT_GITHUB_REPO, SelfUpdateOptions, SelfUpdateReport, SystemArchiveExtractor,
    SystemReleaseTransport, check_for_update, current_release_target, execute_self_update,
};
use pengj_env_core::{PlatformKind, current_platform};

const AGENT_STEP_INTERVAL: Duration = Duration::from_millis(50);

#[cfg(unix)]
mod unix_signals {
    use std::sync::atomic::{AtomicBool, Ordering};

    const SIGINT: i32 = 2;
    const SIGTERM: i32 = 15;

    static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }

    extern "C" fn on_termination_signal(_sig: i32) {
        STOP_REQUESTED.store(true, Ordering::SeqCst);
    }

    pub fn install_signal_handlers() {
        STOP_REQUESTED.store(false, Ordering::SeqCst);
        // SAFETY: `on_termination_signal` 仅执行 async-signal-safe 的原子写操作。
        unsafe {
            let _ = signal(SIGINT, on_termination_signal);
            let _ = signal(SIGTERM, on_termination_signal);
        }
    }

    pub fn stop_requested() -> bool {
        STOP_REQUESTED.load(Ordering::SeqCst)
    }
}

#[cfg(not(unix))]
mod unix_signals {
    pub fn install_signal_handlers() {}

    pub fn stop_requested() -> bool {
        false
    }
}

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
        config_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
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
        stop_tasks: bool,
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
    DotfilesStatus {
        config_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        prune: bool,
        json: bool,
    },
    DotfilesSync {
        config_dir: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        dry_run: bool,
        force: bool,
        prune: bool,
        json: bool,
    },
    DotfilesCollect {
        id: Option<String>,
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
    CredSet {
        account: String,
        password_stdin: bool,
        state_dir: Option<PathBuf>,
    },
    CredRemove {
        account: String,
        state_dir: Option<PathBuf>,
    },
    CredList {
        state_dir: Option<PathBuf>,
        json: bool,
    },
    Doctor,
}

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
                config_dir: flags.config_dir,
                state_dir: flags.state_dir,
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
        "dotfiles" => parse_dotfiles_subcommand(rest),
        "repo" => parse_repo_subcommand(rest),
        "cred" => parse_cred_subcommand(rest),
        "doctor" => Ok(Command::Doctor),
        other => Err(format!("unknown subcommand: {other}")),
    }
}

fn parse_cred_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "cred requires a subcommand: set, remove, or list",
        ));
    };
    let rest = &args[1..];
    match sub {
        "set" => {
            let mut account: Option<String> = None;
            let mut password_stdin = false;
            let mut state_dir: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--password-stdin" => {
                        password_stdin = true;
                        i += 1;
                    }
                    "--state-dir" => {
                        let val = rest.get(i + 1).ok_or("--state-dir requires a path value")?;
                        state_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown flag for cred set: {flag}"));
                    }
                    pos => {
                        if account.is_some() {
                            return Err(format!("unexpected positional argument: {pos}"));
                        }
                        account = Some(pos.to_string());
                        i += 1;
                    }
                }
            }
            let account = account.ok_or("cred set requires an <account> argument")?;
            Ok(Command::CredSet {
                account,
                password_stdin,
                state_dir,
            })
        }
        "remove" => {
            let mut account: Option<String> = None;
            let mut state_dir: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--state-dir" => {
                        let val = rest.get(i + 1).ok_or("--state-dir requires a path value")?;
                        state_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    flag if flag.starts_with('-') => {
                        return Err(format!("unknown flag for cred remove: {flag}"));
                    }
                    pos => {
                        if account.is_some() {
                            return Err(format!("unexpected positional argument: {pos}"));
                        }
                        account = Some(pos.to_string());
                        i += 1;
                    }
                }
            }
            let account = account.ok_or("cred remove requires an <account> argument")?;
            Ok(Command::CredRemove { account, state_dir })
        }
        "list" => {
            let mut state_dir: Option<PathBuf> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "--state-dir" => {
                        let val = rest.get(i + 1).ok_or("--state-dir requires a path value")?;
                        state_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for cred list: {other}")),
                }
            }
            Ok(Command::CredList { state_dir, json })
        }
        other => Err(format!(
            "unknown cred subcommand: {other} (expected set, remove, or list)"
        )),
    }
}

fn read_account_password(account: &str, password_stdin: bool) -> Result<String, String> {
    use std::io::{self, BufRead, Write};

    if !password_stdin {
        eprint!("Enter password for `{account}`: ");
        let _ = io::stderr().flush();
    }

    #[cfg(target_os = "windows")]
    let raw = if password_stdin {
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("failed to read password from stdin: {e}"))?;
        line
    } else {
        read_windows_password_no_echo()?
    };

    #[cfg(not(target_os = "windows"))]
    let raw = {
        let mut line = String::new();
        io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("failed to read password from stdin: {e}"))?;
        line
    };

    if !password_stdin {
        eprintln!();
    }
    let password = raw.trim_end_matches(['\r', '\n']).to_string();
    if password.is_empty() {
        return Err(String::from("password must not be empty"));
    }
    Ok(password)
}

#[cfg(target_os = "windows")]
fn read_windows_password_no_echo() -> Result<String, String> {
    use std::ffi::c_void;
    use std::io::{self, BufRead};

    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn GetConsoleMode(h_console_handle: *mut c_void, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: *mut c_void, dw_mode: u32) -> i32;
    }

    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut old_mode: u32 = 0;
    let echo_disabled =
        if !handle.is_null() && unsafe { GetConsoleMode(handle, &mut old_mode) } != 0 {
            unsafe { SetConsoleMode(handle, old_mode & !ENABLE_ECHO_INPUT) != 0 }
        } else {
            false
        };

    let mut line = String::new();
    let res = io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read password from console: {e}"));

    if echo_disabled {
        unsafe {
            let _ = SetConsoleMode(handle, old_mode);
        }
    }
    res?;
    Ok(line)
}

fn parse_repo_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "repo requires a subcommand: status, bind, pull, or push",
        ));
    };
    let rest = &args[1..];
    match sub {
        "status" => {
            let mut config_dir = None;
            let mut system = false;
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
                    "--system" => {
                        system = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag: {other}")),
                }
            }
            if config_dir.is_none() && system {
                config_dir = Some(resolve_system_paths(current_platform()).config_dir);
            }
            Ok(Command::RepoStatus { config_dir, json })
        }
        "bind" => {
            let mut target: Option<String> = None;
            let mut branch = String::from(DEFAULT_REPO_BRANCH);
            let mut config_dir = None;
            let mut system = false;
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
                    "--system" => {
                        system = true;
                        i += 1;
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
            if config_dir.is_none() && system {
                config_dir = Some(resolve_system_paths(current_platform()).config_dir);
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
            let mut system = false;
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
                    "--system" => {
                        system = true;
                        i += 1;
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
            if config_dir.is_none() && system {
                config_dir = Some(resolve_system_paths(current_platform()).config_dir);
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
            let mut system = false;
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
                    "--system" => {
                        system = true;
                        i += 1;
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
            if config_dir.is_none() && system {
                config_dir = Some(resolve_system_paths(current_platform()).config_dir);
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
    config_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    json: bool,
    user: Option<String>,
}

fn parse_bootstrap_flags(args: &[&str]) -> Result<BootstrapFlags, String> {
    let mut dry_run = false;
    let mut mode = BootstrapMode::User;
    let mut root = None;
    let mut config_dir = None;
    let mut state_dir = None;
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
        config_dir,
        state_dir,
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
            let mut stop_tasks = false;
            let mut filtered = Vec::with_capacity(rest.len());
            for &arg in rest {
                if arg == "--stop-tasks" {
                    stop_tasks = true;
                } else {
                    filtered.push(arg);
                }
            }
            let flags = parse_bootstrap_flags(&filtered)?;
            Ok(Command::BootstrapStop {
                dry_run: flags.dry_run,
                mode: flags.mode,
                root: flags.root,
                stop_tasks,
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
    let mut restart = true;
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
            "--no-restart" => {
                restart = false;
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

fn parse_dotfiles_subcommand(args: &[&str]) -> Result<Command, String> {
    let Some(&sub) = args.first() else {
        return Err(String::from(
            "dotfiles requires a subcommand: status, sync, or collect",
        ));
    };
    let rest = &args[1..];
    match sub {
        "status" | "plan" => {
            let mut config_dir = None;
            let mut state_dir = None;
            let mut prune = false;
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
                    "--system" => {
                        config_dir = Some(resolve_system_paths(current_platform()).config_dir);
                        i += 1;
                    }
                    "--state-dir" => {
                        let val = rest
                            .get(i + 1)
                            .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                        state_dir = Some(PathBuf::from(val));
                        i += 2;
                    }
                    "--prune" => {
                        prune = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for dotfiles {sub}: {other}")),
                }
            }
            Ok(Command::DotfilesStatus {
                config_dir,
                state_dir,
                prune,
                json,
            })
        }
        "sync" => {
            let mut config_dir = None;
            let mut state_dir = None;
            let mut dry_run = false;
            let mut force = false;
            let mut prune = false;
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
                    "--system" => {
                        config_dir = Some(resolve_system_paths(current_platform()).config_dir);
                        i += 1;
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
                    "--force" => {
                        force = true;
                        i += 1;
                    }
                    "--prune" => {
                        prune = true;
                        i += 1;
                    }
                    "--json" => {
                        json = true;
                        i += 1;
                    }
                    other => return Err(format!("unknown flag for dotfiles sync: {other}")),
                }
            }
            Ok(Command::DotfilesSync {
                config_dir,
                state_dir,
                dry_run,
                force,
                prune,
                json,
            })
        }
        "collect" => {
            let mut id = None;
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
                    "--system" => {
                        config_dir = Some(resolve_system_paths(current_platform()).config_dir);
                        i += 1;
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
                    arg if !arg.starts_with('-') && id.is_none() => {
                        id = Some(arg.to_string());
                        i += 1;
                    }
                    other => return Err(format!("unknown argument for dotfiles collect: {other}")),
                }
            }
            Ok(Command::DotfilesCollect {
                id,
                config_dir,
                state_dir,
                dry_run,
                json,
            })
        }
        other => Err(format!(
            "unknown dotfiles subcommand: {other} (expected: status, sync, or collect)"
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
       install [--dry-run] [--system] [--config <dir>] [--state-dir <dir>] [--user <name>] [--root <dir>] [--json]\n\
                                                     Install or preview OS service/agent bootstrap\n\
       uninstall [--dry-run] [--system] [--root <dir>] [--json]\n\
                                                     Remove or preview OS service/agent bootstrap\n\
       bootstrap status|start|stop [--mode user|system|both] [--stop-tasks] [--dry-run] [--root <dir>] [--json]\n\
                                                     Manage installed OS service/agent (stop preserves daemons by default)\n\
       service [--config <dir>] [--system-dir <dir>] [--state-dir <dir>] [--ipc <endpoint>]\n\
                                                     Run system-scoped background service with broker\n\
       agent [--config <dir>] [--state-dir <dir>] [--ipc <endpoint>]\n\
                                                     Run user-scoped session agent loop with IPC\n\
       ui                                            Launch desktop UI shell (unbound-ui)\n\
       check-update [--json]                         Check GitHub Releases for a newer version\n\
       self update [--version <tag>] [--force] [--dry-run] [--no-restart] [--restart]\n\
                                                     Upgrade binaries, sync mirror dir, and auto-restart\n\
       env plan [--config <dir>] [--scope user|system|all] [--json]\n\
                                                     Preview declarative [env] changes and PATH cleanup\n\
       env sync [--config <dir>] [--scope user|system|all] [--dry-run] [--json]\n\
                                                     Apply declarative [env] variables and PATH cleanup\n\
       env import <yaml-file>                        Convert legacy environment_variables.yaml to TOML\n\
       shims scan [--config <dir>] [--explain] [--json]\n\
                                                     Discover portable app executables with PE scoring\n\
       shims sync [--config <dir>] [--state-dir <dir>] [--dry-run] [--json]\n\
                                                     Incrementally reconcile managed shims and shortcuts\n\
       dotfiles status [--config <dir> | --system] [--state-dir <dir>] [--prune] [--json]\n\
                                                     Inspect 3-way sync status of managed user dotfiles\n\
       dotfiles sync [--config <dir> | --system] [--state-dir <dir>] [--dry-run] [--force] [--prune] [--json]\n\
                                                     Incrementally reconcile managed user dotfiles\n\
       dotfiles collect [id] [--config <dir> | --system] [--state-dir <dir>] [--dry-run] [--json]\n\
                                                     Copy locally modified dotfiles back into config repo\n\
       cred set <account> [--password-stdin] [--state-dir <dir>]\n\
                                                     Store plaintext local account credential for run_as\n\
       cred remove <account> [--state-dir <dir>]     Remove a stored local account credential\n\
       cred list [--state-dir <dir>] [--json]        List stored local account credentials\n\
       doctor                                        Verify host environment readiness\n\
       version                                       Print version information\n\
       help                                          Print this help message"
}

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

fn run_service_loop(
    cfg_dir: PathBuf,
    system_dir: Option<PathBuf>,
    st_dir: PathBuf,
    endpoint: String,
    stop: Arc<AtomicBool>,
    os_shutdown: Arc<AtomicBool>,
) -> Result<String, String> {
    let log_dir = st_dir.join("logs");
    let token = load_or_create_ipc_token(&st_dir).map_err(|e| e.to_string())?;
    let ctx = LoadContext::from_host(cfg_dir, st_dir.clone());
    let handle = AgentRuntime::new_system(ctx, system_dir, st_dir.clone())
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
        if unix_signals::stop_requested() {
            stop.store(true, Ordering::SeqCst);
            break;
        }
        if let Err(err) = handle.step() {
            eprintln!("warning: service step failed: {err}");
        }
        if stop.load(Ordering::SeqCst) || unix_signals::stop_requested() {
            stop.store(true, Ordering::SeqCst);
            break;
        }
        thread::sleep(AGENT_STEP_INTERVAL);
    }

    let _ = handle.finalize_shutdown(os_shutdown.load(Ordering::SeqCst));
    server.join();
    Ok(format!("service stopped gracefully (ipc={bound})"))
}

fn run_bootstrap_stop_with_ipc<F>(
    platform: PlatformKind,
    opts: &BootstrapOptions,
    stop_tasks: bool,
    executor: &dyn CommandExecutor,
    mut send_ipc: F,
) -> Result<BootstrapExecutionReport, String>
where
    F: FnMut(&str, &IpcRequest) -> Result<IpcResponse, pengj_env_core::CoreError>,
{
    if opts.dry_run {
        return execute_stop(platform, opts, executor).map_err(|e| e.to_string());
    }

    let mut user_ipc_stopped = false;
    let mut system_ipc_stopped = false;

    if stop_tasks {
        if opts.mode.includes_user() {
            user_ipc_stopped = matches!(
                send_ipc(&default_ipc_endpoint("agent"), &IpcRequest::Shutdown),
                Ok(IpcResponse::Ack { .. })
            );
        }
        if opts.mode.includes_system() {
            system_ipc_stopped = matches!(
                send_ipc(&default_ipc_endpoint("service"), &IpcRequest::Shutdown),
                Ok(IpcResponse::Ack { .. })
            );
        }
    } else if opts.mode.includes_user() && platform == PlatformKind::Windows {
        user_ipc_stopped = matches!(
            send_ipc(
                &default_ipc_endpoint("agent"),
                &IpcRequest::ShutdownPreserve
            ),
            Ok(IpcResponse::Ack { .. })
        );
    }

    let mut plan_opts = opts.clone();
    plan_opts.dry_run = true;
    let mut report = execute_stop(platform, &plan_opts, executor).map_err(|e| e.to_string())?;
    report.dry_run = false;

    for cmd in &report.commands {
        let is_user_cmd = (cmd.program == "schtasks.exe")
            || (cmd.program == "systemctl" && cmd.args.iter().any(|a| a == "--user"));
        let ipc_already_stopped = if is_user_cmd {
            user_ipc_stopped
        } else {
            system_ipc_stopped
        };
        if let Err(err) = executor.run(cmd)
            && !ipc_already_stopped
        {
            return Err(err.to_string());
        }
    }

    Ok(report)
}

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
            config_dir,
            state_dir,
            json,
            user,
        } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let opts = BootstrapOptions {
                binary_path: exe,
                mode,
                dry_run,
                root_override: root,
                config_dir,
                state_dir,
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
            stop_tasks,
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
            let report = run_bootstrap_stop_with_ipc(
                caps.platform,
                &opts,
                stop_tasks,
                &executor,
                send_ipc_request,
            )?;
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
            match windows_scm::try_run_as_windows_service(move |signals| {
                run_service_loop(
                    scm_cfg,
                    scm_sys,
                    scm_st,
                    scm_ep,
                    signals.stop,
                    signals.os_shutdown,
                )
                .map(|_| ())
            })? {
                windows_scm::ScmLaunchOutcome::HandledByScm => Ok(format!(
                    "service stopped gracefully via SCM (ipc={endpoint})"
                )),
                windows_scm::ScmLaunchOutcome::NotStartedByScm => {
                    unix_signals::install_signal_handlers();
                    let stop = Arc::new(AtomicBool::new(false));
                    let os_shutdown = Arc::new(AtomicBool::new(false));
                    run_service_loop(cfg_dir, system_dir, st_dir, endpoint, stop, os_shutdown)
                }
            }
        }
        Command::Agent {
            config_dir,
            state_dir,
            ipc,
        } => {
            unix_signals::install_signal_handlers();
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let endpoint = ipc.unwrap_or_else(|| default_ipc_endpoint("agent"));

            let ctx = LoadContext::from_host(cfg_dir, st_dir.clone());
            let handle = AgentRuntime::new(ctx, st_dir.clone())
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
                if unix_signals::stop_requested() {
                    stop.store(true, Ordering::SeqCst);
                    break;
                }
                if let Err(err) = handle.step() {
                    eprintln!("warning: agent step failed: {err}");
                }
                if stop.load(Ordering::SeqCst) || unix_signals::stop_requested() {
                    stop.store(true, Ordering::SeqCst);
                    break;
                }
                thread::sleep(AGENT_STEP_INTERVAL);
            }

            let _ = handle.finalize_shutdown(false);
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
            let platform = if cfg!(target_os = "windows") {
                PlatformKind::Windows
            } else if cfg!(target_os = "linux") {
                PlatformKind::Linux
            } else {
                PlatformKind::Other
            };
            let mirror_outcome = if platform == PlatformKind::Windows
                && !report.skipped_up_to_date
                && !report.dry_run
            {
                let local_app_data = env::var("LOCALAPPDATA").ok();
                match resolve_windows_mirror_bin_dir(&report.install_dir, local_app_data.as_deref())
                {
                    Some(mirror_dir) => sync_windows_mirror_dir(&report.install_dir, &mirror_dir),
                    None => MirrorSyncOutcome::NotApplicable,
                }
            } else {
                MirrorSyncOutcome::NotApplicable
            };
            Ok(finalize_self_update_output_with_deps(
                &report,
                restart,
                &agent_endpoint,
                &service_endpoint,
                platform,
                &SystemCommandExecutor,
                &mirror_outcome,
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
        Command::DotfilesStatus {
            config_dir,
            state_dir,
            prune,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let ctx = LoadContext::from_host(cfg_dir.clone(), st_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let store = SystemDotfileStore::new();
            let plan = plan_dotfiles_sync(
                &loaded.dotfiles,
                &loaded.expansion_vars,
                &cfg_dir,
                &st_dir,
                false,
                prune,
                &store,
            )
            .map_err(|e| e.to_string())?;
            format_dotfiles_plan(&plan, json)
        }
        Command::DotfilesSync {
            config_dir,
            state_dir,
            dry_run,
            force,
            prune,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let ctx = LoadContext::from_host(cfg_dir.clone(), st_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let store = SystemDotfileStore::new();
            let report = apply_dotfiles_sync(
                &loaded.dotfiles,
                &loaded.expansion_vars,
                &cfg_dir,
                &st_dir,
                dry_run,
                force,
                prune,
                &store,
            )
            .map_err(|e| e.to_string())?;
            format_dotfiles_sync_report(&report, json)
        }
        Command::DotfilesCollect {
            id,
            config_dir,
            state_dir,
            dry_run,
            json,
        } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let st_dir = state_dir.unwrap_or(paths.state_dir);
            let ctx = LoadContext::from_host(cfg_dir.clone(), st_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            let store = SystemDotfileStore::new();
            let report = collect_dotfiles(
                &loaded.dotfiles,
                &loaded.expansion_vars,
                &cfg_dir,
                &st_dir,
                id.as_deref(),
                dry_run,
                &store,
            )
            .map_err(|e| e.to_string())?;
            format_dotfiles_collect_report(&report, json)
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
        Command::CredSet {
            account,
            password_stdin,
            state_dir,
        } => {
            let st_dir = state_dir.unwrap_or_else(|| resolve_system_paths(caps.platform).state_dir);
            let password = read_account_password(&account, password_stdin)?;
            let saved =
                store_credential(&st_dir, &account, &password).map_err(|e| e.to_string())?;
            Ok(format!(
                "stored credential for `{account}` at {}",
                saved.display()
            ))
        }
        Command::CredRemove { account, state_dir } => {
            let st_dir = state_dir.unwrap_or_else(|| resolve_system_paths(caps.platform).state_dir);
            let removed = remove_credential(&st_dir, &account).map_err(|e| e.to_string())?;
            if removed {
                Ok(format!("removed credential for `{account}`"))
            } else {
                Ok(format!("no stored credential found for `{account}`"))
            }
        }
        Command::CredList { state_dir, json } => {
            let st_dir = state_dir.unwrap_or_else(|| resolve_system_paths(caps.platform).state_dir);
            let accounts = list_credentials(&st_dir).map_err(|e| e.to_string())?;
            if json {
                serde_json::to_string_pretty(&accounts).map_err(|e| e.to_string())
            } else if accounts.is_empty() {
                Ok(String::from("no stored credentials"))
            } else {
                Ok(accounts.join("\n"))
            }
        }
        Command::Doctor => Ok(format!(
            "doctor ok: backend={} config_dir={} state_dir={}",
            backend.name(),
            paths.config_dir.display(),
            paths.state_dir.display()
        )),
    }
}

fn format_dotfiles_plan(plan: &DotfilesPlan, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(plan).map_err(|e| e.to_string());
    }
    let mut lines = vec![format!(
        "dotfiles status ({} entries, manifest={})",
        plan.actions.len(),
        plan.manifest_path.display()
    )];
    for action in &plan.actions {
        lines.push(format!(
            "  [{}] {} ({}) -> {} : {}",
            action.kind.as_str(),
            action.id,
            action.mode.as_str(),
            action.target.display(),
            action.reason
        ));
    }
    Ok(lines.join("\n"))
}

fn format_dotfiles_sync_report(report: &DotfilesSyncReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let prefix = if report.dry_run {
        "dotfiles sync [dry-run]"
    } else {
        "dotfiles sync"
    };
    let mut lines = vec![format!(
        "{prefix}: applied={} kept={} skipped={} attention={}",
        report.applied_count, report.kept_count, report.skipped_count, report.conflict_count
    )];
    for action in &report.actions {
        let mut line = format!(
            "  [{}] {} ({}) -> {} : {}",
            action.kind.as_str(),
            action.id,
            action.mode.as_str(),
            action.target.display(),
            action.reason
        );
        if let Some(bak) = &action.backup_path {
            line.push_str(&format!(" (backup={})", bak.display()));
        }
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

fn format_dotfiles_collect_report(
    report: &DotfilesCollectReport,
    json: bool,
) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    let prefix = if report.dry_run {
        "dotfiles collect [dry-run]"
    } else {
        "dotfiles collect"
    };
    let mut lines = vec![format!("{prefix}: collected={}", report.collected_count)];
    for item in &report.items {
        lines.push(format!(
            "  [{}] {} <- {} : {}",
            if item.collected { "collected" } else { "skip" },
            item.id,
            item.target.display(),
            item.reason
        ));
    }
    Ok(lines.join("\n"))
}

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

fn format_repo_sync(report: &RepoSyncReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(report).map_err(|e| e.to_string());
    }
    Ok(report.summary.clone())
}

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

const WINDOWS_SYSTEM_BIN_DIR: &str = r"C:\ProgramData\pengj-env\bin";
const WINDOWS_UAC_RESTART_SERVICE_SCRIPT: &str = "Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList '-NoProfile -NonInteractive -Command Restart-Service -Name pengj-env -Force'";

#[derive(Debug, Clone, PartialEq, Eq)]
enum MirrorSyncOutcome {
    NotApplicable,
    SkippedMissing {
        mirror_dir: PathBuf,
    },
    Synced {
        mirror_dir: PathBuf,
        files: Vec<String>,
    },
    Failed {
        mirror_dir: PathBuf,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ServiceRestartOutcome {
    RestartedDirect,
    RestartedElevated,
    Failed {
        reason: String,
        elevation_attempted: bool,
    },
    ManualRequired,
}

fn resolve_windows_mirror_bin_dir(
    primary_install_dir: &Path,
    local_app_data: Option<&str>,
) -> Option<PathBuf> {
    let normalize = |raw: &str| {
        raw.trim()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    };
    let primary_raw = primary_install_dir.to_string_lossy();
    let primary_norm = normalize(&primary_raw);
    let system_norm = normalize(WINDOWS_SYSTEM_BIN_DIR);

    let user_dir = local_app_data
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|base| format!(r"{}\pengj-env\bin", base.trim_end_matches(['\\', '/'])));

    if primary_norm == system_norm {
        return user_dir.map(PathBuf::from);
    }
    if let Some(user_path) = user_dir
        && primary_norm == normalize(&user_path)
    {
        return Some(PathBuf::from(WINDOWS_SYSTEM_BIN_DIR));
    }
    None
}

fn sync_binary_with_old_backup(src: &Path, dest: &Path) -> Result<(), std::io::Error> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("binary");
    let tmp_path = parent.join(format!("{file_name}.sync.tmp"));
    let old_path = parent.join(format!("{file_name}.old"));

    std::fs::copy(src, &tmp_path)?;

    let had_existing = dest.exists();
    if had_existing {
        let _ = std::fs::remove_file(&old_path);
        if let Err(err) = std::fs::rename(dest, &old_path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    if let Err(err) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        if had_existing && !dest.exists() {
            let _ = std::fs::rename(&old_path, dest);
        }
        return Err(err);
    }

    let _ = std::fs::remove_file(&old_path);
    Ok(())
}

fn sync_windows_mirror_dir(primary_dir: &Path, mirror_dir: &Path) -> MirrorSyncOutcome {
    let mirror_cli = mirror_dir.join("pengj-env.exe");
    if !mirror_dir.is_dir() || !mirror_cli.is_file() {
        return MirrorSyncOutcome::SkippedMissing {
            mirror_dir: mirror_dir.to_path_buf(),
        };
    }

    let mut synced = Vec::new();
    for file_name in ["pengj-env.exe", "pengj-env-gui.exe"] {
        let src = primary_dir.join(file_name);
        if !src.is_file() {
            continue;
        }
        let dest = mirror_dir.join(file_name);
        if let Err(err) = sync_binary_with_old_backup(&src, &dest) {
            return MirrorSyncOutcome::Failed {
                mirror_dir: mirror_dir.to_path_buf(),
                reason: format!("failed to overwrite {file_name}: {err}"),
            };
        }
        synced.push(String::from(file_name));
    }

    if synced.is_empty() {
        return MirrorSyncOutcome::Failed {
            mirror_dir: mirror_dir.to_path_buf(),
            reason: String::from("no updated binaries found in primary install directory"),
        };
    }

    MirrorSyncOutcome::Synced {
        mirror_dir: mirror_dir.to_path_buf(),
        files: synced,
    }
}

fn is_access_denied_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    [
        "access is denied",
        "access denied",
        "permission denied",
        "requires elevation",
        "requires admin",
        "administrator",
        "not authorized",
        "error 5",
        "code=5",
        "exit code 5",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn start_windows_agent_via_schtasks(executor: &dyn CommandExecutor) -> Result<(), String> {
    executor
        .run(&CommandInvocation::new(
            "schtasks.exe",
            ["/Run", "/TN", WINDOWS_AGENT_TASK_NAME],
        ))
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn wait_for_ipc_offline(endpoint: &str, max_wait: Duration) {
    let deadline = std::time::Instant::now() + max_wait;
    while std::time::Instant::now() < deadline {
        if send_ipc_request(endpoint, &IpcRequest::Status).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn restart_windows_agent_via_schtasks(executor: &dyn CommandExecutor) -> Result<(), String> {
    let _ = executor.run(&CommandInvocation::new(
        "schtasks.exe",
        ["/End", "/TN", WINDOWS_AGENT_TASK_NAME],
    ));
    start_windows_agent_via_schtasks(executor)
}

fn restart_windows_service(executor: &dyn CommandExecutor) -> ServiceRestartOutcome {
    let direct_script = format!("Restart-Service -Name {WINDOWS_SERVICE_NAME} -Force");
    let direct_cmd = CommandInvocation::new(
        "powershell.exe",
        [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            direct_script.as_str(),
        ],
    );
    match executor.run(&direct_cmd) {
        Ok(_) => ServiceRestartOutcome::RestartedDirect,
        Err(err) => {
            let reason = err.to_string();
            if is_access_denied_error(&reason) {
                let uac_cmd = CommandInvocation::new(
                    "powershell.exe",
                    [
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        WINDOWS_UAC_RESTART_SERVICE_SCRIPT,
                    ],
                );
                match executor.run(&uac_cmd) {
                    Ok(_) => ServiceRestartOutcome::RestartedElevated,
                    Err(uac_err) => ServiceRestartOutcome::Failed {
                        reason: uac_err.to_string(),
                        elevation_attempted: true,
                    },
                }
            } else {
                ServiceRestartOutcome::Failed {
                    reason,
                    elevation_attempted: false,
                }
            }
        }
    }
}

#[cfg(test)]
fn finalize_self_update_output(
    report: &SelfUpdateReport,
    restart: bool,
    agent_endpoint: &str,
    service_endpoint: &str,
) -> String {
    let platform = if cfg!(target_os = "windows") {
        PlatformKind::Windows
    } else if cfg!(target_os = "linux") {
        PlatformKind::Linux
    } else {
        PlatformKind::Other
    };
    finalize_self_update_output_with_deps(
        report,
        restart,
        agent_endpoint,
        service_endpoint,
        platform,
        &SystemCommandExecutor,
        &MirrorSyncOutcome::NotApplicable,
    )
}

fn finalize_self_update_output_with_deps(
    report: &SelfUpdateReport,
    restart: bool,
    agent_endpoint: &str,
    service_endpoint: &str,
    platform: PlatformKind,
    executor: &dyn CommandExecutor,
    mirror_outcome: &MirrorSyncOutcome,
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

    match mirror_outcome {
        MirrorSyncOutcome::NotApplicable => {}
        MirrorSyncOutcome::SkippedMissing { mirror_dir } => lines.push(format!(
            "mirror sync: skipped ({} does not exist or has no pengj-env.exe)",
            mirror_dir.display()
        )),
        MirrorSyncOutcome::Synced { mirror_dir, files } => lines.push(format!(
            "mirror sync: updated {} (files={})",
            mirror_dir.display(),
            files.join(", ")
        )),
        MirrorSyncOutcome::Failed { mirror_dir, reason } => lines.push(format!(
            "warning: mirror sync failed for {} ({reason}); primary update was kept",
            mirror_dir.display()
        )),
    }

    let agent_online = send_ipc_request(agent_endpoint, &IpcRequest::Status).is_ok();
    let service_online = send_ipc_request(service_endpoint, &IpcRequest::Status).is_ok();

    if agent_online {
        if restart {
            let preserve_res = send_ipc_request(agent_endpoint, &IpcRequest::ShutdownPreserve);
            let final_res = match preserve_res {
                Ok(IpcResponse::Ack { .. }) => preserve_res,
                _ => send_ipc_request(agent_endpoint, &IpcRequest::Shutdown),
            };
            let ipc_err = match final_res {
                Ok(IpcResponse::Ack { .. }) => {
                    if platform == PlatformKind::Windows {
                        wait_for_ipc_offline(agent_endpoint, Duration::from_secs(2));
                        match start_windows_agent_via_schtasks(executor) {
                            Ok(()) => lines.push(format!(
                                "agent restart: restarted running agent (sent graceful shutdown via IPC and started scheduled task {WINDOWS_AGENT_TASK_NAME} via schtasks.exe)"
                            )),
                            Err(start_err) => lines.push(format!(
                                "agent restart: restarted running agent (sent graceful shutdown via IPC; warning: failed to start scheduled task {WINDOWS_AGENT_TASK_NAME} via schtasks.exe: {start_err})"
                            )),
                        }
                    } else {
                        lines.push(String::from(
                            "agent restart: restarted running agent (sent graceful shutdown via IPC; supervisor/login session will launch the new binary)",
                        ));
                    }
                    None
                }
                Ok(IpcResponse::Error { code, message }) => Some(format!("{code}: {message}")),
                Ok(_) => Some(String::from("unexpected IPC response")),
                Err(err) => Some(err.to_string()),
            };
            if let Some(reason) = ipc_err {
                if platform == PlatformKind::Windows {
                    match restart_windows_agent_via_schtasks(executor) {
                        Ok(()) => lines.push(format!(
                            "agent restart: IPC failed ({reason}), restarted scheduled task {WINDOWS_AGENT_TASK_NAME} via schtasks.exe"
                        )),
                        Err(fallback_err) => lines.push(format!(
                            "warning: agent restart failed via IPC ({reason}) and schtasks.exe fallback ({fallback_err}); primary update was kept"
                        )),
                    }
                } else {
                    lines.push(format!(
                        "warning: failed to restart running agent ({reason})"
                    ));
                }
            }
        } else {
            lines.push(String::from(
                "agent restart: skipped (--no-restart); running user agent still uses the previous binary",
            ));
        }
    } else {
        lines.push(String::from("agent restart: not running"));
    }

    if service_online {
        if restart {
            let outcome = if platform == PlatformKind::Windows {
                let marker_dir = (platform == current_platform())
                    .then(|| resolve_system_paths(platform).state_dir);
                if let Some(ref sys_state_dir) = marker_dir {
                    let _ = write_preserve_marker(sys_state_dir, 120_000);
                }
                let res = restart_windows_service(executor);
                if matches!(res, ServiceRestartOutcome::Failed { .. })
                    && let Some(ref sys_state_dir) = marker_dir
                {
                    clear_preserve_marker(sys_state_dir);
                }
                res
            } else {
                ServiceRestartOutcome::ManualRequired
            };
            match outcome {
                ServiceRestartOutcome::RestartedDirect => lines.push(format!(
                    "service restart: restarted system service {WINDOWS_SERVICE_NAME}"
                )),
                ServiceRestartOutcome::RestartedElevated => lines.push(format!(
                    "service restart: restarted system service {WINDOWS_SERVICE_NAME} via UAC elevation"
                )),
                ServiceRestartOutcome::Failed {
                    reason,
                    elevation_attempted,
                } => {
                    let prefix = if elevation_attempted {
                        "UAC elevation was cancelled or failed"
                    } else {
                        "restart failed"
                    };
                    lines.push(format!(
                        "warning: service restart failed ({prefix}: {reason}); binary update was kept, please restart service {WINDOWS_SERVICE_NAME} manually as administrator"
                    ));
                }
                ServiceRestartOutcome::ManualRequired => lines.push(String::from(
                    "note: running system service detected; restart the system service with elevated privileges to activate the new version",
                )),
            }
        } else {
            lines.push(String::from(
                "service restart: skipped (--no-restart); running system service still uses the previous binary",
            ));
        }
    } else {
        lines.push(String::from("service restart: not running"));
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
                config_dir: None,
                state_dir: None,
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
                config_dir: None,
                state_dir: None,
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
                config_dir: None,
                state_dir: None,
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
                stop_tasks: false,
                json: false,
            })
        );
        assert_eq!(
            parse_command(&["bootstrap", "stop", "--mode", "both", "--stop-tasks"]),
            Ok(Command::BootstrapStop {
                dry_run: false,
                mode: BootstrapMode::Both,
                root: None,
                stop_tasks: true,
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
            config_dir: None,
            state_dir: None,
            json: false,
            user: None,
        })
        .expect("install dry-run succeeds");
        assert!(install_out.contains("install plan (dry-run)"));

        let install_json = execute(Command::Install {
            dry_run: true,
            mode: BootstrapMode::User,
            root: Some(bootstrap_root.clone()),
            config_dir: None,
            state_dir: None,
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
            stop_tasks: false,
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

        assert!(!bootstrap_root.exists());
    }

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

        let live_logs = execute(Command::Logs {
            task: String::from("example-daemon"),
            lines: 2,
            state_dir: None,
            ipc: Some(endpoint.clone()),
        })
        .expect("live logs succeeds");
        assert_eq!(live_logs, "[2][stdout] beta\n[3][stdout] gamma");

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

        let offline_status = execute(Command::Status {
            config_dir: Some(cfg_dir),
            ipc: Some(endpoint),
            json: false,
        })
        .expect("offline fallback status succeeds");
        assert!(offline_status.contains("tasks=1"));
        assert!(!offline_status.contains("mode=live"));
    }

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

        let launch_ok = execute(Command::LaunchElevated {
            task: String::from("example-admin"),
            ipc: Some(endpoint.clone()),
        })
        .expect("elevated launch should succeed");
        assert!(launch_ok.contains("launched elevated task `example-admin` pid="));

        let launch_denied = execute(Command::LaunchElevated {
            task: String::from("example-daemon"),
            ipc: Some(endpoint.clone()),
        })
        .expect_err("user-dir elevated task must be denied under strict acl");
        assert!(launch_denied.contains("elevation_denied"));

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
            parse_command(&["self", "update"]),
            Ok(Command::SelfUpdate {
                version: None,
                force: false,
                dry_run: false,
                restart: true,
                ipc: None,
            })
        );
        assert_eq!(
            parse_command(&["self", "update", "--no-restart"]),
            Ok(Command::SelfUpdate {
                version: None,
                force: false,
                dry_run: false,
                restart: false,
                ipc: None,
            })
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
        assert!(usage().contains("--no-restart"));
        assert!(usage().contains("--restart"));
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

        let hint_out = finalize_self_update_output(&report, false, &endpoint, "tcp://127.0.0.1:1");
        assert!(hint_out.contains("agent restart: skipped (--no-restart)"));
        assert!(hint_out.contains("service restart: not running"));
        assert!(!stop.load(Ordering::SeqCst));

        let restart_out =
            finalize_self_update_output(&report, true, &endpoint, "tcp://127.0.0.1:1");
        assert!(restart_out.contains("agent restart: restarted running agent"));
        assert!(stop.load(Ordering::SeqCst));

        server.join();
    }

    struct FakeCommandExecutor {
        calls: std::sync::Mutex<Vec<CommandInvocation>>,
        responses: std::sync::Mutex<std::collections::VecDeque<Result<(), String>>>,
    }

    impl FakeCommandExecutor {
        fn new(responses: Vec<Result<(), &str>>) -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                responses: std::sync::Mutex::new(
                    responses
                        .into_iter()
                        .map(|r| r.map_err(String::from))
                        .collect(),
                ),
            }
        }

        fn recorded(&self) -> Vec<CommandInvocation> {
            self.calls.lock().expect("lock calls").clone()
        }
    }

    impl CommandExecutor for FakeCommandExecutor {
        fn run(
            &self,
            cmd: &CommandInvocation,
        ) -> Result<pengj_env_core::bootstrap::CommandOutput, pengj_env_core::CoreError> {
            self.calls.lock().expect("lock calls").push(cmd.clone());
            let next = self
                .responses
                .lock()
                .expect("lock responses")
                .pop_front()
                .unwrap_or(Ok(()));
            match next {
                Ok(()) => Ok(pengj_env_core::bootstrap::CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                Err(msg) => Err(pengj_env_core::CoreError::Process(msg)),
            }
        }
    }

    #[test]
    fn windows_mirror_dir_resolution_and_sync_prevent_drift() {
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"C:\ProgramData\pengj-env\bin"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            Some(PathBuf::from(r"C:\Users\demo\AppData\Local\pengj-env\bin"))
        );
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"c:\users\demo\appdata\local\pengj-env\bin\"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            Some(PathBuf::from(r"C:\ProgramData\pengj-env\bin"))
        );
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"D:\custom\bin"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            None
        );

        let tmp = TempDir::new().expect("temp dir");
        let primary = tmp.path().join("primary");
        let mirror = tmp.path().join("mirror");
        fs::create_dir_all(&primary).expect("create primary");
        fs::write(primary.join("pengj-env.exe"), b"new-cli").expect("write new cli");
        fs::write(primary.join("pengj-env-gui.exe"), b"new-gui").expect("write new gui");

        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::SkippedMissing {
                mirror_dir: mirror.clone()
            }
        );

        fs::create_dir_all(&mirror).expect("create mirror");
        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::SkippedMissing {
                mirror_dir: mirror.clone()
            }
        );

        fs::write(mirror.join("pengj-env.exe"), b"old-cli").expect("write old cli");
        fs::write(mirror.join("pengj-env-gui.exe"), b"old-gui").expect("write old gui");
        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::Synced {
                mirror_dir: mirror.clone(),
                files: vec![
                    String::from("pengj-env.exe"),
                    String::from("pengj-env-gui.exe"),
                ],
            }
        );
        assert_eq!(
            fs::read(mirror.join("pengj-env.exe")).expect("read synced cli"),
            b"new-cli"
        );
        assert_eq!(
            fs::read(mirror.join("pengj-env-gui.exe")).expect("read synced gui"),
            b"new-gui"
        );
    }

    #[test]
    fn windows_service_restart_handles_direct_and_uac_fallback() {
        let direct_exec = FakeCommandExecutor::new(vec![Ok(())]);
        assert_eq!(
            restart_windows_service(&direct_exec),
            ServiceRestartOutcome::RestartedDirect
        );
        assert_eq!(direct_exec.recorded().len(), 1);

        let uac_ok_exec = FakeCommandExecutor::new(vec![Err("Access is denied"), Ok(())]);
        assert_eq!(
            restart_windows_service(&uac_ok_exec),
            ServiceRestartOutcome::RestartedElevated
        );
        let calls = uac_ok_exec.recorded();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].args.iter().any(|a| a.contains("-Verb RunAs")));

        let uac_cancel_exec = FakeCommandExecutor::new(vec![
            Err("permission denied"),
            Err("The operation was canceled by the user"),
        ]);
        assert_eq!(
            restart_windows_service(&uac_cancel_exec),
            ServiceRestartOutcome::Failed {
                reason: String::from("process error: The operation was canceled by the user"),
                elevation_attempted: true,
            }
        );

        let other_err_exec = FakeCommandExecutor::new(vec![Err("service does not exist")]);
        assert_eq!(
            restart_windows_service(&other_err_exec),
            ServiceRestartOutcome::Failed {
                reason: String::from("process error: service does not exist"),
                elevation_attempted: false,
            }
        );
        assert_eq!(other_err_exec.recorded().len(), 1);
    }

    #[test]
    fn parses_install_config_and_state_dir_flags() {
        assert_eq!(
            parse_command(&[
                "install",
                "--mode",
                "user",
                "--config",
                "/etc/pengj-env",
                "--state-dir",
                "/var/lib/pengj-env",
                "--dry-run"
            ]),
            Ok(Command::Install {
                dry_run: true,
                mode: BootstrapMode::User,
                root: None,
                config_dir: Some(PathBuf::from("/etc/pengj-env")),
                state_dir: Some(PathBuf::from("/var/lib/pengj-env")),
                json: false,
                user: None,
            })
        );
        assert!(parse_command(&["install", "--config"]).is_err());
        assert!(parse_command(&["install", "--state-dir"]).is_err());
    }

    #[test]
    fn self_update_windows_agent_ipc_shutdown_triggers_schtasks_run() {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_handler = Arc::clone(&stop);
        let agent_server = spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(move |req| match req {
                IpcRequest::Status => IpcResponse::Ack {
                    message: String::from("online"),
                },
                IpcRequest::ShutdownPreserve | IpcRequest::Shutdown => {
                    stop_for_handler.store(true, Ordering::SeqCst);
                    IpcResponse::Ack {
                        message: String::from("shutting down"),
                    }
                }
                _ => IpcResponse::Ack {
                    message: String::from("ok"),
                },
            }),
            Arc::clone(&stop),
        )
        .expect("spawn fake agent ipc");

        let report = SelfUpdateReport {
            current_version: String::from("0.2.0"),
            target_tag: String::from("v0.3.0"),
            target_version: String::from("0.3.0"),
            asset_name: String::from("pengj-env-windows-x86_64.zip"),
            sha256: Some(String::from("cafebabe")),
            install_dir: PathBuf::from(r"C:\ProgramData\pengj-env\bin"),
            replaced_files: vec![String::from("pengj-env.exe")],
            skipped_up_to_date: false,
            dry_run: false,
        };
        let exec = FakeCommandExecutor::new(vec![Ok(())]);

        let out = finalize_self_update_output_with_deps(
            &report,
            true,
            agent_server.bound_endpoint(),
            "tcp://127.0.0.1:1",
            PlatformKind::Windows,
            &exec,
            &MirrorSyncOutcome::NotApplicable,
        );

        assert!(out.contains("started scheduled task"));
        assert!(out.contains("schtasks.exe"));
        let calls = exec.recorded();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, "schtasks.exe");
        assert_eq!(calls[0].args, vec!["/Run", "/TN", WINDOWS_AGENT_TASK_NAME]);

        agent_server.join();
    }

    #[test]
    fn self_update_receipt_covers_windows_agent_fallback_service_uac_and_mirror_sync() {
        let stop = Arc::new(AtomicBool::new(false));
        let agent_server = spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(|req| match req {
                IpcRequest::Status => IpcResponse::Ack {
                    message: String::from("online"),
                },
                _ => IpcResponse::Error {
                    code: String::from("busy"),
                    message: String::from("cannot shutdown"),
                },
            }),
            Arc::clone(&stop),
        )
        .expect("spawn fake agent ipc");
        let service_server = spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(|_| IpcResponse::Ack {
                message: String::from("service online"),
            }),
            Arc::clone(&stop),
        )
        .expect("spawn fake service ipc");

        let report = SelfUpdateReport {
            current_version: String::from("0.2.0"),
            target_tag: String::from("v0.3.0"),
            target_version: String::from("0.3.0"),
            asset_name: String::from("pengj-env-windows-x86_64.zip"),
            sha256: Some(String::from("cafebabe")),
            install_dir: PathBuf::from(r"C:\ProgramData\pengj-env\bin"),
            replaced_files: vec![
                String::from("pengj-env.exe"),
                String::from("pengj-env-gui.exe"),
            ],
            skipped_up_to_date: false,
            dry_run: false,
        };
        let mirror = MirrorSyncOutcome::Synced {
            mirror_dir: PathBuf::from(r"C:\Users\demo\AppData\Local\pengj-env\bin"),
            files: vec![
                String::from("pengj-env.exe"),
                String::from("pengj-env-gui.exe"),
            ],
        };
        let exec = FakeCommandExecutor::new(vec![
            Err("not running"),
            Ok(()),
            Err("Access is denied"),
            Ok(()),
        ]);

        let out = finalize_self_update_output_with_deps(
            &report,
            true,
            agent_server.bound_endpoint(),
            service_server.bound_endpoint(),
            PlatformKind::Windows,
            &exec,
            &mirror,
        );

        assert!(out.contains("mirror sync: updated"));
        assert!(out.contains("schtasks.exe"));
        assert!(out.contains("via UAC elevation"));

        let calls = exec.recorded();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].program, "schtasks.exe");
        assert_eq!(calls[1].program, "schtasks.exe");
        assert_eq!(calls[2].program, "powershell.exe");
        assert_eq!(calls[3].program, "powershell.exe");

        stop.store(true, Ordering::SeqCst);
        agent_server.join();
        service_server.join();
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

    #[test]
    fn parse_repo_subcommands_support_system_flag() {
        let sys_cfg = resolve_system_paths(current_platform()).config_dir;
        assert_eq!(
            parse_command(&["repo", "status", "--system"]).unwrap(),
            Command::RepoStatus {
                config_dir: Some(sys_cfg.clone()),
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["repo", "pull", "--system", "--dry-run"]).unwrap(),
            Command::RepoPull {
                config_dir: Some(sys_cfg.clone()),
                dry_run: true,
                reload: true,
                ipc: None,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["repo", "push", "--system", "-m", "sync"]).unwrap(),
            Command::RepoPush {
                message: String::from("sync"),
                config_dir: Some(sys_cfg.clone()),
                dry_run: false,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["repo", "bind", "owner/repo", "--system"]).unwrap(),
            Command::RepoBind {
                target: String::from("owner/repo"),
                branch: String::from("main"),
                config_dir: Some(sys_cfg.clone()),
                dry_run: false,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["dotfiles", "status", "--system", "--prune", "--json"]).unwrap(),
            Command::DotfilesStatus {
                config_dir: Some(sys_cfg.clone()),
                state_dir: None,
                prune: true,
                json: true,
            }
        );
        assert_eq!(
            parse_command(&["dotfiles", "sync", "--system", "--dry-run", "--force"]).unwrap(),
            Command::DotfilesSync {
                config_dir: Some(sys_cfg.clone()),
                state_dir: None,
                dry_run: true,
                force: true,
                prune: false,
                json: false,
            }
        );
        assert_eq!(
            parse_command(&["dotfiles", "collect", "wt-settings", "--system"]).unwrap(),
            Command::DotfilesCollect {
                id: Some(String::from("wt-settings")),
                config_dir: Some(sys_cfg),
                state_dir: None,
                dry_run: false,
                json: false,
            }
        );
    }

    #[test]
    fn cli_dotfiles_end_to_end_sync_status_and_collect() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        let target_dir = tmp.path().join("target");
        std::fs::create_dir_all(cfg_dir.join("config.d")).unwrap();
        std::fs::create_dir_all(cfg_dir.join("dotfiles")).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::write(cfg_dir.join("dotfiles/app.conf"), "v=1\n").unwrap();
        let target_file = target_dir.join("app.conf");
        std::fs::write(
            cfg_dir.join("config.d/dotfiles.toml"),
            format!(
                "[[dotfiles]]\nid = \"app-conf\"\nsource = \"dotfiles/app.conf\"\ntarget = \"{}\"\nmode = \"copy\"\n",
                target_file.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();

        let status_out = execute(Command::DotfilesStatus {
            config_dir: Some(cfg_dir.clone()),
            state_dir: Some(state_dir.clone()),
            prune: false,
            json: false,
        })
        .unwrap();
        assert!(status_out.contains("[create] app-conf"));

        let sync_out = execute(Command::DotfilesSync {
            config_dir: Some(cfg_dir.clone()),
            state_dir: Some(state_dir.clone()),
            dry_run: false,
            force: false,
            prune: false,
            json: false,
        })
        .unwrap();
        assert!(sync_out.contains("applied=1"));
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "v=1\n");

        std::fs::write(&target_file, "v=2\n").unwrap();
        let drifted = execute(Command::DotfilesStatus {
            config_dir: Some(cfg_dir.clone()),
            state_dir: Some(state_dir.clone()),
            prune: false,
            json: false,
        })
        .unwrap();
        assert!(drifted.contains("[local_modified] app-conf"));

        let collect_out = execute(Command::DotfilesCollect {
            id: Some(String::from("app-conf")),
            config_dir: Some(cfg_dir.clone()),
            state_dir: Some(state_dir.clone()),
            dry_run: false,
            json: false,
        })
        .unwrap();
        assert!(collect_out.contains("collected=1"));
        assert_eq!(
            std::fs::read_to_string(cfg_dir.join("dotfiles/app.conf")).unwrap(),
            "v=2\n"
        );
    }

    #[test]
    fn parses_cred_subcommands_and_flags() {
        assert_eq!(
            parse_command(&[
                "cred",
                "set",
                "development",
                "--password-stdin",
                "--state-dir",
                "/tmp/st"
            ])
            .unwrap(),
            Command::CredSet {
                account: String::from("development"),
                password_stdin: true,
                state_dir: Some(PathBuf::from("/tmp/st")),
            }
        );
        assert_eq!(
            parse_command(&["cred", "remove", "development"]).unwrap(),
            Command::CredRemove {
                account: String::from("development"),
                state_dir: None,
            }
        );
        assert_eq!(
            parse_command(&["cred", "list", "--json"]).unwrap(),
            Command::CredList {
                state_dir: None,
                json: true,
            }
        );
        assert!(parse_command(&["cred"]).is_err());
        assert!(parse_command(&["cred", "set"]).is_err());
        assert!(parse_command(&["cred", "remove"]).is_err());
    }

    #[test]
    fn bootstrap_stop_preserves_by_default_and_shuts_down_with_stop_tasks() {
        use pengj_env_core::bootstrap::CommandOutput;
        use std::sync::Mutex;

        #[derive(Default)]
        struct RecordingExecutor {
            commands: Mutex<Vec<CommandInvocation>>,
        }
        impl CommandExecutor for RecordingExecutor {
            fn run(
                &self,
                cmd: &CommandInvocation,
            ) -> Result<CommandOutput, pengj_env_core::CoreError> {
                self.commands.lock().expect("lock").push(cmd.clone());
                Ok(CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let opts = BootstrapOptions {
            binary_path: PathBuf::from("pengj-env"),
            mode: BootstrapMode::Both,
            dry_run: false,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: None,
        };

        let win_exec = RecordingExecutor::default();
        let mut win_default_reqs = Vec::new();
        run_bootstrap_stop_with_ipc(PlatformKind::Windows, &opts, false, &win_exec, |ep, req| {
            win_default_reqs.push((ep.to_string(), req.clone()));
            Ok(IpcResponse::Ack {
                message: String::from("ok"),
            })
        })
        .expect("windows default bootstrap stop");
        assert_eq!(win_default_reqs.len(), 1);
        assert_eq!(win_default_reqs[0].1, IpcRequest::ShutdownPreserve);

        let linux_exec = RecordingExecutor::default();
        let mut linux_stop_tasks_reqs = Vec::new();
        run_bootstrap_stop_with_ipc(PlatformKind::Linux, &opts, true, &linux_exec, |ep, req| {
            linux_stop_tasks_reqs.push((ep.to_string(), req.clone()));
            Ok(IpcResponse::Ack {
                message: String::from("ok"),
            })
        })
        .expect("linux bootstrap stop --stop-tasks");
        assert_eq!(linux_stop_tasks_reqs.len(), 2);
        assert!(
            linux_stop_tasks_reqs
                .iter()
                .all(|(_, req)| *req == IpcRequest::Shutdown)
        );
    }

    #[test]
    fn service_loop_detaches_on_normal_stop_and_terminates_on_os_shutdown() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::write(cfg_dir.join("config.toml"), "tasks = []\n").expect("write config");

        let stop_normal = Arc::new(AtomicBool::new(true));
        let os_shutdown_false = Arc::new(AtomicBool::new(false));
        run_service_loop(
            cfg_dir.clone(),
            None,
            state_dir.clone(),
            String::from("tcp://127.0.0.1:0"),
            stop_normal,
            os_shutdown_false,
        )
        .expect("normal service stop");
        assert!(state_dir.join("daemons-system.json").exists());

        let stop_os = Arc::new(AtomicBool::new(true));
        let os_shutdown_true = Arc::new(AtomicBool::new(true));
        run_service_loop(
            cfg_dir,
            None,
            state_dir.clone(),
            String::from("tcp://127.0.0.1:0"),
            stop_os,
            os_shutdown_true,
        )
        .expect("os shutdown service stop");
        assert!(!state_dir.join("daemons-system.json").exists());
    }
}
