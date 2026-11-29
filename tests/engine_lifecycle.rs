mod common;

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use common::fake_engine::{FakeEngine, FakeEngineConfig, FakeStatusScenario};
use common::unique_temp_dir;
use serde_json::Value;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::engine::{
    EngineError, EngineHandle, EngineState, ManagedChild, SessionGuard, SupervisorOptions,
    build_outpace_command, ensure_engine_running, probe_healthz, read_engine_state,
    run_supervisor_with_options, select_loopback_port, wait_for_healthz, write_engine_state_atomic,
};
use swarmplay::logging::Logger;

const SAMPLE_ID: &str = "0123456789abcdef0123456789abcdef01234567";

/// Dual-purpose helper test:
/// - Under normal `cargo test`, `OUTPACE_BIND`/`OUTPACE_RTMP_BIND`/`OUTPACE_DATA_DIR` are unset,
///   so this exits immediately.
/// - When spawned by `build_outpace_command` with argument `"serve"`, `libtest` runs only this
///   function, acting as an in-repo fake `outpace serve` HTTP `/healthz` process.
///
/// `"serve"` is a substring filter: any other test whose name contains it also runs inside the
/// fake engine process and starts its own engine there, recursively. Never name another test in
/// a file with a fake `serve` entry point `*serve*` (`fake_engine_entry_points_are_unique`
/// checks all test files).
#[test]
fn serve() {
    let (Ok(bind), Ok(_rtmp), Ok(_data)) = (
        env::var("OUTPACE_BIND"),
        env::var("OUTPACE_RTMP_BIND"),
        env::var("OUTPACE_DATA_DIR"),
    ) else {
        return;
    };

    match env::var("SWARMPLAY_FAKE_OUTPACE_MODE").ok().as_deref() {
        Some("hang") => loop {
            thread::sleep(Duration::from_secs(1));
        },
        Some("exit") => std::process::exit(42),
        _ => {}
    }

    let addr: SocketAddr = bind.parse().expect("valid OUTPACE_BIND socket addr");
    let listener = TcpListener::bind(addr).expect("bind fake outpace serve listener");

    for stream_res in listener.incoming() {
        let Ok(mut stream) = stream_res else {
            continue;
        };
        let mut buf = [0u8; 512];
        let _ = stream.read(&mut buf);
        let req = String::from_utf8_lossy(&buf);
        let target = req
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");
        if target == "/healthz" {
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
        } else {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
        let _ = stream.flush();
    }
}

#[test]
fn ensure_engine_reuses_healthy_running_engine() {
    let root = unique_temp_dir("reuse");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let logger = Logger::new(&paths.logs_dir).expect("create logger");
    let config = AppConfig::default();

    let fake = FakeEngine::start_default();
    write_engine_state_atomic(
        &paths.engine_state_file,
        &EngineState {
            pid: 4242,
            port: fake.port(),
            started_at_unix: 1_700_000_000,
            version: "0.1.0".to_owned(),
            engine: swarmplay::engine::state::ENGINE_KIND_OUTPACE.to_owned(),
        },
    )
    .expect("write engine.json");

    let handle = ensure_engine_running(&paths, &config, &logger).expect("reuse healthy engine");
    assert_eq!(
        handle,
        EngineHandle {
            port: fake.port(),
            reused: true,
        }
    );
    assert!(
        fake.recorded_paths().iter().any(|p| p == "/healthz"),
        "reuse must probe /healthz"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn supervisor_lifecycle_with_concurrent_sessions_and_grace_period() {
    let root = unique_temp_dir("supervisor-sessions");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let logger = Logger::new(&paths.logs_dir).expect("create logger");

    let config = AppConfig {
        grace_period_secs: 1,
        ..AppConfig::default()
    };
    let port = select_loopback_port(0).expect("select free loopback port");
    let current_exe = env::current_exe().expect("current test binary");

    // Window 1 opens before supervisor enters the idle grace window.
    let session1 = SessionGuard::acquire(&paths.sessions_dir).expect("acquire session 1");

    let sup_paths = paths.clone();
    let sup_config = config.clone();
    let sup_handle = thread::spawn(move || {
        let sup_logger = Logger::new(&sup_paths.logs_dir).expect("supervisor logger");
        run_supervisor_with_options(
            port,
            &sup_paths,
            &sup_config,
            &sup_logger,
            SupervisorOptions {
                outpace_bin: Some(current_exe),
                startup_timeout: Duration::from_secs(10),
                poll_interval: Duration::from_millis(100),
                ..SupervisorOptions::default()
            },
        )
    });

    assert!(
        wait_for_healthz(port, Duration::from_secs(10)),
        "supervised fake outpace must become healthy"
    );

    let state_deadline = Instant::now() + Duration::from_secs(2);
    let state = loop {
        if let Some(state) = read_engine_state(&paths.engine_state_file).expect("read engine.json")
        {
            break state;
        }
        assert!(
            Instant::now() < state_deadline,
            "engine.json must exist while running"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(state.port, port);

    // Window 2 opens while Window 1 is active; Window 1 then closes.
    let session2 = SessionGuard::acquire(&paths.sessions_dir).expect("acquire session 2");
    drop(session1);

    // Wait longer than the 1s grace period; engine must remain alive for Window 2.
    thread::sleep(Duration::from_millis(1500));
    assert!(
        probe_healthz(port, Duration::from_millis(300)),
        "engine must remain alive while session 2 is open"
    );
    assert!(
        paths.engine_state_file.exists(),
        "engine.json must remain present while session 2 is open"
    );

    // Window 2 closes; after the 1s grace period expires, supervisor must stop cleanly.
    drop(session2);
    let result = sup_handle.join().expect("supervisor thread join");
    assert!(result.is_ok(), "supervisor exited with error: {result:?}");

    assert!(
        !probe_healthz(port, Duration::from_millis(250)),
        "engine must stop after grace period expires"
    );
    assert!(
        !paths.engine_state_file.exists(),
        "engine.json must be removed on clean shutdown"
    );
    let _ = logger;
    let _ = fs::remove_dir_all(root);
}

#[test]
fn fake_engine_error_paths_and_compat_handshake() {
    // 1. Unhealthy /healthz times out cleanly.
    let fake = FakeEngine::start(FakeEngineConfig {
        healthz_healthy: false,
        healthz_delay: Duration::ZERO,
        status_scenario: FakeStatusScenario::FailedNoPeers,
    });
    assert!(!wait_for_healthz(fake.port(), Duration::from_millis(350)));

    // 2. Native /status reports `failed` with `no_peers`.
    let status_url = format!("{}/streams/ace/{SAMPLE_ID}/status", fake.base_url());
    let status_json: Value = serde_json::from_reader(
        ureq::get(&status_url)
            .call()
            .expect("status response")
            .into_body()
            .into_reader(),
    )
    .expect("parse status JSON");
    assert_eq!(status_json["phase"], "failed");
    assert_eq!(status_json["error"]["code"], "no_peers");

    // 3. BufferingThenPlaying transitions from connecting -> playing.
    fake.set_status_scenario(FakeStatusScenario::BufferingThenPlaying {
        buffering_polls: 2,
        peers: 6,
    });
    for expected_phase in ["connecting", "connecting", "playing"] {
        let json: Value = serde_json::from_reader(
            ureq::get(&status_url)
                .call()
                .expect("poll status")
                .into_body()
                .into_reader(),
        )
        .expect("parse poll status");
        assert_eq!(json["phase"], expected_phase);
    }

    // 4. Compat `format=json` lease + `/ace/stat/...` + direct MPEG-TS payload.
    let compat_url = format!(
        "{}/ace/getstream?url=https%3A%2F%2Fexample.com%2Flive.acelive&format=json",
        fake.base_url()
    );
    let lease: Value = serde_json::from_reader(
        ureq::get(&compat_url)
            .call()
            .expect("compat lease")
            .into_body()
            .into_reader(),
    )
    .expect("parse compat lease");
    assert!(lease["error"].is_null());
    let playback_url = lease["response"]["playback_url"]
        .as_str()
        .expect("playback_url");
    let stat_url = lease["response"]["stat_url"].as_str().expect("stat_url");

    let stat_json: Value = serde_json::from_reader(
        ureq::get(stat_url)
            .call()
            .expect("compat stat")
            .into_body()
            .into_reader(),
    )
    .expect("parse compat stat");
    assert_eq!(stat_json["response"]["status"], "dl");
    assert_eq!(stat_json["response"]["peers"], 4);

    let mut ts_bytes = Vec::new();
    ureq::get(playback_url)
        .call()
        .expect("playback stream")
        .into_body()
        .into_reader()
        .read_to_end(&mut ts_bytes)
        .expect("read MPEG-TS bytes");
    assert!(!ts_bytes.is_empty());
    assert_eq!(ts_bytes.len() % 188, 0, "MPEG-TS must be 188-byte aligned");
    assert_eq!(ts_bytes[0], 0x47, "first TS packet must start with 0x47");
}

#[test]
fn managed_child_prevents_orphan_process_on_drop() {
    let root = unique_temp_dir("orphan-guard");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let config = AppConfig::default();

    let port = select_loopback_port(0).expect("select free loopback port");
    let current_exe = env::current_exe().expect("current test binary");

    let mut cmd: Command = build_outpace_command(&current_exe, port, &paths, &config);
    let child = ManagedChild::spawn(&mut cmd).expect("spawn managed child");
    assert!(
        wait_for_healthz(port, Duration::from_secs(5)),
        "managed child test server must become reachable"
    );

    // Drop ManagedChild directly without stop_gracefully() to exercise Job Object / PDEATHSIG + Drop cleanup.
    drop(child);

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut rebound = false;
    while Instant::now() < deadline {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            drop(listener);
            rebound = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        rebound,
        "child process port {port} must be released immediately after ManagedChild drop"
    );
    assert!(!probe_healthz(port, Duration::from_millis(150)));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn supervisor_reports_io_error_when_binary_is_missing() {
    let root = unique_temp_dir("missing-binary");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let logger = Logger::new(&paths.logs_dir).expect("create logger");

    let port = select_loopback_port(0).expect("select port");
    let config = AppConfig {
        grace_period_secs: 1,
        ..AppConfig::default()
    };

    // Missing binary path fails cleanly before spawning.
    let err = run_supervisor_with_options(
        port,
        &paths,
        &config,
        &logger,
        SupervisorOptions {
            outpace_bin: Some(root.join("nonexistent-outpace")),
            startup_timeout: Duration::from_secs(1),
            poll_interval: Duration::from_millis(50),
            ..SupervisorOptions::default()
        },
    )
    .expect_err("missing binary must error");
    assert!(matches!(err, EngineError::Io { .. }));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn supervisor_reports_startup_timeout_when_binary_never_answers_healthz() {
    let root = unique_temp_dir("startup-timeout");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let logger = Logger::new(&paths.logs_dir).expect("create logger");

    let port = select_loopback_port(0).expect("select port");
    let config = AppConfig {
        grace_period_secs: 1,
        ..AppConfig::default()
    };
    let current_exe = env::current_exe().expect("current test binary");

    let err = run_supervisor_with_options(
        port,
        &paths,
        &config,
        &logger,
        SupervisorOptions {
            outpace_bin: Some(current_exe),
            startup_timeout: Duration::from_millis(600),
            poll_interval: Duration::from_millis(50),
            extra_env: vec![("SWARMPLAY_FAKE_OUTPACE_MODE".into(), "hang".into())],
        },
    )
    .expect_err("hanging binary must time out");
    assert!(
        matches!(err, EngineError::StartupTimeout { port: p, .. } if p == port),
        "expected StartupTimeout for port {port}, got {err:?}"
    );
    assert!(
        !paths.engine_state_file.exists(),
        "engine.json must not remain after startup timeout"
    );
    assert!(
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok(),
        "port {port} must be free after supervisor stops hanging child"
    );

    // Windows cannot delete the open log file: close it first.
    drop(logger);
    let _ = fs::remove_dir_all(root);
}

/// Every test binary that doubles as a fake engine is started with the libtest filter `serve`,
/// which matches by substring. Another test with `serve` in its name would then also run inside
/// the fake engine, start a nested engine, and leave its temp directory behind when killed.
#[test]
fn fake_engine_entry_points_are_unique() {
    let tests_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut offenders = Vec::new();
    for entry in fs::read_dir(&tests_dir).expect("read tests dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read test source");
        if !source.contains("fn serve()") {
            continue;
        }
        for (idx, line) in source.lines().enumerate() {
            let Some(rest) = line.trim_start().strip_prefix("fn ") else {
                continue;
            };
            let name: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name != "serve" && name.contains("serve") {
                offenders.push(format!("{}:{}: {name}", path.display(), idx + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "functions named *serve* in a test file with a fake `serve` engine:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn supervisor_reports_premature_exit_when_binary_exits_early() {
    let root = unique_temp_dir("premature-exit");
    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("create test dirs");
    let logger = Logger::new(&paths.logs_dir).expect("create logger");

    let port = select_loopback_port(0).expect("select port");
    let config = AppConfig {
        grace_period_secs: 1,
        ..AppConfig::default()
    };
    let current_exe = env::current_exe().expect("current test binary");

    let err = run_supervisor_with_options(
        port,
        &paths,
        &config,
        &logger,
        SupervisorOptions {
            outpace_bin: Some(current_exe),
            startup_timeout: Duration::from_secs(5),
            poll_interval: Duration::from_millis(50),
            extra_env: vec![("SWARMPLAY_FAKE_OUTPACE_MODE".into(), "exit".into())],
        },
    )
    .expect_err("early-exiting binary must error");
    assert!(
        matches!(err, EngineError::PrematureExit { status: Some(42) }),
        "expected PrematureExit(Some(42)), got {err:?}"
    );
    assert!(
        !paths.engine_state_file.exists(),
        "engine.json must not remain after premature exit"
    );

    let _ = fs::remove_dir_all(root);
}
