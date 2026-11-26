//! Atomic engine state persistence, single-instance lock, and per-window session locks.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Metadata written to `<data_dir>/engine.json` by the active engine supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineState {
    pub pid: u32,
    pub port: u16,
    pub started_at_unix: u64,
    pub version: String,
}

/// Reads `<data_dir>/engine.json` if present; returns `Ok(None)` when absent.
pub fn read_engine_state(path: &Path) -> io::Result<Option<EngineState>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|err| io::Error::new(ErrorKind::InvalidData, err)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Atomically writes `EngineState` via `<path>.tmp.<pid>` followed by rename.
pub fn write_engine_state_atomic(path: &Path, state: &EngineState) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp.{}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_os);

    let payload = serde_json::to_vec_pretty(state)
        .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;

    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_result
}

/// Removes `<data_dir>/engine.json` if it exists.
pub fn remove_engine_state(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Exclusive lock held on `<data_dir>/engine.lock` while ensuring/starting the engine.
#[derive(Debug)]
pub struct EngineLock {
    _file: File,
}

impl EngineLock {
    /// Acquires an exclusive advisory/OS lock on `path`, creating parent directories if needed.
    pub fn acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        file.lock()?;
        Ok(Self { _file: file })
    }
}

/// Per-playback-session lock guard stored in `<data_dir>/sessions/<pid>-<counter>.lock`.
///
/// The OS releases the lock automatically if the process terminates unexpectedly,
/// and `Drop` unlocks and removes the lock file cleanly on normal exit.
#[derive(Debug)]
pub struct SessionGuard {
    file: Option<File>,
    path: PathBuf,
}

impl SessionGuard {
    /// Creates and exclusively locks a unique session file inside `sessions_dir`.
    pub fn acquire(sessions_dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(sessions_dir)?;

        let pid = std::process::id();
        let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = sessions_dir.join(format!("{pid}-{counter}.lock"));

        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        file.lock()?;

        Ok(Self {
            file: Some(file),
            path,
        })
    }

    /// Returns the filesystem path of this session lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
            drop(file);
        }
        let _ = fs::remove_file(&self.path);
    }
}

/// Counts active sessions in `sessions_dir` and removes stale leftover `.lock` files.
pub fn count_active_sessions(sessions_dir: &Path) -> io::Result<usize> {
    let entries = match fs::read_dir(sessions_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };

    let mut active = 0usize;
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("lock") {
            continue;
        }
        if !path.is_file() {
            continue;
        }

        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err),
        };

        match file.try_lock() {
            Ok(()) => {
                // Lock succeeded: no live process holds this session file, so clean it up.
                let _ = file.unlock();
                drop(file);
                let _ = fs::remove_file(&path);
            }
            Err(TryLockError::WouldBlock) => {
                active += 1;
            }
            Err(TryLockError::Error(_)) => {}
        }
    }

    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("swarmplay-state-test-{name}-{nanos}"))
    }

    #[test]
    fn engine_state_atomic_round_trip_and_remove() {
        let dir = unique_temp_dir("roundtrip");
        let state_path = dir.join("engine.json");

        assert_eq!(read_engine_state(&state_path).expect("missing"), None);

        let first = EngineState {
            pid: 1234,
            port: 16878,
            started_at_unix: 1_700_000_000,
            version: "0.1.0".to_owned(),
        };
        write_engine_state_atomic(&state_path, &first).expect("write first");
        assert_eq!(
            read_engine_state(&state_path).expect("read first"),
            Some(first)
        );

        let updated = EngineState {
            pid: 5678,
            port: 16879,
            started_at_unix: 1_700_000_010,
            version: "0.1.0".to_owned(),
        };
        write_engine_state_atomic(&state_path, &updated).expect("overwrite atomic");
        assert_eq!(
            read_engine_state(&state_path).expect("read updated"),
            Some(updated)
        );

        remove_engine_state(&state_path);
        assert_eq!(read_engine_state(&state_path).expect("removed"), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn session_guard_counts_active_and_cleans_stale_locks() {
        let dir = unique_temp_dir("sessions");
        let sessions_dir = dir.join("sessions");

        assert_eq!(
            count_active_sessions(&sessions_dir).expect("missing dir is 0"),
            0
        );

        let guard1 = SessionGuard::acquire(&sessions_dir).expect("acquire guard1");
        let guard2 = SessionGuard::acquire(&sessions_dir).expect("acquire guard2");

        // Simulate a stale lock file left behind by a crashed process (unlocked).
        let stale_path = sessions_dir.join("999999-stale.lock");
        fs::create_dir_all(&sessions_dir).expect("create sessions dir");
        fs::write(&stale_path, b"").expect("write stale lock");

        assert_eq!(count_active_sessions(&sessions_dir).expect("count 2"), 2);
        assert!(!stale_path.exists(), "stale lock file must be cleaned up");

        drop(guard1);
        assert_eq!(count_active_sessions(&sessions_dir).expect("count 1"), 1);

        drop(guard2);
        assert_eq!(count_active_sessions(&sessions_dir).expect("count 0"), 0);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn engine_lock_allows_reacquire_after_drop() {
        let dir = unique_temp_dir("lock");
        let lock_path = dir.join("engine.lock");

        let lock = EngineLock::acquire(&lock_path).expect("acquire engine lock");
        drop(lock);
        let _lock2 = EngineLock::acquire(&lock_path).expect("reacquire engine lock");

        let _ = fs::remove_dir_all(dir);
    }
}
