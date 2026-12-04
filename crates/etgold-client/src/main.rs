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

/// Early-exit CLI actions handled before initializing Bevy/windowing (#141).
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
    /// `--update-dialog <open|download>`: scripted update dialog for screenshots (#171).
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
/// HTTP, WebSocket, or empty paths) and fails cleanly on non-Unix platforms (#44).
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
/// (`--time-ms`, `--fixed-step-ms`, `--seed`) taking precedence over a scene file's `[time]` block
/// (#42).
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
    // scene files fail immediately with a readable message and non-zero exit (#41).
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
    // Startup GPU minimum-spec check (#48): runs after `--help`/`--version` so CLI metadata flags
    // still work on headless machines, and before `crash::install_panic_hook()` / Bevy startup so
    // unsupported GPUs get a clean dialog and exit instead of a crash log or panic.
    if !hardware_profile::enforce_startup_gpu_compatibility() {
        std::process::exit(1);
    }
    // First, so a panic anywhere during startup still leaves a crash log (#101).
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
        // compilation settle so every run steps through identical frames (#42).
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
    // without ever monopolizing ECS compute workers (#109).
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
    // `CL_Shutdown`: quit and window close disconnect from the server (#234).
    app.add_systems(Last, crate::bridge::net_loop::disconnect_on_exit_system);

    if let AppExit::Error(code) = app.run() {
        std::process::exit(i32::from(code.get()));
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
    // menus and cinematics (#209); keep egui from also claiming the world camera.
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
/// spawning dozens of idle threads (#109).
const MAX_ASYNC_COMPUTE_TASK_POOL_THREADS: usize = 16;

/// Machine-sized thread counts for Bevy's task pools (#109).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TaskPoolSizing {
    io_threads: usize,
    async_compute_threads: usize,
    compute_threads: usize,
}

/// Computes bounded `IoTaskPool`, `AsyncComputeTaskPool`, and `ComputeTaskPool` thread counts for
/// a machine with `total_cores` logical CPUs (#109).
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
/// [`compute_task_pool_sizing`] (#109).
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
        assert!(args.preset_explicit);

        let startup = StartupCommands {
            lines: vec![
                "set r_mode -1".to_owned(),
                "set r_customwidth 1920".to_owned(),
                "set r_customheight 1080".to_owned(),
            ],
        };
        assert_eq!(resolve_initial_window_size(&args, &startup), (2560, 1080));
        let plain = parse(&[]);
        assert!(!plain.preset_explicit);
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
        assert!(cli_help_text().contains("--connect"));
        assert!(cli_help_text().contains("et://"));
    }

    #[test]
    fn parses_connect_and_offline_preview_flags() {
        let args = parse(&[
            "--connect",
            "127.0.0.1:27969",
            "--cam-pos",
            "10,20,30",
            "--cam-look",
            "40,50,60",
            "--screenshot",
            "/tmp/shot.png",
            "--no-preview-scripted-entities",
        ]);
        assert_eq!(args.early_action, None);
        assert_eq!(args.console_lines, vec!["connect 127.0.0.1:27969"]);
        assert!(args.launches_map_or_demo());
        assert_eq!(args.cam_pos_et, Some(glam::Vec3::new(10.0, 20.0, 30.0)));
        assert_eq!(args.cam_look_et, Some(glam::Vec3::new(40.0, 50.0, 60.0)));
        assert_eq!(args.preview_scripted_entities, Some(false));

        let enabled = parse(&["--preview-scripted-entities"]);
        assert_eq!(enabled.preview_scripted_entities, Some(true));
    }

    #[test]
    fn parses_scene_flags_and_merges_plan_defaults() {
        let args = parse(&[
            "--scene",
            "scenes/wall.toml",
            "--scene-out",
            "/tmp/scene_out",
            "+set",
            "fs_homepath",
            "/tmp/hp",
        ]);
        assert_eq!(args.early_action, None);
        assert_eq!(args.scene_path, Some(PathBuf::from("scenes/wall.toml")));
        assert_eq!(args.scene_out, Some(PathBuf::from("/tmp/scene_out")));

        let missing = parse(&["--scene"]);
        assert!(matches!(
            missing.early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));

        let plan = etgold_cgame::ScenePlan::parse_str(
            r#"
map = "oasis"
preset = "classic"
width = 1600
height = 900
out = "target/scenes/from_toml"
cvars = { cg_draw2D = 0, s_volume = 0 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid scene");

        // CLI `--scene-out` beats TOML `out`; without CLI, TOML `out` wins.
        assert_eq!(
            resolve_scene_out_dir(
                std::path::Path::new("scenes/wall.toml"),
                &plan,
                args.scene_out.as_deref()
            ),
            PathBuf::from("/tmp/scene_out")
        );
        assert_eq!(
            resolve_scene_out_dir(std::path::Path::new("scenes/wall.toml"), &plan, None),
            PathBuf::from("target/scenes/from_toml")
        );

        let mut merged = args;
        apply_scene_plan_to_launch(&mut merged, &plan);
        assert_eq!(merged.preset, VisualPreset::Classic);
        assert!(merged.preset_explicit);
        assert_eq!(merged.window_width, Some(1600));
        assert_eq!(merged.window_height, Some(900));

        // Explicit CLI `--preset` and `--width` take precedence over TOML defaults.
        let mut cli_override = parse(&["--preset", "etgold", "--width", "1920"]);
        apply_scene_plan_to_launch(&mut cli_override, &plan);
        assert_eq!(cli_override.preset, VisualPreset::EtGold);
        assert_eq!(cli_override.window_width, Some(1920));
        assert_eq!(cli_override.window_height, Some(900));

        merged.scene = Some(capture::SceneLaunchConfig {
            source_path: PathBuf::from("scenes/wall.toml"),
            out_dir: PathBuf::from("/tmp/scene_out"),
            plan,
        });
        let lines = initial_startup_lines(&merged);
        assert_eq!(lines[0], "set com_ignorecrash 1");
        assert!(lines.contains(&"set cg_draw2D 0".to_owned()));
        assert!(lines.contains(&"set s_volume 0".to_owned()));
        assert_eq!(
            lines.last().map(String::as_str),
            Some("set fs_homepath /tmp/hp")
        );
    }

    #[test]
    fn parses_capture_time_flags_and_enforces_cli_precedence_over_scene() {
        let frozen = parse(&["--time-ms", "12000", "--seed", "7"]);
        assert_eq!(frozen.early_action, None);
        assert_eq!(frozen.time_ms, Some(12_000));
        assert_eq!(frozen.fixed_step_ms, None);
        assert_eq!(frozen.seed, Some(7));
        assert_eq!(
            resolve_presentation_clock_config(&frozen, None),
            etgold_cgame::SceneTime {
                mode: etgold_cgame::SceneTimeMode::Frozen { ms: 12_000 },
                seed: Some(7),
            }
        );

        let fixed = parse(&["--fixed-step-ms", "16", "--time-ms", "5000", "--seed", "99"]);
        assert_eq!(fixed.early_action, None);
        assert_eq!(
            resolve_presentation_clock_config(&fixed, None),
            etgold_cgame::SceneTime {
                mode: etgold_cgame::SceneTimeMode::FixedStep {
                    start_ms: 5_000,
                    step_ms: 16,
                },
                seed: Some(99),
            }
        );

        // Scene `[time]` applies when CLI flags are omitted.
        let scene_fixed = etgold_cgame::SceneTime {
            mode: etgold_cgame::SceneTimeMode::FixedStep {
                start_ms: 12_000,
                step_ms: 33,
            },
            seed: Some(7),
        };
        let plain = parse(&[]);
        assert_eq!(
            resolve_presentation_clock_config(&plain, Some(scene_fixed)),
            scene_fixed
        );

        // CLI `--time-ms` alone overrides scene `fixed_step_ms` with `Frozen`, preserving scene seed.
        let cli_freeze = parse(&["--time-ms", "2000"]);
        assert_eq!(
            resolve_presentation_clock_config(&cli_freeze, Some(scene_fixed)),
            etgold_cgame::SceneTime {
                mode: etgold_cgame::SceneTimeMode::Frozen { ms: 2_000 },
                seed: Some(7),
            }
        );

        // CLI `--fixed-step-ms` overrides step while preserving scene `start_ms`; CLI `--seed` wins.
        let cli_step = parse(&["--fixed-step-ms", "16", "--seed", "42"]);
        assert_eq!(
            resolve_presentation_clock_config(&cli_step, Some(scene_fixed)),
            etgold_cgame::SceneTime {
                mode: etgold_cgame::SceneTimeMode::FixedStep {
                    start_ms: 12_000,
                    step_ms: 16,
                },
                seed: Some(42),
            }
        );

        // Invalid / missing values trigger CliEarlyAction::InvalidArg (exit code 2).
        assert!(matches!(
            parse(&["--time-ms"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
        assert!(matches!(
            parse(&["--time-ms", "999999999"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
        assert!(matches!(
            parse(&["--fixed-step-ms", "0"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
        assert!(matches!(
            parse(&["--fixed-step-ms", "1001"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
        assert!(matches!(
            parse(&["--seed", "notanumber"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
    }

    #[test]
    fn parses_watch_and_control_flags_and_enforces_local_only_constraints() {
        let watched = parse(&["--scene", "scenes/wall.toml", "--watch"]);
        assert_eq!(watched.early_action, None);
        assert!(watched.watch);
        assert_eq!(watched.control_path, None);
        assert!(initial_startup_lines(&watched).contains(&"set com_ignorecrash 1".to_owned()));

        // Flag order (`--watch` before `--scene`) is accepted.
        let reversed = parse(&["--watch", "--scene", "scenes/wall.toml"]);
        assert_eq!(reversed.early_action, None);
        assert!(reversed.watch);

        // `--watch` without `--scene` fails cleanly with InvalidArg.
        assert!(matches!(
            parse(&["--watch"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));

        // `--control` without a value fails cleanly.
        assert!(matches!(
            parse(&["--scene", "scenes/wall.toml", "--control"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));

        // Network URLs and empty paths are rejected (local Unix socket only).
        for bad in [
            "",
            "   ",
            "tcp://127.0.0.1:9000",
            "http://localhost:8080/ctrl",
            "ws://127.0.0.1:9001",
        ] {
            let res = parse(&["--scene", "scenes/wall.toml", "--watch", "--control", bad]);
            assert!(
                matches!(res.early_action, Some(CliEarlyAction::InvalidArg(_))),
                "expected InvalidArg for --control {bad:?}"
            );
        }

        // Local socket path works on Unix (and implies `--watch`); non-Unix rejects cleanly.
        let with_sock = parse(&[
            "--scene",
            "scenes/wall.toml",
            "--control",
            "/tmp/etgold.sock",
        ]);
        #[cfg(unix)]
        {
            assert_eq!(with_sock.early_action, None);
            assert!(with_sock.watch);
            assert_eq!(
                with_sock.control_path,
                Some(PathBuf::from("/tmp/etgold.sock"))
            );
        }
        #[cfg(not(unix))]
        assert!(matches!(
            with_sock.early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
    }

    #[test]
    fn parses_timedemo_cli_flag_and_queues_startup_commands() {
        let args = parse(&["--timedemo", "native128.dm_84"]);
        assert_eq!(args.early_action, None);
        assert_eq!(args.timedemo.as_deref(), Some("native128.dm_84"));
        assert_eq!(
            args.console_lines,
            vec!["timedemo 1", "demo native128.dm_84"]
        );
        assert!(args.launches_map_or_demo());
        let lines = initial_startup_lines(&args);
        assert_eq!(
            lines,
            vec![
                "set com_ignorecrash 1",
                "timedemo 1",
                "demo native128.dm_84"
            ]
        );
        assert!(cli_help_text().contains("--timedemo"));

        // Demo paths containing spaces are properly quoted.
        let spaced = parse(&["--timedemo", "my bench.dm_84"]);
        assert_eq!(
            spaced.console_lines,
            vec!["timedemo 1", "demo \"my bench.dm_84\""]
        );

        // Missing or blank demo argument triggers InvalidArg.
        assert!(matches!(
            parse(&["--timedemo"]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
        assert!(matches!(
            parse(&["--timedemo", "   "]).early_action,
            Some(CliEarlyAction::InvalidArg(_))
        ));
    }

    #[test]
    fn task_pool_sizing_reserves_compute_and_scales_async_across_core_counts() {
        let cases = [
            (1, 1, 1, 1),
            (2, 1, 1, 2),
            (4, 1, 2, 2),
            (8, 2, 4, 3),
            (16, 2, 4, 11),
            (32, 2, 4, 16),
        ];
        for (cores, expected_io, expected_compute, expected_async) in cases {
            let sizing = compute_task_pool_sizing(cores);
            assert_eq!(
                sizing,
                TaskPoolSizing {
                    io_threads: expected_io,
                    compute_threads: expected_compute,
                    async_compute_threads: expected_async,
                },
                "unexpected sizing for {cores} cores"
            );
            assert!(sizing.compute_threads >= 1);
            assert!(sizing.compute_threads <= MAX_COMPUTE_TASK_POOL_THREADS);
            if cores >= 4 {
                assert!(sizing.compute_threads >= 2);
            }
            if cores >= 2 {
                assert!(sizing.async_compute_threads >= 2);
            }
            if cores >= 8 {
                assert!(sizing.compute_threads + sizing.async_compute_threads + 1 <= cores);
            }
            let opts = build_task_pool_options(cores);
            assert_eq!(opts.io.min_threads, expected_io);
            assert_eq!(opts.io.max_threads, expected_io);
            assert_eq!(opts.compute.min_threads, expected_compute);
            assert_eq!(opts.compute.max_threads, expected_compute);
            assert_eq!(opts.async_compute.min_threads, expected_async);
            assert_eq!(opts.async_compute.max_threads, expected_async);
        }
        assert!(
            compute_task_pool_sizing(8).async_compute_threads
                < compute_task_pool_sizing(16).async_compute_threads
        );
        assert!(
            compute_task_pool_sizing(16).async_compute_threads
                < compute_task_pool_sizing(32).async_compute_threads
        );
    }
}
