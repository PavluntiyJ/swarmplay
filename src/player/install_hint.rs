//! Distribution-specific `mpv` install command for the "mpv is missing" dialog (ADR 0004 §3).
//!
//! Detection reads `/etc/os-release` (`ID`, `ID_LIKE`) and `/run/ostree-booted` (image-based
//! Fedora variants such as Silverblue, Kinoite and Bazzite, where Flatpak is the way to add
//! applications). The result is only displayed; nothing is executed.

use std::fs;
use std::path::Path;

/// Flatpak install command, also the fallback for image-based systems.
pub const FLATPAK_COMMAND: &str = "flatpak install flathub io.mpv.Mpv";

/// Install command for the running system, or `None` when the distribution is unknown.
pub fn mpv_install_command() -> Option<&'static str> {
    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    mpv_install_command_for(&os_release, Path::new("/run/ostree-booted").exists())
}

/// Text for the dialog: the exact command when the distribution is known, otherwise both
/// options.
pub fn mpv_install_hint() -> String {
    match mpv_install_command() {
        Some(cmd) => format!("Install it with:\n\n    {cmd}\n\nthen start Swarmplay again."),
        None => format!(
            "Install the mpv package with your package manager, or run:\n\n    {FLATPAK_COMMAND}\n\nthen start Swarmplay again."
        ),
    }
}

fn mpv_install_command_for(os_release: &str, ostree_booted: bool) -> Option<&'static str> {
    if ostree_booted {
        return Some(FLATPAK_COMMAND);
    }
    let mut ids = Vec::new();
    for line in os_release.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        if key == "ID" || key == "ID_LIKE" {
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
            ids.extend(value.split_whitespace().map(str::to_ascii_lowercase));
        }
    }
    // `ID` comes first in the file in practice, but check the family in a fixed order so a
    // derivative (`ID_LIKE`) resolves the same way regardless of line order.
    let has = |name: &str| ids.iter().any(|id| id == name);
    // SteamOS reports an Arch family, but its system is read-only: Flatpak is the way there.
    if has("steamos") {
        Some(FLATPAK_COMMAND)
    } else if has("debian") || has("ubuntu") {
        Some("sudo apt update && sudo apt install mpv")
    } else if has("fedora") || has("rhel") {
        Some("sudo dnf install mpv")
    } else if has("arch") {
        Some("sudo pacman -S mpv")
    } else if has("suse") || has("opensuse") {
        Some("sudo zypper install mpv")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_distributions_get_their_command() {
        let apt = Some("sudo apt update && sudo apt install mpv");
        let dnf = Some("sudo dnf install mpv");
        let pacman = Some("sudo pacman -S mpv");
        let zypper = Some("sudo zypper install mpv");
        let cases: [(&str, Option<&str>); 11] = [
            ("NAME=\"Fedora Linux\"\nID=fedora\nVARIANT_ID=kde\n", dnf),
            ("ID=ubuntu\nID_LIKE=debian\n", apt),
            ("ID=debian\n", apt),
            ("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n", apt),
            ("ID=arch\n", pacman),
            ("ID=cachyos\nID_LIKE=arch\n", pacman),
            ("ID=endeavouros\nID_LIKE=arch\n", pacman),
            ("ID=manjaro\nID_LIKE=arch\n", pacman),
            (
                "ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n",
                zypper,
            ),
            ("ID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"\n", zypper),
            ("ID=steamos\nID_LIKE=arch\n", Some(FLATPAK_COMMAND)),
        ];
        for (text, expected) in cases {
            assert_eq!(mpv_install_command_for(text, false), expected, "{text}");
        }
    }

    #[test]
    fn image_based_systems_use_flatpak() {
        // Bazzite and Kinoite report a Fedora family but are ostree-booted.
        assert_eq!(
            mpv_install_command_for("ID=bazzite\nID_LIKE=\"fedora\"\n", true),
            Some(FLATPAK_COMMAND)
        );
        assert_eq!(
            mpv_install_command_for("ID=fedora\nVARIANT_ID=kinoite\n", true),
            Some(FLATPAK_COMMAND)
        );
    }

    #[test]
    fn unknown_or_missing_os_release_falls_back_to_both_options() {
        assert_eq!(mpv_install_command_for("", false), None);
        assert_eq!(
            mpv_install_command_for("garbage without equals\n", false),
            None
        );
    }
}
