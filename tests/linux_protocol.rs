//! Linux `acestream://` registration through the real `swarmplay` binary, cross-checked with
//! the system's own handler lookups (`gio mime`, `xdg-mime query default`) in temp XDG dirs.

#[cfg(all(unix, not(target_os = "macos")))]
mod common;

#[cfg(all(unix, not(target_os = "macos")))]
mod linux_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use crate::common::unique_temp_dir;

    struct Env {
        root: PathBuf,
    }

    impl Env {
        fn new(name: &str) -> Self {
            let root = unique_temp_dir(name);
            for dir in ["home", "config", "data", "etc-xdg", "share"] {
                fs::create_dir_all(root.join(dir)).expect("mkdir");
            }
            Self { root }
        }

        fn apply(&self, cmd: &mut Command) {
            cmd.env("HOME", self.root.join("home"))
                .env("XDG_CONFIG_HOME", self.root.join("config"))
                .env("XDG_DATA_HOME", self.root.join("data"))
                .env("XDG_CONFIG_DIRS", self.root.join("etc-xdg"))
                .env("XDG_DATA_DIRS", self.root.join("share"))
                // Keep xdg-mime on its generic code path and away from the live session.
                .env("XDG_CURRENT_DESKTOP", "X-Swarmplay-Test")
                .env_remove("KDE_FULL_SESSION")
                .env_remove("KDE_SESSION_VERSION")
                .env_remove("GNOME_DESKTOP_SESSION_ID")
                .env_remove("DESKTOP_SESSION")
                .env_remove("APPIMAGE")
                .env("SWARMPLAY_NO_DIALOGS", "1");
        }

        fn swarmplay(&self, arg: &str) -> Output {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarmplay"));
            cmd.arg(arg);
            self.apply(&mut cmd);
            cmd.output().expect("run swarmplay")
        }

        fn link_status(&self) -> String {
            let out = self.swarmplay("--link-status");
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        /// `Some(stdout)` from a system tool, or `None` when it is not installed.
        fn tool(&self, program: &str, args: &[&str]) -> Option<String> {
            let mut cmd = Command::new(program);
            cmd.args(args);
            self.apply(&mut cmd);
            let out = cmd.output().ok()?;
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn register_link_status_and_unregister_round_trip() {
        let env = Env::new("linux-protocol");
        assert_eq!(env.link_status(), "off");

        let out = env.swarmplay("--register");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(env.link_status(), "on");

        let desktop =
            fs::read_to_string(env.root.join("data/applications/swarmplay.desktop")).unwrap();
        let exe = Path::new(env!("CARGO_BIN_EXE_swarmplay"));
        assert!(
            desktop.contains(&format!("\nExec=\"{}\" %u\n", exe.display())),
            "{desktop}"
        );
        assert!(
            desktop.contains("\nMimeType=x-scheme-handler/acestream;application/x-acelive;\n"),
            "{desktop}"
        );
        assert!(
            env.root
                .join("data/mime/packages/swarmplay-acelive.xml")
                .is_file()
        );
        let mimeapps = fs::read_to_string(env.root.join("config/mimeapps.list")).unwrap();
        assert!(
            mimeapps.contains("application/x-acelive=swarmplay.desktop;"),
            "{mimeapps}"
        );

        // The desktop's own lookups must agree with Swarmplay's status.
        if let Some(gio) = env.tool("gio", &["mime", "x-scheme-handler/acestream"]) {
            let default_line = gio
                .lines()
                .find(|l| l.starts_with("Default application"))
                .unwrap_or("");
            assert!(
                default_line.ends_with(": swarmplay.desktop"),
                "gio does not see Swarmplay as the default:\n{gio}"
            );
        }
        if let Some(xdg) = env.tool(
            "xdg-mime",
            &["query", "default", "x-scheme-handler/acestream"],
        ) {
            assert_eq!(xdg.trim(), "swarmplay.desktop", "xdg-mime disagrees");
        }

        let out = env.swarmplay("--unregister");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(env.link_status(), "off");
        assert!(
            !env.root
                .join("data/applications/swarmplay.desktop")
                .exists()
        );
        assert!(
            !env.root
                .join("data/mime/packages/swarmplay-acelive.xml")
                .exists()
        );
        let mimeapps_after = fs::read_to_string(env.root.join("config/mimeapps.list")).unwrap();
        assert!(
            !mimeapps_after.contains("application/x-acelive=swarmplay.desktop;"),
            "{mimeapps_after}"
        );
        if let Some(xdg) = env.tool(
            "xdg-mime",
            &["query", "default", "x-scheme-handler/acestream"],
        ) {
            assert_eq!(xdg.trim(), "", "xdg-mime still reports a default");
        }
    }

    #[test]
    fn unregister_leaves_another_applications_handler_alone() {
        let env = Env::new("linux-protocol-other");
        let other = env.root.join("share/applications/other-player.desktop");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(
            &other,
            "[Desktop Entry]\nType=Application\nName=Other\nExec=/usr/bin/other-player %u\nMimeType=x-scheme-handler/acestream;\n",
        )
        .unwrap();
        let mimeapps = env.root.join("config/mimeapps.list");
        let before = "[Default Applications]\nx-scheme-handler/acestream=other-player.desktop;\n";
        fs::write(&mimeapps, before).unwrap();

        assert_eq!(env.link_status(), "other-app");
        let out = env.swarmplay("--unregister");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(&mimeapps).unwrap(), before);
        assert_eq!(env.link_status(), "other-app");
    }
}
