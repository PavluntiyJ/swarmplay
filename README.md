# Swarmplay

[![Latest release](https://img.shields.io/github/v/release/PavluntiyJ/swarmplay?label=release)](https://github.com/PavluntiyJ/swarmplay/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/PavluntiyJ/swarmplay/total)](https://github.com/PavluntiyJ/swarmplay/releases)
[![CI](https://github.com/PavluntiyJ/swarmplay/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/PavluntiyJ/swarmplay/actions/workflows/ci.yml)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-informational)](#download)
[![Rust](https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2FPavluntiyJ%2Fswarmplay%2Fmain%2FCargo.toml&query=%24.package%5B%27rust-version%27%5D&label=rust&color=orange)](rust-toolchain.toml)
[![License: MIT](https://img.shields.io/github/license/PavluntiyJ/swarmplay)](LICENSE)

A lightweight, ad-free, open-source launcher for public, unencrypted P2P live streams: click a link and watch in [mpv](https://mpv.io) with [uosc](https://github.com/tomasklaen/uosc), powered by the [Outpace](https://github.com/outpace-stream/outpace-engine) engine.

Swarmplay opens `acestream://` links and `.acelive` files from your browser, file manager, or command line.

<p align="center">
  <a href="https://github.com/PavluntiyJ/swarmplay/releases/latest"><img alt="Download the latest version" src="https://img.shields.io/badge/%E2%AC%87%20Download-latest%20version-2ea44f?style=for-the-badge"></a>
</p>

> [!NOTE]
> Swarmplay is an independent project and is **not** affiliated with the Outpace, mpv, or uosc projects. Third-party components, licenses, and trademarks are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## Download

1. Open the **[latest release](https://github.com/PavluntiyJ/swarmplay/releases/latest)**.
2. Scroll down to **Assets** and click the one file for your system from the table below. You do not need the other files (source archives, `SHA256SUMS`, notices).
3. Run it and follow [How It Works](#how-it-works-3-steps).

| Your system | File to download | Notes |
| --- | --- | --- |
| **Windows 10 / 11** (most people) | `swarmplay-<version>-windows-x64-setup.exe` | Per-user installer, no administrator rights required. Needs internet access during installation to download and verify `mpv`. |
| Windows, without installing | `swarmplay-<version>-windows-x64-portable.zip` | Unpack anywhere and run `swarmplay.exe`. Downloads and verifies `mpv` on first run. |
| **Ubuntu, Debian, Linux Mint** | `swarmplay_<version>_amd64.deb` | `sudo apt install ./swarmplay_<version>_amd64.deb`. Installs the system `mpv` package. |
| **Fedora** | `swarmplay-<version>-1.x86_64.rpm` | `sudo dnf install ./swarmplay-<version>-1.x86_64.rpm`. Installs the system `mpv` package. |
| Any other Linux | `swarmplay-<version>-x86_64.AppImage` | Single file: make it executable and run it. Uses the system `mpv`, or Flatpak `io.mpv.Mpv` when no system `mpv` is installed. |
| Linux, without installing | `swarmplay-<version>-linux-x86_64.tar.gz` | Unpack anywhere and run `./swarmplay`; for Arch-based and other distributions without a package. Uses the system `mpv`, or Flatpak `io.mpv.Mpv`. |

Not sure? On Windows take the `setup.exe`; on Linux take the `.deb` (Ubuntu-like) or `.rpm` (Fedora), otherwise the AppImage. Only 64-bit x86 PCs are supported (no ARM, no macOS).

> [!IMPORTANT]
> **Windows internet requirement**: To keep Swarmplay's own release archives minimal and fully compliant with open-source source distribution obligations, `mpv` is **not** bundled inside the Windows installer or portable `.zip`. Both download the pinned `mpv` archive from SourceForge and verify its SHA-256 checksum automatically. **Offline installation on Windows is not supported.**

---

## How It Works (3 Steps)

1. **Install**: Run the installer (or extract the portable `.zip` / AppImage). When asked whether Swarmplay should open stream links and `.acelive` files, confirm **Yes** (enabled by default). With the Linux `.deb` / `.rpm`, start Swarmplay once from the application menu after installing: installing the package does not take over stream links, and the first start asks.
2. **Click a link or open a file**: Click a stream link in your browser or open a `.acelive` file and confirm opening Swarmplay. You can also start Swarmplay from the Start menu and paste a link or a stream ID into its window (**Ctrl+V**, or with the mouse: the **Paste** button or the **Paste link or ID** menu item) or drag a link or `.acelive` file there. Settings such as link handling are in the window's menu (right click → **Swarmplay**).
3. **Watch**: `mpv` opens **immediately** and displays connection progress on screen (`Connecting... peers: N, buffer: X%`) during the 20–60 s cold start, then plays the stream. When you close `mpv`, the background engine shuts down shortly after — nothing lingers in the background.

---

## Important Notes

### Windows SmartScreen Warning
Early releases of Swarmplay are **unsigned**. When running the installer or portable executable for the first time, Windows SmartScreen may show *"Windows protected your PC"*. Click **More info** -> **Run anyway** (only if downloaded directly from `https://github.com/PavluntiyJ/swarmplay/releases` and verified against `SHA256SUMS`). Open-source code signing (such as SignPath Foundation) is planned for future releases.

### Network, Firewall, and Seeding
- By default, Swarmplay runs Outpace with **outbound-only reciprocal seeding** (`OUTPACE_ENABLE_INBOUND=0`, `OUTPACE_ENABLE_SEEDING=1`). It uploads pieces over connections it opens itself and does **not** open a listening port (`8621`), so Windows Firewall will not prompt you and no admin privileges are needed.
- Advanced users can opt into full-participant inbound seeding (TCP `8621`) with `enable_inbound = true` in [`config.toml`](docs/troubleshooting.md#7-configuration-configtoml).
- Swarmplay binds the local HTTP API strictly to `127.0.0.1` on a **random free port** chosen each time the engine starts, so web pages cannot guess it and it never conflicts with another local P2P engine on the common default port `6878`. A fixed port can be set with `preferred_port` in the configuration file.
- **Browser JavaScript port `6878` note**: Websites that talk directly to `http://127.0.0.1:6878` via browser JavaScript instead of opening stream links are **not** supported unless you deliberately configure Swarmplay to bind to port `6878`.

### Scope & Privacy
- Supports **public, unencrypted** live streams only, in every link form Outpace accepts (`content_id`, `infohash`, `magnet`, and transport-file `url` parameters) as well as local `.acelive` files.
- No ads, no accounts, no telemetry, no analytics, and no built-in channel catalogs or EPG.
- Logs automatically mask content identifiers and infohashes.

---

## Troubleshooting

- **"Connecting..." takes 20–60 s or shows "No peers found"**: Public P2P swarms need time to locate peers via DHT/trackers. If zero peers respond, the stream may currently have no active seeders.
- **Linux says `mpv` is missing**: Run the command shown in the dialog. It is one of: install `mpv` with your package manager (`sudo apt install mpv`, `sudo dnf install mpv`, `sudo pacman -S mpv`) or, for the AppImage, from Flatpak (`flatpak install flathub io.mpv.Mpv`, for example on Fedora Atomic / Bazzite). The `.deb` and `.rpm` packages install it automatically.
- **Links do not open on Linux**: Turn link handling on in the player menu (right click → **Swarmplay**) or run `swarmplay --register`. It writes a per-user `swarmplay.desktop` and sets it as the default in `~/.config/mimeapps.list`; `swarmplay --unregister` removes it again. Dialogs (the first-run question, errors) use `zenity`, or `kdialog` on KDE; the packages recommend both. Without either, the first-run question is asked again on the next start, and `swarmplay --register` turns link handling on.
- **Logs**: Rotating logs are stored in your per-user Swarmplay data directory (with content IDs masked): player menu → **Swarmplay** → **Open logs folder**. Check them before opening a bug report.
- **Settings** (one window or several, engine port, seeding, buffering): optional `config.toml`, see [Configuration](docs/troubleshooting.md#7-configuration-configtoml).
- **Uninstalling**: run `swarmplay --unregister` first (the Windows installer does it itself), see [Uninstalling](docs/troubleshooting.md#8-uninstalling).
- More: [docs/troubleshooting.md](docs/troubleshooting.md).

---

## Developer Guide

### Prerequisites
- Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`1.100.1`; MSRV `1.99.1` in `Cargo.toml`)
- `cargo-deny` (optional locally, enforced in CI)

### Build & Local Checks

```bash
git config core.hooksPath .githooks
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo deny check
bash scripts/check-hygiene.sh
python scripts/check-mcp-configs.py
```

Linux packages (`.rpm`, `.deb`, AppImage, portable `.tar.gz`) are built with `bash scripts/build-linux-packages.sh all`; see [docs/packaging.md](docs/packaging.md#linux-packages).

See [docs/architecture.md](docs/architecture.md), [docs/engine-notes.md](docs/engine-notes.md), [docs/packaging.md](docs/packaging.md), [docs/releasing.md](docs/releasing.md), and [CONTRIBUTING.md](CONTRIBUTING.md) for architecture details, ADRs, and contribution rules.

## License

- Swarmplay's own code: [MIT](LICENSE)
- Bundled third-party components (`Outpace` `AGPL-3.0-or-later`, `uosc` `LGPL-2.1-only`): see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
