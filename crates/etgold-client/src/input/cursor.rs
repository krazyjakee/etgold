//! Cursor capture (`IN_ActivateMouse` / `IN_DeactivateMouse` in ET:Legacy `sdl_input.c`).
//!
//! While gameplay input is captured the cursor is locked and hidden without needing a click;
//! `in_nograb 1` or `in_mouse 0` leave it free. `in_raw 0` confines the cursor instead and
//! reads OS-accelerated pointer motion by re-centring it every frame (falling back to raw
//! deltas where warping is unsupported, i.e. Wayland). Losing window focus releases the grab
//! and re-applies it on refocus. `in_restart` re-applies the grab and clears key / filter state.

use std::sync::OnceLock;

use bevy::input::gamepad::Gamepad;
use bevy::prelude::*;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow, WindowMode};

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

/// Whether the windowing backend can warp a merely confined cursor. Wayland only honours
/// `set_cursor_position` for a locked pointer (which then stops reporting absolute motion), so
/// `in_raw 0` cannot re-centre the cursor there.
#[must_use]
pub fn cursor_warp_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let wayland = cfg!(all(
            unix,
            not(target_vendor = "apple"),
            not(target_os = "android")
        )) && ["WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()));
        !wayland
    })
}

/// Whether the client is running on a Linux/BSD X11 session where `winit` does not support
/// `CursorGrabMode::Locked` (falling back to `Confined`) and the hidden pointer must be warped
/// back to the window centre so it never reaches the window border or exits the window.
#[must_use]
pub fn is_x11_session() -> bool {
    cfg!(all(
        unix,
        not(target_vendor = "apple"),
        not(target_os = "android")
    )) && cursor_warp_supported()
}

/// Whether gameplay mouse look reads re-centred cursor motion (`in_raw 0`) rather than raw
/// device deltas. Never with `in_nograb 1` (the cursor stays free and is never warped) or
/// where warping is unsupported, which falls back to raw deltas.
#[must_use]
pub fn uses_cursor_warp(settings: &InputSettings, warp_supported: bool) -> bool {
    !settings.raw_input && !settings.in_nograb && warp_supported
}

/// Whether `in_raw 1` should still warp the hidden cursor back to the window centre each frame.
///
/// On X11 `winit` falls back from `CursorGrabMode::Locked` to `Confined`, so without re-centring
/// the OS cursor drifts to the window border during continuous 360-degree turns (and on XWayland
/// or multi-monitor setups can stop turning or leave the window). X11 `XWarpPointer` does not emit
/// `XI_RawMotion`, so raw deltas remain unaffected — matching SDL2 `SDL_SetRelativeMouseMode`.
#[must_use]
pub fn should_recenter_raw_cursor(settings: &InputSettings, x11_session: bool) -> bool {
    settings.raw_input && settings.mouse_enabled() && !settings.in_nograb && x11_session
}

/// What the cursor should be while `capture` is `true`; `None` leaves it to other systems.
#[must_use]
pub fn gameplay_cursor_policy(capture: bool, settings: &InputSettings) -> Option<CursorPolicy> {
    gameplay_cursor_policy_with(capture, settings, cursor_warp_supported())
}

/// [`gameplay_cursor_policy`] for an explicit cursor-warp capability.
#[must_use]
pub fn gameplay_cursor_policy_with(
    capture: bool,
    settings: &InputSettings,
    warp_supported: bool,
) -> Option<CursorPolicy> {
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
        grab_mode: if uses_cursor_warp(settings, warp_supported) {
            CursorGrabMode::Confined
        } else {
            CursorGrabMode::Locked
        },
        visible: false,
    })
}

/// Forces the cursor to be re-applied on the next frame (`in_restart`).
#[derive(Resource, Debug, Default)]
pub struct CursorRestart(pub bool);

/// `PostUpdate`: locks and hides the cursor whenever gameplay or offline map-explorer input
/// is captured, and releases it whenever capture ends (menus, Esc menu, console) or the window
/// loses focus, so UI panels and other applications always get a visible unlocked pointer back.
/// Regaining focus or changing window mode re-applies the grab.
#[allow(clippy::too_many_arguments)]
pub(super) fn cursor_grab_system(
    menu_pad: Option<Res<crate::ui::controller_nav::MenuPad>>,
    automap: Option<Res<crate::ui::command_map::AutomapState>>,
    state: Res<InputState>,
    settings: Res<InputSettings>,
    mut restart: ResMut<CursorRestart>,
    mut cursor: Query<(&mut CursorOptions, Option<&mut Window>), With<PrimaryWindow>>,
    mut was_focused: Local<Option<bool>>,
    mut last_window_mode: Local<Option<WindowMode>>,
    mut was_captured: Local<bool>,
    mut cycle_regrab: Local<bool>,
) {
    let Ok((mut options, mut window)) = cursor.single_mut() else {
        return;
    };
    let focused = window.as_deref().is_none_or(|w| w.focused);
    let regained_focus = focused && *was_focused == Some(false);
    *was_focused = Some(focused);

    let current_mode = window.as_deref().map(|w| w.mode);
    let mode_changed =
        current_mode.is_some() && last_window_mode.is_some() && *last_window_mode != current_mode;
    *last_window_mode = current_mode;

    let capture = state.capture_gameplay_input && focused && !automap.is_some_and(|m| m.expanded);
    let entered_capture = capture && !*was_captured;
    *was_captured = capture;

    let policy = gameplay_cursor_policy(capture, &settings).unwrap_or(CursorPolicy {
        grab_mode: CursorGrabMode::None,
        visible: !focused || !menu_pad.is_some_and(|m| m.active()),
    });
    let wants_grab = policy.grab_mode != CursorGrabMode::None;

    let force_restart = std::mem::take(&mut restart.0);
    // On X11 winit caches `cursor_grabbed_mode` and treats re-requesting the same mode as a
    // no-op even when the WM dropped the grab during a window-mode transition or `in_restart`.
    // Cycling through `CursorGrabMode::None` for one frame clears winit's cache so the next
    // frame re-issues `xcb_grab_pointer`.
    if wants_grab && (force_restart || mode_changed) && options.grab_mode == policy.grab_mode {
        *cycle_regrab = true;
        options.grab_mode = CursorGrabMode::None;
        options.visible = policy.visible;
        return;
    }

    // Pull the pointer inside the window centre before/as capture activates so a cursor sitting
    // outside or on the border cannot slip past confinement.
    if wants_grab
        && (entered_capture || regained_focus || *cycle_regrab)
        && cursor_warp_supported()
        && let Some(win) = window.as_deref_mut()
    {
        recenter_cursor_only(win);
    }

    let force = force_restart || regained_focus || std::mem::take(&mut *cycle_regrab);
    if force || options.grab_mode != policy.grab_mode || options.visible != policy.visible {
        options.grab_mode = policy.grab_mode;
        options.visible = policy.visible;
    }
}

// On macOS winit substitutes a transparent cursor in the view's cursor rect. Also
// hide the system pointer during capture so an OS cursor override cannot reveal it.
// Core Graphics counts hides, so pair each successful hide with exactly one show.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub(super) struct MacCursorHide(Option<core_graphics::display::CGDisplay>);

#[cfg(target_os = "macos")]
impl MacCursorHide {
    fn release(&mut self) {
        if let Some(display) = self.0
            && display.show_cursor().is_ok()
        {
            self.0 = None;
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacCursorHide {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(target_os = "macos")]
pub(super) fn macos_cursor_system(
    _main_thread: bevy::ecs::system::NonSendMarker,
    cursor: Query<(&CursorOptions, &Window), With<PrimaryWindow>>,
    mut hidden: Local<MacCursorHide>,
) {
    let captured = cursor.single().is_ok_and(|(options, window)| {
        window.focused && !options.visible && options.grab_mode != CursorGrabMode::None
    });
    if !captured {
        hidden.release();
    } else if hidden.0.is_none() {
        let display = core_graphics::display::CGDisplay::main();
        if display.hide_cursor().is_ok() {
            hidden.0 = Some(display);
        }
    }
}

/// Pixel-aligned window centre in physical pixels: a warp target the OS can reach exactly, so
/// a stationary mouse reads zero motion on odd-sized or fractionally scaled windows.
#[must_use]
pub fn warp_center(physical_width: u32, physical_height: u32) -> Vec2 {
    let half = UVec2::new(physical_width, physical_height) / 2;
    half.as_vec2()
}

/// Warps the cursor to the pixel-aligned window centre when it is not already there, without
/// returning a delta (used on X11 under `in_raw 1` and on capture entry).
pub fn recenter_cursor_only(window: &mut Window) {
    let w = window.physical_width();
    let h = window.physical_height();
    if w == 0 || h == 0 {
        return;
    }
    let center = warp_center(w, h);
    if window.physical_cursor_position() != Some(center) {
        window.set_physical_cursor_position(Some(center.as_dvec2()));
    }
}

/// `in_raw 0`: returns the cursor's offset (logical pixels) from the pixel-aligned window
/// centre and warps it back.
///
/// `warped` is `false` on the first frame after capture starts, when the offset is stale.
pub fn recenter_cursor(window: &mut Window, warped: &mut bool) -> Vec2 {
    let center = warp_center(window.physical_width(), window.physical_height());
    let pos = window.physical_cursor_position();
    let delta = match pos {
        Some(pos) if *warped => (pos - center) / window.scale_factor(),
        _ => Vec2::ZERO,
    };
    if pos != Some(center) {
        window.set_physical_cursor_position(Some(center.as_dvec2()));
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
    telemetry: Option<Res<super::GamepadTelemetry>>,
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
                    let active = telemetry.as_ref().and_then(|t| t.active_entity);
                    for line in super::gamepad::joystick_info_lines(&pads, &settings.joy, active) {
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
            gameplay_cursor_policy_with(true, &accelerated, true).map(|p| p.grab_mode),
            Some(CursorGrabMode::Confined)
        );
        // Wayland cannot warp a confined cursor: lock it and read raw deltas instead.
        assert_eq!(
            gameplay_cursor_policy_with(true, &accelerated, false).map(|p| p.grab_mode),
            Some(CursorGrabMode::Locked)
        );
        assert!(uses_cursor_warp(&accelerated, true));
        assert!(!uses_cursor_warp(&accelerated, false));
        assert!(!uses_cursor_warp(&settings, true), "in_raw 1 never warps");
    }

    #[test]
    fn nograb_never_warps_cursor_under_in_raw_0() {
        let settings = InputSettings {
            raw_input: false,
            in_nograb: true,
            ..InputSettings::default()
        };
        assert!(!uses_cursor_warp(&settings, true));
        assert_eq!(
            gameplay_cursor_policy_with(true, &settings, true),
            Some(CursorPolicy {
                grab_mode: CursorGrabMode::None,
                visible: true
            })
        );
    }

    #[test]
    fn recenter_cursor_is_pixel_aligned_on_odd_and_scaled_windows() {
        use bevy::math::DVec2;
        use bevy::window::WindowResolution;

        for resolution in [
            WindowResolution::new(1281, 721),
            WindowResolution::new(1281, 721).with_scale_factor_override(1.25),
        ] {
            let mut window = Window {
                resolution,
                ..Window::default()
            };
            assert_eq!(
                warp_center(window.physical_width(), window.physical_height()),
                Vec2::new(640.0, 360.0)
            );
            let mut warped = false;
            // First frame after capture: stale offset ignored, cursor warped to the centre.
            window.set_physical_cursor_position(Some(DVec2::new(10.0, 20.0)));
            assert_eq!(recenter_cursor(&mut window, &mut warped), Vec2::ZERO);
            assert_eq!(
                window.physical_cursor_position(),
                Some(Vec2::new(640.0, 360.0))
            );
            // The OS reports the integer warp target back: a stationary mouse never drifts.
            for _ in 0..3 {
                window.set_physical_cursor_position(Some(DVec2::new(640.0, 360.0)));
                assert_eq!(recenter_cursor(&mut window, &mut warped), Vec2::ZERO);
            }
            // Real motion is reported in logical pixels.
            window.set_physical_cursor_position(Some(DVec2::new(650.0, 355.0)));
            let delta = recenter_cursor(&mut window, &mut warped);
            let scale = window.scale_factor();
            assert!((delta - Vec2::new(10.0, -5.0) / scale).length() < 1e-5);
        }
    }

    #[test]
    fn cursor_grab_locks_on_capture_and_releases_on_uncapture() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .init_resource::<CursorRestart>()
            .add_systems(Update, cursor_grab_system);

        let win = app
            .world_mut()
            .spawn((PrimaryWindow, CursorOptions::default()))
            .id();

        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        let locked = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(locked.grab_mode, CursorGrabMode::Locked);
        assert!(!locked.visible);

        // The held map owns the pointer while the keyboard stays in gameplay.
        use crate::ui::command_map::AutomapState;
        app.init_resource::<AutomapState>();
        app.world_mut().resource_mut::<AutomapState>().expanded = true;
        app.update();
        let released = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(released.grab_mode, CursorGrabMode::None);
        assert!(released.visible);
        app.world_mut().resource_mut::<AutomapState>().expanded = false;
        app.update();
        let locked = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(locked.grab_mode, CursorGrabMode::Locked);
        assert!(!locked.visible);

        // Opening Esc menu or console clears capture and immediately frees the cursor.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        app.update();
        let released = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(released.grab_mode, CursorGrabMode::None);
        assert!(released.visible);
    }

    #[test]
    fn cursor_grab_released_while_unfocused_and_reapplied_on_refocus() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .init_resource::<CursorRestart>()
            .add_systems(Update, cursor_grab_system);
        let win = app
            .world_mut()
            .spawn((PrimaryWindow, Window::default(), CursorOptions::default()))
            .id();
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        assert_eq!(
            app.world().get::<CursorOptions>(win).unwrap().grab_mode,
            CursorGrabMode::Locked
        );

        // Alt-Tab away: the grab is released even though gameplay still wants capture.
        app.world_mut().get_mut::<Window>(win).unwrap().focused = false;
        app.update();
        let options = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(options.grab_mode, CursorGrabMode::None);
        assert!(options.visible);

        // Refocus re-applies the lock.
        app.world_mut().get_mut::<Window>(win).unwrap().focused = true;
        app.update();
        let options = app.world().get::<CursorOptions>(win).unwrap();
        assert_eq!(options.grab_mode, CursorGrabMode::Locked);
        assert!(!options.visible);
    }

    #[test]
    fn raw_cursor_recenters_only_on_x11_when_mouse_grab_is_active() {
        let defaults = InputSettings::default();
        assert!(should_recenter_raw_cursor(&defaults, true));
        assert!(!should_recenter_raw_cursor(&defaults, false));
        assert!(!should_recenter_raw_cursor(
            &InputSettings {
                in_nograb: true,
                ..defaults
            },
            true
        ));
        assert!(!should_recenter_raw_cursor(
            &InputSettings {
                in_mouse: 0,
                ..defaults
            },
            true
        ));
        assert!(!should_recenter_raw_cursor(
            &InputSettings {
                raw_input: false,
                ..defaults
            },
            true
        ));
    }

    #[test]
    fn window_mode_change_cycles_grab_mode_to_reacquire_pointer() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .init_resource::<CursorRestart>()
            .add_systems(Update, cursor_grab_system);

        let win = app
            .world_mut()
            .spawn((PrimaryWindow, Window::default(), CursorOptions::default()))
            .id();
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        assert_eq!(
            app.world().get::<CursorOptions>(win).unwrap().grab_mode,
            CursorGrabMode::Locked
        );

        // Switching to borderless fullscreen while captured cycles through None for one frame
        // so winit X11 clears its cached grab state and re-grabs on the next frame.
        app.world_mut().get_mut::<Window>(win).unwrap().mode =
            WindowMode::BorderlessFullscreen(bevy::window::MonitorSelection::Primary);
        app.update();
        assert_eq!(
            app.world().get::<CursorOptions>(win).unwrap().grab_mode,
            CursorGrabMode::None
        );
        app.update();
        assert_eq!(
            app.world().get::<CursorOptions>(win).unwrap().grab_mode,
            CursorGrabMode::Locked
        );
        assert!(!app.world().get::<CursorOptions>(win).unwrap().visible);
    }
}
