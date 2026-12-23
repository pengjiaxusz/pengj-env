//! 进程守护状态机与 OS 副作用抽象层（M2 + ADR-0005）。
//!
//! 所有外部副作用（时钟、进程拉起、已有进程探测、就绪探测）均通过 trait 注入，
//! 保证退避、熔断、差异收敛与防重逻辑可在 CI 中毫秒级确定性验证。

use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::LoadedConfig;
use crate::log_rotator::RotatingLogWriter;
use crate::{CoreError, ManagedTask, ReadinessProbe, RuntimeScope, TaskFingerprint, TaskKind};

/// 可替换时钟抽象（生产用系统单调/纪元毫秒，测试用确定性虚拟时钟）。
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// 生产环境系统时钟。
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

/// 进程退出结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitOutcome {
    pub code: Option<i32>,
    pub success: bool,
}

/// 受管子进程句柄抽象。
pub trait ManagedChild: Send {
    fn pid(&self) -> u32;
    fn try_wait(&mut self) -> Result<Option<ExitOutcome>, CoreError>;
    fn terminate(&mut self) -> Result<(), CoreError>;
}

/// 子进程启动器抽象。
pub trait ProcessSpawner: Send + Sync {
    fn spawn(&self, task: &ManagedTask) -> Result<Box<dyn ManagedChild>, CoreError>;
}

/// 已有进程探测器抽象（用于 `GuiApp` 的 `if_not_running` 判重）。
pub trait ProcessProbe: Send + Sync {
    fn is_running(&self, task: &ManagedTask) -> bool;
}

/// 默认无操作进程探测器（始终视为未运行）。
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopProcessProbe;

impl ProcessProbe for NoopProcessProbe {
    fn is_running(&self, _task: &ManagedTask) -> bool {
        false
    }
}

/// 宿主操作系统进程探测器（Linux 扫描 `/proc/<pid>/comm`，Windows 调用无窗 `tasklist.exe`）。
#[derive(Debug, Default, Clone, Copy)]
pub struct HostProcessProbe;

impl ProcessProbe for HostProcessProbe {
    fn is_running(&self, task: &ManagedTask) -> bool {
        let Some(target_name) = Path::new(&task.command)
            .file_name()
            .and_then(|name| name.to_str())
        else {
            return false;
        };
        if target_name.is_empty() {
            return false;
        }

        #[cfg(target_os = "linux")]
        {
            is_process_running_linux(target_name)
        }
        #[cfg(target_os = "windows")]
        {
            is_process_running_windows(target_name)
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let _ = target_name;
            false
        }
    }
}

/// 解析 Windows `tasklist /FO CSV /NH` 输出，精确匹配第一列镜像名（大小写不敏感）。
#[cfg(any(target_os = "windows", test))]
fn parse_tasklist_csv_match(stdout: &str, image_name: &str) -> bool {
    stdout.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('"') else {
            return false;
        };
        let Some(end) = rest.find('"') else {
            return false;
        };
        rest[..end].eq_ignore_ascii_case(image_name)
    })
}

#[cfg(target_os = "windows")]
fn is_process_running_windows(target_name: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let image_name = if target_name
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
    {
        target_name.to_owned()
    } else {
        format!("{target_name}.exe")
    };

    let Ok(output) = Command::new("tasklist.exe")
        .args([
            "/FI",
            &format!("IMAGENAME eq {image_name}"),
            "/FO",
            "CSV",
            "/NH",
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_tasklist_csv_match(&stdout, &image_name)
}

#[cfg(target_os = "linux")]
fn is_process_running_linux(target_name: &str) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    let target_bytes = target_name.as_bytes();
    // Linux 内核 /proc/<pid>/comm 最多保留 15 字节（TASK_COMM_LEN - 1）
    let truncated_target = if target_bytes.len() > 15 {
        &target_bytes[..15]
    } else {
        target_bytes
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid_str) = file_name.to_str() else {
            continue;
        };
        if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(raw_comm) = fs::read_to_string(entry.path().join("comm")) {
            let comm = raw_comm.trim().as_bytes();
            if comm == target_bytes || comm == truncated_target {
                return true;
            }
        }
    }
    false
}

/// 就绪探测执行器抽象。
pub trait ReadinessChecker: Send + Sync {
    fn check(&self, probe: &ReadinessProbe) -> bool;
}

/// 基于标准库 TCP 连接的真实就绪探测器。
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

/// 基于 `std::process::Child` 的真实子进程包装。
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
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(())
    }
}

/// 跨平台无窗子进程启动器（Windows 自动附加 `CREATE_NO_WINDOW`，可选实时轮转日志落盘）。
#[derive(Debug, Default, Clone)]
pub struct SystemProcessSpawner {
    log_dir: Option<PathBuf>,
}

impl SystemProcessSpawner {
    /// 构造带实时日志落盘目录的子进程启动器。
    pub fn with_log_dir(log_dir: PathBuf) -> Self {
        Self {
            log_dir: Some(log_dir),
        }
    }
}

impl ProcessSpawner for SystemProcessSpawner {
    fn spawn(&self, task: &ManagedTask) -> Result<Box<dyn ManagedChild>, CoreError> {
        let mut cmd = Command::new(&task.command);
        cmd.args(&task.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if let Some(dir) = &task.workdir {
            cmd.current_dir(dir);
        }
        for (k, v) in &task.env {
            cmd.env(k, v);
        }

        // Windows 后台任务默认隐藏控制台窗口，杜绝闪黑框
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            if task.kind != TaskKind::GuiApp {
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
        }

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

/// 启动轻量后台日志读取线程，按行实时写入任务独立轮转日志文件。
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

/// 单个受管任务的运行时状态。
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

/// 面向 CLI 与 UI 的任务状态只读快照。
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
}

struct ManagedEntry {
    task: ManagedTask,
    fingerprint: TaskFingerprint,
    state: TaskState,
    child: Option<Box<dyn ManagedChild>>,
    started_at_ms: Option<u64>,
    consecutive_failures: u32,
    restart_count: u32,
    next_restart_at_ms: Option<u64>,
    last_exit_code: Option<i32>,
}

impl ManagedEntry {
    fn new(task: ManagedTask) -> Self {
        let fingerprint = task.fingerprint();
        Self {
            task,
            fingerprint,
            state: TaskState::Pending,
            child: None,
            started_at_ms: None,
            consecutive_failures: 0,
            restart_count: 0,
            next_restart_at_ms: None,
            last_exit_code: None,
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
        }
    }
}

/// 差异收敛结果统计。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ReconcileReport {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
}

/// 核心进程守护状态机。
pub struct Supervisor<C, S, P, R> {
    scope: RuntimeScope,
    clock: C,
    spawner: S,
    probe: P,
    readiness: R,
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
    /// 构造指定作用域（`System` 或 `User`）的 `Supervisor` 实例。
    pub fn new(scope: RuntimeScope, clock: C, spawner: S, probe: P, readiness: R) -> Self {
        Self {
            scope,
            clock,
            spawner,
            probe,
            readiness,
            entries: BTreeMap::new(),
            order: Vec::new(),
        }
    }

    /// 执行热重载差异收敛（`DiffReconcile`）：
    /// - 未变更且正在运行的任务保持原实例不动
    /// - 指纹变更的任务停止旧实例并重新调度
    /// - 移除的任务中 `Daemon` 优雅终止，`GuiApp` 仅摘除托管不强杀窗口
    pub fn reconcile(&mut self, config: &LoadedConfig) -> Result<ReconcileReport, CoreError> {
        let mut report = ReconcileReport::default();
        let scoped_tasks: Vec<&ManagedTask> = config
            .tasks
            .iter()
            .filter(|t| t.scope == self.scope)
            .collect();

        let new_names: Vec<String> = scoped_tasks.iter().map(|t| t.name.clone()).collect();

        // 先处理已从配置中移除的任务
        let existing_names: Vec<String> = self.entries.keys().cloned().collect();
        for name in existing_names {
            if !new_names.contains(&name)
                && let Some(mut entry) = self.entries.remove(&name)
            {
                if entry.task.kind == TaskKind::Daemon
                    && let Some(child) = entry.child.as_mut()
                {
                    child.terminate()?;
                }
                report.removed.push(name);
            }
        }

        // 再处理新增、变更与未变更任务
        for task in scoped_tasks {
            let new_fp = task.fingerprint();
            match self.entries.get_mut(&task.name) {
                Some(entry) if entry.fingerprint == new_fp => {
                    report.unchanged.push(task.name.clone());
                }
                Some(entry) => {
                    if let Some(child) = entry.child.as_mut() {
                        child.terminate()?;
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
        Ok(report)
    }

    /// 推进一次调度周期：检查存活状态、计算退避/熔断、按拓扑顺序拉起就绪任务。
    pub fn tick(&mut self) -> Result<(), CoreError> {
        let now = self.clock.now_ms();

        // 第一阶段：轮询所有正在运行的子进程退出状态，并巡检已接管的外部 Daemon 存活状态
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
                entry.last_exit_code = outcome.code;
                handle_exit(entry, outcome, now);
            }
        }

        // 第二阶段：按 DAG 拓扑序拉起 Pending 或退避到期的任务
        for name in &names {
            let deps_ready = self.dependencies_satisfied(name);
            if !deps_ready {
                continue;
            }

            let Some(entry) = self.entries.get_mut(name) else {
                continue;
            };

            let should_launch = match entry.state {
                TaskState::Pending => true,
                TaskState::Backoff => entry
                    .next_restart_at_ms
                    .is_some_and(|deadline| now >= deadline),
                _ => false,
            };
            if !should_launch {
                continue;
            }

            // GuiApp 与启用 if_not_running 的 Daemon 单实例防重：外部已运行时安全跳过拉起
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
                continue;
            }

            match self.spawner.spawn(&entry.task) {
                Ok(child) => {
                    if entry.state == TaskState::Backoff {
                        entry.restart_count = entry.restart_count.saturating_add(1);
                    }
                    entry.child = Some(child);
                    entry.started_at_ms = Some(now);
                    entry.next_restart_at_ms = None;
                    entry.state = TaskState::Running;
                }
                Err(_) => {
                    let outcome = ExitOutcome {
                        code: None,
                        success: false,
                    };
                    handle_exit(entry, outcome, now);
                }
            }
        }

        Ok(())
    }

    /// 手动重启指定任务并复位熔断计数。
    pub fn restart_task(&mut self, name: &str) -> Result<(), CoreError> {
        let Some(entry) = self.entries.get_mut(name) else {
            return Err(CoreError::TaskNotFound(name.to_string()));
        };
        if let Some(child) = entry.child.as_mut() {
            child.terminate()?;
        }
        entry.child = None;
        entry.consecutive_failures = 0;
        entry.next_restart_at_ms = None;
        entry.state = TaskState::Pending;
        Ok(())
    }

    /// 手动停止指定受管任务。
    pub fn stop_task(&mut self, name: &str) -> Result<(), CoreError> {
        let Some(entry) = self.entries.get_mut(name) else {
            return Err(CoreError::TaskNotFound(name.to_string()));
        };
        if let Some(child) = entry.child.as_mut() {
            child.terminate()?;
        }
        entry.child = None;
        entry.next_restart_at_ms = None;
        entry.state = TaskState::Stopped;
        Ok(())
    }

    /// 优雅关闭全部受管 `Daemon` 子进程（保持 `GuiApp` 窗口不强杀）。
    pub fn shutdown_daemons(&mut self) -> Result<(), CoreError> {
        for entry in self.entries.values_mut() {
            if entry.task.kind == TaskKind::Daemon
                && let Some(child) = entry.child.as_mut()
            {
                child.terminate()?;
                entry.child = None;
                entry.next_restart_at_ms = None;
                entry.state = TaskState::Stopped;
            }
        }
        Ok(())
    }

    /// 返回按拓扑序排列的全部任务状态快照。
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
                // 依赖可能位于另一作用域，当前作用域不阻塞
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

/// 检查外部启动的 `Daemon` 是否仍在运行（优先 `readiness` 端口探测，其次进程名探测）。
fn is_external_daemon_alive<P: ProcessProbe, R: ReadinessChecker>(
    probe: &P,
    readiness: &R,
    task: &ManagedTask,
) -> bool {
    if let Some(check) = &task.readiness
        && readiness.check(check)
    {
        return true;
    }
    probe.is_running(task)
}

fn schedule_backoff(entry: &mut ManagedEntry, now_ms: u64) {
    let lived_ms = entry
        .started_at_ms
        .map(|start| now_ms.saturating_sub(start))
        .unwrap_or(0);
    let policy = &entry.task.restart_policy;

    if lived_ms >= policy.stable_window_ms {
        entry.consecutive_failures = 0;
    }

    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
    if policy.max_consecutive_failures > 0
        && entry.consecutive_failures >= policy.max_consecutive_failures
    {
        entry.state = TaskState::CircuitOpen;
        entry.next_restart_at_ms = None;
        return;
    }

    let shift = entry.consecutive_failures.saturating_sub(1).min(16);
    let backoff = policy
        .initial_backoff_ms
        .saturating_mul(1u64 << shift)
        .min(policy.max_backoff_ms);
    entry.next_restart_at_ms = Some(now_ms.saturating_add(backoff));
    entry.state = TaskState::Backoff;
}

fn handle_exit(entry: &mut ManagedEntry, outcome: ExitOutcome, now_ms: u64) {
    match entry.task.kind {
        TaskKind::GuiApp => {
            // GUI 应用退出后绝不自动重启，避免用户手动关闭后又弹出
            entry.state = TaskState::Stopped;
        }
        TaskKind::OneshotScript => {
            if outcome.success {
                entry.consecutive_failures = 0;
                entry.next_restart_at_ms = None;
                entry.state = TaskState::Succeeded;
            } else if entry.task.retry_on_failure {
                schedule_backoff(entry, now_ms);
            } else {
                entry.state = TaskState::Failed;
            }
        }
        TaskKind::Daemon => {
            schedule_backoff(entry, now_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RuntimeSettings;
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
    }

    struct FakeSpawner {
        next_pid: AtomicU32,
        outcomes: Mutex<BTreeMap<String, Option<ExitOutcome>>>,
        spawn_counts: Arc<Mutex<BTreeMap<String, u32>>>,
        terminated: Arc<AtomicU32>,
    }

    impl FakeSpawner {
        fn new() -> Self {
            Self {
                next_pid: AtomicU32::new(100),
                outcomes: Mutex::new(BTreeMap::new()),
                spawn_counts: Arc::new(Mutex::new(BTreeMap::new())),
                terminated: Arc::new(AtomicU32::new(0)),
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

        // 第 1 次拉起并退出 → 退避 1000ms
        sup.tick().expect("tick 1");
        sup.tick().expect("tick 2");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Backoff);
        assert_eq!(snap.consecutive_failures, 1);
        assert_eq!(snap.next_restart_at_ms, Some(2_000));

        // 推进虚拟时钟到 2000ms，第 2 次拉起并退出 → 退避 2000ms
        now.store(2_000, Ordering::SeqCst);
        sup.tick().expect("tick 3");
        sup.tick().expect("tick 4");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::Backoff);
        assert_eq!(snap.consecutive_failures, 2);
        assert_eq!(snap.next_restart_at_ms, Some(4_000));

        // 推进虚拟时钟到 4000ms，第 3 次失败 → 进入 CircuitOpen 熔断
        now.store(4_000, Ordering::SeqCst);
        sup.tick().expect("tick 5");
        sup.tick().expect("tick 6");
        let snap = &sup.snapshots()[0];
        assert_eq!(snap.state, TaskState::CircuitOpen);
        assert_eq!(snap.consecutive_failures, 3);

        // 手动 restart 应复位熔断状态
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
        // 仅 drop-daemon 被终止，drop-gui 不强杀用户窗口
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

        // 首次安装失败进入 Backoff，下游 Daemon 保持 Pending
        sup.tick().expect("tick 1");
        sup.tick().expect("tick 2");
        assert_eq!(sup.snapshots()[0].state, TaskState::Backoff);
        assert_eq!(sup.snapshots()[1].state, TaskState::Pending);

        // 下一次重试成功进入 Succeeded，并立即解锁下游 Daemon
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

        // 外部已有实例在运行：不重复拉起，标记 AlreadyRunning
        sup.tick().expect("tick 1");
        assert_eq!(sup.snapshots()[0].state, TaskState::AlreadyRunning);
        assert!(spawn_counts.lock().expect("lock").is_empty());

        // 外部实例退出后，下一次 tick 自动接管并拉起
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
}
