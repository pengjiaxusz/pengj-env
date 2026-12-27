use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpStream};
#[cfg(target_os = "windows")]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::LoadedConfig;
pub use crate::health_probe::{HealthChecker, HealthProbeOutcome, HostHealthChecker};
use crate::log_rotator::{RotatingLogWriter, enforce_detached_log_cap, open_detached_log_file};
use crate::process_match::is_host_process_running;
use crate::{
    CoreError, HealthCheckConfig, ManagedTask, ReadinessProbe, RuntimeScope, TaskFingerprint,
    TaskKind,
};

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitOutcome {
    pub code: Option<i32>,
    pub success: bool,
}

pub trait ManagedChild: Send {
    fn pid(&self) -> u32;
    fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError>;
    fn terminate(&mut self) -> Result<(), CoreError>;
    fn detach(&mut self) {}
}

pub trait ProcessSpawner: Send + Sync {
    fn spawn(&self, task: &ManagedTask) -> Result<Box<dyn ManagedChild>, CoreError>;
}

pub trait ProcessProbe: Send + Sync {
    fn is_running(&self, task: &ManagedTask) -> bool;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProcessProbe;

impl ProcessProbe for NoopProcessProbe {
    fn is_running(&self, _task: &ManagedTask) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct HostProcessProbe;

impl ProcessProbe for HostProcessProbe {
    fn is_running(&self, task: &ManagedTask) -> bool {
        is_host_process_running(task)
    }
}

pub trait ReadinessChecker: Send + Sync {
    fn check(&self, probe: &ReadinessProbe) -> bool;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TcpReadinessChecker;

impl ReadinessChecker for TcpReadinessChecker {
    fn check(&self, probe: &ReadinessProbe) -> bool {
        match probe {
            ReadinessProbe::Tcp { addr, timeout_ms } => {
                let Ok(sock_addr) = addr.parse::<SocketAddr>() else {
                    return false;
                };
                TcpStream::connect_timeout(&sock_addr, Duration::from_millis(*timeout_ms)).is_ok()
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_id: u64,
}

pub trait ProcessIdentityProbe: Send + Sync {
    fn inspect(&self, pid: u32) -> Option<ProcessIdentity>;

    fn terminate_tree(&self, pid: u32) -> Result<(), CoreError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct HostProcessIdentityProbe;

impl ProcessIdentityProbe for HostProcessIdentityProbe {
    fn inspect(&self, pid: u32) -> Option<ProcessIdentity> {
        inspect_host_process(pid)
    }

    fn terminate_tree(&self, pid: u32) -> Result<(), CoreError> {
        terminate_host_process_tree(pid)
    }
}

#[cfg(target_os = "linux")]
fn inspect_host_process(pid: u32) -> Option<ProcessIdentity> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    let start_ticks = fields.nth(18)?.parse::<u64>().ok()?;
    Some(ProcessIdentity {
        pid,
        start_id: start_ticks,
    })
}

#[cfg(target_os = "windows")]
fn inspect_host_process(pid: u32) -> Option<ProcessIdentity> {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    // SAFETY: 仅通过 Win32 只读查询句柄读取进程退出码与创建时间，并在返回前无条件 CloseHandle。
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut exit_code: u32 = 0;
        let exit_ok = GetExitCodeProcess(handle, &mut exit_code) != 0;
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let times_ok =
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) != 0;
        let _ = CloseHandle(handle);

        if !exit_ok || exit_code != STILL_ACTIVE || !times_ok {
            return None;
        }
        let start_id = (u64::from(creation.high) << 32) | u64::from(creation.low);
        Some(ProcessIdentity { pid, start_id })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn inspect_host_process(_pid: u32) -> Option<ProcessIdentity> {
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_stat_pgrp(stat: &str) -> Option<u32> {
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    let _ppid = fields.next()?;
    fields.next()?.parse::<u32>().ok()
}

#[cfg(target_os = "windows")]
pub(crate) fn terminate_host_process_tree(pid: u32) -> Result<(), CoreError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = Command::new("taskkill.exe")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    Ok(())
}

#[cfg(unix)]
pub(crate) fn terminate_host_process_tree(pid: u32) -> Result<(), CoreError> {
    const SIGKILL: i32 = 9;
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
        fn getpgrp() -> i32;
    }
    let Ok(raw_pid) = i32::try_from(pid) else {
        return Ok(());
    };
    if raw_pid <= 1 {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    let kill_group = fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| parse_linux_proc_stat_pgrp(&stat))
        .is_some_and(|pgrp| {
            // SAFETY: `getpgrp` 无参数且无内存安全前提条件。
            let self_pgrp = unsafe { getpgrp() };
            pgrp == pid && i32::try_from(pgrp).ok() != Some(self_pgrp)
        });
    #[cfg(not(target_os = "linux"))]
    let kill_group = {
        // SAFETY: `getpgrp` 无参数且无内存安全前提条件。
        let self_pgrp = unsafe { getpgrp() };
        raw_pid != self_pgrp
    };
    // SAFETY: 已校验 `raw_pid > 1` 且与当前进程组隔离，安全向目标进程组与目标进程发送 SIGKILL。
    unsafe {
        if kill_group {
            let _ = kill(-raw_pid, SIGKILL);
        }
        let _ = kill(raw_pid, SIGKILL);
    }
    Ok(())
}

#[cfg(not(any(target_os = "windows", unix)))]
pub(crate) fn terminate_host_process_tree(_pid: u32) -> Result<(), CoreError> {
    Ok(())
}

struct AdoptedChild {
    identity: ProcessIdentity,
    probe: Arc<dyn ProcessIdentityProbe>,
}

impl ManagedChild for AdoptedChild {
    fn pid(&self) -> u32 {
        self.identity.pid
    }

    fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError> {
        match self.probe.inspect(self.identity.pid) {
            Some(current) if current.start_id == self.identity.start_id => Ok(None),
            _ => Ok(Some(ExitOutcome {
                code: None,
                success: false,
            })),
        }
    }

    fn terminate(&mut self) -> Result<(), CoreError> {
        if let Some(current) = self.probe.inspect(self.identity.pid)
            && current.start_id == self.identity.start_id
        {
            self.probe.terminate_tree(self.identity.pid)?;
        }
        Ok(())
    }
}

const DAEMON_STATE_SCHEMA_VERSION: u32 = 1;
const DAEMON_FINGERPRINT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedDaemonEntry {
    pub pid: u32,
    pub start_id: u64,
    pub exec_fingerprint: TaskFingerprint,
    pub started_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedDaemonState {
    pub schema_version: u32,
    pub fingerprint_version: u32,
    pub scope: RuntimeScope,
    pub entries: BTreeMap<String, PersistedDaemonEntry>,
}

pub struct SystemChild {
    child: Child,
}

impl ManagedChild for SystemChild {
    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError> {
        match self.child.try_wait()? {
            Some(status) => Ok(Some(ExitOutcome {
                code: status.code(),
                success: status.success(),
            })),
            None => Ok(None),
        }
    }

    fn terminate(&mut self) -> Result<(), CoreError> {
        let pid = self.child.id();
        if self.child.try_wait()?.is_none() {
            let _ = terminate_host_process_tree(pid);
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        Ok(())
    }
}

#[derive(Debug, Default, Clone)]
pub struct SystemProcessSpawner {
    log_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
}

impl SystemProcessSpawner {
    pub fn with_log_dir(log_dir: PathBuf) -> Self {
        Self {
            log_dir: Some(log_dir),
            state_dir: None,
        }
    }

    pub fn with_log_and_state_dir(log_dir: PathBuf, state_dir: PathBuf) -> Self {
        Self {
            log_dir: Some(log_dir),
            state_dir: Some(state_dir),
        }
    }
}

impl ProcessSpawner for SystemProcessSpawner {
    fn spawn(&self, task: &ManagedTask) -> Result<Box<dyn ManagedChild>, CoreError> {
        if let Some(account) = task.run_as.as_deref() {
            return spawn_as_user(
                task,
                account,
                self.state_dir.as_deref(),
                self.log_dir.as_deref(),
            );
        }

        let mut cmd = Command::new(&task.command);
        cmd.args(&task.args).stdin(Stdio::null());

        if let Some(dir) = &task.workdir {
            cmd.current_dir(dir);
        }
        for (k, v) in &task.env {
            cmd.env(k, v);
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            if task.kind != TaskKind::GuiApp {
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        if task.kind == TaskKind::Daemon {
            if let Some(log_dir) = &self.log_dir {
                let log_path = log_dir.join(format!("{}.log", task.name));
                let stdout_file = open_detached_log_file(&log_path, &task.log_config)?;
                let stderr_file = stdout_file.try_clone()?;
                cmd.stdout(Stdio::from(stdout_file))
                    .stderr(Stdio::from(stderr_file));
            } else {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }

            let child = cmd
                .spawn()
                .map_err(|e| CoreError::Process(format!("failed to spawn `{}`: {e}", task.name)))?;
            return Ok(Box::new(SystemChild { child }));
        }

        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| CoreError::Process(format!("failed to spawn `{}`: {e}", task.name)))?;

        if let Some(log_dir) = &self.log_dir {
            let log_path = log_dir.join(format!("{}.log", task.name));
            let writer = RotatingLogWriter::open(log_path, task.log_config.clone())?;
            let shared_writer = Arc::new(Mutex::new(writer));

            if let Some(stdout) = child.stdout.take() {
                spawn_log_pump(stdout, Arc::clone(&shared_writer), "stdout", &task.name);
            }
            if let Some(stderr) = child.stderr.take() {
                spawn_log_pump(stderr, shared_writer, "stderr", &task.name);
            }
        }

        Ok(Box::new(SystemChild { child }))
    }
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WinUserCleanupAction {
    Noop,
    CloseHandlesOnly,
    UnloadProfileAndCloseHandles,
}

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Default)]
struct WinUserHandleState {
    cleaned: bool,
    detached: bool,
}

#[cfg(any(target_os = "windows", test))]
impl WinUserHandleState {
    fn mark_detached(&mut self) -> WinUserCleanupAction {
        self.detached = true;
        if self.cleaned {
            return WinUserCleanupAction::Noop;
        }
        self.cleaned = true;
        WinUserCleanupAction::CloseHandlesOnly
    }

    fn mark_exited_or_terminated(&mut self) -> WinUserCleanupAction {
        if self.cleaned {
            return WinUserCleanupAction::Noop;
        }
        self.cleaned = true;
        if self.detached {
            WinUserCleanupAction::CloseHandlesOnly
        } else {
            WinUserCleanupAction::UnloadProfileAndCloseHandles
        }
    }

    fn on_drop(&mut self) -> WinUserCleanupAction {
        if self.cleaned {
            return WinUserCleanupAction::Noop;
        }
        self.cleaned = true;
        if self.detached {
            WinUserCleanupAction::CloseHandlesOnly
        } else {
            WinUserCleanupAction::UnloadProfileAndCloseHandles
        }
    }
}

#[cfg(target_os = "windows")]
fn spawn_as_user(
    task: &ManagedTask,
    account: &str,
    state_dir: Option<&Path>,
    log_dir: Option<&Path>,
) -> Result<Box<dyn ManagedChild>, CoreError> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::ptr;

    use crate::credentials::{
        build_windows_command_line, load_credential, merge_env_block_utf16, parse_windows_account,
        to_wide_null,
    };

    const LOGON32_LOGON_INTERACTIVE: u32 = 2;
    const LOGON32_LOGON_BATCH: u32 = 4;
    const LOGON32_PROVIDER_DEFAULT: u32 = 0;
    const ERROR_LOGON_TYPE_NOT_GRANTED: i32 = 1385;
    const PI_NOUI: u32 = 0x0000_0001;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct ProfileInfoW {
        dw_size: u32,
        dw_flags: u32,
        lp_user_name: *mut u16,
        lp_profile_path: *mut u16,
        lp_default_path: *mut u16,
        lp_server_name: *mut u16,
        lp_policy_path: *mut u16,
        h_profile: *mut c_void,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn LogonUserW(
            lpsz_username: *const u16,
            lpsz_domain: *const u16,
            lpsz_password: *const u16,
            dw_logon_type: u32,
            dw_logon_provider: u32,
            ph_token: *mut *mut c_void,
        ) -> i32;

        fn CreateProcessAsUserW(
            h_token: *mut c_void,
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *mut c_void,
            lp_thread_attributes: *mut c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *mut c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
    }

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn LoadUserProfileW(h_token: *mut c_void, lp_profile_info: *mut ProfileInfoW) -> i32;
        fn UnloadUserProfile(h_token: *mut c_void, h_profile: *mut c_void) -> i32;
        fn CreateEnvironmentBlock(
            lp_environment: *mut *mut c_void,
            h_token: *mut c_void,
            b_inherit: i32,
        ) -> i32;
        fn DestroyEnvironmentBlock(lp_environment: *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
        fn SetHandleInformation(h_object: *mut c_void, dw_mask: u32, dw_flags: u32) -> i32;
        fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    }

    struct WinUserChild {
        pid: u32,
        process_handle: *mut c_void,
        token_handle: *mut c_void,
        profile_handle: *mut c_void,
        lifecycle: WinUserHandleState,
    }

    // SAFETY: Win32 进程、令牌与配置文件句柄为内核对象句柄，可在线程间安全转移所有权。
    unsafe impl Send for WinUserChild {}

    impl WinUserChild {
        fn apply_cleanup(&mut self, action: WinUserCleanupAction) {
            let unload_profile = match action {
                WinUserCleanupAction::Noop => return,
                WinUserCleanupAction::CloseHandlesOnly => false,
                WinUserCleanupAction::UnloadProfileAndCloseHandles => true,
            };
            // SAFETY: 所有句柄均由本模块创建且由 `WinUserHandleState` 保证仅释放一次；摘离路径跳过 `UnloadUserProfile` 避免破坏仍在运行的子进程环境。
            unsafe {
                if !self.process_handle.is_null() {
                    let _ = CloseHandle(self.process_handle);
                    self.process_handle = ptr::null_mut();
                }
                if unload_profile && !self.profile_handle.is_null() && !self.token_handle.is_null()
                {
                    let _ = UnloadUserProfile(self.token_handle, self.profile_handle);
                }
                self.profile_handle = ptr::null_mut();
                if !self.token_handle.is_null() {
                    let _ = CloseHandle(self.token_handle);
                    self.token_handle = ptr::null_mut();
                }
            }
        }
    }

    impl Drop for WinUserChild {
        fn drop(&mut self) {
            let action = self.lifecycle.on_drop();
            self.apply_cleanup(action);
        }
    }

    impl ManagedChild for WinUserChild {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError> {
            if self.process_handle.is_null() {
                return Ok(Some(ExitOutcome {
                    code: None,
                    success: false,
                }));
            }
            let mut exit_code: u32 = 0;
            // SAFETY: `self.process_handle` 为有效进程句柄。
            let ok = unsafe { GetExitCodeProcess(self.process_handle, &mut exit_code) };
            if ok == 0 {
                let action = self.lifecycle.mark_exited_or_terminated();
                self.apply_cleanup(action);
                return Ok(Some(ExitOutcome {
                    code: None,
                    success: false,
                }));
            }
            if exit_code == STILL_ACTIVE {
                return Ok(None);
            }
            let action = self.lifecycle.mark_exited_or_terminated();
            self.apply_cleanup(action);
            Ok(Some(ExitOutcome {
                code: i32::try_from(exit_code).ok(),
                success: exit_code == 0,
            }))
        }

        fn terminate(&mut self) -> Result<(), CoreError> {
            let _ = terminate_host_process_tree(self.pid);
            if !self.process_handle.is_null() {
                // SAFETY: `self.process_handle` 为有效进程句柄，有限等待后立即回收。
                unsafe {
                    let _ = WaitForSingleObject(self.process_handle, 5_000);
                }
            }
            let action = self.lifecycle.mark_exited_or_terminated();
            self.apply_cleanup(action);
            Ok(())
        }

        fn detach(&mut self) {
            let action = self.lifecycle.mark_detached();
            self.apply_cleanup(action);
        }
    }

    let (domain, username) = parse_windows_account(account)?;
    let password = match task.run_as_password.as_deref() {
        Some(pw) if !pw.is_empty() => pw.to_string(),
        _ => load_credential(state_dir, account)?,
    };

    let user_w = to_wide_null(&username);
    let domain_w = to_wide_null(&domain);
    let pass_w = to_wide_null(&password);

    let mut token: *mut c_void = ptr::null_mut();
    // SAFETY: 传入有效 NUL 结尾宽字符串与输出句柄指针。
    let mut logged_on = unsafe {
        LogonUserW(
            user_w.as_ptr(),
            domain_w.as_ptr(),
            pass_w.as_ptr(),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    if logged_on == 0
        && std::io::Error::last_os_error().raw_os_error() == Some(ERROR_LOGON_TYPE_NOT_GRANTED)
    {
        // SAFETY: 若交互式登录策略受限则回退至批处理登录类型。
        logged_on = unsafe {
            LogonUserW(
                user_w.as_ptr(),
                domain_w.as_ptr(),
                pass_w.as_ptr(),
                LOGON32_LOGON_BATCH,
                LOGON32_PROVIDER_DEFAULT,
                &mut token,
            )
        };
    }
    if logged_on == 0 || token.is_null() {
        return Err(CoreError::Process(format!(
            "LogonUserW failed for `{account}`: {}",
            std::io::Error::last_os_error()
        )));
    }

    let mut user_mut_w = user_w.clone();
    let mut profile_info = ProfileInfoW {
        dw_size: u32::try_from(std::mem::size_of::<ProfileInfoW>()).unwrap_or(0),
        dw_flags: PI_NOUI,
        lp_user_name: user_mut_w.as_mut_ptr(),
        lp_profile_path: ptr::null_mut(),
        lp_default_path: ptr::null_mut(),
        lp_server_name: ptr::null_mut(),
        lp_policy_path: ptr::null_mut(),
        h_profile: ptr::null_mut(),
    };
    // SAFETY: `token` 为有效用户令牌，`profile_info.dw_size` 已正确初始化。
    let profile_loaded = unsafe { LoadUserProfileW(token, &mut profile_info) } != 0;
    let profile_handle = if profile_loaded {
        profile_info.h_profile
    } else {
        ptr::null_mut()
    };

    let mut raw_env_ptr: *mut c_void = ptr::null_mut();
    let env_block = {
        // SAFETY: `CreateEnvironmentBlock` 返回双 NUL 结尾 UTF-16 块，使用完毕立即销毁。
        let ok = unsafe { CreateEnvironmentBlock(&mut raw_env_ptr, token, 0) } != 0;
        if ok && !raw_env_ptr.is_null() {
            let base_slice = unsafe {
                let ptr_u16 = raw_env_ptr.cast::<u16>();
                let mut len = 0usize;
                while !(*ptr_u16.add(len) == 0 && *ptr_u16.add(len + 1) == 0) {
                    len += 1;
                }
                std::slice::from_raw_parts(ptr_u16, len + 2)
            };
            let merged = merge_env_block_utf16(base_slice, &task.env);
            unsafe {
                let _ = DestroyEnvironmentBlock(raw_env_ptr);
            }
            Some(merged)
        } else {
            None
        }
    };

    let log_file = if let Some(dir) = log_dir {
        let log_path = dir.join(format!("{}.log", task.name));
        let file = open_detached_log_file(&log_path, &task.log_config)?;
        // SAFETY: 将标准输出/错误日志文件句柄标记为可继承。
        unsafe {
            let _ = SetHandleInformation(
                file.as_raw_handle().cast::<c_void>(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            );
        }
        Some(file)
    } else {
        None
    };

    let mut si = StartupInfoW {
        cb: u32::try_from(std::mem::size_of::<StartupInfoW>()).unwrap_or(0),
        lp_reserved: ptr::null_mut(),
        lp_desktop: ptr::null_mut(),
        lp_title: ptr::null_mut(),
        dw_x: 0,
        dw_y: 0,
        dw_x_size: 0,
        dw_y_size: 0,
        dw_x_count_chars: 0,
        dw_y_count_chars: 0,
        dw_fill_attribute: 0,
        dw_flags: 0,
        w_show_window: 0,
        cb_reserved2: 0,
        lp_reserved2: ptr::null_mut(),
        h_std_input: ptr::null_mut(),
        h_std_output: ptr::null_mut(),
        h_std_error: ptr::null_mut(),
    };
    let mut inherit_handles = 0i32;
    if let Some(file) = &log_file {
        let raw = file.as_raw_handle().cast::<c_void>();
        si.dw_flags = STARTF_USESTDHANDLES;
        si.h_std_output = raw;
        si.h_std_error = raw;
        inherit_handles = 1;
    }

    let mut cmd_w = to_wide_null(&build_windows_command_line(&task.command, &task.args));
    let workdir_w = task
        .workdir
        .as_ref()
        .map(|d| to_wide_null(&d.to_string_lossy()));
    let mut env_buf = env_block;
    let mut creation_flags = 0u32;
    if env_buf.is_some() {
        creation_flags |= CREATE_UNICODE_ENVIRONMENT;
    }
    if task.kind != TaskKind::GuiApp {
        creation_flags |= CREATE_NO_WINDOW;
    }

    let mut pi = ProcessInformation {
        h_process: ptr::null_mut(),
        h_thread: ptr::null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };

    // SAFETY: 所有指针均指向当前作用域内有效且 NUL 结尾的缓冲区。
    let created = unsafe {
        CreateProcessAsUserW(
            token,
            ptr::null(),
            cmd_w.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            inherit_handles,
            creation_flags,
            env_buf
                .as_mut()
                .map_or(ptr::null_mut(), |b| b.as_mut_ptr().cast::<c_void>()),
            workdir_w.as_ref().map_or(ptr::null(), Vec::as_ptr),
            &si,
            &mut pi,
        )
    };

    if created == 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: 创建失败时回收已打开的 profile 与 token 句柄。
        unsafe {
            if !profile_handle.is_null() {
                let _ = UnloadUserProfile(token, profile_handle);
            }
            let _ = CloseHandle(token);
        }
        return Err(CoreError::Process(format!(
            "CreateProcessAsUserW failed for `{}` (run_as=`{account}`): {err}",
            task.name
        )));
    }

    // SAFETY: 主线程句柄无需持有，立即关闭；进程、令牌与配置文件句柄移交给 `WinUserChild`。
    unsafe {
        if !pi.h_thread.is_null() {
            let _ = CloseHandle(pi.h_thread);
        }
    }

    Ok(Box::new(WinUserChild {
        pid: pi.dw_process_id,
        process_handle: pi.h_process,
        token_handle: token,
        profile_handle,
        lifecycle: WinUserHandleState::default(),
    }))
}

#[cfg(not(target_os = "windows"))]
fn spawn_as_user(
    task: &ManagedTask,
    account: &str,
    _state_dir: Option<&std::path::Path>,
    _log_dir: Option<&std::path::Path>,
) -> Result<Box<dyn ManagedChild>, CoreError> {
    Err(CoreError::Process(format!(
        "task `{}` specifies run_as=`{account}`, which is currently supported on Windows only",
        task.name
    )))
}

fn spawn_log_pump<R>(
    reader: R,
    writer: Arc<Mutex<RotatingLogWriter>>,
    stream: &'static str,
    task_name: &str,
) where
    R: Read + Send + 'static,
{
    let thread_name = format!("log-{task_name}-{stream}");
    let _ = thread::Builder::new().name(thread_name).spawn(move || {
        let clock = SystemClock;
        let mut buf_reader = BufReader::new(reader);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match buf_reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if let Ok(mut guard) = writer.lock() {
                        let _ = guard.write_line(clock.now_ms(), stream, trimmed);
                    }
                }
                Err(_) => break,
            }
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Pending,
    Running,
    AlreadyRunning,
    Backoff,
    CircuitOpen,
    Succeeded,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    #[default]
    Disabled,
    Starting,
    Healthy,
    Unhealthy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSnapshot {
    pub name: String,
    pub kind: TaskKind,
    pub scope: RuntimeScope,
    pub state: TaskState,
    pub pid: Option<u32>,
    pub consecutive_failures: u32,
    pub restart_count: u32,
    pub next_restart_at_ms: Option<u64>,
    pub fingerprint: TaskFingerprint,
    #[serde(default)]
    pub last_exit_code: Option<i32>,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default)]
    pub health_status: HealthStatus,
    #[serde(default)]
    pub consecutive_health_failures: u32,
    #[serde(default)]
    pub last_failure_reason: Option<String>,
    #[serde(default)]
    pub cooldown_until_ms: Option<u64>,
}

struct ManagedEntry {
    task: ManagedTask,
    fingerprint: TaskFingerprint,
    exec_fingerprint: TaskFingerprint,
    state: TaskState,
    child: Option<Box<dyn ManagedChild>>,
    started_at_ms: Option<u64>,
    consecutive_failures: u32,
    restart_count: u32,
    next_restart_at_ms: Option<u64>,
    last_exit_code: Option<i32>,
    adopted: bool,
    health_status: HealthStatus,
    consecutive_health_failures: u32,
    last_failure_reason: Option<String>,
    cooldown_until_ms: Option<u64>,
    health_started_at_ms: Option<u64>,
    next_health_check_at_ms: Option<u64>,
    in_flight_health: Option<Receiver<HealthProbeOutcome>>,
    half_open_probe: bool,
    delay_ready_at_ms: Option<u64>,
    skip_delay_once: bool,
}

impl ManagedEntry {
    fn new(task: ManagedTask) -> Self {
        let fingerprint = task.fingerprint();
        let exec_fingerprint = task.exec_fingerprint();
        let is_manual = task.manual;
        let health_status = if task.health.is_some() {
            HealthStatus::Starting
        } else {
            HealthStatus::Disabled
        };
        Self {
            task,
            fingerprint,
            exec_fingerprint,
            state: if is_manual {
                TaskState::Stopped
            } else {
                TaskState::Pending
            },
            child: None,
            started_at_ms: None,
            consecutive_failures: 0,
            restart_count: 0,
            next_restart_at_ms: None,
            last_exit_code: None,
            adopted: false,
            health_status,
            consecutive_health_failures: 0,
            last_failure_reason: None,
            cooldown_until_ms: None,
            health_started_at_ms: None,
            next_health_check_at_ms: None,
            in_flight_health: None,
            half_open_probe: false,
            delay_ready_at_ms: None,
            skip_delay_once: false,
        }
    }

    fn snapshot(&self) -> TaskSnapshot {
        TaskSnapshot {
            name: self.task.name.clone(),
            kind: self.task.kind,
            scope: self.task.scope,
            state: self.state,
            pid: self.child.as_ref().map(|c| c.pid()),
            consecutive_failures: self.consecutive_failures,
            restart_count: self.restart_count,
            next_restart_at_ms: self.next_restart_at_ms,
            fingerprint: self.fingerprint.clone(),
            last_exit_code: self.last_exit_code,
            adopted: self.adopted,
            health_status: self.health_status,
            consecutive_health_failures: self.consecutive_health_failures,
            last_failure_reason: self.last_failure_reason.clone(),
            cooldown_until_ms: self.cooldown_until_ms,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
}

const DEFAULT_DETACHED_LOG_CHECK_INTERVAL_MS: u64 = 10_000;

pub struct Supervisor<C, S, P, R> {
    scope: RuntimeScope,
    clock: C,
    spawner: S,
    probe: P,
    readiness: R,
    identity_probe: Arc<dyn ProcessIdentityProbe>,
    health_checker: Arc<dyn HealthChecker>,
    state_file: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    log_check_interval_ms: u64,
    next_log_check_at_ms: u64,
    entries: BTreeMap<String, ManagedEntry>,
    order: Vec<String>,
}

impl<C, S, P, R> Supervisor<C, S, P, R>
where
    C: Clock,
    S: ProcessSpawner,
    P: ProcessProbe,
    R: ReadinessChecker,
{
    pub fn new(scope: RuntimeScope, clock: C, spawner: S, probe: P, readiness: R) -> Self {
        Self {
            scope,
            clock,
            spawner,
            probe,
            readiness,
            identity_probe: Arc::new(HostProcessIdentityProbe),
            health_checker: Arc::new(HostHealthChecker),
            state_file: None,
            log_dir: None,
            log_check_interval_ms: DEFAULT_DETACHED_LOG_CHECK_INTERVAL_MS,
            next_log_check_at_ms: 0,
            entries: BTreeMap::new(),
            order: Vec::new(),
        }
    }

    pub fn with_state_file(mut self, path: PathBuf) -> Self {
        self.state_file = Some(path);
        self
    }

    pub fn with_log_dir(mut self, log_dir: PathBuf) -> Self {
        self.log_dir = Some(log_dir);
        self
    }

    pub fn with_log_check_interval_ms(mut self, interval_ms: u64) -> Self {
        self.log_check_interval_ms = interval_ms.max(1);
        self
    }

    pub fn with_identity_probe(mut self, probe: Arc<dyn ProcessIdentityProbe>) -> Self {
        self.identity_probe = probe;
        self
    }

    pub fn with_health_checker(mut self, checker: Arc<dyn HealthChecker>) -> Self {
        self.health_checker = checker;
        self
    }

    pub fn adopt_persisted_daemons(&mut self) -> Result<Vec<String>, CoreError> {
        let Some(state_path) = &self.state_file else {
            return Ok(Vec::new());
        };
        if !state_path.exists() {
            return Ok(Vec::new());
        }
        let raw = match fs::read_to_string(state_path) {
            Ok(content) => content,
            Err(_) => return Ok(Vec::new()),
        };
        let Ok(persisted) = serde_json::from_str::<PersistedDaemonState>(&raw) else {
            return Ok(Vec::new());
        };
        if persisted.schema_version != DAEMON_STATE_SCHEMA_VERSION
            || persisted.fingerprint_version != DAEMON_FINGERPRINT_VERSION
            || persisted.scope != self.scope
        {
            return Ok(Vec::new());
        }

        let mut adopted = Vec::new();
        for (name, rec) in persisted.entries {
            let Some(current_id) = self.identity_probe.inspect(rec.pid) else {
                continue;
            };
            if current_id.start_id != rec.start_id {
                continue;
            }
            let Some(entry) = self.entries.get_mut(&name) else {
                let _ = self.identity_probe.terminate_tree(rec.pid);
                continue;
            };
            if entry.task.kind != TaskKind::Daemon || entry.child.is_some() {
                continue;
            }
            if entry.exec_fingerprint == rec.exec_fingerprint {
                entry.child = Some(Box::new(AdoptedChild {
                    identity: current_id,
                    probe: Arc::clone(&self.identity_probe),
                }));
                entry.state = TaskState::Running;
                entry.adopted = true;
                entry.started_at_ms = Some(rec.started_at_ms);
                entry.health_started_at_ms = Some(rec.started_at_ms);
                entry.next_health_check_at_ms = None;
                entry.in_flight_health = None;
                entry.half_open_probe = false;
                entry.delay_ready_at_ms = None;
                entry.next_restart_at_ms = None;
                entry.health_status = if entry.task.health.is_some() {
                    HealthStatus::Starting
                } else {
                    HealthStatus::Disabled
                };
                adopted.push(name);
            } else {
                let _ = self.identity_probe.terminate_tree(rec.pid);
            }
        }

        self.persist_daemon_state()?;
        Ok(adopted)
    }

    pub fn reconcile(&mut self, config: &LoadedConfig) -> Result<ReconcileReport, CoreError> {
        let mut report = ReconcileReport::default();
        let scoped_tasks: Vec<&ManagedTask> = config
            .tasks
            .iter()
            .filter(|t| t.scope == self.scope)
            .collect();

        let new_names: Vec<String> = scoped_tasks.iter().map(|t| t.name.clone()).collect();
        let mut state_dirty = false;

        let existing_names: Vec<String> = self.entries.keys().cloned().collect();
        for name in existing_names {
            if !new_names.contains(&name)
                && let Some(mut entry) = self.entries.remove(&name)
            {
                if entry.task.kind == TaskKind::Daemon
                    && let Some(child) = entry.child.as_mut()
                {
                    child.terminate()?;
                    state_dirty = true;
                }
                report.removed.push(name);
            }
        }

        for task in scoped_tasks {
            let new_fp = task.fingerprint();
            let new_exec_fp = task.exec_fingerprint();
            match self.entries.get_mut(&task.name) {
                Some(entry) if entry.fingerprint == new_fp => {
                    report.unchanged.push(task.name.clone());
                }
                Some(entry) if entry.exec_fingerprint == new_exec_fp => {
                    let health_changed = entry.task.health != task.health;
                    let now = self.clock.now_ms();
                    entry.task = task.clone();
                    entry.fingerprint = new_fp;
                    if health_changed {
                        entry.consecutive_health_failures = 0;
                        entry.in_flight_health = None;
                        entry.next_health_check_at_ms = None;
                        if task.health.is_some() {
                            entry.health_status = HealthStatus::Starting;
                            entry.health_started_at_ms = Some(now);
                        } else {
                            entry.health_status = HealthStatus::Disabled;
                            entry.health_started_at_ms = None;
                        }
                    }
                    match task.restart_policy.cooldown_ms.filter(|ms| *ms > 0) {
                        None => {
                            entry.cooldown_until_ms = None;
                            if entry.state == TaskState::CircuitOpen {
                                entry.next_restart_at_ms = None;
                            }
                        }
                        Some(cooldown_ms) => {
                            if entry.state == TaskState::CircuitOpen
                                && entry.cooldown_until_ms.is_none()
                            {
                                let retry_at = now.saturating_add(cooldown_ms);
                                entry.cooldown_until_ms = Some(retry_at);
                                entry.next_restart_at_ms = Some(retry_at);
                            }
                        }
                    }
                    report.updated.push(task.name.clone());
                }
                Some(entry) => {
                    if let Some(child) = entry.child.as_mut() {
                        child.terminate()?;
                        if entry.task.kind == TaskKind::Daemon {
                            state_dirty = true;
                        }
                    }
                    *entry = ManagedEntry::new(task.clone());
                    report.updated.push(task.name.clone());
                }
                None => {
                    self.entries
                        .insert(task.name.clone(), ManagedEntry::new(task.clone()));
                    report.added.push(task.name.clone());
                }
            }
        }

        self.order = new_names;
        if state_dirty {
            self.persist_daemon_state()?;
        }
        Ok(report)
    }

    pub fn tick(&mut self) -> Result<(), CoreError> {
        let now = self.clock.now_ms();
        let mut daemon_state_changed = false;

        let names = self.order.clone();
        for name in &names {
            let external_daemon_stopped = self.entries.get(name).is_some_and(|entry| {
                entry.task.kind == TaskKind::Daemon
                    && entry.state == TaskState::AlreadyRunning
                    && !is_external_daemon_alive(&self.probe, &self.readiness, &entry.task)
            });

            let Some(entry) = self.entries.get_mut(name) else {
                continue;
            };
            if external_daemon_stopped {
                entry.state = TaskState::Pending;
                entry.next_restart_at_ms = None;
                entry.delay_ready_at_ms = None;
                continue;
            }
            if entry.state != TaskState::Running {
                continue;
            }
            let exit = match entry.child.as_mut() {
                Some(child) => child.try_wait()?,
                None => None,
            };
            if let Some(outcome) = exit {
                entry.child = None;
                entry.adopted = false;
                entry.in_flight_health = None;
                entry.next_health_check_at_ms = None;
                entry.health_started_at_ms = None;
                entry.last_exit_code = outcome.code;
                handle_exit(entry, outcome, Some(format_exit_reason(outcome)), now);
                if entry.task.kind == TaskKind::Daemon {
                    daemon_state_changed = true;
                }
                continue;
            }

            apply_stable_window_recovery(entry, now);

            if poll_entry_health(entry, &self.health_checker, now)? {
                daemon_state_changed = true;
            }
        }

        for name in &names {
            let deps_ready = self.dependencies_satisfied(name);
            if !deps_ready {
                continue;
            }

            let Some(entry) = self.entries.get_mut(name) else {
                continue;
            };

            let Some(launch_mode) = evaluate_launch_mode(entry, now) else {
                continue;
            };

            let already_running = match entry.task.kind {
                TaskKind::GuiApp => entry.task.if_not_running && self.probe.is_running(&entry.task),
                TaskKind::Daemon => {
                    entry.task.if_not_running
                        && is_external_daemon_alive(&self.probe, &self.readiness, &entry.task)
                }
                TaskKind::OneshotScript => false,
            };
            if already_running {
                entry.state = TaskState::AlreadyRunning;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.delay_ready_at_ms = None;
                entry.skip_delay_once = false;
                entry.half_open_probe = false;
                continue;
            }

            match self.spawner.spawn(&entry.task) {
                Ok(child) => {
                    if matches!(
                        launch_mode,
                        LaunchMode::BackoffRetry | LaunchMode::HalfOpenProbe
                    ) {
                        entry.restart_count = entry.restart_count.saturating_add(1);
                    }
                    entry.half_open_probe = launch_mode == LaunchMode::HalfOpenProbe;
                    entry.child = Some(child);
                    entry.adopted = false;
                    entry.started_at_ms = Some(now);
                    entry.next_restart_at_ms = None;
                    entry.cooldown_until_ms = None;
                    entry.delay_ready_at_ms = None;
                    entry.skip_delay_once = false;
                    entry.in_flight_health = None;
                    entry.next_health_check_at_ms = None;
                    entry.consecutive_health_failures = 0;
                    if entry.task.health.is_some() {
                        entry.health_status = HealthStatus::Starting;
                        entry.health_started_at_ms = Some(now);
                    } else {
                        entry.health_status = HealthStatus::Disabled;
                        entry.health_started_at_ms = None;
                    }
                    entry.state = TaskState::Running;
                    if entry.task.kind == TaskKind::Daemon {
                        daemon_state_changed = true;
                    }
                }
                Err(err) => {
                    entry.delay_ready_at_ms = None;
                    entry.skip_delay_once = false;
                    entry.half_open_probe = launch_mode == LaunchMode::HalfOpenProbe;
                    let outcome = ExitOutcome {
                        code: None,
                        success: false,
                    };
                    handle_exit(entry, outcome, Some(err.to_string()), now);
                }
            }
        }

        if daemon_state_changed {
            self.persist_daemon_state()?;
        }

        self.check_detached_daemon_logs(now);

        Ok(())
    }

    fn check_detached_daemon_logs(&mut self, now_ms: u64) {
        let Some(log_dir) = &self.log_dir else {
            return;
        };
        if now_ms < self.next_log_check_at_ms {
            return;
        }
        self.next_log_check_at_ms = now_ms.saturating_add(self.log_check_interval_ms.max(1));
        for entry in self.entries.values() {
            if entry.task.kind == TaskKind::Daemon
                && matches!(entry.state, TaskState::Running | TaskState::AlreadyRunning)
            {
                let log_path = log_dir.join(format!("{}.log", entry.task.name));
                let _ = enforce_detached_log_cap(&log_path, &entry.task.log_config);
            }
        }
    }

    pub fn restart_task(&mut self, name: &str) -> Result<(), CoreError> {
        let is_daemon = {
            let Some(entry) = self.entries.get_mut(name) else {
                return Err(CoreError::TaskNotFound(name.to_string()));
            };
            if let Some(child) = entry.child.as_mut() {
                child.terminate()?;
            }
            entry.child = None;
            entry.adopted = false;
            entry.consecutive_failures = 0;
            entry.consecutive_health_failures = 0;
            entry.next_restart_at_ms = None;
            entry.cooldown_until_ms = None;
            entry.last_failure_reason = None;
            entry.in_flight_health = None;
            entry.next_health_check_at_ms = None;
            entry.health_started_at_ms = None;
            entry.half_open_probe = false;
            entry.delay_ready_at_ms = None;
            entry.skip_delay_once = true;
            entry.health_status = if entry.task.health.is_some() {
                HealthStatus::Starting
            } else {
                HealthStatus::Disabled
            };
            entry.state = TaskState::Pending;
            entry.task.kind == TaskKind::Daemon
        };
        if is_daemon {
            self.persist_daemon_state()?;
        }
        Ok(())
    }

    pub fn stop_task(&mut self, name: &str) -> Result<(), CoreError> {
        let is_daemon = {
            let Some(entry) = self.entries.get_mut(name) else {
                return Err(CoreError::TaskNotFound(name.to_string()));
            };
            if let Some(child) = entry.child.as_mut() {
                child.terminate()?;
            }
            entry.child = None;
            entry.adopted = false;
            entry.next_restart_at_ms = None;
            entry.cooldown_until_ms = None;
            entry.in_flight_health = None;
            entry.next_health_check_at_ms = None;
            entry.health_started_at_ms = None;
            entry.half_open_probe = false;
            entry.delay_ready_at_ms = None;
            entry.skip_delay_once = false;
            entry.state = TaskState::Stopped;
            entry.task.kind == TaskKind::Daemon
        };
        if is_daemon {
            self.persist_daemon_state()?;
        }
        Ok(())
    }

    pub fn shutdown_daemons(&mut self) -> Result<(), CoreError> {
        for entry in self.entries.values_mut() {
            if entry.task.kind == TaskKind::Daemon
                && let Some(child) = entry.child.as_mut()
            {
                child.terminate()?;
                entry.child = None;
                entry.adopted = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.in_flight_health = None;
                entry.next_health_check_at_ms = None;
                entry.health_started_at_ms = None;
                entry.half_open_probe = false;
                entry.delay_ready_at_ms = None;
                entry.skip_delay_once = false;
                entry.state = TaskState::Stopped;
            }
        }
        if let Some(state_path) = &self.state_file
            && state_path.exists()
        {
            let _ = fs::remove_file(state_path);
        }
        Ok(())
    }

    pub fn detach_daemons(&mut self) -> Result<(), CoreError> {
        self.persist_daemon_state()?;
        for entry in self.entries.values_mut() {
            if entry.task.kind == TaskKind::Daemon
                && let Some(mut child) = entry.child.take()
            {
                child.detach();
            }
        }
        Ok(())
    }

    fn persist_daemon_state(&self) -> Result<(), CoreError> {
        let Some(state_path) = &self.state_file else {
            return Ok(());
        };
        let mut entries = BTreeMap::new();
        for (name, entry) in &self.entries {
            if entry.task.kind == TaskKind::Daemon
                && entry.state == TaskState::Running
                && let Some(child) = &entry.child
            {
                let pid = child.pid();
                if let Some(identity) = self.identity_probe.inspect(pid) {
                    entries.insert(
                        name.clone(),
                        PersistedDaemonEntry {
                            pid: identity.pid,
                            start_id: identity.start_id,
                            exec_fingerprint: entry.exec_fingerprint.clone(),
                            started_at_ms: entry.started_at_ms.unwrap_or(0),
                        },
                    );
                }
            }
        }
        let payload = PersistedDaemonState {
            schema_version: DAEMON_STATE_SCHEMA_VERSION,
            fingerprint_version: DAEMON_FINGERPRINT_VERSION,
            scope: self.scope,
            entries,
        };
        if let Some(parent) = state_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = state_path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(&payload)?;
        fs::write(&tmp_path, serialized)?;
        fs::rename(&tmp_path, state_path)?;
        Ok(())
    }

    pub fn snapshots(&self) -> Vec<TaskSnapshot> {
        self.order
            .iter()
            .filter_map(|name| self.entries.get(name).map(ManagedEntry::snapshot))
            .collect()
    }

    fn dependencies_satisfied(&self, name: &str) -> bool {
        let Some(entry) = self.entries.get(name) else {
            return false;
        };
        for dep_name in &entry.task.after {
            let Some(dep) = self.entries.get(dep_name) else {
                continue;
            };
            let ready = match dep.task.kind {
                TaskKind::OneshotScript => dep.state == TaskState::Succeeded,
                TaskKind::GuiApp => {
                    matches!(dep.state, TaskState::Running | TaskState::AlreadyRunning)
                }
                TaskKind::Daemon => {
                    if !matches!(dep.state, TaskState::Running | TaskState::AlreadyRunning) {
                        false
                    } else if let Some(probe) = &dep.task.readiness {
                        self.readiness.check(probe)
                    } else {
                        true
                    }
                }
            };
            if !ready {
                return false;
            }
        }
        true
    }
}

fn is_external_daemon_alive<P: ProcessProbe, R: ReadinessChecker>(
    probe: &P,
    readiness: &R,
    task: &ManagedTask,
) -> bool {
    if let Some(check) = &task.readiness {
        return readiness.check(check);
    }
    probe.is_running(task)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchMode {
    Initial,
    BackoffRetry,
    HalfOpenProbe,
}

fn evaluate_launch_mode(entry: &mut ManagedEntry, now_ms: u64) -> Option<LaunchMode> {
    match entry.state {
        TaskState::Pending => {
            if !entry.skip_delay_once && entry.task.delay_ms > 0 {
                let ready_at = *entry
                    .delay_ready_at_ms
                    .get_or_insert_with(|| now_ms.saturating_add(entry.task.delay_ms));
                if now_ms < ready_at {
                    return None;
                }
            }
            Some(LaunchMode::Initial)
        }
        TaskState::Backoff => entry
            .next_restart_at_ms
            .is_some_and(|deadline| now_ms >= deadline)
            .then_some(LaunchMode::BackoffRetry),
        TaskState::CircuitOpen => entry
            .cooldown_until_ms
            .is_some_and(|deadline| now_ms >= deadline)
            .then_some(LaunchMode::HalfOpenProbe),
        _ => None,
    }
}

fn apply_stable_window_recovery(entry: &mut ManagedEntry, now_ms: u64) {
    if entry.consecutive_failures == 0 && !entry.half_open_probe {
        return;
    }
    let Some(start) = entry.started_at_ms else {
        return;
    };
    if now_ms.saturating_sub(start) >= entry.task.restart_policy.stable_window_ms {
        entry.consecutive_failures = 0;
        entry.half_open_probe = false;
        entry.cooldown_until_ms = None;
        if entry.health_status != HealthStatus::Unhealthy {
            entry.last_failure_reason = None;
        }
    }
}

fn poll_entry_health(
    entry: &mut ManagedEntry,
    checker: &Arc<dyn HealthChecker>,
    now_ms: u64,
) -> Result<bool, CoreError> {
    let Some(health) = entry.task.health.clone() else {
        entry.health_status = HealthStatus::Disabled;
        entry.in_flight_health = None;
        return Ok(false);
    };

    if let Some(rx) = entry.in_flight_health.as_ref() {
        match rx.try_recv() {
            Ok(outcome) => {
                entry.in_flight_health = None;
                return apply_health_outcome(entry, &health, outcome, now_ms);
            }
            Err(TryRecvError::Empty) => return Ok(false),
            Err(TryRecvError::Disconnected) => {
                entry.in_flight_health = None;
                let outcome = HealthProbeOutcome::Unhealthy {
                    reason: String::from("health check worker disconnected"),
                };
                return apply_health_outcome(entry, &health, outcome, now_ms);
            }
        }
    }

    let baseline = entry
        .health_started_at_ms
        .or(entry.started_at_ms)
        .unwrap_or(now_ms);
    let grace_until = baseline.saturating_add(health.initial_delay_ms);
    if now_ms < grace_until {
        return Ok(false);
    }
    if entry
        .next_health_check_at_ms
        .is_some_and(|due| now_ms < due)
    {
        return Ok(false);
    }

    if checker.prefers_background() {
        let (tx, rx) = mpsc::sync_channel(1);
        let checker_clone = Arc::clone(checker);
        let task_clone = entry.task.clone();
        let health_clone = health.clone();
        let thread_name = format!("health-{}", entry.task.name);
        match thread::Builder::new().name(thread_name).spawn(move || {
            let outcome = checker_clone.check(&task_clone, &health_clone);
            let _ = tx.send(outcome);
        }) {
            Ok(_) => {
                entry.in_flight_health = Some(rx);
                Ok(false)
            }
            Err(err) => {
                let outcome = HealthProbeOutcome::Unhealthy {
                    reason: format!("failed to spawn health check thread: {err}"),
                };
                apply_health_outcome(entry, &health, outcome, now_ms)
            }
        }
    } else {
        let outcome = checker.check(&entry.task, &health);
        apply_health_outcome(entry, &health, outcome, now_ms)
    }
}

fn apply_health_outcome(
    entry: &mut ManagedEntry,
    health: &HealthCheckConfig,
    outcome: HealthProbeOutcome,
    now_ms: u64,
) -> Result<bool, CoreError> {
    entry.next_health_check_at_ms = Some(now_ms.saturating_add(health.interval_ms.max(1)));
    match outcome {
        HealthProbeOutcome::Healthy => {
            entry.health_status = HealthStatus::Healthy;
            entry.consecutive_health_failures = 0;
            entry.consecutive_failures = 0;
            entry.half_open_probe = false;
            entry.cooldown_until_ms = None;
            entry.last_failure_reason = None;
            Ok(false)
        }
        HealthProbeOutcome::Unhealthy { reason } => {
            entry.consecutive_health_failures = entry.consecutive_health_failures.saturating_add(1);
            entry.health_status = HealthStatus::Unhealthy;
            entry.last_failure_reason = Some(reason);

            if entry.consecutive_health_failures >= health.failure_threshold.max(1) {
                if let Some(child) = entry.child.as_mut() {
                    child.terminate()?;
                }
                entry.child = None;
                entry.adopted = false;
                entry.in_flight_health = None;
                entry.next_health_check_at_ms = None;
                entry.health_started_at_ms = None;
                handle_health_failure(entry, now_ms);
                return Ok(entry.task.kind == TaskKind::Daemon);
            }
            Ok(false)
        }
    }
}

fn handle_health_failure(entry: &mut ManagedEntry, now_ms: u64) {
    match entry.task.kind {
        TaskKind::Daemon | TaskKind::GuiApp => {
            if entry.task.restart_policy.auto_restart {
                schedule_backoff(entry, now_ms);
            } else {
                entry.half_open_probe = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.state = TaskState::Failed;
            }
        }
        TaskKind::OneshotScript => {
            if entry.task.retry_on_failure {
                schedule_backoff(entry, now_ms);
            } else {
                entry.half_open_probe = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.state = TaskState::Failed;
            }
        }
    }
}

fn schedule_backoff(entry: &mut ManagedEntry, now_ms: u64) {
    let lived_ms = entry
        .started_at_ms
        .map(|start| now_ms.saturating_sub(start))
        .unwrap_or(0);
    let policy = &entry.task.restart_policy;

    if !entry.half_open_probe && lived_ms >= policy.stable_window_ms {
        entry.consecutive_failures = 0;
    }

    let reached_circuit = if entry.half_open_probe {
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        true
    } else {
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        policy.max_consecutive_failures > 0
            && entry.consecutive_failures >= policy.max_consecutive_failures
    };

    if reached_circuit {
        entry.state = TaskState::CircuitOpen;
        entry.half_open_probe = false;
        if let Some(cooldown_ms) = policy.cooldown_ms.filter(|ms| *ms > 0) {
            let retry_at = now_ms.saturating_add(cooldown_ms);
            entry.cooldown_until_ms = Some(retry_at);
            entry.next_restart_at_ms = Some(retry_at);
        } else {
            entry.cooldown_until_ms = None;
            entry.next_restart_at_ms = None;
        }
        return;
    }

    let shift = entry.consecutive_failures.saturating_sub(1).min(16);
    let backoff = policy
        .initial_backoff_ms
        .saturating_mul(1u64 << shift)
        .min(policy.max_backoff_ms);
    entry.cooldown_until_ms = None;
    entry.next_restart_at_ms = Some(now_ms.saturating_add(backoff));
    entry.state = TaskState::Backoff;
}

fn format_exit_reason(outcome: ExitOutcome) -> String {
    match outcome.code {
        Some(code) => format!("process exited with code {code}"),
        None => String::from("process terminated unexpectedly"),
    }
}

fn handle_exit(
    entry: &mut ManagedEntry,
    outcome: ExitOutcome,
    failure_reason: Option<String>,
    now_ms: u64,
) {
    match entry.task.kind {
        TaskKind::GuiApp => {
            if entry.task.restart_policy.auto_restart {
                entry.last_failure_reason = failure_reason;
                schedule_backoff(entry, now_ms);
            } else {
                entry.half_open_probe = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                if !outcome.success {
                    entry.last_failure_reason = failure_reason;
                }
                entry.state = TaskState::Stopped;
            }
        }
        TaskKind::OneshotScript => {
            if outcome.success {
                entry.consecutive_failures = 0;
                entry.half_open_probe = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.last_failure_reason = None;
                entry.state = TaskState::Succeeded;
            } else {
                entry.last_failure_reason = failure_reason;
                if entry.task.retry_on_failure {
                    schedule_backoff(entry, now_ms);
                } else {
                    entry.half_open_probe = false;
                    entry.next_restart_at_ms = None;
                    entry.cooldown_until_ms = None;
                    entry.state = TaskState::Failed;
                }
            }
        }
        TaskKind::Daemon => {
            entry.last_failure_reason = failure_reason;
            if entry.task.restart_policy.auto_restart {
                schedule_backoff(entry, now_ms);
            } else {
                entry.half_open_probe = false;
                entry.next_restart_at_ms = None;
                entry.cooldown_until_ms = None;
                entry.state = if outcome.success {
                    TaskState::Stopped
                } else {
                    TaskState::Failed
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RuntimeSettings;
    use crate::process_match::parse_tasklist_csv_match;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    struct FakeClock(Arc<AtomicU64>);
    impl FakeClock {
        fn new(start: u64) -> (Self, Arc<AtomicU64>) {
            let shared = Arc::new(AtomicU64::new(start));
            (Self(Arc::clone(&shared)), shared)
        }
    }
    impl Clock for FakeClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    struct FakeChild {
        pid: u32,
        exit_outcome: Option<ExitOutcome>,
        terminated: Arc<AtomicU32>,
        detached: Arc<AtomicU32>,
    }

    impl ManagedChild for FakeChild {
        fn pid(&self) -> u32 {
            self.pid
        }
        fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError> {
            Ok(self.exit_outcome)
        }
        fn terminate(&mut self) -> Result<(), CoreError> {
            self.terminated.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn detach(&mut self) {
            self.detached.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeSpawner {
        next_pid: AtomicU32,
        outcomes: Mutex<BTreeMap<String, Option<ExitOutcome>>>,
        spawn_counts: Arc<Mutex<BTreeMap<String, u32>>>,
        terminated: Arc<AtomicU32>,
        detached: Arc<AtomicU32>,
    }

    impl FakeSpawner {
        fn new() -> Self {
            Self {
                next_pid: AtomicU32::new(100),
                outcomes: Mutex::new(BTreeMap::new()),
                spawn_counts: Arc::new(Mutex::new(BTreeMap::new())),
                terminated: Arc::new(AtomicU32::new(0)),
                detached: Arc::new(AtomicU32::new(0)),
            }
        }

        fn set_exit(&self, task: &str, outcome: Option<ExitOutcome>) {
            self.outcomes
                .lock()
                .expect("lock")
                .insert(task.to_string(), outcome);
        }
    }

    impl ProcessSpawner for FakeSpawner {
        fn spawn(&self, task: &ManagedTask) -> Result<Box<dyn ManagedChild>, CoreError> {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let outcome = self
                .outcomes
                .lock()
                .expect("lock")
                .get(&task.name)
                .copied()
                .flatten();
            *self
                .spawn_counts
                .lock()
                .expect("lock")
                .entry(task.name.clone())
                .or_insert(0) += 1;
            Ok(Box::new(FakeChild {
                pid,
                exit_outcome: outcome,
                terminated: Arc::clone(&self.terminated),
                detached: Arc::clone(&self.detached),
            }))
        }
    }

    struct StaticProbe(bool);
    impl ProcessProbe for StaticProbe {
        fn is_running(&self, _task: &ManagedTask) -> bool {
            self.0
        }
    }

    struct StaticReadiness(bool);
    impl ReadinessChecker for StaticReadiness {
        fn check(&self, _probe: &ReadinessProbe) -> bool {
            self.0
        }
    }

    fn cfg_with(tasks: Vec<ManagedTask>) -> LoadedConfig {
        LoadedConfig {
            runtime: RuntimeSettings::default(),
            active_profiles: BTreeSet::new(),
            tasks,
            env: crate::env_sync::EnvSyncConfig::default(),
            shims: crate::shims::ShimsConfig::default(),
            dotfiles: crate::dotfiles::DotfilesConfig::default(),
            expansion_vars: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn daemon_applies_exponential_backoff_and_opens_circuit() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        spawner.set_exit(
            "example-daemon",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );

        let mut daemon = ManagedTask::new("example-daemon", "daemon", TaskKind::Daemon);
        daemon.restart_policy.max_consecutive_failures = 3;
        daemon.restart_policy.initial_backoff_ms = 1_000;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");

        sup.tick().expect("tick 1");
        sup.tick().expect("tick 2");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Backoff);
        assert_eq!(snap.consecutive_failures, 1);
        assert_eq!(snap.next_restart_at_ms, Some(2_000));

        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("tick 3");
        sup.tick().expect("tick 4");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Backoff);
        assert_eq!(snap.consecutive_failures, 2);
        assert_eq!(snap.next_restart_at_ms, Some(4_000));

        now.store(4_000, Ordering::SeqCst);
        sup.tick().expect("tick 5");
        sup.tick().expect("tick 6");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::CircuitOpen);
        assert_eq!(snap.consecutive_failures, 3);

        sup.restart_task("example-daemon").expect("manual restart");
        assert_eq!(sup.snapshots()[0].state, TaskState::Pending);
        assert_eq!(sup.snapshots()[0].consecutive_failures, 0);
    }

    #[test]
    fn gui_app_skips_when_already_running_and_never_auto_restarts() {
        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);

        let app = ManagedTask::new("example-app", "app", TaskKind::GuiApp);
        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            StaticProbe(true),
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![app])).expect("reconcile");
        sup.tick().expect("tick");

        assert_eq!(sup.snapshots()[0].state, TaskState::AlreadyRunning);
        assert!(spawn_counts.lock().expect("lock").is_empty());
    }

    #[test]
    fn diff_reconcile_preserves_unchanged_and_terminates_only_removed_daemons() {
        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let terminated = Arc::clone(&spawner.terminated);

        let keep_daemon = ManagedTask::new("keep-daemon", "keep", TaskKind::Daemon);
        let drop_daemon = ManagedTask::new("drop-daemon", "drop", TaskKind::Daemon);
        let drop_gui = ManagedTask::new("drop-gui", "gui", TaskKind::GuiApp);

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![keep_daemon.clone(), drop_daemon, drop_gui]))
            .expect("initial reconcile");
        sup.tick().expect("start all");

        let report = sup
            .reconcile(&cfg_with(vec![keep_daemon]))
            .expect("second reconcile");
        assert_eq!(report.unchanged, vec!["keep-daemon"]);
        assert_eq!(report.removed.len(), 2);
        assert_eq!(terminated.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn daemon_with_zero_max_failures_never_opens_circuit() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        spawner.set_exit(
            "dagu-all",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );

        let mut daemon = ManagedTask::new("dagu-all", "dagu", TaskKind::Daemon);
        daemon.restart_policy.max_consecutive_failures = 0;
        daemon.restart_policy.initial_backoff_ms = 1_000;
        daemon.restart_policy.max_backoff_ms = 4_000;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");

        let mut cursor = 1_000u64;
        for attempt in 1..=6 {
            now.store(cursor, Ordering::SeqCst);
            sup.tick().expect("launch");
            sup.tick().expect("observe exit");
            let snap = &sup.snapshots()[0];
            assert_eq!(snap.state, TaskState::Backoff);
            assert_eq!(snap.consecutive_failures, attempt);
            let next_at = snap.next_restart_at_ms.expect("next restart deadline");
            assert!(next_at - cursor <= 4_000);
            cursor = next_at;
        }
    }

    #[test]
    fn oneshot_with_retry_on_failure_retries_until_succeeded_and_unblocks_daemon() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        spawner.set_exit(
            "ensure-dagu",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );

        let mut ensure = ManagedTask::new("ensure-dagu", "pwsh", TaskKind::OneshotScript);
        ensure.retry_on_failure = true;
        ensure.restart_policy.initial_backoff_ms = 1_000;
        ensure.restart_policy.max_consecutive_failures = 0;

        let mut daemon = ManagedTask::new("dagu-all", "dagu", TaskKind::Daemon);
        daemon.after = vec![String::from("ensure-dagu")];

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![ensure, daemon]))
            .expect("reconcile");

        sup.tick().expect("tick 1");
        sup.tick().expect("tick 2");
        assert_eq!(sup.snapshots()[0].state, TaskState::Backoff);
        assert_eq!(sup.snapshots()[1].state, TaskState::Pending);

        sup.spawner.set_exit(
            "ensure-dagu",
            Some(ExitOutcome {
                code: Some(0),
                success: true,
            }),
        );
        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("tick 3");
        sup.tick().expect("tick 4");
        assert_eq!(sup.snapshots()[0].state, TaskState::Succeeded);
        assert_eq!(sup.snapshots()[1].state, TaskState::Running);
    }

    #[test]
    fn daemon_with_readiness_probe_ignores_unrelated_process_name_collision() {
        use std::sync::atomic::AtomicBool;

        struct AlwaysTrueProbe;
        impl ProcessProbe for AlwaysTrueProbe {
            fn is_running(&self, _task: &ManagedTask) -> bool {
                true
            }
        }

        struct DynamicReadiness(Arc<AtomicBool>);
        impl ReadinessChecker for DynamicReadiness {
            fn check(&self, _probe: &ReadinessProbe) -> bool {
                self.0.load(Ordering::SeqCst)
            }
        }

        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        let port_ready = Arc::new(AtomicBool::new(false));

        let mut daemon = ManagedTask::new("local-gateway", "pwsh.exe", TaskKind::Daemon);
        daemon.if_not_running = true;
        daemon.readiness = Some(ReadinessProbe::Tcp {
            addr: String::from("127.0.0.1:18081"),
            timeout_ms: 1_000,
        });

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            AlwaysTrueProbe,
            DynamicReadiness(Arc::clone(&port_ready)),
        );
        sup.reconcile(&cfg_with(vec![daemon.clone()]))
            .expect("reconcile");

        sup.tick().expect("tick launches when readiness is false");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts
                .lock()
                .expect("lock")
                .get("local-gateway")
                .copied(),
            Some(1)
        );

        let (clock2, _now2) = FakeClock::new(2_000);
        let spawner2 = FakeSpawner::new();
        let spawn_counts2 = Arc::clone(&spawner2.spawn_counts);
        let port_ready2 = Arc::new(AtomicBool::new(true));
        let mut sup2 = Supervisor::new(
            RuntimeScope::User,
            clock2,
            spawner2,
            AlwaysTrueProbe,
            DynamicReadiness(Arc::clone(&port_ready2)),
        );
        sup2.reconcile(&cfg_with(vec![daemon])).expect("reconcile2");

        sup2.tick().expect("tick detects live readiness port");
        assert_eq!(sup2.snapshots()[0].state, TaskState::AlreadyRunning);
        assert!(spawn_counts2.lock().expect("lock").is_empty());

        port_ready2.store(false, Ordering::SeqCst);
        sup2.tick()
            .expect("tick takes over when readiness port drops");
        assert_eq!(sup2.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts2
                .lock()
                .expect("lock")
                .get("local-gateway")
                .copied(),
            Some(1)
        );
    }

    #[test]
    fn daemon_if_not_running_detects_external_instance_and_takes_over_after_exit() {
        use std::sync::atomic::AtomicBool;

        struct DynamicProbe(Arc<AtomicBool>);
        impl ProcessProbe for DynamicProbe {
            fn is_running(&self, _task: &ManagedTask) -> bool {
                self.0.load(Ordering::SeqCst)
            }
        }

        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        let external_alive = Arc::new(AtomicBool::new(true));

        let mut daemon = ManagedTask::new("dagu-all", "dagu", TaskKind::Daemon);
        daemon.if_not_running = true;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            DynamicProbe(Arc::clone(&external_alive)),
            StaticReadiness(false),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");

        sup.tick().expect("tick 1");
        assert_eq!(sup.snapshots()[0].state, TaskState::AlreadyRunning);
        assert!(spawn_counts.lock().expect("lock").is_empty());

        external_alive.store(false, Ordering::SeqCst);
        sup.tick().expect("tick 2");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("dagu-all").copied(),
            Some(1)
        );
    }

    #[test]
    fn parses_windows_tasklist_csv_image_name_case_insensitively() {
        let sample = concat!(
            "\"dagu.exe\",\"108448\",\"Console\",\"1\",\"42,100 K\"\r\n",
            "\"pwsh.exe\",\"1234\",\"Console\",\"1\",\"90,000 K\"\r\n"
        );
        assert!(parse_tasklist_csv_match(sample, "DAGU.EXE"));
        assert!(!parse_tasklist_csv_match(sample, "other.exe"));
        assert!(!parse_tasklist_csv_match(
            "INFO: No tasks are running which match the specified criteria.\r\n",
            "dagu.exe"
        ));
    }

    #[test]
    fn reconcile_policy_only_changes_hot_reloads_without_restarting_daemon() {
        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);

        let mut task = ManagedTask::new("svc", "svc-bin", TaskKind::Daemon);
        task.args = vec![String::from("--serve")];
        task.restart_policy.initial_backoff_ms = 1_000;
        task.log_config.max_bytes = 1024;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![task.clone()]))
            .expect("initial reconcile");
        sup.tick().expect("tick 1");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("svc").copied(),
            Some(1)
        );

        let mut policy_updated = task.clone();
        policy_updated.restart_policy.initial_backoff_ms = 5_000;
        policy_updated.restart_policy.max_backoff_ms = 30_000;
        policy_updated.log_config.max_bytes = 4096;
        policy_updated.delay_ms = 2_000;
        policy_updated.if_not_running = true;

        sup.reconcile(&cfg_with(vec![policy_updated]))
            .expect("policy reconcile");
        sup.tick().expect("tick 2");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("svc").copied(),
            Some(1)
        );

        let mut exec_updated = task;
        exec_updated.args = vec![String::from("--serve"), String::from("--port=9000")];
        sup.reconcile(&cfg_with(vec![exec_updated]))
            .expect("exec reconcile");
        sup.tick().expect("tick 3");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("svc").copied(),
            Some(2)
        );
    }

    #[test]
    fn manual_task_stays_stopped_until_explicit_restart() {
        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);

        let mut manual_task = ManagedTask::new("edge-windowed", "pwsh", TaskKind::OneshotScript);
        manual_task.manual = true;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![manual_task]))
            .expect("reconcile manual task");
        sup.tick().expect("initial tick must not auto-start");

        assert_eq!(sup.snapshots()[0].state, TaskState::Stopped);
        assert!(spawn_counts.lock().expect("lock").is_empty());

        sup.restart_task("edge-windowed").expect("manual restart");
        assert_eq!(sup.snapshots()[0].state, TaskState::Pending);

        sup.tick().expect("tick after restart");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(
            spawn_counts
                .lock()
                .expect("lock")
                .get("edge-windowed")
                .copied(),
            Some(1)
        );
    }

    #[test]
    fn detach_and_adopt_persisted_daemons_handles_match_recycle_and_fingerprint_mismatch() {
        use tempfile::TempDir;

        #[derive(Clone)]
        struct FakeIdentityProbe {
            alive: Arc<Mutex<BTreeMap<u32, u64>>>,
            terminated: Arc<Mutex<Vec<u32>>>,
        }

        impl FakeIdentityProbe {
            fn new() -> Self {
                Self {
                    alive: Arc::new(Mutex::new(BTreeMap::new())),
                    terminated: Arc::new(Mutex::new(Vec::new())),
                }
            }
        }

        impl ProcessIdentityProbe for FakeIdentityProbe {
            fn inspect(&self, pid: u32) -> Option<ProcessIdentity> {
                self.alive
                    .lock()
                    .expect("lock")
                    .get(&pid)
                    .copied()
                    .map(|start_id| ProcessIdentity { pid, start_id })
            }

            fn terminate_tree(&self, pid: u32) -> Result<(), CoreError> {
                self.alive.lock().expect("lock").remove(&pid);
                self.terminated.lock().expect("lock").push(pid);
                Ok(())
            }
        }

        let tmp = TempDir::new().expect("tempdir");
        let state_file = tmp.path().join("daemons-user.json");
        let identity_probe = FakeIdentityProbe::new();

        let task_match = ManagedTask::new("keep-me", "bin-a", TaskKind::Daemon);
        let task_recycled = ManagedTask::new("recycled-pid", "bin-b", TaskKind::Daemon);
        let task_changed = ManagedTask::new("changed-fp", "bin-c", TaskKind::Daemon);

        let (clock1, _) = FakeClock::new(1_000);
        let spawner1 = FakeSpawner::new();
        let mut sup1 = Supervisor::new(
            RuntimeScope::User,
            clock1,
            spawner1,
            NoopProcessProbe,
            StaticReadiness(true),
        )
        .with_state_file(state_file.clone())
        .with_identity_probe(Arc::new(identity_probe.clone()));

        sup1.reconcile(&cfg_with(vec![
            task_match.clone(),
            task_recycled.clone(),
            task_changed.clone(),
        ]))
        .expect("reconcile 1");
        sup1.tick().expect("tick 1");

        let snaps1 = sup1.snapshots();
        let pid_match = snaps1
            .iter()
            .find(|s| s.name == "keep-me")
            .unwrap()
            .pid
            .unwrap();
        let pid_recycled = snaps1
            .iter()
            .find(|s| s.name == "recycled-pid")
            .unwrap()
            .pid
            .unwrap();
        let pid_changed = snaps1
            .iter()
            .find(|s| s.name == "changed-fp")
            .unwrap()
            .pid
            .unwrap();
        {
            let mut map = identity_probe.alive.lock().expect("lock");
            map.insert(pid_match, 100);
            map.insert(pid_recycled, 200);
            map.insert(pid_changed, 300);
        }
        sup1.detach_daemons().expect("detach daemons");
        assert!(state_file.exists());

        identity_probe
            .alive
            .lock()
            .expect("lock")
            .insert(pid_recycled, 999);
        let mut task_changed_v2 = task_changed.clone();
        task_changed_v2.args = vec![String::from("--v2")];

        let (clock2, _) = FakeClock::new(2_000);
        let spawner2 = FakeSpawner::new();
        let spawn_counts2 = Arc::clone(&spawner2.spawn_counts);
        let mut sup2 = Supervisor::new(
            RuntimeScope::User,
            clock2,
            spawner2,
            NoopProcessProbe,
            StaticReadiness(true),
        )
        .with_state_file(state_file)
        .with_identity_probe(Arc::new(identity_probe.clone()));

        sup2.reconcile(&cfg_with(vec![task_match, task_recycled, task_changed_v2]))
            .expect("reconcile 2");
        let adopted = sup2
            .adopt_persisted_daemons()
            .expect("adopt persisted daemons");
        assert_eq!(adopted, vec![String::from("keep-me")]);

        let terminated = identity_probe.terminated.lock().expect("lock").clone();
        assert_eq!(terminated, vec![pid_changed]);

        sup2.tick().expect("tick 2");
        let snaps2 = sup2.snapshots();
        let keep_snap = snaps2.iter().find(|s| s.name == "keep-me").unwrap();
        assert_eq!(keep_snap.state, TaskState::Running);
        assert!(keep_snap.adopted);
        assert_eq!(keep_snap.pid, Some(pid_match));
        let counts = spawn_counts2.lock().expect("lock");
        assert_eq!(counts.get("keep-me").copied(), None);
        assert_eq!(counts.get("recycled-pid").copied(), Some(1));
        assert_eq!(counts.get("changed-fp").copied(), Some(1));
    }

    #[test]
    fn reconcile_hot_updates_health_and_restart_without_restarting_running_daemon() {
        use crate::{HealthCheckConfig, HealthProbe};

        let (clock, _) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );

        let task_v1 = ManagedTask::new("api-svc", "/usr/bin/api-svc", TaskKind::Daemon);
        sup.reconcile(&cfg_with(vec![task_v1.clone()]))
            .expect("initial reconcile");
        sup.tick().expect("initial tick");

        let snap_v1 = &sup.snapshots()[0];
        let original_pid = snap_v1.pid.expect("running pid");
        assert_eq!(snap_v1.state, TaskState::Running);
        assert_eq!(snap_v1.health_status, HealthStatus::Disabled);
        assert!(!snap_v1.adopted);

        let mut task_v2 = task_v1;
        task_v2.health = Some(HealthCheckConfig::new(HealthProbe::Tcp {
            addr: String::from("127.0.0.1:8080"),
        }));
        task_v2.restart_policy.cooldown_ms = Some(60_000);
        task_v2.match_cmdline.push(String::from("--serve"));

        let report = sup
            .reconcile(&cfg_with(vec![task_v2]))
            .expect("hot update reconcile");
        assert_eq!(report.updated, vec![String::from("api-svc")]);

        sup.tick().expect("post hot update tick");
        let snap_v2 = &sup.snapshots()[0];
        assert_eq!(snap_v2.state, TaskState::Running);
        assert_eq!(snap_v2.pid, Some(original_pid));
        assert_eq!(snap_v2.health_status, HealthStatus::Starting);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("api-svc").copied(),
            Some(1)
        );

        let mut task_v3 = ManagedTask::new("api-svc", "/usr/bin/api-svc", TaskKind::Daemon);
        task_v3.health = None;
        task_v3.restart_policy.cooldown_ms = None;
        let report_v3 = sup
            .reconcile(&cfg_with(vec![task_v3]))
            .expect("disable health hot update");
        assert_eq!(report_v3.updated, vec![String::from("api-svc")]);
        let snap_v3 = &sup.snapshots()[0];
        assert_eq!(snap_v3.state, TaskState::Running);
        assert_eq!(snap_v3.pid, Some(original_pid));
        assert_eq!(snap_v3.health_status, HealthStatus::Disabled);
        assert_eq!(snap_v3.cooldown_until_ms, None);
    }

    #[test]
    fn detach_daemons_invokes_child_detach_without_terminating() {
        let (clock, _) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let detached = Arc::clone(&spawner.detached);
        let terminated = Arc::clone(&spawner.terminated);

        let daemon = ManagedTask::new("svc", "bin-svc", TaskKind::Daemon);
        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("tick");
        assert_eq!(detached.load(Ordering::SeqCst), 0);

        sup.detach_daemons().expect("detach daemons");
        assert_eq!(detached.load(Ordering::SeqCst), 1);
        assert_eq!(terminated.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn win_user_handle_state_skips_unload_on_detach_and_unloads_on_terminate_or_drop() {
        let mut detached_state = WinUserHandleState::default();
        assert_eq!(
            detached_state.mark_detached(),
            WinUserCleanupAction::CloseHandlesOnly
        );
        assert_eq!(detached_state.on_drop(), WinUserCleanupAction::Noop);
        assert_eq!(
            detached_state.mark_exited_or_terminated(),
            WinUserCleanupAction::Noop
        );

        let mut terminated_state = WinUserHandleState::default();
        assert_eq!(
            terminated_state.mark_exited_or_terminated(),
            WinUserCleanupAction::UnloadProfileAndCloseHandles
        );
        assert_eq!(terminated_state.on_drop(), WinUserCleanupAction::Noop);

        let mut dropped_state = WinUserHandleState::default();
        assert_eq!(
            dropped_state.on_drop(),
            WinUserCleanupAction::UnloadProfileAndCloseHandles
        );
    }

    #[test]
    fn parse_linux_proc_stat_pgrp_handles_spaces_and_parens_in_comm() {
        let stat =
            "12345 (my (daemon) proc) S 100 12345 100 0 -1 4194304 1 0 0 0 0 0 0 0 20 0 1 0 999";
        assert_eq!(parse_linux_proc_stat_pgrp(stat), Some(12345));
        assert_eq!(parse_linux_proc_stat_pgrp("malformed"), None);
    }

    #[test]
    fn adopted_child_terminate_respects_start_id_to_prevent_pid_reuse_kill() {
        #[derive(Clone)]
        struct Probe {
            alive: Arc<Mutex<BTreeMap<u32, u64>>>,
            terminated: Arc<Mutex<Vec<u32>>>,
        }
        impl ProcessIdentityProbe for Probe {
            fn inspect(&self, pid: u32) -> Option<ProcessIdentity> {
                self.alive
                    .lock()
                    .expect("lock")
                    .get(&pid)
                    .copied()
                    .map(|start_id| ProcessIdentity { pid, start_id })
            }
            fn terminate_tree(&self, pid: u32) -> Result<(), CoreError> {
                self.terminated.lock().expect("lock").push(pid);
                Ok(())
            }
        }

        let probe = Arc::new(Probe {
            alive: Arc::new(Mutex::new(BTreeMap::from([(42, 777)]))),
            terminated: Arc::new(Mutex::new(Vec::new())),
        });
        let mut stale = AdoptedChild {
            identity: ProcessIdentity {
                pid: 42,
                start_id: 111,
            },
            probe: Arc::clone(&probe) as Arc<dyn ProcessIdentityProbe>,
        };
        stale.terminate().expect("stale terminate");
        assert!(probe.terminated.lock().expect("lock").is_empty());

        let mut matched = AdoptedChild {
            identity: ProcessIdentity {
                pid: 42,
                start_id: 777,
            },
            probe: Arc::clone(&probe) as Arc<dyn ProcessIdentityProbe>,
        };
        matched.terminate().expect("matched terminate");
        assert_eq!(*probe.terminated.lock().expect("lock"), vec![42]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn system_child_terminate_kills_process_group_including_grandchild() {
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let pid_file = tmp.path().join("grandchild.pid");
        let mut task = ManagedTask::new("tree-daemon", "sh", TaskKind::Daemon);
        task.args = vec![
            String::from("-c"),
            format!("sleep 60 & echo $! > \"{}\"; wait", pid_file.display()),
        ];

        let spawner = SystemProcessSpawner::with_log_dir(tmp.path().join("logs"));
        let mut child = spawner.spawn(&task).expect("spawn tree daemon");

        let mut grandchild_pid = None;
        for _ in 0..100 {
            if let Ok(raw) = fs::read_to_string(&pid_file)
                && let Ok(parsed) = raw.trim().parse::<u32>()
            {
                grandchild_pid = Some(parsed);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
        assert!(
            inspect_host_process(grandchild_pid).is_some(),
            "grandchild should be alive before terminate"
        );

        child.terminate().expect("terminate tree");

        let mut grandchild_gone = false;
        for _ in 0..100 {
            if inspect_host_process(grandchild_pid).is_none() {
                grandchild_gone = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            grandchild_gone,
            "grandchild process {grandchild_pid} should be terminated with parent tree"
        );
    }

    #[test]
    fn supervisor_tick_periodically_enforces_detached_daemon_log_cap() {
        use crate::log_rotator::rotated_path;
        use tempfile::TempDir;

        let tmp = TempDir::new().expect("tempdir");
        let log_dir = tmp.path().join("logs");
        fs::create_dir_all(&log_dir).expect("mkdir logs");

        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let mut daemon = ManagedTask::new("noisy-daemon", "bin-noisy", TaskKind::Daemon);
        daemon.log_config.max_bytes = 64;
        daemon.log_config.max_files = 2;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        )
        .with_log_dir(log_dir.clone())
        .with_log_check_interval_ms(5_000);

        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("tick 1");

        let log_path = log_dir.join("noisy-daemon.log");
        fs::write(&log_path, "x".repeat(120)).expect("write oversized log");

        now.store(3_000, Ordering::SeqCst);
        sup.tick().expect("tick before interval");
        assert_eq!(fs::metadata(&log_path).expect("meta").len(), 120);

        now.store(6_000, Ordering::SeqCst);
        sup.tick().expect("tick at interval");
        assert_eq!(fs::metadata(&log_path).expect("meta").len(), 0);
        assert!(rotated_path(&log_path, 1).exists());
    }

    struct FakeHealthChecker {
        outcome: Arc<Mutex<HealthProbeOutcome>>,
        calls: Arc<AtomicU32>,
        background: bool,
    }

    impl FakeHealthChecker {
        fn new(initial: HealthProbeOutcome) -> Self {
            Self {
                outcome: Arc::new(Mutex::new(initial)),
                calls: Arc::new(AtomicU32::new(0)),
                background: false,
            }
        }

        fn set(&self, next: HealthProbeOutcome) {
            *self.outcome.lock().expect("lock") = next;
        }
    }

    impl HealthChecker for FakeHealthChecker {
        fn check(&self, _task: &ManagedTask, _config: &HealthCheckConfig) -> HealthProbeOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcome.lock().expect("lock").clone()
        }

        fn prefers_background(&self) -> bool {
            self.background
        }
    }

    #[test]
    fn health_probe_respects_grace_period_threshold_recovery_and_triggers_restart() {
        use crate::HealthProbe;

        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let terminated = Arc::clone(&spawner.terminated);
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        let checker = Arc::new(FakeHealthChecker::new(HealthProbeOutcome::Unhealthy {
            reason: String::from("port refused"),
        }));
        let probe_calls = Arc::clone(&checker.calls);

        let mut daemon = ManagedTask::new("api", "api-bin", TaskKind::Daemon);
        daemon.health = Some(HealthCheckConfig {
            probe: HealthProbe::Tcp {
                addr: String::from("127.0.0.1:8080"),
            },
            interval_ms: 2_000,
            timeout_ms: 500,
            initial_delay_ms: 5_000,
            failure_threshold: 3,
        });
        daemon.restart_policy.initial_backoff_ms = 1_000;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        )
        .with_health_checker(Arc::clone(&checker) as Arc<dyn HealthChecker>);

        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("launch");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(sup.snapshots()[0].health_status, HealthStatus::Starting);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);

        now.store(5_999, Ordering::SeqCst);
        sup.tick().expect("still in grace period");
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
        assert_eq!(sup.snapshots()[0].health_status, HealthStatus::Starting);
        assert_eq!(terminated.load(Ordering::SeqCst), 0);

        now.store(6_000, Ordering::SeqCst);
        sup.tick().expect("failure 1");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Running);
        assert_eq!(snap.health_status, HealthStatus::Unhealthy);
        assert_eq!(snap.consecutive_health_failures, 1);
        assert_eq!(snap.last_failure_reason.as_deref(), Some("port refused"));
        assert_eq!(terminated.load(Ordering::SeqCst), 0);

        now.store(7_000, Ordering::SeqCst);
        sup.tick().expect("before next interval");
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);

        now.store(8_000, Ordering::SeqCst);
        sup.tick().expect("failure 2");
        assert_eq!(sup.snapshots()[0].consecutive_health_failures, 2);
        assert_eq!(terminated.load(Ordering::SeqCst), 0);

        checker.set(HealthProbeOutcome::Healthy);
        now.store(10_000, Ordering::SeqCst);
        sup.tick().expect("recovered");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.health_status, HealthStatus::Healthy);
        assert_eq!(snap.consecutive_health_failures, 0);
        assert_eq!(snap.last_failure_reason, None);

        checker.set(HealthProbeOutcome::Unhealthy {
            reason: String::from("hung"),
        });
        now.store(12_000, Ordering::SeqCst);
        sup.tick().expect("fail 1 after recovery");
        now.store(14_000, Ordering::SeqCst);
        sup.tick().expect("fail 2 after recovery");
        assert_eq!(terminated.load(Ordering::SeqCst), 0);

        now.store(16_000, Ordering::SeqCst);
        sup.tick().expect("fail 3 hits threshold");
        let snap = &sup.snapshots()[0];
        assert_eq!(terminated.load(Ordering::SeqCst), 1);
        assert_eq!(snap.state, TaskState::Backoff);
        assert_eq!(snap.consecutive_failures, 1);
        assert_eq!(snap.consecutive_health_failures, 3);
        assert_eq!(snap.last_failure_reason.as_deref(), Some("hung"));
        assert_eq!(snap.next_restart_at_ms, Some(17_000));

        checker.set(HealthProbeOutcome::Healthy);
        now.store(17_000, Ordering::SeqCst);
        sup.tick().expect("respawn after backoff");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Running);
        assert_eq!(snap.restart_count, 1);
        assert_eq!(snap.health_status, HealthStatus::Starting);
        assert_eq!(snap.consecutive_health_failures, 0);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("api").copied(),
            Some(2)
        );

        now.store(22_000, Ordering::SeqCst);
        sup.tick().expect("healthy after respawn grace period");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.health_status, HealthStatus::Healthy);
        assert_eq!(snap.consecutive_failures, 0);
        assert_eq!(snap.last_failure_reason, None);
    }

    #[test]
    fn ready_tcp_without_explicit_health_config_never_kills_running_daemon() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let terminated = Arc::clone(&spawner.terminated);
        let checker = Arc::new(FakeHealthChecker::new(HealthProbeOutcome::Unhealthy {
            reason: String::from("should never be invoked"),
        }));
        let probe_calls = Arc::clone(&checker.calls);

        let mut daemon = ManagedTask::new("legacy-svc", "legacy-bin", TaskKind::Daemon);
        daemon.readiness = Some(ReadinessProbe::Tcp {
            addr: String::from("127.0.0.1:9000"),
            timeout_ms: 500,
        });
        daemon.health = None;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(false),
        )
        .with_health_checker(checker);

        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("launch");
        now.store(120_000, Ordering::SeqCst);
        sup.tick().expect("long after startup");

        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Running);
        assert_eq!(snap.health_status, HealthStatus::Disabled);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
        assert_eq!(terminated.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn background_health_checker_does_not_block_tick_and_applies_result_on_completion() {
        use crate::HealthProbe;

        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let mut raw_checker = FakeHealthChecker::new(HealthProbeOutcome::Healthy);
        raw_checker.background = true;
        let checker = Arc::new(raw_checker);
        let probe_calls = Arc::clone(&checker.calls);

        let mut daemon = ManagedTask::new("bg-svc", "bg-bin", TaskKind::Daemon);
        daemon.health = Some(HealthCheckConfig {
            probe: HealthProbe::Tcp {
                addr: String::from("127.0.0.1:8080"),
            },
            interval_ms: 5_000,
            timeout_ms: 500,
            initial_delay_ms: 0,
            failure_threshold: 2,
        });

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        )
        .with_health_checker(checker);

        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("launch");

        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("dispatch background probe");

        let mut became_healthy = false;
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(10));
            sup.tick().expect("poll background probe");
            if sup.snapshots()[0].health_status == HealthStatus::Healthy {
                became_healthy = true;
                break;
            }
        }
        assert!(became_healthy, "background probe result should be applied");
        assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn circuit_open_with_cooldown_performs_half_open_probe_and_recovers() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        spawner.set_exit(
            "flaky-svc",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );

        let mut daemon = ManagedTask::new("flaky-svc", "flaky-bin", TaskKind::Daemon);
        daemon.restart_policy.max_consecutive_failures = 2;
        daemon.restart_policy.initial_backoff_ms = 1_000;
        daemon.restart_policy.stable_window_ms = 10_000;
        daemon.restart_policy.cooldown_ms = Some(30_000);

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");

        sup.tick().expect("launch 1");
        sup.tick().expect("exit 1");
        assert_eq!(sup.snapshots()[0].state, TaskState::Backoff);
        assert_eq!(sup.snapshots()[0].cooldown_until_ms, None);

        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("launch 2");
        sup.tick().expect("exit 2 opens circuit");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::CircuitOpen);
        assert_eq!(snap.cooldown_until_ms, Some(32_000));
        assert_eq!(snap.next_restart_at_ms, Some(32_000));

        now.store(31_999, Ordering::SeqCst);
        sup.tick().expect("before cooldown deadline");
        assert_eq!(sup.snapshots()[0].state, TaskState::CircuitOpen);
        assert_eq!(
            spawn_counts.lock().expect("lock").get("flaky-svc").copied(),
            Some(2)
        );

        now.store(32_000, Ordering::SeqCst);
        sup.tick().expect("half-open launch 1");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(sup.snapshots()[0].cooldown_until_ms, None);
        assert_eq!(sup.snapshots()[0].restart_count, 2);

        sup.tick().expect("half-open failure reopens immediately");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::CircuitOpen);
        assert_eq!(snap.cooldown_until_ms, Some(62_000));

        sup.spawner.set_exit("flaky-svc", None);
        now.store(62_000, Ordering::SeqCst);
        sup.tick().expect("half-open launch 2 succeeds");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);

        now.store(72_000, Ordering::SeqCst);
        sup.tick().expect("stable window resets failures");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Running);
        assert_eq!(snap.consecutive_failures, 0);
        assert_eq!(snap.cooldown_until_ms, None);
        assert_eq!(snap.last_failure_reason, None);
    }

    #[test]
    fn circuit_open_without_cooldown_stays_open_indefinitely() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        spawner.set_exit(
            "no-cooldown",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );

        let mut daemon = ManagedTask::new("no-cooldown", "bin", TaskKind::Daemon);
        daemon.restart_policy.max_consecutive_failures = 1;
        daemon.restart_policy.cooldown_ms = None;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![daemon])).expect("reconcile");
        sup.tick().expect("launch");
        sup.tick().expect("open circuit");
        assert_eq!(sup.snapshots()[0].state, TaskState::CircuitOpen);
        assert_eq!(sup.snapshots()[0].cooldown_until_ms, None);

        now.store(10_000_000, Ordering::SeqCst);
        sup.tick().expect("still circuit open");
        assert_eq!(sup.snapshots()[0].state, TaskState::CircuitOpen);
    }

    #[test]
    fn auto_restart_controls_gui_app_opt_in_and_daemon_opt_out() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        spawner.set_exit(
            "gui-default",
            Some(ExitOutcome {
                code: Some(1),
                success: false,
            }),
        );
        spawner.set_exit(
            "gui-autorestart",
            Some(ExitOutcome {
                code: Some(2),
                success: false,
            }),
        );
        spawner.set_exit(
            "daemon-no-restart",
            Some(ExitOutcome {
                code: Some(3),
                success: false,
            }),
        );

        let mut gui_default = ManagedTask::new("gui-default", "gui-a", TaskKind::GuiApp);
        gui_default.if_not_running = false;

        let mut gui_auto = ManagedTask::new("gui-autorestart", "gui-b", TaskKind::GuiApp);
        gui_auto.if_not_running = false;
        gui_auto.restart_policy.auto_restart = true;
        gui_auto.restart_policy.initial_backoff_ms = 1_000;

        let mut daemon_off = ManagedTask::new("daemon-no-restart", "svc-c", TaskKind::Daemon);
        daemon_off.restart_policy.auto_restart = false;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![gui_default, gui_auto, daemon_off]))
            .expect("reconcile");
        sup.tick().expect("launch all");
        sup.tick().expect("observe exits");

        let snaps = sup.snapshots();
        assert_eq!(snaps[0].state, TaskState::Stopped);
        assert_eq!(snaps[1].state, TaskState::Backoff);
        assert_eq!(
            snaps[1].last_failure_reason.as_deref(),
            Some("process exited with code 2")
        );
        assert_eq!(snaps[2].state, TaskState::Failed);
        assert_eq!(
            snaps[2].last_failure_reason.as_deref(),
            Some("process exited with code 3")
        );

        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("restart gui-autorestart only");
        let counts = spawn_counts.lock().expect("lock");
        assert_eq!(counts.get("gui-default").copied(), Some(1));
        assert_eq!(counts.get("gui-autorestart").copied(), Some(2));
        assert_eq!(counts.get("daemon-no-restart").copied(), Some(1));
    }

    #[test]
    fn delay_ms_schedules_startup_after_dependencies_and_manual_restart_skips_delay() {
        let (clock, now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);
        spawner.set_exit(
            "prep",
            Some(ExitOutcome {
                code: Some(0),
                success: true,
            }),
        );

        let prep = ManagedTask::new("prep", "prep-bin", TaskKind::OneshotScript);
        let mut delayed = ManagedTask::new("delayed-svc", "svc-bin", TaskKind::Daemon);
        delayed.after = vec![String::from("prep")];
        delayed.delay_ms = 5_000;

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            NoopProcessProbe,
            StaticReadiness(true),
        );
        sup.reconcile(&cfg_with(vec![prep, delayed]))
            .expect("reconcile");

        sup.tick().expect("launch prep");
        assert_eq!(sup.snapshots()[0].state, TaskState::Running);
        assert_eq!(sup.snapshots()[1].state, TaskState::Pending);

        now.store(3_000, Ordering::SeqCst);
        sup.tick()
            .expect("prep succeeds and delay countdown starts");
        assert_eq!(sup.snapshots()[0].state, TaskState::Succeeded);
        assert_eq!(sup.snapshots()[1].state, TaskState::Pending);

        now.store(7_999, Ordering::SeqCst);
        sup.tick().expect("just before delay elapses");
        assert_eq!(sup.snapshots()[1].state, TaskState::Pending);

        now.store(8_000, Ordering::SeqCst);
        sup.tick().expect("delay elapsed -> launch");
        assert_eq!(sup.snapshots()[1].state, TaskState::Running);
        assert_eq!(
            spawn_counts
                .lock()
                .expect("lock")
                .get("delayed-svc")
                .copied(),
            Some(1)
        );

        sup.restart_task("delayed-svc").expect("manual restart");
        sup.tick().expect("manual restart launches immediately");
        assert_eq!(sup.snapshots()[1].state, TaskState::Running);
        assert_eq!(
            spawn_counts
                .lock()
                .expect("lock")
                .get("delayed-svc")
                .copied(),
            Some(2)
        );
    }

    #[test]
    fn if_not_running_passes_match_cmdline_to_process_probe() {
        struct CmdlineAwareProbe {
            running_cmdlines: Vec<String>,
        }
        impl ProcessProbe for CmdlineAwareProbe {
            fn is_running(&self, task: &ManagedTask) -> bool {
                self.running_cmdlines.iter().any(|cmd| {
                    crate::process_match::cmdline_matches_patterns(cmd, &task.match_cmdline, false)
                })
            }
        }

        let (clock, _now) = FakeClock::new(1_000);
        let spawner = FakeSpawner::new();
        let spawn_counts = Arc::clone(&spawner.spawn_counts);

        let mut running_svc = ManagedTask::new("svc-a", "pwsh", TaskKind::Daemon);
        running_svc.if_not_running = true;
        running_svc.match_cmdline = vec![String::from("svc-a.ps1")];

        let mut missing_svc = ManagedTask::new("svc-b", "pwsh", TaskKind::Daemon);
        missing_svc.if_not_running = true;
        missing_svc.match_cmdline = vec![String::from("svc-b.ps1")];

        let probe = CmdlineAwareProbe {
            running_cmdlines: vec![String::from("pwsh -File /opt/svc-a.ps1 --serve")],
        };

        let mut sup = Supervisor::new(
            RuntimeScope::User,
            clock,
            spawner,
            probe,
            StaticReadiness(false),
        );
        sup.reconcile(&cfg_with(vec![running_svc, missing_svc]))
            .expect("reconcile");
        sup.tick().expect("tick");

        let snaps = sup.snapshots();
        assert_eq!(snaps[0].state, TaskState::AlreadyRunning);
        assert_eq!(snaps[1].state, TaskState::Running);
        let counts = spawn_counts.lock().expect("lock");
        assert_eq!(counts.get("svc-a").copied(), None);
        assert_eq!(counts.get("svc-b").copied(), Some(1));
    }
}
