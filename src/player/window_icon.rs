//! Gives the mpv player window Swarmplay's icon on Windows (title bar, taskbar, Alt+Tab).
//!
//! mpv draws its window with the icon embedded in `mpv.exe`, and has no option to change it.
//! The launcher waits for mpv anyway, so a small watcher thread finds mpv's top-level window
//! and sends it `WM_SETICON` with the icon embedded in `swarmplay.exe` (resource ID 1, see
//! `build.rs`), sized for the window's DPI. It keeps checking until mpv exits, so a window that
//! mpv recreates (or an icon it resets) gets the Swarmplay icon again.
//!
//! Icon lifetime rule: the messages are sent with a timeout, and the target may still process a
//! message after the sender gave up, so the window might reference an icon even when the send
//! reported failure. Therefore no icon is destroyed while the watcher runs. Icons are cached per
//! DPI (normally one or two entries) and all of them are destroyed together when the watcher ends,
//! which is after mpv has exited and its window is gone.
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

    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_stopped(&self) -> bool {
        self.stopped.lock().map_or(true, |stopped| *stopped)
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
    // Dropped (and the icons destroyed) only when the watcher returns.
    let mut icons = imp::IconCache::default();
    loop {
        imp::apply(pid, &mut icons, stop);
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
        SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WM_GETICON, WM_SETICON,
    };

    use super::StopSignal;
    use crate::player::single_window::find_main_window;

    /// Resource ID of the application icon group in `swarmplay.exe` (see `build.rs`).
    const APP_ICON_ID: usize = 1;
    /// Maximum number of per-DPI icon sets cached during a single watcher lifetime.
    const MAX_DPI_CACHE: usize = 16;
    /// Per-message wait. A healthy window answers these trivial messages within a millisecond or
    /// two; waiting longer only stalls the watcher (and so launcher shutdown) on a busy window.
    /// The next poll retries anyway, and `SMTO_ABORTIFHUNG` already skips windows that stopped
    /// pumping messages.
    const SEND_TIMEOUT_MS: u32 = 150;

    /// What to do with a window after querying its current icons.
    #[derive(Debug, PartialEq, Eq)]
    pub enum IconAction {
        /// Nothing to do: the window shows our icons, or a query failed (retry next poll).
        Skip,
        /// Send `WM_SETICON` for both sizes.
        Set,
    }

    /// Decides from the `WM_GETICON` results (`None` = timed out or failed) and our handles.
    pub fn decide(
        current_big: Option<isize>,
        current_small: Option<isize>,
        ours_big: isize,
        ours_small: isize,
    ) -> IconAction {
        match (current_big, current_small) {
            (Some(big), Some(small)) if big != ours_big || small != ours_small => IconAction::Set,
            _ => IconAction::Skip,
        }
    }

    /// Owned Win32 icon handle destroyed on drop.
    struct OwnedIcon(HICON);

    impl OwnedIcon {
        /// Wraps a non-null icon handle owned exclusively by the caller.
        ///
        /// # Safety
        ///
        /// If `raw` is non-null, it must be an owned, unshared `HICON` (such as from
        /// `LoadImageW` without `LR_SHARED`, or `CopyIcon`) that is not destroyed elsewhere.
        unsafe fn from_raw(raw: HICON) -> Option<Self> {
            (!raw.is_null()).then_some(Self(raw))
        }

        fn as_isize(&self) -> isize {
            self.0 as isize
        }

        fn as_lparam(&self) -> LPARAM {
            self.0 as LPARAM
        }
    }

    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            // SAFETY: `OwnedIcon::from_raw` guarantees `self.0` is non-null and exclusively
            // owned by this wrapper, so destroying it once on drop is valid.
            unsafe {
                DestroyIcon(self.0);
            }
        }
    }

    /// Icons loaded for one DPI.
    struct Icons {
        dpi: u32,
        big: OwnedIcon,
        small: OwnedIcon,
    }

    /// Icons for every DPI seen so far. Entries are never removed before the watcher ends, since
    /// a window may still reference them (see the module docs).
    pub struct IconCache {
        entries: Vec<Icons>,
        /// Creates an owned icon of the given pixel dimensions; replaced in tests, because the
        /// unit test executable does not embed the application icon resource.
        loader: fn(i32, i32) -> Option<OwnedIcon>,
    }

    impl Default for IconCache {
        fn default() -> Self {
            Self {
                entries: Vec::new(),
                loader: load_icon,
            }
        }
    }

    /// Queries the width and height system metrics for `dpi`, falling back if either is `<= 0`.
    fn icon_dimensions(
        cx_metric: i32,
        cy_metric: i32,
        dpi: u32,
        fallback: (i32, i32),
    ) -> (i32, i32) {
        // SAFETY: `GetSystemMetricsForDpi` only reads system metrics for the given metric ID and DPI.
        let (cx, cy) = unsafe {
            (
                GetSystemMetricsForDpi(cx_metric, dpi),
                GetSystemMetricsForDpi(cy_metric, dpi),
            )
        };
        if cx <= 0 || cy <= 0 {
            fallback
        } else {
            (cx, cy)
        }
    }

    impl IconCache {
        /// Returns the index of the icons for `dpi`, loading them on first use.
        /// Once `MAX_DPI_CACHE` entries exist, unknown DPIs reuse entry `0` instead of growing
        /// unboundedly.
        fn get_or_load(&mut self, dpi: u32) -> Option<usize> {
            if let Some(index) = self.entries.iter().position(|icons| icons.dpi == dpi) {
                return Some(index);
            }
            if self.entries.len() >= MAX_DPI_CACHE {
                return (!self.entries.is_empty()).then_some(0);
            }
            let (big_cx, big_cy) = icon_dimensions(SM_CXICON, SM_CYICON, dpi, (32, 32));
            let (small_cx, small_cy) = icon_dimensions(SM_CXSMICON, SM_CYSMICON, dpi, (16, 16));
            let big = (self.loader)(big_cx, big_cy)?;
            let small = (self.loader)(small_cx, small_cy)?;
            self.entries.push(Icons { dpi, big, small });
            Some(self.entries.len() - 1)
        }
    }

    fn load_icon(cx: i32, cy: i32) -> Option<OwnedIcon> {
        // SAFETY: a null module name queries the current executable's handle without
        // incrementing its reference count.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is non-null, `APP_ICON_ID` is passed as `MAKEINTRESOURCEW`, and
        // `LR_DEFAULTCOLOR` without `LR_SHARED` returns a freshly allocated icon handle owned by
        // the caller (or null on failure).
        let raw = unsafe {
            LoadImageW(
                module,
                APP_ICON_ID as *const u16,
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) as HICON
        };
        // SAFETY: `raw` (if non-null) is an unshared icon handle created by `LoadImageW` above.
        unsafe { OwnedIcon::from_raw(raw) }
    }

    fn get_icon(hwnd: HWND, kind: u32) -> Option<isize> {
        let mut result = 0usize;
        // SAFETY: `WM_GETICON` with `lparam = 0` only queries an icon handle as an integer;
        // `SMTO_ABORTIFHUNG` avoids blocking on a hung window, and `result` is a valid out-pointer.
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                kind as WPARAM,
                0,
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                &mut result,
            )
        };
        (ok != 0).then_some(result as isize)
    }

    fn set_icon(hwnd: HWND, kind: u32, icon: &OwnedIcon) -> Option<isize> {
        let mut result = 0usize;
        // SAFETY: `icon` is a live `OwnedIcon` kept alive in `IconCache` until the watcher exits
        // (after mpv has exited); `SMTO_ABORTIFHUNG` avoids blocking on a hung window, and
        // `result` is a valid out-pointer.
        let ok = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_SETICON,
                kind as WPARAM,
                icon.as_lparam(),
                SMTO_ABORTIFHUNG,
                SEND_TIMEOUT_MS,
                &mut result,
            )
        };
        (ok != 0).then_some(result as isize)
    }

    /// Sets the Swarmplay icons on mpv's main window unless it already shows them. Checks the
    /// stop signal between messages so shutdown waits for at most one send.
    pub fn apply(pid: u32, cache: &mut IconCache, stop: &StopSignal) {
        let Some(hwnd) = find_main_window(pid) else {
            return;
        };
        apply_to_hwnd(hwnd, cache, stop);
    }

    /// Sets the Swarmplay icons on `hwnd` unless it already shows them.
    pub fn apply_to_hwnd(hwnd: HWND, cache: &mut IconCache, stop: &StopSignal) {
        // SAFETY: `GetDpiForWindow` is a read-only query; invalid HWNDs return 0.
        let dpi = match unsafe { GetDpiForWindow(hwnd) } {
            0 => 96,
            dpi => dpi,
        };
        let Some(index) = cache.get_or_load(dpi) else {
            return;
        };
        let icons = &cache.entries[index];
        let big = get_icon(hwnd, ICON_BIG);
        if big.is_none() || stop.is_stopped() {
            return;
        }
        let small = get_icon(hwnd, ICON_SMALL);
        if stop.is_stopped() {
            return;
        }
        if decide(big, small, icons.big.as_isize(), icons.small.as_isize()) == IconAction::Set {
            set_icons(hwnd, icons, stop);
        }
    }

    fn set_icons(hwnd: HWND, icons: &Icons, stop: &StopSignal) {
        if set_icon(hwnd, ICON_BIG, &icons.big).is_none() {
            return;
        }
        if stop.is_stopped() {
            return;
        }
        set_icon(hwnd, ICON_SMALL, &icons.small);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::Foundation::HINSTANCE;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CopyIcon, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            GetMessageW, IDI_APPLICATION, LoadIconW, MSG, PostMessageW, PostQuitMessage,
            RegisterClassW, UnregisterClassW, WM_CLOSE, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW,
            WS_VISIBLE,
        };

        type Gate = std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>;

        struct TestWindowGuard {
            hwnd: HWND,
            gate: Option<Gate>,
            thread: Option<std::thread::JoinHandle<()>>,
        }

        impl TestWindowGuard {
            fn hwnd(&self) -> HWND {
                self.hwnd
            }
        }

        impl Drop for TestWindowGuard {
            fn drop(&mut self) {
                if let Some(gate) = &self.gate {
                    if let Ok(mut released) = gate.0.lock() {
                        *released = true;
                    }
                    gate.1.notify_all();
                }
                if !self.hwnd.is_null() {
                    // SAFETY: `self.hwnd` is the window created by the test thread and stays valid
                    // until `WM_CLOSE` causes it to destroy itself and quit its message loop.
                    unsafe {
                        PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
                    }
                }
                if let Some(thread) = self.thread.take() {
                    let _ = thread.join();
                }
            }
        }

        #[test]
        fn decide_skips_failed_queries_and_matching_icons() {
            assert_eq!(decide(Some(1), Some(2), 1, 2), IconAction::Skip);
            assert_eq!(decide(None, Some(2), 1, 2), IconAction::Skip);
            assert_eq!(decide(Some(1), None, 1, 2), IconAction::Skip);
            assert_eq!(decide(None, None, 1, 2), IconAction::Skip);
            // A failed query wins over a visible mismatch in the other size.
            assert_eq!(decide(Some(9), None, 1, 2), IconAction::Skip);
        }

        #[test]
        fn decide_sets_when_either_size_differs() {
            assert_eq!(decide(Some(0), Some(0), 1, 2), IconAction::Set);
            assert_eq!(decide(Some(9), Some(2), 1, 2), IconAction::Set);
            assert_eq!(decide(Some(1), Some(9), 1, 2), IconAction::Set);
        }

        unsafe extern "system" fn test_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> isize {
            if msg == WM_CLOSE {
                // SAFETY: `hwnd` is this window, destroyed on its own thread.
                unsafe { DestroyWindow(hwnd) };
                return 0;
            }
            if msg == WM_DESTROY {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                return 0;
            }
            // SAFETY: default processing for messages this window does not handle.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }

        /// An owned (destroyable) copy of a stock icon, standing in for the embedded resource.
        fn copy_stock_icon(_cx: i32, _cy: i32) -> Option<OwnedIcon> {
            // SAFETY: `LoadIconW` with a null `HINSTANCE` returns a shared stock icon; `CopyIcon`
            // creates a freshly allocated, owned copy (or null on failure).
            let raw = unsafe { CopyIcon(LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)) };
            // SAFETY: `raw` (if non-null) is an unshared icon handle created by `CopyIcon` above.
            unsafe { OwnedIcon::from_raw(raw) }
        }

        /// Creates a top-level window on its own thread wrapped in a panic-safe RAII guard.
        fn spawn_window(visible: bool) -> TestWindowGuard {
            let (tx, rx) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                let class: Vec<u16> = "SwarmplayIconTest\0".encode_utf16().collect();
                let style = if visible {
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE
                } else {
                    WS_OVERLAPPEDWINDOW
                };
                // SAFETY: standard class registration and window creation with a valid,
                // NUL-terminated class name; the message loop runs on the creating thread and
                // unregisters the class when it exits.
                unsafe {
                    let module = GetModuleHandleW(std::ptr::null()) as HINSTANCE;
                    if module.is_null() {
                        let _ = tx.send(0usize);
                        return;
                    }
                    let mut wc: WNDCLASSW = std::mem::zeroed();
                    wc.lpfnWndProc = Some(test_proc);
                    wc.hInstance = module;
                    wc.lpszClassName = class.as_ptr();
                    let registered = RegisterClassW(&wc) != 0;
                    let hwnd = if registered {
                        CreateWindowExW(
                            0,
                            class.as_ptr(),
                            class.as_ptr(),
                            style,
                            0,
                            0,
                            200,
                            100,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            module,
                            std::ptr::null(),
                        )
                    } else {
                        std::ptr::null_mut()
                    };
                    let _ = tx.send(hwnd as usize);
                    if !hwnd.is_null() {
                        let mut msg: MSG = std::mem::zeroed();
                        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                            DispatchMessageW(&msg);
                        }
                    }
                    if registered {
                        UnregisterClassW(class.as_ptr(), module);
                    }
                }
            });
            let hwnd = rx.recv().unwrap() as HWND;
            TestWindowGuard {
                hwnd,
                gate: None,
                thread: Some(thread),
            }
        }

        #[test]
        fn apply_sets_both_icons_on_a_real_window_and_keeps_them_alive() {
            let win = spawn_window(true);
            let hwnd = win.hwnd();
            assert!(!hwnd.is_null());

            let stop = StopSignal::default();
            let mut cache = IconCache {
                entries: Vec::new(),
                loader: copy_stock_icon,
            };
            apply(std::process::id(), &mut cache, &stop);

            let icons = &cache.entries[0];
            assert_eq!(get_icon(hwnd, ICON_BIG), Some(icons.big.as_isize()));
            assert_eq!(get_icon(hwnd, ICON_SMALL), Some(icons.small.as_isize()));

            // A second pass finds the icons in place and keeps the same cache entry.
            apply(std::process::id(), &mut cache, &stop);
            assert_eq!(cache.entries.len(), 1);
        }

        #[test]
        fn hung_window_does_not_block_apply_or_guard_drop() {
            thread_local! {
                static HUNG_GATE: std::cell::RefCell<Option<Gate>> =
                    const { std::cell::RefCell::new(None) };
            }

            unsafe extern "system" fn hung_proc(
                hwnd: HWND,
                msg: u32,
                wparam: WPARAM,
                lparam: LPARAM,
            ) -> isize {
                if msg == WM_GETICON || msg == WM_SETICON {
                    let gate = HUNG_GATE.with(|cell| cell.borrow().clone());
                    if let Some(gate) = gate {
                        let (lock, cvar) = &*gate;
                        if let Ok(guard) = lock.lock() {
                            let _ = cvar.wait_timeout_while(
                                guard,
                                Duration::from_secs(5),
                                |released| !*released,
                            );
                        }
                    }
                }
                // SAFETY: delegates standard window lifecycle handling to `test_proc`.
                unsafe { test_proc(hwnd, msg, wparam, lparam) }
            }

            let gate: Gate =
                std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
            let gate_for_thread = std::sync::Arc::clone(&gate);
            let (tx, rx) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                HUNG_GATE.with(|cell| *cell.borrow_mut() = Some(gate_for_thread));
                let class: Vec<u16> = "SwarmplayHungIconTest\0".encode_utf16().collect();
                // SAFETY: registers a test class and creates an invisible window on this thread so
                // parallel `find_main_window` tests in the same process do not pick it up;
                // unregisters the class when the message loop exits.
                unsafe {
                    let module = GetModuleHandleW(std::ptr::null()) as HINSTANCE;
                    if module.is_null() {
                        let _ = tx.send(0usize);
                    } else {
                        let mut wc: WNDCLASSW = std::mem::zeroed();
                        wc.lpfnWndProc = Some(hung_proc);
                        wc.hInstance = module;
                        wc.lpszClassName = class.as_ptr();
                        let registered = RegisterClassW(&wc) != 0;
                        let hwnd = if registered {
                            CreateWindowExW(
                                0,
                                class.as_ptr(),
                                class.as_ptr(),
                                WS_OVERLAPPEDWINDOW,
                                0,
                                0,
                                200,
                                100,
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                module,
                                std::ptr::null(),
                            )
                        } else {
                            std::ptr::null_mut()
                        };
                        let _ = tx.send(hwnd as usize);
                        if !hwnd.is_null() {
                            let mut msg: MSG = std::mem::zeroed();
                            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                                DispatchMessageW(&msg);
                            }
                        }
                        if registered {
                            UnregisterClassW(class.as_ptr(), module);
                        }
                    }
                }
                HUNG_GATE.with(|cell| *cell.borrow_mut() = None);
            });

            let hwnd = rx.recv().unwrap() as HWND;
            let win = TestWindowGuard {
                hwnd,
                gate: Some(gate),
                thread: Some(thread),
            };
            assert!(!win.hwnd().is_null());

            let stop = StopSignal::default();
            let mut cache = IconCache {
                entries: Vec::new(),
                loader: copy_stock_icon,
            };

            let started = Instant::now();
            apply_to_hwnd(win.hwnd(), &mut cache, &stop);
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "apply_to_hwnd blocked for {:?}",
                started.elapsed()
            );

            let idx = cache.get_or_load(96).expect("load icons");
            let set_started = Instant::now();
            set_icons(win.hwnd(), &cache.entries[idx], &stop);
            assert!(
                set_started.elapsed() < Duration::from_secs(1),
                "set_icons blocked for {:?}",
                set_started.elapsed()
            );

            let guard_started = Instant::now();
            let guard = super::super::WindowIconGuard::start(std::process::id());
            drop(guard);
            assert!(
                guard_started.elapsed() < Duration::from_secs(1),
                "WindowIconGuard start/drop blocked for {:?}",
                guard_started.elapsed()
            );
        }

        #[test]
        fn multi_dpi_cache_reuses_and_caps_entries() {
            let mut cache = IconCache {
                entries: Vec::new(),
                loader: copy_stock_icon,
            };

            let idx_96 = cache.get_or_load(96).expect("load 96 dpi");
            let idx_144 = cache.get_or_load(144).expect("load 144 dpi");
            assert_eq!(idx_96, 0);
            assert_eq!(idx_144, 1);
            assert_eq!(cache.get_or_load(96), Some(0));
            assert_eq!(cache.entries.len(), 2);

            let h96 = &cache.entries[0];
            let h144 = &cache.entries[1];
            assert_ne!(h96.big.as_isize(), 0);
            assert_ne!(h96.small.as_isize(), 0);
            assert_ne!(h144.big.as_isize(), 0);
            assert_ne!(h144.small.as_isize(), 0);
            assert_ne!(h96.big.as_isize(), h144.big.as_isize());
            assert_ne!(h96.small.as_isize(), h144.small.as_isize());

            for i in 0..20u32 {
                let idx = cache.get_or_load(200 + i * 24);
                assert!(idx.is_some());
            }
            assert_eq!(cache.entries.len(), MAX_DPI_CACHE);
            assert_eq!(cache.get_or_load(999), Some(0));
        }

        #[test]
        fn non_existent_pid_is_a_noop() {
            let stop = StopSignal::default();
            let mut cache = IconCache {
                entries: Vec::new(),
                loader: copy_stock_icon,
            };
            apply(u32::MAX, &mut cache, &stop);
            assert!(cache.entries.is_empty());
        }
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
