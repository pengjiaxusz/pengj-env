use std::fs;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pengj_env_core::runtime::AgentRuntime;
use pengj_env_core::supervisor::{
    HealthStatus, HostProcessIdentityProbe, ProcessIdentityProbe, TaskState,
};
use tempfile::TempDir;

use crate::support::{
    ADDR_ENV, FAIL_COUNTER_FILE_ENV, FAIL_TIMES_ENV, FREEZE_PID_FILE_ENV, GRANDCHILD_FILE_ENV,
    ProcessGuard, ROLE_ENV, current_test_exe_str, poll_runtime_until, reserve_loopback_addr,
    test_load_context, toml_quote, wait_for_file_pid, wait_for_http_pid, wait_for_pid_exit,
};

#[test]
fn real_cross_process_crash_triggers_automatic_restart_and_recovery() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let exe = current_test_exe_str();

    let config_toml = format!(
        r#"
[[tasks]]
name = "crash-svc"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture"]
kind = "daemon"
scope = "user"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}

[tasks.restart]
initial_backoff = "50ms"
max_backoff = "150ms"
stable_window = "5s"
max_consecutive_failures = 5
"#,
        exe = toml_quote(&exe),
        addr_str = toml_quote(&addr.to_string()),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx = test_load_context(cfg_dir, state_dir.clone());
    let mut runtime = AgentRuntime::new(ctx, state_dir).expect("create runtime");
    let snaps = poll_runtime_until(&mut runtime, Duration::from_secs(10), |snaps| {
        snaps
            .iter()
            .any(|s| s.name == "crash-svc" && s.state == TaskState::Running && s.pid.is_some())
    });
    let first_pid = snaps[0].pid.expect("first pid");
    let _first_guard = ProcessGuard::new(first_pid);
    wait_for_http_pid(addr, first_pid, Duration::from_secs(10));

    let probe = HostProcessIdentityProbe;
    probe
        .terminate_tree(first_pid)
        .expect("kill first daemon process");
    wait_for_pid_exit(first_pid, Duration::from_secs(10));

    let recovered = poll_runtime_until(&mut runtime, Duration::from_secs(15), |snaps| {
        snaps.iter().any(|s| {
            s.name == "crash-svc"
                && s.state == TaskState::Running
                && s.pid.is_some_and(|pid| pid != first_pid)
                && s.restart_count >= 1
        })
    });
    let second_pid = recovered[0].pid.expect("second pid");
    let _second_guard = ProcessGuard::new(second_pid);
    assert_ne!(second_pid, first_pid);
    assert!(recovered[0].restart_count >= 1);
    wait_for_http_pid(addr, second_pid, Duration::from_secs(10));

    runtime.shutdown_daemons().expect("shutdown daemons");
    wait_for_pid_exit(second_pid, Duration::from_secs(10));
}

#[test]
fn real_cross_process_frozen_port_triggers_health_probe_tree_cleanup_and_restart() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let grandchild_file = tmp.path().join("freeze-grandchild.pid");
    let freeze_pid_file = tmp.path().join("freeze-target.pid");
    let exe = current_test_exe_str();
    let health_url = format!("http://{addr}/health");

    let config_toml = format!(
        r#"
[[tasks]]
name = "freeze-svc"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture"]
kind = "daemon"
scope = "user"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}
{GRANDCHILD_FILE_ENV} = {gc_path}
{FREEZE_PID_FILE_ENV} = {freeze_path}

[tasks.health]
http = {health_url}
interval = "60ms"
timeout = "500ms"
initial_delay = "60ms"
failure_threshold = 2

[tasks.restart]
initial_backoff = "50ms"
max_backoff = "150ms"
stable_window = "5s"
max_consecutive_failures = 5
"#,
        exe = toml_quote(&exe),
        addr_str = toml_quote(&addr.to_string()),
        gc_path = toml_quote(&grandchild_file.to_string_lossy()),
        freeze_path = toml_quote(&freeze_pid_file.to_string_lossy()),
        health_url = toml_quote(&health_url),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx = test_load_context(cfg_dir, state_dir.clone());
    let mut runtime = AgentRuntime::new(ctx, state_dir).expect("create runtime");
    let healthy_snaps = poll_runtime_until(&mut runtime, Duration::from_secs(15), |snaps| {
        snaps.iter().any(|s| {
            s.name == "freeze-svc"
                && s.state == TaskState::Running
                && s.health_status == HealthStatus::Healthy
                && s.pid.is_some()
        })
    });
    let first_pid = healthy_snaps[0].pid.expect("first pid");
    let _first_guard = ProcessGuard::new(first_pid);
    let first_grandchild = wait_for_file_pid(&grandchild_file, Duration::from_secs(10));
    let _first_gc_guard = ProcessGuard::new(first_grandchild);
    wait_for_http_pid(addr, first_pid, Duration::from_secs(5));

    fs::write(&freeze_pid_file, first_pid.to_string()).expect("trigger freeze on first pid");

    let recovered = poll_runtime_until(&mut runtime, Duration::from_secs(20), |snaps| {
        snaps.iter().any(|s| {
            s.name == "freeze-svc"
                && s.state == TaskState::Running
                && s.health_status == HealthStatus::Healthy
                && s.pid.is_some_and(|pid| pid != first_pid)
                && s.restart_count >= 1
        })
    });
    let second_pid = recovered[0].pid.expect("second pid");
    let _second_guard = ProcessGuard::new(second_pid);
    assert_ne!(second_pid, first_pid);
    assert_eq!(recovered[0].health_status, HealthStatus::Healthy);
    assert!(recovered[0].restart_count >= 1);

    wait_for_pid_exit(first_pid, Duration::from_secs(10));
    wait_for_pid_exit(first_grandchild, Duration::from_secs(10));
    wait_for_http_pid(addr, second_pid, Duration::from_secs(10));

    runtime.shutdown_daemons().expect("shutdown daemons");
    wait_for_pid_exit(second_pid, Duration::from_secs(10));
}

#[test]
fn real_cross_process_circuit_open_recovers_after_cooldown_half_open_probe() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let fail_counter_file = tmp.path().join("fail-counter.bin");
    let exe = current_test_exe_str();

    let config_toml = format!(
        r#"
[[tasks]]
name = "cooldown-svc"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture"]
kind = "daemon"
scope = "user"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}
{FAIL_COUNTER_FILE_ENV} = {counter_path}
{FAIL_TIMES_ENV} = "2"

[tasks.restart]
initial_backoff = "40ms"
max_backoff = "80ms"
stable_window = "5s"
max_consecutive_failures = 2
cooldown = "250ms"
"#,
        exe = toml_quote(&exe),
        addr_str = toml_quote(&addr.to_string()),
        counter_path = toml_quote(&fail_counter_file.to_string_lossy()),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx = test_load_context(cfg_dir, state_dir.clone());
    let mut runtime = AgentRuntime::new(ctx, state_dir).expect("create runtime");

    let opened = poll_runtime_until(&mut runtime, Duration::from_secs(15), |snaps| {
        snaps.iter().any(|s| {
            s.name == "cooldown-svc"
                && s.state == TaskState::CircuitOpen
                && s.cooldown_until_ms.is_some()
        })
    });
    assert_eq!(opened[0].state, TaskState::CircuitOpen);
    assert!(opened[0].cooldown_until_ms.is_some());

    let recovered = poll_runtime_until(&mut runtime, Duration::from_secs(15), |snaps| {
        snaps.iter().any(|s| {
            s.name == "cooldown-svc"
                && s.state == TaskState::Running
                && s.pid.is_some()
                && s.cooldown_until_ms.is_none()
        })
    });
    let live_pid = recovered[0].pid.expect("recovered pid");
    let _live_guard = ProcessGuard::new(live_pid);
    wait_for_http_pid(addr, live_pid, Duration::from_secs(10));

    runtime.shutdown_daemons().expect("shutdown daemons");
    wait_for_pid_exit(live_pid, Duration::from_secs(10));
}

#[test]
fn real_cross_process_match_cmdline_prevents_false_positive_and_delay_ms_gates_launch() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let exe = current_test_exe_str();
    let decoy_token = format!("pengj_e2e_decoy_{}", std::process::id());
    let target_token = format!("pengj_e2e_target_{}", std::process::id());

    let mut decoy_child = Command::new(&exe)
        .args(["e2e_child_worker_entry", "--nocapture", &decoy_token])
        .env(ROLE_ENV, "sleeper")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn decoy sleeper");
    let decoy_pid = decoy_child.id();
    let _decoy_guard = ProcessGuard::new(decoy_pid);
    thread::sleep(Duration::from_millis(80));

    let config_toml = format!(
        r#"
[[tasks]]
name = "delayed-target"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture", {target_tok}]
kind = "daemon"
scope = "user"
if_not_running = true
match_cmdline = [{target_tok}]
delay = "220ms"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}

[[tasks]]
name = "matched-decoy"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture", {decoy_tok}]
kind = "daemon"
scope = "user"
if_not_running = true
match_cmdline = [{decoy_tok}]
"#,
        exe = toml_quote(&exe),
        target_tok = toml_quote(&target_token),
        decoy_tok = toml_quote(&decoy_token),
        addr_str = toml_quote(&addr.to_string()),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx = test_load_context(cfg_dir, state_dir.clone());
    let mut runtime = AgentRuntime::new(ctx, state_dir).expect("create runtime");
    let started_at = Instant::now();

    runtime.step().expect("first step");
    let initial = runtime.snapshots();
    let target_initial = initial
        .iter()
        .find(|s| s.name == "delayed-target")
        .expect("delayed-target snapshot");
    assert_eq!(target_initial.state, TaskState::Pending);
    assert!(target_initial.pid.is_none());

    let decoy_snap = initial
        .iter()
        .find(|s| s.name == "matched-decoy")
        .expect("matched-decoy snapshot");
    assert_eq!(decoy_snap.state, TaskState::AlreadyRunning);
    assert!(decoy_snap.pid.is_none());

    let launched = poll_runtime_until(&mut runtime, Duration::from_secs(15), |snaps| {
        snaps
            .iter()
            .any(|s| s.name == "delayed-target" && s.state == TaskState::Running && s.pid.is_some())
    });
    assert!(
        started_at.elapsed() >= Duration::from_millis(180),
        "delayed-target launched too early: {:?}",
        started_at.elapsed()
    );
    let target_snap = launched
        .iter()
        .find(|s| s.name == "delayed-target")
        .expect("target snap");
    let target_pid = target_snap.pid.expect("target pid");
    let _target_guard = ProcessGuard::new(target_pid);
    assert_ne!(target_pid, decoy_pid);
    wait_for_http_pid(addr, target_pid, Duration::from_secs(10));

    runtime.shutdown_daemons().expect("shutdown daemons");
    wait_for_pid_exit(target_pid, Duration::from_secs(10));

    let _ = decoy_child.kill();
    let _ = decoy_child.wait();
}
