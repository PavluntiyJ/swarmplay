mod common;

use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::diagnose::{DiagnoseContext, run_diagnostics};
use swarmplay::engine::process::ManagedChild;
use swarmplay::http::{HttpTimeouts, build_http_agent_with_roots};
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

fn locate_mpv_for_test(mpv_dir: &Path) -> PathBuf {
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
}

struct CleanDiagnoseEnv {
    root: PathBuf,
    exe_dir: PathBuf,
    paths: AppPaths,
    config: AppConfig,
    outpace_bin: PathBuf,
    mpv_bin: PathBuf,
}

fn prepare_clean_diagnose_env(name: &str) -> CleanDiagnoseEnv {
    let root = unique_temp_dir(name);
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
    let mpv_bin = locate_mpv_for_test(&mpv_dir);

    CleanDiagnoseEnv {
        root,
        exe_dir,
        paths,
        config,
        outpace_bin,
        mpv_bin,
    }
}

#[test]
fn diagnose_clean_environment_reports_ok_without_stream_ids() {
    let env = prepare_clean_diagnose_env("clean-env");

    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
            .expect("generate self-signed cert");
    let cert_der = CertificateDer::from(certified.cert.der().to_vec());
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    // The `ring` provider is deprecated since `rustls` 0.23.48; kept per ADR 0005.
    #[allow(deprecated)]
    let server_config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("tls versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .expect("server cert"),
    );
    let tls_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind https probe");
    tls_listener
        .set_nonblocking(true)
        .expect("non-blocking https listener");
    let https_port = tls_listener.local_addr().expect("https addr").port();
    let https_stop = Arc::new(AtomicBool::new(false));
    let https_stop_thread = Arc::clone(&https_stop);
    let https_thread = thread::spawn(move || {
        while !https_stop_thread.load(Ordering::Relaxed) {
            match tls_listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    if let Ok(mut conn) = rustls::ServerConnection::new(Arc::clone(&server_config))
                        && conn.complete_io(&mut stream).is_ok()
                    {
                        let mut tls = rustls::Stream::new(&mut conn, &mut stream);
                        let mut buf = [0u8; 1024];
                        let _ = tls.read(&mut buf);
                        let _ = tls.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        let _ = tls.flush();
                        conn.send_close_notify();
                        let _ = conn.complete_io(&mut stream);
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    let https_url = format!("https://127.0.0.1:{https_port}/mpv.7z");
    let https_agent =
        build_http_agent_with_roots(HttpTimeouts::total(Duration::from_secs(5)), [cert_der])
            .expect("build trusted https agent");

    let exe_path = Path::new(env!("CARGO_BIN_EXE_swarmplay"));
    let ctx = DiagnoseContext {
        exe_path,
        exe_dir: &env.exe_dir,
        paths: &env.paths,
        config: &env.config,
        outpace_bin_override: Some(&env.outpace_bin),
        mpv_bin_override: Some(&env.mpv_bin),
        https_probe_url_override: Some(&https_url),
        https_agent_override: Some(&https_agent),
        skip_https_probe: false,
        #[cfg(windows)]
        hkcu_subkey_override: Some(r"Software\SwarmplayTest\DiagnoseNonExistent"),
    };

    let report = run_diagnostics(&ctx);
    https_stop.store(true, Ordering::Relaxed);
    let _ = https_thread.join();
    let rendered = report.render();
    assert!(report.is_ok(), "expected OK diagnostics, got:\n{rendered}");
    assert!(rendered.contains("HTTPS check (") && rendered.contains("OK (HTTP 200"));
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

    let _ = fs::remove_dir_all(env.root);
}

#[test]
fn diagnose_offline_mode_skips_network_probe_and_reports_ok() {
    let env = prepare_clean_diagnose_env("offline");
    let exe_path = Path::new(env!("CARGO_BIN_EXE_swarmplay"));
    let ctx = DiagnoseContext {
        exe_path,
        exe_dir: &env.exe_dir,
        paths: &env.paths,
        config: &env.config,
        outpace_bin_override: Some(&env.outpace_bin),
        mpv_bin_override: Some(&env.mpv_bin),
        https_probe_url_override: None,
        https_agent_override: None,
        skip_https_probe: true,
        #[cfg(windows)]
        hkcu_subkey_override: Some(r"Software\SwarmplayTest\DiagnoseNonExistent"),
    };

    let report = run_diagnostics(&ctx);
    let rendered = report.render();
    assert!(
        report.is_ok(),
        "expected OK diagnostics in offline mode, got:\n{rendered}"
    );
    assert!(
        rendered.contains("HTTPS check: skipped (offline mode)"),
        "expected offline skip line, got:\n{rendered}"
    );

    let _ = fs::remove_dir_all(env.root);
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
        .env("SWARMPLAY_DIAGNOSE_SKIP_HTTPS", "1")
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

#[test]
fn collect_logs_exports_valid_zip_with_masked_logs_and_diagnose() {
    let root = unique_temp_dir("collect-logs");
    let data_dir = root.join("data");
    let config_dir = root.join("config");
    let logs_dir = data_dir.join("logs");
    let export_dir = root.join("export");
    fs::create_dir_all(&logs_dir).expect("mkdir logs");
    fs::create_dir_all(&config_dir).expect("mkdir config");

    let secret_id = "0123456789abcdef0123456789abcdef01234567";
    let secret_title = "Synthetic Channel HD";
    let secret_title_cyr = "Синтетический канал 🎥";
    fs::write(
        logs_dir.join("swarmplay.log"),
        format!(
            "[2026-11-26T00:00:00Z] [INFO] id={secret_id} \"title\":\"{secret_title}\" \"categories\":[\"sports\"]\n"
        ),
    )
    .expect("write swarmplay.log");
    fs::write(
        logs_dir.join("outpace.log"),
        format!("[2026-11-26T00:00:01Z] [stdout] stream={secret_id} title=\"{secret_title}\"\n"),
    )
    .expect("write outpace.log");
    fs::write(
        logs_dir.join("mpv.log"),
        format!(
            "[2026-11-26T00:00:02Z] [stdout] icy-title: {secret_title}\n\
             [2026-11-26T00:00:03Z] [stdout]  File tags:\n\
             [2026-11-26T00:00:03Z] [stdout]   Title: {secret_title_cyr}\n\
             [2026-11-26T00:00:03Z] [stdout] Playing: /home/someone/My Channel.acelive\n\
             [2026-11-26T00:00:04Z] [stdout] mpv v0.40 Copyright © 2000-2026 mpv/MPlayer/mplayer2 projects\n"
        ),
    )
    .expect("write mpv.log");

    let outpace_bin = locate_outpace_for_test();
    let vendor_mpv = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vendor")
        .join("mpv")
        .join("mpv.exe");
    let mpv_bin = if vendor_mpv.is_file() {
        vendor_mpv
    } else {
        let fake_mpv = root.join("mpv.exe");
        fs::write(&fake_mpv, b"fake").expect("write fake mpv");
        fake_mpv
    };

    let output = Command::new(env!("CARGO_BIN_EXE_swarmplay"))
        .arg("--collect-logs")
        .arg(&export_dir)
        .env("SWARMPLAY_NO_DIALOGS", "1")
        .env("SWARMPLAY_DIAGNOSE_SKIP_HTTPS", "1")
        .env("SWARMPLAY_DATA_DIR", &data_dir)
        .env("SWARMPLAY_CONFIG_DIR", &config_dir)
        .env("SWARMPLAY_OUTPACE_BIN", &outpace_bin)
        .env("SWARMPLAY_MPV_BIN", &mpv_bin)
        .output()
        .expect("run swarmplay --collect-logs");

    assert!(
        output.status.success(),
        "--collect-logs failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let zips: Vec<PathBuf> = fs::read_dir(&export_dir)
        .expect("read export dir")
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("zip"))
        .collect();
    assert_eq!(zips.len(), 1, "expected 1 zip archive, got {zips:?}");

    let zip_bytes = fs::read(&zips[0]).expect("read exported zip");
    assert!(
        zip_bytes.starts_with(b"PK\x03\x04"),
        "invalid ZIP signature"
    );

    // Parse stored local file headers to verify entry names and masked contents.
    let mut pos = 0usize;
    let mut found_entries = Vec::new();
    while pos + 30 <= zip_bytes.len() && &zip_bytes[pos..pos + 4] == b"PK\x03\x04" {
        let comp_method = u16::from_le_bytes([zip_bytes[pos + 8], zip_bytes[pos + 9]]);
        assert_eq!(comp_method, 0);
        let data_len = u32::from_le_bytes([
            zip_bytes[pos + 18],
            zip_bytes[pos + 19],
            zip_bytes[pos + 20],
            zip_bytes[pos + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([zip_bytes[pos + 26], zip_bytes[pos + 27]]) as usize;
        let extra_len = u16::from_le_bytes([zip_bytes[pos + 28], zip_bytes[pos + 29]]) as usize;
        let name_start = pos + 30;
        let data_start = name_start + name_len + extra_len;
        let name =
            String::from_utf8_lossy(&zip_bytes[name_start..name_start + name_len]).into_owned();
        let content =
            String::from_utf8_lossy(&zip_bytes[data_start..data_start + data_len]).into_owned();
        assert!(
            !content.contains(secret_id),
            "{name} in zip leaked raw stream ID:\n{content}"
        );
        assert!(
            !content.contains(secret_title),
            "{name} in zip leaked stream title:\n{content}"
        );
        assert!(
            !content.contains("Синтетический"),
            "{name} in zip leaked Cyrillic stream title:\n{content}"
        );
        assert!(
            !content.contains("My Channel"),
            "{name} in zip leaked a local file name:\n{content}"
        );
        assert!(
            !content.contains("sports"),
            "{name} in zip leaked stream category:\n{content}"
        );
        found_entries.push(name);
        pos = data_start + data_len;
    }

    for required in ["diagnose.txt", "swarmplay.log", "outpace.log", "mpv.log"] {
        assert!(
            found_entries.iter().any(|n| n == required),
            "missing {required} in zip entries {found_entries:?}"
        );
    }

    let _ = fs::remove_dir_all(root);
}
