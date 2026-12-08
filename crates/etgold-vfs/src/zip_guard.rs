//! Pre-parse guard against ZIP central directories that declare absurd entry counts.
//!
//! `zip::ZipArchive::new` materializes one `ZipFileData` record, name buffer, and index slot
//! (roughly 250 bytes) for every central-directory entry the end record declares, all before the
//! caller can inspect `len()`. A classic (zip32) end record can declare at most 65 535 entries,
//! which is harmless, but a ZIP64 end record can declare up to `u64::MAX`, and a 512 MiB
//! autodownload packed with minimal 46-byte headers would cost gigabytes of RAM while the client
//! verifies its checksum. [`check_zip_entry_count`] therefore inspects every ZIP64 end record the
//! `zip` crate could choose and rejects archives that declare more than [`MAX_ZIP_ENTRIES`].

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use zip::ZipArchive;

use crate::error::VfsError;

/// Maximum central-directory entries accepted in any `.pk3` / ZIP archive.
///
/// The stock W:ET paks hold a few thousand entries each; this leaves room for large texture packs
/// while bounding `ZipArchive` metadata to well under 100 MiB.
pub(crate) const MAX_ZIP_ENTRIES: u64 = 262_144;

const EOCD_SIG: [u8; 4] = 0x0605_4B50u32.to_le_bytes();
const EOCD64_LOCATOR_SIG: [u8; 4] = 0x0706_4B50u32.to_le_bytes();
const EOCD64_SIG: [u8; 4] = 0x0606_4B50u32.to_le_bytes();
/// Fixed size of the zip32 end record (including its signature).
const EOCD_LEN: u64 = 22;
/// Fixed size of the ZIP64 end-record locator (including its signature).
const LOCATOR_LEN: u64 = 20;
/// Bytes of a ZIP64 end record needed to read both entry counts (signature through offset 40).
const EOCD64_COUNTS_LEN: usize = 40;
/// Window searched for zip32 end records: fixed record plus the 64 KiB maximum comment, with
/// slack beyond the `zip` crate's own search window so no candidate it considers is missed.
const EOCD_SEARCH_WINDOW: u64 = EOCD_LEN + 4 + (1 << 16) + 64;
const SCAN_CHUNK: usize = 1 << 20;

/// Rejects ZIP archives whose ZIP64 end records declare more than [`MAX_ZIP_ENTRIES`] entries.
///
/// Mirrors the candidates the `zip` crate considers: every zip32 end-record signature within the
/// trailing comment window, the ZIP64 locator directly before each one, and every ZIP64 end-record
/// signature between the locator's recorded offset and the locator itself (the crate searches
/// that whole range when the archive is prefixed). Any oversized candidate rejects the archive,
/// so a decoy record cannot steer the check away from the one the crate later uses. Costs one
/// read of the trailing 64 KiB for ordinary archives. Leaves the reader position unspecified;
/// callers rewind before parsing.
pub(crate) fn check_zip_entry_count<R: Read + Seek>(
    reader: &mut R,
    path: &Path,
) -> Result<(), VfsError> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    let tail_start = file_len.saturating_sub(EOCD_SEARCH_WINDOW);
    let tail = read_range(reader, tail_start, file_len - tail_start)?;

    // Union of every ZIP64 search range, scanned once so thousands of decoy end records cannot
    // each force a full-file pass.
    let mut range: Option<(u64, u64)> = None;
    for (idx, window) in tail.windows(4).enumerate() {
        if window != EOCD_SIG {
            continue;
        }
        let eocd_offset = tail_start + idx as u64;
        let Some(locator_offset) = eocd_offset.checked_sub(LOCATOR_LEN) else {
            continue;
        };
        let locator = read_range(reader, locator_offset, LOCATOR_LEN)?;
        if locator.len() < LOCATOR_LEN as usize || locator[..4] != EOCD64_LOCATOR_SIG {
            continue;
        }
        let eocd64_offset = le_u64(&locator[8..16]);
        if eocd64_offset >= locator_offset {
            continue;
        }
        range = Some(match range {
            Some((start, end)) => (start.min(eocd64_offset), end.max(locator_offset)),
            None => (eocd64_offset, locator_offset),
        });
    }

    if let Some((start, end)) = range
        && let Some(count) = max_eocd64_count(reader, start, end)?
        && count > MAX_ZIP_ENTRIES
    {
        return Err(VfsError::TooManyZipEntries {
            path: path.to_path_buf(),
            count,
            limit: MAX_ZIP_ENTRIES,
        });
    }
    Ok(())
}

/// Opens a ZIP archive after [`check_zip_entry_count`], mapping parse errors to [`VfsError::Zip`].
pub(crate) fn open_guarded_zip<R: Read + Seek>(
    mut reader: R,
    path: &Path,
) -> Result<ZipArchive<R>, VfsError> {
    check_zip_entry_count(&mut reader, path)?;
    reader.seek(SeekFrom::Start(0))?;
    ZipArchive::new(reader).map_err(|source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    })
}

/// Largest entry count declared by any ZIP64 end-record signature in `[start, end)`.
fn max_eocd64_count<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
) -> Result<Option<u64>, VfsError> {
    let mut best: Option<u64> = None;
    let mut pos = start;
    while pos < end {
        let scan_len = (end - pos).min(SCAN_CHUNK as u64);
        // Over-read so a record starting near the chunk end still has its counts in the buffer.
        let buf = read_range(reader, pos, scan_len + EOCD64_COUNTS_LEN as u64)?;
        let scan_len = usize::try_from(scan_len)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        for idx in 0..scan_len {
            if buf.get(idx..idx + 4) != Some(&EOCD64_SIG[..]) {
                continue;
            }
            let Some(record) = buf.get(idx..idx + EOCD64_COUNTS_LEN) else {
                continue;
            };
            // Entries on this disk (offset 24) and total entries (offset 32); the crate requires
            // them to match but take the larger in case either is used.
            let count = le_u64(&record[24..32]).max(le_u64(&record[32..40]));
            best = Some(best.map_or(count, |b| b.max(count)));
        }
        pos += scan_len as u64;
        if scan_len == 0 {
            break;
        }
    }
    Ok(best)
}

/// Reads up to `len` bytes starting at `offset` (fewer at end of file).
fn read_range<R: Read + Seek>(reader: &mut R, offset: u64, len: u64) -> Result<Vec<u8>, VfsError> {
    reader.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(usize::try_from(len).unwrap_or(0).min(SCAN_CHUNK * 2));
    reader.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

fn le_u64(bytes: &[u8]) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[..8]);
    u64::from_le_bytes(raw)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// Builds `prefix` + ZIP64 end record declaring `count` entries + locator + zip32 end record.
    fn zip64_tail(prefix: &[u8], count: u64) -> Vec<u8> {
        let mut out = prefix.to_vec();
        let eocd64_offset = out.len() as u64;
        out.extend_from_slice(&EOCD64_SIG);
        out.extend_from_slice(&44u64.to_le_bytes()); // record size after this field
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // CD size
        out.extend_from_slice(&0u64.to_le_bytes()); // CD offset
        out.extend_from_slice(&EOCD64_LOCATOR_SIG);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&eocd64_offset.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&EOCD_SIG);
        out.extend_from_slice(&[0u8; 4]);
        out.extend_from_slice(&u16::MAX.to_le_bytes());
        out.extend_from_slice(&u16::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&u32::MAX.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn accepts_plausible_zip64_and_plain_archives() {
        let path = Path::new("ok.pk3");
        check_zip_entry_count(&mut Cursor::new(zip64_tail(&[0u8; 16], 5_000)), path).unwrap();
        check_zip_entry_count(&mut Cursor::new(vec![0u8; 10]), path).unwrap();
    }

    #[test]
    fn rejects_huge_zip64_entry_count() {
        let err = check_zip_entry_count(
            &mut Cursor::new(zip64_tail(&[0u8; 16], 11_000_000)),
            Path::new("bomb.pk3"),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            VfsError::TooManyZipEntries {
                count: 11_000_000,
                ..
            }
        ));
    }

    #[test]
    fn rejects_huge_decoy_record_before_the_located_one() {
        // A second ZIP64 end record earlier in the locator's search range must also be checked.
        let decoy = zip64_tail(&[], 50_000_000);
        let mut prefix = decoy[..56].to_vec();
        prefix.extend_from_slice(&[0u8; 8]);
        let mut archive = zip64_tail(&prefix, 10);
        // Point the locator at the decoy (offset 0) so the range scan covers both records.
        let locator_at = archive.len() - 22 - 20;
        archive[locator_at + 8..locator_at + 16].copy_from_slice(&0u64.to_le_bytes());
        assert!(check_zip_entry_count(&mut Cursor::new(archive), Path::new("decoy.pk3")).is_err());
    }
}
