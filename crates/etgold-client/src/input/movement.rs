//! Pure `CL_CreateCmd` helpers from ET:Legacy `cl_input.c`: keyboard turning
//! (`CL_AdjustAngles`), mouse filtering / strafing (`CL_MouseMove`), analog joystick
//! movement (`CL_JoystickMove`) and double-tap detection (`CL_KeyMove`).

use bevy::math::Vec2;
use etgold_net::UserCmd;

/// `dtType_t` from `bg_public.h`.
pub const DT_NONE: u8 = 0;
/// Double-tapped `+moveleft`.
pub const DT_MOVELEFT: u8 = 1;
/// Double-tapped `+moveright`.
pub const DT_MOVERIGHT: u8 = 2;
/// Double-tapped `+forward`.
pub const DT_FORWARD: u8 = 3;
/// Double-tapped `+back`.
pub const DT_BACK: u8 = 4;
/// Double-tapped `+leanleft`.
pub const DT_LEANLEFT: u8 = 5;
/// Double-tapped `+leanright`.
pub const DT_LEANRIGHT: u8 = 6;
/// Double-tapped `+moveup`.
pub const DT_UP: u8 = 7;
/// Number of `dtType_t` values.
pub const DT_NUM: usize = 8;

/// `dtmapping[]`: the `+action` watched for each `DT_*` value (index 0 unused).
pub const DOUBLE_TAP_ACTIONS: [&str; DT_NUM] = [
    "",
    "moveleft",
    "moveright",
    "forward",
    "back",
    "leanleft",
    "leanright",
    "moveup",
];

/// Joystick axis units: SDL's signed 16-bit range, as fed to `cl.joystickAxis[]`.
pub const JOY_AXIS_MAX: f32 = 32767.0;

/// Number of analog joystick axes (`SDL_CONTROLLER_AXIS_MAX`): LX, LY, RX, RY, LT, RT.
pub const JOY_AXES: usize = 6;

/// Scales an axis to move units so `j_forward`/`j_side` `0.25` reaches 127 at full stick.
///
/// ET applies `j_forward * axis` directly, which saturates `forwardmove` a hair past the
/// dead zone; this keeps the cvar meaning (fraction of full speed per quarter) while making
/// analog sticks proportional.
const JOY_MOVE_SCALE: f32 = 127.0 / 0.25 / JOY_AXIS_MAX;

/// `ClampChar`.
#[must_use]
pub fn clamp_char(v: i32) -> i8 {
    v.clamp(-127, 127) as i8
}

/// Outer stick magnitude threshold (`85%`) where [`JoystickSettings::turn_accel`] begins ramping.
pub const JOY_OUTER_BOOST_START: f32 = 0.85;

/// Joystick cvars (`in_joystick*`, `in_joy*`, `j_*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JoystickSettings {
    /// `in_joystick`: read gamepads at all.
    pub enabled: bool,
    /// `in_joystickNo`: which connected gamepad is `PAD0`.
    pub device: usize,
    /// `in_joystickThreshold`: axial actuation threshold of the digital `PAD0_*STICK_*` keys as
    /// a fraction of full deflection (the analog sticks use the radial deadzones below).
    pub threshold: f32,
    /// `in_joyLeftDeadzone`: circular radial deadzone for the left analog stick (`0.0..=0.6`).
    pub left_deadzone: f32,
    /// `in_joyRightDeadzone`: circular radial deadzone for the right analog stick (`0.0..=0.6`).
    pub right_deadzone: f32,
    /// `in_joyTriggerThreshold`: analog pull threshold for LT/RT digital actuation (`0.02..=0.95`).
    pub trigger_threshold: f32,
    /// `in_joyResponseCurve`: power curve exponent for aim stick response (`1.0` linear .. `3.5`).
    pub response_curve: f32,
    /// `in_joyTurnAccel`: outer-ring turn speed multiplier when aiming past `85%` (`1.0..=3.0`).
    pub turn_accel: f32,
    /// `in_joyZoomScale`: additional look sensitivity multiplier while zoomed/scoped (`0.1..=1.5`).
    pub zoom_scale: f32,
    /// `in_joyRumble`: enable controller haptic feedback.
    pub rumble: bool,
    /// `in_joyRumbleStrength`: master haptic strength multiplier (`0.0..=1.0`).
    pub rumble_strength: f32,
    /// `in_joyGlyphStyle`: `0` Auto, `1` Xbox, `2` PlayStation, `3` Nintendo.
    pub glyph_style: i32,
    /// `in_joyPreset`: active button preset index (`0..=4`).
    pub preset: i32,
    /// `in_joystickUseAnalog`: sticks drive `j_*` analog movement instead of key events.
    pub use_analog: bool,
    /// `j_pitch`.
    pub pitch: f32,
    /// `j_yaw`.
    pub yaw: f32,
    /// `j_forward`.
    pub forward: f32,
    /// `j_side`.
    pub side: f32,
    /// `j_up`.
    pub up: f32,
    /// `j_pitch_axis`.
    pub pitch_axis: i32,
    /// `j_yaw_axis`.
    pub yaw_axis: i32,
    /// `j_forward_axis`.
    pub forward_axis: i32,
    /// `j_side_axis`.
    pub side_axis: i32,
    /// `j_up_axis`.
    pub up_axis: i32,
}

impl Default for JoystickSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            device: 0,
            threshold: 0.25,
            left_deadzone: 0.15,
            right_deadzone: 0.15,
            trigger_threshold: 0.15,
            response_curve: 1.8,
            turn_accel: 1.5,
            zoom_scale: 0.6,
            rumble: true,
            rumble_strength: 0.75,
            glyph_style: 0,
            preset: 0,
            use_analog: true,
            pitch: 0.022,
            yaw: -0.022,
            forward: -0.25,
            side: 0.25,
            up: 0.0,
            pitch_axis: 3,
            yaw_axis: 2,
            forward_axis: 1,
            side_axis: 0,
            up_axis: 4,
        }
    }
}

/// Evaluates the normalized aim stick response curve (`0.0..=turn_accel`) for a radial input
/// magnitude `raw_mag` in `[0, 1]`.
///
/// Shared between the live input pipeline and the Settings response-curve visualizer so the
/// graph matches in-game stick feel exactly.
#[must_use]
pub fn response_curve_sample(
    raw_mag: f32,
    deadzone: f32,
    response_curve: f32,
    turn_accel: f32,
) -> f32 {
    if !raw_mag.is_finite() {
        return 0.0;
    }
    let dz = deadzone.clamp(0.0, 0.95);
    let mag = raw_mag.abs().min(1.0);
    if mag <= dz {
        return 0.0;
    }
    let normalized = ((mag - dz) / (1.0 - dz)).clamp(0.0, 1.0);
    let exp = response_curve.clamp(1.0, 3.5);
    let curved = normalized.powf(exp);
    let boost_mult = turn_accel.clamp(1.0, 3.0);
    if normalized > JOY_OUTER_BOOST_START && boost_mult > 1.0 {
        let t =
            ((normalized - JOY_OUTER_BOOST_START) / (1.0 - JOY_OUTER_BOOST_START)).clamp(0.0, 1.0);
        // Smoothstep ramp into outer turn boost so turning feels continuous.
        let smooth = t * t * (3.0 - 2.0 * t);
        curved * (1.0 + (boost_mult - 1.0) * smooth)
    } else {
        curved
    }
}

/// Circular (radial) deadzone + optional power curve for a 2D analog stick `(x, y)` in `[-1, 1]`.
///
/// Preserves exact stick angle (avoiding axial cross snapping) and returns processed `(x, y)`
/// normalized to `[-1, 1]` (or scaled up to `turn_accel` if `turn_accel > 1.0`).
#[must_use]
pub fn apply_radial_stick(
    x: f32,
    y: f32,
    deadzone: f32,
    response_curve: f32,
    turn_accel: f32,
) -> [f32; 2] {
    if !x.is_finite() || !y.is_finite() {
        return [0.0, 0.0];
    }
    let raw_mag = x.hypot(y);
    if raw_mag <= f32::EPSILON {
        return [0.0, 0.0];
    }
    let out_mag = response_curve_sample(raw_mag, deadzone, response_curve, turn_accel);
    if out_mag <= 0.0 {
        return [0.0, 0.0];
    }
    let dir_x = x / raw_mag;
    let dir_y = y / raw_mag;
    [dir_x * out_mag, dir_y * out_mag]
}

/// SDL game-controller dead zone: ramps smoothly from the threshold to full deflection.
///
/// `raw` is in `[-1, 1]`; the result is in joystick axis units (`±32767`).
#[must_use]
pub fn apply_deadzone(raw: f32, threshold: f32) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let threshold = threshold.clamp(0.0, 0.99);
    let f = ((raw.abs().min(1.0) - threshold) / (1.0 - threshold)).max(0.0);
    (JOY_AXIS_MAX * f).trunc() * raw.signum()
}

/// `m_filter`: averages this frame's mouse delta with the previous frame's.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MouseFilter {
    prev: Vec2,
}

impl MouseFilter {
    /// Returns the delta to apply this frame and remembers `raw` for the next one.
    pub fn filter(&mut self, raw: Vec2, enabled: bool) -> Vec2 {
        let out = if enabled {
            (raw + self.prev) * 0.5
        } else {
            raw
        };
        self.prev = raw;
        out
    }

    /// Forgets history (`in_restart`, focus changes).
    pub fn reset(&mut self) {
        self.prev = Vec2::ZERO;
    }
}

/// Button states sampled for one usercmd (fractions as from `CL_KeyState`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TurnKeys {
    /// `+speed` held.
    pub speed: bool,
    /// `+strafe` held.
    pub strafe: bool,
    /// `+left` state.
    pub left: f32,
    /// `+right` state.
    pub right: f32,
    /// `+lookup` state.
    pub lookup: f32,
    /// `+lookdown` state.
    pub lookdown: f32,
}

/// `CL_AdjustAngles`: keyboard turning by `cl_yawspeed` / `cl_pitchspeed` degrees per second,
/// scaled by `cl_anglespeedkey` while `+speed` is held.
pub fn adjust_angles(
    angles: &mut [f32; 3],
    keys: TurnKeys,
    frame_msec: i32,
    yawspeed: f32,
    pitchspeed: f32,
    anglespeedkey: f32,
) {
    let mut speed = 0.001 * frame_msec as f32;
    if keys.speed {
        speed *= anglespeedkey;
    }
    if !keys.strafe {
        angles[1] -= speed * yawspeed * keys.right;
        angles[1] += speed * yawspeed * keys.left;
    }
    angles[0] -= speed * pitchspeed * keys.lookup;
    angles[0] += speed * pitchspeed * keys.lookdown;
}

/// Mouse cvars consumed by [`mouse_move`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseMoveParams {
    /// `sensitivity`.
    pub sensitivity: f32,
    /// `cl_mouseAccel`.
    pub accel: f32,
    /// `m_pitch` (sign-flipped when inverted).
    pub m_pitch: f32,
    /// `m_yaw`.
    pub m_yaw: f32,
    /// `m_side`.
    pub m_side: f32,
    /// `m_forward`.
    pub m_forward: f32,
    /// `+mlook` held or `cl_freelook 1`.
    pub mlook: bool,
    /// `+strafe` held.
    pub strafe: bool,
}

/// `CL_MouseMove`: applies an (already filtered) mouse delta to the view angles, or to
/// `rightmove` / `forwardmove` while `+strafe` is held or mouse-look is off.
pub fn mouse_move(
    angles: &mut [f32; 3],
    cmd: &mut UserCmd,
    delta: Vec2,
    frame_msec: i32,
    p: &MouseMoveParams,
) {
    if !delta.x.is_finite() || !delta.y.is_finite() {
        return;
    }
    let frame_msec = frame_msec.max(1) as f32;
    let rate = delta.length() / frame_msec;
    let accel_sensitivity = p.sensitivity + rate * p.accel;
    let mx = delta.x * accel_sensitivity;
    let my = delta.y * accel_sensitivity;
    if mx == 0.0 && my == 0.0 {
        return;
    }

    // Normalize `+strafe` sensitivity to 125 fps.
    let strafe_scale = 0.008 * (1000.0 / frame_msec);
    if p.strafe {
        cmd.right_move =
            clamp_char((f32::from(cmd.right_move) + p.m_side * strafe_scale * mx) as i32);
    } else {
        angles[1] -= p.m_yaw * mx;
    }
    if p.mlook && !p.strafe {
        angles[0] += p.m_pitch * my;
    } else {
        cmd.forward_move =
            clamp_char((f32::from(cmd.forward_move) - p.m_forward * strafe_scale * my) as i32);
    }
}

/// `CL_JoystickMove`: maps analog axes (joystick units, SDL sign convention) through the
/// `j_*` cvars onto view angles and move values.
#[allow(clippy::too_many_arguments)]
pub fn joystick_move(
    angles: &mut [f32; 3],
    cmd: &mut UserCmd,
    axes: &[f32; JOY_AXES],
    frame_msec: i32,
    speed: bool,
    strafe: bool,
    mlook: bool,
    anglespeedkey: f32,
    j: &JoystickSettings,
) {
    joystick_move_scaled(
        angles,
        cmd,
        axes,
        frame_msec,
        speed,
        strafe,
        mlook,
        anglespeedkey,
        1.0,
        j,
    );
}

/// [`joystick_move`] with `cgame_sensitivity` zoom scaling (`in_joyZoomScale` applied when zoomed).
#[allow(clippy::too_many_arguments)]
pub fn joystick_move_scaled(
    angles: &mut [f32; 3],
    cmd: &mut UserCmd,
    axes: &[f32; JOY_AXES],
    frame_msec: i32,
    speed: bool,
    strafe: bool,
    mlook: bool,
    anglespeedkey: f32,
    cgame_sensitivity: f32,
    j: &JoystickSettings,
) {
    let axis = |index: i32| {
        usize::try_from(index)
            .ok()
            .and_then(|i| axes.get(i))
            .copied()
            .unwrap_or(0.0)
    };
    let yaw = j.yaw * axis(j.yaw_axis);
    let right = j.side * axis(j.side_axis);
    let forward = j.forward * axis(j.forward_axis);
    let pitch = j.pitch * axis(j.pitch_axis);
    let up = j.up * axis(j.up_axis);

    let mut anglespeed = 0.001 * frame_msec as f32;
    if speed {
        anglespeed *= anglespeedkey;
    }
    let cg_scale = if cgame_sensitivity.is_finite() {
        cgame_sensitivity.max(0.0)
    } else {
        1.0
    };
    if cg_scale < 0.999 {
        anglespeed *= cg_scale * j.zoom_scale.clamp(0.1, 1.5);
    }
    let add =
        |current: i8, v: f32| clamp_char(i32::from(current) + (v * JOY_MOVE_SCALE).round() as i32);

    if strafe {
        angles[1] += anglespeed * right;
        cmd.right_move = add(cmd.right_move, yaw);
    } else {
        angles[1] += anglespeed * yaw;
        cmd.right_move = add(cmd.right_move, right);
    }
    if mlook {
        angles[0] += anglespeed * forward;
        cmd.forward_move = add(cmd.forward_move, pitch);
    } else {
        angles[0] += anglespeed * pitch;
        cmd.forward_move = add(cmd.forward_move, forward);
    }
    cmd.up_move = add(cmd.up_move, up);
}

/// `cl.doubleTap`: per-`DT_*` press / release timestamps (ms).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DoubleTapState {
    pressed_time: [i32; DT_NUM],
    released_time: [i32; DT_NUM],
    last_double_tap: i32,
}

impl DoubleTapState {
    /// The double-tap block of `CL_KeyMove`.
    ///
    /// `down[i]` is whether the action of `DT_*` value `i` is held or was tapped this frame;
    /// `now_ms` is `com_frameTime`, `frame_msec` is `cls.frametime` and `delay` is
    /// `cl_doubletapdelay`. Returns the `DT_*` value for this usercmd.
    pub fn update(&mut self, now_ms: i32, frame_msec: i32, delay: i32, down: [bool; DT_NUM]) -> u8 {
        // `cl_doubletapdelay 0` disables double taps outright, so a hitch-sized `frame_msec`
        // window can never turn two quick taps into one.
        if delay <= 0 {
            self.pressed_time = [0; DT_NUM];
            self.released_time = [0; DT_NUM];
            return DT_NONE;
        }
        let mut result = DT_NONE;
        // Double tap only once every `delay + 150` msec (plus a frame for low fps).
        if now_ms.wrapping_sub(self.last_double_tap) <= delay + 150 + frame_msec {
            return result;
        }
        let window = delay + frame_msec;
        for (i, &key_down) in down.iter().enumerate().skip(1) {
            let since_press = now_ms.wrapping_sub(self.pressed_time[i]);
            let since_release = now_ms.wrapping_sub(self.released_time[i]);
            if key_down && self.pressed_time[i] == 0 {
                self.pressed_time[i] = now_ms;
            } else if key_down && self.released_time[i] != 0 && since_press >= window {
                // The previous tap expired before a key-up frame reset it: this press starts a
                // new double tap instead of being swallowed until release.
                self.pressed_time[i] = now_ms;
                self.released_time[i] = 0;
            } else if !key_down && self.released_time[i] == 0 && since_press < window {
                self.released_time[i] = now_ms;
            } else if key_down && since_press < window && since_release < window {
                self.pressed_time[i] = 0;
                self.released_time[i] = 0;
                result = i as u8;
                self.last_double_tap = now_ms;
            } else if !key_down
                && (self.pressed_time[i] != 0 || self.released_time[i] != 0)
                && since_press >= window
            {
                self.pressed_time[i] = 0;
                self.released_time[i] = 0;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m_filter_halves_a_single_frame_spike() {
        let mut filter = MouseFilter::default();
        let spike = Vec2::new(40.0, -20.0);
        assert_eq!(filter.filter(Vec2::ZERO, true), Vec2::ZERO);
        assert_eq!(filter.filter(spike, true), spike * 0.5);
        // The other half lands on the following frame.
        assert_eq!(filter.filter(Vec2::ZERO, true), spike * 0.5);
        assert_eq!(filter.filter(Vec2::ZERO, true), Vec2::ZERO);

        let mut off = MouseFilter::default();
        assert_eq!(off.filter(spike, false), spike);
        assert_eq!(off.filter(Vec2::ZERO, false), Vec2::ZERO);
    }

    #[test]
    fn keyboard_turning_uses_yaw_pitch_and_anglespeedkey() {
        let mut angles = [0.0; 3];
        let keys = TurnKeys {
            left: 1.0,
            lookdown: 1.0,
            ..TurnKeys::default()
        };
        // 8 ms at 140 deg/s.
        adjust_angles(&mut angles, keys, 8, 140.0, 140.0, 1.5);
        assert!((angles[1] - 1.12).abs() < 1e-5);
        assert!((angles[0] - 1.12).abs() < 1e-5);

        // +speed multiplies by cl_anglespeedkey; +right turns the other way.
        let mut angles = [0.0; 3];
        let keys = TurnKeys {
            speed: true,
            right: 1.0,
            lookup: 0.5,
            ..TurnKeys::default()
        };
        adjust_angles(&mut angles, keys, 10, 140.0, 100.0, 1.5);
        assert!((angles[1] + 2.1).abs() < 1e-5);
        assert!((angles[0] + 0.75).abs() < 1e-5);

        // +strafe suppresses keyboard yaw.
        let mut angles = [0.0; 3];
        let keys = TurnKeys {
            strafe: true,
            left: 1.0,
            ..TurnKeys::default()
        };
        adjust_angles(&mut angles, keys, 8, 140.0, 140.0, 1.5);
        assert_eq!(angles[1], 0.0);
    }

    fn params() -> MouseMoveParams {
        MouseMoveParams {
            sensitivity: 2.0,
            accel: 0.0,
            m_pitch: 0.022,
            m_yaw: 0.022,
            m_side: 0.25,
            m_forward: 0.25,
            mlook: true,
            strafe: false,
        }
    }

    #[test]
    fn mouse_move_turns_or_strafes() {
        let mut angles = [0.0; 3];
        let mut cmd = UserCmd::default();
        mouse_move(&mut angles, &mut cmd, Vec2::new(10.0, 5.0), 8, &params());
        assert!((angles[1] + 0.44).abs() < 1e-5);
        assert!((angles[0] - 0.22).abs() < 1e-5);
        assert_eq!((cmd.right_move, cmd.forward_move), (0, 0));

        // +strafe: X becomes rightmove and Y forwardmove (normalized to 125 fps).
        let mut angles = [0.0; 3];
        let mut cmd = UserCmd::default();
        let strafe = MouseMoveParams {
            strafe: true,
            ..params()
        };
        mouse_move(&mut angles, &mut cmd, Vec2::new(10.0, -20.0), 8, &strafe);
        assert_eq!(angles, [0.0; 3]);
        assert_eq!(cmd.right_move, 5); // 0.25 * 1.0 * 20
        assert_eq!(cmd.forward_move, 10); // -0.25 * 1.0 * -40

        // cl_freelook 0 without +mlook: Y moves forward/back instead of pitching.
        let mut angles = [0.0; 3];
        let mut cmd = UserCmd::default();
        let nolook = MouseMoveParams {
            mlook: false,
            ..params()
        };
        mouse_move(&mut angles, &mut cmd, Vec2::new(0.0, 400.0), 8, &nolook);
        assert_eq!(angles[0], 0.0);
        assert_eq!(cmd.forward_move, -127);
    }

    #[test]
    fn deadzone_ramps_from_threshold() {
        assert_eq!(apply_deadzone(0.2, 0.25), 0.0);
        assert_eq!(apply_deadzone(-0.25, 0.25), 0.0);
        assert_eq!(apply_deadzone(1.0, 0.25), JOY_AXIS_MAX);
        assert_eq!(apply_deadzone(-1.0, 0.25), -JOY_AXIS_MAX);
        let half = apply_deadzone(0.625, 0.25);
        assert!((half - JOY_AXIS_MAX * 0.5).abs() <= 1.0);
        assert_eq!(apply_deadzone(f32::NAN, 0.25), 0.0);
    }

    #[test]
    fn left_stick_gives_proportional_moves() {
        let j = JoystickSettings::default();
        let run = |lx: f32, ly_sdl: f32| {
            let mut axes = [0.0; JOY_AXES];
            axes[0] = apply_deadzone(lx, j.threshold);
            axes[1] = apply_deadzone(ly_sdl, j.threshold);
            let mut angles = [0.0; 3];
            let mut cmd = UserCmd::default();
            joystick_move(
                &mut angles,
                &mut cmd,
                &axes,
                8,
                false,
                false,
                false,
                1.5,
                &j,
            );
            (cmd.forward_move, cmd.right_move)
        };
        // Full forward (SDL Y is negative when pushed up).
        assert_eq!(run(0.0, -1.0), (127, 0));
        // Half deflection past the dead zone gives roughly half speed.
        let (fwd, _) = run(0.0, -0.625);
        assert!((60..=66).contains(&fwd), "forward {fwd}");
        let (_, side) = run(0.4375, 0.0);
        assert!((28..=35).contains(&side), "side {side}");
        // Inside the dead zone nothing moves.
        assert_eq!(run(0.1, 0.2), (0, 0));
        assert_eq!(run(-1.0, 1.0), (-127, -127));
    }

    #[test]
    fn right_stick_turns_by_j_yaw_and_j_pitch() {
        let j = JoystickSettings::default();
        let mut axes = [0.0; JOY_AXES];
        axes[2] = JOY_AXIS_MAX; // full right
        axes[3] = JOY_AXIS_MAX; // full down (SDL)
        let mut angles = [0.0; 3];
        let mut cmd = UserCmd::default();
        joystick_move(
            &mut angles,
            &mut cmd,
            &axes,
            10,
            false,
            false,
            false,
            1.5,
            &j,
        );
        // 0.01 s * -0.022 * 32767 = -7.2 degrees of yaw (turning right).
        assert!((angles[1] + 7.208_74).abs() < 1e-3);
        assert!((angles[0] - 7.208_74).abs() < 1e-3);
        assert_eq!((cmd.forward_move, cmd.right_move), (0, 0));
    }

    fn tap(index: u8) -> [bool; DT_NUM] {
        let mut down = [false; DT_NUM];
        down[usize::from(index)] = true;
        down
    }

    #[test]
    fn double_tap_lean_within_delay() {
        let mut dt = DoubleTapState::default();
        let none = [false; DT_NUM];
        let delay = 250;
        let mut t = 10_000;
        // press, release, press within the delay window -> DT_LEANRIGHT.
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANRIGHT)), DT_NONE);
        t += 80;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 80;
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANRIGHT)), DT_LEANRIGHT);
        // Held afterwards does not retrigger, and the 150 ms lockout applies.
        t += 8;
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANRIGHT)), DT_NONE);

        // Lean left too slowly: no double tap.
        let mut dt = DoubleTapState::default();
        let mut t = 50_000;
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANLEFT)), DT_NONE);
        t += 200;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 200;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 10;
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANLEFT)), DT_NONE);
        // ...but a quick second double tap then works.
        t += 50;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 50;
        assert_eq!(dt.update(t, 8, delay, tap(DT_LEANLEFT)), DT_LEANLEFT);
    }

    #[test]
    fn double_tap_disabled_by_zero_delay_even_on_frame_hitches() {
        let mut dt = DoubleTapState::default();
        let none = [false; DT_NUM];
        let mut t = 5_000;
        // 100 msec hitch frames used to open a 100 msec window with `cl_doubletapdelay 0`.
        for _ in 0..4 {
            assert_eq!(dt.update(t, 100, 0, tap(DT_FORWARD)), DT_NONE);
            t += 30;
            assert_eq!(dt.update(t, 100, 0, none), DT_NONE);
            t += 30;
        }
    }

    #[test]
    fn expired_tap_does_not_swallow_the_next_press() {
        let mut dt = DoubleTapState::default();
        let none = [false; DT_NUM];
        let delay = 250;
        let mut t = 20_000;
        // Tap W, release, then press again just after the window expired.
        assert_eq!(dt.update(t, 8, delay, tap(DT_FORWARD)), DT_NONE);
        t += 80;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 180;
        assert_eq!(dt.update(t, 8, delay, tap(DT_FORWARD)), DT_NONE);
        // That press is the first tap of a new double tap.
        t += 60;
        assert_eq!(dt.update(t, 8, delay, none), DT_NONE);
        t += 60;
        assert_eq!(dt.update(t, 8, delay, tap(DT_FORWARD)), DT_FORWARD);
    }

    #[test]
    fn double_tap_disabled_by_default_delay() {
        // cl_doubletapdelay 0 (ET:Legacy default) only accepts taps inside one frame.
        let mut dt = DoubleTapState::default();
        let mut t = 1_000;
        let none = [false; DT_NUM];
        assert_eq!(dt.update(t, 8, 0, tap(DT_FORWARD)), DT_NONE);
        t += 8;
        assert_eq!(dt.update(t, 8, 0, none), DT_NONE);
        t += 8;
        assert_eq!(dt.update(t, 8, 0, tap(DT_FORWARD)), DT_NONE);
    }

    #[test]
    fn radial_deadzone_preserves_diagonal_angle_and_curves_aim() {
        // Inside radial deadzone -> zero.
        assert_eq!(apply_radial_stick(0.1, 0.1, 0.15, 1.8, 1.5), [0.0, 0.0]);
        // Exact 45-degree diagonal preserves x == y.
        let diag = apply_radial_stick(0.5, 0.5, 0.15, 2.0, 1.0);
        assert!(diag[0] > 0.0 && diag[1] > 0.0);
        assert!((diag[0] - diag[1]).abs() < 1e-5);
        // Curve exponent > 1 makes mid-deflection finer than linear.
        let linear = response_curve_sample(0.5, 0.15, 1.0, 1.0);
        let curved = response_curve_sample(0.5, 0.15, 2.0, 1.0);
        assert!(curved < linear, "precision curve should soften mid-stick");
        // Full deflection with outer boost reaches turn_accel multiplier.
        let boosted = response_curve_sample(1.0, 0.15, 2.0, 1.6);
        assert!((boosted - 1.6).abs() < 1e-5);
    }

    #[test]
    fn zoom_scale_reduces_joystick_turn_rate_when_zoomed() {
        let j = JoystickSettings {
            zoom_scale: 0.5,
            ..JoystickSettings::default()
        };
        let mut axes = [0.0; JOY_AXES];
        axes[2] = JOY_AXIS_MAX;
        let mut unzoomed = [0.0; 3];
        let mut cmd = UserCmd::default();
        joystick_move_scaled(
            &mut unzoomed,
            &mut cmd,
            &axes,
            10,
            false,
            false,
            false,
            1.5,
            1.0,
            &j,
        );
        let mut zoomed = [0.0; 3];
        joystick_move_scaled(
            &mut zoomed,
            &mut cmd,
            &axes,
            10,
            false,
            false,
            false,
            1.5,
            0.5,
            &j,
        );
        // cgame_sensitivity 0.5 * zoom_scale 0.5 = 0.25x turn rate.
        assert!((zoomed[1] - unzoomed[1] * 0.25).abs() < 1e-3);
    }
}
