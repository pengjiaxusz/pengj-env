//! `pengj-env-gui` 独立桌面客户端二进制入口（工单 #13 / #18，ADR-0006）。
//!
//! 本进程按需启动、关闭即退出，通过本机 NDJSON IPC 聚合连接 `Agent` 与 `Service`，
//! 并在无后台运行时自动进入 `OfflineFallback` 离线只读模式；默认启动原生跨平台窗口，
//! `--headless-check` 用于无显示服务器的 CI 布局几何校验。

#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use pengj_env_core::ipc::default_ipc_endpoint;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_ui::client::{ControlPlaneClient, LocalControlPlaneClient};
use pengj_env_ui::layout::{DEFAULT_VIEWPORT, verify_layout};
use pengj_env_ui::state::{
    NavPage, UiAction, UiState, reduce, set_store_theme_preference, store_theme_preference,
};
use pengj_env_ui::window::{UI_SETTINGS_FILE_NAME, WindowHostConfig, run_windowed};
use unbound_ui::settings::{
    FileSettingsPersistence, MigrationPipeline, SettingsPersistenceBackend,
};
use unbound_ui::theme::ThemePreference;

/// `pengj-env-gui` 命令行运行选项。
#[derive(Debug, Clone, PartialEq, Eq)]
struct GuiArgs {
    config_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    agent_ipc: Option<String>,
    service_ipc: Option<String>,
    page: NavPage,
    theme: Option<ThemePreference>,
    headless_check: bool,
    show_help: bool,
    show_version: bool,
}

impl Default for GuiArgs {
    fn default() -> Self {
        Self {
            config_dir: None,
            state_dir: None,
            agent_ipc: None,
            service_ipc: None,
            page: NavPage::Tasks,
            theme: None,
            headless_check: false,
            show_help: false,
            show_version: false,
        }
    }
}

fn parse_args(args: &[&str]) -> Result<GuiArgs, String> {
    let mut parsed = GuiArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-h" | "--help" => {
                parsed.show_help = true;
                i += 1;
            }
            "-V" | "--version" => {
                parsed.show_version = true;
                i += 1;
            }
            "--headless-check" => {
                parsed.headless_check = true;
                i += 1;
            }
            "--config" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--config requires a directory path"))?;
                parsed.config_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--state-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--state-dir requires a directory path"))?;
                parsed.state_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--agent-ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--agent-ipc requires an endpoint"))?;
                parsed.agent_ipc = Some((*val).to_string());
                i += 2;
            }
            "--service-ipc" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| String::from("--service-ipc requires an endpoint"))?;
                parsed.service_ipc = Some((*val).to_string());
                i += 2;
            }
            "--page" => {
                let val = args.get(i + 1).ok_or_else(|| {
                    String::from(
                        "--page requires tasks|logs|env|shims|config|bootstrap|system|settings",
                    )
                })?;
                parsed.page = match *val {
                    "tasks" => NavPage::Tasks,
                    "logs" => NavPage::Logs,
                    "env" => NavPage::Env,
                    "shims" => NavPage::Shims,
                    "config" => NavPage::Config,
                    "bootstrap" => NavPage::Bootstrap,
                    "system" => NavPage::System,
                    "settings" => NavPage::Settings,
                    other => return Err(format!("invalid --page value: {other}")),
                };
                i += 2;
            }
            "--theme" => {
                let val = args.get(i + 1).ok_or_else(|| {
                    String::from("--theme requires system|dark|light|high-contrast")
                })?;
                parsed.theme = Some(match *val {
                    "system" => ThemePreference::System,
                    "dark" => ThemePreference::Dark,
                    "light" => ThemePreference::Light,
                    "high-contrast" => ThemePreference::HighContrast,
                    other => return Err(format!("invalid --theme value: {other}")),
                });
                i += 2;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(parsed)
}

fn usage() -> &'static str {
    "pengj-env-gui - Cross-platform desktop client (unbound-ui)\n\
     \n\
     USAGE:\n\
       pengj-env-gui [OPTIONS]\n\
     \n\
     OPTIONS:\n\
       --config <dir>           Override configuration directory\n\
       --state-dir <dir>        Override state/log directory\n\
       --agent-ipc <endpoint>   Override Agent IPC endpoint\n\
       --service-ipc <endpoint> Override Service IPC endpoint\n\
       --page <tasks|logs|env|shims|config|bootstrap|system|settings> Initial navigation page\n\
       --theme <system|dark|light|high-contrast> Initial color theme preference\n\
       --headless-check         Run unbound-headless layout verification and print JSON report\n\
       -V, --version            Print version\n\
       -h, --help               Print this help message"
}

fn build_client(args: &GuiArgs) -> LocalControlPlaneClient {
    let paths = HostBackend.default_paths();
    LocalControlPlaneClient {
        config_dir: args.config_dir.clone().unwrap_or(paths.config_dir),
        state_dir: args.state_dir.clone().unwrap_or(paths.state_dir),
        agent_endpoint: args
            .agent_ipc
            .clone()
            .unwrap_or_else(|| default_ipc_endpoint("agent")),
        service_endpoint: args
            .service_ipc
            .clone()
            .unwrap_or_else(|| default_ipc_endpoint("service")),
    }
}

fn run_gui(args: GuiArgs) -> Result<Option<String>, String> {
    if args.show_help {
        return Ok(Some(usage().to_string()));
    }
    if args.show_version {
        return Ok(Some(format!("pengj-env-gui {}", env!("CARGO_PKG_VERSION"))));
    }

    let client = build_client(&args);
    let settings_path = client.config_dir.join(UI_SETTINGS_FILE_NAME);
    let mut persisted_settings = FileSettingsPersistence::new(&settings_path)
        .load(&MigrationPipeline::default())
        .map(|res| res.store)
        .unwrap_or_default();
    if let Some(theme_override) = args.theme {
        set_store_theme_preference(&mut persisted_settings, theme_override);
    }
    // 启动首次水合完成后锚定 SoftRestart 基线，避免非默认持久化值触发虚假重启提示条。
    persisted_settings.capture_soft_restart_baseline();

    let status = client.fetch_status();

    let mut state = UiState {
        page: args.page,
        theme: store_theme_preference(&persisted_settings),
        settings: persisted_settings,
        ..UiState::default()
    };
    reduce(&mut state, UiAction::ApplyStatus(Box::new(status)));

    if let Some(selected) = state.selected_task.clone()
        && let Some(task) = state.tasks.iter().find(|t| t.name == selected)
        && let Ok(lines) = client.fetch_logs(&selected, task.scope, state.log_limit)
    {
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: selected,
                lines,
            },
        );
    }

    if args.headless_check {
        let mut page_reports = Vec::new();
        let mut all_clean = true;
        for page in [
            NavPage::Tasks,
            NavPage::Logs,
            NavPage::Env,
            NavPage::Shims,
            NavPage::Config,
            NavPage::Bootstrap,
            NavPage::System,
            NavPage::Settings,
        ] {
            let mut probe_state = state.clone();
            probe_state.page = page;
            let report = verify_layout(&probe_state, DEFAULT_VIEWPORT);
            if !report.is_clean() {
                all_clean = false;
            }
            page_reports.push(serde_json::json!({
                "page": page,
                "nodes": report.nodes,
                "clean": report.is_clean(),
                "error_count": report.diagnostics.len(),
            }));
        }

        let summary = serde_json::json!({
            "framework": "unbound-ui",
            "theme": state.theme,
            "offline_fallback": state.offline_fallback,
            "agent_connection": state.agent_connection,
            "service_connection": state.service_connection,
            "task_count": state.tasks.len(),
            "all_clean": all_clean,
            "pages": page_reports,
        });
        let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
        if all_clean {
            return Ok(Some(text));
        }
        return Err(format!(
            "unbound-headless layout verification failed:\n{text}"
        ));
    }

    // 默认路径：启动原生可交互桌面窗口（Windows Win32 / Linux Wayland+X11 + Vulkan 1.3）
    let window_cfg = WindowHostConfig {
        settings_path: Some(settings_path),
        ..WindowHostConfig::default()
    };
    run_windowed(client, state, window_cfg)?;
    Ok(None)
}

fn main() -> ExitCode {
    let raw: Vec<String> = env::args().skip(1).collect();
    let refs: Vec<&str> = raw.iter().map(String::as_str).collect();
    match parse_args(&refs).and_then(run_gui) {
        Ok(Some(out)) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{GuiArgs, parse_args, run_gui};
    use pengj_env_ui::state::NavPage;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::TempDir;
    use unbound_ui::theme::ThemePreference;

    #[test]
    fn parses_gui_cli_arguments() {
        let parsed = parse_args(&[
            "--page",
            "settings",
            "--theme",
            "system",
            "--headless-check",
            "--config",
            "/tmp/cfg",
        ])
        .expect("parse args");
        assert_eq!(parsed.page, NavPage::Settings);
        assert_eq!(parsed.theme, Some(ThemePreference::System));
        assert!(parsed.headless_check);
        assert_eq!(parsed.config_dir, Some(PathBuf::from("/tmp/cfg")));
    }

    #[test]
    fn headless_check_verifies_all_eight_pages_and_outputs_clean_json() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create cfg");
        fs::write(
            cfg_dir.join("config.toml"),
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
"#,
        )
        .expect("write config");

        let args = GuiArgs {
            config_dir: Some(cfg_dir),
            state_dir: Some(state_dir),
            agent_ipc: Some(String::from("tcp://127.0.0.1:1")),
            service_ipc: Some(String::from("tcp://127.0.0.1:1")),
            headless_check: true,
            ..GuiArgs::default()
        };

        let out = run_gui(args)
            .expect("headless check succeeds")
            .expect("json output");
        let val: serde_json::Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(val["framework"], "unbound-ui");
        assert_eq!(val["all_clean"], true);
        assert_eq!(val["offline_fallback"], true);
        assert_eq!(val["task_count"], 1);
        assert_eq!(val["pages"].as_array().expect("pages array").len(), 8);
    }
}
