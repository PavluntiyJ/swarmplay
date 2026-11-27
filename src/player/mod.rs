//! mpv binary/configuration discovery and programmatic CLI argument construction.

use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(all(unix, not(target_os = "macos")))]
pub mod flatpak;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod install_hint;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod launcher_bridge;
pub mod single_window;
pub mod window_icon;

/// Resolved `mpv` executable and programmatic argument vector ready for spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MpvInvocation {
    pub binary: PathBuf,
    pub args: Vec<String>,
}

/// Errors produced when locating the `mpv` executable or constructing player arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerError {
    MpvNotFound(String),
}

impl fmt::Display for PlayerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MpvNotFound(msg) => write!(f, "mpv binary not found: {msg}"),
        }
    }
}

impl Error for PlayerError {}

/// How the player is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MpvProgram {
    /// An `mpv` executable on disk.
    Native(PathBuf),
    /// Flatpak `io.mpv.Mpv`, started through this `flatpak` executable.
    #[cfg(all(unix, not(target_os = "macos")))]
    Flatpak { flatpak: PathBuf },
}

impl MpvProgram {
    /// Short description for logs and `--diagnose`.
    pub fn describe(&self) -> String {
        match self {
            Self::Native(path) => path.display().to_string(),
            #[cfg(all(unix, not(target_os = "macos")))]
            Self::Flatpak { flatpak } => {
                format!("Flatpak {} (via {})", flatpak::APP_ID, flatpak.display())
            }
        }
    }

    /// A `Command` that starts the player; the caller appends the mpv arguments.
    /// `envs` reach mpv (forwarded into the sandbox for Flatpak).
    pub fn command(
        &self,
        data_dir: &Path,
        config_dir: &Path,
        mpv_config_dir: &Path,
        envs: &[(&str, OsString)],
    ) -> Result<Command, PlayerError> {
        match self {
            Self::Native(path) => {
                let _ = (data_dir, config_dir, mpv_config_dir);
                let mut cmd = Command::new(path);
                cmd.envs(envs.iter().map(|(k, v)| (*k, v)));
                Ok(cmd)
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            Self::Flatpak { flatpak: bin } => flatpak::command(
                bin,
                flatpak::SandboxDirs {
                    data_dir,
                    config_dir,
                    mpv_config_dir,
                },
                envs,
            ),
        }
    }
}

/// Resolves the player: `SWARMPLAY_MPV_BIN`, then the platform's `mpv` executable, then
/// (Linux) Flatpak `io.mpv.Mpv`. An explicit `SWARMPLAY_MPV_BIN` never falls back.
pub fn resolve_mpv(exe_dir: &Path, data_dir: &Path) -> Result<MpvProgram, PlayerError> {
    match resolve_mpv_binary(exe_dir, data_dir) {
        Ok(path) => Ok(MpvProgram::Native(path)),
        #[cfg(all(unix, not(target_os = "macos")))]
        Err(err) if env::var_os("SWARMPLAY_MPV_BIN").is_none_or(|v| v.is_empty()) => {
            match flatpak::find(env::var_os("PATH")) {
                Some(bin) => Ok(MpvProgram::Flatpak { flatpak: bin }),
                None => {
                    // Keep one "mpv binary not found:" prefix (from `Display`).
                    let PlayerError::MpvNotFound(detail) = err;
                    Err(PlayerError::MpvNotFound(format!(
                        "{detail}; Flatpak {} is not installed either",
                        flatpak::APP_ID
                    )))
                }
            }
        }
        Err(err) => Err(err),
    }
}

/// Resolves the `mpv` binary path for the current platform.
///
/// Checks `SWARMPLAY_MPV_BIN` first, then Windows bundled/data locations (`<exe_dir>/mpv/mpv.exe`,
/// `<data_dir>/mpv/mpv.exe`) or Unix `PATH` entries.
pub fn resolve_mpv_binary(exe_dir: &Path, data_dir: &Path) -> Result<PathBuf, PlayerError> {
    resolve_mpv_binary_with(
        exe_dir,
        data_dir,
        |key| env::var_os(key).map(PathBuf::from),
        env::var_os("PATH"),
    )
}

fn resolve_mpv_binary_with<F>(
    exe_dir: &Path,
    data_dir: &Path,
    mut get_env_path: F,
    path_var: Option<std::ffi::OsString>,
) -> Result<PathBuf, PlayerError>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    if let Some(override_bin) = get_env_path("SWARMPLAY_MPV_BIN")
        && !override_bin.as_os_str().is_empty()
    {
        if override_bin.is_file() {
            return Ok(override_bin);
        }
        return Err(PlayerError::MpvNotFound(format!(
            "SWARMPLAY_MPV_BIN points to missing file: {}",
            override_bin.display()
        )));
    }

    #[cfg(windows)]
    {
        let _ = path_var;
        let candidates = [
            exe_dir.join("mpv").join("mpv.exe"),
            data_dir.join("mpv").join("mpv.exe"),
        ];
        for candidate in &candidates {
            if candidate.is_file() {
                return Ok(candidate.clone());
            }
        }
        Err(PlayerError::MpvNotFound(format!(
            "checked {} and {}",
            candidates[0].display(),
            candidates[1].display()
        )))
    }

    #[cfg(not(windows))]
    {
        let _ = (exe_dir, data_dir);
        if let Some(paths) = path_var {
            for dir in env::split_paths(&paths) {
                let candidate = dir.join("mpv");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        // Flatpak `io.mpv.Mpv` is the next fallback (`resolve_mpv`).
        Err(PlayerError::MpvNotFound(
            "no `mpv` executable found on PATH".to_owned(),
        ))
    }
}

/// Resolves Swarmplay's isolated `--config-dir` directory.
///
/// Checks `SWARMPLAY_MPV_CONFIG_DIR`, `<exe_dir>/mpv-config`, and (debug builds only) the
/// development `assets/mpv-config`.
pub fn resolve_mpv_config_dir(exe_dir: &Path) -> Option<PathBuf> {
    resolve_mpv_config_dir_with(exe_dir, |key| env::var_os(key).map(PathBuf::from))
}

fn resolve_mpv_config_dir_with<F>(exe_dir: &Path, mut get_env_path: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<PathBuf>,
{
    if let Some(override_dir) = get_env_path("SWARMPLAY_MPV_CONFIG_DIR")
        && !override_dir.as_os_str().is_empty()
        && override_dir.is_dir()
    {
        return Some(override_dir);
    }

    let beside_exe = exe_dir.join("mpv-config");
    if beside_exe.is_dir() {
        return Some(beside_exe);
    }

    // Development builds only: a release must never load scripts from whatever folder it was
    // started in, nor embed the build machine's source path.
    #[cfg(debug_assertions)]
    {
        let dev_assets = PathBuf::from("assets").join("mpv-config");
        if dev_assets.is_dir() {
            return Some(dev_assets);
        }

        let manifest_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join("mpv-config");
        if manifest_assets.is_dir() {
            return Some(manifest_assets);
        }
    }

    None
}

/// Constructs `mpv` CLI arguments programmatically with `--config-dir` isolation,
/// `swarmplay` script options, and a hard `--` end-of-options separator before `stream_url`.
pub fn build_mpv_args(
    config_dir: &Path,
    stream_url: &str,
    status_url: &str,
    health_url: &str,
    api_mode: &str,
    prebuffer_ms: u64,
) -> Vec<String> {
    build_mpv_args_with_options(
        config_dir,
        stream_url,
        stream_url,
        status_url,
        health_url,
        api_mode,
        prebuffer_ms,
        false,
    )
}

/// Constructs `mpv` CLI arguments with explicit `reopen_url` and Lua debug-stats flag.
#[allow(clippy::too_many_arguments)]
pub fn build_mpv_args_with_options(
    config_dir: &Path,
    stream_url: &str,
    reopen_url: &str,
    status_url: &str,
    health_url: &str,
    api_mode: &str,
    prebuffer_ms: u64,
    debug: bool,
) -> Vec<String> {
    let safe_status = sanitize_script_opt_value(status_url);
    let safe_health = sanitize_script_opt_value(health_url);
    let safe_reopen = sanitize_script_opt_value(reopen_url);
    let safe_mode = sanitize_script_opt_value(api_mode);
    let safe_stream = strip_control_chars(stream_url);
    let debug_val = u8::from(debug);

    let script_opts = format!(
        "swarmplay-status_url={safe_status},swarmplay-health_url={safe_health},swarmplay-reopen_url={safe_reopen},swarmplay-api_mode={safe_mode},swarmplay-prebuffer_ms={prebuffer_ms},swarmplay-debug={debug_val}"
    );

    let mut args = vec![
        format!("--config-dir={}", config_dir.display()),
        "--force-window=immediate".to_owned(),
        "--title=Swarmplay".to_owned(),
        format!("--script-opts={script_opts}"),
    ];
    args.extend(WINDOW_CLASS_ARGS.iter().map(|a| (*a).to_owned()));
    args.push("--".to_owned());
    args.push(safe_stream);
    args
}

/// Linux: the window's Wayland app id / X11 class, so desktops show Swarmplay's icon and
/// group the window with `swarmplay.desktop` (`StartupWMClass=swarmplay`). Not in `mpv.conf`:
/// the Windows mpv build has no such options.
#[cfg(target_os = "linux")]
pub const WINDOW_CLASS_ARGS: &[&str] = &["--wayland-app-id=swarmplay", "--x11-name=swarmplay"];
#[cfg(not(target_os = "linux"))]
pub const WINDOW_CLASS_ARGS: &[&str] = &[];

/// Arguments for a player window that waits for a link (no file to open).
///
/// `swarmplay-idle=1` tells `swarmplay_status.lua` to show the "paste a link" hint and to route
/// Ctrl+V / dropped links through the launcher's validation. A later `--input-ipc-server`
/// argument (single-window mode) is inserted before the trailing `--`.
pub fn build_idle_mpv_args(config_dir: &Path, debug: bool) -> Vec<String> {
    let mut args = vec![
        format!("--config-dir={}", config_dir.display()),
        "--force-window=immediate".to_owned(),
        "--idle=yes".to_owned(),
        "--title=Swarmplay".to_owned(),
        format!(
            "--script-opts=swarmplay-idle=1,swarmplay-debug={}",
            u8::from(debug)
        ),
    ];
    args.extend(WINDOW_CLASS_ARGS.iter().map(|a| (*a).to_owned()));
    args.push("--".to_owned());
    args
}

fn sanitize_script_opt_value(raw: &str) -> String {
    strip_control_chars(raw).replace(',', "%2C")
}

fn strip_control_chars(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        env::temp_dir().join(format!("swarmplay-player-test-{name}-{nanos}"))
    }

    #[test]
    fn resolve_mpv_binary_honors_override_and_fallback_order() {
        let root = unique_temp_dir("resolve-bin");
        let exe_dir = root.join("exe");
        let data_dir = root.join("data");
        let override_bin = root.join("custom").join("mpv-custom.exe");

        fs::create_dir_all(override_bin.parent().expect("parent")).expect("mkdir custom");
        fs::write(&override_bin, b"dummy").expect("write override");

        // Override wins even if exe_dir/data_dir candidates exist.
        let exe_mpv = exe_dir.join("mpv").join("mpv.exe");
        let data_mpv = data_dir.join("mpv").join("mpv.exe");
        fs::create_dir_all(exe_mpv.parent().expect("parent")).expect("mkdir exe mpv");
        fs::create_dir_all(data_mpv.parent().expect("parent")).expect("mkdir data mpv");
        fs::write(&exe_mpv, b"exe").expect("write exe mpv");
        fs::write(&data_mpv, b"data").expect("write data mpv");

        let found_override = resolve_mpv_binary_with(
            &exe_dir,
            &data_dir,
            |k| match k {
                "SWARMPLAY_MPV_BIN" => Some(override_bin.clone()),
                _ => None,
            },
            None,
        )
        .expect("override resolves");
        assert_eq!(found_override, override_bin);

        // Missing override returns explicit error rather than silently falling back.
        let missing_override = resolve_mpv_binary_with(
            &exe_dir,
            &data_dir,
            |_| Some(root.join("missing.exe")),
            None,
        );
        assert!(matches!(missing_override, Err(PlayerError::MpvNotFound(_))));

        #[cfg(windows)]
        {
            let found_exe =
                resolve_mpv_binary_with(&exe_dir, &data_dir, |_| None, None).expect("exe_dir");
            assert_eq!(found_exe, exe_mpv);

            fs::remove_file(&exe_mpv).expect("remove exe mpv");
            let found_data =
                resolve_mpv_binary_with(&exe_dir, &data_dir, |_| None, None).expect("data_dir");
            assert_eq!(found_data, data_mpv);

            fs::remove_file(&data_mpv).expect("remove data mpv");
            assert!(matches!(
                resolve_mpv_binary_with(&exe_dir, &data_dir, |_| None, None),
                Err(PlayerError::MpvNotFound(_))
            ));
        }

        #[cfg(not(windows))]
        {
            let unix_bin_dir = root.join("bin");
            fs::create_dir_all(&unix_bin_dir).expect("mkdir bin");
            let unix_mpv = unix_bin_dir.join("mpv");
            fs::write(&unix_mpv, b"mpv").expect("write unix mpv");
            let path_os = env::join_paths([&unix_bin_dir]).expect("join paths");
            let found_path = resolve_mpv_binary_with(&exe_dir, &data_dir, |_| None, Some(path_os))
                .expect("PATH resolves");
            assert_eq!(found_path, unix_mpv);
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_mpv_config_dir_checks_override_exe_and_assets() {
        let root = unique_temp_dir("resolve-cfg");
        let exe_dir = root.join("exe");
        let override_cfg = root.join("override-cfg");
        let exe_cfg = exe_dir.join("mpv-config");
        fs::create_dir_all(&override_cfg).expect("mkdir override");
        fs::create_dir_all(&exe_cfg).expect("mkdir exe cfg");

        let from_override = resolve_mpv_config_dir_with(&exe_dir, |k| match k {
            "SWARMPLAY_MPV_CONFIG_DIR" => Some(override_cfg.clone()),
            _ => None,
        });
        assert_eq!(from_override, Some(override_cfg));

        let from_exe = resolve_mpv_config_dir_with(&exe_dir, |_| None);
        assert_eq!(from_exe, Some(exe_cfg.clone()));

        fs::remove_dir_all(&exe_cfg).expect("remove exe cfg");
        let from_assets = resolve_mpv_config_dir_with(&exe_dir, |_| None)
            .expect("assets/mpv-config should exist in repo");
        assert!(from_assets.ends_with(Path::new("assets").join("mpv-config")));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_mpv_args_includes_config_dir_script_opts_and_double_dash_separator() {
        let cfg = Path::new(r"C:\Swarmplay\mpv-config");
        let stream_url =
            "http://127.0.0.1:16878/streams/ace/0123456789abcdef0123456789abcdef01234567";
        let status_url =
            "http://127.0.0.1:16878/streams/ace/0123456789abcdef0123456789abcdef01234567/status";
        let health_url = "http://127.0.0.1:16878/healthz";

        let args = build_mpv_args(cfg, stream_url, status_url, health_url, "native", 30000);
        let n = WINDOW_CLASS_ARGS.len();
        assert_eq!(args.len(), 6 + n);
        assert_eq!(args[0], format!("--config-dir={}", cfg.display()));
        assert_eq!(args[1], "--force-window=immediate");
        assert_eq!(args[2], "--title=Swarmplay");
        assert_eq!(
            args[3],
            format!(
                "--script-opts=swarmplay-status_url={status_url},swarmplay-health_url={health_url},swarmplay-reopen_url={stream_url},swarmplay-api_mode=native,swarmplay-prebuffer_ms=30000,swarmplay-debug=0"
            )
        );
        assert_eq!(&args[4..4 + n], WINDOW_CLASS_ARGS);
        assert_eq!(args[4 + n], "--");
        assert_eq!(args[5 + n], stream_url);

        // Comma inside script-opts URL is escaped so it cannot inject extra script-opts keys.
        let comma_args = build_mpv_args(
            cfg,
            stream_url,
            "http://127.0.0.1:16878/ace/stat?a=1,b=2",
            health_url,
            "compat",
            15000,
        );
        assert!(
            comma_args[3]
                .contains("swarmplay-status_url=http://127.0.0.1:16878/ace/stat?a=1%2Cb=2,")
        );

        let debug_args = build_mpv_args_with_options(
            cfg,
            stream_url,
            "http://127.0.0.1:16878/ace/getstream?id=abc&format=",
            status_url,
            health_url,
            "compat",
            10000,
            true,
        );
        assert!(debug_args[3].contains("swarmplay-debug=1"));
        assert!(
            debug_args[3].contains(
                "swarmplay-reopen_url=http://127.0.0.1:16878/ace/getstream?id=abc&format="
            )
        );
    }
}
