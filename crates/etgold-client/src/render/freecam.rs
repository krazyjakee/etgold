//! Offline Free-Cam Map Viewer controller (`WASD` + `Space`/`Ctrl` + `Shift` boost + mouse look).

use std::f32::consts::FRAC_PI_2;

use bevy::input::mouse::MouseMotion;
use bevy::prelude::*;

use super::presets::{RenderSettings, apply_preset_to_camera};
use crate::bridge::ClientGameSession;
use crate::input::{GamepadTelemetry, InputSettings, InputState, PadKey};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::{UiOverlays, UiScreen};

/// Default camera vertical FOV (~73.74° vertical = classic W:ET 90° horizontal FOV at 4:3).
pub const DEFAULT_VIEWER_FOV_DEG: f32 = 73.74;

/// Default camera near clip plane in Quake units.
pub const DEFAULT_CAMERA_NEAR: f32 = 4.0;

/// Default camera far clip plane in Quake units.
pub const DEFAULT_CAMERA_FAR: f32 = 32_768.0;

/// Free-flying camera controller component for offline Map Viewer exploration.
#[derive(Component, Debug, Clone, Reflect)]
#[reflect(Component)]
pub struct FreeCamController {
    /// Base flight speed in Quake world units per second.
    pub base_speed: f32,
    /// Speed multiplier while holding `Shift`.
    pub boost_multiplier: f32,
    /// Speed multiplier while holding `Alt` for fine inspection.
    pub slow_multiplier: f32,
    /// Mouse look sensitivity in radians per pixel.
    pub sensitivity: f32,
    /// Current yaw angle in radians (counter-clockwise around `+Y`).
    pub yaw: f32,
    /// Current pitch angle in radians (clamped within `[-89°, +89°]`).
    pub pitch: f32,
    /// Whether the window cursor is currently captured for mouselook.
    pub cursor_locked: bool,
    /// Master enable switch so gameplay/UI overlays can temporarily pause freecam input.
    pub enabled: bool,
}

impl Default for FreeCamController {
    fn default() -> Self {
        Self {
            base_speed: 420.0,
            boost_multiplier: 3.0,
            slow_multiplier: 0.35,
            sensitivity: 0.0022,
            yaw: 0.0,
            pitch: 0.0,
            cursor_locked: false,
            enabled: true,
        }
    }
}

impl FreeCamController {
    /// Synchronize stored `(yaw, pitch)` Euler angles from a Bevy [`Transform`] (e.g. after
    /// teleporting the camera to a map's spawn entity).
    pub fn sync_angles_from_transform(&mut self, transform: &Transform) {
        let (yaw, pitch, _roll) = transform.rotation.to_euler(EulerRot::YXZ);
        let max_pitch = FRAC_PI_2 - 0.02;
        self.yaw = yaw;
        self.pitch = pitch.clamp(-max_pitch, max_pitch);
    }

    /// Compute the Bevy rotation [`Quat`] from the current `(yaw, pitch)` angles.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        Quat::from_euler(EulerRot::YXZ, self.yaw, self.pitch, 0.0)
    }
}

/// Spawn a ready-to-use Map Viewer [`Camera3d`] with Quake-unit clipping bounds,
/// [`FreeCamController`], and the active [`RenderSettings`] preset applied.
pub fn spawn_freecam_camera(
    commands: &mut Commands,
    transform: Transform,
    settings: &RenderSettings,
) -> Entity {
    let mut controller = FreeCamController::default();
    controller.sync_angles_from_transform(&transform);

    let profile = settings.profile();
    let mut entity_commands = commands.spawn((
        Name::new("FreeCamViewer"),
        Camera3d::default(),
        Projection::Perspective(PerspectiveProjection {
            fov: DEFAULT_VIEWER_FOV_DEG.to_radians(),
            near: DEFAULT_CAMERA_NEAR,
            far: DEFAULT_CAMERA_FAR,
            ..default()
        }),
        transform,
        controller,
    ));
    apply_preset_to_camera(&mut entity_commands, &profile);
    entity_commands.id()
}

/// Returns `true` when offline free-cam flight and mouselook may process input:
/// strictly inside [`UiScreen::InGame`], disconnected from any server, with no modal/console/Esc
/// menu capturing input, and gameplay input capture active (when [`InputState`] is present).
#[must_use]
pub fn freecam_input_active(
    screen: Option<UiScreen>,
    connected: bool,
    overlays_captured: bool,
    ingame_menu_open: bool,
    capture_gameplay_input: Option<bool>,
) -> bool {
    if screen.is_some_and(|s| s != UiScreen::InGame) {
        return false;
    }
    if connected || overlays_captured || ingame_menu_open {
        return false;
    }
    capture_gameplay_input.unwrap_or(true)
}

/// System driving offline free-cam flight movement (`WASD`, `Space`/`E`/`Ctrl`/`C` vertical,
/// `Shift` boost, `Alt` slow) and mouselook unified with [`InputState::capture_gameplay_input`]
/// and [`crate::input::cursor::CursorGrabPlugin`].
#[allow(clippy::too_many_arguments)]
pub fn freecam_movement_system(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mut mouse_motion: MessageReader<MouseMotion>,
    screen: Option<Res<State<UiScreen>>>,
    session: Option<Res<ClientGameSession>>,
    overlays: Option<Res<UiOverlays>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    input_state: Option<Res<InputState>>,
    input_settings: Option<Res<InputSettings>>,
    gamepad_telemetry: Option<Res<GamepadTelemetry>>,
    mut cam_query: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
) {
    // Always drain mouse motion so deltas accumulated in menus/console never snap the camera
    // on the frame focus returns to the 3D viewport.
    let mut look_delta = Vec2::ZERO;
    for ev in mouse_motion.read() {
        look_delta += ev.delta;
    }

    let active = freecam_input_active(
        screen.as_deref().map(|s| *s.get()),
        session
            .as_deref()
            .is_some_and(ClientGameSession::is_connected),
        overlays
            .as_deref()
            .is_some_and(UiOverlays::captures_cursor_or_keys),
        ingame_menu.as_deref().is_some_and(|m| m.open),
        input_state.as_deref().map(|s| s.capture_gameplay_input),
    );
    if !active {
        for (_, mut controller) in &mut cam_query {
            if controller.cursor_locked {
                controller.cursor_locked = false;
            }
        }
        return;
    }

    let dt = time.delta_secs();
    let mouse_enabled = input_settings
        .as_deref()
        .is_none_or(InputSettings::mouse_enabled);
    let invert_y = input_settings.as_deref().is_some_and(|s| s.invert_y);
    let joy_settings = input_settings.as_deref().map(|s| s.joy);
    let max_pitch = FRAC_PI_2 - 0.02;

    for (mut transform, mut controller) in &mut cam_query {
        // Only write on change so `FreeCamController` isn't marked changed every frame.
        if !controller.enabled {
            if controller.cursor_locked {
                controller.cursor_locked = false;
            }
            continue;
        }

        if controller.cursor_locked != mouse_enabled {
            controller.cursor_locked = mouse_enabled;
        }
        let mut rotated = false;
        if mouse_enabled && look_delta.length_squared() > 0.0 {
            let dy = if invert_y {
                -look_delta.y
            } else {
                look_delta.y
            };
            controller.yaw -= look_delta.x * controller.sensitivity;
            controller.pitch =
                (controller.pitch - dy * controller.sensitivity).clamp(-max_pitch, max_pitch);
            rotated = true;
        }

        // Gamepad look (right stick by default, honoring j_yaw / j_pitch signs & sensitivity).
        if dt > 0.0
            && let (Some(telemetry), Some(joy)) = (gamepad_telemetry.as_deref(), joy_settings)
            && joy.enabled
            && joy.use_analog
            && telemetry.active_entity.is_some()
        {
            let sticks = [
                telemetry.processed_left_stick[0],
                telemetry.processed_left_stick[1],
                telemetry.processed_right_stick[0],
                telemetry.processed_right_stick[1],
            ];
            let axis = |idx: i32| {
                usize::try_from(idx)
                    .ok()
                    .and_then(|i| sticks.get(i))
                    .copied()
                    .unwrap_or(0.0)
            };
            let yaw_in = axis(joy.yaw_axis);
            let pitch_in = axis(joy.pitch_axis);
            if yaw_in.abs() > 1e-4 || pitch_in.abs() > 1e-4 {
                // Convert `j_yaw` / `j_pitch` (deg/s per 32767) into radians/sec cleanly.
                let yaw_deg_per_sec = joy.yaw * crate::input::movement::JOY_AXIS_MAX;
                let pitch_deg_per_sec = joy.pitch * crate::input::movement::JOY_AXIS_MAX;
                controller.yaw += (yaw_in * yaw_deg_per_sec * dt).to_radians();
                controller.pitch = (controller.pitch
                    - (pitch_in * pitch_deg_per_sec * dt).to_radians())
                .clamp(-max_pitch, max_pitch);
                rotated = true;
            }
        }
        if rotated {
            transform.rotation = controller.rotation();
        }

        if dt <= 0.0 {
            continue;
        }

        let mut move_dir = Vec3::ZERO;
        let forward = transform.forward().as_vec3();
        let right = transform.right().as_vec3();

        if keys.pressed(KeyCode::KeyW) {
            move_dir += forward;
        }
        if keys.pressed(KeyCode::KeyS) {
            move_dir -= forward;
        }
        if keys.pressed(KeyCode::KeyD) {
            move_dir += right;
        }
        if keys.pressed(KeyCode::KeyA) {
            move_dir -= right;
        }
        if keys.pressed(KeyCode::Space) || keys.pressed(KeyCode::KeyE) {
            move_dir += Vec3::Y;
        }
        if keys.pressed(KeyCode::ControlLeft)
            || keys.pressed(KeyCode::ControlRight)
            || keys.pressed(KeyCode::KeyC)
        {
            move_dir -= Vec3::Y;
        }

        let mut pad_boost = false;
        let mut pad_slow = false;
        if let (Some(telemetry), Some(joy)) = (gamepad_telemetry.as_deref(), joy_settings)
            && joy.enabled
            && joy.use_analog
            && telemetry.active_entity.is_some()
        {
            let sticks = [
                telemetry.processed_left_stick[0],
                telemetry.processed_left_stick[1],
                telemetry.processed_right_stick[0],
                telemetry.processed_right_stick[1],
            ];
            let axis = |idx: i32| {
                usize::try_from(idx)
                    .ok()
                    .and_then(|i| sticks.get(i))
                    .copied()
                    .unwrap_or(0.0)
            };
            let fwd_sign = if joy.forward < 0.0 { -1.0 } else { 1.0 };
            let side_sign = if joy.side < 0.0 { -1.0 } else { 1.0 };
            let pad_fwd = axis(joy.forward_axis) * fwd_sign;
            let pad_side = axis(joy.side_axis) * side_sign;
            let trig_dz = joy.trigger_threshold.clamp(0.02, 0.95);
            let pad_up = ((telemetry.raw_triggers[1] - trig_dz) / (1.0 - trig_dz)).max(0.0)
                - ((telemetry.raw_triggers[0] - trig_dz) / (1.0 - trig_dz)).max(0.0);
            move_dir += forward * pad_fwd + right * pad_side + Vec3::Y * pad_up;
            pad_boost = telemetry.is_pressed(PadKey::RightShoulder)
                || telemetry.is_pressed(PadKey::LeftStickClick);
            pad_slow = telemetry.is_pressed(PadKey::LeftShoulder);
        }

        if move_dir.length_squared() > 1e-6 {
            let mut speed = controller.base_speed;
            if keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight) || pad_boost {
                speed *= controller.boost_multiplier;
            } else if keys.pressed(KeyCode::AltLeft) || keys.pressed(KeyCode::AltRight) || pad_slow
            {
                speed *= controller.slow_multiplier;
            }
            let clamped = if move_dir.length() > 1.0 {
                move_dir.normalize()
            } else {
                move_dir
            };
            transform.translation += clamped * speed * dt;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn freecam_test_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time>()
            .init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<ClientGameSession>()
            .init_resource::<UiOverlays>()
            .init_resource::<IngameMenuState>()
            .init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .add_message::<MouseMotion>()
            .add_systems(Update, freecam_movement_system);

        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Transform::from_xyz(0.0, 64.0, 128.0),
                FreeCamController::default(),
            ))
            .id();
        (app, cam)
    }

    fn step_with_input(app: &mut App, key: KeyCode, motion: Vec2) {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(100));
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.clear();
            keys.press(key);
        }
        app.world_mut().write_message(MouseMotion { delta: motion });
        app.update();
    }

    #[test]
    fn freecam_blocked_in_menus_console_and_esc_menu() {
        let (mut app, cam) = freecam_test_app();
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();

        // MainMenu: must never move or lock cursor even if gameplay capture were forced.
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        step_with_input(&mut app, KeyCode::KeyW, Vec2::new(50.0, 20.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
        assert!(
            !app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );

        // Transition to InGame, then open console: still blocked.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut().resource_mut::<UiOverlays>().show_console = true;
        step_with_input(&mut app, KeyCode::Space, Vec2::new(30.0, -15.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
        assert!(
            !app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );

        // Close console, open Esc menu: still blocked.
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;
        app.world_mut().resource_mut::<IngameMenuState>().open = true;
        step_with_input(&mut app, KeyCode::KeyE, Vec2::new(25.0, 10.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
        assert!(
            !app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );

        // Close Esc menu, release capture_gameplay_input: still blocked.
        app.world_mut().resource_mut::<IngameMenuState>().open = false;
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = false;
        step_with_input(&mut app, KeyCode::KeyC, Vec2::new(25.0, 10.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
    }

    #[test]
    fn freecam_works_offline_ingame_without_right_click() {
        let (mut app, cam) = freecam_test_app();
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();

        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        // Apply state transition first.
        app.update();

        step_with_input(&mut app, KeyCode::KeyW, Vec2::new(40.0, -20.0));
        let tf = *app.world().get::<Transform>(cam).unwrap();
        let ctrl = app.world().get::<FreeCamController>(cam).unwrap();

        assert!(ctrl.cursor_locked);
        assert!(
            (tf.translation - initial_tf.translation).length() > 1.0,
            "WASD must move camera offline in-game"
        );
        assert!(
            ctrl.yaw.abs() > 1e-4,
            "mouselook yaw must work without right-click"
        );
        assert!(
            ctrl.pitch.abs() > 1e-4,
            "mouselook pitch must work without right-click"
        );
    }

    #[test]
    fn idle_freecam_does_not_mark_controller_changed() {
        #[derive(Resource, Default)]
        struct ChangedFrames(u32);

        fn record_changes(
            query: Query<Ref<FreeCamController>>,
            mut changed: ResMut<ChangedFrames>,
        ) {
            if query.iter().any(|c| c.is_changed()) {
                changed.0 += 1;
            }
        }

        let (mut app, cam) = freecam_test_app();
        app.init_resource::<ChangedFrames>()
            .add_systems(Update, record_changes.after(freecam_movement_system));
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        app.update();
        assert!(
            app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );

        // Idle frames (no keys, no mouse motion) leave the controller untouched.
        app.world_mut().resource_mut::<ChangedFrames>().0 = 0;
        for _ in 0..3 {
            step_with_input(&mut app, KeyCode::F24, Vec2::ZERO);
        }
        assert_eq!(app.world().resource::<ChangedFrames>().0, 0);
    }

    #[test]
    fn freecam_input_active_rejects_connected_sessions() {
        assert!(!freecam_input_active(
            Some(UiScreen::InGame),
            true,
            false,
            false,
            Some(true),
        ));
        assert!(freecam_input_active(
            Some(UiScreen::InGame),
            false,
            false,
            false,
            Some(true),
        ));
    }

    #[test]
    fn freecam_moves_and_rotates_with_gamepad_telemetry() {
        let (mut app, cam) = freecam_test_app();
        app.init_resource::<GamepadTelemetry>();
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();

        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();

        {
            let mut tel = app.world_mut().resource_mut::<GamepadTelemetry>();
            tel.active_entity = Some(Entity::PLACEHOLDER);
            tel.processed_left_stick = [0.0, -1.0]; // push left stick up (SDL -Y = forward)
            tel.processed_right_stick = [0.8, 0.0]; // push right stick right
            tel.raw_triggers = [0.0, 0.9]; // right trigger ascends
        }
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(100));
        app.update();

        let tf = *app.world().get::<Transform>(cam).unwrap();
        let ctrl = app.world().get::<FreeCamController>(cam).unwrap();
        assert!(
            (tf.translation - initial_tf.translation).length() > 1.0,
            "gamepad left stick & triggers must move freecam"
        );
        assert!(
            ctrl.yaw.abs() > 1e-3,
            "gamepad right stick must rotate freecam yaw"
        );
    }
}
