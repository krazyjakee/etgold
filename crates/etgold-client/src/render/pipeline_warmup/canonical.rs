//! Phase-1 canonical pipeline warmup (staggered front-end startup and background map-load
//! parallel prewarm).

use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::light::{
    EnvironmentMapLight, GeneratedEnvironmentMapLight, NotShadowCaster, NotShadowReceiver,
};
use bevy::pbr::{DistanceFog, Lightmap};
use bevy::prelude::*;
use bevy::render::render_resource::{Face, TextureFormat};

use super::hanabi::{
    HanabiWarmupAssets, collect_hanabi_warmup_handles, hanabi_combat_key,
    spawn_single_hanabi_warmup_proxy,
};
use super::state::{
    CanonicalQ3Spec, MAX_STARTUP_BATCH_AGE_FRAMES, PipelineWarmupProxy, PipelineWarmupState,
    RenderPipelinesReady, STARTUP_WARMUP_COOLDOWN_RENDER_FRAMES, STARTUP_WARMUP_ITEMS_PER_BATCH,
    StartupWarmupItem, WarmupPlaceholderIbl, cached_pixel_image,
};
use crate::config::ConfigState;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::fog::inert_distance_fog;
use crate::render::light_beams::LightBeamMaterial;
use crate::render::lighting::SUN_SHADOW_CASTER_LAYER;
use crate::render::material::{
    Q3_DETAIL_ATLAS_TEXTURE_HANDLE, Q3_EXP_POM, Q3_FLAG_BAKED_LIGHT, Q3_FLAG_ET_GAMMA_LIGHT,
    Q3_FLAG_FOG_PASS, Q3_FLAG_FULLBRIGHT, Q3_FLAG_HAS_LIGHTMAP, Q3_FLAG_IS_WATER,
    Q3_GLOBAL_SCENE_TEXTURE_HANDLE, Q3EnhancedExtension, Q3EnhancedMaterial, Q3EnhancedUniform,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::{SKY_MAIN_LAYER, SkyMaterial, SkyPortalCamera};
use crate::render::splash::WaterSplashMaterial;
use crate::render::vehicles::BoatWakeMaterial;
use crate::render::visual_lab::VisualLabConfig;
use crate::render::visual_lab::underwater::UnderwaterLensRipple;
use crate::roq::CinematicPlayerState;
use crate::ui::state::{UiOverlays, UiScreen};

/// Asset storages used by [`prepare_canonical_pipeline_warmup_system`].
#[derive(SystemParam)]
pub struct CanonicalWarmupAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    images: ResMut<'w, Assets<Image>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    sky_materials: ResMut<'w, Assets<SkyMaterial>>,
    beam_materials: Option<ResMut<'w, Assets<LightBeamMaterial>>>,
    water_splash_materials: Option<ResMut<'w, Assets<WaterSplashMaterial>>>,
    boat_wake_materials: Option<ResMut<'w, Assets<BoatWakeMaterial>>>,
}

/// Front-end / map-load context read by [`prepare_canonical_pipeline_warmup_system`].
#[derive(SystemParam)]
pub struct CanonicalWarmupContext<'w> {
    screen: Option<Res<'w, State<UiScreen>>>,
    overlays: Option<Res<'w, UiOverlays>>,
    map_load: Res<'w, MapLoadState>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    settings: Res<'w, RenderSettings>,
    visual_lab: Option<Res<'w, VisualLabConfig>>,
    cinematic: Option<Res<'w, CinematicPlayerState>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
    pipelines_ready: Res<'w, RenderPipelinesReady>,
    config: Option<Res<'w, ConfigState>>,
    hw_profile: Option<Res<'w, HardwareProfileState>>,
}

type PrimaryWarmupCameras<'w, 's> = Query<
    'w,
    's,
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
        Without<MultiviewCamera>,
    ),
>;

#[allow(clippy::type_complexity)]
fn ensure_camera_placeholders(
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    images: &mut Assets<Image>,
    cameras: &PrimaryWarmupCameras<'_, '_>,
    want_ibl: bool,
    frames_rendered: u64,
    startup_trigger: bool,
) -> bool {
    let mut just_attached_ibl = false;
    for (cam_entity, has_env, has_gen_env, has_fog, _has_ripple) in cameras {
        if want_ibl && !has_env && !has_gen_env {
            let (diffuse_map, specular_map) = state.ensure_ibl_targets(images);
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
        state.ibl_ready_render_frame = frames_rendered + 1;
        if startup_trigger {
            state.startup_waiting_ibl = true;
        }
        return true;
    }
    if want_ibl
        && state.ibl_ready_render_frame > 0
        && frames_rendered < state.ibl_ready_render_frame
    {
        if startup_trigger {
            state.startup_waiting_ibl = true;
        }
        return true;
    }
    state.startup_waiting_ibl = false;
    false
}

fn build_canonical_q3_specs(
    [white, normal, roughness, height]: [&Handle<Image>; 4],
    classic_mode: bool,
    want_pbr: bool,
    water_unlit: bool,
    want_foliage: bool,
    want_pom: bool,
) -> Vec<CanonicalQ3Spec> {
    let make_q3 = |alpha_mode: AlphaMode,
                   cull_mode: Option<Face>,
                   double_sided: bool,
                   unlit: bool,
                   with_pbr: bool,
                   lightmapped: bool| {
        let mut params = Q3EnhancedUniform::default();
        if classic_mode {
            params.runtime.z = 0.0;
        }
        if lightmapped {
            params.flags |= Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_BAKED_LIGHT;
            if classic_mode {
                params.flags |= Q3_FLAG_ET_GAMMA_LIGHT;
            }
        } else if unlit {
            params.flags |= Q3_FLAG_FULLBRIGHT;
        }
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
                params,
                layer0_texture: None,
                layer1_texture: None,
                layer2_texture: None,
                ceiling_texture: None,
                deluxemap_texture: None,
                height_texture: with_pbr.then(|| height.clone()),
                global_scene_texture: Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE),
                detail_atlas_texture: Some(Q3_DETAIL_ATLAS_TEXTURE_HANDLE),
            },
        }
    };

    let spec =
        |has_uv1, has_color, has_tangent, has_sway, has_lightmap, casts_shadows, material| {
            CanonicalQ3Spec {
                has_uv1,
                has_color,
                has_tangent,
                has_sway,
                has_lightmap,
                casts_shadows,
                material,
            }
        };

    let mut multi_layer_mat = make_q3(
        AlphaMode::Opaque,
        Some(Face::Back),
        false,
        false,
        want_pbr,
        true,
    );
    multi_layer_mat.extension.params.light_params.y = 1.0;

    let mut water_mat = make_q3(AlphaMode::Blend, None, true, water_unlit, false, false);
    water_mat.extension.params.flags |= Q3_FLAG_IS_WATER;
    if !water_unlit {
        water_mat.base.specular_transmission = 1.0;
    }

    let mut fog_opaque_mat = make_q3(
        AlphaMode::Opaque,
        Some(Face::Back),
        false,
        false,
        want_pbr,
        true,
    );
    fog_opaque_mat.extension.params.flags |= Q3_FLAG_FOG_PASS;
    fog_opaque_mat.extension.params.fog_volumes_active = 1;

    let shadows = !classic_mode;
    let mut specs = vec![
        spec(true, true, want_pbr, false, true, false, fog_opaque_mat),
        spec(
            true,
            true,
            want_pbr,
            false,
            true,
            false,
            make_q3(
                AlphaMode::Opaque,
                Some(Face::Back),
                false,
                false,
                want_pbr,
                true,
            ),
        ),
        spec(true, true, want_pbr, false, true, false, multi_layer_mat),
        spec(
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(
                AlphaMode::Opaque,
                Some(Face::Back),
                false,
                true,
                false,
                false,
            ),
        ),
        spec(
            false,
            true,
            want_pbr,
            false,
            false,
            shadows,
            make_q3(
                AlphaMode::Opaque,
                Some(Face::Back),
                false,
                false,
                want_pbr,
                false,
            ),
        ),
        spec(
            false,
            true,
            false,
            false,
            false,
            shadows,
            make_q3(AlphaMode::Mask(0.5), None, true, true, false, false),
        ),
        spec(
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(
                AlphaMode::Blend,
                Some(Face::Back),
                false,
                true,
                false,
                false,
            ),
        ),
        spec(false, true, false, false, false, false, water_mat),
        spec(
            false,
            true,
            false,
            false,
            false,
            false,
            make_q3(AlphaMode::Add, None, true, true, false, false),
        ),
    ];
    if !classic_mode {
        specs.push(spec(
            false,
            true,
            false,
            want_foliage,
            false,
            true,
            make_q3(AlphaMode::Mask(0.5), None, true, false, false, false),
        ));
    }
    if want_pbr && want_pom {
        let mut pom_mat = make_q3(
            AlphaMode::Opaque,
            Some(Face::Back),
            false,
            false,
            true,
            true,
        );
        pom_mat.extension.params.exp_info.x = Q3_EXP_POM;
        specs.push(spec(true, true, true, false, true, false, pom_mat));
    }
    specs
}

fn populate_canonical_warmup_queue(
    state: &mut PipelineWarmupState,
    ctx: &CanonicalWarmupContext<'_>,
    assets: &mut CanonicalWarmupAssets<'_>,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    want_foliage: bool,
    want_pom: bool,
    include_hanabi: bool,
) {
    state.startup_queue.clear();
    state.startup_pending_hanabi_key = None;
    state.startup_hanabi_remaining = 0;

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

    let profile = ctx.settings.profile();
    let classic_mode = ctx.settings.preset == VisualPreset::Classic;
    let want_pbr = profile.procedural_normals;
    let water_unlit = ctx.settings.water_quality() <= 0.05;
    for spec in build_canonical_q3_specs(
        [&white, &normal, &roughness, &height],
        classic_mode,
        want_pbr,
        water_unlit,
        want_foliage,
        want_pom,
    ) {
        state
            .startup_queue
            .push_back(StartupWarmupItem::Q3(Box::new(spec)));
    }

    state.startup_queue.push_back(StartupWarmupItem::Sky);
    if !classic_mode && assets.beam_materials.is_some() {
        state.startup_queue.push_back(StartupWarmupItem::LightBeam);
    }
    if !classic_mode && assets.water_splash_materials.is_some() {
        state
            .startup_queue
            .push_back(StartupWarmupItem::WaterSplash);
    }
    if assets.boat_wake_materials.is_some() {
        state.startup_queue.push_back(StartupWarmupItem::BoatWake);
    }
    if profile.directional_shadows {
        state
            .startup_queue
            .push_back(StartupWarmupItem::ShadowCaster);
    }

    if include_hanabi {
        let combat_key = hanabi_combat_key(hanabi);
        if state.hanabi_combat_warmed != Some(combat_key) {
            let handles = collect_hanabi_warmup_handles(hanabi, Some(&*assets.images), true, false);
            if !handles.is_empty() {
                state.startup_pending_hanabi_key = Some(combat_key);
                state.startup_hanabi_remaining = handles.len();
                for handle in handles {
                    state
                        .startup_queue
                        .push_back(StartupWarmupItem::Hanabi(handle));
                }
            }
        }
    }

    if ctx.settings.water_quality() > 0.0 {
        state
            .startup_queue
            .push_back(StartupWarmupItem::UnderwaterRipple);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_warmup_item(
    item: StartupWarmupItem,
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    assets: &mut CanonicalWarmupAssets<'_>,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    cameras: &PrimaryWarmupCameras<'_, '_>,
    occluded: bool,
    water_quality: f32,
) {
    match item {
        StartupWarmupItem::Q3(spec) => {
            let mesh = state.degenerate_mesh(
                &mut assets.meshes,
                spec.has_uv1,
                spec.has_color,
                spec.has_tangent,
                spec.has_sway,
            );
            let material = assets.q3_materials.add(spec.material);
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
            if !spec.casts_shadows {
                ec.insert(NotShadowCaster);
            }
            if spec.has_lightmap {
                let white = cached_pixel_image(
                    &mut state.white_srgb,
                    &mut assets.images,
                    [255; 4],
                    TextureFormat::Rgba8UnormSrgb,
                );
                ec.insert(Lightmap {
                    image: white,
                    ..default()
                });
            }
        }
        StartupWarmupItem::Sky => {
            let sky_mesh = state.sky_mesh(&mut assets.meshes);
            let sky_mat = assets.sky_materials.add(SkyMaterial::default());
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
        }
        StartupWarmupItem::LightBeam => {
            if let Some(beam_materials) = assets.beam_materials.as_deref_mut() {
                let sky_mesh = state.sky_mesh(&mut assets.meshes);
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
        }
        StartupWarmupItem::WaterSplash => {
            if let Some(splash_materials) = assets.water_splash_materials.as_deref_mut() {
                let splash_mesh =
                    state.degenerate_mesh(&mut assets.meshes, false, false, false, false);
                let splash_mat = splash_materials.add(WaterSplashMaterial::default());
                commands.spawn((
                    Name::new("PipelineWarmupWaterSplash"),
                    PipelineWarmupProxy,
                    Mesh3d(splash_mesh),
                    MeshMaterial3d(splash_mat),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    NoFrustumCulling,
                    NotShadowCaster,
                    NotShadowReceiver,
                    RenderLayers::layer(0),
                ));
            }
        }
        StartupWarmupItem::BoatWake => {
            if let Some(wake_materials) = assets.boat_wake_materials.as_deref_mut() {
                let wake_mesh =
                    state.degenerate_mesh(&mut assets.meshes, false, true, true, false);
                let wake_mat = wake_materials.add(BoatWakeMaterial::default());
                commands.spawn((
                    Name::new("PipelineWarmupBoatWake"),
                    PipelineWarmupProxy,
                    Mesh3d(wake_mesh),
                    MeshMaterial3d(wake_mat),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    NoFrustumCulling,
                    NotShadowCaster,
                    NotShadowReceiver,
                    RenderLayers::layer(0),
                ));
            }
        }
        StartupWarmupItem::ShadowCaster => {
            // Merged depth-only sun shadow caster warmup proxy (matches two-sided
            // `SunShadowCasterBatch`).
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
        }
        StartupWarmupItem::Hanabi(handle) => {
            let _ =
                spawn_single_hanabi_warmup_proxy(commands, hanabi, Some(&*assets.images), handle);
            state.startup_hanabi_remaining = state.startup_hanabi_remaining.saturating_sub(1);
            if state.startup_hanabi_remaining == 0
                && let Some(key) = state.startup_pending_hanabi_key.take()
            {
                state.hanabi_combat_warmed = Some(key);
            }
        }
        StartupWarmupItem::UnderwaterRipple => {
            // Warm the underwater lens-ripple post-process pass while occluded behind the
            // menu/loading screen so it doesn't stall on the first map commit.
            if occluded && water_quality > 0.0 {
                for (cam_entity, _, _, _, has_ripple) in cameras {
                    if !has_ripple {
                        commands
                            .entity(cam_entity)
                            .insert(UnderwaterLensRipple::warmup_noop());
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_warmup_queue(
    max_items: usize,
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    assets: &mut CanonicalWarmupAssets<'_>,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    cameras: &PrimaryWarmupCameras<'_, '_>,
    occluded: bool,
    water_quality: f32,
) {
    for _ in 0..max_items {
        let Some(item) = state.startup_queue.pop_front() else {
            break;
        };
        // Metal compiles synchronously even in release builds. Avoid submitting speculative
        // material variants ahead of the first view. Phase 2 covers actual layouts and effects.
        if cfg!(target_os = "macos")
            && state.canonical_active
            && matches!(
                &item,
                StartupWarmupItem::Q3(_) | StartupWarmupItem::Hanabi(_)
            )
        {
            continue;
        }
        spawn_warmup_item(
            item,
            commands,
            state,
            assets,
            hanabi,
            cameras,
            occluded,
            water_quality,
        );
    }
}

/// Phase 1 (`Update`, after map-load start & camera setup): warms core `Q3EnhancedMaterial`,
/// `SkyMaterial`, shadow-caster, `LightBeamMaterial`, and combat `bevy_hanabi` pipelines both:
///
/// - **At startup on front-end menus** (once per [`VisualPreset`], whenever a real render world is
///   running and neither a RoQ cinematic nor the first-launch setup wizard is active), staggered
///   one item per batch with render-frame breathing room so cold shader caches (especially Metal)
///   never freeze the UI event loop.
/// - **During a background map load** ([`MapLoadState::is_loading`]), immediately spawning any
///   remaining canonical permutations in parallel with CPU BSP/texture loading.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn prepare_canonical_pipeline_warmup_system(
    mut commands: Commands,
    ctx: CanonicalWarmupContext,
    mut state: ResMut<PipelineWarmupState>,
    mut assets: CanonicalWarmupAssets,
    hanabi: HanabiWarmupAssets,
    cameras: PrimaryWarmupCameras,
    existing_proxies: Query<Entity, With<PipelineWarmupProxy>>,
) {
    let map_loading = ctx.map_load.is_loading();
    let has_loaded_map = ctx.loaded_map.as_deref().is_some_and(|m| m.bsp.is_some());
    let cinematic_playing = ctx
        .cinematic
        .as_deref()
        .is_some_and(CinematicPlayerState::is_playing);
    let in_first_launch_wizard = ctx
        .screen
        .as_deref()
        .is_some_and(|s| *s.get() == UiScreen::FirstLaunchWizard);
    // Defer front-end warmup while the Settings overlay is open so switching between ET Gold and
    // Classic in Options never triggers synchronous Metal pipeline compilation freezes mid-click.
    let in_settings_overlay = ctx.overlays.as_deref().is_some_and(|o| o.show_settings);
    let config_settled = ctx.config.as_deref().is_none_or(ConfigState::is_loaded);
    let auto_config_settled = ctx
        .hw_profile
        .as_deref()
        .is_none_or(|hp| hp.auto_config_evaluated || !hp.snapshot.gpu.probed);
    let frames_rendered = ctx.pipelines_ready.frames_rendered();
    let startup_trigger = !map_loading
        && !has_loaded_map
        && !cinematic_playing
        && !in_first_launch_wizard
        && !in_settings_overlay
        && config_settled
        && auto_config_settled
        && frames_rendered > 0
        && state.startup_done_preset != Some(ctx.settings.preset);

    if !map_loading && !startup_trigger {
        if in_settings_overlay && state.startup_active {
            for entity in &existing_proxies {
                commands.entity(entity).try_despawn();
            }
            state.reset_startup_warmup();
        }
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
    if ensure_camera_placeholders(
        &mut commands,
        &mut state,
        &mut assets.images,
        &cameras,
        eff.ibl,
        frames_rendered,
        startup_trigger,
    ) {
        return;
    }

    let occluded = ctx
        .occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    let water_quality = ctx.settings.water_quality();

    if map_loading {
        if state.canonical_active {
            return;
        }
        // Promote active staggered startup warmup directly into Phase-1 canonical warmup by
        // draining any remaining queued items immediately in parallel with CPU map loading.
        if state.startup_active {
            if state.startup_active_preset == Some(ctx.settings.preset) {
                state.canonical_active = true;
                let remaining = state.startup_queue.len();
                drain_warmup_queue(
                    remaining,
                    &mut commands,
                    &mut state,
                    &mut assets,
                    &hanabi,
                    &cameras,
                    occluded,
                    water_quality,
                );
                state.reset_startup_warmup();
                return;
            }
            for entity in &existing_proxies {
                commands.entity(entity).try_despawn();
            }
            state.reset_startup_warmup();
        }
        let low_tier_or_few_cores = ctx.hw_profile.as_deref().is_some_and(|hp| {
            matches!(
                hp.recommendation.tier,
                HardwareTier::Low | HardwareTier::Software
            ) || hp.snapshot.host.cpu_threads <= 4
        });
        let warm_hanabi_on_map_load = !cfg!(target_os = "macos")
            && !low_tier_or_few_cores
            && ctx.settings.preset == VisualPreset::EtGold;
        state.canonical_active = true;
        populate_canonical_warmup_queue(
            &mut state,
            &ctx,
            &mut assets,
            &hanabi,
            eff.foliage,
            eff.pom,
            warm_hanabi_on_map_load,
        );
        let total = state.startup_queue.len();
        drain_warmup_queue(
            total,
            &mut commands,
            &mut state,
            &mut assets,
            &hanabi,
            &cameras,
            occluded,
            water_quality,
        );
        return;
    }

    // Restart staggered startup warmup if the visual preset changed mid-queue.
    if state.startup_active && state.startup_active_preset != Some(ctx.settings.preset) {
        for entity in &existing_proxies {
            commands.entity(entity).try_despawn();
        }
        state.reset_startup_warmup();
    }

    if !state.startup_active {
        // Defer the 30 `bevy_hanabi` combat VFX pipelines (~90 GPU pipelines) on macOS (sync
        // Metal compiles) and on Low/Software tiers or <=4-thread CPUs so menu startup stays
        // snappy and map loads don't contend with combat VFX shader compilation.
        let low_tier_or_few_cores = ctx.hw_profile.as_deref().is_some_and(|hp| {
            matches!(
                hp.recommendation.tier,
                HardwareTier::Low | HardwareTier::Software
            ) || hp.snapshot.host.cpu_threads <= 4
        });
        let warm_hanabi_on_frontend =
            !cfg!(any(target_os = "macos", target_os = "ios")) && !low_tier_or_few_cores;
        populate_canonical_warmup_queue(
            &mut state,
            &ctx,
            &mut assets,
            &hanabi,
            eff.foliage,
            eff.pom,
            warm_hanabi_on_frontend,
        );
        state.startup_active = true;
        state.startup_active_preset = Some(ctx.settings.preset);
        state.startup_active_3d_frames = 0;
        state.startup_age_frames = 0;
        state.startup_last_counted_render_frame = frames_rendered;
        state.startup_batch_render_frame = frames_rendered;
        state.startup_batch_age_frames = 0;
        drain_warmup_queue(
            STARTUP_WARMUP_ITEMS_PER_BATCH,
            &mut commands,
            &mut state,
            &mut assets,
            &hanabi,
            &cameras,
            occluded,
            water_quality,
        );
        return;
    }

    if state.startup_queue.is_empty() {
        return;
    }

    // Wait for the previous batch to finish compiling and give the main window interactive
    // frames between batches before queueing the next shader unit.
    state.startup_batch_age_frames = state.startup_batch_age_frames.saturating_add(1);
    let frames_since_batch = frames_rendered.saturating_sub(state.startup_batch_render_frame);
    let batch_ready = (frames_since_batch >= STARTUP_WARMUP_COOLDOWN_RENDER_FRAMES
        && ctx.pipelines_ready.is_ready())
        || state.startup_batch_age_frames >= MAX_STARTUP_BATCH_AGE_FRAMES;
    if !batch_ready {
        return;
    }

    // Previous batch's compiled pipeline is now cached in `PipelineCache`; despawn its proxy
    // before spawning the next unit so extraction/simulation stay minimal.
    for entity in &existing_proxies {
        commands.entity(entity).try_despawn();
    }

    drain_warmup_queue(
        STARTUP_WARMUP_ITEMS_PER_BATCH,
        &mut commands,
        &mut state,
        &mut assets,
        &hanabi,
        &cameras,
        occluded,
        water_quality,
    );
    state.startup_batch_render_frame = frames_rendered;
    state.startup_batch_age_frames = 0;

    if state.startup_queue.is_empty() {
        state.startup_age_frames = 0;
        state.startup_active_3d_frames = 0;
        state.startup_last_counted_render_frame = frames_rendered;
    }
}
