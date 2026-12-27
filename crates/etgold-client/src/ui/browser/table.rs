//! SERVER BROWSER subwindow: sortable column headers and the server table.

use super::*;

/// Compact badge label and descriptive tooltip for an ETGold server (`etgold_mode` + optional
/// `etgold_min`).
#[must_use]
pub(super) fn etgold_server_badge(
    mode: EtGoldServerMode,
    min_version: Option<SemVer>,
) -> (&'static str, String) {
    let (label, desc) = match mode {
        EtGoldServerMode::Classic => ("ETG", "ETGold Classic"),
        EtGoldServerMode::Native => ("ETG NATIVE", "ETGold Native"),
    };
    let tooltip = match min_version {
        Some(min) => format!("{desc} (min v{min})"),
        None => desc.to_owned(),
    };
    (label, tooltip)
}

pub(super) fn column_header_tab(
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

/// SERVER BROWSER subwindow: sortable column headers and the server table filling `list_height`.
#[allow(clippy::too_many_lines)]
pub(super) fn render_server_table(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    rows: &[CachedRow],
    browser: &mut ServerBrowserState,
    extras: &BrowserExtras,
    intents: &mut BrowserIntents,
    list_height: f32,
) {
    let browser_list_h = (list_height - 58.0).max(120.0);
    let total_servers = browser.servers.len();
    et_subwindow_with_header(
        ui,
        &tr("SERVERS"),
        |ui| {
            ui.label(
                egui::RichText::new(format!("{} / {}", rows.len(), total_servers))
                    .size(11.0)
                    .monospace()
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
        },
        |ui| {
            let table_w = (ui.available_width() - 10.0).max(400.0);
            let w_fav = 34.0;
            let w_mod = 78.0;
            let w_ping = 54.0;
            let w_type = 42.0;
            let w_players = 76.0;
            let w_map = 112.0;
            let w_name = (table_w - w_fav - w_mod - w_ping - w_type - w_players - w_map).max(110.0);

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
                let row_h = 25.0;
                scroll.show_rows(ui, row_h, rows.len(), |ui, row_range| {
                    for idx in row_range {
                        let Some(srv) = rows[idx].resolve(&browser.servers) else {
                            continue;
                        };
                        let (row_rect, _) = ui
                            .allocate_exact_size(egui::vec2(table_w, row_h), egui::Sense::hover());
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
                                let pb = if srv.punkbuster { " [PB]" } else { "" };
                                let mut hover_tip = match &srv.compatibility {
                                    ModCompatibility::Compatible => {
                                        format!("{}{pb}  (double-click to join)", srv.address)
                                    }
                                    ModCompatibility::CommunityMod { note, .. } => {
                                        format!("{}{pb}  — {note}", srv.address)
                                    }
                                    ModCompatibility::Unsupported { reason, .. } => {
                                        format!("{}  — {reason}", srv.address)
                                    }
                                };
                                if srv.punkbuster {
                                    hover_tip.push_str(
                                        "\nPunkBuster server: ETGold does not run PunkBuster, so \
                                         servers that enforce it may refuse the connection.",
                                    );
                                }
                                ui.label(hover_tip);
                            });

                        if selected {
                            ui.painter().rect_filled(
                                row_rect,
                                egui::CornerRadius::ZERO,
                                egui_colors::ET_OLIVE_ACTIVE,
                            );
                            ui.painter().rect_filled(
                                egui::Rect::from_min_max(
                                    row_rect.min,
                                    egui::pos2(row_rect.left() + 3.0, row_rect.bottom()),
                                ),
                                egui::CornerRadius::ZERO,
                                egui_colors::ET_TEXT_HOVER,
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
                            intents.select = Some(srv.address);
                        }
                        if row_resp.double_clicked() && srv.compatibility.is_compatible() {
                            intents.join_entry = Some(srv.clone());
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
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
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
                            if let Some(mode) = srv.etgold_mode {
                                let (label, tooltip) = etgold_server_badge(mode, srv.etgold_min);
                                let (fill, stroke_col, text_color) = match mode {
                                    EtGoldServerMode::Classic => (
                                        egui_colors::ET_HEADER_OLIVE,
                                        egui_colors::ET_BORDER,
                                        egui_colors::ET_TEXT_HOVER,
                                    ),
                                    EtGoldServerMode::Native => (
                                        egui_colors::ET_OLIVE_ACTIVE,
                                        egui_colors::ET_BORDER_HOVER,
                                        egui_colors::ET_TEXT_HOVER,
                                    ),
                                };
                                egui::Frame::new()
                                    .fill(fill)
                                    .stroke(egui::Stroke::new(1.0, stroke_col))
                                    .corner_radius(egui::CornerRadius::ZERO)
                                    .inner_margin(egui::Margin::symmetric(4, 0))
                                    .show(&mut cell, |ui| {
                                        ui.label(
                                            egui::RichText::new(label)
                                                .size(9.5)
                                                .strong()
                                                .monospace()
                                                .color(text_color),
                                        )
                                        .on_hover_text(tooltip);
                                    });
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
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            cell.set_clip_rect(rect.intersect(scroll_clip));
                            cell.label(
                                egui::RichText::new(crate::ui::map_label(&srv.map_name))
                                    .size(11.5)
                                    .monospace(),
                            );
                        }
                        x += w_map;

                        // PLAYERS
                        {
                            let rect = cell_rect(x, w_players);
                            let mut cell = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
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
                            cell.label(egui::RichText::new(players_text).size(11.5).monospace());
                        }
                        x += w_players;

                        // TYPE
                        {
                            let rect = cell_rect(x, w_type);
                            let mut cell = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            cell.set_clip_rect(rect.intersect(scroll_clip));
                            let gametype = extras.parsed_info(srv.address).gametype;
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
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            cell.set_clip_rect(rect.intersect(scroll_clip));
                            let ping_color = if srv.ping_ms < 60 {
                                egui_colors::ACCENT_COMPATIBLE
                            } else if srv.ping_ms < 130 {
                                egui_colors::ACCENT_GOLD
                            } else {
                                egui_colors::ACCENT_CRIMSON
                            };
                            let ping_text =
                                if srv.ping_ms >= crate::bridge::master::UNREACHABLE_PING_MS {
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
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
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
                                ModCompatibility::CommunityMod { mod_name, note, .. } => {
                                    let display = if srv.punkbuster {
                                        format!("{mod_name} [PB]")
                                    } else {
                                        mod_name.clone()
                                    };
                                    if let Some(tex) = icon_tex {
                                        draw_icon(&mut cell, tex, 14.0).on_hover_text(note);
                                        cell.label(
                                            egui::RichText::new(&display)
                                                .size(11.0)
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text(note);
                                    } else {
                                        cell.label(
                                            egui::RichText::new(format!("◆ {display}"))
                                                .size(11.0)
                                                .strong()
                                                .color(egui_colors::ACCENT_COMPATIBLE),
                                        )
                                        .on_hover_text(note);
                                    }
                                }
                                ModCompatibility::Unsupported { mod_name, reason } => {
                                    if let Some(tex) = icon_tex {
                                        draw_icon(&mut cell, tex, 14.0).on_hover_text(reason);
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

                        // FAV
                        {
                            let rect = egui::Rect::from_min_max(
                                egui::pos2(x, row_rect.top()),
                                egui::pos2(x + w_fav, row_rect.bottom()),
                            );
                            let mut cell =
                                ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(
                                    egui::Layout::centered_and_justified(
                                        egui::Direction::LeftToRight,
                                    ),
                                ));
                            cell.set_clip_rect(rect.intersect(scroll_clip));
                            let is_fav = browser.is_favorite(srv.address);
                            if cell
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new(if is_fav { "★" } else { "☆" })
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
                                    "Remove favorite"
                                } else {
                                    "Add favorite"
                                })
                                .clicked()
                            {
                                intents.toggle_fav = Some(srv.address);
                            }
                        }
                    }
                });
            }
        },
    );
}
