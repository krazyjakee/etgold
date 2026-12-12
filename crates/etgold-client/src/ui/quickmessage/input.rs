//! Quick-message hotkeys, two-step letter / digit selection and mouse / stick wheel picking.

use bevy::prelude::*;

use crate::input::{
    BindKeyInput, ConsoleCommandEvent, GamepadTelemetry, InputState, PadKey, PadKeyInput,
};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::{UiOverlays, UiScreen};

use super::{QuickMessageMenu, WHEEL_POINTER_RANGE, WHEEL_STICK_THRESHOLD, wheel_hover};

pub(super) fn key_name(code: KeyCode) -> Option<char> {
    use KeyCode as K;
    const LETTERS: [KeyCode; 26] = [
        K::KeyA,
        K::KeyB,
        K::KeyC,
        K::KeyD,
        K::KeyE,
        K::KeyF,
        K::KeyG,
        K::KeyH,
        K::KeyI,
        K::KeyJ,
        K::KeyK,
        K::KeyL,
        K::KeyM,
        K::KeyN,
        K::KeyO,
        K::KeyP,
        K::KeyQ,
        K::KeyR,
        K::KeyS,
        K::KeyT,
        K::KeyU,
        K::KeyV,
        K::KeyW,
        K::KeyX,
        K::KeyY,
        K::KeyZ,
    ];
    const DIGITS: [KeyCode; 10] = [
        K::Digit0,
        K::Digit1,
        K::Digit2,
        K::Digit3,
        K::Digit4,
        K::Digit5,
        K::Digit6,
        K::Digit7,
        K::Digit8,
        K::Digit9,
    ];
    if let Some(i) = LETTERS.iter().position(|k| *k == code) {
        return Some((b'a' + i as u8) as char);
    }
    DIGITS
        .iter()
        .position(|k| *k == code)
        .map(|i| (b'0' + i as u8) as char)
}

/// Feeds this frame's just-pressed bindable keys to the open menu and returns the first key an
/// `execKey` item matched together with the commands it runs.
fn match_hotkey(
    qm: &mut QuickMessageMenu,
    pressed: impl IntoIterator<Item = KeyCode>,
) -> Option<(KeyCode, Vec<String>)> {
    pressed.into_iter().find_map(|code| {
        let ch = key_name(code)?;
        qm.press(&ch.to_string()).map(|execs| (code, execs))
    })
}

/// Whether `button` was pressed this frame, consuming the press so `poll_input_system` never
/// also fires its gameplay bind (`+attack`).
fn take_press<T>(input: &mut ButtonInput<T>, button: T) -> bool
where
    T: Clone + Copy + Eq + std::hash::Hash + Send + Sync + 'static,
{
    let pressed = input.just_pressed(button);
    if pressed {
        input.clear_just_pressed(button);
    }
    pressed
}

/// A wheel click: runs the sector under the pointer and returns its commands. Disabled sectors
/// do nothing, and a click on the hub steps back / closes the wheel.
fn click_wheel(qm: &mut QuickMessageMenu) -> Vec<String> {
    let sectors = qm.sectors();
    match wheel_hover(qm.pointer, sectors.len()).and_then(|i| sectors.get(i)) {
        Some(sector) if sector.enabled => qm.activate_path(&sector.path).unwrap_or_default(),
        Some(_) => Vec::new(),
        None => {
            qm.back();
            Vec::new()
        }
    }
}

/// `execKey` and wheel-click handling. Runs in `PreUpdate` after [`InputSets::Translate`] and
/// reads the layout-aware [`BindKeyInput`] (`in_physicalKeys 0` letters follow the key labels),
/// consuming matched hotkeys there so `poll_input_system` never also fires their gameplay
/// binds. Left click / pad `A` pick the highlighted sector and right click / pad `B` step back;
/// those presses are consumed the same way while the wheel is up.
#[allow(clippy::too_many_arguments)]
pub(super) fn quick_message_input(
    mut bind_keys: ResMut<BindKeyInput>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mut mouse: ResMut<ButtonInput<MouseButton>>,
    mut pad_keys: ResMut<PadKeyInput>,
    mut qm: ResMut<QuickMessageMenu>,
    overlays: Res<UiOverlays>,
    screen: Res<State<UiScreen>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    mut out: MessageWriter<ConsoleCommandEvent>,
) {
    if qm.open.is_none() {
        return;
    }
    if *screen.get() != UiScreen::InGame
        || overlays.captures_cursor_or_keys()
        || ingame_menu.is_some_and(|menu| menu.open)
    {
        qm.open = None;
        return;
    }
    let shift = bind_keys
        .keys
        .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let esc = bind_keys.keys.just_pressed(KeyCode::Escape) || keys.just_pressed(KeyCode::Escape);
    // Shift+Esc is left to the console toggle; plain Esc only closes this menu.
    if esc && !shift {
        bind_keys.keys.clear_just_pressed(KeyCode::Escape);
        keys.clear_just_pressed(KeyCode::Escape);
        qm.open = None;
        return;
    }
    // Both buttons of each pair are always consumed, even when only one acts.
    let select_mouse = take_press(&mut mouse, MouseButton::Left);
    let select_pad = take_press(&mut pad_keys.0, PadKey::A);
    let back_mouse = take_press(&mut mouse, MouseButton::Right);
    let back_pad = take_press(&mut pad_keys.0, PadKey::B);

    // Digital steering also works on controllers without a right stick.
    let previous =
        take_press(&mut pad_keys.0, PadKey::DpadLeft) | take_press(&mut pad_keys.0, PadKey::DpadUp);
    let next = take_press(&mut pad_keys.0, PadKey::DpadRight)
        | take_press(&mut pad_keys.0, PadKey::DpadDown);
    if previous || next {
        let n = qm.sectors().len();
        if n > 0 {
            let i = match (wheel_hover(qm.pointer, n), previous) {
                (Some(i), true) => (i + n - 1) % n,
                (Some(i), false) => (i + 1) % n,
                (None, true) => n - 1,
                (None, false) => 0,
            };
            let angle = std::f32::consts::TAU * i as f32 / n as f32;
            qm.pointer = Vec2::new(angle.sin(), -angle.cos()) * WHEEL_POINTER_RANGE;
            qm.stick_steered = false;
        }
    }
    let pressed: Vec<KeyCode> = bind_keys.keys.get_just_pressed().copied().collect();
    let execs = if let Some((code, execs)) = match_hotkey(&mut qm, pressed) {
        bind_keys.keys.clear_just_pressed(code);
        execs
    } else if back_mouse || back_pad {
        qm.back();
        Vec::new()
    } else if select_mouse || select_pad {
        click_wheel(&mut qm)
    } else {
        Vec::new()
    };
    for cmd in execs {
        out.write(ConsoleCommandEvent(cmd));
    }
}

/// Steers the wheel pointer while the wheel is up: this frame's mouse counts move it instead of
/// the view (`poll_input_system` has just queued them in [`InputState::pending_mouse`]), and a
/// deflected right stick points it directly. Runs after [`InputSets::Poll`] and before the
/// usercmd is assembled.
pub(super) fn quick_message_pointer_system(
    mut qm: ResMut<QuickMessageMenu>,
    mut state: ResMut<InputState>,
    pad: Option<Res<GamepadTelemetry>>,
) {
    if qm.open.is_none() {
        return;
    }
    let delta = std::mem::take(&mut state.pending_mouse);
    let stick = pad.map_or(Vec2::ZERO, |p| Vec2::from(p.processed_right_stick));
    let mut pointer = qm.pointer;
    let mut stick_steered = qm.stick_steered;
    if stick.is_finite() && stick.length() > WHEEL_STICK_THRESHOLD {
        // The stick aims the wheel, not the view (RX / RY of `cl.joystickAxis`).
        state.joystick_axes[2] = 0.0;
        state.joystick_axes[3] = 0.0;
        pointer = stick.clamp_length_max(1.0) * WHEEL_POINTER_RANGE;
        stick_steered = true;
    } else if stick_steered {
        pointer = Vec2::ZERO;
        stick_steered = false;
    }
    if delta.is_finite() && delta != Vec2::ZERO {
        pointer = (pointer + delta).clamp_length_max(WHEEL_POINTER_RANGE);
    }
    if !pointer.is_finite() {
        pointer = Vec2::ZERO;
    }
    if pointer != qm.pointer || stick_steered != qm.stick_steered {
        qm.pointer = pointer;
        qm.stick_steered = stick_steered;
    }
}
