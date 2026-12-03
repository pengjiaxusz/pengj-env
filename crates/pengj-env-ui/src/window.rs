//! 基于 `unbound-ui` 高层入口与异步后台线程的原生桌面窗口宿主。
//!
//! 全部 IPC 状态拉取、日志读取与控制命令派发均在独立后台线程异步执行，
//! 仅在数据就绪时通过 `WakeHandle::wake()` 唤醒 `FramePacer` 重绘，
//! 并通过 `StartupHandle::mark_ready()` 在首轮状态就绪后放行默认启动画面；
//! 默认启用 Mica 云母材质、正式自绘标题栏、系统主题跟随与 `pengj-env` 专属图标。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pengj_env_core::RuntimeScope;
use unbound_ui::{
    AppConfig, AppContext, AppIcon, NavigationShell, NavigationViewEvent, StartupHandle, ThemeKind,
    UiCanvas, UnboundApp, Vec2, WakeHandle, run_app,
};

use crate::client::{AggregatedStatus, ControlPlaneClient, ScopeConnectionState};
use crate::layout::DEFAULT_VIEWPORT;
use crate::scene::{
    HitAction, HitTarget, NAV_ID_THEME, build_navigation_shell, draw_with_navigation, hit_test,
    id_to_nav_page, sync_navigation_shell,
};
use crate::state::{FeedbackBanner, NavPage, ThemeMode, UiAction, UiState, reduce};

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
        status: AggregatedStatus,
        logs: Option<(String, Vec<String>)>,
    },
    Logs {
        task: String,
        lines: Vec<String>,
    },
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
    Reload {
        agent_online: bool,
        service_online: bool,
        selected_task: Option<String>,
        log_limit: usize,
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

    /// 将内容区命中的交互动作派发至状态机与异步工作线程。
    pub fn handle_hit_action(&mut self, action: HitAction, ctx: Option<&mut AppContext>) {
        match action {
            HitAction::Navigate(page) => {
                reduce(&mut self.state, UiAction::Navigate(page));
                sync_navigation_shell(&mut self.nav_shell, &self.state);
                if page == NavPage::Logs
                    && let Some(selected) = self.state.selected_task.clone()
                    && let Some(task) = self.state.tasks.iter().find(|t| t.name == selected)
                {
                    self.dispatch_worker_command(WorkerCommand::FetchLogs {
                        task: selected,
                        scope: task.scope,
                        limit: self.state.log_limit,
                    });
                }
                if let Some(c) = ctx {
                    c.invalidate();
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
                self.dispatch_worker_command(WorkerCommand::Reload {
                    agent_online: self.state.agent_connection == ScopeConnectionState::Online,
                    service_online: self.state.service_connection == ScopeConnectionState::Online,
                    selected_task: self.state.selected_task.clone(),
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::SelectTask(name) => {
                reduce(&mut self.state, UiAction::SelectTask(Some(name.clone())));
                if let Some(task) = self.state.tasks.iter().find(|t| t.name == name) {
                    self.dispatch_worker_command(WorkerCommand::FetchLogs {
                        task: name,
                        scope: task.scope,
                        limit: self.state.log_limit,
                    });
                }
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::RestartTask { name, scope } => {
                self.dispatch_worker_command(WorkerCommand::RestartTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::StopTask { name, scope } => {
                self.dispatch_worker_command(WorkerCommand::StopTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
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
                let _ = updates_tx.send(WorkerUpdate::StatusAndLogs { status, logs });
                wake.wake();
            };

            // 窗口打开后立即异步拉取首份实时状态，完成后立即标记启动画面就绪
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
    }

    fn draw(&mut self, ctx: &AppContext, canvas: &mut UiCanvas<'_>) {
        self.hit_targets = draw_with_navigation(
            &self.state,
            &mut self.nav_shell,
            ctx.content_rect(),
            ctx.is_backdrop_active(),
            canvas,
        );
    }

    fn on_pointer_move(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        if self
            .nav_shell
            .on_pointer_move(ctx.content_rect(), Vec2::new(x, y))
        {
            ctx.invalidate();
        }
    }

    fn on_click(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        if let Some(action) = hit_test(&self.hit_targets, x, y) {
            self.handle_hit_action(action, Some(ctx));
            return;
        }

        let events = self.nav_shell.on_click(ctx.content_rect(), Vec2::new(x, y));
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
                    }
                }
                NavigationViewEvent::SelectionChanged {
                    selected_item_id: Some(id),
                    ..
                } => {
                    if let Some(page) = id_to_nav_page(id) {
                        self.handle_hit_action(HitAction::Navigate(page), Some(ctx));
                        navigated = true;
                    }
                }
                NavigationViewEvent::PaneOpening
                | NavigationViewEvent::PaneClosing
                | NavigationViewEvent::DisplayModeChanged { .. } => {
                    navigated = true;
                }
                _ => {}
            }
        }
        if navigated {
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
    use crate::client::{ConfigOverview, TaskViewItem};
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
                service_connection: ScopeConnectionState::Offline,
                offline_fallback: false,
                tasks: vec![TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::User,
                    state: TaskState::Running,
                    pid: Some(9001),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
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
    }

    #[test]
    fn load_app_icon_decodes_embedded_png_frames() {
        let icon = load_app_icon().expect("embedded pengj-env PNG icon must decode");
        assert!(icon.best_frame(256).expect("256px frame").width >= 256);
    }

    #[test]
    fn async_worker_marks_startup_ready_and_dispatches_control_actions() {
        let client = MockClient::new();
        let mut initial = UiState::default();
        reduce(&mut initial, UiAction::ApplyStatus(client.fetch_status()));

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

        app.handle_hit_action(
            HitAction::RestartTask {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            },
            None,
        );
        app.handle_hit_action(HitAction::ReloadAll, None);

        // 等待后台线程完成首轮拉取与指令处理
        thread::sleep(Duration::from_millis(120));
        assert!(app.startup_ready());
        assert!(startup.is_ready());

        let updated = app.drain_worker_updates();
        assert!(updated);
        assert_eq!(app.state().logs, vec!["[100][stdout] example-daemon ready"]);
        assert!(
            app.client
                .calls
                .lock()
                .expect("lock")
                .iter()
                .any(|c| c == "reload:User")
        );
    }
}
