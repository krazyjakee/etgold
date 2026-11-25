//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

pub mod audio;
pub mod bridge;
pub mod cmd;
pub mod input;
pub mod render;
pub mod ui;
pub mod vfx;

use std::path::PathBuf;
use std::sync::Arc;

use bevy::audio::AudioPlugin as BevyDefaultAudioPlugin;
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, save_to_disk};
use bevy::window::WindowResolution;
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};
use bevy::log::{DEFAULT_FILTER, LogPlugin};
use tracing::{info, warn};

use crate::audio::{AudioVfs, EtAudioPlugin};
use crate::bridge::{ClientGameSession, EtBridgePlugin};
use crate::cmd::EtCmdPlugin;
use crate::input::{ConsoleCommandEvent, EtInputPlugin};
use crate::render::{
    EtRenderPlugin, FreeCamController, LoadedMapAssets, MapVfsResource, RenderSettings,
    VisualPreset, spawn_freecam_camera,
};
use crate::ui::{EtUiPlugin, HudViewModel, PlayerClass, Team};
use crate::vfx::{EtVfxPlugin, VfxQuality};

/// Startup CLI options for launching directly into a map or capturing a rendered frame.
#[derive(Resource, Debug, Clone, Default)]
struct LaunchArgs {
    et_dir: Option<PathBuf>,
    map: Option<String>,
    preset: VisualPreset,
    screenshot_path: Option<PathBuf>,
    /// Optional ET Z-up camera position `[x, y, z]`.
    cam_pos_et: Option<glam::Vec3>,
    /// Optional ET Z-up camera look-at target `[x, y, z]`.
    cam_look_et: Option<glam::Vec3>,
}

/// Internal state machine for `--screenshot <path>` automated frame capture.
#[derive(Resource, Debug, Default)]
struct ScreenshotCaptureState {
    frames_after_ready: u32,
    captured: bool,
    frames_after_capture: u32,
}

fn parse_vec3_csv(raw: &str) -> Option<glam::Vec3> {
    let parts: Vec<f32> = raw
        .split(',')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if parts.len() == 3 {
        Some(glam::Vec3::new(parts[0], parts[1], parts[2]))
    } else {
        None
    }
}

fn parse_launch_args() -> LaunchArgs {
    let mut args = LaunchArgs::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--et-dir" => {
                if let Some(p) = it.next() {
                    args.et_dir = Some(PathBuf::from(p));
                }
            }
            "--map" => {
                if let Some(m) = it.next() {
                    args.map = Some(m);
                }
            }
            "--preset" => {
                if let Some(p) = it.next() {
                    args.preset = match p.to_ascii_lowercase().as_str() {
                        "ultra" => VisualPreset::Ultra,
                        "classic" | "competitive" => VisualPreset::Classic,
                        _ => VisualPreset::Enhanced,
                    };
                }
            }
            "--screenshot" => {
                if let Some(p) = it.next() {
                    args.screenshot_path = Some(PathBuf::from(p));
                }
            }
            "--cam-pos" => {
                if let Some(v) = it.next() {
                    args.cam_pos_et = parse_vec3_csv(&v);
                }
            }
            "--cam-look" => {
                if let Some(v) = it.next() {
                    args.cam_look_et = parse_vec3_csv(&v);
                }
            }
            _ => {}
        }
    }
    if args.et_dir.is_none()
        && let Ok(env_dir) = std::env::var("ETGOLD_ET_DIR")
        && !env_dir.trim().is_empty()
    {
        args.et_dir = Some(PathBuf::from(env_dir));
    }
    args
}

/// Default log filter layered on top of Bevy's defaults. `RUST_LOG` directives
/// are appended by [`LogPlugin`] and override these per target.
fn default_log_filter() -> String {
    format!("{DEFAULT_FILTER},wgpu=warn,naga=warn")
}

fn main() {
    let launch = parse_launch_args();
    let initial_preset = launch.preset;
    let initial_vfx = match initial_preset {
        VisualPreset::Ultra => VfxQuality::Ultra,
        VisualPreset::Enhanced => VfxQuality::Enhanced,
        VisualPreset::Classic => VfxQuality::Classic,
    };

    let mut app = App::new();
    if let Some(et_dir) = &launch.et_dir {
        // `apply_launch_args_system` mounts this directory itself; tell the
        // wizard scan to skip its own auto-detect/confirm so the VFS and the
        // shader library are only built once per launch.
        app.insert_resource(crate::ui::wizard::LaunchDataDirOverride(et_dir.clone()));
    }
    app.insert_resource(ClearColor(Color::srgb(0.46, 0.62, 0.80)))
        .insert_resource(launch)
        .init_resource::<ScreenshotCaptureState>()
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "ETGold — Wolfenstein: Enemy Territory".to_string(),
                        resolution: WindowResolution::new(1280, 720),
                        ..default()
                    }),
                    ..default()
                })
                .set(LogPlugin {
                    filter: default_log_filter(),
                    ..default()
                })
                .disable::<BevyDefaultAudioPlugin>(),
        )
        .add_plugins((
            EtRenderPlugin::with_preset(initial_preset),
            EtVfxPlugin,
            EtAudioPlugin,
            EtInputPlugin,
            EtCmdPlugin,
            EtUiPlugin,
            EtBridgePlugin,
        ))
        .insert_resource(initial_vfx)
        .add_systems(
            Startup,
            (
                setup_initial_camera,
                apply_launch_args_system.after(crate::ui::wizard::init_wizard_scan_system),
            ),
        )
        .add_systems(Update, screenshot_capture_system)
        .run();
}

fn setup_initial_camera(mut commands: Commands, settings: Res<RenderSettings>) {
    spawn_freecam_camera(
        &mut commands,
        Transform::from_xyz(0.0, 64.0, 128.0).looking_at(Vec3::ZERO, Vec3::Y),
        &settings,
    );
}

fn apply_launch_args_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    mut session: ResMut<ClientGameSession>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    mut hud: ResMut<HudViewModel>,
) {
    if let Some(et_dir) = &launch.et_dir {
        let home = crate::ui::wizard::default_etgold_home_path();
        match Vfs::mount(VfsConfig::new(et_dir, home, "etmain")) {
            Ok(vfs) => {
                info!(dir = %et_dir.display(), "Mounted VFS from --et-dir");
                let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
                let shared = Arc::new(vfs);
                session.vfs = Some(Arc::clone(&shared));
                commands.insert_resource(MapVfsResource {
                    vfs: Arc::clone(&shared),
                    shaders,
                });
                commands.insert_resource(AudioVfs(shared));
            }
            Err(err) => {
                warn!(dir = %et_dir.display(), "Failed to mount --et-dir VFS: {err}");
            }
        }
    }

    if let Some(map_name) = &launch.map {
        info!(map = %map_name, "Auto-loading map from --map");
        // Launch commands flow through the command buffer like console input.
        cmd_writer.write(ConsoleCommandEvent(format!("map \"{map_name}\"")));
        hud.team = Team::Allies;
        hud.player_class = PlayerClass::Medic;
        hud.health = 112;
        hud.max_health = 112;
        hud.stamina = 1.0;
        hud.weapon_name = "Thompson".to_owned();
        hud.ammo_clip = 30;
        hud.ammo_reserve = 90;
        hud.charge_fraction = 0.85;
        hud.objective_summary = format!(
            "Map: {} - Capture the Old City & Destroy Anti-Tank Guns",
            map_name
        );
    }
}

fn screenshot_capture_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    loaded: Res<LoadedMapAssets>,
    mut state: ResMut<ScreenshotCaptureState>,
    mut cameras: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
    mut exit_writer: MessageWriter<AppExit>,
) {
    let Some(path) = &launch.screenshot_path else {
        return;
    };

    let map_ready = launch.map.is_none() || loaded.bsp.is_some();
    if !map_ready {
        return;
    }

    // Apply optional CLI camera override once map is loaded.
    if state.frames_after_ready == 0
        && let Some(pos_et) = launch.cam_pos_et
        && let Ok((mut tf, mut ctrl)) = cameras.single_mut()
    {
        let pos_bevy = render::et_to_bevy_pos(pos_et);
        let look_bevy = launch
            .cam_look_et
            .map(render::et_to_bevy_pos)
            .unwrap_or(pos_bevy + Vec3::new(100.0, -10.0, 0.0));
        *tf = Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
        ctrl.sync_angles_from_transform(&tf);
    }

    if !state.captured {
        state.frames_after_ready += 1;
        if state.frames_after_ready >= 16 {
            info!(path = %path.display(), "Capturing ETGold screenshot");
            commands
                .spawn(Screenshot::primary_window())
                .observe(save_to_disk(path.clone()));
            state.captured = true;
        }
    } else {
        state.frames_after_capture += 1;
        if state.frames_after_capture >= 8 && path.is_file() {
            info!(path = %path.display(), "Screenshot saved cleanly; exiting");
            exit_writer.write(AppExit::Success);
        } else if state.frames_after_capture >= 45 {
            warn!(path = %path.display(), "Timed out waiting for screenshot file; exiting");
            exit_writer.write(AppExit::Success);
        }
    }
}
