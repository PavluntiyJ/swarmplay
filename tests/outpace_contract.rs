mod common;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use common::unique_temp_dir;
use serde_json::Value;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::engine::{
    ManagedChild, build_outpace_command, probe_healthz, select_loopback_port, wait_for_healthz,
};

const PLACEHOLDER_ID: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn outpace_binary_http_and_compat_contract() {
    let Some(bin_raw) = env::var_os("SWARMPLAY_OUTPACE_BIN") else {
        eprintln!("skipping outpace_contract: SWARMPLAY_OUTPACE_BIN is not set");
        return;
    };
    if bin_raw.is_empty() {
        eprintln!("skipping outpace_contract: SWARMPLAY_OUTPACE_BIN is empty");
        return;
    }

    let bin = PathBuf::from(bin_raw);
    assert!(
        bin.is_file(),
        "SWARMPLAY_OUTPACE_BIN does not exist: {}",
        bin.display()
    );

    let root = unique_temp_dir("outpace-contract");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create contract test dirs");

    let config = AppConfig::default();
    let port = select_loopback_port(config.preferred_port).expect("select loopback port");
    let mut cmd = build_outpace_command(&bin, port, &paths, &config);
    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn real outpace serve");

    assert!(
        wait_for_healthz(port, Duration::from_secs(15)),
        "real outpace serve failed /healthz within 15s on port {port}"
    );
    assert!(probe_healthz(port, Duration::from_secs(1)));

    let base = format!("http://127.0.0.1:{port}");
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();

    // 1. GET /healthz -> 200 ok
    let health_resp = agent
        .get(&format!("{base}/healthz"))
        .call()
        .expect("GET /healthz");
    assert_eq!(health_resp.status(), 200);
    assert_eq!(
        health_resp.into_string().expect("healthz body").trim(),
        "ok"
    );

    // 2. GET /streams -> 200 JSON with "streams"
    let streams_resp = agent
        .get(&format!("{base}/streams"))
        .call()
        .expect("GET /streams");
    assert_eq!(streams_resp.status(), 200);
    let streams_json: Value =
        serde_json::from_reader(streams_resp.into_reader()).expect("parse /streams JSON");
    assert!(
        streams_json["streams"].is_array(),
        "/streams must include a `streams` array: {streams_json}"
    );

    // 3. GET /streams/ace/<placeholder>/status -> 404 (must not start a stream)
    let status_err = agent
        .get(&format!("{base}/streams/ace/{PLACEHOLDER_ID}/status"))
        .call()
        .expect_err("inactive /status must return non-2xx");
    match status_err {
        ureq::Error::Status(code, _) => assert_eq!(code, 404),
        other => panic!("unexpected /status error: {other}"),
    }

    // Confirm /streams is still empty (status probe did not start a session).
    let streams_after: Value = serde_json::from_reader(
        agent
            .get(&format!("{base}/streams"))
            .call()
            .expect("GET /streams after /status")
            .into_reader(),
    )
    .expect("parse /streams JSON");
    assert_eq!(streams_after["streams"].as_array().map(Vec::len), Some(0));

    // 4. GET /streams/ace/cid:invalid/status -> 400
    let invalid_err = agent
        .get(&format!("{base}/streams/ace/cid:invalid/status"))
        .call()
        .expect_err("malformed id /status must return 400");
    match invalid_err {
        ureq::Error::Status(code, _) => assert_eq!(code, 400),
        other => panic!("unexpected invalid /status error: {other}"),
    }

    // 5. GET /server/api?method=get_version -> 200 JSON with "result" (proves OUTPACE_ACE_COMPAT=1)
    let compat_resp = agent
        .get(&format!("{base}/server/api?method=get_version"))
        .call()
        .expect("GET /server/api?method=get_version");
    assert_eq!(compat_resp.status(), 200);
    let compat_json: Value =
        serde_json::from_reader(compat_resp.into_reader()).expect("parse compat version JSON");
    assert!(
        !compat_json["result"].is_null(),
        "compat get_version must return `result`: {compat_json}"
    );

    // 6. Stop cleanly and verify port closes.
    child.stop_gracefully();
    let exit_status = child.try_wait().expect("poll child after stop");
    assert!(exit_status.is_some(), "outpace child must exit after stop");
    assert!(!probe_healthz(port, Duration::from_millis(250)));

    let _ = fs::remove_dir_all(root);
}
