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
- Whether the default preferred loopback port (`127.0.0.1:16878`) is free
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
4. After `mpv` closes, the console window stays open and waits for **Enter** so you can read or copy all output before it closes.

## 4. Log Files & Secret Masking

Swarmplay writes rotating UTF-8 logs (`1 MiB` max per file, up to 3 rotations: `.log.1`..`.log.3`) in the per-user logs directory:
- Windows: `%LOCALAPPDATA%\Swarmplay\Swarmplay\data\logs\`
- Files:
  - `swarmplay.log` — launcher and engine supervisor events
  - `outpace.log` — masked `outpace` stdout/stderr
  - `mpv.log` — masked `mpv` stdout/stderr

All three log files pass every line through `mask_sensitive`, redacting 40-character hex content IDs/infohashes (e.g. `0123...4567`) and `url=` / `magnet=` query secrets.

## 5. Common Issues

- **`mpv.exe SHA-256 mismatch` or missing `mpv`**: Delete the `mpv\` folder next to `swarmplay.exe` (or inside `%LOCALAPPDATA%\Swarmplay\Swarmplay\data\`) and run `swarmplay.exe` to re-download and verify the pinned archive.
- **`acestream://` opens another player**: Run `swarmplay.exe --register` (or launch `swarmplay.exe` with no arguments and confirm registration).
- **Zero peers or stalled buffering**: Check firewall/VPN rules, verify internet connectivity, and inspect `[engine]` lines in `outpace.log` for peer/tracker errors.
