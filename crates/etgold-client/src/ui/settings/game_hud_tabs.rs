//! Game, View, and HUD / Crosshair Options tabs.

use bevy::prelude::Color;
use bevy_egui::egui;
use etgold_cvar::CvarRegistry;

use crate::ui::state::HudViewModel;
use crate::ui::theme::{
    egui_colors, et_button, et_primary_button, et_subwindow, label_quake_colored,
};

use super::{
    SettingsDraft, cvar_bits, cvar_checkbox, cvar_choice, cvar_slider_f32, cvar_slider_i32,
    hud_profile_index, hud_profile_value,
};

/// Stock W:ET crosshair options (`cg_drawCrosshair`).
const STOCK_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    ("Off (-1)", -1),
    ("Style 1 (A)", 0),
    ("Style 2 (B)", 1),
    ("Style 3 (C)", 2),
    ("Style 4 (D)", 3),
    ("Style 5 (E)", 4),
    ("Style 6 (F)", 5),
    ("Style 7 (G)", 6),
    ("Style 8 (H)", 7),
    ("Style 9 (I)", 8),
    ("Style 10 (J)", 9),
];

/// ET:Legacy custom procedural crosshair modes (`cg_customCrosshair`).
const CUSTOM_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    ("Off (Stock Shader)", 0),
    ("Dot + Small Cross", 1),
    ("Dot Only", 2),
    ("Small Cross", 3),
    ("Full Cross", 4),
];

pub(super) fn render_hud_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    hud: &mut HudViewModel,
    cvars: &mut CvarRegistry,
) {
    et_subwindow(ui, "HUD LAYOUT", |ui| {
        egui::Grid::new("settings_hud_scale_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("HUD Scale (cg_hudScale)");
                if ui
                    .add(egui::Slider::new(&mut hud.hud_scale, 0.5..=2.0))
                    .changed()
                {
                    let _ = cvars.set("cg_hudScale", &format!("{:.2}", hud.hud_scale));
                }
                ui.end_row();

                ui.label("HUD Profile (cg_altHud)");
                ui.horizontal(|ui| {
                    let current = cvars.get_str("cg_altHud").unwrap_or("0").to_owned();
                    let active = hud_profile_index(&draft.hud_profiles, &current);
                    let label = active
                        .and_then(|i| draft.hud_profiles.get(i))
                        .cloned()
                        .unwrap_or_else(|| current.clone());
                    egui::ComboBox::from_id_salt("settings_cg_altHud")
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (i, name) in draft.hud_profiles.iter().enumerate() {
                                if ui.selectable_label(active == Some(i), name).clicked() {
                                    let _ = cvars.set("cg_altHud", &hud_profile_value(i, name));
                                }
                            }
                        });
                    let edit = ui
                        .add_enabled_ui(draft.hud_editor_available, |ui| {
                            et_button(ui, "EDIT HUD", egui::vec2(76.0, 20.0))
                        })
                        .inner
                        .on_disabled_hover_text("The HUD editor (edithud) is available in game.");
                    if edit.clicked() {
                        draft.open_hud_editor = true;
                    }
                });
                ui.end_row();

                ui.label("Draw 2D HUD (cg_draw2D)");
                cvar_checkbox(ui, cvars, "cg_draw2D", "Enabled");
                ui.end_row();
            });
    });

    ui.add_space(6.0);
    render_view_settings(ui, cvars);

    ui.add_space(6.0);

    et_subwindow(ui, "CROSSHAIR", |ui| {
        let custom_mode = cvars.get_i32("cg_customCrosshair").unwrap_or(0);
        egui::Grid::new("settings_hud_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Show Crosshair");
                if ui.checkbox(&mut hud.crosshair.visible, "Enabled").changed() {
                    let next_draw = if hud.crosshair.visible {
                        let cur = cvars.get_i32("cg_drawCrosshair").unwrap_or(1);
                        if cur < 0 { 1 } else { cur }
                    } else {
                        -1
                    };
                    let _ = cvars.set_i32("cg_drawCrosshair", next_draw);
                }
                ui.end_row();

                ui.label("Stock Crosshair Style (cg_drawCrosshair)");
                let cur_draw = cvars.get_i32("cg_drawCrosshair").unwrap_or(1);
                let draw_label = STOCK_CROSSHAIR_CHOICES
                    .iter()
                    .find(|(_, v)| *v == cur_draw)
                    .map_or_else(|| format!("Style {cur_draw}"), |(l, _)| (*l).to_owned());
                egui::ComboBox::from_id_salt("settings_cg_drawCrosshair")
                    .selected_text(draw_label)
                    .show_ui(ui, |ui| {
                        for &(label, val) in STOCK_CROSSHAIR_CHOICES {
                            if ui.selectable_label(cur_draw == val, label).clicked() {
                                let _ = cvars.set_i32("cg_drawCrosshair", val);
                                hud.crosshair.visible = val >= 0;
                            }
                        }
                    });
                ui.end_row();

                ui.label("Crosshair Size (cg_crosshairSize)");
                if ui
                    .add(egui::Slider::new(&mut hud.crosshair.size, 4.0..=96.0).suffix(" px"))
                    .changed()
                {
                    let _ = cvars.set("cg_crosshairSize", &format!("{:.1}", hud.crosshair.size));
                }
                ui.end_row();

                ui.label("Custom Crosshair Mode (cg_customCrosshair)");
                ui.horizontal(|ui| {
                    let mut custom_on = custom_mode != 0;
                    if ui.checkbox(&mut custom_on, "Custom").changed() {
                        let next = if custom_on { 1 } else { 0 };
                        let _ = cvars.set_i32("cg_customCrosshair", next);
                    }
                    cvar_choice(ui, cvars, "cg_customCrosshair", CUSTOM_CROSSHAIR_CHOICES);
                });
                ui.end_row();

                ui.label("Crosshair Thickness (cg_customCrosshairCrossWidth)");
                if ui
                    .add(egui::Slider::new(&mut hud.crosshair.thickness, 1.0..=8.0).suffix(" px"))
                    .changed()
                {
                    let _ = cvars.set(
                        "cg_customCrosshairCrossWidth",
                        &format!("{:.1}", hud.crosshair.thickness),
                    );
                }
                ui.end_row();

                ui.label("Arm Length (cg_customCrosshairCrossLength)");
                let mut cross_len = cvars
                    .get_f32("cg_customCrosshairCrossLength")
                    .unwrap_or(8.0)
                    .clamp(1.0, 32.0);
                if ui
                    .add(egui::Slider::new(&mut cross_len, 1.0..=32.0).suffix(" px"))
                    .changed()
                {
                    let _ = cvars.set("cg_customCrosshairCrossLength", &format!("{cross_len:.1}"));
                }
                ui.end_row();

                ui.label("Center Gap (cg_customCrosshairCrossGap)");
                if ui
                    .add(egui::Slider::new(&mut hud.crosshair.gap, 0.0..=20.0).suffix(" px"))
                    .changed()
                {
                    let _ = cvars.set(
                        "cg_customCrosshairCrossGap",
                        &format!("{:.1}", hud.crosshair.gap),
                    );
                }
                ui.end_row();

                ui.label("Outline Width (cg_customCrosshairCrossOutlineWidth)");
                let mut outline_w = cvars
                    .get_f32("cg_customCrosshairCrossOutlineWidth")
                    .unwrap_or(1.0)
                    .clamp(0.0, 4.0);
                if ui
                    .add(egui::Slider::new(&mut outline_w, 0.0..=4.0).suffix(" px"))
                    .changed()
                {
                    let val = format!("{outline_w:.1}");
                    let _ = cvars.set("cg_customCrosshairCrossOutlineWidth", &val);
                    let _ = cvars.set("cg_customCrosshairDotOutlineWidth", &val);
                }
                ui.end_row();

                ui.label("Rounded Outline");
                let mut rounded = cvars
                    .get_i32("cg_customCrosshairCrossOutlineRounded")
                    .unwrap_or(1)
                    != 0;
                if ui.checkbox(&mut rounded, "Smooth Rounded").changed() {
                    let v = i32::from(rounded);
                    let _ = cvars.set_i32("cg_customCrosshairCrossOutlineRounded", v);
                    let _ = cvars.set_i32("cg_customCrosshairDotOutlineRounded", v);
                }
                ui.end_row();

                ui.label("Center Dot (cg_customCrosshairDotWidth)");
                if ui
                    .checkbox(&mut hud.crosshair.center_dot, "Show Dot")
                    .changed()
                {
                    let dot_w = if hud.crosshair.center_dot {
                        "2.0"
                    } else {
                        "0.0"
                    };
                    let _ = cvars.set("cg_customCrosshairDotWidth", dot_w);
                    if custom_mode == 1 && !hud.crosshair.center_dot {
                        let _ = cvars.set_i32("cg_customCrosshair", 3);
                    } else if custom_mode == 3 && hud.crosshair.center_dot {
                        let _ = cvars.set_i32("cg_customCrosshair", 1);
                    }
                }
                ui.end_row();

                ui.label("Dynamic Weapon Spread (cg_crosshairPulse)");
                if ui
                    .checkbox(&mut hud.crosshair.dynamic_spread, "Pulse on Fire/Move")
                    .changed()
                {
                    let _ = cvars.set_bool("cg_crosshairPulse", hud.crosshair.dynamic_spread);
                }
                ui.end_row();

                ui.label("Crosshair Opacity (cg_crosshairAlpha)");
                cvar_slider_f32(ui, cvars, "cg_crosshairAlpha", 0.0..=1.0);
                ui.end_row();

                ui.label("Health Tint (cg_crosshairHealth)");
                cvar_checkbox(ui, cvars, "cg_crosshairHealth", "Colour by health");
                ui.end_row();

                ui.label("Target Names (cg_drawCrosshairNames)");
                cvar_checkbox(ui, cvars, "cg_drawCrosshairNames", "Enabled");
                ui.end_row();

                ui.label("Target Info (cg_drawCrosshairInfo)");
                cvar_bits(
                    ui,
                    cvars,
                    "cg_drawCrosshairInfo",
                    7,
                    &[(1, "Health bar"), (2, "Class"), (4, "Rank")],
                );
                ui.end_row();

                ui.label("Weapon Stability (cg_drawSpreadScale)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawSpreadScale",
                    &[("Off", 0), ("Scoped weapons", 1), ("Always", 2)],
                );
                ui.end_row();

                ui.label("Crosshair Color Preset");
                let active_color_name = cvars
                    .get_str("cg_crosshairColor")
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, color) in [
                        ("Gold", Color::srgba_u8(0xd8, 0xae, 0x48, 235)),
                        ("Green", Color::srgba_u8(0x4e, 0xe0, 0x4e, 235)),
                        ("Cyan", Color::srgba_u8(0x40, 0xe8, 0xf0, 235)),
                        ("Red", Color::srgba_u8(0xe8, 0x38, 0x30, 235)),
                        ("White", Color::srgba_u8(0xf4, 0xf2, 0xe8, 235)),
                    ] {
                        let lower = name.to_ascii_lowercase();
                        let selected = active_color_name == lower || hud.crosshair.color == color;
                        let resp = if selected {
                            et_primary_button(ui, name, egui::vec2(56.0, 20.0))
                        } else {
                            et_button(ui, name, egui::vec2(56.0, 20.0))
                        };
                        if resp.clicked() {
                            hud.crosshair.color = color;
                            let _ = cvars.set("cg_crosshairColor", &lower);
                            let _ = cvars.set("cg_customCrosshairCrossColor", &lower);
                            let _ = cvars.set("cg_customCrosshairDotColor", &lower);
                        }
                    }
                });
                ui.end_row();
            });

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Note: Thickness, Center Gap, and Center Dot persist to archive cvars and apply when Custom Crosshair is enabled (cg_customCrosshair != 0) or when stock pak0 shaders are unavailable.",
            )
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
        );
    });

    ui.add_space(8.0);

    et_subwindow(ui, "SNIPER SCOPE & OPTICS", |ui| {
        egui::Grid::new("settings_scope_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Scope Optics (cg_scopeOptics)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeOptics",
                    &[("Enhanced (GPU)", 1), ("Classic (Stock VFS)", 0)],
                );
                ui.end_row();

                ui.label("Reticle Style (cg_scopeReticleStyle)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeReticleStyle",
                    &[
                        ("Auto (Per Weapon)", 0),
                        ("Cross (FG42)", 1),
                        ("Post (K43 / Garand)", 2),
                        ("Dot Only", 3),
                    ],
                );
                ui.end_row();

                ui.label("Reticle Line Thickness");
                cvar_slider_f32(ui, cvars, "cg_scopeReticleLineThickness", 1.0..=5.0);
                ui.end_row();

                ui.label("Center Dot Thickness");
                cvar_slider_f32(ui, cvars, "cg_scopeReticleDotThickness", 1.0..=5.0);
                ui.end_row();

                ui.label("Reticle Color");
                let active_ret = cvars
                    .get_str("cg_scopeReticleColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        ("Black", "#000000FF"),
                        ("Red", "#E83830FF"),
                        ("Green", "#4EE04EFF"),
                        ("Gold", "#D8AE48FF"),
                        ("White", "#F4F2E8FF"),
                    ] {
                        let selected = active_ret == hex || active_ret.eq_ignore_ascii_case(name);
                        let resp = if selected {
                            et_primary_button(ui, name, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, name, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label("Center Dot Color");
                let active_dot = cvars
                    .get_str("cg_scopeReticleDotColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        ("Black", "#000000FF"),
                        ("Red", "#E83830FF"),
                        ("Green", "#4EE04EFF"),
                        ("Gold", "#D8AE48FF"),
                        ("Cyan", "#40E8F0FF"),
                    ] {
                        let selected = active_dot == hex || active_dot.eq_ignore_ascii_case(name);
                        let resp = if selected {
                            et_primary_button(ui, name, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, name, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleDotColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label("Default Sniper Zoom FOV");
                cvar_slider_f32(ui, cvars, "cg_zoomDefaultSniper", 4.0..=32.0);
                ui.end_row();

                ui.label("Scoped Sensitivity Scale");
                cvar_slider_f32(ui, cvars, "cg_scopedSensitivityScaler", 0.1..=1.5);
                ui.end_row();
            });
    });
}

/// View & HUD page: weapon model, compass, readouts, damage feedback and hints
/// (`options_customise_hud.menu` / ET:Legacy `cg_cvars.c`).
fn render_view_settings(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "VIEW & COMPASS", |ui| {
        egui::Grid::new("settings_view_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Weapon Model (cg_drawGun)");
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawGun",
                    &[("Hidden", 0), ("Shown", 1), ("Melee & grenades only", 2)],
                );
                ui.end_row();

                ui.label("Compass (cg_drawCompass)");
                cvar_checkbox(ui, cvars, "cg_drawCompass", "Enabled");
                ui.end_row();

                ui.label("Compass Style (cg_compassStyle)");
                cvar_bits(
                    ui,
                    cvars,
                    "cg_compassStyle",
                    crate::ui::compass::COMPASS_DECOR | crate::ui::compass::COMPASS_CARDINAL_POINTS,
                    &[
                        (crate::ui::compass::COMPASS_SQUARE, "Square"),
                        (crate::ui::compass::COMPASS_DECOR, "Decor"),
                        (crate::ui::compass::COMPASS_CARDINAL_POINTS, "Cardinals"),
                        (crate::ui::compass::COMPASS_POINT_TOWARD_NORTH, "North up"),
                    ],
                );
                ui.end_row();

                ui.label("Cursor Hints (cg_cursorHints)");
                cvar_checkbox(ui, cvars, "cg_cursorHints", "Enabled");
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "READOUTS", |ui| {
        egui::Grid::new("settings_readouts_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                for (name, label) in [
                    ("cg_drawFPS", "Frame Rate (cg_drawFPS)"),
                    ("cg_drawSpeed", "Speed (cg_drawSpeed)"),
                    ("cg_drawTime", "Clock (cg_drawTime)"),
                    ("cg_drawPing", "Ping (cg_drawPing)"),
                    ("cg_drawSnapshot", "Snapshot Info (cg_drawSnapshot)"),
                    ("cg_lagometer", "Lagometer (cg_lagometer)"),
                    (
                        "cg_drawReinforcementTime",
                        "Reinforcement Timer (cg_drawReinforcementTime)",
                    ),
                ] {
                    ui.label(label);
                    cvar_checkbox(ui, cvars, name, "Show");
                    ui.end_row();
                }
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "DAMAGE FEEDBACK", |ui| {
        egui::Grid::new("settings_damage_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Blood Flash (cg_bloodFlash)");
                cvar_slider_f32(ui, cvars, "cg_bloodFlash", 0.0..=1.0);
                ui.end_row();

                ui.label("Damage Blend (cg_bloodDamageBlend)");
                cvar_slider_f32(ui, cvars, "cg_bloodDamageBlend", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "WEATHER", |ui| {
        egui::Grid::new("settings_weather_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                // `CG_AddAtmosphericEffects`: 0 off, below 1 scales the drops (#289).
                ui.label("Rain / Snow (cg_atmosphericEffects)");
                cvar_slider_f32(ui, cvars, "cg_atmosphericEffects", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);
}

pub(super) fn render_game_tab(ui: &mut egui::Ui, draft: &SettingsDraft, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "PLAYER IDENTITY", |ui| {
        ui.horizontal(|ui| {
            ui.label("Name");
            let mut name = cvars.get_str("name").unwrap_or_default().to_owned();
            if ui
                .add(egui::TextEdit::singleline(&mut name).desired_width(220.0))
                .changed()
            {
                let _ = cvars.set("name", &name);
            }
            ui.label("Preview:");
            label_quake_colored(ui, &name);
        });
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
