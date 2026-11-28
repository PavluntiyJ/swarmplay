//! Ephemeral loopback HTTP server for local `.acelive` transport files.
//!
//! Serves a single validated `.acelive` payload on `127.0.0.1:<port>/<32-hex-token>/stream.acelive`
//! for an isolated per-session `outpace serve` process (ADR 0008).

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::input::MAX_LOCAL_TRANSPORT_BYTES;
use crate::private_fs::random_tag;

const MAX_REQUEST_HEAD_BYTES: usize = 4096;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Loopback-only HTTP server exposing one validated `.acelive` file behind a random token.
pub struct LocalTransportServer {
    port: u16,
    token: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalTransportServer {
    /// Reads and validates `file_path`, binds `127.0.0.1:0`, and starts serving the payload.
    pub fn start(file_path: &Path) -> Result<Self, String> {
        let payload = read_validated_payload(file_path)?;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|err| format!("failed to bind local transport server: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("failed to read local transport address: {err}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("failed to configure local transport listener: {err}"))?;

        let token = random_tag();
        let expected_path = format!("/{token}/stream.acelive");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("local-transport".to_owned())
            .spawn(move || {
                while !thread_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            handle_connection(&mut stream, &expected_path, &payload);
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                        Err(_) => {
                            thread::sleep(ACCEPT_POLL_INTERVAL);
                        }
                    }
                }
            })
            .map_err(|err| format!("failed to spawn local transport thread: {err}"))?;

        Ok(Self {
            port,
            token,
            stop,
            handle: Some(handle),
        })
    }

    /// Loopback URL (`http://127.0.0.1:<port>/<token>/stream.acelive`) for the isolated engine.
    pub fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/{}/stream.acelive",
            self.port, self.token
        )
    }
}

impl Drop for LocalTransportServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_validated_payload(file_path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(file_path)
        .map_err(|err| format!("failed to inspect local .acelive file: {err}"))?;
    if !meta.is_file() {
        return Err("local .acelive path is not a regular file".to_owned());
    }
    if meta.len() == 0 {
        return Err("local .acelive file is empty".to_owned());
    }
    if meta.len() > MAX_LOCAL_TRANSPORT_BYTES as u64 {
        return Err(format!(
            "local .acelive file exceeds maximum size ({} > {MAX_LOCAL_TRANSPORT_BYTES} bytes)",
            meta.len()
        ));
    }

    let file = fs::File::open(file_path)
        .map_err(|err| format!("failed to open local .acelive file: {err}"))?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_LOCAL_TRANSPORT_BYTES));
    file.take((MAX_LOCAL_TRANSPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("failed to read local .acelive file: {err}"))?;

    if bytes.is_empty() {
        return Err("local .acelive file is empty".to_owned());
    }
    if bytes.len() > MAX_LOCAL_TRANSPORT_BYTES {
        return Err(format!(
            "local .acelive file exceeds maximum size ({} > {MAX_LOCAL_TRANSPORT_BYTES} bytes)",
            bytes.len()
        ));
    }
    if bytes[0] != b'd' {
        return Err("local .acelive file is not a valid bencoded descriptor".to_owned());
    }
    Ok(bytes)
}

fn handle_connection(stream: &mut TcpStream, expected_path: &str, payload: &[u8]) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));

    let head = read_request_head(stream);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    if target == expected_path && matches!(method, "GET" | "HEAD") {
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        if stream.write_all(header.as_bytes()).is_ok() && method == "GET" {
            let _ = stream.write_all(payload);
        }
    } else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let _ = stream.flush();
}

fn read_request_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    while buf.len() < MAX_REQUEST_HEAD_BYTES {
        let max_read = chunk.len().min(MAX_REQUEST_HEAD_BYTES - buf.len());
        match stream.read(&mut chunk[..max_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n")
                {
                    break;
                }
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{HttpTimeouts, build_loopback_agent};

    #[test]
    fn serves_valid_acelive_on_get_and_head_and_rejects_other_paths() {
        let dir = std::env::temp_dir().join(format!("swarmplay-local-transport-{}", random_tag()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("stream.acelive");
        let payload = b"d8:announce19:http://127.0.0.1/ae".to_vec();
        fs::write(&file, &payload).expect("write .acelive");

        let server = LocalTransportServer::start(&file).expect("start server");
        let url = server.url();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(url.ends_with("/stream.acelive"));

        let agent = build_loopback_agent(HttpTimeouts::all(Duration::from_secs(2)));
        let resp = agent.get(&url).call().expect("GET valid URL");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let mut body = Vec::new();
        resp.into_body()
            .into_reader()
            .read_to_end(&mut body)
            .expect("read GET body");
        assert_eq!(body, payload);

        let head_resp = agent.head(&url).call().expect("HEAD valid URL");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(payload.len().to_string().as_str())
        );

        let wrong_token = format!("http://127.0.0.1:{}/wrongtoken/stream.acelive", server.port);
        let wrong_resp = agent.get(&wrong_token).call().expect("GET wrong token");
        assert_eq!(wrong_resp.status().as_u16(), 404);

        let post_resp = agent.post(&url).send_empty().expect("POST stream URL");
        assert_eq!(post_resp.status().as_u16(), 404);

        drop(server);
        assert!(agent.get(&url).call().is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn start_rejects_missing_empty_oversized_and_non_bencoded_files() {
        let dir = std::env::temp_dir().join(format!("swarmplay-lt-invalid-{}", random_tag()));
        fs::create_dir_all(&dir).expect("create temp dir");

        assert!(LocalTransportServer::start(&dir.join("missing.acelive")).is_err());

        let empty = dir.join("empty.acelive");
        fs::write(&empty, b"").expect("write empty");
        assert!(LocalTransportServer::start(&empty).is_err());

        let oversized = dir.join("big.acelive");
        fs::write(&oversized, vec![b'd'; MAX_LOCAL_TRANSPORT_BYTES + 1]).expect("write big");
        assert!(LocalTransportServer::start(&oversized).is_err());

        let plain = dir.join("plain.acelive");
        fs::write(&plain, b"not bencoded").expect("write plain");
        assert!(LocalTransportServer::start(&plain).is_err());

        let _ = fs::remove_dir_all(dir);
    }
}
