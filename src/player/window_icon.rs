//! Gives the mpv player window Swarmplay's icon on Windows (title bar, taskbar, Alt+Tab).
//!
//! mpv draws its window with the icon embedded in `mpv.exe`, and has no option to change it.
//! The launcher waits for mpv anyway, so a small watcher thread finds mpv's top-level window
//! and sends it `WM_SETICON` with the icon embedded in `swarmplay.exe` (resource ID 1, see
//! `build.rs`), sized for the window's DPI. It keeps checking until mpv exits, so a window that
//! mpv recreates (or an icon it resets) gets the Swarmplay icon again. The icons belong to the
//! launcher process, which outlives the mpv window it waits for.
//!
//! Other platforms take the icon from the `.desktop` entry, so the guard does nothing there.

use std::sync::{Arc, Condvar, Mutex};
#[cfg(windows)]
use std::thread;
use std::thread::JoinHandle;
#[cfg(windows)]
use std::time::{Duration, Instant};

/// Fast polling right after mpv starts (the window appears within a few hundred ms).
#[cfg(windows)]
const FAST_POLL: Duration = Duration::from_millis(100);
#[cfg(windows)]
const FAST_PHASE: Duration = Duration::from_secs(10);
/// Slow polling afterwards, to catch a recreated window or a reset icon.
#[cfg(windows)]
const SLOW_POLL: Duration = Duration::from_secs(1);

/// Set when the guard is dropped; the watcher sleeps on the condvar between checks.
#[derive(Default)]
struct StopSignal {
    stopped: Mutex<bool>,
    wake: Condvar,
}

impl StopSignal {
    fn stop(&self) {
        if let Ok(mut stopped) = self.stopped.lock() {
            *stopped = true;
        }
        self.wake.notify_all();
    }

    /// Waits up to `timeout`; returns `true` once stopped.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn wait(&self, timeout: std::time::Duration) -> bool {
        let Ok(stopped) = self.stopped.lock() else {
            return true;
        };
        match self
            .wake
            .wait_timeout_while(stopped, timeout, |stopped| !*stopped)
        {
            Ok((stopped, _)) => *stopped,
            Err(_) => true,
        }
    }
}

/// Applies the Swarmplay icon to mpv's window until dropped.
pub struct WindowIconGuard {
    stop: Arc<StopSignal>,
    thread: Option<JoinHandle<()>>,
}

impl WindowIconGuard {
    /// Starts watching the windows of process `pid` (the spawned mpv).
    pub fn start(pid: u32) -> Self {
        let stop = Arc::new(StopSignal::default());
        #[cfg(windows)]
        let thread = {
            let stop = Arc::clone(&stop);
            Some(thread::spawn(move || watch(pid, &stop)))
        };
        #[cfg(not(windows))]
        let thread = {
            let _ = pid;
            None
        };
        Self { stop, thread }
    }
}

impl Drop for WindowIconGuard {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn watch(pid: u32, stop: &StopSignal) {
    let started = Instant::now();
    let mut icons = imp::Icons::default();
    loop {
        imp::apply(pid, &mut icons);
        let interval = if started.elapsed() < FAST_PHASE {
            FAST_POLL
        } else {
            SLOW_POLL
        };
        // Dropping the guard wakes the wait at once.
        if stop.wait(interval) {
            return;
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW,
        SM_CXICON, SM_CXSMICON, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETICON, WM_SETICON,
    };

    use crate::player::single_window::find_main_window;

    /// Resource ID of the application icon group in `swarmplay.exe` (see `build.rs`).
    const APP_ICON_ID: usize = 1;
    const SEND_TIMEOUT_MS: u32 = 500;

    /// Icons loaded for one DPI; destroyed when replaced or when the watcher ends.
    pub struct Icons {
        dpi: u32,
        big: HICON,
        small: HICON,
    }

    impl Default for Icons {
        fn default() -> Self {
            Self {
                dpi: 0,
                big: std::ptr::null_mut(),
                small: std::ptr::null_mut(),
            }
        }
    }

    impl Drop for Icons {
        fn drop(&mut self) {
            destroy(self.big);
            destroy(self.small);
        }
    }

    fn destroy(icon: HICON) {
        if !icon.is_null() {
            // Safety: `icon` was created by LoadImageW without LR_SHARED and is owned here.
            unsafe { DestroyIcon(icon) };
        }
    }

    fn load_icon(size: i32) -> HICON {
        // Safety: a null module name returns this executable's handle; the resource ID is passed
        // as MAKEINTRESOURCE (an integer in the pointer argument), as LoadImageW documents.
        unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            LoadImageW(
                module,
                APP_ICON_ID as *const u16,
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            ) as HICON
        }
    }

    fn send(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
        let mut result = 0usize;
        // Safety: plain message to a window handle; SMTO_ABORTIFHUNG avoids blocking on a hung
        // window and the result pointer is valid for the call.
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                msg,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                &mut result,
            )
        };
        (ok != 0).then_some(result as isize)
    }

    /// Sets the Swarmplay icons on mpv's main window unless it already shows them.
    pub fn apply(pid: u32, icons: &mut Icons) {
        let Some(hwnd) = find_main_window(pid) else {
            return;
        };
        // Safety: query on a live window handle; returns 0 for an invalid one.
        let dpi = match unsafe { GetDpiForWindow(hwnd) } {
            0 => 96,
            dpi => dpi,
        };
        if dpi != icons.dpi || icons.big.is_null() {
            // Safety: system metric queries for a DPI value.
            let (big, small) = unsafe {
                (
                    GetSystemMetricsForDpi(SM_CXICON, dpi),
                    GetSystemMetricsForDpi(SM_CXSMICON, dpi),
                )
            };
            let loaded = Icons {
                dpi,
                big: load_icon(big),
                small: load_icon(small),
            };
            if loaded.big.is_null() || loaded.small.is_null() {
                return;
            }
            // The previous icons are destroyed only after the window gets the new ones below.
            let previous = std::mem::replace(icons, loaded);
            set_icons(hwnd, icons);
            drop(previous);
            return;
        }
        if send(hwnd, WM_GETICON, ICON_BIG as WPARAM, 0) != Some(icons.big as isize) {
            set_icons(hwnd, icons);
        }
    }

    fn set_icons(hwnd: HWND, icons: &Icons) {
        send(hwnd, WM_SETICON, ICON_BIG as WPARAM, icons.big as LPARAM);
        send(
            hwnd,
            WM_SETICON,
            ICON_SMALL as WPARAM,
            icons.small as LPARAM,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn stop_signal_times_out_then_wakes_at_once() {
        let signal = Arc::new(StopSignal::default());
        assert!(!signal.wait(Duration::from_millis(20)));

        let waiter = {
            let signal = Arc::clone(&signal);
            std::thread::spawn(move || {
                let started = Instant::now();
                let stopped = signal.wait(Duration::from_secs(30));
                (stopped, started.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        signal.stop();
        let (stopped, waited) = waiter.join().unwrap();
        assert!(stopped);
        assert!(waited < Duration::from_secs(5), "{waited:?}");
        assert!(signal.wait(Duration::from_secs(30)));
    }
}
