//! Statement-for-statement port of the ET:Legacy `bg_pmove.c` movement core (`PmoveSingle` and
//! the movement functions it dispatches to).
//!
//! Client prediction must reproduce `etlded` exactly, so this module mirrors the reference
//! control flow and its `float` / `double` evaluation order: `PM_CmdScale` (3D, `upmove`
//! included, `runSpeedScale` / `sprintSpeedScale` from the playerstate), `PM_Friction`,
//! `PM_Accelerate` (`ps->friction`), `PM_WalkMove` (forward / right projected onto the ground
//! plane), `PM_AirMove`, `PM_CheckJump` (stamina and `jumpTime` updated after the air move),
//! `PM_Sprint` (float `pmext->sprintTime`, re-seeded from `STAT_SPRINTTIME` every slice on
//! ET:Legacy, carried in [`crate::PmoveExt::sprint_time`] on vanilla `etmain`),
//! `PM_UpdateViewAngles` (short arithmetic, pitch clamp at 16000), `PM_UpdateLean`,
//! `PM_CheckLadderMove` / `PM_LadderMove`, water / fly / noclip / dead moves and the
//! `g_fixedphysics` velocity treatment (`SnapVector` only without fixed physics).

// Index loops mirror the reference C over several parallel arrays.
#![allow(clippy::needless_range_loop)]

use glam::Vec3;

use crate::body::{
    PLAYER_HEAD_PRONE_MAXS, PLAYER_HEAD_PRONE_MINS, PLAYER_LEGS_PRONE_MAXS, PLAYER_LEGS_PRONE_MINS,
    head_collision_box_offset, legs_collision_box_offset, pm_check_prone, pm_correct_all_solid,
    pm_trace_all, pm_trace_all_parts,
};
use crate::clipmap::{TraceResult, angle_vectors};
use crate::contents::{
    CONTENTS_BODY, CONTENTS_CORPSE, CONTENTS_SLIME, CONTENTS_SOLID, ENTITYNUM_NONE,
    MASK_PLAYERSOLID, MASK_WATER, SURF_LADDER, SURF_SLICK, SURF_SNOW,
};
use crate::pm_debug::print as dbg;
use crate::pm_events::{
    EV_JUMP, bg_add_predictable_event, pm_crash_land, pm_footsteps, pm_set_movement_dir,
    pm_water_events,
};
use crate::pmove::{
    Buttons, EXTENDEDPRONE_TIME, EntityFlags, GroundState, INV_BINOCS, PERS_HWEAPON_USE, PERS_TEAM,
    PmFlags, PmType, PmoveConfig, PmoveInput, PmoveLocals, PmovePlayerState, PmoveWorld,
    STAT_HEALTH, STAT_KEYS, TEAM_SPECTATOR, WButtons, pm_drop_timers, snap_vector,
};
use crate::slide::{OVERCLIP, pm_clip_velocity, pm_slide_move, pm_step_slide_move};
use crate::weapon::{
    ANIM_TOGGLEBIT, WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR,
    WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, WP_DUMMY_MG42, WP_DYNAMITE, WeaponState,
    pm_forced_weapon_switches, pm_weapon, pm_weapon_ammo_available, weapon_entry,
    weapon_has_all_types, weapon_has_type,
};
use crate::wet_move::{PW_ADRENALINE, STAND_MAXS, STAND_MINS, STAT_SPRINTTIME};

const PM_WATER_SWIM_SCALE: f32 = 0.5;
const PM_SLAG_SWIM_SCALE: f32 = 0.30;
const PM_PRONE_SPEED_SCALE: f32 = 0.21;
const PM_WATERACCELERATE: f32 = 4.0;
const PM_SLAGACCELERATE: f32 = 2.0;
const PM_FLYACCELERATE: f32 = 8.0;
const PM_WATERFRICTION: f32 = 1.0;
const PM_SLAGFRICTION: f32 = 1.0;
const PM_LADDERFRICTION: f32 = 14.0;
const PM_SPECTATORFRICTION: f32 = 5.0;
/// `SPRINTTIME`.
const SPRINTTIME: f32 = 20000.0;
/// `DEFAULT_VIEWHEIGHT`.
const DEFAULT_VIEWHEIGHT: i32 = 40;
/// `PRONE_VIEWHEIGHT`.
const PRONE_VIEWHEIGHT: i32 = -8;
/// `PRONE_BODYHEIGHT_BBOX`.
const PRONE_BODYHEIGHT_BBOX: f32 = 16.0;
/// `MG42_YAWSPEED` (degrees per second).
const MG42_YAWSPEED: f32 = 300.0;
const LEAN_MAX: f32 = 28.0;
const LEAN_TIME_TO: f32 = 200.0;
const LEAN_TIME_FR: f32 = 300.0;
const TRACE_LADDER_DIST: f32 = 48.0;
/// `stats[STAT_DEAD_YAW]`.
const STAT_DEAD_YAW: usize = 2;
/// `stats[STAT_PS_FLAGS]`.
const STAT_PS_FLAGS: usize = 6;
const STAT_LEAN_LEFT: i32 = 0x1;
const STAT_LEAN_RIGHT: i32 = 0x2;
/// `powerups[PW_NOFATIGUE]`.
const PW_NOFATIGUE: usize = 4;
/// `SK_BATTLE_SENSE`.
const SK_BATTLE_SENSE: usize = 0;
/// `SK_HEAVY_WEAPONS`.
const SK_HEAVY_WEAPONS: i32 = 5;
/// `SK_BATTLE_SENSE_STAMINA_RECHARGE`.
const SK_BATTLE_SENSE_STAMINA_RECHARGE: i32 = 2;
/// `SK_SOLDIER_DEXTERITY`.
const SK_SOLDIER_DEXTERITY: i32 = 3;
/// `EF_BREATH` (`EF_SPINNING`).
const EF_BREATH: u32 = 0x0000_0100;
/// `WP_FLAMETHROWER`.
const WP_FLAMETHROWER: i32 = 6;

// ---------------------------------------------------------------------------------------------
// q_math helpers with the reference evaluation order
// ---------------------------------------------------------------------------------------------

#[inline]
fn dot(a: Vec3, b: Vec3) -> f32 {
    a.x * b.x + a.y * b.y + a.z * b.z
}

/// `VectorLength`.
#[inline]
fn length(v: Vec3) -> f32 {
    (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
}

/// `VectorNormalize` (`vec3_norm`): leaves a zero vector untouched, returns the length.
#[inline]
fn normalize(v: &mut Vec3) -> f32 {
    let len = length(*v);
    if len != 0.0 {
        let il = 1.0 / len;
        v.x *= il;
        v.y *= il;
        v.z *= il;
    }
    len
}

/// `VectorNormalize2` (`vec3_norm2`): clears the output for a zero vector.
#[inline]
fn normalize2(v: Vec3) -> (Vec3, f32) {
    let mut out = v;
    let len = normalize(&mut out);
    if len == 0.0 {
        (Vec3::ZERO, 0.0)
    } else {
        (out, len)
    }
}

/// `VectorMA(v, s, b)`.
#[inline]
fn ma(v: Vec3, s: f32, b: Vec3) -> Vec3 {
    Vec3::new(v.x + b.x * s, v.y + b.y * s, v.z + b.z * s)
}

/// `VectorScale(v, s)`.
#[inline]
fn scale(v: Vec3, s: f32) -> Vec3 {
    Vec3::new(v.x * s, v.y * s, v.z * s)
}

/// `ANGLE2SHORT`.
#[inline]
#[must_use]
pub fn angle2short(x: f32) -> i32 {
    ((x * 65536.0 / 360.0) as i32) & 65535
}

/// `SHORT2ANGLE`.
#[inline]
#[must_use]
pub fn short2angle(x: i32) -> f32 {
    x as f32 * (360.0_f32 / 65536.0)
}

/// `AngleNormalize360` (`angle_norm_360`).
#[inline]
fn angle_norm_360(angle: f32) -> f32 {
    (360.0_f32 / 65536.0) * (((angle * (65536.0_f32 / 360.0)) as i32 & 65535) as f32)
}

/// `AngleNormalize180` (`angle_norm_180`).
#[inline]
fn angle_norm_180(angle: f32) -> f32 {
    let a = angle_norm_360(angle);
    if a > 180.0 { a - 360.0 } else { a }
}

/// `vectoangles` (`vec3_to_angles`): `[pitch, yaw, 0]` degrees with pitch negated like q_math.
#[must_use]
pub fn vectoangles(v: Vec3) -> Vec3 {
    let (yaw, pitch);
    if v.y == 0.0 && v.x == 0.0 {
        yaw = 0.0_f32;
        pitch = if v.z > 0.0 { 90.0_f32 } else { 270.0 };
    } else {
        let pi = f64::from(std::f32::consts::PI);
        let mut y = if v.x != 0.0 {
            (f64::from(v.y).atan2(f64::from(v.x)) * 180.0 / pi) as f32
        } else if v.y > 0.0 {
            90.0
        } else {
            270.0
        };
        if y < 0.0 {
            y += 360.0;
        }
        yaw = y;
        let forward = f64::from(v.x * v.x + v.y * v.y).sqrt() as f32;
        let mut p = (f64::from(v.z).atan2(f64::from(forward)) * 180.0 / pi) as f32;
        if p < 0.0 {
            p += 360.0;
        }
        pitch = p;
    }
    Vec3::new(-pitch, yaw, 0.0)
}

/// `BG_IsSkillAvailable` (assumes the level is enabled in the skill table).
#[inline]
fn skill_available(config: &PmoveConfig, skill: usize, level: i32) -> bool {
    config.skills.get(skill).is_some_and(|&s| s >= level)
}

/// `PM_PlayJumpAnim`: only its `PMF_BACKWARDS_JUMP` side effect is relevant for prediction.
fn play_jump_anim(ps: &mut PmovePlayerState, cmd: &PmoveInput) {
    if (cmd.right_move != 0 && cmd.forward_move == 0)
        || (!cmd.buttons.contains(Buttons::WALKING) && cmd.forward_move > 0)
    {
        ps.pm_flags.remove(PmFlags::BACKWARDS_JUMP);
    } else {
        ps.pm_flags.insert(PmFlags::BACKWARDS_JUMP);
    }
}

// ---------------------------------------------------------------------------------------------
// pml_t / pmove_t
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Pml {
    forward: Vec3,
    right: Vec3,
    frametime: f32,
    msec: i32,
    walking: bool,
    ground_plane: bool,
    ground_trace: TraceResult,
    previous_origin: Vec3,
    previous_velocity: Vec3,
    previous_waterlevel: i32,
    ladder: bool,
}

impl Pml {
    fn new() -> Self {
        Self {
            forward: Vec3::ZERO,
            right: Vec3::ZERO,
            frametime: 0.0,
            msec: 0,
            walking: false,
            ground_plane: false,
            ground_trace: TraceResult::clear(Vec3::ZERO),
            previous_origin: Vec3::ZERO,
            previous_velocity: Vec3::ZERO,
            previous_waterlevel: 0,
            ladder: false,
        }
    }

    fn locals(&self) -> PmoveLocals {
        PmoveLocals {
            msec: self.msec,
            frametime: self.frametime,
            previous_origin: self.previous_origin,
            previous_velocity: self.previous_velocity,
            previous_waterlevel: self.previous_waterlevel,
            forward: self.forward,
            right: self.right,
        }
    }

    fn ground(&self) -> GroundState {
        GroundState {
            ground_plane: self.ground_plane,
            walking: self.walking,
            trace: self.ground_trace,
        }
    }

    fn ground_normal(&self) -> Option<Vec3> {
        self.ground_plane.then_some(self.ground_trace.plane_normal)
    }
}

struct Pm<'a, W: PmoveWorld + ?Sized> {
    ps: &'a mut PmovePlayerState,
    world: &'a W,
    config: &'a PmoveConfig,
    cmd: PmoveInput,
    tracemask: u32,
    pml: Pml,
    /// `pm->pmext->sprintTime`.
    sprint_time: f32,
    ladder_forward: bool,
    ladder_vec: Vec3,
}

impl<W: PmoveWorld + ?Sized> Pm<'_, W> {
    fn trace_all(&mut self, start: Vec3, end: Vec3) -> TraceResult {
        pm_trace_all(self.ps, self.world, start, end, self.tracemask)
    }

    fn step_slide_move(&mut self, gravity: bool) {
        let g = self.ps.gravity as f32;
        let normal = self.pml.ground_normal();
        pm_step_slide_move(
            self.ps,
            self.world,
            self.config,
            g,
            self.pml.frametime,
            normal,
            self.tracemask,
            gravity,
        );
    }

    fn slide_move(&mut self, gravity: bool) {
        let g = self.ps.gravity as f32;
        let normal = self.pml.ground_normal();
        pm_slide_move(
            self.ps,
            self.world,
            g,
            self.pml.frametime,
            normal,
            self.tracemask,
            gravity,
        );
    }

    /// `PM_Friction`.
    fn friction(&mut self) {
        let vel = self.ps.velocity;
        let mut vec = vel;
        if self.pml.walking {
            vec.z = 0.0;
        }
        let speed = length(vec);
        if speed < 1.0 && self.ps.pm_type != PmType::Spectator && self.ps.pm_type != PmType::Noclip
        {
            self.ps.velocity.x = 0.0;
            self.ps.velocity.y = 0.0;
            return;
        }
        if speed == 0.0 {
            return;
        }

        let mut drop = 0.0_f32;
        let frametime = self.pml.frametime;
        if self.ps.water_level <= 1
            && self.pml.walking
            && self.pml.ground_trace.surface_flags & SURF_SLICK == 0
            && !self.ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK)
        {
            let control = if speed < self.config.stopspeed {
                self.config.stopspeed
            } else {
                speed
            };
            drop += control * self.config.friction * frametime;
        }
        if self.ps.water_level != 0 {
            let f = if self.ps.water_type & CONTENTS_SLIME != 0 {
                PM_SLAGFRICTION
            } else {
                PM_WATERFRICTION
            };
            drop += speed * f * self.ps.water_level as f32 * frametime;
        }
        if self.ps.pm_type == PmType::Spectator {
            drop += speed * PM_SPECTATORFRICTION * frametime;
        }
        if self.pml.ladder {
            drop += speed * PM_LADDERFRICTION * frametime;
        }

        let mut newspeed = speed - drop;
        if newspeed < 0.0 {
            newspeed = 0.0;
        }
        newspeed /= speed;
        if (self.ps.pm_type == PmType::Spectator || self.ps.pm_type == PmType::Noclip)
            && drop < 1.0
            && speed < 3.0
        {
            newspeed = 0.0;
        }
        self.ps.velocity = scale(vel, newspeed);
    }

    /// `PM_Accelerate`.
    fn accelerate(&mut self, wishdir: Vec3, wishspeed: f32, accel: f32) {
        let currentspeed = dot(self.ps.velocity, wishdir);
        let addspeed = wishspeed - currentspeed;
        if addspeed <= 0.0 {
            return;
        }
        let mut accelspeed = accel * self.pml.frametime * wishspeed;
        if accelspeed > addspeed {
            accelspeed = addspeed;
        }
        if self.ps.ground_entity_num != ENTITYNUM_NONE {
            accelspeed *= 1.0 / self.ps.friction;
        }
        if accelspeed > addspeed {
            accelspeed = addspeed;
        }
        // `ps->friction == 0` with `wishspeed == 0` is `0 * (1 / 0)`: never write that NaN into
        // the velocity (the reference would).
        if accelspeed.is_nan() {
            return;
        }
        let v = &mut self.ps.velocity;
        v.x += accelspeed * wishdir.x;
        v.y += accelspeed * wishdir.y;
        v.z += accelspeed * wishdir.z;
    }

    /// `PM_CmdScale`.
    fn cmd_scale(&self) -> f32 {
        let f = i32::from(self.cmd.forward_move);
        let r = i32::from(self.cmd.right_move);
        let u = i32::from(self.cmd.up_move);
        let mut max = f.abs();
        if r.abs() > max {
            max = r.abs();
        }
        if u.abs() > max {
            max = u.abs();
        }
        if max == 0 {
            return 0.0;
        }
        let total = f64::from(f * f + r * r + u * u).sqrt() as f32;
        let mut scale = self.ps.speed as f32 * max as f32 / (127.0 * total);

        if self.cmd.buttons.contains(Buttons::SPRINT) && self.sprint_time > 50.0 {
            scale *= self.ps.sprint_speed_scale;
        } else {
            scale *= self.ps.run_speed_scale;
        }
        if self.ps.pm_type == PmType::Noclip {
            scale *= 3.0;
        }

        let wd = weapon_entry(self.ps.weapon);
        if wd.skill_based == SK_HEAVY_WEAPONS
            && !weapon_has_all_types(self.ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
        {
            let dexterity =
                skill_available(self.config, SK_HEAVY_WEAPONS as usize, SK_SOLDIER_DEXTERITY);
            if self.ps.weapon == WP_FLAMETHROWER {
                if !dexterity || self.cmd.buttons.contains(Buttons::ATTACK) {
                    scale *= 0.7;
                }
            } else if dexterity {
                scale *= 0.75;
            } else {
                scale *= 0.5;
            }
        }
        scale
    }

    fn set_movement_dir(&mut self) {
        let prev = self.pml.previous_origin;
        let ft = self.pml.frametime;
        pm_set_movement_dir(self.ps, &self.cmd, prev, ft);
    }

    /// `PM_CheckJump`.
    fn check_jump(&mut self) -> bool {
        if self.ps.eflags.contains(EntityFlags::PRONE) {
            return false;
        }
        if self.config.jump_delay_ms > 0
            && self.cmd.server_time - self.ps.ext.jump_time < self.config.jump_delay_ms
        {
            return false;
        }
        if self.ps.pm_flags.contains(PmFlags::RESPAWNED) {
            return false;
        }
        if self.cmd.up_move < 10 {
            return false;
        }
        if self.ps.pm_flags.contains(PmFlags::JUMP_HELD) {
            // Clear upmove so cmdscale doesn't lower running speed.
            self.cmd.up_move = 0;
            return false;
        }

        self.pml.ground_plane = false;
        self.pml.walking = false;
        self.ps.pm_flags.insert(PmFlags::JUMP_HELD);
        self.ps.ground_entity_num = ENTITYNUM_NONE;
        self.ps.velocity.z = self.config.jump_velocity;
        // Vanilla `etmain` announces the jump (`PM_AddEvent(EV_JUMP)`); ET:Legacy dropped it.
        if !self.config.game.is_legacy() {
            bg_add_predictable_event(self.ps, EV_JUMP, 0);
        }
        play_jump_anim(self.ps, &self.cmd);
        true
    }

    /// `PM_CheckWaterJump`.
    fn check_water_jump(&mut self) -> bool {
        if self.ps.pm_time != 0 || self.ps.water_level != 2 {
            return false;
        }
        let mut flat = Vec3::new(self.pml.forward.x, self.pml.forward.y, 0.0);
        normalize(&mut flat);
        let mut spot = ma(self.ps.origin, 30.0, flat);
        spot.z += 4.0;
        if self.world.point_contents(spot) & CONTENTS_SOLID == 0 {
            return false;
        }
        spot.z += 16.0;
        if self.world.point_contents(spot) != 0 {
            return false;
        }
        self.ps.velocity = scale(self.pml.forward, 200.0);
        self.ps.velocity.z = 350.0;
        self.ps.pm_flags.insert(PmFlags::TIME_WATERJUMP);
        self.ps.pm_time = 2000;
        true
    }

    /// `PM_WaterJumpMove`.
    fn water_jump_move(&mut self) {
        self.step_slide_move(true);
        self.ps.velocity.z -= self.ps.gravity as f32 * self.pml.frametime;
        if self.ps.velocity.z < 0.0 {
            self.ps.pm_flags.remove(PmFlags::ALL_TIMES);
            self.ps.pm_time = 0;
        }
    }

    /// `PM_WaterMove`.
    fn water_move(&mut self) {
        if self.check_water_jump() {
            self.water_jump_move();
            return;
        }
        self.friction();
        let scale_ = self.cmd_scale();
        let mut wishvel;
        if scale_ == 0.0 {
            wishvel = Vec3::new(0.0, 0.0, -60.0);
        } else {
            let fm = f32::from(self.cmd.forward_move);
            let rm = f32::from(self.cmd.right_move);
            let f = self.pml.forward;
            let r = self.pml.right;
            wishvel = Vec3::new(
                scale_ * f.x * fm + scale_ * r.x * rm,
                scale_ * f.y * fm + scale_ * r.y * rm,
                scale_ * f.z * fm + scale_ * r.z * rm,
            );
            wishvel.z += scale_ * f32::from(self.cmd.up_move);
        }
        let mut wishdir = wishvel;
        let mut wishspeed = normalize(&mut wishdir);
        let speed = self.ps.speed as f32;
        if self.ps.water_type & CONTENTS_SLIME != 0 {
            if wishspeed > speed * PM_SLAG_SWIM_SCALE {
                wishspeed = speed * PM_SLAG_SWIM_SCALE;
            }
            self.accelerate(wishdir, wishspeed, PM_SLAGACCELERATE);
        } else {
            if wishspeed > speed * PM_WATER_SWIM_SCALE {
                wishspeed = speed * PM_WATER_SWIM_SCALE;
            }
            self.accelerate(wishdir, wishspeed, PM_WATERACCELERATE);
        }

        // Make sure we can go up slopes easily under water.
        if self.pml.ground_plane && dot(self.ps.velocity, self.pml.ground_trace.plane_normal) < 0.0
        {
            let vel = length(self.ps.velocity);
            self.ps.velocity = pm_clip_velocity(
                self.ps.velocity,
                self.pml.ground_trace.plane_normal,
                OVERCLIP,
            );
            normalize(&mut self.ps.velocity);
            self.ps.velocity = scale(self.ps.velocity, vel);
        }
        self.slide_move(false);
    }

    /// `PM_FlyMove` (spectators).
    fn fly_move(&mut self) {
        self.friction();
        let mut scale_ = self.cmd_scale();
        if self.cmd.buttons.contains(Buttons::SPRINT) {
            scale_ *= 2.0;
        }
        let wishvel = if scale_ == 0.0 {
            Vec3::ZERO
        } else {
            let fm = f32::from(self.cmd.forward_move);
            let rm = f32::from(self.cmd.right_move);
            let f = self.pml.forward;
            let r = self.pml.right;
            let mut w = Vec3::new(
                scale_ * f.x * fm + scale_ * r.x * rm,
                scale_ * f.y * fm + scale_ * r.y * rm,
                scale_ * f.z * fm + scale_ * r.z * rm,
            );
            w.z += scale_ * f32::from(self.cmd.up_move);
            w
        };
        let mut wishdir = wishvel;
        let wishspeed = normalize(&mut wishdir);
        self.accelerate(wishdir, wishspeed, PM_FLYACCELERATE);
        self.step_slide_move(false);
    }

    /// `PM_NoclipMove`.
    fn noclip_move(&mut self) {
        self.ps.view_height = DEFAULT_VIEWHEIGHT;
        let speed = length(self.ps.velocity);
        if speed < 1.0 {
            self.ps.velocity = Vec3::ZERO;
        } else {
            let friction = self.config.friction * 1.5;
            let control = if speed < self.config.stopspeed {
                self.config.stopspeed
            } else {
                speed
            };
            let drop = control * friction * self.pml.frametime;
            let mut newspeed = speed - drop;
            if newspeed < 0.0 {
                newspeed = 0.0;
            }
            newspeed /= speed;
            self.ps.velocity = scale(self.ps.velocity, newspeed);
        }
        let scale_ = self.cmd_scale();
        let fm = f32::from(self.cmd.forward_move);
        let sm = f32::from(self.cmd.right_move);
        let f = self.pml.forward;
        let r = self.pml.right;
        let mut wishvel = Vec3::new(
            f.x * fm + r.x * sm,
            f.y * fm + r.y * sm,
            f.z * fm + r.z * sm,
        );
        wishvel.z += f32::from(self.cmd.up_move);
        let mut wishdir = wishvel;
        let mut wishspeed = normalize(&mut wishdir);
        wishspeed *= scale_;
        self.accelerate(wishdir, wishspeed, self.config.accelerate);
        self.ps.origin = ma(self.ps.origin, self.pml.frametime, self.ps.velocity);
    }

    /// `PM_DeadMove`.
    fn dead_move(&mut self) {
        if !self.pml.walking {
            return;
        }
        let mut forward = length(self.ps.velocity);
        forward -= 2500.0 * self.pml.frametime;
        if forward <= 0.0 {
            self.ps.velocity = Vec3::ZERO;
        } else {
            normalize(&mut self.ps.velocity);
            self.ps.velocity = scale(self.ps.velocity, forward);
        }
    }

    /// `PM_AirMove`.
    fn air_move(&mut self) {
        self.friction();
        let fmove = f32::from(self.cmd.forward_move);
        let smove = f32::from(self.cmd.right_move);
        let scale_ = self.cmd_scale();

        self.pml.forward.z = 0.0;
        self.pml.right.z = 0.0;
        normalize(&mut self.pml.forward);
        normalize(&mut self.pml.right);

        let f = self.pml.forward;
        let r = self.pml.right;
        let wishvel = Vec3::new(f.x * fmove + r.x * smove, f.y * fmove + r.y * smove, 0.0);
        let mut wishdir = wishvel;
        let mut wishspeed = normalize(&mut wishdir);
        wishspeed *= scale_;

        self.accelerate(wishdir, wishspeed, self.config.air_accelerate);

        if self.pml.ground_plane {
            self.ps.velocity = pm_clip_velocity(
                self.ps.velocity,
                self.pml.ground_trace.plane_normal,
                OVERCLIP,
            );
        }

        self.step_slide_move(true);
        self.set_movement_dir();
    }

    /// `PM_WalkMove`.
    fn walk_move(&mut self) {
        if self.ps.water_level > 2
            && dot(self.pml.forward, self.pml.ground_trace.plane_normal) > 0.0
        {
            self.water_move();
            return;
        }

        if self.check_jump() {
            if self.ps.water_level > 1 {
                self.water_move();
            } else {
                self.air_move();
            }
            if self.config.jump_delay_ms <= 0
                || self.cmd.server_time - self.ps.ext.jump_time >= self.config.jump_delay_ms
            {
                self.sprint_time -= 2500.0;
                if self.sprint_time < 0.0 {
                    self.sprint_time = 0.0;
                }
                self.ps.ext.jump_time = self.cmd.server_time;
            }
            self.ps.jump_time = self.cmd.server_time;
            return;
        }

        self.friction();

        let fmove = f32::from(self.cmd.forward_move);
        let smove = f32::from(self.cmd.right_move);
        let scale_ = self.cmd_scale();

        // Project moves down to flat plane, then onto the ground plane.
        self.pml.forward.z = 0.0;
        self.pml.right.z = 0.0;
        let normal = self.pml.ground_trace.plane_normal;
        self.pml.forward = pm_clip_velocity(self.pml.forward, normal, OVERCLIP);
        self.pml.right = pm_clip_velocity(self.pml.right, normal, OVERCLIP);
        normalize(&mut self.pml.forward);
        normalize(&mut self.pml.right);

        let f = self.pml.forward;
        let r = self.pml.right;
        let wishvel = Vec3::new(
            f.x * fmove + r.x * smove,
            f.y * fmove + r.y * smove,
            f.z * fmove + r.z * smove,
        );
        let mut wishdir = wishvel;
        let mut wishspeed = normalize(&mut wishdir);
        wishspeed *= scale_;

        let speed = self.ps.speed as f32;
        if self.ps.eflags.contains(EntityFlags::PRONE) {
            if wishspeed > speed * PM_PRONE_SPEED_SCALE {
                let anim = self.ps.weap_anim & !ANIM_TOGGLEBIT;
                if self.ps.weaponstate == WeaponState::Reloading as i32
                    || anim == WEAP_ALTSWITCHFROM
                    || anim == WEAP_ALTSWITCHTO
                {
                    wishspeed = if wishspeed < 40.0 {
                        speed * PM_PRONE_SPEED_SCALE
                    } else {
                        40.0
                    };
                } else {
                    wishspeed = speed * PM_PRONE_SPEED_SCALE;
                }
            }
        } else if self.ps.pm_flags.contains(PmFlags::DUCKED)
            && wishspeed > speed * self.ps.crouch_speed_scale
        {
            wishspeed = speed * self.ps.crouch_speed_scale;
        }

        if self.ps.water_level != 0 {
            let mut water_scale = self.ps.water_level as f32 / 3.0;
            if self.ps.water_type & CONTENTS_SLIME != 0 {
                water_scale = 1.0 - (1.0 - PM_SLAG_SWIM_SCALE) * water_scale;
            } else {
                water_scale = 1.0 - (1.0 - PM_WATER_SWIM_SCALE) * water_scale;
            }
            if wishspeed > speed * water_scale {
                wishspeed = speed * water_scale;
            }
        }

        let slick_or_knockback = self.pml.ground_trace.surface_flags & SURF_SLICK != 0
            || self.ps.pm_flags.contains(PmFlags::TIME_KNOCKBACK);
        let accelerate = if slick_or_knockback {
            self.config.air_accelerate
        } else {
            self.config.accelerate
        };
        self.accelerate(wishdir, wishspeed, accelerate);

        if slick_or_knockback {
            self.ps.velocity.z -= self.ps.gravity as f32 * self.pml.frametime;
        }

        let breath = EntityFlags::from_bits_retain(EF_BREATH);
        if self.pml.ground_trace.surface_flags & SURF_SNOW != 0 {
            self.ps.eflags.insert(breath);
        } else {
            self.ps.eflags.remove(breath);
        }

        let vel = length(self.ps.velocity);
        self.ps.velocity = pm_clip_velocity(self.ps.velocity, normal, OVERCLIP);

        // Don't do anything if standing still.
        if self.ps.velocity.x == 0.0 && self.ps.velocity.y == 0.0 {
            return;
        }

        // Don't decrease velocity when going up or down a slope.
        normalize(&mut self.ps.velocity);
        self.ps.velocity = scale(self.ps.velocity, vel);

        self.step_slide_move(false);
        self.set_movement_dir();
    }

    /// `PM_GroundTraceMissed`.
    fn ground_trace_missed(&mut self) {
        if self.ps.ground_entity_num != ENTITYNUM_NONE {
            dbg(1, || "lift".to_owned());
            let origin = self.ps.origin;
            let point = Vec3::new(origin.x, origin.y, origin.z - 64.0);
            let trace = self.trace_all(origin, point);
            if trace.fraction == 1.0 {
                play_jump_anim(self.ps, &self.cmd);
            }
        }
        if self.ps.ground_entity_num != -1 {
            self.ps.ground_entity_num = ENTITYNUM_NONE;
        }
        self.pml.ground_plane = false;
        self.pml.walking = false;
    }

    /// `PM_GroundTrace`.
    fn ground_trace(&mut self) {
        let origin = self.ps.origin;
        let down = if self
            .ps
            .eflags
            .intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE)
        {
            1.0
        } else {
            0.25
        };
        let point = Vec3::new(origin.x, origin.y, origin.z - down);
        let mut legs_offset = self.ps.ext.prone_legs_offset;
        let mut trace = pm_trace_all_parts(
            self.ps,
            self.world,
            origin,
            point,
            self.tracemask,
            Some(&mut legs_offset),
        );
        self.ps.ext.prone_legs_offset = legs_offset;
        self.pml.ground_trace = trace;

        if trace.all_solid && !self.ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
            dbg(1, || "allsolid".to_owned());
            match pm_correct_all_solid(self.ps, self.world, self.tracemask) {
                Some(t) => {
                    trace = t;
                    self.pml.ground_trace = t;
                }
                None => {
                    self.pml.ground_plane = false;
                    self.pml.walking = false;
                    return;
                }
            }
        }

        if trace.fraction == 1.0 {
            self.ground_trace_missed();
            self.pml.ground_plane = false;
            self.pml.walking = false;
            if weapon_has_type(self.ps.weapon, WEAPON_TYPE_SCOPED)
                && self.ps.water_level == 0
                && !self.ps.pm_flags.contains(PmFlags::LADDER)
                && self.ps.ext.air_time == 0
            {
                self.ps.ext.air_time = self.cmd.server_time;
            }
            return;
        }

        // Check if getting thrown off the ground.
        if self.ps.velocity.z > 0.0
            && dot(self.ps.velocity, trace.plane_normal) > 10.0
            && !self.ps.eflags.contains(EntityFlags::PRONE)
        {
            dbg(1, || "kickoff".to_owned());
            let (dir, _) = normalize2(self.ps.velocity);
            let upwards = dir.z;
            if self.ps.water_level < 3
                && (upwards >= 0.335 || upwards <= 0.0)
                && !self.ps.pm_flags.contains(PmFlags::LADDER)
            {
                play_jump_anim(self.ps, &self.cmd);
            }
            if self.cmd.forward_move >= 0 {
                self.ps.pm_flags.remove(PmFlags::BACKWARDS_JUMP);
            } else {
                self.ps.pm_flags.insert(PmFlags::BACKWARDS_JUMP);
            }
            self.ps.ground_entity_num = ENTITYNUM_NONE;
            self.pml.ground_plane = false;
            self.pml.walking = false;
            return;
        }

        // Slopes that are too steep will not be considered onground.
        if trace.plane_normal.z < self.config.min_walk_normal {
            dbg(1, || "steep".to_owned());
            self.ps.ground_entity_num = ENTITYNUM_NONE;
            self.pml.ground_plane = true;
            self.pml.walking = false;
            return;
        }

        self.pml.ground_plane = true;
        self.pml.walking = true;

        if self.ps.pm_flags.contains(PmFlags::TIME_WATERJUMP) {
            self.ps
                .pm_flags
                .remove(PmFlags::TIME_WATERJUMP | PmFlags::TIME_LAND);
            self.ps.pm_time = 0;
        }

        if self.ps.ground_entity_num == ENTITYNUM_NONE {
            // Just hit the ground.
            dbg(1, || "land".to_owned());
            let locals = self.pml.locals();
            pm_crash_land(self.ps, &self.cmd, &locals, &trace);
            if self.pml.previous_velocity.z < -200.0 {
                self.ps.pm_flags.insert(PmFlags::TIME_LAND);
                if self.ps.pm_time < 250 {
                    self.ps.pm_time = 250;
                }
            }
        }

        self.ps.ground_entity_num = trace.entity_num;
        self.ps.ext.air_time = 0;
        crate::pm_debug::touch(trace.entity_num);
    }

    /// `PM_SetWaterLevel`.
    fn set_water_level(&mut self) {
        set_water_level(self.ps, self.world);
    }

    /// `PM_CheckDuck`.
    fn check_duck(&mut self) {
        // `pm->mins` / `pm->maxs` live in `ps.mins` / `ps.maxs` here; the reference re-reads the
        // game's player box (`playerMins` / `playerMaxs`) every slice.
        self.ps.mins.x = STAND_MINS.x;
        self.ps.mins.y = STAND_MINS.y;
        self.ps.maxs.x = STAND_MAXS.x;
        self.ps.maxs.y = STAND_MAXS.y;
        self.ps.mins.z = STAND_MINS.z;
        if self.ps.pm_type == PmType::Dead {
            // The game sets the death bounding box in `ps->maxs`.
            self.ps.maxs.z = self.ps.stand_maxs_z;
            self.ps.view_height = self.ps.dead_view_height as i32;
            return;
        }

        if (self.cmd.up_move < 0
            && !self.ps.eflags.contains(EntityFlags::MOUNTEDTANK)
            && !self.ps.pm_flags.contains(PmFlags::LADDER))
            || weapon_has_all_types(self.ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
        {
            self.ps.pm_flags.insert(PmFlags::DUCKED);
        } else if self.ps.pm_flags.contains(PmFlags::DUCKED) {
            // Try to stand up.
            self.ps.maxs.z = self.ps.stand_maxs_z;
            let origin = self.ps.origin;
            let trace = self.trace_all(origin, origin);
            if trace.fraction == 1.0 {
                self.ps.pm_flags.remove(PmFlags::DUCKED);
            }
        }

        if self.ps.pm_flags.contains(PmFlags::DUCKED) {
            self.ps.maxs.z = self.ps.crouch_max_z;
            self.ps.view_height = self.ps.crouch_view_height as i32;
            if self.ps.ext.extend_prone_time > 0 {
                self.ps.ext.extend_prone_time -= self.pml.msec;
            }
        } else {
            self.ps.maxs.z = self.ps.stand_maxs_z;
            self.ps.view_height = self.ps.stand_view_height as i32;
            self.ps.ext.extend_prone_time = EXTENDEDPRONE_TIME;
        }
    }

    /// `PM_CheckLadderMove`.
    fn check_ladder_move(&mut self) {
        if self.ps.pm_time != 0 {
            return;
        }
        // (`wasOnLadder` only drives mount / dismount animations.)
        self.pml.ladder = false;
        self.ps.pm_flags.remove(PmFlags::LADDER);
        self.ladder_forward = false;

        if self.ps.health() <= 0 {
            self.ps.ground_entity_num = ENTITYNUM_NONE;
            self.pml.ground_plane = false;
            self.pml.walking = false;
            return;
        }
        if self.ps.eflags.contains(EntityFlags::PRONE) {
            return;
        }

        let tracedist = if self.pml.walking {
            1.0
        } else {
            TRACE_LADDER_DIST
        };
        let mut flat = Vec3::new(self.pml.forward.x, self.pml.forward.y, 0.0);
        normalize(&mut flat);
        let origin = self.ps.origin;
        let spot = ma(origin, tracedist, flat);
        let trace = self
            .world
            .trace(origin, spot, self.ps.mins, self.ps.maxs, self.tracemask);

        if trace.fraction < 1.0 && trace.surface_flags & SURF_LADDER != 0 {
            self.ladder_vec = trace.plane_normal;
            if !self.pml.walking && trace.fraction * tracedist > 1.0 {
                let mut mins = self.ps.mins;
                mins.z = -1.0;
                let spot = ma(origin, -tracedist, self.ladder_vec);
                let trace = self
                    .world
                    .trace(origin, spot, mins, self.ps.maxs, self.tracemask);
                if trace.fraction < 1.0 && trace.surface_flags & SURF_LADDER != 0 {
                    self.ladder_forward = true;
                    self.pml.ladder = true;
                    self.ps.pm_flags.insert(PmFlags::LADDER);
                }
            } else {
                self.pml.ladder = true;
                self.ps.pm_flags.insert(PmFlags::LADDER);
            }
        }

        // On the ground, only go up and prevent X/Y if pushing forwards.
        if self.pml.ladder && self.pml.walking && self.cmd.forward_move <= 0 {
            self.pml.ladder = false;
        }
    }

    /// `PM_LadderMove`.
    fn ladder_move(&mut self) {
        if self.ladder_forward {
            let wishvel = scale(self.ladder_vec, -200.0);
            self.ps.velocity.x = wishvel.x;
            self.ps.velocity.y = wishvel.y;
        }

        let upscale = ((self.pml.forward.z + 0.5) * 2.5).clamp(-1.0, 1.0);

        self.pml.forward.z = 0.0;
        self.pml.right.z = 0.0;
        normalize(&mut self.pml.forward);
        normalize(&mut self.pml.right);

        let scale_ = self.cmd_scale();
        let mut wishvel = Vec3::ZERO;
        if self.cmd.forward_move != 0 {
            wishvel.z = 0.9 * upscale * scale_ * f32::from(self.cmd.forward_move);
        }
        if self.cmd.right_move != 0 {
            let ang = vectoangles(self.ladder_vec);
            let (_, mut ladder_right, _) = angle_vectors(ang);
            if dot(self.ladder_vec, self.pml.forward) < 0.0 {
                ladder_right = -ladder_right;
            }
            wishvel = ma(
                wishvel,
                0.5 * scale_ * f32::from(self.cmd.right_move),
                ladder_right,
            );
        }

        self.friction();

        if self.ps.velocity.x < 1.0 && self.ps.velocity.x > -1.0 {
            self.ps.velocity.x = 0.0;
        }
        if self.ps.velocity.y < 1.0 && self.ps.velocity.y > -1.0 {
            self.ps.velocity.y = 0.0;
        }

        let (wishdir, wishspeed) = normalize2(wishvel);
        self.accelerate(wishdir, wishspeed, self.config.accelerate);
        if wishvel.z == 0.0 {
            let g = self.ps.gravity as f32 * self.pml.frametime;
            if self.ps.velocity.z > 0.0 {
                self.ps.velocity.z -= g;
                if self.ps.velocity.z < 0.0 {
                    self.ps.velocity.z = 0.0;
                }
            } else {
                self.ps.velocity.z += g;
                if self.ps.velocity.z > 0.0 {
                    self.ps.velocity.z = 0.0;
                }
            }
        }

        self.step_slide_move(false);
        self.ps.movement_dir = 0;
    }

    /// `PM_Sprint`. The deep-water and scoped-weapon gates are ET:Legacy-only.
    fn sprint(&mut self) {
        let legacy = self.config.game.is_legacy();
        if legacy && self.ps.water_level > 1 {
            return;
        }
        let fatigue_free =
            self.ps.powerups[PW_ADRENALINE] != 0 || self.ps.powerups[PW_NOFATIGUE] != 0;
        if self.cmd.buttons.contains(Buttons::SPRINT)
            && (self.cmd.forward_move != 0 || self.cmd.right_move != 0)
            && !self.ps.pm_flags.contains(PmFlags::DUCKED)
            && !self.ps.eflags.contains(EntityFlags::PRONE)
            && !(legacy && weapon_has_type(self.ps.weapon, WEAPON_TYPE_SCOPED))
        {
            if fatigue_free {
                self.sprint_time = SPRINTTIME;
            } else {
                self.sprint_time -= 5000.0 * self.pml.frametime;
            }
            if self.sprint_time < 0.0 {
                self.sprint_time = 0.0;
            }
            if self.ps.sprint_exert_time == 0 {
                self.ps.sprint_exert_time = 1;
            }
        } else {
            if fatigue_free {
                self.sprint_time = SPRINTTIME;
            } else {
                let mut rechargebase: i32 = 500;
                if skill_available(
                    self.config,
                    SK_BATTLE_SENSE,
                    SK_BATTLE_SENSE_STAMINA_RECHARGE,
                ) {
                    rechargebase = (rechargebase as f32 * 1.6) as i32;
                }
                self.sprint_time += rechargebase as f32 * self.pml.frametime;
                if self.sprint_time > 5000.0 {
                    self.sprint_time += rechargebase as f32 * self.pml.frametime;
                }
            }
            if self.sprint_time > SPRINTTIME {
                self.sprint_time = SPRINTTIME;
            }
            self.ps.sprint_exert_time = 0;
        }
    }

    /// `PM_UpdateLean`.
    fn update_lean(&mut self) {
        let legacy = self.config.game.is_legacy();
        update_lean(self.ps, &mut self.cmd, self.pml.msec, self.world, legacy);
    }

    /// The `g_fixedphysics` / `SnapVector` tail of `PmoveSingle`.
    fn finish_velocity(&mut self) {
        if self.config.fixed_physics {
            let v = self.ps.velocity;
            if v.x * v.x + v.y * v.y + v.z * v.z < 0.25 {
                self.ps.velocity = Vec3::ZERO;
            } else {
                let fps = self.config.fixed_physics_fps.clamp(30, 333);
                let fixed_frametime = (1000.0_f32 / fps as f32) as i32 as f32 * 0.001;
                let fractional = self.ps.gravity as f32 * fixed_frametime;
                let fractional =
                    (f64::from(fractional).round_ties_even() - f64::from(fractional)) as f32;
                if fractional < 0.0 {
                    let s = fixed_frametime / self.pml.frametime;
                    let result = fractional.abs() / s;
                    if (self.ps.velocity.z - self.pml.previous_velocity.z).abs() > result {
                        self.ps.velocity.z += result;
                    }
                }
            }
        } else {
            snap_vector(&mut self.ps.velocity);
        }
    }

    /// Publishes the stamina: `stats[STAT_SPRINTTIME]` (the HUD's internal slot on both
    /// games), plus the float `pmext->sprintTime` that vanilla `etmain` carries between slices.
    fn store_sprint(&mut self) {
        let s = self.sprint_time as i32;
        self.ps.stats[STAT_SPRINTTIME] = s;
        self.ps.sprint_time = s;
        self.ps.ext.sprint_time = self.sprint_time;
    }
}

/// `PM_SetWaterLevel`.
pub fn set_water_level<W: PmoveWorld + ?Sized>(ps: &mut PmovePlayerState, world: &W) {
    ps.water_level = 0;
    ps.water_type = 0;
    let mut point = Vec3::new(ps.origin.x, ps.origin.y, ps.origin.z + ps.mins.z + 1.0);
    let cont = world.point_contents(point);
    if cont & MASK_WATER != 0 {
        let sample2 = (ps.view_height as f32 - ps.mins.z) as i32;
        let sample1 = sample2 / 2;
        ps.water_type = cont;
        ps.water_level = 1;
        point.z = ps.origin.z + ps.mins.z + sample1 as f32;
        let cont = world.point_contents(point);
        if cont & MASK_WATER != 0 {
            ps.water_level = 2;
            point.z = ps.origin.z + ps.mins.z + sample2 as f32;
            let cont = world.point_contents(point);
            if cont & MASK_WATER != 0 {
                ps.water_level = 3;
            }
        }
    }
}

/// `PM_UpdateLean`; `msec` is `pml.msec`. May clear `cmd.right_move`. `legacy` publishes the
/// lean direction in ET:Legacy's `stats[STAT_PS_FLAGS]` (vanilla `etmain` has no such stat).
pub fn update_lean<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    cmd: &mut PmoveInput,
    msec: i32,
    world: &W,
    legacy: bool,
) {
    let mut leaning = 0;
    let mut leanofs = ps.leanf;

    if cmd
        .wbuttons
        .intersects(WButtons::LEANLEFT | WButtons::LEANRIGHT)
        && (ps.pm_type == PmType::Spectator
            || ((cmd.forward_move == 0 && cmd.up_move <= 0)
                && !ps.is_mounted()
                && !ps.eflags.contains(EntityFlags::FIRING)
                && !ps.eflags.contains(EntityFlags::DEAD)
                && !ps.eflags.contains(EntityFlags::PRONE)
                && !(ps.weaponstate == WeaponState::Firing as i32 && ps.weapon == WP_DYNAMITE)
                && !weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)))
    {
        if cmd.wbuttons.contains(WButtons::LEANLEFT) {
            leaning -= 1;
        }
        if cmd.wbuttons.contains(WButtons::LEANRIGHT) {
            leaning += 1;
        }
    }

    if leaning == 0 {
        if leanofs > 0.0 {
            leanofs -= (msec as f32 / LEAN_TIME_FR) * LEAN_MAX;
            if leanofs < 0.0 {
                leanofs = 0.0;
            }
            ps.leanf = leanofs;
        } else if leanofs < 0.0 {
            leanofs += (msec as f32 / LEAN_TIME_FR) * LEAN_MAX;
            if leanofs > 0.0 {
                leanofs = 0.0;
            }
            ps.leanf = leanofs;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] &= !(STAT_LEAN_LEFT | STAT_LEAN_RIGHT);
        }
        if leanofs == 0.0 {
            return;
        }
    } else if leaning > 0 {
        if leanofs < LEAN_MAX {
            leanofs += (msec as f32 / LEAN_TIME_TO) * LEAN_MAX;
        }
        if leanofs > LEAN_MAX {
            leanofs = LEAN_MAX;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] |= STAT_LEAN_RIGHT;
        }
    } else {
        if leanofs > -LEAN_MAX {
            leanofs -= (msec as f32 / LEAN_TIME_TO) * LEAN_MAX;
        }
        if leanofs < -LEAN_MAX {
            leanofs = -LEAN_MAX;
        }
        if legacy {
            ps.stats[STAT_PS_FLAGS] |= STAT_LEAN_LEFT;
        }
    }

    let mut start = ps.origin;
    start.z += ps.view_height as f32;
    let mut viewangles = ps.view_angles;
    viewangles.z += leanofs / 2.0;
    let (_, right, _) = angle_vectors(viewangles);
    let end = ma(start, leanofs, right);
    let tmins = Vec3::new(-8.0, -8.0, -7.0);
    let tmaxs = Vec3::new(8.0, 8.0, 4.0);
    let trace = world.trace(start, end, tmins, tmaxs, MASK_PLAYERSOLID);
    ps.leanf = leanofs * trace.fraction;

    if ps.leanf != 0.0 && ps.pm_type != PmType::Spectator {
        cmd.right_move = 0;
    }
}

/// `PM_UpdateViewAngles`, operating on `usercmd_t` shorts like the reference.
#[allow(clippy::too_many_lines)]
pub fn update_view_angles<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    cmd: &PmoveInput,
    frametime: f32,
    world: &W,
    tracemask: u32,
) {
    let cmd_angles = [
        angle2short(cmd.angles.x),
        angle2short(cmd.angles.y),
        angle2short(cmd.angles.z),
    ];
    let mut delta = [
        angle2short(ps.delta_angles.x),
        angle2short(ps.delta_angles.y),
        angle2short(ps.delta_angles.z),
    ];
    let store = |ps: &mut PmovePlayerState, delta: &[i32; 3]| {
        let d = |v: i32| short2angle(i32::from(v as i16));
        ps.delta_angles = Vec3::new(d(delta[0]), d(delta[1]), d(delta[2]));
    };

    if ps.pm_type == PmType::Intermission || ps.pm_flags.contains(PmFlags::TIME_LOCKPLAYER) {
        let v = ps.view_angles.to_array();
        for i in 0..3 {
            delta[i] = angle2short(v[i]) - cmd_angles[i];
        }
        store(ps, &delta);
        return;
    }

    if ps.pm_type != PmType::Spectator && ps.health() <= 0 {
        let temp = (cmd_angles[1] + delta[1]) as i16;
        ps.stats[STAT_DEAD_YAW] = i32::from(temp);
        return;
    }

    let old = ps.view_angles;
    let mut view = ps.view_angles.to_array();
    for i in 0..3 {
        let mut temp = i32::from((cmd_angles[i] + delta[i]) as i16);
        if i == 0 {
            if temp > 16000 {
                delta[i] = 16000 - cmd_angles[i];
                temp = 16000;
            } else if temp < -16000 {
                delta[i] = -16000 - cmd_angles[i];
                temp = -16000;
            }
        }
        view[i] = short2angle(temp);
    }
    ps.view_angles = Vec3::from_array(view);

    let set_delta = |ps: &PmovePlayerState, delta: &mut [i32; 3], axis: usize| {
        delta[axis] = angle2short(ps.view_angles.to_array()[axis]) - cmd_angles[axis];
    };

    if ps.is_mounted() {
        let mut yaw = ps.view_angles.y;
        let old_yaw = old.y;
        if yaw - old_yaw > 180.0 {
            yaw -= 360.0;
        }
        if yaw - old_yaw < -180.0 {
            yaw += 360.0;
        }
        if yaw > old_yaw {
            if yaw - old_yaw > MG42_YAWSPEED * frametime {
                ps.view_angles.y = old_yaw + MG42_YAWSPEED * frametime;
                set_delta(ps, &mut delta, 1);
            }
        } else if old_yaw > yaw && old_yaw - yaw > MG42_YAWSPEED * frametime {
            ps.view_angles.y = old_yaw - MG42_YAWSPEED * frametime;
            set_delta(ps, &mut delta, 1);
        }

        let mut arc_max = ps.ext.varc;
        let arc_min;
        if ps.eflags.contains(EntityFlags::AAGUN_ACTIVE) {
            arc_min = 0.0;
        } else if ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
            arc_min = 14.0;
            arc_max = 50.0;
            let a = angle_norm_180(ps.ext.centerangles.y - ps.view_angles.y);
            let angle = (f64::from(a) * f64::from(std::f32::consts::PI) / 180.0).cos() as f32;
            let angle = -angle_norm_360(angle * angle_norm_180(0.0 - ps.ext.centerangles.x));
            // The reference writes the slope-adjusted centre back into `pmext` (so further
            // slices of the same command compound it); the server re-seeds `centerangles` from
            // the tank before every command (`ClientThink_real`) and so does prediction.
            ps.ext.centerangles.x = angle;
        } else {
            arc_min = ps.ext.varc / 2.0;
        }
        let arc_diff = angle_norm_180(ps.view_angles.x - ps.ext.centerangles.x);
        if arc_diff > arc_min {
            ps.view_angles.x = angle_norm_180(ps.ext.centerangles.x + arc_min);
            set_delta(ps, &mut delta, 0);
        } else if arc_diff < -arc_max {
            ps.view_angles.x = angle_norm_180(ps.ext.centerangles.x - arc_max);
            set_delta(ps, &mut delta, 0);
        }
        if !ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
            let arc = ps.ext.harc;
            let arc_diff = angle_norm_180(ps.view_angles.y - ps.ext.centerangles.y);
            if arc_diff > arc {
                ps.view_angles.y = angle_norm_180(ps.ext.centerangles.y + arc);
                set_delta(ps, &mut delta, 1);
            } else if arc_diff < -arc {
                ps.view_angles.y = angle_norm_180(ps.ext.centerangles.y - arc);
                set_delta(ps, &mut delta, 1);
            }
        }
    } else if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
        let degs_sec = 60.0_f32;
        let pitch_max = 30.0_f32;
        let mut yaw = ps.view_angles.y;
        let old_yaw = old.y;
        if yaw - old_yaw > 180.0 {
            yaw -= 360.0;
        }
        if yaw - old_yaw < -180.0 {
            yaw += 360.0;
        }
        if yaw > old_yaw {
            if yaw - old_yaw > degs_sec * frametime {
                ps.view_angles.y = old_yaw + degs_sec * frametime;
                set_delta(ps, &mut delta, 1);
            }
        } else if old_yaw > yaw && old_yaw - yaw > degs_sec * frametime {
            ps.view_angles.y = old_yaw - degs_sec * frametime;
            set_delta(ps, &mut delta, 1);
        }
        let mut pitch = ps.view_angles.x;
        let old_pitch = old.x;
        if pitch - old_pitch > 180.0 {
            pitch -= 360.0;
        }
        if pitch - old_pitch < -180.0 {
            pitch += 360.0;
        }
        if pitch > old_pitch {
            if pitch - old_pitch > degs_sec * frametime {
                ps.view_angles.x = old_pitch + degs_sec * frametime;
                set_delta(ps, &mut delta, 0);
            }
        } else if old_pitch > pitch && old_pitch - pitch > degs_sec * frametime {
            ps.view_angles.x = old_pitch - degs_sec * frametime;
            set_delta(ps, &mut delta, 0);
        }
        let mwa = ps.ext.mounted_weapon_angles;
        let mut yaw_diff = ps.view_angles.y - mwa.y;
        if yaw_diff > 180.0 {
            yaw_diff -= 360.0;
        } else if yaw_diff < -180.0 {
            yaw_diff += 360.0;
        }
        if yaw_diff > 30.0 {
            ps.view_angles.y = angle_norm_180(mwa.y + 30.0);
            set_delta(ps, &mut delta, 1);
        } else if yaw_diff < -30.0 {
            ps.view_angles.y = angle_norm_180(mwa.y - 30.0);
            set_delta(ps, &mut delta, 1);
        }
        let mut pitch_diff = ps.view_angles.x - mwa.x;
        if pitch_diff > 180.0 {
            pitch_diff -= 360.0;
        } else if pitch_diff < -180.0 {
            pitch_diff += 360.0;
        }
        if pitch_diff > pitch_max - 10.0 {
            ps.view_angles.x = angle_norm_180(mwa.x + (pitch_max - 10.0));
            set_delta(ps, &mut delta, 0);
        } else if pitch_diff < -pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x - pitch_max);
            set_delta(ps, &mut delta, 0);
        }
    } else if ps.eflags.contains(EntityFlags::PRONE) {
        let mut pitch_max = 40.0_f32;
        let old_yaw = old.y;
        let mwa = ps.ext.mounted_weapon_angles;

        if weapon_has_all_types(ps.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET) {
            pitch_max = 20.0;
            let mut yaw_diff = ps.view_angles.y - mwa.y;
            if yaw_diff > 180.0 {
                yaw_diff -= 360.0;
            } else if yaw_diff < -180.0 {
                yaw_diff += 360.0;
            }
            if yaw_diff > 20.0 {
                ps.view_angles.y = angle_norm_180(mwa.y + 20.0);
                set_delta(ps, &mut delta, 1);
            } else if yaw_diff < -20.0 {
                ps.view_angles.y = angle_norm_180(mwa.y - 20.0);
                set_delta(ps, &mut delta, 1);
            }
        }

        let mut pitch_diff = ps.view_angles.x - mwa.x;
        if pitch_diff > 180.0 {
            pitch_diff -= 360.0;
        } else if pitch_diff < -180.0 {
            pitch_diff += 360.0;
        }
        if pitch_diff > pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x + pitch_max);
            set_delta(ps, &mut delta, 0);
        } else if pitch_diff < -pitch_max {
            ps.view_angles.x = angle_norm_180(mwa.x - pitch_max);
            set_delta(ps, &mut delta, 0);
        }

        // Check if we rotated into a wall with our legs or head; if so, nudge away or undo yaw.
        if ps.view_angles.y != old_yaw {
            let prone_wall_mask = tracemask & !(CONTENTS_BODY | CONTENTS_CORPSE);
            let legs_end = ps.origin + legs_collision_box_offset(ps.view_angles, ps.eflags);
            let legs_start = ps.origin + legs_collision_box_offset(old, ps.eflags);
            let tr = world.trace(
                legs_start,
                legs_end,
                PLAYER_LEGS_PRONE_MINS,
                PLAYER_LEGS_PRONE_MAXS,
                prone_wall_mask,
            );
            let probe = if tr.fraction != 1.0 || tr.start_solid || tr.all_solid {
                Some((legs_end - legs_start, tr.plane_normal))
            } else {
                let head_end = ps.origin + head_collision_box_offset(ps.view_angles, ps.eflags);
                let head_start = ps.origin + head_collision_box_offset(old, ps.eflags);
                let tr = world.trace(
                    head_start,
                    head_end,
                    PLAYER_HEAD_PRONE_MINS,
                    PLAYER_HEAD_PRONE_MAXS,
                    prone_wall_mask,
                );
                (tr.fraction != 1.0 || tr.start_solid || tr.all_solid)
                    .then_some((head_end - head_start, tr.plane_normal))
            };
            if let Some((d, n)) = probe {
                let bump = Vec3::new(d.x.abs() * n.x, d.y.abs() * n.y, d.z.abs() * n.z);
                let end = ps.origin + bump;
                let tr = pm_trace_all(ps, world, end, end, tracemask);
                if tr.fraction != 1.0 || tr.start_solid || tr.all_solid {
                    ps.view_angles.y = old_yaw;
                    set_delta(ps, &mut delta, 1);
                } else {
                    ps.origin = end;
                }
            }
        }
    }

    store(ps, &delta);
}

/// Exact `PmoveSingle`.
pub fn pmove_single_exact<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    let mut cmd = *input;
    pmove_single_cmd(ps, &mut cmd, world, config);
}

/// `PmoveSingle` on `pmove->cmd`: like the reference, modifications of the command (talk /
/// heavy-weapon / lean / jump-held clearing) are written back so the next `Pmove` slice of
/// the same usercmd sees them.
pub fn pmove_single_cmd<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &mut PmoveInput,
    world: &W,
    config: &PmoveConfig,
) {
    *input = pmove_single_core(ps, input, world, config);
}

#[allow(clippy::too_many_lines)]
fn pmove_single_core<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    input: &PmoveInput,
    world: &W,
    config: &PmoveConfig,
) -> PmoveInput {
    // `BG_AnimUpdatePlayerStateConditions`, first thing in `PmoveSingle`.
    if ps.view_height as f32 == ps.crouch_view_height {
        ps.eflags.insert(EntityFlags::CROUCHING);
    } else {
        ps.eflags.remove(EntityFlags::CROUCHING);
    }

    // `cg_pmove.tracemask` (`CG_PredictPlayerState`): corpses and spectators fly through bodies.
    let mut tracemask = if matches!(ps.pm_type, PmType::Dead | PmType::Spectator)
        || ps.persistant[PERS_TEAM] == TEAM_SPECTATOR
        || ps.pm_flags.contains(PmFlags::LIMBO)
    {
        MASK_PLAYERSOLID & !CONTENTS_BODY
    } else {
        MASK_PLAYERSOLID
    };
    if ps.pm_type == PmType::Dead {
        ps.eflags.insert(EntityFlags::DEAD);
    }

    ps.water_type = 0;
    ps.water_level = 0;

    // ET:Legacy: make server authoritative over stamina. Vanilla `etmain` never networks it, so
    // it continues from the predicted `pmext->sprintTime`.
    let sprint_time = if config.game.is_legacy() {
        ps.stats[STAT_SPRINTTIME] as f32
    } else {
        ps.ext.sprint_time
    };

    if ps.health() <= 0 {
        tracemask &= !CONTENTS_BODY;
        ps.eflags.remove(EntityFlags::ZOOMING);
    }

    let mut cmd = *input;
    // ET:Legacy-only: +activate with a lean key strafes unless `cg_activateLean` is set.
    if config.game.is_legacy() && !config.activate_lean && cmd.buttons.contains(Buttons::ACTIVATE) {
        if cmd.wbuttons.contains(WButtons::LEANLEFT) {
            cmd.right_move = -127;
            cmd.wbuttons.toggle(WButtons::LEANLEFT);
        } else if cmd.wbuttons.contains(WButtons::LEANRIGHT) {
            cmd.right_move = 127;
            cmd.wbuttons.toggle(WButtons::LEANRIGHT);
        }
    }

    if i32::from(cmd.forward_move).abs() > 64 || i32::from(cmd.right_move).abs() > 64 {
        cmd.buttons.remove(Buttons::WALKING);
    }

    ps.eflags
        .set(EntityFlags::TALK, cmd.buttons.contains(Buttons::TALK));

    ps.eflags.remove(EntityFlags::FIRING | EntityFlags::ZOOMING);
    if cmd.wbuttons.contains(WButtons::ZOOM)
        && ps.stats[STAT_HEALTH] >= 0
        && ps.weapon_delay == 0
        && ps.weaponstate == WeaponState::Ready as i32
        && ps.stats[STAT_KEYS] & (1 << INV_BINOCS) != 0
        && !weapon_has_type(ps.weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_SET)
        && !ps.is_mounted()
        && !ps.eflags.contains(EntityFlags::PRONE_MOVING)
        && ps.grenade_time_left == 0
    {
        ps.eflags.insert(EntityFlags::ZOOMING);
    }

    if !ps.pm_flags.contains(PmFlags::RESPAWNED)
        && ps.pm_type != PmType::Intermission
        && ps.pm_type != PmType::Noclip
        && pm_weapon_ammo_available(ps, config, ps.weapon) != 0
        && !ps.eflags.contains(EntityFlags::ZOOMING)
        && ps.leanf == 0.0
        && (ps.weaponstate == WeaponState::Ready as i32
            || ps.weaponstate == WeaponState::Firing as i32)
        && cmd.buttons.contains(Buttons::ATTACK)
        && !cmd.buttons.contains(Buttons::TALK)
    {
        ps.eflags.insert(EntityFlags::FIRING);
    }

    if ps.pm_flags.contains(PmFlags::RESPAWNED) {
        if ps.health() > 0
            && !cmd.wbuttons.contains(WButtons::RELOAD)
            && !cmd.buttons.contains(Buttons::ATTACK)
            && ps.weapon == cmd.weapon
        {
            ps.pm_flags.remove(PmFlags::RESPAWNED);
        }
        ps.ext.extend_prone_time = EXTENDEDPRONE_TIME;
    }

    if cmd.buttons.contains(Buttons::TALK) {
        cmd.buttons = Buttons::TALK;
        cmd.wbuttons = WButtons::empty();
        cmd.forward_move = 0;
        cmd.right_move = 0;
        cmd.up_move = 0;
        cmd.double_tap = 0;
    }
    if ps.persistant[PERS_HWEAPON_USE] != 0 {
        cmd.forward_move = 0;
        cmd.right_move = 0;
        cmd.up_move = 0;
    }

    let mut pml = Pml::new();
    pml.msec = (cmd.server_time - ps.command_time).clamp(1, 200);
    dbg(1, || {
        format!(
            "# slice t={} msec={} origin=({:.6} {:.6} {:.6}) vel=({:.6} {:.6} {:.6}) flags={:#x} ground={}",
            cmd.server_time,
            pml.msec,
            ps.origin.x,
            ps.origin.y,
            ps.origin.z,
            ps.velocity.x,
            ps.velocity.y,
            ps.velocity.z,
            ps.pm_flags.bits(),
            ps.ground_entity_num
        )
    });
    ps.command_time = cmd.server_time;
    pml.previous_origin = ps.origin;
    pml.previous_velocity = ps.velocity;
    pml.frametime = pml.msec as f32 * 0.001;

    let mut pm = Pm {
        ps,
        world,
        config,
        cmd,
        tracemask,
        pml,
        sprint_time,
        ladder_forward: false,
        ladder_vec: Vec3::ZERO,
    };

    if pm.ps.pm_type != PmType::Freeze && !pm.ps.pm_flags.contains(PmFlags::LIMBO) {
        let ft = pm.pml.frametime;
        let tm = pm.tracemask;
        update_view_angles(pm.ps, &pm.cmd, ft, pm.world, tm);
        pm.update_lean();
    }
    let (f, r, _) = angle_vectors(pm.ps.view_angles);
    pm.pml.forward = f;
    pm.pml.right = r;

    if pm.cmd.up_move < 10 {
        pm.ps.pm_flags.remove(PmFlags::JUMP_HELD);
    }

    if pm.cmd.forward_move < 0 {
        pm.ps.pm_flags.insert(PmFlags::BACKWARDS_RUN);
    } else if pm.cmd.forward_move > 0 || pm.cmd.right_move != 0 {
        pm.ps.pm_flags.remove(PmFlags::BACKWARDS_RUN);
    }

    if matches!(
        pm.ps.pm_type,
        PmType::Dead | PmType::Freeze | PmType::Intermission
    ) || pm
        .ps
        .pm_flags
        .intersects(PmFlags::LIMBO | PmFlags::TIME_LOCKPLAYER)
    {
        pm.cmd.forward_move = 0;
        pm.cmd.right_move = 0;
        pm.cmd.up_move = 0;
    }

    match pm.ps.pm_type {
        PmType::Spectator => {
            pm.check_duck();
            pm.fly_move();
            pm_drop_timers(pm.ps, pm.pml.msec);
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Noclip => {
            pm.noclip_move();
            pm_drop_timers(pm.ps, pm.pml.msec);
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Freeze | PmType::Intermission => {
            finish(pm.ps, &pm.cmd);
            return pm.cmd;
        }
        PmType::Normal => {
            if weapon_has_all_types(pm.ps.weapon, WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) {
                pm.cmd.forward_move = 0;
                pm.cmd.right_move = 0;
                pm.cmd.up_move = 0;
            }
        }
        PmType::Dead => {}
    }

    pm.set_water_level();
    pm.pml.previous_waterlevel = pm.ps.water_level;

    let locals = pm.pml.locals();
    if !pm_check_prone(pm.ps, &pm.cmd, pm.world, pm.config, &locals, pm.tracemask) {
        pm.check_duck();
    } else {
        // `PM_CheckProne` set the prone box in `ps.mins` / `ps.maxs`.
        pm.ps.maxs.z = PRONE_BODYHEIGHT_BBOX;
        pm.ps.view_height = PRONE_VIEWHEIGHT;
    }

    pm.ground_trace();

    if pm.ps.pm_type == PmType::Dead {
        pm.dead_move();
    } else {
        let locals = pm.pml.locals();
        pm_forced_weapon_switches(pm.ps, &pm.cmd, pm.config, &locals);
    }

    pm.check_ladder_move();
    pm_drop_timers(pm.ps, pm.pml.msec);

    if pm.pml.ladder {
        pm.ladder_move();
    } else if pm.ps.pm_flags.contains(PmFlags::TIME_WATERJUMP) {
        pm.water_jump_move();
    } else if pm.ps.water_level > 1 {
        pm.water_move();
    } else if !pm.ps.eflags.contains(EntityFlags::MOUNTEDTANK) {
        if pm.pml.walking {
            pm.walk_move();
        } else {
            pm.air_move();
        }
    } else {
        pm.ps.velocity = Vec3::ZERO;
        pm.ps.view_height = DEFAULT_VIEWHEIGHT;
    }

    pm.sprint();

    pm.ground_trace();
    pm.set_water_level();

    let locals = pm.pml.locals();
    let ground = pm.pml.ground();
    if pm.config.game.is_legacy() {
        pm_footsteps(pm.ps, &pm.cmd, &locals, &ground, pm.config);
        pm_weapon(pm.ps, &pm.cmd, pm.config, &locals, &ground);
    } else {
        // Vanilla `PmoveSingle` runs `PM_Weapon()` before `PM_Footsteps()`, which fixes the
        // order of their events in the `ps.events` ring.
        pm_weapon(pm.ps, &pm.cmd, pm.config, &locals, &ground);
        pm_footsteps(pm.ps, &pm.cmd, &locals, &ground, pm.config);
    }
    pm_water_events(pm.ps, &locals, pm.config.game);

    pm.finish_velocity();

    pm.store_sprint();
    dbg(1, || {
        let p = &pm.ps;
        format!(
            "# end origin=({:.6} {:.6} {:.6}) vel=({:.6} {:.6} {:.6}) flags={:#x} ground={}",
            p.origin.x,
            p.origin.y,
            p.origin.z,
            p.velocity.x,
            p.velocity.y,
            p.velocity.z,
            p.pm_flags.bits(),
            p.ground_entity_num
        )
    });
    let dummy = WP_DUMMY_MG42 as usize;
    pm.ps.ammo[dummy] = pm.ps.ext.weap_heat[dummy] as i32;
    finish(pm.ps, &pm.cmd);
    pm.cmd
}

fn finish(ps: &mut PmovePlayerState, cmd: &PmoveInput) {
    ps.old_buttons = cmd.buttons;
    ps.old_wbuttons = cmd.wbuttons;
}
