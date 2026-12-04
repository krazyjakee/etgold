use std::collections::{BTreeMap, BTreeSet, VecDeque};

use etgold_bsp::{EgwManifest, MAX_EGW_TERRITORIES, parse_vec3};
use glam::Vec3;

use super::TerritoryEngine;
use crate::interest::EntityTeam;
use crate::territory::TerritoryMode;
use crate::territory::fireteam::ExpandedFireteamManager;
use crate::territory::types::{
    CapturePointDef, CapturePointState, DEFAULT_CAPTURE_POINT_RADIUS, RegionSpawnPoint,
    TerritoryConfig, TerritoryError, TerritoryRegionDef, TerritoryRegionState,
};
use crate::territory::wire::parse_hq_team_opt;
use crate::world::tokenize_entity_string;

impl TerritoryEngine {
    /// Construct and validate a [`TerritoryEngine`] from explicit region definitions and links.
    pub fn new(
        mode: TerritoryMode,
        config: TerritoryConfig,
        region_defs: Vec<TerritoryRegionDef>,
        raw_links: Vec<(String, String)>,
    ) -> Result<Self, TerritoryError> {
        if region_defs.is_empty() || region_defs.len() > MAX_EGW_TERRITORIES {
            return Err(TerritoryError::InvalidRegionCount(format!(
                "expected 1..={MAX_EGW_TERRITORIES} regions, got {}",
                region_defs.len()
            )));
        }

        let mut region_index_by_id = BTreeMap::new();
        let mut regions = Vec::with_capacity(region_defs.len());

        for (index, def) in region_defs.into_iter().enumerate() {
            let id = def.id.trim().to_owned();
            if id.is_empty() {
                return Err(TerritoryError::InvalidRegionId(
                    "region id must not be empty".to_owned(),
                ));
            }
            if region_index_by_id.contains_key(&id) {
                return Err(TerritoryError::InvalidRegionId(format!(
                    "duplicate region id '{id}'"
                )));
            }
            let owner = def.hq_team.unwrap_or(def.initial_owner);
            let mut capture_points = Vec::with_capacity(def.capture_points.len());
            for (point_index, pt) in def.capture_points.into_iter().enumerate() {
                let initial_progress = if owner == EntityTeam::Neutral {
                    0.0
                } else {
                    100.0
                };
                capture_points.push(CapturePointState {
                    point_index,
                    name: if pt.name.trim().is_empty() {
                        format!("P{}", point_index + 1)
                    } else {
                        pt.name.trim().to_owned()
                    },
                    origin: pt.origin,
                    mins: pt.mins,
                    maxs: pt.maxs,
                    capture_radius: pt.capture_radius.max(32.0),
                    owner,
                    capturing_team: owner,
                    progress: initial_progress,
                    rate_pct_per_sec: 0.0,
                    last_update_ms: 0,
                    contested: false,
                    axis_present: 0,
                    allies_present: 0,
                });
            }
            // Ensure capturable regions have at least one capture point at their center.
            let hq_capturable = mode != TerritoryMode::Conquest && config.allow_hq_capture;
            if capture_points.is_empty() && (def.hq_team.is_none() || hq_capturable) {
                let center = (def.mins + def.maxs) * 0.5;
                let initial_progress = if owner == EntityTeam::Neutral {
                    0.0
                } else {
                    100.0
                };
                capture_points.push(CapturePointState {
                    point_index: 0,
                    name: "A".to_owned(),
                    origin: center,
                    mins: None,
                    maxs: None,
                    capture_radius: DEFAULT_CAPTURE_POINT_RADIUS,
                    owner,
                    capturing_team: owner,
                    progress: initial_progress,
                    rate_pct_per_sec: 0.0,
                    last_update_ms: 0,
                    contested: false,
                    axis_present: 0,
                    allies_present: 0,
                });
            }

            region_index_by_id.insert(id.clone(), index);
            regions.push(TerritoryRegionState {
                index,
                id,
                name: if def.name.trim().is_empty() {
                    format!("Sector {}", index + 1)
                } else {
                    def.name.trim().to_owned()
                },
                mins: def.mins,
                maxs: def.maxs,
                hq_team: def.hq_team,
                owner,
                supplied: owner != EntityTeam::Neutral,
                contested: false,
                capture_points,
                spawns: def.spawns,
                neighbors: Vec::new(),
            });
        }

        let axis_hq = regions
            .iter()
            .position(|r| r.hq_team == Some(EntityTeam::Axis));
        let allies_hq = regions
            .iter()
            .position(|r| r.hq_team == Some(EntityTeam::Allies));
        if axis_hq.is_none() {
            return Err(TerritoryError::MissingHq(
                "missing Axis HQ region".to_owned(),
            ));
        }
        if allies_hq.is_none() {
            return Err(TerritoryError::MissingHq(
                "missing Allies HQ region".to_owned(),
            ));
        }

        let mut unique_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (a_id, b_id) in raw_links {
            let &a = region_index_by_id.get(a_id.trim()).ok_or_else(|| {
                TerritoryError::InvalidLink(format!("unknown link endpoint '{a_id}'"))
            })?;
            let &b = region_index_by_id.get(b_id.trim()).ok_or_else(|| {
                TerritoryError::InvalidLink(format!("unknown link endpoint '{b_id}'"))
            })?;
            if a == b {
                return Err(TerritoryError::InvalidLink(format!(
                    "self-loop link on region '{a_id}'"
                )));
            }
            let edge = if a < b { (a, b) } else { (b, a) };
            unique_edges.insert(edge);
        }

        // In Conquest, if no explicit links were authored we keep links empty (mode is fully
        // connected by rule); explicit links are still preserved for optional map display.
        let links: Vec<(usize, usize)> = unique_edges.into_iter().collect();
        for &(a, b) in &links {
            regions[a].neighbors.push(b);
            regions[b].neighbors.push(a);
        }
        for region in &mut regions {
            region.neighbors.sort_unstable();
            region.neighbors.dedup();
        }

        let frontline_chain = if mode == TerritoryMode::Frontline {
            build_frontline_chain(
                &regions,
                axis_hq.unwrap_or(0),
                allies_hq.unwrap_or(regions.len() - 1),
            )
        } else {
            Vec::new()
        };

        let initial_tickets = if mode == TerritoryMode::Conquest {
            config.conquest_initial_tickets as f32
        } else {
            0.0
        };

        let mut engine = Self {
            mode,
            config,
            regions,
            region_index_by_id,
            links,
            frontline_chain,
            axis_tickets: initial_tickets,
            allies_tickets: initial_tickets,
            axis_score: 0,
            allies_score: 0,
            dominance_hold_team: EntityTeam::Neutral,
            dominance_hold_ms: 0,
            elapsed_match_ms: 0,
            outcome: None,
            forward_spawns: BTreeMap::new(),
            next_forward_spawn_id: 1,
            rally_points: BTreeMap::new(),
            fireteams: ExpandedFireteamManager::new(),
            events: Vec::new(),
            revision: 1,
            last_encoded_revision: 0,
            last_encoded_ms: None,
            discrete_dirty: true,
            smooth_dirty: false,
            cached_base_spawns: [Vec::new(), Vec::new()],
            cached_base_spawns_rev: [0, 0],
        };
        let _ = engine.recompute_supply(false);
        Ok(engine)
    }

    /// Build a [`TerritoryEngine`] directly from a compiled [`EgwManifest`], extracting
    /// `territory_capture_point` and player spawn entities from `manifest.entity_string`.
    pub fn from_egw_manifest(
        manifest: &EgwManifest,
        mode: TerritoryMode,
        config: TerritoryConfig,
    ) -> Result<Self, TerritoryError> {
        let mut capture_points_by_region: BTreeMap<String, Vec<CapturePointDef>> = BTreeMap::new();
        let mut raw_spawns: Vec<RegionSpawnPoint> = Vec::new();

        for ent in parse_entity_maps(&manifest.entity_string) {
            let Some(classname) = ent.get("classname").map(String::as_str) else {
                continue;
            };
            if classname.eq_ignore_ascii_case("territory_capture_point") {
                let Some(region_id) = ent
                    .get("region_id")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let point_name = ent
                    .get("point_name")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("A")
                    .to_owned();
                let mins = ent.get("mins").and_then(|s| parse_vec3(s));
                let maxs = ent.get("maxs").and_then(|s| parse_vec3(s));
                let radius = ent
                    .get("radius")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|r| r.is_finite() && *r >= 32.0)
                    .unwrap_or(DEFAULT_CAPTURE_POINT_RADIUS);

                let def = if let (Some(b_mins), Some(b_maxs)) = (mins, maxs) {
                    CapturePointDef::volume(point_name, b_mins, b_maxs)
                } else if let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) {
                    CapturePointDef::spherical(point_name, origin, radius)
                } else {
                    continue;
                };
                capture_points_by_region
                    .entry(region_id.to_owned())
                    .or_default()
                    .push(def);
            } else if classname.eq_ignore_ascii_case("team_CTF_redspawn")
                || classname.eq_ignore_ascii_case("team_CTF_bluespawn")
                || classname.eq_ignore_ascii_case("info_player_deathmatch")
            {
                let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) else {
                    continue;
                };
                let yaw_deg = ent
                    .get("angle")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0);
                let preferred_team = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
                    EntityTeam::Axis
                } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
                    EntityTeam::Allies
                } else {
                    EntityTeam::Neutral
                };
                raw_spawns.push(RegionSpawnPoint {
                    origin,
                    yaw_deg,
                    preferred_team,
                });
            }
        }

        let mut region_defs = Vec::with_capacity(manifest.territories.len());
        for region in &manifest.territories {
            let hq_team = parse_hq_team_opt(region.is_hq_team.as_deref());
            let mins = Vec3::from_array(region.mins);
            let maxs = Vec3::from_array(region.maxs);
            let spawns = raw_spawns
                .iter()
                .copied()
                .filter(|sp| point_in_aabb(sp.origin, mins, maxs))
                .collect();
            let capture_points = capture_points_by_region
                .remove(&region.id)
                .unwrap_or_default();
            region_defs.push(TerritoryRegionDef {
                id: region.id.clone(),
                name: region.name.clone(),
                mins,
                maxs,
                hq_team,
                initial_owner: hq_team.unwrap_or(EntityTeam::Neutral),
                capture_points,
                spawns,
            });
        }

        Self::new(mode, config, region_defs, manifest.territory_links.clone())
    }
}

fn build_frontline_chain(
    regions: &[TerritoryRegionState],
    axis_hq: usize,
    allies_hq: usize,
) -> Vec<usize> {
    let mut prev: Vec<Option<usize>> = vec![None; regions.len()];
    let mut visited = vec![false; regions.len()];
    let mut queue = VecDeque::new();
    visited[axis_hq] = true;
    queue.push_back(axis_hq);

    while let Some(cur) = queue.pop_front() {
        if cur == allies_hq {
            break;
        }
        for &nbr in &regions[cur].neighbors {
            if !visited[nbr] {
                visited[nbr] = true;
                prev[nbr] = Some(cur);
                queue.push_back(nbr);
            }
        }
    }

    if visited[allies_hq] {
        let mut path = Vec::new();
        let mut cur = Some(allies_hq);
        while let Some(node) = cur {
            path.push(node);
            cur = prev[node];
        }
        path.reverse();
        return path;
    }

    (0..regions.len()).collect()
}

fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    pos.is_finite()
        && pos.x >= mins.x
        && pos.x <= maxs.x
        && pos.y >= mins.y
        && pos.y <= maxs.y
        && pos.z >= mins.z
        && pos.z <= maxs.z
}

fn parse_entity_maps(entity_string: &str) -> Vec<BTreeMap<String, String>> {
    let tokens = tokenize_entity_string(entity_string);
    let mut entities = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = BTreeMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].clone();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            entities.push(map);
        }
    }
    entities
}
