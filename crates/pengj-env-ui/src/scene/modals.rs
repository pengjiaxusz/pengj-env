//! 统一模态二次确认弹窗、聚合告警详情弹窗与 `#220` 业务弹窗预留槽位。
//!
//! 严格使用 `unbound-app` 标准 `StandardAlertDialog` 与 `StandardModal`：
//! - 破坏性操作强制安全默认焦点（`AlertFocus::Cancel`）与显式「取消」按钮；
//! - 统一支持 `Esc` 无损回滚（`escape_dismissible(true)`）；
//! - 忙碌锁定态（`pending_ops`）自动显示加载指示并禁止重复提交。

use unbound_abi::{Dim, RawNodeDesc};
use unbound_app::{
    AlertFocus, ModalSizePreset, StandardAlertDialog, StandardModal, ViewBuilder, mix_key,
};
use unbound_theme::typography;
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};

use crate::scene::strings_for;
use crate::state::{ConfirmAction, UiState};

/// 统一模态二次确认弹窗根键。
pub const NODE_CONFIRM_DIALOG: u64 = 0xC04F_0001;
/// 统一模态二次确认弹窗「取消」按钮键。
pub const NODE_CONFIRM_CANCEL: u64 = 0xC04F_0002;
/// 统一模态二次确认弹窗「确认」按钮键。
pub const NODE_CONFIRM_OK: u64 = 0xC04F_0003;

/// 右侧只读任务详情抽屉遮罩层键。
pub const NODE_DETAIL_DRAWER_SCRIM: u64 = 0xD7A1_0001;
/// 右侧只读任务详情抽屉容器键。
pub const NODE_DETAIL_DRAWER: u64 = 0xD7A1_0002;
/// 右侧只读任务详情抽屉关闭按钮键。
pub const NODE_DETAIL_DRAWER_CLOSE: u64 = 0xD7A1_0003;

/// 聚合告警详情弹窗遮罩层键。
pub const NODE_ALERTS_MODAL_SCRIM: u64 = 0xA1E7_0001;
/// 聚合告警详情弹窗容器键。
pub const NODE_ALERTS_MODAL: u64 = 0xA1E7_0002;
/// 聚合告警详情弹窗关闭按钮键。
pub const NODE_ALERTS_MODAL_CLOSE: u64 = 0xA1E7_0003;

/// 构造统一 [`StandardAlertDialog`] 描述符（供声明式渲染与单元测试共享）。
#[must_use]
pub fn build_confirm_alert_dialog(state: &UiState, confirm: &ConfirmAction) -> StandardAlertDialog {
    let s = strings_for(state);
    let destructive = confirm.is_destructive();
    let title = if destructive {
        s.confirm_dialog_danger_title
    } else {
        s.confirm_dialog_title
    };
    let message = format!(
        "{}\n{}\n{}",
        confirm.target_label(),
        confirm.prompt_label(),
        s.confirm_dialog_hint
    );
    let op_key = confirm.target_label();
    let busy = state.is_op_pending(&op_key);
    let confirm_label = if busy { s.action_busy } else { s.action_confirm };

    let mut dialog = StandardAlertDialog::new(NODE_CONFIRM_DIALOG, title, message)
        .cancel_action(NODE_CONFIRM_CANCEL, s.banner_action_cancel)
        .confirm_action(NODE_CONFIRM_OK, confirm_label)
        .escape_dismissible(true);

    if destructive {
        dialog = dialog.destructive().initial_focus(AlertFocus::Cancel);
    } else {
        dialog = dialog.warning();
    }
    dialog
}

/// 在声明式 [`ViewBuilder`] 上渲染统一模态二次确认弹窗。
pub fn draw_confirm_dialog_declarative(view: &mut ViewBuilder<'_>, state: &UiState) -> bool {
    let Some(confirm) = state.pending_confirm.as_ref() else {
        return false;
    };
    let dialog = build_confirm_alert_dialog(state, confirm);
    let _ = view.alert_dialog(dialog);
    true
}

/// 汇总当前需要关注的全局告警条目（供顶部聚合条与详情弹窗共享）。
#[must_use]
pub fn collect_aggregated_alerts(state: &UiState) -> Vec<String> {
    let mut alerts = Vec::new();
    if let Some(err) = state.config_overview.validation_error.as_deref() {
        alerts.push(format!("Config validation: {err}"));
    }
    if state.repo_status.local_toml_exists && !state.repo_status.local_toml_ignored {
        let s = strings_for(state);
        alerts.push(String::from(s.repo_local_toml_risk));
    }
    for task in &state.tasks {
        if matches!(
            task.state,
            pengj_env_core::supervisor::TaskState::CircuitOpen
                | pengj_env_core::supervisor::TaskState::Failed
        ) {
            alerts.push(format!("Task `{}`: {:?}", task.name, task.state));
        }
    }
    alerts
}

/// 在声明式 [`ViewBuilder`] 上渲染聚合告警详情弹窗（顶部单条聚合条的降级展开目标）。
pub fn draw_aggregated_alerts_declarative(view: &mut ViewBuilder<'_>, state: &UiState) -> bool {
    if !state.aggregated_alerts_open {
        return false;
    }
    let s = strings_for(state);
    let alerts = collect_aggregated_alerts(state);
    let modal = StandardModal::new(NODE_ALERTS_MODAL, ModalSizePreset::Medium)
        .escape_dismissible(true);
    let _ = view.modal(modal, |m| {
        let body_desc = RawNodeDesc::container()
            .column()
            .gap(10.0)
            .width(Dim::fill());
        m.container(mix_key(NODE_ALERTS_MODAL, 1), body_desc, |col| {
            col.text_primary(
                mix_key(NODE_ALERTS_MODAL, 2),
                s.alert_view_all,
                typography::font_size::TITLE,
                600,
            );
            if alerts.is_empty() {
                col.text_muted(
                    mix_key(NODE_ALERTS_MODAL, 3),
                    s.env_no_changes,
                    typography::font_size::BODY,
                );
            } else {
                for (idx, line) in alerts.iter().enumerate() {
                    col.text_primary(
                        mix_key(NODE_ALERTS_MODAL, 10 + idx as u64),
                        line,
                        typography::font_size::BODY,
                        400,
                    );
                }
            }
            let close_btn = ButtonDesc::label(s.action_close)
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Md);
            col.button(NODE_ALERTS_MODAL_CLOSE, close_btn);
        });
    });
    true
}

/// 为 `#220` 预留的业务弹窗声明式渲染槽位（旧 YAML 导入 / 仓库绑定 / 自定义提交推送）。
///
/// `#220` 可直接填充本函数内部渲染逻辑而无需修改 `window.rs`。
pub fn draw_page_modals_slot(view: &mut ViewBuilder<'_>, state: &UiState) -> bool {
    let _ = (view, state);
    false
}
