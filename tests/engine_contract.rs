//! Engine contract tests (ADR 0006): what the launcher relies on from the P2P engine, checked
//! through the same `swarmplay::engine::EngineApi` the launcher uses.
//!
//! Run against any engine binary (pinned Outpace, a compatible fork, a self-built binary):
//!
//! ```text
//! SWARMPLAY_ENGINE_BIN=/path/to/engine cargo test --test engine_contract
//! ```
//!
//! `SWARMPLAY_OUTPACE_BIN` is accepted as a fallback (CI). Without either the test is skipped
//! with a message. Checks tagged `[core]` are required by the launcher; checks tagged
//! `[observability]` document Outpace behavior the overlay and diagnostics benefit from, and can
//! be skipped for a different engine with `SWARMPLAY_ENGINE_CONTRACT_CORE_ONLY=1`.

mod common;

use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::unique_temp_dir;
use serde_json::Value;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::engine::{EngineApi, ManagedChild, OutpaceApi, select_loopback_port};
use swarmplay::input::StreamSelector;

const PLACEHOLDER_ID: &str = "0123456789abcdef0123456789abcdef01234567";

fn engine_bin() -> Option<PathBuf> {
    ["SWARMPLAY_ENGINE_BIN", "SWARMPLAY_OUTPACE_BIN"]
        .iter()
        .find_map(|key| env::var_os(key).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

fn wait_healthy(api: &impl EngineApi, timeout: Duration) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    let mut last = String::from("not probed");
    while Instant::now() < deadline {
        match api.probe_health(Duration::from_millis(500)) {
            Ok(detail) => return Ok(detail),
            Err(err) => last = err,
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err(last)
}

fn http_status(agent: &ureq::Agent, url: &str) -> u16 {
    match agent.get(url).call() {
        Ok(resp) => resp.status().as_u16(),
        Err(err) => panic!("transport error for {url}: {err}"),
    }
}

#[test]
fn engine_satisfies_launcher_contract() {
    let Some(bin) = engine_bin() else {
        eprintln!(
            "skipping engine_contract: set SWARMPLAY_ENGINE_BIN (or SWARMPLAY_OUTPACE_BIN) to an engine binary"
        );
        return;
    };
    assert!(
        bin.is_file(),
        "engine binary does not exist: {}",
        bin.display()
    );
    let core_only = env::var("SWARMPLAY_ENGINE_CONTRACT_CORE_ONLY").as_deref() == Ok("1");

    let root = unique_temp_dir("engine-contract");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create contract test dirs");
    let config = AppConfig::default();
    let port = select_loopback_port(config.preferred_port).expect("select loopback port");
    let api = OutpaceApi::new(port);

    // [core] Launch with Swarmplay's environment (loopback bind, outbound-only seeding) and
    // become ready on the health URL.
    let mut cmd = api.launch_command(&bin, &paths, &config);
    let mut child = ManagedChild::spawn(&mut cmd).expect("spawn engine");
    let health = wait_healthy(&api, Duration::from_secs(15));
    assert!(
        health.is_ok(),
        "[core] engine not healthy within 15s: {health:?}"
    );
    assert!(
        api.health_url().starts_with("http://127.0.0.1:"),
        "[core] engine must be addressed on loopback only"
    );

    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .new_agent();
    let base = api.base_url();

    // [core] Status of an inactive stream is a 404 and never starts a session (the overlay
    // polls it in a loop).
    let native = api.routes(&StreamSelector::ContentId(PLACEHOLDER_ID.into()));
    let status_path = native
        .status_path
        .clone()
        .expect("[core] native selectors must have a status path");
    assert_eq!(
        http_status(&agent, &format!("{base}{status_path}")),
        404,
        "[core] inactive status must be 404"
    );

    // [core] Closing an inactive session is accepted (404 counts as already closed).
    let playback_url = format!("{base}{}", native.playback_path);
    assert!(
        api.close_session(&playback_url).is_ok(),
        "[core] closing an inactive session must not fail"
    );

    // [core] The compat API used for forwarded link forms (url=, magnet=, other parameters)
    // is enabled.
    let forward = api.routes(&StreamSelector::Forward(format!(
        "id={PLACEHOLDER_ID}&index=1"
    )));
    assert!(
        forward.lease_path.is_some(),
        "[core] forwarded selectors need a lease route"
    );
    let version_resp = agent
        .get(&format!("{base}/server/api?method=get_version"))
        .call()
        .expect("[core] compat API must answer get_version");
    let version_json: Value =
        serde_json::from_reader(version_resp.into_body().into_reader()).expect("compat JSON");
    assert!(
        !version_json["result"].is_null(),
        "[core] compat get_version must return `result`: {version_json}"
    );

    if !core_only {
        // [observability] The session list stays empty after status probes.
        let streams: Value = serde_json::from_reader(
            agent
                .get(&format!("{base}/streams"))
                .call()
                .expect("GET /streams")
                .into_body()
                .into_reader(),
        )
        .expect("parse /streams JSON");
        assert_eq!(
            streams["streams"].as_array().map(Vec::len),
            Some(0),
            "[observability] status probes must not create sessions: {streams}"
        );

        // [observability] Malformed selectors are rejected with 400.
        assert_eq!(
            http_status(&agent, &format!("{base}/streams/ace/cid:invalid/status")),
            400,
            "[observability] malformed selector must be 400"
        );
    }

    // [core] Stops cleanly and releases the port.
    child.stop_gracefully();
    assert!(
        child.try_wait().expect("poll engine after stop").is_some(),
        "[core] engine must exit after stop"
    );
    assert!(
        api.probe_health(Duration::from_millis(250)).is_err(),
        "[core] port must be closed after stop"
    );

    let _ = fs::remove_dir_all(root);
}
