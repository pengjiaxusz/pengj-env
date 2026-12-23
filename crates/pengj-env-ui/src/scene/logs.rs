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
use unbound_ui::widgets::select::{SelectDesc, SelectState};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::terminal_view::{ConsoleFilter, LogLevel, TerminalViewDesc};

use crate::scene::{
    COMPACT_ROW_HEIGHT, HitAction, HitTarget, NODE_LOG_HEADER, NODE_LOG_SEARCH,
    NODE_LOG_TASK_SELECT, NODE_LOG_TERMINAL, ROW_GAP, strings_for,
};
use crate::state::UiState;

const LOG_SELECT_WIDTH: f32 = 220.0;
const LOG_SELECT_HEIGHT: f32 = 32.0;
const LOG_SELECT_ITEM_HEIGHT: f32 = 32.0;

fn log_task_select_rect(header_rect: Rect) -> Rect {
    let w = LOG_SELECT_WIDTH.min((header_rect.size.x * 0.45).max(120.0));
    let x = header_rect.origin.x + header_rect.size.x - w - 12.0;
    let y = header_rect.origin.y + (header_rect.size.y - LOG_SELECT_HEIGHT) * 0.5;
    Rect::new(x, y, w, LOG_SELECT_HEIGHT)
}

fn log_task_options(state: &UiState) -> (Vec<String>, Option<usize>) {
    let options: Vec<String> = state.tasks.iter().map(|t| t.name.clone()).collect();
    let selected_idx = state
        .selected_task
        .as_deref()
        .and_then(|sel| options.iter().position(|name| name == sel));
    (options, selected_idx)
}

/// 绘制任务日志工作区（Compact 密度，含任务直达 `SelectDesc`、可见搜索框与终端查看器）。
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
        .with_description(format!(
            "{} / {} {}",
            lines.len(),
            s.logs_limit_label,
            state.log_limit
        ))
        .with_icon(FluentIcon::Terminal)
        .with_trailing_width(LOG_SELECT_WIDTH + 20.0)
        .action_icon_visible(false);
    canvas.emit_widget(
        NODE_LOG_HEADER,
        &header_card,
        header_rect,
        ControlState::default(),
        &SettingsCardState::default(),
    );

    // 标准 SelectDesc 任务直达下拉选择器（Gap #5）
    let select_rect = log_task_select_rect(header_rect);
    let (options, selected_idx) = log_task_options(state);
    let select_desc = SelectDesc::new(select_rect, options)
        .with_placeholder(s.nav_tasks)
        .with_viewport(body_rect);
    let select_state = SelectState {
        open: state.log_task_select_open,
        selected: selected_idx,
        highlighted: selected_idx,
    };
    canvas.emit_widget(
        NODE_LOG_TASK_SELECT,
        &select_desc,
        select_rect,
        ControlState::default(),
        &select_state,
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
        .with_placeholder(s.logs_empty_message)
        .with_font_size(12.0);
    canvas.emit_widget(
        NODE_LOG_TERMINAL,
        &terminal,
        term_rect,
        ControlState::default(),
        &state.log_terminal_state,
    );
}

/// 计算日志页与绘制同源的交互热区（任务直达下拉展开/选定、搜索清空）。
#[must_use]
pub fn compute_logs_hit_targets(state: &UiState, body_rect: Rect) -> Vec<HitTarget> {
    let mut targets = Vec::new();
    let header_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(160.0),
        COMPACT_ROW_HEIGHT,
    );
    let select_rect = log_task_select_rect(header_rect);

    // 若任务下拉已展开，优先登记下拉项热区（覆盖在搜索框之上）
    if state.log_task_select_open {
        let (options, _) = log_task_options(state);
        for (idx, name) in options.into_iter().enumerate() {
            let item_rect = Rect::new(
                select_rect.origin.x,
                select_rect.origin.y + select_rect.size.y + (idx as f32) * LOG_SELECT_ITEM_HEIGHT,
                select_rect.size.x,
                LOG_SELECT_ITEM_HEIGHT,
            );
            targets.push(HitTarget {
                rect: item_rect,
                action: HitAction::SelectTask(name),
            });
        }
    }

    targets.push(HitTarget {
        rect: select_rect,
        action: HitAction::ToggleLogTaskSelect,
    });

    if !state.log_query.is_empty() {
        let search_rect = Rect::new(
            body_rect.origin.x,
            header_rect.origin.y + header_rect.size.y + ROW_GAP,
            body_rect.size.x.max(160.0),
            40.0,
        );
        targets.push(HitTarget {
            rect: search_rect,
            action: HitAction::ClearLogQuery,
        });
    }

    targets
}
