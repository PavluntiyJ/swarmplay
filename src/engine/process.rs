//! Outpace binary resolution, sanitized Command construction, and orphan-safe ManagedChild.

use std::env;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::thread;

use crate::config::{AppConfig, AppPaths};
use crate::engine::EngineError;
use crate::logging::{Logger, pipe_stream_to_logger};

#[cfg(windows)]
const OUTPACE_BIN_NAME: &str = "outpace.exe";
#[cfg(not(windows))]
const OUTPACE_BIN_NAME: &str = "outpace";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Resolves the Outpace executable path from `SWARMPLAY_OUTPACE_BIN` or bundled locations.
pub fn resolve_outpace_binary() -> Result<PathBuf, EngineError> {
    let env_override = env::var_os("SWARMPLAY_OUTPACE_BIN");
    let current_exe = env::current_exe().ok();
    resolve_outpace_binary_with(env_override, current_exe, cfg!(unix))
}

fn resolve_outpace_binary_with(
    env_override: Option<OsString>,
    current_exe: Option<PathBuf>,
    check_unix_lib_fallback: bool,
) -> Result<PathBuf, EngineError> {
    let mut checked = Vec::new();

    if let Some(raw) = env_override
        && !raw.is_empty()
    {
        let candidate = PathBuf::from(raw);
        if candidate.is_file() {
            return Ok(candidate);
        }
        checked.push(candidate);
    }

    if let Some(exe) = current_exe
        && let Some(exe_dir) = exe.parent()
    {
        let sibling = exe_dir.join(OUTPACE_BIN_NAME);
        if sibling.is_file() {
            return Ok(sibling);
        }
        checked.push(sibling);

        if check_unix_lib_fallback {
            let unix_packaged = match exe_dir.parent() {
                Some(prefix_dir) if !prefix_dir.as_os_str().is_empty() => {
                    prefix_dir.join("lib").join("swarmplay").join("outpace")
                }
                _ => exe_dir
                    .join("..")
                    .join("lib")
                    .join("swarmplay")
                    .join("outpace"),
            };
            if unix_packaged.is_file() {
                return Ok(unix_packaged);
            }
            checked.push(unix_packaged);
        }
    }

    Err(EngineError::OutpaceNotFound(checked))
}

/// Builds a shell-free `Command` for `outpace serve` bound strictly to `127.0.0.1:<port>`.
pub fn build_outpace_command(
    bin: &Path,
    port: u16,
    paths: &AppPaths,
    config: &AppConfig,
) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("serve");
    cmd.stdin(Stdio::null());

    cmd.env("OUTPACE_BIND", format!("127.0.0.1:{port}"));
    cmd.env("OUTPACE_RTMP_BIND", "127.0.0.1:0");
    cmd.env("OUTPACE_DATA_DIR", &paths.outpace_data_dir);
    // Since 1.6.0 Outpace reads the user's own `outpace.toml` by default, and an invalid one stops
    // startup. A missing file is an empty layer, so name one that never exists. The name is unique
    // per launch: settings saved over the HTTP API are never read back. The variable is used
    // instead of `--no-config` because older engines ignore it but reject unknown flags.
    cmd.env(
        "OUTPACE_CONFIG",
        paths
            .outpace_data_dir
            .join(format!("no-config-{}-{port}.toml", std::process::id())),
    );
    cmd.env_remove("OUTPACE_DEFAULTS_FILE");
    cmd.env(
        "OUTPACE_ENABLE_INBOUND",
        if config.enable_inbound { "1" } else { "0" },
    );
    cmd.env(
        "OUTPACE_ENABLE_SEEDING",
        if config.enable_seeding { "1" } else { "0" },
    );
    cmd.env("OUTPACE_ACE_COMPAT", "1");

    if config.enable_inbound {
        cmd.env("OUTPACE_PEER_LISTEN", &config.peer_listen);
    }
    if let Some(ms) = config.prebuffer_ms {
        cmd.env("OUTPACE_PREBUFFER_MS", ms.to_string());
    }

    // Default to null stdio; callers requiring masked rotating logs use `ManagedChild::spawn_logged`.
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    terminate_with_parent(&mut cmd);

    cmd
}

/// Builds an isolated `outpace serve` `Command` for local `.acelive` playback.
///
/// Sets `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1` only on this per-session process so the shared
/// Outpace engine keeps SSRF protection enabled, and points `OUTPACE_DATA_DIR` at the
/// session's own directory (see `IsolatedDataDir`) so it never shares node identity or peer
/// cache with the shared engine.
pub fn build_isolated_local_transport_outpace_command(
    bin: &Path,
    port: u16,
    paths: &AppPaths,
    config: &AppConfig,
    data_dir: &Path,
) -> Command {
    let mut cmd = build_outpace_command(bin, port, paths, config);
    cmd.env("OUTPACE_DATA_DIR", data_dir);
    cmd.env("OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT", "1");
    cmd
}

/// Makes the spawned child receive `SIGTERM` when the spawning thread's process dies
/// (Linux `PR_SET_PDEATHSIG`), so a crashed or `kill -9`ed parent leaves no orphan.
///
/// For children that stop cleanly and quickly on `SIGTERM` (`outpace`). The signal fires when
/// the *thread* that called `spawn` exits, so spawn from a thread that lives as long as the
/// child (the launcher's and supervisor's main threads do).
/// No-op on other platforms; Windows uses a Job Object instead.
pub fn terminate_with_parent(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    set_parent_death_signal(cmd, libc::SIGTERM);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cmd;
    }
}

/// Like [`terminate_with_parent`], but the child receives `SIGKILL`.
///
/// For the player: on `SIGTERM` mpv quits gracefully, which waits for its scripts and can
/// take many seconds while a stream is still opening, so the window would outlive the dead
/// launcher. `SIGKILL` matches Windows, where the Job Object ends mpv without a graceful quit.
pub fn kill_with_parent(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    set_parent_death_signal(cmd, libc::SIGKILL);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cmd;
    }
}

#[cfg(target_os = "linux")]
fn set_parent_death_signal(cmd: &mut Command, signal: libc::c_int) {
    {
        use std::os::unix::process::CommandExt;
        // Captured before fork: if the parent dies between fork and prctl, the child would
        // already be reparented and never get the signal, so it checks and exits itself.
        // SAFETY: `getpid` has no preconditions and cannot fail.
        let parent = unsafe { libc::getpid() };
        // SAFETY: `prctl`, `getppid`, and `raise` are async-signal-safe and called in the
        // pre-exec child between `fork` and `exec`.
        unsafe {
            cmd.pre_exec(move || {
                // `prctl` is variadic and the kernel reads `unsigned long` arguments.
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    signal as libc::c_ulong,
                    0 as libc::c_ulong,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    libc::raise(signal);
                }
                Ok(())
            });
        }
    }
}

#[cfg(windows)]
mod job {
    use std::io;
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;

    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    #[derive(Debug)]
    pub struct JobHandle(OwnedHandle);

    pub fn create_kill_on_close_job() -> io::Result<JobHandle> {
        // SAFETY: creating an unnamed job object with default security attributes and no name.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a non-null, newly created kernel handle returned by `CreateJobObjectW`
        // and owned exclusively by this `OwnedHandle`.
        let job = JobHandle(unsafe { OwnedHandle::from_raw_handle(raw) });

        // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain C struct of integer and
        // size fields where all-zeros is a valid representation.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        // BREAKAWAY_OK: only a child created with `CREATE_BREAKAWAY_FROM_JOB` leaves the job,
        // and only the shared engine supervisor is (`engine::detached`). A launcher that mpv
        // ran (a link pasted into the window) starts it, and it must outlive that window.
        // Every other descendant still dies with the job.
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;

        // SAFETY: `job.0` is a valid job object handle, and `info` points to an initialized
        // `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` of the exact byte size passed.
        let ok = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(job)
    }

    pub fn assign_child(job: &JobHandle, child: &Child) -> io::Result<()> {
        let process_handle = child.as_raw_handle();
        // SAFETY: `job.0` is a valid job object handle and `process_handle` is a valid process
        // handle borrowed from `child` for the duration of this call.
        let ok = unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), process_handle) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Keeps a spawned child from outliving this process; hold it for as long as the child runs.
///
/// Windows: the child is assigned to a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job Object whose
/// only handle is this guard, so the kernel kills the child when this process exits for any
/// reason. Linux: empty, because [`terminate_with_parent`] (set before spawning) already does it.
#[derive(Debug, Default)]
pub struct ParentDeathGuard {
    #[cfg(windows)]
    _job: Option<job::JobHandle>,
}

/// Binds `child` to this process's lifetime (see [`ParentDeathGuard`]).
pub fn bind_child_to_parent(child: &Child) -> io::Result<ParentDeathGuard> {
    #[cfg(windows)]
    {
        let job = job::create_kill_on_close_job()?;
        job::assign_child(&job, child)?;
        Ok(ParentDeathGuard { _job: Some(job) })
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        Ok(ParentDeathGuard::default())
    }
}

/// Supervised child process wrapper that prevents orphan processes on drop or crash.
#[derive(Debug)]
pub struct ManagedChild {
    child: Child,
    #[cfg(windows)]
    _job: Option<job::JobHandle>,
    log_threads: Vec<thread::JoinHandle<()>>,
}

impl ManagedChild {
    /// Spawns `cmd` and attaches OS-level orphan-cleanup protection.
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let job = job::create_kill_on_close_job()?;
            let mut child = cmd.spawn()?;
            if let Err(err) = job::assign_child(&job, &child)
                && matches!(child.try_wait(), Ok(None))
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
            Ok(Self {
                child,
                _job: Some(job),
                log_threads: Vec::new(),
            })
        }

        #[cfg(not(windows))]
        {
            let child = cmd.spawn()?;
            Ok(Self {
                child,
                log_threads: Vec::new(),
            })
        }
    }

    /// Spawns `cmd`, piping stdout and stderr into the rotating masked `child_logger`.
    pub fn spawn_logged(cmd: &mut Command, child_logger: Arc<Logger>) -> io::Result<Self> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut managed = Self::spawn(cmd)?;
        if let Some(stdout) = managed.child.stdout.take() {
            managed.log_threads.push(pipe_stream_to_logger(
                stdout,
                Arc::clone(&child_logger),
                "stdout",
            ));
        }
        if let Some(stderr) = managed.child.stderr.take() {
            managed
                .log_threads
                .push(pipe_stream_to_logger(stderr, child_logger, "stderr"));
        }
        Ok(managed)
    }

    /// Returns the OS process identifier of the child process.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Checks whether the child has exited without blocking.
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    /// Waits for the child process to exit and joins any piped log threads.
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        self.join_log_threads();
        Ok(status)
    }

    /// Stops the child process cleanly (`SIGTERM` then `SIGKILL` on Unix; `kill` + `wait` on Windows).
    pub fn stop_gracefully(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.wait();
            self.join_log_threads();
            return;
        }

        #[cfg(unix)]
        {
            use std::time::{Duration, Instant};

            let pid = self.child.id() as libc::pid_t;
            // `kill` with pid <= 0 signals process groups; a child pid is always positive.
            if pid > 0 {
                // SAFETY: `pid` is positive and belongs to a child process we still own (not yet
                // reaped by `wait`), so sending `SIGTERM` targets only that child.
                unsafe {
                    let _ = libc::kill(pid, libc::SIGTERM);
                }
            }

            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    let _ = self.child.wait();
                    self.join_log_threads();
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }

        let _ = self.child.kill();
        let _ = self.child.wait();
        self.join_log_threads();
    }

    fn join_log_threads(&mut self) {
        for handle in self.log_threads.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        {
            // Dropping `self._job` closes the Job Object handle, terminating any descendants.
            self._job.take();
        }
        self.join_log_threads();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("swarmplay-process-test-{name}-{nanos}"))
    }

    fn collect_envs(cmd: &Command) -> BTreeMap<String, Option<String>> {
        cmd.get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    #[test]
    fn build_outpace_command_sets_default_env_vars() {
        let root = unique_temp_dir("defaults");
        let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
        let config = AppConfig::default();
        let bin = root.join(OUTPACE_BIN_NAME);

        let cmd = build_outpace_command(&bin, 16878, &paths, &config);
        assert_eq!(cmd.get_program(), bin.as_os_str());
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["serve"]);

        let envs = collect_envs(&cmd);
        assert_eq!(
            envs.get("OUTPACE_BIND").and_then(|v| v.as_deref()),
            Some("127.0.0.1:16878")
        );
        assert_eq!(
            envs.get("OUTPACE_RTMP_BIND").and_then(|v| v.as_deref()),
            Some("127.0.0.1:0")
        );
        assert_eq!(
            envs.get("OUTPACE_DATA_DIR").and_then(|v| v.as_deref()),
            Some(paths.outpace_data_dir.to_string_lossy().as_ref())
        );
        let engine_config = envs
            .get("OUTPACE_CONFIG")
            .and_then(|v| v.as_deref())
            .expect("the user's own outpace.toml must not be read");
        assert!(Path::new(engine_config).starts_with(&paths.outpace_data_dir));
        assert!(!Path::new(engine_config).exists());
        assert_eq!(envs.get("OUTPACE_DEFAULTS_FILE"), Some(&None));
        assert_eq!(
            envs.get("OUTPACE_ENABLE_INBOUND")
                .and_then(|v| v.as_deref()),
            Some("0")
        );
        assert_eq!(
            envs.get("OUTPACE_ENABLE_SEEDING")
                .and_then(|v| v.as_deref()),
            Some("1")
        );
        assert_eq!(
            envs.get("OUTPACE_ACE_COMPAT").and_then(|v| v.as_deref()),
            Some("1")
        );
        assert!(!envs.contains_key("OUTPACE_PEER_LISTEN"));
        assert!(!envs.contains_key("OUTPACE_PREBUFFER_MS"));
        assert!(!envs.contains_key("OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT"));

        let isolated_dir = root.join("data").join("outpace-local").join("4242");
        let isolated = build_isolated_local_transport_outpace_command(
            &bin,
            16879,
            &paths,
            &config,
            &isolated_dir,
        );
        let isolated_envs = collect_envs(&isolated);
        assert_eq!(
            isolated_envs
                .get("OUTPACE_DATA_DIR")
                .and_then(|v| v.as_deref()),
            Some(isolated_dir.to_string_lossy().as_ref()),
            "the isolated engine must not share the shared engine's data directory"
        );
        assert_eq!(
            isolated_envs
                .get("OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT")
                .and_then(|v| v.as_deref()),
            Some("1")
        );
        assert_eq!(
            isolated_envs.get("OUTPACE_BIND").and_then(|v| v.as_deref()),
            Some("127.0.0.1:16879")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_outpace_command_sets_inbound_and_prebuffer_env_vars() {
        let root = unique_temp_dir("inbound");
        let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
        let config = AppConfig {
            enable_inbound: true,
            enable_seeding: false,
            peer_listen: "0.0.0.0:9001".to_owned(),
            prebuffer_ms: Some(12_000),
            ..AppConfig::default()
        };
        let bin = root.join(OUTPACE_BIN_NAME);

        let cmd = build_outpace_command(&bin, 16890, &paths, &config);
        let envs = collect_envs(&cmd);

        assert_eq!(
            envs.get("OUTPACE_BIND").and_then(|v| v.as_deref()),
            Some("127.0.0.1:16890")
        );
        assert_eq!(
            envs.get("OUTPACE_ENABLE_INBOUND")
                .and_then(|v| v.as_deref()),
            Some("1")
        );
        assert_eq!(
            envs.get("OUTPACE_ENABLE_SEEDING")
                .and_then(|v| v.as_deref()),
            Some("0")
        );
        assert_eq!(
            envs.get("OUTPACE_PEER_LISTEN").and_then(|v| v.as_deref()),
            Some("0.0.0.0:9001")
        );
        assert_eq!(
            envs.get("OUTPACE_PREBUFFER_MS").and_then(|v| v.as_deref()),
            Some("12000")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_outpace_binary_respects_env_override_and_fallbacks() {
        let root = unique_temp_dir("resolve");
        let bin_dir = root.join("prefix").join("bin");
        let lib_dir = root.join("prefix").join("lib").join("swarmplay");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        fs::create_dir_all(&lib_dir).expect("create lib dir");

        let fake_exe = bin_dir.join("swarmplay");
        let override_bin = root.join("custom-outpace");
        let sibling_bin = bin_dir.join(OUTPACE_BIN_NAME);
        let unix_lib_bin = lib_dir.join("outpace");

        fs::write(&override_bin, b"").expect("create override");
        let found = resolve_outpace_binary_with(
            Some(override_bin.as_os_str().to_os_string()),
            Some(fake_exe.clone()),
            true,
        )
        .expect("override resolves");
        assert_eq!(found, override_bin);

        // Missing env override falls back to sibling binary.
        fs::write(&sibling_bin, b"").expect("create sibling");
        let found_sibling = resolve_outpace_binary_with(
            Some(OsString::from(root.join("missing"))),
            Some(fake_exe.clone()),
            true,
        )
        .expect("sibling resolves");
        assert_eq!(found_sibling, sibling_bin);

        // Removing sibling falls back to Unix ../lib/swarmplay/outpace when enabled.
        fs::remove_file(&sibling_bin).expect("remove sibling");
        fs::write(&unix_lib_bin, b"").expect("create unix lib");
        let found_unix = resolve_outpace_binary_with(None, Some(fake_exe.clone()), true)
            .expect("unix fallback resolves");
        assert_eq!(found_unix, unix_lib_bin);

        let err = resolve_outpace_binary_with(None, Some(fake_exe), false)
            .expect_err("should fail without sibling when unix fallback disabled");
        assert!(matches!(err, EngineError::OutpaceNotFound(_)));

        let _ = fs::remove_dir_all(root);
    }
}
