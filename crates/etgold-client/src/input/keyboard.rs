//! Physical vs layout-aware key mapping for binds (`in_physicalKeys`).
//!
//! ET:Legacy binds a key by the ASCII character the layout types (`SDL_Keysym.sym`) and falls
//! back to the physical position (`K_MINUS`, `US_*` names) for keys typing anything else. With
//! `in_physicalKeys 0` (default) the letter and punctuation positions are reported as the US
//! position of the character they type, so `bind a` follows the key labelled A on AZERTY /
//! QWERTZ / Dvorak and `bind ,` the key labelled `,`. A punctuation position typing a non-ASCII
//! character, a dead key or another symbol gets its own `US_*` identity instead of its US code,
//! so it can never collide with the key that now types that code's character (QWERTZ `ß` vs the
//! `-` key). Digits, `~` (the console key) and all non-printing keys always bind by position;
//! `in_physicalKeys 1` binds every key by position.

use std::collections::HashMap;

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardFocusLost, KeyboardInput};
use bevy::prelude::*;

use super::InputSettings;

/// `US_MINUS`: the `-` position typing something other than an ASCII letter or punctuation
/// key character. The `US_*` identities borrow function-key codes no desktop keyboard reports.
pub const US_MINUS: KeyCode = KeyCode::F25;
/// `US_EQUALS`: the displaced `=` position.
pub const US_EQUALS: KeyCode = KeyCode::F26;
/// `US_LEFTBRACKET`: the displaced `[` position.
pub const US_LEFTBRACKET: KeyCode = KeyCode::F27;
/// `US_RIGHTBRACKET`: the displaced `]` position.
pub const US_RIGHTBRACKET: KeyCode = KeyCode::F28;
/// `US_BACKSLASH`: the displaced `\` position.
pub const US_BACKSLASH: KeyCode = KeyCode::F29;
/// `US_SEMICOLON`: the displaced `;` position.
pub const US_SEMICOLON: KeyCode = KeyCode::F30;
/// `US_APOSTROPHE`: the displaced `'` position.
pub const US_APOSTROPHE: KeyCode = KeyCode::F31;
/// `US_COMMA`: the displaced `,` position.
pub const US_COMMA: KeyCode = KeyCode::F32;
/// `US_PERIOD`: the displaced `.` position.
pub const US_PERIOD: KeyCode = KeyCode::F33;
/// `US_SLASH`: the displaced `/` position.
pub const US_SLASH: KeyCode = KeyCode::F34;

/// Layout-translated positions and the character each types on a US layout.
const LAYOUT_KEYS: [(char, KeyCode); 36] = [
    ('a', KeyCode::KeyA),
    ('b', KeyCode::KeyB),
    ('c', KeyCode::KeyC),
    ('d', KeyCode::KeyD),
    ('e', KeyCode::KeyE),
    ('f', KeyCode::KeyF),
    ('g', KeyCode::KeyG),
    ('h', KeyCode::KeyH),
    ('i', KeyCode::KeyI),
    ('j', KeyCode::KeyJ),
    ('k', KeyCode::KeyK),
    ('l', KeyCode::KeyL),
    ('m', KeyCode::KeyM),
    ('n', KeyCode::KeyN),
    ('o', KeyCode::KeyO),
    ('p', KeyCode::KeyP),
    ('q', KeyCode::KeyQ),
    ('r', KeyCode::KeyR),
    ('s', KeyCode::KeyS),
    ('t', KeyCode::KeyT),
    ('u', KeyCode::KeyU),
    ('v', KeyCode::KeyV),
    ('w', KeyCode::KeyW),
    ('x', KeyCode::KeyX),
    ('y', KeyCode::KeyY),
    ('z', KeyCode::KeyZ),
    ('-', KeyCode::Minus),
    ('=', KeyCode::Equal),
    ('[', KeyCode::BracketLeft),
    (']', KeyCode::BracketRight),
    ('\\', KeyCode::Backslash),
    (';', KeyCode::Semicolon),
    ('\'', KeyCode::Quote),
    (',', KeyCode::Comma),
    ('.', KeyCode::Period),
    ('/', KeyCode::Slash),
];

/// Punctuation positions and their `US_*` identity when the layout types something else there.
const DISPLACED_KEYS: [(KeyCode, KeyCode); 10] = [
    (KeyCode::Minus, US_MINUS),
    (KeyCode::Equal, US_EQUALS),
    (KeyCode::BracketLeft, US_LEFTBRACKET),
    (KeyCode::BracketRight, US_RIGHTBRACKET),
    (KeyCode::Backslash, US_BACKSLASH),
    (KeyCode::Semicolon, US_SEMICOLON),
    (KeyCode::Quote, US_APOSTROPHE),
    (KeyCode::Comma, US_COMMA),
    (KeyCode::Period, US_PERIOD),
    (KeyCode::Slash, US_SLASH),
];

/// Physical modifiers that change (Shift, AltGr) or strip (Ctrl) the typed character.
const MODIFIERS: [KeyCode; 8] = [
    KeyCode::ShiftLeft,
    KeyCode::ShiftRight,
    KeyCode::ControlLeft,
    KeyCode::ControlRight,
    KeyCode::AltLeft,
    KeyCode::AltRight,
    KeyCode::SuperLeft,
    KeyCode::SuperRight,
];

/// Keyboard state keyed by bindable [`KeyCode`] after layout translation.
#[derive(Resource, Debug, Default)]
pub struct BindKeyInput {
    /// Pressed / just-pressed / just-released bindable keys this frame.
    pub keys: ButtonInput<KeyCode>,
    /// Physical key -> bindable key it was pressed as, so releases match presses even if
    /// the layout or `in_physicalKeys` changes while held.
    held: HashMap<KeyCode, KeyCode>,
    /// Layout-aware identity of each physical key from its last press without modifiers, so a
    /// key keeps its bind while Shift / Ctrl / AltGr change or strip the character it types.
    layout: HashMap<KeyCode, KeyCode>,
}

impl BindKeyInput {
    /// Applies one keyboard event.
    pub fn apply(&mut self, physical: KeyCode, logical: &Key, pressed: bool, physical_mode: bool) {
        if pressed {
            let bind = self.resolve(physical, logical, physical_mode);
            if self.held.insert(physical, bind).is_none() {
                self.keys.press(bind);
            }
        } else if let Some(bind) = self.held.remove(&physical)
            && !self.held.values().any(|&k| k == bind)
        {
            self.keys.release(bind);
        }
    }

    /// Releases every key (focus lost, `in_restart`).
    pub fn release_all(&mut self) {
        self.held.clear();
        self.keys.release_all();
    }

    /// Bindable key for a press, using the unmodified layout identity while modifiers are held.
    fn resolve(&mut self, physical: KeyCode, logical: &Key, physical_mode: bool) -> KeyCode {
        if physical_mode || us_char(physical).is_none() {
            return physical;
        }
        let modified = MODIFIERS.iter().any(|m| self.held.contains_key(m));
        if !modified {
            let bind = bind_key_code(physical, logical, false);
            self.layout.insert(physical, bind);
            return bind;
        }
        if let Some(&bind) = self.layout.get(&physical) {
            return bind;
        }
        // Not seen unmodified yet: only a letter survives Shift / Ctrl reliably.
        typed_char(logical)
            .filter(char::is_ascii_lowercase)
            .and_then(layout_code)
            .unwrap_or(physical)
    }
}

/// US-layout character of a layout-translated position (letters and punctuation keys).
fn us_char(physical: KeyCode) -> Option<char> {
    LAYOUT_KEYS
        .iter()
        .find(|(_, code)| *code == physical)
        .map(|(c, _)| *c)
}

/// The US position typing `c` (lowercase letter or punctuation key character).
fn layout_code(c: char) -> Option<KeyCode> {
    LAYOUT_KEYS
        .iter()
        .find(|(ch, _)| *ch == c)
        .map(|(_, code)| *code)
}

/// The single character a key event types, lowercased; Ctrl+letter control characters
/// (`0x01..=0x1A`, reported by some backends) decode back to their letter.
fn typed_char(logical: &Key) -> Option<char> {
    let Key::Character(text) = logical else {
        return None;
    };
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    let code = u32::from(c);
    if (1..=26).contains(&code) {
        return char::from_u32(u32::from(b'a') + code - 1);
    }
    Some(c.to_ascii_lowercase())
}

/// The bindable key for an unmodified key event: the US position of the letter or punctuation
/// character it types in layout-aware mode, a `US_*` identity for a punctuation position typing
/// anything else, otherwise the physical key.
#[must_use]
pub fn bind_key_code(physical: KeyCode, logical: &Key, physical_mode: bool) -> KeyCode {
    if physical_mode || us_char(physical).is_none() {
        return physical;
    }
    if let Some(code) = typed_char(logical).and_then(layout_code) {
        return code;
    }
    DISPLACED_KEYS
        .iter()
        .find(|(position, _)| *position == physical)
        .map_or(physical, |(_, displaced)| *displaced)
}

/// `PreUpdate`: translates [`KeyboardInput`] messages into [`BindKeyInput`].
pub fn translate_keyboard_system(
    mut events: MessageReader<KeyboardInput>,
    mut focus_lost: MessageReader<KeyboardFocusLost>,
    settings: Res<InputSettings>,
    mut input: ResMut<BindKeyInput>,
) {
    input.keys.clear();
    if focus_lost.read().count() > 0 {
        input.release_all();
    }
    for ev in events.read() {
        if ev.repeat {
            continue;
        }
        input.apply(
            ev.key_code,
            &ev.logical_key,
            ev.state == ButtonState::Pressed,
            settings.physical_keys,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::input::InputKey;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    fn dead(c: char) -> Key {
        Key::Dead(Some(c))
    }

    /// Unshifted characters of the letter / punctuation / digit rows of a layout.
    fn layout(rows: &[(KeyCode, Key)]) -> Vec<(KeyCode, KeyCode)> {
        rows.iter()
            .map(|(physical, logical)| (*physical, bind_key_code(*physical, logical, false)))
            .collect()
    }

    fn assert_collision_free(name: &str, mapped: &[(KeyCode, KeyCode)]) {
        let unique: HashSet<KeyCode> = mapped.iter().map(|(_, bind)| *bind).collect();
        assert_eq!(unique.len(), mapped.len(), "{name} collides: {mapped:?}");
        for (physical, bind) in mapped {
            assert_ne!(
                InputKey::Key(*bind).to_quake_name(),
                "UNKNOWN",
                "{name}: {physical:?} has no key name"
            );
        }
    }

    fn bind_of(mapped: &[(KeyCode, KeyCode)], physical: KeyCode) -> KeyCode {
        mapped.iter().find(|(p, _)| *p == physical).unwrap().1
    }

    fn digit_row(minus: Key, equal: Key) -> Vec<(KeyCode, Key)> {
        vec![
            (KeyCode::Digit1, ch("1")),
            (KeyCode::Digit2, ch("2")),
            (KeyCode::Digit3, ch("3")),
            (KeyCode::Digit4, ch("4")),
            (KeyCode::Digit5, ch("5")),
            (KeyCode::Digit6, ch("6")),
            (KeyCode::Digit7, ch("7")),
            (KeyCode::Digit8, ch("8")),
            (KeyCode::Digit9, ch("9")),
            (KeyCode::Digit0, ch("0")),
            (KeyCode::Minus, minus),
            (KeyCode::Equal, equal),
        ]
    }

    fn rows(keys: &[(KeyCode, &str)]) -> Vec<(KeyCode, Key)> {
        keys.iter().map(|(code, s)| (*code, ch(s))).collect()
    }

    #[test]
    fn azerty_maps_every_key_without_collisions() {
        use KeyCode as K;
        let mut keys = rows(&[
            (K::Digit1, "&"),
            (K::Digit2, "é"),
            (K::Digit3, "\""),
            (K::Digit4, "'"),
            (K::Digit5, "("),
            (K::Digit6, "-"),
            (K::Digit7, "è"),
            (K::Digit8, "_"),
            (K::Digit9, "ç"),
            (K::Digit0, "à"),
            (K::Minus, ")"),
            (K::Equal, "="),
            (K::KeyQ, "a"),
            (K::KeyW, "z"),
            (K::KeyE, "e"),
            (K::KeyR, "r"),
            (K::KeyT, "t"),
            (K::KeyY, "y"),
            (K::KeyU, "u"),
            (K::KeyI, "i"),
            (K::KeyO, "o"),
            (K::KeyP, "p"),
            (K::BracketRight, "$"),
            (K::KeyA, "q"),
            (K::KeyS, "s"),
            (K::KeyD, "d"),
            (K::KeyF, "f"),
            (K::KeyG, "g"),
            (K::KeyH, "h"),
            (K::KeyJ, "j"),
            (K::KeyK, "k"),
            (K::KeyL, "l"),
            (K::Semicolon, "m"),
            (K::Quote, "ù"),
            (K::Backslash, "*"),
            (K::KeyZ, "w"),
            (K::KeyX, "x"),
            (K::KeyC, "c"),
            (K::KeyV, "v"),
            (K::KeyB, "b"),
            (K::KeyN, "n"),
            (K::KeyM, ","),
            (K::Comma, ";"),
            (K::Period, ":"),
            (K::Slash, "!"),
            (K::Backquote, "²"),
            (K::IntlBackslash, "<"),
        ]);
        keys.push((K::BracketLeft, dead('^')));
        let mapped = layout(&keys);
        assert_collision_free("AZERTY", &mapped);
        // `M` and `,` are different keys: the key labelled M (US `;`) is M.
        assert_eq!(bind_of(&mapped, K::Semicolon), K::KeyM);
        assert_eq!(bind_of(&mapped, K::KeyM), K::Comma);
        assert_eq!(bind_of(&mapped, K::Comma), K::Semicolon);
        assert_eq!(bind_of(&mapped, K::KeyQ), K::KeyA);
        assert_eq!(bind_of(&mapped, K::Quote), US_APOSTROPHE);
        // Digits keep their positions so `weaponbank` binds work; `²` stays the console key.
        assert_eq!(bind_of(&mapped, K::Digit1), K::Digit1);
        assert_eq!(bind_of(&mapped, K::Digit6), K::Digit6);
        assert_eq!(bind_of(&mapped, K::Backquote), K::Backquote);
        // Physical mode keeps every position.
        assert_eq!(bind_key_code(K::KeyQ, &ch("a"), true), K::KeyQ);
        assert_eq!(bind_key_code(K::Space, &Key::Space, false), K::Space);
    }

    #[test]
    fn dvorak_maps_every_key_without_collisions() {
        use KeyCode as K;
        let mut keys = digit_row(ch("["), ch("]"));
        keys.extend(rows(&[
            (K::KeyQ, "'"),
            (K::KeyW, ","),
            (K::KeyE, "."),
            (K::KeyR, "p"),
            (K::KeyT, "y"),
            (K::KeyY, "f"),
            (K::KeyU, "g"),
            (K::KeyI, "c"),
            (K::KeyO, "r"),
            (K::KeyP, "l"),
            (K::BracketLeft, "/"),
            (K::BracketRight, "="),
            (K::Backslash, "\\"),
            (K::KeyA, "a"),
            (K::KeyS, "o"),
            (K::KeyD, "e"),
            (K::KeyF, "u"),
            (K::KeyG, "i"),
            (K::KeyH, "d"),
            (K::KeyJ, "h"),
            (K::KeyK, "t"),
            (K::KeyL, "n"),
            (K::Semicolon, "s"),
            (K::Quote, "-"),
            (K::KeyZ, ";"),
            (K::KeyX, "q"),
            (K::KeyC, "j"),
            (K::KeyV, "k"),
            (K::KeyB, "x"),
            (K::KeyN, "b"),
            (K::KeyM, "m"),
            (K::Comma, "w"),
            (K::Period, "v"),
            (K::Slash, "z"),
            (K::Backquote, "`"),
        ]));
        let mapped = layout(&keys);
        assert_collision_free("Dvorak", &mapped);
        assert_eq!(bind_of(&mapped, K::KeyX), K::KeyQ);
        assert_eq!(bind_of(&mapped, K::KeyQ), K::Quote);
        assert_eq!(bind_of(&mapped, K::Slash), K::KeyZ);
        assert_eq!(bind_of(&mapped, K::KeyZ), K::Semicolon);
    }

    #[test]
    fn qwertz_maps_every_key_without_collisions() {
        use KeyCode as K;
        let mut keys = digit_row(ch("ß"), dead('´'));
        keys.extend(rows(&[
            (K::KeyQ, "q"),
            (K::KeyW, "w"),
            (K::KeyE, "e"),
            (K::KeyR, "r"),
            (K::KeyT, "t"),
            (K::KeyY, "z"),
            (K::KeyU, "u"),
            (K::KeyI, "i"),
            (K::KeyO, "o"),
            (K::KeyP, "p"),
            (K::BracketLeft, "ü"),
            (K::BracketRight, "+"),
            (K::KeyA, "a"),
            (K::KeyS, "s"),
            (K::KeyD, "d"),
            (K::KeyF, "f"),
            (K::KeyG, "g"),
            (K::KeyH, "h"),
            (K::KeyJ, "j"),
            (K::KeyK, "k"),
            (K::KeyL, "l"),
            (K::Semicolon, "ö"),
            (K::Quote, "ä"),
            (K::Backslash, "#"),
            (K::KeyZ, "y"),
            (K::KeyX, "x"),
            (K::KeyC, "c"),
            (K::KeyV, "v"),
            (K::KeyB, "b"),
            (K::KeyN, "n"),
            (K::KeyM, "m"),
            (K::Comma, ","),
            (K::Period, "."),
            (K::Slash, "-"),
            (K::IntlBackslash, "<"),
        ]));
        keys.push((K::Backquote, dead('^')));
        let mapped = layout(&keys);
        assert_collision_free("QWERTZ", &mapped);
        assert_eq!(bind_of(&mapped, K::KeyY), K::KeyZ);
        assert_eq!(bind_of(&mapped, K::KeyZ), K::KeyY);
        // The `-` key is `-`; the `ß` key keeps its own US_MINUS identity.
        assert_eq!(bind_of(&mapped, K::Slash), K::Minus);
        assert_eq!(bind_of(&mapped, K::Minus), US_MINUS);
        assert_eq!(InputKey::Key(US_MINUS).to_quake_name(), "US_MINUS");
    }

    #[test]
    fn release_matches_press_translation() {
        let mut input = BindKeyInput::default();
        input.apply(KeyCode::KeyQ, &ch("a"), true, false);
        assert!(input.keys.just_pressed(KeyCode::KeyA));
        input.keys.clear();
        // Layout switched mid-hold: release still frees the key pressed as A.
        input.apply(KeyCode::KeyQ, &ch("q"), false, false);
        assert!(input.keys.just_released(KeyCode::KeyA));
        assert!(!input.keys.pressed(KeyCode::KeyA));
    }

    #[test]
    fn keys_stay_layout_aware_while_ctrl_or_shift_is_held() {
        let mut input = BindKeyInput::default();
        // AZERTY: crouch (Ctrl) held, then the key labelled W (US `Z`) reports Ctrl+W.
        input.apply(KeyCode::ControlLeft, &Key::Control, true, false);
        input.apply(KeyCode::KeyZ, &ch("\u{17}"), true, false);
        assert!(input.keys.pressed(KeyCode::KeyW));
        input.apply(KeyCode::KeyZ, &ch("\u{17}"), false, false);
        assert!(!input.keys.pressed(KeyCode::KeyW));
        input.apply(KeyCode::ControlLeft, &Key::Control, false, false);

        // The `,` key (US `M`) seen once unmodified keeps its identity under Shift / Ctrl,
        // whatever the backend reports for the modified character.
        input.apply(KeyCode::KeyM, &ch(","), true, false);
        input.apply(KeyCode::KeyM, &ch(","), false, false);
        input.keys.clear();
        input.apply(KeyCode::ShiftLeft, &Key::Shift, true, false);
        input.apply(KeyCode::KeyM, &ch("?"), true, false);
        assert!(input.keys.just_pressed(KeyCode::Comma));
        assert!(!input.keys.pressed(KeyCode::KeyM));
        input.apply(KeyCode::KeyM, &ch("?"), false, false);
        input.apply(KeyCode::ShiftLeft, &Key::Shift, false, false);
        input.apply(KeyCode::ControlLeft, &Key::Control, true, false);
        input.keys.clear();
        let unidentified = Key::Unidentified(bevy::input::keyboard::NativeKey::Unidentified);
        input.apply(KeyCode::KeyM, &unidentified, true, false);
        assert!(input.keys.just_pressed(KeyCode::Comma));
    }
}
