//! Per-user freedesktop handler for `acestream://` links and `.acelive` files (Linux and other XDG desktops).
//!
//! Registration writes the desktop entry, MIME type definition (for portable copies), and
//! `mimeapps.list` defaults without running a shell:
//!
//! - `$XDG_DATA_HOME/applications/swarmplay.desktop` with
//!   `MimeType=x-scheme-handler/acestream;application/x-acelive;`, `Exec="<absolute exe>" %u`,
//!   and the `X-Swarmplay-Managed=true` ownership marker;
//! - `$XDG_DATA_HOME/mime/packages/swarmplay-acelive.xml` (when not provided by a package);
//! - `x-scheme-handler/acestream=swarmplay.desktop` and
//!   `application/x-acelive=swarmplay.desktop` in `[Default Applications]` (and
//!   `[Added Associations]`) of `$XDG_CONFIG_HOME/mimeapps.list`.
//!
//! The status follows the lookup order of the freedesktop "Association between MIME types
//! and applications" specification, so it reports what GIO, KDE and `xdg-open` will launch.
//! See ADR 0007 for why this edits `mimeapps.list` instead of running `xdg-mime`.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{ProtocolError, RegistrationStatus};

/// Icon written for portable copies, same file the packages install into hicolor.
const ICON_PNG: &[u8] = include_bytes!("../../assets/icon/png/swarmplay-256.png");
const ICON_SUBPATH: &str = "icons/hicolor/256x256/apps/swarmplay.png";
/// Shared-mime-info definition written for portable copies, same file the packages install.
const ACELIVE_MIME_XML: &[u8] = include_bytes!("../../packaging/linux/swarmplay-acelive.xml");
const ACELIVE_MIME_SUBPATH: &str = "mime/packages/swarmplay-acelive.xml";

/// MIME type that desktops use for the stream link scheme.
pub const SCHEME_MIME_TYPE: &str = "x-scheme-handler/acestream";
/// MIME type for `.acelive` stream files.
pub const ACELIVE_MIME_TYPE: &str = "application/x-acelive";
/// Desktop file id Swarmplay registers.
pub const DESKTOP_ID: &str = "swarmplay.desktop";

const REGISTERED_MIME_TYPES: [&str; 2] = [SCHEME_MIME_TYPE, ACELIVE_MIME_TYPE];

const MANAGED_KEY: &str = "X-Swarmplay-Managed";
const DESKTOP_ENTRY_GROUP: &str = "Desktop Entry";
const DEFAULT_GROUP: &str = "Default Applications";
const ADDED_GROUP: &str = "Added Associations";
const MIMEAPPS_FILE: &str = "mimeapps.list";

/// XDG base directories and current desktop names used for the handler lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XdgDirs {
    pub config_home: PathBuf,
    pub config_dirs: Vec<PathBuf>,
    pub data_home: PathBuf,
    pub data_dirs: Vec<PathBuf>,
    /// Lower-case `XDG_CURRENT_DESKTOP` entries (for `<desktop>-mimeapps.list`).
    pub desktops: Vec<String>,
}

impl XdgDirs {
    /// Resolves the directories from the process environment (XDG Base Directory spec).
    pub fn from_env() -> Result<Self, ProtocolError> {
        Self::from_lookup(|key| env::var_os(key))
    }

    fn from_lookup<F>(get: F) -> Result<Self, ProtocolError>
    where
        F: Fn(&str) -> Option<OsString>,
    {
        // The spec says relative paths in these variables are invalid and must be ignored.
        let absolute = |key: &str| get(key).map(PathBuf::from).filter(|p| p.is_absolute());
        let list = |key: &str, default: &str| -> Vec<PathBuf> {
            let raw = get(key).filter(|v| !v.is_empty());
            let parsed: Vec<PathBuf> = match &raw {
                Some(value) => env::split_paths(value)
                    .filter(|p| p.is_absolute())
                    .collect(),
                None => Vec::new(),
            };
            if parsed.is_empty() {
                env::split_paths(default).collect()
            } else {
                parsed
            }
        };
        let home = || {
            absolute("HOME").ok_or_else(|| {
                ProtocolError::Io(io::Error::new(
                    ErrorKind::NotFound,
                    "HOME is not set to an absolute path",
                ))
            })
        };

        let config_home = match absolute("XDG_CONFIG_HOME") {
            Some(path) => path,
            None => home()?.join(".config"),
        };
        let data_home = match absolute("XDG_DATA_HOME") {
            Some(path) => path,
            None => home()?.join(".local").join("share"),
        };
        let desktops = get("XDG_CURRENT_DESKTOP")
            .and_then(|v| v.into_string().ok())
            .map(|v| {
                v.split(':')
                    .map(|d| d.trim().to_ascii_lowercase())
                    // Used in a file name (`<desktop>-mimeapps.list`): no `/` or `..`.
                    .filter(|d| {
                        !d.is_empty()
                            && d.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(Self {
            config_home,
            config_dirs: list("XDG_CONFIG_DIRS", "/etc/xdg"),
            data_home,
            data_dirs: list("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            desktops,
        })
    }

    /// `$XDG_DATA_HOME/icons/hicolor/256x256/apps/swarmplay.png`.
    pub fn user_icon_file(&self) -> PathBuf {
        self.data_home.join(ICON_SUBPATH)
    }

    /// Whether an installed package already provides the icon in a system data directory.
    fn system_has_icon(&self) -> bool {
        self.data_dirs
            .iter()
            .any(|dir| dir.join(ICON_SUBPATH).is_file())
    }

    /// `$XDG_DATA_HOME/mime/packages/swarmplay-acelive.xml`.
    pub fn user_acelive_mime_file(&self) -> PathBuf {
        self.data_home.join(ACELIVE_MIME_SUBPATH)
    }

    /// Whether an installed package already provides the `.acelive` MIME definition.
    fn system_has_acelive_mime(&self) -> bool {
        self.data_dirs
            .iter()
            .any(|dir| dir.join(ACELIVE_MIME_SUBPATH).is_file())
    }

    /// `$XDG_DATA_HOME/applications/swarmplay.desktop`.
    pub fn user_desktop_file(&self) -> PathBuf {
        self.data_home.join("applications").join(DESKTOP_ID)
    }

    /// `$XDG_CONFIG_HOME/mimeapps.list`, the file registration writes.
    pub fn user_mimeapps(&self) -> PathBuf {
        self.config_home.join(MIMEAPPS_FILE)
    }

    /// `$XDG_CONFIG_HOME/<desktop>-mimeapps.list` files, which take precedence over
    /// `$XDG_CONFIG_HOME/mimeapps.list`.
    fn user_desktop_mimeapps(&self) -> Vec<PathBuf> {
        self.desktops
            .iter()
            .map(|d| self.config_home.join(format!("{d}-{MIMEAPPS_FILE}")))
            .collect()
    }

    /// Every `mimeapps.list` in lookup order (most important first).
    fn mimeapps_lookup_order(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.config_home.clone()];
        dirs.extend(self.config_dirs.iter().cloned());
        // Deprecated locations, still read by GIO and KDE.
        dirs.push(self.data_home.join("applications"));
        dirs.extend(self.data_dirs.iter().map(|d| d.join("applications")));

        let mut files = Vec::new();
        for dir in dirs {
            for desktop in &self.desktops {
                files.push(dir.join(format!("{desktop}-{MIMEAPPS_FILE}")));
            }
            files.push(dir.join(MIMEAPPS_FILE));
        }
        files
    }

    /// Resolves an installed desktop file id (user data dir first, then system data dirs).
    fn find_desktop_file(&self, id: &str) -> Option<PathBuf> {
        if !is_plain_desktop_id(id) {
            return None;
        }
        std::iter::once(&self.data_home)
            .chain(self.data_dirs.iter())
            .map(|dir| dir.join("applications").join(id))
            .find(|path| path.is_file())
    }
}

/// Inspects which application currently opens `acestream://` links for this user.
pub fn registration_status() -> Result<RegistrationStatus, ProtocolError> {
    registration_status_in(&XdgDirs::from_env()?)
}

/// Returns `true` when Swarmplay's managed desktop file is the effective handler.
pub fn is_registered() -> Result<bool, ProtocolError> {
    is_registered_in(&XdgDirs::from_env()?)
}

/// Makes `exe_path` the per-user handler for `acestream://` links.
pub fn register(exe_path: &Path) -> Result<(), ProtocolError> {
    register_in(&XdgDirs::from_env()?, exe_path)
}

/// Removes Swarmplay's per-user handler if and only if Swarmplay owns it.
pub fn unregister() -> Result<(), ProtocolError> {
    unregister_in(&XdgDirs::from_env()?)
}

/// Effective default handler: the first installed desktop id listed for the scheme in the
/// `[Default Applications]` group of the first `mimeapps.list` that mentions it.
fn effective_default(dirs: &XdgDirs) -> Result<Option<(String, PathBuf)>, ProtocolError> {
    for file in dirs.mimeapps_lookup_order() {
        let Some(text) = read_optional(&file)? else {
            continue;
        };
        let Some(value) = KeyFile::parse(&text).get(DEFAULT_GROUP, SCHEME_MIME_TYPE) else {
            continue;
        };
        // Uninstalled ids are skipped and the lookup continues (spec: "Default Application").
        for id in split_list(&value) {
            if let Some(path) = dirs.find_desktop_file(&id) {
                return Ok(Some((id, path)));
            }
        }
    }
    Ok(None)
}

/// Status relative to the given XDG directories (`Swarmplay`, `Other`, or `NotRegistered`).
pub fn registration_status_in(dirs: &XdgDirs) -> Result<RegistrationStatus, ProtocolError> {
    let Some((id, path)) = effective_default(dirs)? else {
        return Ok(RegistrationStatus::NotRegistered);
    };
    let entry = KeyFile::parse(&read_optional(&path)?.unwrap_or_default());
    let exec = entry.get(DESKTOP_ENTRY_GROUP, "Exec").unwrap_or_default();
    let managed = is_true(entry.get(DESKTOP_ENTRY_GROUP, MANAGED_KEY));

    if id == DESKTOP_ID || managed || command_targets_swarmplay(&exec) {
        if exec.trim().is_empty() {
            return Ok(RegistrationStatus::NotRegistered);
        }
        Ok(RegistrationStatus::Swarmplay { command: exec })
    } else {
        let command = if exec.trim().is_empty() { id } else { exec };
        Ok(RegistrationStatus::Other { command })
    }
}

/// `true` when the effective handler is Swarmplay's managed desktop file with an `Exec` line.
pub fn is_registered_in(dirs: &XdgDirs) -> Result<bool, ProtocolError> {
    let Some((_, path)) = effective_default(dirs)? else {
        return Ok(false);
    };
    let entry = KeyFile::parse(&read_optional(&path)?.unwrap_or_default());
    Ok(is_true(entry.get(DESKTOP_ENTRY_GROUP, MANAGED_KEY))
        && entry
            .get(DESKTOP_ENTRY_GROUP, "Exec")
            .is_some_and(|exec| !exec.trim().is_empty()))
}

/// Writes the managed desktop file and makes it the default `acestream://` and `.acelive` handler.
pub fn register_in(dirs: &XdgDirs, exe_path: &Path) -> Result<(), ProtocolError> {
    let exec_program = desktop_exec_program(exe_path)?;
    write_atomic(
        &dirs.user_desktop_file(),
        desktop_entry_contents(&exec_program).as_bytes(),
    )?;

    // A portable copy (AppImage, `.tar.gz`) has no package that installs `Icon=swarmplay`
    // or the shared-mime-info definition for `.acelive`.
    if !dirs.system_has_icon() {
        write_atomic(&dirs.user_icon_file(), ICON_PNG)?;
    }
    if !dirs.system_has_acelive_mime() {
        write_atomic(&dirs.user_acelive_mime_file(), ACELIVE_MIME_XML)?;
        update_mime_database(&dirs.data_home.join("mime"));
    }

    edit_mimeapps(&dirs.user_mimeapps(), true, |file| {
        for mime in REGISTERED_MIME_TYPES {
            file.set(DEFAULT_GROUP, mime, &format!("{DESKTOP_ID};"));
            let mut added = split_list(&file.get(ADDED_GROUP, mime).unwrap_or_default());
            added.retain(|id| id != DESKTOP_ID);
            added.insert(0, DESKTOP_ID.to_owned());
            file.set(ADDED_GROUP, mime, &join_list(&added));
        }
    })?;
    // A desktop-specific file in the same directory would still win; the user asked for
    // Swarmplay, so point an existing default entry there at it too.
    for path in dirs.user_desktop_mimeapps() {
        edit_mimeapps(&path, false, |file| {
            for mime in REGISTERED_MIME_TYPES {
                if file.get(DEFAULT_GROUP, mime).is_some() {
                    file.set(DEFAULT_GROUP, mime, &format!("{DESKTOP_ID};"));
                }
            }
        })?;
    }
    Ok(())
}

/// Removes Swarmplay's association and managed desktop file, but only while Swarmplay is the
/// effective handler. Another application's registration is left untouched.
pub fn unregister_in(dirs: &XdgDirs) -> Result<(), ProtocolError> {
    if !matches!(
        registration_status_in(dirs)?,
        RegistrationStatus::Swarmplay { .. }
    ) {
        return Ok(());
    }

    let mut files = dirs.user_desktop_mimeapps();
    files.push(dirs.user_mimeapps());
    for path in files {
        edit_mimeapps(&path, false, |file| {
            for group in [DEFAULT_GROUP, ADDED_GROUP] {
                for mime in REGISTERED_MIME_TYPES {
                    let Some(value) = file.get(group, mime) else {
                        continue;
                    };
                    let mut ids = split_list(&value);
                    ids.retain(|id| id != DESKTOP_ID);
                    if ids.is_empty() {
                        file.remove(group, mime);
                    } else {
                        file.set(group, mime, &join_list(&ids));
                    }
                }
            }
        })?;
    }

    let desktop_file = dirs.user_desktop_file();
    if let Some(text) = read_optional(&desktop_file)?
        && is_true(KeyFile::parse(&text).get(DESKTOP_ENTRY_GROUP, MANAGED_KEY))
    {
        remove_file_if_exists(&desktop_file)?;
    }
    // Only the icon and MIME definition this version wrote (same bytes); anything else is left alone.
    let icon = dirs.user_icon_file();
    if read_bytes_optional(&icon)?.is_some_and(|bytes| bytes == ICON_PNG) {
        remove_file_if_exists(&icon)?;
    }
    let mime_file = dirs.user_acelive_mime_file();
    if read_bytes_optional(&mime_file)?.is_some_and(|bytes| bytes == ACELIVE_MIME_XML)
        && remove_file_if_exists(&mime_file)?
    {
        update_mime_database(&dirs.data_home.join("mime"));
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<bool, ProtocolError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ProtocolError::Io(err)),
    }
}

/// Best-effort `update-mime-database` invocation; ignored if missing or if it fails.
fn update_mime_database(mime_dir: &Path) {
    let _ = Command::new("update-mime-database")
        .arg(mime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn read_bytes_optional(path: &Path) -> Result<Option<Vec<u8>>, ProtocolError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ProtocolError::Io(err)),
    }
}

/// Desktop entry written for the managed handler. It stays visible in the application menu
/// because it has the same id as (and so replaces) a packaged `swarmplay.desktop`.
fn desktop_entry_contents(exec_program: &str) -> String {
    format!(
        "[{DESKTOP_ENTRY_GROUP}]\n\
         Type=Application\n\
         Name=Swarmplay\n\
         GenericName=P2P live stream player\n\
         Comment=Play P2P live stream links with mpv\n\
         Exec={exec_program} %u\n\
         TryExec={try_exec}\n\
         Icon=swarmplay\n\
         StartupWMClass=swarmplay\n\
         Terminal=false\n\
         Categories=AudioVideo;Video;Player;\n\
         MimeType={SCHEME_MIME_TYPE};{ACELIVE_MIME_TYPE};\n\
         {MANAGED_KEY}=true\n",
        try_exec = exec_program.trim_matches('"').replace("%%", "%"),
    )
}

/// Validates `exe_path` and quotes it for an `Exec=` line (Desktop Entry spec, "The Exec key").
///
/// Characters that need two levels of escaping (`"`, `` ` ``, `$`, `\`) and control characters
/// are rejected instead of escaped; `%` is doubled because it starts a field code.
fn desktop_exec_program(exe_path: &Path) -> Result<String, ProtocolError> {
    let raw = exe_path
        .to_str()
        .ok_or_else(|| ProtocolError::InvalidExecutablePath("non-UTF-8 path".to_owned()))?;
    if raw.trim().is_empty() {
        return Err(ProtocolError::InvalidExecutablePath(
            "path is empty".to_owned(),
        ));
    }
    if !exe_path.is_absolute() {
        return Err(ProtocolError::InvalidExecutablePath(
            "path is not absolute".to_owned(),
        ));
    }
    if raw
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '`' | '$' | '\\'))
    {
        return Err(ProtocolError::InvalidExecutablePath(
            "path contains control characters, quotes, `$` or backslashes".to_owned(),
        ));
    }
    Ok(format!("\"{}\"", raw.replace('%', "%%")))
}

/// `true` when an `Exec=` command line starts the `swarmplay` launcher.
fn command_targets_swarmplay(command: &str) -> bool {
    let trimmed = command.trim_start();
    let program = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.split_once('"') {
            Some((quoted, _)) => quoted,
            None => return false,
        }
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "swarmplay")
}

/// Desktop file ids that map 1:1 to a file name (no path separators, `.desktop` suffix).
fn is_plain_desktop_id(id: &str) -> bool {
    id.ends_with(".desktop") && !id.contains('/') && id != ".desktop" && !id.starts_with('.')
}

fn is_true(value: Option<String>) -> bool {
    value.is_some_and(|v| v.trim() == "true")
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

fn join_list(ids: &[String]) -> String {
    let mut out = String::new();
    for id in ids {
        out.push_str(id);
        out.push(';');
    }
    out
}

fn read_optional(path: &Path) -> Result<Option<String>, ProtocolError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(ProtocolError::Io(err)),
    }
}

/// Applies `edit` to a `mimeapps.list`; writes only when the content changes. A missing file
/// is created only when `create` is set.
fn edit_mimeapps<F>(path: &Path, create: bool, edit: F) -> Result<(), ProtocolError>
where
    F: FnOnce(&mut KeyFile),
{
    let original = match read_optional(path)? {
        Some(text) => text,
        None if create => String::new(),
        None => return Ok(()),
    };
    let mut file = KeyFile::parse(&original);
    edit(&mut file);
    let updated = file.render();
    if updated != original {
        write_atomic(path, updated.as_bytes())?;
    }
    Ok(())
}

/// Writes `contents` to a temp file in the same directory, then renames it over `path`.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), ProtocolError> {
    let dir = path.parent().ok_or_else(|| {
        ProtocolError::Io(io::Error::new(
            ErrorKind::InvalidInput,
            "path has no parent",
        ))
    })?;
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("swarmplay");
    let tmp = dir.join(format!(".{name}.swarmplay-tmp-{}", std::process::id()));
    let result = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(ProtocolError::Io)
}

/// Minimal line-preserving editor for desktop-entry style key files (`mimeapps.list`,
/// `.desktop`). Comments, unknown groups and keys are kept as they are.
struct KeyFile {
    lines: Vec<String>,
}

impl KeyFile {
    fn parse(text: &str) -> Self {
        Self {
            lines: text.lines().map(str::to_owned).collect(),
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    fn group_name(line: &str) -> Option<&str> {
        let trimmed = line.trim();
        trimmed.strip_prefix('[')?.strip_suffix(']')
    }

    fn key_value(line: &str) -> Option<(&str, &str)> {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return None;
        }
        let (key, value) = trimmed.split_once('=')?;
        Some((key.trim_end(), value.trim_start()))
    }

    /// Line range `(header, end)` of the first group named `group`.
    fn group_range(&self, group: &str) -> Option<(usize, usize)> {
        let start = self
            .lines
            .iter()
            .position(|l| Self::group_name(l) == Some(group))?;
        let end = self.lines[start + 1..]
            .iter()
            .position(|l| Self::group_name(l).is_some())
            .map_or(self.lines.len(), |offset| start + 1 + offset);
        Some((start, end))
    }

    fn find(&self, group: &str, key: &str) -> Option<usize> {
        let (start, end) = self.group_range(group)?;
        (start + 1..end).find(|&i| Self::key_value(&self.lines[i]).is_some_and(|(k, _)| k == key))
    }

    fn get(&self, group: &str, key: &str) -> Option<String> {
        let index = self.find(group, key)?;
        Self::key_value(&self.lines[index]).map(|(_, v)| v.to_owned())
    }

    fn set(&mut self, group: &str, key: &str, value: &str) {
        let line = format!("{key}={value}");
        if let Some(index) = self.find(group, key) {
            self.lines[index] = line;
            return;
        }
        match self.group_range(group) {
            Some((start, end)) => {
                // Insert after the group's last non-blank line.
                let mut at = end;
                while at > start + 1 && self.lines[at - 1].trim().is_empty() {
                    at -= 1;
                }
                self.lines.insert(at, line);
            }
            None => {
                if self.lines.last().is_some_and(|l| !l.trim().is_empty()) {
                    self.lines.push(String::new());
                }
                self.lines.push(format!("[{group}]"));
                self.lines.push(line);
            }
        }
    }

    fn remove(&mut self, group: &str, key: &str) {
        if let Some(index) = self.find(group, key) {
            self.lines.remove(index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempXdg {
        root: PathBuf,
        dirs: XdgDirs,
    }

    impl TempXdg {
        fn new(desktops: &[&str]) -> Self {
            let root = env::temp_dir().join(format!(
                "swarmplay-xdg-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            let dirs = XdgDirs {
                config_home: root.join("config"),
                config_dirs: vec![root.join("etc-xdg")],
                data_home: root.join("data"),
                data_dirs: vec![root.join("usr-share")],
                desktops: desktops.iter().map(|d| (*d).to_owned()).collect(),
            };
            Self { root, dirs }
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.root.join(rel)).unwrap_or_default()
        }

        /// Installs another application that claims the scheme and makes it the default.
        fn install_other_default(&self) {
            self.write(
                "usr-share/applications/other-player.desktop",
                "[Desktop Entry]\nType=Application\nName=Other\nExec=/usr/bin/other-player %u\nMimeType=x-scheme-handler/acestream;\n",
            );
            self.write(
                "config/mimeapps.list",
                "# user associations\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/acestream=other-player.desktop\n\n[Added Associations]\nimage/png=viewer.desktop;\n",
            );
        }
    }

    impl Drop for TempXdg {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    const EXE: &str = "/opt/Swarm Play/swarmplay";

    #[test]
    fn portable_registration_installs_and_removes_its_icon_and_mime_xml() {
        let xdg = TempXdg::new(&[]);
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();
        let icon = xdg.dirs.user_icon_file();
        let mime_xml = xdg.dirs.user_acelive_mime_file();
        assert_eq!(fs::read(&icon).unwrap(), ICON_PNG);
        assert_eq!(fs::read(&mime_xml).unwrap(), ACELIVE_MIME_XML);
        assert!(
            xdg.read("data/applications/swarmplay.desktop")
                .contains("\nStartupWMClass=swarmplay\n")
        );
        unregister_in(&xdg.dirs).unwrap();
        assert!(!icon.exists());
        assert!(!mime_xml.exists());

        // A package already ships the icon and MIME definition: nothing is written to user data.
        let packaged = TempXdg::new(&[]);
        packaged.write(&format!("usr-share/{ICON_SUBPATH}"), "png");
        packaged.write(&format!("usr-share/{ACELIVE_MIME_SUBPATH}"), "xml");
        register_in(&packaged.dirs, Path::new(EXE)).unwrap();
        assert!(!packaged.dirs.user_icon_file().exists());
        assert!(!packaged.dirs.user_acelive_mime_file().exists());

        // Custom user files are not removed on unregister.
        let custom = TempXdg::new(&[]);
        register_in(&custom.dirs, Path::new(EXE)).unwrap();
        fs::write(custom.dirs.user_icon_file(), b"custom").unwrap();
        fs::write(custom.dirs.user_acelive_mime_file(), b"custom").unwrap();
        unregister_in(&custom.dirs).unwrap();
        assert!(custom.dirs.user_icon_file().exists());
        assert!(custom.dirs.user_acelive_mime_file().exists());
    }

    #[test]
    fn empty_environment_is_not_registered() {
        let xdg = TempXdg::new(&[]);
        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::NotRegistered
        );
        assert!(!is_registered_in(&xdg.dirs).unwrap());
        // Unregister of nothing is a no-op that creates no files.
        unregister_in(&xdg.dirs).unwrap();
        assert!(!xdg.root.exists());
    }

    #[test]
    fn register_writes_desktop_file_and_default_then_unregister_removes_them() {
        let xdg = TempXdg::new(&[]);
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();

        let desktop = xdg.read("data/applications/swarmplay.desktop");
        assert!(desktop.starts_with("[Desktop Entry]\n"), "{desktop}");
        assert!(desktop.contains("\nExec=\"/opt/Swarm Play/swarmplay\" %u\n"));
        assert!(desktop.contains("\nTryExec=/opt/Swarm Play/swarmplay\n"));
        assert!(desktop.contains("\nMimeType=x-scheme-handler/acestream;application/x-acelive;\n"));
        assert!(desktop.contains("\nIcon=swarmplay\n"));
        assert!(desktop.contains("\nX-Swarmplay-Managed=true\n"));
        assert_eq!(
            fs::read(xdg.dirs.user_acelive_mime_file()).unwrap(),
            ACELIVE_MIME_XML
        );

        let mimeapps = xdg.read("config/mimeapps.list");
        assert_eq!(
            mimeapps,
            "[Default Applications]\nx-scheme-handler/acestream=swarmplay.desktop;\napplication/x-acelive=swarmplay.desktop;\n\n[Added Associations]\nx-scheme-handler/acestream=swarmplay.desktop;\napplication/x-acelive=swarmplay.desktop;\n"
        );

        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::Swarmplay {
                command: "\"/opt/Swarm Play/swarmplay\" %u".to_owned()
            }
        );
        assert!(is_registered_in(&xdg.dirs).unwrap());

        unregister_in(&xdg.dirs).unwrap();
        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::NotRegistered
        );
        assert!(!xdg.dirs.user_desktop_file().exists());
        assert!(!xdg.dirs.user_acelive_mime_file().exists());
        assert_eq!(
            xdg.read("config/mimeapps.list"),
            "[Default Applications]\n\n[Added Associations]\n"
        );
    }

    #[test]
    fn other_handler_is_reported_and_never_removed_by_unregister() {
        let xdg = TempXdg::new(&[]);
        xdg.install_other_default();
        let before = xdg.read("config/mimeapps.list");

        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::Other {
                command: "/usr/bin/other-player %u".to_owned()
            }
        );
        assert!(!is_registered_in(&xdg.dirs).unwrap());

        unregister_in(&xdg.dirs).unwrap();
        assert_eq!(xdg.read("config/mimeapps.list"), before);
        assert!(
            xdg.root
                .join("usr-share/applications/other-player.desktop")
                .is_file()
        );
    }

    #[test]
    fn register_over_other_handler_preserves_unrelated_entries() {
        let xdg = TempXdg::new(&[]);
        xdg.install_other_default();
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();

        assert!(is_registered_in(&xdg.dirs).unwrap());
        assert_eq!(
            xdg.read("config/mimeapps.list"),
            "# user associations\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/acestream=swarmplay.desktop;\napplication/x-acelive=swarmplay.desktop;\n\n[Added Associations]\nimage/png=viewer.desktop;\nx-scheme-handler/acestream=swarmplay.desktop;\napplication/x-acelive=swarmplay.desktop;\n"
        );

        // Unregister removes only Swarmplay's entries. The other application stays installed
        // but is no longer the explicit default, so the scheme is unowned.
        unregister_in(&xdg.dirs).unwrap();
        assert_eq!(
            xdg.read("config/mimeapps.list"),
            "# user associations\n[Default Applications]\ntext/html=firefox.desktop\n\n[Added Associations]\nimage/png=viewer.desktop;\n"
        );
    }

    #[test]
    fn handler_taken_over_by_another_app_is_left_alone() {
        let xdg = TempXdg::new(&[]);
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();
        // Another program becomes the default afterwards and leaves our desktop file behind.
        xdg.write(
            "usr-share/applications/other-player.desktop",
            "[Desktop Entry]\nExec=/usr/bin/other-player %u\n",
        );
        xdg.write(
            "config/mimeapps.list",
            "[Default Applications]\nx-scheme-handler/acestream=other-player.desktop;\n",
        );

        assert!(!is_registered_in(&xdg.dirs).unwrap());
        unregister_in(&xdg.dirs).unwrap();
        assert!(
            xdg.dirs.user_desktop_file().is_file(),
            "unregister must not touch anything while another app owns the scheme"
        );
        assert_eq!(
            xdg.read("config/mimeapps.list"),
            "[Default Applications]\nx-scheme-handler/acestream=other-player.desktop;\n"
        );
    }

    #[test]
    fn desktop_specific_mimeapps_wins_and_is_updated_on_register() {
        let xdg = TempXdg::new(&["kde"]);
        xdg.write(
            "usr-share/applications/other-player.desktop",
            "[Desktop Entry]\nExec=/usr/bin/other-player %u\n",
        );
        xdg.write(
            "config/kde-mimeapps.list",
            "[Default Applications]\nx-scheme-handler/acestream=other-player.desktop;\n",
        );
        assert!(matches!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::Other { .. }
        ));

        register_in(&xdg.dirs, Path::new(EXE)).unwrap();
        assert!(is_registered_in(&xdg.dirs).unwrap());
        assert_eq!(
            xdg.read("config/kde-mimeapps.list"),
            "[Default Applications]\nx-scheme-handler/acestream=swarmplay.desktop;\n"
        );

        unregister_in(&xdg.dirs).unwrap();
        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::NotRegistered
        );
    }

    #[test]
    fn uninstalled_default_ids_are_skipped_and_system_defaults_are_read() {
        let xdg = TempXdg::new(&[]);
        xdg.write(
            "usr-share/applications/other-player.desktop",
            "[Desktop Entry]\nExec=other-player %u\n",
        );
        // User default names an app that is not installed; the system default applies.
        xdg.write(
            "config/mimeapps.list",
            "[Default Applications]\nx-scheme-handler/acestream=missing.desktop;\n",
        );
        xdg.write(
            "etc-xdg/mimeapps.list",
            "[Default Applications]\nx-scheme-handler/acestream=missing.desktop;other-player.desktop;\n",
        );
        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::Other {
                command: "other-player %u".to_owned()
            }
        );
    }

    #[test]
    fn packaged_swarmplay_desktop_counts_as_swarmplay_but_not_as_managed() {
        let xdg = TempXdg::new(&[]);
        xdg.write(
            "usr-share/applications/swarmplay.desktop",
            "[Desktop Entry]\nExec=swarmplay %u\n",
        );
        xdg.write(
            "etc-xdg/mimeapps.list",
            "[Default Applications]\nx-scheme-handler/acestream=swarmplay.desktop\n",
        );
        assert_eq!(
            registration_status_in(&xdg.dirs).unwrap(),
            RegistrationStatus::Swarmplay {
                command: "swarmplay %u".to_owned()
            }
        );
        assert!(!is_registered_in(&xdg.dirs).unwrap());
        // System files are never written; unregister leaves the system entry in place.
        unregister_in(&xdg.dirs).unwrap();
        assert!(
            xdg.root
                .join("usr-share/applications/swarmplay.desktop")
                .is_file()
        );
    }

    #[test]
    fn register_is_idempotent() {
        let xdg = TempXdg::new(&[]);
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();
        let first = xdg.read("config/mimeapps.list");
        register_in(&xdg.dirs, Path::new(EXE)).unwrap();
        assert_eq!(xdg.read("config/mimeapps.list"), first);
    }

    #[test]
    fn exec_program_is_quoted_and_validated() {
        assert_eq!(
            desktop_exec_program(Path::new("/opt/a b/swarmplay")).unwrap(),
            "\"/opt/a b/swarmplay\""
        );
        assert_eq!(
            desktop_exec_program(Path::new("/opt/100%/swarmplay")).unwrap(),
            "\"/opt/100%%/swarmplay\""
        );
        for bad in [
            "",
            "swarmplay",
            "relative/swarmplay",
            "/opt/bad\"quote/swarmplay",
            "/opt/$HOME/swarmplay",
            "/opt/`x`/swarmplay",
            "/opt/back\\slash/swarmplay",
            "/opt/new\nline/swarmplay",
        ] {
            assert!(desktop_exec_program(Path::new(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn detects_swarmplay_exec_lines() {
        assert!(command_targets_swarmplay(
            "\"/opt/Swarm Play/swarmplay\" %u"
        ));
        assert!(command_targets_swarmplay("/usr/bin/swarmplay %u"));
        assert!(command_targets_swarmplay("swarmplay %u"));
        assert!(!command_targets_swarmplay("/usr/bin/other-player %u"));
        assert!(!command_targets_swarmplay("\"/opt/unterminated %u"));
        assert!(!command_targets_swarmplay(""));
    }

    #[test]
    fn xdg_dirs_follow_base_directory_defaults() {
        let dirs = XdgDirs::from_lookup(|key| match key {
            "HOME" => Some("/home/demo".into()),
            "XDG_CONFIG_HOME" => Some("relative/ignored".into()),
            "XDG_DATA_DIRS" => Some("/a/share:relative:/b/share".into()),
            "XDG_CURRENT_DESKTOP" => Some("KDE:Plasma:../../evil:a/b".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(dirs.config_home, PathBuf::from("/home/demo/.config"));
        assert_eq!(dirs.data_home, PathBuf::from("/home/demo/.local/share"));
        assert_eq!(dirs.config_dirs, vec![PathBuf::from("/etc/xdg")]);
        assert_eq!(
            dirs.data_dirs,
            vec![PathBuf::from("/a/share"), PathBuf::from("/b/share")]
        );
        assert_eq!(dirs.desktops, vec!["kde".to_owned(), "plasma".to_owned()]);
        assert!(XdgDirs::from_lookup(|_| None).is_err());
    }

    #[test]
    fn key_file_edits_preserve_layout() {
        let mut file = KeyFile::parse("# c\n[A]\nk=1\n\n[B]\nx=2\n");
        file.set("A", "n", "3");
        file.set("C", "y", "4");
        file.remove("B", "x");
        assert_eq!(file.render(), "# c\n[A]\nk=1\nn=3\n\n[B]\n\n[C]\ny=4\n");
        assert_eq!(file.get("A", "k").as_deref(), Some("1"));
        assert_eq!(file.get("B", "k"), None);
    }
}
