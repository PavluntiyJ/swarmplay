# ADR 0008: Local `.acelive` Files via Isolated Engine + Loopback Transport Server

- **Status**: Accepted
- **Date**: 2026-11-29

## Context

Outpace in public mode rejects `file://` URLs and raw filesystem paths for `url=` selectors, and keeps `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT` disabled by default (`0`) to prevent server-side request forgery (SSRF) against loopback or private-network endpoints.

Users still receive local `.acelive` transport files (downloaded in a browser, opened from a file manager, or dragged and dropped onto the Swarmplay window). Enabling `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1` on the shared background `outpace serve` instance would weaken SSRF protection for any subsequent `acestream:?url=...` or `http(s)://...` link handled by that engine.

## Decision

### 1. Isolated per-session engine + ephemeral `LocalTransportServer`

Local `.acelive` playback never uses the shared `outpace` engine:

1. **Strict local file validation (`src/input.rs`)**:
   - Accept local `.acelive` paths (including paths with spaces and non-ASCII UTF-8 characters) and `file://` URLs ending in `.acelive` (case-insensitive). Non-`.acelive` `file://` URLs continue to fail with `UnsupportedScheme("file")`.
   - Verify the target is a regular file (`is_file()`), non-empty, at most `MAX_LOCAL_TRANSPORT_BYTES` (`1 MiB`), and begins with `b'd'` (a bencoded dictionary).
2. **Ephemeral loopback HTTP server (`LocalTransportServer`, `src/engine/local_transport.rs`)**:
   - Reads the validated bytes once into memory and serves them on `127.0.0.1:<ephemeral_port>/<32-hex-token>/stream.acelive`.
   - Accepts only `GET` and `HEAD` for that exact random-token path (`200 OK`, `Content-Type: application/octet-stream`, `Cache-Control: no-store`, `Connection: close`); every other method or path returns `404 Not Found`.
   - Stops its background listener thread on `Drop`.
3. **Isolated per-session `outpace serve`**:
   - Built via `build_isolated_local_transport_outpace_command` with `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`.
   - Bound to its own ephemeral loopback port (`127.0.0.1:0`), never reads or writes `engine.json`, and is never reused by other launchers.
   - The shared engine keeps `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT` unset (`0`).
   - Uses its own `OUTPACE_DATA_DIR`, `<data_dir>/outpace-local/<launcher pid>` (`IsolatedDataDir`, `src/engine/isolated_data.rs`): the shared engine may run at the same time, and two Outpace processes must not announce the same node identity or write the same peer cache. The directory starts empty, is removed after the isolated engine has exited, and directories of launchers that are no longer running are removed on the next start. The isolated engine therefore always starts with a fresh identity and a cold peer cache.
   - Writes its output to its own `outpace-local.log` (collected by `--collect-logs`), so its lines never mix with the shared engine's `outpace.log`.
   - Swarmplay resolves the stream through `OutpaceApi::open_stream` using `Forward("url=<percent-encoded LocalTransportServer URL>")`.

### 2. Privacy

- Local filesystem paths and filenames can reveal the user's account name or stream title.
- `parse_playback_input` sets `raw_masked` to `"<local .acelive file>"` and `display_id` to `"local:acelive"`. Raw `.acelive` paths and filenames are never logged by the launcher.

### 3. Single-window guardian lifecycle and cleanup

- **New window (`NoWindow` or `multi_window = true`)**: the launcher runs `mpv` directly. In single-window mode a guard thread applies the same IPC watch as the hand-off guardian (below) while `mpv` runs; multi-window mode has no IPC endpoint and is unguarded. The launcher stops the isolated engine (`stop_gracefully`) and drops `LocalTransportServer` as soon as `mpv` exits.
- **Single-window handoff (`HandedOff`)**:
  - If an existing shared engine is active (`engine.json`), any previous closable session on that shared engine is closed.
  - Because the existing `mpv` window is owned by another process, the `.acelive` launcher remains alive as a guardian (`guard_isolated_handoff`). It watches the window over JSON IPC (`single_window::watch_stream_prefix`: `observe_property` on the window's stream URL and `path`, with a 2s load grace period) and reacts to property changes as they arrive. Only if that IPC watch cannot connect does it fall back to polling `single_window::current_stream_url` every 1s (after a 2s grace period).
  - As soon as the isolated engine exits, the player window closes (`Ok(None)`), or the window's active stream URL no longer points to `http://127.0.0.1:<isolated_port>/` (user switched streams or pressed `Esc`), the guardian stops the isolated engine gracefully, drops `LocalTransportServer`, and exits.

## Consequences

- The shared `outpace` engine remains protected against SSRF (`OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT` stays unset/`0`).
- Residual risk (accepted): while a local `.acelive` session runs, the isolated engine accepts non-global `url=` targets on its random loopback port. A local web page that finds that port could ask it to fetch a loopback or private-network URL. The exposure is limited to the session's lifetime and an unpredictable ephemeral port.
- Local `.acelive` files work from CLI arguments, file associations, and drag-and-drop into the waiting or playing window without leaving orphan `outpace` processes or leaking local paths into logs.
