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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    Windows,
    Linux,
    Other,
}

impl PlatformKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivilegeLevel {
    #[default]
    User,
    Elevated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeScope {
    System,
    #[default]
    User,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    GuiApp,
    Daemon,
    OneshotScript,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReadinessProbe {
    Tcp { addr: String, timeout_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartPolicy {
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub stable_window_ms: u64,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogConfig {
    pub max_bytes: u64,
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaskFingerprint(String);

impl TaskFingerprint {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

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
    pub delay_ms: u64,
    pub after: Vec<String>,
    pub readiness: Option<ReadinessProbe>,
    pub if_not_running: bool,
    pub retry_on_failure: bool,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub run_as: Option<String>,
    #[serde(default)]
    pub run_as_password: Option<String>,
    pub restart_policy: RestartPolicy,
    pub log_config: LogConfig,
    pub source_path: Option<PathBuf>,
    pub from_system_only_dir: bool,
}

impl ManagedTask {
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

    pub fn fingerprint(&self) -> TaskFingerprint {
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
