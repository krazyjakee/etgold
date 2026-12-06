//! CLI argument parsing, startup console line assembly, and launch-plan helpers.

use std::path::{Path, PathBuf};

use bevy::log::DEFAULT_FILTER;
use bevy::prelude::Resource;
use bevy::window::PresentMode;

use crate::bridge;
use crate::capture;
use crate::config::{self, StartupCommands};
use crate::diagnostics;
use crate::render::VisualPreset;
use crate::screenshot::ScreenshotScreen;

/// Early-exit CLI actions handled before initializing Bevy/windowing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliEarlyAction {
    ShowHelp,
    ShowVersion,
    UnknownFlag(String),
    InvalidArg(String),
}

/// Startup CLI options for launching directly into a map, capturing UI/map screenshots, or
/// benchmarking frame times.
#[derive(Resource, Debug, Clone, Default)]
pub struct LaunchArgs {
    /// Early-exit CLI action (`--help`, `--version`, or unrecognized `--*` option).
    pub early_action: Option<CliEarlyAction>,
    pub et_dir: Option<PathBuf>,
    pub map: Option<String>,
    pub preset: VisualPreset,
    /// `true` when `--preset` was explicitly passed on the CLI (disables first-run auto-config).
    pub preset_explicit: bool,
    pub screenshot_path: Option<PathBuf>,
    /// Optional deterministic UI screen capture target (`--screenshot-screen <screen>`).
    pub screenshot_screen: Option<ScreenshotScreen>,
    /// Optional path for screenshot layout metadata JSON (`--screenshot-meta <path.json>`).
    pub screenshot_meta_path: Option<PathBuf>,
    /// Optional minimum elapsed seconds after ready before capturing (`--screenshot-delay-secs`).
    pub screenshot_delay_secs: Option<f64>,
    /// Optional minimum rendered frames after ready before capturing (`--screenshot-frames`).
    pub screenshot_frames: Option<u32>,
    /// Optional window width override (`--width <W>`).
    pub window_width: Option<u32>,
    /// Optional window height override (`--height <H>`).
    pub window_height: Option<u32>,
    /// Optional frame count for automated performance benchmark (`--benchmark-frames <N>`).
    pub benchmark_frames: Option<u32>,
    /// Optional warmup frame override for `--benchmark-frames` (`--benchmark-warmup <N>`).
    pub benchmark_warmup: Option<u32>,
    /// Measure cold startup -> first interactive menu frame and exit (`--benchmark-startup`).
    pub benchmark_startup: bool,
    /// Optional JSON output path for benchmark percentiles (`--benchmark-out <path.json>`).
    pub benchmark_out: Option<PathBuf>,
    /// Optional hardware tier override (`--hardware-tier high|mid|low|low-classic|software`).
    pub hardware_tier: Option<String>,
    /// Optional demo name/path to run in `timedemo 1` benchmark mode (`--timedemo <demo>`).
    pub timedemo: Option<String>,
    /// Optional ET Z-up camera position `[x, y, z]`.
    pub cam_pos_et: Option<glam::Vec3>,
    /// Optional ET Z-up camera look-at target `[x, y, z]`.
    pub cam_look_et: Option<glam::Vec3>,
    /// Options page selected at startup and opened with Options (`--options-tab <tab>`).
    pub options_tab: Option<crate::ui::settings::SettingsTab>,
    /// `--update-dialog <open|download>`: scripted update dialog for screenshots.
    pub update_dialog: Option<diagnostics::ScriptedUpdateDialog>,
    /// Optional override for offline-only scripted prop previews (`--preview-scripted-entities` /
    /// `--no-preview-scripted-entities`). Defaults to enabled when offline.
    pub preview_scripted_entities: Option<bool>,
    /// Optional batch scene file (`--scene <file.toml>`).
    pub scene_path: Option<PathBuf>,
    /// Optional output directory override for `--scene` (`--scene-out <dir>`).
    pub scene_out: Option<PathBuf>,
    /// Persistent hot-reload watch session (`--watch`).
    pub watch: bool,
    /// Optional local Unix domain socket path for the `--watch` control channel
    /// (`--control <path>`). Opt-in local path only; never binds a network port.
    pub control_path: Option<PathBuf>,
    /// Optional capture timestamp (`--time-ms <ms>`): freezes presentation time at `<ms>`,
    /// or sets `start_ms` when combined with `--fixed-step-ms`.
    pub time_ms: Option<u64>,
    /// Optional per-frame fixed presentation step (`--fixed-step-ms <ms>`).
    pub fixed_step_ms: Option<u32>,
    /// Optional deterministic RNG seed for particles and procedural VFX (`--seed <n>`).
    pub seed: Option<u64>,
    /// Parsed and validated `--scene` launch plan, populated before Bevy startup.
    pub scene: Option<capture::SceneLaunchConfig>,
    /// `+cmd args...` console lines (`+set name Foo`, `+exec x`, `+connect host:port`).
    pub console_lines: Vec<String>,
    /// Resolved `fs_homepath` (default `~/.etgold`, or `+set fs_homepath`).
    pub home_path: PathBuf,
    /// Resolved `fs_game` (default `etmain`, or `+set fs_game`).
    pub fs_game: String,
}

impl LaunchArgs {
    pub fn has_automation_mode(&self) -> bool {
        self.screenshot_path.is_some()
            || self.screenshot_screen.is_some()
            || self.benchmark_frames.is_some()
            || self.benchmark_startup
            || self.scene.is_some()
            || self.watch
            || self.options_tab.is_some()
            || self.cam_pos_et.is_some()
            || self.cam_look_et.is_some()
    }

    pub fn launches_map_or_demo(&self) -> bool {
        self.map.is_some()
            || self.scene.is_some()
            || self.console_lines.iter().any(|line| {
                let Some((command, _)) = line.trim_start().split_once(' ') else {
                    return false;
                };
                ["map", "devmap", "connect", "demo", "democlip"]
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

pub fn parse_launch_args() -> LaunchArgs {
    parse_launch_args_from(std::env::args().skip(1))
}

/// The ET data directory to mount: `--et-dir`, then `+set fs_basepath` (`FS_Startup`), then
/// `ETGOLD_ET_DIR`. `None` falls back to the persisted `fs_basepath` / the first-launch wizard.
pub fn resolve_base_path(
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
pub fn parse_launch_args_from(argv: impl IntoIterator<Item = String>) -> LaunchArgs {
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
            "--benchmark-warmup" => {
                if let Some(v) = it.next()
                    && let Ok(frames) = v.parse::<u32>()
                {
                    args.benchmark_warmup = Some(frames);
                }
            }
            "--benchmark-startup" => {
                args.benchmark_startup = true;
            }
            "--benchmark-out" => {
                if let Some(p) = it.next() {
                    args.benchmark_out = Some(PathBuf::from(p));
                }
            }
            "--hardware-tier" => {
                if let Some(tier) = it.next() {
                    let trimmed = tier.trim();
                    if matches!(
                        trimmed.to_ascii_lowercase().as_str(),
                        "high"
                            | "mid"
                            | "low"
                            | "low-classic"
                            | "low_classic"
                            | "potato"
                            | "software"
                    ) {
                        args.hardware_tier = Some(trimmed.to_ascii_lowercase());
                        args.preset_explicit = true;
                    } else if args.early_action.is_none() {
                        args.early_action = Some(CliEarlyAction::InvalidArg(format!(
                            "--hardware-tier expects high|mid|low|low-classic|software (got '{tier}')"
                        )));
                    }
                } else if args.early_action.is_none() {
                    args.early_action = Some(CliEarlyAction::InvalidArg(
                        "--hardware-tier requires a tier name".to_owned(),
                    ));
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

pub fn resolve_initial_window_size(launch: &LaunchArgs, startup: &StartupCommands) -> (u32, u32) {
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
pub fn initial_present_mode(startup: &StartupCommands) -> PresentMode {
    crate::input::pacing::present_mode_for_swap_interval(
        startup
            .variable("r_swapInterval")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0),
    )
}

/// Default log filter layered on top of Bevy's defaults. `RUST_LOG` directives
/// are appended by `LogPlugin` and override these per target.
///
/// `bevy_core_pipeline::tonemapping` is capped at `error`: Classic (SDR) cameras deliberately
/// keep a non-default `ColorGrading` with `Tonemapping::None` because `q3_enhanced.wgsl` applies
/// it in-shader, so Bevy's "grading has no effect" warning is a false positive that would
/// otherwise land on the console overlay.
pub fn default_log_filter() -> String {
    format!("{DEFAULT_FILTER},wgpu=warn,naga=warn,bevy_core_pipeline::tonemapping=error")
}

pub fn cli_version_text() -> String {
    format!(
        "ETGold {} ({}-{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

pub fn cli_help_text() -> String {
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

pub fn resolve_scene_out_dir(
    scene_path: &Path,
    plan: &etgold_cgame::ScenePlan,
    cli_out: Option<&Path>,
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

pub fn apply_scene_plan_to_launch(launch: &mut LaunchArgs, plan: &etgold_cgame::ScenePlan) {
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
pub fn resolve_presentation_clock_config(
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

pub fn initial_startup_lines(launch: &LaunchArgs) -> Vec<String> {
    let mut lines = Vec::new();
    if launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.benchmark_startup
        || launch.timedemo.is_some()
        || launch.scene.is_some()
        || launch.watch
    {
        // Automated captures, watch sessions, and benchmarks must never wait on the crash
        // safe-mode prompt.
        lines.push("set com_ignorecrash 1".to_owned());
    }
    if launch.benchmark_frames.is_some() || launch.benchmark_startup {
        // Disable vsync by default during automated benchmarks so present rate is uncapped.
        lines.push("set r_swapInterval 0".to_owned());
    }
    if let Some(scene) = &launch.scene {
        for (name, value) in &scene.plan.cvars {
            lines.push(format!("set {name} {}", config::quote_arg(value)));
        }
    }
    lines.extend(launch.console_lines.iter().cloned());
    lines
}

/// Process-launch wall-clock anchor recorded at the start of `main()` for startup and map-load
/// benchmark telemetry.
#[derive(Resource, Debug, Clone, Copy)]
pub struct ProcessLaunchTiming {
    pub started_at: std::time::Instant,
    pub gpu_probe_ms: f64,
}

/// Cap on ECS `ComputeTaskPool` workers to avoid futex wakeup/park contention across
/// micro-systems every frame.
pub const MAX_COMPUTE_TASK_POOL_THREADS: usize = 4;
/// Cap on `AsyncComputeTaskPool` workers so high-core CPUs scale background map loads without
/// spawning dozens of idle threads.
pub const MAX_ASYNC_COMPUTE_TASK_POOL_THREADS: usize = 16;

/// Machine-sized thread counts for Bevy's task pools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskPoolSizing {
    pub io_threads: usize,
    pub async_compute_threads: usize,
    pub compute_threads: usize,
}

/// Computes bounded `IoTaskPool`, `AsyncComputeTaskPool`, and `ComputeTaskPool` thread counts for
/// a machine with `total_cores` logical CPUs.
///
/// Caps `ComputeTaskPool` at [`MAX_COMPUTE_TASK_POOL_THREADS`] for low-contention ECS scheduling
/// and sizes `AsyncComputeTaskPool` to `cores - compute - 1` (clamped to `2..=16` on multi-core
/// machines) so background map loads never stall ECS frames.
pub fn compute_task_pool_sizing(total_cores: usize) -> TaskPoolSizing {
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
pub fn build_task_pool_options(total_cores: usize) -> bevy::app::TaskPoolOptions {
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
#[path = "cli_tests.rs"]
mod tests;
