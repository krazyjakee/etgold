//! Skill trees, weapon stats tables, rank calculation, and per-player XP/stats model.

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
pub(in crate::vehicles) use etgold_physics::bg_rules::skill_level_for_xp_f32 as skill_level_for_xp;

use crate::vehicles::combat::{MOD_BACKSTAB, MOD_FLAMETHROWER};
use crate::vehicles::ordnance::{WP_ARTY, means_of_death as mod_};
use crate::vehicles::player::{NativePlayer, clamp_i16};

pub(in crate::vehicles) const SK_BATTLE_SENSE: usize = 0;
pub(in crate::vehicles) const SK_EXPLOSIVES_AND_CONSTRUCTION: usize = 1;
pub(in crate::vehicles) const SK_FIRST_AID: usize = 2;
pub(in crate::vehicles) const SK_SIGNALS: usize = 3;
pub(in crate::vehicles) const SK_LIGHT_WEAPONS: usize = 4;
pub(in crate::vehicles) const SK_HEAVY_WEAPONS: usize = 5;
pub(in crate::vehicles) const SK_MILITARY_INTELLIGENCE: usize = 6;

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

/// ET:Legacy `extWeaponStats_t::WS_MAX` (28 weapons, matching client `WEAPON_STATS_INFO`).
pub(in crate::vehicles) const WS_MAX: usize = 28;
pub(in crate::vehicles) const WS_SYRINGE: usize = 27;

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
pub(super) const SKILL_DISPLAY_NAMES: [&str; SK_NUM_SKILLS] = [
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
    pub(super) const fn has_activity(self) -> bool {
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

/// Level-scoped XP / stats queue on [`super::super::NativeVehicleGameHost`].
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct XpStatsState {
    /// Queued `(client_num, server_command)` messages (`xpgain`, promotion `cpm`), flushed on
    /// `run_frame`.
    pub(super) pending_commands: Vec<(i32, String)>,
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
pub(super) const fn kill_skill_for_mod(mod_id: i32) -> usize {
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

pub(super) fn sanitize_xp_reason(raw: &str) -> String {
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
