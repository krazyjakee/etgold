//! Render view (`cg_view.c` `CG_CalcViewValues` / `CG_CalcFov` / `CG_Zoom`): ET:Legacy Hor+
//! widescreen FOV, `cg_bobbing` view bob, damage kick (`CG_DamageFeedback`), `EV_SHAKE` camera
//! shake, third-person and death cameras, binocular / scope zoom with `zoomin` / `zoomout`
//! stepping, scoped mouse sensitivity and mounted-weapon FOV (Issues #71 and #74).
//!
//! Angles are id Tech 3 `[pitch, yaw, roll]` degrees in native Z-up space.

use std::f32::consts::PI;

use etgold_net::PlayerState;
use etgold_physics::weapon::{
    VIEWLOCK_JITTER, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_RIFLE, WEAPON_TYPE_SCOPED,
    WEAPON_TYPE_SET,
};
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, CompositeWorld, EntityFlags, MASK_SOLID,
    PERS_HWEAPON_USE, PmFlags, PmoveWorld, STAT_HEALTH, angle_vectors, weapon_entry,
    weapon_has_all_types,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::weapons::{WeaponId, zoom_limits};

/// `DAMAGE_DEFLECT_TIME`: ms for a damage kick to reach full deflection.
pub const DAMAGE_DEFLECT_TIME: i32 = 100;
/// `DAMAGE_RETURN_TIME`: ms for the view to return to centre after the deflection.
pub const DAMAGE_RETURN_TIME: i32 = 400;
/// `ZOOM_TIME`: binocular zoom in/out transition in ms.
pub const ZOOM_TIME: f32 = 150.0;
/// `FOCUS_DISTANCE` of the third-person camera.
pub const FOCUS_DISTANCE: f32 = 400.0;
/// FOV of stationary / bipod-deployed machineguns.
pub const MOUNTED_MG_FOV: f32 = 55.0;
/// FOV while manning a tank-mounted machinegun.
pub const MOUNTED_TANK_FOV: f32 = 75.0;
/// `cg_fov` clamp outside `developer` mode.
pub const FOV_MIN: f32 = 75.0;
/// `cg_fov` clamp outside `developer` mode.
pub const FOV_MAX: f32 = 160.0;
/// `STEP_TIME`: ms to smooth out a stair step (`cg.stepChange`).
pub const STEP_TIME: i32 = 200;
/// `MAX_STEP_CHANGE`: largest accumulated stair step smoothed (units).
pub const MAX_STEP_CHANGE: f32 = 32.0;
/// `LAND_DEFLECT_TIME`: ms for a landing to dip the view fully (`cg.landChange`).
pub const LAND_DEFLECT_TIME: i32 = 150;
/// `LAND_RETURN_TIME`: ms for the view to rise back after a landing dip.
pub const LAND_RETURN_TIME: i32 = 300;
/// `DUCK_TIME`: ms to smooth out a crouch / stand viewheight change (`cg.duckChange`).
pub const DUCK_TIME: i32 = 100;
/// `PRONE_TIME`: ms to smooth out a prone viewheight change (`cg.duckChange`).
pub const PRONE_TIME: i32 = 500;

const PERS_SPAWN_COUNT: usize = 4;

const ZOOM_PITCH_AMPLITUDE: f32 = 0.13;
const ZOOM_PITCH_FREQUENCY: f32 = 0.24;
const ZOOM_PITCH_MIN_AMPLITUDE: f32 = 0.1;
const ZOOM_YAW_AMPLITUDE: f32 = 0.7;
const ZOOM_YAW_FREQUENCY: f32 = 0.12;
const ZOOM_YAW_MIN_AMPLITUDE: f32 = 0.2;
const WAVE_AMPLITUDE: f32 = 1.0;
const WAVE_FREQUENCY: f32 = 0.4;
const STAT_DEAD_YAW: usize = 2;
const VIEWLOCK_MEDIC: i32 = 7;
const PM_INTERMISSION: i32 = 5;
const PM_DEAD: i32 = 3;
const PM_FREEZE: i32 = 4;

/// `SHORT2ANGLE`.
#[must_use]
pub fn short_to_angle(x: i32) -> f32 {
    x as f32 * (360.0 / 65536.0)
}

/// ET:Legacy automatic widescreen FOV (`CG_CalcFov`): `fov_x` is specified for 4:3 and widened
/// to the viewport (Hor+), then `fov_y` follows for square pixels. Returns `(fov_x, fov_y)`.
#[must_use]
pub fn hor_plus_fov(fov_x_deg: f32, width: f32, height: f32) -> (f32, f32) {
    let (width, height) = (width.max(1.0), height.max(1.0));
    let fov_x = ((fov_x_deg * PI / 360.0).tan() * 0.75 * width / height).atan() * 360.0 / PI;
    let x = width / (fov_x / 360.0 * PI).tan();
    let fov_y = height.atan2(x) * 360.0 / PI;
    (fov_x, fov_y)
}

/// View cvars (`cg_cvars.c` defaults).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewSettings {
    /// `cg_fov` (default `90`, clamped to `75..=160` unless `developer`).
    pub fov: f32,
    /// `cg_bobbing` (default `0`): scales view bob, run pitch and roll.
    pub bobbing: f32,
    /// `cg_thirdPerson` (default `0`; `2` focuses on the player origin).
    pub third_person: i32,
    /// `cg_thirdPersonRange` (default `80`).
    pub third_person_range: f32,
    /// `cg_thirdPersonAngle` (default `0`).
    pub third_person_angle: f32,
    /// `cg_zoomDefaultSniper` (default `20`).
    pub zoom_default_sniper: f32,
    /// `cg_zoomStepSniper` (default `2`).
    pub zoom_step_sniper: f32,
    /// `cg_scopedSensitivityScaler` (default `0.6`).
    pub scoped_sensitivity_scaler: f32,
    /// `developer`: lifts the `cg_fov` clamp.
    pub developer: bool,
    /// ET:Legacy `cg_weapzoomFov` (default `75`, clamped to `75..=160` unless `developer`).
    #[serde(default = "default_weapzoom_fov")]
    pub weapzoom_fov: f32,
    /// `cg_weapzoomInTimeMs` (default `100`).
    #[serde(default = "default_weapzoom_time")]
    pub weapzoom_in_time_ms: i32,
    /// `cg_weapzoomOutTimeMs` (default `100`).
    #[serde(default = "default_weapzoom_time")]
    pub weapzoom_out_time_ms: i32,
    /// `cg_weapzoomSensitivityScale` (default `1.0`).
    #[serde(default = "default_weapzoom_scale")]
    pub weapzoom_sensitivity_scale: f32,
    /// `cg_weapzoomSensitivityOverride` (default `0` = derive from the FOV ratio).
    #[serde(default)]
    pub weapzoom_sensitivity_override: f32,
    /// Render viewport width in pixels (`cgs.glconfig.vidWidth`).
    pub viewport_width: f32,
    /// Render viewport height in pixels (`cgs.glconfig.vidHeight`).
    pub viewport_height: f32,
}

impl Default for ViewSettings {
    fn default() -> Self {
        Self {
            fov: 90.0,
            bobbing: 0.0,
            third_person: 0,
            third_person_range: 80.0,
            third_person_angle: 0.0,
            zoom_default_sniper: 20.0,
            zoom_step_sniper: 2.0,
            scoped_sensitivity_scaler: 0.6,
            developer: false,
            weapzoom_fov: default_weapzoom_fov(),
            weapzoom_in_time_ms: default_weapzoom_time(),
            weapzoom_out_time_ms: default_weapzoom_time(),
            weapzoom_sensitivity_scale: default_weapzoom_scale(),
            weapzoom_sensitivity_override: 0.0,
            viewport_width: 640.0,
            viewport_height: 480.0,
        }
    }
}

/// Per-frame inputs of [`ViewState::calc_view`].
#[derive(Debug, Clone, Copy)]
pub struct ViewInput<'a> {
    /// `cg.predictedPlayerState` (or the interpolated one while following).
    pub ps: &'a PlayerState,
    /// `cg.snap->ps`.
    pub snap_ps: &'a PlayerState,
    /// `cg.time`.
    pub time: i32,
    /// Sub-millisecond fraction of [`Self::time`] in `[0.0, 1.0)` for smooth high-refresh view
    /// transitions (stair steps, landing dips, crouch/prone viewheight).
    pub sub_ms: f32,
    /// `cg.frametime` in ms.
    pub frametime_ms: i32,
    /// Player origin including prediction error decay (no view height).
    pub origin: Vec3,
    /// `cg.weaponSelect` (the snapshot weapon is used while following).
    pub weapon_select: i32,
    /// `cg.demoPlayback`.
    pub demo_playback: bool,
    /// Lerp origin of `ps.viewlocked_entNum` (medic to look at, mounted gun), if visible.
    pub viewlock_target: Option<Vec3>,
}

/// Result of [`ViewState::calc_view`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewOutput {
    /// `cg.refdef.vieworg`.
    pub origin: Vec3,
    /// `cg.refdefViewAngles`.
    pub angles: Vec3,
    /// `refdef.fov_x` after the Hor+ correction.
    pub fov_x: f32,
    /// `refdef.fov_y`.
    pub fov_y: f32,
    /// `cg.zoomSensitivity`: multiply mouse deltas by this.
    pub zoom_sensitivity: f32,
    /// `cg.renderingThirdPerson` (third-person or death camera).
    pub third_person: bool,
    /// `cg.zoomed`: sniper scope view.
    pub scoped: bool,
    /// `cg.zoomedBinoc`: binocular view.
    pub binoculars: bool,
    /// `RDF_UNDERWATER`.
    pub underwater: bool,
}

const fn default_weapzoom_fov() -> f32 {
    75.0
}

const fn default_weapzoom_time() -> i32 {
    100
}

const fn default_weapzoom_scale() -> f32 {
    1.0
}

/// ET:Legacy `+weapzoom` state (`cg.weapzoom*`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct WeapZoom {
    /// `cg.weapzoomActive` (`+weapzoom` held / `toggleweapzoom`).
    pub active: bool,
    was_active: bool,
    start_fov: f32,
    current_fov: f32,
    start_valid: bool,
    time: i32,
    /// `cg.weapzoomLerp`: `0` = off, `1` = fully zoomed.
    pub lerp: f32,
}

/// Camera state carried across frames (`cg.zoom*`, `cg.bob*`, `cg.v_dmg_*`, `cg.cameraShake*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    /// View cvars.
    pub settings: ViewSettings,
    /// `cg.zoomed` (scoped rifle).
    pub zoomed: bool,
    /// `cg.zoomedBinoc`.
    pub zoomed_binoc: bool,
    /// `cg.zoomTime`.
    pub zoom_time: i32,
    /// `cg.zoomval`: current zoom FOV (`0` = not zoomed).
    pub zoom_val: f32,
    /// `cg.zoomSensitivity`.
    pub zoom_sensitivity: f32,
    /// `cg.damageTime` (`0` = no active kick).
    pub damage_time: i32,
    /// `cg.v_dmg_pitch`.
    pub v_dmg_pitch: f32,
    /// `cg.v_dmg_roll`.
    pub v_dmg_roll: f32,
    last_fov: f32,
    bobcycle: i32,
    bobfracsin: f32,
    lastvalid_bobcycle: i32,
    lastvalid_bobfracsin: f32,
    xyspeed: f32,
    shake_scale: f32,
    shake_length: f32,
    shake_time: i32,
    shake_phase: f32,
    last_damage_event: Option<(i32, i32)>,
    rng: u32,
    /// `cg.stepChange`.
    #[serde(default)]
    step_change: f32,
    /// `cg.stepTime`.
    #[serde(default)]
    step_time: i32,
    /// Sub-millisecond fraction of `step_time`.
    #[serde(default)]
    step_time_sub: f32,
    /// `cg.landChange`.
    #[serde(default)]
    land_change: f32,
    /// `cg.landTime`.
    #[serde(default)]
    land_time: i32,
    /// Sub-millisecond fraction of `land_time`.
    #[serde(default)]
    land_time_sub: f32,
    /// `cg.duckChange`: viewheight delta smoothed over `DUCK_TIME` / `PRONE_TIME`.
    #[serde(default)]
    duck_change: f32,
    /// `cg.duckTime`: timestamp (`cg.time`) when `duck_change` began.
    #[serde(default)]
    duck_time: i32,
    /// Sub-millisecond fraction of `duck_time`.
    #[serde(default)]
    duck_time_sub: f32,
    /// Duration (`DUCK_TIME` or `PRONE_TIME`) of the active `duck_change` transition.
    #[serde(default)]
    duck_duration: i32,
    /// Last `(client_num, spawn_count, viewheight)` seen by `check_viewheight`.
    #[serde(default)]
    last_viewheight: Option<(i32, i32, i32)>,
    /// ET:Legacy `+weapzoom`.
    #[serde(default)]
    pub weapzoom: WeapZoom,
}

/// Eye-height reaction to a local playerstate event (`CG_EntityEvent` for the predicted
/// client).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewHeightEvent {
    /// `EV_STEP_4` .. `EV_STEP_16`: stepped up this many units (`cg.stepChange`).
    Step(i32),
    /// `EV_FALL_SHORT` / `EV_FALL_DMG_*`: landing dip in units (`cg.landChange`, negative).
    Land(i32),
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            settings: ViewSettings::default(),
            zoomed: false,
            zoomed_binoc: false,
            zoom_time: 0,
            zoom_val: 0.0,
            zoom_sensitivity: 1.0,
            damage_time: 0,
            v_dmg_pitch: 0.0,
            v_dmg_roll: 0.0,
            last_fov: 90.0,
            bobcycle: 0,
            bobfracsin: 0.0,
            lastvalid_bobcycle: 0,
            lastvalid_bobfracsin: 0.0,
            xyspeed: 0.0,
            shake_scale: 0.0,
            shake_length: 0.0,
            shake_time: 0,
            shake_phase: 0.0,
            last_damage_event: None,
            rng: 0x2545_f491,
            step_change: 0.0,
            step_time: 0,
            step_time_sub: 0.0,
            land_change: 0.0,
            land_time: 0,
            land_time_sub: 0.0,
            duck_change: 0.0,
            duck_time: 0,
            duck_time_sub: 0.0,
            duck_duration: 0,
            last_viewheight: None,
            weapzoom: WeapZoom::default(),
        }
    }
}

fn is_following(snap_ps: &PlayerState) -> bool {
    PmFlags::from_bits_truncate(snap_ps.pm_flags as u32).contains(PmFlags::FOLLOW)
}

fn eflags(ps: &PlayerState) -> EntityFlags {
    EntityFlags::from_bits_truncate(ps.e_flags as u32)
}

#[inline]
fn sanitize_sub_ms(sub_ms: f32) -> f32 {
    if sub_ms.is_finite() && sub_ms > 0.0 {
        sub_ms
    } else {
        0.0
    }
}

impl ViewState {
    /// Forget level state, keeping the cvar configuration.
    pub fn reset(&mut self) {
        *self = Self {
            settings: self.settings,
            ..Self::default()
        };
    }

    /// `SNAPFLAG_SERVERCOUNT` flip (`CG_ReadNextSnapshot`): the server restarted, cancel
    /// transient kicks.
    pub fn on_server_restart(&mut self) {
        self.damage_time = 0;
        self.last_damage_event = None;
        self.clear_step();
        self.clear_duck();
        self.last_viewheight = None;
    }

    /// `crandom()` in `-1.0..=1.0` (deterministic xorshift).
    fn crandom(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    // -- damage kick ---------------------------------------------------------------------------

    /// `CG_DamageFeedback`: start a view kick away from the damage direction.
    pub fn damage_feedback(
        &mut self,
        yaw_byte: i32,
        pitch_byte: i32,
        damage: i32,
        health: i32,
        view_angles: Vec3,
        time: i32,
    ) {
        let scale = if health < 40 {
            1.0
        } else {
            40.0 / health as f32
        };
        let kick = (damage as f32 * scale).clamp(5.0, 10.0);
        if yaw_byte == 255 && pitch_byte == 255 {
            self.v_dmg_roll = 0.0;
            self.v_dmg_pitch = -kick;
        } else {
            let angles = Vec3::new(
                pitch_byte as f32 / 255.0 * 360.0,
                yaw_byte as f32 / 255.0 * 360.0,
                0.0,
            );
            let dir = -angle_vectors(angles).0;
            let (forward, right, _) = angle_vectors(view_angles);
            let front = dir.dot(forward);
            let left = dir.dot(-right);
            self.v_dmg_roll = kick * left;
            self.v_dmg_pitch = -kick * front;
        }
        self.damage_time = time;
    }

    /// `CG_TransitionPlayerState` damage check: a new `damageEvent` with a non-zero count kicks.
    /// The first state seen (or a follow switch) only primes the tracker.
    pub fn check_damage(&mut self, ps: &PlayerState, view_angles: Vec3, time: i32) {
        let key = (ps.client_num, ps.damage_event);
        let prev = self.last_damage_event.replace(key);
        if let Some((client, event)) = prev
            && client == ps.client_num
            && event != ps.damage_event
            && ps.damage_count != 0
        {
            self.damage_feedback(
                ps.damage_yaw,
                ps.damage_pitch,
                ps.damage_count,
                i32::from(ps.stats[STAT_HEALTH]),
                view_angles,
                time,
            );
        }
    }

    /// Current damage kick `(pitch, roll)` offsets (`CG_OffsetFirstPersonView`).
    #[must_use]
    pub fn damage_kick(&self, time: i32) -> (f32, f32) {
        if self.damage_time == 0 {
            return (0.0, 0.0);
        }
        let elapsed = (time - self.damage_time) as f32;
        let ratio = if elapsed < DAMAGE_DEFLECT_TIME as f32 {
            elapsed.max(0.0) / DAMAGE_DEFLECT_TIME as f32
        } else {
            1.0 - (elapsed - DAMAGE_DEFLECT_TIME as f32) / DAMAGE_RETURN_TIME as f32
        };
        if ratio <= 0.0 {
            return (0.0, 0.0);
        }
        (ratio * self.v_dmg_pitch, ratio * self.v_dmg_roll)
    }

    // -- step / landing smoothing --------------------------------------------------------------

    /// Cancels any active stair-step smoothing (teleport, respawn, follow switch, restart).
    pub fn clear_step(&mut self) {
        self.step_change = 0.0;
        self.step_time_sub = 0.0;
    }

    /// Smooths an exact upward stair / slope step (`step` units) over [`STEP_TIME`] (`200 ms`),
    /// capped at [`MAX_STEP_CHANGE`] (`32` units), and returns the exact vertical delta absorbed
    /// into `cg.stepChange` (`new_step_change - remaining_old_step`).
    ///
    /// Callers using sub-tick position interpolation (`LocalTickInterp` online or
    /// `prev_origin.lerp(origin, alpha)` offline) must lift their cached previous-tick Z by the
    /// returned amount so the smoothed eye stays continuous at `alpha = 0` instead of plunging
    /// downward before the tick lerp catches up.
    pub fn on_step(&mut self, step: f32, time: i32, sub_ms: f32, interpolated: bool) -> f32 {
        if interpolated || !step.is_finite() || step <= 0.0 {
            return 0.0;
        }
        let sub = sanitize_sub_ms(sub_ms);
        // Stepping up before a previous step completed keeps the rest of it.
        let delta = (time - self.step_time) as f32 + (sub - self.step_time_sub);
        let old_step = if (0.0..STEP_TIME as f32).contains(&delta) {
            self.step_change * (STEP_TIME as f32 - delta) / STEP_TIME as f32
        } else {
            0.0
        };
        let next = (old_step + step).min(MAX_STEP_CHANGE);
        let absorbed = (next - old_step).max(0.0);
        self.step_change = next;
        self.step_time = time;
        self.step_time_sub = sub;
        absorbed
    }

    /// Starts a landing dip (`cg.landChange`, negative units) at `time + sub_ms`.
    pub fn on_land(&mut self, change: f32, time: i32, sub_ms: f32) {
        if !change.is_finite() {
            return;
        }
        self.land_change = change;
        self.land_time = time;
        self.land_time_sub = sanitize_sub_ms(sub_ms);
    }

    /// `CG_EntityEvent` `EV_STEP_*` / `EV_FALL_*` for the predicted client: smooth stair steps
    /// (`cg.stepChange`, skipped when the playerstate is `interpolated`: demo playback,
    /// following or `cg_nopredict`) and start a landing dip (`cg.landChange`).
    pub fn on_view_height_event(&mut self, event: ViewHeightEvent, time: i32, interpolated: bool) {
        match event {
            ViewHeightEvent::Step(step) => {
                self.on_step(step as f32, time, 0.0, interpolated);
            }
            ViewHeightEvent::Land(change) => {
                self.on_land(change as f32, time, 0.0);
            }
        }
    }

    /// `CG_OffsetFirstPersonView` fall height and `CG_StepOffset` at integer `time` (`cg.time`).
    pub fn step_and_land_offset(&mut self, time: i32) -> f32 {
        self.step_and_land_offset_sub(time, 0.0)
    }

    /// `CG_OffsetFirstPersonView` fall height and `CG_StepOffset` at `time + sub_ms`: the
    /// vertical eye offset of the landing dip and the remaining stair step so high-refresh
    /// renders glide continuously between physics ticks.
    pub fn step_and_land_offset_sub(&mut self, time: i32, sub_ms: f32) -> f32 {
        let sub = sanitize_sub_ms(sub_ms);
        let mut z = 0.0;

        let land_delta = (time - self.land_time) as f32 + (sub - self.land_time_sub);
        if land_delta < 0.0 {
            self.land_time = time - (LAND_DEFLECT_TIME + LAND_RETURN_TIME);
            self.land_time_sub = 0.0;
            self.land_change = 0.0;
        } else if land_delta < LAND_DEFLECT_TIME as f32 {
            z += self.land_change * (land_delta / LAND_DEFLECT_TIME as f32);
        } else if land_delta < (LAND_DEFLECT_TIME + LAND_RETURN_TIME) as f32 {
            let f = 1.0 - (land_delta - LAND_DEFLECT_TIME as f32) / LAND_RETURN_TIME as f32;
            z += self.land_change * f;
        }

        let step_delta = (time - self.step_time) as f32 + (sub - self.step_time_sub);
        if step_delta < 0.0 {
            self.step_time = time;
            self.step_time_sub = sub;
            self.step_change = 0.0;
        } else if step_delta < STEP_TIME as f32 && self.step_change != 0.0 {
            z -= self.step_change * (STEP_TIME as f32 - step_delta) / STEP_TIME as f32;
        }
        z
    }

    // -- crouch / prone viewheight smoothing ---------------------------------------------------

    /// Cancels any active crouch / prone viewheight transition (teleport, respawn, follow switch).
    pub fn clear_duck(&mut self) {
        self.duck_change = 0.0;
        self.duck_duration = 0;
        self.duck_time_sub = 0.0;
    }

    /// Starts (or seamlessly retargets) a crouch / prone viewheight transition
    /// (`CG_TransitionPlayerState` `cg.duckChange` / `cg.duckTime`).
    ///
    /// Preserves the remaining offset if a previous transition is still in flight so rapid
    /// stance reversals (e.g. stand -> crouch -> stand or crouch -> prone) never pop.
    pub fn on_viewheight_change(
        &mut self,
        prev_viewheight: i32,
        new_viewheight: i32,
        prone: bool,
        time: i32,
    ) {
        self.on_viewheight_change_sub(prev_viewheight, new_viewheight, prone, time, 0.0);
    }

    /// Sub-millisecond variant of [`Self::on_viewheight_change`].
    pub fn on_viewheight_change_sub(
        &mut self,
        prev_viewheight: i32,
        new_viewheight: i32,
        prone: bool,
        time: i32,
        sub_ms: f32,
    ) {
        if prev_viewheight == new_viewheight {
            return;
        }
        let sub = sanitize_sub_ms(sub_ms);
        let prev_offset = if self.duck_duration > 0 && self.duck_change != 0.0 {
            let delta = (time - self.duck_time) as f32 + (sub - self.duck_time_sub);
            let dur = self.duck_duration as f32;
            if delta >= 0.0 && delta < dur {
                -self.duck_change * (dur - delta) / dur
            } else {
                0.0
            }
        } else {
            0.0
        };
        self.duck_change = (new_viewheight - prev_viewheight) as f32 - prev_offset;
        self.duck_time = time;
        self.duck_time_sub = sub;
        self.duck_duration = if prone { PRONE_TIME } else { DUCK_TIME };
    }

    /// `CG_TransitionPlayerState` viewheight check: detects changes in `ps.viewheight` and
    /// triggers `DUCK_TIME` / `PRONE_TIME` eye smoothing. First state, teleports, follow-target
    /// switches and respawns only prime the tracker without smoothing.
    pub fn check_viewheight(&mut self, ps: &PlayerState, time: i32, teleported: bool) {
        self.check_viewheight_sub(ps, time, 0.0, teleported);
    }

    /// Sub-millisecond variant of [`Self::check_viewheight`].
    pub fn check_viewheight_sub(
        &mut self,
        ps: &PlayerState,
        time: i32,
        sub_ms: f32,
        teleported: bool,
    ) {
        let spawn_count = i32::from(ps.persistant[PERS_SPAWN_COUNT]);
        let next = (ps.client_num, spawn_count, ps.viewheight);
        let prev = self.last_viewheight.replace(next);
        if teleported {
            self.clear_step();
            self.clear_duck();
            return;
        }
        let Some((prev_client, prev_spawn, prev_vh)) = prev else {
            return;
        };
        if prev_client != ps.client_num || prev_spawn != spawn_count {
            self.clear_step();
            self.clear_duck();
            return;
        }
        if prev_vh != ps.viewheight {
            let prone = eflags(ps).contains(EntityFlags::PRONE);
            self.on_viewheight_change_sub(prev_vh, ps.viewheight, prone, time, sub_ms);
        }
    }

    /// `CG_OffsetFirstPersonView` crouch / prone eye offset at integer `time` (`cg.time`).
    pub fn duck_offset(&mut self, prone: bool, time: i32) -> f32 {
        self.duck_offset_sub(prone, time, 0.0)
    }

    /// `CG_OffsetFirstPersonView` crouch / prone eye offset at `time + sub_ms` (used by
    /// decoupled fixed-tick offline physics and high-refresh online renders).
    pub fn duck_offset_sub(&mut self, prone: bool, time: i32, sub_ms: f32) -> f32 {
        let duration = if prone { PRONE_TIME } else { DUCK_TIME };
        let sub = sanitize_sub_ms(sub_ms);
        let delta = (time - self.duck_time) as f32 + (sub - self.duck_time_sub);
        if delta < 0.0 {
            self.duck_time = time - duration;
            self.clear_duck();
            return 0.0;
        }
        let dur = duration as f32;
        if delta < dur && self.duck_change != 0.0 {
            -self.duck_change * (dur - delta) / dur
        } else {
            0.0
        }
    }

    // -- camera shake --------------------------------------------------------------------------

    /// `CG_StartShakeCamera`.
    pub fn start_shake(&mut self, scale: f32, time: i32) {
        self.shake_scale = scale;
        self.shake_length = 1000.0 * scale * scale;
        self.shake_time = time + self.shake_length as i32;
        self.shake_phase = self.crandom() * PI;
    }

    /// `EV_SHAKE`: shake when within `radius` (`onFireStart`) of the explosion.
    pub fn on_shake_event(
        &mut self,
        view_origin: Vec3,
        event_origin: Vec3,
        radius: i32,
        time: i32,
    ) {
        if radius <= 0 {
            return;
        }
        let len = view_origin.distance(event_origin);
        if len > radius as f32 {
            return;
        }
        self.start_shake((1.0 - len / radius as f32).min(1.0), time);
    }

    /// `CG_ShakeCamera` offset added to the view origin (decays linearly to zero).
    #[must_use]
    pub fn shake_offset(&mut self, time: i32) -> Vec3 {
        if time > self.shake_time || self.shake_length <= 0.0 {
            self.shake_scale = 0.0;
            return Vec3::ZERO;
        }
        let x = (self.shake_time - time) as f32 / self.shake_length;
        let amp = x * 6.0 * self.shake_scale;
        Vec3::new(
            (PI * 8.0 * 13.0 + self.shake_phase).sin() * amp,
            (PI * 17.0 * x + self.shake_phase).sin() * amp,
            (PI * 7.0 * x + self.shake_phase).cos() * amp,
        )
    }

    // -- zoom ----------------------------------------------------------------------------------

    /// `CG_AdjustZoomVal`.
    pub fn adjust_zoom_val(&mut self, val: f32, zoom_out: f32, zoom_in: f32) {
        self.zoom_val = (self.zoom_val + val).min(zoom_out).max(zoom_in);
    }

    fn zoom_step(&mut self, weapon: i32, step: f32) {
        // FG42 scope is `WEAPON_TYPE_SMG` and has no adjustable zoom.
        if weapon_has_all_types(weapon, WEAPON_TYPE_SCOPED | WEAPON_TYPE_RIFLE) {
            let (out, inn) = WeaponId::from_i32(weapon).map_or((0.0, 0.0), zoom_limits);
            self.adjust_zoom_val(step, out, inn);
        } else if self.zoomed_binoc {
            let (out, inn) = zoom_limits(WeaponId::Binoculars);
            self.adjust_zoom_val(step, out, inn);
        }
    }

    /// `zoomin` (`CG_ZoomIn_f`): narrow the scope by `cg_zoomStepSniper`. `weapon` is the local
    /// entity's weapon.
    pub fn zoom_in(&mut self, weapon: i32) {
        self.zoom_step(weapon, -self.settings.zoom_step_sniper);
    }

    /// `zoomout` (`CG_ZoomOut_f`).
    pub fn zoom_out(&mut self, weapon: i32) {
        self.zoom_step(weapon, self.settings.zoom_step_sniper);
    }

    /// `CG_ZoomRequired`: with `cg_useWeapsForZoom`, `weapnext` / `weapprev` zoom while zoomed.
    pub fn zoom_required(
        &mut self,
        is_next_weap: bool,
        use_weaps_for_zoom: i32,
        weapon: i32,
    ) -> bool {
        if self.zoom_val == 0.0 {
            return false;
        }
        let (zoom_in_mode, zoom_out_mode) = if is_next_weap { (1, 2) } else { (2, 1) };
        if use_weaps_for_zoom == zoom_in_mode {
            self.zoom_in(weapon);
            return true;
        }
        if use_weaps_for_zoom == zoom_out_mode {
            self.zoom_out(weapon);
            return true;
        }
        false
    }

    fn clear_zoom(&mut self) {
        self.zoomed_binoc = false;
        self.zoomed = false;
        self.zoom_time = 0;
        self.zoom_val = 0.0;
    }

    /// `CG_Zoom`: enter / leave binocular (`EF_ZOOMING`) and scope zoom.
    pub fn update_zoom(&mut self, input: &ViewInput<'_>, third_person: bool) {
        if third_person {
            self.clear_zoom();
            return;
        }
        let following = is_following(input.snap_ps) || input.demo_playback;
        let (weapon, e_flags) = if following {
            (input.snap_ps.weapon, input.snap_ps.e_flags)
        } else {
            (input.weapon_select, input.ps.e_flags)
        };
        let zooming =
            EntityFlags::from_bits_truncate(e_flags as u32).contains(EntityFlags::ZOOMING);
        if i32::from(input.ps.stats[STAT_HEALTH]) <= 0 && !is_following(input.snap_ps) {
            self.clear_zoom();
        } else if zooming {
            if self.zoomed_binoc {
                return;
            }
            let (out, inn) = zoom_limits(WeaponId::Binoculars);
            self.zoomed_binoc = true;
            self.zoom_time = input.time;
            self.zoom_val = self.settings.zoom_default_sniper.clamp(inn, out);
        } else if weapon_entry(weapon).kind & WEAPON_TYPE_SCOPED != 0 {
            if self.zoomed {
                return;
            }
            let (out, inn) = WeaponId::from_i32(weapon).map_or((0.0, 0.0), zoom_limits);
            self.zoomed = true;
            self.zoom_time = input.time;
            self.zoom_val = self.settings.zoom_default_sniper.clamp(inn, out);
        } else if self.zoomed_binoc || self.zoomed {
            self.zoomed_binoc = false;
            self.zoomed = false;
            self.zoom_time = input.time;
            self.zoom_val = 0.0;
        } else if !following {
            self.zoom_val = 0.0;
        }
    }

    /// `CG_WeapzoomAllowed_f`: not while scoped / binocular zoomed, on a mounted or set MG, an
    /// AA gun or a tank.
    #[must_use]
    pub fn weapzoom_allowed(&self, snap: &PlayerState) -> bool {
        !(self.zoomed || self.zoomed_binoc || self.zoom_val != 0.0)
            && snap.persistant[PERS_HWEAPON_USE] == 0
            && !eflags(snap).intersects(
                EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE | EntityFlags::MOUNTEDTANK,
            )
            && !weapon_has_all_types(snap.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET)
    }

    /// `+weapzoom` / `-weapzoom` / `toggleweapzoom` (`CG_WeapzoomDown_f` / `Up_f` /
    /// `CG_ToggleWeapzoom_f`).
    pub fn weapzoom_command(&mut self, command: &str, snap: &PlayerState) {
        match command {
            "+weapzoom" if self.weapzoom_allowed(snap) => self.weapzoom.active = true,
            "-weapzoom" => self.weapzoom.active = false,
            "toggleweapzoom" if self.weapzoom_allowed(snap) => {
                self.weapzoom.active = !self.weapzoom.active;
            }
            _ => {}
        }
    }

    /// `CG_CalcFov`'s ET:Legacy `+weapzoom` block: lerps `fov_x` to `cg_weapzoomFov` over
    /// `cg_weapzoomInTimeMs` (back over `cg_weapzoomOutTimeMs`); returns `cg.weapzoomLerp`.
    fn apply_weapzoom(&mut self, snap: &PlayerState, time: i32, fov_x: &mut f32) -> f32 {
        let s = self.settings;
        let allowed = self.weapzoom_allowed(snap);
        let w = &mut self.weapzoom;
        let mut lerp = 0.0;
        if allowed {
            let target = if s.developer {
                s.weapzoom_fov
            } else {
                s.weapzoom_fov.clamp(75.0, 160.0)
            };
            let mut frac = 1.0;
            if w.active != w.was_active {
                w.start_fov = if w.active || w.current_fov <= 0.0 {
                    *fov_x
                } else {
                    w.current_fov
                };
                w.start_valid = true;
                w.time = time;
                w.was_active = w.active;
                frac = 0.0;
            }
            if w.start_valid {
                let duration = if w.active {
                    s.weapzoom_in_time_ms
                } else {
                    s.weapzoom_out_time_ms
                };
                if duration > 0 {
                    frac = ((time - w.time) as f32 / duration as f32).clamp(0.0, 1.0);
                }
                lerp = if w.active { frac } else { 1.0 - frac };
                if frac < 1.0 {
                    let end = if w.active { target } else { *fov_x };
                    *fov_x = w.start_fov + frac * (end - w.start_fov);
                    w.current_fov = *fov_x;
                } else if w.active {
                    *fov_x = target;
                    w.start_fov = target;
                    w.current_fov = target;
                } else {
                    w.start_valid = false;
                    w.current_fov = *fov_x;
                }
            }
        } else {
            w.start_valid = false;
        }
        w.lerp = lerp;
        lerp
    }

    /// `CG_CalcFov` (with ET:Legacy `+weapzoom`): returns `(fov_x, fov_y, underwater)` and updates
    /// [`Self::zoom_sensitivity`].
    pub fn calc_fov(
        &mut self,
        input: &ViewInput<'_>,
        third_person: bool,
        view_origin: Vec3,
        world: Option<&CompositeWorld<'_>>,
    ) -> (f32, f32, bool) {
        self.update_zoom(input, third_person);
        let ps = input.ps;
        let snap = input.snap_ps;
        let s = self.settings;

        let mut fov_x = 0.0;
        if ps.pm_type != PM_INTERMISSION {
            fov_x = if s.developer {
                s.fov
            } else {
                s.fov.clamp(FOV_MIN, FOV_MAX)
            };
            if !third_person || s.developer {
                let zoom_fov = if self.zoom_val != 0.0 {
                    self.zoom_val.clamp(1.0, 160.0)
                } else {
                    self.last_fov
                };
                let f = (input.time - self.zoom_time) as f32 / ZOOM_TIME;
                if self.zoomed_binoc {
                    if f <= 1.0 {
                        fov_x += f * (zoom_fov - fov_x);
                    } else {
                        fov_x = zoom_fov;
                    }
                    self.last_fov = fov_x;
                } else if self.zoomed {
                    fov_x = self.zoom_val;
                    self.last_fov = fov_x;
                } else if f <= 1.0 {
                    fov_x = zoom_fov + f * (fov_x - zoom_fov);
                }
            }
        }

        if !third_person {
            if snap.persistant[PERS_HWEAPON_USE] != 0
                || weapon_has_all_types(snap.weapon, WEAPON_TYPE_MG | WEAPON_TYPE_SET)
            {
                fov_x = MOUNTED_MG_FOV;
            } else if eflags(snap).contains(EntityFlags::MOUNTEDTANK) {
                fov_x = MOUNTED_TANK_FOV;
            }
        }
        let weapzoom_lerp = if ps.pm_type == PM_INTERMISSION {
            0.0
        } else {
            self.apply_weapzoom(snap, input.time, &mut fov_x)
        };
        if ps.pm_type == PM_INTERMISSION {
            fov_x = 90.0;
        }

        let (mut fov_x, mut fov_y) = hor_plus_fov(fov_x, s.viewport_width, s.viewport_height);

        // `CG_PointContents(vieworg, -1)`: the world and brush entities (moving water).
        let underwater = world.is_some_and(|w| {
            PmoveWorld::point_contents(w, view_origin)
                & (CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA)
                != 0
        });
        if underwater {
            let phase = input.time as f32 / 1000.0 * WAVE_FREQUENCY * 2.0 * PI;
            let v = WAVE_AMPLITUDE * phase.sin();
            fov_x += v;
            fov_y -= v;
        }

        let snap_pm = PmFlags::from_bits_truncate(snap.pm_flags as u32);
        self.zoom_sensitivity = if snap.pm_type == PM_FREEZE
            || (snap.pm_type == PM_DEAD && snap_pm.contains(PmFlags::LIMBO))
            || snap_pm.contains(PmFlags::TIME_LOCKPLAYER)
        {
            0.0
        } else if !self.zoomed_binoc {
            if self.zoom_val != 0.0 {
                s.scoped_sensitivity_scaler * (self.zoom_val / 90.0)
            } else {
                1.0
            }
        } else {
            fov_y / 75.0
        };
        // `cg_weapzoomSensitivityScale` / `cg_weapzoomSensitivityOverride` (`cg_view.c`).
        if weapzoom_lerp > 0.0 {
            let base = s.fov;
            let zoom_fov = if self.weapzoom.current_fov > 0.0 {
                self.weapzoom.current_fov
            } else {
                s.weapzoom_fov
            };
            let fov_scale = if base > 0.0 && zoom_fov > 0.0 {
                (zoom_fov * 0.5).to_radians().tan() / (base * 0.5).to_radians().tan()
            } else {
                1.0
            };
            let target = if s.weapzoom_sensitivity_override > 0.0 {
                s.weapzoom_sensitivity_override
            } else {
                s.weapzoom_sensitivity_scale.max(0.0) * fov_scale
            };
            self.zoom_sensitivity *= 1.0 + weapzoom_lerp * (target - 1.0);
        }

        (fov_x, fov_y, underwater)
    }

    // -- view ----------------------------------------------------------------------------------

    /// `cg.renderingThirdPerson`: `cg_thirdPerson` or dead (death camera).
    #[must_use]
    pub fn rendering_third_person(&self, snap_ps: &PlayerState) -> bool {
        self.settings.third_person != 0 || snap_ps.stats[STAT_HEALTH] <= 0
    }

    /// `CG_OffsetFirstPersonView` angle offsets: damage kick, run pitch / roll and bob, scaled
    /// by `cg_bobbing`. Returns the adjusted angles and the bob height.
    pub fn first_person_offsets(
        &mut self,
        ps: &PlayerState,
        angles: Vec3,
        time: i32,
        frametime_ms: i32,
    ) -> (Vec3, f32) {
        let b = self.settings.bobbing;
        let (run_pitch, run_roll) = (0.002 * b, 0.005 * b);
        let (bob_up, bob_pitch, bob_roll) = (0.005 * b, 0.002 * b, 0.002 * b);
        let mut angles = angles;

        let (dmg_pitch, dmg_roll) = self.damage_kick(time);
        angles.x += dmg_pitch;
        angles.z += dmg_roll;

        let (forward, right, _) = angle_vectors(angles);
        angles.x += ps.velocity.dot(forward) * run_pitch;
        angles.z -= ps.velocity.dot(-right) * run_roll;

        let speed = self.xyspeed.max(200.0);
        let use_last = self.bobfracsin == 0.0 && self.lastvalid_bobfracsin > 0.0;
        let (frac, cycle) = if use_last {
            // 200 msec to get back to centre from 1.
            self.lastvalid_bobfracsin -= 0.005 * frametime_ms as f32;
            (self.lastvalid_bobfracsin, self.lastvalid_bobcycle)
        } else {
            (self.bobfracsin, self.bobcycle)
        };
        let ducked = PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::DUCKED);
        let duck = if ducked { 3.0 } else { 1.0 };
        angles.x += frac * speed * bob_pitch * duck;
        let roll = frac * speed * bob_roll * duck;
        angles.z += if cycle & 1 != 0 { -roll } else { roll };

        let bob = (self.bobfracsin * self.xyspeed * bob_up).clamp(0.0, 6.0);
        (angles, bob)
    }

    /// `CG_OffsetThirdPersonView`: back the camera away from the eye, tracing (`CG_Trace`)
    /// against the world and the solid entities (doors, tanks, constructibles).
    fn third_person_view(
        &self,
        ps: &PlayerState,
        eye: Vec3,
        angles: Vec3,
        world: Option<&CompositeWorld<'_>>,
    ) -> (Vec3, Vec3) {
        let s = &self.settings;
        let mut angles = angles;
        let mut focus_angles = angles;
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        if ps.stats[STAT_HEALTH] <= 0
            && !pm_flags.contains(PmFlags::LIMBO)
            && ps.viewlocked != VIEWLOCK_MEDIC
        {
            let yaw = short_to_angle(i32::from(ps.stats[STAT_DEAD_YAW]));
            focus_angles.y = yaw;
            angles.y = yaw;
        }
        focus_angles.x = focus_angles.x.min(45.0);
        let focus_point = if s.third_person == 2 {
            ps.origin
        } else {
            eye + angle_vectors(focus_angles).0 * FOCUS_DISTANCE
        };

        let mut view = eye + Vec3::new(0.0, 0.0, 8.0);
        angles.x *= 0.5;
        let (forward, right, _) = angle_vectors(angles);
        let rad = s.third_person_angle.to_radians();
        view -= forward * (s.third_person_range * rad.cos());
        view -= right * (s.third_person_range * rad.sin());

        if let Some(w) = world {
            let (mins, maxs) = (Vec3::splat(-4.0), Vec3::splat(4.0));
            let tr = w.box_trace(eye, view, mins, maxs, MASK_SOLID);
            if tr.fraction < 1.0 {
                view = tr.end_pos;
                view.z += (1.0 - tr.fraction) * 32.0;
                view = w.box_trace(eye, view, mins, maxs, MASK_SOLID).end_pos;
            }
        }

        let to_focus = focus_point - view;
        let focus_dist = to_focus.x.hypot(to_focus.y).max(1.0);
        angles.x = -to_focus.z.atan2(focus_dist).to_degrees();
        angles.y -= s.third_person_angle;
        (view, angles)
    }

    /// `CG_ZoomSway`: scoped aim sway that settles with `aimSpreadScale`.
    fn zoom_sway(&self, snap: &PlayerState, time: i32) -> Vec3 {
        if self.zoom_val == 0.0
            || self.zoomed_binoc
            || eflags(snap).intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE)
        {
            return Vec3::ZERO;
        }
        let spread = snap.aim_spread_scale as f32 / 255.0;
        let t = time as f32 / 1000.0 * 2.0 * PI;
        Vec3::new(
            (ZOOM_PITCH_AMPLITUDE * spread).max(ZOOM_PITCH_MIN_AMPLITUDE)
                * (t * ZOOM_PITCH_FREQUENCY).sin(),
            (ZOOM_YAW_AMPLITUDE * spread).max(ZOOM_YAW_MIN_AMPLITUDE)
                * (t * ZOOM_YAW_FREQUENCY).sin(),
            0.0,
        )
    }

    /// `CG_CalcViewValues` + `CG_CalcFov` + `CG_ShakeCamera`.
    ///
    /// `world` is the clip world plus the solid entities at `cg.time` (`CG_Trace` /
    /// `CG_PointContents`), used by the third-person and shake camera traces and the underwater
    /// check.
    pub fn calc_view(
        &mut self,
        input: &ViewInput<'_>,
        world: Option<&CompositeWorld<'_>>,
    ) -> ViewOutput {
        let ps = input.ps;
        let snap = input.snap_ps;

        if ps.pm_type == PM_INTERMISSION {
            let (fov_x, fov_y, underwater) = self.calc_fov(input, false, ps.origin, world);
            return ViewOutput {
                origin: ps.origin,
                angles: ps.viewangles,
                fov_x,
                fov_y,
                zoom_sensitivity: self.zoom_sensitivity,
                third_person: false,
                scoped: false,
                binoculars: false,
                underwater,
            };
        }

        if self.bobfracsin > 0.0 && ps.bob_cycle == 0 {
            self.lastvalid_bobcycle = self.bobcycle;
            self.lastvalid_bobfracsin = self.bobfracsin;
        }
        self.bobcycle = (ps.bob_cycle & 128) >> 7;
        self.bobfracsin = ((ps.bob_cycle & 127) as f32 / 127.0 * PI).sin().abs();
        self.xyspeed = ps.velocity.x.hypot(ps.velocity.y);

        let third_person = self.rendering_third_person(snap);
        let mut angles = ps.viewangles;

        // Lock the view angles if the game has told us to.
        if ps.viewlocked == VIEWLOCK_JITTER {
            let wd = weapon_entry(ps.weapon);
            let (a, b) = (self.crandom(), self.crandom());
            if wd.kind & WEAPON_TYPE_MORTAR != 0 {
                let f = 0.25 * ps.weapon_time as f32 / wd.next_shot_time.max(1) as f32;
                angles.x += a * f;
                angles.y += b * f;
            } else if wd.kind & WEAPON_TYPE_MG != 0 || eflags(ps).contains(EntityFlags::MOUNTEDTANK)
            {
                angles.x += a * 0.5;
                angles.y += b * 0.5;
            } else {
                angles.x += a;
                angles.y += b;
            }
        }

        let mut origin;
        let dead = !PmFlags::from_bits_truncate(snap.pm_flags as u32).contains(PmFlags::LIMBO)
            && snap.stats[STAT_HEALTH] <= 0;
        if third_person {
            // `CG_CalcViewValues` (`cg_view.c:1417-1433`): a third-person MG42 / AA gunner's
            // camera pivots `36` (`40` for the AA gun) units behind the gun along the view, at
            // the player's height, so it stays locked behind the barrel while traversing.
            let mut base = input.origin;
            if let Some(target) = input.viewlock_target
                && eflags(ps).intersects(EntityFlags::AAGUN_ACTIVE | EntityFlags::MG42_ACTIVE)
            {
                let back = if eflags(ps).contains(EntityFlags::AAGUN_ACTIVE) {
                    -40.0
                } else {
                    -36.0
                };
                base = target + angle_vectors(ps.viewangles).0 * back;
                base.z = input.origin.z;
            }
            let eye = base + Vec3::new(0.0, 0.0, ps.viewheight as f32);
            (origin, angles) = self.third_person_view(ps, eye, angles, world);
        } else if dead {
            // Like the reference this is unreachable while `cg.renderingThirdPerson` includes
            // `health <= 0` (wounded players get the third-person body camera); kept for parity
            // with `CG_OffsetFirstPersonView`.
            angles.z = 40.0;
            angles.x = -15.0;
            angles.y = if snap.viewlocked == VIEWLOCK_MEDIC {
                0.0
            } else {
                short_to_angle(i32::from(snap.stats[STAT_DEAD_YAW]))
            };
            origin = input.origin + Vec3::new(0.0, 0.0, ps.viewheight as f32);
        } else {
            let (offset_angles, bob) =
                self.first_person_offsets(ps, angles, input.time, input.frametime_ms);
            origin = input.origin + Vec3::new(0.0, 0.0, ps.viewheight as f32);
            origin.z += bob;
            // Smooth crouch / prone viewheight changes (`cg.duckChange`, `DUCK_TIME` /
            // `PRONE_TIME`), landing dip (`cg.landChange`), and stair steps (`CG_StepOffset`).
            origin.z += self.duck_offset_sub(
                eflags(ps).contains(EntityFlags::PRONE),
                input.time,
                input.sub_ms,
            );
            origin.z += self.step_and_land_offset_sub(input.time, input.sub_ms);
            angles = offset_angles + self.zoom_sway(snap, input.time);
            // Lean: `PM_UpdateLean` already traced and clamped `leanf`; the view rolls by
            // `leanf / 2` and moves `leanf` along the rolled right vector, which also lowers the
            // eye on the arc.
            if ps.leanf != 0.0 {
                angles.z += ps.leanf / 2.0;
                let (_, right, _) = angle_vectors(angles);
                origin += right * ps.leanf;
            }
        }

        if let Some(target) = input.viewlock_target {
            if ps.viewlocked == VIEWLOCK_MEDIC {
                let to = target - origin;
                angles.x = -to.z.atan2(to.x.hypot(to.y)).to_degrees();
                angles.y = to.y.atan2(to.x).to_degrees();
                angles.z = 0.0;
            } else if ps.viewlocked != 0
                && eflags(ps).intersects(EntityFlags::AAGUN_ACTIVE | EntityFlags::MG42_ACTIVE)
            {
                let back = if eflags(ps).contains(EntityFlags::AAGUN_ACTIVE) {
                    0.0
                } else {
                    -34.0
                };
                let z = origin.z;
                origin = target + angle_vectors(angles).0 * back;
                origin.z = z;
            }
        }

        let (fov_x, fov_y, underwater) = self.calc_fov(input, third_person, origin, world);

        let shake = self.shake_offset(input.time);
        if shake != Vec3::ZERO {
            let target = origin + shake;
            origin = match world {
                Some(w) => {
                    let tr = w.box_trace(
                        origin,
                        target,
                        Vec3::splat(-16.0),
                        Vec3::splat(16.0),
                        MASK_SOLID,
                    );
                    if tr.all_solid || tr.start_solid {
                        origin
                    } else {
                        tr.end_pos
                    }
                }
                None => target,
            };
        }

        ViewOutput {
            origin,
            angles,
            fov_x,
            fov_y,
            zoom_sensitivity: self.zoom_sensitivity,
            third_person,
            scoped: self.zoomed,
            binoculars: self.zoomed_binoc,
            underwater,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving_ps(bob_cycle: i32) -> PlayerState {
        let mut ps = PlayerState {
            velocity: Vec3::new(300.0, 0.0, 0.0),
            bob_cycle,
            viewheight: 40,
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = 100;
        ps
    }

    fn view_input<'a>(ps: &'a PlayerState, snap: &'a PlayerState, time: i32) -> ViewInput<'a> {
        ViewInput {
            ps,
            snap_ps: snap,
            time,
            sub_ms: 0.0,
            frametime_ms: 16,
            origin: ps.origin,
            weapon_select: ps.weapon,
            demo_playback: false,
            viewlock_target: None,
        }
    }

    #[test]
    fn hor_plus_widens_fov_for_widescreen() {
        let (x43, y43) = hor_plus_fov(90.0, 640.0, 480.0);
        assert!((x43 - 90.0).abs() < 1e-3);
        assert!((y43 - 73.74).abs() < 0.01);
        let (x169, y169) = hor_plus_fov(90.0, 1920.0, 1080.0);
        assert!((x169 - 106.26).abs() < 0.01, "16:9 fov_x = {x169}");
        assert!(
            (y169 - 73.74).abs() < 0.01,
            "vertical FOV is preserved: {y169}"
        );
        let (x219, y219) = hor_plus_fov(90.0, 2560.0, 1080.0);
        assert!((x219 - 121.28).abs() < 0.02, "21:9 fov_x = {x219}");
        assert!((y219 - 73.74).abs() < 0.01);
    }

    #[test]
    fn cg_fov_is_clamped_and_reported_hor_plus() {
        let mut view = ViewState::default();
        view.settings.viewport_width = 1920.0;
        view.settings.viewport_height = 1080.0;
        view.settings.fov = 200.0;
        let ps = moving_ps(0);
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        let (expected, _) = hor_plus_fov(FOV_MAX, 1920.0, 1080.0);
        assert!((out.fov_x - expected).abs() < 1e-3);
        view.settings.fov = 90.0;
        let out = view.calc_view(&view_input(&ps, &ps, 2000), None);
        assert!((out.fov_x - 106.26).abs() < 0.01);
    }

    #[test]
    fn cg_bobbing_zero_disables_view_bob() {
        let mut view = ViewState::default();
        view.settings.bobbing = 0.0;
        for cycle in [10, 40, 64, 90, 140] {
            let ps = moving_ps(cycle);
            let out = view.calc_view(&view_input(&ps, &ps, 1000 + cycle), None);
            assert_eq!(out.angles, ps.viewangles, "cycle {cycle}");
            assert!((out.origin.z - 40.0).abs() < 1e-5);
        }

        let mut view = ViewState::default();
        view.settings.bobbing = 1.0;
        let ps = moving_ps(64);
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        // bobfracsin = |sin(64/127 * PI)| ~ 1: pitch += 300 * 0.002, height += 300 * 0.005.
        assert!(out.angles.x > 0.5, "bob pitch {}", out.angles.x);
        assert!(out.origin.z > 41.0, "bob height {}", out.origin.z);
    }

    #[test]
    fn damage_kick_tilts_and_recovers() {
        let mut view = ViewState::default();
        let mut ps = moving_ps(0);
        ps.velocity = Vec3::ZERO;
        view.check_damage(&ps, Vec3::ZERO, 1000);
        assert_eq!(view.damage_time, 0, "first state only primes the tracker");

        // Hit from straight ahead (attacker direction yaw 0 -> damage dir points back at us).
        ps.damage_event = 1;
        ps.damage_count = 30;
        ps.damage_yaw = 0;
        ps.damage_pitch = 0;
        view.check_damage(&ps, Vec3::ZERO, 1000);
        assert_eq!(view.damage_time, 1000);
        let peak = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME);
        assert!(peak.0.abs() >= 5.0 - 1e-3, "pitch kick {peak:?}");

        let out = view.calc_view(&view_input(&ps, &ps, 1000 + DAMAGE_DEFLECT_TIME), None);
        assert!((out.angles.x - peak.0).abs() < 1e-3);
        let half = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME + DAMAGE_RETURN_TIME / 2);
        assert!(half.0.abs() < peak.0.abs());
        let done = view.damage_kick(1000 + DAMAGE_DEFLECT_TIME + DAMAGE_RETURN_TIME);
        assert_eq!(done, (0.0, 0.0));

        // Centered damage (falling): pure negative pitch.
        view.damage_feedback(255, 255, 50, 100, Vec3::ZERO, 2000);
        assert_eq!(view.v_dmg_roll, 0.0);
        assert!(view.v_dmg_pitch < 0.0);
    }

    #[test]
    fn ev_shake_scales_with_distance_and_decays() {
        let mut view = ViewState::default();
        view.on_shake_event(Vec3::ZERO, Vec3::new(1000.0, 0.0, 0.0), 500, 0);
        assert_eq!(view.shake_offset(10), Vec3::ZERO, "outside radius");

        view.on_shake_event(Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0), 500, 0);
        // p = 0.8 -> 640 ms of shake, amplitude 6 * p * remaining fraction.
        assert_eq!(view.shake_time, 640);
        let bound = |t: i32| 6.0 * 0.8 * (640 - t) as f32 / 640.0 * 3f32.sqrt() + 1e-4;
        let early = view.shake_offset(10).length();
        let late = view.shake_offset(600).length();
        assert!(early > 0.0 && early <= bound(10));
        assert!(late <= bound(600), "amplitude decays linearly: {late}");
        assert_eq!(view.shake_offset(641), Vec3::ZERO);
    }

    #[test]
    fn third_person_and_death_camera() {
        let mut view = ViewState::default();
        view.settings.third_person = 1;
        let ps = moving_ps(0);
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!(out.third_person);
        assert!(
            (out.origin.x + 80.0).abs() < 1e-3,
            "camera backs away: {:?}",
            out.origin
        );

        let mut view = ViewState::default();
        let mut dead = moving_ps(0);
        dead.stats[STAT_HEALTH] = 0;
        dead.stats[STAT_DEAD_YAW] = 16384; // 90 degrees
        let out = view.calc_view(&view_input(&dead, &dead, 1000), None);
        assert!(out.third_person, "death cam");
        assert!((out.angles.y - 90.0).abs() < 1e-3);
    }

    #[test]
    fn binoculars_zoom_only_while_zooming() {
        let mut view = ViewState::default();
        let mut ps = moving_ps(0);
        ps.weapon = WeaponId::Binoculars.as_i32();
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!(!out.binoculars);
        assert!((out.fov_x - 90.0).abs() < 1e-3, "unzoomed without +zoom");

        ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
        view.calc_view(&view_input(&ps, &ps, 2000), None);
        let out = view.calc_view(&view_input(&ps, &ps, 2000 + ZOOM_TIME as i32 + 1), None);
        assert!(out.binoculars);
        let (expected, _) = hor_plus_fov(20.0, 640.0, 480.0);
        assert!((out.fov_x - expected).abs() < 1e-3);
    }

    #[test]
    fn scope_zoom_steps_within_reference_limits() {
        let mut view = ViewState::default();
        let mut ps = moving_ps(0);
        ps.weapon = WeaponId::K43Scope.as_i32();
        view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!(view.zoomed);
        assert_eq!(view.zoom_val, 20.0, "cg_zoomDefaultSniper");

        view.zoom_in(ps.weapon);
        assert_eq!(view.zoom_val, 18.0, "zoomin narrows by cg_zoomStepSniper");
        for _ in 0..20 {
            view.zoom_in(ps.weapon);
        }
        assert_eq!(view.zoom_val, 4.0, "clamped to zoomIn");
        for _ in 0..20 {
            view.zoom_out(ps.weapon);
        }
        assert_eq!(view.zoom_val, 32.0, "clamped to zoomOut");
        let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
        assert!((out.fov_x - 32.0).abs() < 1e-3);

        // FG42 scope (SMG type) has no adjustable zoom.
        let mut fg = ViewState::default();
        ps.weapon = WeaponId::Fg42Scope.as_i32();
        fg.calc_view(&view_input(&ps, &ps, 1000), None);
        let before = fg.zoom_val;
        fg.zoom_in(ps.weapon);
        assert_eq!(fg.zoom_val, before);
    }

    #[test]
    fn scoped_sensitivity_follows_scaler() {
        let mut view = ViewState::default();
        view.settings.scoped_sensitivity_scaler = 0.5;
        let mut ps = moving_ps(0);
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert_eq!(out.zoom_sensitivity, 1.0);
        ps.weapon = WeaponId::GarandScope.as_i32();
        let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
        assert!((out.zoom_sensitivity - 0.5 * 20.0 / 90.0).abs() < 1e-6);
    }

    #[test]
    fn weapzoom_lerps_to_cg_weapzoom_fov_and_scales_sensitivity() {
        // #265: ET:Legacy `+weapzoom` (`cg_view.c`): 90 -> 75 over 100 ms and back.
        let mut view = ViewState::default();
        let mut ps = moving_ps(0);
        ps.weapon = WeaponId::Mp40.as_i32();
        view.calc_view(&view_input(&ps, &ps, 900), None);
        view.weapzoom_command("+weapzoom", &ps);
        assert!(view.weapzoom.active);
        let start = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!((start.fov_x - 90.0).abs() < 1e-3, "{}", start.fov_x);
        let half = view.calc_view(&view_input(&ps, &ps, 1050), None);
        assert!((half.fov_x - 82.5).abs() < 1e-3, "{}", half.fov_x);
        let full = view.calc_view(&view_input(&ps, &ps, 1100), None);
        assert!((full.fov_x - 75.0).abs() < 1e-3, "{}", full.fov_x);
        let expect = (37.5_f32).to_radians().tan() / 45.0_f32.to_radians().tan();
        assert!((full.zoom_sensitivity - expect).abs() < 1e-4);
        view.weapzoom_command("-weapzoom", &ps);
        view.calc_view(&view_input(&ps, &ps, 1200), None);
        let back = view.calc_view(&view_input(&ps, &ps, 1300), None);
        assert!((back.fov_x - 90.0).abs() < 1e-3, "{}", back.fov_x);
        assert_eq!(back.zoom_sensitivity, 1.0);
        // `CG_WeapzoomAllowed_f`: not on a set MG.
        ps.weapon = WeaponId::MobileMg42Set.as_i32();
        view.weapzoom_command("toggleweapzoom", &ps);
        assert!(!view.weapzoom.active);
    }

    #[test]
    fn mounted_mg_uses_fixed_fov() {
        let mut view = ViewState::default();
        let mut ps = moving_ps(0);
        ps.weapon = WeaponId::MobileMg42Set.as_i32();
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!((out.fov_x - MOUNTED_MG_FOV).abs() < 1e-3);
        ps.weapon = WeaponId::Mp40.as_i32();
        ps.persistant[PERS_HWEAPON_USE] = 1;
        let out = view.calc_view(&view_input(&ps, &ps, 1100), None);
        assert!((out.fov_x - MOUNTED_MG_FOV).abs() < 1e-3);
    }

    fn still_ps() -> PlayerState {
        let mut ps = moving_ps(0);
        ps.velocity = Vec3::ZERO;
        ps
    }

    #[test]
    fn lean_rolls_the_view_and_moves_the_eye_along_the_rolled_right_vector() {
        let mut view = ViewState::default();
        let mut ps = still_ps();
        ps.leanf = 28.0; // `LEAN_MAX`, already traced and clamped by `PM_UpdateLean`
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!((out.angles.z - 14.0).abs() < 1e-4, "roll {:?}", out.angles);
        let roll = 14.0_f32.to_radians();
        let offset = out.origin - Vec3::new(0.0, 0.0, 40.0);
        // Facing +X the right vector is -Y; rolling it drops the eye by `28 * sin(14)` = 6.8.
        let expected = Vec3::new(0.0, -28.0 * roll.cos(), -28.0 * roll.sin());
        assert!(
            (offset - expected).length() < 1e-3,
            "{offset:?} vs {expected:?}"
        );

        ps.leanf = -28.0;
        let out = view.calc_view(&view_input(&ps, &ps, 1000), None);
        assert!((out.angles.z + 14.0).abs() < 1e-4);
        let offset = out.origin - Vec3::new(0.0, 0.0, 40.0);
        let expected = Vec3::new(0.0, 28.0 * roll.cos(), -28.0 * roll.sin());
        assert!((offset - expected).length() < 1e-3, "{offset:?}");
    }

    #[test]
    fn stair_steps_and_landings_are_smoothed() {
        let ps = still_ps();
        let eye_z = |view: &mut ViewState, time| {
            view.calc_view(&view_input(&ps, &ps, time), None).origin.z - 40.0
        };

        let mut view = ViewState::default();
        view.on_view_height_event(ViewHeightEvent::Step(16), 1000, false);
        assert!((eye_z(&mut view, 1000) + 16.0).abs() < 1e-4);
        assert!((eye_z(&mut view, 1100) + 8.0).abs() < 1e-4);
        assert!(eye_z(&mut view, 1200).abs() < 1e-4);

        // A step before the previous one completed keeps its remainder, capped at 32.
        view.on_view_height_event(ViewHeightEvent::Step(16), 2000, false);
        view.on_view_height_event(ViewHeightEvent::Step(16), 2100, false);
        assert!((eye_z(&mut view, 2100) + 24.0).abs() < 1e-4);
        view.on_view_height_event(ViewHeightEvent::Step(16), 2100, false);
        assert!((eye_z(&mut view, 2100) + MAX_STEP_CHANGE).abs() < 1e-4);

        // Interpolated playerstates (following, demos, `cg_nopredict`) are not smoothed.
        let mut view = ViewState::default();
        view.on_view_height_event(ViewHeightEvent::Step(16), 1000, true);
        assert!(eye_z(&mut view, 1000).abs() < 1e-4);

        // Landing: dip over `LAND_DEFLECT_TIME`, return over `LAND_RETURN_TIME`.
        let mut view = ViewState::default();
        view.on_view_height_event(ViewHeightEvent::Land(-16), 1000, true);
        assert!((eye_z(&mut view, 1075) + 8.0).abs() < 1e-4);
        assert!((eye_z(&mut view, 1150) + 16.0).abs() < 1e-4);
        assert!((eye_z(&mut view, 1300) + 8.0).abs() < 1e-4);
        assert!(eye_z(&mut view, 1450).abs() < 1e-4);
    }

    #[test]
    fn exact_step_smoothing_reports_absorbed_and_tracks_sub_ms() {
        let mut view = ViewState::default();

        // Exact fractional uphill step (e.g. 2.2 units where `EV_STEP_4` would over-subtract 4).
        let absorbed = view.on_step(2.2, 1000, 0.5, false);
        assert!((absorbed - 2.2).abs() < 1e-4);
        assert!((view.step_and_land_offset_sub(1000, 0.5) + 2.2).abs() < 1e-4);
        assert!((view.step_and_land_offset_sub(1100, 0.5) + 1.1).abs() < 1e-4);
        assert!(view.step_and_land_offset_sub(1200, 0.5).abs() < 1e-4);

        // Rapid stairs saturating `MAX_STEP_CHANGE` return only the absorbed portion.
        let mut view = ViewState::default();
        assert!((view.on_step(16.0, 2000, 0.0, false) - 16.0).abs() < 1e-4);
        // 50 ms later, 12.0 remains -> adding 16.0 reaches 28.0 (full 16.0 absorbed).
        assert!((view.on_step(16.0, 2050, 0.0, false) - 16.0).abs() < 1e-4);
        // 50 ms later, 21.0 remains -> adding 16.0 caps at 32.0 (only 11.0 absorbed).
        assert!((view.on_step(16.0, 2100, 0.0, false) - 11.0).abs() < 1e-4);
        assert!((view.step_and_land_offset_sub(2100, 0.0) + MAX_STEP_CHANGE).abs() < 1e-4);

        // Sub-ms evaluation glides smoothly inside a single 8 ms tick.
        let mut view = ViewState::default();
        view.on_step(16.0, 3000, 0.0, false);
        let at_0 = view.step_and_land_offset_sub(3000, 0.0);
        let at_4 = view.step_and_land_offset_sub(3000, 4.0);
        let at_8 = view.step_and_land_offset_sub(3008, 0.0);
        assert!((at_0 + 16.0).abs() < 1e-4);
        assert!((at_4 - (at_0 + at_8) * 0.5).abs() < 1e-4);

        // Backward clock jump clears cleanly without inverting or overshooting the offset.
        assert_eq!(view.step_and_land_offset_sub(2990, 0.0), 0.0);
        view.on_land(-16.0, 4000, 0.0);
        assert_eq!(view.step_and_land_offset_sub(3990, 0.0), 0.0);
    }

    #[test]
    fn crouch_and_prone_viewheight_changes_are_smoothed() {
        let mut ps = still_ps();
        let mut view = ViewState::default();

        // Prime on first state: standing at 40 without smoothing.
        view.check_viewheight(&ps, 1000, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 1000), None).origin.z - 40.0).abs() < 1e-4);

        // Stand (40) -> crouch (16) smooths linearly over `DUCK_TIME` (100 ms).
        ps.viewheight = 16;
        view.check_viewheight(&ps, 1000, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 1000), None).origin.z - 40.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 1050), None).origin.z - 28.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 1100), None).origin.z - 16.0).abs() < 1e-4);

        // Crouch (16) -> prone (-8) smooths over `PRONE_TIME` (500 ms).
        ps.viewheight = -8;
        ps.e_flags |= EntityFlags::PRONE.bits() as i32;
        view.check_viewheight(&ps, 2000, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 2000), None).origin.z - 16.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 2250), None).origin.z - 4.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 2500), None).origin.z + 8.0).abs() < 1e-4);

        // Prone (-8) -> stand (40) clears `EF_PRONE` and rises over `DUCK_TIME` (100 ms).
        ps.viewheight = 40;
        ps.e_flags &= !(EntityFlags::PRONE.bits() as i32);
        view.check_viewheight(&ps, 3000, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 3000), None).origin.z + 8.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 3050), None).origin.z - 16.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 3100), None).origin.z - 40.0).abs() < 1e-4);

        // Mid-transition reversal (stand -> crouch, then stand at 50 ms) has no pop: starts from 28.
        ps.viewheight = 16;
        view.check_viewheight(&ps, 4000, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 4050), None).origin.z - 28.0).abs() < 1e-4);
        ps.viewheight = 40;
        view.check_viewheight(&ps, 4050, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 4050), None).origin.z - 28.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 4100), None).origin.z - 34.0).abs() < 1e-4);
        assert!((view.calc_view(&view_input(&ps, &ps, 4150), None).origin.z - 40.0).abs() < 1e-4);

        // Teleport, follow switch, and respawn snap immediately without smoothing.
        ps.viewheight = 16;
        view.check_viewheight(&ps, 5000, true);
        assert!((view.calc_view(&view_input(&ps, &ps, 5000), None).origin.z - 16.0).abs() < 1e-4);

        ps.client_num = 3;
        ps.viewheight = 40;
        view.check_viewheight(&ps, 5100, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 5100), None).origin.z - 40.0).abs() < 1e-4);

        ps.persistant[PERS_SPAWN_COUNT] += 1;
        ps.viewheight = -8;
        ps.e_flags |= EntityFlags::PRONE.bits() as i32;
        view.check_viewheight(&ps, 5200, false);
        assert!((view.calc_view(&view_input(&ps, &ps, 5200), None).origin.z + 8.0).abs() < 1e-4);

        // Backward clock jump clears cleanly without overshooting.
        view.on_viewheight_change(40, 16, false, 6000);
        assert_eq!(view.duck_offset(false, 5950), 0.0);
        assert_eq!(view.duck_offset_sub(false, 5950, 4.0), 0.0);
    }

    #[test]
    fn camera_traces_and_underwater_check_see_solid_entities() {
        use etgold_physics::{CONTENTS_SOLID, ClipMap, DynamicEntityCollider};

        let cm = ClipMap::empty();
        let mut view = ViewState::default();
        view.settings.third_person = 1;
        let ps = still_ps();
        // A closed door (any solid entity) between the eye and the third-person camera.
        let door = [DynamicEntityCollider::TempBox {
            entity_num: 90,
            origin: Vec3::new(-40.0, 0.0, 48.0),
            mins: Vec3::splat(-8.0),
            maxs: Vec3::splat(8.0),
            contents: CONTENTS_SOLID,
        }];
        let world = CompositeWorld {
            clipmap: &cm,
            entities: &door,
        };
        let out = view.calc_view(&view_input(&ps, &ps, 1000), Some(&world));
        assert!(
            out.origin.x > -32.0,
            "camera stops at the door: {:?}",
            out.origin
        );
        let static_only = CompositeWorld {
            clipmap: &cm,
            entities: &[],
        };
        let out = view.calc_view(&view_input(&ps, &ps, 1000), Some(&static_only));
        assert!((out.origin.x + 80.0).abs() < 1e-3, "{:?}", out.origin);

        // Moving water brush around the eye: underwater FOV wave.
        let mut view = ViewState::default();
        let water = [DynamicEntityCollider::TempBox {
            entity_num: 91,
            origin: Vec3::new(0.0, 0.0, 40.0),
            mins: Vec3::splat(-64.0),
            maxs: Vec3::splat(64.0),
            contents: CONTENTS_WATER,
        }];
        let world = CompositeWorld {
            clipmap: &cm,
            entities: &water,
        };
        let input = view_input(&ps, &ps, 1000);
        assert!(view.calc_view(&input, Some(&world)).underwater);
        assert!(!view.calc_view(&input, Some(&static_only)).underwater);
    }
}
