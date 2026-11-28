//! Integration tests for `scripts/generate-winget-manifests.py`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn is_python3(candidate: &Path) -> bool {
    let Ok(output) = Command::new(candidate).arg("--version").output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    stdout.starts_with("Python 3.") || stderr.starts_with("Python 3.")
}

fn find_python3() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["python3.exe", "python.exe"]
    } else {
        &["python3", "python"]
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() && is_python3(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }

    for fallback in ["python3", "python"] {
        let candidate = Path::new(fallback);
        if is_python3(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

fn extract_iss_app_id_guid(repo_root: &Path) -> String {
    let iss_path = repo_root.join("packaging/windows/swarmplay.iss");
    let iss = std::fs::read_to_string(&iss_path).expect("read packaging/windows/swarmplay.iss");
    for line in iss.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("#define AppIdGuid") {
            let quoted = rest.trim();
            if let Some(inner) = quoted.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                return inner.to_ascii_uppercase();
            }
        }
    }
    panic!("AppIdGuid not found in {}", iss_path.display());
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn generates_valid_winget_manifests_for_release() {
    let Some(python) = find_python3() else {
        eprintln!("skipping winget_manifest test: Python 3 interpreter not found");
        return;
    };

    let root = repo_root();
    let script = root.join("scripts/generate-winget-manifests.py");
    let temp = TempDirGuard::new("swarmplay-winget-test");
    let zero_sha = "0".repeat(64);

    let output = Command::new(&python)
        .arg(&script)
        .args(["--version", "0.3.0", "--sha256", &zero_sha, "--out-dir"])
        .arg(temp.path())
        .output()
        .expect("run generate-winget-manifests.py");
    assert!(
        output.status.success(),
        "generator failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let manifest_dir = temp.path().join("manifests/p/PavluntiyJ/Swarmplay/0.3.0");
    let version_path = manifest_dir.join("PavluntiyJ.Swarmplay.yaml");
    let installer_path = manifest_dir.join("PavluntiyJ.Swarmplay.installer.yaml");
    let locale_path = manifest_dir.join("PavluntiyJ.Swarmplay.locale.en-US.yaml");

    assert!(version_path.is_file(), "missing {}", version_path.display());
    assert!(
        installer_path.is_file(),
        "missing {}",
        installer_path.display()
    );
    assert!(locale_path.is_file(), "missing {}", locale_path.display());

    let version_yaml = std::fs::read_to_string(&version_path).expect("read version yaml");
    assert!(version_yaml.starts_with(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.12.0.schema.json\n"
    ));
    assert!(version_yaml.contains("PackageIdentifier: PavluntiyJ.Swarmplay\n"));
    assert!(version_yaml.contains("PackageVersion: 0.3.0\n"));
    assert!(version_yaml.contains("DefaultLocale: en-US\n"));
    assert!(version_yaml.contains("ManifestType: version\n"));
    assert!(version_yaml.contains("ManifestVersion: 1.12.0\n"));

    let installer_yaml = std::fs::read_to_string(&installer_path).expect("read installer yaml");
    assert!(installer_yaml.starts_with(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.12.0.schema.json\n"
    ));

    let expected_guid = extract_iss_app_id_guid(&root);
    let expected_product_code = format!("'{{{expected_guid}}}_is1'");
    assert!(
        installer_yaml.contains(&format!("ProductCode: {expected_product_code}\n")),
        "missing expected ProductCode {expected_product_code} in:\n{installer_yaml}"
    );
    assert_eq!(
        installer_yaml
            .matches(&format!("ProductCode: {expected_product_code}"))
            .count(),
        2,
        "expected top-level and AppsAndFeaturesEntries ProductCode"
    );

    assert!(installer_yaml.contains(
        "InstallerUrl: https://github.com/PavluntiyJ/swarmplay/releases/download/v0.3.0/swarmplay-0.3.0-windows-x64-setup.exe\n"
    ));
    assert!(installer_yaml.contains("Scope: user\n"));
    assert!(installer_yaml.contains("InstallerType: inno\n"));
    assert!(installer_yaml.contains(&format!("InstallerSha256: {zero_sha}\n")));

    let scheme = "acestream://".trim_end_matches("://");
    assert!(installer_yaml.contains(&format!("Protocols:\n  - {scheme}\n")));
    assert!(installer_yaml.contains("FileExtensions:\n  - acelive\n"));

    let locale_yaml = std::fs::read_to_string(&locale_path).expect("read locale yaml");
    assert!(locale_yaml.starts_with(
        "# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.1.12.0.schema.json\n"
    ));
    assert!(locale_yaml.contains("PackageIdentifier: PavluntiyJ.Swarmplay\n"));
    assert!(locale_yaml.contains("PackageVersion: 0.3.0\n"));
    assert!(locale_yaml.contains("ManifestType: defaultLocale\n"));
    assert!(locale_yaml.contains("License: MIT\n"));
}

#[test]
fn hashes_installer_and_normalizes_sha256_uppercase() {
    let Some(python) = find_python3() else {
        eprintln!("skipping winget_manifest test: Python 3 interpreter not found");
        return;
    };

    let root = repo_root();
    let script = root.join("scripts/generate-winget-manifests.py");
    let temp = TempDirGuard::new("swarmplay-winget-hash-test");

    let fake_installer = temp.path().join("swarmplay-test-setup.exe");
    let payload = b"swarmplay-fake-installer-payload";
    std::fs::write(&fake_installer, payload).expect("write fake installer");
    let expected_upper_sha = hex::encode_upper(Sha256::digest(payload));

    let cargo_toml = std::fs::read_to_string(root.join("Cargo.toml")).expect("read Cargo.toml");
    let cargo_manifest: toml::Value = toml::from_str(&cargo_toml).expect("parse Cargo.toml");
    let expected_version = cargo_manifest["package"]["version"]
        .as_str()
        .expect("package.version");

    let output = Command::new(&python)
        .arg(&script)
        .args(["--installer"])
        .arg(&fake_installer)
        .args(["--release-date", "2026-11-28", "--out-dir"])
        .arg(temp.path())
        .output()
        .expect("run generate-winget-manifests.py with --installer");
    assert!(
        output.status.success(),
        "generator failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let installer_path = temp
        .path()
        .join("manifests/p/PavluntiyJ/Swarmplay")
        .join(expected_version)
        .join("PavluntiyJ.Swarmplay.installer.yaml");
    let installer_yaml = std::fs::read_to_string(&installer_path).expect("read installer yaml");
    assert!(installer_yaml.contains(&format!("InstallerSha256: {expected_upper_sha}\n")));
    assert!(installer_yaml.contains("ReleaseDate: 2026-11-28\n"));
    assert!(expected_upper_sha.chars().all(|c| !c.is_ascii_lowercase()));
}
