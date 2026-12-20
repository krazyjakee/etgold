//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Bevy system queries are inherently verbose; Bevy recommends allowing this lint.
#![allow(clippy::type_complexity)]

// Import the core library modules under `crate::<module>` paths so `main.rs` stays a thin
// binary composer over `etgold-client-lib` and sibling client crates.
use etgold_client_capture::{
    CliEarlyAction, LaunchArgs, ProcessLaunchTiming, apply_scene_plan_to_launch,
    build_task_pool_options, capture, cli_help_text, cli_version_text, default_log_filter,
    initial_present_mode, initial_startup_lines, parse_launch_args, resolve_base_path,
    resolve_initial_window_size, resolve_presentation_clock_config, resolve_scene_out_dir,
};
use etgold_client_lib::{
    audio, bridge, cmd, config, crash, demo_play, diagnostics, hardware_profile, i18n, input,
    logging, motd, net_features, profile, render, roq, screenshot, ui, vfx,
};

use bevy::log::LogPlugin;
use bevy::prelude::*;
use bevy::render::batching::gpu_preprocessing::{GpuPreprocessingMode, GpuPreprocessingSupport};
use bevy::render::settings::RenderCreation;
use bevy::render::{RenderApp, RenderPlugin, RenderStartup, init_gpu_resource};
use bevy::window::{MonitorSelection, WindowMode, WindowPosition, WindowResolution};
use etgold_vfs::VfsConfig;
use tracing::info;

use crate::audio::EtAudioPlugin;
use crate::bridge::{ClientGameSession, EtBridgePlugin};
use crate::cmd::EtCmdPlugin;
use crate::config::{ConfigState, EtConfigPlugin, StartupCommands};
use crate::crash::EtCrashPlugin;
use crate::diagnostics::EtDiagnosticsPlugin;
use crate::hardware_profile::{HardwareAutoConfigPolicy, HardwareProfilePlugin};
use crate::i18n::EtI18nPlugin;
use crate::input::{ConsoleCommandEvent, EtInputPlugin};
use crate::logging::EtConsoleIoPlugin;
use crate::motd::EtMotdPlugin;
use crate::profile::EtProfilePlugin;
use crate::render::{EtRenderPlugin, RenderSettings, VisualPreset, spawn_freecam_camera};
use crate::screenshot::{EtScreenshotPlugin, ScreenshotScreen};
use crate::ui::{EtUiPlugin, UiScreen};
use crate::vfx::{EtVfxPlugin, VfxQuality};

fn main() {
    let process_started_at = std::time::Instant::now();
    let mut launch = parse_launch_args();
    if let Some(action) = &launch.early_action {
        match action {
            CliEarlyAction::ShowHelp => {
                println!("{}", cli_help_text());
                return;
            }
            CliEarlyAction::ShowVersion => {
                println!("{}", cli_version_text());
                return;
            }
            CliEarlyAction::UnknownFlag(flag) => {
                eprintln!("error: unrecognized option '{flag}'\n\nRun 'etgold --help' for usage.");
                std::process::exit(2);
            }
            CliEarlyAction::InvalidArg(msg) => {
                eprintln!("error: {msg}");
                std::process::exit(2);
            }
        }
    }
    // Parse and validate `--scene <file.toml>` before GPU checks or Bevy startup so invalid
    // scene files fail immediately with a readable message and non-zero exit.
    if let Some(scene_path) = launch.scene_path.clone() {
        match etgold_cgame::ScenePlan::from_file(&scene_path) {
            Ok(plan) => {
                let out_dir =
                    resolve_scene_out_dir(&scene_path, &plan, launch.scene_out.as_deref());
                apply_scene_plan_to_launch(&mut launch, &plan);
                launch.scene = Some(capture::SceneLaunchConfig {
                    source_path: scene_path,
                    out_dir,
                    plan,
                });
            }
            Err(err) => {
                eprintln!(
                    "error: invalid scene file '{}': {err}",
                    scene_path.display()
                );
                std::process::exit(2);
            }
        }
    }
    // Startup GPU minimum-spec check: runs after `--help`/`--version` so CLI metadata flags
    // still work on headless machines, and before `crash::install_panic_hook()` / Bevy startup so
    // unsupported GPUs get a clean dialog and exit instead of a crash log or panic. Reuses the
    // initialized `RenderResources` via `RenderCreation::Manual` to avoid double wgpu startup.
    let Some(startup_render_resources) =
        hardware_profile::enforce_and_take_startup_render_resources()
    else {
        std::process::exit(1);
    };
    let gpu_probe_ms = process_started_at.elapsed().as_secs_f64() * 1000.0;
    // First, so a panic anywhere during startup still leaves a crash log.
    crash::install_panic_hook();
    let mut lines = initial_startup_lines(&launch);
    let pre_startup = StartupCommands {
        lines: lines.clone(),
    };
    if (launch.benchmark_frames.is_some() || launch.benchmark_startup)
        && pre_startup.variable("cl_profile").is_none()
    {
        // Keep automated benchmarks from pausing on the first-launch profile modal.
        lines.push("set cl_profile benchmark".to_owned());
    }
    let (win_w, win_h) = resolve_initial_window_size(&launch, &pre_startup);
    if launch.window_width.is_some() || launch.window_height.is_some() {
        // Keep `VideoSettingsPlugin` aligned with explicit `--width` / `--height` overrides.
        lines.push("set r_mode -1".to_owned());
        lines.push(format!("set r_customwidth {win_w}"));
        lines.push(format!("set r_customheight {win_h}"));
        lines.push("set r_fullscreen 0".to_owned());
        lines.push("set r_noborder 0".to_owned());
    }
    let startup = StartupCommands { lines };
    // Cover the desktop during startup, before the profile's display settings load.
    let initial_mode = match startup
        .variable("r_fullscreen")
        .and_then(|v| v.trim().parse::<i32>().ok())
    {
        Some(0) => WindowMode::Windowed,
        _ => WindowMode::BorderlessFullscreen(MonitorSelection::Primary),
    };
    let present_mode = initial_present_mode(&startup);
    launch.home_path = startup.home_path(crate::ui::wizard::default_etgold_home_path);
    launch.fs_game = startup.fs_game();
    crash::set_log_dir(launch.home_path.join(&launch.fs_game));
    launch.et_dir = resolve_base_path(
        launch.et_dir.take(),
        &startup,
        std::env::var("ETGOLD_ET_DIR").ok(),
    );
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
    let preset_explicit = launch.preset_explicit;
    let initial_vfx = match initial_preset {
        VisualPreset::EtGold => VfxQuality::Ultra,
        VisualPreset::Classic => VfxQuality::Classic,
    };
    let offline_preview_cfg = render::gamemodels::OfflineScriptedPreviewConfig {
        enabled: launch.preview_scripted_entities.unwrap_or(true),
    };

    let automated_run = launch.screenshot_path.is_some()
        || launch.screenshot_screen.is_some()
        || launch.benchmark_frames.is_some()
        || launch.benchmark_startup
        || launch.scene.is_some();
    let suppress_intro = automated_run || launch.launches_map_or_demo();
    let clock_cfg =
        resolve_presentation_clock_config(&launch, launch.scene.as_ref().map(|s| s.plan.time));
    let mut presentation_clock = render::PresentationClock::from_scene_time(clock_cfg);
    if presentation_clock.is_fixed_step()
        && (launch.scene.is_some() || launch.screenshot_path.is_some())
    {
        // Hold fixed-step clock at `start_ms` until startup, map load, and render pipeline
        // compilation settle so every run steps through identical frames.
        presentation_clock.set_paused(true);
    }
    let watch_control = if launch.watch {
        match capture::WatchControlChannel::start(launch.control_path.as_deref()) {
            Ok(channel) => Some(channel),
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        }
    } else {
        None
    };
    // On Metal, direct draws can share one CPU-built mesh binding across the main,
    // prepass and shadow phases. This improves throughput but can lengthen drawable
    // waits. Prefer steadier GPU pacing by default and for explicit Hi-Z requests.
    let cpu_meshes = cfg!(all(target_os = "macos", debug_assertions))
        && std::env::var("ETGOLD_CPU_MESHES").as_deref() == Ok("1")
        && !render::egw_world::gpu_culling::gpu_occlusion_supported_for_platform(
            None,
            true,
            std::env::var(render::egw_world::gpu_culling::EGW_GPU_OCCLUSION_ENV)
                .ok()
                .as_deref(),
        );
    let mut app = App::new();
    if let Some(channel) = watch_control {
        app.insert_resource(channel);
    }
    app.insert_resource(presentation_clock);
    app.insert_resource(roq::CinematicLaunchConfig { suppress_intro });
    if let Some(et_dir) = &launch.et_dir {
        // `apply_launch_args_system` mounts this directory itself; tell the
        // wizard scan to skip its own auto-detect/confirm so the VFS and the
        // shader library are only built once per launch.
        app.insert_resource(crate::ui::wizard::LaunchDataDirOverride(et_dir.clone()));
    }
    if let Some(mode) = launch.update_dialog {
        app.insert_resource(mode);
    }
    // Keep `ComputeTaskPool` capped for low-contention ECS scheduling while sizing
    // `AsyncComputeTaskPool` for the remaining cores so background map loads scale on 8+ cores
    // without ever monopolizing ECS compute workers.
    let total_cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let task_pool_options = build_task_pool_options(total_cores);

    let hardware_tier_override = launch.hardware_tier.clone();
    app.insert_resource(ClearColor(crate::ui::brand::STARTUP_CLEAR_COLOR))
        .insert_resource(ProcessLaunchTiming {
            started_at: process_started_at,
            gpu_probe_ms,
        })
        .insert_resource(offline_preview_cfg)
        .insert_resource(launch)
        .insert_resource(startup)
        .add_plugins(
            DefaultPlugins
                .set(bevy::pbr::PbrPlugin {
                    use_gpu_instance_buffer_builder: !cpu_meshes,
                    ..default()
                })
                .set(RenderPlugin {
                    render_creation: RenderCreation::Manual(Box::new(startup_render_resources)),
                    ..default()
                })
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "ETGold — Wolfenstein: Enemy Territory".to_string(),
                        name: Some(crate::ui::brand::WINDOW_APP_ID.to_owned()),
                        resolution: WindowResolution::new(win_w, win_h),
                        mode: initial_mode,
                        position: WindowPosition::Centered(MonitorSelection::Primary),
                        resize_constraints: crate::ui::brand::primary_window_resize_constraints(),
                        present_mode,
                        desired_maximum_frame_latency: input::pacing::DEFAULT_FRAME_LATENCY,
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
                .set(bevy::app::TaskPoolPlugin { task_pool_options }),
        )
        // Night lighting eye adaptation (`render::night`) uses Bevy's histogram auto exposure.
        .add_plugins(bevy::post_process::auto_exposure::AutoExposurePlugin)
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
            HardwareProfilePlugin,
            EtI18nPlugin,
            EtMotdPlugin,
            net_features::EtNetFeaturesPlugin,
            demo_play::EtDemoPlaybackPlugin,
            roq::EtCinematicPlugin,
        ))
        .insert_resource(HardwareAutoConfigPolicy {
            explicit_preset_override: preset_explicit,
            cli_tier_override: hardware_tier_override,
        })
        .insert_resource(initial_vfx)
        .add_systems(
            Startup,
            (
                setup_initial_camera,
                apply_launch_args_system.after(crate::ui::wizard::init_wizard_scan_system),
            ),
        );
    if cpu_meshes {
        // Core3d and shadow phase extraction consult the adapter capability independently
        // of PbrPlugin. Keep the phase layout in sync, including after device recovery.
        app.sub_app_mut(RenderApp).add_systems(
            RenderStartup,
            (|mut support: ResMut<GpuPreprocessingSupport>| {
                support.max_supported_mode = GpuPreprocessingMode::None;
                info!("Using shared CPU mesh bindings for Metal direct draws");
            })
            .after(init_gpu_resource::<GpuPreprocessingSupport>),
        );
    }
    capture::configure(&mut app);
    // `CL_Shutdown`: quit and window close disconnect from the server.
    app.add_systems(Last, crate::bridge::net_loop::disconnect_on_exit_system);
    configure_low_contention_executors(&mut app);

    if let AppExit::Error(code) = app.run() {
        if let Some(fatal) = crash::take_fatal_render_error() {
            eprintln!("\n{}\n{}\n", fatal.title, fatal.message);
            if !automated_run {
                hardware_profile::show_native_error_dialog(&fatal.title, &fatal.message);
            }
        }
        std::process::exit(i32::from(code.get()));
    }
}

/// Switches micro-system schedules in Main and `RenderApp` to [`SingleThreadedExecutor`] to avoid
/// per-frame `ComputeTaskPool` condvar wakeup/park thrashing and cross-schedule contention between
/// pipelined `Main` and `Render` threads. Heavy data-parallel passes (`check_visibility`, terrain
/// decode, etc.) still fan out across `ComputeTaskPool` / `AsyncComputeTaskPool` explicitly.
fn configure_low_contention_executors(app: &mut App) {
    use bevy::core_pipeline::schedule::{Core2d, Core3d};
    use bevy::ecs::schedule::{ScheduleLabel, Schedules, SingleThreadedExecutor};
    use bevy::render::RenderApp;
    use bevy::render::renderer::RenderGraph;

    fn set_single_threaded(world: &mut World, label: impl ScheduleLabel) {
        if let Some(mut schedules) = world.get_resource_mut::<Schedules>()
            && let Some(schedule) = schedules.get_mut(label)
        {
            schedule.set_executor(SingleThreadedExecutor::new());
        }
    }

    let main_world = app.world_mut();
    set_single_threaded(main_world, First);
    set_single_threaded(main_world, PreUpdate);
    set_single_threaded(main_world, Update);
    set_single_threaded(main_world, PostUpdate);
    set_single_threaded(main_world, Last);

    if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
        let render_world = render_app.world_mut();
        // On macOS/iOS `bevy_render::view::window::create_surfaces` uses `NonSendMarker` and relies
        // on `MultiThreadedExecutor` dispatching it through `PipelinedRenderingPlugin`'s
        // `MainThreadExecutor` onto the OS main thread (`NSView` requirement). Keep `Render` on its
        // default executor there while still running `RenderGraph` / `Core3d` / `Core2d` single-threaded.
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        set_single_threaded(render_world, bevy::render::Render);
        set_single_threaded(render_world, RenderGraph);
        set_single_threaded(render_world, Core3d);
        set_single_threaded(render_world, Core2d);
    }
}

fn setup_initial_camera(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    egui_settings: Option<ResMut<bevy_egui::EguiGlobalSettings>>,
) {
    spawn_freecam_camera(
        &mut commands,
        Transform::from_xyz(0.0, 64.0, 128.0).looking_at(Vec3::ZERO, Vec3::Y),
        &settings,
    );
    // UI and egui live on their own SDR camera so the world camera can idle behind opaque
    // menus and cinematics; keep egui from also claiming the world camera.
    if let Some(mut egui_settings) = egui_settings {
        egui_settings.auto_create_primary_context = false;
    }
    crate::render::occlusion::spawn_ui_camera(&mut commands);
}

#[allow(clippy::too_many_arguments)]
fn apply_launch_args_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    mut session: ResMut<ClientGameSession>,
    mut config_state: ResMut<ConfigState>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
    mut offline: ResMut<crate::bridge::offline::OfflinePlayer>,
    startup: Res<StartupCommands>,
) {
    // Screenshot / benchmark / `--scene` runs keep the fixed free-cam viewpoint instead of
    // spawning a local player that falls to the floor, and never persist temporary capture cvars
    // (such as `cg_draw2D 0`, `cg_drawGun 0`, `s_volume 0`) back to `etconfig.cfg`.
    let scripted_capture = launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.scene.is_some();
    offline.viewer_only = scripted_capture;
    config_state.set_read_only(scripted_capture);
    if let Some(et_dir) = &launch.et_dir {
        // `--et-dir`, `+set fs_basepath`, `ETGOLD_ET_DIR` or the persisted `fs_basepath`.
        // `+set fs_basegame` adds the base-game layer between etmain and fs_game.
        let vfs_config = VfsConfig::new(et_dir, &launch.home_path, &launch.fs_game)
            .with_base_game(startup.fs_basegame());
        config::mount_vfs(&mut commands, &mut session, &vfs_config);
        config_state.record_mount(vfs_config);
    }

    if let Some(screen) = launch.screenshot_screen {
        match screen {
            ScreenshotScreen::Wizard => next_screen.set(UiScreen::FirstLaunchWizard),
            ScreenshotScreen::Main | ScreenshotScreen::Options => {
                next_screen.set(UiScreen::MainMenu);
            }
            ScreenshotScreen::Browser => next_screen.set(UiScreen::ServerBrowser),
            ScreenshotScreen::Explore if launch.map.is_none() => {
                next_screen.set(UiScreen::MainMenu);
            }
            ScreenshotScreen::Explore
            | ScreenshotScreen::Limbo
            | ScreenshotScreen::Hud
            | ScreenshotScreen::Scoreboard
            | ScreenshotScreen::Esc
            | ScreenshotScreen::Debrief => next_screen.set(UiScreen::InGame),
        }
    }

    if launch.scene.is_none()
        && let Some(map_name) = &launch.map
    {
        info!(map = %map_name, "Auto-loading map from --map");
        // Launch commands flow through the command buffer like console input.
        cmd_writer.write(ConsoleCommandEvent(format!("map \"{map_name}\"")));
    }
}
