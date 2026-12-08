use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use ruzstd::encoding::{CompressionLevel, compress};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipWriter};

use crate::error::VfsError;
use crate::mirror::is_sha256_hex;
use crate::zip_guard::open_guarded_zip;

/// Fixed chunk size for streaming multi-frame zstd encoding (512 KiB).
///
/// Each chunk is compressed independently as a zstd frame and written immediately so large `.pk3`
/// archives never buffer the full uncompressed payload in memory. Standard zstd decoders and
/// [`super::unwrap::ZstdReader`] decode sequential frames transparently, and fixed boundaries
/// keep output byte-for-byte deterministic.
pub(super) const ZSTD_ENCODE_CHUNK_BYTES: usize = 512 * 1024;

/// Minimum `.pk3` size before [`probe_pk3_compressibility`] attempts to skip full compression.
const PROBE_MIN_BYTES: u64 = 16 * 1024;

/// Total stored-entry bytes sampled by the fast compressibility probe (256 KiB).
const PROBE_SAMPLE_BYTES: u64 = 256 * 1024;

/// Per-entry sampling cap when probing multiple stored entries (64 KiB).
const PROBE_PER_ENTRY_BYTES: u64 = 64 * 1024;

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
pub fn probe_pk3_compressibility(source: &Path, min_saving_percent: u64) -> Result<bool, VfsError> {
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
    let mut archive = open_guarded_zip(BufReader::new(file), source)?;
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
