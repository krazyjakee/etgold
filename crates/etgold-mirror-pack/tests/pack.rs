//! Packing, stock exclusion, incremental runs, determinism, collisions and round-trips through
//! `etgold-vfs`'s `MirrorIndex` (#222). Every test works in its own temporary directory.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use etgold_mirror_pack::{DenyList, LinkMode, PackOptions, SkipReason, pack};
use etgold_vfs::{MirrorIndex, pk3_file_checksum, sha256_hex};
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
    write(root, "legacy/Mod_B.PK3", &pk3_bytes(&[("ui/mod_b.menu", b"b")]));
    write(root, "flat.pk3", &pk3_bytes(&[("maps/flat.bsp", b"flat")]));
    // Byte-identical copy under another mod: one object, two index entries.
    write(root, "legacy/map_a.pk3", &map_a);
    write(root, "etmain/pak0.pk3", &pk3_bytes(&[("stock.txt", b"stock")]));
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
    let lookup = report.index.lookup(report.index.entries()[0].checksum, names[0]);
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
    write(&input, "etmain/new_map.pk3", &pk3_bytes(&[("maps/new.bsp", b"new")]));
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
    write(&input, "etmain/col_a.pk3", &pk3_bytes(&[("maps/a.bsp", b"same")]));
    write(&input, "etmain/col_b.pk3", &pk3_bytes(&[("maps/b.bsp", b"same")]));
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
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("legacy/mod_b.pk3")));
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
        let is_link = fs::symlink_metadata(&object).unwrap().file_type().is_symlink();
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
