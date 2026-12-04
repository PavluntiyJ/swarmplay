use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};

use swarmplay::http::{HttpTimeouts, build_http_agent, build_http_agent_with_roots};
use swarmplay::mpv_download::{download_and_install_mpv, download_and_install_mpv_with_agent};

fn unique_temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    env::temp_dir().join(format!(
        "swarmplay-https-test-{name}-{}-{nanos}",
        std::process::id()
    ))
}

struct DirCleanup(PathBuf);

impl Drop for DirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

fn push_7z_u64(out: &mut Vec<u8>, value: u64) {
    assert!(value < 128, "helper expects values < 128 bytes");
    out.push(value as u8);
}

fn build_single_file_7z(entry_name: &str, payload: &[u8]) -> (Vec<u8>, String) {
    let payload_crc = crc32_ieee(payload);
    let mut header = Vec::new();

    header.push(0x01); // kHeader
    header.push(0x04); // kMainStreamsInfo
    header.push(0x06); // kPackInfo
    push_7z_u64(&mut header, 0);
    push_7z_u64(&mut header, 1);
    header.push(0x09); // kSize
    push_7z_u64(&mut header, payload.len() as u64);
    header.push(0x0A); // kCRC
    header.push(0x01);
    header.extend_from_slice(&payload_crc.to_le_bytes());
    header.push(0x00);

    header.push(0x07); // kUnpackInfo
    header.push(0x0B); // kFolder
    push_7z_u64(&mut header, 1);
    header.push(0x00);
    push_7z_u64(&mut header, 1);
    header.push(0x01);
    header.push(0x00);
    header.push(0x0C);
    push_7z_u64(&mut header, payload.len() as u64);
    header.push(0x0A);
    header.push(0x01);
    header.extend_from_slice(&payload_crc.to_le_bytes());
    header.push(0x00);

    header.push(0x08); // kSubStreamsInfo
    header.push(0x0D);
    push_7z_u64(&mut header, 1);
    header.push(0x00);

    header.push(0x00); // kEnd (MainStreamsInfo)

    header.push(0x05); // kFilesInfo
    push_7z_u64(&mut header, 1);

    let mut names_section = Vec::new();
    names_section.push(0x00);
    for code_unit in entry_name.encode_utf16() {
        names_section.extend_from_slice(&code_unit.to_le_bytes());
    }
    names_section.extend_from_slice(&[0x00, 0x00]);

    header.push(0x11); // kName
    push_7z_u64(&mut header, names_section.len() as u64);
    header.extend_from_slice(&names_section);
    header.push(0x00);
    header.push(0x00);

    let header_crc = crc32_ieee(&header);
    let mut start_header = Vec::with_capacity(20);
    start_header.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    start_header.extend_from_slice(&(header.len() as u64).to_le_bytes());
    start_header.extend_from_slice(&header_crc.to_le_bytes());
    let start_header_crc = crc32_ieee(&start_header);

    let mut archive = Vec::with_capacity(32 + payload.len() + header.len());
    archive.extend_from_slice(&[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C]);
    archive.extend_from_slice(&[0x00, 0x04]);
    archive.extend_from_slice(&start_header_crc.to_le_bytes());
    archive.extend_from_slice(&start_header);
    archive.extend_from_slice(payload);
    archive.extend_from_slice(&header);

    let sha256 = hex::encode(Sha256::digest(&archive));
    (archive, sha256)
}

struct MockHttpsServer {
    port: u16,
    cert_der: CertificateDer<'static>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockHttpsServer {
    fn start(payload: Vec<u8>) -> Self {
        let certified =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])
                .expect("generate self-signed test cert");
        let cert_der = CertificateDer::from(certified.cert.der().to_vec());
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            certified.signing_key.serialize_der(),
        ));

        // The `ring` provider is deprecated since `rustls` 0.23.48; kept per ADR 0005.
        #[allow(deprecated)]
        let server_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2/1.3")
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("configure test server cert"),
        );

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind HTTPS mock port");
        listener
            .set_nonblocking(true)
            .expect("set non-blocking listener");
        let port = listener.local_addr().expect("mock addr").port();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                        let Ok(mut conn) =
                            rustls::ServerConnection::new(Arc::clone(&server_config))
                        else {
                            continue;
                        };
                        if conn.complete_io(&mut stream).is_err() {
                            continue;
                        }

                        let mut tls = rustls::Stream::new(&mut conn, &mut stream);
                        let mut req_buf = [0u8; 2048];
                        if tls.read(&mut req_buf).is_err() {
                            continue;
                        }
                        let req = String::from_utf8_lossy(&req_buf);
                        let is_head = req.starts_with("HEAD ");
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            payload.len()
                        );
                        let _ = tls.write_all(header.as_bytes());
                        if !is_head {
                            let _ = tls.write_all(&payload);
                        }
                        let _ = tls.flush();
                        conn.send_close_notify();
                        let _ = conn.complete_io(&mut stream);
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            cert_der,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://127.0.0.1:{}/{path}", self.port)
    }
}

impl Drop for MockHttpsServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn http_agent_completes_https_request_with_trusted_test_cert() {
    let server = MockHttpsServer::start(b"hello over tls".to_vec());
    let agent = build_http_agent_with_roots(
        HttpTimeouts::total(Duration::from_secs(5)),
        [server.cert_der.clone()],
    )
    .expect("build test HTTPS agent");

    let resp = agent
        .get(&server.url("hello"))
        .call()
        .expect("HTTPS request should succeed with trusted cert");
    assert_eq!(resp.status(), 200);
    let body = resp
        .into_body()
        .read_to_string()
        .expect("read response body");
    assert_eq!(body, "hello over tls");
}

#[test]
fn default_http_agent_attempts_tls_and_rejects_untrusted_self_signed_cert() {
    let server = MockHttpsServer::start(b"secret".to_vec());
    let agent = build_http_agent(HttpTimeouts::total(Duration::from_secs(5)));

    let err = agent
        .get(&server.url("hello"))
        .call()
        .expect_err("untrusted self-signed cert must be rejected by default TLS verifier");
    let text = err.to_string();
    assert!(
        !text.contains("Unknown Scheme") && !text.contains("no TLS backend"),
        "expected TLS verification error, not missing-TLS error: {text}"
    );
}

#[test]
fn mpv_download_succeeds_over_https_with_trusted_cert_and_rejects_untrusted() {
    let payload = b"fake-mpv-binary-over-https";
    let (archive, sha256) = build_single_file_7z("mpv.exe", payload);
    let server = MockHttpsServer::start(archive);

    let root = unique_temp_dir("dl");
    let _cleanup = DirCleanup(root.clone());

    let trusted_agent = build_http_agent_with_roots(
        HttpTimeouts::download(Duration::from_secs(5), Duration::from_secs(5)),
        [server.cert_der.clone()],
    )
    .expect("build trusted test agent");

    let ok_dest = root.join("trusted-mpv");
    let installed = download_and_install_mpv_with_agent(
        &trusted_agent,
        &server.url("mpv.7z"),
        &sha256,
        &ok_dest,
        |_, _| {},
    )
    .expect("HTTPS mpv download with trusted cert must succeed");
    assert_eq!(fs::read(&installed).expect("read extracted"), payload);

    let untrusted_dest = root.join("untrusted-mpv");
    let err = download_and_install_mpv(&server.url("mpv.7z"), &sha256, &untrusted_dest, |_, _| {})
        .expect_err("default agent must reject untrusted self-signed HTTPS archive");
    let msg = err.to_string();
    assert!(
        !msg.contains("Unknown Scheme") && !msg.contains("no TLS backend"),
        "expected TLS verification failure rather than missing TLS backend: {msg}"
    );
    assert!(!untrusted_dest.exists());
}
