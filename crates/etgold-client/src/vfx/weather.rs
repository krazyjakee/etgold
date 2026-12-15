//! Atmospheric/distance map fog derived from BSP `fogParms` and ceiling-clipped
//! rain/snow weather simulation.

mod atmosphere;
mod ceiling;
mod fog;
mod modifiers;
#[cfg(test)]
mod tests;

use bevy::prelude::*;
use bevy_hanabi::{
    AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, CompiledParticleEffect, EffectAsset, EffectMaterial,
    EffectProperties, EffectSimulation, EffectSpawner, ExprHandle, ExprWriter, Gradient,
    KillAabbModifier, Module, OrientMode, OrientModifier, ParticleEffect, SetAttributeModifier,
    SetPositionCircleModifier, ShapeDimension, SimulationSpace, SlotDimension, SpawnerSettings,
};
use serde::{Deserialize, Serialize};

pub use atmosphere::{
    ATMOSPHERIC_EFFECTS_CVAR, AtmosphereState, SceneWeatherOverride, atmospheric_effects_scale,
    detect_map_weather, register_weather_cvars_system, update_atmosphere_system,
};
pub use ceiling::{
    DEFAULT_SKY_CELL_SIZE, EgwCeilingBrushIndex, SkyCeilingMap, build_weather_ceiling_texture,
};
use ceiling::{WeatherClipVolume, compute_weather_clip_volume};
pub use fog::{MapFogSettings, sync_map_fog_to_cameras};
pub use modifiers::WEATHER_CEILING_SLOT;
use modifiers::{
    RainStreakRenderModifier, SnowDriftModifier, SnowFlakeInitModifier, SnowFlakeRenderModifier,
    WeatherCeilingClipModifier, WeatherColumnInitModifier,
};

use crate::render::SkyPortalCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::particles::VfxQuality;

/// Active map weather precipitation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum WeatherKind {
    #[default]
    None,
    Rain,
    Snow,
}

/// Default horizontal spawn radius (Quake units) for rain multi-depth layers.
pub const DEFAULT_RAIN_SPAWN_RADIUS: f32 = 900.0;
/// Horizontal half-extent (Quake units) of the viewer-centred square snow volume. Flakes leaving
/// one side re-enter on the opposite one, so the snowfall follows the viewer at constant density.
pub const DEFAULT_SNOW_SPAWN_RADIUS: f32 = 540.0;
/// GPU particle buffer capacity for rain streaks.
pub const RAIN_EFFECT_CAPACITY: u32 = 4096;
/// GPU particle buffer capacity for drifting snowflakes (exceeds the 9,600-flake airborne
/// population of an `Ultra` blizzard, and Railgun's ~5,760 at `D=2400`).
pub const SNOW_EFFECT_CAPACITY: u32 = 10_240;
/// Airborne snowflakes per unit of [`VfxQuality::weather_particle_budget`]: a flake is a fleck
/// of a few pixels, far cheaper to draw than a rain streak, and snowfall only looks like
/// snowfall when the air is full of them.
pub const SNOW_FLAKES_PER_BUDGET: f32 = 2.0;
/// Minimum and maximum base rain streak length (Quake units) before `W=` / wind modulation.
pub const RAIN_STREAK_LENGTH_RANGE: (f32, f32) = (92.0, 140.0);
/// Minimum and maximum base rain streak width (Quake units) before `W=` modulation.
pub const RAIN_STREAK_WIDTH_RANGE: (f32, f32) = (0.18, 0.25);
/// Smallest and largest snowflake billboard (Quake units). Sizes are cubically skewed towards the
/// small end, so most flakes are fine crystals with the occasional large clump.
pub const SNOW_FLAKE_SIZE_RANGE: (f32, f32) = (1.0, 3.4);
/// Still-air fall speed (Quake units / second) of the smallest and the largest flake.
pub const SNOW_FALL_SPEED_RANGE: (f32, f32) = (38.0, 64.0);
/// Population-weighted mean fall speed (Quake units / second), converting an airborne flake
/// count into the top-of-column spawn rate that sustains it.
pub const SNOW_MEAN_FALL_SPEED: f32 = 44.0;
/// Depth (Quake units) of the slab under the emitter in which flakes appear once the column is
/// filled; from there every flake falls all the way to the ground or a roof.
pub const SNOW_SPAWN_SLAB_HEIGHT: f32 = 48.0;
/// Shortest and longest flake lifetime (seconds): a backstop far longer than any fall to the
/// ground, so flakes land instead of fading out in mid-air.
pub const SNOW_FLAKE_LIFETIME_RANGE: (f32, f32) = (60.0, 80.0);
/// Brightness of airborne flakes on a deep-night map relative to a daylight one.
pub const SNOW_NIGHT_BRIGHTNESS: f32 = 0.38;
/// Duration (seconds) of the burst that fills the whole snow column on map load, after a
/// teleport, or when the viewer returns from deep indoors.
pub const SNOW_PREFILL_DURATION_SEC: f32 = 0.40;

/// Runtime weather configuration resource.
#[derive(Resource, Debug, Clone)]
pub struct WeatherConfig {
    pub kind: WeatherKind,
    pub intensity: f32,
    pub wind: Vec3,
    pub spawn_radius: f32,
    pub spawn_height: f32,
    /// Active `W=` drop weight from worldspawn `atmosphere` (`1.0` default), modulating rain
    /// streak length and width across calm/gust cycles.
    pub drop_weight: f32,
}

impl Default for WeatherConfig {
    fn default() -> Self {
        Self {
            kind: WeatherKind::None,
            intensity: 1.0,
            wind: Vec3::new(18.0, 0.0, 8.0),
            spawn_radius: DEFAULT_RAIN_SPAWN_RADIUS,
            spawn_height: 360.0,
            drop_weight: 1.0,
        }
    }
}

/// Effective horizontal spawn radius for `config` (for snow, the half-extent of its square
/// volume), capping snow to [`DEFAULT_SNOW_SPAWN_RADIUS`] when using the wider rain default so
/// snowflakes stay dense across foreground and midground.
#[must_use]
pub fn effective_spawn_radius(config: &WeatherConfig) -> f32 {
    let radius = config.spawn_radius.max(32.0);
    match config.kind {
        WeatherKind::Snow => radius.min(DEFAULT_SNOW_SPAWN_RADIUS),
        WeatherKind::Rain | WeatherKind::None => radius,
    }
}

/// Computes `(length_scale, width_scale)` multipliers for rain streaks from the active atmosphere
/// `W=` drop weight and horizontal wind speed (`WeatherConfig::wind`).
#[must_use]
pub fn rain_streak_scale(drop_weight: f32, wind: Vec3) -> Vec2 {
    let weight = if drop_weight.is_finite() {
        drop_weight.clamp(0.4, 2.5)
    } else {
        1.0
    };
    let wind_speed = Vec2::new(wind.x, wind.z).length();
    let wind_boost = if wind_speed.is_finite() {
        (wind_speed / 600.0).clamp(0.0, 0.12)
    } else {
        0.0
    };
    let length_scale = (0.86 + 0.14 * weight + wind_boost).clamp(0.85, 1.25);
    let width_scale = (0.94 + 0.06 * weight).clamp(0.92, 1.12);
    Vec2::new(length_scale, width_scale)
}

/// Pre-built `bevy_hanabi` GPU [`EffectAsset`] handles for precipitation.
#[derive(Resource, Clone)]
pub struct WeatherAssets {
    pub rain_effect: Handle<EffectAsset>,
    pub snow_effect: Handle<EffectAsset>,
}

/// Marker component attached to the active GPU `bevy_hanabi` weather emitter entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeatherEmitter {
    pub kind: WeatherKind,
}

/// Cached GPU texture state for [`SkyCeilingMap`] and snow pre-fill / reset state inside
/// [`tick_weather_particles`].
#[derive(Debug, Default)]
pub struct WeatherCeilingGpuCache {
    image: Option<Handle<Image>>,
    bounds: Vec4,
    dims: (usize, usize),
    revision: u64,
    last_viewer: Option<Vec3>,
    snow_prefill_remaining: f32,
    /// Reset epoch stamped on new flakes; bumping it reaps every older flake (teleport).
    snow_epoch: f32,
    /// Seconds the snow emitter has been paused with the viewer deep indoors, while the flakes
    /// already in the air kept landing.
    snow_idle_secs: f32,
    cached_clip: Option<(IVec3, WeatherKind, WeatherClipVolume)>,
}

/// Open column height (Quake units) [`weather_spawn_rate`] assumes for snow.
pub const SNOW_REFERENCE_COLUMN_HEIGHT: f32 = 480.0;

/// Computes the GPU precipitation spawn rate (particles / second) for `(kind, quality, intensity)`.
///
/// Snow is quoted for a [`SNOW_REFERENCE_COLUMN_HEIGHT`] column; the emitter uses
/// [`snow_spawn_rate`] with the actual column height around the viewer.
#[must_use]
pub fn weather_spawn_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget <= 0.0 {
        return 0.0;
    }
    match kind {
        WeatherKind::None => 0.0,
        WeatherKind::Rain => (budget / 0.90).clamp(1.0, 2800.0),
        WeatherKind::Snow => snow_spawn_rate(
            snow_flake_population(quality, intensity),
            SNOW_REFERENCE_COLUMN_HEIGHT,
        ),
    }
}

/// Number of snowflakes kept airborne around the viewer for `(quality, intensity)`.
#[must_use]
pub fn snow_flake_population(quality: VfxQuality, intensity: f32) -> f32 {
    let budget = (quality.weather_particle_budget() as f32) * intensity.clamp(0.0, 2.0);
    if budget.is_finite() && budget > 0.0 {
        (budget * SNOW_FLAKES_PER_BUDGET).min(SNOW_EFFECT_CAPACITY as f32 * 0.95)
    } else {
        0.0
    }
}

/// Spawn rate (flakes / second) at the top of a `column_height` tall column that keeps
/// `population` flakes airborne: every flake falls the whole column, so the rate is the
/// population divided by the mean time a flake takes to land.
#[must_use]
pub fn snow_spawn_rate(population: f32, column_height: f32) -> f32 {
    if !population.is_finite() || population <= 0.0 {
        return 0.0;
    }
    let column = if column_height.is_finite() {
        column_height.max(64.0)
    } else {
        SNOW_REFERENCE_COLUMN_HEIGHT
    };
    (population * SNOW_MEAN_FALL_SPEED / column).max(1.0)
}

/// Ambient brightness of airborne snowflakes for a map's raw night factor (`0` daylight ..
/// `1` deep night): flakes are lit by the sky, so they dim with it instead of glowing.
#[must_use]
pub fn snow_flake_light(night_factor: f32) -> f32 {
    let night = crate::render::night::night_weight(night_factor);
    1.0 + (SNOW_NIGHT_BRIGHTNESS - 1.0) * night
}

/// Adds the [`WEATHER_CEILING_SLOT`] texture to `module` and builds the per-column spawn and
/// kill modifiers sampling it, both keeping `margin` units of clearance above roofs / ground.
fn ceiling_clip_modifiers(
    module: &mut Module,
    ceiling_bounds: ExprHandle,
    column_height: ExprHandle,
    margin: f32,
) -> (WeatherColumnInitModifier, WeatherCeilingClipModifier) {
    module.add_texture_slot(WEATHER_CEILING_SLOT, SlotDimension::D2);
    let slot = module
        .texture_layout()
        .get_slot_by_name(WEATHER_CEILING_SLOT)
        .unwrap_or(0) as u32;
    (
        WeatherColumnInitModifier {
            slot,
            ceiling_bounds,
            column_height,
            margin,
        },
        WeatherCeilingClipModifier {
            slot,
            ceiling_bounds,
            margin,
        },
    )
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for per-column ceiling-clipped rain streaks.
#[must_use]
pub fn build_rain_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.56, 0.63, 0.70, 0.0));
    color_gradient.add_key(0.08, Vec4::new(0.56, 0.63, 0.70, 0.14));
    color_gradient.add_key(0.86, Vec4::new(0.52, 0.59, 0.66, 0.115));
    color_gradient.add_key(1.0, Vec4::new(0.52, 0.59, 0.66, 0.0));

    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_RAIN_SPAWN_RADIUS.into());
    let spawn_column_height = writer.add_property("spawn_column_height", 480.0_f32.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let streak_scale = writer.add_property("streak_scale", Vec2::ONE.into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(1024.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());

    let init_pos = SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.prop(spawn_radius).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        (writer
            .lit(Vec3::new(-24.0, -980.0, -24.0))
            .uniform(writer.lit(Vec3::new(24.0, -740.0, 24.0)))
            + writer.prop(wind) * writer.lit(2.2))
        .expr(),
    );
    let init_size = SetAttributeModifier::new(
        Attribute::SIZE2,
        (writer
            .lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.0,
                RAIN_STREAK_WIDTH_RANGE.0,
            ))
            .uniform(writer.lit(Vec2::new(
                RAIN_STREAK_LENGTH_RANGE.1,
                RAIN_STREAK_WIDTH_RANGE.1,
            )))
            * writer.prop(streak_scale))
        .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.55).uniform(writer.lit(0.90)).expr(),
    );
    let kill_aabb = KillAabbModifier::new(
        writer.prop(kill_center).expr(),
        writer.prop(kill_half_size).expr(),
    );
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    let (init_column, ceiling_clip) = ceiling_clip_modifiers(
        &mut module,
        ceiling_bounds_expr,
        spawn_column_height_expr,
        48.0,
    );

    EffectAsset::new(
        RAIN_EFFECT_CAPACITY,
        SpawnerSettings::rate(900.0.into()),
        module,
    )
    .with_name("et_weather_rain")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_vel)
    .init(init_size)
    .init(init_age)
    .init(init_lifetime)
    .update(kill_aabb)
    .update(ceiling_clip)
    .render(ColorOverLifetimeModifier {
        gradient: color_gradient,
        blend: ColorBlendMode::Overwrite,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::AlongVelocity))
    .render(RainStreakRenderModifier)
}

/// Builds the `bevy_hanabi` GPU [`EffectAsset`] for snowfall: flakes enter at the top of a
/// viewer-centred square volume, drift down through turbulent air ([`SnowDriftModifier`]) and
/// land on the ground or a roof ([`WeatherCeilingClipModifier`]).
#[must_use]
pub fn build_snow_effect() -> EffectAsset {
    let writer = ExprWriter::new();
    let spawn_radius = writer.add_property("spawn_radius", DEFAULT_SNOW_SPAWN_RADIUS.into());
    let spawn_column_height =
        writer.add_property("spawn_column_height", SNOW_REFERENCE_COLUMN_HEIGHT.into());
    let wind = writer.add_property("wind", Vec3::new(18.0, 0.0, 8.0).into());
    let kill_center = writer.add_property("kill_center", Vec3::ZERO.into());
    let kill_half_size = writer.add_property("kill_half_size", Vec3::splat(768.0).into());
    let ceiling_bounds = writer.add_property("ceiling_bounds", Vec4::ZERO.into());
    let flake_epoch = writer.add_property("flake_epoch", 0.0_f32.into());
    let flake_light = writer.add_property("flake_light", 1.0_f32.into());

    // Uniform over the square footprint that `SnowDriftModifier` wraps flakes around.
    let init_pos = SetAttributeModifier::new(
        Attribute::POSITION,
        (writer
            .lit(Vec3::new(-1.0, 0.0, -1.0))
            .uniform(writer.lit(Vec3::new(1.0, 0.0, 1.0)))
            * writer.prop(spawn_radius))
        .expr(),
    );
    let init_flake = SnowFlakeInitModifier {
        wind: writer.prop(wind).expr(),
        epoch: writer.prop(flake_epoch).expr(),
        light: writer.prop(flake_light).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer
            .lit(SNOW_FLAKE_LIFETIME_RANGE.0)
            .uniform(writer.lit(SNOW_FLAKE_LIFETIME_RANGE.1))
            .expr(),
    );
    let update_drift = SnowDriftModifier {
        wind: writer.prop(wind).expr(),
        center: writer.prop(kill_center).expr(),
        kill_half_size: writer.prop(kill_half_size).expr(),
        half_extent: writer.prop(spawn_radius).expr(),
        epoch: writer.prop(flake_epoch).expr(),
        light: writer.prop(flake_light).expr(),
    };
    let ceiling_bounds_expr = writer.prop(ceiling_bounds).expr();
    let spawn_column_height_expr = writer.prop(spawn_column_height).expr();

    let mut module = writer.finish();
    let (init_column, ceiling_clip) = ceiling_clip_modifiers(
        &mut module,
        ceiling_bounds_expr,
        spawn_column_height_expr,
        2.0,
    );

    EffectAsset::new(
        SNOW_EFFECT_CAPACITY,
        SpawnerSettings::rate(180.0.into()),
        module,
    )
    .with_name("et_weather_snow")
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_column)
    .init(init_flake)
    .init(init_age)
    .init(init_lifetime)
    .update(update_drift)
    .update(ceiling_clip)
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(SnowFlakeRenderModifier)
}

/// Startup system building GPU `bevy_hanabi` weather [`EffectAsset`] presets (gracefully skipped
/// in headless tests that do not register `Assets<EffectAsset>`).
pub fn init_weather_assets(mut commands: Commands, effects: Option<ResMut<Assets<EffectAsset>>>) {
    let Some(mut effects) = effects else {
        return;
    };
    let rain_effect = effects.add(build_rain_effect());
    let snow_effect = effects.add(build_snow_effect());

    commands.insert_resource(WeatherAssets {
        rain_effect,
        snow_effect,
    });
}

/// Drives the GPU `bevy_hanabi` rain/snow emitter around the active camera and updates its
/// per-column [`SkyCeilingMap`] GPU texture and kill bounds.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_weather_particles(
    mut commands: Commands,
    (time, clock): (
        Option<Res<Time>>,
        Option<Res<crate::render::PresentationClock>>,
    ),
    config: Res<WeatherConfig>,
    quality: Res<VfxQuality>,
    ceiling: Res<SkyCeilingMap>,
    assets: Option<Res<WeatherAssets>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut bind_gen: Option<ResMut<HanabiTextureBindGeneration>>,
    mut runtime: Option<ResMut<crate::render::visual_lab::VisualLabRuntimeAssets>>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut emitters: Query<(
        Entity,
        &WeatherEmitter,
        &mut Transform,
        Option<&mut EffectSpawner>,
        Option<&mut EffectProperties>,
        Option<&mut EffectMaterial>,
    )>,
    (compiled_emitters, hanabi_clock): (
        Query<&CompiledParticleEffect, With<WeatherEmitter>>,
        Option<Res<Time<EffectSimulation>>>,
    ),
    occlusion: Option<Res<WorldViewOcclusion>>,
    night: Option<Res<crate::render::night::NightLighting>>,
    (mut ceiling_gpu, mut last_clock_epoch): (Local<WeatherCeilingGpuCache>, Local<u64>),
) {
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        for (entity, _, _, _, _, _) in &emitters {
            commands.entity(entity).try_despawn();
        }
        ceiling_gpu.last_viewer = None;
        ceiling_gpu.snow_prefill_remaining = 0.0;
        ceiling_gpu.snow_idle_secs = 0.0;
        ceiling_gpu.snow_epoch = 0.0;
        ceiling_gpu.cached_clip = None;
    }
    if config.kind == WeatherKind::None {
        if !epoch_reset {
            for (entity, _, _, _, _, _) in &emitters {
                commands.entity(entity).try_despawn();
            }
        }
        ceiling_gpu.last_viewer = None;
        ceiling_gpu.snow_prefill_remaining = 0.0;
        ceiling_gpu.snow_idle_secs = 0.0;
        ceiling_gpu.cached_clip = None;
        return;
    }

    let Some(assets) = assets else {
        return;
    };

    // Behind an opaque menu / RoQ cinematic no world camera renders (#209): pause emission in
    // place (no viewer to follow, no new emitter) until the view is visible again.
    if occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded)
    {
        for (_, _, _, maybe_spawner, _, _) in &mut emitters {
            if let Some(mut spawner) = maybe_spawner
                && spawner.active
            {
                spawner.active = false;
            }
        }
        return;
    }

    // Keep the persistent GPU ceiling heightfield texture synchronized in-place whenever
    // SkyCeilingMap loads/changes so Hanabi's cached bind group never dangles on a replaced
    // Handle<Image> (#352). Share the same Rg16Float handle and revision counter with
    // VisualLabRuntimeAssets so each ceiling update is built and uploaded once instead of twice.
    let dims = ceiling.dimensions();
    let rev = ceiling.revision();
    if (ceiling_gpu.image.is_none()
        || ceiling_gpu.dims != dims
        || ceiling_gpu.revision != rev
        || ceiling.is_changed())
        && let Some(images) = images.as_deref_mut()
    {
        if let Some(rt) = runtime.as_deref()
            && rev != 0
            && rt.ceiling_revision == rev
            && let Some(shared) = rt.ceiling_texture.as_ref()
            && images.contains(shared)
        {
            ceiling_gpu.image = Some(shared.clone());
            ceiling_gpu.bounds = if rt.ceiling_valid {
                rt.ceiling_bounds
            } else {
                Vec4::ZERO
            };
            ceiling_gpu.dims = dims;
            ceiling_gpu.revision = rev;
            ceiling_gpu.cached_clip = None;
        } else {
            if ceiling_gpu.image.is_none()
                && let Some(shared) = runtime.as_deref().and_then(|rt| rt.ceiling_texture.clone())
            {
                ceiling_gpu.image = Some(shared);
            }
            let (img, bounds) = build_weather_ceiling_texture(&ceiling);
            match ceiling_gpu.image.as_ref() {
                Some(handle) => {
                    if let Some(mut slot) = images.get_mut(handle) {
                        *slot = img;
                    } else {
                        ceiling_gpu.image = Some(images.add(img));
                    }
                }
                None => {
                    ceiling_gpu.image = Some(images.add(img));
                }
            }
            ceiling_gpu.bounds = bounds;
            ceiling_gpu.dims = dims;
            ceiling_gpu.revision = rev;
            let valid = bounds.z > 0.0 && bounds.w > 0.0;
            crate::render::material::write_q3_global_scene_ceiling_bounds(
                images,
                if valid { bounds } else { Vec4::ZERO },
            );
            let runtime_needs_sync = runtime.as_deref().is_some_and(|rt| {
                rt.ceiling_texture != ceiling_gpu.image
                    || rt.ceiling_bounds != bounds
                    || rt.ceiling_valid != valid
                    || rt.ceiling_revision != rev
            });
            if runtime_needs_sync && let Some(rt) = runtime.as_deref_mut() {
                rt.ceiling_texture = ceiling_gpu.image.clone();
                rt.ceiling_bounds = bounds;
                rt.ceiling_valid = valid;
                rt.ceiling_revision = rev;
            }
            if let Some(bind_gen) = bind_gen.as_deref_mut() {
                bind_gen.bump();
            }
            ceiling_gpu.cached_clip = None;
        }
    }

    let viewer = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map_or(Vec3::ZERO, |(_, tf)| tf.translation());
    let clip_cell = (viewer / 32.0).floor().as_ivec3();
    let clip = match ceiling_gpu.cached_clip {
        Some((cell, kind, cached)) if cell == clip_cell && kind == config.kind => cached,
        _ => {
            let computed = compute_weather_clip_volume(viewer, &config, &ceiling);
            ceiling_gpu.cached_clip = Some((clip_cell, config.kind, computed));
            computed
        }
    };
    let spawn_radius = effective_spawn_radius(&config);
    let column_height = clip.spawn_column_height();
    let streak_scale = rain_streak_scale(config.drop_weight, config.wind);
    let is_snow = config.kind == WeatherKind::Snow;
    let snow_population = snow_flake_population(*quality, config.intensity);
    let base_spawn_rate = if is_snow {
        snow_spawn_rate(snow_population, clip.mean_fall_height)
    } else {
        weather_spawn_rate(config.kind, *quality, config.intensity)
    };
    let active = clip.active && base_spawn_rate > 0.0;

    let has_matching_emitter = !epoch_reset
        && emitters
            .iter()
            .any(|(_, e, _, _, _, _)| e.kind == config.kind);
    let dt = match (clock.as_deref(), time.as_deref()) {
        (Some(c), _) if c.is_deterministic() => crate::vfx::clamp_visual_dt(c.delta_secs()),
        (_, Some(t)) => crate::vfx::clamp_visual_dt(t.delta_secs()),
        _ => 1.0 / 60.0,
    };
    if is_snow {
        let jumped = ceiling_gpu
            .last_viewer
            .is_some_and(|prev| prev.distance(viewer) > spawn_radius * 0.5);
        if jumped {
            // A teleport: the flakes wrapped around the new position no longer match its
            // terrain, so reap them all and fill the column afresh.
            ceiling_gpu.snow_epoch = (ceiling_gpu.snow_epoch + 1.0) % 1024.0;
        }
        if !has_matching_emitter || jumped {
            ceiling_gpu.snow_prefill_remaining = SNOW_PREFILL_DURATION_SEC;
            ceiling_gpu.snow_idle_secs = 0.0;
        } else if !active {
            ceiling_gpu.snow_idle_secs += dt;
        } else if ceiling_gpu.snow_idle_secs > 0.0 {
            // Back from deep indoors: top the column up by the share of flakes that landed
            // while nothing was spawning.
            let landed = (ceiling_gpu.snow_idle_secs * SNOW_MEAN_FALL_SPEED
                / clip.mean_fall_height.max(64.0))
            .clamp(0.0, 1.0);
            ceiling_gpu.snow_prefill_remaining = ceiling_gpu
                .snow_prefill_remaining
                .max(SNOW_PREFILL_DURATION_SEC * landed);
            ceiling_gpu.snow_idle_secs = 0.0;
        }
    } else {
        ceiling_gpu.snow_prefill_remaining = 0.0;
        ceiling_gpu.snow_idle_secs = 0.0;
    }
    ceiling_gpu.last_viewer = Some(viewer);

    // Snow normally enters through a thin slab at the top of the column and falls all the way
    // down; only a pre-fill burst seeds the whole column at once. The burst is timed from the
    // moment the GPU effect starts consuming spawns (its pipelines compile asynchronously),
    // otherwise it would be spent on an effect that cannot emit yet. Without the Hanabi plugin
    // (headless) nothing ever reports readiness, so there is nothing to wait for.
    let prefilling = is_snow && active && ceiling_gpu.snow_prefill_remaining > 0.0;
    let emitter_ready = has_matching_emitter
        && (hanabi_clock.is_none()
            || compiled_emitters
                .iter()
                .all(CompiledParticleEffect::is_ready));
    let effective_spawn_rate = if prefilling {
        if emitter_ready {
            ceiling_gpu.snow_prefill_remaining = (ceiling_gpu.snow_prefill_remaining - dt).max(0.0);
        }
        (snow_population / SNOW_PREFILL_DURATION_SEC).max(base_spawn_rate)
    } else {
        base_spawn_rate
    };
    let spawn_column_height = if is_snow && !prefilling {
        SNOW_SPAWN_SLAB_HEIGHT
    } else {
        column_height
    };
    let flake_epoch = ceiling_gpu.snow_epoch;
    let flake_light = snow_flake_light(night.as_deref().map_or(0.0, |n| n.night_factor));
    let spawner_settings = SpawnerSettings::rate(effective_spawn_rate.max(0.0).into());
    let ceiling_bounds = ceiling_gpu.bounds;
    let ceiling_image = ceiling_gpu.image.clone();

    let mut matched = false;
    if !epoch_reset {
        for (entity, emitter, mut transform, maybe_spawner, maybe_props, maybe_mat) in &mut emitters
        {
            if emitter.kind != config.kind || matched {
                commands.entity(entity).try_despawn();
                continue;
            }
            matched = true;
            if transform.translation != clip.emitter_pos {
                transform.translation = clip.emitter_pos;
            }
            if let Some(mut spawner) = maybe_spawner {
                if spawner.active != active {
                    spawner.active = active;
                }
                if spawner.settings != spawner_settings {
                    spawner.settings = spawner_settings;
                }
            }
            if let Some(props) = maybe_props {
                let props =
                    EffectProperties::set_if_changed(props, "spawn_radius", spawn_radius.into());
                let props = EffectProperties::set_if_changed(
                    props,
                    "spawn_column_height",
                    spawn_column_height.into(),
                );
                let props = EffectProperties::set_if_changed(props, "wind", config.wind.into());
                let props = match config.kind {
                    WeatherKind::Rain => {
                        EffectProperties::set_if_changed(props, "streak_scale", streak_scale.into())
                    }
                    WeatherKind::Snow => {
                        let props = EffectProperties::set_if_changed(
                            props,
                            "flake_epoch",
                            flake_epoch.into(),
                        );
                        EffectProperties::set_if_changed(props, "flake_light", flake_light.into())
                    }
                    WeatherKind::None => props,
                };
                let props =
                    EffectProperties::set_if_changed(props, "kill_center", clip.kill_center.into());
                let props = EffectProperties::set_if_changed(
                    props,
                    "kill_half_size",
                    clip.kill_half_size.into(),
                );
                let _ = EffectProperties::set_if_changed(
                    props,
                    "ceiling_bounds",
                    ceiling_bounds.into(),
                );
            }
            if let Some(img) = ceiling_image.as_ref() {
                match maybe_mat {
                    Some(mut mat) => {
                        if mat.images.first() != Some(img) {
                            mat.images = vec![img.clone()];
                        }
                    }
                    None => {
                        commands.entity(entity).insert(EffectMaterial {
                            images: vec![img.clone()],
                        });
                    }
                }
            }
        }
    }

    if !matched {
        let handle = match config.kind {
            WeatherKind::Rain => assets.rain_effect.clone(),
            WeatherKind::Snow => assets.snow_effect.clone(),
            WeatherKind::None => unreachable!(),
        };
        let mut prop_list = vec![
            ("spawn_radius".to_owned(), spawn_radius.into()),
            ("spawn_column_height".to_owned(), spawn_column_height.into()),
            ("wind".to_owned(), config.wind.into()),
            ("kill_center".to_owned(), clip.kill_center.into()),
            ("kill_half_size".to_owned(), clip.kill_half_size.into()),
            ("ceiling_bounds".to_owned(), ceiling_bounds.into()),
        ];
        match config.kind {
            WeatherKind::Rain => prop_list.push(("streak_scale".to_owned(), streak_scale.into())),
            WeatherKind::Snow => {
                prop_list.push(("flake_epoch".to_owned(), flake_epoch.into()));
                prop_list.push(("flake_light".to_owned(), flake_light.into()));
            }
            WeatherKind::None => {}
        }
        let props = EffectProperties::default().with_properties(prop_list);
        let mut pe = ParticleEffect::new(handle);
        let weather_tag = match config.kind {
            WeatherKind::Rain => 1,
            WeatherKind::Snow => 2,
            WeatherKind::None => 0,
        };
        pe.prng_seed = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("weather", weather_tag));
        let mut ec = commands.spawn((
            Name::new("WeatherGpuEmitter"),
            WeatherEmitter { kind: config.kind },
            pe,
            EffectSpawner::new(&spawner_settings).with_active(active),
            props,
            Transform::from_translation(clip.emitter_pos),
        ));
        if let Some(img) = ceiling_image {
            ec.insert(EffectMaterial { images: vec![img] });
        }
    }
}
