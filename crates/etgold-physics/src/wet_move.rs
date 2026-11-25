//! Wolfenstein: Enemy Territory specific movement mechanics:
//! - Sprint & stamina (`STAT_SPRINTTIME`, adrenaline override, directional multipliers)
//! - Crouch & Prone bounding boxes, view heights, low-ceiling clearance checks, and turn clamping
//! - Leaning (`Q`/`E` smooth `leanf` in `-1.0..=1.0` + wall-clip camera offset helper)
//! - Ladder detection & climbing (`SURF_LADDER`, vertical/horizontal velocity, jump-off)
//! - Water level detection (`0..=3`), wading, swimming, buoyancy, and water-jump boost
//! - Mounted MG42, frozen, dead, spectator, and noclip movement modes.

use glam::Vec3;

use crate::clipmap::angle_vectors;
use crate::contents::{ENTITYNUM_NONE, MASK_PLAYERSOLID, MASK_SOLID, MASK_WATER, SURF_LADDER};
use crate::pmove::{
    Buttons, EntityFlags, GroundState, PmFlags, PmType, PmoveConfig, PmoveInput, PmovePlayerState,
    PmoveWorld, WButtons, pm_accelerate, pm_cmd_scale, pm_cmd_scale_2d, pm_friction,
};
use crate::slide::{pm_slide_move, pm_step_slide_move};

// ---------------------------------------------------------------------------
// W:ET Stance Bounds & View Heights (native id Tech 3 Z-up Quake units)
// ---------------------------------------------------------------------------

/// Standing bounding box minimum (`[-18, -18, -24]`).
pub const STAND_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Standing bounding box maximum (`[18, 18, 48]`).
pub const STAND_MAXS: Vec3 = Vec3::new(18.0, 18.0, 48.0);
/// Standing eye height above origin (`DEFAULT_VIEWHEIGHT`).
pub const STAND_VIEWHEIGHT: i32 = 38;

/// Crouched bounding box minimum (`[-18, -18, -24]`).
pub const CROUCH_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Crouched bounding box maximum (`[18, 18, 24]`).
pub const CROUCH_MAXS: Vec3 = Vec3::new(18.0, 18.0, 24.0);
/// Crouched eye height above origin.
pub const CROUCH_VIEWHEIGHT: i32 = 12;

/// Prone bounding box minimum (`[-18, -18, -24]`).
pub const PRONE_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Prone bounding box maximum (`[18, 18, 16]`).
pub const PRONE_MAXS: Vec3 = Vec3::new(18.0, 18.0, 16.0);
/// Prone eye height above origin.
pub const PRONE_VIEWHEIGHT: i32 = -8;

/// Dead bounding box maximum (`[18, 18, -8]`).
pub const DEAD_MAXS: Vec3 = Vec3::new(18.0, 18.0, -8.0);
/// Dead eye height above origin.
pub const DEAD_VIEWHEIGHT: i32 = -16;

// ---------------------------------------------------------------------------
// W:ET Sprint, Stance, Lean, Ladder & Water Constants
// ---------------------------------------------------------------------------

/// Index of sprint stamina milliseconds inside `PmovePlayerState::stats` (`STAT_SPRINTTIME`).
pub const STAT_SPRINTTIME: usize = 8;

/// Index of adrenaline timer inside `PmovePlayerState::powerups` (`PW_ADRENALINE`).
pub const PW_ADRENALINE: usize = 12;

/// Maximum sprint stamina bar duration in milliseconds (`20_000` ms).
pub const MAX_SPRINT_TIME: i32 = 20_000;

/// Stamina drained per millisecond while sprinting.
pub const SPRINT_DRAIN_RATE: i32 = 1;

/// Stamina regenerated per millisecond while standing still / prone / crouching.
pub const SPRINT_REGEN_STILL_RATE: i32 = 2;

/// Stamina regenerated per millisecond while walking without sprinting.
pub const SPRINT_REGEN_MOVE_RATE: i32 = 1;

/// Stamina deducted when jumping (unless adrenaline is active).
pub const JUMP_STAMINA_COST: i32 = 2_500;

/// Speed multiplier when sprinting forward.
pub const SPRINT_FORWARD_SCALE: f32 = 1.1;

/// Speed multiplier when sprinting while strafing or moving diagonally without pure forward.
pub const SPRINT_STRAFE_SCALE: f32 = 0.9;

/// Speed multiplier when backpedaling while holding sprint.
pub const SPRINT_BACK_SCALE: f32 = 0.7;

/// Normal non-sprint backpedal speed multiplier.
pub const BACK_MOVE_SCALE: f32 = 0.6;

/// Normal non-sprint strafe speed multiplier.
pub const STRAFE_MOVE_SCALE: f32 = 0.8;

/// Movement speed scale while crouching (`pm_duckScale`).
pub const CROUCH_MOVE_SCALE: f32 = 0.5;

/// Movement speed scale while prone (`pm_proneScale`).
pub const PRONE_MOVE_SCALE: f32 = 0.21;

/// Maximum yaw turn rate while prone (degrees per second).
pub const PRONE_MAX_TURN_RATE_DEG: f32 = 180.0;

/// Maximum absolute pitch angle while prone (degrees).
pub const PRONE_MAX_PITCH_DEG: f32 = 45.0;

/// Smooth lean interpolation speed in normalized `leanf` units per second.
pub const LEAN_RATE: f32 = 5.0;

/// Maximum lateral camera displacement (in Quake units) at `|leanf| == 1.0`.
pub const LEAN_MAX_OFFSET: f32 = 16.0;

/// Base ladder climbing speed in Quake units per second.
pub const LADDER_SPEED: f32 = 200.0;

/// Ladder lateral strafe speed in Quake units per second.
pub const LADDER_STRAFE_SPEED: f32 = 120.0;

/// Ladder acceleration factor for crisp vertical control.
pub const LADDER_ACCELERATE: f32 = 30.0;

/// Horizontal push-off velocity away from the ladder face when jumping off.
pub const LADDER_JUMPOFF_SPEED: f32 = 180.0;

/// Wading speed scale when feet are in water (`water_level == 1`).
pub const WATER_WADE_SCALE: f32 = 0.7;

/// Swimming speed scale when waist-deep or submerged (`water_level >= 2`).
pub const WATER_SWIM_SCALE: f32 = 0.5;

/// Acceleration inside water (`pm_wateraccelerate`).
pub const WATER_ACCELERATE: f32 = 4.0;

/// Water friction coefficient (`pm_waterfriction`).
pub const WATER_FRICTION: f32 = 1.0;

/// Gentle neutral buoyancy sink speed when idle in water (Quake units/sec).
pub const WATER_IDLE_SINK_SPEED: f32 = 60.0;

/// Upward boost velocity when lunging out of water onto a ledge (`PM_CheckWaterJump`).
pub const WATER_JUMP_VELOCITY: f32 = 350.0;

/// Friction coefficient in spectator / noclip flight modes.
pub const FLY_FRICTION: f32 = 5.0;

/// Acceleration in spectator / noclip flight modes.
pub const FLY_ACCELERATE: f32 = 8.0;

/// Active ladder contact information detected during a movement tick.
#[derive(Debug, Clone, Copy, Default)]
pub struct LadderState {
    /// `true` when the player is pressed against a `SURF_LADDER` surface.
    pub on_ladder: bool,
    /// Outward surface normal of the ladder face.
    pub normal: Vec3,
}

/// Update player stance (`STAND` / `CROUCH` / `PRONE` / `DEAD`), bounding box, and view height
/// with solid-world clearance traces before expanding from prone or crouch (`PM_CheckDuck`).
pub fn pm_check_duck<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    ground: &GroundState,
) {
    ps.mins = STAND_MINS;

    if ps.pm_type == PmType::Dead {
        ps.maxs = DEAD_MAXS;
        ps.view_height = DEAD_VIEWHEIGHT;
        ps.pm_flags.insert(PmFlags::DUCKED);
        ps.eflags.remove(EntityFlags::PRONE);
        return;
    }

    if ps.pm_type == PmType::Spectator || ps.pm_type == PmType::Noclip {
        ps.maxs = STAND_MAXS;
        ps.view_height = STAND_VIEWHEIGHT;
        ps.pm_flags.remove(PmFlags::DUCKED);
        ps.eflags.remove(EntityFlags::PRONE);
        return;
    }

    // Handle prone toggle / hold requests via `WButtons::PRONE`.
    let prone_pressed =
        input.wbuttons.contains(WButtons::PRONE) && !ps.old_wbuttons.contains(WButtons::PRONE);
    let wants_crouch = input.up_move < 0;
    let wants_jump = input.up_move > 0;

    let currently_prone = ps.eflags.contains(EntityFlags::PRONE);

    // Enter prone when toggle is pressed on dry ground (not submerged, not mounted MG42).
    if prone_pressed
        && !currently_prone
        && ground.walking
        && ps.water_level < 2
        && !ps.eflags.contains(EntityFlags::MG42_ACTIVE)
    {
        ps.eflags.insert(EntityFlags::PRONE);
        ps.pm_flags.remove(PmFlags::DUCKED);
        ps.mins = PRONE_MINS;
        ps.maxs = PRONE_MAXS;
        ps.view_height = PRONE_VIEWHEIGHT;
        return;
    }

    // Exiting prone (via second prone press, crouch key, jump key, or entering deep water).
    if currently_prone {
        let wants_exit_prone = prone_pressed || wants_crouch || wants_jump || ps.water_level >= 2;
        if wants_exit_prone {
            if wants_crouch {
                // Prone -> Crouch requires crouch-box clearance.
                if has_clearance(ps.origin, CROUCH_MINS, CROUCH_MAXS, world) {
                    ps.eflags.remove(EntityFlags::PRONE);
                    ps.pm_flags.insert(PmFlags::DUCKED);
                    ps.mins = CROUCH_MINS;
                    ps.maxs = CROUCH_MAXS;
                    ps.view_height = CROUCH_VIEWHEIGHT;
                    return;
                }
            } else {
                // Prone -> Stand first; fall back to Crouch if ceiling blocks standing.
                if has_clearance(ps.origin, STAND_MINS, STAND_MAXS, world) {
                    ps.eflags.remove(EntityFlags::PRONE);
                    ps.pm_flags.remove(PmFlags::DUCKED);
                    if wants_jump {
                        ps.pm_flags.insert(PmFlags::JUMP_HELD);
                    }
                    ps.mins = STAND_MINS;
                    ps.maxs = STAND_MAXS;
                    ps.view_height = STAND_VIEWHEIGHT;
                    return;
                }
                if has_clearance(ps.origin, CROUCH_MINS, CROUCH_MAXS, world) {
                    ps.eflags.remove(EntityFlags::PRONE);
                    ps.pm_flags.insert(PmFlags::DUCKED);
                    if wants_jump {
                        ps.pm_flags.insert(PmFlags::JUMP_HELD);
                    }
                    ps.mins = CROUCH_MINS;
                    ps.maxs = CROUCH_MAXS;
                    ps.view_height = CROUCH_VIEWHEIGHT;
                    return;
                }
            }
        }

        // Remain prone.
        ps.mins = PRONE_MINS;
        ps.maxs = PRONE_MAXS;
        ps.view_height = PRONE_VIEWHEIGHT;
        return;
    }

    // Crouch / Stand transitions.
    if wants_crouch {
        ps.pm_flags.insert(PmFlags::DUCKED);
    } else if ps.pm_flags.contains(PmFlags::DUCKED) {
        // Attempt to stand up: require full standing-box clearance overhead.
        if has_clearance(ps.origin, STAND_MINS, STAND_MAXS, world) {
            ps.pm_flags.remove(PmFlags::DUCKED);
        }
    }

    if ps.pm_flags.contains(PmFlags::DUCKED) {
        ps.mins = CROUCH_MINS;
        ps.maxs = CROUCH_MAXS;
        ps.view_height = CROUCH_VIEWHEIGHT;
    } else {
        ps.mins = STAND_MINS;
        ps.maxs = STAND_MAXS;
        ps.view_height = STAND_VIEWHEIGHT;
    }
}

/// Returns `true` when `[mins, maxs]` placed at `origin` is completely clear of `MASK_PLAYERSOLID`.
#[must_use]
pub fn has_clearance<W: PmoveWorld + ?Sized>(
    origin: Vec3,
    mins: Vec3,
    maxs: Vec3,
    world: &W,
) -> bool {
    let trace = world.trace(origin, origin, mins, maxs, MASK_PLAYERSOLID);
    !trace.all_solid && !trace.start_solid
}

/// Update `ps.sprint_time` (`STAT_SPRINTTIME`) for `msec` milliseconds and return whether the
/// player is actively sprinting this tick.
///
/// Honors `PW_ADRENALINE` (infinite stamina, zero drain) and prevents sprinting while crouching,
/// prone, dead, on a ladder, or stationary.
pub fn pm_update_sprint(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    msec: i32,
    on_ladder: bool,
) -> bool {
    let has_adrenaline = ps.has_adrenaline();
    let is_moving = input.forward_move != 0 || input.right_move != 0;
    let can_sprint_stance = ps.pm_type == PmType::Normal
        && !ps.pm_flags.contains(PmFlags::DUCKED)
        && !ps.eflags.contains(EntityFlags::PRONE)
        && !ps.eflags.contains(EntityFlags::MG42_ACTIVE)
        && !on_ladder;

    let wants_sprint = input.buttons.contains(Buttons::SPRINT) && is_moving && can_sprint_stance;

    let sprinting = if wants_sprint && (has_adrenaline || ps.sprint_time > 0) {
        if has_adrenaline {
            ps.sprint_time = MAX_SPRINT_TIME;
        } else {
            ps.sprint_time = (ps.sprint_time - msec * SPRINT_DRAIN_RATE).max(0);
        }
        true
    } else {
        if has_adrenaline {
            ps.sprint_time = MAX_SPRINT_TIME;
        } else {
            let rate = if is_moving {
                SPRINT_REGEN_MOVE_RATE
            } else {
                SPRINT_REGEN_STILL_RATE
            };
            ps.sprint_time = (ps.sprint_time + msec * rate).min(MAX_SPRINT_TIME);
        }
        false
    };

    if sprinting {
        ps.pm_flags.insert(PmFlags::SPRINTING);
    } else {
        ps.pm_flags.remove(PmFlags::SPRINTING);
    }

    ps.stats[STAT_SPRINTTIME] = ps.sprint_time;
    sprinting
}

/// Deduct stamina for jumping (skipped while adrenaline is active).
pub fn pm_consume_jump_stamina(ps: &mut PmovePlayerState) {
    if !ps.has_adrenaline() {
        ps.sprint_time = (ps.sprint_time - JUMP_STAMINA_COST).max(0);
    }
    ps.stats[STAT_SPRINTTIME] = ps.sprint_time;
}

/// Compute the W:ET directional movement speed multiplier accounting for stance, wading,
/// forward vs. strafe/backpedal, and active sprint.
#[must_use]
pub fn pm_movement_speed_scale(ps: &PmovePlayerState, input: &PmoveInput, sprinting: bool) -> f32 {
    if ps.eflags.contains(EntityFlags::PRONE) {
        return PRONE_MOVE_SCALE;
    }
    if ps.pm_flags.contains(PmFlags::DUCKED) {
        return CROUCH_MOVE_SCALE;
    }

    let mut scale = if sprinting {
        if input.forward_move > 0 && input.right_move == 0 {
            SPRINT_FORWARD_SCALE
        } else if input.forward_move < 0 {
            SPRINT_BACK_SCALE
        } else {
            SPRINT_STRAFE_SCALE
        }
    } else if input.forward_move < 0 {
        BACK_MOVE_SCALE
    } else if input.forward_move == 0 && input.right_move != 0 {
        STRAFE_MOVE_SCALE
    } else {
        1.0
    };

    if ps.water_level == 1 {
        scale *= WATER_WADE_SCALE;
    } else if ps.water_level >= 2 {
        scale *= WATER_SWIM_SCALE;
    }

    scale
}

/// Smoothly update `ps.leanf` in `-1.0..=1.0` from `Q`/`E` lean buttons
/// (`Buttons::LEANLEFT`/`LEANRIGHT` or `WButtons::LEANLEFT`/`LEANRIGHT`).
pub fn pm_update_lean(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    frametime: f32,
    on_ladder: bool,
) {
    let lean_left =
        input.buttons.contains(Buttons::LEANLEFT) || input.wbuttons.contains(WButtons::LEANLEFT);
    let lean_right =
        input.buttons.contains(Buttons::LEANRIGHT) || input.wbuttons.contains(WButtons::LEANRIGHT);

    let can_lean = ps.pm_type == PmType::Normal
        && !ps.eflags.contains(EntityFlags::PRONE)
        && !ps.eflags.contains(EntityFlags::MG42_ACTIVE)
        && !ps.pm_flags.contains(PmFlags::SPRINTING)
        && !on_ladder
        && ps.water_level < 2;

    let target = if !can_lean || (lean_left == lean_right) {
        0.0_f32
    } else if lean_left {
        -1.0_f32
    } else {
        1.0_f32
    };

    let step = LEAN_RATE * frametime;
    let delta = target - ps.leanf;
    if delta.abs() <= step {
        ps.leanf = target;
    } else {
        ps.leanf += delta.signum() * step;
    }
    ps.leanf = ps.leanf.clamp(-1.0, 1.0);
}

/// Compute the wall-clipped camera eye origin for a leaning player (`calc_lean_view_origin`).
///
/// Traces a small 8×8×8 camera probe box laterally along the player's right vector so the view
/// never clips inside walls when leaning around corners.
#[must_use]
pub fn calc_lean_view_origin<W: PmoveWorld + ?Sized>(
    origin: Vec3,
    view_height: i32,
    view_angles: Vec3,
    leanf: f32,
    world: &W,
) -> Vec3 {
    let base_eye = origin + Vec3::new(0.0, 0.0, view_height as f32);
    let clamped_lean = leanf.clamp(-1.0, 1.0);
    if clamped_lean.abs() < 1e-4 {
        return base_eye;
    }

    let (_, right, _) = angle_vectors(view_angles);
    let flat_right = Vec3::new(right.x, right.y, 0.0).normalize_or_zero();
    let desired_eye = base_eye + flat_right * (clamped_lean * LEAN_MAX_OFFSET);

    let cam_mins = Vec3::splat(-4.0);
    let cam_maxs = Vec3::splat(4.0);
    let trace = world.trace(base_eye, desired_eye, cam_mins, cam_maxs, MASK_SOLID);
    trace.end_pos
}

/// Detect whether the player is facing/touching a climbable `SURF_LADDER` surface via a short
/// forward box trace (`PM_CheckLadderMove`).
#[must_use]
pub fn pm_check_ladder<W: PmoveWorld + ?Sized>(ps: &PmovePlayerState, world: &W) -> LadderState {
    if ps.pm_type != PmType::Normal
        || ps.eflags.contains(EntityFlags::PRONE)
        || ps.eflags.contains(EntityFlags::MG42_ACTIVE)
    {
        return LadderState::default();
    }

    let (forward, _, _) = angle_vectors(ps.view_angles);
    let flat_forward = Vec3::new(forward.x, forward.y, 0.0).normalize_or_zero();
    if flat_forward.length_squared() == 0.0 {
        return LadderState::default();
    }

    let end = ps.origin + flat_forward * 2.0;
    let trace = world.trace(ps.origin, end, ps.mins, ps.maxs, MASK_PLAYERSOLID);
    if trace.fraction < 1.0 && (trace.surface_flags & SURF_LADDER) != 0 {
        LadderState {
            on_ladder: true,
            normal: trace.plane_normal,
        }
    } else {
        LadderState::default()
    }
}

/// Execute ladder climbing movement: vertical ascent/descent, lateral strafing along the ladder
/// plane, and jump-off detachment (`PM_LadderMove`).
///
/// Returns `true` if the player jumped off the ladder and should immediately fall through to air move.
pub fn pm_ladder_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    ladder: &LadderState,
    frametime: f32,
) -> bool {
    // Jump-off: detach away from the ladder face with upward velocity.
    if input.up_move > 0 && !ps.pm_flags.contains(PmFlags::JUMP_HELD) {
        ps.pm_flags.insert(PmFlags::JUMP_HELD);
        ps.pm_flags.remove(PmFlags::LADDER);
        ps.ground_entity_num = ENTITYNUM_NONE;
        let away = Vec3::new(ladder.normal.x, ladder.normal.y, 0.0).normalize_or_zero();
        ps.velocity = away * LADDER_JUMPOFF_SPEED + Vec3::new(0.0, 0.0, config.jump_velocity);
        return true;
    }

    ps.pm_flags.insert(PmFlags::LADDER);
    ps.ground_entity_num = ENTITYNUM_NONE;

    let (forward, _, _) = angle_vectors(ps.view_angles);

    // Climb direction: looking level or upward climbs up on forward_move > 0; looking steeply
    // downward (pitch > ~30 deg, forward.z < -0.5) descends on forward_move > 0.
    let fmove = f32::from(input.forward_move) / 127.0;
    let smove = f32::from(input.right_move) / 127.0;

    let climb_sign = if forward.z < -0.5 { -1.0 } else { 1.0 };
    let vertical = fmove * climb_sign * LADDER_SPEED;

    // Lateral tangent along the ladder face (player's right when facing the ladder).
    let lateral_dir = Vec3::Z.cross(ladder.normal).normalize_or_zero();
    let lateral = lateral_dir * (smove * LADDER_STRAFE_SPEED);

    // Slight inward bias keeps contact with the ladder surface while climbing.
    let cling = if fmove.abs() > 0.0 || smove.abs() > 0.0 {
        -ladder.normal * 20.0
    } else {
        Vec3::ZERO
    };

    let wishvel = Vec3::new(lateral.x + cling.x, lateral.y + cling.y, vertical);
    let wishspeed = wishvel.length();
    let wishdir = wishvel.normalize_or_zero();

    // Damp existing velocity before applying crisp ladder acceleration.
    let speed = ps.velocity.length();
    if speed > 0.0 && wishspeed > 0.0 {
        let drop = speed.max(config.stopspeed) * config.friction * frametime;
        let new_speed = (speed - drop).max(0.0) / speed;
        ps.velocity *= new_speed;
    }

    if wishspeed > 0.0 {
        pm_accelerate(
            &mut ps.velocity,
            wishdir,
            wishspeed,
            LADDER_ACCELERATE,
            frametime,
        );
    } else {
        ps.velocity = Vec3::ZERO;
    }

    pm_slide_move(ps, world, 0.0, frametime, None, MASK_PLAYERSOLID, false);
    false
}

/// Sample `point_contents` at feet, waist, and eye level to populate `ps.water_level` (`0..=3`)
/// and `ps.water_type` (`PM_SetWaterLevel`).
pub fn pm_set_water_level<W: PmoveWorld + ?Sized>(ps: &mut PmovePlayerState, world: &W) {
    ps.water_level = 0;
    ps.water_type = 0;

    let mut point = Vec3::new(ps.origin.x, ps.origin.y, ps.origin.z + ps.mins.z + 1.0);
    let cont = world.point_contents(point);
    if (cont & MASK_WATER) == 0 {
        return;
    }

    ps.water_type = cont;
    ps.water_level = 1;

    let sample2 = ps.view_height as f32 - ps.mins.z;
    let sample1 = sample2 * 0.5;

    point.z = ps.origin.z + ps.mins.z + sample1;
    if (world.point_contents(point) & MASK_WATER) != 0 {
        ps.water_level = 2;

        point.z = ps.origin.z + ps.mins.z + sample2;
        if (world.point_contents(point) & MASK_WATER) != 0 {
            ps.water_level = 3;
        }
    }
}

/// Check if a waist-deep player pushing forward against a wall can boost out of the water
/// (`PM_CheckWaterJump`).
pub fn pm_check_water_jump<W: PmoveWorld + ?Sized>(ps: &mut PmovePlayerState, world: &W) -> bool {
    if ps.pm_time > 0 || ps.water_level != 2 {
        return false;
    }

    let (forward, _, _) = angle_vectors(ps.view_angles);
    let flat_forward = Vec3::new(forward.x, forward.y, 0.0).normalize_or_zero();
    if flat_forward.length_squared() == 0.0 {
        return false;
    }

    let spot = ps.origin + flat_forward * 30.0;
    let low_spot = Vec3::new(spot.x, spot.y, spot.z + 4.0);
    if (world.point_contents(low_spot) & MASK_SOLID) == 0 {
        return false;
    }

    let high_spot = Vec3::new(spot.x, spot.y, spot.z + 16.0);
    if (world.point_contents(high_spot) & (MASK_SOLID | MASK_WATER)) != 0 {
        return false;
    }

    ps.velocity = flat_forward * 280.0;
    ps.velocity.z = WATER_JUMP_VELOCITY;
    ps.pm_flags.insert(PmFlags::TIME_WATERJUMP);
    ps.pm_time = 2000;
    true
}

/// Execute waist-deep / submerged swimming movement (`PM_WaterMove`).
pub fn pm_water_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    frametime: f32,
) {
    if pm_check_water_jump(ps, world) {
        pm_water_jump_move(ps, world, config, frametime);
        return;
    }

    pm_friction(ps, config, frametime, false, false);

    let (forward, right, _) = angle_vectors(ps.view_angles);
    let fmove = f32::from(input.forward_move);
    let smove = f32::from(input.right_move);
    let umove = f32::from(input.up_move);

    let scale = pm_cmd_scale(input, ps.speed as f32);
    let mut wishvel = forward * fmove + right * smove;

    if fmove == 0.0 && smove == 0.0 && umove == 0.0 {
        // Gentle neutral buoyancy sink (much slower than 800 ups² freefall gravity).
        wishvel.z -= WATER_IDLE_SINK_SPEED;
    } else {
        wishvel.z += umove;
    }

    let wishspeed = if fmove == 0.0 && smove == 0.0 && umove == 0.0 {
        WATER_IDLE_SINK_SPEED
    } else {
        wishvel.length() * scale * WATER_SWIM_SCALE
    };
    let wishdir = wishvel.normalize_or_zero();

    if wishspeed > 0.0 {
        pm_accelerate(
            &mut ps.velocity,
            wishdir,
            wishspeed,
            WATER_ACCELERATE,
            frametime,
        );
    }

    // Buoyancy counteracts freefall gravity while swimming (`apply_gravity = false`).
    pm_step_slide_move(
        ps,
        world,
        config,
        0.0,
        frametime,
        None,
        MASK_PLAYERSOLID,
        false,
    );
}

/// Execute ballistic water-jump arc (`PM_WaterJumpMove`).
pub fn pm_water_jump_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    config: &PmoveConfig,
    frametime: f32,
) {
    let gravity = effective_gravity(ps, config);
    pm_step_slide_move(
        ps,
        world,
        config,
        gravity,
        frametime,
        None,
        MASK_PLAYERSOLID,
        true,
    );

    if ps.velocity.z < 0.0 {
        ps.pm_flags.remove(PmFlags::TIME_WATERJUMP);
        ps.pm_time = 0;
    }
}

/// Free-flying noclip movement (`PM_NoclipMove`): 3D velocity with friction, zero world collision.
pub fn pm_noclip_move(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    config: &PmoveConfig,
    frametime: f32,
) {
    ps.view_height = STAND_VIEWHEIGHT;

    let speed = ps.velocity.length();
    if speed < 1.0 {
        ps.velocity = Vec3::ZERO;
    } else {
        let control = speed.max(config.stopspeed);
        let drop = control * FLY_FRICTION * frametime;
        let new_speed = (speed - drop).max(0.0) / speed;
        ps.velocity *= new_speed;
    }

    let (forward, right, _) = angle_vectors(ps.view_angles);
    let fmove = f32::from(input.forward_move);
    let smove = f32::from(input.right_move);
    let umove = f32::from(input.up_move);

    let scale = pm_cmd_scale(input, ps.speed as f32);
    let mut wishvel = forward * fmove + right * smove;
    wishvel.z += umove;

    let wishdir = wishvel.normalize_or_zero();
    let wishspeed = wishvel.length() * scale;

    if wishspeed > 0.0 {
        pm_accelerate(
            &mut ps.velocity,
            wishdir,
            wishspeed,
            FLY_ACCELERATE,
            frametime,
        );
    }

    ps.origin += ps.velocity * frametime;
}

/// Spectator fly movement (`PM_FlyMove`): 3D flight with friction and solid world collision.
pub fn pm_spectator_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    frametime: f32,
) {
    ps.view_height = STAND_VIEWHEIGHT;

    pm_friction(ps, config, frametime, false, false);

    let (forward, right, _) = angle_vectors(ps.view_angles);
    let fmove = f32::from(input.forward_move);
    let smove = f32::from(input.right_move);
    let umove = f32::from(input.up_move);

    let scale = pm_cmd_scale(input, ps.speed as f32);
    let mut wishvel = forward * fmove + right * smove;
    wishvel.z += umove;

    let wishdir = wishvel.normalize_or_zero();
    let wishspeed = wishvel.length() * scale;

    if wishspeed > 0.0 {
        pm_accelerate(
            &mut ps.velocity,
            wishdir,
            wishspeed,
            FLY_ACCELERATE,
            frametime,
        );
    }

    pm_slide_move(ps, world, 0.0, frametime, None, MASK_PLAYERSOLID, false);
}

/// Dead player movement (`PM_DeadMove`): no input control, decelerates to rest on ground or falls.
pub fn pm_dead_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    config: &PmoveConfig,
    ground: &GroundState,
    frametime: f32,
) {
    if ground.walking {
        // Strong corpse ground friction.
        let forward_speed = ps.velocity.length();
        let new_speed = (forward_speed - 20.0).max(0.0);
        if forward_speed > 0.0 {
            ps.velocity *= new_speed / forward_speed;
        }
        pm_slide_move(
            ps,
            world,
            0.0,
            frametime,
            Some(ground.trace.plane_normal),
            MASK_PLAYERSOLID,
            false,
        );
    } else {
        let gravity = effective_gravity(ps, config);
        pm_slide_move(
            ps,
            world,
            gravity,
            frametime,
            ground.ground_normal(),
            MASK_PLAYERSOLID,
            true,
        );
    }
}

/// Mounted MG42 / frozen / intermission movement: holds player completely stationary.
pub fn pm_freeze_move(ps: &mut PmovePlayerState) {
    ps.velocity = Vec3::ZERO;
}

/// Clamp `desired_angles` for pitch limits and prone yaw turn-rate clamping.
pub fn pm_update_view_angles(ps: &mut PmovePlayerState, input: &PmoveInput, frametime: f32) {
    if ps.pm_type == PmType::Dead || ps.pm_type == PmType::Intermission {
        return;
    }

    let desired = input.angles + ps.delta_angles;

    if ps.eflags.contains(EntityFlags::PRONE) {
        let max_turn = PRONE_MAX_TURN_RATE_DEG * frametime;
        let yaw_delta = shortest_angle_delta_deg(desired.y, ps.view_angles.y);
        let clamped_yaw_delta = yaw_delta.clamp(-max_turn, max_turn);
        ps.view_angles.y = wrap_angle_deg(ps.view_angles.y + clamped_yaw_delta);
        ps.view_angles.x = desired.x.clamp(-PRONE_MAX_PITCH_DEG, PRONE_MAX_PITCH_DEG);
        ps.view_angles.z = desired.z;
    } else {
        ps.view_angles.x = desired.x.clamp(-89.0, 89.0);
        ps.view_angles.y = wrap_angle_deg(desired.y);
        ps.view_angles.z = desired.z;
    }
}

/// Shortest signed angular difference `target - current` in degrees, normalized to `(-180, 180]`.
#[inline]
#[must_use]
pub fn shortest_angle_delta_deg(target: f32, current: f32) -> f32 {
    let mut delta = (target - current) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta <= -180.0 {
        delta += 360.0;
    }
    delta
}

/// Wrap an angle in degrees into `[0, 360)`.
#[inline]
#[must_use]
pub fn wrap_angle_deg(angle: f32) -> f32 {
    angle.rem_euclid(360.0)
}

/// Resolve the effective gravity acceleration from `ps.gravity` and `config.gravity`.
#[inline]
#[must_use]
pub fn effective_gravity(ps: &PmovePlayerState, config: &PmoveConfig) -> f32 {
    if ps.gravity <= 0 {
        0.0
    } else if ps.gravity != 800 {
        ps.gravity as f32
    } else {
        config.gravity
    }
}

/// Helper computing the 2D scaled wish velocity & speed for ground/air movement.
#[inline]
#[must_use]
pub fn compute_flat_wish(view_angles: Vec3, input: &PmoveInput, base_speed: f32) -> (Vec3, f32) {
    let (forward, right, _) = angle_vectors(view_angles);
    let flat_forward = Vec3::new(forward.x, forward.y, 0.0).normalize_or_zero();
    let flat_right = Vec3::new(right.x, right.y, 0.0).normalize_or_zero();

    let fmove = f32::from(input.forward_move);
    let smove = f32::from(input.right_move);

    let wishvel = flat_forward * fmove + flat_right * smove;
    let scale = pm_cmd_scale_2d(input.forward_move, input.right_move, base_speed);
    let wishdir = wishvel.normalize_or_zero();
    let wishspeed = wishvel.length() * scale;
    (wishdir, wishspeed)
}
