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

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bevy::ecs::system::SystemParam;
use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy::time::{TimeSystems, TimeUpdateStrategy};
use bevy::window::{
    Monitor, MonitorSelection, OnMonitor, PresentMode, PrimaryMonitor, PrimaryWindow,
    VideoModeSelection, WindowMode, WindowOccluded, WindowPosition,
};

use crate::demo_play::VideoCapture;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets, VrrBypassReason,
    VrrTelemetry,
};
use crate::ui::{ConsoleState, CvarStore, UiScreen};

/// `com_maxfpsMinimized -1`: 10 fps while minimized.
const DEFAULT_MINIMIZED_MSEC: u32 = 100;
/// Sleep until this close to the target, then spin for sub-millisecond accuracy.
const SPIN_MARGIN: Duration = Duration::from_micros(250);
/// Headroom below the active monitor's refresh rate (Hz) to stay inside the VRR window
/// without hitting VSync queue back-pressure (`#374`).
const VRR_HEADROOM_HZ: u32 = 3;
/// Displays at or below this refresh rate bypass the automatic VRR cap (`#374`).
const VRR_MIN_REFRESH_HZ: u32 = 60;
/// Lower clamp on the computed VRR target FPS (`#374`).
const VRR_MIN_TARGET_FPS: u32 = 57;
/// Upper clamp on the computed VRR target FPS (`#374`).
const VRR_MAX_TARGET_FPS: u32 = 1000;

/// Rounds monitor refresh rate from millihertz to whole Hz (`0` when missing or zero).
#[must_use]
pub fn refresh_hz_from_millihertz(refresh_millihertz: Option<u32>) -> u32 {
    refresh_millihertz
        .filter(|&mhz| mhz > 0)
        .map_or(0, |mhz| mhz.saturating_add(500) / 1000)
}

/// Computes the automatic VRR low-latency render FPS ceiling (`refresh_hz - 3`) and bypass
/// reason (`#374`).
///
/// - When `!vrr_enabled`: returns `(None, VrrBypassReason::Disabled)`.
/// - When `r_maxfps > 0`: returns `(None, VrrBypassReason::ExplicitMaxFps)` so the user's
///   explicit render cap takes precedence.
/// - When monitor refresh metadata is missing or zero: returns
///   `(None, VrrBypassReason::NoMonitorMetadata)`.
/// - When the active display refreshes at `<= 60 Hz`: returns
///   `(None, VrrBypassReason::LowRefreshRate)`.
/// - Otherwise returns `(Some((refresh_hz - 3).clamp(57, 1000)), VrrBypassReason::Disabled)`.
#[must_use]
pub fn vrr_target_fps(
    refresh_millihertz: Option<u32>,
    r_maxfps: i32,
    vrr_enabled: bool,
) -> (Option<u32>, VrrBypassReason) {
    if !vrr_enabled {
        return (None, VrrBypassReason::Disabled);
    }
    if r_maxfps > 0 {
        return (None, VrrBypassReason::ExplicitMaxFps);
    }
    let Some(mhz) = refresh_millihertz.filter(|&m| m > 0) else {
        return (None, VrrBypassReason::NoMonitorMetadata);
    };
    let refresh_hz = mhz.saturating_add(500) / 1000;
    if refresh_hz <= VRR_MIN_REFRESH_HZ {
        return (None, VrrBypassReason::LowRefreshRate);
    }
    let target = refresh_hz
        .saturating_sub(VRR_HEADROOM_HZ)
        .clamp(VRR_MIN_TARGET_FPS, VRR_MAX_TARGET_FPS);
    (Some(target), VrrBypassReason::Disabled)
}

/// Target swapchain `(PresentMode, desired_maximum_frame_latency)` for `r_swapInterval` and
/// effective Visual Lab VRR state (`#374`).
///
/// When `vrr_enabled` is `true`, pairs VRR pacing with tearing-free swapchain presentation
/// (`AutoVsync` when `r_swapInterval == 0`, preserving explicit `1` -> `Fifo` and `-1` ->
/// `AutoVsync`) and a 1-frame GPU queue (`Some(NonZeroU32::new(1))`). When `false`, restores
/// standard `present_mode_for_swap_interval` and Bevy's default latency (`None`).
#[must_use]
pub fn swapchain_settings_for(
    swap_interval: i32,
    vrr_enabled: bool,
) -> (PresentMode, Option<NonZeroU32>) {
    if vrr_enabled {
        let mode = match swap_interval {
            v if v > 0 => PresentMode::Fifo,
            _ => PresentMode::AutoVsync,
        };
        (mode, NonZeroU32::new(1))
    } else {
        (present_mode_for_swap_interval(swap_interval), None)
    }
}

/// Monitor geometry and refresh metadata snapshot used to match the active window's display
/// across multi-monitor layouts (`#374`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorSnapshot {
    /// Monitor ECS entity.
    pub entity: Entity,
    /// Top-left position in physical desktop pixels.
    pub position: IVec2,
    /// Physical resolution in pixels.
    pub size: UVec2,
    /// Reported refresh rate in millihertz, if available.
    pub refresh_millihertz: Option<u32>,
    /// Whether this monitor carries [`PrimaryMonitor`].
    pub is_primary: bool,
}

fn select_monitor_snapshot(
    selection: MonitorSelection,
    monitors: &[MonitorSnapshot],
) -> Option<&MonitorSnapshot> {
    match selection {
        MonitorSelection::Entity(entity) => monitors.iter().find(|m| m.entity == entity),
        MonitorSelection::Primary => monitors.iter().find(|m| m.is_primary),
        MonitorSelection::Index(index) => {
            let ordered = crate::ui::video::order_monitors(
                monitors
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (i, m.position, m.is_primary))
                    .collect(),
            );
            ordered.get(index).and_then(|&i| monitors.get(i))
        }
        MonitorSelection::Current => None,
    }
}

fn monitor_contains_point(m: &MonitorSnapshot, pt: IVec2) -> bool {
    if m.size.x == 0 || m.size.y == 0 {
        return false;
    }
    let px = i64::from(pt.x);
    let py = i64::from(pt.y);
    let x0 = i64::from(m.position.x);
    let y0 = i64::from(m.position.y);
    px >= x0 && px < x0 + i64::from(m.size.x) && py >= y0 && py < y0 + i64::from(m.size.y)
}

fn monitor_overlap_area(pos: IVec2, size: UVec2, m: &MonitorSnapshot) -> u64 {
    if size.x == 0 || size.y == 0 || m.size.x == 0 || m.size.y == 0 {
        return 0;
    }
    let x0 = i64::from(pos.x).max(i64::from(m.position.x));
    let y0 = i64::from(pos.y).max(i64::from(m.position.y));
    let x1 =
        (i64::from(pos.x) + i64::from(size.x)).min(i64::from(m.position.x) + i64::from(m.size.x));
    let y1 =
        (i64::from(pos.y) + i64::from(size.y)).min(i64::from(m.position.y) + i64::from(m.size.y));
    if x1 > x0 && y1 > y0 {
        (x1 - x0) as u64 * (y1 - y0) as u64
    } else {
        0
    }
}

/// Resolves the refresh rate (in millihertz) of the monitor the primary `window` currently
/// resides on (`#374`).
///
/// Priority:
/// 1. Explicit exclusive-fullscreen video mode refresh rate
///    (`WindowMode::Fullscreen(_, VideoModeSelection::Specific(vm))`).
/// 2. Explicit [`MonitorSelection`] from [`Window::mode`] (`Fullscreen` / `BorderlessFullscreen`).
/// 3. Physical desktop rect match of `WindowPosition::At(pos)` (window center, largest overlap,
///    then top-left origin) against `Monitor::physical_position` + `Monitor::physical_size`.
/// 4. Explicit `WindowPosition::Centered(sel)` monitor selection.
/// 5. Bevy's live [`OnMonitor`] relationship (covers Wayland and `WindowPosition::Automatic`).
/// 6. [`PrimaryMonitor`] fallback, and finally single-monitor fallback when only one monitor
///    exists.
#[must_use]
pub fn resolve_active_monitor_refresh_millihertz(
    window: Option<&Window>,
    on_monitor: Option<Entity>,
    monitors: &[MonitorSnapshot],
) -> Option<u32> {
    if let Some(win) = window {
        match win.mode {
            WindowMode::Fullscreen(sel, VideoModeSelection::Specific(vm)) => {
                if vm.refresh_rate_millihertz > 0 {
                    return Some(vm.refresh_rate_millihertz);
                }
                if let Some(m) = select_monitor_snapshot(sel, monitors) {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
            }
            WindowMode::Fullscreen(sel, _) | WindowMode::BorderlessFullscreen(sel) => {
                if let Some(m) = select_monitor_snapshot(sel, monitors) {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
            }
            WindowMode::Windowed => {}
        }

        match win.position {
            WindowPosition::At(pos) => {
                let win_size = UVec2::new(win.physical_width(), win.physical_height());
                let center = IVec2::new(
                    pos.x.saturating_add((win_size.x / 2) as i32),
                    pos.y.saturating_add((win_size.y / 2) as i32),
                );
                if let Some(m) = monitors.iter().find(|m| monitor_contains_point(m, center)) {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
                if let Some(m) = monitors
                    .iter()
                    .filter_map(|m| {
                        let area = monitor_overlap_area(pos, win_size, m);
                        (area > 0).then_some((m, area))
                    })
                    .max_by_key(|&(_, area)| area)
                    .map(|(m, _)| m)
                {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
                if let Some(m) = monitors.iter().find(|m| monitor_contains_point(m, pos)) {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
            }
            WindowPosition::Centered(sel) => {
                if let Some(m) = select_monitor_snapshot(sel, monitors) {
                    return m.refresh_millihertz.filter(|&r| r > 0);
                }
            }
            WindowPosition::Automatic => {}
        }

        if let Some(mon_entity) = on_monitor
            && let Some(m) = monitors.iter().find(|m| m.entity == mon_entity)
        {
            return m.refresh_millihertz.filter(|&r| r > 0);
        }
    }

    if let Some(m) = monitors.iter().find(|m| m.is_primary) {
        return m.refresh_millihertz.filter(|&r| r > 0);
    }
    if monitors.len() == 1 {
        return monitors[0].refresh_millihertz.filter(|&r| r > 0);
    }
    None
}

fn active_monitor_refresh_millihertz(
    primary: Option<(&Window, Option<&OnMonitor>)>,
    monitors: &Query<'_, '_, (Entity, &Monitor, Has<PrimaryMonitor>)>,
    buf: &mut Vec<MonitorSnapshot>,
) -> Option<u32> {
    buf.clear();
    buf.extend(
        monitors
            .iter()
            .map(|(entity, m, is_primary)| MonitorSnapshot {
                entity,
                position: m.physical_position,
                size: m.physical_size(),
                refresh_millihertz: m.refresh_rate_millihertz,
                is_primary,
            }),
    );
    resolve_active_monitor_refresh_millihertz(
        primary.map(|(w, _)| w),
        primary.and_then(|(_, om)| om.map(|o| o.0)),
        buf,
    )
}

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
/// When VSync is enabled and the active monitor refreshes at or slower than the target cap,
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
    render_target_interval_us_with_vrr(
        r_maxfps,
        maxfps_unfocused,
        maxfps_minimized,
        focused,
        minimized,
        present_mode,
        refresh_millihertz,
        false,
    )
}

/// VRR-aware target render frame interval in microseconds (`#374`).
///
/// When focused, not minimized, `r_maxfps == 0`, and [`vrr_target_fps`] returns `Some(vrr_fps)`,
/// paces to `1_000_000 / vrr_fps` and keeps that CPU wait active even under VSync present modes
/// (`AutoVsync` / `Fifo` / `FifoRelaxed`) because `refresh_hz - 3` intentionally sits just below
/// the VSync ceiling to eliminate VSync queue back-pressure.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn render_target_interval_us_with_vrr(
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
    let mut vrr_paced = false;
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
    } else if let (Some(vrr_fps), _) = vrr_target_fps(refresh_millihertz, r_maxfps, vrr_enabled) {
        vrr_paced = true;
        1_000_000u64 / u64::from(vrr_fps)
    } else {
        0
    };

    if !vrr_paced
        && target_us > 0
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

/// Latest per-phase timings recorded by the `RenderApp` schedule (in milliseconds).
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderPhaseTimings {
    /// `ExtractCommands` + `PrepareAssets` + `PrepareMeshes` + `CreateViews` + `Specialize` + `PrepareViews`.
    pub prep_assets_ms: f32,
    /// `Queue` + `QueueMeshes` + `QueueSweep` + `PhaseSort`.
    pub queue_sort_ms: f32,
    /// `Prepare` (`PrepareResources*` + `PrepareBindGroups`).
    pub prepare_gpu_ms: f32,
    /// Sub-split of `Prepare`: `PrepareResources*` before `PrepareBindGroups`.
    pub prepare_res_ms: f32,
    /// Sub-split of `Prepare`: `PrepareBindGroups`.
    pub prepare_bg_ms: f32,
    /// `Render` (render graph execution, `wgpu` command submission, swapchain present).
    pub draw_present_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `Prepass` (depth/normal/SSAO).
    pub c3d_prepass_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `MainPass` (opaque/alpha/transparent).
    pub c3d_main_ms: f32,
    /// Sub-split of `Render` (`Core3d` schedule): `EarlyPostProcess` + `PostProcess` (bloom/tonemap/FXAA).
    pub c3d_post_ms: f32,
    /// Sub-split of `Render`: `RenderGraph::Begin..Render` (Core3d + Core2d + Hanabi).
    pub rg_render_ms: f32,
    /// Sub-split of `Render`: `RenderGraph::Submit` (`wgpu::Queue::submit`).
    pub rg_submit_ms: f32,
    /// Sub-split of `Render`: post-`RenderGraph` (`window.present()`).
    pub present_ms: f32,
    /// `Cleanup` + `PostCleanup`.
    pub cleanup_ms: f32,
    /// Total `Render` schedule duration.
    pub total_ms: f32,
}

#[derive(Debug, Default)]
struct RenderPhaseMarks {
    t_start: Option<Instant>,
    t_queue: Option<Instant>,
    t_prepare: Option<Instant>,
    t_prep_bg: Option<Instant>,
    t_render: Option<Instant>,
    t_rg_submit_start: Option<Instant>,
    t_rg_submit_end: Option<Instant>,
    t_after_render: Option<Instant>,
    c3d_t0: Option<Instant>,
    c3d_t1: Option<Instant>,
    c3d_t2: Option<Instant>,
    c3d_prepass_ms: f32,
    c3d_main_ms: f32,
    c3d_post_ms: f32,
    last: RenderPhaseTimings,
}

#[derive(Resource, Debug, Clone, Default)]
struct RenderPhaseShared(Arc<Mutex<RenderPhaseMarks>>);

/// Running Main + Render phase timing breakdown for `com_speeds` and `--benchmark-frames`.
#[derive(Resource, Debug, Clone)]
pub struct FramePhaseTelemetry {
    render_shared: RenderPhaseShared,
    prev_last_at: Option<Instant>,
    first_at: Option<Instant>,
    update_at: Option<Instant>,
    post_update_at: Option<Instant>,
    post_xform_at: Option<Instant>,
    post_vis_at: Option<Instant>,
    /// Latest measured frame phase timings (ms).
    pub last_total_ms: f32,
    pub last_main_ms: f32,
    pub last_pre_ms: f32,
    pub last_update_ms: f32,
    pub last_post_ms: f32,
    pub last_gap_ms: f32,
    pub last_render: RenderPhaseTimings,
    // Accumulator over the current window (benchmark or 1s speeds window).
    samples: u32,
    sum_total: f64,
    sum_main: f64,
    sum_pre: f64,
    sum_update: f64,
    sum_post: f64,
    sum_post_pre_xform: f64,
    sum_post_xform_vis: f64,
    sum_post_after_vis: f64,
    sum_gap: f64,
    sum_r_total: f64,
    sum_r_prep_assets: f64,
    sum_r_queue: f64,
    sum_r_prepare_gpu: f64,
    sum_r_prep_res: f64,
    sum_r_prep_bg: f64,
    sum_r_draw: f64,
    sum_r_c3d_prepass: f64,
    sum_r_c3d_main: f64,
    sum_r_c3d_post: f64,
    sum_r_rg_render: f64,
    sum_r_rg_submit: f64,
    sum_r_present: f64,
    sum_r_clean: f64,
    max_total_ms: f32,
    max_gap_ms: f32,
    max_render_ms: f32,
    last_hitch_log_at: Option<Instant>,
}

impl Default for FramePhaseTelemetry {
    fn default() -> Self {
        Self {
            render_shared: RenderPhaseShared::default(),
            prev_last_at: None,
            first_at: None,
            update_at: None,
            post_update_at: None,
            post_xform_at: None,
            post_vis_at: None,
            last_total_ms: 0.0,
            last_main_ms: 0.0,
            last_pre_ms: 0.0,
            last_update_ms: 0.0,
            last_post_ms: 0.0,
            last_gap_ms: 0.0,
            last_render: RenderPhaseTimings::default(),
            samples: 0,
            sum_total: 0.0,
            sum_main: 0.0,
            sum_pre: 0.0,
            sum_update: 0.0,
            sum_post: 0.0,
            sum_post_pre_xform: 0.0,
            sum_post_xform_vis: 0.0,
            sum_post_after_vis: 0.0,
            sum_gap: 0.0,
            sum_r_total: 0.0,
            sum_r_prep_assets: 0.0,
            sum_r_queue: 0.0,
            sum_r_prepare_gpu: 0.0,
            sum_r_prep_res: 0.0,
            sum_r_prep_bg: 0.0,
            sum_r_draw: 0.0,
            sum_r_c3d_prepass: 0.0,
            sum_r_c3d_main: 0.0,
            sum_r_c3d_post: 0.0,
            sum_r_rg_render: 0.0,
            sum_r_rg_submit: 0.0,
            sum_r_present: 0.0,
            sum_r_clean: 0.0,
            max_total_ms: 0.0,
            max_gap_ms: 0.0,
            max_render_ms: 0.0,
            last_hitch_log_at: None,
        }
    }
}

/// Aggregated mean/max phase timings over a telemetry window.
#[derive(Debug, Clone, Copy, Default)]
pub struct FramePhaseSummary {
    pub samples: u32,
    pub total_ms: f64,
    pub main_ms: f64,
    pub pre_ms: f64,
    pub update_ms: f64,
    pub post_ms: f64,
    pub post_pre_xform_ms: f64,
    pub post_xform_vis_ms: f64,
    pub post_after_vis_ms: f64,
    pub gap_ms: f64,
    pub render_total_ms: f64,
    pub render_prep_assets_ms: f64,
    pub render_queue_ms: f64,
    pub render_prepare_gpu_ms: f64,
    pub render_prep_res_ms: f64,
    pub render_prep_bg_ms: f64,
    pub render_draw_present_ms: f64,
    pub render_c3d_prepass_ms: f64,
    pub render_c3d_main_ms: f64,
    pub render_c3d_post_ms: f64,
    pub render_rg_render_ms: f64,
    pub render_rg_submit_ms: f64,
    pub render_present_ms: f64,
    pub render_cleanup_ms: f64,
    pub max_total_ms: f32,
    pub max_gap_ms: f32,
    pub max_render_ms: f32,
}

impl FramePhaseTelemetry {
    /// Resets the running averages/peaks (called when benchmark warmup completes).
    pub fn reset_window(&mut self) {
        self.samples = 0;
        self.sum_total = 0.0;
        self.sum_main = 0.0;
        self.sum_pre = 0.0;
        self.sum_update = 0.0;
        self.sum_post = 0.0;
        self.sum_post_pre_xform = 0.0;
        self.sum_post_xform_vis = 0.0;
        self.sum_post_after_vis = 0.0;
        self.sum_gap = 0.0;
        self.sum_r_total = 0.0;
        self.sum_r_prep_assets = 0.0;
        self.sum_r_queue = 0.0;
        self.sum_r_prepare_gpu = 0.0;
        self.sum_r_prep_res = 0.0;
        self.sum_r_prep_bg = 0.0;
        self.sum_r_draw = 0.0;
        self.sum_r_c3d_prepass = 0.0;
        self.sum_r_c3d_main = 0.0;
        self.sum_r_c3d_post = 0.0;
        self.sum_r_rg_render = 0.0;
        self.sum_r_rg_submit = 0.0;
        self.sum_r_present = 0.0;
        self.sum_r_clean = 0.0;
        self.max_total_ms = 0.0;
        self.max_gap_ms = 0.0;
        self.max_render_ms = 0.0;
    }

    /// Mean/max breakdown across all samples recorded since [`Self::reset_window`].
    #[must_use]
    pub fn summary(&self) -> FramePhaseSummary {
        let n = f64::from(self.samples.max(1));
        FramePhaseSummary {
            samples: self.samples,
            total_ms: self.sum_total / n,
            main_ms: self.sum_main / n,
            pre_ms: self.sum_pre / n,
            update_ms: self.sum_update / n,
            post_ms: self.sum_post / n,
            post_pre_xform_ms: self.sum_post_pre_xform / n,
            post_xform_vis_ms: self.sum_post_xform_vis / n,
            post_after_vis_ms: self.sum_post_after_vis / n,
            gap_ms: self.sum_gap / n,
            render_total_ms: self.sum_r_total / n,
            render_prep_assets_ms: self.sum_r_prep_assets / n,
            render_queue_ms: self.sum_r_queue / n,
            render_prepare_gpu_ms: self.sum_r_prepare_gpu / n,
            render_prep_res_ms: self.sum_r_prep_res / n,
            render_prep_bg_ms: self.sum_r_prep_bg / n,
            render_draw_present_ms: self.sum_r_draw / n,
            render_c3d_prepass_ms: self.sum_r_c3d_prepass / n,
            render_c3d_main_ms: self.sum_r_c3d_main / n,
            render_c3d_post_ms: self.sum_r_c3d_post / n,
            render_rg_render_ms: self.sum_r_rg_render / n,
            render_rg_submit_ms: self.sum_r_rg_submit / n,
            render_present_ms: self.sum_r_present / n,
            render_cleanup_ms: self.sum_r_clean / n,
            max_total_ms: self.max_total_ms,
            max_gap_ms: self.max_gap_ms,
            max_render_ms: self.max_render_ms,
        }
    }

    fn finish_main_frame(&mut self, now: Instant) {
        let r = self
            .render_shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last;
        self.last_render = r;
        let Some(first) = self.first_at else {
            self.prev_last_at = Some(now);
            return;
        };
        let main_ms = now.saturating_duration_since(first).as_secs_f32() * 1000.0;
        let pre_end = self.update_at.unwrap_or(now);
        let post_start = self.post_update_at.unwrap_or(now);
        let post_xform = self.post_xform_at.unwrap_or(now);
        let post_vis = self.post_vis_at.unwrap_or(now);
        let pre_ms = pre_end.saturating_duration_since(first).as_secs_f32() * 1000.0;
        let update_ms = post_start.saturating_duration_since(pre_end).as_secs_f32() * 1000.0;
        let post_ms = now.saturating_duration_since(post_start).as_secs_f32() * 1000.0;
        let post_pre_xform_ms = post_xform
            .saturating_duration_since(post_start)
            .as_secs_f32()
            * 1000.0;
        let post_xform_vis_ms =
            post_vis.saturating_duration_since(post_xform).as_secs_f32() * 1000.0;
        let post_after_vis_ms = now.saturating_duration_since(post_vis).as_secs_f32() * 1000.0;
        let gap_ms = self.prev_last_at.map_or(0.0, |p| {
            first.saturating_duration_since(p).as_secs_f32() * 1000.0
        });
        let total_ms = self.prev_last_at.map_or(main_ms, |p| {
            now.saturating_duration_since(p).as_secs_f32() * 1000.0
        });

        self.prev_last_at = Some(now);
        self.last_total_ms = total_ms;
        self.last_main_ms = main_ms;
        self.last_pre_ms = pre_ms;
        self.last_update_ms = update_ms;
        self.last_post_ms = post_ms;
        self.last_gap_ms = gap_ms;

        self.samples = self.samples.saturating_add(1);
        self.sum_total += f64::from(total_ms);
        self.sum_main += f64::from(main_ms);
        self.sum_pre += f64::from(pre_ms);
        self.sum_update += f64::from(update_ms);
        self.sum_post += f64::from(post_ms);
        self.sum_post_pre_xform += f64::from(post_pre_xform_ms);
        self.sum_post_xform_vis += f64::from(post_xform_vis_ms);
        self.sum_post_after_vis += f64::from(post_after_vis_ms);
        self.sum_gap += f64::from(gap_ms);
        self.sum_r_total += f64::from(r.total_ms);
        self.sum_r_prep_assets += f64::from(r.prep_assets_ms);
        self.sum_r_queue += f64::from(r.queue_sort_ms);
        self.sum_r_prepare_gpu += f64::from(r.prepare_gpu_ms);
        self.sum_r_prep_res += f64::from(r.prepare_res_ms);
        self.sum_r_prep_bg += f64::from(r.prepare_bg_ms);
        self.sum_r_draw += f64::from(r.draw_present_ms);
        self.sum_r_c3d_prepass += f64::from(r.c3d_prepass_ms);
        self.sum_r_c3d_main += f64::from(r.c3d_main_ms);
        self.sum_r_c3d_post += f64::from(r.c3d_post_ms);
        self.sum_r_rg_render += f64::from(r.rg_render_ms);
        self.sum_r_rg_submit += f64::from(r.rg_submit_ms);
        self.sum_r_present += f64::from(r.present_ms);
        self.sum_r_clean += f64::from(r.cleanup_ms);
        self.max_total_ms = self.max_total_ms.max(total_ms);
        self.max_gap_ms = self.max_gap_ms.max(gap_ms);
        self.max_render_ms = self.max_render_ms.max(r.total_ms);
    }
}

fn phase_mark_first_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    telemetry.first_at = Some(Instant::now());
    telemetry.update_at = None;
    telemetry.post_update_at = None;
    telemetry.post_xform_at = None;
    telemetry.post_vis_at = None;
}

fn phase_mark_update_start_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if telemetry.update_at.is_none() {
        telemetry.update_at = Some(Instant::now());
    }
}

fn phase_mark_post_update_start_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    if telemetry.post_update_at.is_none() {
        telemetry.post_update_at = Some(Instant::now());
    }
}

fn phase_mark_post_xform_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    telemetry.post_xform_at = Some(Instant::now());
}

fn phase_mark_post_vis_system(mut telemetry: ResMut<FramePhaseTelemetry>) {
    telemetry.post_vis_at = Some(Instant::now());
}

fn render_phase_mark_start(shared: Res<RenderPhaseShared>) {
    let mut m = shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    m.t_start = Some(Instant::now());
    m.c3d_prepass_ms = 0.0;
    m.c3d_main_ms = 0.0;
    m.c3d_post_ms = 0.0;
}

fn render_phase_mark_queue(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_queue = Some(Instant::now());
}

fn render_phase_mark_prepare(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_prepare = Some(Instant::now());
}

fn render_phase_mark_prep_bg(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_prep_bg = Some(Instant::now());
}

fn render_phase_mark_render(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_render = Some(Instant::now());
}

fn render_phase_mark_after_render(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_after_render = Some(Instant::now());
}

fn c3d_mark_prepass(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .c3d_t0 = Some(Instant::now());
}

fn c3d_mark_main(shared: Res<RenderPhaseShared>) {
    let now = Instant::now();
    let mut m = shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(t0) = m.c3d_t0.take() {
        m.c3d_prepass_ms += now.saturating_duration_since(t0).as_secs_f32() * 1000.0;
    }
    m.c3d_t1 = Some(now);
}

fn c3d_mark_post(shared: Res<RenderPhaseShared>) {
    let now = Instant::now();
    let mut m = shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(t1) = m.c3d_t1.take() {
        m.c3d_main_ms += now.saturating_duration_since(t1).as_secs_f32() * 1000.0;
    }
    m.c3d_t2 = Some(now);
}

fn c3d_mark_end(shared: Res<RenderPhaseShared>) {
    let now = Instant::now();
    let mut m = shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(t2) = m.c3d_t2.take() {
        m.c3d_post_ms += now.saturating_duration_since(t2).as_secs_f32() * 1000.0;
    }
}

fn rg_mark_submit_start(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_rg_submit_start = Some(Instant::now());
}

fn rg_mark_submit_end(shared: Res<RenderPhaseShared>) {
    shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .t_rg_submit_end = Some(Instant::now());
}

fn render_phase_mark_end(shared: Res<RenderPhaseShared>) {
    let now = Instant::now();
    let mut m = shared
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(t0) = m.t_start.take() else {
        return;
    };
    let t1 = m.t_queue.take().unwrap_or(now);
    let t2 = m.t_prepare.take().unwrap_or(now);
    let t2b = m.t_prep_bg.take().unwrap_or(t2);
    let t3 = m.t_render.take().unwrap_or(now);
    let t3a = m.t_rg_submit_start.take().unwrap_or(t3);
    let t3b = m.t_rg_submit_end.take().unwrap_or(t3a);
    let t4 = m.t_after_render.take().unwrap_or(now);
    let c3d_prepass_ms = m.c3d_prepass_ms;
    let c3d_main_ms = m.c3d_main_ms;
    let c3d_post_ms = m.c3d_post_ms;
    m.last = RenderPhaseTimings {
        prep_assets_ms: t1.saturating_duration_since(t0).as_secs_f32() * 1000.0,
        queue_sort_ms: t2.saturating_duration_since(t1).as_secs_f32() * 1000.0,
        prepare_gpu_ms: t3.saturating_duration_since(t2).as_secs_f32() * 1000.0,
        prepare_res_ms: t2b.saturating_duration_since(t2).as_secs_f32() * 1000.0,
        prepare_bg_ms: t3.saturating_duration_since(t2b).as_secs_f32() * 1000.0,
        draw_present_ms: t4.saturating_duration_since(t3).as_secs_f32() * 1000.0,
        c3d_prepass_ms,
        c3d_main_ms,
        c3d_post_ms,
        rg_render_ms: t3a.saturating_duration_since(t3).as_secs_f32() * 1000.0,
        rg_submit_ms: t3b.saturating_duration_since(t3a).as_secs_f32() * 1000.0,
        present_ms: t4.saturating_duration_since(t3b).as_secs_f32() * 1000.0,
        cleanup_ms: now.saturating_duration_since(t4).as_secs_f32() * 1000.0,
        total_ms: now.saturating_duration_since(t0).as_secs_f32() * 1000.0,
    };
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
        let render_shared = telemetry.render_shared.clone();
        app.insert_resource(bevy::winit::WinitSettings::continuous())
            .init_resource::<FramePacer>()
            .insert_resource(telemetry)
            .add_systems(First, phase_mark_first_system.before(TimeSystems))
            .add_systems(Update, phase_mark_update_start_system)
            .add_systems(
                PostUpdate,
                (
                    phase_mark_post_update_start_system
                        .before(crate::bridge::net_loop::net_frame_system)
                        .before(bevy::transform::TransformSystems::Propagate),
                    phase_mark_post_xform_system
                        .after(bevy::transform::TransformSystems::Propagate)
                        .before(bevy::camera::visibility::VisibilitySystems::VisibilityPropagate),
                    phase_mark_post_vis_system
                        .after(bevy::camera::visibility::VisibilitySystems::CheckVisibility),
                    apply_swap_interval_system,
                ),
            );

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .insert_resource(render_shared)
                .add_systems(
                    Render,
                    (
                        render_phase_mark_start.before(RenderSystems::ExtractCommands),
                        render_phase_mark_queue
                            .after(RenderSystems::PrepareViews)
                            .before(RenderSystems::Queue),
                        render_phase_mark_prepare
                            .after(RenderSystems::PhaseSort)
                            .before(RenderSystems::Prepare),
                        render_phase_mark_prep_bg
                            .after(RenderSystems::PrepareResourcesFlush)
                            .before(RenderSystems::PrepareBindGroups),
                        render_phase_mark_render
                            .after(RenderSystems::Prepare)
                            .before(RenderSystems::Render),
                        render_phase_mark_after_render
                            .after(RenderSystems::Render)
                            .before(RenderSystems::Cleanup),
                        render_phase_mark_end.after(RenderSystems::Cleanup),
                    ),
                )
                .add_systems(
                    bevy::render::renderer::RenderGraph,
                    (
                        rg_mark_submit_start
                            .after(bevy::render::renderer::RenderGraphSystems::Render)
                            .before(bevy::render::renderer::RenderGraphSystems::Submit),
                        rg_mark_submit_end
                            .after(bevy::render::renderer::RenderGraphSystems::Submit)
                            .before(bevy::render::renderer::RenderGraphSystems::Finish),
                    ),
                )
                .add_systems(
                    bevy::core_pipeline::schedule::Core3d,
                    (
                        c3d_mark_prepass
                            .before(bevy::core_pipeline::schedule::Core3dSystems::Prepass),
                        c3d_mark_main
                            .after(bevy::core_pipeline::schedule::Core3dSystems::Prepass)
                            .before(bevy::core_pipeline::schedule::Core3dSystems::MainPass),
                        c3d_mark_post
                            .after(bevy::core_pipeline::schedule::Core3dSystems::MainPass)
                            .before(bevy::core_pipeline::schedule::Core3dSystems::EarlyPostProcess),
                        c3d_mark_end
                            .after(bevy::core_pipeline::schedule::Core3dSystems::PostProcess),
                    ),
                );
        }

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

/// Optional Visual Lab resources needed to resolve `EffectiveVisualLab::vrr` cleanly across
/// both full client runs and minimal unit-test apps (`#374`).
#[derive(SystemParam)]
struct VisualLabVrrParams<'w> {
    cached_eff: Option<Res<'w, CachedEffectiveVisualLab>>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    render_settings: Option<Res<'w, RenderSettings>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
}

impl VisualLabVrrParams<'_> {
    fn is_absent(&self) -> bool {
        self.cached_eff.is_none() && self.visual_lab.is_none()
    }

    fn effective_vrr(&self) -> bool {
        if let (Some(cfg), Some(settings), Some(map)) = (
            self.visual_lab.as_deref(),
            self.render_settings.as_deref(),
            self.loaded_map.as_deref(),
        ) {
            return CachedEffectiveVisualLab::resolve(
                self.cached_eff.as_deref(),
                cfg,
                settings,
                map,
            )
            .vrr;
        }
        if let Some(cached) = self.cached_eff.as_deref() {
            return cached.0.vrr;
        }
        if let Some(cfg) = self.visual_lab.as_deref() {
            let preset = self
                .render_settings
                .as_deref()
                .map_or(VisualPreset::Enhanced, |s| s.preset);
            let map_name = self
                .loaded_map
                .as_deref()
                .and_then(|m| m.map_name.as_deref());
            return cfg.effective(preset, map_name).vrr;
        }
        false
    }
}

/// Applies `r_swapInterval` and Visual Lab VRR swapchain presentation / frame-queue latency to
/// the primary window, and publishes live [`VrrTelemetry`] into [`VisualLabRuntimeAssets`]
/// (`#374`).
///
/// Diffs `Window::present_mode`, `Window::desired_maximum_frame_latency`, and
/// `VisualLabRuntimeAssets::vrr_status` before mutating so steady frames incur zero swapchain
/// reconfigure or ECS change-detection churn.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn apply_swap_interval_system(
    cvars: Option<Res<CvarStore>>,
    vrr_params: VisualLabVrrParams<'_>,
    mut windows: Query<(&mut Window, Option<&OnMonitor>), With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    runtime: Option<ResMut<VisualLabRuntimeAssets>>,
    mut monitor_buf: Local<Vec<MonitorSnapshot>>,
    mut synced: Local<bool>,
) {
    if cvars.is_none() && vrr_params.is_absent() {
        return;
    }
    let Ok((mut window, on_monitor)) = windows.single_mut() else {
        return;
    };
    let swap_interval = cvar_i32(cvars.as_deref(), "r_swapInterval", 0);
    let r_maxfps = cvar_i32(cvars.as_deref(), "r_maxfps", 0);
    let eff_vrr = vrr_params.effective_vrr();
    let (target_mode, target_latency) = swapchain_settings_for(swap_interval, eff_vrr);

    // Read via shared `Deref` first so steady frames never call `DerefMut` on `Window`.
    let cur_mode = window.present_mode;
    let cur_latency = window.desired_maximum_frame_latency;
    if !std::mem::replace(&mut *synced, true) {
        // The window is created with its startup present mode (`main.rs`); one line here
        // makes a startup reconfigure visible in the log.
        info!(
            present_mode = ?cur_mode,
            desired_maximum_frame_latency = ?cur_latency,
            swap_interval,
            vrr = eff_vrr,
            "Window present mode at startup"
        );
    }
    if cur_mode != target_mode {
        info!(
            from = ?cur_mode,
            to = ?target_mode,
            swap_interval,
            vrr = eff_vrr,
            "Changing present mode"
        );
        window.present_mode = target_mode;
    }
    if cur_latency != target_latency {
        info!(
            from = ?cur_latency,
            to = ?target_latency,
            vrr = eff_vrr,
            "Changing desired maximum frame latency"
        );
        window.desired_maximum_frame_latency = target_latency;
    }

    if let Some(mut runtime) = runtime {
        let win_ref: &Window = &window;
        let refresh_millihertz = active_monitor_refresh_millihertz(
            Some((win_ref, on_monitor)),
            &monitors,
            &mut monitor_buf,
        );
        let (target_fps, bypass_reason) = vrr_target_fps(refresh_millihertz, r_maxfps, eff_vrr);
        let next_telemetry = VrrTelemetry {
            active: target_fps.is_some(),
            refresh_hz: refresh_hz_from_millihertz(refresh_millihertz),
            target_fps: target_fps.unwrap_or(0),
            present_mode: target_mode,
            bypass_reason,
        };
        if runtime.vrr_status != next_telemetry {
            runtime.vrr_status = next_telemetry;
        }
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
    mut telemetry: Option<&mut FramePhaseTelemetry>,
    workload: Option<&crate::diagnostics::RenderWorkloadStats>,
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
    let speeds = cvar_i32(cvars, "com_speeds", 0);
    if speeds != 0 {
        let true_frame_msec = telemetry
            .as_deref()
            .filter(|t| t.last_total_ms > 0.0)
            .map_or(res.frame_msec, |t| t.last_total_ms.round() as u32);
        let acc = &mut pacer.speeds_accum;
        acc.0 += 1;
        acc.1 += res.work_ms;
        acc.2 += res.wait_ms;
        acc.3 = if acc.0 == 1 {
            true_frame_msec
        } else {
            acc.3.min(true_frame_msec)
        };
        acc.4 = acc.4.max(true_frame_msec);

        // Log individual hitches (>25 ms) with exact Main/Gap/Render breakdown (rate-limited).
        if let Some(t) = telemetry.as_deref_mut()
            && t.last_total_ms >= 25.0
            && t.last_hitch_log_at.is_none_or(|prev| {
                res.release.saturating_duration_since(prev) >= Duration::from_millis(250)
            })
        {
            t.last_hitch_log_at = Some(res.release);
            let r = t.last_render;
            let w = workload.map(|s| s.last).unwrap_or_default();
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

        if res.release_ms.saturating_sub(pacer.speeds_last_print_ms) >= 1000 {
            let (frames, work, wait, min, max) = pacer.speeds_accum;
            let elapsed = res
                .release_ms
                .saturating_sub(pacer.speeds_last_print_ms)
                .max(1);
            if let Some(console) = console {
                if let Some(t) = telemetry.as_deref() {
                    let s = t.summary();
                    console.push_line(format!(
                        "frames:{frames} fps:{:.1} msec min:{min} max:{max} work:{:.2} wait:{:.2} cap:{} | main:{:.1}(p:{:.1} u:{:.1} po:{:.1}) gap:{:.1} rend:{:.1}(pa:{:.1} q:{:.1} pg:{:.1} dp:{:.1} c:{:.1})",
                        frames as f32 * 1000.0 / elapsed as f32,
                        work / frames as f32,
                        wait / frames as f32,
                        res.min_msec,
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
                } else {
                    console.push_line(format!(
                        "frames:{frames} fps:{:.1} msec min:{min} max:{max} work:{:.2} wait:{:.2} cap:{}",
                        frames as f32 * 1000.0 / elapsed as f32,
                        work / frames as f32,
                        wait / frames as f32,
                        res.min_msec,
                    ));
                }
            }
            if let Some(t) = telemetry {
                t.reset_window();
            }
            pacer.speeds_accum = Default::default();
            pacer.speeds_last_print_ms = res.release_ms;
        }
    }
}

/// Computes the pacing request for the current frame without sleeping.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn build_pace_request(
    real_time: &Time<Real>,
    cvars: Option<&CvarStore>,
    vrr_enabled: bool,
    screen: Option<&State<UiScreen>>,
    video: Option<&VideoCapture>,
    windows: &Query<'_, '_, (&Window, Option<&OnMonitor>), With<PrimaryWindow>>,
    monitors: &Query<'_, '_, (Entity, &Monitor, Has<PrimaryMonitor>)>,
    monitor_buf: &mut Vec<MonitorSnapshot>,
    pacer: &FramePacer,
) -> Option<RenderPaceRequest> {
    if let Some(video) = video.filter(|v| v.recording()) {
        return Some(RenderPaceRequest::VideoStall(video.stall()));
    }
    let origin = real_time.first_update()?;
    let primary = windows.single().ok();
    let (focused, zero_size) = primary.map_or((true, false), |(w, _)| {
        (
            w.focused,
            w.physical_width() == 0 || w.physical_height() == 0,
        )
    });
    let present_mode = primary.map_or(PresentMode::AutoNoVsync, |(w, _)| w.present_mode);
    let refresh_millihertz = active_monitor_refresh_millihertz(primary, monitors, monitor_buf);
    let target_us = render_target_interval_us_with_vrr(
        cvar_i32(cvars, "r_maxfps", 0),
        cvar_i32(cvars, "com_maxfpsUnfocused", -1),
        cvar_i32(cvars, "com_maxfpsMinimized", -1),
        focused,
        pacer.minimized || zero_size,
        present_mode,
        refresh_millihertz,
        vrr_enabled,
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
    mut telemetry: Option<ResMut<FramePhaseTelemetry>>,
    workload: Option<Res<crate::diagnostics::RenderWorkloadStats>>,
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
            telemetry.as_deref_mut(),
            workload.as_deref(),
        );
    }
}

/// `Last`: records this frame's pacing parameters without blocking extraction or rendering.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn prepare_render_pace_system(
    real_time: Res<Time<Real>>,
    cvars: Option<Res<CvarStore>>,
    vrr_params: VisualLabVrrParams<'_>,
    screen: Option<Res<State<UiScreen>>>,
    video: Option<Res<VideoCapture>>,
    windows: Query<(&Window, Option<&OnMonitor>), With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    mut monitor_buf: Local<Vec<MonitorSnapshot>>,
    mut occluded: MessageReader<WindowOccluded>,
    mut pacer: ResMut<FramePacer>,
    mut telemetry: Option<ResMut<FramePhaseTelemetry>>,
    bridge: Res<RenderPaceBridge>,
) {
    if let Some(t) = telemetry.as_deref_mut() {
        t.finish_main_frame(Instant::now());
    }
    for ev in occluded.read() {
        pacer.minimized = ev.occluded;
    }
    let request = build_pace_request(
        &real_time,
        cvars.as_deref(),
        vrr_params.effective_vrr(),
        screen.as_deref(),
        video.as_deref(),
        &windows,
        &monitors,
        &mut monitor_buf,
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
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn frame_limiter_system(
    real_time: Res<Time<Real>>,
    cvars: Option<Res<CvarStore>>,
    vrr_params: VisualLabVrrParams<'_>,
    screen: Option<Res<State<UiScreen>>>,
    video: Option<Res<VideoCapture>>,
    windows: Query<(&Window, Option<&OnMonitor>), With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    mut monitor_buf: Local<Vec<MonitorSnapshot>>,
    mut occluded: MessageReader<WindowOccluded>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut pacer: ResMut<FramePacer>,
    mut console: Option<ResMut<ConsoleState>>,
    mut telemetry: Option<ResMut<FramePhaseTelemetry>>,
    workload: Option<Res<crate::diagnostics::RenderWorkloadStats>>,
) {
    if let Some(t) = telemetry.as_deref_mut() {
        t.finish_main_frame(Instant::now());
    }
    for ev in occluded.read() {
        pacer.minimized = ev.occluded;
    }
    let Some(request) = build_pace_request(
        &real_time,
        cvars.as_deref(),
        vrr_params.effective_vrr(),
        screen.as_deref(),
        video.as_deref(),
        &windows,
        &monitors,
        &mut monitor_buf,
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
                telemetry.as_deref_mut(),
                workload.as_deref(),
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

    #[test]
    fn vrr_target_fps_computes_headroom_and_bypass_reasons() {
        assert_eq!(
            vrr_target_fps(Some(144_000), 0, true),
            (Some(141), VrrBypassReason::Disabled)
        );
        assert_eq!(
            vrr_target_fps(Some(143_856), 0, true),
            (Some(141), VrrBypassReason::Disabled)
        );
        assert_eq!(
            vrr_target_fps(Some(165_000), 0, true),
            (Some(162), VrrBypassReason::Disabled)
        );
        assert_eq!(
            vrr_target_fps(Some(240_000), 0, true),
            (Some(237), VrrBypassReason::Disabled)
        );
        assert_eq!(
            vrr_target_fps(Some(360_000), 0, true),
            (Some(357), VrrBypassReason::Disabled)
        );
        // 60 Hz and lower displays bypass cleanly without imposing an unintended cap.
        assert_eq!(
            vrr_target_fps(Some(60_000), 0, true),
            (None, VrrBypassReason::LowRefreshRate)
        );
        assert_eq!(
            vrr_target_fps(Some(59_940), 0, true),
            (None, VrrBypassReason::LowRefreshRate)
        );
        // Missing or zero monitor refresh metadata bypasses cleanly (headless / Xwayland).
        assert_eq!(
            vrr_target_fps(None, 0, true),
            (None, VrrBypassReason::NoMonitorMetadata)
        );
        assert_eq!(
            vrr_target_fps(Some(0), 0, true),
            (None, VrrBypassReason::NoMonitorMetadata)
        );
        // Explicit `r_maxfps > 0` takes precedence over the automatic VRR cap.
        assert_eq!(
            vrr_target_fps(Some(240_000), 125, true),
            (None, VrrBypassReason::ExplicitMaxFps)
        );
        // Disabled VRR returns `Disabled`.
        assert_eq!(
            vrr_target_fps(Some(144_000), 0, false),
            (None, VrrBypassReason::Disabled)
        );
    }

    #[test]
    fn vrr_render_interval_is_not_zeroed_by_vsync() {
        // 144 Hz -> 141 FPS (~7092 us), preserved under AutoVsync, Fifo, and FifoRelaxed.
        for mode in [
            PresentMode::AutoVsync,
            PresentMode::Fifo,
            PresentMode::FifoRelaxed,
        ] {
            assert_eq!(
                render_target_interval_us_with_vrr(
                    0,
                    -1,
                    -1,
                    true,
                    false,
                    mode,
                    Some(144_000),
                    true,
                ),
                1_000_000 / 141
            );
        }
        assert_eq!(
            render_target_interval_us_with_vrr(
                0,
                -1,
                -1,
                true,
                false,
                PresentMode::AutoVsync,
                Some(240_000),
                true,
            ),
            1_000_000 / 237
        );
        // Disabled VRR or 60 Hz display stays uncapped (0 us) when `r_maxfps == 0`.
        assert_eq!(
            render_target_interval_us_with_vrr(
                0,
                -1,
                -1,
                true,
                false,
                PresentMode::AutoVsync,
                Some(144_000),
                false,
            ),
            0
        );
        assert_eq!(
            render_target_interval_us_with_vrr(
                0,
                -1,
                -1,
                true,
                false,
                PresentMode::AutoVsync,
                Some(60_000),
                true,
            ),
            0
        );
        // Explicit `r_maxfps > 0` takes precedence over VRR cap.
        assert_eq!(
            render_target_interval_us_with_vrr(
                125,
                -1,
                -1,
                true,
                false,
                PresentMode::AutoVsync,
                Some(240_000),
                true,
            ),
            8_000
        );
        // Unfocused / minimized caps and physics `tick_interval_msec` remain untouched.
        assert_eq!(
            render_target_interval_us_with_vrr(
                0,
                -1,
                -1,
                false,
                false,
                PresentMode::AutoVsync,
                Some(144_000),
                true,
            ),
            16_666
        );
        assert_eq!(
            render_target_interval_us_with_vrr(
                0,
                -1,
                -1,
                false,
                true,
                PresentMode::AutoVsync,
                Some(144_000),
                true,
            ),
            100_000
        );
        assert_eq!(tick_interval_msec(125), 8);
    }

    #[test]
    fn active_monitor_resolution_tracks_window_across_multimonitor_layout() {
        let mut world = World::new();
        let primary_entity = world.spawn_empty().id();
        let secondary_entity = world.spawn_empty().id();
        let monitors = [
            MonitorSnapshot {
                entity: primary_entity,
                position: IVec2::new(0, 0),
                size: UVec2::new(1920, 1080),
                refresh_millihertz: Some(240_000),
                is_primary: true,
            },
            MonitorSnapshot {
                entity: secondary_entity,
                position: IVec2::new(1920, 0),
                size: UVec2::new(2560, 1440),
                refresh_millihertz: Some(144_000),
                is_primary: false,
            },
        ];

        // Window residing on the 144 Hz secondary monitor resolves 144 Hz, not 240 Hz primary.
        let mut win = Window::default();
        win.resolution.set_physical_resolution(1280, 720);
        win.position = WindowPosition::At(IVec2::new(2100, 120));
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
            Some(144_000)
        );

        // Moving back onto the 240 Hz primary resolves 240 Hz.
        win.position = WindowPosition::At(IVec2::new(100, 80));
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
            Some(240_000)
        );

        // Borderless fullscreen on an explicit monitor entity resolves that monitor's rate.
        win.mode = WindowMode::BorderlessFullscreen(MonitorSelection::Entity(secondary_entity));
        win.position = WindowPosition::Automatic;
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
            Some(144_000)
        );

        // Exclusive fullscreen with an explicit video mode uses the video mode's refresh rate.
        let vm_120 = bevy::window::VideoMode {
            physical_size: UVec2::new(1920, 1080),
            bit_depth: 32,
            refresh_rate_millihertz: 120_000,
        };
        win.mode = WindowMode::Fullscreen(
            MonitorSelection::Entity(primary_entity),
            VideoModeSelection::Specific(vm_120),
        );
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
            Some(120_000)
        );

        // Wayland / Automatic position falls back to `OnMonitor`, then `PrimaryMonitor`.
        win.mode = WindowMode::Windowed;
        win.position = WindowPosition::Automatic;
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(
                Some(&win),
                Some(secondary_entity),
                &monitors,
            ),
            Some(144_000)
        );
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
            Some(240_000)
        );

        // Single-monitor fallback when monitor positions/sizes are unavailable.
        let single = [MonitorSnapshot {
            entity: secondary_entity,
            position: IVec2::ZERO,
            size: UVec2::ZERO,
            refresh_millihertz: Some(165_000),
            is_primary: false,
        }];
        assert_eq!(
            resolve_active_monitor_refresh_millihertz(Some(&win), None, &single),
            Some(165_000)
        );
    }

    #[test]
    fn vrr_swapchain_diff_only_and_restores_defaults_on_disable_or_classic() {
        #[derive(Resource, Default)]
        struct ChangeCounts {
            window: usize,
            runtime: usize,
        }

        fn record_changes(
            windows: Query<Ref<Window>, With<PrimaryWindow>>,
            runtime: Res<VisualLabRuntimeAssets>,
            mut counts: ResMut<ChangeCounts>,
        ) {
            counts.window += windows.iter().filter(|w| w.is_changed()).count();
            if runtime.is_changed() {
                counts.runtime += 1;
            }
        }

        let mut app = App::new();
        let mut store = CvarStore::default();
        let _ = store
            .0
            .register("r_swapInterval", "0", etgold_cvar::CvarFlags::ARCHIVE);
        let _ = store
            .0
            .register("r_maxfps", "0", etgold_cvar::CvarFlags::ARCHIVE);
        app.insert_resource(store)
            .insert_resource(VisualLabConfig::default())
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .insert_resource(LoadedMapAssets {
                map_name: Some("maps/oasis.bsp".to_owned()),
                ..Default::default()
            })
            .init_resource::<CachedEffectiveVisualLab>()
            .init_resource::<VisualLabRuntimeAssets>()
            .init_resource::<ChangeCounts>()
            .add_systems(
                Update,
                crate::render::visual_lab::refresh_effective_visual_lab_system,
            )
            .add_systems(
                PostUpdate,
                (apply_swap_interval_system, record_changes).chain(),
            );

        // Primary 240 Hz monitor + secondary 144 Hz monitor where the window lives.
        app.world_mut().spawn((
            Monitor {
                name: Some("Primary240".to_owned()),
                physical_width: 1920,
                physical_height: 1080,
                physical_position: IVec2::new(0, 0),
                refresh_rate_millihertz: Some(240_000),
                scale_factor: 1.0,
                video_modes: Vec::new(),
            },
            PrimaryMonitor,
        ));
        app.world_mut().spawn(Monitor {
            name: Some("Secondary144".to_owned()),
            physical_width: 2560,
            physical_height: 1440,
            physical_position: IVec2::new(1920, 0),
            refresh_rate_millihertz: Some(144_000),
            scale_factor: 1.0,
            video_modes: Vec::new(),
        });

        let mut initial_win = Window {
            present_mode: PresentMode::AutoNoVsync,
            position: WindowPosition::At(IVec2::new(2040, 100)),
            ..Default::default()
        };
        initial_win.resolution.set_physical_resolution(1280, 720);
        let win = app.world_mut().spawn((initial_win, PrimaryWindow)).id();

        // Startup frame (VRR off): window keeps AutoNoVsync / None, telemetry records 144 Hz off.
        app.update();
        let w = app.world().get::<Window>(win).unwrap();
        assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
        assert_eq!(w.desired_maximum_frame_latency, None);
        assert_eq!(
            app.world().resource::<VisualLabRuntimeAssets>().vrr_status,
            VrrTelemetry {
                active: false,
                refresh_hz: 144,
                target_fps: 0,
                present_mode: PresentMode::AutoNoVsync,
                bypass_reason: VrrBypassReason::Disabled,
            }
        );

        // Steady frames must incur zero Window or VisualLabRuntimeAssets mutation.
        *app.world_mut().resource_mut::<ChangeCounts>() = ChangeCounts::default();
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<ChangeCounts>().window, 0);
        assert_eq!(app.world().resource::<ChangeCounts>().runtime, 0);

        // Enable Visual Lab VRR -> switches to AutoVsync + max latency 1 + 141 FPS telemetry.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.vrr = true;
        }
        app.update();
        let w = app.world().get::<Window>(win).unwrap();
        assert_eq!(w.present_mode, PresentMode::AutoVsync);
        assert_eq!(w.desired_maximum_frame_latency, NonZeroU32::new(1));
        assert_eq!(app.world().resource::<ChangeCounts>().window, 1);
        assert_eq!(app.world().resource::<ChangeCounts>().runtime, 1);
        assert_eq!(
            app.world().resource::<VisualLabRuntimeAssets>().vrr_status,
            VrrTelemetry {
                active: true,
                refresh_hz: 144,
                target_fps: 141,
                present_mode: PresentMode::AutoVsync,
                bypass_reason: VrrBypassReason::Disabled,
            }
        );

        // Steady frames while VRR is active: zero Window or RuntimeAssets churn.
        *app.world_mut().resource_mut::<ChangeCounts>() = ChangeCounts::default();
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(app.world().resource::<ChangeCounts>().window, 0);
        assert_eq!(app.world().resource::<ChangeCounts>().runtime, 0);

        // Classic preset bypasses VRR and restores default swapchain latency & present mode.
        app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
        app.update();
        let w = app.world().get::<Window>(win).unwrap();
        assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
        assert_eq!(w.desired_maximum_frame_latency, None);
        assert!(
            !app.world()
                .resource::<VisualLabRuntimeAssets>()
                .vrr_status
                .active
        );

        // Return to Enhanced, then opt out current map via `r_expDisabledMaps` -> bypassed cleanly.
        app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Enhanced;
        app.update();
        assert_eq!(
            app.world()
                .get::<Window>(win)
                .unwrap()
                .desired_maximum_frame_latency,
            NonZeroU32::new(1)
        );
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .disabled_maps = "oasis".to_owned();
        app.update();
        let w = app.world().get::<Window>(win).unwrap();
        assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
        assert_eq!(w.desired_maximum_frame_latency, None);

        // Clear disabled_maps, then turn `r_expVrr` off -> restores defaults cleanly.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .disabled_maps
            .clear();
        app.update();
        assert_eq!(
            app.world().get::<Window>(win).unwrap().present_mode,
            PresentMode::AutoVsync
        );
        app.world_mut().resource_mut::<VisualLabConfig>().vrr = false;
        app.update();
        let w = app.world().get::<Window>(win).unwrap();
        assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
        assert_eq!(w.desired_maximum_frame_latency, None);
        assert!(
            !app.world()
                .resource::<VisualLabRuntimeAssets>()
                .vrr_status
                .active
        );
    }
}
