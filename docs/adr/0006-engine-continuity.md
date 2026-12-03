# ADR 0006: Engine Continuity

- **Status**: Accepted
- **Date**: 2026-11-27

## Context

Swarmplay plays streams through one external engine: unmodified Outpace (`outpace-stream/outpace-engine`, `AGPL-3.0-or-later`), pinned at `v1.3.0` when this ADR was written (now `v1.5.1`, see `third-party.toml`). Outpace has a single maintainer. Host-system testing also showed upstream stalls with stale live windows (see `docs/engine-notes.md`, section 6), which only upstream can fix. If Outpace stops being developed, Swarmplay must be able to keep working and to move to another engine without rewriting the launcher.

This ADR prepares that move. It does not implement any new engine backend.

## Decision

### 1. One engine boundary in code

All launcher-to-engine communication goes through `src/engine/api.rs`:

| Operation | `EngineApi` method | Used by |
| --- | --- | --- |
| Start the engine bound to `127.0.0.1:<port>` | `launch_command` | supervisor, `--diagnose` |
| Readiness probe | `health_url`, `probe_health` | supervisor, engine reuse, `--diagnose` |
| Map a link to engine paths (pure) | `routes(&StreamSelector)` | `open_stream`, tests |
| Stream URL, status URL, reopen URL, compat lease | `open_stream` | `swarmplay <link>` |
| Close the previous session after a switch | `closable_session_url`, `close_session` | single-window handoff |

- The link parser (`src/input.rs`) produces an engine-neutral `StreamSelector` (`ContentId`, `Infohash`, `Forward(query)`, and since ADR 0008 `LocalTransportFile(path)` for a local `.acelive` file) and knows no engine routes.
- `OutpaceApi` is the only implementation. Port-based helpers (`engine::port::probe_healthz*`) are thin wrappers around it.
- Data formats consumed outside Rust are part of the same contract and are documented in `docs/engine-notes.md`: the `/status` JSON read by `swarmplay_status.lua`, and the engine log lines masked by `mask_sensitive`.

### 2. Engine source is one manifest edit

`third-party.toml` `[outpace]` holds `repository`, `version`, `tag` (default `v{version}`), `source_url` and release asset URLs as `{repository}`/`{tag}`/`{version}` templates, and the SHA-256 values. Every consumer expands the same templates:

- `scripts/fetch-third-party.sh` (Linux release asset, and with `--sources` the source archive attached to releases);
- `scripts/fetch-third-party.ps1` (Windows release asset, checked for `VCRUNTIME*`/`MSVCP*` imports by `scripts/check-windows-pe-deps.ps1`);
- `.github/workflows/check-latest-outpace.yml` (weekly latest-release check reads `repository`);
- `tests/third_party_manifest.rs` (fails if a URL hard-codes the repository or tag, or if the renovate `depName` does not match `repository`).

Switching to another tag or a compatible fork changes only that section (plus the renovate `depName` comment line above `version`).

### 3. Contract tests are engine-agnostic

`tests/engine_contract.rs` checks the engine through `EngineApi`. It runs against any binary:

```text
SWARMPLAY_ENGINE_BIN=/path/to/engine cargo test --test engine_contract
```

- `[core]` checks are what the launcher needs: launch with Swarmplay's environment, health probe, inactive status returns `404` without starting a session, closing an inactive session succeeds, the compat API answers (needed for forwarded link forms), and a clean stop.
- `[observability]` checks cover Outpace-specific extras (session list, `400` for malformed selectors). Skip them with `SWARMPLAY_ENGINE_CONTRACT_CORE_ONLY=1`.

The player-side contract is covered against a fake engine with real mpv: `tests/mpv_contract.rs` (status JSON, reconnect, `404` mid-playback), `tests/single_window.rs`, and `tests/idle_window.rs`.

## Options If Outpace Stops Being Developed

### A. Keep the pinned version (default)

- **When**: upstream is quiet but the pinned version keeps working for public streams.
- **Swarmplay changes**: none. Pins and SHA-256 values in `third-party.toml` stay. The weekly workflow keeps reporting that no newer release exists.
- **Verification**: the existing CI (`engine_contract`, `mpv_contract`, `single_window`, `idle_window`) plus one manual live check per Swarmplay release (`docs/releasing.md`).
- **Risk**: network-side changes (trackers, descriptor formats) can break playback with no upstream fix. Watch for `no_peers` / `unresolvable` errors across many users.

### B. Move to a compatible fork

- **Candidate**: `open-ott-play/outpace-acestream` (maintainer's note: same `outpace` binary and `OUTPACE_*` settings). Re-verify this against the fork's actual sources and release assets before switching, and record the results in `docs/engine-notes.md`.
- **Swarmplay changes**: one `[outpace]` edit in `third-party.toml`: `repository`, `version`/`tag`, `source_sha256`, release asset SHA-256 values, and the renovate `depName`. The fork must publish Windows (`x86_64-pc-windows-msvc`, statically linked CRT) and Linux (`x86_64-unknown-linux-musl`) release assets with the same archive layout. Update `THIRD_PARTY_NOTICES.md` and the source-archive step in `docs/releasing.md` (AGPL source offer for the new upstream). No Rust changes while routes, status JSON, and variables stay identical.
- **Verification**: `tests/third_party_manifest.rs`, `engine_contract` (full, including `[observability]`), `mpv_contract`, the Windows PE check on the fork's `outpace.exe`, then a manual host and Sandbox live check.
- **If the fork diverges** (renamed routes or fields): adapt `OutpaceApi::routes` / `open_stream` and the overlay's status parsing behind the same trait. `engine_contract` `[core]` must still pass.

### C. Build and patch Outpace ourselves from AGPL sources

- **When**: no maintained fork exists and a fix is needed (for example the stale-window stall).
- **Swarmplay changes**: create a Swarmplay-owned fork repository with a minimal, clearly documented patch series on top of the last upstream tag. Point `[outpace]` at it (option B mechanics) and tag releases there, with the fork's own CI publishing the Windows (static CRT) and Linux (musl) release assets that Swarmplay downloads. Swarmplay no longer builds the engine itself: until Outpace 1.5.0 it compiled the unmodified Windows source with `+crt-static`, and that script is in the git history if a local build step is ever needed again. Publish the complete corresponding source of the patched engine with every Swarmplay release that ships its binary (AGPL obligations for distributed binaries). Without such release assets, both platforms need a new verified build step in CI.
- **Verification**: same as B, plus the fork's own test suite, and a regression test for each patch where possible.
- **Cost**: ongoing maintenance of an engine codebase; keep the patch set small and upstreamable.

### D. Optional backend: an already-installed proprietary engine (plan only, not implemented)

- **Idea**: if a user already runs the link-scheme vendor's proprietary engine locally, Swarmplay could use its compat HTTP API (usually on `127.0.0.1:6878`) instead of starting Outpace.
- **Swarmplay changes (future)**: a second `EngineApi` implementation that does not launch anything (`launch_command` unused; detect the running engine via its health/version endpoint), maps `StreamSelector` to that engine's routes, and parses its status format. A configuration switch such as `engine = "outpace" | "external"` with `outpace` as the default. Never bundle or download the proprietary engine. Wording must follow the naming rule in `AGENTS.md`.
- **Verification**: run `engine_contract` `[core]` against the external engine (with a new "attach" mode instead of launch), plus manual checks. Document any differences in `docs/engine-notes.md`.
- **Constraints**: closed-source, version drift, and possible ads or telemetry in that engine make it opt-in only. It is not a default and not part of `v0.1`.

## Consequences

- Swapping the engine source is a reviewed one-section change that CI fully exercises; swapping the engine protocol is localized to `src/engine/api.rs` (and the overlay's status parser).
- The `StreamSelector` refactor removed Outpace route strings from the link parser; both content-id link forms now use the same native route (`/streams/ace/<hex>`), which is the form already verified on host systems.
- New contract checks must be added to `tests/engine_contract.rs` whenever the launcher starts relying on another engine behavior.
