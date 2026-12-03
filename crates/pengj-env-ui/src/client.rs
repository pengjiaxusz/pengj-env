//! 双作用域本机控制面聚合客户端与离线只读降级层（工单 #11）。
//!
//! 负责聚合本机 `Agent`（`User`）与 `Service`（`System`）两个 NDJSON IPC 端点，
//! 并在两者均不可连时自动进入 `OfflineFallback` 离线只读模式。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use pengj_env_core::config::{LoadContext, load_from_dir};
use pengj_env_core::ipc::{IpcRequest, IpcResponse, default_ipc_endpoint, send_ipc_request};
use pengj_env_core::log_rotator::read_tail_lines;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_core::supervisor::TaskState;
use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};

/// 单个作用域控制面端点的连接状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeConnectionState {
    Online,
    Offline,
}

/// 面向桌面界面的受管任务视图项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskViewItem {
    pub name: String,
    pub kind: TaskKind,
    pub scope: RuntimeScope,
    pub privilege: PrivilegeLevel,
    pub state: TaskState,
    pub pid: Option<u32>,
    pub restart_count: u32,
    pub consecutive_failures: u32,
    pub source_label: String,
}

/// 面向配置与引导页的只读配置概览。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOverview {
    pub config_dir: String,
    pub state_dir: String,
    pub active_profiles: Vec<String>,
    pub strict_elevated_acl: bool,
    pub task_order: Vec<String>,
    pub validation_error: Option<String>,
}

/// 面向配置与引导页的开机引导步骤预览项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapStepView {
    pub name: String,
    pub detail: String,
}

/// 聚合 `Agent` + `Service` 与本地只读配置后的完整快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregatedStatus {
    pub agent_connection: ScopeConnectionState,
    pub service_connection: ScopeConnectionState,
    /// 当 `Agent` 与 `Service` 均离线时为 `true`（`OfflineFallback`）。
    pub offline_fallback: bool,
    pub tasks: Vec<TaskViewItem>,
    pub config_overview: ConfigOverview,
    pub bootstrap_steps: Vec<BootstrapStepView>,
}

/// 高层测试接缝 1：桌面客户端访问后台控制面的统一抽象。
pub trait ControlPlaneClient: Send + Sync {
    fn fetch_status(&self) -> AggregatedStatus;
    fn fetch_logs(
        &self,
        task: &str,
        scope: RuntimeScope,
        lines: usize,
    ) -> Result<Vec<String>, String>;
    fn restart_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String>;
    fn stop_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String>;
    fn reload(&self, scope: RuntimeScope) -> Result<String, String>;
}

/// 生产环境双作用域本机 IPC 聚合客户端。
#[derive(Debug, Clone)]
pub struct LocalControlPlaneClient {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub agent_endpoint: String,
    pub service_endpoint: String,
}

impl LocalControlPlaneClient {
    /// 使用当前平台默认路径与默认本机 IPC 端点构造客户端。
    pub fn from_defaults() -> Self {
        let paths = HostBackend.default_paths();
        Self {
            config_dir: paths.config_dir,
            state_dir: paths.state_dir,
            agent_endpoint: default_ipc_endpoint("agent"),
            service_endpoint: default_ipc_endpoint("service"),
        }
    }

    fn endpoint_for(&self, scope: RuntimeScope) -> &str {
        match scope {
            RuntimeScope::User => &self.agent_endpoint,
            RuntimeScope::System => &self.service_endpoint,
        }
    }

    fn send_ack_command(&self, scope: RuntimeScope, req: IpcRequest) -> Result<String, String> {
        match send_ipc_request(self.endpoint_for(scope), &req) {
            Ok(IpcResponse::Ack { message }) => Ok(message),
            Ok(IpcResponse::Error { code, message }) => Err(format!("{code}: {message}")),
            Ok(other) => Err(format!("unexpected IPC response: {other:?}")),
            Err(err) => Err(err.to_string()),
        }
    }
}

impl ControlPlaneClient for LocalControlPlaneClient {
    fn fetch_status(&self) -> AggregatedStatus {
        let backend = HostBackend;
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded_res = load_from_dir(&ctx);

        let mut config_overview = ConfigOverview {
            config_dir: self.config_dir.display().to_string(),
            state_dir: self.state_dir.display().to_string(),
            active_profiles: Vec::new(),
            strict_elevated_acl: false,
            task_order: Vec::new(),
            validation_error: None,
        };

        let mut declared_meta: std::collections::HashMap<String, (PrivilegeLevel, String)> =
            std::collections::HashMap::new();
        let mut offline_tasks = Vec::new();

        match &loaded_res {
            Ok(cfg) => {
                config_overview.active_profiles = cfg.active_profiles.iter().cloned().collect();
                config_overview.strict_elevated_acl = cfg.runtime.strict_elevated_acl;
                config_overview.task_order = cfg.tasks.iter().map(|t| t.name.clone()).collect();
                for task in &cfg.tasks {
                    let src = task
                        .source_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| String::from("config.toml"));
                    declared_meta.insert(task.name.clone(), (task.privilege, src.clone()));
                    offline_tasks.push(TaskViewItem {
                        name: task.name.clone(),
                        kind: task.kind,
                        scope: task.scope,
                        privilege: task.privilege,
                        state: TaskState::Stopped,
                        pid: None,
                        restart_count: 0,
                        consecutive_failures: 0,
                        source_label: src,
                    });
                }
            }
            Err(err) => {
                config_overview.validation_error = Some(err.to_string());
            }
        }

        let cli_name = if cfg!(target_os = "windows") {
            "pengj-env.exe"
        } else {
            "pengj-env"
        };
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join(cli_name)))
            .unwrap_or_else(|| PathBuf::from(cli_name));
        let bootstrap_steps = backend
            .bootstrap_plan(&exe)
            .install_steps
            .into_iter()
            .map(|step| BootstrapStepView {
                name: step.name,
                detail: step.content_or_command,
            })
            .collect();

        let mut live_tasks = Vec::new();
        let agent_connection = match send_ipc_request(&self.agent_endpoint, &IpcRequest::Status) {
            Ok(IpcResponse::Status { tasks }) => {
                for snap in tasks {
                    let (privilege, source_label) = declared_meta
                        .get(&snap.name)
                        .cloned()
                        .unwrap_or((PrivilegeLevel::User, String::from("live-agent")));
                    live_tasks.push(TaskViewItem {
                        name: snap.name,
                        kind: snap.kind,
                        scope: snap.scope,
                        privilege,
                        state: snap.state,
                        pid: snap.pid,
                        restart_count: snap.restart_count,
                        consecutive_failures: snap.consecutive_failures,
                        source_label,
                    });
                }
                ScopeConnectionState::Online
            }
            _ => ScopeConnectionState::Offline,
        };

        let service_connection = match send_ipc_request(&self.service_endpoint, &IpcRequest::Status)
        {
            Ok(IpcResponse::Status { tasks }) => {
                for snap in tasks {
                    let (privilege, source_label) = declared_meta
                        .get(&snap.name)
                        .cloned()
                        .unwrap_or((PrivilegeLevel::Elevated, String::from("live-service")));
                    live_tasks.push(TaskViewItem {
                        name: snap.name,
                        kind: snap.kind,
                        scope: snap.scope,
                        privilege,
                        state: snap.state,
                        pid: snap.pid,
                        restart_count: snap.restart_count,
                        consecutive_failures: snap.consecutive_failures,
                        source_label,
                    });
                }
                ScopeConnectionState::Online
            }
            _ => ScopeConnectionState::Offline,
        };

        let offline_fallback = agent_connection == ScopeConnectionState::Offline
            && service_connection == ScopeConnectionState::Offline;

        AggregatedStatus {
            agent_connection,
            service_connection,
            offline_fallback,
            tasks: if offline_fallback {
                offline_tasks
            } else {
                live_tasks
            },
            config_overview,
            bootstrap_steps,
        }
    }

    fn fetch_logs(
        &self,
        task: &str,
        scope: RuntimeScope,
        lines: usize,
    ) -> Result<Vec<String>, String> {
        let req = IpcRequest::Logs {
            task: task.to_string(),
            lines,
        };
        if let Ok(IpcResponse::Logs { lines: content, .. }) =
            send_ipc_request(self.endpoint_for(scope), &req)
        {
            return Ok(content);
        }

        // 后台离线时自动降级读取磁盘历史轮转日志
        let log_path = self.state_dir.join("logs").join(format!("{task}.log"));
        read_tail_lines(&log_path, lines).map_err(|e| e.to_string())
    }

    fn restart_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String> {
        self.send_ack_command(
            scope,
            IpcRequest::Restart {
                task: task.to_string(),
            },
        )
    }

    fn stop_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String> {
        self.send_ack_command(
            scope,
            IpcRequest::Stop {
                task: task.to_string(),
            },
        )
    }

    fn reload(&self, scope: RuntimeScope) -> Result<String, String> {
        self.send_ack_command(scope, IpcRequest::Reload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use tempfile::TempDir;

    use pengj_env_core::ipc::{dispatch_agent_request, spawn_ipc_server};
    use pengj_env_core::runtime::AgentRuntime;

    #[test]
    fn enters_offline_fallback_and_reads_disk_logs_when_daemons_are_stopped() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create cfg");
        fs::create_dir_all(state_dir.join("logs")).expect("create logs");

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
        fs::write(
            state_dir.join("logs/example-daemon.log"),
            "boot line 1\nboot line 2\n",
        )
        .expect("write log");

        let client = LocalControlPlaneClient {
            config_dir: cfg_dir,
            state_dir,
            agent_endpoint: String::from("tcp://127.0.0.1:1"),
            service_endpoint: String::from("tcp://127.0.0.1:1"),
        };

        let status = client.fetch_status();
        assert!(status.offline_fallback);
        assert_eq!(status.agent_connection, ScopeConnectionState::Offline);
        assert_eq!(status.service_connection, ScopeConnectionState::Offline);
        assert_eq!(status.tasks.len(), 1);
        assert_eq!(status.tasks[0].name, "example-daemon");
        assert_eq!(status.config_overview.task_order, vec!["example-daemon"]);

        let logs = client
            .fetch_logs("example-daemon", RuntimeScope::User, 10)
            .expect("disk fallback logs");
        assert_eq!(logs, vec!["boot line 1", "boot line 2"]);
    }

    #[test]
    fn aggregates_live_agent_over_real_local_ipc_and_dispatches_control_actions() {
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

        let ctx = LoadContext::from_host(cfg_dir.clone(), state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir.clone())
            .expect("init runtime")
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

        let client = LocalControlPlaneClient {
            config_dir: cfg_dir,
            state_dir,
            agent_endpoint: endpoint.clone(),
            service_endpoint: String::from("tcp://127.0.0.1:1"),
        };

        let status = client.fetch_status();
        assert!(!status.offline_fallback);
        assert_eq!(status.agent_connection, ScopeConnectionState::Online);
        assert_eq!(status.service_connection, ScopeConnectionState::Offline);
        assert_eq!(status.tasks.len(), 1);
        assert_eq!(status.tasks[0].name, "example-daemon");

        let reload_msg = client.reload(RuntimeScope::User).expect("reload");
        assert!(!reload_msg.is_empty());
        let stop_msg = client
            .stop_task("example-daemon", RuntimeScope::User)
            .expect("stop");
        assert!(!stop_msg.is_empty());

        let _ = send_ipc_request(&endpoint, &IpcRequest::Shutdown);
        server.join();
    }
}
