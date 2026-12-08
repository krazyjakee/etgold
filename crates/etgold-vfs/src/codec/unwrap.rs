use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::read::MultiGzDecoder;
use ruzstd::decoding::errors::FrameDecoderError;
use ruzstd::decoding::{FrameDecoder, StreamingDecoder};
use sha2::{Digest, Sha256};

use crate::download::hex_lower;
use crate::error::VfsError;
use crate::zip_guard::open_guarded_zip;

use super::{
    MAX_DECOMPRESSION_RATIO, MAX_WRAPPER_ENTRIES, MAX_WRAPPER_OVERHEAD_BYTES, RATIO_GRACE_BYTES,
};

/// Largest zstd window accepted from a mirror (regular `zstd` levels stay far below this).
const MAX_ZSTD_WINDOW_BYTES: u64 = 32 * 1024 * 1024;

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
pub(super) const XZ_MAGIC: [u8; 6] = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00];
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

    /// Maps a read error: cancellation, transfer limit, corrupt compressed layer, or plain I/O.
    fn fail(&self, err: io::Error, layers: &[&'static str], cancel: &AtomicBool) -> VfsError {
        if cancel.load(Ordering::Relaxed) {
            return VfsError::DownloadCancelled;
        }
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
    cancel: &'a AtomicBool,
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
        cancel,
    });
    if http == HttpCoding::Zstd {
        layers.push("zstd (Content-Encoding)");
        source = zstd_reader(source).map_err(|e| limits.fail(e, &layers, cancel))?;
    }
    let (magic, source) = peek(source).map_err(|e| limits.fail(e, &layers, cancel))?;
    let outer = sniff(&magic);
    let mut decoded = match outer {
        Sniffed::Gzip => {
            layers.push("gzip");
            gzip_reader(source)
        }
        Sniffed::Zstd => {
            layers.push("zstd");
            zstd_reader(source).map_err(|e| limits.fail(e, &layers, cancel))?
        }
        Sniffed::Xz => {
            return Err(VfsError::UnsupportedEncoding(
                "xz (this build has no xz decoder)".to_owned(),
            ));
        }
        Sniffed::Zip | Sniffed::Unknown => source,
    };
    let (magic, rest) = peek(decoded).map_err(|e| limits.fail(e, &layers, cancel))?;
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

    if fs::symlink_metadata(out_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(VfsError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to write through symlink",
        )));
    }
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
            Err(err) => return Err(limits.fail(err, &layers, cancel)),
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

pub(crate) fn check_ratio(decoded: u64, packed: u64) -> Result<(), VfsError> {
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

pub(super) fn is_game_content(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let mut parts = lower.split(['/', '\\']).filter(|part| !part.is_empty());
    let first = parts.next().unwrap_or_default();
    let in_dir = parts.next().is_some() || lower.ends_with(['/', '\\']);
    let game_dir = in_dir && GAME_DIRS.contains(&first);
    game_dir || has_extension(&lower, &GAME_EXTENSIONS)
}

pub(super) fn is_unsafe_entry_name(name: &str) -> bool {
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
    let archive = open_guarded_zip(BufReader::new(File::open(path)?), path)?;
    if archive.len() > crate::vfs::MAX_PK3_ENTRIES {
        return Err(VfsError::CorruptArchive {
            path: path.to_path_buf(),
            reason: format!(
                "archive has {} entries (limit {})",
                archive.len(),
                crate::vfs::MAX_PK3_ENTRIES
            ),
        });
    }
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
        if !entry.is_dir() && extension(&name).as_deref() == Some("pk3") && pk3s.len() < 2 {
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
    let mut archive = open_guarded_zip(BufReader::new(File::open(wrapper)?), wrapper)?;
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

    if fs::symlink_metadata(out).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(VfsError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to extract wrapper through symlink",
        )));
    }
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
pub(super) enum Sniffed {
    Gzip,
    Zstd,
    Xz,
    Zip,
    Unknown,
}

pub(super) fn sniff(magic: &[u8]) -> Sniffed {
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

/// Counts bytes taken from the network and stops reading past `limit` or on cancellation (so a
/// decoder that consumes input without producing output cannot spin forever).
struct CountingReader<'a, R> {
    inner: R,
    count: Rc<Cell<u64>>,
    limit: u64,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for CountingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("download cancelled"));
        }
        if self.count.get() > self.limit {
            return Err(io::Error::other("transfer size limit exceeded"));
        }
        let n = self.inner.read(buf)?;
        self.count.set(self.count.get().saturating_add(n as u64));
        Ok(n)
    }
}

/// Maximum total zstd frames accepted in a single stream (bounds empty-frame CPU spin).
const MAX_ZSTD_FRAMES: usize = 4_096;

/// Maximum consecutive empty zstd frames accepted without producing output.
const MAX_EMPTY_ZSTD_FRAMES: usize = 64;

/// Multi-frame zstd decoder (`ruzstd` decodes one frame per [`StreamingDecoder`]).
pub(super) struct ZstdReader<R: BufRead> {
    decoder: Option<StreamingDecoder<R, FrameDecoder>>,
    frames: usize,
    empty_run: usize,
}

impl<R: BufRead> ZstdReader<R> {
    pub(super) fn new(source: R) -> io::Result<Self> {
        Ok(Self {
            decoder: Some(zstd_frame(source)?),
            frames: 1,
            empty_run: 0,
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
                self.empty_run = 0;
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
            self.frames += 1;
            self.empty_run += 1;
            if self.frames > MAX_ZSTD_FRAMES || self.empty_run > MAX_EMPTY_ZSTD_FRAMES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many zstd frames in stream",
                ));
            }
            self.decoder = Some(zstd_frame(source)?);
        }
    }
}
