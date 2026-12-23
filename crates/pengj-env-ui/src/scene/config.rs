//! 配置校验、启动计划与配置仓库同步页。
//!
//! - 明确保持声明式 TOML 只读不回写语义（Gap #11）；
//! - 展示启动计划的 `after` 依赖链与 `source_label` 来源分片；
//! - 为配置目录与状态目录提供复制与打开操作标签（Gap #12）；
//! - Repo Sync 区域展示 `Bind` 入口、对称 `Preview Pull` / `Preview Push`、`dirty_files` 脏文件清单，
//!   以及 `local.toml` 未被忽略时的独立高危 `AlertDesc` 警示（Gap #13 / #14）。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::widgets::ControlState;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::settings_card::{SettingsCardDesc, SettingsCardState};
use unbound_ui::widgets::settings_expander::{
    SettingsExpanderDesc, SettingsExpanderItem, SettingsExpanderState,
};

use crate::scene::{
    BANNER_HEIGHT, HitAction, HitTarget, INFO_ROW_HEIGHT, NODE_INFO_ROW_BASE, ROW_GAP, strings_for,
};
use crate::state::UiState;

/// 绘制 `Config & Plan` 与 `Repo Sync` 视图（支持垂直滚动）。
pub fn draw_config_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let s = strings_for(state);
    let top = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(220.0);
    let mut y = body_rect.origin.y - scroll_y.max(0.0);
    let mut node_idx = 0_u64;

    canvas.push_clip(body_rect);

    // 1. 只读配置校验状态卡片（声明式 TOML 只读不回写）
    if let Some(err) = state.config_overview.validation_error.as_deref() {
        let h = 64.0;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, h);
            let alert = AlertDesc::new(rect, Severity::Error, s.config_validate).with_message(err);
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
        let summary = state
            .validation_summary
            .as_deref()
            .unwrap_or(s.badge_read_only);
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            let card = SettingsCardDesc::new(rect, s.config_validate)
                .with_description(summary)
                .with_icon(FluentIcon::Check)
                .with_action_label(s.badge_read_only);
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

    // 2. `local.toml` 未忽略高危警示（独立于常规状态条，醒目提示泄漏风险，Gap #14）
    let repo = &state.repo_status;
    if repo.local_toml_exists && !repo.local_toml_ignored {
        let h = BANNER_HEIGHT + 14.0;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, h);
            let alert = AlertDesc::new(rect, Severity::Error, s.repo_local_toml_risk);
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

    // 3. 配置仓库状态与绑定/预览入口（Gap #13）
    let repo_desc = if repo.is_git_repo {
        let remote = repo.remote_url.as_deref().unwrap_or("-");
        let sync_delta = format!("+{} / -{}", repo.ahead, repo.behind);
        format!("{remote} · {sync_delta} · {}", repo.summary)
    } else {
        String::from(s.repo_bind_url_placeholder)
    };
    let repo_action = if repo.is_git_repo {
        repo.branch.as_deref().unwrap_or(s.repo_bind)
    } else {
        s.repo_bind
    };
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let card = SettingsCardDesc::new(rect, s.repo_title)
            .with_description(repo_desc)
            .with_icon(FluentIcon::Cloud)
            .with_action_label(repo_action);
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

    // 4. 对称的 Pull / Push 预览摘要
    if let Some(sync_view) = &state.repo_preview {
        if y + INFO_ROW_HEIGHT >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
            let mode = if sync_view.dry_run {
                s.action_preview
            } else {
                s.action_apply
            };
            let card =
                SettingsCardDesc::new(rect, format!("{} ({})", s.repo_title, sync_view.action))
                    .with_description(&sync_view.summary)
                    .with_icon(FluentIcon::Sync)
                    .with_action_label(mode);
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

    // 5. 脏文件清单展开区（Gap #14）
    if !repo.dirty_files.is_empty() {
        let items: Vec<SettingsExpanderItem> = repo
            .dirty_files
            .iter()
            .map(SettingsExpanderItem::new)
            .collect();
        let probe = SettingsExpanderDesc::new(
            Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            format!("{} ({})", s.repo_dirty_files, repo.dirty_files.len()),
        )
        .with_icon(FluentIcon::FileText)
        .with_items(items)
        .expanded(true);
        let h = probe.total_height().max(INFO_ROW_HEIGHT);
        if y + h >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, h);
            let expander = SettingsExpanderDesc::new(
                rect,
                format!("{} ({})", s.repo_dirty_files, repo.dirty_files.len()),
            )
            .with_icon(FluentIcon::FileText)
            .with_items(probe.items.clone())
            .expanded(true);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &expander,
                rect,
                ControlState::default(),
                &SettingsExpanderState::new(true),
            );
        }
        node_idx += 1;
        y += h + ROW_GAP;
    }

    // 6. 配置目录与状态目录（提供复制与打开标签，Gap #12）
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let dir_action = format!("{} · {}", s.action_copy, s.action_open_dir);
        let card = SettingsCardDesc::new(rect, s.card_config_dir)
            .with_description(&state.config_overview.config_dir)
            .with_icon(FluentIcon::Folder)
            .with_trailing_width(180.0)
            .with_action_label(dir_action);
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

    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
        let dir_action = format!("{} · {}", s.action_copy, s.action_open_dir);
        let card = SettingsCardDesc::new(rect, s.card_state_dir)
            .with_description(&state.config_overview.state_dir)
            .with_icon(FluentIcon::Drive)
            .with_trailing_width(180.0)
            .with_action_label(dir_action);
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

    // 7. 启动计划拓扑项（含 `after` 依赖链与 `source_label` 来源分片，Gap #11）
    if state.plan_items.is_empty() {
        let h = BANNER_HEIGHT + 8.0;
        if y + h >= top && y <= bottom {
            let rect = Rect::new(body_rect.origin.x, y, width, h);
            let alert = AlertDesc::new(rect, Severity::Info, s.config_title)
                .with_message(s.tasks_empty_message);
            canvas.emit_widget(
                NODE_INFO_ROW_BASE + node_idx,
                &alert,
                rect,
                ControlState::default(),
                &Default::default(),
            );
        }
    } else {
        for (i, item) in state.plan_items.iter().enumerate() {
            if y + INFO_ROW_HEIGHT >= top && y <= bottom {
                let deps = if item.after.is_empty() {
                    String::from("-")
                } else {
                    item.after.join(" -> ")
                };
                let source = if item.source_label.is_empty() {
                    String::from("-")
                } else {
                    item.source_label.clone()
                };
                let badge_label = if source != "-" {
                    source.as_str()
                } else {
                    s.badge_read_only
                };
                let rect = Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT);
                let card = SettingsCardDesc::new(rect, format!("#{} · {}", i + 1, item.name))
                    .with_description(format!(
                        "{:?} · {:?} · {}: {deps}",
                        item.kind, item.scope, s.plan_header_after
                    ))
                    .with_icon(FluentIcon::Layers)
                    .with_trailing_width(140.0)
                    .with_action_label(badge_label);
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
    }

    canvas.pop_clip();
}

/// 计算 `Config & Plan` 视图内与绘制同源的交互热区（校验、绑定仓库、目录复制与打开）。
#[must_use]
pub fn compute_config_hit_targets(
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

    // 1. 只读配置校验卡片
    let validation_h = if state.config_overview.validation_error.is_some() {
        64.0
    } else {
        INFO_ROW_HEIGHT
    };
    if y + validation_h >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, validation_h),
            action: HitAction::ValidateConfig,
        });
    }
    y += validation_h + ROW_GAP;

    // 2. local.toml 未忽略高危警示
    let repo = &state.repo_status;
    if repo.local_toml_exists && !repo.local_toml_ignored {
        y += BANNER_HEIGHT + 14.0 + ROW_GAP;
    }

    // 3. 配置仓库状态与绑定入口
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            action: HitAction::OpenRepoBindModal,
        });
    }
    y += INFO_ROW_HEIGHT + ROW_GAP;

    // 4. 预览摘要
    if state.repo_preview.is_some() {
        y += INFO_ROW_HEIGHT + ROW_GAP;
    }

    // 5. 脏文件清单展开区
    if !repo.dirty_files.is_empty() {
        let items: Vec<SettingsExpanderItem> = repo
            .dirty_files
            .iter()
            .map(SettingsExpanderItem::new)
            .collect();
        let probe = SettingsExpanderDesc::new(
            Rect::new(body_rect.origin.x, y, width, INFO_ROW_HEIGHT),
            format!("{} ({})", s.repo_dirty_files, repo.dirty_files.len()),
        )
        .with_icon(FluentIcon::FileText)
        .with_items(items)
        .expanded(true);
        let h = probe.total_height().max(INFO_ROW_HEIGHT);
        y += h + ROW_GAP;
    }

    // 6. 配置目录与状态目录（左右分半分别绑定 CopyText 与 OpenDirectory）
    let half_w = (width * 0.5).max(80.0);
    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let dir = state.config_overview.config_dir.clone();
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, half_w, INFO_ROW_HEIGHT),
            action: HitAction::CopyText {
                text: dir.clone(),
                feedback: String::from(s.action_copied),
            },
        });
        targets.push(HitTarget {
            rect: Rect::new(
                body_rect.origin.x + half_w,
                y,
                width - half_w,
                INFO_ROW_HEIGHT,
            ),
            action: HitAction::OpenDirectory(dir),
        });
    }
    y += INFO_ROW_HEIGHT + ROW_GAP;

    if y + INFO_ROW_HEIGHT >= top && y <= bottom {
        let dir = state.config_overview.state_dir.clone();
        targets.push(HitTarget {
            rect: Rect::new(body_rect.origin.x, y, half_w, INFO_ROW_HEIGHT),
            action: HitAction::CopyText {
                text: dir.clone(),
                feedback: String::from(s.action_copied),
            },
        });
        targets.push(HitTarget {
            rect: Rect::new(
                body_rect.origin.x + half_w,
                y,
                width - half_w,
                INFO_ROW_HEIGHT,
            ),
            action: HitAction::OpenDirectory(dir),
        });
    }

    targets
}
