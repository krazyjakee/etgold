//! Shared compact icon-oriented input hints.
//!
//! Replaces verbose prose prompts (`"Press MOUSE1 to follow next player"`) with crisp
//! visual mouse-button icons (`LMB` / `RMB` / `MMB` / wheel), sharp W:ET-styled keycap badges,
//! and concise 1–3 word action labels across all egui HUDs and overlays.

use bevy_egui::egui;

use crate::i18n::tr_shared;
use crate::ui::theme::egui_colors;

/// Mouse button highlighted inside a painted mouse silhouette icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButtonIcon {
    /// Left mouse button (`MOUSE1`).
    Left,
    /// Right mouse button (`MOUSE2`).
    Right,
    /// Middle mouse button (`MOUSE3`).
    Middle,
    /// Scroll wheel up (`MWHEELUP`).
    WheelUp,
    /// Scroll wheel down (`MWHEELDOWN`).
    WheelDown,
}

/// Visual glyph for an input binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputGlyph {
    /// Painted mouse silhouette highlighting a specific button / scroll direction.
    Mouse(MouseButtonIcon),
    /// Tactical keycap badge (e.g. `L`, `TAB`, `ESC`, `SPACE`, `F1`).
    Keycap(String),
}

impl InputGlyph {
    /// Parses a Quake / W:ET key name (such as `MOUSE1`, `SPACE`, `ESCAPE`, `(mvactivate)`)
    /// into a compact visual [`InputGlyph`].
    #[must_use]
    pub fn parse(binding: &str) -> Self {
        let trimmed = binding.trim().trim_matches('\'').trim_matches('"');
        let upper = trimmed.to_ascii_uppercase();
        match upper.as_str() {
            "MOUSE1" | "LMB" => Self::Mouse(MouseButtonIcon::Left),
            "MOUSE2" | "RMB" => Self::Mouse(MouseButtonIcon::Right),
            "MOUSE3" | "MMB" => Self::Mouse(MouseButtonIcon::Middle),
            "MWHEELUP" => Self::Mouse(MouseButtonIcon::WheelUp),
            "MWHEELDOWN" => Self::Mouse(MouseButtonIcon::WheelDown),
            "ESCAPE" => Self::Keycap("ESC".to_owned()),
            "KP_ENTER" => Self::Keycap("NUM ⏎".to_owned()),
            "ENTER" | "RETURN" => Self::Keycap("ENTER".to_owned()),
            "LEFTARROW" | "ARROWLEFT" => Self::Keycap("←".to_owned()),
            "RIGHTARROW" | "ARROWRIGHT" => Self::Keycap("→".to_owned()),
            "UPARROW" | "ARROWUP" => Self::Keycap("↑".to_owned()),
            "DOWNARROW" | "ARROWDOWN" => Self::Keycap("↓".to_owned()),
            "BACKSPACE" => Self::Keycap("BKSP".to_owned()),
            "CTRL" | "LCTRL" | "RCTRL" => Self::Keycap("CTRL".to_owned()),
            "SHIFT" | "LSHIFT" | "RSHIFT" => Self::Keycap("SHIFT".to_owned()),
            "ALT" | "LALT" | "RALT" => Self::Keycap("ALT".to_owned()),
            "" => Self::Keycap("?".to_owned()),
            _ if trimmed.starts_with('(') && trimmed.ends_with(')') => {
                Self::Keycap("UNBOUND".to_owned())
            }
            _ => Self::Keycap(upper),
        }
    }
}

/// Paints a crisp vector mouse icon highlighting `button` inside `rect`.
pub fn paint_mouse_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    button: MouseButtonIcon,
    highlight: egui::Color32,
) {
    let body_fill = egui::Color32::from_rgb(0x1e, 0x24, 0x1d);
    let outline = egui::Stroke::new(1.1, egui_colors::TEXT_PARCHMENT);
    let radius = (rect.width() * 0.42).max(2.0);
    let rounding = egui::CornerRadius::same(radius.round() as u8);

    // Outer mouse silhouette.
    painter.rect_filled(rect, rounding, body_fill);

    let split_y = rect.top() + rect.height() * 0.46;
    let mid_x = rect.center().x;

    // Highlight active LMB or RMB upper quadrant.
    let top_r = egui::CornerRadius {
        nw: rounding.nw,
        ne: 0,
        sw: 0,
        se: 0,
    };
    let top_r_right = egui::CornerRadius {
        nw: 0,
        ne: rounding.ne,
        sw: 0,
        se: 0,
    };
    match button {
        MouseButtonIcon::Left => {
            let lmb = egui::Rect::from_min_max(rect.left_top(), egui::pos2(mid_x, split_y));
            painter.rect_filled(lmb.shrink(1.0), top_r, highlight);
        }
        MouseButtonIcon::Right => {
            let rmb = egui::Rect::from_min_max(
                egui::pos2(mid_x, rect.top()),
                egui::pos2(rect.right(), split_y),
            );
            painter.rect_filled(rmb.shrink(1.0), top_r_right, highlight);
        }
        MouseButtonIcon::Middle | MouseButtonIcon::WheelUp | MouseButtonIcon::WheelDown => {}
    }

    // Button divider lines.
    painter.line_segment(
        [
            egui::pos2(rect.left() + 1.0, split_y),
            egui::pos2(rect.right() - 1.0, split_y),
        ],
        egui::Stroke::new(0.9, egui_colors::ET_BORDER),
    );
    painter.line_segment(
        [
            egui::pos2(mid_x, rect.top() + 1.0),
            egui::pos2(mid_x, split_y),
        ],
        egui::Stroke::new(0.9, egui_colors::ET_BORDER),
    );

    // Center scroll wheel pill.
    let wheel_w = (rect.width() * 0.26).max(2.5);
    let wheel_h = (rect.height() * 0.28).max(3.5);
    let wheel_rect = egui::Rect::from_center_size(
        egui::pos2(mid_x, rect.top() + rect.height() * 0.28),
        egui::vec2(wheel_w, wheel_h),
    );
    let wheel_fill = match button {
        MouseButtonIcon::Middle | MouseButtonIcon::WheelUp | MouseButtonIcon::WheelDown => {
            highlight
        }
        _ => egui_colors::BG_DARK,
    };
    painter.rect_filled(wheel_rect, egui::CornerRadius::same(1), wheel_fill);
    painter.rect_stroke(
        wheel_rect,
        egui::CornerRadius::same(1),
        egui::Stroke::new(0.8, egui_colors::TEXT_PARCHMENT),
        egui::StrokeKind::Inside,
    );

    // Outer mouse border on top so highlighted quadrants clip neatly inside.
    painter.rect_stroke(rect, rounding, outline, egui::StrokeKind::Inside);
}

/// Renders a single keycap badge or mouse button icon.
pub fn render_glyph(ui: &mut egui::Ui, glyph: &InputGlyph, font_size: f32) {
    match glyph {
        InputGlyph::Mouse(btn) => {
            let h = (font_size * 1.25).clamp(13.0, 22.0);
            let w = (h * 0.72).max(10.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
            paint_mouse_icon(ui.painter(), rect, *btn, egui_colors::ACCENT_GOLD);
        }
        InputGlyph::Keycap(label) => {
            let key_font = egui::FontId::monospace((font_size * 0.85).max(9.0));
            let display = if label == "UNBOUND" {
                tr_shared("UNBOUND").to_string()
            } else {
                label.clone()
            };
            let galley =
                ui.painter()
                    .layout_no_wrap(display, key_font, egui_colors::ACCENT_GOLD);
            let pad_x = (font_size * 0.36).max(3.5);
            let h = (font_size * 1.22).clamp(13.0, 22.0);
            let w = (galley.size().x + pad_x * 2.0).max(h);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(
                rect,
                egui::CornerRadius::same(2),
                egui::Color32::from_rgb(0x23, 0x2a, 0x22),
            );
            painter.rect_stroke(
                rect,
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD.gamma_multiply(0.75)),
                egui::StrokeKind::Inside,
            );
            let text_pos = rect.center() - galley.size() * 0.5;
            painter.galley(text_pos, galley, egui_colors::ACCENT_GOLD);
        }
    }
}

/// Renders one compact `[icon/key] Label` input hint inline as a single non-wrapping item,
/// so it aligns cleanly inside horizontal strips, vertical stacks, and `vertical_centered`
/// layouts.
pub fn render_input_hint(ui: &mut egui::Ui, binding: &str, label: &str, font_size: f32) {
    let glyph = InputGlyph::parse(binding);
    let label_galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(font_size),
        egui_colors::TEXT_PARCHMENT,
    );
    let spacing = 5.0;
    match glyph {
        InputGlyph::Mouse(btn) => {
            let gh = (font_size * 1.25).clamp(13.0, 22.0);
            let gw = (gh * 0.72).max(10.0);
            let total = egui::vec2(
                gw + spacing + label_galley.size().x,
                gh.max(label_galley.size().y),
            );
            let (rect, _) = ui.allocate_exact_size(total, egui::Sense::hover());
            let painter = ui.painter();
            let glyph_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), rect.center().y - gh * 0.5),
                egui::vec2(gw, gh),
            );
            paint_mouse_icon(painter, glyph_rect, btn, egui_colors::ACCENT_GOLD);
            let label_pos = egui::pos2(
                glyph_rect.right() + spacing,
                rect.center().y - label_galley.size().y * 0.5,
            );
            painter.galley(label_pos, label_galley, egui_colors::TEXT_PARCHMENT);
        }
        InputGlyph::Keycap(key_label) => {
            let key_font = egui::FontId::monospace((font_size * 0.85).max(9.0));
            let display = if key_label == "UNBOUND" {
                tr_shared("UNBOUND").to_string()
            } else {
                key_label
            };
            let key_galley =
                ui.painter()
                    .layout_no_wrap(display, key_font, egui_colors::ACCENT_GOLD);
            let pad_x = (font_size * 0.36).max(3.5);
            let gh = (font_size * 1.22).clamp(13.0, 22.0);
            let gw = (key_galley.size().x + pad_x * 2.0).max(gh);
            let total = egui::vec2(
                gw + spacing + label_galley.size().x,
                gh.max(label_galley.size().y),
            );
            let (rect, _) = ui.allocate_exact_size(total, egui::Sense::hover());
            let painter = ui.painter();
            let glyph_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left(), rect.center().y - gh * 0.5),
                egui::vec2(gw, gh),
            );
            painter.rect_filled(
                glyph_rect,
                egui::CornerRadius::same(2),
                egui::Color32::from_rgb(0x23, 0x2a, 0x22),
            );
            painter.rect_stroke(
                glyph_rect,
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD.gamma_multiply(0.75)),
                egui::StrokeKind::Inside,
            );
            let key_pos = glyph_rect.center() - key_galley.size() * 0.5;
            painter.galley(key_pos, key_galley, egui_colors::ACCENT_GOLD);
            let label_pos = egui::pos2(
                glyph_rect.right() + spacing,
                rect.center().y - label_galley.size().y * 0.5,
            );
            painter.galley(label_pos, label_galley, egui_colors::TEXT_PARCHMENT);
        }
    }
}

/// Renders a horizontal row of compact `[icon/key] Label` hints with consistent spacing.
pub fn render_input_hint_row(ui: &mut egui::Ui, hints: &[(&str, &str)], font_size: f32) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        for (binding, label) in hints {
            let glyph = InputGlyph::parse(binding);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                render_glyph(ui, &glyph, font_size);
                ui.label(
                    egui::RichText::new(*label)
                        .size(font_size)
                        .color(egui_colors::TEXT_MUTED),
                );
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mouse_and_keycap_bindings() {
        assert_eq!(
            InputGlyph::parse("MOUSE1"),
            InputGlyph::Mouse(MouseButtonIcon::Left)
        );
        assert_eq!(
            InputGlyph::parse("mouse2"),
            InputGlyph::Mouse(MouseButtonIcon::Right)
        );
        assert_eq!(
            InputGlyph::parse("MOUSE3"),
            InputGlyph::Mouse(MouseButtonIcon::Middle)
        );
        assert_eq!(
            InputGlyph::parse("ESCAPE"),
            InputGlyph::Keycap("ESC".to_owned())
        );
        assert_eq!(InputGlyph::parse("l"), InputGlyph::Keycap("L".to_owned()));
        assert_eq!(
            InputGlyph::parse("(mvactivate)"),
            InputGlyph::Keycap("UNBOUND".to_owned())
        );
    }
}
