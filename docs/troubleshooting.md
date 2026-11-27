# Troubleshooting & Diagnostics

Swarmplay ships built-in diagnostics and debug logging modes that never affect normal launches and automatically mask stream content IDs and infohashes.

## 1. Quick Health Check (`--diagnose`)

Run Swarmplay from a terminal with `--diagnose` to check your environment without starting playback:

```powershell
.\swarmplay.exe --diagnose
```

`--diagnose` prints a report and exits with code `0` on `Summary: OK` or non-zero if issues were detected:
- Swarmplay version, platform, and pinned component versions (`outpace`, `uosc`, `mpv`)
- Resolved `mpv` executable path and SHA-256 verification against `third-party.toml` (Windows)
- Current per-user `acestream://` handler registration (`Swarmplay`, another application, or not registered)
- Live HTTPS/TLS check against the pinned `mpv` download URL (`HEAD` / small byte-range request)
- The engine port setting (a random free loopback port by default; with `preferred_port` set, whether that port is free)
- A trial `outpace` launch on an ephemeral loopback port, `/healthz` response check, and clean shutdown
- Windows PE import-table check verifying neither `swarmplay.exe` nor `outpace.exe` depends on `VCRUNTIME*.dll` or `MSVCP*.dll`

`--diagnose` never prints stream content IDs, infohashes, or stream URLs.

## 2. Terminal Debug Mode (`--debug`)

Launch Swarmplay from a terminal (`cmd.exe` or PowerShell) with `--debug`:

```powershell
.\swarmplay.exe --debug acestream://0123456789abcdef0123456789abcdef01234567
```

When `--debug` is passed on Windows, Swarmplay attaches to the parent terminal (`AttachConsole(ATTACH_PARENT_PROCESS)`) and prints live prefixed logs:
- `[launcher]` — link parsing (with masked IDs), `mpv` / registration first-run steps, port selection, engine launch or reuse, `/healthz` and `/status` responses, resolved `mpv` arguments, and exit codes
- `[engine]` — live stdout/stderr output from `outpace` (masked)
- `[mpv]` — live stdout/stderr output from `mpv` (masked)

## 3. Browser Launch Debug Console (`SWARMPLAY_DEBUG=1`)

When a link is clicked in a web browser (`acestream://...`), Windows starts `swarmplay.exe` as a GUI application without a terminal window.

To inspect a browser-triggered launch:
1. Set `SWARMPLAY_DEBUG=1` (either in the current shell before opening the browser, or in User Environment Variables).
2. Click the `acestream://` link in your browser.
3. Swarmplay automatically opens a dedicated console window (`AllocConsole`) showing `[launcher]`, `[engine]`, and `[mpv]` logs in real time.
4. During playback in `--debug` or `SWARMPLAY_DEBUG=1`, Swarmplay also logs `[stats]` snapshots every 10 seconds (`dropped_vo`, `dropped_dec`, `hwdec`, `avsync`, `cache_dur`, `paused_for_cache`, `rebuffers`) into `mpv.log` without spamming per-frame status lines.
5. After `mpv` closes, the console window stays open and waits for **Enter** so you can read or copy all output before it closes.

## 4. Exporting Masked Logs & Windows Sandbox (`--collect-logs`)

To export all masked logs (`swarmplay.log*`, `supervisor.log*`, `outpace.log*`, `mpv.log*`) together with `diagnose.txt` into a single `.zip` archive:

```powershell
.\swarmplay.exe --collect-logs C:\Users\WDAGUtilityAccount\Desktop\sandbox-out
```

Inside **Windows Sandbox** (launched via `dist\swarmplay-sandbox.wsb`), `Desktop\sandbox-out` is mounted read-write to `dist\sandbox-out\` on the host so the generated `swarmplay-logs-<YYYYMMDD-HHMMSS>.zip` archive is immediately accessible outside the Sandbox.

## 5. Log Files, Stream-Drop Recovery & Secret Masking

Swarmplay writes rotating UTF-8 logs (`1 MiB` max per file, up to 3 rotations: `.log.1`..`.log.3`) in the per-user logs directory:
- Windows: `%LOCALAPPDATA%\swarmplay\Swarmplay\data\logs\`
- Files:
  - `swarmplay.log` — launcher events
  - `supervisor.log` — engine supervisor events (start, reuse, grace period, shutdown)
  - `outpace.log` — masked `outpace` stdout/stderr
  - `mpv.log` — masked `mpv` logs (`AV:/V:/A:` status-line spam filtered from disk; 10 s `[stats]` snapshots in `--debug`)

All log files, `--collect-logs`, `--diagnose`, and `--debug` console output pass every line through `mask_sensitive`, redacting:
- 40-character hex content IDs/infohashes (e.g. `0123...4567`);
- `url=` / `magnet=` / `dn=` / `tr=` / `ws=` / `xt=` parameters (also when the key is percent-encoded);
- whole `magnet:` links, and `http(s)://` URLs on any host other than the local engine and the pinned download hosts (shown as `https://<redacted>`);
- stream/channel titles (`title`, `icy-title`, `media-title`, `categories`);
- your home folder in paths (shown as `<HOME>`) in `--diagnose` and `--collect-logs` output;
- IPv4 and IPv6 addresses (peers and your own external address reported by peers). Each address becomes a stable alias within one log file — `peer-1`, `peer-2`, … (`self-1` for an address reported as `yourip`) — so you can still follow one peer through the log; ports are kept (`peer-1:8621`). `127.0.0.1` / `::1` and `0.0.0.0` / `::` are not masked.

If a live stream hits EOF or drops temporarily while peers are scarce, `mpv` stays open, displays an overlay with the elapsed wait (`Stream interrupted, waiting for data... 45 s, peers: N`), and retries the engine URL for up to 3 minutes before prompting with an on-screen `[ Retry ]` button (or press `R`). Persistent stalls with a frozen live window are upstream Outpace behavior (see `docs/engine-notes.md`, section 6).

## 5a. Starting Without a Link, Pasting Links, and the Swarmplay Menu

- Starting Swarmplay without a link (Start menu shortcut, double-clicking `swarmplay.exe`) opens the player window with the hint *"Click a stream link in your browser, or paste it here (Ctrl+V)"*. If a Swarmplay window is already open, it is brought to the front instead.
- **Ctrl+V** or **dragging a link into the window** opens it through exactly the same path as a click in the browser (`swarmplay <link>`: same validation, same single-window behavior). Text that is not a stream link shows an error in the window; the window stays open and the current stream (if any) continues.
- Ctrl+V works in any keyboard layout (for example Russian, where the key arrives as `Ctrl+м`) and with Caps Lock on. Besides stream links, a bare 40-character id and playback URLs of another local engine (`http://127.0.0.1:<port>/ace/getstream?id=...`) are accepted; when text is rejected, the reason is shown in the window and written to `mpv.log`.
- **Menu** (right click, or the menu button) → **Swarmplay**:
  - **Link handling: on / off** — turns opening `acestream://` links in this Swarmplay copy on or off (per user, no administrator rights). "off (another Swarmplay copy)" / "off (another program)" means links currently open elsewhere; choosing the item makes them open here.
  - **Check for updates** — checks GitHub Releases and opens the download page when a newer version exists.
  - **Open logs folder** — opens the folder with the masked logs.
  - **About** — version and project link.
- Window texts follow the Windows display language (English, or Russian). Set `SWARMPLAY_UI_LANG=en` or `ru` to override.
- The portable build asks once on first start whether to open links in Swarmplay (*"Yes, open links in Swarmplay"* / *"Not now"*). The installer asks with its checkbox on a fresh install only; after that, the menu item is the single place to change it, and upgrades keep the current setting.

## 5b. One Window vs. Several Windows (`multi_window`)

By default Swarmplay behaves like a classic single-window player: clicking another `acestream://` link while a Swarmplay window is open replaces the stream in that window (via mpv's JSON IPC), closes the previous engine session, and brings the window to the front. To open every link in its own window instead, set in `config.toml` (`%APPDATA%\swarmplay\Swarmplay\config\config.toml` on Windows):

```toml
multi_window = true
```

## 6. Common Issues

- **`mpv.exe SHA-256 mismatch` or missing `mpv`**: Delete the `mpv\` folder next to `swarmplay.exe` (or inside `%LOCALAPPDATA%\Swarmplay\Swarmplay\data\`) and run `swarmplay.exe` to re-download and verify the pinned archive.
- **`acestream://` opens another player**: Run `swarmplay.exe --register` (or launch `swarmplay.exe` with no arguments and confirm registration).
- **Zero peers or stalled buffering**: Check firewall/VPN rules, verify internet connectivity, and inspect `[engine]` lines in `outpace.log` for peer/tracker errors.
