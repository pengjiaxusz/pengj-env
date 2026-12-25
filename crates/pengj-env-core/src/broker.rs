//! 提权代理安全边界（ADR-0003）。
//!
//! `ElevationBroker` 仅接受经本机 ACL 鉴权的具名提权任务请求，
//! 严禁透传任意未声明命令或参数覆盖。

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::LoadedConfig;
use crate::supervisor::{ProcessSpawner, SystemProcessSpawner};
use crate::{CoreError, ManagedTask, PrivilegeLevel};

/// 经本机 IPC 传输层鉴权后提取的调用方身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    /// 平台原生用户标识（Windows SID 或 Linux UID 字符串）。
    pub principal_id: String,
}

/// 具名提权启动请求（编译期仅允许携带任务名，杜绝任意命令透传）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevatedLaunchRequest {
    pub task_name: String,
}

/// 底层提权拉起执行器抽象（用于隔离 Windows Token 切换与 Linux 提权执行）。
pub trait ElevatedLauncher: Send + Sync {
    fn launch_elevated(&self, task: &ManagedTask) -> Result<u32, CoreError>;
}

/// 基于 `SystemProcessSpawner` 的默认跨平台提权执行器。
///
/// 经 `ElevationBroker` 白名单与 ACL 校验通过后，由本执行器拉起受控任务进程并返回其 PID。
#[derive(Debug, Default, Clone)]
pub struct SystemElevatedLauncher {
    spawner: SystemProcessSpawner,
}

impl SystemElevatedLauncher {
    /// 构造带独立日志落盘目录的提权任务执行器。
    pub fn with_log_dir(log_dir: PathBuf) -> Self {
        Self {
            spawner: SystemProcessSpawner::with_log_dir(log_dir),
        }
    }
}

impl ElevatedLauncher for SystemElevatedLauncher {
    fn launch_elevated(&self, task: &ManagedTask) -> Result<u32, CoreError> {
        let mut child = self.spawner.spawn(task)?;
        let pid = child.pid();
        // 在独立收割线程中回收退出状态，防止 Linux 下残留僵尸进程（<defunct>）
        let _ = thread::Builder::new()
            .name(format!("pengj-env-reap-{pid}"))
            .spawn(move || {
                while let Ok(None) = child.try_wait() {
                    thread::sleep(Duration::from_millis(50));
                }
            });
        Ok(pid)
    }
}

/// 生成或读取本机提权 IPC 共享鉴权令牌（落盘于 `<state_dir>/service.token`，Unix 权限 0600）。
pub fn load_or_create_ipc_token(state_dir: &Path) -> Result<String, CoreError> {
    if let Some(existing) = read_ipc_token(state_dir) {
        return Ok(existing);
    }
    fs::create_dir_all(state_dir)?;
    let token_path = state_dir.join("service.token");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let addr_entropy = (&token_path as *const PathBuf) as usize;
    let token = format!("{nanos:032x}{pid:08x}{addr_entropy:016x}");
    fs::write(&token_path, &token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(token)
}

/// 读取 `<state_dir>/service.token` 中的本机鉴权令牌（不存在或为空时返回 None）。
pub fn read_ipc_token(state_dir: &Path) -> Option<String> {
    let content = fs::read_to_string(state_dir.join("service.token")).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 跨平台获取当前进程所属的用户主标识。
///
/// 优先读取 `USER`、`USERNAME`、`LOGNAME` 环境变量的非空值；若均缺失则兜底返回 `"local-user"`，
/// 确保 Linux 与 Windows CI 环境下均可稳定复现与测试。
pub fn current_principal_id() -> String {
    for key in ["USER", "USERNAME", "LOGNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::from("local-user")
}

/// 受控提权代理：负责 ACL 校验、具名白名单匹配与 `strict_elevated_acl` 检查。
pub struct ElevationBroker<L: ElevatedLauncher> {
    allowed_principal_id: String,
    launcher: L,
}

impl<L: ElevatedLauncher> ElevationBroker<L> {
    /// 绑定唯一允许连接的用户身份与底层提权执行器。
    pub fn new(allowed_principal_id: impl Into<String>, launcher: L) -> Self {
        Self {
            allowed_principal_id: allowed_principal_id.into(),
            launcher,
        }
    }

    /// 校验调用方身份与任务白名单，通过后委派底层执行器拉起提权进程。
    pub fn handle_request(
        &self,
        caller: &CallerIdentity,
        config: &LoadedConfig,
        req: &ElevatedLaunchRequest,
    ) -> Result<u32, CoreError> {
        if caller.principal_id != self.allowed_principal_id {
            return Err(CoreError::ElevationDenied(format!(
                "caller principal `{}` is not authorized",
                caller.principal_id
            )));
        }

        let Some(task) = config.find_task(&req.task_name) else {
            return Err(CoreError::ElevationDenied(format!(
                "task `{}` is not present in loaded allowlist",
                req.task_name
            )));
        };

        if task.privilege != PrivilegeLevel::Elevated {
            return Err(CoreError::ElevationDenied(format!(
                "task `{}` does not declare elevated privilege",
                req.task_name
            )));
        }

        if config.runtime.strict_elevated_acl && !task.from_system_only_dir {
            return Err(CoreError::ElevationDenied(format!(
                "strict_elevated_acl enabled: task `{}` must be declared in system-only directory",
                req.task_name
            )));
        }

        self.launcher.launch_elevated(task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskKind;
    use crate::config::RuntimeSettings;
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct FakeElevatedLauncher {
        launched: Mutex<Vec<String>>,
    }

    impl FakeElevatedLauncher {
        fn new() -> Self {
            Self {
                launched: Mutex::new(Vec::new()),
            }
        }
    }

    impl ElevatedLauncher for FakeElevatedLauncher {
        fn launch_elevated(&self, task: &ManagedTask) -> Result<u32, CoreError> {
            self.launched.lock().expect("lock").push(task.name.clone());
            Ok(4242)
        }
    }

    fn make_config(strict: bool, from_sys_dir: bool, privilege: PrivilegeLevel) -> LoadedConfig {
        let mut task = ManagedTask::new("example-admin", "tool", TaskKind::GuiApp);
        task.privilege = privilege;
        task.from_system_only_dir = from_sys_dir;
        LoadedConfig {
            runtime: RuntimeSettings {
                strict_elevated_acl: strict,
            },
            active_profiles: BTreeSet::new(),
            tasks: vec![task],
            env: crate::env_sync::EnvSyncConfig::default(),
            shims: crate::shims::ShimsConfig::default(),
            dotfiles: crate::dotfiles::DotfilesConfig::default(),
            expansion_vars: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn allows_authorized_caller_for_declared_elevated_task() {
        let broker = ElevationBroker::new("uid-1000", FakeElevatedLauncher::new());
        let cfg = make_config(false, false, PrivilegeLevel::Elevated);
        let pid = broker
            .handle_request(
                &CallerIdentity {
                    principal_id: String::from("uid-1000"),
                },
                &cfg,
                &ElevatedLaunchRequest {
                    task_name: String::from("example-admin"),
                },
            )
            .expect("launch allowed");
        assert_eq!(pid, 4242);
    }

    #[test]
    fn rejects_unauthorized_principal_and_non_elevated_and_unknown_tasks() {
        let broker = ElevationBroker::new("uid-1000", FakeElevatedLauncher::new());
        let cfg = make_config(false, false, PrivilegeLevel::User);

        let err_caller = broker
            .handle_request(
                &CallerIdentity {
                    principal_id: String::from("uid-9999"),
                },
                &cfg,
                &ElevatedLaunchRequest {
                    task_name: String::from("example-admin"),
                },
            )
            .expect_err("unauthorized caller must fail");
        assert!(matches!(err_caller, CoreError::ElevationDenied(_)));

        let err_priv = broker
            .handle_request(
                &CallerIdentity {
                    principal_id: String::from("uid-1000"),
                },
                &cfg,
                &ElevatedLaunchRequest {
                    task_name: String::from("example-admin"),
                },
            )
            .expect_err("user privilege task must fail");
        assert!(matches!(err_priv, CoreError::ElevationDenied(_)));

        let err_unknown = broker
            .handle_request(
                &CallerIdentity {
                    principal_id: String::from("uid-1000"),
                },
                &cfg,
                &ElevatedLaunchRequest {
                    task_name: String::from("unregistered-cmd"),
                },
            )
            .expect_err("unknown task must fail");
        assert!(matches!(err_unknown, CoreError::ElevationDenied(_)));
    }

    #[test]
    fn enforces_strict_elevated_acl_when_enabled() {
        let broker = ElevationBroker::new("uid-1000", FakeElevatedLauncher::new());
        let caller = CallerIdentity {
            principal_id: String::from("uid-1000"),
        };
        let req = ElevatedLaunchRequest {
            task_name: String::from("example-admin"),
        };

        let user_dir_cfg = make_config(true, false, PrivilegeLevel::Elevated);
        assert!(broker.handle_request(&caller, &user_dir_cfg, &req).is_err());

        let sys_dir_cfg = make_config(true, true, PrivilegeLevel::Elevated);
        assert_eq!(
            broker
                .handle_request(&caller, &sys_dir_cfg, &req)
                .expect("system dir allowed"),
            4242
        );
    }

    #[test]
    fn current_principal_id_is_non_empty_and_system_launcher_returns_pid() {
        let principal = current_principal_id();
        assert!(!principal.trim().is_empty());

        let tmp = TempDir::new().expect("create temp dir");
        let launcher = SystemElevatedLauncher::with_log_dir(tmp.path().join("logs"));

        #[cfg(target_os = "windows")]
        let mut task = {
            let mut t = ManagedTask::new("example-admin", "cmd", TaskKind::OneshotScript);
            t.args = vec![String::from("/C"), String::from("echo ok")];
            t
        };
        #[cfg(not(target_os = "windows"))]
        let mut task = {
            let mut t = ManagedTask::new("example-admin", "sh", TaskKind::OneshotScript);
            t.args = vec![String::from("-c"), String::from("echo ok")];
            t
        };
        task.privilege = PrivilegeLevel::Elevated;

        let pid = launcher
            .launch_elevated(&task)
            .expect("launch elevated short command");
        assert!(pid > 0);
    }
}
