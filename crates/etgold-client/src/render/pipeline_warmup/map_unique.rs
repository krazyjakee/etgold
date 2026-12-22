//! Phase-2 map-wide unique-signature pipeline warmup and proxy retirement.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::light::{EnvironmentMapLight, NotShadowCaster};
use bevy::pbr::{Lightmap, StandardMaterialKey};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;

use super::hanabi::{HanabiWarmupAssets, hanabi_combat_key, spawn_hanabi_warmup_proxies};
use super::state::{
    PipelineWarmupProxy, PipelineWarmupState, RenderPipelinesReady, WarmupPlaceholderFog,
    WarmupPlaceholderIbl, cached_pixel_image, should_retire_warmup_proxies,
};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::material::{Q3EnhancedKey, Q3EnhancedMaterial};
use crate::render::multiview::MultiviewCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::shader_remap::ShaderRemapState;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::ATTRIBUTE_FOLIAGE_SWAY_WEIGHT;
use crate::render::visual_lab::underwater::UnderwaterLensRipple;
use crate::ui::connection::MapRevealCurtain;
use crate::ui::state::UiScreen;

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
            Without<MultiviewCamera>,
        ),
    >,
}

/// Optional render-settings / occlusion / hardware-profile resources for post-process warmup.
#[derive(SystemParam)]
pub struct PostPassWarmupInputs<'w> {
    settings: Option<Res<'w, RenderSettings>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
    hw_profile: Option<Res<'w, HardwareProfileState>>,
    screen: Option<Res<'w, State<UiScreen>>>,
    curtain: Option<Res<'w, MapRevealCurtain>>,
}

/// Optional shader-remap and image resources for warming pre-built `.script` remap targets.
#[derive(SystemParam)]
pub struct RemapWarmupInputs<'w> {
    shader_remaps: Option<Res<'w, ShaderRemapState>>,
    images: Option<ResMut<'w, Assets<Image>>>,
}

/// Vertex layout and optional lightmap sampled from a scene mesh whose shader is targeted by a
/// `.script` `remapshader` command.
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
    // Capture the layout now, before GPU-only meshes release their CPU data. On
    // Metal, let the visible scene get into the serial compiler queue first.
    let defer = cfg!(target_os = "macos");
    let mut ec = commands.spawn((
        Name::new("PipelineWarmupMap"),
        PipelineWarmupProxy,
        Mesh3d(proxy_mesh),
        MeshMaterial3d(mat_handle.clone()),
        Transform::IDENTITY,
        if defer {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        },
        NoFrustumCulling,
        RenderLayers::layer(0),
    ));
    if defer {
        state.deferred_map_proxies.push(ec.id());
    }
    if not_shadow_caster {
        ec.insert(NotShadowCaster);
    }
    if let Some(lm) = lightmap {
        ec.insert(lm.clone());
    }
    true
}

fn handle_no_map_warmup(
    commands: &mut Commands,
    pipelines_ready: &RenderPipelinesReady,
    state: &mut PipelineWarmupState,
    existing_proxies: &Query<Entity, With<PipelineWarmupProxy>>,
    cameras: &MapWarmupCameras<'_, '_>,
    settings: Option<&RenderSettings>,
) {
    if state.startup_active {
        let has_active_3d_camera = cameras.primary.iter().any(|(_, cam, _)| cam.is_active);
        if state.startup_queue_empty()
            && should_retire_warmup_proxies(
                has_active_3d_camera,
                pipelines_ready,
                &mut state.startup_age_frames,
                &mut state.startup_active_3d_frames,
                &mut state.startup_last_counted_render_frame,
            )
        {
            for entity in existing_proxies {
                commands.entity(entity).try_despawn();
            }
            for cam in &cameras.placeholder_ibl {
                commands
                    .entity(cam)
                    .remove::<(WarmupPlaceholderIbl, EnvironmentMapLight)>();
            }
            let frames = state.startup_active_3d_frames;
            state.reset_startup_warmup();
            state.canonical_active = false;
            state.startup_done_preset = settings.map(|s| s.preset).or(Some(VisualPreset::EtGold));
            tracing::debug!(frames, "completed front-end startup shader pipeline warmup");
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
        for entity in existing_proxies {
            commands.entity(entity).try_despawn();
        }
        state.canonical_active = false;
        state.map_proxies_active = false;
        state.map_visible_settled = false;
        state.active_deferred_proxy = None;
        state.deferred_map_proxies.clear();
        state.last_bsp_ptr = None;
        state.active_3d_frames = 0;
        state.map_proxy_age_frames = 0;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_remap_target_proxies(
    commands: &mut Commands,
    loaded_map: &LoadedMapAssets,
    state: &mut PipelineWarmupState,
    meshes: &mut Assets<Mesh>,
    q3_materials: &Assets<Q3EnhancedMaterial>,
    shader_remaps: Option<&ShaderRemapState>,
    mut images: Option<&mut Assets<Image>>,
    seen: &mut HashSet<MapPipelineSignature>,
    tracked_sources: &HashMap<(&str, bool), Vec<RemapSourceLayout>>,
) -> usize {
    let remap_entries = match shader_remaps {
        Some(remaps) => remaps.prewarmed_warmup_entries(),
        None => &[],
    };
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
                        commands,
                        state,
                        meshes,
                        seen,
                        &entry.material,
                        mat,
                        layout.has_uv1,
                        layout.has_color,
                        layout.has_tangent,
                        layout.has_sway,
                        layout.lightmap.as_ref(),
                        not_shadow_caster,
                    ) {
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
                        images.as_deref_mut().map(|imgs| {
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
                commands,
                state,
                meshes,
                seen,
                &entry.material,
                mat,
                has_uv1,
                true,
                has_tangent,
                false,
                fallback_lm.as_ref(),
                not_shadow_caster,
            ) {
                remap_spawned += 1;
            }
        }
    }
    remap_spawned
}

/// Phase 2 (`PostUpdate`, before visibility propagation): on the frame a new BSP commits, spawn
/// one zero-area degenerate proxy per unique [`MapPipelineSignature`] across the entire map (plus
/// pre-built `.script` `remapshader` target materials) and any un-warmed `bevy_hanabi` VFX
/// proxies so out-of-frustum / objective / combat pipelines compile during the loading screen
/// instead of popping in or hitching mid-combat. Also retires startup front-end warmup proxies
/// once the render world reports idle.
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

    if bsp_ptr.is_none() && !map_load.is_loading() {
        handle_no_map_warmup(
            &mut commands,
            &pipelines_ready,
            &mut state,
            &existing_proxies,
            &cameras,
            post_pass.settings.as_deref(),
        );
        return;
    }

    // New map committed: replace Phase-1 / startup proxies with Phase-2 exact map-wide proxies.
    if bsp_ptr.is_some() && bsp_ptr != state.last_bsp_ptr {
        state.deferred_map_proxies.clear();
        state.active_deferred_proxy = None;
        state.map_visible_settled = false;
        state.last_bsp_ptr = bsp_ptr;
        state.canonical_active = false;
        state.reset_startup_warmup();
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
            // GPU-only (`RENDER_WORLD`) meshes, e.g. `.glb` game models, drop their CPU vertex
            // data once extracted (`Mesh::attribute` would panic); their layout is unknown here,
            // so they skip warm-up and compile on first draw.
            let (Ok(has_uv1), Ok(has_color), Ok(has_tangent), Ok(has_sway)) = (
                mesh.try_contains_attribute(Mesh::ATTRIBUTE_UV_1),
                mesh.try_contains_attribute(Mesh::ATTRIBUTE_COLOR),
                mesh.try_contains_attribute(Mesh::ATTRIBUTE_TANGENT),
                mesh.try_contains_attribute(ATTRIBUTE_FOLIAGE_SWAY_WEIGHT),
            ) else {
                continue;
            };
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

        let low_tier_or_few_cores = post_pass.hw_profile.as_deref().is_some_and(|hp| {
            matches!(
                hp.recommendation.tier,
                HardwareTier::Low | HardwareTier::Software
            ) || hp.snapshot.host.cpu_threads <= 4
        });
        let is_classic = post_pass
            .settings
            .as_deref()
            .is_some_and(|s| s.preset == VisualPreset::Classic);

        // Include pre-built `.script` `remapshader` target materials on Mid/High multi-core
        // hardware; skip eager remap warming on Low/<=4T to keep commit pipeline tails short.
        let remap_spawned = if low_tier_or_few_cores {
            0
        } else {
            spawn_remap_target_proxies(
                &mut commands,
                &loaded_map,
                &mut state,
                &mut meshes,
                &q3_materials,
                remap_state,
                remap_inputs.images.as_deref_mut(),
                &mut seen,
                &tracked_sources,
            )
        };
        spawned += remap_spawned;

        // Avoid dumping ~35 combat `bevy_hanabi` effects (~90+ GPU pipelines) at once during map
        // commit on macOS (Metal's synchronous serial compiler) or Classic / Low / <=4-thread
        // CPUs; weather particles still warm when active on the map.
        let combat_key = hanabi_combat_key(&hanabi);
        let need_combat = !cfg!(target_os = "macos")
            && !low_tier_or_few_cores
            && !is_classic
            && state.hanabi_combat_warmed != Some(combat_key);
        let vfx_spawned = spawn_hanabi_warmup_proxies(
            &mut commands,
            &hanabi,
            remap_inputs.images.as_deref(),
            need_combat,
            !is_classic,
        );
        if need_combat && vfx_spawned > 0 {
            state.hanabi_combat_warmed = Some(combat_key);
        }

        // Warm the underwater lens-ripple post-process shader on the commit frame with a
        // zero-strength visual no-op while the opaque loading screen covers the view.
        // `sync_underwater_lens_ripple_system` removes it automatically on the next frame if the
        // camera isn't submerged.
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

    if state.map_proxies_active {
        let state = &mut *state;
        let has_active_3d_camera = cameras.primary.iter().any(|(_, cam, _)| cam.is_active);
        let retire = should_retire_warmup_proxies(
            has_active_3d_camera,
            &pipelines_ready,
            &mut state.map_proxy_age_frames,
            &mut state.active_3d_frames,
            &mut state.last_counted_render_frame,
        );
        if !state.deferred_map_proxies.is_empty() {
            // Wait until the visible scene's pipelines have actually settled (or hit the safety
            // cap), then release the loading screen / reveal curtain immediately and trickle
            // deferred off-screen proxies one at a time during live gameplay so Metal's serial
            // compiler never stalls the map reveal.
            if !retire {
                return;
            }
            state.map_visible_settled = true;
            let loading_overlay_active = post_pass
                .screen
                .as_deref()
                .is_some_and(|s| *s.get() == UiScreen::Connecting)
                || post_pass
                    .curtain
                    .as_deref()
                    .is_some_and(MapRevealCurtain::is_visible);
            if loading_overlay_active {
                return;
            }
            if let Some(prev) = state.active_deferred_proxy.take() {
                commands.entity(prev).try_despawn();
            }
            if let Some(entity) = state.deferred_map_proxies.pop() {
                commands.entity(entity).try_insert(Visibility::Inherited);
                state.active_deferred_proxy = Some(entity);
            }
            state.active_3d_frames = 0;
            state.map_proxy_age_frames = 0;
        } else if retire {
            for entity in &existing_proxies {
                commands.entity(entity).try_despawn();
            }
            state.active_deferred_proxy = None;
            state.map_proxies_active = false;
            state.map_visible_settled = false;
        }
    }
}
