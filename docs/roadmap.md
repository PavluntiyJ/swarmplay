# Roadmap

Items below record the verification done for the first release (`v0.1.0`, sections 0 and 6), the features added since then, deferred features, and the manual checks that are still open (section 7). Struck-through items are done.

## 0. Pre-Release Baseline (`v0.1.0`, done)

- ~~Finalize the Windows installer decision in [ADR 0001](adr/0001-windows-installer.md) after portable testing in Windows Sandbox~~ (done: Accepted, implemented with Inno Setup 7.1.1).
- ~~Build the Windows installer (`swarmplay-<version>-windows-x64-setup.exe`) and verify install, `mpv` download/SHA-256 check, `acestream://` browser launch, upgrade-in-place, and full uninstall cleanup inside **Windows Sandbox**~~ (done: verified install, `mpv` download/SHA-256, `acestream://` launch, upgrade, and uninstall; rebuilt with application icons for final visual check).
- ~~Add Russian localization to the Windows installer~~ (done: `Russian.isl` + localized `[CustomMessages]`, selected automatically from the Windows UI language).

### Linux (verified on Fedora 45 KDE Plasma, 2026-11-27)

- ~~Per-user stream-link registration (`src/protocol/linux.rs`, [ADR 0007](adr/0007-linux-link-registration.md)) wired into the first-run question and the player menu~~ (done: `kde-open`, `xdg-open` and `gio open` launch Swarmplay; `gio mime` and `xdg-mime query default` agree with `--link-status`).
- ~~`.rpm`, `.deb` and AppImage builds (`scripts/build-linux-packages.sh`) with install/play/uninstall smoke tests in CI~~ (done: rpm on `fedora:45`, deb on `ubuntu:24.04` and `debian:trixie`, AppImage on the host).
- ~~No orphan `mpv` after the launcher is killed~~ (done: `PR_SET_PDEATHSIG` on the mpv child as well as on `outpace`).
- ~~`mpv` under Wayland and XWayland~~ (done: `waylandvk` and `x11vk` contexts).
- ~~Flatpak `io.mpv.Mpv` fallback for the AppImage~~ (done: used when no `mpv` is on `PATH`; playback, single-window handoff from the host, links pasted into the window (checked and opened on the host through the launcher bridge), and cleanup after `kill -9` verified with `io.mpv.Mpv` 0.42.0; with the launcher bridge the in-player **Link handling** item stays available and runs on the host, see [ADR 0004](adr/0004-mpv-discovery-and-bundling.md) §3).
- ~~Show the distro-specific `mpv` install command when `mpv` is missing ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md))~~ (done: `src/player/install_hint.rs`).
- ~~One release for Windows and Linux (`release.yml`: draft release, `SHA256SUMS`, source archives, see [releasing.md](releasing.md)) and a portable Linux `.tar.gz`~~ (done; first real run with the `v0.1.0` tag). No AUR package: the AppImage and the portable `.tar.gz` cover Arch-based distributions.
- Supported Linux distributions are current releases only (no builds for older glibc).

## 1. Local `.acelive` Transport File Support

- ~~Register `.acelive` file association and launch local transport files via an ephemeral loopback HTTP server~~ (done in `v0.3.0`: implemented via an isolated per-session `outpace` child + `LocalTransportServer` with `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`, keeping the shared engine strictly protected against SSRF; see [ADR 0008](adr/0008-local-acelive-files.md)). `.torrent` files remain out of scope.

## 2. Opt-In Inbound Full-Participant Mode UI & Windows Firewall Rule (Deferred)

- Add an optional installer task / settings toggle for enabling `OUTPACE_ENABLE_INBOUND=1` on TCP `8621`, with explicit UAC-elevated `netsh advfirewall` rule creation and uninstall cleanup as outlined in [ADR 0001](adr/0001-windows-installer.md).

## 3. Offline Windows Installer (Deferred)

- Evaluate switching the Windows `mpv` source from runtime/install-time SourceForge download to a bundled build with complete, reproducible upstream source archives (such as MSYS2 `mingw-w64-ucrt-x86_64-mpv` packages and their matching source tarballs), requiring changes only to the packaging/build step ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md)).

## 4. macOS Support (Deferred)

- Add Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) launcher builds, URL scheme registration (`Info.plist` `CFBundleURLTypes`), and macOS `mpv` discovery (Homebrew / `.app` bundle). Outpace already publishes official macOS binaries.

## 5. Distribution Polish & Code Signing

- ~~Add a WinGet community manifest generator for `PavluntiyJ.Swarmplay`~~ (done in `v0.3.0`: `scripts/generate-winget-manifests.py` + `tests/winget_manifest.rs`; submission instructions in [releasing.md](releasing.md#6-publishing-to-winget-pavluntiyjswarmplay)).
- **Windows code signing (deferred)**: Applying for free open-source code signing (e.g., SignPath Foundation) remains deferred until user growth warrants the signing and maintenance overhead.

## 6. Right After v0.1.0 (from the pre-release audit)

Deferred by the maintainer on 2026-11-27; none of these blocks the first release.

- ~~**Windows portable first run**: show download progress for the ~35 MB `mpv` archive (native progress dialog) and take a lock so two simultaneous first starts do not download twice (audit F-16)~~ (done: Task Dialog with progress bar and Cancel in `src/progress_window.rs`; `mpv.install.lock` makes a second start wait and reuse the result).
- ~~**Smaller fixes**: window icon `WM_SETICON` timeout/DPI handling, Lua timer/retry details (F-54, F-56), `SUN_LEN` guard (F-58)~~ (done: `WM_SETICON`/DPI hardening, Lua timer/retry fixes for F-54 and F-56, and `src/socket_dir.rs` keeping socket paths within `sun_path` with `$XDG_RUNTIME_DIR/swarmplay` and `/tmp/swarmplay-<uid>` fallback).
- ~~**Test reliability**: the engine startup-timeout test, offline/isolated diagnose tests, Windows window-icon and single-window edge cases, and Flatpak end-to-end tests in CI (F-48, F-49, F-62)~~ (done).
- **ADR 0002 measurement**: moved to section 7.

## 7. Open Manual Verification

- Click a stream link in **Firefox** on KDE and confirm the browser's "open with" prompt starts Swarmplay (Firefox was not installed on the test machine; the OS-level openers it relies on are verified).
- **ADR 0002 measurement**: startup prebuffer `30000` vs `10000` ms on cold and warm starts against live Outpace `1.4.0`, on a host system ([ADR 0002](adr/0002-stream-format-ts-vs-hls.md)).
