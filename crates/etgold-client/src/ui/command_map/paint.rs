//! egui map painter shared by the compass, the expanded automap and the limbo command map.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{ActiveCaptureZoneHud, Team as CgTeam, TerritoryRegionView};
use glam::Vec2;

use crate::ui::theme::egui_colors;

use super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::projection::{ConvexClip, MapProjection, clip_to_unit_uv_into, hit_spawn, rotate};
use super::{CommandMapData, FLAGSIZE_NORMAL, MapCoords};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapShapeKey {
    Circle {
        cx: u32,
        cy: u32,
        r: u32,
    },
    Rect {
        min_x: u32,
        min_y: u32,
        max_x: u32,
        max_y: u32,
    },
}

impl MapShapeKey {
    fn from_shape(shape: MapShape) -> Self {
        match shape {
            MapShape::Circle { center, radius } => Self::Circle {
                cx: center.x.to_bits(),
                cy: center.y.to_bits(),
                r: radius.to_bits(),
            },
            MapShape::Rect(r) => Self::Rect {
                min_x: r.min.x.to_bits(),
                min_y: r.min.y.to_bits(),
                max_x: r.max.x.to_bits(),
                max_y: r.max.y.to_bits(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BgTexKey {
    shape: MapShapeKey,
    tex: egui::TextureId,
    alpha: u8,
    center_px: [u32; 2],
    center_world: [u32; 2],
    scale: [u32; 2],
    rotation: u32,
    mins: [u32; 2],
    maxs: [u32; 2],
}

impl BgTexKey {
    fn new(
        shape: MapShapeKey,
        tex: egui::TextureId,
        alpha: u8,
        proj: &MapProjection,
        coords: &MapCoords,
    ) -> Self {
        Self {
            shape,
            tex,
            alpha,
            center_px: [proj.center_px.x.to_bits(), proj.center_px.y.to_bits()],
            center_world: [proj.center_world.x.to_bits(), proj.center_world.y.to_bits()],
            scale: [proj.scale.x.to_bits(), proj.scale.y.to_bits()],
            rotation: proj.rotation.to_bits(),
            mins: [coords.mins.x.to_bits(), coords.mins.y.to_bits()],
            maxs: [coords.maxs.x.to_bits(), coords.maxs.y.to_bits()],
        }
    }
}

/// Reusable per-view buffers for [`paint_map_background`], [`paint_map_icons`] and
/// [`paint_territory_overlay`].
#[derive(Debug, Default)]
pub struct MapPaintScratch {
    bg_outline_key: Option<MapShapeKey>,
    bg_outline: Vec<egui::Pos2>,
    bg_mask_key: Option<(MapShapeKey, u8)>,
    bg_mask_mesh: Option<Arc<egui::Mesh>>,
    bg_tex_key: Option<BgTexKey>,
    bg_tex_mesh: Option<Arc<egui::Mesh>>,
    bg_tex_empty: bool,
    uv_poly: Vec<(Vec2, Vec2)>,
    clipped: Vec<(Vec2, Vec2)>,
    clip_tmp: Vec<(Vec2, Vec2)>,
    order: Vec<u32>,
    territory_region_slots: Vec<Option<usize>>,
    territory_clipped: Vec<Vec2>,
    territory_clip_tmp: Vec<Vec2>,
    territory_outline_run: Vec<egui::Pos2>,
    /// Spawn flag screen positions of the last [`paint_map_icons`] call.
    pub flags: Vec<(u8, Vec2)>,
    /// Interactive territory sector nodes, `[FWD]` pips, and `[RALLY]` pips from the last
    /// [`paint_territory_overlay`] call (#167).
    pub territory_targets: Vec<TerritoryMapTarget>,
    #[cfg(test)]
    bg_outline_rebuilds: u64,
    #[cfg(test)]
    bg_tex_mesh_rebuilds: u64,
}

/// Dense lookup ceiling for region indices in [`paint_territory_overlay`] (matches cgame's
/// `MAX_DECODED_REGIONS = 128` with headroom; larger test indices fall back to a scan).
const MAX_TERRITORY_INDEX_SLOTS: usize = 256;

impl MapPaintScratch {
    /// Paints the Territory / Frontline / Conquest overlay onto a command map or automap view
    /// (#53), reusing this scratch buffer's dense region lookup table and polygon clip buffers
    /// across frames.
    pub fn paint_territory_overlay<'a>(
        &mut self,
        painter: &egui::Painter,
        shape: MapShape,
        proj: &MapProjection,
        overlay: impl Into<TerritoryMapOverlayRef<'a>>,
        now_secs: f64,
        show_labels: bool,
    ) -> TerritoryOverlayPaintStats {
        paint_territory_overlay_into(
            painter,
            shape,
            proj,
            overlay.into(),
            now_secs,
            show_labels,
            self,
        )
    }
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

    /// Screen-space bounding rectangle of the shape (a scissor rect for painters).
    #[must_use]
    pub fn bounds(self) -> egui::Rect {
        match self {
            Self::Circle { center, radius } => {
                egui::Rect::from_center_size(center, egui::Vec2::splat(radius.max(0.0) * 2.0))
            }
            Self::Rect(r) => r,
        }
    }

    /// Whether a disc of radius `r` around `p` lies entirely inside the shape.
    #[must_use]
    pub fn contains_disc(self, p: egui::Pos2, r: f32) -> bool {
        match self {
            Self::Circle { center, radius } => p.distance(center) + r.max(0.0) <= radius,
            Self::Rect(rect) => rect.shrink(r.max(0.0)).contains(p),
        }
    }

    /// Whether `rect` lies entirely inside the shape.
    #[must_use]
    pub fn contains_rect(self, rect: egui::Rect) -> bool {
        match self {
            Self::Circle { .. } => {
                let corners = [rect.min, rect.max, rect.left_bottom(), rect.right_top()];
                corners.into_iter().all(|p| self.contains(p))
            }
            Self::Rect(r) => r.contains_rect(rect),
        }
    }

    /// Convex clip region matching [`Self::polygon`] (the outline the background mask fills), or
    /// `None` for a degenerate (zero-area / non-finite) shape.
    #[must_use]
    pub(super) fn convex_clip(self) -> Option<ConvexClip> {
        let outline: Vec<Vec2> = self.polygon().into_iter().map(vec).collect();
        ConvexClip::from_convex_polygon(&outline, vec(self.center()))
    }
}

pub(super) fn pos(v: Vec2) -> egui::Pos2 {
    egui::pos2(v.x, v.y)
}

pub(super) fn vec(p: egui::Pos2) -> Vec2 {
    Vec2::new(p.x, p.y)
}

/// Whether a decoration with screen box `rect` may be painted on a `shape` view (#90): rect views
/// are scissored to the shape, round ones cannot be, so the box must sit inside the rim.
fn fits_unscissored(shape: MapShape, rect: egui::Rect) -> bool {
    matches!(shape, MapShape::Rect(_)) || shape.contains_rect(rect)
}

/// Disc variant of [`fits_unscissored`]: a decoration reaching `r` pixels around `p`.
fn disc_fits_unscissored(shape: MapShape, p: egui::Pos2, r: f32) -> bool {
    matches!(shape, MapShape::Rect(_)) || shape.contains_disc(p, r)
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

/// Writes the outline vertices of `shape` into `out` without reallocating when capacity suffices.
fn write_shape_polygon(shape: MapShape, out: &mut Vec<egui::Pos2>) {
    out.clear();
    match shape {
        MapShape::Circle { center, radius } => {
            out.reserve(CIRCLE_SEGMENTS);
            out.extend(
                UNIT_CIRCLE
                    .iter()
                    .map(|&(c, s)| center + egui::vec2(c, s) * radius),
            );
        }
        MapShape::Rect(r) => {
            out.extend_from_slice(&[
                r.left_top(),
                r.right_top(),
                r.right_bottom(),
                r.left_bottom(),
            ]);
        }
    }
}

/// Populates a triangle-fan `egui::Mesh` inside `slot`, reusing its vertex/index buffers in place
/// via `Arc::get_mut` when the previous frame's shape has been dropped.
fn write_fan_mesh(
    slot: &mut Option<Arc<egui::Mesh>>,
    texture_id: egui::TextureId,
    count: usize,
    fill_vertices: impl FnOnce(&mut Vec<egui::epaint::Vertex>),
) {
    let mesh = match slot.as_mut().and_then(Arc::get_mut) {
        Some(existing) => {
            existing.texture_id = texture_id;
            existing.vertices.clear();
            existing.indices.clear();
            existing
        }
        None => {
            *slot = Some(Arc::new(egui::Mesh::with_texture(texture_id)));
            Arc::get_mut(slot.as_mut().expect("mesh just inserted")).expect("unique arc")
        }
    };
    mesh.vertices.reserve(count);
    mesh.indices.reserve(count.saturating_sub(2) * 3);
    fill_vertices(&mut mesh.vertices);
    for i in 1..(mesh.vertices.len() as u32).saturating_sub(1) {
        mesh.add_triangle(0, i, i + 1);
    }
}

/// Draws the map background: black mask, the `_cc` image clipped to its own extent, or a
/// procedural grid when the levelshot / mapcoords are missing. `scratch` caches the 64-vertex
/// circle outline, mask mesh and levelshot mesh across frames.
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
    let shape_key = MapShapeKey::from_shape(shape);
    if scratch.bg_outline_key != Some(shape_key) {
        write_shape_polygon(shape, &mut scratch.bg_outline);
        scratch.bg_outline_key = Some(shape_key);
        #[cfg(test)]
        {
            scratch.bg_outline_rebuilds += 1;
        }
    }
    let mask_key = (shape_key, a);
    if scratch.bg_mask_key != Some(mask_key) {
        let mask_color = egui::Color32::from_rgba_unmultiplied(0x10, 0x14, 0x0f, a);
        let outline = &scratch.bg_outline;
        write_fan_mesh(
            &mut scratch.bg_mask_mesh,
            egui::TextureId::default(),
            outline.len(),
            |verts| {
                verts.extend(outline.iter().map(|&p| egui::epaint::Vertex {
                    pos: p,
                    uv: egui::epaint::WHITE_UV,
                    color: mask_color,
                }));
            },
        );
        scratch.bg_mask_key = Some(mask_key);
    }
    if let Some(mask) = scratch.bg_mask_mesh.as_ref()
        && !mask.vertices.is_empty()
    {
        painter.add(egui::Shape::mesh(Arc::clone(mask)));
    }

    if let Some((tex, coords)) = textures.levelshot.zip(coords) {
        let tex_key = BgTexKey::new(shape_key, tex, a, proj, coords);
        if scratch.bg_tex_key != Some(tex_key) {
            scratch.uv_poly.clear();
            scratch.uv_poly.extend(
                scratch
                    .bg_outline
                    .iter()
                    .map(|p| (vec(*p), coords.world_to_norm(proj.screen_to_world(vec(*p))))),
            );
            clip_to_unit_uv_into(
                &scratch.uv_poly,
                &mut scratch.clipped,
                &mut scratch.clip_tmp,
            );
            let clipped = &scratch.clipped;
            if clipped.len() >= 3 {
                let tint = egui::Color32::from_white_alpha(a);
                write_fan_mesh(&mut scratch.bg_tex_mesh, tex, clipped.len(), |verts| {
                    verts.extend(clipped.iter().map(|&(p, uv)| egui::epaint::Vertex {
                        pos: pos(p),
                        uv: egui::pos2(uv.x, uv.y),
                        color: tint,
                    }));
                });
                scratch.bg_tex_empty = false;
            } else {
                scratch.bg_tex_empty = true;
            }
            scratch.bg_tex_key = Some(tex_key);
            #[cfg(test)]
            {
                scratch.bg_tex_mesh_rebuilds += 1;
            }
        }
        if !scratch.bg_tex_empty
            && let Some(mesh) = scratch.bg_tex_mesh.as_ref()
        {
            painter.add(egui::Shape::mesh(Arc::clone(mesh)));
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
            // On the compass, an in-range objective near the rim gets the compact ripple so its
            // radar ring never sweeps far past the bezel (#90).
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

/// Visual classification for a territory adjacency link on the command map (#53).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryLinkStyle {
    /// Both linked regions are owned by the same team and supplied from HQ.
    Supplied(CgTeam),
    /// Link sits on an active contested or opposing-team frontier.
    Frontline,
    /// Link touches a cut-off region (broken HQ supply line).
    CutOff,
    /// Neutral link between unowned regions.
    Neutral,
}

/// Summary of shapes emitted by [`paint_territory_overlay`] (used by tests and diagnostics).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerritoryOverlayPaintStats {
    /// Number of adjacency links painted.
    pub links_painted: usize,
    /// Number of region markers painted.
    pub regions_painted: usize,
    /// Number of cut-off warning badges painted.
    pub cut_off_badges: usize,
    /// Number of contested pulse rings painted.
    pub contested_pulses: usize,
    /// Number of per-region capture progress bars painted.
    pub progress_bars: usize,
    /// Number of inactive (small-population layout) region markers painted.
    pub inactive_regions: usize,
}

/// Colour for a territory region node based on owning team (Axis crimson, Allies blue, Neutral
/// muted gray).
#[must_use]
pub fn territory_owner_color(owner: CgTeam) -> egui::Color32 {
    match owner {
        CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
        CgTeam::Allies => egui_colors::ACCENT_ALLIES,
        CgTeam::Free | CgTeam::Spectator => egui_colors::TEXT_MUTED,
    }
}

/// Classify an undirected adjacency link between regions `a` and `b` for command-map styling.
#[must_use]
pub const fn classify_territory_link(
    a: &TerritoryRegionView,
    b: &TerritoryRegionView,
) -> TerritoryLinkStyle {
    if a.cut_off || b.cut_off {
        return TerritoryLinkStyle::CutOff;
    }
    if a.contested || b.contested {
        return TerritoryLinkStyle::Frontline;
    }
    match (a.owner, b.owner) {
        (CgTeam::Axis, CgTeam::Axis) => TerritoryLinkStyle::Supplied(CgTeam::Axis),
        (CgTeam::Allies, CgTeam::Allies) => TerritoryLinkStyle::Supplied(CgTeam::Allies),
        (CgTeam::Axis | CgTeam::Allies, _) | (_, CgTeam::Axis | CgTeam::Allies) => {
            TerritoryLinkStyle::Frontline
        }
        _ => TerritoryLinkStyle::Neutral,
    }
}

/// Stroke style for a territory adjacency link on the command map.
#[must_use]
pub fn territory_link_stroke(style: TerritoryLinkStyle) -> egui::Stroke {
    match style {
        TerritoryLinkStyle::Supplied(team) => {
            egui::Stroke::new(2.2, color_with_alpha(territory_owner_color(team), 0.72))
        }
        TerritoryLinkStyle::Frontline => {
            egui::Stroke::new(2.0, color_with_alpha(egui_colors::ACCENT_GOLD, 0.85))
        }
        TerritoryLinkStyle::CutOff => egui::Stroke::new(
            1.6,
            color_with_alpha(egui::Color32::from_rgb(0xe8, 0x5c, 0x3f), 0.75),
        ),
        TerritoryLinkStyle::Neutral => {
            egui::Stroke::new(1.4, color_with_alpha(egui_colors::TEXT_MUTED, 0.50))
        }
    }
}

/// Paints the Territory / Frontline / Conquest overlay onto a command map or automap view (#53):
/// - translucent region territory footprints,
/// - undirected adjacency link lines (colored/styled for supplied vs frontline vs cut-off vs
///   neutral links),
/// - per-region ownership markers (Axis crimson, Allies blue, Neutral gray) with HQ badges,
/// - cut-off warning badges (`!`) when disconnected from HQ supply,
/// - animated contested pulse rings when under capture pressure, and
/// - compact capture progress bars for active/partial capture states.
pub fn paint_territory_overlay<'a>(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    overlay: impl Into<TerritoryMapOverlayRef<'a>>,
    now_secs: f64,
    show_labels: bool,
) -> TerritoryOverlayPaintStats {
    let mut scratch = MapPaintScratch::default();
    scratch.paint_territory_overlay(painter, shape, proj, overlay, now_secs, show_labels)
}

/// Spawn ID base for territory forward spawns (`65..=128`, matches `limbo/map.rs`).
pub const TERRITORY_FORWARD_SPAWN_ID_BASE: u8 = 65;
/// Spawn ID base for territory squad rally points (`129..=192`, matches `limbo/map.rs`).
pub const TERRITORY_RALLY_SPAWN_ID_BASE: u8 = 129;

/// Kind of interactive territory hit target recorded during [`paint_territory_overlay`] (#167).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryMapHitKind {
    /// Sector center node (HQ or captured sector).
    Sector,
    /// Engineer-constructed forward spawn pip (`[FWD]`).
    ForwardSpawn,
    /// Active fireteam squad rally point pip (`[RALLY]`).
    RallyPoint,
}

/// One interactive territory hit target in screen space (#167).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerritoryMapTarget {
    /// Region index in [`TerritoryMapOverlayRef::regions`].
    pub region_index: usize,
    /// Target kind (sector node, `[FWD]` pip, or `[RALLY]` pip).
    pub kind: TerritoryMapHitKind,
    /// Screen-space center position.
    pub pos: Vec2,
    /// Hit radius in screen pixels.
    pub radius: f32,
    /// `setspawnpt` numeric ID (`1..=64` sector, `65..=128` forward spawn, `129..=192` rally).
    pub spawn_id: u8,
    /// `true` when the region is cut off from HQ supply.
    pub cut_off: bool,
    /// Current owning team of the region.
    pub owner: CgTeam,
    /// Permanent HQ team, if this is an HQ sector.
    pub is_hq_team: Option<CgTeam>,
}

/// Hit-tests `cursor` against recorded territory map targets, prioritizing smaller `[FWD]` /
/// `[RALLY]` pips over parent sector nodes (#167).
#[must_use]
pub fn hit_territory_target(
    targets: &[TerritoryMapTarget],
    cursor: Vec2,
) -> Option<TerritoryMapTarget> {
    let pick = |is_pip: bool| {
        targets
            .iter()
            .filter(|t| (t.kind != TerritoryMapHitKind::Sector) == is_pip)
            .filter_map(|t| {
                let d2 = t.pos.distance_squared(cursor);
                (d2 <= t.radius * t.radius).then_some((*t, d2))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t)
    };
    pick(true).or_else(|| pick(false))
}

/// Returns `Ok(spawn_id)` when `target` is a valid, supplied spawn target for `viewer_team`, or
/// `Err(reason)` when deploying there is rejected (cut off from HQ supply or enemy/neutral)
/// (#167).
pub fn territory_target_deployable(
    target: TerritoryMapTarget,
    viewer_team: CgTeam,
) -> Result<u8, &'static str> {
    let active_team = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies);
    let is_hq = target.is_hq_team == Some(target.owner)
        || (active_team && target.is_hq_team == Some(viewer_team));
    if active_team {
        if target.owner != viewer_team && target.is_hq_team != Some(viewer_team) {
            return Err("Sector not controlled by your team");
        }
    } else if !matches!(target.owner, CgTeam::Axis | CgTeam::Allies) {
        return Err("Neutral sector — no team spawn available");
    }
    if !is_hq && target.cut_off {
        return Err("Cut off from HQ supply — spawning & resupply disabled");
    }
    Ok(target.spawn_id)
}

/// Formats a W:ET field-dossier hover tooltip for a Limbo map territory node, `[FWD]` pip, or
/// `[RALLY]` pip (#167).
#[must_use]
pub fn format_territory_target_tooltip(
    overlay: TerritoryMapOverlayRef<'_>,
    target: TerritoryMapTarget,
    viewer_team: CgTeam,
) -> String {
    let Some(region) = overlay
        .regions
        .iter()
        .find(|r| r.index == target.region_index)
    else {
        return String::new();
    };
    let clean_name = etgold_cvar::strip_colors(&region.name);
    let name = if clean_name.trim().is_empty() {
        format!("Sector {}", region.index + 1)
    } else {
        clean_name.trim().to_owned()
    };
    let kind_badge = match target.kind {
        TerritoryMapHitKind::ForwardSpawn => " [FWD SPAWN]",
        TerritoryMapHitKind::RallyPoint => " [SQUAD RALLY]",
        TerritoryMapHitKind::Sector if region.is_hq_team.is_some() => " [HQ]",
        TerritoryMapHitKind::Sector => "",
    };
    let owner_word = match region.owner {
        CgTeam::Axis => "Axis",
        CgTeam::Allies => "Allies",
        CgTeam::Free | CgTeam::Spectator => "Neutral",
    };
    let supply = if region.is_hq_team.is_some() {
        "HQ SUPPLIED"
    } else if region.cut_off {
        "CUT OFF"
    } else if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
        "SUPPLIED"
    } else {
        "UNOWNED"
    };

    let mut lines = vec![
        format!("{name}{kind_badge}"),
        format!("Owner: {owner_word}  |  Supply: {supply}"),
    ];
    if region.points_total > 1 {
        let pts: Vec<String> = overlay
            .capture_points
            .iter()
            .filter(|pt| pt.region_index == region.index)
            .map(|pt| {
                let pt_owner = match pt.owner {
                    CgTeam::Axis => "Axis",
                    CgTeam::Allies => "Allies",
                    CgTeam::Free | CgTeam::Spectator => "Neutral",
                };
                format!("{}: {pt_owner}", pt.name.trim())
            })
            .collect();
        if !pts.is_empty() {
            lines.push(format!("Points: {}", pts.join(", ")));
        } else {
            lines.push(format!(
                "Points: Axis {} / Allies {} (of {})",
                region.points_axis, region.points_allies, region.points_total
            ));
        }
    }
    if region.has_forward_spawn || region.has_rally_point {
        let mut tags = Vec::new();
        if region.has_forward_spawn {
            tags.push("[FWD]");
        }
        if region.has_rally_point {
            tags.push("[RALLY]");
        }
        lines.push(format!("Deploy points: {}", tags.join(" ")));
    }
    match territory_target_deployable(target, viewer_team) {
        Ok(_) => {
            let cta = match target.kind {
                TerritoryMapHitKind::ForwardSpawn => "Click to deploy at Forward Spawn",
                TerritoryMapHitKind::RallyPoint => "Click to deploy at Squad Rally",
                TerritoryMapHitKind::Sector => "Click to deploy here",
            };
            lines.push(cta.to_owned());
        }
        Err(reason) => {
            lines.push(format!("Unavailable: {reason}"));
        }
    }
    lines.join("\n")
}

fn paint_territory_overlay_into(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    overlay: TerritoryMapOverlayRef<'_>,
    now_secs: f64,
    show_labels: bool,
    scratch: &mut MapPaintScratch,
) -> TerritoryOverlayPaintStats {
    let mut stats = TerritoryOverlayPaintStats::default();
    scratch.territory_targets.clear();
    if overlay.regions.is_empty() {
        return stats;
    }
    // Nothing leaves the view shape (#90): region footprints on large `.egw` worlds project far
    // larger than the compass, whose layer painter has no clip of its own. Geometry is clipped to
    // the shape outline, the painter is scissored to its bounds, and on round views node
    // decorations that would cross the rim are culled.
    let Some(clip) = shape.convex_clip() else {
        return stats;
    };
    let painter = &painter.with_clip_rect(shape.bounds());

    // Pass 1: subtle translucent territory zone footprints, clipped to the view.
    for region in overlay.regions {
        let center_w = region.center.truncate();
        let [hx, hy] = region.half_extents_xy;
        if !center_w.is_finite() || !hx.is_finite() || !hy.is_finite() || hx <= 0.0 || hy <= 0.0 {
            continue;
        }
        let corners_world = [
            Vec2::new(center_w.x - hx, center_w.y - hy),
            Vec2::new(center_w.x + hx, center_w.y - hy),
            Vec2::new(center_w.x + hx, center_w.y + hy),
            Vec2::new(center_w.x - hx, center_w.y + hy),
        ];
        let corners = corners_world.map(|w| proj.world_to_screen(w));
        // Clipping (not a centre / corner test) also keeps a region that covers the whole view.
        clip.clip_polygon_into(
            &corners,
            &mut scratch.territory_clipped,
            &mut scratch.territory_clip_tmp,
        );
        if scratch.territory_clipped.len() < 3 {
            continue;
        }
        if region.inactive {
            // Disabled for this round (small-population layout): grey hatched footprint with a
            // dashed outline, so it never reads as a neutral, capturable sector.
            let muted = egui_colors::TEXT_MUTED;
            let poly = scratch.territory_clipped.iter().copied().map(pos).collect();
            let fill = color_with_alpha(muted, 0.06);
            painter.add(egui::Shape::convex_polygon(poly, fill, egui::Stroke::NONE));
            let hatch = egui::Stroke::new(1.0, color_with_alpha(muted, 0.22));
            paint_hatch(painter, &scratch.territory_clipped, hatch);
            let edge = egui::Stroke::new(1.0, color_with_alpha(muted, 0.55));
            for i in 0..corners.len() {
                let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
                if let Some(range) = clip.clip_segment(a, b) {
                    paint_dashed_segment(painter, a, b, range, edge);
                }
            }
            continue;
        }
        let is_active_front = overlay.active_front_index == Some(region.index);
        let owner_col = territory_owner_color(region.owner);
        let fill_alpha = if is_active_front {
            0.20
        } else if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
            0.14
        } else {
            0.08
        };
        let border_col = if region.cut_off {
            egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
        } else if is_active_front || region.contested {
            egui_colors::ACCENT_GOLD
        } else {
            owner_col
        };
        let fill = color_with_alpha(owner_col, fill_alpha);
        let stroke = egui::Stroke::new(
            if is_active_front { 1.4 } else { 0.9 },
            color_with_alpha(border_col, 0.45),
        );
        if corners.iter().all(|&c| clip.contains(c)) {
            // Fully visible: unchanged footprint with its own outline.
            let poly = corners.map(pos).to_vec();
            painter.add(egui::Shape::convex_polygon(poly, fill, stroke));
        } else {
            // Cut by the view: fill the visible part and stroke only the real region edges, never
            // the clip seam along the rim.
            let poly = scratch.territory_clipped.iter().copied().map(pos).collect();
            painter.add(egui::Shape::convex_polygon(poly, fill, egui::Stroke::NONE));
            paint_clipped_outline(
                painter,
                &clip,
                &corners,
                stroke,
                &mut scratch.territory_outline_run,
            );
        }
    }

    // Pass 2: adjacency link lines between connected regions, clipped to the view.
    if !overlay.links.is_empty() {
        let slots = &mut scratch.territory_region_slots;
        slots.clear();
        if let Some(max_idx) = overlay
            .regions
            .iter()
            .filter(|r| r.index < MAX_TERRITORY_INDEX_SLOTS)
            .map(|r| r.index)
            .max()
        {
            slots.resize(max_idx + 1, None);
            for (region_pos, region) in overlay.regions.iter().enumerate() {
                if let Some(slot) = slots.get_mut(region.index) {
                    *slot = Some(region_pos);
                }
            }
        }
        let lookup_region = |idx: usize| -> Option<&TerritoryRegionView> {
            if let Some(&Some(region_pos)) = slots.get(idx) {
                overlay.regions.get(region_pos)
            } else if idx >= slots.len() {
                overlay.regions.iter().find(|r| r.index == idx)
            } else {
                None
            }
        };

        for link in overlay.links {
            let (Some(a), Some(b)) = (lookup_region(link.from), lookup_region(link.to)) else {
                continue;
            };
            if a.inactive || b.inactive {
                continue;
            }
            let pa = proj.world_to_screen(a.center.truncate());
            let pb = proj.world_to_screen(b.center.truncate());
            // Non-finite ends are rejected; links crossing the view between two off-view regions
            // still draw their visible part.
            let Some((t0, t1)) = clip.clip_segment(pa, pb) else {
                continue;
            };
            let style = classify_territory_link(a, b);
            let stroke = territory_link_stroke(style);
            if style == TerritoryLinkStyle::CutOff {
                paint_dashed_segment(painter, pa, pb, (t0, t1), stroke);
            } else {
                painter.line_segment([pos(pa.lerp(pb, t0)), pos(pa.lerp(pb, t1))], stroke);
            }
            stats.links_painted += 1;
        }
    }

    // Pass 3: per-region ownership markers, contested pulses, cut-off badges, and progress bars.
    // Each decoration is culled by its centre plus its reach (stroke included) on round views.
    let fits = |c: egui::Pos2, r: f32| disc_fits_unscissored(shape, c, r);
    for region in overlay.regions {
        let p = pos(proj.world_to_screen(region.center.truncate()));
        if !p.x.is_finite() || !p.y.is_finite() || !shape.contains(p) {
            continue;
        }
        let owner_col = territory_owner_color(region.owner);
        let is_hq = region.is_hq_team.is_some();
        let node_r = if is_hq { 9.0 } else { 7.0 };
        // The marker itself: backing disc (`node_r + 1.6`) plus anti-aliasing.
        if !fits(p, node_r + 2.2) {
            continue;
        }

        if region.inactive {
            // Inactive: muted hollow marker, no hit target (never deployable or capturable), no
            // spawn pips, badges or progress bar.
            let inactive_r = node_r - 1.5;
            painter.circle_filled(
                p,
                inactive_r + 1.6,
                egui::Color32::from_rgba_unmultiplied(10, 14, 10, 170),
            );
            painter.circle_filled(p, inactive_r, egui::Color32::from_gray(58));
            painter.circle_stroke(
                p,
                inactive_r,
                egui::Stroke::new(1.0, color_with_alpha(egui_colors::TEXT_MUTED, 0.8)),
            );
            let d = inactive_r * 0.5;
            painter.line_segment(
                [p + egui::vec2(-d, d), p + egui::vec2(d, -d)],
                egui::Stroke::new(1.2, egui_colors::TEXT_MUTED),
            );
            if show_labels && !region.name.is_empty() {
                let top = egui::pos2(p.x, p.y + inactive_r + 3.0);
                paint_territory_region_label(painter, shape, top, region);
            }
            stats.inactive_regions += 1;
            stats.regions_painted += 1;
            continue;
        }

        if region.contested {
            let urgent_col = priority_accent_color(MapIconPriority::Urgent);
            let (ring_r, ring_a) = objective_pulse_ring(now_secs, true);
            let pulse_r = node_r * (1.0 + ring_r);
            if ring_a > 0.01 && fits(p, pulse_r + 0.8) {
                painter.circle_stroke(
                    p,
                    pulse_r,
                    egui::Stroke::new(1.6, color_with_alpha(urgent_col, ring_a)),
                );
            }
            let breathe = objective_breathe_alpha(now_secs, true);
            if fits(p, node_r + 3.25) {
                painter.circle_stroke(
                    p,
                    node_r + 2.5,
                    egui::Stroke::new(1.5, color_with_alpha(egui_colors::ACCENT_GOLD, breathe)),
                );
            }
            stats.contested_pulses += 1;
        }

        if overlay.active_front_index == Some(region.index) && fits(p, node_r + 4.7) {
            painter.circle_stroke(
                p,
                node_r + 4.0,
                egui::Stroke::new(1.4, egui_colors::ACCENT_GOLD),
            );
        }

        // Dark backing ring + team-colored region marker.
        painter.circle_filled(
            p,
            node_r + 1.6,
            egui::Color32::from_rgba_unmultiplied(10, 14, 10, 215),
        );
        painter.circle_filled(p, node_r, owner_col);
        let rim_stroke = if is_hq {
            egui::Stroke::new(1.6, egui::Color32::WHITE)
        } else if region.contested {
            egui::Stroke::new(1.4, egui_colors::ACCENT_GOLD)
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_black_alpha(210))
        };
        painter.circle_stroke(p, node_r, rim_stroke);

        if is_hq {
            let font = egui::FontId::monospace(7.5);
            paint_fitted_node_text(painter, shape, p, "HQ".to_owned(), font);
        } else if region.points_total > 1 {
            let owned_pts = match region.owner {
                CgTeam::Axis => region.points_axis,
                CgTeam::Allies => region.points_allies,
                CgTeam::Free | CgTeam::Spectator => region.points_axis.max(region.points_allies),
            };
            let text = format!("{owned_pts}/{}", region.points_total);
            paint_fitted_node_text(painter, shape, p, text, egui::FontId::monospace(7.0));
        }

        scratch.territory_targets.push(TerritoryMapTarget {
            region_index: region.index,
            kind: TerritoryMapHitKind::Sector,
            pos: vec(p),
            radius: node_r + 3.0,
            spawn_id: (region.index as u32 + 1).min(64) as u8,
            cut_off: region.cut_off,
            owner: region.owner,
            is_hq_team: region.is_hq_team,
        });

        if region.has_forward_spawn {
            let pip = p + egui::vec2(-(node_r + 2.0), -node_r * 0.55);
            if fits(pip, 3.0) {
                painter.circle_filled(pip, 2.6, egui_colors::ACCENT_GOLD);
                painter.circle_stroke(pip, 2.6, egui::Stroke::new(0.8, egui::Color32::BLACK));
                scratch.territory_targets.push(TerritoryMapTarget {
                    region_index: region.index,
                    kind: TerritoryMapHitKind::ForwardSpawn,
                    pos: vec(pip),
                    radius: 6.5,
                    spawn_id: (u32::from(TERRITORY_FORWARD_SPAWN_ID_BASE) + region.index as u32)
                        .min(128) as u8,
                    cut_off: region.cut_off,
                    owner: region.owner,
                    is_hq_team: region.is_hq_team,
                });
            }
        }
        if region.has_rally_point {
            let pip = p + egui::vec2(-(node_r + 2.0), node_r * 0.55);
            if fits(pip, 3.0) {
                painter.circle_filled(pip, 2.6, egui_colors::ACCENT_COMPATIBLE);
                painter.circle_stroke(pip, 2.6, egui::Stroke::new(0.8, egui::Color32::BLACK));
                scratch.territory_targets.push(TerritoryMapTarget {
                    region_index: region.index,
                    kind: TerritoryMapHitKind::RallyPoint,
                    pos: vec(pip),
                    radius: 6.5,
                    spawn_id: (u32::from(TERRITORY_RALLY_SPAWN_ID_BASE) + region.index as u32)
                        .min(192) as u8,
                    cut_off: region.cut_off,
                    owner: region.owner,
                    is_hq_team: region.is_hq_team,
                });
            }
        }

        let badge_p = p + egui::vec2(node_r * 0.85, -node_r * 0.85);
        if region.cut_off && fits(badge_p, 5.6) {
            let warn_col = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
            painter.circle_filled(
                badge_p,
                5.4,
                egui::Color32::from_rgba_unmultiplied(10, 14, 10, 230),
            );
            painter.circle_filled(badge_p, 4.4, warn_col);
            let font = egui::FontId::monospace(7.5);
            paint_fitted_node_text(painter, shape, badge_p, "!".to_owned(), font);
            stats.cut_off_badges += 1;
        }

        let show_bar = region.contested || (region.progress_pct > 0 && region.progress_pct < 100);
        let mut next_y = p.y + node_r + 3.0;
        if show_bar {
            let bar = territory_progress_bar_rect(egui::pos2(p.x, next_y));
            if fits_unscissored(shape, bar) {
                paint_territory_progress_bar(
                    painter,
                    bar,
                    region.progress_pct,
                    region.capturing_team,
                    region.contested,
                );
                stats.progress_bars += 1;
            }
            next_y += 7.0;
        }

        if show_labels && !region.name.is_empty() {
            paint_territory_region_label(painter, shape, egui::pos2(p.x, next_y), region);
        }

        stats.regions_painted += 1;
    }

    stats
}

/// Strokes the closed outline `corners` (screen space) clipped to `clip`. Runs of consecutive
/// visible edges become one path so corners keep clean joins; the clip seam is never stroked.
fn paint_clipped_outline(
    painter: &egui::Painter,
    clip: &ConvexClip,
    corners: &[Vec2],
    stroke: egui::Stroke,
    run: &mut Vec<egui::Pos2>,
) {
    let n = corners.len();
    // Start on a corner outside the view so no visible run wraps around the end of the loop.
    let Some(start) = corners.iter().position(|&c| !clip.contains(c)) else {
        let points = corners.iter().copied().map(pos).collect();
        painter.add(egui::Shape::closed_line(points, stroke));
        return;
    };
    run.clear();
    for k in 0..n {
        let a = corners[(start + k) % n];
        let b = corners[(start + k + 1) % n];
        let Some((t0, t1)) = clip.clip_segment(a, b) else {
            flush_outline_run(painter, run, stroke);
            continue;
        };
        // A run only continues through an unclipped (inside) corner.
        if run.is_empty() || t0 > 0.0 {
            flush_outline_run(painter, run, stroke);
            run.push(pos(a.lerp(b, t0)));
        }
        run.push(pos(a.lerp(b, t1)));
        if t1 < 1.0 {
            flush_outline_run(painter, run, stroke);
        }
    }
    flush_outline_run(painter, run, stroke);
}

/// Paints and clears one open outline run of [`paint_clipped_outline`].
fn flush_outline_run(painter: &egui::Painter, run: &mut Vec<egui::Pos2>, stroke: egui::Stroke) {
    if run.len() >= 2 {
        painter.add(egui::Shape::line(run.clone(), stroke));
    }
    run.clear();
}

/// White text centred on `at` inside a territory node / badge, skipped on round views when its
/// box would cross the rim.
fn paint_fitted_node_text(
    painter: &egui::Painter,
    shape: MapShape,
    at: egui::Pos2,
    text: String,
    font: egui::FontId,
) {
    let galley = painter.layout_no_wrap(text, font, egui::Color32::WHITE);
    let rect = egui::Align2::CENTER_CENTER.anchor_size(at, galley.size());
    if fits_unscissored(shape, rect) {
        painter.galley(rect.min, galley, egui::Color32::WHITE);
    }
}

/// Dashed `a → b` drawn only over the visible parameter `range` (from
/// [`ConvexClip::clip_segment`]). The dash phase stays anchored at `a`, so dashes do not crawl as
/// the clip window moves with the player.
/// Paints 45° screen-space hatching across the convex screen polygon `poly` (inactive territory
/// regions). Bounded per call so a region covering a 4K view stays cheap.
fn paint_hatch(painter: &egui::Painter, poly: &[Vec2], stroke: egui::Stroke) {
    const SPACING_PX: f32 = 8.0;
    const MAX_LINES: usize = 1024;
    if poly.len() < 3 {
        return;
    }
    let centroid = poly.iter().copied().sum::<Vec2>() / poly.len() as f32;
    let Some(hatch_clip) = ConvexClip::from_convex_polygon(poly, centroid) else {
        return;
    };
    let (lo, hi) = poly.iter().fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(lo, hi), &p| (lo.min(p), hi.max(p)),
    );
    // Lines `x - y = c`, swept across the bounding box.
    let (c0, c1) = (lo.x - hi.y, hi.x - lo.y);
    if !c0.is_finite() || !c1.is_finite() {
        return;
    }
    let mut c = (c0 / SPACING_PX).ceil() * SPACING_PX;
    for _ in 0..MAX_LINES {
        if c > c1 {
            break;
        }
        let a = Vec2::new(lo.y + c, lo.y);
        let b = Vec2::new(hi.y + c, hi.y);
        if let Some((t0, t1)) = hatch_clip.clip_segment(a, b) {
            painter.line_segment([pos(a.lerp(b, t0)), pos(a.lerp(b, t1))], stroke);
        }
        c += SPACING_PX;
    }
}

fn paint_dashed_segment(
    painter: &egui::Painter,
    a: Vec2,
    b: Vec2,
    range: (f32, f32),
    stroke: egui::Stroke,
) {
    const DASH_PX: f32 = 5.0;
    const STEP_PX: f32 = 9.0;
    // Bound per link (a 4K full-screen map diagonal needs ~250).
    const MAX_DASHES: usize = 512;
    let delta = b - a;
    let len = delta.length();
    if !len.is_finite() || len < 1.0 {
        return;
    }
    let dir = delta / len;
    let start = range.0.clamp(0.0, 1.0) * len;
    let end = range.1.clamp(0.0, 1.0) * len;
    let mut dist = (start / STEP_PX).floor() * STEP_PX;
    for _ in 0..MAX_DASHES {
        if dist >= end {
            break;
        }
        let (s, e) = (dist.max(start), (dist + DASH_PX).min(end));
        if e > s {
            painter.line_segment([pos(a + dir * s), pos(a + dir * e)], stroke);
        }
        dist += STEP_PX;
    }
}

/// Screen rect of a region capture progress bar hanging below `top_center`.
fn territory_progress_bar_rect(top_center: egui::Pos2) -> egui::Rect {
    const BAR_W: f32 = 28.0;
    const BAR_H: f32 = 4.5;
    egui::Rect::from_min_size(
        egui::pos2(top_center.x - BAR_W * 0.5, top_center.y),
        egui::vec2(BAR_W, BAR_H),
    )
}

fn paint_territory_progress_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    progress_pct: u8,
    capturing_team: CgTeam,
    contested: bool,
) {
    painter.rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 225),
    );
    let frac = (f32::from(progress_pct.min(100)) / 100.0).clamp(0.0, 1.0);
    if frac > 0.0 {
        let fill_col = match capturing_team {
            CgTeam::Axis | CgTeam::Allies => territory_owner_color(capturing_team),
            CgTeam::Free | CgTeam::Spectator => egui_colors::ACCENT_GOLD,
        };
        let fill_rect =
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * frac, rect.height()));
        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill_col);
    }
    let border_col = if contested {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::BORDER_GUNMETAL
    };
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(0.9, border_col),
        egui::StrokeKind::Inside,
    );
}

fn paint_territory_region_label(
    painter: &egui::Painter,
    shape: MapShape,
    top_center: egui::Pos2,
    region: &TerritoryRegionView,
) {
    let label = if region.name.contains('^') {
        let stripped = etgold_cvar::strip_colors(&region.name);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.len() == stripped.len() {
            stripped
        } else {
            trimmed.to_owned()
        }
    } else {
        let trimmed = region.name.trim();
        if trimmed.is_empty() {
            return;
        }
        trimmed.to_owned()
    };
    let label = if region.inactive {
        format!("{label} (inactive)")
    } else {
        label
    };
    let fg = if region.inactive {
        egui_colors::TEXT_MUTED
    } else if region.cut_off {
        egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
    } else if region.contested {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::TEXT_PARCHMENT
    };
    let galley = painter.layout_no_wrap(label, egui::FontId::proportional(9.5), fg);
    let pad = egui::vec2(3.5, 1.0);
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
    let pill = egui::Rect::from_center_size(center, sz);
    if !fits_unscissored(shape, pill) {
        return;
    }
    painter.rect_filled(
        pill,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 200),
    );
    painter.galley(pill.min + pad, galley, fg);
}

/// Paints the local player's active capture zone progress bar inside `bar_rect` (used by the
/// in-game HUD and expanded command map footer when standing inside a capture zone, #53).
pub fn paint_active_capture_zone_bar(
    painter: &egui::Painter,
    bar_rect: egui::Rect,
    zone: &ActiveCaptureZoneHud,
    now_secs: f64,
) {
    if !bar_rect.width().is_finite()
        || !bar_rect.height().is_finite()
        || bar_rect.width() < 8.0
        || bar_rect.height() < 8.0
    {
        return;
    }

    let accent = if zone.cut_off {
        egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
    } else if zone.contested {
        color_with_alpha(
            egui_colors::ACCENT_GOLD,
            0.55 + 0.45 * objective_breathe_alpha(now_secs, true),
        )
    } else {
        match zone.capturing_team {
            CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.capturing_team),
            CgTeam::Free | CgTeam::Spectator => territory_owner_color(zone.owner),
        }
    };

    painter.rect_filled(
        bar_rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(12, 16, 12, 220),
    );
    painter.rect_stroke(
        bar_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.2, accent),
        egui::StrokeKind::Inside,
    );

    let pad_x = 6.0_f32.min(bar_rect.width() * 0.15);
    let pad_y = 3.0_f32.min(bar_rect.height() * 0.15);
    let title = format!("{} [{}]", zone.region_name.trim(), zone.point_name.trim());
    let status = if zone.cut_off {
        "CUT OFF".to_owned()
    } else if zone.contested {
        format!("CONTESTED {}%", zone.progress_pct.min(100))
    } else if zone.rate_pct_per_sec > 0.1 {
        format!("{}% >>", zone.progress_pct.min(100))
    } else if zone.rate_pct_per_sec < -0.1 {
        format!("<< {}%", zone.progress_pct.min(100))
    } else {
        format!("{}%", zone.progress_pct.min(100))
    };

    let header_y = bar_rect.top() + pad_y + 6.0;
    painter.text(
        egui::pos2(bar_rect.left() + pad_x, header_y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(10.5),
        egui_colors::TEXT_PARCHMENT,
    );
    painter.text(
        egui::pos2(bar_rect.right() - pad_x, header_y),
        egui::Align2::RIGHT_CENTER,
        status,
        egui::FontId::monospace(9.5),
        accent,
    );

    let track_h = 6.0_f32
        .min((bar_rect.height() - pad_y * 2.0) * 0.35)
        .max(2.0);
    let track = egui::Rect::from_min_max(
        egui::pos2(bar_rect.left() + pad_x, bar_rect.bottom() - pad_y - track_h),
        egui::pos2(bar_rect.right() - pad_x, bar_rect.bottom() - pad_y),
    );
    if track.width() > 1.0 && track.height() > 1.0 {
        painter.rect_filled(
            track,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgba_unmultiplied(6, 8, 6, 235),
        );
        let fill_frac = if zone.progress.is_finite() {
            zone.progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if fill_frac > 0.0 {
            let fill_col = match zone.capturing_team {
                CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.capturing_team),
                CgTeam::Free | CgTeam::Spectator => match zone.owner {
                    CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.owner),
                    CgTeam::Free | CgTeam::Spectator => egui_colors::ACCENT_GOLD,
                },
            };
            let fill_rect = egui::Rect::from_min_size(
                track.min,
                egui::vec2(track.width() * fill_frac, track.height()),
            );
            painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill_col);
        }
        painter.rect_stroke(
            track,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(0.8, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Inside,
        );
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
    limbo_command_map_with_territory(
        ui, size, coords, textures, icons, None, None, now_secs, scratch,
    )
}

/// Limbo command map with optional [`TerritoryMapOverlayRef`] and [`ActiveCaptureZoneHud`] bar
/// (#53).
#[allow(clippy::too_many_arguments)]
pub fn limbo_command_map_with_territory(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    territory: Option<TerritoryMapOverlayRef<'_>>,
    active_zone: Option<&ActiveCaptureZoneHud>,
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
    if let Some(overlay) = territory
        && !overlay.regions.is_empty()
    {
        let _ = scratch.paint_territory_overlay(&painter, shape, &proj, overlay, now_secs, true);
    }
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
    if let Some(zone) = active_zone {
        let bar_h = 26.0;
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(
                rect.left() + 6.0,
                (rect.bottom() - bar_h - 6.0).max(rect.top() + 4.0),
            ),
            egui::pos2(rect.right() - 6.0, rect.bottom() - 6.0),
        );
        paint_active_capture_zone_bar(&painter, bar_rect, zone, now_secs);
    }
    let half = FLAGSIZE_NORMAL * 0.5 * (rect.width() / 352.0).max(0.5);
    let viewer_team = icons
        .iter()
        .find(|ic| ic.kind == MapIconKind::LocalPlayer)
        .map_or(CgTeam::Spectator, |ic| ic.team);
    let mut hover_tip: Option<(String, bool)> = None;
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
                hover_tip = Some((
                    format!("Spawn #{spawn_id}: {}\nClick to deploy here", clean.trim()),
                    false,
                ));
            }
        } else if let Some(overlay) = territory
            && let Some(target) = hit_territory_target(&scratch.territory_targets, vec(hp))
        {
            let deployable = territory_target_deployable(target, viewer_team).is_ok();
            let center = pos(target.pos);
            let ring_r = target.radius.max(7.0);
            if deployable {
                let ring_col = match target.kind {
                    TerritoryMapHitKind::ForwardSpawn => egui_colors::ACCENT_GOLD,
                    TerritoryMapHitKind::RallyPoint => egui_colors::ACCENT_COMPATIBLE,
                    TerritoryMapHitKind::Sector => egui_colors::TEXT_PARCHMENT,
                };
                painter.circle_stroke(center, ring_r, egui::Stroke::new(1.6, ring_col));
            } else if target.cut_off {
                let warn = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
                painter.circle_stroke(center, ring_r, egui::Stroke::new(1.6, warn));
                let d = ring_r * 0.55;
                painter.line_segment(
                    [center + egui::vec2(-d, -d), center + egui::vec2(d, d)],
                    egui::Stroke::new(1.4, warn),
                );
                painter.line_segment(
                    [center + egui::vec2(-d, d), center + egui::vec2(d, -d)],
                    egui::Stroke::new(1.4, warn),
                );
            } else {
                painter.circle_stroke(
                    center,
                    ring_r,
                    egui::Stroke::new(1.2, egui_colors::ET_BORDER),
                );
            }
            let tip = format_territory_target_tooltip(overlay, target, viewer_team);
            if !tip.is_empty() {
                hover_tip = Some((tip, target.cut_off && !deployable));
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
            hover_tip = Some((format!("{prefix}{}", clean.trim()), false));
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
    if let Some((tip, cut_off_warn)) = hover_tip {
        let border = if cut_off_warn {
            egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
        } else {
            egui_colors::ET_BORDER
        };
        let _ = response.on_hover_ui(|ui| {
            egui::Frame::new()
                .fill(egui_colors::ET_WINDOW_INGAME_BG)
                .stroke(egui::Stroke::new(1.0, border))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&tip)
                            .monospace()
                            .size(10.5)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
        });
    }
    let click_pos = vec(click?);
    if let Some(id) = hit_spawn(&scratch.flags, click_pos, half) {
        return Some(id);
    }
    if territory.is_some()
        && let Some(target) = hit_territory_target(&scratch.territory_targets, click_pos)
    {
        return territory_target_deployable(target, viewer_team).ok();
    }
    None
}

#[cfg(test)]
mod clip_tests {
    use super::*;
    use etgold_cgame::{TerritoryLinkView, TerritoryMapOverlay, TerritoryPreset};

    /// Compass map radius in pixels (~99 px minimap).
    const COMPASS_R: f32 = 49.5;
    /// Anti-aliasing slack for the containment checks.
    const TOL: f32 = 1.0;

    #[test]
    fn map_shape_fit_helpers() {
        let center = egui::pos2(100.0, 100.0);
        let radius = 50.0;
        let circle = MapShape::Circle { center, radius };
        assert!(circle.contains_disc(center, 50.0));
        assert!(!circle.contains_disc(center + egui::vec2(45.0, 0.0), 6.0));
        assert!(circle.contains_disc(center + egui::vec2(40.0, 0.0), 9.0));
        let small = egui::vec2(20.0, 20.0);
        let inner_box = egui::Rect::from_center_size(center, small);
        let rim_box = egui::Rect::from_center_size(center + egui::vec2(30.0, 30.0), small);
        assert!(circle.contains_rect(inner_box));
        assert!(!circle.contains_rect(rim_box));
        let expected = egui::Rect::from_center_size(center, egui::Vec2::splat(100.0));
        assert_eq!(circle.bounds(), expected);

        let square = MapShape::Rect(expected);
        assert!(square.contains_disc(center + egui::vec2(40.0, 40.0), 10.0));
        assert!(!square.contains_disc(center + egui::vec2(45.0, 0.0), 6.0));
        assert!(square.contains_rect(rim_box));
        assert_eq!(square.bounds(), expected);

        // Round views cannot be scissored, so the whole box must fit; rect views are scissored.
        assert!(!fits_unscissored(circle, rim_box));
        assert!(fits_unscissored(
            square,
            rim_box.translate(egui::vec2(500.0, 0.0))
        ));
        assert!(!disc_fits_unscissored(
            circle,
            center + egui::vec2(48.0, 0.0),
            3.0
        ));

        // Degenerate shapes produce no clip region, so nothing is painted.
        let dot = MapShape::Circle {
            center,
            radius: 0.0,
        };
        assert!(dot.convex_clip().is_none());
        assert!(circle.convex_clip().is_some());
        assert!(square.convex_clip().is_some());
    }

    #[test]
    fn pulse_ring_never_exceeds_its_max() {
        for i in 0..2000 {
            let t = f64::from(i) * 0.005;
            for urgent in [false, true] {
                let (r, _) = objective_pulse_ring(t, urgent);
                assert!(r <= PULSE_RING_MAX + 1e-5, "t {t} r {r}");
            }
        }
    }

    fn region(index: usize, center: Vec2, half: f32) -> TerritoryRegionView {
        TerritoryRegionView {
            index,
            id: format!("r{index}"),
            name: format!("Region {index}"),
            owner: [CgTeam::Axis, CgTeam::Allies, CgTeam::Free][index % 3],
            capturing_team: CgTeam::Axis,
            progress_pct: 40,
            is_hq_team: index.is_multiple_of(7).then_some(CgTeam::Axis),
            cut_off: index % 4 == 1,
            contested: index % 3 == 2,
            has_forward_spawn: index.is_multiple_of(2),
            has_rally_point: index % 2 == 1,
            attackable_by_axis: true,
            attackable_by_allies: true,
            center: center.extend(0.0),
            half_extents_xy: [half, half],
            points_axis: 1,
            points_allies: 1,
            points_total: 3,
            inactive: false,
        }
    }

    fn link(from: usize, to: usize) -> TerritoryLinkView {
        TerritoryLinkView { from, to }
    }

    /// Iron-Valley-scale lattice: 5x5 regions 4000 units apart and 3000-11800 units across, on
    /// a map three times the size of a stock one.
    fn iron_valley_overlay() -> TerritoryMapOverlay {
        let mut regions = Vec::new();
        let mut links = Vec::new();
        for i in 0..25 {
            let grid = Vec2::new((i % 5) as f32 - 2.0, (i / 5) as f32 - 2.0);
            let half = 1500.0 + 1100.0 * (i % 5) as f32;
            regions.push(region(i, grid * 4000.0, half));
            if i % 5 != 4 {
                links.push(link(i, i + 1));
            }
            if i < 20 {
                links.push(link(i, i + 5));
            }
        }
        TerritoryMapOverlay {
            mode: TerritoryPreset::Frontline,
            regions,
            links,
            active_front_index: Some(12),
            ..Default::default()
        }
    }

    fn compass_shapes() -> [MapShape; 2] {
        let center = egui::pos2(120.0, 120.0);
        let radius = COMPASS_R;
        let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(radius * 2.0));
        [MapShape::Circle { center, radius }, MapShape::Rect(rect)]
    }

    /// `CG_DrawAutoMap` projection at the default `cg_automapZoom` (regions ~90-350 px wide).
    fn compass_projection(shape: MapShape, player: Vec2, yaw: f32) -> MapProjection {
        let (mins, maxs) = (Some("-12288 12288"), Some("12288 -12288"));
        let coords = MapCoords::from_worldspawn(mins, maxs).unwrap();
        let center = vec(shape.center());
        let size = Vec2::splat(COMPASS_R * 2.0);
        MapProjection::automap(&coords, center, size, player, 5.159, yaw, false)
    }

    /// Paints the overlay on an unclipped layer painter, exactly like the compass does.
    fn paint_on_layer(
        ctx: &egui::Context,
        shape: MapShape,
        proj: &MapProjection,
        overlay: &TerritoryMapOverlay,
        now_secs: f64,
    ) -> (Vec<egui::epaint::ClippedShape>, TerritoryOverlayPaintStats) {
        let mut stats = TerritoryOverlayPaintStats::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            stats = paint_territory_overlay(&painter, shape, proj, overlay, now_secs, true);
        });
        output.textures_delta.clear();
        (output.shapes, stats)
    }

    fn point_inside(shape: MapShape, p: egui::Pos2) -> bool {
        match shape {
            MapShape::Circle { center, radius } => p.distance(center) <= radius + TOL,
            MapShape::Rect(r) => r.expand(TOL).contains(p),
        }
    }

    /// Geometry (fills, outlines, links) must be inside the shape itself; decorations (discs,
    /// boxes, text) only on round views, since rect views are scissored.
    fn assert_shape_inside(shape: MapShape, s: &egui::Shape) {
        let round = matches!(shape, MapShape::Circle { .. });
        let corners = |r: egui::Rect| [r.min, r.max, r.left_bottom(), r.right_top()];
        match s {
            egui::Shape::Vec(v) => {
                for s in v {
                    assert_shape_inside(shape, s);
                }
            }
            egui::Shape::Path(path) => {
                for &p in &path.points {
                    assert!(point_inside(shape, p), "path {p:?} escapes");
                }
            }
            egui::Shape::LineSegment { points, .. } => {
                for &p in points {
                    assert!(point_inside(shape, p), "line {p:?} escapes");
                }
            }
            egui::Shape::Circle(c) if round => {
                let reach = c.radius + c.stroke.width * 0.5 - TOL;
                assert!(shape.contains_disc(c.center, reach), "disc {c:?}");
            }
            egui::Shape::Rect(r) if round => {
                for p in corners(r.rect) {
                    assert!(point_inside(shape, p), "box {r:?}");
                }
            }
            egui::Shape::Text(t) if round => {
                let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                for p in corners(rect) {
                    assert!(point_inside(shape, p), "text {rect:?}");
                }
            }
            _ => {}
        }
    }

    #[test]
    fn territory_overlay_never_leaves_the_compass() {
        let overlay = iron_valley_overlay();
        let ctx = egui::Context::default();
        let players = [
            Vec2::ZERO,
            Vec2::new(1700.0, -900.0),
            Vec2::new(-2300.0, 2100.0),
        ];
        let mut fills = 0usize;
        for shape in compass_shapes() {
            let bounds = shape.bounds().expand(0.01);
            let mut painted = 0usize;
            for yaw in [0.0_f32, 33.0, 90.0, 200.0, 315.0] {
                for player in players {
                    let proj = compass_projection(shape, player, yaw);
                    for t in [0.3, 1.1] {
                        let (shapes, stats) = paint_on_layer(&ctx, shape, &proj, &overlay, t);
                        painted += stats.regions_painted;
                        for clipped in &shapes {
                            let scissor = clipped.clip_rect;
                            assert!(bounds.contains_rect(scissor), "scissor {scissor:?}");
                            assert_shape_inside(shape, &clipped.shape);
                            if let egui::Shape::Path(path) = &clipped.shape
                                && path.fill != egui::Color32::TRANSPARENT
                            {
                                fills += 1;
                            }
                        }
                    }
                }
            }
            assert!(painted > 0, "no region markers painted on {shape:?}");
        }
        assert!(fills > 0, "no region footprints painted");
    }

    #[test]
    fn territory_overlay_scratch_reuses_buffers_and_handles_sparse_indices() {
        let mut overlay = iron_valley_overlay();
        // Add a region above `MAX_TERRITORY_INDEX_SLOTS` and link to it to verify the safe
        // fallback path never panics or OOMs on untrusted / sparse indices.
        overlay
            .regions
            .push(region(500, Vec2::new(0.0, 0.0), 1500.0));
        overlay.links.push(link(12, 500));

        let ctx = egui::Context::default();
        let shape = compass_shapes()[0];
        let proj = compass_projection(shape, Vec2::ZERO, 0.0);
        let mut scratch = MapPaintScratch::default();

        for frame in 0..2 {
            let mut stats = TerritoryOverlayPaintStats::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let painter = ui.ctx().layer_painter(egui::LayerId::background());
                stats = scratch.paint_territory_overlay(
                    &painter,
                    shape,
                    &proj,
                    overlay.as_overlay_ref(),
                    0.5 + f64::from(frame) * 0.1,
                    true,
                );
            });
            output.textures_delta.clear();
            assert!(stats.regions_painted > 0);
            assert!(stats.links_painted > 0);
        }
        assert!(scratch.territory_region_slots.len() <= MAX_TERRITORY_INDEX_SLOTS);
        assert!(scratch.territory_clipped.capacity() >= 3);
    }

    #[test]
    fn compass_circle_outline_and_mesh_cache_reuse_across_frames() {
        let ctx = egui::Context::default();
        let shape = compass_shapes()[0];
        let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        let proj0 = compass_projection(shape, Vec2::ZERO, 0.0);
        let proj1 = compass_projection(shape, Vec2::ZERO, 45.0);
        let textures = MapTextures {
            levelshot: Some(egui::TextureId::Managed(7)),
            ..Default::default()
        };
        let mut scratch = MapPaintScratch::default();

        let paint = |scratch: &mut MapPaintScratch, proj: &MapProjection, s: MapShape| {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let painter = ui.ctx().layer_painter(egui::LayerId::background());
                paint_map_background(&painter, s, proj, Some(&coords), &textures, 1.0, scratch);
            });
            output.textures_delta.clear();
            output.shapes.len()
        };

        // Frame 1 builds the 64-vertex circle outline and levelshot mesh once.
        assert_eq!(paint(&mut scratch, &proj0, shape), 2);
        assert_eq!(scratch.bg_outline_rebuilds, 1);
        assert_eq!(scratch.bg_tex_mesh_rebuilds, 1);
        assert_eq!(scratch.bg_outline.len(), CIRCLE_SEGMENTS);

        // Frame 2 with identical pose reuses both cached meshes without rebuilding.
        assert_eq!(paint(&mut scratch, &proj0, shape), 2);
        assert_eq!(scratch.bg_outline_rebuilds, 1);
        assert_eq!(scratch.bg_tex_mesh_rebuilds, 1);

        // Frame 3 rotating the compass keeps the 64-vertex circle outline cached and only updates
        // the textured mesh in place.
        assert_eq!(paint(&mut scratch, &proj1, shape), 2);
        assert_eq!(scratch.bg_outline_rebuilds, 1);
        assert_eq!(scratch.bg_tex_mesh_rebuilds, 2);

        // Frame 4 changing radius invalidates both outline and mesh caches.
        let bigger = MapShape::Circle {
            center: shape.center(),
            radius: COMPASS_R + 10.0,
        };
        assert_eq!(paint(&mut scratch, &proj1, bigger), 2);
        assert_eq!(scratch.bg_outline_rebuilds, 2);
        assert_eq!(scratch.bg_tex_mesh_rebuilds, 3);
    }

    #[test]
    fn inactive_regions_paint_muted_without_links_or_hit_targets() {
        let mut live = region(1, Vec2::new(-1000.0, 0.0), 500.0);
        live.owner = CgTeam::Axis;
        live.cut_off = false;
        let mut radar = region(3, Vec2::new(1000.0, 0.0), 500.0);
        radar.inactive = true;
        let overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Territory,
            regions: vec![live, radar],
            links: vec![link(1, 3)],
            ..Default::default()
        };

        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(352.0, 352.0));
        let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        let proj = MapProjection::full_map(&coords, Vec2::ZERO, Vec2::splat(352.0));
        let mut scratch = MapPaintScratch::default();
        let mut stats = TerritoryOverlayPaintStats::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            stats = scratch.paint_territory_overlay(
                &painter,
                MapShape::Rect(rect),
                &proj,
                overlay.as_overlay_ref(),
                0.5,
                true,
            );
        });
        output.textures_delta.clear();

        assert_eq!(stats.regions_painted, 2);
        assert_eq!(stats.inactive_regions, 1);
        assert_eq!(stats.links_painted, 0);
        assert!(
            scratch
                .territory_targets
                .iter()
                .all(|t| t.region_index != 3)
        );
    }

    #[test]
    fn limbo_territory_node_and_pip_hit_testing_rejects_cutoff_and_formats_tooltip() {
        use etgold_cgame::CapturePointView;
        use glam::Vec3;

        let overlay = TerritoryMapOverlay {
            mode: TerritoryPreset::Territory,
            regions: vec![
                TerritoryRegionView {
                    index: 0,
                    id: "millford".to_owned(),
                    name: "Millford Crossing".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    progress_pct: 100,
                    is_hq_team: None,
                    cut_off: false,
                    contested: false,
                    has_forward_spawn: true,
                    has_rally_point: true,
                    attackable_by_axis: false,
                    attackable_by_allies: true,
                    center: Vec3::new(-1000.0, 0.0, 0.0),
                    half_extents_xy: [500.0, 500.0],
                    points_axis: 1,
                    points_allies: 1,
                    points_total: 2,
                    inactive: false,
                },
                TerritoryRegionView {
                    index: 1,
                    id: "outpost".to_owned(),
                    name: "Isolated Outpost".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    progress_pct: 100,
                    is_hq_team: None,
                    cut_off: true,
                    contested: false,
                    has_forward_spawn: true,
                    has_rally_point: false,
                    attackable_by_axis: false,
                    attackable_by_allies: true,
                    center: Vec3::new(1000.0, 0.0, 0.0),
                    half_extents_xy: [500.0, 500.0],
                    points_axis: 1,
                    points_allies: 0,
                    points_total: 1,
                    inactive: false,
                },
            ],
            capture_points: vec![
                CapturePointView {
                    region_index: 0,
                    point_index: 0,
                    name: "A".to_owned(),
                    owner: CgTeam::Axis,
                    capturing_team: CgTeam::Axis,
                    base_progress_pct: 100.0,
                    rate_pct_per_sec: 0.0,
                    stamp_ms: 0,
                    origin: Vec3::new(-1100.0, 0.0, 0.0),
                    radius: 256.0,
                },
                CapturePointView {
                    region_index: 0,
                    point_index: 1,
                    name: "B".to_owned(),
                    owner: CgTeam::Allies,
                    capturing_team: CgTeam::Allies,
                    base_progress_pct: 100.0,
                    rate_pct_per_sec: 0.0,
                    stamp_ms: 0,
                    origin: Vec3::new(-900.0, 0.0, 0.0),
                    radius: 256.0,
                },
            ],
            ..Default::default()
        };

        let ctx = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(352.0, 352.0));
        let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
        let proj = MapProjection::full_map(&coords, Vec2::ZERO, Vec2::splat(352.0));
        let mut scratch = MapPaintScratch::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            let _ = scratch.paint_territory_overlay(
                &painter,
                MapShape::Rect(rect),
                &proj,
                overlay.as_overlay_ref(),
                0.5,
                true,
            );
        });
        output.textures_delta.clear();

        // Expect 2 sectors + 2 forward spawns + 1 rally point = 5 interactive targets.
        assert_eq!(scratch.territory_targets.len(), 5);

        let fwd = scratch
            .territory_targets
            .iter()
            .copied()
            .find(|t| t.region_index == 0 && t.kind == TerritoryMapHitKind::ForwardSpawn)
            .expect("millford fwd pip");
        let rally = scratch
            .territory_targets
            .iter()
            .copied()
            .find(|t| t.region_index == 0 && t.kind == TerritoryMapHitKind::RallyPoint)
            .expect("millford rally pip");
        let cut_sector = scratch
            .territory_targets
            .iter()
            .copied()
            .find(|t| t.region_index == 1 && t.kind == TerritoryMapHitKind::Sector)
            .expect("outpost cut-off sector");

        // Hit-testing prioritizes [FWD] and [RALLY] pips over the parent sector center.
        assert_eq!(
            hit_territory_target(&scratch.territory_targets, fwd.pos),
            Some(fwd)
        );
        assert_eq!(
            hit_territory_target(&scratch.territory_targets, rally.pos),
            Some(rally)
        );
        assert_eq!(
            territory_target_deployable(fwd, CgTeam::Axis),
            Ok(TERRITORY_FORWARD_SPAWN_ID_BASE)
        );
        assert_eq!(
            territory_target_deployable(rally, CgTeam::Axis),
            Ok(TERRITORY_RALLY_SPAWN_ID_BASE)
        );
        // Cut-off sector is rejected for deployment with an explanatory tooltip.
        assert!(territory_target_deployable(cut_sector, CgTeam::Axis).is_err());

        let fwd_tip = format_territory_target_tooltip(overlay.as_overlay_ref(), fwd, CgTeam::Axis);
        assert!(fwd_tip.contains("Millford Crossing [FWD SPAWN]"));
        assert!(fwd_tip.contains("Supply: SUPPLIED"));
        assert!(fwd_tip.contains("Points: A: Axis, B: Allies"));
        assert!(fwd_tip.contains("Click to deploy at Forward Spawn"));

        let cut_tip =
            format_territory_target_tooltip(overlay.as_overlay_ref(), cut_sector, CgTeam::Axis);
        assert!(cut_tip.contains("Supply: CUT OFF"));
        assert!(cut_tip.contains("Unavailable: Cut off from HQ supply"));
    }
}
