//! End-to-end single-window / multi-window tests: real `swarmplay` launcher binary, real `mpv`
//! (null video/audio outputs), and this test executable acting as a fake `outpace serve`.

mod common;

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::unique_temp_dir;

const ID: &str = "0123456789abcdef0123456789abcdef01234567";

/// Fake `outpace serve` entry point (same pattern as `tests/engine_lifecycle.rs`).
///
/// `build_outpace_command` runs `<bin> serve`, so libtest runs only tests whose name contains
/// `serve`; no other test in this file may contain that substring. Every request is appended
/// as `METHOD /path` to `$OUTPACE_DATA_DIR/requests.log`.
#[test]
fn serve() {
    let (Ok(bind), Ok(_rtmp), Ok(data)) = (
        env::var("OUTPACE_BIND"),
        env::var("OUTPACE_RTMP_BIND"),
        env::var("OUTPACE_DATA_DIR"),
    ) else {
        return;
    };
    let addr: SocketAddr = bind.parse().expect("valid OUTPACE_BIND");
    let listener = TcpListener::bind(addr).expect("bind fake outpace");
    let log_path = PathBuf::from(data).join("requests.log");

    for conn in listener.incoming() {
        let Ok(mut stream) = conn else { continue };
        let log_path = log_path.clone();
        thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let mut parts = req.lines().next().unwrap_or("").split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            let target = parts.next().unwrap_or("/").to_owned();
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
            {
                let _ = writeln!(f, "{method} {target}");
            }

            let response: Vec<u8> = if target == "/healthz" {
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
            } else if method == "DELETE" {
                b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec()
            } else if target.ends_with("/status") {
                let body =
                    r#"{"network":"ace","phase":"connecting","error":null,"clients":1,"peers":2}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes()
            } else if target.starts_with("/streams/ace/") {
                // Unplayable null packets: mpv stays open (keep-open/idle) and the Lua overlay
                // keeps retrying, which is all these tests need.
                let mut ts = Vec::new();
                for _ in 0..64 {
                    let mut pkt = [0xFFu8; 188];
                    pkt[..4].copy_from_slice(&[0x47, 0x1F, 0xFF, 0x10]);
                    ts.extend_from_slice(&pkt);
                }
                let mut out = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    ts.len()
                )
                .into_bytes();
                out.extend_from_slice(&ts);
                out
            } else {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            };
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        });
    }
}

fn find_mpv() -> Option<PathBuf> {
    let found = env::var_os("SWARMPLAY_MPV_BIN")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            let exe = if cfg!(windows) { "mpv.exe" } else { "mpv" };
            let vendored = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("vendor")
                .join("mpv")
                .join(exe);
            vendored.is_file().then_some(vendored)
        });
    if found.is_none() {
        eprintln!(
            "SKIPPING single_window test: no mpv (set SWARMPLAY_MPV_BIN or stage vendor/mpv)"
        );
    }
    found
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir");
    for entry in fs::read_dir(src).expect("read_dir") {
        let entry = entry.expect("entry");
        let target = dst.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

struct Harness {
    root: PathBuf,
    mpv_bin: PathBuf,
    launchers: Vec<Child>,
}

impl Harness {
    fn new(name: &str, multi_window: bool, mpv_bin: PathBuf) -> Self {
        let root = unique_temp_dir(name);
        let config_dir = root.join("config");
        fs::create_dir_all(&config_dir).expect("mkdir config");
        fs::write(
            config_dir.join("config.toml"),
            // preferred_port = 0 -> OS-assigned ephemeral port, so parallel tests never probe
            // (and accidentally reuse) each other's engine on the shared 16878.. range.
            format!(
                "multi_window = {multi_window}\ncheck_for_updates = false\npreferred_port = 0\n"
            ),
        )
        .expect("write config.toml");

        // Prefer the staged config (includes uosc); fall back to repo assets.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let vendored = manifest.join("vendor").join("mpv-config");
        let src_cfg = if vendored.join("mpv.conf").is_file() {
            vendored
        } else {
            manifest.join("assets").join("mpv-config")
        };
        let mpv_cfg = root.join("mpv-config");
        copy_dir(&src_cfg, &mpv_cfg);
        // Repo scripts/configs win over a possibly stale staged copy.
        copy_dir(&manifest.join("assets").join("mpv-config"), &mpv_cfg);
        let mut conf = fs::read_to_string(mpv_cfg.join("mpv.conf")).expect("read mpv.conf");
        conf.push_str("\n# test overrides\nvo=null\nao=null\nforce-window=no\n");
        fs::write(mpv_cfg.join("mpv.conf"), conf).expect("write mpv.conf");

        Self {
            root,
            mpv_bin,
            launchers: Vec::new(),
        }
    }

    fn requests_log(&self) -> PathBuf {
        self.root.join("data").join("outpace").join("requests.log")
    }

    fn requests(&self) -> Vec<String> {
        fs::read_to_string(self.requests_log())
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn has_request(&self, line: &str) -> bool {
        self.requests().iter().any(|l| l == line)
    }

    fn wait_for_request(&self, line: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.has_request(line) {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        false
    }

    fn launch(&mut self, link: &str) -> usize {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarmplay"));
        cmd.arg(link)
            .env("SWARMPLAY_NO_DIALOGS", "1")
            .env("SWARMPLAY_DATA_DIR", self.root.join("data"))
            .env("SWARMPLAY_CONFIG_DIR", self.root.join("config"))
            .env(
                "SWARMPLAY_OUTPACE_BIN",
                env::current_exe().expect("current test exe"),
            )
            .env("SWARMPLAY_MPV_BIN", &self.mpv_bin)
            .env("SWARMPLAY_MPV_CONFIG_DIR", self.root.join("mpv-config"))
            .env("SWARMPLAY_GRACE_SECS", "0")
            .env_remove("SWARMPLAY_DEBUG")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        self.launchers
            .push(cmd.spawn().expect("spawn swarmplay launcher"));
        self.launchers.len() - 1
    }

    fn is_running(&mut self, idx: usize) -> bool {
        matches!(self.launchers[idx].try_wait(), Ok(None))
    }

    fn wait_exit(&mut self, idx: usize, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.launchers[idx].try_wait() {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(100));
        }
        None
    }

    fn mpv_log(&self) -> String {
        fs::read_to_string(self.root.join("data").join("logs").join("mpv.log")).unwrap_or_default()
    }

    fn diagnostics(&self) -> String {
        let swarmplay_log =
            fs::read_to_string(self.root.join("data").join("logs").join("swarmplay.log"))
                .unwrap_or_default();
        format!(
            "requests:\n{}\nswarmplay.log:\n{swarmplay_log}\nmpv.log:\n{}",
            self.requests().join("\n"),
            self.mpv_log()
        )
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        // Kill each launcher together with its mpv child (process tree / process group).
        for child in &mut self.launchers {
            if matches!(child.try_wait(), Ok(None)) {
                #[cfg(windows)]
                {
                    let _ = Command::new("taskkill")
                        .args(["/F", "/T", "/PID", &child.id().to_string()])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                #[cfg(unix)]
                {
                    // Safety: sends SIGKILL to the process group created via `process_group(0)`.
                    unsafe {
                        libc::kill(-(child.id() as i32), libc::SIGKILL);
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // Let the engine supervisor notice zero sessions and stop the fake engine.
        thread::sleep(Duration::from_millis(1500));
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn second_link_replaces_stream_in_existing_window_and_closes_previous_session() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("single-window", false, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "first window never requested its stream\n{}",
        h.diagnostics()
    );

    let second = h.launch(&format!("acestream:?infohash={ID}"));
    let status = h.wait_exit(second, Duration::from_secs(20));
    assert!(
        matches!(status, Some(s) if s.success()),
        "second launcher should hand off and exit successfully, got {status:?}\n{}",
        h.diagnostics()
    );

    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(10)
        ),
        "existing window did not switch to the new stream\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(&format!("DELETE /streams/ace/{ID}"), Duration::from_secs(5)),
        "previous engine session was not closed\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "the original window must keep playing\n{}",
        h.diagnostics()
    );
    assert!(
        h.mpv_log().contains("[switch] replacing stream"),
        "Lua overlay did not handle the switch\n{}",
        h.diagnostics()
    );
}

#[test]
fn multi_window_mode_opens_a_second_player_window() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("multi-window", true, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "first window never requested its stream\n{}",
        h.diagnostics()
    );
    let second = h.launch(&format!("acestream:?infohash={ID}"));
    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(20)
        ),
        "second window never requested its stream\n{}",
        h.diagnostics()
    );

    thread::sleep(Duration::from_secs(2));
    assert!(
        h.is_running(first) && h.is_running(second),
        "both launchers (each owning one mpv window) must stay open\n{}",
        h.diagnostics()
    );
    assert!(
        !h.requests().iter().any(|l| l.starts_with("DELETE ")),
        "multi-window mode must not close other sessions\n{}",
        h.diagnostics()
    );
}
