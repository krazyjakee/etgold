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

use crate::body::{pm_correct_all_solid, pm_trace_all, pm_trace_all_parts};
use crate::clipmap::{TraceResult, angle_vectors};
use crate::contents::{
    CONTENTS_SLIME, CONTENTS_SOLID, ENTITYNUM_NONE, MASK_WATER, SURF_LADDER, SURF_NOJUMPDELAY,
    SURF_SLICK, SURF_SNOW,
};
use crate::pm_debug::print as dbg;
use crate::pm_events::{EV_JUMP, bg_add_predictable_event, pm_crash_land, pm_set_movement_dir};
use crate::pmove::{
    Buttons, EXTENDEDPRONE_TIME, EntityFlags, GroundState, PM_JUMP_DELAY, PRONE_JUMP_DELAY_TIME,
    PmFlags, PmType, PmoveConfig, PmoveInput, PmoveLocals, PmovePlayerState, PmoveWorld,
    snap_vector,
};
use crate::slide::{OVERCLIP, pm_clip_velocity, pm_slide_move, pm_step_slide_move};
use crate::weapon::{
    ANIM_TOGGLEBIT, SK_HEAVY_WEAPONS, WEAP_ALTSWITCHFROM, WEAP_ALTSWITCHTO, WEAPON_TYPE_MORTAR,
    WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, WeaponState, weapon_entry, weapon_has_all_types,
    weapon_has_type,
};
use crate::wet_move::{PRONE_VIEWHEIGHT, PW_ADRENALINE, STAND_MAXS, STAND_MINS, STAT_SPRINTTIME};

mod single;
mod view;

pub use single::pmove_single_cmd;
pub use view::update_view_angles;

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
const SPRINTTIME: f32 = 20000.0;
const DEFAULT_VIEWHEIGHT: i32 = 40;
const PRONE_BODYHEIGHT_BBOX: f32 = 16.0;
/// Degrees per second.
const MG42_YAWSPEED: f32 = 300.0;
const LEAN_MAX: f32 = 28.0;
const LEAN_TIME_TO: f32 = 200.0;
const LEAN_TIME_FR: f32 = 300.0;
const TRACE_LADDER_DIST: f32 = 48.0;
const STAT_DEAD_YAW: usize = 2;
const STAT_PS_FLAGS: usize = 6;
const STAT_LEAN_LEFT: i32 = 0x1;
const STAT_LEAN_RIGHT: i32 = 0x2;
const PW_NOFATIGUE: usize = 4;
const SK_BATTLE_SENSE: usize = 0;
const SK_BATTLE_SENSE_STAMINA_RECHARGE: i32 = 2;
const SK_SOLDIER_DEXTERITY: i32 = 3;
/// Same bit as `EF_SPINNING` in `bg_public.h`.
const EF_BREATH: u32 = 0x0000_0100;
const WP_FLAMETHROWER: i32 = 6;

// q_math helpers with the reference evaluation order.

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

// pml_t / pmove_t.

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
            if self.config.etjump_surface_jump_delay {
                // ETJump `hasJustStoodUp()`: standing from prone sets `prone_time = -now` and
                // `jump_time = now - PRONE_JUMP_DELAY_TIME`, enforcing the 200 ms post-prone
                // jump block even on `SURF_NOJUMPDELAY` surfaces or `nojumpdelay` maps.
                let just_stood_up = self.ps.ext.prone_time < 0
                    && self
                        .ps
                        .ext
                        .prone_time
                        .wrapping_neg()
                        .wrapping_sub(self.ps.ext.jump_time)
                        == PRONE_JUMP_DELAY_TIME;
                if just_stood_up {
                    return false;
                }
                let surf_no_delay = self.pml.ground_trace.surface_flags & SURF_NOJUMPDELAY != 0;
                let blocked = if self.config.worldspawn_no_jump_delay {
                    surf_no_delay
                } else {
                    !surf_no_delay
                };
                if blocked {
                    return false;
                }
            } else {
                return false;
            }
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
            // Both vanilla W:ET and ETJump only deduct jump stamina when at least `PM_JUMP_DELAY`
            // (850 ms) has elapsed since `pmext->jumpTime`; rapid rejumps under 850 ms cost no
            // stamina. ETJump updates `pmext->jumpTime` on every jump unless `jump_delay_bug` is
            // enabled (`solstice` / `stonehalls2`).
            let past_delay = self.cmd.server_time - self.ps.ext.jump_time >= PM_JUMP_DELAY;
            if past_delay {
                self.sprint_time -= 2500.0;
                if self.sprint_time < 0.0 {
                    self.sprint_time = 0.0;
                }
            }
            if past_delay || !self.config.jump_delay_bug {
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
fn set_water_level<W: PmoveWorld + ?Sized>(ps: &mut PmovePlayerState, world: &W) {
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
