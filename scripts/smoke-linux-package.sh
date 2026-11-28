#!/usr/bin/env bash
set -euo pipefail

# Installs a built .rpm or .deb in a throwaway container (as root), checks the installed
# layout, plays the synthetic ID headless under Xvfb against the real bundled engine, checks
# the loopback-only bind and orphan cleanup, then uninstalls and checks nothing is left.
#
# Usage (inside fedora:latest or debian/ubuntu, as root):
#   bash scripts/smoke-linux-package.sh dist/swarmplay-<ver>-1.x86_64.rpm
#   bash scripts/smoke-linux-package.sh dist/swarmplay_<ver>_amd64.deb

PKG="${1:?usage: smoke-linux-package.sh <package.rpm|package.deb>}"
[[ -f "$PKG" ]] || { echo "Package not found: $PKG" >&2; exit 1; }
PKG="$(cd "$(dirname "$PKG")" && pwd)/$(basename "$PKG")"
ID="0123456789abcdef0123456789abcdef01234567"

step() { echo; echo "== $*"; }
fail() { echo "SMOKE FAILURE: $*" >&2; exit 1; }

case "$PKG" in
  *.rpm)
    step "Installing $(basename "$PKG") with dnf"
    dnf -y -q install "$PKG" xorg-x11-server-Xvfb iproute procps-ng desktop-file-utils mesa-dri-drivers >/dev/null
    rpm -q swarmplay
    rpm -V swarmplay || fail "rpm -V reports modified files"
    uninstall() { dnf -y -q remove swarmplay; }
    ;;
  *.deb)
    step "Installing $(basename "$PKG") with apt"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq "$PKG" xvfb iproute2 procps desktop-file-utils >/dev/null
    dpkg -s swarmplay | grep -E '^(Package|Version|Status):'
    uninstall() { apt-get remove -y -qq --purge swarmplay >/dev/null; }
    ;;
  *) fail "unknown package type: $PKG" ;;
esac

step "Installed layout"
[[ "$(readlink -f /usr/bin/swarmplay)" == /usr/lib/swarmplay/swarmplay ]] || fail "/usr/bin/swarmplay link"
for f in /usr/lib/swarmplay/outpace /usr/lib/swarmplay/mpv-config/mpv.conf \
         /usr/lib/swarmplay/mpv-config/scripts/swarmplay_status.lua \
         /usr/lib/swarmplay/mpv-config/scripts/uosc/main.lua \
         /usr/share/icons/hicolor/256x256/apps/swarmplay.png \
         /usr/share/mime/packages/swarmplay-acelive.xml \
         /usr/share/licenses/swarmplay/THIRD_PARTY_NOTICES.md \
         /usr/share/licenses/swarmplay/LICENSE \
         /usr/share/licenses/swarmplay/AGPL-3.0.txt \
         /usr/share/licenses/swarmplay/LGPL-2.1.txt \
         /usr/share/licenses/swarmplay/rust-crates.txt; do
  [[ -e "$f" ]] || fail "missing $f"
done
# uosc's helper (clipboard, file dialogs); only the Linux build is shipped.
[[ -x /usr/lib/swarmplay/mpv-config/scripts/uosc/bin/ziggy-linux ]] || fail "ziggy-linux missing or not executable"
[[ -z "$(find /usr/lib/swarmplay/mpv-config/scripts/uosc/bin -type f ! -name ziggy-linux)" ]] \
  || fail "non-Linux ziggy binaries shipped"
desktop-file-validate /usr/share/applications/swarmplay.desktop
command -v mpv >/dev/null || fail "mpv dependency not installed"
command -v curl >/dev/null || fail "curl dependency not installed"
swarmplay --version

export SWARMPLAY_NO_DIALOGS=1
HOME="$(mktemp -d)"
XDG_RUNTIME_DIR="$(mktemp -d)"
export HOME XDG_RUNTIME_DIR
chmod 0700 "$XDG_RUNTIME_DIR"

step "Diagnostics"
diag="$(swarmplay --diagnose 2>&1 || true)"
echo "$diag"
grep -q 'outpace binary: /usr/lib/swarmplay/outpace' <<<"$diag" || fail "outpace not resolved from the app dir"
grep -q 'mpv-config dir: /usr/lib/swarmplay/mpv-config' <<<"$diag" || fail "mpv-config not resolved"
grep -q 'Trial engine /healthz.*OK' <<<"$diag" || fail "trial engine did not answer /healthz"

step "Link registration (per-user, in the throwaway HOME)"
swarmplay --register
grep -q '^x-scheme-handler/acestream=swarmplay.desktop;' "${HOME}/.config/mimeapps.list" \
  || fail "--register did not set the default handler"
grep -q '^application/x-acelive=swarmplay.desktop;' "${HOME}/.config/mimeapps.list" \
  || fail "--register did not set the .acelive handler"
grep -q '^StartupWMClass=swarmplay$' "${HOME}/.local/share/applications/swarmplay.desktop" \
  || fail "registered desktop entry lacks StartupWMClass"
# The package ships the icon and MIME definition, so registration must not copy them into user data.
[[ ! -e "${HOME}/.local/share/icons/hicolor/256x256/apps/swarmplay.png" ]] \
  || fail "--register copied an icon although the package provides it"
[[ ! -e "${HOME}/.local/share/mime/packages/swarmplay-acelive.xml" ]] \
  || fail "--register copied swarmplay-acelive.xml although the package provides it"
[[ "$(swarmplay --link-status)" == on ]] || fail "--link-status is not 'on' after --register"
swarmplay --unregister
[[ ! -e "${HOME}/.local/share/applications/swarmplay.desktop" ]] || fail "--unregister left the desktop entry"
! grep -q 'swarmplay\.desktop' "${HOME}/.config/mimeapps.list" \
  || fail "--unregister left swarmplay.desktop in mimeapps.list"

step "Headless playback of the synthetic ID under Xvfb"
Xvfb :99 -screen 0 1280x720x24 -nolisten tcp >/dev/null 2>&1 &
XVFB=$!
export DISPLAY=:99
sleep 2
swarmplay "acestream://${ID}" >"${HOME}/launcher.log" 2>&1 &
LAUNCHER=$!

engine_up=0
for _ in $(seq 1 60); do
  if pgrep -x outpace >/dev/null && pgrep -x mpv >/dev/null; then engine_up=1; break; fi
  sleep 0.5
done
[[ "$engine_up" -eq 1 ]] || { cat "${HOME}/launcher.log"; fail "engine or mpv did not start"; }
sleep 2

listen="$(ss -Htlnp | grep '"outpace"' || true)"
echo "$listen"
[[ -n "$listen" ]] || fail "outpace is not listening"
if awk '{print $4}' <<<"$listen" | grep -qv '^127\.0\.0\.1:'; then
  fail "outpace listens on a non-loopback address"
fi
ss -Hulnp | grep '"outpace"' | awk '{print $4}' | grep -qv '^127\.0\.0\.1:' \
  && fail "outpace has a non-loopback UDP listener"

step "kill -9 of the launcher leaves no orphan"
kill -9 "$LAUNCHER"
wait "$LAUNCHER" 2>/dev/null || true
for _ in $(seq 1 20); do pgrep -x mpv >/dev/null || break; sleep 0.5; done
pgrep -a -x mpv && fail "mpv outlived the killed launcher"
# The supervisor stops outpace after its 15 s grace period.
for _ in $(seq 1 50); do pgrep -x outpace >/dev/null || break; sleep 0.5; done
pgrep -a -x outpace && fail "outpace still running after the grace period"
pgrep -a -f -- '--supervise-engine' && fail "engine supervisor still running"
kill "$XVFB" 2>/dev/null || true

step "Uninstall"
uninstall
[[ ! -e /usr/lib/swarmplay && ! -e /usr/bin/swarmplay && ! -e /usr/share/applications/swarmplay.desktop && ! -e /usr/share/mime/packages/swarmplay-acelive.xml ]] \
  || fail "files left after uninstall"

echo
echo "Package smoke test passed: $(basename "$PKG")"
