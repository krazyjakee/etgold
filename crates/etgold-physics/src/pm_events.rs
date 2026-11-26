//! Predictable player events and per-frame movement feedback from ET:Legacy `bg_pmove.c`:
//! `BG_AddPredictableEventToPlayerstate`, `PM_SetMovementDir`, `PM_FootstepForSurface`,
//! `PM_CrashLand`, `PM_Footsteps` (bob cycle) and `PM_WaterEvents`.
//!
//! Event numbers are the raw `entity_event_t` values from `bg_public.h` (pinned against
//! `etgold_cgame::EntityEvent` by the cgame reference-table tests).

use glam::Vec3;

use crate::clipmap::TraceResult;
use crate::contents::{
    ENTITYNUM_NONE, SURF_CARPET, SURF_GRASS, SURF_GRAVEL, SURF_METAL, SURF_NODAMAGE, SURF_NOSTEPS,
    SURF_ROOF, SURF_SNOW, SURF_SPLASH, SURF_WOOD,
};
use crate::game_profile::GameProfile;
use crate::pmove::{
    Buttons, EntityFlags, GroundState, HOLDBREATHTIME, MAX_PS_EVENTS, PERS_HWEAPON_USE, PmFlags,
    PmoveConfig, PmoveInput, PmoveLocals, PmovePlayerState, STAT_AIRLEFT,
};

/// `EV_NONE`.
pub const EV_NONE: i32 = 0;
/// `EV_FOOTSTEP` (parm = `footstep_t`).
pub const EV_FOOTSTEP: i32 = 1;
/// `EV_FOOTSPLASH`.
pub const EV_FOOTSPLASH: i32 = 9;
/// `EV_SWIM`.
pub const EV_SWIM: i32 = 11;
/// `EV_STEP_4`.
pub const EV_STEP_4: i32 = 12;
/// `EV_STEP_8`.
pub const EV_STEP_8: i32 = 13;
/// `EV_STEP_12`.
pub const EV_STEP_12: i32 = 14;
/// `EV_STEP_16`.
pub const EV_STEP_16: i32 = 15;
/// `EV_FALL_SHORT` (parm = `footstep_t`).
pub const EV_FALL_SHORT: i32 = 16;
/// `EV_FALL_MEDIUM`.
pub const EV_FALL_MEDIUM: i32 = 17;
/// `EV_FALL_FAR`.
pub const EV_FALL_FAR: i32 = 18;
/// `EV_FALL_NDIE`.
pub const EV_FALL_NDIE: i32 = 19;
/// `EV_FALL_DMG_10`.
pub const EV_FALL_DMG_10: i32 = 20;
/// `EV_FALL_DMG_15`.
pub const EV_FALL_DMG_15: i32 = 21;
/// `EV_FALL_DMG_25`.
pub const EV_FALL_DMG_25: i32 = 22;
/// `EV_FALL_DMG_50`.
pub const EV_FALL_DMG_50: i32 = 23;
/// `EV_WATER_TOUCH` (feet enter water).
pub const EV_WATER_TOUCH: i32 = 24;
/// `EV_WATER_LEAVE` (feet leave water).
pub const EV_WATER_LEAVE: i32 = 25;
/// `EV_WATER_UNDER` (head submerged).
pub const EV_WATER_UNDER: i32 = 26;
/// `EV_WATER_CLEAR` (head surfaces; parm 1 = gasp).
pub const EV_WATER_CLEAR: i32 = 27;
/// `EV_NOAMMO`.
pub const EV_NOAMMO: i32 = 31;
/// Vanilla `etmain` `EV_JUMP` (wire 24 there; ET:Legacy dropped it). ETGold's internal
/// numbering is ET:Legacy's, so the event gets a number past ET:Legacy's `EV_MAX_EVENTS`
/// ([`crate::GameProfile::event_from_wire`]); it never goes out on the wire.
pub const EV_JUMP: i32 = 134;
/// Vanilla `etmain` `EV_VENOM` (wire 62 there; ET:Legacy dropped it), internal number like
/// [`EV_JUMP`].
pub const EV_VENOM: i32 = 135;
/// `EV_FILL_CLIP`.
pub const EV_FILL_CLIP: i32 = 34;
/// `EV_WEAP_OVERHEAT`.
pub const EV_WEAP_OVERHEAT: i32 = 36;
/// `EV_CHANGE_WEAPON`.
pub const EV_CHANGE_WEAPON: i32 = 37;
/// `EV_CHANGE_WEAPON_2`.
pub const EV_CHANGE_WEAPON_2: i32 = 38;
/// `EV_FIRE_WEAPON`.
pub const EV_FIRE_WEAPON: i32 = 39;
/// `EV_FIRE_WEAPONB`.
pub const EV_FIRE_WEAPONB: i32 = 40;
/// `EV_FIRE_WEAPON_LASTSHOT`.
pub const EV_FIRE_WEAPON_LASTSHOT: i32 = 41;
/// `EV_NOFIRE_UNDERWATER`.
pub const EV_NOFIRE_UNDERWATER: i32 = 42;
/// `EV_FIRE_WEAPON_MG42`.
pub const EV_FIRE_WEAPON_MG42: i32 = 43;
/// `EV_FIRE_WEAPON_MOUNTEDMG42`.
pub const EV_FIRE_WEAPON_MOUNTEDMG42: i32 = 44;
/// `EV_SPINUP`.
pub const EV_SPINUP: i32 = 84;
/// `EV_FIRE_WEAPON_AAGUN`.
pub const EV_FIRE_WEAPON_AAGUN: i32 = 121;

/// `footstep_t::FOOTSTEP_NORMAL`.
pub const FOOTSTEP_NORMAL: i32 = 0;
/// `FOOTSTEP_METAL`.
pub const FOOTSTEP_METAL: i32 = 1;
/// `FOOTSTEP_WOOD`.
pub const FOOTSTEP_WOOD: i32 = 2;
/// `FOOTSTEP_GRASS`.
pub const FOOTSTEP_GRASS: i32 = 3;
/// `FOOTSTEP_GRAVEL`.
pub const FOOTSTEP_GRAVEL: i32 = 4;
/// `FOOTSTEP_SPLASH`.
pub const FOOTSTEP_SPLASH: i32 = 5;
/// `FOOTSTEP_ROOF`.
pub const FOOTSTEP_ROOF: i32 = 6;
/// `FOOTSTEP_SNOW`.
pub const FOOTSTEP_SNOW: i32 = 7;
/// `FOOTSTEP_CARPET`.
pub const FOOTSTEP_CARPET: i32 = 8;
/// `FOOTSTEP_TOTAL` (silent).
pub const FOOTSTEP_TOTAL: i32 = 9;

/// Append an event to the playerstate ring (`BG_AddPredictableEventToPlayerstate`).
pub fn bg_add_predictable_event(ps: &mut PmovePlayerState, event: i32, parm: i32) {
    let slot = (ps.event_sequence as usize) & (MAX_PS_EVENTS - 1);
    ps.events[slot] = event;
    ps.event_parms[slot] = parm;
    ps.event_sequence = ps.event_sequence.wrapping_add(1);
}

/// Map ground surface flags to a `footstep_t` (`BG_FootstepForSurface`).
#[must_use]
pub const fn footstep_for_surface(surface_flags: u32) -> i32 {
    if surface_flags & SURF_NOSTEPS != 0 {
        FOOTSTEP_TOTAL
    } else if surface_flags & SURF_METAL != 0 {
        FOOTSTEP_METAL
    } else if surface_flags & SURF_WOOD != 0 {
        FOOTSTEP_WOOD
    } else if surface_flags & SURF_GRASS != 0 {
        FOOTSTEP_GRASS
    } else if surface_flags & SURF_GRAVEL != 0 {
        FOOTSTEP_GRAVEL
    } else if surface_flags & SURF_ROOF != 0 {
        FOOTSTEP_ROOF
    } else if surface_flags & SURF_SNOW != 0 {
        FOOTSTEP_SNOW
    } else if surface_flags & SURF_CARPET != 0 {
        FOOTSTEP_CARPET
    } else if surface_flags & SURF_SPLASH != 0 {
        FOOTSTEP_SPLASH
    } else {
        FOOTSTEP_NORMAL
    }
}

/// `AngleNormalize180`.
fn angle_normalize_180(angle: f32) -> f32 {
    let a = (360.0 / 65536.0) * (((angle * (65536.0 / 360.0)) as i32) & 65535) as f32;
    if a > 180.0 { a - 360.0 } else { a }
}

/// `AngleDelta(a, b)`.
fn angle_delta(a: f32, b: f32) -> f32 {
    angle_normalize_180(a - b)
}

/// `vectoangles` yaw of a direction (degrees, `0..360`).
fn vec_yaw(dir: Vec3) -> f32 {
    if dir.y == 0.0 && dir.x == 0.0 {
        return 0.0;
    }
    let mut yaw = if dir.x != 0.0 {
        dir.y.atan2(dir.x).to_degrees()
    } else if dir.y > 0.0 {
        90.0
    } else {
        270.0
    };
    if yaw < 0.0 {
        yaw += 360.0;
    }
    yaw
}

/// Leg yaw relative to the view for strafe animations (`PM_SetMovementDir`).
pub fn pm_set_movement_dir(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    previous_origin: Vec3,
    frametime: f32,
) {
    let moved = ps.origin - previous_origin;
    let speed = moved.length();
    if (input.forward_move != 0 || input.right_move != 0)
        && ps.ground_entity_num != ENTITYNUM_NONE
        && speed != 0.0
        && speed > frametime * 5.0
    {
        let dir_yaw = vec_yaw(moved / speed);
        let mut move_yaw = angle_delta(dir_yaw, ps.view_angles.y) as i32;
        if input.forward_move < 0 {
            move_yaw = angle_normalize_180((move_yaw + 180) as f32) as i32;
        }
        move_yaw = move_yaw.clamp(-75, 75);
        ps.movement_dir = i32::from(move_yaw as i8);
    } else {
        ps.movement_dir = 0;
    }
}

/// Landing impact: fall events, fall-damage knockback timers and bob reset (`PM_CrashLand`).
pub fn pm_crash_land(
    ps: &mut PmovePlayerState,
    _input: &PmoveInput,
    pml: &PmoveLocals,
    ground: &TraceResult,
) {
    // Calculate the exact velocity on landing.
    let dist = ps.origin.z - pml.previous_origin.z;
    let vel = pml.previous_velocity.z;
    let acc = -(ps.gravity as f32);

    let a = acc / 2.0;
    let b = vel;
    let c = -dist;

    let den = b * b - 4.0 * a * c;
    if den < 0.0 {
        return;
    }
    let t = (-b - den.sqrt()) / (2.0 * a);

    let mut delta = vel + t * acc;
    delta = delta * delta * 0.0001;

    // Never take falling damage if completely underwater.
    if ps.water_level == 3 {
        return;
    }
    // Reduce falling damage if there is standing water.
    if ps.water_level == 2 {
        delta *= 0.25;
    }
    if ps.water_level == 1 {
        delta *= 0.5;
    }
    // `ps.gravity == 0` makes the landing-time solve `0 / 0`; a NaN delta must not fall through
    // the `delta < 1` check into the footstep / fall events.
    if delta.is_nan() || delta < 1.0 {
        return;
    }

    if ground.surface_flags & SURF_NODAMAGE == 0 {
        let footstep = footstep_for_surface(ground.surface_flags);
        if delta > 38.75 {
            ps.velocity = Vec3::ZERO;
        }
        let alive = ps.health() > 0;
        let knockback = |ps: &mut PmovePlayerState, time: i32, event: i32| {
            if alive {
                ps.pm_time = time;
                ps.pm_flags.insert(PmFlags::TIME_KNOCKBACK);
                bg_add_predictable_event(ps, event, footstep);
            }
        };
        if delta > 77.0 {
            bg_add_predictable_event(ps, EV_FALL_NDIE, footstep);
        } else if delta > 67.0 {
            knockback(ps, 1000, EV_FALL_DMG_50);
        } else if delta > 58.0 {
            knockback(ps, 250, EV_FALL_DMG_25);
        } else if delta > 48.0 {
            knockback(ps, 1000, EV_FALL_DMG_15);
        } else if delta > 38.75 {
            knockback(ps, 1000, EV_FALL_DMG_10);
        } else if delta > 7.0 {
            bg_add_predictable_event(ps, EV_FALL_SHORT, footstep);
        } else {
            bg_add_predictable_event(ps, EV_FOOTSTEP, footstep);
        }
    }

    // Start footstep cycle over.
    ps.bob_cycle = 0;
    ps.ext.bob_cycle = 0.0;
}

/// Bob cycle and footstep / splash / swim events (`PM_Footsteps`, animation parts omitted).
pub fn pm_footsteps(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    pml: &PmoveLocals,
    ground: &GroundState,
    config: &PmoveConfig,
) {
    if ps.eflags.contains(EntityFlags::DEAD) {
        if ps.pm_flags.contains(PmFlags::FLAILING) {
            if ps.pm_time == 0 {
                ps.pm_flags.remove(PmFlags::FLAILING); // The eagle has landed.
            }
        } else if ps.pm_time == 0
            && !ps.pm_flags.contains(PmFlags::LIMBO)
            && ps.ground_entity_num == ENTITYNUM_NONE
        {
            ps.pm_flags.insert(PmFlags::FLAILING);
        }
        return;
    }

    let xyspeed = ps.velocity.x.hypot(ps.velocity.y);

    if ps.persistant[PERS_HWEAPON_USE] != 0 {
        return;
    }

    // Swimming or in the air: animation only.
    if ps.water_level > 2 || (ps.water_level > 1 && ps.ground_entity_num == ENTITYNUM_NONE) {
        return;
    }
    if ps.ground_entity_num == ENTITYNUM_NONE {
        // The reference only picks ladder / mid-air animations here.
        return;
    }

    // If not trying to move.
    if input.forward_move == 0 && input.right_move == 0 {
        if xyspeed < 5.0 {
            // Start at beginning of cycle again.
            ps.bob_cycle = 0;
            ps.ext.bob_cycle = 0.0;
        }
        return;
    }

    // ET:Legacy only bobs prone once the prone transition (`extendProneTime`) is over; vanilla
    // `etmain` treats every prone frame as prone.
    let prone_settled = ps.eflags.contains(EntityFlags::PRONE)
        && (!config.game.is_legacy()
            || input.server_time - ps.ext.prone_time > ps.ext.extend_prone_time);
    let walking = input.buttons.contains(Buttons::WALKING);
    let (bobmove, footstep) = if prone_settled {
        (0.2_f32, false) // Prone characters bob slower.
    } else if ps.pm_flags.contains(PmFlags::DUCKED) {
        (0.5, false) // Ducked characters bob much faster.
    } else if walking {
        (0.3, false) // Walking bobs slow.
    } else {
        (0.4, true) // Faster speeds bob faster.
    };

    // Check for footstep / splash sounds.
    let old = if config.game.is_legacy() {
        // ET:Legacy: `fmodf` keeps the fractional part the integer `ps->bobCycle` cannot carry.
        let old = ps.bob_cycle as f32 + ps.ext.bob_cycle % 1.0;
        ps.ext.bob_cycle = old + bobmove * pml.msec as f32;
        ps.bob_cycle = ps.ext.bob_cycle as i32;
        if ps.bob_cycle > 255 {
            ps.bob_cycle &= 255;
            ps.ext.bob_cycle = ps.bob_cycle as f32;
        }
        old as i32
    } else {
        // Vanilla `etmain`: `ps->bobCycle = (int)(old + bobmove * pml.msec) & 255`, dropping
        // the fraction every slice.
        let old = ps.bob_cycle;
        ps.bob_cycle = (old as f32 + bobmove * pml.msec as f32) as i32 & 255;
        ps.ext.bob_cycle = ps.bob_cycle as f32;
        old
    };

    // If we just crossed a cycle boundary, play an appropriate footstep event.
    if ((old + 64) ^ (ps.bob_cycle + 64)) & 128 != 0 {
        match ps.water_level {
            0 => {
                // On ground will only play sounds if running.
                if footstep && !config.no_footsteps {
                    let surface = footstep_for_surface(ground.trace.surface_flags);
                    bg_add_predictable_event(ps, EV_FOOTSTEP, surface);
                }
            }
            1 => bg_add_predictable_event(ps, EV_FOOTSPLASH, 0), // Splashing.
            2 => bg_add_predictable_event(ps, EV_SWIM, 0),       // Wading / swimming at surface.
            _ => {} // No sound when completely underwater.
        }
    }
}

/// Generate water transition events (`PM_WaterEvents`). ET:Legacy keeps the breath left in
/// `stats[STAT_AIRLEFT]`; vanilla `etmain` has no such stat, so it lives in
/// [`crate::PmoveExt::air_left`] there (mirrored into the internal `stats[STAT_AIRLEFT]` slot).
pub fn pm_water_events(ps: &mut PmovePlayerState, pml: &PmoveLocals, game: GameProfile) {
    let prev = pml.previous_waterlevel;
    let now = ps.water_level;

    // If just entered a water volume, play a sound.
    if prev == 0 && now != 0 {
        bg_add_predictable_event(ps, EV_WATER_TOUCH, 0);
    }
    // If just completely exited a water volume, play a sound.
    if prev != 0 && now == 0 {
        bg_add_predictable_event(ps, EV_WATER_LEAVE, 0);
    }
    // Check for head just going under water.
    if prev != 3 && now == 3 {
        bg_add_predictable_event(ps, EV_WATER_UNDER, 0);
    }
    // Check for head just coming out of water.
    let legacy = game.is_legacy();
    let air_left = if legacy {
        ps.stats[STAT_AIRLEFT]
    } else {
        ps.ext.air_left
    };
    let new_air_left = if prev == 3 && now != 3 {
        let gasp = i32::from(air_left < 6000);
        bg_add_predictable_event(ps, EV_WATER_CLEAR, gasp);
        HOLDBREATHTIME
    } else if prev == 3 && now == 3 {
        // Holding breath.
        (air_left - pml.msec).max(0)
    } else {
        air_left
    };
    if legacy {
        ps.stats[STAT_AIRLEFT] = new_air_left;
    } else {
        ps.ext.air_left = new_air_left;
        // Publish the predicted breath in the internal stat slot (the snapshot only carries a
        // full one) for the breath bar and the underwater checks.
        ps.stats[STAT_AIRLEFT] = new_air_left;
    }
}
