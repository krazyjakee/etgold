//! Wire format builders for `sc0` / `sc1` scoreboards, `tinfo` team overlays, and `entnfo`
//! command-map feeds (ET:Legacy `G_SendScore`, `TeamplayInfoMessage`, `G_SendMapEntityInfo`).

use std::fmt::Write as _;

use etgold_physics::PmFlags;
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::vehicles::host::NativeVehicleGameHost;
use crate::vehicles::host::xp_stats::PERS_SCORE;
use crate::vehicles::player::NativePlayer;

/// `PERS_RESPAWNS_LEFT`: `-1` = unlimited lives.
const PERS_RESPAWNS_LEFT: usize = 7;
/// `EF_READY`: the player readied up in warmup.
const EF_READY: i32 = 0x0000_0008;

/// `G_SendScore`: `char buffer[987]` (1022 minus the `sc0` prefix and the count).
pub(super) const SCORE_BUFFER: usize = 987;
/// `G_SendScore`: at most 33 rows in `sc0`, the rest go in `sc1`.
const SC0_MAX_ROWS: usize = 33;
/// `TeamplayInfoMessage`: `char string[1024]`, 10 chars reserved for the `tinfo` prefix.
pub(super) const TINFO_BUFFER: usize = 1024 - 10;
/// `entnfo` body limit: `SV_SendServerCommand` drops commands over 1022 bytes, so entries past
/// this are left out instead of losing the whole message.
const MAX_ENTNFO_BODY: usize = 1_000;

/// `mapEntityType_t`.
pub(super) const ME_PLAYER: i32 = 0;
pub(super) const ME_PLAYER_REVIVE: i32 = 1;
pub(super) const ME_PLAYER_OBJECTIVE: i32 = 3;
pub(super) const ME_CONSTRUCT: i32 = 4;
const ME_DESTRUCT: i32 = 5;
const ME_DESTRUCT_2: i32 = 6;
pub(super) const ME_LANDMINE: i32 = 7;
const ME_TANK: i32 = 8;
const ME_TANK_DEAD: i32 = 9;
const ME_COMMANDMAP_MARKER: i32 = 10;
/// ETGold Native: an enemy player seen by another teammate or by the radar dish
/// (`map_entity_type::NATIVE_RADAR_CONTACT`, `kind x y yaw client`).
pub(super) const ME_RADAR_CONTACT: i32 = 64;
/// ETGold Native: an enemy player actively spotted via `+activate` / `spot`
/// (`map_entity_type::NATIVE_SPOTTED_ENEMY`, `kind x y yaw client`).
pub(super) const ME_SPOTTED_ENEMY: i32 = 65;
/// ETGold Native: an enemy vehicle currently seen by another teammate
/// (`map_entity_type::NATIVE_ENEMY_VEHICLE`, `kind x y yaw entity_num`).
pub(super) const ME_ENEMY_VEHICLE: i32 = 66;
/// ETGold Native: an enemy vehicle actively spotted via `+activate` / `spot`
/// (`map_entity_type::NATIVE_SPOTTED_VEHICLE`, `kind x y yaw entity_num`).
pub(super) const ME_SPOTTED_VEHICLE: i32 = 67;

pub(super) fn in_limbo(p: &NativePlayer) -> bool {
    p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
}

/// One `G_SendScore_Add` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ScoreRow {
    pub client_num: i32,
    pub xp: i32,
    pub ping: i32,
    pub time_min: i32,
    pub powerups: i32,
    /// `1` ready, `2` bot.
    pub flags: i32,
    pub respawns_left: i32,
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
pub(super) fn score_commands(team_scores: [i32; 2], rows: &[ScoreRow]) -> Vec<String> {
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
pub(super) struct TeamInfoRow {
    pub client_num: i32,
    /// `pers.teamState.location`: the integer origin.
    pub location: [i32; 3],
    /// `-1` in limbo, else `STAT_HEALTH` clamped at `0`.
    pub health: i32,
    pub powerups: i32,
    pub ping: i32,
}

/// g_team.c:TeamplayInfoMessage (ET:Legacy, 7 values per player):
/// `tinfo <n> (client x y z health powerups ping)*`. A team too large for one buffer (only
/// possible on large native servers) is split into several `tinfo`s, which cgame merges.
pub(super) fn tinfo_commands(rows: &[TeamInfoRow]) -> Vec<String> {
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
pub(super) struct MapEntity {
    /// Entity number (`G_FindMapEntityData` key).
    pub ent_num: i32,
    pub kind: i32,
    pub org: Vec3,
    pub yaw: i32,
    pub data: i32,
}

/// g_teammapdata.c:G_PushMapEntityToBuffer: ` type x y [z] [yaw] data` with positions in
/// 128-unit steps (`(int)org / 128`, truncating toward zero); objective-like types carry no yaw.
pub(super) fn push_map_entity(buf: &mut String, e: &MapEntity, layers: bool) {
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
pub(super) fn entnfo_command(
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

impl NativeVehicleGameHost {
    /// `level.sortedClients` (`SortRanks`): players by score, highest first, then spectators.
    pub(super) fn sorted_feed_clients(&self) -> Vec<i32> {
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
    pub(super) fn feed_powerups(&self, client_num: i32, p: &NativePlayer) -> i32 {
        self.player_entity_state(client_num, p).powerups
    }

    /// g_cmds.c:G_SendScore_Add for every client. Native servers have no `level.teamScores`
    /// (ET only uses them in LMS), so both team scores are `0`. The time column counts minutes
    /// since `ClientBegin`.
    pub(in crate::vehicles::host) fn scoreboard_commands(&self) -> Vec<String> {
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
}
