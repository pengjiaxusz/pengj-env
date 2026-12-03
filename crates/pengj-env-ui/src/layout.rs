//! 基于 `unbound-ui` 的三页视图布局树构建与无头几何验证（工单 #12）。
//!
//! 本模块使用 `unbound-math`、`unbound-theme` 与 `unbound-headless` 构建
//! Tasks / Logs / Config 三页视图帧，可在无 GPU 与无显示服务器的 CI 环境中
//! 毫秒级完成防重叠、防裁剪、交互目标最小尺寸与对比度几何断言。

use unbound_headless::{Frame, FrameBuilder, Harness, NodeKind, Report};
use unbound_math::{Rect, Vec2};
use unbound_theme::{Palette, ThemeKind, Token};

use crate::state::{NavPage, ThemeMode, UiState};

/// 桌面窗口默认逻辑视口尺寸。
pub const DEFAULT_VIEWPORT: Rect = Rect::new(0.0, 0.0, 1120.0, 720.0);

const SIDEBAR_WIDTH: f32 = 220.0;
const HEADER_HEIGHT: f32 = 52.0;
const BANNER_HEIGHT: f32 = 38.0;
const PADDING: f32 = 16.0;
const ROW_HEIGHT: f32 = 40.0;
const ROW_GAP: f32 = 8.0;

/// 应用侧语义颜色表（映射到 `unbound-theme` 调色板）。
#[derive(Debug, Clone, Copy)]
pub struct ResolvedColors {
    pub kind: ThemeKind,
    pub surface_bg: [u8; 3],
    pub sidebar_bg: [u8; 3],
    pub card_bg: [u8; 3],
    pub text_primary: [u8; 3],
    pub text_secondary: [u8; 3],
    pub banner_bg: [u8; 3],
    pub banner_fg: [u8; 3],
}

/// 根据明暗主题构建 `unbound-theme::Palette` 并解析用于几何对比度检查的 sRGB 配色。
pub fn resolve_theme_colors(mode: ThemeMode) -> (Palette, ResolvedColors) {
    match mode {
        ThemeMode::Dark => {
            let colors = ResolvedColors {
                kind: ThemeKind::Dark,
                surface_bg: [24, 24, 28],
                sidebar_bg: [32, 32, 38],
                card_bg: [40, 42, 48],
                text_primary: [242, 244, 248],
                text_secondary: [188, 194, 206],
                banner_bg: [120, 62, 16],
                banner_fg: [255, 248, 235],
            };
            let palette = Palette::from_srgb8(
                ThemeKind::Dark,
                &[
                    (Token::new(1), [24, 24, 28, 255]),
                    (Token::new(2), [32, 32, 38, 255]),
                    (Token::new(3), [40, 42, 48, 255]),
                    (Token::new(4), [242, 244, 248, 255]),
                ],
            );
            (palette, colors)
        }
        ThemeMode::Light => {
            let colors = ResolvedColors {
                kind: ThemeKind::Light,
                surface_bg: [246, 247, 250],
                sidebar_bg: [236, 238, 244],
                card_bg: [255, 255, 255],
                text_primary: [20, 24, 32],
                text_secondary: [68, 76, 90],
                banner_bg: [255, 236, 196],
                banner_fg: [72, 40, 4],
            };
            let palette = Palette::from_srgb8(
                ThemeKind::Light,
                &[
                    (Token::new(1), [246, 247, 250, 255]),
                    (Token::new(2), [236, 238, 244, 255]),
                    (Token::new(3), [255, 255, 255, 255]),
                    (Token::new(4), [20, 24, 32, 255]),
                ],
            );
            (palette, colors)
        }
    }
}

/// 根据当前 `UiState` 与逻辑视口构建标准 `unbound-headless::Frame`。
pub fn build_frame(state: &UiState, viewport: Rect) -> Frame {
    let (_palette, colors) = resolve_theme_colors(state.theme);
    let mut b = FrameBuilder::new(viewport);

    b.open(NodeKind::Container, viewport, "Root");

    // 1. 左侧导航栏（NavigationView 风格）
    let sidebar_rect = Rect::new(0.0, 0.0, SIDEBAR_WIDTH, viewport.size.y);
    b.open(NodeKind::Container, sidebar_rect, "Sidebar");

    let nav_items = [
        (NavPage::Tasks, "Nav Tasks"),
        (NavPage::Logs, "Nav Logs"),
        (NavPage::Config, "Nav Config"),
    ];
    for (idx, (page, label)) in nav_items.iter().enumerate() {
        let y = PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        let item_rect = Rect::new(PADDING, y, SIDEBAR_WIDTH - PADDING * 2.0, ROW_HEIGHT);
        let item_label = if state.page == *page {
            format!("{label} [Active]")
        } else {
            (*label).to_string()
        };
        b.open(
            NodeKind::Interactive {
                min_size: NodeKind::DEFAULT_MIN_SIZE,
                occluded: false,
            },
            item_rect,
            &item_label,
        );
        let text_rect = inset_rect(item_rect, 10.0, 10.0);
        b.open(
            NodeKind::Text {
                ink: text_rect,
                ellipsis: false,
            },
            text_rect,
            &item_label,
        );
        b.set_text_colors(colors.text_primary, colors.sidebar_bg);
        b.close();
        b.close();
    }

    // 底部主题切换按钮
    let theme_btn_rect = Rect::new(
        PADDING,
        (viewport.size.y - PADDING - ROW_HEIGHT).max(PADDING + 3.0 * (ROW_HEIGHT + ROW_GAP)),
        SIDEBAR_WIDTH - PADDING * 2.0,
        ROW_HEIGHT,
    );
    let theme_label = format!("Theme: {}", colors.kind.name());
    b.open(
        NodeKind::Interactive {
            min_size: NodeKind::DEFAULT_MIN_SIZE,
            occluded: false,
        },
        theme_btn_rect,
        &theme_label,
    );
    let theme_text = inset_rect(theme_btn_rect, 10.0, 10.0);
    b.open(
        NodeKind::Text {
            ink: theme_text,
            ellipsis: false,
        },
        theme_text,
        &theme_label,
    );
    b.set_text_colors(colors.text_primary, colors.sidebar_bg);
    b.close();
    b.close();
    b.close(); // 关闭 Sidebar

    // 2. 右侧主内容区域
    let main_x = SIDEBAR_WIDTH;
    let main_w = (viewport.size.x - SIDEBAR_WIDTH).max(320.0);
    let main_rect = Rect::new(main_x, 0.0, main_w, viewport.size.y);
    b.open(NodeKind::Container, main_rect, "MainArea");

    let mut cursor_y = 0.0;

    // 离线只读降级横幅（OfflineFallback）
    if state.offline_fallback {
        let banner_rect = Rect::new(main_x, cursor_y, main_w, BANNER_HEIGHT);
        b.open(NodeKind::Container, banner_rect, "OfflineBanner");
        let banner_text = inset_rect(banner_rect, PADDING, 10.0);
        b.open(
            NodeKind::Text {
                ink: banner_text,
                ellipsis: false,
            },
            banner_text,
            "OfflineFallback: read-only mode (agent and service stopped)",
        );
        b.set_text_colors(colors.banner_fg, colors.banner_bg);
        b.close();
        b.close();
        cursor_y += BANNER_HEIGHT;
    }

    // 顶部页头与工具栏
    let header_rect = Rect::new(main_x, cursor_y, main_w, HEADER_HEIGHT);
    b.open(NodeKind::Container, header_rect, "Header");
    let page_title = match state.page {
        NavPage::Tasks => "Tasks Overview",
        NavPage::Logs => "Task Logs",
        NavPage::Config => "Config & Bootstrap",
    };
    let title_rect = Rect::new(
        main_x + PADDING,
        cursor_y + 14.0,
        (main_w - 220.0).max(120.0),
        24.0,
    );
    b.open(
        NodeKind::Text {
            ink: title_rect,
            ellipsis: false,
        },
        title_rect,
        page_title,
    );
    b.set_text_colors(colors.text_primary, colors.surface_bg);
    b.close();

    // 在线模式下渲染 Reload 操作按钮
    if state.controls_enabled() {
        let reload_rect = Rect::new(
            main_x + main_w - PADDING - 104.0,
            cursor_y + 8.0,
            104.0,
            36.0,
        );
        b.open(
            NodeKind::Interactive {
                min_size: NodeKind::DEFAULT_MIN_SIZE,
                occluded: false,
            },
            reload_rect,
            "Button Reload",
        );
        let reload_text = inset_rect(reload_rect, 12.0, 8.0);
        b.open(
            NodeKind::Text {
                ink: reload_text,
                ellipsis: false,
            },
            reload_text,
            "Reload",
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }
    b.close(); // 关闭 Header
    cursor_y += HEADER_HEIGHT;

    // 3. 页面主体（滚动容器）
    let body_h = (viewport.size.y - cursor_y).max(120.0);
    let body_rect = Rect::new(main_x, cursor_y, main_w, body_h);
    b.open(NodeKind::Container, body_rect, "PageBody");
    b.set_scrollable(true);
    b.set_clip(body_rect);

    match state.page {
        NavPage::Tasks => build_tasks_page(&mut b, state, body_rect, colors),
        NavPage::Logs => build_logs_page(&mut b, state, body_rect, colors),
        NavPage::Config => build_config_page(&mut b, state, body_rect, colors),
    }

    b.close(); // 关闭 PageBody
    b.close(); // 关闭 MainArea
    b.close(); // 关闭 Root
    b.build()
}

fn build_tasks_page(
    b: &mut FrameBuilder,
    state: &UiState,
    body_rect: Rect,
    colors: ResolvedColors,
) {
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_rect = Rect::new(
            body_rect.origin.x + PADDING,
            body_rect.origin.y + PADDING,
            (body_rect.size.x - PADDING * 2.0).max(120.0),
            ROW_HEIGHT,
        );
        b.open(
            NodeKind::Text {
                ink: empty_rect,
                ellipsis: false,
            },
            empty_rect,
            "No managed tasks match current filters",
        );
        b.set_text_colors(colors.text_secondary, colors.surface_bg);
        b.close();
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
        let row_label = format!("TaskRow {}", task.name);
        b.open(NodeKind::Container, row_rect, &row_label);

        let action_space = if state.controls_enabled() {
            196.0
        } else {
            16.0
        };
        let info_rect = Rect::new(
            row_rect.origin.x + 12.0,
            row_rect.origin.y + 10.0,
            (row_rect.size.x - action_space - 24.0).max(100.0),
            20.0,
        );
        let info_text = format!(
            "{} | {:?} | {:?} | restarts={}",
            task.name, task.state, task.scope, task.restart_count
        );
        b.open(
            NodeKind::Text {
                ink: info_rect,
                ellipsis: true,
            },
            info_rect,
            &info_text,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();

        if state.controls_enabled() {
            let restart_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 184.0,
                row_rect.origin.y + 6.0,
                84.0,
                28.0,
            );
            b.open(
                NodeKind::Interactive {
                    min_size: NodeKind::DEFAULT_MIN_SIZE,
                    occluded: false,
                },
                restart_rect,
                &format!("Restart {}", task.name),
            );
            let restart_txt = inset_rect(restart_rect, 8.0, 6.0);
            b.open(
                NodeKind::Text {
                    ink: restart_txt,
                    ellipsis: false,
                },
                restart_txt,
                "Restart",
            );
            b.set_text_colors(colors.text_primary, colors.card_bg);
            b.close();
            b.close();

            let stop_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 92.0,
                row_rect.origin.y + 6.0,
                80.0,
                28.0,
            );
            b.open(
                NodeKind::Interactive {
                    min_size: NodeKind::DEFAULT_MIN_SIZE,
                    occluded: false,
                },
                stop_rect,
                &format!("Stop {}", task.name),
            );
            let stop_txt = inset_rect(stop_rect, 8.0, 6.0);
            b.open(
                NodeKind::Text {
                    ink: stop_txt,
                    ellipsis: false,
                },
                stop_txt,
                "Stop",
            );
            b.set_text_colors(colors.text_primary, colors.card_bg);
            b.close();
            b.close();
        }
        b.close();
    }
}

fn build_logs_page(b: &mut FrameBuilder, state: &UiState, body_rect: Rect, colors: ResolvedColors) {
    let lines = state.filtered_logs();
    let header_rect = Rect::new(
        body_rect.origin.x + PADDING,
        body_rect.origin.y + PADDING,
        (body_rect.size.x - PADDING * 2.0).max(160.0),
        24.0,
    );
    let selected = state.selected_task.as_deref().unwrap_or("<none>");
    b.open(
        NodeKind::Text {
            ink: header_rect,
            ellipsis: true,
        },
        header_rect,
        &format!("Logs for {selected} ({} lines)", lines.len()),
    );
    b.set_text_colors(colors.text_primary, colors.surface_bg);
    b.close();

    for (idx, line) in lines.iter().enumerate() {
        let y = body_rect.origin.y + PADDING + 32.0 + (idx as f32) * 26.0;
        if y + 20.0 > body_rect.origin.y + body_rect.size.y {
            break;
        }
        let line_rect = Rect::new(
            body_rect.origin.x + PADDING,
            y,
            (body_rect.size.x - PADDING * 2.0).max(160.0),
            20.0,
        );
        b.open(
            NodeKind::Text {
                ink: line_rect,
                ellipsis: true,
            },
            line_rect,
            line,
        );
        b.set_text_colors(colors.text_secondary, colors.card_bg);
        b.close();
    }
}

fn build_config_page(
    b: &mut FrameBuilder,
    state: &UiState,
    body_rect: Rect,
    colors: ResolvedColors,
) {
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
        b.open(NodeKind::Container, row_rect, &format!("ConfigRow {idx}"));
        let txt_rect = inset_rect(row_rect, 12.0, 10.0);
        b.open(
            NodeKind::Text {
                ink: txt_rect,
                ellipsis: true,
            },
            txt_rect,
            text,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }
}

fn inset_rect(rect: Rect, dx: f32, dy: f32) -> Rect {
    Rect::new(
        rect.origin.x + dx,
        rect.origin.y + dy,
        (rect.size.x - dx * 2.0).max(Vec2::new(1.0, 1.0).x),
        (rect.size.y - dy * 2.0).max(Vec2::new(1.0, 1.0).y),
    )
}

/// 运行 `unbound-headless::Harness` 对当前状态构建的帧执行全部五项几何规则校验。
pub fn verify_layout(state: &UiState, viewport: Rect) -> Report {
    let frame = build_frame(state, viewport);
    Harness::run(&frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{AggregatedStatus, ConfigOverview, ScopeConnectionState, TaskViewItem};
    use crate::state::{UiAction, reduce};
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};

    fn populated_state(offline: bool) -> UiState {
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
                tasks: vec![
                    TaskViewItem {
                        name: String::from("example-daemon"),
                        kind: TaskKind::Daemon,
                        scope: RuntimeScope::User,
                        privilege: PrivilegeLevel::User,
                        state: TaskState::Running,
                        pid: Some(4200),
                        restart_count: 1,
                        consecutive_failures: 0,
                        source_label: String::from("config.toml"),
                    },
                    TaskViewItem {
                        name: String::from("example-app"),
                        kind: TaskKind::GuiApp,
                        scope: RuntimeScope::User,
                        privilege: PrivilegeLevel::User,
                        state: TaskState::AlreadyRunning,
                        pid: None,
                        restart_count: 0,
                        consecutive_failures: 0,
                        source_label: String::from("config.toml"),
                    },
                ],
                config_overview: ConfigOverview {
                    config_dir: String::from("/etc/example"),
                    state_dir: String::from("/var/example"),
                    active_profiles: vec![String::from("desktop")],
                    strict_elevated_acl: false,
                    task_order: vec![String::from("example-daemon"), String::from("example-app")],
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
                    String::from("[1000][stdout] daemon ready"),
                    String::from("[1001][stdout] listening on loopback"),
                ],
            },
        );
        state
    }

    #[test]
    fn all_pages_themes_and_offline_modes_pass_unbound_headless_harness() {
        for offline in [false, true] {
            for theme in [ThemeMode::Dark, ThemeMode::Light] {
                for page in [NavPage::Tasks, NavPage::Logs, NavPage::Config] {
                    let mut state = populated_state(offline);
                    state.theme = theme;
                    state.page = page;

                    let report = verify_layout(&state, DEFAULT_VIEWPORT);
                    assert!(
                        report.is_clean(),
                        "layout failed for offline={offline} theme={theme:?} page={page:?}: {}",
                        report.to_json()
                    );
                    assert!(report.nodes > 5);
                }
            }
        }
    }
}
