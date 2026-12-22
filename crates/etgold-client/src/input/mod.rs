//! Bevy 0.20 input capture, Quake keybind dispatch, and `UserCmd` generation.
//!
//! - [`keyboard`]: physical / layout-aware key translation (`in_physicalKeys`).
//! - [`gamepad`]: Bevy gamepads as `PAD0_*` keys and `j_*` analog axes.
//! - [`poll`]: keys, mouse and pads firing their binds into the command buffer.
//! - [`kbutton`]: `+action` buttons and the `+cmd` / `-cmd` commands keys send.
//! - [`state`]: view angles and `CL_CreateCmd` usercmd assembly.
//! - [`movement`]: pure `CL_CreateCmd` math (`m_filter`, turning, double tap, joystick).
//! - [`cursor`]: cursor lock while gameplay input is captured (`in_mouse`, `in_nograb`).
//! - [`pacing`]: `r_maxfps` / `com_maxfps*` frame pacing and `r_swapInterval` present mode.
//! - [`cvars`]: cvar / command registration.

pub mod binds;
pub mod controller;
pub mod cursor;
pub mod cvars;
pub mod gamepad;
pub mod kbutton;
pub mod keyboard;
pub mod movement;
pub mod pacing;
pub mod poll;
pub mod settings;
pub mod state;

use bevy::ecs::system::SystemParam;
use bevy::input::InputSystems;
use bevy::prelude::*;

use crate::cmd::CmdSystems;
use crate::ui::CvarStore;

pub use binds::{ControlScheme, InputKey, KeyBindTable, PadKey};
pub use controller::{
    ConnectedGamepadInfo, ControllerButtonPreset, ControllerGlyphStyle, ControllerRumbleQueue,
    GamepadTelemetry, StickLayout, apply_controller_button_preset, apply_stick_layout,
    friendly_action_label,
};
pub use gamepad::PadKeyInput;
pub use kbutton::{KBUTTON_NAMES, KButtons, bind_press_commands, bind_release_commands};
pub use keyboard::BindKeyInput;
pub use movement::{DoubleTapState, JoystickSettings, MouseFilter};
pub use pacing::{FramePhaseSummary, FramePhaseTelemetry};
pub use settings::{DEFAULT_SENSITIVITY, InputSettings};
pub use state::InputState;

/// Command text appended to the shared [`crate::cmd::CommandBuffer`] (`Cbuf_AddText`).
///
/// Keybinds, the console, menus and launch arguments all write this message; the text may
/// hold several `;` / newline separated commands and is executed in arrival order.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ConsoleCommandEvent(pub String);

/// System sets for input ordering.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub enum InputSets {
    /// `PreUpdate`: translate raw keyboard / gamepad state into bindable keys.
    Translate,
    /// `Update`: systems claiming gameplay keys outside the bind table (shoutcaster F1-F12,
    /// demo keys). Runs once [`InputState::capture_gameplay_input`] is final for the frame:
    /// after the UI capture sync and every menu / panel override, so nothing reads a value
    /// from before an overlay opened or closed.
    Gate,
    /// `Update`: `poll_input_system` firing binds, after [`Self::Gate`] and before
    /// [`CmdSystems::Execute`].
    Poll,
}

/// The gameplay keyboard gate shared by every system turning keys into gameplay actions outside
/// the bind table (shoutcaster F1-F12, demo playback keys), so they honour the same modal state
/// as the binds: the finalized [`InputState::capture_gameplay_input`] (in game with no console,
/// chat, Esc / Limbo menu, modal or panel open) and no quick-message menu reading hotkeys.
#[derive(SystemParam)]
pub struct GameplayKeyGate<'w> {
    state: Res<'w, InputState>,
    quick_message: Option<Res<'w, crate::ui::quickmessage::QuickMessageMenu>>,
}

impl GameplayKeyGate<'_> {
    /// Whether gameplay owns the keyboard this frame.
    #[must_use]
    pub fn keys_free(&self) -> bool {
        self.state.capture_gameplay_input
            && self
                .quick_message
                .as_deref()
                .is_none_or(|qm| qm.open.is_none())
    }
}

/// Orders the `Update` input sets: [`InputSets::Gate`] after every system that finalizes
/// [`InputState::capture_gameplay_input`] (the UI capture sync runs before each of them), then
/// [`InputSets::Poll`], then the command buffer.
fn configure_input_sets(app: &mut App) {
    app.configure_sets(
        Update,
        (
            InputSets::Gate
                .after(crate::ui::ingame_menu::release_gameplay_input_system)
                .after(crate::ui::debriefing::release_cursor_for_panels_system)
                .after(crate::ui::hud_editor::release_cursor_while_editing_system)
                .before(crate::demo_play::ui::demo_keys_system),
            InputSets::Poll
                .after(InputSets::Gate)
                .before(CmdSystems::Execute),
        ),
    );
}

/// Bevy plugin providing Quake keybinds, mouse-look, gamepads, cursor capture, frame pacing
/// and `UserCmd` assembly.
pub struct EtInputPlugin;

impl Plugin for EtInputPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<KeyBindTable>()
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<ControllerRumbleQueue>()
            .init_resource::<cursor::CursorRestart>()
            .add_message::<ConsoleCommandEvent>()
            .configure_sets(PreUpdate, InputSets::Translate.after(InputSystems))
            .add_systems(Startup, cvars::register_input_cvars_system)
            .add_systems(
                PreUpdate,
                (
                    sync_input_settings_system,
                    keyboard::translate_keyboard_system,
                    gamepad::poll_gamepads_system,
                    poll::track_desktop_input,
                )
                    .chain()
                    .in_set(InputSets::Translate),
            )
            .add_systems(
                Update,
                (
                    poll::poll_input_system.in_set(InputSets::Poll),
                    // The offline free-cam flies with this frame's usercmd and view angles.
                    build_usercmd_system
                        .after(CmdSystems::Execute)
                        .before(crate::render::freecam_movement_system),
                    cursor::input_local_commands_system.after(CmdSystems::Execute),
                    controller::gamepad_rumble_system.after(build_usercmd_system),
                ),
            )
            .add_systems(
                PostUpdate,
                cursor::cursor_grab_system.after(crate::bridge::world::sync_live_camera_system),
            )
            .add_plugins(pacing::FramePacingPlugin);
        #[cfg(target_os = "macos")]
        app.add_systems(
            PostUpdate,
            cursor::macos_cursor_system.after(cursor::cursor_grab_system),
        );
        configure_input_sets(app);
    }
}

/// Mirrors input cvars into [`InputSettings`] whenever the cvar store changes.
fn sync_input_settings_system(cvars: Option<Res<CvarStore>>, mut settings: ResMut<InputSettings>) {
    if let Some(cvars) = cvars
        && cvars.is_changed()
    {
        let mut next = *settings;
        next.sync_from_cvars(&cvars.0);
        if next != *settings {
            *settings = next;
        }
    }
}

/// Assembles the frame's usercmd after the command buffer has updated the buttons.
fn build_usercmd_system(
    mut state: ResMut<InputState>,
    settings: Res<InputSettings>,
    screen: Option<Res<State<crate::ui::state::UiScreen>>>,
) {
    let in_game = screen.is_none_or(|s| *s.get() == crate::ui::state::UiScreen::InGame);
    state.key_catcher_active = in_game && !state.capture_gameplay_input;
    let frame_msec = state.frame_msec;
    state.last_user_cmd = state.create_cmd(&settings, frame_msec);
    state.buttons.clear_was_pressed();
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::buttons;

    #[test]
    fn button_talk_is_set_while_a_key_catcher_owns_input_in_game() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .add_systems(Update, build_usercmd_system);
        let talk = |app: &mut App, captured: bool| {
            app.world_mut()
                .resource_mut::<InputState>()
                .capture_gameplay_input = captured;
            app.update();
            let bits = app.world().resource::<InputState>().last_user_cmd.buttons;
            bits & buttons::BUTTON_TALK != 0
        };
        // Console, Limbo, Esc menu or chat open in game.
        assert!(talk(&mut app, false));
        assert!(!talk(&mut app, true));
        // Chat keeps it even if a caller left capture on.
        app.world_mut().resource_mut::<InputState>().talking = true;
        assert!(talk(&mut app, true));
    }

    #[test]
    fn gameplay_key_gate_follows_capture_and_quick_message_menu() {
        use bevy::ecs::system::RunSystemOnce;

        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<crate::ui::quickmessage::QuickMessageMenu>();
        let free = |app: &mut App| {
            app.world_mut()
                .run_system_once(|gate: GameplayKeyGate| gate.keys_free())
                .unwrap()
        };
        assert!(
            !free(&mut app),
            "uncaptured (menu / console) keys are not free"
        );
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        assert!(free(&mut app));
        app.world_mut()
            .resource_mut::<crate::ui::quickmessage::QuickMessageMenu>()
            .open = Some("main".to_owned());
        assert!(!free(&mut app), "quick-message menu owns the keys");
    }
}
