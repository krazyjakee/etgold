//! Connection lifecycle UI: the connecting / loading screen (ET:Legacy `ui_loadpanel.c`:
//! challenge, connect, gamestate and loading stages with levelshot, hostname and briefing), and
//! the error / kick dialog, password prompt and server-full redirect confirmation
//! (`popup_errormessage.menu`, `popup_password.menu`, `popup_serverredirect.menu`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};

use crate::i18n::{tr, tr_fmt, tr_n, tr_noop};
use crate::render::bsp_loader::MapLoadStep;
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

mod reveal;

pub use reveal::MapRevealCurtain;
use reveal::update_map_reveal_curtain_system;
#[cfg(test)]
use reveal::{REVEAL_FADE_SECS, REVEAL_MAX_HOLD_SECS, REVEAL_SETTLE_SECS, RevealSample};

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
    /// Compiling map GPU shader pipelines / chunks (`PipelinesIdle`).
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
            Self::Challenging => tr_noop("Connecting to server..."),
            Self::ServerInfo => tr_noop("Querying server..."),
            Self::Connecting => tr_noop("Joining server..."),
            Self::Gamestate => tr_noop("Receiving gamestate..."),
            Self::Downloading => tr_noop("Downloading files..."),
            Self::Loading => tr_noop("Loading map..."),
            Self::WarmingPipelines => tr_noop("Preparing shaders & map chunks..."),
            Self::Finalizing => tr_noop("Finalizing map..."),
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
        tr_noop("Kicked")
    } else if lower.contains("banned") {
        tr_noop("Banned")
    } else if lower.contains("last anti-cheat notice:") || lower.contains("nxac violation") {
        tr_noop("Anti-Cheat Rejection")
    } else if lower.contains("server is full") {
        tr_noop("Server Full")
    } else if lower.contains("timed out") || lower.contains("lost connection") {
        tr_noop("Connection Lost")
    } else if lower.contains("nxac") || lower.contains("anti-cheat") || lower.contains("anticheat")
    {
        tr_noop("Anti-Cheat Rejection")
    } else if lower.contains("protocol") || lower.contains("update") {
        tr_noop("Incompatible Server")
    } else if lower.contains("download") || lower.contains("missing") {
        tr_noop("Download Failed")
    } else {
        tr_noop("Disconnected")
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
        Some(true) => Some(tr_noop("Pure Server")),
        Some(false) => Some(tr_noop("Unpure Server")),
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
    map_load: Option<Res<MapLoadState>>,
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
            LoadingView::connecting(&state, map_load.as_deref().map(MapLoadState::step))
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
    map_step: Option<MapLoadStep>,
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

/// Subdivide the interval between downloads and shader warmup by actual loader milestones.
/// The weights are estimates. Only completed model paths and uploaded bytes move the bar
/// within a batch, regardless of how long the batch takes.
fn map_step_progress(step: MapLoadStep) -> f32 {
    let fraction = |done: usize, total: usize| done.min(total) as f32 / total.max(1) as f32;
    let portion = match step {
        MapLoadStep::Reading => 0.0,
        MapLoadStep::Terrain => 0.1,
        MapLoadStep::Materials => 0.2,
        MapLoadStep::Geometry => 0.35,
        MapLoadStep::Textures => 0.45,
        MapLoadStep::Scenery { done, total } => 0.5 + 0.32 * fraction(done, total),
        MapLoadStep::Upload { bytes, total } => 0.82 + 0.1 * fraction(bytes, total),
        MapLoadStep::Assembling => 0.95,
    };
    let start = stage_progress(Some(ConnectStage::Downloading));
    let end = stage_progress(Some(ConnectStage::WarmingPipelines));
    start + (end - start) * portion
}

fn map_step_label(step: MapLoadStep) -> String {
    match step {
        MapLoadStep::Reading => tr("Reading map..."),
        MapLoadStep::Terrain => tr("Loading terrain..."),
        MapLoadStep::Materials => tr("Preparing terrain materials..."),
        MapLoadStep::Geometry => tr("Building map geometry..."),
        MapLoadStep::Textures => tr("Preparing map textures..."),
        MapLoadStep::Scenery { done, total } => tr_fmt(
            "Preparing scenery (%s/%s)",
            &[&done.to_string(), &total.to_string()],
        ),
        MapLoadStep::Upload { .. } => tr("Uploading textures..."),
        MapLoadStep::Assembling => tr("Assembling world..."),
    }
}

impl LoadingView {
    fn connecting(state: &ConnectionUiState, step: Option<MapLoadStep>) -> Self {
        let map_step = step.filter(|_| state.stage == Some(ConnectStage::Loading));
        let progress = map_step.map_or_else(|| stage_progress(state.stage), map_step_progress);
        Self {
            stage: state.stage,
            map_step,
            progress,
            opacity: 1.0,
            elapsed_secs: state.elapsed_secs,
            curtain: None,
        }
    }

    fn curtain(state: &ConnectionUiState, curtain: &MapRevealCurtain) -> Self {
        let base = stage_progress(Some(ConnectStage::WarmingPipelines));
        Self {
            stage: Some(ConnectStage::Finalizing),
            map_step: None,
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
    let escape = view.curtain.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape));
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

    // Keep the same area ID so egui reuses its measured size on the first in-game frame.
    // Changing layer order can restart egui's fade-in, so only the curtain drives opacity.
    let order = if view.curtain.is_some() {
        egui::Order::Tooltip // Above the HUD's raw Foreground layers.
    } else {
        egui::Order::Middle // Below connection dialogs.
    };
    let shown = egui::Area::new(egui::Id::new("etgold_connecting_screen"))
        .fixed_pos(screen.min)
        .order(order)
        .fade_in(false)
        .interactable(view.interactive())
        .show(ctx, |ui| {
            ui.multiply_opacity(view.opacity);
            ui.set_min_size(screen.size());
            ui.painter()
                .rect_filled(screen, egui::CornerRadius::ZERO, egui::Color32::BLACK);
            ui.scope_builder(egui::UiBuilder::new().max_rect(panel_rect), draw_panel)
                .inner
        });
    (escape || shown.inner) && view.interactive()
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
            tr("LOADING MAP...")
        }
        Some(ConnectStage::Downloading) => tr("DOWNLOADING..."),
        _ => tr("CONNECTING..."),
    };
    let status_text = match (view.curtain, view.map_step) {
        (Some(CurtainView { fading: true, .. }), _) => tr("Entering the battlefield..."),
        (_, Some(step)) => map_step_label(step),
        _ => view
            .stage
            .map_or_else(|| tr("Connecting..."), |stage| tr(stage.label())),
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
                etgold_cvar::strip_colors(crate::ui::map_label(&state.map_title))
            } else if !state.map.is_empty() {
                crate::ui::map_label(&state.map).to_owned()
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
                    &header_title,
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
                        .show(ui, |ui| render_parchment_log(ui, state, view, &status_text));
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
                            crate::ui::input_hints::render_input_hint(
                                ui,
                                "ESCAPE",
                                &tr("Cancel"),
                                11.0,
                            );
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_cancel_button(ui, &tr("ABORT"), egui::vec2(88.0, 22.0)).clicked()
                            {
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
            egui::RichText::new(tr("Connecting to:"))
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
        parchment_colored_label(
            ui,
            &tr_fmt("Map: %s", &[crate::ui::map_label(map_label)]),
            11.5,
        );
    }
    if let Some(pure_line) = pure_status_text(state.pure) {
        ui.label(
            egui::RichText::new(tr(pure_line))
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
        let secs = format!("{:.0}", view.elapsed_secs);
        ui.label(
            egui::RichText::new(tr_fmt("Elapsed: %ss", &[&secs]))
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
            tr("World ready.")
        } else if curtain.waiting_pipelines > 0 {
            tr_n(
                "Compiling %s shader pipeline...",
                "Compiling %s shader pipelines...",
                curtain.waiting_pipelines as usize,
            )
        } else {
            tr("Settling map geometry...")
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
            egui::RichText::new(tr("Fetching required server archives..."))
                .monospace()
                .size(11.0)
                .color(egui_colors::ET_PARCHMENT_TEXT),
        );
    } else if slow_handshake && !state.server.is_empty() {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(tr_fmt(
                "Awaiting response from %s...",
                &[state.server.as_str()],
            ))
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
        ConnectionDialog::Error { title, .. } => tr(title).to_uppercase(),
        ConnectionDialog::Password { .. } => tr("PASSWORD REQUIRED"),
        ConnectionDialog::Redirect { .. } => tr("SERVER FULL"),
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
                    if et_primary_button(ui, &tr("OK"), egui::vec2(96.0, 24.0)).clicked()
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
                    ui.label(tr_fmt("Enter the password for %s:", &[server.as_str()]));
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
                        if et_primary_button(ui, &tr("CONNECT"), egui::vec2(104.0, 24.0)).clicked()
                            || enter
                        {
                            action = Some(ConnectionUiAction::Connect {
                                server: server.clone(),
                                password: Some(input.clone()),
                            });
                            close = true;
                        }
                        if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(92.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                }
                ConnectionDialog::Redirect { target } => {
                    ui.label(tr("The server is full and redirects you to:"));
                    ui.label(egui::RichText::new(&*target).monospace().strong());
                    ui.add_space(10.0);
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.horizontal(|ui| {
                        if et_primary_button(ui, &tr("CONNECT"), egui::vec2(104.0, 24.0)).clicked()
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
                        if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(92.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
    (close, action)
}

#[cfg(test)]
mod tests;
