//! egui map painter shared by the compass, the expanded automap and the limbo command map.

mod icons;
mod limbo;
mod territory;
#[cfg(test)]
mod tests;
mod textures;

#[cfg(test)]
pub(super) use self::icons::objective_pulse_ring;
pub use self::icons::{
    MapPaintOptions, objective_breathe_alpha, paint_map_icons, priority_accent_color,
};
pub use self::limbo::{
    LimboMapClick, LimboMapFeedback, LimboRecentClick, SPAWN_BANNER_SECS, SPAWN_RIPPLE_SECS,
    limbo_command_map_interactive,
};
pub(crate) use self::limbo::{
    paint_click_ripple_at, paint_spawn_reticle, paint_spawn_status_banner,
};
pub use self::territory::{
    TerritoryLinkStyle, TerritoryOverlayPaintStats, classify_territory_link,
    paint_active_capture_zone_bar, paint_territory_overlay, territory_link_stroke,
    territory_owner_color,
};
#[cfg(test)]
pub(super) use self::textures::{CIRCLE_SEGMENTS, map_textures_signature};
pub use self::textures::{
    MapPaintScratch, MapShape, MapTextures, paint_map_background, team_color,
};

/// Draws a dark-backed tactical label pill hanging below `top_center`, clamped inside rectangular
/// map views and culled on circular views when it would cross the rim.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_clamped_label_pill(
    painter: &bevy_egui::egui::Painter,
    shape: MapShape,
    top_center: bevy_egui::egui::Pos2,
    text: String,
    font: bevy_egui::egui::FontId,
    fg: bevy_egui::egui::Color32,
    pad: bevy_egui::egui::Vec2,
    border: Option<bevy_egui::egui::Stroke>,
    placement: Option<(&mut Vec<bevy_egui::egui::Rect>, f32, bool)>,
) {
    use bevy_egui::egui;

    let galley = painter.layout_no_wrap(text, font, fg);
    let sz = galley.size() + pad * 2.0;
    let desired = egui::pos2(top_center.x, top_center.y + sz.y * 0.5);
    let center = match shape {
        MapShape::Rect(r) => egui::pos2(
            desired.x.clamp(
                r.left() + sz.x * 0.5 + 2.0,
                (r.right() - sz.x * 0.5 - 2.0).max(r.left() + sz.x * 0.5 + 2.0),
            ),
            desired.y.clamp(
                r.top() + sz.y * 0.5 + 2.0,
                (r.bottom() - sz.y * 0.5 - 2.0).max(r.top() + sz.y * 0.5 + 2.0),
            ),
        ),
        MapShape::Circle { .. } => desired,
    };
    let mut pill = egui::Rect::from_center_size(center, sz);
    if let Some((occupied, diameter, urgent)) = placement {
        let above = top_center.y - diameter - 6. - sz.y;
        let row = sz.y + 2.;
        let candidate = [top_center.y, above, top_center.y + row, above - row]
            .into_iter()
            .map(|y| egui::Rect::from_center_size(egui::pos2(center.x, y + sz.y * 0.5), sz))
            .find(|r| {
                textures::fits_unscissored(shape, *r)
                    && !occupied.iter().any(|taken| taken.intersects(*r))
            });
        if let Some(rect) = candidate {
            pill = rect;
        } else if !urgent {
            return;
        }
        occupied.push(pill.expand(1.));
    }
    if !textures::fits_unscissored(shape, pill) {
        return;
    }
    painter.rect_filled(
        pill,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 200),
    );
    if let Some(stroke) = border {
        painter.rect_stroke(
            pill,
            egui::CornerRadius::ZERO,
            stroke,
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(pill.min + pad, galley, fg);
}
