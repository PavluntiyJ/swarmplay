//! The window readiness handshake against a real `mpv`: a player that answers IPC but whose
//! script has not set `user-data/swarmplay/ready` must read as `NotYet` (not `Unsupported`),
//! become `Ready` once the flag is set, and `wait_for_ready` must stay bounded.
//!
//! mpv runs with `--no-config`, so the Swarmplay script is not loaded and the flag stays unset
//! until the test sets it over IPC: a deterministic stand-in for a script that is still loading.

mod common;

use std::fs;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::player_harness::{find_mpv, send_ipc_json_to};
use swarmplay::player::single_window::{
    Readiness, ipc_endpoint, ipc_server_arg, new_ipc_endpoint, wait_for_ready, window_readiness,
};

struct Mpv(Child);

impl Drop for Mpv {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn unset_flag_is_not_yet_then_ready_and_waiting_is_bounded() {
    let Some(mpv_bin) = find_mpv() else { return };
    let data_dir = common::unique_temp_dir("window-ready");
    fs::create_dir_all(&data_dir).unwrap();
    let endpoint = new_ipc_endpoint(&data_dir, &|_| {}).expect("ipc endpoint");
    assert_eq!(ipc_endpoint(&data_dir), endpoint);

    let child = Command::new(&mpv_bin)
        .args([
            "--no-config",
            "--idle=yes",
            "--force-window=no",
            "--vo=null",
            "--ao=null",
            "--no-terminal",
        ])
        .arg(ipc_server_arg(&endpoint))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start mpv");
    let _mpv = Mpv(child);

    // Wait for the IPC server to answer at all.
    let deadline = Instant::now() + Duration::from_secs(20);
    let first = loop {
        if let Ok(Some(r)) = window_readiness(&endpoint, Duration::from_millis(500)) {
            break r;
        }
        assert!(Instant::now() < deadline, "mpv never answered on IPC");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(first, Readiness::NotYet, "flag unset must be NotYet");

    // Bounded: a window that never becomes ready costs about `max_wait`, not forever.
    let max_wait = Duration::from_millis(400);
    let start = Instant::now();
    assert_eq!(wait_for_ready(&endpoint, max_wait), Some(Readiness::NotYet));
    let waited = start.elapsed();
    assert!(waited >= max_wait, "returned early: {waited:?}");
    assert!(
        waited < Duration::from_secs(5),
        "unbounded wait: {waited:?}"
    );

    send_ipc_json_to(
        &data_dir,
        &serde_json::json!(["set_property", "user-data/swarmplay/ready", true]),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if window_readiness(&endpoint, Duration::from_millis(500)) == Ok(Some(Readiness::Ready)) {
            break;
        }
        assert!(Instant::now() < deadline, "flag never read as Ready");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        wait_for_ready(&endpoint, Duration::from_secs(5)),
        Some(Readiness::Ready)
    );
    let _ = fs::remove_dir_all(&data_dir);
}
