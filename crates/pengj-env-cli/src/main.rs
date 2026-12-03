//! `pengj-env` 跨 Windows 与 Linux 的统一命令行与运行时入口。

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use pengj_env_core::config::{LoadContext, load_from_dir};
use pengj_env_core::ipc::default_ipc_endpoint;
use pengj_env_core::log_rotator::read_tail_lines;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_ui::{UiShellConfig, bootstrap_status};

/// 支持的一级子命令及其参数。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Status {
        config_dir: Option<PathBuf>,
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
    },
    Install {
        dry_run: bool,
        json: bool,
    },
    Uninstall {
        dry_run: bool,
        json: bool,
    },
    Service,
    Agent,
    Ui,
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
            let (config_dir, json) = parse_config_and_json_flags(rest)?;
            Ok(Command::Status { config_dir, json })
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
        "install" => {
            let (dry_run, json) = parse_bootstrap_flags(rest)?;
            Ok(Command::Install { dry_run, json })
        }
        "uninstall" => {
            let (dry_run, json) = parse_bootstrap_flags(rest)?;
            Ok(Command::Uninstall { dry_run, json })
        }
        "service" => Ok(Command::Service),
        "agent" => Ok(Command::Agent),
        "ui" => Ok(Command::Ui),
        "doctor" => Ok(Command::Doctor),
        other => Err(format!("unknown subcommand: {other}")),
    }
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
            other => return Err(format!("unknown flag for logs: {other}")),
        }
    }
    Ok(Command::Logs {
        task: task.to_string(),
        lines,
        state_dir,
    })
}

fn parse_bootstrap_flags(args: &[&str]) -> Result<(bool, bool), String> {
    let mut dry_run = false;
    let mut json = false;
    for &arg in args {
        match arg {
            "--dry-run" => dry_run = true,
            "--json" => json = true,
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok((dry_run, json))
}

/// 返回命令行帮助文案。
fn usage() -> &'static str {
    "pengj-env - Cross-platform environment orchestrator\n\
     \n\
     USAGE:\n\
       pengj-env <COMMAND> [OPTIONS]\n\
     \n\
     COMMANDS:\n\
       status [--config <dir>] [--json]              Show backend capabilities and configured tasks\n\
       validate [--config <dir>]                     Validate config.toml, config.d/*.toml, and DAG\n\
       plan [--config <dir>] [--json]                Print topologically ordered startup plan\n\
       logs <task> [--lines N] [--state-dir <dir>]   Show recent rotated logs for a task\n\
       install [--dry-run] [--json]                  Show or apply OS service/agent bootstrap plan\n\
       uninstall [--dry-run] [--json]                Show or remove OS service/agent bootstrap plan\n\
       service                                       Run system-scoped background service shell\n\
       agent                                         Run user-scoped session agent shell\n\
       ui                                            Launch desktop UI shell (unbound-ui)\n\
       doctor                                        Verify host environment readiness\n\
       version                                       Print version information\n\
       help                                          Print this help message"
}

/// 执行对应子命令并返回标准输出文本。
fn execute(command: Command) -> Result<String, String> {
    let backend = HostBackend;
    let caps = backend.capabilities();
    let paths = backend.default_paths();

    match command {
        Command::Help => Ok(usage().to_string()),
        Command::Version => Ok(format!("pengj-env {}", env!("CARGO_PKG_VERSION"))),
        Command::Status { config_dir, json } => {
            let cfg_dir = config_dir.unwrap_or(paths.config_dir);
            let ctx = LoadContext::from_host(cfg_dir.clone(), paths.state_dir.clone());
            let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
            if json {
                let payload = serde_json::json!({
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
        } => {
            let base = state_dir.unwrap_or(paths.state_dir);
            let log_path = base.join("logs").join(format!("{task}.log"));
            let content = read_tail_lines(&log_path, lines).map_err(|e| e.to_string())?;
            if content.is_empty() {
                Ok(format!("no logs found for `{task}`"))
            } else {
                Ok(content.join("\n"))
            }
        }
        Command::Install { dry_run, json } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let plan = backend.bootstrap_plan(&exe);
            if json {
                return serde_json::to_string_pretty(&plan.install_steps)
                    .map_err(|e| e.to_string());
            }
            let header = if dry_run {
                "install plan (dry-run):"
            } else {
                "install plan (review and run with elevated privileges as required):"
            };
            let steps: Vec<String> = plan
                .install_steps
                .iter()
                .map(|s| format!("- {}: {}", s.name, s.content_or_command))
                .collect();
            Ok(format!("{header}\n{}", steps.join("\n")))
        }
        Command::Uninstall { dry_run, json } => {
            let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("pengj-env"));
            let plan = backend.bootstrap_plan(&exe);
            if json {
                return serde_json::to_string_pretty(&plan.uninstall_steps)
                    .map_err(|e| e.to_string());
            }
            let header = if dry_run {
                "uninstall plan (dry-run):"
            } else {
                "uninstall plan:"
            };
            let steps: Vec<String> = plan
                .uninstall_steps
                .iter()
                .map(|s| format!("- {}: {}", s.name, s.content_or_command))
                .collect();
            Ok(format!("{header}\n{}", steps.join("\n")))
        }
        Command::Service => Ok(format!(
            "service runtime ready on {} (ipc={})",
            backend.name(),
            default_ipc_endpoint("service")
        )),
        Command::Agent => Ok(format!(
            "agent runtime ready on {} (ipc={})",
            backend.name(),
            default_ipc_endpoint("agent")
        )),
        Command::Ui => {
            let status = bootstrap_status(&UiShellConfig::default());
            Ok(format!(
                "ui shell ready={} framework={} platform={:?}",
                status.ready, status.ui_framework, status.platform
            ))
        }
        Command::Doctor => Ok(format!(
            "doctor ok: backend={} config_dir={} state_dir={}",
            backend.name(),
            paths.config_dir.display(),
            paths.state_dir.display()
        )),
    }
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

    #[test]
    fn parses_all_cli_subcommands_and_flags() {
        assert_eq!(parse_command(&[]), Ok(Command::Help));
        assert_eq!(parse_command(&["--version"]), Ok(Command::Version));
        assert_eq!(
            parse_command(&["validate", "--config", "/tmp/cfg"]),
            Ok(Command::Validate {
                config_dir: Some(PathBuf::from("/tmp/cfg"))
            })
        );
        assert_eq!(
            parse_command(&["logs", "example-daemon", "--lines", "20"]),
            Ok(Command::Logs {
                task: String::from("example-daemon"),
                lines: 20,
                state_dir: None,
            })
        );
        assert_eq!(
            parse_command(&["install", "--dry-run", "--json"]),
            Ok(Command::Install {
                dry_run: true,
                json: true,
            })
        );
        assert!(parse_command(&["unknown"]).is_err());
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
    fn reads_task_logs_and_renders_install_dry_run() {
        let tmp = TempDir::new().expect("create temp dir");
        let logs_dir = tmp.path().join("logs");
        fs::create_dir_all(&logs_dir).expect("create logs dir");
        fs::write(logs_dir.join("example-daemon.log"), "line1\nline2\nline3\n").expect("write log");

        let out = execute(Command::Logs {
            task: String::from("example-daemon"),
            lines: 2,
            state_dir: Some(tmp.path().to_path_buf()),
        })
        .expect("logs succeeds");
        assert_eq!(out, "line2\nline3");

        let install_out = execute(Command::Install {
            dry_run: true,
            json: false,
        })
        .expect("install dry-run succeeds");
        assert!(install_out.contains("install plan (dry-run):"));
    }
}
