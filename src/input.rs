//! Safety-hardened playback input parsing and log redaction.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;

use url::{Url, form_urlencoded};

use crate::ip_mask::{IpAliases, mask_ip_addresses};

/// Maximum accepted length of a raw playback input in bytes.
pub const MAX_INPUT_LEN: usize = 4096;

/// Target Outpace HTTP endpoint selected for a validated playback input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackRoute {
    /// Direct Outpace native MPEG-TS endpoint (`/streams/ace/<id>`).
    Native {
        playback_path: String,
        status_path: String,
        display_id: String,
    },
    /// Outpace Ace-compatible endpoint (`/ace/getstream?...`).
    Compat {
        playback_path: String,
        compat_json_path: String,
        display_id: String,
    },
}

/// Validated playback request ready to pass programmatically to Outpace and mpv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackTarget {
    pub raw_masked: String,
    pub route: PlaybackRoute,
}

impl PlaybackTarget {
    /// Returns the relative HTTP path on Outpace for MPEG-TS playback.
    pub fn playback_path(&self) -> &str {
        match &self.route {
            PlaybackRoute::Native { playback_path, .. }
            | PlaybackRoute::Compat { playback_path, .. } => playback_path,
        }
    }

    /// Returns the native `/status` path when routed natively.
    pub fn status_path(&self) -> Option<&str> {
        match &self.route {
            PlaybackRoute::Native { status_path, .. } => Some(status_path),
            PlaybackRoute::Compat { .. } => None,
        }
    }

    /// Returns the compat `format=json` lease path when routed through `/ace/getstream`.
    pub fn compat_json_path(&self) -> Option<&str> {
        match &self.route {
            PlaybackRoute::Compat {
                compat_json_path, ..
            } => Some(compat_json_path),
            PlaybackRoute::Native { .. } => None,
        }
    }

    /// Returns a safe, non-sensitive display identifier.
    pub fn display_id(&self) -> &str {
        match &self.route {
            PlaybackRoute::Native { display_id, .. } | PlaybackRoute::Compat { display_id, .. } => {
                display_id
            }
        }
    }
}

/// Errors produced when validating untrusted playback input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    Empty,
    TooLong { len: usize, max: usize },
    ControlCharacter,
    Whitespace,
    InvalidCharacters,
    UnsupportedScheme(String),
    InvalidSelector(String),
    InvalidTargetUrl(String),
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "playback input is empty"),
            Self::TooLong { len, max } => {
                write!(
                    f,
                    "playback input exceeds maximum length ({len} > {max} bytes)"
                )
            }
            Self::ControlCharacter => {
                write!(f, "playback input contains control characters or newlines")
            }
            Self::Whitespace => write!(f, "playback input contains internal whitespace"),
            Self::InvalidCharacters => {
                write!(f, "playback input contains disallowed characters")
            }
            Self::UnsupportedScheme(scheme) => {
                write!(f, "unsupported URI scheme: {scheme}")
            }
            Self::InvalidSelector(reason) => write!(f, "invalid stream selector: {reason}"),
            Self::InvalidTargetUrl(reason) => write!(f, "invalid target URL: {reason}"),
        }
    }
}

impl Error for InputError {}

/// Parses and safety-validates an untrusted CLI argument or `acestream://` URI.
pub fn parse_playback_input(raw: &str) -> Result<PlaybackTarget, InputError> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(InputError::ControlCharacter);
    }

    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(InputError::Empty);
    }
    if trimmed.len() > MAX_INPUT_LEN {
        return Err(InputError::TooLong {
            len: trimmed.len(),
            max: MAX_INPUT_LEN,
        });
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(InputError::Whitespace);
    }
    if !trimmed.bytes().all(is_safe_uri_byte) {
        return Err(InputError::InvalidCharacters);
    }

    let raw_masked = mask_sensitive(trimmed);
    let route = if is_hex40(trimmed) {
        let lower = trimmed.to_ascii_lowercase();
        PlaybackRoute::Native {
            playback_path: format!("/streams/ace/{lower}"),
            status_path: format!("/streams/ace/{lower}/status"),
            display_id: format!("cid:{lower}"),
        }
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "acestream://") {
        parse_acestream_authority(rest)?
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "acestream:?") {
        parse_acestream_query(rest)?
    } else if strip_prefix_ignore_ascii_case(trimmed, "magnet:").is_some() {
        parse_bare_magnet(trimmed)?
    } else if strip_prefix_ignore_ascii_case(trimmed, "http://").is_some()
        || strip_prefix_ignore_ascii_case(trimmed, "https://").is_some()
    {
        parse_bare_http(trimmed)?
    } else if let Some(scheme) = extract_scheme(trimmed) {
        return Err(InputError::UnsupportedScheme(scheme.to_ascii_lowercase()));
    } else {
        return Err(InputError::InvalidSelector(
            "expected 40-hex id, acestream://, magnet:, or http(s):// URL".to_owned(),
        ));
    };

    Ok(PlaybackTarget { raw_masked, route })
}

fn parse_acestream_authority(rest: &str) -> Result<PlaybackRoute, InputError> {
    let without_fragment = strip_fragment(rest);
    if without_fragment.is_empty() {
        return Err(InputError::InvalidSelector(
            "missing selector after acestream://".to_owned(),
        ));
    }

    let (raw_id, query_opt) = match without_fragment.split_once('?') {
        Some((id, q)) => (id, Some(q)),
        None => (without_fragment, None),
    };
    let id = raw_id.strip_suffix('/').unwrap_or(raw_id);
    if id.is_empty() {
        return Err(InputError::InvalidSelector(
            "empty stream id after acestream://".to_owned(),
        ));
    }

    let pairs = match query_opt {
        Some(q) if !q.is_empty() => parse_unique_query_pairs(q)?,
        _ => Vec::new(),
    };

    let only_default_index =
        pairs.is_empty() || (pairs.len() == 1 && pairs[0].0 == "index" && pairs[0].1 == "0");

    if is_hex40(id) && only_default_index {
        let lower = id.to_ascii_lowercase();
        return Ok(PlaybackRoute::Native {
            playback_path: format!("/streams/ace/{lower}"),
            status_path: format!("/streams/ace/{lower}/status"),
            display_id: format!("cid:{lower}"),
        });
    }

    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("id", id);
    for (k, v) in &pairs {
        if !k.eq_ignore_ascii_case("format") && !k.eq_ignore_ascii_case("id") {
            ser.append_pair(k, v);
        }
    }
    let query = ser.finish();
    Ok(PlaybackRoute::Compat {
        playback_path: format!("/ace/getstream?{query}&format="),
        compat_json_path: format!("/ace/getstream?{query}&format=json"),
        display_id: format!("compat:{}", mask_sensitive(id)),
    })
}

fn parse_acestream_query(rest: &str) -> Result<PlaybackRoute, InputError> {
    let without_fragment = strip_fragment(rest);
    if without_fragment.is_empty() {
        return Err(InputError::InvalidSelector(
            "empty query after acestream:?".to_owned(),
        ));
    }

    let pairs = parse_unique_query_pairs(without_fragment)?;
    if pairs.is_empty() {
        return Err(InputError::InvalidSelector(
            "missing query parameters after acestream:?".to_owned(),
        ));
    }

    if let Some((_, content_id)) = pairs.iter().find(|(k, _)| k == "content_id") {
        let only_cid_or_index0 = pairs
            .iter()
            .all(|(k, v)| k == "content_id" || (k == "index" && v == "0"));
        if is_hex40(content_id) && only_cid_or_index0 {
            let lower = content_id.to_ascii_lowercase();
            return Ok(PlaybackRoute::Native {
                playback_path: format!("/streams/ace/cid:{lower}"),
                status_path: format!("/streams/ace/cid:{lower}/status"),
                display_id: format!("cid:{lower}"),
            });
        }
    }

    if let Some((_, infohash)) = pairs.iter().find(|(k, _)| k == "infohash") {
        let only_ih_or_index0 = pairs
            .iter()
            .all(|(k, v)| k == "infohash" || (k == "index" && v == "0"));
        if is_hex40(infohash) && only_ih_or_index0 {
            let lower = infohash.to_ascii_lowercase();
            return Ok(PlaybackRoute::Native {
                playback_path: format!("/streams/ace/ih:{lower}"),
                status_path: format!("/streams/ace/ih:{lower}/status"),
                display_id: format!("ih:{lower}"),
            });
        }
    }

    if let Some((_, target_url)) = pairs.iter().find(|(k, _)| k == "url") {
        validate_http_url(target_url)?;
    }
    if let Some((_, magnet)) = pairs.iter().find(|(k, _)| k == "magnet") {
        validate_magnet_url(magnet)?;
    }

    let mut ser = form_urlencoded::Serializer::new(String::new());
    for (k, v) in &pairs {
        if !k.eq_ignore_ascii_case("format") {
            ser.append_pair(k, v);
        }
    }
    let encoded = ser.finish();
    if encoded.is_empty() {
        return Err(InputError::InvalidSelector(
            "no forwarding selector parameters remain".to_owned(),
        ));
    }

    let display_id = if pairs.iter().any(|(k, _)| k == "url") {
        "compat:url".to_owned()
    } else if pairs.iter().any(|(k, _)| k == "magnet") {
        "compat:magnet".to_owned()
    } else {
        "compat:query".to_owned()
    };

    Ok(PlaybackRoute::Compat {
        playback_path: format!("/ace/getstream?{encoded}&format="),
        compat_json_path: format!("/ace/getstream?{encoded}&format=json"),
        display_id,
    })
}

fn parse_bare_magnet(raw: &str) -> Result<PlaybackRoute, InputError> {
    validate_magnet_url(raw)?;
    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("magnet", raw);
    let encoded = ser.finish();
    Ok(PlaybackRoute::Compat {
        playback_path: format!("/ace/getstream?{encoded}&format="),
        compat_json_path: format!("/ace/getstream?{encoded}&format=json"),
        display_id: "compat:magnet".to_owned(),
    })
}

fn parse_bare_http(raw: &str) -> Result<PlaybackRoute, InputError> {
    validate_http_url(raw)?;
    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("url", raw);
    let encoded = ser.finish();
    Ok(PlaybackRoute::Compat {
        playback_path: format!("/ace/getstream?{encoded}&format="),
        compat_json_path: format!("/ace/getstream?{encoded}&format=json"),
        display_id: "compat:url".to_owned(),
    })
}

fn parse_unique_query_pairs(query: &str) -> Result<Vec<(String, String)>, InputError> {
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        if k.is_empty() {
            return Err(InputError::InvalidSelector(
                "empty query parameter key".to_owned(),
            ));
        }
        let key = k.into_owned();
        if !seen.insert(key.clone()) {
            return Err(InputError::InvalidSelector(format!(
                "duplicate query parameter: {key}"
            )));
        }
        pairs.push((key, v.into_owned()));
    }
    Ok(pairs)
}

fn validate_http_url(candidate: &str) -> Result<(), InputError> {
    let parsed =
        Url::parse(candidate).map_err(|err| InputError::InvalidTargetUrl(err.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return Err(InputError::InvalidTargetUrl(
            "target URL must use http:// or https:// with a host".to_owned(),
        ));
    }
    Ok(())
}

fn validate_magnet_url(candidate: &str) -> Result<(), InputError> {
    let parsed =
        Url::parse(candidate).map_err(|err| InputError::InvalidTargetUrl(err.to_string()))?;
    if parsed.scheme() != "magnet" || parsed.query().unwrap_or("").is_empty() {
        return Err(InputError::InvalidTargetUrl(
            "invalid magnet URI".to_owned(),
        ));
    }
    Ok(())
}

fn strip_fragment(s: &str) -> &str {
    match s.split_once('#') {
        Some((before, _)) => before,
        None => s,
    }
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    // Compare raw bytes so a non-ASCII `s` is never sliced inside a UTF-8 sequence.
    // A successful match against an ASCII `prefix` always ends on a char boundary.
    if starts_with_ignore_ascii_case(s, prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn extract_scheme(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b':' {
            return Some(&s[..idx]);
        }
        if !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
            return None;
        }
    }
    None
}

fn is_hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_safe_uri_byte(b: u8) -> bool {
    b.is_ascii_graphic()
        && !matches!(
            b,
            b'"' | b'\'' | b'`' | b'<' | b'>' | b'|' | b';' | b'\\' | b'{' | b'}' | b'^'
        )
}

/// Masks sensitive stream identifiers (40-hex tokens), `url=` / `magnet=` / `dn=` query
/// parameter values, and stream/channel titles or categories so they never leak into logs.
///
/// Non-loopback IPv4/IPv6 addresses are replaced with aliases (`peer-N`) that are stable only
/// within this one call; use [`mask_sensitive_with`] to keep aliases stable across many lines.
pub fn mask_sensitive(input: &str) -> String {
    mask_sensitive_with(input, &IpAliases::new())
}

/// Like [`mask_sensitive`], but draws IP aliases from a shared table (one per log writer).
pub fn mask_sensitive_with(input: &str, ip_aliases: &IpAliases) -> String {
    let redacted_params = mask_sensitive_query_params(input);
    let redacted_json = mask_json_metadata(&redacted_params);
    let redacted_lines = mask_plain_metadata(&redacted_json);
    let redacted_ids = mask_hex40_tokens(&redacted_lines);
    mask_ip_addresses(&redacted_ids, ip_aliases)
}

fn mask_sensitive_query_params(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    let bytes = input.as_bytes();

    while idx < bytes.len() {
        let prev_ok =
            idx == 0 || matches!(bytes[idx - 1], b'?' | b'&' | b' ' | b'\t' | b'\n' | b'\r');

        let matched_len = if prev_ok {
            if starts_with_ignore_ascii_case(&input[idx..], "url=") {
                Some(4)
            } else if starts_with_ignore_ascii_case(&input[idx..], "magnet=") {
                Some(7)
            } else if starts_with_ignore_ascii_case(&input[idx..], "dn=") {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(key_len) = matched_len {
            out.push_str(&input[idx..idx + key_len]);
            out.push_str("<redacted>");
            idx += key_len;
            while idx < bytes.len()
                && !matches!(bytes[idx], b'&' | b'#' | b' ' | b'\t' | b'\n' | b'\r')
            {
                idx += 1;
            }
        } else {
            let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            idx += ch.len_utf8();
        }
    }

    out
}

fn is_redacted_metadata_json_key(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "title"
            | "icy_name"
            | "icy-name"
            | "icy_title"
            | "icy-title"
            | "media_title"
            | "media-title"
            | "channel"
            | "channel_name"
            | "stream_name"
            | "stream_title"
            | "categories"
    )
}

fn parse_json_string_end(input: &str, open_quote_idx: usize) -> Option<usize> {
    let mut i = open_quote_idx + 1;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn skip_ascii_ws(input: &str, mut idx: usize) -> usize {
    let bytes = input.as_bytes();
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    idx
}

fn parse_json_array_end(input: &str, open_bracket_idx: usize) -> Option<usize> {
    let mut i = open_bracket_idx + 1;
    let bytes = input.as_bytes();
    let mut depth = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = parse_json_string_end(input, i)? + 1;
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn mask_json_metadata(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'"'
            && let Some(key_close) = parse_json_string_end(input, idx)
        {
            let key = &input[idx + 1..key_close];
            let after_key = skip_ascii_ws(input, key_close + 1);
            if bytes.get(after_key) == Some(&b':') && is_redacted_metadata_json_key(key) {
                let val_start = skip_ascii_ws(input, after_key + 1);
                if key.eq_ignore_ascii_case("categories")
                    && bytes.get(val_start) == Some(&b'[')
                    && let Some(arr_end) = parse_json_array_end(input, val_start)
                {
                    out.push_str(&input[idx..val_start]);
                    let inner = input[val_start + 1..arr_end].trim();
                    if inner.is_empty() {
                        out.push_str("[]");
                    } else {
                        out.push_str(r#"["<redacted>"]"#);
                    }
                    idx = arr_end + 1;
                    continue;
                }
                if bytes.get(val_start) == Some(&b'"')
                    && let Some(val_end) = parse_json_string_end(input, val_start)
                {
                    out.push_str(&input[idx..val_start]);
                    out.push_str(r#""<redacted>""#);
                    idx = val_end + 1;
                    continue;
                }
            }
            out.push_str(&input[idx..=key_close]);
            idx = key_close + 1;
            continue;
        }
        let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }

    out
}

fn mask_plain_metadata(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for chunk in input.split_inclusive('\n') {
        let (line, newline) = match chunk.strip_suffix('\n') {
            Some(stripped) => (stripped, "\n"),
            None => (chunk, ""),
        };
        let (line_no_cr, cr) = match line.strip_suffix('\r') {
            Some(stripped) => (stripped, "\r"),
            None => (line, ""),
        };
        out.push_str(&mask_plain_line(line_no_cr));
        out.push_str(cr);
        out.push_str(newline);
    }
    out
}

fn mask_plain_line(line: &str) -> String {
    let mut current = line.to_owned();

    // Redact whole-line header/tag formats such as `icy-title: Name` or ` media-title: Name`.
    for prefix in [
        "icy-title:",
        "icy_title:",
        "icy-name:",
        "icy_name:",
        "media-title:",
        "media_title:",
        "stream-title:",
        "stream_title:",
        "stream-name:",
        "stream_name:",
        "channel-name:",
        "channel_name:",
    ] {
        current = redact_rest_after_label(&current, prefix, |prev| {
            prev.is_ascii_whitespace() || matches!(prev, b'[' | b']' | b':' | b',')
        });
    }

    // mpv `File tags:` emits ` Title: Channel Name`; once written to a log file the line is
    // prefixed (`[ts] [stdout]  Title: ...`), so match any whitespace-preceded `title:`.
    // `-title:` / `_title:` forms were handled above (`-`/`_` are not whitespace).
    current = redact_rest_after_label(&current, "title:", |prev| prev.is_ascii_whitespace());

    // Redact inline `title=...`, `channel=...`, `categories=[...]` while preserving `--title=Swarmplay`.
    let mut result = String::with_capacity(current.len());
    let bytes = current.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let boundary_ok = idx == 0
            || bytes[idx - 1].is_ascii_whitespace()
            || matches!(bytes[idx - 1], b',' | b'(' | b'[' | b';');
        if boundary_ok {
            let mut replaced = false;
            for key in [
                "title=",
                "media_title=",
                "media-title=",
                "channel_name=",
                "stream_name=",
            ] {
                if starts_with_ignore_ascii_case(&current[idx..], key) {
                    let val_start = idx + key.len();
                    if key.eq_ignore_ascii_case("title=")
                        && current[val_start..].starts_with("Swarmplay")
                    {
                        break;
                    }
                    result.push_str(&current[idx..val_start]);
                    if bytes.get(val_start) == Some(&b'"')
                        && let Some(val_end) = parse_json_string_end(&current, val_start)
                    {
                        result.push_str(r#""<redacted>""#);
                        idx = val_end + 1;
                    } else {
                        result.push_str("<redacted>");
                        idx = val_start;
                        while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
                            idx += 1;
                        }
                    }
                    replaced = true;
                    break;
                }
            }
            if replaced {
                continue;
            }
            if starts_with_ignore_ascii_case(&current[idx..], "categories=") {
                let val_start = idx + "categories=".len();
                result.push_str(&current[idx..val_start]);
                if bytes.get(val_start) == Some(&b'[')
                    && let Some(arr_end) = parse_json_array_end(&current, val_start)
                {
                    result.push_str("[<redacted>]");
                    idx = arr_end + 1;
                } else {
                    result.push_str("<redacted>");
                    idx = val_start;
                    while idx < bytes.len() && !bytes[idx].is_ascii_whitespace() {
                        idx += 1;
                    }
                }
                continue;
            }
        }
        let ch = current[idx..].chars().next().expect("valid utf-8 boundary");
        result.push(ch);
        idx += ch.len_utf8();
    }

    result
}

/// Replaces everything after the first boundary-qualified occurrence of the ASCII `label`
/// with ` <redacted>`. `boundary` receives the byte preceding the match (a match at index 0
/// always qualifies). Values that start with `Swarmplay` (our own window title) are kept.
fn redact_rest_after_label(line: &str, label: &str, boundary: impl Fn(u8) -> bool) -> String {
    let bytes = line.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = find_ascii_case_insensitive(&line[search_from..], label) {
        let pos = search_from + rel;
        let end = pos + label.len(); // ASCII match => char boundary
        if pos == 0 || boundary(bytes[pos - 1]) {
            if line[end..].trim_start().starts_with("Swarmplay") {
                return line.to_owned();
            }
            return format!("{} <redacted>", &line[..end]);
        }
        search_from = end;
    }
    line.to_owned()
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    // Byte-wise search: `needle` is ASCII, so a match starts and ends on char boundaries.
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

fn mask_hex40_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx].is_ascii_hexdigit() {
            let start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_hexdigit() {
                idx += 1;
            }
            let run = &input[start..idx];
            if run.len() == 40 {
                out.push_str(&run[..4]);
                out.push_str("...");
                out.push_str(&run[36..]);
            } else {
                out.push_str(run);
            }
        } else {
            let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            idx += ch.len_utf8();
        }
    }

    out
}

/// ASCII case-insensitive prefix check that never slices `haystack` by a byte index,
/// so it is safe on arbitrary UTF-8 (Cyrillic titles, `©` in `mpv --version`, emoji).
fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let hay = haystack.as_bytes();
    let pat = needle.as_bytes();
    hay.len() >= pat.len() && hay[..pat.len()].eq_ignore_ascii_case(pat)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_HEX_LOWER: &str = "0123456789abcdef0123456789abcdef01234567";
    const SAMPLE_HEX_UPPER: &str = "0123456789ABCDEF0123456789ABCDEF01234567";

    #[test]
    fn parses_bare_40_hex_and_normalizes_case() {
        let target = parse_playback_input(SAMPLE_HEX_UPPER).expect("valid 40-hex");
        assert_eq!(
            target.route,
            PlaybackRoute::Native {
                playback_path: format!("/streams/ace/{SAMPLE_HEX_LOWER}"),
                status_path: format!("/streams/ace/{SAMPLE_HEX_LOWER}/status"),
                display_id: format!("cid:{SAMPLE_HEX_LOWER}"),
            }
        );
        assert_eq!(target.raw_masked, "0123...4567");
    }

    #[test]
    fn parses_acestream_authority_forms() {
        let uri = format!("acestream://{SAMPLE_HEX_UPPER}?index=0#frag");
        let target = parse_playback_input(&uri).expect("valid acestream authority");
        assert_eq!(
            target.route,
            PlaybackRoute::Native {
                playback_path: format!("/streams/ace/{SAMPLE_HEX_LOWER}"),
                status_path: format!("/streams/ace/{SAMPLE_HEX_LOWER}/status"),
                display_id: format!("cid:{SAMPLE_HEX_LOWER}"),
            }
        );

        let non_zero_idx = format!("acestream://{SAMPLE_HEX_LOWER}?index=2");
        let compat = parse_playback_input(&non_zero_idx).expect("valid non-zero index");
        assert!(matches!(compat.route, PlaybackRoute::Compat { .. }));
        assert_eq!(
            compat.playback_path(),
            format!("/ace/getstream?id={SAMPLE_HEX_LOWER}&index=2&format=")
        );
        assert_eq!(
            compat.compat_json_path(),
            Some(format!("/ace/getstream?id={SAMPLE_HEX_LOWER}&index=2&format=json").as_str())
        );
    }

    #[test]
    fn parses_acestream_query_forms() {
        let cid = format!("acestream:?content_id={SAMPLE_HEX_UPPER}");
        let cid_target = parse_playback_input(&cid).expect("valid content_id");
        assert_eq!(
            cid_target.playback_path(),
            format!("/streams/ace/cid:{SAMPLE_HEX_LOWER}")
        );
        assert_eq!(
            cid_target.status_path(),
            Some(format!("/streams/ace/cid:{SAMPLE_HEX_LOWER}/status").as_str())
        );

        let ih = format!("acestream:?infohash={SAMPLE_HEX_UPPER}");
        let ih_target = parse_playback_input(&ih).expect("valid infohash");
        assert_eq!(
            ih_target.playback_path(),
            format!("/streams/ace/ih:{SAMPLE_HEX_LOWER}")
        );
        assert_eq!(
            ih_target.status_path(),
            Some(format!("/streams/ace/ih:{SAMPLE_HEX_LOWER}/status").as_str())
        );

        let url_form = "acestream:?url=https%3A%2F%2Fexample.com%2Fstream.acelive";
        let url_target = parse_playback_input(url_form).expect("valid url param");
        assert_eq!(
            url_target.playback_path(),
            "/ace/getstream?url=https%3A%2F%2Fexample.com%2Fstream.acelive&format="
        );
        assert_eq!(url_target.raw_masked, "acestream:?url=<redacted>");

        let magnet_form =
            format!("acestream:?magnet=magnet%3A%3Fxt%3Durn%3Abtih%3A{SAMPLE_HEX_LOWER}");
        let magnet_target = parse_playback_input(&magnet_form).expect("valid magnet param");
        assert!(
            magnet_target
                .playback_path()
                .starts_with("/ace/getstream?magnet=")
        );
        assert_eq!(magnet_target.raw_masked, "acestream:?magnet=<redacted>");
    }

    #[test]
    fn parses_bare_magnet_and_http_urls() {
        let magnet = format!("magnet:?xt=urn:btih:{SAMPLE_HEX_LOWER}&dn=example");
        let m_target = parse_playback_input(&magnet).expect("valid bare magnet");
        assert!(
            m_target
                .playback_path()
                .starts_with("/ace/getstream?magnet=")
        );
        assert!(m_target.playback_path().ends_with("&format="));

        let http = "https://example.com/live/sample.acelive";
        let h_target = parse_playback_input(http).expect("valid bare https");
        assert_eq!(
            h_target.playback_path(),
            "/ace/getstream?url=https%3A%2F%2Fexample.com%2Flive%2Fsample.acelive&format="
        );
    }

    #[test]
    fn rejects_hostile_and_unsupported_inputs() {
        assert_eq!(parse_playback_input(""), Err(InputError::Empty));
        assert_eq!(parse_playback_input("   "), Err(InputError::Empty));

        let oversized = format!("https://example.com/{}", "a".repeat(MAX_INPUT_LEN));
        assert!(matches!(
            parse_playback_input(&oversized),
            Err(InputError::TooLong { .. })
        ));

        for bad in [
            format!("acestream://{SAMPLE_HEX_LOWER}\0"),
            format!("acestream://{SAMPLE_HEX_LOWER}\r\n"),
            format!("acestream://{SAMPLE_HEX_LOWER} --evil"),
            format!("acestream://{SAMPLE_HEX_LOWER};calc"),
            format!("acestream://{SAMPLE_HEX_LOWER}|cat"),
            "acestream://`whoami`".to_owned(),
            "acestream://\"quoted\"".to_owned(),
        ] {
            assert!(parse_playback_input(&bad).is_err(), "must reject {bad:?}");
        }

        assert_eq!(
            parse_playback_input("file:///etc/passwd"),
            Err(InputError::UnsupportedScheme("file".to_owned()))
        );
        assert_eq!(
            parse_playback_input("javascript:alert(1)"),
            Err(InputError::UnsupportedScheme("javascript".to_owned()))
        );
        assert_eq!(
            parse_playback_input("data:text/plain,hello"),
            Err(InputError::UnsupportedScheme("data".to_owned()))
        );
        assert!(matches!(
            parse_playback_input("acestream:?url=file%3A%2F%2F%2Fetc%2Fpasswd"),
            Err(InputError::InvalidTargetUrl(_))
        ));
        assert!(matches!(
            parse_playback_input(&format!(
                "acestream:?content_id={SAMPLE_HEX_LOWER}&content_id={SAMPLE_HEX_LOWER}"
            )),
            Err(InputError::InvalidSelector(_))
        ));
    }

    #[test]
    fn mask_sensitive_redacts_hex40_and_query_secrets() {
        let msg = format!(
            "opening acestream://{SAMPLE_HEX_LOWER} and GET /ace/getstream?url=https%3A%2F%2Fexample.com%2Fa&format= with magnet=magnet%3A%3Fxt%3D1"
        );
        let masked = mask_sensitive(&msg);
        assert!(!masked.contains(SAMPLE_HEX_LOWER));
        assert!(masked.contains("0123...4567"));
        assert!(masked.contains("url=<redacted>&format="));
        assert!(masked.contains("magnet=<redacted>"));

        // 64-hex SHA-256 digests are not truncated as 40-hex stream IDs.
        let sha256 = "e8ca0d7931149bb4412fad5efc65decc81f46b31d030c85a222012068a4f5a4a";
        assert_eq!(mask_sensitive(sha256), sha256);
    }

    #[test]
    fn ascii_case_helpers_are_safe_on_multibyte_text() {
        // `©` is two bytes; byte index 11 falls inside it (the original panic).
        let copyright = "mpv v0.40 ©2000-2026 mpv/MPlayer/mplayer2 projects";
        assert!(!starts_with_ignore_ascii_case(copyright, "mpv v0.40 ©X"));
        assert!(starts_with_ignore_ascii_case(copyright, "MPV V0.40 "));
        assert!(!starts_with_ignore_ascii_case("©", "title:"));
        assert!(!starts_with_ignore_ascii_case("Кан", "url="));
        assert_eq!(
            find_ascii_case_insensitive("Канал ICY-TITLE: x", "icy-title:"),
            Some(11)
        );
        assert_eq!(find_ascii_case_insensitive("🎥🎥🎥", "title:"), None);
        assert_eq!(find_ascii_case_insensitive("é", "title:"), None);
        assert_eq!(
            strip_prefix_ignore_ascii_case("ACESTREAM:Ж", "acestream:"),
            Some("Ж")
        );
        assert_eq!(strip_prefix_ignore_ascii_case("Ж", "a"), None);
        assert_eq!(
            strip_prefix_ignore_ascii_case("аcestream:", "acestream:"),
            None
        );
    }

    #[test]
    fn mask_sensitive_never_panics_on_non_ascii_text() {
        let samples = [
            "mpv v0.40.0-dev Copyright © 2000-2026 mpv/MPlayer/mplayer2 projects",
            "©",
            "a©",
            "Синтетический канал — тест 🎥 ✓",
            "🎥🎥 url=🎥 magnet=© dn=Ж title=Ж categories=[Ж]",
            "\"title\":\"Ж\u{301}\\\"🎥\" \"categories\":[\"©\"]",
            "\"title\": \"unterminated ©",
            "icy-title:🎥",
            " Title:©",
            "ж\r\nicy-name: Канал\r\n©\n",
        ];
        for sample in samples {
            let masked = mask_sensitive(sample);
            assert!(!masked.is_empty() || sample.is_empty());
        }
        // Every possible prefix of a mixed string (cuts at every char boundary).
        let mixed = "©Кан title=Ж 🎥 0123456789abcdef0123456789abcdef01234567é";
        for (cut, _) in mixed.char_indices() {
            let _ = mask_sensitive(&mixed[..cut]);
            let _ = mask_sensitive(&mixed[cut..]);
        }
    }

    #[test]
    fn mask_sensitive_masks_hex40_adjacent_to_non_ascii() {
        let cases = [
            format!("Канал{SAMPLE_HEX_LOWER}Канал"),
            format!("©{SAMPLE_HEX_LOWER}©"),
            format!("🎥{SAMPLE_HEX_UPPER}🎥"),
            format!("поток «{SAMPLE_HEX_LOWER}» ✓"),
            format!("é/streams/ace/{SAMPLE_HEX_LOWER}/status"),
        ];
        for case in &cases {
            let masked = mask_sensitive(case);
            assert!(!masked.contains(SAMPLE_HEX_LOWER), "leaked: {masked}");
            assert!(!masked.contains(SAMPLE_HEX_UPPER), "leaked: {masked}");
            assert!(masked.contains("..."), "not masked: {masked}");
        }
        assert_eq!(
            mask_sensitive(&format!("Канал {SAMPLE_HEX_LOWER} ©")),
            "Канал 0123...4567 ©"
        );
    }

    #[test]
    fn mask_sensitive_redacts_cyrillic_and_emoji_titles() {
        let json = r#"{"phase":"playing","metadata":{"title":"Синтетический канал 🎥","categories":["новости","©"]}}"#;
        let masked = mask_sensitive(json);
        assert!(!masked.contains("Синтетический"));
        assert!(!masked.contains("новости"));
        assert!(masked.contains(r#""title":"<redacted>""#));
        assert!(masked.contains(r#""categories":["<redacted>"]"#));

        let lines = "[ffmpeg] icy-title: Синтетический канал ©\n  Title: Канал 🎥\nmedia-title: Тест\nstarting title=\"Канал ✓\" categories=[\"спорт\"]";
        let masked = mask_sensitive(lines);
        for leaked in ["Синтетический", "Канал", "Тест", "спорт", "🎥", "✓"]
        {
            assert!(!masked.contains(leaked), "leaked {leaked}: {masked}");
        }
        assert!(masked.contains("icy-title: <redacted>"));
    }

    #[test]
    fn parse_rejects_non_ascii_input_without_panicking() {
        let inputs = [
            "©".to_owned(),
            "acestream://©".to_owned(),
            "acestream://Канал".to_owned(),
            format!("acestream://{SAMPLE_HEX_LOWER}©"),
            format!("acestream://{SAMPLE_HEX_LOWER}?index=0&title=Канал"),
            format!("acestream:?content_id={SAMPLE_HEX_LOWER}🎥"),
            "acestream:?url=https://example.invalid/Канал.acelive".to_owned(),
            "magnet:?xt=urn:btih:©".to_owned(),
            "аcestream://x".to_owned(), // Cyrillic `а` in the scheme
            format!("{SAMPLE_HEX_LOWER}é"),
            "🎥".repeat(100),
        ];
        for input in &inputs {
            assert!(
                parse_playback_input(input).is_err(),
                "non-ASCII input unexpectedly accepted: {}",
                mask_sensitive(input)
            );
        }
    }

    #[test]
    fn mask_sensitive_redacts_stream_titles_and_categories_everywhere() {
        let json_status = r#"HTTP 200: {"network":"ace","id":"cid:0123456789abcdef0123456789abcdef01234567","phase":"playing","peers":4,"metadata":{"title":"Synthetic Channel HD","bitrate":2450000,"categories":["sports","live"]}}"#;
        let masked_json = mask_sensitive(json_status);
        assert!(!masked_json.contains("Synthetic Channel HD"));
        assert!(!masked_json.contains("sports"));
        assert!(!masked_json.contains("0123456789abcdef0123456789abcdef01234567"));
        assert!(masked_json.contains(r#""title":"<redacted>""#));
        assert!(masked_json.contains(r#""categories":["<redacted>"]"#));
        assert!(masked_json.contains(r#""phase":"playing""#));
        assert!(masked_json.contains(r#""peers":4"#));

        let mpv_lines = "[ffmpeg] icy-title: Synthetic Channel HD\n File tags:\n  Title: Synthetic Channel HD\nmedia-title: Synthetic Channel HD\n--title=Swarmplay";
        let masked_mpv = mask_sensitive(mpv_lines);
        assert!(!masked_mpv.contains("Synthetic Channel HD"));
        assert!(masked_mpv.contains("icy-title: <redacted>"));
        assert!(masked_mpv.contains("Title: <redacted>"));
        assert!(masked_mpv.contains("media-title: <redacted>"));
        assert!(masked_mpv.contains("--title=Swarmplay"));

        let outpace_line =
            r#"starting stream title="Synthetic Channel HD" categories=["news","hd"]"#;
        let masked_outpace = mask_sensitive(outpace_line);
        assert!(!masked_outpace.contains("Synthetic Channel HD"));
        assert!(!masked_outpace.contains("news"));
        assert!(masked_outpace.contains(r#"title="<redacted>""#));
        assert!(masked_outpace.contains("categories=[<redacted>]"));
    }
}
