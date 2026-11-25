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

/// Egui palette constants mirroring the native `bevy_ui` tactical colors and ET:Legacy
/// `ui/menumacros.h` window/button chrome.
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

    /// ET:Legacy `background_1` base fill (`.70 .63 .49 1`).
    pub const ET_BACKDROP_TAN: Color32 = Color32::from_rgb(0xb3, 0xa1, 0x7d);
    /// ET:Legacy front-end menu window fill (`WINDOW_FUI` translucent dark box).
    pub const ET_WINDOW_BG: Color32 = Color32::from_rgba_unmultiplied(12, 14, 12, 185);
    /// ET:Legacy in-game menu/overlay window fill (`WINDOW_INGAME` `0 0 0 .88`).
    pub const ET_WINDOW_INGAME_BG: Color32 = Color32::from_rgba_unmultiplied(8, 10, 8, 226);
    /// ET:Legacy `SUBWINDOW` inset fill (`0 0 0 .25`).
    pub const ET_SUBWINDOW_BG: Color32 = Color32::from_rgba_unmultiplied(0, 0, 0, 82);
    /// ET:Legacy crisp 1px panel/button border (`.5 .5 .5 .5`).
    pub const ET_BORDER: Color32 = Color32::from_rgba_unmultiplied(128, 128, 128, 140);
    /// ET:Legacy titlebar / subwindow header olive-slate fill (`.16 .20 .17 .85`).
    pub const ET_HEADER_OLIVE: Color32 = Color32::from_rgba_unmultiplied(41, 51, 43, 218);
    /// ET:Legacy titlebar gradient right-edge fade.
    pub const ET_HEADER_OLIVE_FADE: Color32 = Color32::from_rgba_unmultiplied(41, 51, 43, 28);
    /// ET:Legacy titlebar inner border (`.1 .1 .1 .2`).
    pub const ET_TITLE_BORDER: Color32 = Color32::from_rgba_unmultiplied(26, 26, 26, 80);
    /// ET:Legacy `BUTTON` resting fill (`.3 .3 .3 .45`).
    pub const ET_BUTTON_BG: Color32 = Color32::from_rgba_unmultiplied(76, 76, 76, 124);
    /// ET:Legacy `BUTTON` hover fill.
    pub const ET_BUTTON_HOVER: Color32 = Color32::from_rgba_unmultiplied(72, 88, 74, 195);
    /// ET:Legacy `BUTTON` active/pressed fill.
    pub const ET_BUTTON_ACTIVE: Color32 = Color32::from_rgba_unmultiplied(150, 42, 34, 215);
    /// ET:Legacy primary CTA tint (subtle olive-gold).
    pub const ET_BUTTON_PRIMARY: Color32 = Color32::from_rgba_unmultiplied(64, 80, 62, 200);
    /// ET:Legacy titlebar text (`.85 .85 .80`).
    pub const ET_TEXT_HEADER: Color32 = Color32::from_rgb(0xd8, 0xd8, 0xcc);
    /// ET:Legacy button label text (`.80 .80 .77`).
    pub const ET_TEXT_BUTTON: Color32 = Color32::from_rgb(0xcc, 0xcc, 0xc4);
    /// ET:Legacy server-browser alternating zebra row tint (`.2 .2 .2 .4`).
    pub const ET_ROW_ALT: Color32 = Color32::from_rgba_unmultiplied(51, 51, 51, 102);
    /// ET:Legacy column tab fill (`.1 .1 .1 .35`).
    pub const ET_TAB_BG: Color32 = Color32::from_rgba_unmultiplied(26, 26, 26, 115);
    /// ET:Legacy active sort column / tab highlight (`.35 .35 .35 .28`).
    pub const ET_COLUMN_ACTIVE: Color32 = Color32::from_rgba_unmultiplied(96, 106, 94, 82);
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

/// Applies the authentic W:ET / ET:Legacy sharp-bordered olive-charcoal theme to an egui context.
pub fn apply_et_egui_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui_colors::BG_PANEL;
    visuals.panel_fill = egui_colors::BG_DARK;
    visuals.faint_bg_color = egui_colors::BG_ELEVATED;
    visuals.extreme_bg_color = egui_colors::BG_DARK;
    visuals.window_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.window_corner_radius = egui::CornerRadius::ZERO;
    visuals.menu_corner_radius = egui::CornerRadius::ZERO;
    visuals.override_text_color = Some(egui_colors::TEXT_PARCHMENT);

    visuals.selection.bg_fill = egui::Color32::from_rgb(0x4a, 0x52, 0x38);
    visuals.selection.stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);

    visuals.widgets.noninteractive.bg_fill = egui_colors::BG_PANEL;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::ZERO;

    visuals.widgets.inactive.bg_fill = egui_colors::ET_BUTTON_BG;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, egui_colors::ET_TEXT_BUTTON);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;

    visuals.widgets.hovered.bg_fill = egui_colors::ET_BUTTON_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::ZERO;

    visuals.widgets.active.bg_fill = egui_colors::ET_BUTTON_ACTIVE;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);
    visuals.widgets.active.corner_radius = egui::CornerRadius::ZERO;

    ctx.set_visuals(visuals);
}

/// Sharp-bordered translucent ET:Legacy front-end menu window frame (`WINDOW_FUI`).
#[must_use]
pub fn et_menu_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_WINDOW_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6))
}

/// Sharp-bordered dark ET:Legacy in-game menu / overlay frame (`WINDOW_INGAME`).
#[must_use]
pub fn et_ingame_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_WINDOW_INGAME_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6))
}

/// Sharp-bordered ET:Legacy `SUBWINDOW` container frame.
#[must_use]
pub fn et_subwindow_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_SUBWINDOW_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(4))
}

/// Paints an ET:Legacy olive-slate horizontal gradient titlebar (`titlebar` + `titlebargradient`)
/// inside `rect`.
pub fn paint_et_titlebar_bg(painter: &egui::Painter, rect: egui::Rect, solid_fraction: f32) {
    let frac = solid_fraction.clamp(0.05, 0.95);
    let split_x = rect.left() + rect.width() * frac;
    let solid_rect = egui::Rect::from_min_max(rect.min, egui::pos2(split_x, rect.bottom()));
    painter.rect_filled(solid_rect, egui::CornerRadius::ZERO, egui_colors::ET_HEADER_OLIVE);

    let grad_rect = egui::Rect::from_min_max(egui::pos2(split_x, rect.top()), rect.max);
    let mut mesh = egui::Mesh::default();
    let base = mesh.vertices.len() as u32;
    let uv = egui::pos2(0.0, 0.0);
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.left_top(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.right_top(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE_FADE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.right_bottom(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE_FADE,
    });
    mesh.vertices.push(egui::epaint::Vertex {
        pos: grad_rect.left_bottom(),
        uv,
        color: egui_colors::ET_HEADER_OLIVE,
    });
    mesh.indices
        .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    painter.add(egui::Shape::mesh(mesh));
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_TITLE_BORDER),
        egui::StrokeKind::Inside,
    );
}

/// Draws a full-width ET:Legacy `WINDOW` titlebar (`26px` tall) with optional right-aligned items.
pub fn et_titlebar(ui: &mut egui::Ui, title: &str, right_content: impl FnOnce(&mut egui::Ui)) {
    let height = 26.0;
    let width = ui.available_width().max(60.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    paint_et_titlebar_bg(ui.painter(), rect, 0.35);

    let mut child_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(6.0, 2.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child_ui.label(
        egui::RichText::new(title)
            .size(15.0)
            .strong()
            .color(egui_colors::ET_TEXT_HEADER),
    );
    child_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right_content);
}

/// Draws an ET:Legacy `SUBWINDOW` box with its compact olive-slate header strip (`18px`) and
/// optional right-aligned header controls (e.g. `RESET` or `REFRESH`).
pub fn et_subwindow_with_header(
    ui: &mut egui::Ui,
    title: &str,
    header_right: impl FnOnce(&mut egui::Ui),
    add_body: impl FnOnce(&mut egui::Ui),
) {
    et_subwindow_frame().show(ui, |ui| {
        let width = ui.available_width().max(40.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 19.0), egui::Sense::hover());
        paint_et_titlebar_bg(ui.painter(), rect, 0.45);
        let mut hdr = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(egui::vec2(5.0, 1.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hdr.label(
            egui::RichText::new(title)
                .size(11.5)
                .strong()
                .color(egui_colors::ET_TEXT_HEADER),
        );
        hdr.with_layout(egui::Layout::right_to_left(egui::Align::Center), header_right);
        ui.add_space(4.0);
        add_body(ui);
    });
}

/// Draws an ET:Legacy `SUBWINDOW` box with a plain titlebar and body.
pub fn et_subwindow(ui: &mut egui::Ui, title: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    et_subwindow_with_header(ui, title, |_| {}, add_body);
}

/// Draws an ET:Legacy framed rectangular `BUTTON` (`ui/menumacros.h` `BUTTON`).
pub fn et_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .strong()
                .size(12.5)
                .color(egui_colors::ET_TEXT_BUTTON),
        )
        .fill(egui_colors::ET_BUTTON_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .min_size(size),
    )
}

/// Draws an accented ET:Legacy primary CTA button (`PLAY`, `JOIN SERVER`, `OK`).
pub fn et_primary_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .strong()
                .size(12.5)
                .color(egui_colors::TEXT_PARCHMENT),
        )
        .fill(egui_colors::ET_BUTTON_PRIMARY)
        .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD))
        .corner_radius(egui::CornerRadius::ZERO)
        .min_size(size),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn et_frames_use_sharp_corners_and_menumacros_borders() {
        for frame in [et_menu_frame(), et_ingame_frame(), et_subwindow_frame()] {
            assert_eq!(frame.corner_radius, egui::CornerRadius::ZERO);
            assert_eq!(frame.stroke.color, egui_colors::ET_BORDER);
            assert!((frame.stroke.width - 1.0).abs() < f32::EPSILON);
        }
        assert!(et_ingame_frame().fill.a() > et_menu_frame().fill.a());
        assert!(et_menu_frame().fill.a() > et_subwindow_frame().fill.a());
    }
}
