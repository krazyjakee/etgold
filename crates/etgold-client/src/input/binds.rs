//! Quake / Wolfenstein: Enemy Territory keybind table and key-name conversion.

use std::collections::HashMap;

use bevy::prelude::{KeyCode, MouseButton, Resource};

/// A bindable physical input key, mouse button, or scroll wheel direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputKey {
    /// Physical keyboard key.
    Key(KeyCode),
    /// Mouse button (`MOUSE1`..`MOUSE5`).
    Mouse(MouseButton),
    /// Mouse scroll wheel up (`MWHEELUP`).
    WheelUp,
    /// Mouse scroll wheel down (`MWHEELDOWN`).
    WheelDown,
}

impl InputKey {
    /// Parses a canonical Quake / W:ET key name (case-insensitive) into an [`InputKey`].
    #[must_use]
    pub fn from_quake_name(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Single-character punctuation aliases first.
        match trimmed {
            "~" | "`" => return Some(Self::Key(KeyCode::Backquote)),
            "-" => return Some(Self::Key(KeyCode::Minus)),
            "=" => return Some(Self::Key(KeyCode::Equal)),
            "[" => return Some(Self::Key(KeyCode::BracketLeft)),
            "]" => return Some(Self::Key(KeyCode::BracketRight)),
            "\\" => return Some(Self::Key(KeyCode::Backslash)),
            ";" => return Some(Self::Key(KeyCode::Semicolon)),
            "'" => return Some(Self::Key(KeyCode::Quote)),
            "," => return Some(Self::Key(KeyCode::Comma)),
            "." => return Some(Self::Key(KeyCode::Period)),
            "/" => return Some(Self::Key(KeyCode::Slash)),
            _ => {}
        }

        let upper = trimmed.to_ascii_uppercase();
        let key = match upper.as_str() {
            // Mouse buttons & wheel
            "MOUSE1" => Self::Mouse(MouseButton::Left),
            "MOUSE2" => Self::Mouse(MouseButton::Right),
            "MOUSE3" => Self::Mouse(MouseButton::Middle),
            "MOUSE4" => Self::Mouse(MouseButton::Back),
            "MOUSE5" => Self::Mouse(MouseButton::Forward),
            "MWHEELUP" => Self::WheelUp,
            "MWHEELDOWN" => Self::WheelDown,

            // Letters A-Z
            "A" => Self::Key(KeyCode::KeyA),
            "B" => Self::Key(KeyCode::KeyB),
            "C" => Self::Key(KeyCode::KeyC),
            "D" => Self::Key(KeyCode::KeyD),
            "E" => Self::Key(KeyCode::KeyE),
            "F" => Self::Key(KeyCode::KeyF),
            "G" => Self::Key(KeyCode::KeyG),
            "H" => Self::Key(KeyCode::KeyH),
            "I" => Self::Key(KeyCode::KeyI),
            "J" => Self::Key(KeyCode::KeyJ),
            "K" => Self::Key(KeyCode::KeyK),
            "L" => Self::Key(KeyCode::KeyL),
            "M" => Self::Key(KeyCode::KeyM),
            "N" => Self::Key(KeyCode::KeyN),
            "O" => Self::Key(KeyCode::KeyO),
            "P" => Self::Key(KeyCode::KeyP),
            "Q" => Self::Key(KeyCode::KeyQ),
            "R" => Self::Key(KeyCode::KeyR),
            "S" => Self::Key(KeyCode::KeyS),
            "T" => Self::Key(KeyCode::KeyT),
            "U" => Self::Key(KeyCode::KeyU),
            "V" => Self::Key(KeyCode::KeyV),
            "W" => Self::Key(KeyCode::KeyW),
            "X" => Self::Key(KeyCode::KeyX),
            "Y" => Self::Key(KeyCode::KeyY),
            "Z" => Self::Key(KeyCode::KeyZ),

            // Top-row digits 0-9
            "0" => Self::Key(KeyCode::Digit0),
            "1" => Self::Key(KeyCode::Digit1),
            "2" => Self::Key(KeyCode::Digit2),
            "3" => Self::Key(KeyCode::Digit3),
            "4" => Self::Key(KeyCode::Digit4),
            "5" => Self::Key(KeyCode::Digit5),
            "6" => Self::Key(KeyCode::Digit6),
            "7" => Self::Key(KeyCode::Digit7),
            "8" => Self::Key(KeyCode::Digit8),
            "9" => Self::Key(KeyCode::Digit9),

            // Function keys F1-F12
            "F1" => Self::Key(KeyCode::F1),
            "F2" => Self::Key(KeyCode::F2),
            "F3" => Self::Key(KeyCode::F3),
            "F4" => Self::Key(KeyCode::F4),
            "F5" => Self::Key(KeyCode::F5),
            "F6" => Self::Key(KeyCode::F6),
            "F7" => Self::Key(KeyCode::F7),
            "F8" => Self::Key(KeyCode::F8),
            "F9" => Self::Key(KeyCode::F9),
            "F10" => Self::Key(KeyCode::F10),
            "F11" => Self::Key(KeyCode::F11),
            "F12" => Self::Key(KeyCode::F12),

            // Named special keys & W:ET aliases
            "SPACE" => Self::Key(KeyCode::Space),
            "TAB" => Self::Key(KeyCode::Tab),
            "ENTER" | "RETURN" => Self::Key(KeyCode::Enter),
            "ESCAPE" | "ESC" => Self::Key(KeyCode::Escape),
            "BACKSPACE" => Self::Key(KeyCode::Backspace),
            "SHIFT" | "LSHIFT" => Self::Key(KeyCode::ShiftLeft),
            "RSHIFT" => Self::Key(KeyCode::ShiftRight),
            "CTRL" | "LCTRL" => Self::Key(KeyCode::ControlLeft),
            "RCTRL" => Self::Key(KeyCode::ControlRight),
            "ALT" | "LALT" => Self::Key(KeyCode::AltLeft),
            "RALT" => Self::Key(KeyCode::AltRight),
            "CAPSLOCK" => Self::Key(KeyCode::CapsLock),
            "PAUSE" => Self::Key(KeyCode::Pause),
            "DEL" | "DELETE" => Self::Key(KeyCode::Delete),
            "INS" | "INSERT" => Self::Key(KeyCode::Insert),
            "HOME" => Self::Key(KeyCode::Home),
            "END" => Self::Key(KeyCode::End),
            "PGUP" | "PAGEUP" => Self::Key(KeyCode::PageUp),
            "PGDN" | "PAGEDOWN" => Self::Key(KeyCode::PageDown),
            "UPARROW" | "UP" => Self::Key(KeyCode::ArrowUp),
            "DOWNARROW" | "DOWN" => Self::Key(KeyCode::ArrowDown),
            "LEFTARROW" | "LEFT" => Self::Key(KeyCode::ArrowLeft),
            "RIGHTARROW" | "RIGHT" => Self::Key(KeyCode::ArrowRight),
            "TILDE" | "BACKQUOTE" | "CONSOLE" => Self::Key(KeyCode::Backquote),
            "SEMICOLON" => Self::Key(KeyCode::Semicolon),

            // Numpad
            "KP_INS" | "KP_0" => Self::Key(KeyCode::Numpad0),
            "KP_END" | "KP_1" => Self::Key(KeyCode::Numpad1),
            "KP_DOWNARROW" | "KP_2" => Self::Key(KeyCode::Numpad2),
            "KP_PGDN" | "KP_3" => Self::Key(KeyCode::Numpad3),
            "KP_LEFTARROW" | "KP_4" => Self::Key(KeyCode::Numpad4),
            "KP_5" => Self::Key(KeyCode::Numpad5),
            "KP_RIGHTARROW" | "KP_6" => Self::Key(KeyCode::Numpad6),
            "KP_HOME" | "KP_7" => Self::Key(KeyCode::Numpad7),
            "KP_UPARROW" | "KP_8" => Self::Key(KeyCode::Numpad8),
            "KP_PGUP" | "KP_9" => Self::Key(KeyCode::Numpad9),
            "KP_ENTER" => Self::Key(KeyCode::NumpadEnter),
            "KP_PLUS" => Self::Key(KeyCode::NumpadAdd),
            "KP_MINUS" => Self::Key(KeyCode::NumpadSubtract),
            "KP_STAR" | "KP_MULTIPLY" => Self::Key(KeyCode::NumpadMultiply),
            "KP_SLASH" | "KP_DIVIDE" => Self::Key(KeyCode::NumpadDivide),
            "KP_DEL" | "KP_DECIMAL" => Self::Key(KeyCode::NumpadDecimal),

            _ => return None,
        };
        Some(key)
    }

    /// Converts this [`InputKey`] to its canonical Quake / W:ET key name.
    #[must_use]
    pub fn to_quake_name(self) -> &'static str {
        match self {
            Self::Mouse(MouseButton::Left) => "MOUSE1",
            Self::Mouse(MouseButton::Right) => "MOUSE2",
            Self::Mouse(MouseButton::Middle) => "MOUSE3",
            Self::Mouse(MouseButton::Back) => "MOUSE4",
            Self::Mouse(MouseButton::Forward) => "MOUSE5",
            Self::Mouse(MouseButton::Other(_)) => "MOUSE_OTHER",
            Self::WheelUp => "MWHEELUP",
            Self::WheelDown => "MWHEELDOWN",
            Self::Key(code) => keycode_to_quake_name(code),
        }
    }
}

fn keycode_to_quake_name(code: KeyCode) -> &'static str {
    match code {
        KeyCode::KeyA => "A",
        KeyCode::KeyB => "B",
        KeyCode::KeyC => "C",
        KeyCode::KeyD => "D",
        KeyCode::KeyE => "E",
        KeyCode::KeyF => "F",
        KeyCode::KeyG => "G",
        KeyCode::KeyH => "H",
        KeyCode::KeyI => "I",
        KeyCode::KeyJ => "J",
        KeyCode::KeyK => "K",
        KeyCode::KeyL => "L",
        KeyCode::KeyM => "M",
        KeyCode::KeyN => "N",
        KeyCode::KeyO => "O",
        KeyCode::KeyP => "P",
        KeyCode::KeyQ => "Q",
        KeyCode::KeyR => "R",
        KeyCode::KeyS => "S",
        KeyCode::KeyT => "T",
        KeyCode::KeyU => "U",
        KeyCode::KeyV => "V",
        KeyCode::KeyW => "W",
        KeyCode::KeyX => "X",
        KeyCode::KeyY => "Y",
        KeyCode::KeyZ => "Z",
        KeyCode::Digit0 => "0",
        KeyCode::Digit1 => "1",
        KeyCode::Digit2 => "2",
        KeyCode::Digit3 => "3",
        KeyCode::Digit4 => "4",
        KeyCode::Digit5 => "5",
        KeyCode::Digit6 => "6",
        KeyCode::Digit7 => "7",
        KeyCode::Digit8 => "8",
        KeyCode::Digit9 => "9",
        KeyCode::F1 => "F1",
        KeyCode::F2 => "F2",
        KeyCode::F3 => "F3",
        KeyCode::F4 => "F4",
        KeyCode::F5 => "F5",
        KeyCode::F6 => "F6",
        KeyCode::F7 => "F7",
        KeyCode::F8 => "F8",
        KeyCode::F9 => "F9",
        KeyCode::F10 => "F10",
        KeyCode::F11 => "F11",
        KeyCode::F12 => "F12",
        KeyCode::Space => "SPACE",
        KeyCode::Tab => "TAB",
        KeyCode::Enter => "ENTER",
        KeyCode::Escape => "ESCAPE",
        KeyCode::Backspace => "BACKSPACE",
        KeyCode::ShiftLeft => "SHIFT",
        KeyCode::ShiftRight => "RSHIFT",
        KeyCode::ControlLeft => "CTRL",
        KeyCode::ControlRight => "RCTRL",
        KeyCode::AltLeft => "ALT",
        KeyCode::AltRight => "RALT",
        KeyCode::CapsLock => "CAPSLOCK",
        KeyCode::Pause => "PAUSE",
        KeyCode::Delete => "DEL",
        KeyCode::Insert => "INS",
        KeyCode::Home => "HOME",
        KeyCode::End => "END",
        KeyCode::PageUp => "PGUP",
        KeyCode::PageDown => "PGDN",
        KeyCode::ArrowUp => "UPARROW",
        KeyCode::ArrowDown => "DOWNARROW",
        KeyCode::ArrowLeft => "LEFTARROW",
        KeyCode::ArrowRight => "RIGHTARROW",
        KeyCode::Backquote => "~",
        KeyCode::Minus => "-",
        KeyCode::Equal => "=",
        KeyCode::BracketLeft => "[",
        KeyCode::BracketRight => "]",
        KeyCode::Backslash => "\\",
        KeyCode::Semicolon => "SEMICOLON",
        KeyCode::Quote => "'",
        KeyCode::Comma => ",",
        KeyCode::Period => ".",
        KeyCode::Slash => "/",
        KeyCode::Numpad0 => "KP_INS",
        KeyCode::Numpad1 => "KP_END",
        KeyCode::Numpad2 => "KP_DOWNARROW",
        KeyCode::Numpad3 => "KP_PGDN",
        KeyCode::Numpad4 => "KP_LEFTARROW",
        KeyCode::Numpad5 => "KP_5",
        KeyCode::Numpad6 => "KP_RIGHTARROW",
        KeyCode::Numpad7 => "KP_HOME",
        KeyCode::Numpad8 => "KP_UPARROW",
        KeyCode::Numpad9 => "KP_PGUP",
        KeyCode::NumpadEnter => "KP_ENTER",
        KeyCode::NumpadAdd => "KP_PLUS",
        KeyCode::NumpadSubtract => "KP_MINUS",
        KeyCode::NumpadMultiply => "KP_STAR",
        KeyCode::NumpadDivide => "KP_SLASH",
        KeyCode::NumpadDecimal => "KP_DEL",
        _ => "UNKNOWN",
    }
}

/// Maps physical inputs ([`InputKey`]) to arbitrary Quake / W:ET command strings.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct KeyBindTable {
    binds: HashMap<InputKey, String>,
}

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
        }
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
        table.bind(InputKey::Key(KeyCode::ControlLeft), "+movedown");
        table.bind(InputKey::Key(KeyCode::KeyX), "+prone");
        table.bind(InputKey::Key(KeyCode::ShiftLeft), "+sprint");
        table.bind(InputKey::Key(KeyCode::AltLeft), "+speed");
        table.bind(InputKey::Key(KeyCode::KeyQ), "+leanleft");
        table.bind(InputKey::Key(KeyCode::KeyE), "+leanright");

        // Combat & interaction
        table.bind(InputKey::Mouse(MouseButton::Left), "+attack");
        table.bind(InputKey::Mouse(MouseButton::Right), "weapalt");
        table.bind(InputKey::Mouse(MouseButton::Middle), "+zoom");
        table.bind(InputKey::Key(KeyCode::KeyR), "+reload");
        table.bind(InputKey::Key(KeyCode::KeyF), "+activate");
        table.bind(InputKey::Key(KeyCode::KeyB), "+zoom");

        // Weapon banks 1-7 & wheel cycling
        table.bind(InputKey::Key(KeyCode::Digit1), "weaponbank 1");
        table.bind(InputKey::Key(KeyCode::Digit2), "weaponbank 2");
        table.bind(InputKey::Key(KeyCode::Digit3), "weaponbank 3");
        table.bind(InputKey::Key(KeyCode::Digit4), "weaponbank 4");
        table.bind(InputKey::Key(KeyCode::Digit5), "weaponbank 5");
        table.bind(InputKey::Key(KeyCode::Digit6), "weaponbank 6");
        table.bind(InputKey::Key(KeyCode::Digit7), "weaponbank 7");
        table.bind(InputKey::WheelUp, "weapprev");
        table.bind(InputKey::WheelDown, "weapnext");

        // Tactical UI, communication, voting & console
        table.bind(InputKey::Key(KeyCode::KeyL), "OpenLimboMenu");
        table.bind(InputKey::Key(KeyCode::Tab), "+scores");
        table.bind(InputKey::Key(KeyCode::KeyV), "mp_quickmessage");
        table.bind(InputKey::Key(KeyCode::KeyT), "messagemode");
        table.bind(InputKey::Key(KeyCode::KeyY), "messagemode2");
        table.bind(InputKey::Key(KeyCode::KeyU), "messagemode3");
        table.bind(InputKey::Key(KeyCode::KeyG), "+mapexpand");
        table.bind(InputKey::Key(KeyCode::F1), "vote yes");
        table.bind(InputKey::Key(KeyCode::F2), "vote no");
        table.bind(InputKey::Key(KeyCode::F3), "ready");
        table.bind(InputKey::Key(KeyCode::Backquote), "toggleconsole");

        table
    }

    /// Binds an [`InputKey`] to a Quake command string.
    pub fn bind(&mut self, key: InputKey, command: impl Into<String>) {
        let cmd = command.into();
        if cmd.trim().is_empty() {
            self.binds.remove(&key);
        } else {
            self.binds.insert(key, cmd);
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
        self.binds.remove(&key)
    }

    /// Removes the binding for a Quake key name, returning the previous command if any.
    pub fn unbind_name(&mut self, quake_name: &str) -> Option<String> {
        let key = InputKey::from_quake_name(quake_name)?;
        self.unbind(key)
    }

    /// Removes all keybindings (`unbindall`).
    pub fn unbind_all(&mut self) {
        self.binds.clear();
    }

    /// Returns the command bound to `key`, if any.
    #[must_use]
    pub fn get(&self, key: InputKey) -> Option<&str> {
        self.binds.get(&key).map(String::as_str)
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

    /// Returns all bindings sorted deterministically by canonical Quake key name.
    #[must_use]
    pub fn sorted_entries(&self) -> Vec<(InputKey, &str)> {
        let mut entries: Vec<(InputKey, &str)> =
            self.binds.iter().map(|(&k, v)| (k, v.as_str())).collect();
        entries.sort_by_key(|(k, _)| k.to_quake_name());
        entries
    }

    /// Finds the first key currently bound to `command` (ASCII case-insensitive).
    #[must_use]
    pub fn key_for_command(&self, command: &str) -> Option<InputKey> {
        self.sorted_entries()
            .into_iter()
            .find(|(_, cmd)| cmd.eq_ignore_ascii_case(command))
            .map(|(key, _)| key)
    }

    /// Serializes all bindings as standard `bind <KEY> "<command>"` `.cfg` lines.
    #[must_use]
    pub fn export_cfg(&self) -> String {
        let mut out = String::new();
        for (key, cmd) in self.sorted_entries() {
            out.push_str("bind ");
            out.push_str(key.to_quake_name());
            out.push_str(" \"");
            out.push_str(cmd);
            out.push_str("\"\n");
        }
        out
    }

    /// `Key_WriteBindings`: `unbindall` followed by every binding, so executing the text
    /// reproduces exactly this table.
    #[must_use]
    pub fn write_bindings(&self) -> String {
        let mut out = String::from("unbindall\n");
        out.push_str(&self.export_cfg());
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
    }

    #[test]
    fn default_et_binds_cover_core_muscle_memory() {
        let table = KeyBindTable::default_et();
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

        let cfg = table.export_cfg();
        assert!(cfg.contains("bind K \"kill\""));
        assert!(cfg.contains("bind MOUSE1 \"+attack\""));

        assert!(table.write_bindings().starts_with("unbindall\nbind K \"kill\"\n"));
        assert_eq!(table.bindlist_lines()[0], "K               \"kill\"");

        assert_eq!(table.unbind_name("k"), Some("kill".to_owned()));
        assert_eq!(table.len(), 1);
        table.unbind_all();
        assert!(table.is_empty());
    }
}
