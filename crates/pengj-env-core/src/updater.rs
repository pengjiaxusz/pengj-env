//! 跨平台版本检查、SHA-256 完整性校验与双二进制原子自更新引擎（ADR-0007，工单 #22）。
//!
//! 底层 SHA-256 计算、`SHA256SUMS.txt` 解析与校验、SemVer 比较、双二进制（`pengj-env` 与
//! `pengj-env-gui`）事务性原子替换、失败自动回滚以及旧备份清理均已统一委托给
//! `pengj-updater` 公共引擎；本模块仅保留 `pengj-env` 对外的领域契约与离线测试接缝。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use unbound_updater_core::{
    ChecksumVerifier, GitHubReleaseSource, InstallLayout, MemoryArchiveExtractor,
    MemoryReleaseSource, PlanAction, PlatformTarget, ReleaseMetadata, ReleaseSource, UpdateConfig,
    UpdateManifest, UpdaterEngine, VersionPolicy, apply_manifest_update, plan_update,
};

pub use unbound_updater_core::cleanup_old_backups;

/// 默认公开 GitHub 仓库路径。
pub const DEFAULT_GITHUB_REPO: &str = "pengjiaxusz/pengj-env";

/// 校验清单文件名（随每次 Release 上传）。
pub const CHECKSUM_MANIFEST_NAME: &str = unbound_updater_core::CHECKSUM_MANIFEST_NAME;

/// 自更新引擎统一错误类型。
#[derive(Debug, Error)]
pub enum UpdateError {
    #[error("invalid semantic version `{0}`")]
    InvalidVersion(String),
    #[error("unsupported platform or architecture for prebuilt release: {0}")]
    UnsupportedTarget(String),
    #[error("release transport failed: {0}")]
    Transport(String),
    #[error("checksum manifest missing entry for `{0}`")]
    MissingChecksum(String),
    #[error("SHA-256 mismatch for `{asset}`: expected {expected}, actual {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("archive extraction failed: {0}")]
    Extract(String),
    #[error("extracted archive missing required binary `{0}`")]
    MissingBinary(String),
    #[error("invalid update manifest: {0}")]
    InvalidManifest(String),
    #[error("delta reconstruction failed: {0}")]
    Delta(String),
    #[error("manifest signature verification failed: {0}")]
    Signature(String),
    #[error("filesystem error during self update: {0}")]
    Io(#[from] std::io::Error),
}

impl From<unbound_updater_core::UpdateError> for UpdateError {
    fn from(err: unbound_updater_core::UpdateError) -> Self {
        match err {
            unbound_updater_core::UpdateError::InvalidVersion(raw) => Self::InvalidVersion(raw),
            unbound_updater_core::UpdateError::UnsupportedTarget(target) => {
                Self::UnsupportedTarget(target)
            }
            unbound_updater_core::UpdateError::Transport(msg)
            | unbound_updater_core::UpdateError::ReleaseNotFound(msg)
            | unbound_updater_core::UpdateError::ExternalUpdater(msg) => Self::Transport(msg),
            unbound_updater_core::UpdateError::MissingChecksum(asset) => {
                Self::MissingChecksum(asset)
            }
            unbound_updater_core::UpdateError::ChecksumMismatch {
                asset,
                expected,
                actual,
            } => Self::ChecksumMismatch {
                asset,
                expected,
                actual,
            },
            unbound_updater_core::UpdateError::Extract(msg)
            | unbound_updater_core::UpdateError::UnsafePath(msg) => Self::Extract(msg),
            unbound_updater_core::UpdateError::MissingArtifact(name) => Self::MissingBinary(name),
            unbound_updater_core::UpdateError::InstallFailed {
                message,
                rolled_back,
            } => Self::Io(std::io::Error::other(format!(
                "atomic install failed (rolled_back={rolled_back}): {message}"
            ))),
            unbound_updater_core::UpdateError::InvalidManifest(msg) => Self::InvalidManifest(msg),
            unbound_updater_core::UpdateError::Delta(msg) => Self::Delta(msg),
            unbound_updater_core::UpdateError::Signature(msg) => Self::Signature(msg),
            unbound_updater_core::UpdateError::Io(io_err) => Self::Io(io_err),
        }
    }
}

/// 语义化版本号（支持可选前导 `v` 与预发布后缀，底层委托给 `unbound_updater_core::SemVer`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl From<unbound_updater_core::SemVer> for SemVer {
    fn from(value: unbound_updater_core::SemVer) -> Self {
        Self {
            major: value.major,
            minor: value.minor,
            patch: value.patch,
            pre: value.pre,
        }
    }
}

impl From<&SemVer> for unbound_updater_core::SemVer {
    fn from(value: &SemVer) -> Self {
        Self {
            major: value.major,
            minor: value.minor,
            patch: value.patch,
            pre: value.pre.clone(),
        }
    }
}

impl SemVer {
    /// 解析 `v0.2.0`、`0.2.0` 或 `0.2.0-rc.1` 格式的语义化版本号。
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        unbound_updater_core::SemVer::parse(raw)
            .map(Self::from)
            .map_err(Into::into)
    }

    /// 格式化为不带前导 `v` 的标准版本串。
    pub fn to_version_string(&self) -> String {
        unbound_updater_core::SemVer::from(self).to_version_string()
    }

    /// 格式化为带前导 `v` 的 Git Tag。
    pub fn to_tag(&self) -> String {
        unbound_updater_core::SemVer::from(self).to_tag()
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        unbound_updater_core::SemVer::from(self).cmp(&unbound_updater_core::SemVer::from(other))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 规范化用户输入的版本或 Tag（统一带前导 `v`）。
pub fn normalize_tag(raw: &str) -> Result<(String, SemVer), UpdateError> {
    let (tag, ver) = unbound_updater_core::normalize_tag(raw)?;
    Ok((tag, SemVer::from(ver)))
}

/// 目标平台的预编译压缩包坐标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseTarget {
    pub os: &'static str,
    pub arch: &'static str,
    pub archive_ext: &'static str,
    pub binary_ext: &'static str,
}

impl ReleaseTarget {
    /// 返回与 `.github/workflows/release.yml` 完全一致的压缩包资产名。
    pub fn asset_name(&self) -> String {
        format!("pengj-env-{}-{}.{}", self.os, self.arch, self.archive_ext)
    }

    /// 返回该平台下需要成对替换的双二进制文件名（核心 + 桌面客户端）。
    pub fn binary_names(&self) -> [String; 2] {
        [
            format!("pengj-env{}", self.binary_ext),
            format!("pengj-env-gui{}", self.binary_ext),
        ]
    }

    /// 返回与 `pengj-updater pack-manifest` 对齐的增量清单目标平台标识（如 `linux-x64`、`windows-x64`）。
    pub fn delta_target_id(&self) -> String {
        let arch_id = match self.arch {
            "x86_64" => "x64",
            other => other,
        };
        format!("{}-{arch_id}", self.os)
    }

    /// 返回随 Release 发布的统一增量清单文件名（`update-manifest-<target>.json`）。
    pub fn delta_manifest_name(&self) -> String {
        format!("update-manifest-{}.json", self.delta_target_id())
    }
}

/// 探测当前编译目标对应的 GitHub Release 预编译资产坐标。
pub fn current_release_target() -> Result<ReleaseTarget, UpdateError> {
    let target = PlatformTarget::current()?;
    if target.os != "windows" && target.os != "linux" {
        return Err(UpdateError::UnsupportedTarget(target.os.to_string()));
    }
    Ok(ReleaseTarget {
        os: target.os,
        arch: target.arch,
        archive_ext: target.archive_ext,
        binary_ext: target.binary_ext,
    })
}

/// 计算字节切片的 64 位小写 SHA-256 十六进制摘要（委托给 `pengj-updater`）。
pub fn sha256_hex(data: &[u8]) -> String {
    ChecksumVerifier::compute_hex(data)
}

/// 解析标准 `SHA256SUMS.txt` 清单（委托给 `pengj-updater`）。
pub fn parse_sha256sums(content: &str) -> BTreeMap<String, String> {
    ChecksumVerifier::parse_manifest(content)
}

/// 校验字节内容的 SHA-256 是否与预期十六进制摘要完全一致（委托给 `pengj-updater`）。
pub fn verify_sha256(asset: &str, bytes: &[u8], expected_hex: &str) -> Result<String, UpdateError> {
    ChecksumVerifier::verify_bytes(asset, bytes, expected_hex).map_err(Into::into)
}

/// 从 GitHub `/releases/latest` 重定向 URL（如 `.../releases/tag/v0.2.0`）提取 Tag。
pub fn extract_tag_from_redirect_url(url: &str) -> Option<String> {
    unbound_updater_core::extract_tag_from_redirect_url(url)
}

/// 版本检查返回结果（供人类文本与 `--json` 输出共用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub release_url: String,
}

/// 远端 Release 查询与下载抽象接缝。
pub trait ReleaseTransport {
    fn fetch_latest_tag(&self, repo: &str) -> Result<String, UpdateError>;
    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError>;

    /// 按必需资产清单查询最新且资产真实存在的发布 Tag；若最新 Release 仍在编译尚未上传对应资产，
    /// 返回 `Ok(None)` 以避免编译中途报错。默认实现回退至 [`Self::fetch_latest_tag`]。
    fn fetch_latest_ready_tag(
        &self,
        repo: &str,
        _required_assets: &[&str],
    ) -> Result<Option<String>, UpdateError> {
        self.fetch_latest_tag(repo).map(Some)
    }
}

/// 压缩包解压抽象接缝。
pub trait ArchiveExtractor {
    fn extract(&self, archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError>;
}

/// 基于 `unbound_updater_core::GitHubReleaseSource` 的零重依赖 Release 传输实现。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemReleaseTransport;

impl SystemReleaseTransport {
    fn source() -> GitHubReleaseSource {
        GitHubReleaseSource::default().with_user_agent("pengj-env-updater")
    }
}

impl ReleaseTransport for SystemReleaseTransport {
    fn fetch_latest_tag(&self, repo: &str) -> Result<String, UpdateError> {
        let release = Self::source().fetch_latest_release(repo, &VersionPolicy::stable())?;
        Ok(release.tag)
    }

    fn fetch_latest_ready_tag(
        &self,
        repo: &str,
        required_assets: &[&str],
    ) -> Result<Option<String>, UpdateError> {
        let release = Self::source().fetch_latest_ready_release(
            repo,
            &VersionPolicy::stable(),
            required_assets,
        )?;
        Ok(release.map(|meta| meta.tag))
    }

    fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        Self::source().download_bytes(url).map_err(Into::into)
    }
}

/// 基于 `unbound_updater_core::SystemArchiveExtractor` 的跨平台归档解压器。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemArchiveExtractor;

impl ArchiveExtractor for SystemArchiveExtractor {
    fn extract(&self, archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError> {
        unbound_updater_core::ArchiveExtractor::extract(
            &unbound_updater_core::SystemArchiveExtractor,
            archive_path,
            dest_dir,
        )
        .map_err(Into::into)
    }
}

/// 将 `pengj-env` 的 [`ReleaseTransport`] 适配为 `unbound_updater_core::ReleaseSource`。
struct TransportSourceAdapter<'a, T>(&'a T);

impl<T: ReleaseTransport> ReleaseSource for TransportSourceAdapter<'_, T> {
    fn list_releases(
        &self,
        repo: &str,
    ) -> unbound_updater_core::UpdateResult<Vec<ReleaseMetadata>> {
        let tag = self.0.fetch_latest_tag(repo).map_err(to_engine_error)?;
        let meta = ReleaseMetadata::github(repo, &tag, false)?;
        Ok(vec![meta])
    }

    fn fetch_latest_release(
        &self,
        repo: &str,
        _policy: &VersionPolicy,
    ) -> unbound_updater_core::UpdateResult<ReleaseMetadata> {
        let tag = self.0.fetch_latest_tag(repo).map_err(to_engine_error)?;
        ReleaseMetadata::github(repo, &tag, false)
    }

    fn fetch_release_by_tag(
        &self,
        repo: &str,
        raw_tag: &str,
    ) -> unbound_updater_core::UpdateResult<ReleaseMetadata> {
        let (tag, ver) = unbound_updater_core::normalize_tag(raw_tag)?;
        ReleaseMetadata::github(repo, &tag, ver.is_prerelease())
    }

    fn download_bytes(&self, url: &str) -> unbound_updater_core::UpdateResult<Vec<u8>> {
        self.0.download_bytes(url).map_err(to_engine_error)
    }
}

/// 将 `pengj-env` 的 [`ArchiveExtractor`] 适配为 `unbound_updater_core::ArchiveExtractor`。
struct ExtractorAdapter<'a, E>(&'a E);

impl<E: ArchiveExtractor> unbound_updater_core::ArchiveExtractor for ExtractorAdapter<'_, E> {
    fn extract(
        &self,
        archive_path: &Path,
        dest_dir: &Path,
    ) -> unbound_updater_core::UpdateResult<()> {
        self.0
            .extract(archive_path, dest_dir)
            .map_err(to_engine_error)
    }
}

fn to_engine_error(err: UpdateError) -> unbound_updater_core::UpdateError {
    match err {
        UpdateError::InvalidVersion(raw) => unbound_updater_core::UpdateError::InvalidVersion(raw),
        UpdateError::UnsupportedTarget(target) => {
            unbound_updater_core::UpdateError::UnsupportedTarget(target)
        }
        UpdateError::Transport(msg) => unbound_updater_core::UpdateError::Transport(msg),
        UpdateError::MissingChecksum(asset) => {
            unbound_updater_core::UpdateError::MissingChecksum(asset)
        }
        UpdateError::ChecksumMismatch {
            asset,
            expected,
            actual,
        } => unbound_updater_core::UpdateError::ChecksumMismatch {
            asset,
            expected,
            actual,
        },
        UpdateError::Extract(msg) => unbound_updater_core::UpdateError::Extract(msg),
        UpdateError::MissingBinary(name) => {
            unbound_updater_core::UpdateError::MissingArtifact(name)
        }
        UpdateError::InvalidManifest(msg) => {
            unbound_updater_core::UpdateError::InvalidManifest(msg)
        }
        UpdateError::Delta(msg) => unbound_updater_core::UpdateError::Delta(msg),
        UpdateError::Signature(msg) => unbound_updater_core::UpdateError::Signature(msg),
        UpdateError::Io(io_err) => unbound_updater_core::UpdateError::Io(io_err),
    }
}

/// 检查 GitHub Release 是否存在资产已就绪的更新版本（启用当前平台资产存在性校验，编译中途不报错）。
pub fn check_for_update<T: ReleaseTransport>(
    transport: &T,
    repo: &str,
    current_version: &str,
) -> Result<UpdateCheckResult, UpdateError> {
    let current_ver = SemVer::parse(current_version)?;
    let required_asset = current_release_target().ok().map(|t| t.asset_name());
    let ready_tag = match required_asset.as_deref() {
        Some(asset) => transport.fetch_latest_ready_tag(repo, &[asset])?,
        None => transport.fetch_latest_ready_tag(repo, &[])?,
    };
    let Some(tag) = ready_tag else {
        let current_str = current_ver.to_version_string();
        return Ok(UpdateCheckResult {
            current: current_str.clone(),
            latest: current_str,
            update_available: false,
            release_url: format!("https://github.com/{repo}/releases"),
        });
    };
    let latest_meta = ReleaseMetadata::github(repo, &tag, false)?;
    let update_available = VersionPolicy::stable().should_update(
        &unbound_updater_core::SemVer::from(&current_ver),
        &latest_meta.version,
    );
    Ok(UpdateCheckResult {
        current: current_ver.to_version_string(),
        latest: latest_meta.version.to_version_string(),
        update_available,
        release_url: latest_meta.release_url,
    })
}

/// `pengj-env self update` 执行参数。
#[derive(Debug, Clone)]
pub struct SelfUpdateOptions {
    pub repo: String,
    pub current_version: String,
    pub target_version: Option<String>,
    pub force: bool,
    pub dry_run: bool,
    pub install_dir: PathBuf,
}

/// `pengj-env self update` 执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateReport {
    pub current_version: String,
    pub target_tag: String,
    pub target_version: String,
    pub asset_name: String,
    pub sha256: Option<String>,
    pub install_dir: PathBuf,
    pub replaced_files: Vec<String>,
    pub skipped_up_to_date: bool,
    pub dry_run: bool,
}

/// 执行带强制 SHA-256 校验、优先消费统一增量清单（缺失时自动回退完整归档）、
/// 双二进制事务性原子替换、自动回滚与旧备份清理的自更新流程。
pub fn execute_self_update<T: ReleaseTransport, E: ArchiveExtractor>(
    transport: &T,
    extractor: &E,
    target: ReleaseTarget,
    opts: &SelfUpdateOptions,
) -> Result<SelfUpdateReport, UpdateError> {
    execute_self_update_with_verifier(transport, extractor, target, opts, None)
}

/// 执行带可选 Ed25519 清单验签器、强制 SHA-256 校验与事务性原子替换的自更新流程。
///
/// 未传入验签器时保持无签名平滑降级；传入验签器时强制校验 `signature_ed25519_hex`，
/// 篡改或缺失签名将返回 [`UpdateError::Signature`]。
pub fn execute_self_update_with_verifier<T: ReleaseTransport, E: ArchiveExtractor>(
    transport: &T,
    extractor: &E,
    target: ReleaseTarget,
    opts: &SelfUpdateOptions,
    verifier: Option<&dyn unbound_updater_core::ManifestSignatureVerifier>,
) -> Result<SelfUpdateReport, UpdateError> {
    let source = TransportSourceAdapter(transport);
    let policy = VersionPolicy::stable().with_force(opts.force);
    let current_ver = SemVer::parse(&opts.current_version)?;
    let release = match opts.target_version.as_deref() {
        Some(raw) => source.fetch_release_by_tag(&opts.repo, raw)?,
        None => {
            let asset_name = target.asset_name();
            let Some(ready_tag) = transport.fetch_latest_ready_tag(&opts.repo, &[&asset_name])?
            else {
                return Ok(SelfUpdateReport {
                    current_version: current_ver.to_version_string(),
                    target_tag: current_ver.to_tag(),
                    target_version: current_ver.to_version_string(),
                    asset_name,
                    sha256: None,
                    install_dir: opts.install_dir.clone(),
                    replaced_files: Vec::new(),
                    skipped_up_to_date: true,
                    dry_run: opts.dry_run,
                });
            };
            ReleaseMetadata::github(&opts.repo, &ready_tag, false)?
        }
    };
    let target_ver = SemVer::from(release.version.clone());
    if !opts.force && target_ver <= current_ver {
        return Ok(SelfUpdateReport {
            current_version: current_ver.to_version_string(),
            target_tag: release.tag,
            target_version: target_ver.to_version_string(),
            asset_name: target.asset_name(),
            sha256: None,
            install_dir: opts.install_dir.clone(),
            replaced_files: Vec::new(),
            skipped_up_to_date: true,
            dry_run: opts.dry_run,
        });
    }

    let manifest_name = target.delta_manifest_name();
    let manifest_url = release.asset_url(&manifest_name);
    match source.download_bytes(&manifest_url) {
        Ok(manifest_bytes) => {
            let manifest_text = std::str::from_utf8(&manifest_bytes).map_err(|err| {
                UpdateError::InvalidManifest(format!("manifest is not valid UTF-8: {err}"))
            })?;
            let manifest = UpdateManifest::from_json(manifest_text)?;
            if let Some(sig_verifier) = verifier {
                let sig_hex = manifest.signature_ed25519_hex.as_deref().ok_or_else(|| {
                    UpdateError::Signature(String::from(
                        "update manifest is missing required signature_ed25519_hex",
                    ))
                })?;
                let canonical = manifest.canonical_signing_bytes();
                sig_verifier.verify(&canonical, sig_hex)?;
            }
            let manifest_sha256 = sha256_hex(&manifest_bytes);

            let replaced_files = if opts.dry_run {
                let plan = plan_update(&opts.install_dir, &manifest, Some(&opts.current_version))?;
                plan.actions
                    .into_iter()
                    .filter_map(|action| match action {
                        PlanAction::ApplyDelta { path, .. } => Some(path),
                        PlanAction::DownloadFull { file } => Some(file.path),
                        PlanAction::Skip { .. } | PlanAction::Remove { .. } => None,
                    })
                    .collect()
            } else {
                let delta_report = apply_manifest_update(
                    &source,
                    &opts.install_dir,
                    &manifest,
                    Some(&opts.current_version),
                )?;
                let [primary_binary, secondary_binary] = target.binary_names();
                let _ = cleanup_old_backups(&opts.install_dir, &primary_binary);
                let _ = cleanup_old_backups(&opts.install_dir, &secondary_binary);
                let mut files = delta_report.delta_applied_paths;
                files.extend(delta_report.full_downloaded_paths);
                files.extend(delta_report.fallback_to_full_paths);
                files
            };

            return Ok(SelfUpdateReport {
                current_version: current_ver.to_version_string(),
                target_tag: release.tag,
                target_version: target_ver.to_version_string(),
                asset_name: manifest_name,
                sha256: Some(manifest_sha256),
                install_dir: opts.install_dir.clone(),
                replaced_files,
                skipped_up_to_date: false,
                dry_run: opts.dry_run,
            });
        }
        Err(
            unbound_updater_core::UpdateError::Transport(_)
            | unbound_updater_core::UpdateError::ReleaseNotFound(_),
        ) => {
            // 远端未发布增量清单时无缝回退至完整归档双二进制原子更新
        }
        Err(other) => return Err(other.into()),
    }

    let [primary_binary, secondary_binary] = target.binary_names();
    let mut config = UpdateConfig::new(
        opts.repo.clone(),
        opts.current_version.clone(),
        target.asset_name(),
        InstallLayout::DualBinary {
            install_dir: opts.install_dir.clone(),
            primary_binary,
            secondary_binary,
            bundle_subdir: Some(String::from("pengj-env")),
        },
    );
    config.target_version = Some(release.tag.clone());
    config.policy = policy;
    config.dry_run = opts.dry_run;
    config.verify_checksum = true;
    config.cleanup_old_files = true;

    let engine = UpdaterEngine::new(source, ExtractorAdapter(extractor));
    let report = engine.update(&config)?;
    let replaced_files = report
        .replaced_paths
        .iter()
        .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
        .map(ToString::to_string)
        .collect();

    Ok(SelfUpdateReport {
        current_version: report.current_version,
        target_tag: report.target_tag,
        target_version: report.target_version,
        asset_name: report.asset_name,
        sha256: report.sha256,
        install_dir: opts.install_dir.clone(),
        replaced_files,
        skipped_up_to_date: report.skipped_up_to_date,
        dry_run: report.dry_run,
    })
}

/// 原子替换单个目标二进制（底层委托给 `unbound_updater_core::UpdaterEngine` 的 `SingleBinary` 布局）。
pub fn swap_binary_atomically(staged: &Path, dest: &Path) -> Result<(), UpdateError> {
    let install_dir = dest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let binary_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            UpdateError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid destination binary path: {}", dest.display()),
            ))
        })?
        .to_string();

    let payload = fs::read(staged)?;
    let release = ReleaseMetadata::github(DEFAULT_GITHUB_REPO, "v999.0.0", false)?;
    let source = MemoryReleaseSource::new()
        .with_release(release.clone())
        .with_asset(release.asset_url(&binary_name), payload);
    let mut config = UpdateConfig::new(
        DEFAULT_GITHUB_REPO,
        "0.0.0",
        binary_name.clone(),
        InstallLayout::SingleBinary {
            install_dir,
            binary_name,
            bundle_subdir: None,
            raw_binary_asset: true,
        },
    );
    config.target_version = Some(release.tag);
    config.verify_checksum = false;
    config.cleanup_old_files = true;

    UpdaterEngine::new(source, MemoryArchiveExtractor::new()).update(&config)?;
    let _ = fs::remove_file(staged);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    struct FakeTransport {
        latest_tag: String,
        files: HashMap<String, Vec<u8>>,
    }

    impl ReleaseTransport for FakeTransport {
        fn fetch_latest_tag(&self, _repo: &str) -> Result<String, UpdateError> {
            Ok(self.latest_tag.clone())
        }

        fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
            self.files
                .get(url)
                .cloned()
                .ok_or_else(|| UpdateError::Transport(format!("404: {url}")))
        }
    }

    struct FakeExtractor {
        entries: Vec<(String, Vec<u8>)>,
    }

    impl ArchiveExtractor for FakeExtractor {
        fn extract(&self, _archive_path: &Path, dest_dir: &Path) -> Result<(), UpdateError> {
            let root = dest_dir.join("pengj-env");
            fs::create_dir_all(&root)?;
            for (name, bytes) in &self.entries {
                fs::write(root.join(name), bytes)?;
            }
            Ok(())
        }
    }

    struct UnreadyAssetTransport;

    impl ReleaseTransport for UnreadyAssetTransport {
        fn fetch_latest_tag(&self, _repo: &str) -> Result<String, UpdateError> {
            Ok(String::from("v9.9.9"))
        }

        fn fetch_latest_ready_tag(
            &self,
            _repo: &str,
            _required_assets: &[&str],
        ) -> Result<Option<String>, UpdateError> {
            Ok(None)
        }

        fn download_bytes(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
            Err(UpdateError::Transport(format!(
                "unexpected download: {url}"
            )))
        }
    }

    #[test]
    fn unready_release_assets_report_up_to_date_without_error() {
        let check = check_for_update(&UnreadyAssetTransport, DEFAULT_GITHUB_REPO, "0.10.0")
            .expect("missing platform assets must not error");
        assert!(!check.update_available);
        assert_eq!(check.current, "0.10.0");
        assert_eq!(check.latest, "0.10.0");

        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let report = execute_self_update(
            &UnreadyAssetTransport,
            &FakeExtractor { entries: vec![] },
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.10.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("self update must skip gracefully when assets are not ready");
        assert!(report.skipped_up_to_date);
    }

    #[test]
    fn sha256_matches_nist_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn semver_ordering_and_redirect_tag_extraction() {
        let v020_rc = SemVer::parse("v0.2.0-rc.1").expect("parse rc");
        let v020 = SemVer::parse("0.2.0").expect("parse stable");
        let v030 = SemVer::parse("v0.3.0").expect("parse next");
        assert!(v020_rc < v020);
        assert!(v020 < v030);
        assert_eq!(
            extract_tag_from_redirect_url(
                "https://github.com/pengjiaxusz/pengj-env/releases/tag/v0.2.0"
            ),
            Some(String::from("v0.2.0"))
        );
    }

    #[test]
    fn self_update_verifies_sha256_and_replaces_both_binaries_atomically() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let asset_name = target.asset_name();
        let archive_bytes = b"fake-tar-gz-payload".to_vec();
        let archive_hash = sha256_hex(&archive_bytes);
        let sums = format!("{archive_hash}  {asset_name}\n");

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(format!("{base}/SHA256SUMS.txt"), sums.into_bytes());
        files.insert(format!("{base}/{asset_name}"), archive_bytes);

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor {
            entries: vec![
                (String::from("pengj-env"), b"new-cli-v0.3.0".to_vec()),
                (String::from("pengj-env-gui"), b"new-gui-v0.3.0".to_vec()),
            ],
        };

        // 预先写入旧版本双二进制与历史残留备份
        fs::write(tmp.path().join("pengj-env"), b"old-cli-v0.2.0").expect("write old cli");
        fs::write(tmp.path().join("pengj-env-gui"), b"old-gui-v0.2.0").expect("write old gui");
        fs::write(tmp.path().join("pengj-env.old-1"), b"stale-backup").expect("write stale backup");

        let report = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("self update succeeds");

        assert!(!report.skipped_up_to_date);
        assert_eq!(report.target_tag, "v0.3.0");
        assert_eq!(report.sha256.as_deref(), Some(archive_hash.as_str()));
        assert_eq!(report.replaced_files, vec!["pengj-env", "pengj-env-gui"]);
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"new-cli-v0.3.0"
        );
        assert_eq!(
            fs::read(tmp.path().join("pengj-env-gui")).expect("read gui"),
            b"new-gui-v0.3.0"
        );
        assert!(!tmp.path().join("pengj-env.old-1").exists());
    }

    #[test]
    fn self_update_rejects_corrupted_archive_and_preserves_existing_binaries() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let asset_name = target.asset_name();
        let sums = format!(
            "{}  {asset_name}\n",
            "0000000000000000000000000000000000000000000000000000000000000000"
        );

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(format!("{base}/SHA256SUMS.txt"), sums.into_bytes());
        files.insert(format!("{base}/{asset_name}"), b"tampered-bytes".to_vec());

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor { entries: vec![] };

        fs::write(tmp.path().join("pengj-env"), b"intact-old-cli").expect("write old cli");

        let err = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect_err("must reject bad checksum");

        assert!(matches!(err, UpdateError::ChecksumMismatch { .. }));
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"intact-old-cli"
        );
    }

    #[test]
    fn self_update_rejects_missing_secondary_binary_without_partial_overwrite() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let asset_name = target.asset_name();
        let archive_bytes = b"partial-archive".to_vec();
        let archive_hash = sha256_hex(&archive_bytes);
        let sums = format!("{archive_hash}  {asset_name}\n");

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(format!("{base}/SHA256SUMS.txt"), sums.into_bytes());
        files.insert(format!("{base}/{asset_name}"), archive_bytes);

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor {
            entries: vec![(String::from("pengj-env"), b"new-cli".to_vec())],
        };

        fs::write(tmp.path().join("pengj-env"), b"old-cli").expect("write old cli");
        fs::write(tmp.path().join("pengj-env-gui"), b"old-gui").expect("write old gui");

        let err = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect_err("must reject missing secondary binary");

        assert!(matches!(err, UpdateError::MissingBinary(ref name) if name == "pengj-env-gui"));
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"old-cli"
        );
        assert_eq!(
            fs::read(tmp.path().join("pengj-env-gui")).expect("read gui"),
            b"old-gui"
        );
    }

    #[test]
    fn self_update_skips_when_up_to_date_unless_forced() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let transport = FakeTransport {
            latest_tag: String::from("v0.2.0"),
            files: HashMap::new(),
        };
        let extractor = FakeExtractor { entries: vec![] };

        let report = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("up to date succeeds without download");
        assert!(report.skipped_up_to_date);
        assert!(report.replaced_files.is_empty());
    }
    #[test]
    fn self_update_consumes_delta_manifest_and_replaces_dual_binaries() {
        use unbound_updater_core::{
            DELTA_ALGORITHM_V1, DeltaPatch, MANIFEST_SCHEMA_VERSION, ManifestFile,
            generate_delta_with_threshold,
        };

        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };

        let old_cli = vec![b'A'; 4096];
        let mut new_cli = old_cli.clone();
        new_cli[512..524].copy_from_slice(b"CLI-V0.3.0!!");
        let new_gui = b"new-gui-v0.3.0-full-payload".to_vec();

        fs::write(tmp.path().join("pengj-env"), &old_cli).expect("write old cli");
        fs::write(tmp.path().join("pengj-env-gui"), b"old-gui-v0.2.0").expect("write old gui");

        let cli_patch =
            generate_delta_with_threshold(&old_cli, &new_cli, new_cli.len() as u64, 1.0)
                .expect("generate cli delta")
                .expect("delta should be produced");

        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let cli_patch_url = format!("{base}/pengj-env.pjdelta");
        let cli_full_url = format!("{base}/pengj-env");
        let gui_full_url = format!("{base}/pengj-env-gui");

        let manifest = UpdateManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            version: String::from("0.3.0"),
            channel: String::from("stable"),
            platform: target.delta_target_id(),
            published_at: String::from("2026-12-11T00:00:00Z"),
            full_package: None,
            components: Vec::new(),
            files: vec![
                ManifestFile {
                    path: String::from("pengj-env"),
                    sha256: sha256_hex(&new_cli),
                    size: new_cli.len() as u64,
                    executable: true,
                    component: String::from("core"),
                    archive_url: cli_full_url.clone(),
                    archive_sha256: sha256_hex(&new_cli),
                    archive_size: new_cli.len() as u64,
                    compression: String::from("none"),
                },
                ManifestFile {
                    path: String::from("pengj-env-gui"),
                    sha256: sha256_hex(&new_gui),
                    size: new_gui.len() as u64,
                    executable: true,
                    component: String::from("gui"),
                    archive_url: gui_full_url.clone(),
                    archive_sha256: sha256_hex(&new_gui),
                    archive_size: new_gui.len() as u64,
                    compression: String::from("none"),
                },
            ],
            deltas: vec![DeltaPatch {
                target_path: String::from("pengj-env"),
                from_version: String::from("0.2.0"),
                from_sha256: sha256_hex(&old_cli),
                target_sha256: sha256_hex(&new_cli),
                algorithm: String::from(DELTA_ALGORITHM_V1),
                patch_url: cli_patch_url.clone(),
                patch_sha256: sha256_hex(&cli_patch),
                patch_size: cli_patch.len() as u64,
            }],
            removed_files: Vec::new(),
            signature_ed25519_hex: None,
        };

        let mut files = HashMap::new();
        files.insert(
            format!("{base}/{}", target.delta_manifest_name()),
            manifest.to_json_pretty().into_bytes(),
        );
        files.insert(cli_patch_url, cli_patch);
        files.insert(gui_full_url, new_gui.clone());

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor { entries: vec![] };

        let report = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect("delta manifest self update succeeds");

        assert!(!report.skipped_up_to_date);
        assert_eq!(report.asset_name, "update-manifest-linux-x64.json");
        assert!(report.replaced_files.contains(&String::from("pengj-env")));
        assert!(
            report
                .replaced_files
                .contains(&String::from("pengj-env-gui"))
        );
        assert_eq!(fs::read(tmp.path().join("pengj-env")).unwrap(), new_cli);
        assert_eq!(fs::read(tmp.path().join("pengj-env-gui")).unwrap(), new_gui);
    }

    #[test]
    fn self_update_rejects_corrupted_delta_manifest() {
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let mut files = HashMap::new();
        files.insert(
            format!("{base}/{}", target.delta_manifest_name()),
            b"{not-valid-manifest".to_vec(),
        );

        let transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files,
        };
        let extractor = FakeExtractor { entries: vec![] };
        fs::write(tmp.path().join("pengj-env"), b"intact-old-cli").expect("write old cli");

        let err = execute_self_update(
            &transport,
            &extractor,
            target,
            &SelfUpdateOptions {
                repo: String::from(DEFAULT_GITHUB_REPO),
                current_version: String::from("0.2.0"),
                target_version: None,
                force: false,
                dry_run: false,
                install_dir: tmp.path().to_path_buf(),
            },
        )
        .expect_err("corrupted delta manifest must fail");

        assert!(matches!(err, UpdateError::InvalidManifest(_)));
        assert_eq!(
            fs::read(tmp.path().join("pengj-env")).expect("read cli"),
            b"intact-old-cli"
        );
    }

    struct StaticVerifier {
        expected_sig: String,
    }

    impl unbound_updater_core::ManifestSignatureVerifier for StaticVerifier {
        fn verify(
            &self,
            _canonical_payload: &[u8],
            signature_hex: &str,
        ) -> Result<(), unbound_updater_core::UpdateError> {
            if signature_hex == self.expected_sig {
                Ok(())
            } else {
                Err(unbound_updater_core::UpdateError::Signature(String::from(
                    "signature mismatch",
                )))
            }
        }
    }

    #[test]
    fn self_update_with_verifier_enforces_manifest_signature() {
        use unbound_updater_core::{MANIFEST_SCHEMA_VERSION, ManifestFile};
        let tmp = TempDir::new().expect("temp dir");
        let target = ReleaseTarget {
            os: "linux",
            arch: "x86_64",
            archive_ext: "tar.gz",
            binary_ext: "",
        };
        let base = "https://github.com/pengjiaxusz/pengj-env/releases/download/v0.3.0";
        let cli_bytes = b"signed-cli-v0.3.0".to_vec();
        let cli_url = format!("{base}/pengj-env");
        let base_manifest = UpdateManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            version: String::from("0.3.0"),
            channel: String::from("stable"),
            platform: String::from("linux-x64"),
            published_at: String::from("2026-12-13T00:00:00Z"),
            full_package: None,
            components: Vec::new(),
            files: vec![ManifestFile {
                path: String::from("pengj-env"),
                sha256: sha256_hex(&cli_bytes),
                size: cli_bytes.len() as u64,
                executable: true,
                component: String::from("cli"),
                archive_url: cli_url.clone(),
                archive_sha256: sha256_hex(&cli_bytes),
                archive_size: cli_bytes.len() as u64,
                compression: String::from("none"),
            }],
            deltas: Vec::new(),
            removed_files: Vec::new(),
            signature_ed25519_hex: None,
        };
        let opts = SelfUpdateOptions {
            repo: String::from(DEFAULT_GITHUB_REPO),
            current_version: String::from("0.2.0"),
            target_version: None,
            force: false,
            dry_run: true,
            install_dir: tmp.path().to_path_buf(),
        };
        let extractor = FakeExtractor { entries: vec![] };
        let verifier = StaticVerifier {
            expected_sig: "ab".repeat(64),
        };

        // 1. Missing signature_ed25519_hex is rejected when verifier is configured
        let mut unsigned_files = HashMap::new();
        unsigned_files.insert(
            format!("{base}/{}", target.delta_manifest_name()),
            base_manifest.to_json_pretty().into_bytes(),
        );
        let unsigned_transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files: unsigned_files,
        };
        let err = execute_self_update_with_verifier(
            &unsigned_transport,
            &extractor,
            target,
            &opts,
            Some(&verifier),
        )
        .expect_err("unsigned manifest must be rejected when verifier is configured");
        assert!(matches!(err, UpdateError::Signature(_)));

        // 2. Invalid signature is rejected
        let mut bad_manifest = base_manifest.clone();
        bad_manifest.signature_ed25519_hex = Some("cd".repeat(64));
        let mut bad_files = HashMap::new();
        bad_files.insert(
            format!("{base}/{}", target.delta_manifest_name()),
            bad_manifest.to_json_pretty().into_bytes(),
        );
        let bad_transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files: bad_files,
        };
        let err = execute_self_update_with_verifier(
            &bad_transport,
            &extractor,
            target,
            &opts,
            Some(&verifier),
        )
        .expect_err("invalid signature must be rejected");
        assert!(matches!(err, UpdateError::Signature(_)));

        // 3. Valid signature passes verification
        let mut good_manifest = base_manifest;
        good_manifest.signature_ed25519_hex = Some("ab".repeat(64));
        let mut good_files = HashMap::new();
        good_files.insert(
            format!("{base}/{}", target.delta_manifest_name()),
            good_manifest.to_json_pretty().into_bytes(),
        );
        let good_transport = FakeTransport {
            latest_tag: String::from("v0.3.0"),
            files: good_files,
        };
        let report = execute_self_update_with_verifier(
            &good_transport,
            &extractor,
            target,
            &opts,
            Some(&verifier),
        )
        .expect("valid signature must pass");
        assert_eq!(report.target_version, "0.3.0");
    }
}
