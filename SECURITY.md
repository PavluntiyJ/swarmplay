# Security Policy

## Scope

Swarmplay acts as an OS protocol handler (`acestream://`) and as the handler for local `.acelive` transport files, launched directly from untrusted web pages, downloaded files, and external applications. A local `.acelive` file is parsed by the launcher, served over a per-session loopback `LocalTransportServer`, and played by an isolated engine process ([ADR 0008](docs/adr/0008-local-acelive-files.md)). Because of this trust boundary:

- **Input parsing, argument injection, URL handling, and process invocation bugs are treated as security vulnerabilities.**
- **Third-party download verification (SHA-256 checks and atomic staging) bugs are treated as security vulnerabilities.**

## Supported Versions

Only the latest tagged release on `main` receives security fixes.

## Reporting a Vulnerability

Please report security issues **privately** using GitHub Private Vulnerability Reporting:

https://github.com/PavluntiyJ/swarmplay/security/advisories/new

Do **not** open a public GitHub issue for suspected security bugs. Please include:
- Swarmplay version and OS
- Reproduction steps or a minimal proof-of-concept input (using synthetic placeholders like `0123456789abcdef0123456789abcdef01234567`, never real stream IDs)
- Expected vs. actual behavior
