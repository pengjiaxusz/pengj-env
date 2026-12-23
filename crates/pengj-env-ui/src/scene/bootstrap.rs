//! 开机引导（Bootstrap）页（由 `#219` 原样迁出，供 `#220` 零冲突接管重构）。

use pengj_env_core::bootstrap::BootstrapMode;
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;

use crate::scene::{InfoCardRow, draw_info_cards};
use crate::state::UiState;

/// 绘制 `Bootstrap` 视图（支持垂直滚动）。
pub fn draw_bootstrap_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let mode_label = match state.bootstrap_mode {
        BootstrapMode::User => "User (scheduled task / user unit)",
        BootstrapMode::System => "System (Windows Service / system unit)",
        BootstrapMode::Both => "Both (User + System)",
    };
    let mut rows: Vec<InfoCardRow> = vec![InfoCardRow::card(
        format!("Selected Mode: {}", state.bootstrap_mode.as_str()),
        format!("{mode_label} · Install registers only; click Start to run"),
        state.bootstrap_mode.as_str(),
        FluentIcon::Package,
    )];

    if let Some(st) = &state.bootstrap_status {
        let user_state = match (st.user.installed, st.user.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        let sys_state = match (st.system.installed, st.system.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        rows.push(InfoCardRow::card(
            format!("User Mode ({})", st.user.unit_name),
            user_state,
            if st.user.running {
                "Running"
            } else {
                "Stopped"
            },
            FluentIcon::User,
        ));
        rows.push(InfoCardRow::card(
            format!("System Mode ({})", st.system.unit_name),
            sys_state,
            if st.system.running {
                "Running"
            } else {
                "Stopped"
            },
            FluentIcon::Shield,
        ));
    }

    if let Some(preview) = &state.bootstrap_preview {
        for (idx, line) in preview.lines.iter().enumerate() {
            rows.push(InfoCardRow::card(
                format!("Preview #{}", idx + 1),
                line,
                if preview.dry_run {
                    "Dry-Run"
                } else {
                    "Applied"
                },
                FluentIcon::FileText,
            ));
        }
    } else if state.bootstrap_steps.is_empty() {
        rows.push(InfoCardRow::card(
            "Bootstrap Actions",
            "Click Preview to inspect actions, Install to register, and Start to launch.",
            "",
            FluentIcon::Info,
        ));
    } else {
        for (i, step) in state.bootstrap_steps.iter().enumerate() {
            rows.push(InfoCardRow::card(
                format!("Step #{}: {}", i + 1, step.name),
                &step.detail,
                "",
                FluentIcon::Rocket,
            ));
        }
    }

    draw_info_cards(&rows, body_rect, scroll_y, canvas);
}
