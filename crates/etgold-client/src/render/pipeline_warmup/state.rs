//! Shared render-pipeline readiness tracking and warmup asset/state caches.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, PipelineCache, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
    TextureViewDimension,
};
use bevy_hanabi::EffectAsset;

use crate::render::material::Q3EnhancedMaterial;
use crate::render::presets::VisualPreset;
use crate::render::visual_lab::{ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, IBL_CUBEMAP_FACE_SIZE};
use crate::vfx::particles::VfxQuality;

/// Safety cap (in frames) before warmup proxies are despawned even if the pipeline cache stays
/// busy (e.g. an unrelated dynamic effect keeps queueing pipelines).
pub(super) const MAX_WARMUP_PROXY_FRAMES: u32 = 300;

/// Minimum number of completed render frames after spawning Phase-2 warmup proxies before we
/// trust [`RenderPipelinesReady::is_ready`] (ensures extraction + queueing ran at least once).
pub(super) const MIN_RENDER_FRAMES_BEFORE_CLEANUP: u64 = 2;

/// Number of front-end startup warmup items spawned per batch so cold shader caches (especially
/// Metal's serial `MTLCompilerConnectionQueue`) never stall the UI event loop across frames.
pub(super) const STARTUP_WARMUP_ITEMS_PER_BATCH: usize = 1;

/// Minimum completed render frames between staggered front-end startup warmup batches so the
/// main window always pumps interactive UI frames between shader compilations.
pub(super) const STARTUP_WARMUP_COOLDOWN_RENDER_FRAMES: u64 = 2;

/// Per-batch safety cap (in main frames) before advancing the staggered startup warmup queue even
/// if an unrelated dynamic pipeline keeps `PipelineCache` busy.
pub(super) const MAX_STARTUP_BATCH_AGE_FRAMES: u32 = 120;

/// One canonical `Q3EnhancedMaterial` permutation scheduled for warmup.
pub(super) struct CanonicalQ3Spec {
    pub(super) has_uv1: bool,
    pub(super) has_color: bool,
    pub(super) has_tangent: bool,
    pub(super) has_sway: bool,
    pub(super) has_lightmap: bool,
    pub(super) casts_shadows: bool,
    pub(super) material: Q3EnhancedMaterial,
}

/// Single unit of work drained incrementally during front-end startup warmup (or drained all at
/// once when a background map load begins).
pub(super) enum StartupWarmupItem {
    /// One canonical `Q3EnhancedMaterial` world/model permutation.
    Q3(Box<CanonicalQ3Spec>),
    /// `SkyMaterial` proxy.
    Sky,
    /// `LightBeamMaterial` proxy (`ET Gold` preset).
    LightBeam,
    /// `WaterSplashMaterial` proxy (`ET Gold` preset).
    WaterSplash,
    /// `BoatWakeMaterial` proxy (watercraft & amphibious wake ribbon).
    BoatWake,
    /// Merged depth-only sun shadow-caster proxy.
    ShadowCaster,
    /// One dormant `bevy_hanabi` combat particle effect.
    Hanabi(Handle<EffectAsset>),
    /// Zero-strength `UnderwaterLensRipple` post-process warmup pass.
    UnderwaterRipple,
}

/// Shared readiness state published by the render world's [`PipelineCache`].
///
/// Defaults to ready (`true`) in headless / test worlds without a `RenderApp`.
#[derive(Resource, Clone, Debug)]
pub struct RenderPipelinesReady {
    pub(super) frames_rendered: Arc<AtomicU64>,
    pub(super) waiting: Arc<AtomicU32>,
}

impl Default for RenderPipelinesReady {
    fn default() -> Self {
        Self {
            frames_rendered: Arc::new(AtomicU64::new(0)),
            waiting: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl RenderPipelinesReady {
    /// `true` when the render world has no queued or compiling pipelines.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) == 0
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
    ready.waiting.store(waiting, Ordering::Relaxed);
    ready.frames_rendered.fetch_add(1, Ordering::Relaxed);
}

/// Marker placed on a main `Camera3d` while a zero-intensity placeholder [`EnvironmentMapLight`]
/// is attached during `MapLoadState::is_loading` so canonical warmup pipelines compile with
/// `ENVIRONMENT_MAP` already enabled (eliminating a Frame-1 vs Frame-2 recompile when the real
/// sky IBL probe arrives).
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct WarmupPlaceholderIbl;

/// Marker placed on a main `Camera3d` while a transparent far-plane placeholder [`DistanceFog`]
/// is attached during `MapLoadState::is_loading` so canonical warmup pipelines compile with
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
    pub(super) ibl_targets: Option<(Handle<Image>, Handle<Image>)>,
    /// Render frame threshold after which `ibl_targets` are uploaded in `RenderAssets<GpuImage>`.
    pub(super) ibl_ready_render_frame: u64,
    /// Tiny 1×1 white sRGB image (base color / lightmap placeholder).
    pub(super) white_srgb: Option<Handle<Image>>,
    /// Tiny 1×1 flat normal image (`(128, 128, 255, 255)`, linear).
    pub(super) flat_normal: Option<Handle<Image>>,
    /// Tiny 1×1 linear roughness image.
    pub(super) flat_roughness: Option<Handle<Image>>,
    /// Tiny 1×1 linear neutral height image.
    pub(super) flat_height: Option<Handle<Image>>,
    /// Cached degenerate 3-vertex meshes indexed by
    /// `uv1 | (color << 1) | (tangent << 2) | (sway << 3)`.
    pub(super) degenerate_meshes: [Option<Handle<Mesh>>; 16],
    /// Cached degenerate sky mesh (`POSITION + NORMAL`).
    pub(super) sky_mesh: Option<Handle<Mesh>>,
    /// Cached degenerate shadow-caster mesh (`POSITION` only).
    pub(super) shadow_mesh: Option<Handle<Mesh>>,
    /// Whether Phase-1 canonical proxies are currently active for the in-flight map load.
    pub(super) canonical_active: bool,
    /// Preset for which front-end startup warmup already completed (runs once per preset).
    pub(super) startup_done_preset: Option<VisualPreset>,
    /// `true` during the 1-frame GPU upload wait for placeholder IBL cubemaps on startup warmup.
    pub(super) startup_waiting_ibl: bool,
    /// `true` while front-end startup warmup proxies are alive behind the menu.
    pub(super) startup_active: bool,
    /// Visual preset currently being warmed by staggered front-end startup warmup.
    pub(super) startup_active_preset: Option<VisualPreset>,
    /// Remaining staggered front-end startup warmup items waiting to be spawned one batch at a
    /// time (or drained immediately if a map load begins).
    pub(super) startup_queue: VecDeque<StartupWarmupItem>,
    /// `RenderPipelinesReady::frames_rendered()` when the latest staggered startup batch spawned.
    pub(super) startup_batch_render_frame: u64,
    /// Main-world frames elapsed since the latest staggered startup batch spawned.
    pub(super) startup_batch_age_frames: u32,
    /// Combat Hanabi warmup key to mark complete once all queued startup Hanabi items have
    /// spawned.
    pub(super) startup_pending_hanabi_key: Option<(VfxQuality, bool)>,
    /// Number of queued `StartupWarmupItem::Hanabi` items still waiting to spawn.
    pub(super) startup_hanabi_remaining: usize,
    /// Completed render frames observed while startup warmup had an active primary `Camera3d`.
    pub(super) startup_active_3d_frames: u32,
    /// Last `RenderPipelinesReady::frames_rendered()` observed during startup warmup.
    pub(super) startup_last_counted_render_frame: u64,
    /// Main-world frame counter since startup warmup proxies spawned.
    pub(super) startup_age_frames: u32,
    /// Last `(VfxQuality, soft_depth_active)` for which combat `bevy_hanabi` effects were warmed.
    pub(super) hanabi_combat_warmed: Option<(VfxQuality, bool)>,
    /// Last `Arc::as_ptr` of `LoadedMapAssets::bsp` for which Phase-2 proxies were spawned.
    pub(super) last_bsp_ptr: Option<usize>,
    /// Hidden until the first view has queued its own visible material pipelines.
    pub(super) deferred_map_proxies: Vec<Entity>,
    /// Single deferred map-warmup proxy currently unhidden for staggered compilation on macOS.
    pub(super) active_deferred_proxy: Option<Entity>,
    /// `true` once the initial visible scene's pipelines have settled so `Connecting` and
    /// `MapRevealCurtain` can lift while any deferred off-screen proxies trickle in during live
    /// gameplay on macOS Metal.
    pub(super) map_visible_settled: bool,
    /// Whether Phase-2 map-wide proxies are currently alive.
    pub(super) map_proxies_active: bool,
    /// Completed render frames observed while at least one primary `Camera3d` was active.
    pub(super) active_3d_frames: u32,
    /// Last `RenderPipelinesReady::frames_rendered()` observed during Phase-2 warmup.
    pub(super) last_counted_render_frame: u64,
    /// Main-world frame counter since Phase-2 proxies spawned while a `Camera3d` was active.
    pub(super) map_proxy_age_frames: u32,
}

impl PipelineWarmupState {
    /// `true` while front-end startup warmup (on menus before any map loads) needs the primary
    /// `Camera3d` active beneath the opaque UI overlay.
    #[must_use]
    pub const fn is_startup_warming(&self) -> bool {
        self.startup_active || self.startup_waiting_ibl
    }

    /// `true` when no staggered front-end startup warmup items remain queued.
    #[must_use]
    pub(super) fn startup_queue_empty(&self) -> bool {
        self.startup_queue.is_empty()
    }

    /// Clears all in-progress front-end startup warmup bookkeeping and queued items.
    pub(super) fn reset_startup_warmup(&mut self) {
        self.startup_active = false;
        self.startup_active_preset = None;
        self.startup_waiting_ibl = false;
        self.startup_queue.clear();
        self.startup_batch_render_frame = 0;
        self.startup_batch_age_frames = 0;
        self.startup_pending_hanabi_key = None;
        self.startup_hanabi_remaining = 0;
        self.startup_active_3d_frames = 0;
        self.startup_age_frames = 0;
    }

    /// `true` while Phase-2 map-wide pipeline warmup proxies are compiling, or when a newly
    /// committed BSP has not yet spawned its Phase-2 proxies.
    #[must_use]
    pub fn is_map_warmup_pending(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        (self.map_proxies_active && !self.map_visible_settled)
            || (loaded_bsp_ptr.is_some() && loaded_bsp_ptr != self.last_bsp_ptr)
    }

    /// `true` when either startup warmup or Phase-2 map warmup needs the primary `Camera3d`
    /// active beneath an opaque screen.
    #[must_use]
    pub fn needs_primary_camera(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        self.is_startup_warming() || self.is_map_warmup_pending(loaded_bsp_ptr)
    }

    /// `true` when Phase-2 warmup for a committed map needs the map's `SkyPortalCamera` active
    /// behind the loading screen so portal pipelines compile before `InGame`.
    #[must_use]
    pub fn needs_sky_portal_camera(&self, loaded_bsp_ptr: Option<usize>) -> bool {
        loaded_bsp_ptr.is_some() && self.is_map_warmup_pending(loaded_bsp_ptr)
    }

    #[cfg(test)]
    pub(crate) fn set_map_proxies_active_for_test(&mut self, active: bool) {
        self.map_proxies_active = active;
        if active {
            self.map_visible_settled = false;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_startup_active_for_test(&mut self, active: bool) {
        self.startup_active = active;
    }

    /// Matches `bevy_pbr::light_probe::generate::generate_environment_map_light` for `64×64` HDR
    /// sky cubemaps (`IBL_CUBEMAP_FACE_SIZE = 64`, `mip_count = 7`) so Bevy's compute filter
    /// writes straight into these pre-uploaded GPU textures without dropping `ENVIRONMENT_MAP`.
    pub(super) fn ensure_ibl_targets(
        &mut self,
        images: &mut Assets<Image>,
    ) -> (Handle<Image>, Handle<Image>) {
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

    pub(super) fn degenerate_mesh(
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

    pub(super) fn sky_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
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

    pub(super) fn shadow_mesh(&mut self, meshes: &mut Assets<Mesh>) -> Handle<Mesh> {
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
pub(super) fn cached_pixel_image(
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

/// Advances the active-3D-camera frame counters and returns `true` once proxies may be despawned.
pub(super) fn should_retire_warmup_proxies(
    has_active_3d_camera: bool,
    pipelines_ready: &RenderPipelinesReady,
    age_frames: &mut u32,
    active_3d_frames: &mut u32,
    last_counted_render_frame: &mut u64,
) -> bool {
    let render_frame = pipelines_ready.frames_rendered();
    if has_active_3d_camera {
        *age_frames = age_frames.saturating_add(1);
        if render_frame > *last_counted_render_frame {
            let delta = (render_frame - *last_counted_render_frame).min(u64::from(u32::MAX)) as u32;
            *active_3d_frames = active_3d_frames.saturating_add(delta);
            *last_counted_render_frame = render_frame;
        }
    } else {
        // Do not count UI-only render frames where no 3D camera extracted the proxies.
        *last_counted_render_frame = render_frame;
    }
    let ready = has_active_3d_camera
        && u64::from(*active_3d_frames) >= MIN_RENDER_FRAMES_BEFORE_CLEANUP
        && pipelines_ready.is_ready();
    ready || *age_frames >= MAX_WARMUP_PROXY_FRAMES
}
