# ADR 0001: Windows Installer Technology (Inno Setup 7.1.1 vs Velopack 1.2.161)

- **Status**: Accepted (maintainer decision after host and Windows Sandbox portable testing; implemented with Inno Setup 7.1.1)
- **Date**: 2026-11-26

## Context

Swarmplay ships two Windows x64 distribution artifacts:
1. A portable `.zip` archive (`swarmplay-<version>-windows-x64-portable.zip`) with no installation step, first-run `mpv` verification/download, and optional `acestream://` registration dialog.
2. A Windows installer (`swarmplay-<version>-windows-x64-setup.exe`) that:
   - Installs **per-user without administrator rights or UAC prompts**.
   - Lets the user opt into registering `acestream://` under `HKCU\Software\Classes\acestream` (taking precedence over any machine-wide handler installed by other software) and removes only Swarmplay-managed keys on uninstall.
   - Upgrades cleanly in place over a previous installation while preserving user configuration under the per-user config directory.
   - Downloads the pinned SourceForge `mpv` portable `.7z` archive with a progress indicator and strict SHA-256 verification (writing to a temporary file first and unpacking only after verification succeeds), offering a clear error and **Retry** action without launching unverified binaries.
   - Removes all installed files, including the downloaded `mpv` runtime and `HKCU` registration, on uninstall.
   - Supports Russian UI localization and automated smoke testing in GitHub Actions CI (`windows-latest`).

Because `OUTPACE_ENABLE_INBOUND=0` is Swarmplay's default (outbound-only reciprocal seeding; see [ADR 0003](0003-port-and-engine-lifecycle.md)), Outpace opens no inbound peer listening port by default and no Windows Firewall rule or UAC elevation is required in MVP.

Earlier drafts referenced Inno Setup 6 (`6.x`), which is now superseded by **Inno Setup 7** (`7.1.1`). At the same time, **Velopack** (`1.2.161`, including the MIT-licensed `velopack` Rust crate) offers a 1-click installer, delta updates, and Linux AppImage packaging. This ADR compares both candidates against Swarmplay's current architecture.

## Candidates Evaluated (Verified Upstream Versions)

- **Inno Setup 7.1.1** (`jrsoftware/issrc` tag `is-7_1_1`, released `2026-10-28`):
  - Native 64-bit Compiler IDE and native 64-bit installers (introduced in 7.0), dark mode support, 64-bit `lzma2` compression, archive/security updates, and `--messages-jsonl` output for `ISCC.exe`.
  - Ships built-in official Russian localization (`Files/Languages/Russian.isl`).
- **Velopack 1.2.161** (`velopack/velopack` release `1.2.161`, released `2026-09-29`; Rust crate `velopack` `1.2.161` on crates.io, MIT license):
  - Single-click per-user installer (`Setup.exe`), binary delta updates (`.nupkg` / `-delta.nupkg`), Rust app lifecycle hooks (`VelopackApp`), and cross-platform `vpk` CLI (.NET tool) supporting Windows and Linux AppImage.

## Side-by-Side Comparison

| Criterion | Inno Setup 7.1.1 | Velopack 1.2.161 (`velopack` crate) |
| :--- | :--- | :--- |
| **Per-user without UAC** | Yes (`PrivilegesRequired=lowest`, installs to `%LOCALAPPDATA%\Programs\Swarmplay`). | Yes (1-click install to `%LOCALAPPDATA%\<AppId>\current\`). |
| **Install UX** | Standard familiar Windows wizard (English + Russian via `Russian.isl`). | Silent 1-click install with splash/progress; no custom wizard pages or checkboxes. |
| **`acestream://` registration** | Checked-by-default `[Tasks]` checkbox at install time (`HKCU\Software\Classes\acestream`, `SwarmplayManaged=1`). | No install-time checkbox. Either auto-registers silently in `on_after_install_fast_callback` or prompts on `on_first_run` inside Swarmplay (same flow as portable mode). |
| **`mpv` download & SHA-256** | Happens **during installation** via `CreateDownloadPage` with progress bar, Retry button, and SHA-256 verification into `{app}\mpv`. First `acestream://` click starts playback immediately. | Cannot run slow interactive downloads in `Setup.exe` (`on_after_install_fast_callback` has a hard 15–30 s timeout). `mpv` must be downloaded **on first launch** via Swarmplay (`ensure_windows_mpv_interactive`) into `paths.data_dir\mpv`, because `current\` is replaced on every update. |
| **Uninstall cleanup (`HKCU` + `mpv`)** | Declarative `[UninstallDelete]` for `{app}\mpv` + `[Code]` that removes `HKCU\Software\Classes\acestream` only when its `shell\open\command` points at this installation's `swarmplay.exe` (a portable copy's registration is left alone). Reliable even if files are partially missing. | Velopack removes `%LOCALAPPDATA%\<AppId>\`, but external state (`HKCU\Software\Classes\acestream` and `paths.data_dir\mpv`) must be cleaned inside `on_before_uninstall_fast_callback` (Windows-only, 30 s hard timeout). |
| **Updates** | Manual/in-place upgrade by running the new `setup.exe` (same `AppId`), paired with Swarmplay's manual "Check for updates" menu item (`src/update_check.rs`; there is no automatic check). | Built-in delta updates (`UpdateManager`, `.nupkg` + `-delta.nupkg` + `releases.<rid>.json`). Must call `set_auto_apply_on_startup(false)` if Swarmplay avoids silent background self-updates. |
| **CI & Linux AppImage** | Windows-only (`choco`/`winget` Inno Setup 7 + `ISCC.exe`, zero `.NET` dependency). Linux stays natively packaged (`.deb`, `.rpm`, AppImage, portable `.tar.gz`) via existing workflows. | Requires **.NET SDK** (`dotnet tool install -g vpk`) in CI on Windows and Linux. Generates Windows `Setup.exe` + Linux `.AppImage`, **but** Velopack's install/uninstall fast hooks do not run on Linux AppImage, and `.deb`/`.rpm`/AUR still need separate packaging. |
| **Rewrite cost vs current code** | **Minimal**: keep `packaging/windows/swarmplay.iss` and `src/main.rs` intact; add `Inno Setup 7` path lookup in `scripts/build-windows-installer.ps1` plus `Russian.isl` and `[CustomMessages]` in `swarmplay.iss`. | **High**: add `velopack` crate + transitive deps (`windows`, `zip`, `sha1`, `regex`, etc.) and re-audit `deny.toml`; refactor `src/main.rs` around `VelopackApp::build()` hooks; relocate installed `mpv` to `data_dir`; delete `swarmplay.iss`; rewrite `build-windows-installer.ps1` and CI/release workflows for `.NET` + `vpk`. |

## Recommendation

Adopt **Inno Setup 7.1.1** for `v0.1`:

1. **Fits Swarmplay's non-bundled `mpv` architecture**: Downloading and SHA-256-verifying `mpv` during installation gives a true "click `acestream://` link and play immediately" experience after install, without needing to store `mpv` outside the install folder or force first-run browser clicks through a 34 MB download dialog.
2. **Explicit user consent & clean uninstall**: A wizard checkbox for `acestream://` registration and declarative uninstall cleanup of both `{app}\mpv` and `HKCU\Software\Classes\acestream` are simpler, safer, and easier to audit than a 30-second uninstall hook.
3. **Minimal binary & dependency footprint**: Keeps Swarmplay free of `.NET` CI tooling and avoids pulling the large `windows` crate dependency tree into the Rust launcher (`Cargo.toml` currently stays tiny and clean under `cargo-deny`).
4. **Zero throwaway work**: `packaging/windows/swarmplay.iss` already works and only needs `Inno Setup 7` detection and Russian localization (`Russian.isl` + custom strings).

Velopack remains a solid future option **only if** Swarmplay later drops first-install `mpv` setup (or bundles `mpv` directly per [ADR 0004](0004-mpv-discovery-and-bundling.md)) and specifically prioritizes automatic silent delta updates over standard Windows setup conventions.

## Deferred Alternative: Optional Windows Firewall Rule (`netsh`)

If a future release exposes an installer option or wizard for full-participant inbound mode (`OUTPACE_ENABLE_INBOUND=1`, TCP port `8621`), Windows Firewall rules require administrator privileges:
- In elevated mode (`IsAdminInstallMode`), add/remove the rule via `netsh advfirewall firewall add/delete rule name="Swarmplay Outpace Engine" dir=in action=allow protocol=TCP localport=8621 program="{app}\outpace.exe"`.
- In per-user mode, offer an opt-in task that invokes a one-time UAC elevation (`ShellExecute` with `runas`) for `netsh`, or skips cleanly on user cancellation.

This firewall logic remains omitted from MVP while inbound listening is off by default.

## Consequences

- Inno Setup 7.1.1 is confirmed. Implementation: `packaging/windows/swarmplay.iss` (64-bit Setup via `SetupArchitecture=x64`, English + Russian with `LanguageDetectionMethod=uilanguage`, pinned mpv download with SHA-256 and Retry, upgrade keeps a matching `mpv` and user settings, `AppMutex` prevents installing over or uninstalling a running player) built by `scripts/build-windows-installer.ps1`, which reads the mpv pins from `third-party.toml`. Install the compiler with `winget install --id JRSoftware.InnoSetup.7 --exact --version 7.1.1`; CI installs the same pinned, SHA-256-verified release asset.
- *Amended 2026-11-29 (ADR 0008):* link handling also covers local `.acelive` files: `HKCU\Software\Classes\.acelive` points at the `Swarmplay.Acelive` ProgID (`HKCU\Software\Classes\Swarmplay.Acelive`). The uninstaller does not edit these keys itself: it runs `swarmplay.exe --unregister` for this installation (`packaging/windows/swarmplay.iss`), which re-checks ownership: the `.acelive` key is removed only while its default value is still `Swarmplay.Acelive`, and the ProgID key and the link-scheme key (`HKCU\Software\Classes\acestream`) only while their `shell\open\command` still launches `swarmplay.exe`.
