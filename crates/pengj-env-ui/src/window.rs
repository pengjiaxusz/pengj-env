//! 基于 `unbound-ui` 高层入口与异步后台线程的原生桌面窗口宿主。
//!
//! 全部 IPC 状态拉取、日志读取、控制命令、开机引导与自更新均在独立后台线程异步执行，
//! 仅在数据就绪时通过 `WakeHandle::wake()` 唤醒 `FramePacer` 重绘；
//! 并在 `poll_updates` 中推进 `NavigationShell::tick_now()` 弹簧动效实现丝滑侧栏折叠。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pengj_env_core::RuntimeScope;
use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use unbound_ui::{
    AppConfig, AppContext, AppIcon, NavigationShell, NavigationViewEvent, StartupHandle, ThemeKind,
    UiCanvas, UnboundApp, Vec2, WakeHandle, run_app,
};

use crate::client::{
    AggregatedStatus, BootstrapOperation, BootstrapPreviewView, ControlPlaneClient,
    EnvSyncPreviewView, ScopeConnectionState, ShimsPreviewView, UpdateCheckView,
};
use crate::layout::DEFAULT_VIEWPORT;
use crate::scene::{
    HitAction, HitTarget, NAV_ID_THEME, build_navigation_shell, draw_with_navigation_and_cursor,
    hit_test,
    id_to_nav_page, sync_navigation_shell,
};
use crate::state::{ConfirmAction, FeedbackBanner, NavPage, ThemeMode, UiAction, UiState, reduce};

/// 原生窗口宿主启动参数。
#[derive(Debug, Clone)]
pub struct WindowHostConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub refresh_interval: Duration,
}

impl Default for WindowHostConfig {
    fn default() -> Self {
        Self {
            title: String::from("pengj-env"),
            width: DEFAULT_VIEWPORT.size.x as u32,
            height: DEFAULT_VIEWPORT.size.y as u32,
            refresh_interval: Duration::from_secs(2),
        }
    }
}

/// 后台工作线程发回 UI 线程的非阻塞增量更新。
enum WorkerUpdate {
    StatusAndLogs {
        status: Box<AggregatedStatus>,
        logs: Option<(String, Vec<String>)>,
    },
    Logs {
        task: String,
        lines: Vec<String>,
    },
    ValidationSummary(String),
    BootstrapPreview(BootstrapPreviewView),
    UpdateStatus(UpdateCheckView),
    UpdatePreview(String),
    EnvPreview(EnvSyncPreviewView),
    ShimsPreview(ShimsPreviewView),
    Feedback(FeedbackBanner),
}

/// UI 线程发往后台工作线程的异步指令。
enum WorkerCommand {
    FetchLogs {
        task: String,
        scope: RuntimeScope,
        limit: usize,
    },
    RestartTask {
        name: String,
        scope: RuntimeScope,
        log_limit: usize,
    },
    StopTask {
        name: String,
        scope: RuntimeScope,
        log_limit: usize,
    },
    LaunchElevated {
        name: String,
        log_limit: usize,
    },
    Reload {
        agent_online: bool,
        service_online: bool,
        selected_task: Option<String>,
        log_limit: usize,
    },
    StartAgent {
        log_limit: usize,
    },
    Shutdown {
        scope: RuntimeScope,
        log_limit: usize,
    },
    ValidateConfig,
    RunBootstrap {
        op: BootstrapOperation,
        mode: BootstrapMode,
        dry_run: bool,
        log_limit: usize,
    },
    CheckUpdate,
    SelfUpdate {
        dry_run: bool,
    },
    PreviewEnv {
        scope: EnvScope,
    },
    ApplyEnv {
        scope: EnvScope,
    },
    ScanShims,
    SyncShims {
        dry_run: bool,
    },
}

/// 构造 `pengj-env` 专属多分辨率应用图标（同时用于任务栏、标题栏与启动画面）。
#[must_use]
pub fn load_app_icon() -> Option<AppIcon> {
    AppIcon::from_png_frames(&[crate::icon::ICON_256_PNG, crate::icon::ICON_32_PNG]).ok()
}

/// 实现 `unbound_ui::UnboundApp` 的桌面客户端应用。
pub struct PengjEnvDesktopApp<C: ControlPlaneClient + 'static> {
    client: Arc<C>,
    state: UiState,
    nav_shell: NavigationShell,
    hit_targets: Vec<HitTarget>,
    cursor_pos: Option<Vec2>,
    hovered_action: Option<HitAction>,
    refresh_interval: Duration,
    updates_rx: mpsc::Receiver<WorkerUpdate>,
    updates_tx: mpsc::Sender<WorkerUpdate>,
    cmd_tx: Option<mpsc::Sender<WorkerCommand>>,
    stop_flag: Arc<AtomicBool>,
    initial_fetch_done: Arc<AtomicBool>,
    startup_handle: Arc<Mutex<Option<StartupHandle>>>,
    worker: Option<JoinHandle<()>>,
}

impl<C: ControlPlaneClient + 'static> Drop for PengjEnvDesktopApp<C> {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.cmd_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl<C: ControlPlaneClient + 'static> PengjEnvDesktopApp<C> {
    /// 构建桌面客户端应用；真实 IPC 轮询将在后台线程非阻塞运行。
    pub fn new(client: C, state: UiState, refresh_interval: Duration) -> Self {
        let (updates_tx, updates_rx) = mpsc::channel();
        let nav_shell = build_navigation_shell(&state);
        Self {
            client: Arc::new(client),
            state,
            nav_shell,
            hit_targets: Vec::new(),
            cursor_pos: None,
            hovered_action: None,
            refresh_interval,
            updates_rx,
            updates_tx,
            cmd_tx: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            initial_fetch_done: Arc::new(AtomicBool::new(false)),
            startup_handle: Arc::new(Mutex::new(None)),
            worker: None,
        }
    }

    /// 只读访问当前视图状态（便于单元测试）。
    pub fn state(&self) -> &UiState {
        &self.state
    }

    fn dispatch_worker_command(&self, cmd: WorkerCommand) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    fn fetch_selected_task_logs(&self) {
        if let Some(selected) = self.state.selected_task.clone()
            && let Some(task) = self.state.tasks.iter().find(|t| t.name == selected)
        {
            self.dispatch_worker_command(WorkerCommand::FetchLogs {
                task: selected,
                scope: task.scope,
                limit: self.state.log_limit,
            });
        }
    }

    fn execute_confirmed_action(&mut self, action: ConfirmAction) {
        reduce(&mut self.state, UiAction::SetPendingConfirm(None));
        match action {
            ConfirmAction::ShutdownAgent => {
                self.dispatch_worker_command(WorkerCommand::Shutdown {
                    scope: RuntimeScope::User,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::ShutdownService => {
                self.dispatch_worker_command(WorkerCommand::Shutdown {
                    scope: RuntimeScope::System,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::InstallBootstrap { mode } => {
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op: BootstrapOperation::Install,
                    mode,
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::UninstallBootstrap { mode } => {
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op: BootstrapOperation::Uninstall,
                    mode,
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::StartBootstrap { mode } => {
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op: BootstrapOperation::Start,
                    mode,
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::StopBootstrap { mode } => {
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op: BootstrapOperation::Stop,
                    mode,
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::SelfUpdate => {
                self.dispatch_worker_command(WorkerCommand::SelfUpdate { dry_run: false });
            }
            ConfirmAction::SyncEnv { scope } => {
                self.dispatch_worker_command(WorkerCommand::ApplyEnv { scope });
            }
            ConfirmAction::SyncShims => {
                self.dispatch_worker_command(WorkerCommand::SyncShims { dry_run: false });
            }
        }
    }

    /// 将内容区命中的交互动作派发至状态机与异步工作线程。
    pub fn handle_hit_action(&mut self, action: HitAction, ctx: Option<&mut AppContext>) {
        match action {
            HitAction::Navigate(page) => {
                reduce(&mut self.state, UiAction::Navigate(page));
                sync_navigation_shell(&mut self.nav_shell, &self.state);
                match page {
                    NavPage::Logs => self.fetch_selected_task_logs(),
                    NavPage::Env => self.dispatch_worker_command(WorkerCommand::PreviewEnv {
                        scope: self.state.env_scope,
                    }),
                    NavPage::Shims => {
                        self.dispatch_worker_command(WorkerCommand::SyncShims { dry_run: true });
                    }
                    _ => {}
                }
                if let Some(c) = ctx {
                    c.request_animation_frame();
                }
            }
            HitAction::ToggleTheme => {
                reduce(&mut self.state, UiAction::ToggleTheme);
                sync_navigation_shell(&mut self.nav_shell, &self.state);
                if let Some(c) = ctx {
                    c.set_theme(match self.state.theme {
                        ThemeMode::Dark => ThemeKind::Dark,
                        ThemeMode::Light => ThemeKind::Light,
                    });
                }
            }
            HitAction::ReloadAll => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::Reload {
                    agent_online: self.state.agent_connection == ScopeConnectionState::Online,
                    service_online: self.state.service_connection == ScopeConnectionState::Online,
                    selected_task: self.state.selected_task.clone(),
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::SetScopeFilter(filter) => {
                reduce(&mut self.state, UiAction::SetScopeFilter(filter));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SetStateFilter(filter) => {
                reduce(&mut self.state, UiAction::SetStateFilter(filter));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::StartAgent => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::StartAgent {
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::RequestConfirm(confirm) => {
                if self.state.pending_confirm == Some(confirm) {
                    self.execute_confirmed_action(confirm);
                } else {
                    reduce(&mut self.state, UiAction::SetPendingConfirm(Some(confirm)));
                    reduce(
                        &mut self.state,
                        UiAction::SetFeedback(FeedbackBanner::Info(
                            confirm.prompt_label().to_owned(),
                        )),
                    );
                }
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SelectTask(name) => {
                reduce(&mut self.state, UiAction::SelectTask(Some(name)));
                self.fetch_selected_task_logs();
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::CycleTask(delta) => {
                reduce(&mut self.state, UiAction::CycleSelectedTask(delta));
                self.fetch_selected_task_logs();
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SetLogLimit(limit) => {
                reduce(&mut self.state, UiAction::SetLogLimit(limit));
                self.fetch_selected_task_logs();
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ToggleLogsErrorsOnly => {
                let next = !self.state.logs_errors_only;
                reduce(&mut self.state, UiAction::SetLogsErrorsOnly(next));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::RefreshLogs => {
                self.fetch_selected_task_logs();
            }
            HitAction::RestartTask { name, scope } => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::RestartTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::StopTask { name, scope } => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::StopTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::LaunchElevated(name) => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::LaunchElevated {
                    name,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::ValidateConfig => {
                self.dispatch_worker_command(WorkerCommand::ValidateConfig);
            }
            HitAction::SetBootstrapMode(mode) => {
                reduce(&mut self.state, UiAction::SetBootstrapMode(mode));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::PreviewBootstrap { op } => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op,
                    mode: self.state.bootstrap_mode,
                    dry_run: true,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::CheckUpdate => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::CheckUpdate);
            }
            HitAction::DryRunSelfUpdate => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::SelfUpdate { dry_run: true });
            }
            HitAction::SetEnvScope(scope) => {
                reduce(&mut self.state, UiAction::SetEnvScope(scope));
                self.dispatch_worker_command(WorkerCommand::PreviewEnv { scope });
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::PreviewEnv => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::PreviewEnv {
                    scope: self.state.env_scope,
                });
            }
            HitAction::ScanShims => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::ScanShims);
            }
            HitAction::PreviewShims => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::SyncShims { dry_run: true });
            }
        }
    }

    fn drain_worker_updates(&mut self) -> bool {
        let mut changed = false;
        while let Ok(update) = self.updates_rx.try_recv() {
            changed = true;
            match update {
                WorkerUpdate::StatusAndLogs { status, logs } => {
                    reduce(&mut self.state, UiAction::ApplyStatus(status));
                    if let Some((task, lines)) = logs {
                        reduce(&mut self.state, UiAction::ApplyLogs { task, lines });
                    }
                }
                WorkerUpdate::Logs { task, lines } => {
                    reduce(&mut self.state, UiAction::ApplyLogs { task, lines });
                }
                WorkerUpdate::ValidationSummary(summary) => {
                    reduce(&mut self.state, UiAction::SetValidationSummary(summary));
                }
                WorkerUpdate::BootstrapPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetBootstrapPreview(preview));
                }
                WorkerUpdate::UpdateStatus(status) => {
                    reduce(&mut self.state, UiAction::SetUpdateStatus(status));
                }
                WorkerUpdate::UpdatePreview(preview) => {
                    reduce(&mut self.state, UiAction::SetUpdatePreview(preview));
                }
                WorkerUpdate::EnvPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetEnvPreview(preview));
                }
                WorkerUpdate::ShimsPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetShimsPreview(preview));
                }
                WorkerUpdate::Feedback(banner) => {
                    reduce(&mut self.state, UiAction::SetFeedback(banner));
                }
            }
        }
        changed
    }
}

impl<C: ControlPlaneClient + 'static> UnboundApp for PengjEnvDesktopApp<C> {
    fn title(&self) -> &str {
        "pengj-env"
    }

    fn subtitle(&self) -> &str {
        if self.state.offline_fallback {
            "Offline Read-Only"
        } else {
            "Connected"
        }
    }

    fn attach_startup(&mut self, handle: StartupHandle) {
        if self.initial_fetch_done.load(Ordering::SeqCst) {
            handle.mark_ready();
        }
        if let Ok(mut guard) = self.startup_handle.lock() {
            *guard = Some(handle);
        }
    }

    fn startup_ready(&self) -> bool {
        self.initial_fetch_done.load(Ordering::SeqCst)
    }

    fn attach_wakeup(&mut self, wake: WakeHandle) {
        if self.worker.is_some() {
            return;
        }
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        self.cmd_tx = Some(cmd_tx);

        let client = Arc::clone(&self.client);
        let updates_tx = self.updates_tx.clone();
        let stop_flag = Arc::clone(&self.stop_flag);
        let initial_fetch_done = Arc::clone(&self.initial_fetch_done);
        let startup_handle = Arc::clone(&self.startup_handle);
        let refresh_interval = self.refresh_interval;
        let initial_selected = Arc::new(Mutex::new(self.state.selected_task.clone()));
        let initial_limit = self.state.log_limit;

        let handle = thread::spawn(move || {
            let push_refresh = |sel: Option<String>, limit: usize| {
                let status = client.fetch_status();
                let picked = sel
                    .filter(|s| status.tasks.iter().any(|t| &t.name == s))
                    .or_else(|| status.tasks.first().map(|t| t.name.clone()));
                let logs = picked.as_ref().and_then(|name| {
                    let task = status.tasks.iter().find(|t| &t.name == name)?;
                    client
                        .fetch_logs(name, task.scope, limit)
                        .ok()
                        .map(|lines| (name.clone(), lines))
                });
                let _ = updates_tx.send(WorkerUpdate::StatusAndLogs {
                    status: Box::new(status),
                    logs,
                });
                wake.wake();
            };

            let start_sel = initial_selected.lock().ok().and_then(|g| g.clone());
            push_refresh(start_sel, initial_limit);
            initial_fetch_done.store(true, Ordering::SeqCst);
            if let Ok(guard) = startup_handle.lock()
                && let Some(h) = guard.as_ref()
            {
                h.mark_ready();
            }
            wake.wake();

            while !stop_flag.load(Ordering::SeqCst) {
                match cmd_rx.recv_timeout(refresh_interval) {
                    Ok(WorkerCommand::FetchLogs { task, scope, limit }) => {
                        if let Ok(lines) = client.fetch_logs(&task, scope, limit) {
                            let _ = updates_tx.send(WorkerUpdate::Logs { task, lines });
                            wake.wake();
                        }
                    }
                    Ok(WorkerCommand::RestartTask {
                        name,
                        scope,
                        log_limit,
                    }) => {
                        let banner = match client.restart_task(&name, scope) {
                            Ok(msg) => FeedbackBanner::Info(msg),
                            Err(err) => FeedbackBanner::Error(err),
                        };
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(Some(name), log_limit);
                    }
                    Ok(WorkerCommand::StopTask {
                        name,
                        scope,
                        log_limit,
                    }) => {
                        let banner = match client.stop_task(&name, scope) {
                            Ok(msg) => FeedbackBanner::Info(msg),
                            Err(err) => FeedbackBanner::Error(err),
                        };
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(Some(name), log_limit);
                    }
                    Ok(WorkerCommand::LaunchElevated { name, log_limit }) => {
                        let banner = match client.launch_elevated(&name) {
                            Ok(msg) => FeedbackBanner::Info(msg),
                            Err(err) => FeedbackBanner::Error(err),
                        };
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(Some(name), log_limit);
                    }
                    Ok(WorkerCommand::Reload {
                        agent_online,
                        service_online,
                        selected_task,
                        log_limit,
                    }) => {
                        let mut messages = Vec::new();
                        let mut failed = None;
                        if agent_online {
                            match client.reload(RuntimeScope::User) {
                                Ok(msg) => messages.push(msg),
                                Err(err) => failed = Some(err),
                            }
                        }
                        if failed.is_none() && service_online {
                            match client.reload(RuntimeScope::System) {
                                Ok(msg) => messages.push(msg),
                                Err(err) => failed = Some(err),
                            }
                        }
                        if let Some(err) = failed {
                            let _ =
                                updates_tx.send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            wake.wake();
                        } else {
                            if !messages.is_empty() {
                                let _ = updates_tx.send(WorkerUpdate::Feedback(
                                    FeedbackBanner::Info(messages.join("; ")),
                                ));
                            }
                            push_refresh(selected_task, log_limit);
                        }
                    }
                    Ok(WorkerCommand::StartAgent { log_limit }) => {
                        let banner = match client.start_agent() {
                            Ok(msg) => FeedbackBanner::Info(msg),
                            Err(err) => FeedbackBanner::Error(err),
                        };
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        thread::sleep(Duration::from_millis(250));
                        push_refresh(None, log_limit);
                    }
                    Ok(WorkerCommand::Shutdown { scope, log_limit }) => {
                        let banner = match client.shutdown(scope) {
                            Ok(msg) => FeedbackBanner::Info(msg),
                            Err(err) => FeedbackBanner::Error(err),
                        };
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(None, log_limit);
                    }
                    Ok(WorkerCommand::ValidateConfig) => {
                        match client.validate_config() {
                            Ok(msg) => {
                                let _ =
                                    updates_tx.send(WorkerUpdate::ValidationSummary(msg.clone()));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::RunBootstrap {
                        op,
                        mode,
                        dry_run,
                        log_limit,
                    }) => {
                        match client.run_bootstrap(op, mode, dry_run) {
                            Ok(preview) => {
                                let suffix = if dry_run { "preview" } else { "completed" };
                                let label = format!(
                                    "bootstrap {} ({}) {suffix}",
                                    preview.action,
                                    mode.as_str()
                                );
                                let _ = updates_tx.send(WorkerUpdate::BootstrapPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(label)));
                                if !dry_run {
                                    push_refresh(None, log_limit);
                                }
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::CheckUpdate) => {
                        match client.check_update() {
                            Ok(status) => {
                                let msg = if status.update_available {
                                    format!(
                                        "update available: {} -> {}",
                                        status.current, status.latest
                                    )
                                } else {
                                    format!("up to date ({})", status.current)
                                };
                                let _ = updates_tx.send(WorkerUpdate::UpdateStatus(status));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::SelfUpdate { dry_run }) => {
                        match client.self_update(dry_run, false, false) {
                            Ok(msg) => {
                                let _ = updates_tx.send(WorkerUpdate::UpdatePreview(msg.clone()));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::PreviewEnv { scope }) => {
                        match client.preview_env_sync(scope) {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::EnvPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::ApplyEnv { scope }) => {
                        match client.apply_env_sync(scope) {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::EnvPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::ScanShims) => {
                        match client.scan_shims() {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::ShimsPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Ok(WorkerCommand::SyncShims { dry_run }) => {
                        match client.sync_shims(dry_run) {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::ShimsPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                            }
                            Err(err) => {
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Error(err)));
                            }
                        }
                        wake.wake();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        push_refresh(None, initial_limit);
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        self.worker = Some(handle);
    }

    fn poll_updates(&mut self, ctx: &mut AppContext) {
        if self.drain_worker_updates() {
            ctx.invalidate();
        }
        // 持续推进 NavigationShell 侧栏折叠与指示条弹簧动画，收敛后自动恢复零重绘。
        if self.nav_shell.tick_now() {
            ctx.request_animation_frame();
        }
    }

    fn draw(&mut self, ctx: &AppContext, canvas: &mut UiCanvas<'_>) {
        self.hit_targets = draw_with_navigation_and_cursor(
            &self.state,
            &mut self.nav_shell,
            ctx.content_rect(),
            ctx.is_backdrop_active(),
            self.cursor_pos,
            canvas,
        );
    }

    fn on_pointer_move(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        let pos = Vec2::new(x, y);
        self.cursor_pos = Some(pos);
        let nav_changed = self.nav_shell.on_pointer_move(ctx.content_rect(), pos);
        let next_hover = hit_test(&self.hit_targets, x, y);
        let content_changed = next_hover != self.hovered_action;
        if content_changed {
            self.hovered_action = next_hover;
        }
        if nav_changed || content_changed {
            ctx.invalidate();
        }
    }

    fn on_click(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        if let Some(action) = hit_test(&self.hit_targets, x, y) {
            self.handle_hit_action(action, Some(ctx));
            return;
        }

        let events = self.nav_shell.on_click(ctx.content_rect(), Vec2::new(x, y));
        let mut animate = false;
        let mut navigated = false;
        for event in events {
            match event {
                NavigationViewEvent::ItemInvoked { item_id: id, .. } => {
                    if id == NAV_ID_THEME {
                        self.handle_hit_action(HitAction::ToggleTheme, Some(ctx));
                        navigated = true;
                    } else if let Some(page) = id_to_nav_page(id) {
                        self.handle_hit_action(HitAction::Navigate(page), Some(ctx));
                        navigated = true;
                        animate = true;
                    }
                }
                NavigationViewEvent::SelectionChanged {
                    selected_item_id: Some(id),
                    ..
                } => {
                    if let Some(page) = id_to_nav_page(id) {
                        self.handle_hit_action(HitAction::Navigate(page), Some(ctx));
                        navigated = true;
                        animate = true;
                    }
                }
                NavigationViewEvent::PaneOpening
                | NavigationViewEvent::PaneClosing
                | NavigationViewEvent::DisplayModeChanged { .. } => {
                    navigated = true;
                    animate = true;
                }
                _ => {}
            }
        }
        if animate {
            ctx.request_animation_frame();
        } else if navigated {
            ctx.invalidate();
        }
    }
}

/// 启动原生跨平台窗口（默认 Mica 云母、正式自绘标题栏、专属图标与启动画面）。
pub fn run_windowed<C: ControlPlaneClient + 'static>(
    client: C,
    initial_state: UiState,
    config: WindowHostConfig,
) -> Result<(), String> {
    let initial_theme = match initial_state.theme {
        ThemeMode::Dark => ThemeKind::Dark,
        ThemeMode::Light => ThemeKind::Light,
    };
    let app_cfg = AppConfig {
        title: config.title,
        width: config.width,
        height: config.height,
        initial_theme,
        icon: load_app_icon(),
        ..AppConfig::default()
    };
    let app = PengjEnvDesktopApp::new(client, initial_state, config.refresh_interval);
    run_app(app_cfg, app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{ConfigOverview, DoctorSummary, TaskViewItem};
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, TaskKind};

    struct MockClient {
        calls: Mutex<Vec<String>>,
    }

    impl MockClient {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    impl ControlPlaneClient for MockClient {
        fn fetch_status(&self) -> AggregatedStatus {
            self.calls
                .lock()
                .expect("lock")
                .push(String::from("fetch_status"));
            AggregatedStatus {
                agent_connection: ScopeConnectionState::Online,
                service_connection: ScopeConnectionState::Online,
                offline_fallback: false,
                tasks: vec![TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::Elevated,
                    state: TaskState::Running,
                    pid: Some(9001),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
                bootstrap_status: None,
                plan_items: Vec::new(),
                doctor: DoctorSummary::default(),
            }
        }

        fn fetch_logs(
            &self,
            task: &str,
            _scope: RuntimeScope,
            _limit: usize,
        ) -> Result<Vec<String>, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("fetch_logs:{task}"));
            Ok(vec![format!("[100][stdout] {task} ready")])
        }

        fn restart_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("restart:{task}:{scope:?}"));
            Ok(format!("restarted {task}"))
        }

        fn stop_task(&self, task: &str, scope: RuntimeScope) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("stop:{task}:{scope:?}"));
            Ok(format!("stopped {task}"))
        }

        fn reload(&self, scope: RuntimeScope) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("reload:{scope:?}"));
            Ok(format!("reloaded {scope:?}"))
        }

        fn shutdown(&self, scope: RuntimeScope) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("shutdown:{scope:?}"));
            Ok(format!("shutdown {scope:?}"))
        }

        fn launch_elevated(&self, task: &str) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("launch_elevated:{task}"));
            Ok(format!("launched elevated {task}"))
        }

        fn validate_config(&self) -> Result<String, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(String::from("validate"));
            Ok(String::from("config valid: 1 active task(s)"))
        }

        fn run_bootstrap(
            &self,
            op: BootstrapOperation,
            mode: BootstrapMode,
            dry_run: bool,
        ) -> Result<BootstrapPreviewView, String> {
            self.calls.lock().expect("lock").push(format!(
                "bootstrap:{}:{}:{dry_run}",
                op.as_str(),
                mode.as_str()
            ));
            Ok(BootstrapPreviewView {
                action: op.as_str().to_owned(),
                mode,
                dry_run,
                lines: vec![String::from("preview ok")],
            })
        }

        fn check_update(&self) -> Result<UpdateCheckView, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(String::from("check_update"));
            Ok(UpdateCheckView {
                current: String::from("0.5.1"),
                latest: String::from("0.6.0"),
                update_available: true,
                release_url: String::from("https://example.invalid/releases/v0.6.0"),
            })
        }

        fn preview_env_sync(&self, scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("preview_env:{scope:?}"));
            Ok(EnvSyncPreviewView {
                scope,
                dry_run: true,
                summary: format!("preview {scope:?}"),
                change_count: 1,
                lines: vec![String::from("[ADD][user] FOO = bar")],
                warnings: Vec::new(),
            })
        }

        fn apply_env_sync(&self, scope: EnvScope) -> Result<EnvSyncPreviewView, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("apply_env:{scope:?}"));
            Ok(EnvSyncPreviewView {
                scope,
                dry_run: false,
                summary: format!("applied {scope:?}"),
                change_count: 1,
                lines: vec![String::from("[ADD][user] FOO = bar")],
                warnings: Vec::new(),
            })
        }

        fn scan_shims(&self) -> Result<ShimsPreviewView, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(String::from("scan_shims"));
            Ok(ShimsPreviewView {
                dry_run: true,
                summary: String::from("scanned 1 app"),
                item_count: 1,
                lines: vec![String::from("Demo -> /tmp/demo (score=70)")],
                warnings: Vec::new(),
            })
        }

        fn sync_shims(&self, dry_run: bool) -> Result<ShimsPreviewView, String> {
            self.calls
                .lock()
                .expect("lock")
                .push(format!("sync_shims:{dry_run}"));
            Ok(ShimsPreviewView {
                dry_run,
                summary: format!("shims dry_run={dry_run}"),
                item_count: 1,
                lines: vec![String::from("[CREATE] Demo")],
                warnings: Vec::new(),
            })
        }
    }

    #[test]
    fn load_app_icon_decodes_embedded_png_frames() {
        let icon = load_app_icon().expect("embedded pengj-env PNG icon must decode");
        assert!(icon.best_frame(256).expect("256px frame").width >= 256);
    }

    #[test]
    fn async_worker_marks_startup_ready_and_dispatches_all_cli_actions() {
        let client = MockClient::new();
        let mut initial = UiState::default();
        reduce(
            &mut initial,
            UiAction::ApplyStatus(Box::new(client.fetch_status())),
        );

        let mut app = PengjEnvDesktopApp::new(client, initial, Duration::from_millis(50));
        let wake = WakeHandle::new();
        let startup = StartupHandle::new(wake.clone());
        app.attach_startup(startup.clone());
        assert!(!app.startup_ready());
        assert!(!startup.is_ready());
        app.attach_wakeup(wake);

        app.handle_hit_action(HitAction::Navigate(NavPage::Logs), None);
        assert_eq!(app.state().page, NavPage::Logs);

        app.handle_hit_action(HitAction::ToggleTheme, None);
        assert_eq!(app.state().theme, ThemeMode::Light);

        app.handle_hit_action(HitAction::ValidateConfig, None);
        app.handle_hit_action(
            HitAction::PreviewBootstrap {
                op: BootstrapOperation::Install,
            },
            None,
        );
        app.handle_hit_action(HitAction::CheckUpdate, None);
        app.handle_hit_action(
            HitAction::LaunchElevated(String::from("example-daemon")),
            None,
        );

        // 二次确认防误触：首次点击仅进入 pending_confirm，不立即派发 shutdown
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
            None,
        );
        assert_eq!(
            app.state().pending_confirm,
            Some(ConfirmAction::ShutdownAgent)
        );
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
            None,
        );
        assert_eq!(app.state().pending_confirm, None);

        app.handle_hit_action(HitAction::ReloadAll, None);

        thread::sleep(Duration::from_millis(160));
        assert!(app.startup_ready());
        assert!(startup.is_ready());

        let updated = app.drain_worker_updates();
        assert!(updated);
        let calls = app.client.calls.lock().expect("lock").clone();
        assert!(calls.iter().any(|c| c == "reload:User"));
        assert!(calls.iter().any(|c| c == "validate"));
        assert!(calls.iter().any(|c| c == "bootstrap:install:user:true"));
        assert!(calls.iter().any(|c| c == "check_update"));
        assert!(calls.iter().any(|c| c == "launch_elevated:example-daemon"));
        assert!(calls.iter().any(|c| c == "shutdown:User"));

        // 覆盖 Env 与 Shims 页面导航、预览、扫描与二次确认同步
        app.handle_hit_action(HitAction::Navigate(NavPage::Env), None);
        app.handle_hit_action(HitAction::SetEnvScope(EnvScope::User), None);
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::SyncEnv {
                scope: EnvScope::User,
            }),
            None,
        );
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::SyncEnv {
                scope: EnvScope::User,
            }),
            None,
        );
        app.handle_hit_action(HitAction::Navigate(NavPage::Shims), None);
        app.handle_hit_action(HitAction::ScanShims, None);
        app.handle_hit_action(HitAction::RequestConfirm(ConfirmAction::SyncShims), None);
        app.handle_hit_action(HitAction::RequestConfirm(ConfirmAction::SyncShims), None);

        thread::sleep(Duration::from_millis(160));
        let _ = app.drain_worker_updates();
        let calls2 = app.client.calls.lock().expect("lock").clone();
        assert!(calls2.iter().any(|c| c == "preview_env:All"));
        assert!(calls2.iter().any(|c| c == "preview_env:User"));
        assert!(calls2.iter().any(|c| c == "apply_env:User"));
        assert!(calls2.iter().any(|c| c == "sync_shims:true"));
        assert!(calls2.iter().any(|c| c == "scan_shims"));
        assert!(calls2.iter().any(|c| c == "sync_shims:false"));
        assert!(app.state().env_preview.is_some());
        assert!(app.state().shims_preview.is_some());
    }
}
