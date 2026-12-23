//! 环境变量同步页（Balanced 工具栏 + Compact 差异检视）。
//!
//! - 严格复用 `unbound-ui` 标准控件（`SettingsCardDesc`、`SettingsExpanderDesc`、`BadgeDesc`、`AlertDesc`）；
//! - 固定宽度动作徽标列（`ADD` / `UPDATE` / `PATH` / `DEL-SHADOW`），对齐实体名左基线；
//! - `🔴 env-path-segment-diff-viewer` 安全降级：使用原生 `SettingsExpanderDesc` 堆叠展示
//!   `Before:` / `After:` 等宽对比文本行与复制提示，杜绝未经授权的自定义绘制；
//! - 全部面向用户文案通过 `strings_for(state)` 从 7 语种 TOML 读取，支持 `scroll_y` 垂直滚动。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::badge::{BadgeDesc, BadgeVariant};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::settings_expander::{
    SettingsExpanderDesc, SettingsExpanderItem, SettingsExpanderState,
};

use crate::scene::{
    BANNER_HEIGHT, HitAction, HitTarget, INFO_ROW_HEIGHT, NODE_INFO_ROW_BASE, ROW_GAP, strings_for,
};
use crate::state::{EnvChangeKindFilter, ScopeFilter, UiState};

/// 动作徽标固定槽位宽度（像素），确保所有差异行的左基线严格对齐。
const ENV_BADGE_WIDTH: f32 = 88.0;
const ENV_BADGE_HEIGHT: f32 = 22.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEnvDiff {
    kind: EnvChangeKindFilter,
    badge_label: &'static str,
    badge_variant: BadgeVariant,
    scope_tag: String,
    key_name: String,
    before: Option<String>,
    after: Option<String>,
    raw: String,
}

impl ParsedEnvDiff {
    fn matches_filters(&self, scope: ScopeFilter, kind: EnvChangeKindFilter) -> bool {
        let scope_ok = match scope {
            ScopeFilter::All => true,
            ScopeFilter::User => self.scope_tag.eq_ignore_ascii_case("user"),
            ScopeFilter::System => self.scope_tag.eq_ignore_ascii_case("system"),
        };
        let kind_ok = kind == EnvChangeKindFilter::All || self.kind == kind;
        scope_ok && kind_ok
    }
}

fn parse_env_diff_line(raw: &str) -> ParsedEnvDiff {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    let (kind, badge_label, badge_variant) = if upper.starts_with("[ADD]") {
        (EnvChangeKindFilter::Add, "ADD", BadgeVariant::Success)
    } else if upper.starts_with("[PATH]") || upper.starts_with("[UPDATEPATH]") {
        (
            EnvChangeKindFilter::UpdatePath,
            "PATH",
            BadgeVariant::Warning,
        )
    } else if upper.starts_with("[DEL") || upper.starts_with("[REMOVE") {
        (
            EnvChangeKindFilter::RemoveShadow,
            "DEL-SHADOW",
            BadgeVariant::Error,
        )
    } else {
        (EnvChangeKindFilter::Update, "UPDATE", BadgeVariant::Neutral)
    };

    let mut scope_tag = String::from("all");
    let mut rest = trimmed;
    if let Some(after_kind) = trimmed.strip_prefix('[').and_then(|s| s.split_once(']')) {
        let rem = after_kind.1.trim_start();
        if let Some((sc, tail)) = rem.strip_prefix('[').and_then(|s| s.split_once(']')) {
            scope_tag = sc.trim().to_ascii_lowercase();
            rest = tail.trim();
        } else {
            rest = rem;
        }
    }

    let (key_name, before, after) = if let Some((k, v)) = rest.split_once('=') {
        let key = k.trim().to_owned();
        let val = v.trim();
        if let Some((b, a)) = val.split_once("->") {
            (key, Some(b.trim().to_owned()), Some(a.trim().to_owned()))
        } else if kind == EnvChangeKindFilter::Add {
            (key, Some(String::from("<unset>")), Some(val.to_owned()))
        } else {
            (key, None, Some(val.to_owned()))
        }
    } else {
        (rest.to_owned(), None, None)
    };

    ParsedEnvDiff {
        kind,
        badge_label,
        badge_variant,
        scope_tag,
        key_name,
        before,
        after,
        raw: trimmed.to_owned(),
    }
}

/// 绘制 `Env Sync` 视图（支持类型/作用域筛选、固定宽度徽标列与 `Expander` 前后值展开对比）。
pub fn draw_env_page(state: &UiState, body_rect: Rect, scroll_y: f32, canvas: &mut UiCanvas<'_>) {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut node_idx = 0_u64;

    canvas.push_clip(body_rect);

    // 顶部摘要与旧版 YAML 导入预览入口卡片（Gap #6）
    if let Some(preview) = &state.env_preview {
        let parsed: Vec<ParsedEnvDiff> = preview
            .lines
            .iter()
            .map(|l| parse_env_diff_line(l))
            .filter(|d| d.matches_filters(state.env_scope_filter, state.env_kind_filter))
            .collect();

        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            let card =
                SettingsCardDesc::new(rect, format!("{} ({:?})", s.env_title, preview.scope))
                    .with_description(format!(
                        "{} · {}",
                        preview.summary,
                        if preview.dry_run {
                            s.action_preview
                        } else {
                            s.action_apply
                        }
                    ))
                    .with_icon(FluentIcon::EnvVars)
                    .with_action_label(s.env_import_yaml);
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

        if parsed.is_empty() {
            let h = BANNER_HEIGHT + 8.0;
            if y + h >= top && y <= bottom {
                let rect = Rect::new(body_rect.origin.x, y, width, h);
                let alert = AlertDesc::new(rect, Severity::Info, s.env_no_changes);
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
            // 🔴 env-path-segment-diff-viewer 标准控件降级：定宽徽标列 + 原生 Expander 堆叠 Before/After
            for item in &parsed {
                let expanded = state.env_expanded_keys.contains(&item.key_name)
                    || item.kind == EnvChangeKindFilter::UpdatePath;
                let mut expander_items = Vec::new();
                if let Some(before) = &item.before {
                    expander_items.push(
                        SettingsExpanderItem::new(format!("{}: {before}", s.env_before_label))
                            .with_action_label(s.action_copy),
                    );
                }
                if let Some(after) = &item.after {
                    expander_items.push(
                        SettingsExpanderItem::new(format!("{}: {after}", s.env_after_label))
                            .with_action_label(s.action_copy),
                    );
                }
                if expander_items.is_empty() {
                    expander_items.push(
                        SettingsExpanderItem::new(&item.raw).with_action_label(s.action_copy),
                    );
                }

                let probe = SettingsExpanderDesc::new(
                    Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                    &item.key_name,
                )
                .with_description(format!("[{}] {}", item.scope_tag, item.raw))
                .with_icon(FluentIcon::Sync)
                .with_items(expander_items)
                .expanded(expanded);
                let row_h = probe.total_height().max(INFO_ROW_HEIGHT);

                if y + row_h >= top && y <= bottom {
                    let row_rect = Rect::new(body_rect.origin.x, y, width, row_h);
                    let expander = SettingsExpanderDesc::new(row_rect, &item.key_name)
                        .with_description(format!("[{}] {}", item.scope_tag, item.raw))
                        .with_icon(FluentIcon::Sync)
                        .with_items(probe.items.clone())
                        .expanded(expanded);
                    canvas.emit_widget(
                        NODE_INFO_ROW_BASE + node_idx,
                        &expander,
                        row_rect,
                        ControlState::default(),
                        &SettingsExpanderState::new(expanded),
                    );

                    // 定宽动作徽标列（右侧对齐，避免左基线锯齿）
                    let badge_x = (row_rect.origin.x + width - ENV_BADGE_WIDTH - 44.0)
                        .max(row_rect.origin.x + 120.0);
                    let badge_rect = Rect::new(
                        badge_x,
                        row_rect.origin.y + (INFO_ROW_HEIGHT - ENV_BADGE_HEIGHT) * 0.5,
                        ENV_BADGE_WIDTH,
                        ENV_BADGE_HEIGHT,
                    );
                    let badge = BadgeDesc::new(badge_rect, item.badge_label)
                        .variant(item.badge_variant)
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
                let alert = AlertDesc::new(rect, Severity::Warning, s.env_title).with_message(warn);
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
    } else {
        let h = INFO_ROW_HEIGHT;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, h);
            let card =
                SettingsCardDesc::new(rect, format!("{} ({:?})", s.env_title, state.env_scope))
                    .with_description(s.env_preview_button)
                    .with_icon(FluentIcon::EnvVars)
                    .with_action_label(s.env_import_yaml);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &card,
                rect,
                ControlState::default(),
                &SettingsCardState::default(),
            );
        }
    }

    canvas.pop_clip();
}

/// 计算 `Env Sync` 视图内与绘制同源的交互热区（顶部旧 YAML 导入卡片、差异行展开/收起及值复制）。
#[must_use]
pub fn compute_env_hit_targets(state: &UiState, body_rect: Rect, scroll_y: f32) -> Vec<HitTarget> {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut targets = Vec::new();

    if let Some(preview) = &state.env_preview {
        let parsed: Vec<ParsedEnvDiff> = preview
            .lines
            .iter()
            .map(|l| parse_env_diff_line(l))
            .filter(|d| d.matches_filters(state.env_scope_filter, state.env_kind_filter))
            .collect();

        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            targets.push(HitTarget {
                rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                action: HitAction::OpenLegacyYamlModal,
            });
        }
        y += INFO_ROW_HEIGHT + ROW_GAP;

        if parsed.is_empty() {
            let h = BANNER_HEIGHT + 8.0;
            y += h + ROW_GAP;
        } else {
            for item in &parsed {
                let expanded = state.env_expanded_keys.contains(&item.key_name)
                    || item.kind == EnvChangeKindFilter::UpdatePath;
                let mut expander_items = Vec::new();
                let mut copy_values = Vec::new();
                if let Some(before) = &item.before {
                    expander_items.push(
                        SettingsExpanderItem::new(format!("{}: {before}", s.env_before_label))
                            .with_action_label(s.action_copy),
                    );
                    copy_values.push(before.clone());
                }
                if let Some(after) = &item.after {
                    expander_items.push(
                        SettingsExpanderItem::new(format!("{}: {after}", s.env_after_label))
                            .with_action_label(s.action_copy),
                    );
                    copy_values.push(after.clone());
                }
                if expander_items.is_empty() {
                    expander_items.push(
                        SettingsExpanderItem::new(&item.raw).with_action_label(s.action_copy),
                    );
                    copy_values.push(item.raw.clone());
                }

                let probe = SettingsExpanderDesc::new(
                    Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                    &item.key_name,
                )
                .with_description(format!("[{}] {}", item.scope_tag, item.raw))
                .with_icon(FluentIcon::Sync)
                .with_items(expander_items)
                .expanded(expanded);
                let row_h = probe.total_height().max(INFO_ROW_HEIGHT);

                if y + INFO_ROW_HEIGHT >= top && y <= bottom {
                    targets.push(HitTarget {
                        rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
                        action: HitAction::ToggleEnvExpanded(item.key_name.clone()),
                    });
                }
                if expanded {
                    let item_h =
                        ((row_h - INFO_ROW_HEIGHT) / copy_values.len().max(1) as f32).max(24.0);
                    for (i, val) in copy_values.into_iter().enumerate() {
                        let iy = y + INFO_ROW_HEIGHT + (i as f32) * item_h;
                        if iy + item_h >= top && iy <= bottom {
                            targets.push(HitTarget {
                                rect: Rect::new(body_rect.origin.x, iy, width, item_h),
                                action: HitAction::CopyText {
                                    text: val,
                                    feedback: String::from(s.action_copied),
                                },
                            });
                        }
                    }
                }
                y += row_h + ROW_GAP;
            }
        }
        let _ = y;
    } else if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::OpenLegacyYamlModal,
        });
    }

    targets
}
