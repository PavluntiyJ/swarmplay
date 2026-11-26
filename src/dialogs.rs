//! Native message dialogs with headless suppression for CI and automated tests.
//!
//! Every question uses buttons that say what they do ("Yes, open links in Swarmplay" /
//! "Not now", "Retry download" / "Cancel"); there are no generic Yes/No/Cancel prompts.
//! Custom labels need Common Controls v6, which `build.rs` declares in the exe manifest.

use std::env;

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use crate::input::mask_sensitive;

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
        .set_buttons(MessageButtons::OkCustom("Close".to_owned()))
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
        .set_buttons(MessageButtons::OkCustom("Close".to_owned()))
        .show();
}

/// Asks a question whose two buttons describe their action (`accept_label` / `decline_label`).
/// Returns `true` only when the user picks `accept_label`; `false` when suppressed or closed.
pub fn ask(title: &str, body: &str, accept_label: &str, decline_label: &str) -> bool {
    if dialogs_suppressed() {
        eprintln!(
            "[ASK] {title}: {} [{accept_label} / {decline_label}] -> {decline_label}",
            mask_sensitive(body)
        );
        return false;
    }

    let result = MessageDialog::new()
        .set_level(MessageLevel::Info)
        .set_title(title)
        .set_description(body)
        .set_buttons(MessageButtons::OkCancelCustom(
            accept_label.to_owned(),
            decline_label.to_owned(),
        ))
        .show();
    is_accept(&result, accept_label)
}

fn is_accept(result: &MessageDialogResult, accept_label: &str) -> bool {
    match result {
        MessageDialogResult::Custom(label) => label == accept_label,
        // Backends without custom-label support fall back to OK/Cancel.
        MessageDialogResult::Ok | MessageDialogResult::Yes => true,
        _ => false,
    }
}

/// Prompts the user to retry a failed operation (`false` when suppressed).
pub fn ask_retry(title: &str, body: &str, retry_label: &str) -> bool {
    ask(title, body, retry_label, "Cancel")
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

    #[test]
    fn only_the_accept_button_counts_as_yes() {
        let accept = "Yes, open links in Swarmplay";
        assert!(is_accept(
            &MessageDialogResult::Custom(accept.to_owned()),
            accept
        ));
        assert!(!is_accept(
            &MessageDialogResult::Custom("Not now".to_owned()),
            accept
        ));
        assert!(!is_accept(&MessageDialogResult::Cancel, accept));
    }
}
