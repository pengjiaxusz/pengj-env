//! 桌面客户端交互命中路由与基于 `NavigationShell` 的云母分层画布绘制器。
//!
//! 本模块使用 `unbound_ui::NavigationShell` 与 `unbound_ui::UiCanvas` 绘制
//! Tasks / Logs / Config & Plan / Bootstrap / System & Updates 五页视图：
//! - 左侧导航栏使用正式 `NavigationView`（支持 `Auto` 响应式展开/折叠与弹簧动效），
//!   使用内置 `FluentIcon` 矢量图标，开启 Mica 云母时保持导航轨透明透出系统材质；
//! - 右侧主内容区直接复用 `NavigationShell` 自带的 Win11 圆角内容卡片与 28px 页头，
//!   避免叠加双层卡片边框或重复绘制标题；
//! - 全程纯 CPU 可测，不依赖 GPU 或显示服务器。

use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use pengj_env_core::supervisor::TaskState;
use pengj_env_core::{PrivilegeLevel, RuntimeScope};
use unbound_ui::{
    FluentIcon, NavigationShell, NavigationViewIcon, NavigationViewItem, NavigationViewLayout,
    NavigationViewMenuItem, NavigationViewPaneDisplayMode, Rect, Token, UiCanvas, Vec2,
};

use crate::client::BootstrapOperation;
use crate::state::{
    ConfirmAction, FeedbackBanner, NavPage, ScopeFilter, StateFilter, ThemeMode, UiState,
};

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
/// 页脚导航项 ID：主题切换。
pub const NAV_ID_THEME: u64 = 100;

/// 离线只读降级横幅展示文案。
pub const OFFLINE_BANNER_TEXT: &str = "Offline read-only mode — Agent and Service are stopped";

const BANNER_HEIGHT: f32 = 36.0;
const BANNER_GAP: f32 = 12.0;
const FEEDBACK_HEIGHT: f32 = 28.0;
const FEEDBACK_GAP: f32 = 10.0;
const RELOAD_WIDTH: f32 = 104.0;
const RELOAD_HEIGHT: f32 = 34.0;
const TOOLBAR_HEIGHT: f32 = 32.0;
const TOOLBAR_GAP: f32 = 12.0;
const ROW_HEIGHT: f32 = 40.0;
const ROW_GAP: f32 = 8.0;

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
    SelectTask(String),
    RestartTask { name: String, scope: RuntimeScope },
    StopTask { name: String, scope: RuntimeScope },
    LaunchElevated(String),
    CycleTask(isize),
    SetLogLimit(usize),
    ToggleLogsErrorsOnly,
    RefreshLogs,
    ValidateConfig,
    SetBootstrapMode(BootstrapMode),
    PreviewBootstrap { op: BootstrapOperation },
    CheckUpdate,
    DryRunSelfUpdate,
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

/// 单个工具栏按钮描述（供绘制与无头几何验证共享）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolbarButton {
    pub rect: Rect,
    pub label: String,
    pub active: bool,
    pub danger: bool,
    pub action: HitAction,
}

/// 右侧主内容区在 [`NavigationShell`] 内的同源几何布局（供绘制、命中检测与无头校验共享）。
#[derive(Debug, Clone, PartialEq)]
pub struct ContentRegionLayout {
    pub header_rect: Option<Rect>,
    pub reload_rect: Option<Rect>,
    pub body_area: Rect,
    pub offline_banner_rect: Option<Rect>,
    pub feedback_banner_rect: Option<Rect>,
    pub page_body_rect: Rect,
}

/// 将 [`NavPage`] 映射为 [`NavigationShell`] 导航项 ID。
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
        _ => None,
    }
}

fn theme_footer_label(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "Theme: Dark",
        ThemeMode::Light => "Theme: Light",
    }
}

const fn theme_footer_icon(theme: ThemeMode) -> FluentIcon {
    match theme {
        ThemeMode::Dark => FluentIcon::Moon,
        ThemeMode::Light => FluentIcon::Sun,
    }
}

/// 返回页面主标题（与 [`NavigationShell`] 顶部 28px 页头保持一致）。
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
    }
}

/// 构造 `pengj-env` 桌面端正式 [`NavigationShell`]（五大 CLI 功能页 + 页脚主题切换）。
#[must_use]
pub fn build_navigation_shell(state: &UiState) -> NavigationShell {
    let menu_items = vec![
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_TASKS, "Tasks").with_icon(FluentIcon::Layers),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_LOGS, "Logs").with_icon(FluentIcon::DetailsView),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_ENV, "Env Sync").with_icon(FluentIcon::Grid),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SHIMS, "App Shims").with_icon(FluentIcon::Play),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_CONFIG, "Config & Plan")
                .with_icon(FluentIcon::Documents),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_BOOTSTRAP, "Bootstrap").with_icon(FluentIcon::Package),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SYSTEM, "System").with_icon(FluentIcon::Settings),
        ),
    ];
    let footer_items = vec![NavigationViewMenuItem::Item(
        NavigationViewItem::new(NAV_ID_THEME, theme_footer_label(state.theme))
            .with_icon(theme_footer_icon(state.theme))
            .selects_on_invoked(false),
    )];

    NavigationShell::new(menu_items)
        .with_pane_display_mode(NavigationViewPaneDisplayMode::Auto)
        .with_settings_visible(false)
        .with_footer_items(footer_items)
        .with_header(page_header_title(state.page))
        .with_selected(nav_page_to_id(state.page))
}

/// 将最新 [`UiState`] 同步至 [`NavigationShell`]（选中项、页头标题、主题标签与图标）。
pub fn sync_navigation_shell(shell: &mut NavigationShell, state: &UiState) {
    let target_id = nav_page_to_id(state.page);
    if shell.selected_id() != Some(target_id) {
        shell.select(target_id);
    }
    shell.desc_mut().header = Some(page_header_title(state.page).to_owned());
    if let Some(NavigationViewMenuItem::Item(theme_item)) =
        shell.desc_mut().footer_menu_items.first_mut()
    {
        let label = theme_footer_label(state.theme);
        if theme_item.content != label {
            theme_item.content = label.to_owned();
        }
        let icon = NavigationViewIcon::Shell(theme_footer_icon(state.theme));
        if theme_item.icon.as_ref() != Some(&icon) {
            theme_item.icon = Some(icon);
        }
    }
}

/// 基于 [`NavigationViewLayout`] 计算右侧内容区的全部语义矩形（页头操作、状态横幅与页面主体）。
#[must_use]
pub fn compute_content_layout(
    state: &UiState,
    nav_layout: &NavigationViewLayout,
) -> ContentRegionLayout {
    let body_area = nav_layout.content_body_rect();
    let header_rect = nav_layout.header_rect;

    let reload_rect = if state.controls_enabled() {
        let right_edge = body_area.origin.x + body_area.size.x;
        let (x, y) = match header_rect {
            Some(header) => (
                (right_edge - RELOAD_WIDTH).max(header.origin.x),
                header.origin.y + (header.size.y - RELOAD_HEIGHT) * 0.5,
            ),
            None => (
                (right_edge - RELOAD_WIDTH).max(body_area.origin.x),
                body_area.origin.y,
            ),
        };
        Some(Rect::new(x, y, RELOAD_WIDTH, RELOAD_HEIGHT))
    } else {
        None
    };

    let mut cursor_y = body_area.origin.y;
    let content_w = body_area.size.x.max(200.0);

    let offline_banner_rect = if state.offline_fallback {
        let rect = Rect::new(body_area.origin.x, cursor_y, content_w, BANNER_HEIGHT);
        cursor_y += BANNER_HEIGHT + BANNER_GAP;
        Some(rect)
    } else {
        None
    };

    let feedback_banner_rect = if state.feedback.is_some() {
        let rect = Rect::new(body_area.origin.x, cursor_y, content_w, FEEDBACK_HEIGHT);
        cursor_y += FEEDBACK_HEIGHT + FEEDBACK_GAP;
        Some(rect)
    } else {
        None
    };

    let body_bottom = body_area.origin.y + body_area.size.y;
    let page_body_h = (body_bottom - cursor_y).max(120.0);
    let page_body_rect = Rect::new(body_area.origin.x, cursor_y, content_w, page_body_h);

    ContentRegionLayout {
        header_rect,
        reload_rect,
        body_area,
        offline_banner_rect,
        feedback_banner_rect,
        page_body_rect,
    }
}

/// 计算当前页面顶部工具栏的同源按钮列表（供绘制、命中与无头校验共享）。
#[must_use]
pub fn compute_page_toolbar_buttons(state: &UiState, body_rect: Rect) -> Vec<ToolbarButton> {
    let mut buttons = Vec::new();
    let y = body_rect.origin.y;
    let right_edge = body_rect.origin.x + body_rect.size.x;
    let mut x = body_rect.origin.x;
    let gap = 6.0;

    let push_left = |buttons: &mut Vec<ToolbarButton>,
                     x: &mut f32,
                     label: &str,
                     w: f32,
                     active: bool,
                     danger: bool,
                     action: HitAction| {
        if *x + w <= right_edge {
            buttons.push(ToolbarButton {
                rect: Rect::new(*x, y, w, TOOLBAR_HEIGHT),
                label: label.to_owned(),
                active,
                danger,
                action,
            });
            *x += w + gap;
        }
    };

    match state.page {
        NavPage::Tasks => {
            push_left(
                &mut buttons,
                &mut x,
                "All",
                46.0,
                state.scope_filter == ScopeFilter::All,
                false,
                HitAction::SetScopeFilter(ScopeFilter::All),
            );
            push_left(
                &mut buttons,
                &mut x,
                "User",
                52.0,
                state.scope_filter == ScopeFilter::User,
                false,
                HitAction::SetScopeFilter(ScopeFilter::User),
            );
            push_left(
                &mut buttons,
                &mut x,
                "System",
                64.0,
                state.scope_filter == ScopeFilter::System,
                false,
                HitAction::SetScopeFilter(ScopeFilter::System),
            );
            x += 8.0;
            push_left(
                &mut buttons,
                &mut x,
                "Any",
                46.0,
                state.state_filter == StateFilter::All,
                false,
                HitAction::SetStateFilter(StateFilter::All),
            );
            push_left(
                &mut buttons,
                &mut x,
                "Run",
                48.0,
                state.state_filter == StateFilter::Running,
                false,
                HitAction::SetStateFilter(StateFilter::Running),
            );
            push_left(
                &mut buttons,
                &mut x,
                "Alert",
                54.0,
                state.state_filter == StateFilter::Attention,
                false,
                HitAction::SetStateFilter(StateFilter::Attention),
            );

            // 右侧常驻进程启停操作（离线可一键拉起 Agent，在线提供二次确认 Shutdown）
            let mut rx = right_edge;
            if state.service_online() {
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownService);
                let w = if confirm { 126.0 } else { 116.0 };
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Svc")
                        } else {
                            String::from("Shutdown Svc")
                        },
                        active: confirm,
                        danger: true,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownService),
                    });
                    rx -= gap;
                }
            }
            if state.agent_online() {
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownAgent);
                let w = if confirm { 132.0 } else { 126.0 };
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Stop")
                        } else {
                            String::from("Shutdown Agent")
                        },
                        active: confirm,
                        danger: true,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
                    });
                }
            } else {
                let w = 104.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Start Agent"),
                        active: true,
                        danger: false,
                        action: HitAction::StartAgent,
                    });
                }
            }
        }
        NavPage::Logs => {
            push_left(
                &mut buttons,
                &mut x,
                "Prev",
                54.0,
                false,
                false,
                HitAction::CycleTask(-1),
            );
            push_left(
                &mut buttons,
                &mut x,
                "Next",
                54.0,
                false,
                false,
                HitAction::CycleTask(1),
            );
            x += 8.0;
            push_left(
                &mut buttons,
                &mut x,
                "50",
                44.0,
                state.log_limit == 50,
                false,
                HitAction::SetLogLimit(50),
            );
            push_left(
                &mut buttons,
                &mut x,
                "100",
                50.0,
                state.log_limit == 100,
                false,
                HitAction::SetLogLimit(100),
            );
            push_left(
                &mut buttons,
                &mut x,
                "500",
                50.0,
                state.log_limit == 500,
                false,
                HitAction::SetLogLimit(500),
            );
            x += 8.0;
            push_left(
                &mut buttons,
                &mut x,
                if state.logs_errors_only {
                    "Errors Only"
                } else {
                    "All Lines"
                },
                92.0,
                state.logs_errors_only,
                false,
                HitAction::ToggleLogsErrorsOnly,
            );
            let w = 88.0;
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: String::from("Refresh"),
                    active: true,
                    danger: false,
                    action: HitAction::RefreshLogs,
                });
            }
        }
        NavPage::Env => {
            push_left(
                &mut buttons,
                &mut x,
                "All",
                46.0,
                state.env_scope == EnvScope::All,
                false,
                HitAction::SetEnvScope(EnvScope::All),
            );
            push_left(
                &mut buttons,
                &mut x,
                "User",
                54.0,
                state.env_scope == EnvScope::User,
                false,
                HitAction::SetEnvScope(EnvScope::User),
            );
            push_left(
                &mut buttons,
                &mut x,
                "System",
                68.0,
                state.env_scope == EnvScope::System,
                false,
                HitAction::SetEnvScope(EnvScope::System),
            );
            x += 8.0;
            push_left(
                &mut buttons,
                &mut x,
                "Preview Plan",
                108.0,
                false,
                false,
                HitAction::PreviewEnv,
            );
            let sync_action = ConfirmAction::SyncEnv {
                scope: state.env_scope,
            };
            let confirm = state.pending_confirm == Some(sync_action);
            let w = if confirm { 132.0 } else { 96.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from("Confirm Env Sync")
                    } else {
                        String::from("Sync Env")
                    },
                    active: true,
                    danger: confirm,
                    action: HitAction::RequestConfirm(sync_action),
                });
            }
        }
        NavPage::Shims => {
            push_left(
                &mut buttons,
                &mut x,
                "Scan Apps",
                96.0,
                false,
                false,
                HitAction::ScanShims,
            );
            push_left(
                &mut buttons,
                &mut x,
                "Preview Sync",
                108.0,
                false,
                false,
                HitAction::PreviewShims,
            );
            let confirm = state.pending_confirm == Some(ConfirmAction::SyncShims);
            let w = if confirm { 132.0 } else { 104.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from("Confirm Shims")
                    } else {
                        String::from("Sync Shims")
                    },
                    active: true,
                    danger: confirm,
                    action: HitAction::RequestConfirm(ConfirmAction::SyncShims),
                });
            }
        }
        NavPage::Config => {
            push_left(
                &mut buttons,
                &mut x,
                "Validate Config",
                128.0,
                true,
                false,
                HitAction::ValidateConfig,
            );
        }
        NavPage::Bootstrap => {
            push_left(
                &mut buttons,
                &mut x,
                "User",
                48.0,
                state.bootstrap_mode == BootstrapMode::User,
                false,
                HitAction::SetBootstrapMode(BootstrapMode::User),
            );
            push_left(
                &mut buttons,
                &mut x,
                "System",
                62.0,
                state.bootstrap_mode == BootstrapMode::System,
                false,
                HitAction::SetBootstrapMode(BootstrapMode::System),
            );
            push_left(
                &mut buttons,
                &mut x,
                "Both",
                48.0,
                state.bootstrap_mode == BootstrapMode::Both,
                false,
                HitAction::SetBootstrapMode(BootstrapMode::Both),
            );
            x += 6.0;
            push_left(
                &mut buttons,
                &mut x,
                "Preview",
                68.0,
                false,
                false,
                HitAction::PreviewBootstrap {
                    op: BootstrapOperation::Install,
                },
            );

            let install_action = ConfirmAction::InstallBootstrap {
                mode: state.bootstrap_mode,
            };
            let uninstall_action = ConfirmAction::UninstallBootstrap {
                mode: state.bootstrap_mode,
            };
            let start_action = ConfirmAction::StartBootstrap {
                mode: state.bootstrap_mode,
            };
            let stop_action = ConfirmAction::StopBootstrap {
                mode: state.bootstrap_mode,
            };
            let install_confirm = state.pending_confirm == Some(install_action);
            let uninstall_confirm = state.pending_confirm == Some(uninstall_action);
            let start_confirm = state.pending_confirm == Some(start_action);
            let stop_confirm = state.pending_confirm == Some(stop_action);

            let mut rx = right_edge;
            let stop_w = if stop_confirm { 98.0 } else { 56.0 };
            if rx - stop_w >= x + 6.0 {
                rx -= stop_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, stop_w, TOOLBAR_HEIGHT),
                    label: if stop_confirm {
                        String::from("Confirm Stop")
                    } else {
                        String::from("Stop")
                    },
                    active: stop_confirm,
                    danger: true,
                    action: HitAction::RequestConfirm(stop_action),
                });
                rx -= gap;
            }
            let start_w = if start_confirm { 102.0 } else { 58.0 };
            if rx - start_w >= x + 6.0 {
                rx -= start_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, start_w, TOOLBAR_HEIGHT),
                    label: if start_confirm {
                        String::from("Confirm Start")
                    } else {
                        String::from("Start")
                    },
                    active: true,
                    danger: false,
                    action: HitAction::RequestConfirm(start_action),
                });
                rx -= gap;
            }
            let un_w = if uninstall_confirm { 112.0 } else { 78.0 };
            if rx - un_w >= x + 6.0 {
                rx -= un_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, un_w, TOOLBAR_HEIGHT),
                    label: if uninstall_confirm {
                        String::from("Confirm Remove")
                    } else {
                        String::from("Uninstall")
                    },
                    active: uninstall_confirm,
                    danger: true,
                    action: HitAction::RequestConfirm(uninstall_action),
                });
                rx -= gap;
            }
            let in_w = if install_confirm { 112.0 } else { 66.0 };
            if rx - in_w >= x + 6.0 {
                rx -= in_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, in_w, TOOLBAR_HEIGHT),
                    label: if install_confirm {
                        String::from("Confirm Install")
                    } else {
                        String::from("Install")
                    },
                    active: install_confirm,
                    danger: false,
                    action: HitAction::RequestConfirm(install_action),
                });
            }
        }
        NavPage::System => {
            push_left(
                &mut buttons,
                &mut x,
                "Check Update",
                112.0,
                true,
                false,
                HitAction::CheckUpdate,
            );
            push_left(
                &mut buttons,
                &mut x,
                "Dry-Run Update",
                124.0,
                false,
                false,
                HitAction::DryRunSelfUpdate,
            );
            let confirm = state.pending_confirm == Some(ConfirmAction::SelfUpdate);
            push_left(
                &mut buttons,
                &mut x,
                if confirm {
                    "Confirm Update"
                } else {
                    "Self Update"
                },
                if confirm { 124.0 } else { 104.0 },
                confirm,
                true,
                HitAction::RequestConfirm(ConfirmAction::SelfUpdate),
            );
        }
    }

    buttons
}

/// 返回扣除页面顶部工具栏后的实际内容列表区域。
#[must_use]
pub fn page_content_below_toolbar(body_rect: Rect) -> Rect {
    let offset = TOOLBAR_HEIGHT + TOOLBAR_GAP;
    Rect::new(
        body_rect.origin.x,
        body_rect.origin.y + offset,
        body_rect.size.x,
        (body_rect.size.y - offset).max(80.0),
    )
}

/// 在命中热区表中执行从顶层到底层的点命中检测（后压入的按钮优先于底层整行）。
pub fn hit_test(targets: &[HitTarget], x: f32, y: f32) -> Option<HitAction> {
    targets.iter().rev().find_map(|target| {
        let r = target.rect;
        if x >= r.origin.x
            && x <= r.origin.x + r.size.x
            && y >= r.origin.y
            && y <= r.origin.y + r.size.y
        {
            Some(target.action.clone())
        } else {
            None
        }
    })
}

/// 基于同源 [`ContentRegionLayout`] 计算右侧内容区交互热区（不含由 [`NavigationShell`] 托管的侧栏热区）。
#[must_use]
pub fn compute_content_hit_targets(
    state: &UiState,
    content_layout: &ContentRegionLayout,
) -> Vec<HitTarget> {
    let mut targets = Vec::with_capacity(28);

    if let Some(reload_rect) = content_layout.reload_rect {
        targets.push(HitTarget {
            rect: reload_rect,
            action: HitAction::ReloadAll,
        });
    }

    for btn in compute_page_toolbar_buttons(state, content_layout.page_body_rect) {
        targets.push(HitTarget {
            rect: btn.rect,
            action: btn.action,
        });
    }

    if state.page == NavPage::Tasks {
        let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
        for (idx, task) in state.visible_tasks().iter().enumerate() {
            let row_y = list_rect.origin.y + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
            let row_rect = Rect::new(
                list_rect.origin.x,
                row_y,
                list_rect.size.x.max(240.0),
                ROW_HEIGHT,
            );
            if row_rect.origin.y + row_rect.size.y > list_rect.origin.y + list_rect.size.y {
                break;
            }
            targets.push(HitTarget {
                rect: row_rect,
                action: HitAction::SelectTask(task.name.clone()),
            });
            if state.controls_enabled() {
                let show_elevated =
                    task.privilege == PrivilegeLevel::Elevated && state.service_online();
                if show_elevated {
                    let elev_rect = Rect::new(
                        row_rect.origin.x + row_rect.size.x - 270.0,
                        row_rect.origin.y + 6.0,
                        86.0,
                        28.0,
                    );
                    targets.push(HitTarget {
                        rect: elev_rect,
                        action: HitAction::LaunchElevated(task.name.clone()),
                    });
                }
                let restart_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 176.0,
                    row_rect.origin.y + 6.0,
                    80.0,
                    28.0,
                );
                targets.push(HitTarget {
                    rect: restart_rect,
                    action: HitAction::RestartTask {
                        name: task.name.clone(),
                        scope: task.scope,
                    },
                });
                let stop_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 88.0,
                    row_rect.origin.y + 6.0,
                    76.0,
                    28.0,
                );
                targets.push(HitTarget {
                    rect: stop_rect,
                    action: HitAction::StopTask {
                        name: task.name.clone(),
                        scope: task.scope,
                    },
                });
            }
        }
    }

    targets
}

/// 使用 [`NavigationShell`] 与云母分层容器绘制完整桌面内容区，并返回右侧内容热区。
pub fn draw_with_navigation(
    state: &UiState,
    shell: &mut NavigationShell,
    content: Rect,
    backdrop_active: bool,
    canvas: &mut UiCanvas<'_>,
) -> Vec<HitTarget> {
    if !backdrop_active {
        canvas.rect(content, 0.0, Token::SURFACE);
    }

    sync_navigation_shell(shell, state);
    let nav_layout = shell.draw(content, canvas);
    let content_layout = compute_content_layout(state, &nav_layout);

    // 页头下方 1px 分隔线（完全复用 NavigationShell 原生圆角卡片与 28px 主标题）。
    canvas.rect(
        Rect::new(
            content_layout.body_area.origin.x,
            (content_layout.body_area.origin.y - 6.0).max(nav_layout.content_rect.origin.y),
            content_layout.body_area.size.x.max(120.0),
            1.0,
        ),
        0.0,
        Token::OUTLINE,
    );

    if let Some(reload_rect) = content_layout.reload_rect {
        canvas.rect(reload_rect, 6.0, Token::PRIMARY);
        canvas.text_elided(
            Rect::new(
                reload_rect.origin.x + 14.0,
                reload_rect.origin.y,
                (reload_rect.size.x - 28.0).max(40.0),
                reload_rect.size.y,
            ),
            "Reload",
            13.0,
            Token::ON_PRIMARY,
        );
    }

    if let Some(banner_rect) = content_layout.offline_banner_rect {
        canvas.outlined(banner_rect, 6.0, Token::WARNING_SOFT, Token::WARNING, 1.0);
        canvas.rect(
            Rect::new(
                banner_rect.origin.x + 12.0,
                banner_rect.origin.y + (banner_rect.size.y - 8.0) * 0.5,
                8.0,
                8.0,
            ),
            4.0,
            Token::WARNING,
        );
        canvas.text_elided(
            Rect::new(
                banner_rect.origin.x + 28.0,
                banner_rect.origin.y,
                (banner_rect.size.x - 40.0).max(120.0),
                banner_rect.size.y,
            ),
            OFFLINE_BANNER_TEXT,
            12.5,
            Token::WARNING,
        );
    }

    if let (Some(fb_rect), Some(feedback)) = (content_layout.feedback_banner_rect, &state.feedback)
    {
        let (bg, fg, msg) = match feedback {
            FeedbackBanner::Info(m) => (Token::PRIMARY_SOFT, Token::PRIMARY, m.as_str()),
            FeedbackBanner::Error(m) => (Token::ERROR_SOFT, Token::ERROR, m.as_str()),
        };
        canvas.rect(fb_rect, 6.0, bg);
        canvas.text_elided(
            Rect::new(
                fb_rect.origin.x + 12.0,
                fb_rect.origin.y,
                (fb_rect.size.x - 24.0).max(80.0),
                fb_rect.size.y,
            ),
            msg,
            12.0,
            fg,
        );
    }

    let body_rect = content_layout.page_body_rect;
    canvas.push_clip(body_rect);

    draw_toolbar_buttons(&compute_page_toolbar_buttons(state, body_rect), canvas);
    let list_rect = page_content_below_toolbar(body_rect);

    match state.page {
        NavPage::Tasks => draw_tasks_page(state, list_rect, canvas),
        NavPage::Logs => draw_logs_page(state, list_rect, canvas),
        NavPage::Env => draw_env_page(state, list_rect, canvas),
        NavPage::Shims => draw_shims_page(state, list_rect, canvas),
        NavPage::Config => draw_config_page(state, list_rect, canvas),
        NavPage::Bootstrap => draw_bootstrap_page(state, list_rect, canvas),
        NavPage::System => draw_system_page(state, list_rect, canvas),
    }

    canvas.pop_clip();
    compute_content_hit_targets(state, &content_layout)
}

/// 兼容旧无状态绘制接口（内部创建临时 `NavigationShell` 并按非云母底色渲染）。
pub fn draw_content(state: &UiState, content: Rect, canvas: &mut UiCanvas<'_>) -> Vec<HitTarget> {
    let mut shell = build_navigation_shell(state);
    draw_with_navigation(state, &mut shell, content, false, canvas)
}

fn draw_toolbar_buttons(buttons: &[ToolbarButton], canvas: &mut UiCanvas<'_>) {
    for btn in buttons {
        let (bg, border, fg) = if btn.danger {
            if btn.active {
                (Token::ERROR, Token::ERROR, Token::ON_ERROR)
            } else {
                (Token::ERROR_SOFT, Token::ERROR, Token::ERROR)
            }
        } else if btn.active {
            (Token::PRIMARY, Token::PRIMARY, Token::ON_PRIMARY)
        } else {
            (Token::SURFACE_RAISED, Token::OUTLINE, Token::TEXT_PRIMARY)
        };
        canvas.outlined(btn.rect, 6.0, bg, border, 1.0);
        canvas.text_elided(
            Rect::new(
                btn.rect.origin.x + 8.0,
                btn.rect.origin.y,
                (btn.rect.size.x - 16.0).max(20.0),
                btn.rect.size.y,
            ),
            &btn.label,
            12.0,
            fg,
        );
    }
}

fn draw_tasks_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_rect = Rect::new(
            body_rect.origin.x,
            body_rect.origin.y,
            body_rect.size.x.max(200.0),
            ROW_HEIGHT,
        );
        canvas.outlined(empty_rect, 8.0, Token::SURFACE_RAISED, Token::OUTLINE, 1.0);
        canvas.text_elided(
            Rect::new(
                empty_rect.origin.x + 14.0,
                empty_rect.origin.y,
                (empty_rect.size.x - 28.0).max(120.0),
                empty_rect.size.y,
            ),
            "No managed tasks match current filters",
            13.0,
            Token::TEXT_SECONDARY,
        );
        return;
    }

    for (idx, task) in visible.iter().enumerate() {
        let row_y = body_rect.origin.y + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        let row_rect = Rect::new(
            body_rect.origin.x,
            row_y,
            body_rect.size.x.max(240.0),
            ROW_HEIGHT,
        );
        if row_rect.origin.y + row_rect.size.y > body_rect.origin.y + body_rect.size.y {
            break;
        }

        let is_selected = state.selected_task.as_deref() == Some(task.name.as_str());
        canvas.outlined(
            row_rect,
            8.0,
            if is_selected {
                Token::SELECTION
            } else {
                Token::SURFACE_RAISED
            },
            if is_selected {
                Token::PRIMARY
            } else {
                Token::OUTLINE
            },
            1.0,
        );

        let status_token = match task.state {
            TaskState::Running | TaskState::AlreadyRunning | TaskState::Succeeded => Token::SUCCESS,
            TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed => Token::WARNING,
            TaskState::Pending | TaskState::Stopped => Token::TEXT_DISABLED,
        };
        canvas.rect(
            Rect::new(
                row_rect.origin.x + 12.0,
                row_rect.origin.y + 14.0,
                12.0,
                12.0,
            ),
            6.0,
            status_token,
        );

        let show_elevated = state.controls_enabled()
            && task.privilege == PrivilegeLevel::Elevated
            && state.service_online();
        let action_space = if show_elevated {
            284.0
        } else if state.controls_enabled() {
            190.0
        } else {
            24.0
        };
        let pid_str = task
            .pid
            .map_or_else(|| String::from("-"), |p| p.to_string());
        let label = format!(
            "{}  |  {:?}  |  {:?}  |  {:?}  |  {:?}  |  pid={}  |  restarts={}  |  {}",
            task.name,
            task.state,
            task.kind,
            task.scope,
            task.privilege,
            pid_str,
            task.restart_count,
            task.source_label
        );
        canvas.text_elided(
            Rect::new(
                row_rect.origin.x + 34.0,
                row_rect.origin.y,
                (row_rect.size.x - action_space - 34.0).max(80.0),
                row_rect.size.y,
            ),
            &label,
            12.5,
            if is_selected {
                Token::ON_SELECTION
            } else {
                Token::TEXT_PRIMARY
            },
        );

        if state.controls_enabled() {
            if show_elevated {
                let elev_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 270.0,
                    row_rect.origin.y + 6.0,
                    86.0,
                    28.0,
                );
                canvas.outlined(elev_rect, 6.0, Token::WARNING_SOFT, Token::WARNING, 1.0);
                canvas.text_elided(
                    Rect::new(
                        elev_rect.origin.x + 8.0,
                        elev_rect.origin.y,
                        elev_rect.size.x - 16.0,
                        elev_rect.size.y,
                    ),
                    "Elevated",
                    12.0,
                    Token::WARNING,
                );
            }

            let restart_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 176.0,
                row_rect.origin.y + 6.0,
                80.0,
                28.0,
            );
            canvas.rect(restart_rect, 6.0, Token::PRIMARY);
            canvas.text_elided(
                Rect::new(
                    restart_rect.origin.x + 8.0,
                    restart_rect.origin.y,
                    restart_rect.size.x - 16.0,
                    restart_rect.size.y,
                ),
                "Restart",
                12.0,
                Token::ON_PRIMARY,
            );

            let stop_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 88.0,
                row_rect.origin.y + 6.0,
                76.0,
                28.0,
            );
            canvas.rect(stop_rect, 6.0, Token::ERROR);
            canvas.text_elided(
                Rect::new(
                    stop_rect.origin.x + 8.0,
                    stop_rect.origin.y,
                    stop_rect.size.x - 16.0,
                    stop_rect.size.y,
                ),
                "Stop",
                12.0,
                Token::ON_ERROR,
            );
        }
    }
}

fn draw_logs_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let panel_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(160.0),
        body_rect.size.y.max(80.0),
    );
    canvas.outlined(panel_rect, 8.0, Token::SURFACE_RAISED, Token::OUTLINE, 1.0);

    let lines = state.filtered_logs();
    let selected = state.selected_task.as_deref().unwrap_or("<none>");
    canvas.text_elided(
        Rect::new(
            panel_rect.origin.x + 16.0,
            panel_rect.origin.y + 10.0,
            (panel_rect.size.x - 32.0).max(120.0),
            24.0,
        ),
        &format!(
            "Logs for {selected} ({} / limit {})",
            lines.len(),
            state.log_limit
        ),
        14.0,
        Token::TEXT_PRIMARY,
    );

    if lines.is_empty() {
        canvas.text(
            Vec2::new(panel_rect.origin.x + 16.0, panel_rect.origin.y + 44.0),
            "No log lines available for selected task.",
            13.0,
            Token::TEXT_SECONDARY,
        );
        return;
    }

    for (idx, line) in lines.iter().enumerate() {
        let y = panel_rect.origin.y + 42.0 + (idx as f32) * 22.0;
        if y + 20.0 > panel_rect.origin.y + panel_rect.size.y - 10.0 {
            break;
        }
        let lower = line.to_ascii_lowercase();
        let is_err = lower.contains("err") || lower.contains("warn") || lower.contains("fail");
        canvas.text_elided(
            Rect::new(
                panel_rect.origin.x + 16.0,
                y,
                (panel_rect.size.x - 32.0).max(120.0),
                20.0,
            ),
            line,
            12.0,
            if is_err {
                Token::WARNING
            } else {
                Token::TEXT_SECONDARY
            },
        );
    }
}

fn draw_config_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<(String, bool)> = vec![
        (
            format!(
                "Validation: {}",
                state
                    .config_overview
                    .validation_error
                    .as_deref()
                    .or(state.validation_summary.as_deref())
                    .unwrap_or("OK (read-only declarative config)")
            ),
            state.config_overview.validation_error.is_some(),
        ),
        (
            format!("Config Dir: {}", state.config_overview.config_dir),
            false,
        ),
        (
            format!("State Dir: {}", state.config_overview.state_dir),
            false,
        ),
        (
            format!(
                "Profiles: {}  |  Strict Elevated ACL: {}",
                if state.config_overview.active_profiles.is_empty() {
                    String::from("<default>")
                } else {
                    state.config_overview.active_profiles.join(", ")
                },
                state.config_overview.strict_elevated_acl
            ),
            false,
        ),
    ];

    if state.plan_items.is_empty() {
        rows.push((String::from("Startup Plan: <empty>"), false));
    } else {
        for (i, item) in state.plan_items.iter().enumerate() {
            rows.push((
                format!(
                    "Plan #{}: {}  |  {:?}  |  {:?}  |  {:?}  |  fp={}",
                    i + 1,
                    item.name,
                    item.kind,
                    item.scope,
                    item.privilege,
                    item.fingerprint
                ),
                false,
            ));
        }
    }

    draw_info_rows(&rows, body_rect, canvas);
}

fn draw_bootstrap_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mode_label = match state.bootstrap_mode {
        BootstrapMode::User => "User (scheduled task / user unit)",
        BootstrapMode::System => "System (Windows Service / system unit)",
        BootstrapMode::Both => "Both (User + System)",
    };
    let mut rows: Vec<(String, bool)> = vec![(
        format!("Selected Mode: {mode_label}  |  Install registers only; click Start to run"),
        false,
    )];

    if let Some(st) = &state.bootstrap_status {
        let user_state = match (st.user.installed, st.user.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        let sys_state = match (st.system.installed, st.system.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        rows.push((
            format!("User Mode ({}): {user_state}", st.user.unit_name),
            !st.user.installed,
        ));
        rows.push((
            format!("System Mode ({}): {sys_state}", st.system.unit_name),
            !st.system.installed,
        ));
    }

    if let Some(preview) = &state.bootstrap_preview {
        for line in &preview.lines {
            rows.push((line.clone(), false));
        }
    } else if state.bootstrap_steps.is_empty() {
        rows.push((
            String::from(
                "Click Preview to inspect actions, Install to register, and Start to launch.",
            ),
            false,
        ));
    } else {
        for (i, step) in state.bootstrap_steps.iter().enumerate() {
            rows.push((
                format!("Step #{}: {} — {}", i + 1, step.name, step.detail),
                false,
            ));
        }
    }

    draw_info_rows(&rows, body_rect, canvas);
}

fn draw_system_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let doc = &state.doctor;
    let mut rows: Vec<(String, bool)> = vec![
        (
            format!(
                "Version: pengj-env {}  |  Platform: {}  |  Backend: {}",
                doc.version, doc.platform, doc.backend
            ),
            false,
        ),
        (
            format!(
                "Capabilities: user_agent={}  |  system_service={}  |  elevated_broker={}",
                doc.supports_user_agent, doc.supports_system_service, doc.supports_elevated_broker
            ),
            false,
        ),
        (
            format!(
                "Agent IPC ({:?}): {}",
                state.agent_connection, doc.agent_endpoint
            ),
            false,
        ),
        (
            format!(
                "Service IPC ({:?}): {}",
                state.service_connection, doc.service_endpoint
            ),
            false,
        ),
    ];

    if let Some(update) = &state.update_status {
        let status = if update.update_available {
            format!(
                "Update Available: {} -> {} ({})",
                update.current, update.latest, update.release_url
            )
        } else {
            format!("Up to date: {} (latest {})", update.current, update.latest)
        };
        rows.push((status, update.update_available));
    }
    if let Some(preview) = &state.update_preview {
        rows.push((format!("Update Result: {preview}"), false));
    }

    draw_info_rows(&rows, body_rect, canvas);
}

fn draw_env_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<(String, bool)> = Vec::new();
    match &state.env_preview {
        Some(preview) => {
            rows.push((preview.summary.clone(), false));
            if preview.lines.is_empty() {
                rows.push((
                    String::from("Environment variables and PATH are already in sync."),
                    false,
                ));
            } else {
                for line in &preview.lines {
                    rows.push((line.clone(), false));
                }
            }
            for warn in &preview.warnings {
                rows.push((format!("warning: {warn}"), true));
            }
        }
        None => {
            rows.push((
                format!(
                    "Scope: {:?} — click Preview Plan to inspect [env] changes or Sync Env to apply.",
                    state.env_scope
                ),
                false,
            ));
        }
    }
    draw_info_rows(&rows, body_rect, canvas);
}

fn draw_shims_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<(String, bool)> = Vec::new();
    match &state.shims_preview {
        Some(preview) => {
            rows.push((preview.summary.clone(), false));
            if preview.lines.is_empty() {
                rows.push((
                    String::from("No portable apps discovered. Declare `[shims] roots = [...]` in config.toml."),
                    false,
                ));
            } else {
                for line in &preview.lines {
                    rows.push((line.clone(), false));
                }
            }
            for warn in &preview.warnings {
                rows.push((format!("warning: {warn}"), true));
            }
        }
        None => {
            rows.push((
                String::from("Click Scan Apps for PE-aware discovery scores or Preview Sync for incremental diff."),
                false,
            ));
        }
    }
    draw_info_rows(&rows, body_rect, canvas);
}

fn draw_info_rows(rows: &[(String, bool)], body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    for (idx, (text, highlight)) in rows.iter().enumerate() {
        let y = body_rect.origin.y + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        if y + ROW_HEIGHT > body_rect.origin.y + body_rect.size.y {
            break;
        }
        let row_rect = Rect::new(
            body_rect.origin.x,
            y,
            body_rect.size.x.max(160.0),
            ROW_HEIGHT,
        );
        let (bg, border, fg) = if *highlight {
            (Token::WARNING_SOFT, Token::WARNING, Token::WARNING)
        } else {
            (Token::SURFACE_RAISED, Token::OUTLINE, Token::TEXT_PRIMARY)
        };
        canvas.outlined(row_rect, 8.0, bg, border, 1.0);
        canvas.text_elided(
            Rect::new(
                row_rect.origin.x + 14.0,
                row_rect.origin.y,
                (row_rect.size.x - 28.0).max(120.0),
                row_rect.size.y,
            ),
            text,
            13.0,
            fg,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{
        AggregatedStatus, ConfigOverview, DoctorSummary, PlanItemView, ScopeConnectionState,
        TaskViewItem,
    };
    use crate::layout::DEFAULT_VIEWPORT;
    use crate::state::{UiAction, reduce};
    use pengj_env_core::{PrivilegeLevel, TaskKind};
    use unbound_ui::{IconAtlas, NavigationViewEvent, TextSystem};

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
        state
    }

    #[test]
    fn navigation_shell_renders_all_five_pages_with_mica_layering() {
        let mut text = TextSystem::new();
        for backdrop in [false, true] {
            for offline in [false, true] {
                for page in [
                    NavPage::Tasks,
                    NavPage::Logs,
                    NavPage::Config,
                    NavPage::Bootstrap,
                    NavPage::System,
                ] {
                    let mut state = sample_state(offline);
                    state.page = page;
                    let mut shell = build_navigation_shell(&state);
                    let mut icons = IconAtlas::new();
                    let mut canvas = UiCanvas::new(&mut text, &mut icons, 1.0);
                    let targets = draw_with_navigation(
                        &state,
                        &mut shell,
                        DEFAULT_VIEWPORT,
                        backdrop,
                        &mut canvas,
                    );
                    assert_eq!(shell.selected_id(), Some(nav_page_to_id(page)));
                    let content_layout = compute_content_layout(&state, shell.layout());
                    let header = content_layout.header_rect.expect("header rect");
                    if let Some(banner) = content_layout.offline_banner_rect {
                        assert!(banner.origin.y >= header.origin.y + header.size.y);
                    }
                    assert!(
                        content_layout.page_body_rect.origin.y >= header.origin.y + header.size.y
                    );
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

        // 点击汉堡折叠按钮应可正常收起并再次展开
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

        // 点击 Bootstrap 导航项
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

        // 点击底部主题切换项：仅触发 ItemInvoked，不抢占导航选中态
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
}
