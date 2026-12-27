#[cfg(target_os = "linux")]
use std::fs;
use std::path::Path;
#[cfg(target_os = "windows")]
use std::process::{Command, Stdio};

use crate::ManagedTask;

pub fn is_host_process_running(task: &ManagedTask) -> bool {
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
        is_process_running_linux(target_name, &task.match_cmdline)
    }
    #[cfg(target_os = "windows")]
    {
        is_process_running_windows(target_name, &task.match_cmdline)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (target_name, &task.match_cmdline);
        false
    }
}

pub fn cmdline_matches_patterns(
    cmdline: &str,
    patterns: &[String],
    case_insensitive: bool,
) -> bool {
    if patterns.is_empty() {
        return true;
    }
    if cmdline.is_empty() {
        return false;
    }
    if case_insensitive {
        let lower_cmd = cmdline.to_ascii_lowercase();
        patterns
            .iter()
            .all(|pat| !pat.is_empty() && lower_cmd.contains(&pat.to_ascii_lowercase()))
    } else {
        patterns
            .iter()
            .all(|pat| !pat.is_empty() && cmdline.contains(pat.as_str()))
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_proc_cmdline(raw: &[u8]) -> String {
    let mut parts = Vec::new();
    for segment in raw.split(|b| *b == 0) {
        if segment.is_empty() {
            continue;
        }
        parts.push(String::from_utf8_lossy(segment).into_owned());
    }
    parts.join(" ")
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_image_matches(comm: &str, cmdline: &str, target_name: &str) -> bool {
    let target_bytes = target_name.as_bytes();
    let truncated_target = if target_bytes.len() > 15 {
        &target_bytes[..15]
    } else {
        target_bytes
    };
    let comm_bytes = comm.trim().as_bytes();
    if comm_bytes == target_bytes || comm_bytes == truncated_target {
        return true;
    }
    cmdline
        .split_whitespace()
        .next()
        .and_then(|argv0| Path::new(argv0).file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == target_name)
}

#[cfg(target_os = "linux")]
fn is_process_running_linux(target_name: &str, match_cmdline: &[String]) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    let self_pid = std::process::id();

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(pid_str) = file_name.to_str() else {
            continue;
        };
        if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == self_pid {
            continue;
        }
        let proc_dir = entry.path();
        let comm = fs::read_to_string(proc_dir.join("comm")).unwrap_or_default();
        let cmdline = fs::read(proc_dir.join("cmdline"))
            .map(|raw| parse_proc_cmdline(&raw))
            .unwrap_or_default();

        if !linux_image_matches(&comm, &cmdline, target_name) {
            continue;
        }
        if match_cmdline.is_empty() || cmdline_matches_patterns(&cmdline, match_cmdline, false) {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_image_name(target_name: &str) -> String {
    if target_name
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
    {
        target_name.to_owned()
    } else {
        format!("{target_name}.exe")
    }
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn parse_tasklist_csv_match(stdout: &str, image_name: &str) -> bool {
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

#[cfg(any(target_os = "windows", test))]
pub(crate) fn build_windows_cim_cmdline_script(image_name: &str, self_pid: u32) -> String {
    let escaped = image_name.replace('\'', "''");
    format!(
        "Get-CimInstance Win32_Process -Filter \"Name='{escaped}'\" | Where-Object {{ $_.ProcessId -ne {self_pid} -and $_.CommandLine }} | ForEach-Object {{ $_.CommandLine }}"
    )
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn match_windows_cmdline_lines(stdout: &str, match_cmdline: &[String]) -> bool {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .any(|line| cmdline_matches_patterns(line, match_cmdline, true))
}

#[cfg(target_os = "windows")]
fn is_process_running_windows(target_name: &str, match_cmdline: &[String]) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let image_name = windows_image_name(target_name);
    if match_cmdline.is_empty() {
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
        return parse_tasklist_csv_match(&stdout, &image_name);
    }

    let script = build_windows_cim_cmdline_script(&image_name, std::process::id());
    let Ok(output) = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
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
    match_windows_cmdline_lines(&stdout, match_cmdline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskKind;

    #[test]
    fn cmdline_patterns_require_all_substrings_and_respect_case_flag() {
        let patterns = vec![String::from("gateway.ps1"), String::from("--port=8443")];
        assert!(cmdline_matches_patterns(
            "pwsh.exe -File C:\\scripts\\gateway.ps1 --port=8443",
            &patterns,
            true
        ));
        assert!(cmdline_matches_patterns(
            "PWSH.EXE -File C:\\Scripts\\GATEWAY.PS1 --PORT=8443",
            &patterns,
            true
        ));
        assert!(!cmdline_matches_patterns(
            "PWSH.EXE -File C:\\Scripts\\GATEWAY.PS1 --PORT=8443",
            &patterns,
            false
        ));
        assert!(!cmdline_matches_patterns(
            "pwsh.exe -File C:\\scripts\\unrelated.ps1 --port=8443",
            &patterns,
            true
        ));
        assert!(!cmdline_matches_patterns("", &patterns, true));
    }

    #[test]
    fn parses_linux_proc_cmdline_and_matches_truncated_or_argv0_names() {
        let raw = b"/usr/bin/python3\0/opt/service/worker.py\0--mode=serve\0";
        let joined = parse_proc_cmdline(raw);
        assert_eq!(
            joined,
            "/usr/bin/python3 /opt/service/worker.py --mode=serve"
        );

        assert!(linux_image_matches("python3\n", &joined, "python3"));
        assert!(linux_image_matches(
            "very-long-daemo\n",
            "/usr/local/bin/very-long-daemon-name --serve",
            "very-long-daemon-name"
        ));
        assert!(!linux_image_matches("bash\n", "/bin/bash", "python3"));
    }

    #[test]
    fn parses_windows_tasklist_csv_and_cim_cmdline_output() {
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

        assert_eq!(windows_image_name("pwsh"), "pwsh.exe");
        assert_eq!(windows_image_name("pwsh.EXE"), "pwsh.EXE");

        let cim_out = concat!(
            "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo\r\n",
            "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -File D:\\svc\\bus-gateway.ps1 --port 8443\r\n"
        );
        assert!(match_windows_cmdline_lines(
            cim_out,
            &[String::from("bus-gateway.ps1"), String::from("--port 8443")]
        ));
        assert!(!match_windows_cmdline_lines(
            cim_out,
            &[String::from("other-worker.ps1")]
        ));

        let script = build_windows_cim_cmdline_script("pwsh.exe", 4242);
        assert!(script.contains("Name='pwsh.exe'"));
        assert!(script.contains("$_.ProcessId -ne 4242"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_host_probe_distinguishes_same_interpreter_by_match_cmdline() {
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::Duration;

        let marker = format!("pengj-env-cmdline-test-{}", std::process::id());
        let mut child = Command::new("sh")
            .args(["-c", &format!("sleep 10 # {marker}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn marker shell");

        thread::sleep(Duration::from_millis(50));

        let mut matched_task = ManagedTask::new("svc-match", "sh", TaskKind::Daemon);
        matched_task.if_not_running = true;
        matched_task.match_cmdline = vec![marker.clone()];

        let mut unmatched_task = ManagedTask::new("svc-other", "sh", TaskKind::Daemon);
        unmatched_task.if_not_running = true;
        unmatched_task.match_cmdline = vec![format!("{marker}-nonexistent")];

        assert!(is_host_process_running(&matched_task));
        assert!(!is_host_process_running(&unmatched_task));

        let _ = child.kill();
        let _ = child.wait();
    }
}
