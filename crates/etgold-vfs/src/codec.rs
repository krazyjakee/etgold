//! Compressed and wrapped community mirror objects.
//!
//! A mirror stores each pak either as `<sha256>.pk3` (identity) or as a compressed object
//! `<sha256>.pk3.gz`, `<sha256>.pk3.zst` or `<sha256>.pk3.zip` (a ZIP wrapper holding the
//! `.pk3`). The SHA-256 always names the **decompressed** `.pk3`.
//!
//! The client never trusts the declared encoding alone: magic bytes decide how a body is
//! decoded, so an object a web server already decoded via `Content-Encoding` is never decoded
//! twice, and a compressed object listed as `identity` is still unpacked. Every layer is
//! streamed with hard caps on the received bytes, the decoded size and the compression ratio,
//! and only the final `.pk3` bytes are verified (SHA-256 and `Com_BlockChecksum`) before
//! anything is installed.
//!
//! Supported: gzip (`flate2`), zstd (`ruzstd`, pure Rust) and single-`.pk3` ZIP wrappers.
//! `xz` is recognised but cannot be decoded (no xz decoder in the dependency graph), and HTTP
//! `Content-Encoding: br` is refused for the same reason (no brotli decoder). Both fail with
//! [`VfsError::UnsupportedEncoding`], so the client falls through to the next mirror or the
//! server's UDP download.

use std::cell::Cell;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use ruzstd::decoding::errors::FrameDecoderError;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use ruzstd::encoding::{CompressionLevel, compress};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipArchive, ZipWriter};

use crate::download::hex_lower;
use crate::error::VfsError;
use crate::mirror::is_sha256_hex;

/// Largest accepted ratio of decoded bytes to received (compressed) bytes, enforced once
/// [`RATIO_GRACE_BYTES`] have been decoded.
pub const MAX_DECOMPRESSION_RATIO: u64 = 100;

/// Decoded bytes allowed before [`MAX_DECOMPRESSION_RATIO`] applies (tiny objects compress
/// extremely well).
pub const RATIO_GRACE_BYTES: u64 = 1024 * 1024;

/// Most entries a single-`.pk3` ZIP wrapper may hold (the pak plus readme, screenshots, ...).
pub const MAX_WRAPPER_ENTRIES: usize = 64;

/// Extra bytes a ZIP wrapper may add around its `.pk3` (headers, readme, screenshots).
pub const MAX_WRAPPER_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;

/// `Accept-Encoding` sent for identity mirror objects: only codings the client can decode.
/// Objects that are already compressed are requested with `identity`.
pub const MIRROR_ACCEPT_ENCODING: &str = "gzip, zstd";

/// Largest zstd window accepted from a mirror (regular `zstd` levels stay far below this).
const MAX_ZSTD_WINDOW_BYTES: u64 = 32 * 1024 * 1024;

/// Fixed chunk size for streaming multi-frame zstd encoding (512 KiB).
///
/// Each chunk is compressed independently as a zstd frame and written immediately so large `.pk3`
/// archives never buffer the full uncompressed payload in memory. Standard zstd decoders and
/// [`ZstdReader`] decode sequential frames transparently, and fixed boundaries keep output
/// byte-for-byte deterministic.
const ZSTD_ENCODE_CHUNK_BYTES: usize = 512 * 1024;

/// Minimum `.pk3` size before [`probe_pk3_compressibility`] attempts to skip full compression.
const PROBE_MIN_BYTES: u64 = 16 * 1024;

/// Total stored-entry bytes sampled by the fast compressibility probe (256 KiB).
const PROBE_SAMPLE_BYTES: u64 = 256 * 1024;

/// Per-entry sampling cap when probing multiple stored entries (64 KiB).
const PROBE_PER_ENTRY_BYTES: u64 = 64 * 1024;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const XZ_MAGIC: [u8; 6] = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00];
const ZIP_MAGIC: [u8; 4] = *b"PK\x03\x04";
const ZIP_EMPTY_MAGIC: [u8; 4] = *b"PK\x05\x06";
const MAGIC_LEN: u64 = 6;

/// First path components that only appear in real `.pk3` archives, never in a wrapper.
const GAME_DIRS: [&str; 24] = [
    "animations",
    "botfiles",
    "characters",
    "env",
    "fonts",
    "fx",
    "gfx",
    "icons",
    "levelshots",
    "lights",
    "maps",
    "models",
    "music",
    "players",
    "scripts",
    "shaders",
    "skies",
    "sound",
    "sprites",
    "text",
    "textures",
    "ui",
    "video",
    "weapons",
];

/// File extensions that only appear in real `.pk3` archives.
const GAME_EXTENSIONS: [&str; 17] = [
    "aas", "arena", "bsp", "campaign", "dll", "dylib", "md3", "mdc", "mdm", "mds", "mdx", "menu",
    "qvm", "script", "shader", "skin", "so",
];

/// Archive extensions refused inside a ZIP wrapper (no nested archives).
const ARCHIVE_EXTENSIONS: [&str; 10] = [
    "7z", "bz2", "gz", "lzma", "rar", "tar", "tgz", "xz", "zip", "zst",
];

/// How a mirror object is stored (the optional `encoding` column of `index.tsv`).
///
/// The enum is open-ended: index tokens this build does not know are kept as
/// [`Self::Other`] so they round-trip, and are refused at download time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MirrorEncoding {
    /// Plain `<sha256>.pk3` (v1 indexes; the default).
    #[default]
    Identity,
    /// `<sha256>.pk3.gz`.
    Gzip,
    /// `<sha256>.pk3.zst`.
    Zstd,
    /// `<sha256>.pk3.xz` (recognised, but not decodable by this build).
    Xz,
    /// `<sha256>.pk3.zip`: a ZIP holding exactly one `.pk3`.
    Zip,
    /// An encoding from a later index revision (lowercase token).
    Other(String),
}

impl MirrorEncoding {
    /// Parses an index `encoding` token (case-insensitive). An empty token means
    /// [`Self::Identity`]; unknown well-formed tokens (`[a-z0-9_-]`, at most 32 characters)
    /// become [`Self::Other`]. Returns `None` for malformed tokens.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        let lower = token.trim().to_ascii_lowercase();
        let encoding = match lower.as_str() {
            "" | "identity" | "none" => Self::Identity,
            "gzip" | "gz" => Self::Gzip,
            "zstd" | "zst" => Self::Zstd,
            "xz" => Self::Xz,
            "zip" => Self::Zip,
            _ if is_token(&lower) => Self::Other(lower),
            _ => return None,
        };
        Some(encoding)
    }

    /// Index token (`identity`, `gzip`, `zstd`, `xz`, `zip`, ...).
    #[must_use]
    pub fn token(&self) -> &str {
        match self {
            Self::Identity => "identity",
            Self::Gzip => "gzip",
            Self::Zstd => "zstd",
            Self::Xz => "xz",
            Self::Zip => "zip",
            Self::Other(token) => token,
        }
    }

    /// Object-name suffix after `<sha256>.pk3` (`""`, `".gz"`, `".zst"`, `".xz"`, `".zip"`).
    #[must_use]
    pub fn object_suffix(&self) -> String {
        match self {
            Self::Identity => String::new(),
            Self::Gzip => ".gz".to_owned(),
            Self::Zstd => ".zst".to_owned(),
            Self::Xz => ".xz".to_owned(),
            Self::Zip => ".zip".to_owned(),
            Self::Other(token) => format!(".{token}"),
        }
    }

    /// Whether this build can decode (and the packer can write) the encoding.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Identity | Self::Gzip | Self::Zstd | Self::Zip)
    }
}

impl fmt::Display for MirrorEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.token())
    }
}

fn is_token(value: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    !value.is_empty() && value.len() <= 32 && value.bytes().all(allowed)
}

/// Splits a mirror object file name (`<sha256>.pk3[.gz|.zst|.xz|.zip]`) into its lowercase
/// SHA-256 and encoding.
#[must_use]
pub fn parse_object_name(name: &str) -> Option<(String, MirrorEncoding)> {
    let sha = name.get(..64)?;
    let suffix = name.get(64..)?.strip_prefix(".pk3")?;
    if !is_sha256_hex(sha) {
        return None;
    }
    let encoding = match suffix {
        "" => MirrorEncoding::Identity,
        ".gz" => MirrorEncoding::Gzip,
        ".zst" => MirrorEncoding::Zstd,
        ".xz" => MirrorEncoding::Xz,
        ".zip" => MirrorEncoding::Zip,
        _ => return None,
    };
    Some((sha.to_ascii_lowercase(), encoding))
}

/// Writes the `.pk3` at `source` as a mirror object of `encoding` to `out` and returns the
/// object size.
///
/// Output is deterministic: gzip without file name or timestamp, deterministic fixed-chunk zstd
/// frames, and a ZIP wrapper holding `inner_name` with a fixed timestamp, host system and
/// permissions.
pub fn encode_object(
    source: &Path,
    encoding: &MirrorEncoding,
    inner_name: &str,
    out: &Path,
) -> Result<u64, VfsError> {
    if !encoding.is_supported() {
        return Err(VfsError::UnsupportedEncoding(format!(
            "cannot write '{encoding}' mirror objects"
        )));
    }
    let mut writer = BufWriter::new(File::create(out)?);
    match encoding {
        MirrorEncoding::Gzip => {
            let mut encoder = GzEncoder::new(&mut writer, Compression::best());
            io::copy(&mut BufReader::new(File::open(source)?), &mut encoder)?;
            encoder.finish()?;
        }
        MirrorEncoding::Zstd => {
            // `ruzstd`'s streaming encoder panics on I/O errors, so compress in fixed-size
            // chunks into deterministic sequential zstd frames instead of reading the whole
            // `.pk3` into RAM. `ZstdReader` and standard zstd decoders read multi-frame streams.
            let mut reader = BufReader::new(File::open(source)?);
            let mut chunk = vec![0u8; ZSTD_ENCODE_CHUNK_BYTES];
            let mut frame = Vec::new();
            let mut wrote_frame = false;
            loop {
                let n = read_chunk(&mut reader, &mut chunk)?;
                if n == 0 {
                    if !wrote_frame {
                        compress(&b""[..], &mut frame, CompressionLevel::Fastest);
                        writer.write_all(&frame)?;
                    }
                    break;
                }
                frame.clear();
                compress(&chunk[..n], &mut frame, CompressionLevel::Fastest);
                writer.write_all(&frame)?;
                wrote_frame = true;
            }
        }
        MirrorEncoding::Zip => {
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .last_modified_time(DateTime::default())
                .system(System::Unix)
                .unix_permissions(0o644);
            let mut zip = ZipWriter::new(&mut writer);
            zip.start_file(inner_name, options)
                .map_err(zip_write_error)?;
            io::copy(&mut BufReader::new(File::open(source)?), &mut zip)?;
            zip.finish().map_err(zip_write_error)?;
        }
        // Identity; `Xz` and `Other` were refused above.
        _ => {
            io::copy(&mut BufReader::new(File::open(source)?), &mut writer)?;
        }
    }
    writer.flush()?;
    drop(writer);
    Ok(fs::metadata(out)?.len())
}

fn zip_write_error(err: zip::result::ZipError) -> VfsError {
    VfsError::CompressedObject(format!("cannot write ZIP wrapper: {err}"))
}

/// Fills `buf` up to `buf.len()` bytes (or EOF) so fixed-chunk frame boundaries are independent
/// of short OS reads.
fn read_chunk(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// Fast, deterministic compressibility probe for `--compress auto`.
///
/// Inspects the `.pk3` central directory first: if already-compressed (non-`Stored`) entries
/// occupy so much of the archive that even eliminating all remaining bytes could not save
/// `min_saving_percent`, returns `Ok(false)` without running full compression. Otherwise,
/// samples up to 256 KiB of `Stored` entry payloads through fast level-1 gzip and returns
/// `Ok(false)` when even an optimistic projection falls well below `min_saving_percent`.
pub fn probe_pk3_compressibility(
    source: &Path,
    min_saving_percent: u64,
) -> Result<bool, VfsError> {
    if min_saving_percent == 0 {
        return Ok(true);
    }
    let file = File::open(source)?;
    let file_len = file.metadata()?.len();
    if file_len < PROBE_MIN_BYTES {
        return Ok(true);
    }
    let zip_err = |err| VfsError::Zip {
        path: source.to_path_buf(),
        source: err,
    };
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let mut deflated_bytes = 0u64;
    let mut stored_bytes = 0u64;
    let mut stored_entries: Vec<(u64, usize)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(zip_err)?;
        if entry.is_dir() {
            continue;
        }
        if entry.compression() == CompressionMethod::Stored {
            let size = entry.size();
            if size > 0 {
                stored_bytes = stored_bytes.saturating_add(size);
                stored_entries.push((size, i));
            }
        } else {
            deflated_bytes = deflated_bytes.saturating_add(entry.compressed_size());
        }
    }
    let non_deflated = file_len.saturating_sub(deflated_bytes);
    if non_deflated.saturating_mul(100) < file_len.saturating_mul(min_saving_percent) {
        return Ok(false);
    }
    if stored_bytes == 0 {
        return Ok(true);
    }

    // Deterministic order: sample the largest stored entries first.
    stored_entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let per_entry_cap = if stored_entries.len() == 1 {
        PROBE_SAMPLE_BYTES
    } else {
        PROBE_PER_ENTRY_BYTES.max(PROBE_SAMPLE_BYTES / stored_entries.len() as u64)
    };

    let mut encoder = GzEncoder::new(ByteCounter(0), Compression::fast());
    let mut remaining = PROBE_SAMPLE_BYTES;
    let mut sampled_in = 0u64;
    let mut buf = vec![0u8; 32 * 1024];
    for &(size, idx) in &stored_entries {
        if remaining == 0 {
            break;
        }
        let take = size.min(per_entry_cap).min(remaining);
        let mut entry = archive.by_index(idx).map_err(zip_err)?;
        let mut left = take;
        while left > 0 {
            let want = left.min(buf.len() as u64) as usize;
            let n = match entry.read(&mut buf[..want]) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(VfsError::Io(err)),
            };
            encoder.write_all(&buf[..n])?;
            sampled_in = sampled_in.saturating_add(n as u64);
            left -= n as u64;
            remaining -= n as u64;
        }
    }
    let counter = encoder.finish()?;
    if sampled_in == 0 {
        return Ok(true);
    }
    let sampled_saved = sampled_in.saturating_sub(counter.0);
    let est_stored_saved =
        (u128::from(stored_bytes) * u128::from(sampled_saved)) / u128::from(sampled_in);
    let overhead = non_deflated.saturating_sub(stored_bytes);
    let optimistic_saved = est_stored_saved + u128::from(overhead);
    // Conservative margin (half of `min_saving_percent`, at least 1%) so borderline archives
    // still undergo exact full-file gzip + zstd comparison.
    let probe_threshold = (min_saving_percent / 2).max(1);
    Ok(optimistic_saved * 100 >= u128::from(file_len) * u128::from(probe_threshold))
}

/// Sink that counts written bytes without buffering them.
struct ByteCounter(u64);

impl Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len() as u64);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Result of [`unwrap_pk3_archive`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwrappedPk3 {
    /// File name of the `.pk3` inside a ZIP wrapper (`None` when the input was not a ZIP
    /// wrapper).
    pub inner_name: Option<String>,
    /// Layers that were removed, outermost first (`"gzip"`, `"zstd"`, `"zip"`).
    pub layers: Vec<&'static str>,
}

/// Unpacks a `.gz` / `.zst` compressed `.pk3`, a ZIP wrapper holding exactly one `.pk3`, or a
/// combination (`.zip.gz`) into `out`.
///
/// The limits of mirror downloads apply: decoded size at most `max_bytes`, the ratio cap, the
/// wrapper entry cap, and no traversal, symlink or nested archive entries. A plain `.pk3` is
/// copied unchanged. The result still has to pass [`crate::inspect_pk3`].
pub fn unwrap_pk3_archive(
    input: &Path,
    out: &Path,
    max_bytes: u64,
) -> Result<UnwrappedPk3, VfsError> {
    let result = unwrap_pk3_archive_inner(input, out, max_bytes);
    if result.is_err() {
        let _ = fs::remove_file(out);
    }
    result
}

fn unwrap_pk3_archive_inner(
    input: &Path,
    out: &Path,
    max_bytes: u64,
) -> Result<UnwrappedPk3, VfsError> {
    let cancel = AtomicBool::new(false);
    let reader = BufReader::new(File::open(input)?);
    let limits = Limits::new(max_bytes);
    let decoded = decode_stream(
        reader,
        HttpCoding::Plain,
        out,
        None,
        &limits,
        &cancel,
        |_| {},
    )?;
    let mut layers = decoded.layers;
    if !decoded.is_zip {
        return Err(VfsError::CompressedObject(format!(
            "{} does not contain a .pk3 archive",
            input.display()
        )));
    }
    let mut inner_name = None;
    if let ZipKind::Wrapper { index, name } = classify_zip(out)? {
        let wrapper = sibling(out, ".wrapper");
        fs::rename(out, &wrapper)?;
        let extracted = extract_wrapped(&wrapper, index, &name, out, max_bytes, &cancel, |_| {});
        let _ = fs::remove_file(&wrapper);
        extracted?;
        layers.push("zip");
        inner_name = Some(file_name(&name).to_owned());
    }
    Ok(UnwrappedPk3 { inner_name, layers })
}

/// What the HTTP layer did to a body (`Content-Encoding`), see [`http_content_coding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HttpCoding {
    /// No content coding, or gzip (removed by `ureq`, or caught by magic-byte sniffing).
    Plain,
    /// `Content-Encoding: zstd`, decoded here.
    Zstd,
}

/// Maps a `Content-Encoding` header value. `br`, `deflate`, stacked and unknown codings are
/// refused (this build has no decoder for them, and they were never requested).
pub(crate) fn http_content_coding(value: Option<&str>) -> Result<HttpCoding, VfsError> {
    let Some(value) = value else {
        return Ok(HttpCoding::Plain);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "identity" | "gzip" | "x-gzip" => Ok(HttpCoding::Plain),
        "zstd" => Ok(HttpCoding::Zstd),
        other => Err(VfsError::UnsupportedEncoding(format!(
            "HTTP Content-Encoding '{other}'"
        ))),
    }
}

/// Decodes one mirror object body into `tmp_path` and returns the size and SHA-256 of the
/// resulting `.pk3` candidate.
///
/// When the decoded bytes do not hash to `expected_sha256` but form a ZIP wrapper around a
/// single `.pk3`, the inner pak is extracted (bounded by `expected_size`) and returned instead.
/// The caller still verifies the SHA-256, size and pak checksum and removes `tmp_path` on
/// error.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_mirror_object<R, F>(
    reader: R,
    http: HttpCoding,
    tmp_path: &Path,
    expected_sha256: &str,
    expected_size: u64,
    max_bytes: u64,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<(u64, String), VfsError>
where
    R: Read,
    F: FnMut(u64),
{
    let limits = Limits::new(max_bytes);
    let decoded = decode_stream(
        reader,
        http,
        tmp_path,
        Some(expected_size),
        &limits,
        cancel,
        &mut on_progress,
    )?;
    if !decoded.is_zip || decoded.sha256.eq_ignore_ascii_case(expected_sha256) {
        return Ok((decoded.size, decoded.sha256));
    }
    // Not the indexed pak itself: it may be a ZIP wrapper around it.
    match classify_zip(tmp_path) {
        Ok(ZipKind::Wrapper { index, name }) => {
            let wrapper = sibling(tmp_path, ".wrapper");
            fs::rename(tmp_path, &wrapper)?;
            let cap = expected_size.min(max_bytes);
            let extracted =
                extract_wrapped(&wrapper, index, &name, tmp_path, cap, cancel, on_progress);
            let _ = fs::remove_file(&wrapper);
            extracted
        }
        // A genuine (or unreadable) archive: the caller reports the SHA-256 mismatch.
        Ok(ZipKind::Pk3) | Err(VfsError::Zip { .. }) => Ok((decoded.size, decoded.sha256)),
        Err(err) => Err(err),
    }
}

/// Received-byte accounting shared between the network reader and the decode loop.
struct Limits {
    received: Rc<Cell<u64>>,
    max_bytes: u64,
}

impl Limits {
    fn new(max_bytes: u64) -> Self {
        Self {
            received: Rc::new(Cell::new(0)),
            max_bytes,
        }
    }

    fn received(&self) -> u64 {
        self.received.get()
    }

    /// Maps a read error: the transfer limit, a corrupt compressed layer, or plain I/O.
    fn fail(&self, err: io::Error, layers: &[&'static str]) -> VfsError {
        let received = self.received();
        if received > self.max_bytes {
            return VfsError::DownloadTooLarge {
                received,
                limit: self.max_bytes,
            };
        }
        match layers.last() {
            Some(layer) => VfsError::CompressedObject(format!("cannot decode {layer} data: {err}")),
            None => VfsError::Io(err),
        }
    }
}

/// Outcome of [`decode_stream`].
struct DecodedStream {
    size: u64,
    sha256: String,
    is_zip: bool,
    layers: Vec<&'static str>,
}

/// Streams `reader` into `out_path`, removing at most one HTTP layer (`http`) and one
/// compression layer chosen by magic bytes.
///
/// Caps: `max_bytes` received bytes; decoded output of `expected_size` (plus
/// [`MAX_WRAPPER_OVERHEAD_BYTES`] for ZIP data) or `max_bytes`; and
/// [`MAX_DECOMPRESSION_RATIO`] whenever something was decompressed.
fn decode_stream<'a, R, F>(
    reader: R,
    http: HttpCoding,
    out_path: &Path,
    expected_size: Option<u64>,
    limits: &Limits,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<DecodedStream, VfsError>
where
    R: Read + 'a,
    F: FnMut(u64),
{
    let mut layers: Vec<&'static str> = Vec::new();
    let mut source: Box<dyn Read + 'a> = Box::new(CountingReader {
        inner: reader,
        count: Rc::clone(&limits.received),
        limit: limits.max_bytes,
    });
    if http == HttpCoding::Zstd {
        layers.push("zstd (Content-Encoding)");
        source = zstd_reader(source).map_err(|e| limits.fail(e, &layers))?;
    }
    let (magic, source) = peek(source).map_err(|e| limits.fail(e, &layers))?;
    let outer = sniff(&magic);
    let mut decoded = match outer {
        Sniffed::Gzip => {
            layers.push("gzip");
            gzip_reader(source)
        }
        Sniffed::Zstd => {
            layers.push("zstd");
            zstd_reader(source).map_err(|e| limits.fail(e, &layers))?
        }
        Sniffed::Xz => {
            return Err(VfsError::UnsupportedEncoding(
                "xz (this build has no xz decoder)".to_owned(),
            ));
        }
        Sniffed::Zip | Sniffed::Unknown => source,
    };
    let (magic, rest) = peek(decoded).map_err(|e| limits.fail(e, &layers))?;
    decoded = rest;
    let inner = sniff(&magic);
    let object_layer = matches!(outer, Sniffed::Gzip | Sniffed::Zstd);
    if object_layer && matches!(inner, Sniffed::Gzip | Sniffed::Zstd | Sniffed::Xz) {
        return Err(VfsError::CompressedObject(
            "nested compression layers are not accepted".to_owned(),
        ));
    }
    let is_zip = inner == Sniffed::Zip;
    let size_cap = match expected_size {
        Some(size) if is_zip => size.saturating_add(MAX_WRAPPER_OVERHEAD_BYTES),
        Some(size) => size,
        None => limits.max_bytes,
    };
    let size_cap = size_cap.min(limits.max_bytes);
    let compressed = !layers.is_empty();

    let mut writer = BufWriter::new(File::create(out_path)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(VfsError::DownloadCancelled);
        }
        let n = match decoded.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(limits.fail(err, &layers)),
        };
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > size_cap {
            return Err(VfsError::DownloadTooLarge {
                received: written,
                limit: size_cap,
            });
        }
        if compressed {
            check_ratio(written, limits.received())?;
        }
        writer.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        on_progress(written);
    }
    writer.flush()?;
    Ok(DecodedStream {
        size: written,
        sha256: hex_lower(&hasher.finalize()),
        is_zip,
        layers,
    })
}

fn check_ratio(decoded: u64, packed: u64) -> Result<(), VfsError> {
    if decoded > RATIO_GRACE_BYTES && decoded / packed.max(1) > MAX_DECOMPRESSION_RATIO {
        return Err(VfsError::CompressedObject(format!(
            "decompression ratio exceeds {MAX_DECOMPRESSION_RATIO}:1 \
             ({decoded} bytes from {packed})"
        )));
    }
    Ok(())
}

/// What a ZIP holding a decoded object turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ZipKind {
    /// A real `.pk3` (game content, or no inner `.pk3`): used as-is.
    Pk3,
    /// A wrapper around exactly one `.pk3` at this central-directory index.
    Wrapper { index: usize, name: String },
}

fn file_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

fn extension(name: &str) -> Option<String> {
    let (_, ext) = file_name(name).rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

fn has_extension(name: &str, list: &[&str]) -> bool {
    match extension(name) {
        Some(ext) => list.contains(&ext.as_str()),
        None => false,
    }
}

fn is_game_content(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let mut parts = lower.split(['/', '\\']).filter(|part| !part.is_empty());
    let first = parts.next().unwrap_or_default();
    let in_dir = parts.next().is_some() || lower.ends_with(['/', '\\']);
    let game_dir = in_dir && GAME_DIRS.contains(&first);
    game_dir || has_extension(&lower, &GAME_EXTENSIONS)
}

fn is_unsafe_entry_name(name: &str) -> bool {
    name.contains('\0')
        || name.contains(':')
        || name.starts_with(['/', '\\'])
        || name.split(['/', '\\']).any(|part| part == "..")
}

/// Why a ZIP wrapper entry is refused, if it is.
fn wrapper_entry_problem(
    name: &str,
    escapes: bool,
    symlink: bool,
    encrypted: bool,
) -> Option<String> {
    if escapes || is_unsafe_entry_name(name) {
        Some(format!("ZIP wrapper entry '{name}' escapes the archive"))
    } else if symlink {
        Some(format!("ZIP wrapper entry '{name}' is a symlink"))
    } else if encrypted {
        Some(format!("ZIP wrapper entry '{name}' is encrypted"))
    } else if has_extension(name, &ARCHIVE_EXTENSIONS) {
        Some(format!("ZIP wrapper holds a nested archive '{name}'"))
    } else {
        None
    }
}

/// Classifies the ZIP at `path`: game content (or no inner `.pk3`) means a real pak; otherwise
/// it must be a safe wrapper around exactly one `.pk3`.
fn classify_zip(path: &Path) -> Result<ZipKind, VfsError> {
    let zip_err = |source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    };
    let archive = ZipArchive::new(BufReader::new(File::open(path)?)).map_err(zip_err)?;
    let mut pk3s = Vec::new();
    let mut problem = None;
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(zip_err)?;
        let name = entry.name().map_err(zip_err)?.into_owned();
        if is_game_content(&name) {
            return Ok(ZipKind::Pk3);
        }
        if problem.is_none() {
            let escapes = entry.enclosed_name().is_none();
            problem = wrapper_entry_problem(&name, escapes, entry.is_symlink(), entry.encrypted());
        }
        if !entry.is_dir() && extension(&name).as_deref() == Some("pk3") {
            pk3s.push((i, name));
        }
    }
    if pk3s.is_empty() {
        return Ok(ZipKind::Pk3);
    }
    let reason = if archive.len() > MAX_WRAPPER_ENTRIES {
        Some(format!(
            "ZIP wrapper has {} entries (limit {MAX_WRAPPER_ENTRIES})",
            archive.len()
        ))
    } else if problem.is_some() {
        problem
    } else if pk3s.len() > 1 {
        Some(format!(
            "ZIP wrapper holds {} .pk3 files; expected exactly one",
            pk3s.len()
        ))
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(VfsError::CompressedObject(reason));
    }
    let (index, name) = pk3s.remove(0);
    Ok(ZipKind::Wrapper { index, name })
}

/// Extracts entry `index` (`name`) of the wrapper at `wrapper` into `out` with at most
/// `size_cap` decoded bytes and the ratio cap; returns its size and SHA-256.
fn extract_wrapped<F>(
    wrapper: &Path,
    index: usize,
    name: &str,
    out: &Path,
    size_cap: u64,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<(u64, String), VfsError>
where
    F: FnMut(u64),
{
    let zip_err = |source| VfsError::Zip {
        path: wrapper.to_path_buf(),
        source,
    };
    let mut archive = ZipArchive::new(BufReader::new(File::open(wrapper)?)).map_err(zip_err)?;
    let mut entry = archive.by_index(index).map_err(zip_err)?;
    let declared = entry.size();
    let packed = entry.compressed_size();
    if declared > size_cap {
        return Err(VfsError::DownloadTooLarge {
            received: declared,
            limit: size_cap,
        });
    }
    check_ratio(declared, packed)?;

    let mut writer = BufWriter::new(File::create(out)?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(VfsError::DownloadCancelled);
        }
        let n = match entry.read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(VfsError::CompressedObject(format!(
                    "cannot extract '{name}' from the ZIP wrapper: {err}"
                )));
            }
        };
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > size_cap {
            return Err(VfsError::DownloadTooLarge {
                received: written,
                limit: size_cap,
            });
        }
        check_ratio(written, packed)?;
        writer.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        on_progress(written);
    }
    writer.flush()?;
    if written != declared {
        return Err(VfsError::CompressedObject(format!(
            "ZIP wrapper entry '{name}' holds {written} bytes, but declares {declared}"
        )));
    }
    Ok((written, hex_lower(&hasher.finalize())))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sniffed {
    Gzip,
    Zstd,
    Xz,
    Zip,
    Unknown,
}

fn sniff(magic: &[u8]) -> Sniffed {
    if magic.starts_with(&GZIP_MAGIC) {
        Sniffed::Gzip
    } else if magic.starts_with(&ZSTD_MAGIC) {
        Sniffed::Zstd
    } else if magic.starts_with(&XZ_MAGIC) {
        Sniffed::Xz
    } else if magic.starts_with(&ZIP_MAGIC) || magic.starts_with(&ZIP_EMPTY_MAGIC) {
        Sniffed::Zip
    } else {
        Sniffed::Unknown
    }
}

/// Reads the first [`MAGIC_LEN`] bytes and returns them with a reader that replays them.
fn peek<'a>(mut reader: Box<dyn Read + 'a>) -> io::Result<(Vec<u8>, Box<dyn Read + 'a>)> {
    let mut magic = Vec::new();
    reader.by_ref().take(MAGIC_LEN).read_to_end(&mut magic)?;
    let replay: Box<dyn Read + 'a> = Box::new(Cursor::new(magic.clone()).chain(reader));
    Ok((magic, replay))
}

fn gzip_reader<'a>(source: Box<dyn Read + 'a>) -> Box<dyn Read + 'a> {
    Box::new(MultiGzDecoder::new(source))
}

fn zstd_reader<'a>(source: Box<dyn Read + 'a>) -> io::Result<Box<dyn Read + 'a>> {
    Ok(Box::new(ZstdReader::new(BufReader::new(source))?))
}

/// Counts bytes taken from the network and stops reading past `limit` (so a decoder that
/// consumes input without producing output cannot read forever).
struct CountingReader<R> {
    inner: R,
    count: Rc<Cell<u64>>,
    limit: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.count.get() > self.limit {
            return Err(io::Error::other("transfer size limit exceeded"));
        }
        let n = self.inner.read(buf)?;
        self.count.set(self.count.get().saturating_add(n as u64));
        Ok(n)
    }
}

/// Multi-frame zstd decoder (`ruzstd` decodes one frame per [`StreamingDecoder`]).
struct ZstdReader<R: BufRead> {
    decoder: Option<StreamingDecoder<R, FrameDecoder>>,
}

impl<R: BufRead> ZstdReader<R> {
    fn new(source: R) -> io::Result<Self> {
        Ok(Self {
            decoder: Some(zstd_frame(source)?),
        })
    }
}

fn zstd_frame<R: BufRead>(source: R) -> io::Result<StreamingDecoder<R, FrameDecoder>> {
    StreamingDecoder::new_with_max_window_size(source, MAX_ZSTD_WINDOW_BYTES).map_err(zstd_error)
}

fn zstd_error(err: FrameDecoderError) -> io::Error {
    let message = format!("invalid zstd frame: {err}");
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl<R: BufRead> Read for ZstdReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(decoder) = self.decoder.as_mut() else {
                return Ok(0);
            };
            let n = decoder.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            // Frame complete: continue with the next frame, if any.
            let Some(finished) = self.decoder.take() else {
                return Ok(0);
            };
            let mut source = finished.into_inner();
            if source.fill_buf()?.is_empty() {
                return Ok(0);
            }
            self.decoder = Some(zstd_frame(source)?);
        }
    }
}

#[cfg(test)]
mod tests {
    use ruzstd::encoding::compress_to_vec;

    use super::*;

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
}
