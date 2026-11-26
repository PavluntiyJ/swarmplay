//! ADR 0006: the engine source in `third-party.toml` must be switchable with one edit of the
//! `[outpace]` section (repository, tag/version, SHA-256 values, build settings), without code
//! changes. These checks keep repository and tag out of hard-coded URLs and verify that the
//! templates expand to the pinned v1.3.0 assets the CI already verifies by SHA-256.

use std::collections::BTreeMap;
use std::path::Path;

fn outpace_section() -> BTreeMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("third-party.toml");
    let text = std::fs::read_to_string(path).expect("read third-party.toml");
    let manifest: toml::Value = toml::from_str(&text).expect("parse third-party.toml");
    manifest["outpace"]
        .as_table()
        .expect("[outpace] section")
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

/// Same expansion rules as scripts/fetch-third-party.sh and scripts/build-outpace-windows.ps1.
fn expand(value: &str, section: &BTreeMap<String, String>) -> String {
    let mut resolved: Vec<(&str, String)> = Vec::new();
    for name in ["version", "tag", "repository"] {
        let mut raw = section.get(name).cloned().unwrap_or_default();
        for (done, val) in &resolved {
            raw = raw.replace(&format!("{{{done}}}"), val);
        }
        resolved.push((name, raw));
    }
    let mut out = value.to_owned();
    for (name, val) in &resolved {
        out = out.replace(&format!("{{{name}}}"), val);
    }
    out
}

#[test]
fn engine_source_is_one_section_edit() {
    let section = outpace_section();
    for key in [
        "repository",
        "version",
        "tag",
        "source_url",
        "source_sha256",
        "build_package",
        "build_bin",
        "build_profile",
        "linux_x64_url",
        "windows_x64_url",
    ] {
        assert!(
            section.get(key).is_some_and(|v| !v.trim().is_empty()),
            "[outpace].{key} is required"
        );
    }

    let repository = &section["repository"];
    let tag = expand(&section["tag"], &section);
    for (key, value) in section.iter().filter(|(k, _)| k.ends_with("_url")) {
        assert!(
            value.contains("{repository}") && value.contains("{tag}"),
            "[outpace].{key} must use the {{repository}} and {{tag}} templates, not literal values: {value}"
        );
        assert!(
            !value.contains(repository.as_str()),
            "[outpace].{key} hard-codes the repository"
        );
        let expanded = expand(value, &section);
        assert!(
            !expanded.contains('{')
                && expanded.contains(repository.as_str())
                && expanded.contains(&tag),
            "[outpace].{key} does not expand cleanly: {expanded}"
        );
    }
}

#[test]
fn templates_expand_to_the_pinned_release_assets() {
    let section = outpace_section();
    assert_eq!(expand(&section["tag"], &section), "v1.3.0");
    assert_eq!(
        expand(&section["source_url"], &section),
        "https://github.com/outpace-stream/outpace-engine/archive/refs/tags/v1.3.0.tar.gz"
    );
    assert_eq!(
        expand(&section["linux_x64_url"], &section),
        "https://github.com/outpace-stream/outpace-engine/releases/download/v1.3.0/outpace-1.3.0-x86_64-unknown-linux-musl.tar.gz"
    );
}

#[test]
fn renovate_tracks_the_configured_repository() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("third-party.toml");
    let text = std::fs::read_to_string(path).expect("read third-party.toml");
    let repository = &outpace_section()["repository"];
    assert!(
        text.contains(&format!("depName={repository}\n"))
            || text.contains(&format!("depName={repository}\r\n")),
        "the renovate depName comment above [outpace].version must match `repository`"
    );
}
