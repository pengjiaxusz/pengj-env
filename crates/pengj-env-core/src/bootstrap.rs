//! Windows 与 Linux 原生双模式开机引导安装、卸载、状态探测与手动启停执行器。
//!
//! 遵循 ADR-0005，将外部系统命令调用收口在 [`CommandExecutor`] trait 边界之后，
//! 使 Linux `systemd`（`--user` / system）与 Windows `schtasks.exe` / `sc.exe` 命令编排
//! 均可在无真机与无管理员权限的 CI 环境中确定性验证。
//!
//! 设计约束：安装操作仅注册开机引导项（并配置无超时限制与故障自恢复），
//! **默认不立即启动**，需由用户通过 CLI 或 GUI 显式触发启动。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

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
/// Windows 用户态计划任务调优脚本（移除默认 72h 限制、允许电池运行并启用崩溃自重启）。
const WINDOWS_AGENT_TASK_TUNE_SCRIPT: &str = "$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1); Set-ScheduledTask -TaskPath '\\pengj-env\\' -TaskName 'Agent' -Settings $s | Out-Null";

/// 开机引导的目标运行模式（支持用户按需单选或双开）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapMode {
    /// 仅用户态：Windows 登录计划任务 / Linux `systemd --user`（免管理员，支持桌面 GUI 应用）。
    #[default]
    User,
    /// 仅系统态：Windows SCM 系统服务 / Linux `systemd` 系统服务（开机未登录即可运行）。
    System,
    /// 同时安装或控制用户态与系统态。
    Both,
}

impl BootstrapMode {
    /// 是否包含用户态模式。
    #[must_use]
    pub const fn includes_user(self) -> bool {
        matches!(self, Self::User | Self::Both)
    }

    /// 是否包含系统态模式。
    #[must_use]
    pub const fn includes_system(self) -> bool {
        matches!(self, Self::System | Self::Both)
    }

    /// 返回小写模式名称。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
            Self::Both => "both",
        }
    }

    /// 解析命令行模式参数（`user` / `system` / `both`）。
    pub fn parse_mode(raw: &str) -> Result<Self, String> {
        match raw {
            "user" => Ok(Self::User),
            "system" => Ok(Self::System),
            "both" => Ok(Self::Both),
            other => Err(format!(
                "invalid --mode value `{other}` (expected: user, system, or both)"
            )),
        }
    }
}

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
        let output = command.output().map_err(|err| {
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

/// 开机引导安装、卸载与手动启停的执行选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapOptions {
    /// 当前 `pengj-env` 可执行文件的绝对路径。
    pub binary_path: PathBuf,
    /// 目标开机引导模式（用户态、系统态或双模式）。
    pub mode: BootstrapMode,
    /// 仅生成预演报告，不写入/删除文件，也不调用外部命令。
    pub dry_run: bool,
    /// 可选根目录覆盖，主要用于 Linux 单元文件落盘与测试隔离。
    pub root_override: Option<PathBuf>,
    /// 可选系统服务配置目录（传入后显式写入 Windows `binPath` 与 Linux `ExecStart` 的 `--config`）。
    pub config_dir: Option<PathBuf>,
    /// 可选系统服务状态目录（传入后显式写入 `--state-dir`）。
    pub state_dir: Option<PathBuf>,
    /// 可选目标登录用户名（仅在 Windows 用户态 `install` 时生效，传入后通过 PowerShell `Register-ScheduledTask` 注册）。
    pub target_user: Option<String>,
}

/// 开机引导安装、卸载或启停完成后返回的确定性执行报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BootstrapExecutionReport {
    pub platform: PlatformKind,
    pub mode: BootstrapMode,
    pub dry_run: bool,
    pub written_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub commands: Vec<CommandInvocation>,
}

/// 单个开机引导模式当前的安装与运行状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapUnitStatus {
    pub mode: BootstrapMode,
    pub unit_name: String,
    pub installed: bool,
    pub running: bool,
    pub detail: String,
}

/// 宿主双模式（User 与 System）开机引导的实时状态报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapStatusReport {
    pub platform: PlatformKind,
    pub user: BootstrapUnitStatus,
    pub system: BootstrapUnitStatus,
}

/// 按目标平台执行原生开机引导安装（仅注册开机项，默认不立即启动）。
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

/// 手动开启已注册的开机引导项（计划任务 / 系统服务 / systemd 单元）。
pub fn execute_start(
    platform: PlatformKind,
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut commands = Vec::new();
    match platform {
        PlatformKind::Linux => {
            if opts.mode.includes_user() {
                commands.push(CommandInvocation::new(
                    "systemctl",
                    ["--user", "start", LINUX_USER_UNIT_NAME],
                ));
            }
            if opts.mode.includes_system() {
                commands.push(CommandInvocation::new(
                    "systemctl",
                    ["start", LINUX_SYSTEM_UNIT_NAME],
                ));
            }
        }
        PlatformKind::Windows => {
            if opts.mode.includes_user() {
                commands.push(CommandInvocation::new(
                    "schtasks.exe",
                    ["/Run", "/TN", WINDOWS_AGENT_TASK_NAME],
                ));
            }
            if opts.mode.includes_system() {
                commands.push(CommandInvocation::new(
                    "sc.exe",
                    ["start", WINDOWS_SERVICE_NAME],
                ));
            }
        }
        PlatformKind::Other => {
            return Err(CoreError::Process(String::from(
                "native bootstrap start is not supported on this platform",
            )));
        }
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform,
        mode: opts.mode,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files: Vec::new(),
        commands,
    })
}

/// 手动停止运行中的开机引导项（计划任务 / 系统服务 / systemd 单元）。
pub fn execute_stop(
    platform: PlatformKind,
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut commands = Vec::new();
    match platform {
        PlatformKind::Linux => {
            if opts.mode.includes_user() {
                commands.push(CommandInvocation::new(
                    "systemctl",
                    ["--user", "stop", LINUX_USER_UNIT_NAME],
                ));
            }
            if opts.mode.includes_system() {
                commands.push(CommandInvocation::new(
                    "systemctl",
                    ["stop", LINUX_SYSTEM_UNIT_NAME],
                ));
            }
        }
        PlatformKind::Windows => {
            if opts.mode.includes_user() {
                commands.push(CommandInvocation::new(
                    "schtasks.exe",
                    ["/End", "/TN", WINDOWS_AGENT_TASK_NAME],
                ));
            }
            if opts.mode.includes_system() {
                commands.push(CommandInvocation::new(
                    "sc.exe",
                    ["stop", WINDOWS_SERVICE_NAME],
                ));
            }
        }
        PlatformKind::Other => {
            return Err(CoreError::Process(String::from(
                "native bootstrap stop is not supported on this platform",
            )));
        }
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform,
        mode: opts.mode,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files: Vec::new(),
        commands,
    })
}

/// 查询当前宿主双模式（User 与 System）开机引导的安装与运行状态。
pub fn query_bootstrap_status(
    platform: PlatformKind,
    root_override: Option<&Path>,
    executor: &dyn CommandExecutor,
) -> BootstrapStatusReport {
    let opts = BootstrapOptions {
        binary_path: PathBuf::new(),
        mode: BootstrapMode::Both,
        dry_run: true,
        root_override: root_override.map(Path::to_path_buf),
        config_dir: None,
        state_dir: None,
        target_user: None,
    };
    match platform {
        PlatformKind::Windows => BootstrapStatusReport {
            platform,
            user: query_windows_user_status(executor),
            system: query_windows_system_status(executor),
        },
        PlatformKind::Linux => BootstrapStatusReport {
            platform,
            user: query_linux_unit_status(
                BootstrapMode::User,
                LINUX_USER_UNIT_NAME,
                &resolve_linux_user_unit_path(&opts),
                true,
                executor,
            ),
            system: query_linux_unit_status(
                BootstrapMode::System,
                LINUX_SYSTEM_UNIT_NAME,
                &resolve_linux_system_unit_path(&opts),
                false,
                executor,
            ),
        },
        PlatformKind::Other => BootstrapStatusReport {
            platform,
            user: BootstrapUnitStatus {
                mode: BootstrapMode::User,
                unit_name: String::from("user-agent"),
                installed: false,
                running: false,
                detail: String::from("unsupported platform"),
            },
            system: BootstrapUnitStatus {
                mode: BootstrapMode::System,
                unit_name: String::from("system-service"),
                installed: false,
                running: false,
                detail: String::from("unsupported platform"),
            },
        },
    }
}

fn query_windows_user_status(executor: &dyn CommandExecutor) -> BootstrapUnitStatus {
    let cmd = CommandInvocation::new(
        "schtasks.exe",
        ["/Query", "/TN", WINDOWS_AGENT_TASK_NAME, "/FO", "LIST"],
    );
    match executor.run(&cmd) {
        Ok(out) => {
            let lower = out.stdout.to_ascii_lowercase();
            // 兼容英文 Windows（"Running"）与简体中文 Windows（Unicode 转义保持纯 ASCII 源码）
            let running = lower.contains("running")
                || out.stdout.contains("\u{6b63}\u{5728}\u{8fd0}\u{884c}");
            let detail = if running {
                String::from("Scheduled task installed and running")
            } else {
                String::from("Scheduled task installed (stopped)")
            };
            BootstrapUnitStatus {
                mode: BootstrapMode::User,
                unit_name: String::from(WINDOWS_AGENT_TASK_NAME),
                installed: true,
                running,
                detail,
            }
        }
        Err(_) => BootstrapUnitStatus {
            mode: BootstrapMode::User,
            unit_name: String::from(WINDOWS_AGENT_TASK_NAME),
            installed: false,
            running: false,
            detail: String::from("Scheduled task not installed"),
        },
    }
}

fn query_windows_system_status(executor: &dyn CommandExecutor) -> BootstrapUnitStatus {
    let cmd = CommandInvocation::new("sc.exe", ["query", WINDOWS_SERVICE_NAME]);
    match executor.run(&cmd) {
        Ok(out) => {
            let running = out.stdout.to_ascii_uppercase().contains("RUNNING");
            let detail = if running {
                String::from("Windows Service installed and running")
            } else {
                String::from("Windows Service installed (stopped)")
            };
            BootstrapUnitStatus {
                mode: BootstrapMode::System,
                unit_name: String::from(WINDOWS_SERVICE_NAME),
                installed: true,
                running,
                detail,
            }
        }
        Err(_) => BootstrapUnitStatus {
            mode: BootstrapMode::System,
            unit_name: String::from(WINDOWS_SERVICE_NAME),
            installed: false,
            running: false,
            detail: String::from("Windows Service not installed"),
        },
    }
}

fn query_linux_unit_status(
    mode: BootstrapMode,
    unit_name: &str,
    unit_path: &Path,
    user_scope: bool,
    executor: &dyn CommandExecutor,
) -> BootstrapUnitStatus {
    let installed = unit_path.exists();
    let cmd = if user_scope {
        CommandInvocation::new("systemctl", ["--user", "is-active", unit_name])
    } else {
        CommandInvocation::new("systemctl", ["is-active", unit_name])
    };
    let running = executor
        .run(&cmd)
        .is_ok_and(|out| out.stdout.trim() == "active");
    let detail = match (installed, running) {
        (true, true) => String::from("systemd unit installed and active"),
        (true, false) => String::from("systemd unit installed (inactive)"),
        (false, true) => String::from("systemd unit active (external)"),
        (false, false) => String::from("systemd unit not installed"),
    };
    BootstrapUnitStatus {
        mode,
        unit_name: unit_name.to_owned(),
        installed,
        running,
        detail,
    }
}

/// 执行 Linux `systemd` 单元安装（仅注册开机自启，不附带 `--now` 立即启动）。
fn execute_linux_install(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut units = Vec::new();
    let mut commands = Vec::new();

    if opts.mode.includes_user() {
        let user_unit_path = resolve_linux_user_unit_path(opts);
        let user_unit_content = render_linux_user_unit(&opts.binary_path);
        units.push((user_unit_path, user_unit_content));
        commands.push(CommandInvocation::new(
            "systemctl",
            ["--user", "daemon-reload"],
        ));
        commands.push(CommandInvocation::new(
            "systemctl",
            ["--user", "enable", LINUX_USER_UNIT_NAME],
        ));
    }

    if opts.mode.includes_system() {
        let system_unit_path = resolve_linux_system_unit_path(opts);
        let system_unit_content = render_linux_system_unit(&opts.binary_path);
        units.push((system_unit_path, system_unit_content));
        commands.push(CommandInvocation::new("systemctl", ["daemon-reload"]));
        commands.push(CommandInvocation::new(
            "systemctl",
            ["enable", LINUX_SYSTEM_UNIT_NAME],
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
        mode: opts.mode,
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
    let mut target_files = Vec::new();
    let mut disable_commands = Vec::new();
    let mut reload_commands = Vec::new();

    if opts.mode.includes_user() {
        target_files.push(resolve_linux_user_unit_path(opts));
        disable_commands.push(CommandInvocation::new(
            "systemctl",
            ["--user", "disable", "--now", LINUX_USER_UNIT_NAME],
        ));
        reload_commands.push(CommandInvocation::new(
            "systemctl",
            ["--user", "daemon-reload"],
        ));
    }

    if opts.mode.includes_system() {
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
        mode: opts.mode,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files,
        commands,
    })
}

/// 执行 Windows 计划任务与/或 SCM 系统服务注册（仅注册并配置自恢复，默认不立即启动）。
fn execute_windows_install(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let bin = opts.binary_path.display();
    let mut commands = Vec::new();

    if opts.mode.includes_user() {
        if let Some(user) = opts.target_user.as_deref() {
            let script = build_windows_register_task_script(&opts.binary_path, user);
            commands.push(CommandInvocation::new(
                "powershell.exe",
                [
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    script.as_str(),
                ],
            ));
        } else {
            // 使用 Windows 原生无头宿主 conhost.exe --headless，杜绝登录与后台拉起时弹出控制台黑框
            let agent_task_run = format!("conhost.exe --headless \"{bin}\" agent");
            commands.push(CommandInvocation::new(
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
            ));
            commands.push(CommandInvocation::new(
                "powershell.exe",
                [
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    WINDOWS_AGENT_TASK_TUNE_SCRIPT,
                ],
            ));
        }
    }

    if opts.mode.includes_system() {
        let mut service_bin_path = format!("\"{bin}\" service");
        if let Some(cfg) = &opts.config_dir {
            service_bin_path.push_str(&format!(" --config \"{}\"", cfg.display()));
        }
        if let Some(st) = &opts.state_dir {
            service_bin_path.push_str(&format!(" --state-dir \"{}\"", st.display()));
        }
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
            [
                "failure",
                WINDOWS_SERVICE_NAME,
                "reset=",
                "86400",
                "actions=",
                "restart/5000/restart/15000/restart/30000",
            ],
        ));
    }

    if !opts.dry_run {
        for cmd in &commands {
            executor.run(cmd)?;
        }
    }

    Ok(BootstrapExecutionReport {
        platform: PlatformKind::Windows,
        mode: opts.mode,
        dry_run: opts.dry_run,
        written_files: Vec::new(),
        removed_files: Vec::new(),
        commands,
    })
}

/// 执行 Windows 计划任务与/或 SCM 系统服务的卸载。
fn execute_windows_uninstall(
    opts: &BootstrapOptions,
    executor: &dyn CommandExecutor,
) -> Result<BootstrapExecutionReport, CoreError> {
    let mut commands = Vec::new();

    if opts.mode.includes_user() {
        commands.push(CommandInvocation::new(
            "schtasks.exe",
            ["/Delete", "/TN", WINDOWS_AGENT_TASK_NAME, "/F"],
        ));
    }

    if opts.mode.includes_system() {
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
        mode: opts.mode,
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

/// 转义 PowerShell 单引号字符串中的单引号字面量。
fn escape_ps_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

/// 转义 PowerShell 双引号字符串中的特殊字符。
fn escape_ps_double_quoted(value: &str) -> String {
    value
        .replace('`', "``")
        .replace('"', "`\"")
        .replace('$', "`$")
}

/// 构造在 Windows 上以指定登录用户身份注册 `\pengj-env\Agent` 计划任务的 PowerShell 脚本。
fn build_windows_register_task_script(binary_path: &Path, user: &str) -> String {
    let bin = escape_ps_single_quoted(&binary_path.display().to_string());
    let escaped_user = escape_ps_double_quoted(user);
    format!(
        "$a = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument '--headless \"{bin}\" agent'; \
         $t = New-ScheduledTaskTrigger -AtLogOn -User \"{escaped_user}\"; \
         $p = New-ScheduledTaskPrincipal -UserId \"{escaped_user}\" -LogonType Interactive -RunLevel Limited; \
         $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1); \
         Register-ScheduledTask -TaskPath '\\pengj-env\\' -TaskName 'Agent' -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null"
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;

    #[derive(Default)]
    struct FakeCommandExecutor {
        recorded: Mutex<Vec<CommandInvocation>>,
        responses: Mutex<Vec<Result<CommandOutput, String>>>,
    }

    impl FakeCommandExecutor {
        fn with_responses(responses: Vec<Result<CommandOutput, String>>) -> Self {
            Self {
                recorded: Mutex::new(Vec::new()),
                responses: Mutex::new(responses),
            }
        }

        fn recorded_commands(&self) -> Vec<CommandInvocation> {
            self.recorded.lock().expect("fake executor lock").clone()
        }
    }

    impl CommandExecutor for FakeCommandExecutor {
        fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
            self.recorded
                .lock()
                .expect("fake executor lock")
                .push(cmd.clone());
            let mut responses = self.responses.lock().expect("fake responses lock");
            if !responses.is_empty() {
                return responses.remove(0).map_err(CoreError::Process);
            }
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn linux_dry_run_install_does_not_write_files_or_execute_commands() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from("/usr/local/bin/pengj-env"),
            mode: BootstrapMode::Both,
            dry_run: true,
            root_override: Some(temp_dir.path().to_path_buf()),
            config_dir: None,
            state_dir: None,
            target_user: None,
        };

        let report = execute_install(PlatformKind::Linux, &opts, &executor)
            .expect("linux dry-run install should succeed");

        assert_eq!(report.platform, PlatformKind::Linux);
        assert_eq!(report.mode, BootstrapMode::Both);
        assert!(report.dry_run);
        assert_eq!(report.written_files.len(), 2);
        assert_eq!(report.commands.len(), 4);
        assert!(executor.recorded_commands().is_empty());
        assert!(
            report
                .commands
                .iter()
                .all(|cmd| !cmd.args.iter().any(|arg| arg == "--now"))
        );

        let user_unit = temp_dir.path().join("user").join(LINUX_USER_UNIT_NAME);
        let system_unit = temp_dir.path().join("system").join(LINUX_SYSTEM_UNIT_NAME);
        assert!(!user_unit.exists());
        assert!(!system_unit.exists());
    }

    #[test]
    fn linux_install_registers_without_auto_start_and_uninstall_cleans_up() {
        let temp_dir = TempDir::new().expect("create temp dir");
        let install_executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from("/usr/local/bin/pengj-env"),
            mode: BootstrapMode::Both,
            dry_run: false,
            root_override: Some(temp_dir.path().to_path_buf()),
            config_dir: None,
            state_dir: None,
            target_user: None,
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

        let expected_install_cmds = vec![
            CommandInvocation::new("systemctl", ["--user", "daemon-reload"]),
            CommandInvocation::new("systemctl", ["--user", "enable", LINUX_USER_UNIT_NAME]),
            CommandInvocation::new("systemctl", ["daemon-reload"]),
            CommandInvocation::new("systemctl", ["enable", LINUX_SYSTEM_UNIT_NAME]),
        ];
        assert_eq!(install_report.commands, expected_install_cmds);
        assert_eq!(install_executor.recorded_commands(), expected_install_cmds);

        let uninstall_executor = FakeCommandExecutor::default();
        let uninstall_report = execute_uninstall(PlatformKind::Linux, &opts, &uninstall_executor)
            .expect("linux uninstall should succeed");

        assert!(!user_unit.exists());
        assert!(!system_unit.exists());
        assert_eq!(uninstall_report.removed_files, vec![user_unit, system_unit]);
    }

    #[test]
    fn windows_install_registers_both_modes_without_auto_starting() {
        let install_executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\Tools\pengj-env.exe"),
            mode: BootstrapMode::Both,
            dry_run: false,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: None,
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
                "powershell.exe",
                [
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    WINDOWS_AGENT_TASK_TUNE_SCRIPT,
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
            CommandInvocation::new(
                "sc.exe",
                [
                    "failure",
                    WINDOWS_SERVICE_NAME,
                    "reset=",
                    "86400",
                    "actions=",
                    "restart/5000/restart/15000/restart/30000",
                ],
            ),
        ];
        assert_eq!(install_report.platform, PlatformKind::Windows);
        assert_eq!(install_report.commands, expected_install_cmds);
        assert_eq!(install_executor.recorded_commands(), expected_install_cmds);
        // 确认安装阶段绝不自动启动计划任务或系统服务
        assert!(install_report.commands.iter().all(|cmd| {
            !(cmd.program == "sc.exe" && cmd.args.first().map(String::as_str) == Some("start"))
                && !(cmd.program == "schtasks.exe"
                    && cmd.args.first().map(String::as_str) == Some("/Run"))
        }));
    }

    #[test]
    fn windows_system_only_install_does_not_touch_user_task() {
        let executor = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\Tools\pengj-env.exe"),
            mode: BootstrapMode::System,
            dry_run: false,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: None,
        };

        let report = execute_install(PlatformKind::Windows, &opts, &executor)
            .expect("windows system-only install");
        assert_eq!(report.commands.len(), 2);
        assert!(report.commands.iter().all(|cmd| cmd.program == "sc.exe"));
    }

    #[test]
    fn explicit_start_and_stop_respect_mode_on_windows_and_linux() {
        let win_exec = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\Tools\pengj-env.exe"),
            mode: BootstrapMode::Both,
            dry_run: false,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: None,
        };
        let start_rep = execute_start(PlatformKind::Windows, &opts, &win_exec).expect("win start");
        assert_eq!(
            start_rep.commands,
            vec![
                CommandInvocation::new("schtasks.exe", ["/Run", "/TN", WINDOWS_AGENT_TASK_NAME]),
                CommandInvocation::new("sc.exe", ["start", WINDOWS_SERVICE_NAME]),
            ]
        );

        let stop_rep = execute_stop(PlatformKind::Windows, &opts, &win_exec).expect("win stop");
        assert_eq!(
            stop_rep.commands,
            vec![
                CommandInvocation::new("schtasks.exe", ["/End", "/TN", WINDOWS_AGENT_TASK_NAME]),
                CommandInvocation::new("sc.exe", ["stop", WINDOWS_SERVICE_NAME]),
            ]
        );

        let linux_exec = FakeCommandExecutor::default();
        let linux_opts = BootstrapOptions {
            binary_path: PathBuf::from("/usr/local/bin/pengj-env"),
            mode: BootstrapMode::System,
            dry_run: false,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: None,
        };
        let l_start =
            execute_start(PlatformKind::Linux, &linux_opts, &linux_exec).expect("linux start");
        assert_eq!(
            l_start.commands,
            vec![CommandInvocation::new(
                "systemctl",
                ["start", LINUX_SYSTEM_UNIT_NAME],
            )]
        );
    }

    #[test]
    fn query_bootstrap_status_detects_windows_and_linux_states() {
        let win_exec = FakeCommandExecutor::with_responses(vec![
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::from("TaskName: \\pengj-env\\Agent\nStatus: Running\n"),
                stderr: String::new(),
            }),
            Err(String::from("OpenService FAILED 1060")),
        ]);
        let win_status = query_bootstrap_status(PlatformKind::Windows, None, &win_exec);
        assert!(win_status.user.installed);
        assert!(win_status.user.running);
        assert!(!win_status.system.installed);
        assert!(!win_status.system.running);

        let tmp = TempDir::new().expect("temp dir");
        let sys_dir = tmp.path().join("system");
        fs::create_dir_all(&sys_dir).expect("mkdir");
        fs::write(sys_dir.join(LINUX_SYSTEM_UNIT_NAME), "[Unit]\n").expect("write unit");
        let linux_exec = FakeCommandExecutor::with_responses(vec![
            Err(String::from("inactive")),
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::from("active\n"),
                stderr: String::new(),
            }),
        ]);
        let linux_status =
            query_bootstrap_status(PlatformKind::Linux, Some(tmp.path()), &linux_exec);
        assert!(!linux_status.user.installed);
        assert!(!linux_status.user.running);
        assert!(linux_status.system.installed);
        assert!(linux_status.system.running);
    }

    #[test]
    fn windows_system_install_includes_explicit_config_and_state_dirs() {
        let exec = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\ProgramData\pengj-env\bin\pengj-env.exe"),
            mode: BootstrapMode::System,
            dry_run: true,
            root_override: None,
            config_dir: Some(PathBuf::from(r"C:\ProgramData\pengj-env")),
            state_dir: Some(PathBuf::from(r"C:\ProgramData\pengj-env\state")),
            target_user: None,
        };
        let report = execute_install(PlatformKind::Windows, &opts, &exec).unwrap();
        let bin_arg = report.commands[0]
            .args
            .iter()
            .find(|a| a.contains("service"))
            .unwrap();
        assert!(bin_arg.contains("--config"));
        assert!(bin_arg.contains("--state-dir"));
    }

    #[test]
    fn windows_user_install_with_target_user_uses_register_scheduled_task() {
        let exec = FakeCommandExecutor::default();
        let opts = BootstrapOptions {
            binary_path: PathBuf::from(r"C:\ProgramData\pengj-env\bin\pengj-env.exe"),
            mode: BootstrapMode::User,
            dry_run: true,
            root_override: None,
            config_dir: None,
            state_dir: None,
            target_user: Some(String::from("Development")),
        };

        let report = execute_install(PlatformKind::Windows, &opts, &exec)
            .expect("windows user install with target_user should succeed");
        assert!(report.dry_run);
        assert!(exec.recorded_commands().is_empty());
        assert_eq!(report.commands.len(), 1);
        assert_eq!(report.commands[0].program, "powershell.exe");
        assert_eq!(
            &report.commands[0].args[..3],
            &["-NoProfile", "-NonInteractive", "-Command"]
        );

        let script = &report.commands[0].args[3];
        assert!(script.contains("Register-ScheduledTask"));
        assert!(script.contains(r"-TaskPath '\pengj-env\' -TaskName 'Agent'"));
        assert!(script.contains(r#"-Execute 'conhost.exe' -Argument '--headless "C:\ProgramData\pengj-env\bin\pengj-env.exe" agent'"#));
        assert!(script.contains(r#"-AtLogOn -User "Development""#));
        assert!(script.contains(r#"-UserId "Development" -LogonType Interactive -RunLevel Limited"#));
        assert!(script.contains("-AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1)"));
    }
}
