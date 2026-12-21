//! 桌面客户端交互命中路由与基于 `unbound-ui` / `unbound-widgets` 标准组件的画布绘制器。
//!
//! 本模块全面使用 `unbound-ui` / `unbound-widgets` 提供的默认样式标准控件构建
//! Tasks / Logs / Env Sync / App Shims / Config & Plan / Bootstrap / System 七页视图，
//! 零手绘自定义按钮、横幅或信息卡片：
//! - 壳层：`NavigationShell`（Win11 云母透明导航轨 + 圆角内容区 + 28px 页头 + 弹簧动效）；
//! - 页头与反馈：`DividerDesc`、`ButtonDesc`、`AlertDesc`；
//! - 工具栏：`SegmentedDesc`（分组筛选）、`ToggleButtonDesc`（切换项）、`ButtonDesc`（主/次动作）；
//! - 主体列表与详情：`SettingsCardDesc`、`BadgeDesc`、`TerminalViewDesc`；
//! - 全程纯 CPU 可测，不依赖 GPU 或显示服务器。

use std::path::Path;
use std::sync::Arc;

use pengj_env_core::bootstrap::BootstrapMode;
use pengj_env_core::env_sync::EnvScope;
use pengj_env_core::supervisor::TaskState;
use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
use unbound_abi::{Dim, Edges, Position, RawNodeDesc};
use unbound_app::{ViewBuilder, mix_key};
use unbound_math::Color;
use unbound_theme::{ThemeKind, typography};
use unbound_ui::canvas::UiCanvas;
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::{Rect, Vec2};
use unbound_ui::navigation::{
    NAVIGATION_VIEW_SETTINGS_ID, NavigationShell, NavigationViewIcon, NavigationViewItem,
    NavigationViewLayout, NavigationViewMenuItem, NavigationViewPaneDisplayMode,
};
use unbound_ui::settings::{
    Locale, LocalizedText, STANDARD_GENERAL_MODULE_ID, SettingsIconSlot, SettingsItemMeta,
    SettingsModuleDescriptor, SettingsModuleId, SettingsPage, SettingsRegistry,
    SettingsRenderHooks, SettingsStore, SettingsViewBuilderExt, SettingsViewConfig,
    SettingsViewState, StandardDesktopCapabilities, settings_page_title, store_effective_theme_kind,
    store_motion_settings,
};
use unbound_ui::theme::{ThemePreference, Token};
use unbound_ui::widgets::alert::{AlertDesc, Severity};
use unbound_ui::widgets::badge::{BadgeDesc, BadgeVariant};
use unbound_ui::widgets::button::{ButtonDesc, ButtonSize, ButtonVariant};
use unbound_ui::widgets::descriptions::{
    DESCRIPTION_ROW_HEIGHT, DescriptionsDesc, DescriptionsState,
};
use unbound_ui::widgets::divider::DividerDesc;
use unbound_ui::widgets::segmented::{SegmentedDesc, SegmentedState};
use unbound_ui::widgets::settings_card::{
    SETTINGS_CARD_COMPACT_HEIGHT, SETTINGS_CARD_MIN_HEIGHT, SettingsCardDesc, SettingsCardState,
};
use unbound_ui::widgets::spinner::SpinnerState;
use unbound_ui::widgets::terminal_view::{ConsoleFilter, LogLevel, TerminalViewDesc};
use unbound_ui::widgets::toggle_button::{ToggleButtonDesc, ToggleButtonState};
use unbound_ui::widgets::{
    AlignX, AlignY, ControlState, PointerPhase, UPDATE_BANNER_DEFAULT_HEIGHT, UpdateBannerAction,
    UpdateBannerDesc, UpdateBannerPartStates, UpdateBannerState, UpdateStatusBadgeDesc,
    UpdateStatusBadgeState, emit_update_banner_with_shaper, emit_update_status_badge,
};

use crate::client::BootstrapOperation;
use crate::state::{
    ConfirmAction, FeedbackBanner, NavPage, ScopeFilter, StateFilter, UiState,
    set_store_theme_preference, store_theme_preference,
};
use crate::updater::localized_banner_labels;

/// 导航项 ID：Tasks。
pub const NAV_ID_TASKS: u64 = 1;
/// 导航项 ID：Logs。
pub const NAV_ID_LOGS: u64 = 2;
/// 导航项 ID：Config & Plan。
pub const NAV_ID_CONFIG: u64 = 3;
/// 导航项 ID：OS Bootstrap。
pub const NAV_ID_BOOTSTRAP: u64 = 4;
/// 导航项 ID：System & Updates。
pub const NAV_ID_SYSTEM: u64 = 5;
/// 导航项 ID：Environment Variables。
pub const NAV_ID_ENV: u64 = 6;
/// 导航项 ID：App Shims。
pub const NAV_ID_SHIMS: u64 = 7;
/// 页脚导航项 ID：三态主题切换（Light -> Dark -> System）。
pub const NAV_ID_THEME: u64 = 100;
/// `pengj-env` 自定义设置模块标识（展示环境目录与设置持久化概览）。
pub const SETTINGS_MODULE_PENGJ_ENV: &str = "pengj-env";

/// 离线只读降级横幅展示文案。
pub const OFFLINE_BANNER_TEXT: &str = "Offline read-only mode — Agent and Service are stopped";

/// 离线提示横幅标准高度（对齐 `AlertDesc` 默认高度）。
pub const BANNER_HEIGHT: f32 = 44.0;
const BANNER_GAP: f32 = 12.0;
/// 反馈提示横幅标准高度（对齐 `AlertDesc` 默认高度）。
pub const FEEDBACK_HEIGHT: f32 = 44.0;
const FEEDBACK_GAP: f32 = 10.0;
const RELOAD_WIDTH: f32 = 104.0;
const RELOAD_HEIGHT: f32 = 32.0;
const TOOLBAR_HEIGHT: f32 = 32.0;
const TOOLBAR_GAP: f32 = 12.0;
/// 任务卡片标准行高（对齐 `SettingsCardDesc` 双行默认高度 68px）。
pub const TASK_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
/// 信息卡片标准行高（对齐 `SettingsCardDesc` 紧凑/双行默认高度）。
pub const INFO_ROW_HEIGHT: f32 = SETTINGS_CARD_MIN_HEIGHT;
/// 紧凑单行信息卡片高度（56px）。
pub const COMPACT_ROW_HEIGHT: f32 = SETTINGS_CARD_COMPACT_HEIGHT;
/// 卡片垂直间距。
pub const ROW_GAP: f32 = 8.0;

const NODE_DIVIDER: u64 = 1_000;
const NODE_RELOAD: u64 = 1_001;
const NODE_OFFLINE_ALERT: u64 = 1_002;
const NODE_FEEDBACK_ALERT: u64 = 1_003;
const NODE_UPDATE_BANNER: u64 = 1_004;
const NODE_UPDATE_BADGE: u64 = 1_005;
const NODE_TOOLBAR_BASE: u64 = 2_000;
const NODE_SEGMENT_BASE: u64 = 2_500;
const NODE_TASK_CARD_BASE: u64 = 3_000;
const NODE_TASK_BADGE_BASE: u64 = 3_500;
const NODE_TASK_ACTION_BASE: u64 = 4_000;
const NODE_LOG_HEADER: u64 = 5_000;
const NODE_LOG_TERMINAL: u64 = 5_001;
const NODE_INFO_ROW_BASE: u64 = 6_000;

/// 用户点击内容区某热区后触发的高层交互意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    Navigate(NavPage),
    ToggleTheme,
    ReloadAll,
    SetScopeFilter(ScopeFilter),
    SetStateFilter(StateFilter),
    StartAgent,
    RequestConfirm(ConfirmAction),
    SelectTask(String),
    RestartTask { name: String, scope: RuntimeScope },
    StopTask { name: String, scope: RuntimeScope },
    LaunchElevated(String),
    CycleTask(isize),
    SetLogLimit(usize),
    ToggleLogsErrorsOnly,
    RefreshLogs,
    ValidateConfig,
    RefreshRepoStatus,
    PreviewRepoPull,
    SetBootstrapMode(BootstrapMode),
    PreviewBootstrap { op: BootstrapOperation },
    CheckUpdate,
    OpenUpdateSettings,
    UpdateBanner(UpdateBannerAction),
    SetEnvScope(EnvScope),
    PreviewEnv,
    ScanShims,
    PreviewShims,
}

/// 逻辑像素空间下的单个可点击热区。
#[derive(Debug, Clone, PartialEq)]
pub struct HitTarget {
    pub rect: Rect,
    pub action: HitAction,
}

/// 单个工具栏控件描述（供绘制与无头几何验证共享）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolbarButton {
    pub rect: Rect,
    pub label: String,
    pub active: bool,
    pub danger: bool,
    pub icon: Option<FluentIcon>,
    pub is_toggle: bool,
    pub segment_group: Option<u8>,
    pub action: HitAction,
}

/// 右侧主内容区在 [`NavigationShell`] 内的同源几何布局（供绘制、命中检测与无头校验共享）。
#[derive(Debug, Clone, PartialEq)]
pub struct ContentRegionLayout {
    pub header_rect: Option<Rect>,
    pub reload_rect: Option<Rect>,
    pub body_area: Rect,
    pub offline_banner_rect: Option<Rect>,
    pub update_banner_rect: Option<Rect>,
    pub feedback_banner_rect: Option<Rect>,
    pub page_body_rect: Rect,
}

/// 将 [`NavPage`] 映射为 [`NavigationShell`] 导航项 ID。
#[must_use]
pub const fn nav_page_to_id(page: NavPage) -> u64 {
    match page {
        NavPage::Tasks => NAV_ID_TASKS,
        NavPage::Logs => NAV_ID_LOGS,
        NavPage::Env => NAV_ID_ENV,
        NavPage::Shims => NAV_ID_SHIMS,
        NavPage::Config => NAV_ID_CONFIG,
        NavPage::Bootstrap => NAV_ID_BOOTSTRAP,
        NavPage::System => NAV_ID_SYSTEM,
        NavPage::Settings => NAVIGATION_VIEW_SETTINGS_ID,
    }
}

/// 将导航项 ID 反向映射为 [`NavPage`]（非主导航项返回 `None`）。
#[must_use]
pub const fn id_to_nav_page(id: u64) -> Option<NavPage> {
    match id {
        NAV_ID_TASKS => Some(NavPage::Tasks),
        NAV_ID_LOGS => Some(NavPage::Logs),
        NAV_ID_ENV => Some(NavPage::Env),
        NAV_ID_SHIMS => Some(NavPage::Shims),
        NAV_ID_CONFIG => Some(NavPage::Config),
        NAV_ID_BOOTSTRAP => Some(NavPage::Bootstrap),
        NAV_ID_SYSTEM => Some(NavPage::System),
        NAVIGATION_VIEW_SETTINGS_ID => Some(NavPage::Settings),
        _ => None,
    }
}

/// 返回侧栏页脚三态主题切换项的文本标签。
#[must_use]
pub const fn theme_footer_label(theme: ThemePreference) -> &'static str {
    match theme {
        ThemePreference::Light => "Theme: Light",
        ThemePreference::Dark => "Theme: Dark",
        ThemePreference::System => "Theme: System",
        ThemePreference::HighContrast => "Theme: Contrast",
    }
}

/// 返回侧栏页脚三态主题切换项的矢量图标。
#[must_use]
pub const fn theme_footer_icon(theme: ThemePreference) -> FluentIcon {
    match theme {
        ThemePreference::Light => FluentIcon::Sun,
        ThemePreference::Dark => FluentIcon::Moon,
        ThemePreference::System => FluentIcon::Desktop,
        ThemePreference::HighContrast => FluentIcon::Eye,
    }
}

/// 返回页面主标题（与 [`NavigationShell`] 顶部 28px 页头保持一致）。
#[must_use]
pub const fn page_header_title(page: NavPage) -> &'static str {
    match page {
        NavPage::Tasks => "Tasks Overview",
        NavPage::Logs => "Task Logs",
        NavPage::Env => "Environment Variables",
        NavPage::Shims => "App Shims",
        NavPage::Config => "Config & Plan",
        NavPage::Bootstrap => "OS Bootstrap",
        NavPage::System => "System & Updates",
        NavPage::Settings => settings_page_title(Locale::EnUs),
    }
}

/// 声明式设置中心外层宿主容器节点键。
const SETTINGS_VIEW_HOST_KEY: u64 = 0x5E77_9E01;
/// 声明式设置中心根节点键（传入 `ViewBuilder::settings_system`）。
const SETTINGS_VIEW_ROOT_KEY: u64 = 0x5E77_9E02;
/// `pengj-env` 自定义设置模块信息卡片键前缀。
const SETTINGS_CUSTOM_CARD_KEY_BASE: u64 = 0x5E77_9E10;

/// 构建 `pengj-env` 模块化设置注册表（基于标准桌面设置预设 + `pengj-env` 环境概览自定义模块）。
#[must_use]
pub fn build_settings_registry() -> SettingsRegistry {
    let mut registry =
        SettingsRegistry::with_standard_desktop_preset(&StandardDesktopCapabilities::default());
    let module_id = SettingsModuleId::Custom(String::from(SETTINGS_MODULE_PENGJ_ENV));
    let mut desc = SettingsModuleDescriptor::new(
        module_id.clone(),
        LocalizedText::bilingual("Environment", "环境概览"), // lang-ok: localized zh-CN settings copy
        LocalizedText::bilingual(
            "pengj-env directories, IPC endpoints, and UI settings file",
            "pengj-env 目录、IPC 端点与 UI 设置文件", // lang-ok: localized zh-CN settings copy
        ),
        FluentIcon::EnvVars,
    );
    desc.items = vec![
        SettingsItemMeta::new(
            "pengj_env.config_dir",
            module_id.clone(),
            LocalizedText::bilingual("Configuration Directory", "配置目录"), // lang-ok: localized zh-CN settings copy
            LocalizedText::bilingual(
                "Directory containing config.toml and ui-settings.json",
                "存放 config.toml 与 ui-settings.json 的目录", // lang-ok: localized zh-CN settings copy
            ),
        )
        .with_keywords(vec![
            String::from("config"),
            String::from("pengj-env"),
            String::from("directory"),
            String::from("toml"),
            String::from("配置"), // lang-ok: localized zh-CN search keyword
            String::from("目录"), // lang-ok: localized zh-CN search keyword
        ]),
        SettingsItemMeta::new(
            "pengj_env.state_dir",
            module_id.clone(),
            LocalizedText::bilingual("State & Logs Directory", "状态与日志目录"), // lang-ok: localized zh-CN settings copy
            LocalizedText::bilingual(
                "Directory storing runtime state and task logs",
                "存放运行态数据与任务日志的目录", // lang-ok: localized zh-CN settings copy
            ),
        )
        .with_keywords(vec![
            String::from("state"),
            String::from("logs"),
            String::from("runtime"),
            String::from("状态"), // lang-ok: localized zh-CN search keyword
            String::from("日志"), // lang-ok: localized zh-CN search keyword
        ]),
        SettingsItemMeta::new(
            "pengj_env.ipc",
            module_id,
            LocalizedText::bilingual("Control Plane IPC", "控制面 IPC"), // lang-ok: localized zh-CN settings copy
            LocalizedText::bilingual(
                "Agent and Service local NDJSON IPC connection status",
                "Agent 与 Service 本机 NDJSON IPC 连接状态", // lang-ok: localized zh-CN settings copy
            ),
        )
        .with_keywords(vec![
            String::from("ipc"),
            String::from("agent"),
            String::from("service"),
            String::from("连接"), // lang-ok: localized zh-CN search keyword
            String::from("服务"), // lang-ok: localized zh-CN search keyword
        ]),
    ];
    registry.register_module(desc);
    registry
}

/// 声明式模块化设置中心状态容器（基于 `unbound-ui` 统一 `ViewBuilder::settings_system`）。
#[derive(Debug)]
pub struct PengjEnvSettingsView {
    /// 持久化设置存储。
    pub state: SettingsStore,
    /// 设置中心运行态视图状态（活动模块、搜索词、滚动位置与输入缓冲）。
    pub view_state: SettingsViewState,
    /// 设置模块与搜索索引注册表。
    pub registry: SettingsRegistry,
    /// 当前操作系统深色模式标志（在 `ThemePreference::System` 下生效）。
    pub system_dark: bool,
    /// 当前操作系统强调色（在 `AccentMode::System` 下生效）。
    pub system_accent: Option<Color>,
    /// 当前操作系统透明度特效开关。
    pub system_transparency_enabled: bool,
}

impl PengjEnvSettingsView {
    /// 基于初始 [`SettingsStore`] 与 [`SettingsRegistry`] 构建声明式设置视图容器。
    #[must_use]
    pub fn new(state: SettingsStore, registry: SettingsRegistry) -> Self {
        let mut view_state = SettingsViewState::new();
        let preferred = SettingsModuleId::Custom(String::from(STANDARD_GENERAL_MODULE_ID));
        let resolved = registry.resolve_visible_active_module(&preferred, Some(&view_state));
        view_state.navigate_to(resolved, None);
        Self {
            state,
            view_state,
            registry,
            system_dark: true,
            system_accent: None,
            system_transparency_enabled: true,
        }
    }

    /// 计算当前实际生效的主题种类。
    #[must_use]
    pub fn effective_theme_kind(&self) -> ThemeKind {
        store_effective_theme_kind(&self.state, self.system_dark)
    }

    /// 同步操作系统深浅色偏好。
    pub fn apply_system_dark(&mut self, system_dark: bool) {
        self.system_dark = system_dark;
    }

    /// 同步操作系统强调色。
    pub fn apply_system_accent(&mut self, accent: Option<Color>) {
        self.system_accent = accent;
    }

    /// 按三态顺序循环切换主题偏好：`System -> Light -> Dark -> System`。
    pub fn cycle_theme_three_state(&mut self) -> ThemePreference {
        let next = match store_theme_preference(&self.state) {
            ThemePreference::System => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::Dark,
            ThemePreference::Dark | ThemePreference::HighContrast => ThemePreference::System,
        };
        set_store_theme_preference(&mut self.state, next);
        next
    }

    /// 将字符输入追加到设置页全局搜索词（供无头测试与快捷输入复用）。
    pub fn handle_text_input(&mut self, ch: char) {
        if !ch.is_control() {
            self.view_state.search_query.push(ch);
        }
    }

    /// 从设置页全局搜索词末尾删除一个字符。
    pub fn handle_backspace(&mut self) {
        self.view_state.search_query.pop();
    }

    /// 更新设置页垂直滚动偏移（纯状态维护，实际滚动由声明式运行时托管）。
    pub fn handle_scroll(&mut self, _delta_y: f32) {}

    /// 构建与当前设置状态、主题、强调色与透明度一致的 [`SettingsViewConfig`]。
    #[must_use]
    pub fn build_view_config(&self) -> SettingsViewConfig<'static> {
        let active_locale = Locale::from_tag(&self.state.builtin().language.locale);
        SettingsViewConfig::new(active_locale)
            .with_sidebar(true)
            .with_system_dark(self.system_dark)
            .with_system_accent(self.system_accent)
            .with_system_transparency(self.system_transparency_enabled)
    }

    /// 在声明式 [`ViewBuilder`] 指定视口矩形内渲染统一设置中心与 `pengj-env` 自定义模块。
    pub fn render_declarative(
        &mut self,
        view: &mut ViewBuilder<'_>,
        body_rect: Rect,
        ui_state: &UiState,
        settings_path: Option<&Path>,
    ) {
        if body_rect.size.x <= 0.0 || body_rect.size.y <= 0.0 {
            return;
        }
        let config = self.build_view_config();
        let active_locale = config.locale;

        let mut hooks = PengjEnvSettingsHooks {
            ui_state,
            settings_path,
            locale: active_locale,
        };

        let mut host_desc = RawNodeDesc::container()
            .row()
            .width(Dim::px(body_rect.size.x.max(0.0)))
            .height(Dim::px(body_rect.size.y.max(0.0)));
        host_desc.position = Position::Absolute as u8;
        host_desc.inset = Edges {
            left: body_rect.origin.x,
            top: body_rect.origin.y,
            right: 0.0,
            bottom: 0.0,
        };

        view.container(SETTINGS_VIEW_HOST_KEY, host_desc, |host| {
            let _ = host.settings_system(
                SETTINGS_VIEW_ROOT_KEY,
                &config,
                &self.state,
                &mut self.view_state,
                &self.registry,
                &mut hooks,
            );
        });
    }
}

/// `pengj-env` 自定义设置模块的声明式渲染钩子实现（零特化复用 `SettingsPage::section` 与 `card`）。
struct PengjEnvSettingsHooks<'a> {
    ui_state: &'a UiState,
    settings_path: Option<&'a Path>,
    locale: Locale,
}

impl SettingsRenderHooks for PengjEnvSettingsHooks<'_> {
    fn render_custom_module(
        &mut self,
        page: &mut SettingsPage<'_, '_>,
        custom_id: &str,
        _subpage: Option<&str>,
        _store: &SettingsStore,
    ) {
        if custom_id != SETTINGS_MODULE_PENGJ_ENV {
            return;
        }
        let is_zh = matches!(self.locale, Locale::ZhCn | Locale::ZhTw);
        let settings_file = self.settings_path.map_or_else(
            || {
                if is_zh {
                    String::from("<默认配置目录>/ui-settings.json") // lang-ok: localized zh-CN settings copy
                } else {
                    String::from("<default config dir>/ui-settings.json")
                }
            },
            |p| p.display().to_string(),
        );
        let not_loaded = if is_zh {
            "<未加载>" // lang-ok: localized zh-CN settings copy
        } else {
            "<not loaded>"
        };
        let config_dir = if self.ui_state.config_overview.config_dir.is_empty() {
            not_loaded
        } else {
            self.ui_state.config_overview.config_dir.as_str()
        };
        let state_dir = if self.ui_state.config_overview.state_dir.is_empty() {
            not_loaded
        } else {
            self.ui_state.config_overview.state_dir.as_str()
        };
        let profiles = if self.ui_state.config_overview.active_profiles.is_empty() {
            if is_zh {
                String::from("<默认>") // lang-ok: localized zh-CN settings copy
            } else {
                String::from("<default>")
            }
        } else {
            self.ui_state.config_overview.active_profiles.join(", ")
        };
        let status_detail = if is_zh {
            format!(
                "Agent: {:?} · Service: {:?} · 配置档位: {profiles}", // lang-ok: localized zh-CN settings copy
                self.ui_state.agent_connection, self.ui_state.service_connection
            )
        } else {
            format!(
                "Agent: {:?} · Service: {:?} · Profiles: {profiles}",
                self.ui_state.agent_connection, self.ui_state.service_connection
            )
        };
        let section_title = if is_zh {
            "环境与控制面概览" // lang-ok: localized zh-CN settings copy
        } else {
            "Environment & Control Plane"
        };

        page.section(SETTINGS_CUSTOM_CARD_KEY_BASE, section_title, |sec| {
            sec.card(
                mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 1),
                SettingsIconSlot::fluent(FluentIcon::FileText),
                if is_zh {
                    "UI 设置文件" // lang-ok: localized zh-CN settings copy
                } else {
                    "UI Settings File"
                },
                settings_file,
                |ui, k| {
                    ui.text_muted(
                        k.wrapping_add(1),
                        if is_zh {
                            "自动保存" // lang-ok: localized zh-CN settings copy
                        } else {
                            "Auto-save"
                        },
                        typography::font_size::CAPTION,
                    );
                },
            );
            sec.card(
                mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 2),
                SettingsIconSlot::fluent(FluentIcon::Folder),
                if is_zh {
                    "配置目录" // lang-ok: localized zh-CN settings copy
                } else {
                    "Configuration Directory"
                },
                config_dir,
                |ui, k| {
                    ui.text_muted(
                        k.wrapping_add(1),
                        if is_zh {
                            "只读" // lang-ok: localized zh-CN settings copy
                        } else {
                            "Read-only"
                        },
                        typography::font_size::CAPTION,
                    );
                },
            );
            sec.card(
                mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 3),
                SettingsIconSlot::fluent(FluentIcon::Drive),
                if is_zh {
                    "状态与日志目录" // lang-ok: localized zh-CN settings copy
                } else {
                    "State & Logs Directory"
                },
                state_dir,
                |_, _| {},
            );
            sec.card(
                mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 4),
                SettingsIconSlot::fluent(FluentIcon::EnvVars),
                if is_zh {
                    "控制面状态" // lang-ok: localized zh-CN settings copy
                } else {
                    "Control Plane Status"
                },
                status_detail,
                |ui, k| {
                    let status = match (is_zh, self.ui_state.offline_fallback) {
                        (true, true) => "离线",  // lang-ok: localized zh-CN settings copy
                        (true, false) => "在线", // lang-ok: localized zh-CN settings copy
                        (false, true) => "Offline",
                        (false, false) => "Online",
                    };
                    ui.text_muted(k.wrapping_add(1), status, typography::font_size::CAPTION);
                },
            );
        });
    }
}

/// 使用初始 [`SettingsStore`] 构建开箱即用的 [`PengjEnvSettingsView`]。
#[must_use]
pub fn build_settings_canvas_view(settings: SettingsStore) -> PengjEnvSettingsView {
    PengjEnvSettingsView::new(settings, build_settings_registry())
}

/// 构造 `pengj-env` 桌面端正式 [`NavigationShell`]（七大 CLI 功能页 + 页脚三态主题切换 + 内置 Settings 入口）。
#[must_use]
pub fn build_navigation_shell(state: &UiState) -> NavigationShell {
    let menu_items = vec![
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_TASKS, "Tasks").with_icon(FluentIcon::Layers),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_LOGS, "Logs").with_icon(FluentIcon::Terminal),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_ENV, "Env Sync").with_icon(FluentIcon::EnvVars),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SHIMS, "App Shims").with_icon(FluentIcon::AllApps),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_CONFIG, "Config & Plan")
                .with_icon(FluentIcon::Documents),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_BOOTSTRAP, "Bootstrap").with_icon(FluentIcon::Package),
        ),
        NavigationViewMenuItem::Item(
            NavigationViewItem::new(NAV_ID_SYSTEM, "System").with_icon(FluentIcon::Info),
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
        .with_header(page_header_title(state.page))
        .with_selected(nav_page_to_id(state.page))
        .with_motion_policy(motion_policy)
}

/// 将最新 [`UiState`] 同步至 [`NavigationShell`]（选中项、页头标题、主题标签与图标）。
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
        shell.desc_mut().header = Some(page_header_title(state.page).to_owned());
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

/// 基于 [`NavigationViewLayout`] 计算右侧内容区的全部语义矩形（页头操作、状态横幅与页面主体）。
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
        feedback_banner_rect,
        page_body_rect,
    }
}

/// 计算当前页面顶部工具栏的同源控件列表（供标准组件绘制、命中与无头校验共享）。
#[must_use]
pub fn compute_page_toolbar_buttons(state: &UiState, body_rect: Rect) -> Vec<ToolbarButton> {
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
                        "All",
                        52.0,
                        state.scope_filter == ScopeFilter::All,
                        HitAction::SetScopeFilter(ScopeFilter::All),
                    ),
                    (
                        "User",
                        56.0,
                        state.scope_filter == ScopeFilter::User,
                        HitAction::SetScopeFilter(ScopeFilter::User),
                    ),
                    (
                        "System",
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
                        "Any",
                        52.0,
                        state.state_filter == StateFilter::All,
                        HitAction::SetStateFilter(StateFilter::All),
                    ),
                    (
                        "Run",
                        54.0,
                        state.state_filter == StateFilter::Running,
                        HitAction::SetStateFilter(StateFilter::Running),
                    ),
                    (
                        "Alert",
                        60.0,
                        state.state_filter == StateFilter::Attention,
                        HitAction::SetStateFilter(StateFilter::Attention),
                    ),
                ],
            );

            // 右侧常驻进程启停操作（离线可一键拉起 Agent，在线提供二次确认 Shutdown）
            let mut rx = right_edge;
            if state.service_online() {
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownService);
                let w = if confirm { 130.0 } else { 122.0 };
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Svc")
                        } else {
                            String::from("Shutdown Svc")
                        },
                        active: confirm,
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
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownAgent);
                let w = if confirm { 136.0 } else { 132.0 };
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Stop")
                        } else {
                            String::from("Shutdown Agent")
                        },
                        active: confirm,
                        danger: true,
                        icon: Some(FluentIcon::Stop),
                        is_toggle: false,
                        segment_group: None,
                        action: HitAction::RequestConfirm(ConfirmAction::ShutdownAgent),
                    });
                }
            } else {
                let w = 114.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Start Agent"),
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
                    "Errors Only"
                } else {
                    "All Lines"
                },
                104.0,
                state.logs_errors_only,
                false,
                None,
                true,
                HitAction::ToggleLogsErrorsOnly,
            );
            let w = 96.0;
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: String::from("Refresh"),
                    active: true,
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
                        "All",
                        52.0,
                        state.env_scope == EnvScope::All,
                        HitAction::SetEnvScope(EnvScope::All),
                    ),
                    (
                        "User",
                        58.0,
                        state.env_scope == EnvScope::User,
                        HitAction::SetEnvScope(EnvScope::User),
                    ),
                    (
                        "System",
                        70.0,
                        state.env_scope == EnvScope::System,
                        HitAction::SetEnvScope(EnvScope::System),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                "Preview Plan",
                118.0,
                false,
                false,
                Some(FluentIcon::Search),
                false,
                HitAction::PreviewEnv,
            );
            let sync_action = ConfirmAction::SyncEnv {
                scope: state.env_scope,
            };
            let confirm = state.pending_confirm == Some(sync_action);
            let w = if confirm { 142.0 } else { 108.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from("Confirm Env Sync")
                    } else {
                        String::from("Sync Env")
                    },
                    active: true,
                    danger: confirm,
                    icon: Some(FluentIcon::Sync),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(sync_action),
                });
            }
        }
        NavPage::Shims => {
            push_left(
                &mut buttons,
                &mut x,
                "Scan Apps",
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
                "Preview Sync",
                122.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewShims,
            );
            let confirm = state.pending_confirm == Some(ConfirmAction::SyncShims);
            let w = if confirm { 140.0 } else { 114.0 };
            if right_edge - w >= x + 8.0 {
                buttons.push(ToolbarButton {
                    rect: Rect::new(right_edge - w, y, w, TOOLBAR_HEIGHT),
                    label: if confirm {
                        String::from("Confirm Shims")
                    } else {
                        String::from("Sync Shims")
                    },
                    active: true,
                    danger: confirm,
                    icon: Some(FluentIcon::Sync),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(ConfirmAction::SyncShims),
                });
            }
        }
        NavPage::Config => {
            push_left(
                &mut buttons,
                &mut x,
                "Validate Config",
                134.0,
                true,
                false,
                Some(FluentIcon::Check),
                false,
                HitAction::ValidateConfig,
            );
            push_left(
                &mut buttons,
                &mut x,
                "Repo Status",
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
                "Preview Pull",
                118.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewRepoPull,
            );

            let push_confirm = state.pending_confirm == Some(ConfirmAction::PushRepo);
            let pull_confirm = state.pending_confirm == Some(ConfirmAction::PullRepo);
            let mut rx = right_edge;
            let push_w = if push_confirm { 126.0 } else { 104.0 };
            if rx - push_w >= x + 8.0 {
                rx -= push_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, push_w, TOOLBAR_HEIGHT),
                    label: if push_confirm {
                        String::from("Confirm Push")
                    } else {
                        String::from("Push Repo")
                    },
                    active: push_confirm,
                    danger: push_confirm,
                    icon: Some(FluentIcon::Upload),
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(ConfirmAction::PushRepo),
                });
                rx -= gap;
            }
            let pull_w = if pull_confirm { 124.0 } else { 102.0 };
            if rx - pull_w >= x + 8.0 {
                rx -= pull_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, pull_w, TOOLBAR_HEIGHT),
                    label: if pull_confirm {
                        String::from("Confirm Pull")
                    } else {
                        String::from("Pull Repo")
                    },
                    active: true,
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
                        "User",
                        54.0,
                        state.bootstrap_mode == BootstrapMode::User,
                        HitAction::SetBootstrapMode(BootstrapMode::User),
                    ),
                    (
                        "System",
                        66.0,
                        state.bootstrap_mode == BootstrapMode::System,
                        HitAction::SetBootstrapMode(BootstrapMode::System),
                    ),
                    (
                        "Both",
                        54.0,
                        state.bootstrap_mode == BootstrapMode::Both,
                        HitAction::SetBootstrapMode(BootstrapMode::Both),
                    ),
                ],
            );
            push_left(
                &mut buttons,
                &mut x,
                "Preview",
                84.0,
                false,
                false,
                Some(FluentIcon::Eye),
                false,
                HitAction::PreviewBootstrap {
                    op: BootstrapOperation::Install,
                },
            );

            let install_action = ConfirmAction::InstallBootstrap {
                mode: state.bootstrap_mode,
            };
            let uninstall_action = ConfirmAction::UninstallBootstrap {
                mode: state.bootstrap_mode,
            };
            let start_action = ConfirmAction::StartBootstrap {
                mode: state.bootstrap_mode,
            };
            let stop_action = ConfirmAction::StopBootstrap {
                mode: state.bootstrap_mode,
            };
            let install_confirm = state.pending_confirm == Some(install_action);
            let uninstall_confirm = state.pending_confirm == Some(uninstall_action);
            let start_confirm = state.pending_confirm == Some(start_action);
            let stop_confirm = state.pending_confirm == Some(stop_action);

            let mut rx = right_edge;
            let stop_w = if stop_confirm { 104.0 } else { 62.0 };
            if rx - stop_w >= x + 6.0 {
                rx -= stop_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, stop_w, TOOLBAR_HEIGHT),
                    label: if stop_confirm {
                        String::from("Confirm Stop")
                    } else {
                        String::from("Stop")
                    },
                    active: stop_confirm,
                    danger: true,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(stop_action),
                });
                rx -= gap;
            }
            let start_w = if start_confirm { 108.0 } else { 64.0 };
            if rx - start_w >= x + 6.0 {
                rx -= start_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, start_w, TOOLBAR_HEIGHT),
                    label: if start_confirm {
                        String::from("Confirm Start")
                    } else {
                        String::from("Start")
                    },
                    active: true,
                    danger: false,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(start_action),
                });
                rx -= gap;
            }
            let un_w = if uninstall_confirm { 118.0 } else { 84.0 };
            if rx - un_w >= x + 6.0 {
                rx -= un_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, un_w, TOOLBAR_HEIGHT),
                    label: if uninstall_confirm {
                        String::from("Confirm Remove")
                    } else {
                        String::from("Uninstall")
                    },
                    active: uninstall_confirm,
                    danger: true,
                    icon: None,
                    is_toggle: false,
                    segment_group: None,
                    action: HitAction::RequestConfirm(uninstall_action),
                });
                rx -= gap;
            }
            let in_w = if install_confirm { 116.0 } else { 72.0 };
            if rx - in_w >= x + 6.0 {
                rx -= in_w;
                buttons.push(ToolbarButton {
                    rect: Rect::new(rx, y, in_w, TOOLBAR_HEIGHT),
                    label: if install_confirm {
                        String::from("Confirm Install")
                    } else {
                        String::from("Install")
                    },
                    active: install_confirm,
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
                true,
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

            // 右侧保留 Agent/Service 状态控制与优雅重载/重启联动入口
            let mut rx = right_edge;
            if state.service_online() {
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownService);
                let w = if confirm { 130.0 } else { 122.0 };
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Svc")
                        } else {
                            String::from("Stop Service")
                        },
                        active: confirm,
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
                let confirm = state.pending_confirm == Some(ConfirmAction::ShutdownAgent);
                let stop_w = if confirm { 128.0 } else { 116.0 };
                if rx - stop_w >= x + 8.0 {
                    rx -= stop_w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, stop_w, TOOLBAR_HEIGHT),
                        label: if confirm {
                            String::from("Confirm Stop")
                        } else {
                            String::from("Stop Agent")
                        },
                        active: confirm,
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
                let w = 114.0;
                if rx - w >= x + 8.0 {
                    rx -= w;
                    buttons.push(ToolbarButton {
                        rect: Rect::new(rx, y, w, TOOLBAR_HEIGHT),
                        label: String::from("Start Agent"),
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

/// 在命中热区表中执行从顶层到底层的点命中检测（后压入的按钮优先于底层整行）。
pub fn hit_test(targets: &[HitTarget], x: f32, y: f32) -> Option<HitAction> {
    targets.iter().rev().find_map(|target| {
        if point_in_rect(Vec2::new(x, y), target.rect) {
            Some(target.action.clone())
        } else {
            None
        }
    })
}

fn point_in_rect(point: Vec2, rect: Rect) -> bool {
    point.x >= rect.origin.x
        && point.x <= rect.origin.x + rect.size.x
        && point.y >= rect.origin.y
        && point.y <= rect.origin.y + rect.size.y
}

fn control_state_for(
    rect: Rect,
    cursor_pos: Option<Vec2>,
    selected: bool,
    disabled: bool,
) -> ControlState {
    let phase = if disabled {
        PointerPhase::Idle
    } else if cursor_pos.is_some_and(|p| point_in_rect(p, rect)) {
        PointerPhase::Hovered
    } else {
        PointerPhase::Idle
    };
    ControlState {
        phase,
        focused: false,
        focus_visible: false,
        disabled,
        selected,
    }
}

/// 基于同源 [`ContentRegionLayout`] 计算右侧内容区交互热区（不含由 [`NavigationShell`] 托管的侧栏热区）。
#[must_use]
pub fn compute_content_hit_targets(
    state: &UiState,
    content_layout: &ContentRegionLayout,
) -> Vec<HitTarget> {
    let mut targets = Vec::with_capacity(28);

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

    for btn in compute_page_toolbar_buttons(state, content_layout.page_body_rect) {
        targets.push(HitTarget {
            rect: btn.rect,
            action: btn.action,
        });
    }

    if state.page == NavPage::Tasks {
        let list_rect = page_content_below_toolbar(content_layout.page_body_rect);
        for (idx, task) in state.visible_tasks().iter().enumerate() {
            let row_y = list_rect.origin.y + (idx as f32) * (TASK_ROW_HEIGHT + ROW_GAP);
            let row_rect = Rect::new(
                list_rect.origin.x,
                row_y,
                list_rect.size.x.max(240.0),
                TASK_ROW_HEIGHT,
            );
            if row_rect.origin.y + row_rect.size.y > list_rect.origin.y + list_rect.size.y {
                break;
            }
            targets.push(HitTarget {
                rect: row_rect,
                action: HitAction::SelectTask(task.name.clone()),
            });
            if state.controls_enabled() {
                let btn_y = row_rect.origin.y + (row_rect.size.y - ButtonSize::Sm.height()) * 0.5;
                let show_elevated =
                    task.privilege == PrivilegeLevel::Elevated && state.service_online();
                if show_elevated {
                    let elev_rect = Rect::new(
                        row_rect.origin.x + row_rect.size.x - 278.0,
                        btn_y,
                        92.0,
                        ButtonSize::Sm.height(),
                    );
                    targets.push(HitTarget {
                        rect: elev_rect,
                        action: HitAction::LaunchElevated(task.name.clone()),
                    });
                }
                let restart_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 178.0,
                    btn_y,
                    82.0,
                    ButtonSize::Sm.height(),
                );
                targets.push(HitTarget {
                    rect: restart_rect,
                    action: HitAction::RestartTask {
                        name: task.name.clone(),
                        scope: task.scope,
                    },
                });
                let stop_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 88.0,
                    btn_y,
                    72.0,
                    ButtonSize::Sm.height(),
                );
                targets.push(HitTarget {
                    rect: stop_rect,
                    action: HitAction::StopTask {
                        name: task.name.clone(),
                        scope: task.scope,
                    },
                });
            }
        }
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

/// 带指针悬停坐标的完整桌面内容区绘制入口，驱动所有标准组件默认的 Win11 悬停态表现。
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

/// 完整桌面内容区绘制入口（支持将 [`PengjEnvSettingsView`] 状态同步至 [`NavPage::Settings`] 路由）。
#[expect(
    clippy::too_many_arguments,
    reason = "desktop scene renderer forwards navigation shell, settings view, and canvas context"
)]
pub fn draw_with_navigation_and_settings(
    state: &UiState,
    shell: &mut NavigationShell,
    _settings_view: Option<&mut PengjEnvSettingsView>,
    _settings_path: Option<&Path>,
    content: Rect,
    backdrop_active: bool,
    cursor_pos: Option<Vec2>,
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

    // 页头下方使用标准 DividerDesc（1px 分隔线）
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
        let reload_btn = ButtonDesc::label("Reload")
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Md)
            .shell_icon(FluentIcon::Refresh);
        canvas.emit_widget(
            NODE_RELOAD,
            &reload_btn,
            reload_rect,
            control_state_for(reload_rect, cursor_pos, false, false),
            &SpinnerState::default(),
        );
    }

    draw_shell_update_badge(state, &nav_layout, cursor_pos, canvas);

    if let Some(banner_rect) = content_layout.offline_banner_rect {
        let alert = AlertDesc::new(banner_rect, Severity::Warning, OFFLINE_BANNER_TEXT);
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

    if let (Some(fb_rect), Some(feedback)) = (content_layout.feedback_banner_rect, &state.feedback)
    {
        let (severity, msg) = match feedback {
            FeedbackBanner::Info(m) => (Severity::Info, m.as_str()),
            FeedbackBanner::Error(m) => (Severity::Error, m.as_str()),
        };
        let alert = AlertDesc::new(fb_rect, severity, msg);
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

    if state.page == NavPage::Settings {
        // 设置中心内容由 PengjEnvApplication::view 通过声明式 ViewBuilder::settings_system 渲染。
    } else {
        draw_toolbar_buttons(
            &compute_page_toolbar_buttons(state, body_rect),
            cursor_pos,
            canvas,
        );
        let list_rect = page_content_below_toolbar(body_rect);

        match state.page {
            NavPage::Tasks => draw_tasks_page(state, list_rect, cursor_pos, canvas),
            NavPage::Logs => draw_logs_page(state, list_rect, canvas),
            NavPage::Env => draw_env_page(state, list_rect, canvas),
            NavPage::Shims => draw_shims_page(state, list_rect, canvas),
            NavPage::Config => draw_config_page(state, list_rect, canvas),
            NavPage::Bootstrap => draw_bootstrap_page(state, list_rect, canvas),
            NavPage::System => draw_system_page(state, list_rect, canvas),
            NavPage::Settings => {}
        }
    }

    canvas.pop_clip();
    compute_content_hit_targets(state, &content_layout)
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
            let group = &buttons[start..idx];
            draw_segmented_group(group_id, group, cursor_pos, canvas);
            continue;
        }

        let btn = &buttons[idx];
        let node_id = NODE_TOOLBAR_BASE + idx as u64;
        let control = control_state_for(btn.rect, cursor_pos, btn.active, false);
        if btn.is_toggle {
            let toggle = ToggleButtonDesc::new(btn.rect, &btn.label, btn.active);
            let toggle_state = ToggleButtonState::new(btn.active);
            canvas.emit_widget(node_id, &toggle, btn.rect, control, &toggle_state);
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
            canvas.emit_widget(node_id, &desc, btn.rect, control, &SpinnerState::default());
        }
        idx += 1;
    }
}

fn draw_segmented_group(
    group_id: u8,
    group: &[ToolbarButton],
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    let Some(first) = group.first() else {
        return;
    };
    let Some(last) = group.last() else {
        return;
    };
    let total_w = (last.rect.origin.x + last.rect.size.x) - first.rect.origin.x;
    let frame_rect = Rect::new(
        first.rect.origin.x,
        first.rect.origin.y,
        total_w,
        first.rect.size.y,
    );
    let labels: Vec<&str> = group.iter().map(|b| b.label.as_str()).collect();
    let widths: Vec<f32> = group.iter().map(|b| b.rect.size.x).collect();
    let selected = group.iter().position(|b| b.active).unwrap_or(0);

    let mut desc = SegmentedDesc::new(frame_rect, &labels).with_selected(selected);
    desc.item_widths = Some(widths);

    let control = control_state_for(frame_rect, cursor_pos, false, false);
    let mut seg_state = SegmentedState::new(selected);
    seg_state.hovered_slot = cursor_pos.and_then(|pos| desc.slot_index_at(pos));
    canvas.emit_widget(
        NODE_SEGMENT_BASE + u64::from(group_id),
        &desc,
        frame_rect,
        control,
        &seg_state,
    );
}

fn draw_tasks_page(
    state: &UiState,
    body_rect: Rect,
    cursor_pos: Option<Vec2>,
    canvas: &mut UiCanvas<'_>,
) {
    let visible = state.visible_tasks();
    if visible.is_empty() {
        let empty_rect = Rect::new(
            body_rect.origin.x,
            body_rect.origin.y,
            body_rect.size.x.max(200.0),
            BANNER_HEIGHT,
        );
        let alert = AlertDesc::new(
            empty_rect,
            Severity::Info,
            "No managed tasks match current filters",
        );
        canvas.emit_widget(
            NODE_TASK_CARD_BASE,
            &alert,
            empty_rect,
            ControlState::default(),
            &Default::default(),
        );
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

        let is_selected = state.selected_task.as_deref() == Some(task.name.as_str());
        let icon = match (task.kind, task.privilege) {
            (_, PrivilegeLevel::Elevated) => FluentIcon::Shield,
            (TaskKind::GuiApp, _) => FluentIcon::Window,
            (TaskKind::Daemon, _) => FluentIcon::Cpu,
            (TaskKind::OneshotScript, _) => FluentIcon::Rocket,
        };
        let pid_str = task
            .pid
            .map_or_else(|| String::from("-"), |p| p.to_string());
        let description = format!(
            "{:?} · {:?} · {:?} · PID {} · Restarts {} · {}",
            task.kind, task.scope, task.privilege, pid_str, task.restart_count, task.source_label
        );

        let show_elevated = state.controls_enabled()
            && task.privilege == PrivilegeLevel::Elevated
            && state.service_online();
        let right_reserved = if show_elevated {
            290.0
        } else if state.controls_enabled() {
            190.0
        } else {
            16.0
        };
        let badge_w = 80.0;
        let card = SettingsCardDesc::new(row_rect, &task.name)
            .with_description(description)
            .with_icon(icon)
            .with_trailing_width(right_reserved + badge_w + 12.0)
            .click_enabled(true)
            .action_icon_visible(false);
        canvas.emit_widget(
            NODE_TASK_CARD_BASE + idx as u64,
            &card,
            row_rect,
            control_state_for(row_rect, cursor_pos, is_selected, false),
            &SettingsCardState::default(),
        );

        let (badge_label, badge_variant) = match task.state {
            TaskState::Running => ("Running", BadgeVariant::Success),
            TaskState::AlreadyRunning => ("Active", BadgeVariant::Success),
            TaskState::Succeeded => ("Done", BadgeVariant::Success),
            TaskState::Backoff => ("Backoff", BadgeVariant::Warning),
            TaskState::CircuitOpen => ("Circuit", BadgeVariant::Error),
            TaskState::Failed => ("Failed", BadgeVariant::Error),
            TaskState::Pending => ("Pending", BadgeVariant::Neutral),
            TaskState::Stopped => ("Stopped", BadgeVariant::Neutral),
        };

        let badge_h = 22.0;
        let badge_x = row_rect.origin.x + row_rect.size.x - right_reserved - badge_w;
        if badge_x > row_rect.origin.x + 180.0 {
            let badge_rect = Rect::new(
                badge_x,
                row_rect.origin.y + (row_rect.size.y - badge_h) * 0.5,
                badge_w,
                badge_h,
            );
            let badge = BadgeDesc::new(badge_rect, badge_label)
                .variant(badge_variant)
                .with_dot();
            canvas.emit_widget(
                NODE_TASK_BADGE_BASE + idx as u64,
                &badge,
                badge_rect,
                ControlState::default(),
                &(),
            );
        }

        if state.controls_enabled() {
            let btn_h = ButtonSize::Sm.height();
            let btn_y = row_rect.origin.y + (row_rect.size.y - btn_h) * 0.5;
            let action_base = NODE_TASK_ACTION_BASE + (idx as u64) * 3;

            if show_elevated {
                let elev_rect = Rect::new(
                    row_rect.origin.x + row_rect.size.x - 278.0,
                    btn_y,
                    92.0,
                    btn_h,
                );
                let elev_btn = ButtonDesc::label("Elevated")
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Sm)
                    .shell_icon(FluentIcon::Shield);
                canvas.emit_widget(
                    action_base,
                    &elev_btn,
                    elev_rect,
                    control_state_for(elev_rect, cursor_pos, false, false),
                    &SpinnerState::default(),
                );
            }

            let restart_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 178.0,
                btn_y,
                82.0,
                btn_h,
            );
            let restart_btn = ButtonDesc::label("Restart")
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Sm);
            canvas.emit_widget(
                action_base + 1,
                &restart_btn,
                restart_rect,
                control_state_for(restart_rect, cursor_pos, false, false),
                &SpinnerState::default(),
            );

            let stop_rect = Rect::new(
                row_rect.origin.x + row_rect.size.x - 88.0,
                btn_y,
                72.0,
                btn_h,
            );
            let stop_btn = ButtonDesc::label("Stop")
                .variant(ButtonVariant::Danger)
                .size(ButtonSize::Sm);
            canvas.emit_widget(
                action_base + 2,
                &stop_btn,
                stop_rect,
                control_state_for(stop_rect, cursor_pos, false, false),
                &SpinnerState::default(),
            );
        }
    }
}

fn draw_logs_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let lines = state.filtered_logs();
    let selected = state.selected_task.as_deref().unwrap_or("<none>");

    let header_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(160.0),
        COMPACT_ROW_HEIGHT,
    );
    let header_card = SettingsCardDesc::new(header_rect, format!("Logs for {selected}"))
        .with_icon(FluentIcon::Terminal)
        .with_action_label(format!("{} / limit {}", lines.len(), state.log_limit));
    canvas.emit_widget(
        NODE_LOG_HEADER,
        &header_card,
        header_rect,
        ControlState::default(),
        &SettingsCardState::default(),
    );

    let term_y = header_rect.origin.y + header_rect.size.y + ROW_GAP;
    let term_h = (body_rect.origin.y + body_rect.size.y - term_y).max(80.0);
    let term_rect = Rect::new(
        body_rect.origin.x,
        term_y,
        body_rect.size.x.max(160.0),
        term_h,
    );

    let filter = if state.logs_errors_only {
        ConsoleFilter {
            min_level: LogLevel::Warn,
            ..ConsoleFilter::show_all()
        }
    } else {
        ConsoleFilter::show_all()
    };
    let terminal = TerminalViewDesc::new(term_rect)
        .with_buffer(Arc::clone(&state.log_buffer))
        .with_filter(filter)
        .with_search_query(state.log_query.clone())
        .with_placeholder("(no log lines available for selected task)");
    canvas.emit_widget(
        NODE_LOG_TERMINAL,
        &terminal,
        term_rect,
        ControlState::default(),
        &state.log_terminal_state,
    );
}

struct InfoCardRow {
    title: String,
    description: String,
    action_label: String,
    icon: FluentIcon,
    warning: bool,
}

impl InfoCardRow {
    fn card(
        title: impl Into<String>,
        description: impl Into<String>,
        action_label: impl Into<String>,
        icon: FluentIcon,
    ) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            action_label: action_label.into(),
            icon,
            warning: false,
        }
    }

    fn warning(title: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            action_label: String::new(),
            icon: FluentIcon::Warning,
            warning: true,
        }
    }
}

fn draw_config_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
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

    draw_info_cards(&rows, body_rect, canvas);
}

fn draw_bootstrap_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mode_label = match state.bootstrap_mode {
        BootstrapMode::User => "User (scheduled task / user unit)",
        BootstrapMode::System => "System (Windows Service / system unit)",
        BootstrapMode::Both => "Both (User + System)",
    };
    let mut rows: Vec<InfoCardRow> = vec![InfoCardRow::card(
        format!("Selected Mode: {}", state.bootstrap_mode.as_str()),
        format!("{mode_label} · Install registers only; click Start to run"),
        state.bootstrap_mode.as_str(),
        FluentIcon::Package,
    )];

    if let Some(st) = &state.bootstrap_status {
        let user_state = match (st.user.installed, st.user.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        let sys_state = match (st.system.installed, st.system.running) {
            (true, true) => "Installed · Running",
            (true, false) => "Installed · Stopped",
            (false, _) => "Not Installed",
        };
        rows.push(InfoCardRow::card(
            format!("User Mode ({})", st.user.unit_name),
            user_state,
            if st.user.running {
                "Running"
            } else {
                "Stopped"
            },
            FluentIcon::User,
        ));
        rows.push(InfoCardRow::card(
            format!("System Mode ({})", st.system.unit_name),
            sys_state,
            if st.system.running {
                "Running"
            } else {
                "Stopped"
            },
            FluentIcon::Shield,
        ));
    }

    if let Some(preview) = &state.bootstrap_preview {
        for (idx, line) in preview.lines.iter().enumerate() {
            rows.push(InfoCardRow::card(
                format!("Preview #{}", idx + 1),
                line,
                if preview.dry_run {
                    "Dry-Run"
                } else {
                    "Applied"
                },
                FluentIcon::FileText,
            ));
        }
    } else if state.bootstrap_steps.is_empty() {
        rows.push(InfoCardRow::card(
            "Bootstrap Actions",
            "Click Preview to inspect actions, Install to register, and Start to launch.",
            "",
            FluentIcon::Info,
        ));
    } else {
        for (i, step) in state.bootstrap_steps.iter().enumerate() {
            rows.push(InfoCardRow::card(
                format!("Step #{}: {}", i + 1, step.name),
                &step.detail,
                "",
                FluentIcon::Rocket,
            ));
        }
    }

    draw_info_cards(&rows, body_rect, canvas);
}

fn draw_system_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let doc = &state.doctor;
    let desc_h = DESCRIPTION_ROW_HEIGHT * 4.0;
    let desc_rect = Rect::new(
        body_rect.origin.x,
        body_rect.origin.y,
        body_rect.size.x.max(240.0),
        desc_h.min(body_rect.size.y),
    );
    let summary =
        DescriptionsDesc::new(desc_rect, format!("System Diagnostics (v{})", doc.version))
            .columns(2)
            .item("Platform", format!("{} ({})", doc.platform, doc.backend))
            .item(
                "Capabilities",
                format!(
                    "agent={} · service={} · broker={}",
                    doc.supports_user_agent,
                    doc.supports_system_service,
                    doc.supports_elevated_broker
                ),
            )
            .item("Agent IPC", &doc.agent_endpoint)
            .item("Agent Status", format!("{:?}", state.agent_connection))
            .item("Service IPC", &doc.service_endpoint)
            .item("Service Status", format!("{:?}", state.service_connection));
    canvas.emit_widget(
        NODE_INFO_ROW_BASE,
        &summary,
        desc_rect,
        ControlState::default(),
        &DescriptionsState::new(),
    );

    let rest_y = desc_rect.origin.y + desc_rect.size.y + ROW_GAP;
    let rest_h = (body_rect.origin.y + body_rect.size.y - rest_y).max(0.0);
    if rest_h <= 0.0 {
        return;
    }
    let rest_rect = Rect::new(body_rect.origin.x, rest_y, body_rect.size.x, rest_h);

    let mut rows: Vec<InfoCardRow> = vec![InfoCardRow::card(
        "Unified Updater & Settings",
        format!(
            "Version: v{} · Channel: {:?} · Auto-check: {} · Apply on exit: {}",
            doc.version,
            state.settings.builtin().updates.channel,
            state.settings.builtin().updates.auto_check,
            state.settings.builtin().updates.apply_on_exit
        ),
        "Settings -> Updates",
        FluentIcon::Download,
    )];
    if let Some(update) = &state.update_status {
        if update.update_available {
            rows.push(InfoCardRow::warning(
                format!("Update Available: {} -> {}", update.current, update.latest),
                &update.release_url,
            ));
        } else {
            rows.push(InfoCardRow::card(
                "Up to Date",
                format!("Current {} (latest {})", update.current, update.latest),
                "Latest",
                FluentIcon::Check,
            ));
        }
    }
    if let Some(preview) = &state.update_preview {
        rows.push(InfoCardRow::card(
            "Update Result",
            preview,
            "",
            FluentIcon::Download,
        ));
    }

    draw_info_cards(&rows, rest_rect, canvas);
}

fn draw_env_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<InfoCardRow> = Vec::new();
    match &state.env_preview {
        Some(preview) => {
            rows.push(InfoCardRow::card(
                format!("Environment Plan ({:?})", preview.scope),
                &preview.summary,
                format!("{} changes", preview.change_count),
                FluentIcon::EnvVars,
            ));
            if preview.lines.is_empty() {
                rows.push(InfoCardRow::card(
                    "In Sync",
                    "Environment variables and PATH are already in sync.",
                    "0 diff",
                    FluentIcon::Check,
                ));
            } else {
                for (idx, line) in preview.lines.iter().enumerate() {
                    rows.push(InfoCardRow::card(
                        format!("Change #{}", idx + 1),
                        line,
                        if preview.dry_run { "Plan" } else { "Synced" },
                        FluentIcon::Sync,
                    ));
                }
            }
            for warn in &preview.warnings {
                rows.push(InfoCardRow::warning("Environment Warning", warn));
            }
        }
        None => {
            rows.push(InfoCardRow::card(
                format!("Scope: {:?}", state.env_scope),
                "Click Preview Plan to inspect [env] changes or Sync Env to apply.",
                "",
                FluentIcon::EnvVars,
            ));
        }
    }
    draw_info_cards(&rows, body_rect, canvas);
}

fn draw_shims_page(state: &UiState, body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut rows: Vec<InfoCardRow> = Vec::new();
    match &state.shims_preview {
        Some(preview) => {
            rows.push(InfoCardRow::card(
                "App Shims Summary",
                &preview.summary,
                format!("{} items", preview.item_count),
                FluentIcon::AllApps,
            ));
            if preview.lines.is_empty() {
                rows.push(InfoCardRow::card(
                    "No Portable Apps Discovered",
                    "Declare `[shims] roots = [...]` in config.toml to enable PE-aware scanning.",
                    "",
                    FluentIcon::Folder,
                ));
            } else {
                for (idx, line) in preview.lines.iter().enumerate() {
                    rows.push(InfoCardRow::card(
                        format!("Shim #{}", idx + 1),
                        line,
                        if preview.dry_run { "Preview" } else { "Synced" },
                        FluentIcon::Rocket,
                    ));
                }
            }
            for warn in &preview.warnings {
                rows.push(InfoCardRow::warning("Shim Warning", warn));
            }
        }
        None => {
            rows.push(InfoCardRow::card(
                "PE-Aware App Shims",
                "Click Scan Apps for PE-aware discovery scores or Preview Sync for incremental diff.",
                "",
                FluentIcon::AllApps,
            ));
        }
    }
    draw_info_cards(&rows, body_rect, canvas);
}

fn draw_info_cards(rows: &[InfoCardRow], body_rect: Rect, canvas: &mut UiCanvas<'_>) {
    let mut y = body_rect.origin.y;
    let bottom = body_rect.origin.y + body_rect.size.y;
    let width = body_rect.size.x.max(160.0);

    for (idx, row) in rows.iter().enumerate() {
        let row_h = if row.warning {
            if row.description.is_empty() {
                BANNER_HEIGHT
            } else {
                64.0
            }
        } else {
            INFO_ROW_HEIGHT
        };
        if y + row_h > bottom {
            break;
        }
        let row_rect = Rect::new(body_rect.origin.x, y, width, row_h);
        let node_id = NODE_INFO_ROW_BASE + idx as u64;

        if row.warning {
            let mut alert = AlertDesc::new(row_rect, Severity::Warning, &row.title);
            if !row.description.is_empty() {
                alert = alert.with_message(&row.description);
            }
            canvas.emit_widget(
                node_id,
                &alert,
                row_rect,
                ControlState::default(),
                &Default::default(),
            );
        } else {
            let card = SettingsCardDesc::new(row_rect, &row.title)
                .with_description(&row.description)
                .with_icon(row.icon)
                .with_action_label(&row.action_label);
            canvas.emit_widget(
                node_id,
                &card,
                row_rect,
                ControlState::default(),
                &SettingsCardState::default(),
            );
        }

        y += row_h + ROW_GAP;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HitAction, NAV_ID_BOOTSTRAP, NAV_ID_THEME, PengjEnvSettingsView, SETTINGS_MODULE_PENGJ_ENV,
        ViewBuilder, build_navigation_shell, build_settings_canvas_view, build_settings_registry,
        compute_content_layout, draw_content, draw_with_navigation_and_cursor, nav_page_to_id,
        theme_footer_icon, theme_footer_label,
    };
    use crate::client::{
        AggregatedStatus, ConfigOverview, DoctorSummary, EnvSyncPreviewView, PlanItemView,
        ScopeConnectionState, ShimsPreviewView, TaskViewItem,
    };
    use crate::layout::DEFAULT_VIEWPORT;
    use crate::state::{NavPage, UiAction, UiState, reduce};
    use pengj_env_core::env_sync::EnvScope;
    use pengj_env_core::supervisor::TaskState;
    use pengj_env_core::{PrivilegeLevel, RuntimeScope, TaskKind};
    use unbound_ui::canvas::UiCanvas;
    use unbound_ui::icons::{FluentIcon, IconAtlas};
    use unbound_ui::math::Vec2;
    use unbound_ui::navigation::{NAVIGATION_VIEW_SETTINGS_ID, NavigationViewEvent};
    use unbound_ui::settings::{
        BuiltinSettingsModule, STANDARD_GENERAL_MODULE_ID, SettingsModuleId,
    };
    use unbound_ui::text::TextSystem;
    use unbound_ui::theme::ThemePreference;

    fn sample_state(offline: bool) -> UiState {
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
                tasks: vec![TaskViewItem {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::Elevated,
                    state: TaskState::Running,
                    pid: Some(4321),
                    restart_count: 0,
                    consecutive_failures: 0,
                    source_label: String::from("config.toml"),
                }],
                config_overview: ConfigOverview::default(),
                bootstrap_steps: Vec::new(),
                bootstrap_status: None,
                plan_items: vec![PlanItemView {
                    name: String::from("example-daemon"),
                    kind: TaskKind::Daemon,
                    scope: RuntimeScope::User,
                    privilege: PrivilegeLevel::Elevated,
                    fingerprint: String::from("abcd1234"),
                }],
                doctor: DoctorSummary {
                    version: String::from("0.5.1"),
                    platform: String::from("Linux"),
                    backend: String::from("linux"),
                    supports_system_service: true,
                    supports_user_agent: true,
                    supports_elevated_broker: true,
                    config_dir: String::from("/etc/pengj-env"),
                    state_dir: String::from("/var/pengj-env"),
                    agent_endpoint: String::from("unix:///tmp/agent.sock"),
                    service_endpoint: String::from("unix:///tmp/service.sock"),
                },
                repo_status: crate::client::RepoStatusView::default(),
            })),
        );
        reduce(
            &mut state,
            UiAction::ApplyLogs {
                task: String::from("example-daemon"),
                lines: vec![
                    String::from("[100][stdout] daemon online"),
                    String::from("[101][stderr] error transient retry"),
                ],
            },
        );
        state.env_preview = Some(EnvSyncPreviewView {
            scope: EnvScope::All,
            dry_run: true,
            summary: String::from("Env plan: 1 change(s)"),
            change_count: 1,
            lines: vec![String::from("[ADD][user] DEMO = /tmp/demo")],
            warnings: Vec::new(),
        });
        state.shims_preview = Some(ShimsPreviewView {
            dry_run: true,
            summary: String::from("Shims preview: +1"),
            item_count: 1,
            lines: vec![String::from("[CREATE] DemoApp")],
            warnings: Vec::new(),
        });
        state
    }

    #[test]
    fn navigation_shell_renders_all_eight_pages_with_standard_widgets() {
        let mut text = TextSystem::new();
        for backdrop in [false, true] {
            for offline in [false, true] {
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
                    let mut state = sample_state(offline);
                    state.page = page;
                    let mut shell = build_navigation_shell(&state);
                    let mut icons = IconAtlas::new();
                    let mut canvas = UiCanvas::new(&mut text, &mut icons, 1.0);
                    let targets = draw_with_navigation_and_cursor(
                        &state,
                        &mut shell,
                        DEFAULT_VIEWPORT,
                        backdrop,
                        Some(Vec2::new(360.0, 120.0)),
                        &mut canvas,
                    );
                    assert_eq!(shell.selected_id(), Some(nav_page_to_id(page)));
                    let content_layout = compute_content_layout(&state, shell.layout());
                    if page == NavPage::Settings {
                        assert!(
                            content_layout.header_rect.is_none(),
                            "Settings page hides outer header to avoid duplicate Settings title"
                        );
                        assert!(
                            content_layout.reload_rect.is_none(),
                            "Settings page hides outer Reload button for full-bleed host contract"
                        );
                        assert_eq!(
                            content_layout.page_body_rect,
                            shell.layout().content_rect,
                            "Settings page occupies full-bleed content_rect"
                        );
                        assert!(
                            shell.layout().pane_rect.size.x < 100.0,
                            "Outer NavigationShell collapses to compact icon rail on Settings page"
                        );
                    } else {
                        let header = content_layout.header_rect.expect("header rect");
                        if let Some(banner) = content_layout.offline_banner_rect {
                            assert!(banner.origin.y >= header.origin.y + header.size.y);
                        }
                        assert!(
                            content_layout.page_body_rect.origin.y
                                >= header.origin.y + header.size.y
                        );
                    }
                    if page == NavPage::Tasks {
                        if offline {
                            assert!(targets.iter().any(|t| t.action == HitAction::StartAgent));
                        } else {
                            assert!(targets.iter().any(|t| t.action == HitAction::ReloadAll));
                            assert!(
                                targets
                                    .iter()
                                    .any(|t| matches!(t.action, HitAction::LaunchElevated(_)))
                            );
                        }
                    }
                }
            }
        }
        assert!(
            !text.take_updates().is_empty(),
            "drawing pages must rasterize real text glyphs into atlas updates"
        );
    }

    #[test]
    fn navigation_shell_routes_sidebar_clicks_pane_toggle_and_content_controls() {
        let state = sample_state(false);
        let mut shell = build_navigation_shell(&state);
        let layout = shell.sync_bounds(DEFAULT_VIEWPORT).clone();

        // 点击汉堡折叠按钮应可正常收起并再次展开
        let toggle = layout.pane_toggle_rect.expect("pane toggle rect");
        let toggle_events = shell.on_click(DEFAULT_VIEWPORT, toggle.center());
        assert!(
            toggle_events
                .iter()
                .any(|e| matches!(e, NavigationViewEvent::PaneClosing))
        );
        assert!(!shell.is_pane_open());
        shell.snap_animations();
        let reopen = shell.layout().pane_toggle_rect.expect("compact toggle");
        let _ = shell.on_click(DEFAULT_VIEWPORT, reopen.center());
        shell.snap_animations();
        assert!(shell.is_pane_open());

        // 点击 Bootstrap 导航项
        let boot_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_BOOTSTRAP))
            .expect("Bootstrap row")
            .rect;
        let events = shell.on_click(DEFAULT_VIEWPORT, boot_row.center());
        assert!(events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAV_ID_BOOTSTRAP),
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_BOOTSTRAP));

        // 点击底部主题切换项：仅触发 ItemInvoked，不抢占导航选中态
        let theme_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAV_ID_THEME))
            .expect("Theme footer row")
            .rect;
        let theme_events = shell.on_click(DEFAULT_VIEWPORT, theme_row.center());
        assert!(theme_events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::ItemInvoked {
                item_id: NAV_ID_THEME,
                ..
            }
        )));
        assert_eq!(shell.selected_id(), Some(NAV_ID_BOOTSTRAP));
    }

    #[test]
    fn offline_mode_omits_online_control_hit_targets() {
        let state = sample_state(true);
        let targets = draw_content(
            &state,
            DEFAULT_VIEWPORT,
            &mut UiCanvas::new(&mut TextSystem::new(), &mut IconAtlas::new(), 1.0),
        );

        assert!(
            !targets.iter().any(|t| matches!(
                t.action,
                HitAction::ReloadAll | HitAction::RestartTask { .. } | HitAction::StopTask { .. }
            )),
            "offline fallback must not expose Reload/Restart/Stop hit targets"
        );
        assert!(targets.iter().any(|t| t.action == HitAction::StartAgent));
    }

    #[test]
    fn settings_registry_and_sidebar_entry_expose_all_modules_and_three_state_theme() {
        let registry = build_settings_registry();
        let general_id = SettingsModuleId::Custom(String::from(STANDARD_GENERAL_MODULE_ID));
        assert!(
            registry.find_module(&general_id).is_some(),
            "missing standard desktop composite general module"
        );
        for builtin in [
            BuiltinSettingsModule::Appearance,
            BuiltinSettingsModule::Background,
            BuiltinSettingsModule::Display,
            BuiltinSettingsModule::Language,
            BuiltinSettingsModule::Network,
            BuiltinSettingsModule::PromptsAndBehavior,
            BuiltinSettingsModule::Updates,
        ] {
            assert!(
                registry.has_builtin_module(builtin),
                "missing builtin settings capability {builtin:?}"
            );
        }
        assert!(
            registry
                .find_module(&SettingsModuleId::Custom(String::from(
                    SETTINGS_MODULE_PENGJ_ENV
                )))
                .is_some()
        );

        assert_eq!(theme_footer_label(ThemePreference::Light), "Theme: Light");
        assert_eq!(theme_footer_icon(ThemePreference::Light), FluentIcon::Sun);
        assert_eq!(theme_footer_label(ThemePreference::Dark), "Theme: Dark");
        assert_eq!(theme_footer_icon(ThemePreference::Dark), FluentIcon::Moon);
        assert_eq!(theme_footer_label(ThemePreference::System), "Theme: System");
        assert_eq!(
            theme_footer_icon(ThemePreference::System),
            FluentIcon::Desktop
        );

        // 点击侧栏内置 Settings 入口应选中 NAVIGATION_VIEW_SETTINGS_ID
        let mut state = sample_state(false);
        let mut shell = build_navigation_shell(&state);
        let _ = shell.sync_bounds(DEFAULT_VIEWPORT);
        let settings_row = shell
            .layout()
            .rows
            .iter()
            .find(|r| r.item_id() == Some(NAVIGATION_VIEW_SETTINGS_ID))
            .expect("built-in Settings row must be visible")
            .rect;
        let events = shell.on_click(DEFAULT_VIEWPORT, settings_row.center());
        assert!(events.iter().any(|e| matches!(
            e,
            NavigationViewEvent::SelectionChanged {
                selected_item_id: Some(NAVIGATION_VIEW_SETTINGS_ID),
                is_settings_selected: true,
            }
        )));

        // 在 Settings 页通过声明式 ViewBuilder::settings_system 渲染（含自定义 pengj-env 模块）
        state.page = NavPage::Settings;
        let mut settings_view =
            build_settings_canvas_view(crate::state::clone_settings_store(&state.settings));
        settings_view.view_state.active_module =
            SettingsModuleId::Custom(String::from(SETTINGS_MODULE_PENGJ_ENV));

        struct SettingsRenderTestApp {
            state: UiState,
            settings_view: PengjEnvSettingsView,
        }
        impl unbound_app::Application for SettingsRenderTestApp {
            type State = ();
            fn init(&mut self, _ctx: &mut unbound_app::AppContext) -> Self::State {}
            fn reduce(
                &mut self,
                _state: &mut Self::State,
                _event: unbound_app::AppEvent,
                _ctx: &mut unbound_app::AppContext,
            ) -> unbound_app::EventOutcome {
                unbound_app::EventOutcome::default()
            }
            fn view(&mut self, _state: &Self::State, view: &mut ViewBuilder<'_>) {
                self.settings_view
                    .render_declarative(view, DEFAULT_VIEWPORT, &self.state, None);
            }
        }
        let mut harness = unbound_app::KeyboardA11yHarness::new(
            SettingsRenderTestApp {
                state,
                settings_view,
            },
            DEFAULT_VIEWPORT.size.x as u32,
            DEFAULT_VIEWPORT.size.y as u32,
        );
        let _ = harness.settle_frame();
        assert!(!harness.runtime().scene().primitives.is_empty());
    }
}
