//! Loopback port selection and HTTP `/healthz` probing for Outpace.

use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::time::Duration;

use crate::engine::api::{EngineApi, OutpaceApi};

const PREFERRED_PORT_PROBE_SPAN: u16 = 20;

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

/// Delays between `/healthz` attempts while the engine starts: short at first (it is often up
/// within tens of milliseconds), then capped so a slow start does not flood it.
#[derive(Debug)]
pub struct HealthPollBackoff {
    next: Duration,
}

impl HealthPollBackoff {
    const FIRST: Duration = Duration::from_millis(20);
    const MAX: Duration = Duration::from_millis(100);

    pub fn new() -> Self {
        Self { next: Self::FIRST }
    }

    /// The delay before the next attempt (20, 40, 80, then 100 ms).
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(Self::MAX);
        delay
    }
}

impl Default for HealthPollBackoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Probes the engine readiness URL and returns the formatted response status/body on success
/// (`HTTP 200 ok`) or a descriptive error reason on failure.
///
/// Thin port-based wrapper over [`EngineApi::probe_health`] for the supervisor and diagnose.
pub fn probe_healthz_detailed(port: u16, timeout: Duration) -> Result<String, String> {
    OutpaceApi::new(port).probe_health(timeout)
}

/// Returns `true` only when the engine readiness probe succeeds.
pub fn probe_healthz(port: u16, timeout: Duration) -> bool {
    probe_healthz_detailed(port, timeout).is_ok()
}

#[cfg(test)]
mod tests {

    #[test]
    fn health_poll_backoff_starts_short_and_caps() {
        let mut backoff = HealthPollBackoff::new();
        let delays: Vec<u64> = (0..6)
            .map(|_| backoff.next_delay().as_millis() as u64)
            .collect();
        assert_eq!(delays, [20, 40, 80, 100, 100, 100]);
    }

    use super::*;
    use std::io::{Read, Write};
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
