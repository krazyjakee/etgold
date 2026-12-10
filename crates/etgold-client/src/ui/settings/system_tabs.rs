//! GAME page and the SYSTEM > Downloads / Screenshots / Console pages.

use super::*;

pub(super) fn render_game_tab(ui: &mut egui::Ui, draft: &SettingsDraft, cvars: &mut CvarRegistry) {
    et_subwindow(ui, &tr("PLAYER IDENTITY"), |ui| {
        let mut name = cvars.get_str("name").unwrap_or_default().to_owned();
        let mut name_changed = false;
        ui.horizontal(|ui| {
            ui.label(tr("Name"));
            if ui
                .add(egui::TextEdit::singleline(&mut name).desired_width(220.0))
                .changed()
            {
                name_changed = true;
            }
            ui.label(tr("Preview:"));
            label_quake_colored(ui, &name);
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(
                egui::RichText::new(tr("Colors:"))
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
            for (code, swatch) in [
                ("^1", egui::Color32::from_rgb(0xe6, 0x45, 0x40)),
                ("^2", egui::Color32::from_rgb(0x54, 0xc8, 0x54)),
                ("^3", egui::Color32::from_rgb(0xeb, 0xd4, 0x56)),
                ("^4", egui::Color32::from_rgb(0x4d, 0x90, 0xe8)),
                ("^5", egui::Color32::from_rgb(0x4e, 0xd0, 0xdc)),
                ("^7", egui::Color32::from_rgb(0xf0, 0xf0, 0xec)),
                ("^8", egui::Color32::from_rgb(0xe2, 0x90, 0x3c)),
            ] {
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                ui.painter()
                    .rect_filled(rect, egui::CornerRadius::ZERO, swatch);
                ui.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(
                        1.0,
                        if resp.hovered() {
                            egui::Color32::WHITE
                        } else {
                            egui_colors::ET_BUTTON_BORDER
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                if resp.on_hover_text(tr_fmt("Append %s", &[code])).clicked() {
                    name.push_str(code);
                    name_changed = true;
                }
            }
        });
        if name_changed {
            let _ = cvars.set("name", &name);
        }
    });
    ui.add_space(6.0);
    et_subwindow(ui, &tr("GAMEPLAY & WEAPONS"), |ui| {
        egui::Grid::new("settings_game_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Always run (cl_run)"));
                cvar_checkbox(ui, cvars, "cl_run", &tr("Enabled"));
                ui.end_row();
                ui.label(tr("Weapon autoswitch (cg_autoswitch)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_autoswitch",
                    &[
                        (tr_noop("Off"), 0),
                        (tr_noop("Always"), 1),
                        (tr_noop("If new"), 2),
                        (tr_noop("If better"), 3),
                        (tr_noop("New or better"), 4),
                    ],
                );
                ui.end_row();
                ui.label(tr("Auto reload (cg_autoReload)"));
                cvar_checkbox(ui, cvars, "cg_autoReload", &tr("Enabled"));
                ui.end_row();
                ui.label(tr("End of round (cg_autoAction)"));
                ui.horizontal(|ui| {
                    let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                    let mut changed = false;
                    for (bit, label) in [
                        (1, tr_noop("Record demo")),
                        (2, tr_noop("Screenshot")),
                        (4, tr_noop("Save stats")),
                    ] {
                        let mut on = flags & bit != 0;
                        if ui.checkbox(&mut on, tr(label)).changed() {
                            flags = if on { flags | bit } else { flags & !bit };
                            changed = true;
                        }
                    }
                    if changed {
                        let _ = cvars.set_i32("cg_autoAction", flags);
                    }
                });
                ui.end_row();
            });
    });
    ui.add_space(6.0);
    et_subwindow(ui, &tr("CHAT & QUICK MESSAGES"), |ui| {
        egui::Grid::new("settings_game_chat_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Quick Chat Keys (cg_quickMessageAlt)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_quickMessageAlt",
                    &[(tr_noop("Letters"), 0), (tr_noop("Numbers"), 1)],
                );
                ui.end_row();
                ui.label(tr("Team Chats Only (cg_teamChatsOnly)"));
                cvar_checkbox(ui, cvars, "cg_teamChatsOnly", &tr("Hide global chat"));
                ui.end_row();
                ui.label(tr("Name Mentions (cg_teamChatMention)"));
                cvar_checkbox(ui, cvars, "cg_teamChatMention", &tr("Highlight & beep"));
                ui.end_row();
                ui.label(tr("Chat Line Time (cg_teamChatTime)"));
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_teamChatTime", 1000..=30000);
                    ui.label(egui::RichText::new("ms").size(11.0));
                });
                ui.end_row();
            });
    });
    ui.add_space(6.0);
    et_subwindow(ui, &tr("LANGUAGE"), |ui| {
        ui.horizontal(|ui| {
            ui.label(tr("UI Language (cl_lang)"));
            let current = cvars
                .get_str("cl_lang")
                .unwrap_or(crate::i18n::DEFAULT_LANGUAGE)
                .to_owned();
            egui::ComboBox::from_id_salt("settings_cl_lang")
                .selected_text(crate::i18n::language_name(&current))
                .show_ui(ui, |ui| {
                    for code in &draft.languages {
                        let selected = code.eq_ignore_ascii_case(&current);
                        if ui
                            .selectable_label(selected, crate::i18n::language_name(code))
                            .clicked()
                            && !selected
                        {
                            // Applied next frame by `i18n::apply_language_system`.
                            let _ = cvars.set("cl_lang", code);
                        }
                    }
                });
        });
    });
}

pub(super) fn render_downloads_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, &tr("SERVER AUTODOWNLOADS"), |ui| {
        cvar_checkbox(
            ui,
            cvars,
            "cl_allowDownload",
            &tr("Download missing server files (cl_allowDownload)"),
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_wwwDownload",
            &tr("Use HTTP downloads when offered (cl_wwwDownload)"),
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_mirrorFallback",
            &tr("Fall back to community mirrors (cl_mirrorFallback)"),
        );
    });
    ui.add_space(6.0);
    crate::ui::update::render_options_update_section(ui, cvars);
}

pub(super) fn render_screenshots_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, &tr("SCREENSHOTS & DEMOS"), |ui| {
        egui::Grid::new("settings_shot_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Format (r_screenshotFormat)"));
                cvar_choice(
                    ui,
                    cvars,
                    "r_screenshotFormat",
                    &[
                        (tr_noop("TGA (lossless)"), 0),
                        (tr_noop("JPEG (lossy)"), 1),
                        (tr_noop("PNG (lossless)"), 2),
                    ],
                );
                ui.end_row();
                ui.label(tr("JPEG quality"));
                cvar_slider_i32(ui, cvars, "r_screenshotJpegQuality", 1..=100);
                ui.end_row();
                ui.label(tr("Automatic screenshot at round end"));
                let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                let mut on = flags & 2 != 0;
                if ui.checkbox(&mut on, "cg_autoAction & 2").changed() {
                    flags = if on { flags | 2 } else { flags & !2 };
                    let _ = cvars.set_i32("cg_autoAction", flags);
                }
                ui.end_row();
                ui.label(tr("Per-map folders (cg_autoFolders)"));
                cvar_checkbox(ui, cvars, "cg_autoFolders", &tr("Enabled"));
                ui.end_row();
            });
    });
}

pub(super) fn render_console_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, &tr("DROP-DOWN CONSOLE"), |ui| {
        egui::Grid::new("settings_console_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Text scale (con_scale)"));
                cvar_slider_f32(ui, cvars, "con_scale", 0.5..=3.0);
                ui.end_row();
                ui.label(tr("Height (con_defaultHeight)"));
                cvar_slider_f32(ui, cvars, "con_defaultHeight", 0.1..=1.0);
                ui.end_row();
                ui.label(tr("Open speed (con_openspeed)"));
                cvar_slider_f32(ui, cvars, "con_openspeed", 1.0..=10.0);
                ui.end_row();
                ui.label(tr("Draw notify lines (con_drawnotify)"));
                cvar_checkbox(ui, cvars, "con_drawnotify", &tr("Enabled"));
                ui.end_row();
                ui.label(tr("Notify time (con_notifytime)"));
                cvar_slider_f32(ui, cvars, "con_notifytime", 0.0..=15.0);
                ui.end_row();
                ui.label(tr("Notify lines (con_numNotifies)"));
                cvar_slider_i32(ui, cvars, "con_numNotifies", 0..=10);
                ui.end_row();
                ui.label(tr("Clear input on close (con_autoclear)"));
                cvar_checkbox(ui, cvars, "con_autoclear", &tr("Enabled"));
                ui.end_row();
                ui.label(tr("Unknown commands chat (con_autochat)"));
                cvar_checkbox(ui, cvars, "con_autochat", &tr("Enabled"));
                ui.end_row();
            });
    });
}
