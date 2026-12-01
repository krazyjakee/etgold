//! Map pipeline prewarming and render-pipeline readiness tracking.
//!
//! Bevy compiles render pipelines asynchronously on a single `ShaderCache` mutex and skips
//! drawing meshes whose pipelines are still compiling, which causes world batches to pop in
//! piece by piece when a map opens or when the player first turns toward a new surface type.
//!
//! This module eliminates that pop-in in two phases using tiny zero-area degenerate-triangle
//! proxy meshes (`NoFrustumCulling`, zero rasterized pixels):
//!
//! 1. **Early canonical prewarm** ([`prepare_canonical_pipeline_warmup_system`]): starts as soon
//!    as a background [`MapLoadState`] task is in flight, compiling the common `Q3EnhancedMaterial`,
//!    `SkyMaterial`, and sun-shadow-caster pipelines in parallel with CPU BSP/texture loading.
//! 2. **All-map unique-signature warmup** ([`spawn_map_pipeline_warmup_system`]): runs on the
//!    frame a new map commits and spawns one zero-area proxy per unique `(vertex layout, lightmap,
//!    shadow-casting, AlphaMode, StandardMaterialKey, Q3EnhancedKey)` anywhere in the map so
//!    out-of-frustum / out-of-PVS material combinations compile immediately instead of popping in
//!    when the player turns around.
//!
//! Proxies despawn automatically once [`RenderPipelinesReady`] reports no pipelines waiting.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::light::{
    EnvironmentMapLight, GeneratedEnvironmentMapLight, NotShadowCaster, NotShadowReceiver,
};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::{DistanceFog, Lightmap, StandardMaterialKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, PipelineCache, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
    TextureViewDimension,
};
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::bsp_loader::{LoadedMapAssets, MapLoadState};
use super::fog::{GlobalFogState, inert_distance_fog};
use super::lighting::SUN_SHADOW_CASTER_LAYER;
use super::material::{Q3EnhancedExtension, Q3EnhancedKey, Q3EnhancedMaterial, Q3EnhancedUniform};
use super::occlusion::WorldViewOcclusion;
use super::presets::RenderSettings;
use super::sky::{SKY_MAIN_LAYER, SkyMaterial, SkyPortalCamera};
use super::visual_lab::underwater::UnderwaterLensRipple;
use super::visual_lab::{ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, IBL_CUBEMAP_FACE_SIZE, VisualLabConfig};
use crate::vfx::MapFogSettings;
use crate::vfx::particles::{VfxEffectPresets, VfxQuality};
use crate::vfx::soft_particles::{SOFT_DEPTH_SLOT, SoftParticleDepth};
use crate::vfx::sprites::VfxSpriteKind;
use crate::vfx::weather::{
    WEATHER_CEILING_SLOT, WeatherAssets, WeatherConfig, WeatherEmitter, WeatherKind,
};

/// Safety cap (in frames) before warmup proxies are despawned even if the pipeline cache stays
/// busy (e.g. an unrelated dynamic effect keeps queueing pipelines).
const MAX_WARMUP_PROXY_FRAMES: u32 = 300;

/// Minimum number of completed render frames after spawning Phase-2 warmup proxies before we
/// trust [`RenderPipelinesReady::is_ready`] (ensures extraction + queueing ran at least once).
const MIN_RENDER_FRAMES_BEFORE_CLEANUP: u64 = 2;

/// Shared readiness state published by the render world's [`PipelineCache`].
///
/// Defaults to ready (`true`) in headless / test worlds without a `RenderApp`.
#[derive(Resource, Clone, Debug)]
pub struct RenderPipelinesReady {
    ready: Arc<AtomicBool>,
    frames_rendered: Arc<AtomicU64>,
    waiting: Arc<AtomicU32>,
}

impl Default for RenderPipelinesReady {
    fn default() -> Self {
        Self {
            ready: Arc::new(AtomicBool::new(true)),
            frames_rendered: Arc::new(AtomicU64::new(0)),
            waiting: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl RenderPipelinesReady {
    /// `true` when the render world has no queued or compiling pipelines.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    /// Monotonic count of completed render-world `Cleanup` frames.
    #[must_use]
    pub fn frames_rendered(&self) -> u64 {
        self.frames_rendered.load(Ordering::Relaxed)
    }

    /// Render pipelines queued or compiling as of the last completed render frame.
    #[must_use]
    pub fn waiting_pipelines(&self) -> u32 {
        self.waiting.load(Ordering::Relaxed)
    }
}

/// Render-world (`Cleanup`) system publishing [`PipelineCache`] idleness to [`RenderPipelinesReady`].
pub fn track_render_pipelines_system(cache: Res<PipelineCache>, ready: Res<RenderPipelinesReady>) {
    let waiting = u32::try_from(cache.waiting_pipelines().count()).unwrap_or(u32::MAX);
    ready.ready.store(waiting == 0, Ordering::Relaxed);
    ready.waiting.store(waiting, Ordering::Relaxed);
    ready.frames_rendered.fetch_add(1, Ordering::Relaxed);
}

/// Marker placed on a main `Camera3d` while a zero-intensity placeholder [`EnvironmentMapLight`]
/// is attached during [`MapLoadState::is_loading`] so canonical warmup pipelines compile with
/// `ENVIRONMENT_MAP` already enabled (eliminating a Frame-1 vs Frame-2 recompile when the real
/// sky IBL probe arrives).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct WarmupPlaceholderIbl;

/// Marker placed on a main `Camera3d` while a transparent far-plane placeholder [`DistanceFog`]
/// is attached during [`MapLoadState::is_loading`] so canonical warmup pipelines compile with
/// `DISTANCE_FOG` matching ET's `fogvars` maps.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct WarmupPlaceholderFog;

/// Marker for zero-area degenerate-triangle entities that exist only to trigger Bevy pipeline
/// specialization ahead of visibility.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PipelineWarmupProxy;

/// Cached tiny warmup assets and phase bookkeeping.
#[derive(Resource, Default)]
pub struct PipelineWarmupState {
    /// Pre-allocated 32×32×6 diffuse/specular cubemap pair matching
    /// `bevy_pbr::light_probe::generate::generate_environment_map_light` for `IBL_CUBEMAP_FACE_SIZE`.
    /// Kept across map commits so `ENVIRONMENT_MAP` never toggles off for a frame.
    ibl_targets: Option<(Handle<Image>, Handle<Image>)>,
    /// Render frame threshold after which `ibl_targets` are uploaded in `RenderAssets<GpuImage>`.
    ibl_ready_render_frame: u64,
    /// Tiny 1×1 white sRGB image (base color / lightmap placeholder).
    white_srgb: Option<Handle<Image>>,
    /// Tiny 1×1 flat normal image (`(128, 128, 255, 255)`, linear).
    flat_normal: Option<Handle<Image>>,
    /// Tiny 1×1 linear roughness image.
    flat_roughness: Option<Handle<Image>>,
    /// Tiny 1×1 linear neutral height image.
    flat_height: Option<Handle<Image>>,
    /// Cached degenerate 3-vertex meshes indexed by `(uv1 << 0) | (color << 1) | (tangent << 2)`.
    degenerate_meshes: [Option<Handle<Mesh>>; 8],
    /// [`Self::degenerate_meshes`] with the foliage sway weight attribute (`#195`), whose
    /// pipelines run the sway vertex stage.
    sway_degenerate_meshes: [Option<Handle<Mesh>>; 8],
    /// Cached degenerate sky mesh (`POSITION + NORMAL`).
    sky_mesh: Option<Handle<Mesh>>,
    /// Cached degenerate shadow-caster mesh (`POSITION` only).
    shadow_mesh: Option<Handle<Mesh>>,
    /// Whether Phase-1 canonical proxies are currently active for the in-flight map load.
    canonical_active: bool,
    /// Last `Arc::as_ptr` of `LoadedMapAssets::bsp` for which Phase-2 proxies were spawned.
    last_bsp_ptr: Option<usize>,
    /// Whether Phase-2 map-wide proxies are currently alive.
    map_proxies_active: bool,
    /// Completed render frames observed while at least one primary `Camera3d` was active (#348).
    active_3d_frames: u32,
    /// Last `RenderPipelinesReady::frames_rendered()` observed during Phase-2 warmup (#348).
    last_counted_render_frame: u64,
    /// Main-world frame counter since Phase-2 proxies spawned while a `Camera3d` was active.
    map_proxy_age_frames: u32,
}

impl PipelineWarmupState {
    /// `true` while Phase-2 map-wide pipeline warmup proxies are compiling, or when a newly
    /// committed BSP has not yet spawned its Phase-2 proxies (#320).
    #[must_use]
    pub fn is_map_warmup_pending(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        self.map_proxies_active || (loaded_bsp_ptr.is_some() && loaded_bsp_ptr != self.last_bsp_ptr)
    }

    #[cfg(test)]
    pub(crate) fn set_map_proxies_active_for_test(&mut self, active: bool) {
        self.map_proxies_active = active;
    }

    /// Matches `bevy_pbr::light_probe::generate::generate_environment_map_light` for `64×64` HDR
    /// sky cubemaps (`IBL_CUBEMAP_FACE_SIZE = 64`, `mip_count = 7`) so Bevy's compute filter
    /// writes straight into these pre-uploaded GPU textures without dropping `ENVIRONMENT_MAP`.
    fn ensure_ibl_targets(&mut self, images: &mut Assets<Image>) -> (Handle<Image>, Handle<Image>) {
        self.ibl_targets
            .get_or_insert_with(|| {
                const IBL_SIZE: u32 = IBL_CUBEMAP_FACE_SIZE;
                const IBL_MIPS: u32 = 32 - IBL_SIZE.leading_zeros();

                let mut diffuse = Image::new_fill(
                    Extent3d {
                        width: 32,
                        height: 32,
                        depth_or_array_layers: 6,
                    },
                    TextureDimension::D2,
                    &[0_u8; 8],
                    TextureFormat::Rgba16Float,
                    RenderAssetUsages::all(),
                );
                diffuse.texture_descriptor.usage =
                    TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING;
                diffuse.texture_view_descriptor = Some(TextureViewDescriptor {
                    dimension: Some(TextureViewDimension::Cube),
                    ..default()
                });

                let mut specular = Image::new_fill(
                    Extent3d {
                        width: IBL_SIZE,
                        height: IBL_SIZE,
                        depth_or_array_layers: 6,
                    },
                    TextureDimension::D2,
                    &[0_u8; 8],
                    TextureFormat::Rgba16Float,
                    RenderAssetUsages::all(),
                );
                specular.texture_descriptor.usage =
                    TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING;
                specular.texture_descriptor.mip_level_count = IBL_MIPS;
                specular.data = None;
                specular.texture_view_descriptor = Some(TextureViewDescriptor {
                    dimension: Some(TextureViewDimension::Cube),
                    mip_level_count: Some(IBL_MIPS),
                    ..default()
                });

                (images.add(diffuse), images.add(specular))
            })
            .clone()
    }

    fn ensure_white_srgb(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.white_srgb
            .get_or_insert_with(|| {
                images.add(Image::new_fill(
                    Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    &[255, 255, 255, 255],
                    TextureFormat::Rgba8UnormSrgb,
                    RenderAssetUsages::RENDER_WORLD,
                ))
            })
            .clone()
    }

    fn ensure_flat_normal(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.flat_normal
            .get_or_insert_with(|| {
                images.add(Image::new_fill(
                    Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    &[128, 128, 255, 255],
                    TextureFormat::Rgba8Unorm,
                    RenderAssetUsages::RENDER_WORLD,
                ))
            })
            .clone()
    }

    fn ensure_flat_roughness(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.flat_roughness
            .get_or_insert_with(|| {
                images.add(Image::new_fill(
                    Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    &[0, 200, 0, 255],
                    TextureFormat::Rgba8Unorm,
                    RenderAssetUsages::RENDER_WORLD,
                ))
            })
            .clone()
    }

    fn ensure_flat_height(&mut self, images: &mut Assets<Image>) -> Handle<Image> {
        self.flat_height
            .get_or_insert_with(|| {
                images.add(Image::new_fill(
                    Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    TextureDimension::D2,
                    &[128, 128, 128, 255],
                    TextureFormat::Rgba8Unorm,
                    RenderAssetUsages::RENDER_WORLD,
                ))
            })
            .clone()
    }

    fn degenerate_mesh(
        &mut self,
        meshes: &mut Assets<Mesh>,
        has_uv1: bool,
        has_color: bool,
        has_tangent: bool,
    ) -> Handle<Mesh> {
        let idx =
            usize::from(has_uv1) | (usize::from(has_color) << 1) | (usize::from(has_tangent) << 2);
        self.degenerate_meshes[idx]
            .get_or_insert_with(|| {
                meshes.add(degenerate_proxy_mesh(has_uv1, has_color, has_tangent))
            })
            .clone()
    }

    /// [`Self::degenerate_mesh`] carrying the foliage sway weight attribute.
    fn sway_degenerate_mesh(
        &mut self,
        meshes: &mut Assets<Mesh>,
        has_uv1: bool,
        has_color: bool,
        has_tangent: bool,
    ) -> Handle<Mesh> {
        let idx =
            usize::from(has_uv1) | (usize::from(has_color) << 1) | (usize::from(has_tangent) << 2);
        self.sway_degenerate_meshes[idx]
            .get_or_insert_with(|| {
                meshes.add(
                    degenerate_proxy_mesh(has_uv1, has_color, has_tangent)
                        .with_inserted_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, vec![0.0_f32; 3]),
                )
            })
            .clone()
    }

    fn sky_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.sky_mesh
            .get_or_insert_with(|| {
                meshes.add(
                    Mesh::new(
                        PrimitiveTopology::TriangleList,
                        RenderAssetUsages::RENDER_WORLD,
                    )
                    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3])
                    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 3])
                    .with_inserted_indices(Indices::U16(vec![0, 1, 2])),
                )
            })
            .clone()
    }

    fn shadow_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
        self.shadow_mesh
            .get_or_insert_with(|| {
                meshes.add(
                    Mesh::new(
                        PrimitiveTopology::TriangleList,
                        RenderAssetUsages::RENDER_WORLD,
                    )
                    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3])
                    .with_inserted_indices(Indices::U16(vec![0, 1, 2])),
                )
            })
            .clone()
    }
}

/// Zero-area 3-vertex proxy mesh with the vertex layout of a world batch (`POSITION`, `NORMAL`,
/// `UV_0` plus the optional attributes).
fn degenerate_proxy_mesh(has_uv1: bool, has_color: bool, has_tangent: bool) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3])
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 3])
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 3])
    .with_inserted_indices(Indices::U16(vec![0, 1, 2]));
    if has_uv1 {
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, vec![[0.0_f32; 2]; 3]);
    }
    if has_color {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0_f32; 4]; 3]);
    }
    if has_tangent {
        mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, vec![[1.0_f32, 0.0, 0.0, 1.0]; 3]);
    }
    mesh
}

/// Compact pipeline-equivalence signature for deduplicating Phase-2 map warmup proxies.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MapPipelineSignature {
    has_uv1: bool,
    has_color: bool,
    has_tangent: bool,
    has_sway: bool,
    has_lightmap: bool,
    casts_shadows: bool,
    alpha_mode: u8,
    standard_key: StandardMaterialKey,
    q3_key: Q3EnhancedKey,
}

fn alpha_mode_discriminant(mode: AlphaMode) -> u8 {
    match mode {
        AlphaMode::Opaque => 0,
        AlphaMode::Mask(_) => 1,
        AlphaMode::Blend => 2,
        AlphaMode::Premultiplied => 3,
        AlphaMode::Add => 4,
        AlphaMode::Multiply => 5,
        AlphaMode::AlphaToCoverage => 6,
    }
}

/// Phase 1 (`Update`, after map-load start & camera setup): while a background map load is
/// running, spawn tiny zero-area canonical proxies so Bevy compiles the core `Q3EnhancedMaterial`,
/// `SkyMaterial`, and shadow-caster pipelines in parallel with CPU BSP/texture loading.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn prepare_canonical_pipeline_warmup_system(
    mut commands: Commands,
    map_load: Res<MapLoadState>,
    settings: Res<RenderSettings>,
    visual_lab: Option<Res<VisualLabConfig>>,
    pipelines_ready: Res<RenderPipelinesReady>,
    mut state: ResMut<PipelineWarmupState>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut q3_materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut std_materials: ResMut<Assets<StandardMaterial>>,
    mut sky_materials: ResMut<Assets<SkyMaterial>>,
    cameras: Query<
        (
            Entity,
            Has<EnvironmentMapLight>,
            Has<GeneratedEnvironmentMapLight>,
            Has<DistanceFog>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
) {
    if !map_load.is_loading() {
        return;
    }

    // Ensure `ENVIRONMENT_MAP` and `DISTANCE_FOG` match the target map's camera state before
    // spawning Phase-1 warmup proxies so every compiled shader is a 100% cache hit on map commit.
    let eff = visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(settings.preset, map_load.loading_map()))
        .unwrap_or_default();
    let fog_hint = map_load.loading_map_has_fog();
    let mut just_attached_ibl = false;
    for (cam_entity, has_env, has_gen_env, has_fog) in &cameras {
        if eff.ibl && !has_env && !has_gen_env {
            let (diffuse_map, specular_map) = state.ensure_ibl_targets(&mut images);
            commands.entity(cam_entity).insert((
                WarmupPlaceholderIbl,
                EnvironmentMapLight {
                    diffuse_map,
                    specular_map,
                    intensity: 0.0,
                    rotation: Quat::IDENTITY,
                    affects_lightmapped_mesh_diffuse: false,
                },
            ));
            just_attached_ibl = true;
        }
        if fog_hint == Some(true) && !has_fog {
            commands
                .entity(cam_entity)
                .insert((WarmupPlaceholderFog, inert_distance_fog()));
        } else if fog_hint == Some(false) && has_fog {
            commands
                .entity(cam_entity)
                .remove::<(WarmupPlaceholderFog, DistanceFog)>();
        }
    }
    if just_attached_ibl {
        // Wait 1 render frame so `RenderAssetPlugin<GpuImage>` uploads the cubemap targets into
        // `RenderAssets<GpuImage>` before Phase-1 proxies specialize; otherwise Frame 1 would
        // compile without `ENVIRONMENT_MAP` and Frame 2 would recompile with it.
        state.ibl_ready_render_frame = pipelines_ready.frames_rendered() + 1;
        return;
    }
    // Wait for both the IBL GPU targets (~1 frame) and the BSP fog hint (~15 ms) before queuing
    // canonical shaders so fogless maps (like `fueldump`) never compile wasted `DISTANCE_FOG`
    // permutations.
    if fog_hint.is_none() {
        return;
    }
    if eff.ibl
        && state.ibl_ready_render_frame > 0
        && pipelines_ready.frames_rendered() < state.ibl_ready_render_frame
    {
        return;
    }

    if state.canonical_active {
        return;
    }
    state.canonical_active = true;

    let white = state.ensure_white_srgb(&mut images);
    let normal = state.ensure_flat_normal(&mut images);
    let roughness = state.ensure_flat_roughness(&mut images);
    let height = state.ensure_flat_height(&mut images);
    let want_pbr = settings.profile().procedural_normals;

    let make_q3 = |alpha_mode: AlphaMode,
                   cull_mode: Option<bevy::render::render_resource::Face>,
                   double_sided: bool,
                   unlit: bool,
                   with_pbr: bool| {
        Q3EnhancedMaterial {
            base: StandardMaterial {
                base_color_texture: Some(white.clone()),
                normal_map_texture: with_pbr.then(|| normal.clone()),
                metallic_roughness_texture: with_pbr.then(|| roughness.clone()),
                cull_mode,
                double_sided,
                alpha_mode,
                fog_enabled: true,
                unlit,
                ..default()
            },
            extension: Q3EnhancedExtension {
                params: Q3EnhancedUniform::default(),
                layer0_texture: None,
                layer1_texture: None,
                layer2_texture: None,
                ceiling_texture: None,
                deluxemap_texture: None,
                height_texture: with_pbr.then(|| height.clone()),
            },
        }
    };

    // Core world permutations present in nearly every ET map (every world batch & `.md3` model
    // now shares `VERTEX_COLORS`, collapsing all non-vertex-color duplicates):
    // 1. Opaque lightmapped wall (UV_1 + COLOR + PBR tangents on Enhanced/Ultra)
    // 2. Opaque vertex-lit / unlit / MD3 props (COLOR)
    // 3. Alpha-masked double-sided grates / foliage (MAY_DISCARD + COLOR, casts shadows so both
    //    forward AND depth/shadow prepasses compile in parallel with `prepare_map`)
    // 4. Alpha-blended decals / water / glass (Blend + COLOR)
    let specs = [
        (
            true,
            true,
            want_pbr,
            true,
            false,
            make_q3(
                AlphaMode::Opaque,
                Some(bevy::render::render_resource::Face::Back),
                false,
                false,
                want_pbr,
            ),
        ),
        (
            false,
            true,
            false,
            false,
            false,
            make_q3(
                AlphaMode::Opaque,
                Some(bevy::render::render_resource::Face::Back),
                false,
                true,
                false,
            ),
        ),
        (
            false,
            true,
            false,
            false,
            true,
            make_q3(AlphaMode::Mask(0.5), None, true, true, false),
        ),
        (
            false,
            true,
            false,
            false,
            false,
            make_q3(
                AlphaMode::Blend,
                Some(bevy::render::render_resource::Face::Back),
                false,
                true,
                false,
            ),
        ),
    ];

    for (has_uv1, has_color, has_tangent, has_lm, casts_shadows, mat) in specs {
        let mesh = state.degenerate_mesh(&mut meshes, has_uv1, has_color, has_tangent);
        let material = q3_materials.add(mat);
        let mut ec = commands.spawn((
            Name::new("PipelineWarmupCanonical"),
            PipelineWarmupProxy,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::Inherited,
            NoFrustumCulling,
            RenderLayers::layer(0),
        ));
        if !casts_shadows {
            ec.insert(NotShadowCaster);
        }
        if has_lm {
            ec.insert(Lightmap {
                image: white.clone(),
                ..default()
            });
        }
    }

    // Sky shader warmup proxy.
    let sky_mesh = state.sky_mesh(&mut meshes);
    let sky_mat = sky_materials.add(SkyMaterial::default());
    commands.spawn((
        Name::new("PipelineWarmupSky"),
        PipelineWarmupProxy,
        Mesh3d(sky_mesh),
        MeshMaterial3d(sky_mat),
        Transform::IDENTITY,
        Visibility::Inherited,
        NoFrustumCulling,
        NotShadowCaster,
        NotShadowReceiver,
        RenderLayers::layer(SKY_MAIN_LAYER),
    ));

    // Merged depth-only sun shadow caster warmup proxy (matches two-sided `SunShadowCasterBatch`).
    let shadow_mesh = state.shadow_mesh(&mut meshes);
    let shadow_mat = std_materials.add(StandardMaterial {
        cull_mode: None,
        double_sided: true,
        unlit: true,
        ..default()
    });
    commands.spawn((
        Name::new("PipelineWarmupShadowCaster"),
        PipelineWarmupProxy,
        Mesh3d(shadow_mesh),
        MeshMaterial3d(shadow_mat),
        Transform::IDENTITY,
        Visibility::Inherited,
        NoFrustumCulling,
        RenderLayers::layer(SUN_SHADOW_CASTER_LAYER),
    ));
}

/// Camera queries used by [`spawn_map_pipeline_warmup_system`].
#[derive(SystemParam)]
pub struct MapWarmupCameras<'w, 's> {
    placeholder_fog: Query<'w, 's, Entity, With<WarmupPlaceholderFog>>,
    placeholder_ibl: Query<'w, 's, Entity, With<WarmupPlaceholderIbl>>,
    #[allow(clippy::type_complexity)]
    primary: Query<
        'w,
        's,
        (Entity, &'static Camera, Has<UnderwaterLensRipple>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
}

/// Optional `bevy_hanabi` VFX resources warmed during Phase-2 map pipeline warmup (#348).
#[derive(SystemParam)]
pub struct HanabiWarmupAssets<'w, 's> {
    vfx_presets: Option<Res<'w, VfxEffectPresets>>,
    weather_assets: Option<Res<'w, WeatherAssets>>,
    weather_config: Option<Res<'w, WeatherConfig>>,
    vfx_quality: Option<Res<'w, VfxQuality>>,
    soft_depth: Option<Res<'w, SoftParticleDepth>>,
    effect_assets: Option<Res<'w, Assets<EffectAsset>>>,
    images: Option<Res<'w, Assets<Image>>>,
    weather_emitters: Query<'w, 's, &'static EffectMaterial, With<WeatherEmitter>>,
}

/// Optional render-settings / occlusion / fog resources for post-process warmup (#348).
#[derive(SystemParam)]
pub struct PostPassWarmupInputs<'w> {
    settings: Option<Res<'w, RenderSettings>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
    fog_state: Option<Res<'w, GlobalFogState>>,
}

fn resolve_hanabi_slot_image(
    slot_name: &str,
    presets: Option<&VfxEffectPresets>,
    soft_depth: Option<&SoftParticleDepth>,
    weather_ceiling: Option<&Handle<Image>>,
) -> Option<Handle<Image>> {
    if slot_name == SOFT_DEPTH_SLOT {
        return soft_depth.and_then(|d| d.image.clone());
    }
    if slot_name == WEATHER_CEILING_SLOT {
        return weather_ceiling.cloned();
    }
    let sprites = &presets?.sprites;
    if slot_name == VfxSpriteKind::BloodCloud.slot_name() {
        Some(sprites.blood_cloud.clone())
    } else if slot_name == VfxSpriteKind::BloodSplat.slot_name() {
        Some(sprites.blood_splat.clone())
    } else if slot_name == VfxSpriteKind::SmokePuff.slot_name() {
        Some(sprites.smoke_puff.clone())
    } else if slot_name == VfxSpriteKind::GroundSplash.slot_name() {
        Some(sprites.ground_splash.clone())
    } else if slot_name == VfxSpriteKind::Spark.slot_name() {
        Some(sprites.spark.clone())
    } else if slot_name == VfxSpriteKind::ExplosionFire.slot_name() {
        Some(sprites.explosion_fire.clone())
    } else {
        None
    }
}

/// Spawns dormant `bevy_hanabi` warmup proxies (`spawn_count = 0`, `active = false`) for active
/// combat & weather [`EffectAsset`]s so their compute + render pipelines compile during the
/// loading screen instead of stalling mid-combat (#348).
///
/// Only effects whose texture slots all resolve to real persistent [`Handle<Image>`]s are warmed,
/// ensuring we never populate `bevy_hanabi`'s `PropertyBindGroups` cache with throwaway textures.
fn spawn_hanabi_warmup_proxies(
    commands: &mut Commands,
    hanabi: &HanabiWarmupAssets<'_, '_>,
) -> usize {
    let Some(effect_assets) = hanabi.effect_assets.as_deref() else {
        return 0;
    };
    let quality = hanabi.vfx_quality.as_deref().copied().unwrap_or_default();
    let soft_depth_active = hanabi
        .soft_depth
        .as_deref()
        .is_some_and(|d| d.image.is_some());
    let weather_ceiling = hanabi
        .weather_emitters
        .iter()
        .find_map(|m| m.images.first());

    let mut handles: Vec<Handle<EffectAsset>> = Vec::new();
    if let Some(presets) = hanabi.vfx_presets.as_deref() {
        let fx = &presets.fx;
        handles.extend([
            presets.explosion_embers.clone(),
            presets.muzzle_flash_for(quality),
            presets.impact_sparks.clone(),
            presets.tool_sparks.clone(),
            presets.blood_puff_for(quality),
            presets.blood_droplets.clone(),
            presets.gib_burst_for(quality),
            fx.impact_dust.clone(),
            fx.impact_dirt.clone(),
            fx.impact_wood.clone(),
            fx.impact_snow.clone(),
            fx.impact_glass.clone(),
            fx.debris_tinted.clone(),
            fx.shockwave.clone(),
            fx.blast_dirt.clone(),
            fx.rocket_trail.clone(),
            fx.bubbles.clone(),
            fx.blood_trail.clone(),
            fx.water_spray.clone(),
            fx.water_column.clone(),
            fx.water_mist.clone(),
            fx.water_drips.clone(),
        ]);
        if soft_depth_active {
            handles.extend([
                presets.explosion_fireball_soft_depth.clone(),
                presets.flamethrower_jet_soft_depth.clone(),
                if quality.soft_particles_enabled() {
                    presets.smoke_covert_enhanced_soft_depth.clone()
                } else {
                    presets.smoke_covert_classic_soft_depth.clone()
                },
                presets.smoke_burning_tank_soft_depth.clone(),
                fx.blast_smoke_soft_depth.clone(),
                fx.smoke_puff_soft_depth.clone(),
                fx.smoke_column_soft_depth.clone(),
                fx.smoker_soft_depth.clone(),
                fx.pyro_smoke_soft_depth.clone(),
                fx.fire_soft_depth.clone(),
                fx.flame_stream_soft_depth.clone(),
            ]);
        } else {
            handles.extend([
                presets.fireball_for(quality),
                presets.flamethrower_for(quality),
                if quality.soft_particles_enabled() {
                    presets.smoke_covert_enhanced.clone()
                } else {
                    presets.smoke_covert_classic.clone()
                },
                presets.smoke_burning_tank.clone(),
                fx.blast_smoke.clone(),
                fx.smoke_puff.clone(),
                fx.smoke_column.clone(),
                fx.smoker.clone(),
                fx.pyro_smoke.clone(),
                fx.fire.clone(),
                fx.flame_stream.clone(),
            ]);
        }
    }
    if let Some(weather) = hanabi.weather_assets.as_deref() {
        match hanabi
            .weather_config
            .as_deref()
            .map_or(WeatherKind::None, |c| c.kind)
        {
            WeatherKind::Rain => {
                handles.push(weather.rain_effect.clone());
                handles.push(weather.rain_splash.clone());
            }
            WeatherKind::Snow => {
                handles.push(weather.snow_effect.clone());
            }
            WeatherKind::None => {}
        }
    }

    let dormant = SpawnerSettings::once(0.0.into());
    let mut seen: HashSet<AssetId<EffectAsset>> = HashSet::new();
    let mut spawned = 0usize;
    for handle in handles {
        if !seen.insert(handle.id()) {
            continue;
        }
        let Some(asset) = effect_assets.get(&handle) else {
            continue;
        };
        let slots = &asset.module().texture_layout().layout;
        let mut material_images = Vec::with_capacity(slots.len());
        let mut all_slots_resolved = true;
        for slot in slots {
            let Some(img) = resolve_hanabi_slot_image(
                &slot.name,
                hanabi.vfx_presets.as_deref(),
                hanabi.soft_depth.as_deref(),
                weather_ceiling,
            ) else {
                all_slots_resolved = false;
                break;
            };
            if let Some(images) = hanabi.images.as_deref()
                && !images.contains(&img)
            {
                all_slots_resolved = false;
                break;
            }
            material_images.push(img);
        }
        if !all_slots_resolved {
            continue;
        }

        let mut ec = commands.spawn((
            Name::new("PipelineWarmupMap"),
            PipelineWarmupProxy,
            ParticleEffect::new(handle),
            EffectSpawner::new(&dormant).with_active(false),
            Transform::IDENTITY,
            Visibility::Inherited,
            NoFrustumCulling,
            RenderLayers::layer(0),
        ));
        if !asset.properties().is_empty() {
            ec.insert(EffectProperties::default());
        }
        if !material_images.is_empty() {
            ec.insert(EffectMaterial {
                images: material_images,
            });
        }
        spawned += 1;
    }
    spawned
}

/// Phase 2 (`PostUpdate`, before visibility propagation): on the frame a new BSP commits, spawn
/// one zero-area degenerate proxy per unique [`MapPipelineSignature`] across the entire map plus
/// dormant `bevy_hanabi` VFX proxies so out-of-frustum / combat pipelines compile during the
/// loading screen instead of popping in or hitching mid-combat (#320, #348).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_map_pipeline_warmup_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    map_load: Res<MapLoadState>,
    map_fog: Option<Res<MapFogSettings>>,
    pipelines_ready: Res<RenderPipelinesReady>,
    mut state: ResMut<PipelineWarmupState>,
    mut meshes: ResMut<Assets<Mesh>>,
    q3_materials: Res<Assets<Q3EnhancedMaterial>>,
    existing_proxies: Query<Entity, With<PipelineWarmupProxy>>,
    cameras: MapWarmupCameras,
    hanabi: HanabiWarmupAssets,
    post_pass: PostPassWarmupInputs,
    scene_meshes: Query<
        (
            &Mesh3d,
            &MeshMaterial3d<Q3EnhancedMaterial>,
            Option<&Lightmap>,
            Has<NotShadowCaster>,
        ),
        Without<PipelineWarmupProxy>,
    >,
) {
    let bsp_ptr = loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);

    // If the world was unloaded or a map load aborted, drop any leftover warmup proxies,
    // placeholder fog, and placeholder IBL (#348).
    if bsp_ptr.is_none() && !map_load.is_loading() {
        for cam in &cameras.placeholder_fog {
            commands
                .entity(cam)
                .remove::<(WarmupPlaceholderFog, DistanceFog)>();
        }
        for cam in &cameras.placeholder_ibl {
            commands
                .entity(cam)
                .remove::<(WarmupPlaceholderIbl, EnvironmentMapLight)>();
        }
        if state.canonical_active || state.map_proxies_active || state.last_bsp_ptr.is_some() {
            for entity in &existing_proxies {
                commands.entity(entity).try_despawn();
            }
            state.canonical_active = false;
            state.map_proxies_active = false;
            state.last_bsp_ptr = None;
            state.active_3d_frames = 0;
            state.map_proxy_age_frames = 0;
        }
        return;
    }

    // New map committed: replace Phase-1 canonical proxies with Phase-2 exact map-wide proxies.
    if bsp_ptr.is_some() && bsp_ptr != state.last_bsp_ptr {
        state.last_bsp_ptr = bsp_ptr;
        state.canonical_active = false;
        // Maps with liquids keep the placeholder as their inert fog (`inert_distance_fog`) so
        // diving underwater never recompiles the world without / with `DISTANCE_FOG`.
        let map_has_fog = map_fog.as_deref().is_some_and(|f| f.fog.is_some())
            || post_pass.fog_state.as_deref().is_some_and(|f| f.has_liquid);
        for cam in &cameras.placeholder_fog {
            if map_has_fog {
                commands.entity(cam).remove::<WarmupPlaceholderFog>();
            } else {
                commands
                    .entity(cam)
                    .remove::<(WarmupPlaceholderFog, DistanceFog)>();
            }
        }
        for entity in &existing_proxies {
            commands.entity(entity).try_despawn();
        }

        let mut seen: HashSet<MapPipelineSignature> = HashSet::new();
        let mut spawned = 0usize;
        for (mesh3d, mat3d, lightmap, not_shadow_caster) in &scene_meshes {
            let Some(mesh) = meshes.get(&mesh3d.0) else {
                continue;
            };
            let Some(mat) = q3_materials.get(&mat3d.0) else {
                continue;
            };
            let has_uv1 = mesh.attribute(Mesh::ATTRIBUTE_UV_1).is_some();
            let has_color = mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some();
            let has_tangent = mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some();
            let has_sway = mesh.attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT).is_some();
            let mut standard_key = StandardMaterialKey::from(&mat.base);
            if !has_tangent {
                standard_key.remove(StandardMaterialKey::NORMAL_MAP);
            }
            let sig = MapPipelineSignature {
                has_uv1,
                has_color,
                has_tangent,
                has_sway,
                has_lightmap: lightmap.is_some(),
                casts_shadows: !not_shadow_caster,
                alpha_mode: alpha_mode_discriminant(mat.base.alpha_mode),
                standard_key,
                q3_key: Q3EnhancedKey::from(&mat.extension),
            };
            if !seen.insert(sig) {
                continue;
            }
            let proxy_mesh = if has_sway {
                state.sway_degenerate_mesh(&mut meshes, has_uv1, has_color, has_tangent)
            } else {
                state.degenerate_mesh(&mut meshes, has_uv1, has_color, has_tangent)
            };
            let mut ec = commands.spawn((
                Name::new("PipelineWarmupMap"),
                PipelineWarmupProxy,
                Mesh3d(proxy_mesh),
                MeshMaterial3d(mat3d.0.clone()),
                Transform::IDENTITY,
                Visibility::Inherited,
                NoFrustumCulling,
                RenderLayers::layer(0),
            ));
            if not_shadow_caster {
                ec.insert(NotShadowCaster);
            }
            if let Some(lm) = lightmap {
                ec.insert(lm.clone());
            }
            spawned += 1;
        }

        let vfx_spawned = spawn_hanabi_warmup_proxies(&mut commands, &hanabi);

        // Warm the underwater lens-ripple post-process shader on the commit frame with a
        // zero-strength visual no-op while the opaque loading screen covers the view (#348).
        // `sync_underwater_lens_ripple_system` removes it automatically on the next frame if the
        // camera isn't submerged. (`ContactShadowsSettings` requires `ViewPrepassTextures` and
        // already attaches/warms automatically on the active primary camera via
        // `sync_contact_shadows_system` whenever enabled.)
        let occluded = post_pass
            .occlusion
            .as_deref()
            .is_some_and(WorldViewOcclusion::is_occluded);
        if occluded
            && let Some(settings) = post_pass.settings.as_deref()
            && settings.water_quality() > 0.0
        {
            for (cam_entity, cam, has_ripple) in &cameras.primary {
                if cam.is_active && !has_ripple {
                    commands
                        .entity(cam_entity)
                        .insert(UnderwaterLensRipple::warmup_noop());
                }
            }
        }

        state.map_proxies_active = spawned > 0 || vfx_spawned > 0;
        state.map_proxy_age_frames = 0;
        state.active_3d_frames = 0;
        state.last_counted_render_frame = pipelines_ready.frames_rendered();
        tracing::debug!(
            unique_pipelines = spawned,
            hanabi_proxies = vfx_spawned,
            "spawned map-wide pipeline warmup proxies"
        );
        return;
    }

    // Despawn Phase-2 proxies only after enough render frames executed with an active primary
    // `Camera3d` and the pipeline cache reports idle (#348).
    if state.map_proxies_active {
        let has_active_3d_camera = cameras.primary.iter().any(|(_, cam, _)| cam.is_active);
        let render_frame = pipelines_ready.frames_rendered();
        if has_active_3d_camera {
            state.map_proxy_age_frames = state.map_proxy_age_frames.saturating_add(1);
            if render_frame > state.last_counted_render_frame {
                let delta = (render_frame - state.last_counted_render_frame)
                    .min(u64::from(u32::MAX)) as u32;
                state.active_3d_frames = state.active_3d_frames.saturating_add(delta);
                state.last_counted_render_frame = render_frame;
            }
        } else {
            // Do not count UI-only render frames where no 3D camera extracted the proxies.
            state.last_counted_render_frame = render_frame;
        }
        let ready = has_active_3d_camera
            && u64::from(state.active_3d_frames) >= MIN_RENDER_FRAMES_BEFORE_CLEANUP
            && pipelines_ready.is_ready();
        if ready || state.map_proxy_age_frames >= MAX_WARMUP_PROXY_FRAMES {
            for entity in &existing_proxies {
                commands.entity(entity).try_despawn();
            }
            state.map_proxies_active = false;
        }
    }
}

/// Registers [`RenderPipelinesReady`], [`PipelineWarmupState`], and the render-world pipeline
/// readiness tracker.
pub struct PipelineWarmupPlugin;

impl Plugin for PipelineWarmupPlugin {
    fn build(&self, app: &mut App) {
        let ready = RenderPipelinesReady::default();
        app.insert_resource(ready.clone())
            .init_resource::<PipelineWarmupState>();
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.insert_resource(ready).add_systems(
                Render,
                track_render_pipelines_system.in_set(RenderSystems::Cleanup),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_pipelines_ready_defaults_to_ready() {
        let ready = RenderPipelinesReady::default();
        assert!(ready.is_ready());
        assert_eq!(ready.frames_rendered(), 0);
    }

    #[test]
    fn preallocated_ibl_targets_match_generator_cubemap_descriptors() {
        let mut images = Assets::<Image>::default();
        let mut state = PipelineWarmupState::default();
        let (diffuse_h, specular_h) = state.ensure_ibl_targets(&mut images);
        let diffuse = images.get(&diffuse_h).expect("diffuse cubemap");
        let specular = images.get(&specular_h).expect("specular cubemap");

        assert_eq!(diffuse.texture_descriptor.size.width, 32);
        assert_eq!(diffuse.texture_descriptor.size.height, 32);
        assert_eq!(diffuse.texture_descriptor.size.depth_or_array_layers, 6);
        assert_eq!(
            diffuse.texture_descriptor.format,
            TextureFormat::Rgba16Float
        );
        assert_eq!(
            diffuse
                .texture_view_descriptor
                .as_ref()
                .and_then(|v| v.dimension),
            Some(TextureViewDimension::Cube)
        );

        let expected_size = IBL_CUBEMAP_FACE_SIZE;
        assert_eq!(specular.texture_descriptor.size.width, expected_size);
        assert_eq!(specular.texture_descriptor.size.depth_or_array_layers, 6);
        let expected_mips = 32 - expected_size.leading_zeros();
        assert_eq!(specular.texture_descriptor.mip_level_count, expected_mips);
        assert!(specular.data.is_none());
        assert_eq!(
            specular
                .texture_view_descriptor
                .as_ref()
                .and_then(|v| v.mip_level_count),
            Some(expected_mips)
        );
    }

    #[test]
    fn degenerate_meshes_are_cached_per_attribute_mask() {
        let mut meshes = Assets::<Mesh>::default();
        let mut state = PipelineWarmupState::default();
        let a = state.degenerate_mesh(&mut meshes, true, true, true);
        let b = state.degenerate_mesh(&mut meshes, true, true, true);
        let c = state.degenerate_mesh(&mut meshes, false, true, false);
        assert_eq!(a, b);
        assert_ne!(a, c);
        let mesh_a = meshes.get(&a).expect("mesh a");
        assert!(mesh_a.attribute(Mesh::ATTRIBUTE_UV_1).is_some());
        assert!(mesh_a.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        assert!(mesh_a.attribute(Mesh::ATTRIBUTE_TANGENT).is_some());
        let mesh_c = meshes.get(&c).expect("mesh c");
        assert!(mesh_c.attribute(Mesh::ATTRIBUTE_UV_1).is_none());
        assert!(mesh_c.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        assert!(mesh_c.attribute(Mesh::ATTRIBUTE_TANGENT).is_none());
    }

    #[test]
    fn abort_cleans_up_placeholder_ibl_and_inactive_camera_does_not_finish_warmup() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<MapLoadState>()
            .init_resource::<RenderPipelinesReady>()
            .init_resource::<PipelineWarmupState>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .add_systems(Update, spawn_map_pipeline_warmup_system);

        // Abort path removes both placeholder fog and placeholder IBL (#348).
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Camera {
                    is_active: false,
                    ..default()
                },
                WarmupPlaceholderFog,
                DistanceFog::default(),
                WarmupPlaceholderIbl,
                EnvironmentMapLight::default(),
            ))
            .id();
        app.update();
        assert!(app.world().get::<WarmupPlaceholderFog>(cam).is_none());
        assert!(app.world().get::<DistanceFog>(cam).is_none());
        assert!(app.world().get::<WarmupPlaceholderIbl>(cam).is_none());
        assert!(app.world().get::<EnvironmentMapLight>(cam).is_none());

        // With an active Phase-2 proxy and an inactive Camera3d, render frames advancing must not
        // despawn warmup proxies until a primary Camera3d is actually active (#348).
        let proxy = app.world_mut().spawn(PipelineWarmupProxy).id();
        let bsp = Arc::new(etgold_bsp::BspMap {
            header: etgold_bsp::BspHeader {
                magic: etgold_bsp::BSP_MAGIC,
                version: etgold_bsp::BSP_VERSION,
                lumps: [etgold_bsp::LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; etgold_bsp::LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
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
            light_grid: etgold_bsp::LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::splat(64.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: etgold_bsp::BspVisData::default(),
        });
        let ptr = Arc::as_ptr(&bsp) as usize;
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(bsp);
        {
            let mut st = app.world_mut().resource_mut::<PipelineWarmupState>();
            st.last_bsp_ptr = Some(ptr);
            st.map_proxies_active = true;
            st.active_3d_frames = 0;
            st.last_counted_render_frame = 0;
        }
        let ready = app.world().resource::<RenderPipelinesReady>().clone();
        ready.frames_rendered.store(10, Ordering::Relaxed);
        app.update();
        assert!(app.world().get_entity(proxy).is_ok());
        assert!(
            app.world()
                .resource::<PipelineWarmupState>()
                .map_proxies_active
        );

        // Activating the primary Camera3d lets active_3d_frames count and finish warmup cleanly.
        app.world_mut().get_mut::<Camera>(cam).unwrap().is_active = true;
        ready.frames_rendered.store(12, Ordering::Relaxed);
        app.update();
        assert!(app.world().get_entity(proxy).is_err());
        assert!(
            !app.world()
                .resource::<PipelineWarmupState>()
                .map_proxies_active
        );
    }
}
