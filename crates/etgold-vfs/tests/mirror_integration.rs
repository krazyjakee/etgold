//! Community mirror index parsing, ETag caching and verified mirror downloads (#221 / #222).
//!
//! HTTP tests use a throwaway `std::net::TcpListener` on loopback only.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use etgold_vfs::{
    HttpDownloadConfig, HttpDownloader, MAX_MIRROR_INDEX_BYTES, MIRROR_INDEX_HEADER, MirrorEntry,
    MirrorIndex, MirrorIndexSource, VfsError, inspect_pk3, mirror_cache_dir, pk3_file_checksum,
    sha256_hex,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-mirror-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn pk3_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(name, data) in files {
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    cursor.into_inner()
}

fn checksum_of(bytes: &[u8], dir: &Path) -> i32 {
    let probe = dir.join("probe.pk3");
    fs::write(&probe, bytes).unwrap();
    let sum = pk3_file_checksum(&probe).unwrap();
    fs::remove_file(&probe).unwrap();
    sum
}

fn serve_http(responses: Vec<Vec<u8>>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind localhost");
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().expect("accept client");
            let mut req_buf = [0u8; 4096];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            requests.push(String::from_utf8_lossy(&req_buf[..n]).into_owned());
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        }
        requests
    });
    (format!("127.0.0.1:{}", addr.port()), handle)
}

fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

fn lan_downloader() -> HttpDownloader {
    HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: true,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        ..HttpDownloadConfig::default()
    })
}

fn sample_entry(checksum: i32, sha: char, name: &str) -> MirrorEntry {
    MirrorEntry {
        checksum,
        sha256: sha.to_string().repeat(64),
        size: 1234,
        canonical_name: name.to_owned(),
    }
}

#[test]
fn index_parse_requires_header_skips_bad_records_and_ignores_extra_columns() {
    let a = "a".repeat(64);
    let b = "B".repeat(64);
    let text = format!(
        "{MIRROR_INDEX_HEADER}\r\n\
         # comment\n\
         \n\
         0000002a\t{a}\t10\tetmain/map_a.pk3\textra\tcolumns\n\
         FFFFFFFF\t{b}\t20\tlegacy/Mod_B.pk3\n\
         xyz\t{a}\t10\tetmain/bad_checksum.pk3\n\
         0000002b\tshort\t10\tetmain/bad_sha.pk3\n\
         0000002c\t{a}\t0\tetmain/zero.pk3\n\
         0000002d\t{a}\t10\t../etc/passwd.pk3\n\
         0000002e\t{a}\t10\tetmain/pak0.pk3\n\
         0000002f\t{a}\t10\n"
    );
    let index = MirrorIndex::parse(text.as_bytes()).unwrap();
    assert_eq!(index.len(), 2);
    assert_eq!(index.entries()[0].checksum, 42);
    assert_eq!(index.entries()[0].canonical_name, "etmain/map_a.pk3");
    let neg = &index.entries()[1];
    assert_eq!(neg.checksum, -1);
    assert_eq!(neg.sha256, "b".repeat(64));
    assert_eq!(neg.checksum_hex(), "ffffffff");

    assert!(matches!(
        MirrorIndex::parse(b"0000002a\tabc\t1\tetmain/a.pk3\n"),
        Err(VfsError::MirrorIndex(_))
    ));
    assert!(MirrorIndex::parse(b"# etgold-mirror-index v2\n").is_err());
}

#[test]
fn index_round_trips_through_tsv_and_gzip_deterministically() {
    let index = MirrorIndex::from_entries([
        sample_entry(-3, 'c', "etmain/z.pk3"),
        sample_entry(5, 'a', "legacy/b.pk3"),
        sample_entry(5, 'b', "etmain/a.pk3"),
        sample_entry(5, 'b', "etmain/a.pk3"),
    ]);
    assert_eq!(index.len(), 3, "exact duplicates collapse");
    // Sorted by unsigned checksum, then name.
    let names: Vec<&str> = index
        .entries()
        .iter()
        .map(|e| e.canonical_name.as_str())
        .collect();
    assert_eq!(names, ["etmain/a.pk3", "legacy/b.pk3", "etmain/z.pk3"]);

    let tsv = index.to_tsv();
    assert!(tsv.starts_with(&format!("{MIRROR_INDEX_HEADER}\n")));
    assert_eq!(MirrorIndex::parse(tsv.as_bytes()).unwrap(), index);
    let gz = index.to_tsv_gz().unwrap();
    assert_eq!(gz, index.to_tsv_gz().unwrap(), "gzip output is deterministic");
    assert_eq!(MirrorIndex::parse(&gz).unwrap(), index);
}

#[test]
fn gzip_index_decompression_is_bounded() {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(format!("{MIRROR_INDEX_HEADER}\n").as_bytes())
        .unwrap();
    let filler = vec![b'#'; 1024 * 1024];
    for _ in 0..=(MAX_MIRROR_INDEX_BYTES / filler.len() as u64) {
        encoder.write_all(&filler).unwrap();
    }
    let bomb = encoder.finish().unwrap();
    assert!(matches!(
        MirrorIndex::parse(&bomb),
        Err(VfsError::MirrorIndex(_))
    ));
}

#[test]
fn colliding_checksums_are_disambiguated_by_name() {
    let index = MirrorIndex::from_entries([
        sample_entry(0x1234, 'b', "etmain/goldrush_te.pk3"),
        sample_entry(0x1234, 'a', "etmain/supply_pro.pk3"),
        sample_entry(0x1234, 'c', "etmain/supply_pro.pk3"),
        sample_entry(0x9999, 'd', "etmain/only.pk3"),
    ]);
    // Name picks between colliding files; equal names fall back to SHA-256 order.
    let hits = index.lookup(0x1234, "ETMAIN/goldrush_te");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].sha256, "b".repeat(64));
    let hits = index.lookup(0x1234, "etmain/supply_pro.pk3");
    let shas: Vec<&str> = hits.iter().map(|e| e.sha256.as_str()).collect();
    assert_eq!(shas, ["a".repeat(64), "c".repeat(64)]);
    // An unresolvable collision is a miss, a unique checksum survives a rename.
    assert!(index.lookup(0x1234, "etmain/unknown").is_empty());
    assert_eq!(index.lookup(0x9999, "etmain/renamed").len(), 1);
    assert!(index.lookup(0x7777, "etmain/only").is_empty());
    let collisions = index.collisions();
    assert_eq!(collisions.len(), 1);
    assert_eq!(collisions[0].0, 0x1234);
    assert_eq!(collisions[0].1.len(), 3);
}

#[test]
fn mirror_download_verifies_sha256_and_pak_checksum_before_install() {
    let tmp = TestDir::new("dl");
    let home = tmp.path().join("home");
    let cancel = AtomicBool::new(false);
    let payload = pk3_bytes(&[("maps/mirror.bsp", b"mirror-bsp")]);
    let checksum = checksum_of(&payload, tmp.path());
    let good = MirrorEntry {
        checksum,
        sha256: sha256_hex(&payload),
        size: payload.len() as u64,
        canonical_name: "etmain/mirror_map.pk3".to_owned(),
    };
    let tampered = {
        let mut bytes = payload.clone();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        bytes
    };
    let other = pk3_bytes(&[("maps/other.bsp", b"other-bsp!")]);
    let (host, server) = serve_http(vec![
        http_response("200 OK", &[], &payload),
        http_response("200 OK", &[], &tampered),
        http_response("200 OK", &[], &other),
    ]);
    let base = format!("http://{host}/pk3/");
    let downloader = lan_downloader();

    // 1. Matching file is installed under the server's name.
    let path = downloader
        .download_mirror_pk3(
            &base,
            &good,
            "etmain/mirror_map.pk3",
            checksum,
            &home,
            &cancel,
            |_| {},
        )
        .expect("verified mirror download");
    assert_eq!(path, home.join("etmain/mirror_map.pk3"));
    assert_eq!(fs::read(&path).unwrap(), payload);

    // 2. Bytes that do not hash to the indexed SHA-256 are rejected.
    let err = downloader
        .download_mirror_pk3(
            &base,
            &good,
            "etmain/bad1.pk3",
            checksum,
            &home,
            &cancel,
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::Sha256Mismatch { .. }), "{err}");
    assert!(!home.join("etmain/bad1.pk3").exists());
    assert!(!home.join("etmain/bad1.pk3.tmp").exists());

    // 3. A mirror that lies about the pak checksum: SHA-256 matches the index, but the
    //    `Com_BlockChecksum` does not match what the server referenced.
    let liar = MirrorEntry {
        checksum,
        sha256: sha256_hex(&other),
        size: other.len() as u64,
        canonical_name: "etmain/bad2.pk3".to_owned(),
    };
    let err = downloader
        .download_mirror_pk3(
            &base,
            &liar,
            "etmain/bad2.pk3",
            checksum,
            &home,
            &cancel,
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::ChecksumMismatch { .. }), "{err}");
    assert!(!home.join("etmain/bad2.pk3").exists());
    assert!(!home.join("etmain/bad2.pk3.tmp").exists());

    let requests = server.join().unwrap();
    let object = format!("GET /pk3/{}.pk3 ", good.sha256);
    assert!(requests[0].starts_with(&object), "{}", requests[0]);
    assert!(
        requests.iter().all(|r| !r.contains("Referer")),
        "no referer to mirrors"
    );

    // 4. Index entries for another checksum, stock paks and SSRF targets fail before any I/O.
    let err = downloader
        .download_mirror_pk3(
            &base,
            &good,
            "etmain/x.pk3",
            checksum ^ 1,
            &home,
            &cancel,
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::ChecksumMismatch { .. }));
    let err = downloader
        .download_mirror_pk3(
            &base,
            &good,
            "etmain/pak0.pk3",
            checksum,
            &home,
            &cancel,
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::UnsafeDownloadPath { .. }));
    let err = HttpDownloader::default()
        .download_mirror_pk3(
            "http://127.0.0.1:9/pk3",
            &good,
            "etmain/x.pk3",
            checksum,
            &home,
            &cancel,
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, VfsError::InvalidUrl { .. }), "{err}");
}

#[test]
fn index_fetch_uses_etag_cache_and_falls_back_to_plain_tsv() {
    let tmp = TestDir::new("etag");
    let cache = mirror_cache_dir(tmp.path());
    let cancel = AtomicBool::new(false);
    let index = MirrorIndex::from_entries([sample_entry(77, 'e', "etmain/cached.pk3")]);
    let gz = index.to_tsv_gz().unwrap();
    let downloader = lan_downloader();

    let (host, server) = serve_http(vec![
        http_response("200 OK", &[("ETag", "\"v1\"")], &gz),
        http_response("304 Not Modified", &[("ETag", "\"v1\"")], &[]),
    ]);
    let base = format!("http://{host}/mirror");
    let first = downloader
        .fetch_mirror_index(&base, Some(&cache), &cancel)
        .unwrap();
    assert_eq!(first.source, MirrorIndexSource::Downloaded);
    assert_eq!(first.index, index);
    let second = downloader
        .fetch_mirror_index(&base, Some(&cache), &cancel)
        .unwrap();
    assert_eq!(second.source, MirrorIndexSource::NotModified);
    assert_eq!(second.index, index);
    let requests = server.join().unwrap();
    assert!(requests[0].starts_with("GET /mirror/index.tsv.gz "));
    assert!(!requests[0].to_ascii_lowercase().contains("if-none-match"));
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("if-none-match: \"v1\""),
        "{}",
        requests[1]
    );

    // Mirror gone: the cached copy is still used (no per-file 404 storm later).
    let stale = downloader
        .fetch_mirror_index(&base, Some(&cache), &cancel)
        .unwrap();
    assert_eq!(stale.source, MirrorIndexSource::StaleCache);
    assert_eq!(stale.index, index);

    // A mirror without `index.tsv.gz` serves the plain index.
    let tsv = index.to_tsv();
    let (host, server) = serve_http(vec![
        http_response("404 Not Found", &[], b"nope"),
        http_response("200 OK", &[], tsv.as_bytes()),
    ]);
    let fetched = downloader
        .fetch_mirror_index(&format!("http://{host}"), None, &cancel)
        .unwrap();
    assert_eq!(fetched.index, index);
    let requests = server.join().unwrap();
    assert!(requests[1].starts_with("GET /index.tsv "));

    // Private destinations are refused unless allowed.
    assert!(matches!(
        HttpDownloader::default().fetch_mirror_index("http://127.0.0.1:9", None, &cancel),
        Err(VfsError::InvalidUrl { .. })
    ));
}

#[test]
fn inspect_pk3_fingerprints_valid_archives_and_rejects_corrupt_ones() {
    let tmp = TestDir::new("inspect");
    let payload = pk3_bytes(&[("maps/a.bsp", b"aaaa"), ("scripts/a.shader", b"bbbb")]);
    let good = tmp.path().join("good.pk3");
    fs::write(&good, &payload).unwrap();
    let print = inspect_pk3(&good).unwrap();
    assert_eq!(print.size, payload.len() as u64);
    assert_eq!(print.sha256, sha256_hex(&payload));
    assert_eq!(print.checksum, pk3_file_checksum(&good).unwrap());

    // Flip a byte of the first entry's stored data: the CRC check fails.
    let mut corrupt = payload.clone();
    let pos = corrupt.windows(4).position(|w| w == b"aaaa").unwrap();
    corrupt[pos] = b'z';
    let bad = tmp.path().join("bad.pk3");
    fs::write(&bad, &corrupt).unwrap();
    assert!(inspect_pk3(&bad).is_err());

    let html = tmp.path().join("html.pk3");
    fs::write(&html, b"<html>not a zip</html>").unwrap();
    assert!(matches!(inspect_pk3(&html), Err(VfsError::Zip { .. })));
}
