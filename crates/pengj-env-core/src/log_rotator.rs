//! 单任务独立轮转日志写入与末尾读取模块（M2）。

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::{CoreError, LogConfig};

/// 面向单个受管任务的轮转日志写入器。
pub struct RotatingLogWriter {
    base_path: PathBuf,
    config: LogConfig,
    file: File,
    current_bytes: u64,
}

impl RotatingLogWriter {
    /// 打开或创建指定任务的日志文件，并自动补齐父目录。
    pub fn open(base_path: PathBuf, config: LogConfig) -> Result<Self, CoreError> {
        if let Some(parent) = base_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&base_path)?;
        let current_bytes = file.metadata()?.len();
        Ok(Self {
            base_path,
            config,
            file,
            current_bytes,
        })
    }

    /// 写入带时间戳与流标识（`stdout` / `stderr` / `system`）的一行日志，必要时自动轮转。
    pub fn write_line(
        &mut self,
        timestamp_ms: u64,
        stream: &str,
        message: &str,
    ) -> Result<(), CoreError> {
        let formatted = format!("[{timestamp_ms}][{stream}] {message}\n");
        let incoming = formatted.len() as u64;

        if self.config.max_bytes > 0
            && self.current_bytes > 0
            && self.current_bytes.saturating_add(incoming) > self.config.max_bytes
        {
            self.rotate()?;
        }

        self.file.write_all(formatted.as_bytes())?;
        self.file.flush()?;
        self.current_bytes = self.current_bytes.saturating_add(incoming);
        Ok(())
    }

    /// 返回当前主日志文件路径。
    pub fn path(&self) -> &Path {
        &self.base_path
    }

    fn rotate(&mut self) -> Result<(), CoreError> {
        self.file.flush()?;

        if self.config.max_files == 0 {
            self.file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&self.base_path)?;
            self.current_bytes = 0;
            return Ok(());
        }

        // 从最旧备份往新备份顺序顺移，超出 max_files 的自动覆盖淘汰
        for idx in (1..=self.config.max_files).rev() {
            let src = if idx == 1 {
                self.base_path.clone()
            } else {
                rotated_path(&self.base_path, idx - 1)
            };
            let dst = rotated_path(&self.base_path, idx);
            if src.exists() {
                if dst.exists() {
                    fs::remove_file(&dst)?;
                }
                fs::rename(&src, &dst)?;
            }
        }

        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.base_path)?;
        self.current_bytes = 0;
        Ok(())
    }
}

/// 生成第 `index` 份轮转备份路径（如 `example.log.1`）。
pub fn rotated_path(base_path: &Path, index: usize) -> PathBuf {
    let mut name = base_path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

/// 为解耦守护进程打开直接重定向日志文件句柄（启动前按需轮转，运行期内核级原子追加）。
///
/// 相比父进程管道 + 后台日志泵，直接句柄重定向可保证父进程（Service/Agent）升级重启时
/// 子进程不会遭遇 `ERROR_BROKEN_PIPE` / `SIGPIPE`。Windows 上显式开启读写删共享模式，
/// 避免日志查看与后续维护操作命中 Sharing Violation。
pub fn open_detached_log_file(base_path: &Path, config: &LogConfig) -> Result<File, CoreError> {
    if let Some(parent) = base_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if config.max_bytes > 0
        && let Ok(meta) = fs::metadata(base_path)
        && meta.len() >= config.max_bytes
    {
        if config.max_files == 0 {
            let _ = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(base_path);
        } else {
            for idx in (1..=config.max_files).rev() {
                let src = if idx == 1 {
                    base_path.to_path_buf()
                } else {
                    rotated_path(base_path, idx - 1)
                };
                let dst = rotated_path(base_path, idx);
                if src.exists() {
                    let _ = fs::remove_file(&dst);
                    // Windows 上若旧进程仍持有句柄，重命名可能失败；此时跳过启动前轮转并继续追加
                    let _ = fs::rename(&src, &dst);
                }
            }
        }
    }

    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ (0x1) | FILE_SHARE_WRITE (0x2) | FILE_SHARE_DELETE (0x4)
        opts.share_mode(0x1 | 0x2 | 0x4);
    }
    Ok(opts.open(base_path)?)
}

/// 读取任务主日志文件的末尾 `max_lines` 行。
pub fn read_tail_lines(path: &Path, max_lines: usize) -> Result<Vec<String>, CoreError> {
    if !path.exists() || max_lines == 0 {
        return Ok(Vec::new());
    }
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut lines: Vec<String> = Vec::new();
    for line in reader.lines() {
        lines.push(line?);
    }
    if lines.len() > max_lines {
        Ok(lines.split_off(lines.len() - max_lines))
    } else {
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rotates_files_when_exceeding_max_bytes_and_reads_tail() {
        let tmp = TempDir::new().expect("create temp dir");
        let log_path = tmp.path().join("logs").join("example-daemon.log");
        let cfg = LogConfig {
            max_bytes: 64,
            max_files: 2,
        };

        let mut writer = RotatingLogWriter::open(log_path.clone(), cfg).expect("open rotator");
        for i in 0..8 {
            writer
                .write_line(1_000 + i, "stdout", &format!("line payload number {i}"))
                .expect("write line");
        }

        assert!(log_path.exists());
        assert!(rotated_path(&log_path, 1).exists());
        assert!(rotated_path(&log_path, 2).exists());
        // 超过 max_files=2 的第 3 份不应存在
        assert!(!rotated_path(&log_path, 3).exists());

        let tail = read_tail_lines(&log_path, 2).expect("read tail");
        assert!(!tail.is_empty());
        assert!(tail.last().expect("last line").contains("line payload"));
    }

    #[test]
    fn open_detached_log_file_rotates_oversized_log_before_appending() {
        let tmp = TempDir::new().expect("create temp dir");
        let log_path = tmp.path().join("logs").join("detached.log");
        fs::create_dir_all(log_path.parent().unwrap()).expect("mkdir");
        fs::write(&log_path, "x".repeat(128)).expect("seed oversized log");

        let cfg = LogConfig {
            max_bytes: 64,
            max_files: 2,
        };
        let mut file = open_detached_log_file(&log_path, &cfg).expect("open detached log");
        writeln!(file, "fresh-line").expect("write fresh line");
        file.flush().expect("flush");

        assert!(rotated_path(&log_path, 1).exists());
        let content = fs::read_to_string(&log_path).expect("read active log");
        assert!(content.contains("fresh-line"));
        assert!(!content.contains("xxxxxxxx"));
    }
}
