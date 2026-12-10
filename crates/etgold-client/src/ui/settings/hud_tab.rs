//! VIEW / HUD page: HUD profile selection and view cvars.

use super::*;

pub(super) fn render_hud_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    hud: &mut HudViewModel,
    cvars: &mut CvarRegistry,
) {
    et_subwindow(ui, &tr("HUD LAYOUT"), |ui| {
        egui::Grid::new("settings_hud_scale_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("HUD Scale (cg_hudScale)"));
                if ui
                    .add(egui::Slider::new(&mut hud.hud_scale, 0.5..=2.0))
                    .changed()
                {
                    let _ = cvars.set("cg_hudScale", &format!("{:.2}", hud.hud_scale));
                }
                ui.end_row();

                ui.label(tr("HUD Profile (cg_altHud)"));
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
                            et_button(ui, &tr("EDIT HUD"), egui::vec2(76.0, 20.0))
                        })
                        .inner
                        .on_disabled_hover_text(tr(
                            "The HUD editor (edithud) is available in game.",
                        ));
                    if edit.clicked() {
                        draft.open_hud_editor = true;
                    }
                });
                ui.end_row();

                ui.label(tr("Draw 2D HUD (cg_draw2D)"));
                cvar_checkbox(ui, cvars, "cg_draw2D", &tr("Enabled"));
                ui.end_row();
            });
    });

    ui.add_space(6.0);
    render_view_settings(ui, cvars);

    ui.add_space(6.0);

    render_crosshair_settings(ui, hud, cvars);

    ui.add_space(8.0);

    et_subwindow(ui, &tr("SNIPER SCOPE & OPTICS"), |ui| {
        egui::Grid::new("settings_scope_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(tr("Scope Optics (cg_scopeOptics)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeOptics",
                    &[
                        (tr_noop("Enhanced (GPU)"), 1),
                        (tr_noop("Classic (Stock VFS)"), 0),
                    ],
                );
                ui.end_row();

                ui.label(tr("Reticle Style (cg_scopeReticleStyle)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_scopeReticleStyle",
                    &[
                        (tr_noop("Auto (Per Weapon)"), 0),
                        (tr_noop("Cross (FG42)"), 1),
                        (tr_noop("Post (K43 / Garand)"), 2),
                        (tr_noop("Dot Only"), 3),
                    ],
                );
                ui.end_row();

                ui.label(tr("Reticle Line Thickness"));
                cvar_slider_f32(ui, cvars, "cg_scopeReticleLineThickness", 1.0..=5.0);
                ui.end_row();

                ui.label(tr("Center Dot Thickness"));
                cvar_slider_f32(ui, cvars, "cg_scopeReticleDotThickness", 1.0..=5.0);
                ui.end_row();

                ui.label(tr("Reticle Color"));
                let active_ret = cvars
                    .get_str("cg_scopeReticleColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        (tr_noop("Black"), "#000000FF"),
                        (tr_noop("Red"), "#E83830FF"),
                        (tr_noop("Green"), "#4EE04EFF"),
                        (tr_noop("Gold"), "#D8AE48FF"),
                        (tr_noop("White"), "#F4F2E8FF"),
                    ] {
                        let selected = active_ret == hex || active_ret.eq_ignore_ascii_case(name);
                        let label = tr(name);
                        let resp = if selected {
                            et_primary_button(ui, &label, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, &label, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label(tr("Center Dot Color"));
                let active_dot = cvars
                    .get_str("cg_scopeReticleDotColor")
                    .unwrap_or("#000000FF")
                    .trim()
                    .to_ascii_uppercase();
                ui.horizontal_wrapped(|ui| {
                    for (name, hex) in [
                        (tr_noop("Black"), "#000000FF"),
                        (tr_noop("Red"), "#E83830FF"),
                        (tr_noop("Green"), "#4EE04EFF"),
                        (tr_noop("Gold"), "#D8AE48FF"),
                        (tr_noop("Cyan"), "#40E8F0FF"),
                    ] {
                        let selected = active_dot == hex || active_dot.eq_ignore_ascii_case(name);
                        let label = tr(name);
                        let resp = if selected {
                            et_primary_button(ui, &label, egui::vec2(54.0, 20.0))
                        } else {
                            et_button(ui, &label, egui::vec2(54.0, 20.0))
                        };
                        if resp.clicked() {
                            let _ = cvars.set("cg_scopeReticleDotColor", hex);
                        }
                    }
                });
                ui.end_row();

                ui.label(tr("Default Sniper Zoom FOV"));
                cvar_slider_f32(ui, cvars, "cg_zoomDefaultSniper", 4.0..=32.0);
                ui.end_row();

                ui.label(tr("Scoped Sensitivity Scale"));
                cvar_slider_f32(ui, cvars, "cg_scopedSensitivityScaler", 0.1..=1.5);
                ui.end_row();
            });
    });
}

/// `cg_altHud` value -> index into `HudLayout::huds` names (`hud_layout::select_hud_index`).
#[must_use]
pub fn hud_profile_index(names: &[String], value: &str) -> Option<usize> {
    let value = value.trim();
    if value.is_empty() {
        return Some(0);
    }
    names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(value))
        .or_else(|| value.parse::<usize>().ok().filter(|&i| i < names.len()))
}

/// `cg_altHud` value written when picking HUD `index` (`0` for the stock HUD, else its name).
#[must_use]
pub fn hud_profile_value(index: usize, name: &str) -> String {
    if index == 0 {
        "0".to_owned()
    } else {
        name.to_owned()
    }
}

/// Copies the HUD profile names out of [`HudLayout`] without reallocating when unchanged.
pub(super) fn refresh_hud_profiles(names: &mut Vec<String>, layout: &HudLayout) {
    let same = names.len() == layout.huds.len()
        && names.iter().zip(&layout.huds).all(|(n, h)| *n == h.name);
    if !same {
        names.clear();
        names.extend(layout.huds.iter().map(|h| h.name.clone()));
    }
}

/// View & HUD page: weapon model, compass, readouts, damage feedback and hints
/// (`options_customise_hud.menu` / ET:Legacy `cg_cvars.c`).
pub(super) fn render_view_settings(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, &tr("VIEW & COMPASS"), |ui| {
        egui::Grid::new("settings_view_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Weapon Model (cg_drawGun)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawGun",
                    &[
                        (tr_noop("Hidden"), 0),
                        (tr_noop("Shown"), 1),
                        (tr_noop("Melee & grenades only"), 2),
                    ],
                );
                ui.end_row();

                ui.label(tr("Compass (cg_drawCompass)"));
                cvar_checkbox(ui, cvars, "cg_drawCompass", &tr("Enabled"));
                ui.end_row();

                ui.label(tr("Compass Style (cg_compassStyle)"));
                cvar_bits(
                    ui,
                    cvars,
                    "cg_compassStyle",
                    crate::ui::compass::COMPASS_DECOR | crate::ui::compass::COMPASS_CARDINAL_POINTS,
                    &[
                        (crate::ui::compass::COMPASS_SQUARE, tr_noop("Square")),
                        (crate::ui::compass::COMPASS_DECOR, tr_noop("Decor")),
                        (
                            crate::ui::compass::COMPASS_CARDINAL_POINTS,
                            tr_noop("Cardinals"),
                        ),
                        (
                            crate::ui::compass::COMPASS_POINT_TOWARD_NORTH,
                            tr_noop("North up"),
                        ),
                    ],
                );
                ui.end_row();

                ui.label(tr("Cursor Hints (cg_cursorHints)"));
                cvar_checkbox(ui, cvars, "cg_cursorHints", &tr("Enabled"));
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, &tr("READOUTS"), |ui| {
        egui::Grid::new("settings_readouts_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                for (name, label) in [
                    ("cg_drawFPS", tr_noop("Frame Rate (cg_drawFPS)")),
                    ("cg_drawSpeed", tr_noop("Speed (cg_drawSpeed)")),
                    ("cg_drawTime", tr_noop("Clock (cg_drawTime)")),
                    ("cg_drawPing", tr_noop("Ping (cg_drawPing)")),
                    (
                        "cg_drawSnapshot",
                        tr_noop("Snapshot Info (cg_drawSnapshot)"),
                    ),
                    ("cg_lagometer", tr_noop("Lagometer (cg_lagometer)")),
                    (
                        "cg_drawReinforcementTime",
                        tr_noop("Reinforcement Timer (cg_drawReinforcementTime)"),
                    ),
                ] {
                    ui.label(tr(label));
                    cvar_checkbox(ui, cvars, name, &tr("Show"));
                    ui.end_row();
                }
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, &tr("DAMAGE FEEDBACK"), |ui| {
        egui::Grid::new("settings_damage_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Blood Flash (cg_bloodFlash)"));
                cvar_slider_f32(ui, cvars, "cg_bloodFlash", 0.0..=1.0);
                ui.end_row();

                ui.label(tr("Damage Blend (cg_bloodDamageBlend)"));
                cvar_slider_f32(ui, cvars, "cg_bloodDamageBlend", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, &tr("WEATHER"), |ui| {
        egui::Grid::new("settings_weather_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                // `CG_AddAtmosphericEffects`: 0 off, below 1 scales the drops.
                ui.label(tr("Rain / Snow (cg_atmosphericEffects)"));
                cvar_slider_f32(ui, cvars, "cg_atmosphericEffects", 0.0..=1.0);
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, &tr("SERVER MODS"), |ui| {
        egui::Grid::new("settings_server_mods_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                // `vfx::modfx`: a server pk3's `.etgfx` effects, bindings and weather (#32).
                ui.label(tr("Server Effects (cg_modEffects)"));
                cvar_choice(
                    ui,
                    cvars,
                    crate::vfx::modfx::MOD_EFFECTS_CVAR,
                    &[(tr_noop("Off"), 0), (tr_noop("On"), 1)],
                );
                ui.end_row();
            });
    });

    ui.add_space(6.0);
}
