//! Private file helpers: owner-only permissions, exclusive creation, atomic replacement.
//!
//! On Unix new files get mode `0600`; on Windows they inherit the per-user profile ACL.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// 32 lowercase hex characters from the OS random number generator (through `RandomState`).
pub fn random_tag() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut tag = String::with_capacity(32);
    for round in 0u8..2 {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u8(round);
        hasher.write_u32(std::process::id());
        tag.push_str(&format!("{:016x}", hasher.finish()));
    }
    tag
}

/// Owner-only (`0600`) options on Unix; plain options elsewhere.
pub fn private_options() -> OpenOptions {
    #[allow(unused_mut)]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Creates `path` for writing; fails if anything (a file or a planted symlink) already exists.
pub fn create_new_private(path: &Path) -> io::Result<File> {
    private_options().write(true).create_new(true).open(path)
}

/// Replaces `path` with `contents` atomically: a uniquely named temp file next to it, then a
/// rename. Readers see either the old or the new file, never a partial one.
pub fn write_atomic_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let tmp = path.with_file_name(format!(".{}.{}.tmp", name.to_string_lossy(), random_tag()));
    let result = (|| {
        let mut file = create_new_private(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Creates `dir` with mode `0700` (one level, the parent must exist) or accepts an existing
/// one, and verifies it is a real directory (not a symlink) owned by `uid` with no group or
/// other permissions.
#[cfg(unix)]
pub fn ensure_private_dir(dir: &Path, uid: u32) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = fs::symlink_metadata(dir)?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::other("not a real directory (symlink or file)"));
    }
    if meta.uid() != uid {
        return Err(io::Error::other("owned by another user"));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(io::Error::other("accessible by group or other users"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_tags_differ_and_are_hex() {
        let (a, b) = (random_tag(), random_tag());
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn atomic_write_replaces_and_is_private() {
        let dir = std::env::temp_dir().join(format!("swarmplay-pfs-{}", random_tag()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        write_atomic_private(&file, b"one").unwrap();
        write_atomic_private(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp files left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(
            create_new_private(&file).is_err(),
            "never opens an existing file"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_is_created_and_checked() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("swarmplay-pd-{}", random_tag()));
        fs::create_dir_all(&base).unwrap();
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        let dir = base.join("sock");
        ensure_private_dir(&dir, uid).unwrap();
        ensure_private_dir(&dir, uid).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(ensure_private_dir(&dir, uid.wrapping_add(1)).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(ensure_private_dir(&dir, uid).is_err());
        let link = base.join("link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert!(ensure_private_dir(&link, uid).is_err());
        let _ = fs::remove_dir_all(&base);
    }
}
