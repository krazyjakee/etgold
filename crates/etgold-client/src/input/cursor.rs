//! Cursor capture (`IN_ActivateMouse` / `IN_DeactivateMouse` in ET:Legacy `sdl_input.c`).
//!
//! While gameplay input is captured the cursor is locked and hidden without needing a click;
//! `in_nograb 1` or `in_mouse 0` leave it free. `in_raw 0` confines the cursor instead and
//! reads OS-accelerated pointer motion by re-centring it every frame. `in_restart` re-applies
//! the grab and clears key / filter state.

use bevy::input::gamepad::Gamepad;
use bevy::prelude::*;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow};

use super::{BindKeyInput, InputSettings, InputState, PadKeyInput};
use crate::cmd::LocalCommandEvent;
use crate::ui::ConsoleState;

/// Desired cursor state for gameplay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPolicy {
    /// Grab mode to apply.
    pub grab_mode: CursorGrabMode,
    /// Whether the cursor is visible.
    pub visible: bool,
}

/// What the cursor should be while `capture` is `true`; `None` leaves it to other systems.
#[must_use]
pub fn gameplay_cursor_policy(capture: bool, settings: &InputSettings) -> Option<CursorPolicy> {
    if !capture {
        return None;
    }
    if !settings.mouse_enabled() || settings.in_nograb {
        return Some(CursorPolicy {
            grab_mode: CursorGrabMode::None,
            visible: true,
        });
    }
    Some(CursorPolicy {
        grab_mode: if settings.raw_input {
            CursorGrabMode::Locked
        } else {
            CursorGrabMode::Confined
        },
        visible: false,
    })
}

/// Forces the cursor to be re-applied on the next frame (`in_restart`).
#[derive(Resource, Debug, Default)]
pub struct CursorRestart(pub bool);

/// Registers the cursor grab system.
pub struct CursorGrabPlugin;

impl Plugin for CursorGrabPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CursorRestart>().add_systems(
            PostUpdate,
            cursor_grab_system.after(crate::bridge::world::sync_live_camera_system),
        );
    }
}

/// `PostUpdate`: locks and hides the cursor whenever gameplay input is captured, and
/// releases it once when capture ends (menus, console) so menus get a pointer back.
fn cursor_grab_system(
    state: Res<InputState>,
    settings: Res<InputSettings>,
    mut restart: ResMut<CursorRestart>,
    mut cursor: Query<&mut CursorOptions, With<PrimaryWindow>>,
    mut was_captured: Local<bool>,
) {
    let Ok(mut options) = cursor.single_mut() else {
        return;
    };
    let capture = state.capture_gameplay_input;
    let policy = gameplay_cursor_policy(capture, &settings).or_else(|| {
        // Leaving gameplay: free the cursor once, then leave it to the free-cam / UI.
        (*was_captured || restart.0).then_some(CursorPolicy {
            grab_mode: CursorGrabMode::None,
            visible: true,
        })
    });
    *was_captured = capture;
    let force = std::mem::take(&mut restart.0);
    if let Some(policy) = policy
        && (force || options.grab_mode != policy.grab_mode || options.visible != policy.visible)
    {
        options.grab_mode = policy.grab_mode;
        options.visible = policy.visible;
    }
}

/// `in_raw 0`: returns the cursor's offset from the window centre and warps it back.
///
/// `warped` is `false` on the first frame after capture starts, when the offset is stale.
pub fn recenter_cursor(window: &mut Window, warped: &mut bool) -> Vec2 {
    let center = window.size() * 0.5;
    let delta = match window.cursor_position() {
        Some(pos) if *warped => pos - center,
        _ => Vec2::ZERO,
    };
    if window.cursor_position() != Some(center) {
        window.set_cursor_position(Some(center));
    }
    *warped = true;
    delta
}

/// Handles `in_restart` and `joystickInfo`, dispatched by the command buffer.
#[allow(clippy::too_many_arguments)]
pub fn input_local_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    settings: Res<InputSettings>,
    pads: Query<(Entity, &Gamepad, Option<&Name>)>,
    mut state: ResMut<InputState>,
    mut keys: ResMut<BindKeyInput>,
    mut pad_keys: ResMut<PadKeyInput>,
    mut restart: ResMut<CursorRestart>,
    console: Option<ResMut<ConsoleState>>,
) {
    let mut console = console;
    for ev in reader.read() {
        match ev.name().as_str() {
            "in_restart" => {
                keys.release_all();
                pad_keys.0.release_all();
                state.clear_held_actions();
                state.mouse_filter.reset();
                state.pending_mouse = Vec2::ZERO;
                restart.0 = true;
            }
            "joystickinfo" => {
                if let Some(console) = console.as_mut() {
                    for line in super::gamepad::joystick_info_lines(&pads, &settings.joy) {
                        console.push_line(line);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gameplay_locks_cursor_unless_disabled() {
        let settings = InputSettings::default();
        assert_eq!(gameplay_cursor_policy(false, &settings), None);
        assert_eq!(
            gameplay_cursor_policy(true, &settings),
            Some(CursorPolicy {
                grab_mode: CursorGrabMode::Locked,
                visible: false
            })
        );
        let nograb = InputSettings {
            in_nograb: true,
            ..settings
        };
        assert_eq!(
            gameplay_cursor_policy(true, &nograb).map(|p| p.grab_mode),
            Some(CursorGrabMode::None)
        );
        let no_mouse = InputSettings {
            in_mouse: 0,
            ..settings
        };
        assert_eq!(
            gameplay_cursor_policy(true, &no_mouse).map(|p| p.visible),
            Some(true)
        );
        let accelerated = InputSettings {
            raw_input: false,
            ..settings
        };
        assert_eq!(
            gameplay_cursor_policy(true, &accelerated).map(|p| p.grab_mode),
            Some(CursorGrabMode::Confined)
        );
    }
}
