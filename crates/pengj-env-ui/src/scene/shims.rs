//! 应用启动器（App Shims）页。
//!
//! - 扫描评分视图（`ShimsViewTab::ScanScores`）与同步差异视图（`ShimsViewTab::SyncDiff`）独立渲染（Gap #9）；
//! - 固定宽度动作/评分徽标列，低分/`0 分` 统一使用 `BadgeVariant::Neutral`（绝不使用蓝标）；
//! - `🔴 shims-inline-score-breakdown-bar` 安全降级：使用中性 `BadgeDesc` 总分 + 单条标准线性
//!   `ProgressDesc` + 原生 `SettingsExpanderDesc` 展开评分依据与完整路径；
//! - 全部面向用户文案通过 `strings_for(state)` 从 7 语种 TOML 读取，支持 `scroll_y` 垂直滚动。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::badge::{BadgeDesc, BadgeVariant};
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::progress::ProgressDesc;
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::settings_expander::{
    SettingsExpanderDesc, SettingsExpanderItem, SettingsExpanderState,
};
use unbound_ui::widgets::spinner::SpinnerState;

use crate::scene::{
    BANNER_HEIGHT, HitAction, HitTarget, INFO_ROW_HEIGHT, NODE_INFO_ROW_BASE, ROW_GAP, strings_for,
};
use crate::state::{ShimsActionFilter, ShimsViewTab, UiState};

const SHIM_BADGE_WIDTH: f32 = 82.0;
const SHIM_BADGE_HEIGHT: f32 = 22.0;
const SHIM_FILTER_BAR_HEIGHT: f32 = 30.0;

fn shims_filter_items(all_label: &str) -> [(ShimsActionFilter, String, f32); 6] {
    [
        (ShimsActionFilter::All, String::from(all_label), 56.0),
        (ShimsActionFilter::Create, String::from("CREATE"), 72.0),
        (ShimsActionFilter::Update, String::from("UPDATE"), 72.0),
        (ShimsActionFilter::Remove, String::from("REMOVE"), 76.0),
        (ShimsActionFilter::Keep, String::from("KEEP"), 60.0),
        (ShimsActionFilter::Skip, String::from("SKIP"), 60.0),
    ]
}

#[derive(Debug, Clone)]
struct ParsedShimLine {
    action: ShimsActionFilter,
    badge_label: &'static str,
    badge_variant: BadgeVariant,
    score: Option<u32>,
    title: String,
    detail: String,
}

fn extract_score(line: &str) -> Option<u32> {
    let lower = line.to_ascii_lowercase();
    for marker in ["score=", "score:", "score "] {
        if let Some(idx) = lower.find(marker) {
            let tail = &line[idx + marker.len()..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(val) = digits.parse::<u32>() {
                return Some(val);
            }
        }
    }
    None
}

fn parse_shim_line(raw: &str) -> ParsedShimLine {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    let (action, badge_label, badge_variant) = if upper.starts_with("[CREATE]") {
        (ShimsActionFilter::Create, "CREATE", BadgeVariant::Success)
    } else if upper.starts_with("[UPDATE]") {
        (ShimsActionFilter::Update, "UPDATE", BadgeVariant::Primary)
    } else if upper.starts_with("[REMOVE]") || upper.starts_with("[DELETE]") {
        (ShimsActionFilter::Remove, "REMOVE", BadgeVariant::Error)
    } else if upper.starts_with("[KEEP]") {
        (ShimsActionFilter::Keep, "KEEP", BadgeVariant::Neutral)
    } else {
        (ShimsActionFilter::Skip, "SKIP", BadgeVariant::Neutral)
    };

    let score = extract_score(trimmed);
    let title = trimmed
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .map_or(trimmed, |(_, rest)| rest.trim())
        .to_owned();

    ParsedShimLine {
        action,
        badge_label,
        badge_variant,
        score,
        title,
        detail: trimmed.to_owned(),
    }
}

/// 绘制 `App Shims` 视图（双视图独立切换、低分中性灰徽标与 `Expander` + `ProgressDesc` 降级）。
pub fn draw_shims_page(state: &UiState, body_rect: Rect, scroll_y: f32, canvas: &mut UiCanvas<'_>) {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut node_idx = 0_u64;

    canvas.push_clip(body_rect);

    let active_tab_label = match state.shims_view_tab {
        ShimsViewTab::ScanScores => s.shims_tab_scan,
        ShimsViewTab::SyncDiff => s.shims_tab_diff,
    };

    if let Some(preview) = &state.shims_preview {
        // 顶部摘要卡片：明确标识当前所处独立视图（ScanScores vs SyncDiff）
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            let card =
                SettingsCardDesc::new(rect, format!("{} · {}", s.shims_title, active_tab_label))
                    .with_description(&preview.summary)
                    .with_icon(FluentIcon::AllApps)
                    .with_action_label(format!("{}", preview.item_count));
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

        if state.shims_view_tab == ShimsViewTab::SyncDiff {
            if y + SHIM_FILTER_BAR_HEIGHT >= top && y <= bottom {
                let mut fx = body_rect.origin.x;
                for (i, (filter, label, w)) in
                    shims_filter_items(s.filter_all).into_iter().enumerate()
                {
                    if fx + w > body_rect.origin.x + width {
                        break;
                    }
                    let btn_rect = Rect::new(fx, y, w, SHIM_FILTER_BAR_HEIGHT);
                    let variant = if state.shims_action_filter == filter {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Subtle
                    };
                    let btn = ButtonDesc::label(label)
                        .variant(variant)
                        .size(ButtonSize::Sm);
                    canvas.emit_widget(
                        NODE_INFO_ROW_BASE + 900 + i as u64,
                        &btn,
                        btn_rect,
                        ControlState::default(),
                        &SpinnerState::default(),
                    );
                    fx += w + 6.0;
                }
            }
            y += SHIM_FILTER_BAR_HEIGHT + ROW_GAP;
        }

        let parsed: Vec<ParsedShimLine> = preview
            .lines
            .iter()
            .map(|l| parse_shim_line(l))
            .filter(|item| match state.shims_view_tab {
                ShimsViewTab::ScanScores => true,
                ShimsViewTab::SyncDiff => {
                    state.shims_action_filter == ShimsActionFilter::All
                        || item.action == state.shims_action_filter
                }
            })
            .collect();

        if parsed.is_empty() {
            let h = BANNER_HEIGHT + 8.0;
            if y + h >= top && y <= bottom {
                let rect = Rect::new(body_rect.origin.x, y, width, h);
                let alert = AlertDesc::new(rect, Severity::Info, active_tab_label)
                    .with_message(s.shims_preview_sync);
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
        } else {
            for item in &parsed {
                let expanded = state.shims_expanded_keys.contains(&item.title);
                let score_val = item.score.unwrap_or(0);
                let (badge_label, badge_variant) = match state.shims_view_tab {
                    ShimsViewTab::ScanScores => {
                        // 低分 / 0 分强制中性灰，绝不使用蓝色 Primary
                        let variant = if score_val == 0 || score_val < 50 {
                            BadgeVariant::Neutral
                        } else if score_val >= 80 {
                            BadgeVariant::Success
                        } else {
                            BadgeVariant::Warning
                        };
                        let label = if item.score.is_some() {
                            s.shims_score_label
                        } else {
                            item.badge_label
                        };
                        (label, variant)
                    }
                    ShimsViewTab::SyncDiff => (item.badge_label, item.badge_variant),
                };

                // 🔴 shims-inline-score-breakdown-bar 标准控件降级：Expander 文本依据 + 可选单条 ProgressBar
                let mut expander_items =
                    vec![SettingsExpanderItem::new(&item.detail).with_action_label(s.action_copy)];
                if let Some(sc) = item.score {
                    expander_items.push(
                        SettingsExpanderItem::new(format!("{}: {sc}/100", s.shims_score_label))
                            .with_action_label(item.badge_label),
                    );
                }

                let probe = SettingsExpanderDesc::new(
                    Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                    &item.title,
                )
                .with_description(&item.detail)
                .with_icon(FluentIcon::Rocket)
                .with_items(expander_items)
                .expanded(expanded);
                let row_h = probe.total_height().max(INFO_ROW_HEIGHT);

                if y + row_h >= top && y <= bottom {
                    let row_rect = Rect::new(body_rect.origin.x, y, width, row_h);
                    let expander = SettingsExpanderDesc::new(row_rect, &item.title)
                        .with_description(&item.detail)
                        .with_icon(FluentIcon::Rocket)
                        .with_items(probe.items.clone())
                        .expanded(expanded);
                    canvas.emit_widget(
                        NODE_INFO_ROW_BASE + node_idx,
                        &expander,
                        row_rect,
                        ControlState::default(),
                        &SettingsExpanderState::new(expanded),
                    );

                    // 在 ScanScores 视图中渲染单条标准线性总分进度条
                    if state.shims_view_tab == ShimsViewTab::ScanScores && item.score.is_some() {
                        let bar_w = 88.0;
                        let bar_x = (row_rect.origin.x + width - SHIM_BADGE_WIDTH - bar_w - 58.0)
                            .max(row_rect.origin.x + 120.0);
                        let bar_rect = Rect::new(
                            bar_x,
                            row_rect.origin.y + (INFO_ROW_HEIGHT - 4.0) * 0.5,
                            bar_w,
                            4.0,
                        );
                        let fraction = (score_val.min(100) as f32) / 100.0;
                        canvas.progress(&ProgressDesc::new(bar_rect).value(fraction));
                    }

                    let badge_text = if state.shims_view_tab == ShimsViewTab::ScanScores {
                        if item.score.is_some() {
                            format!("{score_val}")
                        } else {
                            badge_label.to_owned()
                        }
                    } else {
                        badge_label.to_owned()
                    };
                    let badge_x = (row_rect.origin.x + width - SHIM_BADGE_WIDTH - 44.0)
                        .max(row_rect.origin.x + 120.0);
                    let badge_rect = Rect::new(
                        badge_x,
                        row_rect.origin.y + (INFO_ROW_HEIGHT - SHIM_BADGE_HEIGHT) * 0.5,
                        SHIM_BADGE_WIDTH,
                        SHIM_BADGE_HEIGHT,
                    );
                    let badge = BadgeDesc::new(badge_rect, badge_text)
                        .variant(badge_variant)
                        .subtle_rect();
                    canvas.emit_widget(
                        NODE_INFO_ROW_BASE + 500 + node_idx,
                        &badge,
                        badge_rect,
                        ControlState::default(),
                        &(),
                    );
                }
                node_idx += 1;
                y += row_h + ROW_GAP;
            }
        }

        for warn in &preview.warnings {
            let h = 64.0;
            if y + h >= top && y <= bottom {
                let rect = Rect::new(body_rect.origin.x, y, width, h);
                let alert =
                    AlertDesc::new(rect, Severity::Warning, s.shims_title).with_message(warn);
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
    } else if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, format!("{} · {}", s.shims_title, active_tab_label))
            .with_description(match state.shims_view_tab {
                ShimsViewTab::ScanScores => s.shims_scan_button,
                ShimsViewTab::SyncDiff => s.shims_preview_sync,
            })
            .with_icon(FluentIcon::AllApps)
            .with_action_label(s.shims_scan_button);
        canvas.emit_widget(
            NODE_INFO_ROW_BASE + node_idx,
            &card,
            rect,
            ControlState::default(),
            &SettingsCardState::default(),
        );
    }

    canvas.pop_clip();
}

/// 计算 `App Shims` 视图内与绘制同源的交互热区（扫描、动作筛选与评分/差异行展开）。
#[must_use]
pub fn compute_shims_hit_targets(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
) -> Vec<HitTarget> {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut targets = Vec::new();

    if let Some(preview) = &state.shims_preview {
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            targets.push(HitTarget {
                rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                action: HitAction::ScanShims,
            });
        }
        y += INFO_ROW_HEIGHT + ROW_GAP;

        if state.shims_view_tab == ShimsViewTab::SyncDiff {
            if y + SHIM_FILTER_BAR_HEIGHT >= top && y <= bottom {
                let mut fx = body_rect.origin.x;
                for (filter, _label, w) in shims_filter_items(s.filter_all) {
                    if fx + w > body_rect.origin.x + width {
                        break;
                    }
                    targets.push(HitTarget {
                        rect: Rect::new(fx, y, w, SHIM_FILTER_BAR_HEIGHT),
                        action: HitAction::SetShimsActionFilter(filter),
                    });
                    fx += w + 6.0;
                }
            }
            y += SHIM_FILTER_BAR_HEIGHT + ROW_GAP;
        }

        let parsed: Vec<ParsedShimLine> = preview
            .lines
            .iter()
            .map(|l| parse_shim_line(l))
            .filter(|item| match state.shims_view_tab {
                ShimsViewTab::ScanScores => true,
                ShimsViewTab::SyncDiff => {
                    state.shims_action_filter == ShimsActionFilter::All
                        || item.action == state.shims_action_filter
                }
            })
            .collect();

        for item in &parsed {
            let expanded = state.shims_expanded_keys.contains(&item.title);
            let mut expander_items =
                vec![SettingsExpanderItem::new(&item.detail).with_action_label(s.action_copy)];
            if let Some(sc) = item.score {
                expander_items.push(
                    SettingsExpanderItem::new(format!("{}: {sc}/100", s.shims_score_label))
                        .with_action_label(item.badge_label),
                );
            }
            let probe = SettingsExpanderDesc::new(
                Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                &item.title,
            )
            .with_description(&item.detail)
            .with_icon(FluentIcon::Rocket)
            .with_items(expander_items)
            .expanded(expanded);
            let row_h = probe.total_height().max(INFO_ROW_HEIGHT);

            if y + INFO_ROW_HEIGHT >= top && y <= bottom {
                targets.push(HitTarget {
                    rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                    action: HitAction::ToggleShimsExpanded(item.title.clone()),
                });
            }
            y += row_h + ROW_GAP;
        }
        let _ = y;
    } else if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::ScanShims,
        });
    }

    targets
}
