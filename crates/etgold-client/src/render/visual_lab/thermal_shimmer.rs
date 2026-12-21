//! Depth-aware screen-space thermal shimmer / heat haze (`r_expThermalShimmer`, graduated into
//! `ET Gold`, bypassed in `Classic` and `r_expDisabledMaps`).
//!
//! Projects nearby PVS-visible heat plumes (flamethrower jets, explosions, burning wrecks, fire
//! barrels, and static fire/torch [`MapPointLight`]s) plus optional faint distant horizon shimmer
//! on sunlit desert maps into a single lightweight `Core3d` post-process pass
//! (`thermal_shimmer.wgsl`).
//!
//! Reads `ViewDepthStencilTexture` directly (with single-sampled and `MULTISAMPLED` pipelines) so
//! foreground geometry and the first-person weapon viewmodel never smear—even when `DepthPrepass`
//! is inactive. When no heat plumes or desert horizon shimmer are active (or in `Classic`,
//! underwater, or menu-occluded views), [`ThermalShimmerPost`] is detached cleanly so the pass
//! costs zero GPU time.

use std::sync::Arc;

use bevy::asset::uuid_handle;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::ecs::system::SystemParam;
use bevy::math::Affine3A;
use bevy::post_process::bloom::bloom;
use bevy::prelude::*;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex, ExtractComponent, ExtractComponentPlugin,
    UniformComponentPlugin,
};
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_depth_2d, texture_depth_2d_multisampled, uniform_buffer,
};
use bevy::render::render_resource::{
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState,
    PipelineCache, RenderPipelineDescriptor, Sampler, SamplerBindingType, SamplerDescriptor,
    ShaderStages, ShaderType, SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat,
    TextureSampleType, TextureUsages, TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget, prepare_view_targets,
};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};
use etgold_bsp::BspMap;

use super::{CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::PresentationClock;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::MapPointLight;
use crate::render::multiview::MultiviewCamera;
use crate::render::night::NightLighting;
use crate::render::occlusion::WorldViewOcclusion;
use crate::render::post_process::draw_fullscreen_post_pass;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::entity_fx::{EntityFx, EntityFxKind};
use crate::vfx::{CombatLightKind, CombatLightPool, WeatherConfig, WeatherKind};

/// Stable handle of the embedded `thermal_shimmer.wgsl` post-process shader.
pub(crate) const THERMAL_SHIMMER_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001402");

/// Embedded thermal shimmer post-process shader source (WESL).
const THERMAL_SHIMMER_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/thermal_shimmer.wgsl");

/// Maximum concurrent screen-space thermal plumes evaluated in `thermal_shimmer.wgsl`.
pub const MAX_THERMAL_SOURCES: usize = 8;

/// Maximum world distance (Quake units) at which heat sources generate local thermal plumes.
const MAX_THERMAL_PLUME_DIST: f32 = 1200.0;

/// Linear view-depth cutoff (Quake units) excluding the first-person weapon viewmodel.
const THERMAL_VIEWMODEL_NEAR_DEPTH: f32 = 28.0;

/// Linear view-depth (Quake units) at which subtle desert horizon mirage shimmer begins.
const DESERT_HORIZON_START_DEPTH: f32 = 900.0;

/// Subtle mirage strength on hot, sunlit desert maps (e.g. Oasis).
const DESERT_HORIZON_STRENGTH: f32 = 0.26;

/// Live count of active thermal shimmer sources (read by Visual Lab diagnostics).
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThermalShimmerState {
    pub active_plumes: usize,
    pub desert_horizon_active: bool,
}

/// Cached desert-detection state and reusable candidate scratch for
/// [`sync_thermal_shimmer_system`].
#[derive(Default)]
pub struct DesertMapCache {
    last_bsp_ptr: Option<usize>,
    is_desert: bool,
    candidates: Vec<HeatCandidate>,
}

/// Scans `bsp.shaders` for desert/sand material tokens so hot dry maps (*Oasis*, desert custom
/// maps) automatically receive subtle horizon mirage shimmer.
#[must_use]
fn detect_desert_map(bsp: &BspMap) -> bool {
    const DESERT_TOKENS: &[&str] = &["sand", "desert", "oasis", "dune", "siwa", "egypt", "cairo"];
    const SNOW_TOKENS: &[&str] = &["snow", "ice", "glacier", "frost", "winter"];
    let mut desert_hits = 0usize;
    let mut snow_hits = 0usize;
    let total = bsp.shaders.len().max(1);
    for shader in &bsp.shaders {
        let lower = shader.name.to_ascii_lowercase();
        if DESERT_TOKENS.iter().any(|tok| lower.contains(tok)) {
            desert_hits += 1;
        }
        if SNOW_TOKENS.iter().any(|tok| lower.contains(tok)) {
            snow_hits += 1;
        }
    }
    desert_hits >= 3
        && desert_hits > snow_hits
        && (desert_hits * 100 / total >= 4 || desert_hits >= 8)
}

/// Camera component & GPU uniform driving the thermal shimmer post-process pass.
#[derive(Component, Clone, Copy, Debug, PartialEq, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct ThermalShimmerPost {
    /// `x` = animation time (s), `y` = active plume count (`0..=8`),
    /// `z` = desert horizon shimmer strength (`0..1`), `w` = camera near plane (Quake units).
    pub params: Vec4,
    /// `x` = horizon screen-Y UV (`0..1`), `y` = viewmodel near depth cutoff,
    /// `z` = horizon shimmer start distance (Quake units), `w` = viewport aspect ratio.
    pub horizon: Vec4,
    /// Projected screen-space plumes: `xy` = anchor UV, `zw` = `(half_w_u, half_h_v)`.
    pub plume_uv: [Vec4; MAX_THERMAL_SOURCES],
    /// Projected plume depths & strengths: `x` = linear view depth, `y` = world radius,
    /// `z` = strength (`0..1`), `w` = convection speed multiplier.
    pub plume_depth: [Vec4; MAX_THERMAL_SOURCES],
}

impl ThermalShimmerPost {
    /// Zero-effect passthrough payload used while warming the render pipeline behind the loading
    /// screen.
    #[must_use]
    pub const fn warmup_noop() -> Self {
        Self {
            params: Vec4::ZERO,
            horizon: Vec4::ZERO,
            plume_uv: [Vec4::ZERO; MAX_THERMAL_SOURCES],
            plume_depth: [Vec4::ZERO; MAX_THERMAL_SOURCES],
        }
    }
}

/// One candidate 3D heat emitter before camera projection.
#[derive(Debug, Clone, Copy)]
struct HeatCandidate {
    /// World-space base position of the heat source (Bevy Y-up).
    pos: Vec3,
    /// Horizontal world radius of the rising plume (Quake units).
    world_radius: f32,
    /// Vertical world height of the rising plume (Quake units).
    world_height: f32,
    /// Base shimmer intensity (`0..=1.2`).
    strength: f32,
    /// Upward convection speed multiplier.
    speed: f32,
}

/// Projects one 3D [`HeatCandidate`] into screen-space plume parameters `(score, plume_uv,
/// plume_depth)` for `view_from_world` (`camera_tf.affine().inverse()`) and `clip_from_view`,
/// returning `None` if behind the camera, out of range, or off-screen.
#[must_use]
fn project_heat_plume(
    candidate: HeatCandidate,
    view_from_world: Affine3A,
    clip_from_view: Mat4,
    aspect: f32,
) -> Option<(f32, Vec4, Vec4)> {
    if !candidate.pos.is_finite() || candidate.strength <= 0.001 {
        return None;
    }
    let anchor = candidate.pos + Vec3::Y * (candidate.world_height * 0.45);
    let view_pos = view_from_world.transform_point3(anchor);
    // Bevy camera looks down `-Z`; reject sources behind or inside the near plane.
    let linear_depth = -view_pos.z;
    if !linear_depth.is_finite() || linear_depth < 24.0 || linear_depth > MAX_THERMAL_PLUME_DIST {
        return None;
    }

    let clip = clip_from_view * view_pos.extend(1.0);
    if !clip.is_finite() || clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let u = ndc.x * 0.5 + 0.5;
    let v = 0.5 - ndc.y * 0.5;

    // Derive apparent screen-space half-extents from projection focal lengths.
    let focal_x = clip_from_view.x_axis.x.abs().max(0.1);
    let focal_y = clip_from_view.y_axis.y.abs().max(0.1);
    let half_u = ((candidate.world_radius * focal_x) / (2.0 * linear_depth)).clamp(0.012, 0.34);
    let half_v =
        ((candidate.world_height * 0.55 * focal_y) / (2.0 * linear_depth)).clamp(0.022, 0.46);

    // Frustum cull with plume radius margin.
    if u + half_u < -0.05 || u - half_u > 1.05 || v + half_v < -0.05 || v - half_v > 1.05 {
        return None;
    }

    // Distance fade so distant torches taper away smoothly.
    let dist_fade =
        1.0 - ((linear_depth - 280.0) / (MAX_THERMAL_PLUME_DIST - 280.0)).clamp(0.0, 1.0);
    let eff_strength = (candidate.strength * dist_fade).clamp(0.0, 1.0);
    if eff_strength <= 0.01 {
        return None;
    }

    // Rank by visual prominence (area * strength, softly favoring nearer center plumes).
    let center_bias = 1.0 - (Vec2::new((u - 0.5) * aspect, v - 0.5).length() * 0.4).clamp(0.0, 0.5);
    let score = eff_strength * (half_u * half_v).sqrt() * center_bias;

    Some((
        score,
        Vec4::new(u, v, half_u, half_v),
        Vec4::new(
            linear_depth,
            candidate.world_radius,
            eff_strength,
            candidate.speed,
        ),
    ))
}

/// Computes the screen-space Y UV (`0..1`, top-down) where the camera's world horizontal plane
/// intersects the viewport, used to center distant desert horizon shimmer.
#[must_use]
fn camera_horizon_uv_y(
    camera_tf: &GlobalTransform,
    view_from_world: Affine3A,
    clip_from_view: Mat4,
) -> f32 {
    let forward = *camera_tf.forward();
    let horiz = Vec3::new(forward.x, 0.0, forward.z).normalize_or_zero();
    if horiz == Vec3::ZERO {
        return 0.5;
    }
    let far_world = camera_tf.translation() + horiz * 1000.0;
    let view_pos = view_from_world.transform_point3(far_world);
    if view_pos.z >= -1.0 {
        return 0.5;
    }
    let clip = clip_from_view * view_pos.extend(1.0);
    if !clip.is_finite() || clip.w <= 1e-4 {
        return 0.5;
    }
    (0.5 - (clip.y / clip.w) * 0.5).clamp(-0.5, 1.5)
}

/// Extracts `(near_plane, aspect_ratio)` from a Bevy camera [`Projection`].
#[must_use]
fn projection_near_and_aspect(projection: Option<&Projection>, clip_from_view: Mat4) -> (f32, f32) {
    if let Some(Projection::Perspective(p)) = projection {
        return (p.near.max(0.5), p.aspect_ratio.max(0.5));
    }
    let near = clip_from_view.w_axis.z.abs().max(0.5);
    let aspect = if clip_from_view.x_axis.x.abs() > 1e-4 {
        (clip_from_view.y_axis.y.abs() / clip_from_view.x_axis.x.abs()).clamp(0.5, 4.0)
    } else {
        16.0 / 9.0
    };
    (near, aspect)
}

/// Read-only world, weather, combat-light, and Visual Lab context for
/// [`sync_thermal_shimmer_system`].
#[derive(SystemParam)]
pub struct ThermalShimmerContext<'w> {
    clock: Option<Res<'w, PresentationClock>>,
    time: Res<'w, Time>,
    config: Res<'w, VisualLabConfig>,
    settings: Res<'w, RenderSettings>,
    loaded_map: Res<'w, LoadedMapAssets>,
    cached_eff: Option<Res<'w, CachedEffectiveVisualLab>>,
    runtime: Res<'w, VisualLabRuntimeAssets>,
    fog: Option<Res<'w, GlobalFogState>>,
    weather: Option<Res<'w, WeatherConfig>>,
    night: Option<Res<'w, NightLighting>>,
    combat_lights: Option<Res<'w, CombatLightPool>>,
    occlusion: Option<Res<'w, WorldViewOcclusion>>,
    hw_profile: Option<Res<'w, HardwareProfileState>>,
}

/// `PostUpdate`: gathers active visible heat plumes + desert horizon shimmer and attaches,
/// updates, or cleanly detaches [`ThermalShimmerPost`] on primary 3D cameras.
#[allow(clippy::type_complexity)]
pub fn sync_thermal_shimmer_system(
    mut commands: Commands,
    ctx: ThermalShimmerContext<'_>,
    mut state: ResMut<ThermalShimmerState>,
    fire_lights: Query<(&GlobalTransform, &MapPointLight, Option<&PvsCluster>)>,
    entity_fx: Query<(&GlobalTransform, &EntityFx)>,
    mut cameras: Query<
        (
            Entity,
            Option<&Camera>,
            Option<&Projection>,
            &GlobalTransform,
            Option<&mut ThermalShimmerPost>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut desert_cache: Local<DesertMapCache>,
) {
    let eff = CachedEffectiveVisualLab::resolve(
        ctx.cached_eff.as_deref(),
        &ctx.config,
        &ctx.settings,
        &ctx.loaded_map,
    );
    let skip_sw = ctx
        .hw_profile
        .as_deref()
        .is_some_and(|hp| hp.recommendation.tier == HardwareTier::Software);
    let underwater = ctx.fog.as_deref().is_some_and(|f| f.underwater);
    let occluded = ctx
        .occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    let bsp = ctx.loaded_map.bsp.as_deref();
    let bsp_ptr = ctx.loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    if desert_cache.last_bsp_ptr != bsp_ptr {
        desert_cache.last_bsp_ptr = bsp_ptr;
        desert_cache.is_desert = bsp.is_some_and(detect_desert_map);
    }

    if !eff.thermal_shimmer || skip_sw || underwater || occluded || bsp.is_none() {
        for (entity, _, _, _, current) in &mut cameras {
            if current.is_some() {
                commands.entity(entity).try_remove::<ThermalShimmerPost>();
            }
        }
        if state.active_plumes != 0 || state.desert_horizon_active {
            state.active_plumes = 0;
            state.desert_horizon_active = false;
        }
        return;
    }

    let desert_horizon = desert_cache.is_desert
        && ctx.runtime.has_sun
        && !ctx.runtime.sun_is_moon
        && ctx.weather.as_deref().map_or(WeatherKind::None, |w| w.kind) == WeatherKind::None
        && ctx.night.as_deref().map_or(0.0, |n| n.night_factor) < 0.25;
    let horizon_strength = if desert_horizon {
        DESERT_HORIZON_STRENGTH
    } else {
        0.0
    };

    let t = PresentationClock::resolve_elapsed_secs(ctx.clock.as_deref(), &ctx.time);

    // Gather world-space heat candidates into reusable local scratch (zero per-frame allocations).
    let candidates = &mut desert_cache.candidates;
    candidates.clear();

    if let Some(pool) = ctx.combat_lights.as_deref() {
        for light in pool.active_lights() {
            if light.current_intensity <= 1.0 || !light.pos.is_finite() {
                continue;
            }
            let ratio = if light.initial_intensity > 1.0 {
                (light.current_intensity / light.initial_intensity).clamp(0.0, 1.0)
            } else {
                0.5
            };
            match light.kind {
                CombatLightKind::Flamethrower => candidates.push(HeatCandidate {
                    pos: light.pos,
                    world_radius: 48.0,
                    world_height: 112.0,
                    strength: 0.95 * ratio.sqrt(),
                    speed: 1.45,
                }),
                CombatLightKind::Explosion => candidates.push(HeatCandidate {
                    pos: light.pos,
                    world_radius: (light.range * 0.30).clamp(42.0, 96.0),
                    world_height: (light.range * 0.55).clamp(72.0, 170.0),
                    strength: 1.0 * ratio.sqrt(),
                    speed: 1.65,
                }),
                CombatLightKind::BurningTank => candidates.push(HeatCandidate {
                    pos: light.pos,
                    world_radius: 62.0,
                    world_height: 145.0,
                    strength: 0.85,
                    speed: 1.15,
                }),
                CombatLightKind::MuzzleFlash | CombatLightKind::Rocket => {}
            }
        }
    }

    for (tf, fx) in &entity_fx {
        let pos = tf.translation();
        if !pos.is_finite() {
            continue;
        }
        match fx.kind {
            EntityFxKind::BarrelFire | EntityFxKind::AreaFire => candidates.push(HeatCandidate {
                pos,
                world_radius: 36.0,
                world_height: 92.0,
                strength: 0.78,
                speed: 1.15,
            }),
            EntityFxKind::BurningWreck => candidates.push(HeatCandidate {
                pos,
                world_radius: 64.0,
                world_height: 150.0,
                strength: 0.88,
                speed: 1.10,
            }),
            EntityFxKind::FlameChunk | EntityFxKind::FlameStream => {
                candidates.push(HeatCandidate {
                    pos,
                    world_radius: 44.0,
                    world_height: 98.0,
                    strength: 0.92,
                    speed: 1.50,
                })
            }
            EntityFxKind::BodyFire => candidates.push(HeatCandidate {
                pos,
                world_radius: 26.0,
                world_height: 70.0,
                strength: 0.65,
                speed: 1.35,
            }),
            _ => {}
        }
    }

    let default_proj = Projection::default();
    let mut reported_plumes = 0usize;

    for (entity, camera, projection, cam_tf, current) in &mut cameras {
        let cam_pos = cam_tf.translation();
        let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(bevy_to_et_pos(cam_pos)));
        let clip_from_view = camera
            .map(Camera::clip_from_view)
            .filter(|m| *m != Mat4::IDENTITY && m.is_finite())
            .unwrap_or_else(|| projection.unwrap_or(&default_proj).get_clip_from_view());
        if !clip_from_view.is_finite() {
            if current.is_some() {
                commands.entity(entity).try_remove::<ThermalShimmerPost>();
            }
            continue;
        }
        let (near_plane, aspect) = projection_near_and_aspect(projection, clip_from_view);
        let view_from_world = cam_tf.affine().inverse();

        // Project top-K most prominent visible plumes (combat/entity heat + PVS-visible static fire
        // lights).
        let mut ranked: [(f32, Vec4, Vec4); MAX_THERMAL_SOURCES] =
            [(f32::NEG_INFINITY, Vec4::ZERO, Vec4::ZERO); MAX_THERMAL_SOURCES];
        let mut count = 0usize;

        let mut push_candidate = |cand: HeatCandidate| {
            let Some((score, uv, depth)) =
                project_heat_plume(cand, view_from_world, clip_from_view, aspect)
            else {
                return;
            };
            if count < MAX_THERMAL_SOURCES {
                ranked[count] = (score, uv, depth);
                count += 1;
                ranked[..count].sort_by(|a, b| b.0.total_cmp(&a.0));
            } else if score > ranked[MAX_THERMAL_SOURCES - 1].0 {
                ranked[MAX_THERMAL_SOURCES - 1] = (score, uv, depth);
                ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
            }
        };

        for &cand in candidates.iter() {
            if let Some(bsp) = bsp {
                let cluster = bsp.point_cluster(bevy_to_et_pos(cand.pos));
                if !bsp.is_cluster_visible(cam_cluster, cluster) {
                    continue;
                }
            }
            push_candidate(cand);
        }

        let max_d2 = MAX_THERMAL_PLUME_DIST * MAX_THERMAL_PLUME_DIST;
        for (light_tf, light, pvs) in &fire_lights {
            if !light.is_fire {
                continue;
            }
            let pos = light_tf.translation();
            if !pos.is_finite() || pos.distance_squared(cam_pos) > max_d2 {
                continue;
            }
            if let Some(bsp) = bsp {
                let visible = match pvs {
                    Some(p) => p.is_visible_from(bsp, cam_cluster),
                    None => {
                        bsp.is_cluster_visible(cam_cluster, bsp.point_cluster(bevy_to_et_pos(pos)))
                    }
                };
                if !visible {
                    continue;
                }
            }
            push_candidate(HeatCandidate {
                pos,
                world_radius: 34.0,
                world_height: 88.0,
                strength: 0.72,
                speed: 1.05,
            });
        }

        reported_plumes = reported_plumes.max(count);

        if count == 0 && horizon_strength <= 0.001 {
            if current.is_some() {
                commands.entity(entity).try_remove::<ThermalShimmerPost>();
            }
            continue;
        }

        let mut plume_uv = [Vec4::ZERO; MAX_THERMAL_SOURCES];
        let mut plume_depth = [Vec4::ZERO; MAX_THERMAL_SOURCES];
        for i in 0..count {
            plume_uv[i] = ranked[i].1;
            plume_depth[i] = ranked[i].2;
        }
        let horizon_y = camera_horizon_uv_y(cam_tf, view_from_world, clip_from_view);

        let next = ThermalShimmerPost {
            params: Vec4::new(t, count as f32, horizon_strength, near_plane),
            horizon: Vec4::new(
                horizon_y,
                THERMAL_VIEWMODEL_NEAR_DEPTH,
                DESERT_HORIZON_START_DEPTH,
                aspect,
            ),
            plume_uv,
            plume_depth,
        };
        match current {
            Some(mut cur) => {
                if *cur != next {
                    *cur = next;
                }
            }
            None => {
                commands.entity(entity).try_insert(next);
            }
        }
    }

    if state.active_plumes != reported_plumes || state.desert_horizon_active != desert_horizon {
        state.active_plumes = reported_plumes;
        state.desert_horizon_active = desert_horizon;
    }
}

/// Registers the thermal shimmer post-process shader and render-graph pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct ThermalShimmerPlugin;

/// Register the embedded `thermal_shimmer.wgsl` shader under [`THERMAL_SHIMMER_SHADER_HANDLE`].
pub(crate) fn register_thermal_shimmer_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &THERMAL_SHIMMER_SHADER_HANDLE,
        "thermal_shimmer.wgsl",
        "embedded://etgold_client/thermal_shimmer.wesl",
        crate::render::shader_reload::ShaderKind::Wesl,
        THERMAL_SHIMMER_SHADER_SOURCE,
    );
}

impl Plugin for ThermalShimmerPlugin {
    fn build(&self, app: &mut App) {
        register_thermal_shimmer_shader(app);
        app.init_resource::<ThermalShimmerState>()
            .add_plugins((
                ExtractComponentPlugin::<ThermalShimmerPost>::default(),
                UniformComponentPlugin::<ThermalShimmerPost>::default(),
            ))
            .add_systems(
                PostUpdate,
                sync_thermal_shimmer_system
                    .after(bevy::transform::TransformSystems::Propagate)
                    .after(bevy::camera::CameraUpdateSystems),
            );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<ThermalShimmerPipeline>>()
            .add_systems(RenderStartup, init_thermal_shimmer_pipeline)
            .add_systems(
                Render,
                configure_thermal_shimmer_depth_usage
                    .after(prepare_view_targets)
                    .in_set(RenderSystems::PrepareViews)
                    .ambiguous_with(RenderSystems::PrepareViews),
            )
            .add_systems(
                Render,
                prepare_thermal_shimmer_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                thermal_shimmer_pass
                    .after(bloom)
                    .before(tonemapping)
                    .in_set(Core3dSystems::PostProcess),
            );
    }
}

/// Render-world pipeline resources for [`thermal_shimmer_pass`].
#[derive(Resource)]
struct ThermalShimmerPipeline {
    layout_single: BindGroupLayoutDescriptor,
    layout_multisampled: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_thermal_shimmer_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let color_tex = texture_2d(TextureSampleType::Float { filterable: true });
    let filt_sampler = sampler(SamplerBindingType::Filtering);
    let uniform = uniform_buffer::<ThermalShimmerPost>(true);

    let layout_single = BindGroupLayoutDescriptor::new(
        "etgold_thermal_shimmer_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (color_tex, filt_sampler, texture_depth_2d(), uniform),
        ),
    );
    let layout_multisampled = BindGroupLayoutDescriptor::new(
        "etgold_thermal_shimmer_layout_ms",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                color_tex,
                filt_sampler,
                texture_depth_2d_multisampled(),
                uniform,
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(ThermalShimmerPipeline {
        layout_single,
        layout_multisampled,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ThermalShimmerPipelineKey {
    format: TextureFormat,
    multisampled: bool,
}

impl SpecializedRenderPipeline for ThermalShimmerPipeline {
    type Key = ThermalShimmerPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("etgold_thermal_shimmer".into()),
            layout: vec![if key.multisampled {
                self.layout_multisampled.clone()
            } else {
                self.layout_single.clone()
            }],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: THERMAL_SHIMMER_SHADER_HANDLE,
                shader_defs: if key.multisampled {
                    vec!["MULTISAMPLED".into()]
                } else {
                    Vec::new()
                },
                targets: vec![Some(ColorTargetState {
                    format: key.format,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

/// Per-view specialized thermal shimmer pipeline (`bool` = multisampled depth texture).
#[derive(Component)]
struct ViewThermalShimmerPipeline(CachedRenderPipelineId, bool);

/// Ensure the main scene depth buffer carries `TEXTURE_BINDING` while thermal shimmer is active.
fn configure_thermal_shimmer_depth_usage(
    mut cameras: Query<&mut Camera3d, With<ThermalShimmerPost>>,
) {
    for mut camera_3d in &mut cameras {
        let mut usages = TextureUsages::from(camera_3d.depth_texture_usages);
        if !usages.contains(TextureUsages::TEXTURE_BINDING) {
            usages |= TextureUsages::TEXTURE_BINDING;
            camera_3d.depth_texture_usages = usages.into();
        }
    }
}

fn prepare_thermal_shimmer_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<ThermalShimmerPipeline>>,
    pipeline: Res<ThermalShimmerPipeline>,
    views: Query<(Entity, &ExtractedView, Option<&Msaa>), With<ThermalShimmerPost>>,
) {
    for (entity, view, msaa) in &views {
        let multisampled = msaa.is_some_and(|m| *m != Msaa::Off);
        let id = pipelines.specialize(
            &pipeline_cache,
            &pipeline,
            ThermalShimmerPipelineKey {
                format: view.target_format,
                multisampled,
            },
        );
        commands
            .entity(entity)
            .insert(ViewThermalShimmerPipeline(id, multisampled));
    }
}

#[allow(clippy::type_complexity)]
fn thermal_shimmer_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewDepthStencilTexture,
            &ViewThermalShimmerPipeline,
            &DynamicUniformIndex<ThermalShimmerPost>,
        ),
        With<ThermalShimmerPost>,
    >,
    shimmer_pipeline: Res<ThermalShimmerPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<ThermalShimmerPost>>,
    mut ctx: RenderContext,
    mut cached: Local<Option<(BufferId, TextureViewId, TextureViewId, bool, BindGroup)>>,
) {
    let (target, depth_tex, view_pipeline, uniform_index) = view.into_inner();
    let depth_texture = depth_tex.texture();
    if !depth_texture
        .usage()
        .contains(TextureUsages::TEXTURE_BINDING)
        || (depth_texture.sample_count() > 1) != view_pipeline.1
    {
        return;
    }
    let Some(depth_view) = depth_tex.attachment.depth_stencil_views().depth_only_view() else {
        return;
    };
    let Some(pipeline) = pipeline_cache.get_render_pipeline(view_pipeline.0) else {
        return;
    };
    let Some(buffer) = uniforms.buffer() else {
        return;
    };
    let Some(uniform_binding) = uniforms.binding() else {
        return;
    };
    let buffer_id = buffer.id();
    let multisampled = view_pipeline.1;
    let layout = if multisampled {
        &shimmer_pipeline.layout_multisampled
    } else {
        &shimmer_pipeline.layout_single
    };

    let post = target.post_process_write();
    let bind_group = match &mut *cached {
        Some((b, src, depth, ms, bg))
            if *b == buffer_id
                && *src == post.source.id()
                && *depth == depth_view.id()
                && *ms == multisampled =>
        {
            bg
        }
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_thermal_shimmer_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &shimmer_pipeline.sampler,
                    depth_view,
                    uniform_binding,
                )),
            );
            &mut slot
                .insert((
                    buffer_id,
                    post.source.id(),
                    depth_view.id(),
                    multisampled,
                    bg,
                ))
                .4
        }
    };

    draw_fullscreen_post_pass(
        &mut ctx,
        "etgold_thermal_shimmer_pass",
        post.destination,
        pipeline,
        bind_group,
        &[uniform_index.index()],
    );
}

#[cfg(test)]
mod tests {
    use bevy::camera::CameraProjection;

    use super::*;

    #[test]
    fn project_heat_plume_rejects_behind_camera_and_projects_in_front() {
        let cam_tf = GlobalTransform::from_translation(Vec3::ZERO);
        let view_from_world = cam_tf.affine().inverse();
        let proj = PerspectiveProjection {
            fov: std::f32::consts::FRAC_PI_2,
            aspect_ratio: 16.0 / 9.0,
            near: 4.0,
            far: 10_000.0,
            ..default()
        };
        let clip_from_view = proj.get_clip_from_view();

        let behind = HeatCandidate {
            pos: Vec3::new(0.0, 0.0, 200.0),
            world_radius: 40.0,
            world_height: 80.0,
            strength: 0.9,
            speed: 1.0,
        };
        assert!(
            project_heat_plume(behind, view_from_world, clip_from_view, proj.aspect_ratio)
                .is_none()
        );

        let ahead = HeatCandidate {
            pos: Vec3::new(0.0, -36.0, -240.0),
            world_radius: 40.0,
            world_height: 80.0,
            strength: 0.9,
            speed: 1.2,
        };
        let (score, uv, depth) =
            project_heat_plume(ahead, view_from_world, clip_from_view, proj.aspect_ratio)
                .expect("plume in front of camera projects");
        assert!(score > 0.0);
        assert!((uv.x - 0.5).abs() < 0.05);
        assert!((uv.y - 0.5).abs() < 0.05);
        assert!((depth.x - 240.0).abs() < 1.0);
        assert!(depth.z > 0.5);
    }

    #[test]
    fn warmup_noop_payload_is_zeroed() {
        let noop = ThermalShimmerPost::warmup_noop();
        assert_eq!(noop.params, Vec4::ZERO);
        assert_eq!(noop.horizon, Vec4::ZERO);
    }
}
