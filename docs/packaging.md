# Packaging & Distribution

Swarmplay produces the following release artifacts per tagged version (`vX.Y.Z`):

| Platform | Artifact | Bundled Components | `mpv` Handling |
| --- | --- | --- | --- |
| Windows x64 | `swarmplay-<ver>-windows-x64-setup.exe` (Inno Setup 7.1.1, per-user, English + Russian) | `swarmplay.exe`, `outpace.exe`, `uosc`, `mpv-config/`, notices & licenses | Downloaded from pinned SourceForge URL during install, SHA-256 verified before extraction; removed on uninstall |
| Windows x64 | `swarmplay-<ver>-windows-x64-portable.zip` | `swarmplay.exe`, `outpace.exe`, `uosc`, `mpv-config/`, notices & licenses | Downloaded on first run into `./mpv/` with progress dialog & SHA-256 verification |
| Linux x86_64 | `swarmplay-<ver>-x86_64.AppImage` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | Uses system `mpv` on `PATH` or Flatpak `io.mpv.Mpv`; prompts with distro install command if missing |
| Linux x86_64 | `swarmplay_<ver>_amd64.deb` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | `Depends: mpv` |
| Linux x86_64 | `swarmplay-<ver>-1.x86_64.rpm` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | `Requires: mpv` |
| Arch Linux | `packaging/aur/swarmplay-bin/PKGBUILD` | Installs release binary / assets | `depends=('mpv')` |

## Licensing & Source Archives

- Swarmplay's own Rust code and Lua/config files are licensed under **MIT** (`LICENSE`).
- Bundled third-party binaries keep their original licenses (`Outpace` `AGPL-3.0-or-later`, `uosc` `LGPL-2.1-or-later`).
- Every artifact includes `THIRD_PARTY_NOTICES.md` and `licenses/` (`AGPL-3.0.txt`, `LGPL-2.1.txt`).
- Every GitHub Release attaches `SHA256SUMS` and the exact upstream source archives for bundled copyleft components (`outpace-v1.3.0-src.tar.gz`, `uosc-5.13.0-src.tar.gz`), alongside permanent source links and a 3-year written offer in `THIRD_PARTY_NOTICES.md`.
- Windows `mpv` (`GPL-3.0-or-later`) is not bundled in Swarmplay archives; see [ADR 0004](adr/0004-mpv-discovery-and-bundling.md).
