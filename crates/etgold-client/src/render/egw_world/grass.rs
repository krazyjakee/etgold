//! Chunked GPU-swaying ground grass and plant system for ETGold World (`.egw`) maps.
//!
//! Instead of placing hundreds of thousands of grass tufts as [`etgold_bsp::EgwInstance`] entries
//! (which would exceed [`etgold_bsp::MAX_EGW_INSTANCES`] and flood ECS entity management), this
//! module streams `GRASS_CHUNK_SIZE` × `GRASS_CHUNK_SIZE` spatial chunk meshes around the camera
//! from declarative [`etgold_bsp::EgwGrassLayer`] rules, terrain heightfields, tile splat maps,
//! and an optional world-space `grass_mask_path` (`R` = growth, `G` = edge/verge, `B` = moisture).
//!
//! Each chunk-layer batch renders as one merged GPU mesh with [`EgwGrassMaterial`]
//! (`assets/shaders/egw_grass.wgsl`), driving synchronized GPU wind sway and distance-sinking fade
//! with `NotShadowCaster` for high frame rates across all hardware tiers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::primitives::Aabb;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType, TextureFormat};
use bevy::shader::ShaderRef;
use etgold_bsp::{EgwGrassLayer, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest};

use super::terrain_normals::sample_world_height;
use super::{EgwWorldAssets, EgwWorldEntity, load_egw_rgba_image, stock};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::image_quality::build_texture_image_from_raw;
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};
use crate::render::visual_lab::foliage_sway_vector;
use crate::vfx::WeatherConfig;

/// Stable handle of the embedded `egw_grass.wgsl` shader.
pub const EGW_GRASS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000e603");

/// Embedded ground grass shader source (WESL).
pub const EGW_GRASS_SHADER_SOURCE: &str = include_str!("../../../assets/shaders/egw_grass.wgsl");

/// Environment kill switch: `ETGOLD_EGW_GRASS=0` disables chunked ground grass.
pub const EGW_GRASS_ENV: &str = "ETGOLD_EGW_GRASS";

/// Spatial cell size (Quake units) of each streamed grass chunk (`1,024 × 1,024` ≈ `32 × 32 m`).
pub const GRASS_CHUNK_SIZE: f32 = 1_024.0;

/// Sub-cell step (Quake units) inside a chunk (`8 × 8` sub-cells per chunk).
const GRASS_SUBCELL_SIZE: f32 = 128.0;

/// Maximum resident grass chunks kept in memory around the camera.
const MAX_RESIDENT_GRASS_CHUNKS: usize = 128;

/// Maximum chunks built per frame after the initial spawn ring is warmed.
const MAX_CHUNKS_PER_FRAME: usize = 6;

/// Grass PBR material extended with GPU wind sway and smooth distance sinking.
pub type EgwGrassMaterial = ExtendedMaterial<StandardMaterial, EgwGrassExtension>;

/// Uniform block of [`EgwGrassExtension`] (mirrors `EgwGrassUniform` in `egw_grass.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType, Reflect)]
pub struct EgwGrassUniform {
    /// `xy` = horizontal sway vector (Quake units), `z` = layer wind strength, `w` = 0.
    pub wind_params: Vec4,
    /// `x` = fade start distance, `y` = fade end distance, `z` = alpha cutoff, `w` = 0.
    pub fade_params: Vec4,
}

/// Bindings for [`EgwGrassMaterial`] at material slots `100..=102`.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EgwGrassExtension {
    #[uniform(100)]
    pub params: EgwGrassUniform,
    #[texture(101)]
    #[sampler(102)]
    pub texture: Option<Handle<Image>>,
}

impl MaterialExtension for EgwGrassExtension {
    fn vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn prepass_vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn prepass_fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn deferred_vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Register the embedded `egw_grass.wgsl` shader.
pub fn register_egw_grass_shader(app: &mut App) {
    register_embedded_shader(
        app,
        &EGW_GRASS_SHADER_HANDLE,
        "egw_grass.wgsl",
        "embedded://etgold_client/egw_grass.wesl",
        ShaderKind::Wesl,
        EGW_GRASS_SHADER_SOURCE,
    );
}

/// Registers the `.egw` chunked grass shader, material, and state resource.
#[derive(Debug, Default)]
pub struct EgwGrassMaterialPlugin;

impl Plugin for EgwGrassMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_egw_grass_shader(app);
        app.add_plugins(MaterialPlugin::<EgwGrassMaterial>::default())
            .init_resource::<EgwGrassState>();
    }
}

/// Marker on spawned grass chunk root entities.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwGrassChunkEntity {
    pub chunk_key: (i32, i32),
}

struct PreparedGrassLayer {
    spec: EgwGrassLayer,
    material: Handle<EgwGrassMaterial>,
    effective_max_dist: f32,
    /// Per loaded tile (`EgwWorldAssets::tiles` order): affinity of each splat channel, resolved
    /// from `spec.material_weights` by terrain material name.
    tile_weights: Vec<[f32; 4]>,
}

/// Cached world grass resources and active chunk entities.
#[derive(Resource, Default)]
pub struct EgwGrassState {
    world_key: Option<usize>,
    tier: Option<HardwareTier>,
    initial_warmed: bool,
    layers: Vec<PreparedGrassLayer>,
    grass_mask: Option<image::RgbaImage>,
    /// Splat maps per loaded tile (`EgwWorldAssets::tiles` order, which skips failed tiles).
    tile_splats: Vec<Option<image::RgbaImage>>,
    /// Splat channels the terrain renderer blends per loaded tile (`1..=4`).
    tile_channels: Vec<usize>,
    chunks: HashMap<(i32, i32), (Entity, u64)>,
    frame_counter: u64,
    last_sway: Vec2,
}

impl EgwGrassState {
    fn clear_entities(&mut self, commands: &mut Commands) {
        for (_, (entity, _)) in self.chunks.drain() {
            commands.entity(entity).try_despawn();
        }
        self.layers.clear();
        self.grass_mask = None;
        self.tile_splats.clear();
        self.tile_channels.clear();
        self.world_key = None;
        self.initial_warmed = false;
    }
}

/// Whether `.egw` chunked ground grass is enabled for `tier` and `ETGOLD_EGW_GRASS`.
#[must_use]
pub fn grass_enabled(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    let disabled = env_value.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    });
    !disabled && tier != Some(HardwareTier::Software)
}

#[must_use]
fn tier_distance_scale(tier: Option<HardwareTier>) -> (f32, f32) {
    match tier {
        Some(HardwareTier::High) | None => (1.0, 1.0),
        Some(HardwareTier::Mid) => (0.82, 0.85),
        Some(HardwareTier::Low) => (0.55, 0.55),
        Some(HardwareTier::Software) => (0.0, 0.0),
    }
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

fn fbm_2d(x: f32, y: f32, seed: u64) -> f32 {
    let n0 = value_noise_2d(x, y, seed);
    let n1 = value_noise_2d(x * 2.07 + 13.7, y * 2.07 - 9.1, seed ^ 0x517c_c1b7);
    n0 * 0.68 + n1 * 0.32
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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
fn normalize_splat(raw: [f32; 4], channels: usize) -> [f32; 4] {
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
fn splat_edge_signal(splat: [f32; 4], weights: [f32; 4]) -> f32 {
    let covered: f32 = (0..4).filter(|&i| weights[i] > 0.0).map(|i| splat[i]).sum();
    (4.0 * covered * (1.0 - covered)).clamp(0.0, 1.0)
}

/// Loaded-tile index and normalized splat weights at world `(x, y)`; `None` off the terrain.
fn sample_splat_at_xy(
    tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    tile_splats: &[Option<image::RgbaImage>],
    tile_channels: &[usize],
    x: f32,
    y: f32,
) -> Option<(usize, [f32; 4])> {
    for (idx, (tile, _)) in tiles.iter().enumerate() {
        let size = tile.tile_size;
        if !size.is_finite() || size <= 0.0 {
            continue;
        }
        let u = (x - tile.origin_xy[0]) / size;
        let v = (y - tile.origin_xy[1]) / size;
        if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
            let raw = match tile_splats.get(idx) {
                Some(Some(splat)) => sample_rgba_bilinear(splat, u, v),
                _ => [1.0, 0.0, 0.0, 0.0],
            };
            let channels = tile_channels.get(idx).copied().unwrap_or(1);
            return Some((idx, normalize_splat(raw, channels)));
        }
    }
    None
}

fn sample_normal_fast(
    tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    x: f32,
    y: f32,
) -> Option<(f32, Vec3)> {
    let h = sample_world_height(tiles, x, y)?;
    let d = 32.0;
    let hx0 = sample_world_height(tiles, x - d, y).unwrap_or(h);
    let hx1 = sample_world_height(tiles, x + d, y).unwrap_or(h);
    let hy0 = sample_world_height(tiles, x, y - d).unwrap_or(h);
    let hy1 = sample_world_height(tiles, x, y + d).unwrap_or(h);
    let n = Vec3::new(-(hx1 - hx0) / (2.0 * d), -(hy1 - hy0) / (2.0 * d), 1.0).normalize();
    Some((h, n))
}

/// Load a grass layer's card texture (file path or Q3 shader name); `None` when it resolves to
/// nothing, in which case the layer is skipped rather than drawn with a stand-in texture.
fn load_grass_layer_image(res: &crate::render::MapVfsResource, path: &str) -> Option<Image> {
    let vfs = res.vfs.as_ref();
    let rgba = load_egw_rgba_image(vfs, path).or_else(|| {
        let shader_img = stock::shader_image_path(&res.shaders, path)?;
        load_egw_rgba_image(vfs, &shader_img)
    })?;
    let mut img = build_texture_image_from_raw(
        rgba.width(),
        rgba.height(),
        rgba.into_raw(),
        TextureFormat::Rgba8UnormSrgb,
        true,
    );
    img.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        ..ImageSamplerDescriptor::linear()
    });
    Some(img)
}

struct ChunkMeshAccum {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    uvs_b: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
    min_y: f32,
    max_y: f32,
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
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_quad(
        &mut self,
        root_local: Vec3,
        dir_horiz: Vec3,
        normal_soft: Vec3,
        half_w: f32,
        height: f32,
        phase: f32,
        base_col: [f32; 3],
        tip_col: [f32; 3],
    ) {
        let base_idx = self.positions.len() as u32;
        let p0 = root_local - dir_horiz * half_w;
        let p1 = root_local + dir_horiz * half_w;
        let p2 = p1 + Vec3::Y * height;
        let p3 = p0 + Vec3::Y * height;

        self.min_y = self.min_y.min(p0.y).min(p1.y);
        self.max_y = self.max_y.max(p2.y).max(p3.y);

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

    fn into_mesh(self) -> Option<(Mesh, Aabb)> {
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
        let aabb = Aabb::from_min_max(
            Vec3::new(-48.0, self.min_y - 8.0, -GRASS_CHUNK_SIZE - 48.0),
            Vec3::new(GRASS_CHUNK_SIZE + 48.0, self.max_y + 16.0, 48.0),
        );
        Some((mesh, aabb))
    }
}

struct SubcellSample {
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
fn sample_chunk_subcells(
    cx: i32,
    cy: i32,
    manifest: &EgwManifest,
    egw: &EgwWorldAssets,
    grass_mask: Option<&image::RgbaImage>,
    tile_splats: &[Option<image::RgbaImage>],
    tile_channels: &[usize],
) -> Vec<Option<SubcellSample>> {
    let chunk_origin_et = Vec2::new(cx as f32 * GRASS_CHUNK_SIZE, cy as f32 * GRASS_CHUNK_SIZE);
    let world_span_x = (manifest.world_maxs[0] - manifest.world_mins[0]).max(1.0);
    let world_span_y = (manifest.world_maxs[1] - manifest.world_mins[1]).max(1.0);
    let sub_per_axis = (GRASS_CHUNK_SIZE / GRASS_SUBCELL_SIZE).round() as i32;
    let mut samples = Vec::with_capacity((sub_per_axis * sub_per_axis) as usize);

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

            let Some((z, n)) = sample_normal_fast(&egw.tiles, x, y) else {
                samples.push(None);
                continue;
            };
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
            let Some((tile_idx, splat)) =
                sample_splat_at_xy(&egw.tiles, tile_splats, tile_channels, x, y)
            else {
                samples.push(None);
                continue;
            };
            let base_normal_bevy = et_to_bevy_normal(n);
            let soft_normal = base_normal_bevy.lerp(Vec3::Y, 0.55).normalize_or(Vec3::Y);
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
    samples
}

#[allow(clippy::too_many_arguments)]
fn build_chunk_layer_mesh(
    cx: i32,
    cy: i32,
    prepared: &PreparedGrassLayer,
    density_scale: f32,
    subcells: &[Option<SubcellSample>],
    manifest: &EgwManifest,
    egw: &EgwWorldAssets,
    grass_mask: Option<&image::RgbaImage>,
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

                let Some(pz) = sample_world_height(&egw.tiles, px, py) else {
                    continue;
                };
                if pz < layer.min_z || pz > layer.max_z {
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
                for plane_i in 0..cards {
                    // Successive cards are slightly shorter so the clump reads as layered.
                    let h_mult = 1.0 - 0.06 * plane_i as f32;
                    let a = yaw + card_step * plane_i as f32;
                    let dir = Vec3::new(a.cos(), 0.0, a.sin());
                    let plane_phase = phase + (plane_i as f32) * 1.05;
                    accum.push_quad(
                        root_local,
                        dir,
                        sub.soft_normal,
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

    accum.into_mesh()
}

/// Streams chunked GPU grass meshes around the active world camera on `.egw` maps.
#[allow(clippy::too_many_arguments)]
pub fn update_egw_grass_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    weather: Option<Res<WeatherConfig>>,
    mut grass: ResMut<EgwGrassState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut grass_materials: ResMut<Assets<EgwGrassMaterial>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let env_val = std::env::var(EGW_GRASS_ENV).ok();
    let enabled = grass_enabled(tier, env_val.as_deref());

    let Some(egw) = loaded.egw.as_ref() else {
        if grass.world_key.is_some() {
            grass.clear_entities(&mut commands);
        }
        return;
    };

    if !enabled || egw.manifest.grass_layers.is_empty() {
        if grass.world_key.is_some() {
            grass.clear_entities(&mut commands);
        }
        return;
    }

    let key = Arc::as_ptr(egw) as usize;
    let (dist_scale, density_scale) = tier_distance_scale(tier);
    let wind = weather
        .as_deref()
        .map_or(WeatherConfig::default().wind, |w| w.wind);
    let sway = foliage_sway_vector(wind);

    if grass.world_key != Some(key) || grass.tier != tier {
        grass.clear_entities(&mut commands);
        // Textures, splats and the mask all come from the map's VFS: wait for it (retried next
        // frame because `world_key` stays unset) instead of building layers without them.
        let Some(map_vfs) = vfs_res.as_deref() else {
            return;
        };
        grass.world_key = Some(key);
        grass.tier = tier;
        grass.last_sway = sway;

        let vfs = map_vfs.vfs.as_ref();
        grass.grass_mask = egw
            .manifest
            .grass_mask_path
            .as_deref()
            .and_then(|p| load_egw_rgba_image(vfs, p));
        // Indexed like `egw.tiles` (loaded tiles only) so sampling never mixes up tiles when a
        // manifest tile failed to load.
        grass.tile_splats = egw
            .tiles
            .iter()
            .map(|(tile, _)| {
                tile.splat_path
                    .as_deref()
                    .and_then(|p| load_egw_rgba_image(vfs, p))
            })
            .collect();
        grass.tile_channels = egw
            .tiles
            .iter()
            .map(|(tile, _)| egw.manifest.tile_splat_channel_count(tile))
            .collect();

        for layer in &egw.manifest.grass_layers {
            let Some(texture) = load_grass_layer_image(map_vfs, &layer.texture_path) else {
                tracing::warn!(
                    layer = %layer.name,
                    texture = %layer.texture_path,
                    "grass layer texture not found in the map's VFS; skipping layer"
                );
                continue;
            };
            let eff_max = (layer.max_distance * dist_scale).max(512.0);
            let fade_start = eff_max * layer.fade_start;
            let alpha_cutoff = layer.alpha_cutoff;
            let mat = grass_materials.add(EgwGrassMaterial {
                base: StandardMaterial {
                    base_color: Color::WHITE,
                    perceptual_roughness: layer.roughness,
                    reflectance: 0.08,
                    double_sided: true,
                    cull_mode: None,
                    alpha_mode: AlphaMode::Mask(alpha_cutoff),
                    ..default()
                },
                extension: EgwGrassExtension {
                    params: EgwGrassUniform {
                        wind_params: Vec4::new(sway.x, sway.y, layer.wind_strength, 0.0),
                        fade_params: Vec4::new(fade_start, eff_max, alpha_cutoff, 0.0),
                    },
                    texture: Some(images.add(texture)),
                },
            });
            let tile_weights = egw
                .tiles
                .iter()
                .map(|(tile, _)| egw.manifest.grass_channel_weights(layer, tile))
                .collect();
            grass.layers.push(PreparedGrassLayer {
                spec: layer.clone(),
                material: mat,
                effective_max_dist: eff_max,
                tile_weights,
            });
        }
    } else if grass.last_sway != sway {
        grass.last_sway = sway;
        for layer in &grass.layers {
            if let Some(mut mat) = grass_materials.get_mut(&layer.material) {
                mat.extension.params.wind_params.x = sway.x;
                mat.extension.params.wind_params.y = sway.y;
            }
        }
    }

    let Some(cam_gt) = cameras.iter().next() else {
        return;
    };
    let cam_et = bevy_to_et_pos(cam_gt.translation());
    let max_layer_dist = grass
        .layers
        .iter()
        .map(|l| l.effective_max_dist)
        .fold(0.0_f32, f32::max);
    if max_layer_dist <= 0.0 {
        return;
    }

    grass.frame_counter = grass.frame_counter.wrapping_add(1);
    let frame = grass.frame_counter;

    let min_cx = ((cam_et.x - max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
    let max_cx = ((cam_et.x + max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
    let min_cy = ((cam_et.y - max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
    let max_cy = ((cam_et.y + max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;

    let mut needed: Vec<((i32, i32), f32)> = Vec::new();
    let mut active_set: HashSet<(i32, i32)> = HashSet::new();
    let max_dist_sq = (max_layer_dist + GRASS_CHUNK_SIZE * 0.75).powi(2);

    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            let center_x = (cx as f32 + 0.5) * GRASS_CHUNK_SIZE;
            let center_y = (cy as f32 + 0.5) * GRASS_CHUNK_SIZE;
            let dx = center_x - cam_et.x;
            let dy = center_y - cam_et.y;
            let d2 = dx * dx + dy * dy;
            if d2 <= max_dist_sq {
                let key_xy = (cx, cy);
                active_set.insert(key_xy);
                if let Some((_, touched)) = grass.chunks.get_mut(&key_xy) {
                    *touched = frame;
                } else {
                    needed.push((key_xy, d2));
                }
            }
        }
    }

    // Evict far chunks if over the resident cap.
    if grass.chunks.len() + needed.len() > MAX_RESIDENT_GRASS_CHUNKS {
        let keep_dist_sq = (max_layer_dist + GRASS_CHUNK_SIZE * 1.5).powi(2);
        let mut to_remove: Vec<(i32, i32)> = grass
            .chunks
            .keys()
            .copied()
            .filter(|&(cx, cy)| {
                let center_x = (cx as f32 + 0.5) * GRASS_CHUNK_SIZE;
                let center_y = (cy as f32 + 0.5) * GRASS_CHUNK_SIZE;
                let d2 = (center_x - cam_et.x).powi(2) + (center_y - cam_et.y).powi(2);
                !active_set.contains(&(cx, cy)) && d2 > keep_dist_sq
            })
            .collect();
        if to_remove.is_empty() && grass.chunks.len() > MAX_RESIDENT_GRASS_CHUNKS {
            let mut lru: Vec<((i32, i32), u64)> =
                grass.chunks.iter().map(|(&k, &(_, t))| (k, t)).collect();
            lru.sort_by_key(|&(_, t)| t);
            let excess = grass.chunks.len() - MAX_RESIDENT_GRASS_CHUNKS;
            to_remove.extend(lru.into_iter().take(excess).map(|(k, _)| k));
        }
        for k in to_remove {
            if let Some((entity, _)) = grass.chunks.remove(&k) {
                commands.entity(entity).try_despawn();
            }
        }
    }

    if needed.is_empty() {
        grass.initial_warmed = true;
        return;
    }

    needed.sort_by(|a, b| a.1.total_cmp(&b.1));
    let budget = if grass.initial_warmed {
        MAX_CHUNKS_PER_FRAME
    } else {
        needed.len()
    };
    grass.initial_warmed = true;

    for ((cx, cy), _) in needed.into_iter().take(budget) {
        let origin_bevy = et_to_bevy_pos(Vec3::new(
            cx as f32 * GRASS_CHUNK_SIZE,
            cy as f32 * GRASS_CHUNK_SIZE,
            0.0,
        ));
        let mut children: Vec<(Handle<Mesh>, Handle<EgwGrassMaterial>, Aabb)> = Vec::new();
        let subcells = sample_chunk_subcells(
            cx,
            cy,
            &egw.manifest,
            egw,
            grass.grass_mask.as_ref(),
            &grass.tile_splats,
            &grass.tile_channels,
        );
        for layer in &grass.layers {
            if let Some((mesh, aabb)) = build_chunk_layer_mesh(
                cx,
                cy,
                layer,
                density_scale,
                &subcells,
                &egw.manifest,
                egw,
                grass.grass_mask.as_ref(),
            ) {
                children.push((meshes.add(mesh), layer.material.clone(), aabb));
            }
        }
        let root = commands
            .spawn((
                Transform::from_translation(origin_bevy),
                Visibility::default(),
                EgwWorldEntity,
                EgwGrassChunkEntity {
                    chunk_key: (cx, cy),
                },
                crate::render::lighting::MapEntity,
            ))
            .with_children(|parent| {
                for (mesh, material, aabb) in children {
                    parent.spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(material),
                        aabb,
                        bevy::camera::visibility::NoAutoAabb,
                        bevy::light::NotShadowCaster,
                    ));
                }
            })
            .id();
        grass.chunks.insert((cx, cy), (root, frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grass_enable_respects_software_tier_and_env() {
        assert!(grass_enabled(Some(HardwareTier::High), None));
        assert!(grass_enabled(Some(HardwareTier::Low), None));
        assert!(!grass_enabled(Some(HardwareTier::Software), None));
        assert!(!grass_enabled(Some(HardwareTier::High), Some("0")));
        assert!(!grass_enabled(None, Some("off")));
    }

    #[test]
    fn splat_normalizes_like_the_terrain_shader() {
        // Channels past the tile's material count are ignored, the rest sum to one.
        assert_eq!(
            normalize_splat([0.5, 0.5, 1.0, 1.0], 2),
            [0.5, 0.5, 0.0, 0.0]
        );
        // An empty splat shows the first terrain layer, exactly as the terrain renders it.
        assert_eq!(normalize_splat([0.0; 4], 4), [1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn splat_edge_signal_peaks_at_material_transitions() {
        // Layer grows on channel B only (wherever that material sits in the splat).
        let weights = [0.0, 0.0, 1.0, 0.0];
        assert_eq!(splat_edge_signal([0.0, 0.0, 1.0, 0.0], weights), 0.0);
        assert_eq!(splat_edge_signal([1.0, 0.0, 0.0, 0.0], weights), 0.0);
        assert!((splat_edge_signal([0.5, 0.0, 0.5, 0.0], weights) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn fbm_noise_is_deterministic_and_bounded() {
        let a = fbm_2d(1.25, -3.5, 42);
        let b = fbm_2d(1.25, -3.5, 42);
        assert_eq!(a, b);
        assert!((-1.05..=1.05).contains(&a));
    }
}
