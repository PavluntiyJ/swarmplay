# Swarmplay

A lightweight, ad-free, open-source **"click a link and watch"** player launcher for public, unencrypted P2P live streams — powered by the [Outpace](https://github.com/outpace-stream/outpace-engine) engine and [mpv](https://mpv.io) with [uosc](https://github.com/tomasklaen/uosc).

Swarmplay opens `acestream://` links and `.acelive` files from your browser, file manager, or command line.

> [!NOTE]
> Swarmplay is an independent project and is **not** affiliated with the Outpace, mpv, or uosc projects. Third-party components, licenses, and trademarks are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## Downloads

Download the latest release for your platform from **[GitHub Releases](https://github.com/PavluntiyJ/swarmplay/releases)**:

| Platform | Package | Notes |
| --- | --- | --- |
| **Windows x64** | `swarmplay-<version>-windows-x64-setup.exe` | Recommended per-user installer (no administrator rights required). Requires internet access during installation to download and verify `mpv`. |
| **Windows x64 (Portable)** | `swarmplay-<version>-windows-x64-portable.zip` | No installer. Downloads and verifies `mpv` on first run. |
| **Linux x86_64** | `swarmplay-<version>-x86_64.AppImage` | Single-file executable for current distributions; uses the system `mpv`, or Flatpak `io.mpv.Mpv` when no system `mpv` is installed. |
| **Debian / Ubuntu** | `swarmplay_<version>_amd64.deb` | Depends on the system `mpv` package. |
| **Fedora** | `swarmplay-<version>-1.x86_64.rpm` | Requires the system `mpv` package (`sudo dnf install ./swarmplay-<version>-1.x86_64.rpm`). |
| **Linux x86_64 (Portable)** | `swarmplay-<version>-linux-x86_64.tar.gz` | Unpack anywhere and run `./swarmplay`; for Arch-based and other distributions without a package. Uses the system `mpv`, or Flatpak `io.mpv.Mpv` when no system `mpv` is installed. |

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
