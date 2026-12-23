//! 任务日志页（Compact 密度）。
//!
//! 包含：
//! - 任务直达信息头卡片（`NODE_LOG_HEADER`）；
//! - 常驻关键字搜索输入框（`NODE_LOG_SEARCH`，由 `window.rs` 路由键盘文本输入与退格）；
//! - `TerminalViewDesc`（`NODE_LOG_TERMINAL = 5001`）等宽日志查看器（支持 ANSI 着色与 `\r` 原地覆写）。

use std::sync::Arc;

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::terminal_view::{ConsoleFilter, LogLevel, TerminalViewDesc};

use crate::scene::{
    COMPACT_ROW_HEIGHT, NODE_LOG_HEADER, NODE_LOG_SEARCH, NODE_LOG_TERMINAL, ROW_GAP, strings_for,
};
use crate::state::UiState;

/// 绘制任务日志工作区（Compact 密度，含可见搜索框与终端查看器）。
pub fn draw_logs_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let s = strings_for(state);
    let lines = state.filtered_logs();
    let selected = state.selected_task.as_deref().unwrap_or(s.value_not_loaded);

    let header_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(160.0),
        COMPACT_ROW_HEIGHT,
    );
    let header_card = SettingsCardDesc::new(header_rect, format!("{}: {selected}", s.logs_title))
        .with_icon(FluentIcon::Terminal)
        .with_action_label(format!(
            "{} / {} {}",
            lines.len(),
            s.logs_limit_label,
            state.log_limit
        ));
    canvas.emit_widget(
        NODE_LOG_HEADER,
        &header_card,
        header_rect,
        ControlState::default(),
        &SettingsCardState::default(),
    );

    // 常驻关键字搜索输入框（直接展示当前查询词或占位提示，键盘输入直连 state.log_query）
    let search_y = header_rect.origin.y + header_rect.size.y + ROW_GAP;
    let search_h = 40.0;
    let search_rect = Rect::new(
        body_rect.origin.x,
        search_y,
        body_rect.size.x.max(160.0),
        search_h,
    );
    let search_text = if state.log_query.is_empty() {
        String::from(s.logs_search_placeholder)
    } else {
        format!("{}: {}", s.logs_search_placeholder, state.log_query)
    };
    let search_card = SettingsCardDesc::new(search_rect, search_text)
        .with_icon(FluentIcon::Search)
        .with_action_label(if state.log_query.is_empty() {
            ""
        } else {
            s.action_clear
        })
        .click_enabled(true)
        .action_icon_visible(false);
    canvas.emit_widget(
        NODE_LOG_SEARCH,
        &search_card,
        search_rect,
        ControlState::default(),
        &SettingsCardState::default(),
    );

    let term_y = search_rect.origin.y + search_rect.size.y + ROW_GAP;
    let term_h = (body_rect.origin.y + body_rect.size.y - term_y).max(80.0);
    let term_rect = Rect::new(
        body_rect.origin.x,
        term_y,
        body_rect.size.x.max(160.0),
        term_h,
    );

    let filter = if state.logs_errors_only {
        ConsoleFilter {
            min_level: LogLevel::Warn,
            ..ConsoleFilter::show_all()
        }
    } else {
        ConsoleFilter::show_all()
    };
    let terminal = TerminalViewDesc::new(term_rect)
        .with_buffer(Arc::clone(&state.log_buffer))
        .with_filter(filter)
        .with_search_query(state.log_query.clone())
        .with_placeholder(s.logs_empty_message);
    canvas.emit_widget(
        NODE_LOG_TERMINAL,
        &terminal,
        term_rect,
        ControlState::default(),
        &state.log_terminal_state,
    );
}
