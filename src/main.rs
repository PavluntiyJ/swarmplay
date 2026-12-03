#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![warn(clippy::undocumented_unsafe_blocks)]

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use swarmplay::collect_logs;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::diagnose::{self, DiagnoseContext};
use swarmplay::dialogs;
use swarmplay::engine::{self, SessionGuard};
use swarmplay::engine::{EngineApi, OutpaceApi};
use swarmplay::http::{HttpTimeouts, build_loopback_agent};
use swarmplay::i18n;
use swarmplay::input::{self, mask_sensitive};
use swarmplay::logging::{LogTailer, Logger, pipe_mpv_stream_to_logger};
use swarmplay::mpv_download;
use swarmplay::player;
use swarmplay::player::single_window::{self, HandoffOutcome, SwitchRequest};
use swarmplay::protocol::{self, RegistrationStatus};
use swarmplay::update_check;
use swarmplay::{APP_NAME, APP_VERSION, RELEASES_URL};

const DEFAULT_PREBUFFER_MS: u64 = 30_000;
const STATUS_POLL_TIMEOUT: Duration = Duration::from_millis(600);
const IPC_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
const ISOLATED_ENGINE_STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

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
    /// No link given (Start menu shortcut, double click): open or focus the player window.
    OpenWindow,
    Play {
        raw_input: String,
    },
    /// Validates a link exactly like `Play` without starting anything (used by the player's
    /// paste / drag-and-drop handling to show errors in the overlay).
    CheckLink {
        raw_input: String,
    },
    /// Player menu helpers (headless; print one line for the overlay script).
    LinkStatus,
    CheckUpdates,
    OpenLogs,
    OpenReleases,
}

fn parse_cli_args<I, S>(args: I) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    // `--debug` only counts before the command, never in the middle of its arguments (a link
    // or a path given as `--debug` must not be dropped).
    let mut debug = false;
    let mut rest: Vec<String> = Vec::new();
    for item in args {
        let s = item.as_ref();
        if rest.is_empty() && s == "--debug" {
            debug = true;
        } else {
            rest.push(s.to_owned());
        }
    }

    let action = if rest.is_empty() {
        CliAction::OpenWindow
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
            "--link-status" if rest.len() == 1 => CliAction::LinkStatus,
            "--check-updates" if rest.len() == 1 => CliAction::CheckUpdates,
            "--open-logs" if rest.len() == 1 => CliAction::OpenLogs,
            "--open-releases" if rest.len() == 1 => CliAction::OpenReleases,
            "--check-link" => {
                if rest.len() == 2 {
                    CliAction::CheckLink {
                        raw_input: rest[1].clone(),
                    }
                } else {
                    return Err("usage: swarmplay --check-link <LINK>".to_owned());
                }
            }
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
        // SAFETY: `GetStdHandle` only queries standard output handle metadata.
        let handle: HANDLE = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `handle` is non-null and not `INVALID_HANDLE_VALUE`.
        unsafe { GetFileType(handle) != FILE_TYPE_UNKNOWN }
    }

    /// Attaches to the parent terminal console if present; returns `true` only if a brand-new
    /// console window was allocated via `AllocConsole` (e.g. `SWARMPLAY_DEBUG=1` from a browser).
    pub fn prepare_console(attach_parent: bool, alloc_if_missing: bool) -> bool {
        if has_valid_stdout() {
            return false;
        }
        if attach_parent {
            // SAFETY: `AttachConsole(ATTACH_PARENT_PROCESS)` has no pointer preconditions.
            let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
            if attached != 0 {
                // SAFETY: `SetConsoleOutputCP(CP_UTF8)` has no pointer or lifetime preconditions.
                unsafe {
                    let _ = SetConsoleOutputCP(CP_UTF8);
                }
                return false;
            }
        }
        if alloc_if_missing {
            // SAFETY: `AllocConsole` takes no arguments and allocates a console for debug output.
            let allocated = unsafe { AllocConsole() };
            if allocated != 0 {
                // SAFETY: `SetConsoleOutputCP(CP_UTF8)` has no pointer or lifetime preconditions.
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
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    /// Must match `AppMutex` in packaging/windows/swarmplay.iss.
    pub const NAME: &str = "SwarmplayRunningMutex";

    pub struct Marker(#[allow(dead_code)] OwnedHandle);

    pub fn hold() -> Option<Marker> {
        let wide: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; no security
        // attributes and no initial ownership are requested (the mutex is only a presence flag).
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a non-null kernel mutex handle returned by `CreateMutexW` and
        // owned exclusively by this `OwnedHandle`.
        Some(Marker(unsafe { OwnedHandle::from_raw_handle(handle) }))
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

struct StatusMonitorGuard {
    stop_flag: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StatusMonitorGuard {
    fn start(status_url: String, logger: Arc<Logger>) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop_flag);
        let handle = thread::spawn(move || {
            let agent = build_loopback_agent(HttpTimeouts::download(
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
                        let code = resp.status().as_u16();
                        let body = resp.into_body().read_to_string().unwrap_or_default();
                        format!("HTTP {code}: {}", body.trim())
                    }
                    Err(err) => format!("transport error: {err}"),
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

fn ensure_mpv_ready(
    exe_dir: &Path,
    paths: &AppPaths,
    logger: &Logger,
) -> Result<player::MpvProgram, String> {
    match player::resolve_mpv(exe_dir, &paths.data_dir) {
        Ok(program) => {
            logger.debug(&format!("Resolved mpv: {}", program.describe()));
            Ok(program)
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
                    .map(player::MpvProgram::Native)
                    .map_err(|dl_err| match dl_err {
                        mpv_download::DownloadError::Cancelled => i18n::USER_CANCELLED.to_owned(),
                        other => format!("{}: {other}", i18n::error_prefix::MPV_PREPARE),
                    })
            }
            #[cfg(not(windows))]
            {
                logger.warn(&format!("mpv not found: {err}"));
                #[cfg(target_os = "macos")]
                let hint = "Please install mpv.".to_owned();
                #[cfg(not(target_os = "macos"))]
                let hint = player::install_hint::mpv_install_hint();
                Err(format!("{}\n\n{hint}", i18n::error_prefix::MPV_MISSING))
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

/// `true` for the installer build: Inno Setup places `unins000.exe` next to `swarmplay.exe`.
/// The installer's checkbox owns the first link-handling choice there, so the portable
/// first-run question is skipped.
fn is_installed_build(exe_dir: &Path) -> bool {
    exe_dir.join("unins000.exe").is_file()
}

/// Portable first run: verified mpv download (Windows) and one clear link-handling question.
/// Runs once per data directory; later changes go through the player menu ("Link handling").
fn portable_first_run(
    exe_path: &Path,
    exe_dir: &Path,
    paths: &AppPaths,
    logger: &Logger,
) -> Result<(), String> {
    let marker = paths.data_dir.join("first-run-complete");
    if is_installed_build(exe_dir) || marker.is_file() {
        return Ok(());
    }
    logger.info("Portable first run: preparing mpv and asking about link handling");

    // Before the link question: turning link handling on is pointless without a player
    // (Windows downloads it here; elsewhere the user gets the install command).
    ensure_mpv_ready(exe_dir, paths, logger)?;

    if matches!(
        protocol::registration_status(),
        Ok(RegistrationStatus::NotRegistered | RegistrationStatus::Other { .. })
    ) {
        let (question, accept, decline) = i18n::register_links_question(i18n::ui_language());
        let answer = dialogs::ask_answer(APP_NAME, question, accept, decline);
        logger.info(&format!("First-run link handling choice: {answer:?}"));
        match answer {
            dialogs::Answer::Accepted => {
                protocol::register(&protocol::handler_executable(exe_path))
                    .map_err(|e| format!("{}: {e}", i18n::error_prefix::LINK_HANDLING))?;
            }
            dialogs::Answer::Declined => {}
            // Nobody saw the question (no dialog tool or display): ask again next time
            // instead of recording a "no" the user never gave.
            dialogs::Answer::NoDialog => {
                logger.warn(
                    "No dialog could be shown (install zenity or kdialog); \
                     link handling stays off and the question is asked again next start",
                );
                return Ok(());
            }
        }
    }

    paths
        .ensure_dirs()
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::DIRECTORIES))?;
    fs::write(&marker, b"1\n").map_err(|e| format!("Failed to record first run: {e}"))?;
    Ok(())
}

/// No link given: focus the open single-window player, or open a new player window that
/// waits for a link (paste with Ctrl+V or drag-and-drop; see swarmplay_status.lua).
fn handle_open_window(
    exe_path: &Path,
    exe_dir: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Arc<Logger>,
    debug_mode: bool,
) -> Result<(), String> {
    let ipc_endpoint = (!config.multi_window).then(|| single_window::ipc_endpoint(&paths.data_dir));
    if let Some(endpoint) = &ipc_endpoint {
        match single_window::existing_window_pid(endpoint, IPC_HANDOFF_TIMEOUT) {
            Ok(Some(pid)) => {
                let focused = single_window::bring_window_to_front(pid);
                logger.info(&format!(
                    "Swarmplay window already open; brought to front: {focused}"
                ));
                return Ok(());
            }
            Ok(None) => {}
            Err(err) => logger.warn(&format!("Could not query the open window: {err}")),
        }
    }

    portable_first_run(exe_path, exe_dir, paths, logger)?;

    let mpv_bin = ensure_mpv_ready(exe_dir, paths, logger)?;
    let mpv_config_dir = resolve_mpv_config_dir_or_err(exe_dir, logger)?;
    paths
        .ensure_dirs()
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::DIRECTORIES))?;
    // Counts as a viewer, so an engine started by a link handed to this window stays alive.
    let _session_guard = SessionGuard::acquire(&paths.sessions_dir)
        .map_err(|e| format!("Failed to acquire playback session lock: {e}"))?;

    // Taken after the first-run dialog (never hold it across a dialog), so check again.
    let start_lock = ipc_endpoint
        .is_some()
        .then(|| lock_window_start(paths, logger))
        .flatten();
    if ipc_endpoint.is_some()
        && let Ok(Some(pid)) = single_window::existing_window_pid(
            &single_window::ipc_endpoint(&paths.data_dir),
            IPC_HANDOFF_TIMEOUT,
        )
    {
        let focused = single_window::bring_window_to_front(pid);
        logger.info(&format!(
            "Swarmplay window opened meanwhile; brought to front: {focused}"
        ));
        return Ok(());
    }

    let mut args = player::build_idle_mpv_args(&mpv_config_dir, debug_mode);
    let start_lock =
        prepare_new_window_ipc(ipc_endpoint.is_some(), start_lock, paths, logger, &mut args)?;
    logger.info("Opening the Swarmplay window (waiting for a link)");
    run_player_window(
        &mpv_bin,
        &mpv_config_dir,
        &args,
        exe_path,
        paths,
        logger,
        debug_mode,
        None,
        start_lock,
    )
}

/// Link-handling state for the player menu: `on` (this copy), `off`, `other-copy` (another
/// Swarmplay install), `other-app`, or `unsupported`.
fn link_status(exe_path: &Path) -> &'static str {
    match protocol::registration_status() {
        Ok(RegistrationStatus::Swarmplay { command }) => {
            if protocol::command_launches(&command, &protocol::handler_executable(exe_path)) {
                "on"
            } else {
                "other-copy"
            }
        }
        Ok(RegistrationStatus::Other { .. }) => "other-app",
        Ok(RegistrationStatus::NotRegistered) => "off",
        Ok(RegistrationStatus::UnsupportedPlatform) | Err(_) => "unsupported",
    }
}

fn open_folder(path: &Path) {
    #[cfg(windows)]
    {
        let _ = Command::new("explorer.exe").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
}

fn resolve_mpv_config_dir_or_err(exe_dir: &Path, logger: &Logger) -> Result<PathBuf, String> {
    let dir = player::resolve_mpv_config_dir(exe_dir).ok_or_else(|| {
        "Swarmplay mpv-config directory could not be located next to the executable.".to_owned()
    })?;
    logger.debug(&format!("Resolved mpv-config directory: {}", dir.display()));
    Ok(dir)
}

/// Starts mpv with `args`, pipes its output into `mpv.log`, and waits for the window to close.
/// The overlay script reaches the launcher (paste, drag-and-drop, menu) through the
/// `SWARMPLAY_LAUNCHER` / `SWARMPLAY_UI_LANG` / `SWARMPLAY_VERSION` environment variables.
/// How long a new single-window player gets to open its IPC socket before other launchers may
/// look for it again.
const WINDOW_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Single-window mode: held from "is a window open?" until the new window answers on IPC, so
/// two links opened at the same moment end up in one window instead of two.
struct WindowStartLock {
    _lock: engine::EngineLock,
    endpoint: String,
}

fn lock_window_start(paths: &AppPaths, logger: &Logger) -> Option<engine::EngineLock> {
    match engine::EngineLock::acquire(&paths.data_dir.join("window.lock")) {
        Ok(lock) => Some(lock),
        Err(err) => {
            logger.warn(&format!("Could not take window.lock: {err}"));
            None
        }
    }
}

/// Single-window mode: a fresh IPC endpoint for the window about to start, added to `args`.
/// Returns the start lock bound to that endpoint (see [`WindowStartLock`]).
fn prepare_new_window_ipc(
    single_window_mode: bool,
    lock: Option<engine::EngineLock>,
    paths: &AppPaths,
    logger: &Logger,
    args: &mut Vec<String>,
) -> Result<Option<WindowStartLock>, String> {
    if !single_window_mode {
        return Ok(None);
    }
    let endpoint = single_window::new_ipc_endpoint(&paths.data_dir, &|m| logger.debug(m))
        .map_err(|e| format!("Failed to prepare the player IPC endpoint: {e}"))?;
    single_window::insert_before_separator(args, single_window::ipc_server_arg(&endpoint));
    Ok(lock.map(|lock| WindowStartLock {
        _lock: lock,
        endpoint,
    }))
}

/// Waits until the new player is ready to receive a link (or exits, or the timeout passes).
///
/// Answering on IPC is not enough: mpv opens its IPC server before the player script has
/// registered its handlers, and a link handed over in that gap would be lost. The script
/// publishes `user-data/swarmplay/ready` when it is done (see `single_window::Readiness`). An
/// mpv without `user-data` counts as ready once it answers; a script that never becomes ready
/// only delays the release of `window.lock` until the timeout.
fn wait_for_window_ipc(endpoint: &str, child: &mut std::process::Child) {
    let deadline = Instant::now() + WINDOW_START_TIMEOUT;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        // Short slices, so an early exit of the player is noticed.
        if single_window::wait_for_ready(endpoint, Duration::from_millis(500))
            .is_some_and(single_window::Readiness::is_final)
        {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// mpv's JSON IPC endpoint used by this launcher while the window runs: the status relay
/// (`player::status_relay`) and, for Flatpak mpv, the launcher bridge connect to it.
struct PlayerIpc {
    endpoint: String,
    /// A socket created only for this window (removed when it closes).
    own_socket: Option<PathBuf>,
}

impl Drop for PlayerIpc {
    fn drop(&mut self) {
        if let Some(path) = self.own_socket.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Reuses the single-window IPC endpoint in `args` (mpv serves several clients) or adds a
/// private one.
fn ensure_player_ipc(
    paths: &AppPaths,
    logger: &Logger,
    args: &mut Vec<String>,
) -> Result<PlayerIpc, String> {
    if let Some(existing) = args
        .iter()
        .find_map(|a| a.strip_prefix("--input-ipc-server="))
    {
        return Ok(PlayerIpc {
            endpoint: existing.to_owned(),
            own_socket: None,
        });
    }
    // Unix: in the data directory (private, 0700, shared with a Flatpak sandbox) or, when that
    // path is too long for sun_path, in a short private fallback directory.
    let endpoint = single_window::private_ipc_endpoint(&paths.data_dir, &|m| logger.debug(m))
        .map_err(|e| format!("Failed to prepare the player IPC endpoint: {e}"))?;
    single_window::insert_before_separator(args, single_window::ipc_server_arg(&endpoint));
    Ok(PlayerIpc {
        own_socket: (!cfg!(windows)).then(|| PathBuf::from(&endpoint)),
        endpoint,
    })
}

/// Flatpak mpv: the player script's launcher actions come back to this process (see
/// `player::launcher_bridge`) instead of running inside the sandbox. Adds the script option
/// and starts the bridge on the window's IPC endpoint.
#[cfg(all(unix, not(target_os = "macos")))]
fn start_launcher_bridge(
    mpv_bin: &player::MpvProgram,
    ipc: &PlayerIpc,
    args: &mut Vec<String>,
    exe_path: &Path,
    logger: &Arc<Logger>,
) -> Option<player::launcher_bridge::LauncherBridge> {
    if !matches!(mpv_bin, player::MpvProgram::Flatpak { .. }) {
        return None;
    }
    single_window::insert_before_separator(
        args,
        player::launcher_bridge::SCRIPT_OPT_ARG.to_owned(),
    );
    Some(player::launcher_bridge::LauncherBridge::start(
        ipc.endpoint.clone(),
        exe_path.to_owned(),
        Arc::clone(logger),
    ))
}

#[allow(clippy::too_many_arguments)]
fn run_player_window(
    mpv_bin: &player::MpvProgram,
    mpv_config_dir: &Path,
    args: &[String],
    exe_path: &Path,
    paths: &AppPaths,
    logger: &Arc<Logger>,
    debug_mode: bool,
    status_url: Option<&str>,
    start_lock: Option<WindowStartLock>,
) -> Result<(), String> {
    let mut args = args.to_vec();
    // Restore the remembered volume and mute on the command line, so they apply before any audio.
    let audio_state_file = player::audio_state::state_file(&paths.data_dir);
    for arg in
        player::audio_state::AudioState::load(&audio_state_file, &|m| logger.debug(m)).mpv_args()
    {
        single_window::insert_before_separator(&mut args, arg);
    }
    let ipc = ensure_player_ipc(paths, logger, &mut args)?;
    // Started before mpv: it connects once the window's IPC endpoint exists.
    #[cfg(all(unix, not(target_os = "macos")))]
    let launcher_bridge = start_launcher_bridge(mpv_bin, &ipc, &mut args, exe_path, logger);
    single_window::insert_before_separator(
        &mut args,
        player::status_relay::SCRIPT_OPT_ARG.to_owned(),
    );
    let status_relay = player::status_relay::StatusRelay::start(
        ipc.endpoint.clone(),
        Arc::clone(logger),
        paths.engine_state_file.clone(),
    );
    logger.debug(&format!("mpv args: {}", args.join(" ")));
    let mpv_logger = Arc::new(
        Logger::new_named(&paths.logs_dir, "mpv.log")
            .map_err(|e| format!("Failed opening mpv.log: {e}"))?
            .with_optional_console_echo(debug_mode.then_some("[mpv]")),
    );

    let envs = [
        ("SWARMPLAY_LAUNCHER", exe_path.as_os_str().to_owned()),
        ("SWARMPLAY_UI_LANG", i18n::ui_language().code().into()),
        ("SWARMPLAY_VERSION", APP_VERSION.into()),
        (
            player::audio_state::ENV_VAR,
            audio_state_file.into_os_string(),
        ),
    ];
    let mut cmd = mpv_bin
        .command(&paths.data_dir, &paths.config_dir, mpv_config_dir, &envs)
        .map_err(|e| format!("Failed to prepare mpv: {e}"))?;
    // No orphan mpv if the launcher crashes or is killed (called on the main thread). SIGKILL,
    // not SIGTERM: mpv's graceful quit can hang while a stream is still opening.
    engine::process::kill_with_parent(&mut cmd);
    let mut child = cmd
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "{} ({}): {e}",
                i18n::error_prefix::MPV_LAUNCH,
                mpv_bin.describe()
            )
        })?;
    // Windows: mpv dies with this launcher (Job Object); Linux uses PR_SET_PDEATHSIG above.
    let _death_guard = match engine::process::bind_child_to_parent(&child) {
        Ok(guard) => Some(guard),
        Err(err) => {
            logger.warn(&format!(
                "Could not bind mpv to the launcher's lifetime: {err}"
            ));
            None
        }
    };
    // Swarmplay icon on mpv's window and taskbar button (Windows) while mpv runs.
    let window_icon = player::window_icon::WindowIconGuard::start(child.id());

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

    let status_monitor = match status_url {
        Some(url) if debug_mode && !url.is_empty() => Some(StatusMonitorGuard::start(
            url.to_owned(),
            Arc::clone(logger),
        )),
        _ => None,
    };

    if let Some(lock) = start_lock {
        wait_for_window_ipc(&lock.endpoint, &mut child);
        drop(lock);
    }

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for mpv exit: {e}"))?;
    drop(window_icon);
    drop(status_monitor);
    drop(status_relay);
    #[cfg(all(unix, not(target_os = "macos")))]
    drop(launcher_bridge);
    drop(ipc);
    join_mpv_readers(mpv_readers, logger);
    logger.info(&format!(
        "mpv exited with status {status} (code={:?})",
        status.code()
    ));
    Ok(())
}

/// How long the mpv log readers may still drain mpv's output after mpv exited.
const MPV_READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

/// Waits for the mpv stdout/stderr readers to reach EOF, but not forever: a process mpv
/// started that is still running may hold a copy of the pipes. Such a process must never
/// keep this launcher (and its session lock, and so the shared engine) alive; the readers
/// left behind end with the process.
fn join_mpv_readers(readers: Vec<thread::JoinHandle<()>>, logger: &Logger) {
    let deadline = Instant::now() + MPV_READER_DRAIN_TIMEOUT;
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let open = readers.iter().filter(|r| !r.is_finished()).count();
    if open > 0 {
        logger.warn(&format!(
            "{open} mpv output pipe(s) still open after mpv exited (held by another \
             process); not waiting for them"
        ));
    }
    for reader in readers.into_iter().filter(|r| r.is_finished()) {
        let _ = reader.join();
    }
}

fn start_isolated_local_engine(
    paths: &AppPaths,
    config: &AppConfig,
    data_dir: &engine::IsolatedDataDir,
    logger: &Logger,
) -> Result<(u16, engine::ManagedChild), String> {
    let bin = engine::resolve_outpace_binary()
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::ENGINE_START))?;
    let port = engine::select_loopback_port(0).map_err(|e| {
        format!(
            "{}: failed to select loopback port: {e}",
            i18n::error_prefix::ENGINE_START
        )
    })?;
    let mut cmd = engine::process::build_isolated_local_transport_outpace_command(
        &bin,
        port,
        paths,
        config,
        data_dir.path(),
    );
    // Own log file: the shared engine may be writing `outpace.log` at the same time.
    let mut child = match Logger::new_named(&paths.logs_dir, "outpace-local.log") {
        Ok(outpace_logger) => {
            engine::ManagedChild::spawn_logged(&mut cmd, Arc::new(outpace_logger))
        }
        Err(err) => {
            logger.warn(&format!(
                "Could not open outpace-local.log ({err}); spawning without child pipe logging"
            ));
            engine::ManagedChild::spawn(&mut cmd)
        }
    }
    .map_err(|e| {
        format!(
            "{}: failed to spawn isolated Outpace engine: {e}",
            i18n::error_prefix::ENGINE_START
        )
    })?;

    logger.info(&format!(
        "Spawned isolated Outpace engine (pid={}) on 127.0.0.1:{port}",
        child.id()
    ));

    let started = Instant::now();
    match engine::wait_for_child_healthz(&mut child, port, ISOLATED_ENGINE_STARTUP_TIMEOUT) {
        Ok(detail) => {
            logger.debug(&format!(
                "Isolated Outpace /healthz passed in {}ms ({detail})",
                started.elapsed().as_millis()
            ));
            Ok((port, child))
        }
        Err(engine::EngineError::PrematureExit { status }) => Err(format!(
            "{}: isolated Outpace exited prematurely (status={status:?})",
            i18n::error_prefix::ENGINE_START
        )),
        Err(engine::EngineError::StartupTimeout { .. }) => Err(format!(
            "{}: isolated Outpace timed out on 127.0.0.1:{port}/healthz",
            i18n::error_prefix::ENGINE_START
        )),
        Err(err) => Err(format!("{}: {err}", i18n::error_prefix::ENGINE_START)),
    }
}

fn guard_isolated_handoff(
    endpoint: &str,
    isolated_port: u16,
    isolated_child: &mut engine::ManagedChild,
    session_over: &AtomicBool,
    logger: &Logger,
) {
    let prefix = format!("http://127.0.0.1:{isolated_port}/");
    match single_window::watch_stream_prefix(endpoint, &prefix, Duration::from_secs(2), || {
        session_over.load(Ordering::Acquire) || !matches!(isolated_child.try_wait(), Ok(None))
    }) {
        single_window::WatchStop::Aborted => {
            logger.info("Isolated Outpace engine exited during handoff");
        }
        single_window::WatchStop::WindowClosed => {
            logger.info("Swarmplay window closed; stopping isolated Outpace engine");
        }
        single_window::WatchStop::SwitchedAway => {
            logger.info(
                "Swarmplay window switched away from local .acelive stream; stopping isolated Outpace engine",
            );
        }
        single_window::WatchStop::ConnectFailed(err) => {
            logger.debug(&format!(
                "Isolated handoff IPC watch unavailable ({err}); falling back to poll"
            ));
            for _ in 0..4 {
                if session_over.load(Ordering::Acquire)
                    || !matches!(isolated_child.try_wait(), Ok(None))
                {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
            loop {
                if session_over.load(Ordering::Acquire) {
                    return;
                }
                if !matches!(isolated_child.try_wait(), Ok(None)) {
                    logger.info("Isolated Outpace engine exited during handoff");
                    return;
                }
                match single_window::current_stream_url(endpoint, IPC_HANDOFF_TIMEOUT) {
                    Ok(None) => {
                        logger.info("Swarmplay window closed; stopping isolated Outpace engine");
                        return;
                    }
                    Ok(Some(url)) if !url.starts_with(&prefix) => {
                        logger.info(
                            "Swarmplay window switched away from local .acelive stream; stopping isolated Outpace engine",
                        );
                        return;
                    }
                    Ok(Some(_)) => {}
                    Err(err) => {
                        logger.debug(&format!(
                            "Isolated handoff IPC poll failed ({err}); continuing to watch"
                        ));
                    }
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_player_for_endpoints(
    mpv_bin: &player::MpvProgram,
    mpv_config_dir: &Path,
    exe_path: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Arc<Logger>,
    debug_mode: bool,
    endpoints: &engine::StreamEndpoints,
    health_url: &str,
    display_id: &str,
    single_window_mode: bool,
    start_lock: Option<engine::EngineLock>,
) -> Result<(), String> {
    let prebuffer_ms = config.prebuffer_ms.unwrap_or(DEFAULT_PREBUFFER_MS);
    let mut args = player::build_mpv_args_with_options(
        mpv_config_dir,
        &endpoints.stream_url,
        &endpoints.reopen_url,
        &endpoints.status_url,
        health_url,
        endpoints.api_mode.as_str(),
        prebuffer_ms,
        debug_mode,
    );
    let start_lock =
        prepare_new_window_ipc(single_window_mode, start_lock, paths, logger, &mut args)?;
    logger.info(&format!(
        "Launching mpv ({}) for {}",
        mpv_bin.describe(),
        mask_sensitive(display_id)
    ));

    run_player_window(
        mpv_bin,
        mpv_config_dir,
        &args,
        exe_path,
        paths,
        logger,
        debug_mode,
        Some(&endpoints.status_url),
        start_lock,
    )
}

fn try_handoff_to_existing_window(
    ipc_endpoint: Option<&str>,
    endpoints: &engine::StreamEndpoints,
    health_url: &str,
    display_id: &str,
    logger: &Logger,
) -> Option<(Option<String>, Option<u32>)> {
    let endpoint = ipc_endpoint?;
    let request = SwitchRequest {
        stream_url: &endpoints.stream_url,
        status_url: &endpoints.status_url,
        reopen_url: &endpoints.reopen_url,
        health_url,
        api_mode: endpoints.api_mode.as_str(),
    };
    match single_window::try_handoff(endpoint, &request, IPC_HANDOFF_TIMEOUT) {
        Ok(HandoffOutcome::HandedOff {
            previous_path,
            mpv_pid,
        }) => {
            logger.info(&format!(
                "Replaced stream in existing Swarmplay window with {}",
                mask_sensitive(display_id)
            ));
            Some((previous_path, mpv_pid))
        }
        Ok(HandoffOutcome::NoWindow) => {
            logger.debug("No open Swarmplay window; starting a new player window");
            None
        }
        Err(err) => {
            logger.warn(&format!(
                "Could not reuse the open Swarmplay window ({err}); starting a new one"
            ));
            None
        }
    }
}

fn finish_handoff(
    close_api: Option<OutpaceApi>,
    previous_path: Option<&str>,
    new_stream_url: &str,
    mpv_pid: Option<u32>,
    logger: &Logger,
) {
    if let Some(api) = close_api
        && let Some(old_url) = api.closable_session_url(previous_path, new_stream_url)
    {
        match api.close_session(&old_url) {
            Ok(code) => logger.info(&format!("Closed previous engine session (HTTP {code})")),
            Err(err) => logger.warn(&format!("Failed to close previous engine session: {err}")),
        }
    }
    if let Some(pid) = mpv_pid {
        let focused = single_window::bring_window_to_front(pid);
        logger.debug(&format!("Brought existing window to front: {focused}"));
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_play_local_acelive(
    acelive_path: &Path,
    target: &input::PlaybackTarget,
    mpv_bin: &player::MpvProgram,
    mpv_config_dir: &Path,
    exe_path: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Arc<Logger>,
    debug_mode: bool,
) -> Result<(), String> {
    let _engine_tailer =
        debug_mode.then(|| LogTailer::start(paths.logs_dir.join("outpace-local.log"), "[engine]"));
    let transport = engine::LocalTransportServer::start(acelive_path)
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::ENGINE_START))?;
    // Declared before the engine child so it is dropped (removed) only after the child has
    // been stopped and waited for, on every return path.
    let isolated_data =
        engine::IsolatedDataDir::create(&engine::isolated_data_root(paths), std::process::id())
            .map_err(|e| {
                format!(
                    "{}: failed to create isolated engine data directory: {e}",
                    i18n::error_prefix::ENGINE_START
                )
            })?;
    let (isolated_port, mut isolated_child) =
        start_isolated_local_engine(paths, config, &isolated_data, logger)?;
    logger.info(&format!(
        "Isolated Outpace engine ready on 127.0.0.1:{isolated_port}"
    ));

    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("url", &transport.url());
    let forward = input::StreamSelector::Forward(ser.finish());
    let isolated_api = OutpaceApi::new(isolated_port);
    let endpoints = match isolated_api.open_stream(&forward, logger) {
        Ok(ep) => ep,
        Err(err) => {
            isolated_child.stop_gracefully();
            return Err(err);
        }
    };
    let health_url = isolated_api.health_url();

    // Lock first, then read the endpoint: a window that started meanwhile is found.
    let start_lock = (!config.multi_window)
        .then(|| lock_window_start(paths, logger))
        .flatten();
    let ipc_endpoint = (!config.multi_window).then(|| single_window::ipc_endpoint(&paths.data_dir));
    if let Some((previous_path, mpv_pid)) = try_handoff_to_existing_window(
        ipc_endpoint.as_deref(),
        &endpoints,
        &health_url,
        target.display_id(),
        logger,
    ) {
        // Release window.lock before guarding the handed-off session for its whole duration.
        drop(start_lock);
        let shared_api = engine::read_engine_state(&paths.engine_state_file)
            .ok()
            .flatten()
            .map(|state| OutpaceApi::new(state.port));
        finish_handoff(
            shared_api,
            previous_path.as_deref(),
            &endpoints.stream_url,
            mpv_pid,
            logger,
        );
        if let Some(endpoint) = ipc_endpoint.as_deref() {
            guard_isolated_handoff(
                endpoint,
                isolated_port,
                &mut isolated_child,
                &AtomicBool::new(false),
                logger,
            );
        }
        isolated_child.stop_gracefully();
        logger.info("Stopped isolated Outpace engine");
        drop(transport);
        return Ok(());
    }

    // Cold start: the player call blocks until the window closes, so a guard thread watches
    // the window meanwhile, like the hand-off guardian. It stops the isolated engine and drops
    // the transport server once the window moves to other content or the engine dies.
    // Multi-window mode has no IPC endpoint and stays unguarded.
    let transport = Mutex::new(Some(transport));
    let session_over = AtomicBool::new(false);
    let result = thread::scope(|scope| {
        if ipc_endpoint.is_some() {
            let transport = &transport;
            let session_over = &session_over;
            let isolated_child = &mut isolated_child;
            scope.spawn(move || {
                let Some(endpoint) = wait_for_cold_start_window(&paths.data_dir, session_over)
                else {
                    return;
                };
                guard_isolated_handoff(
                    &endpoint,
                    isolated_port,
                    isolated_child,
                    session_over,
                    logger,
                );
                if !session_over.load(Ordering::Acquire) {
                    isolated_child.stop_gracefully();
                    logger.info("Stopped isolated Outpace engine");
                    drop(transport.lock().ok().and_then(|mut t| t.take()));
                }
            });
        }
        let result = launch_player_for_endpoints(
            mpv_bin,
            mpv_config_dir,
            exe_path,
            paths,
            config,
            logger,
            debug_mode,
            &endpoints,
            &health_url,
            target.display_id(),
            ipc_endpoint.is_some(),
            start_lock,
        );
        // Ends the guard thread (the scope joins it) when the player exits.
        session_over.store(true, Ordering::Release);
        result
    });
    // No-op when the guard thread already stopped the engine.
    isolated_child.stop_gracefully();
    logger.info("Stopped isolated Outpace engine");
    drop(transport);
    result
}

const COLD_START_IPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Waits until the cold-started window answers on its IPC endpoint and returns that endpoint.
/// Returns `None` when the window never answers within `COLD_START_IPC_TIMEOUT` or when the
/// player exited first (`session_over`), so there is nothing to guard.
///
/// The endpoint is read again on every probe: on Windows each window gets a random pipe name
/// that is recorded in the data directory only when the window is prepared, so a name read
/// before the player started points at nothing.
fn wait_for_cold_start_window(data_dir: &Path, session_over: &AtomicBool) -> Option<String> {
    let deadline = Instant::now() + COLD_START_IPC_TIMEOUT;
    while !session_over.load(Ordering::Acquire) && Instant::now() < deadline {
        let endpoint = single_window::ipc_endpoint(data_dir);
        if matches!(
            single_window::existing_window_pid(&endpoint, Duration::from_millis(500)),
            Ok(Some(_))
        ) {
            return Some(endpoint);
        }
        thread::sleep(Duration::from_millis(100));
    }
    None
}

fn handle_play(
    raw_input: &str,
    exe_path: &Path,
    exe_dir: &Path,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Arc<Logger>,
    debug_mode: bool,
) -> Result<(), String> {
    let target = input::parse_playback_input(raw_input)
        .map_err(|err| format!("{}: {err}", i18n::error_prefix::INVALID_LINK))?;
    logger.info(&format!("Play request received: {}", target.raw_masked));
    logger.debug(&format!(
        "Parsed target id={}",
        mask_sensitive(target.display_id())
    ));

    let mpv_bin = ensure_mpv_ready(exe_dir, paths, logger)?;
    let mpv_config_dir = resolve_mpv_config_dir_or_err(exe_dir, logger)?;

    paths
        .ensure_dirs()
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::DIRECTORIES))?;
    let _session_guard = SessionGuard::acquire(&paths.sessions_dir)
        .map_err(|e| format!("Failed to acquire playback session lock: {e}"))?;

    if let Some(acelive_path) = target.selector.local_transport_file() {
        return handle_play_local_acelive(
            acelive_path,
            &target,
            &mpv_bin,
            &mpv_config_dir,
            exe_path,
            paths,
            config,
            logger,
            debug_mode,
        );
    }

    let _engine_tailer =
        debug_mode.then(|| LogTailer::start(paths.logs_dir.join("outpace.log"), "[engine]"));

    let engine_handle = engine::ensure_engine_running(paths, config, logger)
        .map_err(|e| format!("{}: {e}", i18n::error_prefix::ENGINE_START))?;
    logger.info(&format!(
        "Engine ready on 127.0.0.1:{} (reused={})",
        engine_handle.port, engine_handle.reused
    ));

    // All engine URLs come from the engine API (ADR 0006).
    let api = OutpaceApi::new(engine_handle.port);
    let endpoints = api.open_stream(&target.selector, logger)?;
    let health_url = api.health_url();

    // Lock first, then read the endpoint: a window that started meanwhile is found.
    let start_lock = (!config.multi_window)
        .then(|| lock_window_start(paths, logger))
        .flatten();
    let ipc_endpoint = (!config.multi_window).then(|| single_window::ipc_endpoint(&paths.data_dir));
    if let Some((previous_path, mpv_pid)) = try_handoff_to_existing_window(
        ipc_endpoint.as_deref(),
        &endpoints,
        &health_url,
        target.display_id(),
        logger,
    ) {
        finish_handoff(
            Some(api),
            previous_path.as_deref(),
            &endpoints.stream_url,
            mpv_pid,
            logger,
        );
        return Ok(());
    }

    launch_player_for_endpoints(
        &mpv_bin,
        &mpv_config_dir,
        exe_path,
        paths,
        config,
        logger,
        debug_mode,
        &endpoints,
        &health_url,
        target.display_id(),
        ipc_endpoint.is_some(),
        start_lock,
    )
}

fn create_launcher_logger(paths: &AppPaths, debug_mode: bool) -> Result<Arc<Logger>, String> {
    let logger = Logger::new(&paths.logs_dir)
        .map_err(|e| format!("Logger error: {e}"))?
        .with_optional_console_echo(debug_mode.then_some("[launcher]"));
    Ok(Arc::new(logger))
}

fn env_path_override(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn with_diagnose_context<T>(
    exe_path: &Path,
    exe_dir: &Path,
    f: impl FnOnce(&DiagnoseContext<'_>) -> T,
) -> Result<T, String> {
    let paths = AppPaths::resolve();
    let config =
        AppConfig::load(&paths).map_err(|e| format!("{}: {e}", i18n::error_prefix::CONFIG))?;
    let outpace_override = env_path_override("SWARMPLAY_OUTPACE_BIN");
    let mpv_override = env_path_override("SWARMPLAY_MPV_BIN");
    let ctx = DiagnoseContext {
        exe_path,
        exe_dir,
        paths: &paths,
        config: &config,
        outpace_bin_override: outpace_override.as_deref(),
        mpv_bin_override: mpv_override.as_deref(),
        https_probe_url_override: None,
        https_agent_override: None,
        skip_https_probe: env_is_truthy("SWARMPLAY_DIAGNOSE_SKIP_HTTPS"),
        #[cfg(windows)]
        hkcu_subkey_override: None,
    };
    Ok(f(&ctx))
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
            let report = with_diagnose_context(&exe_path, &exe_dir, diagnose::run_diagnostics)?;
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
            let zip_path = with_diagnose_context(&exe_path, &exe_dir, |ctx| {
                collect_logs::collect_logs_bundle(dest_dir, ctx, &ctx.paths.logs_dir)
            })??;
            println!("Collected masked logs -> {}", zip_path.display());
            let _ = io::stdout().flush();
            Ok(())
        }
        CliAction::Register => protocol::register(&protocol::handler_executable(&exe_path))
            .map_err(|e| format!("Failed to register: {e}")),
        CliAction::Unregister => {
            protocol::unregister().map_err(|e| format!("Failed to unregister: {e}"))
        }
        CliAction::SuperviseEngine { port } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths)
                .map_err(|e| format!("{}: {e}", i18n::error_prefix::CONFIG))?;
            // Own file: the supervisor outlives launchers, and two processes rotating one
            // file would lose lines.
            let logger = Logger::new_named(&paths.logs_dir, "supervisor.log")
                .map_err(|e| format!("Logger error: {e}"))?;
            engine::run_supervisor(*port, &paths, &config, &logger)
                .map_err(|e| format!("Engine supervisor error: {e}"))
        }
        CliAction::OpenWindow => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths)
                .map_err(|e| format!("{}: {e}", i18n::error_prefix::CONFIG))?;
            let logger = create_launcher_logger(&paths, debug_mode)?;
            handle_open_window(&exe_path, &exe_dir, &paths, &config, &logger, debug_mode)
        }
        CliAction::Play { raw_input } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths)
                .map_err(|e| format!("{}: {e}", i18n::error_prefix::CONFIG))?;
            let logger = create_launcher_logger(&paths, debug_mode)?;
            handle_play(
                raw_input, &exe_path, &exe_dir, &paths, &config, &logger, debug_mode,
            )
        }
        CliAction::CheckLink { raw_input } => match input::parse_playback_input(raw_input) {
            Ok(target) => {
                println!("ok {}", mask_sensitive(target.display_id()));
                Ok(())
            }
            Err(err) => {
                // One masked line for the overlay; the exit code tells the script it failed.
                println!(
                    "invalid {}",
                    mask_sensitive(&err.localized(i18n::ui_language()))
                );
                let _ = io::stdout().flush();
                Err("not a valid stream link".to_owned())
            }
        },
        CliAction::LinkStatus => {
            println!("{}", link_status(&exe_path));
            Ok(())
        }
        CliAction::CheckUpdates => {
            match update_check::check_for_update(APP_VERSION) {
                Ok(Some(notice)) => println!("update {}", notice.latest_version),
                Ok(None) => println!("latest"),
                Err(err) => println!("error {}", mask_sensitive(&err)),
            }
            Ok(())
        }
        CliAction::OpenLogs => {
            let paths = AppPaths::resolve();
            paths
                .ensure_dirs()
                .map_err(|e| format!("{}: {e}", i18n::error_prefix::DIRECTORIES))?;
            open_folder(&paths.logs_dir);
            Ok(())
        }
        CliAction::OpenReleases => {
            open_url_in_browser(RELEASES_URL);
            Ok(())
        }
        CliAction::Version | CliAction::ExtractMpvArchive { .. } => unreachable!(),
    }
}

fn main() -> ExitCode {
    let debug_env = env_is_truthy("SWARMPLAY_DEBUG");
    // `args_os` + lossy conversion: a non-UTF-8 argument (for example a pasted text cut in the
    // middle of a character) becomes U+FFFD, which link validation rejects with a normal error
    // instead of `env::args` panicking.
    let args = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned());
    let opts = match parse_cli_args(args) {
        Ok(opts) => opts,
        Err(err) => {
            if debug_env {
                console::prepare_console(true, false);
            }
            let masked = mask_sensitive(&err);
            eprintln!("{APP_NAME} error: {masked}");
            if !dialogs::dialogs_suppressed() {
                {
                    let lang = i18n::ui_language();
                    dialogs::show_error(&i18n::error_title(lang), &i18n::error_body(lang, &masked));
                }
            }
            return ExitCode::FAILURE;
        }
    };

    let debug_mode = opts.debug || debug_env;
    let is_foreground_interactive =
        matches!(opts.action, CliAction::OpenWindow | CliAction::Play { .. });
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
        CliAction::OpenWindow | CliAction::Play { .. } | CliAction::SuperviseEngine { .. }
    ) {
        app_mutex::hold()
    } else {
        None
    };

    let exit_code = match run(&opts, debug_mode) {
        Ok(()) => ExitCode::SUCCESS,
        // The user stopped it themself (Cancel in the mpv download window): no error dialog.
        Err(err) if err == i18n::USER_CANCELLED => {
            eprintln!("{APP_NAME}: {err}");
            ExitCode::FAILURE
        }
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
                    | CliAction::CheckLink { .. }
                    | CliAction::LinkStatus
                    | CliAction::CheckUpdates
                    | CliAction::OpenLogs
                    | CliAction::OpenReleases
            );
            if !is_headless {
                {
                    let lang = i18n::ui_language();
                    dialogs::show_error(&i18n::error_title(lang), &i18n::error_body(lang, &masked));
                }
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
                action: CliAction::OpenWindow
            }
        );
        assert_eq!(
            parse_cli_args(["--debug"]).unwrap(),
            CliOptions {
                debug: true,
                action: CliAction::OpenWindow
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
        assert!(parse_cli_args(["--collect-logs", "--debug", "out"]).is_err());
        assert_eq!(
            parse_cli_args(["--check-link", "--debug"]).unwrap().action,
            CliAction::CheckLink {
                raw_input: "--debug".to_owned()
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
    fn cli_parses_window_and_menu_helpers() {
        let action = |args: &[&str]| parse_cli_args(args.iter().copied()).unwrap().action;
        assert_eq!(action(&[]), CliAction::OpenWindow);
        assert_eq!(action(&["--link-status"]), CliAction::LinkStatus);
        assert_eq!(action(&["--check-updates"]), CliAction::CheckUpdates);
        assert_eq!(action(&["--open-logs"]), CliAction::OpenLogs);
        assert_eq!(action(&["--open-releases"]), CliAction::OpenReleases);
        assert_eq!(
            action(&["--check-link", "file:///x"]),
            CliAction::CheckLink {
                raw_input: "file:///x".to_owned()
            }
        );
        assert!(parse_cli_args(["--check-link"]).is_err());
        assert!(parse_cli_args(["--link-status", "extra"]).is_err());
    }

    #[test]
    fn cli_rejects_invalid_flags_or_zero_port() {
        assert!(parse_cli_args(["--unknown"]).is_err());
        assert!(parse_cli_args(["--supervise-engine", "--port", "0"]).is_err());
        assert!(parse_cli_args(["one", "two"]).is_err());
    }
}
