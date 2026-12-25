//! 只读声明式配置引擎（M1）。
//!
//! 负责加载主 `config.toml`、`config.d/*.toml` 分片与可选 `local.toml`，
//! 执行跨平台变量展开、主机/系统/画像过滤以及 DAG 依赖拓扑排序与环检测。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::dotfiles::{DotfileMode, DotfileSpec, DotfilesConfig};
use crate::env_sync::EnvSyncConfig;
use crate::shims::{LauncherType, ShimsConfig};
use crate::{
    CoreError, LogConfig, ManagedTask, PlatformKind, PrivilegeLevel, ReadinessProbe, RestartPolicy,
    RuntimeScope, TaskKind, current_platform,
};

/// 配置加载上下文（可由测试注入，彻底解耦真实环境变量与主机名）。
#[derive(Debug, Clone)]
pub struct LoadContext {
    pub platform: PlatformKind,
    pub hostname: String,
    pub username: String,
    pub env_vars: BTreeMap<String, String>,
    pub extra_profiles: Vec<String>,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub home_dir: PathBuf,
}

impl LoadContext {
    /// 从当前进程运行环境构造默认加载上下文。
    pub fn from_host(config_dir: PathBuf, data_dir: PathBuf) -> Self {
        let mut env_vars: BTreeMap<String, String> = std::env::vars().collect();
        let home_dir = env_vars
            .get("HOME")
            .or_else(|| env_vars.get("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        env_vars
            .entry(String::from("DOCUMENTS"))
            .or_insert_with(|| {
                resolve_host_documents_dir(&home_dir)
                    .to_string_lossy()
                    .into_owned()
            });
        let hostname = env_vars
            .get("COMPUTERNAME")
            .or_else(|| env_vars.get("HOSTNAME"))
            .cloned()
            .unwrap_or_else(|| String::from("localhost"));
        let username = env_vars
            .get("USERNAME")
            .filter(|s| !s.is_empty())
            .or_else(|| env_vars.get("USER").filter(|s| !s.is_empty()))
            .cloned()
            .unwrap_or_default();
        let extra_profiles = env_vars
            .get("PENGJ_ENV_PROFILE")
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        Self {
            platform: current_platform(),
            hostname,
            username,
            env_vars,
            extra_profiles,
            config_dir,
            data_dir,
            home_dir,
        }
    }

    /// 构造用于变量展开的完整字典（内置变量可被显式环境变量覆盖）。
    fn expansion_vars(&self) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::new();
        vars.insert(
            String::from("HOME"),
            self.home_dir.to_string_lossy().into_owned(),
        );
        vars.insert(
            String::from("DOCUMENTS"),
            self.home_dir
                .join("Documents")
                .to_string_lossy()
                .into_owned(),
        );
        vars.insert(String::from("HOSTNAME"), self.hostname.clone());
        vars.insert(String::from("USERNAME"), self.username.clone());
        vars.insert(
            String::from("CONFIG_DIR"),
            self.config_dir.to_string_lossy().into_owned(),
        );
        vars.insert(
            String::from("DATA_DIR"),
            self.data_dir.to_string_lossy().into_owned(),
        );
        for (k, v) in &self.env_vars {
            vars.insert(k.clone(), v.clone());
        }
        vars
    }
}

/// 全局运行时安全与行为选项。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct RuntimeSettings {
    /// 启用后，`ElevationBroker` 仅接受来自仅管理员可写目录的提权任务声明。
    pub strict_elevated_acl: bool,
}

/// 本机画像文件 `local.toml`（不参与跨机同步）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LocalProfileConfig {
    pub profiles: Vec<String>,
    pub exclude_tasks: Vec<String>,
    pub vars: BTreeMap<String, String>,
}

/// 单个 TOML 配置文件（主文件或 `config.d/*.toml` 分片）的原始结构。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawConfigFile {
    pub runtime: RuntimeSettings,
    pub tasks: Vec<RawTaskSpec>,
    pub env: Option<RawEnvConfig>,
    pub shims: Option<RawShimsConfig>,
    pub dotfiles: Vec<RawDotfileSpec>,
}

/// 原始 TOML 中的 `[[dotfiles]]` 条目声明（支持按 `os`/`hosts`/`users`/`profiles` 过滤）。
#[derive(Debug, Clone, Deserialize)]
struct RawDotfileSpec {
    #[serde(default)]
    pub id: Option<String>,
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub mode: DotfileMode,
    #[serde(default)]
    pub when_parent_exists: bool,
    #[serde(default)]
    pub os: Vec<PlatformKind>,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
}

/// 原始 TOML 中的 `[env]` 分片声明（支持按 `os`/`hosts`/`profiles` 条件生效）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawEnvConfig {
    pub os: Vec<PlatformKind>,
    pub hosts: Vec<String>,
    pub profiles: Vec<String>,
    pub prune_missing_path: Option<bool>,
    pub clean_user_shadows: Option<bool>,
    pub system: Option<RawEnvScopeConfig>,
    pub user: Option<RawEnvScopeConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawEnvScopeConfig {
    pub expand_values: Option<bool>,
    pub vars: BTreeMap<String, String>,
    pub path: Vec<String>,
}

/// 原始 TOML 中的 `[shims]` 分片声明（支持按 `os`/`hosts`/`profiles` 条件生效）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawShimsConfig {
    pub os: Vec<PlatformKind>,
    pub hosts: Vec<String>,
    pub profiles: Vec<String>,
    pub roots: Vec<String>,
    pub output_dir: Option<String>,
    pub launcher_type: Option<LauncherType>,
    pub skip_existing_start_menu: Option<bool>,
    pub sync_start_menu: Option<bool>,
    pub startup_apps: Vec<String>,
    pub ignore: Vec<String>,
    pub pin: BTreeMap<String, String>,
    pub extra: BTreeMap<String, String>,
}

/// 原始 TOML 中的任务声明。
#[derive(Debug, Clone, Deserialize)]
struct RawTaskSpec {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub kind: TaskKind,
    #[serde(default)]
    pub scope: RuntimeScope,
    #[serde(default)]
    pub privilege: PrivilegeLevel,
    #[serde(default)]
    pub delay: Option<String>,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub ready_tcp: Option<String>,
    #[serde(default)]
    pub ready_timeout: Option<String>,
    #[serde(default)]
    pub if_not_running: Option<bool>,
    #[serde(default)]
    pub retry_on_failure: bool,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub run_as: Option<String>,
    #[serde(default)]
    pub run_as_password: Option<String>,
    #[serde(default)]
    pub os: Vec<PlatformKind>,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub restart: Option<RawRestartPolicy>,
    #[serde(default)]
    pub log: Option<RawLogConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawRestartPolicy {
    pub initial_backoff: Option<String>,
    pub max_backoff: Option<String>,
    pub stable_window: Option<String>,
    pub max_consecutive_failures: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct RawLogConfig {
    pub max_mb: Option<u64>,
    pub max_files: Option<usize>,
}

/// 完成合并、变量展开、条件过滤与拓扑排序后的只读生效配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedConfig {
    pub runtime: RuntimeSettings,
    pub active_profiles: BTreeSet<String>,
    /// 已按 DAG 依赖拓扑序排好的本机生效任务列表。
    pub tasks: Vec<ManagedTask>,
    /// 合并后的生效 `[env]` 声明式环境变量同步配置。
    pub env: EnvSyncConfig,
    /// 合并后的生效 `[shims]` 声明式应用发现与启动器同步配置。
    pub shims: ShimsConfig,
    /// 合并后的生效 `[[dotfiles]]` 声明式用户配置文件同步配置。
    pub dotfiles: DotfilesConfig,
    /// 用于下游模块（如 `EnvSync`/`ShimSync`/`DotfileSync`）展开变量占位符的完整变量上下文。
    pub expansion_vars: BTreeMap<String, String>,
}

impl LoadedConfig {
    /// 按名称查找生效任务。
    pub fn find_task(&self, name: &str) -> Option<&ManagedTask> {
        self.tasks.iter().find(|t| t.name == name)
    }
}

/// 从指定配置目录加载主配置、`config.d/*.toml` 分片与可选 `local.toml`。
pub fn load_from_dir(ctx: &LoadContext) -> Result<LoadedConfig, CoreError> {
    load_from_dirs(ctx, None)
}

/// 在 `<config_dir>/hosts/` 下大小写不敏感地定位与当前主机名匹配的子目录。
pub fn resolve_host_overlay_dir(config_dir: &Path, hostname: &str) -> Option<PathBuf> {
    if hostname.trim().is_empty() {
        return None;
    }
    let hosts_root = config_dir.join("hosts");
    let direct = hosts_root.join(hostname);
    if direct.is_dir() {
        return Some(direct);
    }
    let entries = fs::read_dir(&hosts_root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(hostname))
        {
            return Some(path);
        }
    }
    None
}

/// 支持同时从用户配置目录与可选系统仅管理员可写目录加载配置。
///
/// 支持 `hosts/<hostname>/local.toml` 与 `hosts/<hostname>/config.d/*.toml` 按主机名叠加：
/// 根目录 `local.toml` 若存在则覆盖同键主机变量，使多机共享仓库既可开箱即用又保留单机本地覆盖能力。
pub fn load_from_dirs(
    ctx: &LoadContext,
    system_only_dir: Option<&Path>,
) -> Result<LoadedConfig, CoreError> {
    let host_dir = resolve_host_overlay_dir(&ctx.config_dir, &ctx.hostname);
    let host_local_profile = match &host_dir {
        Some(dir) => load_local_profile(&dir.join("local.toml"))?,
        None => Default::default(),
    };
    let local_profile = load_local_profile(&ctx.config_dir.join("local.toml"))?;

    let mut active_profiles: BTreeSet<String> =
        host_local_profile.profiles.iter().cloned().collect();
    for p in &local_profile.profiles {
        active_profiles.insert(p.clone());
    }
    for p in &ctx.extra_profiles {
        active_profiles.insert(p.clone());
    }
    let mut excluded: BTreeSet<String> = host_local_profile.exclude_tasks.iter().cloned().collect();
    for name in &local_profile.exclude_tasks {
        excluded.insert(name.clone());
    }

    let mut vars = ctx.expansion_vars();
    for (k, v) in &host_local_profile.vars {
        vars.insert(k.clone(), v.clone());
    }
    for (k, v) in &local_profile.vars {
        vars.insert(k.clone(), v.clone());
    }

    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    let main_config = ctx.config_dir.join("config.toml");
    if main_config.exists() {
        files.push((main_config, false));
    }
    collect_fragments(&ctx.config_dir.join("config.d"), false, &mut files)?;
    if let Some(dir) = &host_dir {
        let host_main = dir.join("config.toml");
        if host_main.exists() {
            files.push((host_main, false));
        }
        collect_fragments(&dir.join("config.d"), false, &mut files)?;
    }
    if let Some(sys_dir) = system_only_dir {
        let sys_main = sys_dir.join("config.toml");
        if sys_main.exists() {
            files.push((sys_main, true));
        }
        collect_fragments(&sys_dir.join("config.d"), true, &mut files)?;
    }

    let mut runtime = RuntimeSettings::default();
    let mut env_cfg = EnvSyncConfig::default();
    let mut shims_cfg = ShimsConfig::default();
    let mut dotfiles_entries: Vec<DotfileSpec> = Vec::new();
    let mut seen_names: HashMap<String, PathBuf> = HashMap::new();
    let mut filtered_tasks: Vec<ManagedTask> = Vec::new();

    for (path, is_system_only) in files {
        let content = fs::read_to_string(&path)?;
        let raw: RawConfigFile =
            toml::from_str(&content).map_err(|source| CoreError::TomlParse {
                path: path.clone(),
                source: Box::new(source),
            })?;
        if raw.runtime.strict_elevated_acl {
            runtime.strict_elevated_acl = true;
        }
        if let Some(raw_env) = raw.env
            && matches_condition_lists(
                &raw_env.os,
                &raw_env.hosts,
                &raw_env.profiles,
                ctx,
                &active_profiles,
            )
        {
            merge_env_config(&mut env_cfg, raw_env);
        }
        if let Some(raw_shims) = raw.shims
            && matches_condition_lists(
                &raw_shims.os,
                &raw_shims.hosts,
                &raw_shims.profiles,
                ctx,
                &active_profiles,
            )
        {
            merge_shims_config(&mut shims_cfg, raw_shims);
        }

        for raw_dotfile in raw.dotfiles {
            if !matches_condition_lists(
                &raw_dotfile.os,
                &raw_dotfile.hosts,
                &raw_dotfile.profiles,
                ctx,
                &active_profiles,
            ) || !matches_users(&raw_dotfile.users, ctx)
            {
                continue;
            }
            let id = raw_dotfile
                .id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| raw_dotfile.source.replace('\\', "/"));
            let spec = DotfileSpec {
                id,
                source: raw_dotfile.source,
                target: raw_dotfile.target,
                mode: raw_dotfile.mode,
                when_parent_exists: raw_dotfile.when_parent_exists,
            };
            // 后加载的更具体分片（如 `hosts/<hostname>/config.d/*.toml`）按 `id` 覆盖同标识条目
            if let Some(existing) = dotfiles_entries.iter_mut().find(|e| e.id == spec.id) {
                *existing = spec;
            } else {
                dotfiles_entries.push(spec);
            }
        }

        for spec in raw.tasks {
            if let Some(first) = seen_names.get(&spec.name) {
                return Err(CoreError::DuplicateTask {
                    name: spec.name,
                    first: first.clone(),
                    second: path,
                });
            }
            seen_names.insert(spec.name.clone(), path.clone());

            if excluded.contains(&spec.name) {
                continue;
            }
            if !matches_filters(&spec, ctx, &active_profiles) {
                continue;
            }

            let task = build_managed_task(spec, &vars, path.clone(), is_system_only)?;
            filtered_tasks.push(task);
        }
    }

    // 将 `[env.system.vars]` / `[env.user.vars]` 拓扑展开后并入下游展开上下文，
    // 使 `[shims]` 可直接引用同配置中声明的 `%GUI%` / `%CLI%`（`local.toml` 仍保持最高优先级）。
    if !env_cfg.is_empty()
        && let Ok(resolved_env) = crate::env_sync::build_expanded_context(&env_cfg, &vars)
    {
        for (k, v) in resolved_env {
            vars.insert(k, v);
        }
        for (k, v) in &local_profile.vars {
            vars.insert(k.clone(), v.clone());
        }
    }

    let sorted_tasks = topological_sort(filtered_tasks)?;
    Ok(LoadedConfig {
        runtime,
        active_profiles,
        tasks: sorted_tasks,
        env: env_cfg,
        shims: shims_cfg,
        dotfiles: DotfilesConfig {
            entries: dotfiles_entries,
        },
        expansion_vars: vars,
    })
}

fn load_local_profile(path: &Path) -> Result<LocalProfileConfig, CoreError> {
    if !path.exists() {
        return Ok(LocalProfileConfig::default());
    }
    let content = fs::read_to_string(path)?;
    toml::from_str(&content).map_err(|source| CoreError::TomlParse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })
}

fn collect_fragments(
    dir: &Path,
    is_system_only: bool,
    out: &mut Vec<(PathBuf, bool)>,
) -> Result<(), CoreError> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("toml") {
            entries.push(path);
        }
    }
    // 按文件名排序保证合并顺序完全确定
    entries.sort();
    for path in entries {
        out.push((path, is_system_only));
    }
    Ok(())
}

fn matches_condition_lists(
    os: &[PlatformKind],
    hosts: &[String],
    profiles: &[String],
    ctx: &LoadContext,
    active_profiles: &BTreeSet<String>,
) -> bool {
    if !os.is_empty() && !os.contains(&ctx.platform) {
        return false;
    }
    if !hosts.is_empty() && !hosts.iter().any(|h| h.eq_ignore_ascii_case(&ctx.hostname)) {
        return false;
    }
    if !profiles.is_empty() && !profiles.iter().any(|p| active_profiles.contains(p)) {
        return false;
    }
    true
}

fn matches_users(users: &[String], ctx: &LoadContext) -> bool {
    if users.is_empty() {
        return true;
    }
    // Windows 用户名忽略大小写，Unix/Linux 区分大小写
    if ctx.platform == PlatformKind::Windows {
        users.iter().any(|u| u.eq_ignore_ascii_case(&ctx.username))
    } else {
        users.iter().any(|u| u == &ctx.username)
    }
}

fn matches_filters(
    spec: &RawTaskSpec,
    ctx: &LoadContext,
    active_profiles: &BTreeSet<String>,
) -> bool {
    if !matches_condition_lists(&spec.os, &spec.hosts, &spec.profiles, ctx, active_profiles) {
        return false;
    }
    matches_users(&spec.users, ctx)
}

/// 解析宿主机「文档」目录（Windows 通过 `SHGetKnownFolderPath(FOLDERID_Documents)` 兼容 OneDrive / 盘符重定向）。
#[cfg(target_os = "windows")]
fn resolve_host_documents_dir(home_dir: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // FOLDERID_Documents = {FDD39AD0-238F-46AF-ADB4-6C85480369C7}
    const FOLDERID_DOCUMENTS: Guid = Guid {
        data1: 0xFDD3_9AD0,
        data2: 0x238F,
        data3: 0x46AF,
        data4: [0xAD, 0xB4, 0x6C, 0x85, 0x48, 0x03, 0x69, 0xC7],
    };

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const Guid,
            flags: u32,
            token: *mut std::ffi::c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(pv: *mut std::ffi::c_void);
    }

    let mut raw_ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: 传入静态合法的 FOLDERID_DOCUMENTS GUID 与有效输出指针；成功返回后读取以 NUL 结尾的 UTF-16 路径并立即释放。
    let hr =
        unsafe { SHGetKnownFolderPath(&FOLDERID_DOCUMENTS, 0, std::ptr::null_mut(), &mut raw_ptr) };
    if hr == 0 && !raw_ptr.is_null() {
        let mut len = 0usize;
        // SAFETY: Windows 保证 SHGetKnownFolderPath 成功返回以 NUL 结尾的 UTF-16 字符串。
        unsafe {
            while *raw_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(raw_ptr, len);
            let path = PathBuf::from(OsString::from_wide(slice));
            CoTaskMemFree(raw_ptr.cast());
            if !path.as_os_str().is_empty() {
                return path;
            }
        }
    } else if !raw_ptr.is_null() {
        // SAFETY: 若 Windows 在非零 HRESULT 下仍分配了缓冲区，同样释放防止泄漏。
        unsafe {
            CoTaskMemFree(raw_ptr.cast());
        }
    }
    home_dir.join("Documents")
}

/// 解析非 Windows 宿主机默认「文档」目录。
#[cfg(not(target_os = "windows"))]
fn resolve_host_documents_dir(home_dir: &Path) -> PathBuf {
    home_dir.join("Documents")
}

fn merge_env_config(target: &mut EnvSyncConfig, raw: RawEnvConfig) {
    if let Some(v) = raw.prune_missing_path {
        target.prune_missing_path = v;
    }
    if let Some(v) = raw.clean_user_shadows {
        target.clean_user_shadows = v;
    }
    if let Some(sys) = raw.system {
        if let Some(v) = sys.expand_values {
            target.system.expand_values = v;
        }
        target.system.vars.extend(sys.vars);
        target.system.path.extend(sys.path);
    }
    if let Some(usr) = raw.user {
        if let Some(v) = usr.expand_values {
            target.user.expand_values = v;
        }
        target.user.vars.extend(usr.vars);
        target.user.path.extend(usr.path);
    }
}

fn merge_shims_config(target: &mut ShimsConfig, raw: RawShimsConfig) {
    target.roots.extend(raw.roots);
    if let Some(dir) = raw.output_dir {
        target.output_dir = Some(dir);
    }
    if let Some(lt) = raw.launcher_type {
        target.launcher_type = Some(lt);
    }
    if let Some(v) = raw.skip_existing_start_menu {
        target.skip_existing_start_menu = v;
    }
    if let Some(v) = raw.sync_start_menu {
        target.sync_start_menu = v;
    }
    target.startup_apps.extend(raw.startup_apps);
    target.ignore.extend(raw.ignore);
    target.pin.extend(raw.pin);
    target.extra.extend(raw.extra);
}

fn build_managed_task(
    spec: RawTaskSpec,
    vars: &BTreeMap<String, String>,
    source_path: PathBuf,
    from_system_only_dir: bool,
) -> Result<ManagedTask, CoreError> {
    let command = expand_vars(&spec.command, vars)?;
    let mut args = Vec::with_capacity(spec.args.len());
    for arg in spec.args {
        args.push(expand_vars(&arg, vars)?);
    }
    let workdir = match spec.workdir {
        Some(dir) => Some(PathBuf::from(expand_vars(&dir, vars)?)),
        None => None,
    };
    let mut env = BTreeMap::new();
    for (k, v) in spec.env {
        env.insert(k, expand_vars(&v, vars)?);
    }

    let delay_ms = match spec.delay {
        Some(raw) => parse_duration_ms(&raw)?,
        None => 0,
    };

    let readiness = match spec.ready_tcp {
        Some(addr) => {
            let timeout_ms = match spec.ready_timeout {
                Some(raw) => parse_duration_ms(&raw)?,
                None => 10_000,
            };
            Some(ReadinessProbe::Tcp {
                addr: expand_vars(&addr, vars)?,
                timeout_ms,
            })
        }
        None => None,
    };

    let mut restart_policy = RestartPolicy::default();
    if let Some(raw) = spec.restart {
        if let Some(v) = raw.initial_backoff {
            restart_policy.initial_backoff_ms = parse_duration_ms(&v)?;
        }
        if let Some(v) = raw.max_backoff {
            restart_policy.max_backoff_ms = parse_duration_ms(&v)?;
        }
        if let Some(v) = raw.stable_window {
            restart_policy.stable_window_ms = parse_duration_ms(&v)?;
        }
        if let Some(v) = raw.max_consecutive_failures {
            restart_policy.max_consecutive_failures = v;
        }
    }

    let mut log_config = LogConfig::default();
    if let Some(raw) = spec.log {
        if let Some(mb) = raw.max_mb {
            log_config.max_bytes = mb.saturating_mul(1024 * 1024);
        }
        if let Some(files) = raw.max_files {
            log_config.max_files = files;
        }
    }

    let run_as = match spec.run_as {
        Some(raw) => {
            let expanded = expand_vars(&raw, vars)?;
            let trimmed = expanded.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let run_as_password = match spec.run_as_password {
        Some(raw) => {
            let expanded = expand_vars(&raw, vars)?;
            if expanded.is_empty() {
                None
            } else {
                Some(expanded)
            }
        }
        None => None,
    };

    Ok(ManagedTask {
        name: spec.name,
        command,
        args,
        workdir,
        env,
        kind: spec.kind,
        scope: spec.scope,
        privilege: spec.privilege,
        delay_ms,
        after: spec.after,
        readiness,
        if_not_running: spec.if_not_running.unwrap_or(spec.kind == TaskKind::GuiApp),
        retry_on_failure: spec.retry_on_failure,
        manual: spec.manual,
        run_as,
        run_as_password,
        restart_policy,
        log_config,
        source_path: Some(source_path),
        from_system_only_dir,
    })
}

/// 展开 `${VAR}` 与 `%VAR%` 两种变量占位符，支持嵌套展开并限制最大递归深度。
pub fn expand_vars(input: &str, vars: &BTreeMap<String, String>) -> Result<String, CoreError> {
    const MAX_DEPTH: usize = 8;
    let mut current = input.to_string();

    for _ in 0..MAX_DEPTH {
        let next = expand_once(&current, vars);
        if next == current {
            return Ok(current);
        }
        current = next;
    }

    if expand_once(&current, vars) != current {
        return Err(CoreError::VariableExpansionDepth {
            input: input.to_string(),
        });
    }
    Ok(current)
}

fn expand_once(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        // 识别 `${VAR}` 语法
        if chars[i] == '$'
            && i + 1 < chars.len()
            && chars[i + 1] == '{'
            && let Some(end) = chars[i + 2..].iter().position(|&c| c == '}')
        {
            let key: String = chars[i + 2..i + 2 + end].iter().collect();
            if let Some(val) = lookup_var(&key, vars) {
                out.push_str(val);
                i = i + 2 + end + 1;
                continue;
            }
        }
        // 识别 `%VAR%` 语法（兼容 Windows 路径习惯）
        if chars[i] == '%'
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '%')
            && end > 0
        {
            let key: String = chars[i + 1..i + 1 + end].iter().collect();
            if let Some(val) = lookup_var(&key, vars) {
                out.push_str(val);
                i = i + 1 + end + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }

    out
}

fn lookup_var<'a>(key: &str, vars: &'a BTreeMap<String, String>) -> Option<&'a str> {
    if let Some(v) = vars.get(key) {
        return Some(v.as_str());
    }
    // 兼容 Windows 环境变量大小写不敏感习惯
    vars.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// 解析简明时长字符串（支持 `ms`、`s`、`m` 后缀）。
pub fn parse_duration_ms(raw: &str) -> Result<u64, CoreError> {
    let trimmed = raw.trim();
    if let Some(num) = trimmed.strip_suffix("ms") {
        let value: u64 = num.trim().parse().map_err(|_| CoreError::InvalidDuration {
            value: raw.to_string(),
            reason: String::from("expected unsigned integer before ms"),
        })?;
        return Ok(value);
    }
    if let Some(num) = trimmed.strip_suffix('s') {
        let value: u64 = num.trim().parse().map_err(|_| CoreError::InvalidDuration {
            value: raw.to_string(),
            reason: String::from("expected unsigned integer before s"),
        })?;
        return Ok(value.saturating_mul(1_000));
    }
    if let Some(num) = trimmed.strip_suffix('m') {
        let value: u64 = num.trim().parse().map_err(|_| CoreError::InvalidDuration {
            value: raw.to_string(),
            reason: String::from("expected unsigned integer before m"),
        })?;
        return Ok(value.saturating_mul(60_000));
    }
    Err(CoreError::InvalidDuration {
        value: raw.to_string(),
        reason: String::from("expected suffix ms, s, or m"),
    })
}

/// 按 Kahn 算法对任务依赖图进行稳定拓扑排序，并检测未知依赖或环依赖。
pub fn topological_sort(tasks: Vec<ManagedTask>) -> Result<Vec<ManagedTask>, CoreError> {
    let mut index_by_name: HashMap<String, usize> = HashMap::with_capacity(tasks.len());
    for (idx, task) in tasks.iter().enumerate() {
        index_by_name.insert(task.name.clone(), idx);
    }

    let mut indegree = vec![0usize; tasks.len()];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); tasks.len()];

    for (idx, task) in tasks.iter().enumerate() {
        for dep in &task.after {
            let Some(&dep_idx) = index_by_name.get(dep) else {
                return Err(CoreError::UnknownDependency {
                    task: task.name.clone(),
                    dependency: dep.clone(),
                });
            };
            dependents[dep_idx].push(idx);
            indegree[idx] += 1;
        }
    }

    let mut queue: VecDeque<usize> = VecDeque::new();
    for (idx, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            queue.push_back(idx);
        }
    }

    let mut order: Vec<usize> = Vec::with_capacity(tasks.len());
    while let Some(u) = queue.pop_front() {
        order.push(u);
        for &v in &dependents[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                queue.push_back(v);
            }
        }
    }

    if order.len() != tasks.len() {
        let remaining: Vec<String> = tasks
            .iter()
            .enumerate()
            .filter(|(idx, _)| indegree[*idx] > 0)
            .map(|(_, t)| t.name.clone())
            .collect();
        return Err(CoreError::DependencyCycle {
            cycle: remaining.join(" -> "),
        });
    }

    let mut slots: Vec<Option<ManagedTask>> = tasks.into_iter().map(Some).collect();
    let mut sorted = Vec::with_capacity(order.len());
    for idx in order {
        if let Some(task) = slots[idx].take() {
            sorted.push(task);
        }
    }
    Ok(sorted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_ctx(dir: &Path, platform: PlatformKind, hostname: &str) -> LoadContext {
        let mut env_vars = BTreeMap::new();
        env_vars.insert(String::from("APP_ROOT"), String::from("/opt/apps"));
        LoadContext {
            platform,
            hostname: hostname.to_string(),
            username: String::from("example-user"),
            env_vars,
            extra_profiles: Vec::new(),
            config_dir: dir.to_path_buf(),
            data_dir: dir.join("data"),
            home_dir: PathBuf::from("/home/example"),
        }
    }

    #[test]
    fn loads_fragments_expands_vars_filters_and_sorts_dag() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::create_dir_all(tmp.path().join("config.d")).expect("create config.d");

        fs::write(
            tmp.path().join("config.toml"),
            r#"
[runtime]
strict_elevated_acl = true

[[tasks]]
name = "example-client"
command = "${APP_ROOT}/client"
args = ["--home", "%HOME%"]
kind = "gui_app"
after = ["example-daemon"]
delay = "2s"
"#,
        )
        .expect("write config.toml");

        fs::write(
            tmp.path().join("config.d/10-daemon.toml"),
            r#"
[[tasks]]
name = "example-daemon"
command = "%APP_ROOT%/daemon"
kind = "daemon"
scope = "system"
ready_tcp = "127.0.0.1:18080"
ready_timeout = "5s"
profiles = ["dev"]

[[tasks]]
name = "windows-only-app"
command = "C:/Tools/example.exe"
os = ["windows"]
"#,
        )
        .expect("write fragment");

        fs::write(
            tmp.path().join("local.toml"),
            r#"
profiles = ["dev"]
"#,
        )
        .expect("write local.toml");

        let ctx = test_ctx(tmp.path(), PlatformKind::Linux, "workstation-a");
        let loaded = load_from_dir(&ctx).expect("load config");

        assert!(loaded.runtime.strict_elevated_acl);
        assert_eq!(loaded.tasks.len(), 2);
        // 拓扑排序应确保前置依赖 example-daemon 排在 example-client 之前
        assert_eq!(loaded.tasks[0].name, "example-daemon");
        assert_eq!(loaded.tasks[1].name, "example-client");
        assert_eq!(loaded.tasks[0].command, "/opt/apps/daemon");
        assert_eq!(loaded.tasks[1].args, vec!["--home", "/home/example"]);
        assert_eq!(loaded.tasks[1].delay_ms, 2_000);
        assert_eq!(
            loaded.tasks[0].readiness,
            Some(ReadinessProbe::Tcp {
                addr: String::from("127.0.0.1:18080"),
                timeout_ms: 5_000,
            })
        );
    }

    #[test]
    fn rejects_duplicate_task_names_across_fragments() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::create_dir_all(tmp.path().join("config.d")).expect("create config.d");

        fs::write(
            tmp.path().join("config.toml"),
            "[[tasks]]\nname = \"dup\"\ncommand = \"a\"\n",
        )
        .expect("write main");
        fs::write(
            tmp.path().join("config.d/01.toml"),
            "[[tasks]]\nname = \"dup\"\ncommand = \"b\"\n",
        )
        .expect("write fragment");

        let ctx = test_ctx(tmp.path(), PlatformKind::Linux, "host-a");
        let err = load_from_dir(&ctx).expect_err("duplicate must fail");
        assert!(matches!(err, CoreError::DuplicateTask { name, .. } if name == "dup"));
    }

    #[test]
    fn detects_dependency_cycles() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::write(
            tmp.path().join("config.toml"),
            r#"
[[tasks]]
name = "task-a"
command = "a"
after = ["task-b"]

[[tasks]]
name = "task-b"
command = "b"
after = ["task-a"]
"#,
        )
        .expect("write cyclic config");

        let ctx = test_ctx(tmp.path(), PlatformKind::Linux, "host-a");
        let err = load_from_dir(&ctx).expect_err("cycle must fail");
        assert!(matches!(err, CoreError::DependencyCycle { .. }));
    }

    #[test]
    fn local_exclude_tasks_omits_specified_task() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::write(
            tmp.path().join("config.toml"),
            r#"
[[tasks]]
name = "keep-me"
command = "a"

[[tasks]]
name = "skip-me"
command = "b"
"#,
        )
        .expect("write config");
        fs::write(
            tmp.path().join("local.toml"),
            "exclude_tasks = [\"skip-me\"]\n",
        )
        .expect("write local");

        let ctx = test_ctx(tmp.path(), PlatformKind::Linux, "host-a");
        let loaded = load_from_dir(&ctx).expect("load config");
        assert_eq!(loaded.tasks.len(), 1);
        assert_eq!(loaded.tasks[0].name, "keep-me");
    }

    #[test]
    fn detects_variable_expansion_cycles() {
        let mut vars = BTreeMap::new();
        vars.insert(String::from("A"), String::from("${B}"));
        vars.insert(String::from("B"), String::from("${A}"));
        let err = expand_vars("${A}", &vars).expect_err("recursive expansion must fail");
        assert!(matches!(err, CoreError::VariableExpansionDepth { .. }));
    }

    #[test]
    fn merges_env_and_shims_fragments_with_os_and_profile_filters() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::create_dir_all(tmp.path().join("config.d")).expect("create config.d");

        fs::write(
            tmp.path().join("config.toml"),
            r#"
[env]
prune_missing_path = true

[env.user.vars]
BASE_VAR = "base"

[shims]
roots = ["/apps/common"]
ignore = ["Temp"]
"#,
        )
        .expect("write config.toml");

        // 仅在 Linux + dev profile 生效的分片
        fs::write(
            tmp.path().join("config.d/10-linux.toml"),
            r#"
[env]
os = ["linux"]
profiles = ["dev"]

[env.user]
path = ["/opt/dev/bin"]
[env.user.vars]
DEV_TOOL = "enabled"

[shims]
os = ["linux"]
profiles = ["dev"]
roots = ["/apps/dev"]
[shims.pin]
MyApp = "bin/myapp"
[shims.extra]
helper = "/opt/dev/bin/helper"
"#,
        )
        .expect("write linux fragment");

        // 仅在 Windows 生效的分片（在 Linux 上必须被过滤）
        fs::write(
            tmp.path().join("config.d/20-windows.toml"),
            r#"
[env]
os = ["windows"]
prune_missing_path = false
[env.system.vars]
WIN_ONLY = "1"

[shims]
os = ["windows"]
roots = ['Z:\-']
"#,
        )
        .expect("write windows fragment");

        fs::write(tmp.path().join("local.toml"), "profiles = [\"dev\"]\n")
            .expect("write local.toml");

        let ctx = test_ctx(tmp.path(), PlatformKind::Linux, "workstation");
        let loaded = load_from_dir(&ctx).expect("load config");

        assert!(loaded.env.prune_missing_path);
        assert_eq!(
            loaded.env.user.vars.get("BASE_VAR").map(String::as_str),
            Some("base")
        );
        assert_eq!(
            loaded.env.user.vars.get("DEV_TOOL").map(String::as_str),
            Some("enabled")
        );
        assert!(!loaded.env.system.vars.contains_key("WIN_ONLY"));
        assert_eq!(loaded.env.user.path, vec![String::from("/opt/dev/bin")]);
        assert_eq!(
            loaded.shims.roots,
            vec![String::from("/apps/common"), String::from("/apps/dev")]
        );
        assert_eq!(
            loaded.shims.pin.get("MyApp").map(String::as_str),
            Some("bin/myapp")
        );
        assert_eq!(
            loaded.shims.extra.get("helper").map(String::as_str),
            Some("/opt/dev/bin/helper")
        );
    }

    #[test]
    fn expansion_vars_inherits_declared_env_vars_for_shims_roots() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let gui_root = tmp.path().join("gui-apps");
        fs::create_dir_all(&gui_root).expect("mkdir");
        let gui_str = gui_root.to_string_lossy().replace('\\', "/");

        let config_toml = format!(
            r#"
[env.system.vars]
GUI = "{gui_str}"
APPS_DIR = "%GUI%/sub"

[shims]
roots = ["%GUI%"]
"#
        );
        fs::write(tmp.path().join("config.toml"), config_toml).expect("write config");

        let ctx = LoadContext {
            platform: PlatformKind::Windows,
            hostname: String::from("pc2"),
            username: String::from("example-user"),
            env_vars: BTreeMap::new(),
            extra_profiles: Vec::new(),
            config_dir: tmp.path().to_path_buf(),
            data_dir: tmp.path().to_path_buf(),
            home_dir: tmp.path().to_path_buf(),
        };

        let loaded = load_from_dir(&ctx).expect("load config");
        assert_eq!(
            loaded.expansion_vars.get("GUI").map(String::as_str),
            Some(gui_str.as_str())
        );
        assert_eq!(
            loaded.expansion_vars.get("APPS_DIR").map(String::as_str),
            Some(format!("{gui_str}/sub").as_str())
        );
    }

    #[test]
    fn parses_retry_on_failure_daemon_takeover_and_unlimited_restart_policy() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let config_toml = r#"
[[tasks]]
name = "ensure-tool"
command = "pwsh"
args = ["-Command", "exit 0"]
kind = "oneshot_script"
retry_on_failure = true

[tasks.restart]
initial_backoff = "2s"
max_backoff = "60s"
max_consecutive_failures = 0

[[tasks]]
name = "tool-daemon"
command = "dagu"
args = ["start-all"]
kind = "daemon"
after = ["ensure-tool"]
if_not_running = true
ready_tcp = "127.0.0.1:8080"

[tasks.restart]
max_consecutive_failures = 0
"#;
        fs::write(tmp.path().join("config.toml"), config_toml).expect("write config");

        let ctx = LoadContext {
            platform: PlatformKind::Windows,
            hostname: String::from("pc1"),
            username: String::from("example-user"),
            env_vars: BTreeMap::new(),
            extra_profiles: Vec::new(),
            config_dir: tmp.path().to_path_buf(),
            data_dir: tmp.path().to_path_buf(),
            home_dir: tmp.path().to_path_buf(),
        };

        let loaded = load_from_dir(&ctx).expect("load config");
        let ensure = loaded.find_task("ensure-tool").expect("ensure task");
        assert!(ensure.retry_on_failure);
        assert_eq!(ensure.restart_policy.max_consecutive_failures, 0);
        assert_eq!(ensure.restart_policy.initial_backoff_ms, 2_000);
        assert_eq!(ensure.restart_policy.max_backoff_ms, 60_000);

        let daemon = loaded.find_task("tool-daemon").expect("daemon task");
        assert!(daemon.if_not_running);
        assert_eq!(daemon.restart_policy.max_consecutive_failures, 0);
    }

    #[test]
    fn filters_tasks_by_users_with_platform_case_sensitivity() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::write(
            tmp.path().join("config.toml"),
            r#"
[[tasks]]
name = "all-users"
command = "echo all"

[[tasks]]
name = "alice-exact"
command = "echo alice"
users = ["Alice"]

[[tasks]]
name = "bob-only"
command = "echo bob"
users = ["bob"]
"#,
        )
        .expect("write config.toml");

        // Windows 下忽略大小写：alice 命中 ["Alice"]，空 users 保留，bob-only 过滤
        let mut win_ctx = test_ctx(tmp.path(), PlatformKind::Windows, "pc1");
        win_ctx.username = String::from("alice");
        let win_loaded = load_from_dir(&win_ctx).expect("load windows config");
        let win_names: Vec<&str> = win_loaded.tasks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(win_names, vec!["all-users", "alice-exact"]);

        // Unix 下区分大小写：alice 不命中 ["Alice"]
        let mut unix_lower_ctx = test_ctx(tmp.path(), PlatformKind::Linux, "host-a");
        unix_lower_ctx.username = String::from("alice");
        let unix_lower_loaded = load_from_dir(&unix_lower_ctx).expect("load unix lower config");
        let unix_lower_names: Vec<&str> = unix_lower_loaded
            .tasks
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(unix_lower_names, vec!["all-users"]);

        // Unix 下区分大小写：Alice 精确命中 ["Alice"]
        let mut unix_exact_ctx = test_ctx(tmp.path(), PlatformKind::Linux, "host-a");
        unix_exact_ctx.username = String::from("Alice");
        let unix_exact_loaded = load_from_dir(&unix_exact_ctx).expect("load unix exact config");
        let unix_exact_names: Vec<&str> = unix_exact_loaded
            .tasks
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(unix_exact_names, vec!["all-users", "alice-exact"]);
    }

    #[test]
    fn loads_host_overlay_local_toml_and_config_d_with_root_local_override() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::create_dir_all(tmp.path().join("hosts/Node-Alpha/config.d"))
            .expect("create host overlay dir");
        fs::write(
            tmp.path().join("config.toml"),
            r#"
[[tasks]]
name = "shared-svc"
command = "${SHARED_BIN}"
args = ["${PORT}"]
"#,
        )
        .expect("write root config");
        fs::write(
            tmp.path().join("hosts/Node-Alpha/local.toml"),
            r#"
[vars]
SHARED_BIN = "/opt/node-alpha/bin/svc"
PORT = "8080"
HOST_ONLY = "alpha"
"#,
        )
        .expect("write host local.toml");
        fs::write(
            tmp.path().join("hosts/Node-Alpha/config.d/extra.toml"),
            r#"
[[tasks]]
name = "host-extra"
command = "echo"
args = ["${HOST_ONLY}"]
"#,
        )
        .expect("write host config.d");
        // 根目录 local.toml 仅覆盖 PORT，保留宿主 local.toml 的其余变量
        fs::write(
            tmp.path().join("local.toml"),
            r#"
[vars]
PORT = "9090"
"#,
        )
        .expect("write root local.toml");

        // Windows 下目录名大小写不敏感匹配 Node-Alpha
        let ctx = test_ctx(tmp.path(), PlatformKind::Windows, "node-alpha");
        let loaded = load_from_dir(&ctx).expect("load with host overlay");

        let shared = loaded.find_task("shared-svc").expect("shared-svc");
        assert_eq!(shared.command, "/opt/node-alpha/bin/svc");
        assert_eq!(shared.args, vec![String::from("9090")]);

        let extra = loaded.find_task("host-extra").expect("host-extra");
        assert_eq!(extra.args, vec![String::from("alpha")]);
    }

    #[test]
    fn loads_dotfiles_with_filters_host_override_and_builtin_vars() {
        let tmp = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(tmp.path().join("config.d")).expect("mkdir config.d");
        fs::create_dir_all(tmp.path().join("hosts/Node-Alpha/config.d"))
            .expect("mkdir host config.d");

        fs::write(
            tmp.path().join("config.d/dotfiles.toml"),
            r#"
[[dotfiles]]
id = "clash-script"
source = "dotfiles/shared/clash/Script.js"
target = "${HOME}/clash/Script.js"

[[dotfiles]]
id = "pwsh-shim"
source = "dotfiles/shared/pwsh/profile-shim.ps1"
target = "${DOCUMENTS}/PowerShell/Microsoft.PowerShell_profile.ps1"
mode = "copy"
os = ["windows"]

[[dotfiles]]
id = "other-user-only"
source = "dotfiles/other.conf"
target = "${HOME}/other.conf"
users = ["someone-else"]
"#,
        )
        .expect("write shared dotfiles.toml");

        fs::write(
            tmp.path().join("hosts/Node-Alpha/config.d/dotfiles.toml"),
            r#"
[[dotfiles]]
id = "clash-script"
source = "dotfiles/hosts/Node-Alpha/Script.js"
target = "${HOME}/clash/Script.js"
mode = "copy"
users = ["tester"]
"#,
        )
        .expect("write host override");

        let mut ctx = test_ctx(tmp.path(), PlatformKind::Windows, "node-alpha");
        ctx.username = String::from("Tester");
        let loaded = load_from_dir(&ctx).expect("load dotfiles");

        assert_eq!(
            loaded.expansion_vars.get("HOSTNAME").map(String::as_str),
            Some("node-alpha")
        );
        assert_eq!(
            loaded.expansion_vars.get("USERNAME").map(String::as_str),
            Some("Tester")
        );
        assert!(loaded.expansion_vars.contains_key("DOCUMENTS"));

        assert_eq!(loaded.dotfiles.entries.len(), 2);
        let clash = loaded
            .dotfiles
            .entries
            .iter()
            .find(|e| e.id == "clash-script")
            .expect("clash-script");
        assert_eq!(clash.source, "dotfiles/hosts/Node-Alpha/Script.js");
        assert_eq!(clash.mode, DotfileMode::Copy);

        let pwsh = loaded
            .dotfiles
            .entries
            .iter()
            .find(|e| e.id == "pwsh-shim")
            .expect("pwsh-shim");
        assert_eq!(pwsh.mode, DotfileMode::Copy);
    }
}
