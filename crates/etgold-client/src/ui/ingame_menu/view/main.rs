use bevy_egui::egui;

use super::super::{IngameMenuState, IngamePage};
use super::server_info::LiveServer;
use crate::i18n::{tr, tr_fmt, tr_n, tr_noop};
use crate::ui::browser::BrowserExtras;
use crate::ui::limbo::fit_image_size;
use crate::ui::state::{ServerBrowserState, UiOverlays};
use crate::ui::theme::{
    egui_colors, et_box_frame, et_button, et_cancel_button, et_danger_button, et_ingame_frame,
    et_menu_divider, et_primary_button, et_section_label, et_titlebar, quake_colored_layout_job,
};

/// Docked main menu outer width in logical pixels.
const MAIN_MENU_INNER_WIDTH: f32 = 248.0;
/// Top-left anchor offset for the docked main Esc menu.
const MAIN_MENU_OFFSET: egui::Vec2 = egui::Vec2::new(24.0, 24.0);
/// Standard stacked button size for the docked main Esc menu.
const MAIN_BUTTON_SIZE: egui::Vec2 = egui::Vec2::new(MAIN_MENU_INNER_WIDTH, 26.0);

/// Label for the server favourite toggle button in the docked main Esc menu.
#[must_use]
pub(in crate::ui::ingame_menu) const fn favorite_button_label(is_favorite: bool) -> &'static str {
    if is_favorite {
        tr_noop("REMOVE FAVORITE")
    } else {
        tr_noop("FAVORITE")
    }
}

/// Label for the admin/RCON button in the docked main Esc menu (hides `REFEREE` on Native).
#[must_use]
pub(in crate::ui::ingame_menu) const fn admin_button_label(is_native: bool) -> &'static str {
    if is_native {
        tr_noop("RCON")
    } else {
        tr_noop("REFEREE / RCON")
    }
}

/// Top-left docked W:ET Esc menu with live match context header, grouped actions, and stock
/// small logo + crimson version stamp below.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn render_main_docked(
    ctx: &egui::Context,
    menu: &mut IngameMenuState,
    overlays: &mut UiOverlays,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    live: &LiveServer,
    connected: bool,
    can_vote: bool,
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
                et_titlebar(
                    ui,
                    &if connected {
                        tr("MENU")
                    } else {
                        tr("MAP EXPLORER")
                    },
                    |_| {},
                );
                ui.add_space(6.0);

                if connected {
                    // Live match status card (map, server hostname, player count, inline favorite).
                    let map_name = live
                        .serverinfo
                        .get("mapname")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("MATCH")
                        .to_ascii_uppercase();
                    let hostname = live
                        .serverinfo
                        .get("sv_hostname")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Live Server");
                    let max_clients = live
                        .serverinfo
                        .get("sv_maxclients")
                        .and_then(|s| s.parse::<usize>().ok());
                    let players_summary = match max_clients {
                        Some(max) => tr_fmt(
                            "%s / %s players",
                            &[&live.players.len().to_string(), &max.to_string()],
                        ),
                        None => tr_n("%s player", "%s players", live.players.len()),
                    };

                    et_box_frame(
                        egui::Color32::from_rgba_premultiplied(0, 0, 0, 96),
                        egui_colors::ET_BORDER,
                        egui::Margin::symmetric(8, 6),
                    )
                    .show(ui, |ui| {
                        ui.set_width((MAIN_MENU_INNER_WIDTH - 18.0).max(160.0));
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&map_name)
                                        .monospace()
                                        .size(12.5)
                                        .strong()
                                        .color(egui_colors::ET_TEXT_HOVER),
                                )
                                .truncate(),
                            );
                            if let Some(addr) = live.address {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let fav = browser.is_favorite(addr);
                                        let compact_label = if fav { "* FAV" } else { "+ FAV" };
                                        if et_button(ui, compact_label, egui::vec2(56.0, 18.0))
                                            .on_hover_text(tr(favorite_button_label(fav)))
                                            .clicked()
                                        {
                                            if browser.toggle_favorite(addr) {
                                                extras
                                                    .favourite_names
                                                    .insert(addr, hostname.to_owned());
                                            } else {
                                                extras.favourite_names.remove(&addr);
                                            }
                                        }
                                    },
                                );
                            }
                        });
                        ui.add(
                            egui::Label::new(quake_colored_layout_job(
                                hostname,
                                egui::FontId::monospace(10.5),
                                egui_colors::ET_TEXT_BUTTON,
                            ))
                            .truncate(),
                        );
                        ui.label(
                            egui::RichText::new(players_summary)
                                .monospace()
                                .size(10.0)
                                .color(egui_colors::TEXT_MUTED),
                        );
                    });
                    ui.add_space(6.0);
                }

                // Group 1: Primary match actions.
                let resume_resp =
                    et_primary_button(ui, &tr("RESUME"), egui::vec2(MAIN_MENU_INNER_WIDTH, 32.0));
                let rr = resume_resp.rect;
                ui.painter().rect_filled(
                    egui::Rect::from_min_max(rr.min, egui::pos2(rr.left() + 3.0, rr.bottom())),
                    egui::CornerRadius::ZERO,
                    egui_colors::ET_TEXT_HOVER,
                );
                if resume_resp.clicked() {
                    *close = true;
                }

                if connected {
                    ui.add_space(4.0);
                    if et_button(ui, &tr("LIMBO MENU"), MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_limbo = true;
                        *close = true;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, &tr("FIRETEAM"), MAIN_BUTTON_SIZE).clicked() {
                        local.push("mp_fireteamwindow".to_owned());
                        *close = true;
                    }

                    ui.horizontal(|ui| {
                        let width =
                            (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
                        for (label, cmd) in [
                            (tr_noop("CHAT"), "messagemode"),
                            (tr_noop("TEAM CHAT"), "messagemode2"),
                            (tr_noop("VOICE"), "mp_quickmessage"),
                        ] {
                            if et_button(ui, &tr(label), egui::vec2(width, 26.0)).clicked() {
                                local.push(cmd.to_owned());
                                *close = true;
                            }
                        }
                    });

                    // Group 2: Match & system tools.
                    et_section_label(ui, &tr("MATCH & SYSTEM"));
                    if can_vote {
                        ui.horizontal(|ui| {
                            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
                            for (label, cmd) in [
                                (tr_noop("VOTE YES"), "vote yes"),
                                (tr_noop("VOTE NO"), "vote no"),
                            ] {
                                if et_button(ui, &tr(label), egui::vec2(width, 26.0)).clicked() {
                                    local.push(cmd.to_owned());
                                    *close = true;
                                }
                            }
                        });
                    } else if et_button(ui, &tr("VOTE"), MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::Vote;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, &tr("SERVER INFO"), MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::ServerInfo;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, &tr("OPTIONS"), MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    ui.add_space(3.0);
                    if et_button(
                        ui,
                        &tr(admin_button_label(live.is_native)),
                        MAIN_BUTTON_SIZE,
                    )
                    .clicked()
                    {
                        menu.page = IngamePage::Referee;
                    }

                    // Group 3: Leave match / Exit.
                    et_menu_divider(ui);
                    let half_w = ((MAIN_MENU_INNER_WIDTH - 6.0) * 0.5).max(96.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if et_button(ui, &tr("DISCONNECT"), egui::vec2(half_w, 26.0))
                            .on_hover_text(tr("Return to the Main Menu"))
                            .clicked()
                        {
                            menu.page = IngamePage::ConfirmDisconnect;
                        }
                        if et_danger_button(ui, &tr("EXIT"), egui::vec2(half_w, 26.0)).clicked() {
                            menu.page = IngamePage::ConfirmQuit;
                        }
                    });
                } else {
                    ui.add_space(4.0);
                    if et_button(ui, &tr("SWITCH MAP"), MAIN_BUTTON_SIZE).clicked() {
                        menu.page = IngamePage::SwitchMap;
                    }
                    ui.add_space(3.0);
                    if et_button(ui, &tr("OPTIONS"), MAIN_BUTTON_SIZE).clicked() {
                        overlays.show_settings = true;
                    }
                    et_menu_divider(ui);
                    let half_w = ((MAIN_MENU_INNER_WIDTH - 6.0) * 0.5).max(96.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if et_button(ui, &tr("MAIN MENU"), egui::vec2(half_w, 26.0)).clicked() {
                            local.push("disconnect".to_owned());
                            *close = true;
                        }
                        if et_danger_button(ui, &tr("EXIT"), egui::vec2(half_w, 26.0)).clicked() {
                            menu.page = IngamePage::ConfirmQuit;
                        }
                    });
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

/// Renders a clean Cancel / Confirm modal (`ConfirmDisconnect` / `ConfirmQuit`).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_confirm_page(
    ui: &mut egui::Ui,
    menu: &mut IngameMenuState,
    prompt: &str,
    confirm_label: &str,
    destructive: bool,
    command: &str,
    local: &mut Vec<String>,
    close: &mut bool,
) {
    ui.add_space(6.0);
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(prompt)
                .size(13.0)
                .color(egui_colors::ET_TEXT_HOVER),
        );
    });
    ui.add_space(14.0);
    let btn_w = ((ui.available_width() - 8.0) * 0.5).clamp(100.0, 152.0);
    ui.horizontal(|ui| {
        if et_cancel_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 26.0)).clicked() {
            menu.page = IngamePage::Main;
        }
        let confirm = if destructive {
            et_danger_button(ui, confirm_label, egui::vec2(btn_w, 26.0))
        } else {
            et_primary_button(ui, confirm_label, egui::vec2(btn_w, 26.0))
        };
        if confirm.clicked() {
            local.push(command.to_owned());
            *close = true;
        }
    });
}
