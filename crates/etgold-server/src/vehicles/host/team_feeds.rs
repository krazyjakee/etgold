//! Teammate HUD data feeds (native-host workstream 13, #189): the `sc0` / `sc1` scoreboard
//! answer to `score` (g_cmds.c:G_SendScore), the periodic `tinfo` team overlay
//! (g_team.c:CheckTeamStatus / TeamplayInfoMessage) and the `entnfo` command map / compass feed
//! (g_teammapdata.c:G_UpdateTeamMapData / G_SendMapEntityInfo) with `ME_PLAYER`,
//! `ME_PLAYER_REVIVE`, `ME_PLAYER_OBJECTIVE`, `ME_LANDMINE`, enemies & enemy vehicles currently
//! seen by another teammate, and targets actively spotted with `+activate` / `spot`, all in one
//! message per client.
//!
//! Formats follow the ET:Legacy game module the client profile parses
//! (`etgold-cgame` `parse_scores` / `parse_team_info` / `parse_map_entities`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use etgold_physics::{
    CollisionWorld, MASK_SHOT, PmFlags, STAND_MAXS, STAND_MINS, VehicleType, angle_vectors,
    vehicle_world_bounds_with_spec,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::combat::GIB_HEALTH;
use crate::vehicles::player::NativePlayer;
use crate::vehicles::{OrdnanceKind, ray_aabb_distance};

/// `PERS_SCORE`: total XP (`G_AddSkillPoints` adds to it).
const PERS_SCORE: usize = 0;
/// `PERS_RESPAWNS_LEFT`: `-1` = unlimited lives.
const PERS_RESPAWNS_LEFT: usize = 7;
/// `EF_READY`: the player readied up in warmup.
const EF_READY: i32 = 0x0000_0008;
/// `PW_REDFLAG` / `PW_BLUEFLAG`: carrying an objective.
const PW_REDFLAG: usize = 5;
const PW_BLUEFLAG: usize = 6;

/// `g_teamInfoUpdateRate` default: `CheckTeamStatus` sends `tinfo` once this much has passed.
const TEAM_INFO_UPDATE_MS: i32 = 1_000;
/// `G_UpdateTeamMapData` refresh and `pers.lastCCPulseTime` (`G_SendMapEntityInfo`) period.
const MAP_ENTITY_UPDATE_MS: i32 = 1_000;
/// `G_SendScore`: `char buffer[987]` (1022 minus the `sc0` prefix and the count).
const SCORE_BUFFER: usize = 987;
/// `G_SendScore`: at most 33 rows in `sc0`, the rest go in `sc1`.
const SC0_MAX_ROWS: usize = 33;
/// `TeamplayInfoMessage`: `char string[1024]`, 10 chars reserved for the `tinfo` prefix.
const TINFO_BUFFER: usize = 1024 - 10;
/// `entnfo` body limit: `SV_SendServerCommand` drops commands over 1022 bytes, so entries past
/// this are left out instead of losing the whole message.
const MAX_ENTNFO_BODY: usize = 1_000;
/// `G_SetupFrustum`: `2 * atan(0.75 * tan(90 / 2) * 16 / 9)`, the teammate LOS spotting frustum.
const TEAM_LOS_FRUSTUM_DEG: f32 = 106.27;
/// Maximum crosshair spotting range when pressing `+activate` (`F`) or `spot` (Quake units).
const SPOT_MAX_RANGE: f32 = 8_192.0;
/// How long an actively spotted enemy or vehicle stays highlighted on the team's minimap (ms).
const SPOT_DURATION_MS: i32 = 8_000;
/// Minimum interval between active spot callouts per player (ms).
const SPOT_COOLDOWN_MS: i32 = 1_000;
/// `level.ccLayers`: native maps have no command map layers (no `z` per entity).
const CC_LAYERS: bool = false;

/// `mapEntityType_t`.
const ME_PLAYER: i32 = 0;
const ME_PLAYER_REVIVE: i32 = 1;
const ME_PLAYER_OBJECTIVE: i32 = 3;
const ME_CONSTRUCT: i32 = 4;
const ME_DESTRUCT: i32 = 5;
const ME_DESTRUCT_2: i32 = 6;
const ME_LANDMINE: i32 = 7;
const ME_TANK: i32 = 8;
const ME_TANK_DEAD: i32 = 9;
const ME_COMMANDMAP_MARKER: i32 = 10;
/// ETGold Native: an enemy player currently seen by another teammate
/// (`map_entity_type::NATIVE_RADAR_CONTACT`, `kind x y yaw client`).
const ME_RADAR_CONTACT: i32 = 64;
/// ETGold Native: an enemy player actively spotted via `+activate` / `spot`
/// (`map_entity_type::NATIVE_SPOTTED_ENEMY`, `kind x y yaw client`).
const ME_SPOTTED_ENEMY: i32 = 65;
/// ETGold Native: an enemy vehicle currently seen by another teammate
/// (`map_entity_type::NATIVE_ENEMY_VEHICLE`, `kind x y yaw entity_num`).
const ME_ENEMY_VEHICLE: i32 = 66;
/// ETGold Native: an enemy vehicle actively spotted via `+activate` / `spot`
/// (`map_entity_type::NATIVE_SPOTTED_VEHICLE`, `kind x y yaw entity_num`).
const ME_SPOTTED_VEHICLE: i32 = 67;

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
    /// Last successful active spot time per spotter client (anti-spam cooldown).
    last_spot_ms: HashMap<i32, i32>,
    /// Set when a fresh active spot lands so `entnfo` pushes immediately next frame.
    force_entnfo_update: bool,
}

/// One `G_SendScore_Add` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScoreRow {
    client_num: i32,
    xp: i32,
    ping: i32,
    time_min: i32,
    powerups: i32,
    /// `1` ready, `2` bot.
    flags: i32,
    respawns_left: i32,
}

impl ScoreRow {
    fn entry(&self) -> String {
        format!(
            " {} {} {} {} {} {} {}",
            self.client_num,
            self.xp,
            self.ping,
            self.time_min,
            self.powerups,
            self.flags,
            self.respawns_left
        )
    }
}

/// g_cmds.c:G_SendScore: `sc0 <axis> <allies> <n> rows...` holding up to 33 rows that fit the
/// buffer, then the rest in `sc1 <n> rows...`. ET never needs more than one `sc1`; larger native
/// servers get further `sc1` chunks, which cgame appends the same way.
fn score_commands(team_scores: [i32; 2], rows: &[ScoreRow]) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    let mut buffer = String::new();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < rows.len() && count < SC0_MAX_ROWS {
        let entry = rows[i].entry();
        if buffer.len() + entry.len() + 1 > SCORE_BUFFER {
            break;
        }
        buffer.push_str(&entry);
        count += 1;
        i += 1;
    }
    out.push(format!(
        "sc0 {} {} {count}{buffer}",
        team_scores[0], team_scores[1]
    ));
    while i < rows.len() {
        buffer.clear();
        count = 0;
        while i < rows.len() {
            let entry = rows[i].entry();
            if buffer.len() + entry.len() + 1 > SCORE_BUFFER {
                break;
            }
            buffer.push_str(&entry);
            count += 1;
            i += 1;
        }
        if count == 0 {
            // A single row can never overflow the buffer; guard against looping anyway.
            break;
        }
        out.push(format!("sc1 {count}{buffer}"));
    }
    out
}

/// One `TeamplayInfoMessage` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TeamInfoRow {
    client_num: i32,
    /// `pers.teamState.location`: the integer origin.
    location: [i32; 3],
    /// `-1` in limbo, else `STAT_HEALTH` clamped at `0`.
    health: i32,
    powerups: i32,
    ping: i32,
}

/// g_team.c:TeamplayInfoMessage (ET:Legacy, 7 values per player):
/// `tinfo <n> (client x y z health powerups ping)*`. A team too large for one buffer (only
/// possible on large native servers) is split into several `tinfo`s, which cgame merges.
fn tinfo_commands(rows: &[TeamInfoRow]) -> Vec<String> {
    let mut out = Vec::new();
    let mut string = String::new();
    let mut cnt = 0usize;
    for r in rows {
        let entry = format!(
            " {} {} {} {} {} {} {}",
            r.client_num, r.location[0], r.location[1], r.location[2], r.health, r.powerups, r.ping
        );
        if cnt > 0 && string.len() + entry.len() > TINFO_BUFFER {
            out.push(format!("tinfo {cnt}{string}"));
            string.clear();
            cnt = 0;
        }
        string.push_str(&entry);
        cnt += 1;
    }
    if cnt > 0 || out.is_empty() {
        out.push(format!("tinfo {cnt}{string}"));
    }
    out
}

/// One `mapEntityData_t`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MapEntity {
    /// Entity number (`G_FindMapEntityData` key).
    ent_num: i32,
    kind: i32,
    org: Vec3,
    yaw: i32,
    data: i32,
}

/// g_teammapdata.c:G_PushMapEntityToBuffer: ` type x y [z] [yaw] data` with positions in
/// 128-unit steps (`(int)org / 128`, truncating toward zero); objective-like types carry no yaw.
fn push_map_entity(buf: &mut String, e: &MapEntity, layers: bool) {
    let q = |v: f32| (v as i32) / 128;
    let _ = write!(buf, " {} {} {}", e.kind, q(e.org.x), q(e.org.y));
    if layers {
        let _ = write!(buf, " {}", q(e.org.z));
    }
    match e.kind {
        ME_CONSTRUCT | ME_DESTRUCT | ME_DESTRUCT_2 | ME_TANK | ME_TANK_DEAD
        | ME_COMMANDMAP_MARKER => {
            let _ = write!(buf, " {}", e.data);
        }
        _ => {
            let _ = write!(buf, " {} {}", e.yaw, e.data);
        }
    }
}

/// Append the entries of `entities` that still fit the shared [`MAX_ENTNFO_BODY`] budget.
fn push_map_entities(
    body: &mut String,
    used: &mut usize,
    entities: &[MapEntity],
    layers: bool,
) -> usize {
    let mut cnt = 0usize;
    let mut entry = String::new();
    for e in entities {
        entry.clear();
        push_map_entity(&mut entry, e, layers);
        if *used + entry.len() > MAX_ENTNFO_BODY {
            tracing::debug!(dropped = entities.len() - cnt, "entnfo truncated");
            break;
        }
        body.push_str(&entry);
        *used += entry.len();
        cnt += 1;
    }
    cnt
}

/// g_teammapdata.c:G_SendMapEntityInfo: the viewer's team list in its own block (`entnfo <n> 0
/// ...` for Axis, `entnfo 0 <n> ...` for Allies). Native `radar_intel` contacts go in the other
/// (enemy) block so cgame draws them in the enemy's color. `None` (nothing sent) when both are
/// empty.
fn entnfo_command(
    team: EntityTeam,
    own: &[MapEntity],
    contacts: &[MapEntity],
    layers: bool,
) -> Option<String> {
    let mut used = 0usize;
    let mut own_body = String::new();
    let own_cnt = push_map_entities(&mut own_body, &mut used, own, layers);
    let mut enemy_body = String::new();
    let enemy_cnt = push_map_entities(&mut enemy_body, &mut used, contacts, layers);
    if own_cnt == 0 && enemy_cnt == 0 {
        return None;
    }
    Some(match team {
        EntityTeam::Axis => format!("entnfo {own_cnt} {enemy_cnt}{own_body}{enemy_body}"),
        _ => format!("entnfo {enemy_cnt} {own_cnt}{enemy_body}{own_body}"),
    })
}

/// Sightings of one enemy target by members of a viewing team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TeamSighting {
    first_viewer: i32,
    viewer_count: u16,
}

impl TeamSighting {
    fn record(map: &mut HashMap<i32, Self>, target_id: i32, viewer: i32) {
        map.entry(target_id)
            .and_modify(|s| {
                if s.first_viewer != viewer {
                    s.viewer_count = s.viewer_count.saturating_add(1);
                }
            })
            .or_insert(Self {
                first_viewer: viewer,
                viewer_count: 1,
            });
    }

    /// `true` when at least one teammate *other than* `recipient` sees this target.
    const fn seen_by_other_teammate(self, recipient: i32) -> bool {
        self.viewer_count >= 2 || (self.viewer_count == 1 && self.first_viewer != recipient)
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

/// `mapEntityData[0]` (Axis) / `[1]` (Allies).
const fn team_slot(team: EntityTeam) -> Option<usize> {
    match team {
        EntityTeam::Axis => Some(0),
        EntityTeam::Allies => Some(1),
        EntityTeam::Neutral => None,
    }
}

fn in_limbo(p: &NativePlayer) -> bool {
    p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
}

/// g_teammapdata.c:G_SetupFrustum + G_CullPointAndRadius (radius 0): `point` lies strictly
/// inside the four side planes of a `fov_deg` view from `eye` along `view_angles`.
fn in_view_frustum(eye: Vec3, view_angles: Vec3, fov_deg: f32, point: Vec3) -> bool {
    let (forward, right, up) = angle_vectors(view_angles);
    let (xs, xc) = (fov_deg.to_radians() * 0.5).sin_cos();
    let d = point - eye;
    [
        forward * xs + right * xc,
        forward * xs - right * xc,
        forward * xs + up * xc,
        forward * xs - up * xc,
    ]
    .iter()
    .all(|n| n.dot(d) > 0.0)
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

impl NativeVehicleGameHost {
    /// `level.sortedClients` (`SortRanks`): players by score, highest first, then spectators.
    fn sorted_feed_clients(&self) -> Vec<i32> {
        let mut order: Vec<(i32, bool, i32)> = self
            .players
            .iter()
            .map(|(&cid, p)| {
                (
                    cid,
                    p.spectator,
                    i32::from(p.wire_ps.persistant[PERS_SCORE]),
                )
            })
            .collect();
        order.sort_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)).then(a.0.cmp(&b.0)));
        order.into_iter().map(|(cid, ..)| cid).collect()
    }

    /// `s.powerups` as published in the player's entity state.
    fn feed_powerups(&self, client_num: i32, p: &NativePlayer) -> i32 {
        self.player_entity_state(client_num, p).powerups
    }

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

    /// g_cmds.c:G_SendScore_Add for every client. Native servers have no `level.teamScores`
    /// (ET only uses them in LMS), so both team scores are `0`. The time column counts minutes
    /// since `ClientBegin`.
    pub(super) fn scoreboard_commands(&self) -> Vec<String> {
        let now = self.last_frame_time;
        let rows: Vec<ScoreRow> = self
            .sorted_feed_clients()
            .into_iter()
            .filter_map(|cid| {
                let p = self.players.get(&cid)?;
                let mut respawns_left = i32::from(p.wire_ps.persistant[PERS_RESPAWNS_LEFT]);
                if respawns_left == 0 && in_limbo(p) {
                    respawns_left = -2;
                }
                let enter = self.team_feeds.enter_ms.get(&cid).copied().unwrap_or(now);
                let mut flags = 0;
                if p.wire_ps.e_flags & EF_READY != 0 {
                    flags |= 1;
                }
                if self.votes.is_bot_client(cid) {
                    flags |= 2;
                }
                Some(ScoreRow {
                    client_num: cid,
                    xp: i32::from(p.wire_ps.persistant[PERS_SCORE]),
                    ping: p.ping_ms.clamp(0, 999),
                    time_min: now.saturating_sub(enter).max(0) / 60_000,
                    powerups: self.feed_powerups(cid, p),
                    flags,
                    respawns_left,
                })
            })
            .collect();
        score_commands([0, 0], &rows)
    }

    /// Per-frame hook (`G_RunFrame` -> `CheckTeamStatus` / `G_UpdateTeamMapData`, and the
    /// `ClientThink_real` `entnfo` pulse).
    pub(super) fn team_feeds_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if level_time < self.team_feeds.last_frame_ms {
            // A new level restarted the clock.
            self.team_feeds = TeamFeedsState::default();
        }
        self.team_feeds.last_frame_ms = level_time;
        {
            let players = &self.players;
            let feeds = &mut self.team_feeds;
            feeds.enter_ms.retain(|cid, _| players.contains_key(cid));
            feeds.entnfo_live.retain(|cid| players.contains_key(cid));
            feeds.last_spot_ms.retain(|cid, _| players.contains_key(cid));
            for &cid in players.keys() {
                feeds.enter_ms.entry(cid).or_insert(level_time);
            }
            for team_spots in &mut feeds.active_spots {
                team_spots.retain(|_, spot| level_time < spot.expires_at_ms);
            }
        }
        if level_time.saturating_sub(self.team_feeds.last_team_location_ms) > TEAM_INFO_UPDATE_MS {
            self.team_feeds.last_team_location_ms = level_time;
            self.send_team_info(EntityTeam::Axis, engine);
            self.send_team_info(EntityTeam::Allies, engine);
        }
        if self.team_feeds.force_entnfo_update
            || level_time.saturating_sub(self.team_feeds.last_map_update_ms) >= MAP_ENTITY_UPDATE_MS
        {
            self.team_feeds.force_entnfo_update = false;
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

    /// Whether vehicle `idx` is an intact, non-dormant enemy vehicle for `viewer_team` (owned by
    /// the opposing team, or neutral and occupied by an opposing player).
    fn is_enemy_vehicle(&self, idx: usize, viewer_team: EntityTeam) -> bool {
        let Some(v) = self.vehicles.get(idx) else {
            return false;
        };
        if v.dormant || v.is_destroyed() {
            return false;
        }
        if v.team.is_enemy_of(viewer_team) {
            return true;
        }
        v.team == EntityTeam::Neutral
            && v.occupants
                .iter()
                .take(v.seat_count())
                .flatten()
                .any(|cid| {
                    self.players
                        .get(cid)
                        .is_some_and(|p| p.team.is_enemy_of(viewer_team))
                })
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
        let max_dist = (world_tr.fraction.clamp(0.0, 1.0) * SPOT_MAX_RANGE + 32.0)
            .min(SPOT_MAX_RANGE);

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
            .filter(|&(&cid, p)| {
                !p.spectator && p.team == team && !self.votes.is_bot_client(cid)
            })
            .map(|(&cid, _)| cid)
            .collect();
        mates.sort_unstable();
        for mate in mates {
            self.ordnance.notify(mate, msg.clone());
        }
        true
    }

    /// g_teammapdata.c:G_UpdateTeamMapData: rebuild the Axis / Allies command map lists.
    ///
    /// * players (not in limbo) on their own team's list, wounded ones as `ME_PLAYER_REVIVE`;
    /// * armed landmines on their team's list and, once spotted, on the enemy's
    ///   (`G_UpdateTeamMapData_LandMine`);
    /// * enemy players and enemy vehicles only when actively spotted via `+activate` / `spot`
    ///   (visible to the whole team) or currently within another teammate's view frustum + LOS
    ///   (visible to teammates other than the sole observer).
    fn team_map_entities(&self, now: i32, world: &dyn CollisionWorld) -> TeamMapLists {
        let mut lists: [Vec<MapEntity>; 2] = [Vec::new(), Vec::new()];
        let mut contacts: [Vec<EnemyContact>; 2] = [Vec::new(), Vec::new()];
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        let on_map = |p: &NativePlayer| !p.spectator && !in_limbo(p) && p.health > GIB_HEALTH;

        for &cid in &cids {
            let p = &self.players[&cid];
            if let Some(slot) = team_slot(p.team)
                && on_map(p)
            {
                lists[slot].push(player_map_entity(cid, p));
            }
        }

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
            if o.spotted {
                lists[1 - own].push(mine);
            }
            lists[own].push(mine);
        }

        // Gather live teammate LOS sightings for enemy players and enemy vehicles.
        let mut player_sightings: [HashMap<i32, TeamSighting>; 2] = Default::default();
        let mut vehicle_sightings: [HashMap<i32, TeamSighting>; 2] = Default::default();

        for &cid in &cids {
            let p = &self.players[&cid];
            let Some(slot) = team_slot(p.team) else {
                continue;
            };
            if !on_map(p) || p.health <= 0 {
                continue;
            }
            let (eye, angles) = Self::viewer_eye_and_angles(p);
            if !eye.is_finite() || !angles.is_finite() {
                continue;
            }
            for &other in &cids {
                let t = &self.players[&other];
                if other == cid || !on_map(t) || t.health <= 0 || !t.team.is_enemy_of(p.team) {
                    continue;
                }
                let o = t.pm_ps.origin;
                let seen = [
                    o + Vec3::new(0.0, 0.0, t.pm_ps.mins.z),
                    o,
                    o + Vec3::new(0.0, 0.0, t.pm_ps.maxs.z),
                ]
                .into_iter()
                .any(|pt| {
                    pt.is_finite()
                        && in_view_frustum(eye, angles, TEAM_LOS_FRUSTUM_DEG, pt)
                        && visible_point(world, cid, other, eye, pt)
                });
                if seen {
                    TeamSighting::record(&mut player_sightings[slot], other, cid);
                }
            }
            for (idx, v) in self.vehicles.iter().enumerate() {
                if !self.is_enemy_vehicle(idx, p.team) {
                    continue;
                }
                let (vmin, vmax) = vehicle_world_bounds_with_spec(&v.move_state, &v.spec);
                let center = (vmin + vmax) * 0.5;
                let roof = Vec3::new(center.x, center.y, vmax.z);
                let seen = [center, roof].into_iter().any(|pt| {
                    pt.is_finite()
                        && in_view_frustum(eye, angles, TEAM_LOS_FRUSTUM_DEG, pt)
                        && visible_point(world, cid, v.entity_num, eye, pt)
                });
                if seen {
                    TeamSighting::record(&mut vehicle_sightings[slot], v.entity_num, cid);
                }
            }
        }

        for (slot, team) in [(0usize, EntityTeam::Axis), (1usize, EntityTeam::Allies)] {
            let spots = &self.team_feeds.active_spots[slot];
            for &cid in &cids {
                let t = &self.players[&cid];
                if !on_map(t) || t.health <= 0 || !t.team.is_enemy_of(team) {
                    continue;
                }
                let actively_spotted = spots
                    .get(&SpottedTarget::Player(cid))
                    .is_some_and(|s| now < s.expires_at_ms);
                let sighting = player_sightings[slot].get(&cid).copied();
                if !actively_spotted && sighting.is_none() {
                    continue;
                }
                contacts[slot].push(EnemyContact {
                    entity: MapEntity {
                        ent_num: cid,
                        kind: if actively_spotted {
                            ME_SPOTTED_ENEMY
                        } else {
                            ME_RADAR_CONTACT
                        },
                        org: t.pm_ps.origin,
                        yaw: t.pm_ps.view_angles.y as i32,
                        data: cid,
                    },
                    actively_spotted,
                    sighting,
                });
            }
            for (idx, v) in self.vehicles.iter().enumerate() {
                if !self.is_enemy_vehicle(idx, team) {
                    continue;
                }
                let actively_spotted = spots
                    .get(&SpottedTarget::Vehicle(v.entity_num))
                    .is_some_and(|s| now < s.expires_at_ms);
                let sighting = vehicle_sightings[slot].get(&v.entity_num).copied();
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
        let (lists, contacts) = self.team_map_entities(now, engine.collision_world());
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        let mut visible_contacts = Vec::new();
        for cid in cids {
            if self.votes.is_bot_client(cid) {
                continue;
            }
            let Some(p) = self.players.get(&cid) else {
                continue;
            };
            let cmd = if p.spectator {
                None
            } else if let Some(slot) = team_slot(p.team) {
                visible_contacts.clear();
                for c in &contacts[slot] {
                    if c.actively_spotted
                        || c.sighting
                            .is_some_and(|s| s.seen_by_other_teammate(cid))
                    {
                        visible_contacts.push(c.entity);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(client_num: i32) -> ScoreRow {
        ScoreRow {
            client_num,
            xp: 12,
            ping: 50,
            time_min: 3,
            powerups: 0,
            flags: 0,
            respawns_left: -1,
        }
    }

    #[test]
    fn score_rows_follow_g_send_score_add() {
        let rows = [
            row(0),
            ScoreRow {
                client_num: 5,
                xp: 0,
                ping: 999,
                time_min: 0,
                powerups: 2,
                flags: 3,
                respawns_left: -2,
            },
        ];
        assert_eq!(
            score_commands([1, 2], &rows),
            vec!["sc0 1 2 2 0 12 50 3 0 0 -1 5 0 999 0 2 3 -2".to_owned()]
        );
        assert_eq!(score_commands([0, 0], &[]), vec!["sc0 0 0 0".to_owned()]);
    }

    #[test]
    fn sc0_holds_33_rows_and_the_rest_go_to_sc1() {
        let rows: Vec<ScoreRow> = (0..40).map(row).collect();
        let cmds = score_commands([0, 0], &rows);
        assert_eq!(cmds.len(), 2);
        assert!(cmds[0].starts_with("sc0 0 0 33 0 12 "));
        assert!(cmds[1].starts_with("sc1 7 33 12 50 3 0 0 -1 34 "));
        // Every row is sent exactly once, 7 values each.
        let values = |s: &str, skip: usize| s.split(' ').count() - skip;
        assert_eq!(values(&cmds[0], 4), 33 * 7);
        assert_eq!(values(&cmds[1], 2), 7 * 7);
    }

    #[test]
    fn score_buffer_overflow_spills_into_more_sc1_chunks() {
        let big = ScoreRow {
            client_num: 100,
            xp: 1_000_000_000,
            ping: 999,
            time_min: 100_000,
            powerups: 1_000_000_000,
            flags: 3,
            respawns_left: -2,
        };
        let rows = [big; 90];
        let cmds = score_commands([0, 0], &rows);
        assert!(cmds.len() >= 3);
        let mut total = 0;
        for (i, cmd) in cmds.iter().enumerate() {
            let tokens: Vec<&str> = cmd.split(' ').collect();
            let header = if i == 0 { 4 } else { 2 };
            assert_eq!(tokens[0], if i == 0 { "sc0" } else { "sc1" });
            let count: usize = tokens[header - 1].parse().unwrap();
            assert_eq!(tokens.len() - header, count * 7);
            // The rows fit `char buffer[987]` (+ the short header).
            assert!(cmd.len() < SCORE_BUFFER + 32, "{}", cmd.len());
            total += count;
        }
        assert_eq!(total, 90);
    }

    #[test]
    fn tinfo_uses_the_legacy_seven_value_rows() {
        let rows = [
            TeamInfoRow {
                client_num: 2,
                location: [-130, 4096, 24],
                health: 87,
                powerups: 2,
                ping: 40,
            },
            TeamInfoRow {
                client_num: 7,
                location: [0, 0, 0],
                health: -1,
                powerups: 0,
                ping: 0,
            },
        ];
        assert_eq!(
            tinfo_commands(&rows),
            vec!["tinfo 2 2 -130 4096 24 87 2 40 7 0 0 0 -1 0 0".to_owned()]
        );
        assert_eq!(tinfo_commands(&[]), vec!["tinfo 0".to_owned()]);
    }

    #[test]
    fn large_teams_split_tinfo_below_the_buffer() {
        let rows: Vec<TeamInfoRow> = (0..100)
            .map(|c| TeamInfoRow {
                client_num: c,
                location: [-12_345, -23_456, -1_234],
                health: 100,
                powerups: 0,
                ping: 999,
            })
            .collect();
        let cmds = tinfo_commands(&rows);
        assert!(cmds.len() > 1);
        let mut total = 0;
        for cmd in &cmds {
            let mut it = cmd.split(' ');
            assert_eq!(it.next(), Some("tinfo"));
            let n: usize = it.next().unwrap().parse().unwrap();
            assert_eq!(it.count(), n * 7);
            assert!(cmd.len() <= TINFO_BUFFER + 10);
            total += n;
        }
        assert_eq!(total, 100);
    }

    #[test]
    fn map_entities_are_quantized_like_g_push_map_entity_to_buffer() {
        let player = MapEntity {
            ent_num: 3,
            kind: ME_PLAYER,
            org: Vec3::new(-200.0, 300.0, 513.0),
            yaw: -90,
            data: 3,
        };
        let mut buf = String::new();
        push_map_entity(&mut buf, &player, false);
        // `(int)-200 / 128` truncates toward zero.
        assert_eq!(buf, " 0 -1 2 -90 3");
        buf.clear();
        push_map_entity(&mut buf, &player, true);
        assert_eq!(buf, " 0 -1 2 4 -90 3");

        let construct = MapEntity {
            kind: ME_CONSTRUCT,
            data: 77,
            ..player
        };
        buf.clear();
        push_map_entity(&mut buf, &construct, false);
        assert_eq!(buf, " 4 -1 2 77");
    }

    #[test]
    fn entnfo_lists_go_in_the_viewers_team_block() {
        let ents = [
            MapEntity {
                ent_num: 1,
                kind: ME_PLAYER_REVIVE,
                org: Vec3::new(128.0, 256.0, 0.0),
                yaw: 45,
                data: 1,
            },
            MapEntity {
                ent_num: 900,
                kind: ME_LANDMINE,
                org: Vec3::new(1024.0, -1024.0, 0.0),
                yaw: 0,
                data: 2,
            },
            MapEntity {
                ent_num: 4,
                kind: ME_RADAR_CONTACT,
                org: Vec3::new(0.0, 0.0, 0.0),
                yaw: 10,
                data: 4,
            },
        ];
        let (own, radar) = ents.split_at(2);
        // Own entries in the viewer's block, radar contacts in the enemy block (Axis first).
        assert_eq!(
            entnfo_command(EntityTeam::Axis, own, radar, false).as_deref(),
            Some("entnfo 2 1 1 1 2 45 1 7 8 -8 0 2 64 0 0 10 4")
        );
        assert_eq!(
            entnfo_command(EntityTeam::Allies, own, radar, false).as_deref(),
            Some("entnfo 1 2 64 0 0 10 4 1 1 2 45 1 7 8 -8 0 2")
        );
        assert_eq!(
            entnfo_command(EntityTeam::Allies, &own[..1], &[], false).as_deref(),
            Some("entnfo 0 1 1 1 2 45 1")
        );
        assert_eq!(entnfo_command(EntityTeam::Axis, &[], &[], false), None);
    }

    #[test]
    fn entnfo_stays_below_the_server_command_limit() {
        let ents: Vec<MapEntity> = (0..200)
            .map(|c| MapEntity {
                ent_num: c,
                kind: ME_PLAYER,
                org: Vec3::new(-65_000.0, -65_000.0, 0.0),
                yaw: -179,
                data: c,
            })
            .collect();
        let cmd = entnfo_command(EntityTeam::Allies, &ents, &ents[..5], false).unwrap();
        assert!(cmd.len() < 1022, "{}", cmd.len());
        let mut it = cmd.split(' ');
        assert_eq!(it.next(), Some("entnfo"));
        let axis: usize = it.next().unwrap().parse().unwrap();
        let allies: usize = it.next().unwrap().parse().unwrap();
        // The own list fills the budget first; the radar contacts no longer fit.
        assert_eq!(axis, 0);
        assert!(allies > 0);
        assert_eq!(it.count(), (axis + allies) * 5);
    }

    #[test]
    fn covert_frustum_is_the_wide_g_setup_frustum_view() {
        let eye = Vec3::new(0.0, 0.0, 40.0);
        let ahead = Vec3::ZERO; // yaw 0 looks down +X
        assert!(in_view_frustum(
            eye,
            ahead,
            TEAM_LOS_FRUSTUM_DEG,
            Vec3::new(500.0, 0.0, 40.0)
        ));
        // 45 degrees off-axis is inside the 106.27 degree view, 60 degrees is not.
        assert!(in_view_frustum(
            eye,
            ahead,
            TEAM_LOS_FRUSTUM_DEG,
            Vec3::new(500.0, 500.0, 40.0)
        ));
        assert!(!in_view_frustum(
            eye,
            ahead,
            TEAM_LOS_FRUSTUM_DEG,
            Vec3::new(500.0, 866.0, 40.0)
        ));
        assert!(!in_view_frustum(
            eye,
            ahead,
            TEAM_LOS_FRUSTUM_DEG,
            Vec3::new(-500.0, 0.0, 40.0)
        ));
        // Radius 0: a point on the eye itself is culled (`dist <= radius`).
        assert!(!in_view_frustum(eye, ahead, TEAM_LOS_FRUSTUM_DEG, eye));
    }

    #[test]
    fn team_sighting_requires_another_teammate_for_passive_minimap_visibility() {
        let mut sightings = HashMap::new();
        TeamSighting::record(&mut sightings, 10, 1);
        let s = sightings[&10];
        assert!(
            !s.seen_by_other_teammate(1),
            "sole observer does not get a passive minimap reveal from their own sight"
        );
        assert!(
            s.seen_by_other_teammate(2),
            "another teammate sees the enemy sighted by client 1"
        );
        // Same viewer recorded again does not double-count.
        TeamSighting::record(&mut sightings, 10, 1);
        assert!(!sightings[&10].seen_by_other_teammate(1));
        // Once a second teammate also sees the enemy, both teammates see them.
        TeamSighting::record(&mut sightings, 10, 2);
        assert!(sightings[&10].seen_by_other_teammate(1));
        assert!(sightings[&10].seen_by_other_teammate(2));
    }
}
