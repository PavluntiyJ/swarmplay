# Troubleshooting & Diagnostics

Swarmplay ships built-in diagnostics and debug logging modes that never affect normal launches and automatically mask stream content IDs and infohashes.

## 1. Quick Health Check (`--diagnose`)

Run Swarmplay from a terminal with `--diagnose` to check your environment without starting playback:

```powershell
.\swarmplay.exe --diagnose      # Windows (portable folder or %LOCALAPPDATA%\Programs\Swarmplay)
```

```bash
swarmplay --diagnose             # Linux .rpm / .deb (AppImage: ./swarmplay-*.AppImage --diagnose)
```

`--diagnose` prints a report and exits with code `0` on `Summary: OK` or non-zero if issues were detected:
- Swarmplay version, platform, and pinned component versions (`outpace`, `uosc`, `mpv`)
- Resolved `mpv` executable path and SHA-256 verification against `third-party.toml` (Windows)
- Current per-user `acestream://` handler registration (`Swarmplay`, another application, or not registered)
- Live HTTPS/TLS check against the pinned `mpv` download URL (`HEAD` / small byte-range request; Windows only, because Linux uses the system `mpv`; set `SWARMPLAY_DIAGNOSE_SKIP_HTTPS=1` to skip it offline)
- The engine port setting (a random free loopback port by default; with `preferred_port` set, whether that port is free)
- A trial `outpace` launch on an ephemeral loopback port, `/healthz` response check, and clean shutdown
- Windows PE import-table check verifying that none of `swarmplay.exe`, `outpace.exe` and `mpv.exe` depends on `VCRUNTIME*.dll` or `MSVCP*.dll` (the Visual C++ Redistributable, which a clean Windows does not have). Every binary Swarmplay ships is statically linked, including the official `outpace.exe` since Outpace 1.5.0. A `PE deps (...): FAIL` line means a binary was replaced by a build that needs that runtime (for example an older `outpace.exe` copied in by hand, or an `mpv.exe` picked up from `PATH`); reinstall Swarmplay or unzip the portable archive again from an official release

`--diagnose` never prints stream content IDs, infohashes, or stream URLs.

## 2. Terminal Debug Mode (`--debug`)

Launch Swarmplay from a terminal with `--debug` (before the link or command):

```powershell
.\swarmplay.exe --debug acestream://0123456789abcdef0123456789abcdef01234567
```

```bash
swarmplay --debug acestream://0123456789abcdef0123456789abcdef01234567
```

On Linux the logs are printed to the terminal directly. When `--debug` is passed on Windows, Swarmplay attaches to the parent terminal (`AttachConsole(ATTACH_PARENT_PROCESS)`) and prints live prefixed logs:
- `[launcher]` — link parsing (with masked IDs), `mpv` / registration first-run steps, port selection, engine launch or reuse, `/healthz` and `/status` responses, resolved `mpv` arguments, and exit codes
- `[engine]` — live stdout/stderr output from `outpace` (masked)
- `[mpv]` — live stdout/stderr output from `mpv` (masked)

## 3. Browser Launch Debug Console (`SWARMPLAY_DEBUG=1`, Windows)

On Linux, run `swarmplay --debug <link>` from a terminal instead (section 2).

When a link is clicked in a web browser (`acestream://...`), Windows starts `swarmplay.exe` as a GUI application without a terminal window.

To inspect a browser-triggered launch:
1. Set `SWARMPLAY_DEBUG=1` (either in the current shell before opening the browser, or in User Environment Variables).
2. Click the `acestream://` link in your browser.
3. Swarmplay automatically opens a dedicated console window (`AllocConsole`) showing `[launcher]`, `[engine]`, and `[mpv]` logs in real time.
4. During playback in `--debug` or `SWARMPLAY_DEBUG=1`, Swarmplay also logs `[stats]` snapshots every 10 seconds (`dropped_vo`, `dropped_dec`, `hwdec`, `avsync`, `cache_dur`, `paused_for_cache`, `rebuffers`) into `mpv.log` without spamming per-frame status lines.
5. After `mpv` closes, the console window stays open and waits for **Enter** so you can read or copy all output before it closes.

## 4. Exporting Masked Logs & Windows Sandbox (`--collect-logs`)

To export all masked logs (`swarmplay.log*`, `supervisor.log*`, `outpace.log*`, `outpace-local.log*`, `mpv.log*`) together with `diagnose.txt` into a single `.zip` archive:

```powershell
.\swarmplay.exe --collect-logs C:\Users\WDAGUtilityAccount\Desktop\sandbox-out
```

Inside **Windows Sandbox** (launched via `dist\swarmplay-sandbox.wsb`), `Desktop\sandbox-out` is mounted read-write to `dist\sandbox-out\` on the host so the generated `swarmplay-logs-<YYYYMMDD-HHMMSS>.zip` archive is immediately accessible outside the Sandbox.

## 5. Log Files, Stream-Drop Recovery & Secret Masking

Swarmplay writes rotating UTF-8 logs (`1 MiB` max per file, up to 3 rotations: `.log.1`..`.log.3`) in the per-user logs directory:
- Windows: `%LOCALAPPDATA%\swarmplay\Swarmplay\data\logs\`
- Linux: `~/.local/share/swarmplay/logs/` (`$XDG_DATA_HOME/swarmplay/logs/`)
- Both: the player menu → **Swarmplay** → **Open logs folder**
- Files:
  - `swarmplay.log` — launcher events
  - `supervisor.log` — engine supervisor events (start, reuse, grace period, shutdown)
  - `outpace.log` — masked `outpace` stdout/stderr
  - `outpace-local.log` — masked output of the isolated per-session engine that plays a local `.acelive` file ([ADR 0008](adr/0008-local-acelive-files.md))
  - `mpv.log` — masked `mpv` logs (`AV:/V:/A:` status-line spam filtered from disk; 10 s `[stats]` snapshots in `--debug`)

All log files, `--collect-logs`, `--diagnose`, and `--debug` console output pass every line through `mask_sensitive`, redacting:
- 40-character hex content IDs/infohashes (e.g. `0123...4567`);
- every URL query parameter value on stream links and engine URLs, except content IDs (shortened) and the `index` / `format` flags; key names stay visible (`token=<redacted>`), also when the key is percent-encoded or in a different letter case, and link fragments are redacted too. In free-form text, `url=` / `magnet=` / `dn=` / `tr=` / `ws=` / `xt=` / `token=` / `auth=` / `key=` / `sig=` values are redacted;
- whole `magnet:` links, and `http(s)://` URLs on any host other than the local engine and the pinned download hosts (shown as `https://<redacted>`);
- stream/channel titles (`title`, `icy-title`, `media-title`, `categories`);
- your home folder in paths (shown as `<HOME>`), so the account name stays out of every log file and `--diagnose` / `--collect-logs` output. This also covers `/` and `\\` separator spellings, percent-encoded paths, and on Windows other letter case and the 8.3 short name (`NAME~1`);
- IPv4 and IPv6 addresses (peers and your own external address reported by peers). Each address becomes a stable alias for as long as the process writing the log runs (a later launch appending to the same file starts again at `peer-1`) — `peer-1`, `peer-2`, … (`self-1` for an address reported as `yourip`) — so you can still follow one peer through the log; ports are kept (`peer-1:8621`). `127.0.0.1` / `::1` and `0.0.0.0` / `::` are not masked.

If a live stream hits EOF or drops temporarily while peers are scarce, `mpv` stays open, displays an overlay with the elapsed wait (`Stream interrupted, waiting for data... 45 s, peers: N`), and retries the engine URL for up to 3 minutes before prompting with an on-screen `[ Retry ]` button (or press `R`).

If the engine itself has no new data for the stream (the broadcast stopped at its source, or no reachable peer has newer data), the overlay says `The stream stopped sending data, waiting for it to resume... N s` instead. The window then waits up to 10 minutes without reconnecting, because reconnecting cannot bring data the engine does not have, and playback continues by itself when data comes back. After the 10 minutes, `[ Retry ]` / `R` reconnects as usual. If the same channel is stuck at the same moment in another player too, the broadcast itself has stopped (see `docs/engine-notes.md`, section 6).

If the engine process itself stops (it crashed or was killed), the window does not wait for the 3 minutes: when neither the stream status nor the engine's health check gets any answer for about three polls in a row, the overlay shows `The engine stopped.` within a few seconds. Press `R` or click `[ Retry ]`: Swarmplay is started again with the same stream, which starts a new engine and plays the stream in the same window (with multiple windows enabled it opens a new window). A stream from a local `.acelive` file has an engine of its own that only its window's launcher can restart, so there is no retry for it: the overlay says `The engine for this local file stopped. Open the file again.`; open the file again (drag it into the window).

## 5a. Starting Without a Link, Pasting Links, and the Swarmplay Menu

- Starting Swarmplay without a link (Start menu shortcut, double-clicking `swarmplay.exe`) opens the player window with *"Paste a stream link or ID"*, a short hint (*"Ctrl+V, drag it into this window, or click a stream link in your browser"*) and a **Paste** button. If a Swarmplay window is already open, it is brought to the front instead.
- **Ctrl+V**, the **Paste** button on the waiting screen, the **Paste link or ID** item in the window menu (right click → **Swarmplay**; also works during playback), or **dragging a link or a local `.acelive` file into the window** opens it through exactly the same path as a click in the browser (`swarmplay <link>`: same validation, same single-window behavior). Text that is not a stream link shows an error in the window; the window stays open and the current stream (if any) continues.
- **Esc steps back and never quits.** In fullscreen it only leaves fullscreen. In a window that shows a stream (connecting, playing, reconnecting, or the retry prompt) it stops the stream, asks the launcher to close that stream's engine session, and returns the same window, with its size and position, to the waiting screen. There Esc does nothing, so it cannot close the window by accident; pasting or clicking a link plays in the same window as in one opened without a link. While a menu is open, Esc closes the menu first. **Q**, the window's close button and **Quit** in the menu still quit. Esc is a named key, so it works in any keyboard layout. If the launcher's status relay is not available (curl fallback), the stream still stops and the engine closes the unused session by itself (`mpv.log` notes it).
- **Go to live.** A live stream can fall behind: after the broadcast stalls and recovers, the engine delivers the backlog in a burst and playback sits some seconds behind what has arrived. The **LIVE** label in the bottom controls (next to play/pause; also **L**, or the **Go to live** item under Playback in the menu) jumps forward to just before the newest buffered data, about 4.5 seconds short of it so playback does not run dry at once, and resumes if the player was paused. The button is a red **● LIVE** label (white text) while playback is live (not paused and at most about 10 seconds behind the buffered end) and the same label all grey while it is behind; it is hidden while connecting, reconnecting or waiting for a link. The jump only skips what the engine has already delivered; it cannot get ahead of the broadcast itself.
- The window keeps its size and position when playback starts or another stream is opened; the video is scaled to fit (mpv's `auto-window-resize=no`, set by `swarmplay_status.lua` where the mpv build supports it).
- Volume and mute are remembered between launches in `player-audio.txt` in the data directory (`%LOCALAPPDATA%\swarmplay\Swarmplay\data\` on Windows, `~/.local/share/swarmplay/` on Linux); delete the file to go back to full volume.
- Ctrl+V works in any keyboard layout (for example Russian, where the key arrives as `Ctrl+м`) and with Caps Lock on. Besides stream links, a bare 40-character id and playback URLs of another local engine (`http://127.0.0.1:<port>/ace/getstream?id=...`) are accepted; when text is rejected, the reason is shown in the window and written to `mpv.log`.
- **Menu** (right click, or the menu button) → **Swarmplay**:
  - **Paste link or ID** — opens the link or ID from the clipboard (same as Ctrl+V).
  - **Link handling: on / off** — turns opening `acestream://` links and `.acelive` files in this Swarmplay copy on or off (per user, no administrator rights). "off (another Swarmplay copy)" / "off (another program)" means links currently open elsewhere; choosing the item makes them open here.
  - **Check for updates** — checks GitHub Releases and opens the download page when a newer version exists.
  - **Open logs folder** — opens the folder with the masked logs.
  - **About** — version and project link.
- Window texts, status lines and dialogs follow the display language (English, or Russian): the Windows display language, or on Linux the interface language from `LANGUAGE` (set by KDE Plasma and GNOME) and otherwise `LC_ALL` / `LC_MESSAGES` / `LANG`. Set `SWARMPLAY_UI_LANG=en` or `ru` to override. Russian error dialogs keep the technical details in English, as they appear in the logs.
- The portable build asks once on first start whether to open links in Swarmplay (*"Open acestream:// links and .acelive files in Swarmplay?"* — *"Yes, open them in Swarmplay"* / *"Not now"*). The installer asks with its checkbox on a fresh install only; after that, the menu item is the single place to change it, and upgrades keep the current setting.

## 5b. One Window vs. Several Windows (`multi_window`)

By default Swarmplay behaves like a classic single-window player: clicking another `acestream://` link while a Swarmplay window is open replaces the stream in that window (via mpv's JSON IPC), closes the previous engine session, and brings the window to the front. To open every link in its own window instead, set in `config.toml` (`%APPDATA%\swarmplay\Swarmplay\config\config.toml` on Windows):

```toml
multi_window = true
```

## 6. Common Issues

- **`mpv.exe SHA-256 mismatch` or missing `mpv` (Windows)**: Delete the `mpv\` folder next to `swarmplay.exe` (or inside `%LOCALAPPDATA%\swarmplay\Swarmplay\data\`) and run `swarmplay.exe` to re-download and verify the pinned archive.
- **Missing `mpv` (Linux)**: Install it with your package manager (`sudo dnf install mpv`, `sudo apt install mpv`, ...) or as Flatpak (`flatpak install flathub io.mpv.Mpv`); Swarmplay shows the exact command for your distribution.
- **`acestream://` opens another player**: Turn on **Link handling** in the player menu (right click → **Swarmplay**), or run `swarmplay --register` (`swarmplay.exe --register` on Windows). The first-run question is asked only once.
- **No dialogs on Linux**: Dialogs use `zenity`, or `kdialog` on KDE; install one of them. Without either, the first-run question is asked again on the next start, and `swarmplay --register` does the same job.
- **Launcher shows no icon right after installing on KDE**: Plasma remembers icons it could not find; run `systemctl --user restart plasma-plasmashell` or log in again.
- **Long home directory (Linux)**: Unix socket paths are limited to about 100 bytes. When the data directory would exceed that, Swarmplay puts its player sockets in `$XDG_RUNTIME_DIR/swarmplay` (or `/tmp/swarmplay-<uid>`), created owner-only; `--debug` shows the chosen directory. Flatpak mpv only sees the data directory, so with a very long path use a shorter `XDG_DATA_HOME`.
- **Zero peers or stalled buffering**: Check firewall/VPN rules, verify internet connectivity, and inspect `[engine]` lines in `outpace.log` for peer/tracker errors.

## 7. Configuration (`config.toml`)

Swarmplay works without a configuration file. To change a setting, create `config.toml`:
- Windows: `%APPDATA%\swarmplay\Swarmplay\config\config.toml`
- Linux: `~/.config/swarmplay/config.toml` (`$XDG_CONFIG_HOME/swarmplay/config.toml`)

Every key is optional; unknown keys are ignored. Restart playback (close all Swarmplay windows and wait for the engine to stop) after a change.

| Key | Default | Meaning |
| --- | --- | --- |
| `multi_window` | `false` | `true` opens every link in its own window (section 5b). |
| `preferred_port` | `0` | Port of the local engine API on `127.0.0.1`. `0` picks a random free port at every engine start (recommended: web pages cannot guess it). A fixed number pins the port (for example `6878` for sites that talk to that port directly). |
| `enable_inbound` | `false` | `true` lets peers connect to you (full participant; Windows Firewall will ask once). |
| `peer_listen` | `"0.0.0.0:8621"` | Address and port for incoming peer connections when `enable_inbound = true`. |
| `enable_seeding` | `true` | Upload pieces to peers over connections Swarmplay opened itself. |
| `prebuffer_ms` | engine default (`20000`) | How much the engine buffers before playback starts, in milliseconds. The engine waits at most 5 seconds for it after the first data arrives, so a large value is only reached when peers deliver fast enough. |
| `grace_period_secs` | `15` | How long the engine keeps running after the last window closes, so the next link starts faster. |

Example:

```toml
multi_window = true
grace_period_secs = 30
```

## 8. Uninstalling

Turn link handling off **before** removing Swarmplay, so links do not point at a missing program:

- **Windows installer**: *Settings → Apps → Swarmplay → Uninstall*. The uninstaller turns link handling off itself (only if it points at that installation) and asks whether to delete your settings and logs.
- **Windows portable**: run `swarmplay.exe --unregister` (or turn **Link handling** off in the menu), then delete the folder and, optionally, `%LOCALAPPDATA%\swarmplay` and `%APPDATA%\swarmplay`.
- **Linux `.rpm` / `.deb`**: run `swarmplay --unregister`, then `sudo dnf remove swarmplay` or `sudo apt remove swarmplay`.
- **Linux AppImage / `.tar.gz`**: run `--unregister` with that copy (`./swarmplay-*.AppImage --unregister`), then delete it.
- **Settings and logs (Linux)**: delete `~/.config/swarmplay` and `~/.local/share/swarmplay` if you no longer need them.

If the program is already gone, remove what link handling wrote, so links and `.acelive` files stop pointing at it:

- Linux: `~/.local/share/applications/swarmplay.desktop` and the `swarmplay.desktop` entries for `x-scheme-handler/acestream` and `application/x-acelive` in `~/.config/mimeapps.list`; for an AppImage or `.tar.gz` copy also `~/.local/share/mime/packages/swarmplay-acelive.xml` (then run `update-mime-database ~/.local/share/mime`) and `~/.local/share/icons/hicolor/256x256/apps/swarmplay.png`.
- Windows: the `HKCU\Software\Classes\acestream` key, `HKCU\Software\Classes\Swarmplay.Acelive`, and `HKCU\Software\Classes\.acelive` if its default value is still `Swarmplay.Acelive`.
