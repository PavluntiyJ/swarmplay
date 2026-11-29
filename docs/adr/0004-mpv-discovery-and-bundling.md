# ADR 0004: mpv Discovery, Config Isolation, and Third-Party Distribution

- **Status**: Accepted
- **Date**: 2026-11-26

## Context

Swarmplay uses `mpv` as the entire player and UI (with `uosc` OSC and Swarmplay's status overlay Lua script). On Windows, prebuilt `shinchiro/mpv-winbuild-cmake` archives bundle ~50 GPL/LGPL libraries built from rolling git `HEAD` without recording exact dependency revisions or providing a single source archive (and GitHub Releases are pruned after 30 builds). On Linux, distros provide `mpv` natively or via Flatpak.

## Decision

### 1. Windows: Download Pinned `mpv` with SHA-256 Verification (Not Bundled)

- Swarmplay's Windows installer and portable `.zip` bundle **only** `swarmplay.exe`, `outpace.exe` (the version pinned in `third-party.toml`, currently `v1.4.0`; AGPL-3.0-or-later), `uosc` (`5.13.0`, LGPL-2.1-only), Swarmplay's `mpv-config/` files (`mpv.conf`, `input.conf`, `scripts/swarmplay_status.lua`), `THIRD_PARTY_NOTICES.md`, and license texts. Matching source archives for `outpace` and `uosc` are attached to every GitHub Release.
- `mpv` is **not bundled** in Swarmplay archives. Instead, `third-party.toml` pins the exact `shinchiro` Windows x64 `.7z` archive hosted on **SourceForge** (long-term retention) together with its exact **SHA-256** checksum:
  - Installer (Inno Setup): downloads and SHA-256-verifies `mpv` into a temporary file with progress UI, then extracts to `{app}\mpv\` (removed on uninstall).
  - Portable `.zip`: on first run (when `mpv\mpv.exe` is not yet present next to `swarmplay.exe`), the launcher shows a native progress UI, downloads the pinned archive into a temporary file, verifies SHA-256, and extracts to `mpv\` atomically only after verification passes.
  - Both paths display a clear error and **Retry** button on network failure or checksum mismatch — never crashing and never running an unverified binary.
- **Architectural decoupling**: Swarmplay's playback launcher depends **only** on resolving an `mpv.exe` binary path and passing `--config-dir=<swarmplay_mpv_config_dir>`. It has no hard coupling to how `mpv.exe` was obtained.
- **Deferred alternative (Offline Windows Installer)**: If an offline Windows installer is needed later, Swarmplay can switch to bundling an `mpv` build whose upstream publishes complete corresponding sources (for example, MSYS2 `mingw-w64-ucrt-x86_64-mpv` packages and their source tarballs) by changing **only** the packaging/build step and `third-party.toml`, with zero changes to the launcher core.

### 2. Windows Config Isolation

- Always launch `mpv.exe` with `--config-dir=<swarmplay_mpv_config_dir>` pointing to Swarmplay's dedicated config directory (`mpv-config/`), keeping any user personal `mpv` installation and `%APPDATA%\mpv` config completely untouched.

### 3. Linux: Ordered Discovery + Distro-Aware Fallback

Do not bundle `mpv` on Linux. Discover in this exact order:
1. `mpv` executable on `PATH`.
2. Flatpak `io.mpv.Mpv` (checking `flatpak info io.mpv.Mpv` when `flatpak` is on `PATH`; `src/player/flatpak.rs`). Not used when `SWARMPLAY_MPV_BIN` is set. Started as `flatpak run --die-with-parent --filesystem=<data_dir> --filesystem=<mpv_config_dir>:ro --filesystem=<config_dir>:ro --env=… io.mpv.Mpv <mpv args>`:
   - `--die-with-parent` keeps the no-orphan guarantee: `PR_SET_PDEATHSIG` on the `flatpak` process alone does not reach mpv inside `bwrap` (verified: without it, mpv survives `kill -9` of the launcher).
   - The data directory is shared read-write because mpv's IPC socket lives there. Flatpak redirects `XDG_*` to `~/.var/app/io.mpv.Mpv`, so `SWARMPLAY_DATA_DIR` and `SWARMPLAY_CONFIG_DIR` are passed explicitly.
   - *Amended 2026-11-27 (pre-release audit, F-09):* the overlay no longer starts `swarmplay` inside the sandbox (the launcher is often not visible there, and an engine started there would live and die in the sandbox's PID namespace). The launcher that started the window listens on its IPC socket (`src/player/launcher_bridge.rs`): the script sends `script-message swarmplay-launcher-request <id> <run|detach> <args>`, the launcher runs allowed actions (`--check-link`, opening a link, the menu actions) on the host and answers with `script-message-to swarmplay_status swarmplay-launcher-reply`. Link handling in the menu therefore works in Flatpak mode too.
   - Flatpak cannot share paths under `/usr`, so this fallback is for the AppImage (its config is under `/tmp/.mount_*`). The `.rpm` and `.deb` depend on the system `mpv`.
3. If neither is found, inspect `/etc/os-release` (`ID`, `ID_LIKE`) and `/run/ostree-booted` to detect the distribution family and present a native dialog (`zenity` or `kdialog`, see `src/dialogs.rs`) with the exact install command (`src/player/install_hint.rs`):
   - Debian / Ubuntu / derivatives: `sudo apt update && sudo apt install mpv`
   - Fedora standard: `sudo dnf install mpv`
   - Fedora Atomic / Silverblue / Kinoite / Bazzite (`/run/ostree-booted` present): `flatpak install flathub io.mpv.Mpv`
   - Arch / CachyOS / EndeavourOS / Manjaro: `sudo pacman -S mpv`
   - openSUSE: `sudo zypper install mpv`
   - SteamOS (Arch family, but read-only system): `flatpak install flathub io.mpv.Mpv`
   - Fallback: generic instructions to install `mpv` or `flatpak install flathub io.mpv.Mpv`.

`.deb` and `.rpm` packages declare `mpv` as a package dependency; the AppImage and the portable `.tar.gz` use the discovery above.

### 4. Pinned Manifest & No Runtime "Latest"

- Pin exact versions, URLs, and SHA-256 digests for `outpace`, `uosc`, and `mpv_windows` in `third-party.toml`.
- Build scripts verify SHA-256 on every download and fail on mismatch. Runtime never fetches `"latest"`.
- A weekly scheduled CI workflow (`check-mpv-pin.yml`) checks that the pinned SourceForge `mpv` URL still resolves and matches its SHA-256, opening an issue if upstream breaks.

## Alternatives Considered

- **Bundling `shinchiro` `mpv` directly in Swarmplay releases**: Fails strict GPLv3 corresponding-source traceability because `shinchiro/mpv-winbuild-cmake` does not pin exact git revisions for all ~50 statically linked dependencies.
- **Bundling `mpv` in Linux AppImage**: Bloats the archive by ~60–100 MB and introduces GPU/audio driver mismatches across distributions.
- **Embedding `libmpv` via FFI**: Couples Swarmplay's MIT Rust launcher directly to GPL/LGPL C ABI symbols.

## Consequences

- Swarmplay fully satisfies AGPL-3.0 (`outpace`) and LGPL-2.1 (`uosc`) source-availability obligations on every GitHub Release without misrepresenting transitive GPLv3 sources it does not control.
- Windows installation/first-run requires internet access (documented clearly in `README.md`).
- Switching to an offline `mpv` source in the future requires modifying only the build/packaging step.
