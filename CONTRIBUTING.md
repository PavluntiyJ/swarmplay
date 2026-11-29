# Contributing to Swarmplay

Thank you for helping improve Swarmplay! Please keep changes focused, readable, and aligned with the project's scope.

## Local Setup & Checks

Enable the repository pre-commit hygiene hook once after cloning:

```bash
git config core.hooksPath .githooks
```

Run all local checks before opening a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
bash scripts/check-hygiene.sh
cargo deny check   # if cargo-deny is installed locally
python scripts/check-mcp-configs.py   # Python 3.11+; CI runs it in the hygiene job
```

## Pull Request & Commit Conventions

- **One logical change per PR**.
- **Branch naming**: use prefixes `feat/`, `fix/`, `docs/`, `test/`, or `chore/`.
- **Commit messages**: follow [Conventional Commits](https://www.conventionalcommits.org/) (e.g., `feat(parser): accept magnet links`, `fix(win): mask content ids in logs`).
- **Tests and docs**: every behavioral change must include or update relevant tests and documentation.
- **Platform-specific changes**: clearly state in the PR description if a change is Windows-only or Linux-only.
- **CI must pass** before merging.

## Content, Privacy, and Scope Rules (Mandatory)

1. **Public, unencrypted content only**: Swarmplay does not support DRM/encrypted/premium content or built-in channel catalogs/EPG.
2. **Never commit real content IDs, infohashes, stream/channel names, or stream-hosting URLs** in code, tests, docs, issues, or screenshots. Use the synthetic placeholder `0123456789abcdef0123456789abcdef01234567`. The pre-commit hook and CI reject any 40-hex string other than this placeholder and explicit `.hygiene-allowlist` entries.
3. **No telemetry or analytics**.
4. **No personal details** (names, emails, local paths) in committed files.
5. **No upstream brand names**: do not write the link-scheme vendor's product, brand, or player name anywhere (UI, docs, comments, metadata). Only the `acestream://` / `acestream:?` scheme where it is technically needed, the protocol registry key and the `x-scheme-handler/acestream` MIME type, Outpace routes/variables and third-party repository names, and the single trademark line in `THIRD_PARTY_NOTICES.md` are allowed. `scripts/check-hygiene.sh` (pre-commit hook and CI) fails on violations; see [`AGENTS.md`](AGENTS.md) section 1.
6. **Licensing**: Swarmplay's own code is MIT. Never add dependencies with non-permissive licenses to the Rust crate without maintainer approval.

## AI-Assisted Contributions

AI-assisted contributions are welcome provided that:
- You follow the repository guidelines in [`AGENTS.md`](AGENTS.md).
- A human has read, tested, and verified the diff, and can explain and defend the change during review.
- Unreviewed, purely automated submissions will be closed.
