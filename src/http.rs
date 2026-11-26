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

fn default_tls_config() -> Arc<ClientConfig> {
    static TLS_CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Arc::clone(TLS_CONFIG.get_or_init(|| {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring provider supports safe default TLS versions")
            .with_platform_verifier()
            .expect("initialize OS TLS platform certificate verifier")
            .with_no_client_auth();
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

/// Builds a `ureq::Agent` configured with `rustls` (`ring`) and the OS trust store verifier.
pub fn build_http_agent(timeouts: HttpTimeouts) -> ureq::Agent {
    apply_timeouts(ureq::AgentBuilder::new(), timeouts)
        .tls_config(default_tls_config())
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
