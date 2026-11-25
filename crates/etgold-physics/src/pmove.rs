//! Exact Rust port of id Tech 3 / ET:Legacy `bg_pmove.c` player movement simulation.
//!
//! All math operates in native right-handed **Z-up `f32`** Quake units.

use bitflags::bitflags;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::clipmap::{ClipMap, TraceResult, angle_vectors};
use crate::contents::{ENTITYNUM_NONE, MASK_PLAYERSOLID, SURF_SLICK};
use crate::slide::{OVERCLIP, pm_clip_velocity, pm_step_slide_move};
use crate::wet_move::{
    FLY_FRICTION, MAX_SPRINT_TIME, PW_ADRENALINE, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT,
    STAT_SPRINTTIME, WATER_FRICTION, compute_flat_wish, effective_gravity, pm_check_duck,
    pm_check_ladder, pm_consume_jump_stamina, pm_dead_move, pm_freeze_move, pm_ladder_move,
    pm_movement_speed_scale, pm_noclip_move, pm_set_water_level, pm_spectator_move, pm_update_lean,
    pm_update_sprint, pm_update_view_angles, pm_water_jump_move, pm_water_move,
};

/// Number of integer entries in `PmovePlayerState::stats` (`MAX_STATS` in W:ET).
pub const MAX_STATS: usize = 16;

/// Number of powerup timer entries in `PmovePlayerState::powerups` (`MAX_POWERUPS` in W:ET).
pub const MAX_POWERUPS: usize = 16;

/// Player movement mode (`pmtype_t` in W:ET `q_shared.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PmType {
    /// Standard living player physics (walking, jumping, crouching, prone, ladders, water).
    #[default]
    Normal,
    /// Free-flying noclip ignoring world collision.
    Noclip,
    /// Free-flying spectator colliding with world brushes.
    Spectator,
    /// Dead player body with no movement control.
    Dead,
    /// Movement frozen (e.g. countdown / stunned / mounted turret lock).
    Freeze,
    /// End-of-round intermission (no movement or angle input).
    Intermission,
}

bitflags! {
    /// Player movement flags (`PMF_*` in ET:Legacy `src/game/bg_public.h`).
    ///
    /// This is the networked `playerState_t::pm_flags` bitfield, so every bit must match the
    /// reference layout exactly; ETGold-only prediction state (e.g. sprinting) lives in
    /// dedicated [`PmovePlayerState`] fields instead.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct PmFlags: u32 {
        /// Player is crouched (`PMF_DUCKED`).
        const DUCKED = 0x0000_0001;
        /// Jump button is currently held down (`PMF_JUMP_HELD`).
        const JUMP_HELD = 0x0000_0002;
        /// Player is actively clinging to a ladder (`PMF_LADDER`).
        const LADDER = 0x0000_0004;
        /// Backwards jump animation flag (`PMF_BACKWARDS_JUMP`).
        const BACKWARDS_JUMP = 0x0000_0008;
        /// Backwards run animation flag (`PMF_BACKWARDS_RUN`).
        const BACKWARDS_RUN = 0x0000_0010;
        /// `pm_time` is landing delay (`PMF_TIME_LAND`).
        const TIME_LAND = 0x0000_0020;
        /// `pm_time` is knockback air-control lock (`PMF_TIME_KNOCKBACK`).
        const TIME_KNOCKBACK = 0x0000_0040;
        /// `pm_time` is water-jump boost arc (`PMF_TIME_WATERJUMP`).
        const TIME_WATERJUMP = 0x0000_0100;
        /// Player has not released attack/jump since respawn (`PMF_RESPAWNED = 512`).
        const RESPAWNED = 0x0000_0200;
        /// Player is flailing (`PMF_FLAILING = 2048`).
        const FLAILING = 0x0000_0800;
        /// Spectator following another player (`PMF_FOLLOW = 4096`).
        const FOLLOW = 0x0000_1000;
        /// Limbo state; `pm_time` is time until reinforcement (`PMF_LIMBO = 16384`).
        const LIMBO = 0x0000_4000;
        /// Lock all movement and view changes (`PMF_TIME_LOCKPLAYER = 32768`).
        const TIME_LOCKPLAYER = 0x0000_8000;
        /// All `pm_time` timer flags (`PMF_ALL_TIMES`).
        const ALL_TIMES = Self::TIME_WATERJUMP.bits()
            | Self::TIME_LAND.bits()
            | Self::TIME_KNOCKBACK.bits()
            | Self::TIME_LOCKPLAYER.bits();
    }

    /// Entity state flags (`EF_*` in W:ET `bg_public.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct EntityFlags: u32 {
        /// Player is dead (`EF_DEAD`).
        const DEAD = 0x0000_0001;
        /// Teleport bit flipped to disable interpolation (`EF_TELEPORT_BIT`).
        const TELEPORT_BIT = 0x0000_0004;
        /// Player is mounted on a fixed MG42 emplacement (`EF_MG42_ACTIVE`).
        const MG42_ACTIVE = 0x0000_0080;
        /// Player is lying prone (`EF_PRONE`).
        const PRONE = 0x0004_0000;
        /// Player is crawling while prone (`EF_PRONE_MOVING`).
        const PRONE_MOVING = 0x0008_0000;
    }

    /// Primary `usercmd_t::buttons` bitflags (`BUTTON_*` in W:ET `q_shared.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct Buttons: u32 {
        const ATTACK = 0x0001;
        const TALK = 0x0002;
        const USE_HOLDABLE = 0x0004;
        const GESTURE = 0x0008;
        const WALKING = 0x0010;
        const SPRINT = 0x0020;
        const ACTIVATE = 0x0040;
        const ANY = 0x0080;
        /// Lean left (`Q`) convenience bit (also accepted via [`WButtons::LEANLEFT`]).
        const LEANLEFT = 0x0100;
        /// Lean right (`E`) convenience bit (also accepted via [`WButtons::LEANRIGHT`]).
        const LEANRIGHT = 0x0200;
    }

    /// Secondary `usercmd_t::wbuttons` bitflags (`WBUTTON_*` in W:ET `q_shared.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct WButtons: u32 {
        const ATTACK2 = 0x0001;
        const ZOOM = 0x0002;
        const QUICKGREN = 0x0004;
        const RELOAD = 0x0008;
        /// Lean left (`Q`) (`WBUTTON_LEANLEFT`).
        const LEANLEFT = 0x0010;
        /// Lean right (`E`) (`WBUTTON_LEANRIGHT`).
        const LEANRIGHT = 0x0020;
        const DROP = 0x0040;
        /// Prone stance toggle (`WBUTTON_PRONE`).
        const PRONE = 0x0080;
    }
}

/// Convenience alias for `Buttons::LEANLEFT`.
pub const BUTTON_LEANLEFT: Buttons = Buttons::LEANLEFT;
/// Convenience alias for `Buttons::LEANRIGHT`.
pub const BUTTON_LEANRIGHT: Buttons = Buttons::LEANRIGHT;

/// Complete mutable player physics state matching W:ET `playerState_t` movement fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PmovePlayerState {
    /// Player origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Player velocity in native Z-up Quake units/second.
    pub velocity: Vec3,
    /// Player view angles `[pitch, yaw, roll]` in degrees.
    pub view_angles: Vec3,
    /// Current bounding box minimum relative to `origin`.
    pub mins: Vec3,
    /// Current bounding box maximum relative to `origin`.
    pub maxs: Vec3,
    /// Eye Z offset above `origin`.
    pub view_height: i32,
    /// Current movement mode (`PM_NORMAL`, `PM_NOCLIP`, `PM_SPECTATOR`, `PM_DEAD`, ...).
    pub pm_type: PmType,
    /// Movement state bitflags (`PMF_*`).
    pub pm_flags: PmFlags,
    /// Countdown timer (ms) for land/knockback/waterjump states.
    pub pm_time: i32,
    /// Timestamp (ms) of the last simulated command.
    pub command_time: i32,
    /// Entity index stood upon, or [`ENTITYNUM_NONE`] when airborne.
    pub ground_entity_num: i32,
    /// Submersion depth (`0` = dry, `1` = feet, `2` = waist, `3` = eyes submerged).
    pub water_level: i32,
    /// Combined `CONTENTS_*` flags of the liquid volume the player occupies.
    pub water_type: u32,
    /// Remaining sprint stamina in milliseconds (`0..=20_000`).
    pub sprint_time: i32,
    /// ETGold-only: player is actively sprinting this tick (not part of networked `pm_flags`).
    #[serde(default)]
    pub sprinting: bool,
    /// Entity state flags (`EF_PRONE`, `EF_MG42_ACTIVE`, ...).
    pub eflags: EntityFlags,
    /// Smooth lean factor in `-1.0..=1.0` (`-1.0` = full left, `+1.0` = full right).
    pub leanf: f32,
    /// Player stats array (mirrors `sprint_time` at [`STAT_SPRINTTIME`]).
    pub stats: [i32; MAX_STATS],
    /// Base horizontal movement speed (default `320` ups).
    pub speed: i32,
    /// Gravity acceleration (default `800` ups²).
    pub gravity: i32,
    /// Powerup expiration timestamps (ms); `powerups[PW_ADRENALINE] > command_time` enables adrenaline.
    pub powerups: [i32; MAX_POWERUPS],
    /// Server-controlled angle delta added to `input.angles`.
    pub delta_angles: Vec3,
    /// Previous tick's `buttons` for edge-triggered actions.
    pub old_buttons: Buttons,
    /// Previous tick's `wbuttons` for edge-triggered actions (such as prone toggle).
    pub old_wbuttons: WButtons,
}

impl Default for PmovePlayerState {
    fn default() -> Self {
        let mut stats = [0_i32; MAX_STATS];
        stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME;
        Self {
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            view_angles: Vec3::ZERO,
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            view_height: STAND_VIEWHEIGHT,
            pm_type: PmType::Normal,
            pm_flags: PmFlags::empty(),
            pm_time: 0,
            command_time: 0,
            ground_entity_num: ENTITYNUM_NONE,
            water_level: 0,
            water_type: 0,
            sprint_time: MAX_SPRINT_TIME,
            sprinting: false,
            eflags: EntityFlags::empty(),
            leanf: 0.0,
            stats,
            speed: 320,
            gravity: 800,
            powerups: [0; MAX_POWERUPS],
            delta_angles: Vec3::ZERO,
            old_buttons: Buttons::empty(),
            old_wbuttons: WButtons::empty(),
        }
    }
}

impl PmovePlayerState {
    /// Returns `true` if the player currently has an active adrenaline powerup.
    #[inline]
    #[must_use]
    pub fn has_adrenaline(&self) -> bool {
        self.powerups[PW_ADRENALINE] > self.command_time
    }

    /// Set sprint stamina in milliseconds, keeping `sprint_time` and `stats[STAT_SPRINTTIME]` synchronized.
    pub fn set_sprint_time(&mut self, ms: i32) {
        let clamped = ms.clamp(0, MAX_SPRINT_TIME);
        self.sprint_time = clamped;
        self.stats[STAT_SPRINTTIME] = clamped;
    }

    /// Returns `true` if the player is currently crouched.
    #[inline]
    #[must_use]
    pub fn is_crouched(&self) -> bool {
        self.pm_flags.contains(PmFlags::DUCKED)
    }

    /// Returns `true` if the player is currently lying prone.
    #[inline]
    #[must_use]
    pub fn is_prone(&self) -> bool {
        self.eflags.contains(EntityFlags::PRONE)
    }
}

/// Per-frame player command input matching W:ET `usercmd_t`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PmoveInput {
    /// Command timestamp in milliseconds.
    pub server_time: i32,
    /// Primary button bitmask (`Buttons`).
    pub buttons: Buttons,
    /// Secondary button bitmask (`WButtons`).
    pub wbuttons: WButtons,
    /// Forward/backward movement impulse (`-127..=127`).
    pub forward_move: i8,
    /// Right/left strafe impulse (`-127..=127`).
    pub right_move: i8,
    /// Up/down impulse (`> 0` jump/swim up, `< 0` crouch/dive).
    pub up_move: i8,
    /// Desired view angles `[pitch, yaw, roll]` in degrees.
    pub angles: Vec3,
}

/// Physics tuning parameters matching W:ET `bg_pmove.c` constants and cvars.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PmoveConfig {
    /// Enable fixed-timestep command slicing for framerate-independent physics (`pmove_fixed`).
    pub pmove_fixed: bool,
    /// Fixed slice duration in milliseconds when `pmove_fixed` is enabled (clamped to `8..=33`, default `8`).
    pub pmove_msec: i32,
    /// Default gravity acceleration in units/s² (`800.0`).
    pub gravity: f32,
    /// Ground friction stopspeed floor (`100.0`).
    pub stopspeed: f32,
    /// Ground acceleration factor (`10.0`).
    pub accelerate: f32,
    /// Air acceleration factor (`1.0`, governs strafe-jumping gain).
    pub air_accelerate: f32,
    /// Ground friction coefficient (`6.0`).
    pub friction: f32,
    /// Upward jump impulse velocity (`270.0`).
    pub jump_velocity: f32,
    /// Maximum automatic stair step height (`18.0`).
    pub step_size: f32,
    /// Minimum Z normal component for walkable ground (`0.7`).
    pub min_walk_normal: f32,
}

impl Default for PmoveConfig {
    fn default() -> Self {
        Self {
            pmove_fixed: false,
            pmove_msec: 8,
            gravity: 800.0,
            stopspeed: 100.0,
            accelerate: 10.0,
            air_accelerate: 1.0,
            friction: 6.0,
            jump_velocity: 270.0,
            step_size: 18.0,
            min_walk_normal: 0.7,
        }
    }
}

/// Ground contact state computed by [`pm_ground_trace`] for a single `pmove_single` tick.
#[derive(Debug, Clone, Copy)]
pub struct GroundState {
    /// `true` if a ground/slope plane exists directly beneath the player (even if too steep to walk).
    pub ground_plane: bool,
    /// `true` if the ground plane is walkable (`normal.z >= config.min_walk_normal`).
    pub walking: bool,
    /// Raw downward ground trace result.
    pub trace: TraceResult,
}

impl Default for GroundState {
    fn default() -> Self {
        Self {
            ground_plane: false,
            walking: false,
            trace: TraceResult::clear(Vec3::ZERO),
        }
    }
}

impl GroundState {
    /// Return the contacted ground/slope normal if `ground_plane` is set.
    #[inline]
    #[must_use]
    pub fn ground_normal(&self) -> Option<Vec3> {
        self.ground_plane.then_some(self.trace.plane_normal)
    }
}

/// Collision query interface required by `bg_pmove` (implemented by [`ClipMap`] and dynamic worlds).
pub trait PmoveWorld {
    /// Sweep an axial box `[mins, maxs]` from `start` to `end` against world & dynamic colliders.
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult;

    /// Query combined `CONTENTS_*` flags at a single Z-up world point.
    fn point_contents(&self, point: Vec3) -> u32;
}

impl PmoveWorld for ClipMap {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.box_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents(point, 0)
    }
}

impl PmoveWorld for &ClipMap {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        (*self).box_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        (*self).point_contents(point, 0)
    }
}

/// Dynamic entity collider (inline rotated brush model OR axis-aligned temp box) for [`CompositeWorld`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DynamicEntityCollider {
    /// Axis-aligned dynamic entity bounding box (other players, crates, ammo packs).
    TempBox {
        entity_num: i32,
        origin: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
    },
    /// Translated & rotated inline BSP brush submodel (`*1`, `*2`, doors, tanks, bridges).
    InlineModel {
        entity_num: i32,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    },
}

/// World adapter combining a static [`ClipMap`] with a slice of dynamic entity colliders.
pub struct CompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub entities: &'a [DynamicEntityCollider],
}

impl PmoveWorld for CompositeWorld<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        let mut best = self
            .clipmap
            .box_trace(start, end, mins, maxs, 0, content_mask);
        if best.all_solid {
            return best;
        }

        for entity in self.entities {
            let mut candidate = match *entity {
                DynamicEntityCollider::TempBox {
                    entity_num,
                    origin,
                    mins: box_mins,
                    maxs: box_maxs,
                    contents,
                } => {
                    if (contents & content_mask) == 0 {
                        continue;
                    }
                    let mut tr = ClipMap::trace_temp_box(
                        start, end, mins, maxs, origin, box_mins, box_maxs, contents,
                    );
                    if tr.fraction < 1.0 || tr.start_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
                DynamicEntityCollider::InlineModel {
                    entity_num,
                    model_idx,
                    origin,
                    angles_deg,
                } => {
                    let mut tr = self.clipmap.transformed_box_trace(
                        start,
                        end,
                        mins,
                        maxs,
                        model_idx,
                        content_mask,
                        origin,
                        angles_deg,
                    );
                    if tr.fraction < 1.0 || tr.start_solid {
                        tr.entity_num = entity_num;
                    }
                    tr
                }
            };

            if candidate.all_solid {
                candidate.start_solid = true;
                return candidate;
            }
            if candidate.start_solid {
                best.start_solid = true;
            }
            if candidate.fraction < best.fraction {
                best = candidate;
            }
        }

        best
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        for entity in self.entities {
            match *entity {
                DynamicEntityCollider::TempBox {
                    origin,
                    mins,
                    maxs,
                    contents: box_contents,
                    ..
                } => {
                    let wmin = origin + mins;
                    let wmax = origin + maxs;
                    if point.x >= wmin.x
                        && point.x <= wmax.x
                        && point.y >= wmin.y
                        && point.y <= wmax.y
                        && point.z >= wmin.z
                        && point.z <= wmax.z
                    {
                        contents |= box_contents;
                    }
                }
                DynamicEntityCollider::InlineModel {
                    model_idx,
                    origin,
                    angles_deg,
                    ..
                } => {
                    contents |= self
                        .clipmap
                        .transformed_point_contents(point, model_idx, origin, angles_deg);
                }
            }
        }
        contents
    }
}

/// Round each component of `v` to the nearest integer, matching id Tech 3 / ET:Legacy `SnapVector`.
#[inline]
pub fn snap_vector(v: &mut Vec3) {
    v.x = normalize_zero(v.x.round());
    v.y = normalize_zero(v.y.round());
    v.z = normalize_zero(v.z.round());
}

#[inline]
fn normalize_zero(x: f32) -> f32 {
    if x == 0.0 { 0.0 } else { x }
}

/// Exact Quake 3 / W:ET `PM_Accelerate` handling user-intended acceleration on ground and in air.
///
/// Projecting existing velocity onto `wishdir` before clamping `add_speed` is what enables
/// authentic Quake 3 / W:ET strafe-jumping and circle-jumping acceleration.
pub fn pm_accelerate(
    velocity: &mut Vec3,
    wishdir: Vec3,
    wishspeed: f32,
    accel: f32,
    frametime: f32,
) {
    let current_speed = velocity.dot(wishdir);
    let add_speed = wishspeed - current_speed;
    if add_speed <= 0.0 {
        return;
    }
    let accel_speed = (accel * frametime * wishspeed).min(add_speed);
    *velocity += wishdir * accel_speed;
}

/// Exact Quake 3 / W:ET `PM_Friction` handling ground, water, and spectator/flight friction.
pub fn pm_friction(
    ps: &mut PmovePlayerState,
    config: &PmoveConfig,
    frametime: f32,
    walking: bool,
    slick: bool,
) {
    let mut vec = ps.velocity;
    if walking {
        vec.z = 0.0; // ignore slope movement
    }

    let speed = vec.length();
    if speed < 1.0 {
        ps.velocity.x = 0.0;
        ps.velocity.y = 0.0;
        return;
    }

    let mut drop = 0.0_f32;

    // Ground friction.
    if ps.water_level <= 1 && walking && !slick && !ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK) {
        let control = speed.max(config.stopspeed);
        drop += control * config.friction * frametime;
    }

    // Water friction.
    if ps.water_level > 0 {
        drop += speed * WATER_FRICTION * (ps.water_level as f32) * frametime;
    }

    // Spectator flight friction.
    if ps.pm_type == PmType::Spectator {
        drop += speed * FLY_FRICTION * frametime;
    }

    let new_speed = (speed - drop).max(0.0) / speed;
    ps.velocity *= new_speed;
}

/// Compute 3D command speed scale (`PM_CmdScale`) so diagonal movement never exceeds `speed`.
#[must_use]
pub fn pm_cmd_scale(input: &PmoveInput, speed: f32) -> f32 {
    let f = f32::from(input.forward_move);
    let r = f32::from(input.right_move);
    let u = f32::from(input.up_move);
    let max = f.abs().max(r.abs()).max(u.abs());
    if max == 0.0 {
        return 0.0;
    }
    let total = (f * f + r * r + u * u).sqrt();
    speed * max / (127.0 * total)
}

/// Compute 2D horizontal command speed scale (ignoring `up_move` for ground/air movement).
#[must_use]
pub fn pm_cmd_scale_2d(forward_move: i8, right_move: i8, speed: f32) -> f32 {
    let f = f32::from(forward_move);
    let r = f32::from(right_move);
    let max = f.abs().max(r.abs());
    if max == 0.0 {
        return 0.0;
    }
    let total = f.hypot(r);
    speed * max / (127.0 * total)
}

/// Trace `0.25` units downward to determine whether the player is standing on walkable ground,
/// sliding on a steep slope, or airborne (`PM_GroundTrace`).
pub fn pm_ground_trace<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    config: &PmoveConfig,
) -> GroundState {
    let point = Vec3::new(ps.origin.x, ps.origin.y, ps.origin.z - 0.25);
    let mut trace = world.trace(ps.origin, point, ps.mins, ps.maxs, MASK_PLAYERSOLID);

    if trace.all_solid {
        // Attempt minor recovery nudge up by 1 unit if embedded.
        let nudge = Vec3::new(ps.origin.x, ps.origin.y, ps.origin.z + 1.0);
        let nudge_end = Vec3::new(nudge.x, nudge.y, nudge.z - 0.25);
        let retry = world.trace(nudge, nudge_end, ps.mins, ps.maxs, MASK_PLAYERSOLID);
        if retry.all_solid {
            ps.ground_entity_num = ENTITYNUM_NONE;
            return GroundState {
                ground_plane: false,
                walking: false,
                trace,
            };
        }
        ps.origin = nudge;
        trace = retry;
    }

    // Moving sharply upward off ground -> immediately airborne.
    if ps.velocity.z > 0.0 && ps.velocity.dot(trace.plane_normal) > 10.0 {
        ps.ground_entity_num = ENTITYNUM_NONE;
        return GroundState {
            ground_plane: false,
            walking: false,
            trace,
        };
    }

    // Nothing directly beneath the player -> freefall.
    if trace.fraction == 1.0 {
        ps.ground_entity_num = ENTITYNUM_NONE;
        return GroundState {
            ground_plane: false,
            walking: false,
            trace,
        };
    }

    // Slopes steeper than `min_walk_normal` (0.7) cannot be stood on, but still clip velocity.
    if trace.plane_normal.z < config.min_walk_normal {
        ps.ground_entity_num = ENTITYNUM_NONE;
        return GroundState {
            ground_plane: true,
            walking: false,
            trace,
        };
    }

    // Walkable ground contact!
    ps.ground_entity_num = trace.entity_num;
    ps.pm_flags.remove(PmFlags::TIME_WATERJUMP);

    GroundState {
        ground_plane: true,
        walking: true,
        trace,
    }
}

/// Check jump input and apply `config.jump_velocity` upward impulse (`PM_CheckJump`).
///
/// Returns `true` if the player jumped this tick.
pub fn pm_check_jump(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    config: &PmoveConfig,
    ground: &mut GroundState,
) -> bool {
    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        return false;
    }
    if input.up_move < 10 {
        return false;
    }
    if ps.pm_flags.contains(PmFlags::JUMP_HELD) {
        return false;
    }
    if ps.eflags.contains(EntityFlags::PRONE) {
        return false;
    }

    ground.ground_plane = false;
    ground.walking = false;
    ps.ground_entity_num = ENTITYNUM_NONE;
    ps.pm_flags.insert(PmFlags::JUMP_HELD);

    ps.velocity.z = config.jump_velocity;
    pm_consume_jump_stamina(ps);
    true
}

/// Execute grounded movement (`PM_WalkMove`): jump check, friction, slope-projected acceleration,
/// velocity clamping on slopes, and 18-unit stair stepping.
pub fn pm_walk_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    ground: &mut GroundState,
    frametime: f32,
    sprinting: bool,
) {
    let (forward, _, _) = angle_vectors(ps.view_angles);
    if ps.water_level > 2 && forward.dot(ground.trace.plane_normal) > 0.0 {
        pm_water_move(ps, input, world, config, frametime);
        return;
    }

    if pm_check_jump(ps, input, config, ground) {
        if ps.water_level > 1 {
            pm_water_move(ps, input, world, config, frametime);
        } else {
            pm_air_move(ps, input, world, config, ground, frametime);
        }
        return;
    }

    let slick = (ground.trace.surface_flags & SURF_SLICK) != 0;
    pm_friction(ps, config, frametime, true, slick);

    let speed_scale = pm_movement_speed_scale(ps, input, sprinting);
    let (wishdir, wishspeed) =
        compute_flat_wish(ps.view_angles, input, ps.speed as f32 * speed_scale);

    // Update prone-moving flag.
    if ps.eflags.contains(EntityFlags::PRONE) && wishspeed > 0.0 {
        ps.eflags.insert(EntityFlags::PRONE_MOVING);
    } else {
        ps.eflags.remove(EntityFlags::PRONE_MOVING);
    }

    let accel = if slick || ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK) {
        config.air_accelerate
    } else {
        config.accelerate
    };

    // Zero vertical velocity before ground acceleration so landing speed does not convert
    // into horizontal velocity when re-normalizing along the ground plane.
    ps.velocity.z = 0.0;
    pm_accelerate(&mut ps.velocity, wishdir, wishspeed, accel, frametime);

    let gravity = effective_gravity(ps, config);
    if slick || ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK) {
        ps.velocity.z -= gravity * frametime;
    }

    // Preserve horizontal speed when projecting onto a walkable ramp/slope.
    let vel_len = ps.velocity.length();
    ps.velocity = pm_clip_velocity(ps.velocity, ground.trace.plane_normal, OVERCLIP);
    if ps.velocity.length_squared() > 0.0 {
        ps.velocity = ps.velocity.normalize() * vel_len;
    }

    // Don't slide down slopes when completely stationary.
    if ps.velocity.x == 0.0 && ps.velocity.y == 0.0 {
        return;
    }

    pm_step_slide_move(
        ps,
        world,
        config,
        gravity,
        frametime,
        Some(ground.trace.plane_normal),
        MASK_PLAYERSOLID,
        false,
    );
}

/// Execute airborne movement (`PM_AirMove`): authentic Quake 3 / W:ET strafe-jump & circle-jump
/// air acceleration plus ballistic gravity slide-move.
pub fn pm_air_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
    ground: &GroundState,
    frametime: f32,
) {
    pm_friction(ps, config, frametime, false, false);

    let (wishdir, wishspeed) = compute_flat_wish(ps.view_angles, input, ps.speed as f32);
    pm_accelerate(
        &mut ps.velocity,
        wishdir,
        wishspeed,
        config.air_accelerate,
        frametime,
    );

    // Clip against steep non-walkable slopes if touching one.
    if ground.ground_plane {
        ps.velocity = pm_clip_velocity(ps.velocity, ground.trace.plane_normal, OVERCLIP);
    }

    let gravity = effective_gravity(ps, config);
    pm_step_slide_move(
        ps,
        world,
        config,
        gravity,
        frametime,
        ground.ground_normal(),
        MASK_PLAYERSOLID,
        true,
    );
}

/// Advance player movement by a single command slice (`PmoveSingle` in `bg_pmove.c`).
pub fn pmove_single<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    let msec = input.server_time - ps.command_time;
    if msec < 1 {
        return;
    }
    let msec = msec.min(200);
    ps.command_time = input.server_time;
    let frametime = msec as f32 * 0.001;

    // Clear jump-held flag when jump button is released.
    if input.up_move < 10 {
        ps.pm_flags.remove(PmFlags::JUMP_HELD);
    }

    // Clear respawned flag once buttons are released.
    if input.buttons.is_empty() && input.up_move <= 0 {
        ps.pm_flags.remove(PmFlags::RESPAWNED);
    }

    // Drop `pm_time` timers.
    if ps.pm_time > 0 {
        ps.pm_time -= msec;
        if ps.pm_time <= 0 {
            ps.pm_time = 0;
            ps.pm_flags.remove(PmFlags::ALL_TIMES);
        }
    }

    // Update view angles (including prone turn-rate and pitch clamping).
    pm_update_view_angles(ps, input, frametime);

    // Handle non-standard movement modes first.
    match ps.pm_type {
        PmType::Noclip => {
            pm_noclip_move(ps, input, config, frametime);
            snap_vector(&mut ps.velocity);
            ps.old_buttons = input.buttons;
            ps.old_wbuttons = input.wbuttons;
            return;
        }
        PmType::Spectator => {
            pm_spectator_move(ps, input, world, config, frametime);
            snap_vector(&mut ps.velocity);
            ps.old_buttons = input.buttons;
            ps.old_wbuttons = input.wbuttons;
            return;
        }
        PmType::Freeze | PmType::Intermission => {
            pm_freeze_move(ps);
            ps.old_buttons = input.buttons;
            ps.old_wbuttons = input.wbuttons;
            return;
        }
        PmType::Dead => {
            let ground = pm_ground_trace(ps, world, config);
            pm_check_duck(ps, input, world, &ground);
            pm_set_water_level(ps, world);
            pm_dead_move(ps, world, config, &ground, frametime);
            let _ = pm_ground_trace(ps, world, config);
            snap_vector(&mut ps.velocity);
            ps.old_buttons = input.buttons;
            ps.old_wbuttons = input.wbuttons;
            return;
        }
        PmType::Normal => {}
    }

    // Mounted MG42 locks player translation while leaving view angles active.
    if ps.eflags.contains(EntityFlags::MG42_ACTIVE) {
        pm_freeze_move(ps);
        ps.old_buttons = input.buttons;
        ps.old_wbuttons = input.wbuttons;
        return;
    }

    // Water level, ground contact, and stance / clearance checks.
    pm_set_water_level(ps, world);
    let mut ground = pm_ground_trace(ps, world, config);
    pm_check_duck(ps, input, world, &ground);
    pm_set_water_level(ps, world);

    // Ladder detection, sprint stamina, and lean interpolation.
    let ladder = pm_check_ladder(ps, world);
    let sprinting = pm_update_sprint(ps, input, msec, ladder.on_ladder);
    pm_update_lean(ps, input, frametime, ladder.on_ladder);

    // Dispatch core movement mode.
    if ps.pm_flags.contains(PmFlags::TIME_WATERJUMP) {
        pm_water_jump_move(ps, world, config, frametime);
    } else if ladder.on_ladder {
        let jumped_off = pm_ladder_move(ps, input, world, config, &ladder, frametime);
        if jumped_off {
            ground.ground_plane = false;
            ground.walking = false;
            pm_air_move(ps, input, world, config, &ground, frametime);
        }
    } else {
        ps.pm_flags.remove(PmFlags::LADDER);
        if ps.water_level >= 2 {
            pm_water_move(ps, input, world, config, frametime);
        } else if ground.walking {
            pm_walk_move(ps, input, world, config, &mut ground, frametime, sprinting);
        } else {
            pm_air_move(ps, input, world, config, &ground, frametime);
        }
    }

    // Refresh ground & water status after movement and snap velocity to integer units.
    pm_ground_trace(ps, world, config);
    pm_set_water_level(ps, world);
    snap_vector(&mut ps.velocity);

    ps.old_buttons = input.buttons;
    ps.old_wbuttons = input.wbuttons;
}

/// Top-level `Pmove` entry point implementing `pmove_fixed` fixed-timestep command slicing
/// (`Pmove` in ET:Legacy `bg_pmove.c`).
///
/// When `config.pmove_fixed` is `true`, `input.server_time` is rounded up to a multiple of
/// `config.pmove_msec.clamp(8, 33)` and stepped in identical fixed increments, producing
/// deterministic physics regardless of client frame rate.
pub fn pmove<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    let fixed_msec = config.pmove_msec.clamp(8, 33);
    let final_time = if config.pmove_fixed {
        let rem = input.server_time % fixed_msec;
        if rem == 0 {
            input.server_time
        } else if input.server_time >= 0 {
            input.server_time + (fixed_msec - rem)
        } else {
            input.server_time - rem
        }
    } else {
        input.server_time
    };

    if final_time < ps.command_time {
        return;
    }

    if final_time > ps.command_time + 1000 {
        ps.command_time = final_time - 1000;
    }

    while ps.command_time != final_time {
        let mut msec = final_time - ps.command_time;
        if config.pmove_fixed {
            if msec > fixed_msec {
                msec = fixed_msec;
            }
        } else if msec > 66 {
            msec = 66;
        }

        let mut step_input = *input;
        step_input.server_time = ps.command_time + msec;
        pmove_single(ps, &step_input, world, config);
    }
}
