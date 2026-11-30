//! Replaces the user's home directory with `<HOME>` so the OS account name never reaches
//! on-disk logs, `--diagnose` output or `--collect-logs` archives.
//!
//! One home path shows up in many spellings: backslash and forward-slash separators, doubled
//! backslashes (JSON or escaped debug output), percent-encoded (`file://` URLs, `%20`), and on
//! Windows a different letter case and the 8.3 short form (`NAME~1`). [`HomeScrubber`]
//! precomputes every spelling once and replaces them in a single pass, longest match first.

use std::path::Path;
use std::sync::OnceLock;

const PLACEHOLDER: &str = "<HOME>";

/// A home path shorter than this (`/`, `C:`) would garble every path, so it is never scrubbed.
const MIN_HOME_LEN: usize = 3;

/// Precomputed spellings of one home directory.
#[derive(Debug)]
pub struct HomeScrubber {
    /// Needles as bytes, sorted longest first so the most specific spelling wins.
    needles: Vec<Vec<u8>>,
    /// ASCII-case-insensitive matching (Windows file systems ignore case).
    ignore_ascii_case: bool,
}

impl HomeScrubber {
    /// Builds a scrubber for `home`; matching is case-insensitive on Windows only.
    pub fn new(home: &Path) -> Self {
        Self::with_case(home, cfg!(windows))
    }

    fn with_case(home: &Path, ignore_ascii_case: bool) -> Self {
        let mut bases = Vec::new();
        let home = home.to_string_lossy();
        push_spellings(&mut bases, &home);
        #[cfg(windows)]
        if let Some(short) = short_path(&home) {
            push_spellings(&mut bases, &short);
        }

        let mut needles: Vec<String> = Vec::new();
        for base in bases {
            for encoded in [percent_encode(&base, true), percent_encode(&base, false)] {
                if !needles.contains(&encoded) {
                    needles.push(encoded);
                }
            }
            if !needles.contains(&base) {
                needles.push(base);
            }
        }
        let mut needles: Vec<Vec<u8>> = needles.into_iter().map(String::into_bytes).collect();
        needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
        Self {
            needles,
            ignore_ascii_case,
        }
    }

    /// Returns `text` with every spelling of the home directory replaced by `<HOME>`.
    pub fn scrub(&self, text: &str) -> String {
        if self.needles.is_empty() {
            return text.to_owned();
        }
        let bytes = text.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match self.match_len_at(text, i) {
                Some(len) => {
                    out.extend_from_slice(PLACEHOLDER.as_bytes());
                    i += len;
                }
                None => {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
        }
        // Needles start and end on whole characters, so the output stays valid UTF-8.
        String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
    }

    fn match_len_at(&self, text: &str, at: usize) -> Option<usize> {
        let rest = &text.as_bytes()[at..];
        for needle in &self.needles {
            let Some(head) = rest.get(..needle.len()) else {
                continue;
            };
            let equal = if self.ignore_ascii_case {
                head.eq_ignore_ascii_case(needle)
            } else {
                head == needle.as_slice()
            };
            if !equal {
                continue;
            }
            // `C:\Users\bob` must not eat the start of `C:\Users\bobby`.
            let continues_name = text
                .get(at + needle.len()..)
                .and_then(|tail| tail.chars().next())
                .is_some_and(char::is_alphanumeric);
            if !continues_name {
                return Some(needle.len());
            }
        }
        None
    }
}

/// Adds the separator variants of `path` (as given, forward slashes, doubled backslashes).
fn push_spellings(out: &mut Vec<String>, path: &str) {
    let path = path.trim_end_matches(['/', '\\']);
    if path.len() < MIN_HOME_LEN {
        return;
    }
    let mut variants = vec![path.to_owned()];
    if path.contains('\\') {
        variants.push(path.replace('\\', "/"));
        variants.push(path.replace('\\', "\\\\"));
    }
    for v in variants {
        if !out.contains(&v) {
            out.push(v);
        }
    }
}

/// Percent-encodes everything except unreserved characters and path separators.
fn percent_encode(text: &str, upper: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b'\\' | b':')
        {
            out.push(char::from(b));
        } else if upper {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

/// Resolves the 8.3 short form of `path` (`C:\Users\NAME~1`); `None` when it equals the long
/// form or the file system has no short names.
#[cfg(windows)]
fn short_path(path: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and `buf` is writable for `buf.len()` UTF-16 units.
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if len == 0 || len as usize >= buf.len() {
        return None;
    }
    let short = String::from_utf16_lossy(&buf[..len as usize]);
    (short != path).then_some(short)
}

/// Scrubs the current user's home directory (resolved once per process).
pub fn scrub_home(text: &str) -> String {
    static SCRUBBER: OnceLock<Option<HomeScrubber>> = OnceLock::new();
    SCRUBBER
        .get_or_init(|| directories::BaseDirs::new().map(|dirs| HomeScrubber::new(dirs.home_dir())))
        .as_ref()
        .map_or_else(|| text.to_owned(), |s| s.scrub(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub_with(text: &str, home: &str, ignore_case: bool) -> String {
        HomeScrubber::with_case(Path::new(home), ignore_case).scrub(text)
    }

    #[test]
    fn unix_home_is_scrubbed_case_sensitively() {
        assert_eq!(
            scrub_with(
                "data: /home/someone/.local/share/swarmplay, log /home/someone/x",
                "/home/someone/",
                false
            ),
            "data: <HOME>/.local/share/swarmplay, log <HOME>/x"
        );
        assert_eq!(
            scrub_with("/HOME/SOMEONE/x", "/home/someone", false),
            "/HOME/SOMEONE/x"
        );
        assert_eq!(scrub_with("/usr/bin/mpv", "/", false), "/usr/bin/mpv");
    }

    #[test]
    fn separator_variants_are_scrubbed() {
        let home = r"C:\Users\someone";
        assert_eq!(
            scrub_with(
                r"C:\Users\someone\AppData and C:/Users/someone/AppData",
                home,
                false
            ),
            r"<HOME>\AppData and <HOME>/AppData"
        );
        assert_eq!(
            scrub_with(r#"{"p":"C:\\Users\\someone\\AppData"}"#, home, false),
            r#"{"p":"<HOME>\\AppData"}"#
        );
    }

    #[test]
    fn percent_encoded_variants_are_scrubbed() {
        assert_eq!(
            scrub_with(
                "file:///C:/Users/some%20one/x.m3u8",
                r"C:\Users\some one",
                false
            ),
            "file:///<HOME>/x.m3u8"
        );
        assert_eq!(
            scrub_with(
                "/home/j\u{f6}rg/x and /home/j%C3%B6rg/y and /home/j%c3%b6rg/z",
                "/home/j\u{f6}rg",
                false
            ),
            "<HOME>/x and <HOME>/y and <HOME>/z"
        );
    }

    #[test]
    fn case_insensitive_matching_when_enabled() {
        assert_eq!(
            scrub_with(r"c:\users\SOMEONE\x", r"C:\Users\someone", true),
            r"<HOME>\x"
        );
        assert_eq!(
            scrub_with("C:/USERS/someone/x", r"C:\Users\someone", true),
            "<HOME>/x"
        );
    }

    #[test]
    fn similar_account_names_are_not_partially_replaced() {
        assert_eq!(
            scrub_with(r"C:\Users\bobby\x", r"C:\Users\bob", false),
            r"C:\Users\bobby\x"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_scrubber_ignores_case_by_default() {
        let scrubber = HomeScrubber::new(Path::new(r"C:\Users\someone"));
        assert_eq!(scrubber.scrub(r"c:\users\SOMEONE\x"), r"<HOME>\x");
    }

    #[cfg(windows)]
    #[test]
    fn windows_short_name_is_scrubbed() {
        let dir = std::env::temp_dir().join("swarmplay-home-scrub-long-directory-name");
        std::fs::create_dir_all(&dir).expect("create dir");
        let long = dir.to_string_lossy().into_owned();
        // 8.3 names may be disabled on the volume; nothing to verify then.
        if let Some(short) = short_path(&long) {
            assert!(short.contains('~'), "{short}");
            let scrubber = HomeScrubber::new(&dir);
            assert_eq!(
                scrubber.scrub(&format!(r"{short}\mpv.conf")),
                r"<HOME>\mpv.conf"
            );
            assert_eq!(
                scrubber.scrub(&format!(r"{long}\mpv.conf")),
                r"<HOME>\mpv.conf"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
