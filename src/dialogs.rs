//! Native message dialogs with headless suppression for CI and automated tests.
//!
//! Every question uses buttons that say what they do ("Yes, open links in Swarmplay" /
//! "Not now", "Retry download" / "Cancel"); there are no generic Yes/No/Cancel prompts.
//!
//! - Windows: `rfd` message boxes. Custom labels need Common Controls v6, which `build.rs`
//!   declares in the exe manifest.
//! - Linux and other Unix desktops: `zenity` or `kdialog` (KDE first on KDE Plasma), run
//!   directly as a process with an argument list, never through a shell. Without a display or
//!   either tool the message goes to stderr and [`ask_answer`] reports [`Answer::NoDialog`].

use std::env;

use crate::input::mask_sensitive;

/// Outcome of a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Accepted,
    Declined,
    /// No dialog could be shown (no display, or no dialog tool installed).
    NoDialog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Info,
    Error,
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

/// Displays a native error dialog (or writes to stderr when no dialog can be shown).
pub fn show_error(title: &str, body: &str) {
    show_message(Level::Error, "ERROR", title, body);
}

/// Displays a native informational dialog (or writes to stderr when no dialog can be shown).
pub fn show_info(title: &str, body: &str) {
    show_message(Level::Info, "INFO", title, body);
}

fn show_message(level: Level, tag: &str, title: &str, body: &str) {
    if dialogs_suppressed() || !backend::message(level, title, body) {
        eprintln!("[{tag}] {title}: {}", mask_sensitive(body));
    }
}

/// Asks a question whose two buttons describe their action (`accept_label` / `decline_label`).
/// Returns `true` only when the user picks `accept_label`.
pub fn ask(title: &str, body: &str, accept_label: &str, decline_label: &str) -> bool {
    ask_answer(title, body, accept_label, decline_label) == Answer::Accepted
}

/// Like [`ask`], but tells a declined question apart from one that could not be shown.
/// Dialogs turned off on purpose (`SWARMPLAY_NO_DIALOGS`) count as declined.
pub fn ask_answer(title: &str, body: &str, accept_label: &str, decline_label: &str) -> Answer {
    if dialogs_suppressed() {
        eprintln!(
            "[ASK] {title}: {} [{accept_label} / {decline_label}] -> {decline_label}",
            mask_sensitive(body)
        );
        return Answer::Declined;
    }
    let answer = backend::question(title, body, accept_label, decline_label);
    if answer == Answer::NoDialog {
        eprintln!(
            "[ASK] {title}: {} [{accept_label} / {decline_label}] -> no dialog shown",
            mask_sensitive(body)
        );
    }
    answer
}

/// Prompts the user to retry a failed operation (`false` when no dialog can be shown).
pub fn ask_retry(title: &str, body: &str, retry_label: &str) -> bool {
    ask(title, body, retry_label, "Cancel")
}

#[cfg(windows)]
mod backend {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

    use super::{Answer, Level};

    pub fn message(level: Level, title: &str, body: &str) -> bool {
        let level = match level {
            Level::Info => MessageLevel::Info,
            Level::Error => MessageLevel::Error,
        };
        let _ = MessageDialog::new()
            .set_level(level)
            .set_title(title)
            .set_description(body)
            .set_buttons(MessageButtons::OkCustom("Close".to_owned()))
            .show();
        true
    }

    pub fn question(title: &str, body: &str, accept_label: &str, decline_label: &str) -> Answer {
        let result = MessageDialog::new()
            .set_level(MessageLevel::Info)
            .set_title(title)
            .set_description(body)
            .set_buttons(MessageButtons::OkCancelCustom(
                accept_label.to_owned(),
                decline_label.to_owned(),
            ))
            .show();
        if is_accept(&result, accept_label) {
            Answer::Accepted
        } else {
            Answer::Declined
        }
    }

    pub(super) fn is_accept(result: &MessageDialogResult, accept_label: &str) -> bool {
        match result {
            MessageDialogResult::Custom(label) => label == accept_label,
            // Backends without custom-label support fall back to OK/Cancel.
            MessageDialogResult::Ok | MessageDialogResult::Yes => true,
            _ => false,
        }
    }
}

#[cfg(not(windows))]
mod backend {
    use std::env;
    use std::process::{Command, Stdio};

    use super::{Answer, Level};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Tool {
        Zenity,
        Kdialog,
    }

    impl Tool {
        fn program(self) -> &'static str {
            match self {
                Self::Zenity => "zenity",
                Self::Kdialog => "kdialog",
            }
        }
    }

    pub(super) enum Request<'a> {
        Message(Level),
        Question { accept: &'a str, decline: &'a str },
    }

    /// Dialog tools in the order to try: `kdialog` first on KDE, `zenity` first elsewhere.
    pub(super) fn tool_order(current_desktop: Option<&str>) -> [Tool; 2] {
        let kde = current_desktop
            .is_some_and(|desktops| desktops.split(':').any(|d| d.eq_ignore_ascii_case("kde")));
        if kde {
            [Tool::Kdialog, Tool::Zenity]
        } else {
            [Tool::Zenity, Tool::Kdialog]
        }
    }

    /// Arguments for `tool` (title and texts are separate arguments; no shell is involved).
    pub(super) fn tool_args(tool: Tool, title: &str, body: &str, request: &Request) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        let mut push = |items: &[&str]| args.extend(items.iter().map(|s| (*s).to_owned()));
        match tool {
            Tool::Zenity => {
                match request {
                    Request::Message(Level::Error) => push(&["--error"]),
                    Request::Message(Level::Info) => push(&["--info"]),
                    Request::Question { accept, decline } => push(&[
                        "--question",
                        "--ok-label",
                        accept,
                        "--cancel-label",
                        decline,
                    ]),
                }
                if matches!(request, Request::Message(_)) {
                    push(&["--ok-label", "Close"]);
                }
                // `--no-markup`: the text is shown as is, never parsed as Pango markup.
                push(&[
                    "--title",
                    title,
                    "--text",
                    body,
                    "--no-markup",
                    "--width=420",
                ]);
            }
            Tool::Kdialog => {
                push(&["--title", title]);
                match request {
                    Request::Message(Level::Error) => push(&["--error", body]),
                    Request::Message(Level::Info) => push(&["--msgbox", body]),
                    Request::Question { accept, decline } => push(&[
                        "--yesno",
                        body,
                        "--yes-label",
                        accept,
                        "--no-label",
                        decline,
                    ]),
                }
            }
        }
        args
    }

    fn has_display() -> bool {
        ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|key| env::var_os(key).is_some_and(|v| !v.is_empty()))
    }

    /// Runs the first available tool. `Some(exit code)` when one ran, `None` when none could.
    fn run(title: &str, body: &str, request: &Request) -> Option<i32> {
        if !has_display() {
            return None;
        }
        let desktop = env::var("XDG_CURRENT_DESKTOP").ok();
        for tool in tool_order(desktop.as_deref()) {
            let status = Command::new(tool.program())
                .args(tool_args(tool, title, body, request))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                // 0 = OK / accept, 1 = cancel / decline or the window was closed. Anything
                // else (no display connection, crash) counts as "this tool did not work".
                Ok(status) if matches!(status.code(), Some(0 | 1)) => return status.code(),
                _ => continue,
            }
        }
        None
    }

    pub fn message(level: Level, title: &str, body: &str) -> bool {
        run(title, body, &Request::Message(level)).is_some()
    }

    pub fn question(title: &str, body: &str, accept_label: &str, decline_label: &str) -> Answer {
        let request = Request::Question {
            accept: accept_label,
            decline: decline_label,
        };
        match run(title, body, &request) {
            Some(0) => Answer::Accepted,
            Some(_) => Answer::Declined,
            None => Answer::NoDialog,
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

    #[cfg(windows)]
    #[test]
    fn only_the_accept_button_counts_as_yes() {
        use rfd::MessageDialogResult;
        let accept = "Yes, open links in Swarmplay";
        assert!(backend::is_accept(
            &MessageDialogResult::Custom(accept.to_owned()),
            accept
        ));
        assert!(!backend::is_accept(
            &MessageDialogResult::Custom("Not now".to_owned()),
            accept
        ));
        assert!(!backend::is_accept(&MessageDialogResult::Cancel, accept));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_tools_get_plain_text_arguments() {
        use backend::{Request, Tool, tool_args, tool_order};

        assert_eq!(tool_order(Some("KDE")), [Tool::Kdialog, Tool::Zenity]);
        assert_eq!(
            tool_order(Some("ubuntu:GNOME")),
            [Tool::Zenity, Tool::Kdialog]
        );
        assert_eq!(tool_order(None), [Tool::Zenity, Tool::Kdialog]);

        let body = "<b>not markup</b> & $(not a command)";
        let ask = Request::Question {
            accept: "Yes, open links in Swarmplay",
            decline: "Not now",
        };
        let zenity = tool_args(Tool::Zenity, "Swarmplay", body, &ask);
        assert_eq!(
            zenity,
            [
                "--question",
                "--ok-label",
                "Yes, open links in Swarmplay",
                "--cancel-label",
                "Not now",
                "--title",
                "Swarmplay",
                "--text",
                body,
                "--no-markup",
                "--width=420"
            ]
        );
        let kdialog = tool_args(Tool::Kdialog, "Swarmplay", body, &ask);
        assert_eq!(
            kdialog,
            [
                "--title",
                "Swarmplay",
                "--yesno",
                body,
                "--yes-label",
                "Yes, open links in Swarmplay",
                "--no-label",
                "Not now"
            ]
        );
        let error = tool_args(Tool::Zenity, "T", "B", &Request::Message(Level::Error));
        assert_eq!(error[..3], ["--error", "--ok-label", "Close"]);
    }
}
