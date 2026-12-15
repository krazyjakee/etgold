//! [`SkyCeilingMap`]: per-column roof / ground heights rasterized from the BSP, its GPU
//! heightfield texture, and the viewer-centred precipitation clip volume built from it.

use std::sync::atomic::{AtomicU64, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspMap, FaceType};
use etgold_physics::{
    CONTENTS_AREAPORTAL, CONTENTS_CLUSTERPORTAL, CONTENTS_DETAIL, CONTENTS_FOG, CONTENTS_JUMPPAD,
    CONTENTS_LAVA, CONTENTS_MONSTERCLIP, CONTENTS_ORIGIN, CONTENTS_PLAYERCLIP, CONTENTS_SLIME,
    CONTENTS_SOLID, CONTENTS_TELEPORTER, CONTENTS_TRANSLUCENT, CONTENTS_TRIGGER, CONTENTS_WATER,
    SURF_NODRAW, SURF_NONSOLID, SURF_SKY,
};
use etgold_shader::ShaderLibrary;

use super::{WeatherConfig, effective_spawn_radius};
use crate::render::coords::et_to_bevy_pos;
use crate::render::lighting::f32_to_f16_bits;

/// Default horizontal cell size (world units) for [`SkyCeilingMap`].
pub const DEFAULT_SKY_CELL_SIZE: f32 = 16.0;

/// Non-roof volume content flags (liquids, fog, clips, portals, triggers, origins).
const CONTENTS_NON_ROOF_VOLUME: i32 = (CONTENTS_LAVA
    | CONTENTS_SLIME
    | CONTENTS_WATER
    | CONTENTS_FOG
    | CONTENTS_AREAPORTAL
    | CONTENTS_PLAYERCLIP
    | CONTENTS_MONSTERCLIP
    | CONTENTS_TELEPORTER
    | CONTENTS_JUMPPAD
    | CONTENTS_CLUSTERPORTAL
    | CONTENTS_ORIGIN
    | CONTENTS_TRIGGER) as i32;
/// Detail / translucent content flags commonly set on opaque W:ET roof / shed brushwork.
pub(super) const CONTENTS_DETAIL_OR_TRANS: i32 = (CONTENTS_DETAIL | CONTENTS_TRANSLUCENT) as i32;
/// Minimum horizontal footprint (Quake units) for a face to shelter columns below it; tiny
/// caps such as lamppost tops or thin fence posts smaller than this on both XZ axes are skipped.
const MIN_CEILING_FACE_SPAN: f32 = 24.0;

/// Monotonic revision generator for [`SkyCeilingMap`] instances so GPU uploaders can deduplicate
/// texture builds across systems (`refresh_visual_lab_map_assets_system` and `tick_weather_particles`).
static NEXT_CEILING_REVISION: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_ceiling_revision() -> u64 {
    NEXT_CEILING_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Pre-filtered roof-eligible `.egw` collision brush entry with cached Bevy XZ bounds.
#[derive(Debug, Clone, Copy)]
struct EgwCeilingBrushBounds {
    brush_index: usize,
    b_min_x: f32,
    b_max_x: f32,
    b_min_z: f32,
    b_max_z: f32,
    et_z0: f32,
    et_z1: f32,
}

/// Pre-filtered index of roof-eligible `.egw` solid collision brushes with cached Bevy XZ bounds
/// so camera-local [`SkyCeilingMap`] recenter passes skip non-roof brushes and reject out-of-window
/// brushes cheaply without rescanning the full manifest brush list.
#[derive(Debug, Clone, Default)]
pub struct EgwCeilingBrushIndex {
    entries: Vec<EgwCeilingBrushBounds>,
}

impl EgwCeilingBrushIndex {
    /// Filters `brushes` down to finite solid roof-eligible brushes whose horizontal footprint
    /// meets [`MIN_CEILING_FACE_SPAN`] and caches their Bevy XZ / ET Z bounds.
    #[must_use]
    pub fn from_brushes(brushes: &[etgold_bsp::EgwCollisionBrush]) -> Self {
        let non_roof_mask = CONTENTS_NON_ROOF_VOLUME as u32;
        let mut entries = Vec::with_capacity(brushes.len() / 2);
        for (brush_index, brush) in brushes.iter().enumerate() {
            if (brush.contents & CONTENTS_SOLID) == 0 || (brush.contents & non_roof_mask) != 0 {
                continue;
            }
            let [mx0, my0, mz0] = brush.mins;
            let [mx1, my1, mz1] = brush.maxs;
            if !mx0.is_finite()
                || !my0.is_finite()
                || !mz0.is_finite()
                || !mx1.is_finite()
                || !my1.is_finite()
                || !mz1.is_finite()
            {
                continue;
            }
            let (et_x0, et_x1) = (mx0.min(mx1), mx0.max(mx1));
            let (et_y0, et_y1) = (my0.min(my1), my0.max(my1));
            let (et_z0, et_z1) = (mz0.min(mz1), mz0.max(mz1));
            if (et_x1 - et_x0) < MIN_CEILING_FACE_SPAN && (et_y1 - et_y0) < MIN_CEILING_FACE_SPAN {
                continue;
            }
            // Convert ET Z-up XY bounds to Bevy Y-up XZ (`bevy_x = et_x`, `bevy_z = -et_y`).
            entries.push(EgwCeilingBrushBounds {
                brush_index,
                b_min_x: et_x0,
                b_max_x: et_x1,
                b_min_z: -et_y1,
                b_max_z: -et_y0,
                et_z0,
                et_z1,
            });
        }
        Self { entries }
    }
}

/// 2D horizontal ceiling-height map in Bevy **Y-up** `(X, Z)` coordinates computed from
/// BSP solid surface heights so falling rain/snow clips cleanly under roofs, bunkers, and bridges.
#[derive(Resource, Debug, Clone)]
pub struct SkyCeilingMap {
    origin_x: f32,
    origin_z: f32,
    cell_size: f32,
    width: usize,
    depth: usize,
    /// Monotonic non-zero revision identifying this ceiling map's contents.
    revision: u64,
    /// Highest non-sky solid surface Y (Bevy Y-up) per `(gx, gz)` column, or `f32::NEG_INFINITY`.
    heights: Vec<f32>,
    /// Highest downward-facing solid surface Y (ceiling / roof underside) per column, or
    /// `f32::NEG_INFINITY` when nothing overhangs the column. Everything at or below it is under
    /// a roof, including the ceiling itself, even when the roof's top face was never drawn
    /// (`common/caulk`) and [`Self::heights`] therefore only reaches the ceiling.
    undersides: Vec<f32>,
}

impl Default for SkyCeilingMap {
    fn default() -> Self {
        Self::empty()
    }
}

impl SkyCeilingMap {
    /// Creates an empty sky-ceiling map (no sheltering geometry).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            origin_x: 0.0,
            origin_z: 0.0,
            cell_size: DEFAULT_SKY_CELL_SIZE,
            width: 0,
            depth: 0,
            revision: next_ceiling_revision(),
            heights: Vec::new(),
            undersides: Vec::new(),
        }
    }

    /// Creates a sky-ceiling map directly from bounds and precomputed height cells
    /// (useful for deterministic unit tests and procedural worlds).
    #[must_use]
    pub fn from_grid(
        origin_x: f32,
        origin_z: f32,
        cell_size: f32,
        width: usize,
        depth: usize,
        heights: Vec<f32>,
    ) -> Self {
        let cell_size = cell_size.max(1.0);
        let expected = width.saturating_mul(depth);
        let mut normalized = heights;
        normalized.resize(expected, f32::NEG_INFINITY);
        Self {
            origin_x,
            origin_z,
            cell_size,
            width,
            depth,
            revision: next_ceiling_revision(),
            heights: normalized,
            undersides: vec![f32::NEG_INFINITY; expected],
        }
    }

    /// Computes a camera-local [`SkyCeilingMap`] over `[center_bevy_xz - half_extent,
    /// center_bevy_xz + half_extent]` from an `.egw` world's solid collision brushes (building
    /// roofs, walls, overhangs, bunkers, bridges).
    ///
    /// Leaves a 2-cell open-sky border around the perimeter so clamped GPU lookups outside the
    /// local window resolve as open sky instead of smearing a boundary roof into the distance.
    #[must_use]
    pub fn from_egw_brushes_window(
        brushes: &[etgold_bsp::EgwCollisionBrush],
        center_bevy_xz: Vec2,
        half_extent: f32,
        cell_size: f32,
    ) -> Self {
        let index = EgwCeilingBrushIndex::from_brushes(brushes);
        Self::from_egw_brush_index_window(brushes, &index, center_bevy_xz, half_extent, cell_size)
    }

    /// Like [`Self::from_egw_brushes_window`], reusing a pre-filtered [`EgwCeilingBrushIndex`]
    /// so repeated camera-local recenters skip non-roof brushes and out-of-window bounds checks.
    #[must_use]
    pub fn from_egw_brush_index_window(
        brushes: &[etgold_bsp::EgwCollisionBrush],
        index: &EgwCeilingBrushIndex,
        center_bevy_xz: Vec2,
        half_extent: f32,
        cell_size: f32,
    ) -> Self {
        let cell_size = cell_size.max(4.0);
        let half_extent = half_extent.max(cell_size * 8.0);
        let side = (((half_extent * 2.0) / cell_size).round().max(16.0) as usize).min(512);
        let snapped_cx = (center_bevy_xz.x / cell_size).round() * cell_size;
        let snapped_cz = (center_bevy_xz.y / cell_size).round() * cell_size;
        let half_w = (side as f32 * 0.5) * cell_size;
        let origin_x = snapped_cx - half_w;
        let origin_z = snapped_cz - half_w;
        let max_x = origin_x + side as f32 * cell_size;
        let max_z = origin_z + side as f32 * cell_size;

        let mut heights = vec![f32::NEG_INFINITY; side * side];
        let mut undersides = vec![f32::NEG_INFINITY; side * side];
        let min_cell = 2usize;
        let max_cell = side.saturating_sub(3);

        for entry in &index.entries {
            if entry.b_max_x < origin_x
                || entry.b_min_x > max_x
                || entry.b_max_z < origin_z
                || entry.b_min_z > max_z
            {
                continue;
            }
            let Some(brush) = brushes.get(entry.brush_index) else {
                continue;
            };
            let gx0 = (((entry.b_min_x - origin_x) / cell_size).floor() as isize)
                .clamp(min_cell as isize, max_cell as isize) as usize;
            let gx1 = (((entry.b_max_x - origin_x) / cell_size).ceil() as isize)
                .clamp(min_cell as isize, max_cell as isize) as usize;
            let gz0 = (((entry.b_min_z - origin_z) / cell_size).floor() as isize)
                .clamp(min_cell as isize, max_cell as isize) as usize;
            let gz1 = (((entry.b_max_z - origin_z) / cell_size).ceil() as isize)
                .clamp(min_cell as isize, max_cell as isize) as usize;

            let axial = brush.planes.is_empty();
            for gz in gz0..=gz1 {
                let bevy_z = origin_z + (gz as f32 + 0.5) * cell_size;
                if bevy_z < entry.b_min_z || bevy_z > entry.b_max_z {
                    continue;
                }
                let et_y = -bevy_z;
                let row = gz * side;
                for gx in gx0..=gx1 {
                    let et_x = origin_x + (gx as f32 + 0.5) * cell_size;
                    if et_x < entry.b_min_x || et_x > entry.b_max_x {
                        continue;
                    }
                    let (z_lo, z_hi) = if axial {
                        (entry.et_z0, entry.et_z1)
                    } else {
                        let mut lo = entry.et_z0;
                        let mut hi = entry.et_z1;
                        let mut inside = true;
                        for plane in &brush.planes {
                            let [nx, ny, nz] = plane.normal;
                            let rhs = plane.dist - (nx * et_x + ny * et_y);
                            if nz.abs() < 1e-5 {
                                if rhs < -0.05 {
                                    inside = false;
                                    break;
                                }
                            } else if nz > 0.0 {
                                hi = hi.min(rhs / nz);
                            } else {
                                lo = lo.max(rhs / nz);
                            }
                            if hi < lo - 0.05 {
                                inside = false;
                                break;
                            }
                        }
                        if !inside || hi < lo {
                            continue;
                        }
                        (lo, hi)
                    };
                    let idx = row + gx;
                    if z_hi > heights[idx] {
                        heights[idx] = z_hi;
                    }
                    if z_hi - z_lo > 1.0 && z_lo > undersides[idx] {
                        undersides[idx] = z_lo;
                    }
                }
            }
        }

        Self {
            origin_x,
            origin_z,
            cell_size,
            width: side,
            depth: side,
            revision: next_ceiling_revision(),
            heights,
            undersides,
        }
    }

    /// Computes a [`SkyCeilingMap`] from an IBSP v47 [`BspMap`] by rasterizing all opaque
    /// non-sky world surfaces into Bevy `(X, Z)` columns and recording the highest roof/ground
    /// elevation `Y` per cell.
    #[cfg(test)]
    #[must_use]
    pub fn from_bsp(map: &BspMap, cell_size: f32) -> Self {
        Self::from_bsp_with_shaders(map, None, cell_size)
    }

    /// Computes a [`SkyCeilingMap`] from `map`, optionally consulting `shaders` so opaque roofs
    /// authored with `surfaceparm trans` or `SURF_NONSOLID` (e.g. Radar's wooden sheds and
    /// `misc_model` roofs) shelter interiors while alpha-cutout foliage, grates, glass, decals,
    /// and sky/volume brushes are excluded.
    #[must_use]
    pub fn from_bsp_with_shaders(
        map: &BspMap,
        shaders: Option<&ShaderLibrary>,
        cell_size: f32,
    ) -> Self {
        let Some(world) = map.models.first() else {
            return Self::empty();
        };

        let cell_size = cell_size.max(4.0);
        let min_bevy = et_to_bevy_pos(world.mins);
        let max_bevy = et_to_bevy_pos(world.maxs);

        let origin_x = min_bevy.x.min(max_bevy.x);
        let max_x = min_bevy.x.max(max_bevy.x);
        let origin_z = min_bevy.z.min(max_bevy.z);
        let max_z = min_bevy.z.max(max_bevy.z);

        let width = (((max_x - origin_x) / cell_size).ceil().max(1.0) as usize).min(2048);
        let depth = (((max_z - origin_z) / cell_size).ceil().max(1.0) as usize).min(2048);
        let mut ceiling = Self {
            origin_x,
            origin_z,
            cell_size,
            width,
            depth,
            revision: next_ceiling_revision(),
            heights: vec![f32::NEG_INFINITY; width * depth],
            undersides: vec![f32::NEG_INFINITY; width * depth],
        };

        let skip_shader: Vec<bool> = map
            .shaders
            .iter()
            .map(|sh| should_skip_ceiling_shader(sh, shaders))
            .collect();

        // Map inline brush submodels (`*1..`) to their world entity origin and skip dynamic movers
        // (doors, trains, vehicles) so moving brush submodels do not bake static phantom roofs.
        let mut face_offsets: Vec<Option<glam::Vec3>> =
            vec![Some(glam::Vec3::ZERO); map.faces.len()];
        if map.models.len() > 1 {
            let mut submodel_placement: std::collections::HashMap<usize, Option<glam::Vec3>> =
                std::collections::HashMap::new();
            for ent in &map.entities {
                let Some(idx) = ent.inline_model_index() else {
                    continue;
                };
                if idx == 0 {
                    continue;
                }
                let class = ent.classname().unwrap_or("");
                let is_mover = class.eq_ignore_ascii_case("script_mover")
                    || class.eq_ignore_ascii_case("func_train")
                    || class.eq_ignore_ascii_case("func_plat")
                    || class.eq_ignore_ascii_case("func_bobbing")
                    || class.eq_ignore_ascii_case("func_pendulum")
                    || class.to_ascii_lowercase().starts_with("func_door");
                let placement = if is_mover {
                    None
                } else {
                    Some(
                        ent.origin()
                            .filter(|o| o.is_finite())
                            .unwrap_or(glam::Vec3::ZERO),
                    )
                };
                submodel_placement.entry(idx).or_insert(placement);
            }
            for (model_idx, model) in map.models.iter().enumerate().skip(1) {
                let Ok(first_face) = usize::try_from(model.first_face) else {
                    continue;
                };
                let Ok(num_faces) = usize::try_from(model.num_faces) else {
                    continue;
                };
                let placement = submodel_placement
                    .get(&model_idx)
                    .copied()
                    .unwrap_or(Some(glam::Vec3::ZERO));
                let end = first_face.saturating_add(num_faces).min(face_offsets.len());
                for slot in &mut face_offsets[first_face..end] {
                    *slot = placement;
                }
            }
        }

        // Rasterize non-sky opaque roof/ground faces from draw_verts/draw_indexes onto the grid.
        for (face_index, face) in map.faces.iter().enumerate() {
            let Some(origin_offset) = face_offsets.get(face_index).copied().flatten() else {
                continue;
            };
            if !matches!(
                face.face_type,
                FaceType::Planar | FaceType::Mesh | FaceType::Patch
            ) {
                continue;
            }
            if usize::try_from(face.shader_num)
                .ok()
                .and_then(|idx| skip_shader.get(idx).copied())
                .unwrap_or(false)
            {
                continue;
            }

            let Ok(first_vert) = usize::try_from(face.first_vert) else {
                continue;
            };
            let Ok(num_verts) = usize::try_from(face.num_verts) else {
                continue;
            };
            let Some(verts) = map
                .draw_verts
                .get(first_vert..first_vert.saturating_add(num_verts))
            else {
                continue;
            };

            // Skip tiny horizontal caps (e.g. lamppost tops, fence posts) so a narrow prop never
            // acts like a full ceiling cell roof over the ground around its base.
            let (mut fmin_x, mut fmax_x) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut fmin_z, mut fmax_z) = (f32::INFINITY, f32::NEG_INFINITY);
            for v in verts {
                let p = et_to_bevy_pos(v.position + origin_offset);
                if p.is_finite() {
                    fmin_x = fmin_x.min(p.x);
                    fmax_x = fmax_x.max(p.x);
                    fmin_z = fmin_z.min(p.z);
                    fmax_z = fmax_z.max(p.z);
                }
            }
            if !fmin_x.is_finite()
                || ((fmax_x - fmin_x) < MIN_CEILING_FACE_SPAN
                    && (fmax_z - fmin_z) < MIN_CEILING_FACE_SPAN)
            {
                continue;
            }

            // Bezier patches: rasterize the tessellated surface, not just its control points,
            // so curved roofs / arches leave no holes for rain to fall through.
            if face.face_type == FaceType::Patch
                && let Ok(patch) = map.tessellate_face(face_index, 4)
            {
                for tri in patch.indices.as_chunks::<3>().0 {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        patch.vertices.get(tri[0] as usize),
                        patch.vertices.get(tri[1] as usize),
                        patch.vertices.get(tri[2] as usize),
                    ) else {
                        continue;
                    };
                    let p0 = et_to_bevy_pos(v0.position + origin_offset);
                    let p1 = et_to_bevy_pos(v1.position + origin_offset);
                    let p2 = et_to_bevy_pos(v2.position + origin_offset);
                    if (p1 - p0).cross(p2 - p0).normalize_or_zero().y.abs() < 0.25 {
                        continue;
                    }
                    let underside = faces_down(v0.normal, v1.normal, v2.normal);
                    ceiling.rasterize_triangle(p0, p1, p2, underside);
                }
                continue;
            }
            if face.num_indexes >= 3
                && let (Ok(first_idx), Ok(num_idx)) = (
                    usize::try_from(face.first_index),
                    usize::try_from(face.num_indexes),
                )
                && let Some(indices) = map
                    .draw_indexes
                    .get(first_idx..first_idx.saturating_add(num_idx))
            {
                for tri in indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    let (Some(v0), Some(v1), Some(v2)) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    else {
                        continue;
                    };
                    let p0 = et_to_bevy_pos(v0.position + origin_offset);
                    let p1 = et_to_bevy_pos(v1.position + origin_offset);
                    let p2 = et_to_bevy_pos(v2.position + origin_offset);
                    // Skip near-vertical walls so wall faces do not elevate outdoor columns.
                    let tri_normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
                    if tri_normal.y.abs() < 0.25 {
                        continue;
                    }
                    let underside = faces_down(v0.normal, v1.normal, v2.normal);
                    ceiling.rasterize_triangle(p0, p1, p2, underside);
                }
            } else {
                // Fallback for patches without index triangles: stamp control-point vertices.
                for v in verts {
                    if v.normal.z.abs() < 0.25 {
                        continue;
                    }
                    let p = et_to_bevy_pos(v.position + origin_offset);
                    ceiling.raise_point(p.x, p.y, p.z);
                    if v.normal.z < -0.25 {
                        ceiling.raise_underside(p.x, p.y, p.z);
                    }
                }
            }
        }

        ceiling
    }

    /// Returns the grid dimensions `(width, depth)`.
    #[must_use]
    pub const fn dimensions(&self) -> (usize, usize) {
        (self.width, self.depth)
    }

    /// Monotonic non-zero revision identifying this [`SkyCeilingMap`]'s contents so shared GPU
    /// ceiling texture uploaders build and upload each revision at most once.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Exposes the raw ceiling grid `(width, depth, origin_x, origin_z, cell_size, heights)` for
    /// GPU upload in Visual Lab surface wetness.
    #[must_use]
    pub fn raw_grid(&self) -> Option<(usize, usize, f32, f32, f32, &[f32])> {
        if self.width == 0 || self.depth == 0 || self.heights.len() != self.width * self.depth {
            return None;
        }
        Some((
            self.width,
            self.depth,
            self.origin_x,
            self.origin_z,
            self.cell_size,
            &self.heights,
        ))
    }

    /// Grid cell edge length in world units.
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Snaps Bevy `(x, z)` to the center of its ceiling-grid cell (grid aligned to the map
    /// origin), so per-cell consumers only change when the viewer crosses a cell boundary.
    #[must_use]
    pub fn snap_to_cell_center(&self, x: f32, z: f32) -> (f32, f32) {
        let cs = self.cell_size;
        let snap = |v: f32, origin: f32| origin + (((v - origin) / cs).floor() + 0.5) * cs;
        (snap(x, self.origin_x), snap(z, self.origin_z))
    }

    /// Returns the highest solid non-sky surface elevation `Y` at Bevy `(x, z)`, if known.
    #[must_use]
    pub fn ceiling_height_at(&self, x: f32, z: f32) -> Option<f32> {
        let idx = self.cell_index(x, z)?;
        let h = self.heights[idx];
        h.is_finite().then_some(h)
    }

    /// Returns `true` when `pos` (Bevy Y-up) is sheltered beneath a solid roof, bunker, or bridge.
    #[must_use]
    pub fn is_sheltered(&self, pos: Vec3) -> bool {
        self.ceiling_height_at(pos.x, pos.z)
            .is_some_and(|ceiling_y| pos.y < ceiling_y - 1.0)
    }

    /// Returns `true` if a falling weather particle at `(x, y, z)` has hit or passed below
    /// a solid roof/ground surface and must be clipped/recycled.
    #[cfg(test)]
    #[must_use]
    pub fn should_clip_particle(&self, pos: Vec3) -> bool {
        self.ceiling_height_at(pos.x, pos.z)
            .is_some_and(|ceiling_y| pos.y <= ceiling_y)
    }

    /// Records a solid surface height at `(x, z)`, keeping the maximum elevation.
    fn raise_point(&mut self, x: f32, y: f32, z: f32) {
        if let Some(idx) = self.cell_index(x, z)
            && y > self.heights[idx]
        {
            self.heights[idx] = y;
        }
    }

    /// Records a downward-facing surface (ceiling / roof underside) at `(x, z)`, keeping the
    /// maximum elevation. It is a solid surface too, so it also raises the column height.
    pub fn raise_underside(&mut self, x: f32, y: f32, z: f32) {
        self.raise_point(x, y, z);
        if let Some(idx) = self.cell_index(x, z)
            && self.undersides.get(idx).is_some_and(|u| y > *u)
        {
            self.undersides[idx] = y;
        }
        self.revision = next_ceiling_revision();
    }

    /// Returns the highest roof underside / ceiling elevation `Y` over Bevy `(x, z)`, if any
    /// solid surface overhangs that column.
    #[cfg(test)]
    #[must_use]
    pub fn underside_height_at(&self, x: f32, z: f32) -> Option<f32> {
        let idx = self.cell_index(x, z)?;
        let u = *self.undersides.get(idx)?;
        u.is_finite().then_some(u)
    }

    /// Per-column roof underside elevations, parallel to the heights of [`Self::raw_grid`]
    /// (`f32::NEG_INFINITY` where nothing overhangs the column).
    #[must_use]
    pub fn raw_undersides(&self) -> &[f32] {
        &self.undersides
    }

    fn cell_index(&self, x: f32, z: f32) -> Option<usize> {
        if self.width == 0 || self.depth == 0 {
            return None;
        }
        let gx = ((x - self.origin_x) / self.cell_size).floor() as isize;
        let gz = ((z - self.origin_z) / self.cell_size).floor() as isize;
        if gx < 0 || gz < 0 || (gx as usize) >= self.width || (gz as usize) >= self.depth {
            return None;
        }
        Some((gz as usize) * self.width + (gx as usize))
    }

    /// Rasterizes a solid triangle into the column heights; `underside` marks a downward-facing
    /// one (ceiling / roof underside), which is also recorded in the underside heights.
    pub(super) fn rasterize_triangle(&mut self, p0: Vec3, p1: Vec3, p2: Vec3, underside: bool) {
        if self.width == 0 || self.depth == 0 {
            return;
        }
        let min_x = p0.x.min(p1.x).min(p2.x);
        let max_x = p0.x.max(p1.x).max(p2.x);
        let min_z = p0.z.min(p1.z).min(p2.z);
        let max_z = p0.z.max(p1.z).max(p2.z);

        let gx0 = (((min_x - self.origin_x) / self.cell_size).floor() as isize).max(0) as usize;
        let gx1 = (((max_x - self.origin_x) / self.cell_size).floor() as isize)
            .clamp(0, (self.width - 1) as isize) as usize;
        let gz0 = (((min_z - self.origin_z) / self.cell_size).floor() as isize).max(0) as usize;
        let gz1 = (((max_z - self.origin_z) / self.cell_size).floor() as isize)
            .clamp(0, (self.depth - 1) as isize) as usize;

        let tri_max_y = p0.y.max(p1.y).max(p2.y);

        let denom = (p1.z - p2.z) * (p0.x - p2.x) + (p2.x - p1.x) * (p0.z - p2.z);
        if denom.abs() < 1e-6 {
            return;
        }
        let inv_denom = 1.0 / denom;
        let mut covered_any = false;

        for gz in gz0..=gz1 {
            let cz = self.origin_z + (gz as f32 + 0.5) * self.cell_size;
            for gx in gx0..=gx1 {
                let cx = self.origin_x + (gx as f32 + 0.5) * self.cell_size;
                let w0 = ((p1.z - p2.z) * (cx - p2.x) + (p2.x - p1.x) * (cz - p2.z)) * inv_denom;
                let w1 = ((p2.z - p0.z) * (cx - p2.x) + (p0.x - p2.x) * (cz - p2.z)) * inv_denom;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -0.01 && w1 >= -0.01 && w2 >= -0.01 {
                    let y = (w0 * p0.y + w1 * p1.y + w2 * p2.y).min(tri_max_y);
                    let idx = gz * self.width + gx;
                    if y > self.heights[idx] {
                        self.heights[idx] = y;
                    }
                    if underside && y > self.undersides[idx] {
                        self.undersides[idx] = y;
                    }
                    covered_any = true;
                }
            }
        }

        // Only stamp vertices as a fallback for narrow roof strips that miss every cell center,
        // so normal sloped hills record true cell-center elevation rather than uphill peak bias.
        if !covered_any {
            for p in [p0, p1, p2] {
                if underside {
                    self.raise_underside(p.x, p.y, p.z);
                } else {
                    self.raise_point(p.x, p.y, p.z);
                }
            }
        }
    }
}

/// Whether a triangle with these BSP vertex normals (ET Z-up) faces down: a ceiling or roof
/// underside rather than a floor, roof top or terrain.
pub(super) fn faces_down(n0: glam::Vec3, n1: glam::Vec3, n2: glam::Vec3) -> bool {
    n0.z + n1.z + n2.z < -0.75
}

/// Returns `true` when `sh` should be excluded from [`SkyCeilingMap`] roof/ground rasterization
/// (sky, nodraw/helper brushes, liquids/fog/triggers, alpha-cutout foliage/grates, glass, decals),
/// while retaining opaque roofs authored with `surfaceparm trans` or `SURF_NONSOLID`.
fn should_skip_ceiling_shader(sh: &etgold_bsp::BspShader, shaders: Option<&ShaderLibrary>) -> bool {
    let lower = sh.name.to_ascii_lowercase();
    let is_sky = (sh.surface_flags as u32 & SURF_SKY) != 0 || lower.contains("sky");
    let is_nodraw = (sh.surface_flags as u32 & SURF_NODRAW) != 0
        || lower.starts_with("textures/common/")
        || lower.starts_with("common/");
    let is_volume = (sh.content_flags & CONTENTS_NON_ROOF_VOLUME) != 0;
    if is_sky || is_nodraw || is_volume {
        return true;
    }

    if let Some(def) = shaders.and_then(|lib| lib.get(&sh.name)) {
        return def.is_sky()
            || def.is_nodraw()
            || def.polygon_offset
            || def.pbr_hint.is_water
            || def.pbr_hint.is_glass
            || crate::render::material::map_alpha_mode(def) != AlphaMode::Opaque;
    }

    // Fallback when no ShaderLibrary is provided (or shader is unscripted): allow solid brushwork
    // and opaque detail/`surfaceparm trans` roofs while filtering obvious foliage/sfx/glass names.
    let non_solid_non_roof = sh.content_flags != 0
        && (sh.content_flags & (CONTENTS_SOLID as i32 | CONTENTS_DETAIL_OR_TRANS)) == 0;
    if non_solid_non_roof {
        return true;
    }
    let detail_or_trans_only = (sh.content_flags & CONTENTS_DETAIL_OR_TRANS) != 0
        && (sh.content_flags & CONTENTS_SOLID as i32) == 0;
    if (sh.surface_flags as u32 & SURF_NONSOLID) != 0 || detail_or_trans_only {
        const SKIP_TOKENS: [&str; 22] = [
            "foliage", "leaf", "leaves", "branch", "pine", "tree", "bush", "grass", "plant",
            "fern", "vine", "decal", "sfx", "effect", "flare", "beam", "corona", "glass", "window",
            "water", "grate", "fence",
        ];
        if SKIP_TOKENS.iter().any(|tok| lower.contains(tok)) {
            return true;
        }
    }
    false
}

/// GPU emitter placement and ceiling-clipped kill volume derived from [`SkyCeilingMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherClipVolume {
    /// World-space emitter origin (Bevy Y-up) where new precipitation particles spawn.
    pub emitter_pos: Vec3,
    /// Center of the GPU [`KillAabbModifier`] volume keeping particles above roofs/ground.
    pub kill_center: Vec3,
    /// Half-extents of the GPU [`KillAabbModifier`] volume.
    pub kill_half_size: Vec3,
    /// Whether precipitation emission should be active (`false` when deep indoors).
    pub active: bool,
    /// Mean height (Quake units) a particle falls from the emitter before it lands on the
    /// ground or a roof, averaged over the spawn footprint.
    pub mean_fall_height: f32,
}

impl WeatherClipVolume {
    /// Full vertical column height from the emitter ceiling down to the volume floor
    /// (`emitter_pos.y - kill_min_y`), used by [`WeatherColumnInitModifier`] so precipitation
    /// populates foreground, midground, and sky immediately.
    #[must_use]
    pub fn spawn_column_height(&self) -> f32 {
        let kill_min_y = self.kill_center.y - self.kill_half_size.y;
        (self.emitter_pos.y - kill_min_y).max(64.0)
    }
}

/// Fixed side length of the persistent GPU ceiling heightfield texture (`512x512` `Rg16Float`,
/// 1 MiB VRAM) so map-change updates via `Assets<Image>::get_mut` preserve the exact
/// `TextureDescriptor` and Bevy's `GpuImage::prepare_asset` writes pixels in-place without
/// recreating the `Texture` / `TextureView` cached in `bevy_hanabi`'s `@group(2)` bind groups
/// Sky ceiling heightfield GPU texture.
pub(super) const WEATHER_CEILING_TEX_SIZE: u32 = 512;

/// Encodes `ceiling` into a fixed-size `256x256` 2D `Rg16Float` image (`R = ceiling_y`,
/// `G = 1` valid / `0` open, `ImageFilterMode::Nearest`, `RenderAssetUsages::RENDER_WORLD`) plus
/// `(origin_x, origin_z, inv_world_width, inv_world_depth)` bounds for GPU clipping and surface
/// weather shading. Fills an open-sky (`G = 0`) texture when `ceiling` is empty.
#[must_use]
pub fn build_weather_ceiling_texture(ceiling: &SkyCeilingMap) -> (Image, Vec4) {
    let make_image = |bytes: Vec<u8>| {
        let mut image = Image::new(
            Extent3d {
                width: WEATHER_CEILING_TEX_SIZE,
                height: WEATHER_CEILING_TEX_SIZE,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            bytes,
            TextureFormat::Rg16Float,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            label: Some("etgold_weather_ceiling_map".to_owned()),
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            address_mode_w: ImageAddressMode::ClampToEdge,
            mag_filter: ImageFilterMode::Nearest,
            min_filter: ImageFilterMode::Nearest,
            mipmap_filter: ImageFilterMode::Nearest,
            ..default()
        });
        image
    };

    let tex_side = WEATHER_CEILING_TEX_SIZE as usize;
    let zero_f16 = f32_to_f16_bits(0.0).to_le_bytes();
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();
    let mut bytes = Vec::with_capacity(tex_side * tex_side * 4);

    if let Some((width, depth, origin_x, origin_z, cell_size, heights)) = ceiling.raw_grid()
        && width > 0
        && depth > 0
        && heights.iter().any(|h| h.is_finite())
    {
        for ty in 0..tex_side {
            let gy0 = (ty * depth) / tex_side;
            let gy1 = (((ty + 1) * depth) / tex_side).max(gy0 + 1).min(depth);
            for tx in 0..tex_side {
                let gx0 = (tx * width) / tex_side;
                let gx1 = (((tx + 1) * width) / tex_side).max(gx0 + 1).min(width);
                // Conservative max height over the source cells mapped to this texel so
                // raindrops never leak through roofs on maps wider than 256 cells.
                let mut best_h = f32::NEG_INFINITY;
                for gy in gy0..gy1 {
                    let row = gy * width;
                    for gx in gx0..gx1 {
                        let h = heights[row + gx];
                        if h.is_finite() && h > best_h {
                            best_h = h;
                        }
                    }
                }
                if best_h.is_finite() {
                    bytes.extend_from_slice(
                        &f32_to_f16_bits(best_h.clamp(-60_000.0, 60_000.0)).to_le_bytes(),
                    );
                    bytes.extend_from_slice(&one_f16);
                } else {
                    bytes.extend_from_slice(&zero_f16);
                    bytes.extend_from_slice(&zero_f16);
                }
            }
        }
        let world_w = (width as f32 * cell_size).max(1.0);
        let world_d = (depth as f32 * cell_size).max(1.0);
        let bounds = Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d);
        return (make_image(bytes), bounds);
    }

    bytes.resize(tex_side * tex_side * 4, 0);
    (make_image(bytes), Vec4::ZERO)
}

/// Computes the GPU weather emitter transform and [`KillAabbModifier`] volume around `viewer`
/// (Bevy Y-up) using [`SkyCeilingMap`].
///
/// Individual particles are clipped per `(x, z)` column against [`SkyCeilingMap`] on the GPU via
/// [`WeatherCeilingClipModifier`], so stepping indoors keeps outdoor precipitation falling down to
/// courtyard ground level (visible through doorways and windows) while zero drops render under any
/// roof. Deep interiors with no open sky anywhere within viewing range still pause emission.
///
/// Placement is snapped to the [`SkyCeilingMap`] grid (cell centers in XZ, cell multiples rounded
/// up in Y) so walking inside a cell does not rewrite the emitter [`Transform`] /
/// `EffectProperties` (a GPU upload) every frame.
#[must_use]
pub fn compute_weather_clip_volume(
    viewer: Vec3,
    config: &WeatherConfig,
    ceiling: &SkyCeilingMap,
) -> WeatherClipVolume {
    let radius = effective_spawn_radius(config);
    let height = config.spawn_height.max(64.0);
    let sheltered = ceiling.is_sheltered(viewer);
    let (cell_x, cell_z) = ceiling.snap_to_cell_center(viewer.x, viewer.z);
    let cs = ceiling.cell_size();
    let snapped_y = (viewer.y / cs).ceil() * cs;

    // Sample surrounding rings around the snapped cell center to find the lowest nearby ground
    // elevation and detect whether open sky is within viewing distance when sheltered indoors.
    let mut lowest_ground = f32::INFINITY;
    let mut has_nearby_sky = !sheltered;
    if !sheltered && let Some(g) = ceiling.ceiling_height_at(cell_x, cell_z) {
        lowest_ground = lowest_ground.min(g);
    }
    let probe_rings = [0.12, 0.28, 0.55, 0.85, 1.15];
    const PROBE_ANGLES: usize = 12;
    for ring in probe_rings {
        let probe_r = radius * ring;
        for i in 0..PROBE_ANGLES {
            let angle = (i as f32) * (std::f32::consts::TAU / PROBE_ANGLES as f32);
            let px = cell_x + angle.cos() * probe_r;
            let pz = cell_z + angle.sin() * probe_r;
            let probe = Vec3::new(px, snapped_y, pz);
            if !ceiling.is_sheltered(probe) {
                has_nearby_sky = true;
                if let Some(g) = ceiling.ceiling_height_at(px, pz) {
                    lowest_ground = lowest_ground.min(g);
                }
            }
        }
    }

    let min_y = if lowest_ground.is_finite() {
        lowest_ground.min(snapped_y - 128.0)
    } else {
        snapped_y - 320.0
    };
    let active = has_nearby_sky;

    let max_y = (min_y + height + 96.0).max(snapped_y + height + 32.0);
    let emitter_pos = Vec3::new(cell_x, max_y - 32.0, cell_z);
    let kill_center = Vec3::new(cell_x, 0.5 * (min_y + max_y), cell_z);
    let kill_half_size = Vec3::new(
        radius * 1.25,
        (0.5 * (max_y - min_y)).max(16.0),
        radius * 1.25,
    );

    WeatherClipVolume {
        emitter_pos,
        kill_center,
        kill_half_size,
        active: active && config.intensity > 0.0,
        mean_fall_height: mean_fall_height(ceiling, emitter_pos, radius, min_y),
    }
}

/// Mean height (Quake units) precipitation falls from `top` (Bevy Y-up) before reaching the
/// [`SkyCeilingMap`] surface below, sampled over the square footprint of half-extent
/// `half_extent` around it. Columns with no recorded surface fall to `floor_y`.
#[must_use]
fn mean_fall_height(ceiling: &SkyCeilingMap, top: Vec3, half_extent: f32, floor_y: f32) -> f32 {
    const SAMPLES_PER_AXIS: usize = 12;
    let deepest = (top.y - floor_y).max(64.0);
    if !deepest.is_finite() || !half_extent.is_finite() {
        return 64.0;
    }
    let step = 2.0 * half_extent / SAMPLES_PER_AXIS as f32;
    let mut sum = 0.0;
    for iz in 0..SAMPLES_PER_AXIS {
        let z = top.z - half_extent + (iz as f32 + 0.5) * step;
        for ix in 0..SAMPLES_PER_AXIS {
            let x = top.x - half_extent + (ix as f32 + 0.5) * step;
            let fall = ceiling
                .ceiling_height_at(x, z)
                .map_or(deepest, |surface_y| top.y - surface_y);
            sum += fall.clamp(0.0, deepest);
        }
    }
    (sum / (SAMPLES_PER_AXIS * SAMPLES_PER_AXIS) as f32).max(64.0)
}
