//! `pengj-env` 的跨平台核心抽象层。
//!
//! 本 crate 定义供系统服务层、用户态代理、CLI 控制端与桌面 UI 壳子共享的
//! 平台无关运行时模型。

pub mod platform;

/// `pengj-env` 识别的目标操作系统类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformKind {
    Windows,
    Linux,
    Other,
}

/// 受管任务请求使用的执行权限级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrivilegeLevel {
    /// 以普通交互式用户权限运行。
    User,
    /// 以管理员或提权后的高权限运行。
    Elevated,
}

/// 受管任务的生命周期作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeScope {
    /// 随系统开机启动，无需等待桌面用户登录。
    System,
    /// 随用户登录会话启动。
    User,
}

/// 受管工作负载的运行形态分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    /// 桌面 GUI 应用，每个会话仅启动一次。
    GuiApp,
    /// 后台常驻命令行或守护进程，按重启策略持续守护。
    Daemon,
    /// 短时执行的初始化或维护脚本。
    OneshotScript,
}

/// 单个受管应用、脚本或守护进程的声明式描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedTask {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub kind: TaskKind,
    pub scope: RuntimeScope,
    pub privilege: PrivilegeLevel,
}

impl ManagedTask {
    /// 创建一个带有默认用户作用域与普通权限的声明式任务描述。
    pub fn new(name: impl Into<String>, command: impl Into<String>, kind: TaskKind) -> Self {
        Self {
            name: name.into(),
            command: command.into(),
            args: Vec::new(),
            kind,
            scope: RuntimeScope::User,
            privilege: PrivilegeLevel::User,
        }
    }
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
    fn managed_task_defaults_are_user_scoped() {
        let task = ManagedTask::new("example-app", "/usr/bin/example-app", TaskKind::GuiApp);
        assert_eq!(task.name, "example-app");
        assert_eq!(task.scope, RuntimeScope::User);
        assert_eq!(task.privilege, PrivilegeLevel::User);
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
