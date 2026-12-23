//! 环境变量同步页（由 `#219` 原样迁出，供 `#220` 零冲突接管重构）。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;

use crate::scene::{InfoCardRow, draw_info_cards};
use crate::state::UiState;

/// 绘制 `Env Sync` 视图（支持垂直滚动）。
pub fn draw_env_page(state: &UiState, body_rect: Rect, scroll_y: f32, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<InfoCardRow> = Vec::new();
    match &state.env_preview {
        Some(preview) => {
            rows.push(InfoCardRow::card(
                format!("Environment Plan ({:?})", preview.scope),
                &preview.summary,
                format!("{} changes", preview.change_count),
                FluentIcon::EnvVars,
            ));
            if preview.lines.is_empty() {
                rows.push(InfoCardRow::card(
                    "In Sync",
                    "Environment variables and PATH are already in sync.",
                    "0 diff",
                    FluentIcon::Check,
                ));
            } else {
                for (idx, line) in preview.lines.iter().enumerate() {
                    rows.push(InfoCardRow::card(
                        format!("Change #{}", idx + 1),
                        line,
                        if preview.dry_run { "Plan" } else { "Synced" },
                        FluentIcon::Sync,
                    ));
                }
            }
            for warn in &preview.warnings {
                rows.push(InfoCardRow::warning("Environment Warning", warn));
            }
        }
        None => {
            rows.push(InfoCardRow::card(
                format!("Scope: {:?}", state.env_scope),
                "Click Preview Plan to inspect [env] changes or Sync Env to apply.",
                "",
                FluentIcon::EnvVars,
            ));
        }
    }
    draw_info_cards(&rows, body_rect, scroll_y, canvas);
}
