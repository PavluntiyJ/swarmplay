//! User interface language (English or Russian) and the launcher's own user-facing texts.
//!
//! The player window's texts live in `assets/mpv-config/scripts/swarmplay_status.lua`; the
//! launcher passes the language to it as `SWARMPLAY_UI_LANG`. Errors stay English in logs and
//! on the console. In Russian, an error dialog starts with a Russian explanation chosen from the
//! error's English prefix (the constants below) and keeps the English details under it.

use std::env;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Ru,
}

impl Lang {
    /// Value for `SWARMPLAY_UI_LANG`.
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ru => "ru",
        }
    }
}

/// `SWARMPLAY_UI_LANG=ru|en` wins; otherwise the user's UI language on Windows, or the
/// POSIX locale environment elsewhere.
pub fn ui_language() -> Lang {
    if let Ok(forced) = env::var("SWARMPLAY_UI_LANG") {
        return if forced.trim().eq_ignore_ascii_case("ru") {
            Lang::Ru
        } else {
            Lang::En
        };
    }
    #[cfg(windows)]
    {
        // SAFETY: `GetUserDefaultUILanguage` takes no arguments and has no preconditions.
        let langid = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        const LANG_RUSSIAN: u16 = 0x19;
        if langid & 0x3ff == LANG_RUSSIAN {
            Lang::Ru
        } else {
            Lang::En
        }
    }
    #[cfg(not(windows))]
    {
        lang_from_posix_env(|key| env::var(key).ok())
    }
}

/// gettext rules: the locale is the first non-empty of `LC_ALL`, `LC_MESSAGES`, `LANG`. Unless
/// it is `C`/`POSIX` (or unset), `LANGUAGE` (a `:`-separated priority list, set by KDE Plasma
/// and GNOME language settings) overrides it.
pub fn lang_from_posix_env(get: impl Fn(&str) -> Option<String>) -> Lang {
    let get = |key: &str| get(key).filter(|v| !v.trim().is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(&get)
        .unwrap_or_default();
    let is_c_locale = {
        let base = locale.split(['.', '@']).next().unwrap_or("");
        base.is_empty() || base == "C" || base == "POSIX"
    };
    let preferred = if is_c_locale {
        locale
    } else {
        get("LANGUAGE")
            .and_then(|list| {
                list.split(':')
                    .find(|entry| !entry.trim().is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or(locale)
    };
    if preferred.trim().to_ascii_lowercase().starts_with("ru") {
        Lang::Ru
    } else {
        Lang::En
    }
}

/// English prefixes of launcher errors that get a Russian explanation in the error dialog.
pub mod error_prefix {
    pub const INVALID_LINK: &str = "Invalid stream link";
    pub const ENGINE_START: &str = "Failed to start local Outpace engine";
    pub const MPV_PREPARE: &str = "Failed to prepare mpv player";
    pub const MPV_LAUNCH: &str = "Failed to launch mpv";
    pub const MPV_MISSING: &str = "Swarmplay needs the mpv player, which is not installed.";
    pub const CONFIG: &str = "Config error";
    pub const DIRECTORIES: &str = "Failed to prepare Swarmplay directories";
    pub const LINK_HANDLING: &str = "Failed to turn on link handling";
}

/// Title of the error dialog.
pub fn error_title(lang: Lang) -> String {
    match lang {
        Lang::En => format!("{} Error", crate::APP_NAME),
        Lang::Ru => format!("{} — ошибка", crate::APP_NAME),
    }
}

/// Body of the error dialog for an (already masked) launcher error.
pub fn error_body(lang: Lang, message: &str) -> String {
    if lang == Lang::En {
        return message.to_owned();
    }
    use error_prefix::*;
    if let Some(rest) = message.strip_prefix(MPV_MISSING) {
        // The rest is the English install hint; rebuild it in Russian.
        return format!(
            "Swarmplay нужен видеоплеер mpv, но он не установлен.\n\n{}",
            install_hint_ru(rest)
        );
    }
    let summary = [
        (INVALID_LINK, "Это не ссылка на трансляцию."),
        (ENGINE_START, "Не удалось запустить локальный P2P-движок."),
        (MPV_PREPARE, "Не удалось подготовить видеоплеер mpv."),
        (MPV_LAUNCH, "Не удалось запустить видеоплеер mpv."),
        (CONFIG, "Ошибка в файле настроек Swarmplay (config.toml)."),
        (DIRECTORIES, "Не удалось подготовить папки Swarmplay."),
        (LINK_HANDLING, "Не удалось включить обработку ссылок."),
    ]
    .into_iter()
    .find_map(|(prefix, text)| message.starts_with(prefix).then_some(text))
    .unwrap_or("Что-то пошло не так.");
    format!("{summary}\n\nПодробности (на английском):\n{message}")
}

/// The install hint from `player::install_hint` in Russian: the command line is kept.
fn install_hint_ru(english: &str) -> String {
    let command = english
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.ends_with(':') && !line.ends_with('.'));
    match command {
        Some(cmd) if english.contains("Install it with:") => {
            format!("Установите его командой:\n\n    {cmd}\n\nи запустите Swarmplay снова.")
        }
        Some(cmd) => format!(
            "Установите пакет mpv через менеджер пакетов или выполните:\n\n    {cmd}\n\nи запустите Swarmplay снова."
        ),
        None => "Установите видеоплеер mpv и запустите Swarmplay снова.".to_owned(),
    }
}

/// First-run question about opening stream links and `.acelive` files: (question, accept, decline).
pub fn register_links_question(lang: Lang) -> (&'static str, &'static str, &'static str) {
    match lang {
        Lang::En => (
            "Open acestream:// links and .acelive files in Swarmplay?",
            "Yes, open them in Swarmplay",
            "Not now",
        ),
        Lang::Ru => (
            "Открывать ссылки acestream:// и файлы .acelive в Swarmplay?",
            "Да, открывать в Swarmplay",
            "Не сейчас",
        ),
    }
}

/// Windows mpv download failure dialog: (title, body, retry label).
pub fn mpv_download_failed(lang: Lang, archive: &str, err: &str) -> (String, String, String) {
    match lang {
        Lang::En => (
            "Swarmplay — mpv Download Failed".to_owned(),
            format!("Swarmplay could not download or verify mpv ({archive}):\n{err}"),
            "Retry download".to_owned(),
        ),
        Lang::Ru => (
            "Swarmplay — не удалось загрузить mpv".to_owned(),
            format!(
                "Swarmplay не смог загрузить или проверить видеоплеер mpv ({archive}).\n\nПодробности (на английском):\n{err}"
            ),
            "Загрузить снова".to_owned(),
        ),
    }
}

/// Error text of a launch the user stopped on purpose (no error dialog is shown for it).
pub const USER_CANCELLED: &str = "Cancelled by the user";

/// Text of the mpv download progress window: (main instruction, content).
pub fn mpv_progress_text(
    lang: Lang,
    phase: crate::progress_window::Phase,
    downloaded: u64,
    total: u64,
) -> (String, String) {
    use crate::progress_window::Phase;
    match (lang, phase) {
        (Lang::En, Phase::Downloading) => (
            "Downloading the mpv video player".to_owned(),
            format!(
                "Swarmplay needs it to play streams. This happens only once.\n{} of {}",
                megabytes(lang, downloaded),
                megabytes(lang, total)
            ),
        ),
        (Lang::En, Phase::Waiting) => (
            "Waiting for another Swarmplay window".to_owned(),
            "It is already downloading the mpv video player. Swarmplay continues when it is done."
                .to_owned(),
        ),
        (Lang::En, Phase::Installing) => (
            "Installing the mpv video player".to_owned(),
            "Checking the download and unpacking it…".to_owned(),
        ),
        (Lang::Ru, Phase::Downloading) => (
            "Загрузка видеоплеера mpv".to_owned(),
            format!(
                "Он нужен Swarmplay для воспроизведения трансляций. Загрузка нужна только один раз.\n{} из {}",
                megabytes(lang, downloaded),
                megabytes(lang, total)
            ),
        ),
        (Lang::Ru, Phase::Waiting) => (
            "Ожидание другого окна Swarmplay".to_owned(),
            "Оно уже загружает видеоплеер mpv. Swarmplay продолжит, когда загрузка закончится."
                .to_owned(),
        ),
        (Lang::Ru, Phase::Installing) => (
            "Установка видеоплеера mpv".to_owned(),
            "Проверка и распаковка загруженного файла…".to_owned(),
        ),
    }
}

/// `bytes` in MB (1 MB = 1024 × 1024 bytes, like Windows Explorer) with one decimal.
fn megabytes(lang: Lang, bytes: u64) -> String {
    let tenths = (u128::from(bytes) * 10 + (1 << 19)) / (1 << 20);
    let (whole, frac) = (tenths / 10, tenths % 10);
    match lang {
        Lang::En => format!("{whole}.{frac} MB"),
        Lang::Ru => format!("{whole},{frac} МБ"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpv_progress_text_shows_megabytes_per_language() {
        use crate::progress_window::Phase;
        let (title, body) = mpv_progress_text(Lang::En, Phase::Downloading, 12_897_484, 34_145_102);
        assert_eq!(title, "Downloading the mpv video player");
        assert!(body.ends_with("\n12.3 MB of 32.6 MB"), "{body}");
        let (_, body) = mpv_progress_text(Lang::Ru, Phase::Downloading, 0, 34_145_102);
        assert!(body.ends_with("\n0,0 МБ из 32,6 МБ"), "{body}");
        assert_eq!(megabytes(Lang::En, 1 << 20), "1.0 MB");
        assert_eq!(megabytes(Lang::En, u64::MAX), "17592186044416.0 MB");
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn posix_locale_and_language_list() {
        let cases: &[(&[(&str, &str)], Lang)] = &[
            (&[], Lang::En),
            (&[("LANG", "ru_RU.UTF-8")], Lang::Ru),
            (&[("LANG", "en_US.UTF-8")], Lang::En),
            (
                &[("LC_ALL", "ru_RU.UTF-8"), ("LANG", "en_US.UTF-8")],
                Lang::Ru,
            ),
            (
                &[("LC_MESSAGES", "en_GB.UTF-8"), ("LANG", "ru_RU.UTF-8")],
                Lang::En,
            ),
            // KDE Plasma: English locale formats, Russian interface language.
            (&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "ru")], Lang::Ru),
            (
                &[("LANG", "en_US.UTF-8"), ("LANGUAGE", "ru_RU:en_US")],
                Lang::Ru,
            ),
            (
                &[("LANG", "ru_RU.UTF-8"), ("LANGUAGE", "en_US:ru")],
                Lang::En,
            ),
            (&[("LANG", "ru_RU.UTF-8"), ("LANGUAGE", "")], Lang::Ru),
            (&[("LANG", "ru_RU.UTF-8"), ("LANGUAGE", ":")], Lang::Ru),
            // gettext ignores LANGUAGE in the C locale.
            (&[("LANG", "C.UTF-8"), ("LANGUAGE", "ru")], Lang::En),
            (&[("LC_ALL", "POSIX"), ("LANGUAGE", "ru")], Lang::En),
            (&[("LANGUAGE", "ru")], Lang::En),
        ];
        for (env, expected) in cases {
            assert_eq!(lang_from_posix_env(env_of(env)), *expected, "{env:?}");
        }
    }

    #[test]
    fn english_error_body_is_unchanged() {
        let msg = "Failed to start local Outpace engine: timed out";
        assert_eq!(error_body(Lang::En, msg), msg);
        assert_eq!(error_title(Lang::En), "Swarmplay Error");
    }

    #[test]
    fn russian_error_body_explains_and_keeps_details() {
        let msg = "Invalid stream link: playback input is empty";
        let body = error_body(Lang::Ru, msg);
        assert!(body.starts_with("Это не ссылка на трансляцию."), "{body}");
        assert!(body.ends_with(msg), "{body}");
        let other = error_body(Lang::Ru, "something unexpected");
        assert!(other.starts_with("Что-то пошло не так."), "{other}");
        assert_eq!(error_title(Lang::Ru), "Swarmplay — ошибка");
    }

    #[test]
    fn russian_mpv_missing_keeps_the_install_command() {
        let known = format!(
            "{}\n\nInstall it with:\n\n    sudo dnf install mpv\n\nthen start Swarmplay again.",
            error_prefix::MPV_MISSING
        );
        let body = error_body(Lang::Ru, &known);
        assert!(body.contains("Установите его командой:"), "{body}");
        assert!(body.contains("    sudo dnf install mpv\n"), "{body}");
        assert!(!body.contains("Install it with"), "{body}");

        let unknown = format!(
            "{}\n\nInstall the mpv package with your package manager, or run:\n\n    flatpak install flathub io.mpv.Mpv\n\nthen start Swarmplay again.",
            error_prefix::MPV_MISSING
        );
        let body = error_body(Lang::Ru, &unknown);
        assert!(body.contains("через менеджер пакетов"), "{body}");
        assert!(
            body.contains("    flatpak install flathub io.mpv.Mpv\n"),
            "{body}"
        );
    }

    #[test]
    fn register_links_question_mentions_acelive_in_both_languages() {
        let (q_en, accept_en, decline_en) = register_links_question(Lang::En);
        assert!(q_en.contains(".acelive"));
        assert_eq!(accept_en, "Yes, open them in Swarmplay");
        assert_eq!(decline_en, "Not now");

        let (q_ru, accept_ru, decline_ru) = register_links_question(Lang::Ru);
        assert!(q_ru.contains(".acelive"));
        assert_eq!(accept_ru, "Да, открывать в Swarmplay");
        assert_eq!(decline_ru, "Не сейчас");
    }
}
