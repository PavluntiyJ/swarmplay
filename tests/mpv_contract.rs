use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use swarmplay::engine::process::ManagedChild;
use swarmplay::player::{build_mpv_args, resolve_mpv_config_dir};

const SAMPLE_HEX_ID: &str = "0123456789abcdef0123456789abcdef01234567";

fn unique_temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    env::temp_dir().join(format!(
        "swarmplay-mpv-it-{name}-{}-{nanos}",
        std::process::id()
    ))
}

struct DirCleanup(PathBuf);

impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mpegts_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn build_psi_packet(pid: u16, cc: u8, section_without_crc: &[u8]) -> [u8; 188] {
    let mut pkt = [0xFFu8; 188];
    pkt[0] = 0x47;
    pkt[1] = 0x40 | ((pid >> 8) as u8 & 0x1F);
    pkt[2] = (pid & 0xFF) as u8;
    pkt[3] = 0x10 | (cc & 0x0F);
    pkt[4] = 0x00;

    let start = 5;
    let end = start + section_without_crc.len();
    pkt[start..end].copy_from_slice(section_without_crc);
    let crc = mpegts_crc32(section_without_crc);
    pkt[end..end + 4].copy_from_slice(&crc.to_be_bytes());
    pkt
}

/// Builds a playable MPEG-TS payload (PAT + PMT + valid silent 48kHz MP2 frames with advancing PTS)
/// so `mpv` starts real playback and advances `time-pos` without requiring an external `ffmpeg`.
fn build_playable_synthetic_ts(frame_count: usize, pts_offset_frames: usize) -> Vec<u8> {
    let pat_sec = [
        0x00, 0xB0, 0x0D, // table_id=0x00, section_length=13
        0x00, 0x01, // transport_stream_id=1
        0xC1, 0x00, 0x00, // version=0, current=1
        0x00, 0x01, // program_number=1
        0xF0, 0x00, // PMT PID = 0x1000
    ];
    let pat_pkt = build_psi_packet(0x0000, 0, &pat_sec);

    let pmt_sec = [
        0x02, 0xB0, 0x12, // table_id=0x02, section_length=18
        0x00, 0x01, // program_number=1
        0xC1, 0x00, 0x00, // version=0, current=1
        0xE1, 0x00, // PCR_PID = 0x0100
        0xF0, 0x00, // program_info_length = 0
        0x03, // stream_type = MPEG-1 Audio
        0xE1, 0x00, // elementary_PID = 0x0100
        0xF0, 0x00, // ES_info_length = 0
    ];
    let pmt_pkt = build_psi_packet(0x1000, 0, &pmt_sec);

    let mut mp2_frame = [0u8; 144];
    mp2_frame[0] = 0xFF;
    mp2_frame[1] = 0xFD;
    mp2_frame[2] = 0x34;
    mp2_frame[3] = 0xC0;

    let mut out = Vec::with_capacity((frame_count + 6) * 188);
    out.extend_from_slice(&pat_pkt);
    out.extend_from_slice(&pmt_pkt);

    for idx in 0..frame_count {
        if idx > 0 && idx % 10 == 0 {
            out.extend_from_slice(&pat_pkt);
            out.extend_from_slice(&pmt_pkt);
        }
        let pts = 90_000u64 + ((pts_offset_frames + idx) as u64) * 2_160;
        let mut pes = Vec::with_capacity(14 + mp2_frame.len());
        pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xC0]);
        let pes_len = (3 + 5 + mp2_frame.len()) as u16;
        pes.extend_from_slice(&pes_len.to_be_bytes());
        pes.extend_from_slice(&[0x80, 0x80, 0x05]);
        pes.push((0x20 | (((pts >> 30) & 0x07) << 1) | 0x01) as u8);
        pes.push(((pts >> 22) & 0xFF) as u8);
        pes.push(((((pts >> 15) & 0x7F) << 1) | 0x01) as u8);
        pes.push(((pts >> 7) & 0xFF) as u8);
        pes.push((((pts & 0x7F) << 1) | 0x01) as u8);
        pes.extend_from_slice(&mp2_frame);

        let mut pkt = [0xFFu8; 188];
        pkt[0] = 0x47;
        pkt[1] = 0x41; // PUSI=1, PID=0x0100
        pkt[2] = 0x00;
        pkt[3] = 0x30 | ((idx as u8) & 0x0F);
        let payload_len = pes.len();
        let adapt_len = 184 - payload_len - 1;
        pkt[4] = adapt_len as u8;
        pkt[5] = 0x00;
        pkt[188 - payload_len..].copy_from_slice(&pes);
        out.extend_from_slice(&pkt);
    }

    out
}

fn require_mpv_bin() -> Option<PathBuf> {
    let mpv_bin = env::var_os("SWARMPLAY_MPV_BIN")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            // Local fallback: the pinned binary staged by scripts/fetch-third-party.* .
            let exe = if cfg!(windows) { "mpv.exe" } else { "mpv" };
            let vendored = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("vendor")
                .join("mpv")
                .join(exe);
            vendored.is_file().then_some(vendored)
        });
    match &mpv_bin {
        Some(path) => eprintln!("mpv_contract: using real mpv at {}", path.display()),
        None => eprintln!(
            "SKIPPING mpv_contract test: no mpv found (set SWARMPLAY_MPV_BIN or stage vendor/mpv)"
        ),
    }
    mpv_bin
}

fn read_http_path(socket: &mut TcpStream) -> Option<String> {
    let _ = socket.set_nonblocking(false);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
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
    req.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(str::to_owned)
}

#[test]
fn mpv_headless_contract_plays_mock_ts_without_lua_or_uosc_errors() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let ts_path = env::var_os("SWARMPLAY_TEST_TS_PATH")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty() && p.is_file());
    let has_external_ts = ts_path.is_some();
    let ts_bytes = Arc::new(match ts_path {
        Some(path) => fs::read(&path).expect("read SWARMPLAY_TEST_TS_PATH"),
        None => build_playable_synthetic_ts(25, 0),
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
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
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
        "--idle=no".to_owned(),
        "--keep-open=no".to_owned(),
        "--msg-level=all=warn,swarmplay_status=info,uosc=warn".to_owned(),
    ];
    if has_external_ts {
        extra.push("--frames=15".to_owned());
    } else {
        extra.push("--end=0.3".to_owned());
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
    assert!(
        output.status.success(),
        "mpv exited with {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code()
    );

    let combined_lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    for forbidden in [
        "stack traceback",
        "attempt to",
        "error loading",
        "lua error",
        "unknown element kind",
        "[uosc] error",
    ] {
        assert!(
            !combined_lower.contains(forbidden),
            "mpv output contained error `{forbidden}`:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

#[test]
fn mpv_reconnects_and_recovers_after_stream_eof() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let root = unique_temp_dir("reconnect-recover");
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");

    let ts_short = Arc::new(build_playable_synthetic_ts(20, 0));
    let ts_long = Arc::new(build_playable_synthetic_ts(120, 20));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind reconnect mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let stop_flag = Arc::clone(&stop);
    let hits_srv = Arc::clone(&stream_hits);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let hits = Arc::clone(&hits_srv);
                    let short_buf = Arc::clone(&ts_short);
                    let long_buf = Arc::clone(&ts_long);
                    let s_path = stream_path.clone();
                    let st_path = status_path.clone();
                    thread::spawn(move || {
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
                        if req_path == s_path {
                            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                            let payload = if hit == 1 { &short_buf } else { &long_buf };
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                payload.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                            let _ = socket.write_all(payload);
                        } else if req_path == st_path {
                            let phase = if hits.load(Ordering::SeqCst) >= 2 {
                                "playing"
                            } else {
                                "buffering"
                            };
                            let body = format!(
                                r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"{phase}","error":null,"clients":1,"peers":2,"buffer_ms":5000}}"#
                            );
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                        } else if req_path == "/healthz" {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.25,swarmplay-reconnect_timeout_secs=8"
    );

    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut recovered = false;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            panic!("mpv closed on EOF instead of reconnecting (status={status}):\n{log_text}");
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if stream_hits.load(Ordering::SeqCst) >= 2
            && log_text.contains("[reconnect] stream resumed cleanly")
        {
            recovered = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    child.stop_gracefully();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        recovered,
        "expected mpv to reconnect and resume cleanly (hits={}):\n{log_text}",
        stream_hits.load(Ordering::SeqCst)
    );
}

#[test]
fn mpv_shows_retry_prompt_after_reconnect_timeout() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let root = unique_temp_dir("reconnect-timeout");
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");

    let ts_short = Arc::new(build_playable_synthetic_ts(15, 0));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind timeout mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let stop_flag = Arc::clone(&stop);
    let hits_srv = Arc::clone(&stream_hits);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let hits = Arc::clone(&hits_srv);
                    let short_buf = Arc::clone(&ts_short);
                    let s_path = stream_path.clone();
                    let st_path = status_path.clone();
                    thread::spawn(move || {
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
                        if req_path == s_path {
                            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                            if hit == 1 {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    short_buf.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                                let _ = socket.write_all(&short_buf);
                            } else {
                                let _ = socket.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            }
                        } else if req_path == st_path {
                            let body = format!(
                                r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"connecting","error":null,"clients":1,"peers":0,"buffer_ms":0}}"#
                            );
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                        } else if req_path == "/healthz" {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.3,swarmplay-reconnect_timeout_secs=1.2"
    );

    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut gave_up = false;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            panic!(
                "mpv exited instead of keeping Retry prompt open (status={status}):\n{log_text}"
            );
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if log_text.contains("[reconnect] gave up; showing retry prompt") {
            gave_up = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    // Also confirm mpv remains alive waiting for Retry rather than closing immediately.
    thread::sleep(Duration::from_millis(300));
    assert!(
        matches!(child.try_wait(), Ok(None)),
        "mpv closed instead of staying open on Retry prompt"
    );

    child.stop_gracefully();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        gave_up && stream_hits.load(Ordering::SeqCst) >= 2,
        "expected give-up retry prompt after reconnect attempts (hits={}):\n{log_text}",
        stream_hits.load(Ordering::SeqCst)
    );
}

#[test]
fn mpv_reopens_session_on_mid_playback_status_404() {
    run_mid_playback_session_end_case(
        "status-404",
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        "[reconnect] status 404 mid-playback",
    );
}

/// Outpace 1.5+ answers `phase: "ended"` for 60 s after a session ends before it answers 404;
/// the window must reopen on that answer, not wait for the 404.
#[test]
fn mpv_reopens_session_on_mid_playback_status_ended() {
    let body = format!(
        r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"ended","reason":"source_ended","error":null,"clients":0,"peers":0}}"#
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    run_mid_playback_session_end_case(
        "status-ended",
        response.into_bytes(),
        "[reconnect] status ended mid-playback",
    );
}

/// Plays a mock native stream whose `/status` answers `playing` once and then `later_status`,
/// and expects the script to log `expected_log` and open the stream URL again.
fn run_mid_playback_session_end_case(name: &str, later_status: Vec<u8>, expected_log: &str) {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let root = unique_temp_dir(name);
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");

    let ts_head = Arc::new(build_playable_synthetic_ts(25, 0));
    let ts_drip = Arc::new(build_playable_synthetic_ts(8, 25));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let status_hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));

    let later_status = Arc::new(later_status);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind session-end mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let stop_flag = Arc::clone(&stop);
    let hits_srv = Arc::clone(&stream_hits);
    let st_hits_srv = Arc::clone(&status_hits);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let hits = Arc::clone(&hits_srv);
                    let st_hits = Arc::clone(&st_hits_srv);
                    let stop_conn = Arc::clone(&stop_flag);
                    let head_buf = Arc::clone(&ts_head);
                    let drip_buf = Arc::clone(&ts_drip);
                    let later = Arc::clone(&later_status);
                    let s_path = stream_path.clone();
                    let st_path = status_path.clone();
                    thread::spawn(move || {
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
                        if req_path == s_path {
                            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                            if hit == 1 {
                                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n";
                                if socket.write_all(hdr.as_bytes()).is_ok()
                                    && socket.write_all(&head_buf).is_ok()
                                {
                                    let _ = socket.flush();
                                    // Keep the first connection playing (~10 s) until the mid-playback
                                    // session end is seen.
                                    for _ in 0..80 {
                                        if stop_conn.load(Ordering::Relaxed) {
                                            break;
                                        }
                                        thread::sleep(Duration::from_millis(120));
                                        if socket.write_all(&drip_buf).is_err() {
                                            break;
                                        }
                                        let _ = socket.flush();
                                    }
                                }
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    head_buf.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                                let _ = socket.write_all(&head_buf);
                            }
                        } else if req_path == st_path {
                            let count = st_hits.fetch_add(1, Ordering::SeqCst) + 1;
                            if count == 1 {
                                // Answer the first poll only after playback has started, like a
                                // slow first `curl` on Windows: polling must resume anyway.
                                thread::sleep(Duration::from_millis(1000));
                            }
                            if count <= 1 {
                                let body = format!(
                                    r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"playing","error":null,"clients":1,"peers":3,"buffer_ms":5000}}"#
                                );
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                            } else {
                                let _ = socket.write_all(&later);
                            }
                        } else if req_path == "/healthz" {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.25,swarmplay-retry_interval_secs=0.25,swarmplay-reconnect_timeout_secs=8"
    );

    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut reopened = false;
    while Instant::now() < deadline {
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if stream_hits.load(Ordering::SeqCst) >= 2 && log_text.contains(expected_log) {
            reopened = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    child.stop_gracefully();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        reopened,
        "expected `{expected_log}` and a session reopen (stream_hits={}, status_hits={}):\n{log_text}",
        stream_hits.load(Ordering::SeqCst),
        status_hits.load(Ordering::SeqCst)
    );
}

/// While the engine reports `stalled: true`, the window keeps the open connection and waits
/// instead of reopening the stream; it continues on the same connection when data comes back.
#[test]
fn mpv_waits_on_engine_stall_and_resumes_on_the_same_connection() {
    run_source_stall_case(true);
}

/// A stall the engine never recovers from ends with its own message after
/// `source_stall_timeout_secs`, still without reopening the stream.
#[test]
fn mpv_gives_up_after_source_stall_timeout_without_reopening() {
    run_source_stall_case(false);
}

/// Mock engine: the first stream connection plays briefly, then sends nothing for a while
/// (keeping the connection open) while `/status` says `stalled: true`. With `resume`, data
/// continues on that connection afterwards and `stalled` clears.
fn run_source_stall_case(resume: bool) {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let root = unique_temp_dir(if resume {
        "source-stall-resume"
    } else {
        "source-stall-give-up"
    });
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");

    let ts_head = Arc::new(build_playable_synthetic_ts(25, 0));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let stalled = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind source-stall mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let stop_flag = Arc::clone(&stop);
    let hits_srv = Arc::clone(&stream_hits);
    let stalled_srv = Arc::clone(&stalled);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let hits = Arc::clone(&hits_srv);
                    let stalled = Arc::clone(&stalled_srv);
                    let stop_conn = Arc::clone(&stop_flag);
                    let head_buf = Arc::clone(&ts_head);
                    let s_path = stream_path.clone();
                    let st_path = status_path.clone();
                    thread::spawn(move || {
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
                        if req_path == s_path {
                            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n";
                            if hit > 1 || socket.write_all(hdr.as_bytes()).is_err() {
                                return;
                            }
                            let _ = socket.write_all(&head_buf);
                            let _ = socket.flush();
                            // Play about 2 s, stall about 6 s, then (with `resume`) continue.
                            let mut frame = 25;
                            let started = Instant::now();
                            while !stop_conn.load(Ordering::Relaxed) {
                                let elapsed = started.elapsed();
                                let stall = elapsed >= Duration::from_millis(1500)
                                    && (!resume || elapsed < Duration::from_millis(7500));
                                stalled.store(stall, Ordering::SeqCst);
                                if !stall {
                                    let chunk = build_playable_synthetic_ts(5, frame);
                                    frame += 5;
                                    if socket.write_all(&chunk).is_err() {
                                        break;
                                    }
                                    let _ = socket.flush();
                                }
                                thread::sleep(Duration::from_millis(100));
                            }
                        } else if req_path == st_path {
                            let body = if stalled.load(Ordering::SeqCst) {
                                format!(
                                    r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"playing","stalled":true,"idle_ms":30000,"error":null,"clients":1,"peers":2,"buffer_ms":0}}"#
                                )
                            } else {
                                format!(
                                    r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"playing","stalled":false,"idle_ms":0,"error":null,"clients":1,"peers":2,"buffer_ms":5000}}"#
                                )
                            };
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                        } else if req_path == "/healthz" {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");
    // Short stall/reconnect timeouts: without the stall handling the window would reopen 4 s
    // into the ~6 s stall and give up with the reconnect timeout 2 s later.
    let source_timeout = if resume { 30 } else { 4 };
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.25,swarmplay-retry_interval_secs=0.25,swarmplay-stall_reopen_secs=4,swarmplay-reconnect_timeout_secs=2,swarmplay-source_stall_timeout_secs={source_timeout}"
    );

    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .env_remove("SWARMPLAY_UI_LANG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let expected = if resume {
        "[stall] engine is delivering media again"
    } else {
        "[reconnect] gave up; showing retry prompt: The stream stopped sending data and did not resume."
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut done = false;
    while Instant::now() < deadline {
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if log_text.contains(expected) {
            done = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    // With `resume`, playback must carry on: no reopen and no give-up shortly after.
    if resume {
        thread::sleep(Duration::from_secs(2));
    }

    child.stop_gracefully();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert_no_lua_errors(&log_text);
    assert!(
        done,
        "expected `{expected}` (stream_hits={}):\n{log_text}",
        stream_hits.load(Ordering::SeqCst)
    );
    assert!(
        log_text.contains("[stall] engine reports no new media"),
        "expected the engine stall to be noticed:\n{log_text}"
    );
    assert_eq!(
        stream_hits.load(Ordering::SeqCst),
        1,
        "the stream must not be reopened during an engine stall:\n{log_text}"
    );
    assert!(
        !log_text.contains("[reconnect] reopening stream"),
        "the stream must not be reopened during an engine stall:\n{log_text}"
    );
    if resume {
        assert!(
            !log_text.contains("gave up"),
            "playback must continue after the stall:\n{log_text}"
        );
    }
}

/// Reads one request head; returns the path and the `User-Agent` header (lowercased).
fn read_http_head(socket: &mut TcpStream) -> Option<(String, String)> {
    let _ = socket.set_nonblocking(false);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        match socket.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).to_ascii_lowercase();
    let path = head.lines().next()?.split_whitespace().nth(1)?.to_owned();
    let agent = head
        .lines()
        .find_map(|l| l.strip_prefix("user-agent:"))
        .unwrap_or("")
        .trim()
        .to_owned();
    Some((path, agent))
}

#[test]
fn status_polls_go_through_the_launcher_relay_not_curl() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };
    let root = unique_temp_dir("status-relay");
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");

    let ts_bytes = Arc::new(build_playable_synthetic_ts(150, 0));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock engine");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let addr = listener.local_addr().expect("mock engine addr");
    let stop = Arc::new(AtomicBool::new(false));
    let agents = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    let server = {
        let stop = Arc::clone(&stop);
        let agents = Arc::clone(&agents);
        let ts = Arc::clone(&ts_bytes);
        thread::spawn(move || {
            let status_body = format!(
                r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"playing","error":null,"clients":1,"peers":3,"buffer_ms":5000}}"#
            );
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let Some((path, agent)) = read_http_head(&mut socket) else {
                            continue;
                        };
                        if path.ends_with("/status") {
                            agents.lock().unwrap().push(agent);
                            let _ = write!(
                                socket,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{status_body}",
                                status_body.len()
                            );
                        } else if path.starts_with("/streams/ace/") {
                            let ts = Arc::clone(&ts);
                            thread::spawn(move || {
                                let _ = write!(
                                    socket,
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    ts.len()
                                );
                                let _ = socket.write_all(&ts);
                            });
                        } else {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                            );
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let config_dir = resolve_mpv_config_dir(&PathBuf::from("."))
        .expect("assets/mpv-config must resolve during tests");
    let mut args = build_mpv_args(
        &config_dir,
        &format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}"),
        &format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status"),
        &format!("http://{addr}/healthz"),
        "native",
        30000,
    );
    let endpoint = swarmplay::player::single_window::private_ipc_endpoint(&root, &|_| {}).unwrap();
    let sep_idx = args.iter().position(|a| a == "--").expect("-- separator");
    args.splice(
        sep_idx..sep_idx,
        [
            "--vo=null".to_owned(),
            "--ao=null".to_owned(),
            "--force-window=no".to_owned(),
            "--idle=no".to_owned(),
            "--keep-open=no".to_owned(),
            "--end=4".to_owned(),
            "--msg-level=all=warn,swarmplay_status=info".to_owned(),
            swarmplay::player::single_window::ipc_server_arg(&endpoint),
            swarmplay::player::status_relay::SCRIPT_OPT_ARG.to_owned(),
        ],
    );

    let logger =
        Arc::new(swarmplay::logging::Logger::new_named(&root, "relay.log").expect("relay logger"));
    let relay = swarmplay::player::status_relay::StatusRelay::start(
        endpoint,
        logger,
        root.join("engine.json"),
    );
    let output = Command::new(&mpv_bin)
        .args(&args)
        .output()
        .expect("execute mpv binary");
    drop(relay);
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let agents = agents.lock().unwrap().clone();
    assert!(
        !agents.is_empty(),
        "no status request reached the engine\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        agents.iter().all(|a| a.starts_with("ureq")),
        "status requests must come from the launcher relay, got {agents:?}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let lower = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    assert!(
        !lower.contains("stack traceback") && !lower.contains("lua error"),
        "Lua error:\n{stdout}\n{stderr}"
    );
}

fn assert_no_lua_errors(text: &str) {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        // mpv `--log-file` records FFmpeg debug lines such as
        // `[d][ffmpeg] tcp: Starting connection attempt to 127.0.0.1 port ...`.
        if lower.contains("][ffmpeg]") {
            continue;
        }
        for forbidden in [
            "stack traceback",
            "attempt to",
            "error loading",
            "lua error",
        ] {
            assert!(
                !lower.contains(forbidden),
                "mpv log contained `{forbidden}`:\n{text}"
            );
        }
    }
}

fn send_ipc_keypress(endpoint: &str, key: &str) {
    let line = format!("{{\"command\":[\"keypress\",\"{key}\"]}}\n");
    #[cfg(windows)]
    let mut conn = {
        const ERROR_PIPE_BUSY: i32 = 231;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match fs::OpenOptions::new().read(true).write(true).open(endpoint) {
                Err(err)
                    if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(50));
                }
                result => break result.expect("connect to mpv IPC pipe"),
            }
        }
    };
    #[cfg(unix)]
    let mut conn =
        std::os::unix::net::UnixStream::connect(endpoint).expect("connect to mpv IPC socket");
    conn.write_all(line.as_bytes()).expect("write IPC keypress");
    conn.flush().expect("flush IPC keypress");
    thread::sleep(Duration::from_millis(200));
}

#[test]
fn mpv_manual_retry_recovers_after_give_up() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    let root = unique_temp_dir("manual-retry");
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");

    let ts_short = Arc::new(build_playable_synthetic_ts(15, 0));
    let ts_long = Arc::new(build_playable_synthetic_ts(120, 15));
    let stream_hits = Arc::new(AtomicUsize::new(0));
    let allow_recovery = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind retry mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let stream_path = format!("/streams/ace/{SAMPLE_HEX_ID}");
    let status_path = format!("/streams/ace/{SAMPLE_HEX_ID}/status");
    let stop_flag = Arc::clone(&stop);
    let hits_srv = Arc::clone(&stream_hits);
    let recovery_srv = Arc::clone(&allow_recovery);

    let server = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let hits = Arc::clone(&hits_srv);
                    let recovery = Arc::clone(&recovery_srv);
                    let short_buf = Arc::clone(&ts_short);
                    let long_buf = Arc::clone(&ts_long);
                    let s_path = stream_path.clone();
                    let st_path = status_path.clone();
                    thread::spawn(move || {
                        let Some(req_path) = read_http_path(&mut socket) else {
                            return;
                        };
                        if req_path == s_path {
                            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                            if recovery.load(Ordering::SeqCst) {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    long_buf.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                                let _ = socket.write_all(&long_buf);
                            } else if hit == 1 {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    short_buf.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                                let _ = socket.write_all(&short_buf);
                            } else {
                                let _ = socket.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            }
                        } else if req_path == st_path {
                            let (phase, peers, buffer_ms) = if recovery.load(Ordering::SeqCst) {
                                ("playing", 2, 5000)
                            } else {
                                ("connecting", 0, 0)
                            };
                            let body = format!(
                                r#"{{"network":"ace","id":"cid:{SAMPLE_HEX_ID}","phase":"{phase}","error":null,"clients":1,"peers":{peers},"buffer_ms":{buffer_ms}}}"#
                            );
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            );
                            let _ = socket.write_all(hdr.as_bytes());
                        } else if req_path == "/healthz" {
                            let _ = socket.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}");
    let status_url = format!("http://{addr}/streams/ace/{SAMPLE_HEX_ID}/status");
    let health_url = format!("http://{addr}/healthz");
    let endpoint = swarmplay::player::single_window::private_ipc_endpoint(&root, &|_| {})
        .expect("ipc endpoint");
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.3,swarmplay-reconnect_timeout_secs=1.2"
    );

    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(swarmplay::player::single_window::ipc_server_arg(&endpoint))
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let give_up_deadline = Instant::now() + Duration::from_secs(10);
    let mut gave_up = false;
    while Instant::now() < give_up_deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            panic!("mpv exited before giving up (status={status}):\n{log_text}");
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if log_text.contains("[reconnect] gave up; showing retry prompt") {
            gave_up = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(gave_up, "expected mpv to enter failed retry prompt first");

    allow_recovery.store(true, Ordering::SeqCst);
    send_ipc_keypress(&endpoint, "r");

    let recover_deadline = Instant::now() + Duration::from_secs(10);
    let mut recovered = false;
    while Instant::now() < recover_deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            panic!("mpv exited during manual retry (status={status}):\n{log_text}");
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if log_text.contains("[reconnect] stream resumed cleanly") {
            recovered = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    child.stop_gracefully();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert_no_lua_errors(&log_text);
    assert!(
        recovered,
        "expected manual retry (`r`) to resume stream cleanly:\n{log_text}"
    );
}

#[test]
fn mpv_compat_fatal_and_timeout_behave_cleanly() {
    let Some(mpv_bin) = require_mpv_bin() else {
        return;
    };

    // Sub-case A: fatal compat `resp.error` (`protected`) gives up immediately without looping.
    {
        let root = unique_temp_dir("compat-fatal");
        let _cleanup = DirCleanup(root.clone());
        fs::create_dir_all(&root).expect("mkdir temp");
        let log_file = root.join("mpv.log");

        let stream_hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind compat fatal mock");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let addr = listener.local_addr().expect("mock addr");

        let stream_path = format!("/ace/getstream?id={SAMPLE_HEX_ID}");
        let stat_path = format!("/ace/stat/{SAMPLE_HEX_ID}");
        let stop_flag = Arc::clone(&stop);
        let hits_srv = Arc::clone(&stream_hits);

        let server = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let hits = Arc::clone(&hits_srv);
                        let s_path = stream_path.clone();
                        let st_path = stat_path.clone();
                        thread::spawn(move || {
                            let Some(req_path) = read_http_path(&mut socket) else {
                                return;
                            };
                            if req_path == s_path {
                                hits.fetch_add(1, Ordering::SeqCst);
                                let _ = socket.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                            } else if req_path == st_path {
                                let body = r#"{"response":{"status":"dl","error":{"code":"protected"}},"error":null}"#;
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                            } else if req_path == "/healthz" {
                                let _ = socket.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

        let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
        let stream_url = format!("http://{addr}/ace/getstream?id={SAMPLE_HEX_ID}");
        let status_url = format!("http://{addr}/ace/stat/{SAMPLE_HEX_ID}");
        let health_url = format!("http://{addr}/healthz");
        let script_opts = format!(
            "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=compat,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.25,swarmplay-reconnect_timeout_secs=30"
        );

        let mut cmd = Command::new(&mpv_bin);
        cmd.arg(format!("--config-dir={}", config_dir.display()))
            .arg("--vo=null")
            .arg("--ao=null")
            .arg("--force-window=no")
            .arg("--stream-lavf-o=reconnect=0")
            .arg(format!("--log-file={}", log_file.display()))
            .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
            .arg(format!("--script-opts={script_opts}"))
            .arg("--")
            .arg(&stream_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

        // Must give up well before the 30s reconnect_timeout_secs.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut gave_up = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let log_text = fs::read_to_string(&log_file).unwrap_or_default();
                panic!("mpv exited on fatal compat error (status={status}):\n{log_text}");
            }
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            if log_text.contains("[reconnect] gave up; showing retry prompt") {
                gave_up = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        // Wait briefly to ensure no further reopen loop occurs after give_up.
        thread::sleep(Duration::from_millis(500));
        let hits_after = stream_hits.load(Ordering::SeqCst);

        child.stop_gracefully();
        stop.store(true, Ordering::Relaxed);
        let _ = server.join();

        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        assert_no_lua_errors(&log_text);
        assert!(
            gave_up && hits_after <= 2,
            "expected immediate give-up without looping (hits={hits_after}):\n{log_text}"
        );
    }

    // Sub-case B: compat `status="failed"` during reconnect gives up after reconnect_timeout_secs.
    {
        let root = unique_temp_dir("compat-timeout");
        let _cleanup = DirCleanup(root.clone());
        fs::create_dir_all(&root).expect("mkdir temp");
        let log_file = root.join("mpv.log");

        let ts_short = Arc::new(build_playable_synthetic_ts(15, 0));
        let stream_hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind compat timeout mock");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let addr = listener.local_addr().expect("mock addr");

        let stream_path = format!("/ace/getstream?id={SAMPLE_HEX_ID}");
        let stat_path = format!("/ace/stat/{SAMPLE_HEX_ID}");
        let stop_flag = Arc::clone(&stop);
        let hits_srv = Arc::clone(&stream_hits);

        let server = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let hits = Arc::clone(&hits_srv);
                        let short_buf = Arc::clone(&ts_short);
                        let s_path = stream_path.clone();
                        let st_path = stat_path.clone();
                        thread::spawn(move || {
                            let Some(req_path) = read_http_path(&mut socket) else {
                                return;
                            };
                            if req_path == s_path {
                                let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
                                if hit == 1 {
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        short_buf.len()
                                    );
                                    let _ = socket.write_all(hdr.as_bytes());
                                    let _ = socket.write_all(&short_buf);
                                } else {
                                    let _ = socket.write_all(
                                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                    );
                                }
                            } else if req_path == st_path {
                                let body = if hits.load(Ordering::SeqCst) >= 2 {
                                    r#"{"response":{"status":"failed","error":null},"error":null}"#
                                } else {
                                    r#"{"response":{"status":"dl","peers":2,"speed_down":100},"error":null}"#
                                };
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                );
                                let _ = socket.write_all(hdr.as_bytes());
                            } else if req_path == "/healthz" {
                                let _ = socket.write_all(
                                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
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

        let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
        let stream_url = format!("http://{addr}/ace/getstream?id={SAMPLE_HEX_ID}");
        let status_url = format!("http://{addr}/ace/stat/{SAMPLE_HEX_ID}");
        let health_url = format!("http://{addr}/healthz");
        let script_opts = format!(
            "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=compat,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.25,swarmplay-reconnect_timeout_secs=1.2"
        );

        let mut cmd = Command::new(&mpv_bin);
        cmd.arg(format!("--config-dir={}", config_dir.display()))
            .arg("--vo=null")
            .arg("--ao=null")
            .arg("--force-window=no")
            .arg("--stream-lavf-o=reconnect=0")
            .arg(format!("--log-file={}", log_file.display()))
            .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
            .arg(format!("--script-opts={script_opts}"))
            .arg("--")
            .arg(&stream_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut gave_up = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let log_text = fs::read_to_string(&log_file).unwrap_or_default();
                panic!("mpv exited on compat reconnect timeout (status={status}):\n{log_text}");
            }
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            if log_text.contains("[reconnect] gave up; showing retry prompt") {
                gave_up = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        child.stop_gracefully();
        stop.store(true, Ordering::Relaxed);
        let _ = server.join();

        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        assert_no_lua_errors(&log_text);
        assert!(
            gave_up && stream_hits.load(Ordering::SeqCst) >= 2,
            "expected compat status=\"failed\" during reconnect to give up after timeout (hits={}):\n{log_text}",
            stream_hits.load(Ordering::SeqCst)
        );
    }
}

/// A fake launcher that appends its arguments to `launcher.log` (one line per call).
fn write_fake_launcher(dir: &std::path::Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("fake-launcher.cmd");
        fs::write(&path, "@echo off\r\necho %*>>\"%~dp0launcher.log\"\r\n")
            .expect("write launcher");
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-launcher.sh");
        fs::write(
            &path,
            "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/launcher.log\"\n",
        )
        .expect("write launcher");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod launcher");
        path
    }
}

struct DeadEngineRun {
    /// Time from the first stream request to the retry prompt.
    prompt_after: Duration,
    mpv_log: String,
    launcher_log: String,
}

/// Plays a short stream from a mock engine that serves it once and then dies (its listener is
/// dropped, so the port refuses connections like a killed `outpace`), waits for the retry
/// prompt and presses `R`. `None` when no mpv is available.
fn run_dead_engine_case(
    name: &str,
    stream_path: &str,
    query_suffix: &str,
) -> Option<DeadEngineRun> {
    let mpv_bin = require_mpv_bin()?;
    let root = unique_temp_dir(name);
    let _cleanup = DirCleanup(root.clone());
    fs::create_dir_all(&root).expect("mkdir temp");
    let log_file = root.join("mpv.log");
    let launcher = write_fake_launcher(&root);
    let launcher_log = root.join("launcher.log");

    let ts_short = Arc::new(build_playable_synthetic_ts(15, 0));
    let first_hit_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind dying mock");
    listener
        .set_nonblocking(true)
        .expect("non-blocking listener");
    let addr = listener.local_addr().expect("mock addr");

    let path_prefix = stream_path.to_owned();
    let hit_time = Arc::clone(&first_hit_at);
    let server = thread::spawn(move || {
        let mut died_at: Option<Instant> = None;
        // Dies 300 ms after the stream was served: status and /healthz answer until then.
        while died_at.is_none_or(|t| t.elapsed() < Duration::from_millis(300)) {
            match listener.accept() {
                Ok((mut socket, _)) => {
                    let req_path = read_http_path(&mut socket).unwrap_or_default();
                    let is_stream =
                        req_path.starts_with(&path_prefix) && !req_path.contains("/status");
                    let body: Vec<u8> = if is_stream {
                        if died_at.is_none() {
                            died_at = Some(Instant::now());
                            *hit_time.lock().unwrap() = Some(Instant::now());
                        }
                        let mut out = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            ts_short.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&ts_short);
                        out
                    } else if req_path == "/healthz" {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                            .to_vec()
                    } else {
                        let json = r#"{"phase":"connecting","error":null,"peers":1,"buffer_ms":0}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        )
                        .into_bytes()
                    };
                    let _ = socket.write_all(&body);
                    let _ = socket.flush();
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        // `listener` is dropped here: the port is closed from now on.
    });

    let config_dir = resolve_mpv_config_dir(&PathBuf::from(".")).expect("assets/mpv-config");
    let stream_url = format!("http://{addr}{stream_path}{query_suffix}");
    let status_url = format!("http://{addr}{stream_path}/status");
    let health_url = format!("http://{addr}/healthz");
    let endpoint = swarmplay::player::single_window::private_ipc_endpoint(&root, &|_| {})
        .expect("ipc endpoint");
    // The default reconnect timeout (180 s) stays: the prompt must come from the dead engine
    // detection, not from the timeout.
    let script_opts = format!(
        "swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-poll_interval_secs=0.2,swarmplay-retry_interval_secs=0.3"
    );
    let mut cmd = Command::new(&mpv_bin);
    cmd.arg(format!("--config-dir={}", config_dir.display()))
        .arg("--vo=null")
        .arg("--ao=null")
        .arg("--force-window=no")
        .arg("--stream-lavf-o=reconnect=0")
        .arg(swarmplay::player::single_window::ipc_server_arg(&endpoint))
        .arg(format!("--log-file={}", log_file.display()))
        .arg("--msg-level=all=warn,swarmplay_status=info,uosc=warn")
        .arg(format!("--script-opts={script_opts}"))
        .arg("--")
        .arg(&stream_url)
        .env("SWARMPLAY_LAUNCHER", &launcher)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn mpv");

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut prompt_after = None;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_text = fs::read_to_string(&log_file).unwrap_or_default();
            panic!("mpv exited before the retry prompt (status={status}):\n{log_text}");
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        if log_text.contains("[reconnect] gave up; showing retry prompt") {
            let started = first_hit_at.lock().unwrap().expect("stream was requested");
            prompt_after = Some(started.elapsed());
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    send_ipc_keypress(&endpoint, "r");
    thread::sleep(Duration::from_millis(1500));

    child.stop_gracefully();
    let _ = server.join();
    let mpv_log = fs::read_to_string(&log_file).unwrap_or_default();
    assert_no_lua_errors(&mpv_log);
    let launcher_log = fs::read_to_string(&launcher_log).unwrap_or_default();
    let prompt_after =
        prompt_after.unwrap_or_else(|| panic!("no retry prompt within 30 s:\n{mpv_log}"));
    Some(DeadEngineRun {
        prompt_after,
        mpv_log,
        launcher_log,
    })
}

#[test]
fn mpv_offers_retry_quickly_when_the_engine_dies_and_retry_runs_the_launcher() {
    let Some(run) =
        run_dead_engine_case("dead-engine", &format!("/streams/ace/{SAMPLE_HEX_ID}"), "")
    else {
        return;
    };
    assert!(
        run.prompt_after < Duration::from_secs(20),
        "retry prompt took {:?} after the engine died:\n{}",
        run.prompt_after,
        run.mpv_log
    );
    assert!(
        run.mpv_log.contains("[reconnect] engine unreachable"),
        "{}",
        run.mpv_log
    );
    assert!(
        run.mpv_log
            .contains("[reconnect] engine is gone; asking the launcher to start it again"),
        "R must start the launcher, not reopen the dead port:\n{}",
        run.mpv_log
    );
    assert_eq!(
        run.launcher_log.trim(),
        format!("acestream://{SAMPLE_HEX_ID}"),
        "launcher arguments"
    );
}

#[test]
fn mpv_dead_local_file_engine_is_final_and_does_not_run_the_launcher() {
    // The query of a local `.acelive` stream points at the loopback transport server.
    let Some(run) = run_dead_engine_case(
        "dead-local-engine",
        "/ace/getstream",
        "?url=http%3A%2F%2F127.0.0.1%3A1%2Ftoken%2Fstream.acelive&format=",
    ) else {
        return;
    };
    assert!(
        run.prompt_after < Duration::from_secs(20),
        "took {:?}:\n{}",
        run.prompt_after,
        run.mpv_log
    );
    assert!(
        run.mpv_log.contains("[reconnect] engine unreachable"),
        "{}",
        run.mpv_log
    );
    assert!(
        !run.mpv_log.contains("asking the launcher"),
        "a local file's engine cannot be restarted from the window:\n{}",
        run.mpv_log
    );
    assert!(
        run.launcher_log.trim().is_empty(),
        "launcher ran: {}",
        run.launcher_log
    );
}
