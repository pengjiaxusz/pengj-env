use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use unbound_settings_core::{BuiltinModuleId, ThemeMode as CoreThemeMode};
use unbound_ui::settings::{
    BackdropPreference, CURRENT_SCHEMA_VERSION, MigrationPipeline, SettingsStore,
};
use unbound_ui::theme::ThemePreference;
use unbound_ui::widgets::terminal_view::{ConsoleBuffer, LogLevel, LogStream, TerminalViewState};
use unbound_ui::widgets::{UpdateBannerState, UpdateStatusBadgeState};

use pengj_env_core::RuntimeScope;
use pengj_env_core::bootstrap::{BootstrapMode, BootstrapStatusReport};
use pengj_env_core::env_sync::EnvScope;
use pengj_env_core::repo_sync::{DEFAULT_PUSH_COMMIT_MESSAGE, normalize_repo_url};
use pengj_env_core::supervisor::{HealthStatus, TaskState};

use crate::client::{
    AggregatedStatus, BootstrapOperation, BootstrapPreviewView, BootstrapStepView, ConfigOverview,
    DoctorSummary, EnvSyncPreviewView, PlanItemView, RepoStatusView, RepoSyncView,
    ScopeConnectionState, ShimsPreviewView, TaskViewItem, UpdateCheckView,
};
use crate::i18n::PengjEnvStrings;
use unbound_i18n::Locale;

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

pub type ThemeMode = ThemePreference;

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

#[must_use]
pub const fn store_theme_preference(store: &SettingsStore) -> ThemePreference {
    match store.builtin().appearance.theme {
        CoreThemeMode::System => ThemePreference::System,
        CoreThemeMode::Light => ThemePreference::Light,
        CoreThemeMode::Dark => ThemePreference::Dark,
        CoreThemeMode::HighContrast => ThemePreference::HighContrast,
    }
}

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

#[must_use]
pub const fn store_backdrop_preference(store: &SettingsStore) -> BackdropPreference {
    store.builtin().appearance.backdrop
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScopeFilter {
    #[default]
    All,
    User,
    System,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StateFilter {
    #[default]
    All,
    Running,
    Attention,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackBanner {
    Info(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EnvChangeKindFilter {
    #[default]
    All,
    Add,
    Update,
    UpdatePath,
    RemoveShadow,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShimsViewTab {
    #[default]
    ScanScores,
    SyncDiff,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ShimsActionFilter {
    #[default]
    All,
    Create,
    Update,
    Remove,
    Keep,
    Skip,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyYamlModalState {
    pub input: String,
    pub preview_toml: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RepoBindField {
    #[default]
    Target,
    Branch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoBindModalState {
    pub target: String,
    pub branch: String,
    pub focused_field: RepoBindField,
    pub dry_run: bool,
    pub error: Option<String>,
}

impl Default for RepoBindModalState {
    fn default() -> Self {
        Self {
            target: String::new(),
            branch: String::from("main"),
            focused_field: RepoBindField::Target,
            dry_run: true,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPushModalState {
    pub commit_message: String,
    pub dry_run: bool,
    pub error: Option<String>,
}

impl Default for RepoPushModalState {
    fn default() -> Self {
        Self {
            commit_message: String::from(DEFAULT_PUSH_COMMIT_MESSAGE),
            dry_run: true,
            error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    StopTask {
        task: String,
        scope: RuntimeScope,
    },
    ShutdownAgent,
    ShutdownService,
    ApplyEnvSync {
        scope: EnvScope,
    },
    ApplyShimsSync,
    PullRepo,
    PushRepo {
        commit_message: String,
    },
    Bootstrap {
        op: BootstrapOperation,
        mode: BootstrapMode,
    },
}

pub const PENDING_OP_RELOAD: &str = "reload";

#[must_use]
pub fn pending_op_restart_key(name: &str, scope: RuntimeScope) -> String {
    format!("restart:{name}:{scope:?}")
}

#[must_use]
pub fn pending_op_stop_key(name: &str, scope: RuntimeScope) -> String {
    format!("stop:{name}:{scope:?}")
}

#[must_use]
pub fn pending_op_elevated_key(name: &str) -> String {
    format!("elevated:{name}")
}

#[must_use]
pub fn pending_op_shutdown_key(scope: RuntimeScope) -> String {
    format!("shutdown:{scope:?}")
}

#[must_use]
pub fn pending_op_bootstrap_key(op: BootstrapOperation, mode: BootstrapMode) -> String {
    format!("bootstrap:{}:{}", op.as_str(), mode.as_str())
}

impl ConfirmAction {
    #[must_use]
    pub fn pending_op_key(&self) -> String {
        match self {
            Self::StopTask { task, scope } => pending_op_stop_key(task, *scope),
            Self::ShutdownAgent => pending_op_shutdown_key(RuntimeScope::User),
            Self::ShutdownService => pending_op_shutdown_key(RuntimeScope::System),
            Self::ApplyEnvSync { scope } => format!("env_apply:{scope:?}"),
            Self::ApplyShimsSync => String::from("shims_apply"),
            Self::PullRepo => String::from("repo_pull"),
            Self::PushRepo { .. } => String::from("repo_push"),
            Self::Bootstrap { op, mode } => pending_op_bootstrap_key(*op, *mode),
        }
    }

    #[must_use]
    pub fn target_label(&self) -> String {
        let s = PengjEnvStrings::for_locale(Locale::EnUs);
        self.target_label_localized(&s)
    }

    #[must_use]
    pub fn target_label_localized(&self, s: &PengjEnvStrings) -> String {
        match self {
            Self::StopTask { task, scope } => format!("{task} ({scope:?})"),
            Self::ShutdownAgent => String::from(s.confirm_target_agent),
            Self::ShutdownService => String::from(s.confirm_target_service),
            Self::ApplyEnvSync { scope } => s.fmt_confirm_target_env(format!("{scope:?}")),
            Self::ApplyShimsSync => String::from(s.confirm_target_shims),
            Self::PullRepo => String::from(s.confirm_target_repo_pull),
            Self::PushRepo { .. } => String::from(s.confirm_target_repo_push),
            Self::Bootstrap { op, mode } => format!("{} ({})", op.as_str(), mode.as_str()),
        }
    }

    #[must_use]
    pub const fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::StopTask { .. }
                | Self::ShutdownAgent
                | Self::ShutdownService
                | Self::Bootstrap {
                    op: BootstrapOperation::Uninstall | BootstrapOperation::Stop,
                    ..
                }
                | Self::ApplyEnvSync { .. }
                | Self::ApplyShimsSync
                | Self::PushRepo { .. }
        )
    }

    #[must_use]
    pub fn prompt_label(&self) -> String {
        let s = PengjEnvStrings::for_locale(Locale::EnUs);
        self.prompt_label_localized(&s)
    }

    #[must_use]
    pub fn prompt_label_localized(&self, s: &PengjEnvStrings) -> String {
        match self {
            Self::StopTask { task, scope } => {
                s.fmt_confirm_prompt_stop_task(task, format!("{scope:?}"))
            }
            Self::ShutdownAgent => String::from(s.confirm_prompt_shutdown_agent),
            Self::ShutdownService => String::from(s.confirm_prompt_shutdown_service),
            Self::ApplyEnvSync { scope } => s.fmt_confirm_prompt_apply_env(format!("{scope:?}")),
            Self::ApplyShimsSync => String::from(s.confirm_prompt_apply_shims),
            Self::PullRepo => String::from(s.confirm_prompt_pull_repo),
            Self::PushRepo { commit_message } => s.fmt_confirm_prompt_push_repo(commit_message),
            Self::Bootstrap { op, mode } => match (op, mode) {
                (BootstrapOperation::Install, BootstrapMode::User) => {
                    String::from(s.confirm_prompt_bootstrap_install_user)
                }
                (BootstrapOperation::Install, BootstrapMode::System) => {
                    String::from(s.confirm_prompt_bootstrap_install_system)
                }
                (BootstrapOperation::Install, BootstrapMode::Both) => {
                    String::from(s.confirm_prompt_bootstrap_install_both)
                }
                (BootstrapOperation::Uninstall, BootstrapMode::User) => {
                    String::from(s.confirm_prompt_bootstrap_uninstall_user)
                }
                (BootstrapOperation::Uninstall, BootstrapMode::System) => {
                    String::from(s.confirm_prompt_bootstrap_uninstall_system)
                }
                (BootstrapOperation::Uninstall, BootstrapMode::Both) => {
                    String::from(s.confirm_prompt_bootstrap_uninstall_both)
                }
                (BootstrapOperation::Start, BootstrapMode::User) => {
                    String::from(s.confirm_prompt_bootstrap_start_user)
                }
                (BootstrapOperation::Start, BootstrapMode::System) => {
                    String::from(s.confirm_prompt_bootstrap_start_system)
                }
                (BootstrapOperation::Start, BootstrapMode::Both) => {
                    String::from(s.confirm_prompt_bootstrap_start_both)
                }
                (BootstrapOperation::Stop, BootstrapMode::User) => {
                    String::from(s.confirm_prompt_bootstrap_stop_user)
                }
                (BootstrapOperation::Stop, BootstrapMode::System) => {
                    String::from(s.confirm_prompt_bootstrap_stop_system)
                }
                (BootstrapOperation::Stop, BootstrapMode::Both) => {
                    String::from(s.confirm_prompt_bootstrap_stop_both)
                }
            },
        }
    }
}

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
    pub log_task_select_open: bool,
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
    pub bootstrap_preview_op: BootstrapOperation,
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
    pub pending_ops: BTreeSet<String>,
    pub detail_task: Option<(String, RuntimeScope)>,
    pub aggregated_alerts_open: bool,
    pub service_feedback_history: Vec<String>,
    pub env_scope_filter: ScopeFilter,
    pub env_kind_filter: EnvChangeKindFilter,
    pub env_expanded_keys: BTreeSet<String>,
    pub shims_view_tab: ShimsViewTab,
    pub shims_action_filter: ShimsActionFilter,
    pub shims_expanded_keys: BTreeSet<String>,
    pub legacy_yaml_modal: Option<LegacyYamlModalState>,
    pub repo_bind_modal: Option<RepoBindModalState>,
    pub repo_push_modal: Option<RepoPushModalState>,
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
            bootstrap_preview_op: self.bootstrap_preview_op,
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
            pending_confirm: self.pending_confirm.clone(),
            feedback: self.feedback.clone(),
            pending_ops: self.pending_ops.clone(),
            detail_task: self.detail_task.clone(),
            aggregated_alerts_open: self.aggregated_alerts_open,
            service_feedback_history: self.service_feedback_history.clone(),
            env_scope_filter: self.env_scope_filter,
            env_kind_filter: self.env_kind_filter,
            env_expanded_keys: self.env_expanded_keys.clone(),
            shims_view_tab: self.shims_view_tab,
            shims_action_filter: self.shims_action_filter,
            shims_expanded_keys: self.shims_expanded_keys.clone(),
            log_task_select_open: self.log_task_select_open,
            legacy_yaml_modal: self.legacy_yaml_modal.clone(),
            repo_bind_modal: self.repo_bind_modal.clone(),
            repo_push_modal: self.repo_push_modal.clone(),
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
            bootstrap_preview_op: BootstrapOperation::Install,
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
            pending_ops: BTreeSet::new(),
            detail_task: None,
            aggregated_alerts_open: false,
            service_feedback_history: Vec::new(),
            env_scope_filter: ScopeFilter::All,
            env_kind_filter: EnvChangeKindFilter::All,
            env_expanded_keys: BTreeSet::new(),
            shims_view_tab: ShimsViewTab::ScanScores,
            shims_action_filter: ShimsActionFilter::All,
            shims_expanded_keys: BTreeSet::new(),
            log_task_select_open: false,
            legacy_yaml_modal: None,
            repo_bind_modal: None,
            repo_push_modal: None,
        }
    }
}

#[derive(Debug)]
pub enum UiAction {
    Navigate(NavPage),
    ToggleTheme,
    SetTheme(ThemePreference),
    ApplySettings(Box<SettingsStore>),
    SetScopeFilter(ScopeFilter),
    SetStateFilter(StateFilter),
    SelectTask(Option<String>),
    CycleSelectedTask(isize),
    SetLogQuery(String),
    SetLogsErrorsOnly(bool),
    SetLogLimit(usize),
    SetBootstrapMode(BootstrapMode),
    SetBootstrapPreviewOp(BootstrapOperation),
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
    CancelConfirm,
    SetFeedback(FeedbackBanner),
    ClearFeedback,
    OpenTaskDetail {
        task: String,
        scope: RuntimeScope,
    },
    CloseTaskDetail,
    ClearLogView,
    SelectLogTask(Option<String>),
    ToggleLogTaskSelect,
    SetLogTaskSelectOpen(bool),
    ToggleAggregatedAlerts,
    BeginPendingOp(String),
    EndPendingOp(String),
    RecordServiceFeedback(String),
    SetEnvScopeFilter(ScopeFilter),
    SetEnvKindFilter(EnvChangeKindFilter),
    ToggleEnvExpanded(String),
    SetShimsViewTab(ShimsViewTab),
    SetShimsActionFilter(ShimsActionFilter),
    ToggleShimsExpanded(String),
    OpenLegacyYamlModal,
    UpdateLegacyYamlInput(String),
    SetLegacyYamlPreview(Result<String, String>),
    CloseLegacyYamlModal,
    OpenRepoBindModal,
    UpdateRepoBindModal {
        target: String,
        branch: String,
        dry_run: bool,
    },
    SetRepoBindFocus(RepoBindField),
    SetRepoBindError(Option<String>),
    CloseRepoBindModal,
    OpenRepoPushModal,
    UpdateRepoPushModal {
        commit_message: String,
        dry_run: bool,
    },
    SetRepoPushError(Option<String>),
    CloseRepoPushModal,
}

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
        UiAction::SetBootstrapPreviewOp(op) => {
            state.bootstrap_preview_op = op;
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
        UiAction::CancelConfirm => state.pending_confirm = None,
        UiAction::SetFeedback(banner) => state.feedback = Some(banner),
        UiAction::ClearFeedback => state.feedback = None,
        UiAction::OpenTaskDetail { task, scope } => {
            state.detail_task = Some((task, scope));
        }
        UiAction::CloseTaskDetail => {
            state.detail_task = None;
        }
        UiAction::ClearLogView => {
            state.clear_log_buffer();
        }
        UiAction::SelectLogTask(name) => {
            if state.selected_task != name {
                state.clear_log_buffer();
            }
            state.selected_task = name;
            state.log_task_select_open = false;
        }
        UiAction::ToggleLogTaskSelect => {
            state.log_task_select_open = !state.log_task_select_open;
        }
        UiAction::SetLogTaskSelectOpen(open) => {
            state.log_task_select_open = open;
        }
        UiAction::ToggleAggregatedAlerts => {
            state.aggregated_alerts_open = !state.aggregated_alerts_open;
        }
        UiAction::BeginPendingOp(key) => {
            state.pending_ops.insert(key);
        }
        UiAction::EndPendingOp(key) => {
            state.pending_ops.remove(&key);
        }
        UiAction::RecordServiceFeedback(msg) => {
            state.push_service_feedback(msg);
        }
        UiAction::SetEnvScopeFilter(filter) => {
            state.env_scope_filter = filter;
        }
        UiAction::SetEnvKindFilter(filter) => {
            state.env_kind_filter = filter;
        }
        UiAction::ToggleEnvExpanded(key) => {
            if !state.env_expanded_keys.remove(&key) {
                state.env_expanded_keys.insert(key);
            }
        }
        UiAction::SetShimsViewTab(tab) => {
            state.shims_view_tab = tab;
        }
        UiAction::SetShimsActionFilter(filter) => {
            state.shims_action_filter = filter;
        }
        UiAction::ToggleShimsExpanded(key) => {
            if !state.shims_expanded_keys.remove(&key) {
                state.shims_expanded_keys.insert(key);
            }
        }
        UiAction::OpenLegacyYamlModal => {
            if state.legacy_yaml_modal.is_none() {
                state.legacy_yaml_modal = Some(LegacyYamlModalState::default());
            }
        }
        UiAction::UpdateLegacyYamlInput(input) => {
            let modal = state
                .legacy_yaml_modal
                .get_or_insert_with(LegacyYamlModalState::default);
            modal.input = input;
            modal.error = None;
        }
        UiAction::SetLegacyYamlPreview(result) => {
            let modal = state
                .legacy_yaml_modal
                .get_or_insert_with(LegacyYamlModalState::default);
            match result {
                Ok(toml) => {
                    modal.preview_toml = Some(toml);
                    modal.error = None;
                }
                Err(err) => {
                    modal.error = Some(err);
                }
            }
        }
        UiAction::CloseLegacyYamlModal => {
            state.legacy_yaml_modal = None;
        }
        UiAction::OpenRepoBindModal => {
            if state.repo_bind_modal.is_none() {
                state.repo_bind_modal = Some(RepoBindModalState::default());
            }
        }
        UiAction::UpdateRepoBindModal {
            target,
            branch,
            dry_run,
        } => {
            let modal = state
                .repo_bind_modal
                .get_or_insert_with(RepoBindModalState::default);
            modal.target = target;
            modal.branch = branch;
            modal.dry_run = dry_run;
            modal.error = None;
        }
        UiAction::SetRepoBindFocus(field) => {
            if let Some(modal) = state.repo_bind_modal.as_mut() {
                modal.focused_field = field;
            }
        }
        UiAction::SetRepoBindError(error) => {
            let modal = state
                .repo_bind_modal
                .get_or_insert_with(RepoBindModalState::default);
            modal.error = error;
        }
        UiAction::CloseRepoBindModal => {
            state.repo_bind_modal = None;
        }
        UiAction::OpenRepoPushModal => {
            if state.repo_push_modal.is_none() {
                state.repo_push_modal = Some(RepoPushModalState::default());
            }
        }
        UiAction::UpdateRepoPushModal {
            commit_message,
            dry_run,
        } => {
            let modal = state
                .repo_push_modal
                .get_or_insert_with(RepoPushModalState::default);
            modal.commit_message = commit_message;
            modal.dry_run = dry_run;
            modal.error = None;
        }
        UiAction::SetRepoPushError(error) => {
            let modal = state
                .repo_push_modal
                .get_or_insert_with(RepoPushModalState::default);
            modal.error = error;
        }
        UiAction::CloseRepoPushModal => {
            state.repo_push_modal = None;
        }
    }
}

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
    pub fn clear_log_buffer(&mut self) {
        self.logs.clear();
        if !self.log_buffer.is_empty() {
            self.log_buffer = Arc::new(ConsoleBuffer::new());
        }
        self.log_terminal_state = TerminalViewState::new();
    }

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
                StateFilter::Attention => {
                    matches!(
                        task.state,
                        TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed
                    ) || task.health_status == HealthStatus::Unhealthy
                }
            })
            .collect()
    }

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

    pub fn controls_enabled(&self) -> bool {
        !self.offline_fallback
    }

    pub fn service_online(&self) -> bool {
        self.service_connection == ScopeConnectionState::Online
    }

    pub fn agent_online(&self) -> bool {
        self.agent_connection == ScopeConnectionState::Online
    }

    pub fn attention_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.state,
                    TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed
                ) || t.health_status == HealthStatus::Unhealthy
            })
            .count()
    }

    #[must_use]
    pub fn is_op_pending(&self, key: &str) -> bool {
        self.pending_ops.contains(key)
    }

    #[must_use]
    pub fn is_busy(&self) -> bool {
        !self.pending_ops.is_empty()
    }

    pub fn push_service_feedback(&mut self, message: String) {
        const MAX_SERVICE_HISTORY: usize = 20;
        if message.trim().is_empty() {
            return;
        }
        self.service_feedback_history.push(message);
        if self.service_feedback_history.len() > MAX_SERVICE_HISTORY {
            let overflow = self.service_feedback_history.len() - MAX_SERVICE_HISTORY;
            self.service_feedback_history.drain(0..overflow);
        }
    }

    #[must_use]
    pub fn selected_detail_task(&self) -> Option<&TaskViewItem> {
        let (name, scope) = self.detail_task.as_ref()?;
        self.tasks
            .iter()
            .find(|t| &t.name == name && t.scope == *scope)
    }

    #[must_use]
    pub fn build_diagnostic_summary(&self) -> String {
        format!(
            "pengj-env {} | platform={} | backend={} | agent={:?} ({}) | service={:?} ({}) | config={} | state={} | tasks={} | attention={}",
            self.doctor.version,
            self.doctor.platform,
            self.doctor.backend,
            self.agent_connection,
            self.doctor.agent_endpoint,
            self.service_connection,
            self.doctor.service_endpoint,
            self.doctor.config_dir,
            self.doctor.state_dir,
            self.tasks.len(),
            self.attention_count()
        )
    }

    pub fn validate_repo_bind_target(target: &str) -> Result<String, String> {
        normalize_repo_url(target).map_err(|e| e.to_string())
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
    use pengj_env_core::supervisor::{HealthStatus, TaskState};
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use unbound_settings_core::BuiltinModuleId;
    use unbound_ui::settings::SettingsStore;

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
                    command: String::from("example-daemon"),
                    args: vec![String::from("--serve")],
                    cwd: None,
                    env_count: 1,
                    after: Vec::new(),
                    probe_summary: Some(String::from("tcp://127.0.0.1:8080 (500ms)")),
                    last_exit_code: None,
                    adopted: false,
                    health_status: HealthStatus::Disabled,
                    consecutive_health_failures: 0,
                    last_failure_reason: None,
                    cooldown_until_ms: None,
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
                    command: String::from("example-service"),
                    args: Vec::new(),
                    cwd: None,
                    env_count: 0,
                    after: vec![String::from("example-daemon")],
                    probe_summary: None,
                    last_exit_code: Some(1),
                    adopted: false,
                    health_status: HealthStatus::Disabled,
                    consecutive_health_failures: 0,
                    last_failure_reason: None,
                    cooldown_until_ms: None,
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

        state.tasks[0].health_status = HealthStatus::Unhealthy;
        state.tasks[0].consecutive_health_failures = 2;
        assert_eq!(state.attention_count(), 2);
        assert_eq!(state.visible_tasks().len(), 2);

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
            UiAction::SetPendingConfirm(Some(ConfirmAction::ApplyEnvSync {
                scope: EnvScope::User,
            })),
        );
        assert!(
            ConfirmAction::ApplyEnvSync {
                scope: EnvScope::User
            }
            .prompt_label()
            .contains("environment variables")
        );
        reduce(&mut state, UiAction::Navigate(NavPage::Shims));
        assert_eq!(state.page, NavPage::Shims);
        assert_eq!(state.pending_confirm, None);
        assert!(
            ConfirmAction::ApplyShimsSync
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

        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: initial_lines,
            },
        );
        assert_eq!(std::sync::Arc::as_ptr(&state.log_buffer), first_ptr);

        reduce(
            &mut state,
            UiAction::SelectTask(Some(String::from("example-service"))),
        );
        assert!(state.log_buffer.is_empty());
    }

    #[test]
    fn pending_ops_cancel_confirm_detail_drawer_and_clear_feedback_work() {
        use super::FeedbackBanner;
        use crate::client::BootstrapOperation;
        use pengj_env_core::bootstrap::BootstrapMode;

        let mut state = UiState::default();
        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(sample_status(false))),
        );

        assert!(!state.is_busy());
        assert!(!state.is_op_pending("task:restart:example-daemon"));
        reduce(
            &mut state,
            UiAction::BeginPendingOp(String::from("task:restart:example-daemon")),
        );
        assert!(state.is_busy());
        assert!(state.is_op_pending("task:restart:example-daemon"));
        reduce(
            &mut state,
            UiAction::EndPendingOp(String::from("task:restart:example-daemon")),
        );
        assert!(!state.is_busy());

        let stop_confirm = ConfirmAction::StopTask {
            task: String::from("example-daemon"),
            scope: RuntimeScope::User,
        };
        assert!(stop_confirm.is_destructive());
        assert!(stop_confirm.target_label().contains("example-daemon"));
        reduce(&mut state, UiAction::SetPendingConfirm(Some(stop_confirm)));
        assert!(state.pending_confirm.is_some());
        reduce(&mut state, UiAction::CancelConfirm);
        assert_eq!(state.pending_confirm, None);

        let install_confirm = ConfirmAction::Bootstrap {
            op: BootstrapOperation::Install,
            mode: BootstrapMode::User,
        };
        assert!(!install_confirm.is_destructive());
        let uninstall_confirm = ConfirmAction::Bootstrap {
            op: BootstrapOperation::Uninstall,
            mode: BootstrapMode::System,
        };
        assert!(uninstall_confirm.is_destructive());

        reduce(
            &mut state,
            UiAction::SetFeedback(FeedbackBanner::Info(String::from("done"))),
        );
        assert!(state.feedback.is_some());
        reduce(&mut state, UiAction::ClearFeedback);
        assert_eq!(state.feedback, None);

        assert!(!state.aggregated_alerts_open);
        reduce(&mut state, UiAction::ToggleAggregatedAlerts);
        assert!(state.aggregated_alerts_open);

        reduce(
            &mut state,
            UiAction::OpenTaskDetail {
                task: String::from("example-service"),
                scope: RuntimeScope::System,
            },
        );
        let detail = state.selected_detail_task().expect("detail task");
        assert_eq!(detail.last_exit_code, Some(1));
        assert_eq!(detail.after, vec!["example-daemon"]);
        reduce(&mut state, UiAction::CloseTaskDetail);
        assert!(state.selected_detail_task().is_none());

        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: vec![String::from("[1][stdout] ok")],
            },
        );
        assert_eq!(state.logs.len(), 1);
        reduce(&mut state, UiAction::ClearLogView);
        assert!(state.logs.is_empty());
        assert!(state.log_buffer.is_empty());

        reduce(
            &mut state,
            UiAction::SelectLogTask(Some(String::from("example-service"))),
        );
        assert_eq!(state.selected_task.as_deref(), Some("example-service"));

        reduce(
            &mut state,
            UiAction::RecordServiceFeedback(String::from("service unreachable")),
        );
        assert_eq!(state.service_feedback_history, vec!["service unreachable"]);
        let diag = state.build_diagnostic_summary();
        assert!(diag.contains("tasks=2"));
        assert!(diag.contains("attention=1"));
    }

    #[test]
    fn env_shims_filters_and_modals_preserve_user_input_on_error() {
        use super::{EnvChangeKindFilter, ShimsActionFilter, ShimsViewTab};

        let mut state = UiState::default();

        reduce(&mut state, UiAction::SetEnvScopeFilter(ScopeFilter::User));
        reduce(
            &mut state,
            UiAction::SetEnvKindFilter(EnvChangeKindFilter::UpdatePath),
        );
        reduce(
            &mut state,
            UiAction::ToggleEnvExpanded(String::from("PATH")),
        );
        assert!(state.env_expanded_keys.contains("PATH"));
        reduce(
            &mut state,
            UiAction::ToggleEnvExpanded(String::from("PATH")),
        );
        assert!(!state.env_expanded_keys.contains("PATH"));

        reduce(
            &mut state,
            UiAction::SetShimsViewTab(ShimsViewTab::SyncDiff),
        );
        reduce(
            &mut state,
            UiAction::SetShimsActionFilter(ShimsActionFilter::Create),
        );
        reduce(
            &mut state,
            UiAction::ToggleShimsExpanded(String::from("tool.exe")),
        );
        assert_eq!(state.shims_view_tab, ShimsViewTab::SyncDiff);
        assert_eq!(state.shims_action_filter, ShimsActionFilter::Create);
        assert!(state.shims_expanded_keys.contains("tool.exe"));
        assert_eq!(state.env_kind_filter, EnvChangeKindFilter::UpdatePath);

        reduce(&mut state, UiAction::OpenLegacyYamlModal);
        reduce(
            &mut state,
            UiAction::UpdateLegacyYamlInput(String::from("bad: [yaml")),
        );
        reduce(
            &mut state,
            UiAction::SetLegacyYamlPreview(Err(String::from("parse error"))),
        );
        let yaml_modal = state.legacy_yaml_modal.as_ref().expect("yaml modal");
        assert_eq!(yaml_modal.input, "bad: [yaml");
        assert_eq!(yaml_modal.error.as_deref(), Some("parse error"));
        reduce(&mut state, UiAction::CloseLegacyYamlModal);
        assert!(state.legacy_yaml_modal.is_none());

        let bad_url = "https://user:secret@github.com/owner/repo.git";
        reduce(&mut state, UiAction::OpenRepoBindModal);
        reduce(
            &mut state,
            UiAction::UpdateRepoBindModal {
                target: String::from(bad_url),
                branch: String::from("release"),
                dry_run: true,
            },
        );
        let err = UiState::validate_repo_bind_target(bad_url).expect_err("must reject creds");
        reduce(&mut state, UiAction::SetRepoBindError(Some(err)));
        let bind_modal = state.repo_bind_modal.as_ref().expect("bind modal");
        assert_eq!(bind_modal.target, bad_url);
        assert_eq!(bind_modal.branch, "release");
        assert!(bind_modal.error.is_some());
        reduce(&mut state, UiAction::CloseRepoBindModal);
        assert!(state.repo_bind_modal.is_none());

        reduce(&mut state, UiAction::OpenRepoPushModal);
        reduce(
            &mut state,
            UiAction::UpdateRepoPushModal {
                commit_message: String::from("chore: sync machine config"),
                dry_run: false,
            },
        );
        let push_modal = state.repo_push_modal.as_ref().expect("push modal");
        assert_eq!(push_modal.commit_message, "chore: sync machine config");
        assert!(!push_modal.dry_run);
        reduce(&mut state, UiAction::CloseRepoPushModal);
        assert!(state.repo_push_modal.is_none());
    }
}
