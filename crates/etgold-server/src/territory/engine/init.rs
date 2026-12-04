use std::collections::{BTreeMap, BTreeSet, VecDeque};

use etgold_bsp::{EgwManifest, MAX_EGW_TERRITORIES, parse_vec3};
use etgold_physics::{CollisionWorld, MASK_SOLID};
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
                    min_players: pt.min_players,
                    synthesized: false,
                });
            }
            // Ensure capturable regions have at least one capture point at their center.
            let hq_capturable = mode != TerritoryMode::Conquest && config.allow_hq_capture;
            if capture_points.is_empty() && (def.hq_team.is_none() || hq_capturable) {
                let mut center = (def.mins + def.maxs) * 0.5;
                // Region AABBs commonly span full skybox height (e.g. -1024..4096), so anchor
                // synthesized fallback points near the region's spawns when available rather than
                // floating in mid-air until world collision grounding runs.
                if !def.spawns.is_empty() {
                    let sum_z: f32 = def.spawns.iter().map(|sp| sp.origin.z).sum();
                    let avg_z = sum_z / def.spawns.len() as f32;
                    if avg_z.is_finite() {
                        center.z = avg_z;
                    }
                }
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
                    min_players: 0,
                    synthesized: true,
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
                active: true,
                min_players: 0,
                forward_spawns_open: true,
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
            all_links: links.clone(),
            links,
            link_min_players: BTreeMap::new(),
            population_applied: None,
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
        let _ = engine.recompute_supply(false, &[]);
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
        let mut region_min_players: BTreeMap<String, u16> = BTreeMap::new();
        let mut link_min_players: Vec<(String, String, u16)> = Vec::new();

        for ent in parse_entity_maps(&manifest.entity_string) {
            let Some(classname) = ent.get("classname").map(String::as_str) else {
                continue;
            };
            if classname.eq_ignore_ascii_case("territory_region") {
                let min_players = parse_min_players(&ent, classname);
                if min_players > 0
                    && let Some(id) = ent
                        .get("region_id")
                        .or_else(|| ent.get("targetname"))
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                {
                    region_min_players.insert(id.to_owned(), min_players);
                }
            } else if classname.eq_ignore_ascii_case("territory_link") {
                let min_players = parse_min_players(&ent, classname);
                if min_players > 0
                    && let (Some(a), Some(b)) = (ent.get("from_region"), ent.get("to_region"))
                {
                    link_min_players.push((a.trim().to_owned(), b.trim().to_owned(), min_players));
                }
            } else if classname.eq_ignore_ascii_case("territory_capture_point") {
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
                }
                .with_min_players(parse_min_players(&ent, classname));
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

        let mut engine = Self::new(mode, config, region_defs, manifest.territory_links.clone())?;
        engine.set_min_players_thresholds(&region_min_players, &link_min_players);
        Ok(engine)
    }

    /// Snap auto-synthesized capture points (regions without explicit `territory_capture_point`
    /// entities, such as capturable HQs) down onto solid world geometry so their flagpoles,
    /// perimeter stakes, HUD markers, and capture checks sit on the ground rather than mid-air.
    pub fn ground_synthesized_capture_points(&mut self, world: &dyn CollisionWorld) {
        for region in &mut self.regions {
            let min_z = region.mins.z;
            let top_z = (region.maxs.z - 16.0).max(min_z + 1.0);
            for pt in &mut region.capture_points {
                if !pt.synthesized || !pt.origin.is_finite() {
                    continue;
                }
                let x = pt.origin.x;
                let y = pt.origin.y;
                let end = Vec3::new(x, y, min_z);
                // First trace from just above the initial Z estimate (spawn elevation when known)
                // to avoid landing on high overhangs or roofs above an open courtyard.
                let near_start = Vec3::new(x, y, (pt.origin.z + 192.0).min(top_z));
                let tr = world.box_trace(near_start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
                if !tr.start_solid && tr.fraction < 1.0 && tr.end_pos.z.is_finite() {
                    pt.origin.z = tr.end_pos.z;
                    continue;
                }
                // Fall back to a full-column downward sweep from the top of the region volume.
                let sky_start = Vec3::new(x, y, top_z);
                let tr = world.box_trace(sky_start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
                if !tr.start_solid && tr.fraction < 1.0 && tr.end_pos.z.is_finite() {
                    pt.origin.z = tr.end_pos.z;
                }
            }
        }
    }

    /// Install small-population `min_players` thresholds for regions (by id) and links (by
    /// endpoint ids). Unknown ids are logged and ignored. HQ regions are never disabled.
    pub fn set_min_players_thresholds(
        &mut self,
        regions: &BTreeMap<String, u16>,
        links: &[(String, String, u16)],
    ) {
        for (id, &min_players) in regions {
            let Some(&idx) = self.region_index_by_id.get(id.as_str()) else {
                tracing::warn!(region = %id, "min_players on unknown territory_region; ignored");
                continue;
            };
            if self.regions[idx].hq_team.is_some() {
                tracing::warn!(region = %id, "min_players on an HQ region is ignored");
                continue;
            }
            self.regions[idx].min_players = min_players;
        }
        for (a, b, min_players) in links {
            let (Some(&ia), Some(&ib)) = (
                self.region_index_by_id.get(a.as_str()),
                self.region_index_by_id.get(b.as_str()),
            ) else {
                tracing::warn!(
                    from = %a,
                    to = %b,
                    "min_players on unknown territory_link; ignored"
                );
                continue;
            };
            let edge = if ia < ib { (ia, ib) } else { (ib, ia) };
            let slot = self.link_min_players.entry(edge).or_insert(0);
            *slot = (*slot).max(*min_players);
        }
    }

    /// Active player count the small-population layout was evaluated with this round, if any.
    #[must_use]
    pub const fn population_applied(&self) -> Option<usize> {
        self.population_applied
    }

    /// `true` when any region, link or capture point carries a `min_players` threshold.
    #[must_use]
    pub fn has_min_players_layout(&self) -> bool {
        !self.link_min_players.is_empty()
            || self
                .regions
                .iter()
                .any(|r| r.min_players > 0 || r.capture_points.iter().any(|p| p.min_players > 0))
    }

    /// Evaluate the small-population layout once at match / round start (never mid-match).
    ///
    /// With `active_players` below an element's `min_players`:
    /// - a region becomes inactive (forced neutral, uncapturable, no links, no spawns);
    /// - a link is dropped from the lattice (and so is every link touching an inactive region);
    /// - a capture point is removed from its region. A non-HQ region left without capture
    ///   points becomes inactive too.
    ///
    /// Later calls in the same round are ignored. Returns the number of inactive regions.
    pub fn apply_min_players(&mut self, active_players: usize) -> usize {
        if self.population_applied.is_some() {
            return self.regions.iter().filter(|r| !r.active).count();
        }
        self.population_applied = Some(active_players);
        if !self.has_min_players_layout() {
            return 0;
        }
        let below = |min: u16| min > 0 && active_players < usize::from(min);

        let mut changed = false;
        for region in &mut self.regions {
            let had_points = !region.capture_points.is_empty();
            let before = region.capture_points.len();
            region.capture_points.retain(|pt| !below(pt.min_players));
            if region.capture_points.len() != before {
                changed = true;
                for (i, pt) in region.capture_points.iter_mut().enumerate() {
                    pt.point_index = i;
                }
            }
            let starved = had_points && region.capture_points.is_empty();
            if region.hq_team.is_none() && (below(region.min_players) || starved) {
                region.active = false;
                region.owner = EntityTeam::Neutral;
                region.contested = false;
                region.capture_points.clear();
                changed = true;
            }
        }

        let links: Vec<(usize, usize)> = self
            .all_links
            .iter()
            .copied()
            .filter(|&(a, b)| {
                self.regions[a].active
                    && self.regions[b].active
                    && !below(self.link_min_players.get(&(a, b)).copied().unwrap_or(0))
            })
            .collect();
        if links != self.links {
            changed = true;
        }
        self.links = links;
        for region in &mut self.regions {
            region.neighbors.clear();
        }
        for &(a, b) in &self.links {
            self.regions[a].neighbors.push(b);
            self.regions[b].neighbors.push(a);
        }
        for region in &mut self.regions {
            region.neighbors.sort_unstable();
        }
        if self.mode == TerritoryMode::Frontline {
            let axis_hq = self
                .regions
                .iter()
                .position(|r| r.hq_team == Some(EntityTeam::Axis))
                .unwrap_or(0);
            let allies_hq = self
                .regions
                .iter()
                .position(|r| r.hq_team == Some(EntityTeam::Allies))
                .unwrap_or(self.regions.len().saturating_sub(1));
            self.frontline_chain = build_frontline_chain(&self.regions, axis_hq, allies_hq);
        }

        let inactive: Vec<usize> = self
            .regions
            .iter()
            .filter(|r| !r.active)
            .map(|r| r.index)
            .collect();
        for &idx in &inactive {
            self.destroy_forward_spawns_in_region_not_owned_by(idx, EntityTeam::Neutral);
        }
        let _ = self.recompute_supply(false, &[]);
        if changed {
            self.mark_discrete_dirty();
        }
        tracing::info!(
            active_players,
            inactive_regions = inactive.len(),
            links = self.links.len(),
            "territory small-population layout applied"
        );
        inactive.len()
    }

    /// `true` when region `idx` takes part in this round (see [`Self::apply_min_players`]).
    #[must_use]
    pub fn is_region_active(&self, idx: usize) -> bool {
        self.regions.get(idx).is_some_and(|r| r.active)
    }
}

/// Parse an entity's optional `min_players` key (`0` when absent; invalid values warn and fall
/// back to `0`).
fn parse_min_players(ent: &BTreeMap<String, String>, classname: &str) -> u16 {
    let Some(raw) = ent.get("min_players").map(|s| s.trim()) else {
        return 0;
    };
    if raw.is_empty() {
        return 0;
    }
    match raw.parse::<u32>() {
        Ok(v) => u16::try_from(v).unwrap_or(u16::MAX),
        Err(_) => {
            tracing::warn!(classname, value = raw, "invalid min_players; treating as 0");
            0
        }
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
