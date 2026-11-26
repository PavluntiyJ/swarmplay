# Swarmplay Agent Rules

Follow these repository rules whenever working on `PavluntiyJ/swarmplay`:

## 1. Language & Branding
- All repository files (code, comments, docs, commits, PRs, issues, release notes) must be in **English**.
- Never use `"Ace"`, `"AceStream"`, or `"Outpace"` in Swarmplay's name, icon, or branding; use them only factually to describe protocol compatibility and the upstream engine.
- Maintain the disclaimer that Swarmplay is independent and not affiliated with Ace Stream or Outpace.

## 2. Content & Privacy Hard Rules
- Never commit real content IDs, infohashes, stream/channel names, or links to stream-hosting sites anywhere in code, tests, docs, issues, or screenshots.
- Always use the synthetic placeholder `0123456789abcdef0123456789abcdef01234567` in examples and tests.
- Run `bash scripts/check-hygiene.sh` before committing; any non-allowlisted 40-hex string fails CI.
- No telemetry or analytics.
- Never commit maintainer personal details (name, email, local machine paths).

## 3. Architecture & Security Boundaries
- Treat every `acestream://` URI or CLI argument as untrusted input from a web page: validate strictly for safety (bounded length, valid scheme, no control chars/NUL/newlines), never invoke through a shell, and construct every argument list and URL programmatically.
- Bind Outpace strictly to `127.0.0.1` (`OUTPACE_BIND`). Never default to `6878` or `0.0.0.0`.
- Default to `OUTPACE_ENABLE_INBOUND=0`, `OUTPACE_ENABLE_SEEDING=1`, `OUTPACE_ACE_COMPAT=1`.
- Never download `"latest"` at runtime. Only download pinned assets verified against exact SHA-256 digests from `third-party.toml`, writing to a temp file and moving atomically only after checksum verification.
- Never leave orphan child processes (Windows Job Object `KILL_ON_JOB_CLOSE`, Linux `PR_SET_PDEATHSIG`).
- Mask content IDs and infohashes in all log output.

## 4. Verification & Dependencies
- Check `docs/engine-notes.md` and `docs/adr/` before changing engine or player behavior; consult Context7 (`context7`) and Microsoft Learn (`microsoft-learn`) MCP servers for crate/Windows API details instead of guessing.
- Never add non-permissive crates to Swarmplay's Rust code (`cargo deny check` enforces `deny.toml`).
- Every change must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo deny check`, and `bash scripts/check-hygiene.sh`.
- Never push to `main`, create the public GitHub repository, or publish a GitHub Release without explicit maintainer approval.
