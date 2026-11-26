#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use swarmplay::collect_logs;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::diagnose::{self, DiagnoseContext};
use swarmplay::dialogs::{self, FirstRunAction};
use swarmplay::engine::{self, SessionGuard};
use swarmplay::http::{HttpTimeouts, build_http_agent};
use swarmplay::input::{self, PlaybackRoute, PlaybackTarget, mask_sensitive};
use swarmplay::logging::{LogTailer, Logger, pipe_mpv_stream_to_logger};
use swarmplay::mpv_download;
use swarmplay::player;
use swarmplay::player::single_window::{self, HandoffOutcome, SwitchRequest};
use swarmplay::protocol::{self, RegistrationStatus};
use swarmplay::update_check;
use swarmplay::{APP_NAME, APP_VERSION, RELEASES_URL};

const DOCS_URL: &str = "https://github.com/PavluntiyJ/swarmplay#readme";
const DEFAULT_PREBUFFER_MS: u64 = 30_000;
const COMPAT_LEASE_TIMEOUT: Duration = Duration::from_secs(5);
const STATUS_POLL_TIMEOUT: Duration = Duration::from_millis(600);
const IPC_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliOptions {
    debug: bool,
    action: CliAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Version,
    Diagnose,
    CollectLogs {
        dest_dir: PathBuf,
    },
    SuperviseEngine {
        port: u16,
    },
    Register,
    Unregister,
    ExtractMpvArchive {
        archive: PathBuf,
        expected_sha256: String,
        dest: PathBuf,
    },
    FirstRun,
    Play {
        raw_input: String,
    },
}

fn parse_cli_args<I, S>(args: I) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut debug = false;
    let mut rest: Vec<String> = Vec::new();
    for item in args {
        let s = item.as_ref();
        if s == "--debug" {
            debug = true;
        } else {
            rest.push(s.to_owned());
        }
    }

    let action = if rest.is_empty() {
        CliAction::FirstRun
    } else {
        match rest[0].as_str() {
            "--version" | "-V" if rest.len() == 1 => CliAction::Version,
            "--diagnose" if rest.len() == 1 => CliAction::Diagnose,
            "--collect-logs" => {
                if rest.len() == 2 && !rest[1].trim().is_empty() {
                    CliAction::CollectLogs {
                        dest_dir: PathBuf::from(&rest[1]),
                    }
                } else {
                    return Err("usage: swarmplay --collect-logs <DIR>".to_owned());
                }
            }
            "--register" if rest.len() == 1 => CliAction::Register,
            "--unregister" if rest.len() == 1 => CliAction::Unregister,
            "--supervise-engine" => {
                if rest.len() == 3 && rest[1] == "--port" {
                    let port: u16 = rest[2]
                        .parse()
                        .map_err(|_| format!("invalid port for --supervise-engine: {}", rest[2]))?;
                    if port == 0 {
                        return Err("supervisor port must be non-zero".to_owned());
                    }
                    CliAction::SuperviseEngine { port }
                } else {
                    return Err("usage: swarmplay --supervise-engine --port <PORT>".to_owned());
                }
            }
            "--extract-mpv-archive" => parse_extract_args(&rest[1..])?,
            first if first.starts_with('-') => return Err(format!("unknown option: {first}")),
            _ if rest.len() == 1 => CliAction::Play {
                raw_input: rest[0].clone(),
            },
            _ => return Err("expected a single acestream:// link or content ID".to_owned()),
        }
    };

    Ok(CliOptions { debug, action })
}

fn parse_extract_args(rest: &[String]) -> Result<CliAction, String> {
    if rest.len() == 5 && rest[1] == "--expected-sha256" && rest[3] == "--dest" {
        return Ok(CliAction::ExtractMpvArchive {
            archive: PathBuf::from(&rest[0]),
            expected_sha256: rest[2].clone(),
            dest: PathBuf::from(&rest[4]),
        });
    }
    Err("usage: swarmplay --extract-mpv-archive <PATH> --expected-sha256 <HEX> --dest <DIR>".into())
}

fn env_is_truthy(name: &str) -> bool {
    matches!(
        env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

#[cfg(windows)]
mod console {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleOutputCP,
    };

    const CP_UTF8: u32 = 65001;

    pub fn has_valid_stdout() -> bool {
        // Safety: querying standard output handle metadata only.
        let handle: HANDLE = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // Safety: `handle` is non-null and not INVALID_HANDLE_VALUE.
        unsafe { GetFileType(handle) != FILE_TYPE_UNKNOWN }
    }

    /// Attaches to the parent terminal console if present; returns `true` only if a brand-new
    /// console window was allocated via `AllocConsole` (e.g. `SWARMPLAY_DEBUG=1` from a browser).
    pub fn prepare_console(attach_parent: bool, alloc_if_missing: bool) -> bool {
        if has_valid_stdout() {
            return false;
        }
        if attach_parent {
            // Safety: `ATTACH_PARENT_PROCESS` safely binds when launched from a shell.
            let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
            if attached != 0 {
                // Safety: best-effort UTF-8 console output code page.
                unsafe {
                    let _ = SetConsoleOutputCP(CP_UTF8);
                }
                return false;
            }
        }
        if alloc_if_missing {
            // Safety: allocates a console window for browser-launched debug sessions.
            let allocated = unsafe { AllocConsole() };
            if allocated != 0 {
                // Safety: best-effort UTF-8 console output code page.
                unsafe {
                    let _ = SetConsoleOutputCP(CP_UTF8);
                }
                return true;
            }
        }
        false
    }
}

#[cfg(not(windows))]
mod console {
    pub fn prepare_console(_attach_parent: bool, _alloc_if_missing: bool) -> bool {
        false
    }
}

/// Named mutex checked by the Windows installer's `AppMutex` directive.
#[cfg(windows)]
mod app_mutex {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    /// Must match `AppMutex` in packaging/windows/swarmplay.iss.
    pub const NAME: &str = "SwarmplayRunningMutex";

    pub struct Marker(HANDLE);

    impl Drop for Marker {
        fn drop(&mut self) {
            // Safety: `self.0` is a valid handle returned by CreateMutexW and closed only here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub fn hold() -> Option<Marker> {
        let wide: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
        // Safety: `wide` is a NUL-terminated UTF-16 string that outlives the call; no security
        // attributes and no initial ownership are requested (the mutex is only a presence flag).
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        (!handle.is_null()).then_some(Marker(handle))
    }
}

#[cfg(not(windows))]
mod app_mutex {
    pub struct Marker;

    pub fn hold() -> Option<Marker> {
        None
    }
}

fn wait_for_enter_before_close() {
    println!("\n[swarmplay] Press Enter to close this window...");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
}

#[derive(Debug, Deserialize)]
struct CompatLeaseEnvelope {
    response: Option<CompatLeaseResponse>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CompatLeaseResponse {
    playback_url: String,
    stat_url: Option<String>,
}

struct StreamEndpoints {
    stream_url: String,
    status_url: String,
    api_mode: &'static str,
}

fn parse_compat_lease_json(body: &str) -> Result<Option<(String, String)>, String> {
    let envelope: CompatLeaseEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid compat JSON: {err}"))?;
    if let Some(err) = envelope.error
        && !err.trim().is_empty()
    {
        return Err(err);
    }
    Ok(envelope
        .response
        .map(|resp| (resp.playback_url, resp.stat_url.unwrap_or_default())))
}

fn resolve_stream_endpoints(
    port: u16,
    target: &PlaybackTarget,
    logger: &Logger,
) -> Result<StreamEndpoints, String> {
    let base = format!("http://127.0.0.1:{port}");
    match &target.route {
        PlaybackRoute::Native {
            playback_path,
            status_path,
            ..
        } => {
            let endpoints = StreamEndpoints {
                stream_url: format!("{base}{playback_path}"),
                status_url: format!("{base}{status_path}"),
                api_mode: "native",
            };
            logger.debug(&format!(
                "Resolved native endpoints: stream={}, status={}",
                endpoints.stream_url, endpoints.status_url
            ));
            Ok(endpoints)
        }
        PlaybackRoute::Compat {
            playback_path,
            compat_json_path,
            ..
        } => {
            let lease_url = format!("{base}{compat_json_path}");
            logger.debug(&format!("Requesting compat lease: {lease_url}"));
            let agent = build_http_agent(HttpTimeouts::total(COMPAT_LEASE_TIMEOUT));
            match agent.get(&lease_url).call() {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.into_string() {
                        Ok(body) => {
                            logger.debug(&format!("Compat lease HTTP {status}: {body}"));
                            match parse_compat_lease_json(&body) {
                                Ok(Some((playback_url, stat_url))) => Ok(StreamEndpoints {
                                    stream_url: playback_url,
                                    status_url: stat_url,
                                    api_mode: "compat",
                                }),
                                Ok(None) => Ok(StreamEndpoints {
                                    stream_url: format!("{base}{playback_path}"),
                                    status_url: String::new(),
                                    api_mode: "compat",
                                }),
                                Err(err) => Err(err),
                            }
                        }
                        Err(err) => {
                            logger.warn(&format!("failed reading compat lease body: {err}"));
                            Ok(StreamEndpoints {
                                stream_url: format!("{base}{playback_path}"),
                                status_url: String::new(),
                                api_mode: "compat",
                            })
                        }
                    }
                }
                Err(ureq::Error::Status(code, resp)) => {
                    let body = resp.into_string().unwrap_or_default();
                    logger.debug(&format!("Compat lease error HTTP {code}: {body}"));
                    parse_compat_lease_json(&body)?;
                    logger.warn(&format!(
                        "compat lease returned HTTP {code}; falling back to direct compat URL"
                    ));
                    Ok(StreamEndpoints {
                        stream_url: format!("{base}{playback_path}"),
                        status_url: String::new(),
                        api_mode: "compat",
                    })
                }
                Err(ureq::Error::Transport(err)) => {
                    logger.warn(&format!(
                        "compat lease transport error ({err}); falling back to direct compat URL"
                    ));
                    Ok(StreamEndpoints {
                        stream_url: format!("{base}{playback_path}"),
                        status_url: String::new(),
                        api_mode: "compat",
                    })
                }
            }
        }
    }
}

struct StatusMonitorGuard {
    stop_flag: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StatusMonitorGuard {
    fn start(status_url: String, logger: Arc<Logger>) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop_flag);
        let handle = thread::spawn(move || {
            let agent = build_http_agent(HttpTimeouts::download(
                STATUS_POLL_TIMEOUT,
                STATUS_POLL_TIMEOUT,
            ));
            let mut last_snapshot = String::new();

            // Allow mpv a moment to open the stream socket before probing /status.
            for _ in 0..10 {
                if thread_stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }

            while !thread_stop.load(Ordering::Relaxed) {
                let snapshot = match agent.get(&status_url).call() {
                    Ok(resp) => {
                        let code = resp.status();
                        let body = resp.into_string().unwrap_or_default();
                        format!("HTTP {code}: {}", body.trim())
                    }
                    Err(ureq::Error::Status(code, resp)) => {
                        let body = resp.into_string().unwrap_or_default();
                        format!("HTTP {code}: {}", body.trim())
                    }
                    Err(ureq::Error::Transport(err)) => format!("transport error: {err}"),
                };

                if snapshot != last_snapshot {
                    logger.debug(&format!("/status -> {snapshot}"));
                    last_snapshot = snapshot;
                }

                for _ in 0..20 {
                    if thread_stop.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        Self {
            stop_flag,
            handle: Some(handle),
        }
    }
}

impl Drop for StatusMonitorGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn current_exe_and_dir() -> Result<(PathBuf, PathBuf), String> {
    let exe = env::current_exe().map_err(|e| format!("failed to locate executable: {e}"))?;
    let dir = exe
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok((exe, dir))
}

fn ensure_mpv_ready(exe_dir: &Path, paths: &AppPaths, logger: &Logger) -> Result<PathBuf, String> {
    match player::resolve_mpv_binary(exe_dir, &paths.data_dir) {
        Ok(path) => {
            logger.debug(&format!("Resolved mpv binary: {}", path.display()));
            Ok(path)
        }
        Err(err) => {
            #[cfg(windows)]
            {
                let install_dir = if is_dir_writable(exe_dir) {
                    exe_dir.join("mpv")
                } else {
                    paths.data_dir.join("mpv")
                };
                logger.info(&format!(
                    "mpv binary missing ({err}); starting verified download into {}",
                    install_dir.display()
                ));
                mpv_download::ensure_windows_mpv_interactive(&install_dir, logger)
                    .map_err(|dl_err| format!("Failed to prepare mpv player: {dl_err}"))
            }
            #[cfg(not(windows))]
            {
                let _ = logger;
                Err(format!(
                    "mpv is required to play streams.\n\nDetails: {err}\n\nPlease install mpv via your system package manager or Flatpak (io.mpv.Mpv)."
                ))
            }
        }
    }
}

#[cfg(windows)]
fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".swarmplay-write-test-{}", std::process::id()));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn open_url_in_browser(url: &str) {
    #[cfg(windows)]
    {
        // rundll32 url.dll,FileProtocolHandler opens URLs safely without invoking cmd.exe.
        let _ = Command::new("rundll32.exe")
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(url).spawn();
    }
}

fn handle_first_run(
    exe_path: &Path,
    exe_dir: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
) -> Result<(), String> {
    logger.debug(&format!(
        "First-run workflow started (exe={})",
        exe_path.display()
    ));

    #[cfg(windows)]
    ensure_mpv_ready(exe_dir, paths, logger)?;
    #[cfg(not(windows))]
    let _ = (exe_dir, paths);

    if config.check_for_updates
        && let Some(notice) = update_check::check_for_update_non_blocking(APP_VERSION)
    {
        logger.info(&format!("New version available: {}", notice.latest_version));
        if dialogs::confirm_yes_no(
            &format!("{APP_NAME} Update Available"),
            &format!(
                "A new version of {APP_NAME} ({}) is available (you are running {APP_VERSION}).\n\nOpen the Releases page?",
                notice.latest_version
            ),
        ) {
            open_url_in_browser(&notice.release_url);
        }
    }

    match protocol::registration_status() {
        Ok(RegistrationStatus::Swarmplay { command }) => {
            logger.debug(&format!("acestream:// currently registered: {command}"));
        }
        Ok(RegistrationStatus::Other { command }) => {
            logger.debug(&format!(
                "acestream:// currently owned by another handler: {command}"
            ));
        }
        Ok(RegistrationStatus::NotRegistered) => {
            logger.debug("acestream:// is currently not registered for this user");
        }
        Ok(RegistrationStatus::UnsupportedPlatform) => {}
        Err(err) => {
            logger.warn(&format!("Failed checking acestream:// registration: {err}"));
        }
    }

    let registered = protocol::is_registered().unwrap_or(false);
    if !registered {
        let should_register =
            dialogs::confirm_yes_no(APP_NAME, "Open acestream:// links in Swarmplay?");
        logger.debug(&format!(
            "User confirmation for acestream:// registration: {should_register}"
        ));
        if should_register {
            protocol::register(exe_path).map_err(|e| format!("Failed to register handler: {e}"))?;
            logger.info(&format!(
                "Registered acestream:// protocol handler for {}",
                exe_path.display()
            ));
            dialogs::show_info(
                APP_NAME,
                &format!(
                    "{APP_NAME} ({APP_VERSION}) is now registered for acestream:// links.\n\nDocumentation: {DOCS_URL}"
                ),
            );
            return Ok(());
        }
    }

    match dialogs::show_first_run_dialog(registered) {
        FirstRunAction::Register => {
            protocol::register(exe_path).map_err(|e| format!("Failed to register handler: {e}"))?;
            logger.info(&format!(
                "Registered acestream:// protocol handler for {}",
                exe_path.display()
            ));
            dialogs::show_info(APP_NAME, "Registered acestream:// handler for this user.");
        }
        FirstRunAction::Unregister => {
            protocol::unregister().map_err(|e| format!("Failed to unregister handler: {e}"))?;
            logger.info("Unregistered Swarmplay's acestream:// protocol handler.");
            dialogs::show_info(
                APP_NAME,
                "Removed Swarmplay's acestream:// protocol handler.",
            );
        }
        FirstRunAction::OpenDocs => open_url_in_browser(DOCS_URL),
        FirstRunAction::OpenReleases => open_url_in_browser(RELEASES_URL),
        FirstRunAction::Close => {}
    }

    Ok(())
}

fn handle_play(
    raw_input: &str,
    exe_dir: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Arc<Logger>,
    debug_mode: bool,
) -> Result<(), String> {
    let target = input::parse_playback_input(raw_input)
        .map_err(|err| format!("Invalid stream link: {err}"))?;
    logger.info(&format!("Play request received: {}", target.raw_masked));
    logger.debug(&format!(
        "Parsed target id={} (route={})",
        mask_sensitive(target.display_id()),
        match &target.route {
            PlaybackRoute::Native { .. } => "native",
            PlaybackRoute::Compat { .. } => "compat",
        }
    ));

    let mpv_bin = ensure_mpv_ready(exe_dir, paths, logger)?;
    let mpv_config_dir = player::resolve_mpv_config_dir(exe_dir).ok_or_else(|| {
        "Swarmplay mpv-config directory could not be located next to the executable.".to_owned()
    })?;
    logger.debug(&format!(
        "Resolved mpv-config directory: {}",
        mpv_config_dir.display()
    ));

    paths
        .ensure_dirs()
        .map_err(|e| format!("Failed to prepare Swarmplay directories: {e}"))?;
    let _session_guard = SessionGuard::acquire(&paths.sessions_dir)
        .map_err(|e| format!("Failed to acquire playback session lock: {e}"))?;

    let engine_tailer = if debug_mode {
        Some(LogTailer::start(
            paths.logs_dir.join("outpace.log"),
            "[engine]",
        ))
    } else {
        None
    };

    let engine_handle = engine::ensure_engine_running(paths, config, logger)
        .map_err(|e| format!("Failed to start local Outpace engine: {e}"))?;
    logger.info(&format!(
        "Engine ready on 127.0.0.1:{} (reused={})",
        engine_handle.port, engine_handle.reused
    ));

    let endpoints = resolve_stream_endpoints(engine_handle.port, &target, logger)?;
    let health_url = format!("http://127.0.0.1:{}/healthz", engine_handle.port);
    let reopen_url = format!(
        "http://127.0.0.1:{}{}",
        engine_handle.port,
        target.playback_path()
    );
    let ipc_endpoint = (!config.multi_window).then(|| single_window::ipc_endpoint(&paths.data_dir));
    if let Some(endpoint) = &ipc_endpoint {
        let request = SwitchRequest {
            stream_url: &endpoints.stream_url,
            status_url: &endpoints.status_url,
            reopen_url: &reopen_url,
            health_url: &health_url,
            api_mode: endpoints.api_mode,
        };
        match single_window::try_handoff(endpoint, &request, IPC_HANDOFF_TIMEOUT) {
            Ok(HandoffOutcome::HandedOff {
                previous_path,
                mpv_pid,
            }) => {
                logger.info(&format!(
                    "Replaced stream in existing Swarmplay window with {}",
                    mask_sensitive(target.display_id())
                ));
                if let Some(old_url) = single_window::previous_native_session_url(
                    previous_path.as_deref(),
                    engine_handle.port,
                    &endpoints.stream_url,
                ) {
                    match single_window::close_engine_session(&old_url) {
                        Ok(code) => {
                            logger.info(&format!("Closed previous engine session (HTTP {code})"))
                        }
                        Err(err) => {
                            logger.warn(&format!("Failed to close previous engine session: {err}"))
                        }
                    }
                }
                if let Some(pid) = mpv_pid {
                    let focused = single_window::bring_window_to_front(pid);
                    logger.debug(&format!("Brought existing window to front: {focused}"));
                }
                if let Some(tailer) = engine_tailer {
                    tailer.stop();
                }
                return Ok(());
            }
            Ok(HandoffOutcome::NoWindow) => {
                logger.debug("No open Swarmplay window; starting a new player window");
            }
            Err(err) => {
                logger.warn(&format!(
                    "Could not reuse the open Swarmplay window ({err}); starting a new one"
                ));
            }
        }
    }

    let prebuffer_ms = config.prebuffer_ms.unwrap_or(DEFAULT_PREBUFFER_MS);
    let mut args = player::build_mpv_args_with_options(
        &mpv_config_dir,
        &endpoints.stream_url,
        &reopen_url,
        &endpoints.status_url,
        &health_url,
        endpoints.api_mode,
        prebuffer_ms,
        debug_mode,
    );
    if let Some(endpoint) = &ipc_endpoint {
        single_window::insert_before_separator(&mut args, single_window::ipc_server_arg(endpoint));
    }

    logger.debug(&format!("mpv args: {}", args.join(" ")));
    logger.info(&format!(
        "Launching mpv ({}) for {}",
        mpv_bin.display(),
        mask_sensitive(target.display_id())
    ));

    let mpv_logger = Arc::new(
        Logger::new_named(&paths.logs_dir, "mpv.log")
            .map_err(|e| format!("Failed opening mpv.log: {e}"))?
            .with_optional_console_echo(debug_mode.then_some("[mpv]")),
    );

    let mut child = Command::new(&mpv_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to launch mpv ({}): {e}", mpv_bin.display()))?;

    let mut mpv_readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        mpv_readers.push(pipe_mpv_stream_to_logger(
            stdout,
            Arc::clone(&mpv_logger),
            "stdout",
            debug_mode,
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        mpv_readers.push(pipe_mpv_stream_to_logger(
            stderr, mpv_logger, "stderr", debug_mode,
        ));
    }

    let _status_monitor = if debug_mode && !endpoints.status_url.is_empty() {
        Some(StatusMonitorGuard::start(
            endpoints.status_url.clone(),
            Arc::clone(logger),
        ))
    } else {
        None
    };

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for mpv exit: {e}"))?;
    drop(_status_monitor);

    for reader in mpv_readers {
        let _ = reader.join();
    }

    logger.info(&format!(
        "mpv exited with status {status} (code={:?})",
        status.code()
    ));

    if let Some(tailer) = engine_tailer {
        tailer.stop();
    }
    Ok(())
}

fn create_launcher_logger(paths: &AppPaths, debug_mode: bool) -> Result<Arc<Logger>, String> {
    let logger = Logger::new(&paths.logs_dir)
        .map_err(|e| format!("Logger error: {e}"))?
        .with_optional_console_echo(debug_mode.then_some("[launcher]"));
    Ok(Arc::new(logger))
}

fn run(opts: &CliOptions, debug_mode: bool) -> Result<(), String> {
    if matches!(opts.action, CliAction::Version) {
        println!("{APP_NAME} {APP_VERSION}");
        return Ok(());
    }

    if let CliAction::ExtractMpvArchive {
        archive,
        expected_sha256,
        dest,
    } = &opts.action
    {
        mpv_download::extract_verified_archive(archive, expected_sha256, dest)
            .map_err(|e| format!("Failed to extract verified mpv archive: {e}"))?;
        return Ok(());
    }

    let (exe_path, exe_dir) = current_exe_and_dir()?;

    match &opts.action {
        CliAction::Diagnose => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let outpace_override = env::var_os("SWARMPLAY_OUTPACE_BIN")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mpv_override = env::var_os("SWARMPLAY_MPV_BIN")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let ctx = DiagnoseContext {
                exe_path: &exe_path,
                exe_dir: &exe_dir,
                paths: &paths,
                config: &config,
                outpace_bin_override: outpace_override.as_deref(),
                mpv_bin_override: mpv_override.as_deref(),
                https_probe_url_override: None,
                https_agent_override: None,
                #[cfg(windows)]
                hkcu_subkey_override: None,
            };
            let report = diagnose::run_diagnostics(&ctx);
            print!("{}", report.render());
            let _ = io::stdout().flush();
            if report.is_ok() {
                Ok(())
            } else {
                Err(format!(
                    "Diagnostics found {} issue(s)",
                    report.issues.len()
                ))
            }
        }
        CliAction::CollectLogs { dest_dir } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let outpace_override = env::var_os("SWARMPLAY_OUTPACE_BIN")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mpv_override = env::var_os("SWARMPLAY_MPV_BIN")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let ctx = DiagnoseContext {
                exe_path: &exe_path,
                exe_dir: &exe_dir,
                paths: &paths,
                config: &config,
                outpace_bin_override: outpace_override.as_deref(),
                mpv_bin_override: mpv_override.as_deref(),
                https_probe_url_override: None,
                https_agent_override: None,
                #[cfg(windows)]
                hkcu_subkey_override: None,
            };
            let zip_path = collect_logs::collect_logs_bundle(dest_dir, &ctx, &paths.logs_dir)?;
            println!("Collected masked logs -> {}", zip_path.display());
            let _ = io::stdout().flush();
            Ok(())
        }
        CliAction::Register => {
            protocol::register(&exe_path).map_err(|e| format!("Failed to register: {e}"))
        }
        CliAction::Unregister => {
            protocol::unregister().map_err(|e| format!("Failed to unregister: {e}"))
        }
        CliAction::SuperviseEngine { port } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let logger = Logger::new(&paths.logs_dir).map_err(|e| format!("Logger error: {e}"))?;
            engine::run_supervisor(*port, &paths, &config, &logger)
                .map_err(|e| format!("Engine supervisor error: {e}"))
        }
        CliAction::FirstRun => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let logger = create_launcher_logger(&paths, debug_mode)?;
            handle_first_run(&exe_path, &exe_dir, &paths, &config, &logger)
        }
        CliAction::Play { raw_input } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let logger = create_launcher_logger(&paths, debug_mode)?;
            handle_play(raw_input, &exe_dir, &paths, &config, &logger, debug_mode)
        }
        CliAction::Version | CliAction::ExtractMpvArchive { .. } => unreachable!(),
    }
}

fn main() -> ExitCode {
    let debug_env = env_is_truthy("SWARMPLAY_DEBUG");
    let opts = match parse_cli_args(env::args().skip(1)) {
        Ok(opts) => opts,
        Err(err) => {
            if debug_env {
                console::prepare_console(true, false);
            }
            let masked = mask_sensitive(&err);
            eprintln!("{APP_NAME} error: {masked}");
            if !dialogs::dialogs_suppressed() {
                dialogs::show_error(&format!("{APP_NAME} Error"), &masked);
            }
            return ExitCode::FAILURE;
        }
    };

    let debug_mode = opts.debug || debug_env;
    let is_foreground_interactive =
        matches!(opts.action, CliAction::FirstRun | CliAction::Play { .. });
    let needs_console_attach = debug_mode
        || matches!(
            opts.action,
            CliAction::Version | CliAction::Diagnose | CliAction::CollectLogs { .. }
        );
    let alloc_console = debug_env && is_foreground_interactive && !dialogs::dialogs_suppressed();

    let wait_for_enter =
        if needs_console_attach && !matches!(opts.action, CliAction::SuperviseEngine { .. }) {
            console::prepare_console(true, alloc_console)
        } else {
            false
        };

    if debug_mode && is_foreground_interactive {
        println!(
            "[launcher] {APP_NAME} {APP_VERSION} debug session started (pid={})",
            std::process::id()
        );
        let _ = io::stdout().flush();
    }

    // Held for the whole lifetime of playback launchers and the engine supervisor so the
    // installer/uninstaller (`AppMutex` in swarmplay.iss) can ask the user to close Swarmplay
    // instead of failing on files locked by a running player or engine.
    let _running_marker = if matches!(
        opts.action,
        CliAction::Play { .. } | CliAction::SuperviseEngine { .. }
    ) {
        app_mutex::hold()
    } else {
        None
    };

    let exit_code = match run(&opts, debug_mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let masked = mask_sensitive(&err);
            eprintln!("{APP_NAME} error: {masked}");
            let is_headless = matches!(
                opts.action,
                CliAction::Version
                    | CliAction::Diagnose
                    | CliAction::CollectLogs { .. }
                    | CliAction::SuperviseEngine { .. }
                    | CliAction::ExtractMpvArchive { .. }
                    | CliAction::Register
                    | CliAction::Unregister
            );
            if !is_headless {
                dialogs::show_error(&format!("{APP_NAME} Error"), &masked);
            }
            ExitCode::FAILURE
        }
    };

    if wait_for_enter {
        wait_for_enter_before_close();
    }

    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_all_supported_modes() {
        assert_eq!(
            parse_cli_args(Vec::<&str>::new()).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::FirstRun
            }
        );
        assert_eq!(
            parse_cli_args(["--debug"]).unwrap(),
            CliOptions {
                debug: true,
                action: CliAction::FirstRun
            }
        );
        assert_eq!(
            parse_cli_args(["--version"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::Version
            }
        );
        assert_eq!(
            parse_cli_args(["--diagnose"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::Diagnose
            }
        );
        assert_eq!(
            parse_cli_args(["--collect-logs", r"C:\sandbox-out"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::CollectLogs {
                    dest_dir: PathBuf::from(r"C:\sandbox-out")
                }
            }
        );
        assert_eq!(
            parse_cli_args(["-V"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::Version
            }
        );
        assert_eq!(
            parse_cli_args(["--register"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::Register
            }
        );
        assert_eq!(
            parse_cli_args(["--unregister"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::Unregister
            }
        );
        assert_eq!(
            parse_cli_args(["--supervise-engine", "--port", "16878"]).unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::SuperviseEngine { port: 16878 }
            }
        );
        assert_eq!(
            parse_cli_args([
                "--extract-mpv-archive",
                "mpv.7z",
                "--expected-sha256",
                "abcd",
                "--dest",
                "out"
            ])
            .unwrap(),
            CliOptions {
                debug: false,
                action: CliAction::ExtractMpvArchive {
                    archive: PathBuf::from("mpv.7z"),
                    expected_sha256: "abcd".to_owned(),
                    dest: PathBuf::from("out"),
                }
            }
        );
        assert_eq!(
            parse_cli_args([
                "--debug",
                "acestream://0123456789abcdef0123456789abcdef01234567"
            ])
            .unwrap(),
            CliOptions {
                debug: true,
                action: CliAction::Play {
                    raw_input: "acestream://0123456789abcdef0123456789abcdef01234567".to_owned(),
                }
            }
        );
    }

    #[test]
    fn cli_rejects_invalid_flags_or_zero_port() {
        assert!(parse_cli_args(["--unknown"]).is_err());
        assert!(parse_cli_args(["--supervise-engine", "--port", "0"]).is_err());
        assert!(parse_cli_args(["one", "two"]).is_err());
    }

    #[test]
    fn compat_lease_parser_handles_success_and_error() {
        let ok_json = r#"{"response":{"playback_url":"http://127.0.0.1:16878/ace/r/1/2","stat_url":"http://127.0.0.1:16878/ace/stat/1/2"},"error":null}"#;
        assert_eq!(
            parse_compat_lease_json(ok_json).unwrap(),
            Some((
                "http://127.0.0.1:16878/ace/r/1/2".to_owned(),
                "http://127.0.0.1:16878/ace/stat/1/2".to_owned()
            ))
        );

        let err_json = r#"{"response":null,"error":"stream metadata unavailable"}"#;
        assert_eq!(
            parse_compat_lease_json(err_json).unwrap_err(),
            "stream metadata unavailable"
        );
    }
}
