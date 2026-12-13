//! `poll_input_system`: samples keys, mouse and gamepads and fires their binds into the
//! command buffer (`CL_KeyEvent`, `CL_MouseEvent`).

use bevy::ecs::system::SystemParam;
use bevy::input::mouse::{AccumulatedMouseMotion, AccumulatedMouseScroll, MouseScrollUnit};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::kbutton::{bind_press_commands, bind_release_commands};
use super::{
    BindKeyInput, ConsoleCommandEvent, GamepadTelemetry, InputKey, InputSettings, InputState,
    KeyBindTable, PadKey, PadKeyInput, cursor, gamepad,
};
use crate::ui::CvarStore;
use crate::ui::console::ConsoleKeysCache;

/// Pixels of pixel-unit scrolling per `MWHEELUP` / `MWHEELDOWN` notch.
///
/// Wayland/libinput and macOS report discrete physical mouse-wheel detents as `15` px pixel
/// scrolls, so `15.0` fires a single scroll-wheel `+moveup` jump immediately on the first click
/// while still accumulating fine touchpad motion cleanly.
const PIXELS_PER_WHEEL_NOTCH: f32 = 15.0;
/// Most wheel notches fired in one frame.
const MAX_WHEEL_NOTCHES: i32 = 4;

/// Fractional wheel steps, shared by bound commands and the expanded map.
pub(crate) fn wheel_steps(unit: MouseScrollUnit, delta_y: f32) -> f32 {
    match unit {
        MouseScrollUnit::Line => delta_y,
        MouseScrollUnit::Pixel => delta_y / PIXELS_PER_WHEEL_NOTCH,
    }
}

/// Turns [`AccumulatedMouseScroll`] into discrete wheel notches: one per line, or one per
/// [`PIXELS_PER_WHEEL_NOTCH`] pixels, carrying sub-notch remainders over (and dropping them when
/// the direction flips) so smooth touchpad or high-resolution scrolling does not fire a wheel
/// bind every frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct WheelNotches {
    remainder: f32,
}

impl WheelNotches {
    /// Feeds one frame of vertical scroll; returns signed notches (`> 0` up, `< 0` down).
    fn feed(&mut self, unit: MouseScrollUnit, delta_y: f32) -> i32 {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return 0;
        }
        let notches = wheel_steps(unit, delta_y);
        if self.remainder != 0.0 && self.remainder.signum() != notches.signum() {
            self.remainder = 0.0;
        }
        self.remainder += notches;
        let whole = self.remainder.trunc();
        self.remainder -= whole;
        (whole as i32).clamp(-MAX_WHEEL_NOTCHES, MAX_WHEEL_NOTCHES)
    }

    /// Drops any partial notch (menus took the wheel).
    fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

/// UI state consulted by the console keys and hold-to-view scoreboard scrolling in
/// [`poll_input_system`].
#[derive(SystemParam)]
pub(super) struct ConsoleKeyContext<'w, 's> {
    /// `cl_consoleKeys`.
    cvars: Option<Res<'w, CvarStore>>,
    /// Console keys never toggle while the keybind remapper is listening.
    settings_draft: Option<Res<'w, crate::ui::settings::SettingsDraft>>,
    /// Hold-to-view scoreboard steals scroll wheel / PageUp / PageDown without dropping gameplay
    /// capture (so movement stays live and releasing `Tab` still sends `-scores`).
    overlays: Option<Res<'w, crate::ui::UiOverlays>>,
    automap: Option<Res<'w, crate::ui::command_map::AutomapState>>,
    /// Intermission debriefing hides the live Tab scoreboard.
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    /// `cl_consoleKeys` parsed once per cvar generation.
    keys_cache: Local<'s, ConsoleKeysCache>,
}

impl ConsoleKeyContext<'_, '_> {
    /// Extra keys from `cl_consoleKeys` (Backquote is always a console key).
    fn console_keys(&mut self) -> &[KeyCode] {
        self.keys_cache.get(self.cvars.as_deref().map(|c| &c.0))
    }

    fn remapping(&self) -> bool {
        self.settings_draft
            .as_deref()
            .is_some_and(crate::ui::settings::SettingsDraft::is_listening_for_remap)
    }

    fn scoreboard_scroll_active(&self) -> bool {
        self.overlays.as_deref().is_some_and(|o| o.show_scoreboard)
            && !self.debriefing.as_deref().is_some_and(|d| d.intermission)
    }
}

/// Mouse-capture bookkeeping kept by [`poll_input_system`] between frames.
#[derive(Debug, Default)]
pub(super) struct MouseCaptureTracker {
    /// Whether the mouse drove the view on the previous frame.
    active: bool,
    /// `in_raw 0`: the cursor has been warped to the centre since capture began.
    warped: bool,
    /// Whether gameplay owned the keyboard on the previous frame.
    captured: bool,
    /// Sub-notch scroll carried between frames.
    wheel: WheelNotches,
}

/// `CL_KeyDownEvent` console keys: the hardcoded console key (Backquote), the `cl_consoleKeys`
/// extras and Shift+Esc toggle the console and are removed from `pressed`, so they never also
/// fire their binds (`bind F12 toggleconsole` cannot double-toggle). Returns whether to toggle.
fn take_console_toggle(
    pressed: &mut Vec<InputKey>,
    console_keys: &[KeyCode],
    shift: bool,
    remapping: bool,
) -> bool {
    let is_console_key = |key: &InputKey| match *key {
        InputKey::Key(code) => {
            code == KeyCode::Backquote
                || console_keys.contains(&code)
                || (shift && code == KeyCode::Escape)
        }
        _ => false,
    };
    let before = pressed.len();
    pressed.retain(|key| !is_console_key(key));
    // The keybind remapper owns every key while listening.
    pressed.len() != before && !remapping
}

/// Resolve device hints before menu input, including wheel-only and slow mouse movement.
/// Never discard gameplay binds or their releases when the most recent device changes.
pub(super) fn track_desktop_input(
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    scroll: Res<AccumulatedMouseScroll>,
    mut telemetry: ResMut<GamepadTelemetry>,
    mut travel: Local<Vec2>,
) {
    if !telemetry.last_input_was_gamepad {
        *travel = Vec2::ZERO;
        return;
    }
    *travel += motion.delta;
    if keys.get_just_pressed().next().is_some()
        || buttons.get_just_pressed().next().is_some()
        || scroll.delta != Vec2::ZERO
        || travel.length_squared() >= 4.0
    {
        telemetry.last_input_was_gamepad = false;
        *travel = Vec2::ZERO;
    }
}

/// Samples keys, mouse and gamepads, queueing bound commands into the command buffer.
#[allow(clippy::too_many_arguments)]
pub(super) fn poll_input_system(
    real_time: Res<Time<Real>>,
    bind_keys: Res<BindKeyInput>,
    pad_keys: Res<PadKeyInput>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mouse_motion: Res<AccumulatedMouseMotion>,
    mouse_scroll: Res<AccumulatedMouseScroll>,
    binds: Res<KeyBindTable>,
    settings: Res<InputSettings>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut tracker: Local<MouseCaptureTracker>,
    mut state: ResMut<InputState>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    shoutcaster: Option<Res<crate::ui::shoutcaster::ShoutcasterState>>,
    mut console_ctx: ConsoleKeyContext<'_, '_>,
) {
    state.advance_frame_time(real_time.elapsed().as_millis() as u64);

    // An unfocused window never drives gameplay (`IN_DeactivateMouse` on focus loss): raw
    // device deltas and gamepads may still arrive on some platforms.
    let focused = windows.iter().next().is_none_or(|w| w.focused);
    let capture = state.capture_gameplay_input && focused;
    // The map takes only the mouse. Keep movement and all key-up events live, including
    // the release of a mouse button bound to +mapexpand. Binds execute later this frame.
    let map_mouse = console_ctx.automap.as_ref().is_some_and(|m| m.expanded)
        || bind_keys.keys.get_just_pressed().any(|&code| {
            binds
                .get(InputKey::Key(code))
                .is_some_and(|b| b.trim().eq_ignore_ascii_case("+mapexpand"))
        });
    let mouse_active = capture && settings.mouse_enabled() && !map_mouse;
    if mouse_active != tracker.active {
        // Capture / focus transition: drop stale motion and `m_filter` history so nothing
        // from before a menu or Alt-Tab leaks into the view, and re-centre afresh.
        tracker.active = mouse_active;
        tracker.warped = false;
        state.mouse_filter.reset();
        state.pending_mouse = Vec2::ZERO;
    }
    if mouse_active {
        let delta = if cursor::uses_cursor_warp(&settings, cursor::cursor_warp_supported()) {
            // `in_raw 0`: OS-accelerated cursor motion, re-centred every frame.
            windows.single_mut().map_or(Vec2::ZERO, |mut window| {
                cursor::recenter_cursor(&mut window, &mut tracker.warped)
            })
        } else {
            tracker.warped = false;
            if cursor::should_recenter_raw_cursor(&settings, cursor::is_x11_session())
                && let Ok(mut window) = windows.single_mut()
            {
                cursor::recenter_cursor_only(&mut window);
            }
            mouse_motion.delta
        };
        state.pending_mouse += delta;
    }
    // Like `CL_KeyEvent`, presses only fire bindings in gameplay, while `+cmd` releases are
    // always sent so nothing sticks.
    let mut pressed: Vec<InputKey> = Vec::new();
    let mut released: Vec<InputKey> = Vec::new();
    if tracker.captured && !capture {
        // `Key_ClearStates` once when a menu / console / focus loss takes the keyboard, so a
        // `+forward` typed at the open console is not wiped on the next frame. Every held key
        // gets its key-up event, so UI holds (`+scores`, `+mapexpand`, `+stats`, `+topshots`,
        // `+objectives`) close like the movement buttons instead of sticking open.
        state.clear_held_actions();
        // Only keys whose press already ran its binding (held from earlier frames).
        released.extend(held_keys_to_release(
            bind_keys
                .keys
                .get_pressed()
                .filter(|&&c| !bind_keys.keys.just_pressed(c))
                .map(|&c| InputKey::Key(c)),
            mouse_buttons
                .get_pressed()
                .filter(|&&b| !mouse_buttons.just_pressed(b))
                .map(|&b| InputKey::Mouse(b).canonical()),
            pad_keys
                .0
                .get_pressed()
                .filter(|&&p| !pad_keys.0.just_pressed(p))
                .map(|&p| InputKey::Pad(p)),
        ));
    }
    tracker.captured = capture;

    pressed.extend(bind_keys.keys.get_just_pressed().map(|&c| InputKey::Key(c)));
    released.extend(
        bind_keys
            .keys
            .get_just_released()
            .map(|&c| InputKey::Key(c)),
    );
    if !map_mouse {
        pressed.extend(
            mouse_buttons
                .get_just_pressed()
                .map(|&b| InputKey::Mouse(b).canonical()),
        );
    }
    released.extend(
        mouse_buttons
            .get_just_released()
            .map(|&b| InputKey::Mouse(b).canonical()),
    );
    // The wheel has no hold: each notch presses and releases in the same frame.
    // While the Tab scoreboard is held open, the wheel scrolls the player list instead of firing
    // gameplay wheel binds (`weapnext` / `weapprev` / `+moveup`).
    let scoreboard_scroll = console_ctx.scoreboard_scroll_active();
    let notches = if capture && !scoreboard_scroll && !map_mouse {
        tracker.wheel.feed(mouse_scroll.unit, mouse_scroll.delta.y)
    } else {
        tracker.wheel.reset();
        0
    };
    let wheel = if notches > 0 {
        InputKey::WheelUp
    } else {
        InputKey::WheelDown
    };
    for _ in 0..notches.unsigned_abs() {
        pressed.push(wheel);
        released.push(wheel);
    }
    pressed.extend(pad_keys.0.get_just_pressed().map(|&p| InputKey::Pad(p)));
    released.extend(pad_keys.0.get_just_released().map(|&p| InputKey::Pad(p)));

    // Console keys work regardless of UI focus and never early-return, so same-frame releases
    // and mouse motion above are still processed.
    if !pressed.is_empty() {
        let shift = bind_keys
            .keys
            .any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
        let remapping = console_ctx.remapping();
        let console_keys = console_ctx.console_keys();
        if take_console_toggle(&mut pressed, console_keys, shift, remapping) {
            cmd_writer.write(ConsoleCommandEvent("toggleconsole".to_owned()));
        }
    }

    let suppressed = |key: InputKey, command: &str| matches!(key, InputKey::Pad(pad) if gamepad::is_analog_translated(pad, command, &settings.joy));
    // A shoutcaster's F1-F12 follow players instead of firing their binds
    // (`CGAME_EVENT_SHOUTCAST`).
    if shoutcaster.is_some_and(|sc| sc.follow_keys_active) {
        pressed.retain(|key| !is_function_key(*key));
    }
    if scoreboard_scroll {
        pressed.retain(|key| !is_scoreboard_scroll_key(*key));
    }
    if capture {
        for key in pressed {
            if let Some(command) = binds.get(key)
                && !suppressed(key, command)
            {
                for line in bind_press_commands(command, key.to_quake_name()) {
                    cmd_writer.write(ConsoleCommandEvent(line));
                }
            }
        }
    }
    for key in released {
        if let Some(command) = binds.get(key)
            && !suppressed(key, command)
        {
            for line in bind_release_commands(command, key.to_quake_name()) {
                cmd_writer.write(ConsoleCommandEvent(line));
            }
        }
    }
}

/// Keys still held when the keyboard leaves gameplay (`Key_ClearStates`): each is released so
/// its `+cmd` bindings get their `-cmd`.
fn held_keys_to_release(
    keys: impl Iterator<Item = InputKey>,
    mouse: impl Iterator<Item = InputKey>,
    pads: impl Iterator<Item = InputKey>,
) -> Vec<InputKey> {
    let mut held: Vec<InputKey> = Vec::new();
    for key in keys.chain(mouse).chain(pads) {
        if !held.contains(&key) {
            held.push(key);
        }
    }
    held
}

/// Keys used to page through the live hold-to-view scoreboard.
fn is_scoreboard_scroll_key(key: InputKey) -> bool {
    matches!(
        key,
        InputKey::Key(KeyCode::PageUp | KeyCode::PageDown | KeyCode::Home | KeyCode::End)
            | InputKey::Pad(PadKey::DpadUp | PadKey::DpadDown)
    )
}

/// `F1`-`F12`, which shoutcasters use to follow listed players.
fn is_function_key(key: InputKey) -> bool {
    matches!(
        key,
        InputKey::Key(
            KeyCode::F1
                | KeyCode::F2
                | KeyCode::F3
                | KeyCode::F4
                | KeyCode::F5
                | KeyCode::F6
                | KeyCode::F7
                | KeyCode::F8
                | KeyCode::F9
                | KeyCode::F10
                | KeyCode::F11
                | KeyCode::F12
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputSets;
    use crate::input::movement::MouseFilter;

    fn poll_app() -> App {
        let mut app = poll_resources_app();
        app.add_systems(Update, poll_input_system);
        app
    }

    /// The resources `poll_input_system` needs, with gameplay input captured.
    fn poll_resources_app() -> App {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<BindKeyInput>()
            .init_resource::<PadKeyInput>()
            .init_resource::<ButtonInput<MouseButton>>()
            .init_resource::<AccumulatedMouseMotion>()
            .init_resource::<AccumulatedMouseScroll>()
            .insert_resource(KeyBindTable::default_et())
            .init_resource::<InputSettings>()
            .init_resource::<InputState>()
            .init_resource::<GamepadTelemetry>()
            .init_resource::<CvarStore>()
            .add_message::<ConsoleCommandEvent>();
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app
    }

    #[test]
    fn desktop_input_switches_prompts_on_scroll_or_accumulated_motion() {
        let mut app = poll_resources_app();
        app.init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, track_desktop_input);
        app.world_mut()
            .resource_mut::<GamepadTelemetry>()
            .last_input_was_gamepad = true;
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::X;
        app.update();
        assert!(
            app.world()
                .resource::<GamepadTelemetry>()
                .last_input_was_gamepad
        );
        app.update();
        assert!(
            !app.world()
                .resource::<GamepadTelemetry>()
                .last_input_was_gamepad
        );
        app.world_mut()
            .resource_mut::<GamepadTelemetry>()
            .last_input_was_gamepad = true;
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::ZERO;
        app.world_mut()
            .resource_mut::<AccumulatedMouseScroll>()
            .delta = Vec2::Y;
        app.update();
        assert!(
            !app.world()
                .resource::<GamepadTelemetry>()
                .last_input_was_gamepad
        );
    }

    fn forward_held(app: &App) -> bool {
        let state = app.world().resource::<InputState>();
        state.buttons.is_active("+forward")
    }

    /// One frame of physical key events (`translate_keyboard_system` clears edges first).
    fn key_frame(app: &mut App, events: &[(KeyCode, bool)]) -> Vec<String> {
        let mut input = app.world_mut().resource_mut::<BindKeyInput>();
        input.keys.clear();
        for &(code, down) in events {
            input.apply(code, &bevy::input::keyboard::Key::Dead(None), down, true);
        }
        app.update();
        app.world()
            .resource::<Messages<ConsoleCommandEvent>>()
            .iter_current_update_messages()
            .map(|ev| ev.0.clone())
            .collect()
    }

    fn toggles(sent: &[String]) -> usize {
        sent.iter().filter(|c| *c == "toggleconsole").count()
    }

    #[test]
    fn expanded_map_takes_mouse_but_keeps_movement_and_release() {
        let mut app = poll_app();
        app.init_resource::<crate::ui::command_map::AutomapState>();
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::splat(42.0);
        app.world_mut()
            .resource_mut::<AccumulatedMouseScroll>()
            .delta = Vec2::Y * 30.0;
        app.world_mut()
            .resource_mut::<ButtonInput<MouseButton>>()
            .press(MouseButton::Left);
        let sent = key_frame(&mut app, &[(KeyCode::KeyG, true)]);
        assert_eq!(sent, [r#"+mapexpand "G""#]);
        app.world_mut()
            .resource_mut::<crate::ui::command_map::AutomapState>()
            .expanded = true;
        let sent = key_frame(&mut app, &[(KeyCode::KeyW, true), (KeyCode::KeyG, false)]);
        assert_eq!(sent, [r#"+forward "W""#, r#"-mapexpand "G""#]);
        assert_eq!(
            app.world().resource::<InputState>().pending_mouse,
            Vec2::ZERO
        );
    }

    #[test]
    fn losing_capture_releases_held_ui_overlay_binds() {
        // `Key_ClearStates`: Tab / G / Alt held when the console or a menu takes the keyboard
        // get their key-up, so `+scores` / `+mapexpand` / `+stats` never stick open (#264).
        let mut app = poll_app();
        let sent = key_frame(
            &mut app,
            &[
                (KeyCode::Tab, true),
                (KeyCode::KeyG, true),
                (KeyCode::AltLeft, true),
            ],
        );
        assert_eq!(sent.len(), 3, "{sent:?}");
        // Still held (no new events) while a modal opens.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        let sent = key_frame(&mut app, &[]);
        for release in ["-scores \"TAB\"", "-mapexpand \"G\"", "-stats \"ALT\""] {
            assert!(sent.iter().any(|c| c == release), "{release}: {sent:?}");
        }
        // Once only: the next frame sends nothing more.
        assert!(key_frame(&mut app, &[]).is_empty());
    }

    #[test]
    fn console_key_keeps_same_frame_releases() {
        let mut app = poll_app();
        let sent = key_frame(&mut app, &[(KeyCode::Tab, true)]);
        assert_eq!(sent, vec!["+scores \"TAB\"".to_owned()]);
        // `~` pressed on the frame TAB is released: the console toggles exactly once (its
        // `bind ~ toggleconsole` does not fire as well) and `-scores` still goes out.
        let tab_up_tilde_down = [(KeyCode::Tab, false), (KeyCode::Backquote, true)];
        let sent = key_frame(&mut app, &tab_up_tilde_down);
        assert_eq!(toggles(&sent), 1, "{sent:?}");
        assert!(sent.contains(&"-scores \"TAB\"".to_owned()), "{sent:?}");
    }

    #[test]
    fn cl_console_keys_toggle_once_and_suppress_binds() {
        let mut app = poll_app();
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            let _ = cvars
                .0
                .register("cl_consoleKeys", "F12", etgold_cvar::CvarFlags::ARCHIVE);
        }
        let mut binds = app.world_mut().resource_mut::<KeyBindTable>();
        binds.bind(InputKey::Key(KeyCode::F12), "toggleconsole");
        binds.bind(InputKey::Key(KeyCode::F11), "+attack");
        let sent = key_frame(&mut app, &[(KeyCode::F12, true)]);
        assert_eq!(sent, vec!["toggleconsole".to_owned()]);

        // A console key bound to something else never fires that bind.
        let mut cvars = app.world_mut().resource_mut::<CvarStore>();
        let _ = cvars.0.set("cl_consoleKeys", "F11");
        let sent = key_frame(&mut app, &[(KeyCode::F12, false), (KeyCode::F11, true)]);
        assert_eq!(sent, vec!["toggleconsole".to_owned()]);
    }

    #[test]
    fn shift_escape_toggles_console_once_unless_remapping() {
        let mut app = poll_app();
        key_frame(&mut app, &[(KeyCode::ShiftLeft, true)]);
        let sent = key_frame(&mut app, &[(KeyCode::Escape, true)]);
        assert_eq!(toggles(&sent), 1, "{sent:?}");
        // Plain Esc is not a console key.
        key_frame(&mut app, &[(KeyCode::ShiftLeft, false)]);
        key_frame(&mut app, &[(KeyCode::Escape, false)]);
        let sent = key_frame(&mut app, &[(KeyCode::Escape, true)]);
        assert_eq!(toggles(&sent), 0, "{sent:?}");

        // The keybind remapper owns the console key while listening.
        app.insert_resource(crate::ui::settings::SettingsDraft {
            listening_for_command: Some("+forward".to_owned()),
            ..Default::default()
        });
        let sent = key_frame(&mut app, &[(KeyCode::Backquote, true)]);
        assert_eq!(toggles(&sent), 0, "{sent:?}");
    }

    #[test]
    fn unfocused_window_ignores_mouse_and_binds_and_resets_filter() {
        let mut app = poll_app();
        app.world_mut().resource_mut::<InputSettings>().m_filter = true;
        let win = app
            .world_mut()
            .spawn((PrimaryWindow, Window::default()))
            .id();
        app.world_mut()
            .resource_mut::<AccumulatedMouseMotion>()
            .delta = Vec2::new(40.0, 0.0);
        key_frame(&mut app, &[]);
        assert_eq!(
            app.world().resource::<InputState>().pending_mouse,
            Vec2::new(40.0, 0.0)
        );
        // `build_usercmd_system` consumes the motion into the `m_filter` history.
        {
            let mut state = app.world_mut().resource_mut::<InputState>();
            let settings = InputSettings {
                m_filter: true,
                ..InputSettings::default()
            };
            state.create_cmd(&settings, 8);
            assert_ne!(state.mouse_filter, MouseFilter::default());
        }

        // Alt-Tab: raw deltas and key presses no longer reach gameplay; history is dropped.
        app.world_mut().get_mut::<Window>(win).unwrap().focused = false;
        let sent = key_frame(&mut app, &[(KeyCode::KeyW, true)]);
        assert!(sent.is_empty(), "{sent:?}");
        let state = app.world().resource::<InputState>();
        assert_eq!(state.pending_mouse, Vec2::ZERO);
        assert_eq!(state.mouse_filter, MouseFilter::default());
        assert!(!state.buttons.any_down_this_frame());
    }

    #[test]
    fn console_typed_actions_survive_while_uncaptured_and_keys_clear_on_capture_loss() {
        let mut app = poll_app();
        key_frame(&mut app, &[(KeyCode::KeyW, true)]);
        app.world_mut()
            .resource_mut::<InputState>()
            .buttons
            .key_down("+forward", Some("W"));
        // The console opens: W's hold is released once, on the transition.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        key_frame(&mut app, &[]);
        assert!(!forward_held(&app));
        // `+forward` typed at the console stays held on later uncaptured frames...
        app.world_mut()
            .resource_mut::<InputState>()
            .buttons
            .key_down("+forward", None);
        for _ in 0..3 {
            key_frame(&mut app, &[]);
        }
        assert!(forward_held(&app));
        // ...and after the console closes.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        key_frame(&mut app, &[(KeyCode::KeyW, false)]);
        assert!(forward_held(&app));
    }

    #[test]
    fn capture_overrides_run_before_poll_in_the_same_frame() {
        let mut app = poll_resources_app();
        super::super::configure_input_sets(&mut app);
        app.init_resource::<crate::ui::ingame_menu::IngameMenuState>()
            .add_systems(
                Update,
                (
                    crate::ui::ingame_menu::release_gameplay_input_system,
                    poll_input_system.in_set(InputSets::Poll),
                ),
            );
        for _ in 0..8 {
            // The Esc menu opened since the last frame: W must not leak into gameplay.
            app.world_mut()
                .resource_mut::<crate::ui::ingame_menu::IngameMenuState>()
                .open = true;
            app.world_mut()
                .resource_mut::<InputState>()
                .capture_gameplay_input = true;
            let sent = key_frame(&mut app, &[(KeyCode::KeyW, true)]);
            assert!(sent.is_empty(), "{sent:?}");
            key_frame(&mut app, &[(KeyCode::KeyW, false)]);
        }
    }

    #[test]
    fn pixel_scroll_accumulates_to_whole_notches() {
        let mut wheel = WheelNotches::default();
        // Smooth touchpad scrolling: 5 px per frame is one notch every three frames.
        let fired: Vec<i32> = (0..6)
            .map(|_| wheel.feed(MouseScrollUnit::Pixel, -5.0))
            .collect();
        assert_eq!(fired, vec![0, 0, -1, 0, 0, -1]);
        // A single Wayland/macOS discrete wheel detent (15 px) fires immediately.
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 15.0), 1);
        // A direction change drops the partial notch; line units are one notch per line.
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, -10.0), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 10.0), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Pixel, 5.0), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 1.0), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, -2.0), -2);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 0.4), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 0.6), 1);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, f32::NAN), 0);
        assert_eq!(wheel.feed(MouseScrollUnit::Line, 50.0), MAX_WHEEL_NOTCHES);
    }

    #[test]
    fn touchpad_scroll_does_not_fire_wheel_binds_every_frame() {
        let mut app = poll_app();
        let mut weapnext = 0;
        for _ in 0..6 {
            app.insert_resource(AccumulatedMouseScroll {
                unit: MouseScrollUnit::Pixel,
                delta: Vec2::new(0.0, -5.0),
            });
            let sent = key_frame(&mut app, &[]);
            weapnext += sent.iter().filter(|c| *c == "weapnext").count();
        }
        assert_eq!(weapnext, 2);
        // A mouse wheel notch still fires at once.
        app.insert_resource(AccumulatedMouseScroll {
            unit: MouseScrollUnit::Line,
            delta: Vec2::new(0.0, 1.0),
        });
        assert_eq!(key_frame(&mut app, &[]), vec!["weapprev".to_owned()]);
    }

    #[test]
    fn scoreboard_open_suppresses_wheel_weapon_binds_while_keeping_movement() {
        let mut app = poll_app();
        app.init_resource::<crate::ui::UiOverlays>();
        app.world_mut()
            .resource_mut::<crate::ui::UiOverlays>()
            .show_scoreboard = true;
        app.insert_resource(AccumulatedMouseScroll {
            unit: MouseScrollUnit::Line,
            delta: Vec2::new(0.0, -2.0),
        });
        let sent = key_frame(&mut app, &[(KeyCode::KeyW, true)]);
        assert!(sent.iter().any(|c| c == "+forward \"W\""), "{sent:?}");
        assert!(
            !sent.iter().any(|c| c == "weapnext" || c == "weapprev"),
            "wheel binds must not fire while Tab scoreboard is held: {sent:?}"
        );
    }
}
