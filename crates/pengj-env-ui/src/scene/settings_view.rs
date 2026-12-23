//! 声明式模块化设置中心视图宿主（基于 `unbound-ui` `ViewBuilder::settings_system`）。

use std::path::Path;

use unbound_abi::{Dim, Edges, RawNodeDesc};
use unbound_app::{ViewBuilder, mix_key};
use unbound_math::Color;
use unbound_theme::{ThemeKind, typography};
use unbound_ui::icons::FluentIcon;
use unbound_ui::math::Rect;
use unbound_ui::settings::{
    Locale, STANDARD_GENERAL_MODULE_ID, SettingsIconSlot, SettingsItemMeta,
    SettingsModuleDescriptor, SettingsModuleId, SettingsPage, SettingsRegistry,
    SettingsRenderHooks, SettingsStore, SettingsViewBuilderExt, SettingsViewConfig,
    SettingsViewState, StandardDesktopCapabilities, store_effective_theme_kind,
};
use unbound_ui::theme::ThemePreference;

use crate::scene::{
    SETTINGS_CUSTOM_CARD_KEY_BASE, SETTINGS_MODULE_PENGJ_ENV, SETTINGS_VIEW_HOST_KEY,
    SETTINGS_VIEW_ROOT_KEY,
};
use crate::state::{UiState, set_store_theme_preference, store_theme_preference};

/// 构建 `pengj-env` 模块化设置注册表（基于标准桌面设置预设 + `pengj-env` 环境概览自定义模块）。
#[must_use]
pub fn build_settings_registry() -> SettingsRegistry {
    let mut registry =
        SettingsRegistry::with_standard_desktop_preset(&StandardDesktopCapabilities::default());
    let module_id = SettingsModuleId::Custom(String::from(SETTINGS_MODULE_PENGJ_ENV));
    let mut desc = SettingsModuleDescriptor::new(
        module_id.clone(),
        crate::i18n::localized_text(|s| s.settings_module_title),
        crate::i18n::localized_text(|s| s.settings_module_desc),
        FluentIcon::EnvVars,
    );
    desc.items = vec![
        SettingsItemMeta::new(
            "pengj_env.config_dir",
            module_id.clone(),
            crate::i18n::localized_text(|s| s.settings_config_dir_title),
            crate::i18n::localized_text(|s| s.settings_config_dir_desc),
        )
        .with_keywords(crate::i18n::localized_keywords(
            &["pengj-env", "toml"],
            &[|s| s.kw_config, |s| s.kw_directory],
        )),
        SettingsItemMeta::new(
            "pengj_env.state_dir",
            module_id.clone(),
            crate::i18n::localized_text(|s| s.settings_state_dir_title),
            crate::i18n::localized_text(|s| s.settings_state_dir_desc),
        )
        .with_keywords(crate::i18n::localized_keywords(
            &["runtime"],
            &[|s| s.kw_state, |s| s.kw_logs],
        )),
        SettingsItemMeta::new(
            "pengj_env.ipc",
            module_id,
            crate::i18n::localized_text(|s| s.settings_ipc_title),
            crate::i18n::localized_text(|s| s.settings_ipc_desc),
        )
        .with_keywords(crate::i18n::localized_keywords(
            &["ipc", "agent", "service"],
            &[|s| s.kw_connection, |s| s.kw_service],
        )),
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

        // 使用绝对定位精确锚定在外层收折导航轨右侧区域，避免 padding/percent 布局穿透至 x=0..48px。
        let offset_left = body_rect.origin.x.max(0.0);
        let offset_top = body_rect.origin.y.max(0.0);
        let host_w = body_rect.size.x.max(0.0);
        let host_h = body_rect.size.y.max(0.0);
        let host_desc = RawNodeDesc::container()
            .row()
            .absolute()
            .inset(Edges::ltrb(offset_left, offset_top, 0.0, 0.0))
            .width(Dim::px(host_w))
            .height(Dim::px(host_h));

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
        let s = crate::i18n::PengjEnvStrings::for_locale(self.locale);
        let settings_file = self.settings_path.map_or_else(
            || String::from(s.settings_file_default),
            |p| p.display().to_string(),
        );
        let not_loaded = s.value_not_loaded;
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
            String::from(s.value_default)
        } else {
            self.ui_state.config_overview.active_profiles.join(", ")
        };
        let status_detail = s.fmt_control_plane_status_detail(
            format!("{:?}", self.ui_state.agent_connection),
            format!("{:?}", self.ui_state.service_connection),
            &profiles,
        );

        page.section(
            SETTINGS_CUSTOM_CARD_KEY_BASE,
            s.section_environment_control_plane,
            |sec| {
                sec.card(
                    mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 1),
                    SettingsIconSlot::fluent(FluentIcon::FileText),
                    s.card_ui_settings_file,
                    settings_file,
                    |ui, k| {
                        ui.text_muted(
                            k.wrapping_add(1),
                            s.badge_auto_save,
                            typography::font_size::CAPTION,
                        );
                    },
                );
                sec.card(
                    mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 2),
                    SettingsIconSlot::fluent(FluentIcon::Folder),
                    s.card_config_dir,
                    config_dir,
                    |ui, k| {
                        ui.text_muted(
                            k.wrapping_add(1),
                            s.badge_read_only,
                            typography::font_size::CAPTION,
                        );
                    },
                );
                sec.card(
                    mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 3),
                    SettingsIconSlot::fluent(FluentIcon::Drive),
                    s.card_state_dir,
                    state_dir,
                    |_, _| {},
                );
                sec.card(
                    mix_key(SETTINGS_CUSTOM_CARD_KEY_BASE, 4),
                    SettingsIconSlot::fluent(FluentIcon::EnvVars),
                    s.card_control_plane_status,
                    status_detail,
                    |ui, k| {
                        let status = if self.ui_state.offline_fallback {
                            s.status_offline
                        } else {
                            s.status_online
                        };
                        ui.text_muted(k.wrapping_add(1), status, typography::font_size::CAPTION);
                    },
                );
            },
        );
    }
}

/// 使用初始 [`SettingsStore`] 构建开箱即用的 [`PengjEnvSettingsView`]。
#[must_use]
pub fn build_settings_canvas_view(settings: SettingsStore) -> PengjEnvSettingsView {
    PengjEnvSettingsView::new(settings, build_settings_registry())
}
