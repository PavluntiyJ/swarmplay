//! OS URL protocol registration (`acestream://`) for Swarmplay.

use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

#[cfg(all(unix, not(target_os = "macos")))]
pub mod linux;
#[cfg(windows)]
pub mod windows;

/// Current registration ownership status for the `acestream://` URL scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationStatus {
    Swarmplay { command: String },
    Other { command: String },
    NotRegistered,
    UnsupportedPlatform,
}

/// Errors produced when inspecting, registering, or unregistering the `acestream://` handler.
#[derive(Debug)]
pub enum ProtocolError {
    UnsupportedPlatform,
    InvalidExecutablePath(String),
    Io(std::io::Error),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => {
                write!(
                    f,
                    "protocol registration is not supported on this platform yet"
                )
            }
            Self::InvalidExecutablePath(reason) => {
                write!(f, "invalid executable path for protocol handler: {reason}")
            }
            Self::Io(source) => write!(f, "protocol registration I/O error: {source}"),
        }
    }
}

impl Error for ProtocolError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            Self::UnsupportedPlatform | Self::InvalidExecutablePath(_) => None,
        }
    }
}

impl From<std::io::Error> for ProtocolError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Inspects current user registration ownership for `acestream://`.
pub fn registration_status() -> Result<RegistrationStatus, ProtocolError> {
    #[cfg(windows)]
    {
        windows::registration_status()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::registration_status()
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        Ok(RegistrationStatus::UnsupportedPlatform)
    }
}

/// Returns `true` when Swarmplay currently owns the per-user `acestream://` protocol handler.
pub fn is_registered() -> Result<bool, ProtocolError> {
    #[cfg(windows)]
    {
        windows::is_registered()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::is_registered()
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        Err(ProtocolError::UnsupportedPlatform)
    }
}

/// Registers Swarmplay as the per-user handler for `acestream://` links.
pub fn register(exe_path: &Path) -> Result<(), ProtocolError> {
    #[cfg(windows)]
    {
        windows::register(exe_path)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::register(exe_path)
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        let _ = exe_path;
        Err(ProtocolError::UnsupportedPlatform)
    }
}

/// Unregisters the per-user `acestream://` handler if and only if Swarmplay owns it.
pub fn unregister() -> Result<(), ProtocolError> {
    #[cfg(windows)]
    {
        windows::unregister()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux::unregister()
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        Err(ProtocolError::UnsupportedPlatform)
    }
}

/// The program the OS should start for a link: `exe_path`, except inside an AppImage, where
/// `exe_path` lives on a temporary mount and the `APPIMAGE` variable names the real file.
pub fn handler_executable(exe_path: &Path) -> PathBuf {
    handler_executable_with(exe_path, std::env::var_os("APPIMAGE"))
}

fn handler_executable_with(exe_path: &Path, appimage: Option<std::ffi::OsString>) -> PathBuf {
    if cfg!(all(unix, not(target_os = "macos")))
        && let Some(path) = appimage.map(PathBuf::from)
        && path.is_absolute()
        && path.is_file()
    {
        return path;
    }
    exe_path.to_path_buf()
}

/// `true` when a registered handler `command` starts exactly `exe_path` (quoted first token).
/// Windows paths compare case-insensitively.
pub fn command_launches(command: &str, exe_path: &Path) -> bool {
    let ours = format!("\"{}\"", exe_path.display());
    let command = command.trim_start();
    if cfg!(windows) {
        command
            .to_ascii_lowercase()
            .starts_with(&ours.to_ascii_lowercase())
    } else {
        // Desktop entries escape `%` as `%%` in `Exec` (`src/protocol/linux.rs`).
        command.replace("%%", "%").starts_with(&ours)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_executable_prefers_a_real_appimage_file() {
        let exe = Path::new("/tmp/.mount_x/usr/bin/swarmplay");
        assert_eq!(handler_executable_with(exe, None), exe);
        assert_eq!(
            handler_executable_with(exe, Some("relative.AppImage".into())),
            exe
        );
        assert_eq!(
            handler_executable_with(exe, Some("/nonexistent/Swarmplay.AppImage".into())),
            exe
        );
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let real = std::env::current_exe().unwrap();
            assert_eq!(
                handler_executable_with(exe, Some(real.clone().into_os_string())),
                real
            );
        }
    }

    #[test]
    fn command_launches_matches_the_quoted_program() {
        let exe = Path::new("/opt/Swarm Play/swarmplay");
        assert!(command_launches("\"/opt/Swarm Play/swarmplay\" %u", exe));
        assert!(!command_launches(
            "\"/opt/Swarm Play/swarmplay-old\" %u",
            exe
        ));
        assert!(!command_launches("/usr/bin/swarmplay %u", exe));
        #[cfg(not(windows))]
        assert!(command_launches(
            "\"/opt/100%%/swarmplay\" %u",
            Path::new("/opt/100%/swarmplay")
        ));
        assert_eq!(
            command_launches("\"/OPT/Swarm Play/swarmplay\" %u", exe),
            cfg!(windows)
        );
    }
}
