//! 应用启动器（App Shims）页（由 `#219` 原样迁出，供 `#220` 零冲突接管重构）。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;

use crate::scene::{InfoCardRow, draw_info_cards};
use crate::state::UiState;

/// 绘制 `App Shims` 视图（支持垂直滚动）。
pub fn draw_shims_page(state: &UiState, body_rect: Rect, scroll_y: f32, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<InfoCardRow> = Vec::new();
    match &state.shims_preview {
        Some(preview) => {
            rows.push(InfoCardRow::card(
                "App Shims Summary",
                &preview.summary,
                format!("{} items", preview.item_count),
                FluentIcon::AllApps,
            ));
            if preview.lines.is_empty() {
                rows.push(InfoCardRow::card(
                    "No Portable Apps Discovered",
                    "Declare `[shims] roots = [...]` in config.toml to enable PE-aware scanning.",
                    "",
                    FluentIcon::Folder,
                ));
            } else {
                for (idx, line) in preview.lines.iter().enumerate() {
                    rows.push(InfoCardRow::card(
                        format!("Shim #{}", idx + 1),
                        line,
                        if preview.dry_run { "Preview" } else { "Synced" },
                        FluentIcon::Rocket,
                    ));
                }
            }
            for warn in &preview.warnings {
                rows.push(InfoCardRow::warning("Shim Warning", warn));
            }
        }
        None => {
            rows.push(InfoCardRow::card(
                "PE-Aware App Shims",
                "Click Scan Apps for PE-aware discovery scores or Preview Sync for incremental diff.",
                "",
                FluentIcon::AllApps,
            ));
        }
    }
    draw_info_cards(&rows, body_rect, scroll_y, canvas);
}
