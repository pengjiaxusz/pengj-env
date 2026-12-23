//! `pengj-env` 桌面客户端统一自更新集成层（接入 `unbound-updater`）。
//!
//! 本模块将 `unbound_ui::unbound_updater`（[`AppUpdaterRuntime`] + [`UpdateSettingsBridge`]）
//! 接入 `pengj-env-gui` 桌面宿主，负责：
//! - 构造面向公开仓库 `pengjiaxusz/pengj-env` Releases 的应用更新配置与运行时；
//! - 将设置页 `SettingsEvent::Network*` / `Update*` 事件转发给 [`UpdateSettingsBridge`]，
//!   并将后台线程进度、镜像测速、代理热重载与安装权限形态投影回 `SettingsViewState`；
//! - 将运行时的 [`UpdateBannerSnapshot`] / [`UpdateStatusBadgeSnapshot`] 投影为纯视图
//!   `UpdateBannerState` / `UpdateStatusBadgeState`，供主壳层顶部横幅与 Settings 页脚徽标绘制；
//! - 处理启动自动检查（`maybe_trigger_startup_auto_check`）与应用正常退出时的延迟交接（`on_exit`）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use unbound_ui::settings::{Locale, SettingsEvent, SettingsStore, SettingsViewState};
use unbound_ui::updater::{
    AppUpdaterConfig, AppUpdaterRuntime, BridgeEventOutcome, BridgeHostAction,
    ExternalUpdaterLaunchPlan, UpdateBannerSnapshot, UpdateSettingsBridge,
    UpdateStatusBadgeSnapshot, UpdaterBackend, UpdaterResult,
};
use unbound_ui::widgets::{
    UpdateBannerAction, UpdateBannerLabels, UpdateBannerState, UpdateStatusBadgeState,
};

/// `pengj-env` 公开 GitHub 发布仓库标识。
pub const PENGJ_ENV_RELEASE_REPO: &str = "pengjiaxusz/pengj-env";
/// `pengj-env` 应用标识名称。
pub const PENGJ_ENV_APP_NAME: &str = "pengj-env";
/// `pengj-env` 伴生更新执行体名称（保持双二进制架构，复用 `pengj-env` CLI）。
#[cfg(windows)]
pub const PENGJ_ENV_EXTERNAL_UPDATER_BIN: &str = "pengj-env.exe";
/// `pengj-env` 伴生更新执行体名称（保持双二进制架构，复用 `pengj-env` CLI）。
#[cfg(not(windows))]
pub const PENGJ_ENV_EXTERNAL_UPDATER_BIN: &str = "pengj-env";

/// 主壳层全局更新横幅点击动作的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BannerActionOutcome {
    /// 未触发可见变更。
    None,
    /// 横幅已被当前会话收起（隐藏直到出现新阶段或新版本）。
    Dismissed,
    /// 需要跳转到设置页的 `Updates` 模块查看详情或手动下载。
    OpenUpdatesSettings,
    /// 已启动下载、重试或取消操作，状态已更新。
    RuntimeActionDispatched,
    /// 已成功拉起更新交接计划，请求宿主立即优雅退出主进程。
    RequestAppExit(ExternalUpdaterLaunchPlan),
}

/// `pengj-env-gui` 主壳层持有的统一应用自更新控制器。
///
/// 封装 [`UpdateSettingsBridge`] 与当前会话横幅收起状态；测试可通过
/// [`PengjEnvUpdater::with_backend`] 注入确定性离线 [`UpdaterBackend`] 验证完整闭环。
#[derive(Debug, Clone)]
pub struct PengjEnvUpdater {
    bridge: UpdateSettingsBridge,
    banner_dismissed_signature: Option<String>,
    startup_auto_check_enabled: bool,
    exit_handoff_dispatched: Arc<AtomicBool>,
}

impl PengjEnvUpdater {
    /// 构造 `pengj-env` 生产环境的默认 [`AppUpdaterConfig`]。
    #[must_use]
    pub fn default_config() -> AppUpdaterConfig {
        AppUpdaterConfig::new(
            PENGJ_ENV_RELEASE_REPO,
            PENGJ_ENV_APP_NAME,
            env!("CARGO_PKG_VERSION"),
            PENGJ_ENV_EXTERNAL_UPDATER_BIN,
        )
    }

    /// 使用默认生产后端构造 `pengj-env` 实时更新控制器。
    ///
    /// 默认禁用无头单测下的真实外网自动检查；桌面窗口运行路径可通过
    /// [`Self::with_startup_auto_check`] 开启启动自动检查。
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

    /// 使用自定义配置与自定义后端构造更新控制器（供确定性集成测试使用）。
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

    /// 启用或禁用启动阶段自动检查触发（桌面窗口运行模式开启，无头单测默认关闭）。
    #[must_use]
    pub const fn with_startup_auto_check(mut self, enabled: bool) -> Self {
        self.startup_auto_check_enabled = enabled;
        self
    }

    /// 返回底层 [`UpdateSettingsBridge`] 引用。
    #[must_use]
    pub fn bridge(&self) -> &UpdateSettingsBridge {
        &self.bridge
    }

    /// 返回底层 [`AppUpdaterRuntime`] 引用。
    #[must_use]
    pub fn runtime(&self) -> &Arc<AppUpdaterRuntime> {
        self.bridge.runtime()
    }

    /// 在应用初始化阶段同步初始状态，并按开关幂等触发启动 `auto_check`。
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

    /// 将后台线程最新状态投影同步回 [`SettingsViewState`]；若阶段或网络探测有变化返回 `true`。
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

    /// 将设置页解码出的 [`SettingsEvent`] 路由至 [`UpdateSettingsBridge`]。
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
            // 外部更新器已通过立即重启交接拉起，标记跳过退出钩子中的延迟交接防重复拉起。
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

    /// 触发一次显式更新检查（清除当前会话的横幅收起状态并同步最新状态）。
    pub fn trigger_check_for_updates(
        &mut self,
        store: &mut SettingsStore,
        view_state: &mut SettingsViewState,
    ) -> BridgeEventOutcome {
        self.handle_settings_event(&SettingsEvent::UpdateCheckRequested, store, view_state)
    }

    /// 返回当前主壳层全局 `UpdateBanner` 的纯视图状态（若已收起或 `Hidden` 返回 `None`）。
    #[must_use]
    pub fn active_banner_state(&self) -> Option<UpdateBannerState> {
        let snapshot = self.bridge.banner_snapshot();
        let sig = banner_signature(&snapshot)?;
        if self.banner_dismissed_signature.as_deref() == Some(sig.as_str()) {
            return None;
        }
        banner_snapshot_to_widget_state(&snapshot)
    }

    /// 返回当前是否处于受管只读安装形态下的可用更新提示。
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

    /// 返回当前主壳层侧边栏 Settings 页脚 `UpdateStatusBadge` 的纯视图状态。
    #[must_use]
    pub fn active_badge_state(&self, anim_phase: f32) -> UpdateStatusBadgeState {
        badge_snapshot_to_widget_state(&self.bridge.badge_snapshot(), anim_phase)
    }

    /// 处理主壳层全局 `UpdateBanner` 的主/次/关闭按钮点击。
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

    /// 宿主正常退出临界区调用（进程生命周期内幂等，仅触发一次）：
    /// 若用户开启了 `apply_on_exit` 且存在已暂存待应用事务，拉起交接执行体。
    pub fn on_exit(&self) -> UpdaterResult<Option<ExternalUpdaterLaunchPlan>> {
        if self.exit_handoff_dispatched.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        self.bridge.on_exit()
    }
}

/// 将 [`UpdateBannerSnapshot`] 投影为 `unbound-ui` 的 [`UpdateBannerState`]。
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

/// 将 [`UpdateStatusBadgeSnapshot`] 投影为 `unbound-ui` 的 [`UpdateStatusBadgeState`]。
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

/// 根据当前语言与只读受管标志构造主壳层 `UpdateBannerLabels`。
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

/// 构造系统页与设置页共用的统一更新状态摘要文案（含受管只读指引，Gap #18）。
#[must_use]
pub fn unified_update_status_summary(
    version: &str,
    channel: &str,
    auto_check: bool,
    apply_on_exit: bool,
    managed_readonly: bool,
    managed_hint: &str,
) -> String {
    let base = format!(
        "v{version} · {channel} · auto-check={auto_check} · apply-on-exit={apply_on_exit}"
    );
    if managed_readonly {
        format!("{base} · {managed_hint}")
    } else {
        base
    }
}

/// 使用当前平台默认浏览器打开经过协议校验的 HTTPS/HTTP 链接（静默忽略不可用环境）。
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
        // 1. Default config degrades smoothly when UNBOUND_RELEASE_ED25519_PUBLIC_KEY_HEX is unset
        let default_cfg = PengjEnvUpdater::default_config();
        if option_env!("UNBOUND_RELEASE_ED25519_PUBLIC_KEY_HEX").is_none() {
            assert!(default_cfg.signature_verifier.is_none());
        }
        assert!(Ed25519ManifestVerifier::from_public_key_hex(None).is_none());
        assert!(Ed25519ManifestVerifier::from_public_key_hex(Some("  ")).is_none());

        // 2. RFC 8032 all-zero test seed public key is rejected
        let zero_pub_hex = bytes_to_hex(&RFC8032_ALL_ZERO_SEED_PUBLIC_KEY);
        assert!(Ed25519ManifestVerifier::from_public_key_hex(Some(&zero_pub_hex)).is_none());
        let zero_cfg = default_cfg
            .clone()
            .with_ed25519_public_key_hex(Some(&zero_pub_hex));
        assert!(zero_cfg.signature_verifier.is_none());

        // 3. Valid key pair signs canonical manifest bytes and verifies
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

        // 4. Tampered manifest is rejected with UpdateError::Signature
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
}
