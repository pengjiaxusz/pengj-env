//! 基于 `unbound-platform` 与 `unbound-gpu` 的原生桌面窗口宿主与事件循环（工单 #18）。
//!
//! 本模块负责创建 Windows（Win32）与 Linux（Wayland / X11）原生窗口、初始化 Vulkan 1.3
//! 呈现管线与交换链、将鼠标点击事件经 `scene::hit_test` 派发至 `UiState` 与
//! `ControlPlaneClient`，并在窗口关闭时安全释放所有 GPU 资源后退出进程。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pengj_env_core::RuntimeScope;
use raw_window_handle::HasDisplayHandle;
use unbound_gpu::surface::{AcquireOutcome, PresentOutcome};
use unbound_gpu::{
    Camera, Gpu, GpuConfig, PassLayer, PresentConfig, Renderer, SceneUpload, Surface, Swapchain,
};
use unbound_math::Rect;
use unbound_platform::{
    ButtonState, Extent, Flow, MouseButton, NativeWindow, PlatformApp, PlatformEvent,
    PlatformState, PlatformWindow, WindowConfig,
};

use crate::client::{ControlPlaneClient, ScopeConnectionState};
use crate::layout::DEFAULT_VIEWPORT;
use crate::scene::{BuiltScene, HitAction, build_scene, build_theme_lut, hit_test};
use crate::state::{FeedbackBanner, NavPage, UiAction, UiState, reduce};

/// 交换链图像获取超时时间（50 ms）。
const ACQUIRE_TIMEOUT_NS: u64 = 50_000_000;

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
            refresh_interval: Duration::from_secs(1),
        }
    }
}

/// 窗口活跃期间持有的 Vulkan 呈现资源（析构时按逆序安全销毁）。
struct WindowGpuState {
    renderer: Option<Renderer>,
    swapchain: Option<Swapchain>,
    surface: Option<Surface>,
    present: PresentConfig,
}

impl Drop for WindowGpuState {
    fn drop(&mut self) {
        if let Some(renderer) = self.renderer.take() {
            renderer.gpu.wait_idle();
            if let Some(swapchain) = self.swapchain.take() {
                swapchain.destroy(&renderer.gpu);
            }
            if let Some(surface) = self.surface.take() {
                surface.destroy(&renderer.gpu);
            }
            renderer.destroy();
        }
    }
}

/// 实现 `unbound_platform::PlatformApp` 的桌面客户端应用宿主。
pub struct DesktopWindowApp<C: ControlPlaneClient> {
    client: C,
    state: UiState,
    scene: BuiltScene,
    viewport: Rect,
    scale_factor: f32,
    cursor_pos: (f32, f32),
    scene_generation: u64,
    scene_dirty: bool,
    theme_dirty: bool,
    swapchain_dirty: bool,
    last_refresh: Instant,
    refresh_interval: Duration,
    gpu: Option<WindowGpuState>,
    init_error: Arc<Mutex<Option<String>>>,
}

impl<C: ControlPlaneClient> DesktopWindowApp<C> {
    /// 构建应用宿主并完成首帧 CPU 场景生成。
    pub fn new(client: C, state: UiState, refresh_interval: Duration) -> Self {
        let viewport = DEFAULT_VIEWPORT;
        let scene = build_scene(&state, viewport);
        Self {
            client,
            state,
            scene,
            viewport,
            scale_factor: 1.0,
            cursor_pos: (0.0, 0.0),
            scene_generation: 1,
            scene_dirty: true,
            theme_dirty: true,
            swapchain_dirty: false,
            last_refresh: Instant::now(),
            refresh_interval,
            gpu: None,
            init_error: Arc::new(Mutex::new(None)),
        }
    }

    /// 返回当前视图状态只读引用（便于测试与诊断）。
    pub fn state(&self) -> &UiState {
        &self.state
    }

    /// 返回最近一次 GPU 初始化失败信息（若无错误则为 `None`）。
    pub fn init_error(&self) -> Option<String> {
        self.init_error.lock().ok().and_then(|g| g.clone())
    }

    fn record_init_error(&mut self, msg: String) {
        if let Ok(mut guard) = self.init_error.lock() {
            *guard = Some(msg);
        }
    }

    /// 从本机双作用域控制面刷新任务状态与当前选中任务日志。
    pub fn refresh_from_client(&mut self) {
        let status = self.client.fetch_status();
        reduce(&mut self.state, UiAction::ApplyStatus(status));
        self.refresh_selected_logs();
        self.last_refresh = Instant::now();
        self.scene_dirty = true;
    }

    fn refresh_selected_logs(&mut self) {
        if let Some(selected) = self.state.selected_task.clone()
            && let Some(task) = self.state.tasks.iter().find(|t| t.name == selected)
            && let Ok(lines) = self
                .client
                .fetch_logs(&selected, task.scope, self.state.log_limit)
        {
            reduce(
                &mut self.state,
                UiAction::ApplyLogs {
                    task: selected,
                    lines,
                },
            );
        }
    }

    /// 将命中热区解析出的高层交互动作派发至状态机与控制面客户端。
    pub fn handle_hit_action(&mut self, action: HitAction) {
        match action {
            HitAction::Navigate(page) => {
                reduce(&mut self.state, UiAction::Navigate(page));
                if page == NavPage::Logs {
                    self.refresh_selected_logs();
                }
                self.scene_dirty = true;
            }
            HitAction::ToggleTheme => {
                reduce(&mut self.state, UiAction::ToggleTheme);
                self.theme_dirty = true;
                self.scene_dirty = true;
            }
            HitAction::ReloadAll => {
                let mut messages = Vec::new();
                if self.state.agent_connection == ScopeConnectionState::Online {
                    match self.client.reload(RuntimeScope::User) {
                        Ok(msg) => messages.push(msg),
                        Err(err) => {
                            reduce(
                                &mut self.state,
                                UiAction::SetFeedback(FeedbackBanner::Error(err)),
                            );
                            self.scene_dirty = true;
                            return;
                        }
                    }
                }
                if self.state.service_connection == ScopeConnectionState::Online {
                    match self.client.reload(RuntimeScope::System) {
                        Ok(msg) => messages.push(msg),
                        Err(err) => {
                            reduce(
                                &mut self.state,
                                UiAction::SetFeedback(FeedbackBanner::Error(err)),
                            );
                            self.scene_dirty = true;
                            return;
                        }
                    }
                }
                if !messages.is_empty() {
                    reduce(
                        &mut self.state,
                        UiAction::SetFeedback(FeedbackBanner::Info(messages.join("; "))),
                    );
                }
                self.refresh_from_client();
            }
            HitAction::SelectTask(name) => {
                reduce(&mut self.state, UiAction::SelectTask(Some(name)));
                self.refresh_selected_logs();
                self.scene_dirty = true;
            }
            HitAction::RestartTask { name, scope } => {
                match self.client.restart_task(&name, scope) {
                    Ok(msg) => {
                        reduce(
                            &mut self.state,
                            UiAction::SetFeedback(FeedbackBanner::Info(msg)),
                        );
                        self.refresh_from_client();
                    }
                    Err(err) => {
                        reduce(
                            &mut self.state,
                            UiAction::SetFeedback(FeedbackBanner::Error(err)),
                        );
                        self.scene_dirty = true;
                    }
                }
            }
            HitAction::StopTask { name, scope } => match self.client.stop_task(&name, scope) {
                Ok(msg) => {
                    reduce(
                        &mut self.state,
                        UiAction::SetFeedback(FeedbackBanner::Info(msg)),
                    );
                    self.refresh_from_client();
                }
                Err(err) => {
                    reduce(
                        &mut self.state,
                        UiAction::SetFeedback(FeedbackBanner::Error(err)),
                    );
                    self.scene_dirty = true;
                }
            },
        }
    }

    fn rebuild_scene_if_needed(&mut self) {
        if self.scene_dirty {
            self.scene = build_scene(&self.state, self.viewport);
            self.scene_generation = self.scene_generation.wrapping_add(1).max(1);
            self.scene_dirty = false;
        }
    }
}

impl<C: ControlPlaneClient> PlatformApp for DesktopWindowApp<C> {
    fn resumed(&mut self, _state: &mut PlatformState, window: &NativeWindow) {
        if self.gpu.is_some() {
            return;
        }

        let instance_extensions = window
            .display_handle()
            .map(|handle| {
                unbound_gpu::surface_extensions::required_instance_extensions(handle.as_raw())
            })
            .map(|exts| exts.into_iter().map(str::to_owned).collect())
            .unwrap_or_else(|_| vec![String::from("VK_KHR_surface")]);

        let gpu_config = GpuConfig {
            instance_extensions,
            device_extensions: vec![
                String::from("VK_KHR_swapchain"),
                String::from("VK_EXT_swapchain_maintenance1"),
                String::from("VK_KHR_present_wait"),
            ],
            ..Default::default()
        };

        let gpu = match Gpu::new(gpu_config) {
            Ok(gpu) => gpu,
            Err(err) => {
                let msg = format!(
                    "failed to initialize Vulkan device: {err}\n{}",
                    err.diagnostic_report()
                );
                eprintln!("{msg}");
                self.record_init_error(msg);
                window.request_close();
                return;
            }
        };

        let surface = match window.create_vulkan_surface(&gpu) {
            Ok(surface) => surface,
            Err(err) => {
                let msg = format!(
                    "failed to create Vulkan window surface: {err}\n{}",
                    err.diagnostic_report()
                );
                eprintln!("{msg}");
                gpu.destroy();
                self.record_init_error(msg);
                window.request_close();
                return;
            }
        };

        let size = window.inner_size();
        let (width, height) = (size.width.max(1), size.height.max(1));
        self.scale_factor = (window.scale_factor() as f32).max(0.5);
        self.viewport = Rect::new(
            0.0,
            0.0,
            width as f32 / self.scale_factor,
            height as f32 / self.scale_factor,
        );
        self.scene_dirty = true;

        let present = PresentConfig::from_capabilities(&gpu.enabled_device_extensions, false);
        let swapchain = match Swapchain::new(&gpu, &surface, width, height, &present) {
            Ok(swapchain) => swapchain,
            Err(err) => {
                let msg = format!(
                    "failed to create Vulkan swapchain ({width}x{height}): {err}\n{}",
                    err.diagnostic_report()
                );
                eprintln!("{msg}");
                surface.destroy(&gpu);
                gpu.destroy();
                self.record_init_error(msg);
                window.request_close();
                return;
            }
        };

        let gpu = Arc::new(gpu);
        let mut renderer = match Renderer::new_shared(Arc::clone(&gpu), width, height) {
            Ok(renderer) => renderer,
            Err(err) => {
                let msg = format!(
                    "failed to create unbound-gpu renderer ({width}x{height}): {err}\n{}",
                    err.diagnostic_report()
                );
                eprintln!("{msg}");
                swapchain.destroy(&gpu);
                surface.destroy(&gpu);
                if let Ok(owned_gpu) = Arc::try_unwrap(gpu) {
                    owned_gpu.destroy();
                }
                self.record_init_error(msg);
                window.request_close();
                return;
            }
        };

        let lut = build_theme_lut(self.state.theme);
        if let Err(err) = renderer.write_theme_lut(&lut) {
            eprintln!("warning: failed to upload initial theme LUT: {err}");
        }
        self.theme_dirty = false;

        self.gpu = Some(WindowGpuState {
            renderer: Some(renderer),
            swapchain: Some(swapchain),
            surface: Some(surface),
            present,
        });
        window.request_redraw();
    }

    fn event(
        &mut self,
        _state: &mut PlatformState,
        window: &NativeWindow,
        event: PlatformEvent,
    ) -> Flow {
        match event {
            PlatformEvent::CloseRequested => Flow::Exit,
            PlatformEvent::Resized(extent) | PlatformEvent::RecreateSwapchain(extent) => {
                if extent.width > 0 && extent.height > 0 {
                    self.viewport = Rect::new(
                        0.0,
                        0.0,
                        extent.width as f32 / self.scale_factor,
                        extent.height as f32 / self.scale_factor,
                    );
                    self.swapchain_dirty = true;
                    self.scene_dirty = true;
                    window.request_redraw();
                }
                Flow::Continue
            }
            PlatformEvent::ScaleFactorChanged(factor) => {
                self.scale_factor = (factor as f32).max(0.5);
                let size = window.inner_size();
                if size.width > 0 && size.height > 0 {
                    self.viewport = Rect::new(
                        0.0,
                        0.0,
                        size.width as f32 / self.scale_factor,
                        size.height as f32 / self.scale_factor,
                    );
                    self.scene_dirty = true;
                    window.request_redraw();
                }
                Flow::Continue
            }
            PlatformEvent::CursorMoved { x, y } => {
                self.cursor_pos = (x as f32, y as f32);
                Flow::Continue
            }
            PlatformEvent::MouseInput {
                state: ButtonState::Pressed,
                button: MouseButton::Left,
            } => {
                self.rebuild_scene_if_needed();
                if let Some(action) = hit_test(
                    &self.scene.hit_targets,
                    self.cursor_pos.0,
                    self.cursor_pos.1,
                ) {
                    self.handle_hit_action(action);
                    window.request_redraw();
                }
                Flow::Continue
            }
            _ => Flow::Continue,
        }
    }

    fn frame(&mut self, state: &mut PlatformState, window: &NativeWindow) -> Flow {
        if self.init_error().is_some() {
            return Flow::Exit;
        }

        if self.last_refresh.elapsed() >= self.refresh_interval {
            self.refresh_from_client();
        }
        self.rebuild_scene_if_needed();

        let Some(gpu_state) = self.gpu.as_mut() else {
            return Flow::Continue;
        };
        let (Some(renderer), Some(swapchain), Some(surface)) = (
            gpu_state.renderer.as_mut(),
            gpu_state.swapchain.as_mut(),
            gpu_state.surface.as_ref(),
        ) else {
            return Flow::Continue;
        };

        if self.swapchain_dirty {
            let size = window.inner_size();
            if size.width == 0 || size.height == 0 {
                return Flow::Continue;
            }
            if let Err(err) = swapchain.recreate(
                &renderer.gpu,
                surface,
                size.width,
                size.height,
                &gpu_state.present,
            ) {
                eprintln!("warning: failed to recreate swapchain: {err}");
                return Flow::Continue;
            }
            self.swapchain_dirty = false;
        }

        if self.theme_dirty {
            let lut = build_theme_lut(self.state.theme);
            if let Err(err) = renderer.write_theme_lut(&lut) {
                eprintln!("warning: failed to update theme LUT: {err}");
            }
            self.theme_dirty = false;
        }

        let (width, height) = swapchain.extent();
        if width == 0 || height == 0 {
            return Flow::Continue;
        }

        if let Err(err) = renderer.wait_for_previous_frame() {
            eprintln!("warning: waiting for previous frame failed: {err}");
            return Flow::Continue;
        }

        let image = match swapchain.acquire_outcome(ACQUIRE_TIMEOUT_NS) {
            Ok(AcquireOutcome::Ready { image, suboptimal }) => {
                if suboptimal {
                    self.swapchain_dirty = true;
                }
                image
            }
            Ok(AcquireOutcome::OutOfDate) => {
                self.swapchain_dirty = true;
                state.resize.mark_out_of_date(Extent::new(width, height));
                return Flow::Continue;
            }
            Err(err) => {
                eprintln!("warning: swapchain acquire failed: {err}");
                return Flow::Continue;
            }
        };

        let upload = SceneUpload {
            primitives: &self.scene.primitives,
            transforms: &self.scene.transforms,
            clips: &self.scene.clips,
            payloads: &self.scene.payloads,
            generation: self.scene_generation,
            camera: Camera::ui((width as f32, height as f32), self.scale_factor),
            key_prefix: (PassLayer::Ui as u64) << 56,
            dirty_ranges: &[],
            aux_changed: true,
            backdrops: &[],
            canvas_camera: None,
            canvas_primitive_count: 0,
        };

        if let Err(err) = renderer.render_into_swapchain(&upload, &image, width, height) {
            eprintln!("warning: render_into_swapchain failed: {err}");
            return Flow::Continue;
        }

        match swapchain.present_outcome(&renderer.gpu, image.index, image.render_finished) {
            Ok(PresentOutcome::Optimal) => {}
            Ok(PresentOutcome::Recreate) => {
                self.swapchain_dirty = true;
                state.resize.mark_out_of_date(Extent::new(width, height));
            }
            Err(err) => {
                eprintln!("warning: swapchain present failed: {err}");
            }
        }
        state.pacer.on_present(Instant::now());
        Flow::Continue
    }
}

/// 启动原生跨平台窗口并阻塞运行事件循环直至窗口关闭。
pub fn run_windowed<C: ControlPlaneClient>(
    client: C,
    initial_state: UiState,
    config: WindowHostConfig,
) -> Result<(), String> {
    let win_cfg = WindowConfig {
        title: config.title,
        width: config.width,
        height: config.height,
        resizable: true,
        decorations: true,
        min_width: 640,
        min_height: 420,
        visible: true,
        ..Default::default()
    };

    let window = PlatformWindow::new(&win_cfg)
        .map_err(|err| format!("failed to open native desktop window: {err}"))?;
    let app = DesktopWindowApp::new(client, initial_state, config.refresh_interval);
    let init_error_slot = Arc::clone(&app.init_error);
    window
        .run(app)
        .map_err(|err| format!("desktop window event loop error: {err}"))?;
    if let Ok(mut guard) = init_error_slot.lock()
        && let Some(err) = guard.take()
    {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::client::{AggregatedStatus, ConfigOverview, TaskViewItem};
    use crate::state::ThemeMode;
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
    fn hit_actions_update_state_and_dispatch_control_plane_commands() {
        let client = MockClient::new();
        let mut initial = UiState::default();
        reduce(&mut initial, UiAction::ApplyStatus(client.fetch_status()));

        let mut app = DesktopWindowApp::new(client, initial, Duration::from_secs(1));

        app.handle_hit_action(HitAction::Navigate(NavPage::Logs));
        assert_eq!(app.state().page, NavPage::Logs);
        assert_eq!(app.state().logs.len(), 1);

        app.handle_hit_action(HitAction::ToggleTheme);
        assert_eq!(app.state().theme, ThemeMode::Light);
        assert!(app.theme_dirty);

        app.handle_hit_action(HitAction::RestartTask {
            name: String::from("example-daemon"),
            scope: RuntimeScope::User,
        });
        assert_eq!(
            app.state().feedback,
            Some(FeedbackBanner::Info(String::from(
                "restarted example-daemon"
            )))
        );

        app.handle_hit_action(HitAction::StopTask {
            name: String::from("example-daemon"),
            scope: RuntimeScope::User,
        });
        assert_eq!(
            app.state().feedback,
            Some(FeedbackBanner::Info(String::from("stopped example-daemon")))
        );

        app.handle_hit_action(HitAction::ReloadAll);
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
