//! Display mode cvars and `vid_restart` (#89), after ET:Legacy `src/sdl/sdl_glimp.c`
//! (`GLimp_SetMode`, `glimp_vidModes`, `r_windowLocation`).
//!
//! - `r_mode` picks a resolution: `-2` = desktop, `-1` = `r_customwidth` x `r_customheight`,
//!   `0..=20` = [`VID_MODES`].
//! - `r_fullscreen 1` gives exclusive fullscreen (borderless at desktop resolution for
//!   `r_mode -2`); otherwise a window, borderless with `r_noborder 1`.
//! - `r_windowLocation "<monitor>,<x>,<y>"` selects the monitor and keeps the window position
//!   (`-1` = centred); `r_centerWindow 1` always centres.
//! - The window is (re)configured once the configs have run and on every `vid_restart`.
//!   Changes made from the Settings Display tab revert after [`CONFIRM_SECONDS`] unless kept.

use bevy::prelude::*;
use bevy::window::{
    Monitor, MonitorSelection, PrimaryMonitor, PrimaryWindow, VideoMode, VideoModeSelection,
    WindowMode, WindowMoved, WindowPosition,
};
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::config::ConfigState;
use crate::ui::state::CvarStore;
use crate::ui::theme::egui_colors;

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
    "r_windowLocation",
    "r_scale",
];

/// `(name, default, flags)` of the display cvars. ETGold keeps its 1280x720 window by default
/// (ET:Legacy defaults to `r_mode -2`, `r_fullscreen 1`).
pub const VIDEO_CVARS: &[(&str, &str, CvarFlags)] = &[
    ("r_mode", "-1", CvarFlags::ARCHIVE.union(CvarFlags::UNSAFE)),
    ("r_customwidth", "1280", CvarFlags::ARCHIVE),
    ("r_customheight", "720", CvarFlags::ARCHIVE),
    ("r_fullscreen", "0", CvarFlags::ARCHIVE),
    ("r_noborder", "0", CvarFlags::ARCHIVE_ND),
    ("r_centerWindow", "0", CvarFlags::ARCHIVE),
    ("r_displayRefresh", "0", CvarFlags::empty()),
    ("r_windowLocation", "0,-1,-1", CvarFlags::ARCHIVE),
    ("r_scale", "1", CvarFlags::ARCHIVE),
];

/// Registers [`VIDEO_CVARS`], keeping values already set by configs or `+set`.
pub fn register_video_cvars(reg: &mut CvarRegistry) {
    for (name, default, flags) in VIDEO_CVARS {
        let _ = reg.register(name, default, *flags);
    }
}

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
        Self {
            mode: int("r_mode", -1),
            custom: (dim("r_customwidth", 1280), dim("r_customheight", 720)),
            fullscreen: int("r_fullscreen", 0) != 0,
            noborder: int("r_noborder", 0) != 0,
            center: int("r_centerWindow", 0) != 0,
            monitor,
            position: (x >= 0 && y >= 0).then_some(IVec2::new(x, y)),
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
        let exclusive = (settings.mode != -2)
            .then(|| {
                monitor
                    .video_modes
                    .iter()
                    .filter(|m| m.physical_size == UVec2::new(w, h))
                    .max_by_key(|m| (m.refresh_rate_millihertz, m.bit_depth))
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
    let fills_desktop = settings.mode == -2 && settings.noborder;
    let position = if fills_desktop {
        WindowPosition::At(monitor.origin)
    } else {
        match settings.position {
            Some(pos) if !settings.center => WindowPosition::At(pos),
            _ => WindowPosition::Centered(monitor.selection),
        }
    };
    WindowPlan {
        mode: WindowMode::Windowed,
        size: Some((w, h)),
        decorations: !settings.noborder,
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
    /// Records the current display cvars, lets the caller change them, applies them now and
    /// arms the revert timer.
    pub fn begin_change(&mut self, reg: &CvarRegistry, previous: Vec<(String, String)>, now: f64) {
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
            self.restart_requested = true;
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
            .add_systems(Startup, register_video_cvars_and_commands_system)
            .add_systems(
                Update,
                (
                    vid_restart_command_system.after(CmdSystems::Execute),
                    video_confirm_timeout_system,
                    apply_video_settings_system,
                    track_window_location_system,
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
    cvars: Res<CvarStore>,
    config: Option<Res<ConfigState>>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    monitors: Query<(Entity, &Monitor, Has<PrimaryMonitor>)>,
) {
    if !state.startup_done {
        if config.is_some_and(|c| !c.is_loaded()) {
            return;
        }
        state.startup_done = true;
        state.restart_requested = true;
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
        "vid_restart: applying display mode"
    );
    window.mode = plan.mode;
    window.decorations = plan.decorations;
    if let Some((w, h)) = plan.size {
        window.resolution.set_physical_resolution(w, h);
    }
    window.position = plan.position;
    state.applied = Some(settings);
}

/// `Update`: keeps `r_windowLocation` up to date while windowed (`GLimp_Shutdown`).
pub fn track_window_location_system(
    mut moved: MessageReader<WindowMoved>,
    windows: Query<&Window, With<PrimaryWindow>>,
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
    let (monitor, _, _) =
        parse_window_location(cvars.0.get_str("r_windowLocation").unwrap_or_default());
    let value = format!(
        "{monitor},{},{}",
        ev.position.x.max(0),
        ev.position.y.max(0)
    );
    if cvars.0.get_str("r_windowLocation") != Some(value.as_str()) {
        let _ = cvars.0.set("r_windowLocation", &value);
    }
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
    let mut keep = false;
    let mut revert = false;
    egui::Window::new("KEEP DISPLAY SETTINGS?")
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(format!(
                "Reverting to the previous display settings in {left} s."
            ));
            ui.horizontal(|ui| {
                keep = ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Keep")
                                .strong()
                                .color(egui_colors::BG_DARK),
                        )
                        .fill(egui_colors::ACCENT_GOLD),
                    )
                    .clicked();
                revert = ui.button("Revert").clicked();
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
    fn desktop_mode_with_noborder_is_a_borderless_desktop_window() {
        let plan = plan_window(&settings("seta r_mode -2\nseta r_noborder 1\n"), &monitor());
        assert_eq!(plan.mode, WindowMode::Windowed);
        assert!(!plan.decorations);
        assert_eq!(plan.size, Some((2560, 1440)));
        assert_eq!(plan.position, WindowPosition::At(IVec2::new(1920, 0)));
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
        state.begin_change(&reg, previous, 10.0);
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
        state.begin_change(&reg, previous, 0.0);
        state.confirm();
        assert!(!state.tick(&mut reg, 100.0));
        assert_eq!(reg.get_i32("r_mode"), Some(16));
    }
}
