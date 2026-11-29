# Swarmplay Agent Rules

Follow these repository rules whenever working on `PavluntiyJ/swarmplay`:

## 1. Language & Branding
- All repository files (code, comments, docs, commits, PRs, issues, release notes) must be in **English**.
- **Upstream brand names**: never write the link-scheme vendor's product, brand, or player name (with or without a space, any case, or the short form used as a brand) anywhere — code, comments, UI strings, overlay, dialogs, errors, window title, installer, registry descriptions, docs, ADRs, issue/PR templates, package metadata. Use neutral wording ("stream link", "Swarmplay link", "P2P live stream", "another local P2P engine").
  - Allowed only where technically necessary: the `acestream://` / `acestream:?` link scheme in parsing, protocol registration, tests, and user texts that must name the links (first-run question, installer checkbox, one README line); the `HKCU\Software\Classes\acestream` registry key and its Linux counterpart, the `x-scheme-handler/acestream` MIME type; Outpace routes, variables, and names from third-party code (`/streams/ace/`, `/ace/getstream`, `OUTPACE_ACE_COMPAT`).
  - The trademark disclaimer is a single line in `THIRD_PARTY_NOTICES.md` and nowhere else (not in README). `bash scripts/check-hygiene.sh` enforces this; it strips only the two link forms (`<scheme>://`, `<scheme>:?`), the registry key, the MIME type and the `open-ott-play/outpace-...` fork repository name named in ADR 0006, and allows the disclaimer as that one line of `THIRD_PARTY_NOTICES.md`; no file is exempt as a whole.
- Never use `"Outpace"` in Swarmplay's name, icon, or branding; mention it only factually as the upstream engine.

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
- Check `docs/engine-notes.md` and `docs/adr/` before changing engine or player behavior; consult Context7 (`context7`) and Microsoft Learn (`microsoft-learn`) MCP servers for crate/Windows API details instead of guessing (per-client setup: `docs/agent-mcp.md`).
- Never add non-permissive crates to Swarmplay's Rust code (`cargo deny check` enforces `deny.toml`).
- Every change must pass `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo deny check`, and `bash scripts/check-hygiene.sh` (plus `python scripts/check-mcp-configs.py` when MCP configs change; CI always runs it).
- Never push to `main`, create the public GitHub repository, or publish a GitHub Release without explicit maintainer approval.
