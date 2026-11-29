# Agent MCP configuration

`AGENTS.md` asks agents to consult Context7 and Microsoft Learn. Both are public, read-only, remote HTTPS MCP servers. Each supported client reads a different project file, so the repository commits one client-native config per client, all describing the same two servers.

| Client | Project file | Server key | URL field |
| --- | --- | --- | --- |
| Claude Code | `.mcp.json` | `mcpServers` | `url` (with `"type": "http"`) |
| Codex | `.codex/config.toml` | `[mcp_servers.<name>]` | `url` |
| Antigravity | `.agents/mcp_config.json` | `mcpServers` | `serverUrl` |
| OpenCode | `opencode.json` | `mcp.servers` (`"type": "remote"`) | `url` |

| Server | URL |
| --- | --- |
| `context7` | `https://mcp.context7.com/mcp` |
| `microsoft-learn` | `https://learn.microsoft.com/api/mcp` |

What they are for:

- **Context7**: version-specific documentation for the Rust crates pinned in `Cargo.lock`, Inno Setup, Renovate, GitHub Actions, AppImage tooling, `mpv`, and `uosc`, instead of stale model memory.
- **Microsoft Learn**: official Windows API and platform documentation (`HKCU\Software\Classes` URL protocol handlers, Job Objects and `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `CREATE_NO_WINDOW`, Windows Firewall, code signing).

For GitHub issues, pull requests, releases, and workflow runs, use the locally authenticated `gh` CLI rather than a GitHub MCP server. Do not add other MCP servers to these files without maintainer approval.

Rules for these files: remote HTTPS endpoints only; no `command`, `args`, `env`, or `headers`; no `npx`; no secrets or absolute paths. A cloned repository must never be able to run local code through its MCP config.

## Trust and approval per client

- **Claude Code**: after cloning, both servers show as pending. Trust the workspace, then approve each server with `/mcp`. A repository cannot approve its own servers.
- **Codex**: `.codex/config.toml` is ignored until the project is trusted. Accept the trust prompt, or add `[projects.'<absolute path>']` with `trust_level = "trusted"` to `~/.codex/config.toml`. Verify with `codex mcp list`.
- **Antigravity**: the App and IDE read the workspace `.agents/mcp_config.json`. Some CLI versions have been reported to ignore the workspace file; as a fallback, put the same `mcpServers` block in `~/.gemini/config/mcp_config.json` (personal, not committed).
- **OpenCode**: the project `opencode.json` loads automatically and servers connect on start. Run `opencode mcp list` or `/mcps` to check. If a remote server shows "needs authentication", sign in from `/mcps`. A project server with the same name replaces a global one of that name, so a personal `context7` entry is overridden inside this project.

## Troubleshooting

- Server missing in Codex: the project is probably untrusted. Check trust first.
- Server "pending" in Claude Code: run `/mcp` and approve it.
- Antigravity CLI shows nothing: use the global fallback above.
- Connection errors: confirm the URL is reachable over HTTPS (corporate proxies may block it) and that the client supports Streamable HTTP.
- OpenCode ignores the file: the V2 schema nests servers under `mcp.servers`; older `mcp.<name>` layouts are deprecated.

## Keeping the files in sync

Change all four files together, then run:

```
python scripts/check-mcp-configs.py
```

It needs Python 3.11 or newer (standard library only). It fails if the server names or URLs differ between files, if any entry has a key other than `type`, `url`, or `serverUrl` (so no commands, environment, or headers in any client's spelling), if `type` is not `http` or `remote`, or if a URL is not `https://`. CI runs it in the hygiene job.
