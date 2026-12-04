use std::collections::HashMap;

use etgold_bsp::{EgwNavMesh, NAV_AREA_WALKABLE};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_FLAMETHROWER, WP_GARAND, WP_K43, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR,
    WP_MORTAR2, WP_PANZERFAUST,
};
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SHOT, SURF_NOIMPACT};
use etgold_vfs::Vfs;
use glam::Vec3;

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
