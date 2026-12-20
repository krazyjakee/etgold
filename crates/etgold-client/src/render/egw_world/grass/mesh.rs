use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::egw::{EgwHeightfieldCutoutMask, sample_heightfield_surface};
use etgold_bsp::{EgwGrassLayer, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest};

use super::super::EgwWorldAssets;
use super::super::terrain_normals::WorldTileGrid;
use super::material::EgwGrassMaterial;
use super::{GRASS_CHUNK_SIZE, GRASS_SUBCELL_SIZE};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos, smoothstep};

#[derive(Clone)]
pub(super) struct PreparedGrassLayer {
    pub(super) spec: EgwGrassLayer,
    pub(super) material: Handle<EgwGrassMaterial>,
    pub(super) effective_max_dist: f32,
    /// Per loaded tile (`EgwWorldAssets::tiles` order): affinity of each splat channel, resolved
    /// from `spec.material_weights` by terrain material name.
    pub(super) tile_weights: Vec<[f32; 4]>,
}

/// Deterministic SplitMix64 step.
#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_coords(ix: i32, iy: i32, seed: u64) -> u64 {
    let key = (u64::from(ix as u32) << 32) ^ u64::from(iy as u32) ^ seed;
    splitmix64(key)
}

#[inline]
fn u64_to_unit(h: u64) -> f32 {
    ((h >> 40) as f32) / ((1u32 << 24) as f32)
}

fn value_noise_2d(x: f32, y: f32, seed: u64) -> f32 {
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let v00 = u64_to_unit(hash_coords(ix, iy, seed));
    let v10 = u64_to_unit(hash_coords(ix + 1, iy, seed));
    let v01 = u64_to_unit(hash_coords(ix, iy + 1, seed));
    let v11 = u64_to_unit(hash_coords(ix + 1, iy + 1, seed));
    let a = v00 + (v10 - v00) * ux;
    let b = v01 + (v11 - v01) * ux;
    (a + (b - a) * uy) * 2.0 - 1.0
}

pub(super) fn fbm_2d(x: f32, y: f32, seed: u64) -> f32 {
    let n0 = value_noise_2d(x, y, seed);
    let n1 = value_noise_2d(x * 2.07 + 13.7, y * 2.07 - 9.1, seed ^ 0x517c_c1b7);
    n0 * 0.68 + n1 * 0.32
}

fn sample_rgba_bilinear(img: &image::RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let fx = u.clamp(0.0, 1.0) * (w - 1) as f32;
    let fy = v.clamp(0.0, 1.0) * (h - 1) as f32;
    let x0 = (fx.floor() as u32).min(w - 1);
    let y0 = (fy.floor() as u32).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;
    std::array::from_fn(|c| {
        let a = f32::from(p00[c]) + (f32::from(p10[c]) - f32::from(p00[c])) * tx;
        let b = f32::from(p01[c]) + (f32::from(p11[c]) - f32::from(p01[c])) * tx;
        (a + (b - a) * ty) / 255.0
    })
}

/// Normalize raw splat weights the way `egw_terrain.wgsl` blends them: channels at or beyond
/// `channels` carry no weight, and an all-zero (or missing) splat shows the first layer.
pub(super) fn normalize_splat(raw: [f32; 4], channels: usize) -> [f32; 4] {
    let w: [f32; 4] = std::array::from_fn(|i| if i < channels { raw[i].max(0.0) } else { 0.0 });
    let sum: f32 = w.iter().sum();
    if sum > 1e-4 {
        w.map(|c| c / sum)
    } else {
        [1.0, 0.0, 0.0, 0.0]
    }
}

/// Verge signal for a layer without a world grass mask: high where terrain materials the layer
/// grows on blend into materials it does not (`4c(1 - c)` of the covered fraction `c`).
pub(super) fn splat_edge_signal(splat: [f32; 4], weights: [f32; 4]) -> f32 {
    let covered: f32 = (0..4).filter(|&i| weights[i] > 0.0).map(|i| splat[i]).sum();
    (4.0 * covered * (1.0 - covered)).clamp(0.0, 1.0)
}

/// Returns `true` if world `(x, y)` (or any point within `margin` Quake units) overlaps a
/// punched `ECM1` heightfield cutout cell so grass never floats in mid-air inside tunnels.
fn is_cutout_near_xy(
    tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    tile_cutouts: &[(usize, Arc<EgwHeightfieldCutoutMask>)],
    x: f32,
    y: f32,
    margin: f32,
) -> bool {
    for (idx, mask) in tile_cutouts {
        let Some((tile, _)) = tiles.get(*idx) else {
            continue;
        };
        let size = tile.tile_size;
        if !size.is_finite() || size <= 0.0 || mask.cells_x() == 0 || mask.cells_y() == 0 {
            continue;
        }
        let min_x = tile.origin_xy[0];
        let min_y = tile.origin_xy[1];
        if x + margin < min_x
            || x - margin > min_x + size
            || y + margin < min_y
            || y - margin > min_y + size
        {
            continue;
        }
        let cell_w = size / mask.cells_x() as f32;
        let cell_h = size / mask.cells_y() as f32;
        let cx0 = ((x - margin - min_x) / cell_w).floor().max(0.0) as u32;
        let cy0 = ((y - margin - min_y) / cell_h).floor().max(0.0) as u32;
        let cx1 = ((x + margin - min_x) / cell_w)
            .floor()
            .clamp(0.0, (mask.cells_x() - 1) as f32) as u32;
        let cy1 = ((y + margin - min_y) / cell_h)
            .floor()
            .clamp(0.0, (mask.cells_y() - 1) as f32) as u32;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                if mask.is_cell_cutout(cx, cy) {
                    return true;
                }
            }
        }
    }
    false
}

/// Loaded-tile index and normalized splat weights at world `(x, y)`; `None` off the terrain.
fn sample_splat_at_xy(
    tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    tile_grid: &WorldTileGrid,
    hint_tile: Option<usize>,
    tile_splats: &[Option<Arc<image::RgbaImage>>],
    tile_channels: &[usize],
    x: f32,
    y: f32,
) -> Option<(usize, [f32; 4])> {
    let idx = tile_grid.find_tile_at(tiles, x, y, hint_tile)?;
    let (tile, _) = tiles.get(idx)?;
    let size = tile.tile_size;
    let u = (x - tile.origin_xy[0]) / size;
    let v = (y - tile.origin_xy[1]) / size;
    let raw = match tile_splats.get(idx) {
        Some(Some(splat)) => sample_rgba_bilinear(splat, u, v),
        _ => [1.0, 0.0, 0.0, 0.0],
    };
    let channels = tile_channels.get(idx).copied().unwrap_or(1);
    Some((idx, normalize_splat(raw, channels)))
}

fn sample_normal_fast(
    tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    tile_grid: &WorldTileGrid,
    hint_tile: Option<usize>,
    x: f32,
    y: f32,
) -> Option<(usize, f32, Vec3)> {
    let (hit_tile, h) = tile_grid.sample_height_with_tile(tiles, x, y, hint_tile)?;
    let d = 32.0;
    let hit = Some(hit_tile);
    let hx0 = tile_grid.sample_height(tiles, x - d, y, hit).unwrap_or(h);
    let hx1 = tile_grid.sample_height(tiles, x + d, y, hit).unwrap_or(h);
    let hy0 = tile_grid.sample_height(tiles, x, y - d, hit).unwrap_or(h);
    let hy1 = tile_grid.sample_height(tiles, x, y + d, hit).unwrap_or(h);
    let n = Vec3::new(-(hx1 - hx0) / (2.0 * d), -(hy1 - hy0) / (2.0 * d), 1.0).normalize();
    Some((hit_tile, h, n))
}

struct ChunkMeshAccum {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    uvs_b: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
    min: Vec3,
    max: Vec3,
}

impl ChunkMeshAccum {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            uvs_b: Vec::new(),
            colors: Vec::new(),
            indices: Vec::new(),
            min: Vec3::splat(f32::INFINITY),
            max: Vec3::splat(f32::NEG_INFINITY),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_quad(
        &mut self,
        root_local: Vec3,
        base_direction: Vec3,
        normal_soft: Vec3,
        half_w: f32,
        height: f32,
        phase: f32,
        base_col: [f32; 3],
        tip_col: [f32; 3],
    ) {
        let base_idx = self.positions.len() as u32;
        let p0 = root_local - base_direction * half_w;
        let p1 = root_local + base_direction * half_w;
        let p2 = p1 + Vec3::Y * height;
        let p3 = p0 + Vec3::Y * height;

        // Jitter and card width can put roots beyond the nominal chunk footprint.
        self.min = self.min.min(p0).min(p1);
        self.max = self.max.max(p2).max(p3);

        let n = normal_soft.to_array();
        self.positions.extend_from_slice(&[
            p0.to_array(),
            p1.to_array(),
            p2.to_array(),
            p3.to_array(),
        ]);
        self.normals.extend_from_slice(&[n, n, n, n]);
        self.uvs
            .extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        self.uvs_b.extend_from_slice(&[
            [0.0, phase],
            [0.0, phase],
            [height, phase],
            [height, phase],
        ]);
        self.colors.extend_from_slice(&[
            [base_col[0], base_col[1], base_col[2], 0.0],
            [base_col[0], base_col[1], base_col[2], 0.0],
            [tip_col[0], tip_col[1], tip_col[2], 1.0],
            [tip_col[0], tip_col[1], tip_col[2], 1.0],
        ]);
        self.indices.extend_from_slice(&[
            base_idx,
            base_idx + 1,
            base_idx + 2,
            base_idx,
            base_idx + 2,
            base_idx + 3,
        ]);
    }

    fn into_mesh(self, wind_strength: f32) -> Option<(Mesh, Aabb)> {
        if self.indices.is_empty() {
            return None;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, self.uvs_b);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        if self.indices.len() <= u16::MAX as usize {
            mesh.insert_indices(Indices::U16(
                self.indices.into_iter().map(|i| i as u16).collect(),
            ));
        } else {
            mesh.insert_indices(Indices::U32(self.indices));
        }
        // foliage_sway_vector is capped at 3.8u before rounding. The shader scales that
        // displacement by wind_strength and sinks the tips no further than their roots.
        let pad = Vec3::splat(4.0 * wind_strength);
        let aabb = Aabb::from_min_max(self.min - pad, self.max + pad);
        Some((mesh, aabb))
    }
}

pub(super) struct SubcellSample {
    x: f32,
    y: f32,
    z: f32,
    normal_z: f32,
    soft_normal: Vec3,
    growth: f32,
    /// Edge/verge signal from the world grass mask `G` channel; `None` without a mask (each layer
    /// then derives verges from its own terrain-material transitions).
    mask_edge: Option<f32>,
    moisture: f32,
    /// Index into `EgwWorldAssets::tiles` of the tile under this sample.
    tile_idx: usize,
    /// Normalized splat weights (see [`normalize_splat`]).
    splat: [f32; 4],
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_chunk_subcells(
    cx: i32,
    cy: i32,
    manifest: &EgwManifest,
    egw: &EgwWorldAssets,
    tile_grid: &WorldTileGrid,
    grass_mask: Option<&image::RgbaImage>,
    tile_splats: &[Option<Arc<image::RgbaImage>>],
    tile_channels: &[usize],
    tile_cutouts: &[(usize, Arc<EgwHeightfieldCutoutMask>)],
    samples: &mut Vec<Option<SubcellSample>>,
) {
    let chunk_origin_et = Vec2::new(cx as f32 * GRASS_CHUNK_SIZE, cy as f32 * GRASS_CHUNK_SIZE);
    let world_span_x = (manifest.world_maxs[0] - manifest.world_mins[0]).max(1.0);
    let world_span_y = (manifest.world_maxs[1] - manifest.world_mins[1]).max(1.0);
    let sub_per_axis = (GRASS_CHUNK_SIZE / GRASS_SUBCELL_SIZE).round() as i32;
    samples.clear();
    samples.reserve((sub_per_axis * sub_per_axis) as usize);
    let mut last_tile: Option<usize> = None;

    for sy in 0..sub_per_axis {
        for sx in 0..sub_per_axis {
            let cell_x = cx * sub_per_axis + sx;
            let cell_y = cy * sub_per_axis + sy;
            let mut rng = hash_coords(cell_x, cell_y, 0x4752_4153);
            let x = chunk_origin_et.x
                + (sx as f32 + 0.15 + 0.7 * u64_to_unit(rng)) * GRASS_SUBCELL_SIZE;
            rng = splitmix64(rng);
            let y = chunk_origin_et.y
                + (sy as f32 + 0.15 + 0.7 * u64_to_unit(rng)) * GRASS_SUBCELL_SIZE;

            let Some((hit_tile, z, n)) = sample_normal_fast(&egw.tiles, tile_grid, last_tile, x, y)
            else {
                samples.push(None);
                continue;
            };
            last_tile = Some(hit_tile);
            if is_cutout_near_xy(&egw.tiles, tile_cutouts, x, y, 24.0) {
                samples.push(None);
                continue;
            }
            let (growth, edge, moisture) = if let Some(mask) = grass_mask {
                let u = (x - manifest.world_mins[0]) / world_span_x;
                let v = (y - manifest.world_mins[1]) / world_span_y;
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    (0.0, 0.0, 0.5)
                } else {
                    let px = sample_rgba_bilinear(mask, u, v);
                    (px[0], px[1], px[2])
                }
            } else {
                (1.0, 0.0, 0.5)
            };
            if growth <= 0.04 {
                samples.push(None);
                continue;
            }
            let Some((tile_idx, splat)) = sample_splat_at_xy(
                &egw.tiles,
                tile_grid,
                last_tile,
                tile_splats,
                tile_channels,
                x,
                y,
            ) else {
                samples.push(None);
                continue;
            };
            last_tile = Some(tile_idx);
            let base_normal_bevy = et_to_bevy_normal(n);
            let soft_normal = base_normal_bevy.lerp(Vec3::Y, 0.18).normalize_or(Vec3::Y);
            samples.push(Some(SubcellSample {
                x,
                y,
                z,
                normal_z: n.z,
                soft_normal,
                growth,
                mask_edge: grass_mask.is_some().then_some(edge),
                moisture,
                tile_idx,
                splat,
            }));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_chunk_layer_mesh(
    cx: i32,
    cy: i32,
    prepared: &PreparedGrassLayer,
    density_scale: f32,
    subcells: &[Option<SubcellSample>],
    manifest: &EgwManifest,
    egw: &EgwWorldAssets,
    tile_grid: &WorldTileGrid,
    grass_mask: Option<&image::RgbaImage>,
    tile_cutouts: &[(usize, Arc<EgwHeightfieldCutoutMask>)],
) -> Option<(Mesh, Aabb)> {
    let chunk_origin_et = Vec2::new(cx as f32 * GRASS_CHUNK_SIZE, cy as f32 * GRASS_CHUNK_SIZE);
    let chunk_origin_bevy = et_to_bevy_pos(chunk_origin_et.extend(0.0));
    let world_span_x = (manifest.world_maxs[0] - manifest.world_mins[0]).max(1.0);
    let world_span_y = (manifest.world_maxs[1] - manifest.world_mins[1]).max(1.0);
    let sub_per_axis = (GRASS_CHUNK_SIZE / GRASS_SUBCELL_SIZE).round() as i32;

    let layer = &prepared.spec;
    let mut accum = ChunkMeshAccum::new();
    let patch_scale = layer.patch_scale.max(32.0);
    let cards = layer.cards.clamp(1, etgold_bsp::egw::MAX_EGW_GRASS_CARDS);
    // Cards are double-sided planes, so spreading them over half a turn covers all directions.
    let card_step = std::f32::consts::PI / cards as f32;

    for sy in 0..sub_per_axis {
        for sx in 0..sub_per_axis {
            let Some(sub) = &subcells[(sy * sub_per_axis + sx) as usize] else {
                continue;
            };
            if sub.z < layer.min_z
                || sub.z > layer.max_z
                || sub.normal_z < layer.min_normal_z
                || sub.normal_z > layer.max_normal_z
            {
                continue;
            }
            let weights = prepared
                .tile_weights
                .get(sub.tile_idx)
                .copied()
                .unwrap_or([0.0; 4]);
            let splat_aff = sub.splat[0] * weights[0]
                + sub.splat[1] * weights[1]
                + sub.splat[2] * weights[2]
                + sub.splat[3] * weights[3];
            if splat_aff <= 0.02 {
                continue;
            }
            let edge = sub
                .mask_edge
                .unwrap_or_else(|| splat_edge_signal(sub.splat, weights));

            let patch_n = fbm_2d(
                sub.x / patch_scale,
                sub.y / patch_scale,
                layer.seed ^ 0x1357_9bdf,
            );
            let patch_w = smoothstep(
                layer.patch_threshold,
                (layer.patch_threshold + 0.45).min(1.0),
                patch_n,
            );
            if patch_w <= 0.02 {
                continue;
            }

            let edge_mult = (1.0 + layer.edge_bias * edge).clamp(0.0, 3.0);
            let moist_mult =
                (1.0 + layer.moisture_bias * (sub.moisture * 2.0 - 1.0)).clamp(0.0, 2.5);
            let expected = layer.density
                * density_scale
                * sub.growth
                * splat_aff
                * patch_w
                * edge_mult
                * moist_mult;

            let cell_x = cx * sub_per_axis + sx;
            let cell_y = cy * sub_per_axis + sy;
            let mut rng = hash_coords(cell_x, cell_y, layer.seed ^ 0x4752_4153);
            let whole = expected.floor() as usize;
            let frac = expected - whole as f32;
            let count = whole + usize::from(u64_to_unit(rng) < frac);
            if count == 0 {
                continue;
            }

            let dry_shift = 1.0 + (0.5 - sub.moisture) * 0.22;
            let moist_shift = 1.0 + (sub.moisture - 0.5) * 0.16;

            for _ in 0..count.min(20) {
                rng = splitmix64(rng);
                let ang = u64_to_unit(rng) * std::f32::consts::TAU;
                rng = splitmix64(rng);
                let rad = u64_to_unit(rng).sqrt() * (GRASS_SUBCELL_SIZE * 0.65);
                let px = sub.x + ang.cos() * rad;
                let py = sub.y + ang.sin() * rad;

                // Jitter can carry a tuft into a different triangle or tile from its subcell; test
                // the subcell's tile first, then fall back to O(1) tile grid lookup.
                let sample_tile =
                    |(tile, data): &(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)| {
                        let size = tile.tile_size;
                        if !size.is_finite() || size <= 0.0 {
                            return None;
                        }
                        sample_heightfield_surface(
                            data.width,
                            data.height,
                            size,
                            (px - tile.origin_xy[0]) / size,
                            (py - tile.origin_xy[1]) / size,
                            |x, y| data.grid_height(x, y),
                        )
                    };
                let Some((pz, normal)) =
                    egw.tiles
                        .get(sub.tile_idx)
                        .and_then(sample_tile)
                        .or_else(|| {
                            tile_grid
                                .find_tile_at(&egw.tiles, px, py, None)
                                .and_then(|idx| egw.tiles.get(idx).and_then(sample_tile))
                        })
                else {
                    continue;
                };
                if pz < layer.min_z
                    || pz > layer.max_z
                    || normal.z < layer.min_normal_z
                    || normal.z > layer.max_normal_z
                {
                    continue;
                }
                let margin = (layer.width_range[1] * 0.5).max(24.0);
                if is_cutout_near_xy(&egw.tiles, tile_cutouts, px, py, margin) {
                    continue;
                }

                // Re-check local growth mask near road/pad edges so tufts never step onto gravel.
                if let Some(mask) = grass_mask {
                    let u = (px - manifest.world_mins[0]) / world_span_x;
                    let v = (py - manifest.world_mins[1]) / world_span_y;
                    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                        continue;
                    }
                    if sample_rgba_bilinear(mask, u, v)[0] < 0.18 {
                        continue;
                    }
                }

                rng = splitmix64(rng);
                let yaw = u64_to_unit(rng) * std::f32::consts::TAU;
                rng = splitmix64(rng);
                let w_u = u64_to_unit(rng);
                rng = splitmix64(rng);
                let h_u = u64_to_unit(rng);
                rng = splitmix64(rng);
                let c_u = u64_to_unit(rng);

                let width =
                    layer.width_range[0] + (layer.width_range[1] - layer.width_range[0]) * w_u;
                let height = (layer.height_range[0]
                    + (layer.height_range[1] - layer.height_range[0]) * h_u)
                    * (0.72 + 0.38 * patch_w);
                let phase = c_u * std::f32::consts::TAU;

                // Sink base 2u into ground so sloped triangles never leave floating roots.
                let root_world_bevy = et_to_bevy_pos(Vec3::new(px, py, pz - 2.0));
                let root_local = root_world_bevy - chunk_origin_bevy;

                let shade_var = 0.86 + 0.28 * c_u;
                let base_ao = layer.base_shade;
                let base_col = [
                    layer.tint_base[0] * base_ao * shade_var * dry_shift,
                    layer.tint_base[1] * base_ao * shade_var * moist_shift,
                    layer.tint_base[2] * base_ao * shade_var,
                ];
                let tip_col = [
                    layer.tint_tip[0] * shade_var * dry_shift,
                    layer.tint_tip[1] * shade_var * moist_shift,
                    layer.tint_tip[2] * shade_var,
                ];

                let half_w = width * 0.5;
                let ground = et_to_bevy_normal(normal);
                for plane_i in 0..cards {
                    // Successive cards are slightly shorter so the clump reads as layered.
                    let h_mult = 1.0 - 0.06 * plane_i as f32;
                    let a = yaw + card_step * plane_i as f32;
                    // Tilt the base along the triangle, keeping the blades upright.
                    let mut dir = Vec3::new(a.cos(), 0.0, a.sin());
                    dir.y = -dir.dot(ground) / ground.y.max(0.1);
                    let plane_phase = phase + (plane_i as f32) * 1.05;
                    let normal = sub.soft_normal.lerp(ground, 0.45) + dir.cross(Vec3::Y) * 0.24;
                    accum.push_quad(
                        root_local,
                        dir,
                        normal.normalize_or(Vec3::Y),
                        half_w,
                        height * h_mult,
                        plane_phase,
                        base_col,
                        tip_col,
                    );
                }
            }
        }
    }

    accum.into_mesh(layer.wind_strength)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_grass_bounds_follow_jittered_cards_and_allow_wind() {
        let mut batch = ChunkMeshAccum::new();
        batch.push_quad(
            Vec3::new(-64.0, 12.0, -80.0),
            Vec3::new(1.0, 0.5, 0.0),
            Vec3::Y,
            20.0,
            50.0,
            0.0,
            [1.0; 3],
            [1.0; 3],
        );
        let (_, bounds) = batch.into_mesh(1.25).expect("one card");
        // The card extends past the chunk edge. Both tips can sway by up to 5 units.
        assert!(bounds.min().x <= -89.0 && bounds.max().x >= -39.0);
        assert!(bounds.min().y <= 2.0 && bounds.max().y >= 72.0);
        assert!(bounds.min().z <= -85.0 && bounds.max().z >= -75.0);
        assert!(bounds.half_extents.length() < 64.0);
    }
}
