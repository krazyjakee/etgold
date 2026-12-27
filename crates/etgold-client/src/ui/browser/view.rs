//! Server Browser page (`ui/playonline.menu`): source tabs, filters, server table and details.

use super::*;

/// Returns the name of a closed-source mod anti-cheat explicitly advertised as enabled in a
/// server's `getstatus` rules (`n_NxAC > 0` on N!tmod, `b_anticheat != 0` on ETPro), or `None`
/// when disabled or absent.
#[must_use]
pub(super) fn enforced_mod_anticheat_from_rules(info: &InfoString) -> Option<&'static str> {
    if info
        .get("n_NxAC")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_some_and(|v| v > 0)
    {
        Some("N!tmod NxAC")
    } else if info
        .get("b_anticheat")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_some_and(|v| v != 0)
    {
        Some("ETPro b_anticheat")
    } else {
        None
    }
}

/// Returns `true` when `getstatus` explicitly reports the mod's anti-cheat as disabled (`0`),
/// so the inspector does not show a generic advisory alongside an explicitly off setting.
fn mod_anticheat_explicitly_disabled(info: &InfoString) -> bool {
    info.get("n_NxAC")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .is_some_and(|v| v == 0)
        || info
            .get("b_anticheat")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .is_some_and(|v| v == 0)
}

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
                .color(egui_colors::ET_TEXT_HOVER),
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
                .color(egui_colors::ET_TEXT_HOVER),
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

/// Unified right-hand Server Inspector: levelshot preview, metadata, tabbed `PLAYERS` / `RULES`
/// list, and sticky bottom `JOIN SERVER` + Favorite / Copy IP / Refresh controls.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn render_server_inspector(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    selected_entry: Option<&ServerEntry>,
    browser: &ServerBrowserState,
    extras: &mut BrowserExtras,
    intents: &mut BrowserIntents,
    inspector_height: f32,
) {
    et_subwindow(ui, &tr("SERVER INSPECTOR"), |ui| {
        let preview_w = ui.available_width().max(160.0);
        let preview_h = (preview_w * 0.50).clamp(96.0, 134.0);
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
                .map(|s| crate::ui::map_label(&s.map_name))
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

        ui.add_space(6.0);
        if let Some(srv) = selected_entry {
            let fs_game = if srv.fs_game.is_empty() {
                "etmain"
            } else {
                srv.fs_game.as_str()
            };
            ui.add(
                egui::Label::new(quake_colored_layout_job(
                    &srv.hostname,
                    egui::FontId::monospace(11.5),
                    egui_colors::ET_TEXT_HOVER,
                ))
                .truncate(),
            );
            ui.add_space(3.0);

            let gametype = extras.parsed_info(srv.address).gametype;
            let ping_text = if srv.ping_ms >= crate::bridge::master::UNREACHABLE_PING_MS {
                "---".to_owned()
            } else {
                format!("{} ms", srv.ping_ms)
            };
            let players_text = if srv.bot_players > 0 {
                format!(
                    "{} (+{} bots) / {}",
                    srv.human_players, srv.bot_players, srv.max_players
                )
            } else {
                format!("{} / {}", srv.human_players, srv.max_players)
            };
            egui::Grid::new("browser_inspector_meta")
                .num_columns(2)
                .spacing([8.0, 2.0])
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new("Map:")
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new(crate::ui::map_label(&srv.map_name))
                            .monospace()
                            .size(11.0)
                            .color(egui_colors::ET_TEXT_HOVER),
                    );
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Players:")
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new(players_text)
                            .monospace()
                            .size(11.0)
                            .color(egui_colors::ET_TEXT_HOVER),
                    );
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Mode:")
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new(format!(
                            "{}  •  {fs_game}  •  {ping_text}",
                            gametype_label(gametype)
                        ))
                        .size(10.5)
                        .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    ui.end_row();

                    ui.label(
                        egui::RichText::new("Address:")
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.label(
                        egui::RichText::new(srv.address.to_string())
                            .monospace()
                            .size(10.5)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.end_row();
                });

            if let Some(mode) = srv.etgold_mode {
                let (_, tooltip) = etgold_server_badge(mode, srv.etgold_min);
                ui.label(
                    egui::RichText::new(tooltip)
                        .monospace()
                        .size(10.5)
                        .color(egui_colors::ET_TEXT_HOVER),
                );
            }

            ui.add_space(6.0);
            // Inline Players / Rules tabs (eliminates separate Server Info modal hop).
            let tab_w = ((ui.available_width() - 4.0) * 0.5).max(60.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let players_label =
                    format!("{} ({})", tr("PLAYERS"), browser.selected_players.len());
                if et_tab_button(
                    ui,
                    &players_label,
                    extras.inspector_tab == BrowserInspectorTab::Players,
                    egui::vec2(tab_w, 22.0),
                )
                .clicked()
                {
                    extras.inspector_tab = BrowserInspectorTab::Players;
                }
                if et_tab_button(
                    ui,
                    &tr("RULES"),
                    extras.inspector_tab == BrowserInspectorTab::Rules,
                    egui::vec2(tab_w, 22.0),
                )
                .clicked()
                {
                    extras.inspector_tab = BrowserInspectorTab::Rules;
                }
            });
            ui.add_space(4.0);

            let list_h = (inspector_height - preview_h - 242.0).max(68.0);
            let info = extras
                .status_infos
                .get(&srv.address)
                .or_else(|| extras.infos.get(&srv.address));
            egui::ScrollArea::vertical()
                .id_salt(("browser_inspector_scroll", extras.inspector_tab as u8))
                .min_scrolled_height(list_h)
                .max_height(list_h)
                .auto_shrink([false, false])
                .show(ui, |ui| match extras.inspector_tab {
                    BrowserInspectorTab::Players => {
                        if browser.selected_players.is_empty() {
                            ui.label(
                                egui::RichText::new(tr("No active players reported."))
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        } else {
                            let mut sorted: Vec<&StatusPlayer> =
                                browser.selected_players.iter().collect();
                            sorted.sort_by_key(|p| std::cmp::Reverse(p.score));
                            egui::Grid::new("browser_inspector_players")
                                .num_columns(3)
                                .striped(true)
                                .spacing([8.0, 2.0])
                                .show(ui, |ui| {
                                    for p in sorted {
                                        ui.add(
                                            egui::Label::new(quake_colored_layout_job(
                                                &p.name,
                                                egui::FontId::monospace(11.0),
                                                egui_colors::ET_TEXT_HOVER,
                                            ))
                                            .truncate(),
                                        );
                                        ui.label(
                                            egui::RichText::new(p.score.to_string())
                                                .monospace()
                                                .size(10.5)
                                                .color(egui_colors::ET_TEXT_BUTTON),
                                        );
                                        let ping = if p.ping == 0 {
                                            "BOT".to_owned()
                                        } else {
                                            format!("{}ms", p.ping)
                                        };
                                        ui.label(
                                            egui::RichText::new(ping)
                                                .monospace()
                                                .size(10.5)
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                        ui.end_row();
                                    }
                                });
                        }
                    }
                    BrowserInspectorTab::Rules => match info.filter(|i| !i.is_empty()) {
                        None => {
                            ui.label(
                                egui::RichText::new(tr("Waiting for reply..."))
                                    .size(11.0)
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                        Some(info) => {
                            let mut pairs: Vec<(&str, &str)> = info.iter().collect();
                            pairs.sort_unstable_by(|(a, _), (b, _)| cmp_ascii_ignore_case(a, b));
                            egui::Grid::new("browser_inspector_rules")
                                .num_columns(2)
                                .striped(true)
                                .spacing([8.0, 2.0])
                                .show(ui, |ui| {
                                    for (k, v) in pairs {
                                        ui.label(
                                            egui::RichText::new(k)
                                                .monospace()
                                                .size(10.5)
                                                .color(egui_colors::TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::Label::new(quake_colored_layout_job(
                                                v,
                                                egui::FontId::monospace(10.5),
                                                egui_colors::ET_TEXT_HOVER,
                                            ))
                                            .truncate(),
                                        );
                                        ui.end_row();
                                    }
                                });
                        }
                    },
                });

            ui.add_space(6.0);
            // Primary Join CTA + Secondary Actions.
            let full_w = ui.available_width().max(140.0);
            let can_join = srv.compatibility.is_compatible();
            let join_label = if can_join {
                if srv.needs_password {
                    tr("JOIN (PASSWORD)")
                } else {
                    tr("JOIN SERVER")
                }
            } else {
                tr("UNSUPPORTED MOD")
            };
            let join_resp = ui
                .add_enabled_ui(can_join, |ui| {
                    et_primary_button(ui, &join_label, egui::vec2(full_w, 32.0))
                })
                .inner;
            if srv.punkbuster {
                ui.label(
                    egui::RichText::new(tr("PunkBuster enabled on server (cl_punkbuster 1)"))
                        .size(10.5)
                        .color(egui_colors::ET_TEXT_HOVER),
                );
                ui.add_space(4.0);
            }
            if let Some(ac_name) = info.and_then(enforced_mod_anticheat_from_rules) {
                ui.label(
                    egui::RichText::new(format!(
                        "Warning: {ac_name} enabled — ETGold does not run this mod's binary \
                         anti-cheat, so this server will likely kick or ban you."
                    ))
                    .size(10.5)
                    .color(egui_colors::ACCENT_CRIMSON),
                );
                ui.add_space(4.0);
            } else if let ModCompatibility::CommunityMod { profile, .. } = &srv.compatibility
                && profile.capabilities().may_require_native_bridge
                && !info.is_some_and(mod_anticheat_explicitly_disabled)
            {
                ui.label(
                    egui::RichText::new(format!(
                        "{}: servers enforcing closed-source client anti-cheat may kick or ban \
                         ETGold.",
                        profile.capabilities().display_name
                    ))
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
                );
                ui.add_space(4.0);
            }
            if let ModCompatibility::Unsupported { reason, .. } = &srv.compatibility {
                let _ = join_resp.on_disabled_hover_text(reason);
            } else if join_resp.clicked() {
                intents.join_entry = Some(srv.clone());
            }

            ui.add_space(4.0);
            let gap = 4.0;
            let refresh_w = 32.0;
            let half_w = ((full_w - refresh_w - 2.0 * gap) * 0.5).max(56.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let fav_label = if browser.is_favorite(srv.address) {
                    tr("UNFAVORITE")
                } else {
                    tr("FAVORITE")
                };
                if et_button(ui, &fav_label, egui::vec2(half_w, 24.0)).clicked() {
                    intents.toggle_fav = Some(srv.address);
                }
                if et_button(ui, &tr("COPY IP"), egui::vec2(half_w, 24.0)).clicked() {
                    ui.ctx().copy_text(srv.address.to_string());
                    intents.copied_ip = Some(srv.address);
                }
                if et_button(ui, "R", egui::vec2(refresh_w, 24.0))
                    .on_hover_text(tr("Refresh selected server"))
                    .clicked()
                {
                    intents.refresh_one = Some(srv.address);
                }
            });
        } else {
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(tr(
                    "Select a server to inspect players, rules, and map preview.",
                ))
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
    pub(super) join_entry: Option<ServerEntry>,
    pub(super) copied_ip: Option<SocketAddr>,
    pub(super) refresh_list: bool,
    pub(super) switched_source: Option<BrowserSource>,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn render_server_browser(
    ctx: &egui::Context,
    textures: &BrowserTextures,
    rows: &[CachedRow],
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
            .get_server(sel)
            .cloned()
            .unwrap_or_else(|| placeholder_entry(sel, extras.known_name(sel)))
    });

    if !ctx.egui_wants_keyboard_input()
        && !extras.show_connect_to_ip
        && !extras.show_server_info
        && connection.dialog.is_none()
        && ctx.input(|i| i.key_pressed(egui::Key::Enter))
        && let Some(entry) = selected_entry
            .as_ref()
            .filter(|s| s.compatibility.is_compatible())
    {
        intents.join_entry = Some(entry.clone());
    }

    let active_motd = motd_text
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case(DEFAULT_MOTD))
        .filter(|_| !extras.motd_dismissed);

    let browser_frame =
        et_menu_frame().fill(egui::Color32::from_rgba_premultiplied(10, 12, 10, 152));
    egui::Window::new("etgold_server_browser")
        .id(egui::Id::new("etgold_server_browser"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .title_bar(false)
        .frame(browser_frame)
        .fixed_size(win_size)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("PLAY ONLINE"), |ui| {
                if et_cancel_button(ui, &tr("BACK"), egui::vec2(64.0, 18.0)).clicked() {
                    extras.close_modals();
                    next_screen.set(UiScreen::MainMenu);
                }
                if let Some(at) = extras.last_refresh {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("Updated {}", format_ago(at)))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                }
            });
            ui.add_space(4.0);

            // Conditional 1-line dismissible MOTD strip (only shown when a real MOTD arrived).
            if let Some(motd) = active_motd {
                et_box_frame(
                    egui::Color32::from_rgba_premultiplied(0, 0, 0, 92),
                    egui_colors::ET_BORDER,
                    egui::Margin::symmetric(8, 3),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("MOTD")
                                .monospace()
                                .size(10.5)
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        ui.add(
                            egui::Label::new(quake_colored_layout_job(
                                motd,
                                egui::FontId::monospace(11.0),
                                egui_colors::ET_TEXT_BUTTON,
                            ))
                            .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_close_x_button(ui).clicked() {
                                extras.motd_dismissed = true;
                            }
                        });
                    });
                });
                ui.add_space(4.0);
            }

            // Slim 2-row toolbar + collapsible advanced rules drawer.
            render_filters_panel(ui, textures, browser, extras, pings, &mut intents);
            ui.add_space(5.0);

            // Full-height split: Left Server Table (~71%) + Right Unified Inspector (~29%).
            let footer_reserved = 30.0;
            let split_h = (ui.available_height() - footer_reserved).max(180.0);
            let total_w = ui.available_width();
            let gap = 6.0;
            let right_w = (total_w * 0.29).clamp(250.0, 316.0).floor();
            let left_w = (total_w - gap - right_w).max(340.0);

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, split_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(left_w);
                        render_server_table(
                            ui,
                            textures,
                            rows,
                            browser,
                            extras,
                            &mut intents,
                            split_h,
                        );
                    },
                );

                ui.add_space(gap);

                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, split_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(right_w);
                        render_server_inspector(
                            ui,
                            textures,
                            selected_entry.as_ref(),
                            browser,
                            extras,
                            &mut intents,
                            split_h,
                        );
                    },
                );
            });

            ui.add_space(4.0);
            // Clean 1-line bottom footer.
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("BACK"), egui::vec2(84.0, 22.0)).clicked() {
                    extras.close_modals();
                    next_screen.set(UiScreen::MainMenu);
                }
                ui.add_space(6.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&browser.status_message)
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    )
                    .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    crate::ui::input_hints::render_input_hint_row(
                        ui,
                        &[("ENTER", "Join"), ("ESCAPE", "Back")],
                        10.5,
                    );
                });
            });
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
    if let Some(addr) = intents.copied_ip {
        browser.status_message = format!("Copied {addr} to clipboard.");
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
