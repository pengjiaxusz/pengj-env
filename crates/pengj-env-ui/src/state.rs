//! 桌面客户端纯函数状态机与筛选归约逻辑（工单 #11）。

use serde::{Deserialize, Serialize};

use pengj_env_core::RuntimeScope;
use pengj_env_core::supervisor::TaskState;

use crate::client::{AggregatedStatus, ConfigOverview, ScopeConnectionState, TaskViewItem};

/// 桌面客户端三大主导航页。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavPage {
    #[default]
    Tasks,
    Logs,
    Config,
}

/// 界面明暗主题模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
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

/// 桌面客户端完整视图状态。
#[derive(Debug, Clone)]
pub struct UiState {
    pub page: NavPage,
    pub theme: ThemeMode,
    pub scope_filter: ScopeFilter,
    pub state_filter: StateFilter,
    pub selected_task: Option<String>,
    pub log_query: String,
    pub log_limit: usize,
    pub logs: Vec<String>,
    pub agent_connection: ScopeConnectionState,
    pub service_connection: ScopeConnectionState,
    pub offline_fallback: bool,
    pub tasks: Vec<TaskViewItem>,
    pub config_overview: ConfigOverview,
    pub bootstrap_step_count: usize,
    pub feedback: Option<FeedbackBanner>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            page: NavPage::Tasks,
            theme: ThemeMode::Dark,
            scope_filter: ScopeFilter::All,
            state_filter: StateFilter::All,
            selected_task: None,
            log_query: String::new(),
            log_limit: 100,
            logs: Vec::new(),
            agent_connection: ScopeConnectionState::Offline,
            service_connection: ScopeConnectionState::Offline,
            offline_fallback: true,
            tasks: Vec::new(),
            config_overview: ConfigOverview::default(),
            bootstrap_step_count: 0,
            feedback: None,
        }
    }
}

/// 驱动 `UiState` 演进的纯数据动作枚举。
#[derive(Debug, Clone)]
pub enum UiAction {
    Navigate(NavPage),
    ToggleTheme,
    SetScopeFilter(ScopeFilter),
    SetStateFilter(StateFilter),
    SelectTask(Option<String>),
    SetLogQuery(String),
    SetLogLimit(usize),
    ApplyStatus(AggregatedStatus),
    ApplyLogs { task: String, lines: Vec<String> },
    SetFeedback(FeedbackBanner),
    ClearFeedback,
}

/// 纯函数状态归约器：输入动作更新 `UiState`，不含任何 I/O 副作用。
pub fn reduce(state: &mut UiState, action: UiAction) {
    match action {
        UiAction::Navigate(page) => state.page = page,
        UiAction::ToggleTheme => {
            state.theme = match state.theme {
                ThemeMode::Dark => ThemeMode::Light,
                ThemeMode::Light => ThemeMode::Dark,
            };
        }
        UiAction::SetScopeFilter(filter) => state.scope_filter = filter,
        UiAction::SetStateFilter(filter) => state.state_filter = filter,
        UiAction::SelectTask(name) => {
            if state.selected_task != name {
                state.logs.clear();
            }
            state.selected_task = name;
        }
        UiAction::SetLogQuery(query) => state.log_query = query,
        UiAction::SetLogLimit(limit) => state.log_limit = limit.max(10),
        UiAction::ApplyStatus(status) => {
            state.agent_connection = status.agent_connection;
            state.service_connection = status.service_connection;
            state.offline_fallback = status.offline_fallback;
            state.tasks = status.tasks;
            state.config_overview = status.config_overview;
            state.bootstrap_step_count = status.bootstrap_steps.len();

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
            if state.selected_task.as_deref() == Some(task.as_str()) {
                state.logs = lines;
            }
        }
        UiAction::SetFeedback(banner) => state.feedback = Some(banner),
        UiAction::ClearFeedback => state.feedback = None,
    }
}

impl UiState {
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

    /// 返回按日志关键字（大小写不敏感）过滤后的日志行。
    pub fn filtered_logs(&self) -> Vec<&str> {
        let query = self.log_query.trim().to_ascii_lowercase();
        self.logs
            .iter()
            .map(String::as_str)
            .filter(|line| query.is_empty() || line.to_ascii_lowercase().contains(&query))
            .collect()
    }

    /// 离线只读降级时禁用在线控制操作（`Restart` / `Stop` / `Reload`）。
    pub fn controls_enabled(&self) -> bool {
        !self.offline_fallback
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
    use super::*;
    use pengj_env_core::{PrivilegeLevel, TaskKind};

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
        }
    }

    #[test]
    fn reducer_filters_tasks_logs_and_toggles_offline_controls() {
        let mut state = UiState::default();
        assert!(!state.controls_enabled());

        reduce(&mut state, UiAction::ApplyStatus(sample_status(false)));
        assert!(state.controls_enabled());
        assert_eq!(state.selected_task.as_deref(), Some("example-daemon"));
        assert_eq!(state.attention_count(), 1);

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
        reduce(&mut state, UiAction::SetLogQuery(String::from("error")));
        assert_eq!(state.filtered_logs(), vec!["[101][stderr] ERROR timeout"]);

        reduce(&mut state, UiAction::ToggleTheme);
        assert_eq!(state.theme, ThemeMode::Light);

        reduce(&mut state, UiAction::ApplyStatus(sample_status(true)));
        assert!(!state.controls_enabled());
    }
}
