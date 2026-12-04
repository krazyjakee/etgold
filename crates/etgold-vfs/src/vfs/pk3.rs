//! PK3 central directory indexing, bounded entry reads, and id Tech 3 archive checksums.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use zip::ZipArchive;

use crate::checksum::{com_block_checksum, compute_pak_checksums_from_bytes};
use crate::error::VfsError;
use crate::path::normalize_vfs_path;
use crate::pure::PakInfo;

use super::LayerTier;

/// Maximum decompressed size of a single `.pk3` entry (256 MiB).
///
/// Archives may come from untrusted autodownloads, so both the declared central-directory size
/// and the actual decompressed stream are bounded to defuse forged sizes and ZIP bombs.
pub const MAX_PK3_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Initial buffer reservation cap for a `.pk3` entry read; larger entries grow on demand.
const PK3_ENTRY_INITIAL_CAPACITY: u64 = 1024 * 1024;

/// Maximum number of open `.pk3` archive handles retained simultaneously in [`ArchivePool`].
///
/// Kept well below macOS's default 256-FD soft limit so hundreds of quarantined `dlcache`
/// archives (or large manual pak collections) never exhaust process file descriptors.
pub(super) const MAX_OPEN_PK3_HANDLES: usize = 64;

static NEXT_PK3_ID: AtomicU64 = AtomicU64::new(1);

pub(super) type Pk3ZipArchive = ZipArchive<BufReader<File>>;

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
    /// Contiguous little-endian CRC32 bytes of all non-empty file entries in archive order.
    pub(super) crc_bytes: Vec<u8>,
    /// Case-insensitive normalized VFS path (interned as `Arc<str>`) -> archive entry index.
    pub(super) entries: HashMap<Arc<str>, usize>,
    /// Tracks whether this pak has already been recorded in `PureState::referenced_paks`.
    pub(super) referenced: AtomicBool,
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
    archive: Arc<Mutex<Pk3ZipArchive>>,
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
                archive: Arc::new(Mutex::new(archive)),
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

    /// Returns an open archive handle for `pk3`, reopening from disk on a miss and evicting the
    /// least-recently-used handle if the pool is at capacity.
    pub(super) fn get_or_open(
        &self,
        pk3: &Pk3Layer,
    ) -> Result<Arc<Mutex<Pk3ZipArchive>>, VfsError> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| VfsError::DownloadProtocol("PK3 archive pool lock poisoned".into()))?;
            let inner = &mut *inner;
            if let Some(entry) = inner.entries.get_mut(&pk3.id) {
                inner.tick = inner.tick.wrapping_add(1);
                entry.last_used = inner.tick;
                return Ok(Arc::clone(&entry.archive));
            }
        }

        // Open and parse the central directory outside the pool lock so concurrent reads on other
        // archives never block on disk I/O.
        let file = File::open(&pk3.info.path)?;
        let archive = ZipArchive::new(BufReader::new(file)).map_err(|source| VfsError::Zip {
            path: pk3.info.path.clone(),
            source,
        })?;
        let opened = Arc::new(Mutex::new(archive));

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
                Arc::clone(&existing.archive)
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
                        archive: Arc::clone(&opened),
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

pub(super) fn index_pk3(
    path: &Path,
    game_dir: &str,
    tier: LayerTier,
    checksum_feed: u32,
    quarantined: bool,
    is_client_managed: bool,
    existing_paths: &HashSet<Arc<str>>,
) -> Result<(Pk3Layer, Option<Pk3ZipArchive>), VfsError> {
    let file = File::open(path)?;
    let archive = ZipArchive::new(BufReader::new(file)).map_err(|source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    })?;

    let has_duplicate_names = archive.has_duplicate_names();
    let mut crc_bytes = if has_duplicate_names {
        let mut cd_reader = BufReader::new(File::open(path)?);
        collect_central_dir_crc_bytes(&mut cd_reader, archive.central_directory_start())?
    } else {
        Vec::with_capacity(archive.len() * 4)
    };
    let mut entries = HashMap::with_capacity(archive.len());
    let mut entry_count = 0usize;
    let mut has_map_bsp = false;
    let mut has_root_module = false;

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
        crc_bytes,
        entries,
        referenced: AtomicBool::new(false),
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
    let handle = pool.get_or_open(pk3)?;
    let mut archive = handle
        .lock()
        .map_err(|_| VfsError::DownloadProtocol("PK3 archive lock poisoned".into()))?;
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
    let capacity = usize::try_from(declared.min(PK3_ENTRY_INITIAL_CAPACITY)).unwrap_or(0);
    let mut buf = Vec::with_capacity(capacity);
    reader.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(too_large(buf.len() as u64));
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
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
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
    let file = File::open(path)?;
    let archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let crc_bytes = if archive.has_duplicate_names() {
        let cd_start = archive.central_directory_start();
        let mut reader = archive.into_inner();
        collect_central_dir_crc_bytes(&mut reader, cd_start)?
    } else {
        let mut crc_bytes = Vec::with_capacity(archive.len() * 4);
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

#[cfg(test)]
mod tests;
