//! Controller presets, stick layouts, glyph styles, live telemetry, and rumble support.
//!
//! Works alongside [`super::gamepad`] and [`super::movement`] to give users out-of-the-box
//! playable W:ET controller defaults, multi-vendor button glyphs (Xbox / PlayStation / Nintendo),
//! live input telemetry for the visual controller UI, and gameplay/test haptic feedback.

use std::collections::HashSet;
use std::time::Duration;

use bevy::input::gamepad::{GamepadRumbleIntensity, GamepadRumbleRequest};
use bevy::prelude::*;
use etgold_cvar::CvarRegistry;

use super::binds::{InputKey, KeyBindTable, PadKey};
use super::movement::JoystickSettings;

/// USB Vendor IDs for automatic controller glyph detection.
const VID_MICROSOFT: u16 = 0x045E;
const VID_SONY: u16 = 0x054C;
const VID_NINTENDO: u16 = 0x057E;

/// Visual button prompt / glyph family (`in_joyGlyphStyle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControllerGlyphStyle {
    /// Detect automatically from connected gamepad name / USB vendor ID (falls back to Xbox).
    #[default]
    Auto = 0,
    /// Xbox / XInput style (`A`, `B`, `X`, `Y`, `LB`, `RB`, `LT`, `RT`, `View`, `Menu`).
    Xbox = 1,
    /// PlayStation DualShock / DualSense (`Cross`, `Circle`, `Square`, `Triangle`, `L1`, `R1`, `L2`, `R2`).
    PlayStation = 2,
    /// Nintendo Switch Pro / Joy-Con (`B`, `A`, `Y`, `X`, `L`, `R`, `ZL`, `ZR`, `-`, `+`).
    Nintendo = 3,
}

impl ControllerGlyphStyle {
    /// All selectable modes in `in_joyGlyphStyle` order.
    pub const ALL: [Self; 4] = [Self::Auto, Self::Xbox, Self::PlayStation, Self::Nintendo];

    /// Parses `in_joyGlyphStyle` integer value.
    #[must_use]
    pub const fn from_cvar(val: i32) -> Self {
        match val {
            1 => Self::Xbox,
            2 => Self::PlayStation,
            3 => Self::Nintendo,
            _ => Self::Auto,
        }
    }

    /// Integer value written to `in_joyGlyphStyle`.
    #[must_use]
    pub const fn to_cvar(self) -> i32 {
        self as i32
    }

    /// UI display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto-Detect",
            Self::Xbox => "Xbox / XInput",
            Self::PlayStation => "PlayStation",
            Self::Nintendo => "Nintendo",
        }
    }

    /// Detects a concrete glyph style (`Xbox`, `PlayStation`, or `Nintendo`) from device metadata.
    #[must_use]
    pub fn detect(name: Option<&str>, vendor_id: Option<u16>) -> Self {
        match vendor_id {
            Some(VID_SONY) => return Self::PlayStation,
            Some(VID_NINTENDO) => return Self::Nintendo,
            Some(VID_MICROSOFT) => return Self::Xbox,
            _ => {}
        }
        if let Some(raw) = name {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("dualsense")
                || lower.contains("dualshock")
                || lower.contains("playstation")
                || lower.contains("sony")
                || lower.contains("ps4")
                || lower.contains("ps5")
                || lower.contains("ps3")
            {
                return Self::PlayStation;
            }
            if lower.contains("nintendo")
                || lower.contains("switch")
                || lower.contains("joy-con")
                || lower.contains("pro controller")
            {
                return Self::Nintendo;
            }
        }
        Self::Xbox
    }

    /// Resolves `Auto` into a concrete style using `detected`.
    #[must_use]
    pub const fn resolve(self, detected: Self) -> Self {
        match self {
            Self::Auto => match detected {
                Self::Auto => Self::Xbox,
                other => other,
            },
            other => other,
        }
    }

    /// Compact button cap label drawn directly on the visual controller graphic.
    #[must_use]
    pub const fn short_label(self, key: PadKey) -> &'static str {
        let concrete = match self {
            Self::Auto => Self::Xbox,
            other => other,
        };
        match (concrete, key) {
            // Face buttons (South, East, West, North)
            (Self::PlayStation, PadKey::A) => "X",
            (Self::PlayStation, PadKey::B) => "O",
            (Self::PlayStation, PadKey::X) => "SQ",
            (Self::PlayStation, PadKey::Y) => "TR",
            (Self::Nintendo, PadKey::A) => "B",
            (Self::Nintendo, PadKey::B) => "A",
            (Self::Nintendo, PadKey::X) => "Y",
            (Self::Nintendo, PadKey::Y) => "X",
            (_, PadKey::A) => "A",
            (_, PadKey::B) => "B",
            (_, PadKey::X) => "X",
            (_, PadKey::Y) => "Y",

            // Center system buttons
            (Self::PlayStation, PadKey::Back) => "CREATE",
            (Self::PlayStation, PadKey::Start) => "OPT",
            (Self::PlayStation, PadKey::Guide) => "PS",
            (Self::Nintendo, PadKey::Back) => "-",
            (Self::Nintendo, PadKey::Start) => "+",
            (Self::Nintendo, PadKey::Guide) => "HOME",
            (_, PadKey::Back) => "VIEW",
            (_, PadKey::Start) => "MENU",
            (_, PadKey::Guide) => "GUIDE",

            // Bumpers & Triggers
            (Self::PlayStation, PadKey::LeftShoulder) => "L1",
            (Self::PlayStation, PadKey::RightShoulder) => "R1",
            (Self::PlayStation, PadKey::LeftTrigger) => "L2",
            (Self::PlayStation, PadKey::RightTrigger) => "R2",
            (Self::Nintendo, PadKey::LeftShoulder) => "L",
            (Self::Nintendo, PadKey::RightShoulder) => "R",
            (Self::Nintendo, PadKey::LeftTrigger) => "ZL",
            (Self::Nintendo, PadKey::RightTrigger) => "ZR",
            (_, PadKey::LeftShoulder) => "LB",
            (_, PadKey::RightShoulder) => "RB",
            (_, PadKey::LeftTrigger) => "LT",
            (_, PadKey::RightTrigger) => "RT",

            // Sticks
            (Self::PlayStation, PadKey::LeftStickClick) => "L3",
            (Self::PlayStation, PadKey::RightStickClick) => "R3",
            (_, PadKey::LeftStickClick) => "LS",
            (_, PadKey::RightStickClick) => "RS",
            (_, PadKey::LeftStickUp) => "LS Up",
            (_, PadKey::LeftStickDown) => "LS Dn",
            (_, PadKey::LeftStickLeft) => "LS Lt",
            (_, PadKey::LeftStickRight) => "LS Rt",
            (_, PadKey::RightStickUp) => "RS Up",
            (_, PadKey::RightStickDown) => "RS Dn",
            (_, PadKey::RightStickLeft) => "RS Lt",
            (_, PadKey::RightStickRight) => "RS Rt",

            // D-Pad
            (_, PadKey::DpadUp) => "D-Up",
            (_, PadKey::DpadDown) => "D-Down",
            (_, PadKey::DpadLeft) => "D-Left",
            (_, PadKey::DpadRight) => "D-Right",

            // Extra / paddles
            (_, PadKey::Misc1) => "MISC",
            (_, PadKey::Paddle1) => "P1",
            (_, PadKey::Paddle2) => "P2",
            (_, PadKey::Paddle3) => "P3",
            (_, PadKey::Paddle4) => "P4",
            (_, PadKey::Touchpad) => "PAD",
        }
    }

    /// Descriptive button name shown in the inspector and binding table.
    #[must_use]
    pub const fn full_label(self, key: PadKey) -> &'static str {
        let concrete = match self {
            Self::Auto => Self::Xbox,
            other => other,
        };
        match (concrete, key) {
            (Self::PlayStation, PadKey::A) => "Cross (South)",
            (Self::PlayStation, PadKey::B) => "Circle (East)",
            (Self::PlayStation, PadKey::X) => "Square (West)",
            (Self::PlayStation, PadKey::Y) => "Triangle (North)",
            (Self::PlayStation, PadKey::Back) => "Create / Share",
            (Self::PlayStation, PadKey::Start) => "Options",
            (Self::PlayStation, PadKey::Guide) => "PS Button",
            (Self::PlayStation, PadKey::LeftShoulder) => "L1 Bumper",
            (Self::PlayStation, PadKey::RightShoulder) => "R1 Bumper",
            (Self::PlayStation, PadKey::LeftTrigger) => "L2 Trigger",
            (Self::PlayStation, PadKey::RightTrigger) => "R2 Trigger",
            (Self::PlayStation, PadKey::LeftStickClick) => "L3 (Left Stick Click)",
            (Self::PlayStation, PadKey::RightStickClick) => "R3 (Right Stick Click)",

            (Self::Nintendo, PadKey::A) => "B (South)",
            (Self::Nintendo, PadKey::B) => "A (East)",
            (Self::Nintendo, PadKey::X) => "Y (West)",
            (Self::Nintendo, PadKey::Y) => "X (North)",
            (Self::Nintendo, PadKey::Back) => "Minus (-)",
            (Self::Nintendo, PadKey::Start) => "Plus (+)",
            (Self::Nintendo, PadKey::Guide) => "Home Button",
            (Self::Nintendo, PadKey::LeftShoulder) => "L Bumper",
            (Self::Nintendo, PadKey::RightShoulder) => "R Bumper",
            (Self::Nintendo, PadKey::LeftTrigger) => "ZL Trigger",
            (Self::Nintendo, PadKey::RightTrigger) => "ZR Trigger",
            (Self::Nintendo, PadKey::LeftStickClick) => "Left Stick Click",
            (Self::Nintendo, PadKey::RightStickClick) => "Right Stick Click",

            (_, PadKey::A) => "A Button",
            (_, PadKey::B) => "B Button",
            (_, PadKey::X) => "X Button",
            (_, PadKey::Y) => "Y Button",
            (_, PadKey::Back) => "View / Back",
            (_, PadKey::Start) => "Menu / Start",
            (_, PadKey::Guide) => "Guide Button",
            (_, PadKey::LeftShoulder) => "Left Bumper (LB)",
            (_, PadKey::RightShoulder) => "Right Bumper (RB)",
            (_, PadKey::LeftTrigger) => "Left Trigger (LT)",
            (_, PadKey::RightTrigger) => "Right Trigger (RT)",
            (_, PadKey::LeftStickClick) => "Left Stick Click (LS)",
            (_, PadKey::RightStickClick) => "Right Stick Click (RS)",

            (_, PadKey::DpadUp) => "D-Pad Up",
            (_, PadKey::DpadDown) => "D-Pad Down",
            (_, PadKey::DpadLeft) => "D-Pad Left",
            (_, PadKey::DpadRight) => "D-Pad Right",
            (_, PadKey::LeftStickUp) => "Left Stick Up",
            (_, PadKey::LeftStickDown) => "Left Stick Down",
            (_, PadKey::LeftStickLeft) => "Left Stick Left",
            (_, PadKey::LeftStickRight) => "Left Stick Right",
            (_, PadKey::RightStickUp) => "Right Stick Up",
            (_, PadKey::RightStickDown) => "Right Stick Down",
            (_, PadKey::RightStickLeft) => "Right Stick Left",
            (_, PadKey::RightStickRight) => "Right Stick Right",
            (_, PadKey::Misc1) => "Misc / Capture",
            (_, PadKey::Paddle1) => "Back Paddle 1",
            (_, PadKey::Paddle2) => "Back Paddle 2",
            (_, PadKey::Paddle3) => "Back Paddle 3",
            (_, PadKey::Paddle4) => "Back Paddle 4",
            (_, PadKey::Touchpad) => "Touchpad Click",
        }
    }
}

/// Curated W:ET controller button layouts (`in_joyPreset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControllerButtonPreset {
    /// Modern FPS layout: RT fire, LT alt/scope, A jump, B crouch, X reload, Y next weapon,
    /// LB/RB lean left/right, L3 sprint, R3 prone.
    #[default]
    StandardFps = 0,
    /// Swaps crouch onto Right Stick click (R3) and prone onto B for crouch-strafing while aiming.
    Tactical = 1,
    /// Moves Jump to Left Bumper (LB) for effortless W:ET strafe-jumping while aiming.
    BumperJumper = 2,
    /// ET Veteran layout emphasizing quick Limbo, Binoculars and Quick Chat.
    ClassicEt = 3,
    /// Mirrors triggers and bumpers for left-handed firing (`LT` fire, `RT` alt/scope).
    LeftHanded = 4,
}

impl ControllerButtonPreset {
    /// Every preset in `in_joyPreset` order.
    pub const ALL: [Self; 5] = [
        Self::StandardFps,
        Self::Tactical,
        Self::BumperJumper,
        Self::ClassicEt,
        Self::LeftHanded,
    ];

    /// Parses `in_joyPreset` integer value.
    #[must_use]
    pub const fn from_cvar(val: i32) -> Self {
        match val {
            1 => Self::Tactical,
            2 => Self::BumperJumper,
            3 => Self::ClassicEt,
            4 => Self::LeftHanded,
            _ => Self::StandardFps,
        }
    }

    /// Integer value written to `in_joyPreset`.
    #[must_use]
    pub const fn to_cvar(self) -> i32 {
        self as i32
    }

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StandardFps => "Standard FPS",
            Self::Tactical => "Tactical (R3 Crouch)",
            Self::BumperJumper => "Bumper Jumper (LB Jump)",
            Self::ClassicEt => "ET Tactical Ops",
            Self::LeftHanded => "Left-Handed (LT Fire)",
        }
    }

    /// Short description shown beneath the preset picker.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::StandardFps => {
                "RT Fire, LT Alt/Scope, LB/RB Lean, A Jump, B Crouch, X Reload, Y Switch Weapon."
            }
            Self::Tactical => {
                "Moves Crouch to Right Stick Click (R3) and Prone to B so you can crouch while aiming."
            }
            Self::BumperJumper => {
                "Moves Jump to Left Bumper (LB) for smooth W:ET strafe-jumping without lifting your thumb."
            }
            Self::ClassicEt => {
                "ET-focused layout: Use/Objective on X, Binoculars on LT, Quick Chat on D-Down, Limbo on Back."
            }
            Self::LeftHanded => {
                "Mirrors combat triggers and bumpers: LT Fire, RT Alt/Scope, RB/LB Lean."
            }
        }
    }

    /// Returns `(PadKey, command)` pairs for this preset. Every command resolves to a real W:ET
    /// command in `KEYBIND_CATEGORIES` and `wiring_gate`.
    #[must_use]
    pub const fn bindings(self) -> &'static [(PadKey, &'static str)] {
        match self {
            Self::StandardFps => &[
                (PadKey::RightTrigger, "+attack"),
                (PadKey::LeftTrigger, "weapalt"),
                (PadKey::LeftShoulder, "+leanleft"),
                (PadKey::RightShoulder, "+leanright"),
                (PadKey::A, "+moveup"),
                (PadKey::B, "+movedown"),
                (PadKey::X, "+reload"),
                (PadKey::Y, "weapnext"),
                (PadKey::LeftStickClick, "+sprint"),
                (PadKey::RightStickClick, "+prone"),
                (PadKey::DpadUp, "+activate"),
                (PadKey::DpadDown, "OpenLimboMenu"),
                (PadKey::DpadLeft, "weapprev"),
                (PadKey::DpadRight, "+mapexpand"),
                (PadKey::Back, "+scores"),
                (PadKey::Start, "togglemenu"),
            ],
            Self::Tactical => &[
                (PadKey::RightTrigger, "+attack"),
                (PadKey::LeftTrigger, "weapalt"),
                (PadKey::LeftShoulder, "+leanleft"),
                (PadKey::RightShoulder, "+leanright"),
                (PadKey::A, "+moveup"),
                (PadKey::B, "+prone"),
                (PadKey::X, "+reload"),
                (PadKey::Y, "weapnext"),
                (PadKey::LeftStickClick, "+sprint"),
                (PadKey::RightStickClick, "+movedown"),
                (PadKey::DpadUp, "+activate"),
                (PadKey::DpadDown, "OpenLimboMenu"),
                (PadKey::DpadLeft, "weapprev"),
                (PadKey::DpadRight, "+mapexpand"),
                (PadKey::Back, "+scores"),
                (PadKey::Start, "togglemenu"),
            ],
            Self::BumperJumper => &[
                (PadKey::RightTrigger, "+attack"),
                (PadKey::LeftTrigger, "weapalt"),
                (PadKey::LeftShoulder, "+moveup"),
                (PadKey::RightShoulder, "+activate"),
                (PadKey::A, "weapprev"),
                (PadKey::B, "+movedown"),
                (PadKey::X, "+reload"),
                (PadKey::Y, "weapnext"),
                (PadKey::LeftStickClick, "+sprint"),
                (PadKey::RightStickClick, "+prone"),
                (PadKey::DpadUp, "+zoom"),
                (PadKey::DpadDown, "OpenLimboMenu"),
                (PadKey::DpadLeft, "+leanleft"),
                (PadKey::DpadRight, "+leanright"),
                (PadKey::Back, "+scores"),
                (PadKey::Start, "togglemenu"),
            ],
            Self::ClassicEt => &[
                (PadKey::RightTrigger, "+attack"),
                (PadKey::LeftTrigger, "+zoom"),
                (PadKey::LeftShoulder, "+leanleft"),
                (PadKey::RightShoulder, "+leanright"),
                (PadKey::A, "+moveup"),
                (PadKey::B, "+movedown"),
                (PadKey::X, "+activate"),
                (PadKey::Y, "+reload"),
                (PadKey::LeftStickClick, "+sprint"),
                (PadKey::RightStickClick, "weapalt"),
                (PadKey::DpadUp, "weapnext"),
                (PadKey::DpadDown, "mp_quickmessage"),
                (PadKey::DpadLeft, "weapprev"),
                (PadKey::DpadRight, "+prone"),
                (PadKey::Back, "OpenLimboMenu"),
                (PadKey::Start, "togglemenu"),
            ],
            Self::LeftHanded => &[
                (PadKey::LeftTrigger, "+attack"),
                (PadKey::RightTrigger, "weapalt"),
                (PadKey::LeftShoulder, "+leanright"),
                (PadKey::RightShoulder, "+leanleft"),
                (PadKey::A, "+moveup"),
                (PadKey::B, "+movedown"),
                (PadKey::X, "+reload"),
                (PadKey::Y, "weapnext"),
                (PadKey::LeftStickClick, "+prone"),
                (PadKey::RightStickClick, "+sprint"),
                (PadKey::DpadUp, "+activate"),
                (PadKey::DpadDown, "OpenLimboMenu"),
                (PadKey::DpadLeft, "+mapexpand"),
                (PadKey::DpadRight, "weapprev"),
                (PadKey::Back, "+scores"),
                (PadKey::Start, "togglemenu"),
            ],
        }
    }
}

/// Applies a [`ControllerButtonPreset`] to `binds`, replacing ONLY `InputKey::Pad(..)` bindings
/// while leaving every keyboard and mouse binding untouched.
pub fn apply_controller_button_preset(binds: &mut KeyBindTable, preset: ControllerButtonPreset) {
    binds.unbind_pad_keys();
    for &(pad, cmd) in preset.bindings() {
        binds.bind(InputKey::Pad(pad), cmd);
    }
}

/// Standard dual-stick FPS layouts mapping Left/Right Stick X/Y to `j_*_axis`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StickLayout {
    /// Left Stick = Move / Strafe, Right Stick = Look / Turn.
    #[default]
    Default,
    /// Left Stick = Look / Turn, Right Stick = Move / Strafe.
    Southpaw,
    /// Left Stick = Move Forward + Turn, Right Stick = Look Up/Down + Strafe.
    Legacy,
    /// Left Stick = Look Up/Down + Strafe, Right Stick = Move Forward + Turn.
    LegacySouthpaw,
}

impl StickLayout {
    /// All four stick layouts.
    pub const ALL: [Self; 4] = [
        Self::Default,
        Self::Southpaw,
        Self::Legacy,
        Self::LegacySouthpaw,
    ];

    /// Display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default (LS Move / RS Look)",
            Self::Southpaw => "Southpaw (LS Look / RS Move)",
            Self::Legacy => "Legacy (LS Fwd+Turn / RS Pitch+Strafe)",
            Self::LegacySouthpaw => "Legacy Southpaw",
        }
    }

    /// Short caption for the left stick on the visual controller.
    #[must_use]
    pub const fn left_stick_caption(self) -> &'static str {
        match self {
            Self::Default => "Move / Strafe",
            Self::Southpaw => "Look / Turn",
            Self::Legacy => "Forward / Turn",
            Self::LegacySouthpaw => "Pitch / Strafe",
        }
    }

    /// Short caption for the right stick on the visual controller.
    #[must_use]
    pub const fn right_stick_caption(self) -> &'static str {
        match self {
            Self::Default => "Look / Aim",
            Self::Southpaw => "Move / Strafe",
            Self::Legacy => "Pitch / Strafe",
            Self::LegacySouthpaw => "Forward / Turn",
        }
    }

    /// `(side_axis, forward_axis, yaw_axis, pitch_axis)` indices in SDL order (0=LX, 1=LY, 2=RX, 3=RY).
    #[must_use]
    pub const fn axes(self) -> (i32, i32, i32, i32) {
        match self {
            Self::Default => (0, 1, 2, 3),
            Self::Southpaw => (2, 3, 0, 1),
            Self::Legacy => (2, 1, 0, 3),
            Self::LegacySouthpaw => (0, 3, 2, 1),
        }
    }

    /// Detects the active [`StickLayout`] from current `j_*_axis` assignments, if it matches one.
    #[must_use]
    pub const fn detect(joy: &JoystickSettings) -> Option<Self> {
        let current = (
            joy.side_axis,
            joy.forward_axis,
            joy.yaw_axis,
            joy.pitch_axis,
        );
        match current {
            (0, 1, 2, 3) => Some(Self::Default),
            (2, 3, 0, 1) => Some(Self::Southpaw),
            (2, 1, 0, 3) => Some(Self::Legacy),
            (0, 3, 2, 1) => Some(Self::LegacySouthpaw),
            _ => None,
        }
    }
}

/// Applies a [`StickLayout`] to both [`JoystickSettings`] and the live [`CvarRegistry`].
pub fn apply_stick_layout(
    joy: &mut JoystickSettings,
    cvars: &mut CvarRegistry,
    layout: StickLayout,
) {
    let (side, forward, yaw, pitch) = layout.axes();
    joy.side_axis = side;
    joy.forward_axis = forward;
    joy.yaw_axis = yaw;
    joy.pitch_axis = pitch;
    let _ = cvars.set_i32("j_side_axis", side);
    let _ = cvars.set_i32("j_forward_axis", forward);
    let _ = cvars.set_i32("j_yaw_axis", yaw);
    let _ = cvars.set_i32("j_pitch_axis", pitch);
}

/// Friendly human-readable label for a Quake command on the visual controller callouts.
#[must_use]
pub fn friendly_action_label(command: &str) -> String {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return "Unbound".to_owned();
    }
    let known = match trimmed.to_ascii_lowercase().as_str() {
        "+attack" => Some("Fire"),
        "+attack2" => Some("Alt Fire"),
        "weapalt" => Some("Alt / Scope"),
        "+zoom" => Some("Binoculars"),
        "+weapzoom" => Some("Weapon Zoom"),
        "+reload" => Some("Reload"),
        "+activate" => Some("Use / Interact"),
        "+moveup" => Some("Jump"),
        "+movedown" => Some("Crouch"),
        "+prone" => Some("Prone"),
        "+sprint" => Some("Sprint"),
        "+speed" => Some("Walk"),
        "+leanleft" => Some("Lean Left"),
        "+leanright" => Some("Lean Right"),
        "+forward" => Some("Move Forward"),
        "+back" => Some("Move Back"),
        "+moveleft" => Some("Strafe Left"),
        "+moveright" => Some("Strafe Right"),
        "weapnext" => Some("Next Weapon"),
        "weapprev" => Some("Prev Weapon"),
        "openlimbomenu" => Some("Limbo Menu"),
        "+scores" => Some("Scoreboard"),
        "+mapexpand" => Some("Command Map"),
        "togglemenu" => Some("Pause Menu"),
        "mp_quickmessage" => Some("Quick Chat"),
        "mp_fireteammsg" => Some("Fireteam Chat"),
        "dropobj" => Some("Drop Obj"),
        "kill" => Some("Selfkill"),
        "vote yes" => Some("Vote Yes"),
        "vote no" => Some("Vote No"),
        "ready" => Some("Ready"),
        "toggleconsole" => Some("Console"),
        "weaponbank 1" => Some("Slot 1 Melee"),
        "weaponbank 2" => Some("Slot 2 Pistol"),
        "weaponbank 3" => Some("Slot 3 Primary"),
        "weaponbank 4" => Some("Slot 4 Grenade"),
        "weaponbank 5" => Some("Slot 5 Special 1"),
        "weaponbank 6" => Some("Slot 6 Special 2"),
        "weaponbank 7" => Some("Slot 7 Special 3"),
        "weaponbank 8" => Some("Slot 8 Binos"),
        _ => None,
    };
    known.map_or_else(|| trimmed.to_owned(), str::to_owned)
}

/// Metadata for a connected gamepad device reported by [`GamepadTelemetry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedGamepadInfo {
    /// Bevy entity ID of this gamepad.
    pub entity: Entity,
    /// Stable zero-based device index matching `in_joystickNo`.
    pub index: usize,
    /// Human-readable device name.
    pub name: String,
    /// USB Vendor ID, if reported by the OS.
    pub vendor_id: Option<u16>,
    /// USB Product ID, if reported by the OS.
    pub product_id: Option<u16>,
    /// Automatically detected glyph family for this device.
    pub detected_style: ControllerGlyphStyle,
}

/// Live gamepad input snapshot updated every frame (even while Settings/Menus are open) to drive
/// the visual controller diagram, stick drift display, response curve preview, and haptic routing.
#[derive(Resource, Debug, Clone, Default)]
pub struct GamepadTelemetry {
    /// All currently connected gamepads in deterministic `in_joystickNo` order.
    pub connected: Vec<ConnectedGamepadInfo>,
    /// Active gamepad entity (if `in_joystick 1` and at least one gamepad is connected).
    pub active_entity: Option<Entity>,
    /// Active gamepad index in [`Self::connected`].
    pub active_index: Option<usize>,
    /// Raw left stick `(x, y)` in `[-1, 1]` (SDL sign: `+x` right, `+y` down).
    pub raw_left_stick: [f32; 2],
    /// Processed left stick `(x, y)` in `[-1, 1]` after radial deadzone.
    pub processed_left_stick: [f32; 2],
    /// Raw right stick `(x, y)` in `[-1, 1]` (SDL sign: `+x` right, `+y` down).
    pub raw_right_stick: [f32; 2],
    /// Processed right stick `(x, y)` in `[-1, 1]` after radial deadzone & response curve.
    pub processed_right_stick: [f32; 2],
    /// Raw analog triggers `(left, right)` in `[0, 1]`.
    pub raw_triggers: [f32; 2],
    /// Currently pressed `PAD0_*` buttons (including thresholded triggers & stick directions).
    pub pressed_keys: HashSet<PadKey>,
    /// Whether the most recent user input came from a gamepad (for contextual prompts).
    pub last_input_was_gamepad: bool,
}

impl GamepadTelemetry {
    /// Forgets the active gamepad and its live readings (disconnected or `in_joystick 0`).
    pub(super) fn clear_active(&mut self) {
        self.active_entity = None;
        self.active_index = None;
        self.raw_left_stick = [0.0; 2];
        self.processed_left_stick = [0.0; 2];
        self.raw_right_stick = [0.0; 2];
        self.processed_right_stick = [0.0; 2];
        self.raw_triggers = [0.0; 2];
        self.pressed_keys.clear();
    }

    /// Currently active gamepad info, if connected and enabled.
    #[must_use]
    pub fn active_info(&self) -> Option<&ConnectedGamepadInfo> {
        let idx = self.active_index?;
        self.connected.get(idx)
    }

    /// Concrete [`ControllerGlyphStyle`] (`Xbox`, `PlayStation`, or `Nintendo`) to draw in UI.
    #[must_use]
    pub fn effective_glyph_style(&self, setting: ControllerGlyphStyle) -> ControllerGlyphStyle {
        let detected = self
            .active_info()
            .map_or(ControllerGlyphStyle::Xbox, |info| info.detected_style);
        setting.resolve(detected)
    }

    /// Whether `key` is currently physically pressed on the active gamepad.
    #[must_use]
    pub fn is_pressed(&self, key: PadKey) -> bool {
        self.pressed_keys.contains(&key)
    }
}

/// Queued haptic vibration pulse forwarded to Bevy's [`GamepadRumbleRequest`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RumblePulse {
    /// Low-frequency / heavy motor strength (`0.0..=1.0`).
    pub strong: f32,
    /// High-frequency / crisp motor strength (`0.0..=1.0`).
    pub weak: f32,
    /// Duration of the pulse in seconds.
    pub duration_secs: f32,
}

/// Pending haptic pulses (queued by gameplay feedback or the Settings "Test Vibration" buttons).
#[derive(Resource, Debug, Default)]
pub struct ControllerRumbleQueue {
    /// Pulses waiting to be dispatched to the active gamepad.
    pub pending: Vec<RumblePulse>,
}

impl ControllerRumbleQueue {
    /// Enqueues a haptic pulse (scaled by `in_joyRumbleStrength` when dispatched).
    pub fn push(&mut self, strong: f32, weak: f32, duration_secs: f32) {
        self.pending.push(RumblePulse {
            strong: strong.clamp(0.0, 1.0),
            weak: weak.clamp(0.0, 1.0),
            duration_secs: duration_secs.clamp(0.02, 2.0),
        });
    }
}

/// Scales a [`RumblePulse`] by user settings (`in_joyRumble`, `in_joyRumbleStrength`).
/// Returns `None` when vibration is disabled or effective strength is zero.
#[must_use]
pub fn scale_rumble_pulse(
    pulse: RumblePulse,
    joy: &JoystickSettings,
) -> Option<(GamepadRumbleIntensity, Duration)> {
    if !joy.enabled || !joy.rumble || joy.rumble_strength <= 0.001 {
        return None;
    }
    let scale = joy.rumble_strength.clamp(0.0, 1.0);
    let strong = (pulse.strong * scale).clamp(0.0, 1.0);
    let weak = (pulse.weak * scale).clamp(0.0, 1.0);
    if strong <= 0.001 && weak <= 0.001 {
        return None;
    }
    Some((
        GamepadRumbleIntensity {
            strong_motor: strong,
            weak_motor: weak,
        },
        Duration::from_secs_f32(pulse.duration_secs.clamp(0.02, 2.0)),
    ))
}

/// `Update`: translates damage / weapon-fire feedback and UI test pulses into Bevy
/// [`GamepadRumbleRequest`] events on the active gamepad.
pub fn gamepad_rumble_system(
    settings: Res<super::InputSettings>,
    telemetry: Res<GamepadTelemetry>,
    state: Res<super::InputState>,
    hud: Option<Res<crate::ui::HudViewModel>>,
    mut queue: ResMut<ControllerRumbleQueue>,
    mut rumble_writer: MessageWriter<GamepadRumbleRequest>,
    mut last_attack_down: Local<bool>,
) {
    // Queue subtle crisp haptic pulse on gameplay weapon fire (when gamepad was last used)
    // and strong low-frequency kick when taking damage.
    if state.capture_gameplay_input && telemetry.last_input_was_gamepad {
        let attack_down = state
            .buttons
            .is_active_id(super::kbutton::KButtonId::Attack);
        if attack_down && !*last_attack_down {
            queue.push(0.22, 0.45, 0.07);
        }
        *last_attack_down = attack_down;

        if let Some(hud) = hud
            && let Some(hit) = hud.feedback.damage.last()
        {
            let kick = (hit.kick / 10.0).clamp(0.35, 1.0);
            queue.push(kick, kick * 0.5, 0.18);
        }
    } else {
        *last_attack_down = false;
    }

    let pulses = std::mem::take(&mut queue.pending);
    let Some(gamepad) = telemetry.active_entity else {
        return;
    };
    for pulse in pulses {
        if let Some((intensity, duration)) = scale_rumble_pulse(pulse, &settings.joy) {
            rumble_writer.write(GamepadRumbleRequest::Add {
                gamepad,
                intensity,
                duration,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_detection_identifies_sony_nintendo_and_xbox() {
        assert_eq!(
            ControllerGlyphStyle::detect(Some("Wireless Controller"), Some(VID_SONY)),
            ControllerGlyphStyle::PlayStation
        );
        assert_eq!(
            ControllerGlyphStyle::detect(Some("DualSense Wireless Controller"), None),
            ControllerGlyphStyle::PlayStation
        );
        assert_eq!(
            ControllerGlyphStyle::detect(Some("Pro Controller"), Some(VID_NINTENDO)),
            ControllerGlyphStyle::Nintendo
        );
        assert_eq!(
            ControllerGlyphStyle::detect(Some("Nintendo Switch Pro Controller"), None),
            ControllerGlyphStyle::Nintendo
        );
        assert_eq!(
            ControllerGlyphStyle::detect(Some("Xbox Wireless Controller"), Some(VID_MICROSOFT)),
            ControllerGlyphStyle::Xbox
        );
        assert_eq!(
            ControllerGlyphStyle::detect(Some("Generic USB Gamepad"), None),
            ControllerGlyphStyle::Xbox
        );

        assert_eq!(
            ControllerGlyphStyle::PlayStation.short_label(PadKey::RightTrigger),
            "R2"
        );
        assert_eq!(
            ControllerGlyphStyle::Nintendo.short_label(PadKey::LeftTrigger),
            "ZL"
        );
        assert_eq!(
            ControllerGlyphStyle::Xbox.short_label(PadKey::LeftShoulder),
            "LB"
        );
    }

    #[test]
    fn applying_button_preset_preserves_keyboard_and_mouse_binds() {
        let mut table = KeyBindTable::default_et();
        table.bind_name("k", "kill");

        for preset in ControllerButtonPreset::ALL {
            apply_controller_button_preset(&mut table, preset);
            // Keyboard/mouse intact.
            assert_eq!(table.get_by_name("w"), Some("+forward"));
            assert_eq!(table.get_by_name("MOUSE1"), Some("+attack"));
            assert_eq!(table.get_by_name("k"), Some("kill"));
            // Preset pad binds present.
            for &(pad, cmd) in preset.bindings() {
                assert_eq!(table.get(InputKey::Pad(pad)), Some(cmd));
            }
        }
    }

    #[test]
    fn presets_bind_each_key_and_command_once_as_described() {
        for preset in ControllerButtonPreset::ALL {
            let bindings = preset.bindings();
            for (i, &(pad, cmd)) in bindings.iter().enumerate() {
                let earlier = &bindings[..i];
                assert!(
                    !earlier.iter().any(|&(p, _)| p == pad),
                    "{preset:?} binds {pad:?} twice"
                );
                assert!(
                    !earlier.iter().any(|&(_, c)| c.eq_ignore_ascii_case(cmd)),
                    "{preset:?} binds {cmd:?} twice"
                );
            }
        }
        let classic = ControllerButtonPreset::ClassicEt;
        let bound = |pad: PadKey| {
            classic
                .bindings()
                .iter()
                .find(|(p, _)| *p == pad)
                .map(|(_, c)| *c)
        };
        assert!(classic.description().contains("Use/Objective on X"));
        assert_eq!(bound(PadKey::X), Some("+activate"));
        assert!(classic.description().contains("Binoculars on LT"));
        assert_eq!(bound(PadKey::LeftTrigger), Some("+zoom"));
        assert!(classic.description().contains("Quick Chat on D-Down"));
        assert_eq!(bound(PadKey::DpadDown), Some("mp_quickmessage"));
        assert!(classic.description().contains("Limbo on Back"));
        assert_eq!(bound(PadKey::Back), Some("OpenLimboMenu"));
    }

    #[test]
    fn stick_layouts_roundtrip_with_cvars() {
        let mut joy = JoystickSettings::default();
        let mut cvars = CvarRegistry::new();
        super::super::cvars::register_input_cvars(&mut cvars);

        for layout in StickLayout::ALL {
            apply_stick_layout(&mut joy, &mut cvars, layout);
            assert_eq!(StickLayout::detect(&joy), Some(layout));
            let (side, fwd, yaw, pitch) = layout.axes();
            assert_eq!(cvars.get_i32("j_side_axis"), Some(side));
            assert_eq!(cvars.get_i32("j_forward_axis"), Some(fwd));
            assert_eq!(cvars.get_i32("j_yaw_axis"), Some(yaw));
            assert_eq!(cvars.get_i32("j_pitch_axis"), Some(pitch));
        }
    }

    #[test]
    fn rumble_scaling_respects_toggle_and_strength() {
        let pulse = RumblePulse {
            strong: 0.8,
            weak: 0.4,
            duration_secs: 0.25,
        };
        let mut joy = JoystickSettings {
            rumble: true,
            rumble_strength: 0.5,
            ..JoystickSettings::default()
        };
        let (intensity, dur) = scale_rumble_pulse(pulse, &joy).expect("rumble active");
        assert!((intensity.strong_motor - 0.4).abs() < 1e-5);
        assert!((intensity.weak_motor - 0.2).abs() < 1e-5);
        assert!((dur.as_secs_f32() - 0.25).abs() < 1e-5);

        joy.rumble = false;
        assert!(scale_rumble_pulse(pulse, &joy).is_none());

        joy.rumble = true;
        joy.rumble_strength = 0.0;
        assert!(scale_rumble_pulse(pulse, &joy).is_none());
    }
}
