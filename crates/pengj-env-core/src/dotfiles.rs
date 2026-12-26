//! 声明式用户级 Dotfiles 增量对账引擎（`DotfileSync`，ADR-0009）。
//!
//! 负责将 `config.d/*.toml` 中的 `[[dotfiles]]` 声明与宿主机用户目录进行三方状态对账：
//! - 严格限定在 User 作用域运行，受管清单持久化于 `<user_state_dir>/dotfiles-manifest.json`；
//! - 支持 `symlink`（默认，适合纯静态手工维护文件）与 `copy`（适合会被应用原子重写的文件）两种模式；
//! - 通过记录上次落盘时的 `source_hash` 与 `target_hash` 实现三方对账，绝不在无 `--force` 时
//!   静默覆盖本机新改配置（`LocalModified` / `Conflict`），并提供 `collect` 命令将本机改动回写进配置仓；
//! - 所有文件系统副作用收口在 [`DotfileStore`] trait 边界之后，支持跨平台 CI 零副作用确定性测试（ADR-0005）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::expand_vars;
use crate::{CoreError, PlatformKind, current_platform};

/// 受管清单文件名（存放于当前用户的 `state_dir` 下，绝不跨用户混用）。
pub const DOTFILES_MANIFEST_FILENAME: &str = "dotfiles-manifest.json";
/// 受管清单格式版本号。
const MANIFEST_VERSION: u32 = 1;

/// 单个受管配置文件的落盘同步模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DotfileMode {
    /// 符号链接指向配置仓源文件（默认，原地编辑即生效，无需 `re-add`）。
    #[default]
    Symlink,
    /// 按内容拷贝落盘并由三方哈希对账保护（适合会被应用原子重写的配置文件）。
    Copy,
}

impl DotfileMode {
    /// 返回小写模式名称。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Symlink => "symlink",
            Self::Copy => "copy",
        }
    }
}

/// 合并并过滤后的单条受管 Dotfile 声明（尚未展开 `${VAR}` 路径）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfileSpec {
    /// 条目唯一标识（缺省时取规范化 `source` 路径）。
    pub id: String,
    /// 配置仓内的源文件路径（相对 `config_dir` 或绝对路径）。
    pub source: String,
    /// 宿主机目标文件路径（支持 `${HOME}` / `${DOCUMENTS}` / `${APPDATA}` 等变量）。
    pub target: String,
    /// 同步模式（`symlink` 或 `copy`）。
    #[serde(default)]
    pub mode: DotfileMode,
    /// 若为 `true`，当目标父目录不存在时静默跳过而非自动建目录。
    #[serde(default)]
    pub when_parent_exists: bool,
}

/// 聚合后的生效 `[dotfiles]` 配置集合。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DotfilesConfig {
    pub entries: Vec<DotfileSpec>,
}

impl DotfilesConfig {
    /// 判断是否未声明任何受管配置文件。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 单条受管文件的持久化对账记录（用于三方哈希判定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedDotfileRecord {
    pub id: String,
    pub source: PathBuf,
    pub target: PathBuf,
    pub mode: DotfileMode,
    /// 上次同步或回流时源文件的 SHA-256 十六进制摘要。
    pub source_hash: String,
    /// 上次同步或回流时目标文件的 SHA-256 十六进制摘要。
    pub target_hash: String,
}

/// 持久化于用户 `state_dir` 下的受管文件清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfileManifest {
    pub version: u32,
    pub entries: BTreeMap<String, ManagedDotfileRecord>,
}

impl Default for DotfileManifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            entries: BTreeMap::new(),
        }
    }
}

/// 宿主机目标路径当前探测到的实体状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetState {
    /// 目标路径不存在。
    Missing,
    /// 目标为普通文件（携带原始字节与 SHA-256 摘要）。
    File { bytes: Vec<u8>, hash: String },
    /// 目标为符号链接（携带链接目标路径与可读目标内容摘要）。
    Symlink {
        link_target: PathBuf,
        target_hash: Option<String>,
    },
    /// 目标为目录（拒绝覆盖目录）。
    Directory,
}

/// 单个受管条目的对账动作分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DotfileActionKind {
    /// 已完全一致，无需变更。
    Keep,
    /// 目标不存在，新建软链或拷贝。
    Create,
    /// 源已更新且目标未在本地被改写，安全快进更新。
    Update,
    /// 目标已存在且内容与源完全一致，直接纳管进清单而不改磁盘。
    Adopt,
    /// 目标已存在但未纳管且内容不同，先备份 `.bak` 再落盘。
    BackupAndWrite,
    /// 拷贝模式下源未变而本机目标被修改，默认保护不覆盖（建议 `collect` 或 `--force`）。
    LocalModified,
    /// 拷贝模式下源与目标同时偏离上次基线，默认保护不覆盖（需人工核对或 `--force`）。
    Conflict,
    /// 软链模式下目标被替换为普通文件或指向其他路径的链接，默认保护不覆盖（需 `--force`）。
    SymlinkReplaced,
    /// 配置启用 `when_parent_exists` 且父目录不存在，按预期跳过。
    SkipMissingParent,
    /// 配置仓源文件缺失，跳过并报错提示。
    MissingSource,
    /// 目标路径是目录，无法覆盖。
    TargetIsDirectory,
    /// 已从配置移除且开启 `--prune`，目标未被本地改动，安全清理。
    Prune,
    /// 已从配置移除且开启 `--prune`，但目标在本地被修改过，默认拒绝删除。
    PruneSkippedModified,
}

impl DotfileActionKind {
    /// 返回简短状态标签。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Create => "create",
            Self::Update => "update",
            Self::Adopt => "adopt",
            Self::BackupAndWrite => "backup_and_write",
            Self::LocalModified => "local_modified",
            Self::Conflict => "conflict",
            Self::SymlinkReplaced => "symlink_replaced",
            Self::SkipMissingParent => "skip_missing_parent",
            Self::MissingSource => "missing_source",
            Self::TargetIsDirectory => "target_is_directory",
            Self::Prune => "prune",
            Self::PruneSkippedModified => "prune_skipped_modified",
        }
    }

    /// 判断该状态是否属于需要用户关注的漂移或冲突。
    #[must_use]
    pub const fn is_attention_needed(self) -> bool {
        matches!(
            self,
            Self::LocalModified
                | Self::Conflict
                | Self::SymlinkReplaced
                | Self::MissingSource
                | Self::TargetIsDirectory
                | Self::PruneSkippedModified
        )
    }
}

/// 单条受管文件的对账计划或执行结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfileAction {
    pub id: String,
    pub source: PathBuf,
    pub target: PathBuf,
    pub mode: DotfileMode,
    pub kind: DotfileActionKind,
    pub reason: String,
    pub backup_path: Option<PathBuf>,
    pub applied: bool,
}

/// `plan_dotfiles_sync` 产出的完整对账计划（可直接用于 CLI 展示或 GUI 预览）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfilesPlan {
    pub manifest_path: PathBuf,
    pub actions: Vec<DotfileAction>,
}

/// `apply_dotfiles_sync` 产出的执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfilesSyncReport {
    pub dry_run: bool,
    pub force: bool,
    pub prune: bool,
    pub manifest_path: PathBuf,
    pub actions: Vec<DotfileAction>,
    pub applied_count: usize,
    pub kept_count: usize,
    pub skipped_count: usize,
    pub conflict_count: usize,
}

/// `collect_dotfiles` 产出的单条回流结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfileCollectItem {
    pub id: String,
    pub source: PathBuf,
    pub target: PathBuf,
    pub collected: bool,
    pub reason: String,
}

/// `collect_dotfiles` 产出的完整回流报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfilesCollectReport {
    pub dry_run: bool,
    pub manifest_path: PathBuf,
    pub items: Vec<DotfileCollectItem>,
    pub collected_count: usize,
}

/// 隔离真实文件系统副作用的平台存储 trait（ADR-0005）。
pub trait DotfileStore {
    /// 读取目标路径当前状态（不跟随目标本身软链以识别链接指向）。
    fn inspect_target(&self, path: &Path) -> Result<TargetState, CoreError>;

    /// 读取配置仓源文件内容；不存在时返回 `Ok(None)`。
    fn read_source(&self, path: &Path) -> Result<Option<Vec<u8>>, CoreError>;

    /// 判断路径的父目录当前是否存在。
    fn parent_exists(&self, path: &Path) -> bool;

    /// 写入普通文件（自动建父目录、清除只读属性并尽量原子替换）。
    fn write_file(&self, path: &Path, bytes: &[u8]) -> Result<(), CoreError>;

    /// 创建文件符号链接（自动建父目录，并在需要时替换旧目标）。
    fn create_symlink(&self, link_path: &Path, source_path: &Path) -> Result<(), CoreError>;

    /// 删除受管普通文件或符号链接。
    fn remove_file_or_link(&self, path: &Path) -> Result<(), CoreError>;

    /// 备份既有未纳管文件为 `<path>.bak`（若已存在则递增后缀，绝不覆盖旧备份）。
    fn backup_file(&self, path: &Path) -> Result<PathBuf, CoreError>;

    /// 读取持久化受管清单；不存在时返回空清单。
    fn load_manifest(&self, path: &Path) -> Result<DotfileManifest, CoreError>;

    /// 原子保存受管清单。
    fn save_manifest(&self, path: &Path, manifest: &DotfileManifest) -> Result<(), CoreError>;
}

/// 面向真实操作系统的默认 [`DotfileStore`] 实现。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDotfileStore;

impl SystemDotfileStore {
    /// 构造默认宿主机存储实例。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl DotfileStore for SystemDotfileStore {
    fn inspect_target(&self, path: &Path) -> Result<TargetState, CoreError> {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(TargetState::Missing);
            }
            Err(err) => return Err(CoreError::Io(err)),
        };

        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(path)?;
            let target_hash = fs::read(path).ok().map(|b| sha256_hex(&b));
            return Ok(TargetState::Symlink {
                link_target,
                target_hash,
            });
        }

        if meta.is_dir() {
            return Ok(TargetState::Directory);
        }

        let bytes = fs::read(path)?;
        let hash = sha256_hex(&bytes);
        Ok(TargetState::File { bytes, hash })
    }

    fn read_source(&self, path: &Path) -> Result<Option<Vec<u8>>, CoreError> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    fn parent_exists(&self, path: &Path) -> bool {
        path.parent().is_some_and(Path::is_dir)
    }

    fn write_file(&self, path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        // 若目标原为软链，先移除软链再写新文件，避免穿透写入软链指向的源文件
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() {
                fs::remove_file(path)?;
            } else if meta.permissions().readonly() {
                make_file_writable(path, &meta)?;
            }
        }

        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dotfile");
        let tmp_path = parent.join(format!(".{file_name}.pengj-env.tmp"));
        fs::write(&tmp_path, bytes)?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            // Windows 上若目标仍存在且 rename 受限，回退为移除后重命名
            if path.exists() {
                let _ = fs::remove_file(path);
                fs::rename(&tmp_path, path).map_err(|_| CoreError::Io(err))?;
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(CoreError::Io(err));
            }
        }
        Ok(())
    }

    fn create_symlink(&self, link_path: &Path, source_path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = link_path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Ok(meta) = fs::symlink_metadata(link_path) {
            if meta.permissions().readonly() && !meta.file_type().is_symlink() {
                let _ = make_file_writable(link_path, &meta);
            }
            fs::remove_file(link_path)?;
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(source_path, link_path)?;
            Ok(())
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(source_path, link_path).map_err(|err| {
                CoreError::Process(format!(
                    "failed to create symlink `{}` -> `{}`: {err} (enable Windows Developer Mode, run elevated, or switch entry mode to `copy`)",
                    link_path.display(),
                    source_path.display()
                ))
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (link_path, source_path);
            Err(CoreError::Process(String::from(
                "symlinks are not supported on this platform",
            )))
        }
    }

    fn remove_file_or_link(&self, path: &Path) -> Result<(), CoreError> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.permissions().readonly() && !meta.file_type().is_symlink() {
                    let _ = make_file_writable(path, &meta);
                }
                fs::remove_file(path)?;
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    fn backup_file(&self, path: &Path) -> Result<PathBuf, CoreError> {
        let mut candidate = append_backup_suffix(path, None);
        let mut index: u32 = 1;
        while candidate.exists() || fs::symlink_metadata(&candidate).is_ok() {
            candidate = append_backup_suffix(path, Some(index));
            index = index.saturating_add(1);
        }
        fs::copy(path, &candidate)?;
        Ok(candidate)
    }

    fn load_manifest(&self, path: &Path) -> Result<DotfileManifest, CoreError> {
        match fs::read_to_string(path) {
            Ok(raw) => Ok(serde_json::from_str(&raw)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(DotfileManifest::default())
            }
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    fn save_manifest(&self, path: &Path, manifest: &DotfileManifest) -> Result<(), CoreError> {
        let json = serde_json::to_string_pretty(manifest)?;
        self.write_file(path, json.as_bytes())
    }
}

/// 安全地为只读文件补充当前所有者写权限（Unix 避免 `set_readonly(false)` 放大到全局可写）。
fn make_file_writable(path: &Path, meta: &fs::Metadata) -> Result<(), CoreError> {
    let mut perms = meta.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perms.set_mode(perms.mode() | 0o200);
    }
    #[cfg(not(unix))]
    {
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
    }
    fs::set_permissions(path, perms)?;
    Ok(())
}

/// 生成不覆盖既有备份文件的 `.bak` 路径。
fn append_backup_suffix(path: &Path, index: Option<u32>) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    match index {
        None => os.push(".bak"),
        Some(n) => os.push(format!(".bak.{n}")),
    }
    PathBuf::from(os)
}

/// 规范化展开后的单条配置路径。
struct ResolvedEntry {
    id: String,
    source: PathBuf,
    target: PathBuf,
    mode: DotfileMode,
    when_parent_exists: bool,
}

/// 将单条 [`DotfileSpec`] 展开为绝对源路径与目标路径。
fn resolve_entry(
    spec: &DotfileSpec,
    expansion_vars: &BTreeMap<String, String>,
    config_dir: &Path,
) -> Result<ResolvedEntry, CoreError> {
    let raw_source = expand_vars(&spec.source, expansion_vars)?;
    let source_path = PathBuf::from(&raw_source);
    let source = if source_path.is_absolute() {
        source_path
    } else {
        config_dir.join(source_path)
    };

    let raw_target = expand_vars(&spec.target, expansion_vars)?;
    let target = expand_leading_tilde(&raw_target, expansion_vars);

    Ok(ResolvedEntry {
        id: spec.id.clone(),
        source,
        target,
        mode: spec.mode,
        when_parent_exists: spec.when_parent_exists,
    })
}

/// 支持 `~/...` 与 `~\...` 简写展开为 `${HOME}` 下的路径。
fn expand_leading_tilde(raw: &str, vars: &BTreeMap<String, String>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\"))
        && let Some(home) = vars.get("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

/// 判断软链指向是否等价于期望的源路径（兼容相对软链、Windows `\\?\` 前缀与大小写）。
fn symlink_points_to(link_path: &Path, link_target: &Path, expected_source: &Path) -> bool {
    let resolved_link = if link_target.is_absolute() {
        link_target.to_path_buf()
    } else if let Some(parent) = link_path.parent() {
        parent.join(link_target)
    } else {
        link_target.to_path_buf()
    };

    if normalize_path_for_compare(&resolved_link) == normalize_path_for_compare(expected_source) {
        return true;
    }

    // 若磁盘上两侧均可 canonicalize，再做一次权威比对
    match (
        fs::canonicalize(&resolved_link),
        fs::canonicalize(expected_source),
    ) {
        (Ok(a), Ok(b)) => normalize_path_for_compare(&a) == normalize_path_for_compare(&b),
        _ => false,
    }
}

/// 规范化路径字符串用于跨平台等价比较。
fn normalize_path_for_compare(path: &Path) -> String {
    let mut s = path.to_string_lossy().into_owned();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_owned();
    }
    s = s.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if current_platform() == PlatformKind::Windows {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// 计算对账计划（无任何磁盘写入，支持 `status` 与 `sync --dry-run` 复用）。
pub fn plan_dotfiles_sync(
    config: &DotfilesConfig,
    expansion_vars: &BTreeMap<String, String>,
    config_dir: &Path,
    state_dir: &Path,
    force: bool,
    prune: bool,
    store: &dyn DotfileStore,
) -> Result<DotfilesPlan, CoreError> {
    let manifest_path = state_dir.join(DOTFILES_MANIFEST_FILENAME);
    let manifest = store.load_manifest(&manifest_path)?;
    let mut actions = Vec::new();
    let mut active_ids = std::collections::BTreeSet::new();

    for spec in &config.entries {
        let entry = resolve_entry(spec, expansion_vars, config_dir)?;
        active_ids.insert(entry.id.clone());

        if entry.when_parent_exists && !store.parent_exists(&entry.target) {
            actions.push(DotfileAction {
                id: entry.id,
                source: entry.source,
                target: entry.target,
                mode: entry.mode,
                kind: DotfileActionKind::SkipMissingParent,
                reason: String::from("target parent directory does not exist"),
                backup_path: None,
                applied: false,
            });
            continue;
        }

        let Some(source_bytes) = store.read_source(&entry.source)? else {
            actions.push(DotfileAction {
                id: entry.id,
                source: entry.source,
                target: entry.target,
                mode: entry.mode,
                kind: DotfileActionKind::MissingSource,
                reason: String::from("source file does not exist in config directory"),
                backup_path: None,
                applied: false,
            });
            continue;
        };
        let source_hash = sha256_hex(&source_bytes);
        let target_state = store.inspect_target(&entry.target)?;
        let prev = manifest.entries.get(&entry.id);

        let (kind, reason) = classify_entry(&entry, &source_hash, &target_state, prev, force);

        actions.push(DotfileAction {
            id: entry.id,
            source: entry.source,
            target: entry.target,
            mode: entry.mode,
            kind,
            reason,
            backup_path: None,
            applied: false,
        });
    }

    // 处理已从配置中移除的旧受管条目
    if prune {
        for (id, rec) in &manifest.entries {
            if active_ids.contains(id) {
                continue;
            }
            let target_state = store.inspect_target(&rec.target)?;
            match target_state {
                TargetState::Missing => {
                    actions.push(DotfileAction {
                        id: id.clone(),
                        source: rec.source.clone(),
                        target: rec.target.clone(),
                        mode: rec.mode,
                        kind: DotfileActionKind::Prune,
                        reason: String::from(
                            "removed from config (target already missing; clean manifest)",
                        ),
                        backup_path: None,
                        applied: false,
                    });
                }
                TargetState::Symlink { link_target, .. }
                    if symlink_points_to(&rec.target, &link_target, &rec.source) || force =>
                {
                    actions.push(DotfileAction {
                        id: id.clone(),
                        source: rec.source.clone(),
                        target: rec.target.clone(),
                        mode: rec.mode,
                        kind: DotfileActionKind::Prune,
                        reason: String::from("removed from config; remove managed symlink"),
                        backup_path: None,
                        applied: false,
                    });
                }
                TargetState::File { hash, .. } if hash == rec.target_hash || force => {
                    actions.push(DotfileAction {
                        id: id.clone(),
                        source: rec.source.clone(),
                        target: rec.target.clone(),
                        mode: rec.mode,
                        kind: DotfileActionKind::Prune,
                        reason: String::from("removed from config; remove unmodified managed file"),
                        backup_path: None,
                        applied: false,
                    });
                }
                _ => {
                    actions.push(DotfileAction {
                        id: id.clone(),
                        source: rec.source.clone(),
                        target: rec.target.clone(),
                        mode: rec.mode,
                        kind: DotfileActionKind::PruneSkippedModified,
                        reason: String::from("removed from config, but target was modified locally (use --force to remove)"),
                        backup_path: None,
                        applied: false,
                    });
                }
            }
        }
    }

    Ok(DotfilesPlan {
        manifest_path,
        actions,
    })
}

/// 对单个条目执行三方哈希分类判定。
fn classify_entry(
    entry: &ResolvedEntry,
    source_hash: &str,
    target_state: &TargetState,
    prev: Option<&ManagedDotfileRecord>,
    force: bool,
) -> (DotfileActionKind, String) {
    match target_state {
        TargetState::Directory => (
            DotfileActionKind::TargetIsDirectory,
            String::from("target path is a directory; refusing to overwrite"),
        ),
        TargetState::Missing => (
            DotfileActionKind::Create,
            format!("target missing; create {}", entry.mode.as_str()),
        ),
        TargetState::Symlink {
            link_target,
            target_hash,
        } => match entry.mode {
            DotfileMode::Symlink => {
                if symlink_points_to(&entry.target, link_target, &entry.source) {
                    (
                        DotfileActionKind::Keep,
                        String::from("symlink already points to source"),
                    )
                } else if force {
                    (
                        DotfileActionKind::Update,
                        String::from("relink symlink to source (--force)"),
                    )
                } else {
                    (
                        DotfileActionKind::SymlinkReplaced,
                        format!(
                            "symlink points to `{}` instead of source (use --force to relink)",
                            link_target.display()
                        ),
                    )
                }
            }
            DotfileMode::Copy => {
                if target_hash.as_deref() == Some(source_hash) && prev.is_some() {
                    (
                        DotfileActionKind::Update,
                        String::from("replace symlink with managed copy"),
                    )
                } else if force {
                    (
                        DotfileActionKind::Update,
                        String::from("replace symlink with copy (--force)"),
                    )
                } else {
                    (
                        DotfileActionKind::BackupAndWrite,
                        String::from("target is an unmanaged symlink; replace with copy"),
                    )
                }
            }
        },
        TargetState::File { hash, .. } => match entry.mode {
            DotfileMode::Symlink => {
                if hash == source_hash && prev.is_none() {
                    (
                        DotfileActionKind::BackupAndWrite,
                        String::from("unmanaged file has identical content; back up and link"),
                    )
                } else if prev.is_some() {
                    if force {
                        (
                            DotfileActionKind::BackupAndWrite,
                            String::from(
                                "managed symlink was replaced by file; back up and relink (--force)",
                            ),
                        )
                    } else {
                        (
                            DotfileActionKind::SymlinkReplaced,
                            String::from(
                                "managed symlink was replaced by a regular file (use `collect` or `--force`)",
                            ),
                        )
                    }
                } else {
                    (
                        DotfileActionKind::BackupAndWrite,
                        String::from(
                            "existing unmanaged file differs; back up to .bak and create symlink",
                        ),
                    )
                }
            }
            DotfileMode::Copy => {
                if hash == source_hash {
                    if prev.is_some() {
                        (
                            DotfileActionKind::Keep,
                            String::from("target file matches source"),
                        )
                    } else {
                        (
                            DotfileActionKind::Adopt,
                            String::from(
                                "existing file already matches source; adopt into manifest",
                            ),
                        )
                    }
                } else if let Some(record) = prev {
                    let source_changed = record.source_hash != source_hash;
                    let target_changed = record.target_hash != *hash;
                    match (source_changed, target_changed) {
                        (true, false) => (
                            DotfileActionKind::Update,
                            String::from("source updated and target is clean; fast-forward copy"),
                        ),
                        (false, true) => {
                            if force {
                                (
                                    DotfileActionKind::BackupAndWrite,
                                    String::from(
                                        "target modified locally; back up and overwrite (--force)",
                                    ),
                                )
                            } else {
                                (
                                    DotfileActionKind::LocalModified,
                                    String::from(
                                        "target modified locally since last sync (run `dotfiles collect` to save back, or `--force` to overwrite)",
                                    ),
                                )
                            }
                        }
                        (true, true) => {
                            if force {
                                (
                                    DotfileActionKind::BackupAndWrite,
                                    String::from(
                                        "both source and target changed; back up and overwrite (--force)",
                                    ),
                                )
                            } else {
                                (
                                    DotfileActionKind::Conflict,
                                    String::from(
                                        "both source and target changed since last sync (run `dotfiles collect` or `--force`)",
                                    ),
                                )
                            }
                        }
                        (false, false) => {
                            // 理论上 hash != source_hash 时不会走到此分支，保守按冲突处理
                            (
                                DotfileActionKind::Conflict,
                                String::from("target differs from source; manual review required"),
                            )
                        }
                    }
                } else {
                    (
                        DotfileActionKind::BackupAndWrite,
                        String::from("existing unmanaged file differs; back up to .bak and copy"),
                    )
                }
            }
        },
    }
}

/// 执行声明式 Dotfiles 增量同步（支持 `--dry-run` / `--force` / `--prune`）。
#[allow(clippy::too_many_arguments)]
pub fn apply_dotfiles_sync(
    config: &DotfilesConfig,
    expansion_vars: &BTreeMap<String, String>,
    config_dir: &Path,
    state_dir: &Path,
    dry_run: bool,
    force: bool,
    prune: bool,
    store: &dyn DotfileStore,
) -> Result<DotfilesSyncReport, CoreError> {
    let plan = plan_dotfiles_sync(
        config,
        expansion_vars,
        config_dir,
        state_dir,
        force,
        prune,
        store,
    )?;
    let mut manifest = store.load_manifest(&plan.manifest_path)?;
    let mut manifest_dirty = false;

    let mut applied_count = 0usize;
    let mut kept_count = 0usize;
    let mut skipped_count = 0usize;
    let mut conflict_count = 0usize;
    let mut final_actions = Vec::with_capacity(plan.actions.len());

    for mut action in plan.actions {
        match action.kind {
            DotfileActionKind::Keep => {
                kept_count += 1;
                // 若磁盘已是正确 symlink 但清单尚未记录，顺手补齐清单
                if !dry_run
                    && !manifest.entries.contains_key(&action.id)
                    && let Some(bytes) = store.read_source(&action.source)?
                {
                    let hash = sha256_hex(&bytes);
                    manifest.entries.insert(
                        action.id.clone(),
                        ManagedDotfileRecord {
                            id: action.id.clone(),
                            source: action.source.clone(),
                            target: action.target.clone(),
                            mode: action.mode,
                            source_hash: hash.clone(),
                            target_hash: hash,
                        },
                    );
                    manifest_dirty = true;
                }
            }
            DotfileActionKind::SkipMissingParent => {
                skipped_count += 1;
            }
            DotfileActionKind::LocalModified
            | DotfileActionKind::Conflict
            | DotfileActionKind::SymlinkReplaced
            | DotfileActionKind::MissingSource
            | DotfileActionKind::TargetIsDirectory
            | DotfileActionKind::PruneSkippedModified => {
                conflict_count += 1;
            }
            DotfileActionKind::Adopt => {
                if !dry_run {
                    if let Some(bytes) = store.read_source(&action.source)? {
                        let hash = sha256_hex(&bytes);
                        manifest.entries.insert(
                            action.id.clone(),
                            ManagedDotfileRecord {
                                id: action.id.clone(),
                                source: action.source.clone(),
                                target: action.target.clone(),
                                mode: action.mode,
                                source_hash: hash.clone(),
                                target_hash: hash,
                            },
                        );
                        manifest_dirty = true;
                    }
                    action.applied = true;
                }
                applied_count += 1;
            }
            DotfileActionKind::Create
            | DotfileActionKind::Update
            | DotfileActionKind::BackupAndWrite => {
                if !dry_run {
                    if action.kind == DotfileActionKind::BackupAndWrite {
                        let target_state = store.inspect_target(&action.target)?;
                        if matches!(target_state, TargetState::File { .. }) {
                            let backup = store.backup_file(&action.target)?;
                            action.backup_path = Some(backup);
                        }
                    }

                    let bytes = store.read_source(&action.source)?.ok_or_else(|| {
                        CoreError::Process(format!(
                            "source disappeared during sync: {}",
                            action.source.display()
                        ))
                    })?;
                    let hash = sha256_hex(&bytes);

                    match action.mode {
                        DotfileMode::Symlink => {
                            store.create_symlink(&action.target, &action.source)?;
                        }
                        DotfileMode::Copy => {
                            store.write_file(&action.target, &bytes)?;
                        }
                    }

                    manifest.entries.insert(
                        action.id.clone(),
                        ManagedDotfileRecord {
                            id: action.id.clone(),
                            source: action.source.clone(),
                            target: action.target.clone(),
                            mode: action.mode,
                            source_hash: hash.clone(),
                            target_hash: hash,
                        },
                    );
                    manifest_dirty = true;
                    action.applied = true;
                }
                applied_count += 1;
            }
            DotfileActionKind::Prune => {
                if !dry_run {
                    store.remove_file_or_link(&action.target)?;
                    manifest.entries.remove(&action.id);
                    manifest_dirty = true;
                    action.applied = true;
                }
                applied_count += 1;
            }
        }
        final_actions.push(action);
    }

    if !dry_run && manifest_dirty {
        store.save_manifest(&plan.manifest_path, &manifest)?;
    }

    Ok(DotfilesSyncReport {
        dry_run,
        force,
        prune,
        manifest_path: plan.manifest_path,
        actions: final_actions,
        applied_count,
        kept_count,
        skipped_count,
        conflict_count,
    })
}

/// 将本机目标文件的改动回流写回配置仓（适用于 `copy` 模式或被软件替换为普通文件的条目）。
pub fn collect_dotfiles(
    config: &DotfilesConfig,
    expansion_vars: &BTreeMap<String, String>,
    config_dir: &Path,
    state_dir: &Path,
    filter_id: Option<&str>,
    dry_run: bool,
    store: &dyn DotfileStore,
) -> Result<DotfilesCollectReport, CoreError> {
    let manifest_path = state_dir.join(DOTFILES_MANIFEST_FILENAME);
    let mut manifest = store.load_manifest(&manifest_path)?;
    let mut manifest_dirty = false;
    let mut items = Vec::new();
    let mut collected_count = 0usize;
    let mut matched_filter = false;

    for spec in &config.entries {
        if let Some(wanted) = filter_id {
            if spec.id != wanted {
                continue;
            }
            matched_filter = true;
        }
        let entry = resolve_entry(spec, expansion_vars, config_dir)?;
        let target_state = store.inspect_target(&entry.target)?;

        match target_state {
            TargetState::File { bytes, hash } => {
                let source_hash = store.read_source(&entry.source)?.map(|b| sha256_hex(&b));
                if source_hash.as_deref() == Some(hash.as_str()) {
                    items.push(DotfileCollectItem {
                        id: entry.id,
                        source: entry.source,
                        target: entry.target,
                        collected: false,
                        reason: String::from("already matches source"),
                    });
                    continue;
                }

                if !dry_run {
                    store.write_file(&entry.source, &bytes)?;
                    manifest.entries.insert(
                        entry.id.clone(),
                        ManagedDotfileRecord {
                            id: entry.id.clone(),
                            source: entry.source.clone(),
                            target: entry.target.clone(),
                            mode: entry.mode,
                            source_hash: hash.clone(),
                            target_hash: hash,
                        },
                    );
                    manifest_dirty = true;
                }
                collected_count += 1;
                items.push(DotfileCollectItem {
                    id: entry.id,
                    source: entry.source,
                    target: entry.target,
                    collected: !dry_run,
                    reason: if dry_run {
                        String::from("would collect local changes into config repo")
                    } else {
                        String::from("collected local changes into config repo")
                    },
                });
            }
            TargetState::Symlink { .. } => {
                items.push(DotfileCollectItem {
                    id: entry.id,
                    source: entry.source,
                    target: entry.target,
                    collected: false,
                    reason: String::from("target is a symlink (edits already live in config repo)"),
                });
            }
            TargetState::Missing => {
                items.push(DotfileCollectItem {
                    id: entry.id,
                    source: entry.source,
                    target: entry.target,
                    collected: false,
                    reason: String::from("target file does not exist"),
                });
            }
            TargetState::Directory => {
                items.push(DotfileCollectItem {
                    id: entry.id,
                    source: entry.source,
                    target: entry.target,
                    collected: false,
                    reason: String::from("target path is a directory"),
                });
            }
        }
    }

    if let Some(wanted) = filter_id
        && !matched_filter
    {
        return Err(CoreError::Process(format!(
            "dotfile entry not found in active config: {wanted}"
        )));
    }

    if !dry_run && manifest_dirty {
        store.save_manifest(&manifest_path, &manifest)?;
    }

    Ok(DotfilesCollectReport {
        dry_run,
        manifest_path,
        items,
        collected_count,
    })
}

/// 纯 Rust 零依赖 SHA-256 摘要（FIPS 180-4），返回 64 位小写十六进制字符串。
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sha256_matches_fips_test_vectors() {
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
    fn copy_mode_three_way_reconciliation_protects_local_edits_and_supports_collect() {
        let tmp = tempdir().expect("tempdir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        let home_dir = tmp.path().join("home");
        fs::create_dir_all(cfg_dir.join("dotfiles")).expect("mkdir cfg");
        fs::create_dir_all(&home_dir).expect("mkdir home");
        let source = cfg_dir.join("dotfiles/settings.json");
        let target = home_dir.join("settings.json");
        fs::write(&source, r#"{"fontSize": 12}"#).expect("write source");

        let mut vars = BTreeMap::new();
        vars.insert(
            String::from("HOME"),
            home_dir.to_string_lossy().into_owned(),
        );
        let cfg = DotfilesConfig {
            entries: vec![DotfileSpec {
                id: String::from("wt-settings"),
                source: String::from("dotfiles/settings.json"),
                target: String::from("${HOME}/settings.json"),
                mode: DotfileMode::Copy,
                when_parent_exists: false,
            }],
        };
        let store = SystemDotfileStore::new();

        // 1. 首次同步：Create
        let first = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("first sync");
        assert_eq!(first.applied_count, 1);
        assert_eq!(first.actions[0].kind, DotfileActionKind::Create);
        assert_eq!(
            fs::read_to_string(&target).expect("read target"),
            r#"{"fontSize": 12}"#
        );

        // 2. 再次同步：Keep
        let second = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("second sync");
        assert_eq!(second.kept_count, 1);
        assert_eq!(second.actions[0].kind, DotfileActionKind::Keep);

        // 3. 源更新而本机未改：安全快进 Update
        fs::write(&source, r#"{"fontSize": 13}"#).expect("update source");
        let third = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("third sync");
        assert_eq!(third.applied_count, 1);
        assert_eq!(third.actions[0].kind, DotfileActionKind::Update);
        assert_eq!(
            fs::read_to_string(&target).expect("read target"),
            r#"{"fontSize": 13}"#
        );

        // 4. 本机被软件改写而源未变：必须保护为 LocalModified，绝不覆盖
        fs::write(&target, r#"{"fontSize": 16}"#).expect("local edit");
        let fourth = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("fourth sync");
        assert_eq!(fourth.conflict_count, 1);
        assert_eq!(fourth.actions[0].kind, DotfileActionKind::LocalModified);
        assert_eq!(
            fs::read_to_string(&target).expect("preserved"),
            r#"{"fontSize": 16}"#
        );

        // 5. collect 回流：把本机改动写回配置仓并刷新 manifest
        let collected = collect_dotfiles(
            &cfg,
            &vars,
            &cfg_dir,
            &state_dir,
            Some("wt-settings"),
            false,
            &store,
        )
        .expect("collect");
        assert_eq!(collected.collected_count, 1);
        assert_eq!(
            fs::read_to_string(&source).expect("collected source"),
            r#"{"fontSize": 16}"#
        );

        // 6. 回流后再次同步：Keep
        let fifth = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("fifth sync");
        assert_eq!(fifth.kept_count, 1);

        // 7. 两侧同时改动：Conflict，加 --force 才备份并覆盖
        fs::write(&source, r#"{"fontSize": 18}"#).expect("src edit");
        fs::write(&target, r#"{"fontSize": 20}"#).expect("tgt edit");
        let conflict = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("conflict");
        assert_eq!(conflict.actions[0].kind, DotfileActionKind::Conflict);
        assert_eq!(
            fs::read_to_string(&target).expect("still local"),
            r#"{"fontSize": 20}"#
        );

        let forced = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, true, false, &store,
        )
        .expect("forced");
        assert_eq!(forced.applied_count, 1);
        assert_eq!(forced.actions[0].kind, DotfileActionKind::BackupAndWrite);
        let bak = forced.actions[0].backup_path.as_ref().expect("backup path");
        assert_eq!(
            fs::read_to_string(bak).expect("bak content"),
            r#"{"fontSize": 20}"#
        );
        assert_eq!(
            fs::read_to_string(&target).expect("forced content"),
            r#"{"fontSize": 18}"#
        );
    }

    #[test]
    fn symlink_mode_backs_up_unmanaged_file_and_skips_missing_parent_and_prunes_safely() {
        let tmp = tempdir().expect("tempdir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        let home_dir = tmp.path().join("home");
        fs::create_dir_all(cfg_dir.join("dotfiles")).expect("mkdir cfg");
        fs::create_dir_all(&home_dir).expect("mkdir home");
        let source = cfg_dir.join("dotfiles/Script.js");
        let target = home_dir.join("Script.js");
        fs::write(&source, "// new script\n").expect("write source");
        fs::write(&target, "// old unmanaged\n").expect("write unmanaged");

        let mut vars = BTreeMap::new();
        vars.insert(
            String::from("HOME"),
            home_dir.to_string_lossy().into_owned(),
        );
        let cfg = DotfilesConfig {
            entries: vec![
                DotfileSpec {
                    id: String::from("clash-script"),
                    source: String::from("dotfiles/Script.js"),
                    target: String::from("${HOME}/Script.js"),
                    mode: DotfileMode::Symlink,
                    when_parent_exists: false,
                },
                DotfileSpec {
                    id: String::from("optional-app"),
                    source: String::from("dotfiles/Script.js"),
                    target: String::from("${HOME}/nonexistent-app/Script.js"),
                    mode: DotfileMode::Copy,
                    when_parent_exists: true,
                },
            ],
        };
        let store = SystemDotfileStore::new();

        let report = apply_dotfiles_sync(
            &cfg, &vars, &cfg_dir, &state_dir, false, false, false, &store,
        )
        .expect("sync");
        assert_eq!(report.applied_count, 1);
        assert_eq!(report.skipped_count, 1);
        assert_eq!(report.actions[0].kind, DotfileActionKind::BackupAndWrite);
        assert!(report.actions[0].backup_path.is_some());
        assert_eq!(report.actions[1].kind, DotfileActionKind::SkipMissingParent);
        assert!(
            fs::symlink_metadata(&target)
                .expect("meta")
                .file_type()
                .is_symlink()
        );

        // 从配置移除后开启 --prune，安全移除受管软链
        let empty = DotfilesConfig::default();
        let pruned = apply_dotfiles_sync(
            &empty, &vars, &cfg_dir, &state_dir, false, false, true, &store,
        )
        .expect("prune");
        assert_eq!(pruned.applied_count, 1);
        assert_eq!(pruned.actions[0].kind, DotfileActionKind::Prune);
        assert!(fs::symlink_metadata(&target).is_err());
    }
}
