//! Starting the long-lived engine supervisor without handing it anything of its starter.
//!
//! The supervisor outlives the launcher that starts it (ADR 0003). On Windows, `Command`
//! always calls `CreateProcessW` with `bInheritHandles = TRUE`, so the child gets a copy of
//! *every* inheritable handle in the launcher, not only the stdio it was given. A launcher
//! started by the player (a link pasted into the waiting window) has mpv's stdout/stderr as its
//! own inheritable std handles, and those are the window launcher's mpv log pipes: a supervisor
//! holding them keeps the pipes open, so the window launcher never sees EOF, never exits, keeps
//! its session lock, and the engine never stops. Here the supervisor inherits only a `NUL`
//! handle for its stdio (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`).
//!
//! The same launcher also runs inside the window's kill-on-close Job Object (mpv's
//! descendants join it), so the supervisor breaks away from it (`CREATE_BREAKAWAY_FROM_JOB`;
//! the window's job allows that, see `process::job`): the shared engine must stop after its
//! grace period, not be killed with one window.
//!
//! Unix: `Command` opens every descriptor with `O_CLOEXEC` and the builder replaces stdio with
//! `/dev/null`, so a plain `spawn` already passes nothing else.

use std::io;
use std::process::{Command, ExitStatus};

/// A started supervisor process: enough to watch its startup and stop it on a timeout.
pub struct DetachedChild {
    #[cfg(not(windows))]
    child: std::process::Child,
    #[cfg(windows)]
    process: std::os::windows::io::OwnedHandle,
}

/// Starts `cmd` as a detached supervisor. On Windows only its program and arguments are used:
/// stdio is always `NUL`, the environment and working directory are inherited, and setting
/// either on `cmd` is an error.
pub fn spawn_detached(cmd: &mut Command) -> io::Result<DetachedChild> {
    #[cfg(not(windows))]
    {
        Ok(DetachedChild {
            child: cmd.spawn()?,
        })
    }
    #[cfg(windows)]
    {
        win::spawn(cmd).map(|process| DetachedChild { process })
    }
}

impl DetachedChild {
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        #[cfg(not(windows))]
        {
            self.child.try_wait()
        }
        #[cfg(windows)]
        {
            win::wait(&self.process, 0)
        }
    }

    /// Kills the process and waits for it.
    pub fn kill(&mut self) {
        #[cfg(not(windows))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        {
            win::kill(&self.process);
            let _ = win::wait(
                &self.process,
                windows_sys::Win32::System::Threading::INFINITE,
            );
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::io;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::ExitStatusExt;
    use std::process::{Command, ExitStatus};

    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CreateProcessW, DETACHED_PROCESS,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    pub fn spawn(cmd: &Command) -> io::Result<OwnedHandle> {
        if cmd.get_envs().next().is_some() || cmd.get_current_dir().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "detached spawn inherits the environment and working directory",
            ));
        }
        let mut command_line = Vec::new();
        append_program(&mut command_line, cmd.get_program())?;
        for arg in cmd.get_args() {
            command_line.push(u16::from(b' '));
            append_arg(&mut command_line, arg)?;
        }
        command_line.push(0);

        let nul = open_inheritable_nul()?;
        let handles: [HANDLE; 1] = [nul.as_raw_handle()];
        let attributes = HandleListAttribute::new(&handles)?;

        let base = CREATE_NO_WINDOW | DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT;
        match create(
            &mut command_line,
            base | CREATE_BREAKAWAY_FROM_JOB,
            &attributes,
            &nul,
        ) {
            // A job that does not allow breakaway (not one of ours) refuses the flag; the
            // supervisor then stays in that job, as it did before.
            Err(err) if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                create(&mut command_line, base, &attributes, &nul)
            }
            result => result,
        }
    }

    fn create(
        command_line: &mut [u16],
        flags: u32,
        attributes: &HandleListAttribute<'_>,
        nul: &OwnedHandle,
    ) -> io::Result<OwnedHandle> {
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = nul.as_raw_handle();
        startup.StartupInfo.hStdOutput = nul.as_raw_handle();
        startup.StartupInfo.hStdError = nul.as_raw_handle();
        startup.lpAttributeList = attributes.as_ptr();
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: `command_line` is a mutable NUL-terminated UTF-16 buffer; `startup` is a
        // fully initialized STARTUPINFOEXW whose attribute list (with its handle array) and std
        // handles stay alive for the call; a null environment and directory mean "inherit".
        // bInheritHandles must be TRUE for the handle list, which limits it to `nul`.
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                std::ptr::null(),
                std::ptr::null(),
                (&raw const startup).cast(),
                &mut info,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both handles were just returned by a successful CreateProcessW and are owned
        // by nobody else; the thread handle is closed right away.
        unsafe {
            drop(OwnedHandle::from_raw_handle(info.hThread));
            Ok(OwnedHandle::from_raw_handle(info.hProcess))
        }
    }

    fn open_inheritable_nul() -> io::Result<OwnedHandle> {
        let name: Vec<u16> = "NUL".encode_utf16().chain([0]).collect();
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: `name` is NUL-terminated and `security` is initialized for the call.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &security,
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a valid handle just returned by CreateFileW, owned only here.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    /// A one-entry `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`; borrows the handle array, which must
    /// outlive the list.
    struct HandleListAttribute<'a> {
        /// `usize` words keep the opaque list pointer-aligned.
        buffer: Vec<usize>,
        _handles: &'a [HANDLE],
    }

    impl<'a> HandleListAttribute<'a> {
        fn new(handles: &'a [HANDLE]) -> io::Result<Self> {
            let mut size = 0usize;
            // SAFETY: size query with a null list; it fails with ERROR_INSUFFICIENT_BUFFER and
            // writes the required size.
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size) };
            if size == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
            // SAFETY: `list` points to at least `size` writable, aligned bytes.
            if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let attribute = Self {
                buffer,
                _handles: handles,
            };
            // SAFETY: the list was initialized above; `handles` holds valid inheritable handles
            // and outlives the list (lifetime `'a`).
            let ok = unsafe {
                UpdateProcThreadAttribute(
                    attribute.as_ptr(),
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    std::mem::size_of_val(handles),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(attribute)
        }

        fn as_ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.buffer.as_ptr().cast_mut().cast()
        }
    }

    impl Drop for HandleListAttribute<'_> {
        fn drop(&mut self) {
            // SAFETY: the list was initialized in `new` and is deleted exactly once.
            unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
        }
    }

    pub fn wait(process: &OwnedHandle, timeout_ms: u32) -> io::Result<Option<ExitStatus>> {
        // SAFETY: `process` is a valid process handle owned by the caller.
        if unsafe { WaitForSingleObject(process.as_raw_handle(), timeout_ms) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        let mut code = 0u32;
        // SAFETY: valid process handle and a writable exit code.
        if unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(ExitStatus::from_raw(code)))
    }

    pub fn kill(process: &OwnedHandle) {
        // SAFETY: valid process handle; failure (already exited) is harmless.
        unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    }

    fn invalid(what: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, what.to_owned())
    }

    /// The program is always quoted (it is a path; a `"` can never be part of one).
    fn append_program(out: &mut Vec<u16>, program: &OsStr) -> io::Result<()> {
        let wide: Vec<u16> = program.encode_wide().collect();
        if wide.iter().any(|&c| c == 0 || c == u16::from(b'"')) {
            return Err(invalid("program path contains NUL or a quote"));
        }
        out.push(u16::from(b'"'));
        out.extend_from_slice(&wide);
        out.push(u16::from(b'"'));
        Ok(())
    }

    /// Quotes one argument the way `CommandLineToArgvW` and the MSVC runtime parse it.
    pub(super) fn append_arg(out: &mut Vec<u16>, arg: &OsStr) -> io::Result<()> {
        let wide: Vec<u16> = arg.encode_wide().collect();
        if wide.contains(&0) {
            return Err(invalid("argument contains NUL"));
        }
        let needs_quotes = wide.is_empty()
            || wide
                .iter()
                .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t'));
        if !needs_quotes && !wide.contains(&u16::from(b'"')) {
            out.extend_from_slice(&wide);
            return Ok(());
        }
        out.push(u16::from(b'"'));
        let mut backslashes = 0usize;
        for &c in &wide {
            if c == u16::from(b'\\') {
                backslashes += 1;
                continue;
            }
            if c == u16::from(b'"') {
                // Backslashes before a quote are doubled, plus one to escape the quote.
                out.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2 + 1));
            } else {
                out.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes));
            }
            backslashes = 0;
            out.push(c);
        }
        // Backslashes before the closing quote are doubled.
        out.extend(std::iter::repeat_n(u16::from(b'\\'), backslashes * 2));
        out.push(u16::from(b'"'));
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::OsStr;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    fn quoted(arg: &str) -> String {
        let mut out = Vec::new();
        win::append_arg(&mut out, OsStr::new(arg)).expect("quote");
        String::from_utf16(&out).expect("utf16")
    }

    #[test]
    fn arguments_are_quoted_like_the_msvc_runtime_parses_them() {
        assert_eq!(quoted("--port"), "--port");
        assert_eq!(quoted("6878"), "6878");
        assert_eq!(quoted(""), "\"\"");
        assert_eq!(quoted("a b"), "\"a b\"");
        assert_eq!(quoted(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(quoted(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quoted(r#"a\"b"#), r#""a\\\"b""#);
    }

    #[test]
    fn detached_child_reports_exit_status() {
        let mut cmd = Command::new(r"C:\Windows\System32\cmd.exe");
        cmd.args(["/d", "/c", "exit 7"]).stdin(Stdio::null());
        let mut child = spawn_detached(&mut cmd).expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                assert_eq!(status.code(), Some(7));
                break;
            }
            assert!(Instant::now() < deadline, "child did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn detached_spawn_rejects_environment_changes() {
        let mut cmd = Command::new(r"C:\Windows\System32\cmd.exe");
        cmd.env("SWARMPLAY_TEST", "1");
        assert!(spawn_detached(&mut cmd).is_err());
    }
}
