//! Community mirror index parsing, ETag caching and verified mirror downloads (#221 / #222), and
//! compressed / ZIP-wrapped mirror objects (#223).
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
    HttpDownloadConfig, HttpDownloader, MAX_MIRROR_INDEX_BYTES, MAX_WRAPPER_ENTRIES,
    MIRROR_INDEX_HEADER, MirrorEncoding, MirrorEntry, MirrorIndex, MirrorIndexSource, VfsError,
    encode_object, inspect_pk3, mirror_cache_dir, pk3_file_checksum, sha256_hex,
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
        encoding: MirrorEncoding::Identity,
        transfer_size: None,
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
    // A fifth-column token this build does not know is kept (and refused at download time).
    let unknown = MirrorEncoding::Other("extra".to_owned());
    assert_eq!(index.entries()[0].encoding, unknown);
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
    assert_eq!(
        gz,
        index.to_tsv_gz().unwrap(),
        "gzip output is deterministic"
    );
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
    let good = entry_for(&payload, checksum, "etmain/mirror_map.pk3");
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
    let liar = entry_for(&other, checksum, "etmain/bad2.pk3");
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

// ---- Compressed and wrapped mirror objects (#223) ----

fn entry_for(payload: &[u8], checksum: i32, name: &str) -> MirrorEntry {
    MirrorEntry {
        checksum,
        sha256: sha256_hex(payload),
        size: payload.len() as u64,
        canonical_name: name.to_owned(),
        encoding: MirrorEncoding::Identity,
        transfer_size: None,
    }
}

fn with_encoding(entry: &MirrorEntry, encoding: MirrorEncoding, object: &[u8]) -> MirrorEntry {
    MirrorEntry {
        encoding,
        transfer_size: Some(object.len() as u64),
        ..entry.clone()
    }
}

/// Encodes `payload` exactly like `etgold-mirror-pack` does.
fn encode(payload: &[u8], encoding: &MirrorEncoding, dir: &Path) -> Vec<u8> {
    let source = dir.join("encode-source.pk3");
    let out = dir.join("encode-object");
    fs::write(&source, payload).unwrap();
    let len = encode_object(&source, encoding, "inner.pk3", &out).unwrap();
    let bytes = fs::read(&out).unwrap();
    assert_eq!(bytes.len() as u64, len);
    fs::remove_file(&source).unwrap();
    fs::remove_file(&out).unwrap();
    bytes
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

/// Deterministic, poorly compressible bytes that are not a ZIP archive.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8 | 0x80
        })
        .collect()
}

/// A pak whose stored entries compress well, like many community maps.
fn compressible_pk3() -> Vec<u8> {
    let filler = vec![b'x'; 64 * 1024];
    pk3_bytes(&[
        ("maps/enc.bsp", &filler[..]),
        ("scripts/enc.arena", b"arena"),
    ])
}

fn fetch(
    downloader: &HttpDownloader,
    base: &str,
    entry: &MirrorEntry,
    local: &str,
    home: &Path,
) -> Result<PathBuf, VfsError> {
    let cancel = AtomicBool::new(false);
    downloader.download_mirror_pk3(base, entry, local, entry.checksum, home, &cancel, |_| {})
}

fn assert_nothing_installed(home: &Path, local: &str) {
    for suffix in ["", ".tmp", ".tmp.wrapper"] {
        let path = home.join(format!("{local}{suffix}"));
        assert!(!path.exists(), "{} left behind", path.display());
    }
}

#[test]
fn v1_indexes_load_unchanged_and_identity_records_stay_v1() {
    let a = "a".repeat(64);
    let v1 = format!("{MIRROR_INDEX_HEADER}\n0000002a\t{a}\t10\tetmain/map_a.pk3\n");
    let index = MirrorIndex::parse(v1.as_bytes()).unwrap();
    let entry = &index.entries()[0];
    assert_eq!(entry.encoding, MirrorEncoding::Identity);
    assert_eq!(entry.transfer_size, None);
    assert_eq!(entry.object_name(), format!("{a}.pk3"));
    assert_eq!(
        index.to_tsv(),
        v1,
        "identity records are written exactly as in v1"
    );
}

#[test]
fn index_parses_encoding_and_transfer_size_columns() {
    let sha = |c: char| c.to_string().repeat(64);
    let (a, b, c, d, e, f) = (sha('a'), sha('b'), sha('c'), sha('d'), sha('e'), sha('f'));
    let text = format!(
        "{MIRROR_INDEX_HEADER}\n\
         00000001\t{a}\t100\tetmain/gz.pk3\tgzip\t40\n\
         00000002\t{b}\t100\tetmain/zst.pk3\tZSTD\t35\tfuture-column\n\
         00000003\t{c}\t100\tetmain/wrapped.pk3\tzip\n\
         00000004\t{d}\t100\tetmain/xz.pk3\txz\t30\n\
         00000005\t{e}\t100\tetmain/later.pk3\tbrotli\tjunk\n\
         00000006\t{f}\t100\tetmain/bad_size.pk3\tgzip\tlots\n\
         00000007\t{f}\t100\tetmain/bad_token.pk3\tg zip\t10\n\
         00000008\t{f}\t100\tetmain/plain.pk3\tidentity\t999\n"
    );
    let index = MirrorIndex::parse(text.as_bytes()).unwrap();
    let found: Vec<(&str, &MirrorEncoding, Option<u64>)> = index
        .entries()
        .iter()
        .map(|e| (e.canonical_name.as_str(), &e.encoding, e.transfer_size))
        .collect();
    let brotli = MirrorEncoding::Other("brotli".to_owned());
    assert_eq!(
        found,
        [
            ("etmain/gz.pk3", &MirrorEncoding::Gzip, Some(40)),
            ("etmain/zst.pk3", &MirrorEncoding::Zstd, Some(35)),
            ("etmain/wrapped.pk3", &MirrorEncoding::Zip, None),
            ("etmain/xz.pk3", &MirrorEncoding::Xz, Some(30)),
            ("etmain/later.pk3", &brotli, None),
            ("etmain/plain.pk3", &MirrorEncoding::Identity, None),
        ]
    );
    assert_eq!(index.entries()[0].object_name(), format!("{a}.pk3.gz"));
    assert_eq!(index.entries()[1].object_name(), format!("{b}.pk3.zst"));
    assert_eq!(index.entries()[2].object_name(), format!("{c}.pk3.zip"));
    // Serialized and parsed again, the index is unchanged (and deterministic).
    let tsv = index.to_tsv();
    assert!(tsv.contains(&format!("{a}\t100\tetmain/gz.pk3\tgzip\t40\n")));
    assert_eq!(MirrorIndex::parse(tsv.as_bytes()).unwrap(), index);
}

#[test]
fn every_supported_encoding_round_trips_from_a_local_mirror() {
    let tmp = TestDir::new("encodings");
    let home = tmp.path().join("home");
    let payload = compressible_pk3();
    let checksum = checksum_of(&payload, tmp.path());
    let plain = entry_for(&payload, checksum, "etmain/enc.pk3");
    let mut entries = Vec::new();
    let mut responses = Vec::new();
    for encoding in [
        MirrorEncoding::Identity,
        MirrorEncoding::Gzip,
        MirrorEncoding::Zstd,
        MirrorEncoding::Zip,
    ] {
        let object = encode(&payload, &encoding, tmp.path());
        let entry = if encoding == MirrorEncoding::Identity {
            plain.clone()
        } else {
            assert!(object.len() < payload.len(), "{encoding} compresses");
            with_encoding(&plain, encoding, &object)
        };
        responses.push(http_response("200 OK", &[], &object));
        entries.push(entry);
    }
    let (host, server) = serve_http(responses);
    let base = format!("http://{host}/pk3");
    let downloader = lan_downloader();
    for entry in &entries {
        let local = format!("etmain/enc_{}.pk3", entry.encoding);
        let path = fetch(&downloader, &base, entry, &local, &home)
            .unwrap_or_else(|err| panic!("{}: {err}", entry.encoding));
        assert_eq!(fs::read(&path).unwrap(), payload, "{}", entry.encoding);
        assert!(!home.join(format!("{local}.tmp")).exists());
    }

    let requests = server.join().unwrap();
    for (request, entry) in requests.iter().zip(&entries) {
        let line = format!("GET /pk3/{} ", entry.object_name());
        assert!(request.starts_with(&line), "{request}");
        let accept = if entry.encoding == MirrorEncoding::Identity {
            "accept-encoding: gzip, zstd"
        } else {
            "accept-encoding: identity"
        };
        assert!(request.to_ascii_lowercase().contains(accept), "{request}");
    }

    // Encodings this build cannot decode fail before any request, so the client moves on.
    let xz = with_encoding(&plain, MirrorEncoding::Xz, b"xz");
    let err = fetch(&downloader, &base, &xz, "etmain/xz.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::UnsupportedEncoding(_)), "{err}");
    let later = with_encoding(&plain, MirrorEncoding::Other("br".to_owned()), b"br");
    let err = fetch(&downloader, &base, &later, "etmain/br.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::UnsupportedEncoding(_)), "{err}");
}

#[test]
fn magic_bytes_detect_compression_whatever_the_index_declares() {
    let tmp = TestDir::new("sniff");
    let home = tmp.path().join("home");
    let payload = compressible_pk3();
    let checksum = checksum_of(&payload, tmp.path());
    let plain = entry_for(&payload, checksum, "etmain/sniff.pk3");
    let gz = gzip(&payload);
    let zst = encode(&payload, &MirrorEncoding::Zstd, tmp.path());
    let wrapped = encode(&payload, &MirrorEncoding::Zip, tmp.path());
    let xz_magic = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04];
    // Declared gzip without a transfer size, but the mirror serves the plain pak.
    let declared_gzip = MirrorEntry {
        encoding: MirrorEncoding::Gzip,
        ..plain.clone()
    };
    let cases: Vec<(&str, &MirrorEntry, Vec<u8>, bool)> = vec![
        ("gzip_as_identity", &plain, gz.clone(), true),
        ("zstd_as_identity", &plain, zst, true),
        ("zip_as_identity", &plain, wrapped, true),
        ("plain_as_gzip", &declared_gzip, payload.clone(), true),
        ("xz_as_identity", &plain, xz_magic.to_vec(), false),
        ("gzip_in_gzip", &plain, gzip(&gz), false),
    ];
    let responses = cases
        .iter()
        .map(|(_, _, body, _)| http_response("200 OK", &[], body))
        .collect();
    let (host, server) = serve_http(responses);
    let base = format!("http://{host}");
    let downloader = lan_downloader();
    for (label, entry, _, ok) in &cases {
        let local = format!("etmain/{label}.pk3");
        let result = fetch(&downloader, &base, entry, &local, &home);
        if *ok {
            let path = result.unwrap_or_else(|err| panic!("{label}: {err}"));
            assert_eq!(fs::read(path).unwrap(), payload, "{label}");
        } else {
            let err = result.unwrap_err();
            let expected = matches!(
                err,
                VfsError::UnsupportedEncoding(_) | VfsError::CompressedObject(_)
            );
            assert!(expected, "{label}: {err}");
            assert_nothing_installed(&home, &local);
        }
    }
    server.join().unwrap();
}

#[test]
fn http_content_encoding_is_decoded_exactly_once() {
    let tmp = TestDir::new("content-encoding");
    let home = tmp.path().join("home");
    let payload = compressible_pk3();
    let checksum = checksum_of(&payload, tmp.path());
    let plain = entry_for(&payload, checksum, "etmain/ce.pk3");
    let gz = gzip(&payload);
    let zst = encode(&payload, &MirrorEncoding::Zstd, tmp.path());
    let gz_entry = with_encoding(&plain, MirrorEncoding::Gzip, &gz);
    let gzip_header = [("Content-Encoding", "gzip")];
    let cases: Vec<(&str, &MirrorEntry, Vec<u8>)> = vec![
        // On-the-fly compression of an identity object.
        (
            "identity_gzip",
            &plain,
            http_response("200 OK", &gzip_header, &gz),
        ),
        (
            "identity_zstd",
            &plain,
            http_response("200 OK", &[("Content-Encoding", "zstd")], &zst),
        ),
        // A `.pk3.gz` object compressed again in transit.
        (
            "gz_gzip",
            &gz_entry,
            http_response("200 OK", &gzip_header, &gzip(&gz)),
        ),
        // A `.pk3.gz` object served with `Content-Encoding: gzip` (Apache `AddEncoding`).
        (
            "gz_as_coding",
            &gz_entry,
            http_response("200 OK", &gzip_header, &gz),
        ),
    ];
    let mut responses: Vec<Vec<u8>> = cases.iter().map(|(_, _, r)| r.clone()).collect();
    responses.push(http_response("200 OK", &[("Content-Encoding", "br")], b"x"));
    let (host, server) = serve_http(responses);
    let base = format!("http://{host}");
    let downloader = lan_downloader();
    for (label, entry, _) in &cases {
        let local = format!("etmain/{label}.pk3");
        let path = fetch(&downloader, &base, entry, &local, &home)
            .unwrap_or_else(|err| panic!("{label}: {err}"));
        assert_eq!(fs::read(path).unwrap(), payload, "{label}");
    }
    // Codings this build cannot decode are refused cleanly.
    let err = fetch(&downloader, &base, &plain, "etmain/br.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::UnsupportedEncoding(_)), "{err}");
    assert_nothing_installed(&home, "etmain/br.pk3");
    server.join().unwrap();
}

#[test]
fn decompression_bombs_and_size_violations_are_rejected() {
    let tmp = TestDir::new("bombs");
    let home = tmp.path().join("home");
    let zeros = vec![0u8; 16 * 1024 * 1024];
    let payload = compressible_pk3();
    let checksum = checksum_of(&payload, tmp.path());
    let plain = entry_for(&payload, checksum, "etmain/bomb.pk3");

    // 1. gzip bomb: 16 MiB of zeros from a few KiB exceeds the ratio cap.
    let bomb = MirrorEntry {
        sha256: sha256_hex(&zeros),
        size: zeros.len() as u64,
        ..plain.clone()
    };
    // 2. Decoded output larger than the index size.
    let noisy = noise(8 * 1024);
    let oversized = MirrorEntry {
        sha256: sha256_hex(&noisy),
        size: 1000,
        ..plain.clone()
    };
    // 3. A ZIP wrapper whose pak is larger than the index size.
    let wrapped = encode(&payload, &MirrorEncoding::Zip, tmp.path());
    let short = MirrorEntry {
        size: payload.len() as u64 - 1,
        ..with_encoding(&plain, MirrorEncoding::Zip, &wrapped)
    };
    // 4. A ZIP wrapper holding a deflated bomb.
    let zip_bomb = {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("bomb.pk3", opts).unwrap();
        writer.write_all(&zeros).unwrap();
        writer.finish().unwrap();
        cursor.into_inner()
    };
    let wrapped_bomb = MirrorEntry {
        sha256: sha256_hex(&zeros),
        size: zeros.len() as u64,
        ..with_encoding(&plain, MirrorEncoding::Zip, &zip_bomb)
    };
    let (host, server) = serve_http(vec![
        http_response("200 OK", &[], &gzip(&zeros)),
        http_response("200 OK", &[], &gzip(&noisy)),
        http_response("200 OK", &[], &wrapped),
        http_response("200 OK", &[], &zip_bomb),
    ]);
    let base = format!("http://{host}");
    let downloader = lan_downloader();

    let err = fetch(&downloader, &base, &bomb, "etmain/bomb.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::CompressedObject(_)), "{err}");
    assert!(err.to_string().contains("ratio"), "{err}");
    assert_nothing_installed(&home, "etmain/bomb.pk3");

    let err = fetch(&downloader, &base, &oversized, "etmain/big.pk3", &home).unwrap_err();
    assert!(
        matches!(err, VfsError::DownloadTooLarge { limit: 1000, .. }),
        "{err}"
    );
    assert_nothing_installed(&home, "etmain/big.pk3");

    let err = fetch(&downloader, &base, &short, "etmain/short.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::DownloadTooLarge { .. }), "{err}");
    assert_nothing_installed(&home, "etmain/short.pk3");

    let err = fetch(&downloader, &base, &wrapped_bomb, "etmain/zb.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::CompressedObject(_)), "{err}");
    assert_nothing_installed(&home, "etmain/zb.pk3");
    server.join().unwrap();
}

#[test]
fn zip_wrappers_are_unwrapped_or_rejected() {
    let tmp = TestDir::new("wrappers");
    let home = tmp.path().join("home");
    let payload = compressible_pk3();
    let checksum = checksum_of(&payload, tmp.path());
    let plain = entry_for(&payload, checksum, "etmain/wrap.pk3");
    let wrapper = MirrorEntry {
        encoding: MirrorEncoding::Zip,
        ..plain.clone()
    };
    let symlinked = {
        let mut cursor = std::io::Cursor::new(Vec::new());
        let mut writer = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file("wrap.pk3", opts).unwrap();
        writer.write_all(&payload).unwrap();
        writer
            .add_symlink("readme.txt", "/etc/passwd", opts)
            .unwrap();
        writer.finish().unwrap();
        cursor.into_inner()
    };
    let crowded: Vec<(String, &[u8])> = (0..MAX_WRAPPER_ENTRIES)
        .map(|i| (format!("docs/readme{i}.txt"), &b"hi"[..]))
        .chain([("wrap.pk3".to_owned(), &payload[..])])
        .collect();
    let crowded: Vec<(&str, &[u8])> = crowded.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        (
            "readme_and_pak",
            pk3_bytes(&[("README.txt", b"read me"), ("dir/wrap.pk3", &payload[..])]),
            true,
        ),
        (
            "traversal",
            pk3_bytes(&[("../wrap.pk3", &payload[..])]),
            false,
        ),
        ("symlink", symlinked, false),
        (
            "two_paks",
            pk3_bytes(&[("a.pk3", &payload[..]), ("b.pk3", &payload[..])]),
            false,
        ),
        (
            "nested_archive",
            pk3_bytes(&[("wrap.pk3", &payload[..]), ("more.zip", b"PK")]),
            false,
        ),
        ("too_many_entries", pk3_bytes(&crowded), false),
    ];
    let mut responses: Vec<Vec<u8>> = cases
        .iter()
        .map(|(_, body, _)| http_response("200 OK", &[], body))
        .collect();
    // A genuine pak that happens to contain a `.pk3` is used as-is, never unwrapped.
    let genuine = pk3_bytes(&[("maps/real.bsp", b"bsp"), ("inner.pk3", &payload[..])]);
    responses.push(http_response("200 OK", &[], &genuine));
    let (host, server) = serve_http(responses);
    let base = format!("http://{host}");
    let downloader = lan_downloader();
    for (label, _, ok) in &cases {
        let local = format!("etmain/{label}.pk3");
        let result = fetch(&downloader, &base, &wrapper, &local, &home);
        if *ok {
            let path = result.unwrap_or_else(|err| panic!("{label}: {err}"));
            assert_eq!(fs::read(path).unwrap(), payload, "{label}");
        } else {
            let err = result.unwrap_err();
            assert!(
                matches!(err, VfsError::CompressedObject(_)),
                "{label}: {err}"
            );
            assert_nothing_installed(&home, &local);
        }
    }
    let err = fetch(&downloader, &base, &plain, "etmain/genuine.pk3", &home).unwrap_err();
    assert!(matches!(err, VfsError::Sha256Mismatch { .. }), "{err}");
    assert_nothing_installed(&home, "etmain/genuine.pk3");
    server.join().unwrap();
}
