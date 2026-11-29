## Summary

<!-- Describe what this PR changes and why. Keep it focused on one logical change. -->

## Target Platform

- [ ] Windows x64
- [ ] Linux x86_64
- [ ] Cross-platform / Docs / CI

## Checklist

- [ ] `cargo fmt --check` passes
- [ ] `cargo clippy --all-targets -- -D warnings` passes
- [ ] `cargo test` passes
- [ ] `cargo deny check` passes (if dependencies changed)
- [ ] `bash scripts/check-hygiene.sh` passes (no real content IDs, infohashes, stream names, or stream-hosting links)
- [ ] `python scripts/check-mcp-configs.py` passes (if agent MCP configs changed)
- [ ] Documentation and tests updated if behavior changed
- [ ] Changes are strictly scoped to public, unencrypted streams and introduce no telemetry
