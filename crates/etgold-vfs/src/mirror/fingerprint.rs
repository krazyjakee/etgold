use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::rc::Rc;

use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::checksum::com_block_checksum;
use crate::download::hex_lower;
use crate::error::VfsError;
use crate::vfs::{MAX_PK3_ENTRIES, MAX_PK3_ENTRY_BYTES};

/// Maximum cumulative uncompressed bytes decompressed across all entries of a single `.pk3`
/// during [`inspect_pk3`] (2 GiB), bounding multi-entry / overlapping-entry ZIP bombs.
const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Raw 32-byte SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&sha256_bytes(bytes))
}

/// Lowercase hex SHA-256 of a file, streamed.
pub fn file_sha256_hex(path: &Path) -> Result<String, VfsError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

/// Identity of a `.pk3` file as listed in a mirror index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pk3Fingerprint {
    /// Unkeyed pak checksum (`sv_referencedPaks` value).
    pub checksum: i32,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: String,
    /// File size in bytes.
    pub size: u64,
}

/// Fully validates a `.pk3` and returns its checksum, SHA-256 and size in a single pass.
///
/// Every entry is decompressed (bounded by [`MAX_PK3_ENTRY_BYTES`]) so truncated data, CRC
/// errors, encrypted entries and sizes that disagree with the central directory are rejected,
/// while the raw file bytes are hashed with SHA-256 on the fly and the id Tech 3 pak checksum is
/// derived from the same open [`ZipArchive`].
pub fn inspect_pk3(path: &Path) -> Result<Pk3Fingerprint, VfsError> {
    let zip_err = |source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    };
    let corrupt = |reason: String| VfsError::CorruptArchive {
        path: path.to_path_buf(),
        reason,
    };
    let file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let catchup = Rc::new(Cell::new(false));
    let reader = HashingSeekReader::new(
        BufReader::with_capacity(64 * 1024, file),
        file_len,
        Rc::clone(&catchup),
    );
    let mut archive = ZipArchive::new(reader).map_err(zip_err)?;
    if archive.len() > MAX_PK3_ENTRIES {
        return Err(corrupt(format!(
            "archive has {} entries (limit {MAX_PK3_ENTRIES})",
            archive.len()
        )));
    }
    let has_duplicate_names = archive.has_duplicate_names();
    let cd_start = archive.central_directory_start();

    // Walk the in-memory central directory once to collect ET checksum CRCs (in central-directory
    // order), reject out-of-bounds sizes and overlapping-entry ZIP bombs early, and sort entries
    // by `header_start` so the decompression + SHA-256 pass streams the file sequentially.
    let mut crc_bytes = if has_duplicate_names {
        Vec::new()
    } else {
        Vec::with_capacity(archive.len().saturating_mul(4))
    };
    let mut entries: Vec<(u64, u64, usize, u64)> = Vec::with_capacity(archive.len());
    let mut total_declared = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(zip_err)?;
        if entry.is_dir() {
            continue;
        }
        let declared = entry.size();
        if !has_duplicate_names && declared > 0 {
            crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
        }
        if declared > MAX_PK3_ENTRY_BYTES {
            return Err(VfsError::EntryTooLarge {
                path: format!("{}#{i}", path.display()),
                size: declared,
                limit: MAX_PK3_ENTRY_BYTES,
            });
        }
        total_declared = total_declared.saturating_add(declared);
        if total_declared > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(corrupt(format!(
                "archive total uncompressed size exceeds {MAX_TOTAL_UNCOMPRESSED_BYTES} bytes"
            )));
        }
        let compressed = entry.compressed_size();
        if compressed > file_len {
            return Err(corrupt(format!(
                "entry {i} claims {compressed} compressed bytes in a {file_len}-byte file"
            )));
        }
        entries.push((entry.header_start(), compressed, i, declared));
    }
    entries.sort_by_key(|&(header_start, _, idx, _)| (header_start, idx));

    // Reject overlapping compressed byte ranges (classic non-recursive ZIP bomb technique where
    // many central-directory headers point at the same compressed payload).
    let mut prev_end = 0u64;
    for &(header_start, compressed, i, _) in &entries {
        if header_start < prev_end {
            return Err(corrupt(format!(
                "entry {i} overlaps a previous entry (header at {header_start} < {prev_end})"
            )));
        }
        // Minimum local file header is 30 bytes + compressed payload.
        prev_end = header_start.saturating_add(30).saturating_add(compressed);
    }

    catchup.set(true);
    let mut total_read = 0u64;
    for (_, _, i, declared) in entries {
        let mut entry = archive.by_index(i).map_err(zip_err)?;
        let read = io::copy(
            &mut (&mut entry).take(MAX_PK3_ENTRY_BYTES + 1),
            &mut io::sink(),
        )
        .map_err(|err| corrupt(format!("entry {i}: {err}")))?;
        if read != declared {
            return Err(corrupt(format!(
                "entry {i} decompresses to {read} bytes, but declares {declared}"
            )));
        }
        total_read = total_read.saturating_add(read);
        if total_read > MAX_TOTAL_UNCOMPRESSED_BYTES {
            return Err(corrupt(format!(
                "archive total decompressed size exceeds {MAX_TOTAL_UNCOMPRESSED_BYTES} bytes"
            )));
        }
    }

    let (mut inner, sha256) = archive.into_inner().finish_hash()?;
    if has_duplicate_names {
        crc_bytes = collect_central_dir_crc_bytes(&mut inner, cd_start)?;
    }
    let checksum = com_block_checksum(&crc_bytes) as i32;
    Ok(Pk3Fingerprint {
        checksum,
        sha256,
        size: file_len,
    })
}

/// `Read + Seek` wrapper that hashes file bytes `[0..hashed_up_to)` in exact sequential order as
/// [`ZipArchive`] streams the archive, eliminating a separate full-file SHA-256 read pass.
struct HashingSeekReader<R> {
    inner: R,
    file_len: u64,
    pos: u64,
    hashed_up_to: u64,
    hasher: Sha256,
    catchup: Rc<Cell<bool>>,
    scratch: Vec<u8>,
}

impl<R: Read + Seek> HashingSeekReader<R> {
    fn new(inner: R, file_len: u64, catchup: Rc<Cell<bool>>) -> Self {
        Self {
            inner,
            file_len,
            pos: 0,
            hashed_up_to: 0,
            hasher: Sha256::new(),
            catchup,
            scratch: vec![0u8; 64 * 1024],
        }
    }

    fn finish_hash(mut self) -> io::Result<(R, String)> {
        if self.pos != self.hashed_up_to {
            self.inner.seek(SeekFrom::Start(self.hashed_up_to))?;
            self.pos = self.hashed_up_to;
        }
        loop {
            let n = match self.inner.read(&mut self.scratch) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            };
            self.hasher.update(&self.scratch[..n]);
            self.hashed_up_to = self.hashed_up_to.saturating_add(n as u64);
            self.pos = self.hashed_up_to;
        }
        Ok((self.inner, hex_lower(&self.hasher.finalize())))
    }
}

impl<R: Read + Seek> Read for HashingSeekReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.pos;
        let n = self.inner.read(buf)?;
        self.pos = start.saturating_add(n as u64);
        if start <= self.hashed_up_to && self.pos > self.hashed_up_to {
            let skip = (self.hashed_up_to - start) as usize;
            self.hasher.update(&buf[skip..n]);
            self.hashed_up_to = self.pos;
        }
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for HashingSeekReader<R> {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        if self.catchup.get() {
            let target = match style {
                SeekFrom::Start(offset) => Some(offset),
                SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
                SeekFrom::End(delta) => self.file_len.checked_add_signed(delta),
            };
            if let Some(target) = target {
                let hash_target = target.min(self.file_len);
                if hash_target > self.hashed_up_to {
                    if self.pos != self.hashed_up_to {
                        self.inner.seek(SeekFrom::Start(self.hashed_up_to))?;
                        self.pos = self.hashed_up_to;
                    }
                    while self.hashed_up_to < hash_target {
                        let want = (hash_target - self.hashed_up_to).min(self.scratch.len() as u64)
                            as usize;
                        let n = match self.inner.read(&mut self.scratch[..want]) {
                            Ok(0) => break,
                            Ok(n) => n,
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                            Err(err) => return Err(err),
                        };
                        self.hasher.update(&self.scratch[..n]);
                        self.hashed_up_to = self.hashed_up_to.saturating_add(n as u64);
                        self.pos = self.hashed_up_to;
                    }
                    if self.pos == target {
                        return Ok(self.pos);
                    }
                }
            }
        }
        let new_pos = self.inner.seek(style)?;
        self.pos = new_pos;
        Ok(new_pos)
    }
}

/// Central Directory File Header signature (`PK\x01\x02`, APPNOTE §4.3.12).
const ZIP_CDFH_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];

/// Walks raw central-directory records starting at `cd_start` so archives with duplicate entry
/// names preserve every raw entry CRC32 in id Tech 3 `FS_LoadZipFile` order.
fn collect_central_dir_crc_bytes<R: Read + Seek>(
    reader: &mut R,
    cd_start: u64,
) -> Result<Vec<u8>, VfsError> {
    reader.seek(SeekFrom::Start(cd_start))?;
    let mut crc_bytes = Vec::new();
    let mut sig = [0u8; 4];
    let mut fixed = [0u8; 42];
    let mut scratch = Vec::new();

    loop {
        match reader.read_exact(&mut sig) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        }
        if sig != ZIP_CDFH_SIGNATURE {
            break;
        }
        reader.read_exact(&mut fixed)?;

        let crc32 = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]);
        let uncompressed_32 = u32::from_le_bytes([fixed[20], fixed[21], fixed[22], fixed[23]]);
        let name_len = usize::from(u16::from_le_bytes([fixed[24], fixed[25]]));
        let extra_len = usize::from(u16::from_le_bytes([fixed[26], fixed[27]]));
        let comment_len = u64::from(u16::from_le_bytes([fixed[28], fixed[29]]));

        scratch.resize(name_len, 0);
        reader.read_exact(&mut scratch)?;
        let is_dir = matches!(scratch.last(), Some(b'/') | Some(b'\\'));

        let uncompressed_size = if uncompressed_32 == u32::MAX && extra_len > 0 {
            scratch.resize(extra_len, 0);
            reader.read_exact(&mut scratch)?;
            zip64_uncompressed_size(&scratch).unwrap_or(u64::from(uncompressed_32))
        } else {
            if extra_len > 0 {
                reader.seek(SeekFrom::Current(extra_len as i64))?;
            }
            u64::from(uncompressed_32)
        };

        if comment_len > 0 {
            reader.seek(SeekFrom::Current(comment_len as i64))?;
        }

        if !is_dir && uncompressed_size > 0 {
            crc_bytes.extend_from_slice(&crc32.to_le_bytes());
        }
    }

    Ok(crc_bytes)
}

fn zip64_uncompressed_size(extra: &[u8]) -> Option<u64> {
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let header_id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
        let data_len = usize::from(u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]));
        pos += 4;
        if pos + data_len > extra.len() {
            break;
        }
        if header_id == 0x0001 && data_len >= 8 {
            return Some(u64::from_le_bytes([
                extra[pos],
                extra[pos + 1],
                extra[pos + 2],
                extra[pos + 3],
                extra[pos + 4],
                extra[pos + 5],
                extra[pos + 6],
                extra[pos + 7],
            ]));
        }
        pos += data_len;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;
    use crate::vfs::pk3_file_checksum;

    #[test]
    fn single_pass_inspect_pk3_matches_sha256_and_checksum_with_dirs_and_empty_files() {
        let path = std::env::temp_dir().join(format!(
            "etgold-single-pass-inspect-{}.pk3",
            std::process::id()
        ));
        {
            let mut zw = ZipWriter::new(File::create(&path).unwrap());
            let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            let deflated =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zw.add_directory("maps/", stored).unwrap();
            zw.start_file("maps/empty.txt", stored).unwrap();
            zw.start_file("maps/alpha.bsp", deflated).unwrap();
            zw.write_all(&vec![b'A'; 4096]).unwrap();
            zw.start_file("scripts/beta.shader", stored).unwrap();
            zw.write_all(b"textures/test { { map *white } }\n").unwrap();
            zw.finish().unwrap();
        }
        let print = inspect_pk3(&path).unwrap();
        assert_eq!(print.size, fs::metadata(&path).unwrap().len());
        assert_eq!(print.sha256, file_sha256_hex(&path).unwrap());
        assert_eq!(print.checksum, pk3_file_checksum(&path).unwrap());
        let _ = fs::remove_file(&path);
    }
}
