//! Community `.pk3` mirror fallback and the mirror index format written by
//! `etgold-mirror-pack`.
//!
//! A mirror is a flat static HTTP(S) directory:
//!
//! ```text
//! <base>/index.tsv.gz                         (or index.tsv)
//! <base>/<sha256_hex64>.pk3[.gz|.zst|.zip]    immutable, content-addressed
//! ```
//!
//! The index starts with [`MIRROR_INDEX_HEADER`] followed by deterministically sorted,
//! tab-separated records:
//!
//! ```text
//! <pak_checksum_hex8>\t<sha256_hex64>\t<size_bytes>\t<canonical_name>
//! <pak_checksum_hex8>\t<sha256_hex64>\t<size_bytes>\t<canonical_name>\t<encoding>\t<transfer_size>
//! ```
//!
//! The optional `encoding` / `transfer_size` columns describe compressed objects (see
//! [`crate::codec`]); records without them are `identity` objects exactly as in v1 indexes, and
//! the SHA-256 and size always describe the decompressed `.pk3`.
//!
//! `canonical_name` is `<mod>/<file>.pk3`. Game servers only publish the 32-bit unkeyed
//! `Com_BlockChecksum` of each pak (`sv_referencedPaks`) next to its name
//! (`sv_referencedPakNames`), so lookups key on the checksum and use the name to pick between
//! colliding entries (see [`MirrorIndex::lookup`]). Readers ignore additional trailing columns
//! so later index revisions can append fields without breaking v1 clients.

use std::cell::Cell;
use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use tracing::warn;
use zip::ZipArchive;

use crate::checksum::com_block_checksum;
use crate::codec::{
    MIRROR_ACCEPT_ENCODING, MirrorEncoding, decode_mirror_object, http_content_coding,
};
use crate::download::{
    DownloadProgress, HttpDownloader, hex_lower, sanitized_to_forward_slash, temp_path_for,
    validate_http_url, verify_and_commit,
};
use crate::error::VfsError;
use crate::path::{sanitize_download_path, sanitize_local_download_path};
use crate::vfs::{MAX_PK3_ENTRY_BYTES, cmp_ascii_ci};

/// First line of every mirror index.
pub const MIRROR_INDEX_HEADER: &str = "# etgold-mirror-index v1";

/// Plain-text index file name.
pub const MIRROR_INDEX_TSV: &str = "index.tsv";

/// Gzip-compressed index file name (preferred by clients).
pub const MIRROR_INDEX_GZ: &str = "index.tsv.gz";

/// Maximum (decompressed) index size accepted by clients (16 MiB).
pub const MAX_MIRROR_INDEX_BYTES: u64 = 16 * 1024 * 1024;

/// Default `cl_mirrorURLs`: the ETGold community mirror.
pub const DEFAULT_MIRROR_URLS: &str = "https://mirror.etgold.app/pk3";

/// File names of the stock W:ET archives that are never mirrored or fetched from a mirror.
pub const STOCK_PAK_FILES: [&str; 4] = ["pak0.pk3", "pak1.pk3", "pak2.pk3", "mp_bin.pk3"];

/// Returns `true` when the last path segment of `name` (with or without `.pk3`) is a stock
/// W:ET archive (`pak0`..`pak2`, `mp_bin`), in any folder and any letter case.
#[must_use]
pub fn is_stock_pak(name: &str) -> bool {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let lower = file.to_ascii_lowercase();
    let stem = lower.strip_suffix(".pk3").unwrap_or(&lower);
    STOCK_PAK_FILES
        .iter()
        .any(|stock| stock.strip_suffix(".pk3") == Some(stem))
}

/// Returns `true` for a 64-character hexadecimal SHA-256 digest.
#[must_use]
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// One mirrored `.pk3`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MirrorEntry {
    /// Unkeyed id Tech 3 pak checksum (`sv_referencedPaks` value).
    pub checksum: i32,
    /// Lowercase hex SHA-256 of the whole (decompressed) file; also its object name on the
    /// mirror.
    pub sha256: String,
    /// Size of the (decompressed) `.pk3` in bytes.
    pub size: u64,
    /// `<mod>/<file>.pk3` the pak is known as.
    pub canonical_name: String,
    /// How the object is stored on the mirror ([`MirrorEncoding::Identity`] for v1 records).
    pub encoding: MirrorEncoding,
    /// Size of a compressed object in bytes, when the index lists it (always `None` for
    /// identity objects, whose `Content-Length` is not checked up front so that a mirror
    /// serving compressed bytes under the plain name is still caught by magic-byte sniffing).
    pub transfer_size: Option<u64>,
}

impl MirrorEntry {
    /// Checksum as 8 lowercase hex digits (two's complement of the `i32`).
    #[must_use]
    pub fn checksum_hex(&self) -> String {
        format!("{:08x}", self.checksum as u32)
    }

    /// Object name on the mirror (`<sha256>.pk3`, plus `.gz` / `.zst` / `.zip` for compressed
    /// objects).
    #[must_use]
    pub fn object_name(&self) -> String {
        format!("{}.pk3{}", self.sha256, self.encoding.object_suffix())
    }

    /// Full object URL below `base_url` (the only place mirror object URLs are built).
    #[must_use]
    pub fn object_url(&self, base_url: &str) -> String {
        format!(
            "{}/{}",
            base_url.trim().trim_end_matches('/'),
            self.object_name()
        )
    }

    fn cmp_index_order(&self, other: &Self) -> Ordering {
        (self.checksum as u32)
            .cmp(&(other.checksum as u32))
            .then_with(|| cmp_ascii_ci(&self.canonical_name, &other.canonical_name))
            .then_with(|| self.canonical_name.cmp(&other.canonical_name))
            .then_with(|| self.sha256.cmp(&other.sha256))
            .then_with(|| self.size.cmp(&other.size))
            .then_with(|| self.encoding.cmp(&other.encoding))
            .then_with(|| self.transfer_size.cmp(&other.transfer_size))
    }

    fn name_matches(&self, name: &str) -> bool {
        self.canonical_name.eq_ignore_ascii_case(name)
    }
}

/// Parsed mirror index: entries sorted by checksum, then canonical name, then SHA-256.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorIndex {
    entries: Vec<MirrorEntry>,
}

impl MirrorIndex {
    /// Builds an index from arbitrary entries (sorted and de-duplicated).
    #[must_use]
    pub fn from_entries(entries: impl IntoIterator<Item = MirrorEntry>) -> Self {
        let mut entries: Vec<MirrorEntry> = entries.into_iter().collect();
        entries.sort_by(MirrorEntry::cmp_index_order);
        entries.dedup_by(|a, b| {
            a.checksum == b.checksum
                && a.sha256 == b.sha256
                && a.canonical_name.eq_ignore_ascii_case(&b.canonical_name)
        });
        Self { entries }
    }

    /// Parses `index.tsv` or `index.tsv.gz` bytes (gzip is detected by its magic number).
    /// Decompressed data is limited to [`MAX_MIRROR_INDEX_BYTES`].
    pub fn parse(bytes: &[u8]) -> Result<Self, VfsError> {
        let mut decompressed = Vec::new();
        let text = if bytes.starts_with(&[0x1f, 0x8b]) {
            GzDecoder::new(bytes)
                .take(MAX_MIRROR_INDEX_BYTES + 1)
                .read_to_end(&mut decompressed)
                .map_err(|err| VfsError::MirrorIndex(format!("gzip error: {err}")))?;
            decompressed.as_slice()
        } else {
            bytes
        };
        if text.len() as u64 > MAX_MIRROR_INDEX_BYTES {
            return Err(VfsError::MirrorIndex(format!(
                "index exceeds {MAX_MIRROR_INDEX_BYTES} bytes"
            )));
        }
        let text = std::str::from_utf8(text)
            .map_err(|_| VfsError::MirrorIndex("index is not valid UTF-8".to_owned()))?;
        Self::parse_tsv(text)
    }

    /// Parses the TSV text form. Malformed records and stock paks are skipped with a warning;
    /// a missing or unknown header is an error. The optional fifth (`encoding`) and sixth
    /// (`transfer_size`) columns are read; further columns are ignored.
    pub fn parse_tsv(text: &str) -> Result<Self, VfsError> {
        let mut lines = text.lines();
        let header = lines.next().unwrap_or_default().trim_end_matches('\r');
        if header.trim() != MIRROR_INDEX_HEADER {
            return Err(VfsError::MirrorIndex(format!(
                "expected header '{MIRROR_INDEX_HEADER}'"
            )));
        }
        let mut entries = Vec::new();
        let mut skipped = 0usize;
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            match parse_record(line) {
                Some(entry) => entries.push(entry),
                None => skipped += 1,
            }
        }
        if skipped > 0 {
            warn!(skipped, "ignored malformed or stock mirror index records");
        }
        Ok(Self::from_entries(entries))
    }

    /// All entries in index order.
    #[must_use]
    pub fn entries(&self) -> &[MirrorEntry] {
        &self.entries
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the index has no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entries with pak checksum `checksum`, in index order.
    #[must_use]
    pub fn by_checksum(&self, checksum: i32) -> &[MirrorEntry] {
        let key = checksum as u32;
        let start = self.entries.partition_point(|e| (e.checksum as u32) < key);
        let end = self.entries.partition_point(|e| (e.checksum as u32) <= key);
        &self.entries[start..end]
    }

    /// Mirror objects for the pak a server references as `(checksum, name)`, best first.
    ///
    /// `name` is `<mod>/<file>` with or without `.pk3` (case-insensitive). Resolution is
    /// deterministic:
    /// 1. entries with this checksum **and** name, ordered by SHA-256;
    /// 2. otherwise, if every entry with this checksum is the same file (one SHA-256), that file
    ///    (the pak was renamed);
    /// 3. otherwise nothing: a 32-bit collision that the name cannot resolve is a miss.
    ///
    /// Stock paks never resolve.
    #[must_use]
    pub fn lookup(&self, checksum: i32, name: &str) -> Vec<&MirrorEntry> {
        if is_stock_pak(name) {
            return Vec::new();
        }
        let name = if name.to_ascii_lowercase().ends_with(".pk3") {
            name.to_owned()
        } else {
            format!("{name}.pk3")
        };
        let candidates = self.by_checksum(checksum);
        let mut named: Vec<&MirrorEntry> = candidates
            .iter()
            .filter(|e| e.name_matches(&name))
            .collect();
        if !named.is_empty() {
            named.sort_by(|a, b| a.sha256.cmp(&b.sha256));
            named.dedup_by(|a, b| a.sha256 == b.sha256);
            return named;
        }
        match candidates.first() {
            Some(first) if candidates.iter().all(|e| e.sha256 == first.sha256) => vec![first],
            _ => Vec::new(),
        }
    }

    /// Checksums shared by more than one distinct file (32-bit `Com_BlockChecksum`
    /// collisions), with the colliding entries.
    #[must_use]
    pub fn collisions(&self) -> Vec<(i32, Vec<&MirrorEntry>)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            let group = self.by_checksum(self.entries[i].checksum);
            let first = &group[0];
            if group.iter().any(|e| e.sha256 != first.sha256) {
                out.push((first.checksum, group.iter().collect()));
            }
            i += group.len();
        }
        out
    }

    /// Serializes the index as `index.tsv` text (header plus one line per entry).
    #[must_use]
    pub fn to_tsv(&self) -> String {
        let mut out = String::with_capacity(32 + self.entries.len() * 128);
        out.push_str(MIRROR_INDEX_HEADER);
        out.push('\n');
        for e in &self.entries {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}",
                e.checksum_hex(),
                e.sha256,
                e.size,
                e.canonical_name
            ));
            // Identity records stay byte-identical to v1 indexes.
            if e.encoding != MirrorEncoding::Identity {
                out.push('\t');
                out.push_str(e.encoding.token());
                if let Some(transfer) = e.transfer_size {
                    out.push_str(&format!("\t{transfer}"));
                }
            }
            out.push('\n');
        }
        out
    }

    /// Serializes the index as deterministic `index.tsv.gz` bytes (no file name, zero mtime).
    pub fn to_tsv_gz(&self) -> io::Result<Vec<u8>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(self.to_tsv().as_bytes())?;
        encoder.finish()
    }
}

fn parse_record(line: &str) -> Option<MirrorEntry> {
    let mut fields = line.split('\t');
    let checksum = fields.next()?;
    let sha256 = fields.next()?;
    let size = fields.next()?;
    let name = fields.next()?;
    // Optional compressed-object columns; anything after them is reserved for later revisions.
    let encoding = match fields.next() {
        Some(token) => MirrorEncoding::from_token(token)?,
        None => MirrorEncoding::Identity,
    };
    let transfer = fields.next().map(str::trim).filter(|raw| !raw.is_empty());
    let transfer_size = match (&encoding, transfer) {
        (MirrorEncoding::Identity | MirrorEncoding::Other(_), _) | (_, None) => None,
        (_, Some(raw)) => Some(raw.parse::<u64>().ok().filter(|&s| s > 0)?),
    };
    if checksum.len() != 8 || !checksum.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let checksum = u32::from_str_radix(checksum, 16).ok()? as i32;
    if !is_sha256_hex(sha256) {
        return None;
    }
    let size = size.parse::<u64>().ok().filter(|&s| s > 0)?;
    sanitize_download_path(name).ok()?;
    if is_stock_pak(name) {
        return None;
    }
    Some(MirrorEntry {
        checksum,
        sha256: sha256.to_ascii_lowercase(),
        size,
        canonical_name: name.to_owned(),
        encoding,
        transfer_size,
    })
}

/// Parses `cl_mirrorURLs`: space- and/or comma-separated `http(s)://` base URLs. Invalid URLs
/// are dropped with a warning, trailing slashes removed and duplicates collapsed (first wins).
#[must_use]
pub fn parse_mirror_urls(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in value.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let url = raw.trim().trim_end_matches('/');
        if url.is_empty() {
            continue;
        }
        if let Err(err) = validate_http_url(url) {
            warn!(%err, "ignoring invalid mirror URL");
            continue;
        }
        if !out.iter().any(|known| known.eq_ignore_ascii_case(url)) {
            out.push(url.to_owned());
        }
    }
    out
}

/// Directory under `fs_homepath` holding cached mirror indices (outside every mod folder, so
/// it is never mounted).
#[must_use]
pub fn mirror_cache_dir(home_path: &Path) -> PathBuf {
    home_path.join("etgold-cache").join("mirrors")
}

/// Lowercase hex SHA-256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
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
    let has_duplicate_names = archive.has_duplicate_names();
    let cd_start = archive.central_directory_start();

    // Walk the in-memory central directory once to collect ET checksum CRCs (in central-directory
    // order), reject out-of-bounds sizes early, and sort entries by `header_start` so the
    // decompression + SHA-256 pass streams the file sequentially from byte 0.
    let mut crc_bytes = if has_duplicate_names {
        Vec::new()
    } else {
        Vec::with_capacity(archive.len() * 4)
    };
    let mut entries: Vec<(u64, usize, u64)> = Vec::with_capacity(archive.len());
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
        if entry.compressed_size() > file_len {
            return Err(corrupt(format!(
                "entry {i} claims {} compressed bytes in a {file_len}-byte file",
                entry.compressed_size()
            )));
        }
        entries.push((entry.header_start(), i, declared));
    }
    entries.sort_by_key(|&(header_start, idx, _)| (header_start, idx));

    catchup.set(true);
    for (_, i, declared) in entries {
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
                        let want =
                            (hash_target - self.hashed_up_to).min(self.scratch.len() as u64)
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

/// Where a fetched index came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorIndexSource {
    /// Downloaded (`200 OK`) and cached.
    Downloaded,
    /// `304 Not Modified`: the cached copy is current.
    NotModified,
    /// The mirror could not be reached; an older cached copy is used.
    StaleCache,
}

/// Result of [`HttpDownloader::fetch_mirror_index`].
#[derive(Debug, Clone)]
pub struct FetchedMirrorIndex {
    /// The parsed index.
    pub index: MirrorIndex,
    /// Where it came from.
    pub source: MirrorIndexSource,
}

/// On-disk copy of one mirror's index plus its `ETag`.
struct IndexCache {
    dir: PathBuf,
}

struct CachedIndex {
    index: MirrorIndex,
    /// `(index file name, ETag)` of the cached response.
    etag: Option<(String, String)>,
}

impl IndexCache {
    fn new(root: &Path, base_url: &str) -> Self {
        let key = sha256_hex(base_url.to_ascii_lowercase().as_bytes());
        Self {
            dir: root.join(&key[..16]),
        }
    }

    fn load(&self) -> Option<CachedIndex> {
        let text = fs::read_to_string(self.dir.join(MIRROR_INDEX_TSV)).ok()?;
        let index = MirrorIndex::parse_tsv(&text).ok()?;
        let etag = fs::read_to_string(self.dir.join("etag"))
            .ok()
            .and_then(|raw| {
                let (variant, etag) = raw.trim_end().split_once('\t')?;
                let valid = !etag.is_empty()
                    && etag.len() <= 512
                    && etag.bytes().all(|b| (0x20..0x7f).contains(&b));
                (valid && (variant == MIRROR_INDEX_GZ || variant == MIRROR_INDEX_TSV))
                    .then(|| (variant.to_owned(), etag.to_owned()))
            });
        Some(CachedIndex { index, etag })
    }

    fn store(&self, index: &MirrorIndex, variant: &str, etag: Option<&str>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        write_atomic(&self.dir.join(MIRROR_INDEX_TSV), index.to_tsv().as_bytes())?;
        let etag_path = self.dir.join("etag");
        match etag {
            Some(etag) => write_atomic(&etag_path, format!("{variant}\t{etag}\n").as_bytes()),
            None => match fs::remove_file(&etag_path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            },
        }
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Whether an HTTP error means "this index variant does not exist here".
fn is_missing_object(err: &VfsError) -> bool {
    match err {
        VfsError::Http(inner) => matches!(**inner, ureq::Error::StatusCode(403 | 404 | 410)),
        _ => false,
    }
}

impl HttpDownloader {
    /// Fetches `<base_url>/index.tsv.gz` (falling back to `index.tsv`) and parses it.
    ///
    /// With `cache_dir`, the last good index and its `ETag` are kept on disk; the next fetch
    /// sends `If-None-Match` and reuses the cached copy on `304 Not Modified`, and an
    /// unreachable mirror falls back to the cached copy. The response body and the decompressed
    /// index are limited to [`MAX_MIRROR_INDEX_BYTES`]. No `Referer` is sent.
    pub fn fetch_mirror_index(
        &self,
        base_url: &str,
        cache_dir: Option<&Path>,
        cancel: &AtomicBool,
    ) -> Result<FetchedMirrorIndex, VfsError> {
        validate_http_url(base_url)?;
        let base = base_url.trim().trim_end_matches('/');
        let cache = cache_dir.map(|dir| IndexCache::new(dir, base));
        let mut cached = cache.as_ref().and_then(IndexCache::load);
        let cached_variant = cached
            .as_ref()
            .and_then(|c| c.etag.as_ref())
            .map(|(variant, _)| variant.as_str());
        let variants = if cached_variant == Some(MIRROR_INDEX_TSV) {
            [MIRROR_INDEX_TSV, MIRROR_INDEX_GZ]
        } else {
            [MIRROR_INDEX_GZ, MIRROR_INDEX_TSV]
        };

        let mut last_err = None;
        for variant in variants {
            let etag = cached
                .as_ref()
                .and_then(|c| c.etag.as_ref())
                .filter(|(v, _)| v == variant)
                .map(|(_, etag)| etag.as_str());
            let headers: Vec<(&str, &str)> = etag
                .map(|etag| ("If-None-Match", etag))
                .into_iter()
                .collect();
            let url = format!("{base}/{variant}");
            let result = self
                .get_validated(&url, &headers, cancel)
                .and_then(|response| {
                    if response.status() == ureq::http::StatusCode::NOT_MODIFIED {
                        return Ok(None);
                    }
                    let etag = response
                        .headers()
                        .get("etag")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let mut body = Vec::new();
                    response
                        .into_body()
                        .into_reader()
                        .take(MAX_MIRROR_INDEX_BYTES + 1)
                        .read_to_end(&mut body)?;
                    if body.len() as u64 > MAX_MIRROR_INDEX_BYTES {
                        return Err(VfsError::DownloadTooLarge {
                            received: body.len() as u64,
                            limit: MAX_MIRROR_INDEX_BYTES,
                        });
                    }
                    Ok(Some((MirrorIndex::parse(&body)?, etag)))
                });
            match result {
                Ok(None) => {
                    if let Some(cached) = cached.take() {
                        return Ok(FetchedMirrorIndex {
                            index: cached.index,
                            source: MirrorIndexSource::NotModified,
                        });
                    }
                    last_err = Some(VfsError::DownloadProtocol(
                        "304 Not Modified without a cached mirror index".to_owned(),
                    ));
                    break;
                }
                Ok(Some((index, etag))) => {
                    if let Some(cache) = &cache
                        && let Err(err) = cache.store(&index, variant, etag.as_deref())
                    {
                        warn!(%err, mirror = %base, "could not cache mirror index");
                    }
                    return Ok(FetchedMirrorIndex {
                        index,
                        source: MirrorIndexSource::Downloaded,
                    });
                }
                Err(VfsError::DownloadCancelled) => return Err(VfsError::DownloadCancelled),
                Err(err) if is_missing_object(&err) => last_err = Some(err),
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }
        let err = last_err
            .unwrap_or_else(|| VfsError::DownloadProtocol(format!("no mirror index at {base}")));
        match cached {
            Some(cached) => {
                warn!(%err, mirror = %base, "mirror unreachable; using the cached index");
                Ok(FetchedMirrorIndex {
                    index: cached.index,
                    source: MirrorIndexSource::StaleCache,
                })
            }
            None => Err(err),
        }
    }

    /// Downloads `entry` from the mirror at `base_url` into `home_path/local`.
    ///
    /// Streams `<base_url>/<object_name>` into `<local>.tmp`, decoding compressed and
    /// ZIP-wrapped objects on the fly (see [`crate::codec`]: magic bytes decide, HTTP
    /// `Content-Encoding: gzip` / `zstd` is removed exactly once, and every layer is bounded in
    /// size and compression ratio). The result is only renamed to `local` after the decoded
    /// size matches the index, the SHA-256 matches `entry.sha256`, the file opens as a ZIP
    /// archive and its `Com_BlockChecksum` equals `expected_checksum` (the server's
    /// `sv_referencedPaks` value). Any mismatch deletes the `.tmp` file. Stock paks and
    /// encodings this build cannot decode are refused before any request. No `Referer` is sent
    /// (the game server address is not leaked to mirrors).
    #[allow(clippy::too_many_arguments)]
    pub fn download_mirror_pk3<F>(
        &self,
        base_url: &str,
        entry: &MirrorEntry,
        local: &str,
        expected_checksum: i32,
        home_path: &Path,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<PathBuf, VfsError>
    where
        F: FnMut(&DownloadProgress),
    {
        validate_http_url(base_url)?;
        let sanitized = sanitize_local_download_path(local)?;
        let rel_display = sanitized_to_forward_slash(&sanitized);
        if is_stock_pak(local) || is_stock_pak(&entry.canonical_name) {
            return Err(VfsError::UnsafeDownloadPath {
                path: local.to_owned(),
                reason: "stock W:ET paks are never fetched from mirrors",
            });
        }
        if !is_sha256_hex(&entry.sha256) {
            return Err(VfsError::MirrorIndex(format!(
                "invalid SHA-256 '{}'",
                entry.sha256
            )));
        }
        if !entry.encoding.is_supported() {
            return Err(VfsError::UnsupportedEncoding(format!(
                "mirror object encoding '{}'",
                entry.encoding
            )));
        }
        if entry.checksum != expected_checksum {
            return Err(VfsError::ChecksumMismatch {
                path: rel_display,
                expected: expected_checksum,
                actual: entry.checksum,
            });
        }
        let max_bytes = self.config().max_bytes;
        if entry.size > max_bytes {
            return Err(VfsError::DownloadTooLarge {
                received: entry.size,
                limit: max_bytes,
            });
        }

        // Already-compressed objects must not be compressed again in transit.
        let accept = match entry.encoding {
            MirrorEncoding::Identity => MIRROR_ACCEPT_ENCODING,
            _ => "identity",
        };
        let headers = [("Accept-Encoding", accept)];
        let response = self.get_validated(&entry.object_url(base_url), &headers, cancel)?;
        let content_encoding = response
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok());
        let http = http_content_coding(content_encoding)?;
        // `ureq` reports no length for bodies it decompresses itself. The decoded size is
        // checked exactly before install; an indexed transfer size lets a wrong compressed
        // object fail before its body is read.
        if let Some(len) = response.body().content_length() {
            if len > max_bytes {
                return Err(VfsError::DownloadTooLarge {
                    received: len,
                    limit: max_bytes,
                });
            }
            if content_encoding.is_none()
                && entry.encoding != MirrorEncoding::Identity
                && let Some(expected) = entry.transfer_size
                && len != expected
            {
                return Err(VfsError::IncompleteDownload {
                    received: len,
                    expected,
                });
            }
        }

        let target_path = home_path.join(&sanitized);
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_path = temp_path_for(&target_path);
        let expected_sha = entry.sha256.to_ascii_lowercase();
        let reader = response.into_body().into_reader();
        let progress = |bytes_received: u64| {
            on_progress(&DownloadProgress {
                file: rel_display.clone(),
                bytes_received,
                total_bytes: Some(entry.size),
            });
        };
        let committed = decode_mirror_object(
            reader,
            http,
            &tmp_path,
            &expected_sha,
            entry.size,
            max_bytes,
            cancel,
            progress,
        )
        .and_then(|(size, sha256)| {
            if sha256 != expected_sha {
                return Err(VfsError::Sha256Mismatch {
                    path: rel_display.clone(),
                    expected: expected_sha.clone(),
                    actual: sha256,
                });
            }
            verify_and_commit(
                &tmp_path,
                &target_path,
                &rel_display,
                size,
                Some(entry.size),
                Some(expected_checksum),
                true,
            )
        });
        if let Err(err) = committed {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(target_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(checksum: i32, sha_byte: char, name: &str) -> MirrorEntry {
        MirrorEntry {
            checksum,
            sha256: sha_byte.to_string().repeat(64),
            size: 100,
            canonical_name: name.to_owned(),
            encoding: MirrorEncoding::Identity,
            transfer_size: None,
        }
    }

    #[test]
    fn stock_paks_match_by_file_name_only() {
        for stock in [
            "etmain/pak0",
            "etmain/PAK1.pk3",
            "legacy/mp_bin.PK3",
            "pak2.pk3",
        ] {
            assert!(is_stock_pak(stock), "{stock}");
        }
        for custom in ["etmain/pak3.pk3", "etmain/mp_bin2", "etmain/pak0x.pk3"] {
            assert!(!is_stock_pak(custom), "{custom}");
        }
    }

    #[test]
    fn object_urls_are_content_addressed() {
        let e = entry(1, 'a', "etmain/x.pk3");
        assert_eq!(
            e.object_url("https://m.example.net/pk3/"),
            format!("https://m.example.net/pk3/{}.pk3", "a".repeat(64))
        );
    }

    #[test]
    fn mirror_url_lists_split_validate_and_dedupe() {
        let raw = " https://a.example/x/, http://b.example  ftp://c https://A.example/x";
        assert_eq!(
            parse_mirror_urls(raw),
            vec![
                "https://a.example/x".to_owned(),
                "http://b.example".to_owned()
            ]
        );
        assert!(parse_mirror_urls("").is_empty());
    }

    #[test]
    fn lookup_prefers_name_then_unique_checksum() {
        let index = MirrorIndex::from_entries([
            entry(-5, 'b', "etmain/one.pk3"),
            entry(-5, 'c', "etmain/two.pk3"),
            entry(7, 'd', "etmain/renamed.pk3"),
            entry(7, 'd', "legacy/renamed.pk3"),
        ]);
        assert_eq!(index.lookup(-5, "etmain/TWO")[0].sha256, "c".repeat(64));
        assert_eq!(index.lookup(7, "etmain/other").len(), 1);
        assert!(index.lookup(-5, "etmain/three").is_empty());
        assert_eq!(index.collisions().len(), 1);
    }

    #[test]
    fn single_pass_inspect_pk3_matches_sha256_and_checksum_with_dirs_and_empty_files() {
        use crate::vfs::pk3_file_checksum;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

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
