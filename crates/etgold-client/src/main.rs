//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

// Bevy system queries are inherently verbose; Bevy recommends allowing this lint.
#![allow(clippy::type_complexity)]

pub mod audio;
pub mod bridge;
pub mod cmd;
pub mod config;
pub mod crash;
pub mod demo_play;
pub mod diagnostics;
pub mod i18n;
pub mod input;
pub mod irc;
pub mod logging;
pub mod motd;
pub mod net_features;
pub mod profile;
pub mod render;
pub mod roq;
pub mod screenshot;
pub mod ui;
pub mod vfx;

use std::path::PathBuf;

use bevy::audio::AudioPlugin as BevyDefaultAudioPlugin;
use bevy::log::{DEFAULT_FILTER, LogPlugin};
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, save_to_disk};
use bevy::window::WindowResolution;
use etgold_vfs::VfsConfig;
use tracing::{info, warn};

use crate::audio::EtAudioPlugin;
use crate::bridge::{ClientGameSession, EtBridgePlugin};
use crate::cmd::EtCmdPlugin;
use crate::config::{ConfigState, EtConfigPlugin, StartupCommands};
use crate::crash::EtCrashPlugin;
use crate::diagnostics::EtDiagnosticsPlugin;
use crate::i18n::EtI18nPlugin;
use crate::input::{ConsoleCommandEvent, EtInputPlugin};
use crate::irc::EtIrcPlugin;
use crate::logging::EtConsoleIoPlugin;
use crate::motd::EtMotdPlugin;
use crate::profile::EtProfilePlugin;
use crate::render::{
    EtRenderPlugin, FreeCamController, LoadedMapAssets, RenderSettings, VisualPreset,
    spawn_freecam_camera,
};
use crate::screenshot::EtScreenshotPlugin;
use crate::ui::EtUiPlugin;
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
    /// `+cmd args...` console lines (`+set name Foo`, `+exec x`, `+connect host:port`).
    console_lines: Vec<String>,
    /// Resolved `fs_homepath` (default `~/.etgold`, or `+set fs_homepath`).
    home_path: PathBuf,
    /// Resolved `fs_game` (default `etmain`, or `+set fs_game`).
    fs_game: String,
}

/// Internal state machine for `--screenshot <path>` automated frame capture.
#[derive(Resource, Debug, Default)]
struct ScreenshotCaptureState {
    frames_after_ready: u32,
    /// Consecutive frames with no render pipelines left compiling.
    idle_frames: u32,
    captured: bool,
    frames_after_capture: u32,
}

/// Set by the render world when its pipeline cache has nothing left to compile. Bevy compiles
/// pipelines asynchronously and skips draws until they are ready, so automated screenshots
/// must wait for this instead of a fixed frame count.
#[derive(Resource, Clone, Default)]
struct PipelinesIdle(std::sync::Arc<std::sync::atomic::AtomicBool>);

fn track_pipelines_idle_system(
    cache: Res<bevy::render::render_resource::PipelineCache>,
    idle: Res<PipelinesIdle>,
) {
    idle.0.store(
        cache.waiting_pipelines().next().is_none(),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Minimum frames after the map is ready before capturing.
const SCREENSHOT_MIN_FRAMES: u32 = 16;
/// Consecutive idle-pipeline frames required before capturing.
const SCREENSHOT_IDLE_FRAMES: u32 = 8;
/// Capture anyway after this many frames so a stuck pipeline cannot hang automation.
const SCREENSHOT_MAX_FRAMES: u32 = 1800;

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
    let mut args = parse_launch_args_from(std::env::args().skip(1));
    if args.et_dir.is_none()
        && let Ok(env_dir) = std::env::var("ETGOLD_ET_DIR")
        && !env_dir.trim().is_empty()
    {
        args.et_dir = Some(PathBuf::from(env_dir));
    }
    args
}

/// Parses `--flag value` options and ET-style `+command args...` console lines
/// (`Com_ParseCommandLine`): every `+word` starts a new line, following plain words are its
/// arguments, and `--` flags are handled separately wherever they appear.
fn parse_launch_args_from(argv: impl IntoIterator<Item = String>) -> LaunchArgs {
    let mut args = LaunchArgs::default();
    let argv: Vec<String> = argv.into_iter().collect();
    // `et://host[:port]` arguments (URL handler launches) become `connect` lines.
    let et_urls = bridge::lifecycle::launch_connect_commands(&argv);
    let mut prev = String::new();
    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        let after_connect = prev.eq_ignore_ascii_case("+connect");
        prev.clone_from(&arg);
        if let Some(cmd) = arg.strip_prefix('+').filter(|c| !c.is_empty()) {
            args.console_lines.push(cmd.to_owned());
            continue;
        }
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
            flag if flag.starts_with("--") => {}
            url if !after_connect
                && url
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("et://")) => {}
            word => {
                if let Some(line) = args.console_lines.last_mut() {
                    line.push(' ');
                    line.push_str(&config::quote_arg(word));
                }
            }
        }
    }
    args.console_lines.extend(et_urls);
    args
}

/// Default log filter layered on top of Bevy's defaults. `RUST_LOG` directives
/// are appended by [`LogPlugin`] and override these per target.
fn default_log_filter() -> String {
    format!("{DEFAULT_FILTER},wgpu=warn,naga=warn")
}

fn main() {
    // First, so a panic anywhere during startup still leaves a crash log (#101).
    crash::install_panic_hook();
    let mut launch = parse_launch_args();
    let mut lines = launch.console_lines.clone();
    if launch.screenshot_path.is_some() {
        // Automated captures must never wait on the crash safe-mode prompt.
        lines.insert(0, "set com_ignorecrash 1".to_owned());
    }
    let startup = StartupCommands { lines };
    launch.home_path = startup.home_path(crate::ui::wizard::default_etgold_home_path);
    launch.fs_game = startup.fs_game();
    crash::set_log_dir(launch.home_path.join(&launch.fs_game));
    if launch.et_dir.is_none()
        && let Some(base) = config::persisted_base_path(
            &launch.home_path,
            &launch.fs_game,
            startup.variable("cl_profile").as_deref(),
        )
        && crate::ui::validate_et_data_dir(&base).is_valid()
    {
        // Setup was completed on an earlier launch: mount it directly, no wizard.
        launch.et_dir = Some(base);
    }
    let initial_preset = launch.preset;
    let initial_vfx = match initial_preset {
        VisualPreset::Ultra => VfxQuality::Ultra,
        VisualPreset::Enhanced => VfxQuality::Enhanced,
        VisualPreset::Classic => VfxQuality::Classic,
    };

    let suppress_intro = launch.screenshot_path.is_some()
        || launch.map.is_some()
        || launch.console_lines.iter().any(|l| {
            let lower = l.trim_start().to_ascii_lowercase();
            lower.starts_with("map ")
                || lower.starts_with("devmap ")
                || lower.starts_with("connect ")
        });
    let mut app = App::new();
    app.insert_resource(roq::CinematicLaunchConfig { suppress_intro });
    if let Some(et_dir) = &launch.et_dir {
        // `apply_launch_args_system` mounts this directory itself; tell the
        // wizard scan to skip its own auto-detect/confirm so the VFS and the
        // shader library are only built once per launch.
        app.insert_resource(crate::ui::wizard::LaunchDataDirOverride(et_dir.clone()));
    }
    app.insert_resource(ClearColor(Color::srgb(0.46, 0.62, 0.80)))
        .insert_resource(launch)
        .insert_resource(startup)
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
                    // Copies warnings/errors (and info with `developer 1`) into the console.
                    // Plus the last log lines kept for crash reports.
                    custom_layer: crash::log_layers,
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
            EtConfigPlugin,
            EtConsoleIoPlugin,
            EtProfilePlugin,
            EtScreenshotPlugin,
        ))
        .add_plugins((
            EtCrashPlugin,
            EtDiagnosticsPlugin,
            EtI18nPlugin,
            EtIrcPlugin,
            EtMotdPlugin,
            net_features::EtNetFeaturesPlugin,
            demo_play::EtDemoPlaybackPlugin,
            roq::EtCinematicPlugin,
        ))
        .insert_resource(initial_vfx)
        .add_systems(
            Startup,
            (
                setup_initial_camera,
                apply_launch_args_system.after(crate::ui::wizard::init_wizard_scan_system),
            ),
        )
        .add_systems(Update, screenshot_capture_system);

    let pipelines_idle = PipelinesIdle::default();
    app.insert_resource(pipelines_idle.clone());
    if let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app.insert_resource(pipelines_idle).add_systems(
            bevy::render::Render,
            track_pipelines_idle_system.in_set(bevy::render::RenderSystems::Cleanup),
        );
    }
    app.run();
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
    mut config_state: ResMut<ConfigState>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
) {
    if let Some(et_dir) = &launch.et_dir {
        // `--et-dir`, `ETGOLD_ET_DIR` or the persisted `fs_basepath`.
        let vfs_config = VfsConfig::new(et_dir, &launch.home_path, &launch.fs_game);
        config::mount_vfs(&mut commands, &mut session, &vfs_config);
        config_state.record_mount(vfs_config);
    }

    if let Some(map_name) = &launch.map {
        info!(map = %map_name, "Auto-loading map from --map");
        // Launch commands flow through the command buffer like console input.
        cmd_writer.write(ConsoleCommandEvent(format!("map \"{map_name}\"")));
    }
}

fn screenshot_capture_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    loaded: Res<LoadedMapAssets>,
    mut state: ResMut<ScreenshotCaptureState>,
    mut cameras: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
    mut exit_writer: MessageWriter<AppExit>,
    pipelines_idle: Res<PipelinesIdle>,
) {
    let Some(path) = &launch.screenshot_path else {
        return;
    };

    // A `+connect` launch loads the server's map, so wait for it like `--map`.
    let connecting = launch
        .console_lines
        .iter()
        .any(|l| l.trim_start().to_ascii_lowercase().starts_with("connect "));
    let map_ready = (launch.map.is_none() && !connecting) || loaded.bsp.is_some();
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
        if pipelines_idle.0.load(std::sync::atomic::Ordering::Relaxed) {
            state.idle_frames += 1;
        } else {
            state.idle_frames = 0;
        }
        let ready = state.frames_after_ready >= SCREENSHOT_MIN_FRAMES
            && state.idle_frames >= SCREENSHOT_IDLE_FRAMES;
        if ready || state.frames_after_ready >= SCREENSHOT_MAX_FRAMES {
            if !ready {
                warn!("render pipelines still compiling; capturing screenshot anyway");
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> LaunchArgs {
        parse_launch_args_from(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn plus_commands_become_console_lines() {
        let args = parse(&[
            "+set",
            "name",
            "Foo",
            "--et-dir",
            "/opt/et",
            "+exec",
            "my.cfg",
            "+connect",
            "host:27960",
            "+set",
            "cl_note",
            "two words",
        ]);
        assert_eq!(args.et_dir, Some(PathBuf::from("/opt/et")));
        assert_eq!(
            args.console_lines,
            vec![
                "set name Foo",
                "exec my.cfg",
                "connect host:27960",
                "set cl_note \"two words\"",
            ]
        );

        let startup = StartupCommands {
            lines: args.console_lines,
        };
        assert_eq!(startup.variable("cl_note").as_deref(), Some("two words"));
        assert_eq!(
            startup.commands(),
            vec!["exec my.cfg", "connect host:27960"]
        );
    }

    #[test]
    fn et_urls_become_connect_lines() {
        let args = parse(&["+set", "name", "Foo", "et://example.org:27961"]);
        assert_eq!(
            args.console_lines,
            vec!["set name Foo", "connect \"et://example.org:27961\""]
        );
        let args = parse(&["+connect", "et://example.org"]);
        assert_eq!(args.console_lines, vec!["connect et://example.org"]);
    }

    #[test]
    fn plain_words_before_any_plus_command_are_ignored() {
        let args = parse(&["stray", "--map", "oasis", "+", "+map_restart"]);
        assert_eq!(args.map.as_deref(), Some("oasis"));
        assert_eq!(args.console_lines, vec!["map_restart"]);
    }
}
