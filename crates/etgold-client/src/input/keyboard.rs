//! Physical vs layout-aware key mapping for binds (`in_physicalKeys`).
//!
//! ET:Legacy binds letters by the character the layout produces (`SDL_Keysym.sym`) and
//! falls back to the physical position for everything else. With `in_physicalKeys 0` (default)
//! a key typing a letter is reported as that letter's US-position [`KeyCode`], so `bind a`
//! follows the key labelled A on AZERTY / QWERTZ / Dvorak; `in_physicalKeys 1` binds by
//! position only.

use std::collections::HashMap;

use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardFocusLost, KeyboardInput};
use bevy::prelude::*;

use super::{InputKey, InputSettings};

/// Keyboard state keyed by bindable [`KeyCode`] after layout translation.
#[derive(Resource, Debug, Default)]
pub struct BindKeyInput {
    /// Pressed / just-pressed / just-released bindable keys this frame.
    pub keys: ButtonInput<KeyCode>,
    /// Physical key -> bindable key it was pressed as, so releases match presses even if
    /// the layout or `in_physicalKeys` changes while held.
    held: HashMap<KeyCode, KeyCode>,
}

impl BindKeyInput {
    /// Applies one keyboard event.
    pub fn apply(&mut self, physical: KeyCode, logical: &Key, pressed: bool, physical_mode: bool) {
        if pressed {
            let bind = bind_key_code(physical, logical, physical_mode);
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
}

/// The bindable key for a key event: the typed letter's position in layout-aware mode,
/// otherwise the physical key.
#[must_use]
pub fn bind_key_code(physical: KeyCode, logical: &Key, physical_mode: bool) -> KeyCode {
    if physical_mode {
        return physical;
    }
    if let Key::Character(text) = logical {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && c.is_ascii_alphabetic()
            && let Some(InputKey::Key(code)) = InputKey::from_quake_name(&c.to_string())
        {
            return code;
        }
    }
    physical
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
    use super::*;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn azerty_letters_follow_labels_in_logical_mode() {
        // AZERTY: the physical Q position types "a".
        assert_eq!(bind_key_code(KeyCode::KeyQ, &ch("a"), false), KeyCode::KeyA);
        assert_eq!(bind_key_code(KeyCode::KeyQ, &ch("A"), false), KeyCode::KeyA);
        // Physical mode keeps the position.
        assert_eq!(bind_key_code(KeyCode::KeyQ, &ch("a"), true), KeyCode::KeyQ);
        // Non-letters (AZERTY digit row types "&") fall back to the physical key.
        assert_eq!(
            bind_key_code(KeyCode::Digit1, &ch("&"), false),
            KeyCode::Digit1
        );
        assert_eq!(
            bind_key_code(KeyCode::Space, &Key::Space, false),
            KeyCode::Space
        );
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
}
