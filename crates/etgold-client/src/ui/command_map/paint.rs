//! egui map painter shared by the compass, the expanded automap and the limbo command map.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::Team as CgTeam;
use glam::Vec2;

use crate::ui::theme::egui_colors;

use super::{CommandMapData, FLAGSIZE_NORMAL, MapCoords};
use super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::projection::{MapProjection, clip_to_unit_uv_into, hit_spawn, rotate};

/// egui textures for one frame.
#[derive(Debug, Clone, Default)]
pub struct MapTextures {
    /// `_cc` levelshot (only when mapcoords are valid).
    pub levelshot: Option<egui::TextureId>,
    /// Icon art by path.
    pub icons: HashMap<&'static str, egui::TextureId>,
    /// [`map_textures_signature`] of the data last synced (`None` = never synced).
    pub(crate) synced: Option<u64>,
}

/// Identity of the egui-relevant [`CommandMapData`] images (levelshot + icon handles), so
/// [`MapTextures::sync`] only rebuilds when the loaded art actually changes.
#[must_use]
pub fn map_textures_signature(data: &CommandMapData) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.coords
        .and(data.levelshot.as_ref())
        .map(|img| img.egui_handle.id())
        .hash(&mut h);
    data.icons.len().hash(&mut h);
    // `HashMap` iteration order is arbitrary: combine order-independently.
    let icons = data.icons.iter().fold(0_u64, |acc, (path, img)| {
        let mut ih = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut ih);
        img.egui_handle.id().hash(&mut ih);
        acc ^ ih.finish()
    });
    icons.hash(&mut h);
    h.finish()
}

impl MapTextures {
    /// `true` when `data`'s images differ from the last [`Self::sync`].
    #[must_use]
    pub fn needs_sync(&self, data: &CommandMapData) -> bool {
        self.synced != Some(map_textures_signature(data))
    }

    /// Updates this cache in place without reallocating the icon map, using read-only
    /// `image_id` lookups and weak handles on first registration. Early-outs while the
    /// [`CommandMapData`] images are unchanged.
    pub fn sync(&mut self, contexts: &mut EguiContexts, data: &CommandMapData) {
        let sig = map_textures_signature(data);
        if self.synced == Some(sig) {
            return;
        }
        self.synced = Some(sig);
        self.levelshot = data
            .coords
            .and(data.levelshot.as_ref())
            .map(|img| crate::ui::vfs_assets::register_egui_image(contexts, &img.egui_handle));
        self.icons.clear();
        for (&path, img) in &data.icons {
            self.icons.insert(
                path,
                crate::ui::vfs_assets::register_egui_image(contexts, &img.egui_handle),
            );
        }
    }

    /// Registers the loaded images with egui.
    pub fn register(contexts: &mut EguiContexts, data: &CommandMapData) -> Self {
        let mut out = Self::default();
        out.sync(contexts, data);
        out
    }
}

/// `MapShape::Circle` outline resolution (smooth perimeter at 1440p / 4K).
pub(super) const CIRCLE_SEGMENTS: usize = 64;

/// Unit circle `(cos, sin)` for the 48-point map outline, computed once.
static UNIT_CIRCLE: LazyLock<[(f32, f32); CIRCLE_SEGMENTS]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let a = i as f32 / CIRCLE_SEGMENTS as f32 * std::f32::consts::TAU;
        (a.cos(), a.sin())
    })
});

/// Reusable per-view buffers for [`paint_map_background`] / [`paint_map_icons`].
#[derive(Debug, Default)]
pub struct MapPaintScratch {
    uv_poly: Vec<(Vec2, Vec2)>,
    clipped: Vec<(Vec2, Vec2)>,
    clip_tmp: Vec<(Vec2, Vec2)>,
    order: Vec<u32>,
    /// Spawn flag screen positions of the last [`paint_map_icons`] call.
    pub flags: Vec<(u8, Vec2)>,
}

/// Clip shape of a map view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapShape {
    /// Round compass.
    Circle {
        /// Centre.
        center: egui::Pos2,
        /// Radius.
        radius: f32,
    },
    /// Square compass / full map.
    Rect(egui::Rect),
}

impl MapShape {
    pub(super) fn polygon(self) -> Vec<egui::Pos2> {
        match self {
            Self::Circle { center, radius } => UNIT_CIRCLE
                .iter()
                .map(|&(c, s)| center + egui::vec2(c, s) * radius)
                .collect(),
            Self::Rect(r) => vec![
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
            ],
        }
    }

    /// Centre of the map shape in screen pixels.
    #[must_use]
    pub fn center(self) -> egui::Pos2 {
        match self {
            Self::Circle { center, .. } => center,
            Self::Rect(r) => r.center(),
        }
    }

    /// Whether `p` lies inside the shape.
    #[must_use]
    pub fn contains(self, p: egui::Pos2) -> bool {
        match self {
            Self::Circle { center, radius } => p.distance(center) <= radius,
            Self::Rect(r) => r.contains(p),
        }
    }

    /// Pulls `p` onto the shape's rim (towards the centre), shrunk by `inset`.
    #[must_use]
    pub fn clamp(self, p: egui::Pos2, inset: f32) -> egui::Pos2 {
        match self {
            Self::Circle { center, radius } => {
                let d = p - center;
                let r = (radius - inset).max(0.0);
                if d.length() > r {
                    center + d.normalized() * r
                } else {
                    p
                }
            }
            Self::Rect(r) => r.shrink(inset).clamp(p),
        }
    }
}

pub(super) fn pos(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

pub(super) fn vec(p: egui::Pos2) -> Vec2 {
    Vec2::new(p.x, p.y)
}

/// Team accent colour.
#[must_use]
pub fn team_color(team: CgTeam) -> egui::Color32 {
    match team {
        CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
        CgTeam::Allies => egui_colors::ACCENT_ALLIES,
        CgTeam::Spectator | CgTeam::Free => egui_colors::TEXT_MUTED,
    }
}

/// Draws the map background: black mask, the `_cc` image clipped to its own extent, or a
/// procedural grid when the levelshot / mapcoords are missing. `scratch` holds the UV polygon and
/// clip buffers.
pub fn paint_map_background(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    alpha: f32,
    scratch: &mut MapPaintScratch,
) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let poly = shape.polygon();
    let textured = textures.levelshot.zip(coords);
    if let Some((_, coords)) = textured {
        scratch.uv_poly.clear();
        scratch.uv_poly.extend(
            poly.iter()
                .map(|p| (vec(*p), coords.world_to_norm(proj.screen_to_world(vec(*p))))),
        );
    }
    // The mask shape takes ownership of the outline (no clone needed).
    painter.add(egui::Shape::convex_polygon(
        poly,
        egui::Color32::from_rgba_unmultiplied(0x10, 0x14, 0x0f, a),
        egui::Stroke::NONE,
    ));
    if let Some((tex, _)) = textured {
        clip_to_unit_uv_into(
            &scratch.uv_poly,
            &mut scratch.clipped,
            &mut scratch.clip_tmp,
        );
        let clipped = &scratch.clipped;
        if clipped.len() >= 3 {
            let mut mesh = egui::Mesh::with_texture(tex);
            mesh.vertices.reserve(clipped.len());
            mesh.indices.reserve((clipped.len() - 2) * 3);
            let tint = egui::Color32::from_white_alpha(a);
            for (p, uv) in clipped {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: pos(*p),
                    uv: egui::pos2(uv.x, uv.y),
                    color: tint,
                });
            }
            for i in 1..(clipped.len() as u32 - 1) {
                mesh.add_triangle(0, i, i + 1);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        return;
    }
    // Procedural fallback grid (north-up only looks right; rotated views get the plain mask).
    if let (MapShape::Rect(r), true) = (shape, proj.rotation == 0.0) {
        let stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));
        for i in 1..8 {
            let t = i as f32 / 8.0;
            let x = r.left() + r.width() * t;
            let y = r.top() + r.height() * t;
            painter.line_segment([egui::pos2(x, r.top()), egui::pos2(x, r.bottom())], stroke);
            painter.line_segment([egui::pos2(r.left(), y), egui::pos2(r.right(), y)], stroke);
        }
    }
}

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

fn color_with_alpha(c: egui::Color32, alpha: f32) -> egui::Color32 {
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
        | MapIconKind::Revive => 3,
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
            paint_objective_highlight(painter, p, size, icon.priority, options.now_secs, clamped);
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
        painter.image(
            *tex,
            rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        return;
    }
    match icon.kind {
        MapIconKind::LocalPlayer
        | MapIconKind::Teammate
        | MapIconKind::FireteamMate
        | MapIconKind::Disguised => {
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

/// Limbo command map (`CG_DrawMap` interactive): whole map north-up, objectives, spawn flags and
/// teammates, with primary-objective animations and hover feedback. Returns the clicked spawn id
/// (`setspawnpt N`).
pub fn limbo_command_map(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    now_secs: f64,
    scratch: &mut MapPaintScratch,
) -> Option<u8> {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter_at(rect);
    let shape = MapShape::Rect(rect);
    let size_px = Vec2::new(rect.width(), rect.height());
    let Some(coords) = coords else {
        let proj = MapProjection::full_map(&MapCoords::default(), vec(rect.min), size_px);
        paint_map_background(&painter, shape, &proj, None, textures, 1.0, scratch);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No command map data",
            egui::FontId::proportional(13.0),
            egui_colors::TEXT_MUTED,
        );
        return None;
    };
    let proj = MapProjection::full_map(coords, vec(rect.min), size_px);
    paint_map_background(&painter, shape, &proj, Some(coords), textures, 1.0, scratch);
    let icon_px = (rect.width() / 352.0 * 6.0 * 2.0).max(8.0);
    paint_map_icons(
        &painter,
        shape,
        &proj,
        textures,
        icons,
        icon_px,
        None,
        MapPaintOptions {
            now_secs,
            draw_fov_cone: true,
            label_primary_objectives: true,
            labels: true,
        },
        scratch,
    );
    let half = FLAGSIZE_NORMAL * 0.5 * (rect.width() / 352.0).max(0.5);
    let mut hover_tip: Option<String> = None;
    if let Some(hp) = response.hover_pos() {
        if let Some(spawn_id) = hit_spawn(&scratch.flags, vec(hp), half)
            && let Some((_, flag_pos)) = scratch.flags.iter().find(|(id, _)| *id == spawn_id)
        {
            painter.circle_stroke(
                pos(*flag_pos),
                half * 0.85,
                egui::Stroke::new(1.5, egui_colors::TEXT_PARCHMENT),
            );
            if let Some(flag_icon) = icons.iter().find(|ic| ic.spawn_id == Some(spawn_id)) {
                let clean = etgold_cvar::strip_colors(&flag_icon.label);
                hover_tip = Some(format!(
                    "Spawn #{spawn_id}: {}\nClick to deploy here",
                    clean.trim()
                ));
            }
        } else if let Some(obj) = icons
            .iter()
            .filter(|ic| {
                !ic.label.is_empty()
                    && matches!(
                        ic.kind,
                        MapIconKind::Objective
                            | MapIconKind::Construct
                            | MapIconKind::Destruct
                            | MapIconKind::Tank
                            | MapIconKind::Marker
                            | MapIconKind::ObjectiveCarrier
                    )
            })
            .find(|ic| pos(proj.world_to_screen(ic.world)).distance(hp) <= half * 0.9)
        {
            let clean = etgold_cvar::strip_colors(&obj.label);
            let prefix = match obj.priority {
                MapIconPriority::Urgent => "[URGENT] ",
                MapIconPriority::Primary => "[PRIMARY OBJECTIVE] ",
                MapIconPriority::Normal => "",
            };
            hover_tip = Some(format!("{prefix}{}", clean.trim()));
        }
    }
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL),
        egui::StrokeKind::Inside,
    );
    let click = response
        .clicked()
        .then(|| response.interact_pointer_pos())
        .flatten();
    if let Some(tip) = hover_tip {
        let _ = response.on_hover_text(tip);
    }
    hit_spawn(&scratch.flags, vec(click?), half)
}
