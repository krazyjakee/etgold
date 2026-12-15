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

/// `[Axis, Allies]` own-team map lists and `[Axis, Allies]` enemy contacts.
type TeamMapLists = ([Vec<MapEntity>; 2], [Vec<EnemyContact>; 2]);

/// Precomputed living on-map player data for the per-viewer LOS pass (eliminates inner-loop
/// `HashMap` lookups across up to `64 × 64` team pairs).
#[derive(Clone, Copy)]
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
        }
    }

    /// g_team.c:TeamplayInfoMessage for `team`: sent to its human members when it changed.
    /// The location is the player's integer origin (ET:Legacy `teamState.location`).
    fn send_team_info(&mut self, team: EntityTeam, engine: &mut dyn GameEngineBridge) {
        let Some(slot) = team_slot(team) else {
            return;
        };
        let order = self.sorted_feed_clients();
        let mut rows = Vec::new();
        let mut recipients = Vec::new();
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
        if self.team_feeds.tinfo_sent[slot] == joined {
            return;
        }
        self.team_feeds.tinfo_sent[slot] = joined;
        for cid in recipients {
            for cmd in &cmds {
                engine.send_server_command(cid, cmd);
            }
        }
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

        // 1. Check enemy players under the crosshair.
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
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

    /// g_teammapdata.c:G_UpdateTeamMapData: rebuild the Axis / Allies command map lists for team
    /// slots with at least one human recipient (`active_slots`).
    ///
    /// * players (not in limbo) on their own team's list, wounded ones as `ME_PLAYER_REVIVE`;
    /// * repairable bridges on the building team’s list, keyed by objective slot;
    /// * armed landmines on their team's list and, once spotted, on the enemy's
    ///   (`G_UpdateTeamMapData_LandMine`);
    /// * enemy players detected by the team's operational radar,
    /// * enemy players and enemy vehicles actively spotted via `+activate` / `spot`
    ///   (visible to the whole team) or currently within another teammate's view frustum + LOS
    ///   (visible to teammates other than the sole observer).
    fn team_map_entities(
        &mut self,
        now: i32,
        world: &dyn CollisionWorld,
        cids: &[i32],
        active_slots: [bool; 2],
        sole_human: [Option<i32>; 2],
    ) -> TeamMapLists {
        let mut lists: [Vec<MapEntity>; 2] = [Vec::new(), Vec::new()];
        let mut contacts: [Vec<EnemyContact>; 2] = [Vec::new(), Vec::new()];
        let on_map = |p: &NativePlayer| !p.spectator && !in_limbo(p) && p.health > GIB_HEALTH;

        // Pre-collect living on-map players per team in flat arrays so the LOS pass never touches
        // `self.players` (`HashMap`) inside the nested viewer × target loop.
        let mut team_players: [Vec<PlayerLosEntry>; 2] = [Vec::new(), Vec::new()];
        for &cid in cids {
            let p = &self.players[&cid];
            if let Some(slot) = team_slot(p.team)
                && on_map(p)
            {
                if active_slots[slot] {
                    lists[slot].push(player_map_entity(cid, p));
                }
                if p.health > 0 {
                    let o = p.pm_ps.origin;
                    let (eye, angles) = Self::viewer_eye_and_angles(p);
                    team_players[slot].push(PlayerLosEntry {
                        cid,
                        origin: o,
                        head: o + Vec3::new(0.0, 0.0, p.pm_ps.maxs.z),
                        feet: o + Vec3::new(0.0, 0.0, p.pm_ps.mins.z),
                        yaw: p.pm_ps.view_angles.y as i32,
                        eye,
                        angles,
                        is_sole_human: sole_human[slot] == Some(cid),
                    });
                }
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

        // Precompute enemy vehicle LOS points once before iterating over viewers.
        let mut vehicle_targets = Vec::new();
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
            vehicle_targets.push(VehicleLosTarget {
                entity_num: v.entity_num,
                enemy_for: [enemy_axis, enemy_allies],
                center,
                roof,
                radius,
            });
        }

        // Precompute active-spot & saturation flags in dense arrays indexed by target position
        // so the viewer × target LOS loop performs zero `HashMap` lookups and exits early once
        // every enemy player and vehicle is saturated.
        let mut player_sightings: [Vec<Option<TeamSighting>>; 2] = [Vec::new(), Vec::new()];
        let mut player_spotted: [Vec<bool>; 2] = [Vec::new(), Vec::new()];
        let mut player_saturated: [Vec<bool>; 2] = [Vec::new(), Vec::new()];
        let mut remaining_players = [0usize; 2];

        let mut vehicle_sightings: [Vec<Option<TeamSighting>>; 2] = [Vec::new(), Vec::new()];
        let mut vehicle_saturated: [Vec<bool>; 2] = [Vec::new(), Vec::new()];
        let mut remaining_vehicles = [0usize; 2];

        for slot in 0..2 {
            if !active_slots[slot] {
                continue;
            }
            let spots = &self.team_feeds.active_spots[slot];
            let enemies = &team_players[1 - slot];
            player_sightings[slot] = vec![None; enemies.len()];
            player_spotted[slot] = Vec::with_capacity(enemies.len());
            player_saturated[slot] = Vec::with_capacity(enemies.len());
            for enemy in enemies {
                let spotted = spots
                    .get(&SpottedTarget::Player(enemy.cid))
                    .is_some_and(|s| now < s.expires_at_ms);
                player_spotted[slot].push(spotted);
                player_saturated[slot].push(spotted);
                if !spotted {
                    remaining_players[slot] += 1;
                }
            }

            vehicle_sightings[slot] = vec![None; vehicle_targets.len()];
            vehicle_saturated[slot] = Vec::with_capacity(vehicle_targets.len());
            for vt in &vehicle_targets {
                let skip = !vt.enemy_for[slot]
                    || spots
                        .get(&SpottedTarget::Vehicle(vt.entity_num))
                        .is_some_and(|s| now < s.expires_at_ms);
                vehicle_saturated[slot].push(skip);
                if !skip {
                    remaining_vehicles[slot] += 1;
                }
            }
        }

        // Gather live teammate LOS sightings for enemy players and enemy vehicles.
        for slot in 0..2 {
            if !active_slots[slot] {
                continue;
            }
            let enemies = &team_players[1 - slot];
            let sole = sole_human[slot];
            for viewer in &team_players[slot] {
                if remaining_players[slot] == 0 && remaining_vehicles[slot] == 0 {
                    break;
                }
                // When this viewer is the sole human on their team, their own LOS never creates a
                // passive minimap reveal for another human teammate.
                if viewer.is_sole_human || !viewer.eye.is_finite() || !viewer.angles.is_finite() {
                    continue;
                }
                let frustum = ViewFrustum::new(viewer.eye, viewer.angles, TEAM_LOS_FRUSTUM_DEG);

                if remaining_players[slot] > 0 {
                    const PLAYER_BOUND_RADIUS: f32 = 64.0;
                    const PLAYER_MAX_DIST: f32 = SPOT_MAX_RANGE + PLAYER_BOUND_RADIUS;
                    const PLAYER_MAX_DIST_SQ: f32 = PLAYER_MAX_DIST * PLAYER_MAX_DIST;
                    for (t_idx, target) in enemies.iter().enumerate() {
                        if player_saturated[slot][t_idx] || !target.origin.is_finite() {
                            continue;
                        }
                        if viewer.eye.distance_squared(target.origin) > PLAYER_MAX_DIST_SQ
                            || !frustum.intersects_sphere(target.origin, PLAYER_BOUND_RADIUS)
                        {
                            continue;
                        }
                        // Check center and head before feet so enemies behind waist-high cover
                        // resolve on the first trace.
                        let seen =
                            [target.origin, target.head, target.feet]
                                .into_iter()
                                .any(|pt| {
                                    pt.is_finite()
                                        && frustum.contains_point(pt)
                                        && visible_point_player(
                                            world, viewer.cid, target.cid, viewer.eye, pt,
                                        )
                                });
                        if seen {
                            TeamSighting::record_slot(
                                &mut player_sightings[slot][t_idx],
                                viewer.cid,
                            );
                            if player_sightings[slot][t_idx].is_some_and(|s| s.is_saturated(sole)) {
                                player_saturated[slot][t_idx] = true;
                                remaining_players[slot] -= 1;
                            }
                        }
                    }
                }

                if remaining_vehicles[slot] > 0 {
                    for (v_idx, vt) in vehicle_targets.iter().enumerate() {
                        if vehicle_saturated[slot][v_idx] || !vt.center.is_finite() {
                            continue;
                        }
                        let max_dist = SPOT_MAX_RANGE + vt.radius;
                        if viewer.eye.distance_squared(vt.center) > max_dist * max_dist
                            || !frustum.intersects_sphere(vt.center, vt.radius)
                        {
                            continue;
                        }
                        let seen = [vt.center, vt.roof].into_iter().any(|pt| {
                            pt.is_finite()
                                && frustum.contains_point(pt)
                                && visible_point(world, viewer.cid, vt.entity_num, viewer.eye, pt)
                        });
                        if seen {
                            TeamSighting::record_slot(
                                &mut vehicle_sightings[slot][v_idx],
                                viewer.cid,
                            );
                            if vehicle_sightings[slot][v_idx].is_some_and(|s| s.is_saturated(sole))
                            {
                                vehicle_saturated[slot][v_idx] = true;
                                remaining_vehicles[slot] -= 1;
                            }
                        }
                    }
                }
            }
        }

        for (slot, team) in [(0usize, EntityTeam::Axis), (1usize, EntityTeam::Allies)] {
            if !active_slots[slot] {
                self.team_feeds.radar[slot] = RadarSweep::default();
                continue;
            }
            self.team_feeds.radar[slot].update(
                now,
                team,
                &self.objectives,
                &team_players[1 - slot],
                world,
            );
            for (t_idx, enemy) in team_players[1 - slot].iter().enumerate() {
                let actively_spotted = player_spotted[slot][t_idx];
                let sighting = player_sightings[slot][t_idx];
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
                        org: enemy.origin,
                        yaw: enemy.yaw,
                        data: enemy.cid,
                    },
                    actively_spotted,
                    sighting,
                });
            }
            let spots = &self.team_feeds.active_spots[slot];
            let mut vt_cursor = 0usize;
            for (idx, v) in self.vehicles.iter().enumerate() {
                let in_targets = vehicle_targets
                    .get(vt_cursor)
                    .is_some_and(|vt| vt.entity_num == v.entity_num);
                let sighting = if in_targets {
                    let s = vehicle_sightings[slot][vt_cursor];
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

        (lists, contacts)
    }

    /// g_teammapdata.c:G_SendMapEntityInfo to every human client. Spectators get nothing (ET
    /// only sends them constructibles, tanks and markers, which native maps publish through
    /// their objective configstrings). A client whose list emptied gets one `entnfo 0 0` so
    /// stale icons clear.
    fn send_map_entity_info(&mut self, engine: &mut dyn GameEngineBridge) {
        let now = self.team_feeds.last_frame_ms;
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();

        // Bots never receive `entnfo`; skip team slots with zero non-spectator human recipients.
        let mut human_counts = [0usize; 2];
        let mut sole_human = [None; 2];
        for &cid in &cids {
            if self.votes.is_bot_client(cid) {
                continue;
            }
            if let Some(p) = self.players.get(&cid)
                && !p.spectator
                && let Some(slot) = team_slot(p.team)
            {
                human_counts[slot] += 1;
                sole_human[slot] = (human_counts[slot] == 1).then_some(cid);
            }
        }
        let active_slots = [human_counts[0] > 0, human_counts[1] > 0];
        let (lists, contacts) = if active_slots[0] || active_slots[1] {
            self.team_map_entities(
                now,
                engine.collision_world(),
                &cids,
                active_slots,
                sole_human,
            )
        } else {
            ([Vec::new(), Vec::new()], [Vec::new(), Vec::new()])
        };

        let mut visible_contacts = Vec::new();
        for cid in cids {
            if self.votes.is_bot_client(cid) {
                continue;
            }
            let Some(p) = self.players.get(&cid) else {
                continue;
            };
            let cmd = if !p.spectator
                && let Some(slot) = team_slot(p.team)
            {
                visible_contacts.clear();
                for c in &contacts[slot] {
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
                entnfo_command(p.team, &lists[slot], &visible_contacts, CC_LAYERS)
            } else {
                None
            };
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
