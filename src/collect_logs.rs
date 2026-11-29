//! Privacy-safe diagnostic bundle exporter (`--collect-logs <DIR>`).

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::diagnose::{self, DiagnoseContext};
use crate::input::mask_sensitive;
use crate::logging::format_utc_filename_now;

/// MS-DOS date for 1980-01-01 (`(year - 1980) << 9 | month << 5 | day`). A zero date is
/// invalid (month 0) and makes some archivers show garbage timestamps.
const DOS_DATE_1980_01_01: u16 = (1 << 5) | 1;

/// Collects `diagnose.txt` and all masked `swarmplay.log*`, `supervisor.log*`, `outpace.log*`,
/// `outpace-local.log*`, and `mpv.log*` files
/// into `<dest_dir>/swarmplay-logs-<YYYYMMDD-HHMMSS>.zip`.
pub fn collect_logs_bundle(
    dest_dir: &Path,
    diagnose_ctx: &DiagnoseContext<'_>,
    logs_dir: &Path,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "failed to create log export directory {}: {e}",
            dest_dir.display()
        )
    })?;

    let report = diagnose::run_diagnostics(diagnose_ctx);
    let mut entries: Vec<(String, Vec<u8>)> = vec![(
        "diagnose.txt".to_owned(),
        diagnose::scrub_home(&mask_sensitive(&report.render())).into_bytes(),
    )];

    if logs_dir.is_dir() {
        let mut candidates = Vec::new();
        for entry in fs::read_dir(logs_dir)
            .map_err(|e| format!("failed reading logs dir {}: {e}", logs_dir.display()))?
        {
            let entry = entry.map_err(|e| format!("failed reading log dir entry: {e}"))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_collectible_log_name(name) {
                candidates.push((name.to_owned(), path));
            }
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));

        for (name, path) in candidates {
            let bytes = fs::read(&path)
                .map_err(|e| format!("failed reading log file {}: {e}", path.display()))?;
            let masked = diagnose::scrub_home(&mask_sensitive(&String::from_utf8_lossy(&bytes)));
            entries.push((name, masked.into_bytes()));
        }
    }

    let zip_name = format!("swarmplay-logs-{}.zip", format_utc_filename_now());
    let dest_zip = dest_dir.join(zip_name);
    // Unpredictable name, created exclusively and owner-only: the export folder may be shared
    // (Downloads, Desktop), and another user must not be able to pre-create or read it.
    let tmp_zip = dest_dir.join(format!(
        ".swarmplay-logs-{}.tmp",
        crate::private_fs::random_tag()
    ));

    write_stored_zip(&tmp_zip, &entries)
        .map_err(|e| format!("failed writing log archive {}: {e}", tmp_zip.display()))?;

    if dest_zip.exists() {
        let _ = fs::remove_file(&dest_zip);
    }
    fs::rename(&tmp_zip, &dest_zip).map_err(|e| {
        let _ = fs::remove_file(&tmp_zip);
        format!("failed finalizing log archive {}: {e}", dest_zip.display())
    })?;

    Ok(dest_zip)
}

fn is_collectible_log_name(name: &str) -> bool {
    name.starts_with("swarmplay.log")
        || name.starts_with("supervisor.log")
        || name.starts_with("outpace.log")
        || name.starts_with("outpace-local.log")
        || name.starts_with("mpv.log")
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn write_stored_zip(dest_path: &Path, entries: &[(String, Vec<u8>)]) -> io::Result<()> {
    let file = crate::private_fs::create_new_private(dest_path)?;
    let mut w = BufWriter::new(file);
    let mut offset = 0u32;
    let mut central = Vec::new();

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip entry name too long"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "zip entry too large"))?;
        let crc = crc32_ieee(data);
        let local_offset = offset;

        // Local file header (30 bytes + name + payload)
        w.write_all(&0x0403_4B50u32.to_le_bytes())?;
        w.write_all(&20u16.to_le_bytes())?; // version needed: 2.0
        w.write_all(&0x0800u16.to_le_bytes())?; // UTF-8 filename flag
        w.write_all(&0u16.to_le_bytes())?; // compression: 0 (store)
        w.write_all(&0u16.to_le_bytes())?; // mod time
        w.write_all(&DOS_DATE_1980_01_01.to_le_bytes())?; // mod date (1980-01-01)
        w.write_all(&crc.to_le_bytes())?;
        w.write_all(&data_len.to_le_bytes())?;
        w.write_all(&data_len.to_le_bytes())?;
        w.write_all(&name_len.to_le_bytes())?;
        w.write_all(&0u16.to_le_bytes())?; // extra field length
        w.write_all(name_bytes)?;
        w.write_all(data)?;

        offset = offset
            .checked_add(30 + u32::from(name_len) + data_len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "zip exceeds 4 GiB"))?;

        // Central directory header (46 bytes + name)
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 filename flag
        central.extend_from_slice(&0u16.to_le_bytes()); // compression: store
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&DOS_DATE_1980_01_01.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let entry_count = u16::try_from(entries.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many zip entries"))?;
    let central_size = u32::try_from(central.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "central directory too large"))?;

    w.write_all(&central)?;

    // End of central directory record (22 bytes)
    w.write_all(&0x0605_4B50u32.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.write_all(&entry_count.to_le_bytes())?;
    w.write_all(&entry_count.to_le_bytes())?;
    w.write_all(&central_size.to_le_bytes())?;
    w.write_all(&offset.to_le_bytes())?;
    w.write_all(&0u16.to_le_bytes())?;
    w.flush()?;

    Ok(())
}
