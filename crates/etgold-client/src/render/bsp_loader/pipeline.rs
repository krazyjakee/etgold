//! Map load scheduling (`LoadMapRequest`, `vid_restart`) and the main-thread commit of a
//! [`PreparedMap`] into ECS entities and [`LoadedMapAssets`].

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::camera::visibility::NoAutoAabb;
use bevy::ecs::system::SystemParam;
use bevy::image::{CompressedImageFormatSupport, CompressedImageFormats};
use bevy::light::{DirectionalLightShadowMap, NotShadowCaster};
use bevy::pbr::Lightmap;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, ComputeTaskPool, Task};
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::AudioSample;
use etgold_cvar::CvarRegistry;
use etgold_shader::ShaderLibrary;

use super::prepare::PreparedBatch;
use super::{
    FoliageBatch, InlineBrushModel, LoadMapRequest, LoadedMapAssets, MapLoadJob, MapPrecacheLists,
    MapVfsResource, MergedSunShadowSource, PreparedMap, PvsCullByLayers, StagedImages,
    SubmodelMeshPart, SunShadowCasterBatch, SunShadowCasterMeta, TextureCache, all_scene_layers,
    build_shader_material, prepare_map, spawn_inline_model_part, sun_shadow_caster_layers,
    vfs_content_signature,
};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::characters::CharacterCache;
use crate::render::freecam::FreeCamController;
use crate::render::image_quality::{
    MAX_ANISOTROPY, MipFilterMode, RenderCvarState, TextureStreamingState,
    effective_texture_vram_budget_mb, lightmap_overbright_from_bits,
    streaming_base_dim_for_budget_mb,
};
use crate::render::lighting::{MapEntity, spawn_map_lighting};
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations, attach_deluxemap};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::shader_remap::ShaderRemapState;
use crate::render::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::weapons::WeaponAssetCache;
use crate::ui::CvarStore;
use crate::ui::video::VidRestartEvent;

/// Optional audio resources updated at map commit with background-precached `CS_SOUNDS` and
/// `.sps` ambient sounds (#111).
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
    /// Plain materials of the depth-only [`SunShadowCasterBatch`]es.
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

/// Target per-frame staged image upload budget while committing a background-loaded map (16 MiB,
/// #114). Keeps animated loading screens responsive instead of uploading hundreds of MiB of
/// textures in a single frame; maps below this threshold (and headless / deterministic capture
/// runs) still commit in one frame.
pub(super) const MAP_COMMIT_IMAGE_BYTES_PER_FRAME: usize = 16 * 1024 * 1024;

/// Estimated raw pixel payload size in bytes of a staged [`Image`].
pub(super) fn staged_image_byte_len(image: &Image) -> usize {
    image.data.as_ref().map_or(0, Vec::len)
}

/// Total raw pixel bytes across all remaining images in `staged`.
pub(super) fn staged_images_total_bytes(staged: &StagedImages) -> usize {
    staged
        .pending
        .iter()
        .map(|(_, img)| staged_image_byte_len(img))
        .sum()
}

/// Commits up to `max_bytes` of staged images into `images` (always committing at least one image
/// when `staged` is non-empty so oversized textures still make forward progress, #114).
///
/// Returns `(images_committed, bytes_committed)`.
pub(super) fn commit_staged_images_budget(
    staged: &mut StagedImages,
    images: &mut Assets<Image>,
    max_bytes: usize,
) -> (usize, usize) {
    let mut committed = 0usize;
    let mut bytes = 0usize;
    while let Some((handle, image)) = staged.pending.pop() {
        let img_bytes = staged_image_byte_len(&image);
        if images.insert(handle.id(), image).is_err() {
            tracing::warn!("staged map image handle expired before upload");
        }
        committed += 1;
        bytes = bytes.saturating_add(img_bytes);
        if bytes >= max_bytes {
            break;
        }
    }
    (committed, bytes)
}

/// Prepared map whose staged images are being committed incrementally across loading-screen frames
/// within [`MAP_COMMIT_IMAGE_BYTES_PER_FRAME`] (#114).
struct PendingMapCommit {
    prepared: PreparedMap,
    total_image_bytes: usize,
    uploaded_image_bytes: usize,
}

/// Background map load in flight (#211): BSP parsing, lightmap / texture decoding, procedural
/// PBR maps, patch tessellation, tangents, `ClipMap` and the weather ceiling run on the
/// [`AsyncComputeTaskPool`]; [`handle_load_map_requests_system`] uploads staged textures across
/// bounded-budget frames (#114) and applies the finished map on the main thread when ready (the
/// previous map stays loaded until then).
#[derive(Resource, Default)]
pub struct MapLoadState {
    task: Option<Task<Option<PreparedMap>>>,
    pending_commit: Option<PendingMapCommit>,
    map_name: Option<String>,
}

impl MapLoadState {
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
        self.map_name = None;
    }
}

/// Background startup prewarm for stock characters and held weapons so the first map load hits
/// warm CPU model caches instead of parsing every stock `.char`/`.mdm`/`.mdx`/`.weap`/`.md3` on
/// demand.
#[derive(Resource, Default)]
pub struct StartupModelPrewarmState {
    task: Option<Task<(CharacterCache, WeaponAssetCache)>>,
    last_vfs_sig: u64,
}

/// `Update`: once [`MapVfsResource`] mounts on the front-end menus, pre-parses stock characters
/// and weapons on [`AsyncComputeTaskPool`] and absorbs them into [`CharacterCache`] /
/// [`WeaponAssetCache`] when finished.
pub fn prewarm_stock_models_on_startup_system(
    vfs_res: Option<Res<MapVfsResource>>,
    map_load: Res<MapLoadState>,
    loaded_map: Res<LoadedMapAssets>,
    mut state: ResMut<StartupModelPrewarmState>,
    mut characters: Option<ResMut<CharacterCache>>,
    mut weapons: Option<ResMut<WeaponAssetCache>>,
) {
    if let Some(task) = state.task.as_mut() {
        let Some((staged_chars, staged_weapons)) = bevy::tasks::futures::check_ready(task) else {
            return;
        };
        state.task = None;
        if let Some(cache) = characters.as_deref_mut() {
            cache.absorb_staged(staged_chars);
        }
        if let Some(cache) = weapons.as_deref_mut() {
            cache.absorb_staged(staged_weapons);
        }
        tracing::debug!("absorbed startup prewarmed stock character and weapon models");
        return;
    }
    if map_load.is_loading() || loaded_map.bsp.is_some() {
        return;
    }
    let Some(vfs_res) = vfs_res.as_deref() else {
        return;
    };
    let Some(pool) = AsyncComputeTaskPool::try_get() else {
        return;
    };
    let sig = super::vfs_content_signature(&vfs_res.vfs);
    if state.last_vfs_sig == sig {
        return;
    }
    state.last_vfs_sig = sig;
    let staged_chars = if let Some(cache) = characters.as_deref_mut() {
        cache.sync_vfs(&vfs_res.vfs);
        cache.staging_copy()
    } else {
        return;
    };
    let staged_weapons = if let Some(cache) = weapons.as_deref_mut() {
        cache.sync_vfs(&vfs_res.vfs);
        cache.staging_copy()
    } else {
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    state.task = Some(pool.spawn(async move {
        let mut chars = staged_chars;
        let mut weaps = staged_weapons;
        if let Some(compute) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1) {
            compute.scope(|scope| {
                scope.spawn(async {
                    chars.prewarm_stock(&vfs);
                });
                scope.spawn(async {
                    let _ = weaps.prewarm_stock(&vfs);
                });
            });
        } else {
            chars.prewarm_stock(&vfs);
            let _ = weaps.prewarm_stock(&vfs);
        }
        (chars, weaps)
    }));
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
        if deterministic || total_image_bytes <= MAP_COMMIT_IMAGE_BYTES_PER_FRAME {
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
    }

    if let Some(mut pending) = params.map_load.pending_commit.take() {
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
            params.map_load.map_name = None;
            commit_prepared_map(pending.prepared, &mut params);
        } else {
            params.map_load.pending_commit = Some(pending);
        }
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
            Ok(vfs_ref.vfs.rescoped())
        } else {
            crate::config::build_vfs(config)
        };
        match scoped {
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
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        params.map_load.task = Some(pool.spawn(async move { prepare_map(job) }));
    } else {
        params.map_load.map_name = None;
        if let Some(prepared) = prepare_map(job) {
            commit_prepared_map(prepared, params);
        }
    }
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
        prefetched_glb_overrides,
        prefetched_models_vfs_sig,
        prefetched_sounds,
        script_initial_state,
        stream_bounds,
        egw,
    } = prepared;
    let tinted_glass_surfaces = tinted_glass.surface_count;
    // Despawn all entities belonging to the previously loaded map.
    for entity in &params.existing_map_entities {
        params.commands.entity(entity).try_despawn();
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
    if let Some(sound_cache) = params.audio_precache.sound_cache.as_deref_mut() {
        let installed = sound_cache.install_prefetched_for_vfs(
            &vfs,
            prefetched_sounds,
            params.audio_precache.audio_samples.as_deref_mut(),
            params
                .audio_precache
                .sample_rate
                .as_deref()
                .map(SampleRate::get),
            params.audio_precache.embedded_assets.as_deref(),
            params.audio_precache.asset_server.as_deref(),
        );
        if installed > 0 {
            tracing::debug!(
                map = %map_name,
                installed,
                "installed background-precached map sounds on commit"
            );
        }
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
        let caster = batch
            .shadow_caster_group
            .and_then(|group_idx| caster_entities.get(group_idx).copied());
        spawn_world_batch(
            &mut params.commands,
            &mut params.meshes,
            batch,
            material,
            caster,
        );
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
                        .is_some_and(crate::render::light_beams::is_light_beam_shader)
                {
                    crate::render::light_beams::fit_mesh_beam_cones(&part.mesh)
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
                    let beam = crate::render::light_beams::light_beam_bundle(
                        *cone,
                        &placement.transform,
                        &mut params.meshes,
                        &mut params.beam_materials,
                    );
                    params.commands.spawn((
                        Name::new(format!(
                            "InlineModel_{model_idx}_beam_{part_idx}_{beam_idx}"
                        )),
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

    // Hybrid lighting: sun CSM + budgeted atmospheric point lights.
    let light_entities = spawn_map_lighting(
        &mut params.commands,
        &bsp,
        &shaders,
        &params.settings,
        &mut params.ambient,
        &mut params.shadow_map,
    );

    // Relocate any active FreeCam viewer to the spawn transform.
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
    loaded.prefetched_glb_overrides = prefetched_glb_overrides;
    loaded.prefetched_models_vfs_sig = prefetched_models_vfs_sig;
    loaded.script_initial_state = Some(script_initial_state);
    loaded.egw = egw;
}

/// Spawns one prepared worldspawn batch; `caster` is its merged [`SunShadowCasterBatch`].
fn spawn_world_batch(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    batch: PreparedBatch,
    material: Handle<Q3EnhancedMaterial>,
    caster: Option<Entity>,
) {
    let mesh = meshes.add(batch.mesh);
    let mut ec = commands.spawn((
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
    if let Some(caster) = caster {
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
