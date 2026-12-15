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
use bevy::tasks::{AsyncComputeTaskPool, Task};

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

/// Maximum chunks built or committed per frame after the initial spawn ring is warmed.
const MAX_CHUNKS_PER_FRAME: usize = 6;

/// Maximum background grass chunk tasks allowed in flight simultaneously on `AsyncComputeTaskPool`.
const MAX_IN_FLIGHT_GRASS_CHUNKS: usize = MAX_CHUNKS_PER_FRAME * 2;

/// Squared camera travel (Quake/Bevy units) before re-evaluating per-chunk grass shadow casters.
const GRASS_SHADOW_CAM_MOVE_THRESHOLD_SQ: f32 = 32.0 * 32.0;

/// Marker on spawned grass chunk root entities.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwGrassChunkEntity;

struct GrassWorldInputs {
    egw: Arc<super::EgwWorldAssets>,
    tile_grid: Arc<super::terrain_normals::WorldTileGrid>,
    layers: Vec<PreparedGrassLayer>,
    grass_mask: Option<Arc<image::RgbaImage>>,
    /// Splat maps per loaded tile (`EgwWorldAssets::tiles` order, which skips failed tiles).
    tile_splats: Vec<Option<Arc<image::RgbaImage>>>,
    /// Splat channels the terrain renderer blends per loaded tile (`1..=4`).
    tile_channels: Vec<usize>,
    /// Only tiles with punched cells need a per-tuft overlap check.
    tile_cutouts: Vec<(usize, Arc<etgold_bsp::egw::EgwHeightfieldCutoutMask>)>,
    density_scale: f32,
}

struct BuiltGrassChunk {
    cx: i32,
    cy: i32,
    children: Vec<(Mesh, Handle<EgwGrassMaterial>, Aabb, f32)>,
}

fn build_grass_chunk_data(
    cx: i32,
    cy: i32,
    inputs: &GrassWorldInputs,
    subcells: &mut Vec<Option<SubcellSample>>,
) -> BuiltGrassChunk {
    sample_chunk_subcells(
        cx,
        cy,
        &inputs.egw.manifest,
        &inputs.egw,
        &inputs.tile_grid,
        inputs.grass_mask.as_deref(),
        &inputs.tile_splats,
        &inputs.tile_channels,
        &inputs.tile_cutouts,
        subcells,
    );
    let mut children = Vec::new();
    for layer in &inputs.layers {
        if let Some((mesh, aabb)) = build_chunk_layer_mesh(
            cx,
            cy,
            layer,
            inputs.density_scale,
            subcells,
            &inputs.egw.manifest,
            &inputs.egw,
            &inputs.tile_grid,
            inputs.grass_mask.as_deref(),
            &inputs.tile_cutouts,
        ) {
            children.push((mesh, layer.material.clone(), aabb, layer.effective_max_dist));
        }
    }
    BuiltGrassChunk { cx, cy, children }
}

#[derive(Default)]
struct GrassScratch {
    needed: Vec<((i32, i32), f32)>,
    active_set: HashSet<(i32, i32)>,
    to_remove: Vec<(i32, i32)>,
    lru: Vec<((i32, i32), u64)>,
    subcells: Vec<Option<SubcellSample>>,
    children: Vec<(Handle<Mesh>, Handle<EgwGrassMaterial>, Aabb, f32)>,
    completed: Vec<BuiltGrassChunk>,
}

impl GrassScratch {
    fn clear(&mut self) {
        self.needed.clear();
        self.active_set.clear();
        self.to_remove.clear();
        self.lru.clear();
        self.subcells.clear();
        self.children.clear();
        self.completed.clear();
    }
}

/// Cached world grass resources and active chunk entities.
#[derive(Resource, Default)]
pub struct EgwGrassState {
    world_key: Option<usize>,
    tier: Option<HardwareTier>,
    initial_warmed: bool,
    world_inputs: Option<Arc<GrassWorldInputs>>,
    max_layer_dist: f32,
    chunks: HashMap<(i32, i32), (Entity, u64)>,
    in_flight: HashMap<(i32, i32), Task<BuiltGrassChunk>>,
    frame_counter: u64,
    last_sway: Vec2,
    last_scan_key: Option<(i32, i32, u32)>,
    last_shadow_cam: Option<Vec3>,
    last_shadow_enabled: Option<bool>,
    shadows_dirty: bool,
    scratch: GrassScratch,
}

impl EgwGrassState {
    fn clear_entities(&mut self, commands: &mut Commands) {
        for (_, (entity, _)) in self.chunks.drain() {
            commands.entity(entity).try_despawn();
        }
        self.in_flight.clear();
        self.world_inputs = None;
        self.max_layer_dist = 0.0;
        self.world_key = None;
        self.initial_warmed = false;
        self.last_scan_key = None;
        self.last_shadow_cam = None;
        self.last_shadow_enabled = None;
        self.shadows_dirty = false;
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
    world_state: Option<Res<super::EgwWorldRenderState>>,
    clock: Option<Res<crate::render::PresentationClock>>,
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
    let shadows = grass_shadows_enabled(render_settings.as_deref());

    let needs_init = grass.world_key != Some(key) || grass.tier != tier;
    let sway_changed = !needs_init && grass.last_sway != sway;

    // Stationary fast-path: avoid unconditional `ResMut<EgwGrassState>` deref-mut and skip the
    // `GrassCasters` pass when the camera, wind, shadow settings, and streaming queues are idle.
    if !needs_init && !sway_changed {
        let Some(cam_gt) = cameras.iter().next() else {
            return;
        };
        let cam_pos = cam_gt.translation();
        let cam_et = bevy_to_et_pos(cam_pos);
        let max_layer_dist = grass.max_layer_dist;
        let scan_changed = if max_layer_dist > 0.0 {
            let cell_size = GRASS_CHUNK_SIZE * 0.5;
            let scan_key = (
                (cam_et.x / cell_size).floor() as i32,
                (cam_et.y / cell_size).floor() as i32,
                max_layer_dist.to_bits(),
            );
            grass.last_scan_key != Some(scan_key)
        } else {
            false
        };
        let has_pending_work = max_layer_dist > 0.0
            && (!grass.scratch.needed.is_empty()
                || !grass.in_flight.is_empty()
                || !grass.initial_warmed);
        let shadow_needs_update = grass.shadows_dirty
            || grass.last_shadow_enabled != Some(shadows)
            || grass
                .last_shadow_cam
                .is_none_or(|p| p.distance_squared(cam_pos) > GRASS_SHADOW_CAM_MOVE_THRESHOLD_SQ);
        if !scan_changed && !has_pending_work && !shadow_needs_update {
            return;
        }
    }

    if needs_init {
        grass.clear_entities(&mut commands);
        // Textures, splats and the mask all come from the map's VFS: wait for it (retried next
        // frame because `world_key` stays unset) instead of building layers without them.
        let Some(map_vfs) = vfs_res.as_deref() else {
            return;
        };
        grass.world_key = Some(key);
        grass.tier = tier;
        grass.last_sway = sway;
        grass.shadows_dirty = true;

        let vfs = map_vfs.vfs.as_ref();
        let shared_ws = world_state
            .as_deref()
            .filter(|ws| ws.shared_world_key == Some(key));
        let grass_mask = if let Some(ws) = shared_ws.filter(|ws| ws.grass_mask_loaded) {
            ws.grass_mask.clone()
        } else {
            egw.manifest
                .grass_mask_path
                .as_deref()
                .and_then(|p| load_egw_rgba_image(vfs, p))
                .map(Arc::new)
        };
        // Indexed like `egw.tiles` (loaded tiles only) so sampling never mixes up tiles when a
        // manifest tile failed to load.
        let tile_splats: Vec<Option<Arc<image::RgbaImage>>> = if let Some(ws) = shared_ws {
            (0..egw.tiles.len())
                .map(|idx| ws.tile_splats.get(&idx).map(Arc::clone))
                .collect()
        } else {
            egw.tiles
                .iter()
                .map(|(tile, _)| {
                    tile.splat_path
                        .as_deref()
                        .and_then(|p| load_egw_rgba_image(vfs, p))
                        .map(Arc::new)
                })
                .collect()
        };
        let tile_channels: Vec<usize> = egw
            .tiles
            .iter()
            .map(|(tile, _)| egw.manifest.tile_splat_channel_count(tile))
            .collect();
        let tile_cutouts: Vec<(usize, Arc<etgold_bsp::egw::EgwHeightfieldCutoutMask>)> =
            if let Some(ws) = shared_ws {
                let mut out: Vec<_> = ws
                    .tile_cutouts
                    .iter()
                    .map(|(&idx, mask)| (idx, Arc::clone(mask)))
                    .collect();
                out.sort_unstable_by_key(|(idx, _)| *idx);
                out
            } else {
                let map_name = loaded
                    .map_name
                    .as_deref()
                    .unwrap_or(egw.manifest.name.as_str());
                egw.tiles
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (tile, data))| {
                        super::load_tile_cutout_mask(vfs, map_name, tile, data)
                            .map(|mask| (idx, Arc::new(mask)))
                    })
                    .collect()
            };
        let tile_grid = shared_ws
            .and_then(|ws| ws.world_tile_grid.as_ref().map(Arc::clone))
            .unwrap_or_else(|| Arc::new(super::terrain_normals::WorldTileGrid::build(&egw.tiles)));

        let mut layers = Vec::with_capacity(egw.manifest.grass_layers.len());
        let mut max_layer_dist = 0.0_f32;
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
            max_layer_dist = max_layer_dist.max(eff_max);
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
            layers.push(PreparedGrassLayer {
                spec: layer.clone(),
                material: mat,
                effective_max_dist: eff_max,
                tile_weights,
            });
        }
        grass.max_layer_dist = max_layer_dist;
        grass.world_inputs = Some(Arc::new(GrassWorldInputs {
            egw: Arc::clone(egw),
            tile_grid,
            layers,
            grass_mask,
            tile_splats,
            tile_channels,
            tile_cutouts,
            density_scale,
        }));
    } else if sway_changed {
        grass.last_sway = sway;
        if let Some(inputs) = grass.world_inputs.as_ref() {
            for layer in &inputs.layers {
                if let Some(mut mat) = grass_materials.get_mut(&layer.material) {
                    mat.extension.params.wind_params.x = sway.x;
                    mat.extension.params.wind_params.y = sway.y;
                }
            }
        }
    }

    let Some(cam_gt) = cameras.iter().next() else {
        return;
    };
    let cam_pos = cam_gt.translation();
    let grass = &mut *grass;
    // Only toggle changed chunks when the camera moved > 32u, shadow settings changed, or chunks
    // were recently spawned/evicted. A hysteresis band avoids repeated shadow pipeline changes.
    let shadow_needs_update = grass.shadows_dirty
        || grass.last_shadow_enabled != Some(shadows)
        || grass
            .last_shadow_cam
            .is_none_or(|p| p.distance_squared(cam_pos) > GRASS_SHADOW_CAM_MOVE_THRESHOLD_SQ);
    if shadow_needs_update {
        grass.shadows_dirty = false;
        grass.last_shadow_enabled = Some(shadows);
        grass.last_shadow_cam = Some(cam_pos);
        for (entity, transform, bounds, disabled) in &casters {
            let center = transform.translation() + Vec3::from(bounds.center);
            let cast = shadows
                && grass_shadow_in_range(center - cam_pos, bounds.half_extents.into(), disabled);
            if cast && disabled {
                commands.entity(entity).try_remove::<NotShadowCaster>();
            } else if !cast && !disabled {
                commands.entity(entity).try_insert(NotShadowCaster);
            }
        }
    }

    let cam_et = bevy_to_et_pos(cam_pos);
    let max_layer_dist = grass.max_layer_dist;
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
                    } else if !grass.in_flight.contains_key(&key_xy) {
                        grass.scratch.needed.push((key_xy, d2));
                    }
                }
            }
        }

        // Drop stale in-flight builds that fell outside the active ring.
        let active_set = &grass.scratch.active_set;
        grass.in_flight.retain(|k, _| active_set.contains(k));

        // Evict far chunks if over the resident cap.
        if grass.chunks.len() + grass.in_flight.len() + grass.scratch.needed.len()
            > MAX_RESIDENT_GRASS_CHUNKS
        {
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

    let Some(inputs) = grass.world_inputs.as_ref().map(Arc::clone) else {
        return;
    };
    let frame = grass.frame_counter;
    let deterministic = clock
        .as_deref()
        .is_some_and(crate::render::PresentationClock::is_deterministic);

    // Poll ready background grass chunk builds and commit up to `MAX_CHUNKS_PER_FRAME` per frame.
    if !grass.in_flight.is_empty() {
        let mut committed = 0usize;
        grass.scratch.completed.clear();
        grass.in_flight.retain(|_, task| {
            if committed >= MAX_CHUNKS_PER_FRAME && !deterministic {
                return true;
            }
            if let Some(built) = bevy::tasks::futures::check_ready(task) {
                committed += 1;
                grass.scratch.completed.push(built);
                false
            } else {
                true
            }
        });
        for built in grass.scratch.completed.drain(..) {
            let key_xy = (built.cx, built.cy);
            if grass.chunks.contains_key(&key_xy)
                || (!grass.scratch.active_set.is_empty()
                    && !grass.scratch.active_set.contains(&key_xy))
            {
                continue;
            }
            let origin_bevy = et_to_bevy_pos(Vec3::new(
                built.cx as f32 * GRASS_CHUNK_SIZE,
                built.cy as f32 * GRASS_CHUNK_SIZE,
                0.0,
            ));
            grass.scratch.children.clear();
            for (mesh, mat, aabb, fade_end) in built.children {
                grass
                    .scratch
                    .children
                    .push((meshes.add(mesh), mat, aabb, fade_end));
            }
            let root = spawn_grass_chunk(&mut commands, origin_bevy, &mut grass.scratch.children);
            grass.chunks.insert(key_xy, (root, frame));
            grass.shadows_dirty = true;
        }
    }

    if grass.scratch.needed.is_empty() {
        grass.initial_warmed = true;
        return;
    }

    // Initial spawn ring and deterministic capture runs flush synchronously; steady-state runtime
    // streaming builds chunk meshes off-thread on `AsyncComputeTaskPool`.
    let use_async = grass.initial_warmed && !deterministic;
    if use_async && let Some(pool) = AsyncComputeTaskPool::try_get() {
        while grass.in_flight.len() < MAX_IN_FLIGHT_GRASS_CHUNKS {
            let Some(((cx, cy), _)) = grass.scratch.needed.pop() else {
                break;
            };
            if grass.chunks.contains_key(&(cx, cy)) || grass.in_flight.contains_key(&(cx, cy)) {
                continue;
            }
            let task_inputs = Arc::clone(&inputs);
            let task = pool.spawn(async move {
                let mut subcells = Vec::new();
                build_grass_chunk_data(cx, cy, &task_inputs, &mut subcells)
            });
            grass.in_flight.insert((cx, cy), task);
        }
        return;
    }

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
        let built = build_grass_chunk_data(cx, cy, &inputs, &mut grass.scratch.subcells);
        grass.scratch.children.clear();
        for (mesh, mat, aabb, fade_end) in built.children {
            grass
                .scratch
                .children
                .push((meshes.add(mesh), mat, aabb, fade_end));
        }
        let root = spawn_grass_chunk(&mut commands, origin_bevy, &mut grass.scratch.children);
        grass.chunks.insert((cx, cy), (root, frame));
        grass.shadows_dirty = true;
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
