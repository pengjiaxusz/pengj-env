//! 桌面客户端交互命中路由与基于 `NavigationShell` 的云母分层画布绘制器。
//!
//! 本模块使用 `unbound_ui::NavigationShell` 与 `unbound_ui::UiCanvas` 绘制
//! Tasks / Logs / Config 三页视图：
//! - 左侧导航栏使用正式 `NavigationView`（支持 `Auto` 响应式展开/折叠与悬停态），
//!   使用内置 `ShellIcon` 矢量图标，开启 Mica 云母时保持导航轨透明透出系统材质；
//! - 右侧主内容区直接复用 `NavigationShell` 自带的 Win11 圆角内容卡片与 28px 页头，
//!   避免叠加双层卡片边框或重复绘制标题；
//! - 全程纯 CPU 可测，不依赖 GPU 或显示服务器。

use pengj_env_core::RuntimeScope;
use pengj_env_core::supervisor::TaskState;
use unbound_ui::{
    NavigationShell, NavigationViewIcon, NavigationViewItem, NavigationViewLayout,
    NavigationViewMenuItem, NavigationViewPaneDisplayMode, Rect, ShellIcon, Token, UiCanvas, Vec2,
};

use crate::state::{FeedbackBanner, NavPage, ThemeMode, UiState};

/// 导航项 ID：Tasks。
pub const NAV_ID_TASKS: u64 = 1;
/// 导航项 ID：Logs。
pub const NAV_ID_LOGS: u64 = 2;
/// 导航项 ID：Config。
pub const NAV_ID_CONFIG: u64 = 3;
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
const ROW_HEIGHT: f32 = 40.0;
const ROW_GAP: f32 = 8.0;

/// 用户点击内容区某热区后触发的高层交互意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    Navigate(NavPage),
    ToggleTheme,
    ReloadAll,
    SelectTask(String),
    RestartTask { name: String, scope: RuntimeScope },
    StopTask { name: String, scope: RuntimeScope },
}

/// 逻辑像素空间下的单个可点击热区。
#[derive(Debug, Clone, PartialEq)]
pub struct HitTarget {
    pub rect: Rect,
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
        NavPage::Config => NAV_ID_CONFIG,
    }
}

/// 将导航项 ID 反向映射为 [`NavPage`]（非主导航项返回 `None`）。
#[must_use]
pub const fn id_to_nav_page(id: u64) -> Option<NavPage> {
    match id {
        NAV_ID_TASKS => Some(NavPage::Tasks),
        NAV_ID_LOGS => Some(NavPage::Logs),
        NAV_ID_CONFIG => Some(NavPage::Config),
        _ => None,
    }
}

fn theme_footer_label(theme: ThemeMode) -> &'static str {
    match theme {
        ThemeMode::Dark => "Theme: Dark",
        ThemeMode::Light => "Theme: Light",
    }
}

const fn theme_footer_icon(theme: ThemeMode) -> ShellIcon {
    match theme {
        ThemeMode::Dark => ShellIcon::Moon,
        ThemeMode::Light => ShellIcon::Sun,
    }
}

/// 返回页面主标题（与 [`NavigationShell`] 顶部 28px 页头保持一致）。
#[must_use]
pub const fn page_header_title(page: NavPage) -> &'static str {
    match page {
        NavPage::Tasks => "Tasks Overview",
        NavPage::Logs => "Task Logs",
        NavPage::Config => "Config & Bootstrap",
    }
}

/// 构造 `pengj-env` 桌面端正式 [`NavigationShell`]（`Tasks` / `Logs` / `Config` + 页脚主题切换）。
#[must_use]
pub fn build_navigation_shell(state: &UiState) -> NavigationShell {
    let menu_items = vec![
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_TASKS, "Tasks").with_icon(ShellIcon::Layers),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_LOGS, "Logs").with_icon(ShellIcon::DetailsView),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_CONFIG, "Config").with_icon(ShellIcon::Settings),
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
    let mut targets = Vec::with_capacity(20);

    if let Some(reload_rect) = content_layout.reload_rect {
        targets.push(HitTarget {
            rect: reload_rect,
            action: HitAction::ReloadAll,
        });
    }

    if state.page == NavPage::Tasks {
        let body_rect = content_layout.page_body_rect;
        for (idx, task) in state.visible_tasks().iter().enumerate() {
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
            targets.push(HitTarget {
                rect: row_rect,
                action: HitAction::SelectTask(task.name.clone()),
            });
            if state.controls_enabled() {
                let restart_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 184.0,
                    row_rect.origin.y + 6.0,
                    84.0,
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
                    row_rect.origin.x + row_rect.size.x - 92.0,
                    row_rect.origin.y + 6.0,
                    80.0,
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

    match state.page {
        NavPage::Tasks => draw_tasks_page(state, body_rect, canvas),
        NavPage::Logs => draw_logs_page(state, body_rect, canvas),
        NavPage::Config => draw_config_page(state, body_rect, canvas),
    }

    canvas.pop_clip();
    compute_content_hit_targets(state, &content_layout)
}

/// 兼容旧无状态绘制接口（内部创建临时 `NavigationShell` 并按非云母底色渲染）。
pub fn draw_content(state: &UiState, content: Rect, canvas: &mut UiCanvas<'_>) -> Vec<HitTarget> {
    let mut shell = build_navigation_shell(state);
    draw_with_navigation(state, &mut shell, content, false, canvas)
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
            "No managed tasks found in current configuration",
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

        let action_space = if state.controls_enabled() {
            204.0
        } else {
            24.0
        };
        let label = format!(
            "{}  |  {:?}  |  {:?}  |  restarts={}",
            task.name, task.state, task.scope, task.restart_count
        );
        canvas.text_elided(
            Rect::new(
                row_rect.origin.x + 34.0,
                row_rect.origin.y,
                (row_rect.size.x - action_space - 34.0).max(80.0),
                row_rect.size.y,
            ),
            &label,
            13.0,
            if is_selected {
                Token::ON_SELECTION
            } else {
                Token::TEXT_PRIMARY
            },
        );

        if state.controls_enabled() {
            let restart_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 184.0,
                row_rect.origin.y + 6.0,
                84.0,
                28.0,
            );
            canvas.rect(restart_rect, 6.0, Token::PRIMARY);
            canvas.text_elided(
                Rect::new(
                    restart_rect.origin.x + 10.0,
                    restart_rect.origin.y,
                    restart_rect.size.x - 20.0,
                    restart_rect.size.y,
                ),
                "Restart",
                12.0,
                Token::ON_PRIMARY,
            );

            let stop_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 92.0,
                row_rect.origin.y + 6.0,
                80.0,
                28.0,
            );
            canvas.rect(stop_rect, 6.0, Token::ERROR);
            canvas.text_elided(
                Rect::new(
                    stop_rect.origin.x + 10.0,
                    stop_rect.origin.y,
                    stop_rect.size.x - 20.0,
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
        &format!("Logs for {selected} ({} lines)", lines.len()),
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
        let is_err = line.to_ascii_lowercase().contains("err");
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
    let rows = [
        format!("Config Dir: {}", state.config_overview.config_dir),
        format!("State Dir: {}", state.config_overview.state_dir),
        format!(
            "Active Profiles: {}",
            if state.config_overview.active_profiles.is_empty() {
                String::from("<default>")
            } else {
                state.config_overview.active_profiles.join(", ")
            }
        ),
        format!(
            "Strict Elevated ACL: {}",
            state.config_overview.strict_elevated_acl
        ),
        format!("Bootstrap Steps: {}", state.bootstrap_step_count),
    ];

    for (idx, text) in rows.iter().enumerate() {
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
        canvas.outlined(row_rect, 8.0, Token::SURFACE_RAISED, Token::OUTLINE, 1.0);
        canvas.text_elided(
            Rect::new(
                row_rect.origin.x + 14.0,
                row_rect.origin.y,
                (row_rect.size.x - 28.0).max(120.0),
                row_rect.size.y,
            ),
            text,
            13.0,
            Token::TEXT_PRIMARY,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{AggregatedStatus, ConfigOverview, ScopeConnectionState, TaskViewItem};
    use crate::layout::DEFAULT_VIEWPORT;
    use crate::state::{UiAction, reduce};
    use pengj_env_core::{PrivilegeLevel, TaskKind};
    use unbound_ui::{NavigationViewEvent, TextSystem};

    fn sample_state(offline: bool) -> UiState {
        let mut state = UiState::default();
        reduce(
            &mut state,
            UiAction::ApplyStatus(AggregatedStatus {
                agent_connection: if offline {
                    ScopeConnectionState::Offline
                } else {
                    ScopeConnectionState::Online
                },
                service_connection: ScopeConnectionState::Offline,
                offline_fallback: offline,
                tasks: vec![TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::User,
                    state: TaskState::Running,
                    pid: Some(4321),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
            }),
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
    fn navigation_shell_renders_all_pages_with_mica_layering() {
        let mut text = TextSystem::new();
        for backdrop in [false, true] {
            for offline in [false, true] {
                for page in [NavPage::Tasks, NavPage::Logs, NavPage::Config] {
                    let mut state = sample_state(offline);
                    state.page = page;
                    let mut shell = build_navigation_shell(&state);
                    let mut canvas = UiCanvas::new(&mut text, 1.0);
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
                        assert!(
                            banner.origin.y >= header.origin.y + header.size.y,
                            "offline banner must sit strictly below NavigationShell header"
                        );
                    }
                    assert!(
                        content_layout.page_body_rect.origin.y >= header.origin.y + header.size.y,
                        "page body must sit strictly below NavigationShell header"
                    );
                    if offline {
                        assert!(!targets.iter().any(|t| matches!(
                            t.action,
                            HitAction::ReloadAll
                                | HitAction::RestartTask { .. }
                                | HitAction::StopTask { .. }
                        )));
                    } else {
                        assert!(targets.iter().any(|t| t.action == HitAction::ReloadAll));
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
    fn navigation_shell_routes_sidebar_clicks_and_content_controls() {
        let state = sample_state(false);
        let mut shell = build_navigation_shell(&state);
        let layout = shell.sync_bounds(DEFAULT_VIEWPORT).clone();

        // 点击 Logs 导航项
        let logs_row = layout
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_LOGS))
            .expect("Logs row");
        let events = shell.on_click(DEFAULT_VIEWPORT, logs_row.rect.center());
        assert!(events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAV_ID_LOGS),
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_LOGS));

        // 点击底部主题切换项：仅触发 ItemInvoked，不抢占导航选中态
        let theme_row = layout
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_THEME))
            .expect("Theme footer row");
        let theme_events = shell.on_click(DEFAULT_VIEWPORT, theme_row.rect.center());
        assert!(theme_events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::ItemInvoked {
                item_id: NAV_ID_THEME,
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_LOGS));

        // 内容区 Reload / Restart / Stop / SelectTask 命中路由
        let mut text = TextSystem::new();
        let mut canvas = UiCanvas::new(&mut text, 1.0);
        let targets = draw_with_navigation(&state, &mut shell, DEFAULT_VIEWPORT, true, &mut canvas);
        assert!(targets.iter().any(|t| t.action == HitAction::ReloadAll));
        assert!(
            targets
                .iter()
                .any(|t| matches!(t.action, HitAction::RestartTask { .. }))
        );
        assert!(
            targets
                .iter()
                .any(|t| matches!(t.action, HitAction::StopTask { .. }))
        );
    }

    #[test]
    fn offline_mode_omits_online_control_hit_targets() {
        let state = sample_state(true);
        let targets = draw_content(
            &state,
            DEFAULT_VIEWPORT,
            &mut UiCanvas::new(&mut TextSystem::new(), 1.0),
        );

        assert!(
            !targets.iter().any(|t| matches!(
                t.action,
                HitAction::ReloadAll | HitAction::RestartTask { .. } | HitAction::StopTask { .. }
            )),
            "offline fallback must not expose Reload/Restart/Stop hit targets"
        );
    }
}
