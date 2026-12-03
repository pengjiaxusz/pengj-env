//! 桌面客户端交互命中路由与基于 `NavigationShell` 的云母分层画布绘制器。
//!
//! 本模块使用 `unbound_ui::NavigationShell` 与 `unbound_ui::UiCanvas` 绘制
//! Tasks / Logs / Config 三页视图：
//! - 左侧导航栏使用正式 `NavigationView`（支持 `Auto` 响应式展开/折叠与悬停态），
//!   开启 Mica 云母时保持导航轨透明透出系统材质；
//! - 右侧主内容区铺设 `8px` 圆角容器卡片，离线只读横幅采用圆角信息条样式；
//! - 全程纯 CPU 可测，不依赖 GPU 或显示服务器。

use pengj_env_core::RuntimeScope;
use pengj_env_core::supervisor::TaskState;
use unbound_ui::{
    NavigationShell, NavigationViewItem, NavigationViewMenuItem, NavigationViewPaneDisplayMode,
    Rect, Token, UiCanvas, Vec2,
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

const HEADER_HEIGHT: f32 = 52.0;
const BANNER_HEIGHT: f32 = 40.0;
const PADDING: f32 = 16.0;
const CARD_MARGIN: f32 = 12.0;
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

fn page_header_title(page: NavPage) -> &'static str {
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
            NavigationViewItem::new(NAV_ID_TASKS, "Tasks").with_glyph("T"),
        ),
        NavigationViewMenuItem::Item(NavigationViewItem::new(NAV_ID_LOGS, "Logs").with_glyph("L")),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_CONFIG, "Config").with_glyph("C"),
        ),
    ];
    let footer_items = vec![NavigationViewMenuItem::Item(
        NavigationViewItem::new(NAV_ID_THEME, theme_footer_label(state.theme)).with_glyph("M"),
    )];

    NavigationShell::new(menu_items)
        .with_pane_display_mode(NavigationViewPaneDisplayMode::Auto)
        .with_settings_visible(false)
        .with_footer_items(footer_items)
        .with_header(page_header_title(state.page))
        .with_selected(nav_page_to_id(state.page))
}

/// 将最新 [`UiState`] 同步至 [`NavigationShell`]（选中项、页头标题与主题标签）。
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

/// 基于右侧内容区外壳矩形计算交互热区（不含由 [`NavigationShell`] 托管的侧栏热区）。
pub fn compute_content_hit_targets(state: &UiState, content_panel: Rect) -> Vec<HitTarget> {
    let mut targets = Vec::with_capacity(20);
    let main_x = content_panel.origin.x;
    let main_w = content_panel.size.x.max(280.0);
    let mut cursor_y = content_panel.origin.y;

    if state.offline_fallback {
        cursor_y += BANNER_HEIGHT + 8.0;
    }

    if state.controls_enabled() {
        targets.push(HitTarget {
            rect: Rect::new(
                main_x + main_w - PADDING - 104.0,
                cursor_y + 8.0,
                104.0,
                36.0,
            ),
            action: HitAction::ReloadAll,
        });
    }
    cursor_y += HEADER_HEIGHT;

    if state.feedback.is_some() {
        cursor_y += 30.0;
    }

    if state.page == NavPage::Tasks {
        let body_h = (content_panel.origin.y + content_panel.size.y - cursor_y).max(120.0);
        let body_rect = Rect::new(main_x, cursor_y, main_w, body_h);
        for (idx, task) in state.visible_tasks().iter().enumerate() {
            let row_y = body_rect.origin.y + PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
            let row_rect = Rect::new(
                body_rect.origin.x + PADDING,
                row_y,
                (body_rect.size.x - PADDING * 2.0).max(240.0),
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

    let panel_rect = Rect::new(
        nav_layout.content_rect.origin.x + CARD_MARGIN * 0.5,
        nav_layout.content_rect.origin.y + CARD_MARGIN * 0.5,
        (nav_layout.content_rect.size.x - CARD_MARGIN * 1.5).max(300.0),
        (nav_layout.content_rect.size.y - CARD_MARGIN * 1.5).max(200.0),
    );
    canvas.outlined(panel_rect, 8.0, Token::CARD_BG, Token::OUTLINE, 1.0);

    let main_x = panel_rect.origin.x;
    let main_w = panel_rect.size.x;
    let mut cursor_y = panel_rect.origin.y;

    if state.offline_fallback {
        let banner_rect = Rect::new(
            main_x + PADDING,
            cursor_y + 8.0,
            (main_w - PADDING * 2.0).max(200.0),
            BANNER_HEIGHT - 6.0,
        );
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
            "OfflineFallback: read-only mode (agent and service stopped)",
            12.5,
            Token::WARNING,
        );
        cursor_y += BANNER_HEIGHT + 8.0;
    }

    // 顶部页头与 Reload 按钮
    canvas.rect(
        Rect::new(
            main_x + PADDING,
            cursor_y + HEADER_HEIGHT - 1.0,
            (main_w - PADDING * 2.0).max(120.0),
            1.0,
        ),
        0.0,
        Token::OUTLINE,
    );

    canvas.text_elided(
        Rect::new(
            main_x + PADDING,
            cursor_y,
            (main_w - 150.0).max(160.0),
            HEADER_HEIGHT,
        ),
        page_header_title(state.page),
        17.0,
        Token::TEXT_PRIMARY,
    );

    if state.controls_enabled() {
        let reload_rect = Rect::new(
            main_x + main_w - PADDING - 104.0,
            cursor_y + 8.0,
            104.0,
            36.0,
        );
        canvas.rect(reload_rect, 6.0, Token::PRIMARY);
        canvas.text_elided(
            Rect::new(
                reload_rect.origin.x + 14.0,
                reload_rect.origin.y,
                reload_rect.size.x - 28.0,
                reload_rect.size.y,
            ),
            "Reload",
            13.0,
            Token::ON_PRIMARY,
        );
    }
    cursor_y += HEADER_HEIGHT;

    if let Some(feedback) = &state.feedback {
        let fb_rect = Rect::new(
            main_x + PADDING,
            cursor_y + 4.0,
            (main_w - PADDING * 2.0).max(120.0),
            24.0,
        );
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
        cursor_y += 30.0;
    }

    let body_h = (panel_rect.origin.y + panel_rect.size.y - cursor_y).max(120.0);
    let body_rect = Rect::new(main_x, cursor_y, main_w, body_h);
    canvas.push_clip(body_rect);

    match state.page {
        NavPage::Tasks => draw_tasks_page(state, body_rect, canvas),
        NavPage::Logs => draw_logs_page(state, body_rect, canvas),
        NavPage::Config => draw_config_page(state, body_rect, canvas),
    }

    canvas.pop_clip();
    compute_content_hit_targets(state, panel_rect)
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
            body_rect.origin.x + PADDING,
            body_rect.origin.y + PADDING,
            (body_rect.size.x - PADDING * 2.0).max(200.0),
            ROW_HEIGHT,
        );
        canvas.outlined(empty_rect, 8.0, Token::SURFACE_RAISED, Token::OUTLINE, 1.0);
        canvas.text_elided(
            Rect::new(
                empty_rect.origin.x + 14.0,
                empty_rect.origin.y,
                empty_rect.size.x - 28.0,
                empty_rect.size.y,
            ),
            "No managed tasks found in current configuration",
            13.0,
            Token::TEXT_SECONDARY,
        );
        return;
    }

    for (idx, task) in visible.iter().enumerate() {
        let row_y = body_rect.origin.y + PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        let row_rect = Rect::new(
            body_rect.origin.x + PADDING,
            row_y,
            (body_rect.size.x - PADDING * 2.0).max(240.0),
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
        body_rect.origin.x + PADDING,
        body_rect.origin.y + PADDING,
        (body_rect.size.x - PADDING * 2.0).max(160.0),
        (body_rect.size.y - PADDING * 2.0).max(80.0),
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
        let y = body_rect.origin.y + PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        if y + ROW_HEIGHT > body_rect.origin.y + body_rect.size.y {
            break;
        }
        let row_rect = Rect::new(
            body_rect.origin.x + PADDING,
            y,
            (body_rect.size.x - PADDING * 2.0).max(160.0),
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

        // 点击底部主题切换项
        let theme_row = layout
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_THEME))
            .expect("Theme footer row");
        let theme_events = shell.on_click(DEFAULT_VIEWPORT, theme_row.rect.center());
        assert!(theme_events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAV_ID_THEME),
                ..
            }
        )));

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
