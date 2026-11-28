//! The launcher's single interface to the P2P engine (ADR 0006).
//!
//! Everything Swarmplay needs from the engine goes through [`EngineApi`]: building the launch
//! command, the readiness probe, mapping an engine-neutral [`StreamSelector`] to playback and
//! status URLs (including the compat lease handshake), and closing a session. No other module
//! builds engine URLs. A compatible fork only needs a new `third-party.toml` source; a different
//! engine would add another `EngineApi` implementation and must pass `tests/engine_contract.rs`.
//!
//! Engine-specific *data formats* that are consumed elsewhere are part of the same contract and
//! documented in `docs/engine-notes.md`: the `/status` JSON parsed by the mpv overlay script and
//! the log lines masked by `crate::input::mask_sensitive`.

use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::config::{AppConfig, AppPaths};
use crate::engine::process::build_outpace_command;
use crate::http::{HttpTimeouts, build_loopback_agent};
use crate::input::StreamSelector;
use crate::logging::Logger;

const MAX_HEALTH_BODY_BYTES: u64 = 64;
const LEASE_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// How the overlay must interpret the status URL (`native` `/status` JSON or `compat` stat JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiMode {
    Native,
    Compat,
}

impl ApiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Compat => "compat",
        }
    }
}

/// Engine-relative paths for one selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRoutes {
    /// Path mpv opens (MPEG-TS). Also used to reopen the session after a drop.
    pub playback_path: String,
    /// Path to poll for status; `None` when only a lease can provide one.
    pub status_path: Option<String>,
    /// Path of a JSON lease that returns `playback_url` + `stat_url`, when supported.
    pub lease_path: Option<String>,
}

/// Absolute URLs handed to mpv and the overlay for one playback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEndpoints {
    pub stream_url: String,
    /// Empty when the engine offers no status URL for this stream.
    pub status_url: String,
    /// URL the overlay reopens after a drop (restarts the engine session if it was closed).
    pub reopen_url: String,
    pub api_mode: ApiMode,
}

/// Everything the launcher may ask of a local P2P engine.
pub trait EngineApi {
    /// Loopback port the engine listens on.
    fn port(&self) -> u16;

    /// `http://127.0.0.1:<port>`; the engine is always bound to loopback only.
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port())
    }

    /// Shell-free command that starts the engine bound to `127.0.0.1:<port>`.
    fn launch_command(&self, bin: &Path, paths: &AppPaths, config: &AppConfig) -> Command;

    /// Readiness probe URL (must not start or keep alive any stream session).
    fn health_url(&self) -> String;

    /// Returns a short description (`HTTP 200 ok`) when the engine is ready.
    fn probe_health(&self, timeout: Duration) -> Result<String, String>;

    /// Maps a selector to engine-relative paths. Pure: performs no I/O.
    fn routes(&self, selector: &StreamSelector) -> StreamRoutes;

    /// Resolves the absolute URLs for a selector, performing any lease handshake.
    fn open_stream(
        &self,
        selector: &StreamSelector,
        logger: &Logger,
    ) -> Result<StreamEndpoints, String>;

    /// URL to close after the window switched from `previous_stream_url` to `new_stream_url`,
    /// or `None` when nothing should (or can) be closed.
    fn closable_session_url(
        &self,
        previous_stream_url: Option<&str>,
        new_stream_url: &str,
    ) -> Option<String>;

    /// Closes a session returned by [`EngineApi::closable_session_url`]; an already-closed
    /// session is success.
    fn close_session(&self, session_url: &str) -> Result<u16, String>;
}

/// Outpace HTTP API (`outpace serve`, pinned in third-party.toml; see docs/engine-notes.md). Compatible forks that
/// keep the same routes and `OUTPACE_*` variables use this implementation unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutpaceApi {
    port: u16,
}

impl OutpaceApi {
    pub const HEALTH_PATH: &'static str = "/healthz";
    const NATIVE_PREFIX: &'static str = "/streams/ace/";
    const COMPAT_GETSTREAM: &'static str = "/ace/getstream";

    pub const fn new(port: u16) -> Self {
        Self { port }
    }
}

#[derive(Debug, Deserialize)]
struct LeaseEnvelope {
    response: Option<LeaseResponse>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LeaseResponse {
    playback_url: String,
    stat_url: Option<String>,
}

/// Parses a compat lease body. `Ok(None)` means "no lease, use the direct URL"; `Err` carries
/// the engine's error (HTTP 200 with `{"response": null, "error": "..."}` is common).
pub fn parse_lease_json(body: &str) -> Result<Option<(String, String)>, String> {
    let envelope: LeaseEnvelope =
        serde_json::from_str(body).map_err(|err| format!("invalid compat JSON: {err}"))?;
    if let Some(err) = envelope.error
        && !err.trim().is_empty()
    {
        return Err(err);
    }
    Ok(envelope
        .response
        .map(|resp| (resp.playback_url, resp.stat_url.unwrap_or_default())))
}

/// Interprets a compat lease body for the engine at `base` (`http://127.0.0.1:<port>`).
///
/// `Err` only for an engine error carried in valid JSON. A body that is not lease JSON, or a
/// lease whose URLs do not point at this engine, gives `Ok(None)`: the caller plays the direct
/// compat URL instead.
fn lease_from_body(body: &str, base: &str) -> Result<Option<(String, String)>, String> {
    let Ok(envelope) = serde_json::from_str::<LeaseEnvelope>(body) else {
        return Ok(None);
    };
    if let Some(err) = envelope.error
        && !err.trim().is_empty()
    {
        return Err(err);
    }
    let prefix = format!("{base}/");
    let ours = |url: &str| {
        url.starts_with(&prefix)
            && url.bytes().all(|b| b.is_ascii_graphic())
            && !url.contains(['@', '\\'])
    };
    Ok(envelope
        .response
        .map(|resp| (resp.playback_url, resp.stat_url.unwrap_or_default()))
        .filter(|(playback, stat)| ours(playback) && (stat.is_empty() || ours(stat))))
}

impl EngineApi for OutpaceApi {
    fn port(&self) -> u16 {
        self.port
    }

    fn launch_command(&self, bin: &Path, paths: &AppPaths, config: &AppConfig) -> Command {
        build_outpace_command(bin, self.port, paths, config)
    }

    fn health_url(&self) -> String {
        format!("{}{}", self.base_url(), Self::HEALTH_PATH)
    }

    fn probe_health(&self, timeout: Duration) -> Result<String, String> {
        let agent = build_loopback_agent(HttpTimeouts::all(timeout));
        let response = agent
            .get(&self.health_url())
            .call()
            .map_err(|err| format!("transport error: {err}"))?;
        let status = response.status().as_u16();
        let mut body = String::new();
        if let Err(err) = response
            .into_body()
            .into_reader()
            .take(MAX_HEALTH_BODY_BYTES)
            .read_to_string(&mut body)
        {
            return Err(format!("HTTP {status} read error: {err}"));
        }
        let trimmed = body.trim();
        if status == 200 && trimmed == "ok" {
            Ok(format!("HTTP {status} {trimmed}"))
        } else {
            Err(format!("HTTP {status} unexpected body: {trimmed}"))
        }
    }

    fn routes(&self, selector: &StreamSelector) -> StreamRoutes {
        let native = |token: String| StreamRoutes {
            playback_path: format!("{}{token}", Self::NATIVE_PREFIX),
            status_path: Some(format!("{}{token}/status", Self::NATIVE_PREFIX)),
            lease_path: None,
        };
        match selector {
            // A bare 40-hex token is Outpace's default content-id selector.
            StreamSelector::ContentId(hex) => native(hex.clone()),
            StreamSelector::Infohash(hex) => native(format!("ih:{hex}")),
            StreamSelector::Forward(query) => StreamRoutes {
                playback_path: format!("{}?{query}&format=", Self::COMPAT_GETSTREAM),
                status_path: None,
                lease_path: Some(format!("{}?{query}&format=json", Self::COMPAT_GETSTREAM)),
            },
            StreamSelector::LocalTransportFile(_) => StreamRoutes {
                playback_path: String::new(),
                status_path: None,
                lease_path: None,
            },
        }
    }

    fn open_stream(
        &self,
        selector: &StreamSelector,
        logger: &Logger,
    ) -> Result<StreamEndpoints, String> {
        if selector.local_transport_file().is_some() {
            return Err(
                "local transport file must be opened via isolated local transport server"
                    .to_owned(),
            );
        }
        let base = self.base_url();
        let routes = self.routes(selector);
        let direct = format!("{base}{}", routes.playback_path);

        let Some(lease_path) = routes.lease_path else {
            let endpoints = StreamEndpoints {
                stream_url: direct.clone(),
                status_url: routes
                    .status_path
                    .map(|p| format!("{base}{p}"))
                    .unwrap_or_default(),
                reopen_url: direct,
                api_mode: ApiMode::Native,
            };
            logger.debug(&format!(
                "Resolved native endpoints: stream={}, status={}",
                endpoints.stream_url, endpoints.status_url
            ));
            return Ok(endpoints);
        };

        let fallback = || StreamEndpoints {
            stream_url: direct.clone(),
            status_url: String::new(),
            reopen_url: direct.clone(),
            api_mode: ApiMode::Compat,
        };
        let lease_url = format!("{base}{lease_path}");
        logger.debug(&format!("Requesting compat lease: {lease_url}"));
        let agent = build_loopback_agent(HttpTimeouts::total(LEASE_TIMEOUT));
        match agent.get(&lease_url).call() {
            Ok(resp) if resp.status().as_u16() < 400 => {
                let status = resp.status().as_u16();
                match resp.into_body().read_to_string() {
                    Ok(body) => {
                        logger.debug(&format!("Compat lease HTTP {status}: {body}"));
                        match lease_from_body(&body, &base)? {
                            Some((playback_url, stat_url)) => Ok(StreamEndpoints {
                                stream_url: playback_url,
                                status_url: stat_url,
                                reopen_url: direct.clone(),
                                api_mode: ApiMode::Compat,
                            }),
                            None => Ok(fallback()),
                        }
                    }
                    Err(err) => {
                        logger.warn(&format!("failed reading compat lease body: {err}"));
                        Ok(fallback())
                    }
                }
            }
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body = resp.into_body().read_to_string().unwrap_or_default();
                logger.debug(&format!("Compat lease error HTTP {code}: {body}"));
                // An engine error in JSON is reported; anything else (plain-text or empty
                // error pages) falls back to the direct URL below.
                lease_from_body(&body, &base)?;
                logger.warn(&format!(
                    "compat lease returned HTTP {code}; falling back to direct compat URL"
                ));
                Ok(fallback())
            }
            Err(err) => {
                logger.warn(&format!(
                    "compat lease transport error ({err}); falling back to direct compat URL"
                ));
                Ok(fallback())
            }
        }
    }

    fn closable_session_url(
        &self,
        previous_stream_url: Option<&str>,
        new_stream_url: &str,
    ) -> Option<String> {
        // Only native sessions on our own engine have a DELETE route; compat leases are
        // dropped by the engine once no client is attached.
        let previous = previous_stream_url?.trim();
        let prefix = format!("{}{}", self.base_url(), Self::NATIVE_PREFIX);
        let selector = previous.strip_prefix(&prefix)?;
        let valid_selector = !selector.is_empty()
            && selector
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'));
        (valid_selector && previous != new_stream_url).then(|| previous.to_owned())
    }

    fn close_session(&self, session_url: &str) -> Result<u16, String> {
        let agent = build_loopback_agent(HttpTimeouts::total(CLOSE_TIMEOUT));
        let resp = agent
            .delete(session_url)
            .call()
            .map_err(|err| err.to_string())?;
        match resp.status().as_u16() {
            code @ (200..400 | 404) => Ok(code),
            code => Err(format!("HTTP {code}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn outpace_routes_match_engine_notes() {
        let api = OutpaceApi::new(16878);
        assert_eq!(api.health_url(), "http://127.0.0.1:16878/healthz");

        let cid = api.routes(&StreamSelector::ContentId(ID.into()));
        assert_eq!(cid.playback_path, format!("/streams/ace/{ID}"));
        assert_eq!(
            cid.status_path.as_deref(),
            Some(format!("/streams/ace/{ID}/status").as_str())
        );
        assert_eq!(cid.lease_path, None);

        let ih = api.routes(&StreamSelector::Infohash(ID.into()));
        assert_eq!(ih.playback_path, format!("/streams/ace/ih:{ID}"));

        let fwd = api.routes(&StreamSelector::Forward(format!("id={ID}&index=2")));
        assert_eq!(
            fwd.playback_path,
            format!("/ace/getstream?id={ID}&index=2&format=")
        );
        assert_eq!(
            fwd.lease_path.as_deref(),
            Some(format!("/ace/getstream?id={ID}&index=2&format=json").as_str())
        );
        assert_eq!(fwd.status_path, None);

        let local = StreamSelector::LocalTransportFile(std::path::PathBuf::from("sample.acelive"));
        let local_routes = api.routes(&local);
        assert_eq!(local_routes.playback_path, "");
        assert_eq!(local_routes.status_path, None);
        assert_eq!(local_routes.lease_path, None);
    }

    #[test]
    fn closable_session_only_for_other_native_sessions_on_our_engine() {
        let api = OutpaceApi::new(16878);
        let native = format!("http://127.0.0.1:16878/streams/ace/{ID}");
        let other = format!("http://127.0.0.1:16878/streams/ace/ih:{ID}");
        assert_eq!(
            api.closable_session_url(Some(&native), &other),
            Some(native.clone())
        );
        assert_eq!(api.closable_session_url(Some(&native), &native), None);
        assert_eq!(
            OutpaceApi::new(16879).closable_session_url(Some(&native), &other),
            None
        );
        assert_eq!(api.closable_session_url(None, &other), None);
        let compat = "http://127.0.0.1:16878/ace/r/abc/def";
        assert_eq!(api.closable_session_url(Some(compat), &other), None);
        let foreign = format!("http://198.51.100.1:16878/streams/ace/{ID}");
        assert_eq!(api.closable_session_url(Some(&foreign), &other), None);
        let weird = "http://127.0.0.1:16878/streams/ace/x?y=1";
        assert_eq!(api.closable_session_url(Some(weird), &other), None);
    }

    #[test]
    fn lease_parser_handles_success_and_error() {
        let ok_json = r#"{"response":{"playback_url":"http://127.0.0.1:16878/ace/r/1/2","stat_url":"http://127.0.0.1:16878/ace/stat/1/2"},"error":null}"#;
        assert_eq!(
            parse_lease_json(ok_json).unwrap(),
            Some((
                "http://127.0.0.1:16878/ace/r/1/2".to_owned(),
                "http://127.0.0.1:16878/ace/stat/1/2".to_owned()
            ))
        );
        let err_json = r#"{"response":null,"error":"stream metadata unavailable"}"#;
        assert_eq!(
            parse_lease_json(err_json).unwrap_err(),
            "stream metadata unavailable"
        );
    }

    #[test]
    fn lease_body_falls_back_on_non_json_and_foreign_urls() {
        let base = "http://127.0.0.1:20000";
        // F-27: plain-text error pages (HTTP 503 "busy") mean "play the direct URL".
        assert_eq!(lease_from_body("busy", base), Ok(None));
        assert_eq!(lease_from_body("", base), Ok(None));
        // An engine error in JSON is still reported.
        assert_eq!(
            lease_from_body(r#"{"response":null,"error":"no peers"}"#, base),
            Err("no peers".to_owned())
        );
        let lease = |playback: &str, stat: &str| {
            format!(
                r#"{{"response":{{"playback_url":"{playback}","stat_url":"{stat}"}},"error":null}}"#
            )
        };
        assert_eq!(
            lease_from_body(
                &lease("http://127.0.0.1:20000/p", "http://127.0.0.1:20000/s"),
                base
            ),
            Ok(Some((
                "http://127.0.0.1:20000/p".to_owned(),
                "http://127.0.0.1:20000/s".to_owned()
            )))
        );
        // Lease URLs must point at this engine.
        for (playback, stat) in [
            ("http://example.invalid/p", ""),
            ("http://127.0.0.1:20001/p", ""),
            ("http://127.0.0.1:20000@example.invalid/p", ""),
            ("http://127.0.0.1:20000/p", "http://example.invalid/s"),
            ("-o/etc/x", ""),
        ] {
            assert_eq!(
                lease_from_body(&lease(playback, stat), base),
                Ok(None),
                "{playback}"
            );
        }
    }
}
