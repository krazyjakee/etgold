//! Gamepad / joystick input (ET:Legacy `sdl_input.c` `IN_GamepadMove`) on Bevy gamepads.
//!
//! The gamepad selected by `in_joystickNo` is `PAD0`: its buttons, stick directions and
//! triggers become bindable `PAD0_*` keys, and with `in_joystickUseAnalog 1` its axes drive
//! `CL_JoystickMove` through the `j_*` cvars (`j_forward_axis 1` = left stick Y, ...).

use bevy::input::gamepad::{Gamepad, GamepadAxis, GamepadButton};
use bevy::prelude::*;

use super::movement::{JOY_AXES, JoystickSettings, apply_deadzone};
use super::{InputKey, InputState, KeyBindTable, PadKey};
use crate::ui::{CvarStore, SettingsDraft};

/// Bindable `PAD0_*` key state for the active gamepad.
#[derive(Resource, Debug, Default)]
pub struct PadKeyInput(pub ButtonInput<PadKey>);

/// Bevy gamepad buttons and their `PAD0_*` keys (`SDL_CONTROLLER_BUTTON_*` order).
pub const PAD_BUTTONS: &[(GamepadButton, PadKey)] = &[
    (GamepadButton::South, PadKey::A),
    (GamepadButton::East, PadKey::B),
    (GamepadButton::West, PadKey::X),
    (GamepadButton::North, PadKey::Y),
    (GamepadButton::Select, PadKey::Back),
    (GamepadButton::Mode, PadKey::Guide),
    (GamepadButton::Start, PadKey::Start),
    (GamepadButton::LeftThumb, PadKey::LeftStickClick),
    (GamepadButton::RightThumb, PadKey::RightStickClick),
    (GamepadButton::LeftTrigger, PadKey::LeftShoulder),
    (GamepadButton::RightTrigger, PadKey::RightShoulder),
    (GamepadButton::DPadUp, PadKey::DpadUp),
    (GamepadButton::DPadDown, PadKey::DpadDown),
    (GamepadButton::DPadLeft, PadKey::DpadLeft),
    (GamepadButton::DPadRight, PadKey::DpadRight),
    (GamepadButton::C, PadKey::Misc1),
    (GamepadButton::Z, PadKey::Paddle1),
];

/// `negMap` / `posMap`: keys for each axis going negative / positive (SDL sign convention).
const AXIS_KEYS: [(Option<PadKey>, Option<PadKey>); JOY_AXES] = [
    (Some(PadKey::LeftStickLeft), Some(PadKey::LeftStickRight)),
    (Some(PadKey::LeftStickUp), Some(PadKey::LeftStickDown)),
    (Some(PadKey::RightStickLeft), Some(PadKey::RightStickRight)),
    (Some(PadKey::RightStickUp), Some(PadKey::RightStickDown)),
    (None, Some(PadKey::LeftTrigger)),
    (None, Some(PadKey::RightTrigger)),
];

/// Commands `IN_KeyToAxisAndSign` turns into analog axes.
const ANALOG_COMMANDS: &[&str] = &[
    "+forward",
    "+back",
    "+moveleft",
    "+moveright",
    "+left",
    "+right",
    "+moveup",
    "+movedown",
];

/// Whether a stick-direction key's binding is replaced by analog `j_*` movement, so the
/// key event is suppressed (`in_joystickUseAnalog 1`).
#[must_use]
pub fn is_analog_translated(pad: PadKey, command: &str, joy: &JoystickSettings) -> bool {
    joy.use_analog
        && AXIS_KEYS
            .iter()
            .any(|&(neg, pos)| neg == Some(pad) || pos == Some(pad))
        && ANALOG_COMMANDS
            .iter()
            .any(|c| command.trim().eq_ignore_ascii_case(c))
}

/// Raw axis values in `[-1, 1]` using SDL's game-controller layout and signs (Y down).
#[must_use]
pub fn sdl_axes(gamepad: &Gamepad) -> [f32; JOY_AXES] {
    let axis = |a: GamepadAxis| gamepad.get(a).unwrap_or(0.0);
    let trigger = |b: GamepadButton| gamepad.get(b).unwrap_or(0.0);
    [
        axis(GamepadAxis::LeftStickX),
        -axis(GamepadAxis::LeftStickY),
        axis(GamepadAxis::RightStickX),
        -axis(GamepadAxis::RightStickY),
        trigger(GamepadButton::LeftTrigger2).max(axis(GamepadAxis::LeftZ)),
        trigger(GamepadButton::RightTrigger2).max(axis(GamepadAxis::RightZ)),
    ]
}

/// Applies `in_joystickThreshold` to all axes (joystick units).
#[must_use]
pub fn deadzoned_axes(raw: [f32; JOY_AXES], threshold: f32) -> [f32; JOY_AXES] {
    raw.map(|v| apply_deadzone(v, threshold))
}

/// Updates `PAD0_*` key state from deadzoned axes and digital buttons.
pub fn update_pad_keys(
    input: &mut ButtonInput<PadKey>,
    axes: &[f32; JOY_AXES],
    buttons: impl IntoIterator<Item = (PadKey, bool)>,
) {
    let mut set = |key: PadKey, down: bool| {
        if down && !input.pressed(key) {
            input.press(key);
        } else if !down && input.pressed(key) {
            input.release(key);
        }
    };
    for (key, down) in buttons {
        set(key, down);
    }
    for (value, (neg, pos)) in axes.iter().zip(AXIS_KEYS) {
        if let Some(neg) = neg {
            set(neg, *value < 0.0);
        }
        if let Some(pos) = pos {
            set(pos, *value > 0.0);
        }
    }
}

/// Connected gamepads in a stable order (`in_joystickNo` indexes this list).
fn sorted_pads<'a>(
    pads: impl Iterator<Item = (Entity, &'a Gamepad, Option<&'a Name>)>,
) -> Vec<(Entity, &'a Gamepad, Option<&'a Name>)> {
    let mut list: Vec<_> = pads.collect();
    list.sort_by_key(|(e, _, _)| *e);
    list
}

/// `PreUpdate`: samples the active gamepad into [`PadKeyInput`] and
/// [`InputState::joystick_axes`], and publishes `in_availableJoysticks`.
pub fn poll_gamepads_system(
    pads: Query<(Entity, &Gamepad, Option<&Name>)>,
    settings: Res<super::InputSettings>,
    cvars: Option<ResMut<CvarStore>>,
    mut keys: ResMut<PadKeyInput>,
    mut state: ResMut<InputState>,
) {
    keys.0.clear();
    let list = sorted_pads(pads.iter());

    if let Some(mut cvars) = cvars {
        let names = list
            .iter()
            .map(|(e, _, name)| {
                name.map_or_else(|| format!("{e}"), |n| n.as_str().replace(' ', "_"))
            })
            .collect::<Vec<_>>()
            .join(" ");
        if cvars.0.get_str("in_availableJoysticks") != Some(names.as_str()) {
            let _ = cvars.0.force_set("in_availableJoysticks", &names);
        }
    }

    let joy = &settings.joy;
    let active = joy
        .enabled
        .then(|| list.get(joy.device).or_else(|| list.first()))
        .flatten();
    let Some((_, gamepad, _)) = active else {
        keys.0.release_all();
        if state.joystick_axes != [0.0; JOY_AXES] {
            state.joystick_axes = [0.0; JOY_AXES];
        }
        return;
    };

    let axes = deadzoned_axes(sdl_axes(gamepad), joy.threshold);
    let buttons = PAD_BUTTONS
        .iter()
        .map(|&(button, key)| (key, gamepad.pressed(button)));
    update_pad_keys(&mut keys.0, &axes, buttons);

    let axes = if state.capture_gameplay_input {
        axes
    } else {
        [0.0; JOY_AXES]
    };
    if state.joystick_axes != axes {
        state.joystick_axes = axes;
    }
}

/// `joystickInfo`: describes connected gamepads.
#[must_use]
pub fn joystick_info_lines(
    pads: &Query<(Entity, &Gamepad, Option<&Name>)>,
    joy: &JoystickSettings,
) -> Vec<String> {
    if !joy.enabled {
        return vec!["Joysticks disabled by cvar setting.".to_owned()];
    }
    let list = sorted_pads(pads.iter());
    let Some((_, gamepad, name)) = list.get(joy.device).or_else(|| list.first()) else {
        return vec!["No joystick available.".to_owned()];
    };
    vec![
        format!(
            "Joystick [{}] '{}' opened - {} devices available",
            joy.device.min(list.len() - 1),
            name.map_or("unknown", |n| n.as_str()),
            list.len()
        ),
        format!(
            "Buttons down: {}",
            PAD_BUTTONS
                .iter()
                .filter(|(b, _)| gamepad.pressed(*b))
                .map(|(_, k)| k.name())
                .collect::<Vec<_>>()
                .join(" ")
        ),
        format!("Use Analog: {}", if joy.use_analog { "Yes" } else { "No" }),
        "Is Gamepad: Yes".to_owned(),
    ]
}

/// `Update`: lets the Settings keybind remapper capture `PAD0_*` keys too.
pub fn capture_pad_remap_system(
    keys: Res<PadKeyInput>,
    draft: Option<ResMut<SettingsDraft>>,
    mut binds: ResMut<KeyBindTable>,
) {
    let Some(mut draft) = draft else {
        return;
    };
    let Some(target) = draft.listening_for_command.clone() else {
        return;
    };
    if let Some(&pad) = keys.0.get_just_pressed().next() {
        binds.bind(InputKey::Pad(pad), target);
        draft.listening_for_command = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::movement::JOY_AXIS_MAX;

    #[test]
    fn stick_directions_and_triggers_press_pad_keys() {
        let mut input = ButtonInput::<PadKey>::default();
        let raw = [0.1, -0.9, 0.0, 0.5, 0.8, 0.0];
        let axes = deadzoned_axes(raw, 0.25);
        update_pad_keys(&mut input, &axes, [(PadKey::A, true), (PadKey::B, false)]);
        assert!(input.just_pressed(PadKey::A));
        assert!(!input.pressed(PadKey::B));
        assert!(!input.pressed(PadKey::LeftStickRight), "inside dead zone");
        assert!(input.just_pressed(PadKey::LeftStickUp));
        assert!(input.just_pressed(PadKey::RightStickDown));
        assert!(input.just_pressed(PadKey::LeftTrigger));
        assert!(!input.pressed(PadKey::RightTrigger));

        input.clear();
        update_pad_keys(&mut input, &[0.0; JOY_AXES], [(PadKey::A, false)]);
        assert!(input.just_released(PadKey::A));
        assert!(input.just_released(PadKey::LeftStickUp));
        assert!(input.just_released(PadKey::LeftTrigger));
    }

    #[test]
    fn analog_mode_suppresses_movement_bound_stick_keys() {
        let joy = JoystickSettings::default();
        assert!(is_analog_translated(PadKey::LeftStickUp, "+forward", &joy));
        assert!(is_analog_translated(PadKey::RightStickLeft, "+LEFT", &joy));
        assert!(!is_analog_translated(PadKey::LeftStickUp, "+attack", &joy));
        assert!(!is_analog_translated(PadKey::A, "+moveup", &joy));
        let digital = JoystickSettings {
            use_analog: false,
            ..joy
        };
        assert!(!is_analog_translated(
            PadKey::LeftStickUp,
            "+forward",
            &digital
        ));
    }

    #[test]
    fn deadzoned_axes_are_in_joystick_units() {
        let axes = deadzoned_axes([1.0, -1.0, 0.2, 0.0, 1.0, 0.0], 0.25);
        assert_eq!(axes[0], JOY_AXIS_MAX);
        assert_eq!(axes[1], -JOY_AXIS_MAX);
        assert_eq!(axes[2], 0.0);
        assert_eq!(axes[4], JOY_AXIS_MAX);
    }
}
