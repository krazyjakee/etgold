use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use etgold_bsp::navmesh::MAX_NAV_BYTES;
use etgold_bsp::{EgwNavMesh, NAV_AREA_WALKABLE};
use etgold_nav::{NavBakeConfig, bake_bsp_navmesh_bytes, bsp_cache_crc};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_FLAMETHROWER, WP_GARAND, WP_K43, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR,
    WP_MORTAR2, WP_PANZERFAUST,
};
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SHOT, SURF_NOIMPACT};
use etgold_vfs::Vfs;
use glam::Vec3;

/// Hard upper bound on a `.bsp` payload eligible for on-demand server navmesh auto-baking (128 MiB).
const MAX_AUTOBAKE_BSP_BYTES: usize = 128 * 1024 * 1024;
/// Subdirectory under `fs_homepath` storing deterministic auto-baked `.egwnav` files.
const NAVCACHE_DIR_NAME: &str = "navcache";
/// Monotonic counter keeping concurrent temp-file names unique within one server process.
static NAVCACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

use super::observation::BotPlayerObservation;
use crate::bots::classes::{ActiveHeavyCounts, TeamRosterCounts};
use crate::bots::classic_modes::ClassicBotHints;
use crate::bots::objectives::{EnemyClusterHint, ObjectiveDirectiveKind};
use crate::bots::path::{BotTeam, NavPath, NavWaypoint, OffMeshAdjacencyIndex};
use crate::bots::squad::FireteamOrder;
use crate::territory::TerritoryEngine;

#[derive(Debug, Clone)]
pub(super) struct CachedOffMeshIndex {
    nav_ptr: usize,
    links_ptr: usize,
    links_len: usize,
    index: OffMeshAdjacencyIndex,
}

pub(super) fn ensure_cached_offmesh_index<'a>(
    cache: &'a mut Option<CachedOffMeshIndex>,
    nav: &EgwNavMesh,
) -> &'a OffMeshAdjacencyIndex {
    let nav_ptr = (nav as *const EgwNavMesh) as usize;
    let links_ptr = nav.offmesh_links.as_ptr() as usize;
    let links_len = nav.offmesh_links.len();
    let stale = cache.as_ref().is_none_or(|cached| {
        cached.nav_ptr != nav_ptr || cached.links_ptr != links_ptr || cached.links_len != links_len
    });
    if stale {
        *cache = Some(CachedOffMeshIndex {
            nav_ptr,
            links_ptr,
            links_len,
            index: OffMeshAdjacencyIndex::build(nav),
        });
    }
    &cache.as_ref().expect("offmesh cache populated").index
}

/// Attempt to load an `ENAV1` navigation mesh for `map_name` from `vfs`, checking both
/// `maps/<name>.egwnav` (canonical) and `maps/<name>.enav` (alternate extension) cleanly.
#[must_use]
pub fn load_navmesh_from_vfs(vfs: &Vfs, map_name: &str) -> Option<EgwNavMesh> {
    if map_name.trim().is_empty() {
        return None;
    }
    if let Some(res) = EgwNavMesh::load_from_vfs(vfs, map_name) {
        match res {
            Ok(nav) => return Some(nav),
            Err(err) => {
                tracing::warn!(map = map_name, %err, "invalid .egwnav navmesh; falling back");
                return None;
            }
        }
    }
    for path in [
        EgwNavMesh::vfs_path(map_name),
        format!("maps/{map_name}.enav"),
    ] {
        if let Ok(bytes) = vfs
            .read_bytes(&path)
            .or_else(|_| vfs.read_discoverable_bytes(&path))
        {
            match EgwNavMesh::decode(&bytes) {
                Ok(nav) => return Some(nav),
                Err(err) => {
                    tracing::warn!(path, %err, "failed to decode ENAV1 navmesh; falling back");
                }
            }
        }
    }
    None
}

/// Sanitize a map stem for `<fs_homepath>/navcache/<map>_<bsp_crc>.egwnav`, rejecting any path
/// traversal (`..`, path separators, drive prefixes, control characters) or empty names.
fn sanitize_navcache_map_name(map_name: &str) -> Option<String> {
    let trimmed = map_name.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains('\0')
    {
        return None;
    }
    let without_prefix = if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("maps/") {
        &trimmed[5..]
    } else {
        trimmed
    };
    let lower = without_prefix.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".bsp")
        .or_else(|| lower.strip_suffix(".egwnav"))
        .unwrap_or(&lower);
    if stem.is_empty()
        || stem == "."
        || stem == ".."
        || stem.contains('/')
        || stem.contains("..")
        || stem.len() > 128
    {
        return None;
    }
    let mut sanitized = String::with_capacity(stem.len());
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            sanitized.push(ch);
        } else if ch == '.' || ch == ' ' {
            sanitized.push('_');
        } else {
            return None;
        }
    }
    if sanitized.is_empty() || sanitized.bytes().all(|b| b == b'_') {
        return None;
    }
    Some(sanitized)
}

/// Compute the deterministic disk cache path `<fs_homepath>/navcache/<map>_<bsp_crc>.egwnav` for
/// `map_name` and `bsp_crc`, returning `None` if `fs_homepath` is empty or `map_name` is unsafe.
#[must_use]
pub fn navcache_path_for_map(fs_homepath: &Path, map_name: &str, bsp_crc: u32) -> Option<PathBuf> {
    if fs_homepath.as_os_str().is_empty() {
        return None;
    }
    let safe_name = sanitize_navcache_map_name(map_name)?;
    Some(
        fs_homepath
            .join(NAVCACHE_DIR_NAME)
            .join(format!("{safe_name}_{bsp_crc:08x}.egwnav")),
    )
}

/// Load a cached auto-baked IBSP v47 navmesh from `<fs_homepath>/navcache/<map>_<bsp_crc>.egwnav`,
/// or bake one on demand under strict server memory/time bounds and atomically persist it to disk.
#[must_use]
pub fn load_or_bake_bsp_navmesh_cached(
    fs_homepath: &Path,
    map_name: &str,
    bsp_bytes: &[u8],
) -> Option<EgwNavMesh> {
    if bsp_bytes.is_empty() || bsp_bytes.len() > MAX_AUTOBAKE_BSP_BYTES {
        tracing::warn!(
            map = map_name,
            bytes = bsp_bytes.len(),
            max = MAX_AUTOBAKE_BSP_BYTES,
            "skipping on-demand BSP navmesh auto-bake (payload empty or over size cap)"
        );
        return None;
    }

    let bsp_crc = bsp_cache_crc(bsp_bytes);
    let cache_path = navcache_path_for_map(fs_homepath, map_name, bsp_crc);

    if let Some(ref path) = cache_path
        && let Ok(meta) = fs::metadata(path)
        && meta.is_file()
        && meta.len() <= MAX_NAV_BYTES as u64
    {
        match fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|bytes| EgwNavMesh::decode(&bytes).map_err(|e| e.to_string()))
        {
            Ok(nav) => {
                tracing::info!(
                    map = map_name,
                    crc = format_args!("{bsp_crc:08x}"),
                    path = %path.display(),
                    polys = nav.total_polys(),
                    offmesh = nav.offmesh_links.len(),
                    "loaded cached auto-baked ENAV1 navmesh from disk"
                );
                return Some(nav);
            }
            Err(err) => {
                tracing::warn!(
                    map = map_name,
                    path = %path.display(),
                    %err,
                    "discarding invalid cached navmesh; re-baking on demand"
                );
            }
        }
    }

    let started = Instant::now();
    let config = NavBakeConfig::for_server_bsp_autobake();
    let nav = match bake_bsp_navmesh_bytes(bsp_bytes, &config) {
        Ok(nav) => nav,
        Err(err) => {
            tracing::warn!(
                map = map_name,
                crc = format_args!("{bsp_crc:08x}"),
                %err,
                "on-demand IBSP v47 navmesh auto-bake failed; falling back without navmesh"
            );
            return None;
        }
    };
    let elapsed_ms = started.elapsed().as_millis();
    tracing::info!(
        map = map_name,
        crc = format_args!("{bsp_crc:08x}"),
        polys = nav.total_polys(),
        offmesh = nav.offmesh_links.len(),
        elapsed_ms,
        "auto-baked ENAV1 navmesh for IBSP v47 map"
    );

    if let Some(ref path) = cache_path {
        write_navcache_atomic(path, &nav);
    }

    Some(nav)
}

fn write_navcache_atomic(cache_path: &Path, nav: &EgwNavMesh) {
    let encoded = match nav.encode() {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(
                path = %cache_path.display(),
                %err,
                "failed to encode auto-baked navmesh for disk cache"
            );
            return;
        }
    };
    let Some(cache_dir) = cache_path.parent() else {
        return;
    };
    if let Err(err) = fs::create_dir_all(cache_dir) {
        tracing::warn!(
            dir = %cache_dir.display(),
            %err,
            "failed to create navcache directory"
        );
        return;
    }
    let seq = NAVCACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = cache_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("nav.egwnav");
    let tmp_path = cache_dir.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(err) = fs::write(&tmp_path, &encoded) {
        tracing::warn!(
            path = %tmp_path.display(),
            %err,
            "failed to write temporary navcache file"
        );
        let _ = fs::remove_file(&tmp_path);
        return;
    }
    if let Err(err) = fs::rename(&tmp_path, cache_path) {
        let _ = fs::remove_file(&tmp_path);
        if !cache_path.is_file() {
            tracing::warn!(
                path = %cache_path.display(),
                %err,
                "failed to atomically move navcache file into place"
            );
        }
    }
}

/// Attempt to load a packaged `ENAV1` navmesh (`maps/<name>.egwnav` / `.enav`) from `vfs`, or —
/// when loading an IBSP v47 `.bsp` map without a packaged navmesh — check
/// `<fs_homepath>/navcache/<map>_<bsp_crc>.egwnav` and auto-bake + cache on demand.
#[must_use]
pub fn load_or_bake_navmesh_from_vfs(
    vfs: &Vfs,
    fs_homepath: &Path,
    map_name: &str,
) -> Option<EgwNavMesh> {
    if map_name.trim().is_empty() {
        return None;
    }
    if let Some(nav) = load_navmesh_from_vfs(vfs, map_name) {
        return Some(nav);
    }
    let egw_path = format!("maps/{map_name}.egw");
    if vfs.exists_discoverable(&egw_path) {
        return None;
    }
    let bsp_path = format!("maps/{map_name}.bsp");
    let bsp_bytes = vfs
        .read_bytes(&bsp_path)
        .or_else(|_| vfs.read_discoverable_bytes(&bsp_path))
        .ok()?;
    load_or_bake_bsp_navmesh_cached(fs_homepath, map_name, &bsp_bytes)
}

/// Attempt to load optional declarative `maps/<name>.bot.toml` hints from `vfs`.
#[must_use]
pub fn load_classic_bot_hints_from_vfs(vfs: &Vfs, map_name: &str) -> Option<ClassicBotHints> {
    if map_name.trim().is_empty() {
        return None;
    }
    let path = format!("maps/{map_name}.bot.toml");
    let bytes = vfs
        .read_bytes(&path)
        .or_else(|_| vfs.read_discoverable_bytes(&path))
        .ok()?;
    let text = etgold_vfs::decode_et_text(&bytes);
    match ClassicBotHints::parse_toml(&text) {
        Ok(hints) => Some(hints),
        Err(err) => {
            tracing::warn!(path, %err, "ignoring invalid .bot.toml hints");
            None
        }
    }
}

pub(super) fn direct_fallback_path(start: Vec3, goal: Vec3, nav_generation: u64) -> NavPath {
    NavPath {
        waypoints: vec![
            NavWaypoint {
                pos: start,
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
            NavWaypoint {
                pos: goal,
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        ],
        corridor: Vec::new(),
        total_cost: start.distance(goal),
        partial: false,
        expansions: 0,
        nav_generation,
    }
}

pub(super) fn directive_target_pos(directive: &ObjectiveDirectiveKind) -> Vec3 {
    match *directive {
        ObjectiveDirectiveKind::CapturePoint { stand_pos, .. } => stand_pos,
        ObjectiveDirectiveKind::DefendSector { position, .. }
        | ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { position, .. }
        | ObjectiveDirectiveKind::DeploySquadRally { position, .. }
        | ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => position,
        ObjectiveDirectiveKind::FireSupportStrike { target_pos, .. } => target_pos,
    }
}

pub(super) fn build_enemy_clusters(
    engine: &TerritoryEngine,
    enemy_team: BotTeam,
    players: &[BotPlayerObservation],
) -> Vec<EnemyClusterHint> {
    let mut by_region: HashMap<usize, (Vec3, usize)> = HashMap::new();
    for p in players {
        if !p.alive || p.team != enemy_team {
            continue;
        }
        if let Some(region_idx) = engine.region_at_position(p.origin) {
            let entry = by_region.entry(region_idx).or_insert((Vec3::ZERO, 0));
            entry.0 += p.origin;
            entry.1 += 1;
        }
    }
    by_region
        .into_iter()
        .map(|(region_index, (sum, enemy_count))| EnemyClusterHint {
            region_index,
            center: sum / (enemy_count.max(1) as f32),
            enemy_count,
        })
        .collect()
}

pub(super) fn find_squad_anchor(
    slot: usize,
    team: BotTeam,
    players: &[BotPlayerObservation],
) -> Option<Vec3> {
    players
        .iter()
        .filter(|p| p.slot_idx != slot && p.alive && p.team == team)
        .min_by_key(|p| (p.is_bot, p.slot_idx))
        .map(|p| p.origin)
}

pub(super) fn compute_team_roster_and_heavy(
    team: BotTeam,
    players: &[BotPlayerObservation],
) -> (TeamRosterCounts, ActiveHeavyCounts, usize) {
    let mut roster = TeamRosterCounts::default();
    let mut heavy = ActiveHeavyCounts::default();
    let mut team_size = 0usize;
    for p in players {
        if p.team != team {
            continue;
        }
        roster.record(p.class);
        team_size += 1;
        if p.has_weapon(WP_PANZERFAUST) || p.has_weapon(WP_BAZOOKA) {
            heavy.panzer_bazooka += 1;
        }
        if p.has_weapon(WP_MOBILE_MG42) || p.has_weapon(WP_MOBILE_BROWNING) {
            heavy.mobile_mg += 1;
        }
        if p.has_weapon(WP_MORTAR) || p.has_weapon(WP_MORTAR2) {
            heavy.mortar += 1;
        }
        if p.has_weapon(WP_FLAMETHROWER) {
            heavy.flamethrower += 1;
        }
        if p.has_weapon(WP_GARAND) || p.has_weapon(WP_K43) {
            heavy.scoped_sniper += 1;
        }
    }
    (roster, heavy, team_size)
}

pub(super) fn has_open_sky_above(world: &dyn CollisionWorld, point: Vec3) -> bool {
    if !point.is_finite() {
        return false;
    }
    let start = point + Vec3::new(0.0, 0.0, 16.0);
    let tr = world.trace_world_and_entities(
        start,
        start + Vec3::new(0.0, 0.0, 8_192.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    !tr.start_solid && (tr.fraction >= 1.0 || (tr.surface_flags & SURF_NOIMPACT) != 0)
}

pub(super) fn parse_fireteam_order_text(text: &str, leader_pos: Vec3) -> Option<FireteamOrder> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.contains("followme") || lower.contains("follow me") || lower.contains("ftfallin") {
        Some(FireteamOrder::FollowMe)
    } else if lower.contains("hold") || lower.contains("camp") || lower.contains("defend") {
        Some(FireteamOrder::HoldPosition {
            position: leader_pos,
        })
    } else if lower.contains("attack") || lower.contains("push") || lower.contains("move") {
        Some(FireteamOrder::AttackPosition {
            position: leader_pos,
        })
    } else if lower.contains("fallback") || lower.contains("fall back") || lower.contains("retreat")
    {
        Some(FireteamOrder::Fallback {
            position: leader_pos,
        })
    } else if lower.contains("release") || lower.contains("free") {
        Some(FireteamOrder::Release)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpKind};
    use etgold_physics::{CONTENTS_SOLID, SURF_SKY};

    use super::*;

    fn minimal_synthetic_bsp() -> Vec<u8> {
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());
        lumps[LumpKind::Entities.index()] = b"{\"classname\" \"worldspawn\"}\0".to_vec();

        let mut shaders = Vec::new();
        for (name, surf, cont) in [
            ("textures/test/floor", 0_i32, CONTENTS_SOLID as i32),
            ("textures/test/sky", SURF_SKY as i32, CONTENTS_SOLID as i32),
        ] {
            let b = name.as_bytes();
            shaders.extend_from_slice(b);
            shaders.resize(shaders.len() + (64 - b.len()), 0);
            shaders.extend_from_slice(&surf.to_le_bytes());
            shaders.extend_from_slice(&cont.to_le_bytes());
        }
        lumps[LumpKind::Shaders.index()] = shaders;

        let mut planes = Vec::new();
        let mut sides = Vec::new();
        let mut brushes = Vec::new();
        let mut push_box = |mins: Vec3, maxs: Vec3, shader: i32| {
            let first_side = (sides.len() / 8) as i32;
            for (n, d) in [
                (Vec3::NEG_X, -mins.x),
                (Vec3::X, maxs.x),
                (Vec3::NEG_Y, -mins.y),
                (Vec3::Y, maxs.y),
                (Vec3::NEG_Z, -mins.z),
                (Vec3::Z, maxs.z),
            ] {
                let p_idx = (planes.len() / 16) as i32;
                planes.extend_from_slice(&n.x.to_le_bytes());
                planes.extend_from_slice(&n.y.to_le_bytes());
                planes.extend_from_slice(&n.z.to_le_bytes());
                planes.extend_from_slice(&d.to_le_bytes());
                sides.extend_from_slice(&p_idx.to_le_bytes());
                sides.extend_from_slice(&shader.to_le_bytes());
            }
            brushes.extend_from_slice(&first_side.to_le_bytes());
            brushes.extend_from_slice(&6_i32.to_le_bytes());
            brushes.extend_from_slice(&shader.to_le_bytes());
        };
        push_box(
            Vec3::new(0.0, 0.0, -32.0),
            Vec3::new(256.0, 256.0, 0.0),
            0,
        );
        push_box(
            Vec3::new(0.0, 0.0, 192.0),
            Vec3::new(256.0, 256.0, 224.0),
            1,
        );
        lumps[LumpKind::Planes.index()] = planes;
        lumps[LumpKind::BrushSides.index()] = sides;
        lumps[LumpKind::Brushes.index()] = brushes;

        let mut models = Vec::new();
        for v in [0.0_f32, 0.0, -32.0, 256.0, 256.0, 224.0] {
            models.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0_i32, 0, 0, 2] {
            models.extend_from_slice(&v.to_le_bytes());
        }
        lumps[LumpKind::Models.index()] = models;

        let mut raw = Vec::new();
        raw.extend_from_slice(&BSP_MAGIC);
        raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = raw.len();
        raw.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let off = raw.len() as i32;
            let len = payload.len() as i32;
            let pos = dir_start + kind.index() * 8;
            raw[pos..pos + 4].copy_from_slice(&off.to_le_bytes());
            raw[pos + 4..pos + 8].copy_from_slice(&len.to_le_bytes());
            raw.extend_from_slice(payload);
        }
        raw
    }

    #[test]
    fn navcache_sanitizes_map_names_and_blocks_path_traversal() {
        let home = Path::new("/tmp/etgold_test_home");
        assert_eq!(
            navcache_path_for_map(home, "oasis", 0x1a2b_3c4d),
            Some(home.join("navcache").join("oasis_1a2b3c4d.egwnav"))
        );
        assert_eq!(
            navcache_path_for_map(home, "maps/GoldRush.bsp", 0x0000_00ff),
            Some(home.join("navcache").join("goldrush_000000ff.egwnav"))
        );
        assert_eq!(navcache_path_for_map(Path::new(""), "oasis", 1), None);
        for hostile in [
            "",
            ".",
            "..",
            "../evil",
            "maps/../../etc/passwd",
            "sub/map",
            "foo\\bar",
            "C:oasis",
            "bad\0name",
        ] {
            assert_eq!(
                navcache_path_for_map(home, hostile, 1),
                None,
                "hostile map name '{hostile:?}' must be rejected"
            );
        }
    }

    #[test]
    fn autobakes_bsp_populates_disk_cache_and_recovers_from_corrupt_cache() {
        let tmp_home = std::env::temp_dir().join(format!(
            "etgold_server_navcache_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_home);
        fs::create_dir_all(&tmp_home).expect("create isolated temp homepath");

        let bsp_bytes = minimal_synthetic_bsp();
        let crc = bsp_cache_crc(&bsp_bytes);
        let expected_cache =
            navcache_path_for_map(&tmp_home, "custom_arena", crc).expect("valid cache path");
        assert!(!expected_cache.exists());

        // First load: cache miss -> auto-bake and persist to navcache.
        let baked = load_or_bake_bsp_navmesh_cached(&tmp_home, "custom_arena", &bsp_bytes)
            .expect("auto-bake succeeds");
        assert!(baked.total_polys() > 0);
        assert!(
            expected_cache.is_file(),
            "navcache file must be written at {}",
            expected_cache.display()
        );

        // Second load: cache hit -> reloads identical ENAV1 from disk.
        let cached = load_or_bake_bsp_navmesh_cached(&tmp_home, "custom_arena", &bsp_bytes)
            .expect("cache reload succeeds");
        assert_eq!(cached, baked);

        // Corrupt cache file -> gracefully discarded and re-baked.
        fs::write(&expected_cache, b"CORRUPT_CACHE").expect("corrupt cache file");
        let recovered = load_or_bake_bsp_navmesh_cached(&tmp_home, "custom_arena", &bsp_bytes)
            .expect("re-bake after corrupt cache succeeds");
        assert_eq!(recovered, baked);
        let repaired_bytes = fs::read(&expected_cache).expect("read repaired cache");
        assert_eq!(
            EgwNavMesh::decode(&repaired_bytes).expect("repaired cache valid"),
            baked
        );

        let _ = fs::remove_dir_all(&tmp_home);
    }
}
