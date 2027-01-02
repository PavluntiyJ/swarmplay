# ADR 0002: Live Stream Transport (Direct MPEG-TS vs. HLS) & Startup Prebuffer

- **Status**: Accepted for `v0.1.0` (2026-11-27); the prebuffer measurement below follows after the release
- **Date**: 2026-11-26

## Context

Outpace `v1.3.0` exposes live streams over loopback HTTP in two native formats:
1. **Direct MPEG-TS**: `GET http://127.0.0.1:<port>/streams/ace/<selector>` (and Compat `GET /ace/getstream?...&format=`).
2. **Live HLS**: `GET http://127.0.0.1:<port>/streams/ace/<selector>.m3u8` (Outpace's built-in segmenter producing `5s` TS segments and an 8-segment sliding playlist).

Additionally, Outpace's live startup reservoir defaults to `OUTPACE_PREBUFFER_MS=30000` (with a `15000` ms collection deadline from the first media byte), trading a few extra seconds of startup delay for resilience against initial swarm jitter.

## Decision

1. **Default transport**: Default to **Direct MPEG-TS** for `mpv`.
   - Lower startup latency: avoids waiting for `OUTPACE_HLS_STARTUP_SEGMENTS=6` (~30s of keyframe-aligned segments) *after* the prebuffer releases, and avoids `503` startup timeouts.
   - Full audio compatibility without FFmpeg: `mpv` decodes AC3, MP2/MP3, E-AC3, DTS, and AAC directly from MPEG-TS without enabling `OUTPACE_HLS_AUDIO_NORMALIZE`.
   - Preserves stream titles via `Icy-Name` on native TS routes and tracks `clients` accurately in `/status`.
   - Matches Outpace's own `HLS-Output` recommendation for `mpv` / `vlc`.
2. **Startup prebuffer (`OUTPACE_PREBUFFER_MS`)**: Keep Outpace's upstream default (`30000` ms) and expose `prebuffer_ms` in Swarmplay's configuration file so advanced users can tune it.

## Phase 2 Empirical Benchmark Plan

Before finalizing this ADR to `Accepted`, run measurements on both:
1. Headless `mpv` against the CI fake engine (comparing TS vs. HLS startup and error handling).
2. A real public live stream during manual verification, comparing:
   - `OUTPACE_PREBUFFER_MS=30000` (Outpace default) vs. `OUTPACE_PREBUFFER_MS=10000`:
     - Time to first video frame (cold start)
     - Number of playback stalls / rebuffers over a 10-minute watch session
   - Direct MPEG-TS vs. HLS playback behavior.

Change the default `prebuffer_ms` only if the empirical measurements show a clear net improvement; record all measured numbers directly in this ADR.

## Initial Windows Sandbox Observations (2026-11-26)

During initial Windows Sandbox testing against a public live stream with `OUTPACE_PREBUFFER_MS=30000` (default):
- **Session 1 (cold start, empty peer cache)**: ~49 s from launch command to first video frame.
- **Session 2 (warm peer cache)**: ~7 s from launch command to first video frame.

The ~42 s gap between sessions is dominated by peer discovery (empty vs. warm peer cache), not by the prebuffer itself, so the prebuffer comparison must keep the peer-cache state equal across runs.

Next host-system benchmark step: compare `OUTPACE_PREBUFFER_MS=30000` against `OUTPACE_PREBUFFER_MS=10000` on cold and warm starts, measuring both time-to-first-frame and mid-stream rebuffer count before finalizing this ADR.

### Host Benchmark Procedure

`SWARMPLAY_PREBUFFER_MS` overrides `prebuffer_ms` and is applied only when the engine starts, so every run must start a fresh engine (`SWARMPLAY_GRACE_SECS=0` and waiting until no `outpace` process remains). In `--debug` mode `swarmplay_status.lua` logs `[startup] first playback after N s` once and `[stats] ... rebuffers=N` every 10 s into `mpv.log`.

For each value (`30000`, then `10000`), alternating several times on the same public stream:
1. Start `swarmplay.exe --debug "<link>"` with `SWARMPLAY_PREBUFFER_MS` and `SWARMPLAY_GRACE_SECS=0` set.
2. Watch for 10 minutes, then close `mpv`.
3. Record the `[startup]` value and the last `rebuffers=` value from `mpv.log`.

Record the measured numbers in a table here; change the default only on a clear net improvement.

## Alternatives Considered

- **Live HLS (`.m3u8`)**: Tolerates short HTTP drops cleanly, but adds ~30s of segment buffering on top of prebuffer defaults and lacks `Icy-Name` and `clients` tracking.
- **Lowering `OUTPACE_PREBUFFER_MS` without measuring**: Risks frequent mid-stream stalls on jittery swarms.

## Consequences

- `mpv.conf` tunes demuxer cache and lavf reconnect behavior for continuous HTTP MPEG-TS.
- *Amended 2026-11-27:* `v0.1.0` ships with Direct MPEG-TS and the upstream prebuffer default (`30000` ms), both proven in the Windows Sandbox observations above and in manual live tests. The `30000` vs `10000` ms measurement is moved to after the release; `prebuffer_ms` in `config.toml` lets users tune it meanwhile, and a change of the default needs the measured numbers in this ADR.
- *Amended 2027-01-02:* Outpace `v1.9.0` lowers its own defaults: `OUTPACE_PREBUFFER_MS` from `30000` to `20000`, `OUTPACE_PREBUFFER_TIMEOUT_MS` from `15000` to `5000` and `OUTPACE_HLS_STARTUP_SEGMENTS` from `6` to `3`. Swarmplay keeps following the upstream default (decision 2), so it now starts with the smaller buffer. This was not measured with Swarmplay; upstream's own trials are summarized in `docs/engine-notes.md`, section 11.
