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

use std::collections::{HashMap, HashSet};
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
    Extent3d, Face, PipelineCache, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};
use bevy::render::{Render, RenderApp, RenderSystems};

use super::bsp_loader::{LoadedMapAssets, MapLoadState};
use super::fog::inert_distance_fog;
use super::light_beams::LightBeamMaterial;
use super::lighting::SUN_SHADOW_CASTER_LAYER;
use super::material::{
    Q3_EXP_POM, Q3_FLAG_IS_WATER, Q3EnhancedExtension, Q3EnhancedKey, Q3EnhancedMaterial,
    Q3EnhancedUniform,
};
use super::occlusion::WorldViewOcclusion;
use super::presets::{RenderSettings, VisualPreset};
use super::shader_remap::ShaderRemapState;
use super::sky::{SKY_MAIN_LAYER, SkyMaterial, SkyPortalCamera};
use super::visual_lab::underwater::UnderwaterLensRipple;
use super::visual_lab::{ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, IBL_CUBEMAP_FACE_SIZE, VisualLabConfig};
use crate::roq::CinematicPlayerState;
use crate::vfx::particles::VfxQuality;

mod hanabi;

use hanabi::{HanabiWarmupAssets, hanabi_combat_key, spawn_hanabi_warmup_proxies};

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
    /// Cached degenerate 3-vertex meshes indexed by
    /// `uv1 | (color << 1) | (tangent << 2) | (sway << 3)`; `sway` meshes carry the foliage sway
    /// weight attribute (`#195`), whose pipelines run the sway vertex stage.
    degenerate_meshes: [Option<Handle<Mesh>>; 16],
    /// Cached degenerate sky mesh (`POSITION + NORMAL`).
    sky_mesh: Option<Handle<Mesh>>,
    /// Cached degenerate shadow-caster mesh (`POSITION` only).
    shadow_mesh: Option<Handle<Mesh>>,
    /// Whether Phase-1 canonical proxies are currently active for the in-flight map load.
    canonical_active: bool,
    /// Preset for which front-end startup warmup already completed (runs once per preset).
    startup_done_preset: Option<VisualPreset>,
    /// `true` during the 1-frame GPU upload wait for placeholder IBL cubemaps on startup warmup.
    startup_waiting_ibl: bool,
    /// `true` while front-end startup warmup proxies are alive behind the menu.
    startup_active: bool,
    /// Completed render frames observed while startup warmup had an active primary `Camera3d`.
    startup_active_3d_frames: u32,
    /// Last `RenderPipelinesReady::frames_rendered()` observed during startup warmup.
    startup_last_counted_render_frame: u64,
    /// Main-world frame counter since startup warmup proxies spawned.
    startup_age_frames: u32,
    /// Last `(VfxQuality, soft_depth_active)` for which combat `bevy_hanabi` effects were warmed.
    hanabi_combat_warmed: Option<(VfxQuality, bool)>,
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
    /// `true` while front-end startup warmup (on menus before any map loads) needs the primary
    /// `Camera3d` active beneath the opaque UI overlay.
    #[must_use]
    pub const fn is_startup_warming(&self) -> bool {
        self.startup_active || self.startup_waiting_ibl
    }

    /// `true` while Phase-2 map-wide pipeline warmup proxies are compiling, or when a newly
    /// committed BSP has not yet spawned its Phase-2 proxies (#320).
    #[must_use]
    pub fn is_map_warmup_pending(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        self.map_proxies_active || (loaded_bsp_ptr.is_some() && loaded_bsp_ptr != self.last_bsp_ptr)
    }

    /// `true` when either startup warmup or Phase-2 map warmup needs the primary `Camera3d`
    /// active beneath an opaque screen.
    #[must_use]
    pub fn needs_primary_camera(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        self.is_startup_warming() || self.is_map_warmup_pending(loaded_bsp_ptr)
    }

    /// `true` when Phase-2 warmup for a committed map needs the map's [`SkyPortalCamera`] active
    /// behind the loading screen so portal pipelines compile before `InGame`.
    #[must_use]
    pub fn needs_sky_portal_camera(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        loaded_bsp_ptr.is_some() && self.is_map_warmup_pending(loaded_bsp_ptr)
    }

    #[cfg(test)]
    pub(crate) fn set_map_proxies_active_for_test(&mut self, active: bool) {
        self.map_proxies_active = active;
    }

    #[cfg(test)]
    pub(crate) fn set_startup_active_for_test(&mut self, active: bool) {
        self.startup_active = active;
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

    fn degenerate_mesh(
        &mut self,
        meshes: &mut Assets<Mesh>,
        has_uv1: bool,
        has_color: bool,
        has_tangent: bool,
        has_sway: bool,
    ) -> Handle<Mesh> {
        let idx = usize::from(has_uv1)
            | (usize::from(has_color) << 1)
            | (usize::from(has_tangent) << 2)
            | (usize::from(has_sway) << 3);
        self.degenerate_meshes[idx]
            .get_or_insert_with(|| {
                let mesh = degenerate_proxy_mesh(has_uv1, has_color, has_tangent);
                meshes.add(if has_sway {
                    mesh.with_inserted_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, vec![0.0_f32; 3])
                } else {
                    mesh
                })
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

/// 1×1 placeholder image cached in `slot`.
fn cached_pixel_image(
    slot: &mut Option<Handle<Image>>,
    images: &mut Assets<Image>,
    rgba: [u8; 4],
    format: TextureFormat,
) -> Handle<Image> {
    slot.get_or_insert_with(|| {
        images.add(Image::new_fill(
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &rgba,
            format,
            RenderAssetUsages::RENDER_WORLD,
        ))
    })
    .clone()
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

/// Asset storages used by [`prepare_canonical_pipeline_warmup_system`].
#[derive(SystemParam)]
pub struct CanonicalWarmupAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    images: ResMut<'w, Assets<Image>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    sky_materials: ResMut<'w, Assets<SkyMaterial>>,
    beam_materials: Option<ResMut<'w, Assets<LightBeamMaterial>>>,
}

/// Front-end / map-load context read by [`prepare_canonical_pipeline_warmup_system`].
#[derive(SystemParam)]
pub struct CanonicalWarmupContext<'w> {
    map_load: Res<'w, MapLoadState>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    settings: Res<'w, RenderSettings>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    cinematic: Option<Res<'w, CinematicPlayerState>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
    pipelines_ready: Res<'w, RenderPipelinesReady>,
}

/// Phase 1 (`Update`, after map-load start & camera setup): warms core `Q3EnhancedMaterial`,
/// `SkyMaterial`, shadow-caster, `LightBeamMaterial`, and combat `bevy_hanabi` pipelines both:
///
/// - **At startup on front-end menus** (once per [`VisualPreset`], whenever a real render world is
///   running and no RoQ cinematic is playing), compiling the bulk of shaders while the player is
///   in the menu / server browser / downloads.
/// - **During a background map load** ([`MapLoadState::is_loading`]), filling in any remaining
///   canonical permutations in parallel with CPU BSP/texture loading.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn prepare_canonical_pipeline_warmup_system(
    mut commands: Commands,
    ctx: CanonicalWarmupContext,
    mut state: ResMut<PipelineWarmupState>,
    mut assets: CanonicalWarmupAssets,
    hanabi: HanabiWarmupAssets,
    cameras: Query<
        (
            Entity,
            Has<EnvironmentMapLight>,
            Has<GeneratedEnvironmentMapLight>,
            Has<DistanceFog>,
            Has<UnderwaterLensRipple>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
) {
    let map_loading = ctx.map_load.is_loading();
    let has_loaded_map = ctx.loaded_map.as_deref().is_some_and(|m| m.bsp.is_some());
    let cinematic_playing = ctx
        .cinematic
        .as_deref()
        .is_some_and(CinematicPlayerState::is_playing);
    let startup_trigger = !map_loading
        && !has_loaded_map
        && !cinematic_playing
        && ctx.pipelines_ready.frames_rendered() > 0
        && state.startup_done_preset != Some(ctx.settings.preset);

    if !map_loading && !startup_trigger {
        return;
    }

    // Ensure `ENVIRONMENT_MAP` and invariant `DISTANCE_FOG` match the target preset's camera state
    // before spawning canonical warmup proxies so every compiled shader is a 100% cache hit on map
    // commit (no need to wait for a per-map `fog_hint` since `DistanceFog` is invariant across
    // maps).
    let eff = ctx
        .visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(ctx.settings.preset, ctx.map_load.loading_map()))
        .unwrap_or_default();
    let mut just_attached_ibl = false;
    for (cam_entity, has_env, has_gen_env, has_fog, _has_ripple) in &cameras {
        if eff.ibl && !has_env && !has_gen_env {
            let (diffuse_map, specular_map) = state.ensure_ibl_targets(&mut assets.images);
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
        if !has_fog {
            commands.entity(cam_entity).insert(inert_distance_fog());
        }
    }
    if just_attached_ibl {
        // Wait 1 render frame so `RenderAssetPlugin<GpuImage>` uploads the cubemap targets into
        // `RenderAssets<GpuImage>` before canonical proxies specialize; otherwise Frame 1 would
        // compile without `ENVIRONMENT_MAP` and Frame 2 would recompile with it.
        state.ibl_ready_render_frame = ctx.pipelines_ready.frames_rendered() + 1;
        if startup_trigger {
            state.startup_waiting_ibl = true;
        }
        return;
    }
    if eff.ibl
        && state.ibl_ready_render_frame > 0
        && ctx.pipelines_ready.frames_rendered() < state.ibl_ready_render_frame
    {
        if startup_trigger {
            state.startup_waiting_ibl = true;
        }
        return;
    }
    state.startup_waiting_ibl = false;

    if map_loading {
        if state.canonical_active {
            return;
        }
        // If startup warmup proxies are still alive when a map load starts, promote them directly
        // into Phase-1 canonical proxies instead of spawning duplicates.
        if state.startup_active {
            state.startup_active = false;
            state.canonical_active = true;
            return;
        }
        state.canonical_active = true;
    } else {
        if state.startup_active {
            return;
        }
        state.startup_active = true;
        state.startup_active_3d_frames = 0;
        state.startup_age_frames = 0;
        state.startup_last_counted_render_frame = ctx.pipelines_ready.frames_rendered();
    }

    let white = cached_pixel_image(
        &mut state.white_srgb,
        &mut assets.images,
        [255; 4],
        TextureFormat::Rgba8UnormSrgb,
    );
    let normal = cached_pixel_image(
        &mut state.flat_normal,
        &mut assets.images,
        [128, 128, 255, 255],
        TextureFormat::Rgba8Unorm,
    );
    let roughness = cached_pixel_image(
        &mut state.flat_roughness,
        &mut assets.images,
        [0, 200, 0, 255],
        TextureFormat::Rgba8Unorm,
    );
    let height = cached_pixel_image(
        &mut state.flat_height,
        &mut assets.images,
        [128, 128, 128, 255],
        TextureFormat::Rgba8Unorm,
    );
    let want_pbr = ctx.settings.profile().procedural_normals;

    let make_q3 = |alpha_mode: AlphaMode,
                   cull_mode: Option<Face>,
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
                // Matches real `Q3EnhancedMaterial`s (`material/build.rs`), which route global fog
                // through `Q3_FLAG_GLOBAL_FOG` in `q3_enhanced.wgsl`.
                fog_enabled: false,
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
                global_scene_texture: Some(super::material::Q3_GLOBAL_SCENE_TEXTURE_HANDLE),
            },
        }
    };

    let mut multi_layer_mat = make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, want_pbr);
    multi_layer_mat.extension.params.light_params.y = 1.0;

    let water_unlit = ctx.settings.water_quality() <= 0.05;
    let mut water_mat = make_q3(AlphaMode::Blend, None, true, water_unlit, false);
    water_mat.extension.params.flags |= Q3_FLAG_IS_WATER;
    if !water_unlit {
        water_mat.base.specular_transmission = 1.0;
    }

    // Core world & model permutations present in nearly every ET map (every world batch & `.md3`
    // model shares `VERTEX_COLORS`, collapsing all non-vertex-color duplicates):
    // 1. Opaque lightmapped wall (UV_1 + COLOR + PBR tangents on ET Gold)
    // 2. Multi-stage lightmapped wall / terrain (`Q3_MULTI_LAYER`)
    // 3. Opaque unlit / vertex-lit / MD3 props (COLOR)
    // 4. Opaque PBR-lit dynamic model / character / weapon (COLOR + tangents on ET Gold)
    // 5. Alpha-masked double-sided grates / foliage (MAY_DISCARD + COLOR, casts shadows so both
    //    forward AND prepass/shadow shaders compile upfront)
    // 6. Alpha-masked swaying foliage (MAY_DISCARD + COLOR + sway, warms `q3_foliage_sway.wgsl`)
    // 7. Alpha-blended decals / glass (Blend + COLOR)
    // 8. Reflective / refractive water (`Q3_WATER`, Blend + COLOR)
    // 9. Additive glow / coronas / light shafts (Add + COLOR)
    // 10. (Optional) POM opaque lightmapped wall (`Q3_POM`, when Visual Lab POM is enabled)
    let mut specs = vec![
        (
            true,
            true,
            want_pbr,
            false,
            true,
            false,
            make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, want_pbr),
        ),
        (true, true, want_pbr, false, true, false, multi_layer_mat),
        (
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(AlphaMode::Opaque, Some(Face::Back), false, true, false),
        ),
        (
            false,
            true,
            want_pbr,
            false,
            false,
            true,
            make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, want_pbr),
        ),
        (
            false,
            true,
            false,
            false,
            false,
            true,
            make_q3(AlphaMode::Mask(0.5), None, true, true, false),
        ),
        (
            false,
            true,
            false,
            eff.foliage,
            false,
            true,
            make_q3(AlphaMode::Mask(0.5), None, true, false, false),
        ),
        (
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(AlphaMode::Blend, Some(Face::Back), false, true, false),
        ),
        (false, true, false, false, false, false, water_mat),
        (
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(AlphaMode::Add, None, true, true, false),
        ),
    ];
    if want_pbr && eff.pom {
        let mut pom_mat = make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, true);
        pom_mat.extension.params.exp_info.x = Q3_EXP_POM;
        specs.push((true, true, true, false, true, false, pom_mat));
    }

    for (has_uv1, has_color, has_tangent, has_sway, has_lm, casts_shadows, mat) in specs {
        let mesh = state.degenerate_mesh(
            &mut assets.meshes,
            has_uv1,
            has_color,
            has_tangent,
            has_sway,
        );
        let material = assets.q3_materials.add(mat);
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
    let sky_mesh = state.sky_mesh(&mut assets.meshes);
    let sky_mat = assets.sky_materials.add(SkyMaterial::default());
    commands.spawn((
        Name::new("PipelineWarmupSky"),
        PipelineWarmupProxy,
        Mesh3d(sky_mesh.clone()),
        MeshMaterial3d(sky_mat),
        Transform::IDENTITY,
        Visibility::Inherited,
        NoFrustumCulling,
        NotShadowCaster,
        NotShadowReceiver,
        RenderLayers::layer(SKY_MAIN_LAYER),
    ));

    // Volumetric light beam warmup proxy (ET Gold preset).
    if ctx.settings.preset == VisualPreset::EtGold
        && let Some(beam_materials) = assets.beam_materials.as_deref_mut()
    {
        let beam_mat = beam_materials.add(LightBeamMaterial::default());
        commands.spawn((
            Name::new("PipelineWarmupLightBeam"),
            PipelineWarmupProxy,
            Mesh3d(sky_mesh),
            MeshMaterial3d(beam_mat),
            Transform::IDENTITY,
            Visibility::Inherited,
            NoFrustumCulling,
            NotShadowCaster,
            NotShadowReceiver,
            RenderLayers::layer(0),
        ));
    }

    // Merged depth-only sun shadow caster warmup proxy (matches two-sided `SunShadowCasterBatch`).
    let shadow_mesh = state.shadow_mesh(&mut assets.meshes);
    let shadow_mat = assets.std_materials.add(StandardMaterial {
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

    // Warm dormant `bevy_hanabi` combat VFX effects upfront (during startup on the Main Menu or
    // Phase-1 map load) so Phase 2 doesn't compile ~25 effect shaders after the map commits.
    let combat_key = hanabi_combat_key(&hanabi);
    if state.hanabi_combat_warmed != Some(combat_key) {
        let imgs = Some(&*assets.images);
        let vfx_spawned = spawn_hanabi_warmup_proxies(&mut commands, &hanabi, imgs, true, false);
        if vfx_spawned > 0 {
            state.hanabi_combat_warmed = Some(combat_key);
        }
    }

    // Warm the underwater lens-ripple post-process pass while occluded behind the menu/loading
    // screen so it doesn't stall on the first map commit.
    let occluded = ctx
        .occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    if occluded && ctx.settings.water_quality() > 0.0 {
        for (cam_entity, _, _, _, has_ripple) in &cameras {
            if !has_ripple {
                commands
                    .entity(cam_entity)
                    .insert(UnderwaterLensRipple::warmup_noop());
            }
        }
    }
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

/// Optional render-settings / occlusion resources for post-process warmup (#348).
#[derive(SystemParam)]
pub struct PostPassWarmupInputs<'w> {
    settings: Option<Res<'w, RenderSettings>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
}

/// Optional shader-remap and image resources for warming pre-built `.script` remap targets (#98).
#[derive(SystemParam)]
pub struct RemapWarmupInputs<'w> {
    shader_remaps: Option<Res<'w, ShaderRemapState>>,
    images: Option<ResMut<'w, Assets<Image>>>,
}

/// Vertex layout and optional lightmap sampled from a scene mesh whose shader is targeted by a
/// `.script` `remapshader` command (#98).
#[derive(Clone)]
struct RemapSourceLayout {
    has_uv1: bool,
    has_color: bool,
    has_tangent: bool,
    has_sway: bool,
    lightmap: Option<Lightmap>,
}

impl RemapSourceLayout {
    fn key(&self) -> (bool, bool, bool, bool, bool) {
        (
            self.has_uv1,
            self.has_color,
            self.has_tangent,
            self.has_sway,
            self.lightmap.is_some(),
        )
    }
}

/// Spawns one zero-area warmup proxy if `sig` has not yet been seen, returning `true` when a new
/// proxy was spawned.
#[allow(clippy::too_many_arguments)]
fn spawn_unique_map_warmup_proxy(
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    meshes: &mut Assets<Mesh>,
    seen: &mut HashSet<MapPipelineSignature>,
    mat_handle: &Handle<Q3EnhancedMaterial>,
    mat: &Q3EnhancedMaterial,
    has_uv1: bool,
    has_color: bool,
    has_tangent: bool,
    has_sway: bool,
    lightmap: Option<&Lightmap>,
    not_shadow_caster: bool,
) -> bool {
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
        return false;
    }
    let proxy_mesh = state.degenerate_mesh(meshes, has_uv1, has_color, has_tangent, has_sway);
    let mut ec = commands.spawn((
        Name::new("PipelineWarmupMap"),
        PipelineWarmupProxy,
        Mesh3d(proxy_mesh),
        MeshMaterial3d(mat_handle.clone()),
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
    true
}

/// Phase 2 (`PostUpdate`, before visibility propagation): on the frame a new BSP commits, spawn
/// one zero-area degenerate proxy per unique [`MapPipelineSignature`] across the entire map (plus
/// pre-built `.script` `remapshader` target materials, #98) and any un-warmed `bevy_hanabi` VFX
/// proxies so out-of-frustum / objective / combat pipelines compile during the loading screen
/// instead of popping in or hitching mid-combat (#320, #348). Also retires startup front-end
/// warmup proxies once the render world reports idle.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_map_pipeline_warmup_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    map_load: Res<MapLoadState>,
    pipelines_ready: Res<RenderPipelinesReady>,
    mut state: ResMut<PipelineWarmupState>,
    mut meshes: ResMut<Assets<Mesh>>,
    q3_materials: Res<Assets<Q3EnhancedMaterial>>,
    existing_proxies: Query<Entity, With<PipelineWarmupProxy>>,
    cameras: MapWarmupCameras,
    hanabi: HanabiWarmupAssets,
    post_pass: PostPassWarmupInputs,
    mut remap_inputs: RemapWarmupInputs,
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

    // No map loaded and no background load in flight: either finish front-end startup warmup once
    // pipelines settle, or clean up after an aborted load / return to menu (#348).
    if bsp_ptr.is_none() && !map_load.is_loading() {
        if state.startup_active {
            let has_active_3d_camera = cameras.primary.iter().any(|(_, cam, _)| cam.is_active);
            let render_frame = pipelines_ready.frames_rendered();
            if has_active_3d_camera {
                state.startup_age_frames = state.startup_age_frames.saturating_add(1);
                if render_frame > state.startup_last_counted_render_frame {
                    let delta = (render_frame - state.startup_last_counted_render_frame)
                        .min(u64::from(u32::MAX)) as u32;
                    state.startup_active_3d_frames =
                        state.startup_active_3d_frames.saturating_add(delta);
                    state.startup_last_counted_render_frame = render_frame;
                }
            } else {
                state.startup_last_counted_render_frame = render_frame;
            }
            let ready = has_active_3d_camera
                && u64::from(state.startup_active_3d_frames) >= MIN_RENDER_FRAMES_BEFORE_CLEANUP
                && pipelines_ready.is_ready();
            if ready || state.startup_age_frames >= MAX_WARMUP_PROXY_FRAMES {
                for entity in &existing_proxies {
                    commands.entity(entity).try_despawn();
                }
                for cam in &cameras.placeholder_ibl {
                    commands
                        .entity(cam)
                        .remove::<(WarmupPlaceholderIbl, EnvironmentMapLight)>();
                }
                state.startup_active = false;
                state.startup_waiting_ibl = false;
                state.canonical_active = false;
                state.startup_done_preset = post_pass
                    .settings
                    .as_deref()
                    .map(|s| s.preset)
                    .or(Some(VisualPreset::EtGold));
                tracing::debug!(
                    frames = state.startup_active_3d_frames,
                    "completed front-end startup shader pipeline warmup"
                );
            }
            return;
        }
        if state.startup_waiting_ibl {
            return;
        }
        for cam in &cameras.placeholder_fog {
            commands.entity(cam).remove::<WarmupPlaceholderFog>();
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

    // New map committed: replace Phase-1 / startup proxies with Phase-2 exact map-wide proxies.
    if bsp_ptr.is_some() && bsp_ptr != state.last_bsp_ptr {
        state.last_bsp_ptr = bsp_ptr;
        state.canonical_active = false;
        state.startup_active = false;
        state.startup_waiting_ibl = false;
        if let Some(settings) = post_pass.settings.as_deref() {
            state.startup_done_preset = Some(settings.preset);
        }
        for cam in &cameras.placeholder_fog {
            commands.entity(cam).remove::<WarmupPlaceholderFog>();
        }
        for entity in &existing_proxies {
            commands.entity(entity).try_despawn();
        }

        let mut seen: HashSet<MapPipelineSignature> = HashSet::new();
        let mut spawned = 0usize;
        let remap_state = remap_inputs.shader_remaps.as_deref();
        let remap_entries = match remap_state {
            Some(remaps) => remaps.prewarmed_warmup_entries(),
            None => &[],
        };
        let mut tracked_sources: HashMap<(&str, bool), Vec<RemapSourceLayout>> = HashMap::new();
        for entry in remap_entries {
            for src in &entry.source_shaders {
                tracked_sources
                    .entry((src.as_str(), entry.has_lightmap))
                    .or_default();
            }
        }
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
            if spawn_unique_map_warmup_proxy(
                &mut commands,
                &mut state,
                &mut meshes,
                &mut seen,
                &mat3d.0,
                mat,
                has_uv1,
                has_color,
                has_tangent,
                has_sway,
                lightmap,
                not_shadow_caster,
            ) {
                spawned += 1;
            }
            if !tracked_sources.is_empty()
                && let Some((src_shader, src_lm)) =
                    remap_state.and_then(|r| r.material_shader(mat3d.0.id()))
                && let Some(layouts) = tracked_sources.get_mut(&(src_shader, src_lm))
            {
                let layout = RemapSourceLayout {
                    has_uv1,
                    has_color,
                    has_tangent,
                    has_sway,
                    lightmap: lightmap.cloned(),
                };
                if !layouts
                    .iter()
                    .any(|existing| existing.key() == layout.key())
                {
                    layouts.push(layout);
                }
            }
        }

        // Include pre-built `.script` `remapshader` target materials so objective-driven remaps
        // never stall mid-match on an uncompiled pipeline key (#98).
        let mut remap_spawned = 0usize;
        for entry in remap_entries {
            let Some(mat) = q3_materials.get(&entry.material) else {
                continue;
            };
            let not_shadow_caster = !entry.casts_shadows;
            let mut matched_source = false;
            for src in &entry.source_shaders {
                if let Some(layouts) = tracked_sources.get(&(src.as_str(), entry.has_lightmap)) {
                    for layout in layouts {
                        matched_source = true;
                        if spawn_unique_map_warmup_proxy(
                            &mut commands,
                            &mut state,
                            &mut meshes,
                            &mut seen,
                            &entry.material,
                            mat,
                            layout.has_uv1,
                            layout.has_color,
                            layout.has_tangent,
                            layout.has_sway,
                            layout.lightmap.as_ref(),
                            not_shadow_caster,
                        ) {
                            spawned += 1;
                            remap_spawned += 1;
                        }
                    }
                }
            }
            if !matched_source {
                let fallback_lm = if entry.has_lightmap {
                    loaded_map
                        .lightmaps
                        .pages
                        .first()
                        .cloned()
                        .or_else(|| state.white_srgb.clone())
                        .or_else(|| {
                            remap_inputs.images.as_deref_mut().map(|imgs| {
                                cached_pixel_image(
                                    &mut state.white_srgb,
                                    imgs,
                                    [255; 4],
                                    TextureFormat::Rgba8UnormSrgb,
                                )
                            })
                        })
                        .map(|image| Lightmap { image, ..default() })
                } else {
                    None
                };
                let has_uv1 = fallback_lm.is_some();
                let has_tangent = mat.base.normal_map_texture.is_some();
                if spawn_unique_map_warmup_proxy(
                    &mut commands,
                    &mut state,
                    &mut meshes,
                    &mut seen,
                    &entry.material,
                    mat,
                    has_uv1,
                    true,
                    has_tangent,
                    false,
                    fallback_lm.as_ref(),
                    not_shadow_caster,
                ) {
                    spawned += 1;
                    remap_spawned += 1;
                }
            }
        }

        let combat_key = hanabi_combat_key(&hanabi);
        let need_combat = state.hanabi_combat_warmed != Some(combat_key);
        let vfx_spawned = spawn_hanabi_warmup_proxies(
            &mut commands,
            &hanabi,
            remap_inputs.images.as_deref(),
            need_combat,
            true,
        );
        if need_combat && vfx_spawned > 0 {
            state.hanabi_combat_warmed = Some(combat_key);
        }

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
            remap_target_pipelines = remap_spawned,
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
mod tests;
