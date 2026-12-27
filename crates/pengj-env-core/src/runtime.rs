use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{LoadContext, LoadedConfig, load_from_dirs, resolve_host_overlay_dir};
use crate::supervisor::{
    HostProcessProbe, Supervisor, SystemClock, SystemProcessSpawner, TaskSnapshot,
    TcpReadinessChecker,
};
use crate::{CoreError, RuntimeScope};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct FileStamp {
    relative_path: String,
    len: u64,
    modified_nanos: u128,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigDirDigest {
    entries: Vec<FileStamp>,
}

impl ConfigDirDigest {
    pub fn scan(config_dir: &Path) -> Result<Self, CoreError> {
        Self::scan_with_system_dir(config_dir, None)
    }

    pub fn scan_with_system_dir(
        config_dir: &Path,
        system_only_dir: Option<&Path>,
    ) -> Result<Self, CoreError> {
        let mut entries = Vec::new();
        collect_dir_stamps(config_dir, "", true, &mut entries)?;
        if let Some(sys_dir) = system_only_dir {
            collect_dir_stamps(sys_dir, "system/", false, &mut entries)?;
        }
        entries.sort();
        Ok(Self { entries })
    }

    pub fn scan_for_context(
        ctx: &LoadContext,
        system_only_dir: Option<&Path>,
    ) -> Result<Self, CoreError> {
        let mut entries = Vec::new();
        collect_dir_stamps(&ctx.config_dir, "", true, &mut entries)?;
        if let Some(host_dir) = resolve_host_overlay_dir(&ctx.config_dir, &ctx.hostname) {
            collect_dir_stamps(&host_dir, "host/", true, &mut entries)?;
        }
        if let Some(sys_dir) = system_only_dir {
            collect_dir_stamps(sys_dir, "system/", false, &mut entries)?;
        }
        entries.sort();
        Ok(Self { entries })
    }

    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn collect_dir_stamps(
    config_dir: &Path,
    prefix: &str,
    include_local: bool,
    out: &mut Vec<FileStamp>,
) -> Result<(), CoreError> {
    collect_file_stamp(config_dir, "config.toml", prefix, out)?;
    if include_local {
        collect_file_stamp(config_dir, "local.toml", prefix, out)?;
    }

    let fragments_dir = config_dir.join("config.d");
    if fragments_dir.is_dir() {
        for entry in fs::read_dir(&fragments_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
                let rel = format!("{prefix}config.d/{}", entry.file_name().to_string_lossy());
                if let Some(stamp) = build_file_stamp(&path, rel)? {
                    out.push(stamp);
                }
            }
        }
    }
    Ok(())
}

fn collect_file_stamp(
    config_dir: &Path,
    relative_name: &str,
    prefix: &str,
    out: &mut Vec<FileStamp>,
) -> Result<(), CoreError> {
    let path = config_dir.join(relative_name);
    let label = if prefix.is_empty() {
        relative_name.to_string()
    } else {
        format!("{prefix}{relative_name}")
    };
    if path.is_file()
        && let Some(stamp) = build_file_stamp(&path, label)?
    {
        out.push(stamp);
    }
    Ok(())
}

fn build_file_stamp(path: &Path, relative_path: String) -> Result<Option<FileStamp>, CoreError> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::Io(err)),
    };
    let modified_nanos = meta
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(Some(FileStamp {
        relative_path,
        len: meta.len(),
        modified_nanos,
    }))
}

pub type HostSupervisor =
    Supervisor<SystemClock, SystemProcessSpawner, HostProcessProbe, TcpReadinessChecker>;

pub struct AgentRuntime {
    ctx: LoadContext,
    system_only_dir: Option<PathBuf>,
    state_dir: PathBuf,
    supervisor: HostSupervisor,
    active_config: LoadedConfig,
    last_digest: ConfigDirDigest,
}

impl AgentRuntime {
    pub fn new(ctx: LoadContext, state_dir: PathBuf) -> Result<Self, CoreError> {
        Self::with_scope_and_system_dir(ctx, None, state_dir, RuntimeScope::User)
    }

    pub fn new_system(
        ctx: LoadContext,
        system_only_dir: Option<PathBuf>,
        state_dir: PathBuf,
    ) -> Result<Self, CoreError> {
        Self::with_scope_and_system_dir(ctx, system_only_dir, state_dir, RuntimeScope::System)
    }

    pub fn with_scope(
        ctx: LoadContext,
        state_dir: PathBuf,
        scope: RuntimeScope,
    ) -> Result<Self, CoreError> {
        Self::with_scope_and_system_dir(ctx, None, state_dir, scope)
    }

    fn with_scope_and_system_dir(
        ctx: LoadContext,
        system_only_dir: Option<PathBuf>,
        state_dir: PathBuf,
        scope: RuntimeScope,
    ) -> Result<Self, CoreError> {
        let active_config = load_from_dirs(&ctx, system_only_dir.as_deref())?;
        let last_digest = ConfigDirDigest::scan_for_context(&ctx, system_only_dir.as_deref())?;
        let log_dir = state_dir.join("logs");
        let scope_slug = match scope {
            RuntimeScope::System => "system",
            RuntimeScope::User => "user",
        };
        let daemon_state_file = state_dir.join(format!("daemons-{scope_slug}.json"));

        let mut supervisor = Supervisor::new(
            scope,
            SystemClock,
            SystemProcessSpawner::with_log_and_state_dir(log_dir.clone(), state_dir.clone()),
            HostProcessProbe,
            TcpReadinessChecker,
        )
        .with_log_dir(log_dir)
        .with_state_file(daemon_state_file);
        supervisor.reconcile(&active_config)?;
        let _ = supervisor.adopt_persisted_daemons();

        Ok(Self {
            ctx,
            system_only_dir,
            state_dir,
            supervisor,
            active_config,
            last_digest,
        })
    }

    pub fn reconcile_from_disk(&mut self) -> Result<bool, CoreError> {
        let current_digest =
            ConfigDirDigest::scan_for_context(&self.ctx, self.system_only_dir.as_deref())?;
        if current_digest == self.last_digest {
            return Ok(false);
        }

        let new_config = load_from_dirs(&self.ctx, self.system_only_dir.as_deref())?;
        self.supervisor.reconcile(&new_config)?;
        self.active_config = new_config;
        self.last_digest = current_digest;
        Ok(true)
    }

    pub fn step(&mut self) -> Result<(), CoreError> {
        let reload_result = self.reconcile_from_disk();
        self.supervisor.tick()?;
        reload_result.map(|_| ())
    }

    pub fn run_until(
        &mut self,
        stop: Arc<AtomicBool>,
        interval: Duration,
    ) -> Result<(), CoreError> {
        while !stop.load(Ordering::SeqCst) {
            let _ = self.reconcile_from_disk();
            self.supervisor.tick()?;
            if stop.load(Ordering::SeqCst) {
                break;
            }
            if !interval.is_zero() {
                thread::sleep(interval);
            }
        }
        self.detach_daemons()?;
        Ok(())
    }

    pub fn detach_daemons(&mut self) -> Result<(), CoreError> {
        self.supervisor.detach_daemons()
    }

    pub fn shutdown_daemons(&mut self) -> Result<(), CoreError> {
        self.supervisor.shutdown_daemons()
    }

    pub fn snapshots(&self) -> Vec<TaskSnapshot> {
        self.supervisor.snapshots()
    }

    pub fn restart_task(&mut self, name: &str) -> Result<(), CoreError> {
        self.supervisor.restart_task(name)
    }

    pub fn stop_task(&mut self, name: &str) -> Result<(), CoreError> {
        self.supervisor.stop_task(name)
    }

    pub fn active_config(&self) -> &LoadedConfig {
        &self.active_config
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn into_handle(self) -> RuntimeHandle {
        RuntimeHandle::new(self)
    }
}

const PRESERVE_MARKER_FILE: &str = "preserve-daemons.marker";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreserveMarker {
    created_at_ms: u64,
    ttl_ms: u64,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn write_preserve_marker(state_dir: &Path, ttl_ms: u64) -> Result<(), CoreError> {
    fs::create_dir_all(state_dir)?;
    let path = state_dir.join(PRESERVE_MARKER_FILE);
    let tmp = state_dir.join("preserve-daemons.marker.tmp");
    let payload = PreserveMarker {
        created_at_ms: now_epoch_ms(),
        ttl_ms,
    };
    fs::write(&tmp, serde_json::to_string(&payload)?)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn consume_preserve_marker(state_dir: &Path) -> bool {
    let path = state_dir.join(PRESERVE_MARKER_FILE);
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let _ = fs::remove_file(&path);
    let Ok(marker) = serde_json::from_str::<PreserveMarker>(&raw) else {
        return false;
    };
    let now = now_epoch_ms();
    now.saturating_sub(marker.created_at_ms) <= marker.ttl_ms
}

pub fn clear_preserve_marker(state_dir: &Path) {
    let path = state_dir.join(PRESERVE_MARKER_FILE);
    let _ = fs::remove_file(path);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeExitMode {
    DetachDaemons,
    TerminateDaemons,
}

#[derive(Clone)]
pub struct RuntimeHandle {
    inner: Arc<Mutex<AgentRuntime>>,
    preserve_on_shutdown: Arc<AtomicBool>,
}

impl RuntimeHandle {
    pub fn new(runtime: AgentRuntime) -> Self {
        Self {
            inner: Arc::new(Mutex::new(runtime)),
            preserve_on_shutdown: Arc::new(AtomicBool::new(true)),
        }
    }

    pub fn set_preserve_on_shutdown(&self, preserve: bool) {
        self.preserve_on_shutdown.store(preserve, Ordering::SeqCst);
    }

    pub fn take_preserve_on_shutdown(&self) -> bool {
        self.preserve_on_shutdown.swap(true, Ordering::SeqCst)
    }

    pub fn finalize_shutdown(&self, os_shutdown: bool) -> Result<RuntimeExitMode, CoreError> {
        let state_dir = self.state_dir()?;
        if os_shutdown {
            clear_preserve_marker(&state_dir);
            self.shutdown_daemons()?;
            return Ok(RuntimeExitMode::TerminateDaemons);
        }
        let preserve_ipc = self.take_preserve_on_shutdown();
        if preserve_ipc {
            let _ = consume_preserve_marker(&state_dir);
            self.detach_daemons()?;
            Ok(RuntimeExitMode::DetachDaemons)
        } else {
            clear_preserve_marker(&state_dir);
            self.shutdown_daemons()?;
            Ok(RuntimeExitMode::TerminateDaemons)
        }
    }

    pub fn snapshots(&self) -> Result<Vec<TaskSnapshot>, CoreError> {
        let guard = self.lock_runtime()?;
        Ok(guard.snapshots())
    }

    pub fn restart_task(&self, name: &str) -> Result<(), CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.restart_task(name)
    }

    pub fn stop_task(&self, name: &str) -> Result<(), CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.stop_task(name)
    }

    pub fn reconcile_from_disk(&self) -> Result<bool, CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.reconcile_from_disk()
    }

    pub fn step(&self) -> Result<(), CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.step()
    }

    pub fn shutdown_daemons(&self) -> Result<(), CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.supervisor.shutdown_daemons()
    }

    pub fn detach_daemons(&self) -> Result<(), CoreError> {
        let mut guard = self.lock_runtime()?;
        guard.supervisor.detach_daemons()
    }

    pub fn active_config(&self) -> Result<LoadedConfig, CoreError> {
        let guard = self.lock_runtime()?;
        Ok(guard.active_config().clone())
    }

    pub fn state_dir(&self) -> Result<PathBuf, CoreError> {
        let guard = self.lock_runtime()?;
        Ok(guard.state_dir().to_path_buf())
    }

    fn lock_runtime(&self) -> Result<std::sync::MutexGuard<'_, AgentRuntime>, CoreError> {
        self.inner
            .lock()
            .map_err(|_| CoreError::Process(String::from("runtime handle lock poisoned")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use tempfile::TempDir;

    use crate::log_rotator::read_tail_lines;
    use crate::supervisor::{ProcessProbe, ProcessSpawner};
    use crate::{ManagedTask, PlatformKind, TaskKind};

    fn test_load_context(config_dir: PathBuf, data_dir: PathBuf) -> LoadContext {
        LoadContext {
            platform: PlatformKind::Linux,
            hostname: String::from("example-host"),
            username: String::from("example-user"),
            env_vars: BTreeMap::new(),
            extra_profiles: Vec::new(),
            config_dir,
            data_dir: data_dir.clone(),
            home_dir: data_dir,
        }
    }

    #[test]
    fn config_dir_digest_detects_fragment_add_and_modify() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path();

        fs::write(cfg_dir.join("config.toml"), "tasks = []\n").expect("write config.toml");
        let digest_initial = ConfigDirDigest::scan(cfg_dir).expect("scan initial");
        assert_eq!(digest_initial.file_count(), 1);

        let frag_dir = cfg_dir.join("config.d");
        fs::create_dir_all(&frag_dir).expect("create config.d");
        let frag_path = frag_dir.join("10-example.toml");
        fs::write(
            &frag_path,
            "[[tasks]]\nname = \"example-app\"\ncommand = \"example-app\"\n",
        )
        .expect("write fragment");

        let digest_added = ConfigDirDigest::scan(cfg_dir).expect("scan after add");
        assert_eq!(digest_added.file_count(), 2);
        assert_ne!(digest_initial, digest_added);

        fs::write(
            &frag_path,
            "[[tasks]]\nname = \"example-app\"\ncommand = \"example-app\"\nargs = [\"--quiet\"]\n",
        )
        .expect("modify fragment");
        let digest_modified = ConfigDirDigest::scan(cfg_dir).expect("scan after modify");
        assert_ne!(digest_added, digest_modified);

        let digest_stable = ConfigDirDigest::scan(cfg_dir).expect("scan stable");
        assert_eq!(digest_modified, digest_stable);
    }

    #[test]
    fn agent_runtime_hot_reloads_and_preserves_old_config_on_invalid_toml() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");

        let main_cfg = cfg_dir.join("config.toml");
        fs::write(
            &main_cfg,
            r#"
[[tasks]]
name = "example-app"
command = "example-app"
kind = "gui_app"
"#,
        )
        .expect("write initial config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let mut runtime = AgentRuntime::new(ctx, state_dir).expect("create runtime");
        assert_eq!(runtime.active_config().tasks.len(), 1);
        assert_eq!(runtime.snapshots().len(), 1);
        assert_eq!(runtime.snapshots()[0].name, "example-app");

        assert!(!runtime.reconcile_from_disk().expect("noop reconcile"));

        fs::write(
            &main_cfg,
            r#"
[[tasks]]
name = "example-app"
command = "example-app"
kind = "gui_app"

[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
"#,
        )
        .expect("update config");

        assert!(runtime.reconcile_from_disk().expect("hot reload"));
        assert_eq!(runtime.active_config().tasks.len(), 2);
        assert_eq!(runtime.snapshots().len(), 2);

        fs::write(&main_cfg, "[[tasks\ninvalid_toml = [1, 2").expect("write invalid toml");
        assert!(runtime.reconcile_from_disk().is_err());
        assert_eq!(runtime.active_config().tasks.len(), 2);
        assert_eq!(runtime.snapshots().len(), 2);
    }

    #[test]
    fn system_runtime_loads_and_hot_reloads_system_only_dir() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let sys_dir = tmp.path().join("system");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::create_dir_all(&sys_dir).expect("create system dir");

        fs::write(
            cfg_dir.join("config.toml"),
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
scope = "system"
"#,
        )
        .expect("write user config");

        let sys_cfg = sys_dir.join("config.toml");
        fs::write(
            &sys_cfg,
            r#"
[[tasks]]
name = "example-admin"
command = "example-admin"
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#,
        )
        .expect("write system config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let mut runtime =
            AgentRuntime::new_system(ctx, Some(sys_dir), state_dir).expect("create system runtime");

        let admin = runtime
            .active_config()
            .find_task("example-admin")
            .expect("system task loaded");
        assert!(admin.from_system_only_dir);
        let daemon = runtime
            .active_config()
            .find_task("example-daemon")
            .expect("user dir task loaded");
        assert!(!daemon.from_system_only_dir);

        fs::write(
            &sys_cfg,
            r#"
[[tasks]]
name = "example-admin"
command = "example-admin"
args = ["--check"]
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#,
        )
        .expect("update system config");

        assert!(runtime.reconcile_from_disk().expect("reload system dir"));
        let updated = runtime
            .active_config()
            .find_task("example-admin")
            .expect("updated system task");
        assert_eq!(updated.args, vec![String::from("--check")]);
        assert!(updated.from_system_only_dir);
    }

    #[test]
    fn system_process_spawner_pumps_output_to_rotating_log() {
        let tmp = TempDir::new().expect("create temp dir");
        let log_dir = tmp.path().join("logs");
        let spawner = SystemProcessSpawner::with_log_dir(log_dir.clone());

        #[cfg(target_os = "windows")]
        let task = {
            let mut t = ManagedTask::new("example-daemon", "cmd", TaskKind::OneshotScript);
            t.args = vec![String::from("/C"), String::from("echo hello-runtime")];
            t
        };
        #[cfg(not(target_os = "windows"))]
        let task = {
            let mut t = ManagedTask::new("example-daemon", "sh", TaskKind::OneshotScript);
            t.args = vec![String::from("-c"), String::from("echo hello-runtime")];
            t
        };

        let mut child = spawner.spawn(&task).expect("spawn short command");

        let mut exited = None;
        for _ in 0..100 {
            if let Some(outcome) = child.try_wait().expect("try_wait") {
                exited = Some(outcome);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let outcome = exited.expect("short command should exit");
        assert!(outcome.success);

        let log_path = log_dir.join("example-daemon.log");
        let mut matched = false;
        for _ in 0..100 {
            let lines = read_tail_lines(&log_path, 20).expect("read tail lines");
            if lines
                .iter()
                .any(|line| line.contains("[stdout]") && line.contains("hello-runtime"))
            {
                matched = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            matched,
            "expected stdout log line containing `hello-runtime` in {}",
            log_path.display()
        );
    }

    #[test]
    fn host_process_probe_runs_without_panicking() {
        let probe = HostProcessProbe;
        let nonexistent = ManagedTask::new(
            "example-app",
            "/nonexistent/example-app-not-running",
            TaskKind::GuiApp,
        );
        let _ = probe.is_running(&nonexistent);

        let empty_cmd = ManagedTask::new("example-empty", "", TaskKind::GuiApp);
        assert!(!probe.is_running(&empty_cmd));
    }

    #[test]
    fn preserve_marker_write_consume_and_clear_lifecycle() {
        let tmp = TempDir::new().expect("create temp dir");
        assert!(!consume_preserve_marker(tmp.path()));

        write_preserve_marker(tmp.path(), 60_000).expect("write marker");
        assert!(consume_preserve_marker(tmp.path()));
        assert!(!consume_preserve_marker(tmp.path()));

        write_preserve_marker(tmp.path(), 60_000).expect("write marker again");
        clear_preserve_marker(tmp.path());
        assert!(!consume_preserve_marker(tmp.path()));
    }

    #[test]
    fn config_dir_digest_detects_host_overlay_changes() {
        let tmp = TempDir::new().expect("create temp dir");
        let host_dir = tmp.path().join("hosts").join("workstation-a");
        fs::create_dir_all(&host_dir).expect("create host dir");
        let host_local = host_dir.join("local.toml");
        fs::write(&host_local, "[vars]\nFOO = \"v1\"\n").expect("write v1");

        let ctx = LoadContext {
            platform: PlatformKind::Linux,
            hostname: String::from("workstation-a"),
            username: String::from("tester"),
            env_vars: BTreeMap::new(),
            extra_profiles: Vec::new(),
            config_dir: tmp.path().to_path_buf(),
            data_dir: tmp.path().to_path_buf(),
            home_dir: tmp.path().to_path_buf(),
        };
        let d1 = ConfigDirDigest::scan_for_context(&ctx, None).expect("scan d1");
        fs::write(&host_local, "[vars]\nFOO = \"version-two\"\n").expect("write v2");
        let d2 = ConfigDirDigest::scan_for_context(&ctx, None).expect("scan d2");
        assert_ne!(d1, d2);
    }

    #[test]
    fn runtime_handle_defaults_to_detach_and_terminates_only_on_explicit_or_os_shutdown() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::write(cfg_dir.join("config.toml"), "tasks = []\n").expect("write config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir.clone())
            .expect("create runtime")
            .into_handle();

        assert_eq!(
            handle.finalize_shutdown(false).expect("default exit"),
            RuntimeExitMode::DetachDaemons
        );
        assert!(state_dir.join("daemons-user.json").exists());

        handle.set_preserve_on_shutdown(false);
        assert_eq!(
            handle.finalize_shutdown(false).expect("explicit shutdown"),
            RuntimeExitMode::TerminateDaemons
        );
        assert!(!state_dir.join("daemons-user.json").exists());

        assert_eq!(
            handle
                .finalize_shutdown(false)
                .expect("subsequent default exit"),
            RuntimeExitMode::DetachDaemons
        );
        assert!(state_dir.join("daemons-user.json").exists());

        write_preserve_marker(&state_dir, 60_000).expect("write marker");
        assert_eq!(
            handle.finalize_shutdown(true).expect("os shutdown"),
            RuntimeExitMode::TerminateDaemons
        );
        assert!(!state_dir.join("daemons-user.json").exists());
        assert!(!consume_preserve_marker(&state_dir));
    }

    #[test]
    fn agent_runtime_run_until_detaches_and_persists_state_on_exit() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::write(cfg_dir.join("config.toml"), "tasks = []\n").expect("write config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let mut runtime = AgentRuntime::new(ctx, state_dir.clone()).expect("create runtime");
        let stop = Arc::new(AtomicBool::new(true));
        runtime
            .run_until(stop, Duration::from_millis(1))
            .expect("run_until exits cleanly");
        assert!(state_dir.join("daemons-user.json").exists());
    }
}
