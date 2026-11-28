#[cfg(windows)]
mod windows_tests {
    use std::io::ErrorKind;
    use std::path::Path;

    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};

    use swarmplay::protocol::RegistrationStatus;
    use swarmplay::protocol::windows::{
        ACELIVE_EXT_SUBKEY, ACELIVE_PROGID, ACELIVE_PROGID_SUBKEY, ACESTREAM_CLASS_SUBKEY,
        is_registered, is_registered_under, register, register_acelive_under, register_under,
        registration_status_under, unregister, unregister_acelive_under, unregister_under,
    };

    struct RegistryCleanup(String);

    impl RegistryCleanup {
        fn new(subkey: String) -> Self {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let _ = hkcu.delete_subkey_all(&subkey);
            Self(subkey)
        }
    }

    impl Drop for RegistryCleanup {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let _ = hkcu.delete_subkey_all(&self.0);
        }
    }

    #[test]
    fn registers_verifies_and_unregisters_in_isolated_subkey() {
        let subkey = format!(r"Software\SwarmplayTest\{}-roundtrip", std::process::id());
        let _cleanup = RegistryCleanup::new(subkey.clone());
        let exe_path = Path::new(r"C:\Program Files\Swarmplay\swarmplay.exe");

        assert!(
            !is_registered_under(&subkey).expect("initial check"),
            "isolated key must not be registered initially"
        );

        register_under(&subkey, exe_path).expect("register_under should succeed");
        assert!(is_registered_under(&subkey).expect("post-register check"));

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let root_key = hkcu
            .open_subkey_with_flags(&subkey, KEY_READ)
            .expect("open registered root");
        assert_eq!(
            root_key
                .get_value::<String, _>("")
                .expect("default protocol name"),
            "URL:Swarmplay link"
        );
        assert_eq!(
            root_key
                .get_value::<String, _>("URL Protocol")
                .expect("URL Protocol marker"),
            ""
        );
        assert_eq!(
            root_key
                .get_value::<u32, _>("SwarmplayManaged")
                .expect("SwarmplayManaged marker"),
            1u32
        );

        let icon_key = root_key
            .open_subkey_with_flags("DefaultIcon", KEY_READ)
            .expect("open DefaultIcon");
        assert_eq!(
            icon_key.get_value::<String, _>("").expect("DefaultIcon"),
            r#""C:\Program Files\Swarmplay\swarmplay.exe",0"#
        );

        let cmd_key = root_key
            .open_subkey_with_flags(r"shell\open\command", KEY_READ)
            .expect("open shell\\open\\command");
        assert_eq!(
            cmd_key.get_value::<String, _>("").expect("command"),
            r#""C:\Program Files\Swarmplay\swarmplay.exe" "%1""#
        );

        drop(cmd_key);
        drop(icon_key);
        drop(root_key);

        unregister_under(&subkey).expect("unregister_under should succeed");
        assert!(!is_registered_under(&subkey).expect("post-unregister check"));

        let err = hkcu
            .open_subkey_with_flags(&subkey, KEY_READ)
            .expect_err("deleted subkey must no longer exist");
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }

    #[test]
    fn unregister_does_not_delete_unmanaged_third_party_key() {
        let subkey = format!(r"Software\SwarmplayTest\{}-thirdparty", std::process::id());
        let _cleanup = RegistryCleanup::new(subkey.clone());

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (root_key, _) = hkcu.create_subkey(&subkey).expect("create third-party key");
        root_key
            .set_value("", &"URL:Third Party Protocol")
            .expect("set description");
        root_key
            .set_value("URL Protocol", &"")
            .expect("set URL Protocol");
        let (cmd_key, _) = root_key
            .create_subkey(r"shell\open\command")
            .expect("create command subkey");
        let third_party_cmd = r#""C:\Program Files\OtherPlayer\player.exe" "%1""#;
        cmd_key
            .set_value("", &third_party_cmd)
            .expect("set third-party command");
        drop(cmd_key);
        drop(root_key);

        assert!(!is_registered_under(&subkey).expect("third-party key is not Swarmplay-owned"));

        unregister_under(&subkey).expect("unregister_under should leave third-party key alone");

        let preserved = hkcu
            .open_subkey_with_flags(&subkey, KEY_READ)
            .expect("third-party key must remain intact");
        let preserved_cmd = preserved
            .open_subkey_with_flags(r"shell\open\command", KEY_READ)
            .expect("third-party command subkey must remain intact")
            .get_value::<String, _>("")
            .expect("third-party command value");
        assert_eq!(preserved_cmd, third_party_cmd);
    }

    #[test]
    fn unregister_keeps_key_taken_over_by_another_program_despite_our_marker() {
        let subkey = format!(r"Software\SwarmplayTest\{}-takeover", std::process::id());
        let _cleanup = RegistryCleanup::new(subkey.clone());
        register_under(
            &subkey,
            std::path::Path::new(r"C:\Apps\Swarmplay\swarmplay.exe"),
        )
        .expect("register");

        // Another program rewrites the command but leaves `SwarmplayManaged = 1` behind.
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (cmd_key, _) = hkcu
            .create_subkey(format!(r"{subkey}\shell\open\command"))
            .expect("open command key");
        let other_cmd = r#""C:\Program Files\OtherPlayer\player.exe" "%1""#;
        cmd_key
            .set_value("", &other_cmd)
            .expect("overwrite command");
        drop(cmd_key);

        // The leftover marker must not make Swarmplay claim the scheme.
        assert!(!is_registered_under(&subkey).expect("is_registered_under"));
        assert_eq!(
            registration_status_under(&subkey).expect("status"),
            RegistrationStatus::Other {
                command: other_cmd.to_owned()
            }
        );

        unregister_under(&subkey).expect("unregister_under");
        let kept = hkcu
            .open_subkey_with_flags(format!(r"{subkey}\shell\open\command"), KEY_READ)
            .expect("taken-over key must remain")
            .get_value::<String, _>("")
            .expect("command value");
        assert_eq!(kept, other_cmd);
    }

    #[test]
    fn registers_verifies_and_unregisters_acelive_in_isolated_subkeys() {
        let pid = std::process::id();
        let ext_subkey = format!(r"Software\SwarmplayTest\{pid}-acelive-ext");
        let progid_subkey = format!(r"Software\SwarmplayTest\{pid}-acelive-progid");
        let _cleanup_ext = RegistryCleanup::new(ext_subkey.clone());
        let _cleanup_progid = RegistryCleanup::new(progid_subkey.clone());
        let exe_path = Path::new(r"C:\Program Files\Swarmplay\swarmplay.exe");

        register_acelive_under(&ext_subkey, &progid_subkey, ACELIVE_PROGID, exe_path)
            .expect("register_acelive_under should succeed");

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let ext_key = hkcu
            .open_subkey_with_flags(&ext_subkey, KEY_READ)
            .expect("open .acelive extension key");
        assert_eq!(
            ext_key.get_value::<String, _>("").expect("ProgID value"),
            ACELIVE_PROGID
        );
        assert_eq!(
            ext_key
                .get_value::<String, _>("Content Type")
                .expect("Content Type"),
            "application/x-acelive"
        );
        drop(ext_key);

        let progid_key = hkcu
            .open_subkey_with_flags(&progid_subkey, KEY_READ)
            .expect("open ProgID key");
        assert_eq!(
            progid_key
                .get_value::<String, _>("")
                .expect("ProgID description"),
            "Swarmplay stream file"
        );
        assert_eq!(
            progid_key
                .get_value::<u32, _>("SwarmplayManaged")
                .expect("SwarmplayManaged marker"),
            1u32
        );
        assert_eq!(
            progid_key
                .open_subkey_with_flags("DefaultIcon", KEY_READ)
                .expect("open DefaultIcon")
                .get_value::<String, _>("")
                .expect("DefaultIcon"),
            r#""C:\Program Files\Swarmplay\swarmplay.exe",0"#
        );
        assert_eq!(
            progid_key
                .open_subkey_with_flags(r"shell\open\command", KEY_READ)
                .expect("open shell\\open\\command")
                .get_value::<String, _>("")
                .expect("command"),
            r#""C:\Program Files\Swarmplay\swarmplay.exe" "%1""#
        );
        drop(progid_key);

        unregister_acelive_under(&ext_subkey, &progid_subkey, ACELIVE_PROGID)
            .expect("unregister_acelive_under should succeed");

        assert_eq!(
            hkcu.open_subkey_with_flags(&ext_subkey, KEY_READ)
                .expect_err("deleted .acelive subkey must not exist")
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            hkcu.open_subkey_with_flags(&progid_subkey, KEY_READ)
                .expect_err("deleted ProgID subkey must not exist")
                .kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn unregister_acelive_leaves_taken_over_extension_untouched() {
        let pid = std::process::id();
        let ext_subkey = format!(r"Software\SwarmplayTest\{pid}-acelive-takeover-ext");
        let progid_subkey = format!(r"Software\SwarmplayTest\{pid}-acelive-takeover-progid");
        let _cleanup_ext = RegistryCleanup::new(ext_subkey.clone());
        let _cleanup_progid = RegistryCleanup::new(progid_subkey.clone());
        let exe_path = Path::new(r"C:\Program Files\Swarmplay\swarmplay.exe");

        register_acelive_under(&ext_subkey, &progid_subkey, ACELIVE_PROGID, exe_path)
            .expect("register_acelive_under");

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (ext_key, _) = hkcu
            .create_subkey(&ext_subkey)
            .expect("reopen extension key");
        ext_key
            .set_value("", &"OtherPlayer.Acelive")
            .expect("overwrite ProgID");
        drop(ext_key);

        unregister_acelive_under(&ext_subkey, &progid_subkey, ACELIVE_PROGID)
            .expect("unregister_acelive_under");

        let kept_ext = hkcu
            .open_subkey_with_flags(&ext_subkey, KEY_READ)
            .expect("taken-over .acelive key must remain");
        assert_eq!(
            kept_ext.get_value::<String, _>("").expect("ProgID"),
            "OtherPlayer.Acelive"
        );
        assert_eq!(
            hkcu.open_subkey_with_flags(&progid_subkey, KEY_READ)
                .expect_err("owned ProgID subkey should still be removed")
                .kind(),
            ErrorKind::NotFound
        );
    }

    #[test]
    fn real_acestream_key_roundtrip_when_explicitly_enabled() {
        if std::env::var("SWARMPLAY_RUN_REAL_ACESTREAM_REG_TEST")
            .ok()
            .as_deref()
            != Some("1")
        {
            eprintln!(
                "skipping real HKCU\\Software\\Classes\\acestream test (set SWARMPLAY_RUN_REAL_ACESTREAM_REG_TEST=1 to enable)"
            );
            return;
        }

        // Never clobber a developer's existing link registration (a portable or installed
        // Swarmplay, or another program): only run on a clean profile such as a CI runner.
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if [
            ACESTREAM_CLASS_SUBKEY,
            ACELIVE_EXT_SUBKEY,
            ACELIVE_PROGID_SUBKEY,
        ]
        .iter()
        .any(|subkey| hkcu.open_subkey_with_flags(subkey, KEY_READ).is_ok())
        {
            eprintln!(
                "skipping real HKCU link-handler test: a registration already exists on this profile"
            );
            return;
        }

        let exe_path = Path::new(r"C:\Program Files\Swarmplay\swarmplay.exe");
        register(exe_path).expect("register real HKCU key");
        assert!(is_registered().expect("real HKCU key registered"));

        let ext_key = hkcu
            .open_subkey_with_flags(ACELIVE_EXT_SUBKEY, KEY_READ)
            .expect("open real .acelive key");
        assert_eq!(
            ext_key.get_value::<String, _>("").expect(".acelive ProgID"),
            ACELIVE_PROGID
        );
        drop(ext_key);

        let progid_cmd = hkcu
            .open_subkey_with_flags(
                format!(r"{ACELIVE_PROGID_SUBKEY}\shell\open\command"),
                KEY_READ,
            )
            .expect("open real Swarmplay.Acelive command")
            .get_value::<String, _>("")
            .expect("Swarmplay.Acelive command");
        assert_eq!(
            progid_cmd,
            r#""C:\Program Files\Swarmplay\swarmplay.exe" "%1""#
        );

        unregister().expect("unregister real HKCU key");
        assert!(!is_registered().expect("real HKCU key unregistered"));
        assert_eq!(
            hkcu.open_subkey_with_flags(ACELIVE_EXT_SUBKEY, KEY_READ)
                .expect_err(".acelive key should be deleted")
                .kind(),
            ErrorKind::NotFound
        );
        assert_eq!(
            hkcu.open_subkey_with_flags(ACELIVE_PROGID_SUBKEY, KEY_READ)
                .expect_err("Swarmplay.Acelive key should be deleted")
                .kind(),
            ErrorKind::NotFound
        );
    }
}

/// Platforms without a registration backend (Linux has `protocol::linux`).
#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
mod non_windows_tests {
    use std::path::Path;

    use swarmplay::protocol::{ProtocolError, is_registered, register, unregister};

    #[test]
    fn protocol_api_returns_unsupported_platform_on_non_windows() {
        assert!(matches!(
            is_registered(),
            Err(ProtocolError::UnsupportedPlatform)
        ));
        assert!(matches!(
            register(Path::new("/usr/bin/swarmplay")),
            Err(ProtocolError::UnsupportedPlatform)
        ));
        assert!(matches!(
            unregister(),
            Err(ProtocolError::UnsupportedPlatform)
        ));
    }
}
