//! Map-load payload preloading, discoverable-map caching, and `GAME_INIT` info-broadcast
//! coalescing helpers for `etgold-server` (#134).
//!
//! Eliminates three map-load bottlenecks identified during workspace profiling:
//! 1. Double `.bsp` / `.egw` VFS reads & decompression across `map_descriptor` and
//!    `load_map_from_vfs` (via [`PreloadedMapPayload`] + [`load_map_payload_once`]).
//! 2. Repeated `list_discoverable_maps()` filesystem/archive scans inside `build_systeminfo()`
//!    (via [`DiscoverableMapsCache`], keyed on [`Vfs::active_layer_signature`]).
//! 3. Redundant `CS_SERVERINFO` / `CS_SYSTEMINFO` configstring rebuilds & broadcasts for every
//!    `qagame` `G_CVAR_REGISTER` call during `GAME_INIT` (via [`InfoBroadcastCoalescer`]).

use std::sync::{Mutex, PoisonError};

use etgold_bsp::{BspMap, EgwManifest};
use etgold_cvar::CvarFlags;
use etgold_net::format_systeminfo_maps;
use etgold_vfs::Vfs;

use crate::error::ServerError;
use crate::vehicles::parse_vehicle_spawns;

/// Already-read and parsed `.bsp` or `.egw` map payload shared between `map_descriptor` and
/// `load_map_from_vfs` so each map archive is read and decompressed exactly once per map load.
#[derive(Debug, Clone)]
pub enum PreloadedMapPayload {
    /// Classic IBSP v47 map bytes, parsed structure, raw entity lump, and vehicle presence flag.
    Bsp {
        bytes: Vec<u8>,
        bsp: Box<BspMap>,
        raw_entities: String,
        has_vehicles: bool,
    },
    /// ETGold World `.egw` TOML manifest text, parsed manifest, and vehicle presence flag.
    Egw {
        manifest_toml: String,
        manifest: Box<EgwManifest>,
        has_vehicles: bool,
    },
}

impl PreloadedMapPayload {
    /// Returns `true` when this payload represents an ETGold World (`.egw`) map.
    #[inline]
    #[must_use]
    pub const fn is_egw_world(&self) -> bool {
        matches!(self, Self::Egw { .. })
    }

    /// Returns `true` when the map's entity lump contains at least one `vehicle_spawn` entity.
    #[inline]
    #[must_use]
    pub const fn has_vehicles(&self) -> bool {
        match self {
            Self::Bsp { has_vehicles, .. } | Self::Egw { has_vehicles, .. } => *has_vehicles,
        }
    }

    /// Raw entity definition string (IBSP Lump 0 or `.egw` `entity_string`).
    #[inline]
    #[must_use]
    pub fn entity_string(&self) -> &str {
        match self {
            Self::Bsp { raw_entities, .. } => raw_entities.as_str(),
            Self::Egw { manifest, .. } => manifest.entity_string.as_str(),
        }
    }
}

/// Extract the decoded Lump 0 entity text from `raw_bytes` using `bsp.header.lumps[0]`.
fn extract_bsp_entity_lump(raw_bytes: &[u8], bsp: &BspMap) -> String {
    let entry = bsp.header.lumps[0];
    if let (Ok(off), Ok(len)) = (usize::try_from(entry.offset), usize::try_from(entry.length))
        && let Some(end) = off.checked_add(len)
        && end <= raw_bytes.len()
    {
        return etgold_vfs::decode_et_text(&raw_bytes[off..end]).into_owned();
    }
    String::new()
}

/// Read, decompress, and parse `maps/<map_name>.egw` (preferred when present) or
/// `maps/<map_name>.bsp` from `vfs` in a single pass.
///
/// Pass the returned [`PreloadedMapPayload`] into map-loading logic instead of reading the map
/// archive once for `map_descriptor` and again for `load_map_from_vfs`.
pub fn load_map_payload_once(
    vfs: &Vfs,
    map_name: &str,
) -> Result<PreloadedMapPayload, ServerError> {
    let egw_path = format!("maps/{map_name}.egw");
    if vfs.exists_discoverable(&egw_path) {
        let manifest_bytes = vfs
            .read_bytes(&egw_path)
            .or_else(|_| vfs.read_discoverable_bytes(&egw_path))
            .map_err(|_| ServerError::MapNotFound(map_name.to_owned()))?;
        let manifest_toml = etgold_vfs::decode_et_text(&manifest_bytes).into_owned();
        // Binary instance/brush sidecar (`maps/<map>.egwbin`), read with the same scoping.
        let sidecar_path = EgwManifest::sidecar_vfs_path(&egw_path);
        let sidecar = if vfs.exists_discoverable(&sidecar_path) {
            Some(
                vfs.read_bytes(&sidecar_path)
                    .or_else(|_| vfs.read_discoverable_bytes(&sidecar_path))
                    .map_err(|err| {
                        ServerError::Config(format!("failed to read '{sidecar_path}': {err}"))
                    })?,
            )
        } else {
            None
        };
        let manifest = EgwManifest::parse_with_sidecar(&manifest_toml, sidecar.as_deref())
            .map_err(|err| ServerError::Config(err.to_string()))?;
        let has_vehicles = !parse_vehicle_spawns(&manifest.entity_string).is_empty();
        return Ok(PreloadedMapPayload::Egw {
            manifest_toml,
            manifest: Box::new(manifest),
            has_vehicles,
        });
    }

    let bsp_path = format!("maps/{map_name}.bsp");
    let bytes = vfs
        .read_bytes(&bsp_path)
        .or_else(|_| vfs.read_discoverable_bytes(&bsp_path))
        .map_err(|_| ServerError::MapNotFound(map_name.to_owned()))?;
    let bsp = BspMap::parse(&bytes)?;
    let raw_entities = extract_bsp_entity_lump(&bytes, &bsp);
    let has_vehicles = !parse_vehicle_spawns(&raw_entities).is_empty();
    Ok(PreloadedMapPayload::Bsp {
        bytes,
        bsp: Box::new(bsp),
        raw_entities,
        has_vehicles,
    })
}

/// Strip a leading `"maps/"` directory prefix from a normalized VFS path.
fn strip_maps_prefix(path: &str) -> &str {
    path.strip_prefix("maps/").unwrap_or(path)
}

/// Format the `SV_ETGOLD_MAPS_KEY` systeminfo string directly from a single-pass
/// [`Vfs::list_discoverable_maps`] query.
#[must_use]
pub fn format_discoverable_maps(vfs: &Vfs) -> String {
    let mut egw_maps = Vec::new();
    let mut bsp_maps = Vec::new();
    for path in vfs.list_discoverable_maps().unwrap_or_default() {
        let rel = strip_maps_prefix(&path);
        if let Some(stem) = rel.strip_suffix(".egw") {
            egw_maps.push(stem.to_owned());
        } else if let Some(stem) = rel.strip_suffix(".bsp") {
            bsp_maps.push(stem.to_owned());
        }
    }
    format_systeminfo_maps(&egw_maps, &bsp_maps)
}

#[derive(Debug, Default)]
struct CachedDiscoverableMaps {
    signature: Option<u64>,
    formatted: String,
    recomputations: u64,
}

/// Thread-safe cache for the formatted `SV_ETGOLD_MAPS_KEY` string in `CS_SYSTEMINFO`, keyed by
/// [`Vfs::active_layer_signature`].
///
/// Works directly through `&self` so `ServerState::build_systeminfo(&self)` avoids rescanning
/// directories and `.pk3` archives on every call while automatically invalidating whenever VFS
/// layers are remounted, rescoped, or pure-filtered.
#[derive(Debug, Default)]
pub struct DiscoverableMapsCache {
    inner: Mutex<CachedDiscoverableMaps>,
}

impl DiscoverableMapsCache {
    /// Create an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the cached `SV_ETGOLD_MAPS_KEY` value when `vfs.active_layer_signature()` matches,
    /// otherwise recompute it once from `vfs` and store the result.
    #[must_use]
    pub fn get_or_refresh(&self, vfs: &Vfs) -> String {
        let sig = vfs.active_layer_signature();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.signature == Some(sig) {
            return guard.formatted.clone();
        }
        let formatted = format_discoverable_maps(vfs);
        guard.signature = Some(sig);
        guard.formatted = formatted.clone();
        guard.recomputations = guard.recomputations.saturating_add(1);
        formatted
    }

    /// Explicitly invalidate the cached entry (e.g. after a manual VFS reload).
    pub fn invalidate(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.signature = None;
        guard.formatted.clear();
    }

    /// Currently cached VFS layer signature, if populated.
    #[must_use]
    pub fn cached_signature(&self) -> Option<u64> {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.signature
    }

    /// Number of times this cache has scanned `Vfs` (diagnostic / test counter).
    #[must_use]
    pub fn recomputations(&self) -> u64 {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.recomputations
    }
}

/// Coalesces `CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO` configstring syncs/broadcasts during
/// batch initialization scopes such as `GAME_INIT`.
///
/// Supports nested batch scopes safely; pending flags are flushed once when the outermost scope
/// closes via [`Self::end_batch`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InfoBroadcastCoalescer {
    depth: u32,
    pending: CvarFlags,
}

impl InfoBroadcastCoalescer {
    /// Mask of configstring-bearing cvar flags managed by this coalescer.
    pub const INFO_MASK: CvarFlags = CvarFlags::SERVERINFO.union(CvarFlags::SYSTEMINFO);

    /// Create an idle (non-batching) coalescer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            depth: 0,
            pending: CvarFlags::empty(),
        }
    }

    /// Returns `true` while inside one or more active [`Self::begin_batch`] scopes.
    #[inline]
    #[must_use]
    pub const fn is_batching(&self) -> bool {
        self.depth > 0
    }

    /// Enter a coalescing batch scope (e.g. right before `GAME_INIT`).
    pub fn begin_batch(&mut self) {
        self.depth = self.depth.saturating_add(1);
    }

    /// Record modified `flags`.
    ///
    /// - While batching (`is_batching() == true`), merges `flags & INFO_MASK` into the deferred
    ///   set and returns `CvarFlags::empty()` so callers skip per-cvar broadcasts.
    /// - When not batching, returns `flags & INFO_MASK` immediately for live broadcast.
    #[must_use]
    pub fn record_or_flush_now(&mut self, flags: CvarFlags) -> CvarFlags {
        let masked = flags.intersection(Self::INFO_MASK);
        if self.depth > 0 {
            self.pending |= masked;
            CvarFlags::empty()
        } else {
            masked
        }
    }

    /// Leave a coalescing batch scope.
    ///
    /// When the outermost scope closes (`depth` reaches `0`), returns and clears all accumulated
    /// info flags so the caller performs at most one `CS_SERVERINFO` and one `CS_SYSTEMINFO`
    /// rebuild/broadcast.
    #[must_use]
    pub fn end_batch(&mut self) -> CvarFlags {
        self.depth = self.depth.saturating_sub(1);
        if self.depth == 0 {
            let flushed = self.pending;
            self.pending = CvarFlags::empty();
            flushed
        } else {
            CvarFlags::empty()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use etgold_bsp::{BSP_HEADER_SIZE, BSP_MAGIC, BSP_VERSION, EGW_FORMAT_VERSION, EgwSunLight};
    use etgold_vfs::VfsConfig;

    use super::*;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn unique_temp_dir(tag: &str) -> TempDirGuard {
        let dir = std::env::temp_dir().join(format!(
            "etgold-server-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        TempDirGuard(dir)
    }

    fn minimal_ibsp_with_entities(entities: &str) -> Vec<u8> {
        let ent_bytes = entities.as_bytes();
        let mut buf = vec![0u8; BSP_HEADER_SIZE + ent_bytes.len()];
        buf[0..4].copy_from_slice(&BSP_MAGIC);
        buf[4..8].copy_from_slice(&BSP_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&(BSP_HEADER_SIZE as i32).to_le_bytes());
        buf[12..16].copy_from_slice(&(ent_bytes.len() as i32).to_le_bytes());
        buf[BSP_HEADER_SIZE..].copy_from_slice(ent_bytes);
        buf
    }

    #[test]
    fn load_map_payload_once_parses_bsp_and_egw_and_detects_vehicles() {
        let temp = unique_temp_dir("preload");
        let maps_dir = temp.0.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        // 1. Minimal IBSP v47 with a vehicle_spawn entity.
        let bsp_ents = "{\n\"classname\" \"worldspawn\"\n}\n\
                        {\n\"classname\" \"vehicle_spawn\"\n\"origin\" \"0 0 64\"\n}\n";
        fs::write(
            maps_dir.join("motor_pool.bsp"),
            minimal_ibsp_with_entities(bsp_ents),
        )
        .unwrap();

        // 2. Minimal EGW manifest without vehicles.
        let egw = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "quiet_valley".to_owned(),
            world_mins: [-1024.0, -1024.0, -64.0],
            world_maxs: [1024.0, 1024.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            maps_dir.join("quiet_valley.egw"),
            egw.to_manifest_string().unwrap(),
        )
        .unwrap();

        let vfs = Vfs::mount(VfsConfig::new(&temp.0, &temp.0, "etmain")).unwrap();

        let bsp_payload = load_map_payload_once(&vfs, "motor_pool").expect("load bsp");
        assert!(!bsp_payload.is_egw_world());
        assert!(bsp_payload.has_vehicles());
        assert!(bsp_payload.entity_string().contains("vehicle_spawn"));

        let egw_payload = load_map_payload_once(&vfs, "quiet_valley").expect("load egw");
        assert!(egw_payload.is_egw_world());
        assert!(!egw_payload.has_vehicles());
        assert!(egw_payload.entity_string().contains("worldspawn"));

        assert!(matches!(
            load_map_payload_once(&vfs, "missing_map"),
            Err(ServerError::MapNotFound(_))
        ));
    }

    #[test]
    fn discoverable_maps_cache_reuses_same_signature_and_invalidates_on_layer_change() {
        let temp = unique_temp_dir("maps-cache");
        let maps_dir = temp.0.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();
        fs::write(maps_dir.join("oasis.bsp"), b"IBSP").unwrap();
        fs::write(maps_dir.join("iron_valley.egw"), b"version = 1\n").unwrap();

        let mut vfs = Vfs::mount(VfsConfig::new(&temp.0, &temp.0, "etmain")).unwrap();
        let cache = DiscoverableMapsCache::new();

        let first = cache.get_or_refresh(&vfs);
        assert!(first.contains("iron_valley"));
        assert!(first.contains("oasis"));
        assert_eq!(cache.recomputations(), 1);

        // Repeated calls with unchanged VFS layer signature hit cache without rescanning.
        let second = cache.get_or_refresh(&vfs);
        assert_eq!(second, first);
        assert_eq!(cache.recomputations(), 1);

        // Switching pure mode changes `active_layer_signature()`, invalidating the cache.
        vfs.set_pure_server(12_345, &[1], &["etmain/pak0".to_owned()]);
        let pure_val = cache.get_or_refresh(&vfs);
        assert_eq!(pure_val, "");
        assert_eq!(cache.recomputations(), 2);

        // Explicit invalidate forces a fresh recomputation even at the same signature.
        cache.invalidate();
        let _ = cache.get_or_refresh(&vfs);
        assert_eq!(cache.recomputations(), 3);
    }

    #[test]
    fn info_broadcast_coalescer_defers_during_nested_batches_and_flushes_once() {
        let mut coalescer = InfoBroadcastCoalescer::new();
        assert!(!coalescer.is_batching());
        assert_eq!(
            coalescer.record_or_flush_now(CvarFlags::SYSTEMINFO | CvarFlags::ARCHIVE),
            CvarFlags::SYSTEMINFO
        );

        coalescer.begin_batch();
        coalescer.begin_batch();
        assert!(coalescer.is_batching());
        assert_eq!(
            coalescer.record_or_flush_now(CvarFlags::SERVERINFO),
            CvarFlags::empty()
        );
        assert_eq!(
            coalescer.record_or_flush_now(CvarFlags::SYSTEMINFO),
            CvarFlags::empty()
        );
        // Inner end_batch stays deferred.
        assert_eq!(coalescer.end_batch(), CvarFlags::empty());
        assert!(coalescer.is_batching());
        // Outermost end_batch flushes both flags in one combined mask.
        assert_eq!(
            coalescer.end_batch(),
            CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO
        );
        assert!(!coalescer.is_batching());
    }
}
