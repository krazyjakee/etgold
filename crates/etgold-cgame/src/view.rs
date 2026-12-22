//! Render view (`cg_view.c` `CG_CalcViewValues` / `CG_CalcFov` / `CG_Zoom`): ET:Legacy Hor+
//! widescreen FOV, `cg_bobbing` view bob, damage kick (`CG_DamageFeedback`), `EV_SHAKE` camera
//! shake, third-person and death cameras, binocular / scope zoom with `zoomin` / `zoomout`
//! stepping, scoped mouse sensitivity and mounted-weapon FOV.
//!
//! Angles are id Tech 3 `[pitch, yaw, roll]` degrees in native Z-up space.

use std::f32::consts::PI;

use etgold_net::{PlayerState, short2angle};
use etgold_physics::bg_rules::scoped_sway_angles;
use etgold_physics::weapon::{
    VIEWLOCK_JITTER, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_RIFLE, WEAPON_TYPE_SCOPED,
    WEAPON_TYPE_SET,
};
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, CompositeWorld, EntityFlags,
    IndexedCompositeWorld, MASK_SOLID, PERS_HWEAPON_USE, PmFlags, PmoveWorld, STAT_HEALTH,
    TraceResult, angle_vectors, weapon_entry, weapon_has_all_types,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::bg_public::{PERS_SPAWN_COUNT, PM_DEAD, PM_FREEZE, PM_INTERMISSION, STAT_DEAD_YAW};
use crate::weapons::{WeaponId, zoom_limits};

mod offsets;
mod zoom;

/// Internal view-trace world adapter supporting both [`CompositeWorld`] (public API) and
/// pre-indexed [`IndexedCompositeWorld`] (hot runtime path).
#[derive(Clone, Copy)]
pub(super) enum ViewWorld<'a, 'b> {
    Composite(&'a CompositeWorld<'b>),
    Indexed(&'a IndexedCompositeWorld<'b>),
}

impl ViewWorld<'_, '_> {
    fn box_trace(
        self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        match self {
            Self::Composite(w) => w.box_trace(start, end, mins, maxs, content_mask),
            Self::Indexed(w) => w.box_trace(start, end, mins, maxs, content_mask),
        }
    }

    pub(super) fn point_contents(self, point: Vec3) -> u32 {
        match self {
            Self::Composite(w) => PmoveWorld::point_contents(w, point),
            Self::Indexed(w) => PmoveWorld::point_contents(w, point),
        }
    }
}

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

const WAVE_AMPLITUDE: f32 = 1.0;
const WAVE_FREQUENCY: f32 = 0.4;
const VIEWLOCK_MEDIC: i32 = 7;
/// Minimum horizontal distance (units) between the downed body and a locked medic before holding
/// the last yaw instead of calling `atan2` on a near-zero horizontal vector.
const MEDIC_LOCK_MIN_HORIZ: f32 = 8.0;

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
    /// Vehicle seats without personal weapons use their own camera and optics.
    pub seat_hides_weapon: bool,
    /// `cg.demoPlayback`.
    pub demo_playback: bool,
    /// Lerp origin of `ps.viewlocked_entNum` (medic to look at, mounted gun), if visible.
    pub viewlock_target: Option<Vec3>,
    /// Optional live render-frame view angles overriding `ps.viewangles` without cloning
    /// [`PlayerState`].
    pub viewangles_override: Option<Vec3>,
}

impl ViewInput<'_> {
    #[inline]
    fn effective_viewangles(&self) -> Vec3 {
        self.viewangles_override.unwrap_or(self.ps.viewangles)
    }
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
    /// Last `(client_num, spawn_count, viewheight)` seen by `check_viewheight_sub`.
    #[serde(default)]
    last_viewheight: Option<(i32, i32, i32)>,
    /// Last stable yaw used while locked onto a nearby medic (`VIEWLOCK_MEDIC`), held if the
    /// medic stands directly over the downed body (`horiz < MEDIC_LOCK_MIN_HORIZ`).
    #[serde(default)]
    last_medic_yaw: Option<f32>,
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
            last_medic_yaw: None,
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
        self.last_medic_yaw = None;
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

        // Vehicle occupants ride at vehicle velocity without running; keep damage kick, skip
        // walk/run pitch, roll, and vertical head bob.
        if etgold_net::decode_player_vehicle_seat(ps).is_some() {
            return (angles, 0.0);
        }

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

    /// Compute `[pitch, yaw, 0]` from `origin` toward a locked medic (`VIEWLOCK_MEDIC`), holding
    /// the last stable yaw when the horizontal separation is near zero so standing over the body
    /// never flips `atan2` by 180°.
    fn medic_lock_angles(&mut self, ps: &PlayerState, origin: Vec3, target: Vec3) -> Vec3 {
        let to = target - origin;
        let horiz = to.x.hypot(to.y);
        if horiz >= MEDIC_LOCK_MIN_HORIZ {
            let yaw = to.y.atan2(to.x).to_degrees();
            let pitch = (-to.z.atan2(horiz).to_degrees()).clamp(-45.0, 45.0);
            self.last_medic_yaw = Some(yaw);
            Vec3::new(pitch, yaw, 0.0)
        } else {
            let yaw = self
                .last_medic_yaw
                .unwrap_or_else(|| short2angle(ps.stats[STAT_DEAD_YAW]));
            Vec3::new(0.0, yaw, 0.0)
        }
    }

    /// `CG_OffsetThirdPersonView`: back the camera away from the eye, tracing (`CG_Trace`)
    /// against the world and the solid entities (doors, tanks, constructibles).
    fn third_person_view(
        &self,
        ps: &PlayerState,
        eye: Vec3,
        angles: Vec3,
        medic_locked: bool,
        world: Option<ViewWorld<'_, '_>>,
    ) -> (Vec3, Vec3) {
        let s = &self.settings;
        let mut angles = angles;
        let mut focus_angles = angles;
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        if ps.stats[STAT_HEALTH] <= 0 && !pm_flags.contains(PmFlags::LIMBO) && !medic_locked {
            let yaw = short2angle(ps.stats[STAT_DEAD_YAW]);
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
    fn zoom_sway(&self, ps: &PlayerState, time: i32) -> Vec3 {
        if self.zoom_val == 0.0
            || self.zoomed_binoc
            || eflags(ps).intersects(EntityFlags::MG42_ACTIVE | EntityFlags::AAGUN_ACTIVE)
        {
            return Vec3::ZERO;
        }
        scoped_sway_angles(Vec3::ZERO, ps.aim_spread_scale, time)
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
        self.calc_view_with(input, world.map(ViewWorld::Composite))
    }

    /// [`Self::calc_view`] backed by a caller-owned pre-synced [`IndexedCompositeWorld`].
    pub fn calc_view_indexed(
        &mut self,
        input: &ViewInput<'_>,
        world: Option<&IndexedCompositeWorld<'_>>,
    ) -> ViewOutput {
        self.calc_view_with(input, world.map(ViewWorld::Indexed))
    }

    fn calc_view_with(
        &mut self,
        input: &ViewInput<'_>,
        world: Option<ViewWorld<'_, '_>>,
    ) -> ViewOutput {
        let ps = input.ps;
        let snap = input.snap_ps;

        if ps.pm_type == PM_INTERMISSION {
            let (fov_x, fov_y, underwater) = self.calc_fov_with(input, false, ps.origin, world);
            return ViewOutput {
                origin: ps.origin,
                angles: input.effective_viewangles(),
                fov_x,
                fov_y,
                zoom_sensitivity: self.zoom_sensitivity,
                third_person: false,
                scoped: false,
                binoculars: false,
                underwater,
            };
        }

        if etgold_net::decode_player_vehicle_seat(ps).is_some() {
            self.bobcycle = 0;
            self.bobfracsin = 0.0;
            self.lastvalid_bobfracsin = 0.0;
            self.xyspeed = 0.0;
        } else {
            if self.bobfracsin > 0.0 && ps.bob_cycle == 0 {
                self.lastvalid_bobcycle = self.bobcycle;
                self.lastvalid_bobfracsin = self.bobfracsin;
            }
            self.bobcycle = (ps.bob_cycle & 128) >> 7;
            self.bobfracsin = ((ps.bob_cycle & 127) as f32 / 127.0 * PI).sin().abs();
            self.xyspeed = ps.velocity.x.hypot(ps.velocity.y);
        }

        let third_person = self.rendering_third_person(snap);
        let mut angles = input.effective_viewangles();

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
        let medic_target = (ps.stats[STAT_HEALTH] <= 0
            && !PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::LIMBO)
            && ps.viewlocked == VIEWLOCK_MEDIC)
            .then_some(input.viewlock_target)
            .flatten();
        if medic_target.is_none() {
            self.last_medic_yaw = None;
        }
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
                base = target + angle_vectors(input.effective_viewangles()).0 * back;
                base.z = input.origin.z;
            }
            let eye = base + Vec3::new(0.0, 0.0, ps.viewheight as f32);
            // Aim from the downed body toward the locked medic *before* backing the third-person
            // camera away so the camera always sits behind the body opposite the medic instead of
            // sitting between the body and an approaching medic (where `target - origin` flips
            // 180° as the medic nears the camera).
            if let Some(target) = medic_target {
                angles = self.medic_lock_angles(ps, eye, target);
            }
            (origin, angles) =
                self.third_person_view(ps, eye, angles, medic_target.is_some(), world);
        } else if dead {
            // Like the reference this is unreachable while `cg.renderingThirdPerson` includes
            // `health <= 0` (wounded players get the third-person body camera); kept for parity
            // with `CG_OffsetFirstPersonView`.
            angles.z = 40.0;
            angles.x = -15.0;
            angles.y = if snap.viewlocked == VIEWLOCK_MEDIC {
                0.0
            } else {
                short2angle(snap.stats[STAT_DEAD_YAW])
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
            self.update_zoom(input, third_person);
            angles = offset_angles + self.zoom_sway(ps, input.time);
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
            if !third_person && ps.viewlocked == VIEWLOCK_MEDIC {
                angles = self.medic_lock_angles(ps, origin, target);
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

        let (fov_x, fov_y, underwater) = self.calc_fov_with(input, third_person, origin, world);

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
mod tests;
