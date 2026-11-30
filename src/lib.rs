//! Swarmplay core crate.

#![warn(clippy::undocumented_unsafe_blocks)]

pub mod collect_logs;
pub mod config;
pub mod diagnose;
pub mod dialogs;
pub mod engine;
pub mod home_scrub;
pub mod http;
pub mod i18n;
pub mod input;
pub mod ip_mask;
pub mod logging;
pub mod mpv_download;
pub mod pe;
pub mod player;
pub mod private_fs;
pub mod progress_window;
pub mod protocol;
pub mod socket_dir;
pub mod update_check;

/// Human-readable application name.
pub const APP_NAME: &str = "Swarmplay";

/// Crate version string.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Public GitHub Releases URL.
pub const RELEASES_URL: &str = "https://github.com/PavluntiyJ/swarmplay/releases";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_constants_are_non_empty() {
        assert_eq!(APP_NAME, "Swarmplay");
        assert!(!APP_VERSION.is_empty());
        assert!(RELEASES_URL.starts_with("https://"));
    }
}
