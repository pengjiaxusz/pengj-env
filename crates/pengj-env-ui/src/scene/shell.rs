//! Variant A 全局壳层：左侧分组 `NavigationView`（含分组间纯留白分隔）、单源离线告警、
//! 聚合告警降级横幅、可手动关闭反馈条、同源工具栏与内容区命中路由。

use std::path::Path;

use pengj_env_core::PrivilegeLevel;
use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::{Rect, Vec2};
use unbound_ui::navigation::{
    NAVIGATION_VIEW_SETTINGS_ID, NavigationShell, NavigationViewIcon, NavigationViewItem,
    NavigationViewItemHeader, NavigationViewItemSeparator, NavigationViewLayout,
    NavigationViewMenuItem, NavigationViewPaneDisplayMode,
};
use unbound_ui::settings::{Locale, store_motion_settings};
use unbound_ui::theme::Token;
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::banner::BannerDesc;
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::divider::DividerDesc;
use unbound_ui::widgets::notice::NoticeAction;
use unbound_ui::widgets::segmented::{SegmentedDesc, SegmentedState};
use unbound_ui::widgets::spinner::SpinnerState;
use unbound_ui::widgets::toggle_button::{ToggleButtonDesc, ToggleButtonState};
use unbound_ui::widgets::{
    AlignX, AlignY, ControlState, UPDATE_BANNER_DEFAULT_HEIGHT, UpdateBannerAction,
    UpdateBannerDesc, UpdateBannerPartStates, UpdateBannerState, UpdateStatusBadgeDesc,
    UpdateStatusBadgeState, emit_update_banner_with_shaper, emit_update_status_badge,
};

use crate::client::BootstrapOperation;
use crate::scene::bootstrap::draw_bootstrap_page;
use crate::scene::config::draw_config_page;
use crate::scene::env::draw_env_page;
use crate::scene::logs::draw_logs_page;
use crate::scene::modals::collect_aggregated_alerts;
use crate::scene::settings_view::PengjEnvSettingsView;
use crate::scene::shims::draw_shims_page;
use crate::scene::system::draw_system_page;
use crate::scene::tasks::{compute_task_row_action_rects, draw_tasks_page};
use crate::scene::{
    BANNER_GAP, BANNER_HEIGHT, ContentRegionLayout, FEEDBACK_GAP, FEEDBACK_HEIGHT, HitAction,
    HitTarget, NAV_ID_BOOTSTRAP, NAV_ID_CONFIG, NAV_ID_ENV, NAV_ID_LOGS, NAV_ID_SHIMS,
    NAV_ID_SYSTEM, NAV_ID_TASKS, NAV_ID_THEME, NODE_AGGREGATED_ALERT, NODE_DIVIDER,
    NODE_FEEDBACK_ALERT, NODE_LOG_HEADER, NODE_LOG_SEARCH, NODE_OFFLINE_ALERT, NODE_RELOAD,
    NODE_SEGMENT_BASE, NODE_TOOLBAR_BASE, NODE_UPDATE_BADGE, NODE_UPDATE_BANNER,
    OFFLINE_BANNER_TEXT, RELOAD_HEIGHT, RELOAD_WIDTH, ROW_GAP, TASK_ROW_HEIGHT, TOOLBAR_GAP,
    TOOLBAR_HEIGHT, ToolbarButton, control_state_for, localized_page_header_title, nav_page_to_id,
    strings_for, theme_footer_icon, theme_footer_label,
};
use crate::state::{
    ConfirmAction, FeedbackBanner, NavPage, PENDING_OP_RELOAD, ScopeFilter, ShimsViewTab,
    StateFilter, UiState,
};
use crate::updater::localized_banner_labels;

/// 构造 `pengj-env` Variant A 分组 [`NavigationShell`]（分组间插入 `opacity: 0.0` 纯留白分隔项）。
#[must_use]
pub fn build_navigation_shell(state: &UiState) -> NavigationShell {
    let s = strings_for(state);
    let menu_items = vec![
        NavigationViewMenuItem::Header(NavigationViewItemHeader::new(s.nav_group_monitor)),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_TASKS, s.nav_tasks).with_icon(FluentIcon::Layers),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_LOGS, s.nav_logs).with_icon(FluentIcon::Terminal),
        ),
        NavigationViewMenuItem::Separator(NavigationViewItemSeparator {
            opacity: 0.0,
            persist_id: None,
        }),
        NavigationViewMenuItem::Header(NavigationViewItemHeader::new(s.nav_group_sync)),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_ENV, s.nav_env).with_icon(FluentIcon::EnvVars),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SHIMS, s.nav_shims).with_icon(FluentIcon::AllApps),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_CONFIG, s.nav_config).with_icon(FluentIcon::Documents),
        ),
        NavigationViewMenuItem::Separator(NavigationViewItemSeparator {
            opacity: 0.0,
            persist_id: None,
        }),
        NavigationViewMenuItem::Header(NavigationViewItemHeader::new(s.nav_group_system)),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_BOOTSTRAP, s.nav_bootstrap)
                .with_icon(FluentIcon::Package),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SYSTEM, s.nav_system).with_icon(FluentIcon::Info),
        ),
    ];
    let footer_items = vec![NavigationViewMenuItem::Item(
        NavigationViewItem::new(NAV_ID_THEME, theme_footer_label(state.theme))
            .with_icon(theme_footer_icon(state.theme))
            .selects_on_invoked(false),
    )];

    let motion_policy = store_motion_settings(&state.settings)
        .resolve_policy(unbound_platform::prefers_reduced_motion());
    NavigationShell::new(menu_items)
        .with_pane_display_mode(NavigationViewPaneDisplayMode::Auto)
        .with_settings_visible(true)
        .with_footer_items(footer_items)
        .with_header(localized_page_header_title(state, state.page))
        .with_selected(nav_page_to_id(state.page))
        .with_motion_policy(motion_policy)
}

/// 将最新 [`UiState`] 同步至 [`NavigationShell`]（选中项、页头标题、主题标签与图标、动效策略）。
pub fn sync_navigation_shell(shell: &mut NavigationShell, state: &UiState) {
    let target_id = nav_page_to_id(state.page);
    if shell.selected_id() != Some(target_id) {
        shell.select(target_id);
    }
    if state.page == NavPage::Settings {
        shell.desc_mut().pane_display_mode = NavigationViewPaneDisplayMode::LeftCompact;
        shell.desc_mut().header = None;
    } else {
        shell.desc_mut().pane_display_mode = NavigationViewPaneDisplayMode::Auto;
        shell.desc_mut().header = Some(localized_page_header_title(state, state.page).to_owned());
    }
    if let Some(NavigationViewMenuItem::Item(theme_item)) =
        shell.desc_mut().footer_menu_items.first_mut()
    {
        let label = theme_footer_label(state.theme);
        if theme_item.content != label {
            theme_item.content = label.to_owned();
        }
        let icon = NavigationViewIcon::Shell(theme_footer_icon(state.theme));
        if theme_item.icon.as_ref() != Some(&icon) {
            theme_item.icon = Some(icon);
        }
    }
    let motion_policy = store_motion_settings(&state.settings)
        .resolve_policy(unbound_platform::prefers_reduced_motion());
    if shell.motion_policy() != motion_policy {
        shell.set_motion_policy(motion_policy);
    }
}

/// 基于 [`NavigationViewLayout`] 计算右侧内容区的全部语义矩形。
#[must_use]
pub fn compute_content_layout(
    state: &UiState,
    nav_layout: &NavigationViewLayout,
) -> ContentRegionLayout {
    if state.page == NavPage::Settings {
        return ContentRegionLayout {
            header_rect: None,
            reload_rect: None,
            body_area: nav_layout.content_rect,
            offline_banner_rect: None,
            update_banner_rect: None,
            aggregated_alert_rect: None,
            feedback_banner_rect: None,
            page_body_rect: nav_layout.content_rect,
        };
    }

    let body_area = nav_layout.content_body_rect();
    let header_rect = nav_layout.header_rect;

    let reload_rect = if state.controls_enabled() {
        let right_edge = body_area.origin.x + body_area.size.x;
        let (x, y) = match header_rect {
            Some(header) => (
                (right_edge - RELOAD_WIDTH).max(header.origin.x),
                header.origin.y + (header.size.y - RELOAD_HEIGHT) * 0.5,
            ),
            None => (
                (right_edge - RELOAD_WIDTH).max(body_area.origin.x),
                body_area.origin.y,
            ),
        };
        Some(Rect::new(x, y, RELOAD_WIDTH, RELOAD_HEIGHT))
    } else {
        None
    };

    let mut cursor_y = body_area.origin.y;
    let content_w = body_area.size.x.max(200.0);

    // 单源离线告警（顶部唯一说明离线只读模式）
    let offline_banner_rect = if state.offline_fallback {
        let rect = Rect::new(body_area.origin.x, cursor_y, content_w, BANNER_HEIGHT);
        cursor_y += BANNER_HEIGHT + BANNER_GAP;
        Some(rect)
    } else {
        None
    };

    let update_banner_rect = if state.update_banner.is_some() {
        let rect = Rect::new(
            body_area.origin.x,
            cursor_y,
            content_w,
            UPDATE_BANNER_DEFAULT_HEIGHT,
        );
        cursor_y += UPDATE_BANNER_DEFAULT_HEIGHT + BANNER_GAP;
        Some(rect)
    } else {
        None
    };

    // 聚合告警降级条（仅在无离线/更新横幅时展示，确保单屏 bannerCount <= 1）
    let has_agg_alerts = !state.offline_fallback
        && state.update_banner.is_none()
        && !collect_aggregated_alerts(state).is_empty();
    let aggregated_alert_rect = if has_agg_alerts {
        let rect = Rect::new(body_area.origin.x, cursor_y, content_w, BANNER_HEIGHT);
        cursor_y += BANNER_HEIGHT + BANNER_GAP;
        Some(rect)
    } else {
        None
    };

    let feedback_banner_rect = if state.feedback.is_some() {
        let rect = Rect::new(body_area.origin.x, cursor_y, content_w, FEEDBACK_HEIGHT);
        cursor_y += FEEDBACK_HEIGHT + FEEDBACK_GAP;
        Some(rect)
    } else {
        None
    };

    let body_bottom = body_area.origin.y + body_area.size.y;
    let page_body_h = (body_bottom - cursor_y).max(120.0);
    let page_body_rect = Rect::new(body_area.origin.x, cursor_y, content_w, page_body_h);

    ContentRegionLayout {
        header_rect,
        reload_rect,
        body_area,
        offline_banner_rect,
        update_banner_rect,
        aggregated_alert_rect,
        feedback_banner_rect,
        page_body_rect,
    }
}

/// 计算当前页面顶部工具栏的同源控件列表（全量适配 `#218` 的 `ConfirmAction` 枚举）。
#[must_use]
pub fn compute_page_toolbar_buttons(state: &UiState, body_rect: Rect) -> Vec<ToolbarButton> {
    let s = strings_for(state);
    let mut buttons = Vec::new();
    let y = body_rect.origin.y;
    let right_edge = body_rect.origin.x + body_rect.size.x;
    let mut x = body_rect.origin.x;
    let gap = 8.0;

    let push_segment = |buttons: &mut Vec<ToolbarButton>,
                        x: &mut f32,
                        group_id: u8,
                        items: &[(&str, f32, bool, HitAction)]| {
        let total_w: f32 = items.iter().map(|(_, w, _, _)| *w).sum();
        if *x + total_w > right_edge {
            return;
        }
        let mut sx = *x;
        for (label, w, active, action) in items {
            buttons.push(ToolbarButton {
                rect: Rect::new(sx, y, *w, TOOLBAR_HEIGHT),
                label: (*label).to_owned(),
                active: *active,
                danger: false,
                icon: None,
                is_toggle: false,
                segment_group: Some(group_id),
                action: action.clone(),
            });
            sx += *w;
        }
        *x = sx + gap;
    };

    let push_left = |buttons: &mut Vec<ToolbarButton>,
                     x: &mut f32,
                     label: &str,
                     w: f32,
                     active: bool,
                     danger: bool,
                     icon: Option<FluentIcon>,
                     is_toggle: bool,
                     action: HitAction| {
        if *x + w <= right_edge {
            buttons.push(ToolbarButton {
                rect: Rect::new(*x, y, w, TOOLBAR_HEIGHT),
                label: label.to_owned(),
                active,
                danger,
                icon,
                is_toggle,
                segment_group: None,
                action,
            });
            *x += w + gap;
        }
    };

    match state.page {
        NavPage::Tasks => {
            push_segment(
                &mut buttons,
                &mut x,
                1,
                &[
                    (
                        s.filter_all,
                        52.0,
                        state.scope_filter == ScopeFilter::All,
                        HitAction::SetScopeFilter(ScopeFilter::All),
                    ),
                    (
                        s.filter_user,
                        56.0,
                        state.scope_filter == ScopeFilter::User,
                        HitAction::SetScopeFilter(ScopeFilter::User),
                    ),
                    (
                        s.filter_system,
                        68.0,
                        state.scope_filter == ScopeFilter::System,
                        HitAction::SetScopeFilter(ScopeFilter::System),
                    ),
                ],
            );
            push_segment(
                &mut buttons,
                &mut x,
                2,
                &[
                    (
                        s.filter_all,
                        52.0,
                        state.state_filter == StateFilter::All,
                        HitAction::SetStateFilter(StateFilter::All),
                    ),
                    (
                        s.filter_running,
                        60.0,
                        state.state_filter == StateFilter::Running,
                        HitAction::SetStateFilter(StateFilter::Running),
                    ),
                    (
                        s.filter_attention,
                        68.0,
                        state.state_filter == StateFilter::Attention,
                        HitAction::SetStateFilter(StateFilter::Attention),
                    ),
                ],
            );

            let mut rx = right_edge;
            if state.service_online() {
                let w = 118.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Stop Service"),
                        active: state.pending_confirm == Some(ConfirmAction::ShutdownService),
                        danger: true,
                        icon: Some(FluentIcon::Stop),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownService),
                    });
                    rx -= gap;
                }
            }
            if state.agent_online() {
                let w = 114.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Stop Agent"),
                        active: state.pending_confirm == Some(ConfirmAction::ShutdownAgent),
                        danger: true,
                        icon: Some(FluentIcon::Stop),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
                    });
                }
            } else {
                let w = 132.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from(s.alert_start_agent),
                        active: true,
                        danger: false,
                        icon: Some(FluentIcon::Play),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::StartAgent,
                    });
                }
            }
        }
        NavPage::Logs => {
            push_left(
                &mut buttons,
                &mut x,
                "Prev",
                68.0,
                false,
                false,
                Some(FluentIcon::ChevronLeft),
                false,
                HitAction::CycleTask(-1),
            );
            push_left(
                &mut buttons,
                &mut x,
                "Next",
                68.0,
                false,
                false,
                Some(FluentIcon::ChevronRight),
                false,
                HitAction::CycleTask(1),
            );
            push_segment(
                &mut buttons,
                &mut x,
                3,
                &[
                    (
                        "50",
                        48.0,
                        state.log_limit == 50,
                        HitAction::SetLogLimit(50),
                    ),
                    (
                        "100",
                        52.0,
                        state.log_limit == 100,
                        HitAction::SetLogLimit(100),
                    ),
                    (
                        "500",
                        52.0,
                        state.log_limit == 500,
                        HitAction::SetLogLimit(500),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                if state.logs_errors_only {
                    s.logs_errors_only
                } else {
                    s.filter_all
                },
                96.0,
                state.logs_errors_only,
                false,
                None,
                true,
                HitAction::ToggleLogsErrorsOnly,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.logs_copy_visible,
                96.0,
                false,
                false,
                Some(FluentIcon::Copy),
                false,
                HitAction::CopyVisibleLogs,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.logs_clear_view,
                92.0,
                false,
                false,
                Some(FluentIcon::Delete),
                false,
                HitAction::ClearLogView,
            );
            let w = 96.0;
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: String::from(s.action_refresh),
                    active: false,
                    danger: false,
                    icon: Some(FluentIcon::Refresh),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RefreshLogs,
                });
            }
        }
        NavPage::Env => {
            push_segment(
                &mut buttons,
                &mut x,
                4,
                &[
                    (
                        s.filter_all,
                        52.0,
                        state.env_scope == EnvScope::All,
                        HitAction::SetEnvScope(EnvScope::All),
                    ),
                    (
                        s.filter_user,
                        58.0,
                        state.env_scope == EnvScope::User,
                        HitAction::SetEnvScope(EnvScope::User),
                    ),
                    (
                        s.filter_system,
                        70.0,
                        state.env_scope == EnvScope::System,
                        HitAction::SetEnvScope(EnvScope::System),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                s.env_preview_button,
                118.0,
                false,
                false,
                Some(FluentIcon::Search),
                false,
                HitAction::PreviewEnv,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.env_import_yaml,
                138.0,
                false,
                false,
                Some(FluentIcon::FileText),
                false,
                HitAction::OpenLegacyYamlModal,
            );
            let sync_action = ConfirmAction::ApplyEnvSync {
                scope: state.env_scope,
            };
            let confirm = state.pending_confirm == Some(sync_action.clone());
            let w = if confirm { 142.0 } else { 108.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from(s.action_confirm)
                    } else {
                        String::from(s.env_sync_button)
                    },
                    active: false,
                    danger: confirm,
                    icon: Some(FluentIcon::Sync),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(sync_action),
                });
            }
        }
        NavPage::Shims => {
            push_segment(
                &mut buttons,
                &mut x,
                6,
                &[
                    (
                        s.shims_tab_scan,
                        92.0,
                        state.shims_view_tab == ShimsViewTab::ScanScores,
                        HitAction::SetShimsViewTab(ShimsViewTab::ScanScores),
                    ),
                    (
                        s.shims_tab_diff,
                        88.0,
                        state.shims_view_tab == ShimsViewTab::SyncDiff,
                        HitAction::SetShimsViewTab(ShimsViewTab::SyncDiff),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                s.shims_scan_button,
                108.0,
                false,
                false,
                Some(FluentIcon::Search),
                false,
                HitAction::ScanShims,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.shims_preview_sync,
                122.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewShims,
            );
            let confirm = state.pending_confirm == Some(ConfirmAction::ApplyShimsSync);
            let w = if confirm { 140.0 } else { 114.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from(s.action_confirm)
                    } else {
                        String::from(s.shims_apply_sync)
                    },
                    active: false,
                    danger: confirm,
                    icon: Some(FluentIcon::Sync),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(ConfirmAction::ApplyShimsSync),
                });
            }
        }
        NavPage::Config => {
            push_left(
                &mut buttons,
                &mut x,
                s.config_validate,
                134.0,
                false,
                false,
                Some(FluentIcon::Check),
                false,
                HitAction::ValidateConfig,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.repo_title,
                112.0,
                false,
                false,
                Some(FluentIcon::Refresh),
                false,
                HitAction::RefreshRepoStatus,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.repo_bind,
                104.0,
                false,
                false,
                Some(FluentIcon::Cloud),
                false,
                HitAction::OpenRepoBindModal,
            );
            push_left(
                &mut buttons,
                &mut x,
                s.repo_preview_pull,
                118.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewRepoPull,
            );

            let push_confirm = matches!(state.pending_confirm, Some(ConfirmAction::PushRepo { .. }));
            let pull_confirm = state.pending_confirm == Some(ConfirmAction::PullRepo);
            let mut rx = right_edge;
            let push_w = if push_confirm { 126.0 } else { 114.0 };
            if rx - push_w >= x + 8.0 {
                rx -= push_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, push_w, TOOLBAR_HEIGHT),
                    label: String::from(s.repo_push),
                    active: false,
                    danger: push_confirm,
                    icon: Some(FluentIcon::Upload),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::OpenRepoPushModal,
                });
                rx -= gap;
            }
            let pull_w = if pull_confirm { 124.0 } else { 112.0 };
            if rx - pull_w >= x + 8.0 {
                rx -= pull_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, pull_w, TOOLBAR_HEIGHT),
                    label: String::from(s.repo_pull),
                    active: false,
                    danger: pull_confirm,
                    icon: Some(FluentIcon::Download),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(ConfirmAction::PullRepo),
                });
            }
        }
        NavPage::Bootstrap => {
            push_segment(
                &mut buttons,
                &mut x,
                5,
                &[
                    (
                        s.filter_user,
                        54.0,
                        state.bootstrap_mode == BootstrapMode::User,
                        HitAction::SetBootstrapMode(BootstrapMode::User),
                    ),
                    (
                        s.filter_system,
                        66.0,
                        state.bootstrap_mode == BootstrapMode::System,
                        HitAction::SetBootstrapMode(BootstrapMode::System),
                    ),
                    (
                        s.filter_both,
                        54.0,
                        state.bootstrap_mode == BootstrapMode::Both,
                        HitAction::SetBootstrapMode(BootstrapMode::Both),
                    ),
                ],
            );
            push_segment(
                &mut buttons,
                &mut x,
                7,
                &[
                    (
                        s.bootstrap_install,
                        60.0,
                        state.bootstrap_preview_op == BootstrapOperation::Install,
                        HitAction::SetBootstrapPreviewOp(BootstrapOperation::Install),
                    ),
                    (
                        s.bootstrap_uninstall,
                        72.0,
                        state.bootstrap_preview_op == BootstrapOperation::Uninstall,
                        HitAction::SetBootstrapPreviewOp(BootstrapOperation::Uninstall),
                    ),
                    (
                        s.bootstrap_start,
                        54.0,
                        state.bootstrap_preview_op == BootstrapOperation::Start,
                        HitAction::SetBootstrapPreviewOp(BootstrapOperation::Start),
                    ),
                    (
                        s.bootstrap_stop,
                        52.0,
                        state.bootstrap_preview_op == BootstrapOperation::Stop,
                        HitAction::SetBootstrapPreviewOp(BootstrapOperation::Stop),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                s.action_preview,
                84.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewBootstrap {
                    op: state.bootstrap_preview_op,
                },
            );

            let install_action = ConfirmAction::Bootstrap {
                op: BootstrapOperation::Install,
                mode: state.bootstrap_mode,
            };
            let uninstall_action = ConfirmAction::Bootstrap {
                op: BootstrapOperation::Uninstall,
                mode: state.bootstrap_mode,
            };
            let start_action = ConfirmAction::Bootstrap {
                op: BootstrapOperation::Start,
                mode: state.bootstrap_mode,
            };
            let stop_action = ConfirmAction::Bootstrap {
                op: BootstrapOperation::Stop,
                mode: state.bootstrap_mode,
            };

            // 右侧物理隔离：高危组（Stop / Uninstall）与正向组（Start / Install）留出 20px 间距
            let mut rx = right_edge;
            let stop_w = 68.0;
            if rx - stop_w >= x + 6.0 {
                rx -= stop_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, stop_w, TOOLBAR_HEIGHT),
                    label: String::from(s.bootstrap_stop),
                    active: false,
                    danger: true,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(stop_action),
                });
                rx -= gap;
            }
            let un_w = 88.0;
            if rx - un_w >= x + 6.0 {
                rx -= un_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, un_w, TOOLBAR_HEIGHT),
                    label: String::from(s.bootstrap_uninstall),
                    active: false,
                    danger: true,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(uninstall_action),
                });
                rx -= 20.0;
            }
            let start_w = 68.0;
            if rx - start_w >= x + 6.0 {
                rx -= start_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, start_w, TOOLBAR_HEIGHT),
                    label: String::from(s.bootstrap_start),
                    active: false,
                    danger: false,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(start_action),
                });
                rx -= gap;
            }
            let in_w = 74.0;
            if rx - in_w >= x + 6.0 {
                rx -= in_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, in_w, TOOLBAR_HEIGHT),
                    label: String::from(s.bootstrap_install),
                    active: false,
                    danger: false,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(install_action),
                });
            }
        }
        NavPage::System => {
            push_left(
                &mut buttons,
                &mut x,
                "Check Updates",
                130.0,
                false,
                false,
                Some(FluentIcon::Refresh),
                false,
                HitAction::CheckUpdate,
            );
            push_left(
                &mut buttons,
                &mut x,
                "Update Settings",
                142.0,
                false,
                false,
                Some(FluentIcon::Settings),
                false,
                HitAction::OpenUpdateSettings,
            );

            let mut rx = right_edge;
            if state.service_online() {
                let w = 122.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Stop Service"),
                        active: state.pending_confirm == Some(ConfirmAction::ShutdownService),
                        danger: true,
                        icon: Some(FluentIcon::Stop),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownService),
                    });
                    rx -= gap;
                }
            }
            if state.agent_online() {
                let stop_w = 116.0;
                if rx - stop_w >= x + 8.0 {
                    rx -= stop_w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, stop_w, TOOLBAR_HEIGHT),
                        label: String::from("Stop Agent"),
                        active: state.pending_confirm == Some(ConfirmAction::ShutdownAgent),
                        danger: true,
                        icon: Some(FluentIcon::Stop),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
                    });
                    rx -= gap;
                }
                let reload_w = 132.0;
                if rx - reload_w >= x + 8.0 {
                    rx -= reload_w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, reload_w, TOOLBAR_HEIGHT),
                        label: String::from("Graceful Reload"),
                        active: false,
                        danger: false,
                        icon: Some(FluentIcon::Sync),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::ReloadAll,
                    });
                }
            } else {
                let w = 132.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from(s.alert_start_agent),
                        active: true,
                        danger: false,
                        icon: Some(FluentIcon::Play),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::StartAgent,
                    });
                }
            }
        }
        NavPage::Settings => {}
    }

    buttons
}

/// 返回扣除页面顶部工具栏后的实际内容列表区域。
#[must_use]
pub fn page_content_below_toolbar(body_rect: Rect) -> Rect {
    let offset = TOOLBAR_HEIGHT + TOOLBAR_GAP;
    Rect::new(
        body_rect.origin.x,
        body_rect.origin.y + offset,
        body_rect.size.x,
        (body_rect.size.y - offset).max(80.0),
    )
}

/// 基于同源 [`ContentRegionLayout`] 计算右侧内容区交互热区。
#[must_use]
pub fn compute_content_hit_targets(
    state: &UiState,
    content_layout: &ContentRegionLayout,
) -> Vec<HitTarget> {
    compute_content_hit_targets_with_scroll(state, content_layout, 0.0)
}

/// 带垂直滚动偏移量的内容区交互热区计算。
#[must_use]
pub fn compute_content_hit_targets_with_scroll(
    state: &UiState,
    content_layout: &ContentRegionLayout,
    scroll_y: f32,
) -> Vec<HitTarget> {
    let mut targets = Vec::with_capacity(32);

    if let Some(reload_rect) = content_layout.reload_rect {
        targets.push(HitTarget {
            rect: reload_rect,
            action: HitAction::ReloadAll,
        });
    }

    if let (Some(banner_rect), Some(banner_state)) =
        (content_layout.update_banner_rect, &state.update_banner)
    {
        let desc = UpdateBannerDesc::new(banner_rect, banner_state.clone());
        let banner_layout = desc.layout();
        targets.push(HitTarget {
            rect: banner_layout.primary_button_rect,
            action: HitAction::UpdateBanner(UpdateBannerAction::Primary),
        });
        if let Some(sec_rect) = banner_layout.secondary_button_rect {
            targets.push(HitTarget {
                rect: sec_rect,
                action: HitAction::UpdateBanner(UpdateBannerAction::Secondary),
            });
        }
        if let Some(dis_rect) = banner_layout.dismiss_button_rect {
            targets.push(HitTarget {
                rect: dis_rect,
                action: HitAction::UpdateBanner(UpdateBannerAction::Dismiss),
            });
        }
    }

    if let Some(agg_rect) = content_layout.aggregated_alert_rect {
        targets.push(HitTarget {
            rect: agg_rect,
            action: HitAction::ToggleAggregatedAlerts,
        });
    }

    // 反馈条手动 × 关闭热区（Gap #22）
    if let (Some(fb_rect), Some(feedback)) = (content_layout.feedback_banner_rect, &state.feedback)
    {
        let (severity, msg) = match feedback {
            FeedbackBanner::Info(m) => (Severity::Info, m.as_str()),
            FeedbackBanner::Error(m) => (Severity::Error, m.as_str()),
        };
        let alert = AlertDesc::new(fb_rect, severity, msg).dismissible();
        if let Some(close_rect) = alert.close_rect() {
            targets.push(HitTarget {
                rect: close_rect,
                action: HitAction::ClearFeedback,
            });
        }
    }

    for btn in compute_page_toolbar_buttons(state, content_layout.page_body_rect) {
        targets.push(HitTarget {
            rect: btn.rect,
            action: btn.action,
        });
    }

    match state.page {
        NavPage::Tasks => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top = list_rect.origin.y;
            let bottom = list_rect.origin.y + list_rect.size.y;
            for (idx, task) in state.visible_tasks().iter().enumerate() {
                let row_y = list_rect.origin.y - scroll_y.max(0.0)
                    + (idx as f32) * (TASK_ROW_HEIGHT + ROW_GAP);
                let row_rect = Rect::new(
                    list_rect.origin.x,
                    row_y,
                    list_rect.size.x.max(240.0),
                    TASK_ROW_HEIGHT,
                );
                if row_rect.origin.y + row_rect.size.y < top {
                    continue;
                }
                if row_rect.origin.y > bottom {
                    break;
                }
                targets.push(HitTarget {
                    rect: row_rect,
                    action: HitAction::SelectTask(task.name.clone()),
                });

                let show_elevated =
                    task.privilege == PrivilegeLevel::Elevated && state.service_online();
                let action_rects = compute_task_row_action_rects(row_rect, show_elevated);
                targets.push(HitTarget {
                    rect: action_rects.details_rect,
                    action: HitAction::OpenTaskDetail {
                        name: task.name.clone(),
                        scope: task.scope,
                    },
                });

                if state.controls_enabled() {
                    if let Some(elev_rect) = action_rects.elevated_rect {
                        targets.push(HitTarget {
                            rect: elev_rect,
                            action: HitAction::LaunchElevated(task.name.clone()),
                        });
                    }
                    targets.push(HitTarget {
                        rect: action_rects.primary_rect,
                        action: HitAction::RestartTask {
                            name: task.name.clone(),
                            scope: task.scope,
                        },
                    });
                    targets.push(HitTarget {
                        rect: action_rects.stop_rect,
                        action: HitAction::RequestConfirm(ConfirmAction::StopTask {
                            task: task.name.clone(),
                            scope: task.scope,
                        }),
                    });
                }
            }
        }
        NavPage::Logs => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let header_rect = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y,
                list_rect.size.x.max(240.0),
                44.0,
            );
            targets.push(HitTarget {
                rect: header_rect,
                action: HitAction::CycleTask(1),
            });
            if !state.log_query.is_empty() {
                let search_rect = Rect::new(
                    list_rect.origin.x,
                    header_rect.origin.y + header_rect.size.y + 8.0,
                    list_rect.size.x.max(240.0),
                    40.0,
                );
                targets.push(HitTarget {
                    rect: search_rect,
                    action: HitAction::ClearLogQuery,
                });
            }
        }
        NavPage::Env => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top_card = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y - scroll_y.max(0.0),
                list_rect.size.x.max(240.0),
                48.0,
            );
            if top_card.origin.y + top_card.size.y >= list_rect.origin.y {
                targets.push(HitTarget {
                    rect: top_card,
                    action: HitAction::OpenLegacyYamlModal,
                });
            }
        }
        NavPage::Shims => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top_card = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y - scroll_y.max(0.0),
                list_rect.size.x.max(240.0),
                48.0,
            );
            if top_card.origin.y + top_card.size.y >= list_rect.origin.y {
                targets.push(HitTarget {
                    rect: top_card,
                    action: HitAction::ScanShims,
                });
            }
        }
        NavPage::Config => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top_card = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y - scroll_y.max(0.0),
                list_rect.size.x.max(240.0),
                48.0,
            );
            if top_card.origin.y + top_card.size.y >= list_rect.origin.y {
                targets.push(HitTarget {
                    rect: top_card,
                    action: HitAction::OpenRepoBindModal,
                });
            }
        }
        NavPage::Bootstrap => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top_card = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y - scroll_y.max(0.0),
                list_rect.size.x.max(240.0),
                48.0,
            );
            if top_card.origin.y + top_card.size.y >= list_rect.origin.y {
                targets.push(HitTarget {
                    rect: top_card,
                    action: HitAction::PreviewBootstrap {
                        op: state.bootstrap_preview_op,
                    },
                });
            }
        }
        NavPage::System => {
            let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
            let top_card = Rect::new(
                list_rect.origin.x,
                list_rect.origin.y - scroll_y.max(0.0),
                list_rect.size.x.max(240.0),
                48.0,
            );
            if top_card.origin.y + top_card.size.y >= list_rect.origin.y {
                targets.push(HitTarget {
                    rect: top_card,
                    action: HitAction::CopyDiagnostics,
                });
            }
        }
        NavPage::Settings => {}
    }

    targets
}

/// 使用 [`NavigationShell`] 与 `unbound-widgets` 标准控件绘制完整桌面内容区，并返回右侧内容热区。
pub fn draw_with_navigation(
    state: &UiState,
    shell: &mut NavigationShell,
    content: Rect,
    backdrop_active: bool,
    canvas: &mut UiCanvas<'_>,
) -> Vec<HitTarget> {
    draw_with_navigation_and_cursor(state, shell, content, backdrop_active, None, canvas)
}

/// 带指针悬停坐标的完整桌面内容区绘制入口。
pub fn draw_with_navigation_and_cursor(
    state: &UiState,
    shell: &mut NavigationShell,
    content: Rect,
    backdrop_active: bool,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) -> Vec<HitTarget> {
    draw_with_navigation_and_settings(
        state,
        shell,
        None,
        None,
        content,
        backdrop_active,
        cursor_pos,
        canvas,
    )
}

/// 完整桌面内容区绘制入口（保留既有签名兼容）。
#[expect(
    clippy::too_many_arguments,
    reason = "desktop scene renderer forwards navigation shell, settings view, and canvas context"
)]
pub fn draw_with_navigation_and_settings(
    state: &UiState,
    shell: &mut NavigationShell,
    settings_view: Option<&mut PengjEnvSettingsView>,
    settings_path: Option<&Path>,
    content: Rect,
    backdrop_active: bool,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) -> Vec<HitTarget> {
    draw_with_navigation_and_scroll(
        state,
        shell,
        settings_view,
        settings_path,
        content,
        backdrop_active,
        cursor_pos,
        0.0,
        canvas,
    )
}

/// 带垂直滚动偏移量的完整桌面内容区绘制入口（支撑 120+ 条目流畅滚动）。
#[expect(
    clippy::too_many_arguments,
    reason = "desktop scene renderer forwards navigation shell, settings view, scroll offset, and canvas context"
)]
pub fn draw_with_navigation_and_scroll(
    state: &UiState,
    shell: &mut NavigationShell,
    _settings_view: Option<&mut PengjEnvSettingsView>,
    _settings_path: Option<&Path>,
    content: Rect,
    backdrop_active: bool,
    cursor_pos: Option<Vec2>,
    scroll_y: f32,
    canvas: &mut UiCanvas<'_>,
) -> Vec<HitTarget> {
    if !backdrop_active {
        canvas.rect(content, 0.0, Token::SURFACE);
    }

    sync_navigation_shell(shell, state);
    let nav_layout = shell.draw(content, canvas);
    if state.page == NavPage::Settings {
        draw_shell_update_badge(state, &nav_layout, cursor_pos, canvas);
        return Vec::new();
    }
    let content_layout = compute_content_layout(state, &nav_layout);
    let s = strings_for(state);

    let divider_rect = Rect::new(
        content_layout.body_area.origin.x,
        (content_layout.body_area.origin.y - 6.0).max(nav_layout.content_rect.origin.y),
        content_layout.body_area.size.x.max(120.0),
        1.0,
    );
    canvas.emit_widget(
        NODE_DIVIDER,
        &DividerDesc::horizontal(divider_rect),
        divider_rect,
        ControlState::default(),
        &(),
    );

    if let Some(reload_rect) = content_layout.reload_rect {
        let busy = state.is_op_pending(PENDING_OP_RELOAD);
        let reload_btn = ButtonDesc::label(s.tasks_action_reload)
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Md)
            .shell_icon(FluentIcon::Refresh)
            .with_loading(busy);
        canvas.emit_widget(
            NODE_RELOAD,
            &reload_btn,
            reload_rect,
            control_state_for(reload_rect, cursor_pos, false, busy),
            &SpinnerState::default(),
        );
    }

    draw_shell_update_badge(state, &nav_layout, cursor_pos, canvas);

    if let Some(banner_rect) = content_layout.offline_banner_rect {
        let title = if state.settings.builtin().language.locale.starts_with("en") {
            OFFLINE_BANNER_TEXT
        } else {
            s.alert_offline_title
        };
        let alert = AlertDesc::new(banner_rect, Severity::Warning, title)
            .with_action(NoticeAction::primary("start_agent", s.alert_start_agent));
        canvas.emit_widget(
            NODE_OFFLINE_ALERT,
            &alert,
            banner_rect,
            ControlState::default(),
            &Default::default(),
        );
    }

    if let (Some(banner_rect), Some(banner_state)) =
        (content_layout.update_banner_rect, &state.update_banner)
    {
        draw_shell_update_banner(state, banner_rect, banner_state, cursor_pos, canvas);
    }

    // 聚合告警降级条（单条汇总 BannerDesc + 查看详情动作，不堆叠多层横幅）
    if let Some(agg_rect) = content_layout.aggregated_alert_rect {
        let count = collect_aggregated_alerts(state).len();
        let summary = s.fmt_alert_aggregated_summary(count);
        let banner = BannerDesc::new(agg_rect, summary, Severity::Warning)
            .with_action(NoticeAction::new("view_alerts", s.alert_view_all))
            .dismissible(false);
        canvas.emit_widget(
            NODE_AGGREGATED_ALERT,
            &banner,
            agg_rect,
            ControlState::default(),
            &Default::default(),
        );
    }

    // 可手动关闭的操作反馈条（Gap #22）
    if let (Some(fb_rect), Some(feedback)) = (content_layout.feedback_banner_rect, &state.feedback)
    {
        let (severity, msg) = match feedback {
            FeedbackBanner::Info(m) => (Severity::Info, m.as_str()),
            FeedbackBanner::Error(m) => (Severity::Error, m.as_str()),
        };
        let alert = AlertDesc::new(fb_rect, severity, msg).dismissible();
        canvas.emit_widget(
            NODE_FEEDBACK_ALERT,
            &alert,
            fb_rect,
            ControlState::default(),
            &Default::default(),
        );
    }

    let body_rect = content_layout.page_body_rect;
    canvas.push_clip(body_rect);

    draw_toolbar_buttons(
        &compute_page_toolbar_buttons(state, body_rect),
        cursor_pos,
        canvas,
    );
    let list_rect = page_content_below_toolbar(body_rect);

    match state.page {
        NavPage::Tasks => draw_tasks_page(state, list_rect, scroll_y, cursor_pos, canvas),
        NavPage::Logs => draw_logs_page(state, list_rect, canvas),
        NavPage::Env => draw_env_page(state, list_rect, scroll_y, canvas),
        NavPage::Shims => draw_shims_page(state, list_rect, scroll_y, canvas),
        NavPage::Config => draw_config_page(state, list_rect, scroll_y, canvas),
        NavPage::Bootstrap => draw_bootstrap_page(state, list_rect, scroll_y, canvas),
        NavPage::System => draw_system_page(state, list_rect, scroll_y, canvas),
        NavPage::Settings => {}
    }

    canvas.pop_clip();
    compute_content_hit_targets_with_scroll(state, &content_layout, scroll_y)
}

fn draw_shell_update_badge(
    state: &UiState,
    nav_layout: &NavigationViewLayout,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    if matches!(state.update_badge, UpdateStatusBadgeState::Hidden) {
        return;
    }
    let badge_rect = nav_layout
        .rows
        .iter()
        .find(|row| row.item_id() == Some(NAVIGATION_VIEW_SETTINGS_ID))
        .map(|row| {
            let size = 14.0;
            Rect::new(
                (row.rect.origin.x + row.rect.size.x - size - 10.0).max(row.rect.origin.x + 4.0),
                row.rect.origin.y + (row.rect.size.y - size) * 0.5,
                size,
                size,
            )
        })
        .unwrap_or_else(|| {
            Rect::new(
                nav_layout.pane_rect.origin.x + 12.0,
                (nav_layout.pane_rect.origin.y + nav_layout.pane_rect.size.y - 36.0)
                    .max(nav_layout.pane_rect.origin.y + 8.0),
                14.0,
                14.0,
            )
        });
    let desc = UpdateStatusBadgeDesc::new(badge_rect, state.update_badge)
        .with_compact_dot(true)
        .with_z(625);
    let out = emit_update_status_badge(
        NODE_UPDATE_BADGE,
        &desc,
        control_state_for(badge_rect, cursor_pos, false, false),
        &[],
    );
    canvas.widget(out);
}

fn draw_shell_update_banner(
    state: &UiState,
    banner_rect: Rect,
    banner_state: &UpdateBannerState,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    let locale = Locale::from_tag(&state.settings.builtin().language.locale);
    let desc = UpdateBannerDesc::new(banner_rect, banner_state.clone())
        .with_labels(localized_banner_labels(
            locale,
            state.update_banner_managed_readonly,
        ))
        .with_z(620);
    let layout = desc.layout();
    let parts = UpdateBannerPartStates {
        container: control_state_for(banner_rect, cursor_pos, false, false),
        primary: control_state_for(layout.primary_button_rect, cursor_pos, false, false),
        secondary: layout
            .secondary_button_rect
            .map_or_else(ControlState::default, |r| {
                control_state_for(r, cursor_pos, false, false)
            }),
        dismiss: layout
            .dismiss_button_rect
            .map_or_else(ControlState::default, |r| {
                control_state_for(r, cursor_pos, false, false)
            }),
    };
    let mut text_ctx = canvas.text_ctx();
    let out = emit_update_banner_with_shaper(NODE_UPDATE_BANNER, &desc, parts, |text, r, size| {
        let align_x = if r == layout.text_rect {
            AlignX::Left
        } else {
            AlignX::Center
        };
        text_ctx.shape_line_ellipsized(text, r, size, 400, align_x, AlignY::Middle)
    });
    canvas.widget(out);
}

/// 兼容旧无状态绘制接口（内部创建临时 `NavigationShell` 并按非云母底色渲染）。
pub fn draw_content(state: &UiState, content: Rect, canvas: &mut UiCanvas<'_>) -> Vec<HitTarget> {
    let mut shell = build_navigation_shell(state);
    draw_with_navigation(state, &mut shell, content, false, canvas)
}

fn draw_toolbar_buttons(
    buttons: &[ToolbarButton],
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    let mut idx = 0usize;
    while idx < buttons.len() {
        if let Some(group_id) = buttons[idx].segment_group {
            let start = idx;
            while idx < buttons.len() && buttons[idx].segment_group == Some(group_id) {
                idx += 1;
            }
            draw_segmented_group(&buttons[start..idx], group_id, cursor_pos, canvas);
            continue;
        }

        let btn = &buttons[idx];
        let node_id = NODE_TOOLBAR_BASE + idx as u64;
        if btn.is_toggle {
            let toggle = ToggleButtonDesc::new(btn.rect, &btn.label, btn.active);
            let st = ToggleButtonState::new(btn.active);
            canvas.emit_widget(
                node_id,
                &toggle,
                btn.rect,
                control_state_for(btn.rect, cursor_pos, btn.active, false),
                &st,
            );
        } else {
            let variant = if btn.danger {
                ButtonVariant::Danger
            } else if btn.active {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            };
            let mut desc = ButtonDesc::label(&btn.label)
                .variant(variant)
                .size(ButtonSize::Md);
            if let Some(icon) = btn.icon {
                desc = desc.shell_icon(icon);
            }
            canvas.emit_widget(
                node_id,
                &desc,
                btn.rect,
                control_state_for(btn.rect, cursor_pos, btn.active, false),
                &SpinnerState::default(),
            );
        }
        idx += 1;
    }
}

fn draw_segmented_group(
    items: &[ToolbarButton],
    group_id: u8,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    if items.is_empty() {
        return;
    }
    let first = items[0].rect;
    let last = items[items.len() - 1].rect;
    let group_rect = Rect::new(
        first.origin.x,
        first.origin.y,
        (last.origin.x + last.size.x - first.origin.x).max(60.0),
        first.size.y,
    );
    let label_refs: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    let selected = items.iter().position(|i| i.active).unwrap_or(0);
    let seg = SegmentedDesc::new(group_rect, &label_refs);
    let st = SegmentedState::new(selected);
    let ctrl = control_state_for(group_rect, cursor_pos, false, false);
    canvas.emit_widget(
        NODE_SEGMENT_BASE + u64::from(group_id),
        &seg,
        group_rect,
        ctrl,
        &st,
    );
}
