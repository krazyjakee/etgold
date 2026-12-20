//! Map load scheduling (`LoadMapRequest`, `vid_restart`) and the main-thread commit of a
//! [`PreparedMap`] into ECS entities and [`LoadedMapAssets`].

mod commit;
mod prewarm;
mod vid_restart;

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::ecs::system::SystemParam;
use bevy::image::{CompressedImageFormatSupport, CompressedImageFormats};
use bevy::light::DirectionalLightShadowMap;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::AudioSample;

pub(super) use commit::{
    MAP_COMMIT_IMAGE_BYTES_PER_FRAME, commit_staged_images_budget, staged_images_total_bytes,
};
use commit::{PendingMapCommit, commit_prepared_map};
pub use commit::{evict_stale_map_textures_system, should_run_evict_stale_map_textures};
pub use prewarm::{StartupModelPrewarmState, prewarm_stock_models_on_startup_system};
pub use vid_restart::{handle_vid_restart_system, should_run_vid_restart};

use super::prepare::PreparedMap;
use super::{
    LoadMapRequest, LoadedMapAssets, MapLoadJob, MapPrecacheLists, MapVfsResource, StagedImages,
    TextureCache, prepare_map, vfs_content_signature,
};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::characters::CharacterCache;
use crate::render::freecam::FreeCamController;
use crate::render::image_quality::{
    MipFilterMode, RenderCvarState, TextureStreamingState, effective_texture_vram_budget_mb,
    procedural_pbr_max_dim_for_budget_mb, streaming_base_dim_for_budget_mb,
};
use crate::render::lighting::MapEntity;
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::shader_remap::ShaderRemapState;
use crate::render::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::weapons::WeaponAssetCache;
use crate::ui::CvarStore;

/// Optional audio resources updated at map commit with background-precached `CS_SOUNDS` and
/// `.sps` ambient sounds.
#[derive(SystemParam)]
pub struct MapAudioPrecacheParams<'w> {
    pub sound_cache: Option<ResMut<'w, crate::audio::SoundCache>>,
    pub audio_samples: Option<ResMut<'w, Assets<AudioSample>>>,
    pub sample_rate: Option<Res<'w, SampleRate>>,
    pub embedded_assets: Option<Res<'w, EmbeddedAssetRegistry>>,
    pub asset_server: Option<Res<'w, AssetServer>>,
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
    /// Plain materials of the depth-only `SunShadowCasterBatch`es.
    pub std_materials: ResMut<'w, Assets<StandardMaterial>>,
    /// Volumetric lighthouse / searchlight beams (`light_beams`).
    pub beam_materials: ResMut<'w, Assets<crate::render::light_beams::LightBeamMaterial>>,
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
    pub clock: Option<Res<'w, crate::render::PresentationClock>>,
    pub cvars: Option<Res<'w, CvarStore>>,
    pub audio_precache: MapAudioPrecacheParams<'w>,
}

/// Report work performed by this request only. A superseded worker can finish without
/// overwriting the status of the next map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MapLoadStep {
    #[default]
    Reading,
    Terrain,
    Materials,
    Geometry,
    Textures,
    Scenery {
        done: usize,
        total: usize,
    },
    Upload {
        bytes: usize,
        total: usize,
    },
    Assembling,
}

#[derive(Default, Clone)]
pub(crate) struct MapLoadProgress(Arc<std::sync::Mutex<MapLoadStep>>);

impl MapLoadProgress {
    pub(crate) fn set(&self, step: MapLoadStep) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = step;
    }

    pub(super) fn model_finished(&self) {
        let mut step = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let MapLoadStep::Scenery { done, .. } = &mut *step {
            *done += 1;
        }
    }

    fn current(&self) -> MapLoadStep {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Background map load in flight: BSP parsing, lightmap / texture decoding, procedural PBR maps,
/// patch tessellation, tangents, `ClipMap` and the weather ceiling run on [`AsyncComputeTaskPool`];
/// [`handle_load_map_requests_system`] uploads staged textures across bounded-budget frames and
/// applies the finished map on the main thread when ready (the previous map stays loaded until
/// then).
#[derive(Resource, Default)]
pub struct MapLoadState {
    progress: MapLoadProgress,
    task: Option<Task<Option<PreparedMap>>>,
    pending_commit: Option<PendingMapCommit>,
    map_name: Option<String>,
}

impl MapLoadState {
    pub(crate) fn step(&self) -> MapLoadStep {
        self.progress.current()
    }

    /// `true` while a background map load or incremental staged texture upload is running.
    #[must_use]
    pub fn is_loading(&self) -> bool {
        self.task.is_some() || self.pending_commit.is_some()
    }

    /// Map name of the running background load.
    #[must_use]
    pub fn loading_map(&self) -> Option<&str> {
        self.map_name.as_deref()
    }

    /// Cancels the running background load (disconnect / unload); its staged assets are
    /// dropped without ever being uploaded.
    pub fn cancel(&mut self) {
        let cancelled = self.task.take().is_some() || self.pending_commit.take().is_some();
        if cancelled {
            tracing::debug!(map = ?self.map_name, "cancelled background map load");
        }
        crate::render::egw_world::clear_prepared_egw_cache();
        self.progress = MapLoadProgress::default();
        self.map_name = None;
    }
}

/// Read-only `.run_if(...)` predicate for [`handle_load_map_requests_system`]: skips taking
/// exclusive `ResMut<Assets<*>>` / `ResMut<TextureCache>` / `ResMut<ClientGameSession>` locks on
/// steady-state frames when no map load request or in-flight load/commit is pending.
pub fn should_run_map_loader(
    mut requests: MessageReader<LoadMapRequest>,
    map_load: Res<MapLoadState>,
) -> bool {
    requests.read().count() > 0 || map_load.is_loading()
}

/// System listening for [`LoadMapRequest`] messages to load or switch IBSP v47 maps live.
///
/// A request snapshots the renderer state and starts a background load; the system polls it every
/// frame and applies the finished map, which marks [`LoadedMapAssets`] changed on the frame the
/// new map becomes current (the contract `finish_loading_system` and every per-map system rely
/// on). Without an [`AsyncComputeTaskPool`] the load runs inline.
pub fn handle_load_map_requests_system(
    mut requests: MessageReader<LoadMapRequest>,
    mut params: MapLoaderParams,
) {
    if let Some(last_req) = requests.read().last().cloned() {
        start_map_load(&last_req.map_name, &mut params);
    }

    if let Some(task) = params.map_load.task.as_mut() {
        let Some(result) = bevy::tasks::futures::check_ready(task) else {
            return;
        };
        params.map_load.task = None;
        let Some(prepared) = result else {
            params.map_load.map_name = None;
            return;
        };
        let deterministic = params
            .clock
            .as_deref()
            .is_some_and(crate::render::PresentationClock::is_deterministic);
        let total_image_bytes = staged_images_total_bytes(&prepared.images);
        if deterministic
            || (prepared.egw.is_none() && total_image_bytes <= MAP_COMMIT_IMAGE_BYTES_PER_FRAME)
        {
            params.map_load.progress.set(MapLoadStep::Assembling);
            params.map_load.map_name = None;
            commit_prepared_map(prepared, &mut params);
            return;
        }
        tracing::debug!(
            map = %prepared.map_name,
            staged_images = prepared.images.len(),
            total_mib = total_image_bytes / (1024 * 1024),
            budget_mib = MAP_COMMIT_IMAGE_BYTES_PER_FRAME / (1024 * 1024),
            "spreading staged map texture uploads across loading-screen frames"
        );
        params.map_load.pending_commit = Some(PendingMapCommit {
            prepared,
            total_image_bytes,
            uploaded_image_bytes: 0,
        });
        if total_image_bytes == 0 {
            params.map_load.progress.set(MapLoadStep::Assembling);
            return;
        }
    }

    if let Some(mut pending) = params.map_load.pending_commit.take() {
        // Let the loading screen present the assembly stage before the synchronous
        // world spawn. Keep the old map current until all staged uploads are complete.
        if pending.prepared.images.is_empty() {
            params.map_load.map_name = None;
            commit_prepared_map(pending.prepared, &mut params);
            return;
        }
        let (_, chunk_bytes) = commit_staged_images_budget(
            &mut pending.prepared.images,
            &mut params.images,
            MAP_COMMIT_IMAGE_BYTES_PER_FRAME,
        );
        pending.uploaded_image_bytes = pending.uploaded_image_bytes.saturating_add(chunk_bytes);
        if pending.prepared.images.is_empty() {
            tracing::debug!(
                map = %pending.prepared.map_name,
                uploaded_mib = pending.uploaded_image_bytes / (1024 * 1024),
                total_mib = pending.total_image_bytes / (1024 * 1024),
                "finished incremental staged map texture upload"
            );
            params.map_load.progress.set(MapLoadStep::Assembling);
            if pending.prepared.egw.is_none() {
                params.map_load.map_name = None;
                commit_prepared_map(pending.prepared, &mut params);
                return;
            }
        } else {
            params.map_load.progress.set(MapLoadStep::Upload {
                bytes: pending.uploaded_image_bytes,
                total: pending.total_image_bytes,
            });
        }
        params.map_load.pending_commit = Some(pending);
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
        let managed_paks = crate::config::enabled_managed_paks(&config.home_path);
        let scoped = if vfs_ref.vfs.can_rescope_for(&config, &managed_paks) {
            Ok(vfs_ref.vfs.rescoped_for_local_map(Some(map_name)))
        } else {
            crate::config::build_vfs(config).map(|mut built| {
                built.set_local_map_scope(Some(map_name));
                built
            })
        };
        match scoped {
            Ok(scoped) => {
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
    texture_cache.set_procedural_pbr_max_dim(procedural_pbr_max_dim_for_budget_mb(budget_mb));
    // Latched image quality: `r_picmip` / filtering apply from this load on. GPU-only cached
    // textures cannot have their sampler retuned in place, so clear the cache to re-decode them
    // with the new sampler settings.
    if !texture_cache.set_quality(cvars.texture, &mut params.images) {
        texture_cache.clear();
    }
    texture_cache.begin_map_generation();

    if let Some(characters) = params.characters.as_deref_mut() {
        characters.sync_vfs(&vfs);
    }
    if let Some(weapons) = params.weapons.as_deref_mut() {
        weapons.sync_vfs(&vfs);
    }

    let precache = params
        .session
        .as_deref()
        .map(|s| MapPrecacheLists::from_cgame_state(&s.cgame.state))
        .unwrap_or_default();
    let vfs_sig = vfs_content_signature(&vfs);
    let (cached_gamemodels, cached_glb_overrides) =
        if params.loaded_map.prefetched_models_vfs_sig == vfs_sig {
            (
                params.loaded_map.prefetched_gamemodels.clone(),
                params.loaded_map.prefetched_glb_overrides.clone(),
            )
        } else {
            (HashMap::new(), HashMap::new())
        };
    let model_overrides = params
        .cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cl_modelOverrides"))
        .is_none_or(|v| v != 0);

    if let (Some(weapons), Some(session)) =
        (params.weapons.as_deref_mut(), params.session.as_deref())
    {
        weapons.sync_game_profile(session.cgame.game_profile());
    }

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
        precache,
        cached_gamemodels,
        cached_glb_overrides,
        model_overrides,
    };
    params.map_load.map_name = Some(map_name.to_owned());
    let progress = params.map_load.progress.clone();
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        params.map_load.task = Some(pool.spawn(async move { prepare_map(job, &progress) }));
    } else {
        params.map_load.map_name = None;
        if let Some(prepared) = prepare_map(job, &progress) {
            commit_prepared_map(prepared, params);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_worker_cannot_update_next_maps_progress() {
        let mut load = MapLoadState::default();
        let old_worker = load.progress.clone();
        old_worker.set(MapLoadStep::Scenery { done: 0, total: 2 });
        old_worker.model_finished();
        assert_eq!(load.step(), MapLoadStep::Scenery { done: 1, total: 2 });
        load.cancel();
        old_worker.model_finished();
        assert_eq!(load.step(), MapLoadStep::Reading);
    }
}
