# Engine Notes (Outpace v1.9.0 & Player Dependencies)

This document records the verified contracts, CLI behavior, environment variables, HTTP endpoints, pinned release assets, and licensing facts for the upstream components Swarmplay integrates with.

Engine details below were verified directly against `outpace-stream/outpace-engine` tag `v1.3.0`; the `v1.4.0`, `v1.5.1`, `v1.6.0`, `v1.7.0` and `v1.9.0` updates were reviewed against their release notes and re-checked with the contract tests (sections 7 to 11). Sources for the `v1.3.0` verification (`README.md`, `docs/native-api.md`, `docs/configuration.md`, `docs/protocol/compat-matrix.md`, `docs/private-peer-mode.md`, `crates/ace-engine/src/cli.rs`, `crates/ace-engine/src/transport_url.rs`, wiki pages `Playing-Streams`, `Configuration`, `Environment-Variables`, `Command-Line`, `HLS-Output`, `Seeding-and-Peers`, and Release `v1.3.0` `SHA256SUMS`).

> [!NOTE]
> Examples in this document use the synthetic placeholder identifier `0123456789abcdef0123456789abcdef01234567`.

## 1. Pinned Upstream Versions & Checksums

### Outpace Engine (`outpace-stream/outpace-engine`, bundled)

- **Version**: `v1.9.0` (published `2027-01-02`; changes since `v1.3.0` that matter to Swarmplay are in sections 7 to 11)
- **License**: `AGPL-3.0-or-later`
- **Source archive**: `https://github.com/outpace-stream/outpace-engine/archive/refs/tags/v1.9.0.tar.gz` (`SHA-256`: `8197df10c08151e93456c62fa9026eac0c7fd30aaa9407af688c223188ad8858`)
- **Shipped binaries**: both platforms ship the **unmodified official** release assets below, downloaded and SHA-256-verified against `third-party.toml` (temporary file, atomic move after verification). The source archive is not built; it is attached to every Swarmplay release as the corresponding source (AGPL).
- **Windows x64 static CRT**: upstream's official Windows binaries up to `1.4.0` imported `VCRUNTIME140.dll`, which is missing on clean Windows 10/11 and Windows Sandbox without the Visual C++ Redistributable. Swarmplay therefore compiled the unmodified source with `+crt-static` until `v1.5.0`, when upstream started linking the CRT statically (verified in Windows Sandbox without the VC++ runtime). `scripts/fetch-third-party.ps1` runs `scripts/check-windows-pe-deps.ps1` on the downloaded `outpace.exe` and fails the build if `VCRUNTIME*`/`MSVCP*` imports return; `tests/windows_pe_deps.rs` and `--diagnose` repeat the check, and the weekly `check-latest-outpace.yml` opens an `upstream-breakage` issue if the latest upstream Windows asset regresses. In that case keep the current pin and report it upstream rather than bundling the Microsoft runtime.

| Platform | Asset | URL | SHA-256 |
| --- | --- | --- | --- |
| Windows x64 (static CRT) | `outpace-1.9.0-x86_64-pc-windows-msvc.zip` | `https://github.com/outpace-stream/outpace-engine/releases/download/v1.9.0/outpace-1.9.0-x86_64-pc-windows-msvc.zip` | `00cd6108065486574981743cdbb1492bea503ae2ced08de94a7dbd7e3a418e61` |
| Linux x86_64 (musl) | `outpace-1.9.0-x86_64-unknown-linux-musl.tar.gz` | `https://github.com/outpace-stream/outpace-engine/releases/download/v1.9.0/outpace-1.9.0-x86_64-unknown-linux-musl.tar.gz` | `954efef439814d2fe4ffc4ad4d7dc189b563e3de97d6781ef0a3e99041b4fae8` |

Future compatibility note: upstream also publishes `aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-pc-windows-msvc`, and `aarch64-unknown-linux-musl` archives for `v1.9.0`.

### mpv Windows Portable Build (`shinchiro/mpv-winbuild-cmake`, NOT bundled)

- **Version**: `20261108-git-55d3feb45c`
- **Asset**: `mpv-x86_64-20261108-git-55d3feb45c.7z` (baseline `x86_64` build for full CPU compatibility)
- **URL (SourceForge)**: `https://downloads.sourceforge.net/project/mpv-player-windows/64bit/mpv-x86_64-20261108-git-55d3feb45c.7z`
- **Size**: `34145102` bytes
- **SHA-256**: `465faafbf90527421ccc304870f02e59f3f47d3361a6f526ef95f40f8f2c2459`
- **`mpv.exe` SHA-256** (`exe_sha256`): `4339290369818126ff221b40c32b59ea768678418ca66e9cfce9ff4c478b3571` (checked by the installer build, the installer and `--diagnose`)
- **Effective binary license**: **GPL-3.0-or-later** (`mpv` defaults to `GPL-2.0-or-later`; FFmpeg is built with `--enable-gpl --enable-version3` linking GPLv2+ libraries and Apache-2.0 OpenSSL 3).
- **Why downloaded instead of bundled**: `shinchiro/mpv-winbuild-cmake` builds ~50 dependencies from rolling git `HEAD` without recording exact revisions for every library, and prunes GitHub Releases after 30 builds. SourceForge retains older archives long-term, and downloading `mpv` during installation (Inno Setup) or first run (portable) with strict SHA-256 verification avoids distributing a GPL binary whose ~50 transitive dependency revisions cannot be archived from upstream metadata.

### uosc (`tomasklaen/uosc`, bundled)

- **Version**: `5.13.0` (requires mpv >= `0.33`)
- **License**: **LGPL-2.1-only** (`LICENSE.LGPL`)
- **Source archive**: `https://github.com/tomasklaen/uosc/archive/refs/tags/5.13.0.tar.gz`

| Asset | URL | SHA-256 |
| --- | --- | --- |
| `uosc.zip` | `https://github.com/tomasklaen/uosc/releases/download/5.13.0/uosc.zip` | `4be9da3289285300fa374496c3f1bfd7bb20ac08e890d25bd5a06b28eebe4882` |
| `uosc.conf` | `https://github.com/tomasklaen/uosc/releases/download/5.13.0/uosc.conf` | `d956aea5d2e90f7690ede41c6a23f855d045f3aa9b05932df27d8045fa3b3396` |

- **Before bumping uosc**: the go-to-live label (`button:live` in `uosc.conf`, `live_label()` in `swarmplay_status.lua`) puts ASS override tags in the managed button's `icon`, which uosc 5.13.0 copies into the ASS event unescaped (`ass_mt:txt` in `lib/ass.lua`). After a bump, check with a screenshot that the label still shows a red dot and "LIVE" rather than raw tags.
- **Note on `ziggy` binaries**: `uosc.zip` bundles Go helper binaries (`scripts/uosc/bin/ziggy-*`, source in `src/ziggy`). Swarmplay strips non-target-OS binaries when packaging.

---

## 2. Outpace CLI Contract

`outpace` is a single executable configured via `OUTPACE_*` environment variables rather than daemon CLI flags.

- `outpace serve` (default when invoked with no subcommand):
  - Swarmplay passes no flags. Since `v1.6.0` the engine accepts `--config`, `--no-config` and `--set`; Swarmplay uses `OUTPACE_CONFIG` instead (section 9).
  - Starts the HTTP API on `OUTPACE_BIND`, RTMP ingest on `OUTPACE_RTMP_BIND`, and peer services if enabled.
  - Validates all environment variables strictly at startup before opening any listener; invalid combinations or malformed values exit non-zero naming the offending variable.
  - Stops cleanly on `SIGTERM` or `Ctrl+C`.
- `outpace healthcheck [--addr IP:PORT] [--timeout SECONDS]`:
  - Probes `GET /healthz` and exits `0` on success or `1` on failure.
- `outpace --version` / `outpace --help`:
  - Prints version string (e.g. `outpace 1.4.0`) or usage help.
- `outpace service` (Windows-only):
  - Not used by Swarmplay; Swarmplay runs `outpace serve` as a supervised child process so nothing stays running in the background after playback ends.

---

## 3. Environment Variables Used by Swarmplay

All Outpace daemon settings are read once at startup:

- **Booleans** strictly accept only `1`, `true`, `0`, or `false`. Empty or invalid values fail startup.
- **Socket addresses** must be numeric (`IP:PORT`), not hostnames.

| Variable | Upstream Default (verified at v1.3.0; v1.4.0 changes in section 7) | Swarmplay Default | Notes |
| --- | --- | --- | --- |
| `OUTPACE_BIND` | `127.0.0.1:6878` | `127.0.0.1:<random free port>` (`preferred_port` in `config.toml` to pin one) | Loopback-only; avoids colliding with other local P2P engines on the common default port `6878`. |
| `OUTPACE_RTMP_BIND` | `127.0.0.1:1935` | `127.0.0.1:0` | Ephemeral loopback port avoids conflicts on `1935`. |
| `OUTPACE_DATA_DIR` | platform data dir + `outpace` | `<swarmplay_data_dir>/outpace` | Stores node identity and warm peer cache cleanly under Swarmplay's directory. The isolated local `.acelive` engine uses its own throwaway `<swarmplay_data_dir>/outpace-local/<launcher pid>` instead ([ADR 0008](adr/0008-local-acelive-files.md)). |
| `OUTPACE_CONFIG` | platform config dir + `outpace/outpace.toml` (new in v1.6.0) | a file under `<swarmplay_data_dir>/outpace` that never exists | Keeps the user's own Outpace config file out of Swarmplay (section 9). |
| `OUTPACE_ENABLE_INBOUND` | `true` | `0` | Outbound-only by default (no listening peer port, no Windows Firewall prompt). Configurable to `1` for full-participant mode. |
| `OUTPACE_ENABLE_SEEDING` | `true` | `1` | Uploads to connected outbound peers (reciprocal seeding). |
| `OUTPACE_PEER_LISTEN` | `0.0.0.0:8621` | `0.0.0.0:8621` (used only when inbound is enabled) | TCP-only listener when `OUTPACE_ENABLE_INBOUND=1` (no UDP listener; DHT/trackers use outbound ephemeral UDP). |
| `OUTPACE_ACE_COMPAT` | `true` | `1` | Enabled on `127.0.0.1` so `acestream:?url=...`, `magnet=`, and query-string forms work seamlessly. |
| `OUTPACE_COMPAT_ACESTREAM_SERVICES` | `false` | unset / `0` | Keeps external stream-name search disabled. |
| `OUTPACE_ENABLE_CAST` | `false` | unset / `0` | Keeps LAN DLNA/UPnP `/cast/*` discovery routes disabled. |
| `OUTPACE_MANAGED_HLS` | `false` | unset / `0` | Keeps direct `302` handoff for HLS-origin descriptors. |
| `OUTPACE_METRICS` | `false` | unset / `0` | Keeps `/metrics` disabled. |
| `OUTPACE_BEP9_CONTENT_ID_FALLBACK` | `false` | unset / `0` | Keeps raw BEP-9 content-id fallback disabled by default. |
| `OUTPACE_CACHE_TYPE` | `memory` | `memory` | Keeps piece cache in RAM. |
| `OUTPACE_SEED_RETENTION_SECS` | `45` | default (`45`) | Bounds live reseed RAM to ~45s of media. |
| `OUTPACE_SEED_STORE_BYTES` | `134217728` (128 MiB) | default (`134217728`) | Per-stream hard safety cap on retained pieces. |
| `OUTPACE_PREBUFFER_MS` | `20000` (`30000` before v1.9.0) | default (`20000`, configurable) | Server-side startup reservoir target before releasing direct TS; exposed in Swarmplay config. |
| `OUTPACE_PREBUFFER_BYTES` | `134217728` (128 MiB) | default | Ceiling on startup reservoir payload. |
| `OUTPACE_PREBUFFER_TIMEOUT_MS` | `5000` (`15000` before v1.9.0) | default | Max wait from first media byte before releasing queued bytes. |
| `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT` | `false` | unset on the shared engine; `1` only on the isolated per-session engine for a local `.acelive` file | Lets the isolated engine fetch the transport file from Swarmplay's loopback `LocalTransportServer` ([ADR 0008](adr/0008-local-acelive-files.md)); the shared engine keeps SSRF protection for untrusted links. |
| `OUTPACE_DESCRIPTOR_FALLBACK_ENTRIES` | `64` (new in v1.4.0) | default (`64`) | Size of the last-known-good descriptor cache (section 7). |

---

## 4. HTTP API Endpoints & Status Contract

Swarmplay talks to Outpace strictly over `http://127.0.0.1:<port>`.

### Native and Compatibility Routes Used

| Method & Path | Response | Operational Notes |
| --- | --- | --- |
| `GET /healthz` | `200 text/plain` (`ok`) | Process readiness probe. Does not prove swarm connectivity. |
| `GET /streams` | `200 application/json` (`{"streams":[...]}`) | Lists active shared sessions (`network`, `id`, `clients`, `metadata`). |
| `GET /streams/ace/<id>` | `200 video/mp2t` | Default live MPEG-TS playback for `<40-hex>`, `cid:<40-hex>`, `ih:<40-hex>`. Emits `Icy-Name` when descriptor supplies a title. |
| `GET /streams/ace/<id>.m3u8` | `200 application/vnd.apple.mpegurl` | Live HLS sliding playlist (available for comparison/fallback). |
| `GET /streams/ace/<id>/status` | `200 application/json` | Observes active stream or recent start attempt (`~60s` after failure). Never starts a stream; returns `404` when inactive or unknown. |
| `DELETE /streams/ace/<id>` | `204` | Force-stops an active session (`404` if inactive). |
| `GET /ace/getstream?<selector>&format=` | `200 video/mp2t` (or JSON error) | Compat direct MPEG-TS playback for `url=`, `magnet=`, and general query-string forms. |
| `GET /ace/getstream?<selector>&format=json` | `200 application/json` | Compat JSON session lease returning `playback_url`, `stat_url`, `command_url`, `is_live`, `is_encrypted`, `metadata` (used when polling compat `stat_url` for `url=` / `magnet=` inputs). |

> [!IMPORTANT]
> Never poll a playback URL (`/streams/ace/<id>` or `/ace/getstream?...&format=`) as a health check — doing so starts or keeps alive a real swarm session. Always poll `/healthz`, `/streams/ace/<id>/status`, or a compat `stat_url`.

### Native `/status` JSON Contract

1. **Startup / Failure shape** (returned while `phase` is `resolving` or `connecting`, and for ~60s after `phase` becomes `failed`):

```json
{
  "network": "ace",
  "id": "cid:0123456789abcdef0123456789abcdef01234567",
  "phase": "failed",
  "error": {
    "code": "no_peers",
    "message": "no peer is sharing this stream"
  },
  "clients": 0,
  "peers": 0
}
```

2. **Active shape** (once buffering/playing):

```json
{
  "network": "ace",
  "id": "cid:0123456789abcdef0123456789abcdef01234567",
  "phase": "playing",
  "error": null,
  "clients": 1,
  "peers": 4,
  "bitrate": 2450000,
  "buffer_ms": 6200,
  "uploaded": 1048576,
  "peers_served": 2,
  "normalization": null,
  "livepos": {
    "pos": 1200,
    "last": 1210,
    "live_first": null,
    "live_last": null,
    "buffer_pieces": 4,
    "buffer_complete": true,
    "is_live": 1,
    "first_ts": null,
    "last_ts": null
  },
  "recovery": {
    "upstream_reconnects": 0,
    "stale_teardowns": 0,
    "skipped_evicted_gaps": 0,
    "signature_rejects": 0,
    "active_upstreams": 4
  },
  "metadata": {
    "title": "Example Stream",
    "bitrate": 2450000,
    "categories": ["other"]
  }
}
```

### Compat `/ace/stat/<id>/<token>` Contract

Used when a stream is opened via the compat API (`acestream:?url=...`, `magnet:`, etc.):

```json
{
  "response": {
    "status": "dl",
    "peers": 4,
    "speed_down": 320,
    "speed_up": 64,
    "downloaded": 1048576,
    "uploaded": 262144,
    "livepos": {
      "pos": 1200,
      "last": 1210,
      "buffer_pieces": 4,
      "is_live": 1
    },
    "metadata": {
      "title": "Example Stream",
      "bitrate": 2450000,
      "categories": ["other"]
    }
  },
  "error": null
}
```

Note that `format=json` on `/ace/getstream` often returns HTTP `200` with `{"response": null, "error": "..."}` on selector/resolution errors — clients must always check **both** HTTP status and the JSON `error` field.

### Native Error Codes (`error.code`)

| Code | HTTP Status (start routes) | Meaning | User-Facing Lua Status Message |
| --- | --- | --- | --- |
| `no_peers` | `404` | No peer is sharing this stream | `No peers found for this stream.` |
| `network` | `404` (or `422` for `ih:`) | Catalog/network unreachable | `Network or catalog error. Check your connection.` |
| `unresolvable` | `422` | Content id or infohash lacks a verified descriptor | `Stream not found or unavailable.` |
| `protected` | `422` | Encrypted or restricted content (unsupported) | `Encrypted or restricted streams are not supported.` |
| `not_found` | `404` | Unknown network or refused start | `Stream not found or unavailable.` |
| `capacity` | `503` + `Retry-After: 1` | Session or resolver limit reached | `Engine is busy. Please retry.` |
| `no_space` | `507` | Disk cache out of space (VOD) | `Not enough free disk space.` |
| `internal` | `404` | Other engine failure | `Engine failed to start the stream.` |

### Important Status Semantics

- **`buffer_ms`**: Measures **server-side** queued media at the reassembler/prebuffer cursor, **not** mpv's client playback buffer. It can legitimately drop near `0` once bytes drain to mpv.
- **`livepos.buffer_complete`**: Distinguishes completed zero readings (`true` with `buffer_pieces: 0`) from an unavailable scan (`false`).
- **Origin HLS (`302` redirect)**: Descriptors pointing directly at an HTTP(S) HLS origin return `302` with `Location: <origin_url>` without opening a swarm session, so `/status` returns `404`. Swarmplay's Lua overlay treats `/status` `404` as non-fatal once mpv starts playback.
- **`phase: "ended"`** (since `v1.5.0`): for 60 s after a session ends, `/status` answers `200` with `phase: "ended"` and a `reason` (`source_ended`, `stopped` or `idle`) instead of `404`. The Lua overlay handles it exactly like a `404` (mid-playback it reopens the session at once).
- **`stalled` / `idle_ms`** (since `v1.5.0`): `stalled: true` means the session has handed no new media to its clients for a while (`idle_ms` since the last output); `phase` stays `playing`. It does not say why (lagging upstreams or a source that stopped). The Lua overlay waits instead of reopening while it is set (section 6).

---

## 5. Input-to-API Route Mapping & Safety Policy

Swarmplay follows an **omnivorous input policy**: the launcher validates untrusted input strictly for **safety** (bounded length, no control characters / NUL bytes / embedded newlines / whitespace injection, permitted scheme, never passed through a shell, all URLs/args constructed programmatically), and delegates protocol-level playability decisions to the pinned Outpace. If Outpace rejects a selector, Swarmplay surfaces a clear error message.

| Input Form | Safety Check in Launcher | Mapped Outpace API Playback URL | Status Endpoint for Lua Overlay |
| --- | --- | --- | --- |
| `acestream://<id>` (optional `?index=0` or query) | Scheme `acestream://`, safe path/query chars, max length, `<id>` exactly 40 hex (the engine plays no other content id; other ids are rejected by the launcher) | Native `GET /streams/ace/<id>` (with no query or only `index=0`), else Compat `GET /ace/getstream?id=<id>&<query>&format=` | Native `GET /streams/ace/<id>/status` (or compat `stat_url`) |
| `<40-hex>` (bare CLI arg or pasted text) | Exact 40 ASCII hex digits (invisible spacing such as a no-break or zero-width space around a pasted value is trimmed) | Native `GET /streams/ace/<id>` | Native `GET /streams/ace/<id>/status` |
| `acestream:?content_id=<id>` | Safe query encoding, no duplicate/forbidden keys | Native `GET /streams/ace/<id>` when `content_id` is the only parameter (optionally with `index=0`; same route as a bare content id, see ADR 0006); with other parameters (for example `index=2`) Compat `GET /ace/getstream?<params>&format=`. A `content_id`, `infohash` or `id` that is not exactly 40 hex is rejected. | Native `GET /streams/ace/<id>/status` |
| `acestream:?infohash=<hash>` | Safe query encoding | Native `GET /streams/ace/ih:<hash>` (when 40-hex) | Native `GET /streams/ace/ih:<hash>/status` |
| `acestream:?magnet=<encoded>` | Safe query encoding | Compat `GET /ace/getstream?magnet=<url-encoded>&format=` (or `format=json` lease -> `playback_url`) | Compat `stat_url` (or `ih:<hex>/status` when decoded) |
| `magnet:?xt=urn:btih:...` | `magnet:` scheme, safe ASCII chars | Compat `GET /ace/getstream?magnet=<url-encoded>&format=` | Compat `stat_url` |
| `acestream:?url=<encoded HTTP(S)>` | Safe query encoding, `http://` or `https://` target on a public host (no loopback, private or link-local address, no credentials) | Compat `GET /ace/getstream?url=<url-encoded>&format=` | Compat `stat_url` (or `GET /streams/ace/turl-.../status` once active) |
| `http://127.0.0.1:<port>/ace/getstream?id=<id>&pid=...` (or `/ace/manifest.m3u8`, `localhost`, `infohash=`) — playback URLs from playlists made for another local P2P engine | Loopback host and exactly these paths; one 40-hex `id`/`content_id` or `infohash`, optional numeric `index`; host, port and all other parameters (`pid`, ...) are dropped, the URL itself is never fetched | Same as the matching `<40-hex>` / `infohash` / `index` form above | Same as that form |
| `http://...` or `https://...` (transport-file URL on CLI) | `http://` or `https://` scheme, safe URL chars, public host (no loopback, private or link-local address, no credentials) | Compat `GET /ace/getstream?url=<url-encoded>&format=` | Compat `stat_url` |
| Local `.acelive` file (CLI path, `file://` URI, file association, or drag-and-drop) | Regular file of 1 byte to 1 MiB that starts as a bencoded dictionary (`d`); path and file name are never logged | Served by a per-session loopback `LocalTransportServer` to an isolated `outpace`, opened there as `url=<loopback transport URL>` (see below and [ADR 0008](adr/0008-local-acelive-files.md)) | Status of that session on the isolated engine |
| Any other `acestream:?<params>` | Safe scheme & bounded printable ASCII | Forwarded safely URL-encoded to Compat `GET /ace/getstream?<params>&format=` | Compat `stat_url` / `/streams` |

### Local Transport Files (`.acelive` / `.torrent`) — `.acelive` Supported in `v0.3.0`

Verified in `outpace-stream/outpace-engine` (`crates/ace-engine/src/cli.rs`, `transport_url.rs`, `docs/private-peer-mode.md`):
- In public mode, `transport_url.rs` accepts `http://` and `https://` URLs (and rejects `file://` and local filesystem paths). Non-global transport URLs (such as `127.0.0.1`) require `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`.
- Starting in Swarmplay `v0.3.0`, local `.acelive` files (via file manager double-click, drag-and-drop, or CLI path) are served over an ephemeral loopback `LocalTransportServer` (`127.0.0.1:<port>/<token>/stream.acelive`) to an **isolated per-session `outpace`** process spawned with `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1` (see [ADR 0008](adr/0008-local-acelive-files.md)). The long-lived shared `outpace` daemon never enables `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1`, preserving strict SSRF protection for untrusted `acestream://` and `http(s)://` inputs.
- `.torrent` files remain unregistered and out of scope.

---

## 6. Doc vs. Binary Discrepancies & Verification Log

1. **`docs/native-api.md` vs `wiki/Playing-Streams.md` (`phase` and `error` fields on `/status`)**:
   - In Outpace `v1.3.0`, the "Stream status" example JSON in `docs/native-api.md` omits `phase` and `error`, whereas `wiki/Playing-Streams.md` explicitly documents `phase` (`resolving`, `connecting`, `buffering`, `playing`, `failed`) and `error` (`{"code": ..., "message": ...}` or `null`) on `/streams/ace/<id>/status`.
   - Swarmplay's status parser and Lua script treat `phase` and `error` as optional fields while using them when present.
2. **Binary verification (Phase 2)**:
   - Contract tests verified `outpace serve` startup, `/healthz`, `/streams/ace/<id>/status`, `/ace/getstream`, and error responses directly against the real binary (`outpace` `v1.3.0`).
3. **Stale window / peer sparsity field observation (Windows Sandbox, `v1.3.0`)**:
   - In initial live Windows Sandbox runs where Outpace connected to only 1–4 of ~56 peers, `outpace.log` logged `corroboration deadline reached; using best known window without freshness proof`, `livepos.last` stalled, media gaps caused `Invalid audio PTS` jumps / H.264 `mmco: unref short failure` inside `mpv`, and `mpv` hit EOF once the initially collected reservoir drained.
   - Symptom pattern: the log line above appears, `livepos.last` (the live head) stops advancing on `/status` while `phase` stays `playing`/`buffering`, and `mpv` drains its cache into `paused-for-cache` or EOF. This looks like Outpace selecting a stale live window when it cannot corroborate freshness with enough peers; it has not been reproduced on a non-sandboxed host yet.
   - Swarmplay mitigations (launcher side only, Outpace is unmodified):
     - `mpv` runs with `keep-open=yes` / `idle=yes`; `swarmplay_status.lua` treats EOF, `end-file` errors, `/status` `404` mid-playback, and more than 20 s in `paused-for-cache` as a drop, shows `Stream interrupted, waiting for data... peers: N`, and reopens the engine playback URL every 4 s (which restarts the engine session if it was closed) for up to 3 minutes before showing a `[ Retry ]` prompt.
     - While `/status` reports `stalled: true` (section 4), none of that reopening happens: the engine session is shared and keeps looking for data itself, so a reopen only drops `mpv`'s connection. The window keeps the connection open, shows `The stream stopped sending data, waiting for it to resume... N s`, and waits up to 10 minutes (`source_stall_timeout_secs`) before the `[ Retry ]` prompt. When `stalled` clears, playback continues on the same connection; only if `mpv` still does not play 20 s later is the stream reopened. `R` on the `[ Retry ]` prompt reopens at once, stalled or not. On 2026-12-03 a live channel froze at the same `head` in a sandboxed `1.5.1` engine and a host `1.4.0` engine with different peers, i.e. at the source: this is the case the wait is for.
     - A dead engine process is told apart from a slow stream: a probe round counts as dead when neither the status request nor `/healthz` gets any HTTP answer; three such rounds in a row (any answer, however late, resets the count) fail the window at once with `The engine stopped.` instead of waiting out the 3 minutes. The shared engine's supervisor does not restart a killed `outpace`, so `[ Retry ]` / `R` runs the launcher again with a link derived from the stream's engine URL (it starts a new engine and switches this window over IPC; multi-window mode opens a new window). The isolated `.acelive` engine (ADR 0008) cannot be restarted from the window, so that failure is final. An engine that is alive but has ended the session answers `phase: "ended"` (section 4) or `404`; both reopen the session instead of failing the window.
     - `mpv.conf` sets `demuxer-lavf-o-add=fflags=+discardcorrupt` and `cache-pause-wait=3` to soften PTS jumps and stutter loops caused by missing pieces (rationale in `assets/mpv-config/mpv.conf`).
   - Before opening an upstream issue, confirm on a host system with `--debug` (correlate `outpace.log` window messages with `/status` `livepos.last` and `[stats]` lines in `mpv.log`).
4. **Host-system confirmation: stalls are upstream Outpace behavior (`v1.3.0`)**:
   - Reproduced on a regular (non-sandboxed) Windows host, both through Swarmplay and with a bare `outpace serve` + `mpv` setup using upstream defaults (no Swarmplay involved). Both behave the same.
   - Sequence in `outpace.log`: after `upstream pool stale — no live progress for 12s`, the engine reconnects again and again to the same peer whose live window is frozen, so the live head never advances and playback stalls.
   - The node reported `externally reachable: no`, so enabling inbound mode (`OUTPACE_ENABLE_INBOUND=1`) would not add inbound peers. Swarmplay keeps the `OUTPACE_ENABLE_INBOUND=0` default.
   - Swarmplay cannot fix peer selection from the launcher; its role is limited to keeping the window open, showing the wait time and peer count, and retrying (item 3 above). Outpace `v1.4.0` targets these stalls upstream (#565, section 7); this note intentionally contains no peer addresses or stream identifiers.

---

## 7. Outpace `v1.4.0` Changes Relevant to Swarmplay

Reviewed from the `v1.4.0` release notes (upstream PR numbers in parentheses); the API contract was re-checked with Swarmplay's contract tests against the real `v1.4.0` binary.

- **Live head needs a second peer (#565)**: once playback has started, one peer can no longer move the live position, and a timed-out piece is retried on another peer. This targets the stale-window stalls in section 6 (items 3 and 4); whether it removes them on sparse public swarms is still to be confirmed with `--debug` logs.
- **Peers sending bad pieces are avoided for 120 s (#564)** and **the startup buffer waits for delivered media (#549)**.
- **Last-known-good descriptors (#563)**: a live id resolved before can start while the catalog is unreachable. On Windows the saved descriptors live in memory only (lost when the engine stops), so this rarely helps Swarmplay's on-demand engine on Windows. New variable `OUTPACE_DESCRIPTOR_FALLBACK_ENTRIES` (default `64`); Swarmplay keeps the default.
- **`client_list` on `/streams` and `/streams/{network}/{id}/status` (#551)**: viewer addresses with their start time. With Swarmplay the only viewer is the local `mpv` (`127.0.0.1`), and the engine binds to loopback only (`OUTPACE_BIND`), so no other address is exposed. The status parser ignores the field.
- **`stat_url` starts a TS session on the first read (#558)** and `preferred_audio_language` on compat routes (#555): not used by Swarmplay.
- The official `v1.4.0` Windows archive still imported `VCRUNTIME140.dll`, so Swarmplay kept its static-CRT source build until `v1.5.0` fixed this upstream (section 1).

## 8. Outpace `v1.5.0`/`v1.5.1` Changes Relevant to Swarmplay

Reviewed from the `v1.5.0` and `v1.5.1` release notes; checked with Swarmplay's contract tests against the real `v1.5.1` binary.

- **`phase: "ended"` on `/status`**: see section 4. Handled by the Lua overlay like a `404` (`tests/mpv_contract.rs`).
- **`stalled` / `idle_ms` on `/status`**: see sections 4 and 6. The overlay waits on `stalled: true` instead of reopening (`tests/mpv_contract.rs`).
- **Host check on the HTTP API**: requests with an unknown public host name in `Host` get `403`. Swarmplay only talks to `127.0.0.1`, which needs no `OUTPACE_ALLOWED_HOSTS`.
- **Live upload to the peers Outpace downloads from**: with `OUTPACE_ENABLE_SEEDING=1` (Swarmplay's default) live playback now actually uploads, which can reach hundreds of kB/s on a busy channel. The setting is unchanged.
- **Non-UTF-8 `OUTPACE_*` values stop startup**: Swarmplay sets only ASCII values.
- **Compat HLS leases end after 60 s without requests (`v1.5.1`)**: Swarmplay maps `/ace/manifest.m3u8` links to native routes (section 5), so this does not apply.
- **Static CRT on Windows**: see section 1.

## 9. Outpace `v1.6.0` Changes Relevant to Swarmplay

Reviewed from the `v1.6.0` release notes and source; checked with Swarmplay's contract tests against the real `v1.6.0` binary.

- **Config file (`outpace.toml`)**: the engine now reads `OUTPACE_CONFIG`, else `%APPDATA%\outpace\outpace.toml` or `~/.config/outpace/outpace.toml`, and an invalid file stops startup. A file the user keeps for a separate Outpace install must not affect Swarmplay, so `build_outpace_command` points `OUTPACE_CONFIG` at a file that does not exist (a missing file sets nothing) and clears `OUTPACE_DEFAULTS_FILE`. The name is unique per launch, so nothing written by `POST /properties/save` is read on a later start. `--no-config` is not used: engines before `v1.6.0` reject the flag, but ignore the variable.
- **Settings over HTTP**: `PATCH /properties` changes settings on the running engine without authentication, and upstream has no switch to turn it off. Swarmplay binds to `127.0.0.1` only, and the engine refuses requests from web pages on other sites while its `Host` check is on (the default), but any local program can change the settings of the running engine.
- **Repeated scenes are skipped** (`OUTPACE_SKIP_REPEATS`, on by default): exact copies that a broadcaster sends again after a stall are left out. Swarmplay keeps the default.
- **Live playback**: slow pieces are no longer requested again from the same peer, a stream that is receiving data no longer drops all its peers, and peers that never deliver are replaced. No Swarmplay change is needed.
- **`OUTPACE_SESSION_BUFFER` above `1048576` stops startup**: Swarmplay does not set it.

## 10. Outpace `v1.7.0` Changes Relevant to Swarmplay

Reviewed from the `v1.7.0` release notes; checked with Swarmplay's contract tests against the real `v1.7.0` binary. Upstream states that no live playback was tested for this release, so the manual live check in `docs/releasing.md` matters more than usual. There are no new settings and no changed defaults.

- **Streams end later after the last viewer leaves**: the 30 s idle grace now starts when the last viewer leaves, so a stream usually ends 30 to 60 s later (before: 0 to 30 s). Swarmplay closes a replaced native session with `DELETE`, so switching links is not affected. Compat sessions have no such route and can keep downloading for up to a minute after a switch. Engine shutdown is not affected: the supervisor counts Swarmplay's own session files, not engine sessions.
- **New `/status` and `/peers` fields** (`cushion`, `delivery_ms`, `unanswered_timeouts`): added only, no field was removed. Swarmplay does not use them.
- **Live playback**: retries ask only for the missing part of a piece, peers that keep failing are dialed less often, and raw MPEG-TS resumes at the next keyframe after a gap. No Swarmplay change is needed.
- **Announced port**: with inbound peers off (Swarmplay's default) the engine no longer tells peers about a closed port. With `OUTPACE_ENABLE_INBOUND=1` and automatic port mapping, the announced port can differ from `OUTPACE_PEER_LISTEN`.

## 11. Outpace `v1.8.0`/`v1.9.0` Changes Relevant to Swarmplay

Reviewed from the `v1.8.0` and `v1.9.0` release notes; checked with Swarmplay's contract tests against the real `v1.9.0` binary. `v1.8.0` was never pinned.

- **Smaller startup buffer (`v1.9.0`)**: `OUTPACE_PREBUFFER_MS` went from `30000` to `20000`, `OUTPACE_PREBUFFER_TIMEOUT_MS` from `15000` to `5000`, and `OUTPACE_HLS_STARTUP_SEGMENTS` from `6` to `3`. Playback starts sooner and about 10 s closer to live, with less media in reserve. Swarmplay follows the upstream default (ADR 0002); `DEFAULT_PREBUFFER_MS` in `src/main.rs` and the overlay's fallback were changed to match, because the overlay computes the buffering percentage from them. Upstream saw no stalls in its trials on four channels, but calculated that from media arrival times, not in a real player.
- **A custom `prebuffer_ms` is cut short sooner**: Swarmplay does not set `OUTPACE_PREBUFFER_TIMEOUT_MS`, so the wait ends 5 s after the first media byte even if a higher `prebuffer_ms` is not reached.
- **Starts without full keyframes (`v1.8.0`)**: H.264 channels that never send an IDR frame start at an ordinary I picture. The first frames can be missing or damaged for a moment.
- **Clock jumps (`v1.8.0`)**: a forward jump of more than 5 s no longer counts as buffered media, so such a stream can take longer to start, up to the startup deadline.
- **Faster recovery (`v1.9.0`)**: when several peers drop together, the engine reconnects first to those that were just delivering. No Swarmplay change is needed.
- **New optional features, all off by default**: a second P2P network (`OUTPACE_ENABLE_TVBUS`) and channel lists (`OUTPACE_ENABLE_LISTS`). Swarmplay sets neither.
- **API additions**: `recovery.skipped_behind_live` on `/status`, and `http_addresses` and `features.search_sources` on `GET /engine`. `http_addresses` is empty on a loopback-only bind. Swarmplay does not use them.
