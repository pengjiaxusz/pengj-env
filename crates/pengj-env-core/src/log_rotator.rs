use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use crate::{CoreError, LogConfig};

pub struct RotatingLogWriter {
    base_path: PathBuf,
    config: LogConfig,
    file: File,
    current_bytes: u64,
}

impl RotatingLogWriter {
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

pub fn rotated_path(base_path: &Path, index: usize) -> PathBuf {
    let mut name = base_path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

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
        opts.share_mode(0x1 | 0x2 | 0x4);
    }
    Ok(opts.open(base_path)?)
}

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
