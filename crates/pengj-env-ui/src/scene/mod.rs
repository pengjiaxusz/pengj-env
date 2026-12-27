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
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::{Rect, Vec2};
pub use unbound_ui::navigation::NAVIGATION_VIEW_SETTINGS_ID;
use unbound_ui::settings::{Locale, settings_page_title};
use unbound_ui::theme::ThemePreference;
use unbound_ui::widgets::settings_card::{SETTINGS_CARD_COMPACT_HEIGHT, SETTINGS_CARD_MIN_HEIGHT};
use unbound_ui::widgets::{ControlState, PointerPhase, UpdateBannerAction};

use crate::client::BootstrapOperation;
use crate::i18n::PengjEnvStrings;
use crate::state::{
    ConfirmAction, NavPage, ScopeFilter, ShimsActionFilter, ShimsViewTab, StateFilter, UiState,
};

pub use modals::{
    NODE_ALERTS_MODAL, NODE_ALERTS_MODAL_CLOSE, NODE_ALERTS_MODAL_SCRIM, NODE_CONFIRM_CANCEL,
    NODE_CONFIRM_DIALOG, NODE_CONFIRM_OK, NODE_DETAIL_DRAWER, NODE_DETAIL_DRAWER_CLOSE,
    NODE_DETAIL_DRAWER_SCRIM, NODE_REPO_BIND_BRANCH_INPUT, NODE_REPO_BIND_MODAL,
    NODE_REPO_BIND_MODAL_CANCEL, NODE_REPO_BIND_MODAL_SUBMIT, NODE_REPO_BIND_TARGET_INPUT,
    NODE_REPO_PUSH_MODAL, NODE_REPO_PUSH_MODAL_CANCEL, NODE_REPO_PUSH_MODAL_PREVIEW,
    NODE_REPO_PUSH_MODAL_SUBMIT, NODE_YAML_MODAL, NODE_YAML_MODAL_CANCEL, NODE_YAML_MODAL_CONVERT,
    NODE_YAML_MODAL_COPY, build_confirm_alert_dialog, draw_aggregated_alerts_declarative,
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
    sync_navigation_shell_for_width,
};
pub use tasks::{
    build_task_detail_rows, build_task_detail_rows_at, build_task_row_description,
    draw_task_detail_drawer_declarative, format_cooldown_remaining, format_health_status,
};

pub const NAV_ID_TASKS: u64 = 1;
pub const NAV_ID_LOGS: u64 = 2;
pub const NAV_ID_CONFIG: u64 = 3;
pub const NAV_ID_BOOTSTRAP: u64 = 4;
pub const NAV_ID_SYSTEM: u64 = 5;
pub const NAV_ID_ENV: u64 = 6;
pub const NAV_ID_SHIMS: u64 = 7;
pub const NAV_ID_THEME: u64 = 100;
pub const SETTINGS_MODULE_PENGJ_ENV: &str = "pengj-env";

pub const OFFLINE_BANNER_TEXT: &str = "Offline read-only mode — Agent and Service are stopped";

pub const BANNER_HEIGHT: f32 = 44.0;
pub(crate) const BANNER_GAP: f32 = 12.0;
pub const FEEDBACK_HEIGHT: f32 = 44.0;
pub(crate) const FEEDBACK_GAP: f32 = 10.0;
pub(crate) const RELOAD_WIDTH: f32 = 104.0;
pub(crate) const RELOAD_HEIGHT: f32 = 32.0;
pub const TOOLBAR_HEIGHT: f32 = 32.0;
pub const TOOLBAR_GAP: f32 = 12.0;
pub const TASK_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
pub const INFO_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
pub const COMPACT_ROW_HEIGHT: f32 = SETTINGS_CARD_COMPACT_HEIGHT;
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
pub(crate) const NODE_LOG_TASK_SELECT: u64 = 5_003;
pub(crate) const NODE_INFO_ROW_BASE: u64 = 6_000;

pub(crate) const SETTINGS_VIEW_HOST_KEY: u64 = 0x5E77_9E01;
pub(crate) const SETTINGS_VIEW_ROOT_KEY: u64 = 0x5E77_9E02;
pub(crate) const SETTINGS_CUSTOM_CARD_KEY_BASE: u64 = 0x5E77_9E10;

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
    ToggleLogTaskSelect,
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
    SetBootstrapPreviewOp(BootstrapOperation),
    PreviewBootstrap { op: BootstrapOperation },
    CheckUpdate,
    OpenUpdateSettings,
    UpdateBanner(UpdateBannerAction),
    SetEnvScope(EnvScope),
    PreviewEnv,
    ToggleEnvExpanded(String),
    ScanShims,
    PreviewShims,
    SetShimsViewTab(ShimsViewTab),
    SetShimsActionFilter(ShimsActionFilter),
    ToggleShimsExpanded(String),
    OpenLegacyYamlModal,
    OpenRepoBindModal,
    OpenRepoPushModal,
    CopyText { text: String, feedback: String },
    OpenDirectory(String),
    CopyDiagnostics,
    ClearLogQuery,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HitTarget {
    pub rect: Rect,
    pub action: HitAction,
}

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

#[must_use]
pub const fn theme_footer_label(theme: ThemePreference) -> &'static str {
    match theme {
        ThemePreference::Light => "Theme: Light",
        ThemePreference::Dark => "Theme: Dark",
        ThemePreference::System => "Theme: System",
        ThemePreference::HighContrast => "Theme: Contrast",
    }
}

#[must_use]
pub const fn theme_footer_icon(theme: ThemePreference) -> FluentIcon {
    match theme {
        ThemePreference::Light => FluentIcon::Sun,
        ThemePreference::Dark => FluentIcon::Moon,
        ThemePreference::System => FluentIcon::Desktop,
        ThemePreference::HighContrast => FluentIcon::Eye,
    }
}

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

#[must_use]
pub(crate) fn strings_for(state: &UiState) -> PengjEnvStrings {
    let locale = Locale::from_tag(&state.settings.builtin().language.locale);
    PengjEnvStrings::for_locale(locale)
}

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
                    adopted: false,
                    health_status: pengj_env_core::supervisor::HealthStatus::Healthy,
                    consecutive_health_failures: 0,
                    last_failure_reason: None,
                    cooldown_until_ms: None,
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

    #[test]
    fn task_observability_descriptions_detail_rows_and_alerts_project_cleanly() {
        use super::{
            Locale, build_task_detail_rows_at, build_task_row_description,
            format_cooldown_remaining,
        };
        use pengj_env_core::supervisor::HealthStatus;

        let s = crate::i18n::PengjEnvStrings::for_locale(Locale::EnUs);
        let now_ms = 1_700_000_000_000;

        assert_eq!(format_cooldown_remaining(None, now_ms, &s), None);
        assert_eq!(
            format_cooldown_remaining(Some(now_ms), now_ms, &s).as_deref(),
            Some("Ready to retry")
        );
        assert_eq!(
            format_cooldown_remaining(Some(now_ms + 45_000), now_ms, &s).as_deref(),
            Some("Retry in 45s")
        );
        assert_eq!(
            format_cooldown_remaining(Some(now_ms + 125_000), now_ms, &s).as_deref(),
            Some("Retry in 2m 5s")
        );

        let task = TaskViewItem {
            name: String::from("api-gateway"),
            kind: TaskKind::Daemon,
            scope: RuntimeScope::User,
            privilege: PrivilegeLevel::User,
            state: TaskState::CircuitOpen,
            pid: Some(7788),
            restart_count: 3,
            consecutive_failures: 3,
            source_label: String::from("services.toml"),
            command: String::from("api-gateway"),
            args: vec![String::from("--serve")],
            cwd: Some(String::from("/srv/api")),
            env_count: 4,
            after: vec![String::from("db")],
            probe_summary: Some(String::from("tcp://127.0.0.1:8081 (1000ms)")),
            last_exit_code: Some(1),
            adopted: true,
            health_status: HealthStatus::Unhealthy,
            consecutive_health_failures: 3,
            last_failure_reason: Some(String::from("health probe timed out")),
            cooldown_until_ms: Some(now_ms + 90_000),
        };

        let desc = build_task_row_description(&task, true, now_ms, &s);
        assert!(desc.contains("Adopted"), "desc missing adopted: {desc}");
        assert!(
            desc.contains("Unhealthy (3)"),
            "desc missing unhealthy count: {desc}"
        );
        assert!(
            desc.contains("Retry in 1m 30s"),
            "desc missing cooldown: {desc}"
        );
        assert!(
            desc.contains("health probe timed out"),
            "desc missing failure reason: {desc}"
        );

        let rows = build_task_detail_rows_at(&task, now_ms, &s);
        assert!(
            rows.iter()
                .any(|(k, v)| *k == s.drawer_adoption_status && v == s.badge_adopted)
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == s.drawer_health_status && v == s.health_unhealthy)
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == s.drawer_health_failures && v == "3")
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == s.drawer_failure_reason && v == "health probe timed out")
        );
        assert!(
            rows.iter()
                .any(|(k, v)| *k == s.drawer_cooldown && v == "Retry in 1m 30s")
        );

        let mut state = sample_state(false);
        state.tasks.push(task);
        let alerts = crate::scene::modals::collect_aggregated_alerts(&state);
        assert!(
            alerts
                .iter()
                .any(|a| a.contains("api-gateway") && a.contains("health probe timed out")),
            "expected alert with failure reason, got: {alerts:?}"
        );
    }
}
