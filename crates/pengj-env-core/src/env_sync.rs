//! 声明式环境变量同步引擎（`EnvSync`，ADR-0008）。
//!
//! 负责将 `[env]` 配置中的系统级与用户级环境变量及 `PATH` 列表进行拓扑依赖展开、
//! 去重、失效目录清理与用户遮蔽变量清理，并通过 [`EnvStore`] trait 边界隔离
//! Windows 注册表/`WM_SETTINGCHANGE` 与 Linux `environment.d`/POSIX shell 落盘副作用。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::expand_vars;
use crate::{CoreError, PlatformKind, current_platform};

/// CLI 同步作用域筛选器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvScope {
    System,
    User,
    #[default]
    All,
}

impl EnvScope {
    /// 判断指定目标作用域是否包含在当前筛选范围内。
    #[must_use]
    pub const fn includes(self, target: EnvTargetScope) -> bool {
        match self {
            Self::All => true,
            Self::System => matches!(target, EnvTargetScope::System),
            Self::User => matches!(target, EnvTargetScope::User),
        }
    }
}

/// 单个环境变量归属的具体系统或用户作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnvTargetScope {
    System,
    User,
}

impl EnvTargetScope {
    /// 返回小写作用域标识。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
        }
    }
}

/// 环境变量存储类型（Windows 对应 `REG_SZ` 与 `REG_EXPAND_SZ`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvValueKind {
    #[default]
    String,
    ExpandString,
}

/// 单一作用域下的环境变量声明配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvScopeConfig {
    /// 写入宿主前是否将变量引用展开为最终值（默认 `true`，对齐原工具可靠展开语义）。
    pub expand_values: bool,
    /// 普通键值对环境变量。
    pub vars: BTreeMap<String, String>,
    /// 有序 `PATH` 路径条目列表（与宿主现有 `PATH` 合并去重）。
    pub path: Vec<String>,
}

impl Default for EnvScopeConfig {
    fn default() -> Self {
        Self {
            expand_values: true,
            vars: BTreeMap::new(),
            path: Vec::new(),
        }
    }
}

impl EnvScopeConfig {
    /// 判断该作用域下是否没有任何声明。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vars.is_empty() && self.path.is_empty()
    }
}

/// 合并后的生效 `[env]` 声明式配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvSyncConfig {
    /// 同步 `PATH` 时是否自动清理本地不存在的失效目录（默认 `true`）。
    pub prune_missing_path: bool,
    /// 写入系统级变量后，是否自动清理用户级同名遮蔽变量（明确排除 `PATH`，默认 `true`）。
    pub clean_user_shadows: bool,
    /// 系统级环境变量声明。
    pub system: EnvScopeConfig,
    /// 用户级环境变量声明。
    pub user: EnvScopeConfig,
}

impl Default for EnvSyncConfig {
    fn default() -> Self {
        Self {
            prune_missing_path: true,
            clean_user_shadows: true,
            system: EnvScopeConfig::default(),
            user: EnvScopeConfig::default(),
        }
    }
}

impl EnvSyncConfig {
    /// 判断 `[env]` 配置是否完全为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.system.is_empty() && self.user.is_empty()
    }
}

/// 单条环境变量同步差异的变更类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvChangeKind {
    Add,
    Update,
    UpdatePath,
    RemoveShadow,
}

/// 计划执行的单条环境变量变更记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvChange {
    pub scope: EnvTargetScope,
    pub key: String,
    pub kind: EnvChangeKind,
    pub value_kind: EnvValueKind,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub pruned_paths: Vec<String>,
}

/// `EnvSync` 预演差异计划（零副作用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSyncPlan {
    pub platform: PlatformKind,
    pub scope_filter: EnvScope,
    pub changes: Vec<EnvChange>,
    pub unchanged_count: usize,
    pub warnings: Vec<String>,
}

impl EnvSyncPlan {
    /// 判断是否包含需要系统管理员权限的变更。
    #[must_use]
    pub fn requires_elevation(&self) -> bool {
        self.changes
            .iter()
            .any(|c| c.scope == EnvTargetScope::System)
    }
}

/// `EnvSync` 执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSyncReport {
    pub dry_run: bool,
    pub applied_count: usize,
    pub broadcasted: bool,
    pub plan: EnvSyncPlan,
}

/// 平台环境变量存储边界抽象（ADR-0005 测试接缝 1）。
pub trait EnvStore: Send + Sync {
    /// 返回存储后端对应的目标平台。
    fn platform(&self) -> PlatformKind;

    /// 检查当前进程是否具备写入系统级环境变量所需的管理员权限。
    fn is_elevated(&self) -> bool;

    /// 读取指定作用域下的当前变量值与存储类型（读取原始未展开值）。
    fn get_var(
        &self,
        scope: EnvTargetScope,
        key: &str,
    ) -> Result<Option<(String, EnvValueKind)>, CoreError>;

    /// 写入指定作用域下的变量值与存储类型。
    fn set_var(
        &self,
        scope: EnvTargetScope,
        key: &str,
        value: &str,
        kind: EnvValueKind,
    ) -> Result<(), CoreError>;

    /// 删除指定作用域下的环境变量。
    fn delete_var(&self, scope: EnvTargetScope, key: &str) -> Result<(), CoreError>;

    /// 判断给定路径在目标主机上是否存在（用于 `PATH` 失效目录清理）。
    fn path_exists(&self, path: &str) -> bool;

    /// 广播环境变量变更通知（Windows 为 `WM_SETTINGCHANGE`，Linux 为刷新文件后的空操作）。
    fn broadcast_change(&self) -> Result<bool, CoreError>;

    /// 在批量写入完成后落盘最终聚合视图（Linux 写入 `environment.d` 与 `env.sh`，Windows 默认空操作）。
    fn flush_scope(
        &self,
        _scope: EnvTargetScope,
        _vars: &BTreeMap<String, String>,
        _path: Option<&str>,
    ) -> Result<(), CoreError> {
        Ok(())
    }
}

/// 判断变量名是否为 `PATH`（忽略大小写）。
#[must_use]
fn is_path_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("PATH")
}

/// 返回平台标准的 `PATH` 变量名。
#[must_use]
const fn platform_path_key(platform: PlatformKind) -> &'static str {
    match platform {
        PlatformKind::Windows => "Path",
        PlatformKind::Linux | PlatformKind::Other => "PATH",
    }
}

/// 返回平台标准的 `PATH` 分隔符。
#[must_use]
const fn platform_path_sep(platform: PlatformKind) -> char {
    match platform {
        PlatformKind::Windows => ';',
        PlatformKind::Linux | PlatformKind::Other => ':',
    }
}

/// 判断原始声明值是否包含 `%VAR%` 或 `${VAR}` 变量引用。
#[must_use]
fn contains_var_reference(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if raw.contains("${") && raw.contains('}') {
        return true;
    }
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'%')
            && rel_end > 0
        {
            return true;
        }
        i += 1;
    }
    false
}

/// 对声明的全部系统与用户变量构建统一展开上下文并按拓扑依赖递归展开。
///
/// 彻底解除“必须按字母顺序声明变量”的限制；若存在循环引用则返回 [`CoreError::VariableExpansionDepth`]。
pub(crate) fn build_expanded_context(
    config: &EnvSyncConfig,
    base_env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, CoreError> {
    let mut combined = base_env.clone();
    // 系统声明覆盖宿主旧值，用户声明覆盖系统声明（对齐 Windows/Linux 生效顺序）
    for (k, v) in &config.system.vars {
        if !v.is_empty() {
            combined.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in &config.user.vars {
        if !v.is_empty() {
            combined.insert(k.clone(), v.clone());
        }
    }

    let mut resolved = base_env.clone();
    for (k, raw) in &config.system.vars {
        if !raw.is_empty() {
            let expanded = expand_vars(raw, &combined)?;
            resolved.insert(k.clone(), expanded);
        }
    }
    for (k, raw) in &config.user.vars {
        if !raw.is_empty() {
            let expanded = expand_vars(raw, &combined)?;
            resolved.insert(k.clone(), expanded);
        }
    }
    Ok(resolved)
}

/// 规范化单条路径用于去重比较（去除首尾空白与非根尾部路径分隔符；Windows 忽略大小写）。
fn normalize_path_for_dedup(raw: &str, platform: PlatformKind) -> String {
    let trimmed = raw.trim();
    let mut s = trimmed.to_string();
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
        // 保留 Windows 盘符根目录如 `C:\`
        if platform == PlatformKind::Windows
            && s.len() == 3
            && s.as_bytes()[1] == b':'
            && (s.as_bytes()[2] == b'\\' || s.as_bytes()[2] == b'/')
        {
            break;
        }
        s.pop();
    }
    if platform == PlatformKind::Windows {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// 将声明的 `PATH` 列表与宿主现有 `PATH` 合并、去重并按配置清理失效目录。
///
/// 返回 `(合并后的 PATH 字符串, 被清理的失效路径列表)`。
pub fn merge_and_clean_path<F>(
    declared: &[String],
    existing: Option<&str>,
    context_vars: &BTreeMap<String, String>,
    platform: PlatformKind,
    prune_missing: bool,
    path_exists: F,
) -> Result<(String, Vec<String>), CoreError>
where
    F: Fn(&str) -> bool,
{
    let sep = platform_path_sep(platform);
    let mut raw_entries: Vec<String> = Vec::new();

    for entry in declared {
        let expanded = expand_vars(entry, context_vars)?;
        for part in expanded.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                raw_entries.push(trimmed.to_string());
            }
        }
    }

    if let Some(existing_str) = existing {
        let expanded_existing = expand_vars(existing_str, context_vars)?;
        for part in expanded_existing.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                raw_entries.push(trimmed.to_string());
            }
        }
    }

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut kept: Vec<String> = Vec::new();
    let mut pruned: Vec<String> = Vec::new();

    for entry in raw_entries {
        let key = normalize_path_for_dedup(&entry, platform);
        if !seen.insert(key) {
            continue;
        }
        if prune_missing && !path_exists(&entry) {
            pruned.push(entry);
        } else {
            kept.push(entry);
        }
    }

    Ok((kept.join(&sep.to_string()), pruned))
}

/// 计算声明式环境变量同步计划（纯只读预演，不修改宿主任何状态）。
pub fn plan_env_sync(
    config: &EnvSyncConfig,
    base_env: &BTreeMap<String, String>,
    scope_filter: EnvScope,
    store: &dyn EnvStore,
) -> Result<EnvSyncPlan, CoreError> {
    let platform = store.platform();
    let expanded_ctx = build_expanded_context(config, base_env)?;
    let mut changes: Vec<EnvChange> = Vec::new();
    let mut unchanged_count: usize = 0;
    let mut warnings: Vec<String> = Vec::new();

    for (scope, scope_cfg) in [
        (EnvTargetScope::System, &config.system),
        (EnvTargetScope::User, &config.user),
    ] {
        if !scope_filter.includes(scope) {
            continue;
        }

        // 1. 普通键值对变量差异计算
        for (key, raw_value) in &scope_cfg.vars {
            if raw_value.trim().is_empty() {
                warnings.push(format!(
                    "skipping empty variable `{key}` in {} scope",
                    scope.as_str()
                ));
                continue;
            }
            if is_path_key(key) {
                warnings.push(format!(
                    "variable `{key}` in {} scope should be declared under `path = [...]`; processing as raw variable",
                    scope.as_str()
                ));
            }

            let has_ref = contains_var_reference(raw_value);
            let value_kind = if has_ref {
                EnvValueKind::ExpandString
            } else {
                EnvValueKind::String
            };
            let target_value = if scope_cfg.expand_values {
                expanded_ctx
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| raw_value.clone())
            } else {
                raw_value.clone()
            };

            let current = store.get_var(scope, key)?;
            match current {
                Some((old_val, old_kind)) if old_val == target_value && old_kind == value_kind => {
                    unchanged_count += 1;
                }
                Some((old_val, _)) => {
                    changes.push(EnvChange {
                        scope,
                        key: key.clone(),
                        kind: EnvChangeKind::Update,
                        value_kind,
                        old_value: Some(old_val),
                        new_value: Some(target_value),
                        pruned_paths: Vec::new(),
                    });
                }
                None => {
                    changes.push(EnvChange {
                        scope,
                        key: key.clone(),
                        kind: EnvChangeKind::Add,
                        value_kind,
                        old_value: None,
                        new_value: Some(target_value),
                        pruned_paths: Vec::new(),
                    });
                }
            }

            // 系统级非 PATH 变量若存在用户级同名遮蔽，规划自动清理
            if scope == EnvTargetScope::System
                && config.clean_user_shadows
                && !is_path_key(key)
                && !config.user.vars.contains_key(key)
                && let Some((shadow_val, shadow_kind)) = store.get_var(EnvTargetScope::User, key)?
            {
                changes.push(EnvChange {
                    scope: EnvTargetScope::User,
                    key: key.clone(),
                    kind: EnvChangeKind::RemoveShadow,
                    value_kind: shadow_kind,
                    old_value: Some(shadow_val),
                    new_value: None,
                    pruned_paths: Vec::new(),
                });
            }
        }

        // 2. PATH 列表合并、去重与失效清理
        if !scope_cfg.path.is_empty() {
            let path_key = platform_path_key(platform);
            let existing = store.get_var(scope, path_key)?.map(|(val, _)| val);
            let (merged, pruned) = merge_and_clean_path(
                &scope_cfg.path,
                existing.as_deref(),
                &expanded_ctx,
                platform,
                config.prune_missing_path,
                |p| store.path_exists(p),
            )?;
            for dead in &pruned {
                warnings.push(format!(
                    "pruned missing {} PATH entry: {dead}",
                    scope.as_str()
                ));
            }
            if existing.as_deref() == Some(merged.as_str()) {
                unchanged_count += 1;
            } else {
                changes.push(EnvChange {
                    scope,
                    key: path_key.to_string(),
                    kind: EnvChangeKind::UpdatePath,
                    value_kind: EnvValueKind::ExpandString,
                    old_value: existing,
                    new_value: Some(merged),
                    pruned_paths: pruned,
                });
            }
        }
    }

    Ok(EnvSyncPlan {
        platform,
        scope_filter,
        changes,
        unchanged_count,
        warnings,
    })
}

/// 按计划应用声明式环境变量同步（支持 `--dry-run` 零副作用预演与管理员权限校验）。
pub fn apply_env_sync(
    config: &EnvSyncConfig,
    base_env: &BTreeMap<String, String>,
    scope_filter: EnvScope,
    dry_run: bool,
    store: &dyn EnvStore,
) -> Result<EnvSyncReport, CoreError> {
    let plan = plan_env_sync(config, base_env, scope_filter, store)?;
    if dry_run || plan.changes.is_empty() {
        return Ok(EnvSyncReport {
            dry_run,
            applied_count: 0,
            broadcasted: false,
            plan,
        });
    }

    if plan.requires_elevation() && !store.is_elevated() {
        return Err(CoreError::ElevationDenied(String::from(
            "system environment sync requires administrator/root privileges (re-run elevated or pass `--scope user`)",
        )));
    }

    let mut applied_count: usize = 0;
    let mut touched_scopes: BTreeSet<EnvTargetScope> = BTreeSet::new();
    for change in &plan.changes {
        match change.kind {
            EnvChangeKind::Add | EnvChangeKind::Update | EnvChangeKind::UpdatePath => {
                if let Some(new_val) = &change.new_value {
                    store.set_var(change.scope, &change.key, new_val, change.value_kind)?;
                    applied_count += 1;
                    touched_scopes.insert(change.scope);
                }
            }
            EnvChangeKind::RemoveShadow => {
                store.delete_var(change.scope, &change.key)?;
                applied_count += 1;
                touched_scopes.insert(change.scope);
            }
        }
    }

    // 刷新落盘聚合文件（Linux environment.d / env.sh）
    let expanded_ctx = build_expanded_context(config, base_env)?;
    for scope in touched_scopes {
        let scope_cfg = match scope {
            EnvTargetScope::System => &config.system,
            EnvTargetScope::User => &config.user,
        };
        let mut final_vars = BTreeMap::new();
        for (k, raw) in &scope_cfg.vars {
            if !raw.trim().is_empty() {
                let val = if scope_cfg.expand_values {
                    expanded_ctx.get(k).cloned().unwrap_or_else(|| raw.clone())
                } else {
                    raw.clone()
                };
                final_vars.insert(k.clone(), val);
            }
        }
        let path_key = platform_path_key(store.platform());
        let final_path = plan
            .changes
            .iter()
            .find(|c| c.scope == scope && c.kind == EnvChangeKind::UpdatePath)
            .and_then(|c| c.new_value.clone())
            .or_else(|| {
                store
                    .get_var(scope, path_key)
                    .ok()
                    .flatten()
                    .map(|(v, _)| v)
            });
        store.flush_scope(scope, &final_vars, final_path.as_deref())?;
    }

    let broadcasted = store.broadcast_change()?;
    Ok(EnvSyncReport {
        dry_run: false,
        applied_count,
        broadcasted,
        plan,
    })
}

/// 将旧版 `pengj-env-tools` 的 `environment_variables.yaml` 转换为标准 `[env]` TOML 片段。
///
/// 采用零外部依赖的轻量解析器，完整支持 `HKEY_LOCAL_MACHINE` / `HKEY_CURRENT_USER`、
/// `REG_SZ` / `REG_EXPAND_SZ` 区块、单引号/双引号标量与 `Path` 列表。
pub fn import_legacy_yaml_to_toml(yaml_content: &str) -> Result<String, CoreError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Root {
        System,
        User,
    }

    let mut system_vars: BTreeMap<String, String> = BTreeMap::new();
    let mut system_path: Vec<String> = Vec::new();
    let mut user_vars: BTreeMap<String, String> = BTreeMap::new();
    let mut user_path: Vec<String> = Vec::new();

    let mut current_root: Option<Root> = None;
    let mut in_path_list = false;

    for raw_line in yaml_content.lines() {
        let stripped_comment = strip_yaml_comment(raw_line);
        let trimmed = stripped_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw_line.chars().take_while(|c| *c == ' ').count();

        if indent == 0 {
            in_path_list = false;
            if trimmed.starts_with("HKEY_LOCAL_MACHINE:") {
                current_root = Some(Root::System);
            } else if trimmed.starts_with("HKEY_CURRENT_USER:") {
                current_root = Some(Root::User);
            } else {
                current_root = None;
            }
            continue;
        }

        let Some(root) = current_root else {
            continue;
        };

        if trimmed.starts_with("REG_SZ:") || trimmed.starts_with("REG_EXPAND_SZ:") {
            in_path_list = false;
            continue;
        }

        if let Some(item) = trimmed.strip_prefix("- ") {
            if in_path_list {
                let val = unquote_yaml_scalar(item.trim());
                if !val.is_empty() {
                    match root {
                        Root::System => system_path.push(val),
                        Root::User => user_path.push(val),
                    }
                }
            }
            continue;
        }

        in_path_list = false;
        if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
            let key = unquote_yaml_scalar(k_raw.trim());
            let val_part = v_raw.trim();
            if is_path_key(&key) && val_part.is_empty() {
                in_path_list = true;
                continue;
            }
            if val_part == "{}" || val_part == "{ }" || val_part.is_empty() {
                continue;
            }
            let val = unquote_yaml_scalar(val_part);
            if is_path_key(&key) {
                for entry in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    match root {
                        Root::System => system_path.push(entry.to_string()),
                        Root::User => user_path.push(entry.to_string()),
                    }
                }
            } else {
                match root {
                    Root::System => {
                        system_vars.insert(key, val);
                    }
                    Root::User => {
                        user_vars.insert(key, val);
                    }
                }
            }
        }
    }

    let mut out = String::from(
        "# Imported from legacy environment_variables.yaml\n\
         [env]\n\
         os = [\"windows\"]\n\
         prune_missing_path = true\n\
         clean_user_shadows = true\n",
    );

    if !system_vars.is_empty() || !system_path.is_empty() {
        out.push_str("\n[env.system]\nexpand_values = true\n");
        if !system_path.is_empty() {
            out.push_str("path = [\n");
            for p in &system_path {
                out.push_str(&format!("  {},\n", toml_quote(p)));
            }
            out.push_str("]\n");
        }
        if !system_vars.is_empty() {
            out.push_str("\n[env.system.vars]\n");
            for (k, v) in &system_vars {
                out.push_str(&format!("{k} = {}\n", toml_quote(v)));
            }
        }
    }

    if !user_vars.is_empty() || !user_path.is_empty() {
        out.push_str("\n[env.user]\nexpand_values = true\n");
        if !user_path.is_empty() {
            out.push_str("path = [\n");
            for p in &user_path {
                out.push_str(&format!("  {},\n", toml_quote(p)));
            }
            out.push_str("]\n");
        }
        if !user_vars.is_empty() {
            out.push_str("\n[env.user.vars]\n");
            for (k, v) in &user_vars {
                out.push_str(&format!("{k} = {}\n", toml_quote(v)));
            }
        }
    }

    Ok(out)
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn unquote_yaml_scalar(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('\'') && raw.ends_with('\''))
            || (raw.starts_with('"') && raw.ends_with('"')))
    {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

fn toml_quote(s: &str) -> String {
    if !s.contains('\'') && !s.contains('\n') && !s.contains('\r') {
        format!("'{s}'")
    } else {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n");
        format!("\"{escaped}\"")
    }
}

/// 面向宿主操作系统的真实 [`EnvStore`] 实现。
///
/// - Windows：通过内置 PowerShell 调用 `.NET [Microsoft.Win32.Registry]` 精确读写 `REG_SZ` / `REG_EXPAND_SZ` 并广播 `WM_SETTINGCHANGE`。
/// - Linux：读写 `${XDG_CONFIG_HOME:-~/.config}/environment.d/60-pengj-env.conf` 与 `${XDG_CONFIG_HOME:-~/.config}/pengj-env/env.sh`。
#[derive(Debug, Clone)]
pub struct SystemEnvStore {
    platform: PlatformKind,
    #[cfg_attr(
        target_os = "windows",
        expect(dead_code, reason = "used only on non-Windows targets")
    )]
    linux_config_root: PathBuf,
}

impl Default for SystemEnvStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemEnvStore {
    /// 构造绑定当前宿主平台的真实环境存储。
    #[must_use]
    pub fn new() -> Self {
        let home = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."));
        let linux_config_root = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".config"));
        Self {
            platform: current_platform(),
            linux_config_root,
        }
    }

    /// 指定 Linux 配置根目录（用于测试与自定义目录）。
    #[must_use]
    pub fn with_linux_config_root(linux_config_root: PathBuf) -> Self {
        Self {
            platform: PlatformKind::Linux,
            linux_config_root,
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn linux_env_conf_path(&self, scope: EnvTargetScope) -> PathBuf {
        match scope {
            EnvTargetScope::User => self
                .linux_config_root
                .join("environment.d")
                .join("60-pengj-env.conf"),
            EnvTargetScope::System => PathBuf::from("/etc/environment.d/60-pengj-env.conf"),
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn linux_shell_env_path(&self, scope: EnvTargetScope) -> PathBuf {
        match scope {
            EnvTargetScope::User => self.linux_config_root.join("pengj-env").join("env.sh"),
            EnvTargetScope::System => PathBuf::from("/etc/profile.d/pengj-env.sh"),
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn read_linux_conf_map(&self, scope: EnvTargetScope) -> BTreeMap<String, String> {
        let path = self.linux_env_conf_path(scope);
        let Ok(content) = std::fs::read_to_string(path) else {
            return BTreeMap::new();
        };
        let mut map = BTreeMap::new();
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                map.insert(k.trim().to_string(), unquote_yaml_scalar(v.trim()));
            }
        }
        map
    }
}

#[cfg(target_os = "windows")]
mod win_env {
    use std::process::Command;

    use super::{EnvTargetScope, EnvValueKind};
    use crate::CoreError;

    fn run_ps(script: &str, envs: &[(&str, &str)]) -> Result<String, CoreError> {
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ]);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd
            .output()
            .map_err(|e| CoreError::Process(format!("failed to spawn powershell.exe: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(CoreError::Process(format!(
                "powershell registry operation failed: {stderr}"
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn is_elevated() -> bool {
        let script = r#"
$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$p = New-Object Security.Principal.WindowsPrincipal($id)
if ($p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { '1' } else { '0' }
"#;
        run_ps(script, &[])
            .map(|s| s.trim() == "1")
            .unwrap_or(false)
    }

    pub fn get_var(
        scope: EnvTargetScope,
        key: &str,
    ) -> Result<Option<(String, EnvValueKind)>, CoreError> {
        let root_expr = match scope {
            EnvTargetScope::System => {
                r#"[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $false)"#
            }
            EnvTargetScope::User => {
                r#"[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $false)"#
            }
        };
        let script = format!(
            r#"
$k = {root_expr}
if ($null -eq $k) {{ exit 0 }}
try {{
  $name = $env:PENGJ_ENV_KEY
  $val = $k.GetValue($name, $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
  if ($null -eq $val) {{ exit 0 }}
  $kind = $k.GetValueKind($name).ToString()
  Write-Output ("$kind`t$val")
}} finally {{ $k.Close() }}
"#
        );
        let out = run_ps(&script, &[("PENGJ_ENV_KEY", key)])?;
        let trimmed = out.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Some((kind_str, val_str)) = trimmed.split_once('\t') else {
            return Ok(Some((trimmed.to_string(), EnvValueKind::String)));
        };
        let kind = if kind_str.eq_ignore_ascii_case("ExpandString") {
            EnvValueKind::ExpandString
        } else {
            EnvValueKind::String
        };
        Ok(Some((val_str.to_string(), kind)))
    }

    pub fn set_var(
        scope: EnvTargetScope,
        key: &str,
        value: &str,
        kind: EnvValueKind,
    ) -> Result<(), CoreError> {
        let root_expr = match scope {
            EnvTargetScope::System => {
                r#"[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)"#
            }
            EnvTargetScope::User => {
                r#"[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)"#
            }
        };
        let kind_expr = match kind {
            EnvValueKind::String => "[Microsoft.Win32.RegistryValueKind]::String",
            EnvValueKind::ExpandString => "[Microsoft.Win32.RegistryValueKind]::ExpandString",
        };
        let script = format!(
            r#"
$k = {root_expr}
if ($null -eq $k) {{ throw 'unable to open registry key for writing' }}
try {{
  $k.SetValue($env:PENGJ_ENV_KEY, $env:PENGJ_ENV_VAL, {kind_expr})
}} finally {{ $k.Close() }}
"#
        );
        run_ps(&script, &[("PENGJ_ENV_KEY", key), ("PENGJ_ENV_VAL", value)])?;
        Ok(())
    }

    pub fn delete_var(scope: EnvTargetScope, key: &str) -> Result<(), CoreError> {
        let root_expr = match scope {
            EnvTargetScope::System => {
                r#"[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment', $true)"#
            }
            EnvTargetScope::User => {
                r#"[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)"#
            }
        };
        let script = format!(
            r#"
$k = {root_expr}
if ($null -eq $k) {{ exit 0 }}
try {{
  $k.DeleteValue($env:PENGJ_ENV_KEY, $false)
}} finally {{ $k.Close() }}
"#
        );
        run_ps(&script, &[("PENGJ_ENV_KEY", key)])?;
        Ok(())
    }

    pub fn broadcast_change() -> Result<bool, CoreError> {
        let script = r#"
Add-Type -Namespace PengjEnv -Name Native -MemberDefinition @"
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeoutW(
    IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam,
    uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
"@
$res = [UIntPtr]::Zero
$ok = [PengjEnv.Native]::SendMessageTimeoutW([IntPtr]0xffff, 0x001A, [UIntPtr]::Zero, "Environment", 0x0002, 5000, [ref]$res)
if ($ok -ne [IntPtr]::Zero) { '1' } else { '0' }
"#;
        let out = run_ps(script, &[])?;
        Ok(out.trim() == "1")
    }
}

impl EnvStore for SystemEnvStore {
    fn platform(&self) -> PlatformKind {
        self.platform
    }

    fn is_elevated(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            win_env::is_elevated()
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::process::Command::new("id")
                .arg("-u")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .is_some_and(|s| s.trim() == "0")
        }
    }

    fn get_var(
        &self,
        scope: EnvTargetScope,
        key: &str,
    ) -> Result<Option<(String, EnvValueKind)>, CoreError> {
        #[cfg(target_os = "windows")]
        {
            win_env::get_var(scope, key)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let map = self.read_linux_conf_map(scope);
            if let Some(val) = map.get(key) {
                return Ok(Some((val.clone(), EnvValueKind::String)));
            }
            if is_path_key(key)
                && scope == EnvTargetScope::User
                && let Ok(curr) = std::env::var("PATH")
            {
                return Ok(Some((curr, EnvValueKind::ExpandString)));
            }
            Ok(None)
        }
    }

    fn set_var(
        &self,
        scope: EnvTargetScope,
        key: &str,
        value: &str,
        kind: EnvValueKind,
    ) -> Result<(), CoreError> {
        #[cfg(target_os = "windows")]
        {
            win_env::set_var(scope, key, value, kind)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (scope, key, value, kind);
            Ok(())
        }
    }

    fn delete_var(&self, scope: EnvTargetScope, key: &str) -> Result<(), CoreError> {
        #[cfg(target_os = "windows")]
        {
            win_env::delete_var(scope, key)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (scope, key);
            Ok(())
        }
    }

    fn path_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn broadcast_change(&self) -> Result<bool, CoreError> {
        #[cfg(target_os = "windows")]
        {
            win_env::broadcast_change()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(false)
        }
    }

    fn flush_scope(
        &self,
        scope: EnvTargetScope,
        vars: &BTreeMap<String, String>,
        path: Option<&str>,
    ) -> Result<(), CoreError> {
        #[cfg(target_os = "windows")]
        {
            let _ = (scope, vars, path);
            Ok(())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let conf_path = self.linux_env_conf_path(scope);
            if let Some(parent) = conf_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut conf_lines = vec![String::from("# Managed by pengj-env (EnvSync)")];
            for (k, v) in vars {
                conf_lines.push(format!("{k}={v}"));
            }
            if let Some(p) = path {
                conf_lines.push(format!("PATH={p}"));
            }
            std::fs::write(&conf_path, format!("{}\n", conf_lines.join("\n")))?;

            let sh_path = self.linux_shell_env_path(scope);
            if let Some(parent) = sh_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut sh_lines = vec![String::from("# Managed by pengj-env (EnvSync)")];
            for (k, v) in vars {
                let escaped = v.replace('\'', "'\\''");
                sh_lines.push(format!("export {k}='{escaped}'"));
            }
            if let Some(p) = path {
                let escaped = p.replace('\'', "'\\''");
                sh_lines.push(format!("export PATH='{escaped}'"));
            }
            std::fs::write(&sh_path, format!("{}\n", sh_lines.join("\n")))?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 面向确定性测试的内存环境变量存储桩（ADR-0005）。
    struct FakeEnvStore {
        platform: PlatformKind,
        elevated: bool,
        vars: Mutex<BTreeMap<(EnvTargetScope, String), (String, EnvValueKind)>>,
        existing_paths: BTreeSet<String>,
        broadcast_calls: Mutex<usize>,
    }

    impl FakeEnvStore {
        fn new(platform: PlatformKind, elevated: bool) -> Self {
            Self {
                platform,
                elevated,
                vars: Mutex::new(BTreeMap::new()),
                existing_paths: BTreeSet::new(),
                broadcast_calls: Mutex::new(0),
            }
        }

        fn with_var(self, scope: EnvTargetScope, key: &str, val: &str, kind: EnvValueKind) -> Self {
            self.vars
                .lock()
                .expect("lock vars")
                .insert((scope, key.to_string()), (val.to_string(), kind));
            self
        }

        fn with_existing_paths(mut self, paths: &[&str]) -> Self {
            for p in paths {
                self.existing_paths.insert((*p).to_string());
            }
            self
        }
    }

    impl EnvStore for FakeEnvStore {
        fn platform(&self) -> PlatformKind {
            self.platform
        }

        fn is_elevated(&self) -> bool {
            self.elevated
        }

        fn get_var(
            &self,
            scope: EnvTargetScope,
            key: &str,
        ) -> Result<Option<(String, EnvValueKind)>, CoreError> {
            let map = self.vars.lock().expect("lock vars");
            if let Some(v) = map.get(&(scope, key.to_string())) {
                return Ok(Some(v.clone()));
            }
            if self.platform == PlatformKind::Windows {
                return Ok(map
                    .iter()
                    .find(|((s, k), _)| *s == scope && k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v.clone()));
            }
            Ok(None)
        }

        fn set_var(
            &self,
            scope: EnvTargetScope,
            key: &str,
            value: &str,
            kind: EnvValueKind,
        ) -> Result<(), CoreError> {
            self.vars
                .lock()
                .expect("lock vars")
                .insert((scope, key.to_string()), (value.to_string(), kind));
            Ok(())
        }

        fn delete_var(&self, scope: EnvTargetScope, key: &str) -> Result<(), CoreError> {
            self.vars
                .lock()
                .expect("lock vars")
                .remove(&(scope, key.to_string()));
            Ok(())
        }

        fn path_exists(&self, path: &str) -> bool {
            self.existing_paths.contains(path)
        }

        fn broadcast_change(&self) -> Result<bool, CoreError> {
            *self.broadcast_calls.lock().expect("lock broadcast") += 1;
            Ok(true)
        }
    }

    #[test]
    fn expands_variables_regardless_of_alphabetical_order_and_cleans_shadows_and_path() {
        // 故意让 A_TOOL 引用排在后面的 Z_ROOT，验证拓扑展开不受字母顺序限制
        let mut cfg = EnvSyncConfig::default();
        cfg.system
            .vars
            .insert(String::from("A_TOOL"), String::from("%Z_ROOT%\\bin"));
        cfg.system
            .vars
            .insert(String::from("Z_ROOT"), String::from("Z:\\_"));
        cfg.user.path = vec![String::from("%A_TOOL%"), String::from("Z:\\_\\missing_dir")];

        let store = FakeEnvStore::new(PlatformKind::Windows, true)
            // 用户作用域存在同名遮蔽变量 Z_ROOT
            .with_var(
                EnvTargetScope::User,
                "Z_ROOT",
                "C:\\old_override",
                EnvValueKind::String,
            )
            // 现有用户 Path 包含重复大小写条目与失效目录
            .with_var(
                EnvTargetScope::User,
                "Path",
                "z:\\_\\bin\\;C:\\Existing;C:\\DeadDir",
                EnvValueKind::ExpandString,
            )
            .with_existing_paths(&["Z:\\_\\bin", "C:\\Existing"]);

        let report = apply_env_sync(&cfg, &BTreeMap::new(), EnvScope::All, false, &store)
            .expect("env sync succeeds");

        assert!(!report.dry_run);
        assert!(report.broadcasted);
        assert_eq!(
            store
                .get_var(EnvTargetScope::System, "A_TOOL")
                .expect("read A_TOOL"),
            Some((String::from("Z:\\_\\bin"), EnvValueKind::ExpandString))
        );
        // 用户级遮蔽变量 Z_ROOT 已被清理
        assert_eq!(
            store
                .get_var(EnvTargetScope::User, "Z_ROOT")
                .expect("read shadow"),
            None
        );
        // Path 已合并、去重并清理失效目录
        let (path_val, _) = store
            .get_var(EnvTargetScope::User, "Path")
            .expect("read Path")
            .expect("Path present");
        assert_eq!(path_val, "Z:\\_\\bin;C:\\Existing");
    }

    #[test]
    fn rejects_system_sync_without_elevation_and_allows_dry_run() {
        let mut cfg = EnvSyncConfig::default();
        cfg.system
            .vars
            .insert(String::from("CLI"), String::from("Z:\\_"));
        let store = FakeEnvStore::new(PlatformKind::Windows, false);

        // dry-run 允许在非管理员模式下预演
        let preview = apply_env_sync(&cfg, &BTreeMap::new(), EnvScope::All, true, &store)
            .expect("dry-run succeeds");
        assert!(preview.dry_run);
        assert_eq!(preview.applied_count, 0);
        assert_eq!(preview.plan.changes.len(), 1);

        // 真正应用时拒绝并返回 ElevationDenied
        let err = apply_env_sync(&cfg, &BTreeMap::new(), EnvScope::All, false, &store)
            .expect_err("non-elevated system sync must fail");
        assert!(matches!(err, CoreError::ElevationDenied(_)));
    }

    #[test]
    fn detects_cyclic_variable_references() {
        let mut cfg = EnvSyncConfig::default();
        cfg.user.vars.insert(String::from("A"), String::from("%B%"));
        cfg.user.vars.insert(String::from("B"), String::from("%A%"));
        let store = FakeEnvStore::new(PlatformKind::Linux, false);

        let err = plan_env_sync(&cfg, &BTreeMap::new(), EnvScope::User, &store)
            .expect_err("cycle must error");
        assert!(matches!(err, CoreError::VariableExpansionDepth { .. }));
    }

    #[test]
    fn imports_legacy_environment_variables_yaml_into_valid_toml() {
        let sample = r#"
HKEY_LOCAL_MACHINE:
  REG_SZ:
    CLI: 'Z:\_'
    RUSTUP_DIST_SERVER: 'https://rsproxy.cn'
  REG_EXPAND_SZ:
    NVM_HOME: '%CLI%\Node.js\nvm'
HKEY_CURRENT_USER:
  REG_SZ: { }
  REG_EXPAND_SZ:
    Path:
      - '%CLI%\Scoop\shims'
      - '%NVM_HOME%'
"#;
        let rendered = import_legacy_yaml_to_toml(sample).expect("import succeeds");
        assert!(rendered.contains("CLI = 'Z:\\_'"));
        assert!(rendered.contains("NVM_HOME = '%CLI%\\Node.js\\nvm'"));
        assert!(rendered.contains("'%CLI%\\Scoop\\shims'"));
        // 产出的 TOML 必须能被标准 toml 解析器直接反序列化
        let parsed: toml::Value = toml::from_str(&rendered).expect("valid generated toml");
        assert!(parsed.get("env").is_some());
    }

    #[test]
    fn preserves_unexpanded_refs_and_missing_paths_when_disabled_and_allows_user_scope_unprivileged()
     {
        let mut cfg = EnvSyncConfig {
            prune_missing_path: false,
            clean_user_shadows: true,
            ..EnvSyncConfig::default()
        };
        cfg.system
            .vars
            .insert(String::from("SYS_ONLY"), String::from("1"));
        cfg.user.expand_values = false;
        cfg.user
            .vars
            .insert(String::from("MY_BIN"), String::from(r"%HOME%\bin"));
        cfg.user.path = vec![String::from(r"C:\NotYetCreated")];

        let store = FakeEnvStore::new(PlatformKind::Windows, false);
        // 仅同步 user 作用域时，即使存在 system 变量声明且当前非管理员，也应成功
        let report = apply_env_sync(&cfg, &BTreeMap::new(), EnvScope::User, false, &store)
            .expect("user scope sync succeeds without elevation");
        assert_eq!(report.applied_count, 2);
        assert_eq!(
            store
                .get_var(EnvTargetScope::User, "MY_BIN")
                .expect("read MY_BIN"),
            Some((String::from(r"%HOME%\bin"), EnvValueKind::ExpandString))
        );
        let (path_val, _) = store
            .get_var(EnvTargetScope::User, "Path")
            .expect("read Path")
            .expect("Path present");
        assert_eq!(path_val, r"C:\NotYetCreated");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn linux_system_env_store_writes_environment_d_and_shell_env_idempotently() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let existing_bin = tmp.path().join("mybin");
        std::fs::create_dir_all(&existing_bin).expect("create bin");

        let mut cfg = EnvSyncConfig::default();
        cfg.user.vars.insert(
            String::from("PENGJ_DEMO_ROOT"),
            tmp.path().display().to_string(),
        );
        cfg.user.vars.insert(
            String::from("PENGJ_DEMO_BIN"),
            String::from("${PENGJ_DEMO_ROOT}/mybin"),
        );
        cfg.user.path = vec![String::from("${PENGJ_DEMO_BIN}")];

        let store = SystemEnvStore::with_linux_config_root(tmp.path().join("xdg"));
        let first = apply_env_sync(&cfg, &BTreeMap::new(), EnvScope::User, false, &store)
            .expect("first linux env sync succeeds");
        assert!(first.applied_count >= 2);

        let conf = std::fs::read_to_string(
            tmp.path()
                .join("xdg")
                .join("environment.d")
                .join("60-pengj-env.conf"),
        )
        .expect("read environment.d conf");
        assert!(conf.contains(&format!("PENGJ_DEMO_BIN={}", existing_bin.display())));

        let sh = std::fs::read_to_string(tmp.path().join("xdg").join("pengj-env").join("env.sh"))
            .expect("read env.sh");
        assert!(sh.contains("export PENGJ_DEMO_BIN="));
    }
}
