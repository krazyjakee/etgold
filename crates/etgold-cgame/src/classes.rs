//! All 5 Wolfenstein: Enemy Territory classes, teams, primary weapon loadouts, skill/rank XP
//! thresholds (`0..11`), and class charge bar computation.

use serde::{Deserialize, Serialize};

use crate::objectives::SkillLevelTable;
use crate::weapons::WeaponId;

/// Player team affiliation matching W:ET `team_t`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum Team {
    /// Unassigned / free (`TEAM_FREE = 0`).
    Free = 0,
    /// Axis team (`TEAM_AXIS = 1`).
    Axis = 1,
    /// Allied team (`TEAM_ALLIES = 2`).
    Allies = 2,
    /// Spectator (`TEAM_SPECTATOR = 3`).
    #[default]
    Spectator = 3,
}

impl Team {
    /// Decode a wire team integer (`team_t`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Free,
            1 => Self::Axis,
            2 => Self::Allies,
            _ => Self::Spectator,
        }
    }

    /// Return the opposing combat team (`Axis` ↔ `Allies`), or `None` for Spectator/Free.
    #[must_use]
    pub const fn enemy(self) -> Option<Self> {
        match self {
            Self::Axis => Some(Self::Allies),
            Self::Allies => Some(Self::Axis),
            Self::Free | Self::Spectator => None,
        }
    }

    /// Display name for UI and scoreboard headers.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Axis => "Axis",
            Self::Allies => "Allies",
            Self::Spectator => "Spectator",
        }
    }
}

/// All 5 Wolfenstein: Enemy Territory player classes (`PC_*` in `bg_public.h`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum PlayerClass {
    /// Heavy weapons specialist (`PC_SOLDIER = 0`).
    #[default]
    Soldier = 0,
    /// Combat medic (`PC_MEDIC = 1`).
    Medic = 1,
    /// Construction & demolitions engineer (`PC_ENGINEER = 2`).
    Engineer = 2,
    /// Ammo & fire-support field ops (`PC_FIELDOPS = 3`).
    FieldOps = 3,
    /// Recon & sabotage covert ops (`PC_COVERTOPS = 4`).
    CovertOps = 4,
}

impl PlayerClass {
    /// All 5 playable classes in canonical W:ET order.
    pub const ALL: [Self; 5] = [
        Self::Soldier,
        Self::Medic,
        Self::Engineer,
        Self::FieldOps,
        Self::CovertOps,
    ];

    /// Decode a Protocol 84 class integer (`0..=4`).
    #[must_use]
    pub const fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::Soldier),
            1 => Some(Self::Medic),
            2 => Some(Self::Engineer),
            3 => Some(Self::FieldOps),
            4 => Some(Self::CovertOps),
            _ => None,
        }
    }

    /// Primary skill category governing this class's perks & charge bar reduction.
    #[must_use]
    pub const fn primary_skill(self) -> SkillCategory {
        match self {
            Self::Soldier => SkillCategory::HeavyWeapons,
            Self::Medic => SkillCategory::FirstAid,
            Self::Engineer => SkillCategory::ExplosivesAndConstruction,
            Self::FieldOps => SkillCategory::Signals,
            Self::CovertOps => SkillCategory::MilitaryIntelligence,
        }
    }

    /// Human-readable class name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Soldier => "Soldier",
            Self::Medic => "Medic",
            Self::Engineer => "Engineer",
            Self::FieldOps => "Field Ops",
            Self::CovertOps => "Covert Ops",
        }
    }

    /// Compact 3-letter HUD / scoreboard / fireteam badge code.
    #[must_use]
    pub const fn short_code(&self) -> &'static str {
        match self {
            Self::Soldier => "SOL",
            Self::Medic => "MED",
            Self::Engineer => "ENG",
            Self::FieldOps => "FOP",
            Self::CovertOps => "COV",
        }
    }
}

/// All 7 Wolfenstein: Enemy Territory skill tracks (`skillType_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(usize)]
pub enum SkillCategory {
    /// Battle Sense (`SK_BATTLE_SENSE = 0`).
    BattleSense = 0,
    /// Engineering (`SK_EXPLOSIVES_AND_CONSTRUCTION = 1`).
    ExplosivesAndConstruction = 1,
    /// First Aid (`SK_FIRST_AID = 2`).
    FirstAid = 2,
    /// Signals (`SK_SIGNALS = 3`).
    Signals = 3,
    /// Light Weapons (`SK_LIGHT_WEAPONS = 4`).
    LightWeapons = 4,
    /// Heavy Weapons (`SK_HEAVY_WEAPONS = 5`).
    HeavyWeapons = 5,
    /// Covert Ops (`SK_MILITARY_INTELLIGENCE_AND_SCOPED_WEAPONS = 6`).
    MilitaryIntelligence = 6,
}

/// Total number of W:ET skill categories (`SK_NUM_SKILLS`).
pub const SK_NUM_SKILLS: usize = 7;

/// Display names for all 7 W:ET skill tracks (`skillNames[SK_NUM_SKILLS]`).
pub const SKILL_NAMES: [&str; SK_NUM_SKILLS] = [
    "Battle Sense",
    "Engineering",
    "First Aid",
    "Signals",
    "Light Weapons",
    "Heavy Weapons",
    "Covert Ops",
];

/// XP thresholds for skill levels 1..=4 in standard `etmain` (`skillLevels[NUM_SKILL_LEVELS]`).
pub const SKILL_XP_THRESHOLDS: [i32; 4] = [20, 50, 90, 140];

/// Compute skill level (`0..=4`) for a given skill XP total.
#[must_use]
pub const fn skill_level_for_xp(xp: i32) -> u8 {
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

/// Checks `BG_IsSkillAvailable(skills, skill, level)`: the level is enabled in `CS_UPGRADERANGE`
/// (`skillLevels[level - 1] >= 0`, level `0` always) and reached by `skills[skill]`.
#[must_use]
pub fn is_skill_available(
    skills: &[u8; SK_NUM_SKILLS],
    skill: usize,
    level: u8,
    table: Option<&SkillLevelTable>,
) -> bool {
    if skill >= SK_NUM_SKILLS {
        return false;
    }
    let enabled = level == 0
        || table.is_none_or(|t| {
            t[skill]
                .get(usize::from(level - 1))
                .is_none_or(|&xp| xp >= 0)
        });
    enabled && skills[skill] >= level
}

/// Number of military ranks in W:ET (`0..11`, i.e. ranks `0..=10`).
pub const NUM_RANKS: usize = 11;

/// Minimum total XP thresholds corresponding to W:ET ranks `0..11`.
///
/// Ranks 0..=10: Private -> Corporal -> Sergeant -> Lieutenant -> Captain -> Major ->
/// Colonel -> Brigadier General -> Major General -> Lieutenant General -> General.
pub const RANK_XP_THRESHOLDS: [i32; NUM_RANKS] = [0, 20, 50, 90, 140, 200, 270, 350, 440, 540, 650];

/// Compute military rank (`0..=10`) from total XP and earned skill stars.
#[must_use]
pub fn rank_for_xp(total_xp: i32) -> u8 {
    let mut rank = 0u8;
    for (idx, &threshold) in RANK_XP_THRESHOLDS.iter().enumerate() {
        if total_xp >= threshold {
            rank = idx as u8;
        }
    }
    rank
}

/// Localized military rank title for a `(team, rank)` pair (`0..=10`).
#[must_use]
pub const fn rank_title(team: Team, rank: u8) -> &'static str {
    const ALLIES_RANKS: [&str; NUM_RANKS] = [
        "Private",
        "Private First Class",
        "Corporal",
        "Sergeant",
        "Lieutenant",
        "Captain",
        "Major",
        "Colonel",
        "Brigadier General",
        "Major General",
        "General",
    ];
    const AXIS_RANKS: [&str; NUM_RANKS] = [
        "Schutze",
        "Oberschutze",
        "Gefreiter",
        "Feldwebel",
        "Leutnant",
        "Hauptmann",
        "Major",
        "Oberst",
        "Generalmajor",
        "Generalleutnant",
        "Generalfeldmarschall",
    ];
    let idx = if (rank as usize) < NUM_RANKS {
        rank as usize
    } else {
        NUM_RANKS - 1
    };
    match team {
        Team::Axis => AXIS_RANKS[idx],
        Team::Allies | Team::Free | Team::Spectator => ALLIES_RANKS[idx],
    }
}

/// Available primary weapons for a `(team, class)` pair in Limbo menu selection (`etmain`).
#[must_use]
pub const fn primary_weapons_for(team: Team, class: PlayerClass) -> &'static [WeaponId] {
    match (team, class) {
        (Team::Axis, PlayerClass::Soldier) => &[
            WeaponId::Mp40,
            WeaponId::MobileMg42,
            WeaponId::Flamethrower,
            WeaponId::Panzerfaust,
            WeaponId::Mortar,
        ],
        (Team::Allies, PlayerClass::Soldier) => &[
            WeaponId::Thompson,
            WeaponId::MobileMg42,
            WeaponId::Flamethrower,
            WeaponId::Panzerfaust,
            WeaponId::Mortar,
        ],
        (Team::Axis, PlayerClass::Medic) | (Team::Axis, PlayerClass::FieldOps) => &[WeaponId::Mp40],
        (Team::Allies, PlayerClass::Medic) | (Team::Allies, PlayerClass::FieldOps) => {
            &[WeaponId::Thompson]
        }
        (Team::Axis, PlayerClass::Engineer) => &[WeaponId::Mp40, WeaponId::Kar98],
        (Team::Allies, PlayerClass::Engineer) => &[WeaponId::Thompson, WeaponId::Carbine],
        (Team::Axis, PlayerClass::CovertOps) => &[WeaponId::Sten, WeaponId::Fg42, WeaponId::K43],
        (Team::Allies, PlayerClass::CovertOps) => {
            &[WeaponId::Sten, WeaponId::Fg42, WeaponId::Garand]
        }
        _ => &[],
    }
}

/// Default sidearm weapon for a `(team, class)` pair (accounting for Covert Ops silencer and
/// Light Weapons Lv4 Akimbo pistols).
#[must_use]
pub const fn sidearm_for(team: Team, class: PlayerClass, akimbo: bool) -> WeaponId {
    let silenced = matches!(class, PlayerClass::CovertOps);
    match (team, silenced, akimbo) {
        (Team::Axis, false, false) => WeaponId::Luger,
        (Team::Axis, false, true) => WeaponId::AkimboLuger,
        (Team::Axis, true, false) => WeaponId::SilencedLuger,
        (Team::Axis, true, true) => WeaponId::AkimboSilencedLuger,
        (_, false, false) => WeaponId::Colt,
        (_, false, true) => WeaponId::AkimboColt,
        (_, true, false) => WeaponId::SilencedColt,
        (_, true, true) => WeaponId::AkimboSilencedColt,
    }
}

/// Server-configurable base class recharge durations in milliseconds (`g_*ChargeTime` cvars).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassChargeConfig {
    /// `g_soldierChargeTime` (default `20_000` ms).
    pub soldier_ms: i32,
    /// `g_medicChargeTime` (default `45_000` ms).
    pub medic_ms: i32,
    /// `g_engineerChargeTime` (default `30_000` ms).
    pub engineer_ms: i32,
    /// `g_LTChargeTime` (Field Ops, default `40_000` ms).
    pub fieldops_ms: i32,
    /// `g_covertopschargeTime` (default `30_000` ms).
    pub covertops_ms: i32,
}

impl Default for ClassChargeConfig {
    fn default() -> Self {
        Self {
            soldier_ms: 20_000,
            medic_ms: 45_000,
            engineer_ms: 30_000,
            fieldops_ms: 40_000,
            covertops_ms: 30_000,
        }
    }
}

/// Effective recharge time in milliseconds for `(class, primary_skill_level)` matching W:ET
/// skill bonuses (Heavy Weapons Lv1, Engineering Lv3, Signals Lv2, Covert Ops Lv2, First Aid Lv3).
#[must_use]
pub fn class_recharge_time_ms(
    class: PlayerClass,
    primary_skill_level: u8,
    config: &ClassChargeConfig,
) -> i32 {
    let base = match class {
        PlayerClass::Soldier => config.soldier_ms,
        PlayerClass::Medic => config.medic_ms,
        PlayerClass::Engineer => config.engineer_ms,
        PlayerClass::FieldOps => config.fieldops_ms,
        PlayerClass::CovertOps => config.covertops_ms,
    }
    .max(1000);

    let mult = match class {
        // Heavy Weapons Lv1+: 33% less charge time for Panzerfaust/Mortar/Flamer.
        PlayerClass::Soldier if primary_skill_level >= 1 => 0.67_f32,
        // First Aid Lv3+: 25% faster medpack/adrenaline recharge.
        PlayerClass::Medic if primary_skill_level >= 3 => 0.75_f32,
        // Engineering Lv3+: 33% less charge time for dynamite/mines/pliers.
        PlayerClass::Engineer if primary_skill_level >= 3 => 0.67_f32,
        // Signals Lv2+: 33% less charge time for airstrike/artillery.
        PlayerClass::FieldOps if primary_skill_level >= 2 => 0.67_f32,
        // Covert Ops Lv2+: 33% less charge time for satchel/smoke.
        PlayerClass::CovertOps if primary_skill_level >= 2 => 0.67_f32,
        _ => 1.0_f32,
    };

    ((base as f32) * mult).round() as i32
}

/// Compute normalized class power/charge bar fraction in `0.0..=1.0` from
/// `playerState_t.classWeaponTime`, `server_time_ms`, and `recharge_time_ms`.
#[must_use]
pub fn calculate_charge_fraction(
    class_weapon_time_ms: i32,
    server_time_ms: i32,
    recharge_time_ms: i32,
) -> f32 {
    if recharge_time_ms <= 0 {
        return 1.0;
    }
    let elapsed = i64::from(server_time_ms) - i64::from(class_weapon_time_ms);
    (elapsed as f32 / recharge_time_ms as f32).clamp(0.0, 1.0)
}

/// Dynamic FOV boost (degrees) applied while Medic adrenaline (`ps.powerups[PW_ADRENALINE]`) is
/// active.
#[must_use]
pub const fn adrenaline_fov_boost_deg(adrenaline_end_ms: i32, server_time_ms: i32) -> f32 {
    if adrenaline_end_ms > server_time_ms {
        6.0
    } else {
        0.0
    }
}

/// W:ET `entityType_t` subset re-exported from [`crate::entity_const`].
pub mod entity_types {
    pub use crate::entity_const::{
        ET_CONSTRUCTIBLE_MARKER, ET_GAMEMANAGER, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_SMOKER,
    };
}

/// W:ET / ET:Legacy `hintType_t` cursor hint constants verified against `bg_public.h`.
///
/// Shared across `etgold-cgame` and `etgold-client` (HUD cursor hint overlays, hint text,
/// and Engineer pliers spark routing) so raw hint IDs are never duplicated.
pub mod cursor_hints {
    pub const HINT_NONE: i32 = 0;
    /// Server explicitly suppresses any active or local fallback hint.
    pub const HINT_FORCENONE: i32 = 1;
    pub const HINT_ACTIVATE: i32 = 3;
    pub const HINT_DOOR: i32 = 4;
    pub const HINT_DOOR_ROTATING: i32 = 5;
    pub const HINT_DOOR_LOCKED: i32 = 6;
    pub const HINT_DOOR_ROTATING_LOCKED: i32 = 7;
    pub const HINT_MG42: i32 = 8;
    pub const HINT_BREAKABLE: i32 = 9;
    pub const HINT_BREAKABLE_DYNAMITE: i32 = 10;
    pub const HINT_CHAIR: i32 = 11;
    pub const HINT_HEALTH: i32 = 13;
    pub const HINT_KNIFE: i32 = 15;
    pub const HINT_LADDER: i32 = 16;
    pub const HINT_BUTTON: i32 = 17;
    pub const HINT_WATER: i32 = 18;
    pub const HINT_WEAPON: i32 = 25;
    pub const HINT_AMMO: i32 = 26;
    pub const HINT_POWERUP: i32 = 28;
    pub const HINT_HOLDABLE: i32 = 29;
    /// Repair tank / MG42 / vehicle.
    pub const HINT_BUILD: i32 = 38;
    /// Disarm enemy dynamite / landmine.
    pub const HINT_DISARM: i32 = 39;
    pub const HINT_REVIVE: i32 = 40;
    /// Arm friendly dynamite.
    pub const HINT_DYNAMITE: i32 = 41;
    /// Build constructible objective.
    pub const HINT_CONSTRUCTIBLE: i32 = 42;
    pub const HINT_UNIFORM: i32 = 43;
    /// Arm friendly landmine.
    pub const HINT_LANDMINE: i32 = 44;
    pub const HINT_TANK: i32 = 45;
    pub const HINT_SATCHELCHARGE: i32 = 46;
    pub const HINT_RESTRICTED: i32 = 48;
    pub const HINT_BAD_USER: i32 = 49;
    /// Keep previous hint icon.
    pub const HINT_COMPLETED: i32 = 50;
    pub const HINT_NO_DARM_FIRST_REVIVE: i32 = 51;
    pub const HINT_NUM_HINTS: i32 = 52;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_weapon_availability_ranks_and_charge_rates_match_wet_rules() {
        assert!(
            primary_weapons_for(Team::Axis, PlayerClass::Soldier).contains(&WeaponId::Panzerfaust)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::Soldier).contains(&WeaponId::Mortar));
        assert!(
            primary_weapons_for(Team::Allies, PlayerClass::Medic).contains(&WeaponId::Thompson)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::Engineer).contains(&WeaponId::Kar98));
        assert!(
            primary_weapons_for(Team::Allies, PlayerClass::CovertOps).contains(&WeaponId::Garand)
        );
        assert!(primary_weapons_for(Team::Axis, PlayerClass::CovertOps).contains(&WeaponId::K43));
        assert_eq!(
            sidearm_for(Team::Axis, PlayerClass::CovertOps, false),
            WeaponId::SilencedLuger
        );
        assert_eq!(
            sidearm_for(Team::Allies, PlayerClass::Soldier, true),
            WeaponId::AkimboColt
        );

        assert_eq!(PlayerClass::Soldier.short_code(), "SOL");
        assert_eq!(PlayerClass::FieldOps.short_code(), "FOP");
        assert_eq!(SKILL_NAMES[SkillCategory::FirstAid as usize], "First Aid");

        let mut skills = [0u8; SK_NUM_SKILLS];
        skills[SkillCategory::FirstAid as usize] = 4;
        let mut table = [[20, 50, 90, 140]; SK_NUM_SKILLS];
        assert!(is_skill_available(
            &skills,
            SkillCategory::FirstAid as usize,
            4,
            Some(&table)
        ));
        table[SkillCategory::FirstAid as usize][3] = -1;
        assert!(!is_skill_available(
            &skills,
            SkillCategory::FirstAid as usize,
            4,
            Some(&table)
        ));
        assert!(!is_skill_available(&skills, 99, 1, None));

        assert_eq!(rank_for_xp(0), 0);
        assert_eq!(rank_for_xp(90), 3);
        assert_eq!(rank_for_xp(650), 10);
        assert_eq!(rank_title(Team::Allies, 10), "General");
        assert_eq!(rank_title(Team::Axis, 10), "Generalfeldmarschall");
        assert_eq!(skill_level_for_xp(140), 4);

        let cfg = ClassChargeConfig::default();
        assert_eq!(
            class_recharge_time_ms(PlayerClass::Engineer, 0, &cfg),
            30_000
        );
        assert_eq!(
            class_recharge_time_ms(PlayerClass::Engineer, 3, &cfg),
            20_100
        );
        assert!((calculate_charge_fraction(10_000, 25_000, 30_000) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn adrenaline_fov_boost_tracks_powerup_expiry() {
        assert_eq!(adrenaline_fov_boost_deg(15_000, 10_000), 6.0);
        assert_eq!(adrenaline_fov_boost_deg(10_000, 10_000), 0.0);
        assert_eq!(adrenaline_fov_boost_deg(0, 10_000), 0.0);
    }
}
