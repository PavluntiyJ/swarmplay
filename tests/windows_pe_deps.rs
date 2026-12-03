#![cfg(windows)]

use std::env;
use std::path::Path;

use swarmplay::pe::{check_pe_runtime_deps, is_forbidden_msvc_runtime_dll};

#[test]
fn swarmplay_binary_has_no_msvc_runtime_dll_dependencies() {
    let exe_path = Path::new(env!("CARGO_BIN_EXE_swarmplay"));
    let report = check_pe_runtime_deps(exe_path).expect("parse PE imports for swarmplay.exe");
    assert!(
        report
            .imports
            .iter()
            .any(|dll| dll.eq_ignore_ascii_case("kernel32.dll")),
        "expected kernel32.dll in PE imports, got: {:?}",
        report.imports
    );
    assert!(
        report.is_ok(),
        "swarmplay binary {} depends on MSVC runtime DLL(s): {:?} (all imports: {:?})",
        exe_path.display(),
        report.forbidden,
        report.imports
    );
}

/// Swarmplay ships the official upstream `outpace.exe` (statically linked CRT since Outpace
/// 1.5.0). CI points `SWARMPLAY_OUTPACE_BIN` at the staged release binary, so this fails if a
/// pinned release brings `VCRUNTIME*`/`MSVCP*` imports back.
#[test]
fn staged_outpace_binary_has_no_msvc_runtime_dll_dependencies_when_present() {
    let Some(raw) = env::var_os("SWARMPLAY_OUTPACE_BIN").filter(|v| !v.is_empty()) else {
        return;
    };
    let path = Path::new(&raw);
    if !path.is_file() {
        return;
    }

    let report = check_pe_runtime_deps(path).expect("parse PE imports for outpace.exe");
    assert!(
        report.is_ok(),
        "outpace binary {} depends on MSVC runtime DLL(s): {:?} (all imports: {:?})",
        path.display(),
        report.forbidden,
        report.imports
    );
}

#[test]
fn forbidden_msvc_runtime_matcher_behaves_as_expected() {
    for bad in [
        "VCRUNTIME140.dll",
        "VCRUNTIME140_1.dll",
        "vcruntime140d.dll",
        "MSVCP140.dll",
        "ucrtbased.dll",
        "api-ms-win-crt-runtime-l1-1-9.dll",
    ] {
        assert!(
            is_forbidden_msvc_runtime_dll(bad),
            "expected {bad} to be rejected"
        );
    }

    for ok in [
        "kernel32.dll",
        "advapi32.dll",
        "api-ms-win-crt-runtime-l1-1-0.dll",
    ] {
        assert!(
            !is_forbidden_msvc_runtime_dll(ok),
            "expected {ok} to be allowed"
        );
    }
}
