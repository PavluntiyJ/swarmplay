# ADR 0002: Live Stream Transport (Direct MPEG-TS vs. HLS) & Startup Prebuffer

- **Status**: Proposed (pending empirical measurement in Phase 2)
- **Date**: 2026-11-26

## Context

Outpace `v1.3.0` exposes live streams over loopback HTTP in two native formats:
1. **Direct MPEG-TS**: `GET http://127.0.0.1:<port>/streams/ace/<selector>` (and Compat `GET /ace/getstream?...&format=`).
2. **Live HLS**: `GET http://127.0.0.1:<port>/streams/ace/<selector>.m3u8` (Outpace's built-in segmenter producing `5s` TS segments and an 8-segment sliding playlist).

Additionally, Outpace's live startup reservoir defaults to `OUTPACE_PREBUFFER_MS=30000` (with a `15000` ms collection deadline from the first media byte), trading a few extra seconds of startup delay for resilience against initial swarm jitter.

## Decision

1. **Default transport**: Default to **Direct MPEG-TS** for `mpv`, and benchmark it against HLS in Phase 2.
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

## Alternatives Considered

- **Live HLS (`.m3u8`)**: Tolerates short HTTP drops cleanly, but adds ~30s of segment buffering on top of prebuffer defaults and lacks `Icy-Name` and `clients` tracking.
- **Lowering `OUTPACE_PREBUFFER_MS` without measuring**: Risks frequent mid-stream stalls on jittery swarms.

## Consequences

- `mpv.conf` tunes demuxer cache and lavf reconnect behavior for continuous HTTP MPEG-TS.
- Phase 2 includes an explicit measurement step before `v0.1.0` ships.
