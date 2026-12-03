//! 面向 Windows 与 Linux 的平台后端抽象。

use crate::{PlatformKind, current_platform};

/// 宿主操作系统后端暴露的能力声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub platform: PlatformKind,
    pub supports_system_service: bool,
    pub supports_user_agent: bool,
    pub supports_elevated_broker: bool,
}

/// 按目标操作系统实现的抽象宿主平台适配器。
pub trait PlatformBackend {
    /// 便于人类阅读的后端标识（如 `windows-scm-and-agent` 或 `linux-systemd`）。
    fn name(&self) -> &'static str;

    /// 返回当前平台后端支持的静态能力集合。
    fn capabilities(&self) -> BackendCapabilities;
}

/// 当前编译目标对应的宿主平台后端占位实现。
#[derive(Debug, Default, Clone, Copy)]
pub struct HostBackend;

impl PlatformBackend for HostBackend {
    fn name(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "windows-scm-and-agent"
        }
        #[cfg(target_os = "linux")]
        {
            "linux-systemd"
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            "generic-fallback"
        }
    }

    fn capabilities(&self) -> BackendCapabilities {
        let platform = current_platform();
        match platform {
            PlatformKind::Windows | PlatformKind::Linux => BackendCapabilities {
                platform,
                supports_system_service: true,
                supports_user_agent: true,
                supports_elevated_broker: true,
            },
            PlatformKind::Other => BackendCapabilities {
                platform,
                supports_system_service: false,
                supports_user_agent: true,
                supports_elevated_broker: false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_backend_reports_expected_capabilities() {
        let backend = HostBackend;
        let caps = backend.capabilities();
        assert_eq!(caps.platform, current_platform());
        assert!(caps.supports_user_agent);
        assert!(!backend.name().is_empty());
    }
}
