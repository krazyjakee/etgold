//! Decoding legacy Wolfenstein: Enemy Territory text (UTF-8 with Windows-1252 fallback).
//!
//! Stock W:ET `.arena`, `.campaign`, `.bsp` entity lumps, `.cfg`, and legacy Protocol 84 wire
//! strings predate UTF-8 and contain Windows-1252 / Latin-1 bytes (for example `0xFC` (`ü`) in
//! `scripts/radar.arena` and `0x92` (`’`) in `scripts/oasis.arena`), while modern ET:Legacy
//! assets and servers emit UTF-8. Using `String::from_utf8_lossy` turns those legacy bytes into
//! `U+FFFD` replacement characters; decoding valid UTF-8 first and falling back to Windows-1252
//! preserves both encodings cleanly.

use std::borrow::Cow;

/// WHATWG Windows-1252 mapping for `0x80..=0x9F`.
///
/// The five undefined slots (`0x81`, `0x8D`, `0x8F`, `0x90`, `0x9D`) map to their C1 code points
/// (`char::from(byte)`), matching the WHATWG Encoding Standard and `encoding_rs`.
const CP1252_80_9F: [char; 32] = [
    '\u{20AC}', // 0x80 €
    '\u{0081}', // 0x81
    '\u{201A}', // 0x82 ‚
    '\u{0192}', // 0x83 ƒ
    '\u{201E}', // 0x84 „
    '\u{2026}', // 0x85 …
    '\u{2020}', // 0x86 †
    '\u{2021}', // 0x87 ‡
    '\u{02C6}', // 0x88 ˆ
    '\u{2030}', // 0x89 ‰
    '\u{0160}', // 0x8A Š
    '\u{2039}', // 0x8B ‹
    '\u{0152}', // 0x8C Œ
    '\u{008D}', // 0x8D
    '\u{017D}', // 0x8E Ž
    '\u{008F}', // 0x8F
    '\u{0090}', // 0x90
    '\u{2018}', // 0x91 ‘
    '\u{2019}', // 0x92 ’
    '\u{201C}', // 0x93 “
    '\u{201D}', // 0x94 ”
    '\u{2022}', // 0x95 •
    '\u{2013}', // 0x96 –
    '\u{2014}', // 0x97 —
    '\u{02DC}', // 0x98 ˜
    '\u{2122}', // 0x99 ™
    '\u{0161}', // 0x9A š
    '\u{203A}', // 0x9B ›
    '\u{0153}', // 0x9C œ
    '\u{009D}', // 0x9D
    '\u{017E}', // 0x9E ž
    '\u{0178}', // 0x9F Ÿ
];

/// Maps a single Windows-1252 byte to its Unicode scalar value.
#[inline]
#[must_use]
pub const fn windows_1252_char(byte: u8) -> char {
    match byte {
        0x80..=0x9F => CP1252_80_9F[(byte - 0x80) as usize],
        _ => byte as char,
    }
}

/// Decodes `bytes` as Windows-1252 into an owned `String`.
fn decode_windows_1252(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(windows_1252_char(b));
    }
    out
}

/// Decodes a W:ET text file buffer: zero-copy UTF-8 when valid, otherwise Windows-1252.
///
/// Whole-buffer fallback is appropriate for single-encoding files (`.arena`, `.campaign`,
/// `.bsp` entities, `.cfg`, `_loc.dat`, `description.txt`) so adjacent Windows-1252 bytes that
/// coincidentally look like a UTF-8 sequence (such as `0xDF 0x94`, `ß”`) are not misread.
#[must_use]
pub fn decode_et_text(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(decode_windows_1252(bytes)),
    }
}

/// Owned counterpart to [`decode_et_text`], reusing the `Vec<u8>` allocation when valid UTF-8.
#[must_use]
pub fn decode_et_text_owned(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => decode_windows_1252(err.as_bytes()),
    }
}

/// Decodes a Protocol 84 wire string: preserves valid UTF-8 spans while decoding any invalid
/// bytes as Windows-1252.
///
/// Unlike single-encoding files, a server command, chat line, or OOB `statusResponse` can mix
/// UTF-8 (ET:Legacy) and Windows-1252 / Latin-1 (ET 2.60b) names in the same payload.
#[must_use]
pub fn decode_et_wire_text(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for &b in chunk.invalid() {
            out.push(windows_1252_char(b));
        }
    }
    Cow::Owned(out)
}

/// Owned counterpart to [`decode_et_wire_text`], reusing the `Vec<u8>` allocation when valid
/// UTF-8.
#[must_use]
pub fn decode_et_wire_text_owned(bytes: Vec<u8>) -> String {
    match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => decode_et_wire_text(err.as_bytes()).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_utf8_borrows_unchanged() {
        let input = "Würzburg Radar — café".as_bytes();
        let decoded = decode_et_text(input);
        assert!(matches!(decoded, Cow::Borrowed(_)));
        assert_eq!(decoded, "Würzburg Radar — café");

        let wire = decode_et_wire_text(input);
        assert!(matches!(wire, Cow::Borrowed(_)));
        assert_eq!(wire, "Würzburg Radar — café");
    }

    #[test]
    fn windows_1252_file_bytes_decode_cleanly() {
        // Stock `radar.arena` uses 0xFC for `ü`, and `oasis.arena` uses 0x92 for `’`.
        assert_eq!(decode_et_text(b"W\xfcrzburg Radar"), "Würzburg Radar");
        assert_eq!(
            decode_et_text(b"High Command\x92s"),
            "High Command\u{2019}s"
        );
        // Adjacent Windows-1252 bytes (`ß”` = 0xDF 0x94) must stay Windows-1252 in a non-UTF-8
        // file rather than turning into NKo U+07D4.
        assert_eq!(
            decode_et_text(b"W\xfcrzburg \xdf\x94"),
            "Würzburg \u{00DF}\u{201D}"
        );
        assert_eq!(
            decode_et_text_owned(b"100\x80 \x96 \x97 \x85".to_vec()),
            "100\u{20AC} \u{2013} \u{2014} \u{2026}"
        );
    }

    #[test]
    fn wire_decoder_handles_mixed_utf8_and_latin1() {
        // UTF-8 `Müller` alongside Windows-1252 `Jörg` in the same server command.
        let mut raw = "print \"Müller killed ".as_bytes().to_vec();
        raw.extend_from_slice(b"J\xf6rg\"");
        assert_eq!(decode_et_wire_text(&raw), "print \"Müller killed Jörg\"");
        assert_eq!(
            decode_et_wire_text_owned(raw),
            "print \"Müller killed Jörg\""
        );
    }
}
