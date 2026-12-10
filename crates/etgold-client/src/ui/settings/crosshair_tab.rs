//! Crosshair section of the VIEW / HUD page: stock and custom crosshair controls and preview.

use super::*;

/// Classic W:ET sprite crosshairs (`cg_drawCrosshair` `0..=9` -> `gfx/2d/crosshair[a-j]`).
pub(super) const STOCK_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    (tr_noop("Sprite A"), 0),
    (tr_noop("Sprite B"), 1),
    (tr_noop("Sprite C"), 2),
    (tr_noop("Sprite D"), 3),
    (tr_noop("Sprite E"), 4),
    (tr_noop("Sprite F"), 5),
    (tr_noop("Sprite G"), 6),
    (tr_noop("Sprite H"), 7),
    (tr_noop("Sprite I"), 8),
    (tr_noop("Sprite J"), 9),
];

/// Modern procedural crosshair shapes (`cg_customCrosshair` `1..=4`).
pub(super) const CUSTOM_CROSSHAIR_CHOICES: &[(&str, i32)] = &[
    (tr_noop("Cross"), 3),
    (tr_noop("Cross + Dot"), 1),
    (tr_noop("Dot"), 2),
    (tr_noop("Full Cross"), 4),
];

/// Crosshair colour swatches (sRGB).
pub(super) const CROSSHAIR_SWATCHES: &[(&str, [u8; 3])] = &[
    (tr_noop("White"), [0xFF, 0xFF, 0xFF]),
    (tr_noop("Green"), [0x4E, 0xF0, 0x4E]),
    (tr_noop("Cyan"), [0x3F, 0xF4, 0xFF]),
    (tr_noop("Yellow"), [0xFF, 0xE8, 0x3A]),
    (tr_noop("Gold"), [0xF2, 0xC1, 0x4E]),
    (tr_noop("Magenta"), [0xFF, 0x4F, 0xD8]),
    (tr_noop("Red"), [0xFF, 0x3B, 0x30]),
];

/// Preview scale: one 640x480 crosshair unit in preview points (1080p).
pub(super) const CROSSHAIR_PREVIEW_UNIT: f32 = 2.25;

pub(super) fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// `#RRGGBBAA` for the `cg_customCrosshair*Color` cvars.
pub(super) fn crosshair_color_hex(c: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3])
}

/// Reads an ET colour cvar as sRGB bytes.
pub(super) fn cvar_color_u8(reg: &CvarRegistry, name: &str, default: [f32; 4]) -> [u8; 4] {
    reg.get_str(name)
        .and_then(parse_et_color)
        .unwrap_or(default)
        .map(unit_to_u8)
}

pub(super) fn color32(c: [f32; 4]) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(
        unit_to_u8(c[0]),
        unit_to_u8(c[1]),
        unit_to_u8(c[2]),
        unit_to_u8(c[3]),
    )
}

/// Small clickable colour square; `selected` draws a gold ring.
pub(super) fn color_swatch(ui: &mut egui::Ui, rgb: [u8; 3], selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
    let stroke = if selected {
        egui::Stroke::new(2.0, egui_colors::ACCENT_GOLD)
    } else if resp.hovered() {
        egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT)
    } else {
        egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL)
    };
    painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Outside);
    resp
}

/// Swatches + picker for an RGBA colour; returns the new colour when the user changes it
/// (alpha is preserved by the swatches).
pub(super) fn crosshair_color_row(ui: &mut egui::Ui, current: [u8; 4]) -> Option<[u8; 4]> {
    let mut out = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for &(name, rgb) in CROSSHAIR_SWATCHES {
            let selected = current[..3] == rgb;
            if color_swatch(ui, rgb, selected)
                .on_hover_text(tr(name))
                .clicked()
            {
                out = Some([rgb[0], rgb[1], rgb[2], current[3]]);
            }
        }
        let mut picked = current;
        if ui
            .color_edit_button_srgba_unmultiplied(&mut picked)
            .on_hover_text(tr("Custom colour"))
            .changed()
        {
            out = Some(picked);
        }
    });
    out
}

/// Paints a resolved procedural crosshair (mirrors `crosshair.wgsl`) at `center`.
pub(super) fn paint_custom_crosshair(
    painter: &egui::Painter,
    center: egui::Pos2,
    style: &crate::ui::crosshair::CustomCrosshairStyle,
    unit: f32,
) {
    use crate::ui::crosshair::CustomCrosshair;
    let center = center + egui::vec2(style.offset.x, style.offset.y) * unit;
    if style.kind.has_cross() && style.cross_width > 0.0 && style.cross_length > 0.0 {
        let w = style.cross_width * unit;
        let len = style.cross_length * unit;
        let o = style.cross_outline_width.max(0.0) * unit;
        let rects: Vec<egui::Rect> = if style.kind == CustomCrosshair::FullCross {
            let span = 2.0 * (w * 0.5 + len);
            vec![
                egui::Rect::from_center_size(center, egui::vec2(span, w)),
                egui::Rect::from_center_size(center, egui::vec2(w, span)),
            ]
        } else {
            let gap = w * 0.5 + style.cross_gap.max(0.0) * unit;
            let (cx, cy, hw) = (center.x, center.y, w * 0.5);
            vec![
                egui::Rect::from_min_max(
                    egui::pos2(cx + gap, cy - hw),
                    egui::pos2(cx + gap + len, cy + hw),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - gap - len, cy - hw),
                    egui::pos2(cx - gap, cy + hw),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - hw, cy + gap),
                    egui::pos2(cx + hw, cy + gap + len),
                ),
                egui::Rect::from_min_max(
                    egui::pos2(cx - hw, cy - gap - len),
                    egui::pos2(cx + hw, cy - gap),
                ),
            ]
        };
        if o > 0.0 {
            let radius = if style.cross_rounded { o } else { 0.0 };
            for r in &rects {
                painter.rect_filled(r.expand(o), radius, color32(style.cross_outline_color));
            }
        }
        for r in &rects {
            painter.rect_filled(*r, 0.0, color32(style.cross_color));
        }
    }
    if style.kind.has_dot() && style.dot_width > 0.0 {
        let r = style.dot_width * unit * 0.5;
        let o = style.dot_outline_width.max(0.0) * unit;
        if style.dot_rounded {
            if o > 0.0 {
                painter.circle_filled(center, r + o, color32(style.dot_outline_color));
            }
            painter.circle_filled(center, r, color32(style.dot_color));
        } else {
            if o > 0.0 {
                painter.rect_filled(
                    egui::Rect::from_center_size(center, egui::Vec2::splat(2.0 * (r + o))),
                    0.0,
                    color32(style.dot_outline_color),
                );
            }
            painter.rect_filled(
                egui::Rect::from_center_size(center, egui::Vec2::splat(2.0 * r)),
                0.0,
                color32(style.dot_color),
            );
        }
    }
}

/// Live crosshair preview over a bright-sky / dark-interior split, with a local (non-cvar)
/// spread slider to show how the crosshair blooms while firing.
pub(super) fn crosshair_preview(ui: &mut egui::Ui, cvars: &CvarRegistry) {
    use crate::ui::crosshair::CustomCrosshairCvars;
    ui.vertical(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(176.0, 176.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(0x2B, 0x2A, 0x24));
        painter.add(egui::Shape::convex_polygon(
            vec![rect.left_top(), rect.right_top(), rect.left_bottom()],
            egui::Color32::from_rgb(0xA9, 0xBC, 0xCB),
            egui::Stroke::NONE,
        ));
        painter.rect_stroke(
            rect,
            0.0,
            egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Inside,
        );

        let spread_id = ui.id().with("crosshair_preview_spread");
        let mut spread: f32 = ui.data(|d| d.get_temp(spread_id)).unwrap_or(0.0);
        let hidden = cvars.get_i32("cg_drawCrosshair").unwrap_or(1) < 0;
        let custom = CustomCrosshairCvars::from_cvars(cvars);
        let muted = |text: &str| {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                egui::FontId::proportional(12.0),
                egui_colors::TEXT_PARCHMENT,
            );
        };
        if hidden {
            muted(&tr("Crosshair hidden"));
        } else if let Some(parsed) = custom {
            let style = parsed.resolve(100, spread, false);
            paint_custom_crosshair(&painter, rect.center(), &style, CROSSHAIR_PREVIEW_UNIT);
        } else {
            muted(&tr("Classic sprite\n(previewed in game)"));
        }

        ui.add_enabled_ui(custom.is_some() && !hidden, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().slider_width = 110.0;
                ui.label(tr("Spread"));
                if ui
                    .add(egui::Slider::new(&mut spread, 0.0..=1.0).show_value(false))
                    .on_hover_text(tr("Preview only: simulates weapon spread while firing."))
                    .changed()
                {
                    ui.data_mut(|d| d.insert_temp(spread_id, spread));
                }
            });
        });
    });
}

/// Options > HUD > Crosshair: presets, live preview, and modern / classic style controls.
pub(super) fn render_crosshair_settings(
    ui: &mut egui::Ui,
    hud: &mut HudViewModel,
    cvars: &mut CvarRegistry,
) {
    use crate::ui::crosshair::{
        CROSSHAIR_PRESETS, apply_crosshair_preset, crosshair_preset_active,
    };
    et_subwindow(ui, &tr("CROSSHAIR"), |ui| {
        let draw = cvars.get_i32("cg_drawCrosshair").unwrap_or(1);
        let custom_mode = cvars.get_i32("cg_customCrosshair").unwrap_or(0);
        let modern = (1..=4).contains(&custom_mode);

        ui.horizontal_top(|ui| {
            crosshair_preview(ui, cvars);
            ui.add_space(12.0);
            ui.vertical(|ui| {
                ui.label(egui::RichText::new(tr("PRESETS")).color(egui_colors::TEXT_MUTED));
                ui.horizontal_wrapped(|ui| {
                    for preset in CROSSHAIR_PRESETS {
                        let size = egui::vec2(84.0, 22.0);
                        let resp = if crosshair_preset_active(cvars, preset) {
                            et_primary_button(ui, preset.name, size)
                        } else {
                            et_button(ui, preset.name, size)
                        };
                        if resp.on_hover_text(preset.hint).clicked() {
                            apply_crosshair_preset(cvars, preset);
                            hud.crosshair.visible = true;
                        }
                    }
                });
                ui.add_space(8.0);
                egui::Grid::new("settings_crosshair_style_grid")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(tr("Show Crosshair"));
                        let mut visible = draw >= 0;
                        if ui.checkbox(&mut visible, tr("Enabled")).changed() {
                            let _ = cvars.set_i32("cg_drawCrosshair", if visible { 1 } else { -1 });
                            hud.crosshair.visible = visible;
                        }
                        ui.end_row();

                        ui.label(tr("Style"));
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(modern, tr("Modern"))
                                .on_hover_text(tr(
                                    "Crisp procedural crosshair (cg_customCrosshair).",
                                ))
                                .clicked()
                                && !modern
                            {
                                let _ = cvars.set_i32("cg_customCrosshair", 3);
                            }
                            if ui
                                .selectable_label(!modern, tr("Classic Sprite"))
                                .on_hover_text(tr(
                                    "Original W:ET sprite crosshairs (cg_drawCrosshair).",
                                ))
                                .clicked()
                                && modern
                            {
                                let _ = cvars.set_i32("cg_customCrosshair", 0);
                            }
                        });
                        ui.end_row();

                        if modern {
                            ui.label(tr("Shape"));
                            cvar_choice(ui, cvars, "cg_customCrosshair", CUSTOM_CROSSHAIR_CHOICES);
                        } else {
                            ui.label(tr("Sprite"));
                            cvar_choice(ui, cvars, "cg_drawCrosshair", STOCK_CROSSHAIR_CHOICES);
                        }
                        ui.end_row();
                    });
            });
        });

        ui.add_space(8.0);
        egui::Grid::new("settings_crosshair_detail_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                if modern {
                    render_modern_crosshair_rows(ui, cvars, custom_mode);
                } else {
                    render_classic_crosshair_rows(ui, cvars);
                }

                ui.label(tr("Position Offset"));
                ui.horizontal(|ui| {
                    ui.spacing_mut().slider_width = 90.0;
                    ui.label("X");
                    cvar_slider_step(ui, cvars, "cg_crosshairX", -40.0..=40.0, 1.0);
                    ui.label("Y");
                    cvar_slider_step(ui, cvars, "cg_crosshairY", -40.0..=40.0, 1.0);
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.separator();
        egui::Grid::new("settings_crosshair_target_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Target Names (cg_drawCrosshairNames)"));
                cvar_checkbox(ui, cvars, "cg_drawCrosshairNames", &tr("Enabled"));
                ui.end_row();

                ui.label(tr("Target Info (cg_drawCrosshairInfo)"));
                cvar_bits(
                    ui,
                    cvars,
                    "cg_drawCrosshairInfo",
                    7,
                    &[
                        (1, tr_noop("Health bar")),
                        (2, tr_noop("Class")),
                        (4, tr_noop("Rank")),
                    ],
                );
                ui.end_row();

                ui.label(tr("Weapon Stability (cg_drawSpreadScale)"));
                cvar_choice(
                    ui,
                    cvars,
                    "cg_drawSpreadScale",
                    &[
                        (tr_noop("Off"), 0),
                        (tr_noop("Scoped weapons"), 1),
                        (tr_noop("Always"), 2),
                    ],
                );
                ui.end_row();
            });
    });
}

/// Modern procedural crosshair rows (`cg_customCrosshair*`).
pub(super) fn render_modern_crosshair_rows(ui: &mut egui::Ui, cvars: &mut CvarRegistry, mode: i32) {
    let has_cross = mode != 2;
    let has_dot = matches!(mode, 1 | 2 | 4);
    let white = [1.0, 1.0, 1.0, 0.95];
    let black = [0.0, 0.0, 0.0, 0.6];
    let fill = cvar_color_u8(cvars, "cg_customCrosshairCrossColor", white);
    let outline = cvar_color_u8(cvars, "cg_customCrosshairCrossOutlineColor", black);
    let set_fill = |cvars: &mut CvarRegistry, c: [u8; 4]| {
        let hex = crosshair_color_hex(c);
        let _ = cvars.set("cg_customCrosshairCrossColor", &hex);
        let _ = cvars.set("cg_customCrosshairDotColor", &hex);
    };
    let set_outline = |cvars: &mut CvarRegistry, c: [u8; 4]| {
        let hex = crosshair_color_hex(c);
        let _ = cvars.set("cg_customCrosshairCrossOutlineColor", &hex);
        let _ = cvars.set("cg_customCrosshairDotOutlineColor", &hex);
    };

    ui.label(tr("Colour"));
    if let Some(c) = crosshair_color_row(ui, fill) {
        set_fill(cvars, c);
    }
    ui.end_row();

    ui.label(tr("Opacity"));
    let mut alpha = f32::from(fill[3]) / 255.0;
    if ui
        .add(egui::Slider::new(&mut alpha, 0.1..=1.0).fixed_decimals(2))
        .changed()
    {
        set_fill(cvars, [fill[0], fill[1], fill[2], unit_to_u8(alpha)]);
    }
    ui.end_row();

    if has_cross {
        ui.label(tr("Thickness"));
        cvar_slider_step(ui, cvars, "cg_customCrosshairCrossWidth", 0.25..=4.0, 0.25);
        ui.end_row();

        ui.label(tr("Length"));
        cvar_slider_step(ui, cvars, "cg_customCrosshairCrossLength", 1.0..=16.0, 0.25);
        ui.end_row();

        if mode != 4 {
            ui.label(tr("Center Gap"));
            cvar_slider_step(ui, cvars, "cg_customCrosshairCrossGap", 0.0..=10.0, 0.25);
            ui.end_row();
        }
    }

    if has_dot {
        ui.label(tr("Dot Size"));
        cvar_slider_step(ui, cvars, "cg_customCrosshairDotWidth", 0.5..=6.0, 0.25);
        ui.end_row();
    }

    ui.label(tr("Outline"));
    ui.horizontal(|ui| {
        ui.spacing_mut().slider_width = 90.0;
        let mut width = cvars
            .get_f32("cg_customCrosshairCrossOutlineWidth")
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.0, 2.0);
        if ui
            .add(
                egui::Slider::new(&mut width, 0.0..=2.0)
                    .step_by(0.25)
                    .fixed_decimals(2),
            )
            .on_hover_text(tr("Outline width (0 = none)"))
            .changed()
        {
            let v = format!("{width:.2}");
            let _ = cvars.set("cg_customCrosshairCrossOutlineWidth", &v);
            let _ = cvars.set("cg_customCrosshairDotOutlineWidth", &v);
        }
        let mut out_alpha = f32::from(outline[3]) / 255.0;
        ui.label(tr("Opacity"));
        if ui
            .add(egui::Slider::new(&mut out_alpha, 0.0..=1.0).fixed_decimals(2))
            .changed()
        {
            set_outline(
                cvars,
                [outline[0], outline[1], outline[2], unit_to_u8(out_alpha)],
            );
        }
        let mut rounded = cvars
            .get_i32("cg_customCrosshairCrossOutlineRounded")
            .unwrap_or(1)
            != 0;
        if ui.checkbox(&mut rounded, tr("Rounded")).changed() {
            let v = i32::from(rounded);
            let _ = cvars.set_i32("cg_customCrosshairCrossOutlineRounded", v);
            let _ = cvars.set_i32("cg_customCrosshairDotOutlineRounded", v);
        }
    });
    ui.end_row();

    if has_cross {
        ui.label(tr("Spread Expansion"));
        cvar_slider_step(
            ui,
            cvars,
            "cg_customCrosshairCrossSpreadDistance",
            0.0..=30.0,
            0.5,
        );
        ui.end_row();

        ui.label(tr("Airborne Multiplier"));
        cvar_slider_step(
            ui,
            cvars,
            "cg_customCrosshairCrossSpreadOTGCoef",
            1.0..=3.0,
            0.1,
        );
        ui.end_row();
    }

    ui.label(tr("Health Tint"));
    cvar_checkbox(
        ui,
        cvars,
        "cg_customCrosshairHealth",
        &tr("Colour by health"),
    );
    ui.end_row();
}

/// Classic sprite crosshair rows (`cg_crosshairSize`, `cg_crosshairColor`, ...).
pub(super) fn render_classic_crosshair_rows(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    ui.label(tr("Size"));
    cvar_slider_step(ui, cvars, "cg_crosshairSize", 16.0..=96.0, 1.0);
    ui.end_row();

    ui.label(tr("Colour"));
    let current = cvar_color_u8(cvars, "cg_crosshairColor", [1.0; 4]);
    if let Some(c) = crosshair_color_row(ui, [current[0], current[1], current[2], 255]) {
        let _ = cvars.set(
            "cg_crosshairColor",
            &format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]),
        );
    }
    ui.end_row();

    ui.label(tr("Opacity"));
    cvar_slider_step(ui, cvars, "cg_crosshairAlpha", 0.1..=1.0, 0.05);
    ui.end_row();

    ui.label(tr("Weapon Spread"));
    cvar_checkbox(ui, cvars, "cg_crosshairPulse", &tr("Expand with spread"));
    ui.end_row();

    ui.label(tr("Health Tint"));
    cvar_checkbox(ui, cvars, "cg_crosshairHealth", &tr("Colour by health"));
    ui.end_row();
}
