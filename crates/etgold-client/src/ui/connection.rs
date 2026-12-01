//! Connection lifecycle UI (#52): the connecting / loading screen (ET:Legacy `ui_loadpanel.c`:
//! challenge, connect, gamestate and loading stages with levelshot, hostname and briefing), and
//! the error / kick dialog, password prompt and server-full redirect confirmation
//! (`popup_errormessage.menu`, `popup_password.menu`, `popup_serverredirect.menu`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};

use crate::render::pipeline_warmup::{PipelineWarmupState, RenderPipelinesReady};
use crate::render::{LoadedMapAssets, MapLoadState, MapVfsResource};
use crate::ui::browser::fit_rect_preserving_aspect;
use crate::ui::state::UiScreen;
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_close_x_button, et_dossier_plate_frame, et_ingame_frame,
    et_limbo_frame, et_parchment_frame, et_primary_button, et_progress_bar, et_titlebar,
    label_quake_colored, paint_bevel_and_rivets, quake_colored_parchment_job,
};
use crate::ui::vfs_assets::{UiVfsImages, egui_texture, ensure_levelshot_loaded};

/// Handshake / loading stage shown on the connecting screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConnectStage {
    /// `getchallenge` sent (`CA_CONNECTING`).
    Challenging,
    /// `getinfo` handshake step (`CA_CHALLENGING_INFO`).
    ServerInfo,
    /// `connect` sent (`CA_CHALLENGING`).
    Connecting,
    /// Netchan up, waiting for `svc_gamestate` (`CA_CONNECTED`).
    Gamestate,
    /// Fetching missing `.pk3`s.
    Downloading,
    /// Loading the map (`CA_LOADING` / `CA_PRIMED`).
    Loading,
    /// Compiling map GPU shader pipelines / chunks (`PipelinesIdle`, #320).
    WarmingPipelines,
    /// In game behind the [`MapRevealCurtain`] until the world's pipelines settle. Display-only:
    /// the bridge's `connect_stage` never reports it.
    Finalizing,
}

impl ConnectStage {
    /// Stages in display order.
    pub const ALL: [Self; 8] = [
        Self::Challenging,
        Self::ServerInfo,
        Self::Connecting,
        Self::Gamestate,
        Self::Downloading,
        Self::Loading,
        Self::WarmingPipelines,
        Self::Finalizing,
    ];

    /// `ui_loadpanel.c` status text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Challenging => "Connecting to server...",
            Self::ServerInfo => "Querying server...",
            Self::Connecting => "Joining server...",
            Self::Gamestate => "Receiving gamestate...",
            Self::Downloading => "Downloading files...",
            Self::Loading => "Loading map...",
            Self::WarmingPipelines => "Preparing shaders & map chunks...",
            Self::Finalizing => "Finalizing map...",
        }
    }
}

/// Decoded levelshot pixels, turned into an egui texture by the render system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelshotImage {
    /// Map the image belongs to.
    pub map: String,
    /// `[width, height]`.
    pub size: [usize; 2],
    /// RGBA8 pixels.
    pub rgba: Vec<u8>,
}

/// Modal shown after a connection ends or needs user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionDialog {
    /// Disconnect / kick / error reason (`popupError`).
    Error {
        /// Dialog title.
        title: String,
        /// Reason text (may contain color codes).
        message: String,
    },
    /// Password prompt (`popupPassword`).
    Password {
        /// Server address without password.
        server: String,
        /// Rejection text (`Invalid password`), empty when prompted from the browser.
        message: String,
        /// Typed password.
        input: String,
    },
    /// Server-full redirect confirmation (`popupServerRedirect`).
    Redirect {
        /// Redirect target (`host:port[/password]`, without `et://`).
        target: String,
    },
}

/// Classifies a drop / rejection reason into the dialog `UI_SetActiveMenu(UIMENU_MAIN)` opens.
#[must_use]
pub fn classify_drop(reason: &str, server: &str) -> ConnectionDialog {
    let text = reason.trim();
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("invalid password") {
        return ConnectionDialog::Password {
            server: server.to_owned(),
            message: text.to_owned(),
            input: String::new(),
        };
    }
    if lower.starts_with("et://") && text.len() > 5 {
        return ConnectionDialog::Redirect {
            target: text[5..].to_owned(),
        };
    }
    let title = if lower.contains("kick") {
        "Kicked"
    } else if lower.contains("banned") {
        "Banned"
    } else if lower.contains("server is full") {
        "Server Full"
    } else if lower.contains("timed out") {
        "Connection Lost"
    } else if lower.contains("protocol") || lower.contains("update") {
        "Incompatible Server"
    } else if lower.contains("download") || lower.contains("missing") {
        "Download Failed"
    } else {
        "Disconnected"
    };
    ConnectionDialog::Error {
        title: title.to_owned(),
        message: text.to_owned(),
    }
}

/// `connect` target for `server` plus an optional password (`et://host:port/password`).
#[must_use]
pub fn connect_target(server: &str, password: Option<&str>) -> String {
    let server = server.trim();
    let bare = if server
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("et://"))
    {
        let rest = &server[5..];
        rest.split_once('/').map_or(rest, |(host, _)| host)
    } else {
        server
    };
    match password.map(str::trim).filter(|p| !p.is_empty()) {
        Some(pw) => format!("et://{bare}/{pw}"),
        None => bare.to_owned(),
    }
}

/// Connection screen view-model, filled by the bridge every frame.
#[derive(Resource, Debug, Default)]
pub struct ConnectionUiState {
    /// Server being joined (`cls.servername`, no password).
    pub server: String,
    /// Current stage, `None` when not connecting.
    pub stage: Option<ConnectStage>,
    /// Server hostname (browser row or `sv_hostname`), may contain color codes.
    pub hostname: String,
    /// Map being loaded.
    pub map: String,
    /// Map title (`.arena` `longname` or `CS_MESSAGE`).
    pub map_title: String,
    /// Mission briefing (`.arena` `briefing`).
    pub briefing: String,
    /// Levelshot for [`Self::map`].
    pub levelshot: Option<LevelshotImage>,
    /// Seconds since the connection attempt started.
    pub elapsed_secs: f64,
    /// Server message of the day (`g_motd`, `CS_MOTD`), may contain color codes.
    pub motd: String,
    /// `sv_pure` (systeminfo, else the browser's `getinfo` row); `None` while unknown.
    pub pure: Option<bool>,
    /// Open dialog.
    pub dialog: Option<ConnectionDialog>,
}

/// User actions from the connection screens, handled by the bridge.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub enum ConnectionUiAction {
    /// Abort the connection attempt (Esc / Abort) and return to the browser.
    Abort,
    /// Connect (password prompt, redirect, quick connect).
    Connect {
        /// Server address.
        server: String,
        /// Optional password.
        password: Option<String>,
    },
}

/// Seconds the reveal curtain takes to fade from the loading screen into the live world.
const REVEAL_FADE_SECS: f64 = 0.7;
/// Consecutive idle render frames before the world counts as settled: filters the one-frame idle
/// gaps between pipeline batches queued by newly activated cameras, HUD and models.
const REVEAL_SETTLE_FRAMES: u32 = 12;
/// Minimum wall time the pipeline cache must stay idle before the curtain lifts.
const REVEAL_SETTLE_SECS: f64 = 0.3;
/// Hard cap on holding the curtain so a material that keeps queueing pipelines cannot trap the
/// player behind the loading screen.
const REVEAL_MAX_HOLD_SECS: f64 = 15.0;

/// Reveal curtain lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum RevealPhase {
    /// No curtain.
    #[default]
    Inactive,
    /// Opaque, waiting for the world's render pipelines to settle.
    Holding {
        /// Hold start (real seconds).
        since: f64,
        /// Start of the current idle streak.
        idle_since: Option<f64>,
        /// Render frames in the current idle streak.
        idle_frames: u32,
        /// Last observed [`RenderPipelinesReady::frames_rendered`].
        last_frame: u64,
    },
    /// Fading out to reveal the world.
    Fading {
        /// Fade start (real seconds).
        since: f64,
    },
}

/// One frame of render-world readiness fed to [`MapRevealCurtain::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevealSample {
    /// [`RenderPipelinesReady::frames_rendered`].
    pub frames_rendered: u64,
    /// `true` while pipelines compile, the map loads, or map warmup proxies are pending.
    pub busy: bool,
    /// [`RenderPipelinesReady::waiting_pipelines`].
    pub waiting_pipelines: u32,
}

/// Loading-screen curtain kept over the world after `Connecting -> InGame` (#320 follow-up).
///
/// The connecting screen holds only while the primary camera warms map pipelines (capped at a few
/// seconds). Entering the game activates the sky portal, HUD, view weapon and player models, whose
/// pipelines compile over the next frames, so map chunks would pop in one by one. The curtain
/// keeps drawing the same loading screen above everything while all of that renders underneath,
/// then fades it out once the pipeline cache stays idle.
#[derive(Resource, Debug, Default)]
pub struct MapRevealCurtain {
    phase: RevealPhase,
    waiting: u32,
    peak_waiting: u32,
    progress: f32,
    opacity: f32,
    held_secs: f64,
}

impl MapRevealCurtain {
    /// Raises the opaque curtain at `now` (real seconds); `frames_rendered` seeds the idle streak.
    pub fn begin(&mut self, now: f64, frames_rendered: u64) {
        *self = Self {
            phase: RevealPhase::Holding {
                since: now,
                idle_since: None,
                idle_frames: 0,
                last_frame: frames_rendered,
            },
            opacity: 1.0,
            ..Self::default()
        };
    }

    /// Drops the curtain immediately (disconnect, back to a menu).
    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    /// `true` while the curtain draws anything.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.phase != RevealPhase::Inactive
    }

    /// `true` while fading out to the world.
    #[must_use]
    pub fn is_fading(&self) -> bool {
        matches!(self.phase, RevealPhase::Fading { .. })
    }

    /// Curtain opacity `[0.0, 1.0]`.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        self.opacity
    }

    /// Monotonic settle progress `[0.0, 1.0]`.
    #[must_use]
    pub const fn progress(&self) -> f32 {
        self.progress
    }

    /// Pipelines still compiling at the last sample.
    #[must_use]
    pub const fn waiting_pipelines(&self) -> u32 {
        self.waiting
    }

    /// Seconds since the curtain went up.
    #[must_use]
    pub const fn held_secs(&self) -> f64 {
        self.held_secs
    }

    /// Advances the curtain at `now` (real seconds).
    pub fn update(&mut self, now: f64, sample: RevealSample) {
        match self.phase {
            RevealPhase::Inactive => self.opacity = 0.0,
            RevealPhase::Holding {
                since,
                mut idle_since,
                mut idle_frames,
                last_frame,
            } => {
                let new_frames = sample.frames_rendered.saturating_sub(last_frame);
                self.held_secs = (now - since).max(0.0);
                self.waiting = sample.waiting_pipelines;
                self.peak_waiting = self.peak_waiting.max(sample.waiting_pipelines);
                if sample.busy {
                    idle_since = None;
                    idle_frames = 0;
                } else if new_frames > 0 {
                    idle_since.get_or_insert(now);
                    idle_frames =
                        idle_frames.saturating_add(u32::try_from(new_frames).unwrap_or(u32::MAX));
                }

                let compiled = if self.peak_waiting == 0 {
                    1.0
                } else {
                    1.0 - self.waiting as f32 / self.peak_waiting as f32
                };
                let settle = (idle_frames as f32 / REVEAL_SETTLE_FRAMES as f32).min(1.0);
                let target = if sample.busy {
                    0.85 * compiled
                } else {
                    0.85 + 0.15 * settle
                };
                self.progress = self.progress.max(target.clamp(0.0, 1.0));

                let settled = idle_frames >= REVEAL_SETTLE_FRAMES
                    && idle_since.is_some_and(|t| now - t >= REVEAL_SETTLE_SECS);
                let timed_out = self.held_secs >= REVEAL_MAX_HOLD_SECS;
                if settled || timed_out {
                    if !settled {
                        tracing::warn!(
                            waiting = self.waiting,
                            "map reveal curtain timed out with pipelines still compiling"
                        );
                    } else {
                        tracing::debug!(
                            held_secs = self.held_secs,
                            peak_pipelines = self.peak_waiting,
                            "map settled; revealing world"
                        );
                    }
                    self.progress = 1.0;
                    self.phase = RevealPhase::Fading { since: now };
                } else {
                    self.phase = RevealPhase::Holding {
                        since,
                        idle_since,
                        idle_frames,
                        last_frame: sample.frames_rendered,
                    };
                }
                self.opacity = 1.0;
            }
            RevealPhase::Fading { since } => {
                let t = ((now - since) / REVEAL_FADE_SECS).clamp(0.0, 1.0) as f32;
                // Smoothstep: eases out of the loading screen and into the world.
                self.opacity = 1.0 - t * t * (3.0 - 2.0 * t);
                if t >= 1.0 {
                    self.cancel();
                }
            }
        }
    }
}

/// `Update`: raises the [`MapRevealCurtain`] on `Connecting -> InGame` and lifts it once the
/// render world's pipeline cache stays idle. Headless worlds (no render frames) skip it.
#[allow(clippy::too_many_arguments)]
pub fn update_map_reveal_curtain_system(
    time: Res<Time<Real>>,
    screen: Res<State<UiScreen>>,
    mut curtain: ResMut<MapRevealCurtain>,
    pipelines_ready: Option<Res<RenderPipelinesReady>>,
    warmup: Option<Res<PipelineWarmupState>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    map_load: Option<Res<MapLoadState>>,
    mut prev_screen: Local<Option<UiScreen>>,
) {
    let current = *screen.get();
    let prev = prev_screen.replace(current);
    let frames_rendered = pipelines_ready
        .as_deref()
        .map_or(0, |r| r.frames_rendered());
    if current != UiScreen::InGame || frames_rendered == 0 {
        if curtain.is_visible() {
            curtain.cancel();
        }
        return;
    }
    let Some(ready) = pipelines_ready.as_deref() else {
        return;
    };
    let now = time.elapsed_secs_f64();
    if prev == Some(UiScreen::Connecting) {
        curtain.begin(now, frames_rendered);
    }
    if !curtain.is_visible() {
        return;
    }
    let bsp_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let busy = !ready.is_ready()
        || map_load.as_deref().is_some_and(MapLoadState::is_loading)
        || warmup
            .as_deref()
            .is_some_and(|w| w.is_map_warmup_pending(bsp_ptr));
    curtain.update(
        now,
        RevealSample {
            frames_rendered,
            busy,
            waiting_pipelines: ready.waiting_pipelines(),
        },
    );
}

/// Registers the connection screen state, actions, and renderer.
pub struct ConnectionUiPlugin;

impl Plugin for ConnectionUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ConnectionUiState>()
            .init_resource::<MapRevealCurtain>()
            .add_message::<ConnectionUiAction>()
            .add_systems(Update, update_map_reveal_curtain_system)
            .add_systems(
                EguiPrimaryContextPass,
                render_connection_ui_system
                    .after(super::browser::render_main_menu_and_browser_system),
            );
    }
}

/// `ui_loadpanel.c` pure server line (`"Pure Server"` / `"Unpure Server"`), `None` when unknown.
#[must_use]
pub const fn pure_status_text(pure: Option<bool>) -> Option<&'static str> {
    match pure {
        Some(true) => Some("Pure Server"),
        Some(false) => Some("Unpure Server"),
        None => None,
    }
}

/// Normalized loading progress `[0.0, 1.0]` for the ET:Legacy connecting progress bar.
#[must_use]
pub fn stage_progress(stage: Option<ConnectStage>) -> f32 {
    let Some(cur) = stage else {
        return 0.0;
    };
    let idx = ConnectStage::ALL
        .iter()
        .position(|s| *s == cur)
        .unwrap_or(0);
    (idx + 1) as f32 / ConnectStage::ALL.len() as f32
}

/// Draws the connecting / loading screen and the connection dialogs.
#[allow(clippy::too_many_arguments)]
pub fn render_connection_ui_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<ConnectionUiState>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut ui_images: Option<ResMut<UiVfsImages>>,
    curtain: Res<MapRevealCurtain>,
    mut actions: MessageWriter<ConnectionUiAction>,
    mut levelshot: Local<Option<(String, egui::TextureHandle)>>,
    mut password_focused: Local<bool>,
) {
    // Resolve VFS map levelshot (or vintage Europe campaign map fallback) before `ctx_mut()`.
    let mut vfs_levelshot: Option<(egui::TextureId, egui::Vec2)> = None;
    let mut camp_map_tex: Option<(egui::TextureId, egui::Vec2)> = None;
    let curtain_up = *screen.get() == UiScreen::InGame && curtain.is_visible();
    let loading_screen = *screen.get() == UiScreen::Connecting || curtain_up;
    if loading_screen {
        if state.levelshot.is_none()
            && !state.map.is_empty()
            && let (Some(vfs), Some(images), Some(ui_images)) = (
                vfs.as_deref(),
                images.as_deref_mut(),
                ui_images.as_deref_mut(),
            )
            && let Some(key) = ensure_levelshot_loaded(&vfs.vfs, &state.map, images, ui_images)
        {
            vfs_levelshot = egui_texture(&mut contexts, ui_images, &key);
        }
        if let Some(ui_images) = ui_images.as_deref() {
            camp_map_tex = egui_texture(&mut contexts, ui_images, "gfx/loading/camp_map");
        }
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    if loading_screen {
        if let Some(img) = &state.levelshot
            && levelshot.as_ref().is_none_or(|(map, _)| *map != img.map)
        {
            let color = egui::ColorImage::from_rgba_unmultiplied(img.size, &img.rgba);
            let handle = ctx.load_texture(
                format!("levelshot:{}", img.map),
                color,
                egui::TextureOptions::LINEAR,
            );
            *levelshot = Some((img.map.clone(), handle));
        }
        let preview_tex: Option<(egui::TextureId, egui::Vec2)> = levelshot
            .as_ref()
            .filter(|(map, _)| *map == state.map)
            .map(|(_, h)| (h.id(), h.size_vec2()))
            .or(vfs_levelshot)
            .or(camp_map_tex);
        let view = if curtain_up {
            LoadingView::curtain(&state, &curtain)
        } else {
            LoadingView::connecting(&state)
        };
        if render_connecting_screen(ctx, &state, preview_tex, &view) {
            actions.write(ConnectionUiAction::Abort);
        }
    }

    if state.dialog.is_some()
        && let Some(dialog) = state.dialog.as_mut()
    {
        let (close, action) = render_dialog(ctx, dialog, &mut password_focused);
        if let Some(action) = action {
            actions.write(action);
        }
        if close {
            state.dialog = None;
            *password_focused = false;
        }
    } else if *password_focused {
        *password_focused = false;
    }
}

/// Monospace parchment-log line honouring Quake `^` colour codes (`^7` renders as the dossier
/// ink; bright codes are darkened to stay legible on the light paper).
fn parchment_colored_label(ui: &mut egui::Ui, text: &str, size: f32) -> egui::Response {
    ui.label(quake_colored_parchment_job(
        text,
        egui::FontId::monospace(size),
        egui_colors::ET_PARCHMENT_TEXT,
    ))
}

/// Per-frame presentation of the loading screen: the regular connecting screen, or the map reveal
/// curtain held over the live world while it settles.
struct LoadingView {
    /// Stage driving the header, status line and progress label.
    stage: Option<ConnectStage>,
    /// Progress bar fill `[0.0, 1.0]`.
    progress: f32,
    /// Whole-screen opacity (`< 1.0` while the curtain fades into the world).
    opacity: f32,
    /// Seconds shown on the elapsed line.
    elapsed_secs: f64,
    /// Curtain details, `None` on the regular connecting screen.
    curtain: Option<CurtainView>,
}

/// Reveal-curtain specifics of [`LoadingView`].
#[derive(Clone, Copy)]
struct CurtainView {
    /// Render pipelines still queued or compiling.
    waiting_pipelines: u32,
    /// `true` once the world settled and the curtain is fading out.
    fading: bool,
}

impl LoadingView {
    fn connecting(state: &ConnectionUiState) -> Self {
        Self {
            stage: state.stage,
            progress: stage_progress(state.stage),
            opacity: 1.0,
            elapsed_secs: state.elapsed_secs,
            curtain: None,
        }
    }

    fn curtain(state: &ConnectionUiState, curtain: &MapRevealCurtain) -> Self {
        let base = stage_progress(Some(ConnectStage::WarmingPipelines));
        Self {
            stage: Some(ConnectStage::Finalizing),
            progress: base + (1.0 - base) * curtain.progress(),
            opacity: curtain.opacity(),
            elapsed_secs: state.elapsed_secs + curtain.held_secs(),
            curtain: Some(CurtainView {
                waiting_pipelines: curtain.waiting_pipelines(),
                fading: curtain.is_fading(),
            }),
        }
    }

    /// Accepts clicks / Escape only while fully opaque (never mid-fade).
    fn interactive(&self) -> bool {
        self.opacity >= 1.0
    }
}

/// Returns `true` when the user aborts.
fn render_connecting_screen(
    ctx: &egui::Context,
    state: &ConnectionUiState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
    view: &LoadingView,
) -> bool {
    // In game, Escape belongs to the in-game menu; the curtain keeps only its ABORT button.
    let mut abort = view.curtain.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let screen = ctx.content_rect();
    let frame = et_limbo_frame();
    let content = egui::vec2(
        (screen.width() - 48.0).clamp(580.0, 960.0),
        (screen.height() - 56.0).clamp(380.0, 620.0),
    );
    let panel_rect =
        egui::Rect::from_center_size(screen.center(), content + frame.total_margin().sum());

    let draw_panel = |ui: &mut egui::Ui| -> bool {
        let panel = frame.show(ui, |ui| {
            ui.set_min_size(content);
            ui.set_max_size(content);
            render_loading_panel(ui, state, levelshot, view)
        });
        paint_bevel_and_rivets(ui.painter(), panel.response.rect.shrink(1.0), true);
        panel.inner
    };

    if view.curtain.is_some() {
        // One layer holding backdrop + dossier so the whole loading screen fades as a unit to
        // reveal the settled world. `Tooltip` order: in-game HUD widgets paint raw `Foreground`
        // layers, which egui draws above `Foreground` areas.
        let shown = egui::Area::new(egui::Id::new("etgold_map_reveal_curtain"))
            .fixed_pos(screen.min)
            .order(egui::Order::Tooltip)
            .interactable(view.interactive())
            .show(ctx, |ui| {
                ui.multiply_opacity(view.opacity);
                ui.set_min_size(screen.size());
                ui.painter()
                    .rect_filled(screen, egui::CornerRadius::ZERO, egui::Color32::BLACK);
                ui.scope_builder(egui::UiBuilder::new().max_rect(panel_rect), draw_panel)
                    .inner
            });
        abort |= shown.inner;
    } else {
        egui::Area::new(egui::Id::new("etgold_connecting_backdrop"))
            .fixed_pos(screen.min)
            .order(egui::Order::Background)
            .interactable(false)
            .show(ctx, |ui| {
                ui.painter()
                    .rect_filled(screen, egui::CornerRadius::ZERO, egui::Color32::BLACK);
                ui.set_min_size(screen.size());
            });
        let shown = egui::Area::new(egui::Id::new("etgold_connecting_screen"))
            .fixed_pos(panel_rect.min)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                ui.scope_builder(egui::UiBuilder::new().max_rect(panel_rect), draw_panel)
                    .inner
            });
        abort |= shown.inner;
    }
    abort && view.interactive()
}

/// Dossier contents of the loading screen; returns `true` when ABORT is clicked.
#[allow(clippy::too_many_lines)]
fn render_loading_panel(
    ui: &mut egui::Ui,
    state: &ConnectionUiState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
    view: &LoadingView,
) -> bool {
    let mut abort = false;
    let header_title = match view.stage {
        Some(ConnectStage::Loading | ConnectStage::WarmingPipelines | ConnectStage::Finalizing) => {
            "LOADING MAP..."
        }
        Some(ConnectStage::Downloading) => "DOWNLOADING...",
        _ => "CONNECTING...",
    };
    let status_text = match view.curtain {
        Some(CurtainView { fading: true, .. }) => "Entering the battlefield...",
        _ => view.stage.map_or("Connecting...", ConnectStage::label),
    };

    // Classic W:ET `ui_loadpanel.c` dossier split:
    // Left (~63%): vintage Europe campaign map / map levelshot.
    // Right (~37%): riveted gunmetal side panel with dark navy-slate header, aged parchment log,
    // and recessed progress/control tray.
    let gap = 8.0;
    let total_w = ui.available_width();
    let total_h = ui.available_height();
    let left_w = ((total_w - gap) * 0.63).floor().max(260.0);
    let right_w = (total_w - gap - left_w).max(200.0);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;

        // Left pane: vintage Europe map or map levelshot inside a recessed dark bevel.
        let (map_rect, _) =
            ui.allocate_exact_size(egui::vec2(left_w, total_h), egui::Sense::hover());
        ui.painter()
            .rect_filled(map_rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
        if let Some((tex_id, nat_size)) = levelshot {
            let dst = fit_rect_preserving_aspect(map_rect.shrink(2.0), nat_size);
            ui.painter().image(
                tex_id,
                dst,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            let placeholder = if !state.map_title.is_empty() {
                etgold_cvar::strip_colors(&state.map_title)
            } else if !state.map.is_empty() {
                state.map.clone()
            } else {
                "WOLFENSTEIN: ENEMY TERRITORY".to_owned()
            };
            ui.painter().text(
                map_rect.center(),
                egui::Align2::CENTER_CENTER,
                placeholder,
                egui::FontId::monospace(15.0),
                egui_colors::ET_TEXT_HEADER,
            );
        }
        ui.painter().rect_stroke(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK),
            egui::StrokeKind::Inside,
        );

        // Right pane: riveted header plaque + parchment dossier log + recessed tray.
        ui.allocate_ui_with_layout(
            egui::vec2(right_w, total_h),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(right_w);

                // Riveted dark navy-slate `CONNECTING...` plaque (`camp_side`).
                let (hdr_rect, _) =
                    ui.allocate_exact_size(egui::vec2(right_w, 38.0), egui::Sense::hover());
                ui.painter().rect_filled(
                    hdr_rect,
                    egui::CornerRadius::ZERO,
                    egui_colors::ET_LOAD_HEADER_BG,
                );
                paint_bevel_and_rivets(ui.painter(), hdr_rect, true);
                ui.painter().text(
                    hdr_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    header_title,
                    egui::FontId::monospace(15.0),
                    egui_colors::ET_TEXT_HOVER,
                );

                ui.add_space(6.0);

                // Middle: aged parchment paper log (`#b2a492`) with dark typewriter ink.
                let bottom_tray_h = 92.0;
                let parchment_h = (ui.available_height() - bottom_tray_h - 6.0).max(120.0);
                et_parchment_frame().show(ui, |ui| {
                    let size =
                        egui::vec2((right_w - 16.0).max(120.0), (parchment_h - 12.0).max(100.0));
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    egui::ScrollArea::vertical()
                        .id_salt("etgold_connect_parchment")
                        .auto_shrink([false, false])
                        .show(ui, |ui| render_parchment_log(ui, state, view, status_text));
                });

                ui.add_space(6.0);

                // Bottom recessed gunmetal progress & abort tray.
                et_dossier_plate_frame().show(ui, |ui| {
                    ui.set_width((right_w - 14.0).max(120.0));
                    let frac = view.progress.clamp(0.0, 1.0);
                    et_progress_bar(
                        ui,
                        frac,
                        18.0,
                        egui::RichText::new(format!("{} ({:.0}%)", status_text, frac * 100.0))
                            .monospace()
                            .size(10.5),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if view.curtain.is_none() {
                            crate::ui::input_hints::render_input_hint(ui, "ESCAPE", "Cancel", 11.0);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_cancel_button(ui, "ABORT", egui::vec2(88.0, 22.0)).clicked() {
                                abort = true;
                            }
                        });
                    });
                });
            },
        );
    });
    abort
}

/// Parchment log of the loading screen: server, hostname, map, purity, MOTD, live status and
/// briefing.
fn render_parchment_log(
    ui: &mut egui::Ui,
    state: &ConnectionUiState,
    view: &LoadingView,
    status_text: &str,
) {
    if !state.server.is_empty() {
        ui.label(
            egui::RichText::new("Connecting to:")
                .monospace()
                .size(11.5)
                .strong()
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
        ui.label(
            egui::RichText::new(format!("  {}", state.server))
                .monospace()
                .size(11.5)
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
        ui.add_space(4.0);
    }
    if !state.hostname.is_empty() {
        parchment_colored_label(ui, &state.hostname, 11.5);
        ui.add_space(4.0);
    }
    let map_label = if !state.map_title.is_empty() {
        state.map_title.as_str()
    } else {
        state.map.as_str()
    };
    if !map_label.is_empty() {
        parchment_colored_label(ui, &format!("Map: {map_label}"), 11.5);
    }
    if let Some(pure_line) = pure_status_text(state.pure) {
        ui.label(
            egui::RichText::new(pure_line)
                .monospace()
                .size(11.0)
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );
    }
    if !state.motd.trim().is_empty() {
        ui.add_space(4.0);
        parchment_colored_label(ui, state.motd.trim(), 11.0);
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(
            egui::RichText::new(status_text)
                .monospace()
                .size(11.5)
                .strong()
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
        if !view.curtain.is_some_and(|c| c.fading) {
            ui.add(
                egui::Spinner::new()
                    .size(11.0)
                    .color(egui_colors::ET_PARCHMENT_TEXT),
            );
        }
    });
    if view.elapsed_secs >= 2.0 {
        ui.label(
            egui::RichText::new(format!("Elapsed: {:.0}s", view.elapsed_secs))
                .monospace()
                .size(10.5)
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );
    }
    let slow_handshake = view.elapsed_secs >= 6.0
        && !matches!(
            view.stage,
            Some(ConnectStage::Loading | ConnectStage::WarmingPipelines | ConnectStage::Finalizing)
        );
    if let Some(curtain) = view.curtain {
        let detail = if curtain.fading {
            "World ready.".to_owned()
        } else if curtain.waiting_pipelines > 0 {
            format!(
                "Compiling {} shader pipeline{}...",
                curtain.waiting_pipelines,
                if curtain.waiting_pipelines == 1 {
                    ""
                } else {
                    "s"
                }
            )
        } else {
            "Settling map geometry...".to_owned()
        };
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(detail)
                .monospace()
                .size(11.0)
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );
    } else if view.stage == Some(ConnectStage::Downloading) {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Fetching required server archives...")
                .monospace()
                .size(11.0)
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
    } else if slow_handshake && !state.server.is_empty() {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!("Awaiting response from {}...", state.server))
                .monospace()
                .size(11.0)
                .color(egui_colors::ET_PARCHMENT_MUTED),
        );
    }
    if !state.briefing.trim().is_empty() {
        ui.add_space(6.0);
        parchment_colored_label(ui, state.briefing.trim(), 10.5);
    }
}

/// Returns `(close, action)`.
fn render_dialog(
    ctx: &egui::Context,
    dialog: &mut ConnectionDialog,
    password_focused: &mut bool,
) -> (bool, Option<ConnectionUiAction>) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut action = None;
    let title = match dialog {
        ConnectionDialog::Error { title, .. } => title.to_uppercase(),
        ConnectionDialog::Password { .. } => "PASSWORD REQUIRED".to_owned(),
        ConnectionDialog::Redirect { .. } => "SERVER FULL".to_owned(),
    };
    let max_w = (ctx.content_rect().width() - 24.0).clamp(300.0, 440.0);
    egui::Window::new(title.as_str())
        .id(egui::Id::new("connection_dialog"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(max_w)
        .max_width(max_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &title, |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            match dialog {
                ConnectionDialog::Error { message, .. } => {
                    label_quake_colored(ui, message);
                    ui.add_space(10.0);
                    if et_primary_button(ui, "OK", egui::vec2(96.0, 24.0)).clicked()
                        || ui.input(|i| i.key_pressed(egui::Key::Enter))
                    {
                        close = true;
                    }
                }
                ConnectionDialog::Password {
                    server,
                    message,
                    input,
                } => {
                    if !message.is_empty() {
                        ui.label(egui::RichText::new(&*message).color(egui_colors::ACCENT_CRIMSON));
                    }
                    ui.label(format!("Enter the password for {server}:"));
                    ui.add_space(4.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(input)
                            .password(true)
                            .desired_width(ui.available_width().max(180.0)),
                    );
                    if !*password_focused {
                        resp.request_focus();
                        *password_focused = true;
                    }
                    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, "CONNECT", egui::vec2(104.0, 24.0)).clicked()
                            || enter
                        {
                            action = Some(ConnectionUiAction::Connect {
                                server: server.clone(),
                                password: Some(input.clone()),
                            });
                            close = true;
                        }
                        if et_cancel_button(ui, "CANCEL", egui::vec2(92.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                }
                ConnectionDialog::Redirect { target } => {
                    ui.label("The server is full and redirects you to:");
                    ui.label(egui::RichText::new(&*target).monospace().strong());
                    ui.add_space(10.0);
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, "CONNECT", egui::vec2(104.0, 24.0)).clicked()
                            || enter
                        {
                            let (server, password) = target
                                .split_once('/')
                                .map_or((target.as_str(), None), |(s, p)| (s, Some(p.to_owned())));
                            action = Some(ConnectionUiAction::Connect {
                                server: server.to_owned(),
                                password,
                            });
                            close = true;
                        }
                        if et_cancel_button(ui, "CANCEL", egui::vec2(92.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
    (close, action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_password_opens_the_password_prompt() {
        assert_eq!(
            classify_drop("Invalid password", "1.2.3.4:27960"),
            ConnectionDialog::Password {
                server: "1.2.3.4:27960".to_owned(),
                message: "Invalid password".to_owned(),
                input: String::new(),
            }
        );
    }

    #[test]
    fn server_full_redirect_asks_for_confirmation() {
        assert_eq!(
            classify_drop("et://10.0.0.1:27961", "x"),
            ConnectionDialog::Redirect {
                target: "10.0.0.1:27961".to_owned()
            }
        );
    }

    #[test]
    fn kick_ban_full_and_timeout_reasons_get_titles() {
        let title = |reason: &str| match classify_drop(reason, "x") {
            ConnectionDialog::Error { title, message } => {
                assert_eq!(message, reason.trim());
                title
            }
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(title("You have been kicked by the Admin\n"), "Kicked");
        assert_eq!(title("You are banned from this server."), "Banned");
        assert_eq!(title("Server is full."), "Server Full");
        assert_eq!(title("Server connection timed out."), "Connection Lost");
        assert_eq!(title("Map restarted"), "Disconnected");
    }

    #[test]
    fn connect_target_embeds_passwords_as_et_urls() {
        assert_eq!(connect_target("1.2.3.4:27960", None), "1.2.3.4:27960");
        assert_eq!(connect_target("1.2.3.4:27960", Some("  ")), "1.2.3.4:27960");
        assert_eq!(
            connect_target("1.2.3.4:27960", Some("secret")),
            "et://1.2.3.4:27960/secret"
        );
        assert_eq!(
            connect_target("et://[::1]:27960/old", Some("new")),
            "et://[::1]:27960/new"
        );
    }

    #[test]
    fn stage_progress_advances_monotonically_to_one() {
        assert_eq!(stage_progress(None), 0.0);
        let mut prev = 0.0;
        for stage in ConnectStage::ALL {
            let p = stage_progress(Some(stage));
            assert!(p > prev && p <= 1.0);
            prev = p;
        }
        assert!((prev - 1.0).abs() < 1e-4);
    }

    fn sample(frames_rendered: u64, busy: bool, waiting_pipelines: u32) -> RevealSample {
        RevealSample {
            frames_rendered,
            busy,
            waiting_pipelines,
        }
    }

    #[test]
    fn reveal_curtain_holds_while_compiling_then_fades_into_the_world() {
        let mut curtain = MapRevealCurtain::default();
        assert!(!curtain.is_visible());
        curtain.begin(10.0, 100);
        assert!(curtain.is_visible() && curtain.opacity() == 1.0);

        // Newly activated cameras queue pipelines: stays opaque, progress tracks compilation.
        curtain.update(10.1, sample(101, true, 40));
        curtain.update(10.2, sample(102, true, 10));
        assert!(!curtain.is_fading() && curtain.opacity() == 1.0);
        let mid = curtain.progress();
        assert!(mid > 0.0 && mid < 0.85);

        // One idle frame between batches does not lift the curtain.
        curtain.update(10.25, sample(103, false, 0));
        curtain.update(10.3, sample(104, true, 5));
        assert!(!curtain.is_fading());
        assert!(curtain.progress() >= mid, "progress never moves backwards");

        // A sustained idle streak (frames and wall time) settles the world.
        let mut frame = 104;
        let mut now = 10.3;
        while !curtain.is_fading() {
            frame += 1;
            now += 0.03;
            curtain.update(now, sample(frame, false, 0));
            assert!(now < 11.5, "curtain never settled");
        }
        assert!(now - 10.3 >= REVEAL_SETTLE_SECS);
        assert!((curtain.progress() - 1.0).abs() < 1e-6);

        curtain.update(now + REVEAL_FADE_SECS * 0.5, sample(frame + 1, false, 0));
        assert!(curtain.opacity() > 0.0 && curtain.opacity() < 1.0);
        curtain.update(now + REVEAL_FADE_SECS + 0.01, sample(frame + 2, false, 0));
        assert!(!curtain.is_visible() && curtain.opacity() == 0.0);
    }

    #[test]
    fn reveal_curtain_gives_up_after_the_hold_cap() {
        let mut curtain = MapRevealCurtain::default();
        curtain.begin(0.0, 1);
        curtain.update(1.0, sample(2, true, 3));
        assert!(!curtain.is_fading());
        curtain.update(REVEAL_MAX_HOLD_SECS + 0.01, sample(3, true, 3));
        assert!(curtain.is_fading());
    }

    #[test]
    fn reveal_curtain_ignores_idle_time_without_rendered_frames() {
        let mut curtain = MapRevealCurtain::default();
        curtain.begin(0.0, 50);
        // Render world stalled (no new frames): idle wall time alone must not settle.
        curtain.update(2.0, sample(50, false, 0));
        curtain.update(4.0, sample(50, false, 0));
        assert!(!curtain.is_fading());
    }

    #[test]
    fn pure_status_line_matches_ui_loadpanel() {
        assert_eq!(pure_status_text(Some(true)), Some("Pure Server"));
        assert_eq!(pure_status_text(Some(false)), Some("Unpure Server"));
        assert_eq!(pure_status_text(None), None);
        let state = ConnectionUiState::default();
        assert!(state.motd.is_empty() && state.pure.is_none());
    }
}
