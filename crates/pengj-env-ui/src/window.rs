//! 基于 `unbound-ui` 高层入口与异步后台线程的原生桌面窗口宿主。
//!
//! 全部 IPC 状态拉取、日志读取、控制命令、开机引导与自更新均在独立后台线程异步执行，
//! 仅在数据就绪时通过 `WakeHandle::wake()` 唤醒 `FramePacer` 重绘；
//! 并在 `poll_updates` 中推进 `NavigationShell::tick_now()` 弹簧动效实现丝滑侧栏折叠。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pengj_env_core::RuntimeScope;
use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use pengj_env_core::platform::{HostBackend, PlatformBackend};
use unbound_app::{
    AppContext as RuntimeAppContext, AppEvent, AppKey, Application, DirtyFlags, EventOutcome,
    HostProfile, LayoutQuery, ScaleOsdFrame, ViewBuilder,
};
use unbound_platform::clipboard::{ClipboardProvider, SystemClipboard};
use unbound_platform::window::WindowConfig;
use unbound_ui::app::{AppIcon, MotionPolicy, StartupHandle, WakeHandle};
use unbound_ui::canvas::UiCanvas;
use unbound_ui::desktop::{AppConfig, AppContext, FacadeAppAdapter, UnboundApp};
use unbound_ui::devtools::DevToolsPolicy;
use unbound_ui::layout::WidgetRouter;
use unbound_ui::math::{Rect, Vec2};
use unbound_ui::navigation::{NavigationShell, NavigationViewEvent};
use unbound_ui::settings::{
    BackdropPreference, BuiltinSettingsModule, FileSettingsPersistence,
    InstallArtifactsSettingsBridge, Locale, SettingsActionDecoder, SettingsEvent, SettingsModuleId,
    apply_settings_to_context, bind_install_artifacts_wake,
    create_default_install_artifacts_bridge, route_settings_event_with_install_artifacts,
    store_surface_style,
};
use unbound_ui::theme::{ThemeKind, ThemePreference};
use unbound_ui::updater::{BridgeEventOutcome, BridgeHostAction};

use crate::client::{
    AggregatedStatus, BootstrapOperation, BootstrapPreviewView, ControlPlaneClient,
    EnvSyncPreviewView, RepoStatusView, RepoSyncView, ScopeConnectionState, ShimsPreviewView,
};
use crate::layout::DEFAULT_VIEWPORT;
use crate::scene::{
    HitAction, NAV_ID_THEME, NODE_ALERTS_MODAL_CLOSE, NODE_ALERTS_MODAL_SCRIM, NODE_CONFIRM_CANCEL,
    NODE_CONFIRM_OK, NODE_DETAIL_DRAWER_CLOSE, NODE_DETAIL_DRAWER_SCRIM,
    NODE_REPO_BIND_BRANCH_INPUT, NODE_REPO_BIND_MODAL_CANCEL, NODE_REPO_BIND_MODAL_SUBMIT,
    NODE_REPO_BIND_TARGET_INPUT, NODE_REPO_PUSH_MODAL_CANCEL, NODE_REPO_PUSH_MODAL_PREVIEW,
    NODE_REPO_PUSH_MODAL_SUBMIT, NODE_YAML_MODAL_CANCEL, NODE_YAML_MODAL_CONVERT,
    NODE_YAML_MODAL_COPY, PengjEnvSettingsView, build_navigation_shell, build_settings_canvas_view,
    compute_content_layout, draw_aggregated_alerts_declarative, draw_confirm_dialog_declarative,
    draw_page_modals_slot, draw_task_detail_drawer_declarative, draw_with_navigation_and_scroll,
    id_to_nav_page, strings_for, sync_navigation_shell, sync_navigation_shell_for_width,
};
use crate::state::{
    ConfirmAction, FeedbackBanner, NavPage, PENDING_OP_RELOAD, RepoBindField, UiAction, UiState,
    clone_settings_store, pending_op_bootstrap_key, pending_op_elevated_key,
    pending_op_restart_key, pending_op_shutdown_key, pending_op_stop_key, reduce,
    set_store_theme_preference, store_backdrop_preference,
};
use crate::updater::{BannerActionOutcome, PengjEnvUpdater, open_external_url};

/// 将文本写入操作系统剪贴板。
fn copy_to_system_clipboard(text: &str) -> Result<(), String> {
    let mut clipboard = SystemClipboard::new();
    clipboard.write_text(text).map_err(|err| err.to_string())
}

/// 桌面端模块化设置持久化文件名（位于 `pengj-env` 配置目录下）。
pub const UI_SETTINGS_FILE_NAME: &str = "ui-settings.json";

/// 原生窗口宿主启动参数。
#[derive(Debug, Clone)]
pub struct WindowHostConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub refresh_interval: Duration,
    /// 可选 UI 设置 JSON 文件路径；为 `None` 时默认落盘至 `pengj-env` 配置目录下的 `ui-settings.json`。
    pub settings_path: Option<PathBuf>,
}

impl Default for WindowHostConfig {
    fn default() -> Self {
        Self {
            title: String::from("pengj-env"),
            width: DEFAULT_VIEWPORT.size.x as u32,
            height: DEFAULT_VIEWPORT.size.y as u32,
            refresh_interval: Duration::from_secs(2),
            settings_path: None,
        }
    }
}

/// 将设置系统的后景材质偏好与透明开关映射为 `AppConfig::backdrop`。
#[must_use]
pub const fn resolve_backdrop_preference(
    kind: BackdropPreference,
    transparency_enabled: bool,
) -> BackdropPreference {
    if !transparency_enabled {
        return BackdropPreference::None;
    }
    kind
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
    EnvPreview(EnvSyncPreviewView),
    ShimsPreview(ShimsPreviewView),
    RepoStatus(RepoStatusView),
    RepoPreview(RepoSyncView),
    Feedback(FeedbackBanner),
    EndPendingOp(String),
    ServiceFeedback(String),
    LegacyYamlPreview(Result<String, String>),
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
    RefreshRepoStatus,
    PullRepo {
        dry_run: bool,
        log_limit: usize,
    },
    PushRepo {
        dry_run: bool,
        commit_message: String,
        log_limit: usize,
    },
    ImportLegacyYaml {
        yaml: String,
    },
    BindRepo {
        target: String,
        branch: Option<String>,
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
    settings_view: PengjEnvSettingsView,
    settings_store: Option<FileSettingsPersistence>,
    updater: PengjEnvUpdater,
    install_artifacts: InstallArtifactsSettingsBridge,
    install_artifacts_rev: u64,
    exit_requested: bool,
    last_applied_theme: ThemeKind,
    router: WidgetRouter<HitAction>,
    content_scroll_y: f32,
    refresh_interval: Duration,
    started_at: Instant,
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
        self.stop_worker_and_updater_exit();
    }
}

impl<C: ControlPlaneClient + 'static> PengjEnvDesktopApp<C> {
    /// 构建桌面客户端应用；真实 IPC 轮询将在后台线程非阻塞运行。
    pub fn new(client: C, state: UiState, refresh_interval: Duration) -> Self {
        Self::with_settings_store(client, state, refresh_interval, None)
    }

    /// 构建带可选 [`FileSettingsPersistence`] 持久化适配器的桌面客户端应用。
    pub fn with_settings_store(
        client: C,
        state: UiState,
        refresh_interval: Duration,
        settings_store: Option<FileSettingsPersistence>,
    ) -> Self {
        Self::with_settings_store_and_updater(
            client,
            state,
            refresh_interval,
            settings_store,
            PengjEnvUpdater::new_default(),
        )
    }

    /// 构建带可选持久化适配器与自定义 [`PengjEnvUpdater`] 的桌面客户端应用（便于测试注入离线后端）。
    pub fn with_settings_store_and_updater(
        client: C,
        mut state: UiState,
        refresh_interval: Duration,
        settings_store: Option<FileSettingsPersistence>,
        updater: PengjEnvUpdater,
    ) -> Self {
        let (updates_tx, updates_rx) = mpsc::channel();
        set_store_theme_preference(&mut state.settings, state.theme);
        let mut settings_view = build_settings_canvas_view(clone_settings_store(&state.settings));
        let _ = updater.on_startup(&mut settings_view.view_state);
        let install_artifacts = create_default_install_artifacts_bridge(None);
        install_artifacts.sync(&mut settings_view.view_state);
        let install_artifacts_rev = install_artifacts.revision();
        state.update_banner = updater.active_banner_state();
        state.update_banner_managed_readonly = updater.is_banner_managed_readonly();
        state.update_badge = updater.active_badge_state(0.0);
        let nav_shell = build_navigation_shell(&state);
        let last_applied_theme = settings_view.effective_theme_kind();
        Self {
            client: Arc::new(client),
            state,
            nav_shell,
            settings_view,
            settings_store,
            updater,
            install_artifacts,
            install_artifacts_rev,
            exit_requested: false,
            last_applied_theme,
            router: WidgetRouter::new(),
            content_scroll_y: 0.0,
            refresh_interval,
            started_at: Instant::now(),
            updates_rx,
            updates_tx,
            cmd_tx: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            initial_fetch_done: Arc::new(AtomicBool::new(false)),
            startup_handle: Arc::new(Mutex::new(None)),
            worker: None,
        }
    }

    /// 返回自应用启动以来的单调毫秒时间戳，供 `NavigationShell` 拖拽守卫使用。
    fn monotonic_now_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// 只读访问统一自更新控制器。
    pub fn updater(&self) -> &PengjEnvUpdater {
        &self.updater
    }

    /// 返回是否已触发应用退出交接请求（供无头测试断言）。
    pub fn exit_requested(&self) -> bool {
        self.exit_requested
    }

    fn stop_worker_and_updater_exit(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.cmd_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        let _ = self.updater.on_exit();
    }

    /// 进程级退出前同步收尾：持久化设置、停止后台线程并执行幂等延迟更新交接。
    pub fn on_app_exit(&mut self) {
        self.persist_settings();
        self.stop_worker_and_updater_exit();
    }

    /// 只读访问当前视图状态（便于单元测试）。
    pub fn state(&self) -> &UiState {
        &self.state
    }

    /// 只读访问模块化设置画布视图（便于单元测试与状态检视）。
    pub fn settings_view(&self) -> &PengjEnvSettingsView {
        &self.settings_view
    }

    /// 可变访问模块化设置画布视图。
    pub fn settings_view_mut(&mut self) -> &mut PengjEnvSettingsView {
        &mut self.settings_view
    }

    /// 将运行时已解析的 [`MotionPolicy`] 同步至侧栏 [`NavigationShell`]。
    pub fn sync_motion_policy(&mut self, policy: MotionPolicy) {
        if self.nav_shell.motion_policy() != policy {
            self.nav_shell.set_motion_policy(policy);
        }
    }

    /// 只读访问当前 [`NavigationShell`] 生效的 [`MotionPolicy`]（便于测试断言）。
    #[must_use]
    pub const fn nav_shell_motion_policy(&self) -> MotionPolicy {
        self.nav_shell.motion_policy()
    }

    fn persist_settings(&self) {
        if let Some(store) = &self.settings_store {
            let _ = store.save_store(&self.settings_view.state);
        }
    }

    fn sync_settings_to_state_and_ctx(&mut self, persist: bool, ctx: Option<&mut AppContext>) {
        reduce(
            &mut self.state,
            UiAction::ApplySettings(Box::new(clone_settings_store(&self.settings_view.state))),
        );
        sync_navigation_shell(&mut self.nav_shell, &self.state);
        let desired = self.settings_view.effective_theme_kind();
        self.last_applied_theme = desired;
        if let Some(c) = ctx {
            c.set_theme(desired);
            c.invalidate();
        }
        if persist {
            self.persist_settings();
        }
    }

    /// 响应操作系统深浅色主题切换（在 `ThemePreference::System` 下实时生效）。
    pub fn handle_system_theme_changed(&mut self, system_dark: bool, ctx: Option<&mut AppContext>) {
        self.settings_view.apply_system_dark(system_dark);
        let desired = self.settings_view.effective_theme_kind();
        self.last_applied_theme = desired;
        if let Some(c) = ctx {
            c.set_theme(desired);
            c.invalidate();
        }
    }

    /// 将设置页字符输入（全局搜索框 / Hex 颜色输入框）路由至 [`PengjEnvSettingsView`]。
    pub fn handle_settings_text_input(&mut self, ch: char, ctx: Option<&mut AppContext>) {
        if self.state.page == NavPage::Settings {
            self.settings_view.handle_text_input(ch);
            if let Some(c) = ctx {
                c.invalidate();
            }
        }
    }

    /// 将设置页退格键路由至 [`PengjEnvSettingsView`]。
    pub fn handle_settings_backspace(&mut self, ctx: Option<&mut AppContext>) {
        if self.state.page == NavPage::Settings {
            self.settings_view.handle_backspace();
            if let Some(c) = ctx {
                c.invalidate();
            }
        }
    }

    /// 将设置页垂直滚轮增量路由至 [`PengjEnvSettingsView`]。
    pub fn handle_settings_scroll(&mut self, delta_y: f32, ctx: Option<&mut AppContext>) {
        if self.state.page == NavPage::Settings {
            self.settings_view.handle_scroll(delta_y);
            if let Some(c) = ctx {
                c.invalidate();
            }
        }
    }

    fn handle_updater_host_action(
        &mut self,
        action: BridgeHostAction,
        ctx: Option<&mut AppContext>,
    ) {
        match action {
            BridgeHostAction::CopyToClipboard(_text) => {
                reduce(
                    &mut self.state,
                    UiAction::SetFeedback(FeedbackBanner::Info(String::from(
                        "Download URL copied",
                    ))),
                );
            }
            BridgeHostAction::OpenExternalUrl(url) => {
                open_external_url(&url);
            }
            BridgeHostAction::BrowseLocalPackageFile => {
                self.settings_view
                    .view_state
                    .updates_runtime
                    .manual_download_expanded = Some(true);
            }
            BridgeHostAction::ExportNetworkProfileFile { .. } => {
                reduce(
                    &mut self.state,
                    UiAction::SetFeedback(FeedbackBanner::Info(String::from(
                        "Network profile export ready",
                    ))),
                );
            }
            BridgeHostAction::ImportNetworkProfileFile => {
                reduce(
                    &mut self.state,
                    UiAction::SetFeedback(FeedbackBanner::Info(String::from(
                        "Paste profile TOML in Network settings",
                    ))),
                );
            }
            BridgeHostAction::RequestAppExitAfterHandoff(_) => {
                self.exit_requested = true;
                self.stop_flag.store(true, Ordering::SeqCst);
            }
        }
        if let Some(c) = ctx {
            c.invalidate();
        }
    }

    fn sync_updater_to_state(&mut self, mut ctx: Option<&mut AppContext>) {
        let settings_changed = self
            .updater
            .sync_to_settings(&mut self.settings_view.view_state);
        let banner = self.updater.active_banner_state();
        let managed_readonly = self.updater.is_banner_managed_readonly();
        let badge = self.updater.active_badge_state(0.0);
        let banner_changed = banner != self.state.update_banner
            || managed_readonly != self.state.update_banner_managed_readonly
            || badge != self.state.update_badge;

        if banner_changed {
            reduce(
                &mut self.state,
                UiAction::SetUpdateBanner {
                    banner,
                    managed_readonly,
                    badge,
                },
            );
        }
        if settings_changed {
            self.sync_settings_to_state_and_ctx(false, ctx.as_deref_mut());
        } else if banner_changed && let Some(c) = ctx {
            c.invalidate();
        }
    }

    /// 同步后台安装产物桥接器的最新探测/变更状态到设置视图与根状态。
    fn sync_install_artifacts_to_state(&mut self, ctx: Option<&mut AppContext>) {
        let rev = self.install_artifacts.revision();
        if rev != self.install_artifacts_rev {
            self.install_artifacts_rev = rev;
            self.install_artifacts
                .sync(&mut self.settings_view.view_state);
            reduce(
                &mut self.state,
                UiAction::ApplySettings(Box::new(clone_settings_store(&self.settings_view.state))),
            );
            if let Some(c) = ctx {
                c.invalidate();
            }
        }
    }

    /// 将设置页点击路由至 [`PengjEnvSettingsView`] 与 [`PengjEnvUpdater`]（兼容旧无头测试入口）。
    pub fn handle_settings_click(
        &mut self,
        _pos: Vec2,
        ctx: Option<&mut AppContext>,
    ) -> Vec<SettingsEvent> {
        if let Some(c) = ctx {
            c.invalidate();
        }
        Vec::new()
    }

    /// 将声明式设置中心节点点击/拖拽事件解码并归约至 [`PengjEnvSettingsView`] 与 [`PengjEnvUpdater`]。
    pub fn handle_settings_node_click(&mut self, node: u64, ctx: &mut RuntimeAppContext) -> bool {
        let config = self.settings_view.build_view_config();
        SettingsActionDecoder::sync_text_inputs(
            ctx,
            &mut self.settings_view.view_state,
            &self.settings_view.registry,
            &config,
        );
        let locale = Locale::from_tag(&self.settings_view.state.builtin().language.locale);
        let decoded = SettingsActionDecoder::decode_with_locale(
            node,
            &self.settings_view.state,
            &mut self.settings_view.view_state,
            &self.settings_view.registry,
            locale,
        );
        let Some(event) = decoded else {
            return false;
        };

        let mut host_action = None;
        match self.updater.handle_settings_event(
            &event,
            &mut self.settings_view.state,
            &mut self.settings_view.view_state,
        ) {
            BridgeEventOutcome::Handled => {}
            BridgeEventOutcome::HostAction(action) => {
                host_action = Some(action);
            }
            BridgeEventOutcome::Ignored => {
                route_settings_event_with_install_artifacts(
                    &self.install_artifacts,
                    &event,
                    &mut self.settings_view.state,
                    &mut self.settings_view.view_state,
                );
            }
        }

        let should_persist = !matches!(event, SettingsEvent::ModuleNavigated { .. });
        self.sync_updater_to_state(None);
        self.sync_install_artifacts_to_state(None);
        self.sync_settings_to_state_and_ctx(should_persist, None);
        apply_settings_to_context(
            &self.settings_view.state,
            ctx,
            self.settings_view.system_dark,
            self.settings_view.system_accent,
        );
        self.sync_motion_policy(ctx.motion_policy());
        if let Some(action) = host_action {
            self.handle_updater_host_action(action, None);
        }
        if self.exit_requested {
            ctx.exit_app();
        }
        true
    }

    /// 同步声明式设置视图内的文本输入框（搜索框、Hex、代理与离线包路径）最新缓冲值。
    pub fn sync_settings_text_inputs(&mut self, ctx: &RuntimeAppContext) -> bool {
        let prev_query = self.settings_view.view_state.search_query.clone();
        let prev_hex = self.settings_view.view_state.hex_input.clone();
        let prev_proxy_host = self.settings_view.view_state.proxy_host_input.clone();
        let prev_proxy_port = self.settings_view.view_state.proxy_port_input.clone();
        let prev_proxy_bypass = self.settings_view.view_state.proxy_bypass_input.clone();
        let prev_local_path = self
            .settings_view
            .view_state
            .local_package_path_input
            .clone();
        let prev_local_sha = self
            .settings_view
            .view_state
            .local_package_sha256_input
            .clone();

        let config = self.settings_view.build_view_config();
        SettingsActionDecoder::sync_text_inputs(
            ctx,
            &mut self.settings_view.view_state,
            &self.settings_view.registry,
            &config,
        );

        if self.settings_view.view_state.local_package_path_input != prev_local_path {
            self.settings_view
                .view_state
                .updates_runtime
                .local_package_path = self
                .settings_view
                .view_state
                .local_package_path_input
                .clone();
        }
        if self.settings_view.view_state.local_package_sha256_input != prev_local_sha {
            self.settings_view
                .view_state
                .updates_runtime
                .local_package_sha256 = self
                .settings_view
                .view_state
                .local_package_sha256_input
                .clone();
        }

        self.settings_view.view_state.search_query != prev_query
            || self.settings_view.view_state.hex_input != prev_hex
            || self.settings_view.view_state.proxy_host_input != prev_proxy_host
            || self.settings_view.view_state.proxy_port_input != prev_proxy_port
            || self.settings_view.view_state.proxy_bypass_input != prev_proxy_bypass
            || self.settings_view.view_state.local_package_path_input != prev_local_path
            || self.settings_view.view_state.local_package_sha256_input != prev_local_sha
    }

    /// 在声明式 [`ViewBuilder`] 中挂载统一设置中心（占据外层紧凑导航轨右侧全出血区域）。
    pub fn render_declarative_settings(&mut self, view: &mut ViewBuilder<'_>, content_rect: Rect) {
        if self.state.page != NavPage::Settings {
            return;
        }
        sync_navigation_shell_for_width(&mut self.nav_shell, &self.state, content_rect.size.x);
        let _ = self.nav_shell.sync_bounds(content_rect);
        let content_layout = compute_content_layout(&self.state, self.nav_shell.layout());
        let settings_path = self
            .settings_store
            .as_ref()
            .map(|store| store.path().to_path_buf());
        self.settings_view.render_declarative(
            view,
            content_layout.page_body_rect,
            &self.state,
            settings_path.as_deref(),
        );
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
        let op_key = action.pending_op_key();
        reduce(&mut self.state, UiAction::BeginPendingOp(op_key));
        reduce(&mut self.state, UiAction::SetPendingConfirm(None));
        match action {
            ConfirmAction::StopTask { task, scope } => {
                self.dispatch_worker_command(WorkerCommand::StopTask {
                    name: task,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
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
            ConfirmAction::Bootstrap { op, mode } => {
                self.dispatch_worker_command(WorkerCommand::RunBootstrap {
                    op,
                    mode,
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::ApplyEnvSync { scope } => {
                self.dispatch_worker_command(WorkerCommand::ApplyEnv { scope });
            }
            ConfirmAction::ApplyShimsSync => {
                self.dispatch_worker_command(WorkerCommand::SyncShims { dry_run: false });
            }
            ConfirmAction::PullRepo => {
                self.dispatch_worker_command(WorkerCommand::PullRepo {
                    dry_run: false,
                    log_limit: self.state.log_limit,
                });
            }
            ConfirmAction::PushRepo { commit_message } => {
                self.dispatch_worker_command(WorkerCommand::PushRepo {
                    dry_run: false,
                    commit_message,
                    log_limit: self.state.log_limit,
                });
            }
        }
    }

    /// 处理声明式模态确认框、任务详情抽屉、聚合告警弹窗与业务弹窗上的按钮/遮罩点击事件。
    pub fn handle_declarative_node_click(&mut self, node: u64) -> bool {
        match node {
            NODE_CONFIRM_CANCEL => {
                reduce(&mut self.state, UiAction::CancelConfirm);
                true
            }
            NODE_CONFIRM_OK => {
                if let Some(confirm) = self.state.pending_confirm.clone() {
                    self.execute_confirmed_action(confirm);
                }
                true
            }
            NODE_DETAIL_DRAWER_CLOSE | NODE_DETAIL_DRAWER_SCRIM => {
                reduce(&mut self.state, UiAction::CloseTaskDetail);
                true
            }
            NODE_ALERTS_MODAL_CLOSE | NODE_ALERTS_MODAL_SCRIM => {
                if self.state.aggregated_alerts_open {
                    reduce(&mut self.state, UiAction::ToggleAggregatedAlerts);
                }
                true
            }
            NODE_YAML_MODAL_CANCEL => {
                reduce(&mut self.state, UiAction::CloseLegacyYamlModal);
                true
            }
            NODE_YAML_MODAL_CONVERT => {
                if let Some(modal) = &self.state.legacy_yaml_modal {
                    let yaml = modal.input.clone();
                    self.dispatch_worker_command(WorkerCommand::ImportLegacyYaml { yaml });
                }
                true
            }
            NODE_YAML_MODAL_COPY => {
                if let Some(modal) = &self.state.legacy_yaml_modal
                    && let Some(toml) = modal.preview_toml.clone()
                {
                    let copied_label = strings_for(&self.state).action_copied;
                    match copy_to_system_clipboard(&toml) {
                        Ok(()) => reduce(
                            &mut self.state,
                            UiAction::SetFeedback(FeedbackBanner::Info(String::from(copied_label))),
                        ),
                        Err(err) => reduce(
                            &mut self.state,
                            UiAction::SetFeedback(FeedbackBanner::Error(err)),
                        ),
                    }
                }
                true
            }
            NODE_REPO_BIND_TARGET_INPUT => {
                reduce(
                    &mut self.state,
                    UiAction::SetRepoBindFocus(RepoBindField::Target),
                );
                true
            }
            NODE_REPO_BIND_BRANCH_INPUT => {
                reduce(
                    &mut self.state,
                    UiAction::SetRepoBindFocus(RepoBindField::Branch),
                );
                true
            }
            NODE_REPO_BIND_MODAL_CANCEL => {
                reduce(&mut self.state, UiAction::CloseRepoBindModal);
                true
            }
            NODE_REPO_BIND_MODAL_SUBMIT => {
                if let Some(modal) = self.state.repo_bind_modal.clone() {
                    let target = modal.target.trim().to_string();
                    if target.is_empty() {
                        let msg = strings_for(&self.state).repo_target_required;
                        reduce(
                            &mut self.state,
                            UiAction::SetRepoBindError(Some(String::from(msg))),
                        );
                    } else {
                        let branch = {
                            let trimmed = modal.branch.trim();
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_string())
                            }
                        };
                        reduce(&mut self.state, UiAction::SetRepoBindError(None));
                        self.dispatch_worker_command(WorkerCommand::BindRepo {
                            target,
                            branch,
                            dry_run: modal.dry_run,
                        });
                    }
                }
                true
            }
            NODE_REPO_PUSH_MODAL_CANCEL => {
                reduce(&mut self.state, UiAction::CloseRepoPushModal);
                true
            }
            NODE_REPO_PUSH_MODAL_PREVIEW => {
                if let Some(modal) = self.state.repo_push_modal.clone() {
                    reduce(&mut self.state, UiAction::SetRepoPushError(None));
                    self.dispatch_worker_command(WorkerCommand::PushRepo {
                        dry_run: true,
                        commit_message: modal.commit_message,
                        log_limit: self.state.log_limit,
                    });
                }
                true
            }
            NODE_REPO_PUSH_MODAL_SUBMIT => {
                if let Some(modal) = self.state.repo_push_modal.clone() {
                    let msg = modal.commit_message.trim().to_string();
                    reduce(&mut self.state, UiAction::CloseRepoPushModal);
                    reduce(
                        &mut self.state,
                        UiAction::SetPendingConfirm(Some(ConfirmAction::PushRepo {
                            commit_message: msg,
                        })),
                    );
                }
                true
            }
            _ => false,
        }
    }

    /// 统一处理 `Esc` 按键：按 Z 序无损关闭确认框、详情抽屉、聚合告警弹窗或业务弹窗。
    pub fn handle_escape_key(&mut self) -> bool {
        if self.state.pending_confirm.is_some() {
            reduce(&mut self.state, UiAction::CancelConfirm);
            return true;
        }
        if self.state.detail_task.is_some() {
            reduce(&mut self.state, UiAction::CloseTaskDetail);
            return true;
        }
        if self.state.aggregated_alerts_open {
            reduce(&mut self.state, UiAction::ToggleAggregatedAlerts);
            return true;
        }
        if self.state.legacy_yaml_modal.is_some() {
            reduce(&mut self.state, UiAction::CloseLegacyYamlModal);
            return true;
        }
        if self.state.repo_bind_modal.is_some() {
            reduce(&mut self.state, UiAction::CloseRepoBindModal);
            return true;
        }
        if self.state.repo_push_modal.is_some() {
            reduce(&mut self.state, UiAction::CloseRepoPushModal);
            return true;
        }
        false
    }

    /// 在 `repo_bind_modal` 打开时响应 `Tab` 键，在 `target` 与 `branch` 输入框间切换焦点。
    pub fn handle_modal_tab(&mut self) -> bool {
        if let Some(modal) = &self.state.repo_bind_modal {
            let next = match modal.focused_field {
                RepoBindField::Target => RepoBindField::Branch,
                RepoBindField::Branch => RepoBindField::Target,
            };
            reduce(&mut self.state, UiAction::SetRepoBindFocus(next));
            return true;
        }
        false
    }

    /// 将字符输入路由至当前激活的业务弹窗文本字段（旧 YAML 导入 / Repo Bind / Repo Push）。
    pub fn handle_modal_text_input(&mut self, text: &str) -> bool {
        let filtered: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if filtered.is_empty() {
            return false;
        }
        if let Some(modal) = self.state.legacy_yaml_modal.clone() {
            let mut next = modal.input;
            next.push_str(&filtered);
            reduce(&mut self.state, UiAction::UpdateLegacyYamlInput(next));
            return true;
        }
        if let Some(modal) = self.state.repo_bind_modal.clone() {
            let (mut target, mut branch) = (modal.target, modal.branch);
            match modal.focused_field {
                RepoBindField::Target => target.push_str(&filtered),
                RepoBindField::Branch => branch.push_str(&filtered),
            }
            reduce(
                &mut self.state,
                UiAction::UpdateRepoBindModal {
                    target,
                    branch,
                    dry_run: modal.dry_run,
                },
            );
            return true;
        }
        if let Some(modal) = self.state.repo_push_modal.clone() {
            let mut commit_message = modal.commit_message;
            commit_message.push_str(&filtered);
            reduce(
                &mut self.state,
                UiAction::UpdateRepoPushModal {
                    commit_message,
                    dry_run: modal.dry_run,
                },
            );
            return true;
        }
        false
    }

    /// 将退格键路由至当前激活的业务弹窗文本字段。
    pub fn handle_modal_backspace(&mut self) -> bool {
        if let Some(modal) = self.state.legacy_yaml_modal.clone() {
            if modal.input.is_empty() {
                return false;
            }
            let mut next = modal.input;
            next.pop();
            reduce(&mut self.state, UiAction::UpdateLegacyYamlInput(next));
            return true;
        }
        if let Some(modal) = self.state.repo_bind_modal.clone() {
            let (mut target, mut branch) = (modal.target, modal.branch);
            match modal.focused_field {
                RepoBindField::Target => {
                    if target.is_empty() {
                        return false;
                    }
                    target.pop();
                }
                RepoBindField::Branch => {
                    if branch.is_empty() {
                        return false;
                    }
                    branch.pop();
                }
            }
            reduce(
                &mut self.state,
                UiAction::UpdateRepoBindModal {
                    target,
                    branch,
                    dry_run: modal.dry_run,
                },
            );
            return true;
        }
        if let Some(modal) = self.state.repo_push_modal.clone() {
            if modal.commit_message.is_empty() {
                return false;
            }
            let mut commit_message = modal.commit_message;
            commit_message.pop();
            reduce(
                &mut self.state,
                UiAction::UpdateRepoPushModal {
                    commit_message,
                    dry_run: modal.dry_run,
                },
            );
            return true;
        }
        false
    }

    /// 在日志页且无浮层时将字符输入路由至关键字搜索框（`Gap #4`）。
    pub fn handle_logs_text_input(&mut self, text: &str) -> bool {
        if self.state.page != NavPage::Logs
            || self.state.pending_confirm.is_some()
            || self.state.detail_task.is_some()
            || self.state.aggregated_alerts_open
        {
            return false;
        }
        let filtered: String = text.chars().filter(|ch| !ch.is_control()).collect();
        if filtered.is_empty() {
            return false;
        }
        let mut next = self.state.log_query.clone();
        next.push_str(&filtered);
        reduce(&mut self.state, UiAction::SetLogQuery(next));
        true
    }

    /// 在日志页且无浮层时处理退格键删除搜索框末尾字符。
    pub fn handle_logs_backspace(&mut self) -> bool {
        if self.state.page != NavPage::Logs
            || self.state.pending_confirm.is_some()
            || self.state.detail_task.is_some()
            || self.state.aggregated_alerts_open
            || self.state.log_query.is_empty()
        {
            return false;
        }
        let mut next = self.state.log_query.clone();
        next.pop();
        reduce(&mut self.state, UiAction::SetLogQuery(next));
        true
    }

    /// 更新主内容区垂直滚动偏移（支持 120+ 条目顺滑滚动，避免硬截断）。
    pub fn scroll_content_by(&mut self, delta_y: f32) -> bool {
        if self.state.page == NavPage::Settings
            || self.state.pending_confirm.is_some()
            || self.state.detail_task.is_some()
            || self.state.aggregated_alerts_open
        {
            return false;
        }
        let next = (self.content_scroll_y + delta_y * 40.0).max(0.0);
        if (next - self.content_scroll_y).abs() > f32::EPSILON {
            self.content_scroll_y = next;
            true
        } else {
            false
        }
    }

    /// 将内容区命中的交互动作派发至状态机与异步工作线程。
    pub fn handle_hit_action(&mut self, action: HitAction, ctx: Option<&mut AppContext>) {
        match action {
            HitAction::Navigate(page) => {
                self.content_scroll_y = 0.0;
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
                let _ = self.settings_view.cycle_theme_three_state();
                self.sync_settings_to_state_and_ctx(true, ctx);
            }
            HitAction::ReloadAll => {
                reduce(
                    &mut self.state,
                    UiAction::BeginPendingOp(String::from(PENDING_OP_RELOAD)),
                );
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::Reload {
                    agent_online: self.state.agent_connection == ScopeConnectionState::Online,
                    service_online: self.state.service_connection == ScopeConnectionState::Online,
                    selected_task: self.state.selected_task.clone(),
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::SetScopeFilter(filter) => {
                self.content_scroll_y = 0.0;
                reduce(&mut self.state, UiAction::SetScopeFilter(filter));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SetStateFilter(filter) => {
                self.content_scroll_y = 0.0;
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
                if self.state.pending_confirm.as_ref() == Some(&confirm) {
                    self.execute_confirmed_action(confirm);
                } else {
                    reduce(&mut self.state, UiAction::SetPendingConfirm(Some(confirm)));
                }
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::CancelConfirm => {
                reduce(&mut self.state, UiAction::CancelConfirm);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ClearFeedback => {
                reduce(&mut self.state, UiAction::ClearFeedback);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ToggleAggregatedAlerts => {
                reduce(&mut self.state, UiAction::ToggleAggregatedAlerts);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ToggleLogTaskSelect => {
                reduce(&mut self.state, UiAction::ToggleLogTaskSelect);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::OpenTaskDetail { name, scope } => {
                reduce(
                    &mut self.state,
                    UiAction::OpenTaskDetail { task: name, scope },
                );
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::CloseTaskDetail => {
                reduce(&mut self.state, UiAction::CloseTaskDetail);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ClearLogView => {
                reduce(&mut self.state, UiAction::ClearLogView);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ClearLogQuery => {
                reduce(&mut self.state, UiAction::SetLogQuery(String::new()));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::CopyVisibleLogs => {
                let text = self.state.filtered_logs().join("\n");
                let copied_label = strings_for(&self.state).action_copied;
                let banner = match copy_to_system_clipboard(&text) {
                    Ok(()) => FeedbackBanner::Info(String::from(copied_label)),
                    Err(err) => FeedbackBanner::Error(err),
                };
                reduce(&mut self.state, UiAction::SetFeedback(banner));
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
                reduce(
                    &mut self.state,
                    UiAction::BeginPendingOp(pending_op_restart_key(&name, scope)),
                );
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::RestartTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::StopTask { name, scope } => {
                reduce(
                    &mut self.state,
                    UiAction::BeginPendingOp(pending_op_stop_key(&name, scope)),
                );
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::StopTask {
                    name,
                    scope,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::LaunchElevated(name) => {
                reduce(
                    &mut self.state,
                    UiAction::BeginPendingOp(pending_op_elevated_key(&name)),
                );
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::LaunchElevated {
                    name,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::ValidateConfig => {
                self.dispatch_worker_command(WorkerCommand::ValidateConfig);
            }
            HitAction::RefreshRepoStatus => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::RefreshRepoStatus);
            }
            HitAction::PreviewRepoPull => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::PullRepo {
                    dry_run: true,
                    log_limit: self.state.log_limit,
                });
            }
            HitAction::SetBootstrapMode(mode) => {
                reduce(&mut self.state, UiAction::SetBootstrapMode(mode));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SetBootstrapPreviewOp(op) => {
                reduce(&mut self.state, UiAction::SetBootstrapPreviewOp(op));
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
                let outcome = self.updater.trigger_check_for_updates(
                    &mut self.settings_view.state,
                    &mut self.settings_view.view_state,
                );
                if let BridgeEventOutcome::HostAction(action) = outcome {
                    self.handle_updater_host_action(action, None);
                }
                self.sync_updater_to_state(ctx);
            }
            HitAction::OpenUpdateSettings => {
                reduce(&mut self.state, UiAction::Navigate(NavPage::Settings));
                self.settings_view.view_state.navigate_to(
                    SettingsModuleId::Builtin(BuiltinSettingsModule::Updates),
                    None,
                );
                sync_navigation_shell(&mut self.nav_shell, &self.state);
                if let Some(c) = ctx {
                    c.request_animation_frame();
                }
            }
            HitAction::UpdateBanner(action) => {
                let outcome = self.updater.handle_banner_action(
                    action,
                    &mut self.settings_view.state,
                    &mut self.settings_view.view_state,
                );
                match outcome {
                    BannerActionOutcome::OpenUpdatesSettings => {
                        reduce(&mut self.state, UiAction::Navigate(NavPage::Settings));
                        self.settings_view.view_state.navigate_to(
                            SettingsModuleId::Builtin(BuiltinSettingsModule::Updates),
                            None,
                        );
                        sync_navigation_shell(&mut self.nav_shell, &self.state);
                        if let Some(c) = ctx {
                            c.request_animation_frame();
                        }
                    }
                    BannerActionOutcome::RequestAppExit(plan) => {
                        self.handle_updater_host_action(
                            BridgeHostAction::RequestAppExitAfterHandoff(plan),
                            ctx,
                        );
                    }
                    BannerActionOutcome::None
                    | BannerActionOutcome::Dismissed
                    | BannerActionOutcome::RuntimeActionDispatched => {
                        self.sync_updater_to_state(ctx);
                    }
                }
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
            HitAction::ToggleEnvExpanded(key) => {
                reduce(&mut self.state, UiAction::ToggleEnvExpanded(key));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ScanShims => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::ScanShims);
            }
            HitAction::PreviewShims => {
                reduce(&mut self.state, UiAction::SetPendingConfirm(None));
                self.dispatch_worker_command(WorkerCommand::SyncShims { dry_run: true });
            }
            HitAction::SetShimsViewTab(tab) => {
                reduce(&mut self.state, UiAction::SetShimsViewTab(tab));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::SetShimsActionFilter(filter) => {
                reduce(&mut self.state, UiAction::SetShimsActionFilter(filter));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::ToggleShimsExpanded(key) => {
                reduce(&mut self.state, UiAction::ToggleShimsExpanded(key));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::OpenLegacyYamlModal => {
                reduce(&mut self.state, UiAction::OpenLegacyYamlModal);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::OpenRepoBindModal => {
                reduce(&mut self.state, UiAction::OpenRepoBindModal);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::OpenRepoPushModal => {
                reduce(&mut self.state, UiAction::OpenRepoPushModal);
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::CopyText { text, feedback } => {
                let banner = match copy_to_system_clipboard(&text) {
                    Ok(()) => FeedbackBanner::Info(feedback),
                    Err(err) => FeedbackBanner::Error(err),
                };
                reduce(&mut self.state, UiAction::SetFeedback(banner));
                if let Some(c) = ctx {
                    c.invalidate();
                }
            }
            HitAction::OpenDirectory(path) => {
                open_external_url(&path);
            }
            HitAction::CopyDiagnostics => {
                let summary = self.state.build_diagnostic_summary();
                let copied_label = strings_for(&self.state).action_copied;
                let banner = match copy_to_system_clipboard(&summary) {
                    Ok(()) => FeedbackBanner::Info(String::from(copied_label)),
                    Err(err) => FeedbackBanner::Error(err),
                };
                reduce(&mut self.state, UiAction::SetFeedback(banner));
                if let Some(c) = ctx {
                    c.invalidate();
                }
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
                WorkerUpdate::EnvPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetEnvPreview(preview));
                }
                WorkerUpdate::ShimsPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetShimsPreview(preview));
                }
                WorkerUpdate::RepoStatus(status) => {
                    reduce(&mut self.state, UiAction::SetRepoStatus(status));
                }
                WorkerUpdate::RepoPreview(preview) => {
                    reduce(&mut self.state, UiAction::SetRepoPreview(preview));
                }
                WorkerUpdate::Feedback(banner) => {
                    reduce(&mut self.state, UiAction::SetFeedback(banner));
                }
                WorkerUpdate::EndPendingOp(op_key) => {
                    reduce(&mut self.state, UiAction::EndPendingOp(op_key));
                }
                WorkerUpdate::ServiceFeedback(msg) => {
                    reduce(&mut self.state, UiAction::RecordServiceFeedback(msg));
                }
                WorkerUpdate::LegacyYamlPreview(result) => {
                    reduce(&mut self.state, UiAction::SetLegacyYamlPreview(result));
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
        bind_install_artifacts_wake(&self.install_artifacts, wake.clone());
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
                            Ok(msg) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(msg.clone()));
                                }
                                FeedbackBanner::Info(msg)
                            }
                            Err(err) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(err.clone()));
                                }
                                FeedbackBanner::Error(err)
                            }
                        };
                        let _ = updates_tx.send(WorkerUpdate::EndPendingOp(
                            pending_op_restart_key(&name, scope),
                        ));
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(Some(name), log_limit);
                    }
                    Ok(WorkerCommand::StopTask {
                        name,
                        scope,
                        log_limit,
                    }) => {
                        let banner = match client.stop_task(&name, scope) {
                            Ok(msg) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(msg.clone()));
                                }
                                FeedbackBanner::Info(msg)
                            }
                            Err(err) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(err.clone()));
                                }
                                FeedbackBanner::Error(err)
                            }
                        };
                        let _ = updates_tx.send(WorkerUpdate::EndPendingOp(pending_op_stop_key(
                            &name, scope,
                        )));
                        let _ = updates_tx.send(WorkerUpdate::Feedback(banner));
                        push_refresh(Some(name), log_limit);
                    }
                    Ok(WorkerCommand::LaunchElevated { name, log_limit }) => {
                        let banner = match client.launch_elevated(&name) {
                            Ok(msg) => {
                                let _ = updates_tx.send(WorkerUpdate::ServiceFeedback(msg.clone()));
                                FeedbackBanner::Info(msg)
                            }
                            Err(err) => {
                                let _ = updates_tx.send(WorkerUpdate::ServiceFeedback(err.clone()));
                                FeedbackBanner::Error(err)
                            }
                        };
                        let _ = updates_tx
                            .send(WorkerUpdate::EndPendingOp(pending_op_elevated_key(&name)));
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
                                Ok(msg) => {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(msg.clone()));
                                    messages.push(msg);
                                }
                                Err(err) => {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(err.clone()));
                                    failed = Some(err);
                                }
                            }
                        }
                        let _ = updates_tx
                            .send(WorkerUpdate::EndPendingOp(String::from(PENDING_OP_RELOAD)));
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
                            Ok(msg) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(msg.clone()));
                                }
                                FeedbackBanner::Info(msg)
                            }
                            Err(err) => {
                                if scope == RuntimeScope::System {
                                    let _ =
                                        updates_tx.send(WorkerUpdate::ServiceFeedback(err.clone()));
                                }
                                FeedbackBanner::Error(err)
                            }
                        };
                        let _ = updates_tx
                            .send(WorkerUpdate::EndPendingOp(pending_op_shutdown_key(scope)));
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
                        let result = client.run_bootstrap(op, mode, dry_run);
                        if !dry_run {
                            let _ = updates_tx.send(WorkerUpdate::EndPendingOp(
                                pending_op_bootstrap_key(op, mode),
                            ));
                        }
                        match result {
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
                        let result = client.apply_env_sync(scope);
                        let _ = updates_tx
                            .send(WorkerUpdate::EndPendingOp(format!("env_apply:{scope:?}")));
                        match result {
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
                        let result = client.sync_shims(dry_run);
                        if !dry_run {
                            let _ = updates_tx
                                .send(WorkerUpdate::EndPendingOp(String::from("shims_apply")));
                        }
                        match result {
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
                    Ok(WorkerCommand::RefreshRepoStatus) => {
                        let status = client.query_repo_status();
                        let msg = format!("Repo status: {}", status.summary);
                        let _ = updates_tx.send(WorkerUpdate::RepoStatus(status));
                        let _ = updates_tx.send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
                        wake.wake();
                    }
                    Ok(WorkerCommand::PullRepo { dry_run, log_limit }) => {
                        let result = client.pull_repo(dry_run);
                        if !dry_run {
                            let _ = updates_tx
                                .send(WorkerUpdate::EndPendingOp(String::from("repo_pull")));
                        }
                        match result {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::RepoPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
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
                    Ok(WorkerCommand::PushRepo {
                        dry_run,
                        commit_message,
                        log_limit,
                    }) => {
                        let result = client.push_repo_with_message(dry_run, &commit_message);
                        if !dry_run {
                            let _ = updates_tx
                                .send(WorkerUpdate::EndPendingOp(String::from("repo_push")));
                        }
                        match result {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::RepoPreview(preview));
                                let _ = updates_tx
                                    .send(WorkerUpdate::Feedback(FeedbackBanner::Info(msg)));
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
                    Ok(WorkerCommand::ImportLegacyYaml { yaml }) => {
                        let result = client.import_legacy_yaml(&yaml);
                        let _ = updates_tx.send(WorkerUpdate::LegacyYamlPreview(result));
                        wake.wake();
                    }
                    Ok(WorkerCommand::BindRepo {
                        target,
                        branch,
                        dry_run,
                    }) => {
                        match client.bind_repo(&target, branch.as_deref(), dry_run) {
                            Ok(preview) => {
                                let msg = preview.summary.clone();
                                let _ = updates_tx.send(WorkerUpdate::RepoPreview(preview));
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
        self.sync_updater_to_state(Some(ctx));
        self.sync_install_artifacts_to_state(Some(ctx));
        // 同步操作系统强调色至模块化设置视图。
        if self.settings_view.system_accent != ctx.system_accent() {
            self.settings_view.apply_system_accent(ctx.system_accent());
            ctx.invalidate();
        }
        // 捕获操作系统深浅色切换（RunnerHost 在 System 模式下更新 ctx.theme），
        // 同步刷新 system_dark 并按当前 ThemePreference 施加目标主题。
        if ctx.theme() != self.last_applied_theme {
            self.handle_system_theme_changed(ctx.theme() == ThemeKind::Dark, Some(ctx));
        }
        // 持续推进 NavigationShell 侧栏折叠与指示条弹簧动画，收敛后自动恢复零重绘。
        if self.nav_shell.tick_now() {
            ctx.request_animation_frame();
        }
    }

    fn draw(&mut self, ctx: &AppContext, canvas: &mut UiCanvas<'_>) {
        let settings_path = self
            .settings_store
            .as_ref()
            .map(FileSettingsPersistence::path);
        let targets = draw_with_navigation_and_scroll(
            &self.state,
            &mut self.nav_shell,
            Some(&mut self.settings_view),
            settings_path,
            ctx.content_rect(),
            ctx.is_backdrop_active(),
            self.router.cursor(),
            self.content_scroll_y,
            canvas,
        );
        self.router.begin_frame();
        for target in targets {
            self.router.register(target.rect, target.action);
        }
    }

    fn on_pointer_move(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        let pos = Vec2::new(x, y);
        let nav_changed =
            self.nav_shell
                .on_pointer_move(ctx.content_rect(), pos, self.monotonic_now_ms());
        let content_changed = self.router.on_pointer_move(pos);
        if nav_changed || content_changed {
            ctx.invalidate();
        }
    }

    fn on_click(&mut self, ctx: &mut AppContext, x: f32, y: f32) {
        let pos = Vec2::new(x, y);
        if let Some(action) = self.router.hit_test(pos) {
            self.handle_hit_action(action, Some(ctx));
            return;
        }

        let events = self.nav_shell.on_click(ctx.content_rect(), pos);
        let mut animate = false;
        let mut navigated = false;
        for event in events {
            match event {
                NavigationViewEvent::ItemInvoked {
                    item_id: id,
                    is_settings_invoked,
                } => {
                    if id == NAV_ID_THEME {
                        self.handle_hit_action(HitAction::ToggleTheme, Some(ctx));
                        navigated = true;
                    } else if is_settings_invoked {
                        self.handle_hit_action(HitAction::Navigate(NavPage::Settings), Some(ctx));
                        navigated = true;
                        animate = true;
                    } else if let Some(page) = id_to_nav_page(id) {
                        self.handle_hit_action(HitAction::Navigate(page), Some(ctx));
                        navigated = true;
                        animate = true;
                    }
                }
                NavigationViewEvent::SelectionChanged {
                    selected_item_id,
                    is_settings_selected,
                } => {
                    if is_settings_selected {
                        self.handle_hit_action(HitAction::Navigate(NavPage::Settings), Some(ctx));
                        navigated = true;
                        animate = true;
                    } else if let Some(id) = selected_item_id
                        && let Some(page) = id_to_nav_page(id)
                    {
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
        if !navigated && self.state.page == NavPage::Settings {
            let _ = self.handle_settings_click(pos, Some(ctx));
            return;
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
    let settings_path = config.settings_path.unwrap_or_else(|| {
        HostBackend
            .default_paths()
            .config_dir
            .join(UI_SETTINGS_FILE_NAME)
    });
    let settings_store = FileSettingsPersistence::new(settings_path);
    let backdrop = resolve_backdrop_preference(
        store_backdrop_preference(&initial_state.settings),
        store_surface_style(&initial_state.settings) != unbound_ui::settings::SurfaceStyle::Solid,
    );
    let app_cfg = AppConfig {
        title: config.title,
        width: config.width,
        height: config.height,
        initial_theme: initial_state.theme.resolve(true),
        // 宿主始终保持 System 监听以接收平台 ThemeChanged 事件，
        // 由 PengjEnvDesktopApp 按用户 ThemePreference 精确裁决最终生效主题。
        theme_preference: ThemePreference::System,
        backdrop,
        icon: load_app_icon(),
        ..AppConfig::default()
    }
    .with_default_console_capture()
    .with_devtools_policy(DevToolsPolicy::Enabled);
    let updater = PengjEnvUpdater::new_default().with_startup_auto_check(true);
    let title = app_cfg.title.clone();
    let width = app_cfg.width;
    let height = app_cfg.height;
    let app = PengjEnvDesktopApp::with_settings_store_and_updater(
        client,
        initial_state,
        config.refresh_interval,
        Some(settings_store),
        updater,
    );
    let win_cfg = WindowConfig {
        title,
        width,
        height,
        ..WindowConfig::default()
    };
    unbound_app::window_runner::run_windowed_with_host(
        HostProfile::DesktopApp,
        PengjEnvApplication::new(app_cfg, app),
        win_cfg,
    )
    .map_err(|err| err.to_string())
}

/// 将 [`PengjEnvDesktopApp`] 通过 [`FacadeAppAdapter`] 挂载至声明式 [`Application`] 运行时，
/// 在设置页直接叠加 `ViewBuilder::settings_system` 统一声明式设置中心。
pub struct PengjEnvApplication<C: ControlPlaneClient + 'static> {
    facade: FacadeAppAdapter<PengjEnvDesktopApp<C>>,
    last_content_rect: Rect,
}

impl<C: ControlPlaneClient + 'static> PengjEnvApplication<C> {
    /// 构建声明式桌面应用外壳。
    #[must_use]
    pub fn new(config: AppConfig, app: PengjEnvDesktopApp<C>) -> Self {
        Self {
            facade: FacadeAppAdapter::new(config, app),
            last_content_rect: DEFAULT_VIEWPORT,
        }
    }
}

impl<C: ControlPlaneClient + 'static> Application for PengjEnvApplication<C> {
    type State = ();

    fn init(&mut self, ctx: &mut RuntimeAppContext) -> Self::State {
        self.facade.init(ctx);
        self.last_content_rect = ctx.content_rect();
        let app = self.facade.app();
        apply_settings_to_context(
            &app.settings_view().state,
            ctx,
            app.settings_view().system_dark,
            app.settings_view().system_accent,
        );
        let motion_policy = ctx.motion_policy();
        self.facade.app_mut().sync_motion_policy(motion_policy);
    }

    fn reduce(
        &mut self,
        state: &mut Self::State,
        event: AppEvent,
        ctx: &mut RuntimeAppContext,
    ) -> EventOutcome {
        self.last_content_rect = ctx.content_rect();
        let on_settings = self.facade.app().state().page == NavPage::Settings;
        match &event {
            AppEvent::Click { node, .. } => {
                if on_settings {
                    if self.facade.app_mut().handle_settings_node_click(*node, ctx) {
                        return EventOutcome::stopping(DirtyFlags::ALL);
                    }
                } else if self.facade.app_mut().handle_declarative_node_click(*node) {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::DragStart { node, .. } | AppEvent::Drag { node, .. } if on_settings => {
                if SettingsActionDecoder::is_draggable_control_key(*node)
                    && self.facade.app_mut().handle_settings_node_click(*node, ctx)
                {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::Key {
                key: AppKey::Tab,
                pressed: true,
                ..
            } if !on_settings => {
                if self.facade.app_mut().handle_modal_tab() {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::Key {
                key: AppKey::Escape,
                pressed: true,
                ..
            } if !on_settings => {
                if self.facade.app_mut().handle_escape_key() {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::Key {
                key: AppKey::Backspace,
                pressed: true,
                ..
            } if !on_settings => {
                if self.facade.app_mut().handle_modal_backspace()
                    || (self.facade.app().state().page == NavPage::Logs
                        && self.facade.app_mut().handle_logs_backspace())
                {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::Text { text } if !on_settings => {
                if self.facade.app_mut().handle_modal_text_input(text)
                    || (self.facade.app().state().page == NavPage::Logs
                        && self.facade.app_mut().handle_logs_text_input(text))
                {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            AppEvent::Wheel { delta, .. } if !on_settings => {
                if self.facade.app_mut().scroll_content_by(delta.y) {
                    return EventOutcome::stopping(DirtyFlags::ALL);
                }
            }
            _ => {}
        }
        let prev_view_state = {
            let s = self.facade.app().state();
            (
                s.page,
                s.detail_task.clone(),
                s.pending_confirm.is_some(),
                s.aggregated_alerts_open,
                s.legacy_yaml_modal.is_some(),
                s.repo_bind_modal.is_some(),
                s.repo_push_modal.is_some(),
            )
        };
        let outcome = self.facade.reduce(state, event, ctx);
        if self.facade.app().exit_requested() {
            ctx.exit_app();
        }
        let next_view_state = {
            let s = self.facade.app().state();
            (
                s.page,
                s.detail_task.clone(),
                s.pending_confirm.is_some(),
                s.aggregated_alerts_open,
                s.legacy_yaml_modal.is_some(),
                s.repo_bind_modal.is_some(),
                s.repo_push_modal.is_some(),
            )
        };
        let view_changed = prev_view_state != next_view_state;
        if self.facade.app().state().page == NavPage::Settings
            && self.facade.app_mut().sync_settings_text_inputs(ctx)
        {
            return EventOutcome::new(outcome.dirty | DirtyFlags::ALL);
        }
        if view_changed {
            return EventOutcome::new(outcome.dirty | DirtyFlags::ALL);
        }
        outcome
    }

    fn view(&mut self, state: &Self::State, view: &mut ViewBuilder<'_>) {
        self.facade.view(state, view);
        if self.facade.app().state().page == NavPage::Settings {
            let content_rect = self.last_content_rect;
            self.facade
                .app_mut()
                .render_declarative_settings(view, content_rect);
        } else {
            let ui_state = self.facade.app().state();
            if ui_state.pending_confirm.is_some() {
                draw_confirm_dialog_declarative(view, ui_state);
            } else if ui_state.detail_task.is_some() {
                draw_task_detail_drawer_declarative(view, ui_state);
            } else if ui_state.aggregated_alerts_open {
                draw_aggregated_alerts_declarative(view, ui_state);
            }
            draw_page_modals_slot(view, ui_state);
        }
    }

    fn draw_scale_osd(
        &mut self,
        state: &Self::State,
        frame: &ScaleOsdFrame,
        view: &mut ViewBuilder<'_>,
    ) -> bool {
        self.facade.draw_scale_osd(state, frame, view)
    }

    fn on_after_layout(
        &mut self,
        state: &mut Self::State,
        layout: &LayoutQuery<'_>,
        ctx: &mut RuntimeAppContext,
    ) -> DirtyFlags {
        self.facade.on_after_layout(state, layout, ctx)
    }

    fn on_app_exit(&mut self, _state: &mut Self::State, _ctx: &mut RuntimeAppContext) {
        self.facade.app_mut().on_app_exit();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PengjEnvDesktopApp, UI_SETTINGS_FILE_NAME, load_app_icon, resolve_backdrop_preference,
    };
    use crate::client::{
        AggregatedStatus, BootstrapOperation, BootstrapPreviewView, ConfigOverview,
        ControlPlaneClient, DoctorSummary, EnvSyncPreviewView, ScopeConnectionState,
        ShimsPreviewView, TaskViewItem, UpdateCheckView,
    };
    use crate::scene::HitAction;
    use crate::state::{
        ConfirmAction, NavPage, UiAction, UiState, clone_settings_store, reduce,
        store_theme_preference,
    };
    use pengj_env_core::bootstrap::BootstrapMode;
    use pengj_env_core::env_sync::EnvScope;
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use std::sync::Mutex;
    use std::thread;
    use std::time::Duration;
    use tempfile::TempDir;
    use unbound_ui::app::{StartupHandle, WakeHandle};
    use unbound_ui::desktop::UnboundApp;
    use unbound_ui::settings::{
        BackdropPreference, FileSettingsPersistence, MigrationPipeline, SettingsPersistenceBackend,
    };
    use unbound_ui::theme::{ThemeKind, ThemePreference};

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
                    command: String::from("/usr/bin/example-daemon"),
                    args: vec![String::from("--serve")],
                    cwd: Some(String::from("/var/lib/example")),
                    env_count: 2,
                    after: vec![String::from("bootstrap-init")],
                    probe_summary: Some(String::from("tcp:127.0.0.1:8080")),
                    last_exit_code: Some(0),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
                bootstrap_status: None,
                plan_items: Vec::new(),
                doctor: DoctorSummary::default(),
                repo_status: crate::client::RepoStatusView::default(),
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

        // 默认 ThemePreference::System -> Light -> Dark -> System
        app.handle_hit_action(HitAction::ToggleTheme, None);
        assert_eq!(app.state().theme, ThemePreference::Light);
        assert_eq!(
            store_theme_preference(&app.settings_view().state),
            ThemePreference::Light
        );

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
        assert!(calls.iter().any(|c| c == "launch_elevated:example-daemon"));
        assert!(calls.iter().any(|c| c == "shutdown:User"));

        // 覆盖 Env 与 Shims 页面导航、预览、扫描与二次确认同步
        app.handle_hit_action(HitAction::Navigate(NavPage::Env), None);
        app.handle_hit_action(HitAction::SetEnvScope(EnvScope::User), None);
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ApplyEnvSync {
                scope: EnvScope::User,
            }),
            None,
        );
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ApplyEnvSync {
                scope: EnvScope::User,
            }),
            None,
        );
        app.handle_hit_action(HitAction::Navigate(NavPage::Shims), None);
        app.handle_hit_action(HitAction::ScanShims, None);
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ApplyShimsSync),
            None,
        );
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ApplyShimsSync),
            None,
        );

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

    #[test]
    fn settings_persistence_three_state_sync_and_input_routing_work_end_to_end() {
        let tmp = TempDir::new().expect("create temp dir");
        let settings_path = tmp.path().join(UI_SETTINGS_FILE_NAME);
        let store = FileSettingsPersistence::new(&settings_path);
        let reader = FileSettingsPersistence::new(&settings_path);
        let pipeline = MigrationPipeline::default();

        let client = MockClient::new();
        let initial = UiState::default();
        let mut app = PengjEnvDesktopApp::with_settings_store(
            client,
            initial,
            Duration::from_secs(10),
            Some(store),
        );

        // 三态切换：System -> Light -> Dark -> System，每次均实时落盘 ui-settings.json
        assert_eq!(app.state().theme, ThemePreference::System);
        app.handle_hit_action(HitAction::ToggleTheme, None);
        assert_eq!(app.state().theme, ThemePreference::Light);
        assert_eq!(
            store_theme_preference(&reader.load(&pipeline).expect("load settings").store),
            ThemePreference::Light
        );

        app.handle_hit_action(HitAction::ToggleTheme, None);
        assert_eq!(app.state().theme, ThemePreference::Dark);
        assert_eq!(
            store_theme_preference(&reader.load(&pipeline).expect("load settings").store),
            ThemePreference::Dark
        );

        // 固定 Dark 模式下，系统切换为浅色不应改变有效主题
        app.handle_system_theme_changed(false, None);
        assert_eq!(app.settings_view().effective_theme_kind(), ThemeKind::Dark);

        // 切回 System 模式后立即跟随最新记录的 system_dark=false（Light）
        app.handle_hit_action(HitAction::ToggleTheme, None);
        assert_eq!(app.state().theme, ThemePreference::System);
        assert_eq!(app.settings_view().effective_theme_kind(), ThemeKind::Light);
        app.handle_system_theme_changed(true, None);
        assert_eq!(app.settings_view().effective_theme_kind(), ThemeKind::Dark);

        // 导航至 Settings 页并验证文本输入（搜索）、退格与滚轮路由
        app.handle_hit_action(HitAction::Navigate(NavPage::Settings), None);
        assert_eq!(app.state().page, NavPage::Settings);
        app.handle_settings_text_input('m', None);
        app.handle_settings_text_input('i', None);
        assert_eq!(app.settings_view().view_state.search_query, "mi");
        app.handle_settings_backspace(None);
        assert_eq!(app.settings_view().view_state.search_query, "m");
        app.handle_settings_scroll(48.0, None);

        // 验证后景材质映射
        assert_eq!(
            resolve_backdrop_preference(BackdropPreference::Mica, true),
            BackdropPreference::Mica
        );
        assert_eq!(
            resolve_backdrop_preference(BackdropPreference::Acrylic, false),
            BackdropPreference::None
        );
    }
    #[test]
    fn unified_updater_banner_settings_and_system_convergence_work_end_to_end() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use unbound_ui::settings::{BuiltinSettingsModule, SettingsEvent, SettingsModuleId};
        use unbound_ui::updater::{
            AppUpdaterConfig, ArtifactFetcher, DetectedSystemProxy, DownloadChunkCallback,
            ExternalUpdaterLaunchPlan, HttpDownloadResponse, MirrorProbeResult, ProcessLauncher,
            SharedNetworkProfile, UpdaterBackend, UpdaterError, UpdaterResult, UrlMirrorRule,
        };
        use unbound_ui::widgets::{UpdateBannerAction, UpdateBannerState, UpdateStatusBadgeState};

        struct StubFetcher;
        impl ArtifactFetcher for StubFetcher {
            fn fetch_bytes(
                &self,
                _url: &str,
                _cancel_flag: Option<Arc<AtomicBool>>,
                _on_chunk: Option<DownloadChunkCallback<'_>>,
            ) -> UpdaterResult<HttpDownloadResponse> {
                Err(UpdaterError::Network {
                    message: String::from("offline stub"),
                    status_code: None,
                    is_network_related: true,
                })
            }
        }

        struct StubLauncher;
        impl ProcessLauncher for StubLauncher {
            fn launch(&self, _plan: &ExternalUpdaterLaunchPlan) -> UpdaterResult<Option<u32>> {
                Ok(None)
            }
        }

        struct StubBackend;
        impl UpdaterBackend for StubBackend {
            fn build_fetcher(
                &self,
                _profile: &SharedNetworkProfile,
                _user_agent: &str,
            ) -> UpdaterResult<Arc<dyn ArtifactFetcher>> {
                Ok(Arc::new(StubFetcher))
            }

            fn probe_mirror(
                &self,
                _profile: &SharedNetworkProfile,
                _user_agent: &str,
                rule: &UrlMirrorRule,
            ) -> MirrorProbeResult {
                MirrorProbeResult {
                    rule_id: rule.id.clone(),
                    probed_url: rule.target.clone(),
                    reachable: true,
                    latency_ms: Some(12),
                    status_code: Some(200),
                    method_used: "HEAD",
                    band: unbound_ui::updater::MirrorLatencyBand::Fast,
                    error: None,
                }
            }

            fn test_connectivity(
                &self,
                _profile: &SharedNetworkProfile,
                _user_agent: &str,
                probe_url: &str,
            ) -> Result<String, String> {
                Ok(format!("ok: {probe_url}"))
            }

            fn detect_system_proxy(&self) -> DetectedSystemProxy {
                DetectedSystemProxy::default()
            }

            fn fetch_rules_document(
                &self,
                _profile: &SharedNetworkProfile,
                _user_agent: &str,
                _url: &str,
            ) -> UpdaterResult<String> {
                Ok(String::new())
            }

            fn process_launcher(&self) -> Arc<dyn ProcessLauncher> {
                Arc::new(StubLauncher)
            }
        }

        let tmp = TempDir::new().expect("temp dir");
        let config =
            AppUpdaterConfig::new("pengjiaxusz/pengj-env", "pengj-env", "0.5.1", "pengj-env")
                .with_paths(
                    tmp.path().to_path_buf(),
                    tmp.path().join("updates"),
                    tmp.path().join("pengj-env"),
                )
                .with_lifecycle_flags(false, false, true);
        let updater = crate::updater::PengjEnvUpdater::with_backend(config, Arc::new(StubBackend))
            .expect("init updater with stub backend");

        let mut app = PengjEnvDesktopApp::with_settings_store_and_updater(
            MockClient::new(),
            UiState::default(),
            Duration::from_secs(10),
            None,
            updater,
        );

        // 1. NavPage::System 工具栏不再保留旧 3 按钮，收敛为 Check Updates + Update Settings + Agent/Service 控制
        let mut system_state = app.state().clone();
        system_state.page = NavPage::System;
        let buttons = crate::scene::compute_page_toolbar_buttons(
            &system_state,
            unbound_ui::math::Rect::new(0.0, 0.0, 800.0, 500.0),
        );
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        let s = crate::scene::strings_for(&system_state);
        assert!(labels.contains(&s.system_check_update));
        assert!(labels.contains(&s.system_update_settings));
        assert!(!labels.contains(&"Dry-Run Update"));
        assert!(!labels.contains(&"Self Update"));

        // 2. 点击 OpenUpdateSettings 应跳转到 Settings -> Updates 模块
        app.handle_hit_action(HitAction::OpenUpdateSettings, None);
        assert_eq!(app.state().page, NavPage::Settings);
        assert_eq!(
            app.settings_view().view_state.active_module,
            SettingsModuleId::Builtin(BuiltinSettingsModule::Updates)
        );

        // 3. 模拟 Network 连通性测试事件通过 UpdateSettingsBridge 回写至 SettingsViewState
        let mut settings = clone_settings_store(&app.settings_view().state);
        let mut view_state = app.settings_view().view_state.clone();
        let _ = app.updater.handle_settings_event(
            &SettingsEvent::NetworkTestConnectivityRequested,
            &mut settings,
            &mut view_state,
        );
        thread::sleep(Duration::from_millis(80));
        let _ = app.updater.sync_to_settings(&mut view_state);
        assert!(
            view_state
                .network_draft
                .connectivity_status
                .as_deref()
                .is_some_and(|s| s.contains("Reachable"))
        );

        // 4. 触发检查更新后等待后台线程收敛并同步到横幅状态（离线 stub 会进入 Failed 横幅与 Error 徽标）
        app.handle_hit_action(HitAction::CheckUpdate, None);
        thread::sleep(Duration::from_millis(120));
        app.sync_updater_to_state(None);
        assert!(matches!(
            app.state().update_banner,
            Some(UpdateBannerState::Failed { .. })
        ));
        assert_eq!(app.state().update_badge, UpdateStatusBadgeState::Failed);

        // 5. 关闭横幅后当前会话隐藏，但徽标保持可见
        app.handle_hit_action(HitAction::UpdateBanner(UpdateBannerAction::Dismiss), None);
        assert_eq!(app.state().update_banner, None);
        assert_eq!(app.state().update_badge, UpdateStatusBadgeState::Failed);
    }

    #[test]
    fn motion_settings_json_store_roundtrip_syncs_to_runtime_and_nav_shell() {
        use super::PengjEnvApplication;
        use unbound_app::KeyboardA11yHarness;
        use unbound_ui::desktop::AppConfig;
        use unbound_ui::navigation::MotionCategory;
        use unbound_ui::settings::{
            MotionSettings, ReducedMotionMode, SettingsEvent, SettingsStore, SettingsViewState,
            apply_event, store_motion_settings,
        };

        let tmp = TempDir::new().expect("create temp dir");
        let settings_path = tmp.path().join(UI_SETTINGS_FILE_NAME);
        let store = FileSettingsPersistence::new(&settings_path);
        let pipeline = MigrationPipeline::default();

        // 1. 持久化四分类动效配置并通过 FileSettingsPersistence 回读
        let mut persisted = SettingsStore::new();
        let mut view_state = SettingsViewState::new();
        let mut motion = MotionSettings {
            enabled: true,
            animation_speed: 1.5,
            reduced_motion: ReducedMotionMode::AlwaysOff,
            ..MotionSettings::default()
        };
        motion.categories.movement.speed_scale = Some(2.0);
        motion.categories.scrolling.enabled = false;
        motion.categories.decorative.enabled = false;
        apply_event(
            &mut persisted,
            &mut view_state,
            &SettingsEvent::MotionChanged(motion),
        );
        store.save_store(&persisted).expect("save motion settings");

        let loaded = store.load(&pipeline).expect("load motion settings").store;
        assert_eq!(
            store_motion_settings(&loaded),
            store_motion_settings(&persisted)
        );

        // 2. 启动 PengjEnvApplication 并验证 init 经 apply_motion_settings 同步至 Runtime 与 NavigationShell
        let expected = store_motion_settings(&persisted).resolve_policy(false);
        let state = UiState {
            settings: loaded,
            ..UiState::default()
        };
        let app = PengjEnvDesktopApp::with_settings_store(
            MockClient::new(),
            state,
            Duration::from_secs(10),
            Some(store),
        );
        assert_eq!(app.nav_shell_motion_policy(), expected);

        let harness = KeyboardA11yHarness::new(
            PengjEnvApplication::new(AppConfig::default(), app),
            1280,
            720,
        );
        let policy = harness.runtime().context().motion_policy();
        assert_eq!(policy, expected);
        assert!(policy.category(MotionCategory::Movement).enabled);
        assert!((policy.category(MotionCategory::Movement).speed_scale - 2.0).abs() < 1e-4);
        assert!(!policy.category(MotionCategory::Scrolling).enabled);
        assert!(!policy.category(MotionCategory::Decorative).enabled);

        // 3. 验证统一 SettingsStore JSON 反序列化 anim_scrolling=false 并经 init 闭环同步
        let v1_path = tmp.path().join("v1-motion-settings.json");
        std::fs::write(
            &v1_path,
            r#"{"schema_version":1,"appearance":{"animations_enabled":true,"animation_speed":1.25,"reduced_motion":"full","anim_scrolling":false}}"#,
        )
        .expect("write v1 settings json");
        let v1_loaded = FileSettingsPersistence::new(&v1_path)
            .load(&pipeline)
            .expect("load v1 settings")
            .store;
        let v1_motion = store_motion_settings(&v1_loaded);
        assert!(v1_motion.enabled);
        assert!(!v1_motion.categories.scrolling.enabled);
        assert_eq!(v1_motion.reduced_motion, ReducedMotionMode::AlwaysOff);
        let v1_app = PengjEnvDesktopApp::new(
            MockClient::new(),
            UiState {
                settings: v1_loaded,
                ..UiState::default()
            },
            Duration::from_secs(10),
        );
        let v1_harness = KeyboardA11yHarness::new(
            PengjEnvApplication::new(AppConfig::default(), v1_app),
            1280,
            720,
        );
        let v1_policy = v1_harness.runtime().context().motion_policy();
        assert!(!v1_policy.category(MotionCategory::Scrolling).enabled);
    }

    #[test]
    fn escape_logs_search_and_scroll_routing_work() {
        let mut app = PengjEnvDesktopApp::new(
            MockClient::new(),
            UiState::default(),
            Duration::from_secs(10),
        );

        // Esc 应按优先级关闭确认弹窗、任务详情抽屉与聚合告警弹窗。
        app.handle_hit_action(
            HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
            None,
        );
        assert!(app.state().pending_confirm.is_some());
        assert!(app.handle_escape_key());
        assert!(app.state().pending_confirm.is_none());

        app.handle_hit_action(
            HitAction::OpenTaskDetail {
                name: String::from("example-daemon"),
                scope: RuntimeScope::User,
            },
            None,
        );
        assert!(app.state().detail_task.is_some());
        assert!(app.handle_escape_key());
        assert!(app.state().detail_task.is_none());

        app.handle_hit_action(HitAction::ToggleAggregatedAlerts, None);
        assert!(app.state().aggregated_alerts_open);
        assert!(app.handle_escape_key());
        assert!(!app.state().aggregated_alerts_open);

        // 日志页搜索输入与退格。
        app.handle_hit_action(HitAction::Navigate(NavPage::Logs), None);
        assert!(app.handle_logs_text_input("err"));
        assert_eq!(app.state().log_query, "err");
        assert!(app.handle_logs_backspace());
        assert_eq!(app.state().log_query, "er");

        // 滚动偏移更新并在切换页面时复位。
        assert!(app.scroll_content_by(64.0));
        assert!(app.content_scroll_y > 0.0);
        app.handle_hit_action(HitAction::Navigate(NavPage::Tasks), None);
        assert_eq!(app.content_scroll_y, 0.0);
    }

    #[test]
    fn details_click_opens_drawer_escape_closes_and_narrow_settings_collapse() {
        use crate::scene::compute_content_layout;
        use crate::scene::shell::compute_content_hit_targets_with_scroll;
        use crate::scene::sync_navigation_shell_for_width;
        use unbound_ui::math::{Rect, Vec2};

        let mut state = UiState::default();
        state.tasks.push(crate::client::TaskViewItem {
            name: String::from("syncthing-daemon"),
            scope: RuntimeScope::User,
            kind: pengj_env_core::TaskKind::Daemon,
            privilege: pengj_env_core::PrivilegeLevel::User,
            state: pengj_env_core::supervisor::TaskState::Stopped,
            pid: None,
            restart_count: 0,
            consecutive_failures: 0,
            last_exit_code: None,
            command: String::from("syncthing"),
            args: Vec::new(),
            cwd: None,
            env_count: 0,
            after: Vec::new(),
            probe_summary: None,
            source_label: String::from("config.toml"),
        });

        let mut app = PengjEnvDesktopApp::new(MockClient::new(), state, Duration::from_secs(10));

        // 1. 窄窗 780x720 下左侧导航栏应自动收折至紧凑轨（<= 48px）。
        let narrow_rect = Rect::new(0.0, 0.0, 780.0, 720.0);
        sync_navigation_shell_for_width(&mut app.nav_shell, &app.state, narrow_rect.size.x);
        let narrow_layout = app.nav_shell.sync_bounds(narrow_rect);
        assert!(
            narrow_layout.pane_rect.size.x <= 48.5,
            "expected narrow rail <= 48px, got {}",
            narrow_layout.pane_rect.size.x
        );
        assert!(!app.nav_shell.is_pane_open());

        // 2. Settings 页外层导航栏收折且 content_rect.origin.x 留出紧凑轨宽度。
        let wide_rect = Rect::new(0.0, 0.0, 1120.0, 720.0);
        app.handle_hit_action(HitAction::Navigate(NavPage::Settings), None);
        sync_navigation_shell_for_width(&mut app.nav_shell, &app.state, wide_rect.size.x);
        let settings_layout = app.nav_shell.sync_bounds(wide_rect);
        assert!(
            settings_layout.content_rect.origin.x >= 47.5,
            "expected settings content offset >= 48px, got {}",
            settings_layout.content_rect.origin.x
        );

        // 3. 切回 Tasks 并模拟点击 Details 按钮热区 -> 打开右侧详情抽屉 -> 按 Esc 关闭。
        app.handle_hit_action(HitAction::Navigate(NavPage::Tasks), None);
        sync_navigation_shell_for_width(&mut app.nav_shell, &app.state, wide_rect.size.x);
        let tasks_nav = app.nav_shell.sync_bounds(wide_rect);
        let content_layout = compute_content_layout(&app.state, tasks_nav);
        let targets = compute_content_hit_targets_with_scroll(&app.state, &content_layout, 0.0);
        app.router.begin_frame();
        for t in targets {
            app.router.register(t.rect, t.action);
        }
        let details_target = app
            .router
            .hit_test(Vec2::new(
                content_layout.page_body_rect.origin.x + content_layout.page_body_rect.size.x
                    - 16.0
                    - 64.0
                    - 6.0
                    - 78.0
                    - 6.0
                    - 34.0,
                crate::scene::page_content_below_toolbar(content_layout.page_body_rect)
                    .origin
                    .y
                    + 30.0,
            ))
            .expect("details button hit target should be resolved");
        assert!(
            matches!(details_target, HitAction::OpenTaskDetail { .. }),
            "expected OpenTaskDetail hit action, got {details_target:?}"
        );
        app.handle_hit_action(details_target, None);
        assert!(app.state().detail_task.is_some());
        assert!(app.handle_escape_key());
        assert!(app.state().detail_task.is_none());
    }
}
