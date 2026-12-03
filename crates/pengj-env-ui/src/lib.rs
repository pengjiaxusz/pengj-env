//! `pengj-env` 的桌面 UI 壳子 crate。
//!
//! 本 crate 用于将基于 `submodules/unbound-ui` 构建的图形界面层，
//! 与无头核心逻辑和 CLI 控制端清晰隔离。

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

/// 在接入完整 GUI 运行时之前，用于探针检查的 UI 壳子就绪摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiBootstrapStatus {
    pub platform: PlatformKind,
    pub ui_framework: &'static str,
    pub ready: bool,
}

/// 在不依赖真实 GPU 或显示服务的情况下探测 UI 壳子配置是否就绪。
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
