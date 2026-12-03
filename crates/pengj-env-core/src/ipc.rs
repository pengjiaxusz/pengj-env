//! 本机 NDJSON 控制面 IPC 协议与传输封装（ADR-0004）。
//!
//! 帧编解码基于标准 `Read` / `Write`，在内存缓冲区与临时 Unix Socket 上均可
//! 零真机依赖完成完整集成测试。

use std::io::{BufRead, BufReader, Read, Write};

use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::supervisor::TaskSnapshot;

/// 客户端发往 `Service` 或 `Agent` 的控制面请求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Reload,
    Restart { task: String },
    Stop { task: String },
    Logs { task: String, lines: usize },
    LaunchElevated { task: String },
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
        format!(r"\\.\pipe\pengj-env-{scope_name}")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let runtime_dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| String::from("/tmp"));
        format!("{runtime_dir}/pengj-env-{scope_name}.sock")
    }
}

/// Unix 平台基于 `UnixListener` / `UnixStream` 的轻量单次请求-响应辅助。
#[cfg(unix)]
pub mod unix_transport {
    use std::fs;
    use std::io::BufReader;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::Path;

    use super::{IpcRequest, IpcResponse, read_ndjson, write_ndjson};
    use crate::CoreError;

    /// 绑定指定 Unix Domain Socket 路径并清理残留旧文件。
    pub fn bind_socket(path: &Path) -> Result<UnixListener, CoreError> {
        if path.exists() {
            fs::remove_file(path)?;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(UnixListener::bind(path)?)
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
    use std::io::Cursor;

    #[test]
    fn roundtrips_ndjson_requests_and_responses_in_memory() {
        let mut buf: Vec<u8> = Vec::new();
        let req = IpcRequest::Restart {
            task: String::from("example-daemon"),
        };
        let resp = IpcResponse::Ack {
            message: String::from("restarted"),
        };

        write_ndjson(&mut buf, &req).expect("write req");
        write_ndjson(&mut buf, &resp).expect("write resp");

        let mut reader = BufReader::new(Cursor::new(buf));
        let decoded_req: IpcRequest = read_ndjson(&mut reader)
            .expect("read req")
            .expect("some req");
        let decoded_resp: IpcResponse = read_ndjson(&mut reader)
            .expect("read resp")
            .expect("some resp");
        let eof: Option<IpcResponse> = read_ndjson(&mut reader).expect("read eof");

        assert_eq!(decoded_req, req);
        assert_eq!(decoded_resp, resp);
        assert!(eof.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_roundtrips_real_local_ipc() {
        use std::thread;
        use tempfile::TempDir;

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
}
