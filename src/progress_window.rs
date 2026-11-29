//! Native progress window for the one-time Windows `mpv` download.
//!
//! - Windows: a Task Dialog (Common Controls v6, which `build.rs` declares in the exe manifest)
//!   on its own thread, with a progress bar and a Cancel button. The dialog timer polls a shared
//!   [`ProgressState`], so the download thread never touches the window.
//! - Other platforms, and whenever `SWARMPLAY_NO_DIALOGS` is set: nothing is shown and the
//!   state is only tracked.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;

use crate::i18n::Lang;

/// What the progress window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Bytes are arriving; the bar shows `downloaded / total`.
    Downloading,
    /// Another Swarmplay process holds the install lock and is downloading mpv.
    Waiting,
    /// Download complete: checking the SHA-256 and unpacking. Cancel is disabled.
    Installing,
}

impl Phase {
    fn to_u8(self) -> u8 {
        match self {
            Self::Downloading => 0,
            Self::Waiting => 1,
            Self::Installing => 2,
        }
    }

    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Waiting,
            2 => Self::Installing,
            _ => Self::Downloading,
        }
    }
}

/// Progress shared between the download thread and the window thread.
#[derive(Debug, Default)]
pub struct ProgressState {
    phase: AtomicU8,
    downloaded: AtomicU64,
    total: AtomicU64,
    cancelled: AtomicBool,
    finished: AtomicBool,
}

impl ProgressState {
    pub fn set_phase(&self, phase: Phase) {
        self.phase.store(phase.to_u8(), Ordering::Relaxed);
    }

    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.phase.load(Ordering::Relaxed))
    }

    pub fn set_progress(&self, downloaded: u64, total: u64) {
        self.downloaded.store(downloaded, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    /// `(downloaded, total)` bytes.
    pub fn progress(&self) -> (u64, u64) {
        (
            self.downloaded.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    /// Set when the user clicks Cancel (or presses Esc / closes the window).
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// Read by the Windows window thread only.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Relaxed)
    }
}

/// Progress bar position in `0..=1000` (`0` while the total is unknown).
pub fn permille(downloaded: u64, total: u64) -> usize {
    if total == 0 {
        return 0;
    }
    let value = u128::from(downloaded.min(total)) * 1000 / u128::from(total);
    usize::try_from(value).unwrap_or(1000)
}

/// The progress window. It closes when dropped (or when the user cancels).
pub struct ProgressWindow {
    state: Arc<ProgressState>,
    ui: Option<JoinHandle<()>>,
}

impl ProgressWindow {
    /// Opens the window (Windows only, and only when dialogs are not suppressed).
    pub fn open(lang: Lang) -> Self {
        let state = Arc::new(ProgressState::default());
        let ui = if crate::dialogs::dialogs_suppressed() {
            None
        } else {
            backend::spawn(lang, Arc::clone(&state))
        };
        Self { state, ui }
    }

    pub fn state(&self) -> &ProgressState {
        &self.state
    }
}

impl Drop for ProgressWindow {
    fn drop(&mut self) {
        self.state.finished.store(true, Ordering::Relaxed);
        if let Some(ui) = self.ui.take() {
            // The dialog notices `finished` on its next timer tick (about 200 ms).
            let _ = ui.join();
        }
    }
}

#[cfg(windows)]
mod backend {
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, S_FALSE, S_OK, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::{
        TASKDIALOG_ELEMENTS, TASKDIALOG_NOTIFICATIONS, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0,
        TASKDIALOGCONFIG_1, TDCBF_CANCEL_BUTTON, TDE_CONTENT, TDE_MAIN_INSTRUCTION,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER, TDF_SHOW_PROGRESS_BAR, TDM_CLICK_BUTTON,
        TDM_ENABLE_BUTTON, TDM_SET_ELEMENT_TEXT, TDM_SET_MARQUEE_PROGRESS_BAR,
        TDM_SET_PROGRESS_BAR_MARQUEE, TDM_SET_PROGRESS_BAR_POS, TDM_SET_PROGRESS_BAR_RANGE,
        TDN_BUTTON_CLICKED, TDN_CREATED, TDN_TIMER, TaskDialogIndirect,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{IDCANCEL, SendMessageW};
    use windows_sys::core::HRESULT;

    use super::{Phase, ProgressState, permille};
    use crate::i18n::{self, Lang};

    /// Resource ID of the application icon embedded by `build.rs`.
    const APP_ICON_ID: usize = 1;
    /// Marquee animation step in milliseconds.
    const MARQUEE_SPEED_MS: isize = 30;

    /// State owned by the window thread; the callback gets a pointer to it.
    struct Ui {
        lang: Lang,
        state: Arc<ProgressState>,
        applied_phase: Cell<Option<Phase>>,
        closing: Cell<bool>,
        // Text currently shown; tracked only to skip redundant `TDM_SET_ELEMENT_TEXT` updates.
        instruction: RefCell<String>,
        content: RefCell<String>,
    }

    pub fn spawn(lang: Lang, state: Arc<ProgressState>) -> Option<JoinHandle<()>> {
        thread::Builder::new()
            .name("mpv-progress".to_owned())
            .spawn(move || run(lang, state))
            .ok()
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn texts(lang: Lang, state: &ProgressState) -> (String, String) {
        let (downloaded, total) = state.progress();
        i18n::mpv_progress_text(lang, state.phase(), downloaded, total)
    }

    fn run(lang: Lang, state: Arc<ProgressState>) {
        let (instruction, content) = texts(lang, &state);
        // Initial wide strings stay alive on this stack frame for the whole modal dialog;
        // subsequent updates use stack-local buffers in `send_element_text`.
        let title = wide(crate::APP_NAME);
        let initial_instruction = wide(&instruction);
        let initial_content = wide(&content);
        let ui = Ui {
            lang,
            state,
            applied_phase: Cell::new(None),
            closing: Cell::new(false),
            instruction: RefCell::new(instruction),
            content: RefCell::new(content),
        };

        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: null_mut(),
            // SAFETY: a null module name returns the handle of the running executable, which
            // remains valid for the lifetime of the process.
            hInstance: unsafe { GetModuleHandleW(null()) },
            dwFlags: TDF_SHOW_PROGRESS_BAR | TDF_CALLBACK_TIMER | TDF_ALLOW_DIALOG_CANCELLATION,
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: title.as_ptr(),
            // MAKEINTRESOURCEW(1): the Swarmplay icon from the exe resources.
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: APP_ICON_ID as *const u16,
            },
            pszMainInstruction: initial_instruction.as_ptr(),
            pszContent: initial_content.as_ptr(),
            cButtons: 0,
            pButtons: null(),
            nDefaultButton: 0,
            cRadioButtons: 0,
            pRadioButtons: null(),
            nDefaultRadioButton: 0,
            pszVerificationText: null(),
            pszExpandedInformation: null(),
            pszExpandedControlText: null(),
            pszCollapsedControlText: null(),
            Anonymous2: TASKDIALOGCONFIG_1 {
                pszFooterIcon: null(),
            },
            pszFooter: null(),
            pfCallback: Some(callback),
            lpCallbackData: &ui as *const Ui as isize,
            cxWidth: 0,
        };
        // SAFETY: `config`, its NUL-terminated UTF-16 strings (`title`, `initial_instruction`,
        // `initial_content`), and `ui` all live on this stack frame for the entire synchronous
        // `TaskDialogIndirect` call, which returns only after the dialog is destroyed; the optional
        // output pointers may be null.
        unsafe {
            TaskDialogIndirect(&config, null_mut(), null_mut(), null_mut());
        }
    }

    unsafe extern "system" fn callback(
        hwnd: HWND,
        msg: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
        data: isize,
    ) -> HRESULT {
        if data == 0 {
            return S_OK;
        }
        // SAFETY: `data` is non-zero and holds `&ui as *const Ui` passed in `lpCallbackData`; `ui`
        // lives on the window thread's stack until `TaskDialogIndirect` returns, and only this
        // thread invokes `callback`.
        let ui = unsafe { &*(data as *const Ui) };
        // The callback receives a `u32`; the notification constants are `i32`.
        match msg as TASKDIALOG_NOTIFICATIONS {
            TDN_CREATED | TDN_TIMER => {
                refresh(ui, hwnd);
                S_OK
            }
            TDN_BUTTON_CLICKED => {
                if ui.closing.get() {
                    S_OK
                } else if ui.state.phase() == Phase::Installing {
                    // Unpacking cannot be interrupted; keep the window open.
                    S_FALSE
                } else {
                    ui.state
                        .cancel_flag()
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    S_OK
                }
            }
            _ => S_OK,
        }
    }

    /// Integer-only `TDM_*` messages (never carry pointers in `wparam` or `lparam`).
    enum TaskDialogIntMsg {
        EnableButton { id: i32, enabled: bool },
        ClickButton { id: i32 },
        SetMarqueeProgressBar { marquee: bool },
        SetProgressBarMarquee { animate: bool, speed_ms: isize },
        SetProgressBarRange { min: u16, max: u16 },
        SetProgressBarPos { pos: usize },
    }

    fn send_int(hwnd: HWND, msg: TaskDialogIntMsg) {
        let (code, wparam, lparam) = match msg {
            TaskDialogIntMsg::EnableButton { id, enabled } => {
                (TDM_ENABLE_BUTTON, id as usize, isize::from(enabled))
            }
            TaskDialogIntMsg::ClickButton { id } => (TDM_CLICK_BUTTON, id as usize, 0),
            TaskDialogIntMsg::SetMarqueeProgressBar { marquee } => {
                (TDM_SET_MARQUEE_PROGRESS_BAR, usize::from(marquee), 0)
            }
            TaskDialogIntMsg::SetProgressBarMarquee { animate, speed_ms } => {
                (TDM_SET_PROGRESS_BAR_MARQUEE, usize::from(animate), speed_ms)
            }
            TaskDialogIntMsg::SetProgressBarRange { min, max } => (
                TDM_SET_PROGRESS_BAR_RANGE,
                0,
                (min as isize) | ((max as isize) << 16),
            ),
            TaskDialogIntMsg::SetProgressBarPos { pos } => (TDM_SET_PROGRESS_BAR_POS, pos, 0),
        };
        // SAFETY: `hwnd` is the live task dialog (called only from its own callback), and all
        // `TaskDialogIntMsg` variants pass integer parameters only (no pointers).
        unsafe {
            SendMessageW(hwnd, code as u32, wparam, lparam);
        }
    }

    fn send_element_text(hwnd: HWND, element: TASKDIALOG_ELEMENTS, text: &str) {
        let wide_buf = wide(text);
        // SAFETY: `hwnd` is the live task dialog (called only from its own callback); `wide_buf`
        // is a local NUL-terminated UTF-16 buffer that remains pinned and immutable on this stack
        // frame for the entire synchronous `SendMessageW` call, so no re-entrant callback can
        // mutate or free it.
        unsafe {
            SendMessageW(
                hwnd,
                TDM_SET_ELEMENT_TEXT as u32,
                element as usize,
                wide_buf.as_ptr() as isize,
            );
        }
    }

    fn refresh(ui: &Ui, hwnd: HWND) {
        if ui.state.is_finished() {
            ui.closing.set(true);
            send_int(
                hwnd,
                TaskDialogIntMsg::EnableButton {
                    id: IDCANCEL,
                    enabled: true,
                },
            );
            send_int(hwnd, TaskDialogIntMsg::ClickButton { id: IDCANCEL });
            return;
        }

        let phase = ui.state.phase();
        if ui.applied_phase.get() != Some(phase) {
            let marquee = phase != Phase::Downloading;
            send_int(hwnd, TaskDialogIntMsg::SetMarqueeProgressBar { marquee });
            if marquee {
                send_int(
                    hwnd,
                    TaskDialogIntMsg::SetProgressBarMarquee {
                        animate: true,
                        speed_ms: MARQUEE_SPEED_MS,
                    },
                );
            } else {
                send_int(
                    hwnd,
                    TaskDialogIntMsg::SetProgressBarRange { min: 0, max: 1000 },
                );
            }
            let cancel_enabled = phase != Phase::Installing;
            send_int(
                hwnd,
                TaskDialogIntMsg::EnableButton {
                    id: IDCANCEL,
                    enabled: cancel_enabled,
                },
            );
            ui.applied_phase.set(Some(phase));
        }

        if phase == Phase::Downloading {
            let (downloaded, total) = ui.state.progress();
            send_int(
                hwnd,
                TaskDialogIntMsg::SetProgressBarPos {
                    pos: permille(downloaded, total),
                },
            );
        }

        let (instruction, content) = texts(ui.lang, &ui.state);
        set_text(hwnd, TDE_MAIN_INSTRUCTION, &ui.instruction, &instruction);
        set_text(hwnd, TDE_CONTENT, &ui.content, &content);
    }

    fn set_text(hwnd: HWND, element: TASKDIALOG_ELEMENTS, shown: &RefCell<String>, text: &str) {
        {
            let mut current = shown.borrow_mut();
            if *current == text {
                return;
            }
            current.clear();
            current.push_str(text);
        }
        send_element_text(hwnd, element, text);
    }
}

#[cfg(not(windows))]
mod backend {
    use std::sync::Arc;
    use std::thread::JoinHandle;

    use super::ProgressState;
    use crate::i18n::Lang;

    pub fn spawn(_lang: Lang, _state: Arc<ProgressState>) -> Option<JoinHandle<()>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permille_is_clamped_and_handles_unknown_total() {
        assert_eq!(permille(0, 0), 0);
        assert_eq!(permille(5, 0), 0);
        assert_eq!(permille(0, 200), 0);
        assert_eq!(permille(100, 200), 500);
        assert_eq!(permille(200, 200), 1000);
        assert_eq!(permille(300, 200), 1000);
        assert_eq!(permille(u64::MAX, u64::MAX), 1000);
    }

    #[test]
    fn phase_round_trips_through_state() {
        let state = ProgressState::default();
        assert_eq!(state.phase(), Phase::Downloading);
        for phase in [Phase::Waiting, Phase::Installing, Phase::Downloading] {
            state.set_phase(phase);
            assert_eq!(state.phase(), phase);
        }
    }
}
