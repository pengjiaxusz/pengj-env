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

#[derive(Debug)]
pub struct PengjEnvSettingsView {
    pub state: SettingsStore,
    pub view_state: SettingsViewState,
    pub registry: SettingsRegistry,
    pub system_dark: bool,
    pub system_accent: Option<Color>,
    pub system_transparency_enabled: bool,
}

impl PengjEnvSettingsView {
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

    #[must_use]
    pub fn effective_theme_kind(&self) -> ThemeKind {
        store_effective_theme_kind(&self.state, self.system_dark)
    }

    pub fn apply_system_dark(&mut self, system_dark: bool) {
        self.system_dark = system_dark;
    }

    pub fn apply_system_accent(&mut self, accent: Option<Color>) {
        self.system_accent = accent;
    }

    pub fn cycle_theme_three_state(&mut self) -> ThemePreference {
        let next = match store_theme_preference(&self.state) {
            ThemePreference::System => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::Dark,
            ThemePreference::Dark | ThemePreference::HighContrast => ThemePreference::System,
        };
        set_store_theme_preference(&mut self.state, next);
        next
    }

    pub fn handle_text_input(&mut self, ch: char) {
        if !ch.is_control() {
            self.view_state.search_query.push(ch);
        }
    }

    pub fn handle_backspace(&mut self) {
        self.view_state.search_query.pop();
    }

    pub fn handle_scroll(&mut self, _delta_y: f32) {}

    #[must_use]
    pub fn build_view_config(&self) -> SettingsViewConfig<'static> {
        let active_locale = Locale::from_tag(&self.state.builtin().language.locale);
        SettingsViewConfig::new(active_locale)
            .with_sidebar(true)
            .with_system_dark(self.system_dark)
            .with_system_accent(self.system_accent)
            .with_system_transparency(self.system_transparency_enabled)
    }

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

#[must_use]
pub fn build_settings_canvas_view(settings: SettingsStore) -> PengjEnvSettingsView {
    PengjEnvSettingsView::new(settings, build_settings_registry())
}
