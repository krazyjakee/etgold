//! Map texture cache, clip shape geometry, scratch buffers, and background painting.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use bevy_egui::{EguiContexts, egui};
use glam::Vec2;

use super::super::projection::{ConvexClip, MapProjection, clip_to_unit_uv_into};
use super::super::{CommandMapData, MapCoords};
use super::territory::TerritoryMapTarget;
use crate::ui::theme::egui_colors;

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
pub(in crate::ui::command_map) const CIRCLE_SEGMENTS: usize = 64;

/// Unit circle `(cos, sin)` for the map outline, computed once.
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

/// Reusable per-view buffers for [`paint_map_background`], [`super::paint_map_icons`] and
/// [`super::paint_territory_overlay`].
#[derive(Debug, Default)]
pub struct MapPaintScratch {
    bg_outline_key: Option<MapShapeKey>,
    pub(super) bg_outline: Vec<egui::Pos2>,
    bg_mask_key: Option<(MapShapeKey, u8)>,
    bg_mask_mesh: Option<Arc<egui::Mesh>>,
    bg_tex_key: Option<BgTexKey>,
    bg_tex_mesh: Option<Arc<egui::Mesh>>,
    bg_tex_empty: bool,
    uv_poly: Vec<(Vec2, Vec2)>,
    clipped: Vec<(Vec2, Vec2)>,
    clip_tmp: Vec<(Vec2, Vec2)>,
    pub(super) order: Vec<u32>,
    pub(super) labels: Vec<(u32, egui::Pos2, f32)>,
    pub(super) occupied: Vec<egui::Rect>,
    pub(super) territory_region_slots: Vec<Option<usize>>,
    pub(super) territory_clipped: Vec<Vec2>,
    pub(super) territory_clip_tmp: Vec<Vec2>,
    pub(super) territory_outline_run: Vec<egui::Pos2>,
    /// Spawn flag screen positions of the last [`super::paint_map_icons`] call.
    pub flags: Vec<(u8, Vec2)>,
    /// Interactive territory sector nodes, `[FWD]` pips, and `[RALLY]` pips from the last
    /// [`super::paint_territory_overlay`] call.
    pub territory_targets: Vec<TerritoryMapTarget>,
    #[cfg(test)]
    pub(super) bg_outline_rebuilds: u64,
    #[cfg(test)]
    pub(super) bg_tex_mesh_rebuilds: u64,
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
    pub(in crate::ui::command_map) fn polygon(self) -> Vec<egui::Pos2> {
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

/// Whether a decoration with screen box `rect` may be painted on a `shape` view: rect views
/// are scissored to the shape, round ones cannot be, so the box must sit inside the rim.
pub(super) fn fits_unscissored(shape: MapShape, rect: egui::Rect) -> bool {
    matches!(shape, MapShape::Rect(_)) || shape.contains_rect(rect)
}

/// Disc variant of [`fits_unscissored`]: a decoration reaching `r` pixels around `p`.
pub(super) fn disc_fits_unscissored(shape: MapShape, p: egui::Pos2, r: f32) -> bool {
    matches!(shape, MapShape::Rect(_)) || shape.contains_disc(p, r)
}

/// Team accent colour.
#[must_use]
pub fn team_color(team: etgold_cgame::Team) -> egui::Color32 {
    match team {
        etgold_cgame::Team::Axis => egui_colors::ACCENT_CRIMSON,
        etgold_cgame::Team::Allies => egui_colors::ACCENT_ALLIES,
        etgold_cgame::Team::Spectator | etgold_cgame::Team::Free => egui_colors::TEXT_MUTED,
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
