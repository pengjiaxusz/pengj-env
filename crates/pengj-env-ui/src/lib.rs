pub mod client;
pub mod i18n;
pub mod icon;
pub mod layout;
pub mod scene;
pub mod state;
pub mod updater;
pub mod window;

use pengj_env_core::{PlatformKind, current_platform};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiBootstrapStatus {
    pub platform: PlatformKind,
    pub ui_framework: &'static str,
    pub ready: bool,
}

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
