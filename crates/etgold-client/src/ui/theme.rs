//! Authentic Wolfenstein: Enemy Territory tactical color palette and Quake color converters.

use bevy::prelude::Color;
use bevy_egui::egui;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::audio::{UiAudioCue, queue_egui_ui_audio};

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
/// Default ET:Legacy HUD panel fill (`HUD_Background`: `.16 .20 .17 .5`).
pub const HUD_BG: Color = Color::srgba(0.16, 0.2, 0.17, 0.5);
/// Default ET:Legacy HUD border (`HUD_Border`: `.5 .5 .5 .5`).
pub const HUD_BORDER: Color = Color::srgba(0.5, 0.5, 0.5, 0.5);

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

    const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
        Color32::from_rgba_premultiplied(
            ((r as u16 * a as u16 + 127) / 255) as u8,
            ((g as u16 * a as u16 + 127) / 255) as u8,
            ((b as u16 * a as u16 + 127) / 255) as u8,
            a,
        )
    }

    /// ET:Legacy `background_1` base fill (`.70 .63 .49 1`).
    pub const ET_BACKDROP_TAN: Color32 = Color32::from_rgb(0xb3, 0xa1, 0x7d);
    /// Original W:ET / ET:Legacy front-end menu window fill (`ui/menumacros.h` `0 0 0 .2`).
    pub const ET_WINDOW_BG: Color32 = rgba(0, 0, 0, 51);
    /// ET:Legacy in-game menu/overlay window fill (`WINDOW_INGAME` `0 0 0 .88`).
    pub const ET_WINDOW_INGAME_BG: Color32 = rgba(8, 10, 8, 226);
    /// Original W:ET / ET:Legacy `SUBWINDOW` subtle inset fill (`0 0 0 .15`).
    pub const ET_SUBWINDOW_BG: Color32 = rgba(0, 0, 0, 38);
    /// ET:Legacy crisp 1px panel/button border (`.5 .5 .5 .5`).
    pub const ET_BORDER: Color32 = rgba(128, 128, 128, 140);
    /// ET:Legacy titlebar / subwindow header olive-slate fill (`.16 .20 .17 .85`).
    pub const ET_HEADER_OLIVE: Color32 = rgba(41, 51, 43, 218);
    /// ET:Legacy titlebar gradient right-edge fade.
    pub const ET_HEADER_OLIVE_FADE: Color32 = rgba(41, 51, 43, 28);
    /// ET:Legacy titlebar inner border (`.1 .1 .1 .2`).
    pub const ET_TITLE_BORDER: Color32 = rgba(26, 26, 26, 80);
    /// ET:Legacy `BUTTON` resting fill (`.3 .3 .3 .45`).
    pub const ET_BUTTON_BG: Color32 = rgba(76, 76, 76, 124);
    /// ET:Legacy `BUTTON` hover fill.
    pub const ET_BUTTON_HOVER: Color32 = rgba(92, 114, 88, 225);
    /// ET:Legacy `BUTTON` active/pressed fill.
    pub const ET_BUTTON_ACTIVE: Color32 = rgba(150, 42, 34, 225);
    /// ET:Legacy primary CTA tint (subtle olive-gold).
    pub const ET_BUTTON_PRIMARY: Color32 = rgba(64, 80, 62, 200);
    /// ET:Legacy primary CTA hover tint.
    pub const ET_BUTTON_PRIMARY_HOVER: Color32 = rgba(98, 124, 90, 235);
    /// Brightened gold border used on hovered primary / active buttons.
    pub const ET_BORDER_GOLD_HOVER: Color32 = Color32::from_rgb(0xf0, 0xc8, 0x60);
    /// ET:Legacy titlebar text (`.85 .85 .80`).
    pub const ET_TEXT_HEADER: Color32 = Color32::from_rgb(0xd8, 0xd8, 0xcc);
    /// ET:Legacy button label text (`.80 .80 .77`).
    pub const ET_TEXT_BUTTON: Color32 = Color32::from_rgb(0xcc, 0xcc, 0xc4);
    /// Highlighted warm parchment text for hovered / active UI items.
    pub const ET_TEXT_HOVER: Color32 = Color32::from_rgb(0xf4, 0xf0, 0xe2);
    /// ET:Legacy server-browser alternating zebra row tint (`.2 .2 .2 .4`).
    pub const ET_ROW_ALT: Color32 = rgba(51, 51, 51, 102);
    /// ET:Legacy column tab fill (`.1 .1 .1 .35`).
    pub const ET_TAB_BG: Color32 = rgba(26, 26, 26, 115);
    /// ET:Legacy column tab hover fill.
    pub const ET_TAB_HOVER: Color32 = rgba(82, 98, 78, 205);
    /// ET:Legacy active sort column / tab highlight (`.35 .35 .35 .28`).
    pub const ET_COLUMN_ACTIVE: Color32 = rgba(96, 106, 94, 82);
    /// ET:Legacy active sort column / tab hover highlight.
    pub const ET_COLUMN_ACTIVE_HOVER: Color32 = rgba(116, 130, 110, 155);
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
    visuals.override_text_color = None;
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    visuals.selection.bg_fill = egui::Color32::from_rgb(0x4a, 0x56, 0x38);
    visuals.selection.stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.slider_trailing_fill = true;

    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(0x22, 0x2a, 0x22);
    visuals.widgets.noninteractive.weak_bg_fill = egui::Color32::from_rgb(0x1f, 0x26, 0x1f);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, egui_colors::TEXT_PARCHMENT);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::ZERO;
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(0x36, 0x3e, 0x36);
    visuals.widgets.inactive.weak_bg_fill = egui_colors::ET_BUTTON_BG;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, egui_colors::ET_TEXT_BUTTON);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::ZERO;
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = egui_colors::ET_BUTTON_HOVER;
    visuals.widgets.hovered.weak_bg_fill = egui_colors::ET_BUTTON_HOVER;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, egui_colors::ET_TEXT_HOVER);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::ZERO;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = egui_colors::ET_BUTTON_ACTIVE;
    visuals.widgets.active.weak_bg_fill = egui_colors::ET_BUTTON_ACTIVE;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, egui_colors::ET_TEXT_HOVER);
    visuals.widgets.active.corner_radius = egui::CornerRadius::ZERO;
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = egui_colors::ET_BUTTON_HOVER;
    visuals.widgets.open.weak_bg_fill = egui_colors::ET_BUTTON_HOVER;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD);
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0, egui_colors::ET_TEXT_HOVER);
    visuals.widgets.open.corner_radius = egui::CornerRadius::ZERO;
    visuals.widgets.open.expansion = 0.0;

    ctx.set_visuals(visuals);
    // Game menu labels should never become text-selectable/highlightable (which also lets
    // clickable table rows such as the server browser receive clicks directly on label text).
    ctx.all_styles_mut(|style| {
        style.interaction.selectable_labels = false;
    });
}

/// Sharp-bordered translucent ET:Legacy front-end menu window frame (`WINDOW_FUI`).
pub fn et_menu_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_WINDOW_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6))
}

/// Sharp-bordered dark ET:Legacy in-game menu / overlay frame (`WINDOW_INGAME`).
pub fn et_ingame_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_WINDOW_INGAME_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(6))
}

/// Sharp-bordered ET:Legacy `SUBWINDOW` container frame.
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
    painter.rect_filled(
        solid_rect,
        egui::CornerRadius::ZERO,
        egui_colors::ET_HEADER_OLIVE,
    );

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
    child_ui.with_layout(
        egui::Layout::right_to_left(egui::Align::Center),
        right_content,
    );
}

/// Draws a compact W:ET / ET:Legacy header strip (`21px` tall) for the top-left main menu box.
pub fn et_compact_titlebar(
    ui: &mut egui::Ui,
    title: &str,
    right_content: impl FnOnce(&mut egui::Ui),
) {
    let height = 21.0;
    let width = ui.available_width().max(60.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    paint_et_titlebar_bg(ui.painter(), rect, 0.42);

    let mut child_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(5.0, 1.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child_ui.label(
        egui::RichText::new(title)
            .size(13.0)
            .strong()
            .color(egui_colors::ET_TEXT_HEADER),
    );
    child_ui.with_layout(
        egui::Layout::right_to_left(egui::Align::Center),
        right_content,
    );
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
        hdr.with_layout(
            egui::Layout::right_to_left(egui::Align::Center),
            header_right,
        );
        ui.add_space(4.0);
        add_body(ui);
    });
}

/// Draws an ET:Legacy `SUBWINDOW` box with a plain titlebar and body.
pub fn et_subwindow(ui: &mut egui::Ui, title: &str, add_body: impl FnOnce(&mut egui::Ui)) {
    et_subwindow_with_header(ui, title, |_| {}, add_body);
}

/// Classifies a button label into its authentic W:ET click cue (`sound/menu/cancel.wav` for
/// cancel/back/close actions, `sound/menu/select.wav` otherwise).
#[must_use]
pub fn classify_button_click_cue(label: &str) -> UiAudioCue {
    let upper = label.trim().to_ascii_uppercase();
    if matches!(upper.as_str(), "CANCEL" | "BACK" | "CLOSE" | "NO" | "X")
        || upper.starts_with("CANCEL ")
    {
        UiAudioCue::Cancel
    } else {
        UiAudioCue::Select
    }
}

/// Wires authentic W:ET hover (`sound/menu/filter.wav`) and click (`select.wav` / `cancel.wav`)
/// audio cues onto an `egui::Response`, queueing them on `ui.ctx()` for the audio runtime.
pub fn wire_ui_button_audio(ui: &egui::Ui, response: &egui::Response, click_cue: UiAudioCue) {
    let hover_key = response.id.with("et_ui_audio_hovered");
    let hovered = response.hovered();
    let was_hovered = ui.ctx().data_mut(|data| {
        let prev = data.get_temp::<bool>(hover_key).unwrap_or(false);
        data.insert_temp(hover_key, hovered);
        prev
    });
    if response.clicked() {
        queue_egui_ui_audio(ui.ctx(), click_cue);
    } else if hovered && !was_hovered {
        queue_egui_ui_audio(ui.ctx(), UiAudioCue::Hover);
    }
}

/// Per-state color palette for ET:Legacy framed buttons, applied via egui widget visuals so
/// inactive, hovered, active, and non-interactive states all respond cleanly.
#[derive(Debug, Clone, Copy)]
pub struct EtButtonPalette {
    pub bg: egui::Color32,
    pub bg_hover: egui::Color32,
    pub bg_active: egui::Color32,
    pub stroke: egui::Color32,
    pub stroke_hover: egui::Color32,
    pub text: egui::Color32,
    pub text_hover: egui::Color32,
}

impl EtButtonPalette {
    /// Standard ET:Legacy rectangular button palette.
    pub const STANDARD: Self = Self {
        bg: egui_colors::ET_BUTTON_BG,
        bg_hover: egui_colors::ET_BUTTON_HOVER,
        bg_active: egui_colors::ET_BUTTON_ACTIVE,
        stroke: egui_colors::ET_BORDER,
        stroke_hover: egui_colors::ACCENT_GOLD,
        text: egui_colors::ET_TEXT_BUTTON,
        text_hover: egui_colors::ET_TEXT_HOVER,
    };

    /// Primary CTA button palette (`PLAY`, `JOIN SERVER`, `OK`).
    pub const PRIMARY: Self = Self {
        bg: egui_colors::ET_BUTTON_PRIMARY,
        bg_hover: egui_colors::ET_BUTTON_PRIMARY_HOVER,
        bg_active: egui_colors::ET_BUTTON_ACTIVE,
        stroke: egui_colors::ACCENT_GOLD,
        stroke_hover: egui_colors::ET_BORDER_GOLD_HOVER,
        text: egui_colors::TEXT_PARCHMENT,
        text_hover: egui_colors::ET_TEXT_HOVER,
    };

    /// Resting / active tab or column header palette.
    #[must_use]
    pub const fn tab(active: bool) -> Self {
        if active {
            Self {
                bg: egui_colors::ET_COLUMN_ACTIVE,
                bg_hover: egui_colors::ET_COLUMN_ACTIVE_HOVER,
                bg_active: egui_colors::ET_BUTTON_ACTIVE,
                stroke: egui_colors::ACCENT_GOLD,
                stroke_hover: egui_colors::ET_BORDER_GOLD_HOVER,
                text: egui_colors::TEXT_PARCHMENT,
                text_hover: egui_colors::ET_TEXT_HOVER,
            }
        } else {
            Self {
                bg: egui_colors::ET_TAB_BG,
                bg_hover: egui_colors::ET_TAB_HOVER,
                bg_active: egui_colors::ET_BUTTON_ACTIVE,
                stroke: egui_colors::ET_BORDER,
                stroke_hover: egui_colors::ACCENT_GOLD,
                text: egui_colors::ET_TEXT_BUTTON,
                text_hover: egui_colors::ET_TEXT_HOVER,
            }
        }
    }
}

/// Renders an ET:Legacy framed rectangular button using stateful `egui` widget visuals (so hover
/// and pressed states visibly highlight fill, border, and label text without layout jitter).
pub fn et_styled_button(
    ui: &mut egui::Ui,
    label: &str,
    font_size: f32,
    size: egui::Vec2,
    palette: EtButtonPalette,
    sense: Option<egui::Sense>,
) -> egui::Response {
    let prev_widgets = ui.style().visuals.widgets.clone();
    let prev_override_text = ui.style().visuals.override_text_color;
    {
        let visuals = &mut ui.style_mut().visuals;
        visuals.override_text_color = None;
        let w = &mut visuals.widgets;
        w.inactive.weak_bg_fill = palette.bg;
        w.inactive.bg_fill = palette.bg;
        w.inactive.bg_stroke = egui::Stroke::new(1.0, palette.stroke);
        w.inactive.fg_stroke = egui::Stroke::new(1.0, palette.text);
        w.inactive.corner_radius = egui::CornerRadius::ZERO;
        w.inactive.expansion = 0.0;

        w.hovered.weak_bg_fill = palette.bg_hover;
        w.hovered.bg_fill = palette.bg_hover;
        w.hovered.bg_stroke = egui::Stroke::new(1.0, palette.stroke_hover);
        w.hovered.fg_stroke = egui::Stroke::new(1.0, palette.text_hover);
        w.hovered.corner_radius = egui::CornerRadius::ZERO;
        w.hovered.expansion = 0.0;

        w.active.weak_bg_fill = palette.bg_active;
        w.active.bg_fill = palette.bg_active;
        w.active.bg_stroke = egui::Stroke::new(1.0, palette.stroke_hover);
        w.active.fg_stroke = egui::Stroke::new(1.0, palette.text_hover);
        w.active.corner_radius = egui::CornerRadius::ZERO;
        w.active.expansion = 0.0;

        w.noninteractive.weak_bg_fill = palette.bg;
        w.noninteractive.bg_fill = palette.bg;
        w.noninteractive.bg_stroke = egui::Stroke::new(1.0, palette.stroke);
        w.noninteractive.fg_stroke = egui::Stroke::new(1.0, palette.text);
        w.noninteractive.corner_radius = egui::CornerRadius::ZERO;
        w.noninteractive.expansion = 0.0;
    }

    let mut btn = egui::Button::new(egui::RichText::new(label).strong().size(font_size))
        .corner_radius(egui::CornerRadius::ZERO)
        .min_size(size);
    if let Some(sense) = sense {
        btn = btn.sense(sense);
    }
    let response = ui.add(btn);

    let visuals = &mut ui.style_mut().visuals;
    visuals.widgets = prev_widgets;
    visuals.override_text_color = prev_override_text;
    response
}

/// Draws an ET:Legacy framed rectangular `BUTTON` (`ui/menumacros.h` `BUTTON`) with automatic
/// W:ET hover and click/cancel UI audio cues.
pub fn et_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    let response = et_styled_button(ui, label, 12.5, size, EtButtonPalette::STANDARD, None);
    wire_ui_button_audio(ui, &response, classify_button_click_cue(label));
    response
}

/// Draws an ET:Legacy cancel/back button explicitly wired to `sound/menu/cancel.wav`.
pub fn et_cancel_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    let response = et_styled_button(ui, label, 12.5, size, EtButtonPalette::STANDARD, None);
    wire_ui_button_audio(ui, &response, UiAudioCue::Cancel);
    response
}

/// Draws a compact ET:Legacy titlebar close (`X`) button wired to `sound/menu/cancel.wav`.
pub fn et_close_x_button(ui: &mut egui::Ui) -> egui::Response {
    et_cancel_button(ui, "X", egui::vec2(22.0, 18.0))
}

/// Draws a sharp-cornered ET:Legacy progress bar with a dark track, 1px tactical border,
/// and readable muted-gold fill.
pub fn et_progress_bar(
    ui: &mut egui::Ui,
    fraction: f32,
    height: f32,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let response = ui
        .scope(|ui| {
            ui.visuals_mut().extreme_bg_color = egui_colors::BG_DARK;
            ui.add(
                egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .desired_height(height)
                    .fill(egui_colors::ACCENT_GOLD.gamma_multiply(0.55))
                    .text(text),
            )
        })
        .inner;
    ui.painter().rect_stroke(
        response.rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );
    response
}

/// Draws an accented ET:Legacy primary CTA button (`PLAY`, `JOIN SERVER`, `OK`) with automatic
/// W:ET hover and selection UI audio cues.
pub fn et_primary_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    let response = et_styled_button(ui, label, 12.5, size, EtButtonPalette::PRIMARY, None);
    wire_ui_button_audio(ui, &response, UiAudioCue::Select);
    response
}

/// Draws an ET:Legacy tab button with automatic W:ET hover and selection UI audio cues.
pub fn et_tab_button(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    size: egui::Vec2,
) -> egui::Response {
    let response = et_styled_button(ui, label, 12.0, size, EtButtonPalette::tab(active), None);
    wire_ui_button_audio(ui, &response, UiAudioCue::Select);
    response
}

/// Lifts very low-luminance saturated Quake text colours (notably `^4` pure blue `(0, 0, 255)`
/// and `^0` pure black) so player and server names remain legible on dark tactical panels.
#[must_use]
pub fn legible_dark_panel_color(color: egui::Color32) -> egui::Color32 {
    let [r, g, b, a] = color.to_array();
    let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    if luma >= 64 {
        return color;
    }
    if r == 0 && g == 0 && b == 0 {
        return egui::Color32::from_rgba_unmultiplied(0x88, 0x90, 0x86, a);
    }
    if b >= 140 && r < 80 && g < 100 {
        return egui::Color32::from_rgba_unmultiplied(r.max(0x5c), g.max(0xa4), b.max(0xf2), a);
    }
    let lift = |ch: u8| ch.saturating_add(((255u16 - u16::from(ch)) / 3) as u8);
    egui::Color32::from_rgba_unmultiplied(lift(r), lift(g), lift(b), a)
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
            legible_dark_panel_color(et_color_to_egui(span.color))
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
        // Original W:ET `ui/menumacros.h` translucent `0 0 0 .2` (`rgba(0, 0, 0, 51)`).
        assert_eq!(
            et_menu_frame().fill,
            egui::Color32::from_rgba_premultiplied(0, 0, 0, 51)
        );
        assert_eq!(et_menu_frame().fill.a(), 51);
        assert!(et_ingame_frame().fill.a() > et_menu_frame().fill.a());
        assert!(et_menu_frame().fill.a() > et_subwindow_frame().fill.a());
    }

    #[test]
    fn button_click_classification_and_egui_audio_queue_roundtrip() {
        assert_eq!(classify_button_click_cue("BACK"), UiAudioCue::Cancel);
        assert_eq!(
            classify_button_click_cue("Cancel Download"),
            UiAudioCue::Cancel
        );
        assert_eq!(classify_button_click_cue("Close"), UiAudioCue::Cancel);
        assert_eq!(classify_button_click_cue("NO"), UiAudioCue::Cancel);
        assert_eq!(classify_button_click_cue("X"), UiAudioCue::Cancel);
        assert_eq!(classify_button_click_cue("PLAY"), UiAudioCue::Select);
        assert_eq!(classify_button_click_cue("JOIN SERVER"), UiAudioCue::Select);

        let ctx = egui::Context::default();
        queue_egui_ui_audio(&ctx, UiAudioCue::Hover);
        queue_egui_ui_audio(&ctx, UiAudioCue::Select);
        assert_eq!(
            crate::audio::drain_egui_ui_audio(&ctx),
            vec![UiAudioCue::Hover, UiAudioCue::Select]
        );
        assert!(crate::audio::drain_egui_ui_audio(&ctx).is_empty());
    }

    #[test]
    fn dark_panel_legibility_lifts_pure_blue_and_black_but_keeps_bright_colors() {
        let lifted_blue = legible_dark_panel_color(egui::Color32::from_rgb(0, 0, 255));
        assert!(lifted_blue.r() >= 0x50 && lifted_blue.g() >= 0x90 && lifted_blue.b() >= 0xe0);
        let lifted_black = legible_dark_panel_color(egui::Color32::from_rgb(0, 0, 0));
        assert!(lifted_black.r() >= 0x80);
        let gold = egui_colors::ACCENT_GOLD;
        assert_eq!(legible_dark_panel_color(gold), gold);
    }

    #[test]
    fn et_buttons_paint_distinct_hover_visuals_without_hardcoded_override() {
        let ctx = egui::Context::default();
        apply_et_egui_theme(&ctx);

        let style = ctx.style_of(ctx.theme());
        assert!(!style.interaction.selectable_labels);
        let visuals = style.visuals.clone();
        assert_eq!(visuals.override_text_color, None);
        assert_eq!(
            visuals.interact_cursor,
            Some(egui::CursorIcon::PointingHand)
        );
        assert_ne!(
            visuals.widgets.inactive.weak_bg_fill,
            visuals.widgets.hovered.weak_bg_fill
        );
        assert_ne!(
            visuals.widgets.inactive.bg_stroke,
            visuals.widgets.hovered.bg_stroke
        );

        let collect_rect_fills = |shapes: &[egui::epaint::ClippedShape]| -> Vec<egui::Color32> {
            fn walk(shape: &egui::Shape, out: &mut Vec<egui::Color32>) {
                match shape {
                    egui::Shape::Rect(r) => out.push(r.fill),
                    egui::Shape::Vec(v) => {
                        for s in v {
                            walk(s, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for clipped in shapes {
                walk(&clipped.shape, &mut out);
            }
            out
        };

        let mut btn_rect = egui::Rect::NOTHING;
        let resting = ctx.run_ui(egui::RawInput::default(), |ui| {
            btn_rect = et_button(ui, "PLAY", egui::vec2(140.0, 26.0)).rect;
        });
        let resting_fills = collect_rect_fills(&resting.shapes);
        assert!(
            resting_fills.contains(&egui_colors::ET_BUTTON_BG),
            "resting button should paint ET_BUTTON_BG, got {resting_fills:?}"
        );
        assert!(!resting_fills.contains(&egui_colors::ET_BUTTON_HOVER));

        // Move pointer onto the button center: frame 1 registers hover on the response, frame 2
        // paints the hovered widget state using the stored response.
        let mut hover_input = egui::RawInput::default();
        hover_input
            .events
            .push(egui::Event::PointerMoved(btn_rect.center()));
        let _ = ctx.run_ui(hover_input.clone(), |ui| {
            let _ = et_button(ui, "PLAY", egui::vec2(140.0, 26.0));
        });
        let hovered = ctx.run_ui(hover_input, |ui| {
            let _ = et_button(ui, "PLAY", egui::vec2(140.0, 26.0));
        });
        let hovered_fills = collect_rect_fills(&hovered.shapes);
        assert!(
            hovered_fills.contains(&egui_colors::ET_BUTTON_HOVER),
            "hovered button should paint ET_BUTTON_HOVER, got {hovered_fills:?}"
        );
    }
}
