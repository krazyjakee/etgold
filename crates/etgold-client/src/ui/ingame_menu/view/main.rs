use bevy_egui::egui;

use super::super::{IngameMenuState, IngamePage};
use super::server_info::LiveServer;
use crate::ui::browser::BrowserExtras;
use crate::ui::limbo::fit_image_size;
use crate::ui::state::{ServerBrowserState, UiOverlays};
use crate::ui::theme::{egui_colors, et_button, et_ingame_frame, et_primary_button, et_titlebar};

/// Docked main menu outer width in logical pixels (`ui/ingame_main.menu` parity).
const MAIN_MENU_INNER_WIDTH: f32 = 218.0;
/// Top-left anchor offset for the docked main Esc menu.
const MAIN_MENU_OFFSET: egui::Vec2 = egui::Vec2::new(24.0, 24.0);
/// Standard stacked button size for the docked main Esc menu.
const MAIN_BUTTON_SIZE: egui::Vec2 = egui::Vec2::new(MAIN_MENU_INNER_WIDTH, 24.0);

/// Label for the server favourite toggle button in the docked main Esc menu.
#[must_use]
pub(in crate::ui::ingame_menu) const fn favorite_button_label(is_favorite: bool) -> &'static str {
    if is_favorite {
        "REMOVE FAVORITE"
    } else {
        "FAVORITE"
    }
}

/// Label for the admin/RCON button in the docked main Esc menu (hides `REFEREE` on Native).
#[must_use]
pub(in crate::ui::ingame_menu) const fn admin_button_label(is_native: bool) -> &'static str {
    if is_native { "RCON" } else { "REFEREE / RCON" }
}

/// Top-left docked `ui/ingame_main.menu` box with stock small logo + red version label below.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_main_docked(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    overlays: &mut UiOverlays,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    live: &LiveServer,
    connected: bool,
    small_logo: Option<(egui::TextureId, egui::Vec2)>,
    local: &mut Vec<String>,
    close: &mut bool,
) {
    egui::Area::new(egui::Id::new("ingame_menu_main"))
        .anchor(egui::Align2::LEFT_TOP, MAIN_MENU_OFFSET)
        .interactable(true)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_width(MAIN_MENU_INNER_WIDTH);
                et_titlebar(ui, if connected { "MENU" } else { "MAP EXPLORER" }, |_| {});
                ui.add_space(6.0);

                if et_button(ui, "RESUME", MAIN_BUTTON_SIZE).clicked() {
                    *close = true;
                }
                if connected {
                    ui.add_space(3.0);
                    if et_button(ui, "LIMBO MENU", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_limbo = true;
                        *close = true;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "FIRETEAM", MAIN_BUTTON_SIZE).clicked() {
                        local.push("mp_fireteamwindow".to_owned());
                        *close = true;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "VOTE", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::Vote;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "SERVER INFO", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::ServerInfo;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "OPTIONS", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    if let Some(addr) = live.address {
                        ui.add_space(3.0);
                        let fav = browser.is_favorite(addr);
                        if et_button(ui, favorite_button_label(fav), MAIN_BUTTON_SIZE).clicked() {
                            if browser.toggle_favorite(addr) {
                                let name = live.serverinfo.get("sv_hostname").unwrap_or_default();
                                extras.favourite_names.insert(addr, name.to_owned());
                            } else {
                                extras.favourite_names.remove(&addr);
                            }
                        }
                    }
                    ui.add_space(3.0);
                    if et_button(ui, admin_button_label(live.is_native), MAIN_BUTTON_SIZE).clicked()
                    {
                        menu.page = IngamePage::Referee;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "BACK TO MAIN MENU", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::ConfirmDisconnect;
                    }
                } else {
                    ui.add_space(3.0);
                    if et_button(ui, "SWITCH MAP", MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::SwitchMap;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "OPTIONS", MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, "BACK TO MAIN MENU", MAIN_BUTTON_SIZE).clicked() {
                        local.push("disconnect".to_owned());
                        *close = true;
                    }
                }
                ui.add_space(3.0);
                if et_button(ui, "EXIT", MAIN_BUTTON_SIZE).clicked() {
                    menu.page = IngamePage::ConfirmQuit;
                }
            });

            // Stock ET/ET:Legacy small logo + red version stamp directly below the docked box
            // (`ui/ingame_main.menu` lines 97-115).
            ui.add_space(10.0);
            ui.vertical(|ui| {
                ui.set_width(MAIN_MENU_INNER_WIDTH + 12.0);
                if let Some((tex_id, natural)) = small_logo {
                    let size = fit_image_size(natural, egui::vec2(220.0, 64.0));
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        tex_id, size,
                    )));
                    ui.add_space(4.0);
                }
                ui.label(
                    egui::RichText::new(format!("ETGold {}", env!("CARGO_PKG_VERSION")))
                        .strong()
                        .size(13.0)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            });
        });
}

/// Renders a simple Yes/No confirmation modal (`ConfirmDisconnect` / `ConfirmQuit`).
pub(super) fn render_confirm_page(
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    prompt: &str,
    command: &str,
    local: &mut Vec<String>,
    close: &mut bool,
) {
    ui.add_space(4.0);
    ui.vertical_centered(|ui| {
        ui.label(egui::RichText::new(prompt).color(egui_colors::TEXT_PARCHMENT));
    });
    ui.add_space(12.0);
    let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 148.0);
    ui.horizontal(|ui| {
        if et_primary_button(ui, "YES", egui::vec2(btn_w, 24.0)).clicked() {
            local.push(command.to_owned());
            *close = true;
        }
        if et_button(ui, "NO", egui::vec2(btn_w, 24.0)).clicked() {
            menu.page = IngamePage::Main;
        }
    });
}
