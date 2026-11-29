# ADR 0007: Linux Link Registration via `mimeapps.list`

- **Status**: Accepted
- **Date**: 2026-11-27

## Context

On Windows, Swarmplay registers `acestream://` per user under `HKCU\Software\Classes\acestream` (`src/protocol/windows.rs`). Linux desktops resolve URI schemes through the freedesktop "Association between MIME types and applications" specification: the scheme maps to the MIME type `x-scheme-handler/acestream`, a desktop file declares it in `MimeType=`, and `[Default Applications]` in a `mimeapps.list` picks the default. GIO (GNOME and GTK applications such as Firefox), KDE (KService) and `xdg-open` all read these files.

There are two ways to set the default:

1. Run `xdg-mime default swarmplay.desktop x-scheme-handler/acestream` (`xdg-utils`).
2. Edit `$XDG_CONFIG_HOME/mimeapps.list` directly.

## Decision

Swarmplay edits the files directly (`src/protocol/linux.rs`) and never starts `xdg-mime` or any other tool for registration.

- **Register** writes `$XDG_DATA_HOME/applications/swarmplay.desktop` (`Exec="<absolute exe>" %u`, `MimeType=x-scheme-handler/acestream;`, `Icon=swarmplay`, `X-Swarmplay-Managed=true`) and sets `x-scheme-handler/acestream=swarmplay.desktop;` in `[Default Applications]` and `[Added Associations]` of `$XDG_CONFIG_HOME/mimeapps.list`. A desktop-specific `$XDG_CONFIG_HOME/<desktop>-mimeapps.list` that already sets the scheme is updated too, because it takes precedence. Files are written to a temp file and renamed; all other lines (comments, groups, other types) are preserved.
- **Status** follows the specification's lookup order (`$XDG_CONFIG_HOME`, `$XDG_CONFIG_DIRS`, then the deprecated `applications/` locations in `$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, each with `<desktop>-mimeapps.list` first). The first installed desktop id is the default; uninstalled ids are skipped. `swarmplay.desktop`, the managed marker, or an `Exec` that starts `swarmplay` counts as Swarmplay; anything else is `Other`.
- **Unregister** does nothing unless Swarmplay is the effective handler, like the Windows module. It then removes only `swarmplay.desktop` from the scheme's lists in `$XDG_CONFIG_HOME`, and deletes the user desktop file only if it carries `X-Swarmplay-Managed=true`. System files are never written.
- **AppImage**: the registered program is `$APPIMAGE` (the real file), not the temporary mount path in `current_exe()` (`protocol::handler_executable`).
- **Packaged desktop file**: `packaging/linux/swarmplay.desktop` (installed to `/usr/share/applications`) carries no `MimeType=` line. Installing a package therefore never takes over the scheme silently. The first-run question owns that choice on Linux, as the installer checkbox does on Windows. The user-level file has the same id, so it replaces the packaged menu entry while link handling is on.
- `Exec` quoting follows the Desktop Entry specification. Paths with characters that need two levels of escaping (`"`, `` ` ``, `$`, `\`) or control characters are rejected; `%` is doubled.
- *Amended 2026-11-29 (ADR 0008, local `.acelive` files):* the desktop file now carries `MimeType=x-scheme-handler/acestream;application/x-acelive;`, and register/unregister handle `application/x-acelive=swarmplay.desktop;` in the same `mimeapps.list` groups. A portable copy (AppImage, `.tar.gz`) has no package that installs the icon or the shared-mime-info definition, so register also writes `$XDG_DATA_HOME/icons/hicolor/256x256/apps/swarmplay.png` and `$XDG_DATA_HOME/mime/packages/swarmplay-acelive.xml` when the system does not provide them, and then runs `update-mime-database` on `$XDG_DATA_HOME/mime` (best-effort: directly with an argument list, never through a shell, and ignored if it is missing or fails). This is the only external tool registration starts; the `mimeapps.list` edits stay direct.

## Why not `xdg-mime`

- `xdg-mime` is a shell script that picks a code path by detecting the desktop (`XDG_CURRENT_DESKTOP`, `KDE_SESSION_VERSION`, …). Its `default` command ends up writing the same `mimeapps.list` line, so it adds a dependency and environment-dependent behavior without adding capability.
- It has no "unregister" and no ownership check. Swarmplay would still need its own `mimeapps.list` parser for status and removal.
- Direct editing is deterministic and fully unit-tested against temp `XDG_*` directories. `tests/linux_protocol.rs` cross-checks the result with the real `gio mime` and `xdg-mime query default` when they are installed.
- `xdg-utils` is not guaranteed on minimal or immutable systems.

## Consequences

- Links open in Swarmplay through `xdg-open`, `kde-open`, `gio open` and browsers that use them (verified on Fedora 45 KDE Plasma with all three openers).
- Unregister leaves no default for the scheme. It does not restore a previous handler (Windows behaves the same way).
- A default set in a system-wide `mimeapps.list` (`/etc/xdg`, `/usr/share/applications`) cannot be removed by unregister. Swarmplay never writes there.
- If the registered executable is later deleted (for example a moved AppImage), `TryExec` hides the stale entry from menus. Running the new copy and turning link handling on again rewrites it.
