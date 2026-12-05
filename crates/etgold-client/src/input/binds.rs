//! Quake / Wolfenstein: Enemy Territory keybind table and key-name conversion.

use std::collections::HashMap;

use bevy::prelude::{KeyCode, MouseButton, Resource};
use etgold_cvar::parser::split_command_text;

use super::keyboard;

/// A bindable input: keyboard key, mouse button, scroll wheel direction or gamepad key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputKey {
    /// Keyboard key, named after its US-layout position (`KeyA` is `A`).
    ///
    /// With layout-aware mapping (`in_physicalKeys 0`) a key typing a letter or punctuation
    /// character is reported as that character's code, so `bind a` follows the key labelled A
    /// on AZERTY / QWERTZ; displaced punctuation positions use the `US_*` codes from
    /// [`super::keyboard`].
    Key(KeyCode),
    /// Mouse button (`MOUSE1`..`MOUSE5`, extra buttons `MOUSE6`..`MOUSE16`).
    Mouse(MouseButton),
    /// Mouse scroll wheel up (`MWHEELUP`).
    WheelUp,
    /// Mouse scroll wheel down (`MWHEELDOWN`).
    WheelDown,
    /// Gamepad button or stick direction (`PAD0_A`, `PAD0_LEFTSTICK_UP`, ...).
    Pad(PadKey),
}

/// ET:Legacy `K_PAD0_*` gamepad keys (`keys.h`), in key-number order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PadKey {
    A,
    B,
    X,
    Y,
    Back,
    Guide,
    Start,
    LeftStickClick,
    RightStickClick,
    LeftShoulder,
    RightShoulder,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    LeftStickLeft,
    LeftStickRight,
    LeftStickUp,
    LeftStickDown,
    RightStickLeft,
    RightStickRight,
    RightStickUp,
    RightStickDown,
    LeftTrigger,
    RightTrigger,
    Misc1,
    Paddle1,
    Paddle2,
    Paddle3,
    Paddle4,
    Touchpad,
}

/// `keynames[]` PAD entries from ET:Legacy `cl_keys.c`.
const PAD_KEY_NAMES: &[(PadKey, &str)] = &[
    (PadKey::A, "PAD0_A"),
    (PadKey::B, "PAD0_B"),
    (PadKey::X, "PAD0_X"),
    (PadKey::Y, "PAD0_Y"),
    (PadKey::Back, "PAD0_BACK"),
    (PadKey::Guide, "PAD0_GUIDE"),
    (PadKey::Start, "PAD0_START"),
    (PadKey::LeftStickClick, "PAD0_LEFTSTICK_CLICK"),
    (PadKey::RightStickClick, "PAD0_RIGHTSTICK_CLICK"),
    (PadKey::LeftShoulder, "PAD0_LEFTSHOULDER"),
    (PadKey::RightShoulder, "PAD0_RIGHTSHOULDER"),
    (PadKey::DpadUp, "PAD0_DPAD_UP"),
    (PadKey::DpadDown, "PAD0_DPAD_DOWN"),
    (PadKey::DpadLeft, "PAD0_DPAD_LEFT"),
    (PadKey::DpadRight, "PAD0_DPAD_RIGHT"),
    (PadKey::LeftStickLeft, "PAD0_LEFTSTICK_LEFT"),
    (PadKey::LeftStickRight, "PAD0_LEFTSTICK_RIGHT"),
    (PadKey::LeftStickUp, "PAD0_LEFTSTICK_UP"),
    (PadKey::LeftStickDown, "PAD0_LEFTSTICK_DOWN"),
    (PadKey::RightStickLeft, "PAD0_RIGHTSTICK_LEFT"),
    (PadKey::RightStickRight, "PAD0_RIGHTSTICK_RIGHT"),
    (PadKey::RightStickUp, "PAD0_RIGHTSTICK_UP"),
    (PadKey::RightStickDown, "PAD0_RIGHTSTICK_DOWN"),
    (PadKey::LeftTrigger, "PAD0_LEFTTRIGGER"),
    (PadKey::RightTrigger, "PAD0_RIGHTTRIGGER"),
    (PadKey::Misc1, "PAD0_MISC1"),
    (PadKey::Paddle1, "PAD0_PADDLE1"),
    (PadKey::Paddle2, "PAD0_PADDLE2"),
    (PadKey::Paddle3, "PAD0_PADDLE3"),
    (PadKey::Paddle4, "PAD0_PADDLE4"),
    (PadKey::Touchpad, "PAD0_TOUCHPAD"),
];

impl PadKey {
    /// Canonical `PAD0_*` name.
    #[must_use]
    pub fn name(self) -> &'static str {
        PAD_KEY_NAMES
            .iter()
            .find(|(k, _)| *k == self)
            .map_or("PAD0_UNKNOWN", |(_, n)| *n)
    }
}

/// Canonical keyboard key names (first entry per [`KeyCode`] is the canonical name).
const KEY_NAMES: &[(&str, KeyCode)] = &[
    ("TAB", KeyCode::Tab),
    ("ENTER", KeyCode::Enter),
    ("ESCAPE", KeyCode::Escape),
    ("SPACE", KeyCode::Space),
    ("BACKSPACE", KeyCode::Backspace),
    ("UPARROW", KeyCode::ArrowUp),
    ("DOWNARROW", KeyCode::ArrowDown),
    ("LEFTARROW", KeyCode::ArrowLeft),
    ("RIGHTARROW", KeyCode::ArrowRight),
    ("ALT", KeyCode::AltLeft),
    ("RIGHTALT", KeyCode::AltRight),
    ("CTRL", KeyCode::ControlLeft),
    ("RIGHTCTRL", KeyCode::ControlRight),
    ("SHIFT", KeyCode::ShiftLeft),
    ("RIGHTSHIFT", KeyCode::ShiftRight),
    ("CAPSLOCK", KeyCode::CapsLock),
    ("F1", KeyCode::F1),
    ("F2", KeyCode::F2),
    ("F3", KeyCode::F3),
    ("F4", KeyCode::F4),
    ("F5", KeyCode::F5),
    ("F6", KeyCode::F6),
    ("F7", KeyCode::F7),
    ("F8", KeyCode::F8),
    ("F9", KeyCode::F9),
    ("F10", KeyCode::F10),
    ("F11", KeyCode::F11),
    ("F12", KeyCode::F12),
    ("F13", KeyCode::F13),
    ("F14", KeyCode::F14),
    ("F15", KeyCode::F15),
    ("INS", KeyCode::Insert),
    ("DEL", KeyCode::Delete),
    ("PGDN", KeyCode::PageDown),
    ("PGUP", KeyCode::PageUp),
    ("HOME", KeyCode::Home),
    ("END", KeyCode::End),
    ("KP_HOME", KeyCode::Numpad7),
    ("KP_UPARROW", KeyCode::Numpad8),
    ("KP_PGUP", KeyCode::Numpad9),
    ("KP_LEFTARROW", KeyCode::Numpad4),
    ("KP_5", KeyCode::Numpad5),
    ("KP_RIGHTARROW", KeyCode::Numpad6),
    ("KP_END", KeyCode::Numpad1),
    ("KP_DOWNARROW", KeyCode::Numpad2),
    ("KP_PGDN", KeyCode::Numpad3),
    ("KP_ENTER", KeyCode::NumpadEnter),
    ("KP_INS", KeyCode::Numpad0),
    ("KP_DEL", KeyCode::NumpadDecimal),
    ("KP_SLASH", KeyCode::NumpadDivide),
    ("KP_MINUS", KeyCode::NumpadSubtract),
    ("KP_PLUS", KeyCode::NumpadAdd),
    ("KP_NUMLOCK", KeyCode::NumLock),
    ("KP_STAR", KeyCode::NumpadMultiply),
    ("KP_EQUALS", KeyCode::NumpadEqual),
    ("PAUSE", KeyCode::Pause),
    ("SEMICOLON", KeyCode::Semicolon),
    ("NONUSBACKSLASH", KeyCode::IntlBackslash),
    ("WINDOWS", KeyCode::SuperLeft),
    ("RIGHTWINDOWS", KeyCode::SuperRight),
    ("MENU", KeyCode::ContextMenu),
    ("HELP", KeyCode::Help),
    ("PRINT", KeyCode::PrintScreen),
    ("SCROLLOCK", KeyCode::ScrollLock),
    ("POWER", KeyCode::Power),
    ("UNDO", KeyCode::Undo),
    // Printable keys use their (lowercase-insensitive) character.
    ("A", KeyCode::KeyA),
    ("B", KeyCode::KeyB),
    ("C", KeyCode::KeyC),
    ("D", KeyCode::KeyD),
    ("E", KeyCode::KeyE),
    ("F", KeyCode::KeyF),
    ("G", KeyCode::KeyG),
    ("H", KeyCode::KeyH),
    ("I", KeyCode::KeyI),
    ("J", KeyCode::KeyJ),
    ("K", KeyCode::KeyK),
    ("L", KeyCode::KeyL),
    ("M", KeyCode::KeyM),
    ("N", KeyCode::KeyN),
    ("O", KeyCode::KeyO),
    ("P", KeyCode::KeyP),
    ("Q", KeyCode::KeyQ),
    ("R", KeyCode::KeyR),
    ("S", KeyCode::KeyS),
    ("T", KeyCode::KeyT),
    ("U", KeyCode::KeyU),
    ("V", KeyCode::KeyV),
    ("W", KeyCode::KeyW),
    ("X", KeyCode::KeyX),
    ("Y", KeyCode::KeyY),
    ("Z", KeyCode::KeyZ),
    ("0", KeyCode::Digit0),
    ("1", KeyCode::Digit1),
    ("2", KeyCode::Digit2),
    ("3", KeyCode::Digit3),
    ("4", KeyCode::Digit4),
    ("5", KeyCode::Digit5),
    ("6", KeyCode::Digit6),
    ("7", KeyCode::Digit7),
    ("8", KeyCode::Digit8),
    ("9", KeyCode::Digit9),
    ("~", KeyCode::Backquote),
    ("-", KeyCode::Minus),
    ("=", KeyCode::Equal),
    ("[", KeyCode::BracketLeft),
    ("]", KeyCode::BracketRight),
    ("\\", KeyCode::Backslash),
    ("'", KeyCode::Quote),
    (",", KeyCode::Comma),
    (".", KeyCode::Period),
    ("/", KeyCode::Slash),
    // Punctuation positions typing another character (ET:Legacy `K_MINUS`..), distinct from
    // the key that types `-` etc. on that layout (`in_physicalKeys 0`).
    ("US_MINUS", keyboard::US_MINUS),
    ("US_EQUALS", keyboard::US_EQUALS),
    ("US_LEFTBRACKET", keyboard::US_LEFTBRACKET),
    ("US_RIGHTBRACKET", keyboard::US_RIGHTBRACKET),
    ("US_BACKSLASH", keyboard::US_BACKSLASH),
    ("US_SEMICOLON", keyboard::US_SEMICOLON),
    ("US_APOSTROPHE", keyboard::US_APOSTROPHE),
    ("US_COMMA", keyboard::US_COMMA),
    ("US_PERIOD", keyboard::US_PERIOD),
    ("US_SLASH", keyboard::US_SLASH),
];

/// Extra parse-only aliases (old ETGold names, vanilla spellings and `US_*` positions).
const KEY_ALIASES: &[(&str, KeyCode)] = &[
    ("RETURN", KeyCode::Enter),
    ("ESC", KeyCode::Escape),
    ("LSHIFT", KeyCode::ShiftLeft),
    ("LEFTSHIFT", KeyCode::ShiftLeft),
    ("RSHIFT", KeyCode::ShiftRight),
    ("LCTRL", KeyCode::ControlLeft),
    ("LEFTCTRL", KeyCode::ControlLeft),
    ("RCTRL", KeyCode::ControlRight),
    ("LALT", KeyCode::AltLeft),
    ("LEFTALT", KeyCode::AltLeft),
    ("RALT", KeyCode::AltRight),
    ("DELETE", KeyCode::Delete),
    ("INSERT", KeyCode::Insert),
    ("PAGEUP", KeyCode::PageUp),
    ("PAGEDOWN", KeyCode::PageDown),
    ("UP", KeyCode::ArrowUp),
    ("DOWN", KeyCode::ArrowDown),
    ("LEFT", KeyCode::ArrowLeft),
    ("RIGHT", KeyCode::ArrowRight),
    ("`", KeyCode::Backquote),
    ("TILDE", KeyCode::Backquote),
    ("BACKQUOTE", KeyCode::Backquote),
    ("CONSOLE", KeyCode::Backquote),
    (";", KeyCode::Semicolon),
    ("COMMAND", KeyCode::SuperLeft),
    ("KP_0", KeyCode::Numpad0),
    ("KP_1", KeyCode::Numpad1),
    ("KP_2", KeyCode::Numpad2),
    ("KP_3", KeyCode::Numpad3),
    ("KP_4", KeyCode::Numpad4),
    ("KP_6", KeyCode::Numpad6),
    ("KP_7", KeyCode::Numpad7),
    ("KP_8", KeyCode::Numpad8),
    ("KP_9", KeyCode::Numpad9),
    ("KP_MULTIPLY", KeyCode::NumpadMultiply),
    ("KP_DIVIDE", KeyCode::NumpadDivide),
    ("KP_DECIMAL", KeyCode::NumpadDecimal),
    ("US_0", KeyCode::Digit0),
    ("US_1", KeyCode::Digit1),
    ("US_2", KeyCode::Digit2),
    ("US_3", KeyCode::Digit3),
    ("US_4", KeyCode::Digit4),
    ("US_5", KeyCode::Digit5),
    ("US_6", KeyCode::Digit6),
    ("US_7", KeyCode::Digit7),
    ("US_8", KeyCode::Digit8),
    ("US_9", KeyCode::Digit9),
    ("US_GRAVE", KeyCode::Backquote),
];

/// Named mouse buttons; `MOUSE6`.. are [`MOUSE_EXTRA_NAMES`].
const MOUSE_NAMES: &[(&str, MouseButton)] = &[
    ("MOUSE1", MouseButton::Left),
    ("MOUSE2", MouseButton::Right),
    ("MOUSE3", MouseButton::Middle),
    ("MOUSE4", MouseButton::Back),
    ("MOUSE5", MouseButton::Forward),
];

/// Names for extra mouse buttons beyond the five standard ones.
const MOUSE_EXTRA_NAMES: &[&str] = &[
    "MOUSE6", "MOUSE7", "MOUSE8", "MOUSE9", "MOUSE10", "MOUSE11", "MOUSE12", "MOUSE13", "MOUSE14",
    "MOUSE15", "MOUSE16",
];

/// winit `MouseButton::Other` id of the first extra button on this platform when parsing
/// `MOUSE6` (X11 reports raw button numbers from 10, macOS NSEvent button numbers from 5).
const MOUSE_EXTRA_BASE: u16 = if cfg!(target_os = "macos") { 5 } else { 10 };
/// Wayland reports raw evdev codes; `BTN_TASK` (0x117) is the first unnamed extra button.
const EVDEV_BTN_TASK: u16 = 0x117;

/// Zero-based extra-button index for a winit `MouseButton::Other` id on any backend.
fn mouse_extra_index(id: u16) -> Option<usize> {
    let index = if id >= EVDEV_BTN_TASK {
        id - EVDEV_BTN_TASK
    } else {
        id.checked_sub(MOUSE_EXTRA_BASE)?
    };
    let index = usize::from(index);
    (index < MOUSE_EXTRA_NAMES.len()).then_some(index)
}

impl InputKey {
    /// Parses a canonical Quake / W:ET / ET:Legacy key name (case-insensitive).
    #[must_use]
    pub fn from_quake_name(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let upper = trimmed.to_ascii_uppercase();
        let upper = upper.as_str();

        if let Some((_, code)) = KEY_NAMES
            .iter()
            .chain(KEY_ALIASES)
            .find(|(n, _)| *n == upper)
        {
            return Some(Self::Key(*code));
        }
        if let Some((_, btn)) = MOUSE_NAMES.iter().find(|(n, _)| *n == upper) {
            return Some(Self::Mouse(*btn));
        }
        if let Some(index) = MOUSE_EXTRA_NAMES.iter().position(|n| *n == upper) {
            return Some(Self::Mouse(MouseButton::Other(
                MOUSE_EXTRA_BASE + index as u16,
            )));
        }
        if let Some((pad, _)) = PAD_KEY_NAMES.iter().find(|(_, n)| *n == upper) {
            return Some(Self::Pad(*pad));
        }
        match upper {
            "MWHEELUP" => Some(Self::WheelUp),
            "MWHEELDOWN" => Some(Self::WheelDown),
            _ => None,
        }
    }

    /// Converts this [`InputKey`] to its canonical Quake / W:ET key name.
    #[must_use]
    pub fn to_quake_name(self) -> &'static str {
        match self {
            Self::Mouse(MouseButton::Other(id)) => {
                mouse_extra_index(id).map_or("MOUSE_OTHER", |i| MOUSE_EXTRA_NAMES[i])
            }
            Self::Mouse(btn) => MOUSE_NAMES
                .iter()
                .find(|(_, b)| *b == btn)
                .map_or("MOUSE_OTHER", |(n, _)| *n),
            Self::WheelUp => "MWHEELUP",
            Self::WheelDown => "MWHEELDOWN",
            Self::Pad(pad) => pad.name(),
            Self::Key(code) => KEY_NAMES
                .iter()
                .find(|(_, c)| *c == code)
                .map_or("UNKNOWN", |(n, _)| *n),
        }
    }

    /// Normalizes backend-specific ids so equal key names compare equal (extra mouse
    /// buttons arrive as different `MouseButton::Other` ids on X11 and Wayland).
    #[must_use]
    pub fn canonical(self) -> Self {
        match self {
            Self::Mouse(MouseButton::Other(_)) => {
                Self::from_quake_name(self.to_quake_name()).unwrap_or(self)
            }
            other => other,
        }
    }

    /// Every canonical bindable key name (for `bind` completion and key listings).
    pub fn all_names() -> impl Iterator<Item = &'static str> {
        KEY_NAMES
            .iter()
            .map(|(n, _)| *n)
            .chain(MOUSE_NAMES.iter().map(|(n, _)| *n))
            .chain(MOUSE_EXTRA_NAMES.iter().copied())
            .chain(["MWHEELUP", "MWHEELDOWN"])
            .chain(PAD_KEY_NAMES.iter().map(|(_, n)| *n))
    }
}

/// `bind` / `unbind` argument completion over canonical key names (case-insensitive prefix).
#[must_use]
pub fn complete_key_name(partial: &str) -> Vec<String> {
    let upper = partial.to_ascii_uppercase();
    let mut out: Vec<String> = InputKey::all_names()
        .filter(|n| n.starts_with(upper.as_str()))
        .map(str::to_owned)
        .collect();
    out.sort();
    out
}

/// Rebuilds the command of `bind <key> <args..>` from its tokens (`Key_Bind_f`).
///
/// A single argument is the binding verbatim, so `bind w "+forward; +sprint"` stays a compound
/// bind. With several arguments, those that need it are re-quoted so `bind k say "a; b"` binds
/// one `say` command instead of `say a` followed by `b`.
#[must_use]
pub fn join_bind_command(args: &[String]) -> String {
    let Some((head, rest)) = args.split_first() else {
        return String::new();
    };
    let mut out = head.clone();
    for arg in rest {
        out.push(' ');
        if needs_quotes(arg) {
            out.push('"');
            out.push_str(arg);
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    out
}

/// Whether a token must be quoted to survive `Cbuf` splitting and `Cmd_TokenizeString`.
fn needs_quotes(token: &str) -> bool {
    token.is_empty()
        || token.bytes().any(|b| b <= b' ' || b == b';')
        || token.contains("//")
        || token.contains("/*")
}

/// The command argument of a `.cfg` `bind` line. It is quoted as one argument like
/// `Key_WriteBindings`, unless it holds quotes itself (`Cmd_TokenizeString` cannot nest them):
/// a single command is then written as bare arguments, which [`join_bind_command`] re-quotes on
/// load, and anything else has its quotes turned into `'` so the file never breaks. Line breaks
/// end a command anyway and become `;`.
fn cfg_bind_argument(cmd: &str) -> String {
    let cmd = cmd.replace(['\r', '\n'], ";");
    if !cmd.contains('"') {
        return format!("\"{cmd}\"");
    }
    if split_command_text(&cmd).len() <= 1 {
        return cmd;
    }
    format!("\"{}\"", cmd.replace('"', "'"))
}

/// Keyboard layout preset, chosen in the first-run wizard or the Controls settings page.
///
/// Both presets share the stock W:ET layout; [`Self::bind_overrides`] lists the keys that differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlScheme {
    /// Modern-shooter muscle memory: CTRL crouches, X goes prone, M holds the map.
    #[default]
    Modern,
    /// The original W:ET `etmain/default.cfg` layout.
    Classic,
}

impl ControlScheme {
    /// Both presets, in display order.
    pub const ALL: [Self; 2] = [Self::Modern, Self::Classic];

    /// Display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Modern => "Modern",
            Self::Classic => "Classic",
        }
    }

    /// One-line summary of the keys this preset sets.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Modern => "CTRL / C crouch, X prone, M map, N multiview, Right CTRL top shots",
            Self::Classic => "Original W:ET keys: C crouch, X prone, G map, CTRL top shots",
        }
    }

    /// `(Quake key name, command)` binds this preset applies on top of the stock W:ET layout.
    #[must_use]
    pub const fn bind_overrides(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Modern => &[
                ("CTRL", "+movedown"),
                ("c", "+movedown"),
                ("x", "+prone"),
                ("m", "+mapexpand"),
                ("g", "+mapexpand"),
                // Displaced from CTRL / M by the binds above.
                ("RIGHTCTRL", "+topshots"),
                ("n", "mvactivate"),
            ],
            Self::Classic => &[
                ("c", "+movedown"),
                ("x", "+prone"),
                ("g", "+mapexpand"),
                ("CTRL", "+topshots"),
                ("m", "mvactivate"),
            ],
        }
    }

    /// [`Self::bind_overrides`] as `bind` lines for a config file.
    #[must_use]
    pub fn bind_cfg_lines(self) -> String {
        self.bind_overrides()
            .iter()
            .map(|(key, cmd)| format!("bind {key} {}\n", cfg_bind_argument(cmd)))
            .collect()
    }
}

/// Maps physical inputs ([`InputKey`]) to arbitrary Quake / W:ET command strings.
#[derive(Resource, Debug, Clone)]
pub struct KeyBindTable {
    binds: HashMap<InputKey, String>,
    generation: u64,
}

impl PartialEq for KeyBindTable {
    fn eq(&self, other: &Self) -> bool {
        self.binds == other.binds
    }
}

impl Eq for KeyBindTable {}

impl Default for KeyBindTable {
    fn default() -> Self {
        Self::default_et()
    }
}

impl KeyBindTable {
    /// Creates an empty keybind table with no bindings.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            binds: HashMap::new(),
            generation: 0,
        }
    }

    /// Monotonic counter incremented whenever a binding is added, changed, or removed.
    #[must_use]
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// Creates the canonical Wolfenstein: Enemy Territory default keybind layout.
    #[must_use]
    pub fn default_et() -> Self {
        let mut table = Self::empty();

        // Movement & stance
        table.bind(InputKey::Key(KeyCode::KeyW), "+forward");
        table.bind(InputKey::Key(KeyCode::KeyS), "+back");
        table.bind(InputKey::Key(KeyCode::KeyA), "+moveleft");
        table.bind(InputKey::Key(KeyCode::KeyD), "+moveright");
        table.bind(InputKey::Key(KeyCode::Space), "+moveup");
        table.bind(InputKey::Key(KeyCode::KeyC), "+movedown");
        // ETGold keeps CTRL as a second crouch key (stock `default.cfg` binds it to
        // `+topshots`, which moves to RIGHTCTRL).
        table.bind(InputKey::Key(KeyCode::ControlLeft), "+movedown");
        table.bind(InputKey::Key(KeyCode::KeyX), "+prone");
        table.bind(InputKey::Key(KeyCode::ShiftLeft), "+sprint");
        table.bind(InputKey::Key(KeyCode::CapsLock), "+speed");
        table.bind(InputKey::Key(KeyCode::KeyQ), "+leanleft");
        table.bind(InputKey::Key(KeyCode::KeyE), "+leanright");

        // Combat & interaction
        table.bind(InputKey::Mouse(MouseButton::Left), "+attack");
        table.bind(InputKey::Mouse(MouseButton::Right), "weapalt");
        table.bind(InputKey::Mouse(MouseButton::Middle), "+zoom");
        table.bind(InputKey::Key(KeyCode::KeyR), "+reload");
        table.bind(InputKey::Key(KeyCode::KeyF), "+activate");
        table.bind(InputKey::Key(KeyCode::KeyB), "+zoom");

        // Weapon banks 1-10 (`0` = bank 10), scope zoom & wheel cycling
        table.bind(InputKey::Key(KeyCode::Digit1), "weaponbank 1");
        table.bind(InputKey::Key(KeyCode::Digit2), "weaponbank 2");
        table.bind(InputKey::Key(KeyCode::Digit3), "weaponbank 3");
        table.bind(InputKey::Key(KeyCode::Digit4), "weaponbank 4");
        table.bind(InputKey::Key(KeyCode::Digit5), "weaponbank 5");
        table.bind(InputKey::Key(KeyCode::Digit6), "weaponbank 6");
        table.bind(InputKey::Key(KeyCode::Digit7), "weaponbank 7");
        table.bind(InputKey::Key(KeyCode::Digit8), "weaponbank 8");
        table.bind(InputKey::Key(KeyCode::Digit9), "weaponbank 9");
        table.bind(InputKey::Key(KeyCode::Digit0), "weaponbank 10");
        table.bind(InputKey::Key(KeyCode::Equal), "zoomin");
        table.bind(InputKey::Key(KeyCode::Minus), "zoomout");
        table.bind(InputKey::WheelUp, "weapprev");
        table.bind(InputKey::WheelDown, "weapnext");

        // Tactical UI, communication, voting & console (`etmain/default.cfg`)
        table.bind(InputKey::Key(KeyCode::KeyL), "OpenLimboMenu");
        table.bind(InputKey::Key(KeyCode::Tab), "+scores");
        table.bind(InputKey::Key(KeyCode::KeyV), "mp_quickmessage");
        table.bind(InputKey::Key(KeyCode::KeyT), "messagemode");
        table.bind(InputKey::Key(KeyCode::KeyY), "messagemode2");
        table.bind(InputKey::Key(KeyCode::KeyU), "messagemode3");
        table.bind(InputKey::Key(KeyCode::KeyG), "+mapexpand");
        table.bind(InputKey::Key(KeyCode::Comma), "mapzoomout");
        table.bind(InputKey::Key(KeyCode::Period), "mapzoomin");
        table.bind(InputKey::Key(KeyCode::AltLeft), "+stats");
        table.bind(InputKey::Key(KeyCode::ControlRight), "+topshots");
        table.bind(InputKey::Key(KeyCode::KeyO), "+objectives");
        table.bind(InputKey::Key(KeyCode::KeyZ), "mp_fireteammsg");
        table.bind(InputKey::Key(KeyCode::KeyK), "mp_fireteamadmin");
        table.bind(InputKey::Key(KeyCode::KeyP), "classmenu");
        table.bind(InputKey::Key(KeyCode::KeyJ), "teammenu");
        table.bind(InputKey::Key(KeyCode::KeyH), "dropobj");
        table.bind(InputKey::Key(KeyCode::F1), "vote yes");
        table.bind(InputKey::Key(KeyCode::F2), "vote no");
        table.bind(InputKey::Key(KeyCode::F3), "ready");
        table.bind(InputKey::Key(KeyCode::F4), "notready");
        table.bind(InputKey::Key(KeyCode::Backquote), "toggleconsole");

        // Out-of-the-box Standard FPS controller bindings (`PAD0_*`).
        super::controller::apply_controller_button_preset(
            &mut table,
            super::controller::ControllerButtonPreset::StandardFps,
        );

        table
    }

    /// [`Self::default_et`] with `scheme`'s keys applied.
    #[must_use]
    pub fn default_for(scheme: ControlScheme) -> Self {
        let mut table = Self::default_et();
        table.apply_control_scheme(scheme);
        table
    }

    /// Rebinds the keys `scheme` sets, and drops other keys left bound to a command that only
    /// the other preset uses (Modern's `n` multiview / Right CTRL top shots), so switching back
    /// and forth never leaves stale duplicates.
    pub fn apply_control_scheme(&mut self, scheme: ControlScheme) {
        for other in ControlScheme::ALL.into_iter().filter(|s| *s != scheme) {
            for (key, cmd) in other.bind_overrides() {
                let ours = scheme
                    .bind_overrides()
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case(key));
                if !ours && self.get_by_name(key) == Some(cmd) {
                    self.unbind_name(key);
                }
            }
        }
        for (key, cmd) in scheme.bind_overrides() {
            self.bind_name(key, *cmd);
        }
    }

    /// Removes all gamepad (`PAD0_*`) bindings while keeping keyboard & mouse bindings intact.
    pub fn unbind_pad_keys(&mut self) {
        let before = self.binds.len();
        self.binds.retain(|k, _| !matches!(k, InputKey::Pad(_)));
        if self.binds.len() != before {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Binds an [`InputKey`] to a Quake command string.
    pub fn bind(&mut self, key: InputKey, command: impl Into<String>) {
        let key = key.canonical();
        let cmd = command.into();
        if cmd.trim().is_empty() {
            if self.binds.remove(&key).is_some() {
                self.generation = self.generation.wrapping_add(1);
            }
        } else if self.binds.get(&key) != Some(&cmd) {
            self.binds.insert(key, cmd);
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Binds a Quake key name (e.g. `"MOUSE1"`, `"SPACE"`, `"w"`) to a command string.
    ///
    /// Returns `true` if the key name was recognized.
    pub fn bind_name(&mut self, quake_name: &str, command: impl Into<String>) -> bool {
        let Some(key) = InputKey::from_quake_name(quake_name) else {
            return false;
        };
        self.bind(key, command);
        true
    }

    /// Removes the binding for `key`, returning the previous command if any.
    pub fn unbind(&mut self, key: InputKey) -> Option<String> {
        let removed = self.binds.remove(&key.canonical());
        if removed.is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
        removed
    }

    /// Removes the binding for a Quake key name, returning the previous command if any.
    pub fn unbind_name(&mut self, quake_name: &str) -> Option<String> {
        let key = InputKey::from_quake_name(quake_name)?;
        self.unbind(key)
    }

    /// Removes all keybindings (`unbindall`).
    pub fn unbind_all(&mut self) {
        if !self.binds.is_empty() {
            self.binds.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Returns the command bound to `key`, if any.
    #[must_use]
    pub fn get(&self, key: InputKey) -> Option<&str> {
        self.binds.get(&key.canonical()).map(String::as_str)
    }

    /// Returns the command bound to a Quake key name, if any.
    #[must_use]
    pub fn get_by_name(&self, quake_name: &str) -> Option<&str> {
        let key = InputKey::from_quake_name(quake_name)?;
        self.get(key)
    }

    /// Returns the number of active bindings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.binds.len()
    }

    /// Returns `true` if no keys are bound.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.binds.is_empty()
    }

    /// Iterates over all active bindings in arbitrary order without allocating.
    pub fn iter(&self) -> impl Iterator<Item = (InputKey, &str)> {
        self.binds.iter().map(|(&k, v)| (k, v.as_str()))
    }

    /// Returns all bindings sorted deterministically by canonical Quake key name.
    #[must_use]
    pub fn sorted_entries(&self) -> Vec<(InputKey, &str)> {
        let mut entries: Vec<(InputKey, &str)> =
            self.binds.iter().map(|(&k, v)| (k, v.as_str())).collect();
        entries.sort_by_key(|(k, _)| k.to_quake_name());
        entries
    }

    /// Finds the first key currently bound to `command` (ASCII case-insensitive), preferring
    /// keyboard/mouse bindings over gamepad bindings when both exist.
    #[must_use]
    pub fn key_for_command(&self, command: &str) -> Option<InputKey> {
        let mut best_kb: Option<(InputKey, &'static str)> = None;
        let mut best_pad: Option<(InputKey, &'static str)> = None;
        for (&key, cmd) in &self.binds {
            if !cmd.eq_ignore_ascii_case(command) {
                continue;
            }
            let name = key.to_quake_name();
            let slot = if matches!(key, InputKey::Pad(_)) {
                &mut best_pad
            } else {
                &mut best_kb
            };
            if slot.is_none_or(|(_, best_name)| name < best_name) {
                *slot = Some((key, name));
            }
        }
        best_kb.or(best_pad).map(|(k, _)| k)
    }

    /// `Key_WriteBindings`: `unbindall` followed by a `bind <KEY> "<command>"` line per binding
    /// (see [`cfg_bind_argument`]), so executing the text reproduces exactly this table.
    #[must_use]
    pub fn write_bindings(&self) -> String {
        let mut out = String::from("unbindall\n");
        for (key, cmd) in self.sorted_entries() {
            out.push_str("bind ");
            out.push_str(key.to_quake_name());
            out.push(' ');
            out.push_str(&cfg_bind_argument(cmd));
            out.push('\n');
        }
        out
    }

    /// `Key_Bindlist_f` output lines: `<key padded to 15> "<command>"`.
    #[must_use]
    pub fn bindlist_lines(&self) -> Vec<String> {
        self.sorted_entries()
            .into_iter()
            .map(|(key, cmd)| format!("{:<15} \"{cmd}\"", key.to_quake_name()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quake_key_name_parsing_and_roundtrip() {
        let cases = [
            ("MOUSE1", InputKey::Mouse(MouseButton::Left), "MOUSE1"),
            ("mouse2", InputKey::Mouse(MouseButton::Right), "MOUSE2"),
            ("MOUSE3", InputKey::Mouse(MouseButton::Middle), "MOUSE3"),
            ("SPACE", InputKey::Key(KeyCode::Space), "SPACE"),
            ("SHIFT", InputKey::Key(KeyCode::ShiftLeft), "SHIFT"),
            ("CTRL", InputKey::Key(KeyCode::ControlLeft), "CTRL"),
            ("TAB", InputKey::Key(KeyCode::Tab), "TAB"),
            ("~", InputKey::Key(KeyCode::Backquote), "~"),
            ("`", InputKey::Key(KeyCode::Backquote), "~"),
            ("w", InputKey::Key(KeyCode::KeyW), "W"),
            ("Z", InputKey::Key(KeyCode::KeyZ), "Z"),
            ("f1", InputKey::Key(KeyCode::F1), "F1"),
            ("F12", InputKey::Key(KeyCode::F12), "F12"),
            ("MWHEELUP", InputKey::WheelUp, "MWHEELUP"),
            ("MWHEELDOWN", InputKey::WheelDown, "MWHEELDOWN"),
        ];

        for (raw, expected, canonical) in cases {
            let parsed = InputKey::from_quake_name(raw);
            assert_eq!(parsed, Some(expected), "failed to parse {raw}");
            assert_eq!(expected.to_quake_name(), canonical);
            assert_eq!(InputKey::from_quake_name(canonical), Some(expected));
        }

        assert_eq!(InputKey::from_quake_name(""), None);
        assert_eq!(InputKey::from_quake_name("NONEXISTENT_KEY"), None);

        // Legacy aliases still parse; ET:Legacy right-hand names are canonical.
        assert_eq!(
            InputKey::from_quake_name("RSHIFT"),
            Some(InputKey::Key(KeyCode::ShiftRight))
        );
        assert_eq!(
            InputKey::Key(KeyCode::ShiftRight).to_quake_name(),
            "RIGHTSHIFT"
        );
        assert_eq!(
            InputKey::from_quake_name("kp_numlock"),
            Some(InputKey::Key(KeyCode::NumLock))
        );
        assert_eq!(
            InputKey::from_quake_name("US_SLASH"),
            Some(InputKey::Key(keyboard::US_SLASH))
        );
        assert_ne!(
            InputKey::from_quake_name("US_SLASH"),
            InputKey::from_quake_name("/")
        );
        assert_eq!(
            InputKey::from_quake_name("US_1"),
            Some(InputKey::Key(KeyCode::Digit1))
        );
        assert_eq!(InputKey::Key(KeyCode::F13).to_quake_name(), "F13");
        // Every canonical name round-trips.
        for name in InputKey::all_names() {
            let key = InputKey::from_quake_name(name).expect(name);
            assert_eq!(key.to_quake_name(), name);
        }
    }

    #[test]
    fn pad_key_names_match_et_legacy_table() {
        assert_eq!(PAD_KEY_NAMES.len(), 31);
        assert_eq!(
            InputKey::from_quake_name("pad0_a"),
            Some(InputKey::Pad(PadKey::A))
        );
        assert_eq!(PadKey::LeftStickUp.name(), "PAD0_LEFTSTICK_UP");
        assert_eq!(PadKey::RightTrigger.name(), "PAD0_RIGHTTRIGGER");
        assert_eq!(PadKey::Touchpad.name(), "PAD0_TOUCHPAD");
        let mut table = KeyBindTable::empty();
        assert!(table.bind_name("PAD0_A", "+moveup"));
        assert_eq!(table.get(InputKey::Pad(PadKey::A)), Some("+moveup"));
        assert!(table.write_bindings().contains("bind PAD0_A \"+moveup\""));
    }

    #[test]
    fn extra_mouse_buttons_bind_across_backends() {
        let mouse6 = InputKey::from_quake_name("MOUSE6").unwrap();
        assert_eq!(mouse6.to_quake_name(), "MOUSE6");
        // X11 raw button 10 / Wayland BTN_TASK both name MOUSE6 and hit the same bind.
        let x11 = InputKey::Mouse(MouseButton::Other(MOUSE_EXTRA_BASE));
        let wayland = InputKey::Mouse(MouseButton::Other(EVDEV_BTN_TASK));
        assert_eq!(x11.to_quake_name(), "MOUSE6");
        assert_eq!(wayland.to_quake_name(), "MOUSE6");
        let mut table = KeyBindTable::empty();
        table.bind(wayland, "+attack2");
        assert_eq!(table.get(x11), Some("+attack2"));
        assert_eq!(table.get_by_name("mouse6"), Some("+attack2"));
        assert_eq!(
            InputKey::Mouse(MouseButton::Other(MOUSE_EXTRA_BASE + 2)).to_quake_name(),
            "MOUSE8"
        );
    }

    #[test]
    fn key_name_completion() {
        let found = complete_key_name("pad0_left");
        assert!(found.contains(&"PAD0_LEFTSTICK_UP".to_owned()));
        assert!(found.contains(&"PAD0_LEFTTRIGGER".to_owned()));
        assert!(complete_key_name("mouse1").contains(&"MOUSE1".to_owned()));
        assert!(complete_key_name("mouse1").contains(&"MOUSE16".to_owned()));
    }

    #[test]
    fn control_schemes_switch_cleanly() {
        let modern = KeyBindTable::default_for(ControlScheme::Modern);
        assert_eq!(modern.get_by_name("CTRL"), Some("+movedown"));
        assert_eq!(modern.get_by_name("c"), Some("+movedown"));
        assert_eq!(modern.get_by_name("x"), Some("+prone"));
        assert_eq!(modern.get_by_name("m"), Some("+mapexpand"));
        assert_eq!(modern.get_by_name("n"), Some("mvactivate"));
        assert_eq!(modern.get_by_name("RIGHTCTRL"), Some("+topshots"));

        let mut classic = modern.clone();
        classic.apply_control_scheme(ControlScheme::Classic);
        assert_eq!(classic.get_by_name("CTRL"), Some("+topshots"));
        assert_eq!(classic.get_by_name("m"), Some("mvactivate"));
        assert_eq!(classic.get_by_name("g"), Some("+mapexpand"));
        assert_eq!(classic.get_by_name("n"), None);
        assert_eq!(classic.get_by_name("RIGHTCTRL"), None);

        classic.apply_control_scheme(ControlScheme::Modern);
        assert_eq!(classic, modern);

        // Every override round-trips through the `bind` lines written into a new profile.
        let mut from_cfg = KeyBindTable::empty();
        for line in ControlScheme::Modern.bind_cfg_lines().lines() {
            let parts: Vec<_> = line.splitn(3, ' ').collect();
            assert_eq!(parts[0], "bind");
            assert!(from_cfg.bind_name(parts[1], parts[2].trim_matches('"')));
        }
        for (key, cmd) in ControlScheme::Modern.bind_overrides() {
            assert_eq!(from_cfg.get_by_name(key), Some(*cmd), "{key}");
        }
    }

    #[test]
    fn default_et_binds_cover_core_muscle_memory() {
        let table = KeyBindTable::default_et();
        // Stock `etmain/default.cfg` extras (#265).
        for (key, command) in [
            ("8", "weaponbank 8"),
            ("9", "weaponbank 9"),
            ("0", "weaponbank 10"),
            ("=", "zoomin"),
            ("-", "zoomout"),
            (",", "mapzoomout"),
            (".", "mapzoomin"),
            ("ALT", "+stats"),
            ("CAPSLOCK", "+speed"),
            ("RIGHTCTRL", "+topshots"),
            ("o", "+objectives"),
            ("z", "mp_fireteammsg"),
            ("k", "mp_fireteamadmin"),
            ("F4", "notready"),
        ] {
            assert_eq!(table.get_by_name(key), Some(command), "{key}");
        }
        assert_eq!(table.get_by_name("w"), Some("+forward"));
        assert_eq!(table.get_by_name("s"), Some("+back"));
        assert_eq!(table.get_by_name("a"), Some("+moveleft"));
        assert_eq!(table.get_by_name("d"), Some("+moveright"));
        assert_eq!(table.get_by_name("SPACE"), Some("+moveup"));
        assert_eq!(table.get_by_name("c"), Some("+movedown"));
        assert_eq!(table.get_by_name("CTRL"), Some("+movedown"));
        assert_eq!(table.get_by_name("x"), Some("+prone"));
        assert_eq!(table.get_by_name("SHIFT"), Some("+sprint"));
        assert_eq!(table.get_by_name("q"), Some("+leanleft"));
        assert_eq!(table.get_by_name("e"), Some("+leanright"));
        assert_eq!(table.get_by_name("r"), Some("+reload"));
        assert_eq!(table.get_by_name("f"), Some("+activate"));
        assert_eq!(table.get_by_name("l"), Some("OpenLimboMenu"));
        assert_eq!(table.get_by_name("TAB"), Some("+scores"));
        assert_eq!(table.get_by_name("v"), Some("mp_quickmessage"));
        assert_eq!(table.get_by_name("F1"), Some("vote yes"));
        assert_eq!(table.get_by_name("F2"), Some("vote no"));
        assert_eq!(table.get_by_name("~"), Some("toggleconsole"));
        for bank in 1..=7 {
            let key = bank.to_string();
            let expected = format!("weaponbank {bank}");
            assert_eq!(table.get_by_name(&key), Some(expected.as_str()));
        }
    }

    #[test]
    fn bind_unbind_and_export_cfg() {
        let mut table = KeyBindTable::empty();
        assert!(table.bind_name("MOUSE1", "+attack"));
        assert!(table.bind_name("k", "kill"));
        assert!(!table.bind_name("NOT_A_KEY", "say hi"));
        assert_eq!(table.len(), 2);

        let cfg = table.write_bindings();
        assert!(cfg.contains("bind K \"kill\""));
        assert!(cfg.contains("bind MOUSE1 \"+attack\""));

        assert!(
            table
                .write_bindings()
                .starts_with("unbindall\nbind K \"kill\"\n")
        );
        assert_eq!(table.bindlist_lines()[0], "K               \"kill\"");

        assert_eq!(table.unbind_name("k"), Some("kill".to_owned()));
        assert_eq!(table.len(), 1);
        table.unbind_all();
        assert!(table.is_empty());
    }

    /// Runs `.cfg` text through `Cbuf` splitting + `Cmd_TokenizeString` + `bind` like `exec`.
    fn exec_binds(cfg: &str, table: &mut KeyBindTable) {
        for line in split_command_text(cfg) {
            let args = etgold_cvar::CmdArgs::tokenize(line);
            if args.argv(0).eq_ignore_ascii_case("bind") && args.argc() >= 3 {
                assert!(table.bind_name(args.argv(1), join_bind_command(&args.tokens()[2..])));
            }
        }
    }

    #[test]
    fn bind_command_and_export_round_trip_quotes() {
        let console = |line: &str| {
            let args = etgold_cvar::CmdArgs::tokenize(line);
            join_bind_command(&args.tokens()[2..])
        };
        // `bind k say "hello; world"` keeps its quoted `;` inside one `say`.
        let say = console(r#"bind k say "hello; world""#);
        assert_eq!(say, r#"say "hello; world""#);
        assert_eq!(split_command_text(&say), vec![say.as_str()]);
        // A single quoted argument is still a compound bind.
        assert_eq!(
            console(r#"bind w "+forward; +sprint""#),
            "+forward; +sprint"
        );
        assert_eq!(console("bind x weaponbank 3"), "weaponbank 3");

        let mut table = KeyBindTable::empty();
        table.bind_name("k", say.clone());
        table.bind_name("w", "+forward; +sprint");
        table.bind_name("n", "echo a\necho b");
        table.bind_name("m", r#"say "a;b"; echo hi"#);
        let cfg = table.write_bindings();
        assert!(cfg.contains("bind K say \"hello; world\"\n"), "{cfg}");
        assert!(cfg.contains("bind W \"+forward; +sprint\"\n"), "{cfg}");
        assert!(cfg.contains("bind N \"echo a;echo b\"\n"), "{cfg}");
        assert!(cfg.contains("bind M \"say 'a;b'; echo hi\"\n"), "{cfg}");
        assert_eq!(cfg.lines().count(), 5, "no line breaks leak: {cfg}");

        let mut reloaded = KeyBindTable::empty();
        exec_binds(&cfg, &mut reloaded);
        assert_eq!(reloaded.len(), 4);
        assert_eq!(reloaded.get_by_name("k"), Some(say.as_str()));
        assert_eq!(reloaded.get_by_name("w"), Some("+forward; +sprint"));
        assert_eq!(reloaded.get_by_name("n"), Some("echo a;echo b"));
        assert_eq!(reloaded.get_by_name("m"), Some("say 'a;b'; echo hi"));
        // A second save is byte-identical.
        assert_eq!(reloaded.write_bindings(), cfg);
    }
}
