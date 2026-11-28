use std::env;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use swarmplay::mpv_download::{
    DownloadError, acquire_install_lock, download_and_install_mpv_with_agent,
    download_and_install_mpv_with_cancel, extract_verified_archive,
};

/// The production agent is HTTPS-only; these tests serve plain HTTP from a local mock.
fn plain_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .new_agent()
}

fn download_and_install_mpv<F>(
    url: &str,
    expected_sha256: &str,
    dest_dir: &std::path::Path,
    on_progress: F,
) -> Result<std::path::PathBuf, DownloadError>
where
    F: FnMut(u64, Option<u64>),
{
    let agent = plain_http_agent();
    download_and_install_mpv_with_agent(&agent, url, expected_sha256, dest_dir, on_progress)
}

fn unique_temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    env::temp_dir().join(format!(
        "swarmplay-mpv-dl-test-{name}-{}-{nanos}",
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

/// Builds a valid uncompressed (COPY codec `0x00`) `.7z` archive containing one file.
fn build_single_file_7z(entry_name: &str, payload: &[u8]) -> (Vec<u8>, String) {
    let payload_crc = crc32_ieee(payload);
    let mut header = Vec::new();

    // Header -> MainStreamsInfo -> PackInfo
    header.push(0x01); // kHeader
    header.push(0x04); // kMainStreamsInfo
    header.push(0x06); // kPackInfo
    push_7z_u64(&mut header, 0); // pack_pos
    push_7z_u64(&mut header, 1); // num_pack_streams
    header.push(0x09); // kSize
    push_7z_u64(&mut header, payload.len() as u64);
    header.push(0x0A); // kCRC
    header.push(0x01); // all defined
    header.extend_from_slice(&payload_crc.to_le_bytes());
    header.push(0x00); // kEnd (PackInfo)

    // UnpackInfo
    header.push(0x07); // kUnpackInfo
    header.push(0x0B); // kFolder
    push_7z_u64(&mut header, 1); // num_folders
    header.push(0x00); // external = 0
    push_7z_u64(&mut header, 1); // num_coders
    header.push(0x01); // codec flags: id size = 1, simple, no properties
    header.push(0x00); // codec id: COPY
    header.push(0x0C); // kCodersUnpackSize
    push_7z_u64(&mut header, payload.len() as u64);
    header.push(0x0A); // kCRC
    header.push(0x01); // all defined
    header.extend_from_slice(&payload_crc.to_le_bytes());
    header.push(0x00); // kEnd (UnpackInfo)

    // SubStreamsInfo (required by sevenz-rust2 when files have streams)
    header.push(0x08); // kSubStreamsInfo
    header.push(0x0D); // kNumUnpackStream
    push_7z_u64(&mut header, 1); // 1 stream in folder
    header.push(0x00); // kEnd (SubStreamsInfo)

    header.push(0x00); // kEnd (MainStreamsInfo)

    // FilesInfo
    header.push(0x05); // kFilesInfo
    push_7z_u64(&mut header, 1); // num_files

    let mut names_section = Vec::new();
    names_section.push(0x00); // external = 0
    for code_unit in entry_name.encode_utf16() {
        names_section.extend_from_slice(&code_unit.to_le_bytes());
    }
    names_section.extend_from_slice(&[0x00, 0x00]);

    header.push(0x11); // kName
    push_7z_u64(&mut header, names_section.len() as u64);
    header.extend_from_slice(&names_section);
    header.push(0x00); // kEnd (FilesInfo)
    header.push(0x00); // kEnd (Header)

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

struct MockServer {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockServer {
    fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn spawn_single_response_server(response: Vec<u8>) -> (String, MockServer) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock HTTP server");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking listener");
    let addr = listener.local_addr().expect("local addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);

    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut req_buf = [0u8; 2048];
                    let mut filled = 0usize;
                    while filled < req_buf.len() {
                        match stream.read(&mut req_buf[filled..]) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                filled += n;
                                if req_buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let _ = stream.write_all(&response);
                    let _ = stream.flush();
                    break;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (
        format!("http://{addr}/mpv.7z"),
        MockServer {
            stop,
            handle: Some(handle),
        },
    )
}

fn http_200_response(body: &[u8]) -> Vec<u8> {
    let mut resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/x-7z-compressed\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    resp.extend_from_slice(body);
    resp
}

#[test]
fn download_and_install_succeeds_and_cleans_temp_files() {
    let root = unique_temp_dir("success");
    let _cleanup = DirCleanup(root.clone());
    let payload = b"MZ-swarmplay-dummy-mpv-binary";

    let (archive_bytes, sha256) = build_single_file_7z("mpv.exe", payload);
    let archive_len = archive_bytes.len() as u64;

    let (url, server) = spawn_single_response_server(http_200_response(&archive_bytes));
    let dest_dir = root.join("install").join("mpv");

    let mut progress_updates = Vec::new();
    let installed = download_and_install_mpv(&url, &sha256, &dest_dir, |downloaded, total| {
        progress_updates.push((downloaded, total));
    })
    .expect("download and extract should succeed");

    server.shutdown();

    assert_eq!(installed, dest_dir.join("mpv.exe"));
    assert!(installed.is_file());
    assert_eq!(fs::read(&installed).expect("read installed"), payload);

    assert!(!progress_updates.is_empty());
    assert_eq!(
        progress_updates.last().copied(),
        Some((archive_len, Some(archive_len)))
    );

    let install_parent = dest_dir.parent().expect("install parent");
    assert!(!install_parent.join("mpv.download.part").exists());
    assert!(!install_parent.join("mpv.staging").exists());
    assert!(!install_parent.join("mpv.old").exists());
}

#[test]
fn download_and_install_supports_single_nested_directory_archive() {
    let root = unique_temp_dir("nested");
    let _cleanup = DirCleanup(root.clone());
    let payload = b"MZ-nested-mpv";

    let (archive_bytes, sha256) = build_single_file_7z("mpv-nested/mpv.exe", payload);
    let (url, server) = spawn_single_response_server(http_200_response(&archive_bytes));
    let dest_dir = root.join("install").join("mpv");

    let installed = download_and_install_mpv(&url, &sha256, &dest_dir, |_, _| {})
        .expect("nested archive should install cleanly");
    server.shutdown();

    assert_eq!(installed, dest_dir.join("mpv.exe"));
    assert_eq!(fs::read(&installed).expect("read installed"), payload);
    let install_parent = dest_dir.parent().expect("install parent");
    assert!(!install_parent.join("mpv.download.part").exists());
    assert!(!install_parent.join("mpv.staging").exists());
}

#[test]
fn checksum_mismatch_deletes_part_file_and_leaves_no_dest_dir() {
    let root = unique_temp_dir("bad-sha");
    let _cleanup = DirCleanup(root.clone());

    let (archive_bytes, _real_sha) = build_single_file_7z("mpv.exe", b"MZ-dummy");
    let (url, server) = spawn_single_response_server(http_200_response(&archive_bytes));
    let dest_dir = root.join("install").join("mpv");
    let wrong_sha = "0".repeat(64);

    let err = download_and_install_mpv(&url, &wrong_sha, &dest_dir, |_, _| {})
        .expect_err("wrong checksum must fail");
    server.shutdown();

    assert!(matches!(err, DownloadError::ChecksumMismatch { .. }));
    assert!(!dest_dir.exists());
    let install_parent = dest_dir.parent().expect("install parent");
    assert!(!install_parent.join("mpv.download.part").exists());
    assert!(!install_parent.join("mpv.staging").exists());
}

#[test]
fn truncated_stream_and_http_500_fail_with_network_error_and_clean_up() {
    let root = unique_temp_dir("network-errors");
    let _cleanup = DirCleanup(root.clone());

    // Case 1: server claims Content-Length: 4096 but closes after 32 bytes.
    let mut truncated_resp =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
    truncated_resp.extend_from_slice(&[0xABu8; 32]);
    let (trunc_url, trunc_server) = spawn_single_response_server(truncated_resp);
    let dest_trunc = root.join("trunc").join("mpv");

    let trunc_err = download_and_install_mpv(&trunc_url, &"a".repeat(64), &dest_trunc, |_, _| {})
        .expect_err("truncated response must fail");
    trunc_server.shutdown();

    assert!(matches!(trunc_err, DownloadError::Network(_)));
    assert!(!dest_trunc.exists());
    assert!(!root.join("trunc").join("mpv.download.part").exists());

    // Case 2: HTTP 500 Internal Server Error.
    let err_500_resp =
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nerror"
            .to_vec();
    let (err_url, err_server) = spawn_single_response_server(err_500_resp);
    let dest_500 = root.join("err500").join("mpv");

    let http_err = download_and_install_mpv(&err_url, &"a".repeat(64), &dest_500, |_, _| {})
        .expect_err("HTTP 500 must fail");
    err_server.shutdown();

    assert!(matches!(http_err, DownloadError::Network(_)));
    assert!(!dest_500.exists());
    assert!(!root.join("err500").join("mpv.download.part").exists());
}

#[test]
fn cancel_during_download_stops_and_cleans_up() {
    let root = unique_temp_dir("cancel");
    let _cleanup = DirCleanup(root.clone());

    // Several chunks, so the download loop runs again after the first progress callback.
    let body = vec![0u8; 512 * 1024];
    let (url, server) = spawn_single_response_server(http_200_response(&body));
    let dest_dir = root.join("install").join("mpv");
    let cancel = AtomicBool::new(false);
    let agent = plain_http_agent();

    let mut calls = 0;
    let err = download_and_install_mpv_with_cancel(
        &agent,
        &url,
        &"a".repeat(64),
        &dest_dir,
        |_, _| {
            calls += 1;
            cancel.store(true, Ordering::Relaxed);
        },
        &cancel,
    )
    .expect_err("cancelled download must fail");
    server.shutdown();

    assert!(matches!(err, DownloadError::Cancelled), "{err}");
    assert_eq!(calls, 1, "the loop must stop right after the cancel");
    assert!(!dest_dir.exists());
    assert!(!root.join("install").join("mpv.download.part").exists());
}

#[test]
fn install_lock_makes_a_second_process_wait_until_released() {
    let root = unique_temp_dir("lock");
    let _cleanup = DirCleanup(root.clone());
    let dest_dir = root.join("install").join("mpv");
    let never = AtomicBool::new(false);

    let holder =
        acquire_install_lock(&dest_dir, &never, || panic!("lock is free")).expect("first lock");
    assert!(root.join("install").join("mpv.install.lock").is_file());

    // A waiter can give up with Cancel while the lock is held.
    let cancel = Arc::new(AtomicBool::new(false));
    let waited = Arc::new(AtomicBool::new(false));
    let waiter = {
        let (dest_dir, cancel, waited) =
            (dest_dir.clone(), Arc::clone(&cancel), Arc::clone(&waited));
        thread::spawn(move || {
            acquire_install_lock(&dest_dir, &cancel, || waited.store(true, Ordering::Relaxed))
                .map(drop)
        })
    };
    thread::sleep(Duration::from_millis(300));
    cancel.store(true, Ordering::Relaxed);
    let result = waiter.join().expect("waiter thread");
    assert!(
        matches!(result, Err(DownloadError::Cancelled)),
        "{result:?}"
    );
    assert!(waited.load(Ordering::Relaxed));

    // A waiter gets the lock once the holder releases it.
    let waited = Arc::new(AtomicBool::new(false));
    let waiter = {
        let (dest_dir, waited) = (dest_dir.clone(), Arc::clone(&waited));
        thread::spawn(move || {
            let never = AtomicBool::new(false);
            acquire_install_lock(&dest_dir, &never, || waited.store(true, Ordering::Relaxed))
                .map(drop)
        })
    };
    thread::sleep(Duration::from_millis(300));
    drop(holder);
    let result = waiter.join().expect("waiter thread");
    assert!(result.is_ok(), "{result:?}");
    assert!(waited.load(Ordering::Relaxed));
}

/// Audit F-04: an entry name with `..` must not write outside the extraction directory.
#[test]
fn archive_entries_cannot_escape_the_extraction_directory() {
    let root = unique_temp_dir("zip-slip");
    let _cleanup = DirCleanup(root.clone());
    let sandbox = root.join("sandbox");
    fs::create_dir_all(&sandbox).expect("mkdir sandbox");

    for name in [
        "../zip_slip_probe.txt",
        "mpv/../../zip_slip_probe.txt",
        "..\\zip_slip_probe.txt",
        "/tmp/zip_slip_probe.txt",
        "C:zip_slip_probe.txt",
    ] {
        let (archive_bytes, sha256) = build_single_file_7z(name, b"ZIP_SLIP_PROOF");
        let archive = root.join("evil.7z");
        fs::write(&archive, &archive_bytes).expect("write archive");

        let err = extract_verified_archive(&archive, &sha256, &sandbox.join("mpv"))
            .expect_err("unsafe entry must be rejected");
        assert!(
            matches!(err, DownloadError::Extraction(ref msg) if msg.contains("unsafe entry")),
            "{name:?}: {err}"
        );
        for outside in [
            sandbox.join("zip_slip_probe.txt"),
            root.join("zip_slip_probe.txt"),
        ] {
            assert!(
                !outside.exists(),
                "{name:?} escaped the extraction directory to {}",
                outside.display()
            );
        }
    }
}
