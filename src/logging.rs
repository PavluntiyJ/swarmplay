//! Thread-safe rotating UTF-8 file logger with automatic secret masking and debug console echo.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Longest child-process output line kept in one piece; longer output is split into chunks so
/// a child printing without newlines cannot grow memory without bound.
const MAX_CHILD_LINE_BYTES: u64 = 64 * 1024;

use crate::input::{mask_sensitive, mask_sensitive_with};
use crate::ip_mask::IpAliases;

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
    console_prefix: Option<&'static str>,
    state: Mutex<LogState>,
    /// IP pseudonyms (`peer-N`) kept stable across every line this logger writes.
    ip_aliases: IpAliases,
}

impl Logger {
    /// Opens or creates `<logs_dir>/swarmplay.log` with a 1 MiB cap and up to 3 rotated files.
    pub fn new(logs_dir: impl AsRef<Path>) -> io::Result<Self> {
        Self::new_named(logs_dir, "swarmplay.log")
    }

    /// Opens or creates `<logs_dir>/<file_name>` with a 1 MiB cap and up to 3 rotated files.
    pub fn new_named(logs_dir: impl AsRef<Path>, file_name: &str) -> io::Result<Self> {
        let log_path = logs_dir.as_ref().join(file_name);
        Self::with_limits(log_path, DEFAULT_MAX_BYTES, DEFAULT_MAX_ROTATIONS)
    }

    /// Opens or creates a logger at `log_path` with explicit rotation limits.
    pub fn with_limits(
        log_path: PathBuf,
        max_bytes: u64,
        max_rotations: usize,
    ) -> io::Result<Self> {
        if let Some(parent) = log_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let (writer, current_bytes) = open_append(&log_path)?;
        Ok(Self {
            path: log_path,
            max_bytes: max_bytes.max(1),
            max_rotations,
            console_prefix: None,
            state: Mutex::new(LogState {
                writer,
                current_bytes,
            }),
            ip_aliases: IpAliases::new(),
        })
    }

    /// Enables live console output for logged lines with `prefix` (e.g. `"[launcher]"` or `"[mpv]"`).
    pub fn with_console_echo(mut self, prefix: &'static str) -> Self {
        self.console_prefix = Some(prefix);
        self
    }

    /// Optionally sets or clears live console echo prefix.
    pub fn with_optional_console_echo(mut self, prefix: Option<&'static str>) -> Self {
        self.console_prefix = prefix;
        self
    }

    /// Returns the active log file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Scrubs the home directory and masks `text` with this logger's shared IP alias table.
    /// Every line written to disk or echoed to the console passes through here.
    pub fn mask(&self, text: &str) -> String {
        mask_sensitive_with(&crate::home_scrub::scrub_home(text), &self.ip_aliases)
    }

    /// Writes a masked, timestamped entry at the given severity level.
    pub fn log(&self, level: LogLevel, message: &str) {
        let masked = self.mask(message);
        let timestamp = format_utc_now();
        let line = format!("[{timestamp}] [{}] {masked}\n", level.as_str());
        self.write_raw_line(&line);

        if let Some(prefix) = self.console_prefix {
            println!("{prefix} [{}] {masked}", level.as_str());
            let _ = io::stdout().flush();
        }
    }

    /// Writes a masked line emitted by a child process (`stdout` or `stderr`).
    pub fn log_child_line(&self, stream_tag: &str, raw_line: &str) {
        let trimmed = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.trim().is_empty() {
            return;
        }
        let masked = self.mask(trimmed);
        let timestamp = format_utc_now();
        let line = format!("[{timestamp}] [{stream_tag}] {masked}\n");
        self.write_raw_line(&line);

        if let Some(prefix) = self.console_prefix {
            println!("{prefix} {masked}");
            let _ = io::stdout().flush();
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

    fn write_raw_line(&self, line: &str) {
        let line_bytes = line.as_bytes();
        // A panic while logging must not silence every later log line.
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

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

    fn rotate_and_reopen(&self, state: &mut LogState) -> io::Result<(BufWriter<File>, u64)> {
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
            // Copy + truncate works even while another handle reads on Windows.
            if self.path.exists() {
                fs::copy(&self.path, &first_backup)?;
            }
        }
        // Append mode: if another process also writes this file, every write still lands at
        // the current end instead of overwriting from a stale offset.
        let file = crate::private_fs::private_options()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.set_len(0)?;
        Ok((BufWriter::new(file), 0))
    }
}

/// Returns `true` for high-frequency `mpv` terminal playback progress lines
/// (`AV: 00:01:23 ...`, `(Buffering) AV: ...`, `V: ...`, `A: ...`).
pub fn is_mpv_status_line(raw_line: &str) -> bool {
    let mut s = raw_line.trim();
    while s.starts_with('(') {
        let Some((_, rest)) = s.split_once(") ") else {
            break;
        };
        s = rest.trim_start();
    }

    let after_kind = s
        .strip_prefix("AV: ")
        .or_else(|| s.strip_prefix("V: "))
        .or_else(|| s.strip_prefix("A: "));
    let Some(rest) = after_kind else {
        return false;
    };

    let bytes = rest.trim_start().as_bytes();
    bytes.len() >= 8 && bytes[0].is_ascii_digit() && bytes[1].is_ascii_digit() && bytes[2] == b':'
}

/// Spawns a background reader thread that masks and logs each line from `reader` into `logger`.
pub fn pipe_stream_to_logger<R: Read + Send + 'static>(
    reader: R,
    logger: Arc<Logger>,
    stream_tag: &'static str,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf_reader = BufReader::new(reader);
        let mut raw = Vec::with_capacity(256);
        loop {
            raw.clear();
            match (&mut buf_reader)
                .take(MAX_CHILD_LINE_BYTES)
                .read_until(b'\n', &mut raw)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&raw);
                    for part in text.split('\r') {
                        logger.log_child_line(stream_tag, part);
                    }
                }
            }
        }
    })
}

/// Spawns a background reader thread for `mpv` stdout/stderr that filters noisy periodic
/// `AV:/V:/A:` status lines out of `mpv.log` while throttling them cleanly in debug console output.
pub fn pipe_mpv_stream_to_logger<R: Read + Send + 'static>(
    reader: R,
    logger: Arc<Logger>,
    stream_tag: &'static str,
    debug_console: bool,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf_reader = BufReader::new(reader);
        let mut raw = Vec::with_capacity(256);
        let mut last_status_echo: Option<Instant> = None;
        loop {
            raw.clear();
            match (&mut buf_reader)
                .take(MAX_CHILD_LINE_BYTES)
                .read_until(b'\n', &mut raw)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&raw);
                    for part in text.split('\r') {
                        let trimmed = part.trim_end_matches(&['\r', '\n'][..]);
                        if trimmed.trim().is_empty() {
                            continue;
                        }
                        if is_mpv_status_line(trimmed) {
                            if debug_console {
                                let due = last_status_echo
                                    .is_none_or(|prev| prev.elapsed() >= Duration::from_secs(5));
                                if due {
                                    last_status_echo = Some(Instant::now());
                                    println!("[mpv] {}", logger.mask(trimmed));
                                    let _ = io::stdout().flush();
                                }
                            }
                        } else {
                            logger.log_child_line(stream_tag, trimmed);
                        }
                    }
                }
            }
        }
    })
}

/// Tails newly appended lines from a rotating log file and prints them with a console prefix.
pub struct LogTailer {
    stop_flag: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LogTailer {
    /// Starts tailing `path` from its current end-of-file position.
    pub fn start(path: PathBuf, console_prefix: &'static str) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop_flag);
        let initial_offset = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

        let handle = thread::spawn(move || {
            let mut offset = initial_offset;
            let mut partial = String::new();
            while !thread_stop.load(Ordering::Relaxed) {
                if let Ok(meta) = fs::metadata(&path) {
                    if meta.len() < offset {
                        // Log file rotated or truncated; resume from start of active file.
                        offset = 0;
                        partial.clear();
                    }
                    if meta.len() > offset
                        && let Ok(mut file) = File::open(&path)
                        && file.seek(SeekFrom::Start(offset)).is_ok()
                    {
                        let mut buf = Vec::new();
                        if file.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                            offset = offset.saturating_add(buf.len() as u64);
                            partial.push_str(&String::from_utf8_lossy(&buf));
                            while let Some(pos) = partial.find('\n') {
                                let line: String = partial.drain(..=pos).collect();
                                let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
                                if !trimmed.trim().is_empty() {
                                    let display = format_tail_line(trimmed);
                                    println!("{console_prefix} {}", mask_sensitive(display));
                                    let _ = io::stdout().flush();
                                }
                            }
                        }
                    }
                }
                thread::sleep(Duration::from_millis(75));
            }
        });

        Self {
            stop_flag,
            handle: Some(handle),
        }
    }

    /// Stops the tailer thread cleanly and waits for it to exit.
    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LogTailer {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

fn format_tail_line(line: &str) -> &str {
    // Strip leading `[YYYY-MM-DDTHH:MM:SSZ] [stdout] ` or `[stderr] ` when echoing in console.
    if let Some(rest) = line.strip_prefix('[')
        && let Some((_, after_ts)) = rest.split_once("] ")
    {
        if let Some(after_tag) = after_ts.strip_prefix("[stdout] ") {
            return after_tag;
        }
        if let Some(after_tag) = after_ts.strip_prefix("[stderr] ") {
            return after_tag;
        }
        return after_ts;
    }
    line
}

fn open_append(path: &Path) -> io::Result<(BufWriter<File>, u64)> {
    let file = crate::private_fs::private_options()
        .create(true)
        .append(true)
        .open(path)?;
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

/// Returns current UTC timestamp formatted cleanly for filenames (`YYYYMMDD-HHMMSS`).
pub fn format_utc_filename_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}")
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
    fn child_pipe_masks_ids_and_rotates() {
        let dir = unique_temp_dir("child-pipe");
        let log_path = dir.join("outpace.log");
        let logger =
            Arc::new(Logger::with_limits(log_path.clone(), 160, 3).expect("create logger"));

        let sample = "0123456789abcdef0123456789abcdef01234567";
        let payload = format!(
            "starting stream {sample} with url=https%3A%2F%2Fexample.com%2Fa\rprogress 50%\nsecond line {sample}\nthird line {sample}\n"
        );
        let handle = pipe_stream_to_logger(io::Cursor::new(payload.into_bytes()), logger, "stdout");
        handle.join().expect("reader finished");

        let current = fs::read_to_string(&log_path).expect("read active child log");
        let rotated_1 = fs::read_to_string(rotated_path(&log_path, 1)).expect("read rotated .1");

        for content in [&current, &rotated_1] {
            assert!(!content.contains(sample));
            assert!(!content.contains("example.com"));
        }
        assert!(current.contains("0123...4567") || rotated_1.contains("0123...4567"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn logger_masks_ips_with_stable_aliases_across_lines() {
        let dir = unique_temp_dir("ip-alias");
        let log_path = dir.join("outpace.log");
        let logger = Logger::with_limits(log_path.clone(), 1024 * 1024, 3).expect("logger");
        logger.log_child_line(
            "stdout",
            "observed yourip 203.0.113.77 from 198.51.100.23:8621",
        );
        logger.log_child_line(
            "stdout",
            "upstream pool stale — no live progress for 12s; reconnect 198.51.100.23:8621",
        );
        logger.info("peer [2001:db8::42]:8621 Пир 192.0.2.9 bind 127.0.0.1:16878 0.0.0.0:8621");

        let logged = fs::read_to_string(&log_path).expect("read log");
        for leaked in ["203.0.113.77", "198.51.100.23", "2001:db8::42", "192.0.2.9"] {
            assert!(!logged.contains(leaked), "leaked {leaked}:\n{logged}");
        }
        assert!(logged.contains("observed yourip self-1 from peer-1:8621"));
        assert!(logged.contains("reconnect peer-1:8621"));
        assert!(logged.contains("[peer-2]:8621 Пир peer-3"));
        assert!(logged.contains("127.0.0.1:16878 0.0.0.0:8621"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mpv_stream_pipe_filters_status_lines_from_log_file() {
        let dir = unique_temp_dir("mpv-filter");
        let log_path = dir.join("mpv.log");
        let logger =
            Arc::new(Logger::with_limits(log_path.clone(), 1024 * 1024, 3).expect("logger"));

        assert!(is_mpv_status_line(
            "AV: 00:01:23 / 00:05:00 (28%) A-V:  0.002 Dropped: 0/0 Cache: 10s/15MB"
        ));
        assert!(is_mpv_status_line(
            "(Buffering) AV: 00:00:02 A-V: 0.000 Cache: 1s"
        ));
        assert!(is_mpv_status_line("V: 00:00:10"));
        assert!(!is_mpv_status_line(
            "[swarmplay_status] [stats] dropped_vo=0 dropped_dec=0"
        ));

        let payload = concat!(
            "AV: 00:00:01 A-V:  0.000 Dropped: 0 Cache: 5s\r",
            "(Buffering) AV: 00:00:02 A-V:  0.010 Cache: 1s\r",
            "[swarmplay_status] [stats] dropped_vo=0 dropped_dec=0 hwdec=d3d11va\n",
            "icy-title: Synthetic Channel HD\n"
        );
        let handle =
            pipe_mpv_stream_to_logger(io::Cursor::new(payload.as_bytes()), logger, "stdout", false);
        handle.join().expect("reader finished");

        let logged = fs::read_to_string(&log_path).expect("read mpv.log");
        assert!(!logged.contains("AV: 00:00:01"));
        assert!(!logged.contains("AV: 00:00:02"));
        assert!(logged.contains("[stats] dropped_vo=0"));
        assert!(logged.contains("icy-title: <redacted>"));
        assert!(!logged.contains("Synthetic Channel HD"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn logger_scrubs_home_directory_on_disk() {
        let Some(dirs) = directories::BaseDirs::new() else {
            return;
        };
        let home = dirs.home_dir().to_string_lossy().into_owned();
        if home.len() < 3 {
            return;
        }
        let dir = unique_temp_dir("home-scrub");
        let log_path = dir.join("swarmplay.log");
        let logger = Logger::with_limits(log_path.clone(), 1024 * 1024, 3).expect("logger");
        logger.info(&format!("Resolved mpv: {home}/vendor/mpv.exe"));
        logger.info(&format!("mpv args: --config-dir={home}"));
        logger.log_child_line(
            "stderr",
            &format!("config {} loaded", home.replace('\\', "/")),
        );

        let logged = fs::read_to_string(&log_path).expect("read log");
        assert!(!logged.contains(&home), "home leaked:\n{logged}");
        assert!(logged.contains("Resolved mpv: <HOME>/vendor/mpv.exe"));
        assert!(logged.contains("--config-dir=<HOME>"));
        assert!(logged.contains("config <HOME> loaded"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn utc_formatting_matches_epoch_and_known_date() {
        assert_eq!(format_unix_secs_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_unix_secs_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }
}
