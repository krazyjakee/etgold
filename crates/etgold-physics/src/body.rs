//! Prone / dead body-part collision (`PM_TraceLegs`, `PM_TraceHead`, `PM_TraceAllParts`),
//! `PM_CheckProne` and `PM_CorrectAllSolid` from ET:Legacy `bg_pmove.c` and `bg_misc.c`.
//!
//! A prone (or dead) player is three boxes: the regular body box, a legs box 32 units behind
//! the view yaw and a head box 24 units ahead of it (mirrored when dead). All movement traces go
//! through [`pm_trace_all`], so crawling backwards into a wall stops when the *legs* touch it.

use glam::Vec3;

use crate::clipmap::TraceResult;
use crate::contents::{CONTENTS_BODY, CONTENTS_CORPSE, ENTITYNUM_NONE};
use crate::pmove::{
    DT_BACK, DT_FORWARD, EntityFlags, ForcedWeaponSelect, PM_JUMP_DELAY, PRONEDELAY_JUMP,
    PRONEDELAY_TOGGLE, PRONE_JUMP_DELAY_TIME, PmFlags, PmType, PmoveConfig, PmoveInput,
    PmoveLocals, PmovePlayerState, PmoveWorld,
};
use crate::slide::{DEAD_SQUARE_MAXS, pm_step_slide_move};
use crate::weapon::{
    AIMSPREAD_MAXSPREAD, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_PANZER,
    WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, pm_begin_weapon_change, weapon_entry,
    weapon_has_all_types, weapon_has_type,
};
use crate::wet_move::{CROUCH_MAXS, PRONE_MAXS, PRONE_VIEWHEIGHT, STAND_MINS};

/// Prone legs box minimum (`playerlegsProneMins`).
pub const PLAYER_LEGS_PRONE_MINS: Vec3 = Vec3::new(-13.5, -13.5, -24.0);
/// Prone legs box maximum (`playerlegsProneMaxs`).
pub const PLAYER_LEGS_PRONE_MAXS: Vec3 = Vec3::new(13.5, 13.5, -14.4);
/// Prone head box minimum (`playerHeadProneMins`).
pub const PLAYER_HEAD_PRONE_MINS: Vec3 = Vec3::new(-6.0, -6.0, -12.0);
/// Prone head box maximum (`playerHeadProneMaxs`).
pub const PLAYER_HEAD_PRONE_MAXS: Vec3 = Vec3::new(6.0, 6.0, 0.0);

/// Step height used by the legs/head step-up retries (`STEPSIZE`).
const STEPSIZE: f32 = 18.0;

#[inline]
fn flat_forward(view_angles: Vec3) -> Vec3 {
    // `angle = DEG2RAD(yaw)` = `(float)((yaw * M_PI) / 180.0)`; `cos` / `sin` in double.
    let angle = f64::from((f64::from(view_angles.y * std::f32::consts::PI) / 180.0) as f32);
    Vec3::new(angle.cos() as f32, angle.sin() as f32, 0.0)
}

/// Offset of the head box from the origin (`BG_HeadCollisionBoxOffset`).
#[must_use]
pub fn head_collision_box_offset(view_angles: Vec3, eflags: EntityFlags) -> Vec3 {
    let scale = if eflags.contains(EntityFlags::DEAD) {
        -24.0
    } else {
        24.0
    };
    flat_forward(view_angles) * scale
}

/// Offset of the legs box from the origin (`BG_LegsCollisionBoxOffset`).
#[must_use]
pub fn legs_collision_box_offset(view_angles: Vec3, eflags: EntityFlags) -> Vec3 {
    let scale = if eflags.contains(EntityFlags::DEAD) {
        32.0
    } else {
        -32.0
    };
    flat_forward(view_angles) * scale
}

/// Trace the legs box and retry one step higher when it clips sooner than the body
/// (`PM_TraceLegs`). `legs_offset` receives the legs step offset (`proneLegsOffset`).
#[allow(clippy::too_many_arguments)]
pub fn pm_trace_legs<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    start: Vec3,
    end: Vec3,
    body: Option<&TraceResult>,
    view_angles: Vec3,
    trace_mask: u32,
    mut legs_offset: Option<&mut f32>,
) -> TraceResult {
    // Don't let players block legs.
    let mask = trace_mask & !(CONTENTS_BODY | CONTENTS_CORPSE);
    if let Some(o) = legs_offset.as_deref_mut() {
        *o = 0.0;
    }

    let ofs = legs_collision_box_offset(view_angles, ps.eflags);
    let mut org = start + ofs;
    let mut point = end + ofs;
    let mut trace = world.trace(
        org,
        point,
        PLAYER_LEGS_PRONE_MINS,
        PLAYER_LEGS_PRONE_MAXS,
        mask,
    );

    // If our legs start in solid while dead, just ignore them to avoid getting stuck.
    if ps.eflags.contains(EntityFlags::DEAD) && (trace.all_solid || trace.start_solid) {
        ps.ext.dead_in_solid = true;
        return trace;
    }

    if body.is_none_or(|b| trace.fraction < b.fraction) || trace.all_solid {
        // Legs are clipping sooner than body; see if our legs can step up.
        point.z += STEPSIZE;
        org.z += STEPSIZE;
        let step = world.trace(
            org,
            point,
            PLAYER_LEGS_PRONE_MINS,
            PLAYER_LEGS_PRONE_MAXS,
            mask,
        );
        if !step.all_solid && !step.start_solid && step.fraction > trace.fraction {
            // The step trace did better -- use it instead.
            trace = step;
            if let Some(o) = legs_offset {
                *o = ofs.z;
                org = step.end_pos;
                point = step.end_pos;
                point.z -= STEPSIZE;
                org.z -= STEPSIZE;
                let settle = world.trace(
                    org,
                    point,
                    PLAYER_LEGS_PRONE_MINS,
                    PLAYER_LEGS_PRONE_MAXS,
                    mask,
                );
                if !settle.all_solid {
                    *o = ofs.z - (org.z - settle.end_pos.z);
                }
            }
        }
    }

    trace
}

/// Trace the head box and retry one step higher when it clips sooner than the body
/// (`PM_TraceHead`).
pub fn pm_trace_head<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    start: Vec3,
    end: Vec3,
    body: Option<&TraceResult>,
    view_angles: Vec3,
    trace_mask: u32,
) -> TraceResult {
    // Don't let players block head.
    let mask = trace_mask & !(CONTENTS_BODY | CONTENTS_CORPSE);

    let ofs = head_collision_box_offset(view_angles, ps.eflags);
    let mut org = start + ofs;
    let mut point = end + ofs;
    let mut trace = world.trace(
        org,
        point,
        PLAYER_HEAD_PRONE_MINS,
        PLAYER_HEAD_PRONE_MAXS,
        mask,
    );

    // If our head starts in solid while dead, just ignore it to avoid getting stuck.
    if ps.eflags.contains(EntityFlags::DEAD) && (trace.all_solid || trace.start_solid) {
        ps.ext.dead_in_solid = true;
        return trace;
    }

    if body.is_none_or(|b| trace.fraction < b.fraction) || trace.all_solid {
        point.z += STEPSIZE;
        org.z += STEPSIZE;
        let step = world.trace(
            org,
            point,
            PLAYER_HEAD_PRONE_MINS,
            PLAYER_HEAD_PRONE_MAXS,
            mask,
        );
        if !step.all_solid && !step.start_solid && step.fraction > trace.fraction {
            trace = step;
        }
    }

    trace
}

/// Trace body, legs, and head and return the worst result (`PM_TraceAllParts`).
pub fn pm_trace_all_parts<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    start: Vec3,
    end: Vec3,
    trace_mask: u32,
    legs_offset: Option<&mut f32>,
) -> TraceResult {
    // If dead, body trace with a square bbox so wounded players don't clip into solids.
    let maxs = if ps.eflags.contains(EntityFlags::DEAD) {
        DEAD_SQUARE_MAXS
    } else {
        ps.maxs
    };
    let mut trace = world.trace(start, end, ps.mins, maxs, trace_mask);

    if ps.eflags.intersects(EntityFlags::PRONE | EntityFlags::DEAD) {
        // Ignore head and legs completely if we're dead and either is stuck in solid.
        if ps.ext.dead_in_solid {
            return trace;
        }

        let view_angles = ps.view_angles;
        let mut adjust = false;

        let legs = pm_trace_legs(
            ps,
            world,
            start,
            end,
            Some(&trace),
            view_angles,
            trace_mask,
            legs_offset,
        );
        if legs.fraction < trace.fraction || legs.start_solid || legs.all_solid {
            trace = legs;
            adjust = true;
        }

        let head = pm_trace_head(ps, world, start, end, Some(&trace), view_angles, trace_mask);
        if head.fraction < trace.fraction || head.start_solid || head.all_solid {
            trace = head;
            adjust = true;
        }

        if adjust {
            trace.end_pos = start + (end - start) * trace.fraction;
        }
    }

    trace
}

/// `PM_TraceAll`: [`pm_trace_all_parts`] without the legs offset output.
pub fn pm_trace_all<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    start: Vec3,
    end: Vec3,
    trace_mask: u32,
) -> TraceResult {
    pm_trace_all_parts(ps, world, start, end, trace_mask, None)
}

/// Probe the 26 unit-offset neighbours of an all-solid origin for free space and, when found,
/// redo the ground trace (`PM_CorrectAllSolid`). Returns `None` (airborne) when still stuck.
///
/// `trace_mask` is `pm->tracemask` (corpses do not collide with `CONTENTS_BODY`).
pub fn pm_correct_all_solid<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    trace_mask: u32,
) -> Option<TraceResult> {
    // Jitter around.
    for i in -1..=1_i8 {
        for j in -1..=1_i8 {
            for k in -1..=1_i8 {
                if i == 0 && j == 0 && k == 0 {
                    continue;
                }
                let point = ps.origin + Vec3::new(f32::from(i), f32::from(j), f32::from(k));
                let trace = pm_trace_all(ps, world, point, point, trace_mask);
                if !trace.all_solid {
                    let origin = ps.origin;
                    let down = origin - Vec3::new(0.0, 0.0, 0.25);
                    return Some(pm_trace_all(ps, world, origin, down, trace_mask));
                }
            }
        }
    }
    ps.ground_entity_num = ENTITYNUM_NONE;
    None
}

#[inline]
fn blocked(trace: &TraceResult) -> bool {
    trace.start_solid || trace.all_solid || trace.fraction != 1.0
}

/// Enter / leave prone with body-part clearance checks and transition timing (`PM_CheckProne`).
///
/// Sets the prone box and view height and returns `true` while prone; otherwise returns `false`
/// so the caller runs `PM_CheckDuck`. Every trace uses `trace_mask` (`pm->tracemask`).
///
/// ET:Legacy: going prone with the legs (or head) against a wall first tries to push the player
/// clear; if that fails, prone is refused. Vanilla `etmain` only checks the prone body in place
/// (`PM_TraceAll` from the origin to itself), unsets a set MG when standing up and unscopes a
/// scoped rifle while crawling.
#[allow(clippy::too_many_lines)]
pub fn pm_check_prone<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    pml: &PmoveLocals,
    trace_mask: u32,
) -> bool {
    let pronedelay = if config.pronedelay & PRONEDELAY_TOGGLE != 0 {
        1750
    } else {
        750
    };
    let now = input.server_time;

    if !ps.eflags.contains(EntityFlags::PRONE) {
        // Can't go prone on ladders, while mounted, spinning up a panzer, with a set mortar,
        // or while swimming.
        if ps.pm_flags.contains(PmFlags::LADDER)
            || ps.is_mounted()
            || (ps.weapon_delay != 0 && weapon_has_type(ps.weapon, WEAPON_TYPE_PANZER))
            || weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
            || ps.water_level > 1
            || (now - ps.ext.jump_time < PM_JUMP_DELAY && config.pronedelay & PRONEDELAY_JUMP != 0)
        {
            return false;
        }

        let wants_prone = (ps.pm_flags.contains(PmFlags::DUCKED) && input.double_tap == DT_FORWARD)
            || input.wbuttons.contains(crate::pmove::WButtons::PRONE);
        if wants_prone && now - -ps.ext.prone_time > pronedelay && !config.game.is_legacy() {
            ps.mins = STAND_MINS;
            ps.maxs = CROUCH_MAXS;
            ps.eflags.insert(EntityFlags::PRONE);
            let origin = ps.origin;
            let trace = pm_trace_all(ps, world, origin, origin, trace_mask);
            ps.eflags.remove(EntityFlags::PRONE);
            if !trace.start_solid && !trace.all_solid {
                // Go prone (crouched as well).
                ps.pm_flags.insert(PmFlags::DUCKED);
                ps.eflags.insert(EntityFlags::PRONE);
                ps.ext.prone_time = now;
            }
        } else if wants_prone && now - -ps.ext.prone_time > pronedelay {
            ps.mins = STAND_MINS;
            ps.maxs = CROUCH_MAXS;

            let legs_end =
                ps.origin + legs_collision_box_offset(ps.view_angles, EntityFlags::PRONE);
            let mut trace = world.trace(
                ps.origin,
                legs_end,
                PLAYER_LEGS_PRONE_MINS,
                PLAYER_LEGS_PRONE_MAXS,
                trace_mask,
            );

            if trace.fraction == 1.0 {
                let head_end =
                    ps.origin + head_collision_box_offset(ps.view_angles, EntityFlags::PRONE);
                trace = world.trace(
                    ps.origin,
                    head_end,
                    PLAYER_HEAD_PRONE_MINS,
                    PLAYER_HEAD_PRONE_MAXS,
                    trace_mask,
                );
                if trace.fraction != 1.0 {
                    let push = trace.end_pos - head_end;
                    match try_push_into_prone(ps, world, config, pml, trace_mask, push, None) {
                        Some(t) => trace = t,
                        None => return false,
                    }
                }
            } else {
                let push = trace.end_pos - legs_end;
                let first_end = Some(trace.end_pos);
                match try_push_into_prone(ps, world, config, pml, trace_mask, push, first_end) {
                    Some(t) => trace = t,
                    None => return false,
                }
            }

            if config.pronedelay & PRONEDELAY_TOGGLE != 0 {
                ps.aim_spread_scale = AIMSPREAD_MAXSPREAD;
                ps.aim_spread_scale_float = AIMSPREAD_MAXSPREAD as f32;
            }

            // Go prone (crouched as well).
            if trace.fraction == 1.0 {
                ps.pm_flags.insert(PmFlags::DUCKED);
                ps.eflags.insert(EntityFlags::PRONE);
                ps.ext.prone_time = now;
            }
        }
    }

    if ps.eflags.contains(EntityFlags::PRONE)
        && (ps.water_level > 1
            || ps.pm_type == PmType::Dead
            || ps.is_mounted()
            || ((input.double_tap == DT_BACK
                || input.up_move > 10
                || input.wbuttons.contains(crate::pmove::WButtons::PRONE))
                && now - ps.ext.prone_time > pronedelay))
    {
        // See if we have the space to stop prone (crouch box).
        ps.mins = STAND_MINS;
        ps.maxs = CROUCH_MAXS;
        ps.eflags.remove(EntityFlags::PRONE);
        let origin = ps.origin;
        let trace = pm_trace_all(ps, world, origin, origin, trace_mask);
        ps.eflags.insert(EntityFlags::PRONE);

        if trace.fraction == 1.0 {
            // Crouch for a bit, stop prone, and don't jump for a bit.
            ps.pm_flags.insert(PmFlags::DUCKED);
            ps.eflags
                .remove(EntityFlags::PRONE | EntityFlags::PRONE_MOVING);
            ps.ext.prone_time = -now;
            ps.ext.extend_prone_time = crate::pmove::EXTENDEDPRONE_TIME;
            ps.ext.jump_time = now - PRONE_JUMP_DELAY_TIME;
            ps.jump_time = now - PRONE_JUMP_DELAY_TIME;
            if !config.game.is_legacy()
                && weapon_has_all_types(ps.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET)
            {
                let weapon = ps.weapon;
                pm_begin_weapon_change(
                    ps,
                    input,
                    config.game,
                    pml,
                    weapon,
                    weapon_entry(weapon).weap_alts,
                    false,
                );
            }
        }
    }

    if ps.eflags.contains(EntityFlags::PRONE) {
        // See if we are moving.
        let spd = ps.velocity.length();
        let user_input =
            i32::from(input.forward_move).abs() + i32::from(input.right_move).abs() > 10;
        if user_input && spd > 40.0 && !ps.eflags.contains(EntityFlags::PRONE_MOVING) {
            ps.eflags.insert(EntityFlags::PRONE_MOVING);
            if !config.game.is_legacy() && weapon_has_type(ps.weapon, WEAPON_TYPE_SCOPED) {
                // Vanilla: starting to crawl takes the scope down. Record the switch for
                // `cg.weaponSelect` too, so the next usercmds ask for the unscoped rifle
                // instead of switching straight back.
                let weapon = ps.weapon;
                let alt = weapon_entry(weapon).weap_alts;
                pm_begin_weapon_change(ps, input, config.game, pml, weapon, alt, false);
                ps.forced_weapon_select = Some(ForcedWeaponSelect {
                    weapon: alt,
                    during_firing: None,
                });
            }
        } else if !user_input && spd < 20.0 && ps.eflags.contains(EntityFlags::PRONE_MOVING) {
            ps.eflags.remove(EntityFlags::PRONE_MOVING);
        }

        ps.mins = STAND_MINS;
        ps.maxs = PRONE_MAXS;
        ps.view_height = PRONE_VIEWHEIGHT;
        return true;
    }

    false
}

/// Shared "legs/head blocked" recovery of `PM_CheckProne`: slide as prone, then retry once from
/// the origin pushed out of the obstacle. Returns the final clearance trace, or `None` (origin
/// restored) when prone is impossible here.
///
/// Like the reference, the slides run with the live `ps.velocity` (which they may clip) and the
/// retry places the origin at `old_origin + push` directly.
fn try_push_into_prone<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    config: &PmoveConfig,
    pml: &PmoveLocals,
    trace_mask: u32,
    push: Vec3,
    first_end: Option<Vec3>,
) -> Option<TraceResult> {
    let old_origin = ps.origin;

    ps.eflags.insert(EntityFlags::PRONE);
    pm_step_slide_move(
        ps,
        world,
        config,
        0.0,
        pml.frametime,
        None,
        trace_mask,
        false,
    );
    let start = ps.origin;
    let end = first_end.unwrap_or(start);
    let mut trace = pm_trace_all(ps, world, start, end, trace_mask);

    if blocked(&trace) {
        // Push back the origin and retry.
        ps.origin = old_origin + push;
        pm_step_slide_move(
            ps,
            world,
            config,
            0.0,
            pml.frametime,
            None,
            trace_mask,
            false,
        );
        let origin = ps.origin;
        trace = pm_trace_all(ps, world, origin, origin, trace_mask);

        if blocked(&trace) {
            ps.eflags.remove(EntityFlags::PRONE);
            ps.origin = old_origin;
            return None;
        }
    }
    ps.eflags.remove(EntityFlags::PRONE);
    Some(trace)
}
