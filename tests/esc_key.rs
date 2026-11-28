//! Esc never quits the player: it leaves fullscreen, or stops the shown stream and returns the
//! same window to the waiting screen, or (on the waiting screen) does nothing.
//!
//! Real `swarmplay` launcher + real `mpv` (null outputs) + this executable as a fake
//! `outpace serve`. The key is sent as `keypress ESC` over mpv's JSON IPC, which goes through
//! the same input.conf binding as a real key press.

mod common;

use std::thread;
use std::time::{Duration, Instant};

use common::player_harness::{Harness, ID, fake_outpace_serve, find_mpv};

/// Fake `outpace serve` entry point; no other test in this file may contain `serve`.
#[test]
fn serve() {
    fake_outpace_serve();
}

const IDLE_MARKER: &str = "[idle] window is waiting for a link";
const STOPPED_MARKER: &str = "[idle] stream stopped; window is waiting for a link";

fn press_esc(h: &Harness) {
    h.send_ipc(&["keypress", "ESC"]);
}

fn count(h: &Harness, line: &str) -> usize {
    h.requests().iter().filter(|l| *l == line).count()
}

fn wait_for_property(h: &Harness, name: &str, want: serde_json::Value, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if h.get_property(name, Duration::from_secs(2)).as_ref() == Some(&want) {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn esc_stops_the_stream_and_returns_to_the_waiting_screen() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("esc-returns-to-idle", false, mpv_bin);
    let get_line = format!("GET /streams/ace/{ID}");
    let delete_line = format!("DELETE /streams/ace/{ID}");

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&get_line, Duration::from_secs(30)),
        "window never requested its stream\n{}",
        h.diagnostics()
    );
    // The window script must know the stream: it asks the launcher to close this session.
    let published =
        h.get_string_property("user-data/swarmplay/stream_url", Duration::from_secs(10));
    assert!(
        published.is_some_and(|url| url.ends_with(ID)),
        "the window script did not publish its stream\n{}",
        h.diagnostics()
    );
    assert!(!h.has_request(&delete_line), "session closed too early");

    press_esc(&h);
    assert!(
        h.wait_for_mpv_log(STOPPED_MARKER, Duration::from_secs(10)),
        "Esc did not return the window to the waiting screen\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(&delete_line, Duration::from_secs(10)),
        "the stream's engine session was not closed\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "Esc must not close the window\n{}",
        h.diagnostics()
    );

    // The drop logic must not treat the stop as a lost stream: no reopen, no new status poll
    // (the retry interval is 4 s, so 6 s covers more than one attempt).
    // (The fake engine's stream is unplayable, so reconnects may precede Esc; none may follow.)
    let before = h.requests().len();
    let reconnects = h.mpv_log().matches("[reconnect]").count();
    thread::sleep(Duration::from_secs(6));
    let after = h.requests();
    assert_eq!(
        after.len(),
        before,
        "requests after Esc: {:?}\n{}",
        &after[before.min(after.len())..],
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after Esc");
    assert_eq!(
        h.mpv_log().matches("[reconnect]").count(),
        reconnects,
        "stopping must not start the reconnect logic\n{}",
        h.diagnostics()
    );

    // A second Esc on the waiting screen changes nothing.
    press_esc(&h);
    thread::sleep(Duration::from_secs(1));
    assert!(h.is_running(first), "Esc closed the waiting window");
    assert_eq!(h.mpv_log().matches(STOPPED_MARKER).count(), 1);
    assert_eq!(count(&h, &delete_line), 1);

    // The same window plays the next link, exactly like a window opened without a link.
    let gets = count(&h, &get_line);
    let link = format!("acestream://{ID}");
    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &link,
    ]);
    assert!(
        h.wait_for_mpv_log("[switch] replacing stream", Duration::from_secs(30)),
        "the same window must play the next link\n{}",
        h.diagnostics()
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while count(&h, &get_line) <= gets && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        count(&h, &get_line) > gets,
        "the pasted link did not start playback\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after paste");
    // Nothing is left to close from the first stream, so the new session survives.
    assert_eq!(count(&h, &delete_line), 1, "{}", h.diagnostics());
}

#[test]
fn esc_on_the_waiting_screen_does_nothing() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("esc-idle-noop", false, mpv_bin);
    let first = h.launch_args(&[]);
    assert!(
        h.wait_for_mpv_log(IDLE_MARKER, Duration::from_secs(30)),
        "starting without a link must open the waiting window\n{}",
        h.diagnostics()
    );
    press_esc(&h);
    press_esc(&h);
    thread::sleep(Duration::from_secs(2));
    assert!(
        h.is_running(first),
        "Esc closed the waiting window\n{}",
        h.diagnostics()
    );
    assert!(
        h.get_property("pid", Duration::from_secs(5)).is_some(),
        "the player no longer answers\n{}",
        h.diagnostics()
    );
    assert!(!h.mpv_log().contains(STOPPED_MARKER));
    assert!(h.requests().is_empty(), "{}", h.diagnostics());
}

/// Fullscreen is set as a plain mpv property (`vo=null` has no real window, so this checks the
/// binding's logic, not the window manager): Esc leaves fullscreen and nothing else happens.
#[test]
fn esc_in_fullscreen_only_leaves_fullscreen() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("esc-fullscreen", false, mpv_bin);
    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "window never requested its stream\n{}",
        h.diagnostics()
    );

    h.send_ipc(&["set_property", "fullscreen", "yes"]);
    assert!(
        wait_for_property(
            &h,
            "fullscreen",
            serde_json::Value::Bool(true),
            Duration::from_secs(10)
        ),
        "could not enter fullscreen over IPC\n{}",
        h.diagnostics()
    );

    press_esc(&h);
    assert!(
        wait_for_property(
            &h,
            "fullscreen",
            serde_json::Value::Bool(false),
            Duration::from_secs(10)
        ),
        "Esc did not leave fullscreen\n{}",
        h.diagnostics()
    );
    thread::sleep(Duration::from_secs(2));
    assert!(h.is_running(first), "Esc in fullscreen closed the window");
    assert!(
        !h.mpv_log().contains(STOPPED_MARKER),
        "Esc in fullscreen must not stop the stream\n{}",
        h.diagnostics()
    );
    assert!(
        !h.has_request(&format!("DELETE /streams/ace/{ID}")),
        "Esc in fullscreen must not close the session\n{}",
        h.diagnostics()
    );

    // The next Esc, now windowed, steps back to the waiting screen.
    press_esc(&h);
    assert!(
        h.wait_for_mpv_log(STOPPED_MARKER, Duration::from_secs(10)),
        "second Esc did not return to the waiting screen\n{}",
        h.diagnostics()
    );
    assert!(h.is_running(first), "window closed after the second Esc");
}
