//! Offline Free-Cam Map Viewer controller: flies with the player's movement binds
//! (`+forward`, `+moveleft`, `+moveup`, `+sprint`, ...) and looks with the same mouse /
//! joystick view angles as gameplay (`sensitivity`, `m_yaw`, `m_pitch`, `cl_mouseAccel`,
//! `m_filter`, `j_*`), both read from the [`InputState`] usercmd pipeline.

use std::f32::consts::FRAC_PI_2;

use bevy::prelude::*;
use etgold_net::buttons::{BUTTON_SPRINT, BUTTON_WALKING};

use super::presets::{RenderSettings, apply_preset_to_camera};
use crate::bridge::ClientGameSession;
use crate::bridge::offline::OfflinePlayer;
use crate::input::{InputSettings, InputState};
use crate::ui::ingame_menu::IngameMenuState;
use crate::ui::{UiOverlays, UiScreen};

/// Default camera vertical FOV (~73.74° vertical = classic W:ET 90° horizontal FOV at 4:3).
pub const DEFAULT_VIEWER_FOV_DEG: f32 = 73.74;

/// Default camera near clip plane in Quake units.
pub const DEFAULT_CAMERA_NEAR: f32 = 4.0;

/// Default camera far clip plane in Quake units.
pub const DEFAULT_CAMERA_FAR: f32 = 32_768.0;

/// Largest far clip plane a world camera is given (Quake units). Bevy's perspective projection is
/// infinite reverse-Z, so `far` only bounds frustum culling and never costs depth precision.
pub const MAX_WORLD_CAMERA_FAR: f32 = 131_072.0;

/// Far clip plane covering a whole world spanning `mins..=maxs` (id Tech 3 Z-up): the bounds'
/// diagonal plus a small margin, never nearer than [`DEFAULT_CAMERA_FAR`] and capped at
/// [`MAX_WORLD_CAMERA_FAR`]. Non-finite bounds fall back to [`DEFAULT_CAMERA_FAR`].
#[must_use]
pub fn world_camera_far(mins: glam::Vec3, maxs: glam::Vec3) -> f32 {
    let span = (maxs - mins).abs();
    if !span.is_finite() {
        return DEFAULT_CAMERA_FAR;
    }
    (span.length() * 1.05).clamp(DEFAULT_CAMERA_FAR, MAX_WORLD_CAMERA_FAR)
}

/// Sets the far clip plane of a perspective `projection`, returning whether it changed (callers
/// should only write through change detection when it did, so the frustum isn't rebuilt).
pub fn set_perspective_far(projection: &mut Projection, far: f32) -> bool {
    match projection {
        Projection::Perspective(p) if far.is_finite() && far > p.near && p.far != far => {
            p.far = far;
            true
        }
        _ => false,
    }
}

/// Current far clip plane of a perspective `projection` (`None` for other projections).
#[must_use]
pub fn perspective_far(projection: &Projection) -> Option<f32> {
    match projection {
        Projection::Perspective(p) => Some(p.far),
        _ => None,
    }
}

/// Free-flying camera controller component for offline Map Viewer exploration.
#[derive(Component, Debug, Clone, Reflect)]
#[reflect(Component)]
pub struct FreeCamController {
    /// Base flight speed in Quake world units per second.
    pub base_speed: f32,
    /// Speed multiplier while `+sprint` is held.
    pub boost_multiplier: f32,
    /// Speed multiplier while walking (`+speed` with `cl_run 1`) for fine inspection.
    pub slow_multiplier: f32,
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
        // Visibility-range (dithered LOD) culling for directional shadow cascades measures
        // distance from the shadow LOD origin. Bevy falls back to an arbitrary window camera
        // (UI / sky-portal / blit cameras sit far from the player), so the GPU culling pass
        // dropped every LOD0 mesh from the sun's cascades while the CPU pass (which uses this
        // camera) had already rejected LOD1. `.egw` buildings then cast no sun shadows and lit
        // their own interiors. Pin the origin to the gameplay view.
        bevy::camera::ShadowLodOrigin,
    ));
    apply_preset_to_camera(&mut entity_commands, &profile);
    // Reserve the grading slot up front (neutral until `apply_render_settings_system` writes
    // the live `r_gamma` / `r_intensity` grading on the camera's first frame) so that first
    // write is an in-place replace instead of an archetype move.
    //
    // `NoIndirectDrawing` keeps GPU mesh preprocessing without Bevy 0.20's per-frame GPU
    // bin-unpacking / indirect-parameter bind-group churn (which costs several ms/frame on
    // PVS-culled BSP scenes of ~150-400 meshes). `ClusterConfig::FixedZ` paired with CPU
    // clustering (`gpu_clustering: None`) avoids Vulkan clustering buffer churn while still
    // culling point lights per screen tile so wall pixels only loop over nearby lights.
    entity_commands.insert((
        super::fog::inert_distance_fog(),
        bevy::render::view::ColorGrading::default(),
        bevy::render::view::NoIndirectDrawing,
        bevy::light::cluster::ClusterConfig::FixedZ {
            total: 1024,
            z_slices: 8,
            z_config: bevy::light::cluster::ClusterZConfig {
                first_slice_depth: 160.0,
                ..default()
            },
            dynamic_resizing: true,
        },
    ));
    entity_commands.id()
}

/// Camera transform for a scripted `--cam-pos` / `--cam-look` launch viewpoint (ET Z-up
/// coordinates); without a look target it faces ET `+X`, slightly down.
#[must_use]
pub fn launch_view_transform(pos_et: glam::Vec3, look_et: Option<glam::Vec3>) -> Transform {
    let pos = super::et_to_bevy_pos(pos_et);
    let look = look_et.map_or(pos + Vec3::new(100.0, -10.0, 0.0), super::et_to_bevy_pos);
    Transform::from_translation(pos).looking_at(look, Vec3::Y)
}

/// Returns `true` when offline free-cam flight and mouselook may process input:
/// strictly inside [`UiScreen::InGame`], disconnected from any server, with no modal/console/Esc
/// menu capturing input, and gameplay input capture active (when [`InputState`] is present).
#[must_use]
fn freecam_input_active(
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

/// Wraps an angle difference in degrees into `[-180, 180)`.
fn wrap_delta_deg(delta: f32) -> f32 {
    (delta + 180.0).rem_euclid(360.0) - 180.0
}

/// System driving offline free-cam flight and look from the frame's usercmd
/// ([`InputState::last_user_cmd`], built from the player's binds) and the gameplay view
/// angles ([`InputState::view_angles_deg`], scaled by the mouse / joystick cvars), gated by
/// [`freecam_input_active`] and sharing the cursor grab of `input::cursor::cursor_grab_system`.
///
/// While [`OfflinePlayer`] runs local `pmove` (`/map`, `/devmap`) the camera belongs to it and
/// this system only keeps the cursor state.
#[allow(clippy::too_many_arguments)]
pub fn freecam_movement_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    session: Option<Res<ClientGameSession>>,
    overlays: Option<Res<UiOverlays>>,
    ingame_menu: Option<Res<IngameMenuState>>,
    input_state: Option<Res<InputState>>,
    input_settings: Option<Res<InputSettings>>,
    offline: Option<Res<OfflinePlayer>>,
    mut last_view_angles: Local<Option<[f32; 2]>>,
    mut cam_query: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
) {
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
    let input = input_state.as_deref().filter(|_| active);
    let Some(input) = input else {
        // Forget the reference angles so view changes made elsewhere (live play, menus)
        // never snap the camera on the frame free-cam resumes.
        *last_view_angles = None;
        for (_, mut controller) in &mut cam_query {
            if controller.cursor_locked {
                controller.cursor_locked = false;
            }
        }
        return;
    };

    // Per-frame look change from the gameplay view angles `[pitch, yaw]` (degrees).
    let view = [input.view_angles_deg[0], input.view_angles_deg[1]];
    let look_delta = last_view_angles.replace(view).map_or([0.0, 0.0], |last| {
        [view[0] - last[0], wrap_delta_deg(view[1] - last[1])]
    });

    let dt = time.delta_secs();
    let mouse_enabled = input_settings
        .as_deref()
        .is_none_or(InputSettings::mouse_enabled);
    let pmove_owns_camera = offline.as_deref().is_some_and(OfflinePlayer::drives_camera);
    // Scripted `--screenshot` / `--benchmark-frames` runs hold the launch viewpoint: stray mouse
    // motion (host pointer, cursor re-centring), gamepad drift or held binds must not move it.
    let fixed_view = offline.as_deref().is_some_and(|o| o.viewer_only);
    let max_pitch = FRAC_PI_2 - 0.02;
    let cmd = &input.last_user_cmd;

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
        if pmove_owns_camera || fixed_view {
            continue;
        }

        // Quake yaw grows counter-clockwise (like Bevy yaw around `+Y`); Quake pitch grows
        // downward while Bevy pitch grows upward.
        if look_delta[0].abs() > 1e-6 || look_delta[1].abs() > 1e-6 {
            controller.yaw += look_delta[1].to_radians();
            controller.pitch =
                (controller.pitch - look_delta[0].to_radians()).clamp(-max_pitch, max_pitch);
            transform.rotation = controller.rotation();
        }

        if dt <= 0.0 {
            continue;
        }

        // `CL_KeyMove` scales moves to 127 while running and 64 while walking; undo that so
        // walking is selected by the slow multiplier alone, keeping analog stick magnitudes.
        let walking = cmd.buttons & BUTTON_WALKING != 0;
        let full_scale = if walking { 64.0 } else { 127.0 };
        let forward = transform.forward().as_vec3();
        let right = transform.right().as_vec3();
        let move_dir = (forward * f32::from(cmd.forward_move)
            + right * f32::from(cmd.right_move)
            + Vec3::Y * f32::from(cmd.up_move))
            / full_scale;

        if move_dir.length_squared() > 1e-6 {
            let mut speed = controller.base_speed;
            if cmd.buttons & BUTTON_SPRINT != 0 {
                speed *= controller.boost_multiplier;
            } else if walking {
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

    /// Stand-in for the input plugin's usercmd assembly (`CL_CreateCmd` each frame).
    fn build_test_usercmd(mut state: ResMut<InputState>, settings: Res<InputSettings>) {
        state.last_user_cmd = state.create_cmd(&settings, 100);
        state.buttons.clear_was_pressed();
    }

    fn freecam_test_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time>()
            .init_resource::<ClientGameSession>()
            .init_resource::<UiOverlays>()
            .init_resource::<IngameMenuState>()
            .init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .add_systems(
                Update,
                (build_test_usercmd, freecam_movement_system).chain(),
            );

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

    /// One 100 ms frame holding only `action` (a bound `+command`) with `motion` mouse counts.
    fn step_with_input(app: &mut App, action: Option<&str>, motion: Vec2) {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(100));
        {
            let mut state = app.world_mut().resource_mut::<InputState>();
            state.clear_held_actions();
            if let Some(action) = action {
                state.buttons.key_down(action, Some("k"));
            }
            state.pending_mouse += motion;
        }
        app.update();
    }

    fn enter_game(app: &mut App) {
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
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
        step_with_input(&mut app, Some("+forward"), Vec2::new(50.0, 20.0));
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
        step_with_input(&mut app, Some("+moveup"), Vec2::new(30.0, -15.0));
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
        step_with_input(&mut app, Some("+moveup"), Vec2::new(25.0, 10.0));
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
        step_with_input(&mut app, Some("+movedown"), Vec2::new(25.0, 10.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
    }

    #[test]
    fn scripted_launch_view_ignores_mouse_and_binds() {
        // `--screenshot` / `--benchmark-frames` runs (`viewer_only`) hold the `--cam-pos` /
        // `--cam-look` viewpoint: host mouse motion or held binds must not move it.
        let (mut app, cam) = freecam_test_app();
        let mut offline = OfflinePlayer::default();
        offline.viewer_only = true;
        app.insert_resource(offline);
        let view = launch_view_transform(
            glam::Vec3::new(8867.0, 4636.0, -328.0),
            Some(glam::Vec3::new(8971.1, 4402.7, -344.9)),
        );
        *app.world_mut().get_mut::<Transform>(cam).unwrap() = view;
        app.world_mut()
            .get_mut::<FreeCamController>(cam)
            .unwrap()
            .sync_angles_from_transform(&view);
        enter_game(&mut app);

        for motion in [Vec2::new(40.0, 900.0), Vec2::new(-300.0, -50.0)] {
            step_with_input(&mut app, Some("+forward"), motion);
            assert_eq!(*app.world().get::<Transform>(cam).unwrap(), view);
        }
    }

    #[test]
    fn launch_view_transform_faces_the_look_target() {
        let pos = glam::Vec3::new(2000.0, -664.0, -288.0);
        let look = glam::Vec3::new(1868.9, -883.5, -301.1);
        let tf = launch_view_transform(pos, Some(look));
        let want =
            (crate::render::et_to_bevy_pos(look) - crate::render::et_to_bevy_pos(pos)).normalize();
        assert!(tf.forward().as_vec3().distance(want) < 1e-4, "{tf:?}");
        assert_eq!(tf.translation, crate::render::et_to_bevy_pos(pos));
    }

    #[test]
    fn freecam_works_offline_ingame_without_right_click() {
        let (mut app, cam) = freecam_test_app();
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();
        enter_game(&mut app);

        step_with_input(&mut app, Some("+forward"), Vec2::new(40.0, -20.0));
        let tf = *app.world().get::<Transform>(cam).unwrap();
        let ctrl = app.world().get::<FreeCamController>(cam).unwrap();

        assert!(ctrl.cursor_locked);
        assert!(
            (tf.translation - initial_tf.translation).length() > 1.0,
            "+forward must move camera offline in-game"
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
    fn freecam_follows_bound_actions_not_hardcoded_keys() {
        let (mut app, cam) = freecam_test_app();
        enter_game(&mut app);
        let start = app.world().get::<Transform>(cam).unwrap().translation;

        // `+moveright` strafes along the camera's right axis (+X at yaw 0).
        step_with_input(&mut app, Some("+moveright"), Vec2::ZERO);
        let after_strafe = app.world().get::<Transform>(cam).unwrap().translation;
        assert!(after_strafe.x - start.x > 30.0, "{after_strafe:?}");
        assert!((after_strafe.y - start.y).abs() < 1e-3);

        // `+moveup` rises.
        step_with_input(&mut app, Some("+moveup"), Vec2::ZERO);
        let after_up = app.world().get::<Transform>(cam).unwrap().translation;
        assert!(after_up.y - after_strafe.y > 30.0, "{after_up:?}");

        // `+sprint` boosts and `+speed` (walk with `cl_run 1`) slows the same move.
        let travel = |app: &mut App, extra: &str| {
            let before = app.world().get::<Transform>(cam).unwrap().translation;
            {
                let mut state = app.world_mut().resource_mut::<InputState>();
                state.clear_held_actions();
                state.buttons.key_down("+forward", Some("k"));
                state.buttons.key_down(extra, Some("j"));
            }
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(Duration::from_millis(100));
            app.update();
            (app.world().get::<Transform>(cam).unwrap().translation - before).length()
        };
        let base = {
            let before = app.world().get::<Transform>(cam).unwrap().translation;
            step_with_input(&mut app, Some("+forward"), Vec2::ZERO);
            (app.world().get::<Transform>(cam).unwrap().translation - before).length()
        };
        let sprint = travel(&mut app, "+sprint");
        let walk = travel(&mut app, "+speed");
        assert!(sprint > base * 2.0, "sprint {sprint} vs base {base}");
        assert!(walk < base * 0.5, "walk {walk} vs base {base}");
    }

    #[test]
    fn freecam_look_scales_with_sensitivity_and_m_yaw() {
        let yaw_after = |sensitivity: f32, m_yaw: f32| {
            let (mut app, cam) = freecam_test_app();
            {
                let mut settings = app.world_mut().resource_mut::<InputSettings>();
                settings.sensitivity = sensitivity;
                settings.m_yaw = m_yaw;
                settings.cl_mouse_accel = 0.0;
            }
            enter_game(&mut app);
            step_with_input(&mut app, None, Vec2::new(-100.0, 0.0));
            app.world().get::<FreeCamController>(cam).unwrap().yaw
        };
        let base = yaw_after(1.0, 0.022);
        // 100 counts left at `sensitivity 1`, `m_yaw 0.022` turn 2.2 degrees left.
        assert!((base - 2.2_f32.to_radians()).abs() < 1e-4, "{base}");
        assert!((yaw_after(3.0, 0.022) - base * 3.0).abs() < 1e-4);
        assert!((yaw_after(1.0, 0.044) - base * 2.0).abs() < 1e-4);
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
        enter_game(&mut app);
        app.update();
        assert!(
            app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );

        // Idle frames (no actions, no mouse motion) leave the controller untouched.
        app.world_mut().resource_mut::<ChangedFrames>().0 = 0;
        for _ in 0..3 {
            step_with_input(&mut app, None, Vec2::ZERO);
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
    fn freecam_moves_and_rotates_with_gamepad_axes() {
        let (mut app, cam) = freecam_test_app();
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();
        enter_game(&mut app);

        {
            let threshold = app.world().resource::<InputSettings>().joy.threshold;
            let mut state = app.world_mut().resource_mut::<InputState>();
            // Left stick up (SDL -Y = forward), right stick right (`j_yaw`).
            state.joystick_axes[1] = crate::input::movement::apply_deadzone(-1.0, threshold);
            state.joystick_axes[2] = crate::input::movement::apply_deadzone(0.8, threshold);
        }
        step_with_input(&mut app, None, Vec2::ZERO);

        let tf = *app.world().get::<Transform>(cam).unwrap();
        let ctrl = app.world().get::<FreeCamController>(cam).unwrap();
        assert!(
            (tf.translation - initial_tf.translation).length() > 1.0,
            "gamepad left stick must move freecam"
        );
        assert!(
            ctrl.yaw.abs() > 1e-3,
            "gamepad right stick must rotate freecam yaw"
        );
    }

    #[test]
    fn freecam_yields_camera_to_offline_pmove() {
        let (mut app, cam) = freecam_test_app();
        app.insert_resource(OfflinePlayer::driving_for_tests());
        let initial_tf = *app.world().get::<Transform>(cam).unwrap();
        enter_game(&mut app);
        step_with_input(&mut app, Some("+forward"), Vec2::new(40.0, 10.0));
        assert_eq!(*app.world().get::<Transform>(cam).unwrap(), initial_tf);
        assert!(
            app.world()
                .get::<FreeCamController>(cam)
                .unwrap()
                .cursor_locked
        );
    }

    #[test]
    fn wrap_delta_handles_yaw_wraparound() {
        assert!((wrap_delta_deg(-179.0 - 179.0) - 2.0).abs() < 1e-4);
        assert!((wrap_delta_deg(179.0 + 179.0) + 2.0).abs() < 1e-4);
        assert!((wrap_delta_deg(10.0) - 10.0).abs() < 1e-6);
    }

    #[test]
    fn freecam_camera_disables_indirect_drawing_and_uses_single_cluster() {
        let mut app = App::new();
        app.add_systems(Startup, |mut commands: Commands| {
            spawn_freecam_camera(
                &mut commands,
                Transform::IDENTITY,
                &RenderSettings::default(),
            );
        });
        app.update();
        let mut q = app.world_mut().query_filtered::<(
            Has<bevy::render::view::NoIndirectDrawing>,
            Option<&bevy::light::cluster::ClusterConfig>,
        ), With<FreeCamController>>();
        let (no_indirect, cluster) = q.single(app.world()).expect("freecam camera");
        assert!(no_indirect, "freecam must carry NoIndirectDrawing");
        assert!(
            matches!(
                cluster,
                Some(bevy::light::cluster::ClusterConfig::FixedZ {
                    total: 1024,
                    z_slices: 8,
                    z_config: bevy::light::cluster::ClusterZConfig {
                        first_slice_depth,
                        ..
                    },
                    dynamic_resizing: true,
                }) if (*first_slice_depth - 160.0).abs() < 1e-3
            ),
            "freecam must use Quake-scaled ClusterConfig::FixedZ, got {cluster:?}"
        );
    }

    #[test]
    fn world_camera_far_spans_large_worlds_within_bounds() {
        // Small worlds keep the classic far plane.
        let small = world_camera_far(
            glam::Vec3::new(-4096.0, -4096.0, -512.0),
            glam::Vec3::new(4096.0, 4096.0, 2048.0),
        );
        assert_eq!(small, DEFAULT_CAMERA_FAR);
        // A 49,152-unit square world sees across its whole diagonal.
        let big = world_camera_far(
            glam::Vec3::new(-24_576.0, -24_576.0, -1024.0),
            glam::Vec3::new(24_576.0, 24_576.0, 6144.0),
        );
        assert!(big > 49_152.0 * std::f32::consts::SQRT_2);
        assert!(big <= MAX_WORLD_CAMERA_FAR);
        // Huge and non-finite bounds stay sane.
        let huge = world_camera_far(glam::Vec3::splat(-1.0e7), glam::Vec3::splat(1.0e7));
        assert_eq!(huge, MAX_WORLD_CAMERA_FAR);
        let bad = world_camera_far(glam::Vec3::splat(f32::NAN), glam::Vec3::ZERO);
        assert_eq!(bad, DEFAULT_CAMERA_FAR);

        let mut projection = Projection::Perspective(PerspectiveProjection {
            near: DEFAULT_CAMERA_NEAR,
            far: DEFAULT_CAMERA_FAR,
            ..default()
        });
        assert!(set_perspective_far(&mut projection, big));
        assert_eq!(perspective_far(&projection), Some(big));
        assert!(
            !set_perspective_far(&mut projection, big),
            "unchanged far is not rewritten"
        );
        assert!(!set_perspective_far(&mut projection, f32::NAN));
        assert!(
            !set_perspective_far(&mut projection, 1.0),
            "far never crosses near"
        );
    }
}
