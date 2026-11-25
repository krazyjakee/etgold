//! Offline Free-Cam Map Viewer controller (`WASD` + `Space`/`Ctrl` + `Shift` boost + mouse look).

use std::f32::consts::FRAC_PI_2;

use bevy::input::mouse::MouseMotion;
use bevy::prelude::*;
use bevy::window::{CursorGrabMode, CursorOptions, PrimaryWindow};

use super::presets::{RenderSettings, apply_preset_to_camera};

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

/// System driving free-cam flight movement (`WASD`, `Space`/`Ctrl` vertical, `Shift` boost)
/// and mouse look (click to lock cursor or hold right mouse button, `Escape` to unlock).
pub fn freecam_movement_system(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut mouse_motion: MessageReader<MouseMotion>,
    mut cursor_query: Query<&mut CursorOptions, With<PrimaryWindow>>,
    mut cam_query: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
) {
    // Accumulate mouse delta once so multiple events in a single frame combine cleanly.
    let mut look_delta = Vec2::ZERO;
    for ev in mouse_motion.read() {
        look_delta += ev.delta;
    }

    let dt = time.delta_secs();
    if dt <= 0.0 {
        return;
    }

    let max_pitch = FRAC_PI_2 - 0.02;

    for (mut transform, mut controller) in &mut cam_query {
        if !controller.enabled {
            continue;
        }

        // Toggle cursor grab with Left click (lock) / Escape (unlock).
        if keys.just_pressed(KeyCode::Escape) && controller.cursor_locked {
            controller.cursor_locked = false;
            if let Ok(mut cursor) = cursor_query.single_mut() {
                cursor.grab_mode = CursorGrabMode::None;
                cursor.visible = true;
            }
        } else if mouse_buttons.just_pressed(MouseButton::Right) && !controller.cursor_locked {
            controller.cursor_locked = true;
            if let Ok(mut cursor) = cursor_query.single_mut() {
                cursor.grab_mode = CursorGrabMode::Locked;
                cursor.visible = false;
            }
        }

        let looking = controller.cursor_locked || mouse_buttons.pressed(MouseButton::Right);
        if looking && look_delta.length_squared() > 0.0 {
            controller.yaw -= look_delta.x * controller.sensitivity;
            controller.pitch = (controller.pitch - look_delta.y * controller.sensitivity)
                .clamp(-max_pitch, max_pitch);
            transform.rotation = controller.rotation();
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

        if move_dir.length_squared() > 1e-6 {
            let mut speed = controller.base_speed;
            if keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight) {
                speed *= controller.boost_multiplier;
            } else if keys.pressed(KeyCode::AltLeft) || keys.pressed(KeyCode::AltRight) {
                speed *= controller.slow_multiplier;
            }
            transform.translation += move_dir.normalize() * speed * dt;
        }
    }
}
