//! Per-session Outpace data directory for the isolated local `.acelive` engine.
//!
//! The shared engine keeps its node identity and warm peer cache in
//! `<data_dir>/outpace`. An isolated engine may run at the same time, so it gets its own
//! throwaway directory `<data_dir>/outpace-local/<launcher pid>`: two Outpace processes never
//! announce the same node identity or write the same peer cache. The directory is removed when
//! the session ends; directories left by a crashed launcher are removed on the next start.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::{AppPaths, make_private};

/// Name of the folder under the Swarmplay data directory that holds isolated engine data.
pub const ISOLATED_DATA_ROOT: &str = "outpace-local";

/// Returns `<data_dir>/outpace-local`.
pub fn isolated_data_root(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join(ISOLATED_DATA_ROOT)
}

/// A freshly created, private Outpace data directory removed again on `Drop`.
///
/// Drop it only after the isolated engine has exited, so no process still holds files in it.
#[derive(Debug)]
pub struct IsolatedDataDir {
    path: PathBuf,
}

impl IsolatedDataDir {
    /// Creates an empty `<root>/<owner_pid>` directory, first removing leftovers of launchers
    /// that are no longer running.
    pub fn create(root: &Path, owner_pid: u32) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        make_private(root)?;
        remove_stale(root, owner_pid);

        let path = root.join(owner_pid.to_string());
        // A previous launcher with the same (reused) PID may have crashed: start empty.
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        fs::create_dir(&path)?;
        make_private(&path)?;
        Ok(Self { path })
    }

    /// Directory to pass as `OUTPACE_DATA_DIR`.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedDataDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Removes `<root>/<pid>` directories whose launcher process is gone. Entries that are not
/// a plain PID are left alone; failures are ignored (the next start tries again).
fn remove_stale(root: &Path, owner_pid: u32) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == owner_pid || process_alive(pid) {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether a process with this PID currently exists. A reused PID reads as alive, which only
/// keeps a stale directory one start longer.
#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: `pid > 0` targets a single process (not a process group), and signal 0 performs
    // only an existence and permission check without delivering a signal.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: `OpenProcess` has no memory preconditions; a null return means the process does
    // not exist or cannot be opened.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        // Access denied still means the process exists.
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
    }
    // SAFETY: `raw` is a non-null process handle returned by `OpenProcess` and owned
    // exclusively by this `OwnedHandle`.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut code = 0u32;
    // SAFETY: `handle` is a valid process handle we own, and `code` is a valid out-pointer.
    let ok = unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut code) } != 0;
    ok && code == STILL_ACTIVE as u32
}

#[cfg(not(any(unix, windows)))]
fn process_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "swarmplay-isolated-data-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn creates_empty_dir_and_removes_it_on_drop() {
        let root = unique_root("lifecycle");
        let own = std::process::id();
        let stale_same_pid = root.join(own.to_string());
        fs::create_dir_all(&stale_same_pid).expect("mkdir leftover");
        fs::write(stale_same_pid.join("identity"), b"old").expect("write leftover");

        let dir = IsolatedDataDir::create(&root, own).expect("create isolated dir");
        assert_eq!(dir.path(), stale_same_pid.as_path());
        assert!(dir.path().is_dir());
        assert!(
            fs::read_dir(dir.path()).expect("read dir").next().is_none(),
            "a reused PID directory must start empty"
        );

        fs::write(dir.path().join("peers"), b"cache").expect("write into isolated dir");
        drop(dir);
        assert!(!stale_same_pid.exists(), "drop must remove the directory");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn removes_dirs_of_dead_launchers_only() {
        let root = unique_root("stale");
        let own = std::process::id();
        // PIDs are never this large on Linux (`pid_max` <= 2^22) or Windows (multiples of 4).
        let dead = root.join("4294967291");
        let unrelated = root.join("notes");
        fs::create_dir_all(&dead).expect("mkdir dead");
        fs::create_dir_all(&unrelated).expect("mkdir unrelated");

        let dir = IsolatedDataDir::create(&root, own).expect("create isolated dir");
        assert!(
            !dead.exists(),
            "directory of a dead launcher must be removed"
        );
        assert!(unrelated.exists(), "non-PID entries must be left alone");

        let other = IsolatedDataDir::create(&root, own.wrapping_add(1))
            .expect("create second isolated dir");
        assert!(
            dir.path().exists(),
            "directory of a running launcher must be kept"
        );
        drop(other);
        drop(dir);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn current_process_is_alive() {
        assert!(process_alive(std::process::id()));
    }
}
