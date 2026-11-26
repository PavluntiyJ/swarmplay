#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use serde::Deserialize;
use swarmplay::config::{AppConfig, AppPaths};
use swarmplay::dialogs::{self, FirstRunAction};
use swarmplay::engine::{self, SessionGuard};
use swarmplay::input::{self, PlaybackRoute, PlaybackTarget, mask_sensitive};
use swarmplay::logging::Logger;
use swarmplay::mpv_download;
use swarmplay::player;
use swarmplay::protocol;
use swarmplay::update_check;
use swarmplay::{APP_NAME, APP_VERSION, RELEASES_URL};

const DOCS_URL: &str = "https://github.com/PavluntiyJ/swarmplay#readme";
const DEFAULT_PREBUFFER_MS: u64 = 30_000;
const COMPAT_LEASE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    Version,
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

fn parse_cli_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() {
        return Ok(CliAction::FirstRun);
    }

    match items[0].as_str() {
        "--version" | "-V" if items.len() == 1 => Ok(CliAction::Version),
        "--register" if items.len() == 1 => Ok(CliAction::Register),
        "--unregister" if items.len() == 1 => Ok(CliAction::Unregister),
        "--supervise-engine" => {
            if items.len() == 3 && items[1] == "--port" {
                let port: u16 = items[2]
                    .parse()
                    .map_err(|_| format!("invalid port for --supervise-engine: {}", items[2]))?;
                if port == 0 {
                    return Err("supervisor port must be non-zero".to_owned());
                }
                Ok(CliAction::SuperviseEngine { port })
            } else {
                Err("usage: swarmplay --supervise-engine --port <PORT>".to_owned())
            }
        }
        "--extract-mpv-archive" => parse_extract_args(&items[1..]),
        first if first.starts_with('-') => Err(format!("unknown option: {first}")),
        _ if items.len() == 1 => Ok(CliAction::Play {
            raw_input: items[0].clone(),
        }),
        _ => Err("expected a single acestream:// link or content ID".to_owned()),
    }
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
        } => Ok(StreamEndpoints {
            stream_url: format!("{base}{playback_path}"),
            status_url: format!("{base}{status_path}"),
            api_mode: "native",
        }),
        PlaybackRoute::Compat {
            playback_path,
            compat_json_path,
            ..
        } => {
            let lease_url = format!("{base}{compat_json_path}");
            let agent = ureq::AgentBuilder::new()
                .timeout(COMPAT_LEASE_TIMEOUT)
                .build();
            match agent.get(&lease_url).call() {
                Ok(resp) => match resp.into_string() {
                    Ok(body) => match parse_compat_lease_json(&body) {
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
                    },
                    Err(err) => {
                        logger.warn(&format!("failed reading compat lease body: {err}"));
                        Ok(StreamEndpoints {
                            stream_url: format!("{base}{playback_path}"),
                            status_url: String::new(),
                            api_mode: "compat",
                        })
                    }
                },
                Err(ureq::Error::Status(code, resp)) => {
                    let body = resp.into_string().unwrap_or_default();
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
        Ok(path) => Ok(path),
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

    let registered = protocol::is_registered().unwrap_or(false);
    if !registered {
        let should_register = dialogs::confirm_yes_no(
            APP_NAME,
            "Open Ace Stream links (acestream://) with Swarmplay?",
        );
        if should_register {
            protocol::register(exe_path).map_err(|e| format!("Failed to register handler: {e}"))?;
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
            dialogs::show_info(APP_NAME, "Registered acestream:// handler for this user.");
        }
        FirstRunAction::Unregister => {
            protocol::unregister().map_err(|e| format!("Failed to unregister handler: {e}"))?;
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
    logger: &Logger,
) -> Result<(), String> {
    let target = input::parse_playback_input(raw_input)
        .map_err(|err| format!("Invalid stream link: {err}"))?;
    logger.info(&format!("Play request received: {}", target.raw_masked));

    let mpv_bin = ensure_mpv_ready(exe_dir, paths, logger)?;
    let mpv_config_dir = player::resolve_mpv_config_dir(exe_dir).ok_or_else(|| {
        "Swarmplay mpv-config directory could not be located next to the executable.".to_owned()
    })?;

    paths
        .ensure_dirs()
        .map_err(|e| format!("Failed to prepare Swarmplay directories: {e}"))?;
    let _session_guard = SessionGuard::acquire(&paths.sessions_dir)
        .map_err(|e| format!("Failed to acquire playback session lock: {e}"))?;

    let engine_handle = engine::ensure_engine_running(paths, config, logger)
        .map_err(|e| format!("Failed to start local Outpace engine: {e}"))?;
    logger.info(&format!(
        "Engine ready on 127.0.0.1:{} (reused={})",
        engine_handle.port, engine_handle.reused
    ));

    let endpoints = resolve_stream_endpoints(engine_handle.port, &target, logger)?;
    let health_url = format!("http://127.0.0.1:{}/healthz", engine_handle.port);
    let prebuffer_ms = config.prebuffer_ms.unwrap_or(DEFAULT_PREBUFFER_MS);
    let args = player::build_mpv_args(
        &mpv_config_dir,
        &endpoints.stream_url,
        &endpoints.status_url,
        &health_url,
        endpoints.api_mode,
        prebuffer_ms,
    );

    logger.info(&format!(
        "Launching mpv ({}) for {}",
        mpv_bin.display(),
        mask_sensitive(target.display_id())
    ));

    let mut child = Command::new(&mpv_bin)
        .args(&args)
        .spawn()
        .map_err(|e| format!("Failed to launch mpv ({}): {e}", mpv_bin.display()))?;

    let status = child
        .wait()
        .map_err(|e| format!("Failed waiting for mpv exit: {e}"))?;
    logger.info(&format!("mpv exited with status {status}"));
    Ok(())
}

fn run() -> Result<(), String> {
    let action = parse_cli_args(env::args().skip(1))?;
    if matches!(action, CliAction::Version) {
        println!("{APP_NAME} {APP_VERSION}");
        return Ok(());
    }

    if let CliAction::ExtractMpvArchive {
        archive,
        expected_sha256,
        dest,
    } = action
    {
        mpv_download::extract_verified_archive(&archive, &expected_sha256, &dest)
            .map_err(|e| format!("Failed to extract verified mpv archive: {e}"))?;
        return Ok(());
    }

    let (exe_path, exe_dir) = current_exe_and_dir()?;

    match action {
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
            engine::run_supervisor(port, &paths, &config, &logger)
                .map_err(|e| format!("Engine supervisor error: {e}"))
        }
        CliAction::FirstRun => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let logger = Logger::new(&paths.logs_dir).map_err(|e| format!("Logger error: {e}"))?;
            handle_first_run(&exe_path, &exe_dir, &paths, &config, &logger)
        }
        CliAction::Play { raw_input } => {
            let paths = AppPaths::resolve();
            let config = AppConfig::load(&paths).map_err(|e| format!("Config error: {e}"))?;
            let logger = Logger::new(&paths.logs_dir).map_err(|e| format!("Logger error: {e}"))?;
            handle_play(&raw_input, &exe_dir, &paths, &config, &logger)
        }
        CliAction::Version | CliAction::ExtractMpvArchive { .. } => unreachable!(),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let masked = mask_sensitive(&err);
            eprintln!("{APP_NAME} error: {masked}");
            let is_headless = matches!(
                env::args().nth(1).as_deref(),
                Some(
                    "--supervise-engine" | "--extract-mpv-archive" | "--register" | "--unregister"
                )
            );
            if !is_headless {
                dialogs::show_error(&format!("{APP_NAME} Error"), &masked);
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_all_supported_modes() {
        assert_eq!(
            parse_cli_args(Vec::<&str>::new()).unwrap(),
            CliAction::FirstRun
        );
        assert_eq!(parse_cli_args(["--version"]).unwrap(), CliAction::Version);
        assert_eq!(parse_cli_args(["-V"]).unwrap(), CliAction::Version);
        assert_eq!(parse_cli_args(["--register"]).unwrap(), CliAction::Register);
        assert_eq!(
            parse_cli_args(["--unregister"]).unwrap(),
            CliAction::Unregister
        );
        assert_eq!(
            parse_cli_args(["--supervise-engine", "--port", "16878"]).unwrap(),
            CliAction::SuperviseEngine { port: 16878 }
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
            CliAction::ExtractMpvArchive {
                archive: PathBuf::from("mpv.7z"),
                expected_sha256: "abcd".to_owned(),
                dest: PathBuf::from("out"),
            }
        );
        assert_eq!(
            parse_cli_args(["acestream://0123456789abcdef0123456789abcdef01234567"]).unwrap(),
            CliAction::Play {
                raw_input: "acestream://0123456789abcdef0123456789abcdef01234567".to_owned(),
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
