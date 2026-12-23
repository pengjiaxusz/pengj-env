//! 系统诊断与更新页（由 `#219` 原样迁出，供 `#220` 零冲突接管重构）。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::descriptions::{
    DESCRIPTION_ROW_HEIGHT, DescriptionsDesc, DescriptionsState,
};

use crate::scene::{InfoCardRow, NODE_INFO_ROW_BASE, ROW_GAP, draw_info_cards};
use crate::state::UiState;

/// 绘制 `System & Updates` 视图（支持垂直滚动）。
pub fn draw_system_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let doc = &state.doctor;
    let desc_h = DESCRIPTION_ROW_HEIGHT * 4.0;
    let desc_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(240.0),
        desc_h.min(body_rect.size.y),
    );
    let summary =
        DescriptionsDesc::new(desc_rect, format!("System Diagnostics (v{})", doc.version))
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
            .item("Agent Status", format!("{:?}", state.agent_connection))
            .item("Service IPC", &doc.service_endpoint)
            .item("Service Status", format!("{:?}", state.service_connection));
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
    let rest_rect = Rect::new(body_rect.origin.x, rest_y, body_rect.size.x, rest_h);

    let mut rows: Vec<InfoCardRow> = vec![InfoCardRow::card(
        "Unified Updater & Settings",
        format!(
            "Version: v{} · Channel: {:?} · Auto-check: {} · Apply on exit: {}",
            doc.version,
            state.settings.builtin().updates.channel,
            state.settings.builtin().updates.auto_check,
            state.settings.builtin().updates.apply_on_exit
        ),
        "Settings -> Updates",
        FluentIcon::Download,
    )];
    if let Some(update) = &state.update_status {
        if update.update_available {
            rows.push(InfoCardRow::warning(
                format!("Update Available: {} -> {}", update.current, update.latest),
                &update.release_url,
            ));
        } else {
            rows.push(InfoCardRow::card(
                "Up to Date",
                format!("Current {} (latest {})", update.current, update.latest),
                "Latest",
                FluentIcon::Check,
            ));
        }
    }
    if let Some(preview) = &state.update_preview {
        rows.push(InfoCardRow::card(
            "Update Result",
            preview,
            "",
            FluentIcon::Download,
        ));
    }

    draw_info_cards(&rows, rest_rect, scroll_y, canvas);
}
