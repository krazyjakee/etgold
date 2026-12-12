//! Radial quick-message wheel painting (sectors, hub, keycaps).

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};

use crate::ui::state::{CvarStore, HudViewModel};
use crate::ui::theme::egui_colors;

use super::{QuickMessageMenu, WHEEL_HUB_RATIO, WHEEL_POINTER_RANGE, wheel_hover};

/// Unit vector for a wheel angle (0 is up, growing clockwise; screen space, `+y` down).
fn wheel_dir(angle: f32) -> egui::Vec2 {
    egui::vec2(angle.sin(), -angle.cos())
}

/// Points along the arc of radius `radius` from angle `from` to `to`.
fn arc_points(center: egui::Pos2, radius: f32, from: f32, to: f32) -> Vec<egui::Pos2> {
    let steps = (((to - from).abs() / 0.05).ceil() as usize).clamp(2, 96);
    (0..=steps)
        .map(|k| {
            let t = k as f32 / steps as f32;
            center + wheel_dir(from + (to - from) * t) * radius
        })
        .collect()
}

/// Paints the ring segment between `inner` / `outer` radii and `from` / `to` angles.
fn paint_ring_segment(
    painter: &egui::Painter,
    center: egui::Pos2,
    (inner, outer): (f32, f32),
    (from, to): (f32, f32),
    fill: egui::Color32,
    stroke: egui::Stroke,
) {
    let inner_arc = arc_points(center, inner, from, to);
    let outer_arc = arc_points(center, outer, from, to);
    let mut mesh = egui::Mesh::default();
    for (a, b) in inner_arc.iter().zip(&outer_arc) {
        mesh.colored_vertex(*a, fill);
        mesh.colored_vertex(*b, fill);
    }
    for k in 0..inner_arc.len().saturating_sub(1) as u32 {
        let i = k * 2;
        mesh.add_triangle(i, i + 1, i + 3);
        mesh.add_triangle(i, i + 3, i + 2);
    }
    painter.add(egui::Shape::mesh(mesh));
    if stroke.width > 0.0 {
        let mut outline = outer_arc;
        outline.extend(inner_arc.into_iter().rev());
        painter.add(egui::Shape::closed_line(outline, stroke));
    }
}

/// Paints `text` word-wrapped to `wrap_width` and centred on `pos`.
fn paint_centered_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    wrap_width: f32,
) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, wrap_width);
    job.halign = egui::Align::Center;
    job.wrap.max_rows = 3;
    let galley = painter.layout_job(job);
    painter.galley(
        egui::pos2(pos.x, pos.y - galley.size().y * 0.5),
        galley,
        color,
    );
}

/// Paints a sector's hotkey as a keyboard keycap with a `cap`-sized face centred on `pos`, so
/// it reads as the key to press rather than as part of the label.
fn paint_keycap(
    painter: &egui::Painter,
    pos: egui::Pos2,
    key: &str,
    font: &egui::FontId,
    cap: f32,
    enabled: bool,
) {
    let (face, edge, text) = if enabled {
        (
            egui_colors::ET_LIMBO_CHASSIS,
            egui_colors::ET_LIMBO_BEVEL_LIGHT,
            egui_colors::ET_TEXT_HOVER,
        )
    } else {
        (
            egui_colors::ET_LIMBO_PLATE,
            egui_colors::BORDER_GUNMETAL,
            egui_colors::TEXT_MUTED,
        )
    };
    let corner = egui::CornerRadius::same((cap * 0.18).clamp(1.0, 6.0) as u8);
    let rect = egui::Rect::from_center_size(pos, egui::vec2(cap, cap));
    // The key's skirt shows below its face.
    painter.rect_filled(
        rect.translate(egui::vec2(0.0, cap * 0.12)),
        corner,
        egui_colors::ET_LIMBO_BEVEL_DARK,
    );
    painter.rect(
        rect,
        corner,
        face,
        egui::Stroke::new(1.0, edge),
        egui::StrokeKind::Inside,
    );
    let glyph: String = key.to_ascii_uppercase().chars().take(2).collect();
    let galley = painter.layout_no_wrap(glyph, font.clone(), text);
    painter.galley(rect.center() - galley.size() * 0.5, galley, text);
}

/// Draws the open menu as a wheel in the centre of the screen: one ring of sectors (hotkey
/// keycap by the hub, label beyond it, a gold rim on sectors opening another ring), the hub
/// with the current category and the back hint, and the wheel pointer.
pub(super) fn render_quick_message_menu(
    mut contexts: EguiContexts,
    qm: Res<QuickMessageMenu>,
    hints: crate::ui::controller_nav::PadHints,
    cvars: Option<Res<CvarStore>>,
    hud: Option<Res<HudViewModel>>,
) {
    if qm.current().is_none() {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let content = ctx.content_rect();
    let hud_scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_hudScale"))
        .filter(|s| s.is_finite() && *s > 0.0 && (*s - 1.0).abs() > f32::EPSILON)
        .or_else(|| {
            hud.as_deref()
                .map(|h| h.hud_scale)
                .filter(|s| s.is_finite() && *s > 0.0)
        })
        .unwrap_or(1.0);
    let side = content.width().min(content.height());
    if !side.is_finite() || side <= 0.0 {
        return;
    }
    let outer = (side * 0.27 * hud_scale.clamp(0.6, 1.6)).min(side * 0.47);
    let inner = outer * WHEEL_HUB_RATIO;
    let band = outer - inner;
    let center = content.center();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("etgold_quick_message_wheel"),
    ));

    let sectors = qm.sectors();
    let hovered = wheel_hover(qm.pointer, sectors.len()).filter(|&i| sectors[i].enabled);
    let count = sectors.len().max(1) as f32;
    let step = std::f32::consts::TAU / count;
    // A constant ~3 px gap between neighbours, measured mid-band.
    let gap = if sectors.len() > 1 {
        (1.5 / (inner + band * 0.5)).min(step * 0.2)
    } else {
        0.0
    };
    let crowded = if sectors.len() > 10 { 0.9 } else { 1.0 };
    let label_font = egui::FontId::proportional((outer * 0.052 * crowded).clamp(10.0, 24.0));
    let cap = (outer * 0.075).clamp(14.0, 30.0);
    let key_font = egui::FontId::monospace(cap * 0.64);
    let border = egui::Stroke::new(1.0, egui_colors::ET_BORDER);

    for (i, sector) in sectors.iter().enumerate() {
        let mid = i as f32 * step;
        let span = (mid - step * 0.5 + gap, mid + step * 0.5 - gap);
        let hot = hovered == Some(i);
        let (fill, stroke, text) = if hot {
            (
                egui_colors::ET_HEADER_OLIVE,
                egui::Stroke::new(1.5, egui_colors::ACCENT_GOLD),
                egui_colors::ET_TEXT_HOVER,
            )
        } else if sector.enabled {
            (
                egui_colors::ET_WINDOW_INGAME_BG,
                border,
                egui_colors::TEXT_PARCHMENT,
            )
        } else {
            (egui_colors::ET_ROW_DARK, border, egui_colors::TEXT_MUTED)
        };
        paint_ring_segment(&painter, center, (inner, outer), span, fill, stroke);
        if sector.submenu {
            let rim = if sector.enabled {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::TEXT_MUTED
            };
            paint_ring_segment(
                &painter,
                center,
                (outer - (band * 0.03).max(2.0), outer),
                span,
                rim.gamma_multiply(if hot { 1.0 } else { 0.55 }),
                egui::Stroke::NONE,
            );
        }

        // The hotkey keycap hugs the hub; the label takes the rest of the band.
        let dir = wheel_dir(mid);
        let keys_inner = inner + band * 0.06;
        let keys_depth = if sector.key.is_empty() {
            0.0
        } else {
            cap * 1.12
        };
        if !sector.key.is_empty() {
            paint_keycap(
                &painter,
                center + dir * (keys_inner + keys_depth * 0.5),
                &sector.key,
                &key_font,
                cap,
                sector.enabled,
            );
        }

        // Horizontal text in a wedge: side sectors have the band's remaining width to spend,
        // top and bottom sectors only their arc.
        let label_inner = keys_inner + keys_depth;
        let label_radius = (label_inner + outer) * 0.5;
        let room = (outer - label_inner - band * 0.1).max(0.0);
        let arc = if sectors.len() > 1 {
            step * label_radius
        } else {
            band * 1.6
        };
        let wrap = (room * dir.x.abs() + arc.min(band * 1.6) * 0.8 * dir.y.abs())
            .clamp(band * 0.35, band * 1.3);
        paint_centered_text(
            &painter,
            center + dir * label_radius,
            &sector.label,
            label_font.clone(),
            text,
            wrap,
        );
    }

    // Hub: where the ring came from, and how to leave it.
    painter.circle(
        center,
        (inner - 3.0).max(1.0),
        egui_colors::ET_WINDOW_INGAME_BG,
        border,
    );
    let default_title = if qm.open.as_deref() == Some(crate::ui::fireteam::FT_ADMIN_MENU) {
        "Fireteam"
    } else {
        "Message"
    };
    let title = qm.title.as_deref().unwrap_or(default_title).to_uppercase();
    let pad_hint;
    let hint: &str = if let Some(style) = hints.style() {
        use crate::input::PadKey;
        pad_hint = format!(
            "{} SELECT / {} BACK",
            style.short_label(PadKey::A),
            style.short_label(PadKey::B)
        );
        &pad_hint
    } else if qm.steps > 0 {
        "RIGHT CLICK: BACK"
    } else {
        "RIGHT CLICK: CLOSE"
    };
    paint_centered_text(
        &painter,
        center - egui::vec2(0.0, inner * 0.14),
        &title,
        egui::FontId::proportional((outer * 0.056).clamp(10.0, 26.0)),
        egui_colors::ET_TEXT_HEADER,
        inner * 1.5,
    );
    paint_centered_text(
        &painter,
        center + egui::vec2(0.0, inner * 0.46),
        hint,
        egui::FontId::proportional((outer * 0.036).clamp(8.0, 16.0)),
        egui_colors::TEXT_MUTED,
        inner * 1.5,
    );

    // Wheel pointer (the view is frozen while the wheel is up).
    if qm.pointer.length_squared() > 1.0 {
        let offset = qm.pointer.clamp_length_max(WHEEL_POINTER_RANGE) / WHEEL_POINTER_RANGE;
        let pos = center + egui::vec2(offset.x, offset.y) * outer;
        painter.circle(
            pos,
            (outer * 0.014).clamp(3.0, 7.0),
            egui_colors::ET_TEXT_HOVER,
            egui::Stroke::new(1.5, egui_colors::ET_LIMBO_BEVEL_DARK),
        );
    }
}
