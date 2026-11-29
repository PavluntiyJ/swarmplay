//! End-to-end tests for local `.acelive` file playback via an isolated per-session Outpace
//! engine and ephemeral `LocalTransportServer`.
//!
//! Uses the real `swarmplay` launcher binary, real `mpv` (null video/audio outputs), and this
//! test executable acting as a fake `outpace serve`.

mod common;

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use common::player_harness::{Harness, ID, find_mpv, process_alive};
use swarmplay::http::{HttpTimeouts, build_loopback_agent};

static REQUEST_LOG_LOCK: Mutex<()> = Mutex::new(());

fn ts_response() -> Vec<u8> {
    let mut ts = Vec::new();
    for _ in 0..64 {
        let mut pkt = [0xFFu8; 188];
        pkt[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
        ts.extend_from_slice(&pkt);
    }
    let mut out = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ts.len()
    )
    .into_bytes();
    out.extend_from_slice(&ts);
    out
}

fn read_http_head(stream: &mut std::net::TcpStream) -> String {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    while buf.len() < 4096 {
        let max_read = chunk.len().min(4096 - buf.len());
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

/// Fake `outpace serve` entry point; no other test in this file may contain `serve`.
#[test]
fn serve() {
    let (Ok(bind), Ok(_rtmp), Ok(data)) = (
        env::var("OUTPACE_BIND"),
        env::var("OUTPACE_RTMP_BIND"),
        env::var("OUTPACE_DATA_DIR"),
    ) else {
        return;
    };
    let data_dir = PathBuf::from(&data);
    let _ = fs::create_dir_all(&data_dir);
    let allow_non_global = env::var("OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT").as_deref() == Ok("1");
    if allow_non_global {
        let _ = fs::write(
            data_dir.join("isolated.pid"),
            std::process::id().to_string(),
        );
    }

    let addr: SocketAddr = bind.parse().expect("valid OUTPACE_BIND");
    let listener = TcpListener::bind(addr).expect("bind fake outpace");
    let port = listener
        .local_addr()
        .expect("fake outpace local addr")
        .port();
    let log_path = data_dir.join("requests.log");

    for conn in listener.incoming() {
        let Ok(mut stream) = conn else { continue };
        let log_path = log_path.clone();
        let data_dir = data_dir.clone();
        thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let req = read_http_head(&mut stream);
            let mut parts = req.lines().next().unwrap_or("").split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            let target = parts.next().unwrap_or("/").to_owned();
            {
                let _guard = REQUEST_LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(mut f) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                {
                    let _ = f.write_all(format!("{method} {target}\n").as_bytes());
                }
            }

            let (path_only, query) = target.split_once('?').unwrap_or((&target, ""));
            let response: Vec<u8> = if path_only == "/healthz" {
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
            } else if method == "DELETE" {
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec()
            } else if path_only == "/ace/getstream" {
                let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let target_url = pairs
                    .iter()
                    .find(|(k, _)| k == "url")
                    .map(|(_, v)| v.as_str());
                let wants_json = pairs.iter().any(|(k, v)| k == "format" && v == "json");

                if target_url.is_some() && !allow_non_global {
                    let body = r#"{"response":null,"error":"non-global transport disabled"}"#;
                    format!(
                        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .into_bytes()
                } else if wants_json {
                    if let Some(transport_url) = target_url {
                        let agent = build_loopback_agent(HttpTimeouts::all(Duration::from_secs(3)));
                        match agent.get(transport_url).call() {
                            Ok(resp) if resp.status().as_u16() == 200 => {
                                let mut bytes = Vec::new();
                                if resp
                                    .into_body()
                                    .into_reader()
                                    .read_to_end(&mut bytes)
                                    .is_ok()
                                {
                                    let _ =
                                        fs::write(data_dir.join("fetched-transport.bin"), &bytes);
                                }
                            }
                            _ => {}
                        }
                    }
                    let body = format!(
                        r#"{{"response":{{"playback_url":"http://127.0.0.1:{port}/ace/r/1/2","stat_url":"http://127.0.0.1:{port}/ace/stat/1/2"}},"error":null}}"#
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .into_bytes()
                } else {
                    ts_response()
                }
            } else if path_only == "/ace/r/1/2" {
                ts_response()
            } else if path_only == "/ace/stat/1/2" {
                let body = r#"{"response":{"status":"dl","peers":2,"speed_down":100,"speed_up":10,"downloaded":1024,"uploaded":512,"livepos":{"pos":1,"last":2,"buffer_pieces":1,"is_live":1}},"error":null}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes()
            } else if path_only.ends_with("/status") {
                let body =
                    r#"{"network":"ace","phase":"connecting","error":null,"clients":1,"peers":2}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes()
            } else if path_only.starts_with("/streams/ace/") {
                ts_response()
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            };

            let _ = stream.write_all(&response);
            let _ = stream.flush();
        });
    }
}

/// The one running isolated engine's data directory (`data/outpace-local/<launcher pid>`).
fn single_isolated_dir(h: &Harness) -> PathBuf {
    let dirs = h.isolated_data_dirs();
    assert_eq!(
        dirs.len(),
        1,
        "expected exactly one isolated engine data directory, found {dirs:?}\n{}",
        h.diagnostics()
    );
    dirs.into_iter().next().unwrap_or_default()
}

/// The isolated engine must never touch the shared engine's node identity or peer cache.
fn assert_shared_data_untouched(h: &Harness) {
    let shared = h.root.join("data").join("outpace");
    for name in ["isolated.pid", "fetched-transport.bin"] {
        assert!(
            !shared.join(name).exists(),
            "isolated engine wrote {name} into the shared data directory\n{}",
            h.diagnostics()
        );
    }
}

fn wait_for_request_prefix(h: &Harness, prefix: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if h.requests().iter().any(|line| line.starts_with(prefix)) {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn local_acelive_file_with_spaces_plays_via_isolated_engine() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("local-acelive-cli", false, mpv_bin);

    let payload = b"d8:announce19:http://127.0.0.1/ae";
    let acelive_path = h.root.join("My Test Stream.acelive");
    fs::write(&acelive_path, payload).expect("write .acelive file");

    let launcher = h.launch(&acelive_path.to_string_lossy());

    assert!(
        wait_for_request_prefix(&h, "GET /ace/getstream?", Duration::from_secs(30)),
        "isolated engine never received compat getstream request\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request("GET /ace/r/1/2", Duration::from_secs(15)),
        "mpv never opened compat lease playback_url\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(launcher),
        "launcher exited unexpectedly while player was running\n{}",
        h.diagnostics()
    );

    let isolated_dir = single_isolated_dir(&h);
    let fetched = fs::read(isolated_dir.join("fetched-transport.bin"))
        .expect("fake engine should have fetched .acelive bytes from LocalTransportServer");
    assert_eq!(fetched, payload);
    assert_shared_data_untouched(&h);
    assert!(
        h.root
            .join("data")
            .join("logs")
            .join("outpace-local.log")
            .exists(),
        "isolated engine output must go to outpace-local.log\n{}",
        h.diagnostics()
    );

    assert!(
        !h.root.join("data").join("engine.json").exists(),
        "isolated local .acelive playback must not write data/engine.json\n{}",
        h.diagnostics()
    );
    assert!(
        !h.swarmplay_log().contains("My Test Stream.acelive"),
        "swarmplay.log must never contain raw .acelive filenames\n{}",
        h.diagnostics()
    );
}

#[test]
fn dropped_acelive_file_plays_in_waiting_window_and_cleans_up_on_switch() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("local-acelive-drop", false, mpv_bin);

    let waiting = h.launch_args(&[]);
    assert!(
        h.wait_for_mpv_log(
            "[idle] window is waiting for a link",
            Duration::from_secs(30)
        ),
        "waiting window did not open\n{}",
        h.diagnostics()
    );

    let payload = b"d8:announce19:http://127.0.0.1/ae";
    let acelive_path = h.root.join("Dropped Stream.acelive");
    fs::write(&acelive_path, payload).expect("write dropped .acelive file");

    h.send_ipc(&["loadfile", &acelive_path.to_string_lossy(), "replace"]);

    assert!(
        h.wait_for_request("GET /ace/r/1/2", Duration::from_secs(30)),
        "dropped .acelive file did not play in waiting window\n{}",
        h.diagnostics()
    );
    let isolated_dir = single_isolated_dir(&h);
    let fetched = fs::read(isolated_dir.join("fetched-transport.bin"))
        .expect("fake engine should have fetched dropped .acelive bytes");
    assert_eq!(fetched, payload);
    assert_shared_data_untouched(&h);
    assert!(
        !h.root.join("data").join("engine.json").exists(),
        "isolated .acelive playback must not write data/engine.json\n{}",
        h.diagnostics()
    );

    let isolated_pid: u32 = fs::read_to_string(isolated_dir.join("isolated.pid"))
        .expect("read isolated.pid")
        .trim()
        .parse()
        .expect("parse isolated.pid");
    assert!(
        process_alive(isolated_pid),
        "isolated engine pid {isolated_pid} should be running"
    );

    // Switch to a normal stream link; the single-window guardian must stop the isolated engine.
    let switch_launcher = h.launch(&format!("acestream://{ID}"));
    let status = h.wait_exit(switch_launcher, Duration::from_secs(30));
    assert!(
        matches!(status, Some(s) if s.success()),
        "switch launcher should hand off and exit successfully, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(15)),
        "window did not switch to normal stream\n{}",
        h.diagnostics()
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while process_alive(isolated_pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !process_alive(isolated_pid),
        "isolated engine (pid {isolated_pid}) did not stop after switching away from .acelive\n{}",
        h.diagnostics()
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while isolated_dir.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !isolated_dir.exists(),
        "isolated engine data directory was not removed after the session ended\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(waiting),
        "waiting window should remain open after switching\n{}",
        h.diagnostics()
    );
}

#[test]
fn cold_start_acelive_stops_isolated_engine_when_window_switches_away() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("local-acelive-cold-switch", false, mpv_bin);

    let acelive_path = h.root.join("Cold Start.acelive");
    fs::write(&acelive_path, b"d8:announce19:http://127.0.0.1/ae").expect("write .acelive file");

    // Cold start: this launcher owns the window and blocks until it closes.
    let cold_launcher = h.launch(&acelive_path.to_string_lossy());
    assert!(
        h.wait_for_request("GET /ace/r/1/2", Duration::from_secs(30)),
        "cold-start .acelive did not play\n{}",
        h.diagnostics()
    );
    let isolated_dir = single_isolated_dir(&h);
    let isolated_pid: u32 = fs::read_to_string(isolated_dir.join("isolated.pid"))
        .expect("read isolated.pid")
        .trim()
        .parse()
        .expect("parse isolated.pid");
    assert!(process_alive(isolated_pid));

    // Switch the window to a normal stream link; the cold-start launcher must stop its engine
    // while it keeps owning the (still open) window.
    let switch_launcher = h.launch(&format!("acestream://{ID}"));
    let status = h.wait_exit(switch_launcher, Duration::from_secs(30));
    assert!(
        matches!(status, Some(s) if s.success()),
        "switch launcher should hand off and exit successfully, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(15)),
        "window did not switch to normal stream\n{}",
        h.diagnostics()
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    while process_alive(isolated_pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !process_alive(isolated_pid),
        "isolated engine (pid {isolated_pid}) kept running after the cold-start window switched away\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(cold_launcher),
        "cold-start launcher should stay alive while its window is open\n{}",
        h.diagnostics()
    );
}
