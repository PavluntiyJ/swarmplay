//! Self-diagnostic checks for `--diagnose` and bug reports.

use std::env;
use std::fs;
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::{AppConfig, AppPaths};
use crate::engine::port::{probe_healthz_detailed, select_loopback_port};
use crate::engine::process::{ManagedChild, build_outpace_command, resolve_outpace_binary};
use crate::engine::state::read_engine_state;
use crate::engine::{EngineError, wait_for_child_healthz};
use crate::http::{HttpTimeouts, build_http_agent};
use crate::input::mask_sensitive;
use crate::logging::Logger;
use crate::mpv_download::{pinned_versions, sha256_file};
use crate::pe;
use crate::player;
use crate::protocol::{self, RegistrationStatus};
use crate::{APP_NAME, APP_VERSION};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Describes the preferred loopback port. A port held by our own healthy engine (recorded in
/// `engine.json`) is reported as OK rather than as a possible conflict.
fn describe_preferred_port(preferred_port: u16, engine_state_file: &Path) -> String {
    if preferred_port == 0 {
        return "  Engine port: random free loopback port per engine start (default)".to_owned();
    }
    match TcpListener::bind((Ipv4Addr::LOCALHOST, preferred_port)) {
        Ok(listener) => {
            drop(listener);
            format!("  Default port (127.0.0.1:{preferred_port}): FREE")
        }
        Err(err) => {
            let health = probe_healthz_detailed(preferred_port, Duration::from_millis(250));
            let owned_by_swarmplay = health.is_ok()
                && matches!(
                    read_engine_state(engine_state_file),
                    Ok(Some(state)) if state.port == preferred_port
                );
            if owned_by_swarmplay {
                format!(
                    "  Default port (127.0.0.1:{preferred_port}): IN USE by running Swarmplay engine (OK)"
                )
            } else {
                let health_hint = match health {
                    Ok(detail) => format!("responds to /healthz: {detail}"),
                    Err(probe_err) => format!("no /healthz response: {probe_err}"),
                };
                format!(
                    "  Default port (127.0.0.1:{preferred_port}): IN USE by another program ({err}; {health_hint}); Swarmplay will use the next free port"
                )
            }
        }
    }
}

/// Inputs and test overrides for [`run_diagnostics`].
pub struct DiagnoseContext<'a> {
    pub exe_path: &'a Path,
    pub exe_dir: &'a Path,
    pub paths: &'a AppPaths,
    pub config: &'a AppConfig,
    pub outpace_bin_override: Option<&'a Path>,
    pub mpv_bin_override: Option<&'a Path>,
    pub https_probe_url_override: Option<&'a str>,
    pub https_agent_override: Option<&'a ureq::Agent>,
    pub skip_https_probe: bool,
    #[cfg(windows)]
    pub hkcu_subkey_override: Option<&'a str>,
}

/// Structured output returned by `--diagnose`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnoseReport {
    pub lines: Vec<String>,
    pub issues: Vec<String>,
}

impl DiagnoseReport {
    /// Returns `true` when zero fatal issues were recorded.
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }

    /// Formats a privacy-safe multi-line diagnostic report.
    pub fn render(&self) -> String {
        let mut out = self.lines.join("\n");
        out.push('\n');
        out.push('\n');
        if self.issues.is_empty() {
            out.push_str("Summary: OK\n");
        } else {
            out.push_str(&format!("Summary: ISSUES FOUND ({})\n", self.issues.len()));
            for issue in &self.issues {
                out.push_str(&format!("- {issue}\n"));
            }
        }
        scrub_home(&mask_sensitive(&out))
    }
}

/// Replaces the user's home directory in `text` with `<HOME>`: diagnostic output is meant to be
/// pasted into public issue reports and paths there would reveal the account name.
pub fn scrub_home(text: &str) -> String {
    match directories::BaseDirs::new() {
        Some(dirs) => scrub_home_with(text, dirs.home_dir()),
        None => text.to_owned(),
    }
}

fn scrub_home_with(text: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let home = home.trim_end_matches(['/', '\\']);
    // A root or one-letter home (`/`, `C:`) would garble every path.
    if home.len() < 3 {
        return text.to_owned();
    }
    let mut out = text.replace(home, "<HOME>");
    // Windows paths also show up with forward slashes (`C:/Users/name/...`).
    if home.contains('\\') {
        out = out.replace(&home.replace('\\', "/"), "<HOME>");
    }
    out
}

/// Runs non-destructive self-checks covering versions, mpv SHA-256, protocol registration,
/// preferred port status, trial engine startup + `/healthz`, and PE runtime dependencies.
pub fn run_diagnostics(ctx: &DiagnoseContext<'_>) -> DiagnoseReport {
    let mut lines = Vec::new();
    let mut issues = Vec::new();
    let pinned = pinned_versions();

    lines.push(format!("{APP_NAME} Diagnostics"));
    lines.push(format!("  Swarmplay: {APP_NAME} {APP_VERSION}"));
    lines.push(format!(
        "  Platform:  {} / {}",
        env::consts::OS,
        env::consts::ARCH
    ));
    lines.push(format!("  Executable: {}", ctx.exe_path.display()));
    lines.push(format!(
        "  Pinned components: outpace={}, uosc={}, mpv_windows={}",
        pinned.outpace, pinned.uosc, pinned.mpv_windows.version
    ));
    lines.push(format!(
        "  Logs directory: {}",
        ctx.paths.logs_dir.display()
    ));

    // 1. Resolve mpv binary & verify SHA-256 on Windows
    // `Ok(None)`: a player without a binary on disk (Flatpak), reported but not hashed.
    let resolved_mpv: Result<Option<PathBuf>, String> = match ctx.mpv_bin_override {
        Some(path) => {
            if path.is_file() {
                Ok(Some(path.to_path_buf()))
            } else {
                Err(format!("mpv override does not exist: {}", path.display()))
            }
        }
        None => match player::resolve_mpv(ctx.exe_dir, &ctx.paths.data_dir) {
            Ok(player::MpvProgram::Native(path)) => Ok(Some(path)),
            #[cfg(all(unix, not(target_os = "macos")))]
            Ok(program @ player::MpvProgram::Flatpak { .. }) => {
                lines.push(format!("  mpv: {}", program.describe()));
                Ok(None)
            }
            Err(e) => Err(e.to_string()),
        },
    };

    let mpv_bin_for_pe = match &resolved_mpv {
        Ok(None) => None,
        Ok(Some(mpv_path)) => {
            lines.push(format!("  mpv binary: {}", mpv_path.display()));
            if let Some(ver) = probe_binary_version(mpv_path, "--version") {
                lines.push(format!("  mpv --version: {ver}"));
            }
            match sha256_file(mpv_path) {
                Ok(actual) => {
                    if cfg!(windows) {
                        if let Some(expected_exe) = pinned.mpv_windows.exe_sha256.as_deref() {
                            if actual.eq_ignore_ascii_case(expected_exe) {
                                lines.push(format!("  mpv SHA-256: MATCH ({actual})"));
                            } else {
                                let msg = format!(
                                    "mpv.exe SHA-256 mismatch (expected {expected_exe}, got {actual})"
                                );
                                lines.push(format!("  mpv SHA-256: MISMATCH ({actual})"));
                                issues.push(msg);
                            }
                        } else {
                            lines.push(format!("  mpv SHA-256: {actual} (no exe_sha256 pinned)"));
                        }
                    } else {
                        lines.push(format!("  mpv SHA-256: {actual}"));
                    }
                }
                Err(err) => {
                    let msg = format!("Failed hashing mpv binary: {err}");
                    lines.push(format!("  mpv SHA-256: ERROR ({err})"));
                    issues.push(msg);
                }
            }
            Some(mpv_path.clone())
        }
        Err(err) => {
            lines.push(format!("  mpv binary: MISSING ({err})"));
            issues.push(format!("mpv player not found: {err}"));
            None
        }
    };

    match player::resolve_mpv_config_dir(ctx.exe_dir) {
        Some(cfg_dir) => lines.push(format!("  mpv-config dir: {}", cfg_dir.display())),
        None => {
            let msg = "mpv-config directory could not be resolved".to_owned();
            lines.push("  mpv-config dir: MISSING".to_owned());
            issues.push(msg);
        }
    }

    // 2. Check acestream:// protocol handler status
    #[cfg(windows)]
    let reg_result = match ctx.hkcu_subkey_override {
        Some(subkey) => protocol::windows::registration_status_under(subkey),
        None => protocol::registration_status(),
    };
    #[cfg(not(windows))]
    let reg_result = protocol::registration_status();

    match reg_result {
        Ok(RegistrationStatus::Swarmplay { command }) => {
            lines.push(format!("  acestream:// handler: Swarmplay ({command})"));
        }
        Ok(RegistrationStatus::Other { command }) => {
            lines.push(format!(
                "  acestream:// handler: OTHER APPLICATION ({command}) [browser links may open another app]"
            ));
        }
        Ok(RegistrationStatus::NotRegistered) => {
            lines.push(
                "  acestream:// handler: NOT REGISTERED (run Swarmplay with no args or --register)"
                    .to_owned(),
            );
        }
        Ok(RegistrationStatus::UnsupportedPlatform) => {
            lines.push("  acestream:// handler: not applicable on this platform".to_owned());
        }
        Err(err) => {
            lines.push(format!("  acestream:// handler: ERROR ({err})"));
            issues.push(format!(
                "Failed inspecting acestream:// registration: {err}"
            ));
        }
    }

    // 3. Check default preferred loopback port
    lines.push(describe_preferred_port(
        ctx.config.preferred_port,
        &ctx.paths.engine_state_file,
    ));

    // 4. Trial Outpace launch + /healthz + clean stop
    let resolved_outpace = match ctx.outpace_bin_override {
        Some(path) => {
            if path.is_file() {
                Ok(path.to_path_buf())
            } else {
                Err(format!(
                    "outpace override does not exist: {}",
                    path.display()
                ))
            }
        }
        None => resolve_outpace_binary().map_err(|e| e.to_string()),
    };

    let outpace_bin_for_pe = match &resolved_outpace {
        Ok(outpace_path) => {
            lines.push(format!("  outpace binary: {}", outpace_path.display()));
            if let Some(ver) = probe_binary_version(outpace_path, "--version") {
                lines.push(format!("  outpace --version: {ver}"));
            }
            match trial_run_outpace(outpace_path, ctx.config) {
                Ok((port, elapsed_ms, health_detail)) => {
                    lines.push(format!(
                        "  Trial engine /healthz (127.0.0.1:{port}): OK in {elapsed_ms}ms ({health_detail}); stopped cleanly"
                    ));
                }
                Err(err) => {
                    lines.push(format!("  Trial engine /healthz: FAILED ({err})"));
                    issues.push(format!("Trial Outpace startup failed: {err}"));
                }
            }
            Some(outpace_path.clone())
        }
        Err(err) => {
            lines.push(format!("  outpace binary: MISSING ({err})"));
            issues.push(format!("outpace binary not found: {err}"));
            None
        }
    };

    // 5. Verify HTTPS TLS client connectivity against the pinned mpv download URL. Only
    // Windows downloads mpv; Linux uses the system mpv, so it skips this up-to-20 s request.
    let probe_url = match ctx.https_probe_url_override {
        Some(url) => url,
        None if ctx.skip_https_probe => {
            lines.push("  HTTPS check: skipped (offline mode)".to_owned());
            return finish(ctx, lines, issues, outpace_bin_for_pe, mpv_bin_for_pe);
        }
        None if cfg!(windows) => &pinned.mpv_windows.url,
        None => {
            lines.push("  HTTPS check: skipped (mpv comes from the system on Linux)".to_owned());
            return finish(ctx, lines, issues, outpace_bin_for_pe, mpv_bin_for_pe);
        }
    };
    let default_agent;
    let probe_agent = match ctx.https_agent_override {
        Some(agent) => agent,
        None => {
            default_agent = build_http_agent(HttpTimeouts::download(
                Duration::from_secs(10),
                Duration::from_secs(10),
            ));
            &default_agent
        }
    };
    match probe_https_endpoint(probe_agent, probe_url) {
        Ok((status, elapsed_ms)) => {
            lines.push(format!(
                "  HTTPS check ({probe_url}): OK (HTTP {status} in {elapsed_ms}ms)"
            ));
        }
        Err(err) => {
            lines.push(format!("  HTTPS check ({probe_url}): FAILED ({err})"));
            issues.push(format!(
                "HTTPS connectivity check failed for {probe_url}: {err}"
            ));
        }
    }

    finish(ctx, lines, issues, outpace_bin_for_pe, mpv_bin_for_pe)
}

/// 6. Inspects Windows PE dependencies and builds the report.
fn finish(
    ctx: &DiagnoseContext<'_>,
    mut lines: Vec<String>,
    mut issues: Vec<String>,
    outpace_bin_for_pe: Option<PathBuf>,
    mpv_bin_for_pe: Option<PathBuf>,
) -> DiagnoseReport {
    if cfg!(windows) {
        check_pe_entry("swarmplay.exe", ctx.exe_path, &mut lines, &mut issues);
        if let Some(outpace_path) = &outpace_bin_for_pe {
            check_pe_entry("outpace.exe", outpace_path, &mut lines, &mut issues);
        }
        if let Some(mpv_path) = &mpv_bin_for_pe {
            check_pe_entry("mpv.exe", mpv_path, &mut lines, &mut issues);
        }
    }
    DiagnoseReport { lines, issues }
}

fn check_pe_entry(label: &str, path: &Path, lines: &mut Vec<String>, issues: &mut Vec<String>) {
    match pe::check_pe_runtime_deps(path) {
        Ok(report) => {
            if report.is_ok() {
                lines.push(format!(
                    "  PE deps ({label}): OK ({} imports: {})",
                    report.imports.len(),
                    report.imports.join(", ")
                ));
            } else {
                let forbidden = report.forbidden.join(", ");
                lines.push(format!(
                    "  PE deps ({label}): FAIL (forbidden VC++ runtime imports: {forbidden})"
                ));
                issues.push(format!(
                    "{label} depends on forbidden MSVC runtime DLL(s): {forbidden}"
                ));
            }
        }
        Err(err) => {
            lines.push(format!("  PE deps ({label}): ERROR ({err})"));
            issues.push(format!("Failed inspecting PE imports for {label}: {err}"));
        }
    }
}

fn probe_binary_version(bin: &Path, arg: &str) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let output = cmd.output().ok()?;
    let combined = if !output.stdout.is_empty() {
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    combined
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().to_owned())
}

fn trial_run_outpace(
    outpace_bin: &Path,
    config: &AppConfig,
) -> Result<(u16, u128, String), String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_root = env::temp_dir().join(format!(
        "swarmplay-diagnose-{}-{}",
        std::process::id(),
        nanos
    ));
    let paths = AppPaths::from_dirs(temp_root.join("data"), temp_root.join("config"));
    paths
        .ensure_dirs()
        .map_err(|e| format!("failed creating temp diagnose dirs: {e}"))?;

    let result =
        (|| {
            let port = select_loopback_port(0).map_err(|e| format!("select port failed: {e}"))?;
            let mut cmd = build_outpace_command(outpace_bin, port, &paths, config);
            let child_logger = Logger::new_named(&paths.logs_dir, "outpace-diagnose.log")
                .map_err(|e| format!("failed opening temp diagnose log: {e}"))?;
            let started = Instant::now();
            let mut child = ManagedChild::spawn_logged(&mut cmd, Arc::new(child_logger))
                .map_err(|e| format!("failed spawning outpace: {e}"))?;

            let detail = wait_for_child_healthz(&mut child, port, Duration::from_secs(10))
                .map_err(|err| match err {
                    EngineError::PrematureExit { status: Some(code) } => {
                        format!("exited with code {code} before /healthz")
                    }
                    EngineError::PrematureExit { status: None } => {
                        "exited via signal before /healthz".to_owned()
                    }
                    EngineError::StartupTimeout { .. } => {
                        format!("timed out waiting for 127.0.0.1:{port}/healthz")
                    }
                    EngineError::Io { context, source } => format!("{context}: {source}"),
                    EngineError::OutpaceNotFound(_) => err.to_string(),
                })?;

            let elapsed_ms = started.elapsed().as_millis();
            child.stop_gracefully();
            Ok((port, elapsed_ms, detail))
        })();

    let _ = fs::remove_dir_all(&temp_root);
    result
}

fn probe_https_endpoint(agent: &ureq::Agent, url: &str) -> Result<(u16, u128), String> {
    let user_agent = format!("{APP_NAME}/{APP_VERSION} (curl-compatible)");
    let started = Instant::now();

    let response = agent
        .head(url)
        .header("User-Agent", &user_agent)
        .call()
        .map_err(|err| err.to_string())?;
    let status = response.status().as_u16();
    if matches!(status, 405 | 501) {
        // Fall back to a tiny byte-range GET when HEAD is disabled by an upstream mirror.
        let resp = agent
            .get(url)
            .header("User-Agent", &user_agent)
            .header("Range", "bytes=0-63")
            .call()
            .map_err(|err| err.to_string())?;
        let status = resp.status().as_u16();
        let mut buf = [0u8; 64];
        let _ = resp.into_body().into_reader().take(64).read(&mut buf);
        return validate_https_status(status, url, started.elapsed().as_millis());
    }

    validate_https_status(status, url, started.elapsed().as_millis())
}

fn validate_https_status(status: u16, url: &str, elapsed_ms: u128) -> Result<(u16, u128), String> {
    if (200..300).contains(&status) {
        Ok((status, elapsed_ms))
    } else {
        Err(format!("HTTP {status} from {url}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_directory_is_scrubbed() {
        assert_eq!(
            scrub_home_with(
                "data: /home/someone/.local/share/swarmplay, log /home/someone/x",
                Path::new("/home/someone/")
            ),
            "data: <HOME>/.local/share/swarmplay, log <HOME>/x"
        );
        assert_eq!(
            scrub_home_with(
                r"C:\Users\someone\AppData and C:/Users/someone/AppData",
                Path::new(r"C:\Users\someone")
            ),
            r"<HOME>\AppData and <HOME>/AppData"
        );
        assert_eq!(
            scrub_home_with("/usr/bin/mpv", Path::new("/")),
            "/usr/bin/mpv"
        );
    }
    use crate::engine::state::{EngineState, write_engine_state_atomic};
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    fn spawn_healthz_server() -> (u16, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let mut buf = [0u8; 512];
                        let _ = s.read(&mut buf);
                        let _ = s.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        (port, stop, handle)
    }

    #[test]
    fn preferred_port_held_by_own_engine_is_reported_ok() {
        let dir = std::env::temp_dir().join(format!(
            "swarmplay-diag-port-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("mkdir");
        let state_file = dir.join("engine.json");
        let (port, stop, handle) = spawn_healthz_server();

        // Busy port but no engine.json -> reported as another program.
        let other = describe_preferred_port(port, &state_file);
        assert!(other.contains("IN USE by another program"), "{other}");

        write_engine_state_atomic(
            &state_file,
            &EngineState {
                pid: std::process::id(),
                port,
                started_at_unix: 0,
                version: "test".into(),
                engine: crate::engine::state::ENGINE_KIND_OUTPACE.to_owned(),
            },
        )
        .expect("write engine.json");
        let own = describe_preferred_port(port, &state_file);
        assert!(
            own.ends_with("IN USE by running Swarmplay engine (OK)"),
            "{own}"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        let free = describe_preferred_port(port, &state_file);
        assert!(free.ends_with("FREE"), "{free}");
        let _ = fs::remove_dir_all(dir);
    }
}
