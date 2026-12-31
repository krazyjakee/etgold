//! Frame pacing: the decoupled render cap (`r_maxfps`, `com_maxfpsUnfocused`,
//! `com_maxfpsMinimized`, Visual Lab VRR), `r_swapInterval` present mode and the `com_speeds`
//! timing readout. `com_maxfps` only sets the fixed simulation / usercmd tick
//! ([`tick_interval_msec`]).
//!
//! Wait after handing the frame to the render thread (or after presentation without pipelining).
//! The next frame's [`Time<Real>`] is pinned to the release instant (via
//! [`TimeUpdateStrategy::ManualInstant`]) so input is sampled right after wake-up, like ET:Legacy
//! `Com_Frame`. With VSync at or below the cap the swapchain paces alone. While a demo video is
//! captured the capture owns the clock; the limiter only naps through its held-back steps.

mod display;
mod telemetry;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bevy::ecs::schedule::ScheduleLabel;
use bevy::ecs::system::SystemParam;
use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::render::pipelined_rendering::RenderExtractApp;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::time::{TimeSystems, TimeUpdateStrategy};
use bevy::window::{
    Monitor, OnMonitor, PresentMode, PrimaryMonitor, PrimaryWindow, WindowOccluded,
};

use self::display::{
    MonitorSnapshot, VisualLabVrrParams, active_monitor_refresh_millihertz, vrr_target_fps,
};
use crate::demo_play::{DemoPlayback, VideoCapture};
use crate::diagnostics::RenderWorkloadStats;
use crate::render::MapLoadState;
use crate::render::pipeline_warmup::PipelineWarmupState;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// Bevy 0.20 copies the requested queue depth when it first extracts the window.
/// Request two Metal drawables at creation so the compositor can queue one frame.
pub const DEFAULT_FRAME_LATENCY: Option<std::num::NonZeroU32> = if cfg!(target_os = "macos") {
    std::num::NonZeroU32::new(1)
} else {
    None
};

pub use self::telemetry::{FramePhaseSummary, FramePhaseTelemetry};

/// Default render cap. Allow VRR headroom and fall back to 60 FPS without monitor metadata.
pub(crate) const AUTO_FPS: i32 = -2;
const FALLBACK_FPS: u64 = 60;
/// Explicitly match the monitor without VRR headroom or a fallback cap.
pub(crate) const MATCH_MONITOR: i32 = -1;

/// Disable automatic pacing during frame benchmarks without changing the archived preference.
#[derive(Resource)]
pub struct FrameBenchmark;

/// `com_maxfpsMinimized -1`: 10 fps while minimized.
const DEFAULT_MINIMIZED_MSEC: u32 = 100;
/// Background ceiling for automatic and unlimited rendering with `com_maxfpsUnfocused -1`.
const DEFAULT_UNFOCUSED_RENDER_FPS: u64 = 60;
/// Sleep until this close to the target, then spin for sub-millisecond accuracy.
const SPIN_MARGIN: Duration = Duration::from_micros(250);

/// Fixed simulation / `usercmd` tick interval in milliseconds for `com_maxfps` (`1000 /
/// com_maxfps`, at least `1 ms`).
///
/// Decoupled from the render loop: `com_maxfps 125` produces exact `8 ms` physics/usercmd steps
/// (`com_maxfps 333` -> `3 ms`, `com_maxfps 0` -> `1 ms`) whatever the render rate.
#[must_use]
pub fn tick_interval_msec(com_maxfps: i32) -> u32 {
    if com_maxfps > 0 {
        (1000 / com_maxfps.clamp(1, 1000) as u32).max(1)
    } else {
        1
    }
}

/// Target render frame interval in microseconds (`0` = uncapped / paced only by VSync).
///
/// Uses `r_maxfps` when focused, `com_maxfpsUnfocused` when unfocused and
/// `com_maxfpsMinimized` when minimized/occluded. With VSync and a display refreshing at or
/// slower than the cap, returns `0` so the swapchain paces without a competing CPU sleep.
///
/// Auto and Match monitor follow the active display, leaving pacing to VSync when enabled.
/// Auto falls back to 60 FPS without a usable refresh rate. Auto and Unlimited both allow
/// [`vrr_target_fps`] to pace below refresh even under VSync to avoid queue back-pressure.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn render_target_interval_us(
    r_maxfps: i32,
    maxfps_unfocused: i32,
    maxfps_minimized: i32,
    focused: bool,
    minimized: bool,
    present_mode: PresentMode,
    refresh_millihertz: Option<u32>,
    vrr_enabled: bool,
) -> u64 {
    let us_for_fps = |fps: i32| 1_000_000u64 / u64::from(fps.clamp(1, 2000) as u32);
    let refresh_millihertz = refresh_millihertz.filter(|&mhz| mhz >= 1000);
    let r_maxfps_us = match r_maxfps {
        // Keep fractional rates (e.g. 59.94 Hz) and round the wait up to avoid overshooting.
        AUTO_FPS | MATCH_MONITOR if is_vsync(present_mode) => 0,
        AUTO_FPS if refresh_millihertz.is_none() => 1_000_000u64.div_ceil(FALLBACK_FPS),
        AUTO_FPS | MATCH_MONITOR => {
            refresh_millihertz.map_or(0, |mhz| 1_000_000_000u64.div_ceil(u64::from(mhz)))
        }
        fps if fps > 0 => us_for_fps(fps),
        _ => 0,
    };
    let mut vrr_paced = false;
    let mut target_us = if minimized {
        match maxfps_minimized {
            v if v < 0 => {
                let interval = u64::from(DEFAULT_MINIMIZED_MSEC) * 1000;
                if r_maxfps == AUTO_FPS {
                    interval.max(r_maxfps_us)
                } else {
                    interval
                }
            }
            v if v > 0 => us_for_fps(v),
            _ => r_maxfps_us,
        }
    } else if !focused {
        match maxfps_unfocused {
            v if v < 0 && r_maxfps > 1 => us_for_fps(r_maxfps / 2),
            v if v < 0 && r_maxfps == AUTO_FPS && !is_vsync(present_mode) => {
                r_maxfps_us.max(1_000_000u64.div_ceil(DEFAULT_UNFOCUSED_RENDER_FPS))
            }
            v if v < 0 => 1_000_000 / DEFAULT_UNFOCUSED_RENDER_FPS,
            v if v > 0 => us_for_fps(v),
            _ => r_maxfps_us,
        }
    } else if let (Some(vrr_fps), _) = vrr_target_fps(refresh_millihertz, r_maxfps, vrr_enabled) {
        vrr_paced = true;
        1_000_000u64 / u64::from(vrr_fps)
    } else {
        r_maxfps_us
    };

    if !vrr_paced
        && target_us > 0
        && let Some(mhz) = refresh_millihertz
        && is_vsync(present_mode)
    {
        let refresh_period_us = 1_000_000_000 / u64::from(mhz);
        if refresh_period_us >= target_us {
            target_us = 0;
        }
    }
    target_us
}

/// Lowest front-end render cap applied by [`front_end_interval_us`] (frames per second).
const FRONT_END_MIN_FPS: u32 = 60;
/// Highest front-end render cap applied by [`front_end_interval_us`] (frames per second).
const FRONT_END_MAX_FPS: u32 = 240;

/// Render interval (microseconds) for the idle front end (setup wizard, main menu, server
/// browser) when neither `r_maxfps` nor VSync paces the frame: the display refresh rate, clamped
/// to [`FRONT_END_MIN_FPS`]`..=`[`FRONT_END_MAX_FPS`] (`60` fps when the refresh rate is unknown).
///
/// Unlimited (`r_maxfps 0` + `r_swapInterval 0`) otherwise redraws a static menu thousands of
/// times a second, which heat-soaks low-power laptops before a map is even loaded.
#[must_use]
pub fn front_end_interval_us(refresh_millihertz: Option<u32>) -> u64 {
    let fps = refresh_millihertz
        .filter(|&mhz| mhz > 0)
        .map_or(FRONT_END_MIN_FPS, |mhz| mhz.div_ceil(1000))
        .clamp(FRONT_END_MIN_FPS, FRONT_END_MAX_FPS);
    1_000_000 / u64::from(fps)
}

/// Whether `mode` waits for vertical blank.
fn is_vsync(mode: PresentMode) -> bool {
    matches!(
        mode,
        PresentMode::Fifo | PresentMode::FifoRelaxed | PresentMode::AutoVsync
    )
}

/// Maps `r_swapInterval` onto a present mode: `0` no vsync, `1` vsync, `-1` adaptive.
#[must_use]
pub fn present_mode_for_swap_interval(swap_interval: i32) -> PresentMode {
    match swap_interval {
        0 => PresentMode::AutoNoVsync,
        v if v < 0 => PresentMode::AutoVsync,
        _ => PresentMode::Fifo,
    }
}

/// `com_speeds` totals over the current one-second window.
#[derive(Debug, Clone, Copy, Default)]
struct SpeedsWindow {
    frames: u32,
    work_ms: f32,
    wait_ms: f32,
    min_msec: u32,
    max_msec: u32,
}

/// Frame pacing state kept by the main world.
#[derive(Resource, Debug, Default)]
pub struct FramePacer {
    /// Active display rate used by the limiter, shown in Display settings.
    pub(crate) refresh_millihertz: Option<u32>,
    /// Current software interval. Zero when uncapped or paced by the swapchain alone.
    target_us: u64,
    /// Whether the primary window is occluded / minimized.
    minimized: bool,
    speeds: SpeedsWindow,
    speeds_last_print_ms: u64,
}

impl FramePacer {
    /// Show a separate FPS value only when the software cap adds information to the Hz label.
    pub(crate) fn auto_cap_fps(&self) -> Option<u32> {
        if self.target_us == 0 {
            return None;
        }
        let fps = (1_000_000.0 / self.target_us as f64).round() as u32;
        let hz = display::refresh_hz_from_millihertz(self.refresh_millihertz);
        (hz == 0 || fps < hz).then_some(fps)
    }
}

/// Request handed off in `Last` to pace the next input poll after render extraction.
#[derive(Debug, Clone, Copy)]
enum RenderPaceRequest {
    /// Video capture owns `TimeUpdateStrategy`; nap through its backpressure stall only.
    VideoStall(Duration),
    /// Wait until `frame_start + target_us` (`0` = uncapped, no sleep and native `Time<Real>`).
    Pace {
        origin: Instant,
        frame_start: Instant,
        target_us: u64,
        spin_margin: Duration,
    },
}

impl RenderPaceRequest {
    /// Sleeps through a video stall, or waits for the paced frame boundary and measures it.
    fn run(self) -> Option<RenderPaceResult> {
        match self {
            Self::VideoStall(stall) => {
                if !stall.is_zero() {
                    std::thread::sleep(stall);
                }
                None
            }
            Self::Pace {
                origin,
                frame_start,
                target_us,
                spin_margin,
            } => Some(run_pace_wait(origin, frame_start, target_us, spin_margin)),
        }
    }
}

/// Measurement produced after extraction and consumed in the next frame's `First`
/// before [`TimeSystems`].
#[derive(Debug, Clone, Copy)]
struct RenderPaceResult {
    release: Instant,
    release_ms: u64,
    frame_msec: u32,
    min_msec: u32,
    work_ms: f32,
    wait_ms: f32,
    paced: bool,
}

#[derive(Debug, Default)]
struct RenderPaceState {
    request: Option<RenderPaceRequest>,
    result: Option<RenderPaceResult>,
}

/// Pacing request / result shared between the main world and the pacing sub-app.
#[derive(Resource, Clone, Default)]
struct RenderPaceBridge(Arc<Mutex<RenderPaceState>>);

/// Locks `mutex`, recovering the data if another thread panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Milliseconds from `earlier` to `later` (`0` if `later` is earlier).
fn ms_between(earlier: Instant, later: Instant) -> f32 {
    later.saturating_duration_since(earlier).as_secs_f32() * 1000.0
}

/// Registers frame pacing systems.
pub struct FramePacingPlugin;

impl Plugin for FramePacingPlugin {
    fn build(&self, app: &mut App) {
        // The limiter owns every cap, unfocused and minimized included (`com_maxfpsUnfocused`,
        // `com_maxfpsMinimized`). Bevy's default `WinitSettings::game()` would also drop an
        // unfocused window to a 60 Hz low-power reactive loop, which ignores those cvars and
        // beats against VSync.
        let telemetry = FramePhaseTelemetry::default();
        telemetry::add_phase_mark_systems(app, &telemetry);
        app.insert_resource(bevy::winit::WinitSettings::continuous())
            .init_resource::<FramePacer>()
            .insert_resource(telemetry)
            .add_systems(PostUpdate, display::apply_swap_interval_system);

        let bridge = RenderPaceBridge::default();
        if let Some(extract) = app.get_sub_app_mut(RenderExtractApp) {
            // Bevy runs this sub-app on the main thread *after* sending the extracted
            // world to the renderer and before winit polls events. Sleeping here lets
            // rendering overlap the wait without holding up freshly sampled input.
            let schedule = *extract.update_schedule.get_or_insert_with(|| Last.intern());
            extract
                .insert_resource(bridge.clone())
                .add_systems(schedule, render_frame_limiter_system);
        } else if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(bridge.clone()).add_systems(
                Render,
                render_frame_limiter_system.in_set(RenderSystems::PostCleanup),
            );
        } else {
            app.add_systems(Last, frame_limiter_system);
            return;
        }
        app.insert_resource(bridge)
            .add_systems(First, apply_render_pace_system.before(TimeSystems))
            .add_systems(Last, prepare_render_pace_system);
    }
}

fn cvar_i32(cvars: Option<&CvarStore>, name: &str, default: i32) -> i32 {
    cvars.and_then(|c| c.0.get_i32(name)).unwrap_or(default)
}

/// Runs the sub-millisecond render sleep/spin loop (no-op when `target_us == 0`) and returns
/// timing measurements.
fn run_pace_wait(
    origin: Instant,
    frame_start: Instant,
    target_us: u64,
    spin_margin: Duration,
) -> RenderPaceResult {
    let work_start = Instant::now();

    // A slow frame already spent its budget. Never add a full interval after GPU backpressure
    // or carry missed deadlines forward into a burst of catch-up frames.
    if target_us > 0 {
        let target = frame_start + Duration::from_micros(target_us);
        loop {
            let now = Instant::now();
            if now >= target {
                break;
            }
            let remaining = target.saturating_duration_since(now);
            if remaining > spin_margin {
                std::thread::sleep(remaining - spin_margin);
            } else {
                std::hint::spin_loop();
                std::thread::yield_now();
            }
        }
    }

    let release = Instant::now();
    let elapsed = release.saturating_duration_since(frame_start);
    RenderPaceResult {
        release,
        release_ms: release.saturating_duration_since(origin).as_millis() as u64,
        frame_msec: elapsed.as_millis().min(u128::from(u32::MAX)) as u32,
        min_msec: (target_us / 1000) as u32,
        work_ms: ms_between(frame_start, work_start),
        wait_ms: ms_between(work_start, release),
        paced: target_us > 0,
    }
}

/// Everything read to compute the current frame's [`RenderPaceRequest`].
#[derive(SystemParam)]
struct PaceInputs<'w, 's> {
    real_time: Res<'w, Time<Real>>,
    cvars: Option<Res<'w, CvarStore>>,
    vrr: VisualLabVrrParams<'w>,
    screen: Option<Res<'w, State<UiScreen>>>,
    map_load: Option<Res<'w, MapLoadState>>,
    warmup: Option<Res<'w, PipelineWarmupState>>,
    benchmark: Option<Res<'w, FrameBenchmark>>,
    demo: Option<Res<'w, DemoPlayback>>,
    video: Option<Res<'w, VideoCapture>>,
    windows: Query<'w, 's, (&'static Window, Option<&'static OnMonitor>), With<PrimaryWindow>>,
    monitors: Query<'w, 's, (Entity, &'static Monitor, Has<PrimaryMonitor>)>,
    monitor_buf: Local<'s, Vec<MonitorSnapshot>>,
    occluded: MessageReader<'w, 's, WindowOccluded>,
}

impl PaceInputs<'_, '_> {
    /// Computes the pacing request for the current frame without sleeping.
    fn request(&mut self, pacer: &mut FramePacer) -> Option<RenderPaceRequest> {
        for ev in self.occluded.read() {
            pacer.minimized = ev.occluded;
        }
        if let Some(video) = self.video.as_deref().filter(|v| v.recording()) {
            pacer.target_us = 0;
            return Some(RenderPaceRequest::VideoStall(video.stall()));
        }
        let origin = self.real_time.first_update()?;
        let primary = self.windows.single().ok();
        let (focused, zero_size) = primary.map_or((true, false), |(w, _)| {
            (
                w.focused,
                w.physical_width() == 0 || w.physical_height() == 0,
            )
        });
        let present_mode = primary.map_or(PresentMode::AutoNoVsync, |(w, _)| w.present_mode);
        let refresh_millihertz =
            active_monitor_refresh_millihertz(primary, &self.monitors, &mut self.monitor_buf);
        pacer.refresh_millihertz = refresh_millihertz.filter(|&mhz| mhz >= 1000);
        let cvars = self.cvars.as_deref();
        let r_maxfps = cvar_i32(cvars, "r_maxfps", AUTO_FPS);
        let minimized = pacer.minimized || zero_size;
        let map_loading = self
            .map_load
            .as_deref()
            .is_some_and(MapLoadState::is_loading)
            || self
                .warmup
                .as_deref()
                .is_some_and(|w| w.is_map_warmup_pending(None));
        let benchmarking =
            self.benchmark.is_some() || self.demo.as_deref().is_some_and(|d| d.timedemo.is_some());
        // Staged uploads and visible-scene warmup advance per frame. Deferred Metal proxies
        // run at gameplay FPS once the visible scene settles. Keep explicit and background caps.
        let bypass = focused
            && !minimized
            && ((map_loading && matches!(r_maxfps, AUTO_FPS | MATCH_MONITOR))
                || (benchmarking && r_maxfps == AUTO_FPS));
        let target_us = if bypass {
            0
        } else {
            render_target_interval_us(
                r_maxfps,
                cvar_i32(cvars, "com_maxfpsUnfocused", -1),
                cvar_i32(cvars, "com_maxfpsMinimized", -1),
                focused,
                minimized,
                present_mode,
                refresh_millihertz,
                self.vrr.effective_vrr(),
            )
        };
        let in_game = self
            .screen
            .as_deref()
            .is_none_or(|s| *s.get() == UiScreen::InGame);
        // Idle front-end screens never need more than the display refresh rate.
        let front_end_screen = self.screen.as_deref().is_some_and(|s| {
            matches!(
                *s.get(),
                UiScreen::FirstLaunchWizard | UiScreen::MainMenu | UiScreen::ServerBrowser
            )
        });
        let idle_front_end = front_end_screen && !map_loading && !bypass;
        let target_us = if target_us == 0 && idle_front_end && !is_vsync(present_mode) {
            front_end_interval_us(refresh_millihertz)
        } else if idle_front_end && r_maxfps == AUTO_FPS && focused && !minimized && target_us > 0 {
            target_us.max(1_000_000u64.div_ceil(u64::from(FRONT_END_MAX_FPS)))
        } else {
            target_us
        };
        pacer.target_us = target_us;
        // Avoid busy-spinning on <=4-thread CPUs where Main, Render, and Audio threads compete
        // for the same 2 physical cores.
        let allow_spin = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            > 4;
        let spin_margin = if allow_spin && focused && !pacer.minimized && !zero_size && in_game {
            SPIN_MARGIN
        } else {
            Duration::ZERO
        };
        Some(RenderPaceRequest::Pace {
            origin,
            frame_start: origin + self.real_time.elapsed(),
            target_us,
            spin_margin,
        })
    }
}

/// What a finished [`RenderPaceResult`] updates: the clock and the `com_speeds` readout.
#[derive(SystemParam)]
struct PaceRecorder<'w> {
    cvars: Option<Res<'w, CvarStore>>,
    strategy: ResMut<'w, TimeUpdateStrategy>,
    console: Option<ResMut<'w, ConsoleState>>,
    workload: Option<Res<'w, RenderWorkloadStats>>,
}

impl PaceRecorder<'_> {
    /// Applies a finished [`RenderPaceResult`] to [`TimeUpdateStrategy`] and `com_speeds`.
    fn record(
        &mut self,
        res: RenderPaceResult,
        pacer: &mut FramePacer,
        mut telemetry: Option<&mut FramePhaseTelemetry>,
    ) {
        if res.paced {
            *self.strategy = TimeUpdateStrategy::ManualInstant(res.release);
        } else if matches!(*self.strategy, TimeUpdateStrategy::ManualInstant(_)) {
            // Uncapped decoupled rendering uses Bevy's native sub-microsecond clock directly.
            *self.strategy = TimeUpdateStrategy::Automatic;
        }

        // `com_speeds`: once a second, summarize frame msec and time split.
        let speeds_on = cvar_i32(self.cvars.as_deref(), "com_speeds", 0) != 0;
        if !speeds_on {
            return;
        }
        if let Some(t) = telemetry.as_deref()
            && !t.is_enabled()
        {
            t.set_enabled(true);
        }
        if let Some(w) = self.workload.as_deref() {
            w.set_enabled(true);
        }
        let true_frame_msec = telemetry
            .as_deref()
            .filter(|t| t.last_total_ms > 0.0)
            .map_or(res.frame_msec, |t| t.last_total_ms.round() as u32);
        let acc = &mut pacer.speeds;
        acc.frames += 1;
        acc.work_ms += res.work_ms;
        acc.wait_ms += res.wait_ms;
        acc.min_msec = if acc.frames == 1 {
            true_frame_msec
        } else {
            acc.min_msec.min(true_frame_msec)
        };
        acc.max_msec = acc.max_msec.max(true_frame_msec);

        // Log individual hitches (>25 ms) with exact Main/Gap/Render breakdown (rate-limited).
        if let Some(t) = telemetry.as_deref_mut()
            && t.last_total_ms >= 25.0
            && t.last_hitch_log_at.is_none_or(|prev| {
                res.release.saturating_duration_since(prev) >= Duration::from_millis(250)
            })
        {
            t.last_hitch_log_at = Some(res.release);
            let r = t.last_render;
            let w = self.workload.as_deref().map(|s| s.last).unwrap_or_default();
            warn!(
                total_ms = format_args!("{:.1}", t.last_total_ms),
                main_ms = format_args!("{:.1}", t.last_main_ms),
                pre_ms = format_args!("{:.1}", t.last_pre_ms),
                upd_ms = format_args!("{:.1}", t.last_update_ms),
                post_ms = format_args!("{:.1}", t.last_post_ms),
                gap_ms = format_args!("{:.1}", t.last_gap_ms),
                render_ms = format_args!("{:.1}", r.total_ms),
                r_prep_assets = format_args!("{:.1}", r.prep_assets_ms),
                r_queue = format_args!("{:.1}", r.queue_sort_ms),
                r_prep_gpu = format_args!("{:.1}", r.prepare_gpu_ms),
                r_draw_present = format_args!("{:.1}", r.draw_present_ms),
                r_clean = format_args!("{:.1}", r.cleanup_ms),
                meshes = w.main_view_meshes,
                shadows = w.shadow_meshes,
                draws = w.phase_draw_commands,
                "Frame hitch"
            );
        }

        let elapsed = res.release_ms.saturating_sub(pacer.speeds_last_print_ms);
        if elapsed < 1000 {
            return;
        }
        if let Some(console) = self.console.as_deref_mut() {
            let SpeedsWindow {
                frames,
                work_ms,
                wait_ms,
                min_msec: min,
                max_msec: max,
            } = pacer.speeds;
            let mut line = format!(
                "frames:{frames} fps:{:.1} msec min:{min} max:{max} work:{:.2} wait:{:.2} cap:{}",
                frames as f32 * 1000.0 / elapsed as f32,
                work_ms / frames as f32,
                wait_ms / frames as f32,
                res.min_msec,
            );
            if let Some(t) = telemetry.as_deref() {
                let s = t.summary();
                line.push_str(&format!(
                    " | main:{:.1}(p:{:.1} u:{:.1} po:{:.1}) gap:{:.1} \
                     rend:{:.1}(pa:{:.1} q:{:.1} pg:{:.1} dp:{:.1} c:{:.1})",
                    s.main_ms,
                    s.pre_ms,
                    s.update_ms,
                    s.post_ms,
                    s.gap_ms,
                    s.render_total_ms,
                    s.render_prep_assets_ms,
                    s.render_queue_ms,
                    s.render_prepare_gpu_ms,
                    s.render_draw_present_ms,
                    s.render_cleanup_ms,
                ));
            }
            console.push_line(line);
        }
        if let Some(t) = telemetry {
            t.reset_window();
        }
        pacer.speeds = SpeedsWindow::default();
        pacer.speeds_last_print_ms = res.release_ms;
    }
}

/// `First` (before [`TimeSystems`]): pins this frame's [`Time<Real>`] to the instant
/// released by [`render_frame_limiter_system`] after the previous frame was extracted.
fn apply_render_pace_system(
    bridge: Res<RenderPaceBridge>,
    mut pacer: ResMut<FramePacer>,
    mut telemetry: Option<ResMut<FramePhaseTelemetry>>,
    mut recorder: PaceRecorder,
) {
    let result = lock(&bridge.0).result.take();
    if let Some(res) = result {
        recorder.record(res, &mut pacer, telemetry.as_deref_mut());
    }
}

/// `Last`: records this frame's pacing parameters without blocking extraction or rendering.
fn prepare_render_pace_system(
    mut inputs: PaceInputs,
    mut pacer: ResMut<FramePacer>,
    telemetry: Option<ResMut<FramePhaseTelemetry>>,
    bridge: Res<RenderPaceBridge>,
) {
    if let Some(mut t) = telemetry {
        t.finish_main_frame(Instant::now());
    }
    let request = inputs.request(&mut pacer);
    let mut state = lock(&bridge.0);
    state.request = request;
    if matches!(request, Some(RenderPaceRequest::VideoStall(_))) {
        state.result = None;
    }
}

/// Wait before the next input poll, after handing off the current frame.
fn render_frame_limiter_system(bridge: Res<RenderPaceBridge>) {
    let request = lock(&bridge.0).request.take();
    if let Some(res) = request.and_then(RenderPaceRequest::run) {
        lock(&bridge.0).result = Some(res);
    }
}

/// `Last` fallback for headless apps: sleeps / spins until the next frame boundary
/// and pins the next frame's [`Time<Real>`] to the release instant.
fn frame_limiter_system(
    mut inputs: PaceInputs,
    mut pacer: ResMut<FramePacer>,
    mut telemetry: Option<ResMut<FramePhaseTelemetry>>,
    mut recorder: PaceRecorder,
) {
    if let Some(t) = telemetry.as_deref_mut() {
        t.finish_main_frame(Instant::now());
    }
    if let Some(res) = inputs.request(&mut pacer).and_then(RenderPaceRequest::run) {
        recorder.record(res, &mut pacer, telemetry.as_deref_mut());
    }
}
