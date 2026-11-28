//! Volume and mute are remembered between launches: `swarmplay_status.lua` writes
//! `<data_dir>/player-audio.txt`, and the next launcher start passes the validated values to mpv
//! on the command line (`--volume=`, `--mute=`), so they apply before any audio plays.
//!
//! Real `swarmplay` + real `mpv` (null outputs) + this executable as a fake `outpace serve`.

mod common;

use std::fs;
use std::time::{Duration, Instant};

use common::player_harness::{Harness, ID, fake_outpace_serve, find_mpv};

/// Fake `outpace serve` entry point; no other test in this file may contain `serve`.
#[test]
fn serve() {
    fake_outpace_serve();
}

const IDLE_MARKER: &str = "[idle] window is waiting for a link";
const TIMEOUT: Duration = Duration::from_secs(10);

fn state_path(h: &Harness) -> std::path::PathBuf {
    h.root.join("data").join("player-audio.txt")
}

fn wait_for_state(h: &Harness, expected: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if fs::read_to_string(state_path(h)).is_ok_and(|text| text == expected) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Starts a window (waiting for a link, or playing `link`) and waits until it answers on IPC.
fn open_window(h: &mut Harness, link: Option<&str>) -> usize {
    // The IPC endpoint is looked up once per request, so wait for this launch's own record
    // (Windows pipe name); a stale one from the previous window would point nowhere.
    let record = h.root.join("data").join("window-ipc.txt");
    let _ = fs::remove_file(&record);
    let idx = match link {
        Some(link) => h.launch(link),
        None => h.launch_args(&[]),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while cfg!(windows) && !record.is_file() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        h.get_property("volume", Duration::from_secs(30)).is_some(),
        "player did not answer on IPC\n{}",
        h.diagnostics()
    );
    if link.is_none() {
        assert!(
            h.wait_for_mpv_log(IDLE_MARKER, Duration::from_secs(30)),
            "{}",
            h.diagnostics()
        );
    }
    idx
}

fn volume(h: &Harness) -> Option<f64> {
    h.get_property("volume", TIMEOUT)?.as_f64()
}

fn muted(h: &Harness) -> Option<bool> {
    h.get_property("mute", TIMEOUT)?.as_bool()
}

fn close_window(h: &mut Harness, idx: usize) {
    h.send_ipc(&["quit"]);
    assert!(
        h.wait_exit(idx, Duration::from_secs(20)).is_some(),
        "launcher must exit after the player quits\n{}",
        h.diagnostics()
    );
}

fn remembers_across_launches(name: &str, link: Option<&str>) {
    let Some(mpv_bin) = find_mpv() else {
        return;
    };
    let mut h = Harness::new(name, false, mpv_bin);
    h.set_env("SWARMPLAY_DEBUG", "1");

    // First run: no file, today's defaults, nothing restored.
    let first = open_window(&mut h, link);
    assert_eq!(volume(&h), Some(100.0), "{}", h.diagnostics());
    assert_eq!(muted(&h), Some(false));
    assert!(!state_path(&h).exists(), "nothing is saved before a change");
    assert!(!h.swarmplay_log().contains("--volume="));

    h.send_ipc(&["set_property", "volume", "25"]);
    h.send_ipc(&["set_property", "mute", "yes"]);
    assert!(
        wait_for_state(&h, "volume=25.00\nmute=yes\n"),
        "state file not written: {:?}\n{}",
        fs::read_to_string(state_path(&h)),
        h.diagnostics()
    );
    close_window(&mut h, first);

    // Second launch with the same data dir: restored from the first audio frame on.
    let second = open_window(&mut h, link);
    assert_eq!(volume(&h), Some(25.0), "{}", h.diagnostics());
    assert_eq!(muted(&h), Some(true), "{}", h.diagnostics());
    let log = h.swarmplay_log();
    let args_line = log
        .lines()
        .rev()
        .find(|l| l.contains("mpv args:"))
        .expect("launcher logs the mpv args in debug mode");
    let volume_pos = args_line.find("--volume=25").expect("--volume on mpv args");
    assert!(args_line.contains("--mute=yes"), "{args_line}");
    let separator = args_line.find(" -- ").unwrap_or(args_line.len());
    assert!(volume_pos < separator, "restored before `--`: {args_line}");

    // Changing it back is remembered too (shutdown writes pending changes immediately).
    h.send_ipc(&["set_property", "mute", "no"]);
    close_window(&mut h, second);
    assert_eq!(
        fs::read_to_string(state_path(&h)).as_deref().ok(),
        Some("volume=25.00\nmute=no\n"),
        "{}",
        h.diagnostics()
    );
}

#[test]
fn idle_window_restores_volume_and_mute_on_next_launch() {
    remembers_across_launches("audio-idle", None);
}

#[test]
fn link_window_restores_volume_and_mute_on_next_launch() {
    let link = format!("acestream://{ID}");
    remembers_across_launches("audio-link", Some(&link));
}

#[test]
fn corrupt_or_out_of_range_state_falls_back_or_clamps() {
    let Some(mpv_bin) = find_mpv() else {
        return;
    };
    let mut h = Harness::new("audio-corrupt", false, mpv_bin);
    fs::create_dir_all(h.root.join("data")).unwrap();

    fs::write(state_path(&h), "volume=NaN\nmute=perhaps\n\u{0}garbage").unwrap();
    let idx = open_window(&mut h, None);
    assert_eq!(volume(&h), Some(100.0), "{}", h.diagnostics());
    assert_eq!(muted(&h), Some(false));
    close_window(&mut h, idx);

    fs::write(state_path(&h), "volume=9000\nmute=no\n").unwrap();
    let idx = open_window(&mut h, None);
    assert_eq!(volume(&h), Some(150.0), "{}", h.diagnostics());
    close_window(&mut h, idx);
}
