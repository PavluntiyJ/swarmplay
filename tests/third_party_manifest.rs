//! ADR 0006: the engine source in `third-party.toml` must be switchable with one edit of the
//! `[outpace]` section (repository, tag/version, SHA-256 values), without code
//! changes. These checks keep repository and tag out of hard-coded URLs and verify that the
//! templates expand to the pinned release assets the CI already verifies by SHA-256.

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

/// Same expansion rules as scripts/fetch-third-party.sh and scripts/fetch-third-party.ps1.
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
        "linux_x64_url",
        "windows_x64_url",
        "windows_x64_sha256",
        "linux_x64_sha256",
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
    assert_eq!(expand(&section["tag"], &section), "v1.5.1");
    assert_eq!(
        expand(&section["source_url"], &section),
        "https://github.com/outpace-stream/outpace-engine/archive/refs/tags/v1.5.1.tar.gz"
    );
    assert_eq!(
        expand(&section["linux_x64_url"], &section),
        "https://github.com/outpace-stream/outpace-engine/releases/download/v1.5.1/outpace-1.5.1-x86_64-unknown-linux-musl.tar.gz"
    );
    assert_eq!(
        expand(&section["windows_x64_url"], &section),
        "https://github.com/outpace-stream/outpace-engine/releases/download/v1.5.1/outpace-1.5.1-x86_64-pc-windows-msvc.zip"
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

/// Audit F-14: Renovate only edits `version = "..."`. A URL that spells out the version would
/// keep downloading (and labelling) the old release after a bump, with CI still green.
#[test]
fn renovate_managed_urls_use_the_version_template() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("third-party.toml");
    let text = std::fs::read_to_string(path).expect("read third-party.toml");
    let manifest: toml::Value = toml::from_str(&text).expect("parse third-party.toml");
    // Sections whose `version` line carries a `# renovate:` comment.
    let mut managed = Vec::new();
    let mut current = String::new();
    let mut renovate_comment = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name.to_owned();
        } else if line.starts_with("# renovate:") {
            renovate_comment = true;
        } else if renovate_comment && line.starts_with("version") {
            managed.push(current.clone());
            renovate_comment = false;
        }
    }
    assert!(
        managed.len() >= 4,
        "expected outpace, uosc, appimagetool and appimage_runtime: {managed:?}"
    );
    for name in managed {
        let section = manifest[name.as_str()].as_table().expect("section");
        let version = section["version"].as_str().expect("version");
        for (key, value) in section {
            let Some(url) = value.as_str() else { continue };
            if !key.ends_with("_url") && key != "url" {
                continue;
            }
            // Keys of a different component (`libfuse_*`) have their own version.
            if key.starts_with("libfuse_") {
                continue;
            }
            assert!(
                !url.contains(version),
                "[{name}].{key} hard-codes version {version}; use {{version}}: {url}"
            );
            assert!(
                url.contains("{version}") || url.contains("{tag}"),
                "[{name}].{key} must follow the version: {url}"
            );
        }
    }
}
