//! Configuration loading, saving, path resolution, and environment overrides.

use std::env;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

const DEFAULT_PEER_LISTEN: &str = "0.0.0.0:8621";
/// `0`: the OS picks a random free loopback port each time the engine starts (ADR 0003). A
/// fixed, well-known port would let any web page send requests to the engine while Swarmplay
/// runs; Swarmplay itself finds the port through `engine.json`.
const DEFAULT_PREFERRED_PORT: u16 = 0;
const DEFAULT_GRACE_PERIOD_SECS: u64 = 15;

/// Persistent launcher and engine configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Whether Outpace listens on an inbound peer port (`OUTPACE_ENABLE_INBOUND`).
    pub enable_inbound: bool,
    /// Whether Outpace uploads pieces to connected peers (`OUTPACE_ENABLE_SEEDING`).
    pub enable_seeding: bool,
    /// TCP listen address when `enable_inbound` is enabled (`OUTPACE_PEER_LISTEN`).
    pub peer_listen: String,
    /// Optional server-side startup prebuffer target in milliseconds (`OUTPACE_PREBUFFER_MS`).
    /// `None` delegates to Outpace's upstream default (`30000`).
    pub prebuffer_ms: Option<u64>,
    /// Preferred loopback port for the local Outpace HTTP API.
    pub preferred_port: u16,
    /// Seconds to keep the engine running after the last playback session ends.
    pub grace_period_secs: u64,
    /// Open every link in its own `mpv` window. `false` (default) reuses one window: a new
    /// link replaces the current stream through mpv JSON IPC, like a classic single-window player.
    pub multi_window: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            enable_inbound: false,
            enable_seeding: true,
            peer_listen: DEFAULT_PEER_LISTEN.to_owned(),
            prebuffer_ms: None,
            preferred_port: DEFAULT_PREFERRED_PORT,
            grace_period_secs: DEFAULT_GRACE_PERIOD_SECS,
            multi_window: false,
        }
    }
}

/// Resolved per-user filesystem paths used by Swarmplay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub outpace_data_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub engine_lock_file: PathBuf,
    pub engine_state_file: PathBuf,
}

impl AppPaths {
    /// Resolves Swarmplay directories using `SWARMPLAY_DATA_DIR` / `SWARMPLAY_CONFIG_DIR`
    /// overrides or platform standard directories.
    pub fn resolve() -> Self {
        Self::resolve_with(|key| env::var_os(key).map(PathBuf::from))
    }

    fn resolve_with<F>(mut get_env: F) -> Self
    where
        F: FnMut(&str) -> Option<PathBuf>,
    {
        let project_dirs = ProjectDirs::from("io", "swarmplay", "Swarmplay");

        // Without a home directory: a per-user folder in the temp directory, never a shared
        // `/tmp/swarmplay` another user could create first (`ensure_dirs` checks the owner).
        let fallback_root = || env::temp_dir().join(format!("swarmplay-{}", current_user_tag()));
        let data_dir = get_env("SWARMPLAY_DATA_DIR")
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| match &project_dirs {
                Some(dirs) => dirs.data_local_dir().to_path_buf(),
                None => fallback_root().join("data"),
            });

        let config_dir = get_env("SWARMPLAY_CONFIG_DIR")
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| match &project_dirs {
                Some(dirs) => dirs.config_dir().to_path_buf(),
                None => fallback_root().join("config"),
            });

        Self::from_dirs(data_dir, config_dir)
    }

    /// Constructs all derived paths from explicit data and configuration root directories.
    pub fn from_dirs(data_dir: PathBuf, config_dir: PathBuf) -> Self {
        let config_file = config_dir.join("config.toml");
        let outpace_data_dir = data_dir.join("outpace");
        let logs_dir = data_dir.join("logs");
        let sessions_dir = data_dir.join("sessions");
        let engine_lock_file = data_dir.join("engine.lock");
        let engine_state_file = data_dir.join("engine.json");

        Self {
            data_dir,
            config_dir,
            config_file,
            outpace_data_dir,
            logs_dir,
            sessions_dir,
            engine_lock_file,
            engine_state_file,
        }
    }

    /// Ensures all required runtime and configuration directories exist.
    ///
    /// Unix: each directory is private (`0700`, existing ones are tightened) and must belong to
    /// the current user. They hold the player IPC socket, engine state and logs; another local
    /// user must not be able to read them or send commands to the player.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [
            &self.data_dir,
            &self.config_dir,
            &self.outpace_data_dir,
            &self.logs_dir,
            &self.sessions_dir,
        ] {
            fs::create_dir_all(dir)?;
            make_private(dir)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn make_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = fs::symlink_metadata(dir)?;
    // SAFETY: `getuid` has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a directory owned by the current user",
                dir.display()
            ),
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn make_private(_dir: &Path) -> std::io::Result<()> {
    // Windows: the per-user profile folders already carry a user-only ACL.
    Ok(())
}

fn current_user_tag() -> String {
    #[cfg(unix)]
    {
        // SAFETY: `getuid` has no preconditions and cannot fail.
        unsafe { libc::getuid() }.to_string()
    }
    #[cfg(not(unix))]
    {
        env::var("USERNAME").unwrap_or_else(|_| "user".to_owned())
    }
}

/// Errors produced while loading, parsing, or saving configuration.
#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    Serialize(Box<toml::ser::Error>),
    InvalidEnv {
        var: &'static str,
        value: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "I/O error for {}: {}", path.display(), source)
            }
            Self::Parse { path, source } => {
                write!(f, "failed to parse {}: {}", path.display(), source)
            }
            Self::Serialize(source) => write!(f, "failed to serialize config: {source}"),
            Self::InvalidEnv { var, value } => {
                write!(f, "invalid value for {var}: {value:?}")
            }
        }
    }
}

impl Error for ConfigError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source.as_ref()),
            Self::Serialize(source) => Some(source.as_ref()),
            Self::InvalidEnv { .. } => None,
        }
    }
}

impl AppConfig {
    /// Loads configuration from `paths.config_file` (falling back to defaults if absent)
    /// and applies `SWARMPLAY_*` environment overrides.
    pub fn load(paths: &AppPaths) -> Result<Self, ConfigError> {
        let mut config = Self::load_from_file(&paths.config_file)?;
        config.apply_env_overrides()?;
        Ok(config)
    }

    /// Loads configuration from a specific TOML path without applying environment overrides.
    pub fn load_from_file(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(contents) => toml::from_str(&contents).map_err(|source| ConfigError::Parse {
                path: path.to_path_buf(),
                source: Box::new(source),
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Io {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Writes the configuration to `paths.config_file`, creating parent directories if needed.
    pub fn save(&self, paths: &AppPaths) -> Result<(), ConfigError> {
        if let Some(parent) = paths.config_file.parent() {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|source| ConfigError::Serialize(Box::new(source)))?;
        // Atomic: a crash or a second launcher never sees a half-written file.
        crate::private_fs::write_atomic_private(&paths.config_file, body.as_bytes()).map_err(
            |source| ConfigError::Io {
                path: paths.config_file.clone(),
                source,
            },
        )
    }

    /// Applies environment variable overrides (`SWARMPLAY_GRACE_SECS`,
    /// `SWARMPLAY_PREBUFFER_MS`, `SWARMPLAY_ENABLE_INBOUND`).
    pub fn apply_env_overrides(&mut self) -> Result<(), ConfigError> {
        self.apply_env_overrides_with(|key| env::var(key).ok())
    }

    fn apply_env_overrides_with<F>(&mut self, mut get_env: F) -> Result<(), ConfigError>
    where
        F: FnMut(&str) -> Option<String>,
    {
        if let Some(raw) = get_env("SWARMPLAY_GRACE_SECS") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.grace_period_secs =
                    trimmed
                        .parse::<u64>()
                        .map_err(|_| ConfigError::InvalidEnv {
                            var: "SWARMPLAY_GRACE_SECS",
                            value: raw,
                        })?;
            }
        }

        if let Some(raw) = get_env("SWARMPLAY_PREBUFFER_MS") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("default") {
                    self.prebuffer_ms = None;
                } else {
                    let parsed = trimmed
                        .parse::<u64>()
                        .map_err(|_| ConfigError::InvalidEnv {
                            var: "SWARMPLAY_PREBUFFER_MS",
                            value: raw,
                        })?;
                    self.prebuffer_ms = Some(parsed);
                }
            }
        }

        if let Some(raw) = get_env("SWARMPLAY_ENABLE_INBOUND") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.enable_inbound = parse_bool_env(trimmed).ok_or(ConfigError::InvalidEnv {
                    var: "SWARMPLAY_ENABLE_INBOUND",
                    value: raw,
                })?;
            }
        }

        Ok(())
    }
}

fn parse_bool_env(raw: &str) -> Option<bool> {
    if raw == "1" || raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("yes") {
        Some(true)
    } else if raw == "0" || raw.eq_ignore_ascii_case("false") || raw.eq_ignore_ascii_case("no") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        env::temp_dir().join(format!("swarmplay-config-test-{name}-{nanos}"))
    }

    #[test]
    fn defaults_match_contract() {
        let cfg = AppConfig::default();
        assert!(!cfg.enable_inbound);
        assert!(cfg.enable_seeding);
        assert_eq!(cfg.peer_listen, "0.0.0.0:8621");
        assert_eq!(cfg.prebuffer_ms, None);
        assert_eq!(cfg.preferred_port, 0);
        assert_eq!(cfg.grace_period_secs, 15);
        assert!(!cfg.multi_window);
    }

    #[test]
    fn toml_round_trip_and_partial_deserialization() {
        let root = unique_temp_dir("roundtrip");
        let paths = AppPaths::from_dirs(root.join("data"), root.join("config"));
        let original = AppConfig {
            enable_inbound: true,
            enable_seeding: false,
            peer_listen: "127.0.0.1:9999".to_owned(),
            prebuffer_ms: Some(12000),
            preferred_port: 16880,
            grace_period_secs: 30,
            multi_window: true,
        };

        original.save(&paths).expect("save config");
        let loaded = AppConfig::load_from_file(&paths.config_file).expect("load config");
        assert_eq!(loaded, original);

        fs::write(&paths.config_file, "preferred_port = 16890\n").expect("write partial toml");
        let partial = AppConfig::load_from_file(&paths.config_file).expect("load partial config");
        assert_eq!(partial.preferred_port, 16890);
        assert_eq!(partial.grace_period_secs, 15);
        assert!(partial.enable_seeding);

        // Files from earlier versions keep loading: the removed `check_for_updates` key is ignored.
        fs::write(
            &paths.config_file,
            "check_for_updates = true\nmulti_window = true\n",
        )
        .expect("write old toml");
        let old = AppConfig::load_from_file(&paths.config_file).expect("load old config");
        assert!(old.multi_window);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn paths_resolve_respects_env_overrides() {
        let data = PathBuf::from("custom-data");
        let config = PathBuf::from("custom-config");
        let paths = AppPaths::resolve_with(|key| match key {
            "SWARMPLAY_DATA_DIR" => Some(data.clone()),
            "SWARMPLAY_CONFIG_DIR" => Some(config.clone()),
            _ => None,
        });

        assert_eq!(paths.data_dir, data);
        assert_eq!(paths.config_dir, config);
        assert_eq!(paths.config_file, config.join("config.toml"));
        assert_eq!(paths.outpace_data_dir, data.join("outpace"));
        assert_eq!(paths.logs_dir, data.join("logs"));
        assert_eq!(paths.sessions_dir, data.join("sessions"));
        assert_eq!(paths.engine_lock_file, data.join("engine.lock"));
        assert_eq!(paths.engine_state_file, data.join("engine.json"));
    }

    #[test]
    fn env_overrides_update_config_and_reject_invalid_values() {
        let mut cfg = AppConfig::default();
        cfg.apply_env_overrides_with(|key| match key {
            "SWARMPLAY_GRACE_SECS" => Some("45".to_owned()),
            "SWARMPLAY_PREBUFFER_MS" => Some("5000".to_owned()),
            "SWARMPLAY_ENABLE_INBOUND" => Some("1".to_owned()),
            _ => None,
        })
        .expect("valid overrides");

        assert_eq!(cfg.grace_period_secs, 45);
        assert_eq!(cfg.prebuffer_ms, Some(5000));
        assert!(cfg.enable_inbound);

        cfg.apply_env_overrides_with(|key| match key {
            "SWARMPLAY_PREBUFFER_MS" => Some("default".to_owned()),
            "SWARMPLAY_ENABLE_INBOUND" => Some("false".to_owned()),
            _ => None,
        })
        .expect("reset overrides");
        assert_eq!(cfg.prebuffer_ms, None);
        assert!(!cfg.enable_inbound);

        let err = cfg
            .apply_env_overrides_with(|key| match key {
                "SWARMPLAY_GRACE_SECS" => Some("not-a-number".to_owned()),
                _ => None,
            })
            .expect_err("invalid grace secs must error");
        assert!(matches!(
            err,
            ConfigError::InvalidEnv {
                var: "SWARMPLAY_GRACE_SECS",
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn ensure_dirs_makes_every_directory_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = env::temp_dir().join(format!("swarmplay-perm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        // An existing, too-open data directory (older version or a umask of 002) is tightened.
        fs::create_dir_all(&data).unwrap();
        fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();

        let paths = AppPaths::from_dirs(data, root.join("config"));
        paths.ensure_dirs().expect("ensure_dirs");
        for dir in [
            &paths.data_dir,
            &paths.config_dir,
            &paths.outpace_data_dir,
            &paths.logs_dir,
            &paths.sessions_dir,
        ] {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", dir.display());
        }
        let _ = fs::remove_dir_all(root);
    }
}
