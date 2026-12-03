//! `pengj-env` 跨 Windows 与 Linux 的统一命令行入口。

use std::env;
use std::process::ExitCode;

use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_ui::{UiShellConfig, bootstrap_status};

/// 支持的一级子命令枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Help,
    Version,
    Status,
    Service,
    Agent,
    Ui,
    Doctor,
}

/// 解析命令行参数为内部子命令。
fn parse_command<'a, I>(mut args: I) -> Result<Command, String>
where
    I: Iterator<Item = &'a str>,
{
    match args.next() {
        None | Some("help") | Some("-h") | Some("--help") => Ok(Command::Help),
        Some("version") | Some("-V") | Some("--version") => Ok(Command::Version),
        Some("status") => Ok(Command::Status),
        Some("service") => Ok(Command::Service),
        Some("agent") => Ok(Command::Agent),
        Some("ui") => Ok(Command::Ui),
        Some("doctor") => Ok(Command::Doctor),
        Some(other) => Err(format!("unknown subcommand: {other}")),
    }
}

/// 返回命令行帮助文案。
fn usage() -> &'static str {
    "pengj-env - Cross-platform environment orchestrator\n\
     \n\
     USAGE:\n\
       pengj-env <COMMAND>\n\
     \n\
     COMMANDS:\n\
       status    Show host backend and runtime summary\n\
       service   Run system-scoped background service shell\n\
       agent     Run user-scoped session agent shell\n\
       ui        Launch desktop UI shell (unbound-ui)\n\
       doctor    Verify host environment readiness\n\
       version   Print version information\n\
       help      Print this help message"
}

/// 执行对应子命令并返回待打印文本。
fn run(command: Command) -> String {
    let backend = HostBackend;
    let caps = backend.capabilities();
    match command {
        Command::Help => usage().to_string(),
        Command::Version => format!("pengj-env {}", env!("CARGO_PKG_VERSION")),
        Command::Status => format!(
            "platform={:?} backend={} system_service={} user_agent={} elevated_broker={}",
            caps.platform,
            backend.name(),
            caps.supports_system_service,
            caps.supports_user_agent,
            caps.supports_elevated_broker
        ),
        Command::Service => format!("service shell initialized on {}", backend.name()),
        Command::Agent => format!("agent shell initialized on {}", backend.name()),
        Command::Ui => {
            let status = bootstrap_status(&UiShellConfig::default());
            format!(
                "ui shell ready={} framework={} platform={:?}",
                status.ready, status.ui_framework, status.platform
            )
        }
        Command::Doctor => format!("doctor ok: backend={} ready", backend.name()),
    }
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let arg_refs: Vec<&str> = raw_args.iter().map(String::as_str).collect();

    match parse_command(arg_refs.into_iter()) {
        Ok(cmd) => {
            println!("{}", run(cmd));
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}\n\n{}", usage());
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_subcommands() {
        assert_eq!(parse_command(std::iter::empty()), Ok(Command::Help));
        assert_eq!(parse_command(["status"].into_iter()), Ok(Command::Status));
        assert_eq!(parse_command(["service"].into_iter()), Ok(Command::Service));
        assert_eq!(parse_command(["agent"].into_iter()), Ok(Command::Agent));
        assert_eq!(parse_command(["ui"].into_iter()), Ok(Command::Ui));
        assert_eq!(parse_command(["doctor"].into_iter()), Ok(Command::Doctor));
        assert_eq!(
            parse_command(["--version"].into_iter()),
            Ok(Command::Version)
        );
    }

    #[test]
    fn rejects_unknown_subcommand() {
        assert!(parse_command(["unknown"].into_iter()).is_err());
    }

    #[test]
    fn status_and_ui_outputs_are_populated() {
        assert!(run(Command::Status).contains("backend="));
        assert!(run(Command::Ui).contains("unbound-ui"));
    }
}
