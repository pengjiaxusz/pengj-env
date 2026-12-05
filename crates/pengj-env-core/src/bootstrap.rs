//! Windows 与 Linux 原生开机引导实际安装与卸载执行器。
//!
//! 遵循 ADR-0005，将外部系统命令调用收口在 [`CommandExecutor`] trait 边界之后，
//! 使 Linux `systemd` 单元落盘/清理与 Windows `schtasks.exe` / `sc.exe` 命令编排
//! 均可在无真机与无管理员权限的 CI 环境中确定性验证。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::{CoreError, PlatformKind};

/// Linux 用户态代理的 systemd 单元文件名。
const LINUX_USER_UNIT_NAME: &str = "pengj-env-agent.service";
/// Linux 系统态服务的 systemd 单元文件名。
const LINUX_SYSTEM_UNIT_NAME: &str = "pengj-env.service";
/// Linux 默认系统态 systemd 单元目录。
const LINUX_DEFAULT_SYSTEM_UNIT_DIR: &str = "/etc/systemd/system";
/// Windows 用户态计划任务全名。
const WINDOWS_AGENT_TASK_NAME: &str = r"\pengj-env\Agent";
/// Windows 系统态 SCM 服务名。
const WINDOWS_SERVICE_NAME: &str = "pengj-env";

/// 单次外部命令调用描述，用于审计输出、预演报告与测试断言。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandInvocation {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandInvocation {
    /// 构造一条带程序名与参数列表的命令调用描述。
    pub fn new(
        program: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }
}

/// 外部命令执行完成后捕获的退出码与标准输出/错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 外部系统命令执行器抽象（ADR-0005）。
pub trait CommandExecutor: Send + Sync {
    /// 执行单条外部命令；若进程无法拉起或返回非 0 退出码则返回 [`CoreError::Process`]。
    fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError>;
}

/// 调用宿主操作系统 [`std::process::Command`] 的真实命令执行器。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandExecutor;

impl CommandExecutor for SystemCommandExecutor {
    fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
        let mut command = Command::new(&cmd.program);
        command.args(&cmd.args);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let output = command
            .output()
            .map_err(|err| {
                CoreError::Process(format!(
                    "failed to spawn `{}` ({}): {err}",
                    cmd.program,
                    cmd.args.join(" ")
                ))
            })?;

        let status_code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        if !output.status.success() {
            return Err(CoreError::Process(format!(
                "command `{}` ({}) exited with status {status_code}: {}",
                cmd.program,
                cmd.args.join(" "),
                stderr.trim()
            )));
        }

        Ok(CommandOutput {
            status_code,
            stdout,
            stderr,
        })
    }
}

/// 开机引导安装/卸载的执行选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapOptions {
    /// 当前 `pengj-env` 可执行文件的绝对路径。
    pub binary_path: PathBuf,
    /// 是否同时安装或卸载系统级常驻服务（需管理员/root 权限）。
    pub system_scope: bool,
    /// 仅生成预演报告，不写入/删除文件，也不调用外部命令。
    pub dry_run: bool,
    /// 可选根目录覆盖，主要用于 Linux 单元文件落盘与测试隔离。
    pub root_override: Option<PathBuf>,
}

/// 开机引导安装或卸载完成后返回的确定性执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapExecutionReport {
    pub platform: PlatformKind,
    pub dry_run: bool,
    pub written_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub commands: Vec<CommandInvocation>,
}

/// 按目标平台执行原生开机引导安装。
pub fn execute_install(
    platform: PlatformKind,
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    match platform {
        PlatformKind::Linux => execute_linux_install(opts, executor),
        PlatformKind::Windows => execute_windows_install(opts, executor),
        PlatformKind::Other => Err(CoreError::Process(String::from(
            "native bootstrap install is not supported on this platform",
        ))),
    }
}

/// 按目标平台执行原生开机引导卸载。
pub fn execute_uninstall(
    platform: PlatformKind,
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    match platform {
        PlatformKind::Linux => execute_linux_uninstall(opts, executor),
        PlatformKind::Windows => execute_windows_uninstall(opts, executor),
        PlatformKind::Other => Err(CoreError::Process(String::from(
            "native bootstrap uninstall is not supported on this platform",
        ))),
    }
}

/// 执行 Linux `systemd` 用户态与可选系统态单元的安装。
fn execute_linux_install(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let user_unit_path = resolve_linux_user_unit_path(opts);
    let user_unit_content = render_linux_user_unit(&opts.binary_path);

    let mut units = vec![(user_unit_path, user_unit_content)];
    let mut commands = vec![
        CommandInvocation::new("systemctl", ["--user", "daemon-reload"]),
        CommandInvocation::new(
            "systemctl",
            ["--user", "enable", "--now", LINUX_USER_UNIT_NAME],
        ),
    ];

    if opts.system_scope {
        let system_unit_path = resolve_linux_system_unit_path(opts);
        let system_unit_content = render_linux_system_unit(&opts.binary_path);
        units.push((system_unit_path, system_unit_content));
        commands.push(CommandInvocation::new("systemctl", ["daemon-reload"]));
        commands.push(CommandInvocation::new(
            "systemctl",
            ["enable", "--now", LINUX_SYSTEM_UNIT_NAME],
        ));
    }

    let mut written_files = Vec::with_capacity(units.len());
    for (path, content) in units {
        if !opts.dry_run {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, content)?;
        }
        written_files.push(path);
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform: PlatformKind::Linux,
        dry_run: opts.dry_run,
        written_files,
        removed_files: Vec::new(),
        commands,
    })
}

/// 执行 Linux `systemd` 单元卸载：先停用禁用，再删除已存在单元文件，最后重新加载配置。
fn execute_linux_uninstall(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut target_files = vec![resolve_linux_user_unit_path(opts)];
    let mut disable_commands = vec![CommandInvocation::new(
        "systemctl",
        ["--user", "disable", "--now", LINUX_USER_UNIT_NAME],
    )];
    let mut reload_commands = vec![CommandInvocation::new(
        "systemctl",
        ["--user", "daemon-reload"],
    )];

    if opts.system_scope {
        target_files.push(resolve_linux_system_unit_path(opts));
        disable_commands.push(CommandInvocation::new(
            "systemctl",
            ["disable", "--now", LINUX_SYSTEM_UNIT_NAME],
        ));
        reload_commands.push(CommandInvocation::new("systemctl", ["daemon-reload"]));
    }

    if !opts.dry_run {
        for cmd in &disable_commands {
            executor.run(cmd)?;
        }
    }

    let mut removed_files = Vec::new();
    for path in target_files {
        if path.exists() {
            if !opts.dry_run {
                fs::remove_file(&path)?;
            }
            removed_files.push(path);
        }
    }

    if !opts.dry_run {
        for cmd in &reload_commands {
            executor.run(cmd)?;
        }
    }

    let mut commands = Vec::with_capacity(disable_commands.len() + reload_commands.len());
    commands.extend(disable_commands);
    commands.extend(reload_commands);

    Ok(BootstrapExecutionReport {
        platform: PlatformKind::Linux,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files,
        commands,
    })
}

/// 执行 Windows 计划任务与可选 SCM 系统服务的安装。
fn execute_windows_install(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let bin = opts.binary_path.display();
    // 使用 Windows 原生无头宿主 conhost.exe --headless，杜绝登录与后台拉起时弹出控制台黑框
    let agent_task_run = format!("conhost.exe --headless \"{bin}\" agent");

    let mut commands = vec![CommandInvocation::new(
        "schtasks.exe",
        [
            "/Create",
            "/TN",
            WINDOWS_AGENT_TASK_NAME,
            "/TR",
            agent_task_run.as_str(),
            "/SC",
            "ONLOGON",
            "/RL",
            "LIMITED",
            "/F",
        ],
    )];

    if opts.system_scope {
        let service_bin_path = format!("\"{bin}\" service");
        commands.push(CommandInvocation::new(
            "sc.exe",
            [
                "create",
                WINDOWS_SERVICE_NAME,
                "binPath=",
                service_bin_path.as_str(),
                "start=",
                "auto",
            ],
        ));
        commands.push(CommandInvocation::new(
            "sc.exe",
            ["start", WINDOWS_SERVICE_NAME],
        ));
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform: PlatformKind::Windows,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files: Vec::new(),
        commands,
    })
}

/// 执行 Windows 计划任务与可选 SCM 系统服务的卸载。
fn execute_windows_uninstall(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut commands = vec![CommandInvocation::new(
        "schtasks.exe",
        ["/Delete", "/TN", WINDOWS_AGENT_TASK_NAME, "/F"],
    )];

    if opts.system_scope {
        commands.push(CommandInvocation::new(
            "sc.exe",
            ["stop", WINDOWS_SERVICE_NAME],
        ));
        commands.push(CommandInvocation::new(
            "sc.exe",
            ["delete", WINDOWS_SERVICE_NAME],
        ));
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform: PlatformKind::Windows,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files: Vec::new(),
        commands,
    })
}

/// 解析 Linux 用户态 systemd 单元目标路径。
fn resolve_linux_user_unit_path(opts: &BootstrapOptions) -> PathBuf {
    if let Some(root) = &opts.root_override {
        return root.join("user").join(LINUX_USER_UNIT_NAME);
    }

    let config_root = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".config")
        });

    config_root
        .join("systemd")
        .join("user")
        .join(LINUX_USER_UNIT_NAME)
}

/// 解析 Linux 系统态 systemd 单元目标路径。
fn resolve_linux_system_unit_path(opts: &BootstrapOptions) -> PathBuf {
    if let Some(root) = &opts.root_override {
        return root.join("system").join(LINUX_SYSTEM_UNIT_NAME);
    }

    PathBuf::from(LINUX_DEFAULT_SYSTEM_UNIT_DIR).join(LINUX_SYSTEM_UNIT_NAME)
}

/// 生成 Linux 用户态 `pengj-env-agent.service` 单元文件内容。
fn render_linux_user_unit(binary_path: &Path) -> String {
    let bin = binary_path.display();
    format!(
        "[Unit]\nDescription=pengj-env user session agent\n\n[Service]\nType=simple\nExecStart={bin} agent\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
    )
}

/// 生成 Linux 系统态 `pengj-env.service` 单元文件内容。
fn render_linux_system_unit(binary_path: &Path) -> String {
    let bin = binary_path.display();
    format!(
        "[Unit]\nDescription=pengj-env system service\nAfter=network.target\n\n[Service]\nType=simple\nExecStart={bin} service\nRestart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n"
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;

    /// 可记录外部命令调用序列的测试替身执行器。
    #[derive(Default)]
    struct FakeCommandExecutor {
        recorded: Mutex<Vec<CommandInvocation>>,
    }

    impl FakeCommandExecutor {
        fn recorded_commands(&self) -> Vec<CommandInvocation> {
            self.recorded
                .lock()
                .expect("fake executor mutex should not be poisoned")
                .clone()
        }
    }

    impl CommandExecutor for FakeCommandExecutor {
        fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
            self.recorded
                .lock()
                .expect("fake executor mutex should not be poisoned")
                .push(cmd.clone());
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn linux_dry_run_writes_no_files_and_runs_no_commands() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from("/usr/local/bin/pengj-env"),
            system_scope: true,
            dry_run: true,
            root_override: Some(temp_dir.path().to_path_buf()),
        };

        let report = execute_install(PlatformKind::Linux, &opts, &executor)
            .expect("linux dry-run install should succeed");

        assert_eq!(report.platform, PlatformKind::Linux);
        assert!(report.dry_run);
        assert_eq!(report.written_files.len(), 2);
        assert_eq!(report.commands.len(), 4);
        assert!(executor.recorded_commands().is_empty());

        let user_unit = temp_dir.path().join("user").join(LINUX_USER_UNIT_NAME);
        let system_unit = temp_dir.path().join("system").join(LINUX_SYSTEM_UNIT_NAME);
        assert!(!user_unit.exists());
        assert!(!system_unit.exists());
    }

    #[test]
    fn linux_install_and_uninstall_manage_units_and_systemctl_commands() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let install_executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from("/usr/local/bin/pengj-env"),
            system_scope: true,
            dry_run: false,
            root_override: Some(temp_dir.path().to_path_buf()),
        };

        let install_report = execute_install(PlatformKind::Linux, &opts, &install_executor)
            .expect("linux install should succeed");

        let user_unit = temp_dir.path().join("user").join(LINUX_USER_UNIT_NAME);
        let system_unit = temp_dir.path().join("system").join(LINUX_SYSTEM_UNIT_NAME);
        assert!(user_unit.exists());
        assert!(system_unit.exists());
        assert_eq!(
            install_report.written_files,
            vec![user_unit.clone(), system_unit.clone()]
        );

        let user_content = fs::read_to_string(&user_unit).expect("read user unit");
        let system_content = fs::read_to_string(&system_unit).expect("read system unit");
        assert!(user_content.contains("ExecStart=/usr/local/bin/pengj-env agent"));
        assert!(system_content.contains("ExecStart=/usr/local/bin/pengj-env service"));

        let expected_install_cmds = vec![
            CommandInvocation::new("systemctl", ["--user", "daemon-reload"]),
            CommandInvocation::new(
                "systemctl",
                ["--user", "enable", "--now", LINUX_USER_UNIT_NAME],
            ),
            CommandInvocation::new("systemctl", ["daemon-reload"]),
            CommandInvocation::new("systemctl", ["enable", "--now", LINUX_SYSTEM_UNIT_NAME]),
        ];
        assert_eq!(install_report.commands, expected_install_cmds);
        assert_eq!(install_executor.recorded_commands(), expected_install_cmds);

        let uninstall_executor = FakeCommandExecutor::default();
        let uninstall_report = execute_uninstall(PlatformKind::Linux, &opts, &uninstall_executor)
            .expect("linux uninstall should succeed");

        assert!(!user_unit.exists());
        assert!(!system_unit.exists());
        assert_eq!(uninstall_report.removed_files, vec![user_unit, system_unit]);

        let expected_uninstall_cmds = vec![
            CommandInvocation::new(
                "systemctl",
                ["--user", "disable", "--now", LINUX_USER_UNIT_NAME],
            ),
            CommandInvocation::new("systemctl", ["disable", "--now", LINUX_SYSTEM_UNIT_NAME]),
            CommandInvocation::new("systemctl", ["--user", "daemon-reload"]),
            CommandInvocation::new("systemctl", ["daemon-reload"]),
        ];
        assert_eq!(uninstall_report.commands, expected_uninstall_cmds);
        assert_eq!(
            uninstall_executor.recorded_commands(),
            expected_uninstall_cmds
        );
    }

    #[test]
    fn windows_install_and_uninstall_build_and_run_schtasks_and_sc_commands() {
        let install_executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\Tools\pengj-env.exe"),
            system_scope: true,
            dry_run: false,
            root_override: None,
        };

        let install_report = execute_install(PlatformKind::Windows, &opts, &install_executor)
            .expect("windows install should succeed");

        let expected_install_cmds = vec![
            CommandInvocation::new(
                "schtasks.exe",
                [
                    "/Create",
                    "/TN",
                    WINDOWS_AGENT_TASK_NAME,
                    "/TR",
                    "conhost.exe --headless \"C:\\Tools\\pengj-env.exe\" agent",
                    "/SC",
                    "ONLOGON",
                    "/RL",
                    "LIMITED",
                    "/F",
                ],
            ),
            CommandInvocation::new(
                "sc.exe",
                [
                    "create",
                    WINDOWS_SERVICE_NAME,
                    "binPath=",
                    "\"C:\\Tools\\pengj-env.exe\" service",
                    "start=",
                    "auto",
                ],
            ),
            CommandInvocation::new("sc.exe", ["start", WINDOWS_SERVICE_NAME]),
        ];
        assert_eq!(install_report.platform, PlatformKind::Windows);
        assert!(install_report.written_files.is_empty());
        assert_eq!(install_report.commands, expected_install_cmds);
        assert_eq!(install_executor.recorded_commands(), expected_install_cmds);
        assert!(
            install_report.commands[0]
                .args
                .windows(2)
                .any(|pair| pair == ["/RL", "LIMITED"])
        );

        let uninstall_executor = FakeCommandExecutor::default();
        let uninstall_report = execute_uninstall(PlatformKind::Windows, &opts, &uninstall_executor)
            .expect("windows uninstall should succeed");

        let expected_uninstall_cmds = vec![
            CommandInvocation::new(
                "schtasks.exe",
                ["/Delete", "/TN", WINDOWS_AGENT_TASK_NAME, "/F"],
            ),
            CommandInvocation::new("sc.exe", ["stop", WINDOWS_SERVICE_NAME]),
            CommandInvocation::new("sc.exe", ["delete", WINDOWS_SERVICE_NAME]),
        ];
        assert_eq!(uninstall_report.commands, expected_uninstall_cmds);
        assert_eq!(
            uninstall_executor.recorded_commands(),
            expected_uninstall_cmds
        );
    }

    #[test]
    fn windows_dry_run_skips_command_execution() {
        let executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\Tools\pengj-env.exe"),
            system_scope: false,
            dry_run: true,
            root_override: None,
        };

        let report = execute_install(PlatformKind::Windows, &opts, &executor)
            .expect("windows dry-run install should succeed");

        assert!(report.dry_run);
        assert_eq!(report.commands.len(), 1);
        assert!(executor.recorded_commands().is_empty());
    }
}
