//! Icon painting, objective pulse/breathe animations, FOV view cone, rim beacons, and pill
//! labels.

use bevy_egui::egui;
use glam::Vec2;

use super::super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::super::projection::{MapProjection, rotate};
use super::textures::{
    MapPaintScratch, MapShape, MapTextures, fits_unscissored, pos, team_color, vec,
};
use crate::ui::theme::egui_colors;

/// Animation and visual polish options for [`paint_map_icons`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MapPaintOptions {
    /// Elapsed real time in seconds for subtle objective pulse animations.
    pub now_secs: f64,
    /// Draw a subtle directional FOV view-cone ahead of the local player icon.
    pub draw_fov_cone: bool,
    /// Draw compact pill labels for `Primary` / `Urgent` objectives even when `labels` is `false`.
    pub label_primary_objectives: bool,
    /// Draw dark-backed labels for all labelled icons (spawns, objectives).
    pub labels: bool,
}

/// Largest `radius_factor` returned by [`objective_pulse_ring`].
pub(super) const PULSE_RING_MAX: f32 = 0.58 + 1.05;

/// Subtle expanding radar-ring sample `(radius_factor, alpha)` for a highlighted objective.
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

/// Subtle breathing glow alpha (`0.0..=1.0`) for an active objective's inner highlight ring.
#[must_use]
pub fn objective_breathe_alpha(now_secs: f64, urgent: bool) -> f32 {
    let freq = if urgent { 1.4 } else { 0.75 };
    let t = if now_secs.is_finite() {
        now_secs.max(0.0)
    } else {
        0.0
    };
    let wave = 0.5 + 0.5 * (t * freq * std::f64::consts::TAU).sin() as f32;
    if urgent {
        0.45 + 0.45 * wave
    } else {
        0.35 + 0.40 * wave
    }
}

/// Accent colour for a highlighted objective priority (`Primary` gold, `Urgent` crimson-amber).
#[must_use]
pub fn priority_accent_color(priority: MapIconPriority) -> egui::Color32 {
    match priority {
        MapIconPriority::Urgent => egui::Color32::from_rgb(0xe8, 0x5c, 0x3f),
        MapIconPriority::Primary => egui_colors::ACCENT_GOLD,
        MapIconPriority::Normal => egui_colors::TEXT_PARCHMENT,
    }
}

pub(super) fn color_with_alpha(c: egui::Color32, alpha: f32) -> egui::Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    egui::Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Draws the icons of a view; out-of-shape icons are culled, or pulled onto the rim scaled by
/// `edge_scale` when they [`MapIconKind::clamps_to_edge`]. `options` adds objective pulses, the
/// player view-cone, off-compass rim beacons and pill labels. Spawn flag screen positions (for
/// click tests) are left in [`MapPaintScratch::flags`].
#[allow(clippy::too_many_arguments)]
pub fn paint_map_icons(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    textures: &MapTextures,
    icons: &[MapIcon],
    icon_px: f32,
    edge_scale: Option<f32>,
    options: MapPaintOptions,
    scratch: &mut MapPaintScratch,
) {
    scratch.flags.clear();
    // Draw order: secondary entities, spawn flags, primary/urgent objectives, teammates, local
    // player on top.
    let order = |icon: &MapIcon| match icon.kind {
        MapIconKind::LocalPlayer => 4,
        MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised
        | MapIconKind::Revive
        | MapIconKind::SpottedEnemy
        | MapIconKind::EnemyVehicle => 3,
        _ if icon.priority >= MapIconPriority::Primary => 2,
        MapIconKind::SpawnFlag => 1,
        _ => 0,
    };
    scratch.order.clear();
    scratch.order.extend(0..icons.len() as u32);
    // Stable sort, same order as sorting the icon references.
    scratch.order.sort_by_key(|&i| order(&icons[i as usize]));
    for &i in &scratch.order {
        let icon = &icons[i as usize];
        let raw_p = pos(proj.world_to_screen(icon.world));
        let mut p = raw_p;
        let highlighted = icon.priority >= MapIconPriority::Primary;
        let mut size = icon_px * icon.kind.size_factor();
        if highlighted {
            size *= 1.15;
        }
        let mut clamped = false;
        if !shape.contains(p) {
            match edge_scale {
                Some(s) if icon.kind.clamps_to_edge() && s > 0.0 => {
                    let eff_scale = if highlighted { s.max(0.88) } else { s };
                    size *= eff_scale;
                    p = shape.clamp(p, size * 0.5);
                    clamped = true;
                }
                _ => continue,
            }
        }
        if options.draw_fov_cone
            && icon.kind == MapIconKind::LocalPlayer
            && let Some(yaw) = icon.yaw
        {
            paint_player_fov_cone(painter, shape, proj, p, yaw);
        }
        if highlighted {
            // On the compass, an in-range objective near the rim gets the compact ripple so its
            // radar ring never sweeps far past the bezel.
            let rim_tight = edge_scale.is_some() && !shape.contains_disc(p, size * PULSE_RING_MAX);
            let compact = clamped || rim_tight;
            paint_objective_highlight(painter, p, size, icon.priority, options.now_secs, compact);
        }
        paint_icon(painter, proj, textures, p, icon, size);
        if clamped && highlighted {
            paint_rim_beacon(
                painter,
                shape,
                raw_p,
                p,
                size,
                icon.priority,
                options.now_secs,
            );
        }
        if let (Some(id), MapIconKind::SpawnFlag) = (icon.spawn_id, icon.kind) {
            scratch.flags.push((id, vec(p)));
        }
        let show_label =
            options.labels || (options.label_primary_objectives && highlighted && !clamped);
        if show_label && !icon.label.is_empty() {
            paint_map_label_pill(painter, shape, p, size, icon);
        }
    }
}

/// Subtle translucent view-cone fanning ahead of the local player icon on the minimap / map.
fn paint_player_fov_cone(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    p: egui::Pos2,
    yaw_deg: f32,
) {
    let dir = proj.world_dir_to_screen(Vec2::new(
        yaw_deg.to_radians().cos(),
        yaw_deg.to_radians().sin(),
    ));
    let dir = if dir.length_squared() > 1e-6 {
        dir.normalize()
    } else {
        Vec2::NEG_Y
    };
    let cone_len = match shape {
        MapShape::Circle { radius, .. } => (radius * 0.44).clamp(16.0, 48.0),
        MapShape::Rect(r) => (r.width() * 0.09).clamp(18.0, 46.0),
    };
    const HALF_FOV_RAD: f32 = 36.0_f32 * std::f32::consts::PI / 180.0;
    const STEPS: usize = 8;
    let c = vec(p);
    let mut pts = Vec::with_capacity(STEPS + 2);
    pts.push(p);
    for s in 0..=STEPS {
        let t = s as f32 / STEPS as f32;
        let a = -HALF_FOV_RAD + t * (2.0 * HALF_FOV_RAD);
        let tip = pos(c + rotate(dir, a) * cone_len);
        pts.push(shape.clamp(tip, 1.0));
    }
    let left = pts.get(1).copied();
    let right = pts.last().copied();
    painter.add(egui::Shape::convex_polygon(
        pts,
        egui::Color32::from_rgba_unmultiplied(220, 224, 210, 26),
        egui::Stroke::NONE,
    ));
    let edge_stroke = egui::Stroke::new(
        0.8,
        egui::Color32::from_rgba_unmultiplied(220, 224, 210, 48),
    );
    if let (Some(left), Some(right)) = (left, right) {
        painter.line_segment([p, left], edge_stroke);
        painter.line_segment([p, right], edge_stroke);
    }
}

/// Subtle dark backing disc, breathing inner halo, and expanding radar ripple for primary / urgent
/// objectives.
fn paint_objective_highlight(
    painter: &egui::Painter,
    p: egui::Pos2,
    size: f32,
    priority: MapIconPriority,
    now_secs: f64,
    clamped: bool,
) {
    let urgent = priority == MapIconPriority::Urgent;
    let accent = priority_accent_color(priority);
    let breathe = objective_breathe_alpha(now_secs, urgent);

    // Crisp dark disc ensures objective art stays legible over light terrain.
    painter.circle_filled(
        p,
        size * 0.56,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 185),
    );

    let (ring_r, ring_a) = objective_pulse_ring(now_secs, urgent);
    if clamped {
        // Softer, tighter ripple on the compass rim so it never bleeds far outside the bezel.
        let compact_r = 0.55 + (ring_r - 0.58) * 0.45;
        if ring_a > 0.01 {
            painter.circle_stroke(
                p,
                size * compact_r,
                egui::Stroke::new(1.4, color_with_alpha(accent, ring_a * 0.85)),
            );
        }
    } else if ring_a > 0.01 {
        painter.circle_stroke(
            p,
            size * ring_r,
            egui::Stroke::new(1.5, color_with_alpha(accent, ring_a)),
        );
    }

    painter.circle_stroke(
        p,
        size * 0.58,
        egui::Stroke::new(1.6, color_with_alpha(accent, breathe)),
    );
}

/// Subtle outward-pointing directional chevron on the compass rim for off-compass primary / urgent
/// objectives.
fn paint_rim_beacon(
    painter: &egui::Painter,
    shape: MapShape,
    raw_p: egui::Pos2,
    clamped_p: egui::Pos2,
    size: f32,
    priority: MapIconPriority,
    now_secs: f64,
) {
    let delta = raw_p - shape.center();
    if delta.length() < 1e-2 {
        return;
    }
    let dir = delta.normalized();
    let side = egui::vec2(-dir.y, dir.x);
    let urgent = priority == MapIconPriority::Urgent;
    let accent = priority_accent_color(priority);
    let alpha = 0.72 + 0.28 * objective_breathe_alpha(now_secs, urgent);
    let base = clamped_p + dir * (size * 0.62);
    let tip = base + dir * 5.0;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, base + side * 3.8, base - side * 3.8],
        color_with_alpha(accent, alpha),
        egui::Stroke::new(0.8, egui::Color32::from_black_alpha(210)),
    ));
}

/// Dark translucent tactical pill label clamped inside rectangular map views.
fn paint_map_label_pill(
    painter: &egui::Painter,
    shape: MapShape,
    p: egui::Pos2,
    size: f32,
    icon: &MapIcon,
) {
    let stripped = etgold_cvar::strip_colors(&icon.label);
    let text = stripped.trim();
    if text.is_empty() {
        return;
    }
    let highlighted = icon.priority >= MapIconPriority::Primary;
    let fg = if highlighted {
        priority_accent_color(icon.priority)
    } else if icon.selected {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::TEXT_PARCHMENT
    };
    let font = egui::FontId::proportional(if highlighted || icon.selected {
        10.5
    } else {
        10.0
    });
    let galley = painter.layout_no_wrap(text.to_owned(), font, fg);
    let pad = egui::vec2(4.0, 1.5);
    let sz = galley.size() + pad * 2.0;
    let desired = p + egui::vec2(0.0, size * 0.5 + sz.y * 0.5 + 3.0);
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
    let pill = egui::Rect::from_center_size(center, sz);
    if !fits_unscissored(shape, pill) {
        return;
    }
    painter.rect_filled(
        pill,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 200),
    );
    if highlighted {
        painter.rect_stroke(
            pill,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(
                1.0,
                color_with_alpha(priority_accent_color(icon.priority), 0.7),
            ),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(pill.min + pad, galley, fg);
}

fn paint_icon(
    painter: &egui::Painter,
    proj: &MapProjection,
    textures: &MapTextures,
    p: egui::Pos2,
    icon: &MapIcon,
    size: f32,
) {
    let color = match icon.kind {
        MapIconKind::FireteamMate => egui_colors::ACCENT_COMPATIBLE,
        MapIconKind::ObjectiveCarrier | MapIconKind::Objective => egui_colors::ACCENT_GOLD,
        MapIconKind::LocalPlayer => egui::Color32::WHITE,
        _ => team_color(icon.team),
    };
    if icon.selected {
        painter.circle_stroke(
            p,
            size * 0.65,
            egui::Stroke::new(2.0, egui_colors::ACCENT_GOLD),
        );
    }
    let mortar = matches!(
        icon.kind,
        MapIconKind::MortarImpact | MapIconKind::MortarImpactOutOfMap
    );
    let tint = if icon.kind == MapIconKind::MortarImpactOutOfMap {
        egui::Color32::from_white_alpha(128)
    } else {
        egui::Color32::WHITE
    };
    if let Some(tex) = icon
        .kind
        .art_path(icon.team)
        .and_then(|path| textures.icons.get(path))
    {
        let rect = egui::Rect::from_center_size(p, egui::vec2(size, size));
        if mortar {
            // `CG_DrawRotatedPic(..., .5 - (mortarFireAngles[YAW] + 45) / 360)`: the art
            // follows the fire direction on screen (+135 degrees maps north-up yaw 90 to 45).
            let yaw = icon.yaw.unwrap_or(0.0).to_radians();
            let dir = proj.world_dir_to_screen(Vec2::new(yaw.cos(), yaw.sin()));
            let angle = dir.y.atan2(dir.x) + 135_f32.to_radians();
            let mut mesh = egui::Mesh::with_texture(*tex);
            mesh.add_rect_with_uv(
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                tint,
            );
            mesh.rotate(egui::emath::Rot2::from_angle(angle), p);
            painter.add(egui::Shape::mesh(mesh));
            return;
        }
        let img_tint = if icon.kind == MapIconKind::EnemyVehicle {
            color
        } else {
            egui::Color32::WHITE
        };
        painter.image(
            *tex,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            img_tint,
        );
        return;
    }
    match icon.kind {
        MapIconKind::LocalPlayer
        | MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised
        | MapIconKind::SpottedEnemy => {
            if let Some(yaw) = icon.yaw {
                let dir = proj
                    .world_dir_to_screen(Vec2::new(yaw.to_radians().cos(), yaw.to_radians().sin()));
                let dir = if dir.length_squared() > 0.0 {
                    dir.normalize()
                } else {
                    Vec2::NEG_Y
                };
                let side = Vec2::new(-dir.y, dir.x);
                let c = vec(p);
                let r = size * 0.6;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        pos(c + dir * r),
                        pos(c - dir * r * 0.6 + side * r * 0.7),
                        pos(c - dir * r * 0.6 - side * r * 0.7),
                    ],
                    color,
                    egui::Stroke::new(1.0, egui::Color32::BLACK),
                ));
            } else {
                painter.circle_filled(p, size * 0.5, color);
                painter.circle_stroke(p, size * 0.5, egui::Stroke::new(1.0, egui::Color32::BLACK));
            }
        }
        kind => {
            painter.circle_filled(p, size * 0.45, color.gamma_multiply(0.85));
            painter.circle_stroke(p, size * 0.45, egui::Stroke::new(1.0, egui::Color32::BLACK));
            painter.text(
                p,
                egui::Align2::CENTER_CENTER,
                kind.glyph(),
                egui::FontId::monospace((size * 0.55).max(7.0)),
                egui::Color32::WHITE,
            );
        }
    }
}
