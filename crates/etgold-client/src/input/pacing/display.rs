//! Active display refresh rate, the Visual Lab VRR render cap (`#374`) and the swapchain
//! present mode / frame latency for `r_swapInterval`.

use std::num::NonZeroU32;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::window::{
    Monitor, MonitorSelection, OnMonitor, PresentMode, PrimaryMonitor, PrimaryWindow,
    VideoModeSelection, WindowMode, WindowPosition,
};

use super::{cvar_i32, present_mode_for_swap_interval};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets, VrrBypassReason,
    VrrTelemetry,
};
use crate::ui::CvarStore;

/// Headroom below the active monitor's refresh rate (Hz) to stay inside the VRR window
/// without hitting VSync queue back-pressure.
const VRR_HEADROOM_HZ: u32 = 3;
/// Displays at or below this refresh rate bypass the automatic VRR cap.
const VRR_MIN_REFRESH_HZ: u32 = 60;
/// Lower clamp on the computed VRR target FPS.
const VRR_MIN_TARGET_FPS: u32 = 57;
/// Upper clamp on the computed VRR target FPS.
const VRR_MAX_TARGET_FPS: u32 = 1000;

/// Rounds monitor refresh rate from millihertz to whole Hz (`0` when missing or zero).
#[must_use]
pub fn refresh_hz_from_millihertz(refresh_millihertz: Option<u32>) -> u32 {
    refresh_millihertz
        .filter(|&mhz| mhz > 0)
        .map_or(0, |mhz| mhz.saturating_add(500) / 1000)
}

/// The automatic VRR render FPS ceiling (`refresh_hz - 3`, clamped to `57..=1000`), or the
/// reason it is bypassed: VRR off, an explicit `r_maxfps` cap, missing refresh metadata or a
/// display at or below 60 Hz.
#[must_use]
pub fn vrr_target_fps(
    refresh_millihertz: Option<u32>,
    r_maxfps: i32,
    vrr_enabled: bool,
) -> (Option<u32>, VrrBypassReason) {
    if !vrr_enabled {
        return (None, VrrBypassReason::Disabled);
    }
    if r_maxfps == super::MATCH_MONITOR || r_maxfps > 0 {
        return (None, VrrBypassReason::ExplicitMaxFps);
    }
    let Some(mhz) = refresh_millihertz.filter(|&m| m > 0) else {
        return (None, VrrBypassReason::NoMonitorMetadata);
    };
    let refresh_hz = refresh_hz_from_millihertz(Some(mhz));
    if refresh_hz <= VRR_MIN_REFRESH_HZ {
        return (None, VrrBypassReason::LowRefreshRate);
    }
    let target = refresh_hz
        .saturating_sub(VRR_HEADROOM_HZ)
        .clamp(VRR_MIN_TARGET_FPS, VRR_MAX_TARGET_FPS);
    (Some(target), VrrBypassReason::Disabled)
}

/// Target swapchain `(PresentMode, desired_maximum_frame_latency)` for `r_swapInterval` and
/// the effective Visual Lab VRR state.
///
/// VRR pairs its pacing with tearing-free presentation (`AutoVsync` for `r_swapInterval 0`,
/// `Fifo` for `1`) and a 1-frame GPU queue; without it the standard
/// [`present_mode_for_swap_interval`] and platform latency are restored.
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
        (
            present_mode_for_swap_interval(swap_interval),
            super::DEFAULT_FRAME_LATENCY,
        )
    }
}

/// Monitor geometry and refresh metadata snapshot used to match the active window's display
/// across multi-monitor layouts.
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

impl MonitorSnapshot {
    /// Reported refresh rate, if known and non-zero.
    fn refresh(&self) -> Option<u32> {
        self.refresh_millihertz.filter(|&r| r > 0)
    }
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
/// resides on.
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
                    return m.refresh();
                }
            }
            WindowMode::Fullscreen(sel, _) | WindowMode::BorderlessFullscreen(sel) => {
                if let Some(m) = select_monitor_snapshot(sel, monitors) {
                    return m.refresh();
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
                    return m.refresh();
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
                    return m.refresh();
                }
                if let Some(m) = monitors.iter().find(|m| monitor_contains_point(m, pos)) {
                    return m.refresh();
                }
            }
            WindowPosition::Centered(sel) => {
                if let Some(m) = select_monitor_snapshot(sel, monitors) {
                    return m.refresh();
                }
            }
            WindowPosition::Automatic => {}
        }

        if let Some(mon_entity) = on_monitor
            && let Some(m) = monitors.iter().find(|m| m.entity == mon_entity)
        {
            return m.refresh();
        }
    }

    if let Some(m) = monitors.iter().find(|m| m.is_primary) {
        return m.refresh();
    }
    if monitors.len() == 1 {
        return monitors[0].refresh();
    }
    None
}

/// [`resolve_active_monitor_refresh_millihertz`] over the live [`Monitor`] entities, reusing
/// `buf` across frames.
pub(super) fn active_monitor_refresh_millihertz(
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

/// Optional Visual Lab resources resolving `EffectiveVisualLab::vrr`, so minimal apps without
/// them still pace.
#[derive(SystemParam)]
pub(super) struct VisualLabVrrParams<'w> {
    cached_eff: Option<Res<'w, CachedEffectiveVisualLab>>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    render_settings: Option<Res<'w, RenderSettings>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
}

impl VisualLabVrrParams<'_> {
    fn is_absent(&self) -> bool {
        self.cached_eff.is_none() && self.visual_lab.is_none()
    }

    pub(super) fn effective_vrr(&self) -> bool {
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
                .map_or(VisualPreset::EtGold, |s| s.preset);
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
/// the primary window, and publishes live [`VrrTelemetry`] into [`VisualLabRuntimeAssets`].
///
/// Diffs `Window::present_mode`, `Window::desired_maximum_frame_latency`, and
/// `VisualLabRuntimeAssets::vrr_status` before mutating so steady frames incur zero swapchain
/// reconfigure or ECS change-detection churn.
pub(super) fn apply_swap_interval_system(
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
    let r_maxfps = cvar_i32(cvars.as_deref(), "r_maxfps", super::AUTO_FPS);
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
