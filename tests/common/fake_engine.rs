#![allow(dead_code)]

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const TS_PACKET_LEN: usize = 188;

/// Configurable response behavior for `GET /streams/ace/<id>/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeStatusScenario {
    Playing { peers: u32 },
    BufferingThenPlaying { buffering_polls: usize, peers: u32 },
    FailedNoPeers,
    FailedUnresolvable,
    NotFound404,
}

/// Configuration for [`FakeEngine`].
#[derive(Debug, Clone)]
pub struct FakeEngineConfig {
    pub healthz_healthy: bool,
    pub healthz_delay: Duration,
    pub status_scenario: FakeStatusScenario,
}

impl Default for FakeEngineConfig {
    fn default() -> Self {
        Self {
            healthz_healthy: true,
            healthz_delay: Duration::ZERO,
            status_scenario: FakeStatusScenario::Playing { peers: 4 },
        }
    }
}

struct SharedState {
    port: u16,
    healthz_healthy: AtomicBool,
    healthz_delay_ms: AtomicUsize,
    status_poll_count: AtomicUsize,
    scenario: Mutex<FakeStatusScenario>,
    recorded_paths: Mutex<Vec<String>>,
    stop: AtomicBool,
    ts_payload: Vec<u8>,
}

/// In-process HTTP mock of the Outpace API (as of `v1.3.0`, unchanged for these routes in `v1.4.0`) on `127.0.0.1:<ephemeral_port>`.
pub struct FakeEngine {
    shared: Arc<SharedState>,
    handle: Option<JoinHandle<()>>,
}

impl FakeEngine {
    /// Starts a fake Outpace server on `127.0.0.1:0` with default configuration.
    pub fn start_default() -> Self {
        Self::start(FakeEngineConfig::default())
    }

    /// Starts a fake Outpace server on `127.0.0.1:0` with explicit configuration.
    pub fn start(config: FakeEngineConfig) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind FakeEngine");
        let port = listener.local_addr().expect("FakeEngine local addr").port();

        let ts_payload = load_or_build_ts_payload();
        let shared = Arc::new(SharedState {
            port,
            healthz_healthy: AtomicBool::new(config.healthz_healthy),
            healthz_delay_ms: AtomicUsize::new(config.healthz_delay.as_millis() as usize),
            status_poll_count: AtomicUsize::new(0),
            scenario: Mutex::new(config.status_scenario),
            recorded_paths: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            ts_payload,
        });

        let thread_shared = Arc::clone(&shared);
        let handle = thread::spawn(move || {
            for stream_res in listener.incoming() {
                if thread_shared.stop.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream_res else {
                    continue;
                };
                if thread_shared.stop.load(Ordering::Acquire) {
                    break;
                }
                let conn_shared = Arc::clone(&thread_shared);
                thread::spawn(move || {
                    handle_connection(stream, &conn_shared);
                });
            }
        });

        Self {
            shared,
            handle: Some(handle),
        }
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.shared.port)
    }

    pub fn recorded_paths(&self) -> Vec<String> {
        self.shared
            .recorded_paths
            .lock()
            .expect("lock recorded_paths")
            .clone()
    }

    pub fn request_count(&self) -> usize {
        self.shared
            .recorded_paths
            .lock()
            .expect("lock recorded_paths")
            .len()
    }

    pub fn set_healthz_healthy(&self, healthy: bool) {
        self.shared
            .healthz_healthy
            .store(healthy, Ordering::Release);
    }

    pub fn set_status_scenario(&self, scenario: FakeStatusScenario) {
        self.shared.status_poll_count.store(0, Ordering::Release);
        *self.shared.scenario.lock().expect("lock scenario") = scenario;
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.shared.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FakeEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_connection(mut stream: TcpStream, state: &SharedState) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let Some((method, target)) = read_request_line(&mut stream) else {
        return;
    };

    state
        .recorded_paths
        .lock()
        .expect("lock recorded_paths")
        .push(target.clone());

    let path_only = target.split('?').next().unwrap_or(&target);

    if method == "GET" && path_only == "/healthz" {
        let delay_ms = state.healthz_delay_ms.load(Ordering::Acquire);
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms as u64));
        }
        if state.healthz_healthy.load(Ordering::Acquire) {
            write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", b"ok");
        } else {
            write_response(
                &mut stream,
                "503 Service Unavailable",
                "text/plain; charset=utf-8",
                b"unhealthy",
            );
        }
        return;
    }

    if method == "GET" && path_only == "/streams" {
        write_response(
            &mut stream,
            "200 OK",
            "application/json",
            br#"{"streams":[]}"#,
        );
        return;
    }

    if method == "GET" && path_only.starts_with("/streams/ace/") && path_only.ends_with("/status") {
        let id = path_only
            .trim_start_matches("/streams/ace/")
            .trim_end_matches("/status");
        handle_native_status(&mut stream, state, id);
        return;
    }

    if method == "DELETE" && path_only.starts_with("/streams/ace/") {
        write_empty(&mut stream, "204 No Content");
        return;
    }

    if method == "GET" && path_only.starts_with("/streams/ace/") {
        write_ts_response(&mut stream, &state.ts_payload);
        return;
    }

    if method == "GET" && path_only == "/ace/getstream" {
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        let wants_json = query.split('&').any(|pair| pair == "format=json");
        if wants_json {
            let port = state.port;
            let id = "0123456789abcdef0123456789abcdef01234567";
            let body = format!(
                r#"{{"response":{{"playback_url":"http://127.0.0.1:{port}/streams/ace/{id}","stat_url":"http://127.0.0.1:{port}/ace/stat/{id}/tok","command_url":"http://127.0.0.1:{port}/ace/cmd/{id}/tok","is_live":1,"is_encrypted":0,"metadata":{{"title":"Example Stream","bitrate":2450000,"categories":["other"]}}}},"error":null}}"#
            );
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        } else {
            write_ts_response(&mut stream, &state.ts_payload);
        }
        return;
    }

    if method == "GET" && path_only.starts_with("/ace/stat/") {
        let body = br#"{"response":{"status":"dl","peers":4,"speed_down":320,"speed_up":64,"downloaded":1048576,"uploaded":262144,"livepos":{"pos":1200,"last":1210,"buffer_pieces":4,"is_live":1},"metadata":{"title":"Example Stream","bitrate":2450000,"categories":["other"]}},"error":null}"#;
        write_response(&mut stream, "200 OK", "application/json", body);
        return;
    }

    write_response(
        &mut stream,
        "404 Not Found",
        "application/json",
        br#"{"error":{"code":"not_found","message":"unknown route"}}"#,
    );
}

fn handle_native_status(stream: &mut TcpStream, state: &SharedState, raw_id: &str) {
    let display_id = if raw_id.contains(':') {
        raw_id.to_owned()
    } else {
        format!("cid:{raw_id}")
    };

    let scenario = state.scenario.lock().expect("lock scenario").clone();
    match scenario {
        FakeStatusScenario::NotFound404 => {
            write_response(
                stream,
                "404 Not Found",
                "application/json",
                br#"{"error":{"code":"not_found","message":"stream is not active"}}"#,
            );
        }
        FakeStatusScenario::FailedNoPeers => {
            let body = format!(
                r#"{{"network":"ace","id":"{display_id}","phase":"failed","error":{{"code":"no_peers","message":"no peer is sharing this stream"}},"clients":0,"peers":0}}"#
            );
            write_response(stream, "200 OK", "application/json", body.as_bytes());
        }
        FakeStatusScenario::FailedUnresolvable => {
            let body = format!(
                r#"{{"network":"ace","id":"{display_id}","phase":"failed","error":{{"code":"unresolvable","message":"descriptor could not be resolved"}},"clients":0,"peers":0}}"#
            );
            write_response(stream, "200 OK", "application/json", body.as_bytes());
        }
        FakeStatusScenario::Playing { peers } => {
            let body = active_playing_json(&display_id, peers);
            write_response(stream, "200 OK", "application/json", body.as_bytes());
        }
        FakeStatusScenario::BufferingThenPlaying {
            buffering_polls,
            peers,
        } => {
            let poll = state.status_poll_count.fetch_add(1, Ordering::AcqRel);
            let body = if poll < buffering_polls {
                format!(
                    r#"{{"network":"ace","id":"{display_id}","phase":"connecting","error":null,"clients":1,"peers":{peers},"buffer_ms":500}}"#
                )
            } else {
                active_playing_json(&display_id, peers)
            };
            write_response(stream, "200 OK", "application/json", body.as_bytes());
        }
    }
}

fn active_playing_json(display_id: &str, peers: u32) -> String {
    format!(
        r#"{{"network":"ace","id":"{display_id}","phase":"playing","error":null,"clients":1,"peers":{peers},"bitrate":2450000,"buffer_ms":6200,"uploaded":1048576,"peers_served":2,"normalization":null,"livepos":{{"pos":1200,"last":1210,"live_first":null,"live_last":null,"buffer_pieces":4,"buffer_complete":true,"is_live":1,"first_ts":null,"last_ts":null}},"recovery":{{"upstream_reconnects":0,"stale_teardowns":0,"skipped_evicted_gaps":0,"signature_rejects":0,"active_upstreams":{peers}}},"metadata":{{"title":"Example Stream","bitrate":2450000,"categories":["other"]}}}}"#
    )
}

fn read_request_line(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 8192 {
            break;
        }
    }

    let text = String::from_utf8_lossy(&buf);
    let first_line = text.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    Some((method, target))
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_empty(stream: &mut TcpStream, status: &str) {
    let header = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.flush();
}

fn write_ts_response(stream: &mut TcpStream, ts_bytes: &[u8]) {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nIcy-Name: Example Stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        ts_bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(ts_bytes);
    let _ = stream.flush();
}

fn load_or_build_ts_payload() -> Vec<u8> {
    if let Ok(path) = env::var("SWARMPLAY_TEST_TS_PATH")
        && !path.is_empty()
        && let Ok(bytes) = fs::read(&path)
        && !bytes.is_empty()
    {
        return bytes;
    }
    build_synthetic_mpeg_ts(24)
}

/// Generates `total_packets` valid 188-byte MPEG-TS packets (PAT + PMT + null padding).
fn build_synthetic_mpeg_ts(total_packets: usize) -> Vec<u8> {
    let pat = build_pat_packet();
    let pmt = build_pmt_packet();
    let null = build_null_packet();

    let count = total_packets.max(3);
    let mut out = Vec::with_capacity(count * TS_PACKET_LEN);
    out.extend_from_slice(&pat);
    out.extend_from_slice(&pmt);
    for _ in 2..count {
        out.extend_from_slice(&null);
    }
    out
}

fn build_pat_packet() -> [u8; TS_PACKET_LEN] {
    let mut pkt = [0xFFu8; TS_PACKET_LEN];
    // Sync, PUSI=1, PID=0x0000, payload-only, CC=0
    pkt[0..5].copy_from_slice(&[0x47, 0x40, 0x00, 0x10, 0x00]);
    let section_without_crc: [u8; 12] = [
        0x00, // table_id = PAT
        0xB0, 0x0D, // section_syntax_indicator=1, section_length=13
        0x00, 0x01, // transport_stream_id = 1
        0xC1, // version=0, current_next=1
        0x00, 0x00, // section_number=0, last_section_number=0
        0x00, 0x01, // program_number = 1
        0xE1, 0x00, // program_map_PID = 0x0100
    ];
    let crc = mpeg_crc32(&section_without_crc);
    pkt[5..17].copy_from_slice(&section_without_crc);
    pkt[17..21].copy_from_slice(&crc.to_be_bytes());
    pkt
}

fn build_pmt_packet() -> [u8; TS_PACKET_LEN] {
    let mut pkt = [0xFFu8; TS_PACKET_LEN];
    // Sync, PUSI=1, PID=0x0100, payload-only, CC=0
    pkt[0..5].copy_from_slice(&[0x47, 0x41, 0x00, 0x10, 0x00]);
    let section_without_crc: [u8; 17] = [
        0x02, // table_id = PMT
        0xB0, 0x12, // section_syntax_indicator=1, section_length=18
        0x00, 0x01, // program_number = 1
        0xC1, // version=0, current_next=1
        0x00, 0x00, // section_number=0, last_section_number=0
        0xE1, 0x01, // PCR_PID = 0x0101
        0xF0, 0x00, // program_info_length = 0
        0x1B, // stream_type = H.264
        0xE1, 0x01, // elementary_PID = 0x0101
        0xF0, 0x00, // ES_info_length = 0
    ];
    let crc = mpeg_crc32(&section_without_crc);
    pkt[5..22].copy_from_slice(&section_without_crc);
    pkt[22..26].copy_from_slice(&crc.to_be_bytes());
    pkt
}

fn build_null_packet() -> [u8; TS_PACKET_LEN] {
    let mut pkt = [0xFFu8; TS_PACKET_LEN];
    pkt[0..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
    pkt
}

fn mpeg_crc32(data: &[u8]) -> u32 {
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
