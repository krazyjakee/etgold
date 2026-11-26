//! Connection lifecycle UI (#52): the connecting / loading screen (ET:Legacy `ui_loadpanel.c`:
//! challenge, connect, gamestate and loading stages with levelshot, hostname and briefing), and
//! the error / kick dialog, password prompt and server-full redirect confirmation
//! (`popup_errormessage.menu`, `popup_password.menu`, `popup_serverredirect.menu`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};

use crate::render::MapVfsResource;
use crate::ui::browser::fit_rect_preserving_aspect;
use crate::ui::state::UiScreen;
use crate::ui::theme::{
    egui_colors, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow, et_titlebar,
    label_quake_colored,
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
}

impl ConnectStage {
    /// Stages in display order.
    pub const ALL: [Self; 6] = [
        Self::Challenging,
        Self::ServerInfo,
        Self::Connecting,
        Self::Gamestate,
        Self::Downloading,
        Self::Loading,
    ];

    /// `ui_loadpanel.c` status text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Challenging => "Awaiting challenge...",
            Self::ServerInfo => "Querying server info...",
            Self::Connecting => "Awaiting connection...",
            Self::Gamestate => "Awaiting gamestate...",
            Self::Downloading => "Downloading files...",
            Self::Loading => "Loading map...",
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

/// Registers the connection screen state, actions, and renderer.
pub struct ConnectionUiPlugin;

impl Plugin for ConnectionUiPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ConnectionUiState>()
            .add_message::<ConnectionUiAction>()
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
    mut actions: MessageWriter<ConnectionUiAction>,
    mut levelshot: Local<Option<(String, egui::TextureHandle)>>,
    mut password_focused: Local<bool>,
) {
    // Resolve VFS map levelshot before borrowing `ctx_mut()` so we can register its egui texture.
    let mut vfs_levelshot: Option<(egui::TextureId, egui::Vec2)> = None;
    if *screen.get() == UiScreen::Connecting
        && state.levelshot.is_none()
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

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    if *screen.get() == UiScreen::Connecting {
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
            .or(vfs_levelshot);
        if render_connecting_screen(ctx, &state, preview_tex) {
            actions.write(ConnectionUiAction::Abort);
        }
    }

    if let Some(dialog) = state.dialog.as_mut() {
        let (close, action) = render_dialog(ctx, dialog, &mut password_focused);
        if let Some(action) = action {
            actions.write(action);
        }
        if close {
            state.dialog = None;
            *password_focused = false;
        }
    } else {
        *password_focused = false;
    }
}

/// Returns `true` when the user aborts.
fn render_connecting_screen(
    ctx: &egui::Context,
    state: &ConnectionUiState,
    levelshot: Option<(egui::TextureId, egui::Vec2)>,
) -> bool {
    let mut abort = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::new("etgold_connecting_backdrop"))
        .fixed_pos(screen.min)
        .order(egui::Order::Background)
        .interactable(false)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(screen, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
            ui.set_min_size(screen.size());
        });

    let panel_w = (screen.width() - 48.0).clamp(480.0, 780.0);
    egui::Window::new("CONNECTING")
        .id(egui::Id::new("etgold_connecting_screen"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(panel_w)
        .min_width(panel_w)
        .max_width(panel_w)
        .show(ctx, |ui| {
            et_titlebar(ui, "CONNECTING", |ui| {
                ui.label(
                    egui::RichText::new(format!("{:.0}s", state.elapsed_secs))
                        .monospace()
                        .size(12.0)
                        .color(egui_colors::ACCENT_GOLD),
                );
            });
            ui.add_space(6.0);

            et_subwindow(ui, "SERVER", |ui| {
                if state.hostname.is_empty() {
                    ui.label(
                        egui::RichText::new(&state.server)
                            .strong()
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                } else {
                    label_quake_colored(ui, &state.hostname);
                    ui.label(
                        egui::RichText::new(&state.server)
                            .monospace()
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
                if let Some(text) = pure_status_text(state.pure) {
                    ui.label(egui::RichText::new(text).size(11.5).color(
                        if state.pure == Some(true) {
                            egui_colors::ACCENT_COMPATIBLE
                        } else {
                            egui_colors::TEXT_MUTED
                        },
                    ));
                }
                if !state.motd.trim().is_empty() {
                    ui.add_space(2.0);
                    label_quake_colored(ui, state.motd.trim());
                }
            });
            ui.add_space(6.0);

            ui.columns(2, |cols| {
                // Left: ET:Legacy map levelshot preview box (aspect preserved).
                let map_header = if state.map.is_empty() {
                    "MAP PREVIEW".to_owned()
                } else {
                    format!("MAP — {}", state.map.to_ascii_uppercase())
                };
                et_subwindow(&mut cols[0], &map_header, |ui| {
                    let preview_w = ui.available_width().max(180.0);
                    let preview_h = (preview_w * 0.72).clamp(140.0, 240.0);
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(preview_w, preview_h),
                        egui::Sense::hover(),
                    );
                    ui.painter()
                        .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
                    if let Some((tex_id, nat_size)) = levelshot {
                        let dst = fit_rect_preserving_aspect(rect.shrink(1.0), nat_size);
                        ui.painter().image(
                            tex_id,
                            dst,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                    } else {
                        let label = if state.map.is_empty() {
                            "AWAITING MAP INFO"
                        } else {
                            state.map.as_str()
                        };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            egui::FontId::monospace(12.5),
                            egui_colors::TEXT_MUTED,
                        );
                    }
                    ui.painter().rect_stroke(
                        rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                        egui::StrokeKind::Inside,
                    );
                    if !state.map_title.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(&state.map_title)
                                .strong()
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                    }
                });

                // Right: Connection stages + ET:Legacy loading progress bar + briefing.
                et_subwindow(&mut cols[1], "LOADING STATUS", |ui| {
                    for stage in ConnectStage::ALL {
                        let (mark, color) = match state.stage {
                            Some(cur) if cur == stage => ("▶", egui_colors::ACCENT_GOLD),
                            Some(cur) if cur > stage => ("✔", egui_colors::ACCENT_COMPATIBLE),
                            _ => ("·", egui_colors::TEXT_MUTED),
                        };
                        ui.label(
                            egui::RichText::new(format!("{mark} {}", stage.label()))
                                .monospace()
                                .size(12.0)
                                .color(color),
                        );
                    }
                    ui.add_space(8.0);
                    let frac = stage_progress(state.stage);
                    let bar_w = ui.available_width().max(120.0);
                    let (bar_rect, _) =
                        ui.allocate_exact_size(egui::vec2(bar_w, 16.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        bar_rect,
                        egui::CornerRadius::ZERO,
                        egui_colors::BG_DARK,
                    );
                    let fill_rect = egui::Rect::from_min_size(
                        bar_rect.min,
                        egui::vec2(bar_rect.width() * frac, bar_rect.height()),
                    );
                    ui.painter().rect_filled(
                        fill_rect,
                        egui::CornerRadius::ZERO,
                        egui_colors::ET_HEADER_OLIVE,
                    );
                    let accent_bar = egui::Rect::from_min_size(
                        egui::pos2(bar_rect.min.x, bar_rect.max.y - 2.0),
                        egui::vec2(bar_rect.width() * frac, 2.0),
                    );
                    ui.painter().rect_filled(
                        accent_bar,
                        egui::CornerRadius::ZERO,
                        egui_colors::ACCENT_GOLD,
                    );
                    ui.painter().rect_stroke(
                        bar_rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                        egui::StrokeKind::Inside,
                    );
                    let status_text = state.stage.map_or("Initializing...", ConnectStage::label);
                    ui.painter().text(
                        bar_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        format!("{} ({:.0}%)", status_text, frac * 100.0),
                        egui::FontId::monospace(10.5),
                        egui_colors::TEXT_PARCHMENT,
                    );
                });

                if !state.briefing.is_empty() {
                    cols[1].add_space(6.0);
                    et_subwindow(&mut cols[1], "BRIEFING", |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(140.0)
                            .show(ui, |ui| {
                                label_quake_colored(ui, &state.briefing);
                            });
                    });
                }
            });

            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                if et_cancel_button(ui, "ABORT (ESC)", egui::vec2(160.0, 26.0)).clicked() {
                    abort = true;
                }
            });
        });
    abort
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
                if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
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

    #[test]
    fn pure_status_line_matches_ui_loadpanel() {
        assert_eq!(pure_status_text(Some(true)), Some("Pure Server"));
        assert_eq!(pure_status_text(Some(false)), Some("Unpure Server"));
        assert_eq!(pure_status_text(None), None);
        let state = ConnectionUiState::default();
        assert!(state.motd.is_empty() && state.pure.is_none());
    }
}
