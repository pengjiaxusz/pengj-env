//! 桌面客户端交互命中路由与 `unbound-ui` 高层画布绘制器。
//!
//! 本模块使用 `unbound_ui::UiCanvas` 与标准语义 `Token` 绘制含清晰文本的
//! Tasks / Logs / Config 三页视图（配合内置无边框自绘标题栏），并生成与绘制
//! 几何严格一致的 `HitTarget` 热区表。纯 CPU 可测，不依赖 GPU 或显示服务器。

use pengj_env_core::RuntimeScope;
use pengj_env_core::supervisor::TaskState;
use unbound_ui::{Rect, Token, UiCanvas, Vec2};

use crate::state::{FeedbackBanner, NavPage, ThemeMode, UiState};

const SIDEBAR_WIDTH: f32 = 220.0;
const HEADER_HEIGHT: f32 = 52.0;
const BANNER_HEIGHT: f32 = 38.0;
const PADDING: f32 = 16.0;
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

/// 基于内容区矩形计算当前状态下的全部可点击热区（纯 CPU，无文本塑形开销）。
pub fn compute_hit_targets(state: &UiState, content: Rect) -> Vec<HitTarget> {
    let mut targets = Vec::with_capacity(24);
    let base_x = content.origin.x;
    let base_y = content.origin.y;

    // 1. 左侧导航按钮
    for (idx, page) in [NavPage::Tasks, NavPage::Logs, NavPage::Config]
        .iter()
        .enumerate()
    {
        let y = base_y + PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        targets.push(HitTarget {
            rect: Rect::new(
                base_x + PADDING,
                y,
                SIDEBAR_WIDTH - PADDING * 2.0,
                ROW_HEIGHT,
            ),
            action: HitAction::Navigate(*page),
        });
    }

    // 左下角主题切换按钮
    let theme_y = (base_y + content.size.y - PADDING - ROW_HEIGHT)
        .max(base_y + PADDING + 3.0 * (ROW_HEIGHT + ROW_GAP));
    targets.push(HitTarget {
        rect: Rect::new(
            base_x + PADDING,
            theme_y,
            SIDEBAR_WIDTH - PADDING * 2.0,
            ROW_HEIGHT,
        ),
        action: HitAction::ToggleTheme,
    });

    // 2. 右侧页头 Reload 按钮
    let main_x = base_x + SIDEBAR_WIDTH;
    let main_w = (content.size.x - SIDEBAR_WIDTH).max(320.0);
    let mut cursor_y = base_y;
    if state.offline_fallback {
        cursor_y += BANNER_HEIGHT;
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

    // 3. Tasks 列表行与 Restart / Stop 按钮
    if state.page == NavPage::Tasks {
        let body_h = (base_y + content.size.y - cursor_y).max(120.0);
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

/// 使用 `unbound_ui::UiCanvas` 绘制完整桌面内容区（含清晰文本与语义色彩）。
pub fn draw_content(state: &UiState, content: Rect, canvas: &mut UiCanvas<'_>) -> Vec<HitTarget> {
    let base_x = content.origin.x;
    let base_y = content.origin.y;

    // 0. 内容区背景
    canvas.rect(content, 0.0, Token::SURFACE);

    // 1. 左侧导航栏与分隔线
    let sidebar_rect = Rect::new(base_x, base_y, SIDEBAR_WIDTH, content.size.y);
    canvas.rect(sidebar_rect, 0.0, Token::SURFACE_SUNKEN);
    canvas.rect(
        Rect::new(base_x + SIDEBAR_WIDTH - 1.0, base_y, 1.0, content.size.y),
        0.0,
        Token::OUTLINE,
    );

    let nav_items = [
        (NavPage::Tasks, "Tasks"),
        (NavPage::Logs, "Logs"),
        (NavPage::Config, "Config"),
    ];
    for (idx, (page, label)) in nav_items.iter().enumerate() {
        let y = base_y + PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        let item_rect = Rect::new(
            base_x + PADDING,
            y,
            SIDEBAR_WIDTH - PADDING * 2.0,
            ROW_HEIGHT,
        );
        let is_active = state.page == *page;
        canvas.outlined(
            item_rect,
            8.0,
            if is_active {
                Token::SELECTION
            } else {
                Token::SURFACE_RAISED
            },
            if is_active {
                Token::PRIMARY
            } else {
                Token::OUTLINE
            },
            1.0,
        );
        if is_active {
            canvas.rect(
                Rect::new(
                    item_rect.origin.x + 4.0,
                    item_rect.origin.y + 8.0,
                    4.0,
                    24.0,
                ),
                2.0,
                Token::PRIMARY,
            );
        }
        canvas.text_elided(
            Rect::new(
                item_rect.origin.x + 18.0,
                item_rect.origin.y,
                item_rect.size.x - 28.0,
                item_rect.size.y,
            ),
            label,
            14.0,
            if is_active {
                Token::ON_SELECTION
            } else {
                Token::TEXT_PRIMARY
            },
        );
    }

    // 底部主题切换按钮
    let theme_y = (base_y + content.size.y - PADDING - ROW_HEIGHT)
        .max(base_y + PADDING + 3.0 * (ROW_HEIGHT + ROW_GAP));
    let theme_rect = Rect::new(
        base_x + PADDING,
        theme_y,
        SIDEBAR_WIDTH - PADDING * 2.0,
        ROW_HEIGHT,
    );
    canvas.outlined(theme_rect, 8.0, Token::SURFACE_RAISED, Token::OUTLINE, 1.0);
    let theme_label = match state.theme {
        ThemeMode::Dark => "Theme: Dark",
        ThemeMode::Light => "Theme: Light",
    };
    canvas.text_elided(
        Rect::new(
            theme_rect.origin.x + 14.0,
            theme_rect.origin.y,
            theme_rect.size.x - 24.0,
            theme_rect.size.y,
        ),
        theme_label,
        13.0,
        Token::TEXT_PRIMARY,
    );

    // 2. 右侧主区域
    let main_x = base_x + SIDEBAR_WIDTH;
    let main_w = (content.size.x - SIDEBAR_WIDTH).max(320.0);
    let mut cursor_y = base_y;

    if state.offline_fallback {
        let banner_rect = Rect::new(main_x, cursor_y, main_w, BANNER_HEIGHT);
        canvas.rect(banner_rect, 0.0, Token::WARNING_SOFT);
        canvas.text_elided(
            Rect::new(
                main_x + PADDING,
                cursor_y,
                main_w - PADDING * 2.0,
                BANNER_HEIGHT,
            ),
            "OfflineFallback: read-only mode (agent and service stopped)",
            13.0,
            Token::WARNING,
        );
        cursor_y += BANNER_HEIGHT;
    }

    // 顶部页头与 Reload 按钮
    let header_rect = Rect::new(main_x, cursor_y, main_w, HEADER_HEIGHT);
    canvas.rect(header_rect, 0.0, Token::SURFACE);
    canvas.rect(
        Rect::new(main_x, cursor_y + HEADER_HEIGHT - 1.0, main_w, 1.0),
        0.0,
        Token::OUTLINE,
    );

    let page_title = match state.page {
        NavPage::Tasks => "Tasks Overview",
        NavPage::Logs => "Task Logs",
        NavPage::Config => "Config & Bootstrap",
    };
    canvas.text_elided(
        Rect::new(
            main_x + PADDING,
            cursor_y,
            (main_w - 150.0).max(160.0),
            HEADER_HEIGHT,
        ),
        page_title,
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
        canvas.rect(reload_rect, 8.0, Token::PRIMARY);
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

    // 可选反馈信息条
    if let Some(feedback) = &state.feedback {
        let fb_rect = Rect::new(main_x, cursor_y, main_w, 30.0);
        let (bg, fg, msg) = match feedback {
            FeedbackBanner::Info(m) => (Token::PRIMARY_SOFT, Token::PRIMARY, m.as_str()),
            FeedbackBanner::Error(m) => (Token::ERROR_SOFT, Token::ERROR, m.as_str()),
        };
        canvas.rect(fb_rect, 0.0, bg);
        canvas.text_elided(
            Rect::new(main_x + PADDING, cursor_y, main_w - PADDING * 2.0, 30.0),
            msg,
            12.0,
            fg,
        );
        cursor_y += 30.0;
    }

    // 3. 页面主体（带裁剪）
    let body_h = (base_y + content.size.y - cursor_y).max(120.0);
    let body_rect = Rect::new(main_x, cursor_y, main_w, body_h);
    canvas.push_clip(body_rect);

    match state.page {
        NavPage::Tasks => draw_tasks_page(state, body_rect, canvas),
        NavPage::Logs => draw_logs_page(state, body_rect, canvas),
        NavPage::Config => draw_config_page(state, body_rect, canvas),
    }

    canvas.pop_clip();
    compute_hit_targets(state, content)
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
    use unbound_ui::TextSystem;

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
                config_overview: ConfigOverview {
                    config_dir: String::from("/etc/example"),
                    state_dir: String::from("/var/example"),
                    active_profiles: vec![String::from("desktop")],
                    strict_elevated_acl: true,
                    task_order: vec![String::from("example-daemon")],
                    validation_error: None,
                },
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
    fn draw_content_renders_text_and_glyphs_across_all_pages() {
        let mut text = TextSystem::new();
        for offline in [false, true] {
            for page in [NavPage::Tasks, NavPage::Logs, NavPage::Config] {
                let mut state = sample_state(offline);
                state.page = page;
                let mut canvas = UiCanvas::new(&mut text, 1.0);
                let targets = draw_content(&state, DEFAULT_VIEWPORT, &mut canvas);
                assert!(!targets.is_empty());
            }
        }
        assert!(
            !text.take_updates().is_empty(),
            "drawing pages must rasterize real text glyphs into atlas updates"
        );
    }

    #[test]
    fn hit_test_routes_navigation_theme_and_online_controls() {
        let state = sample_state(false);
        let targets = compute_hit_targets(&state, DEFAULT_VIEWPORT);

        assert_eq!(
            hit_test(&targets, 80.0, PADDING + ROW_HEIGHT + ROW_GAP + 10.0),
            Some(HitAction::Navigate(NavPage::Logs))
        );
        assert_eq!(
            hit_test(&targets, 80.0, DEFAULT_VIEWPORT.size.y - PADDING - 10.0),
            Some(HitAction::ToggleTheme)
        );
        assert_eq!(
            hit_test(&targets, DEFAULT_VIEWPORT.size.x - PADDING - 40.0, 20.0),
            Some(HitAction::ReloadAll)
        );

        let row_y = HEADER_HEIGHT + PADDING + 20.0;
        let row_right = DEFAULT_VIEWPORT.size.x - PADDING;
        assert_eq!(
            hit_test(&targets, row_right - 140.0, row_y),
            Some(HitAction::RestartTask {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            })
        );
        assert_eq!(
            hit_test(&targets, row_right - 40.0, row_y),
            Some(HitAction::StopTask {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            })
        );
        assert_eq!(
            hit_test(&targets, SIDEBAR_WIDTH + PADDING + 40.0, row_y),
            Some(HitAction::SelectTask(String::from("example-daemon")))
        );
    }

    #[test]
    fn offline_mode_omits_online_control_hit_targets() {
        let state = sample_state(true);
        let targets = compute_hit_targets(&state, DEFAULT_VIEWPORT);

        assert!(
            !targets.iter().any(|t| matches!(
                t.action,
                HitAction::ReloadAll | HitAction::RestartTask { .. } | HitAction::StopTask { .. }
            )),
            "offline fallback must not expose Reload/Restart/Stop hit targets"
        );
    }
}
