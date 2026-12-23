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
use unbound_ui::math::Rect;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::text_input::{TextInputDesc, ValidationState};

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
        confirm.target_label_localized(&s),
        confirm.prompt_label_localized(&s),
        s.confirm_dialog_hint
    );
    let op_key = confirm.pending_op_key();
    let busy = state.is_op_pending(&op_key);
    let confirm_label = if busy {
        s.action_busy
    } else {
        s.action_confirm
    };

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
    let s = strings_for(state);
    let mut alerts = Vec::new();
    if let Some(err) = state.config_overview.validation_error.as_deref() {
        alerts.push(format!("{}: {err}", s.config_validate));
    }
    if state.repo_status.local_toml_exists && !state.repo_status.local_toml_ignored {
        alerts.push(String::from(s.repo_local_toml_risk));
    }
    for task in &state.tasks {
        if matches!(
            task.state,
            pengj_env_core::supervisor::TaskState::CircuitOpen
                | pengj_env_core::supervisor::TaskState::Failed
        ) {
            alerts.push(format!("{} `{}`: {:?}", s.nav_tasks, task.name, task.state));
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
    let modal = StandardModal::new(NODE_ALERTS_MODAL, ModalSizePreset::Md).escape_dismissible(true);
    let _ = view.modal(modal, |m| {
        let body_desc = RawNodeDesc::container()
            .column()
            .gap(10.0)
            .width(Dim::percent(100.0));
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

/// 旧版 YAML 导入预览弹窗根键。
pub const NODE_YAML_MODAL: u64 = 0x7A31_0001;
/// 旧版 YAML 导入预览弹窗取消按钮键。
pub const NODE_YAML_MODAL_CANCEL: u64 = 0x7A31_0002;
/// 旧版 YAML 导入预览弹窗转换按钮键。
pub const NODE_YAML_MODAL_CONVERT: u64 = 0x7A31_0003;
/// 旧版 YAML 导入预览弹窗复制 TOML 按钮键。
pub const NODE_YAML_MODAL_COPY: u64 = 0x7A31_0004;

/// 配置仓库绑定弹窗根键。
pub const NODE_REPO_BIND_MODAL: u64 = 0xB14D_0001;
/// 配置仓库绑定弹窗取消按钮键。
pub const NODE_REPO_BIND_MODAL_CANCEL: u64 = 0xB14D_0002;
/// 配置仓库绑定弹窗提交按钮键。
pub const NODE_REPO_BIND_MODAL_SUBMIT: u64 = 0xB14D_0003;
/// 配置仓库绑定弹窗目标地址输入框键。
pub const NODE_REPO_BIND_TARGET_INPUT: u64 = 0xB14D_0004;
/// 配置仓库绑定弹窗分支输入框键。
pub const NODE_REPO_BIND_BRANCH_INPUT: u64 = 0xB14D_0005;

/// 配置仓库推送提交消息弹窗根键。
pub const NODE_REPO_PUSH_MODAL: u64 = 0x9054_0001;
/// 配置仓库推送弹窗取消按钮键。
pub const NODE_REPO_PUSH_MODAL_CANCEL: u64 = 0x9054_0002;
/// 配置仓库推送弹窗预览按钮键。
pub const NODE_REPO_PUSH_MODAL_PREVIEW: u64 = 0x9054_0003;
/// 配置仓库推送弹窗确认推送按钮键。
pub const NODE_REPO_PUSH_MODAL_SUBMIT: u64 = 0x9054_0004;

/// 渲染 `#220` 页面专属业务弹窗槽位（旧 YAML 导入 / 仓库绑定 / 自定义提交推送）。
///
/// 全部弹窗采用标准 `StandardModal`、`escape_dismissible(true)` 与显式「取消」按钮，
/// 校验失败时原样保留用户输入并在内联 `AlertDesc` 提示原因。
pub fn draw_page_modals_slot(view: &mut ViewBuilder<'_>, state: &UiState) -> bool {
    let s = strings_for(state);
    let mut rendered = false;

    if let Some(yaml_state) = state.legacy_yaml_modal.as_ref() {
        let modal =
            StandardModal::new(NODE_YAML_MODAL, ModalSizePreset::Lg).escape_dismissible(true);
        let _ = view.modal(modal, |m| {
            let body_desc = RawNodeDesc::container()
                .column()
                .gap(10.0)
                .width(Dim::percent(100.0));
            m.container(mix_key(NODE_YAML_MODAL, 1), body_desc, |col| {
                col.text_primary(
                    mix_key(NODE_YAML_MODAL, 2),
                    s.yaml_modal_title,
                    typography::font_size::TITLE,
                    600,
                );
                let input = TextInputDesc::new(Rect::ZERO)
                    .with_accessible_name(s.env_import_yaml)
                    .with_value(&yaml_state.input)
                    .with_validation(if yaml_state.error.is_some() {
                        ValidationState::Error
                    } else {
                        ValidationState::None
                    });
                col.text_input_fill(mix_key(NODE_YAML_MODAL, 3), input);

                if let Some(err) = yaml_state.error.as_deref() {
                    let alert = AlertDesc::new(Rect::ZERO, Severity::Error, err);
                    col.alert(mix_key(NODE_YAML_MODAL, 4), alert);
                }
                if let Some(toml_out) = yaml_state.preview_toml.as_deref() {
                    col.text_primary(
                        mix_key(NODE_YAML_MODAL, 5),
                        toml_out,
                        typography::font_size::BODY,
                        400,
                    );
                }

                let row_desc = RawNodeDesc::container()
                    .row()
                    .gap(8.0)
                    .width(Dim::percent(100.0));
                col.container(mix_key(NODE_YAML_MODAL, 6), row_desc, |row| {
                    row.button(
                        NODE_YAML_MODAL_CANCEL,
                        ButtonDesc::label(s.banner_action_cancel)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Md),
                    );
                    if yaml_state.preview_toml.is_some() {
                        row.button(
                            NODE_YAML_MODAL_COPY,
                            ButtonDesc::label(s.yaml_modal_copy_toml)
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Md),
                        );
                    }
                    row.button(
                        NODE_YAML_MODAL_CONVERT,
                        ButtonDesc::label(s.yaml_modal_convert)
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Md),
                    );
                });
            });
        });
        rendered = true;
    }

    if let Some(bind_state) = state.repo_bind_modal.as_ref() {
        let modal =
            StandardModal::new(NODE_REPO_BIND_MODAL, ModalSizePreset::Md).escape_dismissible(true);
        let _ = view.modal(modal, |m| {
            let body_desc = RawNodeDesc::container()
                .column()
                .gap(10.0)
                .width(Dim::percent(100.0));
            m.container(mix_key(NODE_REPO_BIND_MODAL, 1), body_desc, |col| {
                col.text_primary(
                    mix_key(NODE_REPO_BIND_MODAL, 2),
                    s.repo_bind,
                    typography::font_size::TITLE,
                    600,
                );
                let target_input = TextInputDesc::new(Rect::ZERO)
                    .with_accessible_name(s.repo_title)
                    .with_placeholder(s.repo_bind_url_placeholder)
                    .with_value(&bind_state.target)
                    .with_validation(if bind_state.error.is_some() {
                        ValidationState::Error
                    } else {
                        ValidationState::None
                    });
                col.text_input_fill(NODE_REPO_BIND_TARGET_INPUT, target_input);

                let branch_input = TextInputDesc::new(Rect::ZERO)
                    .with_accessible_name(s.repo_bind_branch_label)
                    .with_value(&bind_state.branch);
                col.text_input_fill(NODE_REPO_BIND_BRANCH_INPUT, branch_input);

                if let Some(err) = bind_state.error.as_deref() {
                    let display_err = if err.to_ascii_lowercase().contains("credential") {
                        s.repo_credentials_rejected
                    } else {
                        err
                    };
                    let alert = AlertDesc::new(Rect::ZERO, Severity::Error, display_err);
                    col.alert(mix_key(NODE_REPO_BIND_MODAL, 5), alert);
                }

                let row_desc = RawNodeDesc::container()
                    .row()
                    .gap(8.0)
                    .width(Dim::percent(100.0));
                col.container(mix_key(NODE_REPO_BIND_MODAL, 6), row_desc, |row| {
                    row.button(
                        NODE_REPO_BIND_MODAL_CANCEL,
                        ButtonDesc::label(s.banner_action_cancel)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Md),
                    );
                    row.button(
                        NODE_REPO_BIND_MODAL_SUBMIT,
                        ButtonDesc::label(if bind_state.dry_run {
                            s.action_preview
                        } else {
                            s.repo_bind
                        })
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Md),
                    );
                });
            });
        });
        rendered = true;
    }

    if let Some(push_state) = state.repo_push_modal.as_ref() {
        let modal =
            StandardModal::new(NODE_REPO_PUSH_MODAL, ModalSizePreset::Md).escape_dismissible(true);
        let _ = view.modal(modal, |m| {
            let body_desc = RawNodeDesc::container()
                .column()
                .gap(10.0)
                .width(Dim::percent(100.0));
            m.container(mix_key(NODE_REPO_PUSH_MODAL, 1), body_desc, |col| {
                col.text_primary(
                    mix_key(NODE_REPO_PUSH_MODAL, 2),
                    s.repo_push,
                    typography::font_size::TITLE,
                    600,
                );
                if state.repo_status.local_toml_exists && !state.repo_status.local_toml_ignored {
                    let risk_alert =
                        AlertDesc::new(Rect::ZERO, Severity::Error, s.repo_local_toml_risk);
                    col.alert(mix_key(NODE_REPO_PUSH_MODAL, 3), risk_alert);
                }
                if !state.repo_status.dirty_files.is_empty() {
                    col.text_muted(
                        mix_key(NODE_REPO_PUSH_MODAL, 4),
                        format!(
                            "{}: {}",
                            s.repo_dirty_files,
                            state.repo_status.dirty_files.join(", ")
                        ),
                        typography::font_size::CAPTION,
                    );
                }
                let msg_input = TextInputDesc::new(Rect::ZERO)
                    .with_accessible_name(s.repo_push_message_label)
                    .with_value(&push_state.commit_message)
                    .with_validation(if push_state.error.is_some() {
                        ValidationState::Error
                    } else {
                        ValidationState::None
                    });
                col.text_input_fill(mix_key(NODE_REPO_PUSH_MODAL, 5), msg_input);

                if let Some(err) = push_state.error.as_deref() {
                    let alert = AlertDesc::new(Rect::ZERO, Severity::Error, err);
                    col.alert(mix_key(NODE_REPO_PUSH_MODAL, 6), alert);
                }

                let row_desc = RawNodeDesc::container()
                    .row()
                    .gap(8.0)
                    .width(Dim::percent(100.0));
                col.container(mix_key(NODE_REPO_PUSH_MODAL, 7), row_desc, |row| {
                    row.button(
                        NODE_REPO_PUSH_MODAL_CANCEL,
                        ButtonDesc::label(s.banner_action_cancel)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Md),
                    );
                    row.button(
                        NODE_REPO_PUSH_MODAL_PREVIEW,
                        ButtonDesc::label(s.repo_preview_push)
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Md),
                    );
                    row.button(
                        NODE_REPO_PUSH_MODAL_SUBMIT,
                        ButtonDesc::label(s.repo_push)
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Md),
                    );
                });
            });
        });
        rendered = true;
    }

    rendered
}
