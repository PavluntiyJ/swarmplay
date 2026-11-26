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

use crate::http::{HttpTimeouts, build_http_agent};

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

/// Per-user IPC endpoint derived from the Swarmplay data directory, so different users (or
/// test data directories) never talk to each other's player.
pub fn ipc_endpoint(data_dir: &Path) -> String {
    let digest = Sha256::digest(data_dir.to_string_lossy().as_bytes());
    let tag = hex::encode(&digest[..6]);
    if cfg!(windows) {
        format!(r"\\.\pipe\swarmplay-mpv-{tag}")
    } else {
        data_dir
            .join(format!("mpv-ipc-{tag}.sock"))
            .to_string_lossy()
            .into_owned()
    }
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

/// Returns the engine playback URL to `DELETE` after a switch: only native
/// `/streams/ace/<selector>` sessions on our own engine, and never the stream we switch to.
/// Compat leases (`/ace/r/...`) have no DELETE route; the engine drops them once idle.
pub fn previous_native_session_url(
    previous_path: Option<&str>,
    engine_port: u16,
    new_stream_url: &str,
) -> Option<String> {
    let previous = previous_path?.trim();
    let prefix = format!("http://127.0.0.1:{engine_port}/streams/ace/");
    let selector = previous.strip_prefix(&prefix)?;
    let valid_selector = !selector.is_empty()
        && selector
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'));
    (valid_selector && previous != new_stream_url).then(|| previous.to_owned())
}

/// Best-effort `DELETE` of a native engine session; returns the HTTP status on success.
pub fn close_engine_session(url: &str) -> Result<u16, String> {
    let agent = build_http_agent(HttpTimeouts::total(Duration::from_secs(3)));
    match agent.delete(url).call() {
        Ok(resp) => Ok(resp.status()),
        Err(ureq::Error::Status(code, _)) if code == 404 => Ok(code),
        Err(ureq::Error::Status(code, _)) => Err(format!("HTTP {code}")),
        Err(ureq::Error::Transport(err)) => Err(err.to_string()),
    }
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
fn connect(endpoint: &str) -> io::Result<std::fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let mut last_err = None;
    for _ in 0..10 {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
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
fn connect(endpoint: &str) -> io::Result<std::os::unix::net::UnixStream> {
    std::os::unix::net::UnixStream::connect(endpoint)
}

fn is_no_listener(err: &io::Error) -> bool {
    // NotFound: no pipe/socket file; ConnectionRefused: stale unix socket of a dead mpv.
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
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
    let mut conn = match connect(endpoint) {
        Ok(conn) => conn,
        Err(err) if is_no_listener(&err) => return Ok(HandoffOutcome::NoWindow),
        Err(err) => return Err(format!("failed to connect to mpv IPC: {err}")),
    };

    conn.write_all(build_requests(req).as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("failed to send mpv IPC request: {e}"))?;

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(read_replies(conn));
    });
    // On timeout the reader thread stays blocked on the pipe; the launcher exits soon after.
    let replies = rx
        .recv_timeout(timeout)
        .map_err(|_| "timed out waiting for mpv IPC reply".to_owned())?;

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
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        SW_RESTORE, SetForegroundWindow, ShowWindow,
    };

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
    if search.found.is_null() {
        return false;
    }
    // Safety: `search.found` is a live top-level window handle owned by `pid`.
    unsafe {
        if IsIconic(search.found) != 0 {
            ShowWindow(search.found, SW_RESTORE);
        }
        SetForegroundWindow(search.found) != 0
    }
}

/// Window focusing is left to the window manager outside Windows.
#[cfg(not(windows))]
pub fn bring_window_to_front(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn endpoint_is_stable_and_per_data_dir() {
        let a = ipc_endpoint(Path::new("/data/a"));
        assert_eq!(a, ipc_endpoint(Path::new("/data/a")));
        assert_ne!(a, ipc_endpoint(Path::new("/data/b")));
        if cfg!(windows) {
            assert!(a.starts_with(r"\\.\pipe\swarmplay-mpv-"));
        }
        assert_eq!(ipc_server_arg("x"), "--input-ipc-server=x");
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
    fn previous_session_url_only_for_other_native_sessions_on_our_engine() {
        let native = format!("http://127.0.0.1:16878/streams/ace/{ID}");
        let other = format!("http://127.0.0.1:16878/streams/ace/ih:{ID}");
        assert_eq!(
            previous_native_session_url(Some(&native), 16878, &other),
            Some(native.clone())
        );
        assert_eq!(
            previous_native_session_url(Some(&native), 16878, &native),
            None
        );
        assert_eq!(
            previous_native_session_url(Some(&native), 16879, &other),
            None
        );
        assert_eq!(previous_native_session_url(None, 16878, &other), None);
        let compat = "http://127.0.0.1:16878/ace/r/abc/def";
        assert_eq!(
            previous_native_session_url(Some(compat), 16878, &other),
            None
        );
        let foreign = format!("http://198.51.100.1:16878/streams/ace/{ID}");
        assert_eq!(
            previous_native_session_url(Some(&foreign), 16878, &other),
            None
        );
        let weird = "http://127.0.0.1:16878/streams/ace/x?y=1";
        assert_eq!(
            previous_native_session_url(Some(weird), 16878, &other),
            None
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
    }
}
