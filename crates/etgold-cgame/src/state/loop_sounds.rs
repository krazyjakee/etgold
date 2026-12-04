//! Entity loop sounds (`CG_EntityEffects` / `CG_AddSoundWeapon` in `cg_ents.c` / `cg_weapons.c`).

use etgold_physics::weapon::WEAPON_TYPE_RIFLENADE;
use etgold_physics::{EntityFlags, weapon_has_type};

use crate::bg_public::{ET_FLAMEBARREL, ET_MISSILE, ET_MOVER, ET_RAMJET, ET_SPEAKER};
use crate::interp::{InterpolatedEntity, SOLID_BMODEL};
use crate::weapons::{WeaponAssetTable, WeaponId};

/// Loop slot of the listener's underwater ambience (`ENTITYNUM_NONE`: no real entity).
pub(super) const UNDERWATER_LOOP_ENTITY: i32 = 1023;

#[inline]
pub(super) fn push_unique_entity(list: &mut Vec<i32>, entity_num: i32) {
    if !list.contains(&entity_num) {
        list.push(entity_num);
    }
}

/// `CG_AddSoundWeapon` (`cg_weapons.c:3064`): `.weap` `firingSound` while `EF_FIRING`, else
/// `readySound` for a living player holding `weapon_id`.
pub(super) fn held_weapon_loop_sound(
    weapon_assets: &WeaponAssetTable,
    weapon_id: i32,
    e_flags: i32,
) -> Option<&str> {
    let flags = EntityFlags::from_bits_truncate(e_flags as u32);
    if flags.contains(EntityFlags::DEAD) {
        return None;
    }
    let weapon = WeaponId::from_i32(weapon_id)?;
    if flags.contains(EntityFlags::FIRING)
        && let Some(firing) = weapon_assets.firing_sound(weapon).filter(|s| !s.is_empty())
    {
        return Some(firing);
    }
    weapon_assets.ready_sound(weapon).filter(|s| !s.is_empty())
}

/// `CG_Missile` (`cg_ents.c:1280`): `.weap` `missileSound` for an airborne projectile, applying
/// the rifle-grenade flight-time gate (`effect1Time == 0 && flytime > 300 ms`).
pub(super) fn missile_loop_sound<'a>(
    weapon_assets: &'a WeaponAssetTable,
    ent: &InterpolatedEntity,
    time: i32,
) -> Option<(&'a str, f32)> {
    if !matches!(ent.e_type, ET_MISSILE | ET_FLAMEBARREL | ET_RAMJET) {
        return None;
    }
    let weapon = WeaponId::from_i32(ent.weapon)?;
    let sound = weapon_assets
        .missile_sound(weapon)
        .filter(|s| !s.is_empty())?;
    if weapon_has_type(ent.weapon, WEAPON_TYPE_RIFLENADE) {
        if ent.state.effect1_time != 0 {
            return None;
        }
        let flytime = time.wrapping_sub(ent.state.pos.tr_time);
        if flytime <= 300 {
            return None;
        }
        let volume = if flytime > 375 {
            1.0
        } else {
            ((flytime - 300) as f32 / 75.0).clamp(0.05, 1.0)
        };
        Some((sound, volume))
    } else {
        Some((sound, 1.0))
    }
}

/// `CG_EntityEffects` loop sound volume / range: speakers (`trap_S_AddRealLoopingSound` with
/// `dmgFlags` range, else `DEFAULT_SPEAKER_RANGE`), movers and brush models use `onFireStart`
/// as the volume, everything else `DEFAULT_SPEAKER_VOLUME` (255). An unset `onFireStart` plays
/// at full volume.
pub(super) fn loop_sound_volume_range(ent: &InterpolatedEntity) -> (f32, f32) {
    let es = &ent.state;
    let custom_volume =
        ent.e_type == ET_SPEAKER || ent.e_type == ET_MOVER || es.solid == SOLID_BMODEL;
    let volume = if custom_volume && es.on_fire_start > 0 {
        (es.on_fire_start as f32 / 255.0).min(1.0)
    } else {
        1.0
    };
    let range = if ent.e_type == ET_SPEAKER && es.dmg_flags > 0 {
        es.dmg_flags as f32
    } else {
        crate::engine_api::SOUND_RANGE_DEFAULT
    };
    (volume, range)
}

/// `crandom()`: uniform `-1.0..1.0` (xorshift32).
pub(super) fn crandom(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 23) as f32 - 1.0
}
