//! 本机 NDJSON 控制面 IPC 协议与跨平台传输封装（ADR-0004）。
//!
//! 帧编解码基于标准 `Read` / `Write`，同时支持 `tcp://127.0.0.1:<port>` 与 Unix Domain Socket
//! 两类本机端点，使 Windows 与 Linux 均可无特权完成确定性端到端控制面测试。

#[cfg(unix)]
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::broker::{CallerIdentity, ElevatedLaunchRequest, ElevatedLauncher, ElevationBroker};
use crate::log_rotator::read_tail_lines;
use crate::runtime::RuntimeHandle;
use crate::supervisor::TaskSnapshot;

/// 非阻塞 accept 循环在无新连接时的轮询退避间隔。
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// 客户端发往 `Service` 或 `Agent` 的控制面请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Reload,
    Restart {
        task: String,
    },
    Stop {
        task: String,
    },
    Logs {
        task: String,
        lines: usize,
    },
    LaunchElevated {
        task: String,
        #[serde(default)]
        auth_token: Option<String>,
    },
    Shutdown,
    /// 优雅退出控制面但保留已运行的受管守护进程（供自更新/无中断重启使用）。
    ShutdownPreserve,
}

/// `Service` 或 `Agent` 返回的控制面响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Status { tasks: Vec<TaskSnapshot> },
    Ack { message: String },
    Logs { task: String, lines: Vec<String> },
    Error { code: String, message: String },
}

/// 后台运行中的本机 IPC 服务端句柄，支持查询实际绑定地址与优雅汇合退出。
pub struct IpcServerHandle {
    bound_endpoint: String,
    join_handle: Option<JoinHandle<()>>,
}

impl IpcServerHandle {
    /// 返回服务端实际绑定的本机端点（例如将 `tcp://127.0.0.1:0` 解析为真实端口）。
    pub fn bound_endpoint(&self) -> &str {
        &self.bound_endpoint
    }

    /// 等待后台 IPC accept 线程优雅退出。
    pub fn join(mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// 将单条消息编码为一行 NDJSON 并写入输出流。
pub fn write_ndjson<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), CoreError> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// 从输入流读取一行 NDJSON 并解码为目标消息类型；遇到 EOF 返回 `Ok(None)`。
pub fn read_ndjson<R: Read, T: for<'de> Deserialize<'de>>(
    reader: &mut BufReader<R>,
) -> Result<Option<T>, CoreError> {
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    let parsed = serde_json::from_str(line.trim())?;
    Ok(Some(parsed))
}

/// 返回平台默认本机 IPC 端点标识。
pub fn default_ipc_endpoint(scope_name: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        // v0.1 Windows 默认使用确定性本机回环端点，与 spawn_ipc_server/send_ipc_request 保持一致
        match scope_name {
            "service" => String::from("tcp://127.0.0.1:47911"),
            _ => String::from("tcp://127.0.0.1:47910"),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| String::from("/tmp"));
        format!("{runtime_dir}/pengj-env-{scope_name}.sock")
    }
}

/// 启动非阻塞跨平台本机 IPC 服务端，支持 `tcp://127.0.0.1:<port>` 与 Unix Socket 路径。
///
/// 当 `stop` 原子标志被置为 `true` 后，服务端将退出 accept 循环并在 Unix 下自动清理 socket 文件。
pub fn spawn_ipc_server(
    endpoint: &str,
    handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync>,
    stop: Arc<AtomicBool>,
) -> Result<IpcServerHandle, CoreError> {
    if let Some(addr) = endpoint.strip_prefix("tcp://") {
        let listener = TcpListener::bind(addr)?;
        let bound_endpoint = format!("tcp://{}", listener.local_addr()?);
        listener.set_nonblocking(true)?;

        let join_handle = thread::Builder::new()
            .name(String::from("pengj-env-ipc-tcp"))
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            handle_connection(&stream, &stream, &handler);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                        Err(_) => {
                            if stop.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                    }
                }
            })?;

        return Ok(IpcServerHandle {
            bound_endpoint,
            join_handle: Some(join_handle),
        });
    }

    #[cfg(unix)]
    {
        let socket_path = PathBuf::from(endpoint);
        let listener = unix_transport::bind_socket(&socket_path)?;
        listener.set_nonblocking(true)?;
        let bound_endpoint = socket_path.to_string_lossy().into_owned();

        let join_handle = thread::Builder::new()
            .name(String::from("pengj-env-ipc-unix"))
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            handle_connection(&stream, &stream, &handler);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                        Err(_) => {
                            if stop.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                    }
                }
                drop(listener);
                let _ = fs::remove_file(&socket_path);
            })?;

        Ok(IpcServerHandle {
            bound_endpoint,
            join_handle: Some(join_handle),
        })
    }

    #[cfg(not(unix))]
    {
        let _ = (handler, stop);
        Err(CoreError::Process(format!(
            "unsupported IPC endpoint on this platform: {endpoint}"
        )))
    }
}

/// 向本机 IPC 服务端发送单条请求并等待单条响应。
pub fn send_ipc_request(endpoint: &str, req: &IpcRequest) -> Result<IpcResponse, CoreError> {
    if let Some(addr) = endpoint.strip_prefix("tcp://") {
        let mut stream = TcpStream::connect(addr)?;
        write_ndjson(&mut stream, req)?;
        let mut reader = BufReader::new(stream);
        return read_ndjson(&mut reader)?
            .ok_or_else(|| CoreError::Process(String::from("IPC peer closed without response")));
    }

    #[cfg(unix)]
    {
        unix_transport::send_request(Path::new(endpoint), req)
    }

    #[cfg(not(unix))]
    {
        let _ = req;
        Err(CoreError::Process(format!(
            "unsupported IPC endpoint on this platform: {endpoint}"
        )))
    }
}

/// 将单条控制面请求分发至用户态 `RuntimeHandle`，并返回对应响应。
pub fn dispatch_agent_request(
    handle: &RuntimeHandle,
    req: IpcRequest,
    stop: &Arc<AtomicBool>,
) -> IpcResponse {
    match req {
        IpcRequest::Status => match handle.snapshots() {
            Ok(tasks) => IpcResponse::Status { tasks },
            Err(err) => IpcResponse::Error {
                code: String::from("status_failed"),
                message: err.to_string(),
            },
        },
        IpcRequest::Reload => match handle.reconcile_from_disk() {
            Ok(true) => IpcResponse::Ack {
                message: String::from("reloaded"),
            },
            Ok(false) => IpcResponse::Ack {
                message: String::from("no changes"),
            },
            Err(err) => IpcResponse::Error {
                code: String::from("reload_failed"),
                message: err.to_string(),
            },
        },
        IpcRequest::Restart { task } => match handle.restart_task(&task) {
            Ok(()) => IpcResponse::Ack {
                message: format!("restarted `{task}`"),
            },
            Err(CoreError::TaskNotFound(name)) => IpcResponse::Error {
                code: String::from("task_not_found"),
                message: format!("task not found: {name}"),
            },
            Err(err) => IpcResponse::Error {
                code: String::from("restart_failed"),
                message: err.to_string(),
            },
        },
        IpcRequest::Stop { task } => match handle.stop_task(&task) {
            Ok(()) => IpcResponse::Ack {
                message: format!("stopped `{task}`"),
            },
            Err(CoreError::TaskNotFound(name)) => IpcResponse::Error {
                code: String::from("task_not_found"),
                message: format!("task not found: {name}"),
            },
            Err(err) => IpcResponse::Error {
                code: String::from("stop_failed"),
                message: err.to_string(),
            },
        },
        IpcRequest::Logs { task, lines } => match handle.state_dir() {
            Ok(state_dir) => {
                let log_path = state_dir.join("logs").join(format!("{task}.log"));
                match read_tail_lines(&log_path, lines) {
                    Ok(log_lines) => IpcResponse::Logs {
                        task,
                        lines: log_lines,
                    },
                    Err(err) => IpcResponse::Error {
                        code: String::from("logs_failed"),
                        message: err.to_string(),
                    },
                }
            }
            Err(err) => IpcResponse::Error {
                code: String::from("logs_failed"),
                message: err.to_string(),
            },
        },
        IpcRequest::Shutdown => {
            handle.set_preserve_on_shutdown(false);
            stop.store(true, Ordering::SeqCst);
            IpcResponse::Ack {
                message: String::from("shutting down"),
            }
        }
        IpcRequest::ShutdownPreserve => {
            handle.set_preserve_on_shutdown(true);
            stop.store(true, Ordering::SeqCst);
            IpcResponse::Ack {
                message: String::from("shutting down (preserving daemons)"),
            }
        }
        IpcRequest::LaunchElevated { task, .. } => IpcResponse::Error {
            code: String::from("unsupported_scope"),
            message: format!("elevated launch for `{task}` must be handled by system service"),
        },
    }
}

/// 将单条控制面请求分发至系统作用域 `RuntimeHandle` 与 `ElevationBroker`。
///
/// `LaunchElevated` 请求经 `ElevationBroker` 白名单与 ACL 校验后拉起，其余请求直接复用
/// `dispatch_agent_request`。
pub fn dispatch_service_request<L: ElevatedLauncher>(
    handle: &RuntimeHandle,
    broker: &ElevationBroker<L>,
    authorized_caller: &CallerIdentity,
    expected_token: Option<&str>,
    req: IpcRequest,
    stop: &Arc<AtomicBool>,
) -> IpcResponse {
    match req {
        IpcRequest::LaunchElevated { task, auth_token } => {
            // 若配置了本机鉴权令牌，则仅令牌精确匹配时才授予合法调用方身份
            let effective_caller = match expected_token {
                Some(expected) if auth_token.as_deref() == Some(expected) => {
                    authorized_caller.clone()
                }
                Some(_) => CallerIdentity {
                    principal_id: String::from("unauthenticated"),
                },
                None => authorized_caller.clone(),
            };
            let cfg = match handle.active_config() {
                Ok(cfg) => cfg,
                Err(err) => {
                    return IpcResponse::Error {
                        code: String::from("elevation_denied"),
                        message: err.to_string(),
                    };
                }
            };
            let launch_req = ElevatedLaunchRequest {
                task_name: task.clone(),
            };
            match broker.handle_request(&effective_caller, &cfg, &launch_req) {
                Ok(pid) => IpcResponse::Ack {
                    message: format!("launched elevated task `{task}` pid={pid}"),
                },
                Err(err) => IpcResponse::Error {
                    code: String::from("elevation_denied"),
                    message: err.to_string(),
                },
            }
        }
        other => dispatch_agent_request(handle, other, stop),
    }
}

/// 处理单次本机 IPC 短连接：读取一行请求帧、执行回调并回写响应帧。
fn handle_connection<R: Read, W: Write>(
    reader_stream: R,
    mut writer_stream: W,
    handler: &Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync>,
) {
    let mut reader = BufReader::new(reader_stream);
    match read_ndjson::<_, IpcRequest>(&mut reader) {
        Ok(Some(req)) => {
            let resp = handler(req);
            let _ = write_ndjson(&mut writer_stream, &resp);
        }
        Ok(None) => {}
        Err(err) => {
            let resp = IpcResponse::Error {
                code: String::from("invalid_request"),
                message: err.to_string(),
            };
            let _ = write_ndjson(&mut writer_stream, &resp);
        }
    }
}

/// Unix 平台基于 `UnixListener` / `UnixStream` 的轻量单次请求-响应辅助。
#[cfg(unix)]
pub mod unix_transport {
    use std::fs::{self, Permissions};
    use std::io::BufReader;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    use super::{IpcRequest, IpcResponse, read_ndjson, write_ndjson};
    use crate::CoreError;

    /// 绑定指定 Unix Domain Socket 路径，清理残留旧文件并将权限严格限制为 `0600`。
    pub fn bind_socket(path: &Path) -> Result<UnixListener, CoreError> {
        if path.exists() {
            fs::remove_file(path)?;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(path)?;
        fs::set_permissions(path, Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    /// 向本机 Unix Domain Socket 发送一条控制请求并等待单条响应。
    pub fn send_request(path: &Path, req: &IpcRequest) -> Result<IpcResponse, CoreError> {
        let mut stream = UnixStream::connect(path)?;
        write_ndjson(&mut stream, req)?;
        let mut reader = BufReader::new(stream);
        read_ndjson(&mut reader)?
            .ok_or_else(|| CoreError::Process(String::from("IPC peer closed without response")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use crate::PlatformKind;
    use crate::broker::{SystemElevatedLauncher, current_principal_id};
    use crate::config::LoadContext;
    use crate::runtime::AgentRuntime;
    use crate::supervisor::TaskState;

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

    fn short_echo_command_toml() -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "command = \"cmd\"\nargs = [\"/C\", \"echo ok\"]"
        }
        #[cfg(not(target_os = "windows"))]
        {
            "command = \"sh\"\nargs = [\"-c\", \"echo ok\"]"
        }
    }

    #[test]
    fn roundtrips_ndjson_requests_and_responses_in_memory() {
        let mut buf: Vec<u8> = Vec::new();
        let req = IpcRequest::Restart {
            task: String::from("example-daemon"),
        };
        let shutdown_req = IpcRequest::Shutdown;
        let resp = IpcResponse::Ack {
            message: String::from("restarted"),
        };

        write_ndjson(&mut buf, &req).expect("write req");
        write_ndjson(&mut buf, &shutdown_req).expect("write shutdown req");
        write_ndjson(&mut buf, &resp).expect("write resp");

        let mut reader = BufReader::new(Cursor::new(buf));
        let decoded_req: IpcRequest = read_ndjson(&mut reader)
            .expect("read req")
            .expect("some req");
        let decoded_shutdown: IpcRequest = read_ndjson(&mut reader)
            .expect("read shutdown req")
            .expect("some shutdown req");
        let decoded_resp: IpcResponse = read_ndjson(&mut reader)
            .expect("read resp")
            .expect("some resp");
        let eof: Option<IpcResponse> = read_ndjson(&mut reader).expect("read eof");

        assert_eq!(decoded_req, req);
        assert_eq!(decoded_shutdown, IpcRequest::Shutdown);
        assert_eq!(decoded_resp, resp);
        assert!(eof.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_roundtrips_real_local_ipc() {
        let tmp = TempDir::new().expect("create temp dir");
        let sock_path = tmp.path().join("pengj-env-test.sock");
        let listener = unix_transport::bind_socket(&sock_path).expect("bind socket");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let req: IpcRequest = read_ndjson(&mut reader)
                .expect("read req")
                .expect("some req");
            assert_eq!(req, IpcRequest::Reload);
            write_ndjson(
                &mut stream,
                &IpcResponse::Ack {
                    message: String::from("reloaded"),
                },
            )
            .expect("write resp");
        });

        let resp =
            unix_transport::send_request(&sock_path, &IpcRequest::Reload).expect("client request");
        assert_eq!(
            resp,
            IpcResponse::Ack {
                message: String::from("reloaded"),
            }
        );
        server.join().expect("join server");
    }

    /// 跨平台（TCP loopback）端到端测试：覆盖 Status -> Reload -> Restart -> Stop -> Logs -> Shutdown。
    #[test]
    fn tcp_ipc_server_dispatches_full_agent_lifecycle() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        let logs_dir = state_dir.join("logs");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::create_dir_all(&logs_dir).expect("create logs dir");

        let main_cfg = cfg_dir.join("config.toml");
        fs::write(
            &main_cfg,
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
"#,
        )
        .expect("write initial config");
        fs::write(
            logs_dir.join("example-daemon.log"),
            "[1][stdout] first\n[2][stdout] second\n[3][stdout] third\n",
        )
        .expect("write log file");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir)
            .expect("create runtime")
            .into_handle();
        let stop = Arc::new(AtomicBool::new(false));

        let handler_handle = handle.clone();
        let handler_stop = Arc::clone(&stop);
        let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> =
            Arc::new(move |req| dispatch_agent_request(&handler_handle, req, &handler_stop));

        let server = spawn_ipc_server("tcp://127.0.0.1:0", handler, Arc::clone(&stop))
            .expect("spawn tcp ipc server");
        let endpoint = server.bound_endpoint().to_string();
        assert!(endpoint.starts_with("tcp://127.0.0.1:"));

        // 1. Status
        let status_resp = send_ipc_request(&endpoint, &IpcRequest::Status).expect("send status");
        match status_resp {
            IpcResponse::Status { tasks } => {
                assert_eq!(tasks.len(), 1);
                assert_eq!(tasks[0].name, "example-daemon");
            }
            other => panic!("unexpected status response: {other:?}"),
        }

        // 2. Reload（修改配置新增任务后热重载）
        fs::write(
            &main_cfg,
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"

[[tasks]]
name = "example-app"
command = "example-app"
kind = "gui_app"
"#,
        )
        .expect("update config");
        let reload_resp = send_ipc_request(&endpoint, &IpcRequest::Reload).expect("send reload");
        assert_eq!(
            reload_resp,
            IpcResponse::Ack {
                message: String::from("reloaded"),
            }
        );

        let status_after_reload =
            send_ipc_request(&endpoint, &IpcRequest::Status).expect("send status after reload");
        match status_after_reload {
            IpcResponse::Status { tasks } => assert_eq!(tasks.len(), 2),
            other => panic!("unexpected status response after reload: {other:?}"),
        }

        // 3. Stop -> 4. Restart
        let stop_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::Stop {
                task: String::from("example-daemon"),
            },
        )
        .expect("send stop");
        assert!(matches!(stop_resp, IpcResponse::Ack { .. }));

        let status_after_stop =
            send_ipc_request(&endpoint, &IpcRequest::Status).expect("send status after stop");
        match status_after_stop {
            IpcResponse::Status { tasks } => {
                let daemon = tasks
                    .iter()
                    .find(|t| t.name == "example-daemon")
                    .expect("daemon present");
                assert_eq!(daemon.state, TaskState::Stopped);
            }
            other => panic!("unexpected status response after stop: {other:?}"),
        }

        let restart_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::Restart {
                task: String::from("example-daemon"),
            },
        )
        .expect("send restart");
        assert!(matches!(restart_resp, IpcResponse::Ack { .. }));

        let status_after_restart =
            send_ipc_request(&endpoint, &IpcRequest::Status).expect("send status after restart");
        match status_after_restart {
            IpcResponse::Status { tasks } => {
                let daemon = tasks
                    .iter()
                    .find(|t| t.name == "example-daemon")
                    .expect("daemon present");
                assert_eq!(daemon.state, TaskState::Pending);
            }
            other => panic!("unexpected status response after restart: {other:?}"),
        }

        // 5. Logs 与 LaunchElevated 作用域拦截
        let logs_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::Logs {
                task: String::from("example-daemon"),
                lines: 2,
            },
        )
        .expect("send logs");
        assert_eq!(
            logs_resp,
            IpcResponse::Logs {
                task: String::from("example-daemon"),
                lines: vec![
                    String::from("[2][stdout] second"),
                    String::from("[3][stdout] third"),
                ],
            }
        );

        let elevated_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("example-daemon"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send launch elevated");
        match elevated_resp {
            IpcResponse::Error { code, .. } => assert_eq!(code, "unsupported_scope"),
            other => panic!("expected unsupported_scope error, got: {other:?}"),
        }

        // 6. Shutdown 并验证优雅退出
        let shutdown_resp =
            send_ipc_request(&endpoint, &IpcRequest::Shutdown).expect("send shutdown");
        assert!(matches!(shutdown_resp, IpcResponse::Ack { .. }));
        assert!(stop.load(Ordering::SeqCst));
        server.join();
    }

    /// 跨平台（TCP loopback）端到端测试：覆盖 `service` 作用域提权白名单、拒绝拦截、`strict_elevated_acl` 与优雅退出。
    #[test]
    fn tcp_ipc_service_dispatches_elevated_broker_and_strict_acl() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let sys_dir = tmp.path().join("system");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::create_dir_all(&sys_dir).expect("create system dir");

        let short_cmd = short_echo_command_toml();
        let main_cfg = cfg_dir.join("config.toml");
        let user_cfg_content = format!(
            r#"
[[tasks]]
name = "example-admin"
{short_cmd}
kind = "oneshot_script"
scope = "system"
privilege = "elevated"

[[tasks]]
name = "example-daemon"
{short_cmd}
kind = "daemon"
scope = "system"
privilege = "user"
"#
        );
        fs::write(&main_cfg, &user_cfg_content).expect("write user config");

        fs::write(
            sys_dir.join("config.toml"),
            format!(
                r#"
[[tasks]]
name = "example-sys-admin"
{short_cmd}
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#
            ),
        )
        .expect("write system config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new_system(ctx, Some(sys_dir), state_dir.clone())
            .expect("create system runtime")
            .into_handle();
        let principal = current_principal_id();
        let broker = Arc::new(ElevationBroker::new(
            principal.clone(),
            SystemElevatedLauncher::with_log_dir(state_dir.join("logs")),
        ));
        let caller = CallerIdentity {
            principal_id: principal,
        };
        let stop = Arc::new(AtomicBool::new(false));

        let handler_handle = handle.clone();
        let handler_broker = Arc::clone(&broker);
        let handler_stop = Arc::clone(&stop);
        let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> = Arc::new(move |req| {
            dispatch_service_request(
                &handler_handle,
                &handler_broker,
                &caller,
                Some("test-secret-token"),
                req,
                &handler_stop,
            )
        });

        let server = spawn_ipc_server("tcp://127.0.0.1:0", handler, Arc::clone(&stop))
            .expect("spawn service tcp ipc server");
        let endpoint = server.bound_endpoint().to_string();

        // 1. 合法 Elevated 白名单任务应返回 Ack 且包含 pid=
        let ok_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("example-admin"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send elevated launch");
        match ok_resp {
            IpcResponse::Ack { message } => {
                assert!(
                    message.contains("pid="),
                    "expected ack message containing `pid=`, got: {message}"
                );
            }
            other => panic!("expected Ack for elevated task, got: {other:?}"),
        }

        // 2. 普通权限任务与未注册任务均返回 elevation_denied
        let user_priv_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("example-daemon"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send user privilege launch");
        match user_priv_resp {
            IpcResponse::Error { code, .. } => assert_eq!(code, "elevation_denied"),
            other => panic!("expected elevation_denied for user task, got: {other:?}"),
        }

        let unknown_resp = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("unregistered-admin"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send unknown task launch");
        match unknown_resp {
            IpcResponse::Error { code, .. } => assert_eq!(code, "elevation_denied"),
            other => panic!("expected elevation_denied for unknown task, got: {other:?}"),
        }

        // 3. 开启 strict_elevated_acl = true 并热重载后：用户目录任务被拒，system_only_dir 任务放行
        let strict_cfg = format!("[runtime]\nstrict_elevated_acl = true\n{user_cfg_content}");
        fs::write(&main_cfg, strict_cfg).expect("enable strict_elevated_acl");
        let reload_resp = send_ipc_request(&endpoint, &IpcRequest::Reload).expect("reload strict");
        assert_eq!(
            reload_resp,
            IpcResponse::Ack {
                message: String::from("reloaded"),
            }
        );

        let user_dir_denied = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("example-admin"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send user-dir task under strict acl");
        match user_dir_denied {
            IpcResponse::Error { code, .. } => assert_eq!(code, "elevation_denied"),
            other => panic!("expected elevation_denied under strict acl, got: {other:?}"),
        }

        let sys_dir_allowed = send_ipc_request(
            &endpoint,
            &IpcRequest::LaunchElevated {
                task: String::from("example-sys-admin"),
                auth_token: Some(String::from("test-secret-token")),
            },
        )
        .expect("send system-dir task under strict acl");
        match sys_dir_allowed {
            IpcResponse::Ack { message } => {
                assert!(
                    message.contains("pid="),
                    "expected ack message containing `pid=`, got: {message}"
                );
            }
            other => panic!("expected Ack for system-dir task, got: {other:?}"),
        }

        // 4. Shutdown 优雅退出
        let shutdown_resp =
            send_ipc_request(&endpoint, &IpcRequest::Shutdown).expect("send service shutdown");
        assert!(matches!(shutdown_resp, IpcResponse::Ack { .. }));
        assert!(stop.load(Ordering::SeqCst));
        server.join();
    }

    /// Unix 平台端到端测试：验证 Unix Socket 0600 权限、完整控制流与退出时自动清理 socket 文件。
    #[cfg(unix)]
    #[test]
    fn unix_ipc_server_enforces_0600_permissions_and_cleans_up_on_shutdown() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("config");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create config dir");
        fs::write(
            cfg_dir.join("config.toml"),
            r#"
[[tasks]]
name = "example-daemon"
command = "example-daemon"
kind = "daemon"
"#,
        )
        .expect("write config");

        let ctx = test_load_context(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new(ctx, state_dir)
            .expect("create runtime")
            .into_handle();
        let stop = Arc::new(AtomicBool::new(false));

        let handler_handle = handle.clone();
        let handler_stop = Arc::clone(&stop);
        let handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync> =
            Arc::new(move |req| dispatch_agent_request(&handler_handle, req, &handler_stop));

        let sock_path = tmp.path().join("agent.sock");
        let endpoint = sock_path.to_string_lossy().into_owned();
        let server =
            spawn_ipc_server(&endpoint, handler, Arc::clone(&stop)).expect("spawn unix ipc server");
        assert_eq!(server.bound_endpoint(), endpoint);

        let mode = fs::metadata(&sock_path)
            .expect("stat unix socket")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "unix socket permissions must be 0600");

        assert!(matches!(
            send_ipc_request(&endpoint, &IpcRequest::Status).expect("status"),
            IpcResponse::Status { .. }
        ));
        assert!(matches!(
            send_ipc_request(&endpoint, &IpcRequest::Reload).expect("reload"),
            IpcResponse::Ack { .. }
        ));
        assert!(matches!(
            send_ipc_request(
                &endpoint,
                &IpcRequest::Restart {
                    task: String::from("example-daemon"),
                },
            )
            .expect("restart"),
            IpcResponse::Ack { .. }
        ));
        assert!(matches!(
            send_ipc_request(
                &endpoint,
                &IpcRequest::Stop {
                    task: String::from("example-daemon"),
                },
            )
            .expect("stop"),
            IpcResponse::Ack { .. }
        ));
        assert!(matches!(
            send_ipc_request(&endpoint, &IpcRequest::Shutdown).expect("shutdown"),
            IpcResponse::Ack { .. }
        ));

        server.join();
        assert!(
            !sock_path.exists(),
            "unix socket file should be removed after graceful shutdown"
        );
    }

    #[test]
    fn service_ipc_rejects_missing_or_wrong_auth_token() {
        let tmp = TempDir::new().expect("create temp dir");
        let cfg_dir = tmp.path().join("cfg");
        let state_dir = tmp.path().join("state");
        fs::create_dir_all(&cfg_dir).expect("create cfg dir");
        fs::write(
            cfg_dir.join("config.toml"),
            r#"
[[tasks]]
name = "example-admin"
command = "echo"
kind = "oneshot_script"
scope = "system"
privilege = "elevated"
"#,
        )
        .expect("write config");

        let ctx = LoadContext::from_host(cfg_dir, state_dir.clone());
        let handle = AgentRuntime::new_system(ctx, None, state_dir.clone())
            .expect("init system runtime")
            .into_handle();
        let principal = String::from("test-principal");
        let broker = ElevationBroker::new(
            principal.clone(),
            crate::broker::SystemElevatedLauncher::default(),
        );
        let caller = CallerIdentity {
            principal_id: principal,
        };
        let stop = Arc::new(AtomicBool::new(false));

        let resp_missing = dispatch_service_request(
            &handle,
            &broker,
            &caller,
            Some("expected-secret"),
            IpcRequest::LaunchElevated {
                task: String::from("example-admin"),
                auth_token: None,
            },
            &stop,
        );
        assert!(matches!(
            resp_missing,
            IpcResponse::Error { ref code, .. } if code == "elevation_denied"
        ));

        let resp_wrong = dispatch_service_request(
            &handle,
            &broker,
            &caller,
            Some("expected-secret"),
            IpcRequest::LaunchElevated {
                task: String::from("example-admin"),
                auth_token: Some(String::from("wrong-secret")),
            },
            &stop,
        );
        assert!(matches!(
            resp_wrong,
            IpcResponse::Error { ref code, .. } if code == "elevation_denied"
        ));
    }

    #[test]
    fn task_snapshot_ndjson_roundtrips_last_exit_code_and_defaults_legacy_json() {
        use crate::{RuntimeScope, TaskFingerprint, TaskKind};

        // 带 last_exit_code 的新快照应完整往返
        let fp: TaskFingerprint = serde_json::from_str("\"fp-test\"").expect("parse fingerprint");
        let resp = IpcResponse::Status {
            tasks: vec![TaskSnapshot {
                name: String::from("example-daemon"),
                kind: TaskKind::Daemon,
                scope: RuntimeScope::User,
                state: TaskState::Failed,
                pid: None,
                consecutive_failures: 2,
                restart_count: 1,
                next_restart_at_ms: None,
                fingerprint: fp,
                last_exit_code: Some(42),
            }],
        };
        let mut buf = Vec::new();
        write_ndjson(&mut buf, &resp).expect("write status with exit code");
        let mut reader = BufReader::new(Cursor::new(buf));
        let decoded: IpcResponse = read_ndjson(&mut reader)
            .expect("read status")
            .expect("some status");
        assert_eq!(decoded, resp);

        // 缺少 last_exit_code 字段的旧版 JSON 应向后兼容反序列化为 None
        let legacy_line = r#"{"status":"status","tasks":[{"name":"legacy-task","kind":"daemon","scope":"user","state":"running","pid":99,"consecutive_failures":0,"restart_count":0,"next_restart_at_ms":null,"fingerprint":"fp-legacy"}]}"#;
        let mut legacy_reader =
            BufReader::new(Cursor::new(format!("{legacy_line}\n").into_bytes()));
        let legacy_decoded: IpcResponse = read_ndjson(&mut legacy_reader)
            .expect("read legacy status")
            .expect("some legacy status");
        match legacy_decoded {
            IpcResponse::Status { tasks } => {
                assert_eq!(tasks.len(), 1);
                assert_eq!(tasks[0].name, "legacy-task");
                assert_eq!(tasks[0].last_exit_code, None);
            }
            other => panic!("expected Status response, got: {other:?}"),
        }
    }

    #[test]
    fn shutdown_preserve_sets_preserve_flag_while_plain_shutdown_clears_it() {
        let tmp = TempDir::new().expect("create temp dir");
        fs::write(tmp.path().join("config.toml"), "").expect("write empty config");
        let ctx = LoadContext {
            platform: PlatformKind::Linux,
            hostname: String::from("test-host"),
            username: String::from("tester"),
            env_vars: std::collections::BTreeMap::new(),
            extra_profiles: Vec::new(),
            config_dir: tmp.path().to_path_buf(),
            data_dir: tmp.path().to_path_buf(),
            home_dir: tmp.path().to_path_buf(),
        };
        let rt = AgentRuntime::new(ctx, tmp.path().join("state")).expect("create runtime");
        let handle = rt.into_handle();
        let stop = Arc::new(AtomicBool::new(false));

        let resp = dispatch_agent_request(&handle, IpcRequest::ShutdownPreserve, &stop);
        assert!(matches!(resp, IpcResponse::Ack { .. }));
        assert!(stop.load(Ordering::SeqCst));
        assert!(handle.take_preserve_on_shutdown());

        stop.store(false, Ordering::SeqCst);
        let resp2 = dispatch_agent_request(&handle, IpcRequest::Shutdown, &stop);
        assert!(matches!(resp2, IpcResponse::Ack { .. }));
        assert!(stop.load(Ordering::SeqCst));
        assert!(!handle.take_preserve_on_shutdown());
    }
}
