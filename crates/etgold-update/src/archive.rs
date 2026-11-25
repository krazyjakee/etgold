//! The release archives, read in memory with hard limits (adapted from `w2-update`): a gzipped
//! ustar/GNU tar (`etgold-linux-*.tgz`) and a stored or deflated zip (`etgold-windows-*.zip`,
//! `etgold-macos-*.zip`). Only what the release workflow writes is accepted: regular files and
//! folders under relative paths. Links, devices, `..`, absolute or drive paths, encrypted
//! entries and duplicates are refused.
use flate2::read::GzDecoder;
use std::collections::HashSet;
use std::io::Read;

/// The largest accepted download (releases are well under 100 MB).
pub const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
/// The most bytes an archive may unpack to.
pub const MAX_UNPACKED_BYTES: u64 = 1024 * 1024 * 1024;
/// The most files an archive may hold.
pub const MAX_ENTRIES: usize = 4096;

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

fn bounded_read(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| malformed("bad compression or a bad checksum"))?;
    if bytes.len() as u64 > limit {
        return Err(malformed("too large"));
    }
    Ok(bytes)
}

/// Collects entries while enforcing the entry, size and uniqueness limits.
struct Collector<'a> {
    limits: &'a Limits,
    entries: Vec<Entry>,
    seen: HashSet<String>,
    unpacked: u64,
}

impl<'a> Collector<'a> {
    fn new(limits: &'a Limits) -> Self {
        Self {
            limits,
            entries: Vec::new(),
            seen: HashSet::new(),
            unpacked: 0,
        }
    }

    /// Account for `size` bytes before they are decompressed.
    fn reserve(&mut self, size: u64) -> Result<(), String> {
        if self.entries.len() >= self.limits.max_entries {
            return Err(malformed("too many files"));
        }
        self.unpacked = self.unpacked.saturating_add(size);
        if self.unpacked > self.limits.max_unpacked_bytes {
            return Err(malformed("too large"));
        }
        Ok(())
    }

    fn push(&mut self, path: String, mode: u32, data: Vec<u8>) -> Result<(), String> {
        check_path(&path)?;
        if !self.seen.insert(path.clone()) {
            return Err(malformed("a duplicated path"));
        }
        self.entries.push(Entry { path, mode, data });
        Ok(())
    }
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

/// Read a `.tgz`.
pub(crate) fn tar_gz(bytes: &[u8], limits: &Limits) -> Result<Vec<Entry>, String> {
    // The tar stream itself (headers and padding included) is bounded by the unpacked limit.
    let tar = bounded_read(GzDecoder::new(bytes), limits.max_unpacked_bytes)?;
    let mut collector = Collector::new(limits);
    let mut next_name: Option<String> = None;
    let mut offset = 0;
    while offset + 512 <= tar.len() {
        let header = &tar[offset..offset + 512];
        if header.iter().all(|byte| *byte == 0) {
            return Ok(collector.entries);
        }
        // "ustar\0" (POSIX) or "ustar " (GNU).
        if &header[257..262] != b"ustar" {
            return Err(malformed("not a ustar tar"));
        }
        let size = usize::try_from(octal(&header[124..136])?)
            .map_err(|_| malformed("a bad tar size"))?;
        let data_start = offset + 512;
        let data_end = data_start
            .checked_add(size)
            .filter(|end| *end <= tar.len())
            .ok_or_else(|| malformed("a truncated tar"))?;
        let data = &tar[data_start..data_end];
        let kind = header[156];
        match kind {
            // GNU long name for the next entry.
            b'L' => next_name = Some(text(data)?.to_owned()),
            // pax extended header for the next entry.
            b'x' => {
                if let Some(path) = pax_path(data)? {
                    next_name = Some(path);
                }
            }
            // pax global header: nothing ETGold needs.
            b'g' => {}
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
                } else {
                    collector.reserve(size as u64)?;
                    let mode = octal(&header[100..108])? as u32 & 0o777;
                    let mode = if mode == 0 { 0o644 } else { mode };
                    collector.push(path, mode, data.to_vec())?;
                }
            }
            b'1' | b'2' => return Err(malformed("a link")),
            _ => return Err(malformed("an unsupported tar entry")),
        }
        offset = data_start + size.div_ceil(512) * 512;
    }
    Err(malformed("a tar without its end"))
}

/// Read a `.zip`.
pub(crate) fn zip(bytes: &[u8], limits: &Limits) -> Result<Vec<Entry>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|error| malformed(&format!("not a zip ({error})")))?;
    if archive.len() > limits.max_entries {
        return Err(malformed("too many files"));
    }
    let mut collector = Collector::new(limits);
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
        check_path(&name)?;
        let size = file.size();
        collector.reserve(size)?;
        let data = bounded_read(&mut file, size)?;
        if data.len() as u64 != size {
            return Err(malformed("a file of the wrong size"));
        }
        let mode = file.unix_mode().map_or(0, |mode| mode & 0o777);
        let mode = if mode == 0 { 0o644 } else { mode };
        collector.push(name, mode, data)?;
    }
    Ok(collector.entries)
}
