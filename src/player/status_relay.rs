//! Answers the player script's engine status requests over mpv's JSON IPC.
//!
//! Without this relay `swarmplay_status.lua` starts a `curl` process for every status poll
//! (every second while connecting, every 5 s as a watchdog while playing). The launcher that
//! started the window waits for mpv anyway, so it connects to the window's IPC endpoint, sets
//! [`READY_PROPERTY`], and answers
//!
//! ```text
//! script-message swarmplay-status-request <id> <url>
//! ```
//!
//! with one keep-alive loopback HTTP connection:
//!
//! ```text
//! script-message-to swarmplay_status swarmplay-status-reply <id> <http code or 0> <body>
//! ```
//!
//! Only plain `GET http://127.0.0.1:<port>/...` requests are made. The script falls back to
//! `curl` while the property is unset or when the relay stops answering.
//!
//! The same connection carries one more request, sent when the user presses Esc and the window
//! returns to its waiting screen:
//!
//! ```text
//! script-message swarmplay-close-session-request <session url>
//! ```
//!
//! The launcher answers it with a `DELETE` of that native session, but only when the URL is a
//! native session of the engine recorded in `engine.json` (see [`resolve_closable`]); anything
//! else is ignored. It needs no reply.
//!
//! One thread reads and writes the connection in turn: a Windows synchronous pipe handle
//! serializes I/O, so a reply written from another thread would wait for the pending read.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::{EngineApi, OutpaceApi, read_engine_state};
use crate::http::{HttpTimeouts, build_loopback_agent};
use crate::logging::Logger;
use crate::player::single_window;

/// Set to `true` once the relay listens; the script uses `curl` until then.
pub const READY_PROPERTY: &str = "user-data/swarmplay/status_relay";
/// Script-opt that tells `swarmplay_status.lua` to wait briefly for the relay at startup
/// instead of starting `curl` for its first polls.
pub const SCRIPT_OPT_ARG: &str = "--script-opts-append=swarmplay-status_relay=1";
const REQUEST: &str = "swarmplay-status-request";
const REPLY: &str = "swarmplay-status-reply";
const CLOSE_REQUEST: &str = "swarmplay-close-session-request";
const SCRIPT_NAME: &str = "swarmplay_status";
/// The script gives up on a reply after 3 s; stay below that.
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
/// Engine status JSON is a few hundred bytes.
const MAX_BODY_BYTES: u64 = 64 * 1024;
const MAX_URL_LEN: usize = 2048;
const MAX_LINE_BYTES: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Stops the relay when dropped. Drop it after mpv exited: on Windows the thread leaves its
/// blocking pipe read only when mpv closes the pipe.
pub struct StatusRelay {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StatusRelay {
    /// `engine_state_file` is `engine.json`: the port of the engine whose sessions this window
    /// may close is read from it when a close request arrives (the engine may have restarted).
    pub fn start(endpoint: String, logger: Arc<Logger>, engine_state_file: PathBuf) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("status-relay".to_owned())
            .spawn(move || {
                if let Err(err) = serve(&endpoint, &logger, &thread_stop, &engine_state_file) {
                    logger.debug(&format!("Status relay stopped: {err}"));
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for StatusRelay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    endpoint: &str,
    logger: &Logger,
    stop: &AtomicBool,
    engine_state_file: &Path,
) -> io::Result<()> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let conn = loop {
        match single_window::connect(endpoint) {
            Ok(conn) => break conn,
            Err(_) if Instant::now() < deadline && !stop.load(Ordering::Relaxed) => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(err),
        }
    };
    let mut writer = &conn;
    for command in [
        json!({ "command": ["disable_event", "all"] }),
        json!({ "command": ["enable_event", "client-message"] }),
        json!({ "command": ["set_property", READY_PROPERTY, true] }),
    ] {
        send(&mut writer, &command)?;
    }
    logger.debug("Status relay connected to the player");

    let agent = build_loopback_agent(HttpTimeouts::all(HTTP_TIMEOUT));
    let mut reader = BufReader::new(&conn);
    let mut line = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => return Ok(()), // mpv exited
            Ok(_) if line.ends_with(b"\n") => {
                match parse_incoming(&line) {
                    Some(Incoming::Status(request)) => {
                        let (code, body) = fetch(&agent, &request.url);
                        send(&mut writer, &reply(&request.id, code, &body))?;
                    }
                    Some(Incoming::CloseSession { url }) => {
                        close_session(engine_state_file, &url, &agent, logger);
                    }
                    None => {}
                }
                line.clear();
            }
            Ok(_) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(err) => return Err(err),
        }
        if line.len() > MAX_LINE_BYTES {
            line.clear();
        }
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    id: String,
    url: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Incoming {
    Status(Request),
    /// Syntactically valid; still checked against the engine by [`resolve_closable`].
    CloseSession {
        url: String,
    },
}

/// Parses one IPC line into a request (anything else is ignored).
fn parse_incoming(line: &[u8]) -> Option<Incoming> {
    let value: Value = serde_json::from_slice(line).ok()?;
    if value.get("event")?.as_str()? != "client-message" {
        return None;
    }
    let args = value.get("args")?.as_array()?;
    if let [name, url] = args.as_slice() {
        let (name, url) = (name.as_str()?, url.as_str()?);
        return (name == CLOSE_REQUEST && is_engine_url(url)).then(|| Incoming::CloseSession {
            url: url.to_owned(),
        });
    }
    parse_status_args(args).map(Incoming::Status)
}

#[cfg(test)]
fn parse_request(line: &[u8]) -> Option<Request> {
    match parse_incoming(line)? {
        Incoming::Status(request) => Some(request),
        Incoming::CloseSession { .. } => None,
    }
}

fn parse_status_args(args: &[Value]) -> Option<Request> {
    let [name, id, url] = args else {
        return None;
    };
    let (name, id, url) = (name.as_str()?, id.as_str()?, url.as_str()?);
    if name != REQUEST
        || id.is_empty()
        || id.len() > 32
        || !id.bytes().all(|b| b.is_ascii_alphanumeric())
        || !is_engine_url(url)
    {
        return None;
    }
    Some(Request {
        id: id.to_owned(),
        url: url.to_owned(),
    })
}

/// The session to close for a close request: `url` itself when it is a native session of the
/// engine on `port` (`http://127.0.0.1:<port>/streams/ace/<selector>`), else `None`. Compat
/// streams have no `DELETE` route and are skipped, like in the single-window handoff.
fn resolve_closable(port: u16, url: &str) -> Option<String> {
    OutpaceApi::new(port).closable_session_url(Some(url), "")
}

fn close_session(engine_state_file: &Path, url: &str, agent: &ureq::Agent, logger: &Logger) {
    let port = match read_engine_state(engine_state_file) {
        Ok(Some(state)) => state.port,
        _ => {
            logger.debug("Close request ignored: no engine state");
            return;
        }
    };
    let Some(session) = resolve_closable(port, url) else {
        logger.debug("Close request ignored: not a native session of this engine");
        return;
    };
    match OutpaceApi::new(port).close_session_with_agent(agent, &session) {
        Ok(code) => logger.info(&format!(
            "Closed the engine session of the stopped stream (HTTP {code})"
        )),
        Err(err) => logger.warn(&format!(
            "Failed to close the engine session of the stopped stream: {err}"
        )),
    }
}

/// Plain HTTP to the loopback engine only (any port: the engine may restart on a new one
/// while the window stays open).
fn is_engine_url(raw: &str) -> bool {
    if raw.len() > MAX_URL_LEN || raw.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

/// Returns the HTTP status and body, or `0` when the engine did not answer.
fn fetch(agent: &ureq::Agent, url: &str) -> (u16, String) {
    let Ok(response) = agent.get(url).call() else {
        return (0, String::new());
    };
    let code = response.status().as_u16();
    let mut body = Vec::new();
    // Reading the body to its end keeps the connection reusable for the next poll.
    match response
        .into_body()
        .into_reader()
        .take(MAX_BODY_BYTES)
        .read_to_end(&mut body)
    {
        Ok(_) => (code, String::from_utf8_lossy(&body).into_owned()),
        Err(_) => (0, String::new()),
    }
}

fn reply(id: &str, code: u16, body: &str) -> Value {
    json!({ "command": ["script-message-to", SCRIPT_NAME, REPLY, id, code.to_string(), body] })
}

fn send(writer: &mut impl Write, value: &Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(value).map_err(io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(args: &[&str]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "event": "client-message", "args": args })).unwrap()
    }

    const STATUS: &str =
        "http://127.0.0.1:41234/streams/ace/0123456789abcdef0123456789abcdef01234567/status";

    #[test]
    fn accepts_loopback_status_requests() {
        assert_eq!(
            parse_request(&line(&[REQUEST, "12", STATUS])),
            Some(Request {
                id: "12".to_owned(),
                url: STATUS.to_owned(),
            })
        );
        assert!(parse_request(&line(&[REQUEST, "a1", "http://127.0.0.1:9/healthz"])).is_some());
    }

    #[test]
    fn rejects_everything_else() {
        for bad in [
            line(&[REQUEST, "1", "https://127.0.0.1:41234/healthz"]),
            line(&[REQUEST, "1", "http://localhost:41234/healthz"]),
            line(&[REQUEST, "1", "http://127.0.0.2:41234/healthz"]),
            line(&[REQUEST, "1", "http://example.com/healthz"]),
            line(&[REQUEST, "1", "http://user:pw@127.0.0.1:41234/healthz"]),
            line(&[REQUEST, "1", "http://127.0.0.1/healthz"]),
            line(&[REQUEST, "1", "http://127.0.0.1:41234/a\nb"]),
            line(&[REQUEST, "1", "file:///etc/passwd"]),
            line(&[REQUEST, "../x", STATUS]),
            line(&[REQUEST, "", STATUS]),
            line(&[REQUEST, "1", STATUS, "extra"]),
            line(&[REQUEST, "1"]),
            line(&["swarmplay-launcher-request", "1", STATUS]),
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
        let long = format!("http://127.0.0.1:1/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(parse_request(&line(&[REQUEST, "1", &long])), None);
    }

    fn native_url(port: u16) -> String {
        format!("http://127.0.0.1:{port}/streams/ace/0123456789abcdef0123456789abcdef01234567")
    }

    #[test]
    fn close_requests_parse_only_loopback_urls() {
        let url = native_url(41234);
        assert_eq!(
            parse_incoming(&line(&[CLOSE_REQUEST, &url])),
            Some(Incoming::CloseSession { url: url.clone() })
        );
        for bad in [
            line(&[CLOSE_REQUEST, "http://example.com/streams/ace/x"]),
            line(&[CLOSE_REQUEST, "https://127.0.0.1:1/streams/ace/x"]),
            line(&[CLOSE_REQUEST, "http://127.0.0.1/streams/ace/x"]),
            line(&[CLOSE_REQUEST, "http://127.0.0.1:1/streams/ace/a\nb"]),
            line(&[CLOSE_REQUEST]),
            line(&[CLOSE_REQUEST, &url, "extra"]),
            line(&["other-message", &url]),
        ] {
            assert_eq!(
                parse_incoming(&bad),
                None,
                "{}",
                String::from_utf8_lossy(&bad)
            );
        }
        // A close request is never read as a status request.
        assert_eq!(parse_request(&line(&[CLOSE_REQUEST, &url])), None);
    }

    #[test]
    fn only_native_sessions_of_the_own_engine_are_closable() {
        let own = native_url(41234);
        assert_eq!(resolve_closable(41234, &own), Some(own.clone()));
        let infohash = format!("{own}:abc");
        assert_eq!(resolve_closable(41234, &infohash), Some(infohash));
        // Another engine's port, other routes, and anything that is not a bare session path.
        assert_eq!(resolve_closable(41235, &own), None);
        for bad in [
            "http://127.0.0.1:41234/streams/ace/".to_owned(),
            "http://127.0.0.1:41234/streams/ace/x/status".to_owned(),
            "http://127.0.0.1:41234/streams/ace/x?y=1".to_owned(),
            "http://127.0.0.1:41234/streams/ace/x#f".to_owned(),
            "http://127.0.0.1:41234/streams/ace/../healthz".to_owned(),
            "http://127.0.0.1:41234/ace/getstream?id=x&format=".to_owned(),
            "http://127.0.0.1:41234/healthz".to_owned(),
            format!("{own}%2f.."),
        ] {
            assert_eq!(resolve_closable(41234, &bad), None, "{bad}");
        }
    }

    #[test]
    fn reply_targets_the_status_script() {
        assert_eq!(
            reply("7", 404, "{}"),
            json!({ "command": ["script-message-to", "swarmplay_status", "swarmplay-status-reply", "7", "404", "{}"] })
        );
    }

    #[test]
    fn fetch_reports_status_body_and_unreachable_engine() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            // Two requests on one keep-alive connection, then a closed port.
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            for (status, body) in [("200 OK", r#"{"phase":"playing"}"#), ("404 Not Found", "")] {
                let mut req = String::new();
                loop {
                    let mut l = String::new();
                    if reader.read_line(&mut l).unwrap() == 0 || l == "\r\n" {
                        break;
                    }
                    req.push_str(&l);
                }
                assert!(req.starts_with("GET /s HTTP/1.1"), "{req}");
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let agent = build_loopback_agent(HttpTimeouts::all(HTTP_TIMEOUT));
        let url = format!("http://127.0.0.1:{port}/s");
        assert_eq!(
            fetch(&agent, &url),
            (200, r#"{"phase":"playing"}"#.to_owned())
        );
        assert_eq!(fetch(&agent, &url), (404, String::new()));
        server.join().unwrap();
        assert_eq!(fetch(&agent, &url), (0, String::new()));
    }
}
