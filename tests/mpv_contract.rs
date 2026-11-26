use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use swarmplay::player::{build_mpv_args, resolve_mpv_config_dir};

const SAMPLE_HEX_ID: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn mpv_headless_contract_plays_mock_ts_without_lua_errors() {
    let mpv_bin = env::var_os("SWARMPLAY_MPV_BIN")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());
    let ts_path = env::var_os("SWARMPLAY_TEST_TS_PATH")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());

    let (Some(mpv_bin), Some(ts_path)) = (mpv_bin, ts_path) else {
        eprintln!(
            "skipping mpv_contract test: set SWARMPLAY_MPV_BIN and SWARMPLAY_TEST_TS_PATH to run"
        );
        return;
    };

    let ts_bytes = Arc::new(fs::read(&ts_path).expect("read SWARMPLAY_TEST_TS_PATH"));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Outpace server");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking listener");
    let addr = listener.local_addr().expect("mock server addr");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let ts_payload = Arc::clone(&ts_bytes);

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let status_json = format!(
        r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"playing","error":null,"clients":1,"peers":3,"buffer_ms":5000}}"#
    );

    let server_handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let ts_clone = Arc::clone(&ts_payload);
                    let stream_p = stream_path.clone();
                    let status_p = status_path.clone();
                    let status_body = status_json.clone();
                    thread::spawn(move || {
                        let _ = socket.set_nonblocking(false);
                        let mut buf = [0u8; 4096];
                        let mut filled = 0usize;
                        while filled < buf.len() {
                            match socket.read(&mut buf[filled..]) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    filled += n;
                                    if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                            }
                        }

                        let req = String::from_utf8_lossy(&buf[..filled]);
                        let req_path = req
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or("");

                        if req_path == stream_p {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                ts_clone.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                            let _ = socket.write_all(&ts_clone);
                        } else if req_path == "/healthz" {
                            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                            let _ = socket.write_all(hdr.as_bytes());
                        } else if req_path == status_p {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                status_body.len(),
                                status_body
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                        } else {
                            let _ = socket.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                        let _ = socket.flush();
                    });
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let config_dir = resolve_mpv_config_dir(&PathBuf::from("."))
        .expect("assets/mpv-config must resolve during tests");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");

    let mut args = build_mpv_args(
        &config_dir,
        &stream_url,
        &status_url,
        &health_url,
        "native",
        30000,
    );
    let sep_idx = args
        .iter()
        .position(|a| a == "--")
        .expect("build_mpv_args must include -- separator");
    args.splice(
        sep_idx..sep_idx,
        [
            "--vo=null".to_owned(),
            "--ao=null".to_owned(),
            "--frames=15".to_owned(),
            "--msg-level=all=warn,swarmplay_status=info".to_owned(),
        ],
    );

    let output = Command::new(&mpv_bin)
        .args(&args)
        .output()
        .expect("execute mpv binary");

    stop.store(true, Ordering::Relaxed);
    let _ = server_handle.join();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "mpv exited with {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    let stderr_lower = stderr.to_ascii_lowercase();
    for forbidden in ["stack traceback", "attempt to", "error loading"] {
        assert!(
            !stderr_lower.contains(forbidden),
            "mpv stderr contained Lua runtime error `{forbidden}`:\n{stderr}"
        );
    }
}
