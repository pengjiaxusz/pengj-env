//! `pengj-env` 的跨平台核心领域模型与运行时引擎。
//!
//! 本 crate 统一承载配置解析与合并、DAG 依赖排序、轮转日志、进程守护状态机、
//! NDJSON 本机 IPC 协议、提权代理安全校验以及 Windows/Linux 系统引导计划。

pub mod bootstrap;
pub mod broker;
pub mod config;
pub mod credentials;
pub mod dotfiles;
pub mod env_sync;
pub mod ipc;
pub mod log_rotator;
pub mod pe_inspect;
pub mod platform;
pub mod repo_sync;
pub mod runtime;
pub mod shims;
pub mod supervisor;
pub mod updater;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// `pengj-env` 识别的目标操作系统类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    Windows,
    Linux,
    Other,
}

impl PlatformKind {
    /// 返回与配置文件 `os` 字段匹配的小写平台名。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
}

/// 受管任务请求使用的执行权限级别。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivilegeLevel {
    /// 以普通交互式用户权限运行。
    #[default]
    User,
    /// 以管理员或提权后的高权限运行。
    Elevated,
}

/// 受管任务的生命周期作用域。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeScope {
    /// 随系统开机启动，无需等待桌面用户登录。
    System,
    /// 随用户登录会话启动。
    #[default]
    User,
}

/// 受管工作负载的运行形态分类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// 桌面 GUI 应用，每个会话仅启动一次。
    #[default]
    GuiApp,
    /// 后台常驻命令行或守护进程，按重启策略持续守护。
    Daemon,
    /// 短时执行的初始化或维护脚本。
    OneshotScript,
}

/// 就绪探测策略配置（ADR 与 GLOSSARY 中的 `ReadinessProbe`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReadinessProbe {
    /// 通过 TCP 端口连通性确认服务已就绪。
    Tcp { addr: String, timeout_ms: u64 },
}

/// 后台常驻任务的退避重启与熔断策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartPolicy {
    /// 首次重启退避等待毫秒数（默认 1000ms）。
    pub initial_backoff_ms: u64,
    /// 退避等待上限毫秒数（默认 30000ms）。
    pub max_backoff_ms: u64,
    /// 连续稳定运行满该毫秒数后重置失败计数（默认 60000ms）。
    pub stable_window_ms: u64,
    /// 短时间内连续异常退出达到该次数后进入 `CircuitOpen` 熔断态（默认 5 次；设为 0 表示永不熔断）。
    pub max_consecutive_failures: u32,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            initial_backoff_ms: 1_000,
            max_backoff_ms: 30_000,
            stable_window_ms: 60_000,
            max_consecutive_failures: 5,
        }
    }
}

/// 单任务独立轮转日志配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogConfig {
    /// 单日志文件最大字节数（默认 10 MiB）。
    pub max_bytes: u64,
    /// 保留的历史轮转文件份数（默认 3 份）。
    pub max_files: usize,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            max_bytes: 10 * 1024 * 1024,
            max_files: 3,
        }
    }
}

/// 确定性配置指纹，用于热重载时的 `DiffReconcile` 变更判定。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskFingerprint(String);

impl TaskFingerprint {
    /// 获取十六进制指纹字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 单个受管应用、脚本或守护进程的规范化描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedTask {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub workdir: Option<PathBuf>,
    pub env: BTreeMap<String, String>,
    pub kind: TaskKind,
    pub scope: RuntimeScope,
    pub privilege: PrivilegeLevel,
    /// 启动前固定延迟毫秒数。
    pub delay_ms: u64,
    /// 前置依赖的任务名列表（形成启动 DAG）。
    pub after: Vec<String>,
    /// 可选就绪探测配置。
    pub readiness: Option<ReadinessProbe>,
    /// 启动前是否检测已有同名进程或就绪端口（`GuiApp` 默认 true，`Daemon` 开启后支持外部实例接管）。
    pub if_not_running: bool,
    /// `OneshotScript` 失败退出时是否按 `restart_policy` 退避重试，默认 false。
    pub retry_on_failure: bool,
    /// 手动触发模式：设为 true 时启动/热重载不会自动拉起，仅在收到 `restart <task>` 时按需执行。
    #[serde(default)]
    pub manual: bool,
    /// 可选目标执行账户（例如 `"development"` 或 `"DOMAIN\\user"`），供系统服务以指定用户身份后台拉起。
    #[serde(default)]
    pub run_as: Option<String>,
    /// 可选目标执行账户密码（未填时回退读取 `<state_dir>/credentials/<account>.txt`）。
    #[serde(default)]
    pub run_as_password: Option<String>,
    /// `Daemon` 与可重试 `OneshotScript` 的退避重启与熔断策略。
    pub restart_policy: RestartPolicy,
    /// 独立轮转日志策略。
    pub log_config: LogConfig,
    /// 来源配置文件路径（用于 `strict_elevated_acl` 审计与溯源）。
    pub source_path: Option<PathBuf>,
    /// 该任务来源目录是否标记为仅管理员可写目录。
    pub from_system_only_dir: bool,
}

impl ManagedTask {
    /// 创建一个带有默认用户作用域与普通权限的受管任务描述。
    pub fn new(name: impl Into<String>, command: impl Into<String>, kind: TaskKind) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            workdir: None,
            env: BTreeMap::new(),
            kind,
            scope: RuntimeScope::User,
            privilege: PrivilegeLevel::User,
            delay_ms: 0,
            after: Vec::new(),
            readiness: None,
            if_not_running: kind == TaskKind::GuiApp,
            retry_on_failure: false,
            manual: false,
            run_as: None,
            run_as_password: None,
            restart_policy: RestartPolicy::default(),
            log_config: LogConfig::default(),
            source_path: None,
            from_system_only_dir: false,
        }
    }

    /// 计算仅包含执行期绑定字段的确定性 64 位 FNV-1a 十六进制指纹。
    ///
    /// 仅纳入决定子进程实际运行实例的字段（命令、参数、工作目录、环境变量、类型、作用域与权限），
    /// 排除 `restart_policy` / `log_config` / `delay_ms` / `after` / `retry_on_failure` / `readiness`
    /// 等可原位热更新的策略字段，避免无关元配置改动触发常驻守护进程重启。
    pub fn exec_fingerprint(&self) -> TaskFingerprint {
        let canonical = serde_json::json!({
            "name": self.name,
            "command": self.command,
            "args": self.args,
            "workdir": self.workdir,
            "env": self.env,
            "kind": self.kind,
            "scope": self.scope,
            "privilege": self.privilege,
            "run_as": self.run_as,
            "run_as_password": self.run_as_password,
        });
        fnv1a_64_fingerprint(&canonical.to_string())
    }

    /// 计算与运行行为强相关的确定性 64 位 FNV-1a 十六进制指纹。
    pub fn fingerprint(&self) -> TaskFingerprint {
        // 仅纳入影响实际执行行为的字段，忽略来源路径等纯元信息
        let canonical = serde_json::json!({
            "name": self.name,
            "command": self.command,
            "args": self.args,
            "workdir": self.workdir,
            "env": self.env,
            "kind": self.kind,
            "scope": self.scope,
            "privilege": self.privilege,
            "delay_ms": self.delay_ms,
            "after": self.after,
            "readiness": self.readiness,
            "if_not_running": self.if_not_running,
            "retry_on_failure": self.retry_on_failure,
            "manual": self.manual,
            "run_as": self.run_as,
            "run_as_password": self.run_as_password,
            "restart_policy": self.restart_policy,
            "log_config": self.log_config,
        });
        fnv1a_64_fingerprint(&canonical.to_string())
    }
}

fn fnv1a_64_fingerprint(bytes: &str) -> TaskFingerprint {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    TaskFingerprint(format!("{hash:016x}"))
}

/// 核心错误枚举。
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML parse error in {path}: {source}")]
    TomlParse {
        path: PathBuf,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("duplicate task name `{name}` declared in {second} (already declared in {first})")]
    DuplicateTask {
        name: String,
        first: PathBuf,
        second: PathBuf,
    },
    #[error("task `{task}` depends on unknown task `{dependency}`")]
    UnknownDependency { task: String, dependency: String },
    #[error("dependency cycle detected involving: {cycle}")]
    DependencyCycle { cycle: String },
    #[error("invalid duration `{value}`: {reason}")]
    InvalidDuration { value: String, reason: String },
    #[error("variable expansion exceeded max depth for `{input}`")]
    VariableExpansionDepth { input: String },
    #[error("elevation denied: {0}")]
    ElevationDenied(String),
    #[error("task not found: {0}")]
    TaskNotFound(String),
    #[error("process error: {0}")]
    Process(String),
}

/// 返回编译期确定的目标平台类型。
pub const fn current_platform() -> PlatformKind {
    if cfg!(target_os = "windows") {
        PlatformKind::Windows
    } else if cfg!(target_os = "linux") {
        PlatformKind::Linux
    } else {
        PlatformKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_task_defaults_and_fingerprint_are_deterministic() {
        let mut task_a = ManagedTask::new("example-app", "/usr/bin/example-app", TaskKind::GuiApp);
        let task_b = ManagedTask::new("example-app", "/usr/bin/example-app", TaskKind::GuiApp);
        assert_eq!(task_a.scope, RuntimeScope::User);
        assert_eq!(task_a.privilege, PrivilegeLevel::User);
        assert!(task_a.if_not_running);
        assert_eq!(task_a.fingerprint(), task_b.fingerprint());

        task_a.args.push("--minimized".to_string());
        assert_ne!(task_a.fingerprint(), task_b.fingerprint());
    }

    #[test]
    fn current_platform_matches_cfg() {
        let kind = current_platform();
        #[cfg(target_os = "windows")]
        assert_eq!(kind, PlatformKind::Windows);
        #[cfg(target_os = "linux")]
        assert_eq!(kind, PlatformKind::Linux);
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        assert_eq!(kind, PlatformKind::Other);
    }
}
