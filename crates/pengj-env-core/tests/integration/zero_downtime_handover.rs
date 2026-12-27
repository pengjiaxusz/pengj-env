use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use pengj_env_core::bootstrap::{CommandExecutor, CommandInvocation, CommandOutput};
use pengj_env_core::ipc::{
    IpcRequest, IpcResponse, dispatch_agent_request, send_ipc_request, spawn_ipc_server,
};
use pengj_env_core::runtime::{AgentRuntime, RuntimeExitMode};
use pengj_env_core::supervisor::{HostProcessIdentityProbe, ProcessIdentityProbe, TaskState};
use pengj_env_core::update_finalize::{
    AgentRestartOutcome, UpdateFinalizeOptions, finalize_zero_downtime_update,
};
use pengj_env_core::{CoreError, current_platform};
use tempfile::TempDir;

use crate::support::{
    ADDR_ENV, GRANDCHILD_FILE_ENV, ProcessGuard, ROLE_ENV, current_test_exe_str,
    poll_runtime_until, reserve_loopback_addr, test_load_context, toml_quote, wait_for_file_pid,
    wait_for_http_pid, wait_for_pid_exit,
};

struct NoopCommandExecutor;

impl CommandExecutor for NoopCommandExecutor {
    fn run(&self, _cmd: &CommandInvocation) -> Result<CommandOutput, CoreError> {
        Ok(CommandOutput {
            status_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

#[test]
fn real_cross_process_zero_downtime_handover_via_finalize_and_adoption() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let grandchild_file = tmp.path().join("grandchild.pid");
    let exe = current_test_exe_str();

    let config_toml = format!(
        r#"
[[tasks]]
name = "handover-svc"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture"]
kind = "daemon"
scope = "user"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}
{GRANDCHILD_FILE_ENV} = {gc_path}
"#,
        exe = toml_quote(&exe),
        addr_str = toml_quote(&addr.to_string()),
        gc_path = toml_quote(&grandchild_file.to_string_lossy()),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx_old = test_load_context(cfg_dir.clone(), state_dir.clone());
    let mut old_runtime = AgentRuntime::new(ctx_old, state_dir.clone()).expect("start old runtime");
    let snaps = poll_runtime_until(&mut old_runtime, Duration::from_secs(10), |snaps| {
        snaps
            .iter()
            .any(|s| s.name == "handover-svc" && s.state == TaskState::Running && s.pid.is_some())
    });
    let original_pid = snaps[0].pid.expect("daemon pid");
    let _daemon_guard = ProcessGuard::new(original_pid);
    let grandchild_pid = wait_for_file_pid(&grandchild_file, Duration::from_secs(10));
    let _gc_guard = ProcessGuard::new(grandchild_pid);

    wait_for_http_pid(addr, original_pid, Duration::from_secs(10));

    let handle = old_runtime.into_handle();
    let stop = Arc::new(AtomicBool::new(false));
    let ipc_handle = {
        let handle_ref = handle.clone();
        let stop_ref = Arc::clone(&stop);
        spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(move |req| dispatch_agent_request(&handle_ref, req, &stop_ref)),
            Arc::clone(&stop),
        )
        .expect("spawn ipc server")
    };
    let endpoint = ipc_handle.bound_endpoint().to_string();

    let driver_handle = handle.clone();
    let driver_stop = Arc::clone(&stop);
    let runtime_thread = thread::spawn(move || {
        while !driver_stop.load(Ordering::SeqCst) {
            let _ = driver_handle.step();
            thread::sleep(Duration::from_millis(20));
        }
        driver_handle
            .finalize_shutdown(false)
            .expect("finalize shutdown")
    });

    let finalize_opts = UpdateFinalizeOptions {
        install_dir: tmp.path().join("bin"),
        restart: true,
        sync_mirror: false,
        agent_endpoint: endpoint,
        service_endpoint: String::from("tcp://127.0.0.1:1"),
        platform: current_platform(),
        local_app_data: None,
        system_state_dir: None,
        ipc_offline_wait_ms: 1_500,
    };
    let report = finalize_zero_downtime_update(&finalize_opts, &NoopCommandExecutor);
    assert!(
        matches!(
            report.agent,
            AgentRestartOutcome::RestartedViaIpc | AgentRestartOutcome::RestartedViaIpcAndSchtasks
        ),
        "unexpected finalize agent outcome: {:?}",
        report.agent
    );

    let exit_mode = runtime_thread.join().expect("join old runtime thread");
    ipc_handle.join();
    assert_eq!(exit_mode, RuntimeExitMode::DetachDaemons);

    let probe = HostProcessIdentityProbe;
    assert!(probe.inspect(original_pid).is_some());
    assert!(probe.inspect(grandchild_pid).is_some());
    wait_for_http_pid(addr, original_pid, Duration::from_secs(5));

    let ctx_new = test_load_context(cfg_dir, state_dir.clone());
    let mut new_runtime = AgentRuntime::new(ctx_new, state_dir).expect("start new runtime");
    let adopted_snaps = new_runtime.snapshots();
    assert_eq!(adopted_snaps.len(), 1);
    let snap = &adopted_snaps[0];
    assert_eq!(snap.name, "handover-svc");
    assert_eq!(snap.state, TaskState::Running);
    assert_eq!(snap.pid, Some(original_pid));
    assert!(snap.adopted);
    assert_eq!(snap.restart_count, 0);

    new_runtime.step().expect("step new runtime");
    let after_step = &new_runtime.snapshots()[0];
    assert_eq!(after_step.pid, Some(original_pid));
    assert!(after_step.adopted);
    assert_eq!(after_step.restart_count, 0);
    wait_for_http_pid(addr, original_pid, Duration::from_secs(5));

    new_runtime
        .shutdown_daemons()
        .expect("explicit shutdown daemons");
    wait_for_pid_exit(original_pid, Duration::from_secs(10));
    wait_for_pid_exit(grandchild_pid, Duration::from_secs(10));
}

#[test]
fn default_exit_preserves_daemon_while_explicit_ipc_shutdown_terminates_process_tree() {
    let tmp = TempDir::new().expect("create temp dir");
    let cfg_dir = tmp.path().join("config");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&cfg_dir).expect("create config dir");
    fs::create_dir_all(&state_dir).expect("create state dir");

    let addr = reserve_loopback_addr();
    let grandchild_file = tmp.path().join("tree-grandchild.pid");
    let exe = current_test_exe_str();

    let config_toml = format!(
        r#"
[[tasks]]
name = "tree-svc"
command = {exe}
args = ["e2e_child_worker_entry", "--nocapture"]
kind = "daemon"
scope = "user"

[tasks.env]
{ROLE_ENV} = "http_daemon"
{ADDR_ENV} = {addr_str}
{GRANDCHILD_FILE_ENV} = {gc_path}
"#,
        exe = toml_quote(&exe),
        addr_str = toml_quote(&addr.to_string()),
        gc_path = toml_quote(&grandchild_file.to_string_lossy()),
    );
    fs::write(cfg_dir.join("config.toml"), config_toml).expect("write config");

    let ctx_first = test_load_context(cfg_dir.clone(), state_dir.clone());
    let mut first_runtime =
        AgentRuntime::new(ctx_first, state_dir.clone()).expect("start first runtime");
    let snaps = poll_runtime_until(&mut first_runtime, Duration::from_secs(10), |snaps| {
        snaps
            .iter()
            .any(|s| s.name == "tree-svc" && s.state == TaskState::Running && s.pid.is_some())
    });
    let daemon_pid = snaps[0].pid.expect("daemon pid");
    let _daemon_guard = ProcessGuard::new(daemon_pid);
    let grandchild_pid = wait_for_file_pid(&grandchild_file, Duration::from_secs(10));
    let _gc_guard = ProcessGuard::new(grandchild_pid);

    wait_for_http_pid(addr, daemon_pid, Duration::from_secs(10));

    let first_handle = first_runtime.into_handle();
    let mode = first_handle
        .finalize_shutdown(false)
        .expect("default finalize should detach");
    assert_eq!(mode, RuntimeExitMode::DetachDaemons);
    wait_for_http_pid(addr, daemon_pid, Duration::from_secs(5));

    let ctx_second = test_load_context(cfg_dir, state_dir.clone());
    let second_runtime = AgentRuntime::new(ctx_second, state_dir).expect("start second runtime");
    let adopted = second_runtime.snapshots();
    assert_eq!(adopted[0].pid, Some(daemon_pid));
    assert!(adopted[0].adopted);

    let second_handle = second_runtime.into_handle();
    let stop = Arc::new(AtomicBool::new(false));
    let ipc = {
        let handle_ref = second_handle.clone();
        let stop_ref = Arc::clone(&stop);
        spawn_ipc_server(
            "tcp://127.0.0.1:0",
            Arc::new(move |req| dispatch_agent_request(&handle_ref, req, &stop_ref)),
            Arc::clone(&stop),
        )
        .expect("spawn second ipc server")
    };
    let endpoint = ipc.bound_endpoint().to_string();

    let resp = send_ipc_request(&endpoint, &IpcRequest::Shutdown).expect("send explicit shutdown");
    assert!(matches!(resp, IpcResponse::Ack { .. }));

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    while !stop.load(Ordering::SeqCst) && Instant::now() < wait_deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(stop.load(Ordering::SeqCst));
    ipc.join();

    let shutdown_mode = second_handle
        .finalize_shutdown(false)
        .expect("explicit shutdown should terminate");
    assert_eq!(shutdown_mode, RuntimeExitMode::TerminateDaemons);
    wait_for_pid_exit(daemon_pid, Duration::from_secs(10));
    wait_for_pid_exit(grandchild_pid, Duration::from_secs(10));
}
