//! Night lighting realism (`r_expNightLighting`, graduated into `ET Gold`; `r_expLampShadows`,
//! experimental opt-in).
//!
//! Night maps are detected from the map sun's calibrated base illuminance (moonlit Gold Rush,
//! stormy Radar, ...). On those maps, scaled by the night weight and `r_expNightLighting`:
//!
//! - **Glow**: lamp coronas, lit windows and other additive/emissive surfaces are pushed into HDR
//!   (> 1.0 linear) so a high-threshold, night-only [`Bloom`](bevy::post_process::bloom::Bloom)
//!   blooms them without ever touching dark plaster (see `presets.rs`, `flares.rs`,
//!   `q3_enhanced.wgsl`). Static lit windows get per-window brightness / warmth variation.
//! - **Night vision** ([`NightLightingPost`] pass, `night_lighting.wgsl`): analytic in-air lamp
//!   scattering plus a mesopic / scotopic (Purkinje) response that drains colour from moonlit
//!   areas toward a cool rod-weighted blue-grey while lamp pools keep full warm colour.
//! - **Grading**: the flat night exposure lift is partly replaced by a shadow-only lift
//!   (`visual_lab::mood::compose_etgold_hdr_color_grading`), widening the lamp / moonlight ratio.
//! - **Lamp specular**: the static [`MapPointLight`] budget is re-ranked by proximity so the
//!   nearest lamps light damp cobbles with real specular glints (diffuse stays baked).
//! - **Eye adaptation**: a narrow (`-0.5..=+0.35` EV) [`AutoExposure`].
//! - **Lamp shadows** (`r_expLampShadows`): handled in `visual_lab::lights`.

use bevy::asset::uuid_handle;
use bevy::camera::Hdr;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::curve::cubic_splines::LinearSpline;
use bevy::post_process::auto_exposure::{AutoExposure, AutoExposureCompensationCurve};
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
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState, Operations,
    PipelineCache, RenderPassColorAttachment, RenderPassDescriptor, RenderPipelineDescriptor,
    Sampler, SamplerBindingType, SamplerDescriptor, ShaderStages, ShaderType,
    SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget, prepare_view_targets,
};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::bsp_loader::{LoadedMapAssets, PvsCluster};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::flares::{FlareBillboard, FlareFixtureAnchor, flare_linear_color};
use super::fog::GlobalFogState;
use super::lighting::{MapPointLight, MapSunLight};
use super::presets::{RenderSettings, VisualPreset};
use super::sky::SkyPortalCamera;
use super::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};

/// Stable handle of the embedded `night_lighting.wgsl` post-process shader.
pub const NIGHT_LIGHTING_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("6e1c0a52-8f1b-4c2e-9d3a-00000000a1b7");

/// Embedded night lighting post-process shader source (WESL).
pub const NIGHT_LIGHTING_SHADER_SOURCE: &str =
    include_str!("../../assets/shaders/night_lighting.wgsl");

/// Below this effective [`NightLighting::amount`] every night feature is switched off.
pub const NIGHT_LIGHTING_EPSILON: f32 = 0.02;

/// User-facing (`r_bloomIntensity` scale) bloom intensity at full night: only HDR > 1.0 lamp
/// cores and lit windows bloom (threshold from [`super::presets::make_bloom`]).
pub const NIGHT_BLOOM_INTENSITY: f32 = 0.22;

/// Extra corona core HDR gain at full night (`flares::CORONA_HDR_GAIN * (1 + amount * k)`).
/// Kept low: the lamp glass itself is pushed into HDR at night, the corona only adds the halo.
pub const NIGHT_CORONA_BOOST: f32 = 1.0;

/// Maximum Purkinje (scotopic) colour drain in moonlit areas at full night.
pub const NIGHT_PURKINJE_STRENGTH: f32 = 0.72;

/// Pre-tonemap linear luminance below which rods fully take over (scaled by night amount).
pub const NIGHT_MESOPIC_LOW: f32 = 0.012;

/// Pre-tonemap linear luminance above which lamp-lit colour vision is untouched.
pub const NIGHT_MESOPIC_HIGH: f32 = 0.30;

/// Maximum lamp scattering sources fed to the post pass (matches `night_lighting.wgsl`).
pub const MAX_NIGHT_SCATTER_LAMPS: usize = 8;

/// Base in-air scattering radiance scale of a corona at full night (`sigma * I`).
pub const NIGHT_SCATTER_STRENGTH: f32 = 0.10;

/// Extra scattering multiplier when the map has global fog (`fogvars`).
pub const NIGHT_SCATTER_FOG_BOOST: f32 = 1.3;

/// Coronas farther than this (Quake units) never contribute in-air scattering.
pub const NIGHT_SCATTER_MAX_DIST: f32 = 3000.0;

/// Soft cap of the summed lamp glow (linear HDR) so a lamp at the eye never floods the frame.
pub const NIGHT_SCATTER_CAP: f32 = 0.30;

/// Maximum dimming of the moonlit midrange (pre-tonemap luminance ~`0.06..0.15`) at full night.
pub const NIGHT_MOONLIT_DIM: f32 = 0.20;

/// Moonlight tint of the scotopic response before luminance normalization (cool blue-grey).
pub const MOONLIGHT_TINT: Vec3 = Vec3::new(0.84, 0.94, 1.12);

/// Narrow eye-adaptation bounds (EV): darken up to this when staring into lamp pools ...
pub const NIGHT_ADAPT_MIN_EV: f32 = -0.5;
/// ... and brighten up to this in dark alleys (kept small for competitive readability).
pub const NIGHT_ADAPT_MAX_EV: f32 = 0.35;
/// Scene average log2 luminance that receives zero adaptation (typical moonlit ET street).
pub const NIGHT_ADAPT_REFERENCE_LOG_LUM: f32 = -3.2;
/// Adaptation response (EV per EV of scene average) inside the bounds.
pub const NIGHT_ADAPT_SLOPE: f32 = 0.35;

/// How often (seconds) the nearest-lamp specular budget is re-ranked.
const LAMP_BUDGET_INTERVAL: f32 = 0.2;

/// Raw night factor (`0..=1`) of a map sun's calibrated base illuminance (lux): daylight / snow
/// maps (Fuel Dump 2156, Oasis 1954, Battery 1549) stay `0.0`, moonlit Gold Rush (739) ~`0.39`,
/// stormy Radar (233) `1.0`.
#[must_use]
pub fn night_factor_from_sun_illuminance(base_illuminance: f32) -> f32 {
    if !base_illuminance.is_finite() {
        return 0.0;
    }
    ((1050.0 - base_illuminance) / 800.0).clamp(0.0, 1.0)
}

/// Smooth night weight (`0..=1`) of a raw night factor: dusk maps get a partial effect, deep
/// night maps the full one.
#[must_use]
pub fn night_weight(night_factor: f32) -> f32 {
    if !night_factor.is_finite() {
        return 0.0;
    }
    let t = ((night_factor - 0.10) / 0.60).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Resolved night lighting state of the loaded map (updated only when it changes).
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Reflect)]
#[reflect(Resource)]
pub struct NightLighting {
    /// Raw night factor of the map sun (`0..=1`, independent of the cvar / preset).
    pub night_factor: f32,
    /// Effective night feature strength (`0..=1`): night weight × `r_expNightLighting`, or `0`
    /// outside `ET Gold` HDR.
    pub amount: f32,
    /// Lamp model shadows requested (`r_expLampShadows`, only while [`Self::active`]).
    pub lamp_shadows: bool,
}

impl NightLighting {
    /// Whether any night feature runs.
    #[must_use]
    pub fn active(&self) -> bool {
        self.amount > NIGHT_LIGHTING_EPSILON
    }

    /// Effective strength, `0.0` when inactive.
    #[must_use]
    pub fn effective_amount(&self) -> f32 {
        if self.active() { self.amount } else { 0.0 }
    }
}

/// Resolves [`NightLighting`] for the inputs (pure helper of [`update_night_lighting_system`]).
#[must_use]
pub fn resolve_night_lighting(
    settings: &RenderSettings,
    strength: f32,
    lamp_shadows: bool,
    sun_base_illuminance: Option<f32>,
) -> NightLighting {
    let night_factor = sun_base_illuminance.map_or(0.0, night_factor_from_sun_illuminance);
    let supported = settings.preset == VisualPreset::EtGold && settings.profile().hdr_enabled;
    let strength = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let raw = if supported {
        night_weight(night_factor) * strength
    } else {
        0.0
    };
    // Quantize so tiny float noise never re-triggers camera / material updates.
    let amount = (raw * 256.0).round() / 256.0;
    NightLighting {
        night_factor,
        amount,
        lamp_shadows: lamp_shadows && amount > NIGHT_LIGHTING_EPSILON,
    }
}

/// Keeps [`NightLighting`] in sync with the map sun, preset and cvars (writes only on change).
pub fn update_night_lighting_system(
    settings: Res<RenderSettings>,
    config: Res<VisualLabConfig>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    suns: Query<&MapSunLight>,
    mut night: ResMut<NightLighting>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let sun = suns.iter().next().map(|s| s.base_illuminance);
    let next = resolve_night_lighting(&settings, eff.night_lighting, eff.lamp_shadows, sun);
    if *night != next {
        tracing::debug!(
            night_factor = next.night_factor,
            amount = next.amount,
            lamp_shadows = next.lamp_shadows,
            "night lighting changed"
        );
        *night = next;
    }
}

/// Pushes the night corona HDR boost into the flare materials' global gain.
pub fn sync_night_corona_gain_system(night: Res<NightLighting>) {
    if !night.is_changed() {
        return;
    }
    super::flares::set_corona_night_multiplier(1.0 + night.effective_amount() * NIGHT_CORONA_BOOST);
}

/// Persistent state of [`night_lamp_budget_system`].
#[derive(Default)]
pub struct NightLampBudgetState {
    was_active: bool,
    timer: f32,
    last_eye: Option<Vec3>,
    scratch: Vec<(f32, Entity)>,
}

/// Re-ranks the static [`MapPointLight`] budget by proximity on night maps so the nearest
/// visible lamps (not the globally brightest ones) drive real-time specular glints on damp
/// stone; restores the static priority ranking once night lighting turns off.
#[allow(clippy::type_complexity)]
pub fn night_lamp_budget_system(
    time: Res<Time>,
    night: Res<NightLighting>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
    mut lights: Query<(
        Entity,
        &mut MapPointLight,
        &GlobalTransform,
        &mut Visibility,
        Option<&PvsCluster>,
    )>,
    mut state: Local<NightLampBudgetState>,
) {
    let max_lights = settings.profile().max_point_lights;
    let active = night.active() && max_lights > 0;
    if !active {
        if state.was_active {
            for (_, mut meta, _, mut vis, _) in &mut lights {
                if meta.budget_rank != meta.static_rank {
                    meta.budget_rank = meta.static_rank;
                }
                vis.set_if_neq(if meta.static_rank < max_lights {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            state.was_active = false;
            state.last_eye = None;
        }
        return;
    }

    let Some(eye) = cameras.iter().next().map(GlobalTransform::translation) else {
        return;
    };
    state.timer -= time.delta_secs();
    let moved = state
        .last_eye
        .is_none_or(|last| last.distance_squared(eye) > 48.0 * 48.0);
    if state.was_active && !moved && state.timer > 0.0 && !settings.is_changed() {
        return;
    }
    state.timer = LAMP_BUDGET_INTERVAL;
    state.last_eye = Some(eye);
    state.was_active = true;

    let bsp = loaded_map
        .bsp
        .as_deref()
        .filter(|_| settings.pvs_culling_enabled);
    let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(bevy_to_et_pos(eye)));

    let state = &mut *state;
    state.scratch.clear();
    for (entity, meta, tf, _, pvs) in &lights {
        let dist_sq = tf.translation().distance_squared(eye);
        // PVS-invisible lamps cannot light a visible surface: rank them after every visible one.
        let hidden_penalty = match (bsp, pvs) {
            (Some(b), Some(p)) if !p.is_visible_from(b, cam_cluster) => 1e12,
            _ => 0.0,
        };
        // Slight static-priority tie-break so equally distant lamps keep a stable order.
        let score = dist_sq + hidden_penalty + meta.static_rank as f32;
        state.scratch.push((score, entity));
    }
    state.scratch.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (rank, &(_, entity)) in state.scratch.iter().enumerate() {
        let Ok((_, mut meta, _, mut vis, _)) = lights.get_mut(entity) else {
            continue;
        };
        if meta.budget_rank != rank {
            meta.budget_rank = rank;
        }
        vis.set_if_neq(if rank < max_lights {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Builds the narrow night eye-adaptation compensation curve: `target_ev - avg` is
/// `clamp((reference - avg) * slope, min, max)` over the whole `-8..=8` metering range.
#[must_use]
pub fn night_adaptation_curve() -> Option<AutoExposureCompensationCurve> {
    let r = NIGHT_ADAPT_REFERENCE_LOG_LUM;
    let lo_x = r - NIGHT_ADAPT_MAX_EV / NIGHT_ADAPT_SLOPE;
    let hi_x = r - NIGHT_ADAPT_MIN_EV / NIGHT_ADAPT_SLOPE;
    AutoExposureCompensationCurve::from_curve(LinearSpline::new([
        Vec2::new(-8.0, -8.0 + NIGHT_ADAPT_MAX_EV),
        Vec2::new(lo_x, lo_x + NIGHT_ADAPT_MAX_EV),
        Vec2::new(hi_x, hi_x + NIGHT_ADAPT_MIN_EV),
        Vec2::new(8.0, 8.0 + NIGHT_ADAPT_MIN_EV),
    ]))
    .ok()
}

/// Night eye-adaptation [`AutoExposure`] settings using `curve`.
#[must_use]
pub fn night_auto_exposure(curve: Handle<AutoExposureCompensationCurve>) -> AutoExposure {
    AutoExposure {
        range: -8.0..=8.0,
        // Ignore the darkest sky / shadow and brightest bulb samples when metering.
        filter: 0.15..=0.85,
        speed_brighten: 0.9,
        speed_darken: 1.6,
        exponential_transition_distance: 0.5,
        compensation_curve: curve,
        ..default()
    }
}

/// Attaches the narrow night [`AutoExposure`] to HDR main cameras while night lighting is active
/// (requires `AutoExposurePlugin`; silently skipped without it).
#[allow(clippy::type_complexity)]
pub fn sync_night_auto_exposure_system(
    mut commands: Commands,
    night: Res<NightLighting>,
    curves: Option<ResMut<Assets<AutoExposureCompensationCurve>>>,
    cameras: Query<
        (Entity, Has<Hdr>, Has<AutoExposure>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
    mut curve: Local<Option<Handle<AutoExposureCompensationCurve>>>,
) {
    let Some(mut curves) = curves else {
        return;
    };
    for (entity, hdr, has) in &cameras {
        let want = night.active() && hdr;
        if want && !has {
            let handle = match curve.as_ref() {
                Some(h) if curves.contains(h) => h.clone(),
                _ => {
                    let Some(c) = night_adaptation_curve() else {
                        continue;
                    };
                    let h = curves.add(c);
                    *curve = Some(h.clone());
                    h
                }
            };
            commands
                .entity(entity)
                .try_insert(night_auto_exposure(handle));
        } else if !want && has {
            commands.entity(entity).try_remove::<AutoExposure>();
        }
    }
}

/// Camera component driving the night lighting post-process (also its GPU uniform).
#[derive(Component, Clone, Copy, Debug, PartialEq, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct NightLightingPost {
    /// `x` = Purkinje strength, `y` / `z` = mesopic low / high luminance, `w` = lamp count.
    pub params: Vec4,
    /// `rgb` = luminance-normalized moonlight tint, `a` = moonlit midrange dimming.
    pub moon_tint: Vec4,
    /// `x` = `tan(fov_x / 2)`, `y` = `tan(fov_y / 2)`, `z` = glow soft cap, `w` = near plane.
    pub proj: Vec4,
    /// `xyz` = lamp view-space position (Bevy units), `w` = minimum ray distance.
    pub lamp_pos: [Vec4; MAX_NIGHT_SCATTER_LAMPS],
    /// `rgb` = lamp scattering radiance scale.
    pub lamp_col: [Vec4; MAX_NIGHT_SCATTER_LAMPS],
}

impl NightLightingPost {
    /// Purkinje strength.
    #[must_use]
    pub fn purkinje(&self) -> f32 {
        self.params.x
    }

    /// Number of active scattering lamps.
    #[must_use]
    pub fn lamp_count(&self) -> usize {
        self.params.w as usize
    }
}

/// Luminance-normalized [`MOONLIGHT_TINT`] (`rec709` luminance = 1).
#[must_use]
pub fn normalized_moon_tint() -> Vec3 {
    let lum = MOONLIGHT_TINT.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    MOONLIGHT_TINT / lum.max(1e-3)
}

/// One scattering lamp candidate in world space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScatterLamp {
    /// Bevy world position.
    pub pos: Vec3,
    /// Linear colour × visibility × scale.
    pub radiance: Vec3,
    /// Bulb radius (minimum ray distance).
    pub radius: f32,
}

/// Builds the post-process uniform for a camera at `cam` with vertical FOV `fov_y` / `aspect`
/// and perspective `near` plane (used to linearize the reverse-Z scene depth).
/// Lamps are ranked by `radiance / distance`; at most [`MAX_NIGHT_SCATTER_LAMPS`] are kept.
#[must_use]
pub fn build_night_lighting_post(
    amount: f32,
    scatter_scale: f32,
    cam: &GlobalTransform,
    fov_y: f32,
    aspect: f32,
    near: f32,
    lamps: &mut Vec<ScatterLamp>,
) -> NightLightingPost {
    let amount = amount.clamp(0.0, 1.0);
    let eye = cam.translation();
    lamps.retain(|l| {
        let d = l.pos.distance(eye);
        l.radiance.max_element() > 1e-4 && d.is_finite() && d < NIGHT_SCATTER_MAX_DIST
    });
    lamps.sort_by(|a, b| {
        let sa = a.radiance.max_element() / a.pos.distance(eye).max(1.0);
        let sb = b.radiance.max_element() / b.pos.distance(eye).max(1.0);
        sb.total_cmp(&sa)
    });
    lamps.truncate(MAX_NIGHT_SCATTER_LAMPS);

    let view_from_world = cam.affine().inverse();
    let mut lamp_pos = [Vec4::ZERO; MAX_NIGHT_SCATTER_LAMPS];
    let mut lamp_col = [Vec4::ZERO; MAX_NIGHT_SCATTER_LAMPS];
    let scale = NIGHT_SCATTER_STRENGTH * scatter_scale * amount;
    for (i, lamp) in lamps.iter().enumerate() {
        let v = view_from_world.transform_point3(lamp.pos);
        lamp_pos[i] = v.extend(lamp.radius.max(1.0));
        lamp_col[i] = (lamp.radiance * scale).extend(0.0);
    }
    let tan_y = (fov_y.clamp(0.1, 3.0) * 0.5).tan();
    let tan_x = tan_y * aspect.clamp(0.1, 10.0);
    NightLightingPost {
        params: Vec4::new(
            NIGHT_PURKINJE_STRENGTH * amount,
            NIGHT_MESOPIC_LOW,
            NIGHT_MESOPIC_HIGH,
            lamps.len() as f32,
        ),
        moon_tint: normalized_moon_tint().extend(NIGHT_MOONLIT_DIM * amount),
        proj: Vec4::new(
            tan_x,
            tan_y,
            NIGHT_SCATTER_CAP,
            if near.is_finite() {
                near.max(1e-3)
            } else {
                0.1
            },
        ),
        lamp_pos,
        lamp_col,
    }
}

/// Attaches / updates / removes [`NightLightingPost`] on HDR main cameras. Runs after
/// `flares::update_flares_system` so corona occlusion fades of this frame drive the scattering.
#[allow(clippy::type_complexity)]
pub fn sync_night_lighting_post_system(
    mut commands: Commands,
    night: Res<NightLighting>,
    fog: Option<Res<GlobalFogState>>,
    flares: Query<(
        &FlareBillboard,
        Option<&FlareFixtureAnchor>,
        Option<&RenderLayers>,
    )>,
    mut cameras: Query<
        (
            Entity,
            &GlobalTransform,
            &Projection,
            Has<Hdr>,
            Option<&mut NightLightingPost>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
    mut lamps: Local<Vec<ScatterLamp>>,
) {
    let amount = night.effective_amount();
    let fog_scale = if fog.as_deref().is_some_and(|f| f.map.is_some()) {
        NIGHT_SCATTER_FOG_BOOST
    } else {
        1.0
    };
    for (entity, cam, projection, hdr, current) in &mut cameras {
        if amount <= 0.0 || !hdr {
            if current.is_some() {
                commands.entity(entity).try_remove::<NightLightingPost>();
            }
            continue;
        }
        let (fov_y, aspect, near) = match projection {
            Projection::Perspective(p) => (p.fov, p.aspect_ratio, p.near),
            _ => (std::f32::consts::FRAC_PI_2, 1.0, 0.1),
        };
        lamps.clear();
        for (flare, anchor, layers) in &flares {
            if layers.is_some_and(|l| *l == RenderLayers::none()) {
                continue;
            }
            let vis = flare.fade.intensity;
            // Scatter from the lamp fixture the corona belongs to, not the mapper's offset origin.
            let emitter = FlareFixtureAnchor::emitter(anchor, flare);
            if vis <= 1e-3 || !emitter.is_finite() {
                continue;
            }
            let scale = flare.source.scale.clamp(0.25, 3.0);
            lamps.push(ScatterLamp {
                pos: et_to_bevy_pos(emitter),
                radiance: flare_linear_color(flare.source.color) * (vis * scale.sqrt()),
                radius: 4.0 + 3.0 * scale,
            });
        }
        let next =
            build_night_lighting_post(amount, fog_scale, cam, fov_y, aspect, near, &mut lamps);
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
}

/// Registers night lighting resources, systems and the night post-process pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct NightLightingPlugin;

impl Plugin for NightLightingPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                NIGHT_LIGHTING_SHADER_SOURCE,
                "embedded://etgold_client/night_lighting.wesl",
            );
            let _ = shaders.insert(&NIGHT_LIGHTING_SHADER_HANDLE, shader);
        }
        app.init_resource::<NightLighting>()
            .add_plugins((
                ExtractComponentPlugin::<NightLightingPost>::default(),
                UniformComponentPlugin::<NightLightingPost>::default(),
            ))
            .add_systems(
                PostUpdate,
                sync_night_lighting_post_system
                    .after(super::flares::update_flares_system)
                    .after(TransformSystems::Propagate),
            );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<NightLightingPipeline>>()
            .add_systems(RenderStartup, init_night_lighting_pipeline)
            .add_systems(
                Render,
                configure_night_lighting_depth_usage
                    .after(prepare_view_targets)
                    .in_set(RenderSystems::PrepareViews)
                    .ambiguous_with(RenderSystems::PrepareViews),
            )
            .add_systems(
                Render,
                prepare_night_lighting_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                night_lighting_pass
                    .after(bloom)
                    .before(tonemapping)
                    .in_set(Core3dSystems::PostProcess),
            );
    }
}

/// Render-world pipeline resources of the night lighting pass.
#[derive(Resource)]
pub struct NightLightingPipeline {
    /// Layout with a single-sample scene depth texture.
    layout: BindGroupLayoutDescriptor,
    /// Layout with a multisampled (MSAA) scene depth texture.
    layout_msaa: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_night_lighting_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "etgold_night_lighting_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<NightLightingPost>(true),
                texture_depth_2d(),
            ),
        ),
    );
    let layout_msaa = BindGroupLayoutDescriptor::new(
        "etgold_night_lighting_layout_msaa",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<NightLightingPost>(true),
                texture_depth_2d_multisampled(),
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Nearest,
        min_filter: FilterMode::Nearest,
        ..default()
    });
    commands.insert_resource(NightLightingPipeline {
        layout,
        layout_msaa,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

/// Night lighting pipeline key: view target format and whether the scene depth is multisampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NightLightingPipelineKey {
    format: TextureFormat,
    multisampled: bool,
}

impl SpecializedRenderPipeline for NightLightingPipeline {
    type Key = NightLightingPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        let (layout, shader_defs) = if key.multisampled {
            (self.layout_msaa.clone(), vec!["MULTISAMPLED".into()])
        } else {
            (self.layout.clone(), Vec::new())
        };
        RenderPipelineDescriptor {
            label: Some("etgold_night_lighting".into()),
            layout: vec![layout],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: NIGHT_LIGHTING_SHADER_HANDLE,
                shader_defs,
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

/// Per-view specialized night lighting pipeline (and whether it expects MSAA depth).
#[derive(Component)]
pub struct ViewNightLightingPipeline(CachedRenderPipelineId, bool);

/// The night pass reads the main depth texture so lamp haze stops at the first opaque surface:
/// request `TEXTURE_BINDING` on night-lit cameras (like Bevy's depth of field).
fn configure_night_lighting_depth_usage(
    mut cameras: Query<&mut Camera3d, With<NightLightingPost>>,
) {
    for mut camera_3d in &mut cameras {
        let mut usages = TextureUsages::from(camera_3d.depth_texture_usages);
        if !usages.contains(TextureUsages::TEXTURE_BINDING) {
            usages |= TextureUsages::TEXTURE_BINDING;
            camera_3d.depth_texture_usages = usages.into();
        }
    }
}

fn prepare_night_lighting_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<NightLightingPipeline>>,
    pipeline: Res<NightLightingPipeline>,
    views: Query<(Entity, &ExtractedView, Option<&Msaa>), With<NightLightingPost>>,
) {
    for (entity, view, msaa) in &views {
        let multisampled = msaa.is_some_and(|m| *m != Msaa::Off);
        let key = NightLightingPipelineKey {
            format: view.target_format,
            multisampled,
        };
        let id = pipelines.specialize(&pipeline_cache, &pipeline, key);
        commands
            .entity(entity)
            .insert(ViewNightLightingPipeline(id, multisampled));
    }
}

#[allow(clippy::type_complexity)]
fn night_lighting_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewDepthStencilTexture,
            &ViewNightLightingPipeline,
            &DynamicUniformIndex<NightLightingPost>,
        ),
        With<NightLightingPost>,
    >,
    night_pipeline: Res<NightLightingPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<NightLightingPost>>,
    mut ctx: RenderContext,
    mut cached: Local<Option<(BufferId, TextureViewId, TextureViewId, BindGroup)>>,
) {
    let (target, depth, view_pipeline, uniform_index) = view.into_inner();
    // The depth texture must be sampleable and match the specialized MSAA variant; otherwise skip
    // the pass this frame (e.g. the frame before `TEXTURE_BINDING` takes effect).
    let depth_texture = depth.texture();
    if !depth_texture
        .usage()
        .contains(TextureUsages::TEXTURE_BINDING)
        || (depth_texture.sample_count() > 1) != view_pipeline.1
    {
        return;
    }
    let Some(depth_view) = depth.attachment.depth_stencil_views().depth_only_view() else {
        return;
    };
    let layout = if view_pipeline.1 {
        &night_pipeline.layout_msaa
    } else {
        &night_pipeline.layout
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

    let post = target.post_process_write();
    let bind_group = match &mut *cached {
        Some((b, t, d, bg))
            if *b == buffer_id && *t == post.source.id() && *d == depth_view.id() =>
        {
            bg
        }
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_night_lighting_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &night_pipeline.sampler,
                    uniform_binding,
                    depth_view,
                )),
            );
            &mut slot
                .insert((buffer_id, post.source.id(), depth_view.id(), bg))
                .3
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_night_lighting"),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: post.destination,
            depth_slice: None,
            resolve_target: None,
            ops: Operations::default(),
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    };
    let mut pass = ctx.command_encoder().begin_render_pass(&pass_descriptor);
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[uniform_index.index()]);
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_factor_and_weight_classify_stock_maps() {
        // Daylight maps stay fully off.
        for lux in [2156.0, 1954.0, 1549.0, 1100.0] {
            assert_eq!(night_weight(night_factor_from_sun_illuminance(lux)), 0.0);
        }
        let goldrush = night_weight(night_factor_from_sun_illuminance(739.0));
        assert!(
            goldrush > 0.3 && goldrush < 0.7,
            "dusk/moonlit partial: {goldrush}"
        );
        assert_eq!(night_weight(night_factor_from_sun_illuminance(233.0)), 1.0);
        assert_eq!(night_factor_from_sun_illuminance(f32::NAN), 0.0);
        assert_eq!(night_weight(f32::NAN), 0.0);
    }

    #[test]
    fn resolve_respects_preset_cvar_and_quantizes() {
        let gold = RenderSettings::with_preset(VisualPreset::EtGold);
        let n = resolve_night_lighting(&gold, 1.0, true, Some(233.0));
        assert_eq!(n.amount, 1.0);
        assert!(n.active() && n.lamp_shadows);

        let off = resolve_night_lighting(&gold, 0.0, true, Some(233.0));
        assert!(!off.active() && !off.lamp_shadows);

        let day = resolve_night_lighting(&gold, 1.0, true, Some(1954.0));
        assert!(!day.active() && !day.lamp_shadows);

        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        assert!(!resolve_night_lighting(&classic, 1.0, false, Some(233.0)).active());

        let half = resolve_night_lighting(&gold, 0.5, false, Some(233.0));
        assert_eq!(half.amount, 0.5);
        assert_eq!(half.amount, (half.amount * 256.0).round() / 256.0);
        assert!(resolve_night_lighting(&gold, f32::NAN, false, None).amount == 0.0);
    }

    #[test]
    fn adaptation_curve_is_valid_and_bounded() {
        assert!(night_adaptation_curve().is_some());
        let lo_x = NIGHT_ADAPT_REFERENCE_LOG_LUM - NIGHT_ADAPT_MAX_EV / NIGHT_ADAPT_SLOPE;
        let hi_x = NIGHT_ADAPT_REFERENCE_LOG_LUM - NIGHT_ADAPT_MIN_EV / NIGHT_ADAPT_SLOPE;
        assert!(lo_x > -8.0 && hi_x < 8.0 && lo_x < hi_x);
    }

    #[test]
    fn post_uniform_keeps_nearest_brightest_lamps_in_view_space() {
        let cam = GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 0.0));
        let mut lamps: Vec<ScatterLamp> = (0..12)
            .map(|i| ScatterLamp {
                pos: Vec3::new(0.0, 0.0, -100.0 * (i as f32 + 1.0)),
                radiance: Vec3::ONE,
                radius: 6.0,
            })
            .collect();
        lamps.push(ScatterLamp {
            pos: Vec3::new(0.0, 0.0, -50.0),
            radiance: Vec3::ZERO,
            radius: 6.0,
        });
        let post = build_night_lighting_post(1.0, 1.0, &cam, 1.2, 16.0 / 9.0, 0.1, &mut lamps);
        assert_eq!(post.lamp_count(), MAX_NIGHT_SCATTER_LAMPS);
        // Nearest visible lamp first, straight ahead (`-Z` in view space).
        assert!((post.lamp_pos[0].z + 100.0).abs() < 1e-3);
        assert!((post.purkinje() - NIGHT_PURKINJE_STRENGTH).abs() < 1e-6);
        let tint = normalized_moon_tint();
        assert!((tint.dot(Vec3::new(0.2126, 0.7152, 0.0722)) - 1.0).abs() < 1e-4);
        assert!(tint.z > tint.x, "moonlight tint is cool");

        let mut none = Vec::new();
        let dark = build_night_lighting_post(0.0, 1.0, &cam, 1.2, 1.0, 0.1, &mut none);
        assert_eq!(dark.lamp_count(), 0);
        assert_eq!(dark.purkinje(), 0.0);
    }
}
