//! Shared end-to-end harness: real `swarmplay` launcher binary, real `mpv` (null video/audio
//! outputs), and the calling test executable acting as a fake `outpace serve`.

use std::env;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use super::unique_temp_dir;

pub const ID: &str = "0123456789abcdef0123456789abcdef01234567";

/// Serializes `requests.log` appends across the fake engine's connection threads.
static REQUEST_LOG_LOCK: Mutex<()> = Mutex::new(());

/// Opens mpv's JSON IPC named pipe, retrying while every pipe instance is busy.
///
/// mpv serves one client per pipe instance and creates the next instance only after a client
/// connects, so while the launcher's status relay holds a connection a plain `open` can fail
/// with `ERROR_PIPE_BUSY` (231). The launcher's own `single_window::connect` retries the same way.
#[cfg(windows)]
fn open_pipe_retrying_busy(endpoint: &str) -> std::io::Result<fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match fs::OpenOptions::new().read(true).write(true).open(endpoint) {
            Err(err)
                if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Connects to mpv's JSON IPC endpoint, waiting up to 5 s for it to appear.
///
/// The player's scripts can log their first lines (which tests wait for) before mpv has created
/// its IPC socket or pipe, so a connect right after such a line can fail with "not found"
/// (Unix: also "connection refused" while the socket file exists but is not listening yet).
#[cfg(unix)]
fn connect_ipc_waiting(endpoint: &str) -> std::io::Result<std::os::unix::net::UnixStream> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::os::unix::net::UnixStream::connect(endpoint) {
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

#[cfg(windows)]
fn connect_ipc_waiting(endpoint: &str) -> std::io::Result<fs::File> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match open_pipe_retrying_busy(endpoint) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Sends one JSON IPC command to the single-window player whose data directory is `data_dir`.
pub fn send_ipc_to(data_dir: &Path, command: &[&str]) {
    send_ipc_json_to(data_dir, &serde_json::json!(command));
}

/// Like [`send_ipc_to`] for a command with non-string arguments (a JSON array).
pub fn send_ipc_json_to(data_dir: &Path, command: &serde_json::Value) {
    let endpoint = swarmplay::player::single_window::ipc_endpoint(data_dir);
    let line = format!("{}\n", serde_json::json!({ "command": command }));
    let mut conn = connect_ipc_waiting(&endpoint).expect("connect to mpv IPC endpoint");
    conn.write_all(line.as_bytes()).expect("write IPC command");
    conn.flush().expect("flush IPC command");
    // Give mpv a moment to read the command before the handle closes.
    thread::sleep(Duration::from_millis(200));
}

/// Fake `outpace serve` entry point (same pattern as `tests/engine_lifecycle.rs`).
///
/// `build_outpace_command` runs `<bin> serve`, so libtest runs only tests whose name contains
/// `serve`; no other test in this file may contain that substring. Every request is appended
/// as `METHOD /path` to `$OUTPACE_DATA_DIR/requests.log`.
/// Call from a `#[test] fn serve()` in each test binary that uses [`Harness`].
pub fn fake_outpace_serve() {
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
            // `writeln!` on an unbuffered `File` issues several writes, so concurrent
            // handlers could interleave (`DELETEGET /a` + ` /b`). Serialize and write
            // each line with a single call.
            {
                let _guard = REQUEST_LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if let Ok(mut f) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
                {
                    let _ = f.write_all(format!("{method} {target}\n").as_bytes());
                }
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

pub fn find_mpv() -> Option<PathBuf> {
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

pub fn copy_dir(src: &Path, dst: &Path) {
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

pub struct Harness {
    pub root: PathBuf,
    mpv_bin: PathBuf,
    /// Flatpak mode: `PATH` for the launcher (no `mpv` on it) and no `SWARMPLAY_MPV_BIN`.
    path_without_mpv: Option<std::ffi::OsString>,
    launchers: Vec<Child>,
    /// Extra environment variables for launchers started afterwards.
    extra_env: Vec<(String, String)>,
}

impl Harness {
    pub fn new(name: &str, multi_window: bool, mpv_bin: PathBuf) -> Self {
        let root = unique_temp_dir(name);
        let config_dir = root.join("config");
        fs::create_dir_all(&config_dir).expect("mkdir config");
        fs::write(
            config_dir.join("config.toml"),
            // preferred_port = 0 -> OS-assigned ephemeral port, so parallel tests never probe
            // (and accidentally reuse) each other's engine on the shared 16878.. range.
            format!("multi_window = {multi_window}\npreferred_port = 0\n"),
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
            path_without_mpv: None,
            launchers: Vec::new(),
            extra_env: Vec::new(),
        }
    }

    /// Sets an environment variable for launchers started after this call.
    #[allow(dead_code)]
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.extra_env.push((key.to_owned(), value.to_owned()));
    }

    /// Overrides `PATH` for launchers started after this call and removes `SWARMPLAY_MPV_BIN`.
    #[allow(dead_code)]
    pub fn set_path_without_mpv(&mut self, path: std::ffi::OsString) {
        self.path_without_mpv = Some(path);
    }

    /// Like [`Harness::new`], but the launcher must find Flatpak `io.mpv.Mpv` itself: it gets a
    /// `PATH` that has `flatpak` and no `mpv`. `None` when Flatpak mpv is not installed.
    #[cfg(all(unix, not(target_os = "macos")))]
    pub fn new_flatpak(name: &str, multi_window: bool) -> Option<Self> {
        let flatpak = swarmplay::player::flatpak::find(env::var_os("PATH"));
        let Some(flatpak) = flatpak else {
            eprintln!("SKIPPING flatpak test: flatpak or io.mpv.Mpv not installed");
            return None;
        };
        let mut h = Self::new(name, multi_window, PathBuf::new());
        let bin = h.root.join("path-without-mpv");
        fs::create_dir_all(&bin).expect("mkdir path dir");
        std::os::unix::fs::symlink(&flatpak, bin.join("flatpak")).expect("link flatpak");
        h.path_without_mpv = Some(bin.into_os_string());
        Some(h)
    }

    pub fn requests_log(&self) -> PathBuf {
        self.root.join("data").join("outpace").join("requests.log")
    }

    /// Per-session data directories of isolated local `.acelive` engines
    /// (`data/outpace-local/<launcher pid>`) that currently exist.
    #[allow(dead_code)]
    pub fn isolated_data_dirs(&self) -> Vec<PathBuf> {
        fs::read_dir(self.root.join("data").join("outpace-local"))
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Requests seen by the shared engine plus any running isolated engine.
    pub fn requests(&self) -> Vec<String> {
        std::iter::once(self.requests_log())
            .chain(
                self.isolated_data_dirs()
                    .into_iter()
                    .map(|d| d.join("requests.log")),
            )
            .flat_map(|log| {
                fs::read_to_string(log)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    pub fn has_request(&self, line: &str) -> bool {
        self.requests().iter().any(|l| l == line)
    }

    pub fn wait_for_request(&self, line: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.has_request(line) {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        false
    }

    pub fn launch(&mut self, link: &str) -> usize {
        self.launch_args(&[link])
    }

    /// Starts the launcher with `args` (empty = no link: opens the waiting window).
    pub fn launch_args(&mut self, args: &[&str]) -> usize {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarmplay"));
        cmd.args(args)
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
        cmd.envs(self.extra_env.iter().map(|(k, v)| (k, v)));
        if let Some(path) = &self.path_without_mpv {
            cmd.env_remove("SWARMPLAY_MPV_BIN").env("PATH", path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        self.launchers
            .push(cmd.spawn().expect("spawn swarmplay launcher"));
        self.launchers.len() - 1
    }

    pub fn is_running(&mut self, idx: usize) -> bool {
        matches!(self.launchers[idx].try_wait(), Ok(None))
    }

    pub fn wait_exit(&mut self, idx: usize, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.launchers[idx].try_wait() {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(100));
        }
        None
    }

    pub fn swarmplay_log(&self) -> String {
        fs::read_to_string(self.root.join("data").join("logs").join("swarmplay.log"))
            .unwrap_or_default()
    }

    /// Waits until `mpv.log` contains `needle`.
    pub fn wait_for_mpv_log(&self, needle: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.mpv_log().contains(needle) {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Sends one JSON IPC command to the single-window player of this harness.
    pub fn send_ipc(&self, command: &[&str]) {
        send_ipc_to(&self.root.join("data"), command);
    }

    /// Reads a string property of the single-window player over JSON IPC (`None` when it is
    /// unset, not a string, or the player does not answer in time).
    #[allow(dead_code)]
    pub fn get_string_property(&self, name: &str, timeout: Duration) -> Option<String> {
        self.get_property(name, timeout)
            .and_then(|data| data.as_str().map(str::to_owned))
    }

    /// Reads a property of the single-window player over JSON IPC (`None` when it is
    /// unavailable or the player does not answer in time).
    #[allow(dead_code)]
    pub fn get_property(&self, name: &str, timeout: Duration) -> Option<serde_json::Value> {
        use std::io::{BufRead, BufReader};
        let endpoint = swarmplay::player::single_window::ipc_endpoint(&self.root.join("data"));
        let req = format!(
            "{}\n",
            serde_json::json!({ "command": ["get_property", name], "request_id": 8 })
        );
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            #[cfg(unix)]
            let conn = std::os::unix::net::UnixStream::connect(&endpoint).inspect(|c| {
                let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
            });
            #[cfg(windows)]
            let conn = open_pipe_retrying_busy(&endpoint);
            if let Ok(mut conn) = conn
                && conn.write_all(req.as_bytes()).is_ok()
            {
                for line in BufReader::new(&mut conn).lines().map_while(Result::ok) {
                    let Ok(reply) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    if reply["request_id"] == 8 {
                        return reply.get("data").filter(|d| !d.is_null()).cloned();
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        None
    }

    /// Asks the single-window player for its process id over JSON IPC.
    pub fn mpv_pid(&self, timeout: Duration) -> Option<u32> {
        use std::io::{BufRead, BufReader};
        let endpoint = swarmplay::player::single_window::ipc_endpoint(&self.root.join("data"));
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            #[cfg(unix)]
            let conn = std::os::unix::net::UnixStream::connect(&endpoint).inspect(|c| {
                let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
            });
            #[cfg(windows)]
            let conn = open_pipe_retrying_busy(&endpoint);
            if let Ok(mut conn) = conn {
                let req = "{\"command\":[\"get_property\",\"pid\"],\"request_id\":7}\n";
                if conn.write_all(req.as_bytes()).is_ok() {
                    for line in BufReader::new(&mut conn).lines().map_while(Result::ok) {
                        let Ok(reply) = serde_json::from_str::<serde_json::Value>(&line) else {
                            continue;
                        };
                        if reply["request_id"] == 7 {
                            return reply["data"].as_u64().map(|pid| pid as u32);
                        }
                    }
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        None
    }

    /// Kills the launcher process only (not its process group or children), like a crash:
    /// `SIGKILL` on Unix, `TerminateProcess` on Windows.
    pub fn kill_launcher_only(&mut self, idx: usize) {
        let child = &mut self.launchers[idx];
        #[cfg(unix)]
        // Safety: plain `kill(2)` on a child pid we own and have not reaped yet.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGKILL);
        }
        #[cfg(windows)]
        let _ = child.kill();
        let _ = child.wait();
    }

    pub fn mpv_log(&self) -> String {
        fs::read_to_string(self.root.join("data").join("logs").join("mpv.log")).unwrap_or_default()
    }

    pub fn diagnostics(&self) -> String {
        let swarmplay_log =
            fs::read_to_string(self.root.join("data").join("logs").join("swarmplay.log"))
                .unwrap_or_default();
        let supervisor_log =
            fs::read_to_string(self.root.join("data").join("logs").join("supervisor.log"))
                .unwrap_or_default();
        format!(
            "requests:\n{}\nswarmplay.log:\n{swarmplay_log}\nsupervisor.log:\n{supervisor_log}\nmpv.log:\n{}",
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

/// `true` while process `pid` is running (a zombie counts as gone).
pub fn process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|stat| {
                !stat
                    .rsplit(')')
                    .next()
                    .unwrap_or("")
                    .trim_start()
                    .starts_with('Z')
            })
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")))
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = pid;
        false
    }
}

/// Force-kills `pid` (test cleanup).
pub fn kill_pid(pid: u32) {
    #[cfg(unix)]
    // Safety: plain `kill(2)`; a stale pid at worst fails with ESRCH.
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
