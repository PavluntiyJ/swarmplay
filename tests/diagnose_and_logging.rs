mod common;

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::diagnose::{DiagnoseContext, run_diagnostics};
use swarmplay::engine::process::ManagedChild;
use swarmplay::logging::{Logger, pipe_stream_to_logger};

/// Dual-purpose helper test acting as an in-repo fake `outpace serve` `/healthz` binary
/// when `OUTPACE_BIND`, `OUTPACE_RTMP_BIND`, and `OUTPACE_DATA_DIR` are set.
#[test]
fn serve() {
    let (Ok(bind), Ok(_rtmp), Ok(_data)) = (
        env::var("OUTPACE_BIND"),
        env::var("OUTPACE_RTMP_BIND"),
        env::var("OUTPACE_DATA_DIR"),
    ) else {
        return;
    };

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

fn unique_temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    env::temp_dir().join(format!("swarmplay-diag-test-{name}-{nanos}"))
}

fn locate_outpace_for_test() -> PathBuf {
    if let Some(raw) = env::var_os("SWARMPLAY_OUTPACE_BIN").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            return p;
        }
    }
    let candidate = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vendor")
        .join(if cfg!(windows) {
            "outpace.exe"
        } else {
            "outpace"
        });
    if candidate.is_file() {
        candidate
    } else {
        env::current_exe().expect("resolve test executable as fake outpace")
    }
}

#[test]
fn diagnose_clean_environment_reports_ok_without_stream_ids() {
    let root = unique_temp_dir("clean-env");
    let exe_dir = root.join("app");
    let mpv_dir = exe_dir.join("mpv");
    let mpv_cfg_dir = exe_dir.join("mpv-config");
    fs::create_dir_all(&mpv_dir).expect("mkdir mpv");
    fs::create_dir_all(&mpv_cfg_dir).expect("mkdir mpv-config");

    let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
    paths.ensure_dirs().expect("ensure dirs");

    let config = AppConfig {
        preferred_port: 0,
        ..AppConfig::default()
    };

    let outpace_bin = locate_outpace_for_test();
    let mpv_bin = {
        let vendor_mpv = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor")
            .join("mpv")
            .join("mpv.exe");
        if vendor_mpv.is_file() {
            vendor_mpv
        } else if cfg!(windows) {
            panic!("vendor/mpv/mpv.exe is required for Windows --diagnose SHA-256 check");
        } else {
            let fake = mpv_dir.join("mpv");
            fs::write(&fake, b"fake").expect("write fake mpv");
            fake
        }
    };

    let exe_path = Path::new(env!("CARGO_BIN_EXE_swarmplay"));
    let ctx = DiagnoseContext {
        exe_path,
        exe_dir: &exe_dir,
        paths: &paths,
        config: &config,
        outpace_bin_override: Some(&outpace_bin),
        mpv_bin_override: Some(&mpv_bin),
        #[cfg(windows)]
        hkcu_subkey_override: Some(r"Software\SwarmplayTest\DiagnoseNonExistent"),
    };

    let report = run_diagnostics(&ctx);
    let rendered = report.render();
    assert!(report.is_ok(), "expected OK diagnostics, got:\n{rendered}");
    assert!(rendered.contains("Summary: OK"), "got:\n{rendered}");
    assert!(
        !rendered.contains("0123456789abcdef0123456789abcdef01234567"),
        "diagnose report leaked a 40-hex stream ID:\n{rendered}"
    );
    if cfg!(windows) {
        assert!(rendered.contains("mpv SHA-256: MATCH"));
        assert!(rendered.contains("Trial engine /healthz"));
        assert!(rendered.contains("PE deps (outpace.exe): OK"));
        assert!(rendered.contains("PE deps (mpv.exe): OK"));
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn diagnose_cli_reports_missing_mpv_as_issue() {
    let root = unique_temp_dir("missing-mpv");
    let data_dir = root.join("data");
    let config_dir = root.join("config");
    fs::create_dir_all(&data_dir).expect("mkdir data");
    fs::create_dir_all(&config_dir).expect("mkdir config");

    let outpace_bin = locate_outpace_for_test();
    let missing_mpv = root.join("does-not-exist").join("mpv.exe");

    let output = Command::new(env!("CARGO_BIN_EXE_swarmplay"))
        .arg("--diagnose")
        .env("SWARMPLAY_NO_DIALOGS", "1")
        .env("SWARMPLAY_DATA_DIR", &data_dir)
        .env("SWARMPLAY_CONFIG_DIR", &config_dir)
        .env("SWARMPLAY_OUTPACE_BIN", &outpace_bin)
        .env("SWARMPLAY_MPV_BIN", &missing_mpv)
        .output()
        .expect("run swarmplay --diagnose");

    assert!(
        !output.status.success(),
        "expected --diagnose to exit non-zero when mpv is missing"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("mpv binary: MISSING"),
        "expected MISSING mpv line, got:\n{stdout}"
    );
    assert!(
        stdout.contains("Summary: ISSUES FOUND"),
        "expected ISSUES FOUND summary, got:\n{stdout}"
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn child_process_log_piping_masks_ids_in_outpace_and_mpv_logs() {
    let root = unique_temp_dir("child-logs");
    let logs_dir = root.join("logs");
    fs::create_dir_all(&logs_dir).expect("mkdir logs");

    let secret_id = "0123456789abcdef0123456789abcdef01234567";
    let engine_log = logs_dir.join("outpace.log");
    let mpv_log = logs_dir.join("mpv.log");

    let engine_logger = Arc::new(
        Logger::with_limits(engine_log.clone(), 1024 * 1024, 3).expect("create outpace.log"),
    );
    let mpv_logger =
        Arc::new(Logger::with_limits(mpv_log.clone(), 1024 * 1024, 3).expect("create mpv.log"));

    let spawn_echo = |msg_out: &str, msg_err: &str| -> Command {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("cmd.exe");
            cmd.arg("/C")
                .arg(format!("echo {msg_out} & echo {msg_err} 1>&2"));
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(format!(
                "printf '%s\\n' '{msg_out}'; printf '%s\\n' '{msg_err}' >&2"
            ));
            cmd
        }
    };

    let mut outpace_cmd = spawn_echo(
        &format!("engine stdout id={secret_id}"),
        &format!("engine stderr url=https%3A%2F%2Fexample.com%2F{secret_id}"),
    );
    let mut managed_engine =
        ManagedChild::spawn_logged(&mut outpace_cmd, engine_logger).expect("spawn logged engine");
    assert!(managed_engine.wait().expect("wait engine").success());

    let mut mpv_cmd = spawn_echo(
        &format!("mpv stdout http://127.0.0.1:16878/streams/ace/{secret_id}"),
        &format!("mpv stderr acestream://{secret_id}"),
    );
    mpv_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut mpv_child = mpv_cmd.spawn().expect("spawn logged mpv");
    let t1 = pipe_stream_to_logger(
        mpv_child.stdout.take().expect("mpv stdout"),
        Arc::clone(&mpv_logger),
        "stdout",
    );
    let t2 = pipe_stream_to_logger(
        mpv_child.stderr.take().expect("mpv stderr"),
        mpv_logger,
        "stderr",
    );
    assert!(mpv_child.wait().expect("wait mpv").success());
    t1.join().expect("t1 join");
    t2.join().expect("t2 join");

    let engine_text = fs::read_to_string(&engine_log).expect("read outpace.log");
    let mpv_text = fs::read_to_string(&mpv_log).expect("read mpv.log");

    for (name, content) in [("outpace.log", &engine_text), ("mpv.log", &mpv_text)] {
        assert!(
            !content.contains(secret_id),
            "{name} leaked raw 40-hex ID:\n{content}"
        );
        assert!(
            content.contains("0123...4567"),
            "{name} missing masked ID:\n{content}"
        );
    }
    assert!(engine_text.contains("url=<redacted>"));
    assert!(!engine_text.contains("example.com"));

    let _ = fs::remove_dir_all(root);
}
