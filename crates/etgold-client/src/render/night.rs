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
//!   areas toward a cool rod-weighted blue-grey while lamp pools keep full warm colour. The
//!   response is weighted by each pixel's sky exposure ([`NightShelterMap`], from the map's
//!   [`SkyCeilingMap`]): only surfaces open to the night sky read as moonlit, so dim lamp-lit
//!   interiors (bunkers, tunnels, houses) keep their baked colour instead of looking as if
//!   moonlight shone through the roof.
//! - **Grading**: the flat night exposure lift is partly replaced by a shadow-only lift
//!   (`visual_lab::mood::compose_etgold_hdr_color_grading`), widening the lamp / moonlight ratio.
//! - **Lamp specular**: the static [`MapPointLight`] budget is re-ranked by proximity so the
//!   nearest lamps light damp cobbles with real specular glints (diffuse stays baked).
//! - **Eye adaptation**: a narrow (`-0.5..=+0.35` EV) [`AutoExposure`].
//! - **Lamp shadows** (`r_expLampShadows`): handled in `visual_lab::lights`.

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::Hdr;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::curve::cubic_splines::LinearSpline;
use bevy::post_process::auto_exposure::{AutoExposure, AutoExposureCompensationCurve};
use bevy::post_process::bloom::bloom;
use bevy::prelude::*;
use bevy::render::extract_component::{
    ExtractComponent, ExtractComponentPlugin, UniformComponentPlugin,
};
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::render_resource::{
    Extent3d, ShaderType, SpecializedRenderPipelines, TextureDimension, TextureFormat,
};
use bevy::render::view::prepare_view_targets;
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::bsp_loader::{LoadedMapAssets, PvsCluster};
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::flares::{FlareBillboard, FlareFixtureAnchor, flare_linear_color};
use super::fog::GlobalFogState;
use super::lighting::{MapPointLight, MapSunLight};
use super::presets::{RenderSettings, VisualPreset};
use super::sky::SkyPortalCamera;
use super::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::vfx::SkyCeilingMap;

mod pipeline;
pub(in crate::render) use pipeline::night_lighting_pass;
use pipeline::{
    NightLightingPipeline, configure_night_lighting_depth_usage, init_night_lighting_pipeline,
    prepare_night_lighting_pipelines,
};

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

/// Maximum Purkinje (scotopic) colour drain in moonlit areas at full night. Kept moderate: real
/// mesopic vision keeps some hue, and stronger values washed stormy maps (Radar) to grey.
pub const NIGHT_PURKINJE_STRENGTH: f32 = 0.40;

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

/// Largest side (texels) of the night sky-shelter texture; larger roof maps are max-pooled.
pub const NIGHT_SHELTER_MAX_SIDE: usize = 1024;

/// Height stored in the night sky-shelter texture for a column without a surface (mirrors
/// `SHELTER_NONE` in `night_lighting.wgsl`, which tests `< -50000`).
pub const NIGHT_SHELTER_NONE: f32 = -60_000.0;

/// Depth (Quake units) below the column's highest surface at which a point starts / finishes
/// counting as under a roof (same band as the world shader's `q3_ibl_shelter_factor`).
pub const NIGHT_SHELTER_ROOF_DEPTH: (f32, f32) = (12.0, 48.0);

/// Height (Quake units) above the column's highest roof underside at which a point is still
/// fully / no longer under that roof: covers the ceiling itself and thin slabs, while a terrace
/// floor on top of the slab stays open to the sky.
pub const NIGHT_SHELTER_UNDERSIDE_CLEARANCE: (f32, f32) = (2.0, 10.0);

/// Distance (Quake units) the shelter lookup is moved off a surface along its normal, so a wall
/// is classified by the room or street it faces rather than by the wall's own column.
pub const NIGHT_SHELTER_NORMAL_OFFSET: f32 = 12.0;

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

/// Persistent state of [`night_lamp_budget_system`].
#[derive(Default)]
pub struct NightLampBudgetState {
    was_active: bool,
    timer: f32,
    last_eye: Option<Vec3>,
    scratch: Vec<(f32, Entity)>,
}

/// Re-ranks the static [`MapPointLight`] budget by proximity and PVS on night maps and whenever
/// `r_expInteriorLights` is active, so nearby visible bunker lamps and street lamps drive real-time
/// diffuse spill & specular glints rather than distant static-rank lights; restores static priority
/// ranking once both are off (#214).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn night_lamp_budget_system(
    (time, clock): (Res<Time>, Option<Res<super::PresentationClock>>),
    night: Res<NightLighting>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    (config, cached_eff): (
        Option<Res<VisualLabConfig>>,
        Option<Res<CachedEffectiveVisualLab>>,
    ),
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
    (mut state, mut last_clock_epoch): (Local<NightLampBudgetState>, Local<u64>),
) {
    if super::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch) {
        state.timer = 0.0;
        state.last_eye = None;
    }
    let max_lights = settings.profile().max_point_lights;
    let interior_lights_on = config.as_deref().is_some_and(|cfg| {
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), cfg, &settings, &loaded_map)
            .interior_lights
    });
    let active = (night.active() || interior_lights_on) && max_lights > 0;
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
    state.timer -= super::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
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
/// (requires `AutoExposurePlugin`; silently skipped without it, and skipped on constrained
/// Low/Software GPUs or Metal Mid-tier GPUs to avoid a per-frame compute luminance histogram pass).
#[allow(clippy::type_complexity)]
pub fn sync_night_auto_exposure_system(
    mut commands: Commands,
    night: Res<NightLighting>,
    hw_profile: Option<Res<crate::hardware_profile::HardwareProfileState>>,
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
    let allow_auto_exposure = hw_profile.as_deref().is_none_or(|hp| {
        use crate::hardware_profile::HardwareTier;
        match hp.recommendation.tier {
            HardwareTier::High => true,
            HardwareTier::Mid => !hp.is_metal_backend(),
            HardwareTier::Low | HardwareTier::Software => false,
        }
    });
    for (entity, hdr, has) in &cameras {
        let want = night.active() && hdr && allow_auto_exposure;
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
    /// Camera world-from-view transform (world position of the surface under each pixel).
    pub world_from_view: Mat4,
    /// [`NightShelterMap::bounds`] (`origin_x`, `origin_z`, `1 / world_width`,
    /// `1 / world_depth`, Bevy space); zero without roof data (everything counts as open sky).
    pub shelter_bounds: Vec4,
    /// `x` / `y` = roof depth band, `z` / `w` = roof underside clearance band of
    /// [`night_column_shelter`].
    pub shelter_bands: Vec4,
    /// `x` = shelter lookup offset along the surface normal.
    pub shelter_params: Vec4,
}

/// Per-map roof data of the night pass: the texture it reads the sky exposure of each pixel from.
#[derive(Resource, Debug, Clone, Default, ExtractResource)]
#[extract_app(RenderApp)]
pub struct NightShelterMap {
    /// `Rg32Float` texture: `R` = highest solid surface, `G` = highest roof underside per
    /// [`SkyCeilingMap`] column ([`NIGHT_SHELTER_NONE`] without one).
    pub image: Option<Handle<Image>>,
    /// `(origin_x, origin_z, 1 / world_width, 1 / world_depth)` of [`Self::image`] (Bevy space),
    /// zero without roof data.
    pub bounds: Vec4,
}

/// Encodes `ceiling` into the night pass's `Rg32Float` shelter texture (`R` = highest solid
/// surface, `G` = highest roof underside, Bevy Y, [`NIGHT_SHELTER_NONE`] without one) plus its
/// [`NightShelterMap::bounds`]. Grids larger than [`NIGHT_SHELTER_MAX_SIDE`] are max-pooled.
/// `None` when the map has no roof data.
#[must_use]
pub fn build_night_shelter_texture(ceiling: &SkyCeilingMap) -> Option<(Image, Vec4)> {
    let (width, depth, origin_x, origin_z, cell_size, heights) = ceiling.raw_grid()?;
    let undersides = ceiling.raw_undersides();
    if undersides.len() != heights.len() || !heights.iter().any(|h| h.is_finite()) {
        return None;
    }
    let tex_w = width.min(NIGHT_SHELTER_MAX_SIDE);
    let tex_d = depth.min(NIGHT_SHELTER_MAX_SIDE);
    let encode = |v: f32| {
        if v.is_finite() {
            v.clamp(-30_000.0, 60_000.0)
        } else {
            NIGHT_SHELTER_NONE
        }
    };
    let mut bytes = Vec::with_capacity(tex_w * tex_d * 8);
    for ty in 0..tex_d {
        let gz0 = ty * depth / tex_d;
        let gz1 = ((ty + 1) * depth / tex_d).max(gz0 + 1).min(depth);
        for tx in 0..tex_w {
            let gx0 = tx * width / tex_w;
            let gx1 = ((tx + 1) * width / tex_w).max(gx0 + 1).min(width);
            let (mut height, mut underside) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for gz in gz0..gz1 {
                let row = gz * width;
                for gx in gx0..gx1 {
                    height = height.max(heights[row + gx]);
                    underside = underside.max(undersides[row + gx]);
                }
            }
            bytes.extend_from_slice(&encode(height).to_le_bytes());
            bytes.extend_from_slice(&encode(underside).to_le_bytes());
        }
    }
    let image = Image::new(
        Extent3d {
            width: tex_w as u32,
            height: tex_d as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rg32Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    let world_w = (width as f32 * cell_size).max(1.0);
    let world_d = (depth as f32 * cell_size).max(1.0);
    Some((
        image,
        Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d),
    ))
}

/// Rebuilds [`NightShelterMap`] from the loaded map's [`SkyCeilingMap`] while night lighting is
/// active (day maps never pay for it).
pub fn update_night_shelter_map_system(
    night: Res<NightLighting>,
    ceiling: Option<Res<SkyCeilingMap>>,
    mut images: ResMut<Assets<Image>>,
    mut shelter: ResMut<NightShelterMap>,
    mut last_rev: Local<Option<u64>>,
) {
    let rev = ceiling.as_deref().map(SkyCeilingMap::revision);
    let stale = *last_rev != rev || ceiling.as_ref().is_some_and(|c| c.is_changed());
    if !stale || !night.active() {
        return;
    }
    *last_rev = rev;
    match ceiling.as_deref().and_then(build_night_shelter_texture) {
        Some((image, bounds)) => {
            if let Some(handle) = shelter.image.as_ref()
                && let Some(mut slot) = images.get_mut(handle)
                && slot.texture_descriptor.size == image.texture_descriptor.size
                && slot.texture_descriptor.format == image.texture_descriptor.format
            {
                *slot = image;
            } else {
                shelter.image = Some(images.add(image));
            }
            shelter.bounds = bounds;
        }
        None => {
            if shelter.image.is_some() || shelter.bounds != Vec4::ZERO {
                shelter.image = None;
                shelter.bounds = Vec4::ZERO;
            }
        }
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
        world_from_view: Mat4::from(cam.affine()),
        shelter_bounds: Vec4::ZERO,
        shelter_bands: Vec4::new(
            NIGHT_SHELTER_ROOF_DEPTH.0,
            NIGHT_SHELTER_ROOF_DEPTH.1,
            NIGHT_SHELTER_UNDERSIDE_CLEARANCE.0,
            NIGHT_SHELTER_UNDERSIDE_CLEARANCE.1,
        ),
        shelter_params: Vec4::new(NIGHT_SHELTER_NORMAL_OFFSET, 0.0, 0.0, 0.0),
    }
}

/// Attaches / updates / removes [`NightLightingPost`] on HDR main cameras. Runs after
/// `flares::update_flares_system` so corona occlusion fades of this frame drive the scattering.
#[allow(clippy::type_complexity)]
pub fn sync_night_lighting_post_system(
    mut commands: Commands,
    night: Res<NightLighting>,
    shelter: Res<NightShelterMap>,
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
        let mut next =
            build_night_lighting_post(amount, fog_scale, cam, fov_y, aspect, near, &mut lamps);
        if shelter.image.is_some() {
            next.shelter_bounds = shelter.bounds;
        }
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

/// Register the embedded `night_lighting.wgsl` shader under [`NIGHT_LIGHTING_SHADER_HANDLE`].
pub(crate) fn register_night_lighting_shader(app: &mut App) {
    super::shader_reload::register_embedded_shader(
        app,
        &NIGHT_LIGHTING_SHADER_HANDLE,
        "night_lighting.wgsl",
        "embedded://etgold_client/night_lighting.wesl",
        super::shader_reload::ShaderKind::Wesl,
        NIGHT_LIGHTING_SHADER_SOURCE,
    );
}

impl Plugin for NightLightingPlugin {
    fn build(&self, app: &mut App) {
        register_night_lighting_shader(app);
        app.init_resource::<NightLighting>()
            .init_resource::<NightShelterMap>()
            .add_plugins((
                ExtractComponentPlugin::<NightLightingPost>::default(),
                UniformComponentPlugin::<NightLightingPost>::default(),
                ExtractResourcePlugin::<NightShelterMap>::default(),
            ))
            .add_systems(
                PostUpdate,
                (
                    update_night_shelter_map_system,
                    sync_night_lighting_post_system
                        .after(super::flares::update_flares_system)
                        .after(TransformSystems::Propagate),
                )
                    .chain(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// CPU reference of `column_shelter` in `night_lighting.wgsl`: how sheltered (`0` = open to the
    /// sky, `1` = under a roof) a point at height `y` is in a roof-map column whose highest solid
    /// surface is `height` and highest roof underside is `underside` ([`NIGHT_SHELTER_NONE`] when
    /// absent).
    ///
    /// A point counts as sheltered well below the column's top surface, or at / below a roof
    /// underside. The second rule is what covers ceilings and upper walls of rooms whose roof top
    /// was never drawn, where the top surface *is* the ceiling.
    fn night_column_shelter(height: f32, underside: f32, y: f32) -> f32 {
        if height < -50_000.0 {
            return 0.0;
        }
        let (roof_lo, roof_hi) = NIGHT_SHELTER_ROOF_DEPTH;
        let (clear_lo, clear_hi) = NIGHT_SHELTER_UNDERSIDE_CLEARANCE;
        let below_roof = smoothstep(roof_lo, roof_hi, height - y);
        let below_underside = 1.0 - smoothstep(clear_lo, clear_hi, y - underside);
        below_roof.max(below_underside)
    }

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
        assert_eq!(post.params.w as usize, MAX_NIGHT_SCATTER_LAMPS);
        // Nearest visible lamp first, straight ahead (`-Z` in view space).
        assert!((post.lamp_pos[0].z + 100.0).abs() < 1e-3);
        assert!((post.params.x - NIGHT_PURKINJE_STRENGTH).abs() < 1e-6);
        let tint = normalized_moon_tint();
        assert!((tint.dot(Vec3::new(0.2126, 0.7152, 0.0722)) - 1.0).abs() < 1e-4);
        assert!(tint.z > tint.x, "moonlight tint is cool");

        let mut none = Vec::new();
        let dark = build_night_lighting_post(0.0, 1.0, &cam, 1.2, 1.0, 0.1, &mut none);
        assert_eq!(dark.params.w as usize, 0);
        assert_eq!(dark.params.x, 0.0);
        // Without roof data every pixel counts as open sky.
        assert_eq!(dark.shelter_bounds, Vec4::ZERO);
    }

    #[test]
    fn column_shelter_separates_interiors_from_open_ground() {
        let none = NIGHT_SHELTER_NONE;
        // Open ground and roof tops: the surface is the column's top, nothing overhangs it.
        assert_eq!(night_column_shelter(100.0, none, 100.0), 0.0);
        // Outside the mapped world.
        assert_eq!(night_column_shelter(none, none, 0.0), 0.0);

        // Bunker: floor 0, ceiling 228, drawn roof top 244.
        assert_eq!(night_column_shelter(244.0, 228.0, 0.0), 1.0);
        assert_eq!(night_column_shelter(244.0, 228.0, 228.0), 1.0, "ceiling");
        assert_eq!(
            night_column_shelter(244.0, 228.0, 220.0),
            1.0,
            "top of a wall"
        );
        assert_eq!(night_column_shelter(244.0, 228.0, 244.0), 0.0, "roof top");

        // Same bunker with a roof top that was never drawn: the ceiling is the column's top.
        assert_eq!(night_column_shelter(228.0, 228.0, 0.0), 1.0);
        assert_eq!(night_column_shelter(228.0, 228.0, 228.0), 1.0, "ceiling");
        assert_eq!(
            night_column_shelter(228.0, 228.0, 216.0),
            1.0,
            "top of a wall"
        );

        // Standing under a bridge deck (underside 96, deck 112): sheltered; on the deck: open.
        assert_eq!(night_column_shelter(112.0, 96.0, 0.0), 1.0);
        assert_eq!(night_column_shelter(112.0, 96.0, 112.0), 0.0);
    }

    #[test]
    fn shelter_texture_encodes_surface_and_underside_heights() {
        let mut ceiling =
            SkyCeilingMap::from_grid(-32.0, -64.0, 16.0, 2, 1, vec![64.0, f32::NEG_INFINITY]);
        ceiling.raise_underside(-24.0, 48.0, -56.0);
        let (image, bounds) = build_night_shelter_texture(&ceiling).expect("roof data");
        assert_eq!(image.texture_descriptor.format, TextureFormat::Rg32Float);
        assert_eq!(
            (
                image.texture_descriptor.size.width,
                image.texture_descriptor.size.height
            ),
            (2, 1)
        );
        let data = image.data.as_ref().expect("cpu data");
        let value = |i: usize| {
            f32::from_le_bytes([
                data[i * 4],
                data[i * 4 + 1],
                data[i * 4 + 2],
                data[i * 4 + 3],
            ])
        };
        assert_eq!([value(0), value(1)], [64.0, 48.0]);
        assert_eq!([value(2), value(3)], [NIGHT_SHELTER_NONE; 2]);
        assert_eq!(bounds, Vec4::new(-32.0, -64.0, 1.0 / 32.0, 1.0 / 16.0));

        assert!(build_night_shelter_texture(&SkyCeilingMap::empty()).is_none());
    }
}
