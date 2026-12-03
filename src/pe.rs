//! Minimal Windows PE import-table parser for verifying static CRT linkage.
//!
//! Every shipped Windows binary (`swarmplay.exe`, the official upstream `outpace.exe`, which
//! links the CRT statically since Outpace 1.5.0, and `mpv.exe`) must run on a clean Windows
//! without the Visual C++ Redistributable. `--diagnose`, `tests/windows_pe_deps.rs` and
//! `scripts/check-windows-pe-deps.ps1` use this check as a regression guard.

use std::collections::BTreeSet;
use std::path::Path;

/// Result of inspecting regular and delay-load PE DLL imports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeCheckReport {
    pub imports: Vec<String>,
    pub forbidden: Vec<String>,
}

impl PeCheckReport {
    /// Returns `true` when no forbidden MSVC runtime DLL dependencies were detected.
    pub fn is_ok(&self) -> bool {
        self.forbidden.is_empty()
    }
}

#[derive(Debug, Clone, Copy)]
struct PeSection {
    virtual_size: u32,
    virtual_addr: u32,
    raw_size: u32,
    raw_ptr: u32,
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("truncated PE u16 at offset {offset}"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("truncated PE u32 at offset {offset}"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn rva_to_offset(sections: &[PeSection], rva: u32, file_len: usize) -> Option<usize> {
    for section in sections {
        let span = section.virtual_size.max(section.raw_size);
        let end = section.virtual_addr.saturating_add(span);
        if rva >= section.virtual_addr && rva < end {
            let offset =
                (section.raw_ptr as usize).saturating_add((rva - section.virtual_addr) as usize);
            if offset < file_len {
                return Some(offset);
            }
        }
    }
    None
}

fn read_ascii_z(bytes: &[u8], offset: usize) -> Option<String> {
    let tail = bytes.get(offset..)?;
    let len = tail.iter().position(|&b| b == 0)?;
    if len == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&tail[..len]).into_owned())
}

/// Parses regular and delay-load PE import DLL names from a Windows executable or DLL.
pub fn parse_pe_imported_dlls(path: &Path) -> Result<BTreeSet<String>, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if bytes.len() < 64 || bytes[0] != b'M' || bytes[1] != b'Z' {
        return Err(format!("invalid DOS header in {}", path.display()));
    }

    let pe_offset = read_u32_le(&bytes, 0x3C)? as usize;
    if read_u32_le(&bytes, pe_offset)? != 0x0000_4550 {
        return Err(format!("invalid PE signature in {}", path.display()));
    }

    let num_sections = usize::from(read_u16_le(&bytes, pe_offset + 6)?);
    let optional_size = usize::from(read_u16_le(&bytes, pe_offset + 20)?);
    let optional_offset = pe_offset + 24;
    if optional_offset + optional_size > bytes.len() {
        return Err(format!("truncated optional header in {}", path.display()));
    }

    let magic = read_u16_le(&bytes, optional_offset)?;
    let (num_rva_offset, data_dir_offset) = match magic {
        0x20B => (optional_offset + 108, optional_offset + 112),
        0x10B => (optional_offset + 92, optional_offset + 96),
        other => {
            return Err(format!(
                "unsupported PE magic 0x{other:X} in {}",
                path.display()
            ));
        }
    };

    let num_data_dirs = read_u32_le(&bytes, num_rva_offset)?;
    let import_rva = if num_data_dirs > 1 {
        read_u32_le(&bytes, data_dir_offset + 8)?
    } else {
        0
    };
    let delay_import_rva = if num_data_dirs > 13 {
        read_u32_le(&bytes, data_dir_offset + (13 * 8))?
    } else {
        0
    };

    let section_offset = optional_offset + optional_size;
    let mut sections = Vec::with_capacity(num_sections);
    for idx in 0..num_sections {
        let entry = section_offset + idx * 40;
        sections.push(PeSection {
            virtual_size: read_u32_le(&bytes, entry + 8)?,
            virtual_addr: read_u32_le(&bytes, entry + 12)?,
            raw_size: read_u32_le(&bytes, entry + 16)?,
            raw_ptr: read_u32_le(&bytes, entry + 20)?,
        });
    }

    let mut dlls = BTreeSet::new();

    if import_rva != 0
        && let Some(mut off) = rva_to_offset(&sections, import_rva, bytes.len())
    {
        while off + 20 <= bytes.len() {
            let ilt_rva = read_u32_le(&bytes, off)?;
            let name_rva = read_u32_le(&bytes, off + 12)?;
            let iat_rva = read_u32_le(&bytes, off + 16)?;
            if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
                break;
            }
            if name_rva != 0
                && let Some(name_off) = rva_to_offset(&sections, name_rva, bytes.len())
                && let Some(name) = read_ascii_z(&bytes, name_off)
            {
                dlls.insert(name);
            }
            off += 20;
        }
    }

    if delay_import_rva != 0
        && let Some(mut off) = rva_to_offset(&sections, delay_import_rva, bytes.len())
    {
        while off + 32 <= bytes.len() {
            let attrs = read_u32_le(&bytes, off)?;
            let name_rva = read_u32_le(&bytes, off + 4)?;
            let iat_rva = read_u32_le(&bytes, off + 12)?;
            if attrs == 0 && name_rva == 0 && iat_rva == 0 {
                break;
            }
            if name_rva != 0
                && (attrs & 1) != 0
                && let Some(name_off) = rva_to_offset(&sections, name_rva, bytes.len())
                && let Some(name) = read_ascii_z(&bytes, name_off)
            {
                dlls.insert(name);
            }
            off += 32;
        }
    }

    Ok(dlls)
}

/// Returns `true` when `dll_name` refers to a non-system MSVC runtime DLL.
pub fn is_forbidden_msvc_runtime_dll(dll_name: &str) -> bool {
    let lower = dll_name.trim().to_ascii_lowercase();
    let stem = lower.strip_suffix(".dll").unwrap_or(&lower);

    if stem.starts_with("vcruntime")
        || stem.starts_with("msvcp")
        || stem.starts_with("msvcr")
        || stem.starts_with("concrt")
        || stem.starts_with("vcomp")
        || stem.starts_with("mfc")
        || lower == "ucrtbased.dll"
    {
        return true;
    }

    if lower.starts_with("api-ms-win-crt-") && !lower.ends_with("-l1-1-0.dll") {
        return true;
    }

    false
}

/// Parses PE imports for `path` and returns all imports plus any forbidden MSVC runtime DLLs.
pub fn check_pe_runtime_deps(path: &Path) -> Result<PeCheckReport, String> {
    let imported = parse_pe_imported_dlls(path)?;
    let imports: Vec<String> = imported.into_iter().collect();
    let forbidden: Vec<String> = imports
        .iter()
        .filter(|dll| is_forbidden_msvc_runtime_dll(dll))
        .cloned()
        .collect();
    Ok(PeCheckReport { imports, forbidden })
}
