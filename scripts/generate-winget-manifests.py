#!/usr/bin/env python3
"""Generate WinGet community manifest YAML files for PavluntiyJ.Swarmplay.

Standard-library-only script that writes the three WinGet 1.12.0 manifest files
(version, installer, defaultLocale) under:

    <out-dir>/manifests/p/PavluntiyJ/Swarmplay/<version>/
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import re
import sys
from pathlib import Path

try:
    import tomllib  # Python 3.11+
except ModuleNotFoundError:  # pragma: no cover - Python < 3.11 fallback
    tomllib = None  # type: ignore[assignment]

REPO_ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = REPO_ROOT / "Cargo.toml"
INNO_ISS = REPO_ROOT / "packaging" / "windows" / "swarmplay.iss"

PACKAGE_ID = "PavluntiyJ.Swarmplay"
MANIFEST_VERSION = "1.12.0"
DEFAULT_APP_ID_GUID = "8F6C6C3A-9D5B-4B7A-9F2E-7C1D4B8E9A12"
LINK_SCHEME = "acestream://".removesuffix("://")

VERSION_RE = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
DATE_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
APP_ID_RE = re.compile(r'^#define\s+AppIdGuid\s+"([0-9A-Fa-f-]+)"\s*$', re.MULTILINE)


def read_cargo_version(cargo_toml: Path) -> str:
    """Return the package version from Cargo.toml."""
    raw = cargo_toml.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(raw)
        version = data.get("package", {}).get("version")
        if isinstance(version, str) and version:
            return version
    in_package = False
    for line in raw.splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[package]"
            continue
        if in_package:
            match = re.match(r'^version\s*=\s*"([^"]+)"', stripped)
            if match:
                return match.group(1)
    raise ValueError(f"could not determine package.version from {cargo_toml}")


def read_app_id_guid(iss_path: Path) -> str:
    """Read AppIdGuid from packaging/windows/swarmplay.iss or fall back to constant."""
    if not iss_path.is_file():
        return DEFAULT_APP_ID_GUID
    content = iss_path.read_text(encoding="utf-8")
    match = APP_ID_RE.search(content)
    if not match:
        raise ValueError(f"could not find AppIdGuid in {iss_path}")
    return match.group(1).upper()


def validate_version(version: str) -> str:
    if not VERSION_RE.match(version):
        raise ValueError(f"invalid --version {version!r}: expected X.Y.Z")
    return version


def validate_sha256(digest: str) -> str:
    if not SHA256_RE.match(digest):
        raise ValueError(f"invalid --sha256 {digest!r}: expected 64 hex characters")
    return digest.upper()


def validate_release_date(release_date: str) -> str:
    if not DATE_RE.match(release_date):
        raise ValueError(
            f"invalid --release-date {release_date!r}: expected YYYY-MM-DD"
        )
    try:
        datetime.date.fromisoformat(release_date)
    except ValueError as exc:
        raise ValueError(
            f"invalid --release-date {release_date!r}: {exc}"
        ) from exc
    return release_date


def sha256_file(path: Path) -> str:
    """Compute the uppercase SHA-256 hex digest of a file."""
    if not path.is_file():
        raise FileNotFoundError(f"installer file not found: {path}")
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest().upper()


def schema_header(manifest_type: str) -> str:
    return (
        f"# yaml-language-server: $schema="
        f"https://aka.ms/winget-manifest.{manifest_type}.{MANIFEST_VERSION}.schema.json"
    )


def render_version_manifest(version: str) -> str:
    lines = [
        schema_header("version"),
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "DefaultLocale: en-US",
        "ManifestType: version",
        f"ManifestVersion: {MANIFEST_VERSION}",
    ]
    return "\n".join(lines) + "\n"


def render_installer_manifest(
    version: str,
    sha256_upper: str,
    release_date: str,
    product_code: str,
) -> str:
    installer_url = (
        f"https://github.com/PavluntiyJ/swarmplay/releases/download/"
        f"v{version}/swarmplay-{version}-windows-x64-setup.exe"
    )
    lines = [
        schema_header("installer"),
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "InstallerLocale: en-US",
        "InstallerType: inno",
        "Scope: user",
        "InstallModes:",
        "  - interactive",
        "  - silent",
        "  - silentWithProgress",
        "InstallerSwitches:",
        "  Silent: /VERYSILENT /SUPPRESSMSGBOXES /NORESTART",
        "  SilentWithProgress: /SILENT /SUPPRESSMSGBOXES /NORESTART",
        "UpgradeBehavior: install",
        "Protocols:",
        f"  - {LINK_SCHEME}",
        "FileExtensions:",
        "  - acelive",
        f"ProductCode: '{product_code}'",
        f"ReleaseDate: {release_date}",
        "AppsAndFeaturesEntries:",
        "  - DisplayName: Swarmplay",
        "    Publisher: Swarmplay Contributors",
        f"    DisplayVersion: {version}",
        f"    ProductCode: '{product_code}'",
        "Installers:",
        "  - Architecture: x64",
        f"    InstallerUrl: {installer_url}",
        f"    InstallerSha256: {sha256_upper}",
        "ManifestType: installer",
        f"ManifestVersion: {MANIFEST_VERSION}",
    ]
    return "\n".join(lines) + "\n"


def render_locale_manifest(version: str) -> str:
    lines = [
        schema_header("defaultLocale"),
        f"PackageIdentifier: {PACKAGE_ID}",
        f"PackageVersion: {version}",
        "PackageLocale: en-US",
        "Publisher: Swarmplay Contributors",
        "PublisherUrl: https://github.com/PavluntiyJ/swarmplay",
        "PublisherSupportUrl: https://github.com/PavluntiyJ/swarmplay/issues",
        "PackageName: Swarmplay",
        "PackageUrl: https://github.com/PavluntiyJ/swarmplay",
        "License: MIT",
        "LicenseUrl: https://github.com/PavluntiyJ/swarmplay/blob/main/LICENSE",
        (
            "ShortDescription: Lightweight click-a-link player launcher for public "
            "P2P live streams powered by Outpace and mpv."
        ),
        "Tags:",
        "  - mpv",
        "  - outpace",
        "  - p2p",
        "  - player",
        "  - streaming",
        f"ReleaseNotesUrl: https://github.com/PavluntiyJ/swarmplay/releases/tag/v{version}",
        "Documentations:",
        "  - DocumentLabel: Documentation",
        "    DocumentUrl: https://github.com/PavluntiyJ/swarmplay#readme",
        "ManifestType: defaultLocale",
        f"ManifestVersion: {MANIFEST_VERSION}",
    ]
    return "\n".join(lines) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Generate WinGet 1.12.0 manifest YAML files for PavluntiyJ.Swarmplay."
    )
    parser.add_argument(
        "--version",
        help="Package version (X.Y.Z). Defaults to package.version in Cargo.toml.",
    )
    source_group = parser.add_mutually_exclusive_group(required=True)
    source_group.add_argument(
        "--installer",
        type=Path,
        help="Path to swarmplay-<version>-windows-x64-setup.exe to hash with SHA-256.",
    )
    source_group.add_argument(
        "--sha256",
        help="64-hex SHA-256 checksum of the Windows x64 installer.",
    )
    parser.add_argument(
        "--release-date",
        help="Release date (YYYY-MM-DD). Defaults to today's UTC date.",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path("build/winget"),
        help="Output root directory (default: build/winget).",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        version_raw = args.version or read_cargo_version(CARGO_TOML)
        version = validate_version(version_raw)
        sha256_upper = (
            sha256_file(args.installer)
            if args.installer is not None
            else validate_sha256(args.sha256)
        )
        release_date_raw = (
            args.release_date
            if args.release_date is not None
            else datetime.datetime.now(datetime.timezone.utc).date().isoformat()
        )
        release_date = validate_release_date(release_date_raw)
        app_id_guid = read_app_id_guid(INNO_ISS)
    except (ValueError, OSError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    product_code = f"{{{app_id_guid}}}_is1"
    manifest_dir = (
        args.out_dir / "manifests" / "p" / "PavluntiyJ" / "Swarmplay" / version
    )
    manifest_dir.mkdir(parents=True, exist_ok=True)

    files = {
        f"{PACKAGE_ID}.yaml": render_version_manifest(version),
        f"{PACKAGE_ID}.installer.yaml": render_installer_manifest(
            version, sha256_upper, release_date, product_code
        ),
        f"{PACKAGE_ID}.locale.en-US.yaml": render_locale_manifest(version),
    }

    for filename, content in files.items():
        target = manifest_dir / filename
        with target.open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(content)

    print(f"Wrote WinGet manifests to {manifest_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
