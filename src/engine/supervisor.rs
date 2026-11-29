//! Detached Outpace engine supervisor, reuse coordination, and readiness polling.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::APP_VERSION;
use crate::config::{AppConfig, AppPaths};
use crate::engine::EngineError;
use crate::engine::api::OutpaceApi;
use crate::engine::port::{HealthPollBackoff, probe_healthz_detailed, select_loopback_port};
use crate::engine::process::{ManagedChild, build_outpace_command, resolve_outpace_binary};
use crate::engine::state::{
    ENGINE_KIND_OUTPACE, EngineLock, EngineState, count_active_sessions, read_engine_state,
    remove_engine_state, remove_engine_state_if_owned, write_engine_state_atomic,
};
use crate::http::{HttpTimeouts, build_loopback_agent};
use crate::logging::Logger;

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const REUSE_PROBE_TIMEOUT: Duration = Duration::from_millis(300);
/// A supervisor that exits during startup most likely lost its port to another process between
/// the probe and `outpace serve` binding it; the launcher retries with a new port.
const MAX_SUPERVISOR_ATTEMPTS: u32 = 3;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// Connection details for a running or newly launched local Outpace instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineHandle {
    pub port: u16,
    pub reused: bool,
}

/// Tuning options for [`run_supervisor_with_options`].
#[derive(Debug, Clone)]
pub struct SupervisorOptions {
    /// Optional explicit Outpace binary path (defaults to [`resolve_outpace_binary`]).
    pub outpace_bin: Option<PathBuf>,
    /// Maximum wait for `/healthz` to report `200 ok` after spawning `outpace serve`.
    pub startup_timeout: Duration,
    /// Interval between session lock and child-liveness checks.
    pub poll_interval: Duration,
    /// Extra environment variables passed to the spawned Outpace process.
    pub extra_env: Vec<(String, String)>,
}

impl Default for SupervisorOptions {
    fn default() -> Self {
        Self {
            outpace_bin: None,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
            extra_env: Vec::new(),
        }
    }
}

/// Polls `http://127.0.0.1:<port>/healthz` until it returns `200 ok` or `timeout` elapses.
pub fn wait_for_healthz(port: u16, timeout: Duration) -> bool {
    let api = OutpaceApi::new(port);
    let agent = build_loopback_agent(HttpTimeouts::all(Duration::from_millis(250)));
    let deadline = Instant::now() + timeout;
    let mut backoff = HealthPollBackoff::new();
    loop {
        if api.probe_health_with_agent(&agent).is_ok() {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let remaining = deadline.saturating_duration_since(now);
        thread::sleep(remaining.min(backoff.next_delay()));
    }
}

/// Polls `http://127.0.0.1:<port>/healthz` for a spawned `ManagedChild` until it becomes healthy,
/// exits early, or `timeout` elapses (in which case the child is stopped).
pub fn wait_for_child_healthz(
    child: &mut ManagedChild,
    port: u16,
    timeout: Duration,
) -> Result<String, EngineError> {
    let api = OutpaceApi::new(port);
    let agent = build_loopback_agent(HttpTimeouts::all(Duration::from_millis(250)));
    let deadline = Instant::now() + timeout;
    let mut backoff = HealthPollBackoff::new();

    loop {
        if let Ok(detail) = api.probe_health_with_agent(&agent) {
            return Ok(detail);
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(EngineError::PrematureExit {
                    status: status.code(),
                });
            }
            Ok(None) => {}
            Err(source) => {
                child.stop_gracefully();
                return Err(EngineError::Io {
                    context: "failed to poll Outpace process",
                    source,
                });
            }
        }

        let now = Instant::now();
        if now >= deadline {
            child.stop_gracefully();
            return Err(EngineError::StartupTimeout {
                port,
                timeout_secs: timeout.as_secs(),
            });
        }

        thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(backoff.next_delay()),
        );
    }
}

/// Ensures a healthy local Outpace engine is running, reusing an existing instance if possible
/// or spawning a detached hidden supervisor process.
pub fn ensure_engine_running(
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
) -> Result<EngineHandle, EngineError> {
    let supervisor_bin = match env::var_os("SWARMPLAY_SUPERVISOR_BIN") {
        Some(val) if !val.is_empty() => PathBuf::from(val),
        _ => env::current_exe().map_err(|source| EngineError::Io {
            context: "failed to resolve current executable for supervisor",
            source,
        })?,
    };

    ensure_engine_with_supervisor_cmd(paths, config, logger, |port| {
        let mut cmd = Command::new(&supervisor_bin);
        cmd.arg("--supervise-engine")
            .arg("--port")
            .arg(port.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }
        // Own process group: Ctrl+C in the terminal that started a launcher must not kill
        // the shared engine other windows are using (it stops after its grace period).
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        cmd
    })
}

/// Coordinates engine reuse or launch using a caller-supplied supervisor `Command` builder.
pub fn ensure_engine_with_supervisor_cmd<F>(
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
    mut build_supervisor_cmd: F,
) -> Result<EngineHandle, EngineError>
where
    F: FnMut(u16) -> Command,
{
    paths.ensure_dirs().map_err(|source| EngineError::Io {
        context: "failed to create Swarmplay directories",
        source,
    })?;

    let _lock = EngineLock::acquire(&paths.engine_lock_file).map_err(|source| EngineError::Io {
        context: "failed to acquire engine.lock",
        source,
    })?;

    if let Ok(Some(state)) = read_engine_state(&paths.engine_state_file) {
        if state.engine != ENGINE_KIND_OUTPACE {
            logger.warn(&format!(
                "engine.json describes an unsupported engine ({}); starting Outpace instead",
                state.engine
            ));
        } else {
            if state.version != APP_VERSION {
                logger.info(&format!(
                    "Reusing an engine started by Swarmplay {} (this is {APP_VERSION})",
                    state.version
                ));
            }
            match probe_healthz_detailed(state.port, REUSE_PROBE_TIMEOUT) {
                Ok(detail) => {
                    logger.info(&format!(
                        "Reusing healthy Outpace engine on 127.0.0.1:{} ({detail})",
                        state.port
                    ));
                    return Ok(EngineHandle {
                        port: state.port,
                        reused: true,
                    });
                }
                Err(err) => {
                    logger.warn(&format!(
                        "Removing stale engine state for unresponsive port {} ({err})",
                        state.port
                    ));
                    remove_engine_state(&paths.engine_state_file);
                }
            }
        }
    }

    let mut attempt = 1;
    loop {
        match start_supervisor(paths, config, logger, &mut build_supervisor_cmd) {
            Err(EngineError::PrematureExit { status }) if attempt < MAX_SUPERVISOR_ATTEMPTS => {
                logger.warn(&format!(
                    "Supervisor exited early (status={status:?}); retrying with a new port \
                     (attempt {} of {MAX_SUPERVISOR_ATTEMPTS})",
                    attempt + 1
                ));
                attempt += 1;
            }
            result => return result,
        }
    }
}

/// One attempt: pick a port, start the supervisor, and wait until it published `engine.json`
/// and `/healthz` answers. A supervisor that exits during startup is reported as
/// [`EngineError::PrematureExit`], so the caller can retry with another port.
fn start_supervisor<F>(
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
    build_supervisor_cmd: &mut F,
) -> Result<EngineHandle, EngineError>
where
    F: FnMut(u16) -> Command,
{
    let port = select_loopback_port(config.preferred_port).map_err(|source| EngineError::Io {
        context: "failed to select loopback port for Outpace",
        source,
    })?;

    logger.debug(&format!(
        "Selected loopback port 127.0.0.1:{port} (preferred={})",
        config.preferred_port
    ));
    logger.info(&format!("Starting Outpace supervisor on 127.0.0.1:{port}"));

    let mut cmd = build_supervisor_cmd(port);
    let mut supervisor_child = cmd.spawn().map_err(|source| EngineError::Io {
        context: "failed to spawn Outpace supervisor process",
        source,
    })?;

    let api = OutpaceApi::new(port);
    let agent = build_loopback_agent(HttpTimeouts::all(Duration::from_millis(250)));
    let started = Instant::now();
    let deadline = started + DEFAULT_STARTUP_TIMEOUT;
    let mut backoff = HealthPollBackoff::new();
    loop {
        match api.probe_health_with_agent(&agent) {
            // Keep `engine.lock` until the supervisor has published `engine.json`;
            // otherwise a launcher that starts in that window finds no state file,
            // spawns a second engine, and cannot close the previous session.
            Ok(_) if !engine_state_published(&paths.engine_state_file, port) => {
                logger.debug(&format!(
                    "127.0.0.1:{port}/healthz is up; waiting for the supervisor to publish engine.json"
                ));
            }
            Ok(detail) => {
                logger.info(&format!(
                    "Outpace engine ready on 127.0.0.1:{port} in {}ms ({detail})",
                    started.elapsed().as_millis()
                ));
                return Ok(EngineHandle {
                    port,
                    reused: false,
                });
            }
            Err(err) => {
                logger.debug(&format!("Waiting for 127.0.0.1:{port}/healthz: {err}"));
            }
        }

        match supervisor_child.try_wait() {
            Ok(Some(status)) => {
                logger.error(&format!(
                    "Outpace supervisor exited prematurely with status {status}"
                ));
                return Err(EngineError::PrematureExit {
                    status: status.code(),
                });
            }
            Ok(None) => {}
            Err(source) => {
                return Err(EngineError::Io {
                    context: "failed to poll Outpace supervisor status",
                    source,
                });
            }
        }

        let now = Instant::now();
        if now >= deadline {
            let _ = supervisor_child.kill();
            let _ = supervisor_child.wait();
            logger.error(&format!(
                "Outpace startup timed out waiting for 127.0.0.1:{port}/healthz"
            ));
            return Err(EngineError::StartupTimeout {
                port,
                timeout_secs: DEFAULT_STARTUP_TIMEOUT.as_secs(),
            });
        }

        thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(backoff.next_delay()),
        );
    }
}

/// Runs the foreground supervisor loop on `127.0.0.1:<port>` until all sessions finish
/// and `config.grace_period_secs` elapses.
pub fn run_supervisor(
    port: u16,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
) -> Result<(), EngineError> {
    run_supervisor_with_options(port, paths, config, logger, SupervisorOptions::default())
}

/// Runs the supervisor loop with explicit binary and timing overrides.
pub fn run_supervisor_with_options(
    port: u16,
    paths: &AppPaths,
    config: &AppConfig,
    logger: &Logger,
    options: SupervisorOptions,
) -> Result<(), EngineError> {
    paths.ensure_dirs().map_err(|source| EngineError::Io {
        context: "failed to create Swarmplay directories",
        source,
    })?;

    let bin = match options.outpace_bin {
        Some(path) => path,
        None => resolve_outpace_binary()?,
    };
    logger.debug(&format!("Resolved Outpace binary: {}", bin.display()));

    let mut cmd = build_outpace_command(&bin, port, paths, config);
    cmd.envs(options.extra_env.iter().map(|(k, v)| (k, v)));
    let mut child = match Logger::new_named(&paths.logs_dir, "outpace.log") {
        Ok(outpace_logger) => ManagedChild::spawn_logged(&mut cmd, Arc::new(outpace_logger)),
        Err(err) => {
            logger.warn(&format!(
                "Could not open outpace.log ({err}); spawning without child pipe logging"
            ));
            ManagedChild::spawn(&mut cmd)
        }
    }
    .map_err(|source| EngineError::Io {
        context: "failed to spawn Outpace engine",
        source,
    })?;

    logger.info(&format!(
        "Spawned Outpace engine (pid={}) on 127.0.0.1:{port}",
        child.id()
    ));

    let started = Instant::now();
    match wait_for_child_healthz(&mut child, port, options.startup_timeout) {
        Ok(detail) => {
            logger.debug(&format!(
                "Outpace /healthz passed in {}ms ({detail})",
                started.elapsed().as_millis()
            ));
        }
        Err(err) => {
            remove_engine_state_if_owned(&paths.engine_state_file, child.id(), port);
            match &err {
                EngineError::PrematureExit { status: Some(code) } => {
                    logger.error(&format!(
                        "Outpace exited before becoming healthy (code={code})"
                    ));
                }
                EngineError::PrematureExit { status: None } => {
                    logger.error("Outpace exited before becoming healthy (signal)");
                }
                EngineError::StartupTimeout { .. } => {
                    logger.error(&format!(
                        "Outpace did not pass /healthz on 127.0.0.1:{port} within {}s",
                        options.startup_timeout.as_secs()
                    ));
                }
                _ => {}
            }
            return Err(err);
        }
    }

    let state = EngineState {
        pid: child.id(),
        port,
        started_at_unix: unix_now(),
        version: APP_VERSION.to_owned(),
        engine: crate::engine::state::ENGINE_KIND_OUTPACE.to_owned(),
    };
    write_engine_state_atomic(&paths.engine_state_file, &state).map_err(|source| {
        child.stop_gracefully();
        EngineError::Io {
            context: "failed to write engine.json",
            source,
        }
    })?;

    let grace_duration = Duration::from_secs(config.grace_period_secs);
    let mut grace_started: Option<Instant> = None;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                remove_engine_state_if_owned(&paths.engine_state_file, child.id(), port);
                logger.error(&format!("Outpace exited unexpectedly (status={status})"));
                return Err(EngineError::PrematureExit {
                    status: status.code(),
                });
            }
            Ok(None) => {}
            Err(source) => {
                child.stop_gracefully();
                remove_engine_state_if_owned(&paths.engine_state_file, child.id(), port);
                return Err(EngineError::Io {
                    context: "failed to monitor Outpace process",
                    source,
                });
            }
        }

        let active_sessions = match count_active_sessions(&paths.sessions_dir) {
            Ok(count) => count,
            Err(source) => {
                child.stop_gracefully();
                remove_engine_state_if_owned(&paths.engine_state_file, child.id(), port);
                return Err(EngineError::Io {
                    context: "failed to inspect active session locks",
                    source,
                });
            }
        };

        if active_sessions > 0 {
            if grace_started.take().is_some() {
                logger.debug(&format!(
                    "Active session detected ({active_sessions}); resetting shutdown grace timer"
                ));
            }
        } else {
            let started = *grace_started.get_or_insert_with(|| {
                logger.info(&format!(
                    "No active playback sessions; starting {}s shutdown grace period",
                    config.grace_period_secs
                ));
                Instant::now()
            });

            if started.elapsed() >= grace_duration {
                // Under engine.lock, so no launcher can pick this engine between the final
                // count and the stop: a launcher holding the lock has already created its
                // session file and is counted here.
                let lock = EngineLock::acquire(&paths.engine_lock_file);
                if let Err(err) = &lock {
                    logger.warn(&format!("Could not take engine.lock for shutdown: {err}"));
                }
                if count_active_sessions(&paths.sessions_dir).is_ok_and(|count| count > 0) {
                    logger.debug("A session started during shutdown; keeping Outpace running");
                    grace_started = None;
                    drop(lock);
                    thread::sleep(options.poll_interval);
                    continue;
                }
                logger.info("Grace period elapsed with 0 active sessions; stopping Outpace");
                remove_engine_state_if_owned(&paths.engine_state_file, child.id(), port);
                child.stop_gracefully();
                drop(lock);
                return Ok(());
            }
        }

        thread::sleep(options.poll_interval);
    }
}

/// Returns `true` once `engine.json` exists and names the engine on `port`.
fn engine_state_published(state_file: &Path, port: u16) -> bool {
    matches!(read_engine_state(state_file), Ok(Some(state)) if state.port == port)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_for_child_healthz_reports_premature_exit_before_timeout() {
        let port = select_loopback_port(0).expect("select ephemeral port");
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit", "7"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sh");
            c.args(["-c", "exit 7"]);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = ManagedChild::spawn(&mut cmd).expect("spawn quick exit child");

        let started = Instant::now();
        let err = wait_for_child_healthz(&mut child, port, Duration::from_secs(10))
            .expect_err("exiting child must fail healthz wait");
        assert!(
            matches!(err, EngineError::PrematureExit { status: Some(7) }),
            "expected PrematureExit(Some(7)), got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "should exit promptly instead of waiting for full timeout: {:?}",
            started.elapsed()
        );
    }
}
