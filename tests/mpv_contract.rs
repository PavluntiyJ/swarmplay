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

/// Minimal synthetic 188-byte MPEG-TS stream (PAT + null packets) used as fallback
/// when `SWARMPLAY_TEST_TS_PATH` is not supplied by CI.
fn fallback_mpeg_ts_bytes() -> Vec<u8> {
    let mut pat = [0xffu8; 188];
    pat[0] = 0x47;
    pat[1] = 0x40;
    pat[2] = 0x00;
    pat[3] = 0x10;
    pat[4] = 0x00;

    let mut null_pkt = [0xffu8; 188];
    null_pkt[0] = 0x47;
    null_pkt[1] = 0x1f;
    null_pkt[2] = 0xff;
    null_pkt[3] = 0x10;

    let mut out = Vec::with_capacity(188 * 64);
    for idx in 0..64 {
        if idx % 16 == 0 {
            out.extend_from_slice(&pat);
        } else {
            out.extend_from_slice(&null_pkt);
        }
    }
    out
}

#[test]
fn mpv_headless_contract_plays_mock_ts_without_lua_errors() {
    let Some(mpv_bin) = env::var_os("SWARMPLAY_MPV_BIN")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    else {
        eprintln!("skipping mpv_contract test: set SWARMPLAY_MPV_BIN to run");
        return;
    };

    let ts_path = env::var_os("SWARMPLAY_TEST_TS_PATH")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty() && p.is_file());
    let has_real_frames = ts_path.is_some();
    let ts_bytes = Arc::new(match ts_path {
        Some(path) => fs::read(&path).expect("read SWARMPLAY_TEST_TS_PATH"),
        None => fallback_mpeg_ts_bytes(),
    });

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

    let mut extra = vec![
        "--vo=null".to_owned(),
        "--ao=null".to_owned(),
        "--force-window=no".to_owned(),
        "--msg-level=all=warn,swarmplay_status=info".to_owned(),
    ];
    if has_real_frames {
        extra.push("--frames=15".to_owned());
    } else {
        extra.push("--end=1".to_owned());
    }
    args.splice(sep_idx..sep_idx, extra);

    let output = Command::new(&mpv_bin)
        .args(&args)
        .output()
        .expect("execute mpv binary");

    stop.store(true, Ordering::Relaxed);
    let _ = server_handle.join();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if has_real_frames {
        assert!(
            output.status.success(),
            "mpv exited with {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        );
    }

    let combined_lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    for forbidden in [
        "stack traceback",
        "attempt to",
        "error loading",
        "lua error",
    ] {
        assert!(
            !combined_lower.contains(forbidden),
            "mpv output contained Lua runtime error `{forbidden}`:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}
