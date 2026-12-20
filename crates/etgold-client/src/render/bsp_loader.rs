//! IBSP v47 Bevy scene loader: live background map loading ([`pipeline`], [`prepare`]),
//! worldspawn / inline submodel mesh batching ([`mesh_builder`], [`inline_models`]), texture
//! decoding and caching ([`images`], [`texture_cache`]), shader materials ([`shader_material`]),
//! per-view PVS culling ([`pvs`]), CPU `deformVertexes` ([`deforms`]) and the crosshair shader
//! raycast ([`raycast`]). This module holds the shared map components and resources.

mod deforms;
mod images;
mod inline_models;
mod mesh_builder;
mod pipeline;
mod prepare;
mod pvs;
mod raycast;
mod shader_material;
mod texture_cache;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod world_parity_tests;

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_physics::ClipMap;
use etgold_shader::ShaderLibrary;
use etgold_vfs::Vfs;

pub use deforms::{EtViewAxes, Q3DeformedSurface, Q3ModelDeform, update_q3_deforms_system};
pub use images::{ImageSink, StagedImages, create_missing_texture_image, decode_rgba};
pub(crate) use images::{decode_rgba_from_vfs, fingerprint_vfs_texture, read_vfs_texture_bytes};
pub use inline_models::spawn_inline_model_part;
use inline_models::{inline_brush_rotation, placed_bounds_et};
pub use mesh_builder::foliage_radix;
use mesh_builder::{
    BatchLightmap, DeformCapture, MeshBatchBuilder, ShadowCasterBuilder, deform_padding_parts,
    face_lightmap_key, is_sky_face, should_skip_face,
};
pub(crate) use pipeline::{MapLoadProgress, MapLoadStep};
pub use pipeline::{
    MapLoadState, StartupModelPrewarmState, evict_stale_map_textures_system,
    handle_load_map_requests_system, handle_vid_restart_system,
    prewarm_stock_models_on_startup_system, should_run_evict_stale_map_textures,
    should_run_map_loader, should_run_vid_restart,
};
pub(crate) use prepare::should_skip_shadow_caster;
use prepare::{MapLoadJob, prepare_map};
pub(in crate::render) use prepare::{load_worker_threads, parallel_map_chunks};
use pvs::build_face_cluster_map;
pub use pvs::{
    AreaMask, ClusterAreas, PvsCluster, PvsCullByLayers, all_scene_layers, pvs_visibility_system,
    resolve_pvs_cluster,
};
pub use raycast::{raycast_bsp_shader, update_crosshair_shader_system};
pub use shader_material::{
    build_model_shader_material, build_shader_material, load_shader_textures,
};
pub use texture_cache::TextureCache;
use texture_cache::only_cache_holds;
pub(crate) use texture_cache::vfs_content_signature;

use super::deluxemap::MapDeluxemaps;
use super::image_quality::RenderCvarState;
use super::lighting::{MapLightmaps, SUN_SHADOW_CASTER_LAYER};
use super::material::Q3EnhancedMaterial;

/// Maximum number of parsed [`ShaderLibrary`] instances cached across VFS rescopes and mod
/// switches so map changes sharing the same ordered shader-bearing paks skip re-parsing all
/// `scripts/*.shader` files.
const SHADER_LIBRARY_CACHE_CAPACITY: usize = 8;

static SHADER_LIBRARY_CACHE: LazyLock<Mutex<Vec<(u64, Arc<ShaderLibrary>)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Returns a cached [`ShaderLibrary`] for `vfs` keyed on [`Vfs::shader_pak_signature`], parsing
/// `scripts/*.shader` only on a cache miss.
#[must_use]
pub fn load_or_cached_shader_library(vfs: &Vfs) -> Arc<ShaderLibrary> {
    let sig = vfs.shader_pak_signature();
    if let Ok(mut cache) = SHADER_LIBRARY_CACHE.lock()
        && let Some(pos) = cache.iter().position(|&(k, _)| k == sig)
    {
        let entry = cache.remove(pos);
        let shaders = Arc::clone(&entry.1);
        cache.insert(0, entry);
        return shaders;
    }

    let built = Arc::new(ShaderLibrary::load_from_vfs(vfs));
    if let Ok(mut cache) = SHADER_LIBRARY_CACHE.lock() {
        if let Some(pos) = cache.iter().position(|&(k, _)| k == sig) {
            let entry = cache.remove(pos);
            let shaders = Arc::clone(&entry.1);
            cache.insert(0, entry);
            return shaders;
        }
        cache.insert(0, (sig, Arc::clone(&built)));
        cache.truncate(SHADER_LIBRARY_CACHE_CAPACITY);
    }
    built
}

/// Resource holding the mounted [`Vfs`] and parsed [`ShaderLibrary`] used for loading BSP maps
/// and textures on demand.
#[derive(Resource, Clone)]
pub struct MapVfsResource {
    pub vfs: Arc<Vfs>,
    pub shaders: Arc<ShaderLibrary>,
}

impl MapVfsResource {
    /// Wrap an already-mounted [`Vfs`], reusing a cached [`ShaderLibrary`] whenever the ordered
    /// active shader-pak signature matches.
    #[must_use]
    pub fn new(vfs: Vfs) -> Self {
        let shaders = load_or_cached_shader_library(&vfs);
        Self {
            vfs: Arc::new(vfs),
            shaders,
        }
    }
}

/// Message requesting that the renderer load or hot-switch to a new IBSP v47 map.
#[derive(Message, Debug, Clone)]
pub struct LoadMapRequest {
    /// Bare map name (e.g. `"oasis"`) or VFS path (e.g. `"maps/oasis.bsp"`).
    pub map_name: String,
}

impl LoadMapRequest {
    /// Create a new [`LoadMapRequest`] for `map_name`.
    #[must_use]
    pub fn new(map_name: impl Into<String>) -> Self {
        Self {
            map_name: map_name.into(),
        }
    }
}

/// Server-registered gamestate asset lists (`CS_MODELS`, `CS_SKINS`, `CS_SHADERS`, `CS_SOUNDS`)
/// snapshotted when starting a map load so the background worker pre-parses models, decodes
/// model/skin/shader textures, and preloads sound bytes before gameplay starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapPrecacheLists {
    /// External model paths from `CS_MODELS` (`.md3`, `.mdc`, `.mds`; inline `*N` skipped).
    pub cs_models: Vec<String>,
    /// Custom `.skin` paths from `CS_SKINS`.
    pub cs_skins: Vec<String>,
    /// Custom shader names from `CS_SHADERS` (leading `*` stripped).
    pub cs_shaders: Vec<String>,
    /// Sound paths or `.sounds` script names from `CS_SOUNDS`.
    pub cs_sounds: Vec<String>,
}

impl MapPrecacheLists {
    /// Snapshots the server-registered model, skin, shader, and sound configstring tables from
    /// `state`.
    #[must_use]
    pub fn from_cgame_state(state: &etgold_cgame::CGameState) -> Self {
        let mut cs_models: Vec<String> = state
            .models
            .iter()
            .skip(1)
            .flatten()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.starts_with('*'))
            .map(str::to_owned)
            .collect();
        cs_models.sort_unstable();
        cs_models.dedup();

        let mut cs_skins: Vec<String> = state
            .model_skins
            .iter()
            .filter(|&(&idx, _)| idx > 0)
            .map(|(_, s)| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        cs_skins.sort_unstable();
        cs_skins.dedup();

        let mut cs_shaders: Vec<String> = state
            .shaders
            .iter()
            .filter(|&(&idx, _)| idx > 0)
            .map(|(_, s)| {
                let trimmed = s.trim();
                trimmed.strip_prefix('*').unwrap_or(trimmed).trim()
            })
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        cs_shaders.sort_unstable();
        cs_shaders.dedup();

        let mut cs_sounds: Vec<String> = state
            .sounds
            .iter()
            .skip(1)
            .flatten()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        cs_sounds.sort_unstable();
        cs_sounds.dedup();

        Self {
            cs_models,
            cs_skins,
            cs_shaders,
            cs_sounds,
        }
    }
}

/// Merged depth-only sun shadow caster of one world cell: every static opaque
/// shadow-casting worldspawn surface of the cell in one position-only mesh with a shared plain
/// two-sided material (`cull_mode: None`), drawn only by the sun's CSM cascades and shadowed point
/// lights ([`SUN_SHADOW_CASTER_LAYER`]). The per-material world batches it replaces in the shadow
/// passes carry [`NotShadowCaster`]; alpha-tested, deformed and swaying surfaces keep casting from
/// their own batches.
///
/// Rendered two-sided and never camera-PVS-culled so single-sided / `common/caulk`-backed interior
/// ceilings and exterior bunker roofs outside the main camera's PVS always occlude the sun.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct SunShadowCasterBatch;

/// Shader set and mesh metadata of a merged [`SunShadowCasterBatch`], allowing runtime shader
/// remaps to suspend only the affected cell caster when a baked shader turns `nodraw` or
/// translucent while sibling world batches seamlessly take over shadow casting.
#[derive(Component, Debug, Clone)]
pub struct SunShadowCasterMeta {
    /// Normalized BSP shader names whose faces were merged into this caster.
    pub shaders: BTreeSet<String>,
    /// Mesh restored when remaps affecting this caster revert.
    pub mesh: Handle<Mesh>,
}

/// Marks a static opaque world batch whose sun-shadow geometry was merged into a
/// [`SunShadowCasterBatch`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergedSunShadowSource {
    /// Merged [`SunShadowCasterBatch`] entity covering this world batch.
    pub caster: Entity,
}

/// Render layers of a [`SunShadowCasterBatch`]: [`SUN_SHADOW_CASTER_LAYER`] when active,
/// `RenderLayers::none()` otherwise.
#[must_use]
pub fn sun_shadow_caster_layers(active: bool) -> RenderLayers {
    if active {
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
    } else {
        RenderLayers::none()
    }
}

/// World batch of BSP foliage surfaces (`MST_FOLIAGE`): `r_drawfoliage 0` removes its
/// [`Mesh3d`] live (ET `R_CullSurface` skips `SF_FOLIAGE` every frame).
#[derive(Component, Debug, Clone)]
pub struct FoliageBatch {
    /// Mesh restored when foliage is re-enabled.
    pub mesh: Handle<Mesh>,
}

/// `r_drawfoliage` live toggle of [`FoliageBatch`] meshes (the height scale stays baked at map
/// load, like ET's `R_LoadFoliage`).
pub fn apply_draw_foliage_system(
    mut commands: Commands,
    cvars: Res<RenderCvarState>,
    batches: Query<(Entity, &FoliageBatch, Has<Mesh3d>)>,
    added: Query<(), Added<FoliageBatch>>,
) {
    if !cvars.is_changed() && added.is_empty() {
        return;
    }
    let show = cvars.draw_foliage > 0.0;
    for (entity, batch, has_mesh) in &batches {
        if show && !has_mesh {
            commands.entity(entity).insert(Mesh3d(batch.mesh.clone()));
        } else if !show && has_mesh {
            commands.entity(entity).remove::<Mesh3d>();
        }
    }
}

/// Component tagging a spawned inline brush submodel entity (`*1`, `*2`, ...) so gameplay
/// systems can locate and animate doors, tanks, bridges, and func_explosive movers.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineBrushModel {
    pub model_index: usize,
}

/// Constant offline spin of a BSP-placed inline brush mover (`setrotation` / `START_ON`
/// `func_rotating`, e.g. Battery's lighthouse beam and radar dish), animated by
/// `bridge::world::spin_offline_brushes_system` while no live server or demo drives the pose.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct OfflineSpin {
    /// Angles `[pitch, yaw, roll]` in degrees at the spin's start (ET Z-up).
    pub base_angles: glam::Vec3,
    /// `apos.trDelta` in degrees per second (ET Z-up).
    pub angular_velocity: glam::Vec3,
}

impl OfflineSpin {
    /// Bevy rotation `elapsed_secs` into the spin (`BG_EvaluateTrajectory` `TR_LINEAR`).
    #[must_use]
    pub fn rotation_at(&self, elapsed_secs: f64) -> Quat {
        let turn = |base: f32, rate: f32| -> f32 {
            (f64::from(base) + f64::from(rate) * elapsed_secs).rem_euclid(360.0) as f32
        };
        let angles = glam::Vec3::new(
            turn(self.base_angles.x, self.angular_velocity.x),
            turn(self.base_angles.y, self.angular_velocity.y),
            turn(self.base_angles.z, self.angular_velocity.z),
        );
        let q = inline_brush_rotation(angles);
        if q.is_finite() { q } else { Quat::IDENTITY }
    }
}

/// Marker attached to one entity per spawned inline brush submodel whose BSP brushes carry
/// `CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA` (e.g. Oasis `script_mover` pools/tunnels),
/// allowing underwater detection and depth probes to query moving liquid volumes alongside `*0`.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineLiquidVolume {
    pub model_index: usize,
}

/// A single batched `(shader, lightmap)` mesh part belonging to an inline brush submodel.
#[derive(Debug, Clone)]
pub struct SubmodelMeshPart {
    pub mesh: Handle<Mesh>,
    pub material: Handle<Q3EnhancedMaterial>,
    pub lightmap: Option<Handle<Image>>,
    /// [`Lightmap::uv_rect`] of [`Self::lightmap`] (full page unless the part keeps its own
    /// lightmap coordinates for `tcGen lightmap` stages).
    pub lightmap_uv_rect: Rect,
    /// Optional CPU `deformVertexes` capture for deformed inline brush submodel surfaces.
    pub deform: Option<Q3DeformedSurface>,
    /// Conservative mesh-space bounds of [`Self::deform`] (max deform amplitude / sprite radius).
    pub deform_aabb: Option<Aabb>,
    /// `false` for glass / water / blended / decal / fullbright / foliage parts.
    pub casts_shadows: bool,
    /// When `Some`, this part is a merged depth-only shadow caster for the inline submodel's
    /// opaque parts: spawned on [`SUN_SHADOW_CASTER_LAYER`] with [`SunShadowCasterBatch`] so
    /// main/prepass cameras skip it while sun cascades draw one merged mesh instead of one per
    /// shader.
    pub shadow_only_material: Option<Handle<StandardMaterial>>,
    /// `true` on one representative part of an inline submodel containing liquid collision brushes.
    pub is_liquid_submodel: bool,
    /// Cones fitted to the part's fake light-shaft frusta (`textures/sfx/beam*`, ET Gold preset
    /// only): spinning movers draw these as volumetric beams instead of the stock quads.
    pub light_beams: Vec<super::light_beams::BeamCone>,
}

/// Center-ray BSP surface readout populated while Dev Tools' Shader Overlay is enabled.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct CrosshairShaderInfo {
    /// Shader name of the BSP face under the camera crosshair (`None` if no hit).
    pub shader_name: Option<String>,
    /// Distance in Quake units from the camera to the hit surface.
    pub distance: f32,
    /// `SURF_*` surface flags from ClipMap or BSP shader lump.
    pub surface_flags: u32,
    /// `CONTENTS_*` content flags from ClipMap or BSP shader lump.
    pub contents: u32,
    /// BSP face geometry kind (`"Planar"`, `"Patch"`, `"Mesh"`, `"Foliage"`).
    pub face_type: Option<&'static str>,
    /// BSP lightmap index of the hit face, if any.
    pub lightmap_num: Option<i32>,
    /// Current camera BSP PVS cluster (`-1` if outside world).
    pub cluster: i32,
}

/// Resource storing the currently loaded [`BspMap`], decoded lightmap handles, and extracted
/// inline brush submodel meshes (`*1`, `*2`, ...) for dynamic movers.
#[derive(Resource, Default)]
pub struct LoadedMapAssets {
    /// Normalized name of the currently loaded map, if any.
    pub map_name: Option<String>,
    /// Shared parsed [`BspMap`] used for PVS culling, lightgrid sampling, and collision sync.
    pub bsp: Option<Arc<BspMap>>,
    /// Lightmap atlas pages and per-`lightmap_num` placements (`Rgba8UnormSrgb`).
    pub lightmaps: MapLightmaps,
    /// Directional baked deluxemap atlas pages aligned 1:1 with [`Self::lightmaps`].
    pub deluxemaps: MapDeluxemaps,
    /// Inline brush submodel parts keyed by model index (`1` = `*1`, `2` = `*2`, ...).
    pub inline_models: HashMap<usize, Vec<SubmodelMeshPart>>,
    /// Recommended initial camera / viewer spawn transform in Bevy Y-up space.
    pub spawn_transform: Transform,
    /// Number of foliage instances expanded from BSP foliage surfaces (sum of `patchWidth`).
    pub foliage_instances: usize,
    /// Sorted PVS clusters containing sky surfaces; the sky portal camera idles while none of
    /// them is potentially visible from the main view.
    pub sky_clusters: Vec<i32>,
    /// Collision model of [`Self::bsp`], built by the background map load.
    pub clip: Option<Arc<ClipMap>>,
    /// Client-side `misc_gamemodel` and server-registered `CS_MODELS` `.md3`/`.mdc` LOD sets
    /// prefetched by the background map load, keyed by lowercase VFS path and retained across map
    /// switches on the same VFS.
    pub prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    /// Priority-eligible `.glb` static-prop overrides prefetched by the background map load
    /// for `misc_gamemodel` and `CS_MODELS` entries, keyed by lowercase `.md3`/`.mdc` VFS path.
    pub prefetched_glb_overrides: HashMap<String, Arc<etgold_models::GlbScene>>,
    /// VFS content signature under which [`Self::prefetched_gamemodels`] and
    /// [`Self::prefetched_glb_overrides`] were parsed, allowing CPU model caches to persist across
    /// map switches on the same VFS.
    pub prefetched_models_vfs_sig: u64,
    /// Resolved offline initial entity states (positions, rotations, tag/train attachments,
    /// visibility) from BSP spawnflags and `maps/<map>.script` `spawn` blocks.
    pub script_initial_state: Option<Arc<super::map_script::MapScriptInitialState>>,
    /// ETGold World render inputs when the current map is an `.egw` world; [`Self::bsp`]
    /// is then a geometry-free stand-in and [`Self::clip`] answers from the EGW collision.
    pub egw: Option<Arc<super::egw_world::EgwWorldAssets>>,
}
