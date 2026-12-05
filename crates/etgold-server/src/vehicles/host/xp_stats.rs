//! Native host XP, skill progression, military ranks, combat stats and debriefing feeds
//! (ET:Legacy `g_stats.c` + `g_cmds.c` `G_Intermission*` + `G_createStats`).
//!
//! Tracks per-player skill XP across all 7 W:ET skill trees, derives skill levels (`0..=4`) and
//! military rank (`0..=10`), synchronizes `STAT_XP`, `PERS_SCORE`, `PERS_RANK`, `PERS_KILLED`,
//! `PERS_REVIVE_COUNT`, and `CS_PLAYERS` (`r`/`m`/`s`/`w`), emits `xpgain` popups, and answers
//! `impt`, `impkd`, `imwa`, `imws`, `sgstats`, `weaponstats`, `stshots`, plus `CS_ENDGAME_STATS`,
//! `CS_AXIS_MAPS_XP`, and `CS_ALLIED_MAPS_XP` on intermission.

use std::fmt::Write as _;

use etgold_physics::bg_classes::{
    SK_NUM_SKILLS, WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT,
    WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA, WP_CARBINE, WP_COLT, WP_DYNAMITE, WP_FG42, WP_FG42_SCOPE,
    WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE, WP_GPG40, WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LANDMINE,
    WP_LUGER, WP_M7, WP_MEDIC_SYRINGE, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40,
    WP_PANZERFAUST, WP_SATCHEL, WP_SATCHEL_DET, WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_MARKER,
    WP_STEN, WP_THOMPSON,
};

use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::combat::{DamageCause, MOD_BACKSTAB, MOD_FLAMETHROWER, MOD_SWITCHTEAM};
use crate::vehicles::ordnance::{WP_ARTY, means_of_death as mod_};
use crate::vehicles::player::{NativePlayer, clamp_i16, publish_player_info};
use crate::xpsave::sanitize_skill_xp;

/// `SK_BATTLE_SENSE`.
pub(in crate::vehicles) const SK_BATTLE_SENSE: usize = 0;
/// `SK_EXPLOSIVES_AND_CONSTRUCTION`.
pub(in crate::vehicles) const SK_EXPLOSIVES_AND_CONSTRUCTION: usize = 1;
/// `SK_FIRST_AID`.
pub(in crate::vehicles) const SK_FIRST_AID: usize = 2;
/// `SK_SIGNALS`.
pub(in crate::vehicles) const SK_SIGNALS: usize = 3;
/// `SK_LIGHT_WEAPONS`.
pub(in crate::vehicles) const SK_LIGHT_WEAPONS: usize = 4;
/// `SK_HEAVY_WEAPONS`.
pub(in crate::vehicles) const SK_HEAVY_WEAPONS: usize = 5;
/// `SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS`.
pub(in crate::vehicles) const SK_MILITARY_INTELLIGENCE: usize = 6;

/// Standard W:ET skill level XP thresholds (`skillLevels[NUM_SKILL_LEVELS]`).
const SKILL_XP_THRESHOLDS: [f32; 4] = [20.0, 50.0, 90.0, 140.0];

/// `statIndex_t::STAT_XP` in ET:Legacy / Native wire layout.
pub(in crate::vehicles) const STAT_XP: usize = 5;
/// `persEnum_t::PERS_SCORE` (total XP).
pub(in crate::vehicles) const PERS_SCORE: usize = 0;
/// `persEnum_t::PERS_RANK` (military rank `0..=10`).
pub(in crate::vehicles) const PERS_RANK: usize = 2;
/// `persEnum_t::PERS_KILLED` (deaths counter).
pub(in crate::vehicles) const PERS_KILLED: usize = 6;
/// `persEnum_t::PERS_REVIVE_COUNT` (teammates revived).
pub(in crate::vehicles) const PERS_REVIVE_COUNT: usize = 9;

/// `CS_AXIS_MAPS_XP` (`34`).
const CS_AXIS_MAPS_XP: u16 = 34;
/// `CS_ALLIED_MAPS_XP` (`35`).
const CS_ALLIED_MAPS_XP: u16 = 35;
/// `CS_ENDGAME_STATS` (`37`).
const CS_ENDGAME_STATS: u16 = 37;

/// ET:Legacy `extWeaponStats_t::WS_MAX` (28 weapons, matching client `WEAPON_STATS_INFO`).
pub(in crate::vehicles) const WS_MAX: usize = 28;
/// `WS_SYRINGE`.
pub(in crate::vehicles) const WS_SYRINGE: usize = 27;

/// Assist window (ms): enemy players who damaged the victim within this window before death earn
/// a kill assist.
const ASSIST_WINDOW_MS: i32 = 10_000;
/// Engineer vehicle repair HP needed per `+2` Engineering XP tick.
const VEHICLE_REPAIR_XP_HP_STEP: i32 = 50;
/// Safe command payload length below the 1022-byte `SV_SendServerCommand` limit.
const MAX_STATS_CMD_LEN: usize = 980;

/// Per-weapon `extWeaponStats_t` headshot-capable mask matching client `WEAPON_STATS_INFO`.
const WS_HAS_HEADSHOTS: [bool; WS_MAX] = [
    false, // 0: Knife
    false, // 1: Ka-Bar
    true,  // 2: Luger
    true,  // 3: Colt
    true,  // 4: MP 40
    true,  // 5: Thompson
    true,  // 6: Sten
    true,  // 7: FG 42
    false, // 8: Panzerfaust
    false, // 9: Bazooka
    false, // 10: Flamethrower
    false, // 11: Grenade
    false, // 12: Mortar
    false, // 13: Granatwerfer
    false, // 14: Dynamite
    false, // 15: Airstrike
    false, // 16: Artillery
    false, // 17: Satchel
    false, // 18: Rifle Grenade
    false, // 19: Landmine
    false, // 20: MG 42
    false, // 21: Browning
    true,  // 22: Garand
    true,  // 23: K43 Rifle
    true,  // 24: Scoped Garand
    true,  // 25: Scoped K43
    true,  // 26: MP 34
    false, // 27: Syringe
];

/// Skill display names for promotion announcements.
const SKILL_DISPLAY_NAMES: [&str; SK_NUM_SKILLS] = [
    "Battle Sense",
    "Engineering",
    "First Aid",
    "Signals",
    "Light Weapons",
    "Heavy Weapons",
    "Covert Ops",
];

/// Hit region indices (`imws` order: head, arms, body, legs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum HitRegion {
    Head = 0,
    Arms = 1,
    Body = 2,
    Legs = 3,
}

/// Per-weapon shots / hits / kills / deaths / headshots counter (`weapon_stat_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vehicles) struct WeaponStatCounter {
    pub shots: i32,
    pub hits: i32,
    pub kills: i32,
    pub deaths: i32,
    pub headshots: i32,
}

impl WeaponStatCounter {
    const fn has_activity(self) -> bool {
        self.shots != 0
            || self.hits != 0
            || self.kills != 0
            || self.deaths != 0
            || self.headshots != 0
    }
}

/// Per-player match XP, skill levels, rank, medals, and combat stats stored on [`NativePlayer`].
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct PlayerXpStats {
    /// Accumulated XP per skill tree (`sess.skillpoints`).
    pub skill_xp: [f32; SK_NUM_SKILLS],
    /// Derived skill levels `0..=4` (`sess.skill`).
    pub skill_levels: [i32; SK_NUM_SKILLS],
    /// Military rank `0..=10` (`sess.rank`).
    pub rank: i32,
    /// Per-skill medals (`sess.medals`: `1` when skill reached level 4).
    pub medals: [u8; SK_NUM_SKILLS],
    /// Enemy kills (`sess.kills`).
    pub kills: i32,
    /// Kill assists (`sess.kill_assists`).
    pub assists: i32,
    /// Total deaths (`sess.deaths`).
    pub deaths: i32,
    /// Enemy gibs (`sess.gibs`).
    pub gibs: i32,
    /// Self-kills / world deaths (`sess.self_kills`).
    pub self_kills: i32,
    /// Team kills (`sess.team_kills`).
    pub team_kills: i32,
    /// Team gibs (`sess.team_gibs`).
    pub team_gibs: i32,
    /// Teammates revived (`PERS_REVIVE_COUNT`).
    pub revives: i32,
    /// Damage dealt to enemies.
    pub damage_given: i32,
    /// Damage taken from enemies / world.
    pub damage_received: i32,
    /// Friendly damage dealt.
    pub team_damage_given: i32,
    /// Friendly damage received.
    pub team_damage_received: i32,
    /// Time spent on Axis (ms).
    pub time_axis_ms: i32,
    /// Time spent on Allies (ms).
    pub time_allies_ms: i32,
    /// Total active play time on either team (ms).
    pub time_played_ms: i32,
    /// Hit region counts `[head, arms, body, legs]`.
    pub hit_regions: [i32; 4],
    /// Per-weapon stats (`WS_MAX = 28`).
    pub weapons: [WeaponStatCounter; WS_MAX],
    /// Accumulated friendly vehicle HP repaired toward the next XP award.
    pub repair_xp_accum: i32,
    /// Recent enemy damagers `(attacker_client_num, level_time_ms)` for assist credit.
    pub recent_damagers: Vec<(i32, i32)>,
    /// `true` when `CS_PLAYERS` needs republishing (rank/skills/medals changed).
    pub info_dirty: bool,
}

impl Default for PlayerXpStats {
    fn default() -> Self {
        Self {
            skill_xp: [0.0; SK_NUM_SKILLS],
            skill_levels: [0; SK_NUM_SKILLS],
            rank: 0,
            medals: [0; SK_NUM_SKILLS],
            kills: 0,
            assists: 0,
            deaths: 0,
            gibs: 0,
            self_kills: 0,
            team_kills: 0,
            team_gibs: 0,
            revives: 0,
            damage_given: 0,
            damage_received: 0,
            team_damage_given: 0,
            team_damage_received: 0,
            time_axis_ms: 0,
            time_allies_ms: 0,
            time_played_ms: 0,
            hit_regions: [0; 4],
            weapons: [WeaponStatCounter::default(); WS_MAX],
            repair_xp_accum: 0,
            recent_damagers: Vec::new(),
            info_dirty: false,
        }
    }
}

impl PlayerXpStats {
    /// Total integer XP across all 7 skill trees (`G_AddSkillPoints` sum).
    #[must_use]
    pub fn total_xp(&self) -> i32 {
        self.skill_xp
            .iter()
            .map(|&xp| xp.max(0.0).floor() as i32)
            .sum::<i32>()
            .max(0)
    }

    /// Recompute `skill_levels`, `medals`, and `rank` (`G_CalcRank`). Returns any newly promoted
    /// `(skill_idx, new_level)` pairs.
    pub fn refresh_levels_and_rank(&mut self) -> Vec<(usize, i32)> {
        let mut promotions = Vec::new();
        for i in 0..SK_NUM_SKILLS {
            let xp = self.skill_xp[i].max(0.0);
            let lvl = skill_level_for_xp(xp);
            if lvl > self.skill_levels[i] {
                promotions.push((i, lvl));
            }
            if lvl != self.skill_levels[i] {
                self.skill_levels[i] = lvl;
                self.info_dirty = true;
            }
            let medal = u8::from(lvl >= 4);
            if medal != self.medals[i] {
                self.medals[i] = medal;
                self.info_dirty = true;
            }
        }
        let new_rank = calc_rank(&self.skill_levels);
        if new_rank != self.rank {
            self.rank = new_rank;
            self.info_dirty = true;
        }
        promotions
    }

    /// Overall headshot-capable accuracy percentage and headshot percentage (`imwa`).
    #[must_use]
    pub fn accuracy_and_headshot_pct(&self) -> (f32, f32) {
        let mut shots = 0i32;
        let mut hits = 0i32;
        let mut headshots = 0i32;
        for (idx, w) in self.weapons.iter().enumerate() {
            if WS_HAS_HEADSHOTS[idx] {
                shots = shots.saturating_add(w.shots);
                hits = hits.saturating_add(w.hits);
                headshots = headshots.saturating_add(w.headshots);
            }
        }
        let acc = if shots > 0 {
            hits as f32 * 100.0 / shots as f32
        } else {
            0.0
        };
        let hs = if hits > 0 {
            headshots as f32 * 100.0 / hits as f32
        } else {
            0.0
        };
        (acc, hs)
    }

    /// Formatted 7-char `s` string for `CS_PLAYERS` (e.g. `"1200300"`).
    #[must_use]
    pub fn skills_configstring(&self) -> String {
        let mut s = String::with_capacity(SK_NUM_SKILLS);
        for &lvl in &self.skill_levels {
            let digit = (lvl.clamp(0, 4) as u8 + b'0') as char;
            s.push(digit);
        }
        s
    }

    /// Formatted 7-char `m` string for `CS_PLAYERS` (e.g. `"0010000"`).
    #[must_use]
    pub fn medals_configstring(&self) -> String {
        let mut m = String::with_capacity(SK_NUM_SKILLS);
        for &med in &self.medals {
            m.push(if med != 0 { '1' } else { '0' });
        }
        m
    }
}

/// Level-scoped XP / stats queue on [`NativeVehicleGameHost`].
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct XpStatsState {
    /// Queued `(client_num, server_command)` messages (`xpgain`, promotion `cpm`), flushed on
    /// `run_frame`.
    pending_commands: Vec<(i32, String)>,
    /// `true` once intermission has started (stops accumulating play time).
    pub intermission: bool,
    /// Match start time for `playtime_pct` calculation.
    pub match_start_ms: i32,
}

impl XpStatsState {
    pub fn reset(&mut self, level_time: i32) {
        self.pending_commands.clear();
        self.intermission = false;
        self.match_start_ms = level_time;
    }
}

/// Skill level `0..=4` for accumulated `xp` (`BG_CheckSkillLevel`).
#[must_use]
pub(in crate::vehicles) fn skill_level_for_xp(xp: f32) -> i32 {
    if xp >= SKILL_XP_THRESHOLDS[3] {
        4
    } else if xp >= SKILL_XP_THRESHOLDS[2] {
        3
    } else if xp >= SKILL_XP_THRESHOLDS[1] {
        2
    } else if xp >= SKILL_XP_THRESHOLDS[0] {
        1
    } else {
        0
    }
}

/// ET:Legacy `G_CalcRank`: ranks 0..=3 match the highest single skill level; ranks 4..=10 count
/// how many skills have reached level 4 (`3 + count_at_4`, capped at 10).
#[must_use]
pub(in crate::vehicles) fn calc_rank(skill_levels: &[i32; SK_NUM_SKILLS]) -> i32 {
    let mut max_lvl = 0i32;
    let mut at_max = 0i32;
    for &lvl in skill_levels {
        if lvl > max_lvl {
            max_lvl = lvl;
        }
        if lvl >= 4 {
            at_max += 1;
        }
    }
    if max_lvl < 4 {
        max_lvl.clamp(0, 3)
    } else {
        (3 + at_max).clamp(4, 10)
    }
}

/// Map an internal `weapon_t` ID to an ET:Legacy `WS_*` stats table index (`0..WS_MAX`).
#[must_use]
pub(in crate::vehicles) const fn weapon_to_ws(weapon: i32) -> Option<usize> {
    Some(match weapon {
        WP_KNIFE => 0,
        WP_KNIFE_KABAR => 1,
        WP_LUGER | WP_SILENCER | WP_AKIMBO_LUGER | WP_AKIMBO_SILENCEDLUGER => 2,
        WP_COLT | WP_SILENCED_COLT | WP_AKIMBO_COLT | WP_AKIMBO_SILENCEDCOLT => 3,
        WP_MP40 => 4,
        WP_THOMPSON => 5,
        WP_STEN => 6,
        WP_FG42 | WP_FG42_SCOPE => 7,
        WP_PANZERFAUST => 8,
        WP_BAZOOKA => 9,
        WP_FLAMETHROWER => 10,
        WP_GRENADE_LAUNCHER | WP_GRENADE_PINEAPPLE => 11,
        WP_MORTAR | WP_MORTAR_SET => 12,
        WP_MORTAR2 | WP_MORTAR2_SET => 13,
        WP_DYNAMITE => 14,
        WP_SMOKE_MARKER => 15,
        WP_ARTY => 16,
        WP_SATCHEL | WP_SATCHEL_DET => 17,
        WP_GPG40 | WP_M7 => 18,
        WP_LANDMINE => 19,
        WP_MOBILE_MG42 | WP_MOBILE_MG42_SET => 20,
        WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET => 21,
        WP_GARAND | WP_CARBINE => 22,
        WP_K43 | WP_KAR98 => 23,
        WP_GARAND_SCOPE => 24,
        WP_K43_SCOPE => 25,
        WP_MP34 => 26,
        WP_MEDIC_SYRINGE => WS_SYRINGE,
        _ => return None,
    })
}

/// Map a `meansOfDeath_t` ID (falling back to `weapon`) to an ET:Legacy `WS_*` stats index.
#[must_use]
pub(in crate::vehicles) const fn mod_to_ws(mod_id: i32, weapon: i32) -> Option<usize> {
    Some(match mod_id {
        mod_::MOD_KNIFE | MOD_BACKSTAB => 0,
        mod_::MOD_KNIFE_KABAR => 1,
        mod_::MOD_LUGER
        | mod_::MOD_SILENCER
        | mod_::MOD_AKIMBO_LUGER
        | mod_::MOD_AKIMBO_SILENCEDLUGER => 2,
        mod_::MOD_COLT
        | mod_::MOD_SILENCED_COLT
        | mod_::MOD_AKIMBO_COLT
        | mod_::MOD_AKIMBO_SILENCEDCOLT => 3,
        mod_::MOD_MP40 => 4,
        mod_::MOD_THOMPSON => 5,
        mod_::MOD_STEN => 6,
        mod_::MOD_FG42 | mod_::MOD_FG42SCOPE => 7,
        mod_::MOD_PANZERFAUST => 8,
        mod_::MOD_BAZOOKA => 9,
        MOD_FLAMETHROWER => 10,
        mod_::MOD_GRENADE_LAUNCHER | mod_::MOD_GRENADE_PINEAPPLE => 11,
        mod_::MOD_MORTAR => 12,
        mod_::MOD_MORTAR2 => 13,
        mod_::MOD_DYNAMITE => 14,
        mod_::MOD_AIRSTRIKE | mod_::MOD_SMOKEGRENADE => 15,
        mod_::MOD_ARTY => 16,
        mod_::MOD_SATCHEL => 17,
        mod_::MOD_GPG40 | mod_::MOD_M7 => 18,
        mod_::MOD_LANDMINE => 19,
        mod_::MOD_MOBILE_MG42 | mod_::MOD_MACHINEGUN => 20,
        mod_::MOD_MOBILE_BROWNING => 21,
        mod_::MOD_GARAND | mod_::MOD_CARBINE => 22,
        mod_::MOD_K43 | mod_::MOD_KAR98 => 23,
        mod_::MOD_GARAND_SCOPE => 24,
        mod_::MOD_K43_SCOPE => 25,
        mod_::MOD_MP34 => 26,
        _ => return weapon_to_ws(weapon),
    })
}

/// Skill category credited for an enemy kill (`G_AddKillSkillPoints`).
#[must_use]
const fn kill_skill_for_mod(mod_id: i32) -> usize {
    match mod_id {
        mod_::MOD_PANZERFAUST
        | mod_::MOD_BAZOOKA
        | MOD_FLAMETHROWER
        | mod_::MOD_MOBILE_MG42
        | mod_::MOD_MOBILE_BROWNING
        | mod_::MOD_MORTAR
        | mod_::MOD_MORTAR2
        | mod_::MOD_MACHINEGUN
        | mod_::MOD_EXPLOSIVE
        | mod_::MOD_CRUSH => SK_HEAVY_WEAPONS,
        mod_::MOD_DYNAMITE | mod_::MOD_LANDMINE | mod_::MOD_GPG40 | mod_::MOD_M7 => {
            SK_EXPLOSIVES_AND_CONSTRUCTION
        }
        mod_::MOD_AIRSTRIKE | mod_::MOD_ARTY | mod_::MOD_SMOKEGRENADE => SK_SIGNALS,
        mod_::MOD_K43_SCOPE
        | mod_::MOD_GARAND_SCOPE
        | mod_::MOD_FG42SCOPE
        | mod_::MOD_SATCHEL
        | mod_::MOD_SILENCER
        | mod_::MOD_SILENCED_COLT
        | mod_::MOD_AKIMBO_SILENCEDCOLT
        | mod_::MOD_AKIMBO_SILENCEDLUGER
        | mod_::MOD_STEN
        | mod_::MOD_MP34
        | MOD_BACKSTAB => SK_MILITARY_INTELLIGENCE,
        _ => SK_LIGHT_WEAPONS,
    }
}

fn sanitize_xp_reason(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != ';')
        .take(64)
        .collect()
}

/// Sync `p.stats` XP/rank/kill fields into both `pm_ps` and `wire_ps`.
pub(in crate::vehicles) fn sync_player_xp_to_ps(p: &mut NativePlayer) {
    let total_xp = p.stats.total_xp();
    p.pm_ps.stats[STAT_XP] = total_xp;
    p.wire_ps.stats[STAT_XP] = clamp_i16(total_xp);
    p.pm_ps.persistant[PERS_SCORE] = total_xp;
    p.wire_ps.persistant[PERS_SCORE] = clamp_i16(total_xp);
    p.pm_ps.persistant[PERS_RANK] = p.stats.rank;
    p.wire_ps.persistant[PERS_RANK] = clamp_i16(p.stats.rank);
    p.pm_ps.persistant[PERS_KILLED] = p.stats.deaths;
    p.wire_ps.persistant[PERS_KILLED] = clamp_i16(p.stats.deaths);
    p.pm_ps.persistant[PERS_REVIVE_COUNT] = p.stats.revives;
    p.wire_ps.persistant[PERS_REVIVE_COUNT] = clamp_i16(p.stats.revives);
}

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

    /// Client command handler for debriefing and live stats commands:
    /// `impt`, `impkd`, `imwa`, `imws`, `sgstats`, `weaponstats`, `stshots`.
    pub(super) fn handle_stats_command(
        &mut self,
        client_num: i32,
        cmd: &str,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if cmd.eq_ignore_ascii_case("impt") {
            let reply = self.build_impt_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("impkd") {
            for line in self.build_impkd_commands() {
                engine.send_server_command(client_num, &line);
            }
            return true;
        }
        if cmd.eq_ignore_ascii_case("imwa") {
            let reply = self.build_imwa_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("imws") {
            let target = if engine.argc() >= 2 {
                engine.argv(1).trim().parse::<i32>().unwrap_or(client_num)
            } else {
                client_num
            };
            let reply = self.build_imws_command(target);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("sgstats") {
            let target = if engine.argc() >= 2 {
                engine.argv(1).trim().parse::<i32>().unwrap_or(client_num)
            } else {
                client_num
            };
            let reply = self.build_create_stats_command("gstats", target);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("weaponstats") {
            let reply = self.build_create_stats_command("ws", client_num);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("stshots") {
            let reply = self.build_wbstats_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        false
    }

    fn max_active_slot(&self) -> usize {
        self.players
            .keys()
            .copied()
            .filter(|&c| c >= 0)
            .max()
            .map_or(0, |m| (m as usize).saturating_add(1))
    }

    /// `impt (<time_axis_ms> <time_allies_ms> <time_played_ms>)*` capped to stay under the
    /// reliable command byte budget.
    fn build_impt_command(&self) -> String {
        let slots = self.max_active_slot().max(1);
        let mut out = String::from("impt");
        for cid in 0..slots {
            let (ax, al, pl) = self.players.get(&(cid as i32)).map_or((0, 0, 0), |p| {
                (
                    p.stats.time_axis_ms,
                    p.stats.time_allies_ms,
                    p.stats.time_played_ms,
                )
            });
            let piece = format!(" {ax} {al} {pl}");
            if out.len() + piece.len() > MAX_STATS_CMD_LEN {
                break;
            }
            out.push_str(&piece);
        }
        out
    }

    /// `impkd0` (`0..32`), optional `impkd2`/`impkd3` (`64..128` for large Native servers), and
    /// `impkd1` (`32..64`, sent last so the client marks `got_kd = true` after all chunks arrive).
    fn build_impkd_commands(&self) -> Vec<String> {
        let build_chunk = |prefix: &str, start: usize, len: usize| -> String {
            let mut out = String::from(prefix);
            for cid in start..start + len {
                let (k, a, d, g, sk, tk, tg) =
                    self.players
                        .get(&(cid as i32))
                        .map_or((0, 0, 0, 0, 0, 0, 0), |p| {
                            let s = &p.stats;
                            (
                                s.kills,
                                s.assists,
                                s.deaths,
                                s.gibs,
                                s.self_kills,
                                s.team_kills,
                                s.team_gibs,
                            )
                        });
                let _ = write!(out, " {k} {a} {d} {g} {sk} {tk} {tg}");
            }
            out
        };
        let mut cmds = Vec::with_capacity(4);
        cmds.push(build_chunk("impkd0", 0, 32));
        let max_slot = self.max_active_slot();
        if max_slot > 64 {
            cmds.push(build_chunk("impkd2", 64, 32));
        }
        if max_slot > 96 {
            cmds.push(build_chunk("impkd3", 96, 32));
        }
        cmds.push(build_chunk("impkd1", 32, 32));
        cmds
    }

    /// `imwa (<acc:.1> <hs_pct:.1>)*` capped to stay under the reliable command byte budget.
    fn build_imwa_command(&self) -> String {
        let slots = self.max_active_slot().max(1);
        let mut out = String::from("imwa");
        for cid in 0..slots {
            let (acc, hs) = self
                .players
                .get(&(cid as i32))
                .map_or((0.0, 0.0), |p| p.stats.accuracy_and_headshot_pct());
            let piece = format!(" {acc:.1} {hs:.1}");
            if out.len() + piece.len() > MAX_STATS_CMD_LEN {
                break;
            }
            out.push_str(&piece);
        }
        out
    }

    /// `imws <head> <arms> <body> <legs> (<shots> <hits> <kills>)*28`.
    fn build_imws_command(&self, target: i32) -> String {
        let mut out = String::from("imws");
        let Some(p) = self.players.get(&target) else {
            out.push_str(" 0 0 0 0");
            for _ in 0..WS_MAX {
                out.push_str(" 0 0 0");
            }
            return out;
        };
        let r = p.stats.hit_regions;
        let _ = write!(out, " {} {} {} {}", r[0], r[1], r[2], r[3]);
        for w in &p.stats.weapons {
            let _ = write!(out, " {} {} {}", w.shots, w.hits, w.kills);
        }
        out
    }

    /// ET:Legacy `G_createStats` layout (`gstats` / `ws`), matching client `PlayerStats::parse_for`.
    fn build_create_stats_command(&self, prefix: &str, target: i32) -> String {
        let Some(p) = self.players.get(&target) else {
            return format!("{prefix} {target} 1 0 0");
        };
        let s = &p.stats;
        let mut weap_mask = 0u32;
        for (i, w) in s.weapons.iter().enumerate() {
            if w.has_activity() {
                weap_mask |= 1u32 << i;
            }
        }
        let mut out = format!("{prefix} {target} 1 {}", weap_mask as i32);
        for (i, w) in s.weapons.iter().enumerate() {
            if weap_mask & (1u32 << i) != 0 {
                let _ = write!(
                    out,
                    " {} {} {} {} {}",
                    w.hits, w.shots, w.kills, w.deaths, w.headshots
                );
            }
        }
        if weap_mask != 0 {
            let match_dur = self
                .last_frame_time
                .saturating_sub(self.xp_stats.match_start_ms)
                .max(1);
            let playtime_pct =
                (s.time_played_ms as f32 * 100.0 / match_dur as f32).clamp(0.0, 100.0);
            let _ = write!(
                out,
                " {} {} {} {} {} {} {} {} {} {:.1}",
                s.damage_given,
                s.damage_received,
                s.team_damage_given,
                s.team_damage_received,
                s.gibs,
                s.assists,
                s.self_kills,
                s.team_kills,
                s.team_gibs,
                playtime_pct
            );
        }
        let mut skill_mask = 0u32;
        for (i, &xp) in s.skill_xp.iter().enumerate() {
            if xp >= 1.0 {
                skill_mask |= 1u32 << i;
            }
        }
        let _ = write!(out, " {}", skill_mask as i32);
        for (i, &xp) in s.skill_xp.iter().enumerate() {
            if skill_mask & (1u32 << i) != 0 {
                let _ = write!(out, " {}", xp.floor() as i32);
            }
        }
        out
    }

    /// `wbstats (<weapon+1> <client> <hits> <shots> <kills> <deaths> <headshots>)* 0`
    /// (`+topshots` best player per active weapon).
    fn build_wbstats_command(&self) -> String {
        let mut out = String::from("wbstats");
        for w in 0..WS_MAX {
            let mut best: Option<(i32, WeaponStatCounter, f32)> = None;
            for (&cid, p) in &self.players {
                if p.spectator {
                    continue;
                }
                let st = p.stats.weapons[w];
                if st.shots <= 0 && st.kills <= 0 {
                    continue;
                }
                let acc = if st.shots > 0 {
                    st.hits as f32 / st.shots as f32
                } else {
                    0.0
                };
                let better = match best {
                    None => true,
                    Some((_, bw, bacc)) => {
                        acc > bacc + 1e-4
                            || ((acc - bacc).abs() <= 1e-4 && st.hits > bw.hits)
                            || (st.hits == bw.hits && st.kills > bw.kills)
                    }
                };
                if better {
                    best = Some((cid, st, acc));
                }
            }
            if let Some((cid, st, _)) = best {
                let piece = format!(
                    " {} {} {} {} {} {} {}",
                    w + 1,
                    cid,
                    st.hits,
                    st.shots,
                    st.kills,
                    st.deaths,
                    st.headshots
                );
                if out.len() + piece.len() + 2 > MAX_STATS_CMD_LEN {
                    break;
                }
                out.push_str(&piece);
            }
        }
        out.push_str(" 0");
        out
    }

    /// Per-skill team XP strings for `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP`.
    fn build_team_maps_xp_strings(&self) -> (String, String) {
        let mut axis = [0i32; SK_NUM_SKILLS];
        let mut allies = [0i32; SK_NUM_SKILLS];
        for p in self.players.values() {
            if p.spectator {
                continue;
            }
            let dst = match p.team {
                EntityTeam::Axis => &mut axis,
                EntityTeam::Allies => &mut allies,
                EntityTeam::Neutral => continue,
            };
            for (slot, &xp) in dst.iter_mut().zip(&p.stats.skill_xp) {
                *slot = slot.saturating_add(xp.max(0.0).floor() as i32);
            }
        }
        let fmt = |vals: &[i32; SK_NUM_SKILLS]| {
            format!(
                "{} {} {} {} {} {} {}",
                vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6]
            )
        };
        (fmt(&axis), fmt(&allies))
    }

    /// 21 classic W:ET end-of-round awards (`CS_ENDGAME_STATS`, `<client> <value> <team>` triples).
    fn build_endgame_awards_configstring(&self) -> String {
        let active: Vec<(i32, &NativePlayer)> = self
            .players
            .iter()
            .filter(|(_, p)| !p.spectator && p.team != EntityTeam::Neutral)
            .map(|(&cid, p)| (cid, p))
            .collect();

        let best_by = |score: &dyn Fn(&NativePlayer) -> f32| -> (i32, f32, i32) {
            let mut best: Option<(i32, f32, i32)> = None;
            for &(cid, p) in &active {
                let v = score(p);
                if v <= 0.0 || !v.is_finite() {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bcid, bv, _)) => v > bv || (v == bv && cid < bcid),
                };
                if better {
                    best = Some((cid, v, i32::from(p.team.wire_id())));
                }
            }
            best.unwrap_or((-1, 0.0, 0))
        };

        let highest_rank = best_by(&|p| p.stats.rank as f32);
        let highest_xp = best_by(&|p| p.stats.total_xp() as f32);
        let most_decorated = best_by(&|p| {
            p.stats
                .medals
                .iter()
                .map(|&m| i32::from(m != 0))
                .sum::<i32>() as f32
        });
        let highest_fragger = best_by(&|p| p.stats.kills as f32);
        let most_assists = best_by(&|p| p.stats.assists as f32);
        let best_skill = |sk: usize| best_by(&|p| p.stats.skill_xp[sk].floor());
        let highest_acc = best_by(&|p| p.stats.accuracy_and_headshot_pct().0);
        let highest_hs = best_by(&|p| p.stats.accuracy_and_headshot_pct().1);
        let best_survivor = best_by(&|p| {
            if p.stats.kills > 0 {
                p.stats.kills as f32 / p.stats.deaths.max(1) as f32
            } else {
                0.0
            }
        });
        let most_damage = best_by(&|p| p.stats.damage_given as f32);
        let most_gibs = best_by(&|p| p.stats.gibs as f32);
        let most_selfkills = best_by(&|p| p.stats.self_kills as f32);
        let most_deaths = best_by(&|p| p.stats.deaths as f32);
        let most_tks = best_by(&|p| p.stats.team_kills as f32);
        // Welcome Newbie! Award: lowest positive/zero XP among active players (only if someone has XP).
        let newbie = if active.iter().any(|(_, p)| p.stats.total_xp() > 0) {
            active
                .iter()
                .min_by(|(ca, pa), (cb, pb)| {
                    pa.stats
                        .total_xp()
                        .cmp(&pb.stats.total_xp())
                        .then(ca.cmp(cb))
                })
                .map_or((-1, 0.0, 0), |&(cid, p)| {
                    (cid, p.stats.total_xp() as f32, i32::from(p.team.wire_id()))
                })
        } else {
            (-1, 0.0, 0)
        };

        let awards = [
            highest_rank,
            highest_xp,
            most_decorated,
            highest_fragger,
            most_assists,
            best_skill(SK_BATTLE_SENSE),
            best_skill(SK_EXPLOSIVES_AND_CONSTRUCTION),
            best_skill(SK_FIRST_AID),
            best_skill(SK_SIGNALS),
            best_skill(SK_LIGHT_WEAPONS),
            best_skill(SK_HEAVY_WEAPONS),
            best_skill(SK_MILITARY_INTELLIGENCE),
            highest_acc,
            highest_hs,
            best_survivor,
            most_damage,
            most_gibs,
            most_selfkills,
            most_deaths,
            most_tks,
            newbie,
        ];

        let mut out = String::new();
        for (idx, (cid, val, team)) in awards.into_iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            if val.fract() == 0.0 {
                let _ = write!(out, "{cid} {} {team}", val as i64);
            } else {
                let _ = write!(out, "{cid} {val:.2} {team}");
            }
        }
        out
    }
}
