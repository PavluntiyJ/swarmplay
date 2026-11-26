//! Loopback port selection and HTTP `/healthz` probing for Outpace.

use std::io::{self, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

const PREFERRED_PORT_PROBE_SPAN: u16 = 20;
const MAX_HEALTHZ_BODY_BYTES: u64 = 64;

/// Selects a free TCP port bound strictly to `127.0.0.1`.
///
/// Probes `preferred..=preferred.saturating_add(20)` first (skipping `0` if
/// `preferred == 0`) and falls back to an OS-assigned ephemeral loopback port.
pub fn select_loopback_port(preferred: u16) -> io::Result<u16> {
    if preferred != 0 {
        let end = preferred.saturating_add(PREFERRED_PORT_PROBE_SPAN);
        for port in preferred..=end {
            if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                drop(listener);
                return Ok(port);
            }
        }
    }

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// Probes `http://127.0.0.1:<port>/healthz` and returns the formatted response status/body on
/// success (`HTTP 200 ok`) or a descriptive error reason on failure.
pub fn probe_healthz_detailed(port: u16, timeout: Duration) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .timeout_write(timeout)
        .timeout(timeout)
        .build();

    let url = format!("http://127.0.0.1:{port}/healthz");
    let response = agent.get(&url).call().map_err(|err| match err {
        ureq::Error::Status(code, _) => format!("HTTP {code}"),
        ureq::Error::Transport(t) => format!("transport error: {t}"),
    })?;

    let status = response.status();
    let mut body = String::new();
    let mut reader = response.into_reader().take(MAX_HEALTHZ_BODY_BYTES);
    if let Err(err) = reader.read_to_string(&mut body) {
        return Err(format!("HTTP {status} read error: {err}"));
    }

    let trimmed = body.trim();
    if status == 200 && trimmed == "ok" {
        Ok(format!("HTTP {status} {trimmed}"))
    } else {
        Err(format!("HTTP {status} unexpected body: {trimmed}"))
    }
}

/// Probes `http://127.0.0.1:<port>/healthz` and returns `true` only when Outpace
/// replies with HTTP `200` and a trimmed body of `"ok"`.
pub fn probe_healthz(port: u16, timeout: Duration) -> bool {
    probe_healthz_detailed(port, timeout).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::thread;

    fn find_free_contiguous_range(count: u16) -> (u16, Vec<TcpListener>) {
        for base in (20_000u16..55_000u16).step_by(usize::from(count) + 5) {
            let mut listeners = Vec::with_capacity(usize::from(count));
            let mut all_bound = true;
            for offset in 0..count {
                match TcpListener::bind((Ipv4Addr::LOCALHOST, base + offset)) {
                    Ok(listener) => listeners.push(listener),
                    Err(_) => {
                        all_bound = false;
                        break;
                    }
                }
            }
            if all_bound {
                return (base, listeners);
            }
        }
        panic!("could not reserve a free contiguous loopback port range for test");
    }

    #[test]
    fn preferred_port_available_is_selected() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind ephemeral");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);

        let selected = select_loopback_port(port).expect("select preferred");
        assert_eq!(selected, port);
    }

    #[test]
    fn occupied_preferred_port_picks_next_free_port() {
        let (base, mut listeners) = find_free_contiguous_range(3);
        // Keep `base` occupied, free `base + 1` and `base + 2`.
        let _occupied = listeners.remove(0);
        drop(listeners);

        let selected = select_loopback_port(base).expect("select fallback in range");
        assert!(selected > base && selected <= base + PREFERRED_PORT_PROBE_SPAN);
    }

    #[test]
    fn full_preferred_range_occupied_falls_back_to_ephemeral_port() {
        let span = PREFERRED_PORT_PROBE_SPAN + 1;
        let (base, _occupied_range) = find_free_contiguous_range(span);

        let selected = select_loopback_port(base).expect("select ephemeral fallback");
        assert!(selected < base || selected > base + PREFERRED_PORT_PROBE_SPAN);
        assert_ne!(selected, 0);
    }

    #[test]
    fn probe_healthz_validates_http_200_and_ok_body() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind mock");
        let port = listener.local_addr().expect("local addr").port();

        let handle = thread::spawn(move || {
            let responses = [
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            ];
            for body in responses {
                let (mut stream, _) = listener.accept().expect("accept probe");
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
            }
        });

        assert!(probe_healthz(port, Duration::from_secs(1)));
        assert!(!probe_healthz(port, Duration::from_secs(1)));
        assert!(!probe_healthz(port, Duration::from_secs(1)));

        handle.join().expect("mock thread finished");
        assert!(!probe_healthz(port, Duration::from_millis(200)));
    }
}
