//! Frame pacing: `com_maxfps` / `com_maxfpsUnfocused` / `com_maxfpsMinimized` (ET `Com_Frame`),
//! `r_swapInterval` present mode and a `com_speeds` timing readout.
//!
//! The limiter waits on whole-millisecond boundaries of the same clock that feeds
//! [`Time<Real>`] (via [`TimeUpdateStrategy::ManualInstant`]), so every frame lasts an integer
//! number of msec exactly like the C client: `com_maxfps 125` gives 8 msec frames (usercmd
//! `serverTime` deltas of 8), `com_maxfps 333` gives 3 msec frames. `com_maxfps 0` keeps ET's
//! 1 msec floor, so a frame never lasts 0 msec.
//!
//! With VSync (`r_swapInterval 1` / `-1`) at or below the cap, the swapchain already paces
//! frames and the CPU wait is skipped (see [`limiter_msec`]). While a demo video is captured the
//! capture owns the clock; the limiter only naps through its held-back steps.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::time::{TimeSystems, TimeUpdateStrategy};
use bevy::window::{Monitor, PresentMode, PrimaryWindow, WindowOccluded};

use crate::demo_play::VideoCapture;
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// `com_maxfpsMinimized -1`: 10 fps while minimized.
const DEFAULT_MINIMIZED_MSEC: u32 = 100;
/// Sleep until this close to the target, then spin for sub-millisecond accuracy.
const SPIN_MARGIN: Duration = Duration::from_micros(250);

/// Fixed simulation / `usercmd` tick interval in milliseconds for `com_maxfps` (`1000 / com_maxfps`,
/// at least `1 ms`).
///
/// Decoupled from the render loop: `com_maxfps 125` produces exact `8 ms` physics/usercmd steps
/// (`com_maxfps 333` -> `3 ms`, `com_maxfps 0` -> `1 ms`) regardless of whether rendering runs at
/// 60, 144, 240, or 500 FPS.
#[must_use]
pub fn tick_interval_msec(com_maxfps: i32) -> u32 {
    if com_maxfps > 0 {
        (1000 / com_maxfps.clamp(1, 1000) as u32).max(1)
    } else {
        1
    }
}

/// Default unfocused render cap (60 FPS) when `r_maxfps` is `0` (unlimited) and
/// `com_maxfpsUnfocused` is `-1` (auto), so an unfocused window doesn't spin the GPU flat out.
const DEFAULT_UNFOCUSED_RENDER_FPS: u64 = 60;

/// Target render frame interval in microseconds (`0` = uncapped / paced only by VSync).
///
/// Uses `r_maxfps` for the render loop (decoupled from `com_maxfps` physics/usercmd ticks),
/// `com_maxfpsUnfocused` when unfocused, and `com_maxfpsMinimized` when minimized/occluded.
/// When VSync is enabled and the fastest monitor refreshes at or slower than the target cap,
/// returns `0` so the swapchain paces directly without a competing CPU sleep.
#[must_use]
pub fn render_target_interval_us(
    r_maxfps: i32,
    maxfps_unfocused: i32,
    maxfps_minimized: i32,
    focused: bool,
    minimized: bool,
    present_mode: PresentMode,
    refresh_millihertz: Option<u32>,
) -> u64 {
    let us_for_fps = |fps: i32| 1_000_000u64 / u64::from(fps.clamp(1, 2000) as u32);
    let mut target_us = if minimized {
        match maxfps_minimized {
            v if v < 0 => u64::from(DEFAULT_MINIMIZED_MSEC) * 1000,
            v if v > 0 => us_for_fps(v),
            _ => {
                if r_maxfps > 0 {
                    us_for_fps(r_maxfps)
                } else {
                    0
                }
            }
        }
    } else if !focused {
        match maxfps_unfocused {
            v if v < 0 => {
                if r_maxfps > 1 {
                    us_for_fps(r_maxfps / 2)
                } else {
                    1_000_000 / DEFAULT_UNFOCUSED_RENDER_FPS
                }
            }
            v if v > 0 => us_for_fps(v),
            _ => {
                if r_maxfps > 0 {
                    us_for_fps(r_maxfps)
                } else {
                    0
                }
            }
        }
    } else if r_maxfps > 0 {
        us_for_fps(r_maxfps)
    } else {
        0
    };

    if target_us > 0
        && let Some(mhz) = refresh_millihertz.filter(|&m| m > 0)
        && is_vsync(present_mode)
    {
        let refresh_period_us = 1_000_000_000 / u64::from(mhz);
        if refresh_period_us >= target_us {
            target_us = 0;
        }
    }
    target_us
}

/// Minimum frame msec for the current window state (`Com_Frame` `minMsec`), at least `1`.
///
/// `maxfps <= 0` is uncapped up to ET's 1 msec floor (`minMsec = 1`), so usercmd `serverTime`
/// deltas are never 0. `unfocused` / `minimized` caps follow ET:Legacy: `-1` is the default
/// (half `com_maxfps` unfocused, 10 fps minimized), `0` falls back to `com_maxfps`.
#[must_use]
pub fn min_frame_msec(
    maxfps: i32,
    maxfps_unfocused: i32,
    maxfps_minimized: i32,
    focused: bool,
    minimized: bool,
) -> u32 {
    let per_fps = |fps: i32| 1000 / fps.clamp(1, 1000) as u32;
    if minimized {
        match maxfps_minimized {
            v if v < 0 => return DEFAULT_MINIMIZED_MSEC,
            v if v > 0 => return per_fps(v),
            _ => {}
        }
    }
    if !focused {
        match maxfps_unfocused {
            v if v < 0 && maxfps / 2 > 0 => return per_fps(maxfps / 2),
            v if v > 0 => return per_fps(v),
            _ => {}
        }
    }
    if maxfps > 0 { per_fps(maxfps) } else { 1 }
}

/// Whether `mode` waits for vertical blank.
fn is_vsync(mode: PresentMode) -> bool {
    matches!(
        mode,
        PresentMode::Fifo | PresentMode::FifoRelaxed | PresentMode::AutoVsync
    )
}

/// The limiter's frame msec once VSync is taken into account.
///
/// When the swapchain already waits for vblank and the fastest display refreshes at or below
/// the `min_msec` cap, a CPU sleep on top only fights the present wait (missed refreshes, extra
/// input-to-photon latency), so the limiter keeps just the 1 msec floor. Without a known
/// refresh rate the cap is kept.
#[must_use]
pub fn limiter_msec(
    min_msec: u32,
    present_mode: PresentMode,
    refresh_millihertz: Option<u32>,
) -> u32 {
    let min_msec = min_msec.max(1);
    match refresh_millihertz.filter(|&mhz| mhz > 0) {
        Some(mhz) if is_vsync(present_mode) => {
            let refresh_period_us = 1_000_000_000 / u64::from(mhz);
            if refresh_period_us >= u64::from(min_msec) * 1000 {
                1
            } else {
                min_msec
            }
        }
        _ => min_msec,
    }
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

/// Integer-millisecond frame limiter state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameLimiter {
    last_release_ms: Option<u64>,
}

impl FrameLimiter {
    /// A limiter whose current frame started at `frame_start_ms`.
    #[must_use]
    pub fn starting_at(frame_start_ms: u64) -> Self {
        Self {
            last_release_ms: Some(frame_start_ms),
        }
    }

    /// The msec timestamp the next frame may start at, or `None` when it may start now.
    #[must_use]
    pub fn target_ms(&self, min_msec: u32) -> Option<u64> {
        (min_msec > 0)
            .then_some(self.last_release_ms)
            .flatten()
            .map(|last| last + u64::from(min_msec))
    }

    /// Records a frame start at `now_ms`, returning its msec (`com_frameTime - lastTime`).
    pub fn release(&mut self, now_ms: u64) -> u32 {
        let msec = self
            .last_release_ms
            .map_or(0, |last| now_ms.saturating_sub(last));
        self.last_release_ms = Some(now_ms);
        u32::try_from(msec).unwrap_or(u32::MAX)
    }
}

/// Frame timing readout (`com_speeds`), also for the dev tools.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameTimings {
    /// Integer msec of the last frame.
    pub frame_msec: u32,
    /// Current minimum frame msec (at least `1`; `1` when VSync paces the frames).
    pub min_msec: u32,
    /// Milliseconds of work in the last frame (before the limiter).
    pub work_ms: f32,
    /// Milliseconds the limiter slept / spun in the last frame.
    pub wait_ms: f32,
    /// Smoothed frames per second.
    pub fps: f32,
}

/// Frame limiter resource.
#[derive(Resource, Debug, Default)]
pub struct FramePacer {
    limiter: FrameLimiter,
    /// Latest timings.
    pub timings: FrameTimings,
    /// Whether the primary window is occluded / minimized.
    pub minimized: bool,
    speeds_accum: (u32, f32, f32, u32, u32),
    speeds_last_print_ms: u64,
}

/// Request handed from Main `Last` to `RenderApp` `PostCleanup` so the sleep/spin runs *after*
/// the swapchain frame is submitted and presented (zero artificial sleep between simulation and
/// rendering, and fresh OS inputs right after wake-up, matching ET:Legacy `Com_Frame`).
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

/// Measurement produced by `RenderApp` `PostCleanup` and consumed in the next frame's `First`
/// before [`TimeSystems`].
#[derive(Debug, Clone, Copy)]
struct RenderPaceResult {
    release: Instant,
    release_ms: u64,
    frame_msec: u32,
    frame_secs: f32,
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

#[derive(Resource, Clone, Default)]
struct RenderPaceBridge(Arc<Mutex<RenderPaceState>>);

/// Registers frame pacing systems.
pub struct FramePacingPlugin;

impl Plugin for FramePacingPlugin {
    fn build(&self, app: &mut App) {
        // The limiter owns every cap, unfocused and minimized included (`com_maxfpsUnfocused`,
        // `com_maxfpsMinimized`). Bevy's default `WinitSettings::game()` would also drop an
        // unfocused window to a 60 Hz low-power reactive loop, which ignores those cvars and
        // beats against VSync.
        app.insert_resource(bevy::winit::WinitSettings::continuous())
            .init_resource::<FramePacer>()
            .add_systems(PostUpdate, apply_swap_interval_system);

        let pipelined =
            app.is_plugin_added::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>();
        if !pipelined && let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            let bridge = RenderPaceBridge::default();
            render_app.insert_resource(bridge.clone()).add_systems(
                Render,
                render_frame_limiter_system.in_set(RenderSystems::PostCleanup),
            );
            app.insert_resource(bridge)
                .add_systems(First, apply_render_pace_system.before(TimeSystems))
                .add_systems(Last, prepare_render_pace_system);
        } else {
            // Pipelined apps (where `RenderApp` runs concurrently on a background thread) and
            // headless apps without a render sub-app pace directly in `Last` so simulation and
            // rendering overlap without racing on `TimeUpdateStrategy::ManualInstant`.
            app.add_systems(Last, frame_limiter_system);
        }
    }
}

/// Applies `r_swapInterval` to the primary window's present mode.
fn apply_swap_interval_system(
    cvars: Option<Res<CvarStore>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut synced: Local<bool>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if *synced && !cvars.is_changed() {
        return;
    }
    let Ok(mut window) = windows.single_mut() else {
        return;
    };
    let swap_interval = cvars.0.get_i32("r_swapInterval").unwrap_or(0);
    let mode = present_mode_for_swap_interval(swap_interval);
    if !std::mem::replace(&mut *synced, true) {
        // The window is created with its startup present mode (`main.rs`); one line here
        // makes a startup reconfigure visible in the log.
        info!(
            present_mode = ?window.present_mode,
            swap_interval, "Window present mode at startup"
        );
    }
    if window.present_mode != mode {
        info!(from = ?window.present_mode, to = ?mode, swap_interval, "Changing present mode");
        window.present_mode = mode;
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
    let ms_since = |instant: Instant| instant.saturating_duration_since(origin).as_millis() as u64;
    let work_start = Instant::now();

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
    let release_ms = ms_since(release);
    let elapsed = release.saturating_duration_since(frame_start);
    let frame_secs = elapsed.as_secs_f32();
    let frame_msec = elapsed.as_millis().min(u128::from(u32::MAX)) as u32;
    let work_ms = work_start
        .saturating_duration_since(frame_start)
        .as_secs_f32()
        * 1000.0;
    let wait_ms = release.saturating_duration_since(work_start).as_secs_f32() * 1000.0;

    RenderPaceResult {
        release,
        release_ms,
        frame_msec,
        frame_secs,
        min_msec: (target_us / 1000) as u32,
        work_ms,
        wait_ms,
        paced: target_us > 0,
    }
}

/// Applies a finished [`RenderPaceResult`] to [`TimeUpdateStrategy`], [`FramePacer`] and
/// `com_speeds`.
fn record_pace_result(
    res: RenderPaceResult,
    cvars: Option<&CvarStore>,
    strategy: &mut TimeUpdateStrategy,
    pacer: &mut FramePacer,
    console: Option<&mut ConsoleState>,
) {
    pacer.limiter = FrameLimiter::starting_at(res.release_ms);
    if res.paced {
        *strategy = TimeUpdateStrategy::ManualInstant(res.release);
    } else if matches!(*strategy, TimeUpdateStrategy::ManualInstant(_)) {
        // Uncapped decoupled rendering uses Bevy's native sub-microsecond clock directly.
        *strategy = TimeUpdateStrategy::Automatic;
    }

    let fps = if res.frame_secs > 1e-6 {
        1.0 / res.frame_secs
    } else {
        pacer.timings.fps
    };
    pacer.timings = FrameTimings {
        frame_msec: res.frame_msec,
        min_msec: res.min_msec,
        work_ms: res.work_ms,
        wait_ms: res.wait_ms,
        fps: pacer.timings.fps * 0.9 + fps * 0.1,
    };

    // `com_speeds`: once a second, summarize frame msec and time split.
    if cvar_i32(cvars, "com_speeds", 0) != 0 {
        let acc = &mut pacer.speeds_accum;
        acc.0 += 1;
        acc.1 += res.work_ms;
        acc.2 += res.wait_ms;
        acc.3 = if acc.0 == 1 {
            res.frame_msec
        } else {
            acc.3.min(res.frame_msec)
        };
        acc.4 = acc.4.max(res.frame_msec);
        if res.release_ms.saturating_sub(pacer.speeds_last_print_ms) >= 1000 {
            let (frames, work, wait, min, max) = pacer.speeds_accum;
            let elapsed = res
                .release_ms
                .saturating_sub(pacer.speeds_last_print_ms)
                .max(1);
            if let Some(console) = console {
                console.push_line(format!(
                    "frames:{frames} fps:{:.1} msec min:{min} max:{max} work:{:.2} wait:{:.2} cap:{}",
                    frames as f32 * 1000.0 / elapsed as f32,
                    work / frames as f32,
                    wait / frames as f32,
                    res.min_msec,
                ));
            }
            pacer.speeds_accum = Default::default();
            pacer.speeds_last_print_ms = res.release_ms;
        }
    }
}

/// Computes the pacing request for the current frame without sleeping.
fn build_pace_request(
    real_time: &Time<Real>,
    cvars: Option<&CvarStore>,
    screen: Option<&State<UiScreen>>,
    video: Option<&VideoCapture>,
    windows: &Query<'_, '_, &Window, With<PrimaryWindow>>,
    monitors: &Query<'_, '_, &Monitor>,
    pacer: &FramePacer,
) -> Option<RenderPaceRequest> {
    if let Some(video) = video.filter(|v| v.recording()) {
        return Some(RenderPaceRequest::VideoStall(video.stall()));
    }
    let origin = real_time.first_update()?;
    let (focused, zero_size) = windows.single().map_or((true, false), |w| {
        (
            w.focused,
            w.physical_width() == 0 || w.physical_height() == 0,
        )
    });
    let present_mode = windows
        .single()
        .map_or(PresentMode::AutoNoVsync, |w| w.present_mode);
    let refresh_millihertz = monitors
        .iter()
        .filter_map(|m| m.refresh_rate_millihertz)
        .max();
    let target_us = render_target_interval_us(
        cvar_i32(cvars, "r_maxfps", 0),
        cvar_i32(cvars, "com_maxfpsUnfocused", -1),
        cvar_i32(cvars, "com_maxfpsMinimized", -1),
        focused,
        pacer.minimized || zero_size,
        present_mode,
        refresh_millihertz,
    );
    let in_game = screen.is_none_or(|s| *s.get() == UiScreen::InGame);
    let spin_margin = if focused && !pacer.minimized && !zero_size && in_game {
        SPIN_MARGIN
    } else {
        Duration::ZERO
    };
    let frame_start = origin + real_time.elapsed();
    Some(RenderPaceRequest::Pace {
        origin,
        frame_start,
        target_us,
        spin_margin,
    })
}

/// `First` (before [`TimeSystems`]): pins this frame's [`Time<Real>`] to the whole-msec instant
/// released by [`render_frame_limiter_system`] right after the previous frame presented.
fn apply_render_pace_system(
    bridge: Res<RenderPaceBridge>,
    cvars: Option<Res<CvarStore>>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut pacer: ResMut<FramePacer>,
    mut console: Option<ResMut<ConsoleState>>,
) {
    let result = bridge
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .result
        .take();
    if let Some(res) = result {
        record_pace_result(
            res,
            cvars.as_deref(),
            &mut strategy,
            &mut pacer,
            console.as_deref_mut(),
        );
    }
}

/// `Last`: records this frame's pacing parameters without blocking extraction or rendering.
#[allow(clippy::too_many_arguments)]
fn prepare_render_pace_system(
    real_time: Res<Time<Real>>,
    cvars: Option<Res<CvarStore>>,
    screen: Option<Res<State<UiScreen>>>,
    video: Option<Res<VideoCapture>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    monitors: Query<&Monitor>,
    mut occluded: MessageReader<WindowOccluded>,
    mut pacer: ResMut<FramePacer>,
    bridge: Res<RenderPaceBridge>,
) {
    for ev in occluded.read() {
        pacer.minimized = ev.occluded;
    }
    let request = build_pace_request(
        &real_time,
        cvars.as_deref(),
        screen.as_deref(),
        video.as_deref(),
        &windows,
        &monitors,
        &pacer,
    );
    let mut state = bridge
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.request = request;
    if matches!(request, Some(RenderPaceRequest::VideoStall(_))) {
        state.result = None;
    }
}

/// `Render` (`RenderSystems::PostCleanup`): sleeps/spins until the next whole-msec frame boundary
/// *after* the current frame has been submitted and presented, right before `winit` polls fresh
/// input for the next frame.
fn render_frame_limiter_system(bridge: Res<RenderPaceBridge>) {
    let request = bridge
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .request
        .take();
    let Some(request) = request else {
        return;
    };
    match request {
        RenderPaceRequest::VideoStall(stall) => {
            if !stall.is_zero() {
                std::thread::sleep(stall);
            }
        }
        RenderPaceRequest::Pace {
            origin,
            frame_start,
            target_us,
            spin_margin,
        } => {
            let res = run_pace_wait(origin, frame_start, target_us, spin_margin);
            bridge
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .result = Some(res);
        }
    }
}

/// `Last` fallback for headless apps without [`RenderApp`]: sleeps / spins until the next
/// whole-msec frame boundary and pins the next frame's [`Time<Real>`] to the release instant.
#[allow(clippy::too_many_arguments)]
fn frame_limiter_system(
    real_time: Res<Time<Real>>,
    cvars: Option<Res<CvarStore>>,
    screen: Option<Res<State<UiScreen>>>,
    video: Option<Res<VideoCapture>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    monitors: Query<&Monitor>,
    mut occluded: MessageReader<WindowOccluded>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut pacer: ResMut<FramePacer>,
    mut console: Option<ResMut<ConsoleState>>,
) {
    for ev in occluded.read() {
        pacer.minimized = ev.occluded;
    }
    let Some(request) = build_pace_request(
        &real_time,
        cvars.as_deref(),
        screen.as_deref(),
        video.as_deref(),
        &windows,
        &monitors,
        &pacer,
    ) else {
        return;
    };
    match request {
        RenderPaceRequest::VideoStall(stall) => {
            if !stall.is_zero() {
                std::thread::sleep(stall);
            }
        }
        RenderPaceRequest::Pace {
            origin,
            frame_start,
            target_us,
            spin_margin,
        } => {
            let res = run_pace_wait(origin, frame_start, target_us, spin_margin);
            record_pace_result(
                res,
                cvars.as_deref(),
                &mut strategy,
                &mut pacer,
                console.as_deref_mut(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maxfps_gives_integer_msec_caps() {
        assert_eq!(min_frame_msec(125, -1, -1, true, false), 8);
        assert_eq!(min_frame_msec(333, -1, -1, true, false), 3);
        assert_eq!(min_frame_msec(76, -1, -1, true, false), 13);
        // Uncapped keeps ET's 1 msec floor (`minMsec = 1`): never 0 msec usercmd deltas.
        assert_eq!(min_frame_msec(0, -1, -1, true, false), 1);
        assert_eq!(min_frame_msec(-5, -1, -1, true, false), 1);
        // Unfocused: default half of com_maxfps, explicit cap, or 0 = same as focused.
        assert_eq!(min_frame_msec(125, -1, -1, false, false), 16);
        assert_eq!(min_frame_msec(125, 30, -1, false, false), 33);
        assert_eq!(min_frame_msec(125, 0, -1, false, false), 8);
        assert_eq!(min_frame_msec(0, -1, -1, false, false), 1);
        assert_eq!(min_frame_msec(0, 0, 0, false, true), 1);
        // Minimized wins over unfocused.
        assert_eq!(min_frame_msec(125, 30, -1, false, true), 100);
        assert_eq!(min_frame_msec(125, 30, 5, false, true), 200);
        assert_eq!(min_frame_msec(125, 30, 0, false, true), 33);
    }

    /// Simulates the limiter on a microsecond clock with varying work per frame.
    fn simulate(min_msec: u32, work_us: &[u64]) -> Vec<u32> {
        let mut limiter = FrameLimiter::default();
        // Releases land just after a msec boundary, as in the real limiter.
        let mut now_us = 1_234_037u64;
        limiter.release(now_us / 1000);
        let mut out = Vec::new();
        for &work in work_us {
            now_us += work;
            if let Some(target) = limiter.target_ms(min_msec)
                && now_us / 1000 < target
            {
                // Spin until the clock reaches the target msec (+ a little wake-up jitter).
                now_us = target * 1000 + 37;
            }
            out.push(limiter.release(now_us / 1000));
        }
        out
    }

    #[test]
    fn maxfps_125_and_333_hold_exact_frame_msec() {
        let work: Vec<u64> = (0..500).map(|i| 300 + (i * 997) % 2600).collect();
        assert!(simulate(8, &work).iter().all(|&m| m == 8));
        let fast: Vec<u64> = (0..500).map(|i| 100 + (i * 331) % 2400).collect();
        assert!(simulate(3, &fast).iter().all(|&m| m == 3));
        // Uncapped: frames are as long as the work (truncated to whole msec).
        assert_eq!(simulate(0, &[2_000, 2_000]), vec![2, 2]);
        // A slow frame overruns the cap; the next one is measured from its real start.
        assert_eq!(simulate(8, &[9_500, 1_000]), vec![9, 8]);
    }

    #[test]
    fn usercmd_server_time_deltas_follow_frame_msec() {
        // `InputState::advance_frame_time` on the limiter's msec clock yields 8 ms deltas.
        let mut state = crate::input::InputState::default();
        let mut limiter = FrameLimiter::default();
        let mut now_ms = 50_000u64;
        limiter.release(now_ms);
        state.advance_frame_time(now_ms);
        let mut last = state.server_time_ms;
        for _ in 0..125 {
            now_ms = limiter.target_ms(8).unwrap();
            limiter.release(now_ms);
            state.advance_frame_time(now_ms);
            assert_eq!(state.server_time_ms - last, 8);
            last = state.server_time_ms;
        }
    }

    #[test]
    fn vsync_at_or_below_the_cap_skips_the_cpu_wait() {
        let hz60 = Some(60_000);
        let hz144 = Some(144_000);
        // VSync at 60 Hz already holds frames below com_maxfps 125 / 60: only the 1 msec floor.
        assert_eq!(limiter_msec(8, PresentMode::Fifo, hz60), 1);
        assert_eq!(limiter_msec(16, PresentMode::Fifo, hz60), 1);
        assert_eq!(limiter_msec(16, PresentMode::AutoVsync, Some(59_940)), 1);
        assert_eq!(limiter_msec(16, PresentMode::FifoRelaxed, hz60), 1);
        // A faster display than the cap still needs the limiter.
        assert_eq!(limiter_msec(8, PresentMode::Fifo, hz144), 8);
        assert_eq!(limiter_msec(33, PresentMode::Fifo, hz60), 33);
        // No VSync, or an unknown refresh rate: the cap stays.
        assert_eq!(limiter_msec(8, PresentMode::AutoNoVsync, hz60), 8);
        assert_eq!(limiter_msec(8, PresentMode::Immediate, hz60), 8);
        assert_eq!(limiter_msec(8, PresentMode::Fifo, None), 8);
        assert_eq!(limiter_msec(8, PresentMode::Fifo, Some(0)), 8);
        // Never 0 msec.
        assert_eq!(limiter_msec(0, PresentMode::AutoNoVsync, None), 1);
        assert_eq!(limiter_msec(0, PresentMode::Fifo, hz60), 1);

        // Simulated 60 Hz VSync (16.67 ms frames) with com_maxfps 60: the limiter never waits
        // against the swapchain and every frame lasts 16-17 msec.
        let cap = limiter_msec(
            min_frame_msec(60, -1, -1, true, false),
            PresentMode::Fifo,
            hz60,
        );
        let mut limiter = FrameLimiter::default();
        let mut now_us = 5_000_000u64;
        limiter.release(now_us / 1000);
        for _ in 0..120 {
            now_us += 16_667;
            let target = limiter.target_ms(cap).unwrap();
            assert!(now_us / 1000 >= target, "no CPU wait under VSync");
            let msec = limiter.release(now_us / 1000);
            assert!((16..=17).contains(&msec));
        }
    }

    #[test]
    fn limiter_owns_unfocused_pacing() {
        // Without this an unfocused window runs Bevy's 60 Hz low-power loop whatever
        // `com_maxfpsUnfocused` says (measured: every unfocused benchmark sat at 16.7 ms).
        use bevy::winit::{UpdateMode, WinitSettings};
        let mut app = App::new();
        app.add_plugins(FramePacingPlugin);
        let settings = app.world().resource::<WinitSettings>();
        assert_eq!(settings.focused_mode, UpdateMode::Continuous);
        assert_eq!(settings.unfocused_mode, UpdateMode::Continuous);
    }

    #[test]
    fn swap_interval_maps_to_present_mode() {
        assert_eq!(present_mode_for_swap_interval(0), PresentMode::AutoNoVsync);
        assert_eq!(present_mode_for_swap_interval(1), PresentMode::Fifo);
        assert_eq!(present_mode_for_swap_interval(2), PresentMode::Fifo);
        assert_eq!(present_mode_for_swap_interval(-1), PresentMode::AutoVsync);
    }

    #[test]
    fn decoupled_render_pacing_and_tick_interval() {
        assert_eq!(tick_interval_msec(125), 8);
        assert_eq!(tick_interval_msec(333), 3);
        assert_eq!(tick_interval_msec(0), 1);

        // Focused uncapped (`r_maxfps 0`): 0 us target (no CPU sleep / no 1 ms quantization).
        assert_eq!(
            render_target_interval_us(0, -1, -1, true, false, PresentMode::AutoNoVsync, None),
            0
        );
        // Focused capped at 240 FPS: exact microsecond interval (~4166 us).
        assert_eq!(
            render_target_interval_us(240, -1, -1, true, false, PresentMode::AutoNoVsync, None),
            4_166
        );
        // VSync at 60 Hz skips CPU sleep when `r_maxfps 144` is faster than refresh.
        assert_eq!(
            render_target_interval_us(144, -1, -1, true, false, PresentMode::Fifo, Some(60_000)),
            0
        );
        // Unfocused with `r_maxfps 0` and `com_maxfpsUnfocused -1` defaults to 60 FPS; `0` stays uncapped.
        assert_eq!(
            render_target_interval_us(0, -1, -1, false, false, PresentMode::AutoNoVsync, None),
            16_666
        );
        assert_eq!(
            render_target_interval_us(0, 0, -1, false, false, PresentMode::AutoNoVsync, None),
            0
        );
        // Minimized defaults to 10 FPS (100_000 us).
        assert_eq!(
            render_target_interval_us(0, -1, -1, false, true, PresentMode::AutoNoVsync, None),
            100_000
        );
    }
}
