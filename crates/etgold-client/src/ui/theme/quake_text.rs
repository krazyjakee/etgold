//! Quake / W:ET `^0`–`^z` colour-coded text layout for egui and in-place `bevy_ui` span updates.

use bevy::prelude::{
    Alpha, Children, Color, Entity, Query, TextColor, TextShadow, TextSpan, Without,
};
use bevy_egui::egui;
use etgold_cvar::{EtColor, parse_color_spans};

use super::{TEXT_PARCHMENT, egui_colors, et_color_to_bevy, et_color_to_egui};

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
pub(in crate::ui) fn try_update_quake_lines_in_place<F: bevy::ecs::query::QueryFilter>(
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
