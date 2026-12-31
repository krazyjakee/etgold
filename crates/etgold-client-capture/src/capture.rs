//! Scripted screenshots and frame benchmarks driven by launch arguments.

use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, save_to_disk};
use bevy::window::PrimaryWindow;
use tracing::{info, warn};

use crate::bridge::net_loop::LiveFrame;
use crate::render::{self, FreeCamController, LoadedMapAssets};
use crate::screenshot::{
    BenchmarkRecorder, BenchmarkReportV2Extra, BenchmarkSummary, ScreenshotMeta, ScreenshotScreen,
    current_peak_rss_mib,
};
use crate::ui::menu_backdrop::BackdropLayer;
use crate::ui::vfs_assets::{UiVfsImages, VfsImageSlot};
use crate::ui::{CvarStore, JoinFlowState, UiOverlays, UiScreen};

use super::{LaunchArgs, ProcessLaunchTiming};

mod event_state;
mod sample_ui;
mod scene;
mod synthetic;
mod watch;
use sample_ui::{apply_screenshot_screen_system, measure_logo_layout};
pub use scene::SceneLaunchConfig;
pub use watch::WatchControlChannel;

/// Internal state machine for `--screenshot <path>` automated frame capture.
#[derive(Resource, Debug, Default)]
struct ScreenshotCaptureState {
    screen_configured: bool,
    frames_after_ready: u32,
    elapsed_after_ready: f64,
    /// Consecutive frames with no render pipelines left compiling.
    idle_frames: u32,
    /// True once pipelines settled and fixed-step presentation stepping started.
    deterministic_stepping_started: bool,
    /// Number of deterministic fixed-step frames rendered since pipelines became idle.
    deterministic_frames: u32,
    captured: bool,
    frames_after_capture: u32,
}

/// Internal state machine for `--benchmark-frames <N>` / `--benchmark-startup` measurement.
#[derive(Resource, Debug)]
struct BenchmarkState {
    recorder: BenchmarkRecorder,
    idle_frames: u32,
    ready: bool,
    first_frame_ms: Option<f64>,
    map_commit_ms: Option<f64>,
    pipelines_idle_ms: Option<f64>,
    total_to_ready_ms: Option<f64>,
}

/// Warmup frames skipped before recording `--benchmark-frames` frame times.
const BENCHMARK_WARMUP_FRAMES: u32 = 30;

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

pub fn configure(app: &mut App) {
    let launch = app.world().resource::<LaunchArgs>();
    let enable_bench_telemetry = launch.benchmark_frames.is_some() || launch.benchmark_startup;
    if let Some(telemetry) = app
        .world()
        .get_resource::<crate::input::FramePhaseTelemetry>()
    {
        telemetry.set_enabled(enable_bench_telemetry);
    }
    if let Some(workload) = app
        .world()
        .get_resource::<crate::diagnostics::RenderWorkloadStats>()
    {
        workload.set_enabled(enable_bench_telemetry);
    }
    let launch = app.world().resource::<LaunchArgs>();
    if !launch.has_automation_mode() {
        // Normal interactive play: skip registering the 11 capture/automation systems entirely.
        app.init_resource::<ScreenshotCaptureState>();
        app.init_resource::<synthetic::SyntheticSceneState>();
        app.init_resource::<event_state::LiveEventState>();
        app.insert_resource(PipelinesIdle::default());
        return;
    }
    let track_pipelines_idle = launch.screenshot_path.is_some()
        || launch.benchmark_frames.is_some()
        || launch.benchmark_startup
        || launch.scene.is_some()
        || launch.watch;
    let benchmark_frames = launch.benchmark_frames;
    let benchmark_startup = launch.benchmark_startup;
    let warmup_frames = launch.benchmark_warmup.unwrap_or(BENCHMARK_WARMUP_FRAMES);
    let scene_cfg = launch.scene.clone();
    let watch_mode = launch.watch;
    if enable_bench_telemetry {
        app.insert_resource(crate::input::pacing::FrameBenchmark);
    }
    if let Some(frames) = benchmark_frames {
        app.insert_resource(BenchmarkState {
            recorder: BenchmarkRecorder::new(frames, warmup_frames),
            idle_frames: 0,
            ready: false,
            first_frame_ms: None,
            map_commit_ms: None,
            pipelines_idle_ms: None,
            total_to_ready_ms: None,
        });
        // Per-render-pass GPU timestamps for the `Benchmark GPU passes` report line (Vulkan /
        // DX12 only; other backends record nothing). Benchmark runs only: the queries are not
        // free.
        app.add_plugins(bevy::render::diagnostic::RenderDiagnosticsPlugin);
    } else if benchmark_startup {
        app.insert_resource(BenchmarkState {
            recorder: BenchmarkRecorder::new(1, 0),
            idle_frames: 0,
            ready: false,
            first_frame_ms: None,
            map_commit_ms: None,
            pipelines_idle_ms: None,
            total_to_ready_ms: None,
        });
    }
    if let Some(scene_cfg) = scene_cfg {
        app.insert_resource(scene::SceneRunnerState::new(scene_cfg, watch_mode));
    }
    app.init_resource::<ScreenshotCaptureState>();
    app.init_resource::<synthetic::SyntheticSceneState>();
    app.init_resource::<event_state::LiveEventState>();
    app.add_systems(
        Update,
        (
            apply_screenshot_screen_system.after(crate::ui::debriefing::update_debriefing_system),
            suppress_world_screenshot_ui_system
                .after(crate::ui::join_flow::sync_join_flow_lifecycle_system)
                .after(apply_screenshot_screen_system),
            screenshot_capture_system
                .after(apply_screenshot_screen_system)
                .after(suppress_world_screenshot_ui_system),
            scene::scene_batch_system
                .after(apply_screenshot_screen_system)
                .after(suppress_world_screenshot_ui_system),
            watch::watch_control_and_poll_system.after(scene::scene_batch_system),
            synthetic::sync_scene_weather_system
                .after(scene::scene_batch_system)
                .after(watch::watch_control_and_poll_system)
                .before(crate::vfx::weather::update_atmosphere_system),
            benchmark_frames_system,
            apply_options_tab_system,
        ),
    );
    app.add_systems(Last, watch::watch_idle_pacing_system);
    app.add_systems(
        PostUpdate,
        (
            synthetic::inject_synthetic_scene_system
                .after(crate::bridge::net_loop::LiveFrameSet::Produce)
                .before(crate::render::weapons::record_fire_hands_system)
                .before(crate::bridge::net_loop::route_cgame_output_system)
                .before(crate::vfx::fragments::spawn_lost_hats_system)
                .before(crate::vfx::fragments::spawn_player_gibs_system)
                .before(crate::bridge::world::sync_live_entities_system)
                .before(crate::vfx::seed_deterministic_hanabi_effects_system),
            event_state::sync_scene_event_state_system
                .after(synthetic::inject_synthetic_scene_system)
                .before(crate::bridge::world::sync_live_entities_system),
            apply_launch_camera_system
                .after(crate::bridge::world::sync_live_camera_system)
                .after(crate::bridge::offline::offline_pmove_system)
                .before(render::fog::update_underwater_system)
                .before(TransformSystems::Propagate),
        ),
    );

    let pipelines_idle = PipelinesIdle::default();
    app.insert_resource(pipelines_idle.clone());
    if track_pipelines_idle && let Some(render_app) = app.get_sub_app_mut(bevy::render::RenderApp) {
        render_app.insert_resource(pipelines_idle).add_systems(
            bevy::render::Render,
            track_pipelines_idle_system.in_set(bevy::render::RenderSystems::Cleanup),
        );
    }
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

/// Keeps clean 3D world screenshots (`--screenshot` without `--screenshot-screen` and with
/// `cg_draw2D 0`) free of auto-opened Join Flow / Limbo modals and spectator 2D HUD overlays
/// when capturing from a live `etlded` server.
fn suppress_world_screenshot_ui_system(
    launch: Res<LaunchArgs>,
    loaded: Res<LoadedMapAssets>,
    screen: Res<State<UiScreen>>,
    cvars: Res<CvarStore>,
    mut overlays: ResMut<UiOverlays>,
    mut join_flow: ResMut<JoinFlowState>,
    mut ui_cameras: Query<&mut Camera, With<render::occlusion::UiOverlayCamera>>,
) {
    if (launch.screenshot_path.is_none() && launch.scene.is_none())
        || launch.screenshot_screen.is_some()
    {
        return;
    }
    if loaded.bsp.is_none() || *screen.get() != UiScreen::InGame {
        return;
    }
    if cvars.0.get_i32("cg_draw2D").unwrap_or(1) != 0 {
        if launch.scene.is_some() {
            for mut cam in &mut ui_cameras {
                if !cam.is_active {
                    cam.is_active = true;
                }
            }
        }
        return;
    }
    if join_flow.open {
        join_flow.close();
    }
    if overlays.show_join_flow {
        overlays.show_join_flow = false;
    }
    if overlays.show_limbo {
        overlays.show_limbo = false;
    }
    for mut cam in &mut ui_cameras {
        if cam.is_active {
            cam.is_active = false;
        }
    }
}

/// Holds the `--cam-pos` / `--cam-look` viewpoint of a scripted `--screenshot` /
/// `--benchmark-frames` run, or the active shot pose & FOV of a `--scene` batch run.
/// Runs in `PostUpdate` after `sync_live_camera_system` and `offline_pmove_system` (and before
/// fog/sky/transform propagation), only writing when the camera differs, so the requested pose
/// holds identically for both offline `--map` and live `--connect` / `+connect` captures.
fn apply_launch_camera_system(
    launch: Res<LaunchArgs>,
    scene_runner: Option<Res<scene::SceneRunnerState>>,
    mut cameras: Query<(&mut Transform, &mut Projection, &mut FreeCamController), With<Camera3d>>,
) {
    let (view, target_fov_rad) = if let Some(pose) = scene_runner
        .as_deref()
        .and_then(scene::SceneRunnerState::active_pose)
    {
        let fov_rad = pose.fov_deg.map_or_else(
            || render::freecam::DEFAULT_VIEWER_FOV_DEG.to_radians(),
            |fov| etgold_cgame::hor_plus_fov(fov, 4.0, 3.0).1.to_radians(),
        );
        (scene::scene_pose_transform(pose), Some(fov_rad))
    } else {
        if launch.screenshot_path.is_none() && launch.benchmark_frames.is_none() {
            return;
        }
        let Some(pos_et) = launch.cam_pos_et else {
            return;
        };
        (
            render::launch_view_transform(pos_et, launch.cam_look_et),
            None,
        )
    };
    if let Ok((mut tf, mut projection, mut ctrl)) = cameras.single_mut() {
        if *tf != view {
            *tf = view;
            ctrl.sync_angles_from_transform(&view);
        }
        if let Some(fov_rad) = target_fov_rad
            && let Projection::Perspective(perspective) = &*projection
            && (perspective.fov - fov_rad).abs() > 1e-6
            && let Projection::Perspective(perspective) = &mut *projection
        {
            perspective.fov = fov_rad;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn screenshot_capture_system(
    mut commands: Commands,
    launch: Res<LaunchArgs>,
    (time, mut clock): (Res<Time<Real>>, Option<ResMut<render::PresentationClock>>),
    loaded: Res<LoadedMapAssets>,
    live_frame: Option<Res<LiveFrame>>,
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

    // A `--connect` / `+connect` launch loads the server's map and streams live snapshots, so
    // wait for both the BSP and the first active live snapshot before counting settle frames.
    let connecting = launch
        .console_lines
        .iter()
        .any(|l| l.trim_start().to_ascii_lowercase().starts_with("connect "));
    let live_ready = !connecting || live_frame.as_deref().is_some_and(|f| f.active);
    let map_ready = ((launch.map.is_none() && !connecting) || loaded.bsp.is_some()) && live_ready;
    if !map_ready {
        if let Some(clock) = clock.as_deref_mut()
            && clock.is_fixed_step()
            && !clock.is_paused()
        {
            clock.set_paused(true);
        }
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
        let is_fixed_step = clock
            .as_deref()
            .is_some_and(render::PresentationClock::is_fixed_step);
        let ready = if is_fixed_step {
            if !state.deterministic_stepping_started {
                if state.idle_frames >= SCREENSHOT_IDLE_FRAMES {
                    if let Some(clock) = clock.as_deref_mut() {
                        clock.reset();
                        clock.set_paused(false);
                    }
                    state.deterministic_stepping_started = true;
                    state.deterministic_frames = 0;
                }
                false
            } else {
                state.deterministic_frames += 1;
                state.deterministic_frames >= min_frames && delay_met
            }
        } else {
            state.frames_after_ready >= min_frames
                && state.idle_frames >= SCREENSHOT_IDLE_FRAMES
                && delay_met
        };
        let max_frames = SCREENSHOT_MAX_FRAMES.max(min_frames.saturating_add(600));
        if ready || (delay_met && state.frames_after_ready >= max_frames) {
            if let Some(clock) = clock.as_deref_mut()
                && clock.is_fixed_step()
            {
                clock.set_paused(true);
            }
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

/// Suffix of the per-pass GPU time diagnostics recorded by Bevy's `RenderDiagnosticsPlugin`.
const GPU_PASS_DIAGNOSTIC_SUFFIX: &str = "/elapsed_gpu";
/// Most render passes listed in the `Benchmark GPU passes` report line.
const GPU_PASS_REPORT_LIMIT: usize = 12;

/// All recorded render pass GPU times `(pass_name, avg_ms)` in `store`, slowest first.
fn gpu_pass_entries(store: &bevy::diagnostic::DiagnosticsStore) -> Vec<(String, f64)> {
    let mut passes: Vec<(String, f64)> = store
        .iter()
        .filter_map(|diagnostic| {
            let name = diagnostic
                .path()
                .as_str()
                .strip_suffix(GPU_PASS_DIAGNOSTIC_SUFFIX)?;
            let average_ms = diagnostic.average().filter(|ms| ms.is_finite())?;
            Some((name.to_owned(), average_ms))
        })
        .collect();
    passes.sort_by(|a, b| b.1.total_cmp(&a.1));
    passes
}

/// `name=ms` averages of every recorded render pass GPU time in `store`, slowest first
/// (empty when the backend records no GPU timestamps).
fn gpu_pass_report(store: &bevy::diagnostic::DiagnosticsStore) -> String {
    gpu_pass_entries(store)
        .iter()
        .take(GPU_PASS_REPORT_LIMIT)
        .map(|(name, ms)| format!("{name}={ms:.3}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[allow(clippy::too_many_arguments)]
fn benchmark_frames_system(
    launch: Res<LaunchArgs>,
    launch_timing: Option<Res<ProcessLaunchTiming>>,
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    egw_state: Option<Res<render::egw_world::EgwWorldRenderState>>,
    hw_profile: Option<Res<crate::hardware_profile::HardwareProfileState>>,
    render_settings: Option<Res<render::RenderSettings>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    pipelines_idle: Res<PipelinesIdle>,
    bench: Option<ResMut<BenchmarkState>>,
    mut workload: Option<ResMut<crate::diagnostics::RenderWorkloadStats>>,
    mut phase_telemetry: Option<ResMut<crate::input::FramePhaseTelemetry>>,
    gpu_diagnostics: Option<Res<bevy::diagnostic::DiagnosticsStore>>,
    mut exit_writer: MessageWriter<AppExit>,
) {
    let Some(mut bench) = bench else {
        return;
    };
    if bench.recorder.is_finished() {
        return;
    }

    let elapsed_ms = launch_timing
        .as_deref()
        .map(|t| t.started_at.elapsed().as_secs_f64() * 1000.0);
    if bench.first_frame_ms.is_none() {
        bench.first_frame_ms = elapsed_ms;
    }

    // `--benchmark-startup`: exit once the first interactive menu frame has been reached.
    if launch.benchmark_startup && launch.benchmark_frames.is_none() {
        let delta_ms = time.delta_secs_f64() * 1000.0;
        let summary = BenchmarkSummary::from_frame_times_ms(&[delta_ms.max(0.001)]);
        let preset = render_settings
            .as_deref()
            .map_or_else(|| launch.preset.cvar_value(), |s| s.preset.cvar_value());
        let extra = build_benchmark_v2_extra(
            &launch,
            launch_timing.as_deref(),
            &bench,
            hw_profile.as_deref(),
            render_settings.as_deref(),
            &windows,
            workload.as_deref(),
            phase_telemetry.as_deref(),
            gpu_diagnostics.as_deref(),
            elapsed_ms,
        );
        info!(
            first_frame_ms = format_args!("{:.1}", bench.first_frame_ms.unwrap_or(0.0)),
            gpu_probe_ms = format_args!("{:.1}", launch_timing.map_or(0.0, |t| t.gpu_probe_ms)),
            rss_peak_mib = format_args!("{:.1}", extra.process_rss_peak_mib.unwrap_or(0.0)),
            "Startup benchmark complete"
        );
        if let Some(out_path) = &launch.benchmark_out {
            if let Err(err) = summary.write_json_v2(out_path, preset, None, None, &extra) {
                warn!(path = %out_path.display(), %err, "Failed to write startup benchmark JSON");
            } else {
                info!(path = %out_path.display(), "Startup benchmark JSON written");
            }
        }
        let _ = bench.recorder.record_frame(delta_ms.max(0.001));
        exit_writer.write(AppExit::Success);
        return;
    }

    let needs_map = launch.launches_map_or_demo();
    if needs_map {
        if loaded.bsp.is_none() {
            return;
        }
        if loaded.egw.is_some() && egw_state.as_deref().is_none_or(|s| s.manifest.is_none()) {
            return;
        }
        if bench.map_commit_ms.is_none() {
            bench.map_commit_ms = elapsed_ms;
        }
    }
    let start_without_warmup = !bench.ready && launch.benchmark_warmup == Some(0);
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
        bench.total_to_ready_ms = elapsed_ms;
        bench.pipelines_idle_ms = match (elapsed_ms, bench.map_commit_ms) {
            (Some(now), Some(commit)) => Some((now - commit).max(0.0)),
            (Some(now), None) => Some(now),
            _ => None,
        };
    }

    // Last records phase timings after this system runs. Discard the same
    // warmup frames as the FPS recorder, including any pipeline setup stalls.
    if bench.recorder.finishes_warmup_this_frame() || start_without_warmup {
        if let Some(workload) = workload.as_deref_mut() {
            workload.reset_peak();
        }
        if let Some(pt) = phase_telemetry.as_deref_mut() {
            pt.reset_window();
        }
        if start_without_warmup {
            return;
        }
    }

    let delta_ms = time.delta_secs_f64() * 1000.0;
    if let Some(summary) = bench.recorder.record_frame(delta_ms) {
        let preset = render_settings
            .as_deref()
            .map_or_else(|| launch.preset.cvar_value(), |s| s.preset.cvar_value());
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
            p1_low_fps = format_args!("{:.1}", summary.p1_low_fps),
            mean_fps = format_args!("{:.1}", summary.mean_fps),
            min_fps = format_args!("{:.1}", summary.min_fps),
            p50_ms = format_args!("{:.2}", summary.p50_ms),
            p95_ms = format_args!("{:.2}", summary.p95_ms),
            p99_ms = format_args!("{:.2}", summary.p99_ms),
            map_commit_ms = format_args!("{:.1}", bench.map_commit_ms.unwrap_or(0.0)),
            pipelines_idle_ms = format_args!("{:.1}", bench.pipelines_idle_ms.unwrap_or(0.0)),
            "Benchmark complete"
        );
        // GPU time per render pass (fill-rate / shader cost, which frame times under a software
        // present path or a CPU-bound scene cannot show), slowest first.
        if let Some(store) = gpu_diagnostics.as_deref() {
            let passes = gpu_pass_report(store);
            if !passes.is_empty() {
                info!(preset, passes = %passes, "Benchmark GPU passes");
            }
        }
        // Draw workload: CPU-culled mesh draws per view kind and queued phase commands.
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
        if let Some(pt) = phase_telemetry.as_deref() {
            let s = pt.summary();
            info!(
                preset,
                samples = s.samples,
                total_ms = format_args!("{:.2}", s.total_ms),
                main_ms = format_args!("{:.2}", s.main_ms),
                pre_ms = format_args!("{:.2}", s.pre_ms),
                update_ms = format_args!("{:.2}", s.update_ms),
                post_ms = format_args!("{:.2}", s.post_ms),
                p_pre_xf = format_args!("{:.2}", s.post_pre_xform_ms),
                p_xf_vis = format_args!("{:.2}", s.post_xform_vis_ms),
                p_post_vis = format_args!("{:.2}", s.post_after_vis_ms),
                gap_ms = format_args!("{:.2}", s.gap_ms),
                render_total_ms = format_args!("{:.2}", s.render_total_ms),
                r_prep_assets_ms = format_args!("{:.2}", s.render_prep_assets_ms),
                r_queue_ms = format_args!("{:.2}", s.render_queue_ms),
                r_prepare_gpu_ms = format_args!("{:.2}", s.render_prepare_gpu_ms),
                r_prep_res_ms = format_args!("{:.2}", s.render_prep_res_ms),
                r_prep_bg_ms = format_args!("{:.2}", s.render_prep_bg_ms),
                r_draw_present_ms = format_args!("{:.2}", s.render_draw_present_ms),
                c3d_pre = format_args!("{:.2}", s.render_c3d_prepass_ms),
                c3d_main = format_args!("{:.2}", s.render_c3d_main_ms),
                c3d_post = format_args!("{:.2}", s.render_c3d_post_ms),
                rg_ren = format_args!("{:.2}", s.render_rg_render_ms),
                rg_sub = format_args!("{:.2}", s.render_rg_submit_ms),
                present = format_args!("{:.2}", s.render_present_ms),
                r_cleanup_ms = format_args!("{:.2}", s.render_cleanup_ms),
                max_total_ms = format_args!("{:.1}", s.max_total_ms),
                max_gap_ms = format_args!("{:.1}", s.max_gap_ms),
                max_render_ms = format_args!("{:.1}", s.max_render_ms),
                "Benchmark phase breakdown"
            );
        }
        if let Some(out_path) = &launch.benchmark_out {
            let extra = build_benchmark_v2_extra(
                &launch,
                launch_timing.as_deref(),
                &bench,
                hw_profile.as_deref(),
                render_settings.as_deref(),
                &windows,
                workload.as_deref(),
                phase_telemetry.as_deref(),
                gpu_diagnostics.as_deref(),
                bench.total_to_ready_ms,
            );
            if let Err(err) = summary.write_json_v2(out_path, preset, map, demo, &extra) {
                warn!(path = %out_path.display(), %err, "Failed to write benchmark JSON");
            } else {
                info!(path = %out_path.display(), "Benchmark JSON written");
            }
        }
        exit_writer.write(AppExit::Success);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_benchmark_v2_extra(
    launch: &LaunchArgs,
    launch_timing: Option<&ProcessLaunchTiming>,
    bench: &BenchmarkState,
    hw_profile: Option<&crate::hardware_profile::HardwareProfileState>,
    render_settings: Option<&render::RenderSettings>,
    windows: &Query<&Window, With<PrimaryWindow>>,
    workload: Option<&crate::diagnostics::RenderWorkloadStats>,
    phase_telemetry: Option<&crate::input::FramePhaseTelemetry>,
    gpu_diagnostics: Option<&bevy::diagnostic::DiagnosticsStore>,
    total_to_ready_ms: Option<f64>,
) -> BenchmarkReportV2Extra {
    let window_size = windows
        .single()
        .ok()
        .map(|w| (w.physical_width(), w.physical_height()));
    let (adapter, backend, device_type, cpu_threads, system_ram_mib, effective_tier) =
        match hw_profile {
            Some(hp) => (
                (!hp.snapshot.gpu.name.is_empty()).then(|| hp.snapshot.gpu.name.clone()),
                (!hp.snapshot.gpu.backend.is_empty()).then(|| hp.snapshot.gpu.backend.clone()),
                Some(hp.snapshot.gpu.device_type.label().to_owned()),
                hp.snapshot.host.cpu_threads,
                hp.snapshot.host.system_memory_mib,
                Some(hp.recommendation.tier.label().to_owned()),
            ),
            None => (
                None,
                None,
                None,
                std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
                None,
                None,
            ),
        };
    BenchmarkReportV2Extra {
        adapter,
        backend,
        device_type,
        cpu_threads,
        system_ram_mib,
        effective_tier,
        tier_override: launch.hardware_tier.clone(),
        window_size,
        render_scale: render_settings.map(|s| s.render_scale),
        exec_to_gpu_probe_ms: launch_timing.map(|t| t.gpu_probe_ms),
        exec_to_first_frame_ms: bench.first_frame_ms,
        exec_to_map_commit_ms: bench.map_commit_ms,
        pipelines_idle_ms: bench.pipelines_idle_ms,
        total_to_ready_ms,
        cpu_phases: phase_telemetry.map(|pt| pt.summary()),
        workload: workload.map(|w| (w.last, w.peak)),
        gpu_passes_ms: gpu_diagnostics.map_or_else(Vec::new, gpu_pass_entries),
        process_rss_peak_mib: current_peak_rss_mib(),
    }
}
