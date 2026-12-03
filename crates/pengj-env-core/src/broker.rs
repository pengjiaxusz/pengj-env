//! 提权代理安全边界（ADR-0003）。
//!
//! `ElevationBroker` 仅接受经本机 ACL 鉴权的具名提权任务请求，
//! 严禁透传任意未声明命令或参数覆盖。

use crate::config::LoadedConfig;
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
        let mut task = ManagedTask::new("example-admin-tool", "tool", TaskKind::GuiApp);
        task.privilege = privilege;
        task.from_system_only_dir = from_sys_dir;
        LoadedConfig {
            runtime: RuntimeSettings {
                strict_elevated_acl: strict,
            },
            active_profiles: BTreeSet::new(),
            tasks: vec![task],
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
                    task_name: String::from("example-admin-tool"),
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
                    task_name: String::from("example-admin-tool"),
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
                    task_name: String::from("example-admin-tool"),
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
            task_name: String::from("example-admin-tool"),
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
}
