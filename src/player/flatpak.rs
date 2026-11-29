//! Flatpak `io.mpv.Mpv` fallback (ADR 0004 §3): used only when no `mpv` is on `PATH`.
//!
//! The player runs as `flatpak run --die-with-parent [sandbox options] io.mpv.Mpv <mpv args>`:
//!
//! - `--die-with-parent`: the sandbox is torn down when the launcher dies. `PR_SET_PDEATHSIG`
//!   on the `flatpak` process alone does not reach mpv inside `bwrap`.
//! - Swarmplay's data directory is shared read-write (mpv's IPC socket lives there). The mpv
//!   config and Swarmplay config directories are shared read-only.
//! - Flatpak points `XDG_*` at `~/.var/app/io.mpv.Mpv`, so `SWARMPLAY_DATA_DIR` and
//!   `SWARMPLAY_CONFIG_DIR` are passed explicitly; `SWARMPLAY_MPV_SANDBOX=flatpak` tells the
//!   overlay it runs sandboxed. Launcher actions (pasted links, link handling, the menu actions)
//!   run on the host through the launcher bridge (`super::launcher_bridge`), so the overlay
//!   hides nothing while the bridge is active.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::PlayerError;

/// Flathub application id of mpv.
pub const APP_ID: &str = "io.mpv.Mpv";
/// Environment variable set inside the sandbox (`flatpak`), read by `swarmplay_status.lua`.
pub const SANDBOX_ENV: &str = "SWARMPLAY_MPV_SANDBOX";

/// Returns the `flatpak` executable when it is on `path_var` and `io.mpv.Mpv` is installed.
pub fn find(path_var: Option<OsString>) -> Option<PathBuf> {
    find_with(path_var, |flatpak| {
        Command::new(flatpak)
            .args(["info", APP_ID])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

fn find_with<F>(path_var: Option<OsString>, is_installed: F) -> Option<PathBuf>
where
    F: FnOnce(&Path) -> bool,
{
    let paths = path_var?;
    let flatpak = std::env::split_paths(&paths)
        .map(|dir| dir.join("flatpak"))
        .find(|candidate| candidate.is_file())?;
    is_installed(&flatpak).then_some(flatpak)
}

/// Directories the sandboxed player needs.
#[derive(Debug, Clone, Copy)]
pub struct SandboxDirs<'a> {
    pub data_dir: &'a Path,
    pub config_dir: &'a Path,
    pub mpv_config_dir: &'a Path,
}

/// Builds `flatpak run ... io.mpv.Mpv`; the caller appends the mpv arguments.
/// `envs` are forwarded into the sandbox with `--env=`.
pub fn command(
    flatpak: &Path,
    dirs: SandboxDirs<'_>,
    envs: &[(&str, OsString)],
) -> Result<Command, PlayerError> {
    let mut cmd = Command::new(flatpak);
    cmd.args(run_args(dirs, envs)?);
    Ok(cmd)
}

fn run_args(
    dirs: SandboxDirs<'_>,
    envs: &[(&str, OsString)],
) -> Result<Vec<OsString>, PlayerError> {
    let mut args: Vec<OsString> = vec!["run".into(), "--die-with-parent".into()];

    args.push(filesystem_arg(dirs.data_dir, false)?);
    for dir in [dirs.mpv_config_dir, dirs.config_dir] {
        // Flatpak never exposes /usr (the runtime's own /usr is mounted there). mpv reads
        // these through the app's `host:ro` permission when possible; a packaged config under
        // /usr is not reachable, but `.rpm`/`.deb` installs depend on the system mpv anyway.
        if !dir.starts_with("/usr") {
            args.push(filesystem_arg(dir, true)?);
        }
    }

    let forwarded = [
        ("SWARMPLAY_DATA_DIR", dirs.data_dir.as_os_str().to_owned()),
        (
            "SWARMPLAY_CONFIG_DIR",
            dirs.config_dir.as_os_str().to_owned(),
        ),
        (SANDBOX_ENV, OsString::from("flatpak")),
    ];
    for (key, value) in forwarded
        .iter()
        .map(|(k, v)| (*k, v))
        .chain(envs.iter().map(|(k, v)| (*k, v)))
    {
        let mut arg = OsString::from(format!("--env={key}="));
        arg.push(value);
        args.push(arg);
    }

    args.push(APP_ID.into());
    Ok(args)
}

/// `--filesystem=<abs path>[:ro]`. Paths must be absolute and free of `:` (the option's
/// separator) and control characters.
fn filesystem_arg(dir: &Path, read_only: bool) -> Result<OsString, PlayerError> {
    let raw = dir.to_str().ok_or_else(|| {
        PlayerError::MpvNotFound(format!(
            "non-UTF-8 path cannot be shared with Flatpak mpv: {}",
            dir.display()
        ))
    })?;
    if !dir.is_absolute() || raw.contains(':') || raw.chars().any(char::is_control) {
        return Err(PlayerError::MpvNotFound(format!(
            "path cannot be shared with Flatpak mpv: {}",
            dir.display()
        )));
    }
    Ok(OsString::from(format!(
        "--filesystem={raw}{}",
        if read_only { ":ro" } else { "" }
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dirs<'a>(data: &'a Path, config: &'a Path, mpv: &'a Path) -> SandboxDirs<'a> {
        SandboxDirs {
            data_dir: data,
            config_dir: config,
            mpv_config_dir: mpv,
        }
    }

    #[test]
    fn run_args_share_dirs_and_forward_env() {
        let args = run_args(
            dirs(
                Path::new("/home/u/.local/share/swarmplay"),
                Path::new("/home/u/.config/swarmplay"),
                Path::new("/tmp/.mount_x/usr/lib/swarmplay/mpv-config"),
            ),
            &[(
                "SWARMPLAY_LAUNCHER",
                OsString::from("/tmp/.mount_x/AppRun x"),
            )],
        )
        .unwrap();
        let args: Vec<String> = args.into_iter().map(|a| a.into_string().unwrap()).collect();
        assert_eq!(
            args,
            [
                "run",
                "--die-with-parent",
                "--filesystem=/home/u/.local/share/swarmplay",
                "--filesystem=/tmp/.mount_x/usr/lib/swarmplay/mpv-config:ro",
                "--filesystem=/home/u/.config/swarmplay:ro",
                "--env=SWARMPLAY_DATA_DIR=/home/u/.local/share/swarmplay",
                "--env=SWARMPLAY_CONFIG_DIR=/home/u/.config/swarmplay",
                "--env=SWARMPLAY_MPV_SANDBOX=flatpak",
                "--env=SWARMPLAY_LAUNCHER=/tmp/.mount_x/AppRun x",
                "io.mpv.Mpv",
            ]
        );
    }

    #[test]
    fn usr_dirs_are_not_requested() {
        let args = run_args(
            dirs(
                Path::new("/home/u/data"),
                Path::new("/home/u/config"),
                Path::new("/usr/lib/swarmplay/mpv-config"),
            ),
            &[],
        )
        .unwrap();
        assert!(!args.iter().any(|a| a.to_string_lossy().contains("/usr/")));
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for bad in ["relative/data", "/home/u/da:ta", "/home/u/da\nta"] {
            assert!(
                run_args(dirs(Path::new(bad), Path::new("/c"), Path::new("/m")), &[]).is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn find_requires_flatpak_on_path_and_installed_app() {
        let root = std::env::temp_dir().join(format!("swarmplay-flatpak-{}", std::process::id()));
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let path = std::env::join_paths([&bin]).unwrap();

        assert_eq!(find_with(None, |_| true), None);
        assert_eq!(
            find_with(Some(path.clone()), |_| true),
            None,
            "no flatpak binary"
        );

        fs::write(bin.join("flatpak"), b"").unwrap();
        assert_eq!(
            find_with(Some(path.clone()), |_| false),
            None,
            "app not installed"
        );
        assert_eq!(find_with(Some(path), |_| true), Some(bin.join("flatpak")));
        let _ = fs::remove_dir_all(root);
    }
}
