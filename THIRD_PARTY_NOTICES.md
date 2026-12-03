# Third-Party Notices

Swarmplay itself is licensed under the MIT License (see [LICENSE](LICENSE)).

Every Swarmplay release artifact bundles the following unmodified third-party components, which remain under their own respective licenses:

## 1. Bundled Components

### Outpace Engine (`outpace` / `outpace.exe`)

- **Version**: `v1.5.1`
- **Upstream project**: https://github.com/outpace-stream/outpace-engine
- **License**: GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)
- **License text**: [licenses/AGPL-3.0.txt](licenses/AGPL-3.0.txt)
- **Corresponding source archive**: https://github.com/outpace-stream/outpace-engine/archive/refs/tags/v1.5.1.tar.gz (also attached to each Swarmplay GitHub Release)
- **Windows x64 build note**: Official upstream Windows binaries up to `v1.4.0` dynamically linked `VCRUNTIME140.dll`, which is absent on clean Windows 10/11 installations without Microsoft Visual C++ Redistributable. To preserve out-of-the-box portable execution without bundling proprietary Microsoft DLLs, Swarmplay compiles Windows `outpace.exe` from the **exact unmodified** pinned upstream `v1.5.1` source archive (`source_sha256` in `third-party.toml`) using upstream's release command (`cargo build --locked --profile dist -p ace-engine --bin outpace --target x86_64-pc-windows-msvc`) with `RUSTFLAGS="-C target-feature=+crt-static"`. Linux continues bundling the official unmodified upstream `x86_64-unknown-linux-musl` binary.

### uosc

- **Version**: `5.13.0`
- **Upstream project**: https://github.com/tomasklaen/uosc
- **License**: GNU Lesser General Public License v2.1 (`LGPL-2.1-only`; upstream ships the LGPL 2.1 text without an "or later" grant)
- **License text**: [licenses/LGPL-2.1.txt](licenses/LGPL-2.1.txt)
- **Corresponding source archive**: https://github.com/tomasklaen/uosc/archive/refs/tags/5.13.0.tar.gz (also attached to each Swarmplay GitHub Release)
- **Code by other authors inside uosc** (notices in [licenses/bundled-components.txt](licenses/bundled-components.txt)):
  - `fzy.lua` (fzy-lua): `MIT`
  - thumbnail FFI code from thumbfast in `utils.lua`: `MPL-2.0` ([licenses/MPL-2.0.txt](licenses/MPL-2.0.txt))
  - `fonts/uosc_icons.otf` (Google Material Icons Round): `Apache-2.0` ([licenses/Apache-2.0.txt](licenses/Apache-2.0.txt))
  - `ziggy-linux` / `ziggy-windows.exe` (uosc's helper program, written in Go): also contains the Go standard library, `golang.org/x/sys` (`BSD-3-Clause`), `github.com/atotto/clipboard` (`BSD-3-Clause`) and `github.com/pkg/browser` (`BSD-2-Clause`)

### AppImage type 2 runtime (Linux AppImage only)

- **Version**: `20251108` (prepended unmodified to `swarmplay-<version>-x86_64.AppImage`; not part of the `.rpm` or `.deb`)
- **Upstream project**: https://github.com/AppImage/type2-runtime
- **License**: MIT
- **Statically linked libraries** (per the upstream build scripts at that tag, built in Alpine Linux 3.21): libfuse `3.15.0` (library under the GNU LGPL v2.1; source https://github.com/libfuse/libfuse/releases/download/fuse-3.15.0/fuse-3.15.0.tar.xz, patched with the runtime's `patches/libfuse/mount.c.diff`), squashfuse `0.5.2` (`BSD-2-Clause`), zstd (`BSD-3-Clause`), zlib (`Zlib`), mimalloc (`MIT`) and musl libc (`MIT`). Copyright notices and license texts: [licenses/bundled-components.txt](licenses/bundled-components.txt).
- **Corresponding source**: https://github.com/AppImage/type2-runtime/archive/refs/tags/20251108.tar.gz and https://github.com/libfuse/libfuse/releases/download/fuse-3.15.0/fuse-3.15.0.tar.xz (both pinned with SHA-256 in `third-party.toml` and attached to each Swarmplay GitHub Release that includes the AppImage)

### Rust crates linked into Swarmplay

`swarmplay` / `swarmplay.exe` statically links open-source Rust crates under permissive licenses (`MIT`, `Apache-2.0`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `MPL-2.0`, `CDLA-Permissive-2.0`, and dual-licensed combinations). Every crate with its version, license and source, and all license texts shipped in those crates, are listed in `licenses/rust-crates.txt` inside every release package, generated from `Cargo.lock` by `scripts/generate-rust-notices.py` when the package is built. The source of the one `MPL-2.0` crate (`option-ext`) is available from crates.io and its repository listed there.

## 2. Written Offer for Corresponding Source Code

To comply with Section 6 of the GNU General Public License / GNU Affero General Public License and Sections 4 and 6 of the GNU Lesser General Public License, Swarmplay attaches the exact corresponding source archives for all bundled copyleft components to every GitHub Release: `outpace` and `uosc`, and, for releases that include the AppImage, the AppImage type 2 runtime (`type2-runtime` tag `20251108`) together with the libfuse `3.15.0` source it statically links (`fuse-3.15.0.tar.xz`), at:

https://github.com/PavluntiyJ/swarmplay/releases

In addition, for at least three (3) years from the date you received a Swarmplay binary release, you may request a copy of the complete corresponding source code for any bundled copyleft component by opening an issue at https://github.com/PavluntiyJ/swarmplay/issues (at no charge beyond physical media/shipping cost if physical delivery is requested).

## 3. Non-Bundled Player Component (Windows)

On Windows, Swarmplay does **not** bundle `mpv` in its release archives or installer. Instead, the Windows installer or portable launcher downloads the checksum-pinned `shinchiro/mpv-winbuild-cmake` portable archive (`20261108-git-55d3feb45c`, `GPL-3.0-or-later`) directly from the official SourceForge mirror (`https://sourceforge.net/projects/mpv-player-windows/`) after verifying its SHA-256 checksum.

On Linux, Swarmplay uses the system-installed `mpv` or Flatpak `io.mpv.Mpv` package.

## 4. Disclaimer

Ace Stream is a trademark of its respective owner. Swarmplay is an independent project, not affiliated with or endorsed by it, and refers to the acestream:// link scheme only to describe compatibility.

Swarmplay is likewise not affiliated with, sponsored by, or endorsed by the Outpace, mpv, or uosc projects.
