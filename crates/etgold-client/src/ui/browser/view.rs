//! Server Browser egui table view, filters bar, preview pane, and Connect/Info modals.

use std::net::SocketAddr;
use std::time::Instant;

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::InfoString;
use etgold_net::StatusPlayer;

use crate::bridge::master::BrowserPingRequest;
use crate::i18n::tr;
use crate::ui::connection::{ConnectionDialog, ConnectionUiState, connect_target};
use crate::ui::state::{
    ModCompatibility, ServerBrowserActionEvent, ServerBrowserState, ServerEntry, ServerSortColumn,
    UiScreen,
};
use crate::ui::theme::{
    egui_colors, et_button, et_close_x_button, et_ingame_frame, et_menu_frame, et_primary_button,
    et_subwindow, et_subwindow_with_header, et_tab_button, et_titlebar, label_quake_colored,
    quake_colored_layout_job,
};
use crate::ui::vfs_assets::mod_icon_path;

use super::filters::{
    BrowserFilters, BrowserSource, GAMETYPES, TriFilter, check_icon_path, gametype_short,
    tri_filter_fallback_glyph,
};
use super::lists::{
    BrowserExtras, cmp_ascii_ignore_case, internet_servers_empty, lan_servers_empty,
    parse_server_address, placeholder_entry, should_auto_refresh_master_list,
    uncached_saved_addresses,
};
use super::{BrowserTextures, DEFAULT_MOTD, browser_window_size, draw_icon};

/// Flags tracking whether the Server Browser UI mutated [`ServerBrowserState`] or
/// [`BrowserExtras`] during the current frame (replaces per-frame key cloning).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct BrowserUiDirty {
    pub browser: bool,
    pub extras: bool,
}

fn format_ago(since: Instant) -> String {
    let secs = since.elapsed().as_secs();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m {:02}s ago", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m ago", secs / 3600, (secs / 60) % 60)
    }
}

/// Player list + serverinfo key/values, shared by the browser details pane and the in-game
/// server info window (#88).
pub fn render_server_details(
    ui: &mut egui::Ui,
    id: &str,
    players: &[StatusPlayer],
    info: Option<&InfoString>,
) {
    ui.columns(2, |cols| {
        cols[0].label(
            egui::RichText::new(format!("PLAYERS ({})", players.len()))
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        if players.is_empty() {
            cols[0].label(egui::RichText::new("No players.").color(egui_colors::TEXT_MUTED));
        } else {
            let mut sorted: Vec<&StatusPlayer> = players.iter().collect();
            sorted.sort_by_key(|p| std::cmp::Reverse(p.score));
            egui::ScrollArea::vertical()
                .id_salt(format!("{id}_players"))
                .max_height(170.0)
                .show(&mut cols[0], |ui| {
                    egui::Grid::new(format!("{id}_players_grid"))
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("NAME").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("SCORE").color(egui_colors::TEXT_MUTED));
                            ui.label(egui::RichText::new("PING").color(egui_colors::TEXT_MUTED));
                            ui.end_row();
                            for p in sorted {
                                label_quake_colored(ui, &p.name);
                                ui.label(egui::RichText::new(p.score.to_string()).monospace());
                                let ping = if p.ping == 0 {
                                    "BOT".to_owned()
                                } else {
                                    format!("{} ms", p.ping)
                                };
                                ui.label(egui::RichText::new(ping).monospace());
                                ui.end_row();
                            }
                        });
                });
        }

        cols[1].label(
            egui::RichText::new("SERVER INFO")
                .strong()
                .color(egui_colors::ACCENT_GOLD),
        );
        match info.filter(|i| !i.is_empty()) {
            None => {
                cols[1].label(
                    egui::RichText::new("Waiting for reply...").color(egui_colors::TEXT_MUTED),
                );
            }
            Some(info) => {
                let mut pairs: Vec<(&str, &str)> = info.iter().collect();
                pairs.sort_unstable_by(|(a, _), (b, _)| cmp_ascii_ignore_case(a, b));
                egui::ScrollArea::vertical()
                    .id_salt(format!("{id}_info"))
                    .max_height(170.0)
                    .show(&mut cols[1], |ui| {
                        egui::Grid::new(format!("{id}_info_grid"))
                            .num_columns(2)
                            .striped(true)
                            .show(ui, |ui| {
                                for (k, v) in pairs {
                                    ui.label(
                                        egui::RichText::new(k)
                                            .monospace()
                                            .color(egui_colors::TEXT_MUTED),
                                    );
                                    label_quake_colored(ui, v);
                                    ui.end_row();
                                }
                            });
                    });
            }
        }
    });
}

fn tri_filter_row(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    icon_path: &'static str,
    label: &str,
    value: &mut TriFilter,
) -> bool {
    let tooltip = format!(
        "{label}{} — click to cycle: any / only with / only without",
        value.suffix()
    );
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if let Some(tex) = textures.get(icon_path)
            && draw_icon(ui, tex, 14.0)
                .interact(egui::Sense::click())
                .on_hover_text(&tooltip)
                .clicked()
        {
            clicked = true;
        }
        let check_path = check_icon_path(*value);
        if let Some(tex) = textures.get(check_path) {
            if draw_icon(ui, tex, 14.0)
                .interact(egui::Sense::click())
                .on_hover_text(&tooltip)
                .clicked()
            {
                clicked = true;
            }
            let text_color = if *value == TriFilter::Any {
                egui_colors::ET_TEXT_BUTTON
            } else {
                egui_colors::ET_TEXT_HOVER
            };
            if ui
                .selectable_label(
                    *value != TriFilter::Any,
                    egui::RichText::new(label)
                        .monospace()
                        .size(11.0)
                        .color(text_color),
                )
                .on_hover_text(&tooltip)
                .clicked()
            {
                clicked = true;
            }
        } else if ui
            .selectable_label(
                *value != TriFilter::Any,
                egui::RichText::new(format!("{} {label}", tri_filter_fallback_glyph(*value)))
                    .monospace()
                    .size(11.0),
            )
            .on_hover_text(&tooltip)
            .clicked()
        {
            clicked = true;
        }
    });
    if clicked {
        *value = value.cycle();
    }
    clicked
}

fn bool_check_toggle(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    label: &str,
    checked: &mut bool,
) -> bool {
    let check_path = if *checked {
        "ui/assets/check"
    } else {
        "ui/assets/check_no"
    };
    let mut toggled = false;
    if let Some(tex) = textures.get(check_path) {
        if draw_icon(ui, tex, 14.0)
            .interact(egui::Sense::click())
            .clicked()
        {
            toggled = true;
        }
        let color = if *checked {
            egui_colors::ET_TEXT_HOVER
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        if ui
            .selectable_label(
                *checked,
                egui::RichText::new(label)
                    .monospace()
                    .size(11.0)
                    .color(color),
            )
            .clicked()
        {
            toggled = true;
        }
    } else if ui
        .selectable_label(
            *checked,
            egui::RichText::new(format!("{} {label}", if *checked { "[✔]" } else { "[ ]" }))
                .monospace()
                .size(11.0),
        )
        .clicked()
    {
        toggled = true;
    }
    if toggled {
        *checked = !*checked;
    }
    toggled
}

fn trigger_source_refresh(
    source: BrowserSource,
    browser: &mut ServerBrowserState,
    extras: &BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
) {
    match source {
        BrowserSource::Internet => {
            browser.status_message = "Querying Protocol 84 master servers...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshMasterList);
        }
        BrowserSource::Lan => {
            browser.status_message = "Searching the local network...".to_owned();
            actions.write(ServerBrowserActionEvent::RefreshLan);
        }
        BrowserSource::Favourites => {
            browser.status_message = "Pinging favourites...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: browser.favorites.iter().copied().collect(),
                with_status: false,
            });
        }
        BrowserSource::Recent => {
            browser.status_message = "Pinging recent servers...".to_owned();
            pings.write(BrowserPingRequest {
                addresses: extras.recent.iter().map(|(a, _)| *a).collect(),
                with_status: false,
            });
        }
    }
}

/// Fits a texture of `natural_size` inside `bounds` while preserving its exact natural aspect
/// ratio (letterbox / pillar-box `contain` fit) so 4:3, 16:9, and square `_cc` levelshots never
/// stretch or distort.
#[must_use]
pub fn fit_rect_preserving_aspect(bounds: egui::Rect, natural_size: egui::Vec2) -> egui::Rect {
    if !natural_size.x.is_finite()
        || !natural_size.y.is_finite()
        || natural_size.x <= 0.0
        || natural_size.y <= 0.0
        || bounds.width() <= 0.0
        || bounds.height() <= 0.0
    {
        return bounds;
    }
    let scale = (bounds.width() / natural_size.x).min(bounds.height() / natural_size.y);
    let size = egui::vec2(natural_size.x * scale, natural_size.y * scale);
    egui::Rect::from_center_size(bounds.center(), size)
}

fn render_preview_pane(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    selected_entry: Option<&ServerEntry>,
) {
    et_subwindow(ui, &tr("PREVIEW"), |ui| {
        let preview_w = ui.available_width().max(120.0);
        let preview_h = (preview_w * 0.62).clamp(84.0, 124.0);
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(preview_w, preview_h), egui::Sense::hover());
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::ZERO,
            egui_colors::ET_WINDOW_INGAME_BG,
        );
        if let Some((tex_id, nat_size)) = textures.preview_levelshot {
            let dst = fit_rect_preserving_aspect(rect.shrink(1.0), nat_size);
            ui.painter().image(
                tex_id,
                dst,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        } else {
            let label = selected_entry
                .map(|s| s.map_name.as_str())
                .filter(|m| !m.is_empty() && *m != "?")
                .unwrap_or("NO PREVIEW");
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::monospace(12.0),
                egui_colors::TEXT_MUTED,
            );
        }
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );

        ui.add_space(4.0);
        if let Some(srv) = selected_entry {
            let fs_game = if srv.fs_game.is_empty() {
                "etmain"
            } else {
                srv.fs_game.as_str()
            };
            ui.label(
                egui::RichText::new(format!("Map: {}", srv.map_name))
                    .size(11.5)
                    .strong()
                    .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.label(
                egui::RichText::new(format!(
                    "Mod: {fs_game}  •  {}/{}",
                    srv.human_players, srv.max_players
                ))
                .size(11.0)
                .color(egui_colors::ET_TEXT_BUTTON),
            );
            ui.label(
                egui::RichText::new(srv.address.to_string())
                    .size(10.5)
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
        } else {
            ui.label(
                egui::RichText::new(tr("Select a server"))
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
            );
        }
    });
}

fn render_connect_to_ip_modal(
    ctx: &egui::Context,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    connect_to: &mut Option<String>,
    dirty: &mut BrowserUiDirty,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(300.0, 360.0);
    egui::Window::new("etgold_connect_to_ip")
        .id(egui::Id::new("etgold_connect_to_ip"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("CONNECT TO IP"), |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(tr("Server Address (ip:port)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let addr_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_addr)
                    .desired_width(ui.available_width())
                    .hint_text("127.0.0.1:27960"),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr("Password (optional)"))
                    .size(11.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            let pw_resp = ui.add(
                egui::TextEdit::singleline(&mut browser.direct_connect_password)
                    .password(true)
                    .desired_width(ui.available_width())
                    .hint_text("password"),
            );
            if addr_resp.changed() || pw_resp.changed() {
                dirty.browser = true;
            }
            let enter_pressed = (addr_resp.lost_focus() || pw_resp.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));

            ui.add_space(10.0);
            let btn_w = ((ui.available_width() - 6.0) / 2.0).max(80.0);
            ui.horizontal(|ui| {
                if et_button(ui, &tr("CANCEL"), egui::vec2(btn_w, 24.0)).clicked() {
                    close = true;
                }
                let can_connect = !browser.direct_connect_addr.trim().is_empty();
                let clicked = ui
                    .add_enabled_ui(can_connect, |ui| {
                        et_primary_button(ui, &tr("CONNECT"), egui::vec2(btn_w, 24.0))
                    })
                    .inner
                    .clicked();
                if (clicked || enter_pressed) && can_connect {
                    *connect_to = Some(connect_target(
                        &browser.direct_connect_addr,
                        Some(browser.direct_connect_password.as_str()),
                    ));
                    close = true;
                }
            });
        });
    if close {
        extras.show_connect_to_ip = false;
        dirty.extras = true;
    }
}

fn render_server_info_modal(
    ctx: &egui::Context,
    browser: &ServerBrowserState,
    extras: &mut BrowserExtras,
    refresh_one: &mut Option<SocketAddr>,
    toggle_fav: &mut Option<SocketAddr>,
    dirty: &mut BrowserUiDirty,
) {
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let modal_w = (ctx.content_rect().width() - 24.0).clamp(360.0, 600.0);
    egui::Window::new("etgold_server_info_modal")
        .id(egui::Id::new("etgold_server_info_modal"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_ingame_frame())
        .default_width(modal_w)
        .min_width(modal_w)
        .max_width(modal_w)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("SERVER INFO"), |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            if let Some(sel) = browser.selected {
                let entry = browser
                    .servers
                    .iter()
                    .find(|s| s.address == sel)
                    .cloned()
                    .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)));
                ui.horizontal(|ui| {
                    label_quake_colored(ui, &entry.hostname);
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  •  {}  •  {}",
                            entry.address, entry.map_name, entry.fs_game
                        ))
                        .monospace()
                        .size(11.5)
                        .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.add_space(4.0);
                let info = extras
                    .status_infos
                    .get(&sel)
                    .or_else(|| extras.infos.get(&sel));
                render_server_details(ui, "browser_details", &browser.selected_players, info);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if et_button(ui, &tr("REFRESH"), egui::vec2(96.0, 24.0)).clicked() {
                        *refresh_one = Some(sel);
                    }
                    let is_fav = browser.is_favorite(sel);
                    let fav_label = if is_fav {
                        tr("UNFAVOURITE")
                    } else {
                        tr("FAVOURITE")
                    };
                    if et_button(ui, &fav_label, egui::vec2(110.0, 24.0)).clicked() {
                        *toggle_fav = Some(sel);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                            close = true;
                        }
                    });
                });
            } else {
                ui.label(
                    egui::RichText::new(tr(
                        "Select a server from the list to inspect its details.",
                    ))
                    .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if et_button(ui, &tr("CLOSE"), egui::vec2(96.0, 24.0)).clicked() {
                        close = true;
                    }
                });
            }
        });
    if close {
        extras.show_server_info = false;
        dirty.extras = true;
    }
}

fn column_header_tab(
    ui: &mut egui::Ui,
    label: &str,
    width: f32,
    active: bool,
    ascending: bool,
    sortable: bool,
) -> egui::Response {
    let text = if active {
        format!("{label}{}", if ascending { " ▲" } else { " ▼" })
    } else {
        label.to_owned()
    };
    let palette = crate::ui::theme::EtButtonPalette {
        stroke: egui_colors::ET_BORDER,
        text: if active {
            egui_colors::TEXT_PARCHMENT
        } else {
            egui_colors::ET_TEXT_HEADER
        },
        ..crate::ui::theme::EtButtonPalette::tab(active)
    };
    let resp = crate::ui::theme::et_styled_button(
        ui,
        &text,
        11.0,
        egui::vec2(width, 20.0),
        palette,
        (!sortable).then_some(egui::Sense::hover()),
    );
    if sortable {
        crate::ui::theme::wire_ui_button_audio(ui, &resp, crate::audio::UiAudioCue::Select);
    }
    resp
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn render_server_browser(
    ctx: &egui::Context,
    textures: &BrowserTextures,
    rows: &[ServerEntry],
    motd_text: Option<&str>,
    next_screen: &mut NextState<UiScreen>,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    pings: &mut MessageWriter<BrowserPingRequest>,
    connection: &mut ConnectionUiState,
) -> BrowserUiDirty {
    let mut dirty = BrowserUiDirty::default();
    let mut toggle_fav: Option<SocketAddr> = None;
    let mut connect_to: Option<String> = None;
    let mut select: Option<SocketAddr> = None;
    let mut refresh_one: Option<SocketAddr> = None;
    let mut remove_recent: Option<SocketAddr> = None;
    let mut join_entry: Option<ServerEntry> = None;
    let mut do_refresh_list = false;
    let mut switched_source: Option<BrowserSource> = None;

    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && !extras.show_connect_to_ip
        && !extras.show_server_info
        && connection.dialog.is_none()
    {
        next_screen.set(UiScreen::MainMenu);
    }

    let win_size = browser_window_size(ctx.content_rect().size());
    let selected_entry = browser.selected.map(|sel| {
        browser
            .servers
            .iter()
            .find(|s| s.address == sel)
            .cloned()
            .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)))
    });

    egui::Window::new("etgold_server_browser")
        .id(egui::Id::new("etgold_server_browser"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(et_menu_frame())
        .fixed_size(win_size)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("PLAY"), |ui| {
                if let Some(at) = extras.last_refresh {
                    ui.label(
                        egui::RichText::new(format!("Updated {}", format_ago(at)))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
            ui.add_space(5.0);

            // Top split: ~75% left (MOTD + FILTERS) / ~25% right (PREVIEW)
            let total_w = ui.available_width();
            let gap = 6.0;
            let left_w = ((total_w - gap) * 0.75).floor().max(260.0);
            let right_w = (total_w - gap - left_w).max(160.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;

                // Left column: MOTD + FILTERS
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        et_subwindow(ui, &tr("MESSAGE OF THE DAY"), |ui| {
                            let text = motd_text
                                .map(str::trim)
                                .filter(|t| !t.is_empty())
                                .unwrap_or(DEFAULT_MOTD);
                            ui.label(quake_colored_layout_job(
                                text,
                                egui::FontId::monospace(11.5),
                                egui_colors::ET_TEXT_HOVER,
                            ));
                        });
                        ui.add_space(4.0);

                        let mut reset_filters = false;
                        et_subwindow_with_header(
                            ui,
                            &tr("FILTERS"),
                            |ui| {
                                let reset_resp = crate::ui::theme::et_styled_button(
                                    ui,
                                    &tr("RESET"),
                                    10.5,
                                    egui::vec2(48.0, 15.0),
                                    crate::ui::theme::EtButtonPalette::STANDARD,
                                    None,
                                );
                                crate::ui::theme::wire_ui_button_audio(
                                    ui,
                                    &reset_resp,
                                    crate::audio::UiAudioCue::Cancel,
                                );
                                if reset_resp.clicked() {
                                    reset_filters = true;
                                }
                            },
                            |ui| {
                                // 4 equal source buttons: INTERNET, FAVORITES, LOCAL, RECENT
                                let sources = [
                                    (BrowserSource::Internet, "INTERNET"),
                                    (BrowserSource::Favourites, "FAVORITES"),
                                    (BrowserSource::Lan, "LOCAL"),
                                    (BrowserSource::Recent, "RECENT"),
                                ];
                                let src_gap = 4.0;
                                let src_w = ((ui.available_width() - 3.0 * src_gap) / 4.0).max(56.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = src_gap;
                                    for (source, label) in sources {
                                        let active = extras.source == source;
                                        let size = egui::vec2(src_w, 22.0);
                                        if et_tab_button(ui, &tr(label), active, size).clicked()
                                            && extras.source != source
                                        {
                                            extras.source = source;
                                            switched_source = Some(source);
                                            dirty.extras = true;
                                        }
                                    }
                                });
                                let want_lan = extras.source == BrowserSource::Lan;
                                if browser.lan_mode != want_lan {
                                    browser.lan_mode = want_lan;
                                    dirty.browser = true;
                                }
                                if browser.filter_favorites_only {
                                    browser.filter_favorites_only = false;
                                    dirty.browser = true;
                                }

                                ui.add_space(4.0);

                                // Compact 3-column ET:Legacy filter grid
                                ui.columns(3, |cols| {
                                    // Col 1: Game Type, Compatible-only, Max Ping, Search
                                    cols[0].horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(tr("Type:"))
                                                .size(11.5)
                                                .color(egui_colors::ET_TEXT_BUTTON),
                                        );
                                        let current = extras
                                            .filters
                                            .gametype
                                            .and_then(|g| usize::try_from(g).ok())
                                            .and_then(|g| GAMETYPES.get(g))
                                            .map_or("All", |(name, _)| *name);
                                        egui::ComboBox::from_id_salt("browser_gametype_filter")
                                            .width((ui.available_width() - 4.0).max(90.0))
                                            .selected_text(current)
                                            .show_ui(ui, |ui| {
                                                if ui
                                                    .selectable_value(
                                                        &mut extras.filters.gametype,
                                                        None,
                                                        "All",
                                                    )
                                                    .changed()
                                                {
                                                    dirty.extras = true;
                                                }
                                                for (i, (name, _)) in GAMETYPES.iter().enumerate() {
                                                    if ui
                                                        .selectable_value(
                                                            &mut extras.filters.gametype,
                                                            i32::try_from(i).ok(),
                                                            *name,
                                                        )
                                                        .changed()
                                                    {
                                                        dirty.extras = true;
                                                    }
                                                }
                                            });
                                    });
                                    if cols[0]
                                        .checkbox(
                                            &mut browser.filter_compatible_only,
                                            egui::RichText::new(tr("Compatible only")).size(11.5),
                                        )
                                        .changed()
                                    {
                                        dirty.browser = true;
                                    }
                                    cols[0].horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new(tr("Ping:"))
                                                .size(11.5)
                                                .color(egui_colors::ET_TEXT_BUTTON),
                                        );
                                        if ui
                                            .add(
                                                egui::Slider::new(&mut browser.max_ping_ms, 0..=500)
                                                    .suffix(" ms"),
                                            )
                                            .changed()
                                        {
                                            dirty.browser = true;
                                        }
                                    });
                                    cols[0].horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(tex) = textures.get("ui/assets/filter_map") {
                                            draw_icon(ui, tex, 14.0);
                                        } else {
                                            ui.label(
                                                egui::RichText::new(tr("Search:"))
                                                    .size(11.5)
                                                    .color(egui_colors::ET_TEXT_BUTTON),
                                            );
                                        }
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut browser.search_text)
                                                    .desired_width(
                                                        (ui.available_width() - 4.0).max(80.0),
                                                    )
                                                    .hint_text("name / map / mod"),
                                            )
                                            .changed()
                                        {
                                            dirty.browser = true;
                                        }
                                    });

                                    // Col 2: Empty/Full, Password, Friendly Fire, Max Lives
                                    cols[1].horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if let Some(tex) =
                                            textures.get("ui/assets/filter_emptyfull")
                                        {
                                            draw_icon(ui, tex, 14.0);
                                        }
                                        dirty.browser |= bool_check_toggle(
                                            ui,
                                            textures,
                                            &tr("Non-empty"),
                                            &mut browser.filter_non_empty,
                                        );
                                        dirty.browser |= bool_check_toggle(
                                            ui,
                                            textures,
                                            &tr("Not full"),
                                            &mut browser.filter_not_full,
                                        );
                                    });
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_pass",
                                        &tr("Password"),
                                        &mut extras.filters.password,
                                    );
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_ff",
                                        &tr("Friendly Fire"),
                                        &mut extras.filters.friendly_fire,
                                    );
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_lives",
                                        &tr("Max Lives"),
                                        &mut extras.filters.maxlives,
                                    );
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[1],
                                        textures,
                                        "ui/assets/filter_pure",
                                        &tr("Pure"),
                                        &mut extras.filters.pure,
                                    );

                                    // Col 3: Weapon Limits, Antilag, Team Balance, Humans + More...
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_weap",
                                        &tr("Weapon Limits"),
                                        &mut extras.filters.weapons_restricted,
                                    );
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_antilag",
                                        &tr("Antilag"),
                                        &mut extras.filters.antilag,
                                    );
                                    dirty.extras |= tri_filter_row(
                                        &mut cols[2],
                                        textures,
                                        "ui/assets/filter_balance",
                                        &tr("Team Balance"),
                                        &mut extras.filters.balanced_teams,
                                    );
                                    cols[2].horizontal(|ui| {
                                        dirty.extras |= tri_filter_row(
                                            ui,
                                            textures,
                                            "ui/assets/filter_bots",
                                            &tr("Humans"),
                                            &mut extras.filters.humans,
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let more_label = if extras.show_filters {
                                                    tr("Less")
                                                } else {
                                                    tr("More...")
                                                };
                                                if ui
                                                    .selectable_label(
                                                        extras.show_filters,
                                                        egui::RichText::new(more_label).size(11.0),
                                                    )
                                                    .clicked()
                                                {
                                                    extras.show_filters = !extras.show_filters;
                                                    dirty.extras = true;
                                                }
                                            },
                                        );
                                    });
                                });

                                // Expanded "More..." include/exclude lists and add-favourite bar
                                if extras.show_filters {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        for (label, text) in [
                                            ("Map+", &mut extras.filters.map_include),
                                            ("Map-", &mut extras.filters.map_exclude),
                                            ("Name+", &mut extras.filters.name_include),
                                            ("Name-", &mut extras.filters.name_exclude),
                                        ] {
                                            ui.label(
                                                egui::RichText::new(format!("{label}:"))
                                                    .size(11.0)
                                                    .color(egui_colors::TEXT_MUTED),
                                            );
                                            if ui
                                                .add(
                                                    egui::TextEdit::singleline(text)
                                                        .desired_width(96.0)
                                                        .hint_text("a, b, c"),
                                                )
                                                .changed()
                                            {
                                                dirty.extras = true;
                                            }
                                        }
                                    });
                                }

                                if extras.show_filters
                                    || extras.source == BrowserSource::Favourites
                                {
                                    ui.add_space(3.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.label(
                                            egui::RichText::new(tr("Add favourite:"))
                                                .size(11.0)
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(
                                                    &mut extras.add_favourite_input,
                                                )
                                                .desired_width(150.0)
                                                .hint_text("ip[:port]"),
                                            )
                                            .changed()
                                        {
                                            dirty.extras = true;
                                        }
                                        if et_button(ui, &tr("ADD"), egui::vec2(48.0, 20.0))
                                            .clicked()
                                        {
                                            dirty.extras = true;
                                            match parse_server_address(&extras.add_favourite_input)
                                            {
                                                Some(addr) => {
                                                    browser.favorites.insert(addr);
                                                    dirty.browser = true;
                                                    pings.write(BrowserPingRequest {
                                                        addresses: vec![addr],
                                                        with_status: false,
                                                    });
                                                    extras.add_favourite_input.clear();
                                                    extras.add_favourite_status =
                                                        format!("Added {addr}.");
                                                }
                                                None => {
                                                    extras.add_favourite_status =
                                                        "Enter IP[:port], e.g. 192.0.2.1:27960"
                                                            .to_owned();
                                                }
                                            }
                                        }
                                        if !extras.add_favourite_status.is_empty() {
                                            ui.label(
                                                egui::RichText::new(&extras.add_favourite_status)
                                                    .size(11.0)
                                                    .color(egui_colors::TEXT_MUTED),
                                            );
                                        }
                                    });
                                }
                            },
                        );

                        if reset_filters {
                            extras.filters = BrowserFilters::default();
                            browser.filter_non_empty = false;
                            browser.filter_not_full = false;
                            browser.filter_compatible_only = true;
                            browser.max_ping_ms = 250;
                            browser.search_text.clear();
                            dirty.browser = true;
                            dirty.extras = true;
                        }
                    },
                );

                ui.add_space(gap);

                // Right column: PREVIEW
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        render_preview_pane(ui, textures, selected_entry.as_ref());
                    },
                );
            });

            ui.add_space(5.0);

            // Middle: SERVER BROWSER subwindow (leaves room for status + 2-row action bar)
            let bottom_reserved = 82.0;
            let browser_list_h = (ui.available_height() - bottom_reserved - 56.0).max(110.0);
            let total_servers = browser.servers.len();
            et_subwindow_with_header(
                ui,
                &tr("SERVER BROWSER"),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let refresh_resp = crate::ui::theme::et_styled_button(
                        ui,
                        &tr("REFRESH"),
                        10.5,
                        egui::vec2(58.0, 15.0),
                        crate::ui::theme::EtButtonPalette::STANDARD,
                        None,
                    );
                    crate::ui::theme::wire_ui_button_audio(
                        ui,
                        &refresh_resp,
                        crate::audio::UiAudioCue::Select,
                    );
                    if refresh_resp.clicked() {
                        do_refresh_list = true;
                    }
                    ui.label(
                        egui::RichText::new(format!("{} / {}", rows.len(), total_servers))
                            .size(11.0)
                            .monospace()
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                },
                |ui| {
                    let table_w = (ui.available_width() - 12.0).max(460.0);
                    let w_fav = 38.0;
                    let w_mod = 84.0;
                    let w_ping = 58.0;
                    let w_type = 46.0;
                    let w_players = 84.0;
                    let w_map = 128.0;
                    let w_name =
                        (table_w - w_fav - w_mod - w_ping - w_type - w_players - w_map).max(120.0);

                    // Clickable column header tabs
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let sort_by = browser.sort_by;
                        let asc = browser.sort_ascending;
                        if column_header_tab(
                            ui,
                            &tr("SERVER NAME"),
                            w_name,
                            sort_by == ServerSortColumn::Name,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Name);
                            dirty.browser = true;
                        }
                        if column_header_tab(
                            ui,
                            &tr("MAP"),
                            w_map,
                            sort_by == ServerSortColumn::Map,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Map);
                            dirty.browser = true;
                        }
                        if column_header_tab(
                            ui,
                            &tr("PLAYERS"),
                            w_players,
                            sort_by == ServerSortColumn::Players,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Players);
                            dirty.browser = true;
                        }
                        if column_header_tab(
                            ui,
                            &tr("TYPE"),
                            w_type,
                            sort_by == ServerSortColumn::GameType,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::GameType);
                            dirty.browser = true;
                        }
                        if column_header_tab(
                            ui,
                            &tr("PING"),
                            w_ping,
                            sort_by == ServerSortColumn::Ping,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Ping);
                            dirty.browser = true;
                        }
                        if column_header_tab(
                            ui,
                            &tr("MOD"),
                            w_mod,
                            sort_by == ServerSortColumn::Mod,
                            asc,
                            true,
                        )
                        .clicked()
                        {
                            browser.set_sort(ServerSortColumn::Mod);
                            dirty.browser = true;
                        }
                        column_header_tab(ui, &tr("FAV"), w_fav, false, false, false);
                    });

                    ui.add_space(2.0);

                    let scroll = egui::ScrollArea::vertical()
                        .id_salt("server_browser_rows")
                        .min_scrolled_height(browser_list_h)
                        .max_height(browser_list_h)
                        .auto_shrink([false, false]);
                    if rows.is_empty() {
                        scroll.show(ui, |ui| {
                            ui.add_space(16.0);
                            let hint = match extras.source {
                                BrowserSource::Favourites => {
                                    "No favourites yet. Star a server or add one by IP."
                                }
                                BrowserSource::Recent => "No recently joined servers.",
                                _ => {
                                    "No servers match the active filters. Try resetting filters or clicking Refresh."
                                }
                            };
                            ui.label(egui::RichText::new(hint).color(egui_colors::TEXT_MUTED));
                        });
                    } else {
                        let row_h = 21.0;
                        scroll.show_rows(ui, row_h, rows.len(), |ui, row_range| {
                            for idx in row_range {
                                let srv = &rows[idx];
                                let (row_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(table_w, row_h),
                                    egui::Sense::hover(),
                                );
                                let selected = browser.selected == Some(srv.address);
                                let data_rect = egui::Rect::from_min_max(
                                    row_rect.min,
                                    egui::pos2(row_rect.max.x - w_fav, row_rect.max.y),
                                );
                                let row_resp = ui
                                    .interact(
                                        data_rect,
                                        ui.id().with(("srv_row", srv.address)),
                                        egui::Sense::click(),
                                    )
                                    .on_hover_ui(|ui| {
                                        let hover_tip = match &srv.compatibility {
                                            ModCompatibility::Compatible => {
                                                format!("{}  (double-click to join)", srv.address)
                                            }
                                            ModCompatibility::Unsupported { reason, .. } => {
                                                format!("{}  — {reason}", srv.address)
                                            }
                                        };
                                        ui.label(hover_tip);
                                    });

                                if selected {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::ET_COLUMN_ACTIVE_HOVER,
                                    );
                                    ui.painter().rect_stroke(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER),
                                        egui::StrokeKind::Inside,
                                    );
                                } else if row_resp.hovered() {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        egui_colors::BG_HOVER,
                                    );
                                } else {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        egui::CornerRadius::ZERO,
                                        if idx % 2 == 1 {
                                            egui_colors::ET_ROW_ALT
                                        } else {
                                            egui_colors::ET_ROW_DARK
                                        },
                                    );
                                }

                                if row_resp.clicked() {
                                    select = Some(srv.address);
                                }
                                if row_resp.double_clicked() && srv.compatibility.is_compatible() {
                                    join_entry = Some(srv.clone());
                                }

                                // Paint column cells cleanly inside their exact column rectangles.
                                let scroll_clip = ui.clip_rect();
                                let mut x = row_rect.left();
                                let cell_rect = |left: f32, width: f32| {
                                    egui::Rect::from_min_max(
                                        egui::pos2(left + 4.0, row_rect.top()),
                                        egui::pos2(left + width - 3.0, row_rect.bottom()),
                                    )
                                };

                                // SERVER NAME (+ password icon)
                                {
                                    let rect = cell_rect(x, w_name);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.spacing_mut().item_spacing.x = 4.0;
                                    if srv.needs_password {
                                        if let Some(tex) = textures.get("ui/assets/filter_pass") {
                                            draw_icon(&mut cell, tex, 13.0);
                                        } else {
                                            cell.label(
                                                egui::RichText::new("PW")
                                                    .size(10.5)
                                                    .strong()
                                                    .monospace()
                                                    .color(egui_colors::ACCENT_GOLD),
                                            )
                                            .on_hover_text("Password protected");
                                        }
                                    }
                                    if srv.pure {
                                        cell.label(
                                            egui::RichText::new("P")
                                                .size(10.5)
                                                .strong()
                                                .monospace()
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text("Pure server (sv_pure 1)");
                                    }
                                    cell.label(quake_colored_layout_job(
                                        &srv.hostname,
                                        egui::FontId::monospace(11.5),
                                        egui_colors::ET_TEXT_HOVER,
                                    ));
                                }
                                x += w_name;

                                // MAP
                                {
                                    let rect = cell_rect(x, w_map);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.label(
                                        egui::RichText::new(&srv.map_name).size(11.5).monospace(),
                                    );
                                }
                                x += w_map;

                                // PLAYERS
                                {
                                    let rect = cell_rect(x, w_players);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let players_text = if srv.bot_players > 0 {
                                        format!(
                                            "{}(+{}b)/{}",
                                            srv.human_players, srv.bot_players, srv.max_players
                                        )
                                    } else {
                                        format!("{}/{}", srv.human_players, srv.max_players)
                                    };
                                    cell.label(
                                        egui::RichText::new(players_text).size(11.5).monospace(),
                                    );
                                }
                                x += w_players;

                                // TYPE
                                {
                                    let rect = cell_rect(x, w_type);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let gametype = extras
                                        .infos
                                        .get(&srv.address)
                                        .and_then(|i| i.get("gametype"))
                                        .and_then(|v| v.trim().parse::<i32>().ok());
                                    cell.label(
                                        egui::RichText::new(gametype_short(gametype))
                                            .size(11.5)
                                            .monospace()
                                            .color(egui_colors::ET_TEXT_BUTTON),
                                    );
                                }
                                x += w_type;

                                // PING
                                {
                                    let rect = cell_rect(x, w_ping);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    let ping_color = if srv.ping_ms < 60 {
                                        egui_colors::ACCENT_COMPATIBLE
                                    } else if srv.ping_ms < 130 {
                                        egui_colors::ACCENT_GOLD
                                    } else {
                                        egui_colors::ACCENT_CRIMSON
                                    };
                                    let ping_text = if srv.ping_ms
                                        >= crate::bridge::master::UNREACHABLE_PING_MS
                                    {
                                        "---".to_owned()
                                    } else {
                                        format!("{} ms", srv.ping_ms)
                                    };
                                    cell.label(
                                        egui::RichText::new(ping_text)
                                            .size(11.5)
                                            .monospace()
                                            .color(ping_color),
                                    );
                                }
                                x += w_ping;

                                // MOD (stock icon if loaded, else text badge fallback)
                                {
                                    let rect = cell_rect(x, w_mod);
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(rect)
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.set_clip_rect(rect.intersect(scroll_clip));
                                    cell.spacing_mut().item_spacing.x = 4.0;
                                    let icon_tex = textures.get(mod_icon_path(&srv.fs_game));
                                    match &srv.compatibility {
                                        ModCompatibility::Compatible => {
                                            let fs_game = if srv.fs_game.is_empty() {
                                                "etmain"
                                            } else {
                                                srv.fs_game.as_str()
                                            };
                                            if let Some(tex) = icon_tex {
                                                draw_icon(&mut cell, tex, 14.0).on_hover_text(
                                                    "Supported etmain / ET:Legacy Protocol 84 server.",
                                                );
                                                cell.label(
                                                    egui::RichText::new(fs_game)
                                                        .size(11.0)
                                                        .color(egui_colors::ACCENT_COMPATIBLE),
                                                );
                                            } else {
                                                cell.label(
                                                    egui::RichText::new(format!("● {fs_game}"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(egui_colors::ACCENT_COMPATIBLE),
                                                )
                                                .on_hover_text(
                                                    "Supported etmain / ET:Legacy Protocol 84 server.",
                                                );
                                            }
                                        }
                                        ModCompatibility::Unsupported { mod_name, reason } => {
                                            if let Some(tex) = icon_tex {
                                                draw_icon(&mut cell, tex, 14.0)
                                                    .on_hover_text(reason);
                                                cell.label(
                                                    egui::RichText::new(mod_name)
                                                        .size(11.0)
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .on_hover_text(reason);
                                            } else {
                                                cell.label(
                                                    egui::RichText::new(format!("✖ {mod_name}"))
                                                        .size(11.0)
                                                        .strong()
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .on_hover_text(reason);
                                            }
                                        }
                                    }
                                }
                                x += w_mod;

                                // FAV (+ remove button on Recent tab)
                                {
                                    let mut cell = ui.new_child(
                                        egui::UiBuilder::new()
                                            .max_rect(cell_rect(x, w_fav))
                                            .layout(egui::Layout::left_to_right(
                                                egui::Align::Center,
                                            )),
                                    );
                                    cell.spacing_mut().item_spacing.x = 2.0;
                                    let is_fav = browser.is_favorite(srv.address);
                                    if cell
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(if is_fav {
                                                    "★"
                                                } else {
                                                    "☆"
                                                })
                                                .size(12.0)
                                                .color(if is_fav {
                                                    egui_colors::ACCENT_GOLD
                                                } else {
                                                    egui_colors::TEXT_MUTED
                                                }),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text(if is_fav {
                                            "Remove favourite"
                                        } else {
                                            "Add favourite"
                                        })
                                        .clicked()
                                    {
                                        toggle_fav = Some(srv.address);
                                    }
                                    if extras.source == BrowserSource::Recent
                                        && cell
                                            .add(
                                                egui::Button::new(
                                                    egui::RichText::new("✖")
                                                        .size(10.5)
                                                        .color(egui_colors::ACCENT_CRIMSON),
                                                )
                                                .frame(false),
                                            )
                                            .on_hover_text("Remove from recent")
                                            .clicked()
                                    {
                                        remove_recent = Some(srv.address);
                                    }
                                }
                            }
                        });
                    }
                },
            );

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&browser.status_message)
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);

            // Bottom 2-row classic action bar (`ui/playonline.menu`)
            let row_gap = 6.0;
            let w4 = ((ui.available_width() - 3.0 * row_gap) / 4.0).max(80.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = row_gap;
                if et_button(ui, &tr("REFRESH LIST"), egui::vec2(w4, 24.0)).clicked() {
                    do_refresh_list = true;
                }
                if et_button(ui, &tr("CONNECT TO IP"), egui::vec2(w4, 24.0)).clicked() {
                    extras.toggle_connect_to_ip();
                    dirty.extras = true;
                }
                if et_button(ui, &tr("SERVER INFO"), egui::vec2(w4, 24.0)).clicked() {
                    extras.toggle_server_info();
                    dirty.extras = true;
                    if extras.show_server_info
                        && let Some(sel) = browser.selected
                        && browser.selected_players.is_empty()
                    {
                        actions.write(ServerBrowserActionEvent::RequestStatus(sel));
                    }
                }
                let fav_btn_label = match browser.selected {
                    Some(sel) if browser.is_favorite(sel) => tr("UNFAVOURITE"),
                    _ => tr("FAVOURITE"),
                };
                if et_button(ui, &fav_btn_label, egui::vec2(w4, 24.0)).clicked() {
                    if let Some(sel) = browser.selected {
                        toggle_fav = Some(sel);
                    } else if extras.source != BrowserSource::Favourites {
                        extras.source = BrowserSource::Favourites;
                        switched_source = Some(BrowserSource::Favourites);
                        dirty.extras = true;
                    }
                }
            });

            ui.add_space(4.0);
            let w2 = ((ui.available_width() - row_gap) / 2.0).max(120.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = row_gap;
                if et_button(ui, &tr("BACK"), egui::vec2(w2, 26.0)).clicked() {
                    extras.close_modals();
                    dirty.extras = true;
                    next_screen.set(UiScreen::MainMenu);
                }
                let can_join = selected_entry
                    .as_ref()
                    .is_some_and(|s| s.compatibility.is_compatible());
                let join_resp = ui
                    .add_enabled_ui(can_join, |ui| {
                        et_primary_button(ui, &tr("JOIN SERVER"), egui::vec2(w2, 26.0))
                    })
                    .inner;
                if let Some(ServerEntry {
                    compatibility: ModCompatibility::Unsupported { reason, .. },
                    ..
                }) = &selected_entry
                {
                    let _ = join_resp.on_disabled_hover_text(reason);
                } else if join_resp.clicked()
                    && let Some(entry) = selected_entry.clone()
                {
                    join_entry = Some(entry);
                }
            });
        });

    if extras.show_connect_to_ip {
        render_connect_to_ip_modal(ctx, browser, extras, &mut connect_to, &mut dirty);
    }
    if extras.show_server_info {
        render_server_info_modal(
            ctx,
            browser,
            extras,
            &mut refresh_one,
            &mut toggle_fav,
            &mut dirty,
        );
    }

    if do_refresh_list {
        trigger_source_refresh(extras.source, browser, extras, actions, pings);
        dirty.browser = true;
        dirty.extras = true;
    } else if let Some(source) = switched_source {
        match source {
            BrowserSource::Internet => {
                if should_auto_refresh_master_list(
                    BrowserSource::Internet,
                    internet_servers_empty(browser, extras),
                    extras.last_refresh.map(|at| at.elapsed()),
                ) {
                    trigger_source_refresh(
                        BrowserSource::Internet,
                        browser,
                        extras,
                        actions,
                        pings,
                    );
                    dirty.browser = true;
                    dirty.extras = true;
                }
            }
            BrowserSource::Lan => {
                if lan_servers_empty(browser, extras) {
                    trigger_source_refresh(BrowserSource::Lan, browser, extras, actions, pings);
                    dirty.browser = true;
                    dirty.extras = true;
                }
            }
            BrowserSource::Favourites | BrowserSource::Recent => {
                let missing = uncached_saved_addresses(source, browser, extras);
                if !missing.is_empty() {
                    pings.write(BrowserPingRequest {
                        addresses: missing,
                        with_status: false,
                    });
                }
            }
        }
    }
    if let Some(addr) = toggle_fav {
        dirty.browser = true;
        if !browser.toggle_favorite(addr) {
            extras.favourite_names.remove(&addr);
            dirty.extras = true;
        }
    }
    if let Some(addr) = remove_recent {
        extras.recent.retain(|(a, _)| *a != addr);
        dirty.extras = true;
    }
    if let Some(addr) = select
        && browser.selected != Some(addr)
    {
        browser.selected = Some(addr);
        browser.selected_players.clear();
        dirty.browser = true;
        actions.write(ServerBrowserActionEvent::RequestStatus(addr));
    }
    if let Some(addr) = refresh_one {
        browser.selected_players.clear();
        dirty.browser = true;
        pings.write(BrowserPingRequest {
            addresses: vec![addr],
            with_status: true,
        });
    }
    if let Some(srv) = join_entry {
        browser.selected = Some(srv.address);
        dirty.browser = true;
        if srv.needs_password {
            // `g_needpass`: ask before connecting.
            connection.dialog = Some(ConnectionDialog::Password {
                server: srv.address.to_string(),
                message: String::new(),
                input: String::new(),
            });
        } else {
            connect_to = Some(srv.address.to_string());
        }
    }
    if let Some(addr_str) = connect_to {
        browser.status_message = format!("Connecting to {addr_str}...");
        dirty.browser = true;
        actions.write(ServerBrowserActionEvent::ConnectTo(addr_str));
    }
    dirty
}
