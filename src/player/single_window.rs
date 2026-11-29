//! Single-window playback (`multi_window = false`, the default).
//!
//! The first launcher starts `mpv` with `--input-ipc-server=<endpoint>`. A later launcher for a
//! new link connects to that endpoint (mpv JSON IPC), asks `swarmplay_status.lua` to replace the
//! stream in place, closes the previous engine session, brings the window to the front, and
//! exits. The first launcher keeps owning `mpv` and its session lock, so the engine lifecycle
//! (ADR 0003) is unchanged.
//!
//! Every IPC message is built with `serde_json` from already-validated URLs; nothing is passed
//! through a shell.

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Name of the Lua script that handles `swarmplay-switch` (file stem of `swarmplay_status.lua`).
const STATUS_SCRIPT_NAME: &str = "swarmplay_status";
/// Engine URL the Lua script is currently serving. Unlike `path`, it survives a failed load
/// while mpv idles between reconnect attempts.
const CURRENT_STREAM_PROPERTY: &str = "user-data/swarmplay/stream_url";
const REQ_STREAM_PROP: u64 = 1;
const REQ_PID: u64 = 2;
const REQ_SWITCH: u64 = 3;
const REQ_PATH: u64 = 4;

/// New stream endpoints handed to the already-open window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchRequest<'a> {
    pub stream_url: &'a str,
    pub status_url: &'a str,
    pub reopen_url: &'a str,
    pub health_url: &'a str,
    pub api_mode: &'a str,
}

/// Result of trying to reuse an existing Swarmplay window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffOutcome {
    /// No single-window `mpv` is listening; the caller should start a new one.
    NoWindow,
    /// The existing window accepted the new stream.
    HandedOff {
        /// `path` mpv was playing before the switch (engine playback URL).
        previous_path: Option<String>,
        /// Process id of the existing `mpv`, used to bring its window to the front.
        mpv_pid: Option<u32>,
    },
}

/// File in the data directory that records the open window's random Windows pipe name.
const WINDOW_PIPE_RECORD: &str = "window-ipc.txt";

/// IPC endpoint of the single-window player of this data directory (the window may or may not
/// be running). A pure lookup: nothing is created.
///
/// Unix: a socket in the per-user data directory (`0700`, see `AppPaths::ensure_dirs`), or in
/// a short private directory when that path would exceed `sun_path` (see
/// `crate::socket_dir`). Both launchers derive the same path from the same data directory.
/// Windows: pipe names live in one machine-wide namespace, so a predictable name could be
/// created first by another local user. Each window therefore gets a random pipe name
/// ([`new_ipc_endpoint`]) recorded in the per-user data directory; without a record this
/// returns a fresh random name that nothing listens on.
pub fn ipc_endpoint(data_dir: &Path) -> String {
    if cfg!(windows) {
        std::fs::read_to_string(data_dir.join(WINDOW_PIPE_RECORD))
            .ok()
            .map(|name| name.trim().to_owned())
            .filter(|name| is_swarmplay_pipe_name(name))
            .unwrap_or_else(random_pipe_name)
    } else {
        let name = unix_socket_name(data_dir);
        // An unusable path cannot be bound or connected anyway: nothing listens there.
        crate::socket_dir::socket_path(data_dir, &name)
            .unwrap_or_else(|_| data_dir.join(&name))
            .to_string_lossy()
            .into_owned()
    }
}

/// Endpoint for a new single-window player. Windows: a fresh random pipe name, recorded for
/// later launchers (call while holding `window.lock`). Unix: creates the fallback socket
/// directory when needed; `note` receives debug messages about the chosen directory.
pub fn new_ipc_endpoint(data_dir: &Path, note: &dyn Fn(&str)) -> io::Result<String> {
    if cfg!(windows) {
        let name = random_pipe_name();
        let record = data_dir.join(WINDOW_PIPE_RECORD);
        crate::private_fs::write_atomic_private(&record, name.as_bytes())?;
        Ok(name)
    } else {
        prepared_socket(data_dir, &unix_socket_name(data_dir), note)
    }
}

/// Endpoint for a window that is not the single-window target (multi-window mode, Flatpak
/// bridge): only the launcher that started it connects, for the status relay and the bridge.
pub fn private_ipc_endpoint(data_dir: &Path, note: &dyn Fn(&str)) -> io::Result<String> {
    if cfg!(windows) {
        Ok(random_pipe_name())
    } else {
        let name = format!("player-{}.sock", &crate::private_fs::random_tag()[..16]);
        prepared_socket(data_dir, &name, note)
    }
}

/// Socket file name of the single-window player: a hash of the data directory, so launchers
/// of the same data directory agree on it.
fn unix_socket_name(data_dir: &Path) -> String {
    let digest = Sha256::digest(data_dir.to_string_lossy().as_bytes());
    format!("mpv-ipc-{}.sock", hex::encode(&digest[..6]))
}

/// Socket path for `name`, creating the fallback directory when the data directory is too
/// long. Never reached on Windows (named pipes), where it just joins the data directory.
fn prepared_socket(data_dir: &Path, name: &str, note: &dyn Fn(&str)) -> io::Result<String> {
    #[cfg(unix)]
    let path = crate::socket_dir::prepare_socket_path(data_dir, name, note)?;
    #[cfg(not(unix))]
    let path = {
        let _ = note;
        data_dir.join(name)
    };
    Ok(path.to_string_lossy().into_owned())
}

fn random_pipe_name() -> String {
    format!(
        r"\\.\pipe\swarmplay-mpv-{}",
        crate::private_fs::random_tag()
    )
}

fn is_swarmplay_pipe_name(name: &str) -> bool {
    name.strip_prefix(r"\\.\pipe\swarmplay-mpv-")
        .is_some_and(|tag| tag.len() == 32 && tag.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `mpv` argument that enables the JSON IPC server on `endpoint`.
pub fn ipc_server_arg(endpoint: &str) -> String {
    format!("--input-ipc-server={endpoint}")
}

/// Inserts `extra` right before the `--` end-of-options separator built by `build_mpv_args`.
pub fn insert_before_separator(args: &mut Vec<String>, extra: String) {
    let pos = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args.insert(pos, extra);
}

fn build_requests(req: &SwitchRequest<'_>) -> String {
    let lines = [
        json!({"command": ["get_property", CURRENT_STREAM_PROPERTY], "request_id": REQ_STREAM_PROP}),
        json!({"command": ["get_property", "path"], "request_id": REQ_PATH}),
        json!({"command": ["get_property", "pid"], "request_id": REQ_PID}),
        json!({
            "command": [
                "script-message-to",
                STATUS_SCRIPT_NAME,
                "swarmplay-switch",
                req.stream_url,
                req.status_url,
                req.reopen_url,
                req.health_url,
                req.api_mode,
            ],
            "request_id": REQ_SWITCH,
        }),
    ];
    let mut out = String::new();
    for line in lines {
        out.push_str(&line.to_string());
        out.push('\n');
    }
    out
}

#[derive(Debug, Default)]
struct Replies {
    path: Option<String>,
    pid: Option<u32>,
    switch_ok: Option<Result<(), String>>,
}

fn read_replies<R: io::Read>(reader: R) -> Replies {
    let mut replies = Replies::default();
    for line in BufReader::new(reader).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // Unsolicited events (`{"event": ...}`) carry no request_id.
        let Some(id) = value.get("request_id").and_then(Value::as_u64) else {
            continue;
        };
        let success = value.get("error").and_then(Value::as_str) == Some("success");
        match id {
            REQ_STREAM_PROP if success => {
                let current = value.get("data").and_then(Value::as_str).unwrap_or("");
                if !current.is_empty() {
                    replies.path = Some(current.to_owned());
                }
            }
            // Fallback for an mpv without `user-data`: the currently loaded file.
            REQ_PATH if success && replies.path.is_none() => {
                replies.path = value.get("data").and_then(Value::as_str).map(str::to_owned);
            }
            REQ_PID if success => {
                replies.pid = value
                    .get("data")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok());
            }
            REQ_SWITCH => {
                replies.switch_ok = Some(if success {
                    Ok(())
                } else {
                    Err(value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_owned())
                });
                // mpv answers in order, so the switch reply is the last one we need.
                break;
            }
            _ => {}
        }
    }
    replies
}

#[cfg(windows)]
type IpcStream = std::fs::File;
#[cfg(unix)]
type IpcStream = std::os::unix::net::UnixStream;

#[cfg(windows)]
pub(crate) fn connect(endpoint: &str) -> io::Result<std::fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let mut last_err = None;
    for _ in 0..10 {
        use std::os::windows::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            // Identification-level impersonation only: a pipe server that is not our mpv
            // cannot act as this user.
            .security_qos_flags(windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION)
            .open(endpoint)
        {
            Ok(file) => return Ok(file),
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                last_err = Some(err);
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("named pipe busy")))
}

#[cfg(unix)]
pub(crate) fn connect(endpoint: &str) -> io::Result<std::os::unix::net::UnixStream> {
    let stream = std::os::unix::net::UnixStream::connect(endpoint)?;
    // Reader threads give up on their own instead of blocking for the rest of the session.
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok(stream)
}

fn is_no_listener(err: &io::Error) -> bool {
    // NotFound: no pipe/socket file; ConnectionRefused: stale unix socket of a dead mpv.
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

/// Connects to `endpoint`, writes `payload`, and reads the parsed reply on a worker thread
/// within `timeout`. Returns `Ok(None)` when no listener exists at `endpoint`.
fn request_once<T, F>(
    endpoint: &str,
    payload: &str,
    timeout: Duration,
    parse: F,
) -> Result<Option<T>, String>
where
    T: Send + 'static,
    F: FnOnce(IpcStream) -> T + Send + 'static,
{
    let mut conn = match connect(endpoint) {
        Ok(conn) => conn,
        Err(err) if is_no_listener(&err) => return Ok(None),
        Err(err) => return Err(format!("failed to connect to mpv IPC: {err}")),
    };
    conn.write_all(payload.as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("failed to send mpv IPC request: {e}"))?;

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(parse(conn));
    });
    // On timeout a synchronous pipe reader thread stays blocked until the handle closes.
    rx.recv_timeout(timeout)
        .map(Some)
        .map_err(|_| "timed out waiting for mpv IPC reply".to_owned())
}

/// Returns the process id of the open single-window `mpv`, or `None` when no window is open.
/// Used when Swarmplay is started without a link: the open window is focused instead of
/// opening a second one.
pub fn existing_window_pid(endpoint: &str, timeout: Duration) -> Result<Option<u32>, String> {
    let payload = format!(
        "{}\n",
        json!({"command": ["get_property", "pid"], "request_id": REQ_PID})
    );
    let Some(reply) = request_once(endpoint, &payload, timeout, |conn| {
        // `None`: the connection closed without a reply (the window is closing).
        let mut reply = None;
        for line in BufReader::new(conn).lines() {
            let Ok(line) = line else { break };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("request_id").and_then(Value::as_u64) == Some(REQ_PID) {
                reply = Some(
                    value
                        .get("data")
                        .and_then(Value::as_u64)
                        .and_then(|p| u32::try_from(p).ok()),
                );
                break;
            }
        }
        reply
    })?
    else {
        return Ok(None);
    };
    match reply {
        // Closed without answering: treat as no window, so a new one opens.
        None => Ok(None),
        // A listener that answers without a pid is still an open window.
        Some(pid) => Ok(Some(pid.unwrap_or(0))),
    }
}

fn read_current_stream_reply<R: io::Read>(reader: R) -> Option<String> {
    let mut stream_url: Option<String> = None;
    let mut saw_path_reply = false;
    for line in BufReader::new(reader).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = value.get("request_id").and_then(Value::as_u64) else {
            continue;
        };
        let success = value.get("error").and_then(Value::as_str) == Some("success");
        match id {
            REQ_STREAM_PROP if success => {
                let current = value.get("data").and_then(Value::as_str).unwrap_or("");
                if !current.is_empty() {
                    stream_url = Some(current.to_owned());
                }
            }
            REQ_PATH => {
                if success && stream_url.is_none() {
                    stream_url = value.get("data").and_then(Value::as_str).map(str::to_owned);
                }
                saw_path_reply = true;
                break;
            }
            _ => {}
        }
    }
    saw_path_reply.then(|| stream_url.unwrap_or_default())
}

/// Returns the active stream URL of the open single-window `mpv`, `Some("")` when idle, or
/// `None` when no listener exists or the IPC pipe closed before answering.
pub fn current_stream_url(endpoint: &str, timeout: Duration) -> Result<Option<String>, String> {
    let req_stream = json!({"command": ["get_property", CURRENT_STREAM_PROPERTY], "request_id": REQ_STREAM_PROP});
    let req_path = json!({"command": ["get_property", "path"], "request_id": REQ_PATH});
    let payload = format!("{req_stream}\n{req_path}\n");
    Ok(request_once(endpoint, &payload, timeout, read_current_stream_reply)?.flatten())
}

/// Reason [`watch_stream_prefix`] stopped watching an existing window's stream URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchStop {
    WindowClosed,
    SwitchedAway,
    Aborted,
    ConnectFailed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchEvent {
    Matching,
    NonMatching,
    SwitchedAway,
    Closed,
}

fn read_stream_watch_events<R: io::Read>(
    reader: R,
    expected_prefix: &str,
    tx: &mpsc::Sender<WatchEvent>,
) {
    let mut stream_prop: Option<String> = None;
    let mut path_prop: Option<String> = None;
    let mut seen_ours = false;

    for line in BufReader::new(reader).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value.get("event").and_then(Value::as_str) != Some("property-change") {
            continue;
        }
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let prop_val = value
            .get("data")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        match id {
            1 => stream_prop = Some(prop_val),
            2 => path_prop = Some(prop_val),
            _ => continue,
        }

        let effective = stream_prop
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(path_prop.as_deref())
            .unwrap_or("");
        if effective.starts_with(expected_prefix) {
            seen_ours = true;
            if tx.send(WatchEvent::Matching).is_err() {
                return;
            }
        } else if seen_ours {
            let _ = tx.send(WatchEvent::SwitchedAway);
            return;
        } else if tx.send(WatchEvent::NonMatching).is_err() {
            return;
        }
    }
    let _ = tx.send(WatchEvent::Closed);
}

/// Watches the open window over a single IPC connection via `observe_property` until it closes,
/// switches away from `expected_prefix` (after an initial `grace` period), or `should_abort`
/// returns `true`.
pub fn watch_stream_prefix(
    endpoint: &str,
    expected_prefix: &str,
    grace: Duration,
    mut should_abort: impl FnMut() -> bool,
) -> WatchStop {
    let mut conn = match connect(endpoint) {
        Ok(conn) => conn,
        Err(err) if is_no_listener(&err) => return WatchStop::WindowClosed,
        Err(err) => return WatchStop::ConnectFailed(err.to_string()),
    };
    #[cfg(unix)]
    let _ = conn.set_read_timeout(None);

    let commands = [
        json!({"command": ["disable_event", "all"]}),
        json!({"command": ["enable_event", "property-change"]}),
        json!({"command": ["observe_property", 1, CURRENT_STREAM_PROPERTY]}),
        json!({"command": ["observe_property", 2, "path"]}),
    ];
    let mut payload = String::new();
    for cmd in commands {
        payload.push_str(&cmd.to_string());
        payload.push('\n');
    }
    if let Err(err) = conn
        .write_all(payload.as_bytes())
        .and_then(|()| conn.flush())
    {
        return WatchStop::ConnectFailed(format!("failed to subscribe to mpv IPC: {err}"));
    }

    #[cfg(unix)]
    let shutdown_handle = conn.try_clone().ok();
    let expected = expected_prefix.to_owned();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        read_stream_watch_events(conn, &expected, &tx);
    });

    let grace_deadline = std::time::Instant::now() + grace;
    let mut seen_ours = false;
    let mut saw_any_event = false;
    let mut fallback_checked = false;

    loop {
        if should_abort() {
            drop(rx);
            #[cfg(unix)]
            if let Some(stream) = shutdown_handle {
                let _ = stream.shutdown(std::net::Shutdown::Both);
                let _ = handle.join();
            }
            #[cfg(not(unix))]
            let _ = handle;
            return WatchStop::Aborted;
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(WatchEvent::Matching) => {
                seen_ours = true;
                saw_any_event = true;
            }
            Ok(WatchEvent::SwitchedAway) => {
                let _ = handle.join();
                return WatchStop::SwitchedAway;
            }
            Ok(WatchEvent::NonMatching) => {
                saw_any_event = true;
            }
            Ok(WatchEvent::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = handle.join();
                return WatchStop::WindowClosed;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !seen_ours && std::time::Instant::now() >= grace_deadline {
                    if saw_any_event {
                        #[cfg(unix)]
                        if let Some(stream) = shutdown_handle {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            let _ = handle.join();
                        }
                        return WatchStop::SwitchedAway;
                    }
                    if !fallback_checked {
                        fallback_checked = true;
                        match current_stream_url(endpoint, Duration::from_secs(2)) {
                            Ok(None) => return WatchStop::WindowClosed,
                            Ok(Some(url)) if !url.starts_with(expected_prefix) => {
                                return WatchStop::SwitchedAway;
                            }
                            Ok(Some(_)) => seen_ours = true,
                            Err(_) => {}
                        }
                    }
                }
            }
        }
    }
}

/// Tries to hand the new stream to an existing single-window `mpv`.
///
/// All requests are written before any reply is read: a Windows synchronous pipe handle
/// serializes I/O, so a pending read would otherwise block the writes.
pub fn try_handoff(
    endpoint: &str,
    req: &SwitchRequest<'_>,
    timeout: Duration,
) -> Result<HandoffOutcome, String> {
    let Some(replies) = request_once(endpoint, &build_requests(req), timeout, read_replies)? else {
        return Ok(HandoffOutcome::NoWindow);
    };

    match replies.switch_ok {
        Some(Ok(())) => Ok(HandoffOutcome::HandedOff {
            previous_path: replies.path,
            mpv_pid: replies.pid,
        }),
        Some(Err(err)) => Err(format!("mpv rejected stream switch: {err}")),
        None => Err("mpv IPC closed before confirming the stream switch".to_owned()),
    }
}

/// Restores (if minimized) and focuses the top-level window owned by `pid`.
///
/// Windows only lets the foreground process, or a process it started, take the foreground;
/// the launcher qualifies because the browser starts it in response to the user's click.
#[cfg(windows)]
pub fn bring_window_to_front(pid: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

    let Some(hwnd) = find_main_window(pid) else {
        return false;
    };
    // Safety: `hwnd` is a live top-level window handle owned by `pid`.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd) != 0
    }
}

/// First visible, unowned top-level window of process `pid` (mpv's player window).
#[cfg(windows)]
pub(crate) fn find_main_window(pid: u32) -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows_sys::core::BOOL;

    struct Search {
        pid: u32,
        found: HWND,
    }

    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // Safety: `lparam` is the `&mut Search` passed to EnumWindows below and outlives the call.
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut owner_pid = 0u32;
        // Safety: `hwnd` comes from EnumWindows; `owner_pid` is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner_pid) };
        // Safety: plain queries on a window handle supplied by EnumWindows.
        let top_level = unsafe { GetWindow(hwnd, GW_OWNER) }.is_null();
        let visible = unsafe { IsWindowVisible(hwnd) } != 0;
        if owner_pid == search.pid && top_level && visible {
            search.found = hwnd;
            return 0; // stop enumeration
        }
        1
    }

    let mut search = Search {
        pid,
        found: std::ptr::null_mut(),
    };
    // Safety: `visit` only dereferences `lparam` as the `Search` that lives for this call.
    unsafe { EnumWindows(Some(visit), &mut search as *mut Search as LPARAM) };
    (!search.found.is_null()).then_some(search.found)
}

/// Window focusing is left to the window manager outside Windows.
#[cfg(not(windows))]
pub fn bring_window_to_front(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_is_stable_and_per_data_dir() {
        let root = std::env::temp_dir().join(format!("swarmplay-ipc-{}", std::process::id()));
        let (dir_a, dir_b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let new_a = new_ipc_endpoint(&dir_a, &|_| {}).unwrap();
        assert_eq!(
            ipc_endpoint(&dir_a),
            new_a,
            "later launchers find the window"
        );
        let new_b = new_ipc_endpoint(&dir_b, &|_| {}).unwrap();
        assert_ne!(new_a, new_b);
        if cfg!(windows) {
            // Random per window, never derived from the (predictable) data path.
            assert!(is_swarmplay_pipe_name(&new_a), "{new_a}");
            assert_ne!(new_ipc_endpoint(&dir_a, &|_| {}).unwrap(), new_a);
            assert_ne!(
                ipc_endpoint(&root.join("none")),
                ipc_endpoint(&root.join("none"))
            );
        } else {
            assert!(new_a.starts_with(dir_a.to_str().unwrap()));
        }
        assert_eq!(ipc_server_arg("x"), "--input-ipc-server=x");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pipe_names_are_validated() {
        assert!(is_swarmplay_pipe_name(&random_pipe_name()));
        assert!(!is_swarmplay_pipe_name(r"\\.\pipe\other"));
        assert!(!is_swarmplay_pipe_name(r"\\.\pipe\swarmplay-mpv-short"));
    }

    #[test]
    fn ipc_arg_goes_before_separator() {
        let mut args = vec![
            "--config-dir=c".to_owned(),
            "--".to_owned(),
            "url".to_owned(),
        ];
        insert_before_separator(&mut args, "--input-ipc-server=p".to_owned());
        assert_eq!(
            args,
            ["--config-dir=c", "--input-ipc-server=p", "--", "url"]
        );
    }

    #[test]
    fn ipc_requests_are_json_lines_with_switch_args() {
        let req = SwitchRequest {
            stream_url: "http://127.0.0.1:1/s",
            status_url: "http://127.0.0.1:1/s/status",
            reopen_url: "http://127.0.0.1:1/s",
            health_url: "http://127.0.0.1:1/healthz",
            api_mode: "native",
        };
        let text = build_requests(&req);
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("json line"))
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["command"][1], CURRENT_STREAM_PROPERTY);
        assert_eq!(lines[3]["command"][0], "script-message-to");
        assert_eq!(lines[3]["command"][1], STATUS_SCRIPT_NAME);
        assert_eq!(lines[3]["command"][2], "swarmplay-switch");
        assert_eq!(lines[3]["command"][3], "http://127.0.0.1:1/s");
        assert_eq!(lines[3]["command"][7], "native");
    }

    #[test]
    fn replies_parser_skips_events_and_reads_results() {
        let input = concat!(
            "{\"event\":\"property-change\"}\n",
            "{\"data\":\"http://127.0.0.1:1/streams/ace/x\",\"request_id\":1,\"error\":\"success\"}\n",
            "{\"data\":4242,\"request_id\":2,\"error\":\"success\"}\n",
            "{\"request_id\":3,\"error\":\"success\"}\n",
        );
        let r = read_replies(input.as_bytes());
        assert_eq!(r.path.as_deref(), Some("http://127.0.0.1:1/streams/ace/x"));
        assert_eq!(r.pid, Some(4242));
        assert_eq!(r.switch_ok, Some(Ok(())));

        let rejected = read_replies(&b"{\"request_id\":3,\"error\":\"invalid parameter\"}\n"[..]);
        assert_eq!(
            rejected.switch_ok,
            Some(Err("invalid parameter".to_owned()))
        );
    }

    #[test]
    fn missing_endpoint_means_no_window() {
        let endpoint = ipc_endpoint(Path::new("/definitely/not/a/running/swarmplay/instance"));
        let req = SwitchRequest {
            stream_url: "a",
            status_url: "b",
            reopen_url: "c",
            health_url: "d",
            api_mode: "native",
        };
        assert_eq!(
            try_handoff(&endpoint, &req, Duration::from_secs(1)),
            Ok(HandoffOutcome::NoWindow)
        );
        assert_eq!(
            current_stream_url(&endpoint, Duration::from_secs(1)),
            Ok(None)
        );
    }

    #[test]
    fn current_stream_reply_handles_active_fallback_idle_and_closed() {
        let active = concat!(
            "{\"data\":\"http://127.0.0.1:1234/ace/r/1/2\",\"request_id\":1,\"error\":\"success\"}\n",
            "{\"data\":\"http://127.0.0.1:1234/other\",\"request_id\":4,\"error\":\"success\"}\n",
        );
        assert_eq!(
            read_current_stream_reply(active.as_bytes()),
            Some("http://127.0.0.1:1234/ace/r/1/2".to_owned())
        );

        let fallback = concat!(
            "{\"data\":\"\",\"request_id\":1,\"error\":\"success\"}\n",
            "{\"data\":\"http://127.0.0.1:1234/streams/ace/x\",\"request_id\":4,\"error\":\"success\"}\n",
        );
        assert_eq!(
            read_current_stream_reply(fallback.as_bytes()),
            Some("http://127.0.0.1:1234/streams/ace/x".to_owned())
        );

        let idle = concat!(
            "{\"data\":\"\",\"request_id\":1,\"error\":\"success\"}\n",
            "{\"request_id\":4,\"error\":\"property unavailable\"}\n",
        );
        assert_eq!(
            read_current_stream_reply(idle.as_bytes()),
            Some(String::new())
        );

        let closed =
            "{\"data\":\"http://127.0.0.1:1234/x\",\"request_id\":1,\"error\":\"success\"}\n";
        assert_eq!(read_current_stream_reply(closed.as_bytes()), None);
    }

    #[test]
    fn stream_watch_events_detect_switch_fallback_and_close() {
        let prefix = "http://127.0.0.1:43210/";

        // Stale URL during switch, then our prefix, then empty (Esc) -> stops immediately.
        let input = concat!(
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"http://127.0.0.1:11111/old\"}\n",
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"http://127.0.0.1:43210/ace/r/1/2\"}\n",
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"\"}\n",
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"should-not-be-read\"}\n",
        );
        let (tx, rx) = mpsc::channel();
        read_stream_watch_events(input.as_bytes(), prefix, &tx);
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            events,
            vec![
                WatchEvent::NonMatching,
                WatchEvent::Matching,
                WatchEvent::SwitchedAway,
            ]
        );

        // Falls back to `path` (id=2) when `user-data/swarmplay/stream_url` (id=1) is empty.
        let fallback_input = concat!(
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"\"}\n",
            "{\"event\":\"property-change\",\"id\":2,\"data\":\"http://127.0.0.1:43210/ace/r/1/2\"}\n",
            "{\"event\":\"property-change\",\"id\":2,\"data\":\"http://127.0.0.1:99999/other\"}\n",
        );
        let (tx, rx) = mpsc::channel();
        read_stream_watch_events(fallback_input.as_bytes(), prefix, &tx);
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            events,
            vec![
                WatchEvent::NonMatching,
                WatchEvent::Matching,
                WatchEvent::SwitchedAway,
            ]
        );

        // Clean EOF emits Closed.
        let eof_input = "{\"event\":\"property-change\",\"id\":1,\"data\":\"http://127.0.0.1:43210/ace/r/1/2\"}\n";
        let (tx, rx) = mpsc::channel();
        read_stream_watch_events(eof_input.as_bytes(), prefix, &tx);
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(events, vec![WatchEvent::Matching, WatchEvent::Closed]);
    }
}
