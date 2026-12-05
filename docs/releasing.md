# Releasing & Dependency Update Policy

Swarmplay ships **no silent self-updates**. Users always run the exact, tested combination of `(Swarmplay, Outpace, mpv, uosc)` pinned in [`third-party.toml`](../third-party.toml) and verified together in CI and manual live testing.

## 1. End-User Update Behavior

- **In-app update check**: Manual only — the player menu → **Swarmplay** → **Check for updates** (`swarmplay --check-updates`); Swarmplay never checks on its own. When a newer release exists, the window shows `"Swarmplay <version> is available. Opening the download page..."` and opens `https://github.com/PavluntiyJ/swarmplay/releases` in the browser. Nothing downloads or replaces binaries silently in the background.
- **In-place upgrade**: Running a newer Windows installer upgrades over the existing installation in `{autopf}\Swarmplay` (per-user install: `%LOCALAPPDATA%\Programs\Swarmplay`) while preserving user configuration and data directories.

## 2. Standard Update & Release Workflow

1. **Pinned manifest**: All upstream versions, download URLs, and SHA-256 digests live in [`third-party.toml`](../third-party.toml).
2. **Update PRs**:
   - **Outpace, uosc, `appimagetool` and the AppImage type 2 runtime** (plus Rust crates and GitHub Actions): Renovate (`renovate.json`) opens automated PRs updating the version pins in `third-party.toml`. `automerge` is intentionally **disabled**. Download URLs in `third-party.toml` are `{version}` templates (enforced by `tests/third_party_manifest.rs`), so a version bump changes the URL too; the SHA-256 values still have to be updated by hand in the same PR. For Outpace that is `source_sha256`, `windows_x64_sha256` and `linux_x64_sha256`, each checked against upstream's `SHA256SUMS`. Both platforms ship the official release binaries (no engine build); the Windows build fails if the new `outpace.exe` imports `VCRUNTIME*`/`MSVCP*` (`scripts/check-windows-pe-deps.ps1`), in which case keep the old pin. GitHub Actions are pinned by commit SHA with the version as a comment (`uses: owner/repo@<sha> # vX.Y.Z`); Renovate updates both, and `scripts/check-hygiene.sh` allows 40-hex tokens only in that line shape inside `.github/workflows/`. `licenses/rust-crates.txt` (license texts of the linked Rust crates) is not kept in git: the packaging scripts regenerate it from `Cargo.lock` for every package, and the package smoke tests check that it is installed. A uosc or AppImage runtime bump must re-check `licenses/bundled-components.txt` (bundled fonts, `ziggy`'s Go dependencies, the runtime's statically linked libraries).
   - **Windows `mpv` (SourceForge)**: Updated via the manual procedure in Section 3 (Renovate does not support SourceForge RSS out of the box, and automated weekly checks alert us if the pinned URL ever breaks).
3. **Automated CI verification**: Every PR runs the full Windows + Linux CI suite, including:
   - Formatting, Clippy (`-D warnings`), unit tests, `cargo-deny`, `scripts/check-hygiene.sh` (40-hex identifiers and naming), and `scripts/check-mcp-configs.py` (agent MCP config parity).
   - Outpace contract tests (`outpace serve`, `/healthz`, `/streams/ace/.../status`, stream URL, error codes).
   - `mpv` contract tests (CLI args, `--config-dir`, loading `uosc` + Swarmplay's Lua script headless without errors).
   - Mock-server download + SHA-256 verification tests (success, bad checksum, network interruption).
   - Windows PE import check: `swarmplay.exe`, `outpace.exe` and `ziggy-windows.exe` must not import the Visual C++ runtime.
   - Installer & package smoke tests.
4. **Manual live verification**: Before merging a dependency bump or cutting a release, the maintainer manually tests playback on one real public live stream end-to-end.
5. **Release notes**: the PR that bumps the version in `Cargo.toml` also adds `docs/release-notes/vX.Y.Z.md`, the "What's new" section of the release. It starts with `## What's new in X.Y.Z` and lists, in plain user terms, what changed since the previous release; even a release without visible features says what got more stable, faster or safer. Do not add a downloads section: the release workflow generates it. `scripts/check-release-notes.sh` checks the file on every CI run (for the version in `Cargo.toml`) and again before a release is built, so a version bump without notes cannot be merged or released.
6. **Merge & Tag**: Merge to `main`, then create and push a `vX.Y.Z` tag on a commit of `main` (the version in `Cargo.toml` must match).
7. **Draft GitHub Release** (`.github/workflows/release.yml`): the tag push checks the tag against `Cargo.toml`, that the commit is on `main` and that the release notes are filled in, runs the **full CI** (`ci.yml` as a reusable workflow: tests, Windows installer smoke test, Linux package install/play/uninstall smoke tests), and fetches the pinned source archives (`scripts/fetch-third-party.sh --sources`). It then creates a **draft** GitHub Release with exactly the artifacts CI built and tested:
   - Windows: `swarmplay-<ver>-windows-x64-setup.exe`, `swarmplay-<ver>-windows-x64-portable.zip`;
   - Linux: `swarmplay-<ver>-x86_64.AppImage`, `swarmplay-<ver>-linux-x86_64.tar.gz`, `swarmplay_<ver>_amd64.deb`, `swarmplay-<ver>-1.x86_64.rpm`;
   - `outpace-v<ver>-src.tar.gz`, `uosc-<ver>-src.tar.gz`, `type2-runtime-<ver>-src.tar.gz`, `fuse-<ver>.tar.xz`;
   - `THIRD_PARTY_NOTICES.md` and `SHA256SUMS` (GNU `sha256sum` format over every asset).
   Build provenance attestations are added automatically once the repository is public (GitHub supports them on private repositories only with Enterprise Cloud). A manual run of the workflow (`workflow_dispatch`) is a dry run: same pipeline, the assembled release is uploaded as a workflow artifact, and no GitHub Release is created.
   The release text is `docs/release-notes/vX.Y.Z.md` followed by a generated `## Downloads` section (per-system download table, checksum and source-archive notes).
8. **Publish**: Only publish the draft release after explicit maintainer review and approval.

## 3. Manual Procedure for Updating the Windows `mpv` Pin

SourceForge does not have a built-in Renovate datasource. Rather than maintaining a custom datasource server, `mpv` updates follow a simple manual checklist paired with the weekly `.github/workflows/check-mpv-pin.yml` monitor:

1. Check the official `mpv-player-windows` 64-bit RSS feed:
   `https://sourceforge.net/projects/mpv-player-windows/rss?path=/64bit`
2. Pick a newer baseline `mpv-x86_64-<YYYYMMDD>-git-<hash>.7z` archive (avoid `x86_64-v3` so older CPUs remain supported).
3. Download the archive locally and verify its SHA-256 checksum (and cross-check against `shinchiro/mpv-winbuild-cmake` release digests if still within the 30-build window).
4. Update `[mpv_windows]` in `third-party.toml` (`version`, `archive`, `url`, `sha256`, `size_bytes`, and `exe_sha256`). `exe_sha256` is the SHA-256 of `mpv.exe` inside the archive (extract it, then `sha256sum mpv.exe`); the installer build, the installer itself and `--diagnose` all check it.
5. Open a PR (`chore(deps): update windows mpv pin to <version>`), let CI pass (including headless `mpv` + `uosc` + Lua contract checks), perform a manual live check on Windows, and merge.

## 4. Incident & Breakage Playbook

| Scenario | How Detected | Action |
| --- | --- | --- |
| **Incompatible new Outpace release** | Weekly `.github/workflows/check-latest-outpace.yml` opens an `upstream-breakage` issue, or Renovate PR fails contract tests | **Do not merge** the bump. Keep `third-party.toml` on the working pin; fix Swarmplay's adapter/parser against the new Outpace contract in a dedicated PR before updating the pin. |
| **Upstream P2P network/protocol change** | Live stream playback fails across users | Wait for an upstream fix in `outpace-stream/outpace-engine`, then update the Outpace pin through the standard PR + CI + live verification flow. |
| **Pinned SourceForge `mpv` URL disappears or checksum fails** | Weekly `.github/workflows/check-mpv-pin.yml` opens an `upstream-breakage` issue | Re-pin `[mpv_windows]` to the latest verified SourceForge archive using Section 3 (or switch to the deferred alternative in [ADR 0004](adr/0004-mpv-discovery-and-bundling.md)) and cut a patch release. |
| **Bug in Swarmplay code** | Bug report or CI failure | Fix on a `fix/<topic>` branch with a regression test, verify CI on Windows + Linux, and cut a patch release. |

## 5. Pre-Tag Release Checklist

- [ ] `Cargo.toml` version matches the `vX.Y.Z` tag.
- [ ] `docs/release-notes/vX.Y.Z.md` describes what users get from this release (`bash scripts/check-release-notes.sh` passes).
- [ ] `third-party.toml` pins and SHA-256 digests are up to date and verified.
- [ ] `THIRD_PARTY_NOTICES.md` and `licenses/` match the bundled components (`outpace`, `uosc`, and the AppImage runtime with libfuse).
- [ ] `README.md` download links/table and `docs/engine-notes.md` reflect the current release.
- [ ] Full CI suite passes on `main` (Windows + Linux + Fedora RPM container + Ubuntu DEB container + `cargo-deny` + hygiene).
- [ ] Maintainer confirmed one live public stream manually.
- [ ] Draft release inspected (`SHA256SUMS`, artifacts, `outpace` + `uosc` source archives attached, plus `type2-runtime` + `fuse-3.15.0.tar.xz` when the AppImage is attached) before explicit maintainer approval to publish.

## 6. Publishing to WinGet (`PavluntiyJ.Swarmplay`)

After the GitHub Release is published:

1. **Download or verify the published installer checksum**: obtain `swarmplay-<ver>-windows-x64-setup.exe` (or read its digest from `SHA256SUMS` on the release).
2. **Generate the WinGet manifests**: run `python scripts/generate-winget-manifests.py --installer dist/swarmplay-<ver>-windows-x64-setup.exe` (or pass `--sha256 <64-hex> --version <ver>`). Manifests are written to `build/winget/manifests/p/PavluntiyJ/Swarmplay/<ver>/`. On Windows use `python` or `py`: `python3` may resolve to the Microsoft Store execution alias stub.
3. **Validate locally on Windows**: run `winget validate --manifest build/winget/manifests/p/PavluntiyJ/Swarmplay/<ver>` and confirm all schema and installer checks pass.
4. **Test local install (recommended)**: enable local manifests (`winget settings --enable LocalManifestFiles`) and test `winget install --manifest build/winget/manifests/p/PavluntiyJ/Swarmplay/<ver>` in Windows Sandbox or a clean profile.
5. **Submit or update the `microsoft/winget-pkgs` PR**: copy the generated directory into a fork of `microsoft/winget-pkgs` under `manifests/p/PavluntiyJ/Swarmplay/<ver>/` and open a PR (or run `wingetcreate update PavluntiyJ.Swarmplay --version <ver> --urls https://github.com/PavluntiyJ/swarmplay/releases/download/v<ver>/swarmplay-<ver>-windows-x64-setup.exe --submit`).
