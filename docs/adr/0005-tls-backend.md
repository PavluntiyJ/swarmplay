# ADR 0005: HTTP Client TLS Backend (`rustls` + `rustls-platform-verifier`)

- **Status**: Accepted
- **Date**: 2026-11-26

## Context

Swarmplay makes HTTPS requests in several places:
1. Downloading the pinned `mpv` `.7z` archive from SourceForge (`https://downloads.sourceforge.net/...`) on Windows (`src/mpv_download.rs`).
2. Checking GitHub Releases (`https://api.github.com/...`) when the user asks for it (player menu "Check for updates" / `--check-updates`; there is no automatic check, `src/update_check.rs`).
3. Probing `https://` reachability during `swarmplay --diagnose` (`src/diagnose.rs`).

Early Phase 2 builds configured `ureq = { version = "2", default-features = false, features = ["native-tls"] }` without calling `.tls_connector(...)` on `ureq::AgentBuilder`. In `ureq` 2.x, `native-tls` alone is a passive trait feature: without either `ureq`'s `tls` feature or an explicit `.tls_connector(...)`, every `https://` call fails immediately with `Unknown Scheme: cannot make HTTPS request because no TLS backend is configured`.

Before fixing the constructor, we evaluated the two clean cross-platform options for Windows (`+crt-static`, Windows Sandbox) and Linux (native packages + Phase 3 AppImage):
- **Option 1**: `ureq` + `native-tls` (SChannel on Windows, OpenSSL `libssl.so`/`libcrypto.so` via `openssl-sys` on Linux).
- **Option 2**: `ureq` + `rustls` (`ring` crypto provider) + `rustls-platform-verifier` (OS certificate verifier on both Windows and Linux).

## Decision

Adopt **Option 2: `rustls` (`0.23`, `ring`) + `rustls-platform-verifier` (`0.7`)**, configured once in a single centralized HTTP agent factory (`src/http.rs`, `build_http_agent`) used by every HTTP call site across Swarmplay (`mpv_download`, `update_check`, `engine/port`, `diagnose`, and `main`).

Key reasons:
1. **Linux AppImage & distro portability (Phase 3)**: `native-tls` links OpenSSL dynamically on Linux (`libssl.so.3` / `libssl.so.1.1`), which breaks across distros in portable AppImages and pulls `pkg-config` + `libssl-dev` build dependencies. `rustls` with `ring` has zero external C TLS shared-library dependencies, while `rustls-platform-verifier` still reads the distribution's native trust store (`/etc/ssl/certs`, `SSL_CERT_FILE`, `SSL_CERT_DIR`).
2. **Windows & Windows Sandbox compatibility**: `rustls-platform-verifier` delegates server chain verification to Windows CryptoAPI (`CertGetCertificateChain`), respecting system trust/revocation settings and triggering Windows Automatic Root Certificates Update even inside a fresh Windows Sandbox.
3. **Static CRT cleanliness**: Unlike MSVC-linked dynamic C/OpenSSL stacks, `rustls` + `ring` compiles cleanly with `-C target-feature=+crt-static` and introduces zero `VCRUNTIME*` or `MSVCP*` PE imports on Windows (`tests/windows_pe_deps.rs`).
4. **Permissive licenses**: `rustls` (`Apache-2.0 OR ISC OR MIT`), `ring` (`Apache-2.0 AND ISC`), `rustls-platform-verifier` (`MIT OR Apache-2.0`), and `webpki-roots` / `webpki-root-certs` (`CDLA-Permissive-2.0`, permissive data license) all pass `cargo deny check`.
5. **Single point of configuration & testability**: Centralizing agent creation in `src/http.rs` ensures no call site can construct a `ureq::Agent` without TLS, and `tests/https_tls.rs` exercises both trusted self-signed HTTPS servers and rejection of untrusted certificates against the real `build_http_agent` helper.

## Consequences

- Every `ureq::Agent` in Swarmplay must be constructed via `swarmplay::http::build_http_agent`, `swarmplay::http::build_loopback_agent` (local engine calls on `127.0.0.1`), or `build_http_agent_with_roots` in tests.
- `Cargo.toml` no longer enables `native-tls`; Linux packaging in Phase 3 does not depend on OpenSSL development headers or runtime `libssl` SONAME matching.
- `swarmplay --diagnose` verifies live HTTPS connectivity against the pinned `mpv` URL using `HEAD` (with a 64-byte `Range` `GET` fallback) so broken TLS configuration or blocked HTTPS access is caught immediately.

## Update: `ureq` 3

With `ureq` 3 the same decision is wired through `ureq`'s own TLS config: features `rustls-no-provider` and `platform-verifier` (no bundled WebPKI roots, no `gzip`), the `ring` provider passed with `TlsConfigBuilder::unversioned_rustls_crypto_provider`, and `RootCerts::PlatformVerifier`. Every agent sets its root certificates explicitly, because the `ureq` default (`RootCerts::WebPki`) panics when that feature is off. `src/http.rs` also turns off two `ureq` 3 defaults that `ureq` 2 did not have: proxies taken from the environment (`proxy(None)`; a `HTTP_PROXY` must never receive engine calls on `127.0.0.1`) and HTTP status codes returned as errors (`http_status_as_error(false)`; call sites check the status and read error bodies). The download "read" timeout maps to `timeout_per_read`, so a stalled transfer still fails while a slow one that keeps receiving data does not.

## Update: `ring` deprecation in `rustls` 0.23.48

`rustls` 0.23.48 marks `rustls::crypto::ring::default_provider` as deprecated because `ring` has no post-quantum key exchange. Swarmplay keeps `ring`: the reasons above (no C toolchain or CMake/NASM build dependencies, clean static-CRT build) still hold, and Swarmplay's HTTPS traffic is short-lived update checks and pinned, checksum-verified downloads. The three call sites (`src/http.rs` and the TLS test servers in `tests/`) carry a narrow `#[allow(deprecated)]`. Revisit this if a future `rustls` release removes the `ring` provider or if a post-quantum provider without C build dependencies becomes available.
