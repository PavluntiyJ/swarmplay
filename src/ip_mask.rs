//! IP address redaction with stable per-log pseudonyms (`peer-1`, `self-1`, ...).
//!
//! Peer and public addresses must never reach logs, the `--debug` console, `--diagnose`
//! output, or `--collect-logs` archives. Each distinct address is replaced by a stable alias
//! for the lifetime of one [`IpAliases`] table (one log writer), so a log still shows that two
//! lines refer to the same peer. Ports are kept. Loopback (`127.0.0.0/8`, `::1`) and the
//! unspecified addresses (`0.0.0.0`, `::`) are left untouched because they are Swarmplay's own
//! bind addresses and carry no personal information.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;

/// Mutable alias table shared by every line written through one logger.
#[derive(Debug, Default)]
pub struct IpAliases {
    inner: Mutex<AliasTable>,
}

#[derive(Debug, Default)]
struct AliasTable {
    by_addr: HashMap<IpAddr, String>,
    next_peer: usize,
    next_self: usize,
}

impl IpAliases {
    pub fn new() -> Self {
        Self::default()
    }

    fn alias_for(&self, addr: IpAddr, is_self: bool) -> String {
        let mut table = match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(existing) = table.by_addr.get(&addr) {
            return existing.clone();
        }
        let alias = if is_self {
            table.next_self += 1;
            format!("self-{}", table.next_self)
        } else {
            table.next_peer += 1;
            format!("peer-{}", table.next_peer)
        };
        table.by_addr.insert(addr, alias.clone());
        alias
    }
}

fn is_exempt(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
    }
}

fn is_candidate_byte(b: u8) -> bool {
    b.is_ascii_hexdigit() || b == b':' || b == b'.'
}

/// Returns `true` when the text right before `start` reports our own public address
/// (Outpace logs lines such as `observed yourip 203.0.113.7`).
fn preceded_by_self_marker(input: &str, start: usize) -> bool {
    let window_start = start.saturating_sub(24);
    let window = &input.as_bytes()[window_start..start];
    window.windows(6).any(|w| w.eq_ignore_ascii_case(b"yourip"))
        || window
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"external_"))
        || window
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"public_ip"))
}

/// Tries to interpret `run` (ASCII hex digits, `:` and `.`) as an address, possibly followed
/// by `:<port>` for IPv4. Returns the parsed address and its byte length inside `run`.
fn parse_address_prefix(run: &str) -> Option<(IpAddr, usize)> {
    let colons = run.bytes().filter(|&b| b == b':').count();
    if colons >= 2
        && let Ok(v6) = run.parse::<Ipv6Addr>()
    {
        return Some((IpAddr::V6(v6), run.len()));
    }
    // IPv4, optionally with a trailing `:port` (kept verbatim by the caller).
    let v4_part = match run.split_once(':') {
        Some((left, right)) if colons == 1 && right.bytes().all(|b| b.is_ascii_digit()) => left,
        Some(_) => return None,
        None => run,
    };
    if v4_part.bytes().filter(|&b| b == b'.').count() == 3
        && let Ok(v4) = v4_part.parse::<Ipv4Addr>()
    {
        return Some((IpAddr::V4(v4), v4_part.len()));
    }
    None
}

/// Replaces every non-exempt IPv4/IPv6 address in `input` with a stable alias from `aliases`.
pub fn mask_ip_addresses(input: &str, aliases: &IpAliases) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;
    let mut copied_until = 0usize;

    while idx < bytes.len() {
        if !is_candidate_byte(bytes[idx]) {
            idx += 1;
            continue;
        }
        let start = idx;
        while idx < bytes.len() && is_candidate_byte(bytes[idx]) {
            idx += 1;
        }
        // All candidate bytes are ASCII, so `start..idx` is on char boundaries.
        // A single leading `:` is a key separator (`addr:1.2.3.4`, `yourip:...`), so the word
        // before it does not glue onto the address. IPv6 `::` prefixes are kept intact.
        let colon_separated = bytes[start] == b':' && bytes.get(start + 1) != Some(&b':');
        let boundary_before = start == 0
            || colon_separated
            || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let boundary_after =
            idx == bytes.len() || !(bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_');
        if !boundary_after {
            continue;
        }
        let mut start = start;
        if !boundary_before {
            // A key whose last letters are hex digits glues onto the address (`ipv4:1.2.3.4`,
            // `id:1.2.3.4`, `bind:...`): retry from its first single `:` separator.
            let Some(colon) = (start..idx).find(|&j| {
                bytes[j] == b':'
                    && bytes.get(j + 1) != Some(&b':')
                    && (j == 0 || bytes[j - 1] != b':')
            }) else {
                continue;
            };
            start = colon;
        }

        // Drop leading separators (`:1.2.3.4`, `.1.2.3.4` after a space) but keep `::`.
        while start < idx
            && (bytes[start] == b'.'
                || (bytes[start] == b':' && bytes.get(start + 1) != Some(&b':')))
        {
            start += 1;
        }
        if start == idx {
            continue;
        }
        // Trim sentence punctuation (`addr.` / `addr:`) unless the full run parses.
        let mut run = &input[start..idx];
        let mut parsed = parse_address_prefix(run);
        while parsed.is_none()
            && run.len() > 1
            && matches!(run.as_bytes()[run.len() - 1], b'.' | b':')
        {
            run = &run[..run.len() - 1];
            parsed = parse_address_prefix(run);
        }
        let Some((addr, addr_len)) = parsed else {
            continue;
        };
        if is_exempt(&addr) {
            continue;
        }

        out.push_str(&input[copied_until..start]);
        out.push_str(&aliases.alias_for(addr, preceded_by_self_marker(input, start)));
        copied_until = start + addr_len;
    }

    out.push_str(&input[copied_until..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(s: &str) -> String {
        mask_ip_addresses(s, &IpAliases::new())
    }

    #[test]
    fn masks_ipv4_with_ports_and_keeps_loopback() {
        let aliases = IpAliases::new();
        let line = "connected 198.51.100.23:8621, 203.0.113.9:8621 and again 198.51.100.23:40000";
        assert_eq!(
            mask_ip_addresses(line, &aliases),
            "connected peer-1:8621, peer-2:8621 and again peer-1:40000"
        );
        // Stable across lines written through the same table.
        assert_eq!(
            mask_ip_addresses("drop 203.0.113.9:8621", &aliases),
            "drop peer-2:8621"
        );
        let local = "OUTPACE_BIND=127.0.0.1:16878 OUTPACE_PEER_LISTEN=0.0.0.0:8621 127.1.2.3";
        assert_eq!(mask(local), local);
    }

    /// Audit F-21: keys ending in a hex digit right before the address.
    #[test]
    fn masks_addresses_after_keys_ending_in_hex_digits() {
        for (line, expected) in [
            ("ipv4:198.51.100.23", "ipv4:peer-1"),
            ("ipv6:2001:db8::42", "ipv6:peer-1"),
            ("connected:198.51.100.23:8621", "connected:peer-1:8621"),
            ("observed:203.0.113.77", "observed:peer-1"),
            ("bind:198.51.100.23", "bind:peer-1"),
            ("id:198.51.100.23", "id:peer-1"),
        ] {
            assert_eq!(mask(line), expected, "{line}");
        }
        // Loopback stays readable after such a key too.
        assert_eq!(mask("bind:127.0.0.1:16878"), "bind:127.0.0.1:16878");
        // Plain hex words with a colon are not addresses.
        assert_eq!(mask("sha:deadbeef"), "sha:deadbeef");
    }

    #[test]
    fn marks_own_external_ip_as_self() {
        let aliases = IpAliases::new();
        assert_eq!(
            mask_ip_addresses("handshake ok, observed yourip 203.0.113.77", &aliases),
            "handshake ok, observed yourip self-1"
        );
        assert_eq!(
            mask_ip_addresses("upload to 203.0.113.77:8621 from 192.0.2.4", &aliases),
            "upload to self-1:8621 from peer-1"
        );
    }

    #[test]
    fn masks_ipv6_forms_and_keeps_v6_loopback() {
        let aliases = IpAliases::new();
        let line = "peer [2001:db8::42]:8621 ok; via 2001:db8:0:1::7; mapped ::ffff:198.51.100.1; local [::1]:16878 any ::";
        assert_eq!(
            mask_ip_addresses(line, &aliases),
            "peer [peer-1]:8621 ok; via peer-2; mapped peer-3; local [::1]:16878 any ::"
        );
        assert_eq!(
            mask_ip_addresses("fe80::1 and 2001:db8::42", &aliases),
            "peer-4 and peer-1"
        );
    }

    #[test]
    fn leaves_versions_times_hashes_and_words_alone() {
        for s in [
            "outpace 1.3.0 mpv v0.40.0 Windows 10.0.26300.1",
            "AV: 00:01:23 / 00:05:00 A-V: 0.002",
            "[2026-11-26T00:00:00Z] 12:00:00.123",
            "mac aa:bb:cc:dd:ee:ff cid:0123...4567",
            "sha 4be9da3289285300fa374496c3f1bfd7bb20ac08e890d25bd5a06b28eebe4882",
            "v1.2.3.4x abc1.2.3.4 1.2.3.400",
            "deadbeef::cafe::1",
        ] {
            assert_eq!(mask(s), s, "unexpected change in {s}");
        }
    }

    #[test]
    fn handles_punctuation_and_non_ascii_neighbours() {
        assert_eq!(mask("Пир 198.51.100.23."), "Пир peer-1.");
        assert_eq!(mask("©198.51.100.23©"), "©peer-1©");
        assert_eq!(mask("ip=198.51.100.23,"), "ip=peer-1,");
        assert_eq!(mask("addr:198.51.100.23:8621"), "addr:peer-1:8621");
        assert_eq!(mask("yourip:203.0.113.77"), "yourip:self-1");
        assert_eq!(mask("fe80::1%eth0"), "peer-1%eth0");
        assert_eq!(mask("\"198.51.100.23\""), "\"peer-1\"");
        assert_eq!(mask("http://198.51.100.23:8080/x"), "http://peer-1:8080/x");
        assert_eq!(mask("🎥 2001:db8::5 🎥"), "🎥 peer-1 🎥");
    }
}
