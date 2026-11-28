# Roadmap

Items below track pre-release Windows and Linux verification before `v0.1.0` and deferred features explicitly **out of scope for v0.1**.

## 0. Pre-Release (Before v0.1.0 Release)

- ~~Finalize the Windows installer decision in [ADR 0001](adr/0001-windows-installer.md) after portable testing in Windows Sandbox~~ (done: Accepted, implemented with Inno Setup 7.1.1).
- ~~Build the Windows installer (`swarmplay-<version>-windows-x64-setup.exe`) and verify install, `mpv` download/SHA-256 check, `acestream://` browser launch, upgrade-in-place, and full uninstall cleanup inside **Windows Sandbox**~~ (done: verified install, `mpv` download/SHA-256, `acestream://` launch, upgrade, and uninstall; rebuilt with application icons for final visual check).
- ~~Add Russian localization to the Windows installer~~ (done: `Russian.isl` + localized `[CustomMessages]`, selected automatically from the Windows UI language).

### Linux (verified on Fedora 45 KDE Plasma, 2026-11-27)

- ~~Per-user stream-link registration (`src/protocol/linux.rs`, [ADR 0007](adr/0007-linux-link-registration.md)) wired into the first-run question and the player menu~~ (done: `kde-open`, `xdg-open` and `gio open` launch Swarmplay; `gio mime` and `xdg-mime query default` agree with `--link-status`).
- ~~`.rpm`, `.deb` and AppImage builds (`scripts/build-linux-packages.sh`) with install/play/uninstall smoke tests in CI~~ (done: rpm on `fedora:45`, deb on `ubuntu:24.04` and `debian:trixie`, AppImage on the host).
- ~~No orphan `mpv` after the launcher is killed~~ (done: `PR_SET_PDEATHSIG` on the mpv child as well as on `outpace`).
- ~~`mpv` under Wayland and XWayland~~ (done: `waylandvk` and `x11vk` contexts).
- Click a stream link in **Firefox** on KDE and confirm the browser's "open with" prompt starts Swarmplay (Firefox was not installed on the test machine; the OS-level openers it relies on are verified).
- ~~Flatpak `io.mpv.Mpv` fallback for the AppImage~~ (done: used when no `mpv` is on `PATH`; playback, single-window handoff from the host, links pasted into the window (checked and opened on the host through the launcher bridge), and cleanup after `kill -9` verified with `io.mpv.Mpv` 0.42.0; the in-player link-handling toggle is hidden in this mode).
- ~~Show the distro-specific `mpv` install command when `mpv` is missing ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md))~~ (done: `src/player/install_hint.rs`).
- ~~One release for Windows and Linux (`release.yml`: draft release, `SHA256SUMS`, source archives, see [releasing.md](releasing.md)) and a portable Linux `.tar.gz`~~ (done; first real run with the `v0.1.0` tag). No AUR package: the AppImage and the portable `.tar.gz` cover Arch-based distributions.
- Supported Linux distributions are current releases only (no builds for older glibc).

## 1. Local `.acelive` / `.torrent` Transport File Double-Click Support (Deferred)

- **Context**: Outpace `v1.3.0` rejects `file://` URLs and local filesystem paths in public mode (`transport_url.rs` requires `http://` or `https://`; `local:<alias>` only works in static `private-peer-mode` on Unix).
- **Planned approach**:
  - Register `.acelive` file association on Windows and Linux.
  - When opened with a local `.acelive` file path, the launcher validates file size (<= 1 MiB, matching Outpace's limit), starts an ephemeral single-use HTTP handler on `127.0.0.1:<random_port>` serving that file under a random unguessable path token, sets `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1` (or evaluates security implications carefully before enabling), passes `http://127.0.0.1:<port>/<token>/stream.acelive` to Outpace via `url=`, and shuts down the ephemeral HTTP handler as soon as Outpace fetches the descriptor.

## 2. Opt-In Inbound Full-Participant Mode UI & Windows Firewall Rule (Deferred)

- Add an optional installer task / settings toggle for enabling `OUTPACE_ENABLE_INBOUND=1` on TCP `8621`, with explicit UAC-elevated `netsh advfirewall` rule creation and uninstall cleanup as outlined in [ADR 0001](adr/0001-windows-installer.md).

## 3. Offline Windows Installer (Deferred)

- Evaluate switching the Windows `mpv` source from runtime/install-time SourceForge download to a bundled build with complete, reproducible upstream source archives (such as MSYS2 `mingw-w64-ucrt-x86_64-mpv` packages and their matching source tarballs), requiring changes only to the packaging/build step ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md)).

## 4. macOS Support (Deferred)

- Add Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) launcher builds, URL scheme registration (`Info.plist` `CFBundleURLTypes`), and macOS `mpv` discovery (Homebrew / `.app` bundle). Outpace already publishes official macOS binaries.

## 5. Distribution Polish & Code Signing (Deferred)

- Apply for free open-source Windows code signing (e.g., SignPath Foundation) once releases stabilize.
- Publish a `winget` community manifest for Windows after `v0.1.x` stabilizes.

## 6. Remaining Localization (Deferred)

- Russian translation of the remaining player texts is out of scope for `v0.1`: the waiting hint, paste errors, and the Swarmplay menu are already translated (`TEXTS` in `assets/mpv-config/scripts/swarmplay_status.lua`), while the connection/reconnect status lines and engine error messages in the overlay and the native launcher dialogs (`src/main.rs`, `src/dialogs.rs`, `src/mpv_download.rs`) remain English-only.

## 7. Right After v0.1.0 (from the pre-release audit)

Deferred by the maintainer on 2026-11-27; none of these blocks the first release.

- **Windows portable first run**: show download progress for the ~35 MB `mpv` archive (native progress dialog) and take a lock so two simultaneous first starts do not download twice (audit F-16).
- **Localization**: the remaining Russian texts (section 6) and honoring `LANGUAGE` on Linux (F-34).
- **Status polling**: replace the overlay's per-second `curl` processes with a status push from the launcher over mpv IPC, faster cold-start `/healthz` polling, and skipping the SourceForge probe in Linux `--diagnose` (F-50, F-53, F-55).
- **Smaller fixes**: window icon `WM_SETICON` timeout/DPI handling, Lua timer/retry details, `SUN_LEN` guard (F-54, F-56, F-58).
- **Test reliability**: the engine startup-timeout test, offline/isolated diagnose tests, Windows window-icon and single-window edge cases, and Flatpak end-to-end tests in CI (F-48, F-49, F-62).
- **ADR 0002 measurement**: startup prebuffer `30000` vs `10000` ms on cold and warm starts.
