//! OS URL protocol registration (`acestream://`) for Swarmplay.

use std::error::Error;
use std::fmt;
use std::path::Path;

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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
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
    #[cfg(not(windows))]
    {
        Err(ProtocolError::UnsupportedPlatform)
    }
}
