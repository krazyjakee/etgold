//! `statsdisplay` skill columns (`CG_DrawSkills`, `CG_ClassSkillForPosition`, `CS_UPGRADERANGE`).

use etgold_cgame::{PlayerClass as CgClass, SkillLevelTable};
use etgold_physics::{EntityFlags, weapon_entry};

use super::{
    SK_BATTLE_SENSE, SK_COVERTOPS, SK_ENGINEER, SK_FIELDOPS, SK_HEAVY_WEAPONS, SK_LIGHT_WEAPONS,
    SK_MEDIC,
};

/// `BG_IsSkillAvailable(skills, skill, level)`: the level is enabled in `CS_UPGRADERANGE`
/// (`skillLevels[level] > -1`, level `0` always) and reached.
#[must_use]
pub fn skill_available(
    skills: &[u8; 7],
    table: Option<&SkillLevelTable>,
    skill: i32,
    level: i32,
) -> bool {
    let Ok(s) = usize::try_from(skill) else {
        return false;
    };
    if s >= skills.len() {
        return false;
    }
    let enabled = level <= 0
        || table.is_none_or(|t| {
            usize::try_from(level - 1)
                .ok()
                .and_then(|i| t[s].get(i))
                .is_none_or(|&xp| xp >= 0)
        });
    enabled && i32::from(skills[s]) >= level
}

/// `BG_ClassSkillForClass`.
#[must_use]
pub const fn class_skill(class: CgClass) -> usize {
    match class {
        CgClass::Soldier => SK_HEAVY_WEAPONS,
        CgClass::Medic => SK_MEDIC,
        CgClass::Engineer => SK_ENGINEER,
        CgClass::FieldOps => SK_FIELDOPS,
        CgClass::CovertOps => SK_COVERTOPS,
    }
}

/// `BG_PlayerMounted`.
#[must_use]
pub const fn player_mounted(e_flags: i32) -> bool {
    let mask = EntityFlags::MG42_ACTIVE.bits()
        | EntityFlags::MOUNTEDTANK.bits()
        | EntityFlags::AAGUN_ACTIVE.bits();
    (e_flags as u32) & mask != 0
}

/// `CG_ClassSkillForPosition` for the three `statsdisplay` columns: class skill, Battle Sense,
/// then Light Weapons (Heavy Weapons for non-Soldiers using a heavy / mounted weapon).
#[must_use]
pub fn skill_columns(class: CgClass, weapon: i32, e_flags: i32) -> [usize; 3] {
    let heavy = player_mounted(e_flags)
        || usize::try_from(weapon_entry(weapon).skill_based) == Ok(SK_HEAVY_WEAPONS);
    let third = if heavy && class != CgClass::Soldier {
        SK_HEAVY_WEAPONS
    } else {
        SK_LIGHT_WEAPONS
    };
    [class_skill(class), SK_BATTLE_SENSE, third]
}

/// One `CG_DrawSkillBar` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillBlock {
    /// Level disabled by the server (`skillLevels[i] < 0`): faint red.
    Disabled,
    /// Level reached: dark block with a star.
    Earned,
    /// Level not reached yet.
    #[default]
    Empty,
}

impl SkillBlock {
    /// `CG_DrawSkillBar` fill colour.
    #[must_use]
    pub const fn color(self) -> [f32; 4] {
        match self {
            Self::Disabled => [1.0, 0.0, 0.0, 0.15],
            Self::Earned => [0.0, 0.0, 0.0, 0.4],
            Self::Empty => [1.0, 1.0, 1.0, 0.15],
        }
    }
}

/// `CG_DrawSkillBar` blocks for levels `1..=4` (bottom to top) of `skill` at `level`.
#[must_use]
pub fn skill_blocks(level: u8, skill: usize, table: Option<&SkillLevelTable>) -> [SkillBlock; 4] {
    std::array::from_fn(|i| {
        let disabled = table.is_some_and(|t| t.get(skill).is_some_and(|row| row[i] < 0));
        if disabled {
            SkillBlock::Disabled
        } else if usize::from(level) > i {
            SkillBlock::Earned
        } else {
            SkillBlock::Empty
        }
    })
}

/// One drawn `statsdisplay` column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkillColumn {
    /// `skillType_t`.
    pub skill: usize,
    /// Blocks for levels `1..=4`.
    pub blocks: [SkillBlock; 4],
}
