# Swarmplay Architecture

Swarmplay is a thin, native Rust launcher (`swarmplay` / `swarmplay.exe`) with no embedded browser, webview, or custom video renderer. It connects `acestream://` links and local `.acelive` files from a browser, file manager, drag-and-drop, or command line to two external processes:

1. **Outpace engine (`outpace serve`)**: unmodified upstream engine (the official release binary on Linux; on Windows built from the unmodified pinned source with a static C runtime, see `THIRD_PARTY_NOTICES.md`) handling P2P swarm discovery, piece verification, and local loopback HTTP delivery. Link and URL inputs share a supervised engine instance; local `.acelive` files route through an ephemeral `LocalTransportServer` on `127.0.0.1` paired with an isolated per-session `outpace` instance (`OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`), leaving the shared engine strictly protected against non-global transport URLs.
2. **mpv + uosc + Lua status overlay**: handles the entire video window, playback controls (including the go-to-live button), and live connection/buffering status OSD.

## End-to-End User Journey

```mermaid
flowchart TD
    A["User clicks acestream:// link in browser"] --> B["OS invokes swarmplay <link>"]
    B --> C["Launcher validates input safety (length, chars, scheme; no shell)"]
    C -->|Invalid| C1["Native error dialog and exit"]
    C -->|Valid| D{"mpv available?"}
    D -->|"Windows missing"| D1["Download pinned SourceForge mpv + verify SHA-256 (temp -> atomic move)"]
    D1 -->|Error / Mismatch| D2["Error dialog with Retry button"]
    D -->|"Linux missing"| D3["Detect distro & show exact install command dialog"]
    D -->|Ready| E["Acquire engine.lock; check engine.json + GET /healthz"]
    E -->|Running| F["Reuse existing engine port"]
    E -->|Not running| G["Pick a random free loopback port; spawn hidden supervisor"]
    G --> H["Supervisor spawns outpace serve in Job Object / PR_SET_PDEATHSIG"]
    F --> I["Hold OS session lock; after /healthz, open the stream (or hand it to the open window) and launch mpv with --config-dir"]
    H --> I
    I --> J["Lua script asks the launcher (status relay over mpv IPC) for /status (or compat stat_url) -> shows peers & buffer on OSD"]
    J --> K["Stream plays via uosc UI"]
    K --> L["User closes mpv -> launcher releases session lock"]
    L --> M["Supervisor sees 0 locks -> 15s grace period -> stops outpace cleanly"]
```

The diagram shows the shared-engine path for a link. The other entry points differ as follows:

- **Local `.acelive` file** (file association, drag-and-drop, CLI path or `file://` URI): the launcher validates the file, serves it from a per-session `LocalTransportServer` on `127.0.0.1`, and starts an isolated `outpace` (own port, data directory and `outpace-local.log`, `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`) instead of using the shared engine. It stops that engine when the window closes or switches to another stream ([ADR 0008](adr/0008-local-acelive-files.md)).
- **No link** (Start menu, double click; `OpenWindow`): the launcher opens the waiting window (or focuses the open one); a link pasted or dropped there runs `swarmplay <link>` and follows the path above.
- **Flatpak `io.mpv.Mpv`** (AppImage without a system `mpv`): the launcher that started the window answers the overlay's launcher actions over the window's IPC (`launcher_bridge`), so they run on the host rather than inside the sandbox ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md) §3).

## Minimal Contract Surface

To keep Swarmplay resilient across upstream updates, interactions with Outpace and `mpv` are restricted to a minimal, explicitly tested contract surface:

All engine communication goes through one module, `src/engine/api.rs` (`EngineApi`, implemented by `OutpaceApi`); the link parser produces an engine-neutral `StreamSelector`. `tests/engine_contract.rs` checks the points below against any engine binary (`SWARMPLAY_ENGINE_BIN`). See [ADR 0006](adr/0006-engine-continuity.md) for how the engine source or implementation can be replaced.

### Outpace Contract Points
1. **Startup & environment**: `outpace serve` starts with `OUTPACE_BIND=127.0.0.1:<port>`, `OUTPACE_RTMP_BIND=127.0.0.1:0`, `OUTPACE_DATA_DIR`, `OUTPACE_ENABLE_INBOUND=0`, `OUTPACE_ENABLE_SEEDING=1`, `OUTPACE_ACE_COMPAT=1`, and optional `OUTPACE_PREBUFFER_MS`.
2. **Readiness probe**: `GET /healthz` returns HTTP `200` (`ok`).
3. **Playback URLs**:
   - Native Direct MPEG-TS: `GET /streams/ace/<selector>` (`<40-hex>`, `cid:<40-hex>`, `ih:<40-hex>`).
   - Compat Direct MPEG-TS / JSON lease: `GET /ace/getstream?...` (for `url=`, `magnet=`, and general query-string forms).
4. **Status & error reporting**: `GET /streams/ace/<selector>/status` (and compat `stat_url`) JSON fields (`phase`, `error.code`, `peers`, `buffer_ms`, `bitrate`, `metadata.title`) and HTTP error responses (`404`, `422`, `503`).

### mpv Contract Points
1. **Invocation arguments**: `--config-dir=<swarmplay_mpv_config_dir>` (isolated from user config), `--force-window=immediate`, `--title=Swarmplay`, on Linux `--wayland-app-id=swarmplay` / `--x11-name=swarmplay` (groups the window with `swarmplay.desktop`), and `--script-opts=...` passing the status URL to `swarmplay_status.lua`. Always `--input-ipc-server=<pipe/socket>`: the per-user single-window endpoint (default `multi_window = false`), or a private one per window for the status relay.
2. **JSON IPC (single-window mode)**: a later launcher sends `get_property user-data/swarmplay/stream_url` / `path` / `pid` and `script-message-to swarmplay_status swarmplay-switch <stream> <status> <reopen> <health> <api_mode>`; the Lua script resets its state and runs `loadfile ... replace`. The launcher then `DELETE`s the previous native engine session and focuses the window. **Ready handshake**: mpv opens its IPC server before the script has registered `swarmplay-switch`, and `script-message-to` reports success even when nothing handles the message, so a link sent in that gap would be lost. The script therefore sets `user-data/swarmplay/ready` after registering its handlers, and launchers read the whole `user-data` map (`get_property user-data`) and look the flag up in it, because mpv answers a not-yet-set sub-key with `property not found`, indistinguishable from an mpv without `user-data`. The launcher that starts a window keeps `window.lock` until that property is true (at most 5 s), and a launcher handing off waits for it too (at most 3 s) before sending the switch. An mpv without `user-data` (the map request fails) counts as ready once it answers, and a script that never loads only costs those bounded waits (`single_window::wait_for_ready`).
3. **Status relay (every window)**: the launcher that started the window connects to its IPC endpoint (the single-window one, or a private one in multi-window mode), sets `user-data/swarmplay/status_relay`, and answers `script-message swarmplay-status-request <id> <url>` with `script-message-to swarmplay_status swarmplay-status-reply <id> <http code or 0> <body>` over one keep-alive loopback connection. Only `GET http://127.0.0.1:<port>/...` is allowed. mpv gets `--script-opts-append=swarmplay-status_relay=1`; the script waits up to 2 s for the relay and falls back to `curl` if it never comes or stops answering (`src/player/status_relay.rs`). On **Esc** the script sends `script-message swarmplay-close-session-request <session url>`, and the launcher `DELETE`s that session when it is a native session of the engine in `engine.json`.
4. **Launcher bridge (Flatpak `io.mpv.Mpv` only)**: mpv gets `--script-opts-append=swarmplay-launcher_bridge=1`; the script sends `script-message swarmplay-launcher-request <id> <run|detach> <args>`, and the launcher runs the allowed actions (`--check-link`, opening a link, the menu actions) on the host and answers with `script-message-to swarmplay_status swarmplay-launcher-reply` (`src/player/launcher_bridge.rs`).
5. **Headless / UI verification**: `mpv` parses `mpv.conf` + `input.conf`, loads `uosc` and `scripts/swarmplay_status.lua` without Lua runtime errors, and plays MPEG-TS served by the local engine.
