//! Starting Swarmplay without a link: the player window opens and waits for a link; a second
//! start focuses it; a pasted valid link starts playback through the launcher (same path as a
//! browser click); invalid text or a dropped non-link shows an error and the window stays open.
//!
//! Real `swarmplay` + real `mpv` (null outputs) + this executable as a fake `outpace serve`.
//! Pasting is driven through the overlay's `swarmplay-submit-link` script message, which runs
//! the same code as Ctrl+V without touching the user's system clipboard.

mod common;

use std::fs;
use std::time::Duration;

use common::player_harness::{Harness, ID, fake_outpace_serve, find_mpv};

/// Fake `outpace serve` entry point; no other test in this file may contain `serve`.
#[test]
fn serve() {
    fake_outpace_serve();
}

const IDLE_MARKER: &str = "[idle] window is waiting for a link";

fn open_idle_window(name: &str) -> Option<(Harness, usize)> {
    let mpv_bin = find_mpv()?;
    let mut h = Harness::new(name, false, mpv_bin);
    let idx = h.launch_args(&[]);
    assert!(
        h.wait_for_mpv_log(IDLE_MARKER, Duration::from_secs(30)),
        "starting without a link must open the waiting player window\n{}",
        h.diagnostics()
    );
    Some((h, idx))
}

#[test]
fn start_without_link_opens_waiting_window_and_second_start_focuses_it() {
    let Some((mut h, first)) = open_idle_window("idle-open") else {
        return;
    };
    assert!(
        h.is_running(first),
        "waiting window closed\n{}",
        h.diagnostics()
    );
    assert!(
        h.requests().is_empty(),
        "a waiting window must not start the engine\n{}",
        h.diagnostics()
    );
    assert!(
        h.root.join("data").join("first-run-complete").is_file(),
        "portable first run must be recorded once"
    );

    let second = h.launch_args(&[]);
    let status = h.wait_exit(second, Duration::from_secs(15));
    assert!(
        matches!(status, Some(s) if s.success()),
        "second start without a link must focus the open window and exit, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.swarmplay_log().contains("already open"),
        "second start did not detect the open window\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "original window must stay open");
}

#[test]
fn pasted_valid_link_plays_in_the_waiting_window() {
    let Some((mut h, first)) = open_idle_window("idle-paste-valid") else {
        return;
    };
    let link = format!("acestream://{ID}");
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &link,
    ]);

    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "pasted link did not start playback\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_mpv_log("[switch] replacing stream", Duration::from_secs(10)),
        "the waiting window itself must play the link (single-window handoff)\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "window closed after paste\n{}",
        h.diagnostics()
    );
}

#[test]
fn pasted_invalid_text_shows_error_and_window_stays_open() {
    let Some((mut h, first)) = open_idle_window("idle-paste-invalid") else {
        return;
    };
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        "file:///not/a/stream",
    ]);
    assert!(
        h.wait_for_mpv_log("[link] rejected", Duration::from_secs(15)),
        "invalid text must be rejected by the launcher's validation\n{}",
        h.diagnostics()
    );

    // A dropped local file goes through the same check (mpv `loadfile` = drag-and-drop).
    let dropped = std::env::temp_dir().join("swarmplay-dropped-not-a-link.ts");
    fs::write(&dropped, b"x").expect("write dropped file");
    h.send_ipc(&["loadfile", &dropped.to_string_lossy(), "replace"]);
    assert!(
        h.wait_for_mpv_log("[link] intercepted a dropped", Duration::from_secs(15)),
        "dropped item was not intercepted\n{}",
        h.diagnostics()
    );
    std::thread::sleep(Duration::from_secs(3));
    let _ = fs::remove_file(&dropped);

    let rejected = h.mpv_log().matches("[link] rejected").count();
    assert!(
        rejected >= 2,
        "dropped non-link must be rejected too\n{}",
        h.diagnostics()
    );
    assert!(
        h.requests().is_empty(),
        "invalid input must never reach the engine\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "window must stay open after invalid input\n{}",
        h.diagnostics()
    );
}

/// Audit F-09: with Flatpak `io.mpv.Mpv`, a pasted link is checked and opened by the launcher
/// on the host (launcher bridge over mpv IPC), never by a launcher started inside the sandbox.
#[cfg(target_os = "linux")]
#[test]
fn flatpak_paste_runs_the_launcher_on_the_host() {
    let Some(mut h) = Harness::new_flatpak("idle-flatpak-paste", false) else {
        return;
    };
    let first = h.launch_args(&[]);
    assert!(
        h.wait_for_mpv_log(IDLE_MARKER, Duration::from_secs(60)),
        "Flatpak waiting window did not open\n{}",
        h.diagnostics()
    );
    let link = format!("acestream://{ID}");
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &link,
    ]);
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(60)),
        "pasted link did not start playback in the Flatpak window\n{}",
        h.diagnostics()
    );
    let log = h.swarmplay_log();
    assert!(
        log.contains("Player action on the host: run --check-link")
            && log.contains("Player action on the host: detach acestream://"),
        "paste did not go through the launcher bridge\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after paste");
}

/// A bare id copied from a web page (with invisible spacing) and a local engine playback URL
/// (`http://127.0.0.1:<port>/ace/getstream?id=...`) both play like a stream link.
#[test]
fn pasted_bare_id_and_local_engine_url_play() {
    let Some((mut h, first)) = open_idle_window("idle-paste-forms") else {
        return;
    };
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &format!("\u{a0}{ID}\u{200b}"),
    ]);
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "pasted bare id did not start playback\n{}",
        h.diagnostics()
    );
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &format!("http://127.0.0.1:6878/ace/getstream?infohash={ID}&pid=1"),
    ]);
    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(30)
        ),
        "pasted local engine URL did not switch the stream\n{}",
        h.diagnostics()
    );
    assert!(
        !h.mpv_log().contains("[link] rejected"),
        "{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after paste");
}

/// Fills mpv's `clipboard/text` over IPC and triggers the "Paste link" menu action
/// (`swarmplay-menu paste-link`), which is what the idle button and the menu item run.
/// Note: this writes the real system clipboard of the test machine, so every clipboard check
/// lives in ONE test (parallel tests would race on the shared clipboard), and
/// [`ClipboardRestore`] puts the previous text back afterwards.
#[cfg(windows)]
fn paste_from_clipboard(h: &Harness, text: &str) {
    h.send_ipc(&["set_property", "clipboard/text", text]);
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-menu",
        "paste-link",
    ]);
}

/// Restores the clipboard text that was there before the test (also when the test panics), so
/// `cargo test` does not leave a developer's clipboard overwritten.
#[cfg(windows)]
struct ClipboardRestore {
    data_dir: std::path::PathBuf,
    previous: Option<String>,
}

#[cfg(windows)]
impl Drop for ClipboardRestore {
    fn drop(&mut self) {
        if let Some(text) = self.previous.take() {
            common::player_harness::send_ipc_to(
                &self.data_dir,
                &["set_property", "clipboard/text", &text],
            );
        }
    }
}

// Windows only: mpv writes the OS clipboard there. Headless Linux CI has no clipboard backend,
// so the same check would not be deterministic.
#[cfg(windows)]
#[test]
fn menu_paste_link_uses_the_clipboard() {
    let Some((mut h, first)) = open_idle_window("idle-menu-paste") else {
        return;
    };
    // Declared after `h`, so it is dropped first, while the player window still runs.
    let _restore = ClipboardRestore {
        data_dir: h.root.join("data"),
        previous: h.get_string_property("clipboard/text", Duration::from_secs(5)),
    };

    // Invalid clipboard text: rejected by the launcher, nothing reaches the engine, the
    // window stays open and waits for another link.
    paste_from_clipboard(&h, "file:///not/a/stream");
    assert!(
        h.wait_for_mpv_log("[link] rejected", Duration::from_secs(15)),
        "invalid clipboard text must be rejected by the launcher\n{}",
        h.diagnostics()
    );
    assert!(
        h.requests().is_empty(),
        "invalid input must never reach the engine\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window must stay open");

    // Valid link: the waiting window itself starts playing it (same path as Ctrl+V).
    let link = format!("acestream://{ID}");
    paste_from_clipboard(&h, &link);
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "menu paste did not start playback\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_mpv_log("[switch] replacing stream", Duration::from_secs(10)),
        "the waiting window itself must play the link\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after paste");
}

/// Regression: a link pasted into the waiting window starts the engine supervisor from a
/// launcher that mpv itself ran. Once the window is closed, the window's launcher must exit
/// (no inherited copy of mpv's output pipes may keep it waiting) and the shared engine must
/// stop after its grace period.
#[test]
fn closing_window_after_paste_ends_launcher_and_engine() {
    let Some((mut h, first)) = open_idle_window("idle-paste-close") else {
        return;
    };
    let link = format!("acestream://{ID}");
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &link,
    ]);
    assert!(
        h.wait_for_mpv_log("[switch] replacing stream", Duration::from_secs(30)),
        "pasted link did not reach the waiting window\n{}",
        h.diagnostics()
    );
    let logs = h.root.join("data").join("logs");
    assert!(
        fs::read_to_string(logs.join("supervisor.log")).is_ok_and(|l| !l.is_empty()),
        "the pasted link must start the engine supervisor\n{}",
        h.diagnostics()
    );

    h.send_ipc(&["quit"]);
    let status = h.wait_exit(first, Duration::from_secs(20));
    assert!(
        matches!(status, Some(s) if s.success()),
        "the window's launcher must exit after mpv quits, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.swarmplay_log().contains("mpv exited with status"),
        "launcher did not finish the window\n{}",
        h.diagnostics()
    );

    // SWARMPLAY_GRACE_SECS=0: the supervisor stops the engine once no session is left.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut stopped = false;
    while std::time::Instant::now() < deadline {
        let supervisor = fs::read_to_string(logs.join("supervisor.log")).unwrap_or_default();
        if supervisor.contains("stopping Outpace") {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        stopped,
        "the engine must stop once the window is closed\n{}",
        h.diagnostics()
    );
}
