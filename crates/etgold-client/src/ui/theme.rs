//! Authentic Wolfenstein: Enemy Territory tactical color palette and Quake color converters.

use bevy::prelude::Color;
use bevy_egui::egui;
use etgold_cvar::{EtColor, parse_color_spans};

/// Deep olive-charcoal backdrop (`#131712`).
pub const BG_DARK: Color = Color::srgb_u8(0x13, 0x17, 0x12);
/// Tactical panel surface (`#191e17`).
pub const BG_PANEL: Color = Color::srgb_u8(0x19, 0x1e, 0x17);
/// Semi-transparent HUD panel backdrop (`#191e17`, ~86% alpha).
pub const BG_PANEL_TRANSLUCENT: Color = Color::srgba_u8(0x19, 0x1e, 0x17, 220);
/// Elevated header / table strip (`#22291f`).
pub const BG_ELEVATED: Color = Color::srgb_u8(0x22, 0x29, 0x1f);
/// Gunmetal tactical border (`#343d30`).
pub const BORDER_GUNMETAL: Color = Color::srgb_u8(0x34, 0x3d, 0x30);
/// Axis / warning / unsupported-mod crimson (`#b8221e`).
pub const ACCENT_CRIMSON: Color = Color::srgb_u8(0xb8, 0x22, 0x1e);
/// Objective / XP / rank / selection gold (`#d8ae48`).
pub const ACCENT_GOLD: Color = Color::srgb_u8(0xd8, 0xae, 0x48);
/// Allies tactical blue (`#3d7ec7`).
pub const ACCENT_ALLIES: Color = Color::srgb_u8(0x3d, 0x7e, 0xc7);
/// Compatible / ready / healthy military green (`#4ea64e`).
pub const ACCENT_COMPATIBLE: Color = Color::srgb_u8(0x4e, 0xa6, 0x4e);
/// Primary warm parchment text (`#e3dfd3`).
pub const TEXT_PARCHMENT: Color = Color::srgb_u8(0xe3, 0xdf, 0xd3);
/// Secondary muted olive-grey text (`#9aa395`).
pub const TEXT_MUTED: Color = Color::srgb_u8(0x9a, 0xa3, 0x95);

/// Egui palette constants mirroring the native `bevy_ui` tactical colors.
pub mod egui_colors {
    use bevy_egui::egui::Color32;

    /// `#131712`
    pub const BG_DARK: Color32 = Color32::from_rgb(0x13, 0x17, 0x12);
    /// `#191e17`
    pub const BG_PANEL: Color32 = Color32::from_rgb(0x19, 0x1e, 0x17);
    /// Translucent drop-down console background (`#121711`, alpha 234).
    pub const BG_CONSOLE: Color32 = Color32::from_rgba_premultiplied(16, 21, 15, 234);
    /// `#22291f`
    pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x22, 0x29, 0x1f);
    /// `#2b3428`
    pub const BG_HOVER: Color32 = Color32::from_rgb(0x2b, 0x34, 0x28);
    /// `#343d30`
    pub const BORDER_GUNMETAL: Color32 = Color32::from_rgb(0x34, 0x3d, 0x30);
    /// `#b8221e`
    pub const ACCENT_CRIMSON: Color32 = Color32::from_rgb(0xb8, 0x22, 0x1e);
    /// `#d8ae48`
    pub const ACCENT_GOLD: Color32 = Color32::from_rgb(0xd8, 0xae, 0x48);
    /// `#3d7ec7`
    pub const ACCENT_ALLIES: Color32 = Color32::from_rgb(0x3d, 0x7e, 0xc7);
    /// `#4ea64e`
    pub const ACCENT_COMPATIBLE: Color32 = Color32::from_rgb(0x4e, 0xa6, 0x4e);
    /// `#e3dfd3`
    pub const TEXT_PARCHMENT: Color32 = Color32::from_rgb(0xe3, 0xdf, 0xd3);
    /// `#9aa395`
    pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x9a, 0xa3, 0x95);
}

/// Converts a canonical Wolfenstein: Enemy Territory [`EtColor`] (`^0`–`^z`) to a Bevy [`Color`].
#[must_use]
pub const fn et_color_to_bevy(color: EtColor) -> Color {
    Color::srgb_u8(color.r, color.g, color.b)
}

/// Converts a canonical Wolfenstein: Enemy Territory [`EtColor`] (`^0`–`^z`) to an [`egui::Color32`].
#[must_use]
pub const fn et_color_to_egui(color: EtColor) -> egui::Color32 {
    egui::Color32::from_rgb(color.r, color.g, color.b)
}

/// Applies the authentic W:ET olive-charcoal, gunmetal, gold, and parchment theme to an egui context.
pub fn apply_et_egui_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui_colors::BG_PANEL;
    visuals.panel_fill = egui_colors::BG_DARK;
    visuals.faint_bg_color = egui_colors::BG_ELEVATED;
    visuals.extreme_bg_color = egui_colors::BG_DARK;
    visuals.window_stroke = egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL);
    visuals.window_corner_radius = 2.0.into();
    visuals.override_text_color = Some(egui_colors::TEXT_PARCHMENT);

    visuals.selection.bg_fill = egui::Color32::from_rgb(0x52, 0x46, 0x22);
    visuals.selection.stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);

    visuals.widgets.noninteractive.bg_fill = egui_colors::BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);

    visuals.widgets.inactive.bg_fill = egui_colors::BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);

    visuals.widgets.hovered.bg_fill = egui_colors::BG_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);

    visuals.widgets.active.bg_fill = egui_colors::ACCENT_CRIMSON;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);

    ctx.set_visuals(visuals);
}

/// Builds an [`egui::text::LayoutJob`] rendering Quake / W:ET `^0`–`^z` colored spans cleanly.
#[must_use]
pub fn quake_colored_layout_job(
    text: &str,
    font_id: egui::FontId,
    default_color: egui::Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let spans = parse_color_spans(text);
    if spans.is_empty() {
        return job;
    }

    for span in spans {
        let color = if span.color == EtColor::WHITE {
            default_color
        } else {
            et_color_to_egui(span.color)
        };
        job.append(
            &span.text,
            0.0,
            egui::TextFormat {
                font_id: font_id.clone(),
                color,
                ..Default::default()
            },
        );
    }
    job
}

/// Renders a Quake color-coded string inline inside an `egui::Ui` using proportional text.
pub fn label_quake_colored(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let job = quake_colored_layout_job(
        text,
        egui::FontId::proportional(13.5),
        egui_colors::TEXT_PARCHMENT,
    );
    ui.label(job)
}

/// Renders a Quake color-coded string inline inside an `egui::Ui` using monospace text.
pub fn monospace_quake_colored(ui: &mut egui::Ui, text: &str, size: f32) -> egui::Response {
    let job = quake_colored_layout_job(
        text,
        egui::FontId::monospace(size),
        egui_colors::TEXT_PARCHMENT,
    );
    ui.label(job)
}
