use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pengj_env_core::config::LoadContext;
use pengj_env_core::current_platform;
use pengj_env_core::runtime::AgentRuntime;
use pengj_env_core::supervisor::{HostProcessIdentityProbe, ProcessIdentityProbe, TaskSnapshot};

pub const ROLE_ENV: &str = "PENGJ_ENV_E2E_ROLE";
pub const ADDR_ENV: &str = "PENGJ_ENV_E2E_ADDR";
pub const GRANDCHILD_FILE_ENV: &str = "PENGJ_ENV_E2E_GRANDCHILD_FILE";
pub const FREEZE_PID_FILE_ENV: &str = "PENGJ_ENV_E2E_FREEZE_PID_FILE";
pub const FAIL_COUNTER_FILE_ENV: &str = "PENGJ_ENV_E2E_FAIL_COUNTER_FILE";
pub const FAIL_TIMES_ENV: &str = "PENGJ_ENV_E2E_FAIL_TIMES";

const CHILD_MAX_LIFETIME: Duration = Duration::from_secs(120);

pub fn run_child_worker_if_requested() {
    let Ok(role) = env::var(ROLE_ENV) else {
        return;
    };
    match role.as_str() {
        "http_daemon" => run_http_daemon_worker(),
        "sleeper" => run_sleeper_worker(),
        _ => {}
    }
}

fn run_sleeper_worker() {
    let deadline = Instant::now() + CHILD_MAX_LIFETIME;
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
}

fn spawn_grandchild_sleeper(grandchild_file: &Path) -> Option<Child> {
    let exe = env::current_exe().ok()?;
    let mut cmd = Command::new(exe);
    cmd.args(["e2e_child_worker_entry", "--nocapture"])
        .env(ROLE_ENV, "sleeper")
        .env_remove(ADDR_ENV)
        .env_remove(GRANDCHILD_FILE_ENV)
        .env_remove(FREEZE_PID_FILE_ENV)
        .env_remove(FAIL_COUNTER_FILE_ENV)
        .env_remove(FAIL_TIMES_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().ok()?;
    let pid = child.id();
    let _ = fs::write(grandchild_file, pid.to_string());
    Some(child)
}

fn should_fail_this_launch() -> bool {
    let Ok(counter_path) = env::var(FAIL_COUNTER_FILE_ENV) else {
        return false;
    };
    let fail_times: u64 = env::var(FAIL_TIMES_ENV)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if fail_times == 0 {
        return false;
    }
    let mut file = match OpenOptions::new()
        .create(true)
        .append(true)
        .open(&counter_path)
    {
        Ok(f) => f,
        Err(_) => return false,
    };
    let _ = file.write_all(b"x");
    let _ = file.flush();
    let count = fs::metadata(&counter_path).map(|m| m.len()).unwrap_or(0);
    count <= fail_times
}

fn run_http_daemon_worker() {
    if should_fail_this_launch() {
        std::process::exit(1);
    }

    let _grandchild = env::var_os(GRANDCHILD_FILE_ENV)
        .map(PathBuf::from)
        .and_then(|path| spawn_grandchild_sleeper(&path));

    let addr = env::var(ADDR_ENV).expect("PENGJ_ENV_E2E_ADDR must be set");
    let bind_deadline = Instant::now() + Duration::from_secs(5);
    let listener = loop {
        match TcpListener::bind(&addr) {
            Ok(l) => break l,
            Err(err) => {
                if Instant::now() >= bind_deadline {
                    panic!("failed to bind {addr}: {err}");
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    };
    let _ = listener.set_nonblocking(true);

    let self_pid = std::process::id().to_string();
    let freeze_file = env::var_os(FREEZE_PID_FILE_ENV).map(PathBuf::from);
    let deadline = Instant::now() + CHILD_MAX_LIFETIME;

    while Instant::now() < deadline {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);

                let frozen = freeze_file
                    .as_ref()
                    .and_then(|path| fs::read_to_string(path).ok())
                    .is_some_and(|content| content.trim() == self_pid);

                if frozen {
                    let _ = stream.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 6\r\nConnection: close\r\n\r\nfrozen",
                    );
                } else {
                    let body = format!("pid={self_pid}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                let _ = stream.flush();
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

pub fn reserve_loopback_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let addr = listener.local_addr().expect("read local addr");
    drop(listener);
    addr
}

pub fn toml_quote(value: &str) -> String {
    serde_json::to_string(value).expect("serialize toml string")
}

pub fn current_test_exe_str() -> String {
    env::current_exe()
        .expect("resolve current test exe")
        .to_string_lossy()
        .into_owned()
}

pub fn test_load_context(config_dir: PathBuf, state_dir: PathBuf) -> LoadContext {
    LoadContext {
        platform: current_platform(),
        hostname: String::from("e2e-host"),
        username: String::from("e2e-user"),
        env_vars: BTreeMap::new(),
        extra_profiles: Vec::new(),
        config_dir,
        data_dir: state_dir.clone(),
        home_dir: state_dir,
    }
}

pub fn http_get_body(addr: SocketAddr) -> Result<(u16, String), String> {
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(500)).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
    let mut parts = raw.splitn(2, "\r\n\r\n");
    let header = parts.next().unwrap_or("");
    let body = parts.next().unwrap_or("").to_string();
    let status_code = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("invalid http response: {raw}"))?;
    Ok((status_code, body))
}

pub fn wait_for_http_pid(addr: SocketAddr, expected_pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let expected_body = format!("pid={expected_pid}");
    let mut last_err = String::new();
    while Instant::now() < deadline {
        match http_get_body(addr) {
            Ok((200, body)) if body == expected_body => return,
            Ok((code, body)) => {
                last_err = format!("status={code}, body={body}");
            }
            Err(err) => {
                last_err = err;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {addr} to serve {expected_body}; last={last_err}");
}

pub fn poll_runtime_until<F>(
    runtime: &mut AgentRuntime,
    timeout: Duration,
    mut predicate: F,
) -> Vec<TaskSnapshot>
where
    F: FnMut(&[TaskSnapshot]) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        runtime.step().expect("runtime step");
        let snapshots = runtime.snapshots();
        if predicate(&snapshots) {
            return snapshots;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for runtime condition; snapshots={snapshots:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

pub fn wait_for_pid_exit(pid: u32, timeout: Duration) {
    let probe = HostProcessIdentityProbe;
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if probe.inspect(pid).is_none() {
            return;
        }
        thread::sleep(Duration::from_millis(30));
    }
    panic!("timed out waiting for pid {pid} to exit");
}

pub fn wait_for_file_pid(path: &Path, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(content) = fs::read_to_string(path)
            && let Ok(pid) = content.trim().parse::<u32>()
            && pid > 0
        {
            return pid;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for pid file {}", path.display());
}

pub struct ProcessGuard {
    pid: u32,
}

impl ProcessGuard {
    pub fn new(pid: u32) -> Self {
        Self { pid }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let probe = HostProcessIdentityProbe;
        if probe.inspect(self.pid).is_some() {
            let _ = probe.terminate_tree(self.pid);
        }
    }
}
