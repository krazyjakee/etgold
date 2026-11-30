//! 2D horizontal sky-ceiling heightfield (`SkyCeilingMap`), GPU ceiling texture upload, and
//! ceiling-clipped weather volume placement.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspMap, FaceType};
use etgold_physics::contents::{CONTENTS_SOLID, SURF_NODRAW, SURF_NONSOLID, SURF_SKY};

use super::{WeatherConfig, effective_spawn_radius};
use crate::render::lighting::f32_to_f16_bits;
use crate::vfx::et_pos_to_bevy;

/// Default horizontal cell size (world units) for [`SkyCeilingMap`].
pub const DEFAULT_SKY_CELL_SIZE: f32 = 32.0;

/// Fixed side length of the persistent GPU ceiling heightfield texture (`256x256` `Rg16Float`,
/// 256 KiB VRAM) so map-change updates via `Assets<Image>::get_mut` preserve the exact
/// `TextureDescriptor` and Bevy's `GpuImage::prepare_asset` writes pixels in-place without
/// recreating the `Texture` / `TextureView` cached in `bevy_hanabi`'s `@group(2)` bind groups.
pub(super) const WEATHER_CEILING_TEX_SIZE: u32 = 256;

/// 2D horizontal ceiling-height map in Bevy **Y-up** `(X, Z)` coordinates computed from
/// BSP solid surface heights so falling rain/snow clips cleanly under roofs, bunkers, and bridges.
#[derive(Resource, Debug, Clone)]
pub struct SkyCeilingMap {
    origin_x: f32,
    origin_z: f32,
    cell_size: f32,
    width: usize,
    depth: usize,
    /// Highest non-sky solid surface Y (Bevy Y-up) per `(gx, gz)` column, or `f32::NEG_INFINITY`.
    heights: Vec<f32>,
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
            heights: Vec::new(),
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
            heights: normalized,
        }
    }

    /// Computes a [`SkyCeilingMap`] from an IBSP v47 [`BspMap`] by rasterizing all solid
    /// non-sky world surfaces into Bevy `(X, Z)` columns and recording the highest roof/ground
    /// elevation `Y` per cell.
    #[must_use]
    pub fn from_bsp(map: &BspMap, cell_size: f32) -> Self {
        let Some(world) = map.models.first() else {
            return Self::empty();
        };

        let cell_size = cell_size.max(4.0);
        let min_bevy = et_pos_to_bevy(world.mins);
        let max_bevy = et_pos_to_bevy(world.maxs);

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
            heights: vec![f32::NEG_INFINITY; width * depth],
        };

        let skip_shader: Vec<bool> = map
            .shaders
            .iter()
            .map(|sh| {
                let sf = sh.surface_flags as u32;
                let cf = sh.content_flags as u32;
                let is_sky = (sf & SURF_SKY) != 0
                    || sh
                        .name
                        .as_bytes()
                        .windows(3)
                        .any(|w| w.eq_ignore_ascii_case(b"sky"));
                let is_nodraw = (sf & SURF_NODRAW) != 0;
                let is_nonsolid =
                    (sf & SURF_NONSOLID) != 0 || (cf != 0 && (cf & CONTENTS_SOLID) == 0);
                is_sky || is_nodraw || is_nonsolid
            })
            .collect();

        // Rasterize non-sky solid faces from draw_verts/draw_indexes onto the ceiling grid.
        for (face_index, face) in map.faces.iter().enumerate() {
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
                    let p0 = et_pos_to_bevy(v0.position);
                    let p1 = et_pos_to_bevy(v1.position);
                    let p2 = et_pos_to_bevy(v2.position);
                    if (p1 - p0).cross(p2 - p0).normalize_or_zero().y.abs() < 0.25 {
                        continue;
                    }
                    ceiling.rasterize_triangle(p0, p1, p2);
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
                    let p0 = et_pos_to_bevy(v0.position);
                    let p1 = et_pos_to_bevy(v1.position);
                    let p2 = et_pos_to_bevy(v2.position);
                    // Skip near-vertical walls so wall faces do not elevate outdoor columns.
                    let tri_normal = (p1 - p0).cross(p2 - p0).normalize_or_zero();
                    if tri_normal.y.abs() < 0.25 {
                        continue;
                    }
                    ceiling.rasterize_triangle(p0, p1, p2);
                }
            } else {
                // Fallback for patches without index triangles: stamp control-point vertices.
                for v in verts {
                    if v.normal.z.abs() < 0.25 {
                        continue;
                    }
                    let p = et_pos_to_bevy(v.position);
                    ceiling.raise_point(p.x, p.y, p.z);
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
    #[must_use]
    pub fn should_clip_particle(&self, pos: Vec3) -> bool {
        self.ceiling_height_at(pos.x, pos.z)
            .is_some_and(|ceiling_y| pos.y <= ceiling_y)
    }

    /// Records a solid surface height at `(x, z)`, keeping the maximum elevation.
    pub fn raise_point(&mut self, x: f32, y: f32, z: f32) {
        if let Some(idx) = self.cell_index(x, z)
            && y > self.heights[idx]
        {
            self.heights[idx] = y;
        }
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

    fn rasterize_triangle(&mut self, p0: Vec3, p1: Vec3, p2: Vec3) {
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

        // Stamp triangle vertices so small roofs smaller than one cell still register.
        self.raise_point(p0.x, p0.y, p0.z);
        self.raise_point(p1.x, p1.y, p1.z);
        self.raise_point(p2.x, p2.y, p2.z);

        let denom = (p1.z - p2.z) * (p0.x - p2.x) + (p2.x - p1.x) * (p0.z - p2.z);
        if denom.abs() < 1e-6 {
            return;
        }
        let inv_denom = 1.0 / denom;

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
                }
            }
        }
    }
}

/// GPU emitter placement and ceiling-clipped kill volume derived from [`SkyCeilingMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherClipVolume {
    /// World-space emitter origin (Bevy Y-up) where new precipitation particles spawn.
    pub emitter_pos: Vec3,
    /// Center of the GPU `KillAabbModifier` volume keeping particles above roofs/ground.
    pub kill_center: Vec3,
    /// Half-extents of the GPU `KillAabbModifier` volume.
    pub kill_half_size: Vec3,
    /// Whether precipitation emission should be active (`false` when deep indoors).
    pub active: bool,
}

impl WeatherClipVolume {
    /// Full vertical column height from the emitter ceiling down to the volume floor
    /// (`emitter_pos.y - kill_min_y`), used by `WeatherColumnInitModifier` so precipitation
    /// populates foreground, midground, and sky immediately.
    #[must_use]
    pub fn spawn_column_height(&self) -> f32 {
        let kill_min_y = self.kill_center.y - self.kill_half_size.y;
        (self.emitter_pos.y - kill_min_y).max(64.0)
    }
}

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

/// Cached GPU texture state for [`SkyCeilingMap`] and snow pre-fill state inside
/// [`super::tick_weather_particles`].
#[derive(Debug, Default)]
pub struct WeatherCeilingGpuCache {
    pub(super) image: Option<Handle<Image>>,
    pub(super) bounds: Vec4,
    pub(super) dims: (usize, usize),
    pub(super) last_viewer: Option<Vec3>,
    pub(super) snow_prefill_remaining: f32,
}

/// Computes the GPU weather emitter transform and `KillAabbModifier` volume around `viewer`
/// (Bevy Y-up) using [`SkyCeilingMap`].
///
/// Individual particles are clipped per `(x, z)` column against [`SkyCeilingMap`] on the GPU via
/// [`super::WeatherCeilingClipModifier`], so stepping indoors keeps outdoor precipitation falling
/// down to courtyard ground level (visible through doorways and windows) while zero drops render
/// under any roof. Deep interiors with no open sky anywhere within viewing range still pause
/// emission.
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
    }
}
