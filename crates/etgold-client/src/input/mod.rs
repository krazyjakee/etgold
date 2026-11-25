//! Bevy 0.20 input capture, Quake keybind dispatch, and `UserCmd` generation (Issue #22).

pub mod binds;

use std::collections::HashSet;

use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll};
use bevy::prelude::*;
use etgold_cvar::CvarRegistry;
use etgold_net::{UserCmd, buttons};

pub use binds::{InputKey, KeyBindTable};

/// Buffered command message emitted by keybinds, console submissions, or UI actions.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ConsoleCommandEvent(pub String);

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

/// Live client input state: view angles, held `+action` states, and the latest [`UserCmd`].
#[derive(Resource, Debug, Clone)]
pub struct InputState {
    /// View angles in degrees `[pitch, yaw, roll]`, with pitch clamped to `[-89.0, 89.0]`.
    pub view_angles_deg: [f32; 3],
    /// Currently held `+action` command tokens (stored lowercase, e.g. `"+forward"`).
    pub active_actions: HashSet<String>,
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
            active_actions: HashSet::new(),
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
        self.active_actions.contains(&action.to_ascii_lowercase())
    }

    /// Clears all held gameplay actions (e.g. when opening the console or limbo menu).
    pub fn clear_held_actions(&mut self) {
        self.active_actions.clear();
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

        let walking = self.is_action_active("+speed");
        let move_scale: i8 = if walking { 64 } else { 127 };

        let mut forward: i16 = 0;
        if self.is_action_active("+forward") {
            forward += i16::from(move_scale);
        }
        if self.is_action_active("+back") {
            forward -= i16::from(move_scale);
        }

        let mut right: i16 = 0;
        if self.is_action_active("+moveright") {
            right += i16::from(move_scale);
        }
        if self.is_action_active("+moveleft") {
            right -= i16::from(move_scale);
        }

        let mut up: i16 = 0;
        if self.is_action_active("+moveup") {
            up += 127;
        }
        if self.is_action_active("+movedown") {
            up -= 127;
        }

        cmd.forward_move = forward.clamp(-127, 127) as i8;
        cmd.right_move = right.clamp(-127, 127) as i8;
        cmd.up_move = up.clamp(-127, 127) as i8;

        if self.is_action_active("+attack") {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        if self.talking {
            cmd.buttons |= buttons::BUTTON_TALK;
        }
        if self.is_action_active("+salute") {
            cmd.buttons |= buttons::BUTTON_GESTURE;
        }
        if walking {
            cmd.buttons |= buttons::BUTTON_WALKING;
        }
        if self.is_action_active("+sprint") {
            cmd.buttons |= buttons::BUTTON_SPRINT;
        }
        if self.is_action_active("+activate") {
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if !self.active_actions.is_empty() {
            cmd.buttons |= buttons::BUTTON_ANY;
        }

        if self.is_action_active("+attack2") {
            cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
        }
        if self.is_action_active("+zoom") {
            cmd.wbuttons |= buttons::WBUTTON_ZOOM;
        }
        if self.is_action_active("+reload") {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }
        if self.is_action_active("+leanleft") {
            cmd.wbuttons |= buttons::WBUTTON_LEANLEFT;
        }
        if self.is_action_active("+leanright") {
            cmd.wbuttons |= buttons::WBUTTON_LEANRIGHT;
        }
        if self.is_action_active("+prone") {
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
            .add_systems(Update, poll_input_and_build_usercmd_system);
    }
}

#[allow(clippy::too_many_arguments)]
fn poll_input_and_build_usercmd_system(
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

    if !state.capture_gameplay_input {
        if !state.active_actions.is_empty() {
            state.clear_held_actions();
        }
        let t = state.server_time_ms;
        state.last_user_cmd = state.build_user_cmd(t);
        return;
    }

    // Apply raw mouse delta to view angles.
    state.apply_mouse_delta(mouse_motion.delta, dt_secs, &settings);

    // Evaluate all bound keyboard keys and mouse buttons.
    for (input_key, command) in binds.sorted_entries() {
        let (just_pressed, just_released) = match input_key {
            InputKey::Key(code) => (keys.just_pressed(code), keys.just_released(code)),
            InputKey::Mouse(btn) => (
                mouse_buttons.just_pressed(btn),
                mouse_buttons.just_released(btn),
            ),
            InputKey::WheelUp => (mouse_scroll.delta.y > 0.0, false),
            InputKey::WheelDown => (mouse_scroll.delta.y < 0.0, false),
        };

        if just_pressed {
            dispatch_bound_press(command, &mut state, &mut cmd_writer);
        }
        if just_released {
            dispatch_bound_release(command, &mut state, &mut cmd_writer);
        }
    }

    let server_time = state.server_time_ms;
    state.last_user_cmd = state.build_user_cmd(server_time);
}

fn dispatch_bound_press(
    command: &str,
    state: &mut InputState,
    cmd_writer: &mut MessageWriter<ConsoleCommandEvent>,
) {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return;
    }

    if trimmed.starts_with('+') && !trimmed.contains(';') {
        let action = trimmed.to_ascii_lowercase();
        state.active_actions.insert(action.clone());
        // Mirror UI-oriented hold actions (e.g. `+scores`, `+mapexpand`) to command listeners.
        if matches!(action.as_str(), "+scores" | "+mapexpand") {
            cmd_writer.write(ConsoleCommandEvent(action));
        }
    } else {
        cmd_writer.write(ConsoleCommandEvent(trimmed.to_owned()));
    }
}

fn dispatch_bound_release(
    command: &str,
    state: &mut InputState,
    cmd_writer: &mut MessageWriter<ConsoleCommandEvent>,
) {
    let trimmed = command.trim();
    if trimmed.starts_with('+') && !trimmed.contains(';') {
        let action = trimmed.to_ascii_lowercase();
        state.active_actions.remove(&action);
        if matches!(action.as_str(), "+scores" | "+mapexpand") {
            let release_cmd = format!("-{}", &action[1..]);
            cmd_writer.write(ConsoleCommandEvent(release_cmd));
        }
    }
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
        state.active_actions.insert("+forward".to_owned());
        state.active_actions.insert("+moveleft".to_owned());
        state.active_actions.insert("+moveup".to_owned());
        state.active_actions.insert("+attack".to_owned());
        state.active_actions.insert("+sprint".to_owned());
        state.active_actions.insert("+leanleft".to_owned());
        state.active_actions.insert("+reload".to_owned());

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
}
