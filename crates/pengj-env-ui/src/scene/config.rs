//! 配置校验、启动计划与配置仓库同步页（由 `#219` 原样迁出，供 `#220` 零冲突接管重构）。

use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;

use crate::scene::{InfoCardRow, draw_info_cards};
use crate::state::UiState;

/// 绘制 `Config & Plan` 视图（支持垂直滚动）。
pub fn draw_config_page(
    state: &UiState,
    body_rect: Rect,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) {
    let mut rows: Vec<InfoCardRow> = Vec::new();
    let validation_text = state
        .config_overview
        .validation_error
        .as_deref()
        .or(state.validation_summary.as_deref())
        .unwrap_or("OK (read-only declarative config)");
    if state.config_overview.validation_error.is_some() {
        rows.push(InfoCardRow::warning(
            "Config Validation Error",
            validation_text,
        ));
    } else {
        rows.push(InfoCardRow::card(
            "Validation",
            validation_text,
            "Valid",
            FluentIcon::Check,
        ));
    }

    let repo = &state.repo_status;
    let repo_desc = if repo.is_git_repo {
        let remote = repo.remote_url.as_deref().unwrap_or("<no remote>");
        let local_tag = if repo.local_toml_exists {
            if repo.local_toml_ignored {
                "local.toml ignored"
            } else {
                "WARNING: local.toml not ignored"
            }
        } else {
            "no local.toml"
        };
        format!("{remote} · {} · {local_tag}", repo.summary)
    } else {
        String::from("Not bound — run `pengj-env repo bind <owner/repo>` to connect GitHub")
    };
    let repo_badge = if repo.is_git_repo {
        repo.branch.clone().unwrap_or_else(|| String::from("git"))
    } else {
        String::from("Unbound")
    };
    rows.push(InfoCardRow::card(
        "GitHub Config Repository",
        repo_desc,
        repo_badge,
        FluentIcon::Cloud,
    ));

    if let Some(sync_view) = &state.repo_preview {
        let mode = if sync_view.dry_run {
            "Preview"
        } else {
            "Applied"
        };
        rows.push(InfoCardRow::card(
            format!("Repo Sync ({})", sync_view.action),
            &sync_view.summary,
            mode,
            FluentIcon::Sync,
        ));
    }

    rows.push(InfoCardRow::card(
        "Config Directory",
        &state.config_overview.config_dir,
        "Read-only",
        FluentIcon::Folder,
    ));
    rows.push(InfoCardRow::card(
        "State Directory",
        &state.config_overview.state_dir,
        "",
        FluentIcon::Drive,
    ));

    let profiles = if state.config_overview.active_profiles.is_empty() {
        String::from("<default>")
    } else {
        state.config_overview.active_profiles.join(", ")
    };
    rows.push(InfoCardRow::card(
        "Active Profiles & ACL",
        format!(
            "Profiles: {profiles} · Strict Elevated ACL: {}",
            state.config_overview.strict_elevated_acl
        ),
        format!("{} tasks", state.plan_items.len()),
        FluentIcon::Sliders,
    ));

    if state.plan_items.is_empty() {
        rows.push(InfoCardRow::card(
            "Startup Plan",
            "No topological tasks resolved for current host/profiles.",
            "Empty",
            FluentIcon::List,
        ));
    } else {
        for (i, item) in state.plan_items.iter().enumerate() {
            rows.push(InfoCardRow::card(
                format!("Plan #{}: {}", i + 1, item.name),
                format!(
                    "{:?} · {:?} · {:?} · fp={}",
                    item.kind, item.scope, item.privilege, item.fingerprint
                ),
                format!("{:?}", item.scope),
                FluentIcon::Layers,
            ));
        }
    }

    draw_info_cards(&rows, body_rect, scroll_y, canvas);
}
