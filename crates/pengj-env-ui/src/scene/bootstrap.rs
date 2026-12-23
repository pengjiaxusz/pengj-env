//! 开机引导（Bootstrap）页（Spacious 卡片分区密度）。
//!
//! - 支持 `User` / `System` / `Both` 三模式切换与 4 种动作（`Install` / `Uninstall` / `Start` / `Stop`）
//!   的独立 Dry-Run 预览展示（Gap #15）；
//! - 正向操作区（`Install` / `Start`）与高危操作区（`Stop` / `Uninstall`）物理隔离
//!   （间距 `>= 20px`，高危区附 Warning `AlertDesc` 与防误触提示，Gap #16）；
//! - 全部面向用户文案通过 `strings_for(state)` 从 7 语种 TOML 读取，支持 `scroll_y` 垂直滚动。

use pengj_env_core::bootstrap::BootstrapMode;
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::settings_expander::{
    SettingsExpanderDesc, SettingsExpanderItem, SettingsExpanderState,
};
use unbound_ui::widgets::spinner::SpinnerState;

use crate::client::BootstrapOperation;
use crate::scene::{
    BANNER_HEIGHT, HitAction, HitTarget, INFO_ROW_HEIGHT, NODE_INFO_ROW_BASE, ROW_GAP, strings_for,
};
use crate::state::{ConfirmAction, UiState};

/// 正向操作区与高危操作区之间的物理隔离间距（像素）。
const DANGER_SECTION_GAP: f32 = 24.0;
const DANGER_BTN_HEIGHT: f32 = 32.0;
const DANGER_BTN_GAP: f32 = 10.0;
const DANGER_UNINSTALL_WIDTH: f32 = 112.0;
const DANGER_STOP_WIDTH: f32 = 88.0;

fn detail_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect()
}

struct DetailRowSpec<'a> {
    node_id: u64,
    x: f32,
    y: f32,
    width: f32,
    top: f32,
    bottom: f32,
    title: String,
    detail: &'a str,
    badge: Option<&'a str>,
    icon: FluentIcon,
}

fn emit_detail_card_or_expander(canvas: &mut UiCanvas<'_>, spec: DetailRowSpec<'_>) -> f32 {
    let lines = detail_lines(spec.detail);
    if lines.len() <= 1 {
        if spec.y + INFO_ROW_HEIGHT >= spec.top && spec.y <= spec.bottom {
            let rect = Rect::new(spec.x, spec.y, spec.width, INFO_ROW_HEIGHT);
            let mut card = SettingsCardDesc::new(rect, spec.title)
                .with_description(spec.detail.trim())
                .with_icon(spec.icon);
            if let Some(tag) = spec.badge {
                card = card.with_action_label(tag);
            }
            canvas.emit_widget(
                spec.node_id,
                &card,
                rect,
                ControlState::default(),
                &SettingsCardState::default(),
            );
        }
        return INFO_ROW_HEIGHT;
    }

    let items: Vec<SettingsExpanderItem> =
        lines.into_iter().map(SettingsExpanderItem::new).collect();
    let probe = SettingsExpanderDesc::new(
        Rect::new(spec.x, spec.y, spec.width, INFO_ROW_HEIGHT),
        &spec.title,
    )
    .with_description(spec.badge.unwrap_or(""))
    .with_icon(spec.icon)
    .with_items(items.clone())
    .expanded(false);
    let row_h = probe.total_height().max(INFO_ROW_HEIGHT);

    if spec.y + row_h >= spec.top && spec.y <= spec.bottom {
        let rect = Rect::new(spec.x, spec.y, spec.width, row_h);
        let expander = SettingsExpanderDesc::new(rect, spec.title)
            .with_description(spec.badge.unwrap_or(""))
            .with_icon(spec.icon)
            .with_items(items)
            .expanded(false);
        canvas.emit_widget(
            spec.node_id,
            &expander,
            rect,
            ControlState::default(),
            &SettingsExpanderState::new(false),
        );
    }
    row_h
}

fn measure_detail_row_height(x: f32, y: f32, width: f32, title: &str, detail: &str) -> f32 {
    let lines = detail_lines(detail);
    if lines.len() <= 1 {
        return INFO_ROW_HEIGHT;
    }
    let items: Vec<SettingsExpanderItem> =
        lines.into_iter().map(SettingsExpanderItem::new).collect();
    SettingsExpanderDesc::new(Rect::new(x, y, width, INFO_ROW_HEIGHT), title)
        .with_items(items)
        .expanded(false)
        .total_height()
        .max(INFO_ROW_HEIGHT)
}

fn danger_button_rects(x: f32, y: f32, width: f32) -> (Rect, Rect) {
    let right = x + width;
    let stop_rect = Rect::new(
        (right - DANGER_STOP_WIDTH).max(x),
        y,
        DANGER_STOP_WIDTH,
        DANGER_BTN_HEIGHT,
    );
    let uninstall_rect = Rect::new(
        (stop_rect.origin.x - DANGER_BTN_GAP - DANGER_UNINSTALL_WIDTH).max(x),
        y,
        DANGER_UNINSTALL_WIDTH,
        DANGER_BTN_HEIGHT,
    );
    (uninstall_rect, stop_rect)
}

/// 绘制 `Bootstrap` 视图（双分区物理隔离 + 多行 unit 展开防叠压 + 4 动作预览展示 + 垂直滚动）。
pub fn draw_bootstrap_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut node_idx = 0_u64;

    canvas.push_clip(body_rect);

    let mode_label = match state.bootstrap_mode {
        BootstrapMode::User => s.filter_user,
        BootstrapMode::System => s.filter_system,
        BootstrapMode::Both => s.filter_both,
    };

    // 当前模式卡片
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, format!("{}: {mode_label}", s.bootstrap_title))
            .with_description(format!(
                "{} / {} / {} / {}",
                s.bootstrap_install, s.bootstrap_start, s.bootstrap_stop, s.bootstrap_uninstall
            ))
            .with_icon(FluentIcon::Package)
            .with_action_label(state.bootstrap_mode.as_str());
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &card,
            rect,
            ControlState::default(),
            &SettingsCardState::default(),
        );
    }
    node_idx += 1;
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 在线/已安装状态卡片
    if let Some(st) = &state.bootstrap_status {
        let user_status = match (st.user.installed, st.user.running) {
            (true, true) => s.filter_running,
            (true, false) => s.status_offline,
            (false, _) => s.value_not_loaded,
        };
        let sys_status = match (st.system.installed, st.system.running) {
            (true, true) => s.filter_running,
            (true, false) => s.status_offline,
            (false, _) => s.value_not_loaded,
        };
        for (title, desc, badge, icon) in [
            (
                format!("{} ({})", s.filter_user, st.user.unit_name),
                st.user.unit_name.as_str(),
                user_status,
                FluentIcon::User,
            ),
            (
                format!("{} ({})", s.filter_system, st.system.unit_name),
                st.system.unit_name.as_str(),
                sys_status,
                FluentIcon::Shield,
            ),
        ] {
            if y + INFO_ROW_HEIGHT >= top && y <= bottom {
                let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
                let card = SettingsCardDesc::new(rect, title)
                    .with_description(desc)
                    .with_icon(icon)
                    .with_action_label(badge);
                canvas.emit_widget(
                    NODE_INFO_ROW_BASE + node_idx,
                    &card,
                    rect,
                    ControlState::default(),
                    &SettingsCardState::default(),
                );
            }
            node_idx += 1;
            y += INFO_ROW_HEIGHT + ROW_GAP;
        }
    }

    // 分区一：正向标准操作（Install / Start）
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, s.bootstrap_section_safe)
            .with_description(format!("{} · {}", s.bootstrap_install, s.bootstrap_start))
            .with_icon(FluentIcon::Rocket)
            .with_action_label(s.action_preview);
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &card,
            rect,
            ControlState::default(),
            &SettingsCardState::default(),
        );
    }
    node_idx += 1;
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 4 动作 Dry-Run 预览结果（多行自动以 SettingsExpanderDesc 逐行渲染，杜绝叠压与溢出）
    if let Some(preview) = &state.bootstrap_preview {
        let mode_tag = if preview.dry_run {
            s.action_preview
        } else {
            s.action_apply
        };
        for (idx, line) in preview.lines.iter().enumerate() {
            let h = emit_detail_card_or_expander(
                canvas,
                DetailRowSpec {
                    node_id: NODE_INFO_ROW_BASE + node_idx,
                    x: body_rect.origin.x,
                    y,
                    width,
                    top,
                    bottom,
                    title: format!("{} #{}", preview.action, idx + 1),
                    detail: line,
                    badge: Some(mode_tag),
                    icon: FluentIcon::FileText,
                },
            );
            node_idx += 1;
            y += h + ROW_GAP;
        }
    } else {
        for (i, step) in state.bootstrap_steps.iter().enumerate() {
            let h = emit_detail_card_or_expander(
                canvas,
                DetailRowSpec {
                    node_id: NODE_INFO_ROW_BASE + node_idx,
                    x: body_rect.origin.x,
                    y,
                    width,
                    top,
                    bottom,
                    title: format!("#{} · {}", i + 1, step.name),
                    detail: &step.detail,
                    badge: None,
                    icon: FluentIcon::Rocket,
                },
            );
            node_idx += 1;
            y += h + ROW_GAP;
        }
    }

    // 物理隔离间距（>= 20px）
    y += DANGER_SECTION_GAP;

    // 分区二：高危操作区（Stop / Uninstall，物理隔离于页面底部，走统一模态二次确认）
    let warn_h = BANNER_HEIGHT + 16.0;
    if y + warn_h >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, warn_h);
        let alert = AlertDesc::new(rect, Severity::Warning, s.bootstrap_section_danger)
            .with_message(format!(
                "{} / {} · {}",
                s.bootstrap_stop, s.bootstrap_uninstall, s.confirm_dialog_hint
            ));
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &alert,
            rect,
            ControlState::default(),
            &Default::default(),
        );
    }
    node_idx += 1;
    y += warn_h + ROW_GAP;

    let (uninstall_rect, stop_rect) = danger_button_rects(body_rect.origin.x, y, width);
    if y + DANGER_BTN_HEIGHT >= top && y <= bottom {
        let un_btn = ButtonDesc::label(s.bootstrap_uninstall)
            .variant(ButtonVariant::Danger)
            .size(ButtonSize::Md);
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &un_btn,
            uninstall_rect,
            ControlState::default(),
            &SpinnerState::default(),
        );
        node_idx += 1;

        let stop_btn = ButtonDesc::label(s.bootstrap_stop)
            .variant(ButtonVariant::Danger)
            .size(ButtonSize::Md);
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &stop_btn,
            stop_rect,
            ControlState::default(),
            &SpinnerState::default(),
        );
    }

    canvas.pop_clip();
}

/// 计算 `Bootstrap` 视图内与绘制同源的交互热区（含底部 Danger Zone 的 Uninstall / Stop）。
#[must_use]
pub fn compute_bootstrap_hit_targets(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
) -> Vec<HitTarget> {
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut targets = Vec::new();

    // 当前模式卡片
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::PreviewBootstrap {
                op: state.bootstrap_preview_op,
            },
        });
    }
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 在线/已安装状态卡片（User / System）
    if state.bootstrap_status.is_some() {
        y += (INFO_ROW_HEIGHT + ROW_GAP) * 2.0;
    }

    // 分区一：正向标准操作（Install / Start）预览卡片
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::PreviewBootstrap {
                op: state.bootstrap_preview_op,
            },
        });
    }
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 步骤/预览行动态高度推进（与绘制严格同源）
    if let Some(preview) = &state.bootstrap_preview {
        for (idx, line) in preview.lines.iter().enumerate() {
            let title = format!("{} #{}", preview.action, idx + 1);
            y += measure_detail_row_height(body_rect.origin.x, y, width, &title, line) + ROW_GAP;
        }
    } else {
        for (i, step) in state.bootstrap_steps.iter().enumerate() {
            let title = format!("#{} · {}", i + 1, step.name);
            y += measure_detail_row_height(body_rect.origin.x, y, width, &title, &step.detail)
                + ROW_GAP;
        }
    }

    // 分区二：底部高危操作区按钮热区
    y += DANGER_SECTION_GAP + BANNER_HEIGHT + 16.0 + ROW_GAP;
    if y + DANGER_BTN_HEIGHT >= top && y <= bottom {
        let (uninstall_rect, stop_rect) = danger_button_rects(body_rect.origin.x, y, width);
        targets.push(HitTarget {
            rect: uninstall_rect,
            action: HitAction::RequestConfirm(ConfirmAction::Bootstrap {
                op: BootstrapOperation::Uninstall,
                mode: state.bootstrap_mode,
            }),
        });
        targets.push(HitTarget {
            rect: stop_rect,
            action: HitAction::RequestConfirm(ConfirmAction::Bootstrap {
                op: BootstrapOperation::Stop,
                mode: state.bootstrap_mode,
            }),
        });
    }

    targets
}
