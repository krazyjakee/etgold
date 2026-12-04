//! Phase-1 canonical pipeline warmup (front-end startup and background map-load parallel prewarm).

use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::light::{
    EnvironmentMapLight, GeneratedEnvironmentMapLight, NotShadowCaster, NotShadowReceiver,
};
use bevy::pbr::{DistanceFog, Lightmap};
use bevy::prelude::*;
use bevy::render::render_resource::{Face, TextureFormat};

use super::hanabi::{HanabiWarmupAssets, hanabi_combat_key, spawn_hanabi_warmup_proxies};
use super::state::{
    PipelineWarmupProxy, PipelineWarmupState, RenderPipelinesReady, WarmupPlaceholderIbl,
    cached_pixel_image,
};
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::fog::inert_distance_fog;
use crate::render::light_beams::LightBeamMaterial;
use crate::render::lighting::SUN_SHADOW_CASTER_LAYER;
use crate::render::material::{
    Q3_EXP_POM, Q3_FLAG_IS_WATER, Q3_GLOBAL_SCENE_TEXTURE_HANDLE, Q3EnhancedExtension,
    Q3EnhancedMaterial, Q3EnhancedUniform,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::{SKY_MAIN_LAYER, SkyMaterial, SkyPortalCamera};
use crate::render::visual_lab::VisualLabConfig;
use crate::render::visual_lab::underwater::UnderwaterLensRipple;
use crate::roq::CinematicPlayerState;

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

type CanonicalQ3Spec = (bool, bool, bool, bool, bool, bool, Q3EnhancedMaterial);

#[allow(clippy::type_complexity)]
fn ensure_camera_placeholders(
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    images: &mut Assets<Image>,
    cameras: &Query<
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
    >,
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
    want_pbr: bool,
    water_unlit: bool,
    want_foliage: bool,
    want_pom: bool,
) -> Vec<CanonicalQ3Spec> {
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
                global_scene_texture: Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE),
            },
        }
    };

    let mut multi_layer_mat = make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, want_pbr);
    multi_layer_mat.extension.params.light_params.y = 1.0;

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
            want_foliage,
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
    if want_pbr && want_pom {
        let mut pom_mat = make_q3(AlphaMode::Opaque, Some(Face::Back), false, false, true);
        pom_mat.extension.params.exp_info.x = Q3_EXP_POM;
        specs.push((true, true, true, false, true, false, pom_mat));
    }
    specs
}

fn spawn_auxiliary_canonical_proxies(
    commands: &mut Commands,
    state: &mut PipelineWarmupState,
    assets: &mut CanonicalWarmupAssets<'_>,
    preset: VisualPreset,
) {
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

    if preset == VisualPreset::EtGold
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
            Without<MultiviewCamera>,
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
    if ensure_camera_placeholders(
        &mut commands,
        &mut state,
        &mut assets.images,
        &cameras,
        eff.ibl,
        ctx.pipelines_ready.frames_rendered(),
        startup_trigger,
    ) {
        return;
    }

    if map_loading {
        if state.canonical_active {
            return;
        }
        // Promote active startup warmup proxies directly into Phase-1 canonical proxies instead of
        // spawning duplicates.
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
    let water_unlit = ctx.settings.water_quality() <= 0.05;
    let specs = build_canonical_q3_specs(
        [&white, &normal, &roughness, &height],
        want_pbr,
        water_unlit,
        eff.foliage,
        eff.pom,
    );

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

    spawn_auxiliary_canonical_proxies(&mut commands, &mut state, &mut assets, ctx.settings.preset);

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
