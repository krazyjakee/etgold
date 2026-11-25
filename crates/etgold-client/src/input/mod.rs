//! Bevy 0.20 input capture, Quake keybind dispatch, and `UserCmd` generation (Issue #22).

pub mod binds;

use std::collections::HashMap;

use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll};
use bevy::prelude::*;
use etgold_cvar::CvarRegistry;
use etgold_cvar::parser::split_command_text;
use etgold_net::{UserCmd, buttons};

use crate::cmd::CmdSystems;

pub use binds::{InputKey, KeyBindTable};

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

/// Per-action [`KButton`] table keyed by lowercase action name without the `+` prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KButtons {
    buttons: HashMap<String, KButton>,
}

impl KButtons {
    fn key(action: &str) -> String {
        action.trim_start_matches(['+', '-']).to_ascii_lowercase()
    }

    /// Handles `+action [key]`.
    pub fn key_down(&mut self, action: &str, key: Option<&str>) {
        self.buttons
            .entry(Self::key(action))
            .or_default()
            .key_down(key);
    }

    /// Handles `-action [key]`.
    pub fn key_up(&mut self, action: &str, key: Option<&str>) {
        if let Some(b) = self.buttons.get_mut(&Self::key(action)) {
            b.key_up(key);
        }
    }

    /// Whether `action` (`"+forward"` or `"forward"`) is currently held.
    #[must_use]
    pub fn is_active(&self, action: &str) -> bool {
        self.buttons
            .get(&Self::key(action))
            .is_some_and(KButton::is_active)
    }

    /// Whether `action` is held or was pressed since the last usercmd.
    #[must_use]
    pub fn is_down_this_frame(&self, action: &str) -> bool {
        self.buttons
            .get(&Self::key(action))
            .is_some_and(|b| b.active || b.was_pressed)
    }

    /// Whether any button is held or was tapped since the last usercmd.
    #[must_use]
    pub fn any_down_this_frame(&self) -> bool {
        self.buttons.values().any(|b| b.active || b.was_pressed)
    }

    /// Releases every button (menus / console opened).
    pub fn clear(&mut self) {
        self.buttons.clear();
    }

    /// Clears tap latches once a usercmd has sampled them.
    pub fn clear_was_pressed(&mut self) {
        for b in self.buttons.values_mut() {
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
            if part.starts_with('+') {
                format!("{part} \"{key_name}\"")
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
        .filter_map(|part| part.strip_prefix('+'))
        .map(|rest| format!("-{rest} \"{key_name}\""))
        .collect()
}

/// Mouse sensitivity and raw-input tuning matching classic Quake / W:ET cvars.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct InputSettings {
    /// Mouse sensitivity multiplier (`sensitivity`, default `2.5`).
    pub sensitivity: f32,
    /// Degrees of pitch per raw mouse count (`m_pitch`, default `0.022`).
    pub m_pitch: f32,
    /// Degrees of yaw per raw mouse count (`m_yaw`, default `0.022`).
    pub m_yaw: f32,
    /// Optional mouse acceleration factor (`cl_mouseAccel`, default `0.0`).
    pub cl_mouse_accel: f32,
    /// Whether raw unfiltered mouse motion is preferred (`in_raw`, default `true`).
    pub raw_input: bool,
    /// Invert vertical mouse pitch axis.
    pub invert_y: bool,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            sensitivity: 2.5,
            m_pitch: 0.022,
            m_yaw: 0.022,
            cl_mouse_accel: 0.0,
            raw_input: true,
            invert_y: false,
        }
    }
}

impl InputSettings {
    /// Synchronizes mouse settings from a [`CvarRegistry`] if the corresponding cvars exist.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(v) = cvars.get_f32("sensitivity")
            && v.is_finite()
            && v > 0.0
        {
            self.sensitivity = v.clamp(0.05, 50.0);
        }
        if let Some(v) = cvars.get_f32("m_pitch")
            && v.is_finite()
        {
            self.m_pitch = v;
        }
        if let Some(v) = cvars.get_f32("m_yaw")
            && v.is_finite()
        {
            self.m_yaw = v;
        }
        if let Some(v) = cvars.get_f32("cl_mouseAccel")
            && v.is_finite()
            && v >= 0.0
        {
            self.cl_mouse_accel = v.clamp(0.0, 20.0);
        }
        if let Some(v) = cvars.get_bool("in_raw") {
            self.raw_input = v;
        }
    }
}

/// Live client input state: view angles, held `+action` buttons, and the latest [`UserCmd`].
#[derive(Resource, Debug, Clone)]
pub struct InputState {
    /// View angles in degrees `[pitch, yaw, roll]`, with pitch clamped to `[-89.0, 89.0]`.
    pub view_angles_deg: [f32; 3],
    /// `kbutton_t`-style `+action` buttons, driven by `+name` / `-name` commands.
    pub buttons: KButtons,
    /// Currently requested weapon ID for `UserCmd::weapon`.
    pub selected_weapon: u8,
    /// Whether gameplay mouse-look and movement binds are active (disabled in menus/console).
    pub capture_gameplay_input: bool,
    /// Whether chat talk balloon flag (`BUTTON_TALK`) should be set on `UserCmd`.
    pub talking: bool,
    /// Monotonic client-side command timestamp in milliseconds.
    pub server_time_ms: i32,
    /// Most recently assembled `usercmd_t` frame.
    pub last_user_cmd: UserCmd,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            view_angles_deg: [0.0, 0.0, 0.0],
            buttons: KButtons::default(),
            selected_weapon: 0,
            capture_gameplay_input: false,
            talking: false,
            server_time_ms: 0,
            last_user_cmd: UserCmd::default(),
        }
    }
}

impl InputState {
    /// Applies raw pointer motion deltas to [`Self::view_angles_deg`].
    ///
    /// - Horizontal right movement decreases Quake yaw (right-handed Z-up CCW).
    /// - Pitch is strictly clamped to `[-89.0, 89.0]` degrees.
    /// - Optional `cl_mouse_accel` scales sensitivity proportionally to pointer speed (`px / ms`).
    pub fn apply_mouse_delta(&mut self, delta: Vec2, dt_secs: f32, settings: &InputSettings) {
        if delta == Vec2::ZERO || !delta.x.is_finite() || !delta.y.is_finite() {
            return;
        }

        let dt_ms = (dt_secs * 1000.0).max(1.0);
        let rate = delta.length() / dt_ms;
        let effective_sens = settings.sensitivity + rate * settings.cl_mouse_accel;

        let pitch_sign = if settings.invert_y { -1.0 } else { 1.0 };
        let delta_pitch = delta.y * settings.m_pitch * effective_sens * pitch_sign;
        let delta_yaw = -delta.x * settings.m_yaw * effective_sens;

        self.view_angles_deg[0] = (self.view_angles_deg[0] + delta_pitch).clamp(-89.0, 89.0);
        self.view_angles_deg[1] = wrap_angle_deg(self.view_angles_deg[1] + delta_yaw);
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

    /// Builds a wire-ready [`etgold_net::UserCmd`] from the current held actions and view angles.
    #[must_use]
    pub fn build_user_cmd(&self, server_time_ms: i32) -> UserCmd {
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

        let held = |action: &str| self.buttons.is_down_this_frame(action);
        let walking = held("+speed");
        let move_scale: i8 = if walking { 64 } else { 127 };

        let mut forward: i16 = 0;
        if held("+forward") {
            forward += i16::from(move_scale);
        }
        if held("+back") {
            forward -= i16::from(move_scale);
        }

        let mut right: i16 = 0;
        if held("+moveright") {
            right += i16::from(move_scale);
        }
        if held("+moveleft") {
            right -= i16::from(move_scale);
        }

        let mut up: i16 = 0;
        if held("+moveup") {
            up += 127;
        }
        if held("+movedown") {
            up -= 127;
        }

        cmd.forward_move = forward.clamp(-127, 127) as i8;
        cmd.right_move = right.clamp(-127, 127) as i8;
        cmd.up_move = up.clamp(-127, 127) as i8;

        if held("+attack") {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        if self.talking {
            cmd.buttons |= buttons::BUTTON_TALK;
        }
        if held("+salute") {
            cmd.buttons |= buttons::BUTTON_GESTURE;
        }
        if walking {
            cmd.buttons |= buttons::BUTTON_WALKING;
        }
        if held("+sprint") {
            cmd.buttons |= buttons::BUTTON_SPRINT;
        }
        if held("+activate") {
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if self.buttons.any_down_this_frame() {
            cmd.buttons |= buttons::BUTTON_ANY;
        }

        if held("+attack2") {
            cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
        }
        if held("+zoom") {
            cmd.wbuttons |= buttons::WBUTTON_ZOOM;
        }
        if held("+reload") {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }
        if held("+leanleft") {
            cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
        }
        if held("+leanright") {
            cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
        }
        if held("+prone") {
            cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }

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

/// Bevy plugin providing Quake keybinds, mouse-look, and `UserCmd` assembly.
pub struct EtInputPlugin;

impl Plugin for EtInputPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<KeyBindTable>()
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(
                Update,
                (
                    poll_input_system.before(CmdSystems::Execute),
                    build_usercmd_system.after(CmdSystems::Execute),
                ),
            );
    }
}

/// Samples keys and mouse, queueing bound commands into the command buffer.
#[allow(clippy::too_many_arguments)]
fn poll_input_system(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mouse_motion: Res<AccumulatedMouseMotion>,
    mouse_scroll: Res<AccumulatedMouseScroll>,
    binds: Res<KeyBindTable>,
    settings: Res<InputSettings>,
    mut state: ResMut<InputState>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
) {
    let dt_secs = time.delta_secs();
    let dt_ms = (dt_secs * 1000.0).round() as i32;
    state.server_time_ms = state.server_time_ms.wrapping_add(dt_ms.max(1));

    // Console toggle (`toggleconsole`, typically `~` / Backquote) works regardless of UI focus.
    if keys.just_pressed(KeyCode::Backquote) {
        cmd_writer.write(ConsoleCommandEvent("toggleconsole".to_owned()));
        return;
    }

    let capture = state.capture_gameplay_input;
    if capture {
        // Apply raw mouse delta to view angles.
        state.apply_mouse_delta(mouse_motion.delta, dt_secs, &settings);
    } else if state.buttons.any_down_this_frame() {
        state.clear_held_actions();
    }

    // Evaluate all bound keyboard keys and mouse buttons. Like `CL_KeyEvent`, presses only
    // fire bindings in gameplay, while `+cmd` releases are always sent so nothing sticks.
    for (input_key, command) in binds.sorted_entries() {
        let (just_pressed, just_released) = match input_key {
            InputKey::Key(code) => (keys.just_pressed(code), keys.just_released(code)),
            InputKey::Mouse(btn) => (
                mouse_buttons.just_pressed(btn),
                mouse_buttons.just_released(btn),
            ),
            // The wheel has no hold: it presses and releases in the same frame.
            InputKey::WheelUp => (mouse_scroll.delta.y > 0.0, mouse_scroll.delta.y > 0.0),
            InputKey::WheelDown => (mouse_scroll.delta.y < 0.0, mouse_scroll.delta.y < 0.0),
        };

        let key_name = input_key.to_quake_name();
        if just_pressed && capture {
            for line in bind_press_commands(command, key_name) {
                cmd_writer.write(ConsoleCommandEvent(line));
            }
        }
        if just_released {
            for line in bind_release_commands(command, key_name) {
                cmd_writer.write(ConsoleCommandEvent(line));
            }
        }
    }
}

/// Assembles the frame's [`UserCmd`] after the command buffer has updated the buttons.
fn build_usercmd_system(mut state: ResMut<InputState>) {
    let server_time = state.server_time_ms;
    state.last_user_cmd = state.build_user_cmd(server_time);
    state.buttons.clear_was_pressed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::angle2short;

    #[test]
    fn mouse_delta_updates_angles_and_clamps_pitch() {
        let mut state = InputState::default();
        let settings = InputSettings {
            sensitivity: 2.0,
            m_pitch: 0.022,
            m_yaw: 0.022,
            cl_mouse_accel: 0.0,
            raw_input: true,
            invert_y: false,
        };

        state.apply_mouse_delta(Vec2::new(100.0, 50.0), 0.016, &settings);
        let expected_pitch = 50.0 * 0.022 * 2.0;
        let expected_yaw = -100.0 * 0.022 * 2.0;
        assert!((state.view_angles_deg[0] - expected_pitch).abs() < 1e-4);
        assert!((state.view_angles_deg[1] - expected_yaw).abs() < 1e-4);

        // Extreme vertical delta must clamp pitch cleanly to [-89, 89].
        state.apply_mouse_delta(Vec2::new(0.0, 100_000.0), 0.016, &settings);
        assert!((state.view_angles_deg[0] - 89.0).abs() < 1e-6);

        state.apply_mouse_delta(Vec2::new(0.0, -200_000.0), 0.016, &settings);
        assert!((state.view_angles_deg[0] + 89.0).abs() < 1e-6);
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
}
