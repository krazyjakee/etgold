//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Bevy system queries are inherently verbose; Bevy recommends allowing this lint.
#![allow(clippy::type_complexity)]

// Import the library modules under their `crate::<module>` paths so each is compiled once.
use etgold_client::{
    audio, bridge, cmd, config, crash, demo_play, diagnostics, hardware_profile, i18n, input,
    logging, motd, net_features, profile, render, roq, screenshot, ui, vfx,
};

use std::path::PathBuf;

use bevy::audio::AudioPlugin as BevyDefaultAudioPlugin;
use bevy::log::{DEFAULT_FILTER, LogPlugin};
use bevy::prelude::*;
use bevy::render::RenderPlugin;
use bevy::render::settings::RenderCreation;
use bevy::window::{MonitorSelection, PresentMode, WindowPosition, WindowResolution};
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

mod capture;

/// Early-exit CLI actions handled before initializing Bevy/windowing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CliEarlyAction {
    ShowHelp,
    ShowVersion,
    UnknownFlag(String),
    InvalidArg(String),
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
    /// `true` when `--preset` was explicitly passed on the CLI (disables first-run auto-config).
    preset_explicit: bool,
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
    /// Optional demo name/path to run in `timedemo 1` benchmark mode (`--timedemo <demo>`, #54).
    timedemo: Option<String>,
    /// Optional ET Z-up camera position `[x, y, z]`.
    cam_pos_et: Option<glam::Vec3>,
    /// Optional ET Z-up camera look-at target `[x, y, z]`.
    cam_look_et: Option<glam::Vec3>,
    /// Options page selected at startup and opened with Options (`--options-tab <tab>`).
    options_tab: Option<crate::ui::settings::SettingsTab>,
    /// `--update-dialog <open|download>`: scripted update dialog for screenshots.
    update_dialog: Option<diagnostics::ScriptedUpdateDialog>,
    /// Optional override for offline-only scripted prop previews (`--preview-scripted-entities` /
    /// `--no-preview-scripted-entities`, #7). Defaults to enabled when offline.
    preview_scripted_entities: Option<bool>,
    /// Optional batch scene file (`--scene <file.toml>`, #41).
    scene_path: Option<PathBuf>,
    /// Optional output directory override for `--scene` (`--scene-out <dir>`, #41).
    scene_out: Option<PathBuf>,
    /// Persistent hot-reload watch session (`--watch`, #44).
    watch: bool,
    /// Optional local Unix domain socket path for the `--watch` control channel
    /// (`--control <path>`, #44). Opt-in local path only; never binds a network port.
    control_path: Option<PathBuf>,
    /// Optional capture timestamp (`--time-ms <ms>`, #42): freezes presentation time at `<ms>`,
    /// or sets `start_ms` when combined with `--fixed-step-ms`.
    time_ms: Option<u64>,
    /// Optional per-frame fixed presentation step (`--fixed-step-ms <ms>`, #42).
    fixed_step_ms: Option<u32>,
    /// Optional deterministic RNG seed for particles and procedural VFX (`--seed <n>`, #42).
    seed: Option<u64>,
    /// Parsed and validated `--scene` launch plan, populated before Bevy startup.
    scene: Option<capture::SceneLaunchConfig>,
    /// `+cmd args...` console lines (`+set name Foo`, `+exec x`, `+connect host:port`).
    console_lines: Vec<String>,
    /// Resolved `fs_homepath` (default `~/.etgold`, or `+set fs_homepath`).
    home_path: PathBuf,
    /// Resolved `fs_game` (default `etmain`, or `+set fs_game`).
    fs_game: String,
}

impl LaunchArgs {
    fn launches_map_or_demo(&self) -> bool {
        self.map.is_some()
            || self.scene.is_some()
            || self.console_lines.iter().any(|line| {
                let Some((command, _)) = line.trim_start().split_once(' ') else {
                    return false;
                };
                ["map", "devmap", "connect", "demo"]
                    .iter()
                    .any(|name| command.eq_ignore_ascii_case(name))
            })
    }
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

/// Validates `--control <path>` so it only ever accepts a local filesystem path (never TCP,
/// HTTP, WebSocket, or empty paths) and fails cleanly on non-Unix platforms.
fn validate_control_socket_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.contains('\0') {
        return Err("--control requires a non-empty local Unix socket path".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    for scheme in ["tcp://", "udp://", "http://", "https://", "ws://", "wss://"] {
        if lower.starts_with(scheme) {
            return Err(format!(
                "--control only accepts a local Unix socket path, not network address '{raw}'"
            ));
        }
    }
    #[cfg(not(unix))]
    {
        Err(
            "--control Unix domain sockets are only supported on Unix platforms \
             (stdin control channel is still available with --watch)"
                .to_owned(),
        )
    }
    #[cfg(unix)]
    Ok(PathBuf::from(raw))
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
            "--connect" => {
                if let Some(addr) = it.next() {
                    let trimmed = addr.trim();
                    if !trimmed.is_empty() {
                        args.console_lines
                            .push(format!("connect {}", config::quote_arg(trimmed)));
                    }
                }
            }
            "--preview-scripted-entities" => {
                args.preview_scripted_entities = Some(true);
            }
            "--no-preview-scripted-entities" => {
                args.preview_scripted_entities = Some(false);
            }
            "--preset" => {
                if let Some(p) = it.next() {
                    args.preset = VisualPreset::from_cvar(&p).unwrap_or(VisualPreset::EtGold);
                    args.preset_explicit = true;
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
            "--timedemo" => {
                if let Some(demo) = it.next() {
                    let trimmed = demo.trim();
                    if !trimmed.is_empty() {
                        args.timedemo = Some(trimmed.to_owned());
                        args.console_lines.push("timedemo 1".to_owned());
                        args.console_lines
                            .push(format!("demo {}", config::quote_arg(trimmed)));
                    } else if args.early_action.is_none() {
                        args.early_action = Some(CliEarlyAction::InvalidArg(
                            "--timedemo requires a demo name or path".to_owned(),
                        ));
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--timedemo requires a demo name or path".to_owned(),
                    ));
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
            "--scene" => {
                if let Some(p) = it.next() {
                    args.scene_path = Some(PathBuf::from(p));
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--scene requires a path to a .toml scene file".to_owned(),
                    ));
                }
            }
            "--scene-out" => {
                if let Some(p) = it.next() {
                    args.scene_out = Some(PathBuf::from(p));
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--scene-out requires an output directory path".to_owned(),
                    ));
                }
            }
            "--watch" => {
                args.watch = true;
            }
            "--control" => {
                if let Some(p) = it.next() {
                    match validate_control_socket_path(&p) {
                        Ok(path) => {
                            args.control_path = Some(path);
                            args.watch = true;
                        }
                        Err(msg) if args.early_action.is_none() => {
                            args.early_action = Some(CliEarlyAction::InvalidArg(msg));
                        }
                        Err(_) => {}
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--control requires a local Unix socket path".to_owned(),
                    ));
                }
            }
            "--time-ms" => {
                if let Some(v) = it.next() {
                    match v.parse::<u64>() {
                        Ok(ms) if ms <= etgold_cgame::MAX_SCENE_TIME_MS => {
                            args.time_ms = Some(ms);
                        }
                        _ if args.early_action.is_none() => {
                            args.early_action = Some(CliEarlyAction::InvalidArg(format!(
                                "--time-ms expects an integer in 0..={} (got '{v}')",
                                etgold_cgame::MAX_SCENE_TIME_MS
                            )));
                        }
                        _ => {}
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--time-ms requires a millisecond timestamp".to_owned(),
                    ));
                }
            }
            "--fixed-step-ms" => {
                if let Some(v) = it.next() {
                    match v.parse::<u32>() {
                        Ok(step)
                            if (etgold_cgame::MIN_FIXED_STEP_MS
                                ..=etgold_cgame::MAX_FIXED_STEP_MS)
                                .contains(&step) =>
                        {
                            args.fixed_step_ms = Some(step);
                        }
                        _ if args.early_action.is_none() => {
                            args.early_action = Some(CliEarlyAction::InvalidArg(format!(
                                "--fixed-step-ms expects an integer in {}..={} (got '{v}')",
                                etgold_cgame::MIN_FIXED_STEP_MS,
                                etgold_cgame::MAX_FIXED_STEP_MS
                            )));
                        }
                        _ => {}
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--fixed-step-ms requires a step size in milliseconds".to_owned(),
                    ));
                }
            }
            "--seed" => {
                if let Some(v) = it.next() {
                    match v.parse::<u64>() {
                        Ok(seed) => args.seed = Some(seed),
                        Err(_) if args.early_action.is_none() => {
                            args.early_action = Some(CliEarlyAction::InvalidArg(format!(
                                "--seed expects an unsigned 64-bit integer (got '{v}')"
                            )));
                        }
                        Err(_) => {}
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--seed requires an unsigned integer seed".to_owned(),
                    ));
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
    if args.early_action.is_none()
        && (args.watch || args.control_path.is_some())
        && args.scene_path.is_none()
    {
        args.early_action = Some(CliEarlyAction::InvalidArg(
            "--watch and --control require --scene <file.toml>".to_owned(),
        ));
    }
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

/// Default log filter layered on top of Bevy's defaults. `RUST_LOG` directives
/// are appended by [`LogPlugin`] and override these per target.
///
/// `bevy_core_pipeline::tonemapping` is capped at `error`: Classic (SDR) cameras deliberately
/// keep a non-default `ColorGrading` with `Tonemapping::None` because `q3_enhanced.wgsl` applies
/// it in-shader, so Bevy's "grading has no effect" warning is a false positive that would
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
           --connect <ADDR>          Connect directly to a server (alias for +connect)\n  \
           --timedemo <DEMO>         Benchmark a recorded demo with frame-time percentiles\n  \
           --preset <PRESET>         Initial visual preset: etgold | classic\n  \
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

fn resolve_scene_out_dir(
    scene_path: &std::path::Path,
    plan: &etgold_cgame::ScenePlan,
    cli_out: Option<&std::path::Path>,
) -> PathBuf {
    if let Some(dir) = cli_out {
        return dir.to_owned();
    }
    if let Some(dir) = &plan.out {
        return dir.clone();
    }
    let stem = scene_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("scene");
    PathBuf::from("target").join("scenes").join(stem)
}

fn apply_scene_plan_to_launch(launch: &mut LaunchArgs, plan: &etgold_cgame::ScenePlan) {
    if !launch.preset_explicit
        && let Some(preset) = plan.preset
    {
        launch.preset = match preset {
            etgold_cgame::ScenePreset::EtGold => VisualPreset::EtGold,
            etgold_cgame::ScenePreset::Classic => VisualPreset::Classic,
        };
        launch.preset_explicit = true;
    }
    if launch.window_width.is_none() {
        launch.window_width = plan.width;
    }
    if launch.window_height.is_none() {
        launch.window_height = plan.height;
    }
}

/// Resolves effective deterministic presentation clock & seed settings, with explicit CLI flags
/// (`--time-ms`, `--fixed-step-ms`, `--seed`) taking precedence over a scene file's `[time]` block.
fn resolve_presentation_clock_config(
    launch: &LaunchArgs,
    scene_time: Option<etgold_cgame::SceneTime>,
) -> etgold_cgame::SceneTime {
    let base = scene_time.unwrap_or_default();
    let mode = if let Some(step_ms) = launch.fixed_step_ms {
        let start_ms = launch.time_ms.unwrap_or(match base.mode {
            etgold_cgame::SceneTimeMode::FixedStep { start_ms, .. } => start_ms,
            etgold_cgame::SceneTimeMode::Live | etgold_cgame::SceneTimeMode::Frozen { .. } => 0,
        });
        etgold_cgame::SceneTimeMode::FixedStep { start_ms, step_ms }
    } else if let Some(ms) = launch.time_ms {
        etgold_cgame::SceneTimeMode::Frozen { ms }
    } else {
        base.mode
    };
    let seed = launch.seed.or(base.seed);
    etgold_cgame::SceneTime { mode, seed }
}

fn initial_startup_lines(launch: &LaunchArgs) -> Vec<String> {
    let mut lines = Vec::new();
    if launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.timedemo.is_some()
        || launch.scene.is_some()
        || launch.watch
    {
        // Automated captures, watch sessions, and benchmarks must never wait on the crash
        // safe-mode prompt.
        lines.push("set com_ignorecrash 1".to_owned());
    }
    if let Some(scene) = &launch.scene {
        for (name, value) in &scene.plan.cvars {
            lines.push(format!("set {name} {}", config::quote_arg(value)));
        }
    }
    lines.extend(launch.console_lines.iter().cloned());
    lines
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
    // unsupported GPUs get a clean dialog and exit instead of a crash log or panic.
    if !hardware_profile::enforce_startup_gpu_compatibility() {
        std::process::exit(1);
    }
    // First, so a panic anywhere during startup still leaves a crash log.
    crash::install_panic_hook();
    let mut lines = initial_startup_lines(&launch);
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
    let preset_explicit = launch.preset_explicit;
    let initial_vfx = match initial_preset {
        VisualPreset::EtGold => VfxQuality::Ultra,
        VisualPreset::Classic => VfxQuality::Classic,
    };
    let offline_preview_cfg = render::gamemodels::OfflineScriptedPreviewConfig {
        enabled: launch.preview_scripted_entities.unwrap_or(true),
    };

    let suppress_intro = launch.screenshot_path.is_some()
        || launch.screenshot_screen.is_some()
        || launch.benchmark_frames.is_some()
        || launch.scene.is_some()
        || launch.launches_map_or_demo();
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

    let primary_wgpu = hardware_profile::primary_wgpu_settings();

    app.insert_resource(ClearColor(crate::ui::brand::STARTUP_CLEAR_COLOR))
        .insert_resource(offline_preview_cfg)
        .insert_resource(launch)
        .insert_resource(startup)
        .add_plugins(
            DefaultPlugins
                .set(RenderPlugin {
                    render_creation: RenderCreation::from(primary_wgpu),
                    ..default()
                })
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
                .disable::<BevyDefaultAudioPlugin>(),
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
        })
        .insert_resource(initial_vfx)
        .add_systems(
            Startup,
            (
                setup_initial_camera,
                apply_launch_args_system.after(crate::ui::wizard::init_wizard_scan_system),
            ),
        );
    capture::configure(&mut app);
    // `CL_Shutdown`: quit and window close disconnect from the server.
    app.add_systems(Last, crate::bridge::net_loop::disconnect_on_exit_system);
    configure_low_contention_executors(&mut app);

    if let AppExit::Error(code) = app.run() {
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
    // spawning a local player that falls to the floor.
    offline.viewer_only = launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.scene.is_some();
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

/// Cap on ECS `ComputeTaskPool` workers to avoid futex wakeup/park contention across
/// micro-systems every frame.
const MAX_COMPUTE_TASK_POOL_THREADS: usize = 4;
/// Cap on `AsyncComputeTaskPool` workers so high-core CPUs scale background map loads without
/// spawning dozens of idle threads.
const MAX_ASYNC_COMPUTE_TASK_POOL_THREADS: usize = 16;

/// Machine-sized thread counts for Bevy's task pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TaskPoolSizing {
    io_threads: usize,
    async_compute_threads: usize,
    compute_threads: usize,
}

/// Computes bounded `IoTaskPool`, `AsyncComputeTaskPool`, and `ComputeTaskPool` thread counts for
/// a machine with `total_cores` logical CPUs.
///
/// Caps `ComputeTaskPool` at [`MAX_COMPUTE_TASK_POOL_THREADS`] for low-contention ECS scheduling
/// and sizes `AsyncComputeTaskPool` to `cores - compute - 1` (clamped to `2..=16` on multi-core
/// machines) so background map loads never stall ECS frames.
fn compute_task_pool_sizing(total_cores: usize) -> TaskPoolSizing {
    if total_cores <= 1 {
        return TaskPoolSizing {
            io_threads: 1,
            async_compute_threads: 1,
            compute_threads: 1,
        };
    }
    let io_threads = if total_cores >= 8 { 2 } else { 1 };
    let compute_threads = (total_cores / 2).clamp(1, MAX_COMPUTE_TASK_POOL_THREADS);
    let async_compute_threads = total_cores
        .saturating_sub(compute_threads)
        .saturating_sub(1)
        .clamp(2, MAX_ASYNC_COMPUTE_TASK_POOL_THREADS);
    TaskPoolSizing {
        io_threads,
        async_compute_threads,
        compute_threads,
    }
}

/// Builds Bevy [`bevy::app::TaskPoolOptions`] with exact thread counts from
/// [`compute_task_pool_sizing`].
fn build_task_pool_options(total_cores: usize) -> bevy::app::TaskPoolOptions {
    let sizing = compute_task_pool_sizing(total_cores);
    let mut options = bevy::app::TaskPoolOptions::default();
    options.io.min_threads = sizing.io_threads;
    options.io.max_threads = sizing.io_threads;
    options.async_compute.min_threads = sizing.async_compute_threads;
    options.async_compute.max_threads = sizing.async_compute_threads;
    options.compute.min_threads = sizing.compute_threads;
    options.compute.max_threads = sizing.compute_threads;
    options
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
