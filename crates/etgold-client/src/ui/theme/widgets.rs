//! ET:Legacy interactive egui widgets: buttons, UI audio wiring, split-flap counters, LED lamps,
//! progress bars, filter chips, segmented selectors, and tabs.

use bevy_egui::egui;

use crate::audio::{UiAudioCue, queue_egui_ui_audio};

use super::{egui_colors, flat_widget};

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
