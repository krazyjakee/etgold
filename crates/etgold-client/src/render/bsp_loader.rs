//! IBSP v47 Bevy scene loader: VFS texture decoding with magenta/charcoal checkerboard fallback,
//! worldspawn batching by `(cell, shader, lightmap atlas page)`, curvature-adaptive Bezier patch
//! tessellation (`r_subdivisions = 6` on curved directions), inline brush submodel extraction
//! (`*1`, `*2`, ...), per-view PVS visibility culling, live map loading, shader-driven vertex
//! colour encoding (`rgbGen`/`alphaGen vertex`, vertex-lit faces), multi-stage layer texture
//! loading (`animMap`), and CPU `deformVertexes` (`wave`/`move`/`bulge`/`autosprite`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use bevy::asset::{AssetHandleProvider, RenderAssetUsages};
use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::{NoAutoAabb, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::image::{CompressedImageFormatSupport, CompressedImageFormats, ImageSampler};
use bevy::light::{DirectionalLightShadowMap, NotShadowCaster};
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, ComputeTaskPool, Task};
use etgold_bsp::{BspFace, BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_cvar::CvarRegistry;
use etgold_physics::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER, ClipMap, MASK_ALL};
use etgold_shader::eval::{
    AUTOSPRITE_QUAD_UVS, apply_vertex_deforms, apply_vertex_deforms_with_normals, autosprite_quad,
    autosprite2_quad, deform_hides_surface, has_animated_deform, has_autosprite, has_normal_deform,
};
use etgold_shader::{
    DeformVertexes, MapSource, MaterialClass, ShaderDef, ShaderLibrary, ShaderStage, TcGen,
    normalize_shader_name,
};
use etgold_vfs::{Vfs, VfsConfig, VfsError};
use image::{ImageFormat, RgbaImage};

use super::characters::CharacterCache;
use super::coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_normal, et_to_bevy_pos,
    et_to_bevy_tangent,
};
use super::deluxemap::{MapDeluxemaps, build_map_deluxemaps};
use super::freecam::FreeCamController;
use super::image_quality::{
    MAX_ANISOTROPY, MAX_TEXTURE_DIM, MipFilterMode, PendingStreamRegistration, RenderCvarState,
    StreamSurfaceBound, StreamedMipTail, TextureLoadFlags, TextureQuality, TextureStreamingState,
    apply_picmip, build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
    build_texture_image_with_filter, build_texture_image_with_options,
    effective_texture_vram_budget_mb, lightmap_overbright_from_bits, parse_compressed_dds,
    slice_uncompressed_mip_chain, streaming_base_dim_for_budget_mb, streaming_base_mip_skip,
};
use super::lighting::{
    LightmapTile, MapEntity, MapLightmaps, SUN_SHADOW_CASTER_LAYER, build_map_lightmaps,
    spawn_map_lighting,
};
use super::material::{
    MultiscaleLuma, Q3_MAX_STAGE_LAYERS, Q3_META_ALLOW_FOLIAGE_SWAY, Q3EnhancedMaterial,
    Q3LightingModel, Q3MaterialAnimation, Q3MaterialAnimations, Q3MaterialBuildInputs,
    Q3PbrSidecarInputs, Q3StageAnimation, VertexColorEncoding, attach_deluxemap,
    build_q3_enhanced_material_with_pbr, compose_metallic_roughness_sidecars,
    compute_exp_meta_flags, generate_multiscale_height_map, is_fog_only_shader, lighting_model,
    map_alpha_mode, material_is_unlit, plan_stage_layers, primary_diffuse_stage,
    procedural_roughness_rgba, repeating_linear_sampler, shader_uses_lightmap,
    stage_texture_frames, standard_pbr_scalars,
};
use super::models::{HasModelDeform, ensure_valid_mesh_tangents, fallback_orthogonal_tangent};
use super::multiview::MULTIVIEW_SCENE_LAYER;
use super::presets::{RenderSettings, VisualPreset};
use super::shader_remap::ShaderRemapState;
use super::sky::{
    PrefetchedSkyFarbox, SKY_PORTAL_SCENE_LAYER, SkyPortalCamera, SkyPortalState, SkyRenderState,
};
pub use super::visual_lab::alpha_shadows::AlphaCutoutShadowBatch;
use super::visual_lab::alpha_shadows::{
    compute_batch_bounds_sphere, is_alpha_cutout_shadow_eligible,
};
use super::visual_lab::assets::{CosmeticSidecarPacks, resolve_cosmetic_sidecar_with_packs};
use super::visual_lab::tinted_glass::{
    TintedGlassProjections, evaluate_tinted_glass_color, extract_tinted_glass_projections,
    is_translucent_glass_shader,
};
use super::visual_lab::water_waves::{
    MAX_ADAPTIVE_WATER_VERTICES, VisualLabWaterWaves, WaterSubdivGeometry,
    subdivide_horizontal_water_mesh,
};
use super::visual_lab::{
    ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, VisualLabConfig, VisualLabFoliageSway, VisualLabRuntimeAssets,
    adaptive_patch_subdivisions,
};
use super::weapons::WeaponAssetCache;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::ui::CvarStore;
use crate::ui::video::VidRestartEvent;

/// Q3 `SURF_SKY` surface flag bit (`0x4`).
const SURF_SKY: i32 = 0x4;
/// Q3 `SURF_NODRAW` surface flag bit (`0x80`).
const SURF_NODRAW: i32 = 0x80;

/// Supported texture extensions searched in Q3/W:ET priority order.
const TEXTURE_EXTENSIONS: [&str; 5] = ["tga", "jpg", "jpeg", "png", "dds"];

/// Resource holding the mounted [`Vfs`] and parsed [`ShaderLibrary`] used for loading BSP maps
/// and textures on demand.
#[derive(Resource, Clone)]
pub struct MapVfsResource {
    pub vfs: Arc<Vfs>,
    pub shaders: Arc<ShaderLibrary>,
}

impl MapVfsResource {
    /// Wrap an already-mounted [`Vfs`] and load all `scripts/*.shader` scripts from it.
    #[must_use]
    pub fn new(vfs: Vfs) -> Self {
        let shaders = ShaderLibrary::load_from_vfs(&vfs);
        Self {
            vfs: Arc::new(vfs),
            shaders: Arc::new(shaders),
        }
    }

    /// Mount a [`Vfs`] from [`VfsConfig`] and load its [`ShaderLibrary`].
    pub fn from_config(config: VfsConfig) -> Result<Self, VfsError> {
        let vfs = crate::config::build_vfs(config)?;
        Ok(Self::new(vfs))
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

/// PVS visibility cluster membership attached to each worldspawn geometry batch entity.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct PvsCluster {
    /// Primary PVS cluster used as the batch grouping key (`-1` if outside/unclustered).
    pub primary: i32,
    /// Sorted unique list of all PVS clusters whose leaves reference a face in this batch.
    pub clusters: Vec<i32>,
}

impl PvsCluster {
    /// Create a [`PvsCluster`] belonging to a single cluster index.
    #[must_use]
    pub fn single(cluster: i32) -> Self {
        Self {
            primary: cluster,
            clusters: vec![cluster],
        }
    }

    /// Creates a [`PvsCluster`] from a sorted cluster list (e.g. [`BspMap::box_clusters`]).
    /// An empty list (outside the clustered world) stays potentially visible from everywhere.
    #[must_use]
    pub fn from_clusters(clusters: Vec<i32>) -> Self {
        Self {
            primary: clusters.first().copied().unwrap_or(-1),
            clusters,
        }
    }

    /// Returns `true` if any cluster in this batch is potentially visible from `camera_cluster`.
    #[must_use]
    pub fn is_visible_from(&self, bsp: &BspMap, camera_cluster: i32) -> bool {
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c))
    }

    /// [`Self::is_visible_from`] that also skips clusters whose areas the server's area mask
    /// seals off (`R_MarkLeaves` "check for door connection", #280).
    #[must_use]
    pub fn is_visible_through_areas(
        &self,
        bsp: &BspMap,
        camera_cluster: i32,
        areas: &ClusterAreas,
        mask: &AreaMask,
    ) -> bool {
        if mask.0.is_empty() {
            return self.is_visible_from(bsp, camera_cluster);
        }
        if camera_cluster < 0 || self.clusters.is_empty() {
            return true;
        }
        self.clusters
            .iter()
            .any(|&c| bsp.is_cluster_visible(camera_cluster, c) && areas.is_open(c, mask))
    }
}

/// Server area-portal visibility (`snapshot.areamask`, #280): bit `area` set means the area is
/// sealed off from the viewer (closed `areaportal` door), as in `R_MarkLeaves`. Empty (offline,
/// disconnected) culls nothing.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct AreaMask(pub Vec<u8>);

impl AreaMask {
    /// `areamask[area >> 3] & (1 << (area & 7))`: whether `area` is closed. Negative areas and
    /// bits past the transmitted mask are open.
    #[must_use]
    pub fn is_closed(&self, area: i32) -> bool {
        usize::try_from(area).is_ok_and(|a| {
            self.0
                .get(a >> 3)
                .is_some_and(|byte| byte & (1 << (a & 7)) != 0)
        })
    }
}

/// Areas of the leaves of every PVS cluster (`BspLeaf::area` per `BspLeaf::cluster`, #280).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClusterAreas(Vec<Vec<i32>>);

impl ClusterAreas {
    /// Collects the sorted unique leaf areas of every cluster of `bsp`.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap) -> Self {
        let mut out: Vec<Vec<i32>> = Vec::new();
        for leaf in &bsp.leaves {
            let (Ok(cluster), true) = (usize::try_from(leaf.cluster), leaf.area >= 0) else {
                continue;
            };
            if out.len() <= cluster {
                out.resize_with(cluster + 1, Vec::new);
            }
            if !out[cluster].contains(&leaf.area) {
                out[cluster].push(leaf.area);
                out[cluster].sort_unstable();
            }
        }
        Self(out)
    }

    /// Whether `cluster` has a leaf in an area `mask` leaves open (clusters without area data
    /// stay open).
    #[must_use]
    pub fn is_open(&self, cluster: i32, mask: &AreaMask) -> bool {
        match usize::try_from(cluster).ok().and_then(|c| self.0.get(c)) {
            Some(areas) if !areas.is_empty() => areas.iter().any(|&a| !mask.is_closed(a)),
            _ => true,
        }
    }
}

/// Marks [`PvsCluster`] entities whose [`Visibility`] is owned by another system (static map
/// lights' preset budget, inline brush models' server state): [`pvs_visibility_system`] culls
/// them through their per-view [`RenderLayers`] only (`RenderLayers::none()` when no view's
/// PVS reaches them) and never writes their [`Visibility`].
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PvsCullByLayers;

/// Render layers of world content seen by every scene view: the main view (`0`), the sky
/// portal camera ([`SKY_PORTAL_SCENE_LAYER`]) and the multiview PIP cameras
/// ([`MULTIVIEW_SCENE_LAYER`]).
#[must_use]
pub fn all_scene_layers() -> RenderLayers {
    scene_layers(true, true, true)
}

/// Per-view scene layers (#207): `main` = layer `0`, `portal` = [`SKY_PORTAL_SCENE_LAYER`],
/// `multiview` = [`MULTIVIEW_SCENE_LAYER`]. All `false` yields `RenderLayers::none()`.
#[must_use]
pub fn scene_layers(main: bool, portal: bool, multiview: bool) -> RenderLayers {
    let mut layers = RenderLayers::none();
    if main {
        layers = layers.with(0);
    }
    if portal {
        layers = layers.with(SKY_PORTAL_SCENE_LAYER);
    }
    if multiview {
        layers = layers.with(MULTIVIEW_SCENE_LAYER);
    }
    layers
}

/// Merged depth-only sun shadow caster of one world cell (#213): every static opaque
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
/// remaps (#359) to suspend only the affected cell caster when a baked shader turns `nodraw` or
/// translucent while sibling world batches seamlessly take over shadow casting.
#[derive(Component, Debug, Clone)]
pub struct SunShadowCasterMeta {
    /// Normalized BSP shader names whose faces were merged into this caster.
    pub shaders: BTreeSet<String>,
    /// Mesh restored when remaps affecting this caster revert.
    pub mesh: Handle<Mesh>,
}

/// Marks a static opaque world batch whose sun-shadow geometry was merged into a
/// [`SunShadowCasterBatch`] (#359).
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
/// [`Mesh3d`] live (ET `R_CullSurface` skips `SF_FOLIAGE` every frame, #285).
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
    /// `false` for glass / water / blended / decal / fullbright / foliage parts (#213).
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

/// Center-ray BSP surface readout populated while Dev Tools' Shader Overlay is enabled (#124).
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
    /// Lightmap atlas pages and per-`lightmap_num` placements (`Rgba8UnormSrgb`, #213).
    pub lightmaps: MapLightmaps,
    /// Directional baked deluxemap atlas pages aligned 1:1 with [`Self::lightmaps`] (#9).
    pub deluxemaps: MapDeluxemaps,
    /// Inline brush submodel parts keyed by model index (`1` = `*1`, `2` = `*2`, ...).
    pub inline_models: HashMap<usize, Vec<SubmodelMeshPart>>,
    /// Recommended initial camera / viewer spawn transform in Bevy Y-up space.
    pub spawn_transform: Transform,
    /// Number of foliage instances expanded from BSP foliage surfaces (sum of `patchWidth`).
    pub foliage_instances: usize,
    /// Sorted PVS clusters containing sky surfaces; the sky portal camera idles while none of
    /// them is potentially visible from the main view (#207).
    pub sky_clusters: Vec<i32>,
    /// Collision model of [`Self::bsp`], built by the background map load (#211).
    pub clip: Option<Arc<ClipMap>>,
    /// Client-side `misc_gamemodel` `.md3`/`.mdc` LOD sets prefetched by the background map load,
    /// keyed by lowercase VFS path so [`super::gamemodels::spawn_misc_gamemodels_system`] avoids
    /// re-reading and re-parsing them on the main thread.
    pub prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    /// Resolved offline initial entity states (positions, rotations, tag/train attachments,
    /// visibility) from BSP spawnflags and `maps/<map>.script` `spawn` blocks.
    pub script_initial_state: Option<Arc<super::map_script::MapScriptInitialState>>,
}

/// Destination of decoded texture images: [`Assets<Image>`] on the main thread, or
/// [`StagedImages`] on a background map-load worker (#211).
pub trait ImageSink {
    /// Stores `image` and returns its strong handle.
    fn add_image(&mut self, image: Image) -> Handle<Image>;
}

impl ImageSink for Assets<Image> {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        self.add(image)
    }
}

impl ImageSink for ResMut<'_, Assets<Image>> {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        self.add(image)
    }
}

/// [`ImageSink`] for map-load workers (#211): reserves [`Assets<Image>`] handles off the main
/// thread and keeps the decoded images until [`Self::commit`] inserts them on the main thread.
pub struct StagedImages {
    provider: AssetHandleProvider,
    pending: Vec<(Handle<Image>, Image)>,
}

impl StagedImages {
    /// Creates a staging sink reserving handles from `images`.
    #[must_use]
    pub fn new(images: &Assets<Image>) -> Self {
        Self {
            provider: images.get_handle_provider(),
            pending: Vec::new(),
        }
    }

    /// Number of staged images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// `true` when nothing was staged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Creates an empty staging sink sharing the same handle provider for parallel worker shards.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            pending: Vec::new(),
        }
    }

    /// Appends every staged image from `other` into `self`.
    pub fn extend(&mut self, other: Self) {
        self.pending.extend(other.pending);
    }

    /// Inserts every staged image under its reserved handle.
    pub fn commit(self, images: &mut Assets<Image>) {
        for (handle, image) in self.pending {
            if images.insert(handle.id(), image).is_err() {
                tracing::warn!("staged map image handle expired before upload");
            }
        }
    }
}

impl ImageSink for StagedImages {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        let handle = self.provider.reserve_handle().typed::<Image>();
        self.pending.push((handle.clone(), image));
        handle
    }
}

/// Frames between a map switch / unload and the [`TextureCache`] sweep (#204): long enough for
/// the despawned map's materials to be dropped and release their image handles.
const TEXTURE_EVICTION_DELAY_FRAMES: u8 = 3;

/// `true` when the cache's own clone is the last strong reference to `handle`.
fn only_cache_holds(handle: &Handle<Image>) -> bool {
    if let Handle::Strong(strong) = handle {
        Arc::strong_count(strong) <= 1
    } else {
        false
    }
}

#[derive(Clone)]
struct CachedDiffuse {
    handle: Handle<Image>,
    found: bool,
    has_alpha: bool,
    dims: Option<(u32, u32)>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
    /// Streaming metadata retained so map switches sharing an HD texture re-register it with the
    /// new map's spatial surface bounds (`#18`).
    stream_reg: Option<PendingStreamRegistration>,
}

fn rgba_has_alpha(rgba: &RgbaImage) -> bool {
    rgba.as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] < 255)
}

#[derive(Clone)]
struct CachedImage {
    handle: Handle<Image>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

#[derive(Clone)]
struct CachedRoughness {
    handle: Handle<Image>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel (`#14`).
    has_authored_metallic: bool,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

#[derive(Clone)]
struct CachedOptionalImage {
    handle: Option<Handle<Image>>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// height maps (`#193`), indirect AO maps (`#14`), local cosmetic PBR sidecars (`#202`, `#14`),
/// and the procedural missing-texture checkerboard fallback.
///
/// Textures get CPU mip chains and `r_picmip` downscaling (#64) according to
/// [`TextureCache::quality`] and the per-shader [`TextureLoadFlags`]. Their pixels live only on
/// the GPU after upload (`RenderAssetUsages::RENDER_WORLD`, #204).
///
/// Map-scoped lifetime (#204): every lookup stamps the entry with the current map
/// [`Self::begin_map_generation`]; a few frames after a map switch or unload
/// ([`Self::schedule_eviction`]) entries that the new map never touched and that nothing but the
/// cache references any more are dropped, releasing their VRAM.
#[derive(Resource, Default, Clone)]
pub struct TextureCache {
    diffuse: HashMap<(String, bool, TextureLoadFlags), CachedDiffuse>,
    normals: HashMap<String, CachedImage>,
    roughness: HashMap<(String, u8, u8, MaterialClass), CachedRoughness>,
    heights: HashMap<String, CachedImage>,
    occlusions: HashMap<String, CachedOptionalImage>,
    /// Negative cache (#211): VFS image paths known to be absent (missing textures and `_n` /
    /// `_r` override probes), so they are not probed again with every extension.
    missing_paths: HashSet<String>,
    missing_fallback: Option<Handle<Image>>,
    /// Active picmip / filtering / anisotropy used for new loads.
    quality: TextureQuality,
    /// Mipmap filter mode (`ClassicBox` for `VisualPreset::Classic`, `LinearHighQuality` for
    /// `ET Gold`, `#18`).
    mip_filter: MipFilterMode,
    /// Whether HD world diffuse textures (`max(w, h) > streaming_base_dim`) start at reduced base
    /// mips and register with [`TextureStreamingState`] (`#18`).
    streaming_enabled: bool,
    /// Distant base-mip dimension cap (`256` or `512`) used when [`Self::streaming_enabled`] is
    /// set (`#18`).
    streaming_base_dim: u32,
    /// Whether the active GPU supports BCn block-compressed textures (`TEXTURE_COMPRESSION_BC`),
    /// enabling direct `.dds` BC7/BC3/BC1/BC5 pass-through without RGBA8 expansion (`#18`).
    supports_bc_compression: bool,
    /// Newly loaded HD textures queued for registration into [`TextureStreamingState`] (`#18`).
    pending_stream_entries: Vec<PendingStreamRegistration>,
    /// Visual Lab (`#193`): whether multi-scale Gaussian normal + height synthesis is enabled.
    multiscale_normals: bool,
    /// Visual Lab (`#202`): optional local cosmetic PBR sidecar root (`<homepath>/etgold_pbr`).
    sidecar_root: Option<std::path::PathBuf>,
    /// Optional cosmetic PBR `.pk3` sidecar packs mounted outside `etgold_vfs::Vfs` (`#14`).
    sidecar_packs: Option<Arc<CosmeticSidecarPacks>>,
    /// Last discovered `(path, byte_len)` signature for `sidecar_packs` so `.pk3`s without PBR
    /// sidecars (e.g. diffuse-only HD packs) are not re-indexed or cache-invalidated on reload.
    sidecar_packs_sig: Vec<(std::path::PathBuf, u64)>,
    /// Visual Lab (`#202`): count of cosmetic sidecar textures resolved on the current map.
    sidecar_hits: usize,
    /// Visual Lab (`#193`): whether POM is effectively enabled, i.e. whether POM-eligible
    /// materials get a height map at build time (never with Visual Lab / POM off).
    pom_heights: bool,
    /// Visual Lab (`#193`): POM-eligible materials built without a height map (POM was off) and
    /// their diffuse texture path, generated lazily once POM is switched on
    /// ([`Self::generate_pending_pom_heights`]).
    pom_height_sources: Vec<(AssetId<Q3EnhancedMaterial>, String)>,
    /// Map generation stamped on every lookup (#204).
    generation: u32,
    /// Pointer identity of the [`Vfs`] whose textures are currently cached (0 until first sync).
    vfs_id: usize,
    /// Bumped by [`Self::clear`] so holders of cached handles can rebuild.
    epoch: u32,
    /// Frames left until the scheduled eviction sweep.
    evict_in: Option<u8>,
}

impl TextureCache {
    /// Clear cached handles (picmip change, `vid_restart`, mod directory switch).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.occlusions.clear();
        self.missing_paths.clear();
        self.pending_stream_entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Clears cached handles whenever a different [`Vfs`] mount becomes active (mod switch,
    /// `sv_pure` manifest change, or per-map VFS scoping) so textures from one server or custom
    /// map cannot leak into another map.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if self.vfs_id != id {
            if self.vfs_id != 0 {
                self.clear();
            }
            self.vfs_id = id;
        }
    }

    /// Number of cached diffuse / normal / roughness / height / occlusion entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.diffuse.len()
            + self.normals.len()
            + self.roughness.len()
            + self.heights.len()
            + self
                .occlusions
                .values()
                .filter(|c| c.handle.is_some())
                .count()
    }

    /// `true` when nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of cached procedural / drop-in normal and roughness maps.
    #[must_use]
    pub fn pbr_map_count(&self) -> usize {
        self.normals.len() + self.roughness.len()
    }

    /// Incremented whenever [`Self::clear`] drops every handle.
    #[must_use]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Starts a new map generation (map load request or unload): entries not looked up again
    /// become candidates for [`Self::evict_unreferenced`]. Negative lookups are forgotten since
    /// the VFS may have gained paks (downloads) in between.
    pub fn begin_map_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.missing_paths.clear();
        self.pom_height_sources.clear();
    }

    /// Schedules [`Self::evict_unreferenced`] a few frames from now.
    pub fn schedule_eviction(&mut self) {
        self.evict_in = Some(TEXTURE_EVICTION_DELAY_FRAMES);
    }

    /// `true` while an eviction sweep is scheduled.
    #[must_use]
    pub const fn eviction_pending(&self) -> bool {
        self.evict_in.is_some()
    }

    /// Advances the scheduled sweep by one frame; returns the evicted count when it ran.
    pub fn tick_eviction(&mut self) -> Option<usize> {
        let left = self.evict_in?;
        if left > 0 {
            self.evict_in = Some(left - 1);
            return None;
        }
        self.evict_in = None;
        Some(self.evict_unreferenced())
    }

    /// Drops every entry not looked up in the current map generation that only the cache still
    /// references (#204); returns how many entries were evicted.
    pub fn evict_unreferenced(&mut self) -> usize {
        let generation = self.generation;
        let before = self.len();
        self.diffuse
            .retain(|_, c| c.generation == generation || (c.found && !only_cache_holds(&c.handle)));
        let keep = |c: &CachedImage| c.generation == generation || !only_cache_holds(&c.handle);
        self.normals.retain(|_, c| keep(c));
        self.roughness
            .retain(|_, c| c.generation == generation || !only_cache_holds(&c.handle));
        self.heights.retain(|_, c| keep(c));
        self.occlusions.retain(|_, c| {
            c.generation == generation || c.handle.as_ref().is_some_and(|h| !only_cache_holds(h))
        });
        before - self.len()
    }

    /// Copy used by a background map-load worker to decode the textures of a new map (#211).
    /// Existing entries are shared (their handles are cloned), so textures common to both maps
    /// are never decoded twice.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        let mut copy = self.clone();
        copy.evict_in = None;
        // Workers decode textures only; materials (and their lazy POM sources) are main-thread.
        copy.pom_height_sources = Vec::new();
        copy.pending_stream_entries = Vec::new();
        copy
    }

    /// Adopts the entries a map-load worker decoded into its [`Self::staging_copy`] (their
    /// images must have been committed to `Assets<Image>` by [`StagedImages::commit`]).
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id {
            return;
        }
        fn merge<K: std::hash::Hash + Eq, V>(
            dst: &mut HashMap<K, V>,
            src: HashMap<K, V>,
            generation: impl Fn(&V) -> u32,
            touch: impl Fn(&mut V, u32),
        ) {
            for (key, value) in src {
                match dst.entry(key) {
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let newest = generation(slot.get()).max(generation(&value));
                        touch(slot.get_mut(), newest);
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(value);
                    }
                }
            }
        }
        let Self {
            diffuse,
            normals,
            roughness,
            heights,
            occlusions,
            missing_paths,
            missing_fallback,
            sidecar_hits,
            pending_stream_entries,
            ..
        } = staged;
        merge(
            &mut self.diffuse,
            diffuse,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        let image_gen = |c: &CachedImage| c.generation;
        let image_touch = |c: &mut CachedImage, g: u32| c.generation = g;
        merge(&mut self.normals, normals, image_gen, image_touch);
        merge(
            &mut self.roughness,
            roughness,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        merge(&mut self.heights, heights, image_gen, image_touch);
        merge(
            &mut self.occlusions,
            occlusions,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        self.missing_paths.extend(missing_paths);
        if self.missing_fallback.is_none() {
            self.missing_fallback = missing_fallback;
        }
        self.sidecar_hits = self.sidecar_hits.max(sidecar_hits);
        for reg in pending_stream_entries {
            if !self
                .pending_stream_entries
                .iter()
                .any(|existing| existing.handle.id() == reg.handle.id())
            {
                self.pending_stream_entries.push(reg);
            }
        }
    }

    /// Configures mipmap filter mode (`ClassicBox` vs `LinearHighQuality`), HD texture mip
    /// streaming, and GPU BCn compression pass-through for the next map load (`#18`).
    pub fn configure_mip_and_streaming(
        &mut self,
        mip_filter: MipFilterMode,
        streaming_enabled: bool,
        streaming_base_dim: u32,
        supports_bc_compression: bool,
    ) {
        if self.mip_filter != mip_filter
            || self.streaming_enabled != streaming_enabled
            || self.supports_bc_compression != supports_bc_compression
        {
            self.clear();
        }
        self.mip_filter = mip_filter;
        self.streaming_enabled = streaming_enabled;
        self.streaming_base_dim = streaming_base_dim.max(256);
        self.supports_bc_compression = supports_bc_compression;
    }

    /// Drains pending HD texture streaming registrations collected during map load (`#18`).
    pub fn take_pending_stream_entries(&mut self) -> Vec<PendingStreamRegistration> {
        std::mem::take(&mut self.pending_stream_entries)
    }

    /// Configures Visual Lab PBR generation & local cosmetic sidecar options for the next map load.
    ///
    /// When `sidecar_root` is `<homepath>/etgold_pbr`, also discovers optional cosmetic PBR `.pk3`
    /// packs under `<homepath>/etgold-packs/{etgold-pbr,etgold-hd}/installed/` strictly outside
    /// `etgold_vfs::Vfs` (`#14`). Loose files under `sidecar_root` always take precedence.
    pub fn configure_visual_lab(
        &mut self,
        multiscale_normals: bool,
        sidecar_root: Option<std::path::PathBuf>,
    ) {
        let next_sig = sidecar_root
            .as_deref()
            .map(CosmeticSidecarPacks::discover_signature_from_sidecar_root)
            .unwrap_or_default();
        let packs_changed = next_sig != self.sidecar_packs_sig;
        // Avoid 24–28 failed `stat()` syscalls per texture when `<homepath>/etgold_pbr` doesn't
        // exist on disk (`.pk3` sidecar packs are still discovered relative to `sidecar_root`).
        let existing_sidecar_root = sidecar_root.as_ref().filter(|p| p.is_dir()).cloned();

        if self.multiscale_normals != multiscale_normals
            || self.sidecar_root != existing_sidecar_root
            || packs_changed
        {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.occlusions.clear();
            self.multiscale_normals = multiscale_normals;
            self.sidecar_packs = if next_sig.is_empty() {
                None
            } else {
                sidecar_root
                    .as_deref()
                    .and_then(CosmeticSidecarPacks::from_sidecar_root)
            };
            self.sidecar_packs_sig = next_sig;
            self.sidecar_root = existing_sidecar_root;
        }
        self.sidecar_hits = 0;
    }

    /// Explicitly mounts cosmetic PBR `.pk3` sidecar packs (outside `Vfs`), invalidating cached
    /// PBR maps so subsequent lookups resolve from `packs` (`#14`).
    pub fn set_sidecar_packs(&mut self, packs: Option<Arc<CosmeticSidecarPacks>>) {
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.occlusions.clear();
        self.sidecar_packs_sig = packs
            .as_deref()
            .map(|p| p.signature().to_vec())
            .unwrap_or_default();
        self.sidecar_packs = packs;
    }

    fn resolve_sidecar(&self, base_key: &str, suffix: &str) -> Option<RgbaImage> {
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        resolve_cosmetic_sidecar_with_packs(
            self.sidecar_root.as_deref(),
            self.sidecar_packs.as_deref(),
            base_key,
            suffix,
        )
    }

    /// Sets whether POM is effectively enabled (`#193`): only then do POM-eligible materials get
    /// a height map at build time. With POM off, eligible materials are remembered instead and
    /// their height maps are generated lazily if POM is switched on later.
    pub fn set_pom_heights(&mut self, enabled: bool) {
        self.pom_heights = enabled;
    }

    /// Whether POM-eligible materials currently get height maps at build time (`#193`).
    #[must_use]
    pub const fn pom_heights(&self) -> bool {
        self.pom_heights
    }

    /// Remembers a POM-eligible material built without a height map (`#193`).
    pub fn note_pom_height_source(&mut self, material: AssetId<Q3EnhancedMaterial>, path: &str) {
        self.pom_height_sources.push((material, path.to_owned()));
    }

    /// Number of POM-eligible materials still waiting for a lazily generated height map.
    #[must_use]
    pub fn pending_pom_heights(&self) -> usize {
        self.pom_height_sources.len()
    }

    /// Lazily generates (or loads the cached / `_h` sidecar) height maps of up to `budget`
    /// pending POM-eligible materials (`#193`) and attaches them, so switching `r_expPom` on
    /// mid-map does not need a reload. Enables build-time heights for later materials. Returns
    /// how many materials received a height map.
    pub fn generate_pending_pom_heights(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        materials: &mut Assets<Q3EnhancedMaterial>,
        budget: usize,
    ) -> usize {
        self.pom_heights = true;
        let mut attached = 0;
        let mut spent = 0;
        while spent < budget {
            let Some((id, path)) = self.pom_height_sources.pop() else {
                break;
            };
            // Released (previous map, replaced remap) or already given a height map.
            if materials
                .get(id)
                .is_none_or(|m| m.extension.height_texture.is_some())
            {
                continue;
            }
            spent += 1;
            let Some(height) = self.load_or_generate_height(vfs, images, &path, None) else {
                continue;
            };
            if let Some(mut mat) = materials.get_mut(id) {
                mat.extension.height_texture = Some(height);
                attached += 1;
            }
        }
        attached
    }

    /// Count of cosmetic PBR sidecar textures resolved on the most recently loaded map (`#202`).
    #[must_use]
    pub const fn sidecar_hits(&self) -> usize {
        self.sidecar_hits
    }

    /// Returns cached `(width, height)` dimensions of a diffuse texture, if known.
    #[must_use]
    pub fn cached_diffuse_dims(
        &self,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<(u32, u32)> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        self.diffuse.get(&key).and_then(|c| c.dims)
    }

    /// Active texture quality.
    #[must_use]
    pub fn quality(&self) -> TextureQuality {
        self.quality
    }

    /// Updates the texture quality. A new `r_picmip` drops cached textures so the next map
    /// load decodes them at the new size (latched, like ET); filter / anisotropy changes are
    /// applied to every cached texture immediately.
    ///
    /// Returns `false` when some cached texture already lives only on the GPU and kept its old
    /// sampler: the caller must [`Self::clear`] and reload the textures (#204).
    pub fn set_quality(&mut self, quality: TextureQuality, images: &mut Assets<Image>) -> bool {
        if quality == self.quality {
            return true;
        }
        let picmip_changed = quality.picmip != self.quality.picmip;
        self.quality = quality;
        if picmip_changed {
            self.clear();
            return true;
        }
        let handles: Vec<Handle<Image>> = self
            .diffuse
            .values()
            .map(|c| c.handle.clone())
            .chain(self.normals.values().map(|c| c.handle.clone()))
            .chain(self.roughness.values().map(|c| c.handle.clone()))
            .chain(self.heights.values().map(|c| c.handle.clone()))
            .collect();
        let mut all_retuned = true;
        for handle in handles {
            if Some(&handle) == self.missing_fallback.as_ref() {
                continue;
            }
            // Inspect first: `get_mut` on a GPU-only image would queue a failing re-extraction.
            if images
                .get(&handle)
                .is_some_and(|image| image.data.is_none())
            {
                all_retuned = false;
                continue;
            }
            if let Some(mut image) = images.get_mut(&handle) {
                quality.retune_image_sampler(&mut image);
            }
        }
        all_retuned
    }

    /// Builds a GPU-only image (with mip chain unless `flags.mipmaps` is off) and sampler.
    fn make_image(
        &self,
        rgba: &RgbaImage,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image =
            build_texture_image_with_filter(rgba, format, flags.mipmaps, clamped, self.mip_filter);
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(clamped, has_mips));
        image.asset_usage = RenderAssetUsages::RENDER_WORLD;
        image
    }

    /// Builds a GPU-only image from owned RGBA8 bytes without cloning level 0.
    fn make_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image = build_texture_image_with_options(
            width,
            height,
            raw,
            format,
            flags.mipmaps,
            clamped,
            self.mip_filter,
        );
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(clamped, has_mips));
        image.asset_usage = RenderAssetUsages::RENDER_WORLD;
        image
    }

    /// Builds a GPU-only linear tangent-space normal map, renormalizing mip vectors in `ET Gold`
    /// (`#18`).
    fn make_normal_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        flags: TextureLoadFlags,
    ) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality && flags.mipmaps {
            let (mut image, _lengths) =
                build_normal_texture_image_from_raw(width, height, raw, true);
            let has_mips = image.texture_descriptor.mip_level_count > 1;
            image.sampler =
                ImageSampler::Descriptor(self.quality.sampler_descriptor(false, has_mips));
            image.asset_usage = RenderAssetUsages::RENDER_WORLD;
            image
        } else {
            self.make_image_from_raw(width, height, raw, TextureFormat::Rgba8Unorm, false, flags)
        }
    }

    /// Builds a GPU-only linear glTF ORM map (`#18`).
    fn make_orm_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        flags: TextureLoadFlags,
    ) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality && flags.mipmaps {
            let mut image = build_orm_texture_image_from_raw(width, height, raw, true, None);
            let has_mips = image.texture_descriptor.mip_level_count > 1;
            image.sampler =
                ImageSampler::Descriptor(self.quality.sampler_descriptor(false, has_mips));
            image.asset_usage = RenderAssetUsages::RENDER_WORLD;
            image
        } else {
            self.make_image_from_raw(width, height, raw, TextureFormat::Rgba8Unorm, false, flags)
        }
    }

    /// Decodes `path` from the VFS, remembering absent paths (#211).
    fn decode_vfs(&mut self, vfs: &Vfs, path: &str) -> Option<RgbaImage> {
        let key = path.trim().replace('\\', "/").to_ascii_lowercase();
        if self.missing_paths.contains(&key) {
            return None;
        }
        let decoded = decode_rgba_from_vfs(vfs, path);
        if decoded.is_none() {
            self.missing_paths.insert(key);
        }
        decoded
    }

    /// Decodes the picmipped source image procedural PBR maps of `texture_path` derive from
    /// (decoded once and shared by the normal, roughness and height maps, #211).
    pub fn decode_pbr_source(&mut self, vfs: &Vfs, texture_path: &str) -> Option<RgbaImage> {
        let raw = self.decode_vfs(vfs, texture_path)?;
        Some(apply_picmip(
            raw,
            TextureLoadFlags::default().picmip_levels(&self.quality),
        ))
    }

    /// `true` when a normal / roughness (or, with `want_height`, height) map of
    /// `texture_path` still has to be loaded or generated.
    #[must_use]
    pub fn pbr_maps_missing(
        &self,
        texture_path: &str,
        base_roughness: f32,
        metallic: f32,
        want_height: bool,
    ) -> bool {
        self.pbr_maps_missing_for_class(
            texture_path,
            base_roughness,
            metallic,
            MaterialClass::Generic,
            want_height,
        )
    }

    /// Class-aware [`Self::pbr_maps_missing`] used by [`load_shader_textures`] (#15).
    #[must_use]
    pub fn pbr_maps_missing_for_class(
        &self,
        texture_path: &str,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
        want_height: bool,
    ) -> bool {
        let base_key = normalize_shader_name(texture_path);
        let want_rough = Self::needs_procedural_orm(base_roughness, metallic)
            || self.sidecar_root.is_some()
            || self.sidecar_packs.is_some();
        !self.normals.contains_key(&base_key)
            || (want_rough
                && !self.roughness.contains_key(&roughness_key(
                    base_key.clone(),
                    base_roughness,
                    metallic,
                    material_class,
                )))
            || (want_height && !self.heights.contains_key(&base_key))
    }

    /// Matte dielectrics (`metallic <= 0.01 && base_roughness >= 0.55`) get no perceptible gain
    /// from a procedural ORM map — Bevy's scalar `perceptual_roughness` / `metallic` avoids
    /// allocating an extra uncompressed texture per wall surface.
    #[inline]
    fn needs_procedural_orm(base_roughness: f32, metallic: f32) -> bool {
        metallic > 0.01 || base_roughness < 0.55
    }

    /// Return (or lazily create) the high-contrast magenta/charcoal checkerboard fallback image.
    pub fn missing_fallback<S: ImageSink + ?Sized>(&mut self, images: &mut S) -> Handle<Image> {
        self.missing_fallback
            .get_or_insert_with(|| images.add_image(create_missing_texture_image()))
            .clone()
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, Option<Arc<RgbaImage>>)`.
    /// Never panics on missing or malformed image files; falls back to the checkerboard image.
    ///
    /// Note: decoded RGBA pixels are returned transiently on cache miss for procedural PBR map
    /// generation and are not retained permanently in the cache.
    pub fn load_diffuse<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        self.load_diffuse_with(
            vfs,
            images,
            texture_path,
            clamped,
            TextureLoadFlags::default(),
        )
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, has_alpha)` where
    /// `has_alpha` is `true` iff any decoded pixel has `alpha < 255` (`false` for fallback, #354).
    ///
    /// Used for dynamic/prop `.md3`/`.mdm` models that spawn after world streaming registration,
    /// so it loads at full resolution (`allow_streaming = false`, #18).
    pub fn load_diffuse_with_alpha<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, bool) {
        let flags = TextureLoadFlags::default();
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let (handle, _) =
            self.load_diffuse_with_streaming(vfs, images, texture_path, clamped, flags, false);
        let has_alpha = self.diffuse.get(&key).is_some_and(|c| c.has_alpha);
        (handle, has_alpha)
    }

    /// [`Self::load_diffuse`] honouring a shader's `nopicmip` / `nomipmaps` flags.
    pub fn load_diffuse_with<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        self.load_diffuse_with_streaming(vfs, images, texture_path, clamped, flags, true)
    }

    /// [`Self::load_diffuse_with`] with explicit opt-in/out for HD distance mip streaming
    /// (`allow_streaming = false` for dynamic models/weapons that should stay full-res, `#18`).
    pub fn load_diffuse_with_streaming<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
        allow_streaming: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let normalized_key = normalize_shader_name(texture_path);
        let key = (normalized_key.clone(), clamped, flags);
        let generation = self.generation;
        if let Some(cached) = self.diffuse.get_mut(&key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let reg = (self.streaming_enabled && allow_streaming)
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return (handle, None);
        }

        // Fast GPU block-compressed `.dds` (BC7 / BC3 / BC1 / BC5) pass-through (~4× lower VRAM,
        // #18) when supported by the active device. Falls back transparently to RGBA8 decode.
        if self.supports_bc_compression
            && let Some((resolved, bytes)) = read_vfs_texture_bytes(vfs, texture_path)
            && resolved.to_ascii_lowercase().ends_with(".dds")
            && let Some(dds) = parse_compressed_dds(&bytes, true, MAX_TEXTURE_DIM)
            && (flags.mipmaps || dds.mip_level_count == 1)
        {
            let picmip = flags.picmip_levels(&self.quality);
            if let Some((full_w, full_h, full_mips, _)) = dds.slice_from_mip(picmip) {
                let base_skip = if self.streaming_enabled
                    && allow_streaming
                    && flags.mipmaps
                    && flags.allow_picmip
                    && full_mips > 1
                {
                    streaming_base_mip_skip(full_w, full_h, self.streaming_base_dim.max(256))
                } else {
                    0
                };
                let total_skip = picmip.saturating_add(base_skip);
                let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
                let sampler = self.quality.sampler_descriptor(clamped, has_mips);
                if let Some(image) =
                    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
                {
                    let tail = if base_skip > 0 {
                        image.data.as_ref().map(|d| StreamedMipTail {
                            width: image.texture_descriptor.size.width,
                            height: image.texture_descriptor.size.height,
                            mip_level_count: image.texture_descriptor.mip_level_count,
                            format: image.texture_descriptor.format,
                            mip_skip: base_skip,
                            data: Arc::new(d.clone()),
                        })
                    } else {
                        None
                    };
                    let fmt = image.texture_descriptor.format;
                    let handle = images.add_image(image);
                    let stream_reg = (base_skip > 0).then(|| PendingStreamRegistration {
                        handle: handle.clone(),
                        vfs_path: texture_path.to_owned(),
                        normalized_key: normalized_key.clone(),
                        full_width: full_w,
                        full_height: full_h,
                        format: fmt,
                        clamped,
                        flags,
                        mip_filter: self.mip_filter,
                        compressed_dds: true,
                        current_mip_skip: base_skip,
                        base_mip_skip: base_skip,
                        demoted_tail: tail,
                    });
                    if let Some(ref reg) = stream_reg {
                        self.pending_stream_entries.push(reg.clone());
                    }
                    self.diffuse.insert(
                        key,
                        CachedDiffuse {
                            handle: handle.clone(),
                            found: true,
                            has_alpha: dds.has_alpha,
                            dims: Some((dds.width, dds.height)),
                            generation,
                            stream_reg,
                        },
                    );
                    return (handle, None);
                }
            }
        }

        let (entry, transient_rgba) = match self.decode_vfs(vfs, texture_path) {
            Some(rgba) => {
                let dims = Some(rgba.dimensions());
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let base_skip = if self.streaming_enabled
                    && allow_streaming
                    && flags.mipmaps
                    && flags.allow_picmip
                {
                    streaming_base_mip_skip(
                        rgba.width(),
                        rgba.height(),
                        self.streaming_base_dim.max(256),
                    )
                } else {
                    0
                };
                let (image, stream_reg_tail) = if base_skip > 0 {
                    let full_img = build_texture_image_with_filter(
                        &rgba,
                        TextureFormat::Rgba8UnormSrgb,
                        true,
                        clamped,
                        self.mip_filter,
                    );
                    let full_w = full_img.texture_descriptor.size.width;
                    let full_h = full_img.texture_descriptor.size.height;
                    if let Some(full_data) = full_img.data.as_deref()
                        && let Some((sw, sh, smips, sdata)) =
                            slice_uncompressed_mip_chain(full_w, full_h, 4, full_data, base_skip)
                    {
                        let shared_tail = Arc::new(sdata.clone());
                        let mut sliced_img = Image::new_uninit(
                            Extent3d {
                                width: sw,
                                height: sh,
                                depth_or_array_layers: 1,
                            },
                            TextureDimension::D2,
                            TextureFormat::Rgba8UnormSrgb,
                            RenderAssetUsages::RENDER_WORLD,
                        );
                        sliced_img.texture_descriptor.mip_level_count = smips;
                        sliced_img.sampler = ImageSampler::Descriptor(
                            self.quality.sampler_descriptor(clamped, smips > 1),
                        );
                        sliced_img.data = Some(sdata);
                        let tail = StreamedMipTail {
                            width: sw,
                            height: sh,
                            mip_level_count: smips,
                            format: TextureFormat::Rgba8UnormSrgb,
                            mip_skip: base_skip,
                            data: shared_tail,
                        };
                        (sliced_img, Some((full_w, full_h, tail)))
                    } else {
                        (
                            self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags),
                            None,
                        )
                    }
                } else {
                    (
                        self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags),
                        None,
                    )
                };
                let handle = images.add_image(image);
                let stream_reg =
                    stream_reg_tail.map(|(full_w, full_h, tail)| PendingStreamRegistration {
                        handle: handle.clone(),
                        vfs_path: texture_path.to_owned(),
                        normalized_key,
                        full_width: full_w,
                        full_height: full_h,
                        format: TextureFormat::Rgba8UnormSrgb,
                        clamped,
                        flags,
                        mip_filter: self.mip_filter,
                        compressed_dds: false,
                        current_mip_skip: base_skip,
                        base_mip_skip: base_skip,
                        demoted_tail: Some(tail),
                    });
                if let Some(ref reg) = stream_reg {
                    self.pending_stream_entries.push(reg.clone());
                }
                (
                    CachedDiffuse {
                        handle,
                        found: true,
                        has_alpha,
                        dims,
                        generation,
                        stream_reg,
                    },
                    Some(Arc::new(rgba)),
                )
            }
            None => {
                tracing::debug!(
                    texture = texture_path,
                    "texture missing in VFS; using fallback checkerboard"
                );
                (
                    CachedDiffuse {
                        handle: self.missing_fallback(images),
                        found: false,
                        has_alpha: false,
                        dims: None,
                        generation,
                        stream_reg: None,
                    },
                    None,
                )
            }
        };

        let handle = entry.handle.clone();
        self.diffuse.insert(key, entry);
        (handle, transient_rgba)
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `Some(Handle<Image>)` only when the
    /// texture actually exists in `Vfs` (avoiding double decodes when callers need a missing-asset
    /// fallback different from the checkerboard).
    pub fn load_diffuse_if_present<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<Handle<Image>> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let generation = self.generation;
        if let Some(cached) = self.diffuse.get_mut(&key) {
            cached.generation = generation;
            return cached.found.then(|| cached.handle.clone());
        }

        let entry = match self.decode_vfs(vfs, texture_path) {
            Some(rgba) => {
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let (w, h) = rgba.dimensions();
                let image = self.make_image_from_raw(
                    w,
                    h,
                    rgba.into_raw(),
                    TextureFormat::Rgba8UnormSrgb,
                    clamped,
                    flags,
                );
                CachedDiffuse {
                    handle: images.add_image(image),
                    found: true,
                    has_alpha,
                    dims: Some((w, h)),
                    generation,
                    stream_reg: None,
                }
            }
            None => CachedDiffuse {
                handle: self.missing_fallback(images),
                found: false,
                has_alpha: false,
                dims: None,
                generation,
                stream_reg: None,
            },
        };
        let found_handle = entry.found.then(|| entry.handle.clone());
        self.diffuse.insert(key, entry);
        found_handle
    }

    /// Picmips a single-channel cosmetic sidecar (`_h` height or `_ao`/`_orm` R-channel occlusion)
    /// and uploads its red channel as a linear `R8Unorm` mip-mapped image (`#362`, `#14`).
    fn upload_sidecar_r8<S: ImageSink + ?Sized>(
        &self,
        images: &mut S,
        sidecar: RgbaImage,
    ) -> Handle<Image> {
        let rgba = apply_picmip(
            sidecar,
            TextureLoadFlags::default().picmip_levels(&self.quality),
        );
        let (w, h) = rgba.dimensions();
        let r8: Vec<u8> = rgba.pixels().map(|p| p[0]).collect();
        images.add_image(self.make_image_from_raw(
            w,
            h,
            r8,
            TextureFormat::R8Unorm,
            false,
            TextureLoadFlags::default(),
        ))
    }

    /// Load a drop-in normal map override (`<base>_n.{tga,png,jpg,dds}`) from VFS, or generate
    /// and cache a procedural multi-scale normal map from `diffuse_rgba`.
    ///
    /// When `want_height` is `false` (POM off or non-POM surface), skips generating, uploading,
    /// and caching the procedural height map (#362).
    pub fn load_or_generate_normal<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_normal_for_class(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            MaterialClass::Generic,
            want_height,
        )
    }

    /// Class-aware [`Self::load_or_generate_normal`] scaling multi-scale procedural normal relief
    /// by [`MaterialClass::normal_strength`] (#15).
    pub fn load_or_generate_normal_for_class<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        material_class: MaterialClass,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_normal_with_pyramid(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            None,
            material_class,
            want_height,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn load_or_generate_normal_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        shared_pyramid: Option<&MultiscaleLuma>,
        material_class: MaterialClass,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.normals.get_mut(&base_key) {
            cached.generation = generation;
            return Some(cached.handle.clone());
        }

        // Prefer local Visual Lab cosmetic PBR sidecar (`<homepath>/etgold_pbr/<path>_n.*` or
        // cosmetic PBR `.pk3` packs, #202, #14), then VFS drop-in override `<path>_n.<ext>`,
        // then class-tuned multi-scale procedural.
        let override_base = format!("{base_key}_n");
        let sidecar_n = self.resolve_sidecar(&base_key, "_n");
        if sidecar_n.is_some() {
            self.sidecar_hits += 1;
        }
        let override_rgba = match sidecar_n {
            Some(img) => Some(img),
            None => self.decode_vfs(vfs, &override_base),
        };
        let handle = if let Some(override_rgba) = override_rgba {
            let rgba = apply_picmip(
                override_rgba,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            let img =
                self.make_normal_image_from_raw(w, h, rgba.into_raw(), TextureLoadFlags::default());
            images.add_image(img)
        } else {
            let decoded_fallback;
            let owned_pyramid;
            let pyramid = if let Some(p) = shared_pyramid {
                p
            } else {
                let rgba = match diffuse_rgba {
                    Some(r) => r,
                    None => {
                        decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                        &decoded_fallback
                    }
                };
                owned_pyramid = MultiscaleLuma::from_diffuse(rgba);
                &owned_pyramid
            };
            if self.multiscale_normals && want_height && !self.heights.contains_key(&base_key) {
                let sidecar_h = self.resolve_sidecar(&base_key, "_h");
                let h_handle = if let Some(sidecar_h) = sidecar_h {
                    self.sidecar_hits += 1;
                    self.upload_sidecar_r8(images, sidecar_h)
                } else {
                    let height_img = pyramid.height_map();
                    images.add_image(self.with_mips(height_img))
                };
                self.heights.insert(
                    base_key.clone(),
                    CachedImage {
                        handle: h_handle,
                        generation,
                    },
                );
            }
            let (w, h, raw) = pyramid.normal_rgba(material_class.normal_strength());
            let img = self.make_normal_image_from_raw(w, h, raw, TextureLoadFlags::default());
            images.add_image(img)
        };

        self.normals.insert(
            base_key,
            CachedImage {
                handle: handle.clone(),
                generation,
            },
        );
        Some(handle)
    }

    /// Loads an optional cosmetic height map (`_h` sidecar `#202`/`#14`, or multi-scale height
    /// `#193`) as a 1-channel `R8Unorm` texture (#362).
    pub fn load_or_generate_height<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_height_with_pyramid(vfs, images, texture_path, diffuse_rgba, None)
    }

    fn load_or_generate_height_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        shared_pyramid: Option<&MultiscaleLuma>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.heights.get_mut(&base_key) {
            cached.generation = generation;
            return Some(cached.handle.clone());
        }
        if let Some(sidecar_h) = self.resolve_sidecar(&base_key, "_h") {
            self.sidecar_hits += 1;
            let handle = self.upload_sidecar_r8(images, sidecar_h);
            self.heights.insert(
                base_key,
                CachedImage {
                    handle: handle.clone(),
                    generation,
                },
            );
            return Some(handle);
        }
        let height_img = if let Some(pyramid) = shared_pyramid {
            pyramid.height_map()
        } else {
            let decoded_fallback;
            let rgba = match diffuse_rgba {
                Some(r) => r,
                None => {
                    decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                    &decoded_fallback
                }
            };
            generate_multiscale_height_map(rgba)
        };
        let handle = images.add_image(self.with_mips(height_img));
        self.heights.insert(
            base_key,
            CachedImage {
                handle: handle.clone(),
                generation,
            },
        );
        Some(handle)
    }

    /// Load a drop-in roughness map (`<base>_r.<ext>`) from VFS or generate and cache a procedural
    /// metallic-roughness texture from `diffuse_rgba` and PBR hints.
    pub fn load_or_generate_roughness<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_roughness_for_class(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            base_roughness,
            metallic,
            MaterialClass::Generic,
        )
    }

    /// Class-aware [`Self::load_or_generate_roughness`] using [`MaterialClass::roughness_range`]
    /// and local contrast/edge variance (#15).
    #[allow(clippy::too_many_arguments)]
    pub fn load_or_generate_roughness_for_class<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_roughness_with_meta(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            base_roughness,
            metallic,
            material_class,
        )
        .map(|(handle, _)| handle)
    }

    /// Class-aware metallic-roughness loader returning `(handle, has_authored_metallic)` (`#14`).
    ///
    /// Independently resolves cosmetic `_orm` (packed `R = AO`, `G = Roughness`, `B = Metallic`),
    /// `_r` (roughness), and `_m` (metallic) sidecars (plus VFS `<base>_r` overrides), falling
    /// back to procedural roughness or metallic for whichever channel is not overridden. When
    /// `_orm` is present, its `R` channel also populates the indirect occlusion cache unless an
    /// explicit `_ao` sidecar overrides it.
    #[allow(clippy::too_many_arguments)]
    pub fn load_or_generate_roughness_with_meta<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> Option<(Handle<Image>, bool)> {
        self.load_or_generate_roughness_with_pyramid(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            None,
            base_roughness,
            metallic,
            material_class,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn load_or_generate_roughness_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        shared_pyramid: Option<&MultiscaleLuma>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> Option<(Handle<Image>, bool)> {
        let base_key = normalize_shader_name(texture_path);
        let cache_key = roughness_key(base_key.clone(), base_roughness, metallic, material_class);
        let generation = self.generation;
        if let Some(cached) = self.roughness.get_mut(&cache_key) {
            cached.generation = generation;
            return Some((cached.handle.clone(), cached.has_authored_metallic));
        }

        let sidecar_orm = self.resolve_sidecar(&base_key, "_orm");
        let sidecar_r = self.resolve_sidecar(&base_key, "_r");
        let sidecar_m = self.resolve_sidecar(&base_key, "_m");
        if sidecar_orm.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_r.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_m.is_some() {
            self.sidecar_hits += 1;
        }
        let has_authored_metallic = sidecar_m.is_some() || sidecar_orm.is_some();

        let vfs_r = if sidecar_r.is_none() && sidecar_orm.is_none() {
            let override_base = format!("{base_key}_r");
            self.decode_vfs(vfs, &override_base)
        } else {
            None
        };

        let handle = if sidecar_orm.is_none()
            && sidecar_r.is_none()
            && sidecar_m.is_none()
            && vfs_r.is_none()
        {
            // Skip procedural ORM synthesis on matte dielectric surfaces: scalar roughness &
            // metallic on StandardMaterial avoid allocating an extra texture per wall surface.
            if !Self::needs_procedural_orm(base_roughness, metallic) {
                return None;
            }
            let (w, h, raw) = if let Some(pyramid) = shared_pyramid {
                pyramid.roughness_orm_rgba(base_roughness, metallic, material_class)
            } else {
                let decoded_fallback;
                let rgba = match diffuse_rgba {
                    Some(r) => r,
                    None => {
                        decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                        &decoded_fallback
                    }
                };
                procedural_roughness_rgba(rgba, base_roughness, metallic, material_class)
            };
            images.add_image(self.make_orm_image_from_raw(w, h, raw, TextureLoadFlags::default()))
        } else {
            // Only synthesize procedural ORM pixels when an un-overridden channel needs them:
            // - `_m` alone (no `_r`, `_orm`, or VFS `_r`) needs procedural roughness in G.
            // - `_r` alone on a heuristic-metal shader (`metallic > 0.01`) needs procedural B.
            let needs_proc_rough = sidecar_r.is_none() && sidecar_orm.is_none() && vfs_r.is_none();
            let needs_proc_metal = sidecar_m.is_none()
                && sidecar_orm.is_none()
                && sidecar_r.is_some()
                && metallic > 0.01;
            let proc_orm = if needs_proc_rough || needs_proc_metal {
                if let Some(pyramid) = shared_pyramid {
                    Some(pyramid.roughness_orm_rgba(base_roughness, metallic, material_class))
                } else {
                    let decoded_fallback;
                    let source = match diffuse_rgba {
                        Some(r) => Some(r),
                        None => {
                            decoded_fallback = self.decode_pbr_source(vfs, texture_path);
                            decoded_fallback.as_ref()
                        }
                    };
                    source.map(|rgba| {
                        procedural_roughness_rgba(rgba, base_roughness, metallic, material_class)
                    })
                }
            } else {
                None
            };

            let composed = compose_metallic_roughness_sidecars(
                sidecar_orm.as_ref(),
                sidecar_r.as_ref(),
                sidecar_m.as_ref(),
                vfs_r.as_ref(),
                proc_orm
                    .as_ref()
                    .map(|(pw, ph, data)| (*pw, *ph, data.as_slice())),
                base_roughness,
                metallic,
            );
            let rgba = apply_picmip(
                composed,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            let mr_handle = images.add_image(self.make_orm_image_from_raw(
                w,
                h,
                rgba.into_raw(),
                TextureLoadFlags::default(),
            ));

            // When `_orm` is present, wire its R channel as `occlusion_texture` (sharing the GPU
            // image handle) unless an explicit `_ao` sidecar overrides it (`#14`).
            if sidecar_orm.is_some() && !self.occlusions.contains_key(&base_key) {
                let ao_handle = if let Some(sidecar_ao) = self.resolve_sidecar(&base_key, "_ao") {
                    self.sidecar_hits += 1;
                    self.upload_sidecar_r8(images, sidecar_ao)
                } else {
                    mr_handle.clone()
                };
                self.occlusions.insert(
                    base_key,
                    CachedOptionalImage {
                        handle: Some(ao_handle),
                        generation,
                    },
                );
            }
            mr_handle
        };

        self.roughness.insert(
            cache_key,
            CachedRoughness {
                handle: handle.clone(),
                has_authored_metallic,
                generation,
            },
        );
        Some((handle, has_authored_metallic))
    }

    /// Loads an optional cosmetic indirect ambient occlusion sidecar (`_ao`, or `_orm` R-channel
    /// fallback) for `StandardMaterial::occlusion_texture` (`#14`).
    pub fn load_occlusion_sidecar<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        texture_path: &str,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.occlusions.get_mut(&base_key) {
            cached.generation = generation;
            return cached.handle.clone();
        }
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        let handle = if let Some(sidecar_ao) = self.resolve_sidecar(&base_key, "_ao") {
            self.sidecar_hits += 1;
            Some(self.upload_sidecar_r8(images, sidecar_ao))
        } else if let Some(sidecar_orm) = self.resolve_sidecar(&base_key, "_orm") {
            self.sidecar_hits += 1;
            Some(self.upload_sidecar_r8(images, sidecar_orm))
        } else {
            None
        };
        self.occlusions.insert(
            base_key,
            CachedOptionalImage {
                handle: handle.clone(),
                generation,
            },
        );
        handle
    }

    /// Rebuilds a procedurally generated single-level map with a mip chain (filtered normals
    /// are renormalised by the PBR shader) directly from its owned pixel buffer.
    fn with_mips(&self, generated: Image) -> Image {
        let size = generated.texture_descriptor.size;
        let format = generated.texture_descriptor.format;
        let Some(data) = generated.data else {
            return create_missing_texture_image();
        };
        self.make_image_from_raw(
            size.width,
            size.height,
            data,
            format,
            false,
            TextureLoadFlags::default(),
        )
    }
}

/// Roughness cache key: `(texture, roughness %, metallic %, material_class)`.
fn roughness_key(
    base_key: String,
    base_roughness: f32,
    metallic: f32,
    material_class: MaterialClass,
) -> (String, u8, u8, MaterialClass) {
    let r_q = (base_roughness.clamp(0.0, 1.0) * 100.0).round() as u8;
    let m_q = (metallic.clamp(0.0, 1.0) * 100.0).round() as u8;
    (base_key, r_q, m_q, material_class)
}

/// Procedurally generate a 64×64 high-contrast magenta / charcoal checkerboard fallback [`Image`].
#[must_use]
pub fn create_missing_texture_image() -> Image {
    const SIZE: u32 = 64;
    const CELL: u32 = 8;
    const MAGENTA: [u8; 4] = [255, 0, 220, 255];
    const CHARCOAL: [u8; 4] = [30, 30, 36, 255];

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let even = ((x / CELL) + (y / CELL)).is_multiple_of(2);
            data.extend_from_slice(if even { &MAGENTA } else { &CHARCOAL });
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("etgold_missing_checkerboard");
    image
}

/// Maximum decode buffer allocation for untrusted VFS textures (64 MiB, #360).
const MAX_TEXTURE_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
/// Maximum vertices emitted per foliage batch to bound untrusted BSP foliage expansion (#360).
const MAX_FOLIAGE_BATCH_VERTICES: usize = 262_144;

fn texture_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_TEXTURE_DIM);
    limits.max_image_height = Some(MAX_TEXTURE_DIM);
    limits.max_alloc = Some(MAX_TEXTURE_DECODE_ALLOC);
    limits
}

fn decode_with_limits(bytes: &[u8], format: Option<ImageFormat>) -> Option<RgbaImage> {
    let mut reader = match format {
        Some(fmt) => image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?,
    };
    reader.limits(texture_decode_limits());
    let rgba = reader.decode().ok()?.to_rgba8();
    if rgba.width() == 0
        || rgba.height() == 0
        || rgba.width() > MAX_TEXTURE_DIM
        || rgba.height() > MAX_TEXTURE_DIM
    {
        return None;
    }
    Some(rgba)
}

fn decode_image_bytes(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    // TGA has no magic header, so magic-byte sniffing cannot auto-detect it; use the
    // filename extension first and fall back to magic-byte sniffing, enforcing dimension
    // and allocation limits on untrusted assets (#360).
    if let Some((_, ext)) = path.rsplit_once('.')
        && let Some(fmt) = ImageFormat::from_extension(ext)
        && let Some(rgba) = decode_with_limits(bytes, Some(fmt))
    {
        return Some(rgba);
    }
    decode_with_limits(bytes, None)
}

fn vfs_texture_candidates(path: &str) -> Option<Vec<String>> {
    let trimmed = path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('$') {
        return None;
    }
    let stem = normalize_shader_name(&trimmed);
    let mut candidates = Vec::with_capacity(TEXTURE_EXTENSIONS.len() + 1);
    if trimmed.contains('.') {
        candidates.push(trimmed);
    }
    for ext in TEXTURE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if !candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&candidate))
        {
            candidates.push(candidate);
        }
    }
    Some(candidates)
}

/// Reads the raw bytes of the highest-precedence VFS texture file matching `path` (`.tga`, `.jpg`,
/// `.jpeg`, `.png`, `.dds`), returning `(resolved_vfs_path, bytes)` (#18).
pub(crate) fn read_vfs_texture_bytes(vfs: &Vfs, path: &str) -> Option<(String, Vec<u8>)> {
    let candidates = vfs_texture_candidates(path)?;
    vfs.read_first_by_layer_precedence(&candidates)
        .ok()
        .map(|(resolved, bytes)| (resolved.to_owned(), bytes))
}

/// Attempt to read and decode an image (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) from `Vfs`.
///
/// Resolves across VFS layers in precedence order first so higher-priority paks (such as HD
/// texture packs or mods shipping `.jpg` overrides for stock `.tga` textures) always win over
/// lower-priority paks, while ties within the same layer prefer the requested extension and then
/// [`TEXTURE_EXTENSIONS`].
pub(crate) fn decode_rgba_from_vfs(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let candidates = vfs_texture_candidates(path)?;

    // Prefer highest-precedence VFS layer across all candidate extensions.
    let mut failed_candidate: Option<String> = None;
    if let Ok((resolved, bytes)) = vfs.read_first_by_layer_precedence(&candidates) {
        if let Some(rgba) = decode_image_bytes(&bytes, resolved) {
            return Some(rgba);
        }
        failed_candidate = Some(resolved.to_owned());
    }

    // Fallback: if the winning override failed to decode, try the remaining candidates so a
    // malformed override degrades gracefully to another extension.
    for candidate in &candidates {
        if failed_candidate
            .as_deref()
            .is_some_and(|failed| failed.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        if vfs.exists(candidate)
            && let Ok(bytes) = vfs.read_bytes(candidate)
            && let Some(rgba) = decode_image_bytes(&bytes, candidate)
        {
            return Some(rgba);
        }
    }

    None
}

/// Undeformed Z-up source geometry captured for CPU `deformVertexes` evaluation.
#[derive(Debug, Clone, Default)]
struct DeformCapture {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    uvs: Vec<glam::Vec2>,
    quads: Vec<u32>,
    autosprite: bool,
}

/// Intermediate CPU vertex/index accumulator for a single `(cluster, shader, lightmap)` mesh batch.
#[derive(Default)]
struct MeshBatchBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uv0s: Vec<[f32; 2]>,
    uv1s: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    /// Per-vertex tangents: explicit analytic patch tangents (`w = ±1`), `[0; 4]` elsewhere.
    tangents: Vec<[f32; 4]>,
    /// Number of vertices carrying explicit patch tangents.
    explicit_tangents: usize,
    indices: Vec<u32>,
    clusters: BTreeSet<i32>,
    /// Shader-driven vertex colour encoding shared by every face in the batch.
    color_encoding: VertexColorEncoding,
    /// Source geometry for deformed shaders (`None` for static batches).
    deform: Option<DeformCapture>,
    /// `r_drawfoliage` height scale applied to foliage models (`None` = `1.0`).
    foliage_height_scale: Option<f32>,
    /// Number of foliage instances expanded into this batch.
    foliage_instances: usize,
    /// Visual-only Bezier patch subdivision level (`#199`, defaults to `DEFAULT_PATCH_SUBDIVISIONS`).
    patch_subdivisions: usize,
    /// Atlas placement applied to `UV_1` of the faces appended next (`None` = keep as is).
    uv1_tile: Option<LightmapTile>,
    /// Keep `UV_1` (lightmapped, `tcGen lightmap` / `distanceCull` shaders or foliage radix).
    keep_uv1: bool,
    /// Emit `TANGENT` (only when normal / height maps can be bound, i.e. procedural PBR maps).
    want_tangents: bool,
    /// Number of appended non-foliage faces (foliage-only batches cast no shadows, #213).
    solid_faces: usize,
    /// `deformVertexes text0..7`: ET draws nothing (empty `refdef.text`), so faces are skipped.
    deform_hidden: bool,
}

/// ET `RB_SurfaceFoliage` "radix" distance multiplier thinning out every other instance
/// (`z *= 1.25` for odd instances, again for `o & 2`). Stored in `UV_1.x` of foliage vertices
/// (foliage is vertex-lit, so the lightmap channel is free) for the `distanceCull` fade.
#[must_use]
pub fn foliage_radix(instance: usize) -> f32 {
    if instance & 1 == 0 {
        1.0
    } else if instance & 2 == 0 {
        1.25
    } else {
        1.5625
    }
}

/// Returns `true` when `q3_enhanced.wgsl` reads `UV_1` for `shader` without a bound lightmap:
/// `tcGen lightmap` texture stages and the `distanceCull` radix.
fn shader_reads_lightmap_uv(shader: &ShaderDef) -> bool {
    shader.distance_cull.is_some() || shader_has_lightmap_tcgen_texture(shader)
}

/// Returns `true` when a texture stage samples with lightmap coordinates (`tcGen lightmap` on a
/// non-`$lightmap` image). Such batches keep their per-lightmap `UV_1` and use
/// [`Lightmap::uv_rect`] instead of atlas-remapped coordinates.
fn shader_has_lightmap_tcgen_texture(shader: &ShaderDef) -> bool {
    shader
        .stages
        .iter()
        .any(|st| st.tc_gen == TcGen::Lightmap && !matches!(st.map, Some(MapSource::Lightmap)))
}

/// Lightmap binding of a world / inline batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BatchLightmap {
    /// No lightmap.
    None,
    /// Shared atlas page with `UV_1` remapped into page space.
    Page(usize),
    /// Single BSP lightmap addressed through [`Lightmap::uv_rect`] (`tcGen lightmap` shaders).
    Single(i32),
}

impl BatchLightmap {
    fn has_lightmap(self) -> bool {
        self != Self::None
    }

    /// `(page image, Lightmap::uv_rect)` of this binding.
    fn resolve(self, lightmaps: &MapLightmaps) -> Option<(Handle<Image>, Rect)> {
        let full = Rect::new(0.0, 0.0, 1.0, 1.0);
        match self {
            Self::None => None,
            Self::Page(page) => lightmaps.pages.get(page).map(|h| (h.clone(), full)),
            Self::Single(num) => {
                let tile = lightmaps.tile(num)?;
                lightmaps
                    .pages
                    .get(tile.page)
                    .map(|h| (h.clone(), tile.uv_rect))
            }
        }
    }

    /// Lightmap atlas page index (`0..lightmaps.pages.len()`) for deluxemap binding (#9).
    fn page_index(self, lightmaps: &MapLightmaps) -> Option<usize> {
        match self {
            Self::None => None,
            Self::Page(page) => (page < lightmaps.pages.len()).then_some(page),
            Self::Single(num) => lightmaps
                .tile(num)
                .map(|t| t.page)
                .filter(|&p| p < lightmaps.pages.len()),
        }
    }

    fn label(self) -> String {
        match self {
            Self::None => "-1".to_owned(),
            Self::Page(page) => format!("p{page}"),
            Self::Single(num) => num.to_string(),
        }
    }
}

#[inline]
fn sanitize_uv(uv: glam::Vec2) -> glam::Vec2 {
    glam::Vec2::new(
        if uv.x.is_finite() { uv.x } else { 0.0 },
        if uv.y.is_finite() { uv.y } else { 0.0 },
    )
}

#[inline]
fn sanitize_normal_bevy(n: Vec3) -> [f32; 3] {
    if n.is_finite() && n.length_squared() > 1e-6 {
        n.to_array()
    } else {
        [0.0, 1.0, 0.0]
    }
}

#[inline]
fn sanitize_normal_et(n: glam::Vec3) -> glam::Vec3 {
    if n.is_finite() && n.length_squared() > 1e-6 {
        n
    } else {
        glam::Vec3::Z
    }
}

#[inline]
fn sanitize_tangent_bevy(t: [f32; 4], normal: Vec3) -> [f32; 4] {
    let dir = Vec3::new(t[0], t[1], t[2]);
    let w = t[3];
    if dir.is_finite()
        && w.is_finite()
        && w.abs() >= 0.5
        && dir.length_squared() >= 1e-6
        && dir.cross(normal).length_squared() >= 1e-6
    {
        let unit = dir.normalize();
        [unit.x, unit.y, unit.z, if w < 0.0 { -1.0 } else { 1.0 }]
    } else {
        fallback_orthogonal_tangent(normal)
    }
}

impl MeshBatchBuilder {
    /// Creates a batch for faces using `shader` with/without an attached lightmap.
    fn for_shader(shader: &ShaderDef, has_lightmap: bool, overbright: f32) -> Self {
        let autosprite = has_autosprite(&shader.deform_vertexes);
        let deformed = autosprite || has_animated_deform(&shader.deform_vertexes);
        Self {
            deform_hidden: deform_hides_surface(&shader.deform_vertexes),
            keep_uv1: has_lightmap || shader_reads_lightmap_uv(shader),
            color_encoding: VertexColorEncoding::for_shader(shader, has_lightmap, overbright),
            deform: deformed.then(|| DeformCapture {
                autosprite: shader
                    .deform_vertexes
                    .iter()
                    .any(|d| matches!(d, DeformVertexes::AutoSprite)),
                ..DeformCapture::default()
            }),
            ..Self::default()
        }
    }

    /// Lightmap coordinate of a face vertex in batch (atlas page) space.
    fn lightmap_uv(&self, uv1: glam::Vec2) -> [f32; 2] {
        let clean = sanitize_uv(uv1);
        let mapped = self.uv1_tile.map_or(clean, |tile| {
            let m = tile.remap(Vec2::new(clean.x, clean.y));
            sanitize_uv(glam::Vec2::new(m.x, m.y))
        });
        mapped.to_array()
    }

    fn capture_deform_vertex(&mut self, position: glam::Vec3, normal: glam::Vec3, uv: glam::Vec2) {
        if let Some(capture) = self.deform.as_mut() {
            capture.et_positions.push(position);
            capture.et_normals.push(normal);
            capture.uvs.push(uv);
        }
    }

    fn is_empty(&self) -> bool {
        self.indices.is_empty() || self.positions.is_empty()
    }

    fn append_face(&mut self, bsp: &BspMap, face_idx: usize, face: &BspFace) {
        if self.deform_hidden {
            return;
        }
        if face.face_type != FaceType::Foliage {
            self.solid_faces += 1;
        }
        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                self.append_indexed_face(bsp, face);
            }
            FaceType::Foliage => {
                self.append_foliage_face(bsp, face);
            }
            FaceType::Patch => {
                self.append_patch_face(bsp, face_idx);
            }
            FaceType::Flare => {}
        }
    }

    fn append_indexed_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(face_indices)) = (bsp.face_vertices(face), bsp.face_indices(face))
        else {
            return;
        };
        if verts.is_empty() || face_indices.len() < 3 {
            return;
        }
        let Some(first_finite) = verts
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(vert_count) = u32::try_from(verts.len()) else {
            return;
        };
        if base_vertex.checked_add(vert_count).is_none() {
            return;
        }

        for v in verts {
            let et_pos = if v.position.is_finite() {
                v.position
            } else {
                first_finite
            };
            let et_norm = sanitize_normal_et(v.normal);
            let uv0 = sanitize_uv(v.uv0);
            let p = et_to_bevy_pos(et_pos);
            let n = et_to_bevy_normal(et_norm);
            self.positions.push(p.to_array());
            self.normals.push(sanitize_normal_bevy(n));
            self.uv0s.push(uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.tangents.push([0.0; 4]);
            // Vertex colours are encoded per shader (issue #39): neutral white for
            // `rgbGen identity` surfaces, calibrated baked light for vertex-lit surfaces, and raw
            // vertex alpha for `alphaGen vertex` terrain blends. `q3_enhanced.wgsl` consumes
            // them instead of StandardMaterial's unconditional albedo multiply.
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(et_pos, et_norm, uv0);
        }

        // Autosprite faces are runs of 4-vertex quads (ET `AutospriteDeform` /
        // `Autosprite2Deform` walk every 4 vertices). `autosprite` quads are rebuilt as
        // camera-facing stamps (`RB_AddQuadStamp`): standard square UVs and a fixed CCW
        // triangulation per quad; `autosprite2` keeps the face's own triangles.
        if let Some(capture) = self.deform.as_mut()
            && !verts.is_empty()
            && verts.len() % 4 == 0
            && (capture.autosprite || face_indices.len() == verts.len() / 4 * 6)
        {
            let quad_count = (verts.len() / 4) as u32;
            for q in 0..quad_count {
                let q_base = (q * 4) as usize;
                if !verts[q_base..q_base + 4]
                    .iter()
                    .all(|v| v.position.is_finite())
                {
                    continue;
                }
                let Some(first) = base_vertex.checked_add(q * 4) else {
                    break;
                };
                capture.quads.push(first);
                if capture.autosprite {
                    for (offset, uv) in AUTOSPRITE_QUAD_UVS.iter().enumerate() {
                        if let Some(slot) = self.uv0s.get_mut(first as usize + offset) {
                            *slot = uv.to_array();
                        }
                    }
                    for i in [0_u32, 3, 1, 1, 3, 2] {
                        if let Some(idx) = first.checked_add(i) {
                            self.indices.push(idx);
                        }
                    }
                }
            }
            if capture.autosprite {
                return;
            }
        }

        // Convert triangle indices and normalize winding to CCW matching outward vertex normals.
        for tri in face_indices.as_chunks::<3>().0 {
            let (Ok(i0), Ok(i1), Ok(i2)) = (
                usize::try_from(tri[0]),
                usize::try_from(tri[1]),
                usize::try_from(tri[2]),
            ) else {
                continue;
            };
            if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                continue;
            }

            let p0 = verts[i0].position;
            let p1 = verts[i1].position;
            let p2 = verts[i2].position;
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let (Some(v0), Some(v1), Some(v2)) = (
                base_vertex.checked_add(i0 as u32),
                base_vertex.checked_add(i1 as u32),
                base_vertex.checked_add(i2 as u32),
            ) else {
                continue;
            };
            let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);

            // Real Q3/W:ET IBSP faces are wound CW relative to `normal`; flip to CCW for Bevy.
            if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                self.indices.push(v0);
                self.indices.push(v2);
                self.indices.push(v1);
            } else {
                self.indices.push(v0);
                self.indices.push(v1);
                self.indices.push(v2);
            }
        }
    }

    /// ET `ParseFoliage`: a foliage surface stores its model vertices in `patchHeight` and its
    /// instance origins / colours as `patchWidth` extra draw verts. Every instance is expanded
    /// (model translated to the origin, height scaled by `r_drawfoliage`, per-instance colour).
    fn append_foliage_face(&mut self, bsp: &BspMap, face: &BspFace) {
        let (Some(verts), Some(indices)) = (bsp.face_vertices(face), bsp.face_indices(face)) else {
            return;
        };
        let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
        let num_instances = usize::try_from(face.patch_width).unwrap_or(0);
        self.append_foliage(verts, indices, num_verts, num_instances);
    }

    fn append_foliage(
        &mut self,
        verts: &[etgold_bsp::BspDrawVert],
        indices: &[i32],
        num_verts: usize,
        num_instances: usize,
    ) {
        if num_verts == 0 || verts.len() < num_verts || indices.len() < 3 {
            return;
        }
        let (model, rest) = verts.split_at(num_verts);
        let Some(first_finite_model) = model
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(num_verts_u32) = u32::try_from(num_verts) else {
            return;
        };
        let instances = &rest[..num_instances.min(rest.len())];
        let scale = self
            .foliage_height_scale
            .filter(|s| s.is_finite())
            .unwrap_or(1.0);
        let scaled = |p: glam::Vec3| glam::Vec3::new(p.x, p.y, p.z * scale);

        // Triangles of the model, wound CCW for Bevy (same rule as `append_indexed_face`).
        let mut tris: Vec<[u32; 3]> = Vec::with_capacity(indices.len() / 3);
        for tri in indices.as_chunks::<3>().0 {
            let (Ok(i0), Ok(i1), Ok(i2)) = (
                usize::try_from(tri[0]),
                usize::try_from(tri[1]),
                usize::try_from(tri[2]),
            ) else {
                continue;
            };
            if i0 >= num_verts || i1 >= num_verts || i2 >= num_verts {
                continue;
            }
            let (p0, p1, p2) = (model[i0].position, model[i1].position, model[i2].position);
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let avg_n = model[i0].normal + model[i1].normal + model[i2].normal;
            let geom_n = (p1 - p0).cross(p2 - p0);
            if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0 {
                tris.push([i0 as u32, i2 as u32, i1 as u32]);
            } else {
                tris.push([i0 as u32, i1 as u32, i2 as u32]);
            }
        }
        if tris.is_empty() {
            return;
        }
        // The `distanceCull` radix thinning factor rides in `UV_1.x`.
        self.keep_uv1 = true;

        for (i, instance) in instances.iter().enumerate() {
            if !instance.position.is_finite() {
                continue;
            }
            if self.positions.len().saturating_add(num_verts) > MAX_FOLIAGE_BATCH_VERTICES {
                tracing::warn!(
                    existing = self.positions.len(),
                    num_verts,
                    cap = MAX_FOLIAGE_BATCH_VERTICES,
                    "foliage batch vertex cap reached; truncating remaining instances"
                );
                break;
            }
            let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
                break;
            };
            if base_vertex.checked_add(num_verts_u32).is_none() {
                break;
            }
            let color = self.color_encoding.encode(instance.color);
            let radix = foliage_radix(i);
            for v in model {
                let base_p = if v.position.is_finite() {
                    v.position
                } else {
                    first_finite_model
                };
                let p = scaled(base_p) + instance.position;
                let et_norm = sanitize_normal_et(v.normal);
                let uv0 = sanitize_uv(v.uv0);
                let n = et_to_bevy_normal(et_norm);
                self.positions.push(et_to_bevy_pos(p).to_array());
                self.normals.push(sanitize_normal_bevy(n));
                self.uv0s.push(uv0.to_array());
                self.uv1s.push([radix, 0.0]);
                self.tangents.push([0.0; 4]);
                self.colors.push(color);
                self.capture_deform_vertex(p, et_norm, uv0);
            }
            for tri in &tris {
                if let (Some(a), Some(b), Some(c)) = (
                    base_vertex.checked_add(tri[0]),
                    base_vertex.checked_add(tri[1]),
                    base_vertex.checked_add(tri[2]),
                ) {
                    self.indices.extend_from_slice(&[a, b, c]);
                }
            }
            self.foliage_instances += 1;
        }
    }

    fn append_patch_face(&mut self, bsp: &BspMap, face_idx: usize) {
        let subdiv = if self.patch_subdivisions > 0 {
            self.patch_subdivisions
        } else {
            DEFAULT_PATCH_SUBDIVISIONS
        };
        // Flat / extruded sub-patch directions collapse to one subdivision without changing
        // the rasterised surface (#213); curved directions keep `subdiv`.
        let Ok(patch) = bsp.tessellate_face_adaptive(face_idx, subdiv) else {
            return;
        };
        if patch.vertices.is_empty() || patch.indices.is_empty() {
            return;
        }
        let Some(first_finite) = patch
            .vertices
            .iter()
            .find(|v| v.position.is_finite())
            .map(|v| v.position)
        else {
            return;
        };
        let Ok(base_vertex) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(vert_count) = u32::try_from(patch.vertices.len()) else {
            return;
        };
        if base_vertex.checked_add(vert_count).is_none() {
            return;
        }

        self.explicit_tangents += patch.vertices.len();

        for v in &patch.vertices {
            let et_pos = if v.position.is_finite() {
                v.position
            } else {
                first_finite
            };
            let et_norm = sanitize_normal_et(v.normal);
            let uv0 = sanitize_uv(v.uv0);
            let p = et_to_bevy_pos(et_pos);
            let n = et_to_bevy_normal(et_norm);
            let bevy_n = sanitize_normal_bevy(n);
            self.positions.push(p.to_array());
            self.normals.push(bevy_n);
            self.uv0s.push(uv0.to_array());
            self.uv1s.push(self.lightmap_uv(v.uv1));
            self.colors.push(self.color_encoding.encode(v.color));
            self.capture_deform_vertex(et_pos, et_norm, uv0);
            // `etgold_bsp::patch` computes `w = sign((N × T) · +dP/dv)` (`+V` bitangent),
            // whereas Bevy's MikkTSpace (`Mesh::generate_tangents`) negates `w` so
            // `B = w * (N × T)` aligns with `-dP/dv` (OpenGL `+Y`-up normal maps). Flip `w`
            // so Bezier patches match planar/mesh BSP faces with zero seam inversion (#14).
            let mut bevy_t = et_to_bevy_tangent(v.tangent);
            bevy_t[3] = -bevy_t[3];
            self.tangents
                .push(sanitize_tangent_bevy(bevy_t, Vec3::from_array(bevy_n)));
        }

        for tri in patch.indices.as_chunks::<3>().0 {
            if tri[0] >= vert_count || tri[1] >= vert_count || tri[2] >= vert_count {
                continue;
            }
            if !patch.vertices[tri[0] as usize].position.is_finite()
                || !patch.vertices[tri[1] as usize].position.is_finite()
                || !patch.vertices[tri[2] as usize].position.is_finite()
            {
                continue;
            }
            if let (Some(a), Some(b), Some(c)) = (
                base_vertex.checked_add(tri[0]),
                base_vertex.checked_add(tri[1]),
                base_vertex.checked_add(tri[2]),
            ) {
                self.indices.push(a);
                self.indices.push(b);
                self.indices.push(c);
            }
        }
    }

    /// Conservative mesh-space bounds of the batch for CPU `deformVertexes` (#212): the rest
    /// geometry padded by the largest displacement any deform can apply (wave / move / bulge
    /// amplitude, autosprite stamp radius), so the batch can be frustum culled instead of
    /// carrying `NoFrustumCulling`. `None` when the batch has no deforms.
    fn deform_aabb(&self, deforms: &[DeformVertexes]) -> Option<Aabb> {
        let capture = self.deform.as_ref()?;
        let mut iter = self
            .positions
            .iter()
            .map(|&p| Vec3::from_array(p))
            .filter(|p| p.is_finite());
        let first = iter.next()?;
        let (mut min, mut max) = (first, first);
        for p in iter {
            min = min.min(p);
            max = max.max(p);
        }
        let pad = deform_padding(deforms, capture);
        Some(Aabb::from_min_max(min - pad, max + pad))
    }

    fn build_mesh(self) -> Mesh {
        let vertex_count = self.positions.len();
        // Only analytic patch tangents are reused; planar / mesh / foliage faces (and mixed
        // batches) get MikkTSpace, then patch vertices get their analytic tangents back.
        let all_explicit = self.explicit_tangents == vertex_count && vertex_count > 0;
        let any_explicit = self.explicit_tangents > 0 && self.tangents.len() == vertex_count;
        // Always upload `ATTRIBUTE_COLOR` (even when neutral white) so every world/inline batch
        // and `.md3` model shares the `VERTEX_COLORS` shader layout instead of compiling duplicate
        // `q3_enhanced.wgsl` permutations with and without `VERTEX_COLORS`.
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals)
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, self.uv0s)
        .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        if self.keep_uv1 {
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, self.uv1s);
        }
        mesh.insert_indices(compact_indices(self.indices, vertex_count));

        if self.want_tangents {
            if all_explicit {
                mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, self.tangents);
            } else {
                // Generate MikkTSpace tangents for procedural/drop-in normal mapping with
                // orthogonal fallback for degenerate UVs/triangles (#14).
                ensure_valid_mesh_tangents(&mut mesh);
                if any_explicit
                    && let Some(VertexAttributeValues::Float32x4(generated)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_TANGENT)
                    && generated.len() == self.tangents.len()
                {
                    for (dst, src) in generated.iter_mut().zip(&self.tangents) {
                        if src[3] != 0.0 {
                            *dst = *src;
                        }
                    }
                }
            }
        }

        mesh
    }
}

/// Emits `Indices::U16` when every index fits (`vertex_count <= 65536`), halving the index
/// buffer of ~99% of world batches; `Indices::U32` otherwise.
fn compact_indices(indices: Vec<u32>, vertex_count: usize) -> Indices {
    if vertex_count <= usize::from(u16::MAX) + 1 {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Depth-only geometry of one [`SunShadowCasterBatch`] (#213): positions and triangles of every
/// merged opaque static world batch in a spatial cell (rendered two-sided so single-sided /
/// `common/caulk`-backed bunker ceilings block sunlight).
#[derive(Default)]
struct ShadowCasterBuilder {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    shaders: BTreeSet<String>,
}

impl ShadowCasterBuilder {
    /// Appends a static world batch's geometry (its indices rebased past the merged vertices).
    fn append_batch(&mut self, batch: &MeshBatchBuilder) {
        let Ok(base) = u32::try_from(self.positions.len()) else {
            return;
        };
        let Ok(added) = u32::try_from(batch.positions.len()) else {
            return;
        };
        if base.checked_add(added).is_none() {
            tracing::warn!(
                existing = self.positions.len(),
                added = batch.positions.len(),
                "shadow caster batch vertex count would overflow u32; skipping batch"
            );
            return;
        }
        self.positions.extend_from_slice(&batch.positions);
        for tri in batch.indices.as_chunks::<3>().0 {
            if let (Some(a), Some(b), Some(c)) = (
                base.checked_add(tri[0]),
                base.checked_add(tri[1]),
                base.checked_add(tri[2]),
            ) {
                self.indices.extend_from_slice(&[a, b, c]);
            }
        }
    }

    /// Position-only triangle mesh (U16 indices when they fit), GPU-only after upload.
    fn build_mesh(self) -> Mesh {
        let vertex_count = self.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_indices(compact_indices(self.indices, vertex_count));
        mesh
    }
}

/// Largest distance any vertex can move under `deforms` (see
/// [`MeshBatchBuilder::deform_aabb`]); always finite.
fn deform_padding_parts(
    deforms: &[DeformVertexes],
    et_positions: &[glam::Vec3],
    et_normals: &[glam::Vec3],
    quads: &[u32],
) -> f32 {
    const MAX_PAD: f32 = 16_384.0;
    let max_normal = et_normals
        .iter()
        .map(|n| n.length())
        .fold(1.0_f32, f32::max);
    let wave_peak = |w: &etgold_shader::WaveForm| w.base.abs() + w.amplitude.abs();
    let mut pad = 0.0_f32;
    let mut sprite = false;
    for deform in deforms {
        match deform {
            DeformVertexes::Wave { wave, .. } => pad += wave_peak(wave) * max_normal,
            DeformVertexes::Move { offset, wave } => pad += offset.length() * wave_peak(wave),
            DeformVertexes::Bulge { height, .. } => pad += height.abs() * max_normal,
            DeformVertexes::AutoSprite | DeformVertexes::AutoSprite2 => sprite = true,
            // Projection shadows flatten onto `z = 0` (world entity): at most `2 * |z|` away.
            DeformVertexes::ProjectionShadow => {
                pad += 2.0
                    * et_positions
                        .iter()
                        .map(|p| p.z.abs())
                        .fold(0.0_f32, f32::max);
            }
            // `normal` only perturbs normals; `text*` surfaces are never drawn.
            DeformVertexes::Normal { .. } | DeformVertexes::Text(_) => {}
        }
    }
    if sprite {
        // Stamps are rebuilt around each quad's centroid within its corner radius.
        let radius = quads
            .iter()
            .filter_map(|&first| {
                let i = first as usize;
                let corners = et_positions.get(i..i + 4)?;
                let mid = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
                corners.iter().map(|c| (*c - mid).length()).reduce(f32::max)
            })
            .fold(0.0_f32, f32::max);
        pad += radius * 1.5;
    }
    // Small safety margin for float rounding; clamp absurd shader values.
    if pad.is_finite() {
        (pad + 1.0).min(MAX_PAD)
    } else {
        MAX_PAD
    }
}

/// Largest distance any vertex of `capture` can move under `deforms` (see
/// [`MeshBatchBuilder::deform_aabb`]); always finite.
fn deform_padding(deforms: &[DeformVertexes], capture: &DeformCapture) -> f32 {
    deform_padding_parts(
        deforms,
        &capture.et_positions,
        &capture.et_normals,
        &capture.quads,
    )
}

/// Lightmap binding of `face`: only shaders that ET modulates by a lightmap get one attached;
/// other faces fall back to vertex lighting / fullbright / real-time lighting (see
/// `lighting_model`). Lightmapped faces share their atlas page (`UV_1` remapped by the returned
/// tile) unless a texture stage reads `tcGen lightmap` coordinates, which keep per-lightmap
/// batches addressed through [`Lightmap::uv_rect`].
fn face_lightmap_key(
    lightmaps: &MapLightmaps,
    face: &BspFace,
    shader_def: &ShaderDef,
) -> (BatchLightmap, Option<LightmapTile>) {
    let tile = lightmaps
        .tile(face.lightmap_num)
        .filter(|_| shader_uses_lightmap(shader_def));
    match tile {
        None => (BatchLightmap::None, None),
        Some(_) if shader_has_lightmap_tcgen_texture(shader_def) => {
            (BatchLightmap::Single(face.lightmap_num), None)
        }
        Some(tile) => (BatchLightmap::Page(tile.page), Some(tile)),
    }
}

/// Map each face index in `0..bsp.faces.len()` to the set of PVS clusters whose leaves reference it.
fn build_face_cluster_map(bsp: &BspMap) -> Vec<BTreeSet<i32>> {
    let mut face_clusters = vec![BTreeSet::new(); bsp.faces.len()];

    for leaf in &bsp.leaves {
        if leaf.cluster < 0 {
            continue;
        }
        let Ok(first) = usize::try_from(leaf.first_leaf_face) else {
            continue;
        };
        let Ok(count) = usize::try_from(leaf.num_leaf_faces) else {
            continue;
        };
        let Some(end) = first.checked_add(count) else {
            continue;
        };
        let Some(slice) = bsp.leaf_faces.get(first..end) else {
            continue;
        };

        for &face_num in slice {
            if let Ok(face_idx) = usize::try_from(face_num)
                && let Some(set) = face_clusters.get_mut(face_idx)
            {
                set.insert(leaf.cluster);
            }
        }
    }

    face_clusters
}

fn should_skip_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    if face.face_type == FaceType::Flare {
        return true;
    }
    if shader_def.is_nodraw() || shader_def.is_sky() {
        return true;
    }
    if let Ok(idx) = usize::try_from(face.shader_num)
        && let Some(bsp_shader) = bsp.shaders.get(idx)
        && (bsp_shader.surface_flags & (SURF_NODRAW | SURF_SKY)) != 0
    {
        return true;
    }
    false
}

/// Returns `true` for faces drawn by the sky (`surfaceparm sky` / `SURF_SKY`).
fn is_sky_face(bsp: &BspMap, face: &BspFace, shader_def: &ShaderDef) -> bool {
    shader_def.is_sky()
        || usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx))
            .is_some_and(|sh| (sh.surface_flags & SURF_SKY) != 0)
}

/// Spawns one [`SubmodelMeshPart`] of inline brush model `*model_idx` at `transform` (Bevy
/// space): mesh (a private copy for CPU-deformed parts), material, lightmap, deform state,
/// shadow flag and every scene layer. Callers add their own marker (BSP placements carry
/// [`InlineBrushModel`]; live-only instances their own).
pub fn spawn_inline_model_part<'a>(
    commands: &'a mut Commands,
    meshes: &mut Assets<Mesh>,
    model_idx: usize,
    part_idx: usize,
    part: &SubmodelMeshPart,
    transform: Transform,
) -> EntityCommands<'a> {
    if let Some(shadow_mat) = &part.shadow_only_material {
        return commands.spawn((
            Name::new(format!("InlineModel_{model_idx}_shadow_{part_idx}")),
            MapEntity,
            SunShadowCasterBatch,
            Mesh3d(part.mesh.clone()),
            MeshMaterial3d(shadow_mat.clone()),
            transform,
            Visibility::Inherited,
            sun_shadow_caster_layers(true),
        ));
    }
    let mesh_handle = if part.deform.is_some() {
        meshes
            .get(&part.mesh)
            .cloned()
            .map_or_else(|| part.mesh.clone(), |cloned| meshes.add(cloned))
    } else {
        part.mesh.clone()
    };
    let mut ec = commands.spawn((
        Name::new(format!("InlineModel_{model_idx}_p{part_idx}")),
        MapEntity,
        Mesh3d(mesh_handle),
        MeshMaterial3d(part.material.clone()),
        transform,
        Visibility::Inherited,
        all_scene_layers(),
    ));
    if !part.casts_shadows {
        ec.insert(NotShadowCaster);
    }
    if let Some(lm_image) = &part.lightmap {
        ec.insert(Lightmap {
            image: lm_image.clone(),
            uv_rect: part.lightmap_uv_rect,
            ..default()
        });
    }
    if let Some(deform) = &part.deform {
        ec.insert(deform.clone());
        if let Some(aabb) = part.deform_aabb {
            ec.insert((aabb, NoAutoAabb));
        }
    }
    if part.is_liquid_submodel {
        ec.insert(InlineLiquidVolume {
            model_index: model_idx,
        });
    }
    ec
}

/// Bevy rotation of an inline brush submodel (`*N`) whose mesh is authored in ET world space:
/// identity at `angles = (0, 0, 0)` (cgame `AnglesToAxis(cent->lerpAngles)` on the model).
#[must_use]
pub fn inline_brush_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces the camera's `-Z`; ET model forward `+X` stays on `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)
}

/// Initial (pre-snapshot) rotation of a BSP brush entity in offline / Explore Map mode.
///
/// The game only seeds `s.apos` from the spawn `angles` / `angle` key for `script_mover`
/// (`G_SetAngle`), `func_pendulum` and `func_train_rotating`. Every other mover keeps a zero
/// `apos`: `func_door` / `func_button` / `func_plat` / `func_secret` turn `angle` into a
/// movement direction (`G_SetMovedir` clears `s.angles`), `func_door_rotating` swings from
/// zero, and static brushes ignore it.
fn initial_inline_brush_rotation(ent: &etgold_bsp::BspEntity) -> Quat {
    const ANGLED_CLASSES: [&str; 3] = ["script_mover", "func_pendulum", "func_train_rotating"];
    let angled = ent
        .classname()
        .is_some_and(|c| ANGLED_CLASSES.iter().any(|a| a.eq_ignore_ascii_case(c)));
    ent.angles()
        .filter(|a| angled && a.is_finite())
        .map(inline_brush_rotation)
        .filter(|q| q.is_finite())
        .unwrap_or(Quat::IDENTITY)
}

/// Inline brush classes the server never moves (only shows / hides), so their placed bounds
/// give stable PVS clusters (#214).
fn is_static_brush_class(classname: &str) -> bool {
    const STATIC_CLASSES: [&str; 5] = [
        "func_static",
        "func_explosive",
        "func_constructible",
        "func_fakebrush",
        "func_brushmodel",
    ];
    STATIC_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(classname))
}

/// Z-up world bounds of a submodel's local `mins..maxs` placed with `transform` (Bevy space),
/// padded by one unit.
fn placed_bounds_et(
    mins: glam::Vec3,
    maxs: glam::Vec3,
    transform: &Transform,
) -> (glam::Vec3, glam::Vec3) {
    let mut lo = glam::Vec3::splat(f32::INFINITY);
    let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = glam::Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let placed = bevy_to_et_pos(transform.transform_point(et_to_bevy_pos(corner)));
        lo = lo.min(placed);
        hi = hi.max(placed);
    }
    (lo - glam::Vec3::ONE, hi + glam::Vec3::ONE)
}

/// Loads every texture frame of `stage` (all `animMap` frames, or its single image).
fn load_stage_frames<S: ImageSink + ?Sized>(
    texture_cache: &mut TextureCache,
    vfs: &Vfs,
    images: &mut S,
    stage: &ShaderStage,
    flags: TextureLoadFlags,
) -> Vec<Handle<Image>> {
    let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
    stage_texture_frames(stage)
        .into_iter()
        .map(|path| {
            texture_cache
                .load_diffuse_with(vfs, images, path, clamped, flags)
                .0
        })
        .collect()
}

/// CPU `deformVertexes` state attached to deformed world batches (#65): flags, curtains and
/// foliage (`wave`/`move`/`bulge`) and camera-facing sprites (`autosprite`/`autosprite2`).
#[derive(Component, Debug, Clone)]
pub struct Q3DeformedSurface {
    /// Shader deforms in declaration order.
    pub deforms: Vec<DeformVertexes>,
    /// Undeformed Z-up vertex positions.
    pub et_positions: Vec<glam::Vec3>,
    /// Undeformed Z-up vertex normals.
    pub et_normals: Vec<glam::Vec3>,
    /// Base texture coordinates (`bulge` uses `s`).
    pub uvs: Vec<glam::Vec2>,
    /// First vertex of each 4-vertex quad eligible for `autosprite` / `autosprite2`.
    pub quads: Vec<u32>,
}

/// Camera axes in id Tech 3 Z-up space (`left` = ET `axis[1]`, `up` = `axis[2]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EtViewAxes {
    pub forward: glam::Vec3,
    pub left: glam::Vec3,
    pub up: glam::Vec3,
}

impl EtViewAxes {
    /// Converts a Bevy camera transform into Z-up view axes.
    #[must_use]
    pub fn from_bevy(transform: &GlobalTransform) -> Self {
        Self {
            forward: bevy_to_et_normal(*transform.forward()),
            left: bevy_to_et_normal(*transform.left()),
            up: bevy_to_et_normal(*transform.up()),
        }
    }

    /// Transforms world-space Bevy camera axes into an inline brush entity's local Z-up space
    /// so `autosprite` / `autosprite2` quads face the camera on rotated brush movers.
    #[must_use]
    pub fn from_bevy_local(camera: &GlobalTransform, entity: &GlobalTransform) -> Self {
        let inv_rot = entity.rotation().inverse();
        Self {
            forward: bevy_to_et_normal(inv_rot * *camera.forward()),
            left: bevy_to_et_normal(inv_rot * *camera.left()),
            up: bevy_to_et_normal(inv_rot * *camera.up()),
        }
    }
}

impl Q3DeformedSurface {
    fn from_capture(deforms: Vec<DeformVertexes>, capture: DeformCapture) -> Self {
        Self {
            deforms,
            et_positions: capture.et_positions,
            et_normals: capture.et_normals,
            uvs: capture.uvs,
            quads: capture.quads,
        }
    }

    /// CPU deform state of a `.md3` / `.mdc` model surface whose shader has time-varying
    /// deforms (`wave` / `move` / `bulge` / `normal`, e.g. waving checkpoint flags), from its
    /// Z-up model-space vertices; `None` when the shader does not animate the mesh.
    /// Camera-facing autosprites are not applied to shared model meshes.
    #[must_use]
    pub fn for_model(
        deforms: &[DeformVertexes],
        positions: &[glam::Vec3],
        normals: &[glam::Vec3],
        uvs: &[glam::Vec2],
    ) -> Option<Self> {
        if !has_animated_deform(deforms) || positions.is_empty() {
            return None;
        }
        Some(Self {
            deforms: deforms.to_vec(),
            et_positions: positions.to_vec(),
            et_normals: normals.to_vec(),
            uvs: uvs.to_vec(),
            quads: Vec::new(),
        })
    }

    /// Conservative Bevy mesh-space bounds padded by the maximum deform displacement, suitable
    /// for inserting alongside [`NoAutoAabb`] on deformed model entities so Bevy skips per-frame
    /// AABB recomputation.
    #[must_use]
    pub fn conservative_aabb(&self) -> Option<Aabb> {
        let mut iter = self
            .et_positions
            .iter()
            .filter(|p| p.is_finite())
            .map(|&p| et_to_bevy_pos(p));
        let first = iter.next()?;
        let (mut min, mut max) = (first, first);
        for b in iter {
            min = min.min(b);
            max = max.max(b);
        }
        let pad = deform_padding_parts(
            &self.deforms,
            &self.et_positions,
            &self.et_normals,
            &self.quads,
        );
        Some(Aabb::from_min_max(min - pad, max + pad))
    }

    /// Evaluates all deforms at `time_sec` into caller-provided Z-up scratch buffers, avoiding
    /// per-frame allocations. Returns `true` when `normals` were written (autosprite or
    /// `deformVertexes normal`).
    pub fn evaluate_into(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) -> bool {
        let time_sec = if time_sec.is_finite() { time_sec } else { 0.0 };
        positions.clear();
        positions.extend_from_slice(&self.et_positions);
        let mut wrote_normals = false;
        if has_normal_deform(&self.deforms) {
            normals.clear();
            normals.extend_from_slice(&self.et_normals);
            apply_vertex_deforms_with_normals(
                &self.deforms,
                positions,
                normals,
                &self.uvs,
                time_sec,
            );
            wrote_normals = true;
        } else {
            apply_vertex_deforms(
                &self.deforms,
                positions,
                &self.et_normals,
                &self.uvs,
                time_sec,
            );
        }

        if let Some(view) = view {
            for deform in &self.deforms {
                let sprite2 = match deform {
                    DeformVertexes::AutoSprite => false,
                    DeformVertexes::AutoSprite2 => true,
                    _ => continue,
                };
                if !wrote_normals {
                    normals.clear();
                    normals.extend_from_slice(&self.et_normals);
                    wrote_normals = true;
                }
                for &first in &self.quads {
                    let i = first as usize;
                    let Some(corners) = positions.get(i..i + 4) else {
                        continue;
                    };
                    let corners = [corners[0], corners[1], corners[2], corners[3]];
                    let stamped = if sprite2 {
                        autosprite2_quad(corners, view.forward)
                    } else {
                        autosprite_quad(corners, view.left, view.up)
                    };
                    positions[i..i + 4].copy_from_slice(&stamped);
                    if !sprite2 && let Some(n) = normals.get_mut(i..i + 4) {
                        n.fill(-view.forward);
                    }
                }
            }
        }
        wrote_normals
    }

    /// Evaluates all deforms at `time_sec`, returning Bevy Y-up positions and, when an
    /// autosprite deform re-oriented quads, Bevy Y-up normals.
    #[must_use]
    pub fn evaluate(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
    ) -> (Vec<[f32; 3]>, Option<Vec<[f32; 3]>>) {
        let mut positions = Vec::with_capacity(self.et_positions.len());
        let mut normals = Vec::new();
        let wrote_normals = self.evaluate_into(time_sec, view, &mut positions, &mut normals);

        let positions: Vec<[f32; 3]> = positions
            .iter()
            .map(|v| et_to_bevy_pos(*v).to_array())
            .collect();
        let normals = wrote_normals.then(|| {
            normals
                .iter()
                .map(|v| et_to_bevy_normal(*v).to_array())
                .collect()
        });
        (positions, normals)
    }
}

/// CPU deform state of one shared `.md3` / `.mdc` model mesh (#283), registered by
/// `render::models::md3_parts_q3` in [`super::material::Q3MaterialAnimations::model_deforms`]
/// and evaluated by [`update_q3_deforms_system`]. Every instance of the model shares the mesh;
/// the deforms only depend on model-space vertices and time, so all instances wave alike (as in
/// ET, where they are evaluated in model space).
#[derive(Debug, Clone)]
pub struct Q3ModelDeform {
    /// Undeformed model-space source and the shader deforms.
    pub surface: Q3DeformedSurface,
    /// Bevy positions written last frame. A mismatch means another system re-posed the mesh
    /// (vertex animation / skinning); the undeformed source is then re-captured from it so the
    /// deform composes with the animation instead of freezing it.
    last_written: Vec<[f32; 3]>,
}

impl Q3ModelDeform {
    /// Wraps the deform state of a model surface.
    #[must_use]
    pub fn new(surface: Q3DeformedSurface) -> Self {
        Self {
            surface,
            last_written: Vec::new(),
        }
    }

    /// Deforms `mesh` at `time_sec` using the scratch buffers.
    pub fn apply(
        &mut self,
        mesh: &mut Mesh,
        time_sec: f32,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) {
        let count = self.surface.et_positions.len();
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
            && !self.last_written.is_empty()
            && buf.as_slice() != self.last_written.as_slice()
        {
            self.surface.et_positions.clear();
            self.surface
                .et_positions
                .extend(buf.iter().map(|&p| bevy_to_et_pos(Vec3::from_array(p))));
            if let Some(VertexAttributeValues::Float32x3(nbuf)) =
                mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
                && nbuf.len() == count
            {
                self.surface.et_normals.clear();
                self.surface
                    .et_normals
                    .extend(nbuf.iter().map(|&n| bevy_to_et_normal(Vec3::from_array(n))));
            }
        }
        let wrote_normals = self
            .surface
            .evaluate_into(time_sec, None, positions, normals);
        let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        else {
            return;
        };
        if buf.len() != positions.len() {
            return;
        }
        for (dst, &src) in buf.iter_mut().zip(positions.iter()) {
            *dst = et_to_bevy_pos(src).to_array();
        }
        self.last_written.clone_from(buf);
        if wrote_normals
            && let Some(VertexAttributeValues::Float32x3(nbuf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
            && nbuf.len() == normals.len()
        {
            for (dst, &src) in nbuf.iter_mut().zip(normals.iter()) {
                *dst = et_to_bevy_normal(src).to_array();
            }
        }
    }
}

/// Wrap period (seconds) for CPU `deformVertexes` clocks (`1 hour`, matching Bevy's
/// `elapsed_secs_wrapped` so common rational shader frequencies wrap seamlessly while preserving
/// sub-millisecond `f32` precision on long matches, #376).
const DEFORM_CLOCK_WRAP_SECS: f64 = 3600.0;

/// Converts an `f64` elapsed render clock into a finite, precision-preserving `f32` clock for
/// CPU `deformVertexes` evaluation (`#376`).
#[inline]
#[must_use]
pub fn deform_clock_secs(elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec < 0.0 {
        return 0.0;
    }
    elapsed_sec.rem_euclid(DEFORM_CLOCK_WRAP_SECS) as f32
}

/// Reusable scratch buffers and dirty-check state for [`update_q3_deforms_system`].
#[derive(Default)]
pub struct Q3DeformScratch {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    last_autosprite_views: HashMap<Entity, Option<EtViewAxes>>,
}

/// Per-frame system re-evaluating CPU `deformVertexes` on visible deformed world and inline brush
/// submodel batches using reusable scratch buffers.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_q3_deforms_system(
    mut commands: Commands,
    time: Res<Time>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    surfaces: Query<(
        Entity,
        &Q3DeformedSurface,
        &Mesh3d,
        Option<&GlobalTransform>,
        Option<&InlineBrushModel>,
        Option<&ViewVisibility>,
        Option<&InheritedVisibility>,
    )>,
    model_meshes: Query<
        (
            &Mesh3d,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
        ),
        (With<HasModelDeform>, Without<Q3DeformedSurface>),
    >,
    added_model_meshes: Query<
        (
            Entity,
            &Mesh3d,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
            Option<&NoAutoAabb>,
        ),
        (
            Added<Mesh3d>,
            Without<Q3DeformedSurface>,
            Without<HasModelDeform>,
        ),
    >,
    mut meshes: ResMut<Assets<Mesh>>,
    mut scratch: Local<Q3DeformScratch>,
    mut visible_model_meshes: Local<HashSet<AssetId<Mesh>>>,
    model_deforms: Option<ResMut<super::material::Q3MaterialAnimations>>,
) {
    let time_sec = deform_clock_secs(time.elapsed_secs_f64());
    if let Some(mut registry) = model_deforms
        && !registry.model_deforms.is_empty()
    {
        visible_model_meshes.clear();
        for (entity, mesh3d, view_vis, inh_vis, no_auto_aabb) in &added_model_meshes {
            let mesh_id = mesh3d.0.id();
            if let Some(deform) = registry.model_deforms.get(&mesh_id) {
                let mut ec = commands.entity(entity);
                ec.insert(HasModelDeform);
                if no_auto_aabb.is_none()
                    && let Some(aabb) = deform.surface.conservative_aabb()
                {
                    ec.insert((aabb, NoAutoAabb));
                }
                let visible = inh_vis.is_none_or(|v| v.get()) && view_vis.is_none_or(|v| v.get());
                if visible {
                    visible_model_meshes.insert(mesh_id);
                }
            }
        }
        for (mesh3d, view_vis, inh_vis) in &model_meshes {
            let mesh_id = mesh3d.0.id();
            let visible = inh_vis.is_none_or(|v| v.get()) && view_vis.is_none_or(|v| v.get());
            if visible && registry.model_deforms.contains_key(&mesh_id) {
                visible_model_meshes.insert(mesh_id);
            }
        }
        let Q3DeformScratch {
            et_positions,
            et_normals,
            ..
        } = &mut *scratch;
        // Check immutably whether any entry needs pruning so steady frames do not mark
        // `ResMut<Q3MaterialAnimations>` changed via `retain` (#373).
        let needs_prune = registry
            .model_deforms
            .keys()
            .any(|id| !meshes.contains(*id));
        if needs_prune {
            // Meshes dropped with their model are pruned here; off-screen/PVS-culled meshes skip
            // CPU deform evaluation and GPU vertex buffer re-upload.
            registry.model_deforms.retain(|id, deform| {
                if !meshes.contains(*id) {
                    return false;
                }
                if visible_model_meshes.contains(id)
                    && let Some(mut mesh) = meshes.get_mut(*id)
                {
                    deform.apply(&mut mesh, time_sec, et_positions, et_normals);
                }
                true
            });
        } else if !visible_model_meshes.is_empty() {
            let reg = registry.bypass_change_detection();
            for id in visible_model_meshes.iter() {
                if let Some(deform) = reg.model_deforms.get_mut(id)
                    && let Some(mut mesh) = meshes.get_mut(*id)
                {
                    deform.apply(&mut mesh, time_sec, et_positions, et_normals);
                }
            }
        }
    }
    if surfaces.is_empty() {
        scratch.last_autosprite_views.clear();
        return;
    }
    let scratch = &mut *scratch;
    let cam_tf = camera_query.iter().next();
    let world_view = cam_tf.map(EtViewAxes::from_bevy);

    if scratch.last_autosprite_views.len() > surfaces.iter().len().saturating_mul(2) {
        scratch
            .last_autosprite_views
            .retain(|e, _| surfaces.contains(*e));
    }

    for (entity, surface, mesh3d, entity_tf, inline, view_vis, inh_vis) in &surfaces {
        if inh_vis.is_some_and(|v| !v.get()) || view_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let view = match (cam_tf, entity_tf, inline) {
            (Some(cam), Some(ent), Some(_)) => Some(EtViewAxes::from_bevy_local(cam, ent)),
            _ => world_view,
        };
        // Autosprite-only batches depend purely on camera/entity orientation: skip rebuild &
        // GPU re-upload whenever the view axes did not change.
        if !has_animated_deform(&surface.deforms) {
            if scratch.last_autosprite_views.get(&entity) == Some(&view) {
                continue;
            }
            scratch.last_autosprite_views.insert(entity, view);
        }

        let wrote_normals = surface.evaluate_into(
            time_sec,
            view,
            &mut scratch.et_positions,
            &mut scratch.et_normals,
        );
        let Some(mut mesh) = meshes.get_mut(&mesh3d.0) else {
            continue;
        };
        let count = scratch.et_positions.len();
        if mesh.count_vertices() != count {
            continue;
        }
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
        {
            for (dst, &src) in buf.iter_mut().zip(&scratch.et_positions) {
                *dst = et_to_bevy_pos(src).to_array();
            }
        } else {
            let positions: Vec<[f32; 3]> = scratch
                .et_positions
                .iter()
                .map(|&v| et_to_bevy_pos(v).to_array())
                .collect();
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        }
        if wrote_normals {
            if let Some(VertexAttributeValues::Float32x3(buf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                && buf.len() == scratch.et_normals.len()
            {
                for (dst, &src) in buf.iter_mut().zip(&scratch.et_normals) {
                    *dst = et_to_bevy_normal(src).to_array();
                }
            } else {
                let normals: Vec<[f32; 3]> = scratch
                    .et_normals
                    .iter()
                    .map(|&v| et_to_bevy_normal(v).to_array())
                    .collect();
                mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
            }
        }
    }
}

/// Choose a sensible initial viewer camera [`Transform`] in Bevy Y-up space from map spawn entities.
#[must_use]
pub fn find_map_spawn_transform(bsp: &BspMap) -> Transform {
    const PREFERRED_CLASSES: [&str; 6] = [
        "info_player_intermission",
        "info_player_deathmatch",
        "team_CTF_bluespawn",
        "team_CTF_redspawn",
        "info_player_start",
        "team_WOLF_objective",
    ];

    for preferred in PREFERRED_CLASSES {
        if let Some(ent) = bsp.entities.iter().find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case(preferred))
        }) && let Some(origin_et) = ent.origin().filter(|o| o.is_finite())
        {
            // Raise eye height slightly above player spawn feet (+48 Quake units).
            let eye_et = origin_et + glam::Vec3::new(0.0, 0.0, 48.0);
            let pos_bevy = et_to_bevy_pos(eye_et);
            if !pos_bevy.is_finite() {
                continue;
            }

            // Intermission cameras in W:ET usually aim at a `target` -> `targetname` entity.
            if let Some(target_name) = ent.get("target")
                && let Some(target_ent) = bsp.entities.iter().find(|e| {
                    e.get("targetname")
                        .is_some_and(|tn| tn.eq_ignore_ascii_case(target_name))
                })
                && let Some(target_et) = target_ent.origin().filter(|t| t.is_finite())
            {
                let look_bevy = et_to_bevy_pos(target_et);
                if look_bevy.is_finite() && (look_bevy - pos_bevy).length_squared() > 1e-6 {
                    let tf = Transform::from_translation(pos_bevy).looking_at(look_bevy, Vec3::Y);
                    if tf.rotation.is_finite() {
                        return tf;
                    }
                }
            }

            let rot_bevy = ent
                .angles()
                .filter(|a| a.is_finite())
                .map(et_angles_to_bevy_quat)
                .filter(|q| q.is_finite())
                .unwrap_or(Quat::IDENTITY);
            return Transform::from_translation(pos_bevy).with_rotation(rot_bevy);
        }
    }

    // Fallback: center of worldspawn bounds slightly elevated.
    if let Some(ws) = bsp.worldspawn_model()
        && ws.mins.is_finite()
        && ws.maxs.is_finite()
    {
        let center_et = (ws.mins + ws.maxs) * 0.5;
        let center_bevy = et_to_bevy_pos(center_et);
        if center_bevy.is_finite() {
            return Transform::from_translation(center_bevy);
        }
    }

    Transform::from_xyz(0.0, 96.0, 256.0).looking_at(Vec3::ZERO, Vec3::Y)
}

/// Every texture of one shader material, loaded through [`TextureCache`] (#211).
pub struct ShaderTextures {
    /// Primary diffuse texture (checkerboard when missing).
    pub diffuse: Handle<Image>,
    /// Source dimensions of the diffuse texture, if known.
    pub diffuse_dims: Option<(u32, u32)>,
    /// `animMap` frames (or single image) of the base stage.
    pub base_frames: Vec<Handle<Image>>,
    /// Frames of every composited extra stage layer.
    pub layer_frames: Vec<Vec<Handle<Image>>>,
    /// Drop-in / procedural normal map.
    pub normal: Option<Handle<Image>>,
    /// Drop-in / procedural metallic-roughness map.
    pub roughness: Option<Handle<Image>>,
    /// Optional cosmetic indirect ambient occlusion map (`_ao` or `_orm` R-channel, `#14`).
    pub occlusion: Option<Handle<Image>>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel (`#14`).
    pub has_authored_metallic: bool,
    /// Visual Lab height map.
    pub height: Option<Handle<Image>>,
    /// Procedural PBR maps were skipped because Bevy draws the surface unlit (#204).
    pub pbr_skipped_unlit: bool,
}

/// Loads (or generates) every texture `def` needs into `texture_cache` / `images` without
/// building a material: used directly by map-load workers to decode off the main thread
/// (#211), and by [`build_shader_material`].
///
/// `dynamic_model` keeps procedural PBR maps on surfaces that are unlit at build time, since
/// model spawners may switch those materials to lit afterwards.
#[allow(clippy::too_many_arguments)]
pub fn load_shader_textures<S: ImageSink + ?Sized>(
    def: &ShaderDef,
    has_lightmap: bool,
    dynamic_model: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut S,
) -> ShaderTextures {
    let profile = settings.profile();
    let flags = TextureLoadFlags::for_shader(def);
    let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
    let clamped =
        primary_diffuse_stage(def).is_some_and(|st| matches!(st.map, Some(MapSource::ClampMap(_))));

    let (diffuse, diffuse_rgba) = texture_cache.load_diffuse_with_streaming(
        vfs,
        images,
        diffuse_path,
        clamped,
        flags,
        !dynamic_model,
    );
    let diffuse_dims = diffuse_rgba
        .as_deref()
        .map(RgbaImage::dimensions)
        .or_else(|| texture_cache.cached_diffuse_dims(diffuse_path, clamped, flags));

    // Multi-stage composition (#37/#65): load every animMap frame of the base stage and the
    // textures of up to Q3_MAX_STAGE_LAYERS extra stages.
    let plan = plan_stage_layers(def);
    let base_frames = plan.base.map_or_else(Vec::new, |stage| {
        load_stage_frames(texture_cache, vfs, images, stage, flags)
    });
    let layer_frames = plan
        .layers
        .iter()
        .map(|stage| load_stage_frames(texture_cache, vfs, images, stage, flags))
        .collect();

    // Bevy never samples normal / metallic-roughness maps of unlit or fog-only materials
    // (#204, #358).
    let wants_pbr =
        profile.procedural_normals && !def.pbr_hint.is_water && !is_fog_only_shader(def);
    let pbr_skipped_unlit = wants_pbr && !dynamic_model && material_is_unlit(def, has_lightmap);
    let (normal, roughness, occlusion, has_authored_metallic, height) =
        if wants_pbr && !pbr_skipped_unlit {
            // POM height maps (#193) only while POM is effectively on: with Visual Lab / POM off
            // eligible materials are remembered and get their height map lazily on toggle-on.
            let want_height = texture_cache.pom_heights()
                && !dynamic_model
                && (compute_exp_meta_flags(def, has_lightmap, diffuse_dims)
                    & super::material::Q3_META_ALLOW_POM)
                    != 0;
            let (base_roughness, metallic, material_class) = (
                def.pbr_hint.roughness,
                def.pbr_hint.metallic,
                def.pbr_hint.material_class,
            );
            // Multi-stage `tcGen environment` coat shaders (e.g. `textures/radar/road_puddle1`,
            // `road_bigpuddle`, `metal_wet1`) bind the blurry sky envmap in Stage 0 and the real
            // surface texture in a later stage. Derive procedural normal/roughness/AO/height maps
            // from `primary_material_texture` so puddle/wet brushes keep the asphalt/metal grain
            // of neighbouring brushes instead of turning mirror-flat from `envmap_radar.tga`.
            let pbr_source_path = def.primary_material_texture().unwrap_or(diffuse_path);
            // On a diffuse cache hit, decode the source once for every missing PBR map (#211).
            let shared_source;
            let source = match diffuse_rgba.as_deref() {
                Some(rgba) if pbr_source_path == diffuse_path => Some(rgba),
                _ if texture_cache.pbr_maps_missing_for_class(
                    pbr_source_path,
                    base_roughness,
                    metallic,
                    material_class,
                    want_height,
                ) =>
                {
                    shared_source = texture_cache.decode_pbr_source(vfs, pbr_source_path);
                    shared_source.as_ref()
                }
                _ => None,
            };
            let shared_pyramid = source.map(MultiscaleLuma::from_diffuse);
            let n = texture_cache.load_or_generate_normal_with_pyramid(
                vfs,
                images,
                pbr_source_path,
                source,
                shared_pyramid.as_ref(),
                material_class,
                want_height,
            );
            let (r, has_m) = match texture_cache.load_or_generate_roughness_with_pyramid(
                vfs,
                images,
                pbr_source_path,
                source,
                shared_pyramid.as_ref(),
                base_roughness,
                metallic,
                material_class,
            ) {
                Some((handle, has_m)) => (Some(handle), has_m),
                None => (None, false),
            };
            let ao = texture_cache.load_occlusion_sidecar(images, pbr_source_path);
            let h = if want_height {
                texture_cache.load_or_generate_height_with_pyramid(
                    vfs,
                    images,
                    pbr_source_path,
                    source,
                    shared_pyramid.as_ref(),
                )
            } else {
                None
            };
            (n, r, ao, has_m, h)
        } else {
            (None, None, None, false, None)
        };

    ShaderTextures {
        diffuse,
        diffuse_dims,
        base_frames,
        layer_frames,
        normal,
        roughness,
        occlusion,
        has_authored_metallic,
        height,
        pbr_skipped_unlit,
    }
}

/// Builds one [`Q3EnhancedMaterial`] for `def` (all stage textures with `nopicmip` /
/// `nomipmaps` honoured, `animMap` frames, procedural PBR maps) and registers its animation.
///
/// Shared by the BSP loader and runtime shader remaps (#63).
#[allow(clippy::too_many_arguments)]
pub fn build_shader_material(
    def: &ShaderDef,
    has_lightmap: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    build_shader_material_for(
        def,
        has_lightmap,
        false,
        vfs,
        settings,
        texture_cache,
        images,
        materials,
        animations,
    )
}

/// [`build_shader_material`] for dynamic model surfaces, whose lit state may change after the
/// build (procedural PBR maps are kept on build-time unlit surfaces).
#[allow(clippy::too_many_arguments)]
pub fn build_model_shader_material(
    def: &ShaderDef,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    build_shader_material_for(
        def,
        false,
        true,
        vfs,
        settings,
        texture_cache,
        images,
        materials,
        animations,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_shader_material_for(
    def: &ShaderDef,
    has_lightmap: bool,
    dynamic_model: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    let textures = load_shader_textures(
        def,
        has_lightmap,
        dynamic_model,
        vfs,
        settings,
        texture_cache,
        images,
    );
    let plan = plan_stage_layers(def);
    let base_animation = plan.base.map_or_else(Q3StageAnimation::default, |stage| {
        Q3StageAnimation::new(stage, textures.base_frames)
    });
    let mut layer_textures: [Option<Handle<Image>>; Q3_MAX_STAGE_LAYERS] = Default::default();
    let mut layer_animations = Vec::with_capacity(plan.layers.len());
    for ((slot, stage), frames) in layer_textures
        .iter_mut()
        .zip(plan.layers.iter())
        .zip(textures.layer_frames)
    {
        *slot = frames.first().cloned();
        layer_animations.push(Q3StageAnimation::new(stage, frames));
    }
    if plan.dropped > 0 {
        tracing::debug!(
            shader = %def.name,
            dropped = plan.dropped,
            "shader has more visible stages than Q3EnhancedMaterial composites"
        );
    }

    let mut mat = build_q3_enhanced_material_with_pbr(
        Q3MaterialBuildInputs {
            shader: def,
            diffuse_texture: textures.diffuse,
            normal_texture: textures.normal,
            roughness_texture: textures.roughness,
            height_texture: textures.height,
            diffuse_dims: textures.diffuse_dims,
            has_lightmap,
            settings,
            layer_textures,
        },
        Q3PbrSidecarInputs {
            occlusion_texture: textures.occlusion,
            has_authored_metallic_map: textures.has_authored_metallic,
        },
    );
    if textures.pbr_skipped_unlit {
        // Keep the scalars the (never sampled) procedural maps implied, so prepass / deferred
        // outputs stay bit-identical (#204).
        let (roughness, metallic) = standard_pbr_scalars(
            def,
            has_lightmap,
            settings,
            true,
            textures.has_authored_metallic,
        );
        mat.base.perceptual_roughness = roughness;
        mat.base.metallic = metallic;
    }
    // POM-eligible but built without a height map (POM off): remember it for lazy generation.
    let pom_source = (!dynamic_model
        && mat.extension.height_texture.is_none()
        && settings.profile().procedural_normals
        && !textures.pbr_skipped_unlit
        && !def.pbr_hint.is_water
        && !is_fog_only_shader(def)
        && (mat.extension.params.exp_info.z & super::material::Q3_META_ALLOW_POM) != 0)
        .then(|| {
            def.primary_diffuse_texture()
                .unwrap_or(def.name.as_str())
                .to_owned()
        });
    let handle = materials.add(mat);
    if let Some(path) = pom_source {
        texture_cache.note_pom_height_source(handle.id(), &path);
    }
    animations.register(
        &handle,
        Q3MaterialAnimation {
            base: base_animation,
            layers: layer_animations,
        },
    );
    handle
}

/// Bundled ECS parameters for [`handle_load_map_requests_system`].
#[derive(SystemParam)]
pub struct MapLoaderParams<'w, 's> {
    pub commands: Commands<'w, 's>,
    pub vfs_res: Option<ResMut<'w, MapVfsResource>>,
    pub audio_vfs: Option<ResMut<'w, crate::audio::AudioVfs>>,
    pub session: Option<ResMut<'w, crate::bridge::ClientGameSession>>,
    pub settings: Res<'w, RenderSettings>,
    pub meshes: ResMut<'w, Assets<Mesh>>,
    pub images: ResMut<'w, Assets<Image>>,
    pub materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    /// Plain materials of the depth-only [`SunShadowCasterBatch`]es.
    pub std_materials: ResMut<'w, Assets<StandardMaterial>>,
    /// Volumetric lighthouse / searchlight beams (`light_beams`).
    pub beam_materials: ResMut<'w, Assets<super::light_beams::LightBeamMaterial>>,
    pub material_animations: ResMut<'w, Q3MaterialAnimations>,
    pub texture_cache: ResMut<'w, TextureCache>,
    pub loaded_map: ResMut<'w, LoadedMapAssets>,
    pub ambient: ResMut<'w, GlobalAmbientLight>,
    pub shadow_map: ResMut<'w, DirectionalLightShadowMap>,
    pub existing_map_entities: Query<'w, 's, Entity, With<MapEntity>>,
    pub freecam_query:
        Query<'w, 's, (&'static mut Transform, &'static mut FreeCamController), With<Camera3d>>,
    pub shader_remaps: ResMut<'w, ShaderRemapState>,
    pub render_cvars: Res<'w, RenderCvarState>,
    pub visual_lab: Option<Res<'w, VisualLabConfig>>,
    pub vl_runtime: Option<ResMut<'w, VisualLabRuntimeAssets>>,
    pub map_load: ResMut<'w, MapLoadState>,
    pub characters: Option<ResMut<'w, CharacterCache>>,
    pub weapons: Option<ResMut<'w, WeaponAssetCache>>,
    pub texture_streaming: Option<ResMut<'w, TextureStreamingState>>,
    pub hardware_profile: Option<Res<'w, HardwareProfileState>>,
    pub compressed_formats: Option<Res<'w, CompressedImageFormatSupport>>,
}

/// Applies latched texture and lightmap cvars (`r_picmip`, `r_mapOverBrightBits`,
/// `r_overBrightBits`, `r_textureAnisotropy`, `r_ext_max_anisotropy`, `r_textureMode`) from `reg`
/// into [`RenderCvarState`], [`RenderSettings`], and [`TextureCache`] on `vid_restart`.
pub fn apply_latched_render_cvars(
    reg: &CvarRegistry,
    render_cvars: &mut RenderCvarState,
    settings: &mut RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
) {
    let mut next = RenderCvarState::from_registry(reg);

    // Honour `r_textureAnisotropy` alongside ET:Legacy's `r_ext_max_anisotropy`.
    if let Some(aniso_cvar) = reg.get("r_textureAnisotropy") {
        let ext_mc = reg
            .get("r_ext_max_anisotropy")
            .map_or(0, |c| c.modification_count());
        if aniso_cvar.modification_count() > ext_mc
            || (aniso_cvar.modification_count() > 0 && ext_mc == 0)
            || aniso_cvar.value() != aniso_cvar.reset_value()
        {
            next.texture.anisotropy =
                aniso_cvar.as_i32().clamp(1, i32::from(MAX_ANISOTROPY)) as u16;
        }
    }

    // ET shifts lightmap bytes by `r_mapOverBrightBits - r_overBrightBits` (clamped 0..=4);
    // `RenderCvarState` tracks both, exactly as `sync_render_cvars_system` does (#285).
    let overbright = lightmap_overbright_from_bits(next.brightness.effective_lightmap_bits());
    if (settings.lightmap_overbright - overbright).abs() > 1e-4 {
        settings.lightmap_overbright = overbright;
    }

    let next_texture = next.texture;
    if *render_cvars != next {
        *render_cvars = next;
    }

    texture_cache.set_quality(next_texture, images);
    texture_cache.clear();
}

/// System reacting to [`VidRestartEvent`] by reloading latched texture/lightmap cvars and
/// requesting a map reload / material rebuild when a map is currently loaded.
#[allow(clippy::too_many_arguments)]
pub fn handle_vid_restart_system(
    mut events: MessageReader<VidRestartEvent>,
    cvars: Option<Res<CvarStore>>,
    mut render_cvars: ResMut<RenderCvarState>,
    mut settings: ResMut<RenderSettings>,
    mut texture_cache: ResMut<TextureCache>,
    mut texture_streaming: Option<ResMut<TextureStreamingState>>,
    mut images: ResMut<Assets<Image>>,
    loaded_map: Res<LoadedMapAssets>,
    mut load_map: MessageWriter<LoadMapRequest>,
) {
    if events.read().count() == 0 {
        return;
    }
    if let Some(cvars) = cvars {
        apply_latched_render_cvars(
            &cvars.0,
            &mut render_cvars,
            &mut settings,
            &mut texture_cache,
            &mut images,
        );
    }
    if let Some(streaming) = texture_streaming.as_deref_mut() {
        streaming.clear();
    }
    if let Some(map_name) = loaded_map.map_name.as_deref() {
        tracing::info!(
            map = map_name,
            picmip = render_cvars.texture.picmip,
            anisotropy = render_cvars.texture.anisotropy,
            overbright = settings.lightmap_overbright,
            "vid_restart: reloading active map with latched renderer cvars"
        );
        load_map.write(LoadMapRequest::new(map_name));
    }
}

/// Background map load in flight (#211): BSP parsing, lightmap / texture decoding, procedural
/// PBR maps, patch tessellation, tangents, `ClipMap` and the weather ceiling run on the
/// [`AsyncComputeTaskPool`]; [`handle_load_map_requests_system`] applies the result on the main
/// thread when ready (the previous map stays loaded until then).
#[derive(Resource, Default)]
pub struct MapLoadState {
    task: Option<Task<Option<PreparedMap>>>,
    map_name: Option<String>,
    /// Published by `prepare_map` immediately after parsing the BSP (~15 ms in):
    /// `0` = pending, `1` = map has no global distance fog, `2` = map has global distance fog.
    fog_hint: Arc<AtomicU8>,
}

impl MapLoadState {
    /// `true` while a background map load is running.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.task.is_some()
    }

    /// Map name of the running background load.
    #[must_use]
    pub fn loading_map(&self) -> Option<&str> {
        self.map_name.as_deref()
    }

    /// Early global-fog hint published once the background task parses the BSP: `None` while
    /// still parsing, `Some(true)` when the map's camera carries `DistanceFog` (global fog, or an
    /// inert fog kept on maps with liquids), `Some(false)` otherwise.
    #[must_use]
    pub fn loading_map_has_fog(&self) -> Option<bool> {
        match self.fog_hint.load(Ordering::Acquire) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// Cancels the running background load (disconnect / unload); its staged assets are
    /// dropped without ever being uploaded.
    pub fn cancel(&mut self) {
        if self.task.take().is_some() {
            tracing::debug!(map = ?self.map_name, "cancelled background map load");
        }
        self.map_name = None;
        self.fog_hint.store(0, Ordering::Release);
    }
}

/// Inputs of a background map load, snapshotted on the main thread at request time.
struct MapLoadJob {
    map_name: String,
    vfs: Arc<Vfs>,
    shaders: Arc<ShaderLibrary>,
    settings: RenderSettings,
    cvars: RenderCvarState,
    patch_subdivisions_tier: u8,
    water_tessellation_tier: u8,
    /// Visual Lab deprecated BSP deluxemaps opt-in (#9).
    deluxemaps_enabled: bool,
    textures: TextureCache,
    images: StagedImages,
    characters: Option<CharacterCache>,
    weapons: Option<WeaponAssetCache>,
    fog_hint: Arc<AtomicU8>,
}

/// One worldspawn batch built off the main thread.
struct PreparedBatch {
    name: String,
    shader_idx: usize,
    has_lightmap: bool,
    deluxemap_page: Option<usize>,
    lightmap: Option<(Handle<Image>, Rect)>,
    pvs: PvsCluster,
    mesh: Mesh,
    sway: Option<VisualLabFoliageSway>,
    water_waves: Option<VisualLabWaterWaves>,
    alpha_cutout: Option<AlphaCutoutShadowBatch>,
    deform: Option<Q3DeformedSurface>,
    deform_aabb: Option<Aabb>,
    casts_shadows: bool,
    /// Index into `PreparedMap::shadow_casters` when merged into a [`SunShadowCasterBatch`] (#359).
    shadow_caster_group: Option<usize>,
    /// Foliage-only batch, shown / hidden live by `r_drawfoliage` ([`FoliageBatch`]).
    foliage: bool,
}

/// One [`SunShadowCasterBatch`] built off the main thread.
struct PreparedShadowCaster {
    name: String,
    mesh: Mesh,
    /// Normalized BSP shader names merged into this caster (#359).
    shaders: BTreeSet<String>,
}

/// One inline brush submodel part built off the main thread.
struct PreparedPart {
    shader_idx: usize,
    has_lightmap: bool,
    deluxemap_page: Option<usize>,
    lightmap: Option<Handle<Image>>,
    lightmap_uv_rect: Rect,
    mesh: Mesh,
    deform: Option<Q3DeformedSurface>,
    deform_aabb: Option<Aabb>,
    casts_shadows: bool,
    shadow_only: bool,
    is_liquid_submodel: bool,
}

/// Initial placement of an inline brush entity.
struct PreparedPlacement {
    model_idx: usize,
    transform: Transform,
    static_pvs: Option<PvsCluster>,
    initially_visible: bool,
    spin: Option<OfflineSpin>,
}

/// Everything a background map load produced; applied by [`commit_prepared_map`].
pub struct PreparedMap {
    map_name: String,
    vfs: Arc<Vfs>,
    bsp: Arc<BspMap>,
    shaders: Arc<ShaderLibrary>,
    settings: RenderSettings,
    weather: crate::vfx::WeatherKind,
    ceiling: crate::vfx::SkyCeilingMap,
    clip: Arc<ClipMap>,
    lightmaps: MapLightmaps,
    deluxemaps: MapDeluxemaps,
    textures: TextureCache,
    images: StagedImages,
    world_batches: Vec<PreparedBatch>,
    shadow_casters: Vec<PreparedShadowCaster>,
    inline_parts: Vec<(usize, Vec<PreparedPart>)>,
    placements: Vec<PreparedPlacement>,
    sky_clusters: Vec<i32>,
    sky_farbox: Option<PrefetchedSkyFarbox>,
    foliage_instances: usize,
    water_batches: usize,
    water_surface_batches: usize,
    water_subdivided_vertices: usize,
    alpha_shadow_batches: usize,
    tinted_glass: TintedGlassProjections,
    spawn_transform: Transform,
    characters: Option<CharacterCache>,
    weapons: Option<WeaponAssetCache>,
    prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    script_initial_state: Arc<super::map_script::MapScriptInitialState>,
    /// Per-normalized-texture localized world surface bounding spheres + PVS clusters for HD
    /// texture mip streaming (`#18`).
    stream_bounds: HashMap<String, Vec<StreamSurfaceBound>>,
}

/// System listening for [`LoadMapRequest`] messages to load or switch IBSP v47 maps live.
///
/// A request snapshots the renderer state and starts a background load (#211); the system
/// polls it every frame and applies the finished map, which marks [`LoadedMapAssets`] changed
/// on the frame the new map becomes current (the contract `finish_loading_system` and every
/// per-map system rely on). Without an [`AsyncComputeTaskPool`] the load runs inline.
pub fn handle_load_map_requests_system(
    mut requests: MessageReader<LoadMapRequest>,
    mut params: MapLoaderParams,
) {
    if let Some(last_req) = requests.read().last().cloned() {
        start_map_load(&last_req.map_name, &mut params);
    }

    let Some(task) = params.map_load.task.as_mut() else {
        return;
    };
    let Some(result) = bevy::tasks::futures::check_ready(task) else {
        return;
    };
    params.map_load.task = None;
    params.map_load.map_name = None;
    params.map_load.fog_hint.store(0, Ordering::Release);
    if let Some(prepared) = result {
        commit_prepared_map(prepared, &mut params);
    }
}

/// Snapshots renderer state into a [`MapLoadJob`] and starts it (replacing any running load).
fn start_map_load(map_name: &str, params: &mut MapLoaderParams) {
    let Some(vfs_ref) = params.vfs_res.as_deref() else {
        tracing::warn!(map = %map_name, "cannot load map: MapVfsResource is not inserted");
        return;
    };
    if vfs_ref.vfs.needs_local_map_scope(map_name) {
        let config = vfs_ref.vfs.config().clone();
        match crate::config::build_vfs(config) {
            Ok(mut scoped) => {
                scoped.set_local_map_scope(Some(map_name));
                let next = MapVfsResource::new(scoped);
                if let Some(audio) = params.audio_vfs.as_deref_mut() {
                    audio.0 = Arc::clone(&next.vfs);
                }
                if let Some(session) = params.session.as_deref_mut() {
                    session.vfs = Some(Arc::clone(&next.vfs));
                }
                if let Some(vfs_res) = params.vfs_res.as_deref_mut() {
                    *vfs_res = next;
                }
                tracing::info!(map = %map_name, "scoped local VFS to active map");
            }
            Err(err) => {
                tracing::warn!(map = %map_name, %err, "failed to scope local VFS to active map");
            }
        }
    }
    let Some(vfs_res) = params.vfs_res.as_deref() else {
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    params.map_load.cancel();

    let settings = params.settings.clone();
    let cvars = params.render_cvars.clone();
    let eff_vl = params
        .visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(settings.preset, Some(map_name)))
        .unwrap_or_default();
    let sidecar_root = eff_vl
        .pbr_sidecars
        .then(|| {
            params
                .vl_runtime
                .as_deref()
                .and_then(|rt| rt.sidecar_dir.clone())
        })
        .flatten();
    let texture_cache = &mut *params.texture_cache;
    texture_cache.sync_vfs(&vfs);
    texture_cache.configure_visual_lab(eff_vl.multi_scale_normals, sidecar_root);
    texture_cache.set_pom_heights(eff_vl.pom);
    let mip_filter = if settings.preset == VisualPreset::Classic {
        MipFilterMode::ClassicBox
    } else {
        MipFilterMode::LinearHighQuality
    };
    let tier = params
        .hardware_profile
        .as_deref()
        .map_or(HardwareTier::High, |hp| hp.recommendation.tier);
    let budget_mb = effective_texture_vram_budget_mb(cvars.texture_vram_budget_mb, tier);
    let streaming_enabled = cvars.texture_streaming && settings.preset != VisualPreset::Classic;
    let streaming_base_dim = streaming_base_dim_for_budget_mb(budget_mb);
    let supports_bc = params
        .compressed_formats
        .as_deref()
        .is_some_and(|c| c.0.contains(CompressedImageFormats::BC));
    texture_cache.configure_mip_and_streaming(
        mip_filter,
        streaming_enabled,
        streaming_base_dim,
        supports_bc,
    );
    // Latched image quality (#64, #363): `r_picmip` / filtering apply from this load on.
    // GPU-only cached textures cannot have their sampler retuned in place, so clear the cache
    // to re-decode them with the new sampler settings.
    if !texture_cache.set_quality(cvars.texture, &mut params.images) {
        texture_cache.clear();
    }
    texture_cache.begin_map_generation();

    let fog_hint = Arc::new(AtomicU8::new(0));
    params.map_load.fog_hint = Arc::clone(&fog_hint);

    let job = MapLoadJob {
        map_name: map_name.to_owned(),
        vfs,
        shaders,
        water_tessellation_tier: if settings.water_quality() > 0.05 {
            eff_vl.water_tessellation
        } else {
            0
        },
        settings,
        cvars,
        patch_subdivisions_tier: eff_vl.patch_subdivisions,
        deluxemaps_enabled: eff_vl.deluxemaps,
        textures: texture_cache.staging_copy(),
        images: StagedImages::new(&params.images),
        characters: params
            .characters
            .as_deref()
            .map(CharacterCache::staging_copy),
        weapons: params
            .weapons
            .as_deref()
            .map(WeaponAssetCache::staging_copy),
        fog_hint,
    };
    params.map_load.map_name = Some(map_name.to_owned());
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        params.map_load.task = Some(pool.spawn(async move { prepare_map(job) }));
    } else {
        params.map_load.map_name = None;
        if let Some(prepared) = prepare_map(job) {
            commit_prepared_map(prepared, params);
        }
    }
}

/// Splits `items` round-robin across `ComputeTaskPool` worker threads when available, running
/// `f` on each chunk in parallel and collecting all results. Falls back to sequential execution
/// in minimal/headless worlds without a task pool.
fn parallel_map_chunks<T: Send, R: Send + 'static>(
    items: Vec<T>,
    f: impl Fn(Vec<T>) -> Vec<R> + Sync,
) -> Vec<R> {
    let Some(pool) = ComputeTaskPool::try_get() else {
        return f(items);
    };
    let workers = pool.thread_num().clamp(1, items.len().max(1));
    if workers <= 1 || items.len() <= 2 {
        return f(items);
    }
    let mut buckets: Vec<Vec<T>> = (0..workers)
        .map(|_| Vec::with_capacity(items.len().div_ceil(workers)))
        .collect();
    for (idx, item) in items.into_iter().enumerate() {
        buckets[idx % workers].push(item);
    }
    let f = &f;
    let chunks = pool.scope(|scope| {
        for bucket in buckets {
            if !bucket.is_empty() {
                scope.spawn(async move { f(bucket) });
            }
        }
    });
    let total: usize = chunks.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for chunk in chunks {
        out.extend(chunk);
    }
    out
}

/// Returns `true` when `shader` should not cast sun/point-light shadows (translucent,
/// additive/multiplicative, decal/`polygonOffset`, sky, fullbright, water, glass, fog-only, or
/// `nodraw`, #213/#358/#359).
#[must_use]
pub(crate) fn should_skip_shadow_caster(shader: &ShaderDef, has_lightmap: bool) -> bool {
    shader.is_nodraw()
        || matches!(
            map_alpha_mode(shader),
            AlphaMode::Add | AlphaMode::Multiply | AlphaMode::Blend | AlphaMode::Premultiplied
        )
        || shader.polygon_offset
        || shader.is_sky()
        || matches!(
            lighting_model(shader, has_lightmap),
            Q3LightingModel::Fullbright
        )
        || shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || is_fog_only_shader(shader)
}

/// Worker half of a map load: everything that does not need the ECS world.
fn prepare_map(job: MapLoadJob) -> Option<PreparedMap> {
    let t_start = std::time::Instant::now();
    let MapLoadJob {
        map_name,
        vfs,
        shaders,
        settings,
        cvars,
        patch_subdivisions_tier,
        water_tessellation_tier,
        deluxemaps_enabled,
        mut textures,
        mut images,
        mut characters,
        mut weapons,
        fog_hint,
    } = job;

    let mut bsp = match BspMap::load_from_vfs(&vfs, &map_name) {
        Ok(map) => Arc::new(map),
        Err(err) => {
            tracing::error!(map = %map_name, error = %err, "failed to load BSP map");
            return None;
        }
    };

    // Publish global distance-fog presence immediately (~15 ms in) so canonical pipeline warmup
    // compiles with the exact `DISTANCE_FOG` state this map needs (e.g. off on `fueldump`, on on
    // `oasis` / `radar` / `goldrush` / `battery`). Maps with liquids count as fogged: their
    // camera keeps an inert fog so diving underwater never recompiles the world's pipelines.
    let has_global_fog = super::fog::map_fog_sources(&bsp, &shaders).0.is_some();
    let needs_fog_pipeline = has_global_fog || super::fog::map_has_liquid(&bsp);
    fog_hint.store(if needs_fog_pipeline { 2 } else { 1 }, Ordering::Release);

    // Map weather (`worldspawn` "atmosphere", e.g. radar `T=RAIN,...`) and the roof-clipping
    // ceiling map used by the rain / snow particles in `vfx::weather`.
    let weather = crate::vfx::detect_map_weather(&bsp);
    let patch_subdiv = adaptive_patch_subdivisions(&bsp, patch_subdivisions_tier);

    // Run independent BSP preprocessing passes concurrently across `ComputeTaskPool`:
    // weather ceiling map, collision `ClipMap`, face-to-PVS-cluster table, and lightmap atlas.
    let (ceiling, clip, face_clusters, lightmaps) = if let Some(pool) = ComputeTaskPool::try_get()
        && pool.thread_num() > 1
    {
        let bsp_ref = &*bsp;
        let vfs_ref = &*vfs;
        let shaders_ref = &*shaders;
        let map_name_ref = map_name.as_str();
        let overbright = settings.lightmap_overbright;
        let mut lm_images = images.fork();
        let mut ceiling_out = None;
        let mut clip_out = None;
        let mut clusters_out = None;
        let mut lightmaps_out = None;
        pool.scope(|scope| {
            scope.spawn(async {
                if weather != crate::vfx::WeatherKind::None {
                    tracing::info!(map = %map_name_ref, ?weather, "map weather enabled");
                }
                // Always rasterize `SkyCeilingMap` so HDR Sky IBL shelter masking (#10) suppresses
                // outdoor sky reflections inside bunkers/tunnels on both dry and weather maps.
                ceiling_out = Some(crate::vfx::SkyCeilingMap::from_bsp_with_shaders(
                    bsp_ref,
                    Some(shaders_ref),
                    crate::vfx::DEFAULT_SKY_CELL_SIZE,
                ));
            });
            scope.spawn(async {
                clip_out = Some(Arc::new(ClipMap::from_bsp(bsp_ref)));
            });
            scope.spawn(async {
                clusters_out = Some(build_face_cluster_map(bsp_ref));
            });
            scope.spawn(async {
                lightmaps_out = Some(build_map_lightmaps(
                    bsp_ref,
                    vfs_ref,
                    map_name_ref,
                    &mut lm_images,
                    overbright,
                ));
            });
        });
        images.extend(lm_images);
        (
            ceiling_out.expect("ceiling task"),
            clip_out.expect("clip task"),
            clusters_out.expect("clusters task"),
            lightmaps_out.expect("lightmaps task"),
        )
    } else {
        if weather != crate::vfx::WeatherKind::None {
            tracing::info!(map = %map_name, ?weather, "map weather enabled");
        }
        let ceiling = crate::vfx::SkyCeilingMap::from_bsp_with_shaders(
            &bsp,
            Some(&shaders),
            crate::vfx::DEFAULT_SKY_CELL_SIZE,
        );
        let clip = Arc::new(ClipMap::from_bsp(&bsp));
        let face_clusters = build_face_cluster_map(&bsp);
        let lightmaps = build_map_lightmaps(
            &bsp,
            &vfs,
            &map_name,
            &mut images,
            settings.lightmap_overbright,
        );
        (ceiling, clip, face_clusters, lightmaps)
    };
    // The decoded pages own the lightmap texels now; drop the raw RGB8 lump (#214).
    if let Some(map) = Arc::get_mut(&mut bsp) {
        map.lightmaps = Vec::new();
    }
    // Deprecated opt-in (#9): only synthesize/load BSP deluxemaps when explicitly enabled via
    // Visual Lab -> Deprecated (`r_expEnabled 1` + `r_expDeluxemaps 1`).
    let deluxemaps = if deluxemaps_enabled {
        let deluxe_home = (!vfs.config().home_path.as_os_str().is_empty())
            .then_some(vfs.config().home_path.as_path());
        build_map_deluxemaps(
            &bsp,
            &clip,
            &shaders,
            &lightmaps,
            &map_name,
            deluxe_home,
            &mut images,
        )
    } else {
        MapDeluxemaps::default()
    };
    // Tangents only feed normal / height maps, which exist only with procedural PBR maps on
    // lit non-water surfaces (skipping unlit / foliage / water saves MikkTSpace CPU time and
    // avoids unnecessary `VERTEX_TANGENTS` pipeline permutations).
    let want_tangents = settings.profile().procedural_normals;

    // Borrow each ShaderDef from the library instead of cloning it (#211).
    let shader_defs: Vec<std::borrow::Cow<'_, ShaderDef>> = bsp
        .shaders
        .iter()
        .map(|s| shaders.get_or_default_cow(&s.name))
        .collect();

    let lightmap_key =
        |face: &BspFace, shader_def: &ShaderDef| face_lightmap_key(&lightmaps, face, shader_def);
    let overbright = settings.lightmap_overbright;

    let t_pre = t_start.elapsed().as_millis();
    // 1. Batch worldspawn (*0) faces by `(spatial_cell, shader_idx, lightmap_num)`, unioning
    // all leaves' PVS clusters per batch so draw-call / entity count drops substantially while
    // retaining spatial frustum & PVS bounds.
    // Static opaque and alpha-masked non-deformed non-foliage geometry coalesces map-wide into
    // `[0, 0, 0]` (ET BSPs are ~30k–100k triangles total, so halving draw calls and shadow
    // casters beats cell splitting on both CPU submission and GPU preprocessing). Foliage,
    // transparent/blended, water, and CPU-deformed faces keep 4096-unit spatial cells for
    // back-to-front sorting, frustum culling, and localized vertex updates.
    const WORLD_BATCH_CELL_SIZE: f32 = 4096.0;
    let face_spatial_cell = |face: &BspFace| -> [i32; 3] {
        let center = if let Some(verts) = bsp.face_vertices(face)
            && !verts.is_empty()
        {
            let sample_verts = if face.face_type == FaceType::Foliage {
                let num_verts = usize::try_from(face.patch_height).unwrap_or(0);
                if num_verts < verts.len() {
                    &verts[num_verts..]
                } else {
                    verts
                }
            } else {
                verts
            };
            let mut mins = glam::Vec3::splat(f32::INFINITY);
            let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
            let mut any_finite = false;
            for v in sample_verts {
                if v.position.is_finite() {
                    mins = mins.min(v.position);
                    maxs = maxs.max(v.position);
                    any_finite = true;
                }
            }
            if any_finite {
                (mins + maxs) * 0.5
            } else {
                glam::Vec3::ZERO
            }
        } else if face.lightmap_origin.is_finite() {
            face.lightmap_origin
        } else {
            glam::Vec3::ZERO
        };
        if !center.is_finite() {
            return [0, 0, 0];
        }
        [
            (center.x / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.y / WORLD_BATCH_CELL_SIZE).floor() as i32,
            (center.z / WORLD_BATCH_CELL_SIZE).floor() as i32,
        ]
    };

    // Key: `(cell, shader, lightmap binding, unclustered)`. Faces referenced by no clustered
    // leaf get their own always-visible batch instead of poisoning a clustered batch with `-1`
    // (which `BspVisData` treats as visible from everywhere, #214).
    // Foliage faces batch apart (last key field) so `r_drawfoliage` can toggle them live (#285).
    let mut world_batches: HashMap<([i32; 3], usize, BatchLightmap, bool, bool), MeshBatchBuilder> =
        HashMap::new();
    // ET bakes the `r_drawfoliage` height scale at load; `0` only hides foliage (per frame).
    let foliage_scale = if cvars.draw_foliage > 0.0 {
        cvars.draw_foliage
    } else {
        1.0
    };
    let mut sky_clusters: BTreeSet<i32> = BTreeSet::new();
    // Localized 1024-unit spatial cells per shader for distance/PVS HD texture streaming (#18).
    const STREAM_BOUND_CELL_SIZE: f32 = 1024.0;
    let mut shader_stream_cells: HashMap<(usize, [i32; 3]), (Vec3, Vec3, BTreeSet<i32>)> =
        HashMap::new();

    if let Some(ws_model) = bsp.worldspawn_model() {
        for face_idx in ws_model.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx).map(|d| &**d) else {
                continue;
            };
            if is_sky_face(&bsp, face, shader_def) {
                sky_clusters.extend(face_clusters[face_idx].iter().copied());
            }
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let clusters_for_face = &face_clusters[face_idx];
            if let Some(verts) = bsp.face_vertices(face) {
                let mut fmin = Vec3::splat(f32::INFINITY);
                let mut fmax = Vec3::splat(f32::NEG_INFINITY);
                let mut any = false;
                for v in verts {
                    if v.position.is_finite() {
                        let bp = et_to_bevy_pos(v.position);
                        fmin = fmin.min(bp);
                        fmax = fmax.max(bp);
                        any = true;
                    }
                }
                if any {
                    let mid = (fmin + fmax) * 0.5;
                    let scell = [
                        (mid.x / STREAM_BOUND_CELL_SIZE).floor() as i32,
                        (mid.y / STREAM_BOUND_CELL_SIZE).floor() as i32,
                        (mid.z / STREAM_BOUND_CELL_SIZE).floor() as i32,
                    ];
                    let slot = shader_stream_cells.entry((shader_idx, scell)).or_insert((
                        Vec3::splat(f32::INFINITY),
                        Vec3::splat(f32::NEG_INFINITY),
                        BTreeSet::new(),
                    ));
                    slot.0 = slot.0.min(fmin);
                    slot.1 = slot.1.max(fmax);
                    slot.2.extend(clusters_for_face.iter().copied());
                }
            }
            let foliage = face.face_type == FaceType::Foliage;
            let needs_spatial_cell = foliage
                || !shader_def.deform_vertexes.is_empty()
                || shader_def.pbr_hint.is_water
                || !matches!(
                    map_alpha_mode(shader_def),
                    AlphaMode::Opaque | AlphaMode::Mask(_)
                );
            let cell = if needs_spatial_cell {
                face_spatial_cell(face)
            } else {
                [0, 0, 0]
            };
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let unclustered = clusters_for_face.is_empty();

            let batch = world_batches
                .entry((cell, shader_idx, lm_key, unclustered, foliage))
                .or_insert_with(|| {
                    let has_lm = lm_key.has_lightmap();
                    let mut builder = MeshBatchBuilder::for_shader(shader_def, has_lm, overbright);
                    builder.foliage_height_scale = Some(foliage_scale);
                    builder.patch_subdivisions = patch_subdiv;
                    // Skip tangents on water, fog-only (#358), CPU-deformed (#373) and unlit
                    // batches.
                    builder.want_tangents = want_tangents
                        && !shader_def.pbr_hint.is_water
                        && !is_fog_only_shader(shader_def)
                        && builder.deform.is_none()
                        && !material_is_unlit(shader_def, has_lm);
                    builder
                });
            batch.clusters.extend(clusters_for_face.iter().copied());
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }
    }

    // Every `(shader, has_lightmap)` material the map needs: its textures are decoded here.
    let mut material_keys: BTreeSet<(usize, bool)> = BTreeSet::new();
    let mut shadow_group_indices: HashMap<[i32; 3], usize> = HashMap::new();
    let mut shadow_group_builders: Vec<([i32; 3], ShadowCasterBuilder)> = Vec::new();
    let mut foliage_instances = 0usize;

    struct WorldBatchWork {
        name: String,
        shader_idx: usize,
        has_lightmap: bool,
        deluxemap_page: Option<usize>,
        lightmap: Option<(Handle<Image>, Rect)>,
        pvs: PvsCluster,
        builder: MeshBatchBuilder,
        allow_sway: bool,
        is_water: bool,
        alpha_cutout_eligible: bool,
        deform_vertexes: Option<Vec<DeformVertexes>>,
        casts_shadows: bool,
        shadow_caster_group: Option<usize>,
        foliage: bool,
    }
    let mut remaining_water_verts = MAX_ADAPTIVE_WATER_VERTICES;
    let mut water_subdivided_vertices = 0usize;
    // Every water-shaded batch, including `deformVertexes` oceans (Battery `ocean_*`) and angled
    // surfaces that never get wave geometry: these still need the depth prepass for shorelines.
    let mut water_surface_batches = 0usize;
    let mut world_work = Vec::with_capacity(world_batches.len());
    for ((cell, shader_idx, lm_key, _unclustered, foliage), mut builder) in world_batches {
        foliage_instances += builder.foliage_instances;
        if builder.is_empty() {
            continue;
        }
        // Empty = unclustered batch: potentially visible from every cluster.
        let pvs = PvsCluster::from_clusters(builder.clusters.iter().copied().collect());
        let lightmap = lm_key.resolve(&lightmaps);
        let has_lightmap = lightmap.is_some();
        let deluxemap_page = has_lightmap
            .then(|| lm_key.page_index(&lightmaps))
            .flatten();
        material_keys.insert((shader_idx, has_lightmap));
        let def = shader_defs.get(shader_idx).map(|d| &**d);
        let has_deform = builder.deform.is_some() && def.is_some();
        let allow_sway = !has_deform
            && def.is_some_and(|def| {
                (compute_exp_meta_flags(def, has_lightmap, None) & Q3_META_ALLOW_FOLIAGE_SWAY) != 0
            });
        let shades_as_water = def.is_some_and(|def| def.pbr_hint.is_water);
        water_surface_batches += usize::from(shades_as_water);
        let is_water = !has_deform && shades_as_water;
        if is_water && water_tessellation_tier > 0 && remaining_water_verts >= 3 {
            // Visual-only horizontal water subdivision (#308); ClipMap is never touched.
            let added = subdivide_horizontal_water_mesh(
                &mut WaterSubdivGeometry {
                    positions: &mut builder.positions,
                    normals: &mut builder.normals,
                    uv0s: &mut builder.uv0s,
                    uv1s: &mut builder.uv1s,
                    colors: &mut builder.colors,
                    tangents: &mut builder.tangents,
                    indices: &mut builder.indices,
                },
                water_tessellation_tier,
                &mut remaining_water_verts,
            );
            water_subdivided_vertices += added;
        }
        let alpha_cutout_eligible = def.is_some_and(is_alpha_cutout_shadow_eligible);
        let deform_vertexes = if has_deform {
            def.map(|d| d.deform_vertexes.clone())
        } else {
            None
        };
        // Foliage-only batches (grass / bushes) skip the alpha-tested CSM passes (#213).
        let foliage_only = builder.solid_faces == 0;
        let mut casts_shadows =
            !foliage_only && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
        let mut shadow_caster_group = None;
        // Static opaque casters merge into their cell's depth-only sun caster (#213); alpha-tested
        // (cut-out), deformed and swaying batches keep casting with their own material.
        if casts_shadows
            && !has_deform
            && !allow_sway
            && let Some(def) = def
            && map_alpha_mode(def) == AlphaMode::Opaque
        {
            let group_idx = *shadow_group_indices.entry(cell).or_insert_with(|| {
                let idx = shadow_group_builders.len();
                shadow_group_builders.push((cell, ShadowCasterBuilder::default()));
                idx
            });
            let bsp_shader_name = bsp
                .shaders
                .get(shader_idx)
                .map_or(def.name.as_str(), |s| s.name.as_str());
            let group = &mut shadow_group_builders[group_idx].1;
            group.append_batch(&builder);
            group.shaders.insert(normalize_shader_name(bsp_shader_name));
            casts_shadows = false;
            shadow_caster_group = Some(group_idx);
        }
        world_work.push(WorldBatchWork {
            name: format!(
                "WorldBatch_{}_{}_{}_s{shader_idx}_lm{}",
                cell[0],
                cell[1],
                cell[2],
                lm_key.label()
            ),
            shader_idx,
            has_lightmap,
            deluxemap_page,
            lightmap,
            pvs,
            builder,
            allow_sway,
            is_water,
            alpha_cutout_eligible,
            deform_vertexes,
            casts_shadows,
            shadow_caster_group,
            foliage,
        });
    }

    // Build all world batch meshes (including MikkTSpace tangent generation) in parallel.
    let prepared_batches: Vec<PreparedBatch> = parallel_map_chunks(world_work, |chunk| {
        chunk
            .into_iter()
            .map(|mut work| {
                let deform_aabb = work
                    .deform_vertexes
                    .as_deref()
                    .and_then(|deforms| work.builder.deform_aabb(deforms));
                let deform =
                    work.builder.deform.take().zip(work.deform_vertexes).map(
                        |(capture, deforms)| Q3DeformedSurface::from_capture(deforms, capture),
                    );
                // Per-vertex wind sway weights (#195); fully anchored batches stay static.
                let sway = work
                    .allow_sway
                    .then(|| {
                        VisualLabFoliageSway::from_geometry(
                            &work.builder.positions,
                            &work.builder.uv0s,
                        )
                    })
                    .flatten();
                let water_waves = work
                    .is_water
                    .then(|| {
                        VisualLabWaterWaves::from_geometry(
                            &work.builder.positions,
                            &work.builder.normals,
                            &work.builder.indices,
                        )
                    })
                    .flatten();
                let alpha_cutout = work.alpha_cutout_eligible.then(|| {
                    let (center, radius) = compute_batch_bounds_sphere(&work.builder.positions);
                    AlphaCutoutShadowBatch {
                        default_casts_shadows: work.casts_shadows,
                        center,
                        radius,
                    }
                });
                let mut mesh = work.builder.build_mesh();
                // Sway runs in the vertex stage (`q3_foliage_sway.wgsl`), selected by the weight
                // attribute: the mesh itself is static.
                let sway = sway.and_then(|(sway, weights)| {
                    (mesh.count_vertices() == weights.len()).then(|| {
                        mesh.insert_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, weights);
                        sway
                    })
                });
                if deform.is_none() && water_waves.is_none() {
                    // Static geometry is never touched on the CPU again: GPU-only after upload (#204).
                    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                }
                PreparedBatch {
                    name: work.name,
                    shader_idx: work.shader_idx,
                    has_lightmap: work.has_lightmap,
                    deluxemap_page: work.deluxemap_page,
                    lightmap: work.lightmap,
                    pvs: work.pvs,
                    mesh,
                    sway,
                    water_waves,
                    alpha_cutout,
                    deform,
                    deform_aabb,
                    casts_shadows: work.casts_shadows,
                    shadow_caster_group: work.shadow_caster_group,
                    foliage: work.foliage,
                }
            })
            .collect()
    });
    let water_batches = prepared_batches
        .iter()
        .filter(|b| b.water_waves.is_some())
        .count();
    let alpha_shadow_batches = prepared_batches
        .iter()
        .filter(|b| b.alpha_cutout.is_some())
        .count();

    let shadow_casters: Vec<PreparedShadowCaster> = shadow_group_builders
        .into_iter()
        .map(|(cell, group)| {
            let shaders = group.shaders.clone();
            PreparedShadowCaster {
                name: format!("SunShadowCasterBatch_{}_{}_{}", cell[0], cell[1], cell[2]),
                mesh: group.build_mesh(),
                shaders,
            }
        })
        .collect();

    // 2. Build inline brush submodels (*1, *2, ...) as separate mesh parts stored in LoadedMapAssets.
    struct InlinePartWork {
        model_idx: usize,
        shader_idx: usize,
        has_lightmap: bool,
        deluxemap_page: Option<usize>,
        lightmap: Option<Handle<Image>>,
        lightmap_uv_rect: Rect,
        builder: MeshBatchBuilder,
        deform_vertexes: Option<Vec<DeformVertexes>>,
        casts_shadows: bool,
        is_liquid_submodel: bool,
    }
    let mut inline_work: Vec<InlinePartWork> = Vec::new();
    let mut inline_shadow_parts: Vec<(usize, PreparedPart)> = Vec::new();
    for sub in bsp.inline_models() {
        let sub_has_liquid = bsp
            .brushes
            .get(sub.brush_range.clone())
            .is_some_and(|brushes| {
                brushes.iter().any(|brush| {
                    usize::try_from(brush.shader_num)
                        .ok()
                        .and_then(|idx| bsp.shaders.get(idx))
                        .is_some_and(|sh| {
                            (sh.content_flags.cast_unsigned()
                                & (CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA))
                                != 0
                        })
                })
            });
        let mut liquid_tagged = false;
        let mut sub_batches: HashMap<(usize, BatchLightmap), MeshBatchBuilder> = HashMap::new();
        for face_idx in sub.face_range {
            let face = &bsp.faces[face_idx];
            let Ok(shader_idx) = usize::try_from(face.shader_num) else {
                continue;
            };
            let Some(shader_def) = shader_defs.get(shader_idx).map(|d| &**d) else {
                continue;
            };
            if should_skip_face(&bsp, face, shader_def) {
                continue;
            }
            let (lm_key, lm_tile) = lightmap_key(face, shader_def);
            let batch = sub_batches.entry((shader_idx, lm_key)).or_insert_with(|| {
                let has_lm = lm_key.has_lightmap();
                let mut b = MeshBatchBuilder::for_shader(shader_def, has_lm, overbright);
                b.patch_subdivisions = patch_subdiv;
                b.want_tangents = want_tangents
                    && !shader_def.pbr_hint.is_water
                    && !is_fog_only_shader(shader_def)
                    && b.deform.is_none()
                    && !material_is_unlit(shader_def, has_lm);
                b
            });
            batch.uv1_tile = lm_tile;
            batch.append_face(&bsp, face_idx, face);
        }

        // Skip shadow casting on tiny non-structural inline brush models (switches/buttons) and
        // merge all opaque non-deformed shadow-casting parts of the submodel into a single
        // two-sided depth-only shadow caster mesh (just like worldspawn `SunShadowCasterBatch`).
        let sub_extent = (sub.maxs - sub.mins).abs().max_element();
        let sub_casts_shadows = sub_extent.is_finite() && sub_extent >= 16.0;
        let mut merged_shadow_builder: Option<ShadowCasterBuilder> = None;

        for ((shader_idx, lm_key), builder) in sub_batches {
            if builder.is_empty() {
                continue;
            }
            let lm_binding = lm_key.resolve(&lightmaps);
            let has_lightmap = lm_binding.is_some();
            let deluxemap_page = has_lightmap
                .then(|| lm_key.page_index(&lightmaps))
                .flatten();
            material_keys.insert((shader_idx, has_lightmap));
            let def = shader_defs.get(shader_idx).map(|d| &**d);
            let deform_vertexes = if builder.deform.is_some() {
                def.map(|d| d.deform_vertexes.clone())
            } else {
                None
            };
            let mut casts_shadows = sub_casts_shadows
                && builder.solid_faces > 0
                && !def.is_some_and(|def| should_skip_shadow_caster(def, has_lightmap));
            if casts_shadows
                && deform_vertexes.is_none()
                && let Some(def) = def
                && map_alpha_mode(def) == AlphaMode::Opaque
            {
                merged_shadow_builder
                    .get_or_insert_default()
                    .append_batch(&builder);
                casts_shadows = false;
            }
            let (lightmap, lightmap_uv_rect) = match lm_binding {
                Some((image, rect)) => (Some(image), rect),
                None => (None, Rect::new(0.0, 0.0, 1.0, 1.0)),
            };
            let is_liquid_submodel = sub_has_liquid && !liquid_tagged;
            if is_liquid_submodel {
                liquid_tagged = true;
            }
            inline_work.push(InlinePartWork {
                model_idx: sub.index,
                shader_idx,
                has_lightmap,
                deluxemap_page,
                lightmap,
                lightmap_uv_rect,
                builder,
                deform_vertexes,
                casts_shadows,
                is_liquid_submodel,
            });
        }

        if let Some(sb) = merged_shadow_builder {
            inline_shadow_parts.push((
                sub.index,
                PreparedPart {
                    shader_idx: 0,
                    has_lightmap: false,
                    deluxemap_page: None,
                    lightmap: None,
                    lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                    mesh: sb.build_mesh(),
                    deform: None,
                    deform_aabb: None,
                    casts_shadows: true,
                    shadow_only: true,
                    is_liquid_submodel: false,
                },
            ));
        }
    }

    let built_inline: Vec<(usize, PreparedPart)> = parallel_map_chunks(inline_work, |chunk| {
        chunk
            .into_iter()
            .map(|mut work| {
                let deform_aabb = work
                    .deform_vertexes
                    .as_deref()
                    .and_then(|deforms| work.builder.deform_aabb(deforms));
                let deform =
                    work.builder.deform.take().zip(work.deform_vertexes).map(
                        |(capture, deforms)| Q3DeformedSurface::from_capture(deforms, capture),
                    );
                let mut mesh = work.builder.build_mesh();
                if deform.is_none() {
                    // Deformed parts are cloned per placement on the CPU; static ones never (#204).
                    mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
                }
                (
                    work.model_idx,
                    PreparedPart {
                        shader_idx: work.shader_idx,
                        has_lightmap: work.has_lightmap,
                        deluxemap_page: work.deluxemap_page,
                        lightmap: work.lightmap,
                        lightmap_uv_rect: work.lightmap_uv_rect,
                        mesh,
                        deform,
                        deform_aabb,
                        casts_shadows: work.casts_shadows,
                        shadow_only: false,
                        is_liquid_submodel: work.is_liquid_submodel,
                    },
                )
            })
            .collect()
    });
    let mut inline_by_model: HashMap<usize, Vec<PreparedPart>> = HashMap::new();
    for (model_idx, part) in built_inline.into_iter().chain(inline_shadow_parts) {
        inline_by_model.entry(model_idx).or_default().push(part);
    }
    let inline_parts: Vec<(usize, Vec<PreparedPart>)> = inline_by_model.into_iter().collect();

    let script_initial_state = Arc::new(super::map_script::evaluate_map_initial_state(
        &bsp,
        &map_name,
        Some(&vfs),
    ));

    // Initial placement for inline brush entities (doors, bridges, movers, constructibles),
    // applying BSP spawnflags and `maps/<map>.script` `spawn` poses for offline Map Explore.
    let mut placements = Vec::new();
    for (ent_idx, ent) in bsp.entities.iter().enumerate() {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        if ent
            .classname()
            .is_some_and(|c| c.starts_with("trigger_") || c == "func_invisible_user")
        {
            continue;
        }
        if !inline_parts.iter().any(|(idx, _)| *idx == model_idx) {
            continue;
        }
        let resolved = script_initial_state.entity(ent_idx);
        let origin_bevy = resolved
            .map(|r| r.origin)
            .or_else(|| ent.origin())
            .filter(|o| o.is_finite())
            .map(et_to_bevy_pos)
            .filter(|p| p.is_finite())
            .unwrap_or(Vec3::ZERO);
        let rot_bevy = resolved
            .filter(|r| r.has_angles && r.angles.is_finite())
            .map(|r| inline_brush_rotation(r.angles))
            .filter(|q| q.is_finite())
            .unwrap_or_else(|| initial_inline_brush_rotation(ent));
        let initially_visible = resolved.is_none_or(|r| r.visible);
        let transform = Transform::from_translation(origin_bevy).with_rotation(rot_bevy);
        // Static brush models (never moved by the server) get PVS clusters from their placed
        // bounds (#214); movers keep being drawn from everywhere.
        let static_pvs = ent
            .classname()
            .filter(|c| is_static_brush_class(c))
            .and_then(|_| bsp.submodel_info(model_idx))
            .filter(|info| info.mins.is_finite() && info.maxs.is_finite())
            .map(|info| {
                let (mins, maxs) = placed_bounds_et(info.mins, info.maxs, &transform);
                PvsCluster::from_clusters(bsp.box_clusters(mins, maxs))
            });
        let spin = resolved
            .filter(|r| {
                r.angular_velocity != glam::Vec3::ZERO
                    && r.angular_velocity.is_finite()
                    && r.angles.is_finite()
            })
            .map(|r| OfflineSpin {
                base_angles: if r.has_angles {
                    r.angles
                } else {
                    glam::Vec3::ZERO
                },
                angular_velocity: r.angular_velocity,
            });
        placements.push(PreparedPlacement {
            model_idx,
            transform,
            static_pvs,
            initially_visible,
            spin,
        });
    }

    let t_meshes = t_start.elapsed().as_millis();
    // 3. Pre-warm stock characters, held weapons, and `misc_gamemodel` LOD sets concurrently so
    // we have the full set of map + model shader textures to decode in parallel, and keep the
    // parsed `Md3LodSet`s so `spawn_misc_gamemodels_system` does zero VFS/MD3 parsing on main.
    let mut gamemodel_paths: Vec<String> = super::gamemodels::extract_misc_gamemodels(&bsp)
        .into_iter()
        .map(|spawn| spawn.model)
        .collect();
    gamemodel_paths.sort_unstable();
    gamemodel_paths.dedup();

    let mut model_shader_names: BTreeSet<String> = BTreeSet::new();
    let loaded_gamemodels: Vec<(String, Arc<etgold_models::Md3LodSet>)> = if let Some(pool) =
        ComputeTaskPool::try_get()
        && pool.thread_num() > 1
    {
        let vfs_ref = &*vfs;
        let mut char_shaders = Vec::new();
        let mut weap_shaders = Vec::new();
        let mut gm_loaded = Vec::new();
        pool.scope(|scope| {
            if let Some(chars) = characters.as_mut() {
                scope.spawn(async {
                    chars.prewarm_stock(vfs_ref);
                    char_shaders = chars.stock_surface_shaders();
                });
            }
            if let Some(weaps) = weapons.as_mut() {
                scope.spawn(async {
                    weap_shaders = weaps.prewarm_stock(vfs_ref);
                });
            }
            scope.spawn(async {
                gm_loaded = parallel_map_chunks(gamemodel_paths, |chunk| {
                    chunk
                        .into_iter()
                        .filter_map(|path| {
                            let set =
                                etgold_models::Md3LodSet::load_from_vfs(vfs_ref, &path).ok()?;
                            Some((path.to_ascii_lowercase(), Arc::new(set)))
                        })
                        .collect()
                });
            });
        });
        model_shader_names.extend(char_shaders);
        model_shader_names.extend(weap_shaders);
        gm_loaded
    } else {
        if let Some(characters) = characters.as_mut() {
            characters.prewarm_stock(&vfs);
            model_shader_names.extend(characters.stock_surface_shaders());
        }
        if let Some(weapons) = weapons.as_mut() {
            model_shader_names.extend(weapons.prewarm_stock(&vfs));
        }
        gamemodel_paths
            .into_iter()
            .filter_map(|path| {
                let set = etgold_models::Md3LodSet::load_from_vfs(&vfs, &path).ok()?;
                Some((path.to_ascii_lowercase(), Arc::new(set)))
            })
            .collect()
    };
    let mut prefetched_gamemodels: HashMap<String, Arc<etgold_models::Md3LodSet>> =
        HashMap::with_capacity(loaded_gamemodels.len());
    for (lower, set) in loaded_gamemodels {
        for lod in &set.lods {
            for idx in 0..lod.surfaces.len() {
                if let Some(shader) = lod.resolve_shader(idx, None) {
                    model_shader_names.insert(shader.to_owned());
                }
            }
        }
        prefetched_gamemodels.insert(lower, set);
    }

    let t_models = t_start.elapsed().as_millis();
    // 4. Decode / generate every map & model texture (diffuse, animMap frames, stage layers,
    // procedural PBR maps) plus the sky farbox in parallel across `ComputeTaskPool`.
    // Ensure the checkerboard fallback handle exists once before forking per-worker caches.
    let _ = textures.missing_fallback(&mut images);
    enum TextureWorkItem {
        MapShader {
            shader_idx: usize,
            has_lightmap: bool,
        },
        ModelShader(String),
    }

    let workers = ComputeTaskPool::try_get()
        .map_or(1, |p| p.thread_num())
        .max(1);
    let sky_farbox: Option<PrefetchedSkyFarbox> = if workers <= 1 {
        for &(shader_idx, has_lightmap) in &material_keys {
            let fallback;
            let def = match shader_defs.get(shader_idx) {
                Some(def) => &**def,
                None => {
                    fallback = ShaderLibrary::default_for_texture("missing");
                    &fallback
                }
            };
            load_shader_textures(
                def,
                has_lightmap,
                false,
                &vfs,
                &settings,
                &mut textures,
                &mut images,
            );
        }
        for model_shader in &model_shader_names {
            super::models::prewarm_model_shader_textures(
                model_shader,
                &vfs,
                &shaders,
                &settings,
                &mut textures,
                &mut images,
            );
        }
        super::sky::prefetch_sky_farbox(&bsp, &shaders, &vfs, &mut textures, &mut images)
    } else {
        // Group work items by normalized primary diffuse texture so two workers never decode
        // the same diffuse image or generate duplicate PBR maps.
        let mut diffuse_bucket: HashMap<String, usize> = HashMap::new();
        let mut next_bucket = 0usize;
        let mut buckets: Vec<Vec<TextureWorkItem>> = (0..workers).map(|_| Vec::new()).collect();
        let mut assign_bucket = |key: String| -> usize {
            *diffuse_bucket.entry(key).or_insert_with(|| {
                let b = next_bucket % workers;
                next_bucket += 1;
                b
            })
        };
        for &(shader_idx, has_lightmap) in &material_keys {
            let primary = shader_defs
                .get(shader_idx)
                .map(|def| {
                    normalize_shader_name(
                        def.primary_diffuse_texture().unwrap_or(def.name.as_str()),
                    )
                })
                .unwrap_or_else(|| "missing".to_owned());
            let b = assign_bucket(primary);
            buckets[b].push(TextureWorkItem::MapShader {
                shader_idx,
                has_lightmap,
            });
        }
        for model_shader in model_shader_names {
            let def = shaders.get_or_default_cow(&model_shader);
            let primary =
                normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str()));
            let b = assign_bucket(primary);
            buckets[b].push(TextureWorkItem::ModelShader(model_shader));
        }

        let base_sidecar_hits = textures.sidecar_hits;
        let pool = ComputeTaskPool::get();
        let shader_defs_ref = &shader_defs;
        let vfs_ref = &*vfs;
        let shaders_ref = &*shaders;
        let settings_ref = &settings;
        let bsp_ref = &*bsp;
        let base_textures_ref = &textures;
        let base_images_ref = &images;
        let mut sky_farbox_out: Option<PrefetchedSkyFarbox> = None;

        let shards = pool.scope(|scope| {
            scope.spawn(async {
                let mut local_tex = base_textures_ref.staging_copy();
                let mut local_img = base_images_ref.fork();
                let fb = super::sky::prefetch_sky_farbox(
                    bsp_ref,
                    shaders_ref,
                    vfs_ref,
                    &mut local_tex,
                    &mut local_img,
                );
                sky_farbox_out = fb;
                (local_tex, local_img)
            });
            for bucket in buckets {
                if bucket.is_empty() {
                    continue;
                }
                scope.spawn(async move {
                    let mut local_tex = base_textures_ref.staging_copy();
                    let mut local_img = base_images_ref.fork();
                    for item in bucket {
                        match item {
                            TextureWorkItem::MapShader {
                                shader_idx,
                                has_lightmap,
                            } => {
                                let fallback;
                                let def = match shader_defs_ref.get(shader_idx) {
                                    Some(def) => &**def,
                                    None => {
                                        fallback = ShaderLibrary::default_for_texture("missing");
                                        &fallback
                                    }
                                };
                                load_shader_textures(
                                    def,
                                    has_lightmap,
                                    false,
                                    vfs_ref,
                                    settings_ref,
                                    &mut local_tex,
                                    &mut local_img,
                                );
                            }
                            TextureWorkItem::ModelShader(model_shader) => {
                                super::models::prewarm_model_shader_textures(
                                    &model_shader,
                                    vfs_ref,
                                    shaders_ref,
                                    settings_ref,
                                    &mut local_tex,
                                    &mut local_img,
                                );
                            }
                        }
                    }
                    (local_tex, local_img)
                });
            }
        });

        let mut added_sidecar_hits = 0usize;
        for (local_tex, mut local_img) in shards {
            added_sidecar_hits += local_tex.sidecar_hits.saturating_sub(base_sidecar_hits);
            textures.absorb_staged(local_tex);
            // Drop duplicate images from secondary/sky shards whose handles were not adopted by
            // `textures` (or `sky_farbox_out`) so they are not uploaded as orphans (#363).
            local_img.pending.retain(|(h, _)| !only_cache_holds(h));
            images.extend(local_img);
        }
        textures.sidecar_hits = base_sidecar_hits + added_sidecar_hits;
        sky_farbox_out
    };
    // 5. Extract sunlit stained/tinted-glass interior sunlight projections (#314).
    let tinted_glass = if let Some(sun) = super::lighting::find_map_sun_light(&bsp, &shaders) {
        let mut shader_tints: HashMap<usize, (Vec3, f32)> = HashMap::new();
        for (shader_idx, def) in shader_defs.iter().enumerate() {
            if !is_translucent_glass_shader(def) {
                continue;
            }
            let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
            let rgba = decode_rgba_from_vfs(&vfs, diffuse_path);
            if let Some(tint) = evaluate_tinted_glass_color(rgba.as_ref(), def) {
                shader_tints.insert(shader_idx, tint);
            }
        }
        if shader_tints.is_empty() {
            TintedGlassProjections::default()
        } else {
            let max_c = sun.color.x.max(sun.color.y).max(sun.color.z).max(1e-4);
            let norm = if max_c > 1.0 {
                sun.color / max_c
            } else {
                sun.color
            };
            let lin = Color::srgb(
                norm.x.clamp(0.0, 1.0),
                norm.y.clamp(0.0, 1.0),
                norm.z.clamp(0.0, 1.0),
            )
            .to_linear();
            extract_tinted_glass_projections(
                &bsp,
                &clip,
                &shader_tints,
                sun.sun_direction_zup(),
                Vec3::new(lin.red, lin.green, lin.blue),
            )
        }
    } else {
        TintedGlassProjections::default()
    };
    // Build per-texture localized surface bounds for HD texture mip streaming (#18).
    let mut stream_bounds: HashMap<String, Vec<StreamSurfaceBound>> = HashMap::new();
    for ((shader_idx, _), (mins, maxs, clusters)) in shader_stream_cells {
        if !mins.is_finite() || !maxs.is_finite() {
            continue;
        }
        let Some(def) = shader_defs.get(shader_idx) else {
            continue;
        };
        let key = normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str()));
        let center = (mins + maxs) * 0.5;
        let radius = ((maxs - mins) * 0.5).length();
        stream_bounds
            .entry(key)
            .or_default()
            .push(StreamSurfaceBound {
                center,
                radius,
                clusters: clusters.into_iter().collect(),
            });
    }
    // Include placed inline brush models (`func_door`, `func_static`, `func_explosive`,
    // `script_mover`) so textures shared with distant worldspawn brushes still promote to mip 0
    // when the camera approaches a door or interactive brush (#18).
    let inline_shaders: HashMap<usize, Vec<usize>> = inline_parts
        .iter()
        .map(|(model_idx, parts)| {
            let mut s: Vec<usize> = parts
                .iter()
                .filter(|p| !p.shadow_only)
                .map(|p| p.shader_idx)
                .collect();
            s.sort_unstable();
            s.dedup();
            (*model_idx, s)
        })
        .collect();
    for placement in &placements {
        let Some(shaders_used) = inline_shaders.get(&placement.model_idx) else {
            continue;
        };
        let Some(info) = bsp.submodel_info(placement.model_idx) else {
            continue;
        };
        if !info.mins.is_finite() || !info.maxs.is_finite() {
            continue;
        }
        let (et_mins, et_maxs) = placed_bounds_et(info.mins, info.maxs, &placement.transform);
        let b0 = et_to_bevy_pos(et_mins);
        let b1 = et_to_bevy_pos(et_maxs);
        let bmin = b0.min(b1);
        let bmax = b0.max(b1);
        if !bmin.is_finite() || !bmax.is_finite() {
            continue;
        }
        let center = (bmin + bmax) * 0.5;
        let radius = ((bmax - bmin) * 0.5).length();
        for &shader_idx in shaders_used {
            let Some(def) = shader_defs.get(shader_idx) else {
                continue;
            };
            let key =
                normalize_shader_name(def.primary_diffuse_texture().unwrap_or(def.name.as_str()));
            stream_bounds
                .entry(key)
                .or_default()
                .push(StreamSurfaceBound {
                    center,
                    radius,
                    clusters: Vec::new(),
                });
        }
    }
    drop(shader_defs);

    tracing::debug!(
        map = %map_name,
        preprocess_ms = t_pre,
        meshes_ms = t_meshes.saturating_sub(t_pre),
        models_ms = t_models.saturating_sub(t_meshes),
        textures_ms = t_start.elapsed().as_millis().saturating_sub(t_models),
        total_ms = t_start.elapsed().as_millis(),
        "prepared IBSP map off-thread"
    );

    let spawn_transform = find_map_spawn_transform(&bsp);
    Some(PreparedMap {
        map_name,
        vfs,
        bsp,
        shaders,
        settings,
        weather,
        ceiling,
        clip,
        lightmaps,
        deluxemaps,
        textures,
        images,
        world_batches: prepared_batches,
        shadow_casters,
        inline_parts,
        placements,
        sky_clusters: sky_clusters.into_iter().collect(),
        sky_farbox,
        foliage_instances,
        water_batches,
        water_surface_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
        tinted_glass,
        spawn_transform,
        characters,
        weapons,
        prefetched_gamemodels,
        script_initial_state,
        stream_bounds,
    })
}

/// Main-thread half of a map load: uploads the staged assets, builds the materials (all cache
/// hits by now), spawns the map entities and publishes [`LoadedMapAssets`].
fn commit_prepared_map(prepared: PreparedMap, params: &mut MapLoaderParams) {
    let PreparedMap {
        map_name,
        vfs,
        bsp,
        shaders,
        settings,
        weather,
        ceiling,
        clip,
        lightmaps,
        deluxemaps,
        textures,
        images,
        world_batches,
        shadow_casters,
        inline_parts,
        placements,
        sky_clusters,
        sky_farbox,
        foliage_instances,
        water_batches,
        water_surface_batches,
        water_subdivided_vertices,
        alpha_shadow_batches,
        tinted_glass,
        spawn_transform,
        characters,
        weapons,
        prefetched_gamemodels,
        script_initial_state,
        stream_bounds,
    } = prepared;
    let tinted_glass_surfaces = tinted_glass.surface_count;
    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).despawn();
    }
    params.commands.insert_resource(crate::vfx::WeatherConfig {
        kind: weather,
        ..Default::default()
    });
    params.commands.insert_resource(ceiling);
    params
        .commands
        .insert_resource(sky_farbox.unwrap_or_default());
    params.commands.insert_resource(tinted_glass);

    images.commit(&mut params.images);
    params.texture_cache.absorb_staged(textures);
    if let Some(streaming) = params.texture_streaming.as_deref_mut() {
        streaming.clear();
        let pending = params.texture_cache.take_pending_stream_entries();
        streaming.register_pending(pending, &stream_bounds);
    } else {
        let _ = params.texture_cache.take_pending_stream_entries();
    }
    if let (Some(cache), Some(staged)) = (params.characters.as_deref_mut(), characters) {
        cache.absorb_staged(staged);
    }
    if let (Some(cache), Some(staged)) = (params.weapons.as_deref_mut(), weapons) {
        cache.absorb_staged(staged);
    }
    params.shader_remaps.reset_map_materials();

    let mut material_cache: HashMap<(usize, bool, Option<usize>), Handle<Q3EnhancedMaterial>> =
        HashMap::new();
    let texture_cache = &mut *params.texture_cache;
    let image_assets = &mut *params.images;
    let materials = &mut *params.materials;
    let animations = &mut *params.material_animations;
    let remaps = &mut *params.shader_remaps;
    let mut get_or_build_material = |shader_idx: usize,
                                     has_lightmap: bool,
                                     deluxemap_page: Option<usize>|
     -> Handle<Q3EnhancedMaterial> {
        let deluxe_page = has_lightmap
            .then_some(deluxemap_page)
            .flatten()
            .filter(|&page| deluxemaps.page(page).is_some());
        if let Some(handle) = material_cache.get(&(shader_idx, has_lightmap, deluxe_page)) {
            return handle.clone();
        }
        let bsp_name = bsp.shaders.get(shader_idx).map(|s| s.name.as_str());
        let def = bsp_name.map_or_else(
            || std::borrow::Cow::Owned(ShaderLibrary::default_for_texture("missing")),
            |name| shaders.get_or_default_cow(name),
        );
        let handle = build_shader_material(
            &def,
            has_lightmap,
            &vfs,
            &settings,
            texture_cache,
            image_assets,
            materials,
            animations,
        );
        if let Some(page) = deluxe_page
            && let Some(deluxe_img) = deluxemaps.page(page)
            && let Some(mut mat) = materials.get_mut(&handle)
        {
            attach_deluxemap(&mut mat, Some(deluxe_img.clone()));
        }
        // Remaps (#63) are keyed by the BSP shader name, which is what `remapShader` names.
        remaps.register_material(&handle, bsp_name.unwrap_or(def.name.as_str()), has_lightmap);
        material_cache.insert((shader_idx, has_lightmap, deluxe_page), handle.clone());
        handle
    };

    // Depth-only sun casters share one plain two-sided material (`cull_mode: None`): their shadow
    // draws need no material bind group so each cascade multi-draws all of them at once (#213),
    // and two-sided rasterization ensures single-sided / `common/caulk`-backed interior ceilings
    // and walls occlude the sun. Spawn them before world batches so merged batches can reference
    // their caster entity (#359). They omit `PvsCluster` so roofs/walls outside the main camera's
    // PVS still cast shadows into interior rooms.
    let shadow_caster_count = shadow_casters.len();
    let mut shared_caster_material: Option<Handle<StandardMaterial>> = None;
    let mut get_caster_material = |std_materials: &mut Assets<StandardMaterial>| {
        shared_caster_material
            .get_or_insert_with(|| {
                std_materials.add(StandardMaterial {
                    cull_mode: None,
                    double_sided: true,
                    unlit: true,
                    ..default()
                })
            })
            .clone()
    };
    let mut caster_entities = Vec::with_capacity(shadow_caster_count);
    for caster in shadow_casters {
        let material = get_caster_material(&mut params.std_materials);
        let caster_mesh = params.meshes.add(caster.mesh);
        let caster_entity = params
            .commands
            .spawn((
                Name::new(caster.name),
                MapEntity,
                SunShadowCasterBatch,
                SunShadowCasterMeta {
                    shaders: caster.shaders,
                    mesh: caster_mesh.clone(),
                },
                Mesh3d(caster_mesh),
                MeshMaterial3d(material),
                Transform::IDENTITY,
                Visibility::Inherited,
                sun_shadow_caster_layers(true),
            ))
            .id();
        caster_entities.push(caster_entity);
    }

    let world_batch_count = world_batches.len();
    for batch in world_batches {
        let material =
            get_or_build_material(batch.shader_idx, batch.has_lightmap, batch.deluxemap_page);
        let mesh = params.meshes.add(batch.mesh);
        let mut ec = params.commands.spawn((
            Name::new(batch.name),
            MapEntity,
            batch.pvs,
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::Inherited,
            all_scene_layers(),
        ));
        if batch.foliage {
            ec.insert(FoliageBatch { mesh });
        }
        if let Some(group_idx) = batch.shadow_caster_group
            && let Some(&caster) = caster_entities.get(group_idx)
        {
            ec.insert(MergedSunShadowSource { caster });
        }
        if let Some(sway) = batch.sway {
            // Bounds covering every swayed pose (#195): the vertex stage displaces the mesh, so
            // its rest-pose Aabb would cull swaying tips at the screen edge.
            ec.insert((sway.padded_aabb(), NoAutoAabb, sway));
        }
        if let Some(waves) = batch.water_waves {
            // Bounds covering every displaced wave pose (#308): culling stays correct and Bevy
            // never recomputes the Aabb from the rewritten vertices.
            ec.insert((waves.padded_aabb(), NoAutoAabb, waves));
        }
        if let Some(alpha_cutout) = batch.alpha_cutout {
            ec.insert(alpha_cutout);
        }
        if !batch.casts_shadows {
            ec.insert(NotShadowCaster);
        }
        if let Some((lm_image, uv_rect)) = batch.lightmap {
            ec.insert(Lightmap {
                image: lm_image,
                uv_rect,
                ..default()
            });
        }
        if let Some(surface) = batch.deform {
            // Conservative padded bounds instead of `NoFrustumCulling` (#212): off-screen
            // deformed batches are culled from the main and shadow passes and skipped by
            // `update_q3_deforms_system`.
            ec.insert(surface);
            if let Some(aabb) = batch.deform_aabb {
                ec.insert((aabb, NoAutoAabb));
            }
        }
    }

    let volumetric_beams = params.settings.preset == VisualPreset::EtGold;
    let mut inline_models: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    for (model_idx, parts) in inline_parts {
        let parts = parts
            .into_iter()
            .map(|part| {
                let light_beams = if volumetric_beams
                    && !part.shadow_only
                    && bsp
                        .shaders
                        .get(part.shader_idx)
                        .and_then(|s| shaders.get(&s.name))
                        .is_some_and(super::light_beams::is_light_beam_shader)
                {
                    super::light_beams::fit_mesh_beam_cones(&part.mesh)
                } else {
                    Vec::new()
                };
                let (material, shadow_only_material) = if part.shadow_only {
                    let shadow_mat = get_caster_material(&mut params.std_materials);
                    (Handle::default(), Some(shadow_mat))
                } else {
                    (
                        get_or_build_material(
                            part.shader_idx,
                            part.has_lightmap,
                            part.deluxemap_page,
                        ),
                        None,
                    )
                };
                SubmodelMeshPart {
                    material,
                    mesh: params.meshes.add(part.mesh),
                    lightmap: part.lightmap,
                    lightmap_uv_rect: part.lightmap_uv_rect,
                    deform: part.deform,
                    deform_aabb: part.deform_aabb,
                    casts_shadows: part.casts_shadows,
                    shadow_only_material,
                    is_liquid_submodel: part.is_liquid_submodel,
                    light_beams,
                }
            })
            .collect();
        inline_models.insert(model_idx, parts);
    }

    for placement in placements {
        let Some(parts) = inline_models.get(&placement.model_idx) else {
            continue;
        };
        let model_idx = placement.model_idx;
        for (part_idx, part) in parts.iter().enumerate() {
            // A spinning mover's fake light shafts (Battery's lighthouse) become volumetric
            // beams; they keep the mover's markers so the same systems pose and hide them.
            if let Some(spin) = placement.spin
                && !part.light_beams.is_empty()
            {
                for (beam_idx, cone) in part.light_beams.iter().enumerate() {
                    let beam = super::light_beams::light_beam_bundle(
                        *cone,
                        &placement.transform,
                        &mut params.meshes,
                        &mut params.beam_materials,
                    );
                    params.commands.spawn((
                        Name::new(format!("InlineModel_{model_idx}_beam_{part_idx}_{beam_idx}")),
                        MapEntity,
                        beam,
                        placement.transform,
                        if placement.initially_visible {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        },
                        all_scene_layers(),
                        InlineBrushModel {
                            model_index: model_idx,
                        },
                        spin,
                    ));
                }
                continue;
            }
            let mut ec = spawn_inline_model_part(
                &mut params.commands,
                &mut params.meshes,
                model_idx,
                part_idx,
                part,
                placement.transform,
            );
            ec.insert(InlineBrushModel {
                model_index: model_idx,
            });
            if let Some(spin) = placement.spin {
                ec.insert(spin);
            }
            if !placement.initially_visible {
                ec.insert(Visibility::Hidden);
            }
            if let Some(pvs) = &placement.static_pvs
                && part.shadow_only_material.is_none()
            {
                // `Visibility` stays owned by the live entity sync (destroyed / hidden brushes).
                // Shadow-only casters skip camera PVS culling so roofs/walls outside the viewer's
                // PVS still occlude the sun.
                ec.insert((pvs.clone(), PvsCullByLayers));
            }
        }
    }

    // 3. Spawn hybrid lighting (sun CSM + budgeted atmospheric point lights).
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        &shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // 4. Relocate any active FreeCam viewer to the spawn transform.
    for (mut cam_transform, mut freecam) in &mut params.freecam_query {
        *cam_transform = spawn_transform;
        freecam.sync_angles_from_transform(&spawn_transform);
    }

    tracing::info!(
        map = %map_name,
        world_batches = world_batch_count,
        sun_shadow_casters = shadow_caster_count,
        foliage_instances,
        inline_models = inline_models.len(),
        lightmaps = lightmaps.len(),
        lightmap_pages = lightmaps.pages.len(),
        deluxemap_pages = deluxemaps.len(),
        deluxemap_source = ?deluxemaps.source,
        lights = light_entities.len(),
        cached_textures = params.texture_cache.len(),
        "loaded IBSP v47 scene"
    );

    if let Some(rt) = params.vl_runtime.as_deref_mut() {
        rt.sidecar_hits = params.texture_cache.sidecar_hits();
        rt.water_batches = water_batches;
        rt.water_surface_batches = water_surface_batches;
        rt.water_subdivided_vertices = water_subdivided_vertices;
        rt.alpha_shadow_batches = alpha_shadow_batches;
        rt.alpha_shadow_active = 0;
        rt.tinted_glass_surfaces = tinted_glass_surfaces;
        rt.tinted_glass_cookies = 0;
    }
    // Previous-map textures are swept once its materials have been dropped (#204).
    params.texture_cache.schedule_eviction();

    let loaded = &mut *params.loaded_map;
    loaded.map_name = Some(map_name);
    loaded.bsp = Some(bsp);
    loaded.clip = Some(clip);
    loaded.lightmaps = lightmaps;
    loaded.deluxemaps = deluxemaps;
    loaded.inline_models = inline_models;
    loaded.spawn_transform = spawn_transform;
    loaded.foliage_instances = foliage_instances;
    loaded.sky_clusters = sky_clusters;
    loaded.prefetched_gamemodels = prefetched_gamemodels;
    loaded.script_initial_state = Some(script_initial_state);
}

/// Prunes animation entries of dropped materials and runs the scheduled [`TextureCache`]
/// eviction sweep after a map switch or unload (#204).
pub fn evict_stale_map_textures_system(
    mut texture_cache: ResMut<TextureCache>,
    mut animations: ResMut<Q3MaterialAnimations>,
    materials: Res<Assets<Q3EnhancedMaterial>>,
) {
    if !texture_cache.eviction_pending() {
        return;
    }
    // Registered animations hold their `animMap` frame handles: drop those of dead materials
    // first so their textures become evictable.
    if animations
        .entries
        .keys()
        .any(|id| materials.get(*id).is_none())
    {
        animations
            .entries
            .retain(|id, _| materials.get(*id).is_some());
    }
    if let Some(evicted) = texture_cache.tick_eviction()
        && evicted > 0
    {
        tracing::debug!(
            evicted,
            remaining = texture_cache.len(),
            "evicted textures unused by the current map"
        );
    }
}

/// Resolves the active camera PVS cluster, freezing it at the cluster captured when `r_lockpvs`
/// was enabled (`locked_cluster`).
#[must_use]
pub fn resolve_pvs_cluster(
    bsp: &BspMap,
    cam_et: glam::Vec3,
    lock_pvs: bool,
    locked_cluster: &mut Option<i32>,
) -> i32 {
    if lock_pvs {
        *locked_cluster.get_or_insert_with(|| bsp.point_cluster(cam_et))
    } else {
        *locked_cluster = None;
        bsp.point_cluster(cam_et)
    }
}

/// Per-view PVS state reused across [`pvs_visibility_system`] runs (no per-frame allocation).
#[derive(Debug, Default)]
pub struct PvsScratch {
    /// `(main cluster, portal cluster or i32::MIN)` of the last evaluation.
    last_key: Option<(i32, i32)>,
    /// Sorted unique multiview PIP clusters of the last evaluation.
    last_multiview: Vec<i32>,
    /// Multiview clusters gathered this frame.
    multiview: Vec<i32>,
    /// Whether PVS culling was applied last frame.
    enabled: bool,
    /// `r_lockpvs` frozen cluster.
    locked_cluster: Option<i32>,
    /// Cached `(portal origin, portal cluster)`.
    portal_cache: Option<(Vec3, i32)>,
    /// Leaf areas per cluster of the loaded map (#280) and its `Arc<BspMap>` address.
    cluster_areas: ClusterAreas,
    cluster_areas_map: usize,
}

/// PVS clusters of every scene view (#207): each view only renders what its own PVS reaches.
struct PvsViews<'a> {
    bsp: &'a BspMap,
    main: i32,
    portal: Option<i32>,
    multiview: &'a [i32],
    /// Server area mask of the main view and the cluster areas it is tested against (#280).
    areas: &'a ClusterAreas,
    area_mask: &'a AreaMask,
}

impl PvsViews<'_> {
    /// `(main, sky portal, multiview)` potential visibility of `cluster`. Only the main view
    /// is gated by the server's area mask, which is computed for the client's own viewpoint.
    fn visible(&self, cluster: &PvsCluster) -> (bool, bool, bool) {
        (
            cluster.is_visible_through_areas(self.bsp, self.main, self.areas, self.area_mask),
            self.portal
                .is_some_and(|c| cluster.is_visible_from(self.bsp, c)),
            self.multiview
                .iter()
                .any(|&c| cluster.is_visible_from(self.bsp, c)),
        )
    }
}

/// Query data of entities culled by [`pvs_visibility_system`].
type PvsTargetData = (
    &'static PvsCluster,
    &'static mut Visibility,
    Option<&'static mut RenderLayers>,
    Has<PvsCullByLayers>,
);

/// Applies the per-view PVS result to one entity: per-view [`RenderLayers`] (when present) and,
/// unless [`PvsCullByLayers`], `Visibility::Hidden` when no view's PVS reaches it.
fn apply_pvs_views(
    views: &PvsViews<'_>,
    (cluster, mut vis, layers, layers_only): (
        &PvsCluster,
        Mut<Visibility>,
        Option<Mut<RenderLayers>>,
        bool,
    ),
) {
    let (main, portal, multiview) = views.visible(cluster);
    if let Some(mut layers) = layers {
        let mut target = scene_layers(main, portal, multiview);
        // Preserve `SUN_SHADOW_CASTER_LAYER` on shadow-casting entities (e.g. budgeted map
        // `PointLight`s in `visual_lab/lights.rs`) while any scene view's PVS reaches them,
        // so crossing a cluster boundary never drops layer 27 for 1 frame (#369).
        if (main || portal || multiview)
            && layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
        {
            target = target.with(SUN_SHADOW_CASTER_LAYER);
        }
        layers.set_if_neq(target);
    }
    if !layers_only {
        vis.set_if_neq(if main || portal || multiview {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Per-frame PVS culling of [`PvsCluster`] entities from the active 3D camera's current (or
/// `r_lockpvs`-frozen) BSP cluster.
///
/// Secondary views no longer union their PVS into the shared [`Visibility`] (#207): every
/// entity's [`RenderLayers`] carry layer `0` only when the main view's PVS reaches it,
/// [`SKY_PORTAL_SCENE_LAYER`] for the sky portal camera's PVS and [`MULTIVIEW_SCENE_LAYER`] for
/// the PIP cameras' PVS; `Visibility::Hidden` is used only when no view reaches it. Also flags
/// [`SkyRenderState::sky_pvs_culled`] when no sky surface is potentially visible from the main
/// view, so the sky portal camera can idle. [`SunShadowCasterBatch`] entities are excluded so
/// roofs and exterior walls outside the camera's PVS continue to block directional sunlight.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn pvs_visibility_system(
    loaded_map: Res<LoadedMapAssets>,
    settings: Res<RenderSettings>,
    devtools: Option<Res<crate::ui::DevToolsState>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    portal: Option<Res<SkyPortalState>>,
    portal_cameras: Query<&Camera, With<SkyPortalCamera>>,
    multiview_cameras: Query<(&GlobalTransform, &crate::render::multiview::MultiviewCamera)>,
    // `Added<RenderLayers>` reads `RenderLayers`, which `PvsTargetData` writes, so the two
    // queries share a `ParamSet` (B0001).
    mut pvs_queries: ParamSet<(
        Query<
            PvsTargetData,
            (
                Without<super::flares::FlareBillboard>,
                Without<SunShadowCasterBatch>,
            ),
        >,
        Query<
            Entity,
            (
                Or<(Changed<PvsCluster>, Added<RenderLayers>)>,
                Without<super::flares::FlareBillboard>,
                Without<SunShadowCasterBatch>,
            ),
        >,
    )>,
    mut changed_buf: Local<Vec<Entity>>,
    sky_state: Option<ResMut<SkyRenderState>>,
    area_mask: Option<Res<AreaMask>>,
    mut scratch: Local<PvsScratch>,
) {
    let scratch = &mut *scratch;
    let no_mask = AreaMask::default();
    let mask_changed = area_mask.as_ref().is_some_and(|m| m.is_changed());
    let area_mask = area_mask.as_deref().unwrap_or(&no_mask);
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        scratch.last_key = None;
        scratch.locked_cluster = None;
        return;
    };
    if loaded_map.is_changed() {
        scratch.locked_cluster = None;
        scratch.portal_cache = None;
    }
    if let Some(arc) = loaded_map.bsp.as_ref()
        && scratch.cluster_areas_map != Arc::as_ptr(arc) as usize
    {
        scratch.cluster_areas = ClusterAreas::from_bsp(bsp);
        scratch.cluster_areas_map = Arc::as_ptr(arc) as usize;
    }

    if !settings.pvs_culling_enabled {
        if scratch.enabled {
            for (_, mut vis, layers, layers_only) in &mut pvs_queries.p0() {
                if let Some(mut layers) = layers {
                    let mut target = all_scene_layers();
                    if layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)) {
                        target = target.with(SUN_SHADOW_CASTER_LAYER);
                    }
                    layers.set_if_neq(target);
                }
                if !layers_only {
                    vis.set_if_neq(Visibility::Inherited);
                }
            }
            scratch.enabled = false;
            scratch.last_key = None;
        }
        if let Some(mut sky) = sky_state
            && sky.sky_pvs_culled
        {
            sky.sky_pvs_culled = false;
        }
        return;
    }

    let Some(cam_transform) = camera_query.iter().next() else {
        return;
    };

    let lock_pvs = devtools.as_ref().is_some_and(|d| d.lock_pvs);
    let cam_et = bevy_to_et_pos(cam_transform.translation());
    let current_cluster = resolve_pvs_cluster(bsp, cam_et, lock_pvs, &mut scratch.locked_cluster);

    // The main view only needs the sky portal while a sky surface is in its PVS (#207).
    if let Some(mut sky) = sky_state {
        let sky_in_pvs = current_cluster < 0
            || loaded_map.sky_clusters.is_empty()
            || loaded_map
                .sky_clusters
                .iter()
                .any(|&c| bsp.is_cluster_visible(current_cluster, c));
        if sky.sky_pvs_culled == sky_in_pvs {
            sky.sky_pvs_culled = !sky_in_pvs;
        }
    }

    // While the sky-portal camera renders, its own PVS feeds the portal scene layer (#66).
    let portal_active = portal_cameras.iter().any(|camera| camera.is_active);
    let portal_cluster = portal
        .as_ref()
        .and_then(|p| p.effective())
        .filter(|_| portal_active)
        .map(|p| match scratch.portal_cache {
            Some((origin, cluster)) if origin == p.origin => cluster,
            _ => {
                let cluster = bsp.point_cluster(p.origin);
                scratch.portal_cache = Some((p.origin, cluster));
                cluster
            }
        });
    // Multiview PIP cameras (#106) see their own PVS through the multiview scene layer.
    // Skip isolated UI preview cameras (`!cam.is_world_pip()`, e.g. HUD head / limbo turntable)
    // which sit outside the BSP (cluster -1) and would otherwise disable PVS culling map-wide.
    scratch.multiview.clear();
    scratch.multiview.extend(
        multiview_cameras
            .iter()
            .filter(|(_, cam)| cam.is_world_pip())
            .map(|(tf, _)| bsp.point_cluster(bevy_to_et_pos(tf.translation()))),
    );
    scratch.multiview.sort_unstable();
    scratch.multiview.dedup();
    let key = (current_cluster, portal_cluster.unwrap_or(i32::MIN));

    let views_changed = !scratch.enabled
        || scratch.last_key != Some(key)
        || scratch.multiview != scratch.last_multiview
        || mask_changed
        || loaded_map.is_changed();
    if views_changed {
        scratch.enabled = true;
        scratch.last_key = Some(key);
        std::mem::swap(&mut scratch.multiview, &mut scratch.last_multiview);
    }
    let views = PvsViews {
        bsp,
        main: current_cluster,
        portal: portal_cluster,
        multiview: &scratch.last_multiview,
        areas: &scratch.cluster_areas,
        area_mask,
    };

    if views_changed {
        for item in &mut pvs_queries.p0() {
            apply_pvs_views(&views, item);
        }
    } else {
        // Same views: only re-check entities whose clusters changed (new batches, pooled
        // decals re-placed in place) or that just received scene layers.
        changed_buf.clear();
        changed_buf.extend(pvs_queries.p1().iter());
        let mut batch_query = pvs_queries.p0();
        for &entity in changed_buf.iter() {
            if let Ok(item) = batch_query.get_mut(entity) {
                apply_pvs_views(&views, item);
            }
        }
    }
}

/// Slab test: whether the ray `origin + t * dir`, `t` in `(0, max_t)`, can touch the box
/// `mins..=maxs` (cheap pre-reject before per-triangle tests).
fn ray_hits_aabb(
    origin: glam::Vec3,
    dir: glam::Vec3,
    mins: glam::Vec3,
    maxs: glam::Vec3,
    max_t: f32,
) -> bool {
    let inv = dir.recip();
    let t0 = (mins - origin) * inv;
    let t1 = (maxs - origin) * inv;
    // Axes the ray is parallel to yield `NaN` / `inf`; `min` / `max` drop the `NaN`s.
    let near = t0.min(t1).max_element().max(0.0);
    let far = t0.max(t1).min_element().min(max_t);
    // Inclusive with a small slack so grazing hits the triangle test would accept still pass.
    near <= far + 1e-3
}

/// Möller–Trumbore ray-triangle intersection returning distance `t > 0.001` if hit.
fn ray_triangle_intersect(
    origin: glam::Vec3,
    dir: glam::Vec3,
    v0: glam::Vec3,
    v1: glam::Vec3,
    v2: glam::Vec3,
) -> Option<f32> {
    const EPS: f32 = 1e-6;
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let h = dir.cross(e2);
    let a = e1.dot(h);
    if a.abs() < EPS {
        return None;
    }
    let f = 1.0 / a;
    let s = origin - v0;
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * dir.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    (t > 0.001).then_some(t)
}

/// Center-ray BSP face shader lookup for the Dev Tools Shader Overlay (`devtools.show_shader_names`).
///
/// Combines [`ClipMap::box_trace`] (when loaded) with exact ray-face intersection against the
/// worldspawn BSP faces so the readout reports the exact Q3 shader name, face type, lightmap
/// index, surface/content flags, distance, and camera PVS cluster.
#[must_use]
pub fn raycast_bsp_shader(
    bsp: &BspMap,
    clipmap: Option<&ClipMap>,
    origin_et: glam::Vec3,
    forward_et: glam::Vec3,
    max_dist: f32,
) -> CrosshairShaderInfo {
    let dir = forward_et.normalize_or_zero();
    let cluster = bsp.point_cluster(origin_et);
    if dir.length_squared() < 1e-6 || max_dist <= 0.0 {
        return CrosshairShaderInfo {
            cluster,
            ..Default::default()
        };
    }

    let clip_hit = clipmap.map(|cm| {
        let end_et = origin_et + dir * max_dist;
        cm.box_trace(
            origin_et,
            end_et,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_ALL,
        )
    });

    let mut best_t = clip_hit
        .filter(|tr| tr.fraction < 1.0)
        .map_or(max_dist, |tr| (tr.fraction * max_dist + 4.0).min(max_dist));
    let mut best_face: Option<(usize, &BspFace)> = None;

    let face_range = bsp
        .worldspawn_model()
        .map(|m| m.face_range)
        .unwrap_or(0..bsp.faces.len());

    for face_idx in face_range {
        let Some(face) = bsp.faces.get(face_idx) else {
            continue;
        };
        if matches!(face.face_type, FaceType::Flare | FaceType::Foliage) {
            continue;
        }
        let Ok(shader_idx) = usize::try_from(face.shader_num) else {
            continue;
        };
        if let Some(sh) = bsp.shaders.get(shader_idx)
            && (sh.surface_flags & SURF_NODRAW) != 0
        {
            continue;
        }

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                if verts.is_empty() || indices.len() < 3 {
                    continue;
                }
                // Bounding-box pre-reject for triangle soups (#218): most worldspawn meshes
                // are nowhere near the centre ray.
                if face.face_type == FaceType::Mesh {
                    let (mins, maxs) = verts.iter().fold(
                        (
                            glam::Vec3::splat(f32::INFINITY),
                            glam::Vec3::splat(f32::NEG_INFINITY),
                        ),
                        |(lo, hi), v| (lo.min(v.position), hi.max(v.position)),
                    );
                    if !ray_hits_aabb(origin_et, dir, mins - 1.0, maxs + 1.0, best_t) {
                        continue;
                    }
                }
                // Fast O(1) ray-plane distance pre-reject for planar faces.
                if face.face_type == FaceType::Planar {
                    let n = if face.lightmap_vecs[2].length_squared() > 1e-6 {
                        face.lightmap_vecs[2]
                    } else {
                        verts[0].normal
                    };
                    let denom = n.dot(dir);
                    if denom.abs() > 1e-6 {
                        let t_plane = (verts[0].position - origin_et).dot(n) / denom;
                        if t_plane <= 0.001 || t_plane >= best_t {
                            continue;
                        }
                    }
                }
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
                    if let Some(t) = ray_triangle_intersect(
                        origin_et,
                        dir,
                        v0.position,
                        v1.position,
                        v2.position,
                    ) && t < best_t
                    {
                        best_t = t;
                        best_face = Some((face_idx, face));
                    }
                }
            }
            FaceType::Patch => {
                let Some(verts) = bsp.face_vertices(face) else {
                    continue;
                };
                if verts.is_empty() {
                    continue;
                }
                // Quick bounding-sphere reject before tessellating the patch at coarse LOD.
                let mut mins = glam::Vec3::splat(f32::INFINITY);
                let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
                for v in verts {
                    mins = mins.min(v.position);
                    maxs = maxs.max(v.position);
                }
                let center = (mins + maxs) * 0.5;
                let radius = (maxs - center).length();
                let to_center = center - origin_et;
                let proj = to_center.dot(dir);
                if proj + radius < 0.0 || proj - radius > best_t {
                    continue;
                }
                let perp_sq = to_center.length_squared() - proj * proj;
                if perp_sq > radius * radius {
                    continue;
                }
                if let Ok(patch) = bsp.tessellate_face(face_idx, 2) {
                    for tri in patch.indices.as_chunks::<3>().0 {
                        let (Some(v0), Some(v1), Some(v2)) = (
                            patch.vertices.get(tri[0] as usize),
                            patch.vertices.get(tri[1] as usize),
                            patch.vertices.get(tri[2] as usize),
                        ) else {
                            continue;
                        };
                        if let Some(t) = ray_triangle_intersect(
                            origin_et,
                            dir,
                            v0.position,
                            v1.position,
                            v2.position,
                        ) && t < best_t
                        {
                            best_t = t;
                            best_face = Some((face_idx, face));
                        }
                    }
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }

    if let Some((_, face)) = best_face {
        let bsp_shader = usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx));
        let face_type = Some(match face.face_type {
            FaceType::Planar => "Planar",
            FaceType::Patch => "Patch",
            FaceType::Mesh => "Mesh",
            FaceType::Foliage => "Foliage",
            FaceType::Flare => "Flare",
        });
        let (surface_flags, contents) = match (clip_hit.filter(|tr| tr.fraction < 1.0), bsp_shader)
        {
            (Some(tr), _) if (tr.fraction * max_dist - best_t).abs() < 8.0 => {
                (tr.surface_flags, tr.contents)
            }
            (_, Some(sh)) => (sh.surface_flags as u32, sh.content_flags as u32),
            _ => (0, 0),
        };
        return CrosshairShaderInfo {
            shader_name: bsp_shader.map(|s| s.name.clone()),
            distance: best_t,
            surface_flags,
            contents,
            face_type,
            lightmap_num: (face.lightmap_num >= 0).then_some(face.lightmap_num),
            cluster,
        };
    }

    if let Some(tr) = clip_hit.filter(|tr| tr.fraction < 1.0) {
        return CrosshairShaderInfo {
            shader_name: Some("(clip brush)".to_owned()),
            distance: tr.fraction * max_dist,
            surface_flags: tr.surface_flags,
            contents: tr.contents,
            face_type: Some("Brush"),
            lightmap_num: None,
            cluster,
        };
    }

    CrosshairShaderInfo {
        cluster,
        ..Default::default()
    }
}

/// Updates [`CrosshairShaderInfo`] along the main camera's center ray while Dev Tools'
/// Shader Overlay (`devtools.show_shader_names`) is active (#124).
pub fn update_crosshair_shader_system(
    devtools: Option<Res<crate::ui::DevToolsState>>,
    loaded_map: Res<LoadedMapAssets>,
    collision: Option<Res<super::fog::MapCollision>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut info: ResMut<CrosshairShaderInfo>,
    mut last_ray: Local<Option<(glam::Vec3, glam::Vec3, usize, usize)>>,
) {
    let enabled = devtools.as_ref().is_some_and(|d| d.show_shader_names);
    if !enabled {
        *last_ray = None;
        if info.shader_name.is_some() {
            *info = CrosshairShaderInfo::default();
        }
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        *last_ray = None;
        info.set_if_neq(CrosshairShaderInfo::default());
        return;
    };
    let Some(cam_tf) = camera_query.iter().next() else {
        return;
    };
    let origin_et = bevy_to_et_pos(cam_tf.translation());
    let forward_et = bevy_to_et_normal(*cam_tf.forward());
    let clipmap = collision.as_ref().and_then(|c| c.clip.as_deref());
    // The world is static: a still camera re-reads the same face, so skip the re-trace (#218).
    let ray = (
        origin_et,
        forward_et,
        std::ptr::from_ref(bsp) as usize,
        clipmap.map_or(0, |c| std::ptr::from_ref(c) as usize),
    );
    if *last_ray == Some(ray) {
        return;
    }
    *last_ray = Some(ray);
    info.set_if_neq(raycast_bsp_shader(
        bsp, clipmap, origin_et, forward_et, 8192.0,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH, LUMP_COUNT,
        LumpKind,
    };

    #[test]
    fn deformed_surface_autosprite_faces_camera_and_wave_moves_vertices() {
        let quad = [
            glam::Vec3::new(0.0, -16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, -16.0),
            glam::Vec3::new(0.0, -16.0, -16.0),
        ];
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::AutoSprite],
            et_positions: quad.to_vec(),
            et_normals: vec![glam::Vec3::X; 4],
            uvs: AUTOSPRITE_QUAD_UVS.to_vec(),
            quads: vec![0],
        };

        // Camera at the origin looking down ET +Y (Bevy -Z), so the sprite must turn to face it.
        let cam = GlobalTransform::from(Transform::IDENTITY);
        let view = EtViewAxes::from_bevy(&cam);
        assert!((view.forward - glam::Vec3::Y).length() < 1e-5);
        let (positions, normals) = surface.evaluate(0.0, Some(view));
        let p: Vec<Vec3> = positions.iter().map(|a| Vec3::from_array(*a)).collect();
        let n = (p[1] - p[0]).cross(p[3] - p[0]).normalize();
        // Bevy camera forward is -Z: the stamp must be perpendicular to it.
        assert!(n.cross(Vec3::NEG_Z).length() < 1e-4, "sprite normal {n:?}");
        let normals = normals.expect("autosprite rewrites normals");
        for normal in normals {
            assert!((Vec3::from_array(normal) - Vec3::Z).length() < 1e-5);
        }
        // Without a camera the geometry is left untouched.
        let (still, none) = surface.evaluate(0.0, None);
        assert!(none.is_none());
        assert_eq!(still[0], et_to_bevy_pos(quad[0]).to_array());

        let waving = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Move {
                offset: glam::Vec3::new(0.0, 0.0, 8.0),
                wave: etgold_shader::WaveForm {
                    func: etgold_shader::WaveFunc::Square,
                    base: 0.0,
                    amplitude: 1.0,
                    phase: 0.0,
                    freq: 1.0,
                },
            }],
            et_positions: vec![glam::Vec3::ZERO],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };
        let (moved, _) = waving.evaluate(0.25, None);
        assert_eq!(moved[0], [0.0, 8.0, 0.0]);
    }

    #[test]
    fn missing_texture_checkerboard_has_expected_size_and_high_contrast() {
        let img = create_missing_texture_image();
        assert_eq!(img.texture_descriptor.size.width, 64);
        assert_eq!(img.texture_descriptor.size.height, 64);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);

        let data = img.data.as_ref().expect("checkerboard pixel buffer");
        assert_eq!(data.len(), 64 * 64 * 4);
        // Top-left cell (0,0) = magenta, adjacent cell (8,0) = charcoal.
        assert_eq!(&data[0..4], &[255, 0, 220, 255]);
        let adj = 8 * 4;
        assert_eq!(&data[adj..adj + 4], &[30, 30, 36, 255]);
    }

    /// Minimal valid IBSP v47 with 1 planar face and 1 3x3 patch face using `shader`, one
    /// lightmap, 2 PVS clusters and (optionally) a worldspawn model referencing both faces.
    fn synthetic_bsp_bytes(shader: &str, with_world_model: bool) -> Vec<u8> {
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

        // Lump 0: Entities
        lumps[LumpKind::Entities.index()] =
            b"{\"classname\" \"worldspawn\"}{\"classname\" \"info_player_deathmatch\" \"origin\" \"0 0 32\" \"angle\" \"90\"}\0"
                .to_vec();

        // Lump 1: Shaders (1 concrete surface)
        let mut shaders = vec![0_u8; 72];
        let name = shader.as_bytes();
        shaders[..name.len()].copy_from_slice(name);
        lumps[LumpKind::Shaders.index()] = shaders;

        // Lump 10: DrawVerts (3 planar + 9 patch = 12 verts)
        let mut verts = Vec::new();
        let push_v = |buf: &mut Vec<u8>, p: [f32; 3], uv: [f32; 2]| {
            for f in p {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            for f in [0.0_f32, 0.0, 1.0] {
                buf.extend_from_slice(&f.to_le_bytes());
            }
            buf.extend_from_slice(&[255, 255, 255, 255]);
        };
        push_v(&mut verts, [0.0, 0.0, 0.0], [0.0, 0.0]);
        push_v(&mut verts, [64.0, 0.0, 0.0], [1.0, 0.0]);
        push_v(&mut verts, [0.0, 64.0, 0.0], [0.0, 1.0]);
        for r in 0..3 {
            for c in 0..3 {
                push_v(
                    &mut verts,
                    [
                        c as f32 * 32.0,
                        r as f32 * 32.0,
                        if c == 1 { 8.0 } else { 0.0 },
                    ],
                    [c as f32 * 0.5, r as f32 * 0.5],
                );
            }
        }
        lumps[LumpKind::DrawVerts.index()] = verts;

        // Lump 11: DrawIndexes (CW in Z-up: 0, 2, 1 so normal-check flips to CCW 0, 1, 2)
        let mut idxs = Vec::new();
        for i in [0_i32, 2, 1] {
            idxs.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::DrawIndexes.index()] = idxs;

        // Lump 13: Faces (face 0 planar, face 1 3x3 patch)
        let mut faces = Vec::new();
        let push_face = |buf: &mut Vec<u8>, spec: [i32; 7]| {
            let [ftype, fv, nv, fi, ni, pw, ph] = spec;
            buf.extend_from_slice(&0_i32.to_le_bytes()); // shader 0
            buf.extend_from_slice(&(-1_i32).to_le_bytes()); // fog
            buf.extend_from_slice(&ftype.to_le_bytes());
            buf.extend_from_slice(&fv.to_le_bytes());
            buf.extend_from_slice(&nv.to_le_bytes());
            buf.extend_from_slice(&fi.to_le_bytes());
            buf.extend_from_slice(&ni.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes()); // lightmap 0
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&0_i32.to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_WIDTH as i32).to_le_bytes());
            buf.extend_from_slice(&(LIGHTMAP_HEIGHT as i32).to_le_bytes());
            for _ in 0..12 {
                buf.extend_from_slice(&0.0_f32.to_le_bytes());
            }
            buf.extend_from_slice(&pw.to_le_bytes());
            buf.extend_from_slice(&ph.to_le_bytes());
        };
        push_face(&mut faces, [1, 0, 3, 0, 3, 0, 0]);
        push_face(&mut faces, [2, 3, 9, 0, 0, 3, 3]);
        lumps[LumpKind::Faces.index()] = faces;

        // Lump 14: 1 Lightmap
        lumps[LumpKind::Lightmaps.index()] = vec![200_u8; LIGHTMAP_BYTES];

        // Lump 16: VisData (2 clusters: cluster 0 sees {0}; cluster 1 sees {0, 1})
        let mut vis = Vec::new();
        vis.extend_from_slice(&2_i32.to_le_bytes());
        vis.extend_from_slice(&1_i32.to_le_bytes());
        vis.push(0b0000_0001);
        vis.push(0b0000_0011);
        lumps[LumpKind::VisData.index()] = vis;

        // Lump 7: worldspawn model `*0` covering both faces.
        if with_world_model {
            let mut model = Vec::new();
            for f in [-64.0_f32, -64.0, -64.0, 128.0, 128.0, 64.0] {
                model.extend_from_slice(&f.to_le_bytes());
            }
            for i in [0_i32, 2, 0, 0] {
                model.extend_from_slice(&i.to_le_bytes());
            }
            lumps[LumpKind::Models.index()] = model;
        }

        // Assemble binary IBSP v47
        let mut raw = Vec::new();
        raw.extend_from_slice(&BSP_MAGIC);
        raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = raw.len();
        raw.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let off = raw.len() as i32;
            let len = payload.len() as i32;
            let e = dir_start + kind.index() * 8;
            raw[e..e + 4].copy_from_slice(&off.to_le_bytes());
            raw[e + 4..e + 8].copy_from_slice(&len.to_le_bytes());
            raw.extend_from_slice(payload);
        }

        raw
    }

    #[test]
    fn batch_builder_converts_planar_and_patch_faces_with_all_attributes() {
        // Construct minimal valid IBSP v47 with 1 planar face, 1 3x3 patch face, and 2 PVS clusters.
        let raw = synthetic_bsp_bytes("textures/test/brick", false);
        let bsp = BspMap::parse(&raw).expect("synthetic BSP parses");

        let mut builder = MeshBatchBuilder {
            keep_uv1: true,
            want_tangents: true,
            ..MeshBatchBuilder::default()
        };
        builder.append_face(&bsp, 0, &bsp.faces[0]);
        builder.append_face(&bsp, 1, &bsp.faces[1]);
        assert_eq!(builder.solid_faces, 2);
        let patch_tangents: Vec<[f32; 4]> = builder.tangents[3..].to_vec();

        let mesh = builder.build_mesh();
        assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
        // Unified `VERTEX_COLORS` layout avoids compiling duplicate shader permutations.
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        // 3 planar verts + adaptive patch: curved along U (7 columns), extruded along V
        // (2 rows) = 14 verts (instead of the fixed 7*7 = 49).
        assert_eq!(mesh.count_vertices(), 17);
        assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
        // Mixed planar + patch batch: patch vertices keep their analytic tangents (#213).
        let Some(VertexAttributeValues::Float32x4(tangents)) =
            mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("tangents");
        };
        assert_eq!(&tangents[3..], patch_tangents.as_slice());
        assert!(tangents[..3].iter().all(|t| t[3] != 0.0));

        // Classic (no normal maps) batches skip TANGENT / MikkTSpace; unlit batches drop UV_1.
        let mut lean = MeshBatchBuilder::default();
        lean.append_face(&bsp, 0, &bsp.faces[0]);
        let lean = lean.build_mesh();
        assert!(lean.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
        assert!(lean.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
        assert!(lean.attribute(Mesh::ATTRIBUTE_COLOR).is_some());

        // Verify PvsCluster visibility queries.
        let c0 = PvsCluster::single(0);
        let c1 = PvsCluster::single(1);
        assert!(c0.is_visible_from(&bsp, 0));
        assert!(!c1.is_visible_from(&bsp, 0));
        assert!(c0.is_visible_from(&bsp, 1));
        assert!(c1.is_visible_from(&bsp, 1));
    }

    #[test]
    fn foliage_expands_one_model_copy_per_patch_width_instance() {
        use etgold_bsp::BspDrawVert;
        let vert = |p: [f32; 3], color: [u8; 4]| BspDrawVert {
            position: glam::Vec3::from_array(p),
            uv0: glam::Vec2::ZERO,
            uv1: glam::Vec2::ZERO,
            normal: glam::Vec3::Z,
            color,
        };
        // Model: one triangle (3 verts, patchHeight = 3); instances follow (patchWidth).
        let model = [
            vert([0.0, 0.0, 0.0], [255; 4]),
            vert([8.0, 0.0, 0.0], [255; 4]),
            vert([0.0, 0.0, 16.0], [255; 4]),
        ];
        let make_face = |instances: usize| {
            let mut verts = model.to_vec();
            for i in 0..instances {
                verts.push(vert(
                    [100.0 * i as f32, 50.0, 10.0],
                    [10 * i as u8, 0, 0, 255],
                ));
            }
            verts
        };

        let mut builder = MeshBatchBuilder {
            foliage_height_scale: Some(2.0),
            ..MeshBatchBuilder::default()
        };
        let widths = [4_usize, 7, 1];
        for &w in &widths {
            builder.append_foliage(&make_face(w), &[0, 1, 2], 3, w);
        }
        // Acceptance (#66): rendered instances == sum of the BSP patchWidth values.
        let expected: usize = widths.iter().sum();
        assert_eq!(builder.foliage_instances, expected);
        assert_eq!(builder.positions.len(), expected * 3);
        assert_eq!(builder.indices.len(), expected * 3);

        // Instance 1 of the first face: translated by its origin, height scaled by r_drawfoliage.
        let top = Vec3::from_array(builder.positions[3 + 2]);
        let expected_top = et_to_bevy_pos(glam::Vec3::new(100.0, 50.0, 10.0 + 32.0));
        assert!((top - expected_top).length() < 1e-4, "{top:?}");
        // Radix thinning factor rides in UV_1.x.
        assert_eq!(builder.uv1s[3][0], foliage_radix(1));
        assert_eq!(foliage_radix(0), 1.0);
        assert_eq!(foliage_radix(3), 1.5625);

        // Malformed surfaces (too few verts) are ignored without panicking.
        builder.append_foliage(&model[..2], &[0, 1, 2], 3, 5);
        assert_eq!(builder.foliage_instances, expected);
    }

    #[test]
    fn vid_restart_reloads_latched_cvars_and_requests_active_map_reload() {
        #[derive(Resource, Default)]
        struct CapturedLoads(Vec<String>);

        fn collect_loads(
            mut reader: MessageReader<LoadMapRequest>,
            mut out: ResMut<CapturedLoads>,
        ) {
            for req in reader.read() {
                out.0.push(req.map_name.clone());
            }
        }

        let mut app = App::new();
        let mut store = CvarStore::default();
        crate::render::image_quality::register_render_cvars(&mut store.0);
        crate::ui::video::register_video_cvars(&mut store.0);
        store.0.set("r_picmip", "2").unwrap();
        store.0.set("r_mapOverBrightBits", "3").unwrap();
        store.0.set("r_overBrightBits", "1").unwrap();
        store.0.set("r_textureAnisotropy", "16").unwrap();

        app.insert_resource(store)
            .init_resource::<RenderCvarState>()
            .init_resource::<RenderSettings>()
            .init_resource::<TextureCache>()
            .init_resource::<Assets<Image>>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<CapturedLoads>()
            .add_message::<VidRestartEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Update, (handle_vid_restart_system, collect_loads).chain());

        // Without a loaded map, vid_restart still applies latched cvars and emits no map reload.
        // `vid_restart` applies the latched values before the renderer restarts.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .apply_latched();
        app.world_mut().write_message(VidRestartEvent);
        app.update();

        assert_eq!(app.world().resource::<RenderCvarState>().texture.picmip, 2);
        assert_eq!(
            app.world().resource::<RenderCvarState>().texture.anisotropy,
            16
        );
        assert_eq!(app.world().resource::<TextureCache>().quality().picmip, 2);
        assert_eq!(
            app.world().resource::<TextureCache>().quality().anisotropy,
            16
        );
        // 3 - 1 = 2 bits -> DEFAULT_LIGHTMAP_OVERBRIGHT (4.0).
        assert!(
            (app.world().resource::<RenderSettings>().lightmap_overbright
                - super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
                .abs()
                < 1e-4
        );
        assert!(app.world().resource::<CapturedLoads>().0.is_empty());

        // With an active map loaded, vid_restart updates overbright and triggers LoadMapRequest.
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".to_owned());
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_overBrightBits", "0")
            .unwrap();
        // `vid_restart` applies the latched values before the renderer restarts.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .apply_latched();
        app.world_mut().write_message(VidRestartEvent);
        app.update();

        // 3 - 0 = 3 bits -> 2 * DEFAULT_LIGHTMAP_OVERBRIGHT (8.0).
        assert!(
            (app.world().resource::<RenderSettings>().lightmap_overbright
                - 2.0 * super::super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT)
                .abs()
                < 1e-4
        );
        assert_eq!(
            app.world().resource::<CapturedLoads>().0,
            vec!["goldrush".to_owned()]
        );
    }

    #[test]
    fn resolve_pvs_cluster_freezes_cluster_while_r_lockpvs_is_enabled() {
        use etgold_bsp::{
            BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry,
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }],
            leaves: vec![
                BspLeaf {
                    cluster: 0,
                    area: 0,
                    mins: [0, -128, -128],
                    maxs: [128, 128, 128],
                    first_leaf_face: 0,
                    num_leaf_faces: 0,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 0,
                },
                BspLeaf {
                    cluster: 1,
                    area: 0,
                    mins: [-128, -128, -128],
                    maxs: [0, 128, 128],
                    first_leaf_face: 0,
                    num_leaf_faces: 0,
                    first_leaf_brush: 0,
                    num_leaf_brushes: 0,
                },
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        };

        let mut locked = None;
        // Unlocked: +X is cluster 0, -X is cluster 1.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), false, &mut locked),
            0
        );
        assert_eq!(locked, None);
        // Lock at cluster 0, then move camera into cluster 1 -> stays frozen at cluster 0.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(32.0, 0.0, 0.0), true, &mut locked),
            0
        );
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), true, &mut locked),
            0
        );
        assert_eq!(locked, Some(0));
        // Unlock -> immediately resolves cluster 1 again.
        assert_eq!(
            resolve_pvs_cluster(&bsp, glam::Vec3::new(-32.0, 0.0, 0.0), false, &mut locked),
            1
        );
        assert_eq!(locked, None);
    }

    #[test]
    fn ray_aabb_pre_reject_matches_slab_geometry() {
        let (lo, hi) = (glam::Vec3::splat(-1.0), glam::Vec3::splat(1.0));
        let o = glam::Vec3::new(-10.0, 0.0, 0.0);
        assert!(ray_hits_aabb(o, glam::Vec3::X, lo, hi, 100.0));
        // Too short, behind, or parallel outside the slab.
        assert!(!ray_hits_aabb(o, glam::Vec3::X, lo, hi, 5.0));
        assert!(!ray_hits_aabb(o, glam::Vec3::NEG_X, lo, hi, 100.0));
        assert!(!ray_hits_aabb(
            glam::Vec3::new(-10.0, 5.0, 0.0),
            glam::Vec3::X,
            lo,
            hi,
            100.0
        ));
        // Origin inside the box always passes.
        assert!(ray_hits_aabb(glam::Vec3::ZERO, glam::Vec3::Y, lo, hi, 0.5));
    }

    #[test]
    fn raycast_bsp_shader_returns_hit_face_shader_name_and_distance() {
        use etgold_bsp::{
            BspDrawVert, BspHeader, BspModel, BspShader, BspVisData, LightGrid, LumpDirEntry,
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/oasis/sand_wall".to_owned(),
                surface_flags: 0,
                content_flags: 1,
            }],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: vec![BspModel {
                mins: glam::Vec3::splat(-128.0),
                maxs: glam::Vec3::splat(128.0),
                first_face: 0,
                num_faces: 1,
                first_brush: 0,
                num_brushes: 0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: vec![
                BspDrawVert {
                    position: glam::Vec3::new(100.0, -32.0, -32.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(100.0, 32.0, -32.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
                BspDrawVert {
                    position: glam::Vec3::new(100.0, 0.0, 64.0),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_X,
                    color: [255; 4],
                },
            ],
            draw_indexes: vec![0, 1, 2],
            fogs: Vec::new(),
            faces: vec![BspFace {
                shader_num: 0,
                fog_num: -1,
                face_type: FaceType::Planar,
                first_vert: 0,
                num_verts: 3,
                first_index: 0,
                num_indexes: 3,
                lightmap_num: 2,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 128,
                lightmap_height: 128,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::ZERO, glam::Vec3::ZERO, glam::Vec3::NEG_X],
                patch_width: 0,
                patch_height: 0,
            }],
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        };

        let hit = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::X, 1024.0);
        assert_eq!(hit.shader_name.as_deref(), Some("textures/oasis/sand_wall"));
        assert!((hit.distance - 100.0).abs() < 1e-3);
        assert_eq!(hit.face_type, Some("Planar"));
        assert_eq!(hit.lightmap_num, Some(2));

        let miss = raycast_bsp_shader(&bsp, None, glam::Vec3::ZERO, glam::Vec3::NEG_X, 1024.0);
        assert!(miss.shader_name.is_none());
    }

    #[test]
    fn compact_indices_switches_to_u32_only_past_u16_range() {
        assert!(matches!(
            compact_indices(vec![0, 1, 65_535], 65_536),
            Indices::U16(v) if v == vec![0, 1, 65_535]
        ));
        assert!(matches!(
            compact_indices(vec![0, 1, 65_536], 65_537),
            Indices::U32(_)
        ));
    }

    #[test]
    fn atlas_tile_remaps_lightmap_uvs_and_tcgen_lightmap_shaders_opt_out() {
        let tile = LightmapTile {
            page: 0,
            uv_rect: Rect::new(0.5, 0.25, 0.625, 0.5),
            inset: Vec2::ZERO,
        };
        let builder = MeshBatchBuilder {
            uv1_tile: Some(tile),
            ..MeshBatchBuilder::default()
        };
        assert_eq!(
            builder.lightmap_uv(glam::Vec2::new(0.5, 1.0)),
            [0.5625, 0.5]
        );
        let lib = ShaderLibrary::default();
        let plain = lib.get_or_default("textures/test/brick");
        assert!(!shader_has_lightmap_tcgen_texture(&plain));
        let mut detail = plain.clone();
        detail.stages.push(ShaderStage {
            map: Some(MapSource::Map("textures/test/detail".to_owned())),
            tc_gen: TcGen::Lightmap,
            ..ShaderStage::default()
        });
        assert!(shader_has_lightmap_tcgen_texture(&detail));
        assert!(shader_reads_lightmap_uv(&detail));
    }

    #[test]
    fn deformed_batches_get_padded_bounds_instead_of_no_frustum_culling() {
        let wave = etgold_shader::WaveForm {
            func: etgold_shader::WaveFunc::Sin,
            base: 2.0,
            amplitude: 6.0,
            phase: 0.0,
            freq: 1.0,
        };
        let deforms = vec![DeformVertexes::Wave { div: 64.0, wave }];
        let mut builder = MeshBatchBuilder {
            deform: Some(DeformCapture::default()),
            ..MeshBatchBuilder::default()
        };
        for p in [[0.0, 0.0, 0.0], [32.0, 0.0, 0.0], [0.0, 0.0, 32.0]] {
            let et = glam::Vec3::from_array(p);
            builder.positions.push(et_to_bevy_pos(et).to_array());
            builder.capture_deform_vertex(et, glam::Vec3::Z, glam::Vec2::ZERO);
        }
        let aabb = builder
            .deform_aabb(&deforms)
            .expect("deformed batch has bounds");
        let surface = Q3DeformedSurface::from_capture(
            deforms.clone(),
            builder.deform.clone().expect("capture"),
        );
        // Every evaluated position over a full period stays inside the padded bounds.
        for step in 0..64 {
            let (positions, _) = surface.evaluate(step as f32 / 64.0, None);
            let (min, max) = (Vec3::from(aabb.min()), Vec3::from(aabb.max()));
            for p in positions {
                let p = Vec3::from_array(p);
                assert!(
                    p.cmpge(min).all() && p.cmple(max).all(),
                    "{p:?} outside {aabb:?}"
                );
            }
        }
        // Static batches carry no deform bounds (Bevy computes their Aabb).
        assert!(MeshBatchBuilder::default().deform_aabb(&deforms).is_none());
    }

    fn mesh_face_map(verts: Vec<etgold_bsp::BspDrawVert>, indexes: Vec<i32>) -> (BspMap, BspFace) {
        let mut bsp = two_cluster_map();
        let face = BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Mesh,
            first_vert: 0,
            num_verts: verts.len() as i32,
            first_index: 0,
            num_indexes: indexes.len() as i32,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO; 3],
            patch_width: 0,
            patch_height: 0,
        };
        bsp.draw_verts = verts;
        bsp.draw_indexes = indexes;
        bsp.faces = vec![face];
        (bsp, face)
    }

    fn quad_verts(origins: &[glam::Vec3]) -> Vec<etgold_bsp::BspDrawVert> {
        origins
            .iter()
            .flat_map(|o| {
                [
                    [-8.0, 0.0, -8.0],
                    [8.0, 0.0, -8.0],
                    [8.0, 0.0, 8.0],
                    [-8.0, 0.0, 8.0],
                ]
                .map(|c| etgold_bsp::BspDrawVert {
                    position: *o + glam::Vec3::from_array(c),
                    uv0: glam::Vec2::new(0.3, 0.7),
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_Y,
                    color: [255; 4],
                })
            })
            .collect()
    }

    #[test]
    fn multi_quad_autosprite_mesh_faces_capture_every_quad() {
        let origins = [
            glam::Vec3::new(0.0, 0.0, 0.0),
            glam::Vec3::new(64.0, 0.0, 0.0),
            glam::Vec3::new(0.0, 64.0, 32.0),
        ];
        let indexes: Vec<i32> = (0..3)
            .flat_map(|q| [0, 1, 2, 0, 2, 3].map(|i| q * 4 + i))
            .collect();
        let (bsp, face) = mesh_face_map(quad_verts(&origins), indexes.clone());
        let mut sprite = MeshBatchBuilder::for_shader(
            &ShaderDef {
                deform_vertexes: vec![DeformVertexes::AutoSprite],
                ..ShaderLibrary::default_for_texture("textures/test/flare")
            },
            false,
            1.0,
        );
        sprite.append_face(&bsp, 0, &face);
        let capture = sprite.deform.clone().expect("autosprite capture");
        assert_eq!(capture.quads, vec![0, 4, 8]);
        // Every quad is rebuilt as an `RB_AddQuadStamp` stamp with square UVs.
        assert_eq!(sprite.indices.len(), 18);
        assert_eq!(sprite.uv0s[4], AUTOSPRITE_QUAD_UVS[0].to_array());
        assert_eq!(sprite.uv0s[11], AUTOSPRITE_QUAD_UVS[3].to_array());

        // Each quad faces the camera around its own centroid.
        let surface = Q3DeformedSurface::from_capture(vec![DeformVertexes::AutoSprite], capture);
        let view = EtViewAxes {
            forward: glam::Vec3::X,
            left: glam::Vec3::Y,
            up: glam::Vec3::Z,
        };
        let (positions, normals) = surface.evaluate(0.0, Some(view));
        for (q, origin) in origins.iter().enumerate() {
            let quad: Vec<glam::Vec3> = positions[q * 4..q * 4 + 4]
                .iter()
                .map(|p| bevy_to_et_pos(Vec3::from_array(*p)))
                .collect();
            let mid = quad.iter().copied().sum::<glam::Vec3>() * 0.25;
            assert!((mid - *origin).length() < 1e-3, "quad {q} centroid {mid}");
            for corner in &quad {
                assert!(
                    (corner.x - origin.x).abs() < 1e-3,
                    "quad {q} not camera facing"
                );
            }
        }
        assert_eq!(normals.expect("sprite normals").len(), 12);

        // autosprite2 keeps the face triangles but still captures all quads.
        let mut sprite2 = MeshBatchBuilder::for_shader(
            &ShaderDef {
                deform_vertexes: vec![DeformVertexes::AutoSprite2],
                ..ShaderLibrary::default_for_texture("textures/test/beam")
            },
            false,
            1.0,
        );
        sprite2.append_face(&bsp, 0, &face);
        assert_eq!(sprite2.deform.expect("capture").quads, vec![0, 4, 8]);
        assert_eq!(sprite2.indices.len(), indexes.len());
    }

    #[test]
    fn deform_text_faces_are_not_drawn() {
        let (bsp, face) = mesh_face_map(quad_verts(&[glam::Vec3::ZERO]), vec![0, 1, 2, 0, 2, 3]);
        let mut builder = MeshBatchBuilder::for_shader(
            &ShaderDef {
                deform_vertexes: vec![DeformVertexes::Text(0)],
                ..ShaderLibrary::default_for_texture("textures/test/scoreboard")
            },
            false,
            1.0,
        );
        builder.append_face(&bsp, 0, &face);
        assert!(builder.is_empty());
    }

    #[test]
    fn normal_deform_surfaces_rewrite_normals_every_frame() {
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Normal {
                amplitude: 0.4,
                frequency: 3.0,
            }],
            et_positions: vec![glam::Vec3::new(12.5, 3.25, 40.0); 2],
            et_normals: vec![glam::Vec3::Z; 2],
            uvs: vec![glam::Vec2::ZERO; 2],
            quads: Vec::new(),
        };
        let mut builder = MeshBatchBuilder::for_shader(
            &ShaderDef {
                deform_vertexes: surface.deforms.clone(),
                ..ShaderLibrary::default_for_texture("textures/test/rippled")
            },
            false,
            1.0,
        );
        assert!(builder.deform.is_some(), "normal deforms are captured");
        builder.positions.clear();
        let (positions, normals) = surface.evaluate(0.5, None);
        assert_eq!(
            positions[0],
            et_to_bevy_pos(surface.et_positions[0]).to_array()
        );
        let normals = normals.expect("normal deform writes normals");
        let n = Vec3::from_array(normals[0]);
        assert!((n.length() - 1.0).abs() < 1e-4);
        assert!(n.dot(Vec3::Y) < 0.9999, "normal perturbed: {n}");
    }

    #[test]
    fn model_deforms_wave_shared_meshes_and_follow_external_reposing() {
        let wave = etgold_shader::WaveForm {
            func: etgold_shader::WaveFunc::Sin,
            base: 0.0,
            amplitude: 0.0,
            phase: 0.0,
            freq: 0.0,
        };
        // Static `wave` deforms do not animate the mesh: nothing to register.
        assert!(
            Q3DeformedSurface::for_model(
                &[DeformVertexes::AutoSprite],
                &[glam::Vec3::ZERO],
                &[],
                &[]
            )
            .is_none()
        );
        let deforms = [DeformVertexes::Move {
            offset: glam::Vec3::new(0.0, 0.0, 4.0),
            wave: etgold_shader::WaveForm { base: 1.0, ..wave },
        }];
        let rest = [glam::Vec3::new(1.0, 2.0, 3.0)];
        let surface =
            Q3DeformedSurface::for_model(&deforms, &rest, &[glam::Vec3::Z], &[glam::Vec2::ZERO])
                .expect("move deform animates");

        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<crate::render::material::Q3MaterialAnimations>()
            .add_systems(Update, update_q3_deforms_system);
        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![et_to_bevy_pos(rest[0]).to_array()],
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]]);
        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        app.world_mut()
            .resource_mut::<crate::render::material::Q3MaterialAnimations>()
            .register_model_deform(&handle, surface);
        let mesh_entity = app.world_mut().spawn(Mesh3d(handle.clone())).id();
        let position = |app: &App| -> glam::Vec3 {
            match app
                .world()
                .resource::<Assets<Mesh>>()
                .get(&handle)
                .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
            {
                Some(VertexAttributeValues::Float32x3(p)) => bevy_to_et_pos(Vec3::from_array(p[0])),
                _ => panic!("positions"),
            }
        };
        // No entity carries `Q3DeformedSurface`: the registry drives the model mesh and tags
        // `HasModelDeform` on the spawned `Mesh3d` entity automatically.
        app.update();
        assert!(app.world().get::<HasModelDeform>(mesh_entity).is_some());
        assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);
        app.update();
        assert!((position(&app) - glam::Vec3::new(1.0, 2.0, 7.0)).length() < 1e-4);

        // Another system re-poses the mesh (vertex animation): the deform composes with it.
        if let Some(mut mesh) = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .get_mut(&handle)
        {
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_POSITION,
                vec![et_to_bevy_pos(glam::Vec3::new(-5.0, 0.0, 0.0)).to_array()],
            );
        }
        app.update();
        assert!((position(&app) - glam::Vec3::new(-5.0, 0.0, 4.0)).length() < 1e-4);

        // Dropping the mesh prunes the registry entry.
        app.world_mut()
            .resource_mut::<Assets<Mesh>>()
            .remove(&handle);
        app.update();
        assert!(
            app.world()
                .resource::<crate::render::material::Q3MaterialAnimations>()
                .model_deforms
                .is_empty()
        );
    }

    #[test]
    fn deform_system_skips_mesh_upload_for_culled_batches() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, update_q3_deforms_system);
        let rest = [0.0_f32, 0.0, 0.0];
        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![rest]);
        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Move {
                offset: glam::Vec3::new(0.0, 0.0, 8.0),
                wave: etgold_shader::WaveForm {
                    func: etgold_shader::WaveFunc::Sin,
                    base: 1.0,
                    amplitude: 0.0,
                    phase: 0.0,
                    freq: 1.0,
                },
            }],
            et_positions: vec![glam::Vec3::ZERO],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };
        let entity = app
            .world_mut()
            .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::HIDDEN))
            .id();
        let position = |app: &App| -> [f32; 3] {
            let meshes = app.world().resource::<Assets<Mesh>>();
            match meshes
                .get(&handle)
                .and_then(|m| m.attribute(Mesh::ATTRIBUTE_POSITION))
            {
                Some(VertexAttributeValues::Float32x3(p)) => p[0],
                _ => panic!("positions"),
            }
        };
        let ticks_before = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        app.update();
        // Off-screen (culled) deformed batch: no CPU deform and no `Assets<Mesh>` mutation.
        assert_eq!(position(&app), rest);
        let ticks_after = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        assert_eq!(ticks_before, ticks_after);

        app.world_mut()
            .entity_mut(entity)
            .insert(ViewVisibility::VISIBLE);
        app.update();
        assert_eq!(position(&app), [0.0, 8.0, 0.0]);
    }

    /// Two-cluster map split at `x = 0`: `+X` = cluster 0 (sees only itself), `-X` = cluster 1
    /// (sees both).
    fn two_cluster_map() -> BspMap {
        use etgold_bsp::{
            BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LightGrid, LumpDirEntry,
        };
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }],
            leaves: vec![
                leaf(0, [0, -128, -128], [128, 128, 128]),
                leaf(1, [-128, -128, -128], [0, 128, 128]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData {
                num_vecs: 2,
                vec_size: 1,
                vecs: vec![0b01, 0b11],
            },
        }
    }

    #[test]
    fn pvs_system_culls_per_view_without_minus_one_poisoning() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<RenderSettings>()
            .init_resource::<SkyRenderState>()
            .add_systems(Update, pvs_visibility_system);
        {
            let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
            loaded.bsp = Some(Arc::new(two_cluster_map()));
            // Sky only in cluster 1, which cluster 0 cannot see.
            loaded.sky_clusters = vec![1];
        }
        // Main camera inside cluster 0 (ET +X).
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(32.0, 0.0, 0.0))),
        ));
        let spawn = |app: &mut App, clusters: Vec<i32>, layers_only: bool| -> Entity {
            let mut e = app.world_mut().spawn((
                PvsCluster::from_clusters(clusters),
                Visibility::Inherited,
                all_scene_layers(),
            ));
            if layers_only {
                e.insert(PvsCullByLayers);
            }
            e.id()
        };
        let far = spawn(&mut app, vec![1], false);
        let near = spawn(&mut app, vec![0], false);
        // Unclustered batch (kept apart from clustered ones): visible from everywhere.
        let unclustered = spawn(&mut app, Vec::new(), false);
        let far_light = spawn(&mut app, vec![1], true);
        // Merged sun shadow casters (#213) are never camera-PVS-culled so exterior bunker roofs
        // and walls outside the viewer's PVS still block directional sunlight.
        let sun_caster = |app: &mut App, clusters: Vec<i32>| -> Entity {
            app.world_mut()
                .spawn((
                    PvsCluster::from_clusters(clusters),
                    Visibility::Inherited,
                    sun_shadow_caster_layers(true),
                    SunShadowCasterBatch,
                ))
                .id()
        };
        let near_caster = sun_caster(&mut app, vec![0]);
        let far_caster = sun_caster(&mut app, vec![1]);
        app.update();

        let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).expect("vis");
        let layers = |app: &App, e: Entity| app.world().get::<RenderLayers>(e).expect("l").clone();
        assert_eq!(vis(&app, far), Visibility::Hidden);
        assert_eq!(vis(&app, near), Visibility::Inherited);
        assert_eq!(vis(&app, unclustered), Visibility::Inherited);
        assert_eq!(layers(&app, near), RenderLayers::layer(0));
        // Layer-culled entities keep their externally owned `Visibility`.
        assert_eq!(vis(&app, far_light), Visibility::Inherited);
        assert_eq!(layers(&app, far_light), RenderLayers::none());
        assert!(app.world().resource::<SkyRenderState>().sky_pvs_culled);
        assert_eq!(
            layers(&app, near_caster),
            RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
        );
        assert_eq!(
            layers(&app, far_caster),
            RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
        );
        assert_eq!(vis(&app, far_caster), Visibility::Inherited);

        // A multiview PIP camera in cluster 1 sees `far` through its own layer only; the main
        // view keeps culling it.
        app.world_mut().spawn((
            crate::render::multiview::MultiviewCamera { pid: 3 },
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(-32.0, 0.0, 0.0))),
        ));
        app.update();
        assert_eq!(vis(&app, far), Visibility::Inherited);
        assert_eq!(
            layers(&app, far),
            RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
        );
        assert_eq!(
            layers(&app, near),
            RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER])
        );
        assert_eq!(
            layers(&app, far_light),
            RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
        );
        // Sun casters remain active on the caster layer regardless of camera PVS.
        assert_eq!(
            layers(&app, far_caster),
            RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
        );
        assert_eq!(vis(&app, far_caster), Visibility::Inherited);
        assert_eq!(
            layers(&app, near_caster),
            RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)
        );

        // In-place cluster edits (pooled decals) are re-checked without a view change.
        app.world_mut()
            .get_mut::<PvsCluster>(near)
            .expect("pvs")
            .clusters = vec![1];
        app.update();
        assert_eq!(
            layers(&app, near),
            RenderLayers::layer(MULTIVIEW_SCENE_LAYER)
        );

        // Shadow-casting entities carrying `SUN_SHADOW_CASTER_LAYER` (e.g. budgeted map
        // PointLights) keep layer 27 while any scene view sees them (#369).
        let shadowed_light = app
            .world_mut()
            .spawn((
                PvsCluster::single(0),
                Visibility::Inherited,
                RenderLayers::from_layers(&[0, SUN_SHADOW_CASTER_LAYER]),
                PvsCullByLayers,
            ))
            .id();
        app.update();
        assert_eq!(
            layers(&app, shadowed_light),
            RenderLayers::from_layers(&[0, MULTIVIEW_SCENE_LAYER, SUN_SHADOW_CASTER_LAYER])
        );
    }

    #[test]
    fn static_brush_classes_and_placed_bounds() {
        assert!(is_static_brush_class("func_explosive"));
        assert!(is_static_brush_class("FUNC_STATIC"));
        assert!(!is_static_brush_class("script_mover"));
        assert!(!is_static_brush_class("func_door"));
        let origin = et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0));
        let transform = Transform::from_translation(origin);
        let half = glam::Vec3::splat(8.0);
        let (lo, hi) = placed_bounds_et(-half, half, &transform);
        assert!(
            (lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-3,
            "{lo:?}"
        );
        assert!(
            (hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-3,
            "{hi:?}"
        );
    }

    #[test]
    fn inline_submodel_local_view_axes_unrotate_camera_by_entity_rotation() {
        let cam = GlobalTransform::from(Transform::IDENTITY);
        let entity = GlobalTransform::from(Transform::from_rotation(Quat::from_rotation_y(
            std::f32::consts::FRAC_PI_2,
        )));
        let local = EtViewAxes::from_bevy_local(&cam, &entity);
        // Camera looks Bevy -Z; entity is rotated +90 deg around Y, so inv(-90 deg) maps -Z -> +X (ET +X).
        assert!((local.forward - glam::Vec3::X).length() < 1e-4);
    }

    /// Temp VFS whose `etmain/` holds `files` as loose files.
    fn temp_vfs(label: &str, files: &[(&str, Vec<u8>)]) -> Arc<Vfs> {
        let root =
            std::env::temp_dir().join(format!("etgold_bsp_loader_{label}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
        for (path, bytes) in files {
            let full = root.join("etmain").join(path);
            std::fs::create_dir_all(full.parent().expect("parent dir")).expect("mkdir");
            std::fs::write(&full, bytes).expect("write fixture");
        }
        Arc::new(Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS"))
    }

    fn png_bytes(rgba: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_fn(8, 8, |x, y| {
            let shade = u8::try_from((x * 16 + y * 8).min(255)).unwrap_or(255);
            image::Rgba([rgba[0].saturating_add(shade / 4), rgba[1], rgba[2], rgba[3]])
        });
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    #[test]
    fn texture_cache_evicts_unreferenced_textures_of_previous_maps() {
        let vfs = temp_vfs(
            "evict",
            &[
                ("textures/test/a.png", png_bytes([200, 10, 10, 255])),
                ("textures/test/b.png", png_bytes([10, 200, 10, 255])),
                ("textures/test/c.png", png_bytes([10, 10, 200, 255])),
            ],
        );
        let flags = TextureLoadFlags::default();
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();

        // Map 1 uses a, b and c; c stays referenced elsewhere (e.g. a live model material).
        cache.begin_map_generation();
        let (a, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/a", false);
        let (b, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/b", false);
        let (c, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/c", false);

        // Canonical, label-free samplers (#204) and GPU-only pixels.
        let (ia, ib) = (images.get(&a).expect("a"), images.get(&b).expect("b"));
        assert_eq!(
            ia.sampler, ib.sampler,
            "identical textures share one sampler"
        );
        assert!(matches!(&ia.sampler, ImageSampler::Descriptor(d) if d.label.is_none()));
        assert_eq!(ia.asset_usage, RenderAssetUsages::RENDER_WORLD);
        drop((a, b));

        // Map 2 only uses b: a hit, never a second decode.
        cache.begin_map_generation();
        let image_count = images.len();
        let (b2, fresh) = cache.load_diffuse(&vfs, &mut images, "textures/test/b", false);
        assert!(fresh.is_none(), "cache hit");
        assert_eq!(images.len(), image_count, "no duplicate image on a hit");
        assert_eq!(cache.len(), 3);
        assert_eq!(
            cache.evict_unreferenced(),
            1,
            "only map 1's unreferenced texture goes"
        );
        assert!(
            cache
                .cached_diffuse_dims("textures/test/a", false, flags)
                .is_none()
        );
        assert!(
            cache
                .cached_diffuse_dims("textures/test/b", false, flags)
                .is_some()
        );
        assert!(
            cache
                .cached_diffuse_dims("textures/test/c", false, flags)
                .is_some(),
            "textures still referenced elsewhere are kept"
        );

        // Unload: nothing referenced, nothing used by the new generation.
        drop((b2, c));
        cache.begin_map_generation();
        cache.schedule_eviction();
        let mut evicted = None;
        for _ in 0..=TEXTURE_EVICTION_DELAY_FRAMES {
            evicted = evicted.or(cache.tick_eviction());
        }
        assert_eq!(evicted, Some(2));
        assert!(cache.is_empty());
        assert!(!cache.eviction_pending());
    }

    #[test]
    fn missing_textures_and_pbr_overrides_are_negatively_cached() {
        let vfs = temp_vfs(
            "negative",
            &[("textures/test/a.png", png_bytes([90, 90, 90, 255]))],
        );
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        let (missing, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/none", false);
        assert_eq!(Some(&missing), cache.missing_fallback.as_ref());
        assert!(cache.missing_paths.contains("textures/test/none"));
        let (_, rgba) = cache.load_diffuse(&vfs, &mut images, "textures/test/a", false);
        let normal = cache.load_or_generate_normal(
            &vfs,
            &mut images,
            "textures/test/a",
            rgba.as_deref(),
            false,
        );
        assert!(normal.is_some(), "procedural normal generated");
        assert!(cache.missing_paths.contains("textures/test/a_n"));
        // Matte dielectric surfaces skip procedural ORM synthesis (using scalar roughness).
        assert!(!cache.pbr_maps_missing("textures/test/a", 0.7, 0.0, false));
        // Glossy / metallic surfaces still synthesize a procedural ORM map when missing.
        assert!(cache.pbr_maps_missing("textures/test/a", 0.35, 0.85, false));
        let source = cache.decode_pbr_source(&vfs, "textures/test/a");
        let rough = cache.load_or_generate_roughness(
            &vfs,
            &mut images,
            "textures/test/a",
            source.as_ref(),
            0.35,
            0.85,
        );
        assert!(rough.is_some());
        assert!(!cache.pbr_maps_missing("textures/test/a", 0.35, 0.85, false));
        assert!(cache.missing_paths.contains("textures/test/a_r"));
    }

    #[test]
    fn diffuse_alpha_detection_and_fog_only_shadow_skip_work() {
        let vfs = temp_vfs(
            "alpha_and_fog",
            &[
                ("textures/test/opaque.png", png_bytes([120, 120, 120, 255])),
                ("textures/test/cutout.png", png_bytes([120, 120, 120, 128])),
            ],
        );
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        let (_, opaque_alpha) =
            cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/opaque", false);
        let (_, cutout_alpha) =
            cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/cutout", false);
        let (_, missing_alpha) =
            cache.load_diffuse_with_alpha(&vfs, &mut images, "textures/test/absent", false);
        assert!(!opaque_alpha);
        assert!(cutout_alpha);
        assert!(!missing_alpha);

        // Multiscale normals with `want_height = false` must not populate `heights` (#362).
        cache.configure_visual_lab(true, None);
        let src = cache.decode_pbr_source(&vfs, "textures/test/opaque");
        assert!(
            cache
                .load_or_generate_normal(
                    &vfs,
                    &mut images,
                    "textures/test/opaque",
                    src.as_ref(),
                    false,
                )
                .is_some()
        );
        assert!(cache.heights.is_empty());
        // Standalone height generation must populate only `heights`, not `normals`.
        assert!(
            cache
                .load_or_generate_height(&vfs, &mut images, "textures/test/cutout", None)
                .is_some()
        );
        assert!(cache.heights.contains_key("textures/test/cutout"));
        assert!(!cache.normals.contains_key("textures/test/cutout"));

        // Fog-only shaders never cast shadows (#358).
        let mut lib = ShaderLibrary::new();
        lib.add_script(
            "textures/test/fogvol\n{\n\tsurfaceparm fog\n\tfogparms ( 0.5 0.5 0.5 ) 512\n}\n",
        );
        let fog_def = lib.get_or_default("textures/test/fogvol");
        assert!(is_fog_only_shader(&fog_def));
        assert!(should_skip_shadow_caster(&fog_def, false));
    }

    #[test]
    fn procedural_pbr_maps_are_only_built_for_lit_surfaces() {
        let vfs = temp_vfs(
            "pbr",
            &[("textures/test/a.png", png_bytes([120, 80, 40, 255]))],
        );
        let settings = RenderSettings::default();
        assert!(settings.profile().procedural_normals);
        let def = ShaderLibrary::default_for_texture("textures/test/a");
        let mut images = Assets::<Image>::default();
        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let mut animations = Q3MaterialAnimations::default();
        let mut cache = TextureCache::default();

        // Without a lightmap the default shader is vertex-lit, i.e. drawn unlit.
        let unlit = build_shader_material(
            &def,
            false,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        assert_eq!(
            cache.pbr_map_count(),
            0,
            "no normal / roughness maps for unlit"
        );
        let mat = materials.get(&unlit).expect("unlit material");
        assert!(mat.base.unlit);
        assert!(mat.base.normal_map_texture.is_none());
        assert!(mat.base.metallic_roughness_texture.is_none());
        // Scalars match what the (never sampled) maps implied.
        assert_eq!(mat.base.perceptual_roughness, 1.0);

        let lit = build_shader_material(
            &def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        // Default generic matte texture gets a procedural normal map and uses scalar roughness
        // (skipping redundant procedural ORM allocation on matte dielectrics).
        assert_eq!(cache.pbr_map_count(), 1);
        let mat = materials.get(&lit).expect("lit material");
        assert!(!mat.base.unlit);
        assert!(mat.base.normal_map_texture.is_some());
        assert!(mat.base.metallic_roughness_texture.is_none());
    }

    #[test]
    fn staged_images_upload_under_their_reserved_handles() {
        let mut images = Assets::<Image>::default();
        let mut staged = StagedImages::new(&images);
        let handle = staged.add_image(create_missing_texture_image());
        assert_eq!(staged.len(), 1);
        assert!(images.get(&handle).is_none());
        staged.commit(&mut images);
        assert!(images.get(&handle).is_some());
    }

    #[test]
    fn background_map_load_publishes_map_and_evicts_previous_map_textures() {
        use bevy::asset::AssetPlugin;
        let vfs = temp_vfs(
            "async",
            &[
                (
                    "maps/one.bsp",
                    synthetic_bsp_bytes("textures/test/one", true),
                ),
                (
                    "maps/two.bsp",
                    synthetic_bsp_bytes("textures/test/two", true),
                ),
                ("textures/test/one.png", png_bytes([200, 30, 30, 255])),
                ("textures/test/two.png", png_bytes([30, 200, 30, 255])),
            ],
        );
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>()
            .init_asset::<Mesh>()
            .init_asset::<Q3EnhancedMaterial>()
            .init_asset::<StandardMaterial>()
            .add_message::<LoadMapRequest>()
            .insert_resource(MapVfsResource {
                vfs: Arc::clone(&vfs),
                shaders: Arc::new(ShaderLibrary::default()),
            })
            .init_resource::<RenderSettings>()
            .init_resource::<RenderCvarState>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<TextureCache>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<ShaderRemapState>()
            .init_resource::<MapLoadState>()
            .add_systems(
                Update,
                (
                    handle_load_map_requests_system,
                    evict_stale_map_textures_system,
                )
                    .chain(),
            );
        app.update();

        let wait_for = |app: &mut App, map: &str| {
            for _ in 0..1000 {
                app.update();
                if app
                    .world()
                    .resource::<LoadedMapAssets>()
                    .map_name
                    .as_deref()
                    == Some(map)
                {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            panic!("background load of {map} never completed");
        };
        let flags = TextureLoadFlags::default();
        let cached = |app: &App, path: &str| {
            app.world()
                .resource::<TextureCache>()
                .cached_diffuse_dims(path, false, flags)
                .is_some()
        };

        let requested = app.world().read_change_tick();
        app.world_mut().write_message(LoadMapRequest::new("one"));
        wait_for(&mut app, "one");
        {
            let world = app.world();
            let loaded = world.resource_ref::<LoadedMapAssets>();
            // `finish_loading_system`'s contract: changed after the request tick.
            assert!(
                loaded
                    .last_changed()
                    .is_newer_than(requested, world.read_change_tick())
            );
            assert!(loaded.bsp.is_some());
            assert!(loaded.clip.is_some(), "clip map built off the main thread");
            assert!(!loaded.lightmaps.is_empty());
            assert!(!world.resource::<MapLoadState>().is_loading());
        }
        assert!(cached(&app, "textures/test/one"));
        let batches = app
            .world_mut()
            .query_filtered::<&Mesh3d, With<MapEntity>>()
            .iter(app.world())
            .count();
        assert!(batches > 0, "world batches spawned");

        app.world_mut().write_message(LoadMapRequest::new("two"));
        wait_for(&mut app, "two");
        for _ in 0..12 {
            app.update();
        }
        assert!(cached(&app, "textures/test/two"));
        assert!(
            !cached(&app, "textures/test/one"),
            "the previous map's textures are evicted once its materials are dropped"
        );

        // A missing map never replaces the loaded one.
        app.world_mut().write_message(LoadMapRequest::new("absent"));
        for _ in 0..20 {
            app.update();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            app.world()
                .resource::<LoadedMapAssets>()
                .map_name
                .as_deref(),
            Some("two")
        );
    }

    #[test]
    fn opaque_world_batches_cast_sun_shadows_through_merged_depth_only_casters() {
        use bevy::asset::AssetPlugin;
        let shader_script = b"textures/test/fence\n{\n\t{\n\t\tmap textures/test/fence.png\n\t\talphaFunc GE128\n\t\tdepthWrite\n\t}\n\t{\n\t\tmap $lightmap\n\t\tblendFunc filter\n\t\tdepthFunc equal\n\t}\n}\n"
            .to_vec();
        let vfs = temp_vfs(
            "sun_casters",
            &[
                (
                    "maps/solid.bsp",
                    synthetic_bsp_bytes("textures/test/solid", true),
                ),
                (
                    "maps/fence.bsp",
                    synthetic_bsp_bytes("textures/test/fence", true),
                ),
                ("scripts/test.shader", shader_script),
                ("textures/test/solid.png", png_bytes([200, 30, 30, 255])),
                ("textures/test/fence.png", png_bytes([30, 200, 30, 128])),
            ],
        );
        let shaders = Arc::new(ShaderLibrary::load_from_vfs(&vfs));
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>()
            .init_asset::<Mesh>()
            .init_asset::<Q3EnhancedMaterial>()
            .init_asset::<StandardMaterial>()
            .add_message::<LoadMapRequest>()
            .insert_resource(MapVfsResource {
                vfs: Arc::clone(&vfs),
                shaders,
            })
            .init_resource::<RenderSettings>()
            .init_resource::<RenderCvarState>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<TextureCache>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<ShaderRemapState>()
            .init_resource::<MapLoadState>()
            .add_systems(Update, handle_load_map_requests_system);
        app.update();
        let load = |app: &mut App, map: &str| {
            app.world_mut().write_message(LoadMapRequest::new(map));
            for _ in 0..1000 {
                app.update();
                if app
                    .world()
                    .resource::<LoadedMapAssets>()
                    .map_name
                    .as_deref()
                    == Some(map)
                {
                    // Spawn commands of the commit frame are applied by now.
                    app.update();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            panic!("background load of {map} never completed");
        };

        // Opaque: the per-material batches skip the CSM passes; one position-only caster per
        // cell, on the sun-only layer, with a plain (material-less depth) StandardMaterial.
        load(&mut app, "solid");
        let world = app.world_mut();
        let batches: Vec<bool> = world
            .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
            .iter(world)
            .collect();
        assert!(!batches.is_empty());
        assert!(
            batches.iter().all(|&skip| skip),
            "world batches leave CSM to the caster"
        );
        let casters: Vec<(
            RenderLayers,
            Handle<Mesh>,
            Handle<StandardMaterial>,
            bool,
            bool,
        )> = world
            .query_filtered::<(
                &RenderLayers,
                &Mesh3d,
                &MeshMaterial3d<StandardMaterial>,
                Has<NotShadowCaster>,
                Has<PvsCluster>,
            ), With<SunShadowCasterBatch>>()
            .iter(world)
            .map(|(l, m, mat, n, pvs)| (l.clone(), m.0.clone(), mat.0.clone(), n, pvs))
            .collect();
        assert_eq!(casters.len(), 1, "the synthetic map is one spatial cell");
        let (layers, mesh, material, not_caster, has_pvs) = &casters[0];
        assert!(!not_caster);
        assert!(!has_pvs, "sun shadow casters must not be camera-PVS-culled");
        assert_eq!(*layers, RenderLayers::layer(SUN_SHADOW_CASTER_LAYER));
        assert!(
            !layers.intersects(&all_scene_layers()),
            "no camera draws the caster"
        );
        assert!(super::super::lighting::sun_render_layers().intersects(layers));
        let mesh = world
            .resource::<Assets<Mesh>>()
            .get(mesh)
            .expect("caster mesh");
        assert!(mesh.attribute(Mesh::ATTRIBUTE_POSITION).is_some());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_NORMAL).is_none());
        assert!(mesh.attribute(Mesh::ATTRIBUTE_UV_0).is_none());
        assert!(mesh.indices().is_some_and(|i| i.len() >= 3));
        let material = world
            .resource::<Assets<StandardMaterial>>()
            .get(material)
            .expect("caster material");
        assert_eq!(material.alpha_mode, AlphaMode::Opaque);
        assert!(
            material.cull_mode.is_none() && material.double_sided,
            "sun shadow casters render two-sided so interior ceilings block sunlight"
        );
        assert!(material.base_color_texture.is_none());

        // Alpha-tested: keeps casting cut-out shadows with its own material, no merged caster.
        load(&mut app, "fence");
        let world = app.world_mut();
        let batches: Vec<bool> = world
            .query_filtered::<Has<NotShadowCaster>, With<MeshMaterial3d<Q3EnhancedMaterial>>>()
            .iter(world)
            .collect();
        assert!(!batches.is_empty());
        assert!(
            batches.iter().all(|&skip| !skip),
            "alpha-tested batches cast themselves"
        );
        assert_eq!(
            world
                .query_filtered::<(), With<SunShadowCasterBatch>>()
                .iter(world)
                .count(),
            0
        );
    }

    #[test]
    fn shadow_caster_builder_rebases_indices() {
        let a = MeshBatchBuilder {
            positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            indices: vec![0, 1, 2],
            ..Default::default()
        };
        let b = MeshBatchBuilder {
            positions: vec![[0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [0.0, 1.0, 5.0]],
            indices: vec![2, 1, 0],
            ..Default::default()
        };
        let mut caster = ShadowCasterBuilder::default();
        caster.append_batch(&a);
        caster.append_batch(&b);
        let mesh = caster.build_mesh();
        assert_eq!(mesh.count_vertices(), 6);
        let indices: Vec<usize> = mesh.indices().expect("indices").iter().collect();
        assert_eq!(indices, vec![0, 1, 2, 5, 4, 3]);
        assert!(matches!(mesh.indices(), Some(Indices::U16(_))));
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    }

    #[test]
    fn pom_height_maps_are_only_built_while_pom_is_on_and_lazily_after() {
        let vfs = temp_vfs(
            "pom_gate",
            &[(
                "textures/test/stone_wall.png",
                png_bytes([150, 120, 90, 255]),
            )],
        );
        let settings = RenderSettings::default();
        let def = ShaderLibrary::default_for_texture("textures/test/stone_wall");
        let mut images = Assets::<Image>::default();
        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let mut animations = Q3MaterialAnimations::default();

        // POM off (default, Visual Lab off): the eligible wall gets no height map, nothing is
        // decoded for it, and it is remembered for lazy generation.
        let mut cache = TextureCache::default();
        assert!(!cache.pom_heights());
        let wall = build_shader_material(
            &def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let mat = materials.get(&wall).expect("wall");
        assert_ne!(
            mat.extension.params.exp_info.z & super::super::material::Q3_META_ALLOW_POM,
            0
        );
        assert!(mat.extension.height_texture.is_none());
        assert!(
            cache.heights.is_empty(),
            "no height map generated with POM off"
        );
        assert_eq!(cache.pending_pom_heights(), 1);
        // Dynamic models are never POM candidates.
        let _model = build_model_shader_material(
            &def,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        assert_eq!(cache.pending_pom_heights(), 1);

        // Toggled on mid-map: generated lazily within the per-frame budget.
        assert_eq!(
            cache.generate_pending_pom_heights(&vfs, &mut images, &mut materials, 0),
            0
        );
        assert_eq!(
            cache.pending_pom_heights(),
            1,
            "zero budget generates nothing"
        );
        assert_eq!(
            cache.generate_pending_pom_heights(&vfs, &mut images, &mut materials, 4),
            1
        );
        assert!(
            materials
                .get(&wall)
                .unwrap()
                .extension
                .height_texture
                .is_some()
        );
        assert_eq!(cache.pending_pom_heights(), 0);
        assert!(
            cache.pom_heights(),
            "later materials get heights at build time"
        );

        // POM on at map load: heights are built with the material, nothing pending.
        let mut cache = TextureCache::default();
        cache.set_pom_heights(true);
        let wall = build_shader_material(
            &def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        assert!(
            materials
                .get(&wall)
                .unwrap()
                .extension
                .height_texture
                .is_some()
        );
        assert_eq!(cache.pending_pom_heights(), 0);

        // A new map generation forgets candidates of the previous map.
        let mut cache = TextureCache::default();
        let _ = build_shader_material(
            &def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        assert_eq!(cache.pending_pom_heights(), 1);
        cache.begin_map_generation();
        assert_eq!(cache.pending_pom_heights(), 0);
    }

    /// One-node / two-leaf collision BSP holding `patches` (`(control points, width, height)`)
    /// in worldspawn, like the physics crate's test builder.
    fn patch_bsp(patches: &[(Vec<glam::Vec3>, i32, i32)]) -> BspMap {
        use etgold_bsp::{
            BspDrawVert, BspHeader, BspLeaf, BspModel, BspNode, BspPlane, BspShader, BspVisData,
            LightGrid, LumpDirEntry,
        };
        let mut draw_verts = Vec::new();
        let mut faces = Vec::new();
        for (ctrl, w, h) in patches {
            let first_vert = draw_verts.len() as i32;
            for (i, &p) in ctrl.iter().enumerate() {
                draw_verts.push(BspDrawVert {
                    position: p,
                    uv0: glam::Vec2::new((i as i32 % w) as f32, (i as i32 / w) as f32),
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::Z,
                    color: [255; 4],
                });
            }
            faces.push(BspFace {
                shader_num: 0,
                fog_num: -1,
                face_type: FaceType::Patch,
                first_vert,
                num_verts: ctrl.len() as i32,
                first_index: 0,
                num_indexes: 0,
                lightmap_num: -1,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 0,
                lightmap_height: 0,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
                patch_width: *w,
                patch_height: *h,
            });
        }
        let n = faces.len() as i32;
        let leaf = |mins: [i32; 3], maxs: [i32; 3], cluster| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: n,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/test/arch".to_owned(),
                surface_flags: 0,
                content_flags: 1,
            }],
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf([0, -4096, -4096], [4096; 3], 0),
                leaf([-4096; 3], [0, 4096, 4096], 1),
            ],
            leaf_faces: (0..n).collect(),
            leaf_brushes: Vec::new(),
            models: vec![BspModel {
                mins: glam::Vec3::splat(-4096.0),
                maxs: glam::Vec3::splat(4096.0),
                first_face: 0,
                num_faces: n,
                first_brush: 0,
                num_brushes: 0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts,
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces,
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }

    /// 5x5 control grid over `[x0, x0 + 128] x [0, 128]` with heights `zc[col] + zr[row]`.
    fn dome_ctrl(x0: f32, zc: [f32; 5], zr: [f32; 5]) -> Vec<glam::Vec3> {
        let mut ctrl = Vec::with_capacity(25);
        for (r, &dz) in zr.iter().enumerate() {
            for (c, &cz) in zc.iter().enumerate() {
                ctrl.push(glam::Vec3::new(
                    x0 + c as f32 * 32.0,
                    r as f32 * 32.0,
                    cz + dz,
                ));
            }
        }
        ctrl
    }

    #[test]
    fn patch_render_tessellation_tracks_unchanged_clipmap_collision_at_every_tier() {
        use etgold_physics::MASK_SOLID;
        let bsp = patch_bsp(&[(
            dome_ctrl(
                8.0,
                [0.0, 40.0, 48.0, 40.0, 0.0],
                [0.0, 16.0, 24.0, 16.0, 0.0],
            ),
            5,
            5,
        )]);
        // Collision is built from the BSP alone: identical whatever r_expPatchSubdivisions is.
        let clip = ClipMap::from_bsp(&bsp);
        assert_eq!(clip.patch_count(), 1);
        // Point probes nudged off the exact facet vertices / edges a render vertex can share
        // (an infinitely thin ray along a shared facet edge may slip between the facets).
        let collide_z = |x: f32, y: f32| {
            let (x, y) = (x + 0.07, y + 0.05);
            let tr = clip.box_trace(
                glam::Vec3::new(x, y, 256.0),
                glam::Vec3::new(x, y, -64.0),
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SOLID,
            );
            (tr.fraction < 1.0).then_some(tr.end_pos.z)
        };

        let mut tiers_seen = Vec::new();
        let mut errors = Vec::new();
        for tier in 0..=2u8 {
            let level = adaptive_patch_subdivisions(&bsp, tier);
            tiers_seen.push(level);
            let patch = bsp.tessellate_face_adaptive(0, level).expect("tessellate");
            let mut max_err = 0.0_f32;
            let mut probed = 0;
            for v in &patch.vertices {
                // Skip the outer rim, where a vertical probe grazes the patch boundary.
                let p = v.position;
                if p.x < 10.0 || p.x > 134.0 || p.y < 2.0 || p.y > 126.0 {
                    continue;
                }
                let Some(z) = collide_z(p.x, p.y) else {
                    panic!("tier {tier}: no collision hit under render vertex {p:?}");
                };
                max_err = max_err.max((z - p.z).abs());
                probed += 1;
            }
            assert!(probed > 10, "tier {tier}: probed {probed}");
            errors.push(max_err);
        }
        // Render vertices lie on the exact Bezier surface; stock collision facets approximate it
        // (`CM_GeneratePatchCollide` only subdivides while a curve bulges >= 16 units from its
        // chord). Higher render tiers stay within that stock tolerance and never diverge from
        // collision more than the stock render tessellation already does.
        for (tier, &err) in errors.iter().enumerate() {
            assert!(err < 16.0, "tier {tier}: render vs clip {err}");
            assert!(
                err <= errors[0] + 1.0,
                "tier {tier} diverges further than stock: {err} vs {}",
                errors[0]
            );
        }
        // Tiers actually change render density (1.5x / 2x of the stock level).
        assert_eq!(tiers_seen[0], DEFAULT_PATCH_SUBDIVISIONS);
        assert!(tiers_seen[1] > tiers_seen[0] && tiers_seen[2] > tiers_seen[1]);

        // And the collision answer is bit-identical after building every render tier.
        let again = ClipMap::from_bsp(&bsp);
        for (x, y) in [(40.0, 40.0), (72.0, 64.0), (100.0, 90.0)] {
            let a = clip.box_trace(
                glam::Vec3::new(x, y, 256.0),
                glam::Vec3::new(x, y, -64.0),
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SOLID,
            );
            let b = again.box_trace(
                glam::Vec3::new(x, y, 256.0),
                glam::Vec3::new(x, y, -64.0),
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SOLID,
            );
            assert_eq!(a.end_pos, b.end_pos);
            assert_eq!(a.plane_normal, b.plane_normal);
        }
    }

    /// Distance from `p` to the polyline through `pts` (sorted along Y).
    fn polyline_distance(p: glam::Vec3, pts: &[glam::Vec3]) -> f32 {
        pts.windows(2)
            .map(|s| {
                let (a, b) = (s[0], s[1]);
                let ab = b - a;
                let t = ((p - a).dot(ab) / ab.length_squared().max(1e-12)).clamp(0.0, 1.0);
                (a + ab * t - p).length()
            })
            .fold(f32::INFINITY, f32::min)
    }

    #[test]
    fn adjacent_patches_stay_crack_free_on_shared_edges_at_every_tier() {
        // Shared edge at x = 136 (column 4 of A = column 0 of B).
        // (1) Curved shared edge: both patches curve along Y, A also along X, B is flat in X.
        let zr_curved = [0.0, 24.0, 32.0, 24.0, 0.0];
        let a = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], zr_curved);
        let b = dome_ctrl(136.0, [10.0, 10.0, 10.0, 10.0, 10.0], zr_curved);
        // (2) Straight shared edge with mismatched per-row levels: A is curved along Y in its
        // interior (full V level) while B is a pure Y extrusion (V collapses to 1 segment).
        let a2 = {
            let mut c = dome_ctrl(8.0, [0.0, 30.0, 36.0, 30.0, 10.0], [0.0; 5]);
            for r in 0..5 {
                for col in 1..4 {
                    c[r * 5 + col].z += [0.0, 20.0, 28.0, 20.0, 0.0][r];
                }
            }
            c
        };
        let b2 = dome_ctrl(136.0, [10.0, 20.0, 30.0, 40.0, 50.0], [0.0; 5]);

        for (label, pa, pb) in [("curved edge", a, b), ("straight edge", a2, b2)] {
            let bsp = patch_bsp(&[(pa, 5, 5), (pb, 5, 5)]);
            for tier in 0..=2u8 {
                let level = adaptive_patch_subdivisions(&bsp, tier);
                let ta = bsp.tessellate_face_adaptive(0, level).expect("A");
                let tb = bsp.tessellate_face_adaptive(1, level).expect("B");
                let edge = |t: &etgold_bsp::TessellatedPatch| {
                    let mut e: Vec<glam::Vec3> = t
                        .vertices
                        .iter()
                        .map(|v| v.position)
                        .filter(|p| (p.x - 136.0).abs() < 1e-3)
                        .collect();
                    e.sort_by(|p, q| p.y.total_cmp(&q.y));
                    e
                };
                let (ea, eb) = (edge(&ta), edge(&tb));
                assert!(ea.len() >= 2 && eb.len() >= 2, "{label} tier {tier}");
                // Both ends coincide exactly, and every edge vertex of either patch lies on the
                // other's edge polyline: no T-junction gaps / cracks.
                assert!((ea[0] - eb[0]).length() < 1e-3);
                assert!((ea[ea.len() - 1] - eb[eb.len() - 1]).length() < 1e-3);
                for &p in &ea {
                    let d = polyline_distance(p, &eb);
                    assert!(
                        d < 1e-2,
                        "{label} tier {tier}: A vertex {p:?} off B edge by {d}"
                    );
                }
                for &p in &eb {
                    let d = polyline_distance(p, &ea);
                    assert!(
                        d < 1e-2,
                        "{label} tier {tier}: B vertex {p:?} off A edge by {d}"
                    );
                }
            }
        }
    }

    #[test]
    fn pbr_sidecar_contracts_support_independent_m_ao_orm_and_pk3_packs() {
        use std::io::Write;
        let home =
            std::env::temp_dir().join(format!("etgold_bsp_pbr_sidecars_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let etmain_tex = home.join("etmain/textures/wood");
        let sidecar_root = home.join(crate::render::visual_lab::PBR_SIDECAR_SUBDIR);
        let sidecar_tex = sidecar_root.join("textures/wood");
        std::fs::create_dir_all(&etmain_tex).expect("etmain tex dir");
        std::fs::create_dir_all(&sidecar_tex).expect("sidecar tex dir");

        let save_png = |path: &std::path::Path, rgba: [u8; 4]| {
            let img = RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
            img.save(path).expect("save png");
        };
        let encode_png = |rgba: [u8; 4]| -> Vec<u8> {
            let img = RgbaImage::from_pixel(4, 4, image::Rgba(rgba));
            let mut cur = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cur, ImageFormat::Png)
                .expect("encode png");
            cur.into_inner()
        };

        for name in [
            "crate_m_only",
            "crate_ao_only",
            "crate_orm_only",
            "crate_orm_ao",
            "crate_pk3",
        ] {
            save_png(&etmain_tex.join(format!("{name}.png")), [140, 100, 70, 255]);
        }

        // Loose sidecars covering independent `_m`, `_ao`, `_orm`, and `_orm` + `_ao`.
        save_png(
            &sidecar_tex.join("crate_m_only_m.png"),
            [230, 230, 230, 255],
        );
        save_png(
            &sidecar_tex.join("crate_ao_only_ao.png"),
            [160, 160, 160, 255],
        );
        save_png(
            &sidecar_tex.join("crate_orm_only_orm.png"),
            [175, 110, 240, 255],
        );
        save_png(
            &sidecar_tex.join("crate_orm_ao_orm.png"),
            [200, 120, 235, 255],
        );
        save_png(&sidecar_tex.join("crate_orm_ao_ao.png"), [95, 95, 95, 255]);

        // Cosmetic PBR `.pk3` pack strictly outside VFS.
        let pbr_pak = home.join("etgold-packs/etgold-pbr/installed/z_pbr_test.pk3");
        std::fs::create_dir_all(pbr_pak.parent().expect("pak parent")).expect("pak dir");
        {
            let file = std::fs::File::create(&pbr_pak).expect("create pbr pk3");
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("textures/wood/crate_pk3_m.png", opts)
                .expect("start m");
            zw.write_all(&encode_png([215, 215, 215, 255]))
                .expect("write m");
            zw.start_file("textures/wood/crate_pk3_ao.png", opts)
                .expect("start ao");
            zw.write_all(&encode_png([140, 140, 140, 255]))
                .expect("write ao");
            zw.finish().expect("finish pbr pk3");
        }

        let vfs =
            Vfs::mount(etgold_vfs::VfsConfig::new(&home, &home, "etmain")).expect("mount vfs");
        assert_eq!(
            vfs.is_pak_path_active(&pbr_pak),
            None,
            "cosmetic PBR .pk3 must never mount into VFS"
        );

        let settings = RenderSettings::with_preset(crate::render::presets::VisualPreset::EtGold);
        let mut cache = TextureCache::default();
        cache.configure_visual_lab(false, Some(sidecar_root));
        let mut images = Assets::<Image>::default();
        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let mut animations = Q3MaterialAnimations::default();

        // 1. `_m` alone (without `_r`) on heuristic-dielectric wood texture.
        let m_def = ShaderLibrary::default_for_texture("textures/wood/crate_m_only");
        assert!(m_def.pbr_hint.metallic <= 0.01);
        let m_mat_h = build_shader_material(
            &m_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let m_mat = materials.get(&m_mat_h).expect("m_only mat").clone();
        assert!(
            m_mat.base.metallic > 0.01,
            "authored `_m` on dielectric wood must keep metallic scalar non-zero"
        );
        assert!(m_mat.base.occlusion_texture.is_none());
        let mr_img = images
            .get(
                m_mat
                    .base
                    .metallic_roughness_texture
                    .as_ref()
                    .expect("mr texture"),
            )
            .expect("mr image");
        let mr_px = mr_img.data.as_ref().expect("mr data");
        assert!(mr_px[1] > 0, "procedural roughness G channel must remain");
        assert_eq!(mr_px[2], 230, "authored `_m` must populate B channel");

        // Second build hits cache and must still preserve `has_authored_metallic`.
        let m_mat_h2 = build_shader_material(
            &m_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        assert!(materials.get(&m_mat_h2).expect("cached mat").base.metallic > 0.01);

        // 2. `_ao` alone binds `occlusion_texture` (`R8Unorm`) without changing metallic scalar.
        let ao_def = ShaderLibrary::default_for_texture("textures/wood/crate_ao_only");
        let ao_mat_h = build_shader_material(
            &ao_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let ao_mat = materials.get(&ao_mat_h).expect("ao_only mat");
        assert_eq!(ao_mat.base.metallic, 0.0);
        let ao_img = images
            .get(ao_mat.base.occlusion_texture.as_ref().expect("ao texture"))
            .expect("ao image");
        assert_eq!(ao_img.texture_descriptor.format, TextureFormat::R8Unorm);
        assert_eq!(ao_img.data.as_ref().expect("ao data")[0], 160);

        // 3. Packed `_orm` binds both MR and shared occlusion handle, gating metallic non-zero.
        let orm_def = ShaderLibrary::default_for_texture("textures/wood/crate_orm_only");
        let orm_mat_h = build_shader_material(
            &orm_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let orm_mat = materials.get(&orm_mat_h).expect("orm mat");
        assert!(orm_mat.base.metallic > 0.01);
        assert_eq!(
            orm_mat.base.occlusion_texture,
            orm_mat.base.metallic_roughness_texture
        );
        let orm_img = images
            .get(
                orm_mat
                    .base
                    .metallic_roughness_texture
                    .as_ref()
                    .expect("orm texture"),
            )
            .expect("orm image");
        assert_eq!(
            &orm_img.data.as_ref().expect("orm data")[..4],
            &[175, 110, 240, 255]
        );

        // 4. Explicit `_ao` overrides `_orm` R-channel for `occlusion_texture`.
        let orm_ao_def = ShaderLibrary::default_for_texture("textures/wood/crate_orm_ao");
        let orm_ao_mat_h = build_shader_material(
            &orm_ao_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let orm_ao_mat = materials.get(&orm_ao_mat_h).expect("orm+ao mat");
        assert_ne!(
            orm_ao_mat.base.occlusion_texture,
            orm_ao_mat.base.metallic_roughness_texture
        );
        let explicit_ao = images
            .get(
                orm_ao_mat
                    .base
                    .occlusion_texture
                    .as_ref()
                    .expect("explicit ao"),
            )
            .expect("explicit ao image");
        assert_eq!(
            explicit_ao.texture_descriptor.format,
            TextureFormat::R8Unorm
        );
        assert_eq!(explicit_ao.data.as_ref().expect("explicit ao data")[0], 95);

        // 5. Cosmetic `.pk3` PBR sidecars load cleanly without touching VFS pure state.
        let pk3_def = ShaderLibrary::default_for_texture("textures/wood/crate_pk3");
        let pk3_mat_h = build_shader_material(
            &pk3_def,
            true,
            &vfs,
            &settings,
            &mut cache,
            &mut images,
            &mut materials,
            &mut animations,
        );
        let pk3_mat = materials.get(&pk3_mat_h).expect("pk3 mat");
        assert!(pk3_mat.base.metallic > 0.01);
        let pk3_mr = images
            .get(
                pk3_mat
                    .base
                    .metallic_roughness_texture
                    .as_ref()
                    .expect("pk3 mr"),
            )
            .expect("pk3 mr img");
        assert_eq!(pk3_mr.data.as_ref().expect("pk3 mr data")[2], 215);
        let pk3_ao = images
            .get(pk3_mat.base.occlusion_texture.as_ref().expect("pk3 ao"))
            .expect("pk3 ao img");
        assert_eq!(pk3_ao.data.as_ref().expect("pk3 ao data")[0], 140);
        assert!(vfs.referenced_paks().is_empty());

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn bsp_planar_mesh_and_patch_faces_share_consistent_bevy_tangent_handedness() {
        use etgold_bsp::BspDrawVert;
        let v = |p: [f32; 3], uv: [f32; 2]| BspDrawVert {
            position: glam::Vec3::from_array(p),
            uv0: glam::Vec2::from_array(uv),
            uv1: glam::Vec2::ZERO,
            normal: glam::Vec3::Z,
            color: [255; 4],
        };

        // Planar / Mesh face facing +Z (Bevy +Y): +U = +X, +V = -Y (Bevy +Z), `-dP/dv = -Z`.
        let tri_verts = vec![
            v([0.0, 0.0, 0.0], [0.0, 1.0]),
            v([64.0, 0.0, 0.0], [1.0, 1.0]),
            v([64.0, 64.0, 0.0], [1.0, 0.0]),
        ];
        let (mut planar_bsp, mut planar_face) = mesh_face_map(tri_verts.clone(), vec![0, 1, 2]);
        planar_face.face_type = FaceType::Planar;
        planar_bsp.faces[0] = planar_face;

        let (mesh_bsp, mesh_face) = mesh_face_map(tri_verts, vec![0, 1, 2]);

        // 3x3 Bezier patch with the exact same spatial & UV orientation.
        let mut patch_verts = Vec::with_capacity(9);
        for r in 0..3 {
            for c in 0..3 {
                patch_verts.push(v(
                    [c as f32 * 32.0, r as f32 * 32.0, 0.0],
                    [c as f32 * 0.5, 1.0 - r as f32 * 0.5],
                ));
            }
        }
        let mut patch_bsp = two_cluster_map();
        let patch_face = BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Patch,
            first_vert: 0,
            num_verts: 9,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO; 3],
            patch_width: 3,
            patch_height: 3,
        };
        patch_bsp.draw_verts = patch_verts;
        patch_bsp.faces = vec![patch_face];

        for (label, bsp, face) in [
            ("planar", &planar_bsp, &planar_face),
            ("mesh", &mesh_bsp, &mesh_face),
            ("patch", &patch_bsp, &patch_face),
        ] {
            let mut builder = MeshBatchBuilder {
                want_tangents: true,
                ..MeshBatchBuilder::default()
            };
            builder.append_face(bsp, 0, face);
            let built = builder.build_mesh();
            let Some(VertexAttributeValues::Float32x4(tangents)) =
                built.attribute(Mesh::ATTRIBUTE_TANGENT)
            else {
                panic!("{label}: expected ATTRIBUTE_TANGENT");
            };
            assert!(!tangents.is_empty());
            for &t in tangents {
                let dir = Vec3::new(t[0], t[1], t[2]);
                assert!((dir.length() - 1.0).abs() < 1e-4, "{label}: {t:?}");
                assert!(dir.dot(Vec3::Y).abs() < 1e-4, "{label}: {t:?}");
                assert!(dir.dot(Vec3::X) > 0.99, "{label}: T should align +X: {t:?}");
                let bitangent = Vec3::Y.cross(dir) * t[3];
                assert!(
                    bitangent.dot(Vec3::NEG_Z) > 0.99,
                    "{label}: B = w*(N×T) must align with -dP/dv (-Z), got {bitangent:?} (w={})",
                    t[3]
                );
            }
        }

        // Degenerate zero-UV planar face still produces valid finite orthogonal fallback tangents.
        let degen_verts = vec![
            v([0.0, 0.0, 0.0], [0.0, 0.0]),
            v([64.0, 0.0, 0.0], [0.0, 0.0]),
            v([64.0, 64.0, 0.0], [0.0, 0.0]),
        ];
        let (degen_bsp, degen_face) = mesh_face_map(degen_verts, vec![0, 1, 2]);
        let mut degen_builder = MeshBatchBuilder {
            want_tangents: true,
            ..MeshBatchBuilder::default()
        };
        degen_builder.append_face(&degen_bsp, 0, &degen_face);
        let degen_mesh = degen_builder.build_mesh();
        let Some(VertexAttributeValues::Float32x4(d_tangents)) =
            degen_mesh.attribute(Mesh::ATTRIBUTE_TANGENT)
        else {
            panic!("degenerate planar face must still emit fallback tangents");
        };
        for &t in d_tangents {
            let dir = Vec3::new(t[0], t[1], t[2]);
            assert!(dir.is_finite() && t[3].is_finite());
            assert!((dir.length() - 1.0).abs() < 1e-4);
            assert!(dir.dot(Vec3::Y).abs() < 1e-4);
            assert!((t[3].abs() - 1.0).abs() < 1e-4);
        }
    }
}

#[cfg(test)]
mod world_parity_tests {
    use super::*;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LUMP_COUNT,
        LightGrid, LumpDirEntry,
    };

    /// Two leaves split at `x = 0`: `+X` = cluster 0 / area 0, `-X` = cluster 1 / area 1 (no
    /// vis data, so every cluster sees every other one).
    fn two_area_bsp() -> BspMap {
        let leaf = |cluster: i32, area: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: vec![BspPlane {
                normal: glam::Vec3::X,
                dist: 0.0,
            }],
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-128, -128, -128],
                maxs: [128, 128, 128],
            }],
            leaves: vec![
                leaf(0, 0, [0, -128, -128], [128, 128, 128]),
                leaf(1, 1, [-128, -128, -128], [0, 128, 128]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        }
    }

    fn entity(pairs: &[(&str, &str)]) -> etgold_bsp::BspEntity {
        let text = pairs
            .iter()
            .map(|(k, v)| format!("\"{k}\" \"{v}\"\n"))
            .collect::<String>();
        etgold_bsp::parse_entities(&format!("{{\n{text}}}\n"))
            .expect("entity")
            .remove(0)
    }

    #[test]
    fn inline_brush_rotation_is_identity_at_zero_angles_and_turns_model_forward() {
        let zero = inline_brush_rotation(glam::Vec3::ZERO);
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            assert!(
                (zero * axis - axis).length() < 1e-5,
                "identity at (0, 0, 0)"
            );
        }
        // Yaw 90: ET +X (Bevy +X) turns to ET +Y (Bevy -Z).
        let q = inline_brush_rotation(glam::Vec3::new(0.0, 90.0, 0.0));
        assert!((q * Vec3::X - Vec3::NEG_Z).length() < 1e-5);
        // Same convention as the live brush pose (`bridge::world::model_rotation`).
        let a = glam::Vec3::new(10.0, 33.0, -5.0);
        assert!(
            inline_brush_rotation(a).abs_diff_eq(crate::bridge::world::model_rotation(a), 1e-5)
        );
    }

    #[test]
    fn movedir_brushes_keep_identity_while_scripted_movers_use_their_angles() {
        for class in [
            "func_door",
            "func_button",
            "func_plat",
            "func_door_rotating",
        ] {
            let ent = entity(&[("classname", class), ("model", "*3"), ("angle", "90")]);
            assert!(
                initial_inline_brush_rotation(&ent).abs_diff_eq(Quat::IDENTITY, 1e-6),
                "{class} angle is a movement direction / swing, not a mesh rotation"
            );
        }
        let mover = entity(&[
            ("classname", "script_mover"),
            ("model", "*4"),
            ("angle", "90"),
        ]);
        let q = initial_inline_brush_rotation(&mover);
        assert!((q * Vec3::X - Vec3::NEG_Z).length() < 1e-5);

        // Static PVS bounds use the corrected (identity) placement.
        let t = Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0)));
        let (lo, hi) = placed_bounds_et(glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0), &t);
        assert!((lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-4);
        assert!((hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-4);
    }

    #[test]
    fn area_mask_bits_follow_r_mark_leaves() {
        let mask = AreaMask(vec![0b0000_0010, 0b1000_0000]);
        assert!(!mask.is_closed(0));
        assert!(mask.is_closed(1));
        assert!(mask.is_closed(15));
        assert!(!mask.is_closed(16), "areas past the mask stay open");
        assert!(!mask.is_closed(-1));

        let bsp = two_area_bsp();
        let areas = ClusterAreas::from_bsp(&bsp);
        let behind_door = PvsCluster::single(1);
        assert!(behind_door.is_visible_through_areas(&bsp, 0, &areas, &AreaMask::default()));
        assert!(!behind_door.is_visible_through_areas(&bsp, 0, &areas, &AreaMask(vec![0b10])));
        assert!(PvsCluster::single(0).is_visible_through_areas(
            &bsp,
            0,
            &areas,
            &AreaMask(vec![0b10])
        ));
        // Outside the clustered world (`viewCluster == -1`) ET draws everything.
        assert!(behind_door.is_visible_through_areas(&bsp, -1, &areas, &AreaMask(vec![0b10])));
    }

    #[test]
    fn closed_area_portal_culls_geometry_and_reopening_shows_it_immediately() {
        let mut app = App::new();
        app.insert_resource(LoadedMapAssets {
            bsp: Some(Arc::new(two_area_bsp())),
            ..default()
        })
        .insert_resource(RenderSettings::default())
        .init_resource::<AreaMask>()
        .add_systems(Update, pvs_visibility_system);
        // Camera in area 0 (+X), batch behind the door in area 1.
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0))),
        ));
        let batch = app
            .world_mut()
            .spawn((
                PvsCluster::single(1),
                Visibility::Inherited,
                all_scene_layers(),
            ))
            .id();
        let near = app
            .world_mut()
            .spawn((PvsCluster::single(0), Visibility::Inherited))
            .id();
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(batch),
            Some(&Visibility::Inherited)
        );

        app.world_mut().resource_mut::<AreaMask>().0 = vec![0b10];
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(batch),
            Some(&Visibility::Hidden)
        );
        assert_eq!(
            app.world().get::<Visibility>(near),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            app.world().get::<RenderLayers>(batch),
            Some(&RenderLayers::none())
        );

        app.world_mut().resource_mut::<AreaMask>().0 = vec![0];
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(batch),
            Some(&Visibility::Inherited)
        );
    }

    #[test]
    fn r_drawfoliage_toggles_foliage_batches_live() {
        let mut app = App::new();
        app.init_resource::<RenderCvarState>()
            .add_systems(Update, apply_draw_foliage_system);
        let mesh = Handle::<Mesh>::default();
        let batch = app
            .world_mut()
            .spawn((FoliageBatch { mesh: mesh.clone() }, Mesh3d(mesh)))
            .id();
        app.update();
        assert!(app.world().get::<Mesh3d>(batch).is_some());
        app.world_mut()
            .resource_mut::<RenderCvarState>()
            .draw_foliage = 0.0;
        app.update();
        assert!(app.world().get::<Mesh3d>(batch).is_none());
        app.world_mut()
            .resource_mut::<RenderCvarState>()
            .draw_foliage = 1.0;
        app.update();
        assert!(app.world().get::<Mesh3d>(batch).is_some());
    }

    #[test]
    fn deform_clock_is_frame_rate_independent_and_drift_free() {
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Wave {
                div: 100.0,
                wave: etgold_shader::WaveForm {
                    func: etgold_shader::WaveFunc::Sin,
                    base: 0.0,
                    amplitude: 4.0,
                    phase: 0.25,
                    freq: 0.5,
                },
            }],
            et_positions: vec![glam::Vec3::new(0.0, 0.0, 0.0)],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };

        // Accumulating 1.0 s at 60 / 240 / 360 FPS yields identical deform displacement.
        let eval_after_1s = |fps: u32| -> [f32; 3] {
            let mut t = 0.0_f64;
            let dt = 1.0 / f64::from(fps);
            for _ in 0..fps {
                t += dt;
            }
            surface.evaluate(deform_clock_secs(t), None).0[0]
        };
        let p60 = Vec3::from_array(eval_after_1s(60));
        let p240 = Vec3::from_array(eval_after_1s(240));
        let p360 = Vec3::from_array(eval_after_1s(360));
        assert!((p60 - p240).length() < 1e-4, "{p60:?} vs {p240:?}");
        assert!((p60 - p360).length() < 1e-4, "{p60:?} vs {p360:?}");

        // After 100 hours (360_000 s), `deform_clock_secs` wraps cleanly and preserves
        // sub-millisecond phase resolution instead of stalling on f32 ULP quantization.
        let t_long = 360_000.0_f64 + 0.125;
        let t_next = t_long + (1.0 / 360.0);
        let c0 = deform_clock_secs(t_long);
        let c1 = deform_clock_secs(t_next);
        assert!((c1 - c0 - (1.0 / 360.0)).abs() < 1e-5, "{c0} -> {c1}");

        // Non-finite and negative clocks degrade safely to finite rest evaluation.
        assert_eq!(deform_clock_secs(f64::NAN), 0.0);
        assert_eq!(deform_clock_secs(f64::INFINITY), 0.0);
        assert_eq!(deform_clock_secs(-10.0), 0.0);
        let nan_pos = surface.evaluate(f32::NAN, None).0[0];
        assert!(Vec3::from_array(nan_pos).is_finite());
    }
}
