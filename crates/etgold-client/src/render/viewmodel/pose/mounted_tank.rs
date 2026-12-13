//! First-person mounted tank MG (`EF_MOUNTEDTANK` / Native gunner) visibility, model selection,
//! recoil sway, and barrel overheat tint helpers.

use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_MOUNTEDTANK, EF_ZOOMING, PM_DEAD, PM_INTERMISSION};
use etgold_cgame::weapons::WeaponId;

use super::super::assets::TEAM_ALLIES;
use super::ViewModelHideInput;
use crate::render::characters::EF_DEAD;
use crate::render::weapons::EjectBrassFunc;

/// Axis mounted tank / mobile MG42 muzzle flash / weapon defaults.
const WP_MOBILE_MG42: i32 = WeaponId::MobileMg42.as_i32();
const WP_MOBILE_MG42_SET: i32 = WeaponId::MobileMg42Set.as_i32();
/// Allied mounted tank / mobile Browning muzzle flash / weapon defaults.
const WP_MOBILE_BROWNING: i32 = WeaponId::MobileBrowning.as_i32();
const WP_MOBILE_BROWNING_SET: i32 = WeaponId::MobileBrowningSet.as_i32();
/// Tank `script_mover` `entityState_t::density` bit selecting the Allied Browning 30cal.
const TANK_BROWNING_DENSITY_BIT: i32 = 8;
/// Recoil kick decay window (ms) for the mounted tank MG.
const MOUNTED_TANK_MG_RECOIL_MS: i32 = 85;
/// Base view-space offset (`x` forward, `y` left, `z` up) of the first-person mounted tank MG
/// (`CG_AddViewWeapon`, `cg_weapons.c:2884-2895`: `gunoff[0] = 20`, `-10 * viewaxis[1]`,
/// `-8 * viewaxis[2]`).
pub(in super::super) const MOUNTED_TANK_MG_OFFSET: glam::Vec3 = glam::Vec3::new(20.0, -10.0, -8.0);

/// Whether the first-person mounted tank MG (`EF_MOUNTEDTANK`) should be rendered this frame
/// (`CG_AddViewWeapon` / `CG_DrawMountedMG`).
#[must_use]
pub(in super::super) fn mounted_tank_viewmodel_visible(i: &ViewModelHideInput) -> bool {
    i.has_update
        && !i.third_person
        && !i.scoped
        && !i.binoculars
        && !i.spectator_or_limbo()
        && i.pm_type != PM_INTERMISSION
        && i.pm_type != PM_DEAD
        && i.e_flags & (EF_DEAD | EF_ZOOMING) == 0
        && (i.e_flags & EF_MOUNTEDTANK != 0 || i.native_gunner)
        && i.draw_gun != 0
}

/// First-person brass ejection configuration for a mounted tank MG: defaults to
/// [`EjectBrassFunc::MachineGun`] when the weapon file does not specify one.
#[must_use]
pub(in super::super) fn mounted_tank_mg_brass(
    file: &etgold_models::WeaponFile,
) -> (EjectBrassFunc, glam::Vec3) {
    let func = EjectBrassFunc::parse(file.eject_brass_func.as_deref())
        .unwrap_or(EjectBrassFunc::MachineGun);
    let offset = file
        .first_person
        .eject_brass_offset
        .map_or(glam::Vec3::ZERO, glam::Vec3::from);
    (func, offset)
}

/// `.weap` defaults (muzzle flash, brass) of the first-person mounted tank gun.
pub(in super::super) const fn mounted_tank_weapon(browning: bool) -> i32 {
    if browning {
        WP_MOBILE_BROWNING
    } else {
        WP_MOBILE_MG42
    }
}

/// Whether the tank mounted by the local gunner carries an Allied Browning 30cal rather than an
/// Axis MG42 (`tank->currentState.density & 8`, falling back to the gunner's team).
#[must_use]
pub fn mounted_tank_uses_browning(tank_density: Option<i32>, team: i32) -> bool {
    match tank_density {
        Some(d) => (d & TANK_BROWNING_DENSITY_BIT) != 0,
        None => team == TEAM_ALLIES,
    }
}

/// Ordered VFS `.md3`/`.mdc` model candidates for the first-person mounted tank MG: ET:Legacy
/// `cgs.media.hMountedFPBrowning` (`models/multiplayer/browning/tankmounted.md3`) /
/// `hMountedFPMG42` (`models/multiplayer/mg42/v_mg42.md3`, `cg_main.c:1496-1497`) first, then
/// clean fallbacks when a pack lacks them.
#[must_use]
pub(in super::super) const fn mounted_tank_mg_model_candidates(
    browning: bool,
) -> &'static [&'static str] {
    if browning {
        &[
            "models/multiplayer/browning/tankmounted.md3",
            "models/weapons2/browning/v_brown30cal.md3",
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/tanks_sd/mg42.md3",
        ]
    } else {
        &[
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/tanks_sd/mg42.md3",
            "models/mapobjects/weapons_sd/mg42_b.md3",
        ]
    }
}

/// Whether a handheld/bipod weapon exhibits glowing barrel heat from `ps->curWeapHeat`
/// (`WP_MOBILE_MG42*` and `WP_MOBILE_BROWNING*`).
#[must_use]
pub(in super::super) const fn has_barrel_heat_glow(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MOBILE_MG42 | WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET
    )
}

/// Normalized barrel overheat glow (`0.0..=1.0`) from `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub(in super::super) fn barrel_heat_glow(heat_raw: i32) -> f32 {
    let heat = (heat_raw.clamp(0, 255) as f32) / 255.0;
    ((heat - 0.35) / 0.65).clamp(0.0, 1.0).powi(2)
}

/// First-person mounted tank MG `(offset, sway_deg, heat_glow)` driven by firing recoil and
/// `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub(in super::super) fn mounted_tank_mg_motion(
    now_ms: i32,
    fired_ms: Option<i32>,
    firing: bool,
    heat_raw: i32,
) -> (glam::Vec3, glam::Vec3, f32) {
    let recoil_frac = fired_ms
        .map(|t| now_ms.wrapping_sub(t))
        .filter(|&dt| (0..MOUNTED_TANK_MG_RECOIL_MS).contains(&dt))
        .map_or(0.0, |dt| {
            1.0 - (dt as f32 / MOUNTED_TANK_MG_RECOIL_MS as f32)
        });
    let kick = if firing {
        recoil_frac.max(0.45)
    } else {
        recoil_frac
    };
    let heat = (heat_raw.clamp(0, 255) as f32) / 255.0;
    let heat_glow = barrel_heat_glow(heat_raw);
    let (jitter_pitch, jitter_roll) = if kick > 0.05 {
        let phase = (now_ms.wrapping_mul(3137)).rem_euclid(1000) as f32 / 500.0 - 1.0;
        let phase2 = (now_ms.wrapping_mul(6271)).rem_euclid(1000) as f32 / 500.0 - 1.0;
        let amp = (0.45 + 0.35 * heat) * kick;
        (-0.6 * kick + phase * amp, phase2 * amp)
    } else {
        (0.0, 0.0)
    };
    let offset = MOUNTED_TANK_MG_OFFSET + glam::Vec3::new(-2.2 * kick, 0.0, 0.35 * kick);
    let sway = glam::Vec3::new(jitter_pitch, 0.0, jitter_roll);
    (offset, sway, heat_glow)
}

/// Shifts a lightgrid-only viewmodel albedo tint toward glowing red-orange as the mounted tank
/// barrel heats up (unlit viewmodel materials output `base_color` rather than `emissive`).
pub(in super::super) fn heated_base_color(base: Color, heat_glow: f32) -> Color {
    if heat_glow <= 0.001 {
        return base;
    }
    let c = base.to_srgba();
    Color::srgba(
        (c.red + heat_glow * 0.95).min(2.0),
        (c.green * (1.0 - 0.35 * heat_glow) + heat_glow * 0.18).max(0.0),
        (c.blue * (1.0 - 0.65 * heat_glow)).max(0.0),
        c.alpha,
    )
}
