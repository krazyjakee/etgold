//! Teammate HUD data feeds: the `sc0` / `sc1` scoreboard answer to `score`
//! (`g_cmds.c:G_SendScore`), the periodic `tinfo` team overlay
//! (`g_team.c:CheckTeamStatus` / `TeamplayInfoMessage`), and the `entnfo` command map / compass
//! feed (`g_teammapdata.c:G_UpdateTeamMapData` / `G_SendMapEntityInfo`) with `ME_PLAYER`,
//! `ME_PLAYER_REVIVE`, `ME_PLAYER_OBJECTIVE`, `ME_LANDMINE`, enemies & enemy vehicles currently
//! seen by another teammate, radar sweeps and targets actively spotted with `+activate` / `spot`,
//! all in one message per client.
//!
//! Formats follow the ET:Legacy game module the client profile parses
//! (`etgold-cgame` `parse_scores` / `parse_team_info` / `parse_map_entities`).

#[cfg(test)]
mod tests;
mod wire;

use std::collections::{HashMap, HashSet};

use etgold_physics::{
    CollisionWorld, MASK_SHOT, STAND_MAXS, STAND_MINS, VehicleType, angle_vectors,
    vehicle_world_bounds_with_spec,
};
use glam::Vec3;

use self::wire::{
    ME_ENEMY_VEHICLE, ME_LANDMINE, ME_PLAYER, ME_PLAYER_OBJECTIVE, ME_PLAYER_REVIVE,
    ME_RADAR_CONTACT, ME_SPOTTED_ENEMY, ME_SPOTTED_VEHICLE, MapEntity, TeamInfoRow, entnfo_command,
    in_limbo, tinfo_commands,
};
use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::objectives::{MapObjectives, ObjectiveEffect};
use crate::vehicles::combat::GIB_HEALTH;
use crate::vehicles::objective_feedback::MAX_OID_TRIGGERS;
use crate::vehicles::player::NativePlayer;
use crate::vehicles::{OrdnanceKind, ray_aabb_distance};

/// `PW_REDFLAG` / `PW_BLUEFLAG`: carrying an objective.
const PW_REDFLAG: usize = 5;
const PW_BLUEFLAG: usize = 6;

/// `g_teamInfoUpdateRate` default: `CheckTeamStatus` sends `tinfo` once this much has passed.
const TEAM_INFO_UPDATE_MS: i32 = 1_000;
/// `G_UpdateTeamMapData` refresh and `pers.lastCCPulseTime` (`G_SendMapEntityInfo`) period.
const MAP_ENTITY_UPDATE_MS: i32 = 1_000;
/// `G_SetupFrustum`: `2 * atan(0.75 * tan(90 / 2) * 16 / 9)`, the teammate LOS spotting frustum.
const TEAM_LOS_FRUSTUM_DEG: f32 = 106.27;
/// Maximum crosshair spotting range when pressing `+activate` (`F`) or `spot` (Quake units).
const SPOT_MAX_RANGE: f32 = 8_192.0;
/// How long an actively spotted enemy or vehicle stays highlighted on the team's minimap (ms).
const SPOT_DURATION_MS: i32 = 8_000;
/// Minimum interval between active spot callouts per player (ms).
const SPOT_COOLDOWN_MS: i32 = 1_000;
/// Minimum interval between forced full `entnfo` sweeps triggered by active `spot` callouts
/// (coalesces simultaneous spots so spamming `spot` cannot trigger 20 Hz full-map LOS storms).
const FORCE_ENTNFO_MIN_INTERVAL_MS: i32 = 150;
/// `level.ccLayers`: native maps have no command map layers (no `z` per entity).
const CC_LAYERS: bool = false;
/// Minimum total living players before staggering the 1 Hz teammate LOS sweep across ticks.
/// Small lobbies and unit tests finish in microseconds in one pass; 16–256p matches time-slice
/// viewers across the 1000 ms refresh window to eliminate periodic 1 Hz tick spikes.
const LOS_STAGGER_MIN_PLAYERS: usize = 9;
/// Number of tick slices across which a staggered teammate LOS sweep distributes its viewers
/// (at 20 Hz, 16 slices complete in ~800 ms, before the 1000 ms `entnfo` publish boundary).
const LOS_SWEEP_SLICES: usize = 16;

/// Target actively spotted by a teammate for the team minimap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::vehicles) enum SpottedTarget {
    Player(i32),
    Vehicle(i32),
}

/// Active timed spot record for one team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveSpot {
    expires_at_ms: i32,
}

/// Precomputed PVS leaf `(cluster, area)` for a single 3D point.
#[derive(Debug, Clone, Copy, Default)]
struct CachedPvsPoint {
    cluster: i32,
    area: i32,
}

impl CachedPvsPoint {
    #[inline]
    fn sample(world: &dyn CollisionWorld, point: Vec3, has_clusters: bool) -> Self {
        if !point.is_finite() {
            return Self {
                cluster: -1,
                area: -1,
            };
        }
        let leaf = world.point_leafnum(point);
        if has_clusters {
            Self {
                cluster: world.leaf_cluster(leaf),
                area: world.leaf_area(leaf),
            }
        } else {
            Self {
                cluster: 0,
                area: world.leaf_area(leaf),
            }
        }
    }
}

/// Precomputed PVS samples for one [`PlayerLosEntry`] (`eye`, `origin`, `head`, `feet`).
#[derive(Debug, Clone, Copy, Default)]
struct PlayerPvsEntry {
    eye: CachedPvsPoint,
    origin: CachedPvsPoint,
    head: CachedPvsPoint,
    feet: CachedPvsPoint,
}

/// Precomputed PVS samples for one [`VehicleLosTarget`] (`center`, `roof`).
#[derive(Debug, Clone, Copy, Default)]
struct VehiclePvsEntry {
    center: CachedPvsPoint,
    roof: CachedPvsPoint,
}

/// Incremental time-sliced teammate LOS sweep state + reusable scratch buffers so large servers
/// amortize the `O(N^2)` teammate spotting work smoothly across ticks with zero per-sweep heap
/// churn.
#[derive(Debug, Clone, Default)]
struct IncrementalLosSweep {
    active: bool,
    has_clusters: bool,
    active_slots: [bool; 2],
    sole_human: [Option<i32>; 2],
    cursor: [usize; 2],
    team_players: [Vec<PlayerLosEntry>; 2],
    team_player_pvs: [Vec<PlayerPvsEntry>; 2],
    vehicle_targets: Vec<VehicleLosTarget>,
    vehicle_pvs: Vec<VehiclePvsEntry>,
    player_sightings: [Vec<Option<TeamSighting>>; 2],
    player_spotted: [Vec<bool>; 2],
    player_saturated: [Vec<bool>; 2],
    remaining_players: [usize; 2],
    vehicle_sightings: [Vec<Option<TeamSighting>>; 2],
    vehicle_saturated: [Vec<bool>; 2],
    remaining_vehicles: [usize; 2],
}

/// Per-level feed bookkeeping.
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct TeamFeedsState {
    last_frame_ms: i32,
    /// `level.lastTeamLocationTime`.
    last_team_location_ms: i32,
    /// `level.tinfoAxis` / `level.tinfoAllies`: the last `tinfo` sent, to skip unchanged ones.
    tinfo_sent: [String; 2],
    /// `level.lastMapEntityUpdate`.
    last_map_update_ms: i32,
    /// Clients whose last `entnfo` listed something (they get one empty `entnfo` to clear).
    entnfo_live: HashSet<i32>,
    /// `pers.enterTime` per client.
    enter_ms: HashMap<i32, i32>,
    /// `[Axis, Allies]` actively spotted enemy players / vehicles (`expires_at_ms`).
    active_spots: [HashMap<SpottedTarget, ActiveSpot>; 2],
    radar: [RadarSweep; 2],
    /// Last successful active spot time per spotter client (anti-spam cooldown).
    last_spot_ms: HashMap<i32, i32>,
    /// Set when a fresh active spot lands so `entnfo` pushes once the coalesce interval elapses.
    force_entnfo_update: bool,
    /// `true` once at least one `entnfo` sweep has run on this level.
    has_sent_entnfo: bool,
    /// Staggered incremental teammate LOS sweep and scratch buffers.
    los_sweep: IncrementalLosSweep,
    lists_scratch: [Vec<MapEntity>; 2],
    contacts_scratch: [Vec<EnemyContact>; 2],
    visible_contacts_scratch: Vec<MapEntity>,
    tinfo_rows_scratch: Vec<TeamInfoRow>,
    tinfo_recipients_scratch: Vec<i32>,
}

/// Sightings of one enemy target by members of a viewing team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TeamSighting {
    first_viewer: i32,
    viewer_count: u16,
}

impl TeamSighting {
    #[cfg(test)]
    fn record(map: &mut HashMap<i32, Self>, target_id: i32, viewer: i32) {
        let mut slot = map.get(&target_id).copied();
        Self::record_slot(&mut slot, viewer);
        if let Some(updated) = slot {
            map.insert(target_id, updated);
        }
    }

    #[inline]
    fn record_slot(slot: &mut Option<Self>, viewer: i32) {
        match slot {
            Some(s) => {
                if s.first_viewer != viewer {
                    s.viewer_count = s.viewer_count.saturating_add(1);
                }
            }
            None => {
                *slot = Some(Self {
                    first_viewer: viewer,
                    viewer_count: 1,
                });
            }
        }
    }

    /// `true` when at least one teammate *other than* `recipient` sees this target.
    const fn seen_by_other_teammate(self, recipient: i32) -> bool {
        self.viewer_count >= 2 || (self.viewer_count == 1 && self.first_viewer != recipient)
    }

    /// `true` when additional sightings can no longer change visibility for any human on the team.
    const fn is_saturated(self, sole_human: Option<i32>) -> bool {
        self.viewer_count >= 2
            || match sole_human {
                Some(human) => self.first_viewer != human,
                None => false,
            }
    }
}

/// One candidate enemy contact for a viewing team.
#[derive(Debug, Clone, Copy, PartialEq)]
struct EnemyContact {
    entity: MapEntity,
    /// Actively spotted via `+activate` / `spot`: visible to the whole team (including spotter).
    actively_spotted: bool,
    /// Teammate LOS record when not actively spotted.
    sighting: Option<TeamSighting>,
}

/// Precomputed living on-map player data for the per-viewer LOS pass (eliminates inner-loop
/// `HashMap` lookups across up to `64 × 64` team pairs).
#[derive(Debug, Clone, Copy)]
struct PlayerLosEntry {
    cid: i32,
    origin: Vec3,
    head: Vec3,
    feet: Vec3,
    yaw: i32,
    eye: Vec3,
    angles: Vec3,
    is_sole_human: bool,
}

/// Sample enemy players every two seconds. Keep the previous sweep between
/// map updates so a manual spot cannot force a fresh scan.
#[derive(Debug, Clone, Default)]
struct RadarSweep {
    next_ms: i32,
    contacts: Vec<MapEntity>,
}

impl RadarSweep {
    fn update(
        &mut self,
        now: i32,
        team: EntityTeam,
        objectives: &MapObjectives,
        enemies: &[PlayerLosEntry],
        world: &dyn CollisionWorld,
    ) {
        let regions = objectives.regions();
        let dishes = objectives.objectives().iter().filter_map(|o| {
            if o.def.effect != ObjectiveEffect::RadarIntel || !o.is_built() {
                return None;
            }
            let (_, region) = regions.by_id(o.def.region_id.as_deref()?)?;
            if region.inactive || region.owner != team {
                return None;
            }
            // Observe from just above the dish's own collision hull.
            let top = o
                .def
                .solid_boxes
                .iter()
                .map(|(_, hi)| hi.z)
                .fold(0., f32::max);
            Some(o.def.origin + Vec3::Z * (top + 4.))
        });
        let mut dishes = dishes.peekable();
        if dishes.peek().is_none() {
            self.contacts.clear();
            self.next_ms = now;
            return;
        }
        if now < self.next_ms {
            self.contacts
                .retain(|c| enemies.iter().any(|p| p.cid == c.ent_num));
            return;
        }
        let dishes: Vec<_> = dishes.collect();
        self.next_ms = now.saturating_add(2_000);
        self.contacts.clear();
        let mut covered = vec![false; regions.regions().len()];
        for &(a, b) in regions.links() {
            for (from, to) in [(a, b), (b, a)] {
                if let Some(Some(r)) = regions.regions().get(from)
                    && !r.inactive
                    && r.owner == team
                    && let Some(Some(target)) = regions.regions().get(to)
                    && !target.inactive
                {
                    covered[to] = true;
                }
            }
        }
        for p in enemies {
            if regions.region_at(p.origin).is_some_and(|idx| covered[idx])
                && dishes.iter().any(|&eye| {
                    visible_point_player(
                        world,
                        etgold_physics::ENTITYNUM_NONE,
                        p.cid,
                        eye,
                        p.origin,
                    )
                })
            {
                self.contacts.push(MapEntity {
                    ent_num: p.cid,
                    kind: ME_RADAR_CONTACT,
                    org: p.origin,
                    yaw: p.yaw,
                    data: p.cid,
                });
            }
        }
    }
}

/// Precomputed enemy vehicle bounds for the per-viewer LOS pass.
#[derive(Debug, Clone, Copy)]
struct VehicleLosTarget {
    entity_num: i32,
    enemy_for: [bool; 2],
    center: Vec3,
    roof: Vec3,
    radius: f32,
}

/// Precomputed four-plane view frustum (`g_teammapdata.c:G_SetupFrustum`).
#[derive(Debug, Clone, Copy)]
struct ViewFrustum {
    eye: Vec3,
    planes: [Vec3; 4],
}

impl ViewFrustum {
    fn new(eye: Vec3, view_angles: Vec3, fov_deg: f32) -> Self {
        let (forward, right, up) = angle_vectors(view_angles);
        let (xs, xc) = (fov_deg.to_radians() * 0.5).sin_cos();
        Self {
            eye,
            planes: [
                forward * xs + right * xc,
                forward * xs - right * xc,
                forward * xs + up * xc,
                forward * xs - up * xc,
            ],
        }
    }

    /// `G_CullPointAndRadius` (radius 0): `point` lies strictly inside all four side planes.
    fn contains_point(&self, point: Vec3) -> bool {
        let d = point - self.eye;
        self.planes.iter().all(|n| n.dot(d) > 0.0)
    }

    /// Conservative sphere-frustum intersection test (all plane normals are unit-length): if
    /// `false`, no point within `radius` of `center` can pass [`Self::contains_point`].
    #[inline]
    fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        let d = center - self.eye;
        let neg_r = -radius;
        self.planes.iter().all(|n| n.dot(d) > neg_r)
    }
}

/// `mapEntityData[0]` (Axis) / `[1]` (Allies).
const fn team_slot(team: EntityTeam) -> Option<usize> {
    match team {
        EntityTeam::Axis => Some(0),
        EntityTeam::Allies => Some(1),
        EntityTeam::Neutral => None,
    }
}

#[cfg(test)]
fn in_view_frustum(eye: Vec3, view_angles: Vec3, fov_deg: f32, point: Vec3) -> bool {
    ViewFrustum::new(eye, view_angles, fov_deg).contains_point(point)
}

/// g_teammapdata.c:G_VisibleFromBinoculars (the frustum test done by the caller): `point` is in
/// the PVS of `eye` and a `MASK_SHOT` line reaches it or stops on `target`.
fn visible_point(
    world: &dyn CollisionWorld,
    viewer: i32,
    target: i32,
    eye: Vec3,
    point: Vec3,
) -> bool {
    if !world.in_pvs(eye, point) {
        return false;
    }
    let tr = world.trace_world_and_entities(
        eye,
        point,
        Vec3::ZERO,
        Vec3::ZERO,
        viewer,
        MASK_SHOT,
        false,
    );
    tr.fraction >= 1.0 || tr.entity_num == target
}

/// Fast PVS visibility test using precomputed `(cluster, area)` samples and the viewer's cached
/// cluster PVS row (`O(1)` bit test + `areas_connected`).
#[inline]
fn cached_pvs_visible(
    world: &dyn CollisionWorld,
    has_clusters: bool,
    viewer_pvs: CachedPvsPoint,
    viewer_row: Option<&[u8]>,
    target_pvs: CachedPvsPoint,
) -> bool {
    if has_clusters {
        if viewer_pvs.cluster < 0 || target_pvs.cluster < 0 {
            return false;
        }
        if let Some(row) = viewer_row {
            let c2 = target_pvs.cluster as usize;
            let byte = c2 >> 3;
            if byte >= row.len() || (row[byte] & (1u8 << (c2 & 7))) == 0 {
                return false;
            }
        }
        world.areas_connected(viewer_pvs.area, target_pvs.area)
    } else if viewer_pvs.area >= 0 && target_pvs.area >= 0 {
        world.areas_connected(viewer_pvs.area, target_pvs.area)
    } else {
        true
    }
}

/// Visibility test using cached viewer/target PVS samples before issuing a `MASK_SHOT` ray trace.
#[inline]
#[allow(clippy::too_many_arguments)]
fn visible_point_cached(
    world: &dyn CollisionWorld,
    has_clusters: bool,
    viewer: i32,
    target: i32,
    eye: Vec3,
    viewer_pvs: CachedPvsPoint,
    viewer_row: Option<&[u8]>,
    point: Vec3,
    target_pvs: CachedPvsPoint,
) -> bool {
    if !cached_pvs_visible(world, has_clusters, viewer_pvs, viewer_row, target_pvs) {
        return false;
    }
    let tr = world.trace_world_and_entities(
        eye,
        point,
        Vec3::ZERO,
        Vec3::ZERO,
        viewer,
        MASK_SHOT,
        false,
    );
    tr.fraction >= 1.0 || tr.entity_num == target
}

/// Visibility test for living player targets: checks `in_pvs` first, then performs a single
/// `MASK_SHOT` `trace_world_and_entities` (avoiding a duplicate static world ray trace).
#[inline]
fn visible_point_player(
    world: &dyn CollisionWorld,
    viewer: i32,
    target: i32,
    eye: Vec3,
    point: Vec3,
) -> bool {
    visible_point(world, viewer, target, eye, point)
}

/// g_teammapdata.c:G_UpdateTeamMapData_Player: a player's entry (`ps.origin`,
/// `(int)viewangles[YAW]`), `ME_PLAYER_REVIVE` while wounded.
fn player_map_entity(client_num: i32, p: &NativePlayer) -> MapEntity {
    let kind = if p.health <= 0 {
        ME_PLAYER_REVIVE
    } else if p.wire_ps.powerups[PW_REDFLAG] != 0 || p.wire_ps.powerups[PW_BLUEFLAG] != 0 {
        ME_PLAYER_OBJECTIVE
    } else {
        ME_PLAYER
    };
    MapEntity {
        ent_num: client_num,
        kind,
        org: p.pm_ps.origin,
        yaw: p.pm_ps.view_angles.y as i32,
        data: client_num,
    }
}

/// Only the team able to restore the crossing gets a construction icon. Its OID
/// slot resolves to the same label and position as the generic objective marker.
fn append_bridge_markers(
    objectives: &crate::objectives::MapObjectives,
    active_slots: [bool; 2],
    lists: &mut [Vec<MapEntity>; 2],
) {
    for (index, bridge) in objectives
        .objectives()
        .iter()
        .take(MAX_OID_TRIGGERS)
        .enumerate()
    {
        if bridge.def.effect != crate::objectives::ObjectiveEffect::Bridge {
            continue;
        }
        let team = objectives.builder_team(index);
        if let Some(slot) = team_slot(team)
            && active_slots[slot]
            && objectives.can_build(index, team)
        {
            lists[slot].push(MapEntity {
                ent_num: bridge.base_entity.or(bridge.built_entity).unwrap_or(0),
                kind: wire::ME_CONSTRUCT,
                org: bridge.def.origin,
                yaw: 0,
                data: index as i32,
            });
        }
    }
}

impl NativeVehicleGameHost {
    /// Client command hook: `score` (g_cmds.c:Cmd_Score_f, answered by `G_SendScore`) and
    /// `spot` (crosshair target spotting for the team minimap). Returns `false` for any other
    /// command.
    pub(super) fn handle_team_feeds_command(
        &mut self,
        client_num: i32,
        cmd: &str,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if cmd.eq_ignore_ascii_case("score") {
            for line in self.scoreboard_commands() {
                engine.send_server_command(client_num, &line);
            }
            return true;
        }
        if cmd.eq_ignore_ascii_case("spot") {
            let world = engine.collision_world();
            self.try_spot_target(client_num, self.last_frame_time, world);
            return true;
        }
        false
    }

    /// Per-frame hook (`G_RunFrame` -> `CheckTeamStatus` / `G_UpdateTeamMapData`, and the
    /// `ClientThink_real` `entnfo` pulse).
    pub(super) fn team_feeds_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if level_time < self.team_feeds.last_frame_ms {
            // A new level restarted the clock.
            self.team_feeds = TeamFeedsState::default();
        }
        self.team_feeds.last_frame_ms = level_time;

        let tinfo_due =
            level_time.saturating_sub(self.team_feeds.last_team_location_ms) > TEAM_INFO_UPDATE_MS;
        let elapsed_since_map = level_time.saturating_sub(self.team_feeds.last_map_update_ms);
        let entnfo_due = elapsed_since_map >= MAP_ENTITY_UPDATE_MS
            || (self.team_feeds.force_entnfo_update
                && (!self.team_feeds.has_sent_entnfo
                    || elapsed_since_map >= FORCE_ENTNFO_MIN_INTERVAL_MS));

        if tinfo_due || entnfo_due {
            let players = &self.players;
            let feeds = &mut self.team_feeds;
            feeds.enter_ms.retain(|cid, _| players.contains_key(cid));
            feeds.entnfo_live.retain(|cid| players.contains_key(cid));
            feeds
                .last_spot_ms
                .retain(|cid, _| players.contains_key(cid));
            for &cid in players.keys() {
                feeds.enter_ms.entry(cid).or_insert(level_time);
            }
            for team_spots in &mut feeds.active_spots {
                team_spots.retain(|_, spot| level_time < spot.expires_at_ms);
            }
        }
        if tinfo_due {
            self.team_feeds.last_team_location_ms = level_time;
            self.send_team_info(EntityTeam::Axis, engine);
            self.send_team_info(EntityTeam::Allies, engine);
        }
        if entnfo_due {
            self.team_feeds.force_entnfo_update = false;
            self.team_feeds.has_sent_entnfo = true;
            self.team_feeds.last_map_update_ms = level_time;
            self.send_map_entity_info(engine);
        } else if self.players.len() >= LOS_STAGGER_MIN_PLAYERS {
            // Amortize the 1 Hz teammate LOS sweep across ticks on large servers so there is no
            // periodic 1 Hz LOS spike on the `entnfo` publish tick.
            self.step_staggered_los_sweep(level_time, engine.collision_world());
        }
    }

    /// g_team.c:TeamplayInfoMessage for `team`: sent to its human members when it changed.
    /// The location is the player's integer origin (ET:Legacy `teamState.location`).
    fn send_team_info(&mut self, team: EntityTeam, engine: &mut dyn GameEngineBridge) {
        let Some(slot) = team_slot(team) else {
            return;
        };
        let order = self.sorted_feed_clients();
        let mut rows = std::mem::take(&mut self.team_feeds.tinfo_rows_scratch);
        let mut recipients = std::mem::take(&mut self.team_feeds.tinfo_recipients_scratch);
        rows.clear();
        recipients.clear();
        for cid in order {
            let Some(p) = self.players.get(&cid) else {
                continue;
            };
            if p.spectator || p.team != team {
                continue;
            }
            let o = p.pm_ps.origin;
            rows.push(TeamInfoRow {
                client_num: cid,
                location: [o.x as i32, o.y as i32, o.z as i32],
                health: if in_limbo(p) { -1 } else { p.health.max(0) },
                powerups: self.feed_powerups(cid, p),
                ping: p.ping_ms.max(0),
            });
            if !self.votes.is_bot_client(cid) {
                recipients.push(cid);
            }
        }
        let cmds = tinfo_commands(&rows);
        let joined = cmds.join("\n");
        if self.team_feeds.tinfo_sent[slot] != joined {
            self.team_feeds.tinfo_sent[slot] = joined;
            for &cid in &recipients {
                for cmd in &cmds {
                    engine.send_server_command(cid, cmd);
                }
            }
        }
        self.team_feeds.tinfo_rows_scratch = rows;
        self.team_feeds.tinfo_recipients_scratch = recipients;
    }

    /// Whether vehicle `idx` is an intact, non-dormant enemy vehicle for `viewer_team` (crewed by
    /// the opposing team, or unoccupied and belonging to the opposing team).
    fn is_enemy_vehicle(&self, idx: usize, viewer_team: EntityTeam) -> bool {
        let Some(v) = self.vehicles.get(idx) else {
            return false;
        };
        if v.dormant || v.is_destroyed() {
            return false;
        }
        self.vehicle_effective_team(v).is_enemy_of(viewer_team)
    }

    /// Eye origin and view angles of living player `p` for LOS / spotting checks.
    fn viewer_eye_and_angles(p: &NativePlayer) -> (Vec3, Vec3) {
        let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
        let angles = if p.seat.is_some() {
            p.wire_ps.viewangles
        } else {
            p.pm_ps.view_angles
        };
        (eye, angles)
    }

    /// Crosshair spotting (`+activate` / `F` fallback or `spot` command): if the spotter's
    /// crosshair lies on an unobstructed enemy player or enemy vehicle within [`SPOT_MAX_RANGE`],
    /// mark that target on the team's minimap for [`SPOT_DURATION_MS`] and notify the team.
    pub(in crate::vehicles) fn try_spot_target(
        &mut self,
        spotter: i32,
        now: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some((eye, angles, team, slot)) = self
            .players
            .get(&spotter)
            .filter(|p| !p.spectator && !in_limbo(p) && p.health > 0)
            .and_then(|p| {
                let slot = team_slot(p.team)?;
                let (eye, angles) = Self::viewer_eye_and_angles(p);
                Some((eye, angles, p.team, slot))
            })
        else {
            return false;
        };
        if !eye.is_finite() || !angles.is_finite() {
            return false;
        }
        if self
            .team_feeds
            .last_spot_ms
            .get(&spotter)
            .is_some_and(|&prev| now.saturating_sub(prev) < SPOT_COOLDOWN_MS)
        {
            return false;
        }
        let (forward, _, _) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return false;
        }
        let end = eye + forward * SPOT_MAX_RANGE;
        let world_tr = world.trace_world_and_entities(
            eye,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            spotter,
            MASK_SHOT,
            false,
        );
        let max_dist =
            (world_tr.fraction.clamp(0.0, 1.0) * SPOT_MAX_RANGE + 32.0).min(SPOT_MAX_RANGE);

        let mut best: Option<(f32, SpottedTarget, &'static str)> = None;

        // 1. Check enemy players under the crosshair (iterated in sorted client order).
        for &cid in self.players.active_client_ids() {
            if cid == spotter {
                continue;
            }
            let Some(t) = self.players.get(&cid) else {
                continue;
            };
            if t.spectator || in_limbo(t) || t.health <= 0 || !t.team.is_enemy_of(team) {
                continue;
            }
            let (mins, maxs) = if t.pm_ps.maxs.z > t.pm_ps.mins.z {
                (t.pm_ps.mins, t.pm_ps.maxs)
            } else {
                (STAND_MINS, STAND_MAXS)
            };
            let approx_dist = eye.distance(t.pm_ps.origin);
            let pad = (16.0 + approx_dist * 0.015).min(48.0);
            let bmin = t.pm_ps.origin + mins - Vec3::splat(pad);
            let bmax = t.pm_ps.origin + maxs + Vec3::splat(pad);
            let Some(hit_dist) = ray_aabb_distance(eye, forward, bmin, bmax, max_dist) else {
                continue;
            };
            if best.is_some_and(|(d, _, _)| hit_dist >= d) {
                continue;
            }
            let o = t.pm_ps.origin;
            let los = [
                o + Vec3::new(0.0, 0.0, maxs.z * 0.8),
                o,
                o + Vec3::new(0.0, 0.0, mins.z + 8.0),
            ]
            .into_iter()
            .any(|pt| pt.is_finite() && visible_point(world, spotter, cid, eye, pt));
            if los {
                best = Some((hit_dist, SpottedTarget::Player(cid), "Enemy spotted!"));
            }
        }

        // 2. Check enemy vehicles under the crosshair.
        for (idx, v) in self.vehicles.iter().enumerate() {
            if !self.is_enemy_vehicle(idx, team) {
                continue;
            }
            let (vmin, vmax) = vehicle_world_bounds_with_spec(&v.move_state, &v.spec);
            let center = (vmin + vmax) * 0.5;
            let approx_dist = eye.distance(center);
            let hit_dist = if world_tr.entity_num == v.entity_num && world_tr.fraction < 1.0 {
                world_tr.fraction * SPOT_MAX_RANGE
            } else {
                let pad = (20.0 + approx_dist * 0.015).min(56.0);
                let Some(d) = ray_aabb_distance(
                    eye,
                    forward,
                    vmin - Vec3::splat(pad),
                    vmax + Vec3::splat(pad),
                    max_dist,
                ) else {
                    continue;
                };
                d
            };
            if best.is_some_and(|(d, _, _)| hit_dist >= d) {
                continue;
            }
            let roof = Vec3::new(center.x, center.y, vmax.z);
            let los = world_tr.entity_num == v.entity_num
                || [center, roof].into_iter().any(|pt| {
                    pt.is_finite() && visible_point(world, spotter, v.entity_num, eye, pt)
                });
            if los {
                let label = if v.spec.legacy_vehicle_type == Some(VehicleType::Tank) {
                    "Enemy tank spotted!"
                } else {
                    "Enemy vehicle spotted!"
                };
                best = Some((hit_dist, SpottedTarget::Vehicle(v.entity_num), label));
            }
        }

        let Some((_, target, label)) = best else {
            return false;
        };
        self.team_feeds.last_spot_ms.insert(spotter, now);
        self.team_feeds.active_spots[slot].insert(
            target,
            ActiveSpot {
                expires_at_ms: now.saturating_add(SPOT_DURATION_MS),
            },
        );
        self.team_feeds.force_entnfo_update = true;
        let msg = format!("cpm \"{label}\"");
        let mut mates: Vec<i32> = self
            .players
            .iter()
            .filter(|&(&cid, p)| !p.spectator && p.team == team && !self.votes.is_bot_client(cid))
            .map(|(&cid, _)| cid)
            .collect();
        mates.sort_unstable();
        for mate in mates {
            self.ordnance.notify(mate, msg.clone());
        }
        true
    }

    /// Compute `(active_slots, sole_human)` for non-spectator human clients.
    fn entnfo_human_slots(&self) -> ([bool; 2], [Option<i32>; 2]) {
        let mut human_counts = [0usize; 2];
        let mut sole_human = [None; 2];
        for (&cid, p) in &self.players {
            if self.votes.is_bot_client(cid) || p.spectator {
                continue;
            }
            if let Some(slot) = team_slot(p.team) {
                human_counts[slot] += 1;
                sole_human[slot] = (human_counts[slot] == 1).then_some(cid);
            }
        }
        ([human_counts[0] > 0, human_counts[1] > 0], sole_human)
    }

    /// Snapshot living players, enemy vehicles, active-spot saturation flags, and precomputed PVS
    /// `(cluster, area)` tuples into `self.team_feeds.los_sweep` for either an incremental
    /// time-sliced sweep or an immediate single-pass sweep.
    fn prepare_los_sweep(
        &mut self,
        now: i32,
        world: &dyn CollisionWorld,
        active_slots: [bool; 2],
        sole_human: [Option<i32>; 2],
    ) {
        let has_clusters = world.num_clusters() > 0;
        let on_map = |p: &NativePlayer| !p.spectator && !in_limbo(p) && p.health > GIB_HEALTH;
        let mut sweep = std::mem::take(&mut self.team_feeds.los_sweep);
        sweep.active = true;
        sweep.has_clusters = has_clusters;
        sweep.active_slots = active_slots;
        sweep.sole_human = sole_human;
        sweep.cursor = [0, 0];
        sweep.team_players[0].clear();
        sweep.team_players[1].clear();
        sweep.team_player_pvs[0].clear();
        sweep.team_player_pvs[1].clear();
        sweep.vehicle_targets.clear();
        sweep.vehicle_pvs.clear();

        for (&cid, p) in &self.players {
            if let Some(slot) = team_slot(p.team)
                && on_map(p)
                && p.health > 0
            {
                let o = p.pm_ps.origin;
                let head = o + Vec3::new(0.0, 0.0, p.pm_ps.maxs.z);
                let feet = o + Vec3::new(0.0, 0.0, p.pm_ps.mins.z);
                let (eye, angles) = Self::viewer_eye_and_angles(p);
                sweep.team_players[slot].push(PlayerLosEntry {
                    cid,
                    origin: o,
                    head,
                    feet,
                    yaw: p.pm_ps.view_angles.y as i32,
                    eye,
                    angles,
                    is_sole_human: sole_human[slot] == Some(cid),
                });
                sweep.team_player_pvs[slot].push(PlayerPvsEntry {
                    eye: CachedPvsPoint::sample(world, eye, has_clusters),
                    origin: CachedPvsPoint::sample(world, o, has_clusters),
                    head: CachedPvsPoint::sample(world, head, has_clusters),
                    feet: CachedPvsPoint::sample(world, feet, has_clusters),
                });
            }
        }

        for (idx, v) in self.vehicles.iter().enumerate() {
            let enemy_axis = active_slots[0] && self.is_enemy_vehicle(idx, EntityTeam::Axis);
            let enemy_allies = active_slots[1] && self.is_enemy_vehicle(idx, EntityTeam::Allies);
            if !enemy_axis && !enemy_allies {
                continue;
            }
            let (vmin, vmax) = vehicle_world_bounds_with_spec(&v.move_state, &v.spec);
            let center = (vmin + vmax) * 0.5;
            let roof = Vec3::new(center.x, center.y, vmax.z);
            let radius = center.distance(roof) + 1.0;
            sweep.vehicle_targets.push(VehicleLosTarget {
                entity_num: v.entity_num,
                enemy_for: [enemy_axis, enemy_allies],
                center,
                roof,
                radius,
            });
            sweep.vehicle_pvs.push(VehiclePvsEntry {
                center: CachedPvsPoint::sample(world, center, has_clusters),
                roof: CachedPvsPoint::sample(world, roof, has_clusters),
            });
        }

        sweep.remaining_players = [0, 0];
        sweep.remaining_vehicles = [0, 0];
        for slot in 0..2 {
            sweep.player_sightings[slot].clear();
            sweep.player_spotted[slot].clear();
            sweep.player_saturated[slot].clear();
            sweep.vehicle_sightings[slot].clear();
            sweep.vehicle_saturated[slot].clear();
            if !active_slots[slot] {
                continue;
            }
            let spots = &self.team_feeds.active_spots[slot];
            let enemies = &sweep.team_players[1 - slot];
            sweep.player_sightings[slot].resize(enemies.len(), None);
            sweep.player_spotted[slot].reserve(enemies.len());
            sweep.player_saturated[slot].reserve(enemies.len());
            for enemy in enemies {
                let spotted = spots
                    .get(&SpottedTarget::Player(enemy.cid))
                    .is_some_and(|s| now < s.expires_at_ms);
                sweep.player_spotted[slot].push(spotted);
                sweep.player_saturated[slot].push(spotted);
                if !spotted {
                    sweep.remaining_players[slot] += 1;
                }
            }

            sweep.vehicle_sightings[slot].resize(sweep.vehicle_targets.len(), None);
            sweep.vehicle_saturated[slot].reserve(sweep.vehicle_targets.len());
            for vt in &sweep.vehicle_targets {
                let skip = !vt.enemy_for[slot]
                    || spots
                        .get(&SpottedTarget::Vehicle(vt.entity_num))
                        .is_some_and(|s| now < s.expires_at_ms);
                sweep.vehicle_saturated[slot].push(skip);
                if !skip {
                    sweep.remaining_vehicles[slot] += 1;
                }
            }
        }
        self.team_feeds.los_sweep = sweep;
    }

    /// Advance up to `max_viewers_per_team` viewers in `self.team_feeds.los_sweep` (pass
    /// `usize::MAX` to drain the remainder). Observer PVS cluster row is fetched once per viewer
    /// outside the target loop.
    fn advance_los_sweep(&mut self, world: &dyn CollisionWorld, max_viewers_per_team: usize) {
        let sweep = &mut self.team_feeds.los_sweep;
        if !sweep.active {
            return;
        }
        let has_clusters = sweep.has_clusters;
        for slot in 0..2 {
            if !sweep.active_slots[slot] {
                continue;
            }
            let total_viewers = sweep.team_players[slot].len();
            let start = sweep.cursor[slot];
            if start >= total_viewers {
                continue;
            }
            if sweep.remaining_players[slot] == 0 && sweep.remaining_vehicles[slot] == 0 {
                sweep.cursor[slot] = total_viewers;
                continue;
            }
            let end = start
                .saturating_add(max_viewers_per_team)
                .min(total_viewers);
            let sole = sweep.sole_human[slot];
            let enemy_slot = 1 - slot;

            for v_idx in start..end {
                if sweep.remaining_players[slot] == 0 && sweep.remaining_vehicles[slot] == 0 {
                    sweep.cursor[slot] = total_viewers;
                    break;
                }
                let viewer = sweep.team_players[slot][v_idx];
                // When this viewer is the sole human on their team, their own LOS never creates a
                // passive minimap reveal for another human teammate.
                if viewer.is_sole_human || !viewer.eye.is_finite() || !viewer.angles.is_finite() {
                    continue;
                }
                let viewer_pvs = sweep.team_player_pvs[slot][v_idx].eye;
                let viewer_row = if has_clusters && viewer_pvs.cluster >= 0 {
                    world.cluster_pvs(viewer_pvs.cluster)
                } else {
                    None
                };
                let frustum = ViewFrustum::new(viewer.eye, viewer.angles, TEAM_LOS_FRUSTUM_DEG);

                if sweep.remaining_players[slot] > 0 {
                    const PLAYER_BOUND_RADIUS: f32 = 64.0;
                    const PLAYER_MAX_DIST: f32 = SPOT_MAX_RANGE + PLAYER_BOUND_RADIUS;
                    const PLAYER_MAX_DIST_SQ: f32 = PLAYER_MAX_DIST * PLAYER_MAX_DIST;
                    let enemies = &sweep.team_players[enemy_slot];
                    let enemy_pvs_list = &sweep.team_player_pvs[enemy_slot];
                    for (t_idx, target) in enemies.iter().enumerate() {
                        if sweep.player_saturated[slot][t_idx] || !target.origin.is_finite() {
                            continue;
                        }
                        if viewer.eye.distance_squared(target.origin) > PLAYER_MAX_DIST_SQ
                            || !frustum.intersects_sphere(target.origin, PLAYER_BOUND_RADIUS)
                        {
                            continue;
                        }
                        let t_pvs = enemy_pvs_list[t_idx];
                        // Check center and head before feet so enemies behind waist-high cover
                        // resolve on the first trace.
                        let seen = [
                            (target.origin, t_pvs.origin),
                            (target.head, t_pvs.head),
                            (target.feet, t_pvs.feet),
                        ]
                        .into_iter()
                        .any(|(pt, pt_pvs)| {
                            pt.is_finite()
                                && frustum.contains_point(pt)
                                && visible_point_cached(
                                    world,
                                    has_clusters,
                                    viewer.cid,
                                    target.cid,
                                    viewer.eye,
                                    viewer_pvs,
                                    viewer_row,
                                    pt,
                                    pt_pvs,
                                )
                        });
                        if seen {
                            TeamSighting::record_slot(
                                &mut sweep.player_sightings[slot][t_idx],
                                viewer.cid,
                            );
                            if sweep.player_sightings[slot][t_idx]
                                .is_some_and(|s| s.is_saturated(sole))
                            {
                                sweep.player_saturated[slot][t_idx] = true;
                                sweep.remaining_players[slot] -= 1;
                            }
                        }
                    }
                }

                if sweep.remaining_vehicles[slot] > 0 {
                    for (vt_idx, vt) in sweep.vehicle_targets.iter().enumerate() {
                        if sweep.vehicle_saturated[slot][vt_idx] || !vt.center.is_finite() {
                            continue;
                        }
                        let max_dist = SPOT_MAX_RANGE + vt.radius;
                        if viewer.eye.distance_squared(vt.center) > max_dist * max_dist
                            || !frustum.intersects_sphere(vt.center, vt.radius)
                        {
                            continue;
                        }
                        let v_pvs = sweep.vehicle_pvs[vt_idx];
                        let seen = [(vt.center, v_pvs.center), (vt.roof, v_pvs.roof)]
                            .into_iter()
                            .any(|(pt, pt_pvs)| {
                                pt.is_finite()
                                    && frustum.contains_point(pt)
                                    && visible_point_cached(
                                        world,
                                        has_clusters,
                                        viewer.cid,
                                        vt.entity_num,
                                        viewer.eye,
                                        viewer_pvs,
                                        viewer_row,
                                        pt,
                                        pt_pvs,
                                    )
                            });
                        if seen {
                            TeamSighting::record_slot(
                                &mut sweep.vehicle_sightings[slot][vt_idx],
                                viewer.cid,
                            );
                            if sweep.vehicle_sightings[slot][vt_idx]
                                .is_some_and(|s| s.is_saturated(sole))
                            {
                                sweep.vehicle_saturated[slot][vt_idx] = true;
                                sweep.remaining_vehicles[slot] -= 1;
                            }
                        }
                    }
                }
            }
            if sweep.cursor[slot] < end {
                sweep.cursor[slot] = end;
            }
        }
    }

    /// Run one time-sliced chunk of the staggered teammate LOS sweep during non-publish ticks on
    /// large servers.
    fn step_staggered_los_sweep(&mut self, now: i32, world: &dyn CollisionWorld) {
        let (active_slots, sole_human) = self.entnfo_human_slots();
        if !active_slots[0] && !active_slots[1] {
            self.team_feeds.los_sweep.active = false;
            return;
        }
        if !self.team_feeds.los_sweep.active {
            self.prepare_los_sweep(now, world, active_slots, sole_human);
        }
        let max_team_viewers = self.team_feeds.los_sweep.team_players[0]
            .len()
            .max(self.team_feeds.los_sweep.team_players[1].len());
        let batch = max_team_viewers.div_ceil(LOS_SWEEP_SLICES).max(1);
        self.advance_los_sweep(world, batch);
    }

    /// g_teammapdata.c:G_UpdateTeamMapData: rebuild the Axis / Allies command map lists for team
    /// slots with at least one human recipient (`active_slots`), reusing scratch buffers and
    /// consuming any staggered LOS sweep completed across the refresh window.
    fn populate_team_map_entities(
        &mut self,
        now: i32,
        world: &dyn CollisionWorld,
        active_slots: [bool; 2],
        sole_human: [Option<i32>; 2],
    ) {
        let mut lists = std::mem::take(&mut self.team_feeds.lists_scratch);
        let mut contacts = std::mem::take(&mut self.team_feeds.contacts_scratch);
        lists[0].clear();
        lists[1].clear();
        contacts[0].clear();
        contacts[1].clear();
        let on_map = |p: &NativePlayer| !p.spectator && !in_limbo(p) && p.health > GIB_HEALTH;

        for (&cid, p) in &self.players {
            if let Some(slot) = team_slot(p.team)
                && on_map(p)
                && active_slots[slot]
            {
                lists[slot].push(player_map_entity(cid, p));
            }
        }

        append_bridge_markers(&self.objectives, active_slots, &mut lists);

        for o in &self.ordnance.live {
            if o.spec.kind != OrdnanceKind::Landmine || !(o.armed || o.triggered) {
                continue;
            }
            let Some(own) = team_slot(o.team) else {
                continue;
            };
            let mine = MapEntity {
                ent_num: o.entity_num,
                kind: ME_LANDMINE,
                org: o.origin,
                yaw: 0,
                data: i32::from(o.team.wire_id()),
            };
            if o.spotted && active_slots[1 - own] {
                lists[1 - own].push(mine);
            }
            if active_slots[own] {
                lists[own].push(mine);
            }
        }

        // Start a fresh sweep if none was staggered across earlier ticks (small lobby, first tick,
        // or forced active spot before staggering began), then finish any remaining viewers.
        if !self.team_feeds.los_sweep.active
            || self.team_feeds.los_sweep.active_slots != active_slots
            || self.team_feeds.los_sweep.sole_human != sole_human
        {
            self.prepare_los_sweep(now, world, active_slots, sole_human);
        }
        self.advance_los_sweep(world, usize::MAX);

        let sweep = &self.team_feeds.los_sweep;
        for (slot, team) in [(0usize, EntityTeam::Axis), (1usize, EntityTeam::Allies)] {
            if !active_slots[slot] {
                self.team_feeds.radar[slot] = RadarSweep::default();
                continue;
            }
            self.team_feeds.radar[slot].update(
                now,
                team,
                &self.objectives,
                &sweep.team_players[1 - slot],
                world,
            );
            let spots = &self.team_feeds.active_spots[slot];
            for (t_idx, enemy) in sweep.team_players[1 - slot].iter().enumerate() {
                // Skip enemies who died/disconnected mid-stagger; use latest origin/yaw.
                let Some(live_p) = self.players.get(&enemy.cid) else {
                    continue;
                };
                if live_p.spectator || in_limbo(live_p) || live_p.health <= 0 {
                    continue;
                }
                let actively_spotted = spots
                    .get(&SpottedTarget::Player(enemy.cid))
                    .is_some_and(|s| now < s.expires_at_ms);
                let sighting = sweep.player_sightings[slot][t_idx];
                if !actively_spotted && sighting.is_none() {
                    continue;
                }
                contacts[slot].push(EnemyContact {
                    entity: MapEntity {
                        ent_num: enemy.cid,
                        kind: if actively_spotted {
                            ME_SPOTTED_ENEMY
                        } else {
                            ME_RADAR_CONTACT
                        },
                        org: live_p.pm_ps.origin,
                        yaw: live_p.pm_ps.view_angles.y as i32,
                        data: enemy.cid,
                    },
                    actively_spotted,
                    sighting,
                });
            }
            let mut vt_cursor = 0usize;
            for (idx, v) in self.vehicles.iter().enumerate() {
                let in_targets = sweep
                    .vehicle_targets
                    .get(vt_cursor)
                    .is_some_and(|vt| vt.entity_num == v.entity_num);
                let sighting = if in_targets {
                    let s = sweep.vehicle_sightings[slot][vt_cursor];
                    vt_cursor += 1;
                    s
                } else {
                    None
                };
                if !self.is_enemy_vehicle(idx, team) {
                    continue;
                }
                let actively_spotted = spots
                    .get(&SpottedTarget::Vehicle(v.entity_num))
                    .is_some_and(|s| now < s.expires_at_ms);
                if !actively_spotted && sighting.is_none() {
                    continue;
                }
                contacts[slot].push(EnemyContact {
                    entity: MapEntity {
                        ent_num: v.entity_num,
                        kind: if actively_spotted {
                            ME_SPOTTED_VEHICLE
                        } else {
                            ME_ENEMY_VEHICLE
                        },
                        org: v.move_state.origin,
                        yaw: v.move_state.hull_angles.y as i32,
                        data: v.entity_num,
                    },
                    actively_spotted,
                    sighting,
                });
            }
        }

        // Reset incremental sweep so the next 1000 ms window begins fresh.
        self.team_feeds.los_sweep.active = false;
        self.team_feeds.lists_scratch = lists;
        self.team_feeds.contacts_scratch = contacts;
    }

    /// g_teammapdata.c:G_SendMapEntityInfo to every human client. Spectators get nothing (ET
    /// only sends them constructibles, tanks and markers, which native maps publish through
    /// their objective configstrings). A client whose list emptied gets one `entnfo 0 0` so
    /// stale icons clear.
    fn send_map_entity_info(&mut self, engine: &mut dyn GameEngineBridge) {
        let now = self.team_feeds.last_frame_ms;

        // Bots never receive `entnfo`; skip team slots with zero non-spectator human recipients.
        let (active_slots, sole_human) = self.entnfo_human_slots();
        if active_slots[0] || active_slots[1] {
            self.populate_team_map_entities(
                now,
                engine.collision_world(),
                active_slots,
                sole_human,
            );
        } else {
            self.team_feeds.los_sweep.active = false;
            self.team_feeds.lists_scratch[0].clear();
            self.team_feeds.lists_scratch[1].clear();
            self.team_feeds.contacts_scratch[0].clear();
            self.team_feeds.contacts_scratch[1].clear();
        }

        let mut visible_contacts = std::mem::take(&mut self.team_feeds.visible_contacts_scratch);
        let mut to_send: Vec<(i32, Option<String>)> = Vec::new();
        for (&cid, p) in &self.players {
            if self.votes.is_bot_client(cid) {
                continue;
            }
            let cmd = if !p.spectator
                && let Some(slot) = team_slot(p.team)
            {
                visible_contacts.clear();
                for c in &self.team_feeds.contacts_scratch[slot] {
                    if c.actively_spotted
                        || c.sighting.is_some_and(|s| s.seen_by_other_teammate(cid))
                    {
                        visible_contacts.push(c.entity);
                    }
                }
                // Prefer current sightings and explicit spots over sampled radar positions.
                for contact in &self.team_feeds.radar[slot].contacts {
                    if !visible_contacts
                        .iter()
                        .any(|c| c.ent_num == contact.ent_num)
                    {
                        visible_contacts.push(*contact);
                    }
                }
                entnfo_command(
                    p.team,
                    &self.team_feeds.lists_scratch[slot],
                    &visible_contacts,
                    CC_LAYERS,
                )
            } else {
                None
            };
            to_send.push((cid, cmd));
        }
        self.team_feeds.visible_contacts_scratch = visible_contacts;

        for (cid, cmd) in to_send {
            match cmd {
                Some(cmd) => {
                    self.team_feeds.entnfo_live.insert(cid);
                    engine.send_server_command(cid, &cmd);
                }
                None => {
                    if self.team_feeds.entnfo_live.remove(&cid) {
                        engine.send_server_command(cid, "entnfo 0 0");
                    }
                }
            }
        }
    }
}
