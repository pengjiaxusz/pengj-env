//! 桌面客户端纯函数状态机与筛选归约逻辑。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use unbound_ui::unbound_settings_core::{
    BackdropPreference as CoreBackdropPreference, BuiltinModuleId, ThemeMode as CoreThemeMode,
};
use unbound_ui::widgets::terminal_view::{ConsoleBuffer, LogLevel, LogStream, TerminalViewState};
use unbound_ui::{
    BackdropPreferenceKind, CURRENT_SCHEMA_VERSION, MigrationPipeline, SettingsStore,
    ThemePreference, UpdateBannerState, UpdateStatusBadgeState,
};

use pengj_env_core::RuntimeScope;
use pengj_env_core::bootstrap::{BootstrapMode, BootstrapStatusReport};
use pengj_env_core::env_sync::EnvScope;
use pengj_env_core::supervisor::TaskState;

use crate::client::{
    AggregatedStatus, BootstrapPreviewView, BootstrapStepView, ConfigOverview, DoctorSummary,
    EnvSyncPreviewView, PlanItemView, RepoStatusView, RepoSyncView, ScopeConnectionState,
    ShimsPreviewView, TaskViewItem, UpdateCheckView,
};

/// 桌面客户端八大主导航页（完整覆盖 CLI 全部功能域与 Win11 模块化设置系统）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavPage {
    #[default]
    Tasks,
    Logs,
    Env,
    Shims,
    Config,
    Bootstrap,
    System,
    Settings,
}

/// 统一复用 `unbound-theme` 三态主题偏好（Light / Dark / System / HighContrast）。
pub type ThemeMode = ThemePreference;

/// 通过纯内存 JSON 快照深拷贝 [`SettingsStore`]（保留内置配置、扩展命名空间与未知字段）。
#[must_use]
pub fn clone_settings_store(store: &SettingsStore) -> SettingsStore {
    store
        .to_json_value()
        .and_then(|value| {
            SettingsStore::from_json_value_with_migrations(
                value,
                &MigrationPipeline::new(CURRENT_SCHEMA_VERSION),
            )
            .map(|outcome| outcome.store)
        })
        .unwrap_or_default()
}

/// 读取 [`SettingsStore`] 中的外观主题偏好（[`ThemePreference`]）。
#[must_use]
pub const fn store_theme_preference(store: &SettingsStore) -> ThemePreference {
    match store.builtin().appearance.theme {
        CoreThemeMode::System => ThemePreference::System,
        CoreThemeMode::Light => ThemePreference::Light,
        CoreThemeMode::Dark => ThemePreference::Dark,
        CoreThemeMode::HighContrast => ThemePreference::HighContrast,
    }
}

/// 将 [`ThemePreference`] 写入 [`SettingsStore`] 的外观配置段。
pub fn set_store_theme_preference(store: &mut SettingsStore, pref: ThemePreference) {
    let core_theme = match pref {
        ThemePreference::System => CoreThemeMode::System,
        ThemePreference::Light => CoreThemeMode::Light,
        ThemePreference::Dark => CoreThemeMode::Dark,
        ThemePreference::HighContrast => CoreThemeMode::HighContrast,
    };
    let _ = store.update_builtin(BuiltinModuleId::Appearance, |b| {
        b.appearance.theme = core_theme;
    });
}

/// 读取 [`SettingsStore`] 中的窗口后景材质偏好（[`BackdropPreferenceKind`]）。
#[must_use]
pub const fn store_backdrop_preference(store: &SettingsStore) -> BackdropPreferenceKind {
    match store.builtin().appearance.backdrop {
        CoreBackdropPreference::None => BackdropPreferenceKind::None,
        CoreBackdropPreference::Mica => BackdropPreferenceKind::Mica,
        CoreBackdropPreference::MicaAlt => BackdropPreferenceKind::Tabbed,
        CoreBackdropPreference::Acrylic => BackdropPreferenceKind::Acrylic,
    }
}

/// 任务总览页的作用域筛选条件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScopeFilter {
    #[default]
    All,
    User,
    System,
}

/// 任务总览页的运行状态筛选条件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StateFilter {
    #[default]
    All,
    Running,
    Attention,
}

/// 顶部状态反馈条消息级别。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackBanner {
    Info(String),
    Error(String),
}

/// 需要二次点击确认的高风险副作用动作（防误触）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    ShutdownAgent,
    ShutdownService,
    InstallBootstrap { mode: BootstrapMode },
    UninstallBootstrap { mode: BootstrapMode },
    StartBootstrap { mode: BootstrapMode },
    StopBootstrap { mode: BootstrapMode },
    SyncEnv { scope: EnvScope },
    SyncShims,
    PullRepo,
    PushRepo,
}

impl ConfirmAction {
    /// 返回用于提示条的人类可读二次确认说明。
    #[must_use]
    pub const fn prompt_label(self) -> &'static str {
        match self {
            Self::ShutdownAgent => "Click again to confirm shutting down the running Agent",
            Self::ShutdownService => "Click again to confirm shutting down the running Service",
            Self::InstallBootstrap {
                mode: BootstrapMode::User,
            } => "Click again to register User bootstrap (will not auto-start)",
            Self::InstallBootstrap {
                mode: BootstrapMode::System,
            } => "Click again to register System service bootstrap (will not auto-start)",
            Self::InstallBootstrap {
                mode: BootstrapMode::Both,
            } => "Click again to register User + System bootstrap (will not auto-start)",
            Self::UninstallBootstrap {
                mode: BootstrapMode::User,
            } => "Click again to uninstall User bootstrap",
            Self::UninstallBootstrap {
                mode: BootstrapMode::System,
            } => "Click again to uninstall System service bootstrap",
            Self::UninstallBootstrap {
                mode: BootstrapMode::Both,
            } => "Click again to uninstall User + System bootstrap",
            Self::StartBootstrap {
                mode: BootstrapMode::User,
            } => "Click again to manually start User bootstrap",
            Self::StartBootstrap {
                mode: BootstrapMode::System,
            } => "Click again to manually start System service",
            Self::StartBootstrap {
                mode: BootstrapMode::Both,
            } => "Click again to manually start User + System bootstrap",
            Self::StopBootstrap {
                mode: BootstrapMode::User,
            } => "Click again to stop User bootstrap",
            Self::StopBootstrap {
                mode: BootstrapMode::System,
            } => "Click again to stop System service",
            Self::StopBootstrap {
                mode: BootstrapMode::Both,
            } => "Click again to stop User + System bootstrap",
            Self::SyncEnv { .. } => "Click again to confirm syncing environment variables",
            Self::SyncShims => "Click again to confirm syncing managed shims",
            Self::PullRepo => "Click again to pull remote config repo and reload",
            Self::PushRepo => "Click again to validate, commit, and push config repo",
        }
    }
}

/// 桌面客户端完整视图状态。
#[derive(Debug)]
pub struct UiState {
    pub page: NavPage,
    pub theme: ThemePreference,
    pub settings: SettingsStore,
    pub scope_filter: ScopeFilter,
    pub state_filter: StateFilter,
    pub selected_task: Option<String>,
    pub log_query: String,
    pub logs_errors_only: bool,
    pub log_limit: usize,
    pub logs: Vec<String>,
    pub log_buffer: Arc<ConsoleBuffer>,
    pub log_terminal_state: TerminalViewState,
    pub agent_connection: ScopeConnectionState,
    pub service_connection: ScopeConnectionState,
    pub offline_fallback: bool,
    pub tasks: Vec<TaskViewItem>,
    pub config_overview: ConfigOverview,
    pub plan_items: Vec<PlanItemView>,
    pub bootstrap_steps: Vec<BootstrapStepView>,
    pub bootstrap_step_count: usize,
    pub bootstrap_mode: BootstrapMode,
    pub bootstrap_status: Option<BootstrapStatusReport>,
    pub bootstrap_preview: Option<BootstrapPreviewView>,
    pub doctor: DoctorSummary,
    pub validation_summary: Option<String>,
    pub update_status: Option<UpdateCheckView>,
    pub update_preview: Option<String>,
    pub update_banner: Option<UpdateBannerState>,
    pub update_banner_managed_readonly: bool,
    pub update_badge: UpdateStatusBadgeState,
    pub env_scope: EnvScope,
    pub env_preview: Option<EnvSyncPreviewView>,
    pub shims_preview: Option<ShimsPreviewView>,
    pub repo_status: RepoStatusView,
    pub repo_preview: Option<RepoSyncView>,
    pub pending_confirm: Option<ConfirmAction>,
    pub feedback: Option<FeedbackBanner>,
}

impl Clone for UiState {
    fn clone(&self) -> Self {
        Self {
            page: self.page,
            theme: self.theme,
            settings: clone_settings_store(&self.settings),
            scope_filter: self.scope_filter,
            state_filter: self.state_filter,
            selected_task: self.selected_task.clone(),
            log_query: self.log_query.clone(),
            logs_errors_only: self.logs_errors_only,
            log_limit: self.log_limit,
            logs: self.logs.clone(),
            log_buffer: Arc::clone(&self.log_buffer),
            log_terminal_state: self.log_terminal_state.clone(),
            agent_connection: self.agent_connection,
            service_connection: self.service_connection,
            offline_fallback: self.offline_fallback,
            tasks: self.tasks.clone(),
            config_overview: self.config_overview.clone(),
            plan_items: self.plan_items.clone(),
            bootstrap_steps: self.bootstrap_steps.clone(),
            bootstrap_step_count: self.bootstrap_step_count,
            bootstrap_mode: self.bootstrap_mode,
            bootstrap_status: self.bootstrap_status.clone(),
            bootstrap_preview: self.bootstrap_preview.clone(),
            doctor: self.doctor.clone(),
            validation_summary: self.validation_summary.clone(),
            update_status: self.update_status.clone(),
            update_preview: self.update_preview.clone(),
            update_banner: self.update_banner.clone(),
            update_banner_managed_readonly: self.update_banner_managed_readonly,
            update_badge: self.update_badge,
            env_scope: self.env_scope,
            env_preview: self.env_preview.clone(),
            shims_preview: self.shims_preview.clone(),
            repo_status: self.repo_status.clone(),
            repo_preview: self.repo_preview.clone(),
            pending_confirm: self.pending_confirm,
            feedback: self.feedback.clone(),
        }
    }
}

impl Default for UiState {
    fn default() -> Self {
        let settings = SettingsStore::new();
        Self {
            page: NavPage::Tasks,
            theme: store_theme_preference(&settings),
            settings,
            scope_filter: ScopeFilter::All,
            state_filter: StateFilter::All,
            selected_task: None,
            log_query: String::new(),
            logs_errors_only: false,
            log_limit: 100,
            logs: Vec::new(),
            log_buffer: Arc::new(ConsoleBuffer::new()),
            log_terminal_state: TerminalViewState::new(),
            agent_connection: ScopeConnectionState::Offline,
            service_connection: ScopeConnectionState::Offline,
            offline_fallback: true,
            tasks: Vec::new(),
            config_overview: ConfigOverview::default(),
            plan_items: Vec::new(),
            bootstrap_steps: Vec::new(),
            bootstrap_step_count: 0,
            bootstrap_mode: BootstrapMode::User,
            bootstrap_status: None,
            bootstrap_preview: None,
            doctor: DoctorSummary {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                ..DoctorSummary::default()
            },
            validation_summary: None,
            update_status: None,
            update_preview: None,
            update_banner: None,
            update_banner_managed_readonly: false,
            update_badge: UpdateStatusBadgeState::Hidden,
            env_scope: EnvScope::All,
            env_preview: None,
            shims_preview: None,
            repo_status: RepoStatusView::default(),
            repo_preview: None,
            pending_confirm: None,
            feedback: None,
        }
    }
}

/// 驱动 `UiState` 演进的纯数据动作枚举。
#[derive(Debug)]
pub enum UiAction {
    Navigate(NavPage),
    /// 按标准三态顺序循环主题（`Light -> Dark -> System -> Light`）。
    ToggleTheme,
    /// 显式设置三态或高对比度主题偏好并同步至 `settings.builtin().appearance.theme`。
    SetTheme(ThemePreference),
    /// 应用完整的 `unbound_ui::SettingsStore` 并同步顶层主题偏好。
    ApplySettings(Box<SettingsStore>),
    SetScopeFilter(ScopeFilter),
    SetStateFilter(StateFilter),
    SelectTask(Option<String>),
    CycleSelectedTask(isize),
    SetLogQuery(String),
    SetLogsErrorsOnly(bool),
    SetLogLimit(usize),
    SetBootstrapMode(BootstrapMode),
    ApplyStatus(Box<AggregatedStatus>),
    ApplyLogs {
        task: String,
        lines: Vec<String>,
    },
    SetValidationSummary(String),
    SetBootstrapPreview(BootstrapPreviewView),
    SetUpdateStatus(UpdateCheckView),
    SetUpdatePreview(String),
    SetUpdateBanner {
        banner: Option<UpdateBannerState>,
        managed_readonly: bool,
        badge: UpdateStatusBadgeState,
    },
    SetEnvScope(EnvScope),
    SetEnvPreview(EnvSyncPreviewView),
    SetShimsPreview(ShimsPreviewView),
    SetRepoStatus(RepoStatusView),
    SetRepoPreview(RepoSyncView),
    SetPendingConfirm(Option<ConfirmAction>),
    SetFeedback(FeedbackBanner),
    ClearFeedback,
}

/// 纯函数状态归约器：输入动作更新 `UiState`，不含任何 I/O 副作用。
pub fn reduce(state: &mut UiState, action: UiAction) {
    match action {
        UiAction::Navigate(page) => {
            state.page = page;
            state.pending_confirm = None;
        }
        UiAction::ToggleTheme => {
            let next = state.theme.cycle_three_state();
            state.theme = next;
            set_store_theme_preference(&mut state.settings, next);
        }
        UiAction::SetTheme(pref) => {
            state.theme = pref;
            set_store_theme_preference(&mut state.settings, pref);
        }
        UiAction::ApplySettings(settings) => {
            let settings = *settings;
            state.theme = store_theme_preference(&settings);
            state.settings = settings;
        }
        UiAction::SetScopeFilter(filter) => {
            state.scope_filter = filter;
            state.pending_confirm = None;
        }
        UiAction::SetStateFilter(filter) => {
            state.state_filter = filter;
            state.pending_confirm = None;
        }
        UiAction::SelectTask(name) => {
            if state.selected_task != name {
                state.clear_log_buffer();
            }
            state.selected_task = name;
            state.pending_confirm = None;
        }
        UiAction::CycleSelectedTask(delta) => {
            if state.tasks.is_empty() {
                state.selected_task = None;
                return;
            }
            let current = state
                .selected_task
                .as_deref()
                .and_then(|sel| state.tasks.iter().position(|t| t.name == sel))
                .unwrap_or(0);
            let len = state.tasks.len() as isize;
            let next = ((current as isize + delta).rem_euclid(len)) as usize;
            let next_name = Some(state.tasks[next].name.clone());
            if state.selected_task != next_name {
                state.clear_log_buffer();
            }
            state.selected_task = next_name;
            state.pending_confirm = None;
        }
        UiAction::SetLogQuery(query) => state.log_query = query,
        UiAction::SetLogsErrorsOnly(only) => state.logs_errors_only = only,
        UiAction::SetLogLimit(limit) => state.log_limit = limit.max(10),
        UiAction::SetBootstrapMode(mode) => {
            state.bootstrap_mode = mode;
            state.pending_confirm = None;
        }
        UiAction::ApplyStatus(status) => {
            let status = *status;
            state.agent_connection = status.agent_connection;
            state.service_connection = status.service_connection;
            state.offline_fallback = status.offline_fallback;
            state.tasks = status.tasks;
            state.config_overview = status.config_overview;
            state.plan_items = status.plan_items;
            state.bootstrap_step_count = status.bootstrap_steps.len();
            state.bootstrap_steps = status.bootstrap_steps;
            state.bootstrap_status = status.bootstrap_status;
            if !status.doctor.version.is_empty() || !status.doctor.backend.is_empty() {
                state.doctor = status.doctor;
                state.repo_status = status.repo_status;
            }

            // 若当前选中任务为空或已消失，自动选中首个可见任务便于无缝查看日志
            let selected_exists = state
                .selected_task
                .as_ref()
                .is_some_and(|sel| state.tasks.iter().any(|t| &t.name == sel));
            if !selected_exists {
                state.selected_task = state.tasks.first().map(|t| t.name.clone());
            }
        }
        UiAction::ApplyLogs { task, lines } => {
            if state.selected_task.as_deref() == Some(task.as_str()) && state.logs != lines {
                state.logs = lines;
                state.rebuild_log_buffer();
            }
        }
        UiAction::SetValidationSummary(summary) => state.validation_summary = Some(summary),
        UiAction::SetBootstrapPreview(preview) => state.bootstrap_preview = Some(preview),
        UiAction::SetUpdateStatus(update) => state.update_status = Some(update),
        UiAction::SetUpdatePreview(preview) => state.update_preview = Some(preview),
        UiAction::SetUpdateBanner {
            banner,
            managed_readonly,
            badge,
        } => {
            state.update_banner = banner;
            state.update_banner_managed_readonly = managed_readonly;
            state.update_badge = badge;
        }
        UiAction::SetEnvScope(scope) => {
            state.env_scope = scope;
            state.pending_confirm = None;
        }
        UiAction::SetEnvPreview(preview) => state.env_preview = Some(preview),
        UiAction::SetShimsPreview(preview) => state.shims_preview = Some(preview),
        UiAction::SetRepoStatus(status) => state.repo_status = status,
        UiAction::SetRepoPreview(preview) => state.repo_preview = Some(preview),
        UiAction::SetPendingConfirm(confirm) => state.pending_confirm = confirm,
        UiAction::SetFeedback(banner) => state.feedback = Some(banner),
        UiAction::ClearFeedback => state.feedback = None,
    }
}

/// 按日志行前缀与关键字推断控制台流向与级别，用于 `ConsoleBuffer` 着色与筛选。
#[must_use]
pub fn classify_log_line(raw: &str) -> (LogStream, LogLevel) {
    let lower = raw.to_ascii_lowercase();
    let stream = if lower.contains("[stderr]") {
        LogStream::Stderr
    } else if lower.contains("[system]") {
        LogStream::System
    } else {
        LogStream::Stdout
    };
    let level = if lower.contains("err")
        || lower.contains("fail")
        || lower.contains("fatal")
        || lower.contains("panic")
    {
        LogLevel::Error
    } else if lower.contains("warn") {
        LogLevel::Warn
    } else if lower.contains("debug") {
        LogLevel::Debug
    } else if lower.contains("trace") {
        LogLevel::Trace
    } else if stream == LogStream::Stderr {
        LogLevel::Error
    } else {
        LogLevel::Info
    };
    (stream, level)
}

impl UiState {
    /// 清空任务日志列表与持久化控制台缓冲区，并重置终端视图滚动状态。
    pub fn clear_log_buffer(&mut self) {
        self.logs.clear();
        if !self.log_buffer.is_empty() {
            self.log_buffer = Arc::new(ConsoleBuffer::new());
        }
        self.log_terminal_state = TerminalViewState::new();
    }

    /// 将当前日志行重建为持久化 `Arc<ConsoleBuffer>`（保留 ANSI 色彩与 `\r` 进度覆写）。
    pub fn rebuild_log_buffer(&mut self) {
        let mut buffer = ConsoleBuffer::new();
        for line in &self.logs {
            let (stream, level) = classify_log_line(line);
            if line.contains('\r') {
                buffer.push_chunk(stream, level, line);
                buffer.push_chunk(stream, level, "\n");
            } else {
                buffer.push_line(stream, level, line);
            }
        }
        self.log_buffer = Arc::new(buffer);
    }

    /// 返回按当前作用域与状态筛选后的任务列表。
    pub fn visible_tasks(&self) -> Vec<&TaskViewItem> {
        self.tasks
            .iter()
            .filter(|task| match self.scope_filter {
                ScopeFilter::All => true,
                ScopeFilter::User => task.scope == RuntimeScope::User,
                ScopeFilter::System => task.scope == RuntimeScope::System,
            })
            .filter(|task| match self.state_filter {
                StateFilter::All => true,
                StateFilter::Running => {
                    matches!(task.state, TaskState::Running | TaskState::AlreadyRunning)
                }
                StateFilter::Attention => matches!(
                    task.state,
                    TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed
                ),
            })
            .collect()
    }

    /// 返回按日志关键字与错误级别过滤后的日志行。
    pub fn filtered_logs(&self) -> Vec<&str> {
        let query = self.log_query.trim().to_ascii_lowercase();
        self.logs
            .iter()
            .map(String::as_str)
            .filter(|line| {
                if self.logs_errors_only {
                    let lower = line.to_ascii_lowercase();
                    if !(lower.contains("err") || lower.contains("warn") || lower.contains("fail"))
                    {
                        return false;
                    }
                }
                query.is_empty() || line.to_ascii_lowercase().contains(&query)
            })
            .collect()
    }

    /// 离线只读降级时禁用在线控制操作（`Restart` / `Stop` / `Reload`）。
    pub fn controls_enabled(&self) -> bool {
        !self.offline_fallback
    }

    /// `Service` 端点是否在线（决定是否允许 `Launch Elevated` 与 `Shutdown Service`）。
    pub fn service_online(&self) -> bool {
        self.service_connection == ScopeConnectionState::Online
    }

    /// `Agent` 端点是否在线。
    pub fn agent_online(&self) -> bool {
        self.agent_connection == ScopeConnectionState::Online
    }

    /// 统计处于告警状态（退避、熔断或失败）的任务总数。
    pub fn attention_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.state,
                    TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed
                )
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ConfirmAction, NavPage, ScopeFilter, StateFilter, ThemePreference, UiAction, UiState,
        reduce, set_store_theme_preference, store_theme_preference,
    };
    use crate::client::{
        AggregatedStatus, ConfigOverview, DoctorSummary, ScopeConnectionState, TaskViewItem,
    };
    use pengj_env_core::env_sync::EnvScope;
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use unbound_ui::SettingsStore;
    use unbound_ui::unbound_settings_core::BuiltinModuleId;

    fn sample_status(offline: bool) -> AggregatedStatus {
        AggregatedStatus {
            agent_connection: if offline {
                ScopeConnectionState::Offline
            } else {
                ScopeConnectionState::Online
            },
            service_connection: ScopeConnectionState::Offline,
            offline_fallback: offline,
            tasks: vec![
                TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::User,
                    state: TaskState::Running,
                    pid: Some(1234),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                },
                TaskViewItem {
                    name: String::from("example-service"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::System,
                    privilege: PrivilegeLevel::Elevated,
                    state: TaskState::CircuitOpen,
                    pid: None,
                    restart_count: 5,
                    consecutive_failures: 5,
                    source_label: String::from("10-system.toml"),
                },
            ],
            config_overview: ConfigOverview::default(),
            bootstrap_steps: Vec::new(),
            bootstrap_status: None,
            plan_items: Vec::new(),
            doctor: DoctorSummary::default(),
            repo_status: crate::client::RepoStatusView::default(),
        }
    }

    #[test]
    fn reducer_filters_tasks_logs_and_toggles_offline_controls() {
        let mut state = UiState::default();
        assert!(!state.controls_enabled());
        assert_eq!(state.theme, ThemePreference::System);

        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(sample_status(false))),
        );
        assert!(state.controls_enabled());
        assert_eq!(state.selected_task.as_deref(), Some("example-daemon"));
        assert_eq!(state.attention_count(), 1);

        reduce(&mut state, UiAction::CycleSelectedTask(1));
        assert_eq!(state.selected_task.as_deref(), Some("example-service"));
        reduce(&mut state, UiAction::CycleSelectedTask(-1));
        assert_eq!(state.selected_task.as_deref(), Some("example-daemon"));

        reduce(&mut state, UiAction::SetScopeFilter(ScopeFilter::System));
        assert_eq!(state.visible_tasks().len(), 1);
        assert_eq!(state.visible_tasks()[0].name, "example-service");

        reduce(&mut state, UiAction::SetScopeFilter(ScopeFilter::All));
        reduce(&mut state, UiAction::SetStateFilter(StateFilter::Attention));
        assert_eq!(state.visible_tasks().len(), 1);
        assert_eq!(state.visible_tasks()[0].state, TaskState::CircuitOpen);

        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: vec![
                    String::from("[100][stdout] service started"),
                    String::from("[101][stderr] ERROR timeout"),
                ],
            },
        );
        reduce(&mut state, UiAction::SetLogsErrorsOnly(true));
        assert_eq!(state.filtered_logs(), vec!["[101][stderr] ERROR timeout"]);
        reduce(&mut state, UiAction::SetLogsErrorsOnly(false));
        reduce(&mut state, UiAction::SetLogQuery(String::from("error")));
        assert_eq!(state.filtered_logs(), vec!["[101][stderr] ERROR timeout"]);

        reduce(
            &mut state,
            UiAction::SetPendingConfirm(Some(ConfirmAction::ShutdownAgent)),
        );
        assert_eq!(state.pending_confirm, Some(ConfirmAction::ShutdownAgent));
        reduce(&mut state, UiAction::Navigate(NavPage::System));
        assert_eq!(state.pending_confirm, None);

        // 验证三态循环：System -> Light -> Dark -> System 并同步到 SettingsStore
        reduce(&mut state, UiAction::ToggleTheme);
        assert_eq!(state.theme, ThemePreference::Light);
        assert_eq!(
            store_theme_preference(&state.settings),
            ThemePreference::Light
        );
        reduce(&mut state, UiAction::ToggleTheme);
        assert_eq!(state.theme, ThemePreference::Dark);
        assert_eq!(
            store_theme_preference(&state.settings),
            ThemePreference::Dark
        );
        reduce(&mut state, UiAction::ToggleTheme);
        assert_eq!(state.theme, ThemePreference::System);
        assert_eq!(
            store_theme_preference(&state.settings),
            ThemePreference::System
        );

        // 验证 ApplySettings 同步状态并支持导航至 Settings 页
        let mut updated_settings = SettingsStore::new();
        set_store_theme_preference(&mut updated_settings, ThemePreference::Light);
        let _ = updated_settings.update_builtin(BuiltinModuleId::Display, |b| {
            b.display.ui_scale = 1.25;
        });
        reduce(
            &mut state,
            UiAction::ApplySettings(Box::new(updated_settings)),
        );
        assert_eq!(state.theme, ThemePreference::Light);
        assert!((state.settings.builtin().display.ui_scale - 1.25).abs() < f32::EPSILON);

        reduce(&mut state, UiAction::Navigate(NavPage::Settings));
        assert_eq!(state.page, NavPage::Settings);

        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(sample_status(true))),
        );
        assert!(!state.controls_enabled());

        reduce(&mut state, UiAction::Navigate(NavPage::Env));
        assert_eq!(state.page, NavPage::Env);
        reduce(&mut state, UiAction::SetEnvScope(EnvScope::User));
        assert_eq!(state.env_scope, EnvScope::User);
        reduce(
            &mut state,
            UiAction::SetPendingConfirm(Some(ConfirmAction::SyncEnv {
                scope: EnvScope::User,
            })),
        );
        assert!(
            ConfirmAction::SyncEnv {
                scope: EnvScope::User
            }
            .prompt_label()
            .contains("environment variables")
        );
        reduce(&mut state, UiAction::Navigate(NavPage::Shims));
        assert_eq!(state.page, NavPage::Shims);
        assert_eq!(state.pending_confirm, None);
        assert!(
            ConfirmAction::SyncShims
                .prompt_label()
                .contains("managed shims")
        );
    }

    #[test]
    fn apply_logs_populates_console_buffer_with_ansi_levels_and_cr_overwrite() {
        use unbound_ui::widgets::terminal_view::{ConsoleFilter, LogLevel, LogStream};

        let mut state = UiState::default();
        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(sample_status(false))),
        );

        let initial_lines = vec![
            String::from("[100][stdout] \x1b[32mservice started\x1b[0m"),
            String::from("loading 10%\rloading 100%"),
            String::from("[102][stderr] \x1b[31mERROR timeout\x1b[0m"),
        ];
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: initial_lines.clone(),
            },
        );
        assert_eq!(state.log_buffer.len(), 3);
        let first_ptr = std::sync::Arc::as_ptr(&state.log_buffer);

        let lines = state.log_buffer.lines();
        assert_eq!(lines[0].stream, LogStream::Stdout);
        assert_eq!(lines[0].level, LogLevel::Info);
        assert!(!lines[0].spans.is_empty());
        assert_eq!(lines[1].plain, "loading 100%");
        assert_eq!(lines[2].stream, LogStream::Stderr);
        assert_eq!(lines[2].level, LogLevel::Error);

        let exported_err = state.log_buffer.export_plain_text(
            ConsoleFilter {
                min_level: LogLevel::Warn,
                ..ConsoleFilter::show_all()
            },
            "",
        );
        assert!(exported_err.contains("ERROR timeout"));
        assert!(!exported_err.contains("service started"));

        // 相同日志行重复投递不应重建 ConsoleBuffer
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: initial_lines,
            },
        );
        assert_eq!(std::sync::Arc::as_ptr(&state.log_buffer), first_ptr);

        // 切换任务时清空缓冲区
        reduce(
            &mut state,
            UiAction::SelectTask(Some(String::from("example-service"))),
        );
        assert!(state.log_buffer.is_empty());
    }
}
