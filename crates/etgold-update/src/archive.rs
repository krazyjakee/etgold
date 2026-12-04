//! The release archives, streamed with hard limits (adapted from `w2-update`): a gzipped
//! ustar/GNU tar (`etgold-linux-*.tgz`) and a stored or deflated zip (`etgold-windows-*.zip`,
//! `etgold-macos-*.zip`). Only what the release workflow writes is accepted: regular files and
//! folders under relative paths. Links, devices, `..`, absolute or drive paths, encrypted
//! entries and duplicates are refused.
use flate2::read::GzDecoder;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::Path;

/// The largest accepted download (releases are well under 100 MB).
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// The most bytes an archive may unpack to.
pub const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
/// The most files an archive may hold.
pub const MAX_ENTRIES: usize = 4096;
/// Maximum bytes accepted for a single GNU long-name (`L`) or pax (`x`) metadata record.
const MAX_TAR_META_BYTES: u64 = 64 * 1024;
/// Stream copy buffer size used during archive extraction (64 KiB).
const EXTRACT_BUF_BYTES: usize = 64 * 1024;

/// Download and extraction bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_archive_bytes: u64,
    pub max_unpacked_bytes: u64,
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_archive_bytes: MAX_ARCHIVE_BYTES,
            max_unpacked_bytes: MAX_UNPACKED_BYTES,
            max_entries: MAX_ENTRIES,
        }
    }
}

/// One file from an archive. Folders are implied by paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative, `/`-separated.
    pub path: String,
    /// Unix permission bits; `0o644` when the archive records none.
    pub mode: u32,
    pub data: Vec<u8>,
}

/// Metadata for one file stream-extracted to a staging directory on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StagedEntry {
    /// Relative, `/`-separated (validated by [`check_path`]).
    pub path: String,
    /// Unix permission bits; `0o644` when the archive records none.
    pub mode: u32,
    /// Unpacked byte length on disk.
    pub size: u64,
}

fn malformed(what: &str) -> String {
    format!("The downloaded archive is malformed: {what}.")
}

/// A relative `/`-separated path with no `.`, `..`, empty, drive or backslash components.
pub(crate) fn check_path(path: &str) -> Result<(), String> {
    let valid = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    if valid {
        Ok(())
    } else {
        Err(malformed("an unsafe path"))
    }
}

/// Enforces entry-count, unpacked-size, path-safety, and uniqueness limits across an archive.
struct Tracker<'a> {
    limits: &'a Limits,
    count: usize,
    seen: HashSet<String>,
    unpacked: u64,
}

impl<'a> Tracker<'a> {
    fn new(limits: &'a Limits) -> Self {
        Self {
            limits,
            count: 0,
            seen: HashSet::new(),
            unpacked: 0,
        }
    }

    fn accept(&mut self, path: &str, size: u64) -> Result<(), String> {
        check_path(path)?;
        if self.count >= self.limits.max_entries {
            return Err(malformed("too many files"));
        }
        self.unpacked = self.unpacked.saturating_add(size);
        if self.unpacked > self.limits.max_unpacked_bytes {
            return Err(malformed("too large"));
        }
        if !self.seen.insert(path.to_owned()) {
            return Err(malformed("a duplicated path"));
        }
        self.count += 1;
        Ok(())
    }
}

/// Destination for streamed archive entries (either in-memory [`Entry`]s or disk files).
trait EntrySink {
    fn receive_tar<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        tar: &mut LimitedTarReader<R>,
        buf: &mut [u8],
    ) -> Result<(), String>;

    fn receive_zip<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        reader: &mut R,
        buf: &mut [u8],
    ) -> Result<(), String>;
}

struct MemorySink {
    entries: Vec<Entry>,
}

impl EntrySink for MemorySink {
    fn receive_tar<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        tar: &mut LimitedTarReader<R>,
        buf: &mut [u8],
    ) -> Result<(), String> {
        let cap = usize::try_from(size)
            .unwrap_or(0)
            .min(4 * 1024 * 1024);
        let mut data = Vec::with_capacity(cap);
        tar.copy_exact(size, &mut data, buf, |error| {
            format!("Could not buffer update entry: {error}")
        })?;
        self.entries.push(Entry { path, mode, data });
        Ok(())
    }

    fn receive_zip<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        reader: &mut R,
        buf: &mut [u8],
    ) -> Result<(), String> {
        let cap = usize::try_from(size)
            .unwrap_or(0)
            .min(4 * 1024 * 1024);
        let mut data = Vec::with_capacity(cap);
        copy_zip_exact(reader, size, &mut data, buf, |error| {
            format!("Could not buffer update entry: {error}")
        })?;
        self.entries.push(Entry { path, mode, data });
        Ok(())
    }
}

struct DiskSink<'a> {
    root: &'a Path,
    entries: Vec<StagedEntry>,
}

impl DiskSink<'_> {
    fn open_dest(&self, path: &str) -> Result<(std::path::PathBuf, BufWriter<fs::File>), String> {
        let dest = self.root.join(path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(|error| format!("Could not write {}: {error}", dest.display()))?;
        Ok((dest, BufWriter::with_capacity(EXTRACT_BUF_BYTES, file)))
    }

    fn finish_dest(
        &mut self,
        dest: &Path,
        mut writer: BufWriter<fs::File>,
        path: String,
        mode: u32,
        size: u64,
    ) -> Result<(), String> {
        writer
            .flush()
            .map_err(|error| format!("Could not flush {}: {error}", dest.display()))?;
        drop(writer);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dest, fs::Permissions::from_mode(mode)).map_err(|error| {
                format!("Could not set permissions on {}: {error}", dest.display())
            })?;
        }
        self.entries.push(StagedEntry { path, mode, size });
        Ok(())
    }
}

impl EntrySink for DiskSink<'_> {
    fn receive_tar<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        tar: &mut LimitedTarReader<R>,
        buf: &mut [u8],
    ) -> Result<(), String> {
        let (dest, mut writer) = self.open_dest(&path)?;
        tar.copy_exact(size, &mut writer, buf, |error| {
            format!("Could not write {}: {error}", dest.display())
        })?;
        self.finish_dest(&dest, writer, path, mode, size)
    }

    fn receive_zip<R: Read>(
        &mut self,
        path: String,
        mode: u32,
        size: u64,
        reader: &mut R,
        buf: &mut [u8],
    ) -> Result<(), String> {
        let (dest, mut writer) = self.open_dest(&path)?;
        copy_zip_exact(reader, size, &mut writer, buf, |error| {
            format!("Could not write {}: {error}", dest.display())
        })?;
        self.finish_dest(&dest, writer, path, mode, size)
    }
}

/// Streaming reader over a decompressed tar stream that enforces a hard cap on total unpacked
/// tar bytes (headers, metadata, file payloads, and padding included).
struct LimitedTarReader<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R: Read> LimitedTarReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            read: 0,
            limit,
        }
    }

    fn read_header(&mut self, buf: &mut [u8; 512]) -> Result<bool, String> {
        let mut filled = 0;
        while filled < buf.len() {
            let n = match self.inner.read(&mut buf[filled..]) {
                Ok(0) => {
                    return if filled == 0 {
                        Ok(false)
                    } else {
                        Err(malformed("a truncated tar"))
                    };
                }
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(malformed("bad compression or a bad checksum")),
            };
            self.read = self.read.saturating_add(n as u64);
            if self.read > self.limit {
                return Err(malformed("too large"));
            }
            filled += n;
        }
        Ok(true)
    }

    fn copy_exact<W: Write>(
        &mut self,
        mut size: u64,
        writer: &mut W,
        buf: &mut [u8],
        map_write_err: impl Fn(io::Error) -> String,
    ) -> Result<(), String> {
        if self.read.saturating_add(size) > self.limit {
            return Err(malformed("too large"));
        }
        while size > 0 {
            let want = size.min(buf.len() as u64) as usize;
            let n = match self.inner.read(&mut buf[..want]) {
                Ok(0) => return Err(malformed("a truncated tar")),
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(malformed("bad compression or a bad checksum")),
            };
            self.read = self.read.saturating_add(n as u64);
            if self.read > self.limit {
                return Err(malformed("too large"));
            }
            writer.write_all(&buf[..n]).map_err(&map_write_err)?;
            size -= n as u64;
        }
        Ok(())
    }

    fn read_meta(&mut self, size: u64, buf: &mut [u8]) -> Result<Vec<u8>, String> {
        if size > MAX_TAR_META_BYTES {
            return Err(malformed("too large"));
        }
        let mut data = Vec::with_capacity(size as usize);
        self.copy_exact(size, &mut data, buf, |error| error.to_string())?;
        Ok(data)
    }

    fn skip_exact(&mut self, size: u64, buf: &mut [u8]) -> Result<(), String> {
        self.copy_exact(size, &mut io::sink(), buf, |error| error.to_string())
    }

    /// Drains any trailing zero blocks so `GzDecoder` validates the gzip CRC32/length trailer.
    fn verify_gzip_end(&mut self, buf: &mut [u8]) -> Result<(), String> {
        loop {
            let n = match self.inner.read(buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(malformed("bad compression or a bad checksum")),
            };
            self.read = self.read.saturating_add(n as u64);
            if self.read > self.limit {
                return Err(malformed("too large"));
            }
        }
    }
}

fn copy_zip_exact<R: Read, W: Write>(
    reader: &mut R,
    expected: u64,
    writer: &mut W,
    buf: &mut [u8],
    map_write_err: impl Fn(io::Error) -> String,
) -> Result<(), String> {
    let mut copied = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(malformed("bad compression or a bad checksum")),
        };
        copied = copied.saturating_add(n as u64);
        if copied > expected {
            return Err(malformed("too large"));
        }
        writer.write_all(&buf[..n]).map_err(&map_write_err)?;
    }
    if copied != expected {
        return Err(malformed("a file of the wrong size"));
    }
    Ok(())
}

fn octal(field: &[u8]) -> Result<u64, String> {
    let text = field
        .iter()
        .skip_while(|byte| **byte == b' ')
        .take_while(|byte| **byte != 0 && **byte != b' ')
        .map(|byte| *byte as char)
        .collect::<String>();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(&text, 8).map_err(|_| malformed("a bad tar number"))
}

fn text(field: &[u8]) -> Result<&str, String> {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    std::str::from_utf8(&field[..end]).map_err(|_| malformed("a non-UTF-8 name"))
}

/// The `path=` record of a pax extended header, if any.
fn pax_path(mut data: &[u8]) -> Result<Option<String>, String> {
    let bad = || malformed("a bad pax header");
    let mut path = None;
    while !data.is_empty() {
        let space = data.iter().position(|byte| *byte == b' ').ok_or_else(bad)?;
        let length: usize = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|digits| digits.parse().ok())
            .ok_or_else(bad)?;
        if length <= space + 1 || length > data.len() {
            return Err(bad());
        }
        let record = data[space + 1..length]
            .strip_suffix(b"\n")
            .ok_or_else(bad)?;
        if let Some(value) = record.strip_prefix(b"path=") {
            let value = std::str::from_utf8(value).map_err(|_| bad())?;
            path = Some(value.to_owned());
        }
        data = &data[length..];
    }
    Ok(path)
}

fn stream_tar_gz<R: Read, S: EntrySink>(
    reader: R,
    limits: &Limits,
    sink: &mut S,
) -> Result<(), String> {
    // The tar stream itself (headers and padding included) is bounded by the unpacked limit.
    let mut tar = LimitedTarReader::new(GzDecoder::new(reader), limits.max_unpacked_bytes);
    let mut tracker = Tracker::new(limits);
    let mut next_name: Option<String> = None;
    let mut header = [0u8; 512];
    let mut copy_buf = vec![0u8; EXTRACT_BUF_BYTES];

    loop {
        if !tar.read_header(&mut header)? {
            return Err(malformed("a tar without its end"));
        }
        if header.iter().all(|byte| *byte == 0) {
            tar.verify_gzip_end(&mut copy_buf)?;
            return Ok(());
        }
        // "ustar\0" (POSIX) or "ustar " (GNU).
        if &header[257..262] != b"ustar" {
            return Err(malformed("not a ustar tar"));
        }
        let size = octal(&header[124..136])?;
        let pad = (512 - (size % 512)) % 512;
        let kind = header[156];
        match kind {
            // GNU long name for the next entry.
            b'L' => {
                let data = tar.read_meta(size, &mut copy_buf)?;
                next_name = Some(text(&data)?.to_owned());
                tar.skip_exact(pad, &mut copy_buf)?;
            }
            // pax extended header for the next entry.
            b'x' => {
                let data = tar.read_meta(size, &mut copy_buf)?;
                if let Some(path) = pax_path(&data)? {
                    next_name = Some(path);
                }
                tar.skip_exact(pad, &mut copy_buf)?;
            }
            // pax global header: nothing ETGold needs.
            b'g' => {
                tar.skip_exact(size, &mut copy_buf)?;
                tar.skip_exact(pad, &mut copy_buf)?;
            }
            b'0' | 0 | b'7' | b'5' => {
                let path = match next_name.take() {
                    Some(path) => path,
                    None => {
                        let prefix = text(&header[345..500])?;
                        let name = text(&header[0..100])?;
                        if prefix.is_empty() {
                            name.to_owned()
                        } else {
                            format!("{prefix}/{name}")
                        }
                    }
                };
                if kind == b'5' {
                    check_path(path.trim_end_matches('/'))?;
                    if size > 0 {
                        tar.skip_exact(size, &mut copy_buf)?;
                        tar.skip_exact(pad, &mut copy_buf)?;
                    }
                } else {
                    tracker.accept(&path, size)?;
                    let mode = octal(&header[100..108])? as u32 & 0o777;
                    let mode = if mode == 0 { 0o644 } else { mode };
                    sink.receive_tar(path, mode, size, &mut tar, &mut copy_buf)?;
                    tar.skip_exact(pad, &mut copy_buf)?;
                }
            }
            b'1' | b'2' => return Err(malformed("a link")),
            _ => return Err(malformed("an unsupported tar entry")),
        }
    }
}

fn stream_zip<R: Read + Seek, S: EntrySink>(
    reader: R,
    limits: &Limits,
    sink: &mut S,
) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|error| malformed(&format!("not a zip ({error})")))?;
    if archive.len() > limits.max_entries {
        return Err(malformed("too many files"));
    }
    let mut tracker = Tracker::new(limits);
    let mut copy_buf = vec![0u8; EXTRACT_BUF_BYTES];
    for index in 0..archive.len() {
        let mut file = archive
            .by_index(index)
            .map_err(|error| malformed(&format!("an unreadable entry ({error})")))?;
        let name = file
            .name()
            .map_err(|_| malformed("a non-UTF-8 name"))?
            .into_owned();
        // Finder / ditto resource-fork shadows are never part of the app.
        if name.starts_with("__MACOSX/") {
            continue;
        }
        if file.encrypted() {
            return Err(malformed("an encrypted file"));
        }
        if file.is_symlink() {
            return Err(malformed("a link"));
        }
        if file.is_dir() {
            check_path(name.trim_end_matches('/'))?;
            continue;
        }
        let size = file.size();
        tracker.accept(&name, size)?;
        let mode = file.unix_mode().map_or(0, |mode| mode & 0o777);
        let mode = if mode == 0 { 0o644 } else { mode };
        sink.receive_zip(name, mode, size, &mut file, &mut copy_buf)?;
    }
    Ok(())
}

/// Read a `.tgz` from a byte slice into memory (streaming the gzip layer).
#[cfg(test)]
pub(crate) fn tar_gz(bytes: &[u8], limits: &Limits) -> Result<Vec<Entry>, String> {
    tar_gz_reader(io::Cursor::new(bytes), limits)
}

/// Stream-read a `.tgz` from `reader` into memory without buffering the uncompressed tar stream.
pub(crate) fn tar_gz_reader<R: Read>(reader: R, limits: &Limits) -> Result<Vec<Entry>, String> {
    let mut sink = MemorySink {
        entries: Vec::new(),
    };
    stream_tar_gz(reader, limits, &mut sink)?;
    Ok(sink.entries)
}

/// Stream-extract a `.tgz` from `reader` directly to `dest` on disk.
pub(crate) fn extract_tar_gz_to_dir<R: Read>(
    reader: R,
    dest: &Path,
    limits: &Limits,
) -> Result<Vec<StagedEntry>, String> {
    let mut sink = DiskSink {
        root: dest,
        entries: Vec::new(),
    };
    stream_tar_gz(reader, limits, &mut sink)?;
    Ok(sink.entries)
}

/// Read a `.zip` from a byte slice into memory.
#[cfg(test)]
pub(crate) fn zip(bytes: &[u8], limits: &Limits) -> Result<Vec<Entry>, String> {
    zip_reader(io::Cursor::new(bytes), limits)
}

/// Stream-read a `.zip` from `reader` into memory.
pub(crate) fn zip_reader<R: Read + Seek>(reader: R, limits: &Limits) -> Result<Vec<Entry>, String> {
    let mut sink = MemorySink {
        entries: Vec::new(),
    };
    stream_zip(reader, limits, &mut sink)?;
    Ok(sink.entries)
}

/// Stream-extract a `.zip` from `reader` directly to `dest` on disk.
pub(crate) fn extract_zip_to_dir<R: Read + Seek>(
    reader: R,
    dest: &Path,
    limits: &Limits,
) -> Result<Vec<StagedEntry>, String> {
    let mut sink = DiskSink {
        root: dest,
        entries: Vec::new(),
    };
    stream_zip(reader, limits, &mut sink)?;
    Ok(sink.entries)
}
