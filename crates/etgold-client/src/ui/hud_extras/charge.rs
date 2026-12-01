//! Class charge bar (`CG_DrawWeapRecharge`, `CG_CalcPowerState`, `CS_CHARGETIMES`).

use etgold_cgame::{ClassChargeConfig, PlayerClass as CgClass, SkillLevelTable, WeaponId};
use etgold_physics::{EntityFlags, owns_weapon, weapon_entry};
use etgold_physics::weapon::ATTRIBUT_CHARGE_TIME;

use super::skills::skill_available;

/// Base class charge time for `class` (`cg.<class>ChargeTime[team - 1]`).
#[must_use]
pub const fn class_charge_time(class: CgClass, times: &ClassChargeConfig) -> i32 {
    match class {
        CgClass::Engineer => times.engineer_ms,
        CgClass::Medic => times.medic_ms,
        CgClass::FieldOps => times.fieldops_ms,
        CgClass::CovertOps => times.covertops_ms,
        CgClass::Soldier => times.soldier_ms,
    }
}

/// Inputs of [`charge_bar`] (`cg.snap->ps`, `cg.predictedPlayerState` and the followed
/// player's `clientInfo_t`).
#[derive(Debug, Clone, Copy)]
pub struct ChargeInputs<'a> {
    /// `ps.stats[STAT_PLAYER_CLASS]`.
    pub ps_class: CgClass,
    /// `cgs.clientinfo[ps.clientNum].cls`.
    pub info_class: CgClass,
    /// `ps.classWeaponTime`.
    pub class_weapon_time: i32,
    /// `cg.time`.
    pub now_ms: i32,
    /// `cg.predictedPlayerState.weapon`.
    pub weapon: i32,
    /// `cg.predictedPlayerState.eFlags`.
    pub e_flags: i32,
    /// `ps.weapons`.
    pub weapons: [i32; 2],
    /// Skill levels of the followed player.
    pub skills: [u8; 7],
    /// `CS_UPGRADERANGE`.
    pub skill_table: Option<&'a SkillLevelTable>,
    /// Charge times of the player's team (`CS_CHARGETIMES`).
    pub charge_times: ClassChargeConfig,
}

/// `CG_DrawWeapRecharge` state.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ChargeBar {
    /// Filled fraction (`(cg.time - classWeaponTime) / chargeTime`, clamped).
    pub fraction: f32,
    /// Cost of the current ability as a bar fraction (`BAR_NEEDLE`, `0` = none).
    pub needle: f32,
    /// Enough charge for the current ability (`charge`); red bar otherwise.
    pub ready: bool,
}

/// `CG_CalcPowerState`: `(needle, ready)` for using `weapon` with `charge_time`.
fn power_state(i: &ChargeInputs<'_>, weapon: WeaponId, charge_time: f32) -> (f32, bool) {
    let wd = weapon_entry(weapon.as_i32());
    let skilled = skill_available(
        &i.skills,
        i.skill_table,
        wd.skill_based,
        wd.charge_time_skill,
    );
    let coeff = wd.charge_time_coeff[usize::from(skilled)];
    let ready = ((i.now_ms - i.class_weapon_time) as f32) >= charge_time * coeff;
    (coeff, ready)
}

/// Resolves which class ability weapon's charge cost needle governs `i`.
#[must_use]
pub fn charge_ability_weapon(i: &ChargeInputs<'_>) -> Option<WeaponId> {
    use WeaponId as W;
    let owns = |w: W| owns_weapon(i.weapons, w.as_i32());
    let zooming = i.e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    if weapon_entry(i.weapon).attributes & ATTRIBUT_CHARGE_TIME != 0 {
        W::from_i32(i.weapon)
    } else if (zooming || i.weapon == W::Binoculars.as_i32()) && i.info_class == CgClass::FieldOps {
        Some(W::Artillery)
    } else {
        match i.info_class {
            CgClass::Soldier => {
                if owns(W::Panzerfaust) {
                    Some(W::Panzerfaust)
                } else if owns(W::Bazooka) {
                    Some(W::Bazooka)
                } else if owns(W::Mortar) {
                    Some(W::MortarSet)
                } else if owns(W::Mortar2) {
                    Some(W::Mortar2Set)
                } else {
                    None
                }
            }
            CgClass::Medic => Some(W::Medpack),
            CgClass::FieldOps => Some(W::Artillery),
            CgClass::CovertOps => Some(W::Satchel),
            CgClass::Engineer => match W::from_i32(i.weapon) {
                Some(W::Carbine | W::Kar98) => Some(W::Gpg40),
                Some(
                    W::AkimboColt
                    | W::AkimboLuger
                    | W::Colt
                    | W::GrenadeLauncher
                    | W::GrenadePineapple
                    | W::Luger
                    | W::Pliers,
                ) if owns(W::Gpg40) || owns(W::M7) => Some(W::Gpg40),
                _ => None,
            },
        }
    }
}

/// `CG_DrawWeapRecharge` fraction, ability-cost needle and readiness.
#[must_use]
pub fn charge_bar(i: &ChargeInputs<'_>) -> ChargeBar {
    let charge_time = class_charge_time(i.ps_class, &i.charge_times) as f32;
    let fraction = if charge_time > 0.0 {
        ((i.now_ms - i.class_weapon_time) as f32 / charge_time).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let ability = charge_ability_weapon(i);
    let (needle, ready) = ability.map_or((0.0, true), |w| power_state(i, w, charge_time));
    ChargeBar {
        fraction,
        needle,
        ready,
    }
}

/// `CG_DrawWeapRecharge` colour: red while not charged enough, else the `BAR_LERP_COLOR`
/// blend from `colorSecondary` (`1 1 .1 .25`) to `colorMain` (`1 1 1 .75`).
#[must_use]
pub fn charge_bar_color(bar: &ChargeBar) -> [f32; 4] {
    if !bar.ready {
        return [1.0, 0.1, 0.1, 0.5];
    }
    let from = [1.0, 1.0, 0.1, 0.25];
    let to = [1.0, 1.0, 1.0, 0.75];
    let t = bar.fraction.clamp(0.0, 1.0);
    std::array::from_fn(|k| from[k] + (to[k] - from[k]) * t)
}
