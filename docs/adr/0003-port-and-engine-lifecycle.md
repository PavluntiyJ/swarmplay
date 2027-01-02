# ADR 0003: Port Strategy, Seeding Defaults, and Engine Lifecycle

- **Status**: Accepted
- **Date**: 2026-11-26

## Context

Swarmplay launches `outpace serve` on demand when a user clicks an `acestream://` link, must coexist cleanly with another locally installed P2P engine already listening on the common default port `127.0.0.1:6878`, must accept all link formats supported by Outpace `v1.3.0`, must allow opening a second stream while one stream is already playing, and must never leave orphaned background processes after all `mpv` windows close.

## Decision

### 1. Bind Addresses, Port Selection, and Engine Mode Defaults

- **HTTP bind (`OUTPACE_BIND`)**: Bind strictly to `127.0.0.1:<port>` (never `0.0.0.0`).
  - Use a **random free loopback port** (`127.0.0.1:0`, OS-assigned) each time the engine starts. Launchers find it in `engine.json`. A fixed port can be pinned with `preferred_port` in `config.toml` (then `preferred..=preferred+20` is probed before falling back to a random port).
  - *Amended 2026-11-27 (pre-release audit, F-02):* the original default was the fixed range `16878..=16898`. A well-known port lets any open web page send cross-origin requests to the unauthenticated engine API (forcing swarm joins that reveal the user's IP to peers, or `url=` fetches) and probe whether Swarmplay is running. Nothing in Swarmplay needs a fixed port, so the default became random.
  - Before spawning a new engine, acquire `<data_dir>/engine.lock` and check `<data_dir>/engine.json` + `GET /healthz` to reuse an existing Swarmplay-owned engine.
  - Document clearly that websites talking directly to `http://127.0.0.1:6878` over browser JavaScript (instead of `acestream://` links) are not supported unless the user deliberately configures that port.
- **RTMP bind (`OUTPACE_RTMP_BIND`)**: Set to `127.0.0.1:0` so Outpace never collides with local software on port `1935`.
- **Compatibility API (`OUTPACE_ACE_COMPAT`)**: Set to `1` (bound strictly to `127.0.0.1:<port>`) so all Outpace `v1.3.0` input formats — including `acestream:?url=...`, `acestream:?magnet=...`, and general query-string links — work out of the box.
- **Seeding mode defaults**:
  - Default to **`OUTPACE_ENABLE_INBOUND=0`** and **`OUTPACE_ENABLE_SEEDING=1`** (outbound-only reciprocal seeding: Swarmplay uploads pieces over outbound peer connections it opens without listening on TCP `8621`, avoiding Windows Firewall prompts and UPnP/port-forwarding requirements).
  - Expose an opt-in setting in Swarmplay's configuration file (documented for advanced users) to enable full-participant mode (`OUTPACE_ENABLE_INBOUND=1`, `OUTPACE_ENABLE_SEEDING=1`, `OUTPACE_PEER_LISTEN=0.0.0.0:8621`).
- **Prebuffer (`OUTPACE_PREBUFFER_MS`)**: Leave at Outpace's upstream default (`20000` since `v1.9.0`, before `30000`) by default and expose it in Swarmplay's configuration file (see [ADR 0002](0002-stream-format-ts-vs-hls.md)).
- **Data directory (`OUTPACE_DATA_DIR`)**: Store Outpace identity/cache data under `<swarmplay_data_dir>/outpace` (resolved via the `directories` crate per-user data directory).

### 2. Multi-Window Engine Reuse & Grace-Period Shutdown

Swarmplay separates the **launcher** (one invocation per clicked link) from a lightweight hidden **engine supervisor** (`swarmplay --supervise-engine`):

1. When `swarmplay <link>` runs:
   - Acquire `<data_dir>/engine.lock`.
   - If `<data_dir>/engine.json` points to a healthy Swarmplay engine (`GET /healthz` returns `200 ok`), reuse that port and release `engine.lock`.
   - Otherwise, select a free loopback port, spawn a detached hidden `swarmplay --supervise-engine --port <port>` process, wait for `engine.json` + `/healthz` readiness, and release `engine.lock`. `mpv` starts after that (or, in single-window mode, the open window receives the new stream over IPC).
2. **Active viewer tracking via OS file locks**:
   - Each launcher creates `<data_dir>/sessions/<pid>.lock` and holds an OS-level exclusive lock on it for the lifetime of its `mpv` child process.
   - If a launcher crashes or is terminated, the OS kernel immediately releases its lock.
3. **Graceful shutdown**:
   - When `mpv` exits, the launcher releases and deletes its `<pid>.lock` file.
   - The supervisor polls active session locks; when zero active locks remain, it starts a **15-second grace timer**. If a new link arrives during the grace period, the timer cancels; otherwise the supervisor stops `outpace` cleanly (`SIGTERM` on Linux / graceful shutdown + Job Object cleanup on Windows), removes `engine.json`, and exits.

### 3. Orphan Prevention

- **Windows**: Assign `outpace.exe` to a Windows **Job Object** configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, and spawn child processes with `CREATE_NO_WINDOW` so no console window flashes.
- **Linux**: Configure `PR_SET_PDEATHSIG(SIGTERM)` via `pre_exec` before exec'ing `outpace` so `outpace` exits immediately if the supervisor dies unexpectedly.
- *Amended 2026-11-29:* the same protection applies to `mpv`: the launcher puts the `mpv` child in a Job Object on Windows and sets `PR_SET_PDEATHSIG(SIGKILL)` on it on Linux (not `SIGTERM`: mpv's graceful quit can take many seconds while a stream is still opening, so the window outlived the dead launcher in CI; `SIGKILL` matches the Job Object on Windows) (Flatpak `mpv` additionally runs with `--die-with-parent`, ADR 0004). "Graceful" shutdown in section 2 means `SIGTERM` (then `SIGKILL` if needed) on Linux; on Windows `stop_gracefully()` calls `kill()` + `wait()` on the child, and the Job Object cleans up anything left (`src/engine/process.rs`).
- *Amended 2026-12-03:* on Windows the supervisor is started with `CreateProcessW` and a `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` that holds only a `NUL` handle for its stdio, plus `CREATE_BREAKAWAY_FROM_JOB` (`src/engine/detached.rs`). The reason is a link pasted into the waiting window: mpv starts that launcher with its own stdout/stderr, and those are the window launcher's mpv log pipes. A plain `Command` passes every inheritable handle, so the supervisor kept those pipes open. The window launcher then never saw EOF, never exited and kept its session lock, and the engine never stopped. That launcher also runs inside the window's kill-on-close Job Object, so the job now allows breakaway (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`) and only the supervisor uses it. Otherwise closing the window would kill the shared engine instead of starting the grace period. As a safety net the launcher waits at most 3 s for mpv's output pipes after mpv exits. Linux needs neither: `Command` opens descriptors with `O_CLOEXEC` and gives the supervisor `/dev/null` stdio.

## Alternatives Considered

- **Defaulting to `OUTPACE_ENABLE_INBOUND=1`**: Triggers Windows Firewall prompts (or requires UAC elevation in the installer) for little benefit to casual desktop viewers behind residential NAT.
- **Disabling `OUTPACE_ACE_COMPAT=0`**: Would reject `acestream:?url=...` links on native `/streams/ace/` routes.
- **First launcher directly owns `outpace`**: Closing Window #1 while Window #2 is active would kill Window #2's engine or risk orphans.

## Consequences

- Default desktop usage requires zero firewall rules, zero UAC prompts, and zero port conflicts while remaining compatible with all Outpace `v1.3.0` link forms.
- Power users can still opt into full-participant inbound seeding (`TCP 8621`) or custom `prebuffer_ms` via configuration.
- Zero background processes linger after the last `mpv` window closes and the 15s grace period elapses.
