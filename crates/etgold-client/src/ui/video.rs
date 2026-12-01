//! Display mode cvars and `vid_restart` (#89), after ET:Legacy `src/sdl/sdl_glimp.c`
//! (`GLimp_SetMode`, `glimp_vidModes`, `r_windowLocation`).
//!
//! - `r_mode` picks a resolution: `-2` = desktop, `-1` = `r_customwidth` x `r_customheight`,
//!   `0..=20` = [`VID_MODES`].
//! - `r_fullscreen 1` gives exclusive fullscreen (borderless at desktop resolution for
//!   `r_mode -2`); `r_noborder 1` always gives borderless fullscreen on the target monitor;
//!   otherwise a decorated window.
//! - `r_windowLocation "<monitor>,<x>,<y>"` selects the monitor and keeps the window position
//!   (`-1` = centred); `r_centerWindow 1` always centres.
//! - The window is (re)configured once the configs have run and on every `vid_restart`.
//!   Changes made from the Settings Display tab revert after [`CONFIRM_SECONDS`] unless kept.

use bevy::prelude::*;
use bevy::window::{
    Monitor, MonitorSelection, PrimaryMonitor, PrimaryWindow, VideoMode, VideoModeSelection,
    WindowMode, WindowMoved, WindowPosition, WindowResized,
};
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::ui::state::CvarStore;
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_ingame_frame, et_primary_button, et_titlebar,
};

/// `glimp_vidModes`: `r_mode 0..=20`.
pub const VID_MODES: &[(u32, u32)] = &[
    (320, 240),
    (400, 300),
    (512, 384),
    (640, 480),
    (800, 600),
    (960, 720),
    (1024, 768),
    (1152, 864),
    (1280, 1024),
    (1600, 1200),
    (2048, 1536),
    (856, 480),
    (1366, 768),
    (1440, 900),
    (1680, 1050),
    (1600, 1200),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
    (2560, 1600),
    (3840, 2160),
];

/// `R_MODE_FALLBACK` resolution (mode 4).
pub const FALLBACK_RESOLUTION: (u32, u32) = (800, 600);
/// Seconds before an unconfirmed display change reverts (`vid_confirm.menu`).
pub const CONFIRM_SECONDS: f64 = 15.0;

/// Display cvars changed (and reverted) together by the Settings Display tab.
pub const VIDEO_CVAR_NAMES: &[&str] = &[
    "r_mode",
    "r_customwidth",
    "r_customheight",
    "r_fullscreen",
    "r_noborder",
    "r_centerWindow",
    "r_displayRefresh",
    "r_windowLocation",
    "r_scale",
];

/// `(name, default, flags)` of the display cvars. ETGold keeps its 1280x720 window by default
/// (ET:Legacy defaults to `r_mode -2`, `r_fullscreen 1`).
pub const VIDEO_CVARS: &[(&str, &str, CvarFlags)] = &[
    (
        "r_mode",
        "-1",
        CvarFlags::ARCHIVE
            .union(CvarFlags::UNSAFE)
            .union(CvarFlags::LATCH),
    ),
    (
        "r_customwidth",
        "1280",
        CvarFlags::ARCHIVE.union(CvarFlags::LATCH),
    ),
    (
        "r_customheight",
        "720",
        CvarFlags::ARCHIVE.union(CvarFlags::LATCH),
    ),
    (
        "r_fullscreen",
        "0",
        CvarFlags::ARCHIVE.union(CvarFlags::LATCH),
    ),
    (
        "r_noborder",
        "0",
        CvarFlags::ARCHIVE_ND.union(CvarFlags::LATCH),
    ),
    ("r_centerWindow", "0", CvarFlags::ARCHIVE),
    // `CVAR_LATCH` (vanilla `tr_init.c`, ET:Legacy `sdl_glimp.c`): fullscreen refresh rate.
    ("r_displayRefresh", "0", CvarFlags::LATCH),
    ("r_windowLocation", "0,-1,-1", CvarFlags::ARCHIVE),
    ("r_scale", "1", CvarFlags::ARCHIVE),
];

/// Registers [`VIDEO_CVARS`] plus latched renderer cvars (`r_overBrightBits`,
/// `r_textureAnisotropy`), keeping values already set by configs or `+set`.
pub fn register_video_cvars(reg: &mut CvarRegistry) {
    for (name, default, flags) in VIDEO_CVARS {
        let _ = reg.register(name, default, *flags);
    }
    let _ = reg.register("r_overBrightBits", "0", CvarFlags::ARCHIVE);
    let _ = reg.register("r_textureAnisotropy", "8", CvarFlags::ARCHIVE);
}

/// The configs set the `CVAR_LATCH` mode cvars after registration; the first mode set uses
/// them like `GLimp_Init` reading the cvars after `exec`.
pub fn apply_latched_video_cvars(reg: &mut CvarRegistry) {
    let _ =
        reg.apply_latched_matching(|n| VIDEO_CVAR_NAMES.iter().any(|v| v.eq_ignore_ascii_case(n)));
}

/// Computes the Bevy [`bevy::window::WindowResolution`] scale-factor override for `r_scale`.
///
/// Returns `None` when `r_scale` is effectively `1.0` so the OS native HiDPI scale stays active;
/// otherwise scales `base_scale` by `r_scale.clamp(0.2, 4.0)`.
#[must_use]
pub fn scale_factor_override_for(base_scale: f32, r_scale: f32) -> Option<f32> {
    let clamped = if r_scale.is_finite() {
        r_scale.clamp(0.2, 4.0)
    } else {
        1.0
    };
    if (clamped - 1.0).abs() < 1e-3 {
        None
    } else {
        let base = if base_scale.is_finite() && base_scale > 0.0 {
            base_scale
        } else {
            1.0
        };
        Some((base * clamped).clamp(0.2, 8.0))
    }
}

/// Message emitted whenever `vid_restart` finishes applying display cvars so the renderer reloads
/// latched texture/lightmap cvars (`r_picmip`, `r_mapOverBrightBits`, `r_overBrightBits`,
/// `r_textureAnisotropy`) and rebuilds the currently loaded map if any.
#[derive(Message, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VidRestartEvent;

/// Resolution for `r_mode`.
#[must_use]
pub fn mode_resolution(mode: i32, custom: (u32, u32), desktop: Option<(u32, u32)>) -> (u32, u32) {
    match mode {
        -2 => desktop.unwrap_or(custom),
        -1 => (custom.0.max(320), custom.1.max(240)),
        m => usize::try_from(m)
            .ok()
            .and_then(|m| VID_MODES.get(m))
            .copied()
            .unwrap_or(FALLBACK_RESOLUTION),
    }
}

/// Label for the `r_mode` combo box.
#[must_use]
pub fn mode_label(mode: i32) -> String {
    match mode {
        -2 => "Desktop resolution".to_owned(),
        -1 => "Custom".to_owned(),
        m => {
            let (w, h) = mode_resolution(m, (0, 0), None);
            format!("Mode {m}: {w}x{h}")
        }
    }
}

/// Parses `r_windowLocation` (`"<monitor>,<x>,<y>"`).
#[must_use]
pub fn parse_window_location(value: &str) -> (usize, i32, i32) {
    let mut parts = value.split(',').map(|p| p.trim().parse::<i64>().ok());
    let monitor = parts
        .next()
        .flatten()
        .and_then(|m| usize::try_from(m).ok())
        .unwrap_or(0);
    let mut coord = || {
        parts
            .next()
            .flatten()
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(-1)
    };
    let x = coord();
    let y = coord();
    (monitor, x, y)
}

/// Display settings read from the cvars.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoSettings {
    /// `r_mode`.
    pub mode: i32,
    /// `r_customwidth` x `r_customheight`.
    pub custom: (u32, u32),
    /// `r_fullscreen`.
    pub fullscreen: bool,
    /// `r_noborder`.
    pub noborder: bool,
    /// `r_centerWindow`.
    pub center: bool,
    /// Monitor index from `r_windowLocation`.
    pub monitor: usize,
    /// Saved window position (`None` = centred).
    pub position: Option<IVec2>,
    /// Render / display scale multiplier (`r_scale`, clamped `0.2..=4.0`).
    pub scale: f32,
    /// Exclusive fullscreen refresh rate in Hz (`r_displayRefresh`, `0` = highest available).
    pub display_refresh: u32,
}

impl VideoSettings {
    /// Reads the display cvars.
    #[must_use]
    pub fn from_cvars(reg: &CvarRegistry) -> Self {
        let int = |name: &str, default: i32| reg.get_i32(name).unwrap_or(default);
        let dim = |name: &str, default: u32| {
            u32::try_from(int(name, i32::try_from(default).unwrap_or(0))).unwrap_or(default)
        };
        let (monitor, x, y) = parse_window_location(reg.get_str("r_windowLocation").unwrap_or(""));
        let scale = reg
            .get_f32("r_scale")
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .clamp(0.2, 4.0);
        Self {
            mode: int("r_mode", -1),
            custom: (dim("r_customwidth", 1280), dim("r_customheight", 720)),
            fullscreen: int("r_fullscreen", 0) != 0,
            noborder: int("r_noborder", 0) != 0,
            center: int("r_centerWindow", 0) != 0,
            monitor,
            position: (x >= 0 && y >= 0).then_some(IVec2::new(x, y)),
            scale,
            // `Cvar_CheckRange(r_displayRefresh, 0, 480, qtrue)`.
            display_refresh: u32::try_from(int("r_displayRefresh", 0).clamp(0, 480)).unwrap_or(0),
        }
    }
}

/// Window configuration derived from [`VideoSettings`].
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPlan {
    /// Window mode.
    pub mode: WindowMode,
    /// Physical client size for windowed modes.
    pub size: Option<(u32, u32)>,
    /// Window decorations (title bar / border).
    pub decorations: bool,
    /// Window position.
    pub position: WindowPosition,
}

/// Target monitor for planning: selection, origin and desktop size, plus a matching exclusive
/// fullscreen video mode if any.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorTarget {
    /// Monitor selection passed to Bevy.
    pub selection: MonitorSelection,
    /// Monitor origin in physical pixels.
    pub origin: IVec2,
    /// Desktop resolution.
    pub desktop: Option<(u32, u32)>,
    /// Video modes of the monitor.
    pub video_modes: Vec<VideoMode>,
}

/// Plans the window for `settings` on `monitor` (`GLimp_SetMode`).
#[must_use]
pub fn plan_window(settings: &VideoSettings, monitor: &MonitorTarget) -> WindowPlan {
    let (w, h) = mode_resolution(settings.mode, settings.custom, monitor.desktop);
    if settings.fullscreen {
        // `SDL_SetWindowDisplayMode` with `refresh_rate = r_displayRefresh`: the requested rate
        // when the monitor offers it at this size, else the highest.
        let refresh_hz = |m: &VideoMode| (m.refresh_rate_millihertz + 500) / 1000;
        let exclusive = (settings.mode != -2)
            .then(|| {
                let sized = || {
                    monitor
                        .video_modes
                        .iter()
                        .filter(|m| m.physical_size == UVec2::new(w, h))
                };
                sized()
                    .filter(|m| {
                        settings.display_refresh > 0 && refresh_hz(m) == settings.display_refresh
                    })
                    .max_by_key(|m| (m.refresh_rate_millihertz, m.bit_depth))
                    .or_else(|| sized().max_by_key(|m| (m.refresh_rate_millihertz, m.bit_depth)))
                    .copied()
            })
            .flatten();
        let mode = match exclusive {
            Some(vm) => WindowMode::Fullscreen(monitor.selection, VideoModeSelection::Specific(vm)),
            None => WindowMode::BorderlessFullscreen(monitor.selection),
        };
        return WindowPlan {
            mode,
            size: None,
            decorations: false,
            position: WindowPosition::Centered(monitor.selection),
        };
    }
    if settings.noborder {
        // Borderless mode always uses true borderless fullscreen (`_NET_WM_STATE_FULLSCREEN`):
        // a borderless window has no title bar or frame to drag or close, and fullscreen avoids
        // desktop panel struts shifting menus off-screen.
        return WindowPlan {
            mode: WindowMode::BorderlessFullscreen(monitor.selection),
            size: None,
            decorations: false,
            position: WindowPosition::At(monitor.origin),
        };
    }
    let position = match settings.position {
        Some(pos) if !settings.center => WindowPosition::At(pos),
        _ => WindowPosition::Centered(monitor.selection),
    };
    WindowPlan {
        mode: WindowMode::Windowed,
        size: Some((w, h)),
        decorations: true,
        position,
    }
}

/// Orders monitors like the display index of `r_windowLocation`: primary first, then by
/// position (left to right, top to bottom).
#[must_use]
pub fn order_monitors<T: Copy>(mut monitors: Vec<(T, IVec2, bool)>) -> Vec<T> {
    monitors.sort_by_key(|(_, pos, primary)| (!*primary, pos.x, pos.y));
    monitors.into_iter().map(|(t, _, _)| t).collect()
}

/// Resolves the [`order_monitors`] display index containing a window's physical rectangle
/// (window center first, then largest overlap, then top-left origin).
#[must_use]
pub fn monitor_index_for_rect(
    pos: IVec2,
    size: UVec2,
    monitors: &[(IVec2, UVec2, bool)],
) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    let ordered = order_monitors(
        monitors
            .iter()
            .enumerate()
            .map(|(i, &(m_pos, _, primary))| (i, m_pos, primary))
            .collect(),
    );
    let contains = |m_pos: IVec2, m_size: UVec2, pt: IVec2| -> bool {
        if m_size.x == 0 || m_size.y == 0 {
            return false;
        }
        let px = i64::from(pt.x);
        let py = i64::from(pt.y);
        let x0 = i64::from(m_pos.x);
        let y0 = i64::from(m_pos.y);
        px >= x0 && px < x0 + i64::from(m_size.x) && py >= y0 && py < y0 + i64::from(m_size.y)
    };
    let center = IVec2::new(
        pos.x.saturating_add((size.x / 2) as i32),
        pos.y.saturating_add((size.y / 2) as i32),
    );
    if let Some(idx) = ordered.iter().position(|&orig| {
        let (m_pos, m_size, _) = monitors[orig];
        contains(m_pos, m_size, center)
    }) {
        return Some(idx);
    }
    if size.x > 0 && size.y > 0 {
        let mut best: Option<(usize, u64)> = None;
        for (ordered_idx, &orig) in ordered.iter().enumerate() {
            let (m_pos, m_size, _) = monitors[orig];
            if m_size.x == 0 || m_size.y == 0 {
                continue;
            }
            let x0 = i64::from(pos.x).max(i64::from(m_pos.x));
            let y0 = i64::from(pos.y).max(i64::from(m_pos.y));
            let x1 = (i64::from(pos.x) + i64::from(size.x))
                .min(i64::from(m_pos.x) + i64::from(m_size.x));
            let y1 = (i64::from(pos.y) + i64::from(size.y))
                .min(i64::from(m_pos.y) + i64::from(m_size.y));
            if x1 > x0 && y1 > y0 {
                let area = (x1 - x0) as u64 * (y1 - y0) as u64;
                if best.is_none_or(|(_, best_area)| area > best_area) {
                    best = Some((ordered_idx, area));
                }
            }
        }
        if let Some((idx, _)) = best {
            return Some(idx);
        }
    }
    ordered.iter().position(|&orig| {
        let (m_pos, m_size, _) = monitors[orig];
        contains(m_pos, m_size, pos)
    })
}

/// An unconfirmed display change.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingConfirm {
    /// Cvar values before the change.
    pub previous: Vec<(String, String)>,
    /// `Time::elapsed_secs_f64` at which it reverts.
    pub deadline: f64,
}

/// Display apply / confirm state.
#[derive(Resource, Debug, Default)]
pub struct VideoState {
    /// Apply the cvars to the window on the next update.
    pub restart_requested: bool,
    /// Change awaiting confirmation.
    pub pending: Option<PendingConfirm>,
    /// Settings last applied.
    pub applied: Option<VideoSettings>,
    startup_done: bool,
    monitor_wait_frames: u32,
}

/// Current values of [`VIDEO_CVAR_NAMES`].
#[must_use]
pub fn snapshot_video_cvars(reg: &CvarRegistry) -> Vec<(String, String)> {
    VIDEO_CVAR_NAMES
        .iter()
        .map(|n| {
            (
                (*n).to_owned(),
                reg.get_str(n).unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

impl VideoState {
    /// `vid_restart` from a menu: applies the latched renderer cvars (`r_mode`, `r_fullscreen`,
    /// ...) like the console command and re-applies the window on the next update.
    pub fn request_vid_restart(&mut self, reg: &mut CvarRegistry) {
        let _ = crate::cmd::exec::apply_restart_latches(reg, "vid_restart");
        self.restart_requested = true;
    }

    /// Records the current display cvars, lets the caller change them, applies them now (a
    /// `vid_restart`, since the mode cvars are `CVAR_LATCH`) and arms the revert timer.
    pub fn begin_change(
        &mut self,
        reg: &mut CvarRegistry,
        previous: Vec<(String, String)>,
        now: f64,
    ) {
        let _ = crate::cmd::exec::apply_restart_latches(reg, "vid_restart");
        let changed = previous
            .iter()
            .any(|(k, v)| reg.get_str(k).unwrap_or_default() != v.as_str());
        if !changed {
            return;
        }
        // Keep the oldest snapshot if a change is already pending.
        let previous = self.pending.take().map_or(previous, |p| p.previous);
        self.pending = Some(PendingConfirm {
            previous,
            deadline: now + CONFIRM_SECONDS,
        });
        self.restart_requested = true;
    }

    /// Keeps the pending change.
    pub fn confirm(&mut self) {
        self.pending = None;
    }

    /// Restores the cvars of the pending change and re-applies them.
    pub fn revert(&mut self, reg: &mut CvarRegistry) {
        if let Some(p) = self.pending.take() {
            for (k, v) in &p.previous {
                let _ = reg.set(k, v);
            }
            self.request_vid_restart(reg);
        }
    }

    /// Reverts when the confirm timeout passed; returns `true` if it did.
    pub fn tick(&mut self, reg: &mut CvarRegistry, now: f64) -> bool {
        if self.pending.as_ref().is_some_and(|p| now >= p.deadline) {
            self.revert(reg);
            return true;
        }
        false
    }
}

/// Bevy plugin for display modes, `vid_restart` and the keep-settings prompt.
pub struct VideoSettingsPlugin;

impl Plugin for VideoSettingsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VideoState>()
            .add_message::<VidRestartEvent>()
            .add_message::<WindowResized>()
            .add_systems(Startup, register_video_cvars_and_commands_system)
            .add_systems(
                Update,
                (
                    vid_restart_command_system.after(CmdSystems::Execute),
                    video_confirm_timeout_system,
                    apply_video_settings_system,
                    track_window_location_system,
                    reconcile_window_physical_size_system,
                )
                    .chain(),
            )
            .add_systems(
                bevy_egui::EguiPrimaryContextPass,
                render_video_confirm_system,
            );
    }
}

fn cmd_dispatch_video(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// `Startup`: registers the display / settings cvars and `vid_restart`.
pub fn register_video_cvars_and_commands_system(
    cvars: Option<ResMut<CvarStore>>,
    registry: Option<ResMut<CommandRegistry>>,
) {
    if let Some(mut cvars) = cvars {
        register_video_cvars(&mut cvars.0);
        crate::ui::settings::register_settings_cvars(&mut cvars.0);
    }
    if let Some(mut registry) = registry
        && !registry.contains("vid_restart")
    {
        registry.add(
            "vid_restart",
            "Re-applies the display cvars (r_mode, r_fullscreen, r_noborder...).",
            cmd_dispatch_video,
        );
    }
}

fn vid_restart_command_system(
    mut reader: MessageReader<LocalCommandEvent>,
    mut state: ResMut<VideoState>,
) {
    for ev in reader.read() {
        if ev.name() == "vid_restart" {
            state.restart_requested = true;
        }
    }
}

fn video_confirm_timeout_system(
    time: Res<Time>,
    mut state: ResMut<VideoState>,
    mut cvars: ResMut<CvarStore>,
) {
    if state.pending.is_some() {
        state.tick(&mut cvars.0, time.elapsed_secs_f64());
    }
}

/// `Update`: applies the display cvars once the configs are loaded and on `vid_restart`.
pub fn apply_video_settings_system(
    mut state: ResMut<VideoState>,
    mut cvars: ResMut<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    mut vid_restart: MessageWriter<VidRestartEvent>,
) {
    let is_explicit_restart = state.applied.is_some();
    if !state.startup_done {
        if config.is_some_and(|c| !c.is_loaded()) {
            return;
        }
        state.startup_done = true;
        state.restart_requested = true;
        if VIDEO_CVAR_NAMES
            .iter()
            .any(|n| cvars.0.get(n).is_some_and(|c| c.latched_value().is_some()))
        {
            apply_latched_video_cvars(&mut cvars.0);
        }
    }
    if !state.restart_requested {
        return;
    }
    let Ok(mut window) = windows.single_mut() else {
        return;
    };
    // Monitors appear a few frames after startup; desktop mode needs their size.
    if monitors.is_empty() && state.monitor_wait_frames < 120 {
        state.monitor_wait_frames += 1;
        return;
    }
    state.restart_requested = false;

    let settings = VideoSettings::from_cvars(&cvars.0);
    let ordered = order_monitors(
        monitors
            .iter()
            .map(|(e, m, primary)| (e, m.physical_position, primary))
            .collect(),
    );
    let target = ordered
        .get(settings.monitor)
        .or_else(|| ordered.first())
        .and_then(|&e| monitors.get(e).ok())
        .map_or(
            MonitorTarget {
                selection: MonitorSelection::Current,
                origin: IVec2::ZERO,
                desktop: None,
                video_modes: Vec::new(),
            },
            |(e, m, _)| MonitorTarget {
                selection: MonitorSelection::Entity(e),
                origin: m.physical_position,
                desktop: Some((m.physical_width, m.physical_height)),
                video_modes: m.video_modes.clone(),
            },
        );
    let plan = plan_window(&settings, &target);
    info!(
        ?plan,
        mode = settings.mode,
        scale = settings.scale,
        "vid_restart: applying display mode"
    );
    // Only touch display-geometry fields that differ: any write marks the window changed and
    // unchanged values would still cost a swapchain / render-target reconfigure. Swapchain
    // presentation (`present_mode`, `desired_maximum_frame_latency`) is owned by
    // `input::pacing::apply_swap_interval_system` so `vid_restart` never fights VRR (#374).
    if window.mode != plan.mode {
        window.mode = plan.mode;
    }
    if window.decorations != plan.decorations {
        window.decorations = plan.decorations;
    }
    if let Some((w, h)) = plan.size
        && (window.physical_width(), window.physical_height()) != (w, h)
    {
        window.resolution.set_physical_resolution(w, h);
    }
    let scale_override =
        scale_factor_override_for(window.resolution.base_scale_factor(), settings.scale);
    if window.resolution.scale_factor_override() != scale_override {
        window.resolution.set_scale_factor_override(scale_override);
    }
    if matches!(plan.mode, WindowMode::Windowed) && window.position != plan.position {
        window.position = plan.position;
    }
    state.applied = Some(settings);
    if is_explicit_restart {
        vid_restart.write(VidRestartEvent);
    }
}

/// `Update`: keeps `r_windowLocation` up to date while windowed (`GLimp_Shutdown`).
pub fn track_window_location_system(
    mut moved: MessageReader<WindowMoved>,
    windows: Query<&Window, With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
    mut cvars: ResMut<CvarStore>,
) {
    let Some(ev) = moved.read().last() else {
        return;
    };
    let Ok(window) = windows.get(ev.window) else {
        return;
    };
    if window.mode != WindowMode::Windowed || !window.decorations {
        return;
    }
    let (saved_monitor, _, _) =
        parse_window_location(cvars.0.get_str("r_windowLocation").unwrap_or_default());
    let monitor_rects: Vec<(IVec2, UVec2, bool)> = monitors
        .iter()
        .map(|(_, m, primary)| (m.physical_position, m.physical_size(), primary))
        .collect();
    let monitor = monitor_index_for_rect(
        ev.position,
        UVec2::new(window.physical_width(), window.physical_height()),
        &monitor_rects,
    )
    .unwrap_or(saved_monitor);
    let value = format!(
        "{monitor},{},{}",
        ev.position.x.max(0),
        ev.position.y.max(0)
    );
    if cvars.0.get_str("r_windowLocation") != Some(value.as_str()) {
        let _ = cvars.0.set("r_windowLocation", &value);
    }
}

/// Frames [`reconcile_window_physical_size_system`] polls the live OS size every frame after the
/// requested window size or mode changed (window managers acknowledge a resize asynchronously).
const WINDOW_SIZE_SETTLE_FRAMES: u16 = 120;

/// Seconds between live OS size polls of a settled window.
const WINDOW_SIZE_POLL_INTERVAL_SECS: f64 = 0.25;

/// Poll pacing of [`reconcile_window_physical_size_system`].
#[derive(Debug, Default)]
pub struct WindowSizePoll {
    /// Requested physical size seen on the last windowed frame (`None` outside windowed mode).
    requested: Option<(u32, u32)>,
    /// Remaining frames polled unconditionally after `requested` changed.
    settle_frames: u16,
    /// Real time (seconds) of the next poll of a settled window.
    next_poll_secs: f64,
}

/// `Update`: reconciles [`Window::resolution`] with the live OS surface size when a window
/// manager (e.g., X11/Cinnamon panel struts) clamps a decorated window smaller than the requested
/// resolution without emitting a follow-up `ConfigureNotify` resize event.
///
/// Without this reconciliation, Bevy's `SurfaceConfiguration` stays at the unclamped requested
/// dimensions forever while Vulkan `vkAcquireNextImageKHR` returns `Outdated` every frame,
/// dropping frames to ~20 FPS.
///
/// Reading the live size is a synchronous server round trip on X11 (`XGetGeometry`), so it is
/// only polled every frame while it can matter: for [`WINDOW_SIZE_SETTLE_FRAMES`] after the
/// requested size or mode changed and while a mismatch is being confirmed. A settled window is
/// re-checked every [`WINDOW_SIZE_POLL_INTERVAL_SECS`] to catch a late silent clamp.
pub fn reconcile_window_physical_size_system(
    mut windows: Query<(Entity, &mut Window), With<PrimaryWindow>>,
    mut window_resized: MessageWriter<WindowResized>,
    time: Res<Time<Real>>,
    mut mismatch_frames: Local<u8>,
    mut poll: Local<WindowSizePoll>,
    _non_send: bevy::ecs::system::NonSendMarker,
) {
    let Ok((entity, mut window)) = windows.single_mut() else {
        return;
    };
    if window.mode != WindowMode::Windowed {
        *mismatch_frames = 0;
        poll.requested = None;
        return;
    }
    let requested = (window.physical_width(), window.physical_height());
    let now = time.elapsed_secs_f64();
    if poll.requested != Some(requested) {
        poll.requested = Some(requested);
        poll.settle_frames = WINDOW_SIZE_SETTLE_FRAMES;
    }
    if poll.settle_frames > 0 {
        poll.settle_frames -= 1;
    } else if *mismatch_frames == 0 && now < poll.next_poll_secs {
        return;
    }
    poll.next_poll_secs = now + WINDOW_SIZE_POLL_INTERVAL_SECS;
    let actual = bevy::winit::WINIT_WINDOWS
        .with_borrow(|winit_windows| winit_windows.get_window(entity).map(|w| w.inner_size()));
    let Some(actual) = actual else {
        return;
    };
    if actual.width == 0 || actual.height == 0 {
        *mismatch_frames = 0;
        return;
    }
    let (cur_w, cur_h) = (window.physical_width(), window.physical_height());
    if (actual.width, actual.height) == (cur_w, cur_h) {
        *mismatch_frames = 0;
        return;
    }
    *mismatch_frames = mismatch_frames.saturating_add(1);
    // Allow 3 frames for normal async WM resize acknowledgements before correcting a clamp.
    if *mismatch_frames < 3 {
        return;
    }
    *mismatch_frames = 0;
    info!(
        requested_w = cur_w,
        requested_h = cur_h,
        actual_w = actual.width,
        actual_h = actual.height,
        "reconciling window resolution with OS drawable size"
    );
    window
        .resolution
        .set_physical_resolution(actual.width, actual.height);
    window_resized.write(WindowResized {
        window: entity,
        width: window.width(),
        height: window.height(),
    });
}

/// Keep-settings prompt (`vid_confirm.menu`).
pub fn render_video_confirm_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    mut state: ResMut<VideoState>,
    mut cvars: ResMut<CvarStore>,
) {
    let Some(deadline) = state.pending.as_ref().map(|p| p.deadline) else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let left = (deadline - time.elapsed_secs_f64()).max(0.0).ceil();
    let mut keep = ctx.input(|i| i.key_pressed(egui::Key::Enter));
    let mut revert = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = 360.0;
    let modal_frame =
        et_ingame_frame().fill(egui::Color32::from_rgba_premultiplied(12, 15, 13, 246));
    egui::Window::new("KEEP DISPLAY SETTINGS?")
        .id(egui::Id::new("etgold_video_confirm_window"))
        .title_bar(false)
        .frame(modal_frame)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            ui.set_width(modal_w - 14.0);
            et_titlebar(ui, "KEEP DISPLAY SETTINGS?", |_| {});
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(format!(
                    "Reverting to the previous display settings in {left} s."
                ))
                .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, "KEEP", egui::vec2(104.0, 24.0)).clicked() {
                    keep = true;
                }
                if et_cancel_button(ui, "REVERT", egui::vec2(104.0, 24.0)).clicked() {
                    revert = true;
                }
            });
        });
    if keep {
        state.confirm();
    } else if revert {
        state.revert(&mut cvars.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> MonitorTarget {
        MonitorTarget {
            selection: MonitorSelection::Index(0),
            origin: IVec2::new(1920, 0),
            desktop: Some((2560, 1440)),
            video_modes: vec![VideoMode {
                physical_size: UVec2::new(1024, 768),
                bit_depth: 32,
                refresh_rate_millihertz: 60_000,
            }],
        }
    }

    fn settings(text: &str) -> VideoSettings {
        let mut reg = CvarRegistry::new();
        register_video_cvars(&mut reg);
        for cmd in etgold_cvar::parse_cfg(text) {
            if let etgold_cvar::ConfigCommand::SetA { name, value }
            | etgold_cvar::ConfigCommand::Set { name, value } = cmd
            {
                reg.set(&name, &value).unwrap();
            }
        }
        // Startup applies the latched config values.
        apply_latched_video_cvars(&mut reg);
        VideoSettings::from_cvars(&reg)
    }

    #[test]
    fn r_mode_table_resolves_resolutions() {
        assert_eq!(mode_resolution(3, (1, 1), None), (640, 480));
        assert_eq!(mode_resolution(16, (1, 1), None), (1920, 1080));
        assert_eq!(mode_resolution(20, (1, 1), None), (3840, 2160));
        assert_eq!(mode_resolution(99, (1, 1), None), FALLBACK_RESOLUTION);
        assert_eq!(mode_resolution(-1, (1600, 900), None), (1600, 900));
        assert_eq!(mode_resolution(-1, (10, 10), None), (320, 240));
        assert_eq!(
            mode_resolution(-2, (1280, 720), Some((2560, 1440))),
            (2560, 1440)
        );
        assert_eq!(mode_resolution(-2, (1280, 720), None), (1280, 720));
        assert_eq!(mode_label(6), "Mode 6: 1024x768");
    }

    #[test]
    fn noborder_always_uses_borderless_fullscreen() {
        let plan = plan_window(&settings("seta r_mode -2\nseta r_noborder 1\n"), &monitor());
        assert_eq!(
            plan.mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
        );
        assert!(!plan.decorations);
        assert_eq!(plan.size, None);
        assert_eq!(plan.position, WindowPosition::At(IVec2::new(1920, 0)));

        // Matching the desktop resolution via a numbered mode with `r_noborder 1` uses
        // borderless fullscreen.
        let plan = plan_window(&settings("seta r_mode 18\nseta r_noborder 1\n"), &monitor());
        assert_eq!(
            plan.mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
        );
        assert_eq!(plan.size, None);

        // Smaller configured resolutions still promote to borderless fullscreen whenever
        // borderless mode (`r_noborder 1`) is enabled; only explicit windowed mode stays windowed.
        let plan = plan_window(
            &settings(
                "seta r_mode -1\nseta r_customwidth 1280\nseta r_customheight 720\nseta r_noborder 1\n",
            ),
            &monitor(),
        );
        assert_eq!(
            plan.mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
        );
        assert!(!plan.decorations);
        assert_eq!(plan.size, None);

        // Explicitly windowed mode (`r_fullscreen 0`, `r_noborder 0`) uses a decorated window.
        let plan = plan_window(
            &settings(
                "seta r_mode -1\nseta r_customwidth 1280\nseta r_customheight 720\nseta r_noborder 0\n",
            ),
            &monitor(),
        );
        assert_eq!(plan.mode, WindowMode::Windowed);
        assert!(plan.decorations);
        assert_eq!(plan.size, Some((1280, 720)));
    }

    #[test]
    fn r_display_refresh_picks_the_fullscreen_refresh_rate() {
        let mut target = monitor();
        target.video_modes = [60_000, 143_856, 120_000]
            .into_iter()
            .map(|refresh_rate_millihertz| VideoMode {
                physical_size: UVec2::new(1024, 768),
                bit_depth: 32,
                refresh_rate_millihertz,
            })
            .collect();
        let rate = |text: &str| match plan_window(&settings(text), &target).mode {
            WindowMode::Fullscreen(_, VideoModeSelection::Specific(vm)) => {
                vm.refresh_rate_millihertz
            }
            other => panic!("expected exclusive fullscreen, got {other:?}"),
        };
        let base = "seta r_mode 6\nseta r_fullscreen 1\n";
        assert_eq!(rate(base), 143_856, "0 = highest");
        assert_eq!(rate(&format!("{base}set r_displayRefresh 120\n")), 120_000);
        assert_eq!(rate(&format!("{base}set r_displayRefresh 144\n")), 143_856);
        assert_eq!(
            rate(&format!("{base}set r_displayRefresh 75\n")),
            143_856,
            "an unavailable rate falls back to the highest"
        );
        let mut reg = CvarRegistry::new();
        register_video_cvars(&mut reg);
        let flags = reg.get("r_displayRefresh").unwrap().flags();
        assert!(flags.contains(CvarFlags::LATCH) && !flags.contains(CvarFlags::ARCHIVE));
        let _ = reg.set("r_displayRefresh", "9999");
        apply_latched_video_cvars(&mut reg);
        assert_eq!(VideoSettings::from_cvars(&reg).display_refresh, 480);
    }

    #[test]
    fn fullscreen_and_windowed_plans() {
        let plan = plan_window(
            &settings("seta r_mode -2\nseta r_fullscreen 1\n"),
            &monitor(),
        );
        assert_eq!(
            plan.mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
        );
        let plan = plan_window(
            &settings("seta r_mode 6\nseta r_fullscreen 1\n"),
            &monitor(),
        );
        assert!(
            matches!(plan.mode, WindowMode::Fullscreen(_, VideoModeSelection::Specific(m)) if m.physical_size == UVec2::new(1024, 768))
        );
        let plan = plan_window(
            &settings("seta r_mode 3\nseta r_windowLocation \"1,100,50\"\n"),
            &monitor(),
        );
        assert_eq!(plan.size, Some((640, 480)));
        assert!(plan.decorations);
        assert_eq!(plan.position, WindowPosition::At(IVec2::new(100, 50)));
        let plan = plan_window(&settings(""), &monitor());
        assert_eq!(plan.size, Some((1280, 720)));
        assert_eq!(
            plan.position,
            WindowPosition::Centered(MonitorSelection::Index(0))
        );
        assert_eq!(parse_window_location("2,-1,-1"), (2, -1, -1));
        assert_eq!(parse_window_location("garbage"), (0, -1, -1));
        assert_eq!(
            order_monitors(vec![
                (1, IVec2::new(0, 0), false),
                (2, IVec2::new(-1920, 0), true),
                (3, IVec2::new(-1920, 0), false)
            ]),
            vec![2, 3, 1]
        );
    }

    #[test]
    fn unconfirmed_change_reverts_after_timeout() {
        let mut reg = CvarRegistry::new();
        register_video_cvars(&mut reg);
        let mut state = VideoState::default();
        let previous = snapshot_video_cvars(&reg);
        reg.set("r_mode", "6").unwrap();
        assert_eq!(
            reg.get_i32("r_mode"),
            Some(-1),
            "CVAR_LATCH until vid_restart"
        );
        state.begin_change(&mut reg, previous, 10.0);
        assert_eq!(
            reg.get_i32("r_mode"),
            Some(6),
            "the menu apply is a vid_restart"
        );
        assert!(state.restart_requested && state.pending.is_some());
        state.restart_requested = false;
        assert!(!state.tick(&mut reg, 10.0 + CONFIRM_SECONDS - 1.0));
        assert_eq!(reg.get_i32("r_mode"), Some(6));
        assert!(state.tick(&mut reg, 10.0 + CONFIRM_SECONDS));
        assert_eq!(reg.get_i32("r_mode"), Some(-1), "reverted");
        assert!(state.restart_requested);

        // Confirmed changes stay.
        let previous = snapshot_video_cvars(&reg);
        reg.set("r_mode", "16").unwrap();
        state.begin_change(&mut reg, previous, 0.0);
        state.confirm();
        assert!(!state.tick(&mut reg, 100.0));
        assert_eq!(reg.get_i32("r_mode"), Some(16));
    }

    #[test]
    fn r_scale_updates_window_scale_factor_and_emits_vid_restart_event() {
        assert_eq!(scale_factor_override_for(1.0, 1.0), None);
        assert_eq!(scale_factor_override_for(2.0, 1.5), Some(3.0));
        assert_eq!(scale_factor_override_for(1.0, 0.5), Some(0.5));
        assert_eq!(scale_factor_override_for(1.0, 0.01), Some(0.2));

        #[derive(Resource, Default)]
        struct RestartCount(usize);

        fn count_restarts(
            mut reader: MessageReader<VidRestartEvent>,
            mut count: ResMut<RestartCount>,
        ) {
            count.0 += reader.read().count();
        }

        let mut app = App::new();
        let mut store = CvarStore::default();
        register_video_cvars(&mut store.0);
        let initial = VideoSettings::from_cvars(&store.0);
        store.0.set("r_scale", "1.5").unwrap();
        let video_state = VideoState {
            startup_done: true,
            restart_requested: true,
            monitor_wait_frames: 120,
            applied: Some(initial),
            ..Default::default()
        };

        app.insert_resource(store)
            .insert_resource(video_state)
            .init_resource::<RestartCount>()
            .add_message::<VidRestartEvent>()
            .add_systems(
                Update,
                (apply_video_settings_system, count_restarts).chain(),
            );

        let win = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        app.update();

        let window = app.world().get::<Window>(win).unwrap();
        assert_eq!(window.resolution.scale_factor_override(), Some(1.5));
        assert_eq!(app.world().resource::<RestartCount>().0, 1);

        // Resetting r_scale back to 1.0 clears the override.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_scale", "1")
            .unwrap();
        app.world_mut()
            .resource_mut::<VideoState>()
            .restart_requested = true;
        app.update();
        let window = app.world().get::<Window>(win).unwrap();
        assert_eq!(window.resolution.scale_factor_override(), None);
        assert_eq!(app.world().resource::<RestartCount>().0, 2);
    }

    #[test]
    fn reapplying_unchanged_settings_leaves_the_window_untouched() {
        #[derive(Resource, Default)]
        struct WindowChanges(usize);

        fn record_window_changes(
            windows: Query<Ref<Window>, With<PrimaryWindow>>,
            mut changes: ResMut<WindowChanges>,
        ) {
            changes.0 += windows.iter().filter(|w| w.is_changed()).count();
        }

        let mut app = App::new();
        let mut store = CvarStore::default();
        register_video_cvars(&mut store.0);
        store.0.set("r_scale", "1.5").unwrap();
        app.insert_resource(store)
            .insert_resource(VideoState {
                startup_done: true,
                restart_requested: true,
                monitor_wait_frames: 120,
                ..Default::default()
            })
            .init_resource::<WindowChanges>()
            .add_message::<VidRestartEvent>()
            .add_systems(
                Update,
                (apply_video_settings_system, record_window_changes).chain(),
            );
        let win = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        app.update();
        let applied = app.world().get::<Window>(win).unwrap().clone();
        assert_eq!(applied.resolution.scale_factor_override(), Some(1.5));

        // `vid_restart` with the same cvars must not write a single window field.
        app.world_mut().resource_mut::<WindowChanges>().0 = 0;
        app.world_mut()
            .resource_mut::<VideoState>()
            .restart_requested = true;
        app.update();
        assert!(!app.world().resource::<VideoState>().restart_requested);
        assert_eq!(app.world().resource::<WindowChanges>().0, 0);
        let window = app.world().get::<Window>(win).unwrap();
        assert_eq!(window.mode, applied.mode);
        assert_eq!(window.position, applied.position);
        assert_eq!(window.resolution, applied.resolution);

        // A real change is still applied.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_scale", "1")
            .unwrap();
        app.world_mut()
            .resource_mut::<VideoState>()
            .restart_requested = true;
        app.update();
        assert_eq!(app.world().resource::<WindowChanges>().0, 1);
        let window = app.world().get::<Window>(win).unwrap();
        assert_eq!(window.resolution.scale_factor_override(), None);
    }

    #[test]
    fn monitor_index_and_vid_restart_preserve_vrr_swapchain_state() {
        let monitors = [
            (IVec2::new(1920, 0), UVec2::new(2560, 1440), false),
            (IVec2::new(0, 0), UVec2::new(1920, 1080), true),
        ];
        // `order_monitors` puts primary (index 0) first, secondary at index 1.
        assert_eq!(
            monitor_index_for_rect(IVec2::new(100, 100), UVec2::new(1280, 720), &monitors),
            Some(0)
        );
        assert_eq!(
            monitor_index_for_rect(IVec2::new(2100, 100), UVec2::new(1280, 720), &monitors),
            Some(1)
        );

        let mut app = App::new();
        let mut store = CvarStore::default();
        register_video_cvars(&mut store.0);
        store.0.set("r_scale", "1.25").unwrap();
        app.insert_resource(store)
            .insert_resource(VideoState {
                startup_done: true,
                restart_requested: true,
                monitor_wait_frames: 120,
                ..Default::default()
            })
            .add_message::<VidRestartEvent>()
            .add_systems(Update, apply_video_settings_system);

        let latency = std::num::NonZeroU32::new(1);
        let win = app
            .world_mut()
            .spawn((
                Window {
                    present_mode: bevy::window::PresentMode::AutoVsync,
                    desired_maximum_frame_latency: latency,
                    ..Default::default()
                },
                PrimaryWindow,
            ))
            .id();
        app.update();

        let window = app.world().get::<Window>(win).unwrap();
        assert_eq!(window.present_mode, bevy::window::PresentMode::AutoVsync);
        assert_eq!(window.desired_maximum_frame_latency, latency);
    }
}
