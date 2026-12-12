//! Gamepad / joystick input (ET:Legacy `sdl_input.c` `IN_GamepadMove`) on Bevy gamepads.
//!
//! The gamepad selected by `in_joystickNo` is `PAD0`: its buttons, stick directions and
//! triggers become bindable `PAD0_*` keys, and with `in_joystickUseAnalog 1` its axes drive
//! `CL_JoystickMove` through the `j_*` cvars (`j_forward_axis 1` = left stick Y, ...).

use bevy::input::gamepad::{Gamepad, GamepadAxis, GamepadButton};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::controller::{ConnectedGamepadInfo, ControllerGlyphStyle, GamepadTelemetry};
use super::movement::{
    JOY_AXES, JOY_AXIS_MAX, JoystickSettings, apply_deadzone, apply_radial_stick,
};
use super::{InputState, PadKey};
use crate::ui::CvarStore;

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

/// `IN_KeyToAxisAndSign`: the `j_*_axis` index and `j_*` scale an analog `+command` maps to.
fn analog_axis(command: &str, joy: &JoystickSettings) -> Option<(i32, f32)> {
    let command = command.trim();
    let is = |a: &str, b: &str| [a, b].iter().any(|c| command.eq_ignore_ascii_case(c));
    if is("+forward", "+back") {
        Some((joy.forward_axis, joy.forward))
    } else if is("+moveleft", "+moveright") {
        Some((joy.side_axis, joy.side))
    } else if is("+left", "+right") {
        Some((joy.yaw_axis, joy.yaw))
    } else if is("+lookup", "+lookdown") {
        Some((joy.pitch_axis, joy.pitch))
    } else if is("+moveup", "+movedown") {
        Some((joy.up_axis, joy.up))
    } else {
        None
    }
}

/// Whether a stick-direction / trigger key's binding is already driven by analog `j_*`
/// movement (`in_joystickUseAnalog 1`), so the key event is suppressed: only when the key's own
/// axis is that command's `j_*_axis` with a non-zero `j_*` scale. A trigger bound to `+moveup`
/// with the default `j_up 0` therefore still jumps.
#[must_use]
pub fn is_analog_translated(pad: PadKey, command: &str, joy: &JoystickSettings) -> bool {
    if !joy.use_analog {
        return false;
    }
    let Some(axis) = AXIS_KEYS
        .iter()
        .position(|&(neg, pos)| neg == Some(pad) || pos == Some(pad))
    else {
        return false;
    };
    analog_axis(command, joy).is_some_and(|(j_axis, scale)| {
        usize::try_from(j_axis).is_ok_and(|j| j == axis) && scale.is_finite() && scale != 0.0
    })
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

/// Applies `in_joystickThreshold` to all axes (legacy axial deadzone in joystick units).
#[must_use]
pub fn deadzoned_axes(raw: [f32; JOY_AXES], threshold: f32) -> [f32; JOY_AXES] {
    raw.map(|v| apply_deadzone(v, threshold))
}

/// Axes for the digital `PAD0_*` stick and trigger keys: every stick axis on its own against
/// `in_joystickThreshold` (axial, so a stick pushed almost straight up never also presses
/// left / right), triggers against `in_joyTriggerThreshold`.
#[must_use]
pub fn digital_axes(raw: [f32; JOY_AXES], joy: &JoystickSettings) -> [f32; JOY_AXES] {
    let mut axes = deadzoned_axes(raw, joy.threshold);
    axes[4] = apply_deadzone(raw[4].max(0.0), joy.trigger_threshold);
    axes[5] = apply_deadzone(raw[5].max(0.0), joy.trigger_threshold);
    axes
}

/// Applies independent circular (radial) stick deadzones, aim response curve / outer-ring boost,
/// and independent trigger actuation threshold from [`JoystickSettings`].
///
/// The aim curve applies per axis, only to the `j_yaw_axis` / `j_pitch_axis` axes, so the
/// Legacy layouts (look and move split across both sticks) keep linear movement.
///
/// Returns `(joystick_unit_axes, processed_left_stick, processed_right_stick)`.
#[must_use]
pub fn process_controller_axes(
    raw: [f32; JOY_AXES],
    joy: &JoystickSettings,
) -> ([f32; JOY_AXES], [f32; 2], [f32; 2]) {
    let is_look = |axis: i32| joy.yaw_axis == axis || joy.pitch_axis == axis;
    let stick = |x: f32, y: f32, deadzone: f32, x_axis: i32| {
        let linear = apply_radial_stick(x, y, deadzone, 1.0, 1.0);
        let aim = apply_radial_stick(x, y, deadzone, joy.response_curve, joy.turn_accel);
        let pick = |i: usize, axis: i32| if is_look(axis) { aim[i] } else { linear[i] };
        [pick(0, x_axis), pick(1, x_axis + 1)]
    };
    let left = stick(raw[0], raw[1], joy.left_deadzone, 0);
    let right = stick(raw[2], raw[3], joy.right_deadzone, 2);

    let lt = apply_deadzone(raw[4].max(0.0), joy.trigger_threshold);
    let rt = apply_deadzone(raw[5].max(0.0), joy.trigger_threshold);

    let axes = [
        (left[0] * JOY_AXIS_MAX).trunc(),
        (left[1] * JOY_AXIS_MAX).trunc(),
        (right[0] * JOY_AXIS_MAX).trunc(),
        (right[1] * JOY_AXIS_MAX).trunc(),
        lt,
        rt,
    ];
    (axes, left, right)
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

/// Track displacement since the last intentional motion, so a held stick, release or
/// small fluctuations cannot repeatedly steal the UI from a mouse or another pad.
fn deliberate_motion(
    anchor: &mut [f32; JOY_AXES],
    raw: [f32; JOY_AXES],
    joy: &JoystickSettings,
) -> bool {
    let mut moved = false;
    for (i, (last, value)) in anchor.iter_mut().zip(raw).enumerate() {
        let threshold = match i {
            0 | 1 => joy.left_deadzone.max(0.20),
            2 | 3 => joy.right_deadzone.max(0.20),
            _ => joy.trigger_threshold.max(0.10),
        };
        if value.abs() < threshold * 0.75 {
            *last = 0.0;
        } else if value.abs() > threshold && (value - *last).abs() >= 0.08 {
            moved |= value.abs() > last.abs() || value.signum() != last.signum();
            *last = value;
        }
    }
    moved
}

/// Connected gamepads in a stable order (`in_joystickNo` indexes this list).
fn sorted_pads<'a>(
    pads: impl Iterator<Item = (Entity, &'a Gamepad, Option<&'a Name>)>,
) -> Vec<(Entity, &'a Gamepad, Option<&'a Name>)> {
    let mut list: Vec<_> = pads.collect();
    list.sort_by_key(|(e, _, _)| *e);
    list
}

/// `PreUpdate`: samples the active gamepad into [`PadKeyInput`], [`GamepadTelemetry`], and
/// [`InputState::joystick_axes`], and publishes `in_availableJoysticks`.
#[allow(clippy::too_many_arguments)]
pub fn poll_gamepads_system(
    pads: Query<(Entity, &Gamepad, Option<&Name>)>,
    changed_pads: Query<(), (With<Gamepad>, Or<(Added<Gamepad>, Changed<Name>)>)>,
    mut removed_pads: RemovedComponents<Gamepad>,
    mut synced_pads: Local<bool>,
    mut samples: Local<std::collections::HashMap<Entity, [f32; JOY_AXES]>>,
    settings: Res<super::InputSettings>,
    cvars: Option<ResMut<CvarStore>>,
    mut keys: ResMut<PadKeyInput>,
    mut telemetry: ResMut<GamepadTelemetry>,
    mut state: ResMut<InputState>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    let topology_changed =
        !*synced_pads || !changed_pads.is_empty() || removed_pads.read().next().is_some();

    if !topology_changed && pads.is_empty() {
        if keys.0.get_pressed().next().is_some()
            || keys.0.get_just_pressed().next().is_some()
            || keys.0.get_just_released().next().is_some()
        {
            keys.0.clear();
            keys.0.release_all();
        }
        if telemetry.active_entity.is_some() {
            telemetry.clear_active();
        }
        clear_joystick_axes(&mut state);
        return;
    }

    keys.0.clear();

    if topology_changed {
        *synced_pads = true;
        samples.retain(|entity, _| pads.contains(*entity));
        let list = sorted_pads(pads.iter());
        telemetry.connected = list
            .iter()
            .enumerate()
            .map(|(index, &(entity, gamepad, name))| {
                let friendly = name.map_or_else(
                    || format!("Controller {}", index + 1),
                    |n| n.as_str().to_owned(),
                );
                let detected_style =
                    ControllerGlyphStyle::detect(Some(friendly.as_str()), gamepad.vendor_id());
                ConnectedGamepadInfo {
                    entity,
                    index,
                    name: friendly,
                    detected_style,
                }
            })
            .collect();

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
    }

    // `telemetry.connected` is the stable `in_joystickNo` order, rebuilt on topology changes,
    // so steady frames never collect and sort the gamepad query.
    let joy = &settings.joy;
    let focused = windows.iter().next().is_none_or(|w| w.focused);
    let fixed = active_pad_index(joy, telemetry.connected.len());
    let mut index = fixed;
    if joy.auto_device
        && let Some(entity) = telemetry.active_entity
        && let Some(info) = telemetry
            .connected
            .iter()
            .find(|info| info.entity == entity)
    {
        index = info.index;
    }
    let mut activity = false;
    for info in &telemetry.connected {
        if !joy.enabled || (!joy.auto_device && info.index != fixed) {
            continue;
        }
        let Ok((_, pad, _)) = pads.get(info.entity) else {
            continue;
        };
        let sample = samples.entry(info.entity).or_default();
        let moved = deliberate_motion(sample, sdl_axes(pad), joy);
        if focused && (pad.get_just_pressed().next().is_some() || moved) {
            index = info.index;
            activity = true;
        }
    }
    let active = telemetry
        .connected
        .get(index)
        .filter(|_| joy.enabled && focused)
        .and_then(|info| pads.get(info.entity).ok())
        .map(|(entity, pad, _)| (index, entity, pad));

    let Some((active_idx, entity, gamepad)) = active else {
        telemetry.clear_active();
        keys.0.release_all();
        clear_joystick_axes(&mut state);
        return;
    };

    let raw = sdl_axes(gamepad);
    let (axes, proc_left, proc_right) = process_controller_axes(raw, joy);
    let buttons = PAD_BUTTONS
        .iter()
        .map(|&(button, key)| (key, gamepad.pressed(button)));
    update_pad_keys(&mut keys.0, &digital_axes(raw, joy), buttons);

    if telemetry.active_entity != Some(entity) {
        telemetry.last_input_was_gamepad = false;
    }
    telemetry.active_entity = Some(entity);
    telemetry.active_index = Some(active_idx);
    telemetry.raw_left_stick = [raw[0].clamp(-1.0, 1.0), raw[1].clamp(-1.0, 1.0)];
    telemetry.processed_left_stick = [proc_left[0].clamp(-1.0, 1.0), proc_left[1].clamp(-1.0, 1.0)];
    telemetry.raw_right_stick = [raw[2].clamp(-1.0, 1.0), raw[3].clamp(-1.0, 1.0)];
    telemetry.processed_right_stick = [
        proc_right[0].clamp(-1.0, 1.0),
        proc_right[1].clamp(-1.0, 1.0),
    ];
    telemetry.raw_triggers = [raw[4].clamp(0.0, 1.0), raw[5].clamp(0.0, 1.0)];
    telemetry.pressed_keys.clear();
    for &key in keys.0.get_pressed() {
        telemetry.pressed_keys.insert(key);
    }

    if activity {
        telemetry.last_input_was_gamepad = true;
    }

    let gameplay_axes = if state.capture_gameplay_input {
        axes
    } else {
        [0.0; JOY_AXES]
    };
    if state.joystick_axes != gameplay_axes {
        state.joystick_axes = gameplay_axes;
    }
}

/// `in_joystickNo`, falling back to the first pad when it is out of range.
fn active_pad_index(joy: &JoystickSettings, connected: usize) -> usize {
    if joy.device < connected {
        joy.device
    } else {
        0
    }
}

/// Zeroes the analog axes, touching `state` (change detection) only when they were non-zero.
fn clear_joystick_axes(state: &mut ResMut<InputState>) {
    if state.joystick_axes != [0.0; JOY_AXES] {
        state.joystick_axes = [0.0; JOY_AXES];
    }
}

/// `joystickInfo`: describes connected gamepads.
#[must_use]
pub fn joystick_info_lines(
    pads: &Query<(Entity, &Gamepad, Option<&Name>)>,
    joy: &JoystickSettings,
    active: Option<Entity>,
) -> Vec<String> {
    if !joy.enabled {
        return vec!["Joysticks disabled by cvar setting.".to_owned()];
    }
    let list = sorted_pads(pads.iter());
    let index = list
        .iter()
        .position(|(e, _, _)| Some(*e) == active)
        .unwrap_or_else(|| active_pad_index(joy, list.len()));
    let Some((_, gamepad, name)) = list.get(index) else {
        return vec!["No joystick available.".to_owned()];
    };
    vec![
        format!(
            "Joystick [{index}] '{}' opened - {} devices available",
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
        format!(
            "Deadzones: L={:.2} R={:.2} Trig={:.2} Curve={:.2} Accel={:.2}x",
            joy.left_deadzone,
            joy.right_deadzone,
            joy.trigger_threshold,
            joy.response_curve,
            joy.turn_accel
        ),
        "Is Gamepad: Yes".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::movement::JOY_AXIS_MAX;

    #[test]
    fn automatic_selection_follows_input_and_manual_selection_stays_pinned() {
        let mut app = App::new();
        app.init_resource::<crate::input::InputSettings>()
            .init_resource::<PadKeyInput>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<InputState>()
            .add_systems(Update, poll_gamepads_system);
        app.world_mut().spawn(Gamepad::default());
        app.world_mut().spawn(Gamepad::default());
        app.update();
        let info = app.world().resource::<GamepadTelemetry>();
        assert!(!info.last_input_was_gamepad);
        let first = info.connected[0].entity;
        let second = info.connected[1].entity;
        app.world_mut()
            .get_mut::<Gamepad>(second)
            .unwrap()
            .digital_mut()
            .press(GamepadButton::South);
        app.update();
        let info = app.world().resource::<GamepadTelemetry>();
        assert_eq!(info.active_entity, Some(second));
        assert!(info.last_input_was_gamepad);
        assert!(
            app.world()
                .resource::<PadKeyInput>()
                .0
                .just_pressed(PadKey::A)
        );
        app.world_mut()
            .resource_mut::<crate::input::InputSettings>()
            .joy
            .auto_device = false;
        app.update();
        assert_eq!(
            app.world().resource::<GamepadTelemetry>().active_entity,
            Some(first)
        );
        assert!(
            app.world()
                .resource::<PadKeyInput>()
                .0
                .just_released(PadKey::A)
        );
    }

    #[test]
    fn held_sticks_and_trigger_release_do_not_steal_device_focus() {
        let mut anchor = [0.0; JOY_AXES];
        let joy = JoystickSettings::default();
        let mut moved =
            |x, trigger| deliberate_motion(&mut anchor, [x, 0.0, 0.0, 0.0, trigger, 0.0], &joy);
        assert!(!moved(0.12, 0.04));
        assert!(moved(0.65, 0.0));
        assert!(!moved(0.66, 0.0));
        assert!(!moved(0.35, 0.0));
        assert!(moved(-0.35, 0.0));
        assert!(moved(0.0, 0.75));
        assert!(!moved(0.0, 0.25));
        assert!(!moved(0.0, 0.0));
    }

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
        // `+lookup` on the pitch stick is analog look already.
        assert!(is_analog_translated(PadKey::RightStickUp, "+lookup", &joy));
        // A stick direction bound to a command its axis does not drive still fires.
        assert!(!is_analog_translated(PadKey::LeftStickUp, "+moveup", &joy));
    }

    #[test]
    fn trigger_jump_and_crouch_binds_fire_unless_j_up_drives_them() {
        let joy = JoystickSettings::default();
        assert_eq!(joy.up, 0.0);
        for (pad, command) in [
            (PadKey::LeftTrigger, "+moveup"),
            (PadKey::RightTrigger, "+movedown"),
            (PadKey::LeftTrigger, "+forward"),
        ] {
            assert!(!is_analog_translated(pad, command, &joy), "{command}");
        }
        let analog_up = JoystickSettings { up: 0.25, ..joy };
        assert!(is_analog_translated(
            PadKey::LeftTrigger,
            "+moveup",
            &analog_up
        ));
        assert!(!is_analog_translated(
            PadKey::RightTrigger,
            "+moveup",
            &analog_up
        ));
    }

    #[test]
    fn digital_stick_keys_use_axial_in_joystick_threshold() {
        let joy = JoystickSettings::default();
        let mut input = ButtonInput::<PadKey>::default();
        // Nearly straight up: only UP, never RIGHT as well.
        update_pad_keys(
            &mut input,
            &digital_axes([0.02, -1.0, 0.0, 0.0, 0.0, 0.0], &joy),
            std::iter::empty(),
        );
        assert!(input.pressed(PadKey::LeftStickUp));
        assert!(!input.pressed(PadKey::LeftStickRight));
        // `in_joystickThreshold` decides actuation.
        let loose = JoystickSettings {
            threshold: 0.6,
            ..joy
        };
        let half = [0.5, 0.0, 0.0, 0.0, 0.0, 0.0];
        assert_eq!(digital_axes(half, &loose)[0], 0.0);
        assert!(digital_axes(half, &joy)[0] > 0.0);
        // Triggers keep `in_joyTriggerThreshold`.
        let pulled = digital_axes([0.0, 0.0, 0.0, 0.0, 0.3, 0.1], &joy);
        assert!(pulled[4] > 0.0);
        assert_eq!(pulled[5], 0.0);
    }

    #[test]
    fn legacy_layouts_curve_only_the_look_axes() {
        let legacy = JoystickSettings {
            side_axis: 2,
            forward_axis: 1,
            yaw_axis: 0,
            pitch_axis: 3,
            ..JoystickSettings::default()
        };
        let linear = apply_radial_stick(0.6, 0.0, legacy.left_deadzone, 1.0, 1.0)[0];
        let curved = apply_radial_stick(
            0.6,
            0.0,
            legacy.left_deadzone,
            legacy.response_curve,
            legacy.turn_accel,
        )[0];
        assert!((linear - curved).abs() > 1e-3);
        // Left X turns (curved), left Y moves forward (linear).
        let (_, left, _) = process_controller_axes([0.6, 0.0, 0.0, 0.0, 0.0, 0.0], &legacy);
        assert!((left[0] - curved).abs() < 1e-6);
        let (_, left, _) = process_controller_axes([0.0, -0.6, 0.0, 0.0, 0.0, 0.0], &legacy);
        assert!((left[1] + linear).abs() < 1e-6);
        // Right X strafes (linear), right Y pitches (curved).
        let (_, _, right) = process_controller_axes([0.0, 0.0, 0.6, 0.0, 0.0, 0.0], &legacy);
        assert!((right[0] - linear).abs() < 1e-6);
        let (_, _, right) = process_controller_axes([0.0, 0.0, 0.0, 0.6, 0.0, 0.0], &legacy);
        assert!((right[1] - curved).abs() < 1e-6);
        // Default layout: whole left stick linear, whole right stick curved.
        let joy = JoystickSettings::default();
        let (_, left, right) = process_controller_axes([0.6, 0.0, 0.6, 0.0, 0.0, 0.0], &joy);
        assert!((left[0] - linear).abs() < 1e-6);
        assert!((right[0] - curved).abs() < 1e-6);
    }

    #[test]
    fn deadzoned_axes_are_in_joystick_units() {
        let axes = deadzoned_axes([1.0, -1.0, 0.2, 0.0, 1.0, 0.0], 0.25);
        assert_eq!(axes[0], JOY_AXIS_MAX);
        assert_eq!(axes[1], -JOY_AXIS_MAX);
        assert_eq!(axes[2], 0.0);
        assert_eq!(axes[4], JOY_AXIS_MAX);
    }

    #[test]
    fn process_controller_axes_uses_independent_deadzones_and_trigger_threshold() {
        let joy = JoystickSettings {
            left_deadzone: 0.25,
            right_deadzone: 0.10,
            trigger_threshold: 0.50,
            response_curve: 1.0,
            turn_accel: 1.0,
            ..JoystickSettings::default()
        };
        let (axes, left, right) = process_controller_axes([0.20, 0.0, 0.20, 0.0, 0.40, 0.75], &joy);
        assert_eq!(left, [0.0, 0.0], "left stick inside 0.25 deadzone");
        assert!(right[0] > 0.0, "right stick outside 0.10 deadzone");
        assert_eq!(axes[4], 0.0, "left trigger below 0.50 threshold");
        assert!(axes[5] > 0.0, "right trigger above 0.50 threshold");
    }
}
