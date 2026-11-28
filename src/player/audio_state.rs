//! Volume and mute remembered between launches.
//!
//! `swarmplay_status.lua` writes `<data_dir>/player-audio.txt` whenever the volume or mute state
//! changes (path passed in `SWARMPLAY_AUDIO_STATE_FILE`). The launcher reads and validates it
//! before starting mpv and passes `--volume=` / `--mute=` on the command line, so the values are
//! applied before any audio is output and a broken file can never reach the player.
//!
//! Format: `key=value` lines, `volume=<0..150>` and `mute=yes|no`. Unknown keys are ignored.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// File name inside the per-user data directory.
pub const FILE_NAME: &str = "player-audio.txt";
/// Environment variable carrying the file path to the player script.
pub const ENV_VAR: &str = "SWARMPLAY_AUDIO_STATE_FILE";
/// Same as `volume-max` in `assets/mpv-config/mpv.conf`.
pub const VOLUME_MAX: f64 = 150.0;
/// Upper bound on the bytes read; the real file is under 50 bytes.
const MAX_FILE_BYTES: u64 = 4096;

/// Remembered audio state; a `None` field keeps the player default.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AudioState {
    pub volume: Option<f64>,
    pub mute: Option<bool>,
}

/// Location of the state file for `data_dir`.
pub fn state_file(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

impl AudioState {
    /// Parses file contents; invalid values are dropped (volume clamped to `0..=VOLUME_MAX`).
    pub fn parse(text: &str) -> Self {
        let mut state = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "volume" => {
                    state.volume = value
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .map(|v| v.clamp(0.0, VOLUME_MAX));
                }
                "mute" => {
                    state.mute = match value {
                        "yes" | "true" | "1" => Some(true),
                        "no" | "false" | "0" => Some(false),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
        state
    }

    /// Reads `path`; a missing, unreadable or corrupt file gives the defaults (logged via `note`).
    pub fn load(path: &Path, note: &dyn Fn(&str)) -> Self {
        let mut bytes = Vec::new();
        let read = File::open(path).and_then(|f| f.take(MAX_FILE_BYTES).read_to_end(&mut bytes));
        match read {
            Ok(_) => {
                let state = Self::parse(&String::from_utf8_lossy(&bytes));
                if state == Self::default() {
                    note("Saved audio state has no valid values; using player defaults");
                }
                state
            }
            Err(err) => {
                note(&format!(
                    "No saved audio state ({err}); using player defaults"
                ));
                Self::default()
            }
        }
    }

    /// mpv arguments restoring this state (empty when nothing is remembered).
    pub fn mpv_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(volume) = self.volume {
            args.push(format!("--volume={volume}"));
        }
        if let Some(mute) = self.mute {
            args.push(format!("--mute={}", if mute { "yes" } else { "no" }));
        }
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::private_fs::{random_tag, write_atomic_private};
    use std::cell::RefCell;
    use std::fs;

    #[test]
    fn parses_valid_values() {
        let s = AudioState::parse("volume=25\nmute=yes\n");
        assert_eq!(s.volume, Some(25.0));
        assert_eq!(s.mute, Some(true));
        let s = AudioState::parse("volume=37.5\r\nmute=no\r\n");
        assert_eq!(s.volume, Some(37.5));
        assert_eq!(s.mute, Some(false));
        assert_eq!(AudioState::parse("mute=1").mute, Some(true));
        assert_eq!(AudioState::parse("mute=false").mute, Some(false));
    }

    #[test]
    fn clamps_out_of_range_volume() {
        assert_eq!(AudioState::parse("volume=900").volume, Some(150.0));
        assert_eq!(AudioState::parse("volume=-5").volume, Some(0.0));
        assert_eq!(AudioState::parse("volume=150").volume, Some(150.0));
    }

    #[test]
    fn rejects_garbage_nan_and_inf() {
        for text in [
            "",
            "garbage",
            "volume=",
            "volume=loud",
            "volume=NaN",
            "volume=inf",
            "volume=-inf",
            "volume=1e999",
            "mute=maybe",
            "\0\u{1}\u{2}=\u{ff}",
        ] {
            assert_eq!(AudioState::parse(text), AudioState::default(), "{text:?}");
        }
        // One bad field does not discard the other.
        let s = AudioState::parse("volume=NaN\nmute=yes");
        assert_eq!((s.volume, s.mute), (None, Some(true)));
    }

    #[test]
    fn builds_mpv_args() {
        let s = AudioState {
            volume: Some(25.0),
            mute: Some(true),
        };
        assert_eq!(s.mpv_args(), ["--volume=25", "--mute=yes"]);
        let s = AudioState {
            volume: Some(37.5),
            mute: Some(false),
        };
        assert_eq!(s.mpv_args(), ["--volume=37.5", "--mute=no"]);
        assert!(AudioState::default().mpv_args().is_empty());
    }

    #[test]
    fn load_handles_missing_corrupt_and_valid_files() {
        let dir = std::env::temp_dir().join(format!("swarmplay-audio-{}", random_tag()));
        fs::create_dir_all(&dir).unwrap();
        let path = state_file(&dir);
        let notes = RefCell::new(Vec::new());
        let note = |m: &str| notes.borrow_mut().push(m.to_owned());

        assert_eq!(AudioState::load(&path, &note), AudioState::default());
        write_atomic_private(&path, &[0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(AudioState::load(&path, &note), AudioState::default());
        write_atomic_private(&path, b"volume=25\nmute=yes\n").unwrap();
        let s = AudioState::load(&path, &note);
        assert_eq!((s.volume, s.mute), (Some(25.0), Some(true)));
        assert_eq!(
            notes.borrow().len(),
            2,
            "defaults are logged, success is not"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn load_ignores_oversized_files() {
        let dir = std::env::temp_dir().join(format!("swarmplay-audio-{}", random_tag()));
        fs::create_dir_all(&dir).unwrap();
        let path = state_file(&dir);
        let mut big = vec![b'x'; 100_000];
        big.extend_from_slice(b"\nvolume=25\n");
        fs::write(&path, big).unwrap();
        assert_eq!(AudioState::load(&path, &|_| {}), AudioState::default());
        let _ = fs::remove_dir_all(dir);
    }
}
