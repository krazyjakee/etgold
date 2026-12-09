//! GAME page and the SYSTEM > Network / Downloads / Screenshots / Console pages.

use super::*;

/// Connection presets: `(label, rate, snaps, cl_maxpackets)`.
pub const NETWORK_PRESETS: &[(&str, i32, i32, i32)] = &[
    ("Modem", 5000, 20, 30),
    ("ISDN", 10000, 20, 40),
    ("DSL / Cable", 25000, 20, 60),
    ("Fibre / LAN", 90000, 40, 125),
];

/// Applies a [`NETWORK_PRESETS`] entry.
pub fn apply_network_preset(reg: &mut CvarRegistry, index: usize) {
    if let Some(&(_, rate, snaps, maxpackets)) = NETWORK_PRESETS.get(index) {
        let _ = reg.set_i32("rate", rate);
        let _ = reg.set_i32("snaps", snaps);
        let _ = reg.set_i32("cl_maxpackets", maxpackets);
    }
}

pub(super) fn render_network_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "CONNECTION PRESETS", |ui| {
        ui.horizontal_wrapped(|ui| {
            for (i, (label, ..)) in NETWORK_PRESETS.iter().enumerate() {
                if et_button(ui, label, egui::vec2(106.0, 22.0)).clicked() {
                    apply_network_preset(cvars, i);
                }
            }
        });
    });
    ui.add_space(6.0);
    et_subwindow(ui, "NETWORK TUNING", |ui| {
        egui::Grid::new("settings_net_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Rate (bytes/s)");
                cvar_slider_i32(ui, cvars, "rate", 4000..=90000);
                ui.end_row();
                ui.label("Snapshots (snaps)");
                cvar_slider_i32(ui, cvars, "snaps", 10..=40);
                ui.end_row();
                ui.label("Max packets (cl_maxpackets)");
                cvar_slider_i32(ui, cvars, "cl_maxpackets", 15..=125);
                ui.end_row();
                ui.label("Time nudge (cl_timeNudge)");
                cvar_slider_i32(ui, cvars, "cl_timeNudge", -50..=50);
                ui.end_row();
                ui.label("Packet duplication (cl_packetdup)");
                cvar_choice(
                    ui,
                    cvars,
                    "cl_packetdup",
                    &[("No", 0), ("x1", 1), ("x2", 2)],
                );
                ui.end_row();
            });
    });
}

pub(super) fn render_game_tab(ui: &mut egui::Ui, draft: &SettingsDraft, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "PLAYER IDENTITY", |ui| {
        let mut name = cvars.get_str("name").unwrap_or_default().to_owned();
        let mut name_changed = false;
        ui.horizontal(|ui| {
            ui.label("Name");
            if ui
                .add(egui::TextEdit::singleline(&mut name).desired_width(220.0))
                .changed()
            {
                name_changed = true;
            }
            ui.label("Preview:");
            label_quake_colored(ui, &name);
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(
                egui::RichText::new("Colors:")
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
                if resp.on_hover_text(format!("Append {code}")).clicked() {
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
    et_subwindow(ui, "GAMEPLAY & WEAPONS", |ui| {
        egui::Grid::new("settings_game_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Always run (cl_run)");
                cvar_checkbox(ui, cvars, "cl_run", "Enabled");
                ui.end_row();
                ui.label("Weapon autoswitch (cg_autoswitch)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_autoswitch",
                    &[
                        ("Off", 0),
                        ("Always", 1),
                        ("If new", 2),
                        ("If better", 3),
                        ("New or better", 4),
                    ],
                );
                ui.end_row();
                ui.label("Auto reload (cg_autoReload)");
                cvar_checkbox(ui, cvars, "cg_autoReload", "Enabled");
                ui.end_row();
                ui.label("End of round (cg_autoAction)");
                ui.horizontal(|ui| {
                    let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                    let mut changed = false;
                    for (bit, label) in [(1, "Record demo"), (2, "Screenshot"), (4, "Save stats")] {
                        let mut on = flags & bit != 0;
                        if ui.checkbox(&mut on, label).changed() {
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
    et_subwindow(ui, "CHAT & QUICK MESSAGES", |ui| {
        egui::Grid::new("settings_game_chat_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Quick Chat Keys (cg_quickMessageAlt)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_quickMessageAlt",
                    &[("Letters", 0), ("Numbers", 1)],
                );
                ui.end_row();
                ui.label("Team Chats Only (cg_teamChatsOnly)");
                cvar_checkbox(ui, cvars, "cg_teamChatsOnly", "Hide global chat");
                ui.end_row();
                ui.label("Name Mentions (cg_teamChatMention)");
                cvar_checkbox(ui, cvars, "cg_teamChatMention", "Highlight & beep");
                ui.end_row();
                ui.label("Chat Line Time (cg_teamChatTime)");
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_teamChatTime", 1000..=30000);
                    ui.label(egui::RichText::new("ms").size(11.0));
                });
                ui.end_row();
            });
    });
    ui.add_space(6.0);
    et_subwindow(ui, "LANGUAGE", |ui| {
        ui.horizontal(|ui| {
            ui.label("UI Language (cl_lang)");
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
    et_subwindow(ui, "SERVER AUTODOWNLOADS", |ui| {
        cvar_checkbox(
            ui,
            cvars,
            "cl_allowDownload",
            "Download missing server files (cl_allowDownload)",
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_wwwDownload",
            "Use HTTP downloads when offered (cl_wwwDownload)",
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_mirrorFallback",
            "Fall back to community mirrors (cl_mirrorFallback)",
        );
    });
    ui.add_space(6.0);
    crate::ui::update::render_options_update_section(ui, cvars);
}

pub(super) fn render_screenshots_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "SCREENSHOTS & DEMOS", |ui| {
        egui::Grid::new("settings_shot_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Format (r_screenshotFormat)");
                cvar_choice(
                    ui,
                    cvars,
                    "r_screenshotFormat",
                    &[
                        ("TGA (lossless)", 0),
                        ("JPEG (lossy)", 1),
                        ("PNG (lossless)", 2),
                    ],
                );
                ui.end_row();
                ui.label("JPEG quality");
                cvar_slider_i32(ui, cvars, "r_screenshotJpegQuality", 1..=100);
                ui.end_row();
                ui.label("Automatic screenshot at round end");
                let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                let mut on = flags & 2 != 0;
                if ui.checkbox(&mut on, "cg_autoAction & 2").changed() {
                    flags = if on { flags | 2 } else { flags & !2 };
                    let _ = cvars.set_i32("cg_autoAction", flags);
                }
                ui.end_row();
                ui.label("Per-map folders (cg_autoFolders)");
                cvar_checkbox(ui, cvars, "cg_autoFolders", "Enabled");
                ui.end_row();
            });
    });
}

pub(super) fn render_console_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "DROP-DOWN CONSOLE", |ui| {
        egui::Grid::new("settings_console_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Text scale (con_scale)");
                cvar_slider_f32(ui, cvars, "con_scale", 0.5..=3.0);
                ui.end_row();
                ui.label("Height (con_defaultHeight)");
                cvar_slider_f32(ui, cvars, "con_defaultHeight", 0.1..=1.0);
                ui.end_row();
                ui.label("Open speed (con_openspeed)");
                cvar_slider_f32(ui, cvars, "con_openspeed", 1.0..=10.0);
                ui.end_row();
                ui.label("Draw notify lines (con_drawnotify)");
                cvar_checkbox(ui, cvars, "con_drawnotify", "Enabled");
                ui.end_row();
                ui.label("Notify time (con_notifytime)");
                cvar_slider_f32(ui, cvars, "con_notifytime", 0.0..=15.0);
                ui.end_row();
                ui.label("Notify lines (con_numNotifies)");
                cvar_slider_i32(ui, cvars, "con_numNotifies", 0..=10);
                ui.end_row();
                ui.label("Clear input on close (con_autoclear)");
                cvar_checkbox(ui, cvars, "con_autoclear", "Enabled");
                ui.end_row();
                ui.label("Unknown commands chat (con_autochat)");
                cvar_checkbox(ui, cvars, "con_autochat", "Enabled");
                ui.end_row();
            });
    });
}
