//! Packing, stock exclusion, incremental runs, determinism, collisions and round-trips through
//! `etgold-vfs`'s `MirrorIndex` (#222), plus compressed objects and wrapped inputs installed
//! through a loopback HTTP mirror (#223). Every test works in its own temporary directory.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use etgold_mirror_pack::{CompressMode, DenyList, LinkMode, PackOptions, SkipReason, pack};
use etgold_vfs::{
    HttpDownloadConfig, HttpDownloader, MirrorEncoding, MirrorIndex, encode_object,
    parse_object_name, pk3_file_checksum, sha256_hex,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-mirror-pack-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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

fn write(root: &Path, rel: &str, data: &[u8]) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, data).unwrap();
    path
}

/// A small community input tree: two mods, a flat file, a duplicate, a stock pak and junk.
fn sample_inputs(root: &Path) -> Vec<u8> {
    let map_a = pk3_bytes(&[("maps/map_a.bsp", b"map-a")]);
    write(root, "etmain/map_a.pk3", &map_a);
    write(
        root,
        "legacy/Mod_B.PK3",
        &pk3_bytes(&[("ui/mod_b.menu", b"b")]),
    );
    write(root, "flat.pk3", &pk3_bytes(&[("maps/flat.bsp", b"flat")]));
    // Byte-identical copy under another mod: one object, two index entries.
    write(root, "legacy/map_a.pk3", &map_a);
    write(
        root,
        "etmain/pak0.pk3",
        &pk3_bytes(&[("stock.txt", b"stock")]),
    );
    write(root, "etmain/broken.pk3", b"<html>404</html>");
    write(root, "etmain/readme.txt", b"not a pak");
    map_a
}

#[test]
fn packs_flat_content_addressed_mirror_and_round_trips_the_index() {
    let tmp = TestDir::new("pack");
    let input = tmp.path().join("in");
    let output = tmp.path().join("out");
    let map_a = sample_inputs(&input);

    let report = pack(&PackOptions::new(vec![input.clone()], output.clone())).unwrap();
    let names: Vec<&str> = report
        .index
        .entries()
        .iter()
        .map(|e| e.canonical_name.as_str())
        .collect();
    let mut sorted_names = names.clone();
    sorted_names.sort_unstable();
    assert_eq!(
        sorted_names,
        [
            "etmain/flat.pk3",
            "etmain/map_a.pk3",
            "legacy/Mod_B.pk3",
            "legacy/map_a.pk3"
        ]
    );
    assert_eq!(report.added.len(), 3, "duplicate bytes stored once");
    assert!(report.index_changed);
    assert!(report.collisions.is_empty());

    // Stock and corrupt archives are skipped, never written.
    let skipped: Vec<(&str, &SkipReason)> = report
        .skipped
        .iter()
        .map(|(p, r)| (p.file_name().unwrap().to_str().unwrap(), r))
        .collect();
    assert!(skipped.contains(&("pak0.pk3", &SkipReason::Stock)));
    assert!(
        skipped
            .iter()
            .any(|(name, r)| *name == "broken.pk3" && matches!(r, SkipReason::Corrupt(_)))
    );

    // Every object is named by its SHA-256 and the index matches the archive checksums.
    for entry in report.index.entries() {
        let object = output.join(entry.object_name());
        let bytes = fs::read(&object).unwrap();
        assert_eq!(sha256_hex(&bytes), entry.sha256);
        assert_eq!(bytes.len() as u64, entry.size);
        assert_eq!(pk3_file_checksum(&object).unwrap(), entry.checksum);
    }
    let a_sha = sha256_hex(&map_a);
    assert!(output.join(format!("{a_sha}.pk3")).is_file());
    let stock_sha = sha256_hex(&pk3_bytes(&[("stock.txt", b"stock")]));
    assert!(!output.join(format!("{stock_sha}.pk3")).exists());

    // Both index files parse with the client's parser into the same index.
    let tsv = fs::read(output.join("index.tsv")).unwrap();
    let gz = fs::read(output.join("index.tsv.gz")).unwrap();
    assert_eq!(MirrorIndex::parse(&tsv).unwrap(), report.index);
    assert_eq!(MirrorIndex::parse(&gz).unwrap(), report.index);
    let lookup = report
        .index
        .lookup(report.index.entries()[0].checksum, names[0]);
    assert_eq!(lookup.len(), 1);
}

#[test]
fn output_is_deterministic_and_incremental() {
    let tmp = TestDir::new("incremental");
    let input = tmp.path().join("in");
    sample_inputs(&input);
    let out_a = tmp.path().join("a");
    let out_b = tmp.path().join("b");
    pack(&PackOptions::new(vec![input.clone()], out_a.clone())).unwrap();
    pack(&PackOptions::new(vec![input.clone()], out_b.clone())).unwrap();
    for file in ["index.tsv", "index.tsv.gz"] {
        assert_eq!(
            fs::read(out_a.join(file)).unwrap(),
            fs::read(out_b.join(file)).unwrap(),
            "{file}"
        );
    }

    // Re-running changes nothing.
    let again = pack(&PackOptions::new(vec![input.clone()], out_a.clone())).unwrap();
    assert!(again.added.is_empty());
    assert_eq!(again.reused, 3);
    assert!(!again.index_changed);

    // A new map adds exactly one object; removing one and pruning deletes its object.
    write(
        &input,
        "etmain/new_map.pk3",
        &pk3_bytes(&[("maps/new.bsp", b"new")]),
    );
    let grown = pack(&PackOptions::new(vec![input.clone()], out_a.clone())).unwrap();
    assert_eq!(grown.added.len(), 1);
    assert_eq!(grown.reused, 3);
    assert!(grown.index_changed);

    let flat_sha = sha256_hex(&fs::read(input.join("flat.pk3")).unwrap());
    fs::remove_file(input.join("flat.pk3")).unwrap();
    let mut prune = PackOptions::new(vec![input.clone()], out_a.clone());
    let kept = pack(&prune).unwrap();
    assert!(kept.pruned.is_empty());
    assert!(out_a.join(format!("{flat_sha}.pk3")).exists());
    prune.prune = true;
    let pruned = pack(&prune).unwrap();
    assert_eq!(pruned.pruned, vec![flat_sha.clone()]);
    assert!(!out_a.join(format!("{flat_sha}.pk3")).exists());
}

#[test]
fn checksum_collisions_keep_every_file_and_name() {
    let tmp = TestDir::new("collision");
    let input = tmp.path().join("in");
    // `Com_BlockChecksum` only covers the entry CRCs, so equal contents under different entry
    // names give different files (SHA-256) with the same 32-bit pak checksum.
    write(
        &input,
        "etmain/col_a.pk3",
        &pk3_bytes(&[("maps/a.bsp", b"same")]),
    );
    write(
        &input,
        "etmain/col_b.pk3",
        &pk3_bytes(&[("maps/b.bsp", b"same")]),
    );
    let output = tmp.path().join("out");
    let report = pack(&PackOptions::new(vec![input], output.clone())).unwrap();
    assert_eq!(report.index.len(), 2);
    assert_eq!(report.added.len(), 2);
    assert_eq!(report.collisions.len(), 1);
    let (checksum, entries) = &report.collisions[0];
    assert_eq!(entries.len(), 2);
    for entry in entries {
        assert!(output.join(entry.object_name()).is_file());
        let hit = report.index.lookup(*checksum, &entry.canonical_name);
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].sha256, entry.sha256);
    }
    assert!(report.index.lookup(*checksum, "etmain/other").is_empty());
}

#[test]
fn deny_list_and_flat_mod_are_honoured() {
    let tmp = TestDir::new("deny");
    let input = tmp.path().join("in");
    sample_inputs(&input);
    let flat_sha = sha256_hex(&fs::read(input.join("flat.pk3")).unwrap());
    let deny = DenyList::parse(&format!(
        "# private paks\nlegacy/mod_b\n{}  # by hash\n",
        flat_sha.to_ascii_uppercase()
    ));
    let mut options = PackOptions::new(vec![input.clone()], tmp.path().join("out"));
    options.deny = deny;
    options.flat_mod = "legacy".to_owned();
    let report = pack(&options).unwrap();
    let names: Vec<&str> = report
        .index
        .entries()
        .iter()
        .map(|e| e.canonical_name.as_str())
        .collect();
    assert!(
        !names
            .iter()
            .any(|n| n.eq_ignore_ascii_case("legacy/mod_b.pk3"))
    );
    assert!(!names.iter().any(|n| n.ends_with("flat.pk3")));
    assert_eq!(
        report
            .skipped
            .iter()
            .filter(|(_, r)| *r == SkipReason::Denied)
            .count(),
        2
    );

    // Flat files get the configured mod folder.
    let mut options = PackOptions::new(vec![input], tmp.path().join("out2"));
    options.flat_mod = "legacy".to_owned();
    let report = pack(&options).unwrap();
    assert!(
        report
            .index
            .entries()
            .iter()
            .any(|e| e.canonical_name == "legacy/flat.pk3")
    );
}

#[test]
fn link_modes_place_objects() {
    let tmp = TestDir::new("modes");
    let input = tmp.path().join("in");
    let payload = pk3_bytes(&[("maps/link.bsp", b"link")]);
    write(&input, "etmain/link.pk3", &payload);
    let modes: &[LinkMode] = if cfg!(unix) {
        &[LinkMode::Copy, LinkMode::Hardlink, LinkMode::Symlink]
    } else {
        &[LinkMode::Copy, LinkMode::Hardlink]
    };
    for (i, &mode) in modes.iter().enumerate() {
        let output = tmp.path().join(format!("out{i}"));
        let mut options = PackOptions::new(vec![input.clone()], output.clone());
        options.mode = mode;
        let report = pack(&options).unwrap();
        let object = output.join(report.index.entries()[0].object_name());
        assert_eq!(fs::read(&object).unwrap(), payload, "{mode:?}");
        let is_link = fs::symlink_metadata(&object)
            .unwrap()
            .file_type()
            .is_symlink();
        assert_eq!(is_link, mode == LinkMode::Symlink, "{mode:?}");
    }
    assert_eq!("HardLink".parse::<LinkMode>(), Ok(LinkMode::Hardlink));
    assert!("move".parse::<LinkMode>().is_err());
}

#[test]
fn output_inside_input_is_not_repacked() {
    let tmp = TestDir::new("nested");
    let input = tmp.path().join("in");
    sample_inputs(&input);
    let output = input.join("mirror");
    let first = pack(&PackOptions::new(vec![input.clone()], output.clone())).unwrap();
    let second = pack(&PackOptions::new(vec![input], output)).unwrap();
    assert_eq!(first.index, second.index);
    assert!(!second.index_changed);
}

// ---- Compressed objects and wrapped inputs (#223) ----

/// Deterministic, incompressible bytes.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

/// Two paks: one that compresses well (stored entries) and one that does not.
fn mixed_inputs(root: &Path) -> (Vec<u8>, Vec<u8>) {
    let filler = vec![b'x'; 64 * 1024];
    let squeezable = pk3_bytes(&[("maps/squeeze.bsp", &filler[..])]);
    let random = noise(64 * 1024);
    let dense = pk3_bytes(&[("maps/dense.bsp", &random[..])]);
    write(root, "etmain/squeeze.pk3", &squeezable);
    write(root, "etmain/dense.pk3", &dense);
    (squeezable, dense)
}

/// Serves the files below `root` over loopback HTTP for `count` requests (404 otherwise).
fn serve_dir(root: PathBuf, count: usize) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut paths = Vec::new();
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let name = path.trim_start_matches('/').to_owned();
            let safe = !name.is_empty() && !name.contains(['/', '\\']);
            let body = if safe {
                fs::read(root.join(&name)).ok()
            } else {
                None
            };
            let response = match body {
                Some(body) => {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    [head.into_bytes(), body].concat()
                }
                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            };
            let _ = stream.write_all(&response);
            paths.push(name);
        }
        paths
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

/// Fetches the packed mirror's index over HTTP and installs every pak like the client does.
fn install_from_mirror(output: &Path, home: &Path) {
    let packed = MirrorIndex::parse(&fs::read(output.join("index.tsv")).unwrap()).unwrap();
    let (base, server) = serve_dir(output.to_path_buf(), 1 + packed.len());
    let downloader = HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: true,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        ..HttpDownloadConfig::default()
    });
    let cancel = AtomicBool::new(false);
    let fetched = downloader.fetch_mirror_index(&base, None, &cancel).unwrap();
    assert_eq!(fetched.index, packed);
    for entry in fetched.index.entries() {
        let local = &entry.canonical_name;
        downloader
            .download_mirror_pk3(&base, entry, local, entry.checksum, home, &cancel, |_| {})
            .unwrap_or_else(|err| panic!("{local} ({}): {err}", entry.encoding));
    }
    let paths = server.join().unwrap();
    assert_eq!(paths[0], "index.tsv.gz");
}

#[test]
fn compressed_mirrors_round_trip_through_a_local_http_server() {
    let tmp = TestDir::new("compress-http");
    let input = tmp.path().join("in");
    let (squeezable, dense) = mixed_inputs(&input);
    for (label, mode) in [
        ("none", CompressMode::None),
        ("gzip", CompressMode::Gzip),
        ("zstd", CompressMode::Zstd),
        ("auto", CompressMode::Auto),
    ] {
        let output = tmp.path().join(format!("out-{label}"));
        let home = tmp.path().join(format!("home-{label}"));
        let mut options = PackOptions::new(vec![input.clone()], output.clone());
        options.compress = mode;
        let report = pack(&options).unwrap();
        for entry in report.index.entries() {
            let object = output.join(entry.object_name());
            let len = fs::metadata(&object).unwrap().len();
            match &entry.encoding {
                MirrorEncoding::Identity => assert_eq!(entry.transfer_size, None, "{label}"),
                _ => assert_eq!(entry.transfer_size, Some(len), "{label}"),
            }
        }
        let encoding_of = |name: &str| {
            let entry = report
                .index
                .entries()
                .iter()
                .find(|e| e.canonical_name == name);
            entry.unwrap().encoding.clone()
        };
        let (want_squeeze, want_dense) = match mode {
            CompressMode::None => (MirrorEncoding::Identity, MirrorEncoding::Identity),
            CompressMode::Gzip => (MirrorEncoding::Gzip, MirrorEncoding::Gzip),
            CompressMode::Zstd => (MirrorEncoding::Zstd, MirrorEncoding::Zstd),
            CompressMode::Auto => (encoding_of("etmain/squeeze.pk3"), MirrorEncoding::Identity),
        };
        assert_eq!(encoding_of("etmain/squeeze.pk3"), want_squeeze, "{label}");
        assert_eq!(encoding_of("etmain/dense.pk3"), want_dense, "{label}");
        if mode == CompressMode::Auto {
            assert_ne!(
                want_squeeze,
                MirrorEncoding::Identity,
                "auto compresses stored paks"
            );
        }

        install_from_mirror(&output, &home);
        let installed_squeeze = fs::read(home.join("etmain/squeeze.pk3")).unwrap();
        assert_eq!(installed_squeeze, squeezable, "{label}");
        assert_eq!(
            fs::read(home.join("etmain/dense.pk3")).unwrap(),
            dense,
            "{label}"
        );
    }
}

#[test]
fn compression_is_deterministic_incremental_and_prunable() {
    let tmp = TestDir::new("compress-incremental");
    let input = tmp.path().join("in");
    mixed_inputs(&input);
    let out_a = tmp.path().join("a");
    let out_b = tmp.path().join("b");
    for out in [&out_a, &out_b] {
        let mut options = PackOptions::new(vec![input.clone()], out.clone());
        options.compress = CompressMode::Auto;
        pack(&options).unwrap();
    }
    let listing = |dir: &Path| {
        let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(dir)
            .unwrap()
            .map(|item| {
                let item = item.unwrap();
                let name = item.file_name().to_string_lossy().into_owned();
                (name, fs::read(item.path()).unwrap())
            })
            .collect();
        files.sort();
        files
    };
    assert_eq!(listing(&out_a), listing(&out_b), "byte-identical mirrors");

    // Re-running reuses the compressed objects without recompressing them.
    let mut options = PackOptions::new(vec![input.clone()], out_a.clone());
    options.compress = CompressMode::Auto;
    let again = pack(&options).unwrap();
    assert!(again.added.is_empty());
    assert_eq!(again.reused, 2);
    assert!(!again.index_changed);

    // Switching to plain objects writes them; pruning removes the stale compressed variant.
    options.compress = CompressMode::None;
    let plain = pack(&options).unwrap();
    assert_eq!(
        plain.added.len(),
        1,
        "only the compressed pak needs a plain object"
    );
    assert!(plain.index_changed);
    assert!(plain.pruned.is_empty());
    options.prune = true;
    let pruned = pack(&options).unwrap();
    assert_eq!(pruned.pruned.len(), 1);
    for entry in pruned.index.entries() {
        assert_eq!(entry.encoding, MirrorEncoding::Identity);
        assert!(out_a.join(entry.object_name()).is_file());
    }
    let compressed_objects = listing(&out_a)
        .into_iter()
        .filter_map(|(name, _)| parse_object_name(&name))
        .filter(|(_, encoding)| *encoding != MirrorEncoding::Identity)
        .count();
    assert_eq!(compressed_objects, 0);

    assert_eq!("AUTO".parse::<CompressMode>(), Ok(CompressMode::Auto));
    let xz = "xz".parse::<CompressMode>().unwrap_err();
    assert!(xz.contains("not supported"), "{xz}");
}

#[test]
fn wrapped_inputs_are_imported_only_when_asked() {
    let tmp = TestDir::new("import-wrapped");
    let input = tmp.path().join("in");
    let scratch = tmp.path().join("scratch");
    fs::create_dir_all(&scratch).unwrap();
    let zipped = pk3_bytes(&[("maps/zipped.bsp", b"zipped")]);
    let gzipped = pk3_bytes(&[("maps/gzipped.bsp", b"gzipped")]);
    let zstded = pk3_bytes(&[("maps/zstded.bsp", b"zstded")]);
    let encode = |pak: &[u8], encoding: MirrorEncoding, inner: &str| {
        let source = scratch.join("source.pk3");
        let out = scratch.join("object");
        fs::write(&source, pak).unwrap();
        encode_object(&source, &encoding, inner, &out).unwrap();
        fs::read(&out).unwrap()
    };
    let wrapper = pk3_bytes(&[
        ("readme.txt", b"install into etmain"),
        ("goldrush_GT.PK3", &zipped[..]),
    ]);
    write(&input, "etmain/download_page.zip", &wrapper);
    let gz = encode(&gzipped[..], MirrorEncoding::Gzip, "x.pk3");
    write(&input, "etmain/gzipped.pk3.gz", &gz);
    write(&input, "etmain/caféabc.gz", &gz);
    let zst = encode(&zstded[..], MirrorEncoding::Zstd, "x.pk3");
    write(&input, "legacy/zstded.zst", &zst);
    let two = pk3_bytes(&[("a.pk3", &zipped[..]), ("b.pk3", &gzipped[..])]);
    write(&input, "etmain/two_paks.zip", &two);
    write(
        &input,
        "etmain/old.xz",
        &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0, 0],
    );
    let stock = encode(&zipped[..], MirrorEncoding::Gzip, "x.pk3");
    write(&input, "etmain/pak0.pk3.gz", &stock);

    // Without --import-wrapped, archives are not inputs at all.
    let output = tmp.path().join("out-plain");
    let report = pack(&PackOptions::new(vec![input.clone()], output.clone())).unwrap();
    assert!(report.index.is_empty());
    assert!(report.skipped.is_empty());

    let output = tmp.path().join("out");
    let mut options = PackOptions::new(vec![input.clone()], output.clone());
    options.import_wrapped = true;
    let report = pack(&options).unwrap();
    let mut found: Vec<(&str, String)> = report
        .index
        .entries()
        .iter()
        .map(|e| (e.canonical_name.as_str(), e.sha256.clone()))
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            ("etmain/goldrush_GT.pk3", sha256_hex(&zipped)),
            ("etmain/gzipped.pk3", sha256_hex(&gzipped)),
            ("legacy/zstded.pk3", sha256_hex(&zstded)),
        ]
    );
    for entry in report.index.entries() {
        let object = output.join(entry.object_name());
        assert_eq!(sha256_hex(&fs::read(object).unwrap()), entry.sha256);
    }
    let reasons: Vec<(String, &SkipReason)> = report
        .skipped
        .iter()
        .map(|(p, r)| (p.file_name().unwrap().to_string_lossy().into_owned(), r))
        .collect();
    assert_eq!(reasons.len(), 4, "{reasons:?}");
    for (name, reason) in &reasons {
        match name.as_str() {
            "pak0.pk3.gz" => assert_eq!(*reason, &SkipReason::Stock),
            "caféabc.gz" => assert_eq!(
                *reason,
                &SkipReason::InvalidName("etmain/caféabc.pk3".to_owned())
            ),
            "two_paks.zip" | "old.xz" => {
                assert!(matches!(reason, SkipReason::Unwrap(_)), "{name}: {reason}");
            }
            other => panic!("unexpected skip {other}: {reason}"),
        }
    }
    assert!(
        !output.join(".mirror-pack-import").exists(),
        "staging is cleaned up"
    );
}
