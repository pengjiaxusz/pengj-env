use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use pengj_env_core::bootstrap::{
    BootstrapExecutionReport, BootstrapMode, BootstrapOptions, BootstrapStatusReport,
    CommandExecutor, SystemCommandExecutor, execute_install, execute_start, execute_stop,
    execute_uninstall, query_bootstrap_status,
};
use pengj_env_core::broker::read_ipc_token;
use pengj_env_core::config::{LoadContext, load_from_dir};
use pengj_env_core::env_sync::{
    EnvChangeKind, EnvScope, SystemEnvStore, apply_env_sync as core_apply_env_sync,
    import_legacy_yaml_to_toml, plan_env_sync,
};
use pengj_env_core::ipc::{IpcRequest, IpcResponse, default_ipc_endpoint, send_ipc_request};
use pengj_env_core::log_rotator::read_tail_lines;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use pengj_env_core::repo_sync::{
    DEFAULT_PUSH_COMMIT_MESSAGE, DEFAULT_REPO_BRANCH, RepoStatusReport, RepoSyncReport, bind_repo,
    pull_repo, push_repo, query_repo_status,
};
use pengj_env_core::shims::{ShimActionKind, SystemShimBackend, apply_shim_sync, discover_apps};
use pengj_env_core::supervisor::{HealthStatus, TaskState};
use pengj_env_core::update_finalize::{
    UpdateFinalizeOptions, UpdateFinalizeReport, finalize_zero_downtime_update,
    finalize_zero_downtime_update_with_ipc,
};
use pengj_env_core::updater::{
    DEFAULT_GITHUB_REPO, SelfUpdateOptions, SelfUpdateReport, SystemArchiveExtractor,
    SystemReleaseTransport, check_for_update, current_release_target, execute_self_update,
};
use pengj_env_core::{PrivilegeLevel, ReadinessProbe, RuntimeScope, TaskKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeConnectionState {
    Online,
    Offline,
}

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
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env_count: usize,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub probe_summary: Option<String>,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default)]
    pub health_status: HealthStatus,
    #[serde(default)]
    pub consecutive_health_failures: u32,
    #[serde(default)]
    pub last_failure_reason: Option<String>,
    #[serde(default)]
    pub cooldown_until_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItemView {
    pub name: String,
    pub kind: TaskKind,
    pub scope: RuntimeScope,
    pub privilege: PrivilegeLevel,
    pub fingerprint: String,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub source_label: String,
}

#[must_use]
pub fn format_readiness_probe(probe: &ReadinessProbe) -> String {
    match probe {
        ReadinessProbe::Tcp { addr, timeout_ms } => format!("tcp://{addr} ({timeout_ms}ms)"),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOverview {
    pub config_dir: String,
    pub state_dir: String,
    pub active_profiles: Vec<String>,
    pub strict_elevated_acl: bool,
    pub task_order: Vec<String>,
    pub validation_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapStepView {
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapOperation {
    Install,
    Uninstall,
    Start,
    Stop,
}

impl BootstrapOperation {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Uninstall => "uninstall",
            Self::Start => "start",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapPreviewView {
    pub action: String,
    pub mode: BootstrapMode,
    pub dry_run: bool,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorSummary {
    pub version: String,
    pub platform: String,
    pub backend: String,
    pub supports_system_service: bool,
    pub supports_user_agent: bool,
    pub supports_elevated_broker: bool,
    pub config_dir: String,
    pub state_dir: String,
    pub agent_endpoint: String,
    pub service_endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckView {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub release_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSyncPreviewView {
    pub scope: EnvScope,
    pub dry_run: bool,
    pub summary: String,
    pub change_count: usize,
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimsPreviewView {
    pub dry_run: bool,
    pub summary: String,
    pub item_count: usize,
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatusView {
    pub is_git_repo: bool,
    pub remote_url: Option<String>,
    pub branch: Option<String>,
    pub head_commit: Option<String>,
    pub dirty_count: usize,
    #[serde(default)]
    pub dirty_files: Vec<String>,
    pub ahead: u32,
    pub behind: u32,
    pub local_toml_exists: bool,
    pub local_toml_ignored: bool,
    pub summary: String,
}

impl From<RepoStatusReport> for RepoStatusView {
    fn from(r: RepoStatusReport) -> Self {
        Self {
            is_git_repo: r.is_git_repo,
            remote_url: r.remote_url,
            branch: r.branch,
            head_commit: r.head_commit,
            dirty_count: r.dirty_files.len(),
            dirty_files: r.dirty_files,
            ahead: r.ahead,
            behind: r.behind,
            local_toml_exists: r.local_toml_exists,
            local_toml_ignored: r.local_toml_ignored,
            summary: r.summary,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSyncView {
    pub action: String,
    pub dry_run: bool,
    pub summary: String,
    pub validated_tasks: usize,
    pub changed_files: Vec<String>,
}

impl From<RepoSyncReport> for RepoSyncView {
    fn from(r: RepoSyncReport) -> Self {
        Self {
            action: r.action,
            dry_run: r.dry_run,
            summary: r.summary,
            validated_tasks: r.validated_tasks,
            changed_files: r.changed_files,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregatedStatus {
    pub agent_connection: ScopeConnectionState,
    pub service_connection: ScopeConnectionState,
    pub offline_fallback: bool,
    pub tasks: Vec<TaskViewItem>,
    pub config_overview: ConfigOverview,
    pub bootstrap_steps: Vec<BootstrapStepView>,
    #[serde(default)]
    pub bootstrap_status: Option<BootstrapStatusReport>,
    #[serde(default)]
    pub plan_items: Vec<PlanItemView>,
    #[serde(default)]
    pub doctor: DoctorSummary,
    #[serde(default)]
    pub repo_status: RepoStatusView,
}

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

    fn shutdown(&self, _scope: RuntimeScope) -> Result<String, String> {
        Err(String::from("shutdown is not supported by this client"))
    }

    fn launch_elevated(&self, _task: &str) -> Result<String, String> {
        Err(String::from(
            "launch-elevated is not supported by this client",
        ))
    }

    fn start_agent(&self) -> Result<String, String> {
        Err(String::from("start-agent is not supported by this client"))
    }

    fn validate_config(&self) -> Result<String, String> {
        Err(String::from("validate is not supported by this client"))
    }

    fn run_bootstrap(
        &self,
        _op: BootstrapOperation,
        _mode: BootstrapMode,
        _dry_run: bool,
    ) -> Result<BootstrapPreviewView, String> {
        Err(String::from("bootstrap is not supported by this client"))
    }

    fn check_update(&self) -> Result<UpdateCheckView, String> {
        Err(String::from("check-update is not supported by this client"))
    }

    fn self_update(&self, _dry_run: bool, _force: bool, _restart: bool) -> Result<String, String> {
        Err(String::from("self-update is not supported by this client"))
    }

    fn preview_env_sync(&self, _scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
        Err(String::from("env preview is not supported by this client"))
    }

    fn apply_env_sync(&self, _scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
        Err(String::from("env sync is not supported by this client"))
    }

    fn scan_shims(&self) -> Result<ShimsPreviewView, String> {
        Err(String::from("shims scan is not supported by this client"))
    }

    fn sync_shims(&self, _dry_run: bool) -> Result<ShimsPreviewView, String> {
        Err(String::from("shims sync is not supported by this client"))
    }

    fn query_repo_status(&self) -> RepoStatusView {
        RepoStatusView {
            summary: String::from("Not bound to a Git repository"),
            ..RepoStatusView::default()
        }
    }

    fn pull_repo(&self, _dry_run: bool) -> Result<RepoSyncView, String> {
        Err(String::from("repo pull is not supported by this client"))
    }

    fn push_repo(&self, _dry_run: bool) -> Result<RepoSyncView, String> {
        Err(String::from("repo push is not supported by this client"))
    }

    fn push_repo_with_message(
        &self,
        dry_run: bool,
        _commit_message: &str,
    ) -> Result<RepoSyncView, String> {
        self.push_repo(dry_run)
    }

    fn import_legacy_yaml(&self, _yaml_content: &str) -> Result<String, String> {
        Err(String::from(
            "legacy YAML import is not supported by this client",
        ))
    }

    fn bind_repo(
        &self,
        _target: &str,
        _branch: Option<&str>,
        _dry_run: bool,
    ) -> Result<RepoSyncView, String> {
        Err(String::from("repo bind is not supported by this client"))
    }
}

#[derive(Debug, Clone)]
pub struct LocalControlPlaneClient {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub agent_endpoint: String,
    pub service_endpoint: String,
}

impl LocalControlPlaneClient {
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

    fn resolve_cli_binary() -> PathBuf {
        let cli_name = if cfg!(target_os = "windows") {
            "pengj-env.exe"
        } else {
            "pengj-env"
        };
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(cli_name);
            if sibling.is_file() {
                return sibling;
            }
        }
        PathBuf::from(cli_name)
    }

    fn format_bootstrap_preview(
        action: &str,
        mode: BootstrapMode,
        report: &BootstrapExecutionReport,
    ) -> BootstrapPreviewView {
        let run_kind = if report.dry_run { "dry-run" } else { "applied" };
        let mut lines = vec![format!(
            "{action} (mode={}, {run_kind}, platform={:?}):",
            mode.as_str(),
            report.platform
        )];
        for path in &report.written_files {
            lines.push(format!("+ write: {}", path.display()));
        }
        for path in &report.removed_files {
            lines.push(format!("- remove: {}", path.display()));
        }
        for cmd in &report.commands {
            lines.push(format!("> run: {} {}", cmd.program, cmd.args.join(" ")));
        }
        if lines.len() == 1 {
            lines.push(String::from("No filesystem or command changes required."));
        }
        BootstrapPreviewView {
            action: action.to_owned(),
            mode,
            dry_run: report.dry_run,
            lines,
        }
    }

    fn install_dir_for_self_update() -> Result<PathBuf, String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate current executable: {e}"))?;
        exe.parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| String::from("cannot determine installation directory"))
    }
}

impl ControlPlaneClient for LocalControlPlaneClient {
    fn fetch_status(&self) -> AggregatedStatus {
        let backend = HostBackend;
        let caps = backend.capabilities();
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

        struct DeclaredTaskMeta {
            privilege: PrivilegeLevel,
            source_label: String,
            command: String,
            args: Vec<String>,
            cwd: Option<String>,
            env_count: usize,
            after: Vec<String>,
            probe_summary: Option<String>,
        }

        let mut declared_meta: std::collections::HashMap<String, DeclaredTaskMeta> =
            std::collections::HashMap::new();
        let mut offline_tasks = Vec::new();
        let mut plan_items = Vec::new();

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
                    let cwd = task.workdir.as_ref().map(|p| p.display().to_string());
                    let probe_summary = task.readiness.as_ref().map(format_readiness_probe);
                    declared_meta.insert(
                        task.name.clone(),
                        DeclaredTaskMeta {
                            privilege: task.privilege,
                            source_label: src.clone(),
                            command: task.command.clone(),
                            args: task.args.clone(),
                            cwd: cwd.clone(),
                            env_count: task.env.len(),
                            after: task.after.clone(),
                            probe_summary: probe_summary.clone(),
                        },
                    );
                    plan_items.push(PlanItemView {
                        name: task.name.clone(),
                        kind: task.kind,
                        scope: task.scope,
                        privilege: task.privilege,
                        fingerprint: task.fingerprint().as_str().to_owned(),
                        after: task.after.clone(),
                        source_label: src.clone(),
                    });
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
                        command: task.command.clone(),
                        args: task.args.clone(),
                        cwd,
                        env_count: task.env.len(),
                        after: task.after.clone(),
                        probe_summary,
                        last_exit_code: None,
                        adopted: false,
                        health_status: HealthStatus::Disabled,
                        consecutive_health_failures: 0,
                        last_failure_reason: None,
                        cooldown_until_ms: None,
                    });
                }
            }
            Err(err) => {
                config_overview.validation_error = Some(err.to_string());
            }
        }

        let cli_bin = Self::resolve_cli_binary();
        let bootstrap_steps = backend
            .bootstrap_plan(&cli_bin)
            .install_steps
            .into_iter()
            .map(|step| BootstrapStepView {
                name: step.name,
                detail: step.content_or_command,
            })
            .collect();

        let doctor = DoctorSummary {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            platform: format!("{:?}", caps.platform),
            backend: backend.name().to_owned(),
            supports_system_service: caps.supports_system_service,
            supports_user_agent: caps.supports_user_agent,
            supports_elevated_broker: caps.supports_elevated_broker,
            config_dir: self.config_dir.display().to_string(),
            state_dir: self.state_dir.display().to_string(),
            agent_endpoint: self.agent_endpoint.clone(),
            service_endpoint: self.service_endpoint.clone(),
        };

        let mut live_tasks = Vec::new();
        let agent_connection = match send_ipc_request(&self.agent_endpoint, &IpcRequest::Status) {
            Ok(IpcResponse::Status { tasks }) => {
                for snap in tasks {
                    let (privilege, source_label, command, args, cwd, env_count, after, probe) =
                        match declared_meta.get(&snap.name) {
                            Some(meta) => (
                                meta.privilege,
                                meta.source_label.clone(),
                                meta.command.clone(),
                                meta.args.clone(),
                                meta.cwd.clone(),
                                meta.env_count,
                                meta.after.clone(),
                                meta.probe_summary.clone(),
                            ),
                            None => (
                                PrivilegeLevel::User,
                                String::from("live-agent"),
                                String::new(),
                                Vec::new(),
                                None,
                                0,
                                Vec::new(),
                                None,
                            ),
                        };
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
                        command,
                        args,
                        cwd,
                        env_count,
                        after,
                        probe_summary: probe,
                        last_exit_code: snap.last_exit_code,
                        adopted: snap.adopted,
                        health_status: snap.health_status,
                        consecutive_health_failures: snap.consecutive_health_failures,
                        last_failure_reason: snap.last_failure_reason,
                        cooldown_until_ms: snap.cooldown_until_ms,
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
                    let (privilege, source_label, command, args, cwd, env_count, after, probe) =
                        match declared_meta.get(&snap.name) {
                            Some(meta) => (
                                meta.privilege,
                                meta.source_label.clone(),
                                meta.command.clone(),
                                meta.args.clone(),
                                meta.cwd.clone(),
                                meta.env_count,
                                meta.after.clone(),
                                meta.probe_summary.clone(),
                            ),
                            None => (
                                PrivilegeLevel::Elevated,
                                String::from("live-service"),
                                String::new(),
                                Vec::new(),
                                None,
                                0,
                                Vec::new(),
                                None,
                            ),
                        };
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
                        command,
                        args,
                        cwd,
                        env_count,
                        after,
                        probe_summary: probe,
                        last_exit_code: snap.last_exit_code,
                        adopted: snap.adopted,
                        health_status: snap.health_status,
                        consecutive_health_failures: snap.consecutive_health_failures,
                        last_failure_reason: snap.last_failure_reason,
                        cooldown_until_ms: snap.cooldown_until_ms,
                    });
                }
                ScopeConnectionState::Online
            }
            _ => ScopeConnectionState::Offline,
        };

        let offline_fallback = agent_connection == ScopeConnectionState::Offline
            && service_connection == ScopeConnectionState::Offline;

        let bootstrap_status = Some(query_bootstrap_status(
            caps.platform,
            None,
            &SystemCommandExecutor,
        ));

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
            bootstrap_status,
            plan_items,
            doctor,
            repo_status: self.query_repo_status(),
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

    fn shutdown(&self, scope: RuntimeScope) -> Result<String, String> {
        self.send_ack_command(scope, IpcRequest::Shutdown)
    }

    fn launch_elevated(&self, task: &str) -> Result<String, String> {
        let auth_token = read_ipc_token(&self.state_dir);
        self.send_ack_command(
            RuntimeScope::System,
            IpcRequest::LaunchElevated {
                task: task.to_string(),
                auth_token,
            },
        )
    }

    fn start_agent(&self) -> Result<String, String> {
        let cli_bin = Self::resolve_cli_binary();
        let mut cmd = Command::new(&cli_bin);
        cmd.arg("agent")
            .arg("--config")
            .arg(&self.config_dir)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--ipc")
            .arg(&self.agent_endpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd
            .spawn()
            .map_err(|err| format!("failed to launch `{}` agent: {err}", cli_bin.display()))?;
        Ok(format!(
            "started pengj-env agent (pid={}) on {}",
            child.id(),
            self.agent_endpoint
        ))
    }

    fn validate_config(&self) -> Result<String, String> {
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
        Ok(format!(
            "config valid: {} active task(s), strict_elevated_acl={}",
            loaded.tasks.len(),
            loaded.runtime.strict_elevated_acl
        ))
    }

    fn run_bootstrap(
        &self,
        op: BootstrapOperation,
        mode: BootstrapMode,
        dry_run: bool,
    ) -> Result<BootstrapPreviewView, String> {
        let caps = HostBackend.capabilities();
        let opts = BootstrapOptions {
            binary_path: Self::resolve_cli_binary(),
            mode,
            dry_run,
            root_override: None,
            config_dir: Some(self.config_dir.clone()),
            state_dir: Some(self.state_dir.clone()),
            target_user: None,
        };
        let executor = SystemCommandExecutor;
        let report = match op {
            BootstrapOperation::Install => {
                execute_install(caps.platform, &opts, &executor).map_err(|e| e.to_string())?
            }
            BootstrapOperation::Uninstall => {
                execute_uninstall(caps.platform, &opts, &executor).map_err(|e| e.to_string())?
            }
            BootstrapOperation::Start => {
                execute_start(caps.platform, &opts, &executor).map_err(|e| e.to_string())?
            }
            BootstrapOperation::Stop => {
                execute_stop(caps.platform, &opts, &executor).map_err(|e| e.to_string())?
            }
        };
        Ok(Self::format_bootstrap_preview(op.as_str(), mode, &report))
    }

    fn check_update(&self) -> Result<UpdateCheckView, String> {
        let res = check_for_update(
            &SystemReleaseTransport,
            DEFAULT_GITHUB_REPO,
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|e| e.to_string())?;
        Ok(UpdateCheckView {
            current: res.current,
            latest: res.latest,
            update_available: res.update_available,
            release_url: res.release_url,
        })
    }

    fn self_update(&self, dry_run: bool, force: bool, restart: bool) -> Result<String, String> {
        let install_dir = Self::install_dir_for_self_update()?;
        let target = current_release_target().map_err(|e| e.to_string())?;
        let report = execute_self_update(
            &SystemReleaseTransport,
            &SystemArchiveExtractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from(env!("CARGO_PKG_VERSION")),
                target_version: None,
                force,
                dry_run,
                install_dir: install_dir.clone(),
            },
        )
        .map_err(|e| e.to_string())?;
        let mut finalize_opts = UpdateFinalizeOptions::for_current_host(
            install_dir,
            restart,
            Some(self.agent_endpoint.clone()),
        );
        finalize_opts.service_endpoint = self.service_endpoint.clone();
        finalize_opts.sync_mirror = !report.skipped_up_to_date && !report.dry_run;
        Ok(finalize_desktop_self_update_with_deps(
            &report,
            &finalize_opts,
            &SystemCommandExecutor,
        ))
    }

    fn preview_env_sync(&self, scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
        let store = SystemEnvStore::new();
        let plan = plan_env_sync(&loaded.env, &loaded.expansion_vars, scope, &store)
            .map_err(|e| e.to_string())?;
        let lines = plan
            .changes
            .iter()
            .map(|ch| {
                let tag = match ch.kind {
                    EnvChangeKind::Add => "ADD",
                    EnvChangeKind::Update => "SET",
                    EnvChangeKind::UpdatePath => "PATH",
                    EnvChangeKind::RemoveShadow => "DEL-SHADOW",
                };
                let val = ch.new_value.as_deref().unwrap_or("<removed>");
                format!("[{tag}][{}] {} = {val}", ch.scope.as_str(), ch.key)
            })
            .collect();
        let summary = format!(
            "Env plan ({scope:?}, {:?}): {} change(s), {} unchanged",
            plan.platform,
            plan.changes.len(),
            plan.unchanged_count
        );
        Ok(EnvSyncPreviewView {
            scope,
            dry_run: true,
            summary,
            change_count: plan.changes.len(),
            lines,
            warnings: plan.warnings,
        })
    }

    fn apply_env_sync(&self, scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
        let store = SystemEnvStore::new();
        let report = core_apply_env_sync(&loaded.env, &loaded.expansion_vars, scope, false, &store)
            .map_err(|e| e.to_string())?;
        let lines = report
            .plan
            .changes
            .iter()
            .map(|ch| {
                let tag = match ch.kind {
                    EnvChangeKind::Add => "ADD",
                    EnvChangeKind::Update => "SET",
                    EnvChangeKind::UpdatePath => "PATH",
                    EnvChangeKind::RemoveShadow => "DEL-SHADOW",
                };
                let val = ch.new_value.as_deref().unwrap_or("<removed>");
                format!("[{tag}][{}] {} = {val}", ch.scope.as_str(), ch.key)
            })
            .collect();
        let summary = format!(
            "Env synced ({scope:?}): applied={} broadcasted={}",
            report.applied_count, report.broadcasted
        );
        Ok(EnvSyncPreviewView {
            scope,
            dry_run: false,
            summary,
            change_count: report.applied_count,
            lines,
            warnings: report.plan.warnings,
        })
    }

    fn scan_shims(&self) -> Result<ShimsPreviewView, String> {
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
        let caps = HostBackend.capabilities();
        let report = discover_apps(&loaded.shims, &loaded.expansion_vars, caps.platform)
            .map_err(|e| e.to_string())?;
        let lines = report
            .apps
            .iter()
            .map(|app| {
                let why = if app.reasons.is_empty() {
                    String::from("auto")
                } else {
                    app.reasons.join(", ")
                };
                format!(
                    "{} -> {} (score={}, {why})",
                    app.shim_name,
                    app.executable.display(),
                    app.score
                )
            })
            .collect();
        let summary = format!(
            "Scanned {} app(s) across {} root(s)",
            report.apps.len(),
            report.roots.len()
        );
        Ok(ShimsPreviewView {
            dry_run: true,
            summary,
            item_count: report.apps.len(),
            lines,
            warnings: report.warnings,
        })
    }

    fn sync_shims(&self, dry_run: bool) -> Result<ShimsPreviewView, String> {
        let ctx = LoadContext::from_host(self.config_dir.clone(), self.state_dir.clone());
        let loaded = load_from_dir(&ctx).map_err(|e| e.to_string())?;
        let backend = SystemShimBackend::new();
        let report = apply_shim_sync(
            &loaded.shims,
            &loaded.expansion_vars,
            &self.state_dir,
            dry_run,
            &backend,
        )
        .map_err(|e| e.to_string())?;
        let lines = report
            .plan
            .items
            .iter()
            .map(|item| {
                let tag = match item.action {
                    ShimActionKind::Create => "CREATE",
                    ShimActionKind::Update => "UPDATE",
                    ShimActionKind::Remove => "REMOVE",
                    ShimActionKind::Keep => "KEEP",
                    ShimActionKind::SkipStartMenu => "SKIP",
                };
                format!("[{tag}] {} ({})", item.file_name, item.reason)
            })
            .collect();
        let mode = if dry_run { "preview" } else { "synced" };
        let summary = format!(
            "Shims {mode} ({:?}): +{} ~{} -{} ={} skip={}",
            report.plan.launcher_type,
            report.created,
            report.updated,
            report.removed,
            report.kept,
            report.skipped
        );
        Ok(ShimsPreviewView {
            dry_run,
            summary,
            item_count: report.plan.items.len(),
            lines,
            warnings: report.plan.warnings,
        })
    }

    fn query_repo_status(&self) -> RepoStatusView {
        let executor = SystemCommandExecutor;
        RepoStatusView::from(query_repo_status(&self.config_dir, &executor))
    }

    fn pull_repo(&self, dry_run: bool) -> Result<RepoSyncView, String> {
        let executor = SystemCommandExecutor;
        let report = pull_repo(&self.config_dir, dry_run, &executor).map_err(|e| e.to_string())?;
        if !dry_run {
            let _ = send_ipc_request(&self.agent_endpoint, &IpcRequest::Reload);
            let _ = send_ipc_request(&self.service_endpoint, &IpcRequest::Reload);
        }
        Ok(RepoSyncView::from(report))
    }

    fn push_repo(&self, dry_run: bool) -> Result<RepoSyncView, String> {
        self.push_repo_with_message(dry_run, DEFAULT_PUSH_COMMIT_MESSAGE)
    }

    fn push_repo_with_message(
        &self,
        dry_run: bool,
        commit_message: &str,
    ) -> Result<RepoSyncView, String> {
        let executor = SystemCommandExecutor;
        let msg = if commit_message.trim().is_empty() {
            DEFAULT_PUSH_COMMIT_MESSAGE
        } else {
            commit_message.trim()
        };
        let report =
            push_repo(&self.config_dir, msg, dry_run, &executor).map_err(|e| e.to_string())?;
        Ok(RepoSyncView::from(report))
    }

    fn import_legacy_yaml(&self, yaml_content: &str) -> Result<String, String> {
        import_legacy_yaml_to_toml(yaml_content).map_err(|e| e.to_string())
    }

    fn bind_repo(
        &self,
        target: &str,
        branch: Option<&str>,
        dry_run: bool,
    ) -> Result<RepoSyncView, String> {
        let executor = SystemCommandExecutor;
        let target_branch = branch
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or(DEFAULT_REPO_BRANCH);
        let report = bind_repo(&self.config_dir, target, target_branch, dry_run, &executor)
            .map_err(|e| e.to_string())?;
        Ok(RepoSyncView::from(report))
    }
}

#[must_use]
pub fn finalize_desktop_self_update_with_deps(
    report: &SelfUpdateReport,
    finalize_opts: &UpdateFinalizeOptions,
    executor: &dyn CommandExecutor,
) -> String {
    if report.skipped_up_to_date {
        return format!(
            "pengj-env {} is already up to date (target: {})",
            report.current_version, report.target_tag
        );
    }
    if report.dry_run {
        return format!(
            "dry-run: would update {} -> {} (asset={}, files={})",
            report.current_version,
            report.target_tag,
            report.asset_name,
            report.replaced_files.len()
        );
    }
    let finalize_report = finalize_zero_downtime_update(finalize_opts, executor);
    format_desktop_self_update_summary(report, &finalize_report)
}

#[must_use]
pub fn finalize_desktop_self_update_with_ipc<F>(
    report: &SelfUpdateReport,
    finalize_opts: &UpdateFinalizeOptions,
    executor: &dyn CommandExecutor,
    send_ipc: F,
) -> (String, Option<UpdateFinalizeReport>)
where
    F: FnMut(&str, &IpcRequest) -> Result<IpcResponse, pengj_env_core::CoreError>,
{
    if report.skipped_up_to_date {
        return (
            format!(
                "pengj-env {} is already up to date (target: {})",
                report.current_version, report.target_tag
            ),
            None,
        );
    }
    if report.dry_run {
        return (
            format!(
                "dry-run: would update {} -> {} (asset={}, files={})",
                report.current_version,
                report.target_tag,
                report.asset_name,
                report.replaced_files.len()
            ),
            None,
        );
    }
    let finalize_report = finalize_zero_downtime_update_with_ipc(finalize_opts, executor, send_ipc);
    let summary = format_desktop_self_update_summary(report, &finalize_report);
    (summary, Some(finalize_report))
}

fn format_desktop_self_update_summary(
    report: &SelfUpdateReport,
    finalize_report: &UpdateFinalizeReport,
) -> String {
    let mut lines = vec![format!(
        "updated pengj-env {} -> {} ({} file(s) replaced)",
        report.current_version,
        report.target_tag,
        report.replaced_files.len()
    )];
    lines.extend(finalize_report.format_lines());
    lines.join("\n")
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
        assert_eq!(status.plan_items.len(), 1);
        assert_eq!(status.doctor.version, env!("CARGO_PKG_VERSION"));

        let validation = client.validate_config().expect("validate config");
        assert!(validation.contains("1 active task(s)"));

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
        let shutdown_msg = client.shutdown(RuntimeScope::User).expect("shutdown");
        assert!(!shutdown_msg.is_empty());
        server.join();
    }

    #[test]
    fn import_legacy_yaml_and_bind_repo_contracts_work() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create cfg");

        let client = LocalControlPlaneClient {
            config_dir: cfg_dir,
            state_dir,
            agent_endpoint: String::from("tcp://127.0.0.1:1"),
            service_endpoint: String::from("tcp://127.0.0.1:1"),
        };

        let yaml = r#"
HKEY_CURRENT_USER:
  REG_SZ:
    FOO: "bar"
"#;
        let toml_out = client.import_legacy_yaml(yaml).expect("import legacy yaml");
        assert!(toml_out.contains("FOO"), "expected FOO in {toml_out}");

        let bind_preview = client
            .bind_repo("owner/repo", Some("main"), true)
            .expect("bind dry-run");
        assert!(bind_preview.dry_run);
        assert_eq!(bind_preview.action, "bind");
        assert!(bind_preview.summary.contains("owner/repo"));

        let err = client
            .bind_repo("https://user:secret@github.com/owner/repo.git", None, true)
            .expect_err("must reject embedded credentials");
        assert!(err.contains("credentials"));
    }

    #[test]
    fn mock_client_push_repo_with_message_falls_back_to_push_repo() {
        struct StubClient;
        impl ControlPlaneClient for StubClient {
            fn fetch_status(&self) -> AggregatedStatus {
                AggregatedStatus {
                    agent_connection: ScopeConnectionState::Offline,
                    service_connection: ScopeConnectionState::Offline,
                    offline_fallback: true,
                    tasks: Vec::new(),
                    config_overview: ConfigOverview::default(),
                    bootstrap_steps: Vec::new(),
                    bootstrap_status: None,
                    plan_items: Vec::new(),
                    doctor: DoctorSummary::default(),
                    repo_status: RepoStatusView::default(),
                }
            }
            fn fetch_logs(
                &self,
                _task: &str,
                _scope: RuntimeScope,
                _lines: usize,
            ) -> Result<Vec<String>, String> {
                Ok(Vec::new())
            }
            fn restart_task(&self, _task: &str, _scope: RuntimeScope) -> Result<String, String> {
                Ok(String::new())
            }
            fn stop_task(&self, _task: &str, _scope: RuntimeScope) -> Result<String, String> {
                Ok(String::new())
            }
            fn reload(&self, _scope: RuntimeScope) -> Result<String, String> {
                Ok(String::new())
            }
            fn push_repo(&self, dry_run: bool) -> Result<RepoSyncView, String> {
                Ok(RepoSyncView {
                    action: String::from("push"),
                    dry_run,
                    summary: String::from("stub-push"),
                    validated_tasks: 0,
                    changed_files: Vec::new(),
                })
            }
        }

        let stub = StubClient;
        let view = stub
            .push_repo_with_message(true, "chore: custom")
            .expect("fallback push");
        assert!(view.dry_run);
        assert_eq!(view.summary, "stub-push");
        assert!(stub.import_legacy_yaml("").is_err());
        assert!(stub.bind_repo("owner/repo", None, true).is_err());
    }

    #[test]
    fn task_view_item_deserializes_legacy_snapshot_with_defaults() {
        let legacy_json = r#"{
            "name": "legacy-daemon",
            "kind": "daemon",
            "scope": "user",
            "privilege": "user",
            "state": "running",
            "pid": 4242,
            "restart_count": 1,
            "consecutive_failures": 0,
            "source_label": "config.toml"
        }"#;
        let item: TaskViewItem =
            serde_json::from_str(legacy_json).expect("legacy TaskViewItem json must deserialize");
        assert_eq!(item.name, "legacy-daemon");
        assert!(!item.adopted);
        assert_eq!(item.health_status, HealthStatus::Disabled);
        assert_eq!(item.consecutive_health_failures, 0);
        assert!(item.last_failure_reason.is_none());
        assert!(item.cooldown_until_ms.is_none());
    }

    #[test]
    fn desktop_self_update_finalizer_never_falls_back_to_destructive_shutdown() {
        use pengj_env_core::bootstrap::{CommandInvocation, CommandOutput};
        use pengj_env_core::update_finalize::AgentRestartOutcome;
        use pengj_env_core::{CoreError, PlatformKind};
        use std::sync::Mutex;

        struct RecordingExecutor {
            calls: Mutex<Vec<(String, Vec<String>)>>,
        }

        impl CommandExecutor for RecordingExecutor {
            fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
                self.calls
                    .lock()
                    .expect("lock calls")
                    .push((cmd.program.clone(), cmd.args.clone()));
                Ok(CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
        }

        let tmp = TempDir::new().expect("create temp dir");
        let report = SelfUpdateReport {
            current_version: String::from("0.5.0"),
            target_version: String::from("0.5.1"),
            target_tag: String::from("v0.5.1"),
            asset_name: String::from("pengj-env-windows-x86_64.zip"),
            install_dir: tmp.path().to_path_buf(),
            replaced_files: vec![String::from("pengj-env.exe")],
            sha256: Some(String::from("deadbeef")),
            dry_run: false,
            skipped_up_to_date: false,
        };
        let opts = UpdateFinalizeOptions {
            install_dir: tmp.path().to_path_buf(),
            restart: true,
            sync_mirror: false,
            agent_endpoint: String::from("tcp://127.0.0.1:19991"),
            service_endpoint: String::from("tcp://127.0.0.1:19992"),
            platform: PlatformKind::Windows,
            local_app_data: None,
            system_state_dir: None,
            ipc_offline_wait_ms: 50,
        };
        let exec = RecordingExecutor {
            calls: Mutex::new(Vec::new()),
        };
        let mut seen_requests = Vec::new();
        let (summary, finalize_report) =
            finalize_desktop_self_update_with_ipc(&report, &opts, &exec, |ep, req| {
                seen_requests.push(req.clone());
                if ep == opts.agent_endpoint {
                    match req {
                        IpcRequest::Status => Ok(IpcResponse::Status { tasks: Vec::new() }),
                        IpcRequest::ShutdownPreserve => Err(CoreError::Process(String::from(
                            "simulated preserve failure",
                        ))),
                        other => panic!("unexpected agent IPC request: {other:?}"),
                    }
                } else {
                    Err(CoreError::Process(String::from("service offline")))
                }
            });

        assert!(
            !seen_requests
                .iter()
                .any(|r| matches!(r, IpcRequest::Shutdown)),
            "desktop update finalizer must never issue destructive Shutdown: {seen_requests:?}"
        );
        assert!(
            seen_requests
                .iter()
                .any(|r| matches!(r, IpcRequest::ShutdownPreserve)),
            "desktop update finalizer must attempt ShutdownPreserve: {seen_requests:?}"
        );
        let fin = finalize_report.expect("expected finalize report");
        assert!(matches!(
            fin.agent,
            AgentRestartOutcome::AbortedPreserveFailed { .. }
        ));
        assert!(summary.contains("updated pengj-env 0.5.0 -> v0.5.1"));
        assert!(exec.calls.lock().expect("lock calls").is_empty());
    }

    #[test]
    fn desktop_self_update_skips_finalize_on_dry_run_and_up_to_date() {
        use pengj_env_core::bootstrap::{CommandInvocation, CommandOutput};
        use pengj_env_core::{CoreError, PlatformKind};

        struct PanicExecutor;
        impl CommandExecutor for PanicExecutor {
            fn run(&self, _cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
                panic!("executor must not run on dry-run or up-to-date self-update");
            }
        }

        let tmp = TempDir::new().expect("create temp dir");
        let opts = UpdateFinalizeOptions {
            install_dir: tmp.path().to_path_buf(),
            restart: true,
            sync_mirror: true,
            agent_endpoint: String::from("tcp://127.0.0.1:19991"),
            service_endpoint: String::from("tcp://127.0.0.1:19992"),
            platform: PlatformKind::Linux,
            local_app_data: None,
            system_state_dir: None,
            ipc_offline_wait_ms: 50,
        };

        let dry_report = SelfUpdateReport {
            current_version: String::from("0.5.0"),
            target_version: String::from("0.5.1"),
            target_tag: String::from("v0.5.1"),
            asset_name: String::from("pengj-env.tar.gz"),
            install_dir: tmp.path().to_path_buf(),
            replaced_files: vec![String::from("pengj-env")],
            sha256: None,
            dry_run: true,
            skipped_up_to_date: false,
        };
        let (dry_msg, dry_fin) =
            finalize_desktop_self_update_with_ipc(&dry_report, &opts, &PanicExecutor, |_, _| {
                panic!("IPC must not run on dry-run");
            });
        assert!(dry_msg.starts_with("dry-run:"));
        assert!(dry_fin.is_none());

        let up_to_date = SelfUpdateReport {
            dry_run: false,
            skipped_up_to_date: true,
            ..dry_report
        };
        let (up_msg, up_fin) =
            finalize_desktop_self_update_with_ipc(&up_to_date, &opts, &PanicExecutor, |_, _| {
                panic!("IPC must not run when already up to date");
            });
        assert!(up_msg.contains("already up to date"));
        assert!(up_fin.is_none());
    }
}
