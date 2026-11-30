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
const REQ_READY: u64 = 5;
/// `swarmplay_status.lua` sets `user-data/swarmplay/ready` to `true` once every script message
/// a handoff needs (such as `swarmplay-switch`) is registered. mpv serves IPC before its
/// scripts finish loading, and `script-message-to` reports success even when nobody handles
/// the message yet.
///
/// The launcher reads the whole `user-data` map and looks the flag up in it: mpv answers a
/// request for a sub-key that is not set yet with `property not found`, the same error an mpv
/// without `user-data` gives, so the sub-key itself cannot tell "not yet" from "never".
const USER_DATA_PROPERTY: &str = "user-data";
/// How long a handoff waits for a window that answers IPC but has not published
/// the ready flag yet, before sending anyway (a window whose script failed to load).
pub const READY_WAIT: Duration = Duration::from_secs(3);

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

/// Whether the player script of an open window can already receive a stream switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// The script set `user-data/swarmplay/ready`.
    Ready,
    /// The window answers, but the flag is not set yet (the script is still loading).
    NotYet,
    /// This mpv has no `user-data` properties at all: readiness cannot be known, so the window
    /// is treated as usable (the behaviour before the handshake existed).
    Unsupported,
}

impl Readiness {
    /// Whether waiting any longer is pointless.
    pub fn is_final(self) -> bool {
        !matches!(self, Readiness::NotYet)
    }
}

/// Classifies mpv's reply to `get_property user-data`: the map answers (possibly without our
/// keys yet) on every mpv that supports `user-data`; an error means it is not supported.
fn classify_ready_reply(error: &str, data: Option<&Value>) -> Readiness {
    if error != "success" {
        return Readiness::Unsupported;
    }
    let ready = data
        .and_then(|d| d.get("swarmplay"))
        .and_then(|d| d.get("ready"));
    if ready == Some(&Value::Bool(true)) {
        Readiness::Ready
    } else {
        Readiness::NotYet
    }
}

/// Asks the open window whether its player script is ready. `Ok(None)`: no listener, or the
/// connection closed without an answer (the window is closing).
pub fn window_readiness(endpoint: &str, timeout: Duration) -> Result<Option<Readiness>, String> {
    let payload = format!(
        "{}\n",
        json!({"command": ["get_property", USER_DATA_PROPERTY], "request_id": REQ_READY})
    );
    Ok(request_once(endpoint, &payload, timeout, |conn| {
        for line in BufReader::new(conn).lines() {
            let Ok(line) = line else { break };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("request_id").and_then(Value::as_u64) == Some(REQ_READY) {
                let error = value.get("error").and_then(Value::as_str).unwrap_or("");
                return Some(classify_ready_reply(error, value.get("data")));
            }
        }
        None
    })?
    .flatten())
}

/// Polls [`window_readiness`] until the window is final-ready or `max_wait` passes. Returns the
/// last readiness seen (`None`: no answering window). Never waits longer than `max_wait` (plus
/// one probe), so a window whose script failed to load only delays a launch by that bound.
pub fn wait_for_ready(endpoint: &str, max_wait: Duration) -> Option<Readiness> {
    let deadline = std::time::Instant::now() + max_wait;
    let mut last = None;
    loop {
        match window_readiness(endpoint, Duration::from_millis(500)) {
            Ok(Some(r)) if r.is_final() => return Some(r),
            Ok(Some(r)) => last = Some(r),
            // No listener yet / closing / busy: keep polling until the deadline.
            Ok(None) | Err(_) => {}
        }
        if std::time::Instant::now() >= deadline {
            return last;
        }
        thread::sleep(Duration::from_millis(50));
    }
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

const WATCH_ID_STREAM: u64 = 1;
const WATCH_ID_PATH: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchSignal {
    /// An observed property changed: re-read the window's stream.
    Changed,
    /// The IPC connection ended: the window is gone.
    Closed,
}

/// Forwards one [`WatchSignal::Changed`] per observed property change, then
/// [`WatchSignal::Closed`] when the connection ends.
///
/// The event payload is deliberately not trusted: older mpv builds (e.g. distribution mpv on
/// Linux) do not report changes of `user-data` sub-keys, so an observed `stream_url` value can
/// stay stale. A change only triggers a fresh [`current_stream_url`] read.
fn read_watch_signals<R: io::Read>(reader: R, tx: &mpsc::Sender<WatchSignal>) {
    for line in BufReader::new(reader).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let is_watched_change = value.get("event").and_then(Value::as_str)
            == Some("property-change")
            && matches!(
                value.get("id").and_then(Value::as_u64),
                Some(WATCH_ID_STREAM | WATCH_ID_PATH)
            );
        if is_watched_change && tx.send(WatchSignal::Changed).is_err() {
            return;
        }
    }
    let _ = tx.send(WatchSignal::Closed);
}

/// Watches the open window until it closes, its stream no longer starts with
/// `expected_prefix`, or `should_abort` returns `true`.
///
/// One IPC connection observes `user-data/swarmplay/stream_url` and `path`; each change (and
/// the end of the initial `grace` period) leads to one [`current_stream_url`] read, which
/// decides with the same rules as the former once-a-second poll. No timer polls the window.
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
        json!({"command": ["observe_property", WATCH_ID_STREAM, CURRENT_STREAM_PROPERTY]}),
        json!({"command": ["observe_property", WATCH_ID_PATH, "path"]}),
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
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || read_watch_signals(conn, &tx));
    // Unix: unblock and join the reader. Windows: a synchronous pipe read cannot be
    // interrupted; the reader ends with the connection or with the launcher process.
    let finish = |stop: WatchStop| {
        #[cfg(unix)]
        {
            if let Some(stream) = &shutdown_handle {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            let _ = reader.join();
        }
        #[cfg(not(unix))]
        drop(reader);
        stop
    };

    let grace_deadline = std::time::Instant::now() + grace;
    // Check once when the grace period ends even if nothing changed meanwhile.
    let mut check_pending = true;
    loop {
        if should_abort() {
            return finish(WatchStop::Aborted);
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(WatchSignal::Changed) => {
                // Coalesce a burst of changes into one check.
                while let Ok(WatchSignal::Changed) = rx.try_recv() {}
                check_pending = true;
            }
            Ok(WatchSignal::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return finish(WatchStop::WindowClosed);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if check_pending && std::time::Instant::now() >= grace_deadline {
            check_pending = false;
            match current_stream_url(endpoint, Duration::from_secs(2)) {
                Ok(None) => return finish(WatchStop::WindowClosed),
                Ok(Some(url)) if !url.starts_with(expected_prefix) => {
                    return finish(WatchStop::SwitchedAway);
                }
                Ok(Some(_)) => {}
                // Busy or slow window: try again on the next tick.
                Err(_) => check_pending = true,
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
    // A window that just started may answer IPC before its script handles the switch message;
    // the message would be acknowledged and dropped. Bounded: after `READY_WAIT` send anyway.
    let _ = wait_for_ready(endpoint, READY_WAIT);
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
    // SAFETY: `hwnd` is a non-null window handle returned by `find_main_window`; `IsIconic`,
    // `ShowWindow`, and `SetForegroundWindow` handle an invalidated HWND safely.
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
        // SAFETY: `lparam` is `&raw mut search` passed to `EnumWindows` below and lives on the
        // caller's stack for the entire synchronous enumeration.
        let search = unsafe { &mut *(lparam as *mut Search) };
        let mut owner_pid = 0u32;
        // SAFETY: `hwnd` is supplied by `EnumWindows`, and `owner_pid` is a valid out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, &mut owner_pid) };
        // SAFETY: `hwnd` is supplied by `EnumWindows`; `GetWindow` only inspects its owner link.
        let top_level = unsafe { GetWindow(hwnd, GW_OWNER) }.is_null();
        // SAFETY: `hwnd` is supplied by `EnumWindows`; `IsWindowVisible` is a read-only query.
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
    // SAFETY: `visit` only casts `lparam` back to `&mut Search`, and `search` lives on this
    // stack frame for the entire synchronous `EnumWindows` call.
    unsafe { EnumWindows(Some(visit), &raw mut search as LPARAM) };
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
    fn ready_reply_classification() {
        let ready = json!({"osc": {}, "swarmplay": {"ready": true}});
        let not_true = json!({"swarmplay": {"ready": false}});
        let other_keys = json!({"osc": {}, "swarmplay": {"stream_url": ""}});
        let empty = json!({});
        assert_eq!(
            classify_ready_reply("success", Some(&ready)),
            Readiness::Ready
        );
        for data in [Some(&not_true), Some(&other_keys), Some(&empty), None] {
            assert_eq!(classify_ready_reply("success", data), Readiness::NotYet);
        }
        // An mpv without `user-data` cannot answer the map request.
        assert_eq!(
            classify_ready_reply("property not found", None),
            Readiness::Unsupported
        );
        assert!(Readiness::Ready.is_final());
        assert!(Readiness::Unsupported.is_final());
        assert!(!Readiness::NotYet.is_final());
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
        assert_eq!(
            window_readiness(&endpoint, Duration::from_secs(1)),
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
    fn watch_reader_signals_observed_changes_and_close() {
        // Every change of an observed id is a signal (values are re-read, never trusted);
        // replies, other events and other ids are ignored; the end of the stream is Closed.
        let input = concat!(
            "{\"request_id\":0,\"error\":\"success\"}\n",
            "{\"event\":\"property-change\",\"id\":1,\"data\":\"http://127.0.0.1:43210/s\"}\n",
            "{\"event\":\"property-change\",\"id\":2}\n",
            "{\"event\":\"property-change\",\"id\":7,\"data\":\"x\"}\n",
            "{\"event\":\"end-file\"}\n",
            "not json\n",
            "{\"event\":\"property-change\",\"id\":2,\"data\":\"\"}\n",
        );
        let (tx, rx) = mpsc::channel();
        read_watch_signals(input.as_bytes(), &tx);
        let signals: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            signals,
            vec![
                WatchSignal::Changed,
                WatchSignal::Changed,
                WatchSignal::Changed,
                WatchSignal::Closed,
            ]
        );

        // The watcher dropped its receiver: the reader stops without panicking.
        let (tx, rx) = mpsc::channel();
        drop(rx);
        read_watch_signals(input.as_bytes(), &tx);
    }
}
