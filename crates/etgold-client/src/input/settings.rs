//! [`InputSettings`]: mouse, keyboard and joystick cvars mirrored for the input systems.

use bevy::prelude::*;
use etgold_cvar::CvarRegistry;

use super::movement::JoystickSettings;

/// Default mouse sensitivity (`sensitivity`, calibrated for modern 800–1600 DPI mice while
/// keeping exact canonical `m_yaw` / `m_pitch` = `0.022` degrees per count).
pub const DEFAULT_SENSITIVITY: f32 = 1.5;

/// Mouse, keyboard and joystick tuning matching classic Quake / W:ET / ET:Legacy cvars.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct InputSettings {
    /// Mouse sensitivity multiplier (`sensitivity`, default [`DEFAULT_SENSITIVITY`]).
    pub sensitivity: f32,
    /// Degrees of pitch per raw mouse count (`m_pitch`, default `0.022`).
    pub m_pitch: f32,
    /// Degrees of yaw per raw mouse count (`m_yaw`, default `0.022`).
    pub m_yaw: f32,
    /// Optional mouse acceleration factor (`cl_mouseAccel`, default `0.0`).
    pub cl_mouse_accel: f32,
    /// `in_raw`: unaccelerated device deltas (`true`) or OS-accelerated cursor deltas.
    pub raw_input: bool,
    /// Invert vertical mouse pitch axis.
    pub invert_y: bool,
    /// `m_filter`: average the last two frames of mouse movement.
    pub m_filter: bool,
    /// `m_side`: mouse strafe speed while `+strafe` is held.
    pub m_side: f32,
    /// `m_forward`: mouse forward speed while mouse-look is off.
    pub m_forward: f32,
    /// `cl_freelook`: mouse Y looks up/down without `+mlook`.
    pub cl_freelook: bool,
    /// `cl_yawspeed`: `+left` / `+right` degrees per second.
    pub cl_yawspeed: f32,
    /// `cl_pitchspeed`: `+lookup` / `+lookdown` degrees per second.
    pub cl_pitchspeed: f32,
    /// `cl_anglespeedkey`: keyboard / joystick turn multiplier while `+speed` is held.
    pub cl_anglespeedkey: f32,
    /// `cl_run`: run by default (`+speed` walks).
    pub cl_run: bool,
    /// `cl_doubletapdelay`: double-tap window in msec (`0` effectively disables it).
    pub cl_doubletapdelay: i32,
    /// `in_mouse`: `0` disables mouse look and cursor capture.
    pub in_mouse: i32,
    /// `in_nograb`: never lock the cursor.
    pub in_nograb: bool,
    /// `in_physicalKeys`: bind by key position (`1`) instead of the layout's letters (`0`).
    pub physical_keys: bool,
    /// Gamepad cvars.
    pub joy: JoystickSettings,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            sensitivity: DEFAULT_SENSITIVITY,
            m_pitch: 0.022,
            m_yaw: 0.022,
            cl_mouse_accel: 0.0,
            raw_input: true,
            invert_y: false,
            m_filter: false,
            m_side: 0.25,
            m_forward: 0.25,
            cl_freelook: true,
            cl_yawspeed: 140.0,
            cl_pitchspeed: 140.0,
            cl_anglespeedkey: 1.5,
            cl_run: true,
            cl_doubletapdelay: 0,
            in_mouse: 1,
            in_nograb: false,
            physical_keys: false,
            joy: JoystickSettings::default(),
        }
    }
}

impl InputSettings {
    /// Synchronizes settings from a [`CvarRegistry`] for every corresponding cvar that exists.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        let finite = |name: &str| cvars.get_f32(name).filter(|v| v.is_finite());
        if let Some(v) = finite("sensitivity")
            && v > 0.0
        {
            self.sensitivity = v.clamp(0.01, 50.0);
        }
        if let Some(v) = finite("m_pitch") {
            self.m_pitch = v;
            self.invert_y = v < 0.0;
        }
        if let Some(v) = finite("cl_mouseAccel")
            && v >= 0.0
        {
            self.cl_mouse_accel = v.clamp(0.0, 20.0);
        }
        if let Some(v) = cvars.get_i32("cl_doubletapdelay") {
            self.cl_doubletapdelay = v.max(0);
        }
        if let Some(v) = cvars.get_i32("in_mouse") {
            self.in_mouse = v;
        }

        let joy = &mut self.joy;
        if let Some(v) = cvars.get_i32("in_joystickNo") {
            joy.auto_device = v == -1;
            joy.device = usize::try_from(v).unwrap_or(0);
        }
        for (name, slot, min, max) in [
            ("in_joystickThreshold", &mut joy.threshold, 0.0, 0.99),
            ("in_joyLeftDeadzone", &mut joy.left_deadzone, 0.0, 0.60),
            ("in_joyRightDeadzone", &mut joy.right_deadzone, 0.0, 0.60),
            (
                "in_joyTriggerThreshold",
                &mut joy.trigger_threshold,
                0.02,
                0.95,
            ),
            ("in_joyResponseCurve", &mut joy.response_curve, 1.0, 3.5),
            ("in_joyTurnAccel", &mut joy.turn_accel, 1.0, 3.0),
            ("in_joyZoomScale", &mut joy.zoom_scale, 0.1, 1.5),
            ("in_joyRumbleStrength", &mut joy.rumble_strength, 0.0, 1.0),
        ] {
            if let Some(v) = finite(name) {
                *slot = v.clamp(min, max);
            }
        }
        for (name, slot, max) in [
            ("in_joyGlyphStyle", &mut joy.glyph_style, 3),
            ("in_joyPreset", &mut joy.preset, 4),
        ] {
            if let Some(v) = cvars.get_i32(name) {
                *slot = v.clamp(0, max);
            }
        }
        for (name, slot) in [
            ("m_yaw", &mut self.m_yaw),
            ("m_side", &mut self.m_side),
            ("m_forward", &mut self.m_forward),
            ("cl_yawspeed", &mut self.cl_yawspeed),
            ("cl_pitchspeed", &mut self.cl_pitchspeed),
            ("cl_anglespeedkey", &mut self.cl_anglespeedkey),
            ("j_pitch", &mut joy.pitch),
            ("j_yaw", &mut joy.yaw),
            ("j_forward", &mut joy.forward),
            ("j_side", &mut joy.side),
            ("j_up", &mut joy.up),
        ] {
            if let Some(v) = finite(name) {
                *slot = v;
            }
        }
        for (name, slot) in [
            ("in_raw", &mut self.raw_input),
            ("m_filter", &mut self.m_filter),
            ("cl_freelook", &mut self.cl_freelook),
            ("cl_run", &mut self.cl_run),
            ("in_nograb", &mut self.in_nograb),
            ("in_physicalKeys", &mut self.physical_keys),
            ("in_joystick", &mut joy.enabled),
            ("in_joyRumble", &mut joy.rumble),
            ("in_joystickUseAnalog", &mut joy.use_analog),
        ] {
            if let Some(v) = cvars.get_bool(name) {
                *slot = v;
            }
        }
        for (name, slot) in [
            ("j_pitch_axis", &mut joy.pitch_axis),
            ("j_yaw_axis", &mut joy.yaw_axis),
            ("j_forward_axis", &mut joy.forward_axis),
            ("j_side_axis", &mut joy.side_axis),
            ("j_up_axis", &mut joy.up_axis),
        ] {
            if let Some(v) = cvars.get_i32(name) {
                *slot = v;
            }
        }
    }

    /// Sets vertical pitch inversion using `m_pitch`'s sign as the single source of truth
    /// (`m_pitch < 0.0` <-> `invert_y = true`), preserving its magnitude (defaulting to `0.022`
    /// if currently zero).
    pub fn set_invert_y(&mut self, invert: bool) {
        let magnitude = if self.m_pitch.is_finite() && self.m_pitch.abs() > f32::EPSILON {
            self.m_pitch.abs()
        } else {
            0.022
        };
        self.m_pitch = if invert { -magnitude } else { magnitude };
        self.invert_y = invert;
    }

    /// Whether the mouse drives the view at all (`in_mouse`).
    #[must_use]
    pub fn mouse_enabled(&self) -> bool {
        self.in_mouse != 0
    }
}
