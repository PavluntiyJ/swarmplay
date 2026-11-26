# AI Development Tools

Swarmplay configures two project-scoped MCP servers in [`.mcp.json`](../../.mcp.json) for AI-assisted development:

1. **Context7 (`https://mcp.context7.com/mcp`)**
   - Used to look up version-specific documentation for Rust crates pinned in `Cargo.lock`, Inno Setup, Renovate, GitHub Actions, AppImage tooling, `mpv`, and `uosc` instead of relying on stale model memory.
2. **Microsoft Learn (`https://learn.microsoft.com/api/mcp`)**
   - Used for official Windows API and platform documentation: `HKCU\Software\Classes` URL protocol handlers, Windows Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), process creation flags (`CREATE_NO_WINDOW`), Windows Firewall, and code signing.

## GitHub Operations

Use the **`gh` CLI** (authenticated locally) for GitHub issues, pull requests, releases, and workflow runs rather than adding a GitHub MCP server. Do not add other MCP servers to `.mcp.json` without maintainer approval.
