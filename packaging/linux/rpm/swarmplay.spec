# Binary RPM built from the tree staged by `scripts/build-linux-packages.sh stage`.
# Build: scripts/build-linux-packages.sh rpm  (passes swarmplay_version and stage_root).

# Prebuilt, already stripped binaries: no debuginfo, no build-id links, no brp rewriting.
%global debug_package %{nil}
%global _build_id_links none
%global __os_install_post %{nil}

Name:           swarmplay
Version:        %{swarmplay_version}
Release:        1
Summary:        Plays public P2P live stream links in mpv
License:        MIT AND AGPL-3.0-or-later AND LGPL-2.1-only AND Apache-2.0 AND BSD-2-Clause AND BSD-3-Clause AND ISC AND MPL-2.0 AND Unicode-3.0 AND CDLA-Permissive-2.0
URL:            https://github.com/PavluntiyJ/swarmplay
ExclusiveArch:  x86_64

Requires:       mpv
Requires:       hicolor-icon-theme
# The player script falls back to curl for engine status when the launcher's relay is gone.
Requires:       curl
# Native dialogs (first-run question, errors): zenity, or kdialog on KDE.
Recommends:     (zenity or kdialog)
# Opening the logs folder and the releases page.
Recommends:     xdg-utils
# Ctrl+V in the player with mpv older than 0.40 (no built-in clipboard).
Recommends:     (wl-clipboard or xclip or xsel)

%description
Swarmplay is a small native launcher that opens stream links from the browser
or the command line, starts the bundled Outpace engine on 127.0.0.1 only, and
plays the stream in mpv with the uosc interface and a live status overlay.

Bundled: Outpace (AGPL-3.0-or-later) and uosc (LGPL-2.1-only). Their
license texts and source links are in THIRD_PARTY_NOTICES.md.

%prep

%build

%install
cp -a %{stage_root}/. %{buildroot}/

%files
%dir %{_datadir}/licenses/%{name}
%dir %{_docdir}/%{name}
%license %{_datadir}/licenses/%{name}/LICENSE
# License texts and notices (licenses/*.txt: AGPL, LGPL, Apache, MPL, bundled and Rust notices).
%license %{_datadir}/licenses/%{name}/*.txt
%license %{_datadir}/licenses/%{name}/THIRD_PARTY_NOTICES.md
%doc %{_docdir}/%{name}/README.md
%{_bindir}/swarmplay
%{_prefix}/lib/swarmplay/
%{_datadir}/applications/swarmplay.desktop
%{_datadir}/mime/packages/swarmplay-acelive.xml
%{_datadir}/icons/hicolor/*/apps/swarmplay.png
