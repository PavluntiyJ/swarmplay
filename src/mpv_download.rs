//! Pinned SHA-256-verified Windows `mpv` downloader and atomic `.7z` extractor.

use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::dialogs::ask_retry;
use crate::http::{HttpTimeouts, build_http_agent};
use crate::logging::Logger;
use crate::progress_window::{Phase, ProgressWindow};
use crate::{APP_NAME, APP_VERSION};

const THIRD_PARTY_TOML: &str = include_str!("../third-party.toml");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK_SIZE: usize = 64 * 1024;

#[derive(Debug, Deserialize)]
struct ThirdPartyManifest {
    outpace: PinnedComponentVersion,
    uosc: PinnedComponentVersion,
    mpv_windows: PinnedMpvSpec,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PinnedComponentVersion {
    pub version: String,
}

/// Pinned component versions embedded from `third-party.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedVersions {
    pub outpace: String,
    pub uosc: String,
    pub mpv_windows: PinnedMpvSpec,
}

/// Pinned Windows `mpv` archive specification loaded from `third-party.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PinnedMpvSpec {
    pub version: String,
    pub archive: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub exe_sha256: Option<String>,
}

/// Returns the pinned `[mpv_windows]` specification embedded from `third-party.toml`.
pub fn pinned_mpv_spec() -> PinnedMpvSpec {
    pinned_versions().mpv_windows
}

/// Returns all pinned upstream versions embedded from `third-party.toml`.
pub fn pinned_versions() -> PinnedVersions {
    let manifest: ThirdPartyManifest =
        toml::from_str(THIRD_PARTY_TOML).expect("valid embedded third-party.toml");
    PinnedVersions {
        outpace: manifest.outpace.version,
        uosc: manifest.uosc.version,
        mpv_windows: manifest.mpv_windows,
    }
}

/// Errors returned while downloading, verifying, or extracting `mpv`.
#[derive(Debug)]
pub enum DownloadError {
    Network(String),
    ChecksumMismatch {
        expected: String,
        actual: String,
    },
    Extraction(String),
    Io(io::Error),
    /// The user clicked Cancel in the progress window.
    Cancelled,
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "download cancelled by the user"),
            Self::Network(msg) => write!(f, "network download failed: {msg}"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "SHA-256 checksum mismatch (expected {expected}, got {actual})"
                )
            }
            Self::Extraction(msg) => write!(f, "archive extraction failed: {msg}"),
            Self::Io(err) => write!(f, "filesystem I/O error: {err}"),
        }
    }
}

impl Error for DownloadError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Network(_)
            | Self::ChecksumMismatch { .. }
            | Self::Extraction(_)
            | Self::Cancelled => None,
        }
    }
}

impl From<io::Error> for DownloadError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

struct RemoveFileGuard(PathBuf);

impl Drop for RemoveFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct RemoveDirGuard {
    path: PathBuf,
    active: bool,
}

impl RemoveDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }
}

impl Drop for RemoveDirGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Downloads an `mpv` `.7z` archive to `<dest_dir>.download.part`, verifies its SHA-256 digest,
/// and atomically extracts it into `dest_dir`, returning the path to `mpv.exe`.
///
/// Any partial file or staging directory is removed on error so unverified files are never kept.
pub fn download_and_install_mpv<F>(
    url: &str,
    expected_sha256: &str,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf, DownloadError>
where
    F: FnMut(u64, Option<u64>),
{
    let agent = build_http_agent(HttpTimeouts::download(CONNECT_TIMEOUT, READ_TIMEOUT));
    download_and_install_mpv_with_agent(&agent, url, expected_sha256, dest_dir, on_progress)
}

/// Downloads an `mpv` `.7z` archive using a caller-provided [`ureq::Agent`], verifies its SHA-256
/// digest, and atomically extracts it into `dest_dir`.
pub fn download_and_install_mpv_with_agent<F>(
    agent: &ureq::Agent,
    url: &str,
    expected_sha256: &str,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf, DownloadError>
where
    F: FnMut(u64, Option<u64>),
{
    let never_cancelled = AtomicBool::new(false);
    download_and_install_mpv_with_cancel(
        agent,
        url,
        expected_sha256,
        dest_dir,
        on_progress,
        &never_cancelled,
    )
}

/// Like [`download_and_install_mpv_with_agent`], but stops with [`DownloadError::Cancelled`]
/// (removing the partial file) as soon as `cancel` is set. It is checked before the request
/// and after every received chunk, never during the checksum or the extraction.
pub fn download_and_install_mpv_with_cancel<F>(
    agent: &ureq::Agent,
    url: &str,
    expected_sha256: &str,
    dest_dir: &Path,
    mut on_progress: F,
    cancel: &AtomicBool,
) -> Result<PathBuf, DownloadError>
where
    F: FnMut(u64, Option<u64>),
{
    let is_cancelled = || cancel.load(Ordering::Relaxed);
    if is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    if let Some(parent) = dest_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let part_path = sibling_path(dest_dir, ".download.part")?;
    let _ = fs::remove_file(&part_path);
    let _part_guard = RemoveFileGuard(part_path.clone());

    let user_agent = format!("{APP_NAME}/{APP_VERSION} (curl-compatible)");

    let response = agent
        .get(url)
        .set("User-Agent", &user_agent)
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(code, _) => {
                DownloadError::Network(format!("HTTP {code} from {url}"))
            }
            ureq::Error::Transport(transport) => DownloadError::Network(transport.to_string()),
        })?;

    if !(200..300).contains(&response.status()) {
        return Err(DownloadError::Network(format!(
            "unexpected HTTP status {}",
            response.status()
        )));
    }

    let total_bytes = response
        .header("Content-Length")
        .and_then(|val| val.trim().parse::<u64>().ok());
    if total_bytes.is_some_and(|len| len > MAX_DOWNLOAD_BYTES) {
        return Err(DownloadError::Network(format!(
            "download is larger than {MAX_DOWNLOAD_BYTES} bytes"
        )));
    }

    let mut reader = response.into_reader();
    let file = File::create(&part_path)?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut buf = [0u8; CHUNK_SIZE];

    loop {
        if is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let read_bytes = reader
            .read(&mut buf)
            .map_err(|err| DownloadError::Network(format!("stream read failed: {err}")))?;
        if read_bytes == 0 {
            break;
        }
        writer.write_all(&buf[..read_bytes])?;
        hasher.update(&buf[..read_bytes]);
        downloaded = downloaded.saturating_add(read_bytes as u64);
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err(DownloadError::Network(format!(
                "download is larger than {MAX_DOWNLOAD_BYTES} bytes"
            )));
        }
        on_progress(downloaded, total_bytes);
    }

    writer.flush()?;
    drop(writer);

    if let Some(expected_len) = total_bytes
        && downloaded != expected_len
    {
        return Err(DownloadError::Network(format!(
            "truncated download: received {downloaded} of {expected_len} bytes"
        )));
    }

    let expected_norm = normalize_hex(expected_sha256);
    let actual_sha256 = hex::encode(hasher.finalize());
    if actual_sha256 != expected_norm {
        return Err(DownloadError::ChecksumMismatch {
            expected: expected_norm,
            actual: actual_sha256,
        });
    }

    extract_verified_archive(&part_path, &expected_norm, dest_dir)
}

/// Re-verifies `archive_path` against `expected_sha256`, extracts `.7z` contents into
/// `<dest_dir>.staging`, locates `mpv.exe`, and atomically swaps the directory into `dest_dir`.
pub fn extract_verified_archive(
    archive_path: &Path,
    expected_sha256: &str,
    dest_dir: &Path,
) -> Result<PathBuf, DownloadError> {
    let expected_norm = normalize_hex(expected_sha256);
    // Hash and extract through the same open handle, so the file cannot be swapped between the
    // checksum and the extraction.
    let mut archive = File::open(archive_path)?;
    let actual_sha256 = sha256_reader(&mut archive)?;
    if actual_sha256 != expected_norm {
        return Err(DownloadError::ChecksumMismatch {
            expected: expected_norm,
            actual: actual_sha256,
        });
    }

    if let Some(parent) = dest_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let staging_dir = sibling_path(dest_dir, ".staging")?;
    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir)?;
    }
    let mut staging_guard = RemoveDirGuard::new(staging_dir.clone());
    fs::create_dir_all(&staging_dir)?;

    io::Seek::seek(&mut archive, io::SeekFrom::Start(0))?;
    extract_7z_safely(archive, &staging_dir)?;

    let source_root = locate_mpv_root(&staging_dir)?;
    let backup_dir = sibling_path(dest_dir, ".old")?;
    if backup_dir.exists() {
        fs::remove_dir_all(&backup_dir)?;
    }

    let had_existing = dest_dir.exists();
    if had_existing {
        fs::rename(dest_dir, &backup_dir)?;
    }

    if let Err(err) = fs::rename(&source_root, dest_dir) {
        if had_existing && backup_dir.exists() {
            let _ = fs::rename(&backup_dir, dest_dir);
        }
        return Err(DownloadError::Io(err));
    }

    if source_root == staging_dir {
        staging_guard.active = false;
    }

    if had_existing && backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }

    let mpv_exe = dest_dir.join("mpv.exe");
    if !mpv_exe.is_file() {
        return Err(DownloadError::Extraction(
            "mpv.exe missing after directory installation".to_owned(),
        ));
    }

    Ok(mpv_exe)
}

/// How often a waiting process checks the install lock and the Cancel button.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Takes the exclusive install lock for `dest_dir` (`<dest_dir>.install.lock`), so two
/// Swarmplay processes started at the same time never download into the same folder.
///
/// While another process holds the lock, `on_wait` runs once and the lock is polled until it
/// is free or `cancel` is set ([`DownloadError::Cancelled`]). The lock is released when the
/// returned file is dropped, or by the OS when the holder exits or crashes. The small lock
/// file itself is left in place: deleting it would let a waiting process lock a file that a
/// third one can no longer open.
pub fn acquire_install_lock(
    dest_dir: &Path,
    cancel: &AtomicBool,
    on_wait: impl FnOnce(),
) -> Result<File, DownloadError> {
    let lock_path = sibling_path(dest_dir, ".install.lock")?;
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    let mut on_wait = Some(on_wait);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                if let Some(notify) = on_wait.take() {
                    notify();
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled);
                }
                thread::sleep(LOCK_POLL_INTERVAL);
            }
            Err(TryLockError::Error(err)) => return Err(DownloadError::Io(err)),
        }
    }
}

/// Ensures `dest_dir/mpv.exe` exists: downloads it behind a progress window with a Cancel
/// button, and prompts the user to retry if downloading fails.
pub fn ensure_windows_mpv_interactive(
    dest_dir: &Path,
    logger: &Logger,
) -> Result<PathBuf, DownloadError> {
    let existing = dest_dir.join("mpv.exe");
    if existing.is_file() {
        return Ok(existing);
    }

    let spec = pinned_mpv_spec();
    let agent = build_http_agent(HttpTimeouts::download(CONNECT_TIMEOUT, READ_TIMEOUT));
    loop {
        // The window and the lock are gone before a retry question is shown.
        match download_with_progress_window(&agent, &spec, dest_dir, logger) {
            Ok(path) => return Ok(path),
            Err(DownloadError::Cancelled) => {
                logger.info("mpv download cancelled by the user");
                return Err(DownloadError::Cancelled);
            }
            Err(err) => {
                logger.error(&format!("mpv download failed: {err}"));
                let (title, message, retry) = crate::i18n::mpv_download_failed(
                    crate::i18n::ui_language(),
                    &spec.archive,
                    &err.to_string(),
                );
                if !ask_retry(&title, &message, &retry) {
                    return Err(err);
                }
            }
        }
    }
}

/// One download attempt: progress window, install lock, download, verification, extraction.
fn download_with_progress_window(
    agent: &ureq::Agent,
    spec: &PinnedMpvSpec,
    dest_dir: &Path,
    logger: &Logger,
) -> Result<PathBuf, DownloadError> {
    let window = ProgressWindow::open(crate::i18n::ui_language());
    let progress = window.state();
    progress.set_progress(0, spec.size_bytes);

    let _lock = acquire_install_lock(dest_dir, progress.cancel_flag(), || {
        logger.info("Another Swarmplay process is downloading mpv; waiting for it to finish");
        progress.set_phase(Phase::Waiting);
    })?;
    let existing = dest_dir.join("mpv.exe");
    if existing.is_file() {
        logger.info("mpv was installed by another Swarmplay process");
        return Ok(existing);
    }

    progress.set_phase(Phase::Downloading);
    logger.info(&format!(
        "Downloading pinned mpv {} ({})...",
        spec.version, spec.archive
    ));
    let mut next_pct = 20u64;
    let path = download_and_install_mpv_with_cancel(
        agent,
        &spec.url,
        &spec.sha256,
        dest_dir,
        |downloaded, total| {
            // Without a Content-Length the pinned size still gives a useful bar.
            let total_bytes = total.filter(|len| *len > 0).unwrap_or(spec.size_bytes);
            progress.set_progress(downloaded, total_bytes);
            if downloaded >= total_bytes {
                progress.set_phase(Phase::Installing);
            }
            if let Some(pct) = downloaded.saturating_mul(100).checked_div(total_bytes) {
                while pct >= next_pct && next_pct <= 100 {
                    logger.debug(&format!(
                        "mpv download progress: {next_pct}% ({downloaded}/{total_bytes} bytes)"
                    ));
                    next_pct += 20;
                }
            }
        },
        progress.cancel_flag(),
    )?;
    logger.info("Pinned mpv download and SHA-256 verification succeeded.");
    Ok(path)
}

fn locate_mpv_root(staging_dir: &Path) -> Result<PathBuf, DownloadError> {
    if staging_dir.join("mpv.exe").is_file() {
        return Ok(staging_dir.to_path_buf());
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(staging_dir)? {
        entries.push(entry?.path());
    }

    if entries.len() == 1 && entries[0].is_dir() && entries[0].join("mpv.exe").is_file() {
        return Ok(entries.into_iter().next().expect("checked len == 1"));
    }

    Err(DownloadError::Extraction(
        "extracted .7z archive does not contain mpv.exe at root or in a single nested directory"
            .to_owned(),
    ))
}

/// Upper bound for the downloaded archive (the pinned one is about 35 MB), so a wrong or
/// hostile server cannot fill the disk before the checksum is checked.
pub const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// Upper bounds for extracting the pinned mpv archive (about 40 files and 120 MiB today), so
/// a malformed archive cannot fill the disk.
const MAX_ARCHIVE_ENTRIES: usize = 2048;
const MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;

/// Maps an archive entry name to a path inside the extraction root, or `None` if it is not a
/// plain relative path (`..`, absolute paths, drive letters, `:` streams, control characters).
fn safe_entry_path(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.chars().any(|c| c.is_control() || c == ':') {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" => {}
            "." | ".." => return None,
            part => out.push(part),
        }
    }
    if out.as_os_str().is_empty() || name.starts_with(['/', '\\']) {
        return None;
    }
    Some(out)
}

/// Extracts a 7z archive into `dest` (which must exist), rejecting unsafe entry names and
/// enforcing [`MAX_ARCHIVE_ENTRIES`] and [`MAX_EXTRACTED_BYTES`].
fn extract_7z_safely(archive: File, dest: &Path) -> Result<(), DownloadError> {
    let mut entries = 0usize;
    let mut written = 0u64;
    let reject = |msg: String| sevenz_rust2::Error::from(io::Error::other(msg));
    sevenz_rust2::decompress_with_extract_fn(archive, dest, |entry, reader, _default_dest| {
        entries += 1;
        if entries > MAX_ARCHIVE_ENTRIES {
            return Err(reject(format!("more than {MAX_ARCHIVE_ENTRIES} entries")));
        }
        let rel = safe_entry_path(entry.name())
            .ok_or_else(|| reject(format!("unsafe entry name {:?}", entry.name())))?;
        let target = dest.join(rel);
        if entry.is_directory() {
            fs::create_dir_all(&target)?;
            return Ok(true);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        // `create_new`: never follow or overwrite something already in the staging directory.
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)?;
        let mut writer = BufWriter::new(file);
        let budget = MAX_EXTRACTED_BYTES - written;
        let copied = io::copy(&mut reader.take(budget + 1), &mut writer)?;
        if copied > budget {
            return Err(reject(format!(
                "archive expands beyond {MAX_EXTRACTED_BYTES} bytes"
            )));
        }
        writer.flush()?;
        written += copied;
        Ok(true)
    })
    .map_err(|err| DownloadError::Extraction(err.to_string()))
}

/// Computes the lowercase hexadecimal SHA-256 digest of a file on disk.
pub fn sha256_file(path: &Path) -> Result<String, DownloadError> {
    sha256_reader(&mut File::open(path)?)
}

fn sha256_reader(file: &mut File) -> Result<String, DownloadError> {
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; CHUNK_SIZE];

    loop {
        let read_bytes = reader.read(&mut buf)?;
        if read_bytes == 0 {
            break;
        }
        hasher.update(&buf[..read_bytes]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn normalize_hex(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn sibling_path(dest_dir: &Path, suffix: &str) -> Result<PathBuf, DownloadError> {
    let name = dest_dir.file_name().ok_or_else(|| {
        DownloadError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "destination directory has no file name: {}",
                dest_dir.display()
            ),
        ))
    })?;
    let mut os = name.to_os_string();
    os.push(suffix);
    Ok(match dest_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(os),
        _ => PathBuf::from(os),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_pinned_mpv_spec_from_third_party_toml() {
        let spec = pinned_mpv_spec();
        assert!(!spec.version.is_empty());
        assert!(spec.archive.ends_with(".7z"));
        assert!(spec.url.starts_with("https://"));
        assert_eq!(spec.sha256.len(), 64);
        assert!(spec.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(spec.size_bytes > 0);
    }

    #[test]
    fn sibling_path_handles_trailing_separators() {
        let base = Path::new("C:/temp/mpv/");
        assert_eq!(
            sibling_path(base, ".download.part").expect("part path"),
            PathBuf::from("C:/temp/mpv.download.part")
        );
        assert_eq!(
            sibling_path(base, ".staging").expect("staging path"),
            PathBuf::from("C:/temp/mpv.staging")
        );
    }

    #[test]
    fn archive_entry_names_must_be_plain_relative_paths() {
        assert_eq!(
            safe_entry_path("mpv/mpv.exe"),
            Some(PathBuf::from("mpv").join("mpv.exe"))
        );
        assert_eq!(
            safe_entry_path("mpv\\doc\\a.txt"),
            Some(PathBuf::from("mpv").join("doc").join("a.txt"))
        );
        for bad in [
            "", "..", "a/../b", "/abs", "\\abs", "C:x", "C:\\x", "a\nb", "a:stream",
        ] {
            assert_eq!(safe_entry_path(bad), None, "{bad:?}");
        }
    }
}
