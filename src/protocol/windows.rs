//! Per-user Windows Registry handler for `acestream://` under `HKCU`.

use std::io::ErrorKind;
use std::path::Path;

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

use super::{ProtocolError, RegistrationStatus};

/// Default HKCU subkey for the per-user `acestream://` protocol class.
pub const ACESTREAM_CLASS_SUBKEY: &str = r"Software\Classes\acestream";

const PROTOCOL_DESCRIPTION: &str = "URL:Swarmplay link";
const URL_PROTOCOL_VALUE: &str = "URL Protocol";
const MANAGED_VALUE_NAME: &str = "SwarmplayManaged";
const DEFAULT_ICON_SUBKEY: &str = "DefaultIcon";
const SHELL_OPEN_COMMAND_SUBKEY: &str = r"shell\open\command";

/// Inspects `HKCU\Software\Classes\acestream` ownership without modifying the registry.
pub fn registration_status() -> Result<RegistrationStatus, ProtocolError> {
    registration_status_under(ACESTREAM_CLASS_SUBKEY)
}

/// Inspects `HKCU\<base_subkey>` ownership (`Swarmplay`, `Other`, or `NotRegistered`).
pub fn registration_status_under(base_subkey: &str) -> Result<RegistrationStatus, ProtocolError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(base_subkey, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(RegistrationStatus::NotRegistered);
        }
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    let cmd_key = match key.open_subkey_with_flags(SHELL_OPEN_COMMAND_SUBKEY, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(RegistrationStatus::NotRegistered);
        }
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    let command = match cmd_key.get_value::<String, _>("") {
        Ok(cmd) if !cmd.trim().is_empty() => cmd,
        Ok(_) => return Ok(RegistrationStatus::NotRegistered),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(RegistrationStatus::NotRegistered);
        }
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    // What the command launches decides ownership: another program may take the scheme over
    // and leave our `SwarmplayManaged` marker behind (the same rule as `unregister_under`).
    if command_targets_swarmplay(&command) {
        Ok(RegistrationStatus::Swarmplay { command })
    } else {
        Ok(RegistrationStatus::Other { command })
    }
}

/// Returns `true` when `HKCU\Software\Classes\acestream` is registered and owned by Swarmplay.
pub fn is_registered() -> Result<bool, ProtocolError> {
    is_registered_under(ACESTREAM_CLASS_SUBKEY)
}

/// Registers `exe_path` under `HKCU\Software\Classes\acestream` with Swarmplay ownership metadata.
pub fn register(exe_path: &Path) -> Result<(), ProtocolError> {
    register_under(ACESTREAM_CLASS_SUBKEY, exe_path)
}

/// Removes `HKCU\Software\Classes\acestream` if and only if it is owned by Swarmplay.
pub fn unregister() -> Result<(), ProtocolError> {
    unregister_under(ACESTREAM_CLASS_SUBKEY)
}

/// Returns `true` when `HKCU\<base_subkey>` is owned by Swarmplay and has an open command.
pub fn is_registered_under(base_subkey: &str) -> Result<bool, ProtocolError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(base_subkey, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    if key.get_value::<u32, _>(MANAGED_VALUE_NAME).ok() != Some(1u32) {
        return Ok(false);
    }

    let cmd_key = match key.open_subkey_with_flags(SHELL_OPEN_COMMAND_SUBKEY, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    match cmd_key.get_value::<String, _>("") {
        Ok(cmd) => Ok(command_targets_swarmplay(&cmd)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ProtocolError::Io(err)),
    }
}

/// Writes Swarmplay's `acestream://` protocol handler entries under `HKCU\<base_subkey>`.
pub fn register_under(base_subkey: &str, exe_path: &Path) -> Result<(), ProtocolError> {
    let exe_str = validate_exe_path(exe_path)?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let (key, _) = hkcu.create_subkey(base_subkey)?;
    key.set_value("", &PROTOCOL_DESCRIPTION)?;
    key.set_value(URL_PROTOCOL_VALUE, &"")?;
    key.set_value(MANAGED_VALUE_NAME, &1u32)?;

    let (icon_key, _) = key.create_subkey(DEFAULT_ICON_SUBKEY)?;
    icon_key.set_value("", &format!("\"{exe_str}\",0"))?;

    let (cmd_key, _) = key.create_subkey(SHELL_OPEN_COMMAND_SUBKEY)?;
    cmd_key.set_value("", &format!("\"{exe_str}\" \"%1\""))?;

    Ok(())
}

/// Deletes `HKCU\<base_subkey>` only when its `shell\open\command` still launches
/// `swarmplay.exe`. The `SwarmplayManaged` marker alone is not enough: another program may
/// have taken the scheme over and left our marker behind. Third-party keys are left untouched.
pub fn unregister_under(base_subkey: &str) -> Result<(), ProtocolError> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(base_subkey, KEY_READ) {
        Ok(key) => key,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(ProtocolError::Io(err)),
    };

    let points_to_swarmplay = match key.open_subkey_with_flags(SHELL_OPEN_COMMAND_SUBKEY, KEY_READ)
    {
        Ok(cmd_key) => cmd_key
            .get_value::<String, _>("")
            .map(|cmd| command_targets_swarmplay(&cmd))
            .unwrap_or(false),
        Err(_) => false,
    };

    drop(key);

    if !points_to_swarmplay {
        return Ok(());
    }

    match hkcu.delete_subkey_all(base_subkey) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ProtocolError::Io(err)),
    }
}

fn validate_exe_path(exe_path: &Path) -> Result<String, ProtocolError> {
    let raw = exe_path
        .to_str()
        .ok_or_else(|| ProtocolError::InvalidExecutablePath("non-UTF-8 path".to_owned()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProtocolError::InvalidExecutablePath(
            "path is empty".to_owned(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c == '"') {
        return Err(ProtocolError::InvalidExecutablePath(
            "path contains control characters or quotes".to_owned(),
        ));
    }
    // In `"<exe>" "%1"` a trailing `\` would escape the closing quote, and a relative path
    // would depend on the browser's working directory.
    if !Path::new(trimmed).is_absolute() || trimmed.ends_with(['\\', '/']) {
        return Err(ProtocolError::InvalidExecutablePath(
            "path must be an absolute path to the executable".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn command_targets_swarmplay(command: &str) -> bool {
    let trimmed = command.trim_start();
    if trimmed.is_empty() {
        return false;
    }

    let exe_token = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.split_once('"') {
            Some((quoted, _)) => quoted,
            None => return false,
        }
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    };

    Path::new(exe_token)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("swarmplay.exe"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_swarmplay_command_targets() {
        assert!(command_targets_swarmplay(
            r#""C:\Users\demo\AppData\Local\Programs\Swarmplay\swarmplay.exe" "%1""#
        ));
        assert!(command_targets_swarmplay(
            r#"C:\Portable\SWARMPLAY.EXE "%1""#
        ));
        assert!(!command_targets_swarmplay(
            r#""C:\Program Files\OtherPlayer\player.exe" "%1""#
        ));
        assert!(!command_targets_swarmplay(""));
    }

    #[test]
    fn rejects_unsafe_executable_paths() {
        assert!(validate_exe_path(Path::new("")).is_err());
        assert!(validate_exe_path(Path::new(r#"C:\bad"quote\swarmplay.exe"#)).is_err());
        assert!(validate_exe_path("C:\\bad\nnewline\\swarmplay.exe".as_ref()).is_err());
        assert!(validate_exe_path(Path::new(r"C:\Swarmplay\swarmplay.exe")).is_ok());
    }
}
