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

pub(super) fn bool_check_toggle(ui: &mut egui::Ui, label: &str, checked: &mut bool) {
    let state = if *checked {
        CheckboxVisual::Checked
    } else {
        CheckboxVisual::Unchecked
    };
    if et_filter_checkbox(ui, label, state, None).clicked() {
        *checked = !*checked;
    }
}

/// FILTERS subwindow: source tabs, the three-column ET:Legacy filter grid and the expanded
/// include/exclude and add-favourite rows.
pub(super) fn render_filters_panel(
    ui: &mut egui::Ui,
    textures: &BrowserTextures,
    browser: &mut ServerBrowserState,
    extras: &mut BrowserExtras,
    pings: &mut MessageWriter<BrowserPingRequest>,
    intents: &mut BrowserIntents,
) {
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
                        intents.switched_source = Some(source);
                    }
                }
            });
            let want_lan = extras.source == BrowserSource::Lan;
            if browser.lan_mode != want_lan {
                browser.lan_mode = want_lan;
            }
            if browser.filter_favorites_only {
                browser.filter_favorites_only = false;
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
                bool_check_toggle(
                    &mut cols[0],
                    &tr("Compatible only"),
                    &mut browser.filter_compatible_only,
                );
                cols[0].horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr("Ping:"))
                            .size(11.5)
                            .color(egui_colors::ET_TEXT_BUTTON),
                    );
                    ui.add(egui::Slider::new(&mut browser.max_ping_ms, 0..=500).suffix(" ms"));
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
                    ui.add(
                        egui::TextEdit::singleline(&mut browser.search_text)
                            .desired_width((ui.available_width() - 4.0).max(80.0))
                            .hint_text("name / map / mod"),
                    );
                });

                // Col 2: Empty/Full, Password, Friendly Fire, Max Lives
                cols[1].horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;
                    if let Some(tex) = textures.get("ui/assets/filter_emptyfull") {
                        draw_icon(ui, tex, 14.0);
                    } else {
                        ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                    }
                    bool_check_toggle(ui, &tr("Non-empty"), &mut browser.filter_non_empty);
                    ui.add_space(4.0);
                    bool_check_toggle(ui, &tr("Not full"), &mut browser.filter_not_full);
                });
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
                    &mut cols[1],
                    textures,
                    "ui/assets/filter_pure",
                    &tr("Pure"),
                    &mut extras.filters.pure,
                );

                // Col 3: Weapon Limits, Antilag, Team Balance, Humans + More...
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
                cols[2].horizontal(|ui| {
                    tri_filter_row(
                        ui,
                        textures,
                        "ui/assets/filter_bots",
                        &tr("Humans"),
                        &mut extras.filters.humans,
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                        }
                    });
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
                        ui.add(
                            egui::TextEdit::singleline(text)
                                .desired_width(96.0)
                                .hint_text("a, b, c"),
                        );
                    }
                });
            }

            if extras.show_filters || extras.source == BrowserSource::Favourites {
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(
                        egui::RichText::new(tr("Add favourite:"))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut extras.add_favourite_input)
                            .desired_width(150.0)
                            .hint_text("ip[:port]"),
                    );
                    if et_button(ui, &tr("ADD"), egui::vec2(48.0, 20.0)).clicked() {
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
        },
    );

    if reset_filters {
        extras.filters = BrowserFilters::default();
        browser.filter_non_empty = false;
        browser.filter_not_full = false;
        browser.filter_compatible_only = true;
        browser.max_ping_ms = 250;
        browser.search_text.clear();
    }
}
