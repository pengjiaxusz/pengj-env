//! 主程序启发式发现（`AppDiscovery`）与 Manifest 增量启动器同步引擎（`ShimSync`，ADR-0008）。
//!
//! 彻底淘汰分散的 `exe_list.txt` / `exe_white_list.txt` / `exe_startup_list.txt` 中间名单
//! 与每次暴力清空重建 `_Shims` 的做法：
//! - `AppDiscovery` 结合纯 Rust PE 子系统/图标特征、规范化目录名相似度、路径深度、体积信号
//!   与声明式 `pin` / `ignore` / `extra` 覆盖自动锁定主程序并输出可解释评分；
//! - `ShimSync` 基于 `<state_dir>/shims-manifest.json` 计算最小增量 `DiffReconcile`
//!   （Create / Update / Remove / Keep），绝不误删用户在 `_Shims` 目录手工放入的其他文件。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::expand_vars;
use crate::pe_inspect::{PeMachine, PeSubsystem, inspect_pe_file};
use crate::{CoreError, PlatformKind, current_platform};

/// 判定为“程序文件夹”的特征文件扩展名。
const PROGRAM_FILE_EXTS: &[&str] = &[
    "exe", "ahk", "ahk2", "dll", "bat", "cmd", "msi", "lnk", "py", "sh", "appimage",
];
/// 判定为“程序文件夹”的特征子目录名（小写）。
const PROGRAM_SUBFOLDERS: &[&str] = &["release", "build", "bin"];
/// 扫描主程序时自动跳过的噪音子目录（小写）。
const SKIP_SUBDIRS: &[&str] = &[
    "site-packages",
    "lib",
    "resources",
    "jbr",
    "plugins",
    "clang",
    "cmake",
    "mingw",
    "ninja",
    "help",
    "shared",
    "system",
    "misc",
    "data",
    "tools",
    "required",
    "locales",
    "swiftshader",
    "cache",
    "temp",
    "__pycache__",
    ".git",
];
/// 明确排除的辅助/卸载可执行文件名片段（小写）。
const HARD_EXCLUDED_STEMS: &[&str] = &[
    "unins000",
    "unins001",
    "crashpad_handler",
    "crashreporter",
    "notification_helper",
    "elevation_service",
];
/// 启发式降权的辅助/安装关键词（小写）。
const PENALTY_NAME_KEYWORDS: &[&str] = &[
    "uninstall",
    "setup",
    "update",
    "updater",
    "crash",
    "helper",
    "service",
    "install",
    "utility",
    "asset",
    "tool",
    "gsudo",
    "elevat",
    "daemon",
    "console",
];
/// 启发式降权的辅助路径词（小写）。
const PENALTY_PATH_SEGMENTS: &[&str] = &["utility", "tools", "assets", "helpers", "redist"];

/// 受管启动器输出类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LauncherType {
    /// Windows `.lnk` 原生快捷方式（Windows 默认）。
    Lnk,
    /// Windows `.cmd` 批处理封装。
    Cmd,
    /// Windows `.ps1` PowerShell 封装。
    Ps1,
    /// Windows `.vbs` 无弹窗脚本封装。
    Vbs,
    /// 符号链接（Windows `.exe` symlink 或 Linux 无扩展名 symlink）。
    Symlink,
    /// Linux POSIX shell wrapper（Linux 默认）。
    Wrapper,
}

impl LauncherType {
    /// 返回目标平台下的默认启动器类型。
    #[must_use]
    pub const fn default_for(platform: PlatformKind) -> Self {
        match platform {
            PlatformKind::Windows => Self::Lnk,
            PlatformKind::Linux | PlatformKind::Other => Self::Wrapper,
        }
    }

    /// 返回该启动器对应的文件扩展名（无扩展名时返回 `None`）。
    #[must_use]
    pub const fn extension(self, platform: PlatformKind) -> Option<&'static str> {
        match self {
            Self::Lnk => Some("lnk"),
            Self::Cmd => Some("cmd"),
            Self::Ps1 => Some("ps1"),
            Self::Vbs => Some("vbs"),
            Self::Symlink => match platform {
                PlatformKind::Windows => Some("exe"),
                PlatformKind::Linux | PlatformKind::Other => None,
            },
            Self::Wrapper => None,
        }
    }

    /// 拼装给定启动器逻辑名对应的最终文件名。
    #[must_use]
    pub fn file_name(self, stem: &str, platform: PlatformKind) -> String {
        match self.extension(platform) {
            Some(ext) => format!("{stem}.{ext}"),
            None => stem.to_string(),
        }
    }
}

/// 合并后的生效 `[shims]` 声明式配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShimsConfig {
    /// 需要自动扫描的便携软件根目录列表（支持 `%VAR%` / `${VAR}` 展开）。
    pub roots: Vec<String>,
    /// 启动器输出目录（留空时 Windows 默认 `<first_root>/_Shims`，Linux 默认 `~/.local/bin`）。
    pub output_dir: Option<String>,
    /// 启动器输出类型（留空时按平台自动选择默认类型）。
    pub launcher_type: Option<LauncherType>,
    /// Windows：若开始菜单已存在指向同一目标的 `.lnk`，则跳过生成（默认 `true`）。
    pub skip_existing_start_menu: bool,
    /// Windows：是否将受管启动器增量同步至用户开始菜单 `Programs/_Shims`（默认 `true`）。
    pub sync_start_menu: bool,
    /// Windows（opt-in，默认空）：同步至 `Start Menu/Programs/Startup` 的启动器逻辑名列表。
    pub startup_apps: Vec<String>,
    /// 扫描时忽略的目录名列表（不区分大小写）。
    pub ignore: Vec<String>,
    /// 纠偏固定映射：`<文件夹名> -> <相对或绝对主程序路径>`。
    pub pin: BTreeMap<String, String>,
    /// 手动补充扫描范围外的独立可执行文件：`<启动器逻辑名> -> <可执行文件路径>`。
    pub extra: BTreeMap<String, String>,
}

impl Default for ShimsConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            output_dir: None,
            launcher_type: None,
            skip_existing_start_menu: true,
            sync_start_menu: true,
            startup_apps: Vec::new(),
            ignore: Vec::new(),
            pin: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl ShimsConfig {
    /// 判断 `[shims]` 配置是否未声明任何扫描根或额外入口。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.extra.is_empty()
    }
}

/// 单个候选可执行文件的启发式打分明细。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateScore {
    pub path: PathBuf,
    pub total: i32,
    pub reasons: Vec<String>,
}

/// 单个应用目录的 `AppDiscovery` 发现结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredApp {
    /// 归一化后的启动器逻辑名（不含扩展名）。
    pub shim_name: String,
    /// 所属程序目录（`extra` 条目为其父目录）。
    pub app_folder: PathBuf,
    /// 选中的主可执行文件绝对路径。
    pub executable: PathBuf,
    /// 是否由 `pin` / `extra` 显式声明。
    pub explicit: bool,
    /// 选中项得分与依据。
    pub score: i32,
    pub reasons: Vec<String>,
    /// 次优候选列表（便于 `--explain` 与 GUI 诊断微调）。
    pub runner_ups: Vec<CandidateScore>,
}

/// 完整扫描报告（`pengj-env shims scan` 输出载体）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub roots: Vec<PathBuf>,
    pub apps: Vec<DiscoveredApp>,
    pub warnings: Vec<String>,
}

/// 单条受管启动器在 `DiffReconcile` 中的变更动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShimActionKind {
    Create,
    Update,
    Remove,
    Keep,
    SkipStartMenu,
}

/// 单条受管启动器的同步计划项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimPlanItem {
    pub shim_name: String,
    pub file_name: String,
    pub launcher_path: PathBuf,
    pub target_exe: Option<PathBuf>,
    pub action: ShimActionKind,
    pub reason: String,
}

/// `ShimSync` 完整差异同步计划。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimSyncPlan {
    pub platform: PlatformKind,
    pub output_dir: PathBuf,
    pub launcher_type: LauncherType,
    pub items: Vec<ShimPlanItem>,
    pub start_menu_sync_count: usize,
    pub startup_sync_names: Vec<String>,
    pub warnings: Vec<String>,
}

/// `ShimSync` 执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimSyncReport {
    pub dry_run: bool,
    pub created: usize,
    pub updated: usize,
    pub removed: usize,
    pub kept: usize,
    pub skipped: usize,
    pub plan: ShimSyncPlan,
}

/// 持久化于 `<state_dir>/shims-manifest.json` 的受管清单。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimManifest {
    pub output_dir: PathBuf,
    pub launcher_type: Option<LauncherType>,
    /// `file_name -> target_exe` 映射，仅包含由 `pengj-env` 生成的文件。
    pub entries: BTreeMap<String, PathBuf>,
    /// 已同步至开始菜单 `_Shims` 的受管文件名集合。
    #[serde(default)]
    pub start_menu_entries: BTreeSet<String>,
    /// 已同步至 Windows `Startup` 目录的受管文件名集合。
    #[serde(default)]
    pub startup_entries: BTreeSet<String>,
}

/// 平台启动器落盘边界抽象（ADR-0005 测试接缝 2）。
pub trait ShimBackend: Send + Sync {
    /// 返回后端对应的目标平台。
    fn platform(&self) -> PlatformKind;

    /// 扫描宿主开始菜单中已有的 `.lnk` 目标路径集合（用于去重；Linux 返回空集合）。
    fn existing_start_menu_targets(&self) -> Result<BTreeSet<PathBuf>, CoreError>;

    /// 创建或更新单个启动器文件。
    fn write_launcher(
        &self,
        launcher_path: &Path,
        target_exe: &Path,
        kind: LauncherType,
        description: &str,
    ) -> Result<(), CoreError>;

    /// 删除单个受管启动器文件。
    fn remove_launcher(&self, launcher_path: &Path) -> Result<(), CoreError>;

    /// 返回 Windows 用户开始菜单 `_Shims` 目标目录（Linux 返回 `None`）。
    fn start_menu_shims_dir(&self) -> Option<PathBuf>;

    /// 返回 Windows 用户 `Startup` 自启目录（Linux 返回 `None`）。
    fn startup_dir(&self) -> Option<PathBuf>;
}

/// 从可执行文件名推导干净的启动器逻辑名（移除尾部 `Portable`、`x64`、`64` 修饰）。
#[must_use]
pub fn derive_shim_name(exe_path: &Path) -> String {
    let raw = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("app");
    let mut name = raw.to_string();
    loop {
        let lower = name.to_ascii_lowercase();
        let strip_len = if lower.ends_with("_portable") || lower.ends_with("-portable") {
            9
        } else if lower.ends_with("portable") && name.len() > 8 {
            8
        } else if lower.ends_with("_x64") || lower.ends_with("-x64") {
            4
        } else if (lower.ends_with("x64") && name.len() > 3)
            || lower.ends_with("_64")
            || lower.ends_with("-64")
        {
            3
        } else if lower.ends_with("64")
            && name.len() > 2
            && !name.as_bytes()[name.len() - 3].is_ascii_digit()
        {
            2
        } else {
            0
        };
        if strip_len == 0 || name.len() <= strip_len {
            break;
        }
        name.truncate(name.len() - strip_len);
    }
    let cleaned = name.trim_end_matches(['_', '-', ' ']);
    if cleaned.is_empty() {
        raw.to_string()
    } else {
        cleaned.to_string()
    }
}

/// 将应用名或目录名拆分为规范化小写词元（剥离版本号、架构与 `portable` 修饰词）。
fn normalize_tokens(raw: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            cur.push(ch.to_ascii_lowercase());
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
        .into_iter()
        .filter(|t| {
            !matches!(
                t.as_str(),
                "x64" | "win64" | "win32" | "amd64" | "arm64" | "portable" | "bin" | "app" | "gui"
            ) && !t.chars().all(|c| c.is_ascii_digit())
                && !(t.starts_with('v')
                    && t.len() > 1
                    && t[1..].chars().all(|c| c.is_ascii_digit()))
        })
        .collect()
}

fn is_program_folder(folder: &Path) -> bool {
    let Ok(entries) = fs::read_dir(folder) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && PROGRAM_SUBFOLDERS
                    .iter()
                    .any(|kw| name.eq_ignore_ascii_case(kw))
            {
                return true;
            }
        } else if path.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && PROGRAM_FILE_EXTS
                .iter()
                .any(|kw| ext.eq_ignore_ascii_case(kw))
        {
            return true;
        }
    }
    false
}

/// 递归识别根目录下的全部程序文件夹（命中程序文件夹后不再向其内部继续展开子应用）。
pub fn discover_program_folders(root: &Path, ignored_names: &BTreeSet<String>) -> Vec<PathBuf> {
    let mut result = Vec::new();
    discover_folders_recursive(root, ignored_names, &mut result);
    result.sort();
    result
}

fn discover_folders_recursive(
    dir: &Path,
    ignored_names: &BTreeSet<String>,
    out: &mut Vec<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();

    for sub in subdirs {
        let Some(name) = sub.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == "_shims" || lower.starts_with('.') || ignored_names.contains(&lower) {
            continue;
        }
        if is_program_folder(&sub) {
            out.push(sub);
        } else {
            discover_folders_recursive(&sub, ignored_names, out);
        }
    }
}

fn is_candidate_executable(path: &Path, platform: PlatformKind) -> bool {
    if !path.is_file() {
        return false;
    }
    let stem_lower = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if HARD_EXCLUDED_STEMS.contains(&stem_lower.as_str()) || stem_lower.starts_with("vc_redist") {
        return false;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match platform {
        PlatformKind::Windows => matches!(ext.as_deref(), Some("exe" | "ahk" | "ahk2")),
        PlatformKind::Linux | PlatformKind::Other => {
            if matches!(ext.as_deref(), Some("exe" | "appimage" | "sh")) {
                return true;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(path) {
                    return (meta.permissions().mode() & 0o111) != 0 && ext.is_none();
                }
            }
            false
        }
    }
}

fn collect_candidates(folder: &Path, platform: PlatformKind) -> Vec<PathBuf> {
    let mut stack = vec![folder.to_path_buf()];
    let mut found = Vec::new();
    while let Some(cur) = stack.pop() {
        let Ok(entries) = fs::read_dir(&cur) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            if child.is_dir() {
                if let Some(name) = child.file_name().and_then(|n| n.to_str())
                    && !SKIP_SUBDIRS.contains(&name.to_ascii_lowercase().as_str())
                {
                    stack.push(child);
                }
            } else if is_candidate_executable(&child, platform) {
                found.push(child);
            }
        }
    }
    found
}

/// 对单个程序目录内的全部候选可执行文件执行 PE 感知启发式评分，按总分降序返回。
#[must_use]
pub fn score_folder_candidates(folder: &Path, platform: PlatformKind) -> Vec<CandidateScore> {
    let candidates = collect_candidates(folder, platform);
    if candidates.is_empty() {
        return Vec::new();
    }

    let folder_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let folder_tokens = normalize_tokens(folder_name);
    let folder_joined = folder_tokens.join("");

    // 计算目录内最大二进制体积用于相对体积加权
    let sizes: Vec<u64> = candidates
        .iter()
        .map(|p| fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .collect();
    let max_size = sizes.iter().copied().max().unwrap_or(0);

    let mut scores: Vec<CandidateScore> = candidates
        .into_iter()
        .zip(sizes)
        .map(|(path, size)| {
            let mut total: i32 = 0;
            let mut reasons: Vec<String> = Vec::new();
            let mut add = |delta: i32, label: &str| {
                if delta != 0 {
                    total += delta;
                    reasons.push(format!("{label} {delta:+}"));
                }
            };

            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let stem_lower = stem.to_ascii_lowercase();
            let stem_tokens = normalize_tokens(stem);
            let stem_joined = stem_tokens.join("");

            // 1. PE 子系统与图标资源信号（仅针对 .exe 文件）
            let is_exe = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
            let host_is_arm = matches!(std::env::consts::ARCH, "aarch64" | "arm");
            if is_exe {
                let pe = inspect_pe_file(&path);
                match pe.subsystem {
                    PeSubsystem::WindowsGui => add(35, "pe:gui"),
                    PeSubsystem::WindowsCui => add(-5, "pe:cui"),
                    _ => {}
                }
                if pe.has_icon {
                    add(25, "pe:icon");
                }
                // 非本机架构 PE 降权：避免 x86_64 宿主误选 ARM64 变体（如 DiskInfoA64.exe）
                if !host_is_arm && matches!(pe.machine, PeMachine::Arm64 | PeMachine::Arm32) {
                    add(-45, "pe:foreign-arch");
                } else if host_is_arm && matches!(pe.machine, PeMachine::X86_64 | PeMachine::X86) {
                    add(-10, "pe:emulated-arch");
                }
            }

            // 2. 规范化名称与目录名匹配度
            if !folder_joined.is_empty() && !stem_joined.is_empty() {
                if stem_joined == folder_joined {
                    add(40, "name:exact");
                } else if stem_joined.contains(&folder_joined)
                    || folder_joined.contains(&stem_joined)
                {
                    add(25, "name:contains");
                } else if stem_tokens.iter().any(|t| folder_tokens.contains(t)) {
                    add(15, "name:token");
                }
            }

            // 3. 后缀偏好（排除非本机架构后缀如 A64/arm64 避免误加 suffix:64）
            let is_arm_suffix = stem_lower.ends_with("a64")
                || stem_lower.ends_with("arm64")
                || stem_lower.ends_with("aarch64")
                || stem_lower.ends_with("arm32");
            if !host_is_arm && is_arm_suffix {
                add(-30, "suffix:foreign-arch");
            } else if stem_lower.ends_with("64") {
                add(10, "suffix:64");
            }
            if stem_lower.ends_with("gui") {
                add(10, "suffix:gui");
            }

            // 4. 路径深度惩罚（根目录深度为 0）
            if let Ok(rel) = path.strip_prefix(folder) {
                let depth = rel.components().count().saturating_sub(1) as i32;
                if depth > 0 {
                    add(-depth * 6, "depth");
                }
            }

            // 5. 短名称轻度加分
            let len_bonus = 12i32 - (stem.len().min(12) as i32);
            if len_bonus > 0 {
                add(len_bonus, "short-name");
            }

            // 6. 辅助/安装器关键词惩罚
            if PENALTY_NAME_KEYWORDS
                .iter()
                .any(|kw| stem_lower.contains(kw))
            {
                add(-25, "penalty:name");
            }
            let rel_lower = path
                .strip_prefix(folder)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_ascii_lowercase();
            if PENALTY_PATH_SEGMENTS
                .iter()
                .any(|kw| rel_lower.contains(kw))
            {
                add(-12, "penalty:path");
            }

            // 7. 二进制体积相对加权（主程序通常远大于辅助小桩程序）
            if max_size > 0 && candidates_size_spread(max_size) {
                if size == max_size {
                    add(8, "size:largest");
                } else if size * 2 >= max_size {
                    add(4, "size:major");
                } else if size < 100 * 1024 && max_size > 512 * 1024 {
                    add(-5, "size:tiny-stub");
                }
            }

            CandidateScore {
                path,
                total,
                reasons,
            }
        })
        .collect();

    scores.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.path.cmp(&b.path)));
    scores
}

const fn candidates_size_spread(max_size: u64) -> bool {
    max_size >= 1024
}

/// 按 `[shims]` 配置执行完整的 `AppDiscovery` 扫描并生成可解释报告。
pub fn discover_apps(
    config: &ShimsConfig,
    vars: &BTreeMap<String, String>,
    platform: PlatformKind,
) -> Result<DiscoveryReport, CoreError> {
    let mut expanded_roots = Vec::new();
    let mut warnings = Vec::new();
    for raw_root in &config.roots {
        let expanded = expand_vars(raw_root, vars)?;
        let path = PathBuf::from(&expanded);
        if !path.exists() {
            warnings.push(format!("scan root does not exist: {}", path.display()));
            continue;
        }
        expanded_roots.push(path);
    }

    let ignored: BTreeSet<String> = config
        .ignore
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut apps: Vec<DiscoveredApp> = Vec::new();

    for root in &expanded_roots {
        for folder in discover_program_folders(root, &ignored) {
            let folder_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // 优先匹配声明式 pin 覆盖（大小写不敏感）
            let pinned = config
                .pin
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(folder_name));
            if let Some((_, raw_target)) = pinned {
                let expanded_target = expand_vars(raw_target, vars)?;
                let target_path = PathBuf::from(&expanded_target);
                let resolved = if target_path.is_absolute() {
                    target_path
                } else {
                    folder.join(target_path)
                };
                if resolved.is_file() {
                    let shim_name = derive_shim_name(&resolved);
                    apps.push(DiscoveredApp {
                        shim_name,
                        app_folder: folder,
                        executable: resolved,
                        explicit: true,
                        score: 1000,
                        reasons: vec![String::from("pinned by config")],
                        runner_ups: Vec::new(),
                    });
                } else {
                    warnings.push(format!(
                        "pinned executable for `{folder_name}` not found: {}",
                        resolved.display()
                    ));
                }
                continue;
            }

            let ranked = score_folder_candidates(&folder, platform);
            let Some(best) = ranked.first().cloned() else {
                warnings.push(format!(
                    "no main executable found in folder: {}",
                    folder.display()
                ));
                continue;
            };
            let runner_ups = ranked.into_iter().skip(1).take(3).collect();
            let shim_name = derive_shim_name(&best.path);
            apps.push(DiscoveredApp {
                shim_name,
                app_folder: folder,
                executable: best.path,
                explicit: false,
                score: best.total,
                reasons: best.reasons,
                runner_ups,
            });
        }
    }

    // 追加手动声明的 extra 条目
    for (name, raw_exe) in &config.extra {
        let expanded = expand_vars(raw_exe, vars)?;
        let exe_path = PathBuf::from(&expanded);
        if !exe_path.is_file() {
            warnings.push(format!(
                "extra executable `{name}` not found: {}",
                exe_path.display()
            ));
            continue;
        }
        let app_folder = exe_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        apps.push(DiscoveredApp {
            shim_name: name.clone(),
            app_folder,
            executable: exe_path,
            explicit: true,
            score: 1000,
            reasons: vec![String::from("declared in shims.extra")],
            runner_ups: Vec::new(),
        });
    }

    apps.sort_by(|a, b| {
        a.shim_name
            .to_ascii_lowercase()
            .cmp(&b.shim_name.to_ascii_lowercase())
    });

    Ok(DiscoveryReport {
        roots: expanded_roots,
        apps,
        warnings,
    })
}

/// 解析 `[shims]` 生效输出目录。
pub fn resolve_shims_output_dir(
    config: &ShimsConfig,
    vars: &BTreeMap<String, String>,
    platform: PlatformKind,
) -> Result<PathBuf, CoreError> {
    if let Some(raw) = &config.output_dir {
        return Ok(PathBuf::from(expand_vars(raw, vars)?));
    }
    if let Some(first_root) = config.roots.first() {
        let root = PathBuf::from(expand_vars(first_root, vars)?);
        if platform == PlatformKind::Windows {
            return Ok(root.join("_Shims"));
        }
    }
    let home = vars
        .get("HOME")
        .or_else(|| vars.get("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(match platform {
        PlatformKind::Windows => home.join("_Shims"),
        PlatformKind::Linux | PlatformKind::Other => home.join(".local").join("bin"),
    })
}

fn manifest_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("shims-manifest.json")
}

/// 从状态目录加载既有受管清单；不存在时返回空清单。
pub fn load_shim_manifest(state_dir: &Path) -> Result<ShimManifest, CoreError> {
    let path = manifest_file_path(state_dir);
    if !path.exists() {
        return Ok(ShimManifest::default());
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

fn save_shim_manifest(state_dir: &Path, manifest: &ShimManifest) -> Result<(), CoreError> {
    fs::create_dir_all(state_dir)?;
    let path = manifest_file_path(state_dir);
    let data = serde_json::to_string_pretty(manifest)?;
    fs::write(path, data)?;
    Ok(())
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 计算基于受管清单的增量 `ShimSync` 差异计划（零副作用）。
pub fn plan_shim_sync(
    config: &ShimsConfig,
    vars: &BTreeMap<String, String>,
    state_dir: &Path,
    backend: &dyn ShimBackend,
) -> Result<ShimSyncPlan, CoreError> {
    let platform = backend.platform();
    let launcher_type = config
        .launcher_type
        .unwrap_or_else(|| LauncherType::default_for(platform));
    let output_dir = resolve_shims_output_dir(config, vars, platform)?;
    let discovery = discover_apps(config, vars, platform)?;
    let manifest = load_shim_manifest(state_dir)?;

    let existing_start_menu = if config.skip_existing_start_menu {
        backend.existing_start_menu_targets()?
    } else {
        BTreeSet::new()
    };

    let mut items: Vec<ShimPlanItem> = Vec::new();
    let mut desired_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut warnings = discovery.warnings;

    for app in discovery.apps {
        let canonical_exe = canonical_or_raw(&app.executable);
        if config.skip_existing_start_menu
            && !app.explicit
            && existing_start_menu.contains(&canonical_exe)
        {
            let file_name = launcher_type.file_name(&app.shim_name, platform);
            items.push(ShimPlanItem {
                shim_name: app.shim_name,
                launcher_path: output_dir.join(&file_name),
                file_name,
                target_exe: Some(app.executable),
                action: ShimActionKind::SkipStartMenu,
                reason: String::from("already present in Start Menu"),
            });
            continue;
        }

        let file_name = launcher_type.file_name(&app.shim_name, platform);
        if desired_files.contains_key(&file_name) {
            warnings.push(format!(
                "duplicate shim filename `{file_name}` for {}; skipping duplicate",
                app.executable.display()
            ));
            continue;
        }
        let launcher_path = output_dir.join(&file_name);
        let prev_target = manifest.entries.get(&file_name);
        let launcher_exists = launcher_path.exists() || launcher_path.is_symlink();
        let type_changed = manifest.launcher_type.is_some_and(|t| t != launcher_type);

        let (action, reason) = match prev_target {
            Some(old) if old == &app.executable && launcher_exists && !type_changed => {
                (ShimActionKind::Keep, String::from("up to date"))
            }
            Some(_) => (
                ShimActionKind::Update,
                String::from("target or launcher type changed"),
            ),
            None if launcher_exists => (
                ShimActionKind::Update,
                String::from("adopt existing launcher file"),
            ),
            None => (ShimActionKind::Create, String::from("new discovered app")),
        };

        desired_files.insert(file_name.clone(), app.executable.clone());
        items.push(ShimPlanItem {
            shim_name: app.shim_name,
            file_name,
            launcher_path,
            target_exe: Some(app.executable),
            action,
            reason,
        });
    }

    // 仅规划清理此前由 pengj-env 托管但本次不再需要的文件，绝不触碰非托管用户文件
    for (old_file, old_target) in &manifest.entries {
        if !desired_files.contains_key(old_file) {
            let launcher_path = if manifest.output_dir.as_os_str().is_empty() {
                output_dir.join(old_file)
            } else {
                manifest.output_dir.join(old_file)
            };
            let stem = Path::new(old_file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(old_file)
                .to_string();
            items.push(ShimPlanItem {
                shim_name: stem,
                file_name: old_file.clone(),
                launcher_path,
                target_exe: Some(old_target.clone()),
                action: ShimActionKind::Remove,
                reason: String::from("removed from managed apps"),
            });
        }
    }

    let start_menu_sync_count =
        if config.sync_start_menu && backend.start_menu_shims_dir().is_some() {
            desired_files.len()
        } else {
            0
        };

    let startup_sync_names = if backend.startup_dir().is_some() {
        config.startup_apps.clone()
    } else {
        Vec::new()
    };

    Ok(ShimSyncPlan {
        platform,
        output_dir,
        launcher_type,
        items,
        start_menu_sync_count,
        startup_sync_names,
        warnings,
    })
}

/// 按计划增量落盘受管启动器并更新受管清单（支持 `--dry-run` 零副作用预演）。
pub fn apply_shim_sync(
    config: &ShimsConfig,
    vars: &BTreeMap<String, String>,
    state_dir: &Path,
    dry_run: bool,
    backend: &dyn ShimBackend,
) -> Result<ShimSyncReport, CoreError> {
    let plan = plan_shim_sync(config, vars, state_dir, backend)?;
    let mut created = 0usize;
    let mut updated = 0usize;
    let mut removed = 0usize;
    let mut kept = 0usize;
    let mut skipped = 0usize;

    for item in &plan.items {
        match item.action {
            ShimActionKind::Create => created += 1,
            ShimActionKind::Update => updated += 1,
            ShimActionKind::Remove => removed += 1,
            ShimActionKind::Keep => kept += 1,
            ShimActionKind::SkipStartMenu => skipped += 1,
        }
    }

    if dry_run {
        return Ok(ShimSyncReport {
            dry_run: true,
            created,
            updated,
            removed,
            kept,
            skipped,
            plan,
        });
    }

    fs::create_dir_all(&plan.output_dir)?;
    let prev_manifest = load_shim_manifest(state_dir)?;
    let mut new_entries: BTreeMap<String, PathBuf> = BTreeMap::new();

    for item in &plan.items {
        match item.action {
            ShimActionKind::Create | ShimActionKind::Update => {
                if let Some(target) = &item.target_exe {
                    let desc = format!("{} Shortcut", item.shim_name);
                    backend.write_launcher(
                        &item.launcher_path,
                        target,
                        plan.launcher_type,
                        &desc,
                    )?;
                    new_entries.insert(item.file_name.clone(), target.clone());
                }
            }
            ShimActionKind::Keep => {
                if let Some(target) = &item.target_exe {
                    new_entries.insert(item.file_name.clone(), target.clone());
                }
            }
            ShimActionKind::Remove => {
                backend.remove_launcher(&item.launcher_path)?;
            }
            ShimActionKind::SkipStartMenu => {}
        }
    }

    // 增量同步到 Windows 开始菜单 Programs/_Shims（仅操作受管文件）
    let mut new_start_menu_entries = BTreeSet::new();
    if config.sync_start_menu
        && let Some(sm_dir) = backend.start_menu_shims_dir()
    {
        fs::create_dir_all(&sm_dir)?;
        for file_name in new_entries.keys() {
            let src = plan.output_dir.join(file_name);
            let dst = sm_dir.join(file_name);
            if src.exists() {
                fs::copy(&src, &dst)?;
                new_start_menu_entries.insert(file_name.clone());
            }
        }
        for stale in &prev_manifest.start_menu_entries {
            if !new_start_menu_entries.contains(stale) {
                let _ = backend.remove_launcher(&sm_dir.join(stale));
            }
        }
    }

    // 增量同步 opt-in 开机自启项到 Windows Startup 目录
    let mut new_startup_entries = BTreeSet::new();
    if let Some(startup_dir) = backend.startup_dir() {
        if !config.startup_apps.is_empty() {
            fs::create_dir_all(&startup_dir)?;
            for app_name in &config.startup_apps {
                if let Some(matched) = new_entries.keys().find(|f| {
                    Path::new(f)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|stem| stem.eq_ignore_ascii_case(app_name))
                }) {
                    let src = plan.output_dir.join(matched);
                    let dst = startup_dir.join(matched);
                    if src.exists() {
                        fs::copy(&src, &dst)?;
                        new_startup_entries.insert(matched.clone());
                    }
                }
            }
        }
        for stale in &prev_manifest.startup_entries {
            if !new_startup_entries.contains(stale) {
                let _ = backend.remove_launcher(&startup_dir.join(stale));
            }
        }
    }

    let next_manifest = ShimManifest {
        output_dir: plan.output_dir.clone(),
        launcher_type: Some(plan.launcher_type),
        entries: new_entries,
        start_menu_entries: new_start_menu_entries,
        startup_entries: new_startup_entries,
    };
    save_shim_manifest(state_dir, &next_manifest)?;

    Ok(ShimSyncReport {
        dry_run: false,
        created,
        updated,
        removed,
        kept,
        skipped,
        plan,
    })
}

/// 面向宿主操作系统的真实 [`ShimBackend`] 实现。
#[derive(Debug, Clone)]
pub struct SystemShimBackend {
    platform: PlatformKind,
}

impl Default for SystemShimBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemShimBackend {
    /// 构造绑定当前宿主平台的真实启动器后端。
    #[must_use]
    pub const fn new() -> Self {
        Self {
            platform: current_platform(),
        }
    }
}

#[cfg(target_os = "windows")]
mod win_shim {
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use crate::CoreError;

    pub fn write_lnk(
        launcher_path: &Path,
        target_exe: &Path,
        description: &str,
    ) -> Result<(), CoreError> {
        let work_dir = target_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let script = r#"
$shell = New-Object -ComObject WScript.Shell
$sc = $shell.CreateShortcut($env:PENGJ_LNK_PATH)
$sc.TargetPath = $env:PENGJ_LNK_TARGET
$sc.WorkingDirectory = $env:PENGJ_LNK_WORKDIR
$sc.WindowStyle = 1
$sc.Description = $env:PENGJ_LNK_DESC
$sc.IconLocation = $env:PENGJ_LNK_TARGET
$sc.Save()
"#;
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .env("PENGJ_LNK_PATH", launcher_path)
            .env("PENGJ_LNK_TARGET", target_exe)
            .env("PENGJ_LNK_WORKDIR", &work_dir)
            .env("PENGJ_LNK_DESC", description)
            .output()
            .map_err(|e| CoreError::Process(format!("failed to create .lnk shortcut: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(CoreError::Process(format!(
                "powershell CreateShortcut failed: {stderr}"
            )));
        }
        Ok(())
    }

    pub fn existing_start_menu_targets() -> Result<BTreeSet<PathBuf>, CoreError> {
        let script = r#"
$shell = New-Object -ComObject WScript.Shell
$roots = @(
  Join-Path $env:ProgramData 'Microsoft\Windows\Start Menu\Programs'
  Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
)
foreach ($r in $roots) {
  if (-not (Test-Path $r)) { continue }
  Get-ChildItem -Path $r -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
    if ($_.FullName -match '\\_Shims\\') { return }
    try {
      $t = $shell.CreateShortcut($_.FullName).TargetPath
      if ($t -and (Test-Path $t)) { Write-Output $t }
    } catch {}
  }
}
"#;
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ])
            .output()
            .map_err(|e| CoreError::Process(format!("failed to scan Start Menu .lnk: {e}")))?;
        let mut set = BTreeSet::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                set.insert(std::fs::canonicalize(&p).unwrap_or(p));
            }
        }
        Ok(set)
    }
}

impl ShimBackend for SystemShimBackend {
    fn platform(&self) -> PlatformKind {
        self.platform
    }

    fn existing_start_menu_targets(&self) -> Result<BTreeSet<PathBuf>, CoreError> {
        #[cfg(target_os = "windows")]
        {
            win_shim::existing_start_menu_targets()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(BTreeSet::new())
        }
    }

    fn write_launcher(
        &self,
        launcher_path: &Path,
        target_exe: &Path,
        kind: LauncherType,
        description: &str,
    ) -> Result<(), CoreError> {
        if let Some(parent) = launcher_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let exe_dir = target_exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let exe_name = target_exe
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");

        match kind {
            LauncherType::Cmd => {
                let content = format!(
                    "@echo off\r\ncd /d \"{}\"\r\nstart \"\" \"{}\"\r\n",
                    exe_dir.display(),
                    exe_name
                );
                fs::write(launcher_path, content)?;
            }
            LauncherType::Ps1 => {
                let content = format!(
                    "Push-Location -Path \"{}\"\r\nStart-Process \"{}\"\r\nPop-Location\r\n",
                    exe_dir.display(),
                    exe_name
                );
                fs::write(launcher_path, content)?;
            }
            LauncherType::Vbs => {
                let content = format!(
                    "Set objShell = CreateObject(\"WScript.Shell\")\r\n\
                     originalPath = objShell.CurrentDirectory\r\n\
                     Set objFSO = CreateObject(\"Scripting.FileSystemObject\")\r\n\
                     If objFSO.FolderExists(\"{dir}\") Then\r\n\
                       objShell.CurrentDirectory = \"{dir}\"\r\n\
                       objShell.Run \"\"\"{exe}\"\"\"\r\n\
                       objShell.CurrentDirectory = originalPath\r\n\
                     End If\r\n",
                    dir = exe_dir.display(),
                    exe = exe_name
                );
                fs::write(launcher_path, content)?;
            }
            LauncherType::Wrapper => {
                let dir_esc = exe_dir.to_string_lossy().replace('\'', "'\\''");
                let exe_esc = target_exe.to_string_lossy().replace('\'', "'\\''");
                let content =
                    format!("#!/usr/bin/env sh\ncd '{dir_esc}' && exec '{exe_esc}' \"$@\"\n");
                fs::write(launcher_path, content)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mut perms = fs::metadata(launcher_path)?.permissions();
                    perms.set_mode(0o755);
                    fs::set_permissions(launcher_path, perms)?;
                }
            }
            LauncherType::Symlink => {
                if launcher_path.exists() || launcher_path.is_symlink() {
                    fs::remove_file(launcher_path)?;
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(target_exe, launcher_path)?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(target_exe, launcher_path)?;
            }
            LauncherType::Lnk => {
                #[cfg(target_os = "windows")]
                {
                    win_shim::write_lnk(launcher_path, target_exe, description)?;
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = description;
                    return Err(CoreError::Process(String::from(
                        "`.lnk` launcher type is only supported on Windows (use `wrapper` or `symlink` on Linux)",
                    )));
                }
            }
        }
        Ok(())
    }

    fn remove_launcher(&self, launcher_path: &Path) -> Result<(), CoreError> {
        if launcher_path.exists() || launcher_path.is_symlink() {
            fs::remove_file(launcher_path)?;
        }
        Ok(())
    }

    fn start_menu_shims_dir(&self) -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var("APPDATA").ok().map(|appdata| {
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("_Shims")
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }

    fn startup_dir(&self) -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var("APPDATA").ok().map(|appdata| {
                PathBuf::from(appdata)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            })
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pe_inspect::test_helpers::build_minimal_pe64;
    use tempfile::TempDir;

    /// 面向确定性测试的跨平台启动器后端桩（在临时目录写入占位标记文件，支持模拟 Start Menu）。
    struct FakeShimBackend {
        platform: PlatformKind,
        existing_start_menu: BTreeSet<PathBuf>,
        start_menu_dir: Option<PathBuf>,
        startup_dir: Option<PathBuf>,
    }

    impl ShimBackend for FakeShimBackend {
        fn platform(&self) -> PlatformKind {
            self.platform
        }

        fn existing_start_menu_targets(&self) -> Result<BTreeSet<PathBuf>, CoreError> {
            Ok(self.existing_start_menu.clone())
        }

        fn write_launcher(
            &self,
            launcher_path: &Path,
            target_exe: &Path,
            kind: LauncherType,
            _description: &str,
        ) -> Result<(), CoreError> {
            if let Some(parent) = launcher_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(
                launcher_path,
                format!("kind={kind:?}\ntarget={}\n", target_exe.display()),
            )?;
            Ok(())
        }

        fn remove_launcher(&self, launcher_path: &Path) -> Result<(), CoreError> {
            if launcher_path.exists() {
                fs::remove_file(launcher_path)?;
            }
            Ok(())
        }

        fn start_menu_shims_dir(&self) -> Option<PathBuf> {
            self.start_menu_dir.clone()
        }

        fn startup_dir(&self) -> Option<PathBuf> {
            self.startup_dir.clone()
        }
    }

    #[test]
    fn pe_aware_discovery_prefers_gui_icon_binary_over_console_helper() {
        let tmp = TempDir::new().expect("temp dir");
        let app_dir = tmp.path().join("MyEditor-v2.1-x64");
        fs::create_dir_all(&app_dir).expect("create app dir");

        let gui_exe = app_dir.join("MyEditor_x64.exe");
        let helper_exe = app_dir.join("MyEditor_helper.exe");
        let cli_exe = app_dir.join("myeditor-cli.exe");

        fs::write(&gui_exe, build_minimal_pe64(2, true)).expect("write gui exe");
        fs::write(&helper_exe, build_minimal_pe64(3, false)).expect("write helper exe");
        fs::write(&cli_exe, build_minimal_pe64(3, false)).expect("write cli exe");

        let ranked = score_folder_candidates(&app_dir, PlatformKind::Windows);
        assert_eq!(ranked.len(), 3);
        assert_eq!(ranked[0].path, gui_exe);
        assert!(ranked[0].reasons.iter().any(|r| r.contains("pe:gui")));
        assert!(ranked[0].reasons.iter().any(|r| r.contains("pe:icon")));
        assert_eq!(derive_shim_name(&gui_exe), "MyEditor");
    }

    #[test]
    fn incremental_shim_sync_preserves_unmanaged_files_and_supports_pin_and_startup() {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().join("Apps");
        let app_a = root.join("AlphaTool");
        let app_b = root.join("BetaApp");
        let shims_dir = root.join("_Shims");
        let state_dir = tmp.path().join("state");
        let sm_dir = tmp.path().join("StartMenu");
        let startup_dir = tmp.path().join("Startup");

        fs::create_dir_all(&app_a).expect("create app_a");
        fs::create_dir_all(&app_b).expect("create app_b");
        fs::create_dir_all(&shims_dir).expect("create shims_dir");

        // 用户手工放置的非托管文件，绝不能被误删
        let manual_file = shims_dir.join("my-manual-note.lnk");
        fs::write(&manual_file, "handcrafted").expect("write manual file");

        let exe_a = app_a.join("AlphaToolPortable_x64.exe");
        let exe_b_real = app_b.join("custom_main.exe");
        let exe_b_decoy = app_b.join("BetaApp.exe");
        fs::write(&exe_a, build_minimal_pe64(2, true)).expect("write exe_a");
        fs::write(&exe_b_real, build_minimal_pe64(2, true)).expect("write exe_b_real");
        fs::write(&exe_b_decoy, build_minimal_pe64(2, true)).expect("write exe_b_decoy");

        let mut cfg = ShimsConfig {
            roots: vec![root.to_string_lossy().into_owned()],
            output_dir: Some(shims_dir.to_string_lossy().into_owned()),
            launcher_type: Some(LauncherType::Lnk),
            skip_existing_start_menu: true,
            sync_start_menu: true,
            startup_apps: vec![String::from("AlphaTool")],
            ..ShimsConfig::default()
        };
        cfg.pin
            .insert(String::from("BetaApp"), String::from("custom_main.exe"));

        let backend = FakeShimBackend {
            platform: PlatformKind::Windows,
            existing_start_menu: BTreeSet::new(),
            start_menu_dir: Some(sm_dir.clone()),
            startup_dir: Some(startup_dir.clone()),
        };

        // 首次同步：创建 2 个受管启动器，保留手工文件，同步开始菜单与 opt-in Startup
        let first = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, false, &backend)
            .expect("first sync succeeds");
        assert_eq!(first.created, 2);
        assert!(manual_file.exists());
        assert!(shims_dir.join("AlphaTool.lnk").exists());
        assert!(shims_dir.join("custom_main.lnk").exists());
        assert!(sm_dir.join("AlphaTool.lnk").exists());
        assert!(startup_dir.join("AlphaTool.lnk").exists());

        // 二次同步（无变更）：应全部 Keep
        let second = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, false, &backend)
            .expect("second sync succeeds");
        assert_eq!(second.created, 0);
        assert_eq!(second.updated, 0);
        assert_eq!(second.removed, 0);
        assert_eq!(second.kept, 2);

        // 忽略 BetaApp 后再次同步：仅移除 custom_main.lnk，手工文件依然完好
        cfg.ignore.push(String::from("BetaApp"));
        let third = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, false, &backend)
            .expect("third sync succeeds");
        assert_eq!(third.removed, 1);
        assert_eq!(third.kept, 1);
        assert!(!shims_dir.join("custom_main.lnk").exists());
        assert!(!sm_dir.join("custom_main.lnk").exists());
        assert!(manual_file.exists());
    }

    #[test]
    fn skips_start_menu_duplicates_supports_extra_dry_run_and_launcher_type_change() {
        let tmp = TempDir::new().expect("temp dir");
        let root = tmp.path().join("Apps");
        let app_dup = root.join("AlreadyInstalled");
        let extra_dir = tmp.path().join("Standalone");
        let shims_dir = root.join("_Shims");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&app_dup).expect("create app_dup");
        fs::create_dir_all(&extra_dir).expect("create extra_dir");

        let dup_exe = app_dup.join("AlreadyInstalled.exe");
        let extra_exe = extra_dir.join("cli_tool.exe");
        fs::write(&dup_exe, build_minimal_pe64(2, true)).expect("write dup_exe");
        fs::write(&extra_exe, build_minimal_pe64(3, false)).expect("write extra_exe");

        let mut existing = BTreeSet::new();
        existing.insert(canonical_or_raw(&dup_exe));

        let mut cfg = ShimsConfig {
            roots: vec![root.to_string_lossy().into_owned()],
            output_dir: Some(shims_dir.to_string_lossy().into_owned()),
            launcher_type: Some(LauncherType::Cmd),
            skip_existing_start_menu: true,
            sync_start_menu: false,
            ..ShimsConfig::default()
        };
        cfg.extra.insert(
            String::from("mycli"),
            extra_exe.to_string_lossy().into_owned(),
        );

        let backend = FakeShimBackend {
            platform: PlatformKind::Windows,
            existing_start_menu: existing,
            start_menu_dir: None,
            startup_dir: None,
        };

        // dry-run 绝不写文件也不写 manifest
        let dry = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, true, &backend)
            .expect("dry-run succeeds");
        assert_eq!(dry.skipped, 1);
        assert_eq!(dry.created, 1);
        assert!(!shims_dir.exists());
        assert!(!manifest_file_path(&state_dir).exists());

        // 真正同步后创建 mycli.cmd 并跳过 AlreadyInstalled
        let applied = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, false, &backend)
            .expect("apply succeeds");
        assert_eq!(applied.skipped, 1);
        assert_eq!(applied.created, 1);
        assert!(shims_dir.join("mycli.cmd").exists());

        // 切换 launcher_type 后应移除旧 .cmd 并创建新 .ps1
        cfg.launcher_type = Some(LauncherType::Ps1);
        let switched = apply_shim_sync(&cfg, &BTreeMap::new(), &state_dir, false, &backend)
            .expect("switch type succeeds");
        assert_eq!(switched.created, 1);
        assert_eq!(switched.removed, 1);
        assert!(!shims_dir.join("mycli.cmd").exists());
        assert!(shims_dir.join("mycli.ps1").exists());
    }

    #[test]
    fn derives_clean_shim_names_and_writes_script_launchers() {
        assert_eq!(derive_shim_name(Path::new("App_Portable_x64.exe")), "App");
        assert_eq!(derive_shim_name(Path::new("Editor-64.exe")), "Editor");
        assert_eq!(derive_shim_name(Path::new("ToolPortable.exe")), "Tool");
        assert_eq!(derive_shim_name(Path::new("v2.exe")), "v2");

        let tmp = TempDir::new().expect("temp dir");
        let target = tmp.path().join("bin").join("demo.exe");
        fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
        fs::write(&target, b"stub").expect("write stub");

        let backend = SystemShimBackend::new();
        let cmd_path = tmp.path().join("out").join("demo.cmd");
        let ps1_path = tmp.path().join("out").join("demo.ps1");
        let vbs_path = tmp.path().join("out").join("demo.vbs");
        let wrap_path = tmp.path().join("out").join("demo");

        backend
            .write_launcher(&cmd_path, &target, LauncherType::Cmd, "Demo")
            .expect("write cmd");
        backend
            .write_launcher(&ps1_path, &target, LauncherType::Ps1, "Demo")
            .expect("write ps1");
        backend
            .write_launcher(&vbs_path, &target, LauncherType::Vbs, "Demo")
            .expect("write vbs");
        backend
            .write_launcher(&wrap_path, &target, LauncherType::Wrapper, "Demo")
            .expect("write wrapper");

        assert!(
            fs::read_to_string(&cmd_path)
                .expect("cmd")
                .contains("start \"\"")
        );
        assert!(
            fs::read_to_string(&ps1_path)
                .expect("ps1")
                .contains("Start-Process")
        );
        assert!(
            fs::read_to_string(&vbs_path)
                .expect("vbs")
                .contains("WScript.Shell")
        );
        assert!(
            fs::read_to_string(&wrap_path)
                .expect("wrapper")
                .contains("#!/usr/bin/env sh")
        );
    }

    #[test]
    fn penalizes_foreign_arch_arm64_variant_on_x86_64() {
        let tmp = TempDir::new().expect("temp dir");
        let app_dir = tmp.path().join("CrystalDiskInfo");
        fs::create_dir_all(&app_dir).expect("mkdir");

        let x64_exe = app_dir.join("DiskInfo64.exe");
        let arm64_exe = app_dir.join("DiskInfoA64.exe");
        let x64_pe = crate::pe_inspect::test_helpers::build_minimal_pe64(2, true);
        let mut arm64_pe =
            crate::pe_inspect::test_helpers::build_minimal_pe_with_machine(0xAA64, 2, true);
        // 故意把 ARM64 变体体积做大，验证架构降权仍能稳定选中 x64 主程序
        arm64_pe.resize(2 * 1024 * 1024, 0);
        fs::write(&x64_exe, &x64_pe).expect("write x64");
        fs::write(&arm64_exe, &arm64_pe).expect("write arm64");

        let ranked = score_folder_candidates(&app_dir, PlatformKind::Windows);
        assert_eq!(ranked.len(), 2);
        if !matches!(std::env::consts::ARCH, "aarch64" | "arm") {
            assert_eq!(ranked[0].path, x64_exe);
            assert!(
                ranked[1]
                    .reasons
                    .iter()
                    .any(|r| r.contains("pe:foreign-arch"))
            );
            assert!(
                ranked[1]
                    .reasons
                    .iter()
                    .any(|r| r.contains("suffix:foreign-arch"))
            );
        }
    }
}
