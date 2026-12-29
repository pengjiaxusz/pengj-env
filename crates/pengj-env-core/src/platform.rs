use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{PlatformKind, current_platform};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BackendCapabilities {
    pub platform: PlatformKind,
    pub supports_system_service: bool,
    pub supports_user_agent: bool,
    pub supports_elevated_broker: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPaths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapArtifact {
    pub name: String,
    pub target_path: Option<PathBuf>,
    pub content_or_command: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapPlan {
    pub platform: PlatformKind,
    pub install_steps: Vec<BootstrapArtifact>,
    pub uninstall_steps: Vec<BootstrapArtifact>,
}

pub trait PlatformBackend {
    fn name(&self) -> &'static str;

    fn capabilities(&self) -> BackendCapabilities;

    fn default_paths(&self) -> PlatformPaths;

    fn bootstrap_plan(&self, binary_path: &Path) -> BootstrapPlan;
}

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

    fn default_paths(&self) -> PlatformPaths {
        resolve_default_paths(current_platform())
    }

    fn bootstrap_plan(&self, binary_path: &Path) -> BootstrapPlan {
        build_bootstrap_plan(current_platform(), binary_path)
    }
}

pub fn resolve_default_paths(platform: PlatformKind) -> PlatformPaths {
    let env_override = std::env::var("PENGJ_ENV_DIR")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    match platform {
        PlatformKind::Windows => {
            let roaming = std::env::var("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."));
            let local = std::env::var("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|_| roaming.clone());
            PlatformPaths {
                config_dir: env_override.unwrap_or_else(|| roaming.join("pengj-env")),
                state_dir: local.join("pengj-env"),
            }
        }
        PlatformKind::Linux | PlatformKind::Other => {
            let home = std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."));
            let config_dir = env_override.unwrap_or_else(|| {
                std::env::var("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| home.join(".config"))
                    .join("pengj-env")
            });
            let state_dir = std::env::var("XDG_STATE_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home.join(".local/state"))
                .join("pengj-env");
            PlatformPaths {
                config_dir,
                state_dir,
            }
        }
    }
}

pub fn resolve_system_paths(platform: PlatformKind) -> PlatformPaths {
    match platform {
        PlatformKind::Windows => {
            let base = PathBuf::from(r"C:\ProgramData\pengj-env");
            PlatformPaths {
                state_dir: base.join("state"),
                config_dir: base,
            }
        }
        PlatformKind::Linux | PlatformKind::Other => PlatformPaths {
            config_dir: PathBuf::from("/etc/pengj-env"),
            state_dir: PathBuf::from("/var/lib/pengj-env"),
        },
    }
}

pub fn build_bootstrap_plan(platform: PlatformKind, binary_path: &Path) -> BootstrapPlan {
    let bin = binary_path.display();
    match platform {
        PlatformKind::Windows => BootstrapPlan {
            platform,
            install_steps: vec![
                BootstrapArtifact {
                    name: String::from("windows-service"),
                    target_path: None,
                    content_or_command: format!(
                        "sc.exe create pengj-env binPath= \"\\\"{bin}\\\" service\" start= auto"
                    ),
                },
                BootstrapArtifact {
                    name: String::from("windows-user-agent-task"),
                    target_path: None,
                    content_or_command: format!(
                        "schtasks.exe /Create /TN \"\\pengj-env\\Agent\" /TR \"conhost.exe --headless \\\"{bin}\\\" agent\" /SC ONLOGON /RL HIGHEST /F"
                    ),
                },
            ],
            uninstall_steps: vec![
                BootstrapArtifact {
                    name: String::from("windows-user-agent-task"),
                    target_path: None,
                    content_or_command: String::from(
                        "schtasks.exe /Delete /TN \"\\pengj-env\\Agent\" /F",
                    ),
                },
                BootstrapArtifact {
                    name: String::from("windows-service"),
                    target_path: None,
                    content_or_command: String::from("sc.exe delete pengj-env"),
                },
            ],
        },
        PlatformKind::Linux | PlatformKind::Other => BootstrapPlan {
            platform,
            install_steps: vec![
                BootstrapArtifact {
                    name: String::from("systemd-system-service"),
                    target_path: Some(PathBuf::from("/etc/systemd/system/pengj-env.service")),
                    content_or_command: format!(
                        "[Unit]\nDescription=pengj-env system service\nAfter=network.target\n\n[Service]\nType=simple\nExecStart={bin} service\nRestart=on-failure\nKillMode=process\n\n[Install]\nWantedBy=multi-user.target\n"
                    ),
                },
                BootstrapArtifact {
                    name: String::from("systemd-user-agent"),
                    target_path: Some(PathBuf::from(
                        "~/.config/systemd/user/pengj-env-agent.service",
                    )),
                    content_or_command: format!(
                        "[Unit]\nDescription=pengj-env user session agent\n\n[Service]\nType=simple\nExecStart={bin} agent\nRestart=on-failure\nKillMode=process\n\n[Install]\nWantedBy=default.target\n"
                    ),
                },
            ],
            uninstall_steps: vec![
                BootstrapArtifact {
                    name: String::from("systemd-user-agent"),
                    target_path: Some(PathBuf::from(
                        "~/.config/systemd/user/pengj-env-agent.service",
                    )),
                    content_or_command: String::from(
                        "systemctl --user disable --now pengj-env-agent.service",
                    ),
                },
                BootstrapArtifact {
                    name: String::from("systemd-system-service"),
                    target_path: Some(PathBuf::from("/etc/systemd/system/pengj-env.service")),
                    content_or_command: String::from("systemctl disable --now pengj-env.service"),
                },
            ],
        },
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

    #[test]
    fn builds_windows_and_linux_bootstrap_plans_deterministically() {
        let win = build_bootstrap_plan(PlatformKind::Windows, Path::new("C:/Tools/pengj-env.exe"));
        assert_eq!(win.install_steps.len(), 2);
        assert!(win.install_steps[0].content_or_command.contains("sc.exe"));
        assert!(
            win.install_steps[1]
                .content_or_command
                .contains("/RL HIGHEST")
        );
        assert!(
            win.install_steps[1]
                .content_or_command
                .contains("conhost.exe --headless")
        );

        let linux =
            build_bootstrap_plan(PlatformKind::Linux, Path::new("/usr/local/bin/pengj-env"));
        assert_eq!(linux.install_steps.len(), 2);
        assert!(
            linux.install_steps[0]
                .content_or_command
                .contains("ExecStart=/usr/local/bin/pengj-env service")
        );
        assert!(
            linux.install_steps[1]
                .content_or_command
                .contains("ExecStart=/usr/local/bin/pengj-env agent")
        );
    }
}
