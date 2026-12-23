//! 受管任务总览页（Balanced 密度）与右侧只读任务详情抽屉。
//!
//! - 单屏至多 1 个 `Primary` 主按钮（位于壳层页头 `Reload` 或离线 `Start Agent`）；
//! - 行内操作统一退回 `Secondary` / `Subtle` / `Danger`，区分 `Start` / `Resume`（熔断恢复）/ `Restart` / `Stop`（触发模态确认）/ `Details` / `Elevated`；
//! - 离线只读态保留禁用态在线按钮并展示明确原因提示，同时不暴露可执行命中热区；
//! - 支持垂直滚动裁剪（120+ 条目零截断）与右侧 `ViewBuilder::drawer_right` 只读详情抽屉（`Esc` 关闭）。

use pengj_env_core::supervisor::TaskState;
use pengj_env_core::{PrivilegeLevel, TaskKind};
use unbound_abi::{Dim, RawNodeDesc};
use unbound_app::{ViewBuilder, mix_key};
use unbound_theme::typography;
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::{Rect, Vec2};
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::badge::{BadgeDesc, BadgeVariant};
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::spinner::SpinnerState;

use crate::client::TaskViewItem;
use crate::i18n::PengjEnvStrings;
use crate::scene::{
    BANNER_HEIGHT, NODE_DETAIL_DRAWER, NODE_DETAIL_DRAWER_CLOSE, NODE_DETAIL_DRAWER_SCRIM,
    NODE_TASK_ACTION_BASE, NODE_TASK_BADGE_BASE, NODE_TASK_CARD_BASE, ROW_GAP, TASK_ROW_HEIGHT,
    control_state_for, strings_for,
};
use crate::state::{UiState, pending_op_restart_key, pending_op_stop_key};

/// 构造单个受管任务的行内操作按钮槽位矩形（供绘制与命中检测共享）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct TaskRowActionRects {
    pub details_rect: Rect,
    pub elevated_rect: Option<Rect>,
    pub primary_rect: Rect,
    pub stop_rect: Rect,
}

/// 根据任务行矩形计算行内操作按钮同源几何。
#[must_use]
pub(crate) fn compute_task_row_action_rects(
    row_rect: Rect,
    show_elevated: bool,
) -> TaskRowActionRects {
    let btn_h = ButtonSize::Sm.height();
    let btn_y = row_rect.origin.y + (row_rect.size.y - btn_h) * 0.5;
    let right = row_rect.origin.x + row_rect.size.x - 16.0;
    let gap = 6.0;

    let stop_w = 64.0;
    let stop_rect = Rect::new(right - stop_w, btn_y, stop_w, btn_h);

    let primary_w = 78.0;
    let primary_rect = Rect::new(
        stop_rect.origin.x - gap - primary_w,
        btn_y,
        primary_w,
        btn_h,
    );

    let details_w = 68.0;
    let (elevated_rect, details_rect) = if show_elevated {
        let elev_w = 84.0;
        let elev = Rect::new(primary_rect.origin.x - gap - elev_w, btn_y, elev_w, btn_h);
        let details = Rect::new(elev.origin.x - gap - details_w, btn_y, details_w, btn_h);
        (Some(elev), details)
    } else {
        let details = Rect::new(
            primary_rect.origin.x - gap - details_w,
            btn_y,
            details_w,
            btn_h,
        );
        (None, details)
    };

    TaskRowActionRects {
        details_rect,
        elevated_rect,
        primary_rect,
        stop_rect,
    }
}

/// 绘制受管任务总览页列表（支持垂直滚动、离线禁用态原因提示与忙碌锁 spinner）。
pub fn draw_tasks_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    let s = strings_for(state);
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_rect = Rect::new(
            body_rect.origin.x,
            body_rect.origin.y,
            body_rect.size.x.max(200.0),
            BANNER_HEIGHT + 12.0,
        );
        let alert = AlertDesc::new(empty_rect, Severity::Info, s.tasks_empty_title)
            .with_message(s.tasks_empty_message);
        canvas.emit_widget(
            NODE_TASK_CARD_BASE,
            &alert,
            empty_rect,
            ControlState::default(),
            &Default::default(),
        );
        return;
    }

    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let online = state.controls_enabled();

    canvas.push_clip(body_rect);
    for (idx, task) in visible.iter().enumerate() {
        let row_y =
            body_rect.origin.y - scroll_y.max(0.0) + (idx as f32) * (TASK_ROW_HEIGHT + ROW_GAP);
        let row_rect = Rect::new(
            body_rect.origin.x,
            row_y,
            body_rect.size.x.max(240.0),
            TASK_ROW_HEIGHT,
        );
        if row_rect.origin.y + row_rect.size.y < top {
            continue;
        }
        if row_rect.origin.y > bottom {
            break;
        }

        let is_selected = state.selected_task.as_deref() == Some(task.name.as_str());
        let icon = match (task.kind, task.privilege) {
            (_, PrivilegeLevel::Elevated) => FluentIcon::Shield,
            (TaskKind::GuiApp, _) => FluentIcon::Window,
            (TaskKind::Daemon, _) => FluentIcon::Cpu,
            (TaskKind::OneshotScript, _) => FluentIcon::Rocket,
        };
        let pid_str = task
            .pid
            .map_or_else(|| String::from("-"), |p| p.to_string());
        let offline_suffix = if online {
            String::new()
        } else {
            format!(" · {}", s.tasks_offline_hint)
        };
        let privilege_suffix = match task.privilege {
            PrivilegeLevel::Elevated => " · Elevated",
            PrivilegeLevel::User => "",
        };
        let description = format!(
            "{:?} · {:?}{privilege_suffix} · PID {} · Restarts {} · {}{}",
            task.kind, task.scope, pid_str, task.restart_count, task.source_label, offline_suffix
        );

        let show_elevated = task.privilege == PrivilegeLevel::Elevated && state.service_online();
        let action_rects = compute_task_row_action_rects(row_rect, show_elevated);
        let badge_w = 80.0;
        let right_reserved =
            (row_rect.origin.x + row_rect.size.x - action_rects.details_rect.origin.x).max(120.0)
                + 8.0;
        let card = SettingsCardDesc::new(row_rect, &task.name)
            .with_description(description)
            .with_icon(icon)
            .with_trailing_width(right_reserved + badge_w + 12.0)
            .click_enabled(true)
            .action_icon_visible(false);
        canvas.emit_widget(
            NODE_TASK_CARD_BASE + idx as u64,
            &card,
            row_rect,
            control_state_for(row_rect, cursor_pos, is_selected, false),
            &SettingsCardState::default(),
        );

        let (badge_label, badge_variant) = match task.state {
            TaskState::Running => (s.filter_running, BadgeVariant::Success),
            TaskState::AlreadyRunning => (s.state_already_running, BadgeVariant::Success),
            TaskState::Succeeded => (s.state_succeeded, BadgeVariant::Success),
            TaskState::Backoff => (s.state_backoff, BadgeVariant::Warning),
            TaskState::CircuitOpen => (s.state_circuit_open, BadgeVariant::Error),
            TaskState::Failed => (s.state_failed, BadgeVariant::Error),
            TaskState::Pending => (s.state_pending, BadgeVariant::Neutral),
            TaskState::Stopped => (s.state_stopped, BadgeVariant::Neutral),
        };

        let badge_h = 22.0;
        let badge_x = action_rects.details_rect.origin.x - 10.0 - badge_w;
        if badge_x > row_rect.origin.x + 180.0 {
            let badge_rect = Rect::new(
                badge_x,
                row_rect.origin.y + (row_rect.size.y - badge_h) * 0.5,
                badge_w,
                badge_h,
            );
            let badge = BadgeDesc::new(badge_rect, badge_label)
                .variant(badge_variant)
                .with_dot();
            canvas.emit_widget(
                NODE_TASK_BADGE_BASE + idx as u64,
                &badge,
                badge_rect,
                ControlState::default(),
                &(),
            );
        }

        let action_base = NODE_TASK_ACTION_BASE + (idx as u64) * 4;
        let busy_restart = state.is_op_pending(&pending_op_restart_key(&task.name, task.scope));
        let busy_stop = state.is_op_pending(&pending_op_stop_key(&task.name, task.scope));

        // 详情按钮（只读，离线亦可打开）
        let details_btn = ButtonDesc::label(s.action_details)
            .variant(ButtonVariant::Subtle)
            .size(ButtonSize::Sm);
        canvas.emit_widget(
            action_base,
            &details_btn,
            action_rects.details_rect,
            control_state_for(action_rects.details_rect, cursor_pos, false, false),
            &SpinnerState::default(),
        );

        // 提权启动按钮（仅限 Elevated 任务且 Service 在线）
        if let Some(elev_rect) = action_rects.elevated_rect {
            let elev_btn = ButtonDesc::label(s.tasks_action_elevated)
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .shell_icon(FluentIcon::Shield);
            canvas.emit_widget(
                action_base + 1,
                &elev_btn,
                elev_rect,
                control_state_for(elev_rect, cursor_pos, false, !online),
                &SpinnerState::default(),
            );
        }

        // 状态感知启停/恢复熔断按钮（行内统一 Secondary，严禁抢占页面 Primary CTA）
        let primary_label = match task.state {
            TaskState::CircuitOpen => s.tasks_action_resume,
            TaskState::Stopped | TaskState::Pending | TaskState::Failed => s.tasks_action_start,
            TaskState::Running
            | TaskState::AlreadyRunning
            | TaskState::Backoff
            | TaskState::Succeeded => s.tasks_action_restart,
        };
        let restart_btn = ButtonDesc::label(primary_label)
            .variant(ButtonVariant::Secondary)
            .size(ButtonSize::Sm)
            .with_loading(busy_restart);
        canvas.emit_widget(
            action_base + 2,
            &restart_btn,
            action_rects.primary_rect,
            control_state_for(
                action_rects.primary_rect,
                cursor_pos,
                false,
                !online || busy_restart,
            ),
            &SpinnerState::default(),
        );

        // 停止按钮（触发统一模态二次确认；离线或已停止时置灰降权，避免无意义的红框强调）
        let stop_disabled = !online || busy_stop || task.state == TaskState::Stopped;
        let stop_variant = if stop_disabled {
            ButtonVariant::Secondary
        } else {
            ButtonVariant::Danger
        };
        let stop_btn = ButtonDesc::label(s.tasks_action_stop)
            .variant(stop_variant)
            .size(ButtonSize::Sm)
            .with_loading(busy_stop);
        canvas.emit_widget(
            action_base + 3,
            &stop_btn,
            action_rects.stop_rect,
            control_state_for(action_rects.stop_rect, cursor_pos, false, stop_disabled),
            &SpinnerState::default(),
        );
    }
    canvas.pop_clip();
}

/// 生成只读任务详情抽屉展示的键值对清单（供声明式渲染与单元测试共享）。
#[must_use]
pub fn build_task_detail_rows(
    task: &TaskViewItem,
    s: &PengjEnvStrings,
) -> Vec<(&'static str, String)> {
    let args = if task.args.is_empty() {
        String::from("-")
    } else {
        task.args.join(" ")
    };
    let cwd = task.cwd.clone().unwrap_or_else(|| String::from("-"));
    let deps = if task.after.is_empty() {
        String::from("-")
    } else {
        task.after.join(" -> ")
    };
    let probe = task
        .probe_summary
        .clone()
        .unwrap_or_else(|| String::from("-"));
    let exit_code = task
        .last_exit_code
        .map_or_else(|| String::from("-"), |c| c.to_string());

    vec![
        (s.drawer_command, task.command.clone()),
        (s.drawer_args, args),
        (s.drawer_cwd, cwd),
        (s.drawer_env_count, task.env_count.to_string()),
        (s.drawer_dependencies, deps),
        (s.drawer_probe, probe),
        (s.drawer_exit_code, exit_code),
        (s.drawer_source, task.source_label.clone()),
    ]
}

/// 在声明式 [`ViewBuilder`] 上渲染右侧滑出只读任务详情抽屉（`Esc` 关闭）。
pub fn draw_task_detail_drawer_declarative(view: &mut ViewBuilder<'_>, state: &UiState) -> bool {
    let Some((name, scope)) = state.detail_task.as_ref() else {
        return false;
    };
    let Some(task) = state
        .tasks
        .iter()
        .find(|t| t.name == *name && t.scope == *scope)
    else {
        return false;
    };
    let s = strings_for(state);
    let rows = build_task_detail_rows(task, &s);

    let _ = view.drawer_right(
        NODE_DETAIL_DRAWER_SCRIM,
        NODE_DETAIL_DRAWER,
        380.0,
        |drawer| {
            let root_desc = RawNodeDesc::container()
                .column()
                .gap(12.0)
                .width(Dim::percent(100.0));
            drawer.container(mix_key(NODE_DETAIL_DRAWER, 1), root_desc, |col| {
                col.text_primary(
                    mix_key(NODE_DETAIL_DRAWER, 2),
                    s.drawer_task_details,
                    typography::font_size::TITLE,
                    600,
                );
                col.text_muted(
                    mix_key(NODE_DETAIL_DRAWER, 3),
                    format!(
                        "{} · {:?} · {:?} · {:?}",
                        task.name, task.scope, task.kind, task.state
                    ),
                    typography::font_size::BODY,
                );
                for (idx, (label, value)) in rows.iter().enumerate() {
                    let row_desc = RawNodeDesc::container()
                        .column()
                        .gap(2.0)
                        .width(Dim::percent(100.0));
                    col.container(
                        mix_key(NODE_DETAIL_DRAWER, 10 + idx as u64),
                        row_desc,
                        |item| {
                            item.text_muted(
                                mix_key(NODE_DETAIL_DRAWER, 100 + idx as u64),
                                *label,
                                typography::font_size::CAPTION,
                            );
                            item.text_primary(
                                mix_key(NODE_DETAIL_DRAWER, 200 + idx as u64),
                                value,
                                typography::font_size::BODY,
                                400,
                            );
                        },
                    );
                }
                let close_btn = ButtonDesc::label(s.action_close)
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Md);
                col.button(NODE_DETAIL_DRAWER_CLOSE, close_btn);
            });
        },
    );
    true
}
