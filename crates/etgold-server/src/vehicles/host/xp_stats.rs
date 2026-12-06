//! Native host XP, skill progression, military ranks, combat stats and debriefing feeds
//! (ET:Legacy `g_stats.c` + `g_cmds.c` `G_Intermission*` + `G_createStats`).
//!
//! Tracks per-player skill XP across all 7 W:ET skill trees, derives skill levels (`0..=4`) and
//! military rank (`0..=10`), synchronizes `STAT_XP`, `PERS_SCORE`, `PERS_RANK`, `PERS_KILLED`,
//! `PERS_REVIVE_COUNT`, and `CS_PLAYERS` (`r`/`m`/`s`/`w`), emits `xpgain` popups, and answers
//! `impt`, `impkd`, `imwa`, `imws`, `sgstats`, `weaponstats`, `stshots`, plus `CS_ENDGAME_STATS`,
//! `CS_AXIS_MAPS_XP`, and `CS_ALLIED_MAPS_XP` on intermission.

mod model;
mod reports;

pub(in crate::vehicles) use model::*;

use etgold_physics::bg_classes::SK_NUM_SKILLS;

use self::model::{SKILL_DISPLAY_NAMES, kill_skill_for_mod, sanitize_xp_reason};
use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, MOD_BACKSTAB, MOD_SWITCHTEAM};
use crate::vehicles::player::{clamp_i16, publish_player_info};
use crate::xpsave::sanitize_skill_xp;

const CS_AXIS_MAPS_XP: u16 = 34;
const CS_ALLIED_MAPS_XP: u16 = 35;
const CS_ENDGAME_STATS: u16 = 37;

/// Assist window (ms): enemy players who damaged the victim within this window before death earn
/// a kill assist.
const ASSIST_WINDOW_MS: i32 = 10_000;
/// Engineer vehicle repair HP needed per `+2` Engineering XP tick.
const VEHICLE_REPAIR_XP_HP_STEP: i32 = 50;

impl NativeVehicleGameHost {
    /// Silently apply `skill_xp` onto `client_num` (built-in XP save restore or reset),
    /// recomputing skill levels, medals, rank, `STAT_XP`, `PERS_SCORE`, `PERS_RANK`, max health,
    /// fresh-spawn loadout perks, and `CS_PLAYERS` without emitting `xpgain` / promotion spam.
    pub(super) fn apply_saved_skill_xp(
        &mut self,
        client_num: i32,
        skill_xp: [f32; SK_NUM_SKILLS],
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let sanitized = sanitize_skill_xp(skill_xp);
        let fresh_spawn = {
            let Some(p) = self.players.get_mut(&client_num) else {
                return false;
            };
            p.stats.skill_xp = sanitized;
            let _ = p.stats.refresh_levels_and_rank();
            p.stats.info_dirty = false;
            let is_fresh =
                !p.spectator && p.health > 0 && !p.fired_since_spawn && !p.moved_since_spawn;
            if is_fresh {
                p.apply_spawn_loadout();
            } else {
                sync_player_xp_to_ps(p);
            }
            is_fresh
        };
        if fresh_spawn {
            self.finish_spawn(client_num, self.last_frame_time);
        } else {
            self.refresh_max_health();
            if let Some(p) = self.players.get_mut(&client_num)
                && !p.spectator
                && p.health > p.max_health
            {
                p.health = p.max_health;
                p.pm_ps.stats[etgold_physics::STAT_HEALTH] = p.health;
                p.wire_ps.stats[etgold_physics::STAT_HEALTH] = clamp_i16(p.health);
            }
        }
        if let Some(p) = self.players.get(&client_num) {
            publish_player_info(engine, client_num, p);
        }
        true
    }

    /// Award (or deduct) `points` XP in `skill` (`0..SK_NUM_SKILLS`) to `client_num`, updating
    /// `STAT_XP`, `PERS_SCORE`, `PERS_RANK`, `skill_levels`, and queuing an `xpgain` popup.
    pub(in crate::vehicles) fn add_skill_points(
        &mut self,
        client_num: i32,
        skill: usize,
        points: f32,
        reason: &str,
    ) {
        if skill >= SK_NUM_SKILLS || !points.is_finite() || points == 0.0 {
            return;
        }
        let is_bot = self.votes.is_bot_client(client_num);
        let Some(p) = self.players.get_mut(&client_num) else {
            return;
        };
        if p.spectator {
            return;
        }
        p.stats.skill_xp[skill] = (p.stats.skill_xp[skill] + points).max(0.0);
        let promotions = p.stats.refresh_levels_and_rank();
        sync_player_xp_to_ps(p);

        if !is_bot {
            let clean = sanitize_xp_reason(reason);
            self.xp_stats.pending_commands.push((
                client_num,
                format!("xpgain {skill} {points:.6} \"{clean}\""),
            ));
            for (promoted_skill, level) in promotions {
                let sname = SKILL_DISPLAY_NAMES
                    .get(promoted_skill)
                    .copied()
                    .unwrap_or("Skill");
                self.xp_stats.pending_commands.push((
                    client_num,
                    format!("cpm \"^2You have been promoted to {sname} Level {level}!\""),
                ));
            }
        }
    }

    /// Record a weapon shot fired by `shooter_client` (for accuracy / `imws` / `gstats`).
    pub(in crate::vehicles) fn record_weapon_shot(&mut self, shooter_client: i32, weapon: i32) {
        let Some(ws) = weapon_to_ws(weapon) else {
            return;
        };
        if let Some(p) = self.players.get_mut(&shooter_client)
            && !p.spectator
        {
            p.stats.weapons[ws].shots = p.stats.weapons[ws].shots.saturating_add(1);
        }
    }

    /// Record a direct weapon hit on a player (accuracy, headshots, hit regions).
    pub(in crate::vehicles) fn record_weapon_hit(
        &mut self,
        shooter_client: i32,
        victim: i32,
        weapon: i32,
        mod_id: i32,
        headshot: bool,
        region: Option<HitRegion>,
    ) {
        let Some(victim_team) = self.players.get(&victim).map(|p| p.team) else {
            return;
        };
        let Some(shooter_team) = self.players.get(&shooter_client).map(|p| p.team) else {
            return;
        };
        if shooter_client == victim || shooter_team == victim_team {
            return;
        }
        let Some(p) = self.players.get_mut(&shooter_client) else {
            return;
        };
        if let Some(ws) = mod_to_ws(mod_id, weapon) {
            p.stats.weapons[ws].hits = p.stats.weapons[ws].hits.saturating_add(1);
            if headshot {
                p.stats.weapons[ws].headshots = p.stats.weapons[ws].headshots.saturating_add(1);
            }
        }
        if let Some(r) = region {
            let idx = r as usize;
            p.stats.hit_regions[idx] = p.stats.hit_regions[idx].saturating_add(1);
        }
    }

    /// Record damage dealt to a living player (`damage_given`, `damage_received`, assist tracking).
    pub(in crate::vehicles) fn record_player_damage(
        &mut self,
        victim: i32,
        attacker: i32,
        damage: i32,
        level_time: i32,
    ) {
        if damage <= 0 {
            return;
        }
        let victim_team = self.players.get(&victim).map(|p| p.team);
        let attacker_team = self.players.get(&attacker).map(|p| p.team);
        let same_team = victim_team.is_some() && attacker_team == victim_team && attacker != victim;

        if same_team {
            if let Some(a) = self.players.get_mut(&attacker) {
                a.stats.team_damage_given = a.stats.team_damage_given.saturating_add(damage);
            }
            if let Some(v) = self.players.get_mut(&victim) {
                v.stats.team_damage_received = v.stats.team_damage_received.saturating_add(damage);
            }
        } else {
            if attacker != victim
                && let Some(a) = self.players.get_mut(&attacker)
            {
                a.stats.damage_given = a.stats.damage_given.saturating_add(damage);
            }
            if let Some(v) = self.players.get_mut(&victim) {
                v.stats.damage_received = v.stats.damage_received.saturating_add(damage);
                if attacker != victim && attacker_team.is_some() {
                    if let Some(entry) = v
                        .stats
                        .recent_damagers
                        .iter_mut()
                        .find(|(cid, _)| *cid == attacker)
                    {
                        entry.1 = level_time;
                    } else {
                        v.stats.recent_damagers.push((attacker, level_time));
                    }
                }
            }
        }
    }

    /// Record a player death, kills, assists, weapon kills/deaths, and kill XP (`player_die`).
    pub(in crate::vehicles) fn record_player_death_and_kill_xp(
        &mut self,
        victim: i32,
        attacker: i32,
        cause: DamageCause,
        level_time: i32,
    ) {
        if cause.mod_id == MOD_SWITCHTEAM {
            return;
        }
        let Some(victim_team) = self.players.get(&victim).map(|p| p.team) else {
            return;
        };
        let ws = mod_to_ws(cause.mod_id, cause.weapon);
        let recent_damagers = if let Some(v) = self.players.get_mut(&victim) {
            v.stats.deaths = v.stats.deaths.saturating_add(1);
            if let Some(w) = ws {
                v.stats.weapons[w].deaths = v.stats.weapons[w].deaths.saturating_add(1);
            }
            sync_player_xp_to_ps(v);
            std::mem::take(&mut v.stats.recent_damagers)
        } else {
            Vec::new()
        };

        let attacker_team = self.players.get(&attacker).map(|p| p.team);
        let is_self_or_world = attacker == victim || attacker_team.is_none();
        if is_self_or_world {
            if let Some(v) = self.players.get_mut(&victim) {
                v.stats.self_kills = v.stats.self_kills.saturating_add(1);
            }
            return;
        }

        if attacker_team == Some(victim_team) {
            if let Some(a) = self.players.get_mut(&attacker) {
                a.stats.team_kills = a.stats.team_kills.saturating_add(1);
            }
            self.add_skill_points(attacker, SK_BATTLE_SENSE, -3.0, "team kill");
            return;
        }

        // Enemy kill!
        if let Some(a) = self.players.get_mut(&attacker) {
            a.stats.kills = a.stats.kills.saturating_add(1);
            if let Some(w) = ws {
                a.stats.weapons[w].kills = a.stats.weapons[w].kills.saturating_add(1);
            }
        }
        let skill = kill_skill_for_mod(cause.mod_id);
        let (xp, reason) = if cause.headshot {
            (5.0, "headshot kill")
        } else if cause.mod_id == MOD_BACKSTAB {
            (5.0, "backstab kill")
        } else {
            (3.0, "enemy kill")
        };
        self.add_skill_points(attacker, skill, xp, reason);
        self.add_skill_points(attacker, SK_BATTLE_SENSE, 1.0, "combat");

        // Credit kill assists to other enemies who recently damaged the victim.
        let cutoff = level_time.saturating_sub(ASSIST_WINDOW_MS);
        for (assister, hit_ms) in recent_damagers {
            if assister == attacker || assister == victim || hit_ms < cutoff {
                continue;
            }
            let same_as_victim = self
                .players
                .get(&assister)
                .is_none_or(|p| p.spectator || p.team == victim_team);
            if same_as_victim {
                continue;
            }
            if let Some(p) = self.players.get_mut(&assister) {
                p.stats.assists = p.stats.assists.saturating_add(1);
            }
            self.add_skill_points(assister, SK_BATTLE_SENSE, 1.0, "kill assist");
        }
    }

    /// Record a gib (`gib_player`) and award Battle Sense XP when finishing a downed enemy body.
    pub(in crate::vehicles) fn record_player_gib(
        &mut self,
        victim: i32,
        attacker: i32,
        was_alive: bool,
    ) {
        if attacker == victim {
            return;
        }
        let Some(victim_team) = self.players.get(&victim).map(|p| p.team) else {
            return;
        };
        let Some(attacker_team) = self.players.get(&attacker).map(|p| p.team) else {
            return;
        };
        if attacker_team == victim_team {
            if let Some(a) = self.players.get_mut(&attacker) {
                a.stats.team_gibs = a.stats.team_gibs.saturating_add(1);
            }
        } else {
            if let Some(a) = self.players.get_mut(&attacker) {
                a.stats.gibs = a.stats.gibs.saturating_add(1);
            }
            if !was_alive {
                self.add_skill_points(attacker, SK_BATTLE_SENSE, 1.0, "gibbing an enemy");
            }
        }
    }

    /// Award engineer repair XP when repairing a friendly vehicle (`VEHICLE_REPAIR_XP_HP_STEP` HP
    /// or full repair).
    pub(in crate::vehicles) fn record_vehicle_repair(
        &mut self,
        engineer: i32,
        repaired_hp: i32,
        now_full: bool,
    ) {
        if repaired_hp <= 0 {
            return;
        }
        let grants = if let Some(p) = self.players.get_mut(&engineer) {
            p.stats.repair_xp_accum = p.stats.repair_xp_accum.saturating_add(repaired_hp);
            let mut g = p.stats.repair_xp_accum / VEHICLE_REPAIR_XP_HP_STEP;
            p.stats.repair_xp_accum %= VEHICLE_REPAIR_XP_HP_STEP;
            if now_full && g == 0 && p.stats.repair_xp_accum >= 10 {
                g = 1;
                p.stats.repair_xp_accum = 0;
            }
            g
        } else {
            0
        };
        if grants > 0 {
            self.add_skill_points(
                engineer,
                SK_EXPLOSIVES_AND_CONSTRUCTION,
                (grants * 2) as f32,
                "repairing a vehicle",
            );
        }
    }

    /// Per-frame stats upkeep: accumulate team play time, flush `xpgain` / promotion commands,
    /// and republish any dirty `CS_PLAYERS` configstrings.
    pub(super) fn xp_stats_frame(&mut self, dt_ms: i32, engine: &mut dyn GameEngineBridge) {
        if dt_ms > 0 && !self.xp_stats.intermission {
            for p in self.players.values_mut() {
                if p.spectator {
                    continue;
                }
                match p.team {
                    EntityTeam::Axis => {
                        p.stats.time_axis_ms = p.stats.time_axis_ms.saturating_add(dt_ms);
                        p.stats.time_played_ms = p.stats.time_played_ms.saturating_add(dt_ms);
                    }
                    EntityTeam::Allies => {
                        p.stats.time_allies_ms = p.stats.time_allies_ms.saturating_add(dt_ms);
                        p.stats.time_played_ms = p.stats.time_played_ms.saturating_add(dt_ms);
                    }
                    EntityTeam::Neutral => {}
                }
            }
        }
        self.flush_xp_and_player_info(engine);
    }

    /// Flush queued `xpgain` / promotion server commands and dirty `CS_PLAYERS` configstrings.
    pub(super) fn flush_xp_and_player_info(&mut self, engine: &mut dyn GameEngineBridge) {
        let pending = std::mem::take(&mut self.xp_stats.pending_commands);
        for (cid, cmd) in pending {
            engine.send_server_command(cid, &cmd);
        }
        let dirty: Vec<i32> = self
            .players
            .iter()
            .filter_map(|(&cid, p)| p.stats.info_dirty.then_some(cid))
            .collect();
        for cid in dirty {
            if let Some(p) = self.players.get_mut(&cid) {
                p.stats.info_dirty = false;
            }
            if let Some(p) = self.players.get(&cid) {
                publish_player_info(engine, cid, p);
            }
        }
    }

    /// Intermission transition hook: freeze play timers, publish `CS_ENDGAME_STATS`,
    /// `CS_AXIS_MAPS_XP`, and `CS_ALLIED_MAPS_XP`, flush `CS_PLAYERS`, and broadcast final
    /// `sc0` / `sc1` to all clients.
    pub(super) fn enter_intermission_stats(&mut self, engine: &mut dyn GameEngineBridge) {
        if self.xp_stats.intermission {
            return;
        }
        self.xp_stats.intermission = true;
        self.flush_xp_and_player_info(engine);

        let (axis_xp, allies_xp) = self.build_team_maps_xp_strings();
        engine.set_configstring(CS_AXIS_MAPS_XP, &axis_xp);
        engine.set_configstring(CS_ALLIED_MAPS_XP, &allies_xp);

        let endgame = self.build_endgame_awards_configstring();
        engine.set_configstring(CS_ENDGAME_STATS, &endgame);

        for line in self.scoreboard_commands() {
            engine.send_server_command(-1, &line);
        }
    }
}
