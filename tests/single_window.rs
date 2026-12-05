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

/// Two links opened at the same moment with no window open must end up in one window
/// (window.lock), not two players fighting over the IPC socket.
#[test]
fn simultaneous_cold_start_links_share_one_window() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("cold-start-race", false, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    let second = h.launch(&format!("acestream:?infohash={ID}"));

    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    let mut exited = None;
    while exited.is_none() && std::time::Instant::now() < deadline {
        for idx in [first, second] {
            if !h.is_running(idx) {
                exited = Some(idx);
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    let exited = exited.unwrap_or_else(|| {
        panic!(
            "neither launcher handed off; two windows are open\n{}",
            h.diagnostics()
        )
    });
    let status = h.wait_exit(exited, Duration::from_secs(1));
    assert!(
        matches!(status, Some(s) if s.success()),
        "the launcher that found the window should hand off and exit, got {status:?}\n{}",
        h.diagnostics()
    );
    let other = if exited == first { second } else { first };
    thread::sleep(Duration::from_secs(1));
    assert!(
        h.is_running(other),
        "the window owner must keep running\n{}",
        h.diagnostics()
    );
}

/// A link handed over right after the window started must not be lost: mpv serves IPC before
/// the player script has registered its handlers, so the window publishes
/// `user-data/swarmplay/ready` and launchers wait for it before sending the switch.
#[test]
fn link_handed_to_a_just_started_window_is_not_dropped() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("ready-handshake", false, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    let second = h.launch(&format!("acestream:?infohash={ID}"));

    // Both links must reach the window, whichever launcher won the race for window.lock. A
    // link reached it when mpv opened the stream (`GET`) or when the window was still holding
    // it as its current session as the other link replaced it (the handoff then `DELETE`s that
    // session before mpv got to open it).
    for selector in [ID.to_owned(), format!("ih:{ID}")] {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        let reached = || {
            h.has_request(&format!("GET /streams/ace/{selector}"))
                || h.has_request(&format!("DELETE /streams/ace/{selector}"))
        };
        while !reached() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            reached(),
            "neither `GET` nor `DELETE /streams/ace/{selector}`: a link was dropped\n{}",
            h.diagnostics()
        );
    }
    assert!(
        h.wait_for_mpv_log("[switch] replacing stream", Duration::from_secs(10)),
        "the window never handled a switch\n{}",
        h.diagnostics()
    );
    assert_eq!(
        h.get_property("user-data/swarmplay/ready", Duration::from_secs(10)),
        Some(serde_json::Value::Bool(true)),
        "the player script did not publish its ready flag\n{}",
        h.diagnostics()
    );
    // Exactly one launcher keeps the window; the other handed off and exits. The handoff can
    // still be finishing when the checks above pass (it logs the switch and then returns), so
    // wait for that exit instead of counting processes right away.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut exited = None;
    while exited.is_none() && std::time::Instant::now() < deadline {
        exited = [first, second].into_iter().find(|&idx| !h.is_running(idx));
        if exited.is_none() {
            thread::sleep(Duration::from_millis(100));
        }
    }
    let exited = exited.unwrap_or_else(|| {
        panic!(
            "expected one window owner, but neither launcher handed off and exited\n{}",
            h.diagnostics()
        )
    });
    let status = h.wait_exit(exited, Duration::from_secs(1));
    assert!(
        matches!(status, Some(s) if s.success()),
        "the launcher that handed off should exit successfully, got {status:?}\n{}",
        h.diagnostics()
    );
    let owner = if exited == first { second } else { first };
    assert!(
        h.is_running(owner),
        "expected one window owner, but both launchers exited\n{}",
        h.diagnostics()
    );
}

/// A crashed or killed launcher must not leave its mpv window running (AGENTS.md: no orphan
/// child processes). Linux relies on `PR_SET_PDEATHSIG`, Windows on a kill-on-close Job Object.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn killed_launcher_takes_its_player_window_down() {
    use common::player_harness::{kill_pid, process_alive};

    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("killed-launcher", false, mpv_bin);

    let launcher = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "window never requested its stream\n{}",
        h.diagnostics()
    );
    let mpv_pid = h
        .mpv_pid(Duration::from_secs(10))
        .unwrap_or_else(|| panic!("could not read mpv pid over IPC\n{}", h.diagnostics()));
    assert!(process_alive(mpv_pid), "mpv pid {mpv_pid} is not running");

    h.kill_launcher_only(launcher);

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process_alive(mpv_pid) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    let still_alive = process_alive(mpv_pid);
    if still_alive {
        kill_pid(mpv_pid);
    }
    assert!(
        !still_alive,
        "mpv (pid {mpv_pid}) outlived its killed launcher\n{}",
        h.diagnostics()
    );
}

/// Flatpak `io.mpv.Mpv` fallback (no `mpv` on `PATH`): the window plays, a second link is
/// handed to it over IPC across the sandbox boundary, and `kill -9` of the launcher tears
/// the sandbox down (`flatpak run --die-with-parent`).
#[cfg(target_os = "linux")]
#[test]
fn flatpak_mpv_plays_switches_and_dies_with_launcher() {
    let Some(mut h) = Harness::new_flatpak("flatpak-mpv", false) else {
        return;
    };

    let launcher = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(60)),
        "Flatpak mpv never requested its stream\n{}",
        h.diagnostics()
    );
    assert!(
        h.swarmplay_log()
            .contains("Launching mpv (Flatpak io.mpv.Mpv"),
        "launcher did not pick Flatpak mpv\n{}",
        h.diagnostics()
    );

    let second = h.launch(&format!("acestream:?infohash={ID}"));
    let status = h.wait_exit(second, Duration::from_secs(30));
    assert!(
        matches!(status, Some(s) if s.success()),
        "second launcher should hand off to the sandboxed window, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(15)
        ),
        "sandboxed window did not switch streams\n{}",
        h.diagnostics()
    );

    // mpv's own pid is namespaced inside the sandbox; find it by its unique config dir.
    let marker = h.root.join("mpv-config").display().to_string();
    let mpv_pids = || -> Vec<u32> {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/cmdline"))
                    .map(|c| String::from_utf8_lossy(&c).contains(&marker))
                    .unwrap_or(false)
            })
            .collect()
    };
    assert!(
        !mpv_pids().is_empty(),
        "no sandboxed player found\n{}",
        h.diagnostics()
    );

    h.kill_launcher_only(launcher);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !mpv_pids().is_empty() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(200));
    }
    let left = mpv_pids();
    for pid in &left {
        // Safety: clean up leftovers so they do not outlive the test run.
        unsafe {
            libc::kill(*pid as i32, libc::SIGKILL);
        }
    }
    assert!(
        left.is_empty(),
        "sandboxed player processes {left:?} outlived the killed launcher\n{}",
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

/// Switching streams back to back while status requests are in flight must not leave stale
/// timers or callbacks behind: no Lua errors, every switch handled, and the window keeps running.
#[test]
fn rapid_switches_leave_no_stale_lua_callbacks() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("rapid-switch", false, mpv_bin);

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "first window never requested its stream\n{}",
        h.diagnostics()
    );

    for link in [
        format!("acestream:?infohash={ID}"),
        format!("acestream://{ID}"),
    ] {
        let idx = h.launch(&link);
        let status = h.wait_exit(idx, Duration::from_secs(20));
        assert!(
            matches!(status, Some(s) if s.success()),
            "launcher should hand off and exit successfully, got {status:?}\n{}",
            h.diagnostics()
        );
    }

    thread::sleep(Duration::from_secs(3));
    assert!(
        h.is_running(first),
        "the window must survive rapid switches\n{}",
        h.diagnostics()
    );
    let log = h.mpv_log();
    assert_eq!(
        log.matches("[switch] replacing stream").count(),
        2,
        "both switches must be handled once\n{}",
        h.diagnostics()
    );
    let lower = log.to_ascii_lowercase();
    for forbidden in ["stack traceback", "attempt to", "lua error"] {
        assert!(
            !lower.contains(forbidden),
            "mpv.log contains `{forbidden}`\n{}",
            h.diagnostics()
        );
    }
}

#[test]
fn stale_ipc_record_falls_back_to_opening_new_window() {
    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("stale-ipc", false, mpv_bin);
    let data_dir = h.root.join("data");
    std::fs::create_dir_all(&data_dir).expect("mkdir data");

    #[cfg(windows)]
    std::fs::write(
        data_dir.join("window-ipc.txt"),
        r"\\.\pipe\swarmplay-mpv-00000000000000000000000000000000",
    )
    .expect("write stale window-ipc.txt");

    #[cfg(unix)]
    {
        let endpoint = swarmplay::player::single_window::ipc_endpoint(&data_dir);
        if let Some(parent) = std::path::Path::new(&endpoint).parent() {
            std::fs::create_dir_all(parent).expect("mkdir ipc socket parent");
        }
        // Bind and drop a listener so a stale socket file remains on disk (`ConnectionRefused`).
        let listener =
            std::os::unix::net::UnixListener::bind(&endpoint).expect("bind stale unix socket");
        drop(listener);
    }

    let first = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "launcher did not recover from stale IPC record to open a new window\n{}",
        h.diagnostics()
    );
    assert!(
        h.is_running(first),
        "new player window must remain running\n{}",
        h.diagnostics()
    );
}

/// Deterministic Flatpak shim E2E test (runs anywhere `mpv` is installed without requiring a real
/// `flatpak` installation): exercises `flatpak info`, `flatpak run --die-with-parent`, sandbox env
/// forwarding, single-window switch, host `LauncherBridge` action routing, and crash cleanup.
#[cfg(target_os = "linux")]
#[test]
fn flatpak_shim_e2e_plays_switches_bridges_and_dies_with_launcher() {
    use std::os::unix::fs::PermissionsExt;

    use common::player_harness::{kill_pid, process_alive};

    let Some(mpv_bin) = find_mpv() else { return };
    let mut h = Harness::new("flatpak-shim", false, mpv_bin.clone());

    let shim_bin = h.root.join("shim-bin");
    std::fs::create_dir_all(&shim_bin).expect("mkdir shim-bin");
    let shim_log = h.root.join("flatpak-shim.log");
    let shim_path = shim_bin.join("flatpak");
    let script = r#"#!/bin/sh
set -eu
if [ "${1:-}" = "info" ] && [ "${2:-}" = "io.mpv.Mpv" ]; then
    exit 0
fi
if [ "${1:-}" = "run" ]; then
    shift
    nl='
'
    flags=""
    found_app=0
    while [ "$#" -gt 0 ]; do
        case "$1" in
            io.mpv.Mpv)
                found_app=1
                shift
                break
                ;;
            --env=*)
                kv="${1#--env=}"
                key="${kv%%=*}"
                val="${kv#*=}"
                export "$key=$val"
                flags="${flags}${1}${nl}"
                shift
                ;;
            --die-with-parent|--filesystem=*)
                flags="${flags}${1}${nl}"
                shift
                ;;
            *)
                flags="${flags}${1}${nl}"
                shift
                ;;
        esac
    done
    if [ "$found_app" -ne 1 ]; then
        echo "flatpak shim: missing io.mpv.Mpv" >&2
        exit 2
    fi
    if [ -n "${SHIM_LOG:-}" ]; then
        printf '%s' "$flags" > "$SHIM_LOG"
    fi
    exec "$REAL_MPV" "$@"
fi
exit 1
"#;
    std::fs::write(&shim_path, script).expect("write flatpak shim");
    let mut perms = std::fs::metadata(&shim_path)
        .expect("shim metadata")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&shim_path, perms).expect("chmod flatpak shim");

    h.set_env("REAL_MPV", &mpv_bin.to_string_lossy());
    h.set_env("SHIM_LOG", &shim_log.to_string_lossy());
    h.set_path_without_mpv(shim_bin.into_os_string());

    let launcher = h.launch(&format!("acestream://{ID}"));
    assert!(
        h.wait_for_request(&format!("GET /streams/ace/{ID}"), Duration::from_secs(30)),
        "Flatpak shim mpv never requested its stream\n{}",
        h.diagnostics()
    );
    let recorded_flags = std::fs::read_to_string(&shim_log).unwrap_or_default();
    assert!(
        recorded_flags.lines().any(|l| l == "--die-with-parent"),
        "shim did not receive --die-with-parent:\n{recorded_flags}\n{}",
        h.diagnostics()
    );
    assert!(
        recorded_flags
            .lines()
            .any(|l| l == "--env=SWARMPLAY_MPV_SANDBOX=flatpak"),
        "shim did not receive --env=SWARMPLAY_MPV_SANDBOX=flatpak:\n{recorded_flags}\n{}",
        h.diagnostics()
    );

    let second = h.launch(&format!("acestream:?infohash={ID}"));
    let status = h.wait_exit(second, Duration::from_secs(20));
    assert!(
        matches!(status, Some(s) if s.success()),
        "second launcher should hand off to shimmed window, got {status:?}\n{}",
        h.diagnostics()
    );
    assert!(
        h.wait_for_request(
            &format!("GET /streams/ace/ih:{ID}"),
            Duration::from_secs(15)
        ),
        "shimmed window did not switch to infohash stream\n{}",
        h.diagnostics()
    );

    h.send_ipc(&[
        "script-message-to",
        "swarmplay_status",
        "swarmplay-submit-link",
        &format!("acestream://{ID}"),
    ]);
    assert!(
        h.wait_for_request(
            &format!("DELETE /streams/ace/ih:{ID}"),
            Duration::from_secs(15)
        ),
        "pasted link did not switch stream through LauncherBridge\n{}",
        h.diagnostics()
    );
    assert!(
        h.swarmplay_log().contains("Player action on the host:"),
        "pasted link did not route through host LauncherBridge\n{}",
        h.diagnostics()
    );

    let mpv_pid = h.mpv_pid(Duration::from_secs(10)).unwrap_or_else(|| {
        panic!(
            "could not read shimmed mpv pid over IPC\n{}",
            h.diagnostics()
        )
    });
    assert!(process_alive(mpv_pid), "mpv pid {mpv_pid} is not running");

    h.kill_launcher_only(launcher);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while process_alive(mpv_pid) && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(100));
    }
    let still_alive = process_alive(mpv_pid);
    if still_alive {
        kill_pid(mpv_pid);
    }
    assert!(
        !still_alive,
        "shimmed mpv (pid {mpv_pid}) outlived its killed launcher\n{}",
        h.diagnostics()
    );
}
