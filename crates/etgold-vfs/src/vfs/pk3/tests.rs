use std::fs;
use std::io::{Cursor, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;

use crate::checksum::com_block_checksum_key;

use super::super::{Vfs, VfsConfig};
use super::*;

#[test]
fn bounded_read_rejects_forged_declared_size_without_allocating() {
    let err =
        read_bounded(Cursor::new(b"tiny".to_vec()), u64::MAX, 1024, || "x".into()).unwrap_err();
    assert!(matches!(
        err,
        VfsError::EntryTooLarge { size: u64::MAX, .. }
    ));
}

#[test]
fn bounded_read_stops_a_deflate_bomb_at_the_limit() {
    // 4 MiB of zeros compresses to a few KiB; the entry claims only 16 bytes.
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&vec![0u8; 4 * 1024 * 1024]).unwrap();
    let bomb = encoder.finish().unwrap();
    assert!(bomb.len() < 64 * 1024);
    let limit = 64 * 1024;
    let err = read_bounded(DeflateDecoder::new(Cursor::new(bomb)), 16, limit, || {
        "bomb".into()
    })
    .unwrap_err();
    assert!(matches!(
        err,
        VfsError::EntryTooLarge { size, limit: l, .. } if size == limit + 1 && l == limit
    ));
}

#[test]
fn bounded_read_accepts_entries_within_the_limit() {
    let data = b"textures/common/caulk".to_vec();
    let len = data.len() as u64;
    let out = read_bounded(Cursor::new(data.clone()), len, len, || "ok".into()).unwrap();
    assert_eq!(out, data);
}

#[test]
fn zero_byte_files_do_not_count_toward_the_pak_checksum() {
    assert!(counts_toward_checksum(false, 1));
    assert!(!counts_toward_checksum(false, 0));
    assert!(!counts_toward_checksum(true, 0));
}

/// Builds a minimal valid stored ZIP archive preserving duplicate entry names in the central
/// directory (which `zip::ZipWriter` deduplicates).
fn build_raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(name, data) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let crc = crate::checksum::crc32_bytes(data);
        let size = data.len() as u32;

        // Local file header (30 bytes + name + data)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header (46 bytes + name)
        central.extend_from_slice(&ZIP_CDFH_SIGNATURE);
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        central.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central);

    // End of central directory record (22 bytes)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk num
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

#[test]
fn duplicate_central_dir_entries_contribute_to_pak_checksum() {
    let entries: &[(&str, &[u8])] = &[
        ("ui/", b""),
        ("scripts/a.shader", b"shader-a"),
        ("ui/version_generated.h", b"#define VER 2862\n"),
        ("empty.txt", b""),
        ("scripts/b.shader", b"shader-b"),
        ("ui/version_generated.h", b"#define VER 2862\n"),
    ];
    let zip_bytes = build_raw_stored_zip(entries);

    let dir = std::env::temp_dir().join(format!(
        "etgold-vfs-dup-cd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let legacy_dir = dir.join("legacy");
    fs::create_dir_all(&legacy_dir).unwrap();
    let pk3_path = legacy_dir.join("legacy_dup.pk3");
    fs::write(&pk3_path, &zip_bytes).unwrap();

    // Expected checksum includes BOTH copies of `ui/version_generated.h`, in archive order,
    // excluding the directory and 0-byte file — matching id Tech 3 `FS_LoadZipFile`.
    let expected_crcs: Vec<u32> = entries
        .iter()
        .filter(|(name, data)| !name.ends_with('/') && !data.is_empty())
        .map(|(_, data)| crate::checksum::crc32_bytes(data))
        .collect();
    assert_eq!(expected_crcs.len(), 4);
    let expected_crc_bytes = crate::checksum::encode_crc32_table(&expected_crcs);
    let expected_checksum = com_block_checksum(&expected_crc_bytes) as i32;
    let feed = 0x1234_5678u32;
    let expected_pure = com_block_checksum_key(&expected_crc_bytes, feed) as i32;

    // Sanity-check that `ZipArchive` alone would have produced a different checksum.
    let dedup_crcs = [expected_crcs[0], expected_crcs[1], expected_crcs[2]];
    let dedup_checksum =
        com_block_checksum(&crate::checksum::encode_crc32_table(&dedup_crcs)) as i32;
    assert_ne!(expected_checksum, dedup_checksum);

    // 1. Standalone file checksum (used by HTTP/UDP/mirror download verification).
    assert_eq!(pk3_file_checksum(&pk3_path).unwrap(), expected_checksum);

    // 2. Mounted VFS checksum, pure checksum, and file reads.
    let mut vfs = Vfs::mount(VfsConfig::new(&dir, &dir, "legacy")).unwrap();
    let pak = vfs
        .paks()
        .into_iter()
        .find(|p| p.name == "legacy_dup")
        .expect("mounted legacy_dup.pk3");
    assert_eq!(pak.checksum, expected_checksum);

    vfs.set_pure_server(
        feed,
        &[expected_checksum],
        &["legacy/legacy_dup".to_owned()],
    );
    let pak_pure = vfs
        .paks()
        .into_iter()
        .find(|p| p.name == "legacy_dup")
        .expect("pure legacy_dup.pk3");
    assert_eq!(pak_pure.pure_checksum, expected_pure);
    assert_eq!(
        vfs.read_string("ui/version_generated.h").unwrap(),
        "#define VER 2862\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zip64_uncompressed_size_parses_extended_info_field() {
    let mut extra = Vec::new();
    // Unrelated extra field (0x5455, 4 bytes)
    extra.extend_from_slice(&0x5455u16.to_le_bytes());
    extra.extend_from_slice(&4u16.to_le_bytes());
    extra.extend_from_slice(&[1, 2, 3, 4]);
    // ZIP64 extended information extra field (0x0001, 8 bytes)
    extra.extend_from_slice(&0x0001u16.to_le_bytes());
    extra.extend_from_slice(&8u16.to_le_bytes());
    extra.extend_from_slice(&5_000_000_000u64.to_le_bytes());

    assert_eq!(zip64_uncompressed_size(&extra), Some(5_000_000_000));
    assert_eq!(zip64_uncompressed_size(&[]), None);
}

#[test]
fn collect_central_dir_crc_bytes_rejects_excessive_entries() {
    let mut cd = Vec::with_capacity((MAX_PK3_ENTRIES + 1) * 46);
    for _ in 0..=MAX_PK3_ENTRIES {
        cd.extend_from_slice(&ZIP_CDFH_SIGNATURE);
        cd.extend_from_slice(&[0u8; 42]);
    }
    let mut cursor = std::io::Cursor::new(cd);
    let err = collect_central_dir_crc_bytes(&mut cursor, 0).expect_err("entry cap must trigger");
    assert!(matches!(err, VfsError::CorruptArchive { .. }));
}
