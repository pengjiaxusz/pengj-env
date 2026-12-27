use std::io::{BufRead, BufReader, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::supervisor::terminate_host_process_tree;
use crate::{HealthCheckConfig, HealthProbe, ManagedTask};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthProbeOutcome {
    Healthy,
    Unhealthy { reason: String },
}

pub trait HealthChecker: Send + Sync {
    fn check(&self, task: &ManagedTask, config: &HealthCheckConfig) -> HealthProbeOutcome;

    fn prefers_background(&self) -> bool {
        false
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct HostHealthChecker;

impl HealthChecker for HostHealthChecker {
    fn check(&self, task: &ManagedTask, config: &HealthCheckConfig) -> HealthProbeOutcome {
        let timeout = Duration::from_millis(config.timeout_ms.max(1));
        match &config.probe {
            HealthProbe::Tcp { addr } => check_tcp_probe(addr, timeout),
            HealthProbe::Http { url } => check_http_probe(url, timeout),
            HealthProbe::Command { program, args } => {
                check_command_probe(task, program, args, timeout)
            }
        }
    }

    fn prefers_background(&self) -> bool {
        true
    }
}

pub fn check_tcp_probe(addr: &str, timeout: Duration) -> HealthProbeOutcome {
    let deadline = Instant::now() + timeout;
    let addrs: Vec<_> = match addr.to_socket_addrs() {
        Ok(iter) => iter.collect(),
        Err(err) => {
            return HealthProbeOutcome::Unhealthy {
                reason: format!("tcp health check `{addr}` resolve failed: {err}"),
            };
        }
    };
    if addrs.is_empty() {
        return HealthProbeOutcome::Unhealthy {
            reason: format!("tcp health check `{addr}` resolved to no addresses"),
        };
    }

    let mut last_err = None;
    for sock_addr in addrs {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return HealthProbeOutcome::Unhealthy {
                reason: format!(
                    "tcp health check `{addr}` timed out after {}ms",
                    timeout.as_millis()
                ),
            };
        };
        if remaining.is_zero() {
            return HealthProbeOutcome::Unhealthy {
                reason: format!(
                    "tcp health check `{addr}` timed out after {}ms",
                    timeout.as_millis()
                ),
            };
        }
        match TcpStream::connect_timeout(&sock_addr, remaining) {
            Ok(_) => return HealthProbeOutcome::Healthy,
            Err(err) => last_err = Some(err),
        }
    }

    let detail = last_err
        .map(|err| err.to_string())
        .unwrap_or_else(|| String::from("connection failed"));
    HealthProbeOutcome::Unhealthy {
        reason: format!("tcp health check `{addr}` failed: {detail}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpUrl {
    host: String,
    port: u16,
    host_header: String,
    path_and_query: String,
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, String> {
    let rest = if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        &url[7..]
    } else {
        return Err(format!("unsupported scheme in `{url}`"));
    };
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => {
            let suffix = &rest[idx..];
            if suffix.starts_with('?') {
                (&rest[..idx], format!("/{suffix}"))
            } else {
                (&rest[..idx], suffix.to_string())
            }
        }
        None => (rest, String::from("/")),
    };

    if authority.is_empty() {
        return Err(format!("missing host in `{url}`"));
    }

    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some(end_bracket) = after_bracket.find(']') else {
            return Err(format!("unclosed IPv6 literal in `{url}`"));
        };
        let host_part = &after_bracket[..end_bracket];
        let remainder = &after_bracket[end_bracket + 1..];
        let port = if remainder.is_empty() {
            80
        } else if let Some(port_str) = remainder.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port `{port_str}` in `{url}`"))?
        } else {
            return Err(format!("invalid authority `{authority}` in `{url}`"));
        };
        (host_part.to_string(), port)
    } else if let Some((host_part, port_str)) = authority.rsplit_once(':') {
        let port = port_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port `{port_str}` in `{url}`"))?;
        (host_part.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };

    if host.is_empty() {
        return Err(format!("empty host in `{url}`"));
    }

    let host_header = if host.contains(':') {
        if port == 80 {
            format!("[{host}]")
        } else {
            format!("[{host}]:{port}")
        }
    } else if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    Ok(ParsedHttpUrl {
        host,
        port,
        host_header,
        path_and_query,
    })
}

fn parse_http_status_code(status_line: &str) -> Result<u16, String> {
    let trimmed = status_line.trim();
    let mut parts = trimmed.split_whitespace();
    let Some(version) = parts.next() else {
        return Err(String::from("empty HTTP status line"));
    };
    if !version.starts_with("HTTP/") {
        return Err(format!("invalid HTTP response `{trimmed}`"));
    }
    let Some(code_str) = parts.next() else {
        return Err(format!("missing HTTP status code in `{trimmed}`"));
    };
    code_str
        .parse::<u16>()
        .map_err(|_| format!("invalid HTTP status code `{code_str}`"))
}

pub fn check_http_probe(url: &str, timeout: Duration) -> HealthProbeOutcome {
    if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        return check_https_via_curl(url, timeout);
    }

    let parsed = match parse_http_url(url) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return HealthProbeOutcome::Unhealthy {
                reason: format!("http health check `{url}` failed: {reason}"),
            };
        }
    };

    let deadline = Instant::now() + timeout;
    let target = if parsed.host.contains(':') {
        format!("[{}]:{}", parsed.host, parsed.port)
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let addrs: Vec<_> = match target.to_socket_addrs() {
        Ok(iter) => iter.collect(),
        Err(err) => {
            return HealthProbeOutcome::Unhealthy {
                reason: format!("http health check `{url}` resolve failed: {err}"),
            };
        }
    };
    if addrs.is_empty() {
        return HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` resolved to no addresses"),
        };
    }

    let mut connected = None;
    let mut last_err = None;
    for sock_addr in addrs {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return HealthProbeOutcome::Unhealthy {
                reason: format!(
                    "http health check `{url}` timed out after {}ms",
                    timeout.as_millis()
                ),
            };
        };
        if remaining.is_zero() {
            return HealthProbeOutcome::Unhealthy {
                reason: format!(
                    "http health check `{url}` timed out after {}ms",
                    timeout.as_millis()
                ),
            };
        }
        match TcpStream::connect_timeout(&sock_addr, remaining) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }

    let Some(mut stream) = connected else {
        let detail = last_err
            .map(|err| err.to_string())
            .unwrap_or_else(|| String::from("connection failed"));
        return HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` connect failed: {detail}"),
        };
    };

    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .unwrap_or_else(|| Duration::from_millis(1));
    let _ = stream.set_write_timeout(Some(remaining));
    let _ = stream.set_read_timeout(Some(remaining));

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: pengj-env-health-probe\r\n\r\n",
        parsed.path_and_query, parsed.host_header
    );
    if let Err(err) = stream.write_all(request.as_bytes()) {
        return HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` write failed: {err}"),
        };
    }

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    if let Err(err) = reader.read_line(&mut status_line) {
        return HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` read failed: {err}"),
        };
    }

    match parse_http_status_code(&status_line) {
        Ok(code) if (200..400).contains(&code) => HealthProbeOutcome::Healthy,
        Ok(code) => HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` returned status {code}"),
        },
        Err(reason) => HealthProbeOutcome::Unhealthy {
            reason: format!("http health check `{url}` failed: {reason}"),
        },
    }
}

fn check_https_via_curl(url: &str, timeout: Duration) -> HealthProbeOutcome {
    let max_time_secs = format!("{:.3}", timeout.as_secs_f64().max(0.05));
    let program = if cfg!(target_os = "windows") {
        "curl.exe"
    } else {
        "curl"
    };
    let args = vec![
        String::from("-fsS"),
        String::from("--output"),
        if cfg!(target_os = "windows") {
            String::from("NUL")
        } else {
            String::from("/dev/null")
        },
        String::from("--max-time"),
        max_time_secs,
        url.to_string(),
    ];
    let dummy_task = ManagedTask::new("https-probe", program, crate::TaskKind::OneshotScript);
    match check_command_probe(&dummy_task, program, &args, timeout) {
        HealthProbeOutcome::Healthy => HealthProbeOutcome::Healthy,
        HealthProbeOutcome::Unhealthy { reason } => HealthProbeOutcome::Unhealthy {
            reason: format!("https health check `{url}` failed: {reason}"),
        },
    }
}

pub fn check_command_probe(
    task: &ManagedTask,
    program: &str,
    args: &[String],
    timeout: Duration,
) -> HealthProbeOutcome {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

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
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return HealthProbeOutcome::Unhealthy {
                reason: format!("command health check `{program}` spawn failed: {err}"),
            };
        }
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return HealthProbeOutcome::Healthy;
                }
                let detail = status
                    .code()
                    .map(|code| format!("exited with code {code}"))
                    .unwrap_or_else(|| String::from("terminated by signal"));
                return HealthProbeOutcome::Unhealthy {
                    reason: format!("command health check `{program}` {detail}"),
                };
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    let pid = child.id();
                    let _ = terminate_host_process_tree(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    return HealthProbeOutcome::Unhealthy {
                        reason: format!(
                            "command health check `{program}` timed out after {}ms",
                            timeout.as_millis()
                        ),
                    };
                }
                let sleep_for = deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(10));
                thread::sleep(sleep_for);
            }
            Err(err) => {
                let pid = child.id();
                let _ = terminate_host_process_tree(pid);
                let _ = child.kill();
                let _ = child.wait();
                return HealthProbeOutcome::Unhealthy {
                    reason: format!("command health check `{program}` wait failed: {err}"),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;

    use crate::TaskKind;

    #[test]
    fn parses_http_urls_including_default_port_query_and_ipv6() {
        let simple = parse_http_url("http://127.0.0.1:8080/healthz?full=1").expect("parse simple");
        assert_eq!(simple.host, "127.0.0.1");
        assert_eq!(simple.port, 8080);
        assert_eq!(simple.host_header, "127.0.0.1:8080");
        assert_eq!(simple.path_and_query, "/healthz?full=1");

        let default_port = parse_http_url("http://localhost").expect("parse default port");
        assert_eq!(default_port.host, "localhost");
        assert_eq!(default_port.port, 80);
        assert_eq!(default_port.host_header, "localhost");
        assert_eq!(default_port.path_and_query, "/");

        let ipv6 = parse_http_url("http://[::1]:9090/ready").expect("parse ipv6");
        assert_eq!(ipv6.host, "::1");
        assert_eq!(ipv6.port, 9090);
        assert_eq!(ipv6.host_header, "[::1]:9090");
        assert_eq!(ipv6.path_and_query, "/ready");

        let upper = parse_http_url("HTTP://127.0.0.1:8080/HealthZ").expect("parse uppercase");
        assert_eq!(upper.host, "127.0.0.1");
        assert_eq!(upper.port, 8080);
        assert_eq!(upper.path_and_query, "/HealthZ");

        assert!(parse_http_url("ftp://example.com").is_err());
        assert!(parse_http_url("http://").is_err());
    }

    #[test]
    fn parses_http_status_lines() {
        assert_eq!(parse_http_status_code("HTTP/1.1 200 OK\r\n"), Ok(200));
        assert_eq!(
            parse_http_status_code("HTTP/1.0 503 Service Unavailable\r\n"),
            Ok(503)
        );
        assert!(parse_http_status_code("NOT_HTTP 200").is_err());
        assert!(parse_http_status_code("").is_err());
    }

    #[test]
    fn tcp_probe_succeeds_for_open_port_and_fails_for_closed_port() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("local addr").to_string();

        let accept_handle = thread::spawn(move || {
            let _ = listener.accept();
        });

        let ok = check_tcp_probe(&addr, Duration::from_millis(500));
        assert_eq!(ok, HealthProbeOutcome::Healthy);
        let _ = accept_handle.join();

        let closed_listener = TcpListener::bind("127.0.0.1:0").expect("bind temp");
        let closed_addr = closed_listener
            .local_addr()
            .expect("closed addr")
            .to_string();
        drop(closed_listener);

        let fail = check_tcp_probe(&closed_addr, Duration::from_millis(200));
        assert!(matches!(fail, HealthProbeOutcome::Unhealthy { .. }));
    }

    #[test]
    fn http_probe_distinguishes_2xx_and_5xx_responses() {
        let ok_listener = TcpListener::bind("127.0.0.1:0").expect("bind ok");
        let ok_addr = ok_listener.local_addr().expect("ok addr");
        let ok_server = thread::spawn(move || {
            if let Ok((mut stream, _)) = ok_listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            }
        });
        let ok_url = format!("http://{ok_addr}/health");
        assert_eq!(
            check_http_probe(&ok_url, Duration::from_millis(500)),
            HealthProbeOutcome::Healthy
        );
        let _ = ok_server.join();

        let err_listener = TcpListener::bind("127.0.0.1:0").expect("bind err");
        let err_addr = err_listener.local_addr().expect("err addr");
        let err_server = thread::spawn(move || {
            if let Ok((mut stream, _)) = err_listener.accept() {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let err_url = format!("http://{err_addr}/health");
        match check_http_probe(&err_url, Duration::from_millis(500)) {
            HealthProbeOutcome::Unhealthy { reason } => {
                assert!(reason.contains("503"), "unexpected reason: {reason}");
            }
            HealthProbeOutcome::Healthy => panic!("expected 503 to be unhealthy"),
        }
        let _ = err_server.join();
    }

    #[test]
    fn command_probe_handles_success_failure_and_timeout() {
        let task = ManagedTask::new("probe-test", "probe", TaskKind::Daemon);

        #[cfg(target_os = "windows")]
        let (ok_prog, ok_args, fail_prog, fail_args, slow_prog, slow_args) = (
            "cmd",
            vec![String::from("/C"), String::from("exit 0")],
            "cmd",
            vec![String::from("/C"), String::from("exit 7")],
            "powershell.exe",
            vec![
                String::from("-NoProfile"),
                String::from("-Command"),
                String::from("Start-Sleep -Seconds 5"),
            ],
        );
        #[cfg(not(target_os = "windows"))]
        let (ok_prog, ok_args, fail_prog, fail_args, slow_prog, slow_args) = (
            "sh",
            vec![String::from("-c"), String::from("exit 0")],
            "sh",
            vec![String::from("-c"), String::from("exit 7")],
            "sh",
            vec![String::from("-c"), String::from("sleep 5")],
        );

        assert_eq!(
            check_command_probe(&task, ok_prog, &ok_args, Duration::from_secs(2)),
            HealthProbeOutcome::Healthy
        );

        match check_command_probe(&task, fail_prog, &fail_args, Duration::from_secs(2)) {
            HealthProbeOutcome::Unhealthy { reason } => {
                assert!(reason.contains('7'), "expected exit code 7 in: {reason}");
            }
            HealthProbeOutcome::Healthy => panic!("expected non-zero command to fail"),
        }

        match check_command_probe(&task, slow_prog, &slow_args, Duration::from_millis(80)) {
            HealthProbeOutcome::Unhealthy { reason } => {
                assert!(
                    reason.contains("timed out"),
                    "expected timeout reason, got: {reason}"
                );
            }
            HealthProbeOutcome::Healthy => panic!("expected slow command to time out"),
        }
    }
}
