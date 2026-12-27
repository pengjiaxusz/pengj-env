use unbound_headless::{Frame, FrameBuilder, Harness, NodeKind, Report};
use unbound_math::{Rect, Vec2};
use unbound_theme::{Palette, ThemeKind, ThemePreference, Token};

use crate::scene::{
    INFO_ROW_HEIGHT, OFFLINE_BANNER_TEXT, ROW_GAP, TASK_ROW_HEIGHT, build_navigation_shell,
    compute_content_layout, compute_page_toolbar_buttons, page_content_below_toolbar,
    page_header_title,
};
use crate::state::{FeedbackBanner, NavPage, UiState};

pub const DEFAULT_VIEWPORT: Rect = Rect::new(0.0, 0.0, 1120.0, 720.0);

#[derive(Debug, Clone, Copy)]
pub struct ResolvedColors {
    pub kind: ThemeKind,
    pub surface_bg: [u8; 3],
    pub sidebar_bg: [u8; 3],
    pub card_bg: [u8; 3],
    pub text_primary: [u8; 3],
    pub text_secondary: [u8; 3],
    pub banner_bg: [u8; 3],
    pub banner_fg: [u8; 3],
}

pub fn resolve_theme_colors(mode: ThemePreference) -> (Palette, ResolvedColors) {
    match mode.resolve(true) {
        ThemeKind::Dark | ThemeKind::HighContrast => {
            let colors = ResolvedColors {
                kind: ThemeKind::Dark,
                surface_bg: [24, 24, 28],
                sidebar_bg: [32, 32, 38],
                card_bg: [40, 42, 48],
                text_primary: [242, 244, 248],
                text_secondary: [188, 194, 206],
                banner_bg: [120, 62, 16],
                banner_fg: [255, 248, 235],
            };
            let palette = Palette::from_srgb8(
                ThemeKind::Dark,
                &[
                    (Token::new(1), [24, 24, 28, 255]),
                    (Token::new(2), [32, 32, 38, 255]),
                    (Token::new(3), [40, 42, 48, 255]),
                    (Token::new(4), [242, 244, 248, 255]),
                ],
            );
            (palette, colors)
        }
        ThemeKind::Light => {
            let colors = ResolvedColors {
                kind: ThemeKind::Light,
                surface_bg: [246, 247, 250],
                sidebar_bg: [236, 238, 244],
                card_bg: [255, 255, 255],
                text_primary: [20, 24, 32],
                text_secondary: [68, 76, 90],
                banner_bg: [255, 236, 196],
                banner_fg: [72, 40, 4],
            };
            let palette = Palette::from_srgb8(
                ThemeKind::Light,
                &[
                    (Token::new(1), [246, 247, 250, 255]),
                    (Token::new(2), [236, 238, 244, 255]),
                    (Token::new(3), [255, 255, 255, 255]),
                    (Token::new(4), [20, 24, 32, 255]),
                ],
            );
            (palette, colors)
        }
    }
}

pub fn build_frame(state: &UiState, viewport: Rect) -> Frame {
    let (_palette, colors) = resolve_theme_colors(state.theme);
    let mut shell = build_navigation_shell(state);
    let nav_layout = shell.sync_bounds(viewport).clone();
    let content_layout = compute_content_layout(state, &nav_layout);

    let mut b = FrameBuilder::new(viewport);
    b.open(NodeKind::Container, viewport, "Root");

    b.open(NodeKind::Container, nav_layout.pane_rect, "NavigationPane");
    for (idx, row) in nav_layout.rows.iter().enumerate() {
        let Some(item_id) = row.item_id() else {
            continue;
        };
        let label = format!("NavItem {item_id} #{idx}");
        b.open(
            NodeKind::Interactive {
                min_size: NodeKind::DEFAULT_MIN_SIZE,
                occluded: false,
            },
            row.rect,
            &label,
        );
        let text_rect = inset_rect(row.rect, 12.0, 8.0);
        b.open(
            NodeKind::Text {
                ink: text_rect,
                ellipsis: true,
            },
            text_rect,
            &label,
        );
        b.set_text_colors(colors.text_primary, colors.sidebar_bg);
        b.close();
        b.close();
    }
    b.close();

    b.open(
        NodeKind::Container,
        nav_layout.content_rect,
        "NavigationContent",
    );

    if let Some(header_rect) = content_layout.header_rect {
        b.open(NodeKind::Container, header_rect, "NavigationHeader");
        let title_right = content_layout
            .reload_rect
            .map_or(header_rect.origin.x + header_rect.size.x - 24.0, |r| {
                r.origin.x - 16.0
            });
        let title_x = header_rect.origin.x + 58.0;
        let title_rect = Rect::new(
            title_x,
            header_rect.origin.y + 6.0,
            (title_right - title_x).max(80.0),
            (header_rect.size.y - 12.0).max(20.0),
        );
        b.open(
            NodeKind::Text {
                ink: title_rect,
                ellipsis: true,
            },
            title_rect,
            page_header_title(state.page),
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();

        if let Some(reload_rect) = content_layout.reload_rect {
            b.open(
                NodeKind::Interactive {
                    min_size: NodeKind::DEFAULT_MIN_SIZE,
                    occluded: false,
                },
                reload_rect,
                "Button Reload",
            );
            let reload_text = inset_rect(reload_rect, 12.0, 8.0);
            b.open(
                NodeKind::Text {
                    ink: reload_text,
                    ellipsis: false,
                },
                reload_text,
                "Reload",
            );
            b.set_text_colors(colors.text_primary, colors.card_bg);
            b.close();
            b.close();
        }
        b.close();
    }

    if let Some(banner_rect) = content_layout.offline_banner_rect {
        b.open(NodeKind::Container, banner_rect, "OfflineBanner");
        let banner_text = inset_rect(banner_rect, 16.0, 8.0);
        b.open(
            NodeKind::Text {
                ink: banner_text,
                ellipsis: true,
            },
            banner_text,
            OFFLINE_BANNER_TEXT,
        );
        b.set_text_colors(colors.banner_fg, colors.banner_bg);
        b.close();
        b.close();
    }

    if let (Some(ub_rect), Some(_banner)) =
        (content_layout.update_banner_rect, &state.update_banner)
    {
        b.open(NodeKind::Container, ub_rect, "UpdateBanner");
        let ub_text = inset_rect(ub_rect, 16.0, 8.0);
        b.open(
            NodeKind::Text {
                ink: ub_text,
                ellipsis: true,
            },
            ub_text,
            "Update Banner",
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }

    if let (Some(fb_rect), Some(feedback)) = (content_layout.feedback_banner_rect, &state.feedback)
    {
        let msg = match feedback {
            FeedbackBanner::Info(m) | FeedbackBanner::Error(m) => m.as_str(),
        };
        b.open(NodeKind::Container, fb_rect, "FeedbackBanner");
        let fb_text = inset_rect(fb_rect, 12.0, 6.0);
        b.open(
            NodeKind::Text {
                ink: fb_text,
                ellipsis: true,
            },
            fb_text,
            msg,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }

    let body_rect = content_layout.page_body_rect;
    b.open(NodeKind::Container, body_rect, "PageBody");
    b.set_scrollable(true);
    b.set_clip(body_rect);

    let toolbar_buttons = compute_page_toolbar_buttons(state, body_rect);
    for btn in &toolbar_buttons {
        b.open(
            NodeKind::Interactive {
                min_size: NodeKind::DEFAULT_MIN_SIZE,
                occluded: false,
            },
            btn.rect,
            &format!("Toolbar {}", btn.label),
        );
        let txt_rect = inset_rect(btn.rect, 8.0, 6.0);
        b.open(
            NodeKind::Text {
                ink: txt_rect,
                ellipsis: true,
            },
            txt_rect,
            &btn.label,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }

    let list_rect = page_content_below_toolbar(body_rect);
    match state.page {
        NavPage::Tasks => build_tasks_page(&mut b, state, list_rect, colors),
        NavPage::Logs => build_logs_page(&mut b, state, list_rect, colors),
        NavPage::Env => build_info_list_page(
            &mut b,
            &[
                format!("Env Scope: {:?}", state.env_scope),
                state.env_preview.as_ref().map_or_else(
                    || String::from("Env Preview: not loaded"),
                    |p| p.summary.clone(),
                ),
            ],
            list_rect,
            colors,
            "EnvRow",
        ),
        NavPage::Shims => build_info_list_page(
            &mut b,
            &[state.shims_preview.as_ref().map_or_else(
                || String::from("Shims Preview: not loaded"),
                |p| p.summary.clone(),
            )],
            list_rect,
            colors,
            "ShimsRow",
        ),
        NavPage::Config => build_info_list_page(
            &mut b,
            &[
                format!("Config Repo: {}", state.repo_status.summary),
                format!("Config Dir: {}", state.config_overview.config_dir),
                format!("State Dir: {}", state.config_overview.state_dir),
                format!("Plan Items: {}", state.plan_items.len()),
            ],
            list_rect,
            colors,
            "ConfigRow",
        ),
        NavPage::Bootstrap => build_info_list_page(
            &mut b,
            &[
                format!("Bootstrap Steps: {}", state.bootstrap_step_count),
                format!("Bootstrap Mode: {}", state.bootstrap_mode.as_str()),
            ],
            list_rect,
            colors,
            "BootstrapRow",
        ),
        NavPage::System => build_info_list_page(
            &mut b,
            &[
                format!("Version: {}", state.doctor.version),
                format!("Backend: {}", state.doctor.backend),
                format!("Agent IPC: {}", state.doctor.agent_endpoint),
            ],
            list_rect,
            colors,
            "SystemRow",
        ),
        NavPage::Settings => {
            b.open(NodeKind::Container, body_rect, "UnifiedSettingsHost");
            b.close();
        }
    }

    b.close();
    b.close();
    b.close();
    b.build()
}

fn build_tasks_page(
    b: &mut FrameBuilder,
    state: &UiState,
    body_rect: Rect,
    colors: ResolvedColors,
) {
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_rect = Rect::new(
            body_rect.origin.x,
            body_rect.origin.y,
            body_rect.size.x.max(200.0),
            TASK_ROW_HEIGHT,
        );
        b.open(NodeKind::Container, empty_rect, "EmptyTasksCard");
        let text_rect = inset_rect(empty_rect, 14.0, 10.0);
        b.open(
            NodeKind::Text {
                ink: text_rect,
                ellipsis: true,
            },
            text_rect,
            "No managed tasks match current filters",
        );
        b.set_text_colors(colors.text_secondary, colors.card_bg);
        b.close();
        b.close();
        return;
    }

    for (idx, task) in visible.iter().enumerate() {
        let row_y = body_rect.origin.y + (idx as f32) * (TASK_ROW_HEIGHT + ROW_GAP);
        let row_rect = Rect::new(
            body_rect.origin.x,
            row_y,
            body_rect.size.x.max(240.0),
            TASK_ROW_HEIGHT,
        );
        if row_rect.origin.y + row_rect.size.y > body_rect.origin.y + body_rect.size.y {
            break;
        }
        let row_label = format!("TaskRow {}", task.name);
        b.open(NodeKind::Container, row_rect, &row_label);

        let action_space = if state.controls_enabled() {
            284.0
        } else {
            24.0
        };
        let info_rect = Rect::new(
            row_rect.origin.x + 34.0,
            row_rect.origin.y + 10.0,
            (row_rect.size.x - action_space - 34.0).max(80.0),
            20.0,
        );
        let mut info_parts = vec![
            task.name.clone(),
            format!("{:?}", task.state),
            format!("{:?}", task.scope),
            format!("restarts={}", task.restart_count),
        ];
        if task.adopted {
            info_parts.push(String::from("adopted"));
        }
        if task.health_status != pengj_env_core::supervisor::HealthStatus::Disabled {
            info_parts.push(format!("health={:?}", task.health_status));
        }
        if task.cooldown_until_ms.is_some() {
            info_parts.push(String::from("cooldown"));
        }
        let info_text = info_parts.join(" | ");
        b.open(
            NodeKind::Text {
                ink: info_rect,
                ellipsis: true,
            },
            info_rect,
            &info_text,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();

        if state.controls_enabled() {
            let btn_y = row_rect.origin.y + (row_rect.size.y - 28.0) * 0.5;
            let restart_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 178.0,
                btn_y,
                82.0,
                28.0,
            );
            b.open(
                NodeKind::Interactive {
                    min_size: NodeKind::DEFAULT_MIN_SIZE,
                    occluded: false,
                },
                restart_rect,
                &format!("Restart {}", task.name),
            );
            let restart_txt = inset_rect(restart_rect, 8.0, 6.0);
            b.open(
                NodeKind::Text {
                    ink: restart_txt,
                    ellipsis: false,
                },
                restart_txt,
                "Restart",
            );
            b.set_text_colors(colors.text_primary, colors.card_bg);
            b.close();
            b.close();

            let stop_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 88.0,
                btn_y,
                72.0,
                28.0,
            );
            b.open(
                NodeKind::Interactive {
                    min_size: NodeKind::DEFAULT_MIN_SIZE,
                    occluded: false,
                },
                stop_rect,
                &format!("Stop {}", task.name),
            );
            let stop_txt = inset_rect(stop_rect, 8.0, 6.0);
            b.open(
                NodeKind::Text {
                    ink: stop_txt,
                    ellipsis: false,
                },
                stop_txt,
                "Stop",
            );
            b.set_text_colors(colors.text_primary, colors.card_bg);
            b.close();
            b.close();
        }
        b.close();
    }
}

fn build_logs_page(b: &mut FrameBuilder, state: &UiState, body_rect: Rect, colors: ResolvedColors) {
    let lines = state.filtered_logs();
    let header_rect = Rect::new(
        body_rect.origin.x + 16.0,
        body_rect.origin.y + 10.0,
        (body_rect.size.x - 32.0).max(120.0),
        24.0,
    );
    let selected = state.selected_task.as_deref().unwrap_or("<none>");
    b.open(
        NodeKind::Text {
            ink: header_rect,
            ellipsis: true,
        },
        header_rect,
        &format!("Logs for {selected} ({} lines)", lines.len()),
    );
    b.set_text_colors(colors.text_primary, colors.card_bg);
    b.close();

    for (idx, line) in lines.iter().enumerate() {
        let y = body_rect.origin.y + 42.0 + (idx as f32) * 22.0;
        if y + 20.0 > body_rect.origin.y + body_rect.size.y - 10.0 {
            break;
        }
        let line_rect = Rect::new(
            body_rect.origin.x + 16.0,
            y,
            (body_rect.size.x - 32.0).max(120.0),
            20.0,
        );
        b.open(
            NodeKind::Text {
                ink: line_rect,
                ellipsis: true,
            },
            line_rect,
            line,
        );
        b.set_text_colors(colors.text_secondary, colors.card_bg);
        b.close();
    }
}

fn build_info_list_page(
    b: &mut FrameBuilder,
    rows: &[String],
    body_rect: Rect,
    colors: ResolvedColors,
    prefix: &str,
) {
    for (idx, text) in rows.iter().enumerate() {
        let y = body_rect.origin.y + (idx as f32) * (INFO_ROW_HEIGHT + ROW_GAP);
        if y + INFO_ROW_HEIGHT > body_rect.origin.y + body_rect.size.y {
            break;
        }
        let row_rect = Rect::new(
            body_rect.origin.x,
            y,
            body_rect.size.x.max(160.0),
            INFO_ROW_HEIGHT,
        );
        b.open(NodeKind::Container, row_rect, &format!("{prefix} {idx}"));
        let txt_rect = inset_rect(row_rect, 14.0, 10.0);
        b.open(
            NodeKind::Text {
                ink: txt_rect,
                ellipsis: true,
            },
            txt_rect,
            text,
        );
        b.set_text_colors(colors.text_primary, colors.card_bg);
        b.close();
        b.close();
    }
}

fn inset_rect(rect: Rect, dx: f32, dy: f32) -> Rect {
    Rect::new(
        rect.origin.x + dx,
        rect.origin.y + dy,
        (rect.size.x - dx * 2.0).max(Vec2::new(1.0, 1.0).x),
        (rect.size.y - dy * 2.0).max(Vec2::new(1.0, 1.0).y),
    )
}

pub fn verify_layout(state: &UiState, viewport: Rect) -> Report {
    let frame = build_frame(state, viewport);
    Harness::run(&frame)
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_VIEWPORT, verify_layout};
    use crate::client::{
        AggregatedStatus, ConfigOverview, DoctorSummary, ScopeConnectionState, TaskViewItem,
    };
    use crate::state::{NavPage, UiState};
    use crate::state::{UiAction, reduce};
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use unbound_theme::ThemePreference;

    fn populated_state(offline: bool) -> UiState {
        let mut state = UiState::default();
        reduce(
            &mut state,
            UiAction::ApplyStatus(Box::new(AggregatedStatus {
                agent_connection: if offline {
                    ScopeConnectionState::Offline
                } else {
                    ScopeConnectionState::Online
                },
                service_connection: if offline {
                    ScopeConnectionState::Offline
                } else {
                    ScopeConnectionState::Online
                },
                offline_fallback: offline,
                tasks: vec![
                    TaskViewItem {
                        name: String::from("example-daemon"),
                        kind: TaskKind::Daemon,
                        scope: RuntimeScope::User,
                        privilege: PrivilegeLevel::User,
                        state: TaskState::Running,
                        pid: Some(4200),
                        restart_count: 1,
                        consecutive_failures: 0,
                        source_label: String::from("config.toml"),
                        command: String::from("example-daemon"),
                        args: Vec::new(),
                        cwd: None,
                        env_count: 0,
                        after: Vec::new(),
                        probe_summary: None,
                        last_exit_code: None,
                        adopted: false,
                        health_status: pengj_env_core::supervisor::HealthStatus::Healthy,
                        consecutive_health_failures: 0,
                        last_failure_reason: None,
                        cooldown_until_ms: None,
                    },
                    TaskViewItem {
                        name: String::from("example-app"),
                        kind: TaskKind::GuiApp,
                        scope: RuntimeScope::User,
                        privilege: PrivilegeLevel::User,
                        state: TaskState::AlreadyRunning,
                        pid: None,
                        restart_count: 0,
                        consecutive_failures: 0,
                        source_label: String::from("config.toml"),
                        command: String::from("example-app"),
                        args: Vec::new(),
                        cwd: None,
                        env_count: 0,
                        after: Vec::new(),
                        probe_summary: None,
                        last_exit_code: None,
                        adopted: true,
                        health_status: pengj_env_core::supervisor::HealthStatus::Disabled,
                        consecutive_health_failures: 0,
                        last_failure_reason: None,
                        cooldown_until_ms: None,
                    },
                ],
                config_overview: ConfigOverview {
                    config_dir: String::from("/etc/example"),
                    state_dir: String::from("/var/example"),
                    active_profiles: vec![String::from("desktop")],
                    strict_elevated_acl: false,
                    task_order: vec![String::from("example-daemon"), String::from("example-app")],
                    validation_error: None,
                },
                bootstrap_steps: Vec::new(),
                bootstrap_status: None,
                plan_items: Vec::new(),
                doctor: DoctorSummary {
                    version: String::from("0.5.1"),
                    backend: String::from("linux"),
                    agent_endpoint: String::from("unix:///tmp/agent.sock"),
                    ..DoctorSummary::default()
                },
                repo_status: crate::client::RepoStatusView::default(),
            })),
        );
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: vec![
                    String::from("[1000][stdout] daemon ready"),
                    String::from("[1001][stdout] listening on loopback"),
                ],
            },
        );
        state
    }

    #[test]
    fn all_eight_pages_themes_and_offline_modes_pass_unbound_headless_harness() {
        for offline in [false, true] {
            for theme in [
                ThemePreference::System,
                ThemePreference::Dark,
                ThemePreference::Light,
            ] {
                for page in [
                    NavPage::Tasks,
                    NavPage::Logs,
                    NavPage::Env,
                    NavPage::Shims,
                    NavPage::Config,
                    NavPage::Bootstrap,
                    NavPage::System,
                    NavPage::Settings,
                ] {
                    let mut state = populated_state(offline);
                    state.theme = theme;
                    crate::state::set_store_theme_preference(&mut state.settings, theme);
                    state.page = page;
                    state.env_preview = Some(crate::client::EnvSyncPreviewView {
                        scope: pengj_env_core::env_sync::EnvScope::All,
                        dry_run: true,
                        summary: String::from("Env plan (All, Linux): 1 change(s), 0 unchanged"),
                        change_count: 1,
                        lines: vec![String::from("[ADD][user] DEMO = /tmp/demo")],
                        warnings: Vec::new(),
                    });
                    state.shims_preview = Some(crate::client::ShimsPreviewView {
                        dry_run: true,
                        summary: String::from("Shims preview (Wrapper): +1 ~0 -0 =0 skip=0"),
                        item_count: 1,
                        lines: vec![String::from("[CREATE] DemoApp (new discovered app)")],
                        warnings: Vec::new(),
                    });

                    let report = verify_layout(&state, DEFAULT_VIEWPORT);
                    assert!(
                        report.is_clean(),
                        "layout failed for offline={offline} theme={theme:?} page={page:?}: {}",
                        report.to_json()
                    );
                    assert!(report.nodes > 5);
                }
            }
        }
    }

    #[test]
    fn empty_offline_state_passes_unbound_headless_harness() {
        let state = UiState::default();
        let report = verify_layout(&state, DEFAULT_VIEWPORT);
        assert!(
            report.is_clean(),
            "default empty offline layout failed: {}",
            report.to_json()
        );
    }

    #[test]
    fn tasks_observability_states_pass_unbound_headless_harness() {
        let mut state = populated_state(false);
        state.tasks.push(TaskViewItem {
            name: String::from("unhealthy-worker"),
            kind: TaskKind::Daemon,
            scope: RuntimeScope::User,
            privilege: PrivilegeLevel::User,
            state: TaskState::CircuitOpen,
            pid: None,
            restart_count: 4,
            consecutive_failures: 3,
            source_label: String::from("20-workers.toml"),
            command: String::from("worker"),
            args: vec![String::from("--port"), String::from("9090")],
            cwd: None,
            env_count: 2,
            after: Vec::new(),
            probe_summary: Some(String::from("tcp://127.0.0.1:9090 (1000ms)")),
            last_exit_code: Some(137),
            adopted: false,
            health_status: pengj_env_core::supervisor::HealthStatus::Unhealthy,
            consecutive_health_failures: 3,
            last_failure_reason: Some(String::from("HTTP 503 Service Unavailable")),
            cooldown_until_ms: Some(u64::MAX),
        });
        state.page = NavPage::Tasks;
        let report = verify_layout(&state, DEFAULT_VIEWPORT);
        assert!(
            report.is_clean(),
            "observability tasks layout failed: {}",
            report.to_json()
        );
        assert!(report.nodes > 5);
    }
}
