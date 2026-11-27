#!/usr/bin/env python3
"""Verify that all per-client MCP configs declare the same remote servers.

Checks .mcp.json (Claude Code), .codex/config.toml (Codex),
.agents/mcp_config.json (Antigravity), and opencode.json (OpenCode).
Python 3.11+ (uses tomllib), standard library only.
"""

import json
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# Allowlist, not a denylist: clients name header/secret fields differently
# (e.g. Codex `http_headers`, `env_http_headers`, `bearer_token_env_var`), so any
# key outside this set is rejected.
ALLOWED_KEYS = {"type", "url", "serverUrl"}
ALLOWED_TYPES = {"http", "remote"}

# (relative path, is_toml, extractor returning {name: entry})
CONFIGS = [
    (".mcp.json", False, lambda d: d["mcpServers"]),
    (".codex/config.toml", True, lambda d: d["mcp_servers"]),
    (".agents/mcp_config.json", False, lambda d: d["mcpServers"]),
    ("opencode.json", False, lambda d: d["mcp"]["servers"]),
]


def load(rel, is_toml, extract, errors):
    path = ROOT / rel
    try:
        text = path.read_text(encoding="utf-8")
        data = tomllib.loads(text) if is_toml else json.loads(text)
        raw = extract(data)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        errors.append(f"{rel}: cannot read MCP servers ({type(exc).__name__}: {exc})")
        return None
    result = {}
    for name, entry in raw.items():
        if not isinstance(entry, dict):
            errors.append(f"{rel}: server '{name}' is not an object/table")
            continue
        for key in sorted(set(entry) - ALLOWED_KEYS):
            errors.append(
                f"{rel}: server '{name}' uses disallowed key '{key}' "
                f"(only {sorted(ALLOWED_KEYS)} are allowed: remote URL entries, no commands or secrets)"
            )
        if "type" in entry and entry["type"] not in ALLOWED_TYPES:
            errors.append(f"{rel}: server '{name}' has disallowed type {entry['type']!r}")
        url = entry.get("url") or entry.get("serverUrl")
        if not isinstance(url, str) or not url.startswith("https://"):
            errors.append(f"{rel}: server '{name}' needs an https:// url, got {url!r}")
        result[name] = url
    return result


def main():
    errors = []
    loaded = {}
    for rel, is_toml, extract in CONFIGS:
        servers = load(rel, is_toml, extract, errors)
        if servers is not None:
            loaded[rel] = servers

    ref_rel = CONFIGS[0][0]
    reference = loaded.get(ref_rel)
    if reference is not None:
        for rel, servers in loaded.items():
            if rel == ref_rel:
                continue
            for name in sorted(set(reference) - set(servers)):
                errors.append(f"{rel}: missing server '{name}' (present in {ref_rel})")
            for name in sorted(set(servers) - set(reference)):
                errors.append(f"{rel}: extra server '{name}' (absent from {ref_rel})")
            for name in sorted(set(reference) & set(servers)):
                if reference[name] != servers[name]:
                    errors.append(
                        f"{rel}: server '{name}' url {servers[name]!r} differs from "
                        f"{ref_rel} ({reference[name]!r})"
                    )

    if errors:
        print("MCP config check FAILED:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    print(f"MCP configs OK: {len(reference)} servers identical across {len(loaded)} files.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
