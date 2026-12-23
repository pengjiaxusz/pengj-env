//! 系统诊断与更新页（Spacious 卡片密度）。
//!
//! - `DescriptionsDesc` 展示宿主平台、能力矩阵与双端 IPC 端点；
//! - 诊断信息摘要一键复制卡片（Gap #19）；
//! - `Service` 离线态排查引导与独立事件/错误历史（Gap #17）；
//! - 统一系统页与设置页的自更新状态展示与受管只读指引（Gap #18）；
//! - 全部面向用户文案通过 `strings_for(state)` 从 7 语种 TOML 读取，支持 `scroll_y` 垂直滚动。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::descriptions::{
    DESCRIPTION_ROW_HEIGHT, DescriptionsDesc, DescriptionsState,
};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::settings_expander::{
    SettingsExpanderDesc, SettingsExpanderItem, SettingsExpanderState,
};

use crate::scene::{
    BANNER_HEIGHT, HitAction, HitTarget, INFO_ROW_HEIGHT, NODE_INFO_ROW_BASE, ROW_GAP, strings_for,
};
use crate::state::UiState;
use crate::updater::unified_update_status_summary;

/// 绘制 `System & Updates` 视图（含诊断摘要复制、Service 离线引导/历史与统一更新状态）。
pub fn draw_system_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let s = strings_for(state);
    let doc = &state.doctor;
    let width = body_rect.size.x.max(240.0);
    let desc_h = (DESCRIPTION_ROW_HEIGHT * 4.0).min(body_rect.size.y);
    let desc_rect = Rect::new(body_rect.origin.x, body_rect.origin.y, width, desc_h);
    let summary =
        DescriptionsDesc::new(desc_rect, format!("{} (v{})", s.system_title, doc.version))
            .columns(2)
            .item("Platform", format!("{} ({})", doc.platform, doc.backend))
            .item(
                "Capabilities",
                format!(
                    "agent={} · service={} · broker={}",
                    doc.supports_user_agent,
                    doc.supports_system_service,
                    doc.supports_elevated_broker
                ),
            )
            .item("Agent IPC", &doc.agent_endpoint)
            .item("Agent", format!("{:?}", state.agent_connection))
            .item("Service IPC", &doc.service_endpoint)
            .item("Service", format!("{:?}", state.service_connection));
    canvas.emit_widget(
        NODE_INFO_ROW_BASE,
        &summary,
        desc_rect,
        ControlState::default(),
        &DescriptionsState::new(),
    );

    let rest_y = desc_rect.origin.y + desc_rect.size.y + ROW_GAP;
    let rest_h = (body_rect.origin.y + body_rect.size.y - rest_y).max(0.0);
    if rest_h <= 0.0 {
        return;
    }
    let rest_rect = Rect::new(body_rect.origin.x, rest_y, width, rest_h);
    let top = rest_rect.origin.y;
    let bottom = rest_rect.origin.y + rest_rect.size.y;
    let mut y = rest_rect.origin.y - scroll_y.max(0.0);
    let mut node_idx = 1_u64;

    canvas.push_clip(rest_rect);

    // 1. 诊断信息摘要一键复制卡片（Gap #19）
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(rest_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, s.system_copy_diagnostics)
            .with_description(format!(
                "v{} · {} · Agent={:?} · Service={:?}",
                doc.version, doc.platform, state.agent_connection, state.service_connection
            ))
            .with_icon(FluentIcon::Copy)
            .with_action_label(s.action_copy);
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

    // 2. Service 独离线态排查引导（当全局离线横幅已显示时不再重复发声，遵循单一发声层原则）
    if !state.service_online() && !state.offline_fallback {
        let h = BANNER_HEIGHT + 12.0;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(rest_rect.origin.x, y, width, h);
            let alert = AlertDesc::new(rect, Severity::Warning, s.status_offline)
                .with_message(&doc.service_endpoint);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &alert,
                rect,
                ControlState::default(),
                &Default::default(),
            );
        }
        node_idx += 1;
        y += h + ROW_GAP;
    }

    // 3. 统一更新状态卡片与受管只读指引（Gap #18）
    let channel = format!("{:?}", state.settings.builtin().updates.channel);
    let unified_summary = unified_update_status_summary(
        &doc.version,
        &channel,
        state.settings.builtin().updates.auto_check,
        state.settings.builtin().updates.apply_on_exit,
        state.update_banner_managed_readonly,
        s.system_managed_readonly_hint,
    );
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(rest_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, s.system_check_update)
            .with_description(unified_summary)
            .with_icon(FluentIcon::Download)
            .with_action_label(if state.update_banner_managed_readonly {
                s.badge_read_only
            } else {
                s.action_details
            });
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

    if state.update_banner_managed_readonly {
        let h = BANNER_HEIGHT + 8.0;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(rest_rect.origin.x, y, width, h);
            let alert = AlertDesc::new(rect, Severity::Info, s.system_managed_readonly_hint);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &alert,
                rect,
                ControlState::default(),
                &Default::default(),
            );
        }
        node_idx += 1;
        y += h + ROW_GAP;
    }

    if let Some(update) = &state.update_status {
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(rest_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            if update.update_available {
                let alert = AlertDesc::new(
                    rect,
                    Severity::Warning,
                    format!(
                        "{}: {} -> {}",
                        s.banner_available_prefix, update.current, update.latest
                    ),
                )
                .with_message(&update.release_url);
                canvas.emit_widget(
                    NODE_INFO_ROW_BASE + node_idx,
                    &alert,
                    rect,
                    ControlState::default(),
                    &Default::default(),
                );
            } else {
                let card = SettingsCardDesc::new(rect, s.system_check_update)
                    .with_description(format!("{} -> {}", update.current, update.latest))
                    .with_icon(FluentIcon::Check)
                    .with_action_label(s.status_online);
                canvas.emit_widget(
                    NODE_INFO_ROW_BASE + node_idx,
                    &card,
                    rect,
                    ControlState::default(),
                    &SettingsCardState::default(),
                );
            }
        }
        node_idx += 1;
        y += INFO_ROW_HEIGHT + ROW_GAP;
    }

    if let Some(preview) = &state.update_preview {
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(rest_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            let card = SettingsCardDesc::new(rect, s.banner_action_update)
                .with_description(preview)
                .with_icon(FluentIcon::Download);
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

    // 4. Service 独立事件与错误历史（Gap #17）
    if !state.service_feedback_history.is_empty() {
        let items: Vec<SettingsExpanderItem> = state
            .service_feedback_history
            .iter()
            .rev()
            .map(SettingsExpanderItem::new)
            .collect();
        let probe = SettingsExpanderDesc::new(
            Rect::new(rest_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            format!(
                "{} ({})",
                s.system_service_history,
                state.service_feedback_history.len()
            ),
        )
        .with_icon(FluentIcon::Info)
        .with_items(items.clone())
        .expanded(true);
        let h = probe.total_height().max(INFO_ROW_HEIGHT);
        if y + h >= top && y <= bottom {
            let rect = Rect::new(rest_rect.origin.x, y, width, h);
            let expander = SettingsExpanderDesc::new(
                rect,
                format!(
                    "{} ({})",
                    s.system_service_history,
                    state.service_feedback_history.len()
                ),
            )
            .with_icon(FluentIcon::Info)
            .with_items(items)
            .expanded(true);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &expander,
                rect,
                ControlState::default(),
                &SettingsExpanderState::new(true),
            );
        }
    }

    canvas.pop_clip();
}

/// 计算 `System & Updates` 视图内与绘制同源的交互热区（诊断信息复制、检查更新）。
#[must_use]
pub fn compute_system_hit_targets(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
) -> Vec<HitTarget> {
    let width = body_rect.size.x.max(240.0);
    let desc_h = (DESCRIPTION_ROW_HEIGHT * 4.0).min(body_rect.size.y);
    let rest_y = body_rect.origin.y + desc_h + ROW_GAP;
    let rest_h = (body_rect.origin.y + body_rect.size.y - rest_y).max(0.0);
    if rest_h <= 0.0 {
        return Vec::new();
    }

    let top = rest_y;
    let bottom = rest_y + rest_h;
    let mut y = rest_y - scroll_y.max(0.0);
    let mut targets = Vec::new();

    // 1. 诊断信息摘要一键复制卡片
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::CopyDiagnostics,
        });
    }
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 2. Service 独离线态排查引导（与绘制保持同源偏移）
    if !state.service_online() && !state.offline_fallback {
        y += BANNER_HEIGHT + 12.0 + ROW_GAP;
    }

    // 3. 统一更新状态卡片
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::CheckUpdate,
        });
    }

    targets
}
