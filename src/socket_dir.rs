//! Where Unix domain sockets live.
//!
//! `sockaddr_un.sun_path` holds 108 bytes on Linux (104 on macOS and the BSDs) including the
//! terminating NUL. A long home directory makes `<data_dir>/<socket>` exceed that, and then
//! `bind`/`connect` (and mpv's `--input-ipc-server`) fail. This module picks the directory:
//! the data directory when the full path fits, otherwise a short private directory.
//!
//! Fallback order: `$XDG_RUNTIME_DIR/swarmplay`, then `/tmp/swarmplay-<uid>`. The selection is
//! pure (inputs are passed in) so it is testable on every platform; creating and verifying the
//! fallback directory is Unix-only.

use std::io;
use std::path::{Path, PathBuf};

/// `sun_path` size in bytes, including the terminating NUL.
#[cfg(target_os = "linux")]
pub const SUN_PATH_LEN: usize = 108;
/// `sun_path` size in bytes, including the terminating NUL.
#[cfg(not(target_os = "linux"))]
pub const SUN_PATH_LEN: usize = 104;

/// Bytes kept free below the hard limit (some platforms and tools count conservatively).
const SAFETY_MARGIN: usize = 4;

/// Name of the directory created under the runtime directory.
const RUNTIME_SUBDIR: &str = "swarmplay";

/// True when `path` fits into `sun_path` with the NUL and the safety margin.
fn fits(path: &Path, limit: usize) -> bool {
    path_byte_len(path) + 1 + SAFETY_MARGIN <= limit
}

/// Exact byte length on Unix (what `sun_path` holds).
#[cfg(unix)]
fn path_byte_len(path: &Path) -> usize {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().len()
}

/// Approximation elsewhere (sockets are not used there; this only serves the tests).
#[cfg(not(unix))]
fn path_byte_len(path: &Path) -> usize {
    path.to_string_lossy().len()
}

/// Candidate directories for a socket called `file_name`, in order of preference, keeping
/// only those where the full socket path fits into `limit` bytes. When the data directory
/// fits it is the only candidate. An empty result means no directory is short enough.
///
/// `runtime_dir` is the value of `XDG_RUNTIME_DIR` (ignored unless rooted); `uid` names the
/// per-user `/tmp` directory.
pub fn candidate_dirs(
    data_dir: &Path,
    file_name: &str,
    runtime_dir: Option<&Path>,
    uid: u32,
    limit: usize,
) -> Vec<PathBuf> {
    if fits(&data_dir.join(file_name), limit) {
        return vec![data_dir.to_path_buf()];
    }
    let runtime = runtime_dir
        .filter(|dir| dir.has_root())
        .map(|dir| dir.join(RUNTIME_SUBDIR));
    let tmp = PathBuf::from(format!("/tmp/swarmplay-{uid}"));
    runtime
        .into_iter()
        .chain(std::iter::once(tmp))
        .filter(|dir| fits(&dir.join(file_name), limit))
        .collect()
}

/// Error for the case that not even the fallback directories are short enough.
fn too_long(data_dir: &Path, file_name: &str, limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "no directory is short enough for the socket {file_name} (the limit is {} bytes; \
             data directory {})",
            limit.saturating_sub(1),
            data_dir.display()
        ),
    )
}

/// Full socket path for `file_name` without touching the file system: the first candidate.
/// Used for lookups, where a missing directory simply means "nothing is listening".
pub fn plan_socket_path(
    data_dir: &Path,
    file_name: &str,
    runtime_dir: Option<&Path>,
    uid: u32,
    limit: usize,
) -> io::Result<PathBuf> {
    plan_existing_socket_path(data_dir, file_name, runtime_dir, uid, limit, |_| false)
}

/// Like [`plan_socket_path`], but prefers the first candidate whose socket file `exists`.
/// Creation may skip an unusable candidate (see `prepare_socket_path`) and use a later one,
/// so a lookup has to find the socket wherever it ended up.
pub fn plan_existing_socket_path(
    data_dir: &Path,
    file_name: &str,
    runtime_dir: Option<&Path>,
    uid: u32,
    limit: usize,
    exists: impl Fn(&Path) -> bool,
) -> io::Result<PathBuf> {
    let paths: Vec<PathBuf> = candidate_dirs(data_dir, file_name, runtime_dir, uid, limit)
        .into_iter()
        .map(|dir| dir.join(file_name))
        .collect();
    paths
        .iter()
        .find(|path| exists(path))
        .or_else(|| paths.first())
        .cloned()
        .ok_or_else(|| too_long(data_dir, file_name, limit))
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn runtime_dir_from_env() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Socket path for `file_name` from the real environment, without creating anything.
/// Non-Unix builds never use sockets and just join the data directory.
pub fn socket_path(data_dir: &Path, file_name: &str) -> io::Result<PathBuf> {
    #[cfg(unix)]
    {
        plan_existing_socket_path(
            data_dir,
            file_name,
            runtime_dir_from_env().as_deref(),
            current_uid(),
            SUN_PATH_LEN,
            |path| path.exists(),
        )
    }
    #[cfg(not(unix))]
    {
        Ok(data_dir.join(file_name))
    }
}

/// Like [`socket_path`], but makes sure the chosen fallback directory exists, is private and
/// owned by the current user. The data directory is created and secured by the caller.
/// Reports the chosen fallback directory (or why one was rejected) through `note`.
#[cfg(unix)]
pub fn prepare_socket_path(
    data_dir: &Path,
    file_name: &str,
    note: &dyn Fn(&str),
) -> io::Result<PathBuf> {
    let uid = current_uid();
    let dirs = candidate_dirs(
        data_dir,
        file_name,
        runtime_dir_from_env().as_deref(),
        uid,
        SUN_PATH_LEN,
    );
    let mut last_err = None;
    for dir in dirs {
        if dir.as_path() == data_dir {
            return Ok(dir.join(file_name));
        }
        match crate::private_fs::ensure_private_dir(&dir, uid) {
            Ok(()) => {
                note(&format!(
                    "Socket path in the data directory is too long; using {}",
                    dir.display()
                ));
                return Ok(dir.join(file_name));
            }
            Err(err) => {
                note(&format!("Cannot use {} for sockets: {err}", dir.display()));
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| too_long(data_dir, file_name, SUN_PATH_LEN)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 108;

    fn long_dir() -> PathBuf {
        PathBuf::from(format!("/home/{}/.local/share/swarmplay", "u".repeat(90)))
    }

    #[test]
    fn short_path_stays_in_data_dir() {
        let data = Path::new("/home/u/.local/share/swarmplay");
        let dirs = candidate_dirs(data, "mpv-ipc-0123456789ab.sock", None, 1000, LIMIT);
        assert_eq!(dirs, vec![data.to_path_buf()]);
    }

    #[test]
    fn long_data_dir_uses_runtime_dir_then_tmp() {
        let dirs = candidate_dirs(
            &long_dir(),
            "mpv-ipc-0123456789ab.sock",
            Some(Path::new("/run/user/1000")),
            1000,
            LIMIT,
        );
        assert_eq!(
            dirs,
            vec![
                PathBuf::from("/run/user/1000/swarmplay"),
                PathBuf::from("/tmp/swarmplay-1000"),
            ]
        );
    }

    #[test]
    fn missing_or_relative_runtime_dir_falls_back_to_tmp() {
        for runtime in [None, Some(Path::new("relative/run"))] {
            let dirs = candidate_dirs(
                &long_dir(),
                "player-0123456789abcdef.sock",
                runtime,
                7,
                LIMIT,
            );
            assert_eq!(dirs, vec![PathBuf::from("/tmp/swarmplay-7")]);
        }
    }

    #[test]
    fn overlong_runtime_dir_is_skipped() {
        let runtime = PathBuf::from(format!("/run/{}", "r".repeat(100)));
        let dirs = candidate_dirs(
            &long_dir(),
            "mpv-ipc-0123456789ab.sock",
            Some(&runtime),
            7,
            LIMIT,
        );
        assert_eq!(dirs, vec![PathBuf::from("/tmp/swarmplay-7")]);
    }

    #[test]
    fn everything_too_long_is_an_error() {
        let runtime = PathBuf::from(format!("/run/{}", "r".repeat(100)));
        // A tiny limit makes even the /tmp variant too long.
        let err = plan_socket_path(
            &long_dir(),
            "mpv-ipc-0123456789ab.sock",
            Some(&runtime),
            7,
            30,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn limit_boundary_accounts_for_nul_and_margin() {
        let name = "a.sock";
        let data = Path::new("/d");
        // "/d/a.sock" is 9 bytes.
        let need = 9 + 1 + SAFETY_MARGIN;
        assert_eq!(
            candidate_dirs(data, name, None, 1, need),
            vec![data.to_path_buf()]
        );
        assert_ne!(
            candidate_dirs(data, name, None, 1, need - 1),
            vec![data.to_path_buf()]
        );
    }

    #[test]
    fn lookup_finds_the_socket_where_creation_put_it() {
        let name = "mpv-ipc-0123456789ab.sock";
        let runtime = Path::new("/run/user/1000");
        let second = PathBuf::from("/tmp/swarmplay-1000").join(name);
        let found = plan_existing_socket_path(&long_dir(), name, Some(runtime), 1000, LIMIT, |p| {
            p == second
        })
        .unwrap();
        assert_eq!(found, second);
        let none = |_: &Path| false;
        let first =
            plan_existing_socket_path(&long_dir(), name, Some(runtime), 1000, LIMIT, none).unwrap();
        assert_eq!(first, Path::new("/run/user/1000/swarmplay").join(name));
    }

    #[test]
    fn plan_is_deterministic_for_the_same_inputs() {
        let a = plan_socket_path(&long_dir(), "mpv-ipc-0123456789ab.sock", None, 5, LIMIT).unwrap();
        let b = plan_socket_path(&long_dir(), "mpv-ipc-0123456789ab.sock", None, 5, LIMIT).unwrap();
        assert_eq!(a, b);
    }
}
