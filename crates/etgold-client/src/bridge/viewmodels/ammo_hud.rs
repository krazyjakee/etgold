//! HUD vitals, ammo counter (`CG_PlayerAmmoValue`), match timers, and feedback state mapping.

use etgold_cgame::entity_const::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE_MOVING, PERS_TEAM, STAT_HEALTH,
    STAT_MAX_HEALTH, STAT_PLAYER_CLASS, STAT_SPRINTTIME, STAT_XP,
};
use etgold_cgame::{
    CGameState, GameStateKind, PlayerClass as CgClass, SkillCategory, SkillLevelTable,
    Team as CgTeam, TeamLandmineSupply, WeaponId, calculate_charge_fraction,
    class_recharge_time_ms, rank_for_xp, rank_title,
};
use etgold_net::{ENTITYNUM_NONE, PlayerState};
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, WEAPON_TYPE_GRENADE, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SMG, WeaponState,
};
use etgold_physics::{GameProfile, is_valid_weapon, weapon_entry, weapon_entry_for};

use super::{PMF_FOLLOW, ui_class, ui_team};
use crate::render::viewmodel::mounted_tank_uses_browning;
use crate::ui::{ActiveVote, HudViewModel, Team};

/// Full sprint bar (`SPRINTTIME`).
pub const SPRINT_TIME_MAX: f32 = 20_000.0;
const WEAPON_RAISING: i32 = WeaponState::Raising as i32;

/// `weaponTable[w].ammoIndex` (`bg_misc.c`); derived directly from the physics weapon table.
#[must_use]
pub fn ammo_index(weapon: i32) -> usize {
    weapon_entry(weapon).ammo_index.max(0) as usize
}

/// `weaponTable[w].clipIndex` (`bg_misc.c`); derived directly from the physics weapon table so
/// akimbo weapons keep their own magazine slots (`35` / `36`).
#[must_use]
pub fn clip_index(weapon: i32) -> usize {
    weapon_entry(weapon).clip_index.max(0) as usize
}

/// Shared HUD ammo readout (`CG_PlayerAmmoValue` in `cg_draw_hud.c`).
///
/// Negative fields (`-1`) mean "not applicable / hidden":
/// - hidden (knife, tools, mounted guns): `(-1, -1, -1)`
/// - single-count (grenades, panzerfaust, team landmines): `(count, -1, -1)`
/// - clip + reserve (SMGs, rifles, pistols, rifle grenades): `(clip, reserve, -1)`
/// - two-magazine akimbo: `(akimbo_clip, reserve, sidearm_clip)` -> `sidearm:akimbo/reserve`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerAmmoValue {
    /// Rounds in the active magazine, or total count for single-count weapons (`-1` = hidden).
    pub ammo: i32,
    /// Reserve ammunition pool (`-1` = single-count or hidden).
    pub clips: i32,
    /// Sidearm magazine for akimbo pairs (`-1` = not akimbo).
    pub akimbo: i32,
    /// Maximum capacity for the clip bar / low-ammo thresholds (`-1` = none).
    pub max_ammo: i32,
}

impl PlayerAmmoValue {
    /// Hidden ammo readout (non-ammo weapons, mounted guns, invalid weapons).
    pub const HIDDEN: Self = Self {
        ammo: -1,
        clips: -1,
        akimbo: -1,
        max_ammo: -1,
    };

    /// Formats the HUD ammo counter (`CG_DrawWeaponAmmo`: `%i:%i/%i`, `%i/%i`, `%i`, or empty).
    #[must_use]
    pub fn format_text(self) -> String {
        if self.akimbo >= 0 {
            format!("{}:{}/{}", self.akimbo, self.ammo.max(0), self.clips.max(0))
        } else if self.clips >= 0 {
            format!("{}/{}", self.ammo.max(0), self.clips)
        } else if self.ammo >= 0 {
            self.ammo.to_string()
        } else {
            String::new()
        }
    }

    /// `CG_DrawClipBar` fill fraction (`None` when hidden or no maximum is defined).
    #[must_use]
    pub fn clip_fraction(self, weapon: i32) -> Option<f32> {
        if self.max_ammo <= 0 {
            return None;
        }
        let riflenade = weapon == WeaponId::M7.as_i32() || weapon == WeaponId::Gpg40.as_i32();
        let value = if riflenade {
            self.clips
        } else if self.akimbo >= 0 {
            self.ammo + self.akimbo
        } else if self.ammo >= 0 {
            self.ammo
        } else {
            return None;
        };
        (value >= 0).then(|| (value as f32 / self.max_ammo as f32).clamp(0.0, 1.0))
    }
}

fn skill_available_level(
    skills: &[u8; 7],
    table: Option<&SkillLevelTable>,
    skill: SkillCategory,
    level: u8,
) -> bool {
    let idx = skill as usize;
    let enabled = level == 0
        || table.is_none_or(|t| t[idx].get(usize::from(level - 1)).is_none_or(|&xp| xp >= 0));
    enabled && skills[idx] >= level
}

/// `BG_MaxAmmoForWeapon` (`bg_misc.c`): weapon-table maximum adjusted by player skills & class
/// (notably Engineer Lv1 `SK_ENGINEER_EXTRA_GRENADE` raising rifle grenades from 5 to 9).
#[must_use]
pub fn bg_max_ammo_for_weapon(
    game: GameProfile,
    weapon: i32,
    skills: &[u8; 7],
    skill_table: Option<&SkillLevelTable>,
    class: CgClass,
) -> i32 {
    let wd = weapon_entry_for(game, weapon);
    let mut max_ammo = wd.max_ammo;
    let has = |sk, lvl| skill_available_level(skills, skill_table, sk, lvl);
    if wd.kind & WEAPON_TYPE_PISTOL != 0 {
        if has(SkillCategory::LightWeapons, 1) {
            max_ammo += wd.max_clip;
        }
    } else if wd.kind & WEAPON_TYPE_SMG != 0 {
        if has(SkillCategory::LightWeapons, 1)
            || (class == CgClass::Medic && has(SkillCategory::FirstAid, 1))
        {
            max_ammo += wd.max_clip;
        }
    } else if wd.kind & WEAPON_TYPE_RIFLENADE != 0 {
        if has(SkillCategory::ExplosivesAndConstruction, 1) {
            max_ammo += 4;
        }
    } else if wd.kind & WEAPON_TYPE_GRENADE != 0 {
        max_ammo = match class {
            CgClass::Soldier | CgClass::Engineer => 4,
            CgClass::Medic | CgClass::FieldOps => 1,
            CgClass::CovertOps => 2,
        };
        if class == CgClass::Engineer {
            max_ammo += 4;
        } else if (class == CgClass::Medic && has(SkillCategory::FirstAid, 1))
            || (class == CgClass::FieldOps && has(SkillCategory::Signals, 1))
        {
            max_ammo += 1;
        }
    } else if weapon == WeaponId::MedicSyringe.as_i32() {
        if has(SkillCategory::FirstAid, 2) {
            max_ammo += 2;
        }
    } else if wd.kind & WEAPON_TYPE_RIFLE != 0
        && (has(SkillCategory::LightWeapons, 1)
            || (has(SkillCategory::MilitaryIntelligence, 1)
                && wd.kind & (WEAPON_TYPE_SCOPED | WEAPON_TYPE_SCOPABLE) != 0))
    {
        max_ammo += wd.max_clip;
    }
    max_ammo
}

/// Computes `CG_PlayerAmmoValue` directly from `etgold_physics::weapon` metadata, player skills,
/// and the snapshot's `ET_GAMEMANAGER` landmine supply.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn player_ammo_value_for(
    ps: &PlayerState,
    game: GameProfile,
    team: CgTeam,
    class: CgClass,
    skills: &[u8; 7],
    skill_table: Option<&SkillLevelTable>,
    landmines: Option<TeamLandmineSupply>,
    max_landmines: i32,
) -> PlayerAmmoValue {
    let weapon = ps.weapon;
    if !is_valid_weapon(weapon) || is_mounted_gun(ps.e_flags) {
        return PlayerAmmoValue::HIDDEN;
    }
    let wd = weapon_entry_for(game, weapon);
    if !wd.use_ammo {
        return PlayerAmmoValue::HIDDEN;
    }
    let read_clip = |idx: i32| {
        usize::try_from(idx)
            .ok()
            .and_then(|i| ps.ammoclip.get(i))
            .map_or(0, |&v| i32::from(v))
    };
    let read_ammo = |idx: i32| {
        usize::try_from(idx)
            .ok()
            .and_then(|i| ps.ammo.get(i))
            .map_or(0, |&v| i32::from(v))
    };
    let riflenade = weapon == WeaponId::M7.as_i32() || weapon == WeaponId::Gpg40.as_i32();
    if wd.use_clip || riflenade {
        let clips = read_ammo(wd.ammo_index);
        let ammo = read_clip(wd.clip_index);
        let akimbo = if wd.attributes & ATTRIBUT_AKIMBO != 0 {
            let side = weapon_entry_for(game, wd.akimbo_side_arm);
            read_clip(side.clip_index)
        } else {
            -1
        };
        let max_ammo = if riflenade {
            bg_max_ammo_for_weapon(game, weapon, skills, skill_table, class)
        } else {
            wd.max_clip * if akimbo >= 0 { 2 } else { 1 }
        };
        PlayerAmmoValue {
            ammo,
            clips,
            akimbo,
            max_ammo,
        }
    } else if weapon == WeaponId::Landmine.as_i32() {
        let Some(supply) = landmines else {
            return PlayerAmmoValue {
                ammo: 0,
                clips: -1,
                akimbo: -1,
                max_ammo: 0,
            };
        };
        PlayerAmmoValue {
            ammo: supply.for_team(team),
            clips: -1,
            akimbo: -1,
            max_ammo: max_landmines,
        }
    } else {
        let ammo = read_clip(wd.clip_index) + read_ammo(wd.ammo_index);
        let max_ammo = bg_max_ammo_for_weapon(game, weapon, skills, skill_table, class);
        PlayerAmmoValue {
            ammo,
            clips: -1,
            akimbo: -1,
            max_ammo,
        }
    }
}

/// Computes `CG_PlayerAmmoValue` for `ps` using `state`'s profile, followed player skills,
/// team restrictions, and the current snapshot's `ET_GAMEMANAGER` `landmines`.
#[must_use]
pub fn player_ammo_value(
    ps: &PlayerState,
    state: &CGameState,
    landmines: Option<TeamLandmineSupply>,
) -> PlayerAmmoValue {
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let ps_class = CgClass::from_i32(
        ps.stats
            .get(STAT_PLAYER_CLASS)
            .copied()
            .map_or(0, i32::from),
    )
    .unwrap_or_default();
    let local = state.players.get(&ps.client_num);
    let class = local.map_or(ps_class, |p| p.class);
    let skills = local.map_or([0; 7], |p| p.skill_levels);
    player_ammo_value_for(
        ps,
        state.game_profile,
        team,
        class,
        &skills,
        state.skill_levels.as_ref(),
        landmines,
        state.team_restrictions.max_landmines_limit(),
    )
}

fn ceil_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs().div_ceil(1000)
}

fn floor_secs(ms: i32) -> u32 {
    ms.max(0).unsigned_abs() / 1000
}

/// Whether `e_flags` indicates the player is firing a mounted weapon (MG42, tank MG, or AA gun).
#[must_use]
pub const fn is_mounted_gun(e_flags: i32) -> bool {
    e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) != 0
}

/// HUD weapon display name for `ps`, overriding the handheld weapon when on a mounted gun
/// (`CG_DrawWeaponIcon` / `EF_MG42_ACTIVE` / `EF_MOUNTEDTANK` / `EF_AAGUN_ACTIVE`).
#[must_use]
pub fn hud_weapon_display_name(
    ps: &PlayerState,
    team: CgTeam,
    tank_density: Option<i32>,
) -> &'static str {
    if ps.e_flags & EF_MOUNTEDTANK != 0 {
        if mounted_tank_uses_browning(tank_density, team as i32) {
            "Browning"
        } else {
            "MG42"
        }
    } else if ps.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) != 0 {
        "MG42"
    } else {
        WeaponId::from_i32(ps.weapon)
            .filter(|w| *w != WeaponId::None)
            .map_or("", |w| w.def().name)
    }
}

/// Writes `ps` vitals into `hud` with optional mounted-tank density and `ET_GAMEMANAGER`
/// team landmine supply.
pub fn apply_player_state_with_context(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
    tank_density: Option<i32>,
    landmines: Option<TeamLandmineSupply>,
) {
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();

    hud.health = stat(STAT_HEALTH);
    hud.max_health = stat(STAT_MAX_HEALTH).max(1);
    hud.stamina = (stat(STAT_SPRINTTIME) as f32 / SPRINT_TIME_MAX).clamp(0.0, 1.0);
    hud.team = ui_team(team);
    hud.player_class = ui_class(class);

    let weapon_name = hud_weapon_display_name(ps, team, tank_density);
    set_str(&mut hud.weapon_name, weapon_name);
    let ammo = player_ammo_value(ps, state, landmines);
    hud.ammo_clip = ammo.ammo;
    hud.ammo_reserve = ammo.clips;
    hud.ammo_akimbo = ammo.akimbo;
    hud.weapon_heat = (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0);

    // Use the playerstate client (the followed player while spectating) with its team's
    // `CS_CHARGETIMES` (falling back to `CS_SERVERINFO` times until it arrives).
    let local = state.players.get(&ps.client_num);
    let skill = local.map_or(0, |p| p.active_class_skill_level());
    let charge = match team {
        CgTeam::Axis | CgTeam::Allies => state
            .team_charge_times
            .map_or(state.match_info.charge_config, |t| {
                t[usize::from(team == CgTeam::Allies)]
            }),
        _ => state.match_info.charge_config,
    };
    let recharge_ms = class_recharge_time_ms(class, skill, &charge);
    hud.charge_fraction =
        calculate_charge_fraction(ps.class_weapon_time, server_time_ms, recharge_ms);

    hud.xp = stat(STAT_XP).max(0);
    hud.rank = local.map_or_else(|| rank_for_xp(hud.xp), |p| p.rank);
    set_str(&mut hud.rank_name, rank_title(team, hud.rank));
    hud.yaw_deg = ps.viewangles.y.rem_euclid(360.0);
}

/// Writes match timers, objective line, and the active vote into the HUD.
pub fn apply_match_state(hud: &mut HudViewModel, state: &CGameState, server_time_ms: i32) {
    let info = &state.match_info;
    hud.reinforce_secs = match hud.team {
        Team::Axis => ceil_secs(info.axis_respawn_remaining_ms(server_time_ms)),
        Team::Allies => ceil_secs(info.allies_respawn_remaining_ms(server_time_ms)),
        Team::Spectator => 0,
    };
    hud.round_time_secs = floor_secs(server_time_ms - info.level_start_time_ms);
    hud.round_limit_secs = (info.time_limit_min.max(0.0) * 60.0).round() as u32;
    let objective = if info.map_message.trim().is_empty() {
        &info.map_name
    } else {
        &info.map_message
    };
    set_str(&mut hud.objective_summary, objective);

    let vote = state
        .active_vote
        .as_ref()
        .filter(|v| v.is_active(server_time_ms));
    match (vote, &mut hud.active_vote) {
        (None, slot) => *slot = None,
        // Same vote: refresh in place, keeping the local ballot (no per-frame clone).
        (Some(v), Some(current)) if current.description == v.vote_string => {
            current.yes_votes = v.yes_votes.max(0).unsigned_abs();
            current.no_votes = v.no_votes.max(0).unsigned_abs();
            current.time_left_secs = v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0;
        }
        (Some(v), slot) => {
            *slot = Some(ActiveVote {
                description: v.vote_string.clone(),
                yes_votes: v.yes_votes.max(0).unsigned_abs(),
                no_votes: v.no_votes.max(0).unsigned_abs(),
                time_left_secs: v.remaining_ms(server_time_ms).max(0) as f32 / 1000.0,
                local_voted: None,
            });
        }
    }
}

/// Writes speed, spread, warmup, timers and lives (`cg.snap->ps`, `CS_WARMUP`, `sc0`).
pub fn apply_feedback_state(
    hud: &mut HudViewModel,
    ps: &PlayerState,
    predicted: &PlayerState,
    state: &CGameState,
    server_time_ms: i32,
) {
    let fb = &mut hud.feedback;
    let info = &state.match_info;
    fb.free_spectating = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from) == 3
        && ps.pm_flags & PMF_FOLLOW == 0;
    fb.aim_spread = (ps.aim_spread_scale as f32 / 255.0).clamp(0.0, 1.0);
    fb.airborne = predicted.ground_entity_num == ENTITYNUM_NONE;
    let e_flags = ps.e_flags | predicted.e_flags;
    let mortar_aiming = matches!(
        WeaponId::from_i32(predicted.weapon),
        Some(WeaponId::MortarSet | WeaponId::Mortar2Set)
    ) && predicted.weaponstate != WEAPON_RAISING;
    fb.crosshair_suppressed =
        (e_flags & EF_PRONE_MOVING != 0) || (!is_mounted_gun(e_flags) && mortar_aiming);
    fb.speed_ups = predicted.velocity.length();
    fb.playing = info.game_state == GameStateKind::Playing;
    fb.warmup = matches!(
        info.game_state,
        GameStateKind::Warmup | GameStateKind::WarmupCountdown | GameStateKind::WaitingForPlayers
    );
    fb.warmup_countdown_secs = (info.game_state == GameStateKind::WarmupCountdown
        && info.warmup_end_time_ms > server_time_ms)
        .then(|| ceil_secs(info.warmup_end_time_ms - server_time_ms));
    fb.level_elapsed_ms = server_time_ms - info.level_start_time_ms;
    fb.time_limit_ms = (info.time_limit_min.max(0.0) * 60_000.0).round() as i32;
    let (enemy_ms, own_period, enemy_period) = match hud.team {
        Team::Axis => (
            info.allies_respawn_remaining_ms(server_time_ms),
            info.axis_reinforce_interval_ms,
            info.allies_reinforce_interval_ms,
        ),
        _ => (
            info.axis_respawn_remaining_ms(server_time_ms),
            info.allies_reinforce_interval_ms,
            info.axis_reinforce_interval_ms,
        ),
    };
    fb.enemy_reinforce_secs = ceil_secs(enemy_ms);
    fb.own_limbo_secs = floor_secs(own_period);
    fb.enemy_limbo_secs = floor_secs(enemy_period);
    fb.lives_left = state
        .scores
        .iter()
        .find(|s| s.client_num == state.local_client_num)
        .map(|s| s.respawns_left)
        .filter(|l| *l >= 0);
}

/// Assigns `value` only when it differs (no per-frame `String` allocation).
pub(super) fn set_str(dst: &mut String, value: &str) {
    if dst.as_str() != value {
        value.clone_into(dst);
    }
}
