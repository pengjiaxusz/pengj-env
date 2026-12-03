//! 桌面客户端交互命中路由与 GPU 场景图元生成器（工单 #17）。
//!
//! 本模块将 `UiState` 与逻辑视口纯 CPU 地转换为：
//! 1. 可直接上传至 `unbound-gpu::Renderer` 的 `GpuPrimitiveInstance` 图元列表；
//! 2. 与 `layout.rs` 几何完全对齐的 `HitTarget` 交互命中热区列表。
//!
//! 全模块无任何 GPU 或显示服务器依赖，可在标准 Linux / Windows CI 中确定性测试。

use pengj_env_core::RuntimeScope;
use pengj_env_core::supervisor::TaskState;
use unbound_gpu::{
    BlendMode, CLIP_NONE, GpuClipNode, GpuPayload, GpuPrimitiveInstance, GpuTransform, PrimType,
};
use unbound_math::{Rect, f32_to_f16};
use unbound_theme::{Palette, ThemeKind, ThemeLut, Token};

use crate::state::{NavPage, ThemeMode, UiState};

const SIDEBAR_WIDTH: f32 = 220.0;
const HEADER_HEIGHT: f32 = 52.0;
const BANNER_HEIGHT: f32 = 38.0;
const PADDING: f32 = 16.0;
const ROW_HEIGHT: f32 = 40.0;
const ROW_GAP: f32 = 8.0;

// 语义颜色令牌索引（与 `build_theme_lut` 严格一一对应）
const TOKEN_SURFACE_BG: u32 = 1;
const TOKEN_SIDEBAR_BG: u32 = 2;
const TOKEN_CARD_BG: u32 = 3;
const TOKEN_CARD_ACTIVE: u32 = 4;
const TOKEN_BORDER: u32 = 5;
const TOKEN_ACCENT: u32 = 6;
const TOKEN_BANNER_BG: u32 = 7;
const TOKEN_TEXT_PRIMARY: u32 = 8;
const TOKEN_TEXT_SECONDARY: u32 = 9;
const TOKEN_STATUS_RUNNING: u32 = 10;
const TOKEN_STATUS_ATTENTION: u32 = 11;
const TOKEN_STATUS_STOPPED: u32 = 12;
const TOKEN_BTN_DANGER: u32 = 13;

/// 用户点击桌面窗口某热区后触发的高层交互意图。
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

/// 单帧纯 CPU 构建出的 GPU 场景数据与交互命中表。
#[derive(Debug, Clone)]
pub struct BuiltScene {
    pub primitives: Vec<GpuPrimitiveInstance>,
    pub transforms: Vec<GpuTransform>,
    pub clips: Vec<GpuClipNode>,
    pub payloads: Vec<GpuPayload>,
    pub hit_targets: Vec<HitTarget>,
}

/// 根据明暗主题构建可直接写入 `unbound-gpu::Renderer::write_theme_lut` 的色表。
pub fn build_theme_lut(mode: ThemeMode) -> ThemeLut {
    let palette = match mode {
        ThemeMode::Dark => Palette::from_srgb8(
            ThemeKind::Dark,
            &[
                (Token::new(TOKEN_SURFACE_BG as u16), [24, 24, 28, 255]),
                (Token::new(TOKEN_SIDEBAR_BG as u16), [32, 32, 38, 255]),
                (Token::new(TOKEN_CARD_BG as u16), [40, 42, 48, 255]),
                (Token::new(TOKEN_CARD_ACTIVE as u16), [52, 58, 72, 255]),
                (Token::new(TOKEN_BORDER as u16), [68, 72, 84, 255]),
                (Token::new(TOKEN_ACCENT as u16), [66, 133, 244, 255]),
                (Token::new(TOKEN_BANNER_BG as u16), [140, 74, 20, 255]),
                (Token::new(TOKEN_TEXT_PRIMARY as u16), [236, 239, 244, 255]),
                (
                    Token::new(TOKEN_TEXT_SECONDARY as u16),
                    [160, 168, 184, 255],
                ),
                (Token::new(TOKEN_STATUS_RUNNING as u16), [52, 168, 83, 255]),
                (
                    Token::new(TOKEN_STATUS_ATTENTION as u16),
                    [234, 179, 8, 255],
                ),
                (
                    Token::new(TOKEN_STATUS_STOPPED as u16),
                    [120, 126, 140, 255],
                ),
                (Token::new(TOKEN_BTN_DANGER as u16), [217, 72, 72, 255]),
            ],
        ),
        ThemeMode::Light => Palette::from_srgb8(
            ThemeKind::Light,
            &[
                (Token::new(TOKEN_SURFACE_BG as u16), [246, 247, 250, 255]),
                (Token::new(TOKEN_SIDEBAR_BG as u16), [236, 238, 244, 255]),
                (Token::new(TOKEN_CARD_BG as u16), [255, 255, 255, 255]),
                (Token::new(TOKEN_CARD_ACTIVE as u16), [226, 236, 252, 255]),
                (Token::new(TOKEN_BORDER as u16), [208, 213, 224, 255]),
                (Token::new(TOKEN_ACCENT as u16), [37, 99, 235, 255]),
                (Token::new(TOKEN_BANNER_BG as u16), [245, 198, 120, 255]),
                (Token::new(TOKEN_TEXT_PRIMARY as u16), [24, 28, 38, 255]),
                (
                    Token::new(TOKEN_TEXT_SECONDARY as u16),
                    [100, 108, 124, 255],
                ),
                (Token::new(TOKEN_STATUS_RUNNING as u16), [22, 163, 74, 255]),
                (
                    Token::new(TOKEN_STATUS_ATTENTION as u16),
                    [217, 119, 6, 255],
                ),
                (
                    Token::new(TOKEN_STATUS_STOPPED as u16),
                    [148, 154, 168, 255],
                ),
                (Token::new(TOKEN_BTN_DANGER as u16), [220, 38, 38, 255]),
            ],
        ),
    };
    ThemeLut::from_palette(&palette)
}

/// 在命中热区表中执行从顶层到底层的点命中检测（后渲染的按钮优先于底层整行）。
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

/// 将当前 `UiState` 与逻辑视口转换为 GPU 图元与点击热区表。
pub fn build_scene(state: &UiState, viewport: Rect) -> BuiltScene {
    let mut primitives = Vec::with_capacity(64);
    let mut hit_targets = Vec::with_capacity(24);
    let transforms = vec![GpuTransform::IDENTITY];
    let mut clips = Vec::new();
    let payloads = Vec::new();

    // 0. 视口主背景
    push_rect(
        &mut primitives,
        viewport,
        0.0,
        0.0,
        TOKEN_SURFACE_BG,
        TOKEN_SURFACE_BG,
        10,
        CLIP_NONE,
    );

    // 1. 左侧导航栏与分隔线
    let sidebar_rect = Rect::new(0.0, 0.0, SIDEBAR_WIDTH, viewport.size.y);
    push_rect(
        &mut primitives,
        sidebar_rect,
        0.0,
        0.0,
        TOKEN_SIDEBAR_BG,
        TOKEN_SIDEBAR_BG,
        20,
        CLIP_NONE,
    );
    push_rect(
        &mut primitives,
        Rect::new(SIDEBAR_WIDTH - 1.0, 0.0, 1.0, viewport.size.y),
        0.0,
        0.0,
        TOKEN_BORDER,
        TOKEN_BORDER,
        25,
        CLIP_NONE,
    );

    let nav_pages = [NavPage::Tasks, NavPage::Logs, NavPage::Config];
    for (idx, page) in nav_pages.iter().enumerate() {
        let y = PADDING + (idx as f32) * (ROW_HEIGHT + ROW_GAP);
        let item_rect = Rect::new(PADDING, y, SIDEBAR_WIDTH - PADDING * 2.0, ROW_HEIGHT);
        let is_active = state.page == *page;
        push_rect(
            &mut primitives,
            item_rect,
            8.0,
            if is_active { 1.0 } else { 0.0 },
            if is_active {
                TOKEN_CARD_ACTIVE
            } else {
                TOKEN_CARD_BG
            },
            if is_active {
                TOKEN_ACCENT
            } else {
                TOKEN_BORDER
            },
            30,
            CLIP_NONE,
        );
        if is_active {
            // 左侧高亮选中指示条
            push_rect(
                &mut primitives,
                Rect::new(
                    item_rect.origin.x + 4.0,
                    item_rect.origin.y + 8.0,
                    4.0,
                    24.0,
                ),
                2.0,
                0.0,
                TOKEN_ACCENT,
                TOKEN_ACCENT,
                35,
                CLIP_NONE,
            );
        }
        // 导航项视觉标识条（模拟标签占位几何）
        push_rect(
            &mut primitives,
            Rect::new(
                item_rect.origin.x + 18.0,
                item_rect.origin.y + 16.0,
                84.0 + (idx as f32) * 10.0,
                8.0,
            ),
            4.0,
            0.0,
            if is_active {
                TOKEN_TEXT_PRIMARY
            } else {
                TOKEN_TEXT_SECONDARY
            },
            TOKEN_TEXT_PRIMARY,
            35,
            CLIP_NONE,
        );
        hit_targets.push(HitTarget {
            rect: item_rect,
            action: HitAction::Navigate(*page),
        });
    }

    // 底部主题切换按钮
    let theme_btn_rect = Rect::new(
        PADDING,
        (viewport.size.y - PADDING - ROW_HEIGHT).max(PADDING + 3.0 * (ROW_HEIGHT + ROW_GAP)),
        SIDEBAR_WIDTH - PADDING * 2.0,
        ROW_HEIGHT,
    );
    push_rect(
        &mut primitives,
        theme_btn_rect,
        8.0,
        1.0,
        TOKEN_CARD_BG,
        TOKEN_BORDER,
        30,
        CLIP_NONE,
    );
    push_rect(
        &mut primitives,
        Rect::new(
            theme_btn_rect.origin.x + 14.0,
            theme_btn_rect.origin.y + 12.0,
            16.0,
            16.0,
        ),
        8.0,
        0.0,
        TOKEN_ACCENT,
        TOKEN_ACCENT,
        35,
        CLIP_NONE,
    );
    push_rect(
        &mut primitives,
        Rect::new(
            theme_btn_rect.origin.x + 40.0,
            theme_btn_rect.origin.y + 16.0,
            96.0,
            8.0,
        ),
        4.0,
        0.0,
        TOKEN_TEXT_PRIMARY,
        TOKEN_TEXT_PRIMARY,
        35,
        CLIP_NONE,
    );
    hit_targets.push(HitTarget {
        rect: theme_btn_rect,
        action: HitAction::ToggleTheme,
    });

    // 2. 右侧主区域
    let main_x = SIDEBAR_WIDTH;
    let main_w = (viewport.size.x - SIDEBAR_WIDTH).max(320.0);
    let mut cursor_y = 0.0;

    // 离线降级只读横幅
    if state.offline_fallback {
        let banner_rect = Rect::new(main_x, cursor_y, main_w, BANNER_HEIGHT);
        push_rect(
            &mut primitives,
            banner_rect,
            0.0,
            0.0,
            TOKEN_BANNER_BG,
            TOKEN_BANNER_BG,
            30,
            CLIP_NONE,
        );
        push_rect(
            &mut primitives,
            Rect::new(
                main_x + PADDING,
                cursor_y + 15.0,
                (main_w * 0.45).clamp(120.0, 360.0),
                8.0,
            ),
            4.0,
            0.0,
            TOKEN_TEXT_PRIMARY,
            TOKEN_TEXT_PRIMARY,
            35,
            CLIP_NONE,
        );
        cursor_y += BANNER_HEIGHT;
    }

    // 顶部页头与工具栏
    let header_rect = Rect::new(main_x, cursor_y, main_w, HEADER_HEIGHT);
    push_rect(
        &mut primitives,
        header_rect,
        0.0,
        0.0,
        TOKEN_SURFACE_BG,
        TOKEN_SURFACE_BG,
        25,
        CLIP_NONE,
    );
    push_rect(
        &mut primitives,
        Rect::new(main_x, cursor_y + HEADER_HEIGHT - 1.0, main_w, 1.0),
        0.0,
        0.0,
        TOKEN_BORDER,
        TOKEN_BORDER,
        30,
        CLIP_NONE,
    );
    push_rect(
        &mut primitives,
        Rect::new(main_x + PADDING, cursor_y + 18.0, 180.0, 14.0),
        6.0,
        0.0,
        TOKEN_TEXT_PRIMARY,
        TOKEN_TEXT_PRIMARY,
        35,
        CLIP_NONE,
    );

    if state.controls_enabled() {
        let reload_rect = Rect::new(
            main_x + main_w - PADDING - 104.0,
            cursor_y + 8.0,
            104.0,
            36.0,
        );
        push_rect(
            &mut primitives,
            reload_rect,
            8.0,
            0.0,
            TOKEN_ACCENT,
            TOKEN_ACCENT,
            35,
            CLIP_NONE,
        );
        push_rect(
            &mut primitives,
            Rect::new(
                reload_rect.origin.x + 24.0,
                reload_rect.origin.y + 14.0,
                56.0,
                8.0,
            ),
            4.0,
            0.0,
            TOKEN_TEXT_PRIMARY,
            TOKEN_TEXT_PRIMARY,
            40,
            CLIP_NONE,
        );
        hit_targets.push(HitTarget {
            rect: reload_rect,
            action: HitAction::ReloadAll,
        });
    }
    cursor_y += HEADER_HEIGHT;

    // 3. 页面主体与裁剪区域
    let body_h = (viewport.size.y - cursor_y).max(120.0);
    let body_rect = Rect::new(main_x, cursor_y, main_w, body_h);
    let body_clip_idx = clips.len() as u32;
    clips.push(GpuClipNode::from_aabb([
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.origin.x + body_rect.size.x,
        body_rect.origin.y + body_rect.size.y,
    ]));

    match state.page {
        NavPage::Tasks => build_tasks_scene(
            &mut primitives,
            &mut hit_targets,
            state,
            body_rect,
            body_clip_idx,
        ),
        NavPage::Logs => build_logs_scene(&mut primitives, state, body_rect, body_clip_idx),
        NavPage::Config => build_config_scene(&mut primitives, state, body_rect, body_clip_idx),
    }

    BuiltScene {
        primitives,
        transforms,
        clips,
        payloads,
        hit_targets,
    }
}

fn build_tasks_scene(
    primitives: &mut Vec<GpuPrimitiveInstance>,
    hit_targets: &mut Vec<HitTarget>,
    state: &UiState,
    body_rect: Rect,
    clip_idx: u32,
) {
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_card = Rect::new(
            body_rect.origin.x + PADDING,
            body_rect.origin.y + PADDING,
            (body_rect.size.x - PADDING * 2.0).max(200.0),
            ROW_HEIGHT,
        );
        push_rect(
            primitives,
            empty_card,
            8.0,
            1.0,
            TOKEN_CARD_BG,
            TOKEN_BORDER,
            40,
            clip_idx,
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
        push_rect(
            primitives,
            row_rect,
            8.0,
            1.0,
            if is_selected {
                TOKEN_CARD_ACTIVE
            } else {
                TOKEN_CARD_BG
            },
            if is_selected {
                TOKEN_ACCENT
            } else {
                TOKEN_BORDER
            },
            40,
            clip_idx,
        );

        let status_token = match task.state {
            TaskState::Running | TaskState::AlreadyRunning | TaskState::Succeeded => {
                TOKEN_STATUS_RUNNING
            }
            TaskState::Backoff | TaskState::CircuitOpen | TaskState::Failed => {
                TOKEN_STATUS_ATTENTION
            }
            TaskState::Pending | TaskState::Stopped => TOKEN_STATUS_STOPPED,
        };
        push_rect(
            primitives,
            Rect::new(
                row_rect.origin.x + 12.0,
                row_rect.origin.y + 14.0,
                12.0,
                12.0,
            ),
            6.0,
            0.0,
            status_token,
            status_token,
            45,
            clip_idx,
        );

        let bar_w = (row_rect.size.x - 240.0).clamp(80.0, 260.0);
        push_rect(
            primitives,
            Rect::new(
                row_rect.origin.x + 34.0,
                row_rect.origin.y + 16.0,
                bar_w,
                8.0,
            ),
            4.0,
            0.0,
            TOKEN_TEXT_PRIMARY,
            TOKEN_TEXT_PRIMARY,
            45,
            clip_idx,
        );

        // 先压入整行选中热区，再压入 Restart / Stop 按钮，确保逆序命中时按钮优先
        hit_targets.push(HitTarget {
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
            push_rect(
                primitives,
                restart_rect,
                6.0,
                0.0,
                TOKEN_ACCENT,
                TOKEN_ACCENT,
                50,
                clip_idx,
            );
            hit_targets.push(HitTarget {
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
            push_rect(
                primitives,
                stop_rect,
                6.0,
                0.0,
                TOKEN_BTN_DANGER,
                TOKEN_BTN_DANGER,
                50,
                clip_idx,
            );
            hit_targets.push(HitTarget {
                rect: stop_rect,
                action: HitAction::StopTask {
                    name: task.name.clone(),
                    scope: task.scope,
                },
            });
        }
    }
}

fn build_logs_scene(
    primitives: &mut Vec<GpuPrimitiveInstance>,
    state: &UiState,
    body_rect: Rect,
    clip_idx: u32,
) {
    let panel_rect = Rect::new(
        body_rect.origin.x + PADDING,
        body_rect.origin.y + PADDING,
        (body_rect.size.x - PADDING * 2.0).max(160.0),
        (body_rect.size.y - PADDING * 2.0).max(80.0),
    );
    push_rect(
        primitives,
        panel_rect,
        8.0,
        1.0,
        TOKEN_CARD_BG,
        TOKEN_BORDER,
        40,
        clip_idx,
    );

    let lines = state.filtered_logs();
    for (idx, line) in lines.iter().enumerate() {
        let y = panel_rect.origin.y + 16.0 + (idx as f32) * 24.0;
        if y + 12.0 > panel_rect.origin.y + panel_rect.size.y - 12.0 {
            break;
        }
        let is_err = line.to_ascii_lowercase().contains("err");
        let w = ((line.len() as f32) * 6.0).clamp(48.0, (panel_rect.size.x - 32.0).max(48.0));
        push_rect(
            primitives,
            Rect::new(panel_rect.origin.x + 16.0, y, w, 8.0),
            4.0,
            0.0,
            if is_err {
                TOKEN_STATUS_ATTENTION
            } else {
                TOKEN_TEXT_SECONDARY
            },
            TOKEN_TEXT_SECONDARY,
            45,
            clip_idx,
        );
    }
}

fn build_config_scene(
    primitives: &mut Vec<GpuPrimitiveInstance>,
    state: &UiState,
    body_rect: Rect,
    clip_idx: u32,
) {
    let row_count = 5usize;
    for idx in 0..row_count {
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
        push_rect(
            primitives,
            row_rect,
            8.0,
            1.0,
            TOKEN_CARD_BG,
            TOKEN_BORDER,
            40,
            clip_idx,
        );
        let indicator = if idx == 3 && state.config_overview.strict_elevated_acl {
            TOKEN_STATUS_RUNNING
        } else {
            TOKEN_ACCENT
        };
        push_rect(
            primitives,
            Rect::new(
                row_rect.origin.x + 14.0,
                row_rect.origin.y + 15.0,
                10.0,
                10.0,
            ),
            5.0,
            0.0,
            indicator,
            indicator,
            45,
            clip_idx,
        );
        push_rect(
            primitives,
            Rect::new(
                row_rect.origin.x + 34.0,
                row_rect.origin.y + 16.0,
                (row_rect.size.x * 0.45).clamp(100.0, 320.0),
                8.0,
            ),
            4.0,
            0.0,
            TOKEN_TEXT_PRIMARY,
            TOKEN_TEXT_PRIMARY,
            45,
            clip_idx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn push_rect(
    primitives: &mut Vec<GpuPrimitiveInstance>,
    rect: Rect,
    radius: f32,
    border_width: f32,
    fill_token: u32,
    border_token: u32,
    depth: u16,
    clip_idx: u32,
) {
    let r = f32_to_f16(radius);
    primitives.push(GpuPrimitiveInstance {
        chunk_id: [0, 0],
        local_pos: [rect.origin.x, rect.origin.y],
        size: [rect.size.x, rect.size.y],
        corner_radii: [r, r, r, r],
        border_width: f32_to_f16(border_width),
        shadow_blur: 0,
        transform_idx: 0,
        clip_idx,
        fill_token_or_uv: fill_token,
        border_token_or_tex: border_token,
        prim_type_and_flags: GpuPrimitiveInstance::pack_type(
            PrimType::RoundedRect,
            BlendMode::Normal,
            0,
        ),
        z_and_opacity: GpuPrimitiveInstance::pack_z_opacity(depth, 1.0),
        extra_payload_idx: 0,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{AggregatedStatus, ConfigOverview, ScopeConnectionState, TaskViewItem};
    use crate::layout::DEFAULT_VIEWPORT;
    use crate::state::{UiAction, reduce};
    use pengj_env_core::{PrivilegeLevel, TaskKind};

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
    fn dark_and_light_theme_luts_are_distinct() {
        let dark = build_theme_lut(ThemeMode::Dark);
        let light = build_theme_lut(ThemeMode::Light);
        assert_ne!(dark.entries(), light.entries());
    }

    #[test]
    fn build_scene_produces_primitives_for_all_pages_and_modes() {
        for offline in [false, true] {
            for page in [NavPage::Tasks, NavPage::Logs, NavPage::Config] {
                let mut state = sample_state(offline);
                state.page = page;
                let scene = build_scene(&state, DEFAULT_VIEWPORT);
                assert!(!scene.primitives.is_empty());
                assert_eq!(scene.transforms.len(), 1);
                assert_eq!(scene.clips.len(), 1);
            }
        }
    }

    #[test]
    fn hit_test_routes_navigation_theme_and_online_controls() {
        let state = sample_state(false);
        let scene = build_scene(&state, DEFAULT_VIEWPORT);

        // 点击左侧 Logs 导航按钮（第 2 项）
        assert_eq!(
            hit_test(
                &scene.hit_targets,
                80.0,
                PADDING + ROW_HEIGHT + ROW_GAP + 10.0
            ),
            Some(HitAction::Navigate(NavPage::Logs))
        );

        // 点击左下角主题切换按钮
        assert_eq!(
            hit_test(
                &scene.hit_targets,
                80.0,
                DEFAULT_VIEWPORT.size.y - PADDING - 10.0
            ),
            Some(HitAction::ToggleTheme)
        );

        // 点击右上角 Reload 按钮
        assert_eq!(
            hit_test(
                &scene.hit_targets,
                DEFAULT_VIEWPORT.size.x - PADDING - 40.0,
                20.0
            ),
            Some(HitAction::ReloadAll)
        );

        // 点击任务行内的 Restart 与 Stop 按钮，优先级应高于整行 SelectTask
        let row_y = HEADER_HEIGHT + PADDING + 20.0;
        let row_right = DEFAULT_VIEWPORT.size.x - PADDING;
        assert_eq!(
            hit_test(&scene.hit_targets, row_right - 140.0, row_y),
            Some(HitAction::RestartTask {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            })
        );
        assert_eq!(
            hit_test(&scene.hit_targets, row_right - 40.0, row_y),
            Some(HitAction::StopTask {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            })
        );
        // 点击任务行左侧信息区域，应命中 SelectTask
        assert_eq!(
            hit_test(&scene.hit_targets, SIDEBAR_WIDTH + PADDING + 40.0, row_y),
            Some(HitAction::SelectTask(String::from("example-daemon")))
        );
    }

    #[test]
    fn offline_mode_omits_online_control_hit_targets() {
        let state = sample_state(true);
        let scene = build_scene(&state, DEFAULT_VIEWPORT);

        assert!(
            !scene.hit_targets.iter().any(|t| matches!(
                t.action,
                HitAction::ReloadAll | HitAction::RestartTask { .. } | HitAction::StopTask { .. }
            )),
            "offline fallback must not expose Reload/Restart/Stop hit targets"
        );
    }
}
