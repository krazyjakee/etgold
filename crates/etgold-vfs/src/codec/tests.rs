use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::VfsError;

use super::RATIO_GRACE_BYTES;
use super::mirror_codec::{
    MirrorEncoding, ZSTD_ENCODE_CHUNK_BYTES, encode_object, parse_object_name,
    probe_pk3_compressibility,
};
use super::unwrap::{
    HttpCoding, Sniffed, XZ_MAGIC, ZstdReader, check_ratio, http_content_coding, is_game_content,
    is_unsafe_entry_name, sniff,
};

#[test]
fn magic_bytes_are_sniffed() {
    assert_eq!(sniff(&[0x1f, 0x8b, 8, 0, 0, 0]), Sniffed::Gzip);
    assert_eq!(sniff(&[0x28, 0xb5, 0x2f, 0xfd, 0, 0]), Sniffed::Zstd);
    assert_eq!(sniff(&XZ_MAGIC), Sniffed::Xz);
    assert_eq!(sniff(b"PK\x03\x04\x14\x00"), Sniffed::Zip);
    assert_eq!(sniff(b"PK\x05\x06\x00\x00"), Sniffed::Zip);
    assert_eq!(sniff(b"<html>"), Sniffed::Unknown);
    assert_eq!(sniff(&[0x1f]), Sniffed::Unknown);
}

#[test]
fn encoding_tokens_round_trip_and_unknown_tokens_are_kept() {
    for encoding in [
        MirrorEncoding::Identity,
        MirrorEncoding::Gzip,
        MirrorEncoding::Zstd,
        MirrorEncoding::Xz,
        MirrorEncoding::Zip,
    ] {
        let token = encoding.token().to_owned();
        assert_eq!(MirrorEncoding::from_token(&token), Some(encoding));
    }
    assert_eq!(
        MirrorEncoding::from_token(""),
        Some(MirrorEncoding::Identity)
    );
    assert_eq!(
        MirrorEncoding::from_token("GZIP"),
        Some(MirrorEncoding::Gzip)
    );
    let br = MirrorEncoding::from_token("br");
    assert_eq!(br, Some(MirrorEncoding::Other("br".to_owned())));
    assert_eq!(MirrorEncoding::from_token("a b"), None);
    assert!(!MirrorEncoding::Xz.is_supported());
    assert!(MirrorEncoding::Zip.is_supported());
}

#[test]
fn object_names_parse_back() {
    let sha = "a".repeat(64);
    let zst = parse_object_name(&format!("{sha}.pk3.zst"));
    assert_eq!(zst, Some((sha.clone(), MirrorEncoding::Zstd)));
    let plain = parse_object_name(&format!("{sha}.pk3"));
    assert_eq!(plain, Some((sha.clone(), MirrorEncoding::Identity)));
    assert_eq!(parse_object_name(&format!("{sha}.pk3.tmp")), None);
    assert_eq!(parse_object_name("index.tsv.gz"), None);
}

#[test]
fn content_encoding_header_is_mapped() {
    assert_eq!(http_content_coding(None).unwrap(), HttpCoding::Plain);
    assert_eq!(
        http_content_coding(Some("GZIP")).unwrap(),
        HttpCoding::Plain
    );
    assert_eq!(http_content_coding(Some("zstd")).unwrap(), HttpCoding::Zstd);
    for refused in ["br", "deflate", "gzip, zstd"] {
        let err = http_content_coding(Some(refused)).unwrap_err();
        assert!(matches!(err, VfsError::UnsupportedEncoding(_)), "{refused}");
    }
}

#[test]
fn game_content_and_unsafe_names_are_recognised() {
    assert!(is_game_content("maps/goldrush.bsp"));
    assert!(is_game_content("Scripts/"));
    assert!(is_game_content("goldrush.arena"));
    assert!(!is_game_content("readme.txt"));
    assert!(!is_game_content("maps"));
    assert!(!is_game_content("goldrush_te.pk3"));
    assert!(is_unsafe_entry_name("../evil.pk3"));
    assert!(is_unsafe_entry_name("/abs.pk3"));
    assert!(is_unsafe_entry_name("c:\\x.pk3"));
    assert!(!is_unsafe_entry_name("dir/map.pk3"));
}

#[test]
fn multi_frame_zstd_streams_decode_completely() {
    let mut data = compress_to_vec(&b"hello "[..], CompressionLevel::Fastest);
    data.extend(compress_to_vec(&b"world"[..], CompressionLevel::Fastest));
    let mut out = String::new();
    let mut reader = ZstdReader::new(Cursor::new(data)).unwrap();
    reader.read_to_string(&mut out).unwrap();
    assert_eq!(out, "hello world");
}

#[test]
fn ratio_cap_only_applies_after_the_grace_window() {
    assert!(check_ratio(RATIO_GRACE_BYTES, 1).is_ok());
    assert!(check_ratio(RATIO_GRACE_BYTES * 4, RATIO_GRACE_BYTES).is_ok());
    let err = check_ratio(RATIO_GRACE_BYTES * 200, RATIO_GRACE_BYTES).unwrap_err();
    assert!(matches!(err, VfsError::CompressedObject(_)));
}

#[test]
fn streaming_zstd_encode_round_trips_across_multiple_frames() {
    let dir = std::env::temp_dir().join(format!("etgold-zstd-stream-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let src = dir.join("payload.pk3");
    let out_a = dir.join("a.pk3.zst");
    let out_b = dir.join("b.pk3.zst");

    // Larger than `ZSTD_ENCODE_CHUNK_BYTES` so multiple sequential frames are emitted.
    let mut payload = vec![b'a'; ZSTD_ENCODE_CHUNK_BYTES + 12_345];
    for (i, b) in payload.iter_mut().enumerate().step_by(97) {
        *b = (i % 251) as u8;
    }
    fs::write(&src, &payload).unwrap();

    let len_a = encode_object(&src, &MirrorEncoding::Zstd, "p.pk3", &out_a).unwrap();
    let len_b = encode_object(&src, &MirrorEncoding::Zstd, "p.pk3", &out_b).unwrap();
    assert_eq!(len_a, len_b);
    let zst_a = fs::read(&out_a).unwrap();
    assert_eq!(zst_a, fs::read(&out_b).unwrap(), "deterministic output");

    let mut decoded = Vec::new();
    let mut reader = ZstdReader::new(Cursor::new(zst_a)).unwrap();
    reader.read_to_end(&mut decoded).unwrap();
    assert_eq!(decoded, payload);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn compressibility_probe_distinguishes_deflated_random_and_stored_paks() {
    let dir = std::env::temp_dir().join(format!("etgold-probe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let mut state = 0x9e37_79b9_u32;
    let random: Vec<u8> = (0..64 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    let filler = vec![b'x'; 64 * 1024];

    let write_pk3 = |name: &str, method: CompressionMethod, data: &[u8]| -> PathBuf {
        let path = dir.join(name);
        let mut zw = ZipWriter::new(File::create(&path).unwrap());
        let opts = SimpleFileOptions::default().compression_method(method);
        zw.start_file("maps/test.bsp", opts).unwrap();
        zw.write_all(data).unwrap();
        zw.finish().unwrap();
        path
    };

    let deflated_pk3 = write_pk3("deflated.pk3", CompressionMethod::Deflated, &random);
    let stored_random = write_pk3("stored_random.pk3", CompressionMethod::Stored, &random);
    let stored_filler = write_pk3("stored_filler.pk3", CompressionMethod::Stored, &filler);

    assert!(!probe_pk3_compressibility(&deflated_pk3, 5).unwrap());
    assert!(!probe_pk3_compressibility(&stored_random, 5).unwrap());
    assert!(probe_pk3_compressibility(&stored_filler, 5).unwrap());

    let _ = fs::remove_dir_all(&dir);
}
