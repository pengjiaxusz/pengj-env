use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use pengj_env_core::bootstrap::CommandExecutor;
use pengj_env_core::update_finalize::{
    UpdateFinalizeOptions, UpdateFinalizeReport, finalize_zero_downtime_update,
};

use unbound_ui::settings::{Locale, SettingsEvent, SettingsStore, SettingsViewState};
use unbound_ui::updater::{
    AppUpdaterConfig, AppUpdaterRuntime, BridgeEventOutcome, BridgeHostAction,
    ExternalUpdaterLaunchPlan, UpdateBannerSnapshot, UpdateSettingsBridge,
    UpdateStatusBadgeSnapshot, UpdaterBackend, UpdaterResult,
};
use unbound_ui::widgets::{
    UpdateBannerAction, UpdateBannerLabels, UpdateBannerState, UpdateStatusBadgeState,
};

pub const PENGJ_ENV_RELEASE_REPO: &str = "pengjiaxusz/pengj-env";
pub const PENGJ_ENV_APP_NAME: &str = "pengj-env";
#[cfg(windows)]
pub const PENGJ_ENV_EXTERNAL_UPDATER_BIN: &str = "pengj-env.exe";
#[cfg(not(windows))]
pub const PENGJ_ENV_EXTERNAL_UPDATER_BIN: &str = "pengj-env";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BannerActionOutcome {
    None,
    Dismissed,
    OpenUpdatesSettings,
    RuntimeActionDispatched,
    RequestAppExit(ExternalUpdaterLaunchPlan),
}

#[derive(Debug, Clone)]
pub struct PengjEnvUpdater {
    bridge: UpdateSettingsBridge,
    banner_dismissed_signature: Option<String>,
    startup_auto_check_enabled: bool,
    exit_handoff_dispatched: Arc<AtomicBool>,
}

impl PengjEnvUpdater {
    #[must_use]
    pub fn default_config() -> AppUpdaterConfig {
        AppUpdaterConfig::new(
            PENGJ_ENV_RELEASE_REPO,
            PENGJ_ENV_APP_NAME,
            env!("CARGO_PKG_VERSION"),
            PENGJ_ENV_EXTERNAL_UPDATER_BIN,
        )
    }

    #[must_use]
    pub fn new_default() -> Self {
        let config = Self::default_config();
        let bridge = UpdateSettingsBridge::from_config(config).unwrap_or_else(|_| {
            let fallback = AppUpdaterConfig::new(
                PENGJ_ENV_RELEASE_REPO,
                PENGJ_ENV_APP_NAME,
                env!("CARGO_PKG_VERSION"),
                PENGJ_ENV_EXTERNAL_UPDATER_BIN,
            )
            .with_lifecycle_flags(false, false, true);
            UpdateSettingsBridge::from_config(fallback)
                .expect("fallback AppUpdaterConfig should initialize")
        });
        Self {
            bridge,
            banner_dismissed_signature: None,
            startup_auto_check_enabled: false,
            exit_handoff_dispatched: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_backend(
        config: AppUpdaterConfig,
        backend: Arc<dyn UpdaterBackend>,
    ) -> UpdaterResult<Self> {
        let auto_check = config.auto_check;
        let runtime = Arc::new(AppUpdaterRuntime::with_backend(config, backend)?);
        Ok(Self {
            bridge: UpdateSettingsBridge::new(runtime),
            banner_dismissed_signature: None,
            startup_auto_check_enabled: auto_check,
            exit_handoff_dispatched: Arc::new(AtomicBool::new(false)),
        })
    }

    #[must_use]
    pub const fn with_startup_auto_check(mut self, enabled: bool) -> Self {
        self.startup_auto_check_enabled = enabled;
        self
    }

    #[must_use]
    pub fn bridge(&self) -> &UpdateSettingsBridge {
        &self.bridge
    }

    #[must_use]
    pub fn runtime(&self) -> &Arc<AppUpdaterRuntime> {
        self.bridge.runtime()
    }

    pub fn on_startup(&self, view_state: &mut SettingsViewState) -> bool {
        self.bridge.sync(view_state);
        if self.startup_auto_check_enabled {
            let started = self.bridge.maybe_trigger_startup_auto_check();
            self.bridge.sync(view_state);
            started
        } else {
            false
        }
    }

    pub fn sync_to_settings(&mut self, view_state: &mut SettingsViewState) -> bool {
        let prev_updates = view_state.updates_runtime.clone();
        let prev_network_status = view_state.network_draft.connectivity_status.clone();
        let prev_probing = view_state.network_draft.probing_all;
        let prev_detected_proxy = view_state.network_draft.proxy.detected_system_proxy.clone();
        let prev_probe_statuses: Vec<_> = view_state
            .network_draft
            .mirror_rules
            .iter()
            .map(|r| (r.id.clone(), r.probe_status.clone()))
            .collect();

        self.bridge.sync(view_state);

        let current_sig = banner_signature(&self.bridge.banner_snapshot());
        if current_sig.is_none() {
            self.banner_dismissed_signature = None;
        }

        let next_probe_statuses: Vec<_> = view_state
            .network_draft
            .mirror_rules
            .iter()
            .map(|r| (r.id.clone(), r.probe_status.clone()))
            .collect();

        view_state.updates_runtime != prev_updates
            || view_state.network_draft.connectivity_status != prev_network_status
            || view_state.network_draft.probing_all != prev_probing
            || view_state.network_draft.proxy.detected_system_proxy != prev_detected_proxy
            || next_probe_statuses != prev_probe_statuses
    }

    pub fn handle_settings_event(
        &mut self,
        event: &SettingsEvent,
        store: &mut SettingsStore,
        view_state: &mut SettingsViewState,
    ) -> BridgeEventOutcome {
        let outcome = self.bridge.handle_event(event, store, view_state);
        if matches!(
            outcome,
            BridgeEventOutcome::HostAction(BridgeHostAction::RequestAppExitAfterHandoff(_))
        ) {
            self.exit_handoff_dispatched.store(true, Ordering::Release);
        }
        if matches!(
            event,
            SettingsEvent::UpdateCheckRequested
                | SettingsEvent::UpdateDownloadRequested
                | SettingsEvent::UpdateResumeRequested
                | SettingsEvent::UpdateInstallLocalPackageRequested { .. }
        ) {
            self.banner_dismissed_signature = None;
        }
        outcome
    }

    pub fn trigger_check_for_updates(
        &mut self,
        store: &mut SettingsStore,
        view_state: &mut SettingsViewState,
    ) -> BridgeEventOutcome {
        self.handle_settings_event(&SettingsEvent::UpdateCheckRequested, store, view_state)
    }

    #[must_use]
    pub fn active_banner_state(&self) -> Option<UpdateBannerState> {
        let snapshot = self.bridge.banner_snapshot();
        let sig = banner_signature(&snapshot)?;
        if self.banner_dismissed_signature.as_deref() == Some(sig.as_str()) {
            return None;
        }
        banner_snapshot_to_widget_state(&snapshot)
    }

    #[must_use]
    pub fn is_banner_managed_readonly(&self) -> bool {
        matches!(
            self.bridge.banner_snapshot(),
            UpdateBannerSnapshot::Available {
                managed_readonly: true,
                ..
            }
        )
    }

    #[must_use]
    pub fn active_badge_state(&self, anim_phase: f32) -> UpdateStatusBadgeState {
        badge_snapshot_to_widget_state(&self.bridge.badge_snapshot(), anim_phase)
    }

    pub fn handle_banner_action(
        &mut self,
        action: UpdateBannerAction,
        store: &mut SettingsStore,
        view_state: &mut SettingsViewState,
    ) -> BannerActionOutcome {
        let snapshot = self.bridge.banner_snapshot();
        match action {
            UpdateBannerAction::Dismiss | UpdateBannerAction::Secondary => {
                self.banner_dismissed_signature = banner_signature(&snapshot);
                BannerActionOutcome::Dismissed
            }
            UpdateBannerAction::Primary => match snapshot {
                UpdateBannerSnapshot::Hidden => BannerActionOutcome::None,
                UpdateBannerSnapshot::Available {
                    managed_readonly: true,
                    ..
                } => BannerActionOutcome::OpenUpdatesSettings,
                UpdateBannerSnapshot::Available {
                    managed_readonly: false,
                    ..
                } => {
                    let _ = self.handle_settings_event(
                        &SettingsEvent::UpdateDownloadRequested,
                        store,
                        view_state,
                    );
                    BannerActionOutcome::RuntimeActionDispatched
                }
                UpdateBannerSnapshot::Downloading { .. } => {
                    let _ = self.handle_settings_event(
                        &SettingsEvent::UpdateCancelRequested,
                        store,
                        view_state,
                    );
                    BannerActionOutcome::RuntimeActionDispatched
                }
                UpdateBannerSnapshot::ReadyToRestart { .. } => {
                    match self.handle_settings_event(
                        &SettingsEvent::UpdateRestartNowRequested,
                        store,
                        view_state,
                    ) {
                        BridgeEventOutcome::HostAction(
                            BridgeHostAction::RequestAppExitAfterHandoff(plan),
                        ) => BannerActionOutcome::RequestAppExit(plan),
                        _ => BannerActionOutcome::RuntimeActionDispatched,
                    }
                }
                UpdateBannerSnapshot::Failed { can_resume, .. } => {
                    let evt = if can_resume {
                        SettingsEvent::UpdateResumeRequested
                    } else {
                        SettingsEvent::UpdateCheckRequested
                    };
                    let _ = self.handle_settings_event(&evt, store, view_state);
                    BannerActionOutcome::RuntimeActionDispatched
                }
            },
        }
    }

    pub fn on_exit(&self) -> UpdaterResult<Option<ExternalUpdaterLaunchPlan>> {
        if self.exit_handoff_dispatched.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        self.bridge.on_exit()
    }
}

#[must_use]
pub fn banner_snapshot_to_widget_state(
    snapshot: &UpdateBannerSnapshot,
) -> Option<UpdateBannerState> {
    match snapshot {
        UpdateBannerSnapshot::Hidden => None,
        UpdateBannerSnapshot::Available {
            target_version,
            download_bytes,
            full_package_bytes,
            is_incremental,
            managed_readonly,
        } => {
            let summary = if *managed_readonly {
                Some(String::from("Managed install — download manually"))
            } else if *download_bytes > 0 && *is_incremental && *full_package_bytes > 0 {
                Some(format!(
                    "Delta {} (full {})",
                    format_compact_bytes(*download_bytes),
                    format_compact_bytes(*full_package_bytes)
                ))
            } else if *download_bytes > 0 {
                Some(format_compact_bytes(*download_bytes))
            } else {
                None
            };
            Some(UpdateBannerState::Available {
                version: format_version_tag(target_version),
                summary,
            })
        }
        UpdateBannerSnapshot::Downloading {
            target_version,
            progress_percent,
            paused,
            stage_detail,
        } => {
            let detail = if *paused {
                Some(String::from("Paused"))
            } else if !stage_detail.trim().is_empty() {
                Some(stage_detail.clone())
            } else {
                progress_percent.map(|pct| format!("{pct}%"))
            };
            Some(UpdateBannerState::Downloading {
                version: format_version_tag(target_version),
                progress: progress_percent.map(|pct| f32::from(pct.min(100)) / 100.0),
                detail,
            })
        }
        UpdateBannerSnapshot::ReadyToRestart {
            target_version,
            requires_elevation,
        } => {
            let version = if *requires_elevation {
                format!("{} (Admin)", format_version_tag(target_version))
            } else {
                format_version_tag(target_version)
            };
            Some(UpdateBannerState::ReadyToRestart { version })
        }
        UpdateBannerSnapshot::Failed { summary, .. } => Some(UpdateBannerState::Failed {
            reason: summary.clone(),
        }),
    }
}

#[must_use]
pub fn badge_snapshot_to_widget_state(
    snapshot: &UpdateStatusBadgeSnapshot,
    anim_phase: f32,
) -> UpdateStatusBadgeState {
    match snapshot {
        UpdateStatusBadgeSnapshot::None => UpdateStatusBadgeState::Hidden,
        UpdateStatusBadgeSnapshot::AvailableDot { .. } => UpdateStatusBadgeState::AvailableDot,
        UpdateStatusBadgeSnapshot::Progress {
            progress_percent, ..
        } => UpdateStatusBadgeState::Downloading {
            progress: progress_percent.map(|pct| f32::from(pct.min(100)) / 100.0),
            phase: anim_phase.rem_euclid(1.0),
        },
        UpdateStatusBadgeSnapshot::ReadyToRestart { .. } => UpdateStatusBadgeState::ReadyToRestart,
        UpdateStatusBadgeSnapshot::Error => UpdateStatusBadgeState::Failed,
    }
}

#[must_use]
pub fn localized_banner_labels(locale: Locale, managed_readonly: bool) -> UpdateBannerLabels {
    let s = crate::i18n::PengjEnvStrings::for_locale(locale);
    UpdateBannerLabels {
        available_prefix: s.banner_available_prefix.to_owned(),
        downloading_prefix: s.banner_downloading_prefix.to_owned(),
        ready_prefix: s.banner_ready_prefix.to_owned(),
        failed_prefix: s.banner_failed_prefix.to_owned(),
        action_update: if managed_readonly {
            s.banner_action_view_details.to_owned()
        } else {
            s.banner_action_update.to_owned()
        },
        action_cancel: s.banner_action_cancel.to_owned(),
        action_restart: s.banner_action_restart.to_owned(),
        action_retry: s.banner_action_retry.to_owned(),
        action_later: s.banner_action_later.to_owned(),
        action_dismiss: s.banner_action_dismiss.to_owned(),
    }
}

#[must_use]
pub fn unified_update_status_summary(
    version: &str,
    channel: &str,
    auto_check: bool,
    apply_on_exit: bool,
    managed_readonly: bool,
    managed_hint: &str,
) -> String {
    let base =
        format!("v{version} · {channel} · auto-check={auto_check} · apply-on-exit={apply_on_exit}");
    if managed_readonly {
        format!("{base} · {managed_hint}")
    } else {
        base
    }
}

pub fn open_external_url(url: &str) {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(trimmed).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    }
}

#[must_use]
pub fn build_self_finalize_args(
    install_dir: Option<&Path>,
    agent_endpoint: Option<&str>,
    restart: bool,
) -> Vec<String> {
    let mut args = vec![String::from("self"), String::from("finalize")];
    if let Some(dir) = install_dir {
        args.push(String::from("--install-dir"));
        args.push(dir.display().to_string());
    }
    if let Some(endpoint) = agent_endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(String::from("--ipc"));
        args.push(endpoint.to_owned());
    }
    if !restart {
        args.push(String::from("--no-restart"));
    }
    args
}

#[must_use]
pub fn finalize_update_for_current_host(
    install_dir: PathBuf,
    restart: bool,
    agent_endpoint: Option<String>,
    executor: &dyn CommandExecutor,
) -> UpdateFinalizeReport {
    let options = UpdateFinalizeOptions::for_current_host(install_dir, restart, agent_endpoint);
    finalize_zero_downtime_update(&options, executor)
}

fn banner_signature(snapshot: &UpdateBannerSnapshot) -> Option<String> {
    match snapshot {
        UpdateBannerSnapshot::Hidden => None,
        UpdateBannerSnapshot::Available {
            target_version,
            managed_readonly,
            ..
        } => Some(format!("avail:{target_version}:{managed_readonly}")),
        UpdateBannerSnapshot::Downloading { target_version, .. } => {
            Some(format!("dl:{target_version}"))
        }
        UpdateBannerSnapshot::ReadyToRestart { target_version, .. } => {
            Some(format!("ready:{target_version}"))
        }
        UpdateBannerSnapshot::Failed { summary, .. } => Some(format!("fail:{summary}")),
    }
}

fn format_version_tag(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with('v') || trimmed.starts_with('V') {
        trimmed.to_owned()
    } else {
        format!("v{trimmed}")
    }
}

fn format_compact_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.0} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod ed25519_manifest_tests {
    use super::*;
    use unbound_ui::updater::{Ed25519ManifestVerifier, RFC8032_ALL_ZERO_SEED_PUBLIC_KEY};
    use unbound_updater_core::UpdateManifest;

    fn bytes_to_hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    #[test]
    fn pengj_env_ed25519_four_scenarios_e2e() {
        let default_cfg = PengjEnvUpdater::default_config();
        if option_env!("UNBOUND_RELEASE_ED25519_PUBLIC_KEY_HEX").is_none() {
            assert!(default_cfg.signature_verifier.is_none());
        }
        assert!(Ed25519ManifestVerifier::from_public_key_hex(None).is_none());
        assert!(Ed25519ManifestVerifier::from_public_key_hex(Some("  ")).is_none());

        let zero_pub_hex = bytes_to_hex(&RFC8032_ALL_ZERO_SEED_PUBLIC_KEY);
        assert!(Ed25519ManifestVerifier::from_public_key_hex(Some(&zero_pub_hex)).is_none());
        let zero_cfg = default_cfg
            .clone()
            .with_ed25519_public_key_hex(Some(&zero_pub_hex));
        assert!(zero_cfg.signature_verifier.is_none());

        const TEST_PUB_HEX: &str =
            "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
        const TEST_SIG_HEX: &str = "d7f766b174dc4c43a1912360f0f6ec21d3baf97099f1c3613394b53fde093ff87372a3ed048fc2e36ff4855afad198a3be3245795e859c7bbe210cd442c08306";
        let valid_cfg = default_cfg.with_ed25519_public_key_hex(Some(TEST_PUB_HEX));
        let verifier = valid_cfg
            .signature_verifier
            .as_ref()
            .expect("valid Ed25519 public key must register built-in verifier");

        let manifest_json = format!(
            r#"{{"schema_version":1,"version":"9.9.9","channel":"stable","platform":"windows-x64","published_at":"2026-12-13T00:00:00Z","files":[],"deltas":[],"full_package":{{"url":"https://example.invalid/pengj-env-9.9.9-windows-x64.zip","sha256":"{}","size":1024}}}}"#,
            "a".repeat(64)
        );
        let mut manifest = UpdateManifest::from_json(&manifest_json).expect("parse test manifest");
        let canonical = manifest.canonical_signing_bytes();
        manifest.signature_ed25519_hex = Some(TEST_SIG_HEX.to_owned());
        assert!(verifier.verify(&canonical, TEST_SIG_HEX).is_ok());

        let mut tampered = manifest.clone();
        tampered.version = "9.9.10-tampered".to_owned();
        let tampered_canonical = tampered.canonical_signing_bytes();
        let err = verifier
            .verify(&tampered_canonical, TEST_SIG_HEX)
            .expect_err("tampered manifest must be rejected with signature error");
        assert!(
            err.to_string().to_ascii_lowercase().contains("signature"),
            "expected signature error, got: {err}"
        );
    }

    #[test]
    fn self_finalize_args_and_handoff_respect_zero_downtime_options() {
        let args = build_self_finalize_args(
            Some(Path::new("/opt/pengj-env/bin")),
            Some("unix:///tmp/agent.sock"),
            true,
        );
        assert_eq!(
            args,
            vec![
                "self",
                "finalize",
                "--install-dir",
                "/opt/pengj-env/bin",
                "--ipc",
                "unix:///tmp/agent.sock",
            ]
        );

        let no_restart = build_self_finalize_args(None, Some("   "), false);
        assert_eq!(no_restart, vec!["self", "finalize", "--no-restart"]);
    }
}
