//! `CG_PlayerAmmoValue`: HUD ammo / clip readouts per weapon and skill (`BG_MaxAmmoForWeapon`).

use etgold_cgame::{
    CGameState, PlayerClass as CgClass, SkillCategory, SkillLevelTable, Team as CgTeam,
    TeamLandmineSupply, WeaponId,
};
use etgold_net::PlayerState;
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, WEAPON_TYPE_GRENADE, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SMG,
};
use etgold_physics::{GameProfile, is_valid_weapon_for, weapon_entry_for};

use super::hud::is_mounted_gun;
use super::{PERS_TEAM, STAT_PLAYER_CLASS};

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
    if !is_valid_weapon_for(game, weapon) || is_mounted_gun(ps.e_flags) {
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
