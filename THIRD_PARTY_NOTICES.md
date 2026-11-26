# Third-Party Notices

Swarmplay itself is licensed under the MIT License (see [LICENSE](LICENSE)).

Every Swarmplay release artifact bundles the following unmodified third-party components, which remain under their own respective licenses:

## 1. Bundled Components

### Outpace Engine (`outpace` / `outpace.exe`)

- **Version**: `v1.3.0`
- **Upstream project**: https://github.com/outpace-stream/outpace-engine
- **License**: GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)
- **License text**: [licenses/AGPL-3.0.txt](licenses/AGPL-3.0.txt)
- **Corresponding source archive**: https://github.com/outpace-stream/outpace-engine/archive/refs/tags/v1.3.0.tar.gz (also attached to each Swarmplay GitHub Release)
- **Windows x64 build note**: The official upstream `v1.3.0` Windows binary dynamically links `VCRUNTIME140.dll`, which is absent on clean Windows 10/11 installations without Microsoft Visual C++ Redistributable. To preserve out-of-the-box portable execution without bundling proprietary Microsoft DLLs, Swarmplay compiles Windows `outpace.exe` from the **exact unmodified** pinned upstream `v1.3.0` source archive (`source_sha256` in `third-party.toml`) using upstream's release command (`cargo build --locked --profile dist -p ace-engine --bin outpace --target x86_64-pc-windows-msvc`) with `RUSTFLAGS="-C target-feature=+crt-static"`. Linux continues bundling the official unmodified upstream `x86_64-unknown-linux-musl` binary.

### uosc

- **Version**: `5.13.0`
- **Upstream project**: https://github.com/tomasklaen/uosc
- **License**: GNU Lesser General Public License v2.1 or later (`LGPL-2.1-or-later`)
- **License text**: [licenses/LGPL-2.1.txt](licenses/LGPL-2.1.txt)
- **Corresponding source archive**: https://github.com/tomasklaen/uosc/archive/refs/tags/5.13.0.tar.gz (also attached to each Swarmplay GitHub Release)

## 2. Written Offer for Corresponding Source Code

To comply with Section 6 of the GNU General Public License / GNU Affero General Public License and Section 4 of the GNU Lesser General Public License, Swarmplay attaches the exact corresponding source archives for all bundled copyleft binaries (`outpace` and `uosc`) to every GitHub Release at:

https://github.com/PavluntiyJ/swarmplay/releases

In addition, for at least three (3) years from the date you received a Swarmplay binary release, you may request a copy of the complete corresponding source code for any bundled copyleft component by opening an issue at https://github.com/PavluntiyJ/swarmplay/issues (at no charge beyond physical media/shipping cost if physical delivery is requested).

## 3. Non-Bundled Player Component (Windows)

On Windows, Swarmplay does **not** bundle `mpv` in its release archives or installer. Instead, the Windows installer or portable launcher downloads the checksum-pinned `shinchiro/mpv-winbuild-cmake` portable archive (`20261108-git-55d3feb45c`, `GPL-3.0-or-later`) directly from the official SourceForge mirror (`https://sourceforge.net/projects/mpv-player-windows/`) after verifying its SHA-256 checksum.

On Linux, Swarmplay uses the system-installed `mpv` or Flatpak `io.mpv.Mpv` package.

## 4. Disclaimer

Ace Stream is a trademark of its respective owner. Swarmplay is an independent project, not affiliated with or endorsed by it, and refers to the acestream:// link scheme only to describe compatibility.

Swarmplay is likewise not affiliated with, sponsored by, or endorsed by the Outpace, mpv, or uosc projects.
