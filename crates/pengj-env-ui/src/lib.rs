//! `pengj-env` 的桌面客户端 UI crate（基于 `submodules/unbound-ui`）。
//!
//! 本 crate 将图形界面状态机、双作用域控制面聚合客户端、`unbound-ui`
//! 视图布局、GPU 场景生成、原生跨平台窗口宿主及无头几何验证清晰隔离于无头核心之外（ADR-0006）。

pub mod client;
pub mod i18n;
pub mod icon;
pub mod layout;
pub mod scene;
pub mod state;
pub mod updater;
pub mod window;

use pengj_env_core::{PlatformKind, current_platform};

/// 初始化桌面 UI 壳子所需的基础配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiShellConfig {
    pub title: String,
    pub start_minimized: bool,
}

impl Default for UiShellConfig {
    fn default() -> Self {
        Self {
            title: String::from("pengj-env"),
            start_minimized: false,
        }
    }
}

/// 面向诊断探针的 UI 就绪摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiBootstrapStatus {
    pub platform: PlatformKind,
    pub ui_framework: &'static str,
    pub ready: bool,
}

/// 在不依赖真实 GPU 或显示服务的情况下探测 UI 模块就绪状态。
pub fn bootstrap_status(config: &UiShellConfig) -> UiBootstrapStatus {
    UiBootstrapStatus {
        platform: current_platform(),
        ui_framework: "unbound-ui",
        ready: !config.title.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ui_shell_config_is_ready() {
        let config = UiShellConfig::default();
        let status = bootstrap_status(&config);
        assert_eq!(status.ui_framework, "unbound-ui");
        assert!(status.ready);
    }
}
