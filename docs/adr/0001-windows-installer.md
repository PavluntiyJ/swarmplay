# ADR 0001: Windows Installer Technology (Inno Setup 6)

- **Status**: Accepted
- **Date**: 2026-11-26

## Context

Swarmplay's primary milestone requires two Windows x64 distribution artifacts:
1. A portable `.zip` archive (no installation, optional first-run `acestream://` registration dialog).
2. A Windows installer that:
   - Installs **per-user without administrator rights or UAC prompts** (`PrivilegesRequired=lowest`).
   - Offers a checked-by-default option to register the `acestream://` protocol handler under `HKCU\Software\Classes\acestream` (taking precedence over any machine-wide official Ace Stream handler) and cleanly removes only what it created on uninstall.
   - Upgrades cleanly in place over a previous Swarmplay installation while preserving user configuration and data under the per-user data directory.
   - Downloads the pinned SourceForge `mpv` portable `.7z` archive during installation with a progress bar and strict SHA-256 verification (writing to a temporary file first and unpacking into `{app}\mpv\` only after verification succeeds), showing a clear error and **Retry** button if the download fails or the checksum does not match.
   - Removes all installed files including the downloaded `mpv` directory on uninstall.
   - Supports silent install and uninstall in GitHub Actions CI (`windows-latest`) for smoke testing.

Because `OUTPACE_ENABLE_INBOUND=0` is Swarmplay's default (outbound-only reciprocal seeding; see [ADR 0003](0003-port-and-engine-lifecycle.md)), Outpace opens no inbound peer listening port by default and no Windows Firewall rule or elevation is required in MVP.

## Decision

Use **Inno Setup 6** for the Windows installer (`swarmplay-<version>-windows-x64-setup.exe`).

Key design choices:
- **Per-user install by default (`PrivilegesRequired=lowest`)**: Installs into `{autopf}\Swarmplay` (`%LOCALAPPDATA%\Programs\Swarmplay`) with zero UAC prompts.
- **In-place upgrades**: Reuse a fixed `AppId` so upgrading installs over the existing application directory without touching user settings/data in `%LOCALAPPDATA%\Swarmplay\` or `%APPDATA%\Swarmplay\`.
- **Protocol registration**: Implemented as a checked-by-default `[Tasks]` entry writing exclusively to `HKCU\Software\Classes\acestream` and removed cleanly on uninstall (never touching `HKLM` or restoring third-party entries).
- **Verified `mpv` download at install time**: Download the exact URL and SHA-256 pinned in `third-party.toml` to `{tmp}`, verify SHA-256 before extraction, display progress, and provide a Retry prompt on network or checksum errors (never proceeding with an unverified binary). In silent CI smoke tests, allow testing against a local mock HTTP URL override or pre-verified local cache while also testing the real download/verification path.
- **Clean uninstall**: `[UninstallDelete]` explicitly removes `{app}\mpv` (the downloaded `mpv` runtime) alongside the installed Swarmplay, `outpace`, and `uosc` files.
- **CI integration**: Explicitly install Inno Setup in the GitHub Actions workflow (`choco install innosetup` or `winget install JRSoftware.InnoSetup`) rather than relying on preinstalled runner tools, and smoke-test `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART` install and uninstall.
- **Code signing**: Ship unsigned for `v0.1.x` (documenting SmartScreen in `README.md`), keeping the script ready for SignPath Foundation signing later (`SignTool` integration).

## Deferred Alternative: Optional Windows Firewall Rule (`netsh`)

If a future release exposes an installer option or wizard for full-participant inbound mode (`OUTPACE_ENABLE_INBOUND=1`, TCP port `8621`), Windows Firewall rules require administrator privileges:
- In elevated mode (`IsAdminInstallMode`), add/remove the rule via `netsh advfirewall firewall add/delete rule name="Swarmplay Outpace Engine" dir=in action=allow protocol=TCP localport=8621 program="{app}\outpace.exe"`.
- In per-user mode, offer an opt-in task that invokes a one-time UAC elevation (`ShellExecute` with `runas`) for `netsh`, or skips cleanly on user cancellation.

This firewall logic is intentionally omitted from MVP while inbound listening is off by default.

## Alternatives Considered

- **WiX Toolset v4/v5 (MSI)**: More complex XML and requires a Burn `.exe` bootstrapper for clean custom download/retry UX during install.
- **NSIS**: Macro-heavy scripting is harder to review and maintain than Inno Setup's built-in download/verification/Pascal script support.

## Consequences

- Windows installation is completely unprivileged (no UAC) and requires an active internet connection to fetch `mpv` (documented clearly in `README.md`).
- Uninstalling Swarmplay cleanly removes `mpv` as well as Swarmplay, `outpace`, `uosc`, and Swarmplay's `HKCU` protocol registration.
