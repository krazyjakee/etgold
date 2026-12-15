//! Authentic Wolfenstein: Enemy Territory tactical color palette and Quake color converters.

mod frames;
mod quake_text;
#[cfg(test)]
mod tests;
mod widgets;

use bevy::prelude::Color;
use bevy_egui::egui;
use etgold_cvar::EtColor;

pub use frames::{
    et_box_frame, et_compact_titlebar, et_dossier_plate_frame, et_ingame_frame, et_limbo_frame,
    et_menu_divider, et_menu_frame, et_modal_scrim, et_parchment_frame, et_section_label,
    et_subwindow, et_subwindow_frame, et_subwindow_with_header, et_titlebar,
    paint_bevel_and_rivets, paint_et_titlebar_bg,
};
pub(super) use quake_text::try_update_quake_lines_in_place;
pub use quake_text::{
    label_quake_colored, legible_dark_panel_color, legible_parchment_color,
    monospace_quake_colored, quake_colored_layout_job, quake_colored_parchment_job,
};
pub use widgets::{
    EtButtonPalette, classify_button_click_cue, et_button, et_cancel_button, et_close_x_button,
    et_danger_button, et_filter_chip, et_led_lamp, et_primary_button, et_progress_bar,
    et_segmented_control, et_split_flap_counter, et_styled_button, et_tab_button,
    wire_ui_button_audio,
};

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
/// Live HQ call on the minimap.
pub const ACCENT_RADIO: Color = Color::srgb_u8(0x55, 0xf5, 0xff);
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
    /// Live HQ call on the expanded map.
    pub const ACCENT_RADIO: Color32 = Color32::from_rgb(0x55, 0xf5, 0xff);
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

/// Largest `radius_factor` returned by [`objective_pulse_ring`].
pub const PULSE_RING_MAX: f32 = 0.58 + 1.05;

/// Expanding radar-ring sample `(radius_factor, alpha)` for highlighted map/compass objectives.
#[must_use]
pub fn objective_pulse_ring(now_secs: f64, urgent: bool) -> (f32, f32) {
    let freq = if urgent { 0.85 } else { 0.45 };
    let t = if now_secs.is_finite() {
        now_secs.max(0.0)
    } else {
        0.0
    };
    let phase = (t * freq).fract() as f32;
    let ease = 1.0 - (1.0 - phase).powi(2);
    let radius_factor = 0.58 + ease * 1.05;
    let max_alpha = if urgent { 0.65 } else { 0.50 };
    let alpha = (1.0 - phase).powi(2) * max_alpha;
    (radius_factor, alpha)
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
pub(super) const fn flat_widget(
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
