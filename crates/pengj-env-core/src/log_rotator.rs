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

pub fn enforce_detached_log_cap(base_path: &Path, config: &LogConfig) -> Result<bool, CoreError> {
    if config.max_bytes == 0 {
        return Ok(false);
    }
    let meta = match fs::metadata(base_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(CoreError::Io(err)),
    };
    if meta.len() < config.max_bytes {
        return Ok(false);
    }

    if config.max_files > 0 {
        for idx in (2..=config.max_files).rev() {
            let src = rotated_path(base_path, idx - 1);
            let dst = rotated_path(base_path, idx);
            if src.exists() {
                if dst.exists() {
                    fs::remove_file(&dst)?;
                }
                fs::rename(&src, &dst)?;
            }
        }
        let first_backup = rotated_path(base_path, 1);
        copy_shared_file(base_path, &first_backup)?;
    }

    let mut truncate_opts = OpenOptions::new();
    truncate_opts.write(true);
    configure_shared_open_options(&mut truncate_opts);
    let file = truncate_opts.open(base_path)?;
    file.set_len(0)?;
    Ok(true)
}

fn copy_shared_file(src: &Path, dst: &Path) -> Result<(), CoreError> {
    let mut read_opts = OpenOptions::new();
    read_opts.read(true);
    configure_shared_open_options(&mut read_opts);
    let mut reader = read_opts.open(src)?;
    let mut writer = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(dst)?;
    std::io::copy(&mut reader, &mut writer)?;
    writer.flush()?;
    Ok(())
}

fn configure_shared_open_options(opts: &mut OpenOptions) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0x1 | 0x2 | 0x4);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = opts;
    }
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
    configure_shared_open_options(&mut opts);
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

    #[test]
    fn enforce_detached_log_cap_rotates_and_truncates_open_append_file_without_pipe() {
        let tmp = TempDir::new().expect("create temp dir");
        let log_path = tmp.path().join("logs").join("live-detached.log");
        let cfg = LogConfig {
            max_bytes: 64,
            max_files: 2,
        };
        let mut live_handle =
            open_detached_log_file(&log_path, &cfg).expect("open live detached log");
        writeln!(live_handle, "{}", "a".repeat(80)).expect("write oversized payload");
        live_handle.flush().expect("flush");

        assert!(
            enforce_detached_log_cap(&log_path, &cfg).expect("enforce cap"),
            "oversized log should trigger copytruncate rotation"
        );
        assert_eq!(fs::metadata(&log_path).expect("meta").len(), 0);
        assert!(
            fs::read_to_string(rotated_path(&log_path, 1))
                .expect("read backup 1")
                .contains(&"a".repeat(80))
        );

        writeln!(live_handle, "after-truncate").expect("append after truncate");
        live_handle.flush().expect("flush after truncate");
        let active = fs::read_to_string(&log_path).expect("read active log");
        assert_eq!(active, "after-truncate\n");
    }

    #[test]
    fn enforce_detached_log_cap_handles_zero_max_files_limits_and_backup_bound() {
        let tmp = TempDir::new().expect("create temp dir");
        let log_path = tmp.path().join("logs").join("cap-boundary.log");
        let unlimited = LogConfig {
            max_bytes: 0,
            max_files: 2,
        };
        assert!(!enforce_detached_log_cap(&log_path, &unlimited).expect("missing unlimited"));

        let truncate_only = LogConfig {
            max_bytes: 32,
            max_files: 0,
        };
        assert!(!enforce_detached_log_cap(&log_path, &truncate_only).expect("missing file"));

        let mut file = open_detached_log_file(&log_path, &truncate_only).expect("open");
        writeln!(file, "short").expect("write short");
        file.flush().expect("flush");
        assert!(!enforce_detached_log_cap(&log_path, &truncate_only).expect("under limit"));

        writeln!(file, "{}", "z".repeat(64)).expect("write oversized");
        file.flush().expect("flush");
        assert!(enforce_detached_log_cap(&log_path, &truncate_only).expect("truncate only"));
        assert_eq!(fs::metadata(&log_path).expect("meta").len(), 0);
        assert!(!rotated_path(&log_path, 1).exists());

        let bounded = LogConfig {
            max_bytes: 16,
            max_files: 2,
        };
        for round in 1..=3 {
            writeln!(file, "round-{round}-{}", "x".repeat(20)).expect("write round");
            file.flush().expect("flush");
            assert!(enforce_detached_log_cap(&log_path, &bounded).expect("bounded rotate"));
        }
        assert!(rotated_path(&log_path, 1).exists());
        assert!(rotated_path(&log_path, 2).exists());
        assert!(!rotated_path(&log_path, 3).exists());
        assert!(
            fs::read_to_string(rotated_path(&log_path, 1))
                .expect("read .1")
                .contains("round-3")
        );
        assert!(
            fs::read_to_string(rotated_path(&log_path, 2))
                .expect("read .2")
                .contains("round-2")
        );
    }
}
