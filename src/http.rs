//! Centralized HTTP/HTTPS client construction backed by `rustls` and `rustls-platform-verifier`.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use rustls_platform_verifier::BuilderVerifierExt;

/// Configurable per-stage timeouts for [`build_http_agent`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HttpTimeouts {
    pub connect: Option<Duration>,
    pub read: Option<Duration>,
    pub write: Option<Duration>,
    pub total: Option<Duration>,
}

impl HttpTimeouts {
    /// Applies an overall request timeout (`ureq::AgentBuilder::timeout`).
    pub const fn total(duration: Duration) -> Self {
        Self {
            connect: None,
            read: None,
            write: None,
            total: Some(duration),
        }
    }

    /// Applies connect and read timeouts suitable for streamed file downloads.
    pub const fn download(connect: Duration, read: Duration) -> Self {
        Self {
            connect: Some(connect),
            read: Some(read),
            write: None,
            total: None,
        }
    }

    /// Applies the same timeout to connect, read, write, and total request duration.
    pub const fn all(duration: Duration) -> Self {
        Self {
            connect: Some(duration),
            read: Some(duration),
            write: Some(duration),
            total: Some(duration),
        }
    }
}

/// TLS settings with the OS trust store. If the OS verifier cannot be set up (for example no
/// CA certificates on a minimal system), HTTPS falls back to an empty trust store: requests
/// then fail with a certificate error instead of crashing the launcher.
fn default_tls_config() -> Arc<ClientConfig> {
    static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Arc::clone(TLS_CONFIG.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            // Invariant: the ring provider always supports TLS 1.2 and 1.3.
            .expect("ring provider supports safe default TLS versions");
        let config = match builder.clone().with_platform_verifier() {
            Ok(verified) => verified.with_no_client_auth(),
            Err(_) => builder
                .with_root_certificates(RootCertStore::empty())
                .with_no_client_auth(),
        };
        Arc::new(config)
    }))
}

fn apply_timeouts(mut builder: ureq::AgentBuilder, timeouts: HttpTimeouts) -> ureq::AgentBuilder {
    if let Some(d) = timeouts.connect {
        builder = builder.timeout_connect(d);
    }
    if let Some(d) = timeouts.read {
        builder = builder.timeout_read(d);
    }
    if let Some(d) = timeouts.write {
        builder = builder.timeout_write(d);
    }
    if let Some(d) = timeouts.total {
        builder = builder.timeout(d);
    }
    builder
}

/// Builds a `ureq::Agent` for Internet HTTPS (`rustls` with the OS trust store verifier).
/// Plain `http://` requests and HTTPS-to-HTTP redirects are refused.
pub fn build_http_agent(timeouts: HttpTimeouts) -> ureq::Agent {
    apply_timeouts(ureq::AgentBuilder::new(), timeouts)
        .tls_config(default_tls_config())
        .https_only(true)
        .build()
}

/// Builds a `ureq::Agent` for the local engine (`http://127.0.0.1:<port>`): no OS trust store
/// is loaded and redirects are not followed, so engine calls cannot be sent elsewhere.
pub fn build_loopback_agent(timeouts: HttpTimeouts) -> ureq::Agent {
    apply_timeouts(ureq::AgentBuilder::new(), timeouts)
        .redirects(0)
        .build()
}

/// Builds a `ureq::Agent` configured with an explicit set of trusted root certificates.
///
/// Intended for integration tests running against an ephemeral local HTTPS mock server.
pub fn build_http_agent_with_roots(
    timeouts: HttpTimeouts,
    root_certs: impl IntoIterator<Item = CertificateDer<'static>>,
) -> Result<ureq::Agent, String> {
    let mut store = RootCertStore::empty();
    for cert in root_certs {
        store
            .add(cert)
            .map_err(|err| format!("invalid root certificate: {err}"))?;
    }

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("failed configuring TLS protocol versions: {err}"))?
        .with_root_certificates(store)
        .with_no_client_auth();

    Ok(apply_timeouts(ureq::AgentBuilder::new(), timeouts)
        .tls_config(Arc::new(config))
        .build())
}
