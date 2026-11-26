//! Native message dialogs with headless suppression for CI and automated tests.

use std::env;

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use crate::APP_NAME;
use crate::input::mask_sensitive;

/// Action chosen by the user from the interactive first-run dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstRunAction {
    Register,
    Unregister,
    OpenDocs,
    OpenReleases,
    Close,
}

/// Returns `true` when `SWARMPLAY_NO_DIALOGS` disables GUI prompts.
pub fn dialogs_suppressed() -> bool {
    dialogs_suppressed_with(|key| env::var(key).ok())
}

fn dialogs_suppressed_with<F>(get_env: F) -> bool
where
    F: FnOnce(&str) -> Option<String>,
{
    get_env("SWARMPLAY_NO_DIALOGS").is_some_and(|raw| {
        let trimmed = raw.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
    })
}

/// Displays a native error dialog (or logs to stderr when dialogs are suppressed).
pub fn show_error(title: &str, body: &str) {
    if dialogs_suppressed() {
        eprintln!("[ERROR] {title}: {}", mask_sensitive(body));
        return;
    }

    let _ = MessageDialog::new()
        .set_level(MessageLevel::Error)
        .set_title(title)
        .set_description(body)
        .set_buttons(MessageButtons::Ok)
        .show();
}

/// Displays a native informational dialog (or logs to stderr when dialogs are suppressed).
pub fn show_info(title: &str, body: &str) {
    if dialogs_suppressed() {
        eprintln!("[INFO] {title}: {}", mask_sensitive(body));
        return;
    }

    let _ = MessageDialog::new()
        .set_level(MessageLevel::Info)
        .set_title(title)
        .set_description(body)
        .set_buttons(MessageButtons::Ok)
        .show();
}

/// Prompts the user with a Yes/No confirmation dialog (`false` when suppressed).
pub fn confirm_yes_no(title: &str, body: &str) -> bool {
    if dialogs_suppressed() {
        eprintln!("[CONFIRM] {title}: {}", mask_sensitive(body));
        return false;
    }

    matches!(
        MessageDialog::new()
            .set_level(MessageLevel::Info)
            .set_title(title)
            .set_description(body)
            .set_buttons(MessageButtons::YesNo)
            .show(),
        MessageDialogResult::Yes | MessageDialogResult::Ok
    )
}

/// Prompts the user to retry a failed operation (`false` when suppressed).
pub fn ask_retry(title: &str, body: &str) -> bool {
    if dialogs_suppressed() {
        eprintln!("[RETRY] {title}: {}", mask_sensitive(body));
        return false;
    }

    let prompt = format!("{body}\n\nSelect OK to retry, or Cancel to abort.");
    matches!(
        MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title(title)
            .set_description(prompt)
            .set_buttons(MessageButtons::OkCancel)
            .show(),
        MessageDialogResult::Ok | MessageDialogResult::Yes
    )
}

/// Displays the interactive first-run / settings dialog when launched without a link.
pub fn show_first_run_dialog(already_registered: bool) -> FirstRunAction {
    if dialogs_suppressed() {
        return FirstRunAction::Close;
    }

    if already_registered {
        let body = format!(
            "{APP_NAME} is currently registered to handle acestream:// links for this user.\n\n\
             Yes: Unregister acestream:// protocol handler\n\
             No: Open releases page in browser\n\
             Cancel: Close"
        );
        match MessageDialog::new()
            .set_level(MessageLevel::Info)
            .set_title(APP_NAME)
            .set_description(body)
            .set_buttons(MessageButtons::YesNoCancel)
            .show()
        {
            MessageDialogResult::Yes => FirstRunAction::Unregister,
            MessageDialogResult::No => FirstRunAction::OpenReleases,
            _ => FirstRunAction::Close,
        }
    } else {
        let body = format!(
            "{APP_NAME} opens public acestream:// links in mpv using a local Outpace engine.\n\n\
             Yes: Register acestream:// protocol handler for this user\n\
             No: Open project documentation in browser\n\
             Cancel: Close"
        );
        match MessageDialog::new()
            .set_level(MessageLevel::Info)
            .set_title(APP_NAME)
            .set_description(body)
            .set_buttons(MessageButtons::YesNoCancel)
            .show()
        {
            MessageDialogResult::Yes => FirstRunAction::Register,
            MessageDialogResult::No => FirstRunAction::OpenDocs,
            _ => FirstRunAction::Close,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppressed_flag_parses_truthy_values() {
        assert!(dialogs_suppressed_with(|_| Some("1".to_owned())));
        assert!(dialogs_suppressed_with(|_| Some("true".to_owned())));
        assert!(dialogs_suppressed_with(|_| Some(" TRUE ".to_owned())));
        assert!(!dialogs_suppressed_with(|_| Some("0".to_owned())));
        assert!(!dialogs_suppressed_with(|_| None));
    }
}
