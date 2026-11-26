# Roadmap

Items below track pre-release Windows installer verification before `v0.1.0` and deferred features explicitly **out of scope for v0.1**.

## 0. Pre-Release (Before v0.1.0 Release)

- Finalize the Windows installer decision in [ADR 0001](adr/0001-windows-installer.md) after portable testing in Windows Sandbox.
- Build the Windows installer (`swarmplay-<version>-windows-x64-setup.exe`) and verify install, `mpv` download/SHA-256 check, `acestream://` browser launch, upgrade-in-place, and full uninstall cleanup inside **Windows Sandbox**.
- Add **Russian localization** to the Windows installer (using Inno Setup 7's built-in `Russian.isl` plus localized `[CustomMessages]` for the `acestream://` task and `mpv` download/retry UI, if Inno Setup 7 is selected).

## 1. Local `.acelive` / `.torrent` Transport File Double-Click Support (Deferred)

- **Context**: Outpace `v1.3.0` rejects `file://` URLs and local filesystem paths in public mode (`transport_url.rs` requires `http://` or `https://`; `local:<alias>` only works in static `private-peer-mode` on Unix).
- **Planned approach**:
  - Register `.acelive` file association on Windows and Linux.
  - When opened with a local `.acelive` file path, the launcher validates file size (<= 1 MiB, matching Outpace's limit), starts an ephemeral single-use HTTP handler on `127.0.0.1:<random_port>` serving that file under a random unguessable path token, sets `OUTPACE_ALLOW_NON_GLOBAL_TRANSPORT=1` (or evaluates security implications carefully before enabling), passes `http://127.0.0.1:<port>/<token>/stream.acelive` to Outpace via `url=`, and shuts down the ephemeral HTTP handler as soon as Outpace fetches the descriptor.

## 2. Opt-In Inbound Full-Participant Mode UI & Windows Firewall Rule (Deferred)

- Add an optional installer task / settings toggle for enabling `OUTPACE_ENABLE_INBOUND=1` on TCP `8621`, with explicit UAC-elevated `netsh advfirewall` rule creation and uninstall cleanup as outlined in [ADR 0001](adr/0001-windows-installer.md).

## 3. Offline Windows Installer (Deferred)

- Evaluate switching the Windows `mpv` source from runtime/install-time SourceForge download to a bundled build with complete, reproducible upstream source archives (such as MSYS2 `mingw-w64-ucrt-x86_64-mpv` packages and their matching source tarballs), requiring changes only to the packaging/build step ([ADR 0004](adr/0004-mpv-discovery-and-bundling.md)).

## 4. macOS Support (Deferred)

- Add Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) launcher builds, URL scheme registration (`Info.plist` `CFBundleURLTypes`), and macOS `mpv` discovery (Homebrew / `.app` bundle). Outpace already publishes official macOS binaries.

## 5. Distribution Polish & Code Signing (Deferred)

- Apply for free open-source Windows code signing (e.g., SignPath Foundation) once releases stabilize.
- Publish a `winget` community manifest for Windows after `v0.1.x` stabilizes.
