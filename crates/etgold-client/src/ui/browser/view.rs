//! Server Browser page (`ui/playonline.menu`): source tabs, filters, server table and details.

use super::*;

pub(super) fn draw_icon(ui: &mut egui::Ui, tex: egui::TextureId, size: f32) -> egui::Response {
    ui.add(egui::Image::new(egui::load::SizedTexture::new(
        tex,
        egui::vec2(size, size),
    )))
}

/// Player list + serverinfo key/values, shared by the browser details pane and the in-game
/// server info window.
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

pub(super) fn render_preview_pane(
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
            if let Some(mode) = srv.etgold_mode {
                let (_, tooltip) = etgold_server_badge(mode, srv.etgold_min);
                ui.label(
                    egui::RichText::new(tooltip)
                        .size(10.5)
                        .color(egui_colors::ACCENT_GOLD),
                );
            }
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

/// Actions requested while drawing the browser window, applied after it is laid out.
#[derive(Default)]
pub(super) struct BrowserIntents {
    pub(super) toggle_fav: Option<SocketAddr>,
    pub(super) connect_to: Option<String>,
    pub(super) select: Option<SocketAddr>,
    pub(super) refresh_one: Option<SocketAddr>,
    pub(super) remove_recent: Option<SocketAddr>,
    pub(super) join_entry: Option<ServerEntry>,
    pub(super) refresh_list: bool,
    pub(super) switched_source: Option<BrowserSource>,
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
) {
    let mut intents = BrowserIntents::default();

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

                        render_filters_panel(ui, textures, browser, extras, pings, &mut intents);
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

            render_server_table(ui, textures, rows, browser, extras, &mut intents);

            render_action_bar(
                ui,
                selected_entry.as_ref(),
                next_screen,
                browser,
                extras,
                actions,
                &mut intents,
            );
        });

    if extras.show_connect_to_ip {
        render_connect_to_ip_modal(ctx, browser, extras, &mut intents.connect_to);
    }
    if extras.show_server_info {
        render_server_info_modal(
            ctx,
            browser,
            extras,
            &mut intents.refresh_one,
            &mut intents.toggle_fav,
        );
    }

    if intents.refresh_list {
        trigger_source_refresh(extras.source, browser, extras, actions, pings);
    } else if let Some(source) = intents.switched_source {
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
                }
            }
            BrowserSource::Lan => {
                if lan_servers_empty(browser, extras) {
                    trigger_source_refresh(BrowserSource::Lan, browser, extras, actions, pings);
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
    if let Some(addr) = intents.toggle_fav
        && !browser.toggle_favorite(addr)
    {
        extras.favourite_names.remove(&addr);
    }
    if let Some(addr) = intents.remove_recent {
        extras.recent.retain(|(a, _)| *a != addr);
    }
    if let Some(addr) = intents.select
        && browser.selected != Some(addr)
    {
        browser.selected = Some(addr);
        browser.selected_players.clear();
        actions.write(ServerBrowserActionEvent::RequestStatus(addr));
    }
    if let Some(addr) = intents.refresh_one {
        browser.selected_players.clear();
        pings.write(BrowserPingRequest {
            addresses: vec![addr],
            with_status: true,
        });
    }
    if let Some(srv) = intents.join_entry {
        browser.selected = Some(srv.address);
        if srv.needs_password {
            // `g_needpass`: ask before connecting.
            connection.dialog = Some(ConnectionDialog::Password {
                server: srv.address.to_string(),
                message: String::new(),
                input: String::new(),
            });
        } else {
            intents.connect_to = Some(srv.address.to_string());
        }
    }
    if let Some(addr_str) = intents.connect_to {
        browser.status_message = format!("Connecting to {addr_str}...");
        actions.write(ServerBrowserActionEvent::ConnectTo(addr_str));
    }
}

/// Bottom two-row action bar (`ui/playonline.menu`).
fn render_action_bar(
    ui: &mut egui::Ui,
    selected_entry: Option<&ServerEntry>,
    next_screen: &mut NextState<UiScreen>,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    actions: &mut MessageWriter<ServerBrowserActionEvent>,
    intents: &mut BrowserIntents,
) {
    let row_gap = 6.0;
    let w4 = ((ui.available_width() - 3.0 * row_gap) / 4.0).max(80.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = row_gap;
        if et_button(ui, &tr("REFRESH LIST"), egui::vec2(w4, 24.0)).clicked() {
            intents.refresh_list = true;
        }
        if et_button(ui, &tr("CONNECT TO IP"), egui::vec2(w4, 24.0)).clicked() {
            extras.toggle_connect_to_ip();
        }
        if et_button(ui, &tr("SERVER INFO"), egui::vec2(w4, 24.0)).clicked() {
            extras.toggle_server_info();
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
                intents.toggle_fav = Some(sel);
            } else if extras.source != BrowserSource::Favourites {
                extras.source = BrowserSource::Favourites;
                intents.switched_source = Some(BrowserSource::Favourites);
            }
        }
    });

    ui.add_space(4.0);
    let w2 = ((ui.available_width() - row_gap) / 2.0).max(120.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = row_gap;
        if et_button(ui, &tr("BACK"), egui::vec2(w2, 26.0)).clicked() {
            extras.close_modals();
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
        }) = selected_entry
        {
            let _ = join_resp.on_disabled_hover_text(reason);
        } else if join_resp.clicked()
            && let Some(entry) = selected_entry.cloned()
        {
            intents.join_entry = Some(entry);
        }
    });
}
