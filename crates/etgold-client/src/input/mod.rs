//! Bevy 0.20 input capture, Quake keybind dispatch, and `UserCmd` generation (Issues #22,
//! #70, #104, #69).
//!
//! - [`keyboard`]: physical / layout-aware key translation (`in_physicalKeys`).
//! - [`gamepad`]: Bevy gamepads as `PAD0_*` keys and `j_*` analog axes.
//! - [`cursor`]: cursor lock while gameplay input is captured (`in_mouse`, `in_nograb`).
//! - [`movement`]: pure `CL_CreateCmd` math (`m_filter`, turning, double tap, joystick).
//! - [`pacing`]: `com_maxfps` frame limiter and `r_swapInterval` present mode.
//! - [`cvars`]: cvar / command registration.

pub mod binds;
pub mod controller;
pub mod cursor;
pub mod cvars;
pub mod gamepad;
pub mod keyboard;
pub mod movement;
pub mod pacing;

use bevy::ecs::system::SystemParam;
use bevy::input::InputSystems;
use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cvar::CvarRegistry;
use etgold_cvar::parser::split_command_text;
use etgold_net::{UserCmd, buttons};

use crate::cmd::CmdSystems;
use crate::ui::CvarStore;
use crate::ui::console::ConsoleKeysCache;

pub use binds::{InputKey, KeyBindTable, PadKey};
pub use controller::{
    ConnectedGamepadInfo, ControllerButtonPreset, ControllerGlyphStyle, ControllerRumbleQueue,
    GamepadTelemetry, RumblePulse, StickLayout, apply_controller_button_preset, apply_stick_layout,
    friendly_action_label,
};
pub use gamepad::PadKeyInput;
pub use keyboard::BindKeyInput;
pub use movement::{DoubleTapState, JoystickSettings, MouseFilter};
pub use pacing::{
    FramePacer, FramePhaseSummary, FramePhaseTelemetry, FrameTimings, RenderPhaseTimings,
};

/// Command text appended to the shared [`crate::cmd::CommandBuffer`] (`Cbuf_AddText`).
///
/// Keybinds, the console, menus and launch arguments all write this message; the text may
/// hold several `;` / newline separated commands and is executed in arrival order.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ConsoleCommandEvent(pub String);

/// `kbutton_t` action names that get `+name` / `-name` console commands.
pub const KBUTTON_NAMES: &[&str] = &[
    "forward",
    "back",
    "moveleft",
    "moveright",
    "moveup",
    "movedown",
    "speed",
    "sprint",
    "attack",
    "attack2",
    "zoom",
    "reload",
    "leanleft",
    "leanright",
    "prone",
    "activate",
    "salute",
    "strafe",
    "mlook",
    "left",
    "right",
    "lookup",
    "lookdown",
];

/// One `+action` button held by up to two keys (`kbutton_t` from `cl_input.c`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KButton {
    /// Keys holding the button; `Some("")` is a console-typed `+cmd` with no key argument.
    down: [Option<String>; 2],
    /// Whether the button is currently held.
    active: bool,
    /// Set on press and cleared after each usercmd so sub-frame taps are never lost.
    was_pressed: bool,
}

impl KButton {
    /// `IN_KeyDown`: `key` is `None` when typed manually at the console.
    pub fn key_down(&mut self, key: Option<&str>) {
        let k = key.unwrap_or("");
        if self.down.iter().any(|d| d.as_deref() == Some(k)) {
            return; // repeating key
        }
        if self.down[0].is_none() {
            self.down[0] = Some(k.to_owned());
        } else if self.down[1].is_none() {
            self.down[1] = Some(k.to_owned());
        } else {
            tracing::debug!("Three keys down for a button!");
            return;
        }
        self.active = true;
        self.was_pressed = true;
    }

    /// `IN_KeyUp`: a release without a key (console-typed) clears the button entirely.
    pub fn key_up(&mut self, key: Option<&str>) {
        let Some(k) = key else {
            self.down = [None, None];
            self.active = false;
            return;
        };
        if self.down[0].as_deref() == Some(k) {
            self.down[0] = None;
        } else if self.down[1].as_deref() == Some(k) {
            self.down[1] = None;
        } else {
            return; // key up without corresponding down (menu pass-through)
        }
        if self.down.iter().all(Option::is_none) {
            self.active = false;
        }
    }

    /// Whether the button is currently held.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Fixed index into [`KButtons`] corresponding to [`KBUTTON_NAMES`].
#[repr(usize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KButtonId {
    Forward = 0,
    Back = 1,
    MoveLeft = 2,
    MoveRight = 3,
    MoveUp = 4,
    MoveDown = 5,
    Speed = 6,
    Sprint = 7,
    Attack = 8,
    Attack2 = 9,
    Zoom = 10,
    Reload = 11,
    LeanLeft = 12,
    LeanRight = 13,
    Prone = 14,
    Activate = 15,
    Salute = 16,
    Strafe = 17,
    Mlook = 18,
    Left = 19,
    Right = 20,
    Lookup = 21,
    Lookdown = 22,
}

impl KButtonId {
    const COUNT: usize = 23;

    /// Zero-allocation lookup of a `+action` / `-action` / `action` name.
    #[must_use]
    pub fn from_action(action: &str) -> Option<Self> {
        let name = action.trim_start_matches(['+', '-']);
        if name.eq_ignore_ascii_case("forward") {
            Some(Self::Forward)
        } else if name.eq_ignore_ascii_case("back") {
            Some(Self::Back)
        } else if name.eq_ignore_ascii_case("moveleft") {
            Some(Self::MoveLeft)
        } else if name.eq_ignore_ascii_case("moveright") {
            Some(Self::MoveRight)
        } else if name.eq_ignore_ascii_case("moveup") {
            Some(Self::MoveUp)
        } else if name.eq_ignore_ascii_case("movedown") {
            Some(Self::MoveDown)
        } else if name.eq_ignore_ascii_case("speed") {
            Some(Self::Speed)
        } else if name.eq_ignore_ascii_case("sprint") {
            Some(Self::Sprint)
        } else if name.eq_ignore_ascii_case("attack") {
            Some(Self::Attack)
        } else if name.eq_ignore_ascii_case("attack2") {
            Some(Self::Attack2)
        } else if name.eq_ignore_ascii_case("zoom") {
            Some(Self::Zoom)
        } else if name.eq_ignore_ascii_case("reload") {
            Some(Self::Reload)
        } else if name.eq_ignore_ascii_case("leanleft") {
            Some(Self::LeanLeft)
        } else if name.eq_ignore_ascii_case("leanright") {
            Some(Self::LeanRight)
        } else if name.eq_ignore_ascii_case("prone") {
            Some(Self::Prone)
        } else if name.eq_ignore_ascii_case("activate") {
            Some(Self::Activate)
        } else if name.eq_ignore_ascii_case("salute") {
            Some(Self::Salute)
        } else if name.eq_ignore_ascii_case("strafe") {
            Some(Self::Strafe)
        } else if name.eq_ignore_ascii_case("mlook") {
            Some(Self::Mlook)
        } else if name.eq_ignore_ascii_case("left") {
            Some(Self::Left)
        } else if name.eq_ignore_ascii_case("right") {
            Some(Self::Right)
        } else if name.eq_ignore_ascii_case("lookup") {
            Some(Self::Lookup)
        } else if name.eq_ignore_ascii_case("lookdown") {
            Some(Self::Lookdown)
        } else {
            None
        }
    }
}

/// Per-action [`KButton`] table stored in a fixed-size array indexed by [`KButtonId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KButtons {
    buttons: [KButton; KButtonId::COUNT],
}

impl Default for KButtons {
    fn default() -> Self {
        Self {
            buttons: std::array::from_fn(|_| KButton::default()),
        }
    }
}

impl KButtons {
    /// Handles `+action [key]`.
    pub fn key_down(&mut self, action: &str, key: Option<&str>) {
        if let Some(id) = KButtonId::from_action(action) {
            self.buttons[id as usize].key_down(key);
        }
    }

    /// Handles `-action [key]`.
    pub fn key_up(&mut self, action: &str, key: Option<&str>) {
        if let Some(id) = KButtonId::from_action(action) {
            self.buttons[id as usize].key_up(key);
        }
    }

    /// Direct array lookup: whether `id` is currently held.
    #[inline]
    #[must_use]
    pub fn is_active_id(&self, id: KButtonId) -> bool {
        self.buttons[id as usize].is_active()
    }

    /// Direct array lookup: whether `id` is held or was pressed since the last usercmd.
    #[inline]
    #[must_use]
    pub fn is_down_this_frame_id(&self, id: KButtonId) -> bool {
        let b = &self.buttons[id as usize];
        b.active || b.was_pressed
    }

    /// Direct array lookup for `CL_KeyState`: `1.0` while held, `0.5` for a tap, else `0.0`.
    #[inline]
    #[must_use]
    pub fn key_state_id(&self, id: KButtonId) -> f32 {
        let b = &self.buttons[id as usize];
        if b.active {
            1.0
        } else if b.was_pressed {
            0.5
        } else {
            0.0
        }
    }

    /// Whether `action` (`"+forward"` or `"forward"`) is currently held.
    #[must_use]
    pub fn is_active(&self, action: &str) -> bool {
        KButtonId::from_action(action).is_some_and(|id| self.is_active_id(id))
    }

    /// Whether `action` is held or was pressed since the last usercmd.
    #[must_use]
    pub fn is_down_this_frame(&self, action: &str) -> bool {
        KButtonId::from_action(action).is_some_and(|id| self.is_down_this_frame_id(id))
    }

    /// `CL_KeyState` without timestamps: `1.0` while held, `0.5` for a tap that was
    /// pressed and released since the last usercmd, else `0.0`.
    #[must_use]
    pub fn key_state(&self, action: &str) -> f32 {
        KButtonId::from_action(action).map_or(0.0, |id| self.key_state_id(id))
    }

    /// Whether any button is held or was tapped since the last usercmd.
    #[must_use]
    pub fn any_down_this_frame(&self) -> bool {
        self.buttons.iter().any(|b| b.active || b.was_pressed)
    }

    /// Releases every button (menus / console opened).
    pub fn clear(&mut self) {
        for b in &mut self.buttons {
            *b = KButton::default();
        }
    }

    /// Clears tap latches once a usercmd has sampled them.
    pub fn clear_was_pressed(&mut self) {
        for b in &mut self.buttons {
            b.was_pressed = false;
        }
    }
}

/// Commands queued when a key bound to `binding` is pressed (`CL_KeyEvent` / `CL_ParseBinding`).
///
/// Every `;`-separated `+cmd` gets the key name appended so its [`KButton`] can tell keys
/// apart; other commands are queued verbatim.
#[must_use]
pub fn bind_press_commands(binding: &str, key_name: &str) -> Vec<String> {
    split_command_text(binding)
        .into_iter()
        .map(|part| {
            let command = strip_trailing_comment(part);
            if command.starts_with('+') {
                format!("{command} \"{key_name}\"")
            } else {
                part.to_owned()
            }
        })
        .collect()
}

/// Commands queued when a key bound to `binding` is released: a `-cmd` for every `+cmd`
/// in the (possibly compound) binding.
#[must_use]
pub fn bind_release_commands(binding: &str, key_name: &str) -> Vec<String> {
    split_command_text(binding)
        .into_iter()
        .filter_map(|part| strip_trailing_comment(part).strip_prefix('+'))
        .map(|rest| format!("-{rest} \"{key_name}\""))
        .collect()
}

/// One command of a binding without a trailing `//` (or unterminated `/*`) comment, so the key
/// name appended to a `+cmd` never lands inside the comment (which `Cmd_TokenizeString` drops,
/// turning a keyed release into one that clears every key holding the button).
fn strip_trailing_comment(part: &str) -> &str {
    let b = part.as_bytes();
    let mut in_quotes = false;
    let mut i = 0;
    while i < b.len() {
        let slash_next = |c: u8| b[i] == b'/' && b.get(i + 1) == Some(&c);
        if b[i] == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && slash_next(b'/') && (i == 0 || b[i - 1] != b':') {
            return part[..i].trim_end();
        } else if !in_quotes && slash_next(b'*') {
            // A closed `/* */` is skipped by the tokenizer; an open one swallows the rest.
            let Some(end) = part[i + 2..].find("*/") else {
                return part[..i].trim_end();
            };
            i += end + 4;
            continue;
        }
        i += 1;
    }
    part
}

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
        if let Some(v) = finite("m_yaw") {
            self.m_yaw = v;
        }
        if let Some(v) = finite("cl_mouseAccel")
            && v >= 0.0
        {
            self.cl_mouse_accel = v.clamp(0.0, 20.0);
        }
        if let Some(v) = cvars.get_bool("in_raw") {
            self.raw_input = v;
        }
        if let Some(v) = cvars.get_bool("m_filter") {
            self.m_filter = v;
        }
        if let Some(v) = finite("m_side") {
            self.m_side = v;
        }
        if let Some(v) = finite("m_forward") {
            self.m_forward = v;
        }
        if let Some(v) = cvars.get_bool("cl_freelook") {
            self.cl_freelook = v;
        }
        if let Some(v) = finite("cl_yawspeed") {
            self.cl_yawspeed = v;
        }
        if let Some(v) = finite("cl_pitchspeed") {
            self.cl_pitchspeed = v;
        }
        if let Some(v) = finite("cl_anglespeedkey") {
            self.cl_anglespeedkey = v;
        }
        if let Some(v) = cvars.get_bool("cl_run") {
            self.cl_run = v;
        }
        if let Some(v) = cvars.get_i32("cl_doubletapdelay") {
            self.cl_doubletapdelay = v.max(0);
        }
        if let Some(v) = cvars.get_i32("in_mouse") {
            self.in_mouse = v;
        }
        if let Some(v) = cvars.get_bool("in_nograb") {
            self.in_nograb = v;
        }
        if let Some(v) = cvars.get_bool("in_physicalKeys") {
            self.physical_keys = v;
        }

        let joy = &mut self.joy;
        if let Some(v) = cvars.get_bool("in_joystick") {
            joy.enabled = v;
        }
        if let Some(v) = cvars.get_i32("in_joystickNo") {
            joy.device = usize::try_from(v).unwrap_or(0);
        }
        if let Some(v) = finite("in_joystickThreshold") {
            joy.threshold = v.clamp(0.0, 0.99);
        }
        if let Some(v) = finite("in_joyLeftDeadzone") {
            joy.left_deadzone = v.clamp(0.0, 0.60);
        }
        if let Some(v) = finite("in_joyRightDeadzone") {
            joy.right_deadzone = v.clamp(0.0, 0.60);
        }
        if let Some(v) = finite("in_joyTriggerThreshold") {
            joy.trigger_threshold = v.clamp(0.02, 0.95);
        }
        if let Some(v) = finite("in_joyResponseCurve") {
            joy.response_curve = v.clamp(1.0, 3.5);
        }
        if let Some(v) = finite("in_joyTurnAccel") {
            joy.turn_accel = v.clamp(1.0, 3.0);
        }
        if let Some(v) = finite("in_joyZoomScale") {
            joy.zoom_scale = v.clamp(0.1, 1.5);
        }
        if let Some(v) = cvars.get_bool("in_joyRumble") {
            joy.rumble = v;
        }
        if let Some(v) = finite("in_joyRumbleStrength") {
            joy.rumble_strength = v.clamp(0.0, 1.0);
        }
        if let Some(v) = cvars.get_i32("in_joyGlyphStyle") {
            joy.glyph_style = v.clamp(0, 3);
        }
        if let Some(v) = cvars.get_i32("in_joyPreset") {
            joy.preset = v.clamp(0, 4);
        }
        if let Some(v) = cvars.get_bool("in_joystickUseAnalog") {
            joy.use_analog = v;
        }
        for (name, slot) in [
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

/// Live client input state: view angles, held `+action` buttons, and the latest [`UserCmd`].
#[derive(Resource, Debug, Clone)]
pub struct InputState {
    /// View angles in degrees `[pitch, yaw, roll]` (`cl.viewangles`). Pitch is never clamped
    /// here: `PM_UpdateViewAngles` limits `cmd.angles + ps.delta_angles` by adjusting
    /// `delta_angles`, so recoil / prone / mounted offsets keep the full vertical range.
    pub view_angles_deg: [f32; 3],
    /// `kbutton_t`-style `+action` buttons, driven by `+name` / `-name` commands.
    pub buttons: KButtons,
    /// Currently requested weapon ID for `UserCmd::weapon`.
    pub selected_weapon: u8,
    /// Whether gameplay mouse-look and movement binds are active (disabled in menus/console).
    pub capture_gameplay_input: bool,
    /// Whether chat talk balloon flag (`BUTTON_TALK`) should be set on `UserCmd`.
    pub talking: bool,
    /// A key catcher (chat, console, Esc / Limbo menus, modal panels) owns input in game
    /// (`cls.keyCatchers != 0`), which also sets `BUTTON_TALK`. Kept by `build_usercmd_system`.
    pub key_catcher_active: bool,
    /// Monotonic client-side command timestamp in milliseconds (`com_frameTime`).
    pub server_time_ms: i32,
    /// Integer msec of the current frame (`com_frameTime - lastTime`).
    pub frame_msec: i32,
    /// Mouse counts accumulated since the last usercmd (`cl.mouseDx/Dy`).
    pub pending_mouse: Vec2,
    /// `m_filter` history.
    pub mouse_filter: MouseFilter,
    /// Double-tap detector (`cl.doubleTap`).
    pub double_tap: DoubleTapState,
    /// Analog joystick axes in SDL units / signs (`cl.joystickAxis`): LX, LY, RX, RY, LT, RT.
    pub joystick_axes: [f32; movement::JOY_AXES],
    /// Most recently assembled `usercmd_t` frame.
    pub last_user_cmd: UserCmd,
    /// `cl.cgameSensitivity` from `trap_SetUserCmdValue` (zoom sensitivity; `1.0` unzoomed).
    pub cgame_sensitivity: f32,
    /// Integer real-time msec at the previous frame, for [`Self::frame_msec`].
    last_frame_ms: Option<u64>,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            view_angles_deg: [0.0, 0.0, 0.0],
            buttons: KButtons::default(),
            selected_weapon: 0,
            capture_gameplay_input: false,
            talking: false,
            key_catcher_active: false,
            server_time_ms: 0,
            frame_msec: 0,
            pending_mouse: Vec2::ZERO,
            mouse_filter: MouseFilter::default(),
            double_tap: DoubleTapState::default(),
            joystick_axes: [0.0; movement::JOY_AXES],
            last_user_cmd: UserCmd::default(),
            cgame_sensitivity: 1.0,
            last_frame_ms: None,
        }
    }
}

impl InputState {
    /// Applies raw pointer motion deltas to [`Self::view_angles_deg`] immediately.
    ///
    /// - Horizontal right movement decreases Quake yaw (right-handed Z-up CCW).
    /// - Pitch is left unclamped, like `cl.viewangles` (pmove clamps the combined angle).
    /// - Optional `cl_mouse_accel` scales sensitivity proportionally to pointer speed (`px / ms`).
    pub fn apply_mouse_delta(&mut self, delta: Vec2, dt_secs: f32, settings: &InputSettings) {
        let frame_msec = (dt_secs * 1000.0).max(1.0) as i32;
        let mut scratch = UserCmd::default();
        movement::mouse_move(
            &mut self.view_angles_deg,
            &mut scratch,
            delta,
            frame_msec,
            &Self::mouse_params(settings, false, true),
        );
        self.wrap_yaw();
    }

    fn mouse_params(
        settings: &InputSettings,
        strafe: bool,
        mlook: bool,
    ) -> movement::MouseMoveParams {
        // `m_pitch`'s sign is the single source of truth for vertical inversion (`m_pitch < 0`
        // is already inverted, so never negate a negative `m_pitch` a second time). If a caller
        // sets `invert_y = true` on a positive `m_pitch` struct literal, honour that once.
        let m_pitch = if settings.m_pitch < 0.0 {
            settings.m_pitch
        } else if settings.invert_y {
            -settings.m_pitch
        } else {
            settings.m_pitch
        };
        movement::MouseMoveParams {
            sensitivity: settings.sensitivity,
            accel: settings.cl_mouse_accel,
            m_pitch,
            m_yaw: settings.m_yaw,
            m_side: settings.m_side,
            m_forward: settings.m_forward,
            mlook,
            strafe,
        }
    }

    /// `CL_MouseMove`: `mx *= cl.cgameSensitivity` after acceleration, i.e. both the base
    /// sensitivity and the acceleration term scale by the cgame zoom sensitivity.
    fn scale_mouse_params(
        mut params: movement::MouseMoveParams,
        cgame_sensitivity: f32,
    ) -> movement::MouseMoveParams {
        let scale = if cgame_sensitivity.is_finite() {
            cgame_sensitivity.max(0.0)
        } else {
            1.0
        };
        params.sensitivity *= scale;
        params.accel *= scale;
        params
    }

    /// Keeps yaw in `[-180, 180]`. Pitch is deliberately not clamped (`CL_CreateCmd` only
    /// limits the per-frame pitch change): `angle2short` wraps it and `PM_UpdateViewAngles`
    /// clamps `cmd.angles[PITCH] + ps.delta_angles[PITCH]` to `±16000` itself.
    fn wrap_yaw(&mut self) {
        self.view_angles_deg[1] = wrap_angle_deg(self.view_angles_deg[1]);
    }

    /// Advances [`Self::server_time_ms`] / [`Self::frame_msec`] from an integer msec clock
    /// (`com_frameTime`), so a `com_maxfps 125` frame is exactly 8 msec.
    pub fn advance_frame_time(&mut self, now_ms: u64) {
        let msec = self
            .last_frame_ms
            .map_or(0, |last| now_ms.saturating_sub(last));
        self.last_frame_ms = Some(now_ms);
        self.frame_msec = i32::try_from(msec).unwrap_or(i32::MAX);
        self.server_time_ms = self.server_time_ms.wrapping_add(self.frame_msec);
    }

    /// Returns `true` if the given `+action` (e.g. `"+forward"`) is currently held.
    #[must_use]
    pub fn is_action_active(&self, action: &str) -> bool {
        self.buttons.is_active(action)
    }

    /// Clears all held gameplay actions (e.g. when opening the console or limbo menu).
    pub fn clear_held_actions(&mut self) {
        self.buttons.clear();
    }

    /// `CL_CenterView_f`: levels the view, `cl.viewangles[PITCH] =
    /// -SHORT2ANGLE(cl.snap.ps.delta_angles[PITCH])`. `delta_pitch_deg` is the player state's
    /// `delta_angles[PITCH]` in degrees.
    pub fn center_view(&mut self, delta_pitch_deg: f32) {
        self.view_angles_deg[0] = -delta_pitch_deg;
    }

    /// `CL_CreateCmd`: keyboard turning, key moves, mouse, joystick and double tap, then
    /// the view angles. Consumes [`Self::pending_mouse`].
    pub fn create_cmd(&mut self, settings: &InputSettings, frame_msec: i32) -> UserCmd {
        // `CL_CreateNewCommands` caps the frame at 200 msec.
        let frame_msec = frame_msec.clamp(1, 200);
        let speed = self.buttons.is_active_id(KButtonId::Speed);
        let strafe = self.buttons.is_active_id(KButtonId::Strafe);
        let mlook = self.buttons.is_active_id(KButtonId::Mlook) || settings.cl_freelook;
        let old_pitch = self.view_angles_deg[0];

        movement::adjust_angles(
            &mut self.view_angles_deg,
            movement::TurnKeys {
                speed,
                strafe,
                left: self.buttons.key_state_id(KButtonId::Left),
                right: self.buttons.key_state_id(KButtonId::Right),
                lookup: self.buttons.key_state_id(KButtonId::Lookup),
                lookdown: self.buttons.key_state_id(KButtonId::Lookdown),
            },
            frame_msec,
            settings.cl_yawspeed,
            settings.cl_pitchspeed,
            settings.cl_anglespeedkey,
        );

        let mut cmd = self.build_user_cmd_with(self.server_time_ms, settings);

        let mut down = [false; movement::DT_NUM];
        for (slot, action) in down.iter_mut().zip(movement::DOUBLE_TAP_ACTIONS).skip(1) {
            *slot = self.buttons.is_down_this_frame(action);
        }
        cmd.double_tap = self.double_tap.update(
            self.server_time_ms,
            frame_msec,
            settings.cl_doubletapdelay,
            down,
        );

        let mouse = self
            .mouse_filter
            .filter(std::mem::take(&mut self.pending_mouse), settings.m_filter);
        movement::mouse_move(
            &mut self.view_angles_deg,
            &mut cmd,
            mouse,
            frame_msec,
            &Self::scale_mouse_params(
                Self::mouse_params(settings, strafe, mlook),
                self.cgame_sensitivity,
            ),
        );

        if settings.joy.enabled && settings.joy.use_analog {
            let axes = self.joystick_axes;
            movement::joystick_move_scaled(
                &mut self.view_angles_deg,
                &mut cmd,
                &axes,
                frame_msec,
                speed,
                strafe,
                self.buttons.is_active_id(KButtonId::Mlook),
                settings.cl_anglespeedkey,
                self.cgame_sensitivity,
                &settings.joy,
            );
        }

        // Never turn more than 90 degrees of pitch in one frame.
        self.view_angles_deg[0] = self.view_angles_deg[0].clamp(old_pitch - 90.0, old_pitch + 90.0);
        self.wrap_yaw();
        cmd.set_view_angles(
            self.view_angles_deg[0],
            self.view_angles_deg[1],
            self.view_angles_deg[2],
        );
        cmd
    }

    /// Builds a wire-ready [`etgold_net::UserCmd`] from the current held actions and view
    /// angles with default cvars (`cl_run 1`).
    #[must_use]
    pub fn build_user_cmd(&self, server_time_ms: i32) -> UserCmd {
        self.build_user_cmd_with(server_time_ms, &InputSettings::default())
    }

    /// `CL_CmdButtons` + `CL_KeyMove` + `CL_FinishMove` (without mouse / joystick).
    #[must_use]
    pub fn build_user_cmd_with(&self, server_time_ms: i32, settings: &InputSettings) -> UserCmd {
        let mut cmd = UserCmd {
            server_time: server_time_ms,
            weapon: self.selected_weapon,
            ..UserCmd::default()
        };

        // Quantize [pitch, yaw, roll] via canonical id Tech 3 `angle2short`.
        cmd.set_view_angles(
            self.view_angles_deg[0],
            self.view_angles_deg[1],
            self.view_angles_deg[2],
        );

        let held = |id: KButtonId| self.buttons.is_down_this_frame_id(id);

        // CL_CmdButtons.
        if held(KButtonId::Attack) {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        // `CL_CmdButtons`: other players see the talk / menu icon and pmove blocks firing.
        if self.talking || self.key_catcher_active {
            cmd.buttons |= buttons::BUTTON_TALK;
        }
        if held(KButtonId::Salute) {
            cmd.buttons |= buttons::BUTTON_GESTURE;
        }
        if held(KButtonId::Sprint) {
            cmd.buttons |= buttons::BUTTON_SPRINT;
        }
        if held(KButtonId::Activate) {
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if self.buttons.any_down_this_frame() {
            cmd.buttons |= buttons::BUTTON_ANY;
        }
        if held(KButtonId::Attack2) {
            cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
        }
        if held(KButtonId::Zoom) {
            cmd.wbuttons |= buttons::WBUTTON_ZOOM;
        }
        if held(KButtonId::Reload) {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }
        if held(KButtonId::LeanLeft) {
            cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
        }
        if held(KButtonId::LeanRight) {
            cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
        }
        if held(KButtonId::Prone) {
            cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }

        // CL_KeyMove: `+speed` toggles between running and walking relative to `cl_run`.
        let running = self.buttons.is_active_id(KButtonId::Speed) ^ settings.cl_run;
        let movespeed = if running { 127.0 } else { 64.0 };
        if !running {
            cmd.buttons |= buttons::BUTTON_WALKING;
        }
        let ks = |id: KButtonId| self.buttons.key_state_id(id);
        // C accumulates into an `int`, truncating after each term.
        let step =
            |acc: i32, sign: f32, id: KButtonId| (acc as f32 + sign * movespeed * ks(id)) as i32;

        let mut side = 0;
        if self.buttons.is_active_id(KButtonId::Strafe) {
            side = step(side, 1.0, KButtonId::Right);
            side = step(side, -1.0, KButtonId::Left);
        }
        side = step(side, 1.0, KButtonId::MoveRight);
        side = step(side, -1.0, KButtonId::MoveLeft);
        // `+activate` turns strafing into leaning.
        if cmd.buttons & buttons::BUTTON_ACTIVATE != 0 {
            if side > 0 {
                cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
            } else if side < 0 {
                cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
            }
            side = 0;
        }

        let mut up = step(0, 1.0, KButtonId::MoveUp);
        up = step(up, -1.0, KButtonId::MoveDown);
        let mut forward = step(0, 1.0, KButtonId::Forward);
        forward = step(forward, -1.0, KButtonId::Back);

        cmd.forward_move = movement::clamp_char(forward);
        cmd.right_move = movement::clamp_char(side);
        cmd.up_move = movement::clamp_char(up);
        cmd
    }
}

fn wrap_angle_deg(angle: f32) -> f32 {
    let mut wrapped = angle % 360.0;
    if wrapped > 180.0 {
        wrapped -= 360.0;
    } else if wrapped < -180.0 {
        wrapped += 360.0;
    }
    wrapped
}

/// System sets for input ordering.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum InputSets {
    /// `PreUpdate`: translate raw keyboard / gamepad state into bindable keys.
    Translate,
    /// `Update`: systems claiming gameplay keys outside the bind table (shoutcaster F1-F12,
    /// demo keys). Runs once [`InputState::capture_gameplay_input`] is final for the frame:
    /// after the UI capture sync and every menu / panel override, so nothing reads a value
    /// from before an overlay opened or closed.
    Gate,
    /// `Update`: `poll_input_system` firing binds, after [`Self::Gate`] and before
    /// [`CmdSystems::Execute`].
    Poll,
}

/// Pixels of pixel-unit scrolling per `MWHEELUP` / `MWHEELDOWN` notch.
///
/// Wayland/libinput and macOS report discrete physical mouse-wheel detents as `15` px pixel
/// scrolls, so `15.0` fires a single scroll-wheel `+moveup` jump immediately on the first click
/// while still accumulating fine touchpad motion cleanly.
pub const PIXELS_PER_WHEEL_NOTCH: f32 = 15.0;
/// Most wheel notches fired in one frame.
const MAX_WHEEL_NOTCHES: i32 = 4;

/// Turns [`AccumulatedMouseScroll`] into discrete wheel notches: one per line, or one per
/// [`PIXELS_PER_WHEEL_NOTCH`] pixels, carrying sub-notch remainders over (and dropping them when
/// the direction flips) so smooth touchpad or high-resolution scrolling does not fire a wheel
/// bind every frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WheelNotches {
    remainder: f32,
}

impl WheelNotches {
    /// Feeds one frame of vertical scroll; returns signed notches (`> 0` up, `< 0` down).
    pub fn feed(&mut self, unit: MouseScrollUnit, delta_y: f32) -> i32 {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return 0;
        }
        let notches = match unit {
            MouseScrollUnit::Line => delta_y,
            MouseScrollUnit::Pixel => delta_y / PIXELS_PER_WHEEL_NOTCH,
        };
        if self.remainder != 0.0 && self.remainder.signum() != notches.signum() {
            self.remainder = 0.0;
        }
        self.remainder += notches;
        let whole = self.remainder.trunc();
        self.remainder -= whole;
        (whole as i32).clamp(-MAX_WHEEL_NOTCHES, MAX_WHEEL_NOTCHES)
    }

    /// Drops any partial notch (menus took the wheel).
    pub fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

/// The gameplay keyboard gate shared by every system turning keys into gameplay actions outside
/// the bind table (shoutcaster F1-F12, demo playback keys), so they honour the same modal state
/// as the binds: the finalized [`InputState::capture_gameplay_input`] (in game with no console,
/// chat, Esc / Limbo menu, modal or panel open) and no quick-message menu reading hotkeys.
#[derive(SystemParam)]
pub struct GameplayKeyGate<'w> {
    state: Res<'w, InputState>,
    quick_message: Option<Res<'w, crate::ui::quickmessage::QuickMessageMenu>>,
}

impl GameplayKeyGate<'_> {
    /// Whether gameplay owns the keyboard this frame.
    #[must_use]
    pub fn keys_free(&self) -> bool {
        self.state.capture_gameplay_input
            && self
                .quick_message
                .as_deref()
                .is_none_or(|qm| qm.open.is_none())
    }
}

/// Orders the `Update` input sets: [`InputSets::Gate`] after every system that finalizes
/// [`InputState::capture_gameplay_input`] (the UI capture sync runs before each of them), then
/// [`InputSets::Poll`], then the command buffer.
fn configure_input_sets(app: &mut App) {
    app.configure_sets(
        Update,
        (
            InputSets::Gate
                .after(crate::ui::ingame_menu::release_gameplay_input_system)
                .after(crate::ui::debriefing::release_cursor_for_panels_system)
                .after(crate::ui::hud_editor::release_cursor_while_editing_system)
                .before(crate::demo_play::ui::demo_keys_system),
            InputSets::Poll
                .after(InputSets::Gate)
                .before(CmdSystems::Execute),
        ),
    );
}

/// Bevy plugin providing Quake keybinds, mouse-look, gamepads, cursor capture, frame pacing
/// and `UserCmd` assembly.
pub struct EtInputPlugin;

impl Plugin for EtInputPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<KeyBindTable>()
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<ControllerRumbleQueue>()
            .add_message::<ConsoleCommandEvent>()
            .configure_sets(PreUpdate, InputSets::Translate.after(InputSystems))
            .add_systems(Startup, cvars::register_input_cvars_system)
            .add_systems(
                PreUpdate,
                (
                    sync_input_settings_system,
                    keyboard::translate_keyboard_system,
                    gamepad::poll_gamepads_system,
                )
                    .chain()
                    .in_set(InputSets::Translate),
            )
            .add_systems(
                Update,
                (
                    poll_input_system.in_set(InputSets::Poll),
                    // The offline free-cam flies with this frame's usercmd and view angles.
                    build_usercmd_system
                        .after(CmdSystems::Execute)
                        .before(crate::render::freecam_movement_system),
                    cursor::input_local_commands_system.after(CmdSystems::Execute),
                    controller::gamepad_rumble_system.after(build_usercmd_system),
                ),
            )
            .add_plugins((cursor::CursorGrabPlugin, pacing::FramePacingPlugin));
        configure_input_sets(app);
    }
}

/// Mirrors input cvars into [`InputSettings`] whenever the cvar store changes.
fn sync_input_settings_system(cvars: Option<Res<CvarStore>>, mut settings: ResMut<InputSettings>) {
    if let Some(cvars) = cvars
        && cvars.is_changed()
    {
        let mut next = *settings;
        next.sync_from_cvars(&cvars.0);
        if next != *settings {
            *settings = next;
        }
    }
}

/// UI state consulted by the console keys in [`poll_input_system`].
#[derive(SystemParam)]
struct ConsoleKeyContext<'w, 's> {
    /// `cl_consoleKeys`.
    cvars: Option<Res<'w, CvarStore>>,
    /// Console keys never toggle while the keybind remapper is listening.
    settings_draft: Option<Res<'w, crate::ui::settings::SettingsDraft>>,
    /// `cl_consoleKeys` parsed once per cvar generation.
    keys_cache: Local<'s, ConsoleKeysCache>,
}

impl ConsoleKeyContext<'_, '_> {
    /// Extra keys from `cl_consoleKeys` (Backquote is always a console key).
    fn console_keys(&mut self) -> &[KeyCode] {
        self.keys_cache.get(self.cvars.as_deref().map(|c| &c.0))
    }

    fn remapping(&self) -> bool {
        self.settings_draft
            .as_deref()
            .is_some_and(crate::ui::settings::SettingsDraft::is_listening_for_remap)
    }
}

/// Mouse-capture bookkeeping kept by [`poll_input_system`] between frames.
#[derive(Debug, Default)]
struct MouseCaptureTracker {
    /// Whether the mouse drove the view on the previous frame.
    active: bool,
    /// `in_raw 0`: the cursor has been warped to the centre since capture began.
    warped: bool,
    /// Whether gameplay owned the keyboard on the previous frame.
    captured: bool,
    /// Sub-notch scroll carried between frames.
    wheel: WheelNotches,
}

/// `CL_KeyDownEvent` console keys: the hardcoded console key (Backquote), the `cl_consoleKeys`
/// extras and Shift+Esc toggle the console and are removed from `pressed`, so they never also
/// fire their binds (`bind F12 toggleconsole` cannot double-toggle). Returns whether to toggle.
fn take_console_toggle(
    pressed: &mut Vec<InputKey>,
    console_keys: &[KeyCode],
    shift: bool,
    remapping: bool,
) -> bool {
    let is_console_key = |key: &InputKey| match *key {
        InputKey::Key(code) => {
            code == KeyCode::Backquote
                || console_keys.contains(&code)
                || (shift && code == KeyCode::Escape)
        }
        _ => false,
    };
    let before = pressed.len();
    pressed.retain(|key| !is_console_key(key));
    // The keybind remapper owns every key while listening.
    pressed.len() != before && !remapping
}

/// Samples keys, mouse and gamepads, queueing bound commands into the command buffer.
#[allow(clippy::too_many_arguments)]
fn poll_input_system(
    real_time: Res<Time<Real>>,
    bind_keys: Res<BindKeyInput>,
    pad_keys: Res<PadKeyInput>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mouse_motion: Res<AccumulatedMouseMotion>,
    mouse_scroll: Res<AccumulatedMouseScroll>,
    binds: Res<KeyBindTable>,
    settings: Res<InputSettings>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut tracker: Local<MouseCaptureTracker>,
    mut state: ResMut<InputState>,
    mut telemetry: ResMut<GamepadTelemetry>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    shoutcaster: Option<Res<crate::ui::shoutcaster::ShoutcasterState>>,
    mut console_ctx: ConsoleKeyContext<'_, '_>,
) {
    state.advance_frame_time(real_time.elapsed().as_millis() as u64);

    if bind_keys.keys.get_just_pressed().next().is_some()
        || mouse_buttons.get_just_pressed().next().is_some()
        || mouse_motion.delta.length_squared() > 4.0
    {
        telemetry.last_input_was_gamepad = false;
    }

    // An unfocused window never drives gameplay (`IN_DeactivateMouse` on focus loss): raw
    // device deltas and gamepads may still arrive on some platforms.
    let focused = windows.iter().next().is_none_or(|w| w.focused);
    let capture = state.capture_gameplay_input && focused;
    let mouse_active = capture && settings.mouse_enabled();
    if mouse_active != tracker.active {
        // Capture / focus transition: drop stale motion and `m_filter` history so nothing
        // from before a menu or Alt-Tab leaks into the view, and re-centre afresh.
        tracker.active = mouse_active;
        tracker.warped = false;
        state.mouse_filter.reset();
        state.pending_mouse = Vec2::ZERO;
    }
    if mouse_active {
        let delta = if cursor::uses_cursor_warp(&settings, cursor::cursor_warp_supported()) {
            // `in_raw 0`: OS-accelerated cursor motion, re-centred every frame.
            windows.single_mut().map_or(Vec2::ZERO, |mut window| {
                cursor::recenter_cursor(&mut window, &mut tracker.warped)
            })
        } else {
            tracker.warped = false;
            if cursor::should_recenter_raw_cursor(&settings, cursor::is_x11_session())
                && let Ok(mut window) = windows.single_mut()
            {
                cursor::recenter_cursor_only(&mut window);
            }
            mouse_motion.delta
        };
        state.pending_mouse += delta;
    }
    // Like `CL_KeyEvent`, presses only fire bindings in gameplay, while `+cmd` releases are
    // always sent so nothing sticks.
    let mut pressed: Vec<InputKey> = Vec::new();
    let mut released: Vec<InputKey> = Vec::new();
    if tracker.captured && !capture {
        // `Key_ClearStates` once when a menu / console / focus loss takes the keyboard, so a
        // `+forward` typed at the open console is not wiped on the next frame. Every held key
        // gets its key-up event, so UI holds (`+scores`, `+mapexpand`, `+stats`, `+topshots`,
        // `+objectives`) close like the movement buttons instead of sticking open.
        state.clear_held_actions();
        // Only keys whose press already ran its binding (held from earlier frames).
        released.extend(held_keys_to_release(
            bind_keys
                .keys
                .get_pressed()
                .filter(|&&c| !bind_keys.keys.just_pressed(c))
                .map(|&c| InputKey::Key(c)),
            mouse_buttons
                .get_pressed()
                .filter(|&&b| !mouse_buttons.just_pressed(b))
                .map(|&b| InputKey::Mouse(b).canonical()),
            pad_keys
                .0
                .get_pressed()
                .filter(|&&p| !pad_keys.0.just_pressed(p))
                .map(|&p| InputKey::Pad(p)),
        ));
    }
    tracker.captured = capture;

    pressed.extend(bind_keys.keys.get_just_pressed().map(|&c| InputKey::Key(c)));
    released.extend(
        bind_keys
            .keys
            .get_just_released()
            .map(|&c| InputKey::Key(c)),
    );
    pressed.extend(
        mouse_buttons
            .get_just_pressed()
            .map(|&b| InputKey::Mouse(b).canonical()),
    );
    released.extend(
        mouse_buttons
            .get_just_released()
            .map(|&b| InputKey::Mouse(b).canonical()),
    );
    // The wheel has no hold: each notch presses and releases in the same frame.
    let notches = if capture {
        tracker.wheel.feed(mouse_scroll.unit, mouse_scroll.delta.y)
    } else {
        tracker.wheel.reset();
        0
    };
    let wheel = if notches > 0 {
        InputKey::WheelUp
    } else {
        InputKey::WheelDown
    };
    for _ in 0..notches.unsigned_abs() {
        pressed.push(wheel);
        released.push(wheel);
    }
    pressed.extend(pad_keys.0.get_just_pressed().map(|&p| InputKey::Pad(p)));
    released.extend(pad_keys.0.get_just_released().map(|&p| InputKey::Pad(p)));

    // Console keys work regardless of UI focus and never early-return, so same-frame releases
    // and mouse motion above are still processed.
    if !pressed.is_empty() {
        let shift = bind_keys
            .keys
            .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
        let remapping = console_ctx.remapping();
        let console_keys = console_ctx.console_keys();
        if take_console_toggle(&mut pressed, console_keys, shift, remapping) {
            cmd_writer.write(ConsoleCommandEvent("toggleconsole".to_owned()));
        }
    }

    let suppressed = |key: InputKey, command: &str| matches!(key, InputKey::Pad(pad) if gamepad::is_analog_translated(pad, command, &settings.joy));
    // A shoutcaster's F1-F12 follow players instead of firing their binds
    // (`CGAME_EVENT_SHOUTCAST`).
    if shoutcaster.is_some_and(|sc| sc.follow_keys_active) {
        pressed.retain(|key| !is_function_key(*key));
    }
    if capture {
        for key in pressed {
            if let Some(command) = binds.get(key)
                && !suppressed(key, command)
            {
                for line in bind_press_commands(command, key.to_quake_name()) {
                    cmd_writer.write(ConsoleCommandEvent(line));
                }
            }
        }
    }
    for key in released {
        if let Some(command) = binds.get(key)
            && !suppressed(key, command)
        {
            for line in bind_release_commands(command, key.to_quake_name()) {
                cmd_writer.write(ConsoleCommandEvent(line));
            }
        }
    }
}

/// Keys still held when the keyboard leaves gameplay (`Key_ClearStates`): each is released so
/// its `+cmd` bindings get their `-cmd`.
fn held_keys_to_release(
    keys: impl Iterator<Item = InputKey>,
    mouse: impl Iterator<Item = InputKey>,
    pads: impl Iterator<Item = InputKey>,
) -> Vec<InputKey> {
    let mut held: Vec<InputKey> = Vec::new();
    for key in keys.chain(mouse).chain(pads) {
        if !held.contains(&key) {
            held.push(key);
        }
    }
    held
}

/// `F1`-`F12`, which shoutcasters use to follow listed players.
fn is_function_key(key: InputKey) -> bool {
    matches!(
        key,
        InputKey::Key(
            KeyCode::F1
                | KeyCode::F2
                | KeyCode::F3
                | KeyCode::F4
                | KeyCode::F5
                | KeyCode::F6
                | KeyCode::F7
                | KeyCode::F8
                | KeyCode::F9
                | KeyCode::F10
                | KeyCode::F11
                | KeyCode::F12
        )
    )
}

/// Assembles the frame's [`UserCmd`] after the command buffer has updated the buttons.
fn build_usercmd_system(
    mut state: ResMut<InputState>,
    settings: Res<InputSettings>,
    screen: Option<Res<State<crate::ui::state::UiScreen>>>,
) {
    let in_game = screen.is_none_or(|s| *s.get() == crate::ui::state::UiScreen::InGame);
    state.key_catcher_active = in_game && !state.capture_gameplay_input;
    let frame_msec = state.frame_msec;
    state.last_user_cmd = state.create_cmd(&settings, frame_msec);
    state.buttons.clear_was_pressed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::angle2short;

    #[test]
    fn mouse_delta_updates_angles_without_clamping_pitch() {
        let mut state = InputState::default();
        let settings = InputSettings {
            sensitivity: 2.0,
            m_pitch: 0.022,
            m_yaw: 0.022,
            cl_mouse_accel: 0.0,
            raw_input: true,
            invert_y: false,
            ..InputSettings::default()
        };

        state.apply_mouse_delta(Vec2::new(100.0, 50.0), 0.016, &settings);
        let expected_pitch = 50.0 * 0.022 * 2.0;
        let expected_yaw = -100.0 * 0.022 * 2.0;
        assert!((state.view_angles_deg[0] - expected_pitch).abs() < 1e-4);
        assert!((state.view_angles_deg[1] - expected_yaw).abs() < 1e-4);

        // `cl.viewangles[PITCH]` is never clamped by client input; pmove owns the limit.
        let before = state.view_angles_deg[0];
        state.apply_mouse_delta(Vec2::new(0.0, 2_500.0), 0.016, &settings);
        assert!((state.view_angles_deg[0] - (before + 2_500.0 * 0.022 * 2.0)).abs() < 1e-3);
        assert!(state.view_angles_deg[0] > 89.0);
    }

    /// `PM_UpdateViewAngles` pitch clamp (`bg_pmove.c`), reproduced to check the client keeps
    /// the full `±16000` range reachable whatever `ps.delta_angles[PITCH]` holds.
    fn pmove_pitch(cmd_pitch: i32, delta: &mut i32) -> f32 {
        let mut temp = (cmd_pitch + *delta) as i16;
        if temp > 16000 {
            *delta = 16000 - cmd_pitch;
            temp = 16000;
        } else if temp < -16000 {
            *delta = -16000 - cmd_pitch;
            temp = -16000;
        }
        etgold_net::short2angle(temp)
    }

    #[test]
    fn usercmd_pitch_reaches_full_range_after_negative_delta_angles() {
        let settings = InputSettings {
            sensitivity: 1.0,
            ..InputSettings::default()
        };
        // Went prone looking straight down: pmove left `delta_angles[PITCH]` near -49 degrees.
        let mut delta = i32::from(angle2short(-49.0));
        let mut state = InputState {
            view_angles_deg: [87.0, 0.0, 0.0],
            ..InputState::default()
        };
        // Look further down for a while (stood back up): each frame adds 8.8 degrees of pitch.
        let mut view_pitch = 0.0;
        for _ in 0..30 {
            state.pending_mouse = Vec2::new(0.0, 400.0);
            let cmd = state.create_cmd(&settings, 8);
            view_pitch = pmove_pitch(cmd.angles[0], &mut delta);
        }
        assert!(
            (view_pitch - etgold_net::short2angle(16000)).abs() < 0.01,
            "downward look must reach +87.89 degrees, got {view_pitch}"
        );
        // And straight back up to the top limit.
        for _ in 0..60 {
            state.pending_mouse = Vec2::new(0.0, -400.0);
            let cmd = state.create_cmd(&settings, 8);
            view_pitch = pmove_pitch(cmd.angles[0], &mut delta);
        }
        assert!(
            (view_pitch - etgold_net::short2angle(-16000)).abs() < 0.01,
            "upward look must reach -87.89 degrees, got {view_pitch}"
        );
    }

    #[test]
    fn cgame_zoom_sensitivity_scales_mouse_turning() {
        let settings = InputSettings {
            sensitivity: 2.0,
            cl_mouse_accel: 0.5,
            ..InputSettings::default()
        };
        let turn = |scale: f32| {
            let mut state = InputState {
                cgame_sensitivity: scale,
                ..InputState::default()
            };
            state.pending_mouse = Vec2::new(-100.0, 0.0);
            let _ = state.create_cmd(&settings, 8);
            state.view_angles_deg[1]
        };
        let full = turn(1.0);
        assert!(full > 0.0);
        assert!((turn(0.25) - full * 0.25).abs() < 1e-3);
        assert_eq!(turn(0.0), 0.0);
        assert!((turn(f32::NAN) - full).abs() < 1e-4);

        let p =
            InputState::scale_mouse_params(InputState::mouse_params(&settings, false, true), 0.5);
        assert!((p.sensitivity - 1.0).abs() < 1e-6);
        assert!((p.accel - 0.25).abs() < 1e-6);
    }

    #[test]
    fn build_user_cmd_maps_actions_axes_and_angles() {
        let mut state = InputState {
            view_angles_deg: [15.0, 90.0, 0.0],
            selected_weapon: 3,
            ..InputState::default()
        };
        for action in [
            "+forward",
            "+moveleft",
            "+moveup",
            "+attack",
            "+sprint",
            "+leanleft",
            "+reload",
        ] {
            state.buttons.key_down(action, Some("K"));
        }

        let cmd = state.build_user_cmd(12_345);
        assert_eq!(cmd.server_time, 12_345);
        assert_eq!(cmd.forward_move, 127);
        assert_eq!(cmd.right_move, -127);
        assert_eq!(cmd.up_move, 127);
        assert_eq!(cmd.weapon, 3);
        assert_ne!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
        assert_ne!(cmd.buttons & buttons::BUTTON_SPRINT, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_LEANLEFT, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_RELOAD, 0);
        assert_eq!(cmd.angles[0], i32::from(angle2short(15.0) as u16));
        assert_eq!(cmd.angles[1], i32::from(angle2short(90.0) as u16));
        assert_eq!(cmd.angles[2], 0);
    }

    #[test]
    fn kbutton_two_keys_hold_one_button() {
        // C and CTRL are both bound to `+movedown` by default.
        let mut buttons = KButtons::default();
        buttons.key_down("+movedown", Some("C"));
        buttons.key_down("+movedown", Some("CTRL"));
        buttons.key_up("-movedown", Some("C"));
        assert!(buttons.is_active("+movedown"), "CTRL still holds crouch");
        // Repeats and stray releases do not disturb the held state.
        buttons.key_down("+movedown", Some("CTRL"));
        buttons.key_up("-movedown", Some("X"));
        assert!(buttons.is_active("movedown"));
        buttons.key_up("-movedown", Some("CTRL"));
        assert!(!buttons.is_active("+movedown"));

        // A third key is ignored; a console-typed release clears everything.
        buttons.key_down("+attack", Some("A"));
        buttons.key_down("+attack", Some("B"));
        buttons.key_down("+attack", Some("C"));
        buttons.key_up("-attack", Some("A"));
        buttons.key_up("-attack", Some("B"));
        assert!(!buttons.is_active("+attack"));
        buttons.key_down("+attack", None);
        buttons.key_down("+attack", Some("MOUSE1"));
        buttons.key_up("-attack", None);
        assert!(!buttons.is_active("+attack"));
    }

    #[test]
    fn tapped_button_reaches_one_usercmd() {
        let mut state = InputState::default();
        state.buttons.key_down("+attack", Some("MOUSE1"));
        state.buttons.key_up("-attack", Some("MOUSE1"));
        assert!(!state.is_action_active("+attack"));
        assert_ne!(state.build_user_cmd(1).buttons & buttons::BUTTON_ATTACK, 0);
        state.buttons.clear_was_pressed();
        assert_eq!(state.build_user_cmd(2).buttons & buttons::BUTTON_ATTACK, 0);
    }

    #[test]
    fn compound_binds_send_minus_commands_on_release() {
        assert_eq!(
            bind_press_commands("+forward; +sprint; echo go", "W"),
            vec!["+forward \"W\"", "+sprint \"W\"", "echo go"]
        );
        assert_eq!(
            bind_release_commands("+forward; +sprint; echo go", "W"),
            vec!["-forward \"W\"", "-sprint \"W\""]
        );
        // Quoted `;` stays inside its command; down-only binds send nothing on release.
        assert_eq!(
            bind_press_commands("say \"a;b\"", "KP_ENTER"),
            vec!["say \"a;b\""]
        );
        assert!(bind_release_commands("cg_fov 90; echo hi", "X").is_empty());
    }
    #[test]
    fn create_cmd_m_filter_halves_mouse_spike() {
        let settings = InputSettings {
            sensitivity: 1.0,
            m_filter: true,
            ..InputSettings::default()
        };
        let mut state = InputState {
            pending_mouse: Vec2::new(-100.0, 0.0),
            ..InputState::default()
        };
        state.create_cmd(&settings, 8);
        // Half of 100 counts * 0.022 deg.
        assert!((state.view_angles_deg[1] - 1.1).abs() < 1e-4);
        state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - 2.2).abs() < 1e-4);

        let unfiltered = InputSettings {
            sensitivity: 1.0,
            ..InputSettings::default()
        };
        let mut state = InputState {
            pending_mouse: Vec2::new(-100.0, 0.0),
            ..InputState::default()
        };
        state.create_cmd(&unfiltered, 8);
        assert!((state.view_angles_deg[1] - 2.2).abs() < 1e-4);
        assert_eq!(state.pending_mouse, Vec2::ZERO);
    }

    #[test]
    fn create_cmd_keyboard_turning_and_strafe() {
        let settings = InputSettings::default();
        let mut state = InputState::default();
        state.buttons.key_down("+left", Some("LEFTARROW"));
        state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - 1.12).abs() < 1e-4);

        // +speed with cl_run 1 walks and turns 1.5x faster.
        state.buttons.key_down("+speed", Some("ALT"));
        let cmd = state.create_cmd(&settings, 8);
        assert!((state.view_angles_deg[1] - (1.12 + 1.68)).abs() < 1e-4);
        assert_ne!(cmd.buttons & buttons::BUTTON_WALKING, 0);

        // +strafe turns +left into a side move instead of turning.
        let mut state = InputState::default();
        state.buttons.key_down("+strafe", Some("ALT"));
        state.buttons.key_down("+left", Some("LEFTARROW"));
        let cmd = state.create_cmd(&settings, 8);
        assert_eq!(state.view_angles_deg[1], 0.0);
        assert_eq!(cmd.right_move, -127);
    }

    #[test]
    fn create_cmd_double_tap_lean_sets_dt_value() {
        let settings = InputSettings {
            cl_doubletapdelay: 250,
            ..InputSettings::default()
        };
        let mut state = InputState {
            server_time_ms: 10_000,
            ..InputState::default()
        };
        let mut now = 10_000;
        let mut frame = |state: &mut InputState| {
            now += 8;
            state.advance_frame_time(now);
            let msec = state.frame_msec;
            let cmd = state.create_cmd(&settings, msec);
            state.buttons.clear_was_pressed();
            cmd.double_tap
        };
        frame(&mut state);
        state.buttons.key_down("+leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_NONE);
        state.buttons.key_up("-leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_NONE);
        state.buttons.key_down("+leanleft", Some("Q"));
        assert_eq!(frame(&mut state), movement::DT_LEANLEFT);
    }

    #[test]
    fn activate_turns_strafe_into_lean() {
        let mut state = InputState::default();
        state.buttons.key_down("+activate", Some("F"));
        state.buttons.key_down("+moveright", Some("D"));
        let cmd = state.build_user_cmd(1);
        assert_eq!(cmd.right_move, 0);
        assert_ne!(cmd.wbuttons & buttons::WBUTTON_LEANRIGHT, 0);
    }

    #[test]
    fn frame_time_uses_integer_msec() {
        let mut state = InputState::default();
        state.advance_frame_time(1_000);
        assert_eq!(state.frame_msec, 0);
        for step in 1..=5 {
            state.advance_frame_time(1_000 + step * 8);
            assert_eq!(state.frame_msec, 8);
        }
        assert_eq!(state.server_time_ms, 40);
    }

    #[test]
    fn analog_stick_moves_usercmd_proportionally() {
        let settings = InputSettings::default();
        let mut state = InputState::default();
        state.joystick_axes[1] = movement::apply_deadzone(-0.625, settings.joy.threshold);
        let cmd = state.create_cmd(&settings, 8);
        assert!(
            (60..=66).contains(&cmd.forward_move),
            "{}",
            cmd.forward_move
        );
        state.joystick_axes[1] = movement::apply_deadzone(-1.0, settings.joy.threshold);
        assert_eq!(state.create_cmd(&settings, 8).forward_move, 127);
    }

    fn poll_app() -> App {
        let mut app = poll_resources_app();
        app.add_systems(Update, poll_input_system);
        app
    }

    /// The resources `poll_input_system` needs, with gameplay input captured.
    fn poll_resources_app() -> App {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<AccumulatedMouseMotion>()
            .init_resource::<AccumulatedMouseScroll>()
            .insert_resource(KeyBindTable::default_et())
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<CvarStore>()
            .add_message::<ConsoleCommandEvent>();
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app
    }

    fn forward_held(app: &App) -> bool {
        let state = app.world().resource::<InputState>();
        state.is_action_active("+forward")
    }

    /// One frame of physical key events (`translate_keyboard_system` clears edges first).
    fn key_frame(app: &mut App, events: &[(KeyCode, bool)]) -> Vec<String> {
        let mut input = app.world_mut().resource_mut::<BindKeyInput>();
        input.keys.clear();
        for &(code, down) in events {
            input.apply(code, &bevy::input::keyboard::Key::Dead(None), down, true);
        }
        app.update();
        app.world()
            .resource::<Messages<ConsoleCommandEvent>>()
            .iter_current_update_messages()
            .map(|ev| ev.0.clone())
            .collect()
    }

    fn toggles(sent: &[String]) -> usize {
        sent.iter().filter(|c| *c == "toggleconsole").count()
    }

    #[test]
    fn losing_capture_releases_held_ui_overlay_binds() {
        // `Key_ClearStates`: Tab / G / Alt held when the console or a menu takes the keyboard
        // get their key-up, so `+scores` / `+mapexpand` / `+stats` never stick open (#264).
        let mut app = poll_app();
        let sent = key_frame(
            &mut app,
            &[
                (KeyCode::Tab, true),
                (KeyCode::KeyG, true),
                (KeyCode::AltLeft, true),
            ],
        );
        assert_eq!(sent.len(), 3, "{sent:?}");
        // Still held (no new events) while a modal opens.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        let sent = key_frame(&mut app, &[]);
        for release in ["-scores \"TAB\"", "-mapexpand \"G\"", "-stats \"ALT\""] {
            assert!(sent.iter().any(|c| c == release), "{release}: {sent:?}");
        }
        // Once only: the next frame sends nothing more.
        assert!(key_frame(&mut app, &[]).is_empty());
    }

    #[test]
    fn center_view_levels_pitch_against_delta_angles() {
        let mut state = InputState::default();
        state.view_angles_deg[0] = 37.0;
        state.center_view(-12.5);
        assert!((state.view_angles_deg[0] - 12.5).abs() < f32::EPSILON);
    }

    #[test]
    fn console_key_keeps_same_frame_releases() {
        let mut app = poll_app();
        let sent = key_frame(&mut app, &[(KeyCode::Tab, true)]);
        assert_eq!(sent, vec!["+scores \"TAB\"".to_owned()]);
        // `~` pressed on the frame TAB is released: the console toggles exactly once (its
        // `bind ~ toggleconsole` does not fire as well) and `-scores` still goes out.
        let tab_up_tilde_down = [(KeyCode::Tab, false), (KeyCode::Backquote, true)];
        let sent = key_frame(&mut app, &tab_up_tilde_down);
        assert_eq!(toggles(&sent), 1, "{sent:?}");
        assert!(sent.contains(&"-scores \"TAB\"".to_owned()), "{sent:?}");
    }

    #[test]
    fn cl_console_keys_toggle_once_and_suppress_binds() {
        let mut app = poll_app();
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            let _ = cvars
                .0
                .register("cl_consoleKeys", "F12", etgold_cvar::CvarFlags::ARCHIVE);
        }
        let mut binds = app.world_mut().resource_mut::<KeyBindTable>();
        binds.bind(InputKey::Key(KeyCode::F12), "toggleconsole");
        binds.bind(InputKey::Key(KeyCode::F11), "+attack");
        let sent = key_frame(&mut app, &[(KeyCode::F12, true)]);
        assert_eq!(sent, vec!["toggleconsole".to_owned()]);

        // A console key bound to something else never fires that bind.
        let mut cvars = app.world_mut().resource_mut::<CvarStore>();
        let _ = cvars.0.set("cl_consoleKeys", "F11");
        let sent = key_frame(&mut app, &[(KeyCode::F12, false), (KeyCode::F11, true)]);
        assert_eq!(sent, vec!["toggleconsole".to_owned()]);
    }

    #[test]
    fn shift_escape_toggles_console_once_unless_remapping() {
        let mut app = poll_app();
        key_frame(&mut app, &[(KeyCode::ShiftLeft, true)]);
        let sent = key_frame(&mut app, &[(KeyCode::Escape, true)]);
        assert_eq!(toggles(&sent), 1, "{sent:?}");
        // Plain Esc is not a console key.
        key_frame(&mut app, &[(KeyCode::ShiftLeft, false)]);
        key_frame(&mut app, &[(KeyCode::Escape, false)]);
        let sent = key_frame(&mut app, &[(KeyCode::Escape, true)]);
        assert_eq!(toggles(&sent), 0, "{sent:?}");

        // The keybind remapper owns the console key while listening.
        app.insert_resource(crate::ui::settings::SettingsDraft {
            listening_for_command: Some("+forward".to_owned()),
            ..Default::default()
        });
        let sent = key_frame(&mut app, &[(KeyCode::Backquote, true)]);
        assert_eq!(toggles(&sent), 0, "{sent:?}");
    }

    #[test]
    fn unfocused_window_ignores_mouse_and_binds_and_resets_filter() {
        let mut app = poll_app();
        app.world_mut().resource_mut::<InputSettings>().m_filter = true;
        let win = app
            .world_mut()
            .spawn((PrimaryWindow, Window::default()))
            .id();
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::new(40.0, 0.0);
        key_frame(&mut app, &[]);
        assert_eq!(
            app.world().resource::<InputState>().pending_mouse,
            Vec2::new(40.0, 0.0)
        );
        // `build_usercmd_system` consumes the motion into the `m_filter` history.
        {
            let mut state = app.world_mut().resource_mut::<InputState>();
            let settings = InputSettings {
                m_filter: true,
                ..InputSettings::default()
            };
            state.create_cmd(&settings, 8);
            assert_ne!(state.mouse_filter, MouseFilter::default());
        }

        // Alt-Tab: raw deltas and key presses no longer reach gameplay; history is dropped.
        app.world_mut().get_mut::<Window>(win).unwrap().focused = false;
        let sent = key_frame(&mut app, &[(KeyCode::KeyW, true)]);
        assert!(sent.is_empty(), "{sent:?}");
        let state = app.world().resource::<InputState>();
        assert_eq!(state.pending_mouse, Vec2::ZERO);
        assert_eq!(state.mouse_filter, MouseFilter::default());
        assert!(!state.buttons.any_down_this_frame());
    }

    #[test]
    fn console_typed_actions_survive_while_uncaptured_and_keys_clear_on_capture_loss() {
        let mut app = poll_app();
        key_frame(&mut app, &[(KeyCode::KeyW, true)]);
        app.world_mut()
            .resource_mut::<InputState>()
            .buttons
            .key_down("+forward", Some("W"));
        // The console opens: W's hold is released once, on the transition.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        key_frame(&mut app, &[]);
        assert!(!forward_held(&app));
        // `+forward` typed at the console stays held on later uncaptured frames...
        app.world_mut()
            .resource_mut::<InputState>()
            .buttons
            .key_down("+forward", None);
        for _ in 0..3 {
            key_frame(&mut app, &[]);
        }
        assert!(forward_held(&app));
        // ...and after the console closes.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        key_frame(&mut app, &[(KeyCode::KeyW, false)]);
        assert!(forward_held(&app));
    }

    #[test]
    fn capture_overrides_run_before_poll_in_the_same_frame() {
        let mut app = poll_resources_app();
        configure_input_sets(&mut app);
        app.init_resource::<crate::ui::ingame_menu::IngameMenuState>()
            .add_systems(
                Update,
                (
                    crate::ui::ingame_menu::release_gameplay_input_system,
                    poll_input_system.in_set(InputSets::Poll),
                ),
            );
        for _ in 0..8 {
            // The Esc menu opened since the last frame: W must not leak into gameplay.
            app.world_mut()
                .resource_mut::<crate::ui::ingame_menu::IngameMenuState>()
                .open = true;
            app.world_mut()
                .resource_mut::<InputState>()
                .capture_gameplay_input = true;
            let sent = key_frame(&mut app, &[(KeyCode::KeyW, true)]);
            assert!(sent.is_empty(), "{sent:?}");
            key_frame(&mut app, &[(KeyCode::KeyW, false)]);
        }
    }

    #[test]
    fn pixel_scroll_accumulates_to_whole_notches() {
        let mut wheel = WheelNotches::default();
        // Smooth touchpad scrolling: 5 px per frame is one notch every three frames.
        let fired: Vec<i32> = (0..6)
            .map(|_| wheel.feed(MouseScrollUnit::Pixel, -5.0))
            .collect();
        assert_eq!(fired, vec![0, 0, -1, 0, 0, -1]);
        // A single Wayland/macOS discrete wheel detent (15 px) fires immediately.
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 15.0), 1);
        // A direction change drops the partial notch; line units are one notch per line.
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, -10.0), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 10.0), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 5.0), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 1.0), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, -2.0), -2);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 0.4), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 0.6), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, f32::NAN), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 50.0), MAX_WHEEL_NOTCHES);
    }

    #[test]
    fn touchpad_scroll_does_not_fire_wheel_binds_every_frame() {
        let mut app = poll_app();
        let mut weapnext = 0;
        for _ in 0..6 {
            app.insert_resource(AccumulatedMouseScroll {
                unit: MouseScrollUnit::Pixel,
                delta: Vec2::new(0.0, -5.0),
            });
            let sent = key_frame(&mut app, &[]);
            weapnext += sent.iter().filter(|c| *c == "weapnext").count();
        }
        assert_eq!(weapnext, 2);
        // A mouse wheel notch still fires at once.
        app.insert_resource(AccumulatedMouseScroll {
            unit: MouseScrollUnit::Line,
            delta: Vec2::new(0.0, 1.0),
        });
        assert_eq!(key_frame(&mut app, &[]), vec!["weapprev".to_owned()]);
    }

    #[test]
    fn button_talk_is_set_while_a_key_catcher_owns_input_in_game() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .add_systems(Update, build_usercmd_system);
        let talk = |app: &mut App, captured: bool| {
            app.world_mut()
                .resource_mut::<InputState>()
                .capture_gameplay_input = captured;
            app.update();
            let bits = app.world().resource::<InputState>().last_user_cmd.buttons;
            bits & buttons::BUTTON_TALK != 0
        };
        // Console, Limbo, Esc menu or chat open in game.
        assert!(talk(&mut app, false));
        assert!(!talk(&mut app, true));
        // Chat keeps it even if a caller left capture on.
        app.world_mut().resource_mut::<InputState>().talking = true;
        assert!(talk(&mut app, true));
    }

    #[test]
    fn commented_plus_binds_keep_their_key_name() {
        assert_eq!(
            bind_press_commands("+forward // walk", "W"),
            vec!["+forward \"W\""]
        );
        assert_eq!(
            bind_release_commands("+forward // walk", "W"),
            vec!["-forward \"W\""]
        );
        assert_eq!(
            bind_release_commands("+attack /* fire */; +sprint /* open", "K"),
            vec!["-attack /* fire */ \"K\"", "-sprint \"K\""]
        );
        // `//` inside quotes or after `:` is not a comment.
        assert_eq!(strip_trailing_comment("+vstr \"a//b\""), "+vstr \"a//b\"");
        assert_eq!(strip_trailing_comment("+x http://y"), "+x http://y");
    }

    #[test]
    fn gameplay_key_gate_follows_capture_and_quick_message_menu() {
        use bevy::ecs::system::RunSystemOnce;

        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<crate::ui::quickmessage::QuickMessageMenu>();
        let free = |app: &mut App| {
            app.world_mut()
                .run_system_once(|gate: GameplayKeyGate| gate.keys_free())
                .unwrap()
        };
        assert!(
            !free(&mut app),
            "uncaptured (menu / console) keys are not free"
        );
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        assert!(free(&mut app));
        app.world_mut()
            .resource_mut::<crate::ui::quickmessage::QuickMessageMenu>()
            .open = Some("main".to_owned());
        assert!(!free(&mut app), "quick-message menu owns the keys");
    }

    #[test]
    fn invert_y_uses_m_pitch_sign_without_double_inversion() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register_f32("m_pitch", -0.025, etgold_cvar::CvarFlags::ARCHIVE)
            .unwrap();

        let mut settings = InputSettings::default();
        settings.sync_from_cvars(&cvars);
        assert!(
            settings.invert_y,
            "negative m_pitch must sync invert_y=true"
        );
        assert!((settings.m_pitch + 0.025).abs() < 1e-6);

        // Moving mouse downward (+Y) with negative m_pitch must pitch negative (up) ONCE,
        // never double-inverting back to positive.
        let mut state = InputState::default();
        state.apply_mouse_delta(Vec2::new(0.0, 100.0), 0.016, &settings);
        assert!(
            state.view_angles_deg[0] < 0.0,
            "expected inverted pitch < 0, got {}",
            state.view_angles_deg[0]
        );

        // Disabling invert_y flips m_pitch positive while preserving custom magnitude.
        settings.set_invert_y(false);
        assert!(!settings.invert_y);
        assert!((settings.m_pitch - 0.025).abs() < 1e-6);
        let mut state_normal = InputState::default();
        state_normal.apply_mouse_delta(Vec2::new(0.0, 100.0), 0.016, &settings);
        assert!(
            state_normal.view_angles_deg[0] > 0.0,
            "expected normal pitch > 0, got {}",
            state_normal.view_angles_deg[0]
        );

        // Re-enabling invert_y flips m_pitch negative again.
        settings.set_invert_y(true);
        assert!(settings.invert_y);
        assert!((settings.m_pitch + 0.025).abs() < 1e-6);
    }
}
