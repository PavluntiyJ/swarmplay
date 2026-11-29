#!/usr/bin/env bash
set -euo pipefail

# Builds the Linux x86_64 release artifacts from one staged tree (docs/packaging.md):
#   dist/swarmplay-<ver>-1.x86_64.rpm      (rpmbuild)
#   dist/swarmplay_<ver>_amd64.deb         (dpkg-deb)
#   dist/swarmplay-<ver>-x86_64.AppImage   (pinned appimagetool + pinned type 2 runtime)
#   dist/swarmplay-<ver>-linux-x86_64.tar.gz  (portable, like the Windows portable .zip)
#
# Installed layout (all three formats):
#   /usr/lib/swarmplay/{swarmplay,outpace,mpv-config/}   app directory; the launcher finds
#                                                       outpace and mpv-config next to itself
#   /usr/bin/swarmplay -> ../lib/swarmplay/swarmplay    (current_exe() resolves the symlink)
#   /usr/share/applications/swarmplay.desktop, hicolor icons, docs and licenses
#
# Usage: build-linux-packages.sh [--binary <path>] [--vendor <dir>] [--out-dir <dir>]
#                                <stage|rpm|deb|appimage|tarball|all>...
#   --binary   prebuilt swarmplay (default: cargo build --release --locked)
#   --vendor   output of fetch-third-party.sh (default: fetched into build/linux/vendor;
#              the AppImage also needs --appimage-tools there)

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
BUILD_DIR="${REPO_ROOT}/build/linux"
OUT_DIR="${REPO_ROOT}/dist"
BINARY=""
VENDOR=""
TARGETS=()

usage() {
  sed -n '3,20p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; BINARY="$2"; shift 2 ;;
    --vendor) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; VENDOR="$2"; shift 2 ;;
    --out-dir) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; OUT_DIR="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    stage|rpm|deb|appimage|tarball) TARGETS+=("$1"); shift ;;
    all) TARGETS+=(rpm deb appimage tarball); shift ;;
    *) echo "Unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done
[[ ${#TARGETS[@]} -gt 0 ]] || { usage >&2; exit 2; }

[[ "$(uname -m)" == "x86_64" ]] || { echo "Only x86_64 packages are supported" >&2; exit 1; }

VERSION="$(python3 -I -c 'import sys, tomllib; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "${REPO_ROOT}/Cargo.toml")"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Unexpected version: $VERSION" >&2; exit 1; }

ROOT="${BUILD_DIR}/root"
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

need() {
  command -v "$1" >/dev/null 2>&1 || { echo "$1 is required for $2" >&2; exit 1; }
}

wants_appimage() {
  local t
  for t in "${TARGETS[@]}"; do [[ "$t" == "appimage" ]] && return 0; done
  return 1
}

prepare_inputs() {
  if [[ -z "$BINARY" ]]; then
    (cd "$REPO_ROOT" && cargo build --release --locked)
    BINARY="${REPO_ROOT}/target/release/swarmplay"
  fi
  [[ -x "$BINARY" ]] || { echo "Launcher binary not found: $BINARY" >&2; exit 1; }

  if [[ -z "$VENDOR" ]]; then
    VENDOR="${BUILD_DIR}/vendor"
    local extra=()
    wants_appimage && extra+=(--appimage-tools)
    bash "${SCRIPT_DIR}/fetch-third-party.sh" --out-dir "$VENDOR" "${extra[@]}"
  fi
  [[ -x "${VENDOR}/outpace" && -d "${VENDOR}/mpv-config" ]] \
    || { echo "Vendor dir lacks outpace or mpv-config: $VENDOR" >&2; exit 1; }
}

stage() {
  echo "Staging ${ROOT}"
  rm -rf "$ROOT"
  local app="${ROOT}/usr/lib/swarmplay"
  install -d "$app" "${ROOT}/usr/bin" "${ROOT}/usr/share/applications" \
    "${ROOT}/usr/share/mime/packages" \
    "${ROOT}/usr/share/doc/swarmplay" "${ROOT}/usr/share/licenses/swarmplay"

  install -m 0755 "$BINARY" "${app}/swarmplay"
  install -m 0755 "${VENDOR}/outpace" "${app}/outpace"
  # uosc from the pinned archive first, then Swarmplay's own files win.
  mkdir -p "${app}/mpv-config"
  cp -R "${VENDOR}/mpv-config/." "${app}/mpv-config/"
  cp -R "${REPO_ROOT}/assets/mpv-config/." "${app}/mpv-config/"
  ln -s ../lib/swarmplay/swarmplay "${ROOT}/usr/bin/swarmplay"

  install -m 0644 "${REPO_ROOT}/packaging/linux/swarmplay.desktop" "${ROOT}/usr/share/applications/"
  install -m 0644 "${REPO_ROOT}/packaging/linux/swarmplay-acelive.xml" "${ROOT}/usr/share/mime/packages/"
  cp -R "${REPO_ROOT}/packaging/linux/icons" "${ROOT}/usr/share/"
  install -m 0644 "${REPO_ROOT}/README.md" "${ROOT}/usr/share/doc/swarmplay/"
  # licenses/rust-crates.txt is not in git: it is generated from Cargo.lock for every package.
  (cd "${REPO_ROOT}" && cargo fetch --locked)
  python3 "${REPO_ROOT}/scripts/generate-rust-notices.py"
  # Notices sit with the license texts: rpm installs %license files even with nodocs.
  install -m 0644 "${REPO_ROOT}/LICENSE" "${REPO_ROOT}/THIRD_PARTY_NOTICES.md" \
    "${REPO_ROOT}/licenses/"*.txt "${ROOT}/usr/share/licenses/swarmplay/"

  # Normalize modes: directories 0755, files 0644, executables (ELF or +x) 0755.
  find "$ROOT" -type d -exec chmod 0755 {} +
  find "$ROOT" -type f ! -perm -u+x -exec chmod 0644 {} +
  find "$ROOT" -type f -perm -u+x -exec chmod 0755 {} +

  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "${ROOT}/usr/share/applications/swarmplay.desktop"
  fi
}

build_rpm() {
  need rpmbuild "the .rpm"
  local top="${BUILD_DIR}/rpmbuild"
  rm -rf "$top"
  rpmbuild -bb \
    --define "_topdir ${top}" \
    --define "_rpmdir ${OUT_DIR}" \
    --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
    --define "swarmplay_version ${VERSION}" \
    --define "stage_root ${ROOT}" \
    "${REPO_ROOT}/packaging/linux/rpm/swarmplay.spec"
  echo "Built ${OUT_DIR}/swarmplay-${VERSION}-1.x86_64.rpm"
}

build_deb() {
  need dpkg-deb "the .deb"
  local deb="${BUILD_DIR}/deb"
  rm -rf "$deb"
  cp -a "$ROOT" "$deb"
  install -d "${deb}/DEBIAN"
  # Debian keeps the license notice in /usr/share/doc/<pkg>/copyright.
  {
    echo "Swarmplay is licensed under the MIT license (below). Bundled components keep their"
    echo "own licenses (Outpace: AGPL-3.0-or-later, uosc: LGPL-2.1-only); see"
    echo "/usr/share/licenses/swarmplay/ (THIRD_PARTY_NOTICES.md and license texts)."
    echo
    cat "${REPO_ROOT}/LICENSE"
  } > "${deb}/usr/share/doc/swarmplay/copyright"
  chmod 0644 "${deb}/usr/share/doc/swarmplay/copyright"

  local size
  size="$(du -sk --exclude=DEBIAN "$deb" | cut -f1)"
  # Lowest glibc that runs both binaries: the newest GLIBC_x.y symbol version they use.
  local glibc_min
  glibc_min="$(grep -aoh 'GLIBC_2\.[0-9]*' "${deb}/usr/lib/swarmplay/swarmplay" \
    "${deb}/usr/lib/swarmplay/outpace" | sed 's/^GLIBC_//' | sort -uV | tail -1)"
  [[ -n "$glibc_min" ]] || { echo "could not read the glibc version from the binaries" >&2; exit 1; }
  sed -e "s/@VERSION@/${VERSION}/" -e "s/@INSTALLED_SIZE@/${size}/" \
    -e "s/@GLIBC_MIN@/${glibc_min}/" \
    "${REPO_ROOT}/packaging/linux/deb/control.in" > "${deb}/DEBIAN/control"
  dpkg-deb --root-owner-group -Zxz --build "$deb" "${OUT_DIR}/swarmplay_${VERSION}_amd64.deb"
}

build_appimage() {
  local tools="${VENDOR}/appimage"
  [[ -x "${tools}/appimagetool" && -f "${tools}/runtime-x86_64" ]] || {
    echo "Pinned AppImage tools missing in ${tools} (fetch-third-party.sh --appimage-tools)" >&2
    exit 1
  }
  local appdir="${BUILD_DIR}/AppDir"
  rm -rf "$appdir"
  mkdir -p "$appdir"
  cp -a "${ROOT}/usr" "${appdir}/usr"
  # The runtime executes AppRun; the launcher resolves its real path inside the mount, so
  # outpace and mpv-config are found next to it as in the packaged layout.
  ln -s usr/lib/swarmplay/swarmplay "${appdir}/AppRun"
  cp "${ROOT}/usr/share/applications/swarmplay.desktop" "${appdir}/swarmplay.desktop"
  cp "${ROOT}/usr/share/icons/hicolor/256x256/apps/swarmplay.png" "${appdir}/swarmplay.png"
  ln -s swarmplay.png "${appdir}/.DirIcon"

  local out="${OUT_DIR}/swarmplay-${VERSION}-x86_64.AppImage"
  rm -f "$out"
  # Extract-and-run: no FUSE needed on the build host. --runtime-file keeps the runtime
  # pinned (otherwise appimagetool downloads it from a rolling tag).
  ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "${tools}/appimagetool" \
    --no-appstream --runtime-file "${tools}/runtime-x86_64" "$appdir" "$out"
  chmod 0755 "$out"
  echo "Built ${out}"
}

build_tarball() {
  # Portable layout: everything next to the launcher, as in the Windows portable .zip. The
  # launcher finds outpace and mpv-config beside itself; link registration uses swarmplay.png
  # from the same folder as the menu icon.
  local name="swarmplay-${VERSION}-linux-x86_64"
  local dir="${BUILD_DIR}/tarball/${name}"
  rm -rf "${BUILD_DIR}/tarball"
  mkdir -p "$dir"
  cp -a "${ROOT}/usr/lib/swarmplay/." "$dir/"
  cp "${ROOT}/usr/share/icons/hicolor/256x256/apps/swarmplay.png" "$dir/swarmplay.png"
  cp "${ROOT}/usr/share/doc/swarmplay/README.md" "$dir/"
  mkdir -p "$dir/licenses"
  cp -R "${ROOT}/usr/share/licenses/swarmplay/." "$dir/licenses/"
  mv "$dir/licenses/LICENSE" "$dir/licenses/THIRD_PARTY_NOTICES.md" "$dir/"

  local out="${OUT_DIR}/${name}.tar.gz"
  # Stable metadata: root-owned entries, sorted names, mtime from the last commit.
  local epoch
  epoch="${SOURCE_DATE_EPOCH:-$(git -C "$REPO_ROOT" log -1 --format=%ct 2>/dev/null || date +%s)}"
  tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@${epoch}" \
    -C "${BUILD_DIR}/tarball" -cf - "$name" | gzip -9n > "$out"
  echo "Built ${out}"
}

prepare_inputs
stage
for target in "${TARGETS[@]}"; do
  case "$target" in
    stage) ;;
    rpm) build_rpm ;;
    deb) build_deb ;;
    appimage) build_appimage ;;
    tarball) build_tarball ;;
  esac
done
