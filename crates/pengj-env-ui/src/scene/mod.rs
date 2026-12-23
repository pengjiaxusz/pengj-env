//! 桌面客户端交互命中路由与基于 `unbound-ui` / `unbound-widgets` 标准组件的模块化场景绘制器。
//!
//! 本模块拆分为独立子模块以便多工单零冲突演进：
//! - `shell`：Variant A 全局壳层（左侧分组 `NavigationView`、单源离线告警、聚合告警降级条、可关闭反馈条与垂直滚动容器）；
//! - `modals`：统一模态二次确认框（`StandardAlertDialog`）、聚合告警详情弹窗及为 `#220` 预留的业务弹窗槽位；
//! - `tasks`：受管任务总览页（Balanced 密度）与右侧只读任务详情抽屉（`ViewBuilder::drawer_right`）；
//! - `logs`：任务日志页（Compact 密度、常驻搜索框、任务直达、行数切换、复制与清空视图）；
//! - `settings_view`：模块化设置中心宿主（`ViewBuilder::settings_system`）；
//! - `env` / `shims` / `config` / `bootstrap` / `system`：五页独立模块（由 `#220` 接管深度重构）。

pub mod bootstrap;
pub mod config;
pub mod env;
pub mod logs;
pub mod modals;
pub mod settings_view;
pub mod shell;
pub mod shims;
pub mod system;
pub mod tasks;

use pengj_env_core::RuntimeScope;
use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::{Rect, Vec2};
pub use unbound_ui::navigation::NAVIGATION_VIEW_SETTINGS_ID;
use unbound_ui::settings::{Locale, settings_page_title};
use unbound_ui::theme::ThemePreference;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::settings_card::{
    SETTINGS_CARD_COMPACT_HEIGHT, SETTINGS_CARD_MIN_HEIGHT, SettingsCardDesc, SettingsCardState,
};
use unbound_ui::widgets::{ControlState, PointerPhase, UpdateBannerAction};

use crate::client::BootstrapOperation;
use crate::i18n::PengjEnvStrings;
use crate::state::{ConfirmAction, NavPage, ScopeFilter, StateFilter, UiState};

pub use modals::{
    NODE_ALERTS_MODAL, NODE_ALERTS_MODAL_CLOSE, NODE_ALERTS_MODAL_SCRIM, NODE_CONFIRM_CANCEL,
    NODE_CONFIRM_DIALOG, NODE_CONFIRM_OK, NODE_DETAIL_DRAWER, NODE_DETAIL_DRAWER_CLOSE,
    NODE_DETAIL_DRAWER_SCRIM, build_confirm_alert_dialog, draw_aggregated_alerts_declarative,
    draw_confirm_dialog_declarative, draw_page_modals_slot,
};
pub use settings_view::{
    PengjEnvSettingsView, build_settings_canvas_view, build_settings_registry,
};
pub use shell::{
    build_navigation_shell, compute_content_hit_targets, compute_content_layout,
    compute_page_toolbar_buttons, draw_content, draw_with_navigation,
    draw_with_navigation_and_cursor, draw_with_navigation_and_scroll,
    draw_with_navigation_and_settings, page_content_below_toolbar, sync_navigation_shell,
};
pub use tasks::{build_task_detail_rows, draw_task_detail_drawer_declarative};

/// 导航项 ID：Tasks。
pub const NAV_ID_TASKS: u64 = 1;
/// 导航项 ID：Logs。
pub const NAV_ID_LOGS: u64 = 2;
/// 导航项 ID：Config & Plan。
pub const NAV_ID_CONFIG: u64 = 3;
/// 导航项 ID：OS Bootstrap。
pub const NAV_ID_BOOTSTRAP: u64 = 4;
/// 导航项 ID：System & Updates。
pub const NAV_ID_SYSTEM: u64 = 5;
/// 导航项 ID：Environment Variables。
pub const NAV_ID_ENV: u64 = 6;
/// 导航项 ID：App Shims。
pub const NAV_ID_SHIMS: u64 = 7;
/// 页脚导航项 ID：三态主题切换（Light -> Dark -> System）。
pub const NAV_ID_THEME: u64 = 100;
/// `pengj-env` 自定义设置模块标识（展示环境目录与设置持久化概览）。
pub const SETTINGS_MODULE_PENGJ_ENV: &str = "pengj-env";

/// 离线只读降级横幅默认英文文案（向后兼容无头检查与锚点常量）。
pub const OFFLINE_BANNER_TEXT: &str = "Offline read-only mode — Agent and Service are stopped";

/// 离线提示横幅标准高度（对齐 `AlertDesc` 默认高度）。
pub const BANNER_HEIGHT: f32 = 44.0;
pub(crate) const BANNER_GAP: f32 = 12.0;
/// 反馈提示横幅标准高度（对齐 `AlertDesc` 默认高度）。
pub const FEEDBACK_HEIGHT: f32 = 44.0;
pub(crate) const FEEDBACK_GAP: f32 = 10.0;
pub(crate) const RELOAD_WIDTH: f32 = 104.0;
pub(crate) const RELOAD_HEIGHT: f32 = 32.0;
/// 工具栏默认高度。
pub const TOOLBAR_HEIGHT: f32 = 32.0;
/// 工具栏与内容主体间距。
pub const TOOLBAR_GAP: f32 = 12.0;
/// 任务卡片标准行高（对齐 `SettingsCardDesc` 双行默认高度 68px）。
pub const TASK_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
/// 信息卡片标准行高（对齐 `SettingsCardDesc` 紧凑/双行默认高度）。
pub const INFO_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
/// 紧凑单行信息卡片高度（56px）。
pub const COMPACT_ROW_HEIGHT: f32 = SETTINGS_CARD_COMPACT_HEIGHT;
/// 卡片垂直间距。
pub const ROW_GAP: f32 = 8.0;

pub(crate) const NODE_DIVIDER: u64 = 1_000;
pub(crate) const NODE_RELOAD: u64 = 1_001;
pub(crate) const NODE_OFFLINE_ALERT: u64 = 1_002;
pub(crate) const NODE_FEEDBACK_ALERT: u64 = 1_003;
pub(crate) const NODE_UPDATE_BANNER: u64 = 1_004;
pub(crate) const NODE_UPDATE_BADGE: u64 = 1_005;
pub(crate) const NODE_AGGREGATED_ALERT: u64 = 1_006;
pub(crate) const NODE_TOOLBAR_BASE: u64 = 2_000;
pub(crate) const NODE_SEGMENT_BASE: u64 = 2_500;
pub(crate) const NODE_TASK_CARD_BASE: u64 = 3_000;
pub(crate) const NODE_TASK_BADGE_BASE: u64 = 3_500;
pub(crate) const NODE_TASK_ACTION_BASE: u64 = 4_000;
pub(crate) const NODE_LOG_HEADER: u64 = 5_000;
pub(crate) const NODE_LOG_TERMINAL: u64 = 5_001;
pub(crate) const NODE_LOG_SEARCH: u64 = 5_002;
pub(crate) const NODE_INFO_ROW_BASE: u64 = 6_000;

/// 声明式设置中心外层宿主容器节点键。
pub(crate) const SETTINGS_VIEW_HOST_KEY: u64 = 0x5E77_9E01;
/// 声明式设置中心根节点键（传入 `ViewBuilder::settings_system`）。
pub(crate) const SETTINGS_VIEW_ROOT_KEY: u64 = 0x5E77_9E02;
/// `pengj-env` 自定义设置模块信息卡片键前缀。
pub(crate) const SETTINGS_CUSTOM_CARD_KEY_BASE: u64 = 0x5E77_9E10;

/// 用户点击内容区某热区后触发的高层交互意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    Navigate(NavPage),
    ToggleTheme,
    ReloadAll,
    SetScopeFilter(ScopeFilter),
    SetStateFilter(StateFilter),
    StartAgent,
    RequestConfirm(ConfirmAction),
    CancelConfirm,
    ClearFeedback,
    ToggleAggregatedAlerts,
    SelectTask(String),
    OpenTaskDetail { name: String, scope: RuntimeScope },
    CloseTaskDetail,
    RestartTask { name: String, scope: RuntimeScope },
    StopTask { name: String, scope: RuntimeScope },
    LaunchElevated(String),
    CycleTask(isize),
    SetLogLimit(usize),
    ToggleLogsErrorsOnly,
    ClearLogView,
    CopyVisibleLogs,
    RefreshLogs,
    ValidateConfig,
    RefreshRepoStatus,
    PreviewRepoPull,
    SetBootstrapMode(BootstrapMode),
    PreviewBootstrap { op: BootstrapOperation },
    CheckUpdate,
    OpenUpdateSettings,
    UpdateBanner(UpdateBannerAction),
    SetEnvScope(EnvScope),
    PreviewEnv,
    ScanShims,
    PreviewShims,
}

/// 逻辑像素空间下的单个可点击热区。
#[derive(Debug, Clone, PartialEq)]
pub struct HitTarget {
    pub rect: Rect,
    pub action: HitAction,
}

/// 单个工具栏控件描述（供绘制与无头几何验证共享）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolbarButton {
    pub rect: Rect,
    pub label: String,
    pub active: bool,
    pub danger: bool,
    pub icon: Option<FluentIcon>,
    pub is_toggle: bool,
    pub segment_group: Option<u8>,
    pub action: HitAction,
}

/// 右侧主内容区在 [`unbound_ui::navigation::NavigationShell`] 内的同源几何布局。
#[derive(Debug, Clone, PartialEq)]
pub struct ContentRegionLayout {
    pub header_rect: Option<Rect>,
    pub reload_rect: Option<Rect>,
    pub body_area: Rect,
    pub offline_banner_rect: Option<Rect>,
    pub update_banner_rect: Option<Rect>,
    pub aggregated_alert_rect: Option<Rect>,
    pub feedback_banner_rect: Option<Rect>,
    pub page_body_rect: Rect,
}

/// 将 [`NavPage`] 映射为 [`unbound_ui::navigation::NavigationShell`] 导航项 ID。
#[must_use]
pub const fn nav_page_to_id(page: NavPage) -> u64 {
    match page {
        NavPage::Tasks => NAV_ID_TASKS,
        NavPage::Logs => NAV_ID_LOGS,
        NavPage::Env => NAV_ID_ENV,
        NavPage::Shims => NAV_ID_SHIMS,
        NavPage::Config => NAV_ID_CONFIG,
        NavPage::Bootstrap => NAV_ID_BOOTSTRAP,
        NavPage::System => NAV_ID_SYSTEM,
        NavPage::Settings => NAVIGATION_VIEW_SETTINGS_ID,
    }
}

/// 将导航项 ID 反向映射为 [`NavPage`]（非主导航项返回 `None`）。
#[must_use]
pub const fn id_to_nav_page(id: u64) -> Option<NavPage> {
    match id {
        NAV_ID_TASKS => Some(NavPage::Tasks),
        NAV_ID_LOGS => Some(NavPage::Logs),
        NAV_ID_ENV => Some(NavPage::Env),
        NAV_ID_SHIMS => Some(NavPage::Shims),
        NAV_ID_CONFIG => Some(NavPage::Config),
        NAV_ID_BOOTSTRAP => Some(NavPage::Bootstrap),
        NAV_ID_SYSTEM => Some(NavPage::System),
        NAVIGATION_VIEW_SETTINGS_ID => Some(NavPage::Settings),
        _ => None,
    }
}

/// 返回侧栏页脚三态主题切换项的文本标签。
#[must_use]
pub const fn theme_footer_label(theme: ThemePreference) -> &'static str {
    match theme {
        ThemePreference::Light => "Theme: Light",
        ThemePreference::Dark => "Theme: Dark",
        ThemePreference::System => "Theme: System",
        ThemePreference::HighContrast => "Theme: Contrast",
    }
}

/// 返回侧栏页脚三态主题切换项的矢量图标。
#[must_use]
pub const fn theme_footer_icon(theme: ThemePreference) -> FluentIcon {
    match theme {
        ThemePreference::Light => FluentIcon::Sun,
        ThemePreference::Dark => FluentIcon::Moon,
        ThemePreference::System => FluentIcon::Desktop,
        ThemePreference::HighContrast => FluentIcon::Eye,
    }
}

/// 返回页面主标题（默认英文静态签名，供 `layout.rs` 等无状态调用方兼容）。
#[must_use]
pub const fn page_header_title(page: NavPage) -> &'static str {
    match page {
        NavPage::Tasks => "Tasks Overview",
        NavPage::Logs => "Task Logs",
        NavPage::Env => "Environment Variables",
        NavPage::Shims => "App Shims",
        NavPage::Config => "Config & Plan",
        NavPage::Bootstrap => "OS Bootstrap",
        NavPage::System => "System & Updates",
        NavPage::Settings => settings_page_title(Locale::EnUs),
    }
}

/// 按当前设置语种解析 `PengjEnvStrings` 词典。
#[must_use]
pub(crate) fn strings_for(state: &UiState) -> PengjEnvStrings {
    let locale = Locale::from_tag(&state.settings.builtin().language.locale);
    PengjEnvStrings::for_locale(locale)
}

/// 返回按当前语种本地化的页面主标题。
#[must_use]
pub fn localized_page_header_title(state: &UiState, page: NavPage) -> &'static str {
    let locale = Locale::from_tag(&state.settings.builtin().language.locale);
    let s = PengjEnvStrings::for_locale(locale);
    match page {
        NavPage::Tasks => s.tasks_title,
        NavPage::Logs => s.logs_title,
        NavPage::Env => s.env_title,
        NavPage::Shims => s.shims_title,
        NavPage::Config => s.config_title,
        NavPage::Bootstrap => s.bootstrap_title,
        NavPage::System => s.system_title,
        NavPage::Settings => settings_page_title(locale),
    }
}

/// 在命中热区表中执行从顶层到底层的点命中检测（后压入的按钮优先于底层整行）。
pub fn hit_test(targets: &[HitTarget], x: f32, y: f32) -> Option<HitAction> {
    targets.iter().rev().find_map(|target| {
        if point_in_rect(Vec2::new(x, y), target.rect) {
            Some(target.action.clone())
        } else {
            None
        }
    })
}

pub(crate) fn point_in_rect(point: Vec2, rect: Rect) -> bool {
    point.x >= rect.origin.x
        && point.x <= rect.origin.x + rect.size.x
        && point.y >= rect.origin.y
        && point.y <= rect.origin.y + rect.size.y
}

pub(crate) fn control_state_for(
    rect: Rect,
    cursor_pos: Option<Vec2>,
    selected: bool,
    disabled: bool,
) -> ControlState {
    let phase = if disabled {
        PointerPhase::Idle
    } else if cursor_pos.is_some_and(|p| point_in_rect(p, rect)) {
        PointerPhase::Hovered
    } else {
        PointerPhase::Idle
    };
    ControlState {
        phase,
        focused: false,
        focus_visible: false,
        disabled,
        selected,
    }
}

/// 跨业务页共享的标准信息卡片行描述符。
pub(crate) struct InfoCardRow {
    pub title: String,
    pub description: String,
    pub action_label: String,
    pub icon: FluentIcon,
    pub warning: bool,
}

impl InfoCardRow {
    pub fn card(
        title: impl Into<String>,
        description: impl Into<String>,
        action_label: impl Into<String>,
        icon: FluentIcon,
    ) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            action_label: action_label.into(),
            icon,
            warning: false,
        }
    }

    pub fn warning(title: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            action_label: String::new(),
            icon: FluentIcon::Warning,
            warning: true,
        }
    }
}

/// 绘制带垂直滚动裁剪的标准信息卡片列表（支持 120+ 条目顺滑滚动，避免硬截断）。
pub(crate) fn draw_info_cards(
    rows: &[InfoCardRow],
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(160.0);

    canvas.push_clip(body_rect);
    for (idx, row) in rows.iter().enumerate() {
        let row_h = if row.warning {
            if row.description.is_empty() {
                BANNER_HEIGHT
            } else {
                64.0
            }
        } else {
            INFO_ROW_HEIGHT
        };
        let row_bottom = y + row_h;
        if row_bottom < top {
            y += row_h + ROW_GAP;
            continue;
        }
        if y > bottom {
            break;
        }
        let row_rect = Rect::new(body_rect.origin.x, y, width, row_h);
        let node_id = NODE_INFO_ROW_BASE + idx as u64;

        if row.warning {
            let mut alert = AlertDesc::new(row_rect, Severity::Warning, &row.title);
            if !row.description.is_empty() {
                alert = alert.with_message(&row.description);
            }
            canvas.emit_widget(
                node_id,
                &alert,
                row_rect,
                ControlState::default(),
                &Default::default(),
            );
        } else {
            let card = SettingsCardDesc::new(row_rect, &row.title)
                .with_description(&row.description)
                .with_icon(row.icon)
                .with_action_label(&row.action_label);
            canvas.emit_widget(
                node_id,
                &card,
                row_rect,
                ControlState::default(),
                &SettingsCardState::default(),
            );
        }

        y += row_h + ROW_GAP;
    }
    canvas.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::{
        HitAction, NAV_ID_BOOTSTRAP, NAV_ID_THEME, PengjEnvSettingsView, SETTINGS_MODULE_PENGJ_ENV,
        build_navigation_shell, build_settings_canvas_view, build_settings_registry,
        build_task_detail_rows, compute_content_layout, draw_content,
        draw_with_navigation_and_cursor, nav_page_to_id, theme_footer_icon, theme_footer_label,
    };
    use crate::client::{
        AggregatedStatus, ConfigOverview, DoctorSummary, EnvSyncPreviewView, PlanItemView,
        ScopeConnectionState, ShimsPreviewView, TaskViewItem,
    };
    use crate::layout::DEFAULT_VIEWPORT;
    use crate::state::{NavPage, UiAction, UiState, reduce};
    use pengj_env_core::env_sync::EnvScope;
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use unbound_app::ViewBuilder;
    use unbound_ui::canvas::UiCanvas;
    use unbound_ui::icons::{FluentIcon, IconAtlas};
    use unbound_ui::math::Vec2;
    use unbound_ui::navigation::{NAVIGATION_VIEW_SETTINGS_ID, NavigationViewEvent};
    use unbound_ui::settings::{
        BuiltinSettingsModule, STANDARD_GENERAL_MODULE_ID, SettingsModuleId,
    };
    use unbound_ui::text::TextSystem;
    use unbound_ui::theme::ThemePreference;

    fn sample_state(offline: bool) -> UiState {
        let mut state = UiState::default();
        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(AggregatedStatus {
                agent_connection: if offline {
                    ScopeConnectionState::Offline
                } else {
                    ScopeConnectionState::Online
                },
                service_connection: if offline {
                    ScopeConnectionState::Offline
                } else {
                    ScopeConnectionState::Online
                },
                offline_fallback: offline,
                tasks: vec![TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::Elevated,
                    state: TaskState::Running,
                    pid: Some(4321),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                    command: String::from("example-daemon"),
                    args: vec![String::from("--serve")],
                    cwd: Some(String::from("/opt/example")),
                    env_count: 3,
                    after: vec![String::from("network")],
                    probe_summary: Some(String::from("tcp://127.0.0.1:8080 (2000ms)")),
                    last_exit_code: Some(0),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
                bootstrap_status: None,
                plan_items: vec![PlanItemView {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::Elevated,
                    fingerprint: String::from("abcd1234"),
                    after: vec![String::from("network")],
                    source_label: String::from("config.toml"),
                }],
                doctor: DoctorSummary {
                    version: String::from("0.5.1"),
                    platform: String::from("Linux"),
                    backend: String::from("linux"),
                    supports_system_service: true,
                    supports_user_agent: true,
                    supports_elevated_broker: true,
                    config_dir: String::from("/etc/pengj-env"),
                    state_dir: String::from("/var/pengj-env"),
                    agent_endpoint: String::from("unix:///tmp/agent.sock"),
                    service_endpoint: String::from("unix:///tmp/service.sock"),
                },
                repo_status: crate::client::RepoStatusView::default(),
            })),
        );
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: vec![
                    String::from("[100][stdout] daemon online"),
                    String::from("[101][stderr] error transient retry"),
                ],
            },
        );
        state.env_preview = Some(EnvSyncPreviewView {
            scope: EnvScope::All,
            dry_run: true,
            summary: String::from("Env plan: 1 change(s)"),
            change_count: 1,
            lines: vec![String::from("[ADD][user] DEMO = /tmp/demo")],
            warnings: Vec::new(),
        });
        state.shims_preview = Some(ShimsPreviewView {
            dry_run: true,
            summary: String::from("Shims preview: +1"),
            item_count: 1,
            lines: vec![String::from("[CREATE] DemoApp")],
            warnings: Vec::new(),
        });
        state
    }

    #[test]
    fn navigation_shell_renders_all_eight_pages_with_standard_widgets() {
        let mut text = TextSystem::new();
        for backdrop in [false, true] {
            for offline in [false, true] {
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
                    let mut state = sample_state(offline);
                    state.page = page;
                    let mut shell = build_navigation_shell(&state);
                    let mut icons = IconAtlas::new();
                    let mut canvas = UiCanvas::new(&mut text, &mut icons, 1.0);
                    let targets = draw_with_navigation_and_cursor(
                        &state,
                        &mut shell,
                        DEFAULT_VIEWPORT,
                        backdrop,
                        Some(Vec2::new(360.0, 120.0)),
                        &mut canvas,
                    );
                    assert_eq!(shell.selected_id(), Some(nav_page_to_id(page)));
                    let content_layout = compute_content_layout(&state, shell.layout());
                    if page == NavPage::Settings {
                        assert!(
                            content_layout.header_rect.is_none(),
                            "Settings page hides outer header to avoid duplicate Settings title"
                        );
                        assert!(
                            content_layout.reload_rect.is_none(),
                            "Settings page hides outer Reload button for full-bleed host contract"
                        );
                        assert_eq!(
                            content_layout.page_body_rect,
                            shell.layout().content_rect,
                            "Settings page occupies full-bleed content_rect"
                        );
                        assert!(
                            shell.layout().pane_rect.size.x < 100.0,
                            "Outer NavigationShell collapses to compact icon rail on Settings page"
                        );
                    } else {
                        let header = content_layout.header_rect.expect("header rect");
                        if let Some(banner) = content_layout.offline_banner_rect {
                            assert!(banner.origin.y >= header.origin.y + header.size.y);
                        }
                        assert!(
                            content_layout.page_body_rect.origin.y
                                >= header.origin.y + header.size.y
                        );
                    }
                    if page == NavPage::Tasks {
                        if offline {
                            assert!(targets.iter().any(|t| t.action == HitAction::StartAgent));
                        } else {
                            assert!(targets.iter().any(|t| t.action == HitAction::ReloadAll));
                            assert!(
                                targets
                                    .iter()
                                    .any(|t| matches!(t.action, HitAction::LaunchElevated(_)))
                            );
                        }
                    }
                }
            }
        }
        assert!(
            !text.take_updates().is_empty(),
            "drawing pages must rasterize real text glyphs into atlas updates"
        );
    }

    #[test]
    fn navigation_shell_routes_sidebar_clicks_pane_toggle_and_content_controls() {
        let state = sample_state(false);
        let mut shell = build_navigation_shell(&state);
        let layout = shell.sync_bounds(DEFAULT_VIEWPORT).clone();

        let toggle = layout.pane_toggle_rect.expect("pane toggle rect");
        let toggle_events = shell.on_click(DEFAULT_VIEWPORT, toggle.center());
        assert!(
            toggle_events
                .iter()
                .any(|e| matches!(e, NavigationViewEvent::PaneClosing))
        );
        assert!(!shell.is_pane_open());
        shell.snap_animations();
        let reopen = shell.layout().pane_toggle_rect.expect("compact toggle");
        let _ = shell.on_click(DEFAULT_VIEWPORT, reopen.center());
        shell.snap_animations();
        assert!(shell.is_pane_open());

        let boot_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_BOOTSTRAP))
            .expect("Bootstrap row")
            .rect;
        let events = shell.on_click(DEFAULT_VIEWPORT, boot_row.center());
        assert!(events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAV_ID_BOOTSTRAP),
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_BOOTSTRAP));

        let theme_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_THEME))
            .expect("Theme footer row")
            .rect;
        let theme_events = shell.on_click(DEFAULT_VIEWPORT, theme_row.center());
        assert!(theme_events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::ItemInvoked {
                item_id: NAV_ID_THEME,
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_BOOTSTRAP));
    }

    #[test]
    fn offline_mode_omits_online_control_hit_targets() {
        let state = sample_state(true);
        let targets = draw_content(
            &state,
            DEFAULT_VIEWPORT,
            &mut UiCanvas::new(&mut TextSystem::new(), &mut IconAtlas::new(), 1.0),
        );

        assert!(
            !targets.iter().any(|t| matches!(
                t.action,
                HitAction::ReloadAll | HitAction::RestartTask { .. } | HitAction::StopTask { .. }
            )),
            "offline fallback must not expose Reload/Restart/Stop hit targets"
        );
        assert!(targets.iter().any(|t| t.action == HitAction::StartAgent));
    }

    #[test]
    fn task_detail_rows_include_command_dependencies_probe_and_exit_code() {
        let state = sample_state(false);
        let strings = super::strings_for(&state);
        let rows = build_task_detail_rows(&state.tasks[0], &strings);
        assert!(rows.iter().any(|(_, v)| v.contains("--serve")));
        assert!(rows.iter().any(|(_, v)| v.contains("network")));
        assert!(rows.iter().any(|(_, v)| v.contains("127.0.0.1:8080")));
        assert!(rows.iter().any(|(_, v)| v == "0"));
    }

    #[test]
    fn settings_registry_and_sidebar_entry_expose_all_modules_and_three_state_theme() {
        let registry = build_settings_registry();
        let general_id = SettingsModuleId::Custom(String::from(STANDARD_GENERAL_MODULE_ID));
        assert!(
            registry.find_module(&general_id).is_some(),
            "missing standard desktop composite general module"
        );
        for builtin in [
            BuiltinSettingsModule::Appearance,
            BuiltinSettingsModule::Background,
            BuiltinSettingsModule::Display,
            BuiltinSettingsModule::Language,
            BuiltinSettingsModule::Network,
            BuiltinSettingsModule::PromptsAndBehavior,
            BuiltinSettingsModule::Updates,
        ] {
            assert!(
                registry.has_builtin_module(builtin),
                "missing builtin settings capability {builtin:?}"
            );
        }
        assert!(
            registry
                .find_module(&SettingsModuleId::Custom(String::from(
                    SETTINGS_MODULE_PENGJ_ENV
                )))
                .is_some()
        );

        assert_eq!(theme_footer_label(ThemePreference::Light), "Theme: Light");
        assert_eq!(theme_footer_icon(ThemePreference::Light), FluentIcon::Sun);
        assert_eq!(theme_footer_label(ThemePreference::Dark), "Theme: Dark");
        assert_eq!(theme_footer_icon(ThemePreference::Dark), FluentIcon::Moon);
        assert_eq!(theme_footer_label(ThemePreference::System), "Theme: System");
        assert_eq!(
            theme_footer_icon(ThemePreference::System),
            FluentIcon::Desktop
        );

        let mut state = sample_state(false);
        let mut shell = build_navigation_shell(&state);
        let _ = shell.sync_bounds(DEFAULT_VIEWPORT);
        let settings_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAVIGATION_VIEW_SETTINGS_ID))
            .expect("built-in Settings row must be visible")
            .rect;
        let events = shell.on_click(DEFAULT_VIEWPORT, settings_row.center());
        assert!(events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAVIGATION_VIEW_SETTINGS_ID),
                is_settings_selected: true,
            }
        )));

        state.page = NavPage::Settings;
        let mut settings_view =
            build_settings_canvas_view(crate::state::clone_settings_store(&state.settings));
        settings_view.view_state.active_module =
            SettingsModuleId::Custom(String::from(SETTINGS_MODULE_PENGJ_ENV));

        struct SettingsRenderTestApp {
            state: UiState,
            settings_view: PengjEnvSettingsView,
        }
        impl unbound_app::Application for SettingsRenderTestApp {
            type State = ();
            fn init(&mut self, _ctx: &mut unbound_app::AppContext) -> Self::State {}
            fn reduce(
                &mut self,
                _state: &mut Self::State,
                _event: unbound_app::AppEvent,
                _ctx: &mut unbound_app::AppContext,
            ) -> unbound_app::EventOutcome {
                unbound_app::EventOutcome::default()
            }
            fn view(&mut self, _state: &Self::State, view: &mut ViewBuilder<'_>) {
                self.settings_view
                    .render_declarative(view, DEFAULT_VIEWPORT, &self.state, None);
            }
        }
        let mut harness = unbound_app::KeyboardA11yHarness::new(
            SettingsRenderTestApp {
                state,
                settings_view,
            },
            DEFAULT_VIEWPORT.size.x as u32,
            DEFAULT_VIEWPORT.size.y as u32,
        );
        let _ = harness.settle_frame();
        assert!(!harness.runtime().scene().primitives.is_empty());
    }
}
