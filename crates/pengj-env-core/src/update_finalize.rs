use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::bootstrap::{
    CommandExecutor, CommandInvocation, WINDOWS_AGENT_TASK_NAME, WINDOWS_SERVICE_NAME,
};
use crate::ipc::{IpcRequest, IpcResponse, default_ipc_endpoint, send_ipc_request};
use crate::platform::resolve_system_paths;
use crate::runtime::{clear_preserve_marker, write_preserve_marker};
use crate::{CoreError, PlatformKind, current_platform};

pub const WINDOWS_SYSTEM_BIN_DIR: &str = r"C:\ProgramData\pengj-env\bin";
pub const DEFAULT_IPC_OFFLINE_WAIT_MS: u64 = 2_000;
pub const DEFAULT_PRESERVE_MARKER_TTL_MS: u64 = 120_000;
const WINDOWS_UAC_RESTART_SERVICE_SCRIPT: &str = "Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList '-NoProfile -NonInteractive -Command Restart-Service -Name pengj-env -Force'";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MirrorSyncOutcome {
    NotApplicable,
    SkippedMissing {
        mirror_dir: PathBuf,
    },
    Synced {
        mirror_dir: PathBuf,
        files: Vec<String>,
    },
    SyncedElevated {
        mirror_dir: PathBuf,
        files: Vec<String>,
    },
    Failed {
        mirror_dir: PathBuf,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentRestartOutcome {
    NotRunning,
    SkippedNoRestart,
    RestartedViaIpc,
    RestartedViaIpcAndSchtasks,
    RestartedViaIpcSchtasksFailed { start_error: String },
    AbortedPreserveFailed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ServiceRestartOutcome {
    NotRunning,
    SkippedNoRestart,
    RestartedDirect,
    RestartedElevated,
    Failed {
        reason: String,
        elevation_attempted: bool,
    },
    ManualRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFinalizeOptions {
    pub install_dir: PathBuf,
    pub restart: bool,
    pub sync_mirror: bool,
    pub agent_endpoint: String,
    pub service_endpoint: String,
    pub platform: PlatformKind,
    pub local_app_data: Option<String>,
    pub system_state_dir: Option<PathBuf>,
    pub ipc_offline_wait_ms: u64,
}

impl UpdateFinalizeOptions {
    pub fn for_current_host(
        install_dir: PathBuf,
        restart: bool,
        agent_endpoint: Option<String>,
    ) -> Self {
        let platform = current_platform();
        Self {
            install_dir,
            restart,
            sync_mirror: true,
            agent_endpoint: agent_endpoint.unwrap_or_else(|| default_ipc_endpoint("agent")),
            service_endpoint: default_ipc_endpoint("service"),
            platform,
            local_app_data: env::var("LOCALAPPDATA").ok(),
            system_state_dir: Some(resolve_system_paths(platform).state_dir),
            ipc_offline_wait_ms: DEFAULT_IPC_OFFLINE_WAIT_MS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateFinalizeReport {
    pub mirror: MirrorSyncOutcome,
    pub agent: AgentRestartOutcome,
    pub service: ServiceRestartOutcome,
}

impl UpdateFinalizeReport {
    pub fn has_warnings(&self) -> bool {
        matches!(self.mirror, MirrorSyncOutcome::Failed { .. })
            || matches!(
                self.agent,
                AgentRestartOutcome::RestartedViaIpcSchtasksFailed { .. }
                    | AgentRestartOutcome::AbortedPreserveFailed { .. }
            )
            || matches!(self.service, ServiceRestartOutcome::Failed { .. })
    }

    pub fn format_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();

        match &self.mirror {
            MirrorSyncOutcome::NotApplicable => {}
            MirrorSyncOutcome::SkippedMissing { mirror_dir } => lines.push(format!(
                "mirror sync: skipped ({} does not exist or has no pengj-env.exe)",
                mirror_dir.display()
            )),
            MirrorSyncOutcome::Synced { mirror_dir, files } => lines.push(format!(
                "mirror sync: updated {} (files={})",
                mirror_dir.display(),
                files.join(", ")
            )),
            MirrorSyncOutcome::SyncedElevated { mirror_dir, files } => lines.push(format!(
                "mirror sync: updated {} via UAC elevation (files={})",
                mirror_dir.display(),
                files.join(", ")
            )),
            MirrorSyncOutcome::Failed { mirror_dir, reason } => lines.push(format!(
                "warning: mirror sync failed for {} ({reason}); primary update was kept",
                mirror_dir.display()
            )),
        }

        match &self.agent {
            AgentRestartOutcome::NotRunning => {
                lines.push(String::from("agent restart: not running"));
            }
            AgentRestartOutcome::SkippedNoRestart => {
                lines.push(String::from(
                    "agent restart: skipped (--no-restart); running user agent still uses the previous binary",
                ));
            }
            AgentRestartOutcome::RestartedViaIpc => {
                lines.push(String::from(
                    "agent restart: restarted running agent (sent preserve-shutdown via IPC; supervisor/login session will launch the new binary)",
                ));
            }
            AgentRestartOutcome::RestartedViaIpcAndSchtasks => lines.push(format!(
                "agent restart: restarted running agent (sent preserve-shutdown via IPC and started scheduled task {WINDOWS_AGENT_TASK_NAME} via schtasks.exe)"
            )),
            AgentRestartOutcome::RestartedViaIpcSchtasksFailed { start_error } => {
                lines.push(format!(
                    "agent restart: restarted running agent (sent preserve-shutdown via IPC; warning: failed to start scheduled task {WINDOWS_AGENT_TASK_NAME} via schtasks.exe: {start_error})"
                ));
            }
            AgentRestartOutcome::AbortedPreserveFailed { reason } => lines.push(format!(
                "warning: agent preserve-shutdown failed via IPC ({reason}); aborted restart to protect running daemons, updated binaries were kept"
            )),
        }

        match &self.service {
            ServiceRestartOutcome::NotRunning => {
                lines.push(String::from("service restart: not running"));
            }
            ServiceRestartOutcome::SkippedNoRestart => {
                lines.push(String::from(
                    "service restart: skipped (--no-restart); running system service still uses the previous binary",
                ));
            }
            ServiceRestartOutcome::RestartedDirect => lines.push(format!(
                "service restart: restarted system service {WINDOWS_SERVICE_NAME}"
            )),
            ServiceRestartOutcome::RestartedElevated => lines.push(format!(
                "service restart: restarted system service {WINDOWS_SERVICE_NAME} via UAC elevation"
            )),
            ServiceRestartOutcome::Failed {
                reason,
                elevation_attempted,
            } => {
                let prefix = if *elevation_attempted {
                    "UAC elevation was cancelled or failed"
                } else {
                    "restart failed"
                };
                lines.push(format!(
                    "warning: service restart failed ({prefix}: {reason}); binary update was kept, please restart service {WINDOWS_SERVICE_NAME} manually as administrator"
                ));
            }
            ServiceRestartOutcome::ManualRequired => lines.push(String::from(
                "note: running system service detected; restart the system service with elevated privileges to activate the new version",
            )),
        }

        lines
    }
}

pub fn resolve_windows_mirror_bin_dir(
    primary_install_dir: &Path,
    local_app_data: Option<&str>,
) -> Option<PathBuf> {
    let normalize = |raw: &str| {
        raw.trim()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    };
    let primary_raw = primary_install_dir.to_string_lossy();
    let primary_norm = normalize(&primary_raw);
    let system_norm = normalize(WINDOWS_SYSTEM_BIN_DIR);

    let user_dir = local_app_data
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|base| format!(r"{}\pengj-env\bin", base.trim_end_matches(['\\', '/'])));

    if primary_norm == system_norm {
        return user_dir.map(PathBuf::from);
    }
    if let Some(user_path) = user_dir
        && primary_norm == normalize(&user_path)
    {
        return Some(PathBuf::from(WINDOWS_SYSTEM_BIN_DIR));
    }
    None
}

fn sync_binary_with_old_backup(src: &Path, dest: &Path) -> Result<(), io::Error> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("binary");
    let tmp_path = parent.join(format!("{file_name}.sync.tmp"));
    let old_path = parent.join(format!("{file_name}.old"));

    fs::copy(src, &tmp_path)?;

    let had_existing = dest.exists();
    if had_existing {
        let _ = fs::remove_file(&old_path);
        if let Err(err) = fs::rename(dest, &old_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        if had_existing && !dest.exists() {
            let _ = fs::rename(&old_path, dest);
        }
        return Err(err);
    }

    let _ = fs::remove_file(&old_path);
    Ok(())
}

pub fn sync_windows_mirror_dir(primary_dir: &Path, mirror_dir: &Path) -> MirrorSyncOutcome {
    let mirror_cli = mirror_dir.join("pengj-env.exe");
    if !mirror_dir.is_dir() || !mirror_cli.is_file() {
        return MirrorSyncOutcome::SkippedMissing {
            mirror_dir: mirror_dir.to_path_buf(),
        };
    }

    let mut synced = Vec::new();
    for file_name in ["pengj-env.exe", "pengj-env-gui.exe"] {
        let src = primary_dir.join(file_name);
        if !src.is_file() {
            continue;
        }
        let dest = mirror_dir.join(file_name);
        if let Err(err) = sync_binary_with_old_backup(&src, &dest) {
            return MirrorSyncOutcome::Failed {
                mirror_dir: mirror_dir.to_path_buf(),
                reason: format!("failed to overwrite {file_name}: {err}"),
            };
        }
        synced.push(String::from(file_name));
    }

    if synced.is_empty() {
        return MirrorSyncOutcome::Failed {
            mirror_dir: mirror_dir.to_path_buf(),
            reason: String::from("no updated binaries found in primary install directory"),
        };
    }

    MirrorSyncOutcome::Synced {
        mirror_dir: mirror_dir.to_path_buf(),
        files: synced,
    }
}

static MIRROR_SYNC_SCRIPT_SEQ: AtomicU64 = AtomicU64::new(0);

fn escape_ps_single_quoted(raw: &str) -> String {
    raw.replace('\'', "''")
}

fn build_uac_mirror_sync_ps1(
    primary_dir: &Path,
    mirror_dir: &Path,
    files: &[String],
    status_path: &Path,
) -> String {
    let mut pairs = Vec::with_capacity(files.len());
    for file_name in files {
        let src = escape_ps_single_quoted(&primary_dir.join(file_name).to_string_lossy());
        let dest = escape_ps_single_quoted(&mirror_dir.join(file_name).to_string_lossy());
        pairs.push(format!("@('{src}', '{dest}')"));
    }
    let status = escape_ps_single_quoted(&status_path.to_string_lossy());
    format!(
        "$ErrorActionPreference = 'Stop'\r\n\
         $statusPath = '{status}'\r\n\
         try {{\r\n\
         $pairs = @({pairs})\r\n\
         foreach ($p in $pairs) {{\r\n\
         $src = $p[0]\r\n\
         $dest = $p[1]\r\n\
         $tmp = \"$dest.sync.tmp\"\r\n\
         $old = \"$dest.old.$PID\"\r\n\
         Copy-Item -LiteralPath $src -Destination $tmp -Force\r\n\
         if (Test-Path -LiteralPath $dest) {{\r\n\
         Move-Item -LiteralPath $dest -Destination $old -Force\r\n\
         }}\r\n\
         Move-Item -LiteralPath $tmp -Destination $dest -Force\r\n\
         if (Test-Path -LiteralPath $old) {{\r\n\
         Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue\r\n\
         }}\r\n\
         }}\r\n\
         Set-Content -LiteralPath $statusPath -Value 'OK' -Encoding UTF8\r\n\
         }} catch {{\r\n\
         Set-Content -LiteralPath $statusPath -Value ($_.Exception.Message) -Encoding UTF8\r\n\
         exit 1\r\n\
         }}\r\n",
        status = status,
        pairs = pairs.join(", "),
    )
}

fn build_uac_mirror_sync_launcher(script_path: &Path) -> String {
    let escaped = escape_ps_single_quoted(&script_path.to_string_lossy());
    format!(
        "Start-Process powershell.exe -Verb RunAs -Wait -ArgumentList '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{escaped}\"'"
    )
}

fn collect_mirror_candidate_files(primary_dir: &Path) -> Vec<String> {
    ["pengj-env.exe", "pengj-env-gui.exe"]
        .into_iter()
        .filter(|file_name| primary_dir.join(file_name).is_file())
        .map(String::from)
        .collect()
}

pub fn sync_windows_mirror_dir_with_executor(
    primary_dir: &Path,
    mirror_dir: &Path,
    executor: &dyn CommandExecutor,
) -> MirrorSyncOutcome {
    let temp_dir = env::temp_dir();
    sync_windows_mirror_dir_with_runner(
        primary_dir,
        mirror_dir,
        &temp_dir,
        sync_windows_mirror_dir,
        executor,
    )
}

fn sync_windows_mirror_dir_with_runner<F>(
    primary_dir: &Path,
    mirror_dir: &Path,
    temp_dir: &Path,
    direct_sync: F,
    executor: &dyn CommandExecutor,
) -> MirrorSyncOutcome
where
    F: FnOnce(&Path, &Path) -> MirrorSyncOutcome,
{
    match direct_sync(primary_dir, mirror_dir) {
        MirrorSyncOutcome::Failed {
            mirror_dir: failed_dir,
            reason,
        } if is_access_denied_error(&reason) => {
            let files = collect_mirror_candidate_files(primary_dir);
            if files.is_empty() {
                return MirrorSyncOutcome::Failed {
                    mirror_dir: failed_dir,
                    reason,
                };
            }
            let seq = MIRROR_SYNC_SCRIPT_SEQ.fetch_add(1, Ordering::Relaxed);
            let stem = format!("pengj-env-mirror-sync-{}-{seq}", std::process::id());
            let script_path = temp_dir.join(format!("{stem}.ps1"));
            let status_path = temp_dir.join(format!("{stem}.status"));
            let _ = fs::remove_file(&status_path);
            let ps1 = build_uac_mirror_sync_ps1(primary_dir, &failed_dir, &files, &status_path);
            let mut bytes = Vec::with_capacity(ps1.len() + 3);
            bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            bytes.extend_from_slice(ps1.as_bytes());
            if let Err(err) = fs::write(&script_path, bytes) {
                return MirrorSyncOutcome::Failed {
                    mirror_dir: failed_dir,
                    reason: format!("failed to write UAC sync script: {err}"),
                };
            }

            let launcher = build_uac_mirror_sync_launcher(&script_path);
            let cmd = CommandInvocation::new(
                "powershell.exe",
                [
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    launcher.as_str(),
                ],
            );
            let run_result = executor.run(&cmd);
            let _ = fs::remove_file(&script_path);
            let status_raw = fs::read_to_string(&status_path).ok();
            let _ = fs::remove_file(&status_path);

            match run_result {
                Ok(_) => {
                    let status = status_raw
                        .as_deref()
                        .map(|s| s.trim_start_matches('\u{feff}').trim())
                        .unwrap_or("");
                    if status == "OK" {
                        MirrorSyncOutcome::SyncedElevated {
                            mirror_dir: failed_dir,
                            files,
                        }
                    } else if status.is_empty() {
                        MirrorSyncOutcome::Failed {
                            mirror_dir: failed_dir,
                            reason: String::from(
                                "UAC elevation failed: elevated sync script did not report completion",
                            ),
                        }
                    } else {
                        MirrorSyncOutcome::Failed {
                            mirror_dir: failed_dir,
                            reason: format!("UAC elevation failed: {status}"),
                        }
                    }
                }
                Err(uac_err) => MirrorSyncOutcome::Failed {
                    mirror_dir: failed_dir,
                    reason: format!("UAC elevation failed: {uac_err}"),
                },
            }
        }
        other => other,
    }
}

#[cfg(target_os = "windows")]
fn can_delete_or_rename_file(path: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *mut c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            DELETE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return false;
    }
    unsafe {
        let _ = CloseHandle(handle);
    }
    true
}

#[cfg(not(target_os = "windows"))]
fn can_delete_or_rename_file(_path: &Path) -> bool {
    true
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".pengj-env-write-probe-{}", std::process::id()));
    let can_create = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    };
    if !can_create {
        return false;
    }

    for file_name in ["pengj-env.exe", "pengj-env-gui.exe"] {
        let candidate = dir.join(file_name);
        if candidate.is_file() && !can_delete_or_rename_file(&candidate) {
            return false;
        }
    }

    true
}

pub fn resolve_windows_writable_install_dir(
    current_install_dir: &Path,
    local_app_data: Option<&str>,
) -> PathBuf {
    resolve_windows_writable_install_dir_with_probe(
        current_install_dir,
        local_app_data,
        is_dir_writable,
        |dir| dir.join("pengj-env.exe").is_file(),
    )
}

fn resolve_windows_writable_install_dir_with_probe<W, E>(
    current_install_dir: &Path,
    local_app_data: Option<&str>,
    is_writable: W,
    has_cli_binary: E,
) -> PathBuf
where
    W: Fn(&Path) -> bool,
    E: Fn(&Path) -> bool,
{
    let current_norm = current_install_dir
        .to_string_lossy()
        .trim()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    let system_norm = WINDOWS_SYSTEM_BIN_DIR
        .trim()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();

    if current_norm != system_norm || is_writable(current_install_dir) {
        return current_install_dir.to_path_buf();
    }

    if let Some(user_dir) = resolve_windows_mirror_bin_dir(current_install_dir, local_app_data)
        && has_cli_binary(&user_dir)
        && is_writable(&user_dir)
    {
        return user_dir;
    }

    current_install_dir.to_path_buf()
}

fn is_access_denied_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if [
        "access is denied",
        "access denied",
        "permission denied",
        "requires elevation",
        "requires admin",
        "administrator",
        "not authorized",
        "error 5",
        "code=5",
        "exit code 5",
        "couldnotstopservice",
        "couldnotstartservice",
        "servicecommandexception",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }

    [
        "拒绝访问",
        "存取被拒",
        "没有权限",
        "权限不足",
        "需要提升",
        "管理员权限",
        "无法打开计算机",
        "無法開啟電腦",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

fn start_windows_agent_via_schtasks(executor: &dyn CommandExecutor) -> Result<(), String> {
    executor
        .run(&CommandInvocation::new(
            "schtasks.exe",
            ["/Run", "/TN", WINDOWS_AGENT_TASK_NAME],
        ))
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn wait_for_ipc_offline<F>(endpoint: &str, max_wait: Duration, send_ipc: &mut F)
where
    F: FnMut(&str, &IpcRequest) -> Result<IpcResponse, CoreError>,
{
    if max_wait.is_zero() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    while Instant::now() < deadline {
        if send_ipc(endpoint, &IpcRequest::Status).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn restart_windows_service(executor: &dyn CommandExecutor) -> ServiceRestartOutcome {
    let direct_script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Restart-Service -Name {WINDOWS_SERVICE_NAME} -Force"
    );
    let direct_cmd = CommandInvocation::new(
        "powershell.exe",
        [
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            direct_script.as_str(),
        ],
    );
    match executor.run(&direct_cmd) {
        Ok(_) => ServiceRestartOutcome::RestartedDirect,
        Err(err) => {
            let reason = err.to_string();
            if is_access_denied_error(&reason) {
                let uac_cmd = CommandInvocation::new(
                    "powershell.exe",
                    [
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        WINDOWS_UAC_RESTART_SERVICE_SCRIPT,
                    ],
                );
                match executor.run(&uac_cmd) {
                    Ok(_) => ServiceRestartOutcome::RestartedElevated,
                    Err(uac_err) => ServiceRestartOutcome::Failed {
                        reason: uac_err.to_string(),
                        elevation_attempted: true,
                    },
                }
            } else {
                ServiceRestartOutcome::Failed {
                    reason,
                    elevation_attempted: false,
                }
            }
        }
    }
}

pub fn finalize_zero_downtime_update(
    options: &UpdateFinalizeOptions,
    executor: &dyn CommandExecutor,
) -> UpdateFinalizeReport {
    finalize_zero_downtime_update_with_ipc(options, executor, send_ipc_request)
}

pub fn finalize_zero_downtime_update_with_ipc<F>(
    options: &UpdateFinalizeOptions,
    executor: &dyn CommandExecutor,
    mut send_ipc: F,
) -> UpdateFinalizeReport
where
    F: FnMut(&str, &IpcRequest) -> Result<IpcResponse, CoreError>,
{
    let mirror = if options.sync_mirror && options.platform == PlatformKind::Windows {
        match resolve_windows_mirror_bin_dir(
            &options.install_dir,
            options.local_app_data.as_deref(),
        ) {
            Some(mirror_dir) => {
                sync_windows_mirror_dir_with_executor(&options.install_dir, &mirror_dir, executor)
            }
            None => MirrorSyncOutcome::NotApplicable,
        }
    } else {
        MirrorSyncOutcome::NotApplicable
    };

    let agent_online = send_ipc(&options.agent_endpoint, &IpcRequest::Status).is_ok();
    let service_online = send_ipc(&options.service_endpoint, &IpcRequest::Status).is_ok();

    let agent = if !agent_online {
        AgentRestartOutcome::NotRunning
    } else if !options.restart {
        AgentRestartOutcome::SkippedNoRestart
    } else {
        match send_ipc(&options.agent_endpoint, &IpcRequest::ShutdownPreserve) {
            Ok(IpcResponse::Ack { .. }) => {
                if options.platform == PlatformKind::Windows {
                    wait_for_ipc_offline(
                        &options.agent_endpoint,
                        Duration::from_millis(options.ipc_offline_wait_ms),
                        &mut send_ipc,
                    );
                    match start_windows_agent_via_schtasks(executor) {
                        Ok(()) => AgentRestartOutcome::RestartedViaIpcAndSchtasks,
                        Err(start_error) => {
                            AgentRestartOutcome::RestartedViaIpcSchtasksFailed { start_error }
                        }
                    }
                } else {
                    AgentRestartOutcome::RestartedViaIpc
                }
            }
            Ok(IpcResponse::Error { code, message }) => {
                AgentRestartOutcome::AbortedPreserveFailed {
                    reason: format!("{code}: {message}"),
                }
            }
            Ok(_) => AgentRestartOutcome::AbortedPreserveFailed {
                reason: String::from("unexpected IPC response"),
            },
            Err(err) => AgentRestartOutcome::AbortedPreserveFailed {
                reason: err.to_string(),
            },
        }
    };

    let service = if !service_online {
        ServiceRestartOutcome::NotRunning
    } else if !options.restart {
        ServiceRestartOutcome::SkippedNoRestart
    } else if options.platform == PlatformKind::Windows {
        let marker_dir = options.system_state_dir.as_deref();
        if let Some(sys_state_dir) = marker_dir {
            let _ = write_preserve_marker(sys_state_dir, DEFAULT_PRESERVE_MARKER_TTL_MS);
        }
        let outcome = restart_windows_service(executor);
        if matches!(outcome, ServiceRestartOutcome::Failed { .. })
            && let Some(sys_state_dir) = marker_dir
        {
            clear_preserve_marker(sys_state_dir);
        }
        outcome
    } else {
        ServiceRestartOutcome::ManualRequired
    };

    UpdateFinalizeReport {
        mirror,
        agent,
        service,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::{
        AgentRestartOutcome, MirrorSyncOutcome, ServiceRestartOutcome, UpdateFinalizeOptions,
        finalize_zero_downtime_update_with_ipc, resolve_windows_mirror_bin_dir,
        resolve_windows_writable_install_dir_with_probe, restart_windows_service,
        sync_windows_mirror_dir, sync_windows_mirror_dir_with_runner,
    };
    use crate::bootstrap::{
        CommandExecutor, CommandInvocation, CommandOutput, WINDOWS_AGENT_TASK_NAME,
    };
    use crate::ipc::{IpcRequest, IpcResponse};
    use crate::runtime::consume_preserve_marker;
    use crate::{CoreError, PlatformKind};

    struct FakeExecutor {
        calls: Mutex<Vec<CommandInvocation>>,
        responses: Mutex<VecDeque<Result<(), String>>>,
    }

    impl FakeExecutor {
        fn new(responses: Vec<Result<(), &str>>) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(
                    responses
                        .into_iter()
                        .map(|r| r.map_err(String::from))
                        .collect(),
                ),
            }
        }

        fn recorded(&self) -> Vec<CommandInvocation> {
            self.calls.lock().expect("lock calls").clone()
        }
    }

    impl CommandExecutor for FakeExecutor {
        fn run(&self, cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
            self.calls.lock().expect("lock calls").push(cmd.clone());
            let next = self
                .responses
                .lock()
                .expect("lock responses")
                .pop_front()
                .unwrap_or(Ok(()));
            match next {
                Ok(()) => Ok(CommandOutput {
                    status_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }),
                Err(msg) => Err(CoreError::Process(msg)),
            }
        }
    }

    #[test]
    fn windows_mirror_dir_resolution_and_sync_prevent_drift() {
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"C:\ProgramData\pengj-env\bin"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            Some(PathBuf::from(r"C:\Users\demo\AppData\Local\pengj-env\bin"))
        );
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"c:\users\demo\appdata\local\pengj-env\bin\"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            Some(PathBuf::from(r"C:\ProgramData\pengj-env\bin"))
        );
        assert_eq!(
            resolve_windows_mirror_bin_dir(
                Path::new(r"D:\custom\bin"),
                Some(r"C:\Users\demo\AppData\Local"),
            ),
            None
        );

        let tmp = TempDir::new().expect("temp dir");
        let primary = tmp.path().join("primary");
        let mirror = tmp.path().join("mirror");
        fs::create_dir_all(&primary).expect("create primary");
        fs::write(primary.join("pengj-env.exe"), b"new-cli").expect("write new cli");
        fs::write(primary.join("pengj-env-gui.exe"), b"new-gui").expect("write new gui");

        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::SkippedMissing {
                mirror_dir: mirror.clone()
            }
        );

        fs::create_dir_all(&mirror).expect("create mirror");
        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::SkippedMissing {
                mirror_dir: mirror.clone()
            }
        );

        fs::write(mirror.join("pengj-env.exe"), b"old-cli").expect("write old cli");
        fs::write(mirror.join("pengj-env-gui.exe"), b"old-gui").expect("write old gui");
        assert_eq!(
            sync_windows_mirror_dir(&primary, &mirror),
            MirrorSyncOutcome::Synced {
                mirror_dir: mirror.clone(),
                files: vec![
                    String::from("pengj-env.exe"),
                    String::from("pengj-env-gui.exe"),
                ],
            }
        );
        assert_eq!(
            fs::read(mirror.join("pengj-env.exe")).expect("read synced cli"),
            b"new-cli"
        );
        assert_eq!(
            fs::read(mirror.join("pengj-env-gui.exe")).expect("read synced gui"),
            b"new-gui"
        );
    }

    #[test]
    fn windows_service_restart_handles_direct_and_uac_fallback() {
        let direct_exec = FakeExecutor::new(vec![Ok(())]);
        assert_eq!(
            restart_windows_service(&direct_exec),
            ServiceRestartOutcome::RestartedDirect
        );
        assert_eq!(direct_exec.recorded().len(), 1);

        let uac_ok_exec = FakeExecutor::new(vec![Err("Access is denied"), Ok(())]);
        assert_eq!(
            restart_windows_service(&uac_ok_exec),
            ServiceRestartOutcome::RestartedElevated
        );
        let calls = uac_ok_exec.recorded();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].args.iter().any(|a| a.contains("-Verb RunAs")));

        let uac_cancel_exec = FakeExecutor::new(vec![
            Err("permission denied"),
            Err("The operation was canceled by the user"),
        ]);
        assert_eq!(
            restart_windows_service(&uac_cancel_exec),
            ServiceRestartOutcome::Failed {
                reason: String::from("process error: The operation was canceled by the user"),
                elevation_attempted: true,
            }
        );

        let other_err_exec = FakeExecutor::new(vec![Err("service does not exist")]);
        assert_eq!(
            restart_windows_service(&other_err_exec),
            ServiceRestartOutcome::Failed {
                reason: String::from("process error: service does not exist"),
                elevation_attempted: false,
            }
        );
        assert_eq!(other_err_exec.recorded().len(), 1);

        let missing_svc_exec = FakeExecutor::new(vec![Err(
            "FullyQualifiedErrorId : NoServiceFoundForGivenName,Microsoft.PowerShell.Commands.RestartServiceCommand",
        )]);
        assert_eq!(
            restart_windows_service(&missing_svc_exec),
            ServiceRestartOutcome::Failed {
                reason: String::from(
                    "process error: FullyQualifiedErrorId : NoServiceFoundForGivenName,Microsoft.PowerShell.Commands.RestartServiceCommand"
                ),
                elevation_attempted: false,
            }
        );
        assert_eq!(missing_svc_exec.recorded().len(), 1);

        let localized_ps_exec = FakeExecutor::new(vec![
            Err(
                "Restart-Service : \u{FFFD}\u{FFFD} pengj-env\n+ CategoryInfo : CloseError: (ServiceController) [Restart-Service], ServiceCommandException\n+ FullyQualifiedErrorId : CouldNotStopService,Microsoft.PowerShell.Commands.RestartServiceCommand",
            ),
            Ok(()),
        ]);
        assert_eq!(
            restart_windows_service(&localized_ps_exec),
            ServiceRestartOutcome::RestartedElevated
        );
        assert_eq!(localized_ps_exec.recorded().len(), 2);

        let zh_utf8_exec = FakeExecutor::new(vec![
            Err("无法打开计算机\".\"上的 pengj-env 服务：拒绝访问"),
            Ok(()),
        ]);
        assert_eq!(
            restart_windows_service(&zh_utf8_exec),
            ServiceRestartOutcome::RestartedElevated
        );
        assert_eq!(zh_utf8_exec.recorded().len(), 2);
    }

    #[test]
    fn preserve_shutdown_failure_never_falls_back_to_shutdown_or_schtasks_end() {
        let exec = FakeExecutor::new(vec![]);
        let mut sent_requests = Vec::new();
        let opts = UpdateFinalizeOptions {
            install_dir: PathBuf::from(r"D:\custom\bin"),
            restart: true,
            sync_mirror: true,
            agent_endpoint: String::from("agent-ep"),
            service_endpoint: String::from("service-ep"),
            platform: PlatformKind::Windows,
            local_app_data: None,
            system_state_dir: None,
            ipc_offline_wait_ms: 0,
        };

        let report = finalize_zero_downtime_update_with_ipc(&opts, &exec, |ep, req| {
            sent_requests.push((ep.to_string(), req.clone()));
            match (ep, req) {
                ("agent-ep", IpcRequest::Status) => Ok(IpcResponse::Ack {
                    message: String::from("online"),
                }),
                ("agent-ep", IpcRequest::ShutdownPreserve) => Ok(IpcResponse::Error {
                    code: String::from("busy"),
                    message: String::from("cannot detach"),
                }),
                _ => Err(CoreError::Process(String::from("offline"))),
            }
        });

        assert_eq!(
            report.agent,
            AgentRestartOutcome::AbortedPreserveFailed {
                reason: String::from("busy: cannot detach"),
            }
        );
        assert!(report.has_warnings());
        assert!(
            sent_requests
                .iter()
                .all(|(_, req)| !matches!(req, IpcRequest::Shutdown))
        );
        assert!(exec.recorded().is_empty());
        let formatted = report.format_lines().join("\n");
        assert!(formatted.contains("aborted restart to protect running daemons"));
    }

    #[test]
    fn windows_finalize_restarts_agent_via_preserve_and_schtasks_run_and_writes_service_marker() {
        let tmp = TempDir::new().expect("temp dir");
        let sys_state = tmp.path().join("sys-state");
        fs::create_dir_all(&sys_state).expect("create sys state");

        let exec = FakeExecutor::new(vec![Ok(()), Err("Access is denied"), Ok(())]);
        let opts = UpdateFinalizeOptions {
            install_dir: PathBuf::from(r"D:\custom\bin"),
            restart: true,
            sync_mirror: false,
            agent_endpoint: String::from("agent-ep"),
            service_endpoint: String::from("service-ep"),
            platform: PlatformKind::Windows,
            local_app_data: None,
            system_state_dir: Some(sys_state.clone()),
            ipc_offline_wait_ms: 0,
        };

        let report =
            finalize_zero_downtime_update_with_ipc(&opts, &exec, |ep, req| match (ep, req) {
                ("agent-ep", IpcRequest::Status) => Ok(IpcResponse::Ack {
                    message: String::from("online"),
                }),
                ("agent-ep", IpcRequest::ShutdownPreserve) => Ok(IpcResponse::Ack {
                    message: String::from("preserving"),
                }),
                ("service-ep", IpcRequest::Status) => Ok(IpcResponse::Ack {
                    message: String::from("service online"),
                }),
                _ => Err(CoreError::Process(String::from("unexpected"))),
            });

        assert_eq!(
            report.agent,
            AgentRestartOutcome::RestartedViaIpcAndSchtasks
        );
        assert_eq!(report.service, ServiceRestartOutcome::RestartedElevated);
        assert!(!report.has_warnings());
        assert!(consume_preserve_marker(&sys_state));

        let calls = exec.recorded();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].program, "schtasks.exe");
        assert_eq!(calls[0].args, vec!["/Run", "/TN", WINDOWS_AGENT_TASK_NAME]);
        assert_eq!(calls[1].program, "powershell.exe");
        assert_eq!(calls[2].program, "powershell.exe");
    }

    struct CallbackExecutor<F> {
        calls: std::sync::Mutex<Vec<CommandInvocation>>,
        handler: F,
    }

    impl<F> CallbackExecutor<F>
    where
        F: Fn(&CommandInvocation) -> Result<(), CoreError> + Send + Sync,
    {
        fn new(handler: F) -> Self {
            Self {
                calls: std::sync::Mutex::new(Vec::new()),
                handler,
            }
        }

        fn recorded(&self) -> Vec<CommandInvocation> {
            self.calls.lock().expect("lock calls").clone()
        }
    }

    impl<F> CommandExecutor for CallbackExecutor<F>
    where
        F: Fn(&CommandInvocation) -> Result<(), CoreError> + Send + Sync,
    {
        fn run(&self, invocation: &CommandInvocation) -> Result<CommandOutput, CoreError> {
            self.calls
                .lock()
                .expect("lock calls")
                .push(invocation.clone());
            (self.handler)(invocation)?;
            Ok(CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn windows_mirror_sync_falls_back_to_uac_on_access_denied() {
        let tmp = TempDir::new().expect("temp dir");
        let primary = tmp.path().join("primary");
        let mirror = tmp.path().join("mirror");
        let scripts = tmp.path().join("scripts");
        fs::create_dir_all(&primary).expect("create primary");
        fs::create_dir_all(&scripts).expect("create scripts");
        fs::write(primary.join("pengj-env.exe"), b"new-cli").expect("write cli");
        fs::write(primary.join("pengj-env-gui.exe"), b"new-gui").expect("write gui");

        let scripts_for_cb = scripts.clone();
        let ok_exec = CallbackExecutor::new(move |inv| {
            let cmd = inv.args.last().expect("command arg");
            assert!(cmd.contains("-Verb RunAs"));
            assert!(cmd.contains("-ExecutionPolicy Bypass -File"));
            let ps1 = fs::read_dir(&scripts_for_cb)
                .expect("read scripts dir")
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("ps1"))
                .expect("ps1 file written");
            let content = fs::read_to_string(&ps1).expect("read ps1");
            assert!(content.starts_with('\u{feff}'));
            assert!(content.contains("pengj-env.exe"));
            assert!(content.contains("pengj-env-gui.exe"));
            let status_path = ps1.with_extension("status");
            fs::write(status_path, "\u{feff}OK\r\n").expect("write status");
            Ok(())
        });

        let outcome = sync_windows_mirror_dir_with_runner(
            &primary,
            &mirror,
            &scripts,
            |_, m| MirrorSyncOutcome::Failed {
                mirror_dir: m.to_path_buf(),
                reason: String::from("failed to overwrite pengj-env.exe: 拒绝访问。 (os error 5)"),
            },
            &ok_exec,
        );
        assert_eq!(
            outcome,
            MirrorSyncOutcome::SyncedElevated {
                mirror_dir: mirror.clone(),
                files: vec![
                    String::from("pengj-env.exe"),
                    String::from("pengj-env-gui.exe"),
                ],
            }
        );
        let calls = ok_exec.recorded();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].program, "powershell.exe");

        let fail_exec = FakeExecutor::new(vec![Err("The operation was canceled by the user")]);
        let failed = sync_windows_mirror_dir_with_runner(
            &primary,
            &mirror,
            &scripts,
            |_, m| MirrorSyncOutcome::Failed {
                mirror_dir: m.to_path_buf(),
                reason: String::from("Access is denied (os error 5)"),
            },
            &fail_exec,
        );
        assert_eq!(
            failed,
            MirrorSyncOutcome::Failed {
                mirror_dir: mirror.clone(),
                reason: String::from(
                    "UAC elevation failed: process error: The operation was canceled by the user"
                ),
            }
        );

        let silent_fail_exec = FakeExecutor::new(vec![Ok(())]);
        let silent_failed = sync_windows_mirror_dir_with_runner(
            &primary,
            &mirror,
            &scripts,
            |_, m| MirrorSyncOutcome::Failed {
                mirror_dir: m.to_path_buf(),
                reason: String::from("Access is denied (os error 5)"),
            },
            &silent_fail_exec,
        );
        assert_eq!(
            silent_failed,
            MirrorSyncOutcome::Failed {
                mirror_dir: mirror,
                reason: String::from(
                    "UAC elevation failed: elevated sync script did not report completion"
                ),
            }
        );
    }

    #[test]
    fn windows_writable_install_dir_redirects_readonly_system_dir_to_user_mirror() {
        let system_dir = Path::new(r"C:\ProgramData\pengj-env\bin");
        let user_dir = PathBuf::from(r"C:\Users\demo\AppData\Local\pengj-env\bin");

        let redirected = resolve_windows_writable_install_dir_with_probe(
            system_dir,
            Some(r"C:\Users\demo\AppData\Local"),
            |p| p == user_dir,
            |p| p == user_dir,
        );
        assert_eq!(redirected, user_dir);

        let kept_when_admin = resolve_windows_writable_install_dir_with_probe(
            system_dir,
            Some(r"C:\Users\demo\AppData\Local"),
            |_| true,
            |_| true,
        );
        assert_eq!(kept_when_admin, system_dir);

        let kept_when_no_user_binary = resolve_windows_writable_install_dir_with_probe(
            system_dir,
            Some(r"C:\Users\demo\AppData\Local"),
            |p| p == user_dir,
            |_| false,
        );
        assert_eq!(kept_when_no_user_binary, system_dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_delete_probe_distinguishes_replaceable_and_protected_binaries() {
        use super::{can_delete_or_rename_file, is_dir_writable};

        let current_exe = std::env::current_exe().expect("current exe");
        assert!(can_delete_or_rename_file(&current_exe));

        let protected_exe = Path::new(r"C:\Windows\System32\cmd.exe");
        if protected_exe.is_file() {
            assert!(!can_delete_or_rename_file(protected_exe));
        }

        let tmp = TempDir::new().expect("temp dir");
        fs::write(tmp.path().join("pengj-env.exe"), b"cli").expect("write cli");
        fs::write(tmp.path().join("pengj-env-gui.exe"), b"gui").expect("write gui");
        assert!(is_dir_writable(tmp.path()));
    }
}
