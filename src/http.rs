//! Centralized HTTP/HTTPS client construction backed by `rustls` and `rustls-platform-verifier`.

use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use ureq::Agent;
use ureq::config::ConfigBuilder;
use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
use ureq::typestate::AgentScope;

/// Configurable per-stage timeouts for [`build_http_agent`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpTimeouts {
    pub connect: Option<Duration>,
    pub read: Option<Duration>,
    pub write: Option<Duration>,
    pub total: Option<Duration>,
}

impl HttpTimeouts {
    /// Applies an overall request timeout (`timeout_global`).
    pub const fn total(duration: Duration) -> Self {
        Self {
            connect: None,
            read: None,
            write: None,
            total: Some(duration),
        }
    }

    /// Applies connect and per-read timeouts suitable for streamed file downloads: a stalled
    /// transfer fails, a slow one that keeps receiving data does not.
    pub const fn download(connect: Duration, read: Duration) -> Self {
        Self {
            connect: Some(connect),
            read: Some(read),
            write: None,
            total: None,
        }
    }

    /// Applies the same timeout to connect, each read and write, and the total request duration.
    pub const fn all(duration: Duration) -> Self {
        Self {
            connect: Some(duration),
            read: Some(duration),
            write: Some(duration),
            total: Some(duration),
        }
    }
}

/// TLS settings for Internet HTTPS: `rustls` with `ring` and the OS trust store verifier.
/// If the OS verifier cannot be set up (for example no CA certificates on a minimal system),
/// the request fails with an error instead of crashing the launcher.
fn platform_tls_config() -> TlsConfig {
    tls_config_with_roots(RootCerts::PlatformVerifier)
}

// `rustls` 0.23.48 deprecates the `ring` provider (no post-quantum key exchange). ADR 0005 keeps
// `ring` on purpose: no C toolchain dependencies and a clean static-CRT build.
#[allow(deprecated)]
fn tls_config_with_roots(roots: RootCerts) -> TlsConfig {
    TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        // Always explicit: the ureq default (bundled WebPKI roots) is not compiled in.
        .root_certs(roots)
        .build()
}

/// Settings shared by every agent: no proxy from the environment, status codes returned as
/// responses (callers read error bodies and decide), and the timeouts.
fn base_config(timeouts: HttpTimeouts, tls: TlsConfig) -> ConfigBuilder<AgentScope> {
    Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .tls_config(tls)
        .timeout_connect(timeouts.connect)
        .timeout_per_read(timeouts.read)
        .timeout_per_write(timeouts.write)
        .timeout_global(timeouts.total)
}

/// Builds a `ureq::Agent` for Internet HTTPS (`rustls` with the OS trust store verifier).
/// Plain `http://` requests and HTTPS-to-HTTP redirects are refused.
pub fn build_http_agent(timeouts: HttpTimeouts) -> Agent {
    base_config(timeouts, platform_tls_config())
        .https_only(true)
        .build()
        .new_agent()
}

/// Builds a `ureq::Agent` for the local engine (`http://127.0.0.1:<port>`): no OS trust store
/// is loaded, no proxy is used, and redirects are not followed (a 3xx is returned as the
/// response), so engine calls cannot be sent elsewhere.
pub fn build_loopback_agent(timeouts: HttpTimeouts) -> Agent {
    base_config(
        timeouts,
        tls_config_with_roots(RootCerts::new_with_certs(&[])),
    )
    .max_redirects(0)
    .max_redirects_will_error(false)
    .build()
    .new_agent()
}

/// Builds a `ureq::Agent` configured with an explicit set of trusted root certificates.
///
/// Intended for integration tests running against an ephemeral local HTTPS mock server.
pub fn build_http_agent_with_roots(
    timeouts: HttpTimeouts,
    root_certs: impl IntoIterator<Item = CertificateDer<'static>>,
) -> Result<Agent, String> {
    let certs: Vec<Certificate<'static>> = root_certs
        .into_iter()
        .map(|der| Certificate::from_der(der.as_ref()).to_owned())
        .collect();
    if certs.is_empty() {
        return Err("no root certificates given".to_owned());
    }
    Ok(base_config(
        timeouts,
        tls_config_with_roots(RootCerts::new_with_certs(&certs)),
    )
    .build()
    .new_agent())
}
