//! Wolfenstein: Enemy Territory stance constants and `PM_UpdateViewAngles` entry points.
//!
//! Every movement mode (sprint / stamina, crouch, prone, lean, ladders, water, noclip,
//! spectator, dead) runs inside [`crate::pmove`] / [`crate::bg_move`], the exact port of
//! ET:Legacy `bg_pmove.c`. The older standalone helpers that used to live here diverged from
//! it (sprint drain, directional speed scales, a normalized `leanf`, ladder jump-off, water
//! jump, flight friction) and were removed so no caller can run non-ET physics.

use glam::Vec3;

use crate::contents::MASK_PLAYERSOLID;
use crate::pmove::{PmFlags, PmType, PmoveInput, PmovePlayerState, PmoveWorld};

// ---------------------------------------------------------------------------
// W:ET Stance Bounds & View Heights (native id Tech 3 Z-up Quake units)
// ---------------------------------------------------------------------------

/// Standing bounding box minimum (`[-18, -18, -24]`).
pub const STAND_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Standing bounding box maximum (`[18, 18, 48]`).
pub const STAND_MAXS: Vec3 = Vec3::new(18.0, 18.0, 48.0);
/// Standing eye height above origin (`DEFAULT_VIEWHEIGHT = 40`).
pub const STAND_VIEWHEIGHT: i32 = 40;

/// Crouched bounding box minimum (`[-18, -18, -24]`).
pub const CROUCH_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Crouched bounding box maximum (`[18, 18, 24]`).
pub const CROUCH_MAXS: Vec3 = Vec3::new(18.0, 18.0, 24.0);
/// Crouched eye height above origin (`CROUCH_VIEWHEIGHT = 16`).
pub const CROUCH_VIEWHEIGHT: i32 = 16;

/// Prone bounding box minimum (`[-18, -18, -24]`).
pub const PRONE_MINS: Vec3 = Vec3::new(-18.0, -18.0, -24.0);
/// Prone bounding box maximum (`[18, 18, PRONE_BODYHEIGHT_BBOX = 16]`).
pub const PRONE_MAXS: Vec3 = Vec3::new(18.0, 18.0, 16.0);
/// Prone eye height above origin.
pub const PRONE_VIEWHEIGHT: i32 = -8;

/// Dead bounding box maximum (`[18, 18, -8]`).
pub const DEAD_MAXS: Vec3 = Vec3::new(18.0, 18.0, -8.0);
/// Dead eye height above origin.
pub const DEAD_VIEWHEIGHT: i32 = -16;

// ---------------------------------------------------------------------------
// W:ET Stamina & Powerup Indices
// ---------------------------------------------------------------------------

/// Index of sprint stamina milliseconds inside `PmovePlayerState::stats` (`STAT_SPRINTTIME`).
pub const STAT_SPRINTTIME: usize = 8;

/// Index of adrenaline timer inside `PmovePlayerState::powerups` (`PW_ADRENALINE`).
pub const PW_ADRENALINE: usize = 11;

/// Maximum sprint stamina bar duration in milliseconds (`20_000` ms).
pub const MAX_SPRINT_TIME: i32 = 20_000;

/// `PM_UpdateViewAngles` against `world`, including the prone legs/head wall trace check that
/// nudges or reverts yaw next to walls.
///
/// Like `PmoveSingle`, frozen (`PM_FREEZE`) and limbo (`PMF_LIMBO`) players keep their view
/// angles. `frametime` (seconds) bounds the mounted MG42 / set mortar turn rate, so pass the
/// time the command covers rather than `0`.
pub fn pm_update_view_angles_with_world<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    frametime: f32,
    world: &W,
    tracemask: u32,
) {
    if ps.pm_type == PmType::Freeze || ps.pm_flags.contains(PmFlags::LIMBO) {
        return;
    }
    crate::bg_move::update_view_angles(ps, input, frametime, world, tracemask);
}

/// Collision-free `PM_UpdateViewAngles` helper (empty world; no walls to block prone yaw).
///
/// Use [`pm_update_view_angles_with_world`] whenever a [`crate::ClipMap`] or [`PmoveWorld`] is
/// available so prone players next to walls match `etlded` view-angle clamping.
pub fn pm_update_view_angles(ps: &mut PmovePlayerState, input: &PmoveInput, frametime: f32) {
    let world = crate::clipmap::ClipMap::empty();
    pm_update_view_angles_with_world(ps, input, frametime, &world, MASK_PLAYERSOLID);
}
