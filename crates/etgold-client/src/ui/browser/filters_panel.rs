//! FILTERS subwindow: source tabs and the ET:Legacy filter grid.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckboxVisual {
    Unchecked,
    Checked,
    Excluded,
}

fn et_filter_checkbox(
    ui: &mut egui::Ui,
    label: &str,
    state: CheckboxVisual,
    tooltip: Option<&str>,
) -> egui::Response {
    let box_size = 13.0;
    let gap = 5.0;
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(11.5),
        egui::Color32::PLACEHOLDER,
    );
    let desired = egui::vec2(
        box_size + gap + galley.size().x + 2.0,
        galley.size().y.max(box_size) + 2.0,
    );
    let (rect, mut resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if let Some(tip) = tooltip {
        resp = resp.on_hover_text(tip);
    }
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let box_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left(), rect.center().y - box_size * 0.5),
            egui::vec2(box_size, box_size),
        );
        let (fill, stroke_color) = match state {
            CheckboxVisual::Unchecked => (
                egui::Color32::from_rgba_premultiplied(16, 18, 16, 210),
                if hovered {
                    egui_colors::ET_BORDER_HOVER
                } else {
                    egui_colors::ET_BORDER
                },
            ),
            CheckboxVisual::Checked => (
                egui::Color32::from_rgba_premultiplied(30, 50, 32, 225),
                if hovered {
                    egui_colors::ET_TEXT_HOVER
                } else {
                    egui_colors::ACCENT_COMPATIBLE
                },
            ),
            CheckboxVisual::Excluded => (
                egui::Color32::from_rgba_premultiplied(56, 20, 20, 225),
                if hovered {
                    egui_colors::ET_TEXT_HOVER
                } else {
                    egui_colors::ACCENT_CRIMSON
                },
            ),
        };
        let painter = ui.painter();
        painter.rect_filled(box_rect, egui::CornerRadius::ZERO, fill);
        painter.rect_stroke(
            box_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, stroke_color),
            egui::StrokeKind::Inside,
        );
        let inner = box_rect.shrink(3.0);
        match state {
            CheckboxVisual::Unchecked => {}
            CheckboxVisual::Checked => {
                let stroke = egui::Stroke::new(1.8, egui_colors::ET_TEXT_HOVER);
                let p1 = egui::pos2(inner.left(), inner.center().y + 0.5);
                let p2 = egui::pos2(inner.left() + inner.width() * 0.36, inner.bottom());
                let p3 = egui::pos2(inner.right(), inner.top());
                painter.line_segment([p1, p2], stroke);
                painter.line_segment([p2, p3], stroke);
            }
            CheckboxVisual::Excluded => {
                let stroke = egui::Stroke::new(1.8, egui::Color32::from_rgb(0xe8, 0x52, 0x4c));
                painter.line_segment([inner.left_top(), inner.right_bottom()], stroke);
                painter.line_segment([inner.right_top(), inner.left_bottom()], stroke);
            }
        }
        let text_color = if hovered || state != CheckboxVisual::Unchecked {
            egui_colors::ET_TEXT_HOVER
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        let text_pos = egui::pos2(
            box_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_color);
    }
    resp
}

pub(super) fn tri_filter_row(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    icon_path: &'static str,
    label: &str,
    value: &mut TriFilter,
) {
    let tooltip = format!(
        "{label}{} — click to cycle: any / only with / only without",
        value.suffix()
    );
    let state = match *value {
        TriFilter::Any => CheckboxVisual::Unchecked,
        TriFilter::With => CheckboxVisual::Checked,
        TriFilter::Without => CheckboxVisual::Excluded,
    };
    let mut clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        if let Some(tex) = textures.get(icon_path) {
            if draw_icon(ui, tex, 14.0)
                .interact(egui::Sense::click())
                .on_hover_text(&tooltip)
                .clicked()
            {
                clicked = true;
            }
        } else {
            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
        }
        if et_filter_checkbox(ui, label, state, Some(&tooltip)).clicked() {
            clicked = true;
        }
    });
    if clicked {
        *value = value.cycle();
    }
}

/// Slim 2-row browser toolbar (source tabs, search, quick-filter chips) plus the collapsible
/// advanced W:ET tri-state rules drawer and add-favorite bar.
#[allow(clippy::too_many_lines)]
pub(super) fn render_filters_panel(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    pings: &mut MessageWriter<BrowserPingRequest>,
    intents: &mut BrowserIntents,
) {
    let mut reset_filters = false;
    let adv_count = extras.filters.active_advanced_count();
    let has_any_non_default = adv_count > 0
        || extras.filters.humans != TriFilter::Any
        || browser.filter_non_empty
        || browser.filter_not_full
        || !browser.filter_compatible_only
        || browser.filter_hide_punkbuster
        || browser.max_ping_ms != 250
        || !browser.search_text.trim().is_empty();

    et_box_frame(
        egui_colors::ET_SUBWINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::symmetric(8, 6),
    )
    .show(ui, |ui| {
        // Row 1: Source tabs on left, Search + Filters toggle + Connect IP + Refresh on right.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let sources = [
                (BrowserSource::Internet, tr_noop("INTERNET")),
                (BrowserSource::Favourites, tr_noop("FAVORITES")),
                (BrowserSource::Lan, tr_noop("LOCAL")),
                (BrowserSource::Recent, tr_noop("RECENT")),
            ];
            for (source, label) in sources {
                let active = extras.source == source;
                if et_tab_button(ui, &tr(label), active, egui::vec2(82.0, 24.0)).clicked()
                    && extras.source != source
                {
                    extras.source = source;
                    intents.switched_source = Some(source);
                }
            }

            let want_lan = extras.source == BrowserSource::Lan;
            if browser.lan_mode != want_lan {
                browser.lan_mode = want_lan;
            }
            if browser.filter_favorites_only {
                browser.filter_favorites_only = false;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                if et_button(ui, &tr("REFRESH"), egui::vec2(78.0, 24.0)).clicked() {
                    intents.refresh_list = true;
                }
                if et_button(ui, &tr("CONNECT IP"), egui::vec2(94.0, 24.0)).clicked() {
                    extras.toggle_connect_to_ip();
                }
                let filters_label = if adv_count > 0 {
                    format!("{} ({adv_count})", tr("FILTERS"))
                } else {
                    tr("FILTERS")
                };
                if et_tab_button(
                    ui,
                    &filters_label,
                    extras.show_filters || adv_count > 0,
                    egui::vec2(86.0, 24.0),
                )
                .clicked()
                {
                    extras.show_filters = !extras.show_filters;
                }

                let search_w = (ui.available_width() - 8.0).clamp(110.0, 240.0);
                ui.add(
                    egui::TextEdit::singleline(&mut browser.search_text)
                        .desired_width(search_w)
                        .hint_text(tr("Search server, map, mod...")),
                );
            });
        });

        ui.add_space(5.0);

        // Row 2: Compact inline quick-filter chips + Max Ping + Reset.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if et_filter_chip(ui, &tr("Compatible only"), browser.filter_compatible_only).clicked()
            {
                browser.filter_compatible_only = !browser.filter_compatible_only;
            }
            if et_filter_chip(ui, &tr("No PunkBuster"), browser.filter_hide_punkbuster).clicked() {
                browser.filter_hide_punkbuster = !browser.filter_hide_punkbuster;
            }
            if et_filter_chip(ui, &tr("Has players"), browser.filter_non_empty).clicked() {
                browser.filter_non_empty = !browser.filter_non_empty;
            }
            if et_filter_chip(ui, &tr("Not full"), browser.filter_not_full).clicked() {
                browser.filter_not_full = !browser.filter_not_full;
            }
            let humans_only = extras.filters.humans == TriFilter::With;
            if et_filter_chip(ui, &tr("Humans only"), humans_only).clicked() {
                extras.filters.humans = if humans_only {
                    TriFilter::Any
                } else {
                    TriFilter::With
                };
            }

            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tr("Max ping:"))
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            ui.spacing_mut().slider_width = 96.0;
            ui.add(egui::Slider::new(&mut browser.max_ping_ms, 0..=500).suffix(" ms"));

            if has_any_non_default {
                ui.add_space(4.0);
                if et_cancel_button(ui, &tr("RESET"), egui::vec2(58.0, 22.0)).clicked() {
                    reset_filters = true;
                }
            }
        });

        // Collapsible Advanced W:ET Rules Drawer.
        if extras.show_filters {
            ui.add_space(6.0);
            et_subwindow(ui, &tr("ADVANCED RULES FILTERS"), |ui| {
                ui.columns(3, |cols| {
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
                            .width((ui.available_width() - 4.0).max(96.0))
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut extras.filters.gametype, None, "All");
                                for (i, (name, _)) in GAMETYPES.iter().enumerate() {
                                    ui.selectable_value(
                                        &mut extras.filters.gametype,
                                        i32::try_from(i).ok(),
                                        *name,
                                    );
                                }
                            });
                    });
                    tri_filter_row(
                        &mut cols[0],
                        textures,
                        "ui/assets/filter_bots",
                        &tr("Humans"),
                        &mut extras.filters.humans,
                    );
                    tri_filter_row(
                        &mut cols[0],
                        textures,
                        "ui/assets/filter_pure",
                        &tr("Pure"),
                        &mut extras.filters.pure,
                    );

                    tri_filter_row(
                        &mut cols[1],
                        textures,
                        "ui/assets/filter_pass",
                        &tr("Password"),
                        &mut extras.filters.password,
                    );
                    tri_filter_row(
                        &mut cols[1],
                        textures,
                        "ui/assets/filter_ff",
                        &tr("Friendly Fire"),
                        &mut extras.filters.friendly_fire,
                    );
                    tri_filter_row(
                        &mut cols[1],
                        textures,
                        "ui/assets/filter_lives",
                        &tr("Max Lives"),
                        &mut extras.filters.maxlives,
                    );

                    tri_filter_row(
                        &mut cols[2],
                        textures,
                        "ui/assets/filter_weap",
                        &tr("Weapon Limits"),
                        &mut extras.filters.weapons_restricted,
                    );
                    tri_filter_row(
                        &mut cols[2],
                        textures,
                        "ui/assets/filter_antilag",
                        &tr("Antilag"),
                        &mut extras.filters.antilag,
                    );
                    tri_filter_row(
                        &mut cols[2],
                        textures,
                        "ui/assets/filter_balance",
                        &tr("Team Balance"),
                        &mut extras.filters.balanced_teams,
                    );
                });

                ui.add_space(5.0);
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
                        ui.add(
                            egui::TextEdit::singleline(text)
                                .desired_width(108.0)
                                .hint_text("a, b, c"),
                        );
                    }
                });
            });
        }

        if extras.show_filters || extras.source == BrowserSource::Favourites {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    egui::RichText::new(tr("Add favorite:"))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut extras.add_favourite_input)
                        .desired_width(160.0)
                        .hint_text("ip[:port]"),
                );
                if et_button(ui, &tr("ADD"), egui::vec2(52.0, 22.0)).clicked() {
                    match parse_server_address(&extras.add_favourite_input) {
                        Some(addr) => {
                            browser.favorites.insert(addr);
                            pings.write(BrowserPingRequest {
                                addresses: vec![addr],
                                with_status: false,
                            });
                            extras.add_favourite_input.clear();
                            extras.add_favourite_status = format!("Added {addr}.");
                        }
                        None => {
                            extras.add_favourite_status =
                                "Enter IP[:port], e.g. 192.0.2.1:27960".to_owned();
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
    });

    if reset_filters {
        extras.filters = BrowserFilters::default();
        browser.filter_non_empty = false;
        browser.filter_not_full = false;
        browser.filter_compatible_only = true;
        browser.filter_hide_punkbuster = false;
        browser.max_ping_ms = 250;
        browser.search_text.clear();
    }
}
