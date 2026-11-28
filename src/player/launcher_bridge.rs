//! Runs the player script's launcher actions on the host when mpv is sandboxed (Flatpak).
//!
//! Inside the Flatpak sandbox the launcher binary is usually not visible (AppImage mounts,
//! `/usr/lib/swarmplay` of a package), and when it is, anything started there (the engine
//! supervisor, `outpace`) would live in the sandbox's PID namespace and die with it. So the
//! sandboxed script never starts the launcher itself. It broadcasts
//!
//! ```text
//! script-message swarmplay-launcher-request <id> <run|detach> <args...>
//! ```
//!
//! and the launcher that started the window (it waits for mpv anyway) listens on mpv's JSON
//! IPC socket, which lives in the data directory shared with the sandbox. Allowed requests
//! run as `<launcher> <args...>` on the host, without a shell; `run` requests are answered
//! with `script-message-to swarmplay_status swarmplay-launcher-reply <id> <1|0> <stdout>`.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::input::mask_sensitive;
use crate::logging::Logger;

/// Script-opt that tells `swarmplay_status.lua` to send launcher actions over IPC.
pub const SCRIPT_OPT_ARG: &str = "--script-opts-append=swarmplay-launcher_bridge=1";

const REQUEST: &str = "swarmplay-launcher-request";
const REPLY: &str = "swarmplay-launcher-reply";
const SCRIPT_NAME: &str = "swarmplay_status";
const READY_PROPERTY: &str = "user-data/swarmplay/bridge_ready";
/// Longest accepted link argument (the parser's limit plus one, so it can report "too long").
const MAX_ARG_LEN: usize = crate::input::MAX_INPUT_LEN + 1;
/// The launcher's answers are one or two short lines.
const MAX_REPLY_BYTES: u64 = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Stops listening when dropped (mpv closing the socket also ends the thread).
pub struct LauncherBridge {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LauncherBridge {
    pub fn start(endpoint: String, launcher: PathBuf, logger: Arc<Logger>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("launcher-bridge".to_owned())
            .spawn(move || {
                if let Err(err) = serve(&endpoint, &launcher, &logger, &thread_stop) {
                    logger.warn(&format!("Launcher bridge stopped: {err}"));
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for LauncherBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    endpoint: &str,
    launcher: &Path,
    logger: &Arc<Logger>,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let stream = loop {
        match UnixStream::connect(endpoint) {
            Ok(stream) => break stream,
            Err(_) if Instant::now() < deadline && !stop.load(Ordering::Relaxed) => {
                thread::sleep(Duration::from_millis(100));
            }
            Err(err) => return Err(err),
        }
    };
    stream.set_read_timeout(Some(Duration::from_millis(300)))?;
    let writer = Arc::new(Mutex::new(stream.try_clone()?));
    send(&writer, &json!({ "command": ["disable_event", "all"] }))?;
    send(
        &writer,
        &json!({ "command": ["enable_event", "client-message"] }),
    )?;
    // The script queues requests until this is set, so none is sent before anyone listens.
    send(
        &writer,
        &json!({ "command": ["set_property", READY_PROPERTY, true] }),
    )?;
    logger.debug("Launcher bridge connected to the player");

    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Ok(()), // mpv exited
            Ok(_) if line.ends_with(b"\n") => {
                if let Some(request) = parse_request(&line) {
                    handle(request, launcher, logger, &writer);
                }
                line.clear();
            }
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(err),
        }
        // One IPC line is small; never buffer an endless one.
        if line.len() > 64 * 1024 {
            line.clear();
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    id: String,
    detach: bool,
    args: Vec<String>,
}

/// Parses one IPC line into an allowed request (anything else is ignored).
fn parse_request(line: &[u8]) -> Option<Request> {
    let value: Value = serde_json::from_slice(line).ok()?;
    if value.get("event")?.as_str()? != "client-message" {
        return None;
    }
    let args: Vec<&str> = value
        .get("args")?
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    let [name, id, mode, rest @ ..] = args.as_slice() else {
        return None;
    };
    if *name != REQUEST
        || id.is_empty()
        || id.len() > 32
        || !id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    let detach = match *mode {
        "run" => false,
        "detach" => true,
        _ => return None,
    };
    if !is_allowed(detach, rest) {
        return None;
    }
    Some(Request {
        id: (*id).to_owned(),
        detach,
        args: rest.iter().map(|s| (*s).to_owned()).collect(),
    })
}

/// The launcher actions the player script uses, and nothing else.
fn is_allowed(detach: bool, args: &[&str]) -> bool {
    let plain = |arg: &str| {
        !arg.is_empty() && arg.len() <= MAX_ARG_LEN && !arg.chars().any(char::is_control)
    };
    match (detach, args) {
        (false, ["--check-link", link]) => plain(link),
        (false, ["--link-status" | "--register" | "--unregister" | "--check-updates"]) => true,
        (true, ["--open-logs" | "--open-releases"]) => true,
        // Opening a link: the launcher validates it exactly like a click in the browser.
        (true, [link]) => plain(link) && !link.starts_with('-'),
        _ => false,
    }
}

fn handle(
    request: Request,
    launcher: &Path,
    logger: &Arc<Logger>,
    writer: &Arc<Mutex<UnixStream>>,
) {
    logger.info(&format!(
        "Player action on the host: {} {}",
        if request.detach { "detach" } else { "run" },
        mask_sensitive(&request.args.join(" "))
    ));
    let mut cmd = Command::new(launcher);
    cmd.args(&request.args)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if request.detach {
        match cmd.stdout(Stdio::null()).spawn() {
            // Reaped in the background; the action outlives this window if it has to.
            Ok(mut child) => {
                thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(err) => logger.warn(&format!("Could not start the launcher: {err}")),
        }
        return;
    }
    let logger = Arc::clone(logger);
    let writer = Arc::clone(writer);
    thread::spawn(move || {
        let (ok, out) = match cmd.stdout(Stdio::piped()).spawn() {
            Ok(mut child) => {
                let mut out = Vec::new();
                if let Some(stdout) = child.stdout.take() {
                    let _ = stdout.take(MAX_REPLY_BYTES).read_to_end(&mut out);
                }
                let ok = child.wait().is_ok_and(|status| status.success());
                (ok, String::from_utf8_lossy(&out).into_owned())
            }
            Err(err) => {
                logger.warn(&format!("Could not start the launcher: {err}"));
                (false, String::new())
            }
        };
        let reply = json!({
            "command": ["script-message-to", SCRIPT_NAME, REPLY, request.id, if ok { "1" } else { "0" }, out]
        });
        let _ = send(&writer, &reply);
    });
}

fn send(writer: &Mutex<UnixStream>, value: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    let mut stream = writer
        .lock()
        .map_err(|_| std::io::Error::other("bridge writer poisoned"))?;
    stream.write_all(&line)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(args: &[&str]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "event": "client-message", "args": args })).unwrap()
    }

    #[test]
    fn only_known_launcher_actions_are_accepted() {
        let link = "acestream://0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse_request(&line(&[REQUEST, "7", "run", "--check-link", link])),
            Some(Request {
                id: "7".to_owned(),
                detach: false,
                args: vec!["--check-link".to_owned(), link.to_owned()],
            })
        );
        for ok in [
            line(&[REQUEST, "a1", "run", "--link-status"]),
            line(&[REQUEST, "a1", "run", "--register"]),
            line(&[REQUEST, "a1", "run", "--check-updates"]),
            line(&[REQUEST, "a1", "detach", "--open-logs"]),
            line(&[REQUEST, "a1", "detach", link]),
            line(&[
                REQUEST,
                "a2",
                "run",
                "--check-link",
                "/home/user/My Stream.acelive",
            ]),
            line(&[REQUEST, "a2", "detach", "/home/user/My Stream.acelive"]),
        ] {
            assert!(parse_request(&ok).is_some());
        }
        for bad in [
            // Other options of the launcher (engine supervisor, archive extraction, ...).
            line(&[REQUEST, "1", "run", "--supervise-engine", "--port", "1"]),
            line(&[REQUEST, "1", "detach", "--collect-logs"]),
            line(&[REQUEST, "1", "run", link]),
            line(&[REQUEST, "1", "detach", "--check-link", link]),
            line(&[REQUEST, "1", "run", "--check-link", "a\nb"]),
            line(&[REQUEST, "1", "detach", "--debug"]),
            line(&[REQUEST, "1", "shell", "--register"]),
            line(&[REQUEST, "../x", "run", "--register"]),
            line(&["other-message", "1", "run", "--register"]),
            br#"{"event":"end-file"}"#.to_vec(),
            b"not json".to_vec(),
        ] {
            assert_eq!(
                parse_request(&bad),
                None,
                "{}",
                String::from_utf8_lossy(&bad)
            );
        }
    }
}
