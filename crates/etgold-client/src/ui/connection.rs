//! Connection lifecycle UI (#52): the connecting / loading screen (ET:Legacy `ui_loadpanel.c`:
//! challenge, connect, gamestate and loading stages with levelshot, hostname and briefing), and
//! the error / kick dialog, password prompt and server-full redirect confirmation
//! (`popup_errormessage.menu`, `popup_password.menu`, `popup_serverredirect.menu`).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};

use crate::ui::state::UiScreen;
use crate::ui::theme::{egui_colors, label_quake_colored};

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

/// Draws the connecting / loading screen and the connection dialogs.
pub fn render_connection_ui_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut state: ResMut<ConnectionUiState>,
    mut actions: MessageWriter<ConnectionUiAction>,
    mut levelshot: Local<Option<(String, egui::TextureHandle)>>,
) {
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
        let texture = levelshot
            .as_ref()
            .filter(|(map, _)| *map == state.map)
            .map(|(_, h)| h.clone());
        if render_connecting_screen(ctx, &state, texture.as_ref()) {
            actions.write(ConnectionUiAction::Abort);
        }
    }

    if let Some(dialog) = state.dialog.as_mut() {
        let (close, action) = render_dialog(ctx, dialog);
        if let Some(action) = action {
            actions.write(action);
        }
        if close {
            state.dialog = None;
        }
    }
}

/// Returns `true` when the user aborts.
fn render_connecting_screen(
    ctx: &egui::Context,
    state: &ConnectionUiState,
    levelshot: Option<&egui::TextureHandle>,
) -> bool {
    let mut abort = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    // Full-screen backdrop (egui 0.36 panels only nest inside a `Ui`).
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::new("etgold_connecting_screen"))
        .fixed_pos(screen.min)
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            ui.painter().rect_filled(screen, 0.0, egui_colors::BG_DARK);
            ui.set_min_size(screen.size());
            ui.set_max_width(screen.width());
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(
                    egui::RichText::new("CONNECTING")
                        .size(26.0)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
                if state.hostname.is_empty() {
                    ui.label(egui::RichText::new(&state.server).strong());
                } else {
                    label_quake_colored(ui, &state.hostname);
                    ui.label(
                        egui::RichText::new(&state.server)
                            .monospace()
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
            ui.add_space(12.0);
            ui.horizontal_top(|ui| {
                if let Some(tex) = levelshot {
                    let width = 384.0_f32.min(ui.available_width() * 0.5);
                    let size = tex.size_vec2();
                    let height = width * size.y / size.x.max(1.0);
                    ui.image((tex.id(), egui::vec2(width, height)));
                    ui.add_space(16.0);
                }
                ui.vertical(|ui| {
                    if !state.map.is_empty() {
                        let title = if state.map_title.is_empty() {
                            state.map.clone()
                        } else {
                            format!("{} ({})", state.map_title, state.map)
                        };
                        ui.label(
                            egui::RichText::new(title)
                                .size(18.0)
                                .strong()
                                .color(egui_colors::TEXT_PARCHMENT),
                        );
                        ui.add_space(6.0);
                    }
                    for stage in ConnectStage::ALL {
                        let (mark, color) = match state.stage {
                            Some(cur) if cur == stage => ("▶", egui_colors::ACCENT_GOLD),
                            Some(cur) if cur > stage => ("✔", egui_colors::ACCENT_COMPATIBLE),
                            _ => ("·", egui_colors::TEXT_MUTED),
                        };
                        ui.label(
                            egui::RichText::new(format!("{mark} {}", stage.label()))
                                .monospace()
                                .color(color),
                        );
                    }
                    ui.label(
                        egui::RichText::new(format!("{:.0}s", state.elapsed_secs))
                            .monospace()
                            .color(egui_colors::TEXT_MUTED),
                    );
                    if !state.briefing.is_empty() {
                        ui.add_space(10.0);
                        ui.label(egui::RichText::new("BRIEFING").strong());
                        egui::ScrollArea::vertical()
                            .max_height(220.0)
                            .show(ui, |ui| {
                                label_quake_colored(ui, &state.briefing);
                            });
                    }
                });
            });
            ui.add_space(16.0);
            ui.vertical_centered(|ui| {
                if ui
                    .add(egui::Button::new("ABORT (ESC)").fill(egui_colors::ACCENT_CRIMSON))
                    .clicked()
                {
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
) -> (bool, Option<ConnectionUiAction>) {
    let mut close = false;
    let mut action = None;
    let title = match dialog {
        ConnectionDialog::Error { title, .. } => title.to_uppercase(),
        ConnectionDialog::Password { .. } => "PASSWORD REQUIRED".to_owned(),
        ConnectionDialog::Redirect { .. } => "SERVER FULL".to_owned(),
    };
    egui::Window::new(title)
        .id(egui::Id::new("connection_dialog"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_width(420.0)
        .show(ctx, |ui| match dialog {
            ConnectionDialog::Error { message, .. } => {
                label_quake_colored(ui, message);
                ui.add_space(10.0);
                if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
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
                let resp = ui.add(
                    egui::TextEdit::singleline(input)
                        .password(true)
                        .desired_width(260.0),
                );
                resp.request_focus();
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal(|ui| {
                    if ui.button("Connect").clicked() || enter {
                        action = Some(ConnectionUiAction::Connect {
                            server: server.clone(),
                            password: Some(input.clone()),
                        });
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            }
            ConnectionDialog::Redirect { target } => {
                ui.label("The server is full and redirects you to:");
                ui.label(egui::RichText::new(&*target).monospace().strong());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Connect").clicked() {
                        let (server, password) = target
                            .split_once('/')
                            .map_or((target.as_str(), None), |(s, p)| (s, Some(p.to_owned())));
                        action = Some(ConnectionUiAction::Connect {
                            server: server.to_owned(),
                            password,
                        });
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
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
}
