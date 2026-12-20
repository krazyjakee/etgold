//! PK3 central directory indexing, bounded entry reads, and id Tech 3 archive checksums.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use zip::ZipArchive;

use crate::checksum::{com_block_checksum, compute_pak_checksums_from_bytes};
use crate::error::VfsError;
use crate::path::normalize_vfs_path;
use crate::pure::PakInfo;
use crate::zip_guard::open_guarded_zip;

use super::LayerTier;

/// Maximum decompressed size of a single `.pk3` entry (256 MiB).
///
/// Archives may come from untrusted autodownloads, so both the declared central-directory size
/// and the actual decompressed stream are bounded to defuse forged sizes and ZIP bombs.
pub const MAX_PK3_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Initial buffer reservation cap for a `.pk3` entry read (32 MiB); covers typical BSP / `.egw`
/// / `.glb` payloads in one allocation while bounding upfront reservations against forged headers.
const PK3_ENTRY_INITIAL_CAPACITY: u64 = 32 * 1024 * 1024;

/// Maximum number of open `.pk3` archive handles retained simultaneously in [`ArchivePool`].
///
/// Kept well below macOS's default 256-FD soft limit so hundreds of quarantined `dlcache`
/// archives (or large manual pak collections) never exhaust process file descriptors.
pub(super) const MAX_OPEN_PK3_HANDLES: usize = 64;

/// Inline read-ahead buffer size for [`PositionalFileReader`] (2 KiB inline array per reader:
/// eliminates per-entry heap allocations during ZIP local-header parsing while keeping total
/// memory across 64 pooled archive handles at 128 KiB).
const POSITIONAL_READ_BUF_SIZE: usize = 2048;

static NEXT_PK3_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(unix)]
fn file_read_at(file: &File, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    loop {
        match file.read_at(dst, offset) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            res => return res,
        }
    }
}

#[cfg(windows)]
fn file_read_at(file: &File, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(dst, offset)
}

/// Cloneable, independent-cursor reader over a shared OS [`File`] (`Arc<File>`) using positional
/// reads (`pread` via `FileExt::read_at` on Unix, `FileExt::seek_read` on Windows).
///
/// Cloning shares the single underlying OS file descriptor (zero extra FDs) and uses a compact
/// inline 2 KiB read-ahead buffer so concurrent `.pk3` entry reads parse ZIP local headers with
/// zero heap allocation and zero locking.
pub(super) struct PositionalFileReader {
    file: Arc<File>,
    len: u64,
    pos: u64,
    buf_start: u64,
    buf_valid: usize,
    buf: [u8; POSITIONAL_READ_BUF_SIZE],
}

impl std::fmt::Debug for PositionalFileReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PositionalFileReader")
            .field("len", &self.len)
            .field("pos", &self.pos)
            .field("buf_valid", &self.buf_valid)
            .finish()
    }
}

impl PositionalFileReader {
    pub(super) fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            file: Arc::new(file),
            len,
            pos: 0,
            buf_start: 0,
            buf_valid: 0,
            buf: [0u8; POSITIONAL_READ_BUF_SIZE],
        })
    }
}

impl Clone for PositionalFileReader {
    fn clone(&self) -> Self {
        Self {
            file: Arc::clone(&self.file),
            len: self.len,
            pos: 0,
            buf_start: 0,
            buf_valid: 0,
            buf: [0u8; POSITIONAL_READ_BUF_SIZE],
        }
    }
}

impl Read for PositionalFileReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        if self.buf_valid > 0 {
            let buf_end = self.buf_start.saturating_add(self.buf_valid as u64);
            if self.pos >= self.buf_start && self.pos < buf_end {
                let start = (self.pos - self.buf_start) as usize;
                let avail = self.buf_valid - start;
                let n = avail.min(out.len());
                out[..n].copy_from_slice(&self.buf[start..start + n]);
                self.pos = self.pos.saturating_add(n as u64);
                return Ok(n);
            }
        }
        if out.len() >= POSITIONAL_READ_BUF_SIZE {
            let n = file_read_at(&self.file, self.pos, out)?;
            self.pos = self.pos.saturating_add(n as u64);
            return Ok(n);
        }
        let n = file_read_at(&self.file, self.pos, &mut self.buf)?;
        self.buf_start = self.pos;
        self.buf_valid = n;
        if n == 0 {
            return Ok(0);
        }
        let take = n.min(out.len());
        out[..take].copy_from_slice(&self.buf[..take]);
        self.pos = self.pos.saturating_add(take as u64);
        Ok(take)
    }
}

impl Seek for PositionalFileReader {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let next = match style {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
        };
        let Some(pos) = next else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            ));
        };
        self.pos = pos;
        Ok(pos)
    }
}

pub(super) type Pk3ZipArchive = ZipArchive<PositionalFileReader>;

pub(super) struct Pk3Layer {
    /// Unique monotonic identifier used as key in [`ArchivePool`] (stable across layer sorts).
    pub(super) id: u64,
    pub(super) tier: LayerTier,
    pub(super) sort_name: String,
    pub(super) info: PakInfo,
    /// `true` when loaded from a quarantined `<homepath>/<mod>/dlcache/` folder.
    ///
    /// Quarantined archives are indexed (so checksum matching / autodownload deduplication sees
    /// them), but remain inactive in unpure / menu sessions unless explicitly activated by a
    /// server's pak manifest or a matching local map scope.
    pub(super) quarantined: bool,
    /// `true` when this archive ships at least one `maps/<name>.bsp` or `maps/<name>.egw`, is not
    /// one of the stock W:ET base paks (`etmain/pak0..pak2`, `etmain/mp_bin`), and does not ship a
    /// root-level game/UI module (`cgame`, `ui`, `qagame`).
    pub(super) is_custom_map_pak: bool,
    /// `true` for the four non-quarantined stock base W:ET archives in `etmain/`
    /// (`pak0..pak2`, `mp_bin`).
    pub(super) is_stock_base_pak: bool,
    /// `true` for client-managed PK3 packs mounted via `mount_with_home_etmain_paks`
    /// (e.g. ETGold's optional HD texture pack), never game mods. Only their image entries are
    /// indexed (see [`is_overlay_image_entry`]), which is what lets them stay active as a
    /// cosmetic overlay on `sv_pure 1` servers.
    pub(super) is_client_managed: bool,
    /// `true` when this archive ships at least one `scripts/*.shader` script file.
    pub(super) has_shader_scripts: bool,
    /// Contiguous little-endian CRC32 bytes of all non-empty file entries in archive order.
    pub(super) crc_bytes: Vec<u8>,
    /// Case-insensitive normalized VFS path (interned as `Arc<str>`) -> archive entry index.
    pub(super) entries: HashMap<Arc<str>, usize>,
}

impl Pk3Layer {
    /// Returns `true` if this archive contains the normalized map path (`"maps/<stem>.bsp"` or
    /// its ETGold World counterpart `"maps/<stem>.egw"`).
    #[inline]
    pub(super) fn has_map(&self, norm_map_bsp: &str) -> bool {
        if self.entries.contains_key(norm_map_bsp) {
            return true;
        }
        if let Some(prefix) = norm_map_bsp.strip_suffix(".bsp") {
            let egw = format!("{prefix}.egw");
            return self.entries.contains_key(egw.as_str());
        }
        false
    }

    /// Returns `true` if this archive belongs to base `etmain` stock or client-managed assets
    /// (excluding game mods, quarantined `dlcache` paks, and third-party/server `etmain` paks).
    #[inline]
    pub(super) fn is_base_game_layer(&self) -> bool {
        !self.quarantined
            && self.tier.is_etmain()
            && (self.is_stock_base_pak || self.is_client_managed)
    }
}

impl std::fmt::Debug for Pk3Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pk3Layer")
            .field("tier", &self.tier)
            .field("info", &self.info)
            .field("quarantined", &self.quarantined)
            .field("is_custom_map_pak", &self.is_custom_map_pak)
            .field("indexed_entries", &self.entries.len())
            .finish()
    }
}

/// Returns `true` for the four stock base W:ET archives in `etmain/` (`pak0..pak2`, `mp_bin`),
/// which supply core shared assets and must never be excluded as custom map paks.
fn is_stock_id_pak(game_dir: &str, pak_name: &str) -> bool {
    game_dir.eq_ignore_ascii_case("etmain")
        && matches!(
            pak_name.to_ascii_lowercase().as_str(),
            "pak0" | "pak1" | "pak2" | "mp_bin"
        )
}

/// Returns `true` if `normalized_entry` is a direct `maps/<stem>.bsp` or `maps/<stem>.egw` map
/// file.
#[inline]
fn is_direct_map_file(normalized_entry: &str) -> bool {
    normalized_entry.strip_prefix("maps/").is_some_and(|rest| {
        !rest.is_empty()
            && !rest.contains('/')
            && (rest.ends_with(".bsp") || rest.ends_with(".egw"))
    })
}

/// Returns `true` if `normalized_entry` is an archive-root `cgame`, `ui`, or `qagame` module.
#[inline]
fn is_root_module_entry(normalized_entry: &str) -> bool {
    !normalized_entry.contains('/')
        && (normalized_entry.starts_with("cgame.mp.")
            || normalized_entry.starts_with("cgame_mp_")
            || normalized_entry.starts_with("ui.mp.")
            || normalized_entry.starts_with("ui_mp_")
            || normalized_entry.starts_with("qagame.mp.")
            || normalized_entry.starts_with("qagame_mp_"))
}

/// Returns `true` if `normalized_entry` is a direct `scripts/*.shader` shader script file.
#[inline]
fn is_shader_script_entry(normalized_entry: &str) -> bool {
    normalized_entry
        .strip_prefix("scripts/")
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && rest.ends_with(".shader"))
}

/// Returns `true` if `normalized_entry` is an image a client-managed texture pack may supply.
#[inline]
fn is_overlay_image_entry(normalized_entry: &str) -> bool {
    normalized_entry
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| {
            !stem.is_empty() && matches!(ext, "tga" | "jpg" | "jpeg" | "png" | "dds" | "webp")
        })
}

struct OpenArchive {
    archive: Pk3ZipArchive,
    last_used: u64,
}

struct ArchivePoolInner {
    capacity: usize,
    entries: HashMap<u64, OpenArchive>,
    tick: u64,
}

/// Bounded LRU pool of open `.pk3` [`ZipArchive`] file handles.
///
/// Quarantined `dlcache` archives drop their OS file descriptor immediately after central-directory
/// indexing and reopen lazily on demand; when the pool reaches `capacity`, the least-recently-used
/// handle is evicted so hundreds of cached downloads never exhaust OS FD limits.
pub(super) struct ArchivePool {
    inner: Mutex<ArchivePoolInner>,
}

impl std::fmt::Debug for ArchivePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (open, capacity) = self
            .inner
            .lock()
            .map(|guard| (guard.entries.len(), guard.capacity))
            .unwrap_or((0, 0));
        f.debug_struct("ArchivePool")
            .field("open_handles", &open)
            .field("capacity", &capacity)
            .finish()
    }
}

impl ArchivePool {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(ArchivePoolInner {
                capacity: capacity.max(1),
                entries: HashMap::new(),
                tick: 0,
            }),
        }
    }

    /// Inserts an already-open archive handle if the pool has spare capacity (dropping it if full
    /// so mount-time indexing never exceeds the FD cap or evicts higher-precedence archives).
    pub(super) fn insert_if_room(&self, id: u64, archive: Pk3ZipArchive) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.entries.len() >= inner.capacity && !inner.entries.contains_key(&id) {
            return;
        }
        inner.tick = inner.tick.wrapping_add(1);
        let last_used = inner.tick;
        inner.entries.insert(
            id,
            OpenArchive {
                // Cloning clears the transient read-ahead buffer so idle pooled handles retain
                // zero buffer memory while sharing the parsed central directory and OS FD.
                archive: archive.clone(),
                last_used,
            },
        );
    }

    /// Removes an archive handle from the pool, closing its OS file descriptor once any in-flight
    /// read finishes.
    pub(super) fn remove(&self, id: u64) {
        let removed = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            inner.entries.remove(&id)
        };
        drop(removed);
    }

    /// Returns a lock-free cloned [`Pk3ZipArchive`] cursor sharing the archive's parsed central
    /// directory (`Arc`) and single OS file descriptor (`Arc<File>`), reopening lazily on a miss
    /// and evicting the least-recently-used handle if the pool is at capacity.
    pub(super) fn get_or_open(&self, pk3: &Pk3Layer) -> Result<Pk3ZipArchive, VfsError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| VfsError::DownloadProtocol("PK3 archive pool lock poisoned".into()))?;
            let inner = &mut *inner;
            if let Some(entry) = inner.entries.get_mut(&pk3.id) {
                inner.tick = inner.tick.wrapping_add(1);
                entry.last_used = inner.tick;
                return Ok(entry.archive.clone());
            }
        }

        // Open and parse the central directory outside the pool lock so concurrent reads on other
        // archives never block on disk I/O.
        let reader = PositionalFileReader::open(&pk3.info.path)?;
        let opened = open_guarded_zip(reader, &pk3.info.path)?;
        // Store a clean zero-buffer clone in the pool while returning an independent clone to
        // this caller.
        let pooled = opened.clone();

        let mut evicted: Option<OpenArchive> = None;
        let chosen = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| VfsError::DownloadProtocol("PK3 archive pool lock poisoned".into()))?;
            let inner = &mut *inner;
            if let Some(existing) = inner.entries.get_mut(&pk3.id) {
                inner.tick = inner.tick.wrapping_add(1);
                existing.last_used = inner.tick;
                existing.archive.clone()
            } else {
                if inner.entries.len() >= inner.capacity
                    && let Some(lru_id) = inner
                        .entries
                        .iter()
                        .min_by_key(|&(_, entry)| entry.last_used)
                        .map(|(&id, _)| id)
                {
                    evicted = inner.entries.remove(&lru_id);
                }
                inner.tick = inner.tick.wrapping_add(1);
                let last_used = inner.tick;
                inner.entries.insert(
                    pk3.id,
                    OpenArchive {
                        archive: pooled,
                        last_used,
                    },
                );
                opened
            }
        };
        drop(evicted);
        Ok(chosen)
    }

    #[cfg(test)]
    pub(super) fn open_count(&self) -> usize {
        self.inner.lock().map(|g| g.entries.len()).unwrap_or(0)
    }

    #[cfg(test)]
    pub(super) fn contains(&self, id: u64) -> bool {
        self.inner
            .lock()
            .map(|g| g.entries.contains_key(&id))
            .unwrap_or(false)
    }
}

/// Interns `normalized` as an `Arc<str>`, reusing an existing allocation from `existing_paths`
/// when another mounted archive already contains the same normalized VFS path.
#[inline]
fn intern_path(existing_paths: &HashSet<Arc<str>>, normalized: String) -> Arc<str> {
    if let Some(existing) = existing_paths.get(normalized.as_str()) {
        return Arc::clone(existing);
    }
    Arc::from(normalized)
}

/// Maximum number of ZIP central-directory entries accepted in a single `.pk3` archive.
/// Bounds in-memory index, CRC table, and central-directory scan allocations against
/// million-entry archive OOM bombs.
pub const MAX_PK3_ENTRIES: usize = 65_536;

pub(super) fn index_pk3(
    path: &Path,
    game_dir: &str,
    tier: LayerTier,
    checksum_feed: u32,
    quarantined: bool,
    is_client_managed: bool,
    existing_paths: &HashSet<Arc<str>>,
) -> Result<(Pk3Layer, Option<Pk3ZipArchive>), VfsError> {
    let reader = PositionalFileReader::open(path)?;
    let archive = open_guarded_zip(reader, path)?;
    if archive.len() > MAX_PK3_ENTRIES {
        return Err(VfsError::CorruptArchive {
            path: path.to_path_buf(),
            reason: format!(
                "archive has {} entries (limit {MAX_PK3_ENTRIES})",
                archive.len()
            ),
        });
    }

    let has_duplicate_names = archive.has_duplicate_names();
    let mut crc_bytes = if has_duplicate_names {
        let mut cd_reader = archive.clone().into_inner();
        collect_central_dir_crc_bytes(&mut cd_reader, archive.central_directory_start())?
    } else {
        Vec::with_capacity(archive.len().saturating_mul(4))
    };
    let mut entries = HashMap::with_capacity(archive.len());
    let mut entry_count = 0usize;
    let mut has_map_bsp = false;
    let mut has_root_module = false;
    let mut has_shader_scripts = false;

    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(|source| VfsError::Zip {
            path: path.to_path_buf(),
            source,
        })?;
        if entry.is_dir() {
            continue;
        }

        // `FS_LoadZipFile`: only entries with data contribute to `fs_headerLongs`.
        // When the archive has duplicate entry names, `crc_bytes` was already collected
        // directly from the raw central directory so duplicate entries are not collapsed.
        if !has_duplicate_names && counts_toward_checksum(entry.is_dir(), entry.size()) {
            crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
        }
        entry_count += 1;

        if entry.is_symlink() {
            tracing::warn!(
                archive = %path.display(),
                index = i,
                "skipping symlink entry in PK3 archive"
            );
            continue;
        }

        let raw_name = match entry.name() {
            Ok(name) => name,
            Err(err) => {
                tracing::warn!(
                    archive = %path.display(),
                    index = i,
                    error = %err,
                    "skipping PK3 entry with undecodable filename"
                );
                continue;
            }
        };

        match normalize_vfs_path(&raw_name) {
            Ok(normalized) if is_client_managed && !is_overlay_image_entry(&normalized) => {
                tracing::debug!(
                    archive = %path.display(),
                    entry = %normalized,
                    "skipping non-image entry in client-managed texture pack"
                );
            }
            Ok(normalized) => {
                if is_direct_map_file(&normalized) {
                    has_map_bsp = true;
                }
                if is_root_module_entry(&normalized) {
                    has_root_module = true;
                }
                if is_shader_script_entry(&normalized) {
                    has_shader_scripts = true;
                }
                entries.insert(intern_path(existing_paths, normalized), i);
            }
            Err(err) => {
                tracing::warn!(
                    archive = %path.display(),
                    entry = %raw_name,
                    error = %err,
                    "skipping unsafe PK3 entry path"
                );
            }
        }
    }

    let (checksum, pure_checksum) = compute_pak_checksums_from_bytes(&crc_bytes, checksum_feed);

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_name)
        .to_owned();
    let is_stock = is_stock_id_pak(game_dir, &stem);
    let is_custom_map_pak = has_map_bsp && !has_root_module && !is_stock;
    let is_stock_base_pak = !quarantined && is_stock;

    let layer = Pk3Layer {
        id: NEXT_PK3_ID.fetch_add(1, Ordering::Relaxed),
        tier,
        sort_name: file_name.to_ascii_lowercase(),
        info: PakInfo {
            name: stem,
            game_dir: game_dir.to_owned(),
            path: path.to_path_buf(),
            checksum,
            pure_checksum,
            entry_count,
        },
        quarantined,
        is_custom_map_pak,
        is_stock_base_pak,
        is_client_managed,
        has_shader_scripts,
        crc_bytes,
        entries,
    };
    // Drop the OS file handle immediately for quarantined `dlcache` archives so hundreds of
    // cached downloads consume zero file descriptors until explicitly read.
    let open_archive = if quarantined {
        drop(archive);
        None
    } else {
        Some(archive)
    };
    Ok((layer, open_archive))
}

pub(super) fn read_pk3_entry(
    pool: &ArchivePool,
    pk3: &Pk3Layer,
    zip_index: usize,
) -> Result<Vec<u8>, VfsError> {
    let mut archive = pool.get_or_open(pk3)?;
    let mut file = archive
        .by_index(zip_index)
        .map_err(|source| VfsError::Zip {
            path: pk3.info.path.clone(),
            source,
        })?;
    let declared = file.size();
    read_bounded(&mut file, declared, MAX_PK3_ENTRY_BYTES, || {
        format!("{}#{zip_index}", pk3.info.path.display())
    })
}

/// Reads an archive entry stream of `declared` bytes, refusing more than `limit` bytes.
///
/// The declared (central-directory) size is never trusted for the allocation, and decompression
/// stops one byte past the limit, which defuses forged sizes and deflate bombs alike.
fn read_bounded<R: Read>(
    reader: R,
    declared: u64,
    limit: u64,
    describe: impl Fn() -> String,
) -> Result<Vec<u8>, VfsError> {
    let too_large = |size: u64| VfsError::EntryTooLarge {
        path: describe(),
        size,
        limit,
    };
    if declared > limit {
        return Err(too_large(declared));
    }
    // Pre-reserve `+1` byte (capped by `limit + 1` and `PK3_ENTRY_INITIAL_CAPACITY + 1`) so
    // `read_to_end`'s trailing EOF probe never doubles a multi-MiB buffer at the last byte.
    let capacity = usize::try_from(
        declared
            .min(limit)
            .min(PK3_ENTRY_INITIAL_CAPACITY)
            .saturating_add(1),
    )
    .unwrap_or(0);
    let mut buf = Vec::new();
    let _ = buf.try_reserve_exact(capacity);
    let mut limited = reader.take(limit.saturating_add(1));
    limited.read_to_end(&mut buf)?;
    let read_len = buf.len() as u64;
    if read_len > limit {
        return Err(too_large(read_len));
    }
    Ok(buf)
}

/// `FS_LoadZipFile` adds an entry's CRC32 to `fs_headerLongs` only when it has data
/// (`uncompressed_size > 0`); directories and 0-byte files are excluded.
#[inline]
fn counts_toward_checksum(is_dir: bool, uncompressed_size: u64) -> bool {
    !is_dir && uncompressed_size > 0
}

/// Central Directory File Header signature (`PK\x01\x02`, APPNOTE §4.3.12).
const ZIP_CDFH_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];

/// Collects little-endian CRC32 bytes in raw central-directory order starting at `cd_start`.
///
/// `zip::ZipArchive` keys entries in an `IndexMap` by raw filename, which collapses duplicate
/// central-directory entries (present in official archives such as ET:Legacy `legacy_v2.86.2.pk3`,
/// which lists `ui/version_generated.h` twice). id Tech 3's `FS_LoadZipFile` walks every raw
/// central-directory record via minizip (`unzGoToFirstFile` / `unzGoToNextFile`), so duplicate
/// entries must remain in `fs_headerLongs` for `sv_referencedPaks` / `sv_paks` checksums to match.
pub(crate) fn collect_central_dir_crc_bytes<R: Read + Seek>(
    reader: &mut R,
    cd_start: u64,
) -> Result<Vec<u8>, VfsError> {
    reader.seek(SeekFrom::Start(cd_start))?;
    let mut crc_bytes = Vec::new();
    let mut sig = [0u8; 4];
    let mut fixed = [0u8; 42];
    let mut scratch = Vec::new();

    let mut seen_entries = 0usize;

    loop {
        match reader.read_exact(&mut sig) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        }
        if sig != ZIP_CDFH_SIGNATURE {
            break;
        }
        seen_entries += 1;
        if seen_entries > MAX_PK3_ENTRIES {
            return Err(VfsError::CorruptArchive {
                path: std::path::PathBuf::from("<central-directory>"),
                reason: format!("central directory exceeds {MAX_PK3_ENTRIES} entries"),
            });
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

        if counts_toward_checksum(is_dir, uncompressed_size) {
            crc_bytes.extend_from_slice(&crc32.to_le_bytes());
        }
    }

    Ok(crc_bytes)
}

/// Parses the 64-bit uncompressed size from a ZIP64 extended information extra field (`0x0001`),
/// when `uncompressed_size` in the 32-bit central-directory header was `0xFFFF_FFFF`.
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

/// Validates that `path` is a readable `.pk3` (ZIP) archive and returns its unkeyed id Tech 3
/// pak checksum (the value servers publish in `sv_referencedPaks` / `sv_paks`).
pub fn pk3_file_checksum(path: &Path) -> Result<i32, VfsError> {
    let zip_err = |source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    };
    let reader = PositionalFileReader::open(path)?;
    let archive = open_guarded_zip(reader, path)?;
    if archive.len() > MAX_PK3_ENTRIES {
        return Err(VfsError::CorruptArchive {
            path: path.to_path_buf(),
            reason: format!(
                "archive has {} entries (limit {MAX_PK3_ENTRIES})",
                archive.len()
            ),
        });
    }
    let crc_bytes = if archive.has_duplicate_names() {
        let cd_start = archive.central_directory_start();
        let mut reader = archive.into_inner();
        collect_central_dir_crc_bytes(&mut reader, cd_start)?
    } else {
        let mut crc_bytes = Vec::with_capacity(archive.len().saturating_mul(4));
        for i in 0..archive.len() {
            let entry = archive.by_index_data(i).map_err(zip_err)?;
            if counts_toward_checksum(entry.is_dir(), entry.size()) {
                crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
            }
        }
        crc_bytes
    };
    Ok(com_block_checksum(&crc_bytes) as i32)
}

/// Reads `entry` from the one `.pk3` archive at `pk3_path`, bypassing VFS layering.
///
/// Use this where provenance matters: native module extraction must take bytes from a named
/// trusted archive, never from whichever mounted pak wins search precedence (a community map pak
/// sorting above `mp_bin.pk3` could otherwise supply its own `qagame` library). Matching uses the
/// same normalized, case-insensitive paths as layered reads (the last duplicate wins, as in
/// [`index_pk3`]) and the same [`MAX_PK3_ENTRY_BYTES`] bound. Returns `Ok(None)` when the archive
/// has no such file entry.
pub fn read_pk3_archive_entry(pk3_path: &Path, entry: &str) -> Result<Option<Vec<u8>>, VfsError> {
    read_pk3_archive_entry_capped(pk3_path, entry, MAX_PK3_ENTRY_BYTES)
}

/// Like [`read_pk3_archive_entry`], with a tighter limit for small known assets.
pub fn read_pk3_archive_entry_capped(
    pk3_path: &Path,
    entry: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>, VfsError> {
    let limit = limit.min(MAX_PK3_ENTRY_BYTES);
    let zip_err = |source| VfsError::Zip {
        path: pk3_path.to_path_buf(),
        source,
    };
    let wanted = normalize_vfs_path(entry)?;
    let reader = PositionalFileReader::open(pk3_path)?;
    let mut archive = open_guarded_zip(reader, pk3_path)?;
    let mut found = None;
    for i in 0..archive.len() {
        let data = archive.by_index_data(i).map_err(zip_err)?;
        if data.is_dir() {
            continue;
        }
        let Ok(raw_name) = data.name() else {
            continue;
        };
        if normalize_vfs_path(&raw_name).is_ok_and(|name| name == wanted) {
            found = Some(i);
        }
    }
    let Some(index) = found else {
        return Ok(None);
    };
    let mut file = archive.by_index(index).map_err(zip_err)?;
    let declared = file.size();
    read_bounded(&mut file, declared, limit, || {
        format!("{}#{wanted}", pk3_path.display())
    })
    .map(Some)
}

#[cfg(test)]
mod tests;
