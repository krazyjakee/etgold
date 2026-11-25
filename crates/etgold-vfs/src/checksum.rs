//! id Tech 3 / Wolfenstein: Enemy Territory MD4 block checksums and CRC32 helpers.

use md4::{Digest, Md4};

/// Compute the exact id Tech 3 `Com_BlockChecksum` over `data`.
///
/// Computes the 16-byte MD4 digest of `data`, interprets it as four little-endian `u32` words,
/// and XORs all four words together (`w0 ^ w1 ^ w2 ^ w3`).
#[must_use]
pub fn com_block_checksum(data: &[u8]) -> u32 {
    let digest = Md4::digest(data);
    xor_md4_words(digest.as_ref())
}

/// Compute the exact id Tech 3 `Com_BlockChecksumKey` over `data` keyed by `key`.
///
/// Prepends `key` as 4 little-endian bytes before `data`, computes the 16-byte MD4 digest,
/// and XORs the four little-endian `u32` words together.
#[must_use]
pub fn com_block_checksum_key(data: &[u8], key: u32) -> u32 {
    let mut hasher = Md4::new();
    hasher.update(key.to_le_bytes());
    hasher.update(data);
    let digest = hasher.finalize();
    xor_md4_words(digest.as_ref())
}

/// Compute standard IEEE CRC32 over a byte slice.
#[must_use]
pub fn crc32_bytes(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

/// Encode a sequence of ZIP entry CRC32 values in archive order as contiguous little-endian bytes,
/// matching `FS_LoadZipFile`'s `fs_headerLongs` buffer.
#[must_use]
pub fn encode_crc32_table(crc32s: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(crc32s.len() * 4);
    for &crc in crc32s {
        out.extend_from_slice(&crc.to_le_bytes());
    }
    out
}

/// Compute `(checksum, pure_checksum)` from encoded little-endian CRC32 entry bytes and a server
/// `checksum_feed`, matching id Tech 3 `FS_LoadZipFile`.
#[must_use]
pub fn compute_pak_checksums_from_bytes(crc_bytes: &[u8], checksum_feed: u32) -> (i32, i32) {
    let checksum = com_block_checksum(crc_bytes) as i32;
    let pure_checksum = com_block_checksum_key(crc_bytes, checksum_feed) as i32;
    (checksum, pure_checksum)
}

fn xor_md4_words(bytes: &[u8]) -> u32 {
    debug_assert_eq!(bytes.len(), 16);
    let w0 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let w1 = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let w2 = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let w3 = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    w0 ^ w1 ^ w2 ^ w3
}
