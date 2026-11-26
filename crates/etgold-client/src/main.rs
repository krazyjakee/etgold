//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Bevy system queries are inherently verbose; Bevy recommends allowing this lint.
#![allow(clippy::type_complexity)]

// The client modules live in the `etgold_client` library target; importing them here (instead
// of re-declaring them with `mod`) keeps `crate::<module>` paths working while the ~126k-line
// client is compiled and unit-tested once, not twice.
use etgold_client::{
    audio, bridge, cmd, config, crash, demo_play, diagnostics, i18n, input, irc, logging, motd,
    net_features, profile, render, roq, screenshot, ui, vfx,
};

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;

use bevy::audio::AudioPlugin as BevyDefaultAudioPlugin;
use bevy::ecs::system::SystemParam;
use bevy::log::{DEFAULT_FILTER, LogPlugin};
use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, save_to_disk};
use bevy::window::{
    MonitorSelection, PresentMode, PrimaryWindow, WindowPosition, WindowResolution,
};
use etgold_cgame::{GameStateKind, PlayerInfo, Team as CgTeam};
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
use crate::screenshot::{
    BenchmarkRecorder, EtScreenshotPlugin, LogoLayoutMeta, ScreenshotMeta, ScreenshotScreen,
};
use crate::ui::debriefing::{DebriefingState, KillStats, MapVoteEntry};
use crate::ui::ingame_menu::{IngameMenuState, IngamePage};
use crate::ui::menu_backdrop::BackdropLayer;
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot};
use crate::ui::wizard::WizardIdentity;
use crate::ui::{
    ChatChannel, ChatEntry, CvarStore, EtUiPlugin, HudViewModel, KillFeedEntry, LimboViewModel,
    MapExplorerState, MapMarker, MapMarkerKind, ModCompatibility, PlayerClass, ScoreboardPlayer,
    ScoreboardViewModel, ServerBrowserState, ServerEntry, SpawnPointPin, Team, UiOverlays,
    UiScreen, WizardState,
};
use crate::vfx::{EtVfxPlugin, VfxQuality};

/// Early-exit CLI actions handled before initializing Bevy/windowing (#141).
#[derive(Debug, Clone, PartialEq, Eq)]
enum CliEarlyAction {
    ShowHelp,
    ShowVersion,
    UnknownFlag(String),
}

/// Startup CLI options for launching directly into a map, capturing UI/map screenshots, or
/// benchmarking frame times.
#[derive(Resource, Debug, Clone, Default)]
struct LaunchArgs {
    /// Early-exit CLI action (`--help`, `--version`, or unrecognized `--*` option).
    early_action: Option<CliEarlyAction>,
    et_dir: Option<PathBuf>,
    map: Option<String>,
    preset: VisualPreset,
    screenshot_path: Option<PathBuf>,
    /// Optional deterministic UI screen capture target (`--screenshot-screen <screen>`).
    screenshot_screen: Option<ScreenshotScreen>,
    /// Optional path for screenshot layout metadata JSON (`--screenshot-meta <path.json>`).
    screenshot_meta_path: Option<PathBuf>,
    /// Optional minimum elapsed seconds after ready before capturing (`--screenshot-delay-secs`).
    screenshot_delay_secs: Option<f64>,
    /// Optional minimum rendered frames after ready before capturing (`--screenshot-frames`).
    screenshot_frames: Option<u32>,
    /// Optional window width override (`--width <W>`).
    window_width: Option<u32>,
    /// Optional window height override (`--height <H>`).
    window_height: Option<u32>,
    /// Optional frame count for automated performance benchmark (`--benchmark-frames <N>`).
    benchmark_frames: Option<u32>,
    /// Optional JSON output path for benchmark percentiles (`--benchmark-out <path.json>`).
    benchmark_out: Option<PathBuf>,
    /// Optional ET Z-up camera position `[x, y, z]`.
    cam_pos_et: Option<glam::Vec3>,
    /// Optional ET Z-up camera look-at target `[x, y, z]`.
    cam_look_et: Option<glam::Vec3>,
    /// Options page selected at startup and opened with Options (`--options-tab <tab>`).
    options_tab: Option<crate::ui::settings::SettingsTab>,
    /// `--update-dialog <open|download>`: scripted update dialog for screenshots (#171).
    update_dialog: Option<diagnostics::ScriptedUpdateDialog>,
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
    screen_configured: bool,
    frames_after_ready: u32,
    elapsed_after_ready: f64,
    /// Consecutive frames with no render pipelines left compiling.
    idle_frames: u32,
    captured: bool,
    frames_after_capture: u32,
}

/// Internal state machine for `--benchmark-frames <N>` performance measurement.
#[derive(Resource, Debug)]
struct BenchmarkState {
    recorder: BenchmarkRecorder,
    idle_frames: u32,
    ready: bool,
}

/// Warmup frames skipped before recording `--benchmark-frames` frame times.
const BENCHMARK_WARMUP_FRAMES: u32 = 16;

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
    parse_launch_args_from(std::env::args().skip(1))
}

/// The ET data directory to mount: `--et-dir`, then `+set fs_basepath` (`FS_Startup`), then
/// `ETGOLD_ET_DIR`. `None` falls back to the persisted `fs_basepath` / the first-launch wizard.
fn resolve_base_path(
    flag: Option<PathBuf>,
    startup: &StartupCommands,
    env: Option<String>,
) -> Option<PathBuf> {
    let non_empty = |v: String| {
        let v = v.trim().to_owned();
        (!v.is_empty()).then(|| PathBuf::from(v))
    };
    flag.or_else(|| startup.variable("fs_basepath").and_then(non_empty))
        .or_else(|| env.and_then(non_empty))
}

/// Parses `--flag value` options and ET-style `+command args...` console lines
/// (`Com_ParseCommandLine`): every `+word` starts a new line and following plain words are its
/// arguments. Known `--` flags are handled wherever they appear; once a `+` command is being
/// collected, other `-`/`--` words (`+set name --Pro--`) are its arguments, not CLI flags.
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
        let in_command = !args.console_lines.is_empty();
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
            "--screenshot-screen" => {
                if let Some(s) = it.next() {
                    args.screenshot_screen = ScreenshotScreen::from_arg(&s);
                }
            }
            "--screenshot-meta" => {
                if let Some(p) = it.next() {
                    args.screenshot_meta_path = Some(PathBuf::from(p));
                }
            }
            "--screenshot-delay-secs" => {
                if let Some(v) = it.next()
                    && let Ok(secs) = v.parse::<f64>()
                    && secs.is_finite()
                    && secs >= 0.0
                {
                    args.screenshot_delay_secs = Some(secs);
                }
            }
            "--screenshot-frames" => {
                if let Some(v) = it.next()
                    && let Ok(frames) = v.parse::<u32>()
                {
                    args.screenshot_frames = Some(frames.max(1));
                }
            }
            "--width" => {
                if let Some(v) = it.next()
                    && let Ok(w) = v.parse::<u32>()
                    && w >= 320
                {
                    args.window_width = Some(w);
                }
            }
            "--height" => {
                if let Some(v) = it.next()
                    && let Ok(h) = v.parse::<u32>()
                    && h >= 240
                {
                    args.window_height = Some(h);
                }
            }
            "--benchmark-frames" => {
                if let Some(v) = it.next()
                    && let Ok(frames) = v.parse::<u32>()
                    && frames > 0
                {
                    args.benchmark_frames = Some(frames);
                }
            }
            "--benchmark-out" => {
                if let Some(p) = it.next() {
                    args.benchmark_out = Some(PathBuf::from(p));
                }
            }
            "-h" | "--help" if !in_command => {
                if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::ShowHelp);
                }
            }
            "-V" | "--version" if !in_command => {
                if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::ShowVersion);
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
            "--options-tab" => {
                if let Some(v) = it.next() {
                    args.options_tab = crate::ui::settings::SettingsTab::from_arg(&v);
                }
            }
            "--update-dialog" => {
                if let Some(v) = it.next() {
                    args.update_dialog = diagnostics::ScriptedUpdateDialog::from_arg(&v);
                }
            }
            flag if flag.starts_with("--") && !in_command => {
                if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::UnknownFlag(flag.to_owned()));
                }
            }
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

fn resolve_initial_window_size(launch: &LaunchArgs, startup: &StartupCommands) -> (u32, u32) {
    let custom_mode = startup
        .variable("r_mode")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_none_or(|m| m == -1);
    let cvar_w = custom_mode
        .then(|| startup.variable("r_customwidth"))
        .flatten()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&w| w >= 320);
    let cvar_h = custom_mode
        .then(|| startup.variable("r_customheight"))
        .flatten()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&h| h >= 240);
    (
        launch.window_width.or(cvar_w).unwrap_or(1280),
        launch.window_height.or(cvar_h).unwrap_or(720),
    )
}

/// The present mode for `r_swapInterval` from `+set`, so the window is created with it instead
/// of being reconfigured on its first frame (`apply_swap_interval_system`).
fn initial_present_mode(startup: &StartupCommands) -> PresentMode {
    crate::input::pacing::present_mode_for_swap_interval(
        startup
            .variable("r_swapInterval")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0),
    )
}

fn preset_label(preset: VisualPreset) -> &'static str {
    match preset {
        VisualPreset::Ultra => "ultra",
        VisualPreset::Enhanced => "enhanced",
        VisualPreset::Classic => "classic",
    }
}

/// Default log filter layered on top of Bevy's defaults. `RUST_LOG` directives
/// are appended by [`LogPlugin`] and override these per target.
///
/// `bevy_core_pipeline::tonemapping` is capped at `error`: Classic (SDR) cameras deliberately
/// keep a non-default `ColorGrading` with `Tonemapping::None` because `q3_enhanced.wgsl` applies
/// it in-shader (#208), so Bevy's "grading has no effect" warning is a false positive that would
/// otherwise land on the console overlay.
fn default_log_filter() -> String {
    format!("{DEFAULT_FILTER},wgpu=warn,naga=warn,bevy_core_pipeline::tonemapping=error")
}

fn cli_version_text() -> String {
    format!(
        "ETGold {} ({}-{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn cli_help_text() -> String {
    format!(
        "{ver}\n\
         Modern Wolfenstein: Enemy Territory (Protocol 84) game client\n\n\
         USAGE:\n  \
           etgold [OPTIONS] [+command args...] [et://host[:port][/password]]\n\n\
         OPTIONS:\n  \
           -h, --help                Print this help information and exit\n  \
           -V, --version             Print version information and exit\n  \
           --et-dir <DIR>            Override Wolfenstein: Enemy Territory base data directory\n  \
           --map <NAME>              Load a map directly on startup (e.g. oasis, goldrush)\n  \
           --preset <PRESET>         Initial visual preset: ultra | enhanced | classic\n  \
           --width <PX>              Initial window width in pixels (min 320)\n  \
           --height <PX>             Initial window height in pixels (min 240)\n  \
           --options-tab <TAB>       Options page shown when Options opens (e.g. visual_lab)\n\n\
         CONSOLE COMMANDS:\n  \
           +set <cvar> <value>       Set a console variable at startup (e.g. +set fs_basepath ...)\n  \
           +connect <host[:port]>    Connect directly to a server\n  \
           +exec <file.cfg>          Execute a config script\n  \
           et://host[:port][/pass]   Launch and connect via ET URI scheme",
        ver = cli_version_text()
    )
}

fn main() {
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
        }
    }
    // First, so a panic anywhere during startup still leaves a crash log (#101).
    crash::install_panic_hook();
    let mut lines = launch.console_lines.clone();
    if launch.screenshot_path.is_some() || launch.benchmark_frames.is_some() {
        // Automated captures and benchmarks must never wait on the crash safe-mode prompt.
        lines.insert(0, "set com_ignorecrash 1".to_owned());
    }
    let pre_startup = StartupCommands {
        lines: lines.clone(),
    };
    if launch.benchmark_frames.is_some() && pre_startup.variable("cl_profile").is_none() {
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
    let initial_vfx = match initial_preset {
        VisualPreset::Ultra => VfxQuality::Ultra,
        VisualPreset::Enhanced => VfxQuality::Enhanced,
        VisualPreset::Classic => VfxQuality::Classic,
    };

    let suppress_intro = launch.screenshot_path.is_some()
        || launch.screenshot_screen.is_some()
        || launch.benchmark_frames.is_some()
        || launch.map.is_some()
        || launch.console_lines.iter().any(|l| {
            let lower = l.trim_start().to_ascii_lowercase();
            lower.starts_with("map ")
                || lower.starts_with("devmap ")
                || lower.starts_with("connect ")
                || lower.starts_with("demo ")
        });
    let mut app = App::new();
    app.insert_resource(roq::CinematicLaunchConfig { suppress_intro });
    if let Some(et_dir) = &launch.et_dir {
        // `apply_launch_args_system` mounts this directory itself; tell the
        // wizard scan to skip its own auto-detect/confirm so the VFS and the
        // shader library are only built once per launch.
        app.insert_resource(crate::ui::wizard::LaunchDataDirOverride(et_dir.clone()));
    }
    if let Some(frames) = launch.benchmark_frames {
        app.insert_resource(BenchmarkState {
            recorder: BenchmarkRecorder::new(frames, BENCHMARK_WARMUP_FRAMES),
            idle_frames: 0,
            ready: false,
        });
    }
    if let Some(mode) = launch.update_dialog {
        app.insert_resource(mode);
    }
    let track_pipelines_idle =
        launch.screenshot_path.is_some() || launch.benchmark_frames.is_some();
    // Cap `ComputeTaskPool` threads on high-core-count CPUs: Bevy's default spawns one compute
    // worker per remaining logical core (e.g. 16 on a 24-thread CPU), which causes heavy futex
    // wakeup/park contention across hundreds of micro-systems every frame. Four compute workers
    // preserve parallel ECS scheduling and map texture decoding while cutting CPU usage and
    // improving frame times substantially.
    const MAX_COMPUTE_TASK_POOL_THREADS: usize = 4;
    let mut task_pool_options = bevy::app::TaskPoolOptions::default();
    task_pool_options.compute.max_threads = MAX_COMPUTE_TASK_POOL_THREADS;

    app.insert_resource(ClearColor(crate::ui::brand::STARTUP_CLEAR_COLOR))
        .insert_resource(launch)
        .insert_resource(startup)
        .init_resource::<ScreenshotCaptureState>()
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "ETGold — Wolfenstein: Enemy Territory".to_string(),
                        name: Some(crate::ui::brand::WINDOW_APP_ID.to_owned()),
                        resolution: WindowResolution::new(win_w, win_h),
                        position: WindowPosition::Centered(MonitorSelection::Primary),
                        resize_constraints: crate::ui::brand::primary_window_resize_constraints(),
                        present_mode,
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
                .set(bevy::app::TaskPoolPlugin { task_pool_options })
                .disable::<BevyDefaultAudioPlugin>()
                // Render synchronously on the main thread rather than 1 frame behind in a
                // pipelined render thread: cuts display latency by a full frame so jump /
                // strafe ground-contact cues stay tight (like ET:Legacy's synchronous loop).
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>(),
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
        .add_systems(
            Update,
            (
                apply_screenshot_screen_system
                    .after(crate::ui::debriefing::update_debriefing_system),
                apply_launch_camera_system
                    .after(render::handle_load_map_requests_system)
                    .after(render::freecam_movement_system),
                screenshot_capture_system
                    .after(apply_screenshot_screen_system)
                    .after(apply_launch_camera_system),
                benchmark_frames_system,
                apply_options_tab_system,
            ),
        )
        // `CL_Shutdown`: quit and window close disconnect from the server (#234).
        .add_systems(Last, crate::bridge::net_loop::disconnect_on_exit_system);

    let pipelines_idle = PipelinesIdle::default();
    app.insert_resource(pipelines_idle.clone());
    if track_pipelines_idle && let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app.insert_resource(pipelines_idle).add_systems(
            bevy::render::Render,
            track_pipelines_idle_system.in_set(bevy::render::RenderSystems::Cleanup),
        );
    }
    app.run();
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
    // menus and cinematics (#209); keep egui from also claiming the world camera.
    if let Some(mut egui_settings) = egui_settings {
        egui_settings.auto_create_primary_context = false;
    }
    crate::render::occlusion::spawn_ui_camera(&mut commands);
}

/// Selects the `--options-tab` page once, so Options (and `--screenshot-screen options`) opens on
/// it, e.g. the Visual Lab sign-off screenshots (`scripts/visual_ab/capture_visual_lab.sh`).
/// With `--map`, entering the map closes overlays, so an Options screenshot keeps Options open.
fn apply_options_tab_system(
    launch: Res<LaunchArgs>,
    mut draft: ResMut<crate::ui::settings::SettingsDraft>,
    mut overlays: ResMut<UiOverlays>,
    mut done: Local<bool>,
) {
    if launch.map.is_some()
        && launch.screenshot_screen == Some(ScreenshotScreen::Options)
        && !overlays.show_settings
    {
        overlays.show_settings = true;
    }
    if *done {
        return;
    }
    *done = true;
    if let Some(tab) = launch.options_tab {
        tab.open_in(&mut draft);
    }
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
    // Screenshot / benchmark `--map` runs keep the fixed free-cam viewpoint instead of spawning
    // a local player that falls to the floor.
    offline.viewer_only = launch.screenshot_path.is_some() || launch.benchmark_frames.is_some();
    if let Some(et_dir) = &launch.et_dir {
        // `--et-dir`, `+set fs_basepath`, `ETGOLD_ET_DIR` or the persisted `fs_basepath`.
        // `+set fs_basegame` adds the base-game layer between etmain and fs_game (#254).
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

    if let Some(map_name) = &launch.map {
        info!(map = %map_name, "Auto-loading map from --map");
        // Launch commands flow through the command buffer like console input.
        cmd_writer.write(ConsoleCommandEvent(format!("map \"{map_name}\"")));
    }
}

#[derive(SystemParam)]
struct ScreenshotUiState<'w> {
    next_screen: ResMut<'w, NextState<UiScreen>>,
    overlays: ResMut<'w, UiOverlays>,
    ingame_menu: ResMut<'w, IngameMenuState>,
    map_explorer: ResMut<'w, MapExplorerState>,
    wizard: ResMut<'w, WizardState>,
    cvars: Res<'w, CvarStore>,
    browser: ResMut<'w, ServerBrowserState>,
    limbo: ResMut<'w, LimboViewModel>,
    hud: ResMut<'w, HudViewModel>,
    scoreboard: ResMut<'w, ScoreboardViewModel>,
    debrief: ResMut<'w, DebriefingState>,
    session: ResMut<'w, ClientGameSession>,
}

fn populate_sample_browser(browser: &mut ServerBrowserState) {
    if !browser.servers.is_empty() {
        return;
    }
    let samples = [
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), 27960),
            "^3ETGold ^7Official Oasis #1",
            "oasis",
            "legacy",
            18,
            6,
            32,
            24,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11)), 27960),
            "^1Axis ^7vs ^4Allies ^7Goldrush",
            "goldrush",
            "etmain",
            14,
            4,
            24,
            37,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 12)), 27960),
            "^2Competitive ^7Radar Stopwatch",
            "radar",
            "legacy",
            12,
            0,
            16,
            19,
        ),
        (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 13)), 27960),
            "^6Fueldump ^724/7 Campaign",
            "fueldump",
            "legacy",
            22,
            2,
            32,
            48,
        ),
    ];
    for (address, hostname, map_name, fs_game, humans, bots, max_players, ping_ms) in samples {
        browser.servers.push(ServerEntry {
            address,
            hostname: hostname.to_owned(),
            map_name: map_name.to_owned(),
            fs_game: fs_game.to_owned(),
            human_players: humans,
            bot_players: bots,
            max_players,
            ping_ms,
            pure: true,
            needs_password: false,
            compatibility: ModCompatibility::classify(fs_game),
        });
    }
    browser.selected = browser.servers.first().map(|s| s.address);
    browser.status_message = "4 servers listed (deterministic preview)".to_owned();
}

fn populate_sample_hud(hud: &mut HudViewModel) {
    if hud.health > 0 {
        return;
    }
    hud.health = 112;
    hud.max_health = 125;
    hud.stamina = 0.82;
    hud.ammo_clip = 28;
    hud.ammo_reserve = 96;
    hud.weapon_name = "MP40".to_owned();
    hud.charge_fraction = 0.75;
    hud.xp = 240;
    hud.rank = 3;
    hud.rank_name = "Sergeant".to_owned();
    hud.team = Team::Axis;
    hud.player_class = PlayerClass::Medic;
    hud.yaw_deg = 45.0;
    hud.reinforce_secs = 14;
    hud.round_time_secs = 412;
    hud.round_limit_secs = 1800;
    hud.objective_summary = "Defend the Old City Wall & Anti-Tank Guns".to_owned();
    hud.feedback.playing = true;
    hud.feedback.free_spectating = false;
    hud.feedback.time_limit_ms = 1_800_000;
    hud.feedback.level_elapsed_ms = 412_000;
    hud.kill_feed.push(KillFeedEntry {
        attacker: "^1Hans".to_owned(),
        victim: "^4Miller".to_owned(),
        weapon: "MP40".to_owned(),
        ttl_secs: 8.0,
    });
    hud.chat_log.push(ChatEntry {
        channel: ChatChannel::Team,
        sender: "^1Klara".to_owned(),
        message: "Hold the Garrison courtyard!".to_owned(),
        ttl_secs: 10.0,
    });
}

fn populate_sample_limbo(limbo: &mut LimboViewModel, map_name: &str) {
    if !limbo.map_name.is_empty() {
        return;
    }
    limbo.selected_team = Team::Allies;
    limbo.selected_class = PlayerClass::Engineer;
    limbo.selected_weapon = "Thompson".to_owned();
    limbo.selected_spawn_id = 1;
    limbo.map_name = map_name.to_owned();
    limbo.map_briefing = "Breach the Old City Wall and destroy both Pak 75mm guns.".to_owned();
    limbo.spawn_points = vec![
        SpawnPointPin {
            id: 1,
            name: "Allied Camp".to_owned(),
            norm_pos: [0.22, 0.78],
            team: Team::Allies,
        },
        SpawnPointPin {
            id: 2,
            name: "Old City".to_owned(),
            norm_pos: [0.48, 0.52],
            team: Team::Allies,
        },
        SpawnPointPin {
            id: 3,
            name: "Axis Garrison".to_owned(),
            norm_pos: [0.78, 0.25],
            team: Team::Axis,
        },
    ];
    limbo.markers = vec![
        MapMarker {
            label: "North Pak 75mm Gun".to_owned(),
            norm_pos: [0.68, 0.30],
            kind: MapMarkerKind::Objective,
            team: Team::Axis,
        },
        MapMarker {
            label: "Old City Wall".to_owned(),
            norm_pos: [0.54, 0.48],
            kind: MapMarkerKind::Hazard,
            team: Team::Allies,
        },
    ];
}

fn populate_sample_scoreboard(scoreboard: &mut ScoreboardViewModel, map_name: &str) {
    if !scoreboard.axis_players.is_empty() || !scoreboard.allies_players.is_empty() {
        return;
    }
    scoreboard.server_name = "^3ETGold ^7Official Oasis".to_owned();
    scoreboard.map_name = map_name.to_owned();
    scoreboard.campaign_name = "North Africa (Map 1/3)".to_owned();
    scoreboard.gametype = "Objective".to_owned();
    scoreboard.axis_score = 1;
    scoreboard.allies_score = 2;
    scoreboard.axis_players = vec![
        ScoreboardPlayer {
            name: "^1Otto".to_owned(),
            class: PlayerClass::Soldier,
            xp: 310,
            ping_ms: 28,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^1Klara".to_owned(),
            class: PlayerClass::Medic,
            xp: 265,
            ping_ms: 34,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^7[BOT]Weber".to_owned(),
            class: PlayerClass::Engineer,
            xp: 180,
            ping_ms: 0,
            ready: true,
            is_bot: true,
        },
    ];
    scoreboard.allies_players = vec![
        ScoreboardPlayer {
            name: "^4Miller".to_owned(),
            class: PlayerClass::Engineer,
            xp: 340,
            ping_ms: 21,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^4Carter".to_owned(),
            class: PlayerClass::FieldOps,
            xp: 225,
            ping_ms: 42,
            ready: true,
            is_bot: false,
        },
        ScoreboardPlayer {
            name: "^7[BOT]Hayes".to_owned(),
            class: PlayerClass::CovertOps,
            xp: 195,
            ping_ms: 0,
            ready: true,
            is_bot: true,
        },
    ];
    scoreboard.spectators = vec!["^3Observer".to_owned()];
}

fn populate_sample_debrief(
    debrief: &mut DebriefingState,
    session: &mut ClientGameSession,
    map_name: &str,
) {
    let st = &mut session.cgame.state;
    if st.match_info.map_name.is_empty() {
        st.match_info.map_name = map_name.to_owned();
    }
    st.match_info.game_state = GameStateKind::Intermission;
    st.match_info.winner = Some(CgTeam::Allies);
    if st.players.is_empty() {
        for (cid, raw) in [
            (0, r"\n\^4Miller\t\2\c\2\r\5\w\8"),
            (1, r"\n\^1Otto\t\1\c\0\r\4\w\3"),
            (2, r"\n\^4Carter\t\2\c\3\r\3\w\8"),
            (3, r"\n\^1Klara\t\1\c\1\r\4\w\3"),
        ] {
            if let Some(info) = PlayerInfo::parse_configstring(cid, raw) {
                st.players.insert(cid, info);
            }
        }
    }
    if debrief.kills.is_empty() {
        debrief.kills.insert(
            0,
            KillStats {
                kills: 24,
                assists: 7,
                deaths: 11,
                gibs: 9,
                ..KillStats::default()
            },
        );
        debrief.kills.insert(
            1,
            KillStats {
                kills: 21,
                assists: 4,
                deaths: 14,
                gibs: 6,
                ..KillStats::default()
            },
        );
        debrief.accuracies.insert(0, (38.5, 22.0));
        debrief.accuracies.insert(1, (34.2, 18.5));
        debrief.times.insert(0, (0, 620, 620));
        debrief.times.insert(1, (620, 0, 620));
        debrief.selected_client = 0;
        debrief.map_vote.maps = vec![
            MapVoteEntry {
                bsp: "goldrush".to_owned(),
                id: 0,
                last_played: 2,
                times_played: 5,
            },
            MapVoteEntry {
                bsp: "radar".to_owned(),
                id: 1,
                last_played: 4,
                times_played: 3,
            },
            MapVoteEntry {
                bsp: "fueldump".to_owned(),
                id: 2,
                last_played: 0,
                times_played: 1,
            },
        ];
        debrief.map_vote.votes = vec![5, 3, 2];
        debrief.map_vote.voters = (10, 12);
    }
    debrief.intermission = true;
    debrief.show = true;
}

/// Deterministically sets UI screens, overlays, and representative view-model state when
/// `--screenshot-screen` is active.
fn apply_screenshot_screen_system(
    launch: Res<LaunchArgs>,
    mut state: ResMut<ScreenshotCaptureState>,
    mut ui: ScreenshotUiState,
) {
    let Some(screen) = launch.screenshot_screen else {
        return;
    };
    let map_name = launch.map.as_deref().unwrap_or("oasis");

    // `update_debriefing_system` resets `db.intermission` when offline; re-assert every frame.
    if screen == ScreenshotScreen::Debrief {
        populate_sample_debrief(&mut ui.debrief, &mut ui.session, map_name);
    }
    if screen == ScreenshotScreen::Explore && launch.map.is_none() {
        ui.map_explorer.open_modal();
        ui.map_explorer.scan_if_needed(ui.session.vfs.as_ref());
    }

    if state.screen_configured {
        return;
    }
    state.screen_configured = true;

    *ui.overlays = UiOverlays::default();
    ui.ingame_menu.open = false;
    ui.ingame_menu.page = IngamePage::Main;
    ui.map_explorer.close_modal();
    if screen != ScreenshotScreen::Debrief {
        ui.debrief.intermission = false;
        ui.debrief.show = false;
    }

    match screen {
        ScreenshotScreen::Wizard => {
            ui.next_screen.set(UiScreen::FirstLaunchWizard);
            if ui.wizard.detected.is_empty() {
                ui.wizard.rescan_for_home(&launch.home_path);
            }
            if ui.wizard.identity.is_none() {
                ui.wizard.identity = Some(WizardIdentity::from_cvars(&ui.cvars.0));
            }
        }
        ScreenshotScreen::Main => {
            ui.next_screen.set(UiScreen::MainMenu);
        }
        ScreenshotScreen::Browser => {
            ui.next_screen.set(UiScreen::ServerBrowser);
            populate_sample_browser(&mut ui.browser);
        }
        ScreenshotScreen::Options => {
            ui.next_screen.set(UiScreen::MainMenu);
            ui.overlays.show_settings = true;
        }
        ScreenshotScreen::Explore => {
            if launch.map.is_some() {
                ui.next_screen.set(UiScreen::InGame);
            } else {
                ui.next_screen.set(UiScreen::MainMenu);
                ui.map_explorer.open_modal();
                ui.map_explorer.scan_if_needed(ui.session.vfs.as_ref());
            }
        }
        ScreenshotScreen::Limbo => {
            ui.next_screen.set(UiScreen::InGame);
            ui.overlays.show_limbo = true;
            populate_sample_limbo(&mut ui.limbo, map_name);
        }
        ScreenshotScreen::Hud => {
            ui.next_screen.set(UiScreen::InGame);
            populate_sample_hud(&mut ui.hud);
        }
        ScreenshotScreen::Scoreboard => {
            ui.next_screen.set(UiScreen::InGame);
            ui.overlays.show_scoreboard = true;
            populate_sample_scoreboard(&mut ui.scoreboard, map_name);
        }
        ScreenshotScreen::Esc => {
            ui.next_screen.set(UiScreen::InGame);
            ui.ingame_menu.open = true;
            ui.ingame_menu.page = IngamePage::Main;
        }
        ScreenshotScreen::Debrief => {
            ui.next_screen.set(UiScreen::InGame);
            populate_sample_debrief(&mut ui.debrief, &mut ui.session, map_name);
        }
    }
}

fn measure_logo_layout(
    logos: &Query<(&BackdropLayer, &VfsImageSlot, &Node, &Visibility)>,
    ui_images: &UiVfsImages,
    ui_scale: f32,
) -> Option<LogoLayoutMeta> {
    let scale = ui_scale.max(0.01);
    for (layer, slot, node, vis) in logos {
        if *layer != BackdropLayer::Logo || *vis == Visibility::Hidden {
            continue;
        }
        let px = |val: Val| match val {
            Val::Px(v) => v * scale,
            _ => 0.0,
        };
        let rect_x = px(node.left);
        let rect_y = px(node.top);
        let rect_w = px(node.width);
        let rect_h = px(node.height);
        let Some(img) = ui_images.get(&slot.path) else {
            continue;
        };
        let texture_width = img.size.x;
        let texture_height = img.size.y;
        let texture_aspect = texture_width as f32 / texture_height.max(1) as f32;
        let rendered_aspect = if rect_h > 1e-4 { rect_w / rect_h } else { 0.0 };
        return Some(LogoLayoutMeta {
            path: slot.path.clone(),
            texture_width,
            texture_height,
            texture_aspect,
            rect_x,
            rect_y,
            rect_w,
            rect_h,
            rendered_aspect,
        });
    }
    None
}

/// Holds the `--cam-pos` / `--cam-look` viewpoint of a scripted `--screenshot` /
/// `--benchmark-frames` run. Runs every frame after the map loader's spawn relocation and the
/// free-cam (which stands still in these runs), and only writes when the camera differs, so
/// the requested view is exact whatever order the map load and the capture land in.
fn apply_launch_camera_system(
    launch: Res<LaunchArgs>,
    mut cameras: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
) {
    if launch.screenshot_path.is_none() && launch.benchmark_frames.is_none() {
        return;
    }
    let Some(pos_et) = launch.cam_pos_et else {
        return;
    };
    let view = render::launch_view_transform(pos_et, launch.cam_look_et);
    if let Ok((mut tf, mut ctrl)) = cameras.single_mut()
        && *tf != view
    {
        *tf = view;
        ctrl.sync_angles_from_transform(&view);
    }
}

#[allow(clippy::too_many_arguments)]
fn screenshot_capture_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    mut state: ResMut<ScreenshotCaptureState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    logos: Query<(&BackdropLayer, &VfsImageSlot, &Node, &Visibility)>,
    ui_images: Res<UiVfsImages>,
    ui_scale: Res<UiScale>,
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

    if !state.captured {
        state.frames_after_ready += 1;
        state.elapsed_after_ready += time.delta_secs_f64();
        if pipelines_idle.0.load(std::sync::atomic::Ordering::Relaxed) {
            state.idle_frames += 1;
        } else {
            state.idle_frames = 0;
        }
        let min_frames = launch.screenshot_frames.unwrap_or(SCREENSHOT_MIN_FRAMES);
        let min_delay_secs = launch.screenshot_delay_secs.unwrap_or(0.0);
        let delay_met = state.elapsed_after_ready >= min_delay_secs;
        let ready = state.frames_after_ready >= min_frames
            && state.idle_frames >= SCREENSHOT_IDLE_FRAMES
            && delay_met;
        let max_frames = SCREENSHOT_MAX_FRAMES.max(min_frames.saturating_add(600));
        if ready || (delay_met && state.frames_after_ready >= max_frames) {
            if !ready {
                warn!("render pipelines still compiling; capturing screenshot anyway");
            }
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let meta_path = launch.screenshot_meta_path.clone().or_else(|| {
                launch
                    .screenshot_screen
                    .is_some()
                    .then(|| path.with_extension("meta.json"))
            });
            if let Some(meta_path) = meta_path {
                let (width, height) = windows
                    .single()
                    .map(|w| (w.physical_width(), w.physical_height()))
                    .unwrap_or((1280, 720));
                let meta = ScreenshotMeta {
                    screen: launch
                        .screenshot_screen
                        .map_or_else(|| "map".to_owned(), |s| s.as_str().to_owned()),
                    width,
                    height,
                    elapsed_secs: state.elapsed_after_ready,
                    frames: state.frames_after_ready,
                    map: loaded.map_name.clone().or_else(|| launch.map.clone()),
                    logo: measure_logo_layout(&logos, &ui_images, ui_scale.0),
                };
                if let Err(err) = meta.write_json(&meta_path) {
                    warn!(path = %meta_path.display(), %err, "Failed to write screenshot metadata");
                }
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

fn benchmark_frames_system(
    launch: Res<LaunchArgs>,
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    pipelines_idle: Res<PipelinesIdle>,
    bench: Option<ResMut<BenchmarkState>>,
    mut workload: Option<ResMut<crate::diagnostics::RenderWorkloadStats>>,
    mut exit_writer: MessageWriter<AppExit>,
) {
    let Some(mut bench) = bench else {
        return;
    };
    if bench.recorder.is_finished() {
        return;
    }

    let needs_map = launch.map.is_some()
        || launch.console_lines.iter().any(|l| {
            let lower = l.trim_start().to_ascii_lowercase();
            lower.starts_with("map ")
                || lower.starts_with("devmap ")
                || lower.starts_with("connect ")
                || lower.starts_with("demo ")
        });
    if needs_map && loaded.bsp.is_none() {
        return;
    }
    if !bench.ready {
        if pipelines_idle.0.load(std::sync::atomic::Ordering::Relaxed) {
            bench.idle_frames += 1;
        } else {
            bench.idle_frames = 0;
        }
        if bench.idle_frames < SCREENSHOT_IDLE_FRAMES {
            return;
        }
        bench.ready = true;
        if let Some(workload) = workload.as_deref_mut() {
            workload.reset_peak();
        }
    }

    let delta_ms = time.delta_secs_f64() * 1000.0;
    if let Some(summary) = bench.recorder.record_frame(delta_ms) {
        let preset = preset_label(launch.preset);
        let map = loaded.map_name.as_deref().or(launch.map.as_deref());
        let demo = launch.console_lines.iter().find_map(|l| {
            let trimmed = l.trim_start();
            trimmed
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("demo "))
                .then(|| trimmed[5..].trim())
        });
        info!(
            preset,
            frames = summary.frames,
            p50_fps = format_args!("{:.1}", summary.p50_fps),
            p95_fps = format_args!("{:.1}", summary.p95_fps),
            p99_fps = format_args!("{:.1}", summary.p99_fps),
            mean_fps = format_args!("{:.1}", summary.mean_fps),
            min_fps = format_args!("{:.1}", summary.min_fps),
            p50_ms = format_args!("{:.2}", summary.p50_ms),
            p95_ms = format_args!("{:.2}", summary.p95_ms),
            p99_ms = format_args!("{:.2}", summary.p99_ms),
            "Benchmark complete"
        );
        // Draw workload (#213): CPU-culled mesh draws per view kind and queued phase commands.
        if let Some(stats) = workload.as_deref() {
            let (last, peak) = (stats.last, stats.peak);
            info!(
                preset,
                cameras = last.cameras,
                main_view_meshes = last.main_view_meshes,
                secondary_view_meshes = last.secondary_view_meshes,
                shadow_meshes = last.shadow_meshes,
                total_mesh_draws = last.total_mesh_draws(),
                phase_draw_commands = last.phase_draw_commands,
                peak_total_mesh_draws = peak.total_mesh_draws(),
                peak_main_view_meshes = peak.main_view_meshes,
                peak_shadow_meshes = peak.shadow_meshes,
                peak_phase_draw_commands = peak.phase_draw_commands,
                "Benchmark draw workload"
            );
        }
        if let Some(out_path) = &launch.benchmark_out {
            if let Err(err) = summary.write_json(out_path, preset, map, demo) {
                warn!(path = %out_path.display(), %err, "Failed to write benchmark JSON");
            } else {
                info!(path = %out_path.display(), "Benchmark JSON written");
            }
        }
        exit_writer.write(AppExit::Success);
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
    fn dash_words_inside_plus_commands_are_arguments() {
        let args = parse(&[
            "+set", "name", "--Pro--", "+set", "password", "--secret", "+set", "cl_note", "-h",
            "-V", "--help", "--map", "oasis",
        ]);
        assert_eq!(args.early_action, None);
        assert_eq!(
            args.console_lines,
            vec![
                "set name --Pro--",
                "set password --secret",
                "set cl_note -h -V --help"
            ]
        );
        // Known flags still work after a `+` command.
        assert_eq!(args.map.as_deref(), Some("oasis"));
        // Before any `+` command they are CLI flags.
        assert_eq!(
            parse(&["--bogus", "+set", "name", "x"]).early_action,
            Some(CliEarlyAction::UnknownFlag("--bogus".to_owned()))
        );
        assert_eq!(parse(&["-h"]).early_action, Some(CliEarlyAction::ShowHelp));
    }

    #[test]
    fn set_fs_basepath_on_the_command_line_picks_the_mount() {
        let startup = StartupCommands {
            lines: vec!["set fs_basepath \"/opt/et data\"".to_owned()],
        };
        assert_eq!(
            resolve_base_path(None, &startup, Some("/env/et".to_owned())),
            Some(PathBuf::from("/opt/et data"))
        );
        // `--et-dir` wins, then `+set fs_basepath`, then `ETGOLD_ET_DIR`.
        assert_eq!(
            resolve_base_path(Some(PathBuf::from("/flag")), &startup, None),
            Some(PathBuf::from("/flag"))
        );
        let none = StartupCommands::default();
        assert_eq!(
            resolve_base_path(None, &none, Some(" /env/et ".to_owned())),
            Some(PathBuf::from("/env/et"))
        );
        let blank = StartupCommands {
            lines: vec!["set fs_basepath \"\"".to_owned()],
        };
        assert_eq!(resolve_base_path(None, &blank, Some(String::new())), None);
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

    #[test]
    fn parses_screenshot_screen_window_and_benchmark_flags() {
        let args = parse(&[
            "--screenshot",
            "/tmp/main.png",
            "--screenshot-screen",
            "main",
            "--screenshot-meta",
            "/tmp/main.meta.json",
            "--screenshot-delay-secs",
            "2.0",
            "--screenshot-frames",
            "30",
            "--width",
            "2560",
            "--height",
            "1080",
            "--benchmark-frames",
            "300",
            "--benchmark-out",
            "/tmp/bench.json",
            "--preset",
            "classic",
        ]);
        assert_eq!(args.screenshot_path, Some(PathBuf::from("/tmp/main.png")));
        assert_eq!(args.screenshot_screen, Some(ScreenshotScreen::Main));
        assert_eq!(
            args.screenshot_meta_path,
            Some(PathBuf::from("/tmp/main.meta.json"))
        );
        assert_eq!(args.screenshot_delay_secs, Some(2.0));
        assert_eq!(args.screenshot_frames, Some(30));
        assert_eq!(args.window_width, Some(2560));
        assert_eq!(args.window_height, Some(1080));
        assert_eq!(args.benchmark_frames, Some(300));
        assert_eq!(args.benchmark_out, Some(PathBuf::from("/tmp/bench.json")));
        assert_eq!(args.preset, VisualPreset::Classic);

        let startup = StartupCommands {
            lines: vec![
                "set r_mode -1".to_owned(),
                "set r_customwidth 1920".to_owned(),
                "set r_customheight 1080".to_owned(),
            ],
        };
        assert_eq!(resolve_initial_window_size(&args, &startup), (2560, 1080));
        let plain = parse(&[]);
        assert_eq!(resolve_initial_window_size(&plain, &startup), (1920, 1080));
    }

    #[test]
    fn initial_window_present_mode_follows_startup_swap_interval() {
        // The default `r_swapInterval 0` window starts without vsync, matching what
        // `apply_swap_interval_system` applies, so frame 1 doesn't reconfigure the swapchain.
        let none = StartupCommands { lines: Vec::new() };
        assert_eq!(initial_present_mode(&none), PresentMode::AutoNoVsync);
        let vsync = StartupCommands {
            lines: vec!["set r_swapInterval 1".to_owned()],
        };
        assert_eq!(initial_present_mode(&vsync), PresentMode::Fifo);
        let adaptive = StartupCommands {
            lines: vec!["set r_swapInterval -1".to_owned()],
        };
        assert_eq!(initial_present_mode(&adaptive), PresentMode::AutoVsync);
    }

    #[test]
    fn cli_help_version_and_unknown_flags_trigger_early_action() {
        assert_eq!(
            parse(&["--help"]).early_action,
            Some(CliEarlyAction::ShowHelp)
        );
        assert_eq!(parse(&["-h"]).early_action, Some(CliEarlyAction::ShowHelp));
        assert_eq!(
            parse(&["--version"]).early_action,
            Some(CliEarlyAction::ShowVersion)
        );
        assert_eq!(
            parse(&["-V"]).early_action,
            Some(CliEarlyAction::ShowVersion)
        );
        assert_eq!(
            parse(&["--bogus-flag"]).early_action,
            Some(CliEarlyAction::UnknownFlag("--bogus-flag".to_owned()))
        );
        assert!(cli_version_text().starts_with("ETGold "));
        assert!(cli_help_text().contains("--version"));
        assert!(cli_help_text().contains("et://"));
    }
}
