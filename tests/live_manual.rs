mod common;

use std::env;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::unique_temp_dir;
use serde_json::Value;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::engine::{
    ManagedChild, build_outpace_command, resolve_outpace_binary, select_loopback_port,
    wait_for_healthz,
};

#[test]
#[ignore = "manual live-swarm benchmark requiring SWARMPLAY_LIVE_CONTENT_ID"]
fn live_stream_ttfp_and_stability_benchmark() {
    let raw_id = env::var("SWARMPLAY_LIVE_CONTENT_ID")
        .expect("SWARMPLAY_LIVE_CONTENT_ID must be set to run live benchmark");
    let content_id = raw_id.trim().to_owned();
    assert!(!content_id.is_empty(), "SWARMPLAY_LIVE_CONTENT_ID is empty");

    let outpace_bin = match env::var_os("SWARMPLAY_OUTPACE_BIN") {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => resolve_outpace_binary().expect("resolve outpace binary"),
    };

    let prebuffer_ms = env::var("SWARMPLAY_PREBUFFER_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok());
    let benchmark_secs = env::var("SWARMPLAY_BENCHMARK_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(60);

    let root = unique_temp_dir("live-manual");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create live benchmark dirs");

    let config = AppConfig {
        prebuffer_ms,
        ..AppConfig::default()
    };
    let port = select_loopback_port(config.preferred_port).expect("select loopback port");

    let mut cmd = build_outpace_command(&outpace_bin, port, &paths, &config);
    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn outpace serve");
    assert!(
        wait_for_healthz(port, Duration::from_secs(15)),
        "outpace /healthz timed out"
    );

    let playback_url = format!("http://127.0.0.1:{port}/streams/ace/{content_id}");
    let status_url = format!("http://127.0.0.1:{port}/streams/ace/{content_id}/status");

    let stop_poller = Arc::new(AtomicBool::new(false));
    let poller_flag = Arc::clone(&stop_poller);
    let poller = thread::spawn(move || {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(2)))
            .build()
            .new_agent();
        let mut max_reconnects = 0u64;
        let mut low_buffer_polls = 0u64;
        let mut last_peers = 0u64;

        while !poller_flag.load(Ordering::Acquire) {
            if let Ok(resp) = agent.get(&status_url).call()
                && let Ok(json) =
                    serde_json::from_reader::<_, Value>(resp.into_body().into_reader())
            {
                if let Some(reconnects) = json["recovery"]["upstream_reconnects"].as_u64() {
                    max_reconnects = max_reconnects.max(reconnects);
                }
                if let Some(peers) = json["peers"].as_u64() {
                    last_peers = peers;
                }
                if let Some(buf_ms) = json["buffer_ms"].as_u64()
                    && buf_ms == 0
                {
                    low_buffer_polls += 1;
                }
            }
            thread::sleep(Duration::from_secs(1));
        }

        (max_reconnects, low_buffer_polls, last_peers)
    });

    let start = Instant::now();
    let stream_agent = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(45)))
        .build()
        .new_agent();
    let response = stream_agent
        .get(&playback_url)
        .call()
        .expect("connect to live playback stream");
    assert_eq!(response.status(), 200);

    let mut reader = response.into_body().into_reader();
    let mut ts_buf = [0u8; 188];
    reader
        .read_exact(&mut ts_buf)
        .expect("read first 188-byte MPEG-TS packet");
    let ttfp = start.elapsed();
    assert_eq!(ts_buf[0], 0x47, "first TS packet must start with 0x47");

    let mut total_bytes = ts_buf.len() as u64;
    let mut chunk = [0u8; 16 * 1024];
    let bench_deadline = Instant::now() + Duration::from_secs(benchmark_secs);
    while Instant::now() < bench_deadline {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => total_bytes += n as u64,
            Err(err) => {
                eprintln!("stream read ended early: {err}");
                break;
            }
        }
    }

    stop_poller.store(true, Ordering::Release);
    let (max_reconnects, low_buffer_polls, last_peers) = poller.join().expect("join status poller");

    println!(
        "live benchmark summary: prebuffer_ms={prebuffer_ms:?}, ttfp_ms={}, duration_s={benchmark_secs}, bytes_read={total_bytes}, last_peers={last_peers}, max_upstream_reconnects={max_reconnects}, zero_buffer_polls={low_buffer_polls}",
        ttfp.as_millis()
    );

    child.stop_gracefully();
    let _ = fs::remove_dir_all(root);
}
