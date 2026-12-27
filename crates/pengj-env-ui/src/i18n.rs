use unbound_i18n::Locale;
use unbound_ui::settings::LocalizedText;

include!(concat!(env!("OUT_DIR"), "/i18n_generated.rs"));

#[must_use]
pub fn localized_text(select: fn(&PengjEnvStrings) -> &'static str) -> LocalizedText {
    let en = PengjEnvStrings::for_locale(Locale::EnUs);
    let mut text = LocalizedText::new(select(&en));
    for locale in Locale::ALL {
        if locale != Locale::EnUs {
            let strings = PengjEnvStrings::for_locale(locale);
            text = text.with_translation(locale.bcp47_tag(), select(&strings));
        }
    }
    text
}

#[must_use]
pub fn localized_keywords(
    base: &[&str],
    selectors: &[fn(&PengjEnvStrings) -> &'static str],
) -> Vec<String> {
    let mut keywords = Vec::new();
    for item in base {
        let owned = (*item).to_owned();
        if !keywords.contains(&owned) {
            keywords.push(owned);
        }
    }
    for locale in Locale::ALL {
        let strings = PengjEnvStrings::for_locale(locale);
        for select in selectors {
            let owned = select(&strings).to_owned();
            if !keywords.contains(&owned) {
                keywords.push(owned);
            }
        }
    }
    keywords
}

#[cfg(test)]
mod tests {
    use super::{PengjEnvStrings, localized_text};
    use crate::updater::localized_banner_labels;
    use unbound_i18n::Locale;

    #[test]
    fn all_seven_locales_strings_are_populated_and_isolated() {
        type CatalogField = (&'static str, fn(&PengjEnvStrings) -> &'static str);
        let fields: [CatalogField; 37] = [
            ("settings_module_title", |s| s.settings_module_title),
            ("settings_module_desc", |s| s.settings_module_desc),
            ("settings_config_dir_title", |s| s.settings_config_dir_title),
            ("settings_config_dir_desc", |s| s.settings_config_dir_desc),
            ("settings_state_dir_title", |s| s.settings_state_dir_title),
            ("settings_state_dir_desc", |s| s.settings_state_dir_desc),
            ("settings_ipc_title", |s| s.settings_ipc_title),
            ("settings_ipc_desc", |s| s.settings_ipc_desc),
            ("kw_config", |s| s.kw_config),
            ("kw_directory", |s| s.kw_directory),
            ("kw_state", |s| s.kw_state),
            ("kw_logs", |s| s.kw_logs),
            ("kw_connection", |s| s.kw_connection),
            ("kw_service", |s| s.kw_service),
            ("settings_file_default", |s| s.settings_file_default),
            ("value_not_loaded", |s| s.value_not_loaded),
            ("value_default", |s| s.value_default),
            ("section_environment_control_plane", |s| {
                s.section_environment_control_plane
            }),
            ("card_ui_settings_file", |s| s.card_ui_settings_file),
            ("badge_auto_save", |s| s.badge_auto_save),
            ("card_config_dir", |s| s.card_config_dir),
            ("badge_read_only", |s| s.badge_read_only),
            ("card_state_dir", |s| s.card_state_dir),
            ("card_control_plane_status", |s| s.card_control_plane_status),
            ("status_offline", |s| s.status_offline),
            ("status_online", |s| s.status_online),
            ("banner_available_prefix", |s| s.banner_available_prefix),
            ("banner_downloading_prefix", |s| s.banner_downloading_prefix),
            ("banner_ready_prefix", |s| s.banner_ready_prefix),
            ("banner_failed_prefix", |s| s.banner_failed_prefix),
            ("banner_action_update", |s| s.banner_action_update),
            ("banner_action_view_details", |s| {
                s.banner_action_view_details
            }),
            ("banner_action_cancel", |s| s.banner_action_cancel),
            ("banner_action_restart", |s| s.banner_action_restart),
            ("banner_action_retry", |s| s.banner_action_retry),
            ("banner_action_later", |s| s.banner_action_later),
            ("banner_action_dismiss", |s| s.banner_action_dismiss),
        ];

        let shared_sc_tc_keys = ["banner_action_cancel", "banner_action_update"];
        let shared_en_de_keys = ["status_offline", "status_online"];
        let shared_en_fr_keys = ["kw_service"];

        let en = PengjEnvStrings::for_locale(Locale::EnUs);
        let zh_cn = PengjEnvStrings::for_locale(Locale::ZhCn);
        let zh_tw = PengjEnvStrings::for_locale(Locale::ZhTw);

        for (key, getter) in fields {
            for locale in Locale::ALL {
                let s = PengjEnvStrings::for_locale(locale);
                assert!(
                    !getter(&s).trim().is_empty(),
                    "empty `{key}` for {locale:?}"
                );
            }
            if !shared_sc_tc_keys.contains(&key) {
                assert_ne!(
                    getter(&zh_tw),
                    getter(&zh_cn),
                    "zh-TW `{key}` must be script-isolated from zh-CN"
                );
            }
            for locale in [Locale::JaJp, Locale::KoKr, Locale::DeDe, Locale::FrFr] {
                if (locale == Locale::DeDe && shared_en_de_keys.contains(&key))
                    || (locale == Locale::FrFr && shared_en_fr_keys.contains(&key))
                {
                    continue;
                }
                let s = PengjEnvStrings::for_locale(locale);
                assert_ne!(
                    getter(&s),
                    getter(&en),
                    "{locale:?} `{key}` must not fall back to en-US"
                );
            }
        }

        let detail_en = en.fmt_control_plane_status_detail("Connected", "Offline", "dev");
        let detail_cn = zh_cn.fmt_control_plane_status_detail("Connected", "Offline", "dev");
        let detail_tw = zh_tw.fmt_control_plane_status_detail("Connected", "Offline", "dev");
        assert_ne!(detail_tw, detail_cn);
        for locale in Locale::ALL {
            let formatted = PengjEnvStrings::for_locale(locale).fmt_control_plane_status_detail(
                "Connected",
                "Offline",
                "dev",
            );
            assert!(
                formatted.contains("Connected"),
                "missing agent in {locale:?}"
            );
            assert!(
                formatted.contains("Offline"),
                "missing service in {locale:?}"
            );
            assert!(formatted.contains("dev"), "missing profiles in {locale:?}");
            if matches!(
                locale,
                Locale::JaJp | Locale::KoKr | Locale::DeDe | Locale::FrFr
            ) {
                assert_ne!(
                    formatted, detail_en,
                    "{locale:?} status detail fell back to en-US"
                );
            }
        }

        let title = localized_text(|s| s.settings_module_title);
        for locale in Locale::ALL {
            let resolved = title.resolve(locale);
            assert_eq!(
                resolved,
                PengjEnvStrings::for_locale(locale).settings_module_title,
                "LocalizedText mismatch for {locale:?}"
            );
        }
    }

    #[test]
    fn banner_labels_cover_all_seven_locales() {
        let en = localized_banner_labels(Locale::EnUs, false);
        let en_ro = localized_banner_labels(Locale::EnUs, true);
        assert_ne!(en.action_update, en_ro.action_update);

        let zh_cn = localized_banner_labels(Locale::ZhCn, false);
        let zh_tw = localized_banner_labels(Locale::ZhTw, false);
        assert_ne!(zh_tw.available_prefix, zh_cn.available_prefix);
        assert_ne!(zh_tw.ready_prefix, zh_cn.ready_prefix);
        assert_ne!(zh_tw.failed_prefix, zh_cn.failed_prefix);
        assert_ne!(zh_tw.action_restart, zh_cn.action_restart);
        assert_ne!(zh_tw.action_dismiss, zh_cn.action_dismiss);

        for locale in Locale::ALL {
            let labels = localized_banner_labels(locale, false);
            assert!(!labels.available_prefix.is_empty());
            assert!(!labels.downloading_prefix.is_empty());
            assert!(!labels.ready_prefix.is_empty());
            assert!(!labels.failed_prefix.is_empty());
            assert!(!labels.action_update.is_empty());
            assert!(!labels.action_cancel.is_empty());
            assert!(!labels.action_restart.is_empty());
            assert!(!labels.action_retry.is_empty());
            assert!(!labels.action_later.is_empty());
            assert!(!labels.action_dismiss.is_empty());
            if locale != Locale::EnUs {
                assert_ne!(
                    labels.available_prefix, en.available_prefix,
                    "{locale:?} banner fell back to en-US"
                );
            }
        }
    }

    #[test]
    fn ui_refactor_keys_cover_all_seven_locales_and_format_alert_summary() {
        type CatalogField = (&'static str, fn(&PengjEnvStrings) -> &'static str);
        let fields: [CatalogField; 24] = [
            ("nav_group_monitor", |s| s.nav_group_monitor),
            ("nav_group_sync", |s| s.nav_group_sync),
            ("nav_group_system", |s| s.nav_group_system),
            ("nav_tasks", |s| s.nav_tasks),
            ("nav_logs", |s| s.nav_logs),
            ("nav_env", |s| s.nav_env),
            ("nav_shims", |s| s.nav_shims),
            ("nav_config", |s| s.nav_config),
            ("nav_bootstrap", |s| s.nav_bootstrap),
            ("nav_system", |s| s.nav_system),
            ("alert_offline_title", |s| s.alert_offline_title),
            ("alert_start_agent", |s| s.alert_start_agent),
            ("drawer_task_details", |s| s.drawer_task_details),
            ("drawer_exit_code", |s| s.drawer_exit_code),
            ("logs_search_placeholder", |s| s.logs_search_placeholder),
            ("env_import_yaml", |s| s.env_import_yaml),
            ("shims_tab_scan", |s| s.shims_tab_scan),
            ("shims_tab_diff", |s| s.shims_tab_diff),
            ("repo_bind", |s| s.repo_bind),
            ("repo_local_toml_risk", |s| s.repo_local_toml_risk),
            ("repo_credentials_rejected", |s| s.repo_credentials_rejected),
            ("bootstrap_section_danger", |s| s.bootstrap_section_danger),
            ("system_copy_diagnostics", |s| s.system_copy_diagnostics),
            ("confirm_dialog_danger_title", |s| {
                s.confirm_dialog_danger_title
            }),
        ];

        let zh_cn = PengjEnvStrings::for_locale(Locale::ZhCn);
        let zh_tw = PengjEnvStrings::for_locale(Locale::ZhTw);
        let en = PengjEnvStrings::for_locale(Locale::EnUs);

        for (key, getter) in fields {
            for locale in Locale::ALL {
                let s = PengjEnvStrings::for_locale(locale);
                assert!(
                    !getter(&s).trim().is_empty(),
                    "empty `{key}` for {locale:?}"
                );
            }
            assert_ne!(
                getter(&zh_tw),
                getter(&zh_cn),
                "zh-TW `{key}` must be script-isolated from zh-CN"
            );
        }

        let summary_en = en.fmt_alert_aggregated_summary("3");
        let summary_cn = zh_cn.fmt_alert_aggregated_summary("3");
        let summary_tw = zh_tw.fmt_alert_aggregated_summary("3");
        assert!(summary_en.contains('3'));
        assert!(summary_cn.contains('3'));
        assert!(summary_tw.contains('3'));
        assert_ne!(summary_cn, summary_tw);
        for locale in [Locale::JaJp, Locale::KoKr, Locale::DeDe, Locale::FrFr] {
            let formatted = PengjEnvStrings::for_locale(locale).fmt_alert_aggregated_summary("3");
            assert!(formatted.contains('3'));
            assert_ne!(
                formatted, summary_en,
                "{locale:?} alert summary fell back to en-US"
            );
        }
    }

    #[test]
    fn observability_keys_cover_all_seven_locales_and_format_cooldown() {
        type CatalogField = (&'static str, fn(&PengjEnvStrings) -> &'static str);
        let fields: [CatalogField; 12] = [
            ("health_disabled", |s| s.health_disabled),
            ("health_starting", |s| s.health_starting),
            ("health_healthy", |s| s.health_healthy),
            ("health_unhealthy", |s| s.health_unhealthy),
            ("badge_adopted", |s| s.badge_adopted),
            ("adoption_managed", |s| s.adoption_managed),
            ("cooldown_ready", |s| s.cooldown_ready),
            ("drawer_adoption_status", |s| s.drawer_adoption_status),
            ("drawer_health_status", |s| s.drawer_health_status),
            ("drawer_health_failures", |s| s.drawer_health_failures),
            ("drawer_failure_reason", |s| s.drawer_failure_reason),
            ("drawer_cooldown", |s| s.drawer_cooldown),
        ];

        let zh_cn = PengjEnvStrings::for_locale(Locale::ZhCn);
        let zh_tw = PengjEnvStrings::for_locale(Locale::ZhTw);
        let en = PengjEnvStrings::for_locale(Locale::EnUs);

        for (key, getter) in fields {
            for locale in Locale::ALL {
                let s = PengjEnvStrings::for_locale(locale);
                assert!(
                    !getter(&s).trim().is_empty(),
                    "empty `{key}` for {locale:?}"
                );
                if locale != Locale::EnUs {
                    assert_ne!(
                        getter(&s),
                        getter(&en),
                        "{locale:?} `{key}` must not fall back to en-US"
                    );
                }
            }
            assert_ne!(
                getter(&zh_tw),
                getter(&zh_cn),
                "zh-TW `{key}` must be script-isolated from zh-CN"
            );
        }

        let cd_en = en.fmt_cooldown_remaining("45s");
        let cd_cn = zh_cn.fmt_cooldown_remaining("45s");
        let cd_tw = zh_tw.fmt_cooldown_remaining("45s");
        assert!(cd_en.contains("45s"));
        assert!(cd_cn.contains("45s"));
        assert!(cd_tw.contains("45s"));
        assert_ne!(cd_cn, cd_tw);
        for locale in [Locale::JaJp, Locale::KoKr, Locale::DeDe, Locale::FrFr] {
            let formatted = PengjEnvStrings::for_locale(locale).fmt_cooldown_remaining("45s");
            assert!(formatted.contains("45s"));
            assert_ne!(
                formatted, cd_en,
                "{locale:?} cooldown label fell back to en-US"
            );
        }
    }
}
