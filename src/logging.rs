//! Thread-safe rotating UTF-8 file logger with automatic secret masking.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::input::mask_sensitive;

const DEFAULT_MAX_BYTES: u64 = 1024 * 1024;
const DEFAULT_MAX_ROTATIONS: usize = 3;

/// Severity level for structured log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

struct LogState {
    writer: BufWriter<File>,
    current_bytes: u64,
}

/// Rotating UTF-8 file logger that masks sensitive stream identifiers automatically.
pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
    max_rotations: usize,
    state: Mutex<LogState>,
}

impl Logger {
    /// Opens or creates `<logs_dir>/swarmplay.log` with a 1 MiB cap and up to 3 rotated files.
    pub fn new(logs_dir: impl AsRef<Path>) -> io::Result<Self> {
        let log_path = logs_dir.as_ref().join("swarmplay.log");
        Self::with_limits(log_path, DEFAULT_MAX_BYTES, DEFAULT_MAX_ROTATIONS)
    }

    /// Opens or creates a logger at `log_path` with explicit rotation limits.
    pub fn with_limits(
        log_path: PathBuf,
        max_bytes: u64,
        max_rotations: usize,
    ) -> io::Result<Self> {
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let (writer, current_bytes) = open_append(&log_path)?;
        Ok(Self {
            path: log_path,
            max_bytes: max_bytes.max(1),
            max_rotations,
            state: Mutex::new(LogState {
                writer,
                current_bytes,
            }),
        })
    }

    /// Writes a masked, timestamped entry at the given severity level.
    pub fn log(&self, level: LogLevel, message: &str) {
        let masked = mask_sensitive(message);
        let timestamp = format_utc_now();
        let line = format!("[{timestamp}] [{}] {masked}\n", level.as_str());
        let line_bytes = line.as_bytes();

        let Ok(mut guard) = self.state.lock() else {
            return;
        };

        if guard.current_bytes > 0
            && guard.current_bytes.saturating_add(line_bytes.len() as u64) > self.max_bytes
        {
            let _ = guard.writer.flush();
            if let Ok((new_writer, new_size)) = self.rotate_and_reopen(&mut guard) {
                guard.writer = new_writer;
                guard.current_bytes = new_size;
            }
        }

        if guard.writer.write_all(line_bytes).is_ok() {
            let _ = guard.writer.flush();
            guard.current_bytes = guard.current_bytes.saturating_add(line_bytes.len() as u64);
        }
    }

    pub fn debug(&self, message: &str) {
        self.log(LogLevel::Debug, message);
    }

    pub fn info(&self, message: &str) {
        self.log(LogLevel::Info, message);
    }

    pub fn warn(&self, message: &str) {
        self.log(LogLevel::Warn, message);
    }

    pub fn error(&self, message: &str) {
        self.log(LogLevel::Error, message);
    }

    fn rotate_and_reopen(&self, state: &mut LogState) -> io::Result<(BufWriter<File>, u64)> {
        // Replace writer with a temporary handle isn't needed on Unix, but on Windows
        // renaming an open file fails unless the handle is dropped/replaced first.
        // We close via reopening after moving or writing to NUL? On Windows `fs::rename`
        // cannot overwrite or move an open handle, so drop via `Option` or dummy file?
        // Instead, swap with a temp dummy or open after closing? Look: we can't move out
        // of `&mut LogState`, unless `LogState` holds `Option<BufWriter<File>>`.
        let _ = state.writer.flush();
        if self.max_rotations > 0 {
            for idx in (1..self.max_rotations).rev() {
                let src = rotated_path(&self.path, idx);
                let dst = rotated_path(&self.path, idx + 1);
                if src.exists() {
                    let _ = fs::remove_file(&dst);
                    let _ = fs::rename(&src, &dst);
                }
            }
            let first_backup = rotated_path(&self.path, 1);
            let _ = fs::remove_file(&first_backup);
            // Copy + truncate works even while a handle is open on Windows!
            if self.path.exists() {
                fs::copy(&self.path, &first_backup)?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)?;
        Ok((BufWriter::new(file), 0))
    }
}

fn open_append(path: &Path) -> io::Result<(BufWriter<File>, u64)> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let len = file.metadata()?.len();
    Ok((BufWriter::new(file), len))
}

fn rotated_path(base: &Path, index: usize) -> PathBuf {
    let mut os = base.as_os_str().to_os_string();
    os.push(format!(".{index}"));
    PathBuf::from(os)
}

fn format_utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_utc(secs)
}

fn format_unix_secs_utc(epoch_secs: u64) -> String {
    let days = (epoch_secs / 86_400) as i64;
    let sod = epoch_secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

// Howard Hinnant's civil-from-days algorithm (public domain).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("swarmplay-log-test-{name}-{nanos}"))
    }

    #[test]
    fn logger_masks_sensitive_tokens_and_rotates() {
        let dir = unique_temp_dir("rotate");
        let log_path = dir.join("swarmplay.log");
        let logger = Logger::with_limits(log_path.clone(), 160, 3).expect("create logger");

        let sample = "0123456789abcdef0123456789abcdef01234567";
        for i in 0..8 {
            logger.info(&format!(
                "attempt {i} for acestream://{sample} and url=https%3A%2F%2Fexample.com%2F{i}"
            ));
        }

        let current = fs::read_to_string(&log_path).expect("read active log");
        let rotated_1 = fs::read_to_string(rotated_path(&log_path, 1)).expect("read .1 log");
        assert!(rotated_path(&log_path, 2).exists());

        for content in [&current, &rotated_1] {
            assert!(!content.contains(sample));
            assert!(content.contains("0123...4567"));
            assert!(content.contains("url=<redacted>"));
            assert!(!content.contains("example.com"));
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn utc_formatting_matches_epoch_and_known_date() {
        assert_eq!(format_unix_secs_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_secs_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
