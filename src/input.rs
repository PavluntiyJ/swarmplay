//! Safety-hardened playback input parsing and log redaction.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use url::{Host, Url, form_urlencoded};

use crate::ip_mask::{IpAliases, mask_ip_addresses};

/// Maximum accepted length of a raw playback input in bytes.
pub const MAX_INPUT_LEN: usize = 4096;

/// Stands in for a local file path or name wherever it would otherwise reach a log.
pub const LOCAL_FILE_PLACEHOLDER: &str = "<local .acelive file>";

/// Maximum accepted size of a local `.acelive` transport file (1 MiB).
pub const MAX_LOCAL_TRANSPORT_BYTES: usize = 1024 * 1024;

/// Engine-neutral description of what to play, produced by the link parser.
///
/// The parser knows nothing about engine HTTP routes; `crate::engine::api` maps a selector to
/// the URLs of the engine in use (see ADR 0006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamSelector {
    /// A 40-hex content id, lowercase.
    ContentId(String),
    /// A 40-hex BitTorrent infohash, lowercase.
    Infohash(String),
    /// Any other accepted link form, forwarded to the engine as an already URL-encoded query
    /// string (`id=..&index=..`, `url=..`, `magnet=..`, or other parameters). Never contains a
    /// `format` parameter.
    Forward(String),
    /// Validated path to a local `.acelive` transport file (served via an isolated engine).
    LocalTransportFile(PathBuf),
}

impl StreamSelector {
    /// Returns the local `.acelive` path if this selector refers to a local transport file.
    pub fn local_transport_file(&self) -> Option<&Path> {
        match self {
            Self::LocalTransportFile(path) => Some(path.as_path()),
            _ => None,
        }
    }
}

/// Validated playback request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackTarget {
    pub raw_masked: String,
    pub selector: StreamSelector,
    display_id: String,
}

impl PlaybackTarget {
    /// Returns a short identifier for logs (`cid:<hex>`, `ih:<hex>`, `compat:url`, ...);
    /// callers still pass it through `mask_sensitive`.
    pub fn display_id(&self) -> &str {
        &self.display_id
    }
}

fn content_id(hex: &str) -> (StreamSelector, String) {
    let lower = hex.to_ascii_lowercase();
    let display = format!("cid:{lower}");
    (StreamSelector::ContentId(lower), display)
}

fn infohash(hex: &str) -> (StreamSelector, String) {
    let lower = hex.to_ascii_lowercase();
    let display = format!("ih:{lower}");
    (StreamSelector::Infohash(lower), display)
}

/// Errors produced when validating untrusted playback input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    Empty,
    TooLong {
        len: usize,
        max: usize,
    },
    ControlCharacter,
    Whitespace,
    InvalidCharacters,
    UnsupportedScheme(String),
    InvalidSelector(String),
    InvalidTargetUrl(String),
    InvalidLocalFile(String),
    /// A local file path that points at a network share or a device namespace.
    NonLocalPath,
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
            Self::InvalidLocalFile(reason) => write!(f, "invalid .acelive file: {reason}"),
            Self::NonLocalPath => write!(
                f,
                "network and device paths are not supported for local files"
            ),
        }
    }
}

impl InputError {
    /// The reason in the user's language, for the player window (`--check-link`).
    pub fn localized(&self, lang: crate::i18n::Lang) -> String {
        use crate::i18n::Lang;
        if lang == Lang::En {
            return self.to_string();
        }
        match self {
            Self::Empty => "пустая ссылка".to_owned(),
            Self::TooLong { len, max } => {
                format!("ссылка слишком длинная ({len} > {max} байт)")
            }
            Self::ControlCharacter => {
                "в ссылке есть управляющие символы или переносы строк".to_owned()
            }
            Self::Whitespace => "внутри ссылки есть пробелы".to_owned(),
            Self::InvalidCharacters => "в ссылке есть недопустимые символы".to_owned(),
            Self::UnsupportedScheme(scheme) => format!("неподдерживаемая схема ссылки: {scheme}"),
            Self::InvalidSelector(reason) => format!("неверный идентификатор трансляции: {reason}"),
            Self::InvalidTargetUrl(reason) => format!("неверный адрес в ссылке: {reason}"),
            Self::InvalidLocalFile(reason) => format!("неверный файл .acelive: {reason}"),
            Self::NonLocalPath => {
                "сетевые пути и пути к устройствам не поддерживаются для локальных файлов"
                    .to_owned()
            }
        }
    }
}

impl Error for InputError {}

fn has_acelive_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("acelive"))
}

fn starts_with_any_remote_scheme(s: &str) -> bool {
    [
        "acestream://",
        "acestream:?",
        "magnet:",
        "http://",
        "https://",
        "file://",
    ]
    .into_iter()
    .any(|prefix| starts_with_ignore_ascii_case(s, prefix))
        || s.contains("://")
}

/// Reads and validates a local `.acelive` transport file: regular file, `1..=1 MiB`, and starts with `b'd'`.
pub fn read_validated_local_acelive(path: &Path) -> Result<Vec<u8>, InputError> {
    reject_non_local_path(path)?;
    let meta = fs::metadata(path)
        .map_err(|err| InputError::InvalidLocalFile(format!("cannot read file metadata: {err}")))?;
    if !meta.is_file() {
        return Err(InputError::InvalidLocalFile(
            "path is not a regular file".to_owned(),
        ));
    }
    let meta_len = meta.len();
    if meta_len == 0 {
        return Err(InputError::InvalidLocalFile("file is empty".to_owned()));
    }
    if meta_len > MAX_LOCAL_TRANSPORT_BYTES as u64 {
        return Err(InputError::InvalidLocalFile(format!(
            "file exceeds maximum size ({meta_len} > {MAX_LOCAL_TRANSPORT_BYTES} bytes)"
        )));
    }

    let file = fs::File::open(path)
        .map_err(|err| InputError::InvalidLocalFile(format!("cannot open file: {err}")))?;
    let mut bytes = Vec::with_capacity((meta_len as usize).min(MAX_LOCAL_TRANSPORT_BYTES));
    file.take((MAX_LOCAL_TRANSPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|err| InputError::InvalidLocalFile(format!("cannot read file: {err}")))?;
    if bytes.is_empty() {
        return Err(InputError::InvalidLocalFile("file is empty".to_owned()));
    }
    if bytes.len() > MAX_LOCAL_TRANSPORT_BYTES {
        return Err(InputError::InvalidLocalFile(format!(
            "file exceeds maximum size ({} > {MAX_LOCAL_TRANSPORT_BYTES} bytes)",
            bytes.len()
        )));
    }
    if bytes[0] != b'd' {
        return Err(InputError::InvalidLocalFile(
            "file is not a valid bencoded descriptor".to_owned(),
        ));
    }

    Ok(bytes)
}

/// Validates a local `.acelive` transport file: regular file, `1..=1 MiB`, and starts with `b'd'`.
pub fn validate_local_acelive_file(path: &Path) -> Result<PathBuf, InputError> {
    let _ = read_validated_local_acelive(path)?;
    Ok(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Rejects network shares and device namespaces before any filesystem call: opening a UNC
/// path would make Windows contact a remote host (leaking credentials), and `\\.\` or `\\?\`
/// paths reach devices and named pipes. Local drives are allowed, plain (`C:`) and verbatim
/// (`\\?\C:`, what `fs::canonicalize` returns on Windows). A no-op on other platforms.
fn reject_non_local_path(path: &Path) -> Result<(), InputError> {
    #[cfg(windows)]
    if matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if !matches!(
                prefix.kind(),
                std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
            )
    ) {
        return Err(InputError::NonLocalPath);
    }
    #[cfg(not(windows))]
    let _ = path;
    Ok(())
}

fn local_acelive_target(path: &Path) -> Result<PlaybackTarget, InputError> {
    let canonical = validate_local_acelive_file(path)?;
    Ok(PlaybackTarget {
        raw_masked: LOCAL_FILE_PLACEHOLDER.to_owned(),
        selector: StreamSelector::LocalTransportFile(canonical),
        display_id: "local:acelive".to_owned(),
    })
}

/// Parses and safety-validates an untrusted CLI argument, `acestream://` URI, or `.acelive` path.
pub fn parse_playback_input(raw: &str) -> Result<PlaybackTarget, InputError> {
    if raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(InputError::ControlCharacter);
    }

    // Text copied from a web page often carries invisible spacing at its ends (no-break
    // space, zero-width space, byte order mark); inside the link it is still rejected.
    let trimmed = raw.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}'
            )
    });
    if trimmed.is_empty() {
        return Err(InputError::Empty);
    }
    if trimmed.len() > MAX_INPUT_LEN {
        return Err(InputError::TooLong {
            len: trimmed.len(),
            max: MAX_INPUT_LEN,
        });
    }

    // Local .acelive files and file:// URLs may contain spaces, backslashes, and non-ASCII UTF-8,
    // so check them before the URI-only whitespace/ASCII character checks.
    if strip_prefix_ignore_ascii_case(trimmed, "file://").is_some()
        && let Ok(url) = Url::parse(trimmed)
        && has_acelive_extension(Path::new(url.path()))
    {
        // Only this computer's files: a host would name a network share.
        let is_local_host = match url.host_str() {
            None | Some("") => true,
            Some(host) => host.eq_ignore_ascii_case("localhost"),
        };
        if !is_local_host {
            return Err(InputError::NonLocalPath);
        }
        if let Ok(path) = url.to_file_path() {
            return local_acelive_target(&path);
        }
    }
    if !starts_with_any_remote_scheme(trimmed) && has_acelive_extension(Path::new(trimmed)) {
        return local_acelive_target(Path::new(trimmed));
    }

    if trimmed.chars().any(char::is_whitespace) {
        return Err(InputError::Whitespace);
    }
    if !trimmed.bytes().all(is_safe_uri_byte) {
        return Err(InputError::InvalidCharacters);
    }

    let raw_masked = mask_sensitive(trimmed);
    let (selector, display_id) = if is_hex40(trimmed) {
        content_id(trimmed)
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "acestream://") {
        parse_acestream_authority(rest)?
    } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "acestream:?") {
        parse_acestream_query(rest)?
    } else if strip_prefix_ignore_ascii_case(trimmed, "magnet:").is_some() {
        parse_bare_magnet(trimmed)?
    } else if strip_prefix_ignore_ascii_case(trimmed, "http://").is_some()
        || strip_prefix_ignore_ascii_case(trimmed, "https://").is_some()
    {
        match parse_local_engine_url(trimmed) {
            Some(parsed) => parsed?,
            None => parse_bare_http(trimmed)?,
        }
    } else if let Some(scheme) = extract_scheme(trimmed) {
        return Err(InputError::UnsupportedScheme(scheme.to_ascii_lowercase()));
    } else {
        return Err(InputError::InvalidSelector(
            "expected 40-hex id, acestream://, magnet:, or http(s):// URL".to_owned(),
        ));
    };

    Ok(PlaybackTarget {
        raw_masked,
        selector,
        display_id,
    })
}

type Parsed = Result<(StreamSelector, String), InputError>;

fn forward(query: String, display_id: String) -> Parsed {
    Ok((StreamSelector::Forward(query), display_id))
}

fn parse_acestream_authority(rest: &str) -> Parsed {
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
    // The engine plays only 40-hex content ids (also through the compat `id=` route), so any
    // other id is rejected here with a clear message instead of failing inside the engine.
    if !is_hex40(id) {
        return Err(InputError::InvalidSelector(
            "stream id after acestream:// must be 40 hexadecimal characters".to_owned(),
        ));
    }

    let pairs = match query_opt {
        Some(q) if !q.is_empty() => parse_unique_query_pairs(q)?,
        _ => Vec::new(),
    };

    // A second selector next to the id is ambiguous (and would bypass the `url=` / `magnet=`
    // checks below), so it is not accepted on this form.
    if let Some((key, _)) = pairs
        .iter()
        .find(|(k, _)| matches!(k.as_str(), "url" | "magnet" | "infohash" | "content_id"))
    {
        return Err(InputError::InvalidSelector(format!(
            "parameter {key} cannot be combined with acestream://<id>"
        )));
    }

    let only_default_index =
        pairs.is_empty() || (pairs.len() == 1 && pairs[0].0 == "index" && pairs[0].1 == "0");

    if only_default_index {
        return Ok(content_id(id));
    }

    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("id", id);
    for (k, v) in &pairs {
        if k != "format" && k != "id" {
            ser.append_pair(k, v);
        }
    }
    let query = ser.finish();
    forward(query, format!("compat:{}", mask_sensitive(id)))
}

fn parse_acestream_query(rest: &str) -> Parsed {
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

    for key in ["content_id", "infohash", "id"] {
        if let Some((_, value)) = pairs.iter().find(|(k, _)| k == key)
            && !is_hex40(value)
        {
            return Err(InputError::InvalidSelector(format!(
                "{key} must be 40 hexadecimal characters"
            )));
        }
    }

    if let Some((_, content_id)) = pairs.iter().find(|(k, _)| k == "content_id") {
        let only_cid_or_index0 = pairs
            .iter()
            .all(|(k, v)| k == "content_id" || (k == "index" && v == "0"));
        if only_cid_or_index0 {
            return Ok(self::content_id(content_id));
        }
    }

    if let Some((_, infohash)) = pairs.iter().find(|(k, _)| k == "infohash") {
        let only_ih_or_index0 = pairs
            .iter()
            .all(|(k, v)| k == "infohash" || (k == "index" && v == "0"));
        if only_ih_or_index0 {
            return Ok(self::infohash(infohash));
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
        if k != "format" {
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

    forward(encoded, display_id)
}

fn parse_bare_magnet(raw: &str) -> Parsed {
    validate_magnet_url(raw)?;
    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("magnet", raw);
    forward(ser.finish(), "compat:magnet".to_owned())
}

/// Playback URLs of a local P2P engine, as found in playlists made for another local engine:
/// `http://127.0.0.1:<port>/ace/getstream?id=<40 hex>` or `/ace/manifest.m3u8?...`. Only the
/// stream selector is used (`id` / `content_id` / `infohash`, plus `index`); the host, the port
/// and any other parameter (`pid`, ...) are dropped, so nothing is ever fetched from that
/// address. `None` when `raw` is not such a URL.
fn parse_local_engine_url(raw: &str) -> Option<Parsed> {
    let url = Url::parse(raw).ok()?;
    let loopback = match url.host()? {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    let path = url.path().trim_end_matches('/');
    if !loopback
        || !url.username().is_empty()
        || url.password().is_some()
        || !(path.eq_ignore_ascii_case("/ace/getstream")
            || path.eq_ignore_ascii_case("/ace/manifest.m3u8"))
    {
        return None;
    }
    Some(local_engine_selector(url.query().unwrap_or("")))
}

fn local_engine_selector(query: &str) -> Parsed {
    let pairs = parse_unique_query_pairs(query)?;
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let index = match get("index") {
        None | Some("0") => None,
        Some(i) if !i.is_empty() && i.len() <= 4 && i.bytes().all(|b| b.is_ascii_digit()) => {
            Some(i)
        }
        Some(_) => {
            return Err(InputError::InvalidSelector(
                "index must be a small number".to_owned(),
            ));
        }
    };
    let (key, hex) = match (get("id").or(get("content_id")), get("infohash")) {
        (Some(id), None) if is_hex40(id) => ("id", id),
        (None, Some(ih)) if is_hex40(ih) => ("infohash", ih),
        _ => {
            return Err(InputError::InvalidSelector(
                "local engine link needs one 40-hex id or infohash".to_owned(),
            ));
        }
    };
    match (key, index) {
        ("id", None) => Ok(content_id(hex)),
        (_, None) => Ok(infohash(hex)),
        (key, Some(index)) => {
            let mut ser = form_urlencoded::Serializer::new(String::new());
            ser.append_pair(key, &hex.to_ascii_lowercase());
            ser.append_pair("index", index);
            forward(ser.finish(), format!("compat:{}", mask_sensitive(hex)))
        }
    }
}

fn parse_bare_http(raw: &str) -> Parsed {
    validate_http_url(raw)?;
    let mut ser = form_urlencoded::Serializer::new(String::new());
    ser.append_pair("url", raw);
    forward(ser.finish(), "compat:url".to_owned())
}

/// Decodes a query string into `(key, value)` pairs with ASCII-lowercase keys.
///
/// Keys are compared after decoding and lowercasing, so `URL=`, `Url=` or `%75rl=` are all the
/// `url` key and go through the same checks; a key given twice in any spelling is rejected.
/// Decoded control characters are rejected too (`%0a` would otherwise be silently dropped by
/// URL parsing and could hide a scheme such as `ht%0atp`).
fn parse_unique_query_pairs(query: &str) -> Result<Vec<(String, String)>, InputError> {
    let mut seen = HashSet::new();
    let mut pairs = Vec::new();
    for (k, v) in form_urlencoded::parse(query.as_bytes()) {
        if k.is_empty() {
            return Err(InputError::InvalidSelector(
                "empty query parameter key".to_owned(),
            ));
        }
        if k.chars().chain(v.chars()).any(char::is_control) {
            return Err(InputError::ControlCharacter);
        }
        let key = k.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            return Err(InputError::InvalidSelector(format!(
                "duplicate query parameter: {key}"
            )));
        }
        pairs.push((key, v.into_owned()));
    }
    Ok(pairs)
}

/// Accepts only `http(s)://` URLs on a public host without credentials. The engine fetches this
/// URL, so a link from a web page must not make it reach this machine or the local network.
fn validate_http_url(candidate: &str) -> Result<(), InputError> {
    let parsed =
        Url::parse(candidate).map_err(|err| InputError::InvalidTargetUrl(err.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return Err(InputError::InvalidTargetUrl(
            "target URL must use http:// or https:// with a host".to_owned(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(InputError::InvalidTargetUrl(
            "target URL must not contain credentials".to_owned(),
        ));
    }
    let local = match parsed.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.trim_end_matches('.').to_ascii_lowercase();
            domain == "localhost" || domain.ends_with(".localhost")
        }
        Some(Host::Ipv4(ip)) => is_local_ipv4(ip),
        Some(Host::Ipv6(ip)) => match ip.to_ipv4_mapped() {
            Some(v4) => is_local_ipv4(v4),
            None => {
                let first = ip.segments()[0];
                ip.is_loopback()
                    || ip.is_unspecified()
                    || ip.is_multicast()
                    || (first & 0xfe00) == 0xfc00 // unique local fc00::/7
                    || (first & 0xffc0) == 0xfe80 // link-local fe80::/10
            }
        },
        None => true,
    };
    if local {
        return Err(InputError::InvalidTargetUrl(
            "target URL must not point to this computer or the local network".to_owned(),
        ));
    }
    Ok(())
}

fn is_local_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..128).contains(&b)) // shared address space 100.64.0.0/10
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
    let redacted_urls = mask_foreign_urls(input);
    let redacted_params = mask_sensitive_query_params(&redacted_urls);
    let redacted_json = mask_json_metadata(&redacted_params);
    let redacted_lines = mask_plain_metadata(&redacted_json);
    let redacted_ids = mask_hex40_tokens(&redacted_lines);
    mask_ip_addresses(&redacted_ids, ip_aliases)
}

/// Hosts whose URLs stay readable in logs: the local engine and the pinned download hosts.
fn is_log_safe_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        host.as_str(),
        "127.0.0.1" | "localhost" | "[::1]" | "github.com" | "api.github.com"
    ) || host.ends_with(".githubusercontent.com")
        || host.ends_with(".sourceforge.net")
}

/// Ends a URL or URI token in a log line.
fn is_token_end(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>')
}

/// Replaces `http(s)://` URLs on any other host (stream descriptors, playlist redirects,
/// tokens in query strings) with `<scheme>://<redacted>`, and every `magnet:` URI with
/// `magnet:<redacted>`.
fn mask_foreign_urls(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let mut copied_until = 0usize;
    while idx < bytes.len() {
        // A scheme starts with an ASCII letter, which is always on a char boundary.
        if !bytes[idx].is_ascii_alphabetic() {
            idx += 1;
            continue;
        }
        let boundary = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let rest = &input[idx..];
        let is_magnet = boundary && starts_with_ignore_ascii_case(rest, "magnet:");
        let scheme_len = ["https://", "http://", "magnet:"]
            .into_iter()
            .find(|scheme| boundary && starts_with_ignore_ascii_case(rest, scheme))
            .map(str::len);
        let Some(scheme_len) = scheme_len else {
            idx += 1;
            continue;
        };
        let mut end = idx + scheme_len;
        while end < bytes.len() && !is_token_end(bytes[end]) {
            end += 1;
        }
        let after_scheme = &input[idx + scheme_len..end];
        let keep = !is_magnet && {
            let authority = after_scheme
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            // Userinfo before `@` is never a safe host.
            !authority.contains('@') && {
                let host = if authority.starts_with('[') {
                    authority.split_inclusive(']').next().unwrap_or_default()
                } else {
                    authority.split(':').next().unwrap_or_default()
                };
                is_log_safe_host(host)
            }
        };
        if keep {
            idx = end;
            continue;
        }
        out.push_str(&input[copied_until..idx + scheme_len]);
        if !after_scheme.is_empty() {
            out.push_str("<redacted>");
        }
        copied_until = end;
        idx = end;
    }
    out.push_str(&input[copied_until..]);
    out
}

/// Keys redacted in free-form log text (`key=value` after whitespace). Inside a URL query
/// (after `?` or `&`) the allowlist below applies instead and everything else is redacted.
const REDACTED_QUERY_KEYS: [&str; 14] = [
    "url", "magnet", "dn", "tr", "ws", "xs", "as", "xt", "token", "auth", "key", "sig", "password",
    "secret",
];

/// Query keys whose short plain values stay readable: the engine/transport flags the launcher
/// itself builds (`index`, `format`). Every other value in a URL query is redacted.
const VISIBLE_QUERY_KEYS: [&str; 2] = ["index", "format"];

/// Query keys that carry a content ID: visible only as a 40-hex ID (masked afterwards to
/// `0123...4567`) or an already masked ID, never as arbitrary text.
const ID_QUERY_KEYS: [&str; 3] = ["id", "content_id", "infohash"];

/// A value that is safe to show for an allowlisted key: short, ASCII alphanumeric.
fn is_plain_flag_value(value: &str) -> bool {
    value.len() <= 16 && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A 40-hex ID, or one that an earlier masking pass already shortened to `0123...4567`.
fn is_id_value(value: &str) -> bool {
    is_hex40(value)
        || (value.len() == 11
            && value.as_bytes()[4..7] == *b"..."
            && value
                .bytes()
                .enumerate()
                .all(|(i, b)| (4..7).contains(&i) || b.is_ascii_hexdigit()))
}

/// Where a `key=` sits in the text.
#[derive(Clone, Copy, PartialEq)]
enum ParamContext {
    /// Directly after `?` or `&`: a URL query parameter (allowlist).
    Query,
    /// After whitespace or at the start: free-form text (denylist).
    Text,
}

/// Parses `key=` at the start of `rest`; returns the length including `=` and the key compared
/// after percent-decoding (so `%75rl=` is `url=`).
fn query_key_at(rest: &str) -> Option<(usize, String)> {
    let eq = rest
        .bytes()
        .position(|b| b == b'=' || b == b'&' || b == b'#' || is_token_end(b))?;
    if rest.as_bytes()[eq] != b'=' || eq == 0 || rest[..eq].contains(['?', '/']) {
        return None;
    }
    let decoded: String = url::form_urlencoded::parse(&rest.as_bytes()[..eq])
        .next()
        .map(|(k, _)| k.into_owned())
        .unwrap_or_default();
    Some((eq + 1, decoded))
}

/// Whether the value of `key` is redacted in this context.
fn redact_query_value(ctx: ParamContext, key: &str, value: &str) -> bool {
    let key = key.to_ascii_lowercase();
    match ctx {
        ParamContext::Text => REDACTED_QUERY_KEYS.contains(&key.as_str()),
        ParamContext::Query => {
            if VISIBLE_QUERY_KEYS.contains(&key.as_str()) {
                !is_plain_flag_value(value)
            } else if ID_QUERY_KEYS.contains(&key.as_str()) {
                !is_id_value(value)
            } else {
                true
            }
        }
    }
}

/// Redacts URL query values on stream links and engine URLs (allowlist: `index`, `format`,
/// and content IDs, which the hex pass shortens), fragments on links, and sensitive
/// `key=value` pairs in free-form text. Key names stay visible.
fn mask_sensitive_query_params(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    let bytes = input.as_bytes();

    while idx < bytes.len() {
        let ctx = match idx.checked_sub(1).map(|i| bytes[i]) {
            Some(b'?' | b'&') => Some(ParamContext::Query),
            None | Some(b' ' | b'\t' | b'\n' | b'\r') => Some(ParamContext::Text),
            _ => None,
        };

        if let Some(ctx) = ctx
            && let Some((key_len, key)) = query_key_at(&input[idx..])
        {
            let value_start = idx + key_len;
            if input[value_start..].starts_with("<redacted>") {
                // Already masked by an earlier pass.
                out.push_str(&input[idx..value_start]);
                idx = value_start;
                continue;
            }
            let mut value_end = value_start;
            while value_end < bytes.len()
                && !matches!(bytes[value_end], b'&' | b'#')
                && !is_token_end(bytes[value_end])
            {
                value_end += 1;
            }
            out.push_str(&input[idx..value_start]);
            let value = &input[value_start..value_end];
            if redact_query_value(ctx, &key, value) {
                out.push_str("<redacted>");
                idx = value_end;
            } else {
                // Kept values are rescanned so a nested `?key=` is still seen.
                idx = value_start;
            }
        } else if bytes[idx] == b'#' && fragment_belongs_to_link(input, idx) {
            let mut end = idx + 1;
            while end < bytes.len() && !is_token_end(bytes[end]) {
                end += 1;
            }
            out.push('#');
            if end > idx + 1 {
                out.push_str("<redacted>");
            }
            idx = end;
        } else {
            let ch = input[idx..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            idx += ch.len_utf8();
        }
    }

    out
}

/// Whether the `#` at `hash` ends a link or URL token (so its fragment is free-form data).
fn fragment_belongs_to_link(input: &str, hash: usize) -> bool {
    let token_start = input[..hash]
        .rfind(|c: char| c.is_ascii_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>'))
        .map_or(0, |i| i + 1);
    let token = &input[token_start..hash];
    token.contains("://") || token.contains('?')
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
                if bytes.get(val_start) == Some(&b'"') {
                    out.push_str(&input[idx..val_start]);
                    if let Some(val_end) = parse_json_string_end(input, val_start) {
                        out.push_str(r#""<redacted>""#);
                        idx = val_end + 1;
                    } else {
                        // Truncated JSON: the value runs to the end of the line.
                        out.push_str(r#""<redacted>"#);
                        idx = input[val_start..]
                            .find('\n')
                            .map_or(input.len(), |nl| val_start + nl);
                    }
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
    // mpv prints `Playing: <target>`; a local file target would leak the user's file name.
    let mut current = mask_playing_local_target(line);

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
                        // Unquoted titles can contain spaces: hide the rest of the line.
                        result.push_str("<redacted>");
                        idx = bytes.len();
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

/// Masks launcher arguments for logging: options and stream links go through [`mask_sensitive`],
/// anything else (a local file path or `file://` URL) becomes [`LOCAL_FILE_PLACEHOLDER`].
pub fn mask_launcher_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            let is_link_or_option = arg.starts_with('-')
                || ["acestream://", "acestream:?", "http://", "https://"]
                    .iter()
                    .any(|prefix| starts_with_ignore_ascii_case(arg, prefix));
            if is_link_or_option {
                mask_sensitive(arg)
            } else {
                LOCAL_FILE_PLACEHOLDER.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replaces the target of an mpv `Playing: <target>` line with [`LOCAL_FILE_PLACEHOLDER`] unless
/// it is an `http(s)` URL (loopback engine URLs stay readable; foreign URLs are masked earlier).
fn mask_playing_local_target(line: &str) -> String {
    const LABEL: &str = "Playing:";
    let bytes = line.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = find_ascii_case_insensitive(&line[search_from..], LABEL) {
        let pos = search_from + rel;
        let end = pos + LABEL.len();
        if pos == 0 || bytes[pos - 1].is_ascii_whitespace() || bytes[pos - 1] == b']' {
            let target = line[end..].trim_start();
            if target.is_empty()
                || starts_with_ignore_ascii_case(target, "http://")
                || starts_with_ignore_ascii_case(target, "https://")
            {
                return line.to_owned();
            }
            return format!("{} {LOCAL_FILE_PLACEHOLDER}", &line[..end]);
        }
        search_from = end;
    }
    line.to_owned()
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
            target.selector,
            StreamSelector::ContentId(SAMPLE_HEX_LOWER.to_owned())
        );
        assert_eq!(target.display_id(), format!("cid:{SAMPLE_HEX_LOWER}"));
        assert_eq!(target.raw_masked, "0123...4567");
    }

    #[test]
    fn parses_acestream_authority_forms() {
        let uri = format!("acestream://{SAMPLE_HEX_UPPER}?index=0#frag");
        let target = parse_playback_input(&uri).expect("valid authority-form link");
        assert_eq!(
            target.selector,
            StreamSelector::ContentId(SAMPLE_HEX_LOWER.to_owned())
        );

        let non_zero_idx = format!("acestream://{SAMPLE_HEX_LOWER}?index=2");
        let compat = parse_playback_input(&non_zero_idx).expect("valid non-zero index");
        assert_eq!(
            compat.selector,
            StreamSelector::Forward(format!("id={SAMPLE_HEX_LOWER}&index=2"))
        );
    }

    #[test]
    fn parses_acestream_query_forms() {
        let cid = format!("acestream:?content_id={SAMPLE_HEX_UPPER}");
        let cid_target = parse_playback_input(&cid).expect("valid content_id");
        assert_eq!(
            cid_target.selector,
            StreamSelector::ContentId(SAMPLE_HEX_LOWER.to_owned())
        );

        let ih = format!("acestream:?infohash={SAMPLE_HEX_UPPER}");
        let ih_target = parse_playback_input(&ih).expect("valid infohash");
        assert_eq!(
            ih_target.selector,
            StreamSelector::Infohash(SAMPLE_HEX_LOWER.to_owned())
        );
        assert_eq!(ih_target.display_id(), format!("ih:{SAMPLE_HEX_LOWER}"));

        let url_form = "acestream:?url=https%3A%2F%2Fexample.com%2Fstream.acelive";
        let url_target = parse_playback_input(url_form).expect("valid url param");
        assert_eq!(
            url_target.selector,
            StreamSelector::Forward("url=https%3A%2F%2Fexample.com%2Fstream.acelive".to_owned())
        );
        assert_eq!(url_target.raw_masked, "acestream:?url=<redacted>");

        let magnet_form =
            format!("acestream:?magnet=magnet%3A%3Fxt%3Durn%3Abtih%3A{SAMPLE_HEX_LOWER}");
        let magnet_target = parse_playback_input(&magnet_form).expect("valid magnet param");
        assert!(
            matches!(&magnet_target.selector, StreamSelector::Forward(q) if q.starts_with("magnet="))
        );
        assert_eq!(magnet_target.raw_masked, "acestream:?magnet=<redacted>");

        let with_format = format!("acestream:?content_id={SAMPLE_HEX_LOWER}&index=1&format=json");
        let fwd = parse_playback_input(&with_format).expect("forwarded query");
        assert!(matches!(&fwd.selector, StreamSelector::Forward(q) if !q.contains("format")));
    }

    #[test]
    fn parses_bare_magnet_and_http_urls() {
        let magnet = format!("magnet:?xt=urn:btih:{SAMPLE_HEX_LOWER}&dn=example");
        let m_target = parse_playback_input(&magnet).expect("valid bare magnet");
        assert!(
            matches!(&m_target.selector, StreamSelector::Forward(q) if q.starts_with("magnet="))
        );
        assert_eq!(m_target.display_id(), "compat:magnet");

        let http = "https://example.com/live/sample.acelive";
        let h_target = parse_playback_input(http).expect("valid bare https");
        assert_eq!(
            h_target.selector,
            StreamSelector::Forward(
                "url=https%3A%2F%2Fexample.com%2Flive%2Fsample.acelive".to_owned()
            )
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

        // Percent-encoding hides the space, so these pass the character checks; the id itself
        // is not 40-hex, which the engine never plays (upstream compat matrix: playback `id`
        // is exactly 40 hex characters). Reject in the launcher, not at the engine.
        for bad in [
            "acestream://$(touch%20/tmp/x)",
            "acestream://not-a-content-id",
            "acestream://0123456789abcdef",
            "acestream://cid:0123456789abcdef0123456789abcdef01234567",
            "acestream://../../etc/passwd",
        ] {
            assert!(
                matches!(
                    parse_playback_input(bad),
                    Err(InputError::InvalidSelector(_))
                ),
                "must reject non-hex id {bad:?}"
            );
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
    fn local_engine_urls_and_invisible_spacing_are_accepted() {
        let cid = StreamSelector::ContentId(SAMPLE_HEX_LOWER.to_owned());
        for link in [
            format!("http://127.0.0.1:6878/ace/getstream?id={SAMPLE_HEX_LOWER}&pid=4571"),
            format!("http://127.0.0.1:6878/ace/getstream?id={SAMPLE_HEX_UPPER}"),
            format!("http://localhost:6878/ace/manifest.m3u8?id={SAMPLE_HEX_LOWER}&pid=1"),
            format!("http://127.0.0.1:6878/ace/getstream/?content_id={SAMPLE_HEX_LOWER}"),
            format!("\u{a0}{SAMPLE_HEX_LOWER}\u{200b}"),
            format!("\u{feff}acestream://{SAMPLE_HEX_LOWER} "),
        ] {
            let target = parse_playback_input(&link).unwrap_or_else(|e| panic!("{link:?}: {e}"));
            assert_eq!(target.selector, cid, "{link:?}");
            assert!(!target.raw_masked.contains(SAMPLE_HEX_LOWER));
        }
        assert_eq!(
            parse_playback_input(&format!(
                "http://127.0.0.1:6878/ace/getstream?infohash={SAMPLE_HEX_LOWER}"
            ))
            .unwrap()
            .selector,
            StreamSelector::Infohash(SAMPLE_HEX_LOWER.to_owned())
        );
        assert_eq!(
            parse_playback_input(&format!(
                "http://127.0.0.1:6878/ace/getstream?id={SAMPLE_HEX_LOWER}&index=2&pid=9"
            ))
            .unwrap()
            .selector,
            StreamSelector::Forward(format!("id={SAMPLE_HEX_LOWER}&index=2"))
        );
        for bad in [
            // No usable selector, or one that is not 40 hex.
            "http://127.0.0.1:6878/ace/getstream?pid=1".to_owned(),
            "http://127.0.0.1:6878/ace/getstream?id=abc".to_owned(),
            format!(
                "http://127.0.0.1:6878/ace/getstream?id={SAMPLE_HEX_LOWER}&infohash={SAMPLE_HEX_LOWER}"
            ),
            format!("http://127.0.0.1:6878/ace/getstream?url=x&id={SAMPLE_HEX_LOWER}&index=a"),
            // Other paths on this computer stay rejected.
            format!("http://127.0.0.1:6878/server/api?id={SAMPLE_HEX_LOWER}"),
            // Invisible characters inside the link.
            format!("acestream://{SAMPLE_HEX_LOWER}\u{a0}x"),
        ] {
            assert!(parse_playback_input(&bad).is_err(), "must reject {bad:?}");
        }
    }

    /// Audit F-18: bypasses found by fuzzing the parser.
    #[test]
    fn rejects_audit_parser_bypasses() {
        for bad in [
            // Key spelling must not skip the `url=` / `magnet=` checks.
            "acestream:?URL=file%3A%2F%2F%2Fetc%2Fpasswd".to_owned(),
            "acestream:?Url=javascript%3Aalert(1)".to_owned(),
            "acestream:?%75rl=file%3A%2F%2F%2Fetc%2Fpasswd".to_owned(),
            "acestream:?MAGNET=http%3A%2F%2Fexample.invalid".to_owned(),
            "acestream:?url=https%3A%2F%2Fexample.com%2Fa.acelive&URL=file%3A%2F%2F%2Fx".to_owned(),
            // Selectors next to the id of the authority form.
            format!("acestream://{SAMPLE_HEX_LOWER}?url=file%3A%2F%2F%2Fetc%2Fpasswd"),
            format!("acestream://{SAMPLE_HEX_LOWER}?MAGNET=x"),
            format!("acestream://{SAMPLE_HEX_LOWER}?infohash={SAMPLE_HEX_LOWER}"),
            // Decoded control characters.
            "acestream:?url=ht%0atp%3A%2F%2Fexample.com%2Fa.acelive".to_owned(),
            "acestream:?index=1%00".to_owned(),
            // Selector values that are not 40 hex.
            "acestream:?content_id=..%2F..%2Fetc%2Fpasswd".to_owned(),
            "acestream:?infohash=not40hex".to_owned(),
            "acestream:?id=abc&index=1".to_owned(),
            // URLs that would make the engine reach this computer or the local network.
            "http://127.0.0.1:16878/ace/getstream".to_owned(),
            "http://localhost/a.acelive".to_owned(),
            "http://sub.localhost./a.acelive".to_owned(),
            "http://169.254.169.254/latest/meta-data".to_owned(),
            "http://192.168.1.1/a.acelive".to_owned(),
            "http://10.0.0.1/a.acelive".to_owned(),
            "http://0.0.0.0/a.acelive".to_owned(),
            "http://[::1]/a.acelive".to_owned(),
            "http://[::ffff:127.0.0.1]/a.acelive".to_owned(),
            "http://[fe80::1]/a.acelive".to_owned(),
            "http://[fd00::1]/a.acelive".to_owned(),
            "http://2130706433/a.acelive".to_owned(),
            "acestream:?url=http%3A%2F%2F127.0.0.1%3A6878%2Fa".to_owned(),
            "https://user:pass@example.com/a.acelive".to_owned(),
        ] {
            assert!(parse_playback_input(&bad).is_err(), "must reject {bad:?}");
        }

        // Keys are forwarded in lowercase.
        let target = parse_playback_input("acestream:?URL=https%3A%2F%2Fexample.com%2Fa.acelive")
            .expect("public url");
        assert_eq!(
            target.selector,
            StreamSelector::Forward("url=https%3A%2F%2Fexample.com%2Fa.acelive".to_owned())
        );
        assert_eq!(
            parse_playback_input(&format!("acestream:?Content_ID={SAMPLE_HEX_UPPER}"))
                .expect("content id")
                .selector,
            StreamSelector::ContentId(SAMPLE_HEX_LOWER.to_owned())
        );
    }

    /// Audit F-21: leaks found by fuzzing the log redaction.
    #[test]
    fn mask_sensitive_redacts_audit_leaks() {
        for (line, secret) in [
            (
                "fetching https://secret.example.invalid/token123/channel.acelive",
                "secret.example",
            ),
            (
                "[ffmpeg] Opening 'https://origin.example.invalid/live.m3u8?auth=tok' for reading",
                "auth=tok",
            ),
            (
                "redirect to http://user:pw@github.com.example.invalid/x",
                "pw@",
            ),
            (
                "magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&tr=udp%3A%2F%2Ft.example",
                "AAAAAAAA",
            ),
            (
                "forward xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "AAAAAAAA",
            ),
            (
                "forward ws=https%3A%2F%2Fseed.example.invalid",
                "seed.example",
            ),
            (
                "forward tr=udp%3A%2F%2Ftracker.example.invalid",
                "tracker.example",
            ),
            (
                "getstream?%75rl=https%3A%2F%2Fhidden.example.invalid",
                "hidden.example",
            ),
            ("meta title=Secret Channel Name", "Channel Name"),
            (r#"partial {"title":"Truncated Secret"#, "Truncated"),
        ] {
            let masked = mask_sensitive(line);
            assert!(!masked.contains(secret), "{line:?} -> {masked:?}");
        }

        // URLs needed for debugging stay readable (ids are still masked).
        let engine = format!("GET http://127.0.0.1:41234/ace/getstream?id={SAMPLE_HEX_LOWER}");
        assert_eq!(
            mask_sensitive(&engine),
            "GET http://127.0.0.1:41234/ace/getstream?id=0123...4567"
        );
        let download = "https://github.com/AppImage/appimagetool/releases/download/1.9.1/x";
        assert_eq!(mask_sensitive(download), download);
        assert_eq!(
            mask_sensitive("open https://example.invalid/a b"),
            "open https://<redacted> b"
        );
        // A truncated title hides only its own line.
        assert_eq!(
            mask_sensitive("{\"title\":\"cut\nnext line"),
            "{\"title\":\"<redacted>\nnext line"
        );
    }

    /// Audit C-14: arbitrary query parameters must not reach logs.
    #[test]
    fn mask_sensitive_redacts_every_query_value_except_the_allowlist() {
        let link = format!("acestream://{SAMPLE_HEX_LOWER}?title=SecretChannel&token=secret123");
        assert_eq!(
            mask_sensitive(&link),
            "acestream://0123...4567?title=<redacted>&token=<redacted>"
        );
        assert_eq!(
            mask_sensitive("acestream:?url=https%3A%2F%2Fexample.com%2Fa.acelive&token=secret123"),
            "acestream:?url=<redacted>&token=<redacted>"
        );
        // Loopback engine and compat URLs: ids, index and format stay readable.
        let compat = format!(
            "GET http://127.0.0.1:41234/ace/getstream?id={SAMPLE_HEX_LOWER}&index=2&format=json&sig=abc&pid=77"
        );
        assert_eq!(
            mask_sensitive(&compat),
            "GET http://127.0.0.1:41234/ace/getstream?id=0123...4567&index=2&format=json&sig=<redacted>&pid=<redacted>"
        );
        assert_eq!(
            mask_sensitive(&format!(
                "/ace/getstream?content_id={SAMPLE_HEX_LOWER}&index=1&format="
            )),
            "/ace/getstream?content_id=0123...4567&index=1&format="
        );
        // Masking an already masked line changes nothing.
        let once = mask_sensitive(&compat);
        assert_eq!(mask_sensitive(&once), once);
        // Allowed keys do not show free text, and id keys only show IDs.
        assert_eq!(
            mask_sensitive("x?index=Secret%20Name&format=a.b.c&id=SecretChannel"),
            "x?index=<redacted>&format=<redacted>&id=<redacted>"
        );
        // Repeated keys, percent-encoded keys, key case variants.
        assert_eq!(
            mask_sensitive("x?Token=a&token=b&%74oken=c&TOKEN=d&To%6Ben=e"),
            "x?Token=<redacted>&token=<redacted>&%74oken=<redacted>&TOKEN=<redacted>&To%6Ben=<redacted>"
        );
        assert_eq!(
            mask_sensitive("x?INDEX=1&Format=json&index=0"),
            "x?INDEX=1&Format=json&index=0"
        );
        // Fragments of links are redacted, including nested pairs.
        let fragment = format!("acestream://{SAMPLE_HEX_LOWER}?index=0#secretfrag&token=x");
        assert_eq!(
            mask_sensitive(&fragment),
            "acestream://0123...4567?index=0#<redacted>"
        );
        assert_eq!(
            mask_sensitive(&format!("acestream://{SAMPLE_HEX_LOWER}#secretfrag")),
            "acestream://0123...4567#<redacted>"
        );
        // Quoted URLs keep their closing quote; `#1`-style text is untouched.
        assert_eq!(
            mask_sensitive("open 'http://127.0.0.1:1/p?auth=zzz' now, stream #1 ok"),
            "open 'http://127.0.0.1:1/p?auth=<redacted>' now, stream #1 ok"
        );
        // Free-form diagnostics keep harmless key=value pairs.
        assert_eq!(
            mask_sensitive("port=41234 peers=3 token=abc key=def"),
            "port=41234 peers=3 token=<redacted> key=<redacted>"
        );
        // A parsed link never carries its raw query into `raw_masked`.
        let target =
            parse_playback_input(&format!("acestream://{SAMPLE_HEX_LOWER}?token=secret123"))
                .expect("valid link");
        assert!(!target.raw_masked.contains("secret123"), "{target:?}");
        assert!(target.raw_masked.contains("token=<redacted>"));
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
            strip_prefix_ignore_ascii_case("MAGNET:Ж", "magnet:"),
            Some("Ж")
        );
        assert_eq!(strip_prefix_ignore_ascii_case("Ж", "a"), None);
        assert_eq!(
            // Cyrillic "а" first: never equal to the ASCII prefix, and never sliced mid-character.
            strip_prefix_ignore_ascii_case("аmagnet:", "magnet:"),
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

    #[test]
    fn parses_valid_local_acelive_paths_and_file_urls() {
        let dir = std::env::temp_dir().join(format!(
            "swarmplay-acelive-input-{}-Поток Test",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");

        let valid_path = dir.join("My Stream Поток.acelive");
        fs::write(&valid_path, b"d8:announce19:http://127.0.0.1/ae").expect("write valid");

        let target =
            parse_playback_input(&valid_path.to_string_lossy()).expect("valid local .acelive");
        assert_eq!(target.raw_masked, "<local .acelive file>");
        assert_eq!(target.display_id(), "local:acelive");
        assert_eq!(
            target.selector.local_transport_file(),
            Some(
                fs::canonicalize(&valid_path)
                    .unwrap_or_else(|_| valid_path.clone())
                    .as_path()
            )
        );

        let file_url = Url::from_file_path(&valid_path).expect("file URL");
        let url_target = parse_playback_input(file_url.as_str()).expect("valid file:// .acelive");
        assert_eq!(url_target, target);

        let upper_ext = dir.join("Upper Case.ACELIVE");
        fs::write(&upper_ext, b"d4:infoe").expect("write upper ext");
        let upper_target =
            parse_playback_input(&upper_ext.to_string_lossy()).expect("uppercase .ACELIVE");
        assert!(upper_target.selector.local_transport_file().is_some());

        // Remote .acelive URL still uses Forward("url=...").
        let http_target =
            parse_playback_input("http://example.com/a.acelive").expect("http .acelive");
        assert_eq!(
            http_target.selector,
            StreamSelector::Forward("url=http%3A%2F%2Fexample.com%2Fa.acelive".to_owned())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_local_acelive_inputs() {
        let dir =
            std::env::temp_dir().join(format!("swarmplay-acelive-invalid-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");

        let missing = dir.join("missing.acelive");
        assert!(matches!(
            parse_playback_input(&missing.to_string_lossy()),
            Err(InputError::InvalidLocalFile(_))
        ));

        let as_dir = dir.join("folder.acelive");
        fs::create_dir_all(&as_dir).expect("create dir");
        assert!(matches!(
            parse_playback_input(&as_dir.to_string_lossy()),
            Err(InputError::InvalidLocalFile(_))
        ));

        let empty = dir.join("empty.acelive");
        fs::write(&empty, b"").expect("write empty");
        assert!(matches!(
            parse_playback_input(&empty.to_string_lossy()),
            Err(InputError::InvalidLocalFile(_))
        ));

        let oversized = dir.join("too_big.acelive");
        fs::write(&oversized, vec![b'd'; MAX_LOCAL_TRANSPORT_BYTES + 1]).expect("write big");
        assert!(matches!(
            parse_playback_input(&oversized.to_string_lossy()),
            Err(InputError::InvalidLocalFile(_))
        ));

        let non_bencoded = dir.join("plain.acelive");
        fs::write(&non_bencoded, b"not bencoded").expect("write plain");
        assert!(matches!(
            parse_playback_input(&non_bencoded.to_string_lossy()),
            Err(InputError::InvalidLocalFile(_))
        ));

        // Non-.acelive file:// still reports UnsupportedScheme("file").
        assert_eq!(
            parse_playback_input("file:///etc/passwd"),
            Err(InputError::UnsupportedScheme("file".to_owned()))
        );

        let err = InputError::InvalidLocalFile("bad".to_owned());
        assert_eq!(
            err.localized(crate::i18n::Lang::Ru),
            "неверный файл .acelive: bad"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mask_sensitive_hides_local_file_targets_of_mpv_playing_lines() {
        for line in [
            "Playing: /home/someone/My Channel.acelive",
            "[2026-11-26T00:00:00Z] [stdout] Playing: C:\\Users\\Public\\My Channel.acelive",
            "Playing: file:///home/someone/My%20Channel.acelive",
            "Playing: \\\\server\\share\\My Channel.acelive",
        ] {
            let masked = mask_sensitive(line);
            assert!(!masked.contains("My"), "{masked}");
            assert!(masked.ends_with(" <local .acelive file>"), "{masked}");
            assert!(masked.contains("Playing:"), "{masked}");
        }
        // Loopback engine URLs stay readable; foreign URLs are masked by the URL rule.
        let engine = "Playing: http://127.0.0.1:40000/ace/r/1/2";
        assert_eq!(mask_sensitive(engine), engine);
        assert!(!mask_sensitive("Playing: https://example.com/My.acelive").contains("My.acelive"));
    }

    #[test]
    fn mask_launcher_args_hides_local_paths_but_keeps_options_and_links() {
        let args = [
            "--check-link".to_owned(),
            "/home/someone/My Channel.acelive".to_owned(),
        ];
        assert_eq!(
            mask_launcher_args(&args),
            "--check-link <local .acelive file>"
        );
        let masked = mask_launcher_args(&["file:///home/someone/My Channel.acelive".to_owned()]);
        assert_eq!(masked, "<local .acelive file>");
        let link = format!("acestream://{SAMPLE_HEX_LOWER}");
        let masked = mask_launcher_args(&["--check-link".to_owned(), link]);
        assert!(masked.starts_with("--check-link acestream://"), "{masked}");
        assert!(!masked.contains(SAMPLE_HEX_LOWER), "{masked}");
    }

    #[test]
    fn file_url_with_a_remote_host_is_rejected_on_every_os() {
        for raw in [
            "file://server/share/x.acelive",
            "file://192.0.2.1/x.acelive",
            "file://SERVER/My%20Channel.acelive",
        ] {
            assert_eq!(
                parse_playback_input(raw),
                Err(InputError::NonLocalPath),
                "{raw}"
            );
        }
        let message = InputError::NonLocalPath.to_string();
        assert_eq!(
            message,
            "network and device paths are not supported for local files"
        );
        assert!(
            InputError::NonLocalPath
                .localized(crate::i18n::Lang::Ru)
                .contains("сетевые пути")
        );
    }

    #[test]
    fn file_url_with_localhost_or_empty_host_still_parses() {
        let dir = std::env::temp_dir().join(format!("swarmplay-local-host-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("My Channel.acelive");
        fs::write(&file, b"d8:announce1:xe").expect("write .acelive");
        let url = Url::from_file_path(&file).expect("file url");
        assert!(parse_playback_input(url.as_str()).is_ok());
        let with_localhost = url.as_str().replacen("file://", "file://localhost", 1);
        assert!(
            parse_playback_input(&with_localhost).is_ok(),
            "{with_localhost}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_network_and_device_paths_are_rejected_before_any_file_access() {
        for raw in [
            r"\\server\share\x.acelive",
            r"//server/share/x.acelive",
            r"\\?\UNC\server\share\x.acelive",
            r"\\.\pipe\x.acelive",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\x.acelive",
            r"\\?\GLOBALROOT\Device\x.acelive",
        ] {
            assert_eq!(
                parse_playback_input(raw),
                Err(InputError::NonLocalPath),
                "{raw}"
            );
            assert_eq!(
                read_validated_local_acelive(Path::new(raw)),
                Err(InputError::NonLocalPath),
                "{raw}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_drive_paths_are_not_treated_as_network_paths() {
        // The file does not exist: the error must come from the file check, not the origin check.
        for raw in [r"C:\Users\Public\x.acelive", r"\\?\C:\x.acelive"] {
            let err = parse_playback_input(raw).expect_err("missing file");
            assert!(
                matches!(err, InputError::InvalidLocalFile(_)),
                "{raw}: {err}"
            );
        }
    }
}
