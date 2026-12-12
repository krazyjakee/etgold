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
//! with alpha-tested sun shadows on nearby chunks at High and Ultra shadow quality.

mod material;
mod mesh;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use bevy::camera::primitives::Aabb;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;

use material::load_grass_layer_image;
pub use material::{
    EGW_GRASS_SHADER_HANDLE, EGW_GRASS_SHADER_SOURCE, EgwGrassExtension, EgwGrassMaterial,
    EgwGrassMaterialPlugin, EgwGrassUniform, register_egw_grass_shader,
};
use mesh::{PreparedGrassLayer, SubcellSample, build_chunk_layer_mesh, sample_chunk_subcells};

use super::{EgwWorldEntity, gpu_culling, materials::load_egw_rgba_image};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::foliage_sway_vector;
use crate::vfx::WeatherConfig;

/// Environment kill switch: `ETGOLD_EGW_GRASS=0` disables chunked ground grass.
pub const EGW_GRASS_ENV: &str = "ETGOLD_EGW_GRASS";

static EGW_GRASS_ENV_VALUE: OnceLock<Option<String>> = OnceLock::new();

/// Spatial cell size (Quake units) of each streamed grass chunk (`1,024 × 1,024` ≈ `32 × 32 m`).
pub const GRASS_CHUNK_SIZE: f32 = 1_024.0;

/// Sub-cell step (Quake units) inside a chunk (`8 × 8` sub-cells per chunk).
const GRASS_SUBCELL_SIZE: f32 = 128.0;

/// Maximum resident grass chunks kept in memory around the camera.
const MAX_RESIDENT_GRASS_CHUNKS: usize = 128;

/// Maximum chunks built per frame after the initial spawn ring is warmed.
const MAX_CHUNKS_PER_FRAME: usize = 6;

/// Marker on spawned grass chunk root entities.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwGrassChunkEntity;

#[derive(Default)]
struct GrassScratch {
    needed: Vec<((i32, i32), f32)>,
    active_set: HashSet<(i32, i32)>,
    to_remove: Vec<(i32, i32)>,
    lru: Vec<((i32, i32), u64)>,
    subcells: Vec<Option<SubcellSample>>,
    children: Vec<(Handle<Mesh>, Handle<EgwGrassMaterial>, Aabb, f32)>,
}

impl GrassScratch {
    fn clear(&mut self) {
        self.needed.clear();
        self.active_set.clear();
        self.to_remove.clear();
        self.lru.clear();
        self.subcells.clear();
        self.children.clear();
    }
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
    /// Only tiles with punched cells need a per-tuft overlap check.
    tile_cutouts: Vec<(usize, etgold_bsp::egw::EgwHeightfieldCutoutMask)>,
    chunks: HashMap<(i32, i32), (Entity, u64)>,
    frame_counter: u64,
    last_sway: Vec2,
    last_scan_key: Option<(i32, i32, u32)>,
    scratch: GrassScratch,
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
        self.tile_cutouts.clear();
        self.world_key = None;
        self.initial_warmed = false;
        self.last_scan_key = None;
        self.scratch.clear();
    }
}

/// Whether `.egw` chunked ground grass is enabled for `tier` and `ETGOLD_EGW_GRASS`.
#[must_use]
pub fn grass_enabled(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    if let Some(raw) = env_value {
        let v = raw.trim();
        if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") {
            return false;
        }
        if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on") {
            return tier != Some(HardwareTier::Software);
        }
    }
    !matches!(tier, Some(HardwareTier::Software | HardwareTier::Low))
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

type GrassCasters<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static GlobalTransform,
        &'static Aabb,
        Has<NotShadowCaster>,
    ),
    With<MeshMaterial3d<EgwGrassMaterial>>,
>;

fn grass_shadows_enabled(settings: Option<&RenderSettings>) -> bool {
    settings.is_none_or(|settings| {
        let profile = settings.profile_for_world(true);
        profile.directional_shadows && profile.shadow_map_size >= 2048
    })
}

fn grass_shadow_in_range(offset: Vec3, half_extents: Vec3, disabled: bool) -> bool {
    // Measure to the closest edge so a steep chunk never loses its nearby shadows.
    // Keep a margin beyond the shader's 832 u fade and hysteresis on the way out.
    let delta = (offset.abs() - half_extents).max(Vec3::ZERO);
    let radius = if disabled { 896.0 } else { 1088.0 };
    delta.length_squared() < radius * radius
}

/// Streams chunked GPU grass meshes around the active world camera on `.egw` maps.
///
/// Automatically disabled in [`VisualPreset::Classic`] so Classic mode stays on its lightweight
/// SDR fast path without grass chunk draw calls or alpha-tested overdraw.
#[allow(clippy::too_many_arguments)]
pub fn update_egw_grass_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    weather: Option<Res<WeatherConfig>>,
    mut grass: ResMut<EgwGrassState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut grass_materials: ResMut<Assets<EgwGrassMaterial>>,
    casters: GrassCasters,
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
    let classic = render_settings
        .as_deref()
        .is_some_and(|s| s.preset == VisualPreset::Classic);
    let env_val = EGW_GRASS_ENV_VALUE
        .get_or_init(|| std::env::var(EGW_GRASS_ENV).ok())
        .as_deref();
    let enabled = !classic && grass_enabled(tier, env_val);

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
        let map_name = loaded
            .map_name
            .as_deref()
            .unwrap_or(egw.manifest.name.as_str());
        grass.tile_cutouts = egw
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(idx, (tile, data))| {
                super::load_tile_cutout_mask(vfs, map_name, tile, data).map(|mask| (idx, mask))
            })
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
                    reflectance: 0.04,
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
    // Only toggle changed chunks. A hysteresis band avoids repeated shadow pipeline
    // changes at chunk boundaries, even while the camera is moving within a scan cell.
    let shadows = grass_shadows_enabled(render_settings.as_deref());
    for (entity, transform, bounds, disabled) in &casters {
        let center = transform.translation() + Vec3::from(bounds.center);
        let cast = shadows
            && grass_shadow_in_range(
                center - cam_gt.translation(),
                bounds.half_extents.into(),
                disabled,
            );
        if cast && disabled {
            commands.entity(entity).try_remove::<NotShadowCaster>();
        } else if !cast && !disabled {
            commands.entity(entity).try_insert(NotShadowCaster);
        }
    }
    let cam_et = bevy_to_et_pos(cam_gt.translation());
    let grass = &mut *grass;
    let max_layer_dist = grass
        .layers
        .iter()
        .map(|l| l.effective_max_dist)
        .fold(0.0_f32, f32::max);
    if max_layer_dist <= 0.0 {
        return;
    }

    // Half-chunk cell size keeps corner-to-corner camera travel (< 724u) strictly inside the
    // `GRASS_CHUNK_SIZE * 0.75` (768u) scan padding so stationary/slow frames skip grid scans.
    let cell_size = GRASS_CHUNK_SIZE * 0.5;
    let scan_key = (
        (cam_et.x / cell_size).floor() as i32,
        (cam_et.y / cell_size).floor() as i32,
        max_layer_dist.to_bits(),
    );

    if grass.last_scan_key != Some(scan_key) {
        grass.last_scan_key = Some(scan_key);
        grass.frame_counter = grass.frame_counter.wrapping_add(1);
        let frame = grass.frame_counter;

        let min_cx = ((cam_et.x - max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
        let max_cx = ((cam_et.x + max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
        let min_cy = ((cam_et.y - max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;
        let max_cy = ((cam_et.y + max_layer_dist) / GRASS_CHUNK_SIZE).floor() as i32;

        grass.scratch.needed.clear();
        grass.scratch.active_set.clear();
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
                    grass.scratch.active_set.insert(key_xy);
                    if let Some((_, touched)) = grass.chunks.get_mut(&key_xy) {
                        *touched = frame;
                    } else {
                        grass.scratch.needed.push((key_xy, d2));
                    }
                }
            }
        }

        // Evict far chunks if over the resident cap.
        if grass.chunks.len() + grass.scratch.needed.len() > MAX_RESIDENT_GRASS_CHUNKS {
            let keep_dist_sq = (max_layer_dist + GRASS_CHUNK_SIZE * 1.5).powi(2);
            grass.scratch.to_remove.clear();
            let active_set = &grass.scratch.active_set;
            grass
                .scratch
                .to_remove
                .extend(grass.chunks.keys().copied().filter(|&(cx, cy)| {
                    let center_x = (cx as f32 + 0.5) * GRASS_CHUNK_SIZE;
                    let center_y = (cy as f32 + 0.5) * GRASS_CHUNK_SIZE;
                    let d2 = (center_x - cam_et.x).powi(2) + (center_y - cam_et.y).powi(2);
                    !active_set.contains(&(cx, cy)) && d2 > keep_dist_sq
                }));
            if grass.scratch.to_remove.is_empty() && grass.chunks.len() > MAX_RESIDENT_GRASS_CHUNKS
            {
                grass.scratch.lru.clear();
                grass
                    .scratch
                    .lru
                    .extend(grass.chunks.iter().map(|(&k, &(_, t))| (k, t)));
                grass.scratch.lru.sort_by_key(|&(_, t)| t);
                let excess = grass.chunks.len() - MAX_RESIDENT_GRASS_CHUNKS;
                grass
                    .scratch
                    .to_remove
                    .extend(grass.scratch.lru.iter().take(excess).map(|&(k, _)| k));
            }
            for k in grass.scratch.to_remove.drain(..) {
                if let Some((entity, _)) = grass.chunks.remove(&k) {
                    commands.entity(entity).try_despawn();
                }
            }
        }

        // Sort descending by distance squared so `.pop()` spawns closest chunks first.
        grass.scratch.needed.sort_by(|a, b| b.1.total_cmp(&a.1));
    }

    if grass.scratch.needed.is_empty() {
        grass.initial_warmed = true;
        return;
    }

    let frame = grass.frame_counter;
    let budget = if grass.initial_warmed {
        MAX_CHUNKS_PER_FRAME
    } else {
        grass.scratch.needed.len()
    };
    grass.initial_warmed = true;

    for _ in 0..budget {
        let Some(((cx, cy), _)) = grass.scratch.needed.pop() else {
            break;
        };
        if grass.chunks.contains_key(&(cx, cy)) {
            continue;
        }
        let origin_bevy = et_to_bevy_pos(Vec3::new(
            cx as f32 * GRASS_CHUNK_SIZE,
            cy as f32 * GRASS_CHUNK_SIZE,
            0.0,
        ));
        grass.scratch.children.clear();
        sample_chunk_subcells(
            cx,
            cy,
            &egw.manifest,
            egw,
            grass.grass_mask.as_ref(),
            &grass.tile_splats,
            &grass.tile_channels,
            &grass.tile_cutouts,
            &mut grass.scratch.subcells,
        );
        for layer in &grass.layers {
            if let Some((mesh, aabb)) = build_chunk_layer_mesh(
                cx,
                cy,
                layer,
                density_scale,
                &grass.scratch.subcells,
                &egw.manifest,
                egw,
                grass.grass_mask.as_ref(),
                &grass.tile_cutouts,
            ) {
                grass.scratch.children.push((
                    meshes.add(mesh),
                    layer.material.clone(),
                    aabb,
                    layer.effective_max_dist,
                ));
            }
        }
        let root = spawn_grass_chunk(&mut commands, origin_bevy, &mut grass.scratch.children);
        grass.chunks.insert((cx, cy), (root, frame));
    }
}

/// Spawns a grass chunk root and its per-layer child meshes with `GlobalTransform` pre-populated.
///
/// [`update_egw_grass_system`] runs after `TransformSystems::Propagate`, so leaving
/// `GlobalTransform` at its default `IDENTITY` would draw newly streamed chunks at world origin
/// `(0, 0, 0)` for a single frame before transform propagation catches up.
fn spawn_grass_chunk(
    commands: &mut Commands,
    origin_bevy: Vec3,
    children: &mut Vec<(Handle<Mesh>, Handle<EgwGrassMaterial>, Aabb, f32)>,
) -> Entity {
    let chunk_transform = Transform::from_translation(origin_bevy);
    let chunk_global_transform = GlobalTransform::from(chunk_transform);
    commands
        .spawn((
            chunk_transform,
            chunk_global_transform,
            Visibility::default(),
            EgwWorldEntity,
            EgwGrassChunkEntity,
            crate::render::lighting::MapEntity,
        ))
        .with_children(|parent| {
            for (mesh, material, aabb, fade_end) in children.drain(..) {
                parent.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(material),
                    Transform::IDENTITY,
                    chunk_global_transform,
                    gpu_culling::chunk_visibility_range(&aabb, 0.0, fade_end),
                    aabb,
                    bevy::camera::visibility::NoAutoAabb,
                    NotShadowCaster,
                ));
            }
        })
        .id()
}
