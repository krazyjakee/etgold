#![no_main]

use std::io::{Cursor, Read};
use std::path::Component;

use etgold_vfs::{
    com_block_checksum, com_block_checksum_key, compute_pak_checksums_from_bytes, crc32_bytes,
    encode_crc32_table, normalize_vfs_dir, normalize_vfs_path, sanitize_download_path,
};
use libfuzzer_sys::fuzz_target;
use zip::ZipArchive;

fn assert_vfs_path_invariants(norm: &str) {
    assert!(!norm.is_empty(), "normalized VFS path must not be empty");
    assert!(
        !norm.starts_with('/') && !norm.ends_with('/'),
        "normalized VFS path must not start or end with '/': {norm:?}"
    );
    assert!(
        !norm.contains('\\') && !norm.contains('\0'),
        "normalized VFS path must not contain backslash or NUL: {norm:?}"
    );
    for seg in norm.split('/') {
        assert!(
            !seg.is_empty() && seg != "." && seg != "..",
            "normalized VFS path contains forbidden segment {seg:?} in {norm:?}"
        );
    }
}

fn assert_download_path_invariants(path: &std::path::Path) {
    assert!(
        !path.is_absolute(),
        "sanitized download path must never be absolute: {path:?}"
    );

    let rendered = path.to_string_lossy();
    assert!(
        !rendered.contains(".."),
        "sanitized download path must never contain '..': {rendered:?}"
    );
    assert!(
        !rendered.contains('\\'),
        "sanitized download path must never contain backslash: {rendered:?}"
    );
    assert!(
        !rendered.contains('\0'),
        "sanitized download path must never contain NUL: {rendered:?}"
    );
    assert!(
        rendered.ends_with(".pk3"),
        "sanitized download path must end with '.pk3': {rendered:?}"
    );

    let components: Vec<Component<'_>> = path.components().collect();
    assert_eq!(
        components.len(),
        2,
        "sanitized download path must have exactly 2 Normal components: {path:?}"
    );
    for comp in components {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .expect("sanitized download path segment must be valid ASCII UTF-8");
                assert!(!s.is_empty(), "sanitized segment must not be empty");
                assert!(
                    !s.starts_with('.'),
                    "sanitized segment must not start with '.': {s:?}"
                );
                assert!(
                    !s.contains(".."),
                    "sanitized segment must not contain '..': {s:?}"
                );
                assert!(
                    s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
                    "sanitized segment contains unexpected character: {s:?}"
                );
            }
            other => {
                panic!("sanitized download path contained non-normal component {other:?}: {path:?}")
            }
        }
    }
}

fn fuzz_paths(data: &[u8]) {
    let text = String::from_utf8_lossy(data);

    if let Ok(norm) = normalize_vfs_path(&text) {
        assert_vfs_path_invariants(&norm);
    }

    if let Ok(dir) = normalize_vfs_dir(&text) {
        assert!(!dir.starts_with('/'));
        assert!(!dir.contains('\\') && !dir.contains('\0'));
        if !dir.is_empty() {
            for seg in dir.split('/') {
                assert!(!seg.is_empty() && seg != "." && seg != "..");
            }
        }
    }

    if let Ok(dl_path) = sanitize_download_path(&text) {
        assert_download_path_invariants(&dl_path);
    }

    // Also test appending ".pk3" so random path-traversal payloads reach deeper download checks.
    if text.len() <= 512 {
        let with_ext = format!("{text}.pk3");
        if let Ok(dl_path) = sanitize_download_path(&with_ext) {
            assert_download_path_invariants(&dl_path);
        }
    }
}

fn fuzz_checksums_and_zip(data: &[u8]) {
    let feed = if data.len() >= 4 {
        u32::from_le_bytes([data[0], data[1], data[2], data[3]])
    } else {
        0
    };

    let _ = com_block_checksum(data);
    let _ = com_block_checksum_key(data, feed);
    let _ = compute_pak_checksums_from_bytes(data, feed);
    let crc = crc32_bytes(data);
    let encoded = encode_crc32_table(&[crc]);
    let _ = compute_pak_checksums_from_bytes(&encoded, feed);

    // Exercise malformed ZIP / .pk3 central directory indexing and bounded entry decompression.
    let Ok(mut archive) = ZipArchive::new(Cursor::new(data)) else {
        return;
    };

    let count = archive.len().min(256);
    let mut crc_bytes = Vec::with_capacity(count * 4);

    for i in 0..count {
        if let Ok(entry) = archive.by_index_data(i) {
            if entry.is_dir() {
                continue;
            }
            crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
            if let Ok(raw_name) = entry.name() {
                if let Ok(norm) = normalize_vfs_path(&raw_name) {
                    assert_vfs_path_invariants(&norm);
                }
            }
        }
    }

    let _ = compute_pak_checksums_from_bytes(&crc_bytes, feed);

    // Bounded decompression of the first few entries (caps memory against zip bombs).
    for i in 0..count.min(4) {
        if let Ok(file) = archive.by_index(i) {
            let mut limited = file.take(64 * 1024);
            let mut scratch = Vec::new();
            let _ = limited.read_to_end(&mut scratch);
        }
    }
}

fuzz_target!(|data: &[u8]| {
    fuzz_paths(data);
    fuzz_checksums_and_zip(data);
});
