//! End-to-end single-window / multi-window tests: real `swarmplay` launcher binary, real `mpv`
//! (null video/audio outputs), and this test executable acting as a fake `outpace serve`.

mod common;

use std::thread;
use std::time::Duration;

use common::player_harness::{Harness, ID, fake_outpace_serve, find_mpv};

/// Fake `outpace serve` entry point; no other test in this file may contain `serve`.
#[test]
fn serve() {
    fake_outpace_serve();
}

#[test]
fn second_link_replaces_stream_in_existing_window_and_closes_previous_session() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("single-window", false, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "first window never requested its stream\n{}",
        h.diagnostics()
    );

    let second = h.launch(&format!("acestream:?infohash={ID}"));
    let status = h.wait_exit(second, Duration::from_secs(20));
    assert!(
        matches!(status, Some(s) if s.success()),
        "second launcher should hand off and exit successfully, got {status:?}\n{}",
        h.diagnostics()
    );

    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(10)
        ),
        "existing window did not switch to the new stream\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(&format!("DELETE /streams/ace/{ID}"), Duration::from_secs(5)),
        "previous engine session was not closed\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "the original window must keep playing\n{}",
        h.diagnostics()
    );
    assert!(
        h.mpv_log().contains("[switch] replacing stream"),
        "Lua overlay did not handle the switch\n{}",
        h.diagnostics()
    );
}

#[test]
fn multi_window_mode_opens_a_second_player_window() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("multi-window", true, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "first window never requested its stream\n{}",
        h.diagnostics()
    );
    let second = h.launch(&format!("acestream:?infohash={ID}"));
    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(20)
        ),
        "second window never requested its stream\n{}",
        h.diagnostics()
    );

    thread::sleep(Duration::from_secs(2));
    assert!(
        h.is_running(first) && h.is_running(second),
        "both launchers (each owning one mpv window) must stay open\n{}",
        h.diagnostics()
    );
    assert!(
        !h.requests().iter().any(|l| l.starts_with("DELETE ")),
        "multi-window mode must not close other sessions\n{}",
        h.diagnostics()
    );
}
