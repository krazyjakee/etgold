//! Entity loop sounds (`CG_EntityEffects` / `CG_AddSoundWeapon` in `cg_ents.c` / `cg_weapons.c`).

use etgold_net::{MAX_GENTITIES, NATIVE_MAX_GENTITIES};
use etgold_physics::contents::MASK_WATER;
use etgold_physics::weapon::WEAPON_TYPE_RIFLENADE;
use etgold_physics::{ClipMap, EntityFlags, weapon_entry, weapon_has_type};
use glam::Vec3;

use crate::bg_public::{
    ET_CORPSE, ET_FLAMEBARREL, ET_MISSILE, ET_MOVER, ET_PLAYER, ET_RAMJET, ET_SPEAKER,
    PW_INVULNERABLE,
};
use crate::interp::{InterpolatedEntity, SOLID_BMODEL};
use crate::weapons::{WeaponAssetTable, WeaponId};

/// `cgs.media.flameBlowSound`: pilot hiss / sway-modulated blow whoosh (`cg_flamethrower.c`).
pub(super) const FLAME_PILOT_SOUND: &str = "sound/weapons/flamethrower/flame_pilot.wav";
/// `cgs.media.flameStreamSound`: roaring pressurized flamethrower stream (`cg_flamethrower.c`).
pub(super) const FLAME_STREAM_SOUND: &str = "sound/weapons/flamethrower/flame_fire.wav";
/// `cgs.media.flameSound`: crackling fire along the flame stream & burning bodies.
pub(super) const FLAME_BURN_SOUND: &str = "sound/weapons/flamethrower/flame_burn.wav";
/// `MIN_BLOW_VOLUME / 255.0` (`cg_flamethrower.c:1345`): quiet idle pilot hiss volume.
pub(super) const FLAME_MIN_BLOW_VOLUME: f32 = 30.0 / 255.0;
/// Base `flame_pilot.wav` blow volume while actively firing (swaying boosts it toward `1.0`).
const FLAME_FIRE_BLOW_BASE_VOLUME: f32 = 0.25;
/// Burning stream crackle volume (`cg_flamethrower.c:1385` summed chunk volume).
const FLAME_STREAM_BURN_VOLUME: f32 = 0.35;
/// Burning player/corpse crackle volume (`cg_ents.c:293`: `0.3 * DEFAULT_SPEAKER_VOLUME`).
const BODY_BURN_VOLUME: f32 = 0.30;
/// Local player burn duration (`cg_players.c:62`: `onFireStart + 2000`).
pub(super) const LOCAL_ON_FIRE_DURATION_MS: i32 = 2000;

/// Loop slot of the listener's underwater ambience (`ENTITYNUM_NONE`: no real entity).
pub(super) const UNDERWATER_LOOP_ENTITY: i32 = 1023;

/// Per-frame entity deduplication and stale-loop tracker backed by a generation-stamped dense
/// slot table (`0..NATIVE_MAX_GENTITIES`) for `O(1)` mark and membership checks.
#[derive(Debug, Clone, Default)]
pub(super) struct LoopingEntityTracker {
    /// Entities that emitted a looping sound on the previous frame.
    active: Vec<i32>,
    /// Entities that emitted a looping sound on the current frame.
    frame: Vec<i32>,
    /// Generation stamp per entity slot (`0..NATIVE_MAX_GENTITIES`).
    seen_gen: Vec<u32>,
    /// Fallback list for out-of-range entity numbers (`< 0` or `>= NATIVE_MAX_GENTITIES`).
    frame_extra: Vec<i32>,
    /// Active frame generation (`0` means empty / cleared).
    generation: u32,
}

impl LoopingEntityTracker {
    /// Start recording looping entities for the current frame.
    pub(super) fn begin_frame(&mut self) {
        self.frame.clear();
        self.frame_extra.clear();
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.seen_gen.fill(0);
            self.generation = 1;
        }
    }

    /// Record `entity_num` as emitting a looping sound this frame (`O(1)` deduplication).
    #[inline]
    pub(super) fn mark(&mut self, entity_num: i32) {
        if let Ok(idx) = usize::try_from(entity_num)
            && idx < NATIVE_MAX_GENTITIES
        {
            if idx >= self.seen_gen.len() {
                let new_len = if idx < MAX_GENTITIES {
                    MAX_GENTITIES
                } else {
                    NATIVE_MAX_GENTITIES
                };
                self.seen_gen.resize(new_len, 0);
            }
            if self.seen_gen[idx] != self.generation {
                self.seen_gen[idx] = self.generation;
                self.frame.push(entity_num);
            }
        } else if !self.frame_extra.contains(&entity_num) {
            self.frame_extra.push(entity_num);
            self.frame.push(entity_num);
        }
    }

    /// Returns `true` if `entity_num` was marked during the current frame (`O(1)`).
    #[inline]
    fn contains_in_frame(&self, entity_num: i32) -> bool {
        if self.generation == 0 {
            return false;
        }
        if let Ok(idx) = usize::try_from(entity_num)
            && idx < NATIVE_MAX_GENTITIES
        {
            self.seen_gen.get(idx).copied() == Some(self.generation)
        } else {
            self.frame_extra.contains(&entity_num)
        }
    }

    /// Notify `on_stale` for every entity that looped last frame but not this frame, then
    /// advance the active set to this frame's looping entities.
    pub(super) fn finish_frame(&mut self, mut on_stale: impl FnMut(i32)) {
        for &stale_entity_num in &self.active {
            if !self.contains_in_frame(stale_entity_num) {
                on_stale(stale_entity_num);
            }
        }
        std::mem::swap(&mut self.active, &mut self.frame);
    }

    /// Clear all tracked looping entity state (preserving backing allocations).
    pub(super) fn clear(&mut self) {
        self.active.clear();
        self.frame.clear();
        self.frame_extra.clear();
        self.seen_gen.fill(0);
        self.generation = 0;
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

/// Forward unit vector from id Tech 3 Euler `(pitch, yaw, roll)` degrees (Z-up).
#[inline]
pub(super) fn angles_forward(angles_deg: Vec3) -> Vec3 {
    let (pitch, yaw) = (angles_deg.x.to_radians(), angles_deg.y.to_radians());
    Vec3::new(
        pitch.cos() * yaw.cos(),
        pitch.cos() * yaw.sin(),
        -pitch.sin(),
    )
}

/// Nozzle Z offset above player origin (`cg_weapons.c`: standing / crouched / prone).
#[inline]
fn flamethrower_nozzle_z(flags: EntityFlags) -> f32 {
    if flags.contains(EntityFlags::PRONE) {
        8.0
    } else if flags.contains(EntityFlags::CROUCHING) {
        16.0
    } else {
        40.0
    }
}

/// `CG_UpdateFlamethrowerSounds` (`cg_flamethrower.c:1350-1391`, `cg_weapons.c:2603-2664`):
/// authentic W:ET flamethrower looping audio (`flame_pilot.wav`, `flame_fire.wav`,
/// `flame_burn.wav`), since stock `weapons/flamethrower.weap` defines neither `readySound` nor
/// `firingSound`.
///
/// Appends `(sound_path, origin, volume)` entries into `out` and updates `blow_state` when firing
/// so sweeping the nozzle swells `flame_pilot.wav` just like `cg_flamethrower.c:895-906`.
#[allow(clippy::too_many_arguments)]
pub(super) fn flamethrower_loop_sounds(
    weapon_id: i32,
    e_flags: i32,
    origin: Vec3,
    angles_deg: Vec3,
    flame_loaded: Option<bool>,
    clipmap: &ClipMap,
    frametime_ms: i32,
    blow_state: Option<&mut (Vec3, f32)>,
    out: &mut Vec<(&'static str, Vec3, f32)>,
) -> bool {
    if weapon_id != WeaponId::Flamethrower.as_i32() {
        return false;
    }
    let flags = EntityFlags::from_bits_truncate(e_flags as u32);
    let blocked = EntityFlags::DEAD
        | EntityFlags::ZOOMING
        | EntityFlags::MG42_ACTIVE
        | EntityFlags::AAGUN_ACTIVE
        | EntityFlags::MOUNTEDTANK
        | EntityFlags::PRONE_MOVING;
    if flags.intersects(blocked) {
        return false;
    }
    let forward = angles_forward(angles_deg);
    let nozzle = origin + Vec3::Z * flamethrower_nozzle_z(flags) + forward * 16.0;
    if clipmap.point_contents(nozzle, 0) & MASK_WATER != 0 {
        return false;
    }
    if flags.contains(EntityFlags::FIRING) {
        let blow_volume = if let Some((prev_fwd, prev_blow)) = blow_state {
            let dt = (frametime_ms.clamp(0, 250) as f32) * 0.001;
            let turn = (1.0 - prev_fwd.dot(forward)).clamp(0.0, 1.0);
            let decayed = *prev_blow * (-dt * 6.0).exp();
            let next = (decayed + turn * 28.0).clamp(FLAME_FIRE_BLOW_BASE_VOLUME, 1.0);
            *prev_fwd = forward;
            *prev_blow = next;
            next
        } else {
            FLAME_FIRE_BLOW_BASE_VOLUME
        };
        out.push((FLAME_PILOT_SOUND, nozzle, blow_volume));
        out.push((FLAME_STREAM_SOUND, nozzle, 1.0));
        out.push((
            FLAME_BURN_SOUND,
            nozzle + forward * 160.0,
            FLAME_STREAM_BURN_VOLUME,
        ));
        true
    } else if flame_loaded.unwrap_or(true) {
        out.push((FLAME_PILOT_SOUND, nozzle, FLAME_MIN_BLOW_VOLUME));
        false
    } else {
        false
    }
}

/// Returns `true` when the local player's flamethrower clip has fuel remaining
/// (`cg_weapons.c:2653`: `ps->ammoclip[ammoIndex] > 0`).
#[inline]
pub(super) fn local_flamethrower_loaded(ps: &etgold_net::PlayerState) -> bool {
    let idx = weapon_entry(WeaponId::Flamethrower.as_i32()).ammo_index as usize;
    ps.ammoclip.get(idx).is_some_and(|&clip| clip > 0)
}

/// `CG_EntOnFire` looping sounds (`cg_ents.c:288-294`): crackling `flame_burn.wav` plus
/// movement-modulated `flame_pilot.wav` on burning players and corpses.
#[allow(clippy::too_many_arguments)]
pub(super) fn burning_entity_loop_sounds(
    e_type: i32,
    on_fire_start: i32,
    on_fire_end: i32,
    invulnerable: bool,
    origin: Vec3,
    velocity: Vec3,
    time: i32,
    out: &mut Vec<(&'static str, Vec3, f32)>,
) {
    if !matches!(e_type, ET_PLAYER | ET_CORPSE)
        || invulnerable
        || on_fire_start == 0
        || on_fire_start >= time
        || time >= on_fire_end
    {
        return;
    }
    out.push((FLAME_BURN_SOUND, origin, BODY_BURN_VOLUME));
    let horiz_speed = velocity.truncate().length();
    if horiz_speed > 24.0 {
        let blow_vol = (horiz_speed / 240.0).clamp(0.15, 0.85);
        out.push((FLAME_PILOT_SOUND, origin, blow_vol));
    }
}

/// `CG_EntOnFire` invulnerability check for an [`EntityState`](etgold_net::EntityState).
#[inline]
pub(super) const fn entity_is_invulnerable(powerups: i32) -> bool {
    (powerups & (1 << PW_INVULNERABLE)) != 0
}

/// `CG_RenderSmokeGrenadeSmoke` (`cg_effects.c:895-896, 1112-1138`): Covert Ops smoke canister
/// start/final radius thresholds for the continuous `overheatSound` (`gren_smoke.wav`) hiss loop.
const SMOKEBOMB_STARTRADIUS: i32 = 16;
const SMOKEBOMB_FINALRADIUS: f32 = 640.0;

/// `CG_RenderSmokeGrenadeSmoke` (`cg_effects.c:1112-1138`): continuous hissing loop
/// (`overheatSound`, stock `sound/weapons/grenade/gren_smoke.wav`) for an active Covert Ops
/// `WP_SMOKE_BOMB` canister (`effect1Time > SMOKEBOMB_STARTRADIUS`), scaled by cloud radius.
pub(super) fn smoke_bomb_loop_sound<'a>(
    weapon_assets: &'a WeaponAssetTable,
    ent: &InterpolatedEntity,
) -> Option<(&'a str, f32)> {
    if ent.e_type != ET_MISSILE
        || ent.weapon != WeaponId::SmokeGrenade.as_i32()
        || ent.state.effect1_time <= SMOKEBOMB_STARTRADIUS
    {
        return None;
    }
    let sound = weapon_assets
        .overheat_sound(WeaponId::SmokeGrenade)
        .filter(|s| !s.is_empty())?;
    let frac = (ent.state.effect1_time as f32 / SMOKEBOMB_FINALRADIUS).clamp(0.0, 1.0);
    let volume =
        (SMOKEBOMB_STARTRADIUS as f32 + frac * (100.0 - SMOKEBOMB_STARTRADIUS as f32)) / 255.0;
    Some((sound, volume))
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
