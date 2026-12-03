//! Player class loadouts: ET:Legacy `bg_classes.c` (`bg_playerClasses`),
//! `BG_GetBestSecondaryWeapon` and the `g_client.c` spawn helpers (`SetWolfSpawnWeapons`,
//! `AddWeaponToPlayer`, `AddExtraSpawnAmmo`) applied to a [`PmovePlayerState`].
//!
//! Everything uses the internal (ET:Legacy) `weapon_t` numbering and the clip / ammo indices of
//! [`crate::WEAPON_TABLE`], so a loadout built here is exactly what [`crate::pm_weapon`] (and the
//! ETGold cgame's prediction of an ET:Legacy-numbered server) expects. Untrusted class, team,
//! weapon and skill values are clamped or ignored; nothing here can panic.

use crate::pmove::{INV_BINOCS, PmovePlayerState, STAT_KEYS, STAT_PLAYER_CLASS};
use crate::weapon::{
    ATTRIBUT_AKIMBO, WEAPON_TYPE_GRENADE, WEAPON_TYPE_PISTOL, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SMG, WEAPON_TYPE_SYRINGUE, WeaponState, is_valid_weapon,
    owns_weapon, weapon_entry,
};
pub use crate::weapon::{
    WP_AMMO, WP_BINOCULARS, WP_DYNAMITE, WP_MEDKIT, WP_SATCHEL, WP_SATCHEL_DET,
};

/// `PC_SOLDIER`.
pub const PC_SOLDIER: i32 = 0;
/// `PC_MEDIC`.
pub const PC_MEDIC: i32 = 1;
/// `PC_ENGINEER`.
pub const PC_ENGINEER: i32 = 2;
/// `PC_FIELDOPS`.
pub const PC_FIELDOPS: i32 = 3;
/// `PC_COVERTOPS`.
pub const PC_COVERTOPS: i32 = 4;
/// `NUM_PLAYER_CLASSES`.
pub const NUM_PLAYER_CLASSES: usize = 5;

/// `TEAM_AXIS`.
pub const TEAM_AXIS: i32 = 1;
/// `TEAM_ALLIES`.
pub const TEAM_ALLIES: i32 = 2;

/// `SK_BATTLE_SENSE`.
pub const SK_BATTLE_SENSE: usize = 0;
/// `SK_EXPLOSIVES_AND_CONSTRUCTION`.
pub const SK_EXPLOSIVES_AND_CONSTRUCTION: usize = 1;
/// `SK_FIRST_AID`.
pub const SK_FIRST_AID: usize = 2;
/// `SK_SIGNALS`.
pub const SK_SIGNALS: usize = 3;
/// `SK_LIGHT_WEAPONS`.
pub const SK_LIGHT_WEAPONS: usize = 4;
/// `SK_HEAVY_WEAPONS`.
pub const SK_HEAVY_WEAPONS: usize = 5;
/// `SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS`.
pub const SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS: usize = 6;
/// `SK_NUM_SKILLS`.
pub const SK_NUM_SKILLS: usize = 7;

/// `SK_BATTLE_SENSE_BINOCULAR`.
const SK_BATTLE_SENSE_BINOCULAR: i32 = 1;
/// `SK_SOLDIER_SMG`.
const SK_SOLDIER_SMG: i32 = 4;
/// `SK_MEDIC_EXTRA_AMMO`.
const SK_MEDIC_EXTRA_AMMO: i32 = 1;
/// `SK_MEDIC_RESOURCES`.
const SK_MEDIC_RESOURCES: i32 = 2;
/// `SK_MEDIC_ADRENALINE`.
const SK_MEDIC_ADRENALINE: i32 = 4;
/// `SK_ENGINEER_EXTRA_GRENADE`.
const SK_ENGINEER_EXTRA_GRENADE: i32 = 1;
/// `SK_LIGHT_WEAPONS_EXTRA_AMMO`.
const SK_LIGHT_WEAPONS_EXTRA_AMMO: i32 = 1;
/// `SK_LIGHT_WEAPONS_AKIMBO`.
const SK_LIGHT_WEAPONS_AKIMBO: i32 = 4;

/// `WP_NONE`.
pub const WP_NONE: i32 = 0;
/// `WP_KNIFE`.
pub const WP_KNIFE: i32 = 1;
/// `WP_LUGER`.
pub const WP_LUGER: i32 = 2;
/// `WP_MP40`.
pub const WP_MP40: i32 = 3;
/// `WP_GRENADE_LAUNCHER` (Axis grenade).
pub const WP_GRENADE_LAUNCHER: i32 = 4;
/// `WP_PANZERFAUST`.
pub const WP_PANZERFAUST: i32 = 5;
/// `WP_FLAMETHROWER`.
pub const WP_FLAMETHROWER: i32 = 6;
/// `WP_COLT`.
pub const WP_COLT: i32 = 7;
/// `WP_THOMPSON`.
pub const WP_THOMPSON: i32 = 8;
/// `WP_GRENADE_PINEAPPLE` (Allied grenade).
pub const WP_GRENADE_PINEAPPLE: i32 = 9;
/// `WP_STEN`.
pub const WP_STEN: i32 = 10;
/// `WP_MEDIC_SYRINGE`.
pub const WP_MEDIC_SYRINGE: i32 = 11;
/// `WP_SILENCER` (silenced Luger).
pub const WP_SILENCER: i32 = 14;
/// `WP_PLIERS` (the same number in W:ET 2.60b and ET:Legacy).
pub const WP_PLIERS: i32 = 21;
/// `WP_SMOKE_MARKER` (Field Ops airstrike canister).
pub const WP_SMOKE_MARKER: i32 = 22;
/// `WP_KAR98`.
pub const WP_KAR98: i32 = 23;
/// `WP_CARBINE`.
pub const WP_CARBINE: i32 = 24;
/// `WP_GARAND`.
pub const WP_GARAND: i32 = 25;
/// `WP_LANDMINE`.
pub const WP_LANDMINE: i32 = 26;
/// `WP_SMOKE_BOMB`.
pub const WP_SMOKE_BOMB: i32 = 29;
/// `WP_MOBILE_MG42`.
pub const WP_MOBILE_MG42: i32 = 30;
/// `WP_K43`.
pub const WP_K43: i32 = 31;
/// `WP_FG42`.
pub const WP_FG42: i32 = 32;
/// `WP_MORTAR`.
pub const WP_MORTAR: i32 = 34;
/// `WP_AKIMBO_COLT`.
pub const WP_AKIMBO_COLT: i32 = 35;
/// `WP_AKIMBO_LUGER`.
pub const WP_AKIMBO_LUGER: i32 = 36;
/// `WP_GPG40` (Axis rifle grenade).
pub const WP_GPG40: i32 = 37;
/// `WP_M7` (Allied rifle grenade).
pub const WP_M7: i32 = 38;
/// `WP_SILENCED_COLT`.
pub const WP_SILENCED_COLT: i32 = 39;
/// `WP_GARAND_SCOPE`.
pub const WP_GARAND_SCOPE: i32 = 40;
/// `WP_K43_SCOPE`.
pub const WP_K43_SCOPE: i32 = 41;
/// `WP_FG42_SCOPE`.
pub const WP_FG42_SCOPE: i32 = 42;
/// `WP_MORTAR_SET`.
pub const WP_MORTAR_SET: i32 = 43;
/// `WP_MEDIC_ADRENALINE`.
pub const WP_MEDIC_ADRENALINE: i32 = 44;
/// `WP_AKIMBO_SILENCEDCOLT`.
pub const WP_AKIMBO_SILENCEDCOLT: i32 = 45;
/// `WP_AKIMBO_SILENCEDLUGER`.
pub const WP_AKIMBO_SILENCEDLUGER: i32 = 46;
/// `WP_MOBILE_MG42_SET`.
pub const WP_MOBILE_MG42_SET: i32 = 47;
/// `WP_KNIFE_KABAR`.
pub const WP_KNIFE_KABAR: i32 = 48;
/// `WP_MOBILE_BROWNING`.
pub const WP_MOBILE_BROWNING: i32 = 49;
/// `WP_MOBILE_BROWNING_SET`.
pub const WP_MOBILE_BROWNING_SET: i32 = 50;
/// `WP_MORTAR2` (Axis Granatwerfer).
pub const WP_MORTAR2: i32 = 51;
/// `WP_MORTAR2_SET`.
pub const WP_MORTAR2_SET: i32 = 52;
/// `WP_BAZOOKA`.
pub const WP_BAZOOKA: i32 = 53;
/// `WP_MP34`.
pub const WP_MP34: i32 = 54;

/// One `bg_weaponclass_t` entry: a class weapon with its skill gate and spawn ammo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassWeapon {
    /// `weapon`.
    pub weapon: i32,
    /// `skill` (`skillType_t`).
    pub skill: usize,
    /// `minSkillLevel`.
    pub min_skill_level: i32,
    /// `startingAmmo` (reserve).
    pub starting_ammo: i32,
    /// `startingClip`.
    pub starting_clip: i32,
}

const fn cw(
    weapon: i32,
    skill: usize,
    min_skill_level: i32,
    starting_ammo: i32,
    starting_clip: i32,
) -> ClassWeapon {
    ClassWeapon {
        weapon,
        skill,
        min_skill_level,
        starting_ammo,
        starting_clip,
    }
}

/// One `bg_playerclass_t` loadout (the weapon columns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerClassDef {
    /// `classNum`.
    pub class: i32,
    /// `classKnifeWeapon`.
    pub knife: ClassWeapon,
    /// `classPrimaryWeapons` (the first entry is the default).
    pub primary: &'static [ClassWeapon],
    /// `classSecondaryWeapons` (the first entry is the default).
    pub secondary: &'static [ClassWeapon],
    /// `classGrenadeWeapon`.
    pub grenade: ClassWeapon,
    /// `classMiscWeapons` (class tools).
    pub misc: &'static [ClassWeapon],
}

const LW: usize = SK_LIGHT_WEAPONS;
const HW: usize = SK_HEAVY_WEAPONS;
const BS: usize = SK_BATTLE_SENSE;
const EC: usize = SK_EXPLOSIVES_AND_CONSTRUCTION;
const FA: usize = SK_FIRST_AID;
const SI: usize = SK_SIGNALS;
const MI: usize = SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS;
const BINOCS_SKILLED: ClassWeapon = cw(WP_BINOCULARS, BS, SK_BATTLE_SENSE_BINOCULAR, 1, 0);
const BINOCS_ALWAYS: ClassWeapon = cw(WP_BINOCULARS, BS, 0, 0, 1);

/// `bg_playerClasses` (ET:Legacy `bg_classes.c`), indexed `[team - TEAM_AXIS][class]`.
pub static PLAYER_CLASSES: [[PlayerClassDef; NUM_PLAYER_CLASSES]; 2] = [
    // Axis.
    [
        PlayerClassDef {
            class: PC_SOLDIER,
            knife: cw(WP_KNIFE, LW, 0, 1, 0),
            primary: &[
                // Soldiers start with x2 SMG ammo.
                cw(WP_MP40, LW, 0, 60, 30),
                cw(WP_MOBILE_MG42, HW, 0, 0, 150),
                cw(WP_FLAMETHROWER, HW, 0, 200, 0),
                cw(WP_PANZERFAUST, HW, 0, 4, 0),
                cw(WP_MORTAR2, HW, 0, 15, 0),
            ],
            secondary: &[
                cw(WP_LUGER, LW, 0, 24, 8),
                cw(WP_AKIMBO_LUGER, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
                cw(WP_MP40, HW, SK_SOLDIER_SMG, 60, 30),
            ],
            grenade: cw(WP_GRENADE_LAUNCHER, LW, 0, 4, 0),
            misc: &[BINOCS_SKILLED],
        },
        PlayerClassDef {
            class: PC_MEDIC,
            knife: cw(WP_KNIFE, LW, 0, 1, 0),
            // Medics start with one clip less.
            primary: &[cw(WP_MP40, LW, 0, 0, 30)],
            secondary: &[
                cw(WP_LUGER, LW, 0, 24, 8),
                cw(WP_AKIMBO_LUGER, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_LAUNCHER, LW, 0, 1, 0),
            misc: &[
                cw(WP_MEDIC_SYRINGE, FA, 0, 10, 1),
                // Shares its ammo with the syringe.
                cw(WP_MEDIC_ADRENALINE, FA, SK_MEDIC_ADRENALINE, 0, 1),
                cw(WP_MEDKIT, FA, 0, 0, 1),
                BINOCS_SKILLED,
            ],
        },
        PlayerClassDef {
            class: PC_ENGINEER,
            knife: cw(WP_KNIFE, LW, 0, 1, 0),
            primary: &[cw(WP_MP40, LW, 0, 30, 30), cw(WP_KAR98, LW, 0, 20, 10)],
            secondary: &[
                cw(WP_LUGER, LW, 0, 24, 8),
                cw(WP_AKIMBO_LUGER, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_LAUNCHER, LW, 0, 4, 0),
            misc: &[
                // Rifle grenade, only with its rifle.
                cw(WP_GPG40, EC, 0, 5, 0),
                cw(WP_DYNAMITE, EC, 0, 0, 1),
                cw(WP_PLIERS, EC, 0, 0, 1),
                cw(WP_LANDMINE, EC, 0, 0, 1),
                BINOCS_SKILLED,
            ],
        },
        PlayerClassDef {
            class: PC_FIELDOPS,
            knife: cw(WP_KNIFE, LW, 0, 1, 0),
            primary: &[cw(WP_MP40, LW, 0, 30, 30)],
            secondary: &[
                cw(WP_LUGER, LW, 0, 24, 8),
                cw(WP_AKIMBO_LUGER, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_LAUNCHER, LW, 0, 1, 0),
            misc: &[
                cw(WP_AMMO, SI, 0, 0, 1),
                cw(WP_SMOKE_MARKER, SI, 0, 0, 1),
                BINOCS_ALWAYS,
            ],
        },
        PlayerClassDef {
            class: PC_COVERTOPS,
            knife: cw(WP_KNIFE, LW, 0, 1, 0),
            primary: &[
                // Covert ops start with x2 SMG ammo.
                cw(WP_MP34, LW, 0, 64, 32),
                cw(WP_FG42, LW, 0, 40, 20),
                cw(WP_K43, MI, 0, 20, 10),
            ],
            secondary: &[
                cw(WP_SILENCER, LW, 0, 24, 8),
                cw(WP_AKIMBO_SILENCEDLUGER, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_LAUNCHER, LW, 0, 2, 0),
            misc: &[
                cw(WP_SMOKE_BOMB, MI, 0, 0, 1),
                cw(WP_SATCHEL, MI, 0, 0, 1),
                cw(WP_SATCHEL_DET, MI, 0, 0, 0),
                BINOCS_ALWAYS,
            ],
        },
    ],
    // Allies.
    [
        PlayerClassDef {
            class: PC_SOLDIER,
            knife: cw(WP_KNIFE_KABAR, LW, 0, 1, 0),
            primary: &[
                cw(WP_THOMPSON, LW, 0, 60, 30),
                cw(WP_MOBILE_BROWNING, HW, 0, 0, 150),
                cw(WP_FLAMETHROWER, HW, 0, 200, 0),
                cw(WP_BAZOOKA, HW, 0, 4, 0),
                cw(WP_MORTAR, HW, 0, 15, 0),
            ],
            secondary: &[
                cw(WP_COLT, LW, 0, 24, 8),
                cw(WP_AKIMBO_COLT, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
                cw(WP_THOMPSON, HW, SK_SOLDIER_SMG, 60, 30),
            ],
            grenade: cw(WP_GRENADE_PINEAPPLE, LW, 0, 4, 0),
            misc: &[BINOCS_SKILLED],
        },
        PlayerClassDef {
            class: PC_MEDIC,
            knife: cw(WP_KNIFE_KABAR, LW, 0, 1, 0),
            primary: &[cw(WP_THOMPSON, LW, 0, 0, 30)],
            secondary: &[
                cw(WP_COLT, LW, 0, 24, 8),
                cw(WP_AKIMBO_COLT, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_PINEAPPLE, LW, 0, 1, 0),
            misc: &[
                cw(WP_MEDIC_SYRINGE, FA, 0, 10, 1),
                cw(WP_MEDIC_ADRENALINE, FA, SK_MEDIC_ADRENALINE, 0, 1),
                cw(WP_MEDKIT, FA, 0, 0, 1),
                BINOCS_SKILLED,
            ],
        },
        PlayerClassDef {
            class: PC_ENGINEER,
            knife: cw(WP_KNIFE_KABAR, LW, 0, 1, 0),
            primary: &[
                cw(WP_THOMPSON, LW, 0, 30, 30),
                cw(WP_CARBINE, LW, 0, 20, 10),
            ],
            secondary: &[
                cw(WP_COLT, LW, 0, 24, 8),
                cw(WP_AKIMBO_COLT, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_PINEAPPLE, LW, 0, 4, 0),
            misc: &[
                cw(WP_M7, EC, 0, 5, 0),
                cw(WP_DYNAMITE, EC, 0, 0, 1),
                cw(WP_PLIERS, EC, 0, 0, 1),
                cw(WP_LANDMINE, EC, 0, 0, 1),
                BINOCS_SKILLED,
            ],
        },
        PlayerClassDef {
            class: PC_FIELDOPS,
            knife: cw(WP_KNIFE_KABAR, LW, 0, 1, 0),
            primary: &[cw(WP_THOMPSON, LW, 0, 30, 30)],
            secondary: &[
                cw(WP_COLT, LW, 0, 24, 8),
                cw(WP_AKIMBO_COLT, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_PINEAPPLE, LW, 0, 1, 0),
            misc: &[
                cw(WP_AMMO, SI, 0, 0, 1),
                cw(WP_SMOKE_MARKER, SI, 0, 0, 1),
                BINOCS_ALWAYS,
            ],
        },
        PlayerClassDef {
            class: PC_COVERTOPS,
            knife: cw(WP_KNIFE_KABAR, LW, 0, 1, 0),
            primary: &[
                cw(WP_STEN, LW, 0, 64, 32),
                cw(WP_FG42, LW, 0, 40, 20),
                cw(WP_GARAND, MI, 0, 20, 10),
            ],
            secondary: &[
                cw(WP_SILENCED_COLT, LW, 0, 24, 8),
                cw(WP_AKIMBO_SILENCEDCOLT, LW, SK_LIGHT_WEAPONS_AKIMBO, 48, 8),
            ],
            grenade: cw(WP_GRENADE_PINEAPPLE, LW, 0, 2, 0),
            misc: &[
                cw(WP_SMOKE_BOMB, MI, 0, 0, 1),
                cw(WP_SATCHEL, MI, 0, 0, 1),
                cw(WP_SATCHEL_DET, MI, 0, 0, 0),
                BINOCS_ALWAYS,
            ],
        },
    ],
];

/// Clamps an untrusted `PC_*` value to a real class (`PC_SOLDIER` otherwise), like
/// `BG_GetPlayerClassInfo`.
#[must_use]
pub const fn sanitize_class(class: i32) -> i32 {
    if class >= PC_SOLDIER && class <= PC_COVERTOPS {
        class
    } else {
        PC_SOLDIER
    }
}

/// `BG_GetPlayerClassInfo`: out-of-range classes are soldiers and non-playing teams Axis.
#[must_use]
pub fn player_class_def(team: i32, class: i32) -> &'static PlayerClassDef {
    let side = usize::from(team == TEAM_ALLIES);
    let class = usize::try_from(sanitize_class(class)).unwrap_or(0);
    &PLAYER_CLASSES[side][class]
}

/// `BG_IsSkillAvailable(skills, skill, level) && skills[skill] >= level` with unknown skills
/// (or missing levels) treated as level 0.
fn skill_ok(skills: &[i32], w: &ClassWeapon) -> bool {
    w.min_skill_level <= 0 || skills.get(w.skill).is_some_and(|&l| l >= w.min_skill_level)
}

/// `BG_ClassHasWeapon`: `weapon` is one of `team` / `class`'s primary weapons.
#[must_use]
pub fn class_has_primary(team: i32, class: i32, weapon: i32) -> bool {
    weapon != WP_NONE
        && player_class_def(team, class)
            .primary
            .iter()
            .any(|w| w.weapon == weapon)
}

/// The primary weapon `SetWolfSpawnWeapons` gives for a requested `weapon` (the class default
/// when it is not one of the class's primaries or the skills do not allow it).
#[must_use]
pub fn class_primary_weapon(team: i32, class: i32, requested: i32, skills: &[i32]) -> ClassWeapon {
    let def = player_class_def(team, class);
    def.primary
        .iter()
        .find(|w| w.weapon == requested && skill_ok(skills, w))
        .copied()
        .unwrap_or(def.primary[0])
}

/// The secondary weapon `SetWolfSpawnWeapons` gives for a requested `weapon` (the class default
/// when it is not one of the class's secondaries or the skills do not allow it).
#[must_use]
pub fn class_secondary_weapon(
    team: i32,
    class: i32,
    requested: i32,
    skills: &[i32],
) -> ClassWeapon {
    let def = player_class_def(team, class);
    def.secondary
        .iter()
        .find(|w| w.weapon == requested && skill_ok(skills, w))
        .copied()
        .unwrap_or(def.secondary[0])
}

/// `BG_GetBestSecondaryWeapon`: the last secondary the skills allow that differs from the
/// primary, else the first.
#[must_use]
pub fn best_secondary_weapon(team: i32, class: i32, primary: i32, skills: &[i32]) -> i32 {
    let def = player_class_def(team, class);
    def.secondary
        .iter()
        .rev()
        .find(|w| skill_ok(skills, w) && w.weapon != primary)
        .map_or(def.secondary[0].weapon, |w| w.weapon)
}

/// `weaponTable[].weapEquiv`: the other team's equivalent of a team weapon (`Cmd_Team_f` swaps
/// a latched weapon through it when the player changes team), or `weapon` itself.
#[must_use]
pub const fn team_equivalent_weapon(weapon: i32) -> i32 {
    match weapon {
        WP_KNIFE => WP_KNIFE_KABAR,
        WP_KNIFE_KABAR => WP_KNIFE,
        WP_LUGER => WP_COLT,
        WP_COLT => WP_LUGER,
        WP_MP40 => WP_THOMPSON,
        WP_THOMPSON => WP_MP40,
        WP_GRENADE_LAUNCHER => WP_GRENADE_PINEAPPLE,
        WP_GRENADE_PINEAPPLE => WP_GRENADE_LAUNCHER,
        WP_PANZERFAUST => WP_BAZOOKA,
        WP_BAZOOKA => WP_PANZERFAUST,
        WP_STEN => WP_MP34,
        WP_MP34 => WP_STEN,
        WP_SILENCER => WP_SILENCED_COLT,
        WP_SILENCED_COLT => WP_SILENCER,
        WP_KAR98 => WP_CARBINE,
        WP_CARBINE => WP_KAR98,
        WP_GARAND => WP_K43,
        WP_K43 => WP_GARAND,
        WP_MOBILE_MG42 => WP_MOBILE_BROWNING,
        WP_MOBILE_BROWNING => WP_MOBILE_MG42,
        WP_MORTAR => WP_MORTAR2,
        WP_MORTAR2 => WP_MORTAR,
        WP_AKIMBO_COLT => WP_AKIMBO_LUGER,
        WP_AKIMBO_LUGER => WP_AKIMBO_COLT,
        WP_AKIMBO_SILENCEDCOLT => WP_AKIMBO_SILENCEDLUGER,
        WP_AKIMBO_SILENCEDLUGER => WP_AKIMBO_SILENCEDCOLT,
        WP_GARAND_SCOPE => WP_K43_SCOPE,
        WP_K43_SCOPE => WP_GARAND_SCOPE,
        other => other,
    }
}

#[inline]
fn slot(index: i32) -> usize {
    index.clamp(0, 63) as usize
}

fn set_weapon_bit(weapons: &mut [i32; 2], weapon: i32) {
    if (0..64).contains(&weapon) {
        weapons[(weapon >> 5) as usize] |= 1 << (weapon & 31);
    }
}

fn skill_level(skills: &[i32], skill: usize) -> i32 {
    skills.get(skill).copied().unwrap_or(0)
}

/// `AddExtraSpawnAmmo` (ET:Legacy): skill-based extra spawn ammo.
fn add_extra_spawn_ammo(ps: &mut PmovePlayerState, weapon: i32, class: i32, skills: &[i32]) {
    let wd = weapon_entry(weapon);
    if !wd.use_ammo {
        return;
    }
    let ammo = &mut ps.ammo[slot(wd.ammo_index)];
    let light = skill_level(skills, SK_LIGHT_WEAPONS) >= SK_LIGHT_WEAPONS_EXTRA_AMMO;
    if wd.kind & (WEAPON_TYPE_PISTOL | WEAPON_TYPE_SMG) != 0 {
        if light {
            *ammo += wd.max_clip;
        }
    } else if wd.kind & WEAPON_TYPE_RIFLENADE != 0 {
        if skill_level(skills, SK_EXPLOSIVES_AND_CONSTRUCTION) >= SK_ENGINEER_EXTRA_GRENADE {
            *ammo += 4;
        }
    } else if wd.kind & WEAPON_TYPE_GRENADE != 0 {
        if class == PC_ENGINEER
            && skill_level(skills, SK_EXPLOSIVES_AND_CONSTRUCTION) >= SK_ENGINEER_EXTRA_GRENADE
        {
            *ammo += 4;
        }
        if class == PC_MEDIC && skill_level(skills, SK_FIRST_AID) >= SK_MEDIC_EXTRA_AMMO {
            *ammo += 1;
        }
    } else if wd.kind & WEAPON_TYPE_SYRINGUE != 0 {
        if skill_level(skills, SK_FIRST_AID) >= SK_MEDIC_RESOURCES {
            *ammo += 2;
        }
    } else if wd.kind & WEAPON_TYPE_RIFLE != 0 && light {
        *ammo += wd.max_clip;
    }
}

/// `AddWeaponToPlayer` (ET:Legacy): grants `weapon` (and its alternate mode), sets its clip,
/// adds its reserve ammo and optionally makes it the held weapon.
pub fn add_weapon_to_player(
    ps: &mut PmovePlayerState,
    weapon: i32,
    ammo: i32,
    clip: i32,
    set_current: bool,
    class: i32,
    skills: &[i32],
) {
    if !is_valid_weapon(weapon) {
        return;
    }
    let wd = weapon_entry(weapon);
    set_weapon_bit(&mut ps.weapons, weapon);
    ps.ammoclip[slot(wd.clip_index)] = clip;
    ps.ammo[slot(wd.ammo_index)] = ps.ammo[slot(wd.ammo_index)].saturating_add(ammo);
    if wd.attributes & ATTRIBUT_AKIMBO != 0 {
        let side = weapon_entry(wd.akimbo_side_arm);
        ps.ammoclip[slot(side.clip_index)] = clip;
    }
    if weapon == WP_BINOCULARS {
        ps.stats[STAT_KEYS] |= 1 << INV_BINOCS;
    }
    if set_current {
        ps.weapon = weapon;
    }
    add_extra_spawn_ammo(ps, weapon, class, skills);

    // Alternative mode of the weapon (scope, bipod, rifle grenade, silencer).
    if wd.weap_alts != WP_NONE {
        if wd.kind & WEAPON_TYPE_PISTOL != 0 && wd.attributes & ATTRIBUT_AKIMBO == 0 {
            // Only covert ops get the silenced side arm.
            if class != PC_COVERTOPS {
                return;
            }
            ps.ext.silenced_side_arm = 1;
        }
        set_weapon_bit(&mut ps.weapons, wd.weap_alts);
    }
}

/// The weapons [`set_wolf_spawn_weapons`] gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnLoadout {
    /// The class (after clamping).
    pub class: i32,
    /// The primary weapon (held at spawn).
    pub primary: i32,
    /// The secondary weapon.
    pub secondary: i32,
}

/// `SetWolfSpawnWeapons` (ET:Legacy): clears `ps`'s weapons and ammo and gives `team` / `class`'s
/// knife, grenades, primary (`requested_primary` when the class has it, else the default),
/// secondary (`requested_secondary` likewise, skipped when it is the primary) and class tools.
///
/// `team` is `TEAM_AXIS` / `TEAM_ALLIES` (anything else uses the Axis tables), `skills` the
/// player's levels indexed by `SK_*` (missing entries are level 0). Also sets
/// `stats[STAT_PLAYER_CLASS]`, a ready weapon state and a full class charge bar.
pub fn set_wolf_spawn_weapons(
    ps: &mut PmovePlayerState,
    team: i32,
    class: i32,
    requested_primary: i32,
    requested_secondary: i32,
    skills: &[i32],
) -> SpawnLoadout {
    let class = sanitize_class(class);
    let def = player_class_def(team, class);

    ps.stats[STAT_PLAYER_CLASS] = class;
    ps.stats[STAT_KEYS] &= !(1 << INV_BINOCS);
    ps.ammo.fill(0);
    ps.ammoclip.fill(0);
    ps.weapons = [0; 2];
    ps.weapon = WP_NONE;
    ps.next_weapon = WP_NONE;
    ps.weaponstate = WeaponState::Ready as i32;
    ps.weapon_time = 0;
    ps.weapon_delay = 0;
    ps.grenade_time_left = 0;
    ps.class_weapon_time = -999_999;
    ps.ext.silenced_side_arm = 0;
    ps.ext.weap_heat.fill(0.0);
    ps.cur_weap_heat = 0;

    let add = |ps: &mut PmovePlayerState, w: &ClassWeapon, set_current: bool| {
        add_weapon_to_player(
            ps,
            w.weapon,
            w.starting_ammo,
            w.starting_clip,
            set_current,
            class,
            skills,
        );
    };

    add(ps, &def.knife, true);
    add(ps, &def.grenade, false);

    let primary = class_primary_weapon(team, class, requested_primary, skills);
    add(ps, &primary, true);

    let secondary = class_secondary_weapon(team, class, requested_secondary, skills);
    if secondary.weapon != primary.weapon {
        add(ps, &secondary, false);
    }

    for tool in def.misc {
        if !skill_ok(skills, tool) {
            continue;
        }
        // A rifle grenade needs its launcher rifle (`team_riflegrenades` assumed enabled).
        let wd = weapon_entry(tool.weapon);
        if wd.kind & WEAPON_TYPE_RIFLENADE != 0 && !owns_weapon(ps.weapons, wd.weap_alts) {
            continue;
        }
        add(ps, tool, false);
    }

    SpawnLoadout {
        class,
        primary: primary.weapon,
        secondary: secondary.weapon,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps_with(team: i32, class: i32, w1: i32, w2: i32) -> (PmovePlayerState, SpawnLoadout) {
        let mut ps = PmovePlayerState::default();
        let loadout = set_wolf_spawn_weapons(&mut ps, team, class, w1, w2, &[0; SK_NUM_SKILLS]);
        (ps, loadout)
    }

    #[test]
    fn every_class_spawns_armed_with_knife_primary_and_sidearm() {
        for team in [TEAM_AXIS, TEAM_ALLIES] {
            for class in 0..NUM_PLAYER_CLASSES as i32 {
                let (ps, loadout) = ps_with(team, class, 0, 0);
                assert_eq!(ps.weapon, loadout.primary, "team {team} class {class}");
                assert!(owns_weapon(ps.weapons, loadout.primary));
                assert!(owns_weapon(ps.weapons, loadout.secondary));
                let knife = if team == TEAM_AXIS {
                    WP_KNIFE
                } else {
                    WP_KNIFE_KABAR
                };
                assert!(owns_weapon(ps.weapons, knife));
                let wd = weapon_entry(loadout.primary);
                assert!(
                    ps.ammoclip[wd.clip_index as usize] > 0,
                    "primary must spawn loaded"
                );
                assert_eq!(ps.stats[STAT_PLAYER_CLASS], class);
                assert_eq!(ps.weaponstate, WeaponState::Ready as i32);
            }
        }
    }

    #[test]
    fn class_tools_and_ammo_match_bg_classes() {
        // Axis soldier: MP40 30 + 60, Luger 8 + 24, 4 grenades (ET:Legacy keeps them in ammo).
        let (ps, l) = ps_with(TEAM_AXIS, PC_SOLDIER, 0, 0);
        assert_eq!((l.primary, l.secondary), (WP_MP40, WP_LUGER));
        assert_eq!((ps.ammoclip[3], ps.ammo[3]), (30, 60));
        assert_eq!((ps.ammoclip[2], ps.ammo[2]), (8, 24));
        assert_eq!(ps.ammo[WP_GRENADE_LAUNCHER as usize], 4);
        assert!(!owns_weapon(ps.weapons, WP_SILENCER));
        assert!(!owns_weapon(ps.weapons, WP_BINOCULARS));

        // Allied medic: Thompson with one clip, syringe + medkit, one grenade.
        let (ps, _) = ps_with(TEAM_ALLIES, PC_MEDIC, 0, 0);
        assert_eq!((ps.ammoclip[8], ps.ammo[8]), (30, 0));
        assert!(owns_weapon(ps.weapons, WP_MEDIC_SYRINGE));
        assert!(owns_weapon(ps.weapons, WP_MEDKIT));
        assert!(!owns_weapon(ps.weapons, WP_MEDIC_ADRENALINE));
        assert_eq!(ps.ammo[WP_GRENADE_PINEAPPLE as usize], 1);

        // Axis engineer with the K98: GPG40 alt + rifle grenades, pliers, dynamite, landmine.
        let (ps, l) = ps_with(TEAM_AXIS, PC_ENGINEER, WP_KAR98, 0);
        assert_eq!(l.primary, WP_KAR98);
        for w in [WP_KAR98, WP_GPG40, WP_PLIERS, WP_DYNAMITE, WP_LANDMINE] {
            assert!(owns_weapon(ps.weapons, w), "engineer missing {w}");
        }
        assert_eq!(ps.ammo[WP_GPG40 as usize], 5);
        // SMG engineers get no rifle grenades.
        let (ps, _) = ps_with(TEAM_AXIS, PC_ENGINEER, 0, 0);
        assert!(!owns_weapon(ps.weapons, WP_GPG40));

        // Field ops: ammo pack, airstrike canister, binoculars (and the binocular key bit).
        let (ps, _) = ps_with(TEAM_ALLIES, PC_FIELDOPS, 0, 0);
        for w in [WP_AMMO, WP_SMOKE_MARKER, WP_BINOCULARS] {
            assert!(owns_weapon(ps.weapons, w));
        }
        assert_ne!(ps.stats[STAT_KEYS] & (1 << INV_BINOCS), 0);

        // Covert ops: scoped K43, silenced + plain Luger, satchel, smoke, binoculars.
        let (ps, l) = ps_with(TEAM_AXIS, PC_COVERTOPS, WP_K43, 0);
        assert_eq!((l.primary, l.secondary), (WP_K43, WP_SILENCER));
        for w in [
            WP_K43,
            WP_K43_SCOPE,
            WP_SILENCER,
            WP_LUGER,
            WP_SATCHEL,
            WP_SATCHEL_DET,
            WP_SMOKE_BOMB,
        ] {
            assert!(owns_weapon(ps.weapons, w), "covert ops missing {w}");
        }
        assert_eq!(ps.ext.silenced_side_arm, 1);

        // Allied soldier heavy weapons: Bazooka / Browning (+ bipod) / mortar (+ set).
        let (ps, l) = ps_with(TEAM_ALLIES, PC_SOLDIER, WP_MOBILE_BROWNING, 0);
        assert_eq!(l.primary, WP_MOBILE_BROWNING);
        assert!(owns_weapon(ps.weapons, WP_MOBILE_BROWNING_SET));
        assert_eq!(ps.ammoclip[WP_MOBILE_BROWNING as usize], 150);
        let (ps, _) = ps_with(TEAM_ALLIES, PC_SOLDIER, WP_MORTAR, 0);
        assert!(owns_weapon(ps.weapons, WP_MORTAR_SET));
        assert_eq!(ps.ammo[WP_MORTAR as usize], 15);
    }

    #[test]
    fn untrusted_choices_fall_back_to_class_defaults() {
        // Other team's / other class's / garbage weapons and classes never grant anything odd.
        let (_, l) = ps_with(TEAM_ALLIES, PC_SOLDIER, WP_PANZERFAUST, WP_AKIMBO_COLT);
        assert_eq!((l.primary, l.secondary), (WP_THOMPSON, WP_COLT));
        let (_, l) = ps_with(TEAM_AXIS, PC_MEDIC, WP_K43, -5);
        assert_eq!((l.primary, l.secondary), (WP_MP40, WP_LUGER));
        let (ps, l) = ps_with(99, 1234, i32::MAX, i32::MIN);
        assert_eq!(l.class, PC_SOLDIER);
        assert_eq!(l.primary, WP_MP40);
        assert_eq!(ps.stats[STAT_PLAYER_CLASS], PC_SOLDIER);
        // Skill-gated secondaries need the skill.
        let mut ps = PmovePlayerState::default();
        let mut skills = [0; SK_NUM_SKILLS];
        skills[SK_HEAVY_WEAPONS] = 4;
        let l = set_wolf_spawn_weapons(
            &mut ps,
            TEAM_AXIS,
            PC_SOLDIER,
            WP_PANZERFAUST,
            WP_MP40,
            &skills,
        );
        assert_eq!((l.primary, l.secondary), (WP_PANZERFAUST, WP_MP40));
        assert_eq!(
            best_secondary_weapon(TEAM_AXIS, PC_SOLDIER, WP_MP40, &skills),
            WP_LUGER
        );
        assert_eq!(
            best_secondary_weapon(TEAM_AXIS, PC_SOLDIER, WP_PANZERFAUST, &skills),
            WP_MP40
        );
        // A respawn fully replaces the previous loadout.
        let l = set_wolf_spawn_weapons(&mut ps, TEAM_AXIS, PC_MEDIC, 0, 0, &[]);
        assert_eq!(l.primary, WP_MP40);
        assert!(!owns_weapon(ps.weapons, WP_PANZERFAUST));
        assert_eq!(team_equivalent_weapon(WP_PANZERFAUST), WP_BAZOOKA);
        assert_eq!(team_equivalent_weapon(WP_MEDKIT), WP_MEDKIT);
    }
}
