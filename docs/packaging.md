# Packaging & Distribution

Swarmplay produces the following release artifacts per tagged version (`vX.Y.Z`):

| Platform | Artifact | Bundled Components | `mpv` Handling |
| --- | --- | --- | --- |
| Windows x64 | `swarmplay-<ver>-windows-x64-setup.exe` (Inno Setup 7.1.1, per-user, English + Russian) | `swarmplay.exe`, `outpace.exe`, `uosc`, `mpv-config/`, notices & licenses | Downloaded from pinned SourceForge URL during install, SHA-256 verified before extraction; removed on uninstall |
| Windows x64 | `swarmplay-<ver>-windows-x64-portable.zip` | `swarmplay.exe`, `outpace.exe`, `uosc`, `mpv-config/`, notices & licenses | Downloaded on first run into `./mpv/` with progress dialog & SHA-256 verification |
| Linux x86_64 | `swarmplay-<ver>-x86_64.AppImage` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | Uses system `mpv` on `PATH` or Flatpak `io.mpv.Mpv`; prompts with distro install command if missing |
| Linux x86_64 | `swarmplay_<ver>_amd64.deb` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | `Depends: mpv, curl` |
| Linux x86_64 | `swarmplay-<ver>-1.x86_64.rpm` | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `.desktop`, notices & licenses | `Requires: mpv, hicolor-icon-theme, curl` |
| Linux x86_64 | `swarmplay-<ver>-linux-x86_64.tar.gz` (portable) | `swarmplay`, `outpace`, `uosc`, `mpv-config/`, `swarmplay.png`, notices & licenses | Uses system `mpv` on `PATH` or Flatpak `io.mpv.Mpv`; shows the distro install command if missing |

There is no AUR package: the AppImage and the portable `.tar.gz` cover Arch-based distributions. macOS is deferred ([roadmap](roadmap.md)).

## Linux Packages

`scripts/build-linux-packages.sh` builds all four Linux artifacts into `dist/` from one staged
tree, so they contain the same files:

```bash
bash scripts/build-linux-packages.sh all            # cargo build --release --locked + pinned fetch
bash scripts/build-linux-packages.sh rpm            # or: stage | rpm | deb | appimage | tarball
bash scripts/build-linux-packages.sh --binary target/release/swarmplay --vendor build/linux/vendor deb
```

| Path | Contents |
| --- | --- |
| `/usr/lib/swarmplay/swarmplay` | Launcher |
| `/usr/lib/swarmplay/outpace` | Official `x86_64-unknown-linux-musl` engine (static) |
| `/usr/lib/swarmplay/mpv-config/` | Swarmplay's mpv config + uosc (only the `ziggy-linux` helper) |
| `/usr/bin/swarmplay` | Symlink to `../lib/swarmplay/swarmplay`; `current_exe()` resolves it, so `outpace` and `mpv-config` are found next to the real file |
| `/usr/share/applications/swarmplay.desktop` | Menu entry (`packaging/linux/swarmplay.desktop`, `Icon=swarmplay`, no `MimeType`) |
| `/usr/share/icons/hicolor/<N>x<N>/apps/swarmplay.png` | Icons |
| `/usr/share/mime/packages/swarmplay-acelive.xml` | Shared-mime-info definition of `application/x-acelive` ([ADR 0008](adr/0008-local-acelive-files.md)) |
| `/usr/share/doc/swarmplay/` | `README.md` (plus `copyright` in the `.deb`) |
| `/usr/share/licenses/swarmplay/` | `LICENSE`, `THIRD_PARTY_NOTICES.md`, `AGPL-3.0.txt`, `LGPL-2.1.txt`, `Apache-2.0.txt`, `MPL-2.0.txt`, `bundled-components.txt`, and `rust-crates.txt` (generated from `Cargo.lock` at build time) |

- **`.rpm`** (`packaging/linux/rpm/swarmplay.spec`): binary package from the staged tree, `Requires: mpv, hicolor-icon-theme, curl`, `Recommends: (zenity or kdialog), xdg-utils, (wl-clipboard or xclip or xsel)` (native dialogs). Notices are `%license` files, so they install even with `tsflags=nodocs`. Build host needs `rpmbuild`.
- **`.deb`** (`packaging/linux/deb/control.in`): `Depends: libc6 (>= <newest GLIBC symbol of the binaries>), libgcc-s1, mpv, curl`, `Recommends: zenity | kdialog, xdg-utils, wl-clipboard | xclip | xsel`; built with `dpkg-deb --root-owner-group`. On Fedora, build it in a Debian/Ubuntu container.
- **AppImage**: the same tree as `AppDir/usr`, `AppRun` → `usr/lib/swarmplay/swarmplay`. Built with `appimagetool` `1.9.1` and the type 2 runtime `20251108`, both pinned with SHA-256 in `third-party.toml` and fetched by `scripts/fetch-third-party.sh --appimage-tools`. The script always passes `--runtime-file`, because without it `appimagetool` downloads the runtime from a rolling tag. Link registration writes `$APPIMAGE` (the real file), not the temporary mount path.
- **Portable `.tar.gz`**: one folder `swarmplay-<ver>-linux-x86_64/` with the launcher, `outpace`, `mpv-config/` and `swarmplay.png` side by side, like the Windows portable `.zip`. Link registration points `Exec` and `TryExec` at that folder (the desktop file uses `Icon=swarmplay`; the icon itself is written to `~/.local/share/icons/hicolor/256x256/apps/swarmplay.png` when no package provides it), so after moving it, turn link handling on again.
- **Supported distributions**: current releases only (for example Fedora 40+, Ubuntu 24.04+, Debian 13+). The launcher links only `libc` and `libgcc_s` and needs the build host's glibc (`GLIBC_2.39` when built on Ubuntu 24.04 or Fedora 45); older releases are not supported.
- **Link handling** is not part of package installation: the packaged desktop file has no `MimeType=`. The first-run question (or `swarmplay --register`, or the player menu) writes the per-user handler; see [ADR 0007](adr/0007-linux-link-registration.md).

`scripts/smoke-linux-package.sh <package>` installs a package as root in a throwaway container, checks the layout and `--diagnose`, plays the synthetic ID headless under Xvfb against the real engine, asserts a loopback-only bind and that no `mpv`, `outpace` or supervisor survives `kill -9` of the launcher, then uninstalls. CI runs it on `fedora:45` (rpm) and `ubuntu:24.04` (deb):

```bash
podman run --rm --security-opt label=disable -v "$PWD":/src:ro fedora:latest \
  bash /src/scripts/smoke-linux-package.sh /src/dist/swarmplay-<version>-1.x86_64.rpm
```

## Application Icon

The icon source is `assets/icon/swarmplay-source.png` (square, transparent background). Every
derived file is generated by one command and committed:

```bash
python scripts/generate-icons.py                 # regenerate from the committed source
python scripts/generate-icons.py new-icon.png    # replace the icon (copies it in as the source)
python scripts/generate-icons.py --preview build/icon-preview.png   # 16/32/48 side by side
```

The script needs Python 3.9+ and Pillow (`python -m pip install pillow`). It crops the drawing to
its visible pixels, centers it so it fills ~90% of the canvas, and downsizes with Lanczos on
premultiplied alpha. `assets/icon/swarmplay-source-small.png` is an optional simplified drawing
(the main drawing without its thinnest dot column) used only for 16 px, where those dots turn
into noise; replacing the main source without `--small` removes it.

| Output | Sizes | Used by |
| --- | --- | --- |
| `assets/icon/png/swarmplay-<N>.png` | 16, 24, 32, 48, 64, 128, 256, 512, 1024 | Docs, store listings, future packages |
| `assets/icon/swarmplay.ico` | 16, 24, 32, 48, 64, 128, 256 (BMP entries, PNG at 256) | `swarmplay.exe` resource (`build.rs`), Inno Setup `SetupIconFile` (setup and uninstaller) |
| `packaging/linux/icons/hicolor/<N>x<N>/apps/swarmplay.png` | 16 … 512 | AppImage / `.deb` / `.rpm` (`Icon=swarmplay` in the `.desktop` file) |

On Windows the icon embedded in `swarmplay.exe` (resource ID 1, index 0) is also used by the
Start menu and desktop shortcuts, the uninstall entry (`UninstallDisplayIcon`), and the
`DefaultIcon` value of the stream-link registration. mpv has no option to change its window
icon, so while mpv runs the launcher sets the Swarmplay icon on mpv's window (`WM_SETICON`,
sized for the window's DPI), which the title bar, taskbar button, and Alt+Tab show; see
`src/player/window_icon.rs`.

## Licensing & Source Archives

- Swarmplay's own Rust code and Lua/config files are licensed under **MIT** (`LICENSE`).
- Bundled third-party binaries keep their original licenses (`Outpace` `AGPL-3.0-or-later`, `uosc` `LGPL-2.1-only`).
- Every artifact includes `THIRD_PARTY_NOTICES.md` and `licenses/` (`AGPL-3.0.txt`, `LGPL-2.1.txt`, `Apache-2.0.txt`, `MPL-2.0.txt`, `bundled-components.txt`, and `rust-crates.txt`, which is generated from `Cargo.lock` for every package and not kept in git).
- The AppImage also contains the AppImage type 2 runtime (MIT; statically links libfuse under the LGPL v2.1); see `THIRD_PARTY_NOTICES.md`.
- Every GitHub Release attaches `SHA256SUMS` and the exact upstream source archives for bundled copyleft components (`outpace-v1.5.1-src.tar.gz`, `uosc-5.13.0-src.tar.gz`, and with the AppImage also `type2-runtime-20251108-src.tar.gz` and `fuse-3.15.0.tar.xz`; URLs and SHA-256 in `third-party.toml` `[appimage_runtime]`), alongside permanent source links and a 3-year written offer in `THIRD_PARTY_NOTICES.md`.
- Windows `mpv` (`GPL-3.0-or-later`) is not bundled in Swarmplay archives; see [ADR 0004](adr/0004-mpv-discovery-and-bundling.md).
