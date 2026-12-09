//! Authentic Wolfenstein: Enemy Territory tactical color palette and Quake color converters.

use bevy::prelude::{
    Alpha, Children, Color, Entity, Query, TextColor, TextShadow, TextSpan, Without,
};
use bevy_egui::egui;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::audio::{UiAudioCue, queue_egui_ui_audio};

/// Deep olive-charcoal backdrop (`#131712`).
pub const BG_DARK: Color = Color::srgb_u8(0x13, 0x17, 0x12);
/// Axis / warning / unsupported-mod crimson (`#b8221e`).
pub const ACCENT_CRIMSON: Color = Color::srgb_u8(0xb8, 0x22, 0x1e);
/// Objective / XP / rank / selection gold (`#d8ae48`).
pub const ACCENT_GOLD: Color = Color::srgb_u8(0xd8, 0xae, 0x48);
/// Allies tactical blue (`#3d7ec7`).
pub const ACCENT_ALLIES: Color = Color::srgb_u8(0x3d, 0x7e, 0xc7);
/// Urgent objective / cut-off supply warning orange-red (`#e85c3f`).
pub const ACCENT_URGENT: Color = Color::srgb_u8(0xe8, 0x5c, 0x3f);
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
    /// Translucent drop-down console background (`#121614`, alpha 228).
    pub const BG_CONSOLE: Color32 = Color32::from_rgba_premultiplied(16, 20, 18, 228);
    /// `#22291f`
    pub const BG_ELEVATED: Color32 = Color32::from_rgb(0x22, 0x29, 0x1f);
    /// Subtle neutral hover row fill (`rgba(118, 122, 118, 86)`).
    pub const BG_HOVER: Color32 = rgba(118, 122, 118, 86);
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
    /// Urgent objective / cut-off supply warning orange-red (`#e85c3f`).
    pub const ACCENT_URGENT: Color32 = Color32::from_rgb(0xe8, 0x5c, 0x3f);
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

    /// Original W:ET / ET:Legacy front-end menu window fill (`ui/menumacros.h` `0 0 0 .2`).
    pub const ET_WINDOW_BG: Color32 = rgba(0, 0, 0, 51);
    /// ET:Legacy in-game menu/overlay window fill (`WINDOW_INGAME` `0 0 0 .88`).
    pub const ET_WINDOW_INGAME_BG: Color32 = rgba(6, 8, 7, 224);
    /// Original W:ET / ET:Legacy `SUBWINDOW` subtle inset fill (`0 0 0 .15`).
    pub const ET_SUBWINDOW_BG: Color32 = rgba(0, 0, 0, 38);
    /// ET:Legacy crisp 1px window/subwindow border (`.5 .5 .5 .5`).
    pub const ET_BORDER: Color32 = rgba(136, 136, 136, 136);
    /// Original W:ET `BUTTON` recessed dark hairline border (`ui/menumacros.h` `.1 .1 .1 .5`).
    pub const ET_BUTTON_BORDER: Color32 = rgba(26, 26, 26, 148);
    /// Subtle silver border highlight on hovered/focused neutral controls.
    pub const ET_BORDER_HOVER: Color32 = rgba(182, 184, 180, 168);
    /// ET:Legacy titlebar / subwindow header sage-olive (`.16 .20 .17 .8` under `r_gamma 1.3`).
    pub const ET_HEADER_OLIVE: Color32 = rgba(62, 74, 65, 214);
    /// ET:Legacy titlebar gradient right-edge fade.
    pub const ET_HEADER_OLIVE_FADE: Color32 = rgba(62, 74, 65, 18);
    /// ET:Legacy titlebar inner border (`.1 .1 .1 .2`).
    pub const ET_TITLE_BORDER: Color32 = rgba(26, 26, 26, 68);
    /// Original W:ET `BUTTON` resting fill (`ui/menumacros.h` `.3 .3 .3 .4` neutral grey glass).
    pub const ET_BUTTON_BG: Color32 = rgba(77, 77, 77, 112);
    /// Original W:ET `BUTTON` hover fill (`ui/menumacros.h` `.5 .5 .5 .4` lighter neutral grey).
    pub const ET_BUTTON_HOVER: Color32 = rgba(132, 132, 132, 128);
    /// Original W:ET `BUTTON` active/pressed fill (crisp neutral silver press, no red flash).
    pub const ET_BUTTON_ACTIVE: Color32 = rgba(156, 156, 156, 148);
    /// Restrained W:ET primary action fill (authentic sage-olive steel, clearly leading secondary
    /// neutral buttons without breaking W:ET's monochrome tactical aesthetic).
    pub const ET_BUTTON_PRIMARY: Color32 = rgba(74, 92, 78, 198);
    /// Restrained W:ET primary action hover fill.
    pub const ET_BUTTON_PRIMARY_HOVER: Color32 = rgba(96, 118, 100, 222);
    /// W:ET destructive / exit button resting fill (muted crimson glass).
    pub const ET_BUTTON_DANGER: Color32 = rgba(146, 28, 24, 96);
    /// W:ET destructive / exit button hover fill.
    pub const ET_BUTTON_DANGER_HOVER: Color32 = rgba(180, 36, 30, 146);
    /// W:ET destructive / exit button active fill.
    pub const ET_BUTTON_DANGER_ACTIVE: Color32 = rgba(196, 44, 38, 176);
    /// W:ET destructive button border.
    pub const ET_BORDER_DANGER: Color32 = rgba(196, 56, 50, 178);
    /// W:ET sage-olive active tab / selected row highlight.
    pub const ET_OLIVE_ACTIVE: Color32 = rgba(72, 88, 76, 188);
    /// W:ET sage-olive active tab hover highlight.
    pub const ET_OLIVE_ACTIVE_HOVER: Color32 = rgba(94, 114, 98, 212);
    /// Subtle modal backdrop scrim darkening the scene behind centered dialogs.
    pub const ET_MODAL_SCRIM: Color32 = rgba(0, 0, 0, 132);
    /// Subtle hairline divider inside menus and sections.
    pub const ET_DIVIDER: Color32 = rgba(146, 150, 144, 72);
    /// Highlight border used on hovered primary / active buttons (crisp light silver).
    pub const ET_BORDER_GOLD_HOVER: Color32 = Color32::from_rgb(0xd8, 0xdc, 0xd4);
    /// ET:Legacy titlebar text (`.6 .6 .6 1` lifted for `r_gamma 1.3` -> cool muted silver).
    pub const ET_TEXT_HEADER: Color32 = Color32::from_rgb(0xb6, 0xba, 0xb4);
    /// ET:Legacy button label text (`.6 .6 .6 1` lifted for `r_gamma 1.3` -> cool muted silver).
    pub const ET_TEXT_BUTTON: Color32 = Color32::from_rgb(0xbc, 0xbc, 0xb8);
    /// Original W:ET hovered / active UI text (`.9 .9 .9 1` -> crisp near-white).
    pub const ET_TEXT_HOVER: Color32 = Color32::from_rgb(0xec, 0xec, 0xe8);
    /// ET:Legacy server-browser / scoreboard darker zebra row (`0 0 0 .5`).
    pub const ET_ROW_DARK: Color32 = rgba(0, 0, 0, 118);
    /// ET:Legacy server-browser alternating zebra row tint (`.2 .2 .2 .4`).
    pub const ET_ROW_ALT: Color32 = rgba(54, 54, 54, 104);
    /// ET:Legacy column tab fill (`.1 .1 .1 .3`).
    pub const ET_TAB_BG: Color32 = rgba(26, 26, 26, 94);
    /// ET:Legacy column tab hover fill.
    pub const ET_TAB_HOVER: Color32 = rgba(94, 96, 94, 120);
    /// ET:Legacy active sort column / tab highlight (`.35 .35 .35 .2`).
    pub const ET_COLUMN_ACTIVE: Color32 = rgba(94, 96, 92, 86);
    /// ET:Legacy active sort column / tab hover highlight.
    pub const ET_COLUMN_ACTIVE_HOVER: Color32 = rgba(124, 128, 122, 122);

    // Field-dossier palette for Limbo, loading and scoreboard panels.
    /// Brushed metallic olive-steel Limbo & loading-panel chassis (`#424b44`).
    pub const ET_LIMBO_CHASSIS: Color32 = Color32::from_rgb(0x42, 0x4b, 0x44);
    /// Recessed dark gunmetal sub-plate inside Limbo & loading chassis (`#2e3530`).
    pub const ET_LIMBO_PLATE: Color32 = Color32::from_rgb(0x2e, 0x35, 0x30);
    /// Top/left metallic steel bevel highlight (`#6c756e`).
    pub const ET_LIMBO_BEVEL_LIGHT: Color32 = Color32::from_rgb(0x6c, 0x75, 0x6e);
    /// Bottom/right metallic steel bevel shadow (`#1a1f1b`).
    pub const ET_LIMBO_BEVEL_DARK: Color32 = Color32::from_rgb(0x1a, 0x1f, 0x1b);
    /// Warm aged dossier parchment paper (`#b2a492`) used for objectives, nameplate, and load log.
    pub const ET_PARCHMENT_BG: Color32 = Color32::from_rgb(0xb2, 0xa4, 0x92);
    /// Dark typewriter ink on aged parchment paper (`#221f1a`).
    pub const ET_PARCHMENT_TEXT: Color32 = Color32::from_rgb(0x22, 0x1f, 0x1a);
    /// Secondary muted ink on aged parchment paper (`#4f483e`).
    pub const ET_PARCHMENT_MUTED: Color32 = Color32::from_rgb(0x4f, 0x48, 0x3e);
    /// Riveted dark slate-navy `CONNECTING...` header plate (`#1c232b`).
    pub const ET_LOAD_HEADER_BG: Color32 = Color32::from_rgb(0x1c, 0x23, 0x2b);
    /// Mechanical split-flap counter digit tile background (`#121513`).
    pub const ET_FLAP_BG: Color32 = Color32::from_rgb(0x12, 0x15, 0x13);
    /// Glowing red glass LED indicator lamp (active).
    pub const ET_LED_RED_ON: Color32 = Color32::from_rgb(0xdc, 0x34, 0x2c);
    /// Dim red glass LED indicator lamp (inactive).
    pub const ET_LED_RED_OFF: Color32 = Color32::from_rgb(0x48, 0x22, 0x20);
    /// Glowing green glass LED indicator lamp (auto spawn / active).
    pub const ET_LED_GREEN_ON: Color32 = Color32::from_rgb(0x4a, 0xc8, 0x54);
    /// Translucent olive top scoreboard banner (`#39423b`).
    pub const ET_SCOREBOARD_BANNER: Color32 = rgba(57, 66, 59, 218);
    /// Muted sage team header strip (`#545b56`) on the scoreboard.
    pub const ET_SCOREBOARD_TEAM_HDR: Color32 = rgba(84, 91, 86, 206);
    /// Muted olive-khaki highlight (`#5e5f45`) for the local player's scoreboard row.
    pub const ET_SCOREBOARD_SELF_ROW: Color32 = rgba(94, 95, 69, 186);
    /// Console bottom hairline separator (`10_console.png`).
    pub const ET_CONSOLE_DIVIDER: Color32 = Color32::from_rgb(0x9a, 0x9e, 0x98);
}

/// Converts a canonical Wolfenstein: Enemy Territory [`EtColor`] (`^0`–`^z`) to a Bevy [`Color`].
#[must_use]
pub const fn et_color_to_bevy(color: EtColor) -> Color {
    Color::srgb_u8(color.r, color.g, color.b)
}

/// Converts a canonical ET [`EtColor`] (`^0`–`^z`) to an [`egui::Color32`].
#[must_use]
pub const fn et_color_to_egui(color: EtColor) -> egui::Color32 {
    egui::Color32::from_rgb(color.r, color.g, color.b)
}

/// Square, non-expanding widget visuals with 1px border and text strokes.
const fn flat_widget(
    bg_fill: egui::Color32,
    weak_bg_fill: egui::Color32,
    border: egui::Color32,
    text: egui::Color32,
) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill,
        weak_bg_fill,
        bg_stroke: egui::Stroke {
            width: 1.0,
            color: border,
        },
        fg_stroke: egui::Stroke {
            width: 1.0,
            color: text,
        },
        corner_radius: egui::CornerRadius::ZERO,
        expansion: 0.0,
    }
}

/// Applies the authentic W:ET / ET:Legacy sharp-bordered neutral-glass & olive-slate theme to an
/// egui context (`ui/menumacros.h` monochrome steel buttons, sage-olive titlebars, dark hairlines).
pub fn apply_et_egui_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = egui_colors::BG_PANEL;
    visuals.panel_fill = egui_colors::BG_DARK;
    visuals.faint_bg_color = egui_colors::ET_ROW_ALT;
    visuals.extreme_bg_color = egui::Color32::from_rgba_premultiplied(12, 14, 12, 210);
    visuals.window_stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER);
    visuals.window_corner_radius = egui::CornerRadius::ZERO;
    visuals.menu_corner_radius = egui::CornerRadius::ZERO;
    visuals.override_text_color = None;
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);

    visuals.selection.bg_fill = egui::Color32::from_rgb(0x46, 0x52, 0x46);
    visuals.selection.stroke = egui::Stroke::new(1.0, egui_colors::ET_BORDER_HOVER);
    visuals.slider_trailing_fill = true;

    let w = &mut visuals.widgets;
    w.noninteractive = flat_widget(
        egui::Color32::from_rgb(0x20, 0x24, 0x21),
        egui::Color32::from_rgb(0x1b, 0x1f, 0x1c),
        egui_colors::ET_BORDER,
        egui_colors::ET_TEXT_BUTTON,
    );
    w.inactive = flat_widget(
        egui::Color32::from_rgb(0x32, 0x35, 0x33),
        egui_colors::ET_BUTTON_BG,
        egui_colors::ET_BUTTON_BORDER,
        egui_colors::ET_TEXT_BUTTON,
    );
    w.hovered = flat_widget(
        egui_colors::ET_BUTTON_HOVER,
        egui_colors::ET_BUTTON_HOVER,
        egui_colors::ET_BORDER_HOVER,
        egui_colors::ET_TEXT_HOVER,
    );
    w.active = flat_widget(
        egui_colors::ET_BUTTON_ACTIVE,
        egui_colors::ET_BUTTON_ACTIVE,
        egui_colors::ET_BORDER_HOVER,
        egui_colors::ET_TEXT_HOVER,
    );
    w.open = w.hovered;

    ctx.set_visuals(visuals);
    // Game menu labels should never become text-selectable/highlightable (which also lets
    // clickable table rows such as the server browser receive clicks directly on label text).
    ctx.all_styles_mut(|style| {
        style.interaction.selectable_labels = false;
    });
}

/// Square panel frame with a 1px border: the base of every ET menu / subwindow frame.
pub fn et_box_frame(
    fill: egui::Color32,
    border: egui::Color32,
    margin: egui::Margin,
) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, border))
        .inner_margin(margin)
}

/// Sharp-bordered translucent ET:Legacy front-end menu window frame (`WINDOW_FUI`).
pub fn et_menu_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_WINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(6),
    )
}

/// Sharp-bordered dark ET:Legacy in-game menu / overlay frame (`WINDOW_INGAME`).
pub fn et_ingame_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_WINDOW_INGAME_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(6),
    )
}

/// Sharp-bordered ET:Legacy `SUBWINDOW` container frame.
pub fn et_subwindow_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_SUBWINDOW_BG,
        egui_colors::ET_BORDER,
        egui::Margin::same(4),
    )
}

/// Brushed metallic olive-steel chassis frame matching original W:ET Limbo & Loading screens.
pub fn et_limbo_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_LIMBO_CHASSIS)
        .stroke(egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(8))
}

/// Recessed dark gunmetal sub-plate inside the Limbo / Loading metallic dossier chassis.
pub fn et_dossier_plate_frame() -> egui::Frame {
    et_box_frame(
        egui_colors::ET_LIMBO_PLATE,
        egui_colors::ET_LIMBO_BEVEL_DARK,
        egui::Margin::same(6),
    )
}

/// Warm aged dossier parchment container (`#b2a492`) with dark inset frame for Limbo objectives,
/// player nameplate, and connecting/loading status logs.
pub fn et_parchment_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(egui_colors::ET_PARCHMENT_BG)
        .stroke(egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(7, 5))
}

/// Paints a classic W:ET 3D metallic steel bevel (top/left highlight, bottom/right shadow) and
/// optional corner screw rivets inside `rect`.
pub fn paint_bevel_and_rivets(painter: &egui::Painter, rect: egui::Rect, rivets: bool) {
    let light = egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_LIGHT);
    let dark = egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_DARK);
    let r = rect.shrink(1.0);
    painter.line_segment([r.left_top(), r.right_top()], light);
    painter.line_segment([r.left_top(), r.left_bottom()], light);
    painter.line_segment([r.left_bottom(), r.right_bottom()], dark);
    painter.line_segment([r.right_top(), r.right_bottom()], dark);
    if rivets && r.width() > 32.0 && r.height() > 20.0 {
        let inset = 5.0;
        for pos in [
            egui::pos2(r.left() + inset, r.top() + inset),
            egui::pos2(r.right() - inset, r.top() + inset),
            egui::pos2(r.left() + inset, r.bottom() - inset),
            egui::pos2(r.right() - inset, r.bottom() - inset),
        ] {
            painter.circle_filled(pos, 2.3, egui_colors::ET_LIMBO_BEVEL_DARK);
            painter.circle_filled(
                pos - egui::vec2(0.5, 0.5),
                1.3,
                egui_colors::ET_LIMBO_BEVEL_LIGHT,
            );
        }
    }
}

/// Draws a mechanical W:ET Limbo split-flap counter (`MISSION TIME 30 00`, `REINFORCEMENTS 21`,
/// `XP 0000`) with individual black digit tiles and center horizontal split hairlines.
pub fn et_split_flap_counter(ui: &mut egui::Ui, label: &str, digits: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if !label.is_empty() {
            ui.label(
                egui::RichText::new(label)
                    .size(10.5)
                    .strong()
                    .color(egui_colors::ET_TEXT_HOVER),
            );
            ui.add_space(3.0);
        }
        for ch in digits.chars() {
            if ch == ' ' {
                ui.add_space(3.0);
                continue;
            }
            let (rect, _) = ui.allocate_exact_size(egui::vec2(13.0, 17.0), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_LIMBO_BEVEL_LIGHT),
                egui::StrokeKind::Inside,
            );
            let mid_y = rect.center().y;
            painter.line_segment(
                [
                    egui::pos2(rect.left() + 1.0, mid_y),
                    egui::pos2(rect.right() - 1.0, mid_y),
                ],
                egui::Stroke::new(1.0, egui::Color32::from_rgba_premultiplied(0, 0, 0, 140)),
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                ch.to_string(),
                egui::FontId::monospace(11.5),
                egui_colors::ET_TEXT_HOVER,
            );
        }
    });
}

/// Draws a recessed glass indicator LED lamp matching W:ET Limbo's red/green status bulbs.
pub fn et_led_lamp(ui: &mut egui::Ui, lit_color: egui::Color32, on: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(11.0, 11.0), egui::Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    painter.circle_filled(center, 5.2, egui_colors::ET_LIMBO_BEVEL_DARK);
    let fill = if on {
        lit_color
    } else {
        egui_colors::ET_LED_RED_OFF
    };
    painter.circle_filled(center, 3.8, fill);
    if on {
        painter.circle_filled(
            center - egui::vec2(1.1, 1.1),
            1.3,
            egui::Color32::from_rgba_unmultiplied(255, 240, 230, 190),
        );
    }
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

    let inner = rect.shrink2(egui::vec2(6.0, 2.0));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
    let title_resp = left_ui.add(
        egui::Label::new(
            egui::RichText::new(title)
                .size(15.0)
                .strong()
                .color(egui_colors::ET_TEXT_HEADER),
        )
        .truncate(),
    );

    let right_min_x = (title_resp.rect.right() + 8.0).min(inner.right());
    if right_min_x < inner.right() {
        let right_rect = egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
        right_content(&mut right_ui);
    }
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

    let inner = rect.shrink2(egui::vec2(5.0, 1.0));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
    let title_resp = left_ui.add(
        egui::Label::new(
            egui::RichText::new(title)
                .size(13.0)
                .strong()
                .color(egui_colors::ET_TEXT_HEADER),
        )
        .truncate(),
    );

    let right_min_x = (title_resp.rect.right() + 6.0).min(inner.right());
    if right_min_x < inner.right() {
        let right_rect = egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
        right_content(&mut right_ui);
    }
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
        let inner = rect.shrink2(egui::vec2(5.0, 1.0));
        let mut left_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        left_ui.set_clip_rect(inner.intersect(ui.clip_rect()));
        let title_resp = left_ui.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .size(11.5)
                    .strong()
                    .color(egui_colors::ET_TEXT_HEADER),
            )
            .truncate(),
        );

        let right_min_x = (title_resp.rect.right() + 8.0).min(inner.right());
        if right_min_x < inner.right() {
            let right_rect =
                egui::Rect::from_min_max(egui::pos2(right_min_x, inner.top()), inner.max);
            let mut right_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(right_rect)
                    .layout(egui::Layout::right_to_left(egui::Align::Center)),
            );
            right_ui.set_clip_rect(right_rect.intersect(ui.clip_rect()));
            header_right(&mut right_ui);
        }
        ui.add_space(4.0);
        ui.set_max_width(width);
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
    /// Standard W:ET / ET:Legacy rectangular button palette (`ui/menumacros.h` `BUTTON`):
    /// neutral translucent grey glass (`.3 .3 .3 .4` -> `.5 .5 .5 .4`), dark recessed border
    /// (`.1 .1 .1 .5`), and muted silver -> crisp white text (`.6` -> `.9`).
    pub const STANDARD: Self = Self {
        bg: egui_colors::ET_BUTTON_BG,
        bg_hover: egui_colors::ET_BUTTON_HOVER,
        bg_active: egui_colors::ET_BUTTON_ACTIVE,
        stroke: egui_colors::ET_BUTTON_BORDER,
        stroke_hover: egui_colors::ET_BORDER_HOVER,
        text: egui_colors::ET_TEXT_BUTTON,
        text_hover: egui_colors::ET_TEXT_HOVER,
    };

    /// Primary action button palette (`JOIN SERVER`, `OK`, `APPLY`): subtly brighter neutral steel
    /// matching W:ET's restrained monochrome look without breaking into bright green/gold.
    pub const PRIMARY: Self = Self {
        bg: egui_colors::ET_BUTTON_PRIMARY,
        bg_hover: egui_colors::ET_BUTTON_PRIMARY_HOVER,
        bg_active: egui_colors::ET_BUTTON_ACTIVE,
        stroke: egui_colors::ET_BORDER,
        stroke_hover: egui_colors::ET_BORDER_GOLD_HOVER,
        text: egui_colors::ET_TEXT_HOVER,
        text_hover: egui::Color32::WHITE,
    };

    /// Destructive / exit action button palette (`EXIT`, `DELETE`): authentic W:ET crimson glass.
    pub const DANGER: Self = Self {
        bg: egui_colors::ET_BUTTON_DANGER,
        bg_hover: egui_colors::ET_BUTTON_DANGER_HOVER,
        bg_active: egui_colors::ET_BUTTON_DANGER_ACTIVE,
        stroke: egui_colors::ET_BORDER_DANGER,
        stroke_hover: egui_colors::ACCENT_CRIMSON,
        text: egui::Color32::from_rgb(0xf0, 0xd0, 0xce),
        text_hover: egui::Color32::WHITE,
    };

    /// Resting / active tab or column header palette (`ui/playonline.menu` `grpTabs`).
    #[must_use]
    pub const fn tab(active: bool) -> Self {
        if active {
            Self {
                bg: egui_colors::ET_OLIVE_ACTIVE,
                bg_hover: egui_colors::ET_OLIVE_ACTIVE_HOVER,
                bg_active: egui_colors::ET_BUTTON_ACTIVE,
                stroke: egui_colors::ET_BORDER_HOVER,
                stroke_hover: egui_colors::ET_BORDER_GOLD_HOVER,
                text: egui_colors::ET_TEXT_HOVER,
                text_hover: egui::Color32::WHITE,
            }
        } else {
            Self {
                bg: egui_colors::ET_TAB_BG,
                bg_hover: egui_colors::ET_TAB_HOVER,
                bg_active: egui_colors::ET_BUTTON_ACTIVE,
                stroke: egui_colors::ET_BUTTON_BORDER,
                stroke_hover: egui_colors::ET_BORDER_HOVER,
                text: egui_colors::ET_TEXT_BUTTON,
                text_hover: egui_colors::ET_TEXT_HOVER,
            }
        }
    }
}

/// Renders an ET:Legacy framed rectangular button using stateful `egui` widget visuals and bold
/// typewriter monospace (`UI_FONT_COURBD_30` parity) so hover and pressed states highlight cleanly
/// without layout jitter.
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
        w.inactive = flat_widget(palette.bg, palette.bg, palette.stroke, palette.text);
        w.hovered = flat_widget(
            palette.bg_hover,
            palette.bg_hover,
            palette.stroke_hover,
            palette.text_hover,
        );
        w.active = flat_widget(
            palette.bg_active,
            palette.bg_active,
            palette.stroke_hover,
            palette.text_hover,
        );
        w.noninteractive = w.inactive;
    }

    let mut btn = egui::Button::new(
        egui::RichText::new(label)
            .monospace()
            .strong()
            .size(font_size),
    )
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
/// and muted sage-olive military fill.
pub fn et_progress_bar(
    ui: &mut egui::Ui,
    fraction: f32,
    height: f32,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    let response = ui
        .scope(|ui| {
            ui.visuals_mut().extreme_bg_color = egui_colors::ET_FLAP_BG;
            ui.add(
                egui::ProgressBar::new(fraction.clamp(0.0, 1.0))
                    .corner_radius(egui::CornerRadius::ZERO)
                    .desired_height(height)
                    .fill(egui::Color32::from_rgb(0x4e, 0x5d, 0x51))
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

/// Draws a destructive W:ET button (`EXIT`, `DELETE`) styled with muted crimson glass and wired
/// to `sound/menu/cancel.wav`.
pub fn et_danger_button(ui: &mut egui::Ui, label: &str, size: egui::Vec2) -> egui::Response {
    let response = et_styled_button(ui, label, 12.5, size, EtButtonPalette::DANGER, None);
    wire_ui_button_audio(ui, &response, UiAudioCue::Cancel);
    response
}

/// Draws a full-viewport translucent W:ET backdrop scrim behind centered modals so dialogs have
/// crisp visual separation and pointer events do not leak into controls underneath.
pub fn et_modal_scrim(ctx: &egui::Context, id: impl std::hash::Hash + std::fmt::Debug) {
    let screen_rect = ctx.content_rect();
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Middle)
        .fixed_pos(screen_rect.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen_rect.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_MODAL_SCRIM);
        });
}

/// Draws a subtle horizontal hairline divider separating menu button groups.
pub fn et_menu_divider(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let width = ui.available_width().max(24.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_DIVIDER);
    ui.add_space(4.0);
}

/// Draws a compact uppercase W:ET group label inside stacked menus.
pub fn et_section_label(ui: &mut egui::Ui, label: &str) {
    ui.add_space(3.0);
    ui.label(
        egui::RichText::new(label)
            .monospace()
            .size(9.5)
            .strong()
            .color(egui_colors::TEXT_MUTED),
    );
    ui.add_space(1.0);
}

/// Draws a compact W:ET inline toggle chip (used for quick filters in the Server Browser).
pub fn et_filter_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let dot_size = 7.0;
    let pad_x = 8.0;
    let gap = 6.0;
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(11.5),
        egui::Color32::PLACEHOLDER,
    );
    let desired = egui::vec2(
        pad_x * 2.0 + dot_size + gap + galley.size().x,
        23.0_f32.max(galley.size().y + 6.0),
    );
    let (rect, response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        let fill = if active {
            if hovered {
                egui_colors::ET_OLIVE_ACTIVE_HOVER
            } else {
                egui_colors::ET_OLIVE_ACTIVE
            }
        } else if hovered {
            egui_colors::ET_TAB_HOVER
        } else {
            egui_colors::ET_TAB_BG
        };
        let stroke = if active || hovered {
            egui_colors::ET_BORDER_HOVER
        } else {
            egui_colors::ET_BORDER
        };
        let painter = ui.painter();
        painter.rect_filled(rect, egui::CornerRadius::ZERO, fill);
        painter.rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let dot_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + pad_x, rect.center().y - dot_size * 0.5),
            egui::vec2(dot_size, dot_size),
        );
        let dot_fill = if active {
            egui_colors::ACCENT_COMPATIBLE
        } else {
            egui::Color32::TRANSPARENT
        };
        painter.rect_filled(dot_rect, egui::CornerRadius::ZERO, dot_fill);
        painter.rect_stroke(
            dot_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(
                1.0,
                if active {
                    egui_colors::ET_TEXT_HOVER
                } else {
                    egui_colors::ET_BORDER
                },
            ),
            egui::StrokeKind::Inside,
        );
        let text_color = if active || hovered {
            egui_colors::ET_TEXT_HOVER
        } else {
            egui_colors::ET_TEXT_BUTTON
        };
        let text_pos = egui::pos2(
            dot_rect.right() + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        painter.galley(text_pos, galley, text_color);
    }
    wire_ui_button_audio(ui, &response, UiAudioCue::Select);
    response
}

/// Draws a horizontal W:ET segmented selector (`OFF | LOW | HIGH | ULTRA`) returning `true` when
/// `value` changes.
pub fn et_segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[(&str, T)],
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for &(label, opt) in options {
            let active = *value == opt;
            let resp = et_styled_button(
                ui,
                label,
                11.0,
                egui::vec2(54.0, 22.0),
                EtButtonPalette::tab(active),
                None,
            );
            if active {
                let r = resp.rect;
                ui.painter().line_segment(
                    [
                        egui::pos2(r.left() + 1.0, r.bottom() - 1.5),
                        egui::pos2(r.right() - 1.0, r.bottom() - 1.5),
                    ],
                    egui::Stroke::new(2.0, egui_colors::ET_TEXT_HOVER),
                );
            }
            wire_ui_button_audio(ui, &resp, UiAudioCue::Select);
            if resp.clicked() && !active {
                *value = opt;
                changed = true;
            }
        }
    });
    changed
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

/// Darkens bright Quake text colours (`^3` yellow, `^2` green, `^5` cyan, ...) while keeping
/// their hue so colour-coded names stay legible as ink on the light parchment (`#b2a492`) paper.
#[must_use]
pub fn legible_parchment_color(color: egui::Color32) -> egui::Color32 {
    const MAX_LUMA: u32 = 88;
    let [r, g, b, a] = color.to_array();
    let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    if luma <= MAX_LUMA {
        return color;
    }
    let scale = |ch: u8| (u32::from(ch) * MAX_LUMA / luma) as u8;
    egui::Color32::from_rgba_unmultiplied(scale(r), scale(g), scale(b), a)
}

/// Builds an [`egui::text::LayoutJob`] rendering Quake / W:ET `^0`–`^z` colored spans cleanly.
#[must_use]
pub fn quake_colored_layout_job(
    text: &str,
    font_id: egui::FontId,
    default_color: egui::Color32,
) -> egui::text::LayoutJob {
    quake_colored_layout_job_with(text, font_id, default_color, legible_dark_panel_color)
}

/// [`quake_colored_layout_job`] for light parchment backgrounds: `^7` white renders in
/// `default_color` ink and bright codes are darkened via [`legible_parchment_color`].
#[must_use]
pub fn quake_colored_parchment_job(
    text: &str,
    font_id: egui::FontId,
    default_color: egui::Color32,
) -> egui::text::LayoutJob {
    quake_colored_layout_job_with(text, font_id, default_color, legible_parchment_color)
}

fn quake_colored_layout_job_with(
    text: &str,
    font_id: egui::FontId,
    default_color: egui::Color32,
    legible: fn(egui::Color32) -> egui::Color32,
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
            legible(et_color_to_egui(span.color))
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

/// Updates existing Quake-colored `bevy_ui` text lines and spans in place, returning `false`
/// when the line or span structure changed so the caller can fall back to despawn + respawn.
#[allow(clippy::type_complexity)]
pub(super) fn try_update_quake_lines_in_place<F: bevy::ecs::query::QueryFilter>(
    root: Entity,
    text: &str,
    alpha: f32,
    children_q: &Query<&Children>,
    mut line_styles_q: Option<&mut Query<(&mut TextColor, &mut TextShadow), Without<TextSpan>>>,
    spans_q: &mut Query<(&mut TextSpan, &mut TextColor), F>,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let Ok(line_children) = children_q.get(root) else {
        return false;
    };
    let line_entities: &[Entity] = line_children;
    if text.split('\n').count() != line_entities.len() {
        return false;
    }
    let a = alpha.clamp(0.0, 1.0);
    let line_color = TEXT_PARCHMENT.with_alpha(a);
    let shadow_color = Color::srgba(0.0, 0.0, 0.0, 0.8 * a);
    // Single pass: each line's colour spans are parsed once. On a structure mismatch the caller
    // respawns every line, so spans already updated here are simply replaced.
    for (line, &line_ent) in text.split('\n').zip(line_entities) {
        let Ok(span_children) = children_q.get(line_ent) else {
            return false;
        };
        let span_entities: &[Entity] = span_children;
        let parsed = parse_color_spans(line);
        if span_entities.len() != parsed.len()
            || line_styles_q
                .as_deref()
                .is_some_and(|q| !q.contains(line_ent))
            || !span_entities.iter().all(|e| spans_q.contains(*e))
        {
            return false;
        }
        if let Some(styles) = line_styles_q.as_deref_mut()
            && let Ok((mut root_color, mut shadow)) = styles.get_mut(line_ent)
        {
            if root_color.0 != line_color {
                root_color.0 = line_color;
            }
            if shadow.color != shadow_color {
                shadow.color = shadow_color;
            }
        }
        for (&span_ent, span) in span_entities.iter().zip(parsed) {
            if let Ok((mut text_span, mut text_color)) = spans_q.get_mut(span_ent) {
                if text_span.0 != span.text {
                    text_span.0 = span.text;
                }
                let base = if span.color == EtColor::WHITE {
                    TEXT_PARCHMENT
                } else {
                    et_color_to_bevy(span.color)
                };
                let color = if a < 1.0 {
                    base.with_alpha(base.alpha() * a)
                } else {
                    base
                };
                if text_color.0 != color {
                    text_color.0 = color;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;
