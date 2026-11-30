//! Atmospheric/distance map fog state and ceiling-clipped rain/snow weather simulation.

mod ceiling;
mod effects;
#[cfg(test)]
mod tests;

use bevy::pbr::DistanceFog;
use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};
use etgold_bsp::BspMap;

pub use ceiling::{
    DEFAULT_SKY_CELL_SIZE, SkyCeilingMap, WeatherCeilingGpuCache, WeatherClipVolume,
    build_weather_ceiling_texture, compute_weather_clip_volume,
};
pub use effects::{
    RainStreakRenderModifier, SnowFlakeRenderModifier, WEATHER_CEILING_SLOT,
    WeatherCeilingClipModifier, WeatherColumnInitModifier, build_rain_effect,
    build_rain_splash_effect, build_snow_effect, weather_spawn_rate,
};

use crate::render::SkyPortalCamera;
use crate::render::occlusion::WorldViewOcclusion;
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::particles::VfxQuality;

/// Active map weather precipitation kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WeatherKind {
    #[default]
    None,
    Rain,
    Snow,
}

/// Default horizontal spawn radius (Quake units) for rain multi-depth layers.
pub const DEFAULT_RAIN_SPAWN_RADIUS: f32 = 900.0;
/// Default horizontal spawn radius (Quake units) for snow so foreground, midground, and sky
/// remain richly populated within the 4096-particle buffer.
pub const DEFAULT_SNOW_SPAWN_RADIUS: f32 = 680.0;
/// GPU particle buffer capacity for rain streaks.
pub const RAIN_EFFECT_CAPACITY: u32 = 4096;
/// GPU particle buffer capacity for drifting snowflakes (exceeds Railgun's ~2,880 steady-state
/// demand at `D=2400`).
pub const SNOW_EFFECT_CAPACITY: u32 = 4096;
/// Minimum and maximum base rain streak length (Quake units) before `W=` / wind modulation.
pub const RAIN_STREAK_LENGTH_RANGE: (f32, f32) = (92.0, 140.0);
/// Minimum and maximum base rain streak width (Quake units) before `W=` modulation.
pub const RAIN_STREAK_WIDTH_RANGE: (f32, f32) = (0.18, 0.25);
/// Minimum and maximum base snowflake diameter (Quake units) before mild distance compensation.
pub const SNOW_FLAKE_SIZE_RANGE: (f32, f32) = (2.5, 5.0);
/// Duration (seconds) of the initial snow column pre-fill burst on map load or camera teleport.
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

/// Effective horizontal spawn radius for `config`, capping snow to [`DEFAULT_SNOW_SPAWN_RADIUS`]
/// when using the wider rain default so snowflakes stay dense across foreground and midground.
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

/// Detects [`WeatherKind`] from W:ET `worldspawn` `"atmosphere"` entity metadata
/// (e.g. `"T=RAIN,..."` or `"T=SNOW,..."`).
#[must_use]
pub fn detect_map_weather(map: &BspMap) -> WeatherKind {
    map_atmosphere(map).map_or(WeatherKind::None, |a| a.kind)
}

/// Parsed worldspawn `"atmosphere"` (`CG_EffectParse`) of `map`.
#[must_use]
pub fn map_atmosphere(map: &BspMap) -> Option<AtmosphereParams> {
    map.worldspawn()
        .and_then(|ws| ws.get("atmosphere"))
        .and_then(AtmosphereParams::parse)
}

/// `cg_atmosphericEffects` (`0` off, `0..1` scales the drop count, `>= 1` full).
pub const ATMOSPHERIC_EFFECTS_CVAR: &str = "cg_atmosphericEffects";

/// `CG_EffectParse` atmosphere description: `T=RAIN|SNOW` followed by `B=` base-weather
/// seconds, `C=` change seconds, `G=` gust seconds, `BV=` / `GV=` base / gust horizontal drop
/// velocity, `W=` base / gust drop weight, `D=` base / gust drop count, `H=` height offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AtmosphereParams {
    pub kind: WeatherKind,
    pub base_secs: (f32, f32),
    pub change_secs: (f32, f32),
    pub gust_secs: (f32, f32),
    /// Z-up horizontal velocity `(x, y)` of drops in calm weather.
    pub base_vec: glam::Vec2,
    /// Z-up horizontal velocity `(x, y)` of drops during a gust.
    pub gust_vec: glam::Vec2,
    pub base_weight: f32,
    pub gust_weight: f32,
    pub base_drops: f32,
    pub gust_drops: f32,
    pub height_offset: i32,
}

impl AtmosphereParams {
    /// `CG_EffectParse` defaults (`B=5 10`, `C=1`, `G=0 2`, `BV=0 0`, `GV=100 100`, `W=0.7 1.5`,
    /// `D=300`).
    #[must_use]
    pub const fn defaults(kind: WeatherKind) -> Self {
        Self {
            kind,
            base_secs: (5.0, 10.0),
            change_secs: (1.0, 1.0),
            gust_secs: (0.0, 2.0),
            base_vec: glam::Vec2::ZERO,
            gust_vec: glam::Vec2::new(100.0, 100.0),
            base_weight: 0.7,
            gust_weight: 1.5,
            base_drops: 300.0,
            gust_drops: 300.0,
            height_offset: 0,
        }
    }

    /// Parses an atmosphere string; it must start with `T=RAIN` or `T=SNOW`.
    #[must_use]
    pub fn parse(effect: &str) -> Option<Self> {
        let mut out: Option<Self> = None;
        for part in effect.split(',') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            let Some(params) = out.as_mut() else {
                // The first key must be the type.
                if !key.eq_ignore_ascii_case("T") {
                    return None;
                }
                let kind = if value.eq_ignore_ascii_case("RAIN") {
                    WeatherKind::Rain
                } else if value.eq_ignore_ascii_case("SNOW") {
                    WeatherKind::Snow
                } else {
                    return None;
                };
                out = Some(Self::defaults(kind));
                continue;
            };
            // `CG_EP_ParseFloats`: one value fills both.
            let mut nums = value
                .split_whitespace()
                .map(|v| v.parse::<f32>().unwrap_or(0.0));
            let a = nums.next().unwrap_or(0.0);
            let b = nums.next().unwrap_or(a);
            match key.to_ascii_uppercase().as_str() {
                "B" => params.base_secs = (a, b),
                "C" => params.change_secs = (a, b),
                "G" => params.gust_secs = (a, b),
                "BV" => params.base_vec = glam::Vec2::new(a, b),
                "GV" => params.gust_vec = glam::Vec2::new(a, b),
                "W" => (params.base_weight, params.gust_weight) = (a, b),
                "D" => (params.base_drops, params.gust_drops) = (a, b),
                "H" => params.height_offset = (a as i32).max(0),
                _ => {}
            }
        }
        out
    }
}

/// Gust cycle of `CG_EffectGust` / `CG_EffectGustCurrent`: calm for `B` seconds, ramping over
/// `C` seconds to the gust (`GV`, gust drop count) for `G` seconds and back.
#[derive(Resource, Debug, Clone, Default)]
pub struct AtmosphereState {
    pub params: Option<AtmosphereParams>,
    map_key: usize,
    base_end: f64,
    gust_start: f64,
    gust_end: f64,
    base_start: f64,
    rng: u32,
}

impl AtmosphereState {
    fn roll(&mut self) -> f32 {
        crate::vfx::routing::next_roll(&mut self.rng)
    }

    fn range(&mut self, (lo, hi): (f32, f32)) -> f64 {
        f64::from(lo + (hi - lo).max(0.0) * self.roll())
    }

    /// `CG_EffectGust`: schedules the next calm -> gust -> calm cycle starting at `now`.
    pub fn schedule_gust(&mut self, now: f64) {
        let Some(p) = self.params else {
            return;
        };
        self.base_end = now + self.range(p.base_secs);
        self.gust_start = self.base_end + self.range(p.change_secs);
        self.gust_end = self.gust_start + self.range(p.gust_secs);
        self.base_start = self.gust_end + self.range(p.change_secs);
    }

    fn gust_fraction(&mut self, now: f64) -> Option<(AtmosphereParams, f32)> {
        let p = self.params?;
        let frac = if now < self.base_end {
            0.0
        } else if now < self.gust_start {
            ((now - self.base_end) / (self.gust_start - self.base_end).max(1e-3)).clamp(0.0, 1.0)
                as f32
        } else if now < self.gust_end {
            1.0
        } else {
            let f = (1.0 - (now - self.gust_end) / (self.base_start - self.gust_end).max(1e-3))
                .clamp(0.0, 1.0) as f32;
            if now >= self.base_start {
                self.schedule_gust(now);
            }
            f
        };
        Some((p, frac))
    }

    /// `CG_EffectGustCurrent`: `(Z-up horizontal drop velocity, drop count)` at `now`,
    /// rescheduling once the cycle ends.
    pub fn current(&mut self, now: f64) -> Option<(glam::Vec2, f32)> {
        let (vec, drops, _) = self.current_with_weight(now)?;
        Some((vec, drops))
    }

    /// `CG_EffectGustCurrent` including interpolated `W=` drop weight:
    /// `(Z-up horizontal drop velocity, drop count, drop weight)` at `now`.
    pub fn current_with_weight(&mut self, now: f64) -> Option<(glam::Vec2, f32, f32)> {
        let (p, f) = self.gust_fraction(now)?;
        Some((
            p.base_vec.lerp(p.gust_vec, f),
            p.base_drops + (p.gust_drops - p.base_drops) * f,
            p.base_weight + (p.gust_weight - p.base_weight) * f,
        ))
    }
}

/// Reference drop count giving [`WeatherConfig::intensity`] `1.0` (stock maps use `D=1000` for
/// rain and `D=2000` for snow).
const fn reference_drops(kind: WeatherKind) -> f32 {
    match kind {
        WeatherKind::Snow => 2000.0,
        WeatherKind::Rain | WeatherKind::None => 1000.0,
    }
}

/// Precipitation scale from `cg_atmosphericEffects` (`CG_AddAtmosphericEffects`).
#[must_use]
pub fn atmospheric_effects_scale(value: f32) -> f32 {
    if value <= 0.0 { 0.0 } else { value.min(1.0) }
}

/// `Startup`: registers `cg_atmosphericEffects` (archived; vanilla 2.60b default `1`).
pub fn register_weather_cvars_system(cvars: Option<ResMut<crate::ui::CvarStore>>) {
    if let Some(mut cvars) = cvars {
        let _ = cvars.0.register(
            "cg_atmosphericEffects",
            "1",
            etgold_cvar::CvarFlags::ARCHIVE,
        );
    }
}

/// `Update`: parses the loaded map's atmosphere, runs the gust cycle, and drives
/// [`WeatherConfig`] density / wind and `cg_atmosphericEffects`.
pub fn update_atmosphere_system(
    time: Res<Time>,
    loaded_map: Option<Res<crate::render::bsp_loader::LoadedMapAssets>>,
    cvars: Option<Res<crate::ui::CvarStore>>,
    mut state: ResMut<AtmosphereState>,
    mut config: ResMut<WeatherConfig>,
) {
    let now = time.elapsed_secs_f64();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_ref());
    let key = bsp.map_or(0, |b| std::sync::Arc::as_ptr(b) as usize);
    if key != state.map_key {
        state.map_key = key;
        state.params = bsp.and_then(|b| map_atmosphere(b));
        state.rng = (key as u32) | 1;
        state.schedule_gust(now);
    }
    let scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_str(ATMOSPHERIC_EFFECTS_CVAR))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map_or(1.0, atmospheric_effects_scale);
    let Some((vec, drops, weight)) = state.current_with_weight(now) else {
        return;
    };
    let kind = state.params.map_or(WeatherKind::None, |p| p.kind);
    let intensity = (drops / reference_drops(kind)).clamp(0.05, 2.0) * scale;
    let drop_weight = weight.clamp(0.4, 2.5);
    // The rain effect adds `wind * 2.2` to the drop velocity (Bevy `(x, -y)`).
    let wind = Vec3::new(vec.x, 0.0, -vec.y) / 2.2;
    if (config.intensity - intensity).abs() > 1e-3
        || (config.drop_weight - drop_weight).abs() > 1e-3
        || config.wind.distance(wind) > 0.05
    {
        config.intensity = intensity;
        config.drop_weight = drop_weight;
        config.wind = wind;
    }
}

/// Active map fog resource applied automatically to 3D cameras.
#[derive(Resource, Debug, Default, Clone)]
pub struct MapFogSettings {
    pub fog: Option<DistanceFog>,
}

/// Pre-built `bevy_hanabi` GPU [`EffectAsset`] handles for precipitation.
#[derive(Resource, Clone)]
pub struct WeatherAssets {
    pub rain_effect: Handle<EffectAsset>,
    pub snow_effect: Handle<EffectAsset>,
    /// Tiny droplet crown where a raindrop hits the ground / a roof.
    pub rain_splash: Handle<EffectAsset>,
}

/// Marker component attached to the active GPU `bevy_hanabi` weather emitter entity.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeatherEmitter {
    pub kind: WeatherKind,
}

/// Startup system building GPU `bevy_hanabi` weather [`EffectAsset`] presets (gracefully skipped
/// in headless tests that do not register `Assets<EffectAsset>`).
pub fn init_weather_assets(mut commands: Commands, effects: Option<ResMut<Assets<EffectAsset>>>) {
    let Some(mut effects) = effects else {
        return;
    };
    let rain_effect = effects.add(build_rain_effect());
    let snow_effect = effects.add(build_snow_effect());
    let rain_splash = effects.add(build_rain_splash_effect());

    commands.insert_resource(WeatherAssets {
        rain_effect,
        snow_effect,
        rain_splash,
    });
}

/// Drives the GPU `bevy_hanabi` rain/snow emitter around the active camera and updates its
/// per-column [`SkyCeilingMap`] GPU texture and kill bounds.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_weather_particles(
    mut commands: Commands,
    time: Option<Res<Time>>,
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
    occlusion: Option<Res<WorldViewOcclusion>>,
    mut ceiling_gpu: Local<WeatherCeilingGpuCache>,
) {
    if config.kind == WeatherKind::None {
        for (entity, _, _, _, _, _) in &emitters {
            commands.entity(entity).despawn();
        }
        ceiling_gpu.last_viewer = None;
        ceiling_gpu.snow_prefill_remaining = 0.0;
        return;
    }

    let Some(assets) = assets else {
        return;
    };

    // Behind an opaque menu / RoQ cinematic no world camera renders: pause emission in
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
    // Handle<Image>. Share the same 256x256 Rg16Float handle with VisualLabRuntimeAssets
    // so only one GPU ceiling texture is uploaded per map.
    let dims = ceiling.dimensions();
    if let Some(images) = images.as_deref_mut()
        && (ceiling_gpu.image.is_none() || ceiling_gpu.dims != dims || ceiling.is_changed())
    {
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
        let valid = bounds.z > 0.0 && bounds.w > 0.0;
        let runtime_needs_sync = runtime.as_deref().is_some_and(|rt| {
            rt.ceiling_texture != ceiling_gpu.image
                || rt.ceiling_bounds != bounds
                || rt.ceiling_valid != valid
        });
        if runtime_needs_sync && let Some(rt) = runtime.as_deref_mut() {
            rt.ceiling_texture = ceiling_gpu.image.clone();
            rt.ceiling_bounds = bounds;
            rt.ceiling_valid = valid;
        }
        if let Some(bind_gen) = bind_gen.as_deref_mut() {
            bind_gen.bump();
        }
    }

    let viewer = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map_or(Vec3::ZERO, |(_, tf)| tf.translation());
    let clip = compute_weather_clip_volume(viewer, &config, &ceiling);
    let spawn_radius = effective_spawn_radius(&config);
    let spawn_column_height = clip.spawn_column_height();
    let streak_scale = rain_streak_scale(config.drop_weight, config.wind);
    let base_spawn_rate = weather_spawn_rate(config.kind, *quality, config.intensity);
    let active = clip.active && base_spawn_rate > 0.0;

    let has_matching_emitter = emitters
        .iter()
        .any(|(_, e, _, _, _, _)| e.kind == config.kind);
    if config.kind == WeatherKind::Snow {
        let jumped = ceiling_gpu
            .last_viewer
            .is_some_and(|prev| prev.distance(viewer) > spawn_radius * 0.5);
        if !has_matching_emitter || jumped {
            ceiling_gpu.snow_prefill_remaining = SNOW_PREFILL_DURATION_SEC;
        }
    } else {
        ceiling_gpu.snow_prefill_remaining = 0.0;
    }
    ceiling_gpu.last_viewer = Some(viewer);

    let effective_spawn_rate =
        if config.kind == WeatherKind::Snow && active && ceiling_gpu.snow_prefill_remaining > 0.0 {
            let dt = time
                .as_deref()
                .map_or(1.0 / 60.0, |t| crate::vfx::clamp_visual_dt(t.delta_secs()));
            ceiling_gpu.snow_prefill_remaining = (ceiling_gpu.snow_prefill_remaining - dt).max(0.0);
            (base_spawn_rate * 4.0).min(2800.0)
        } else {
            base_spawn_rate
        };
    let spawner_settings = SpawnerSettings::rate(effective_spawn_rate.max(0.0).into());
    let ceiling_bounds = ceiling_gpu.bounds;
    let ceiling_image = ceiling_gpu.image.clone();

    let mut matched = false;
    for (entity, emitter, mut transform, maybe_spawner, maybe_props, maybe_mat) in &mut emitters {
        if emitter.kind != config.kind || matched {
            commands.entity(entity).despawn();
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
            let props = if config.kind == WeatherKind::Rain {
                EffectProperties::set_if_changed(props, "streak_scale", streak_scale.into())
            } else {
                props
            };
            let props =
                EffectProperties::set_if_changed(props, "kill_center", clip.kill_center.into());
            let props = EffectProperties::set_if_changed(
                props,
                "kill_half_size",
                clip.kill_half_size.into(),
            );
            let _ =
                EffectProperties::set_if_changed(props, "ceiling_bounds", ceiling_bounds.into());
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
        if config.kind == WeatherKind::Rain {
            prop_list.push(("streak_scale".to_owned(), streak_scale.into()));
        }
        let props = EffectProperties::default().with_properties(prop_list);
        let mut ec = commands.spawn((
            Name::new("WeatherGpuEmitter"),
            WeatherEmitter { kind: config.kind },
            ParticleEffect::new(handle),
            EffectSpawner::new(&spawner_settings).with_active(active),
            props,
            Transform::from_translation(clip.emitter_pos),
        ));
        if let Some(img) = ceiling_image {
            ec.insert(EffectMaterial { images: vec![img] });
        }
    }
}

/// Pooled splash emitter marker.
#[derive(Component, Debug, Clone, Copy)]
pub struct RainSplash;

/// Concurrent splash emitters around the viewer (re-triggered round-robin).
pub const MAX_RAIN_SPLASHES: usize = 16;

/// Splashes per second around the viewer for `intensity` / `quality`.
#[must_use]
pub fn rain_splash_rate(kind: WeatherKind, quality: VfxQuality, intensity: f32) -> f32 {
    if kind != WeatherKind::Rain {
        return 0.0;
    }
    55.0 * quality.particle_density_scale() * intensity.clamp(0.0, 2.0)
}

/// Splash state: round-robin emitter ring and the fractional spawn accumulator.
#[derive(Default)]
pub struct RainSplashState {
    ring: Vec<Entity>,
    cursor: usize,
    accum: f32,
    rng: u32,
}

/// `Update`: raindrops strike the surface under each `SkyCeilingMap` column around the viewer
/// (the column's highest solid surface: open ground, or the roof sheltering it) with a small
/// droplet crown.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn spawn_rain_splashes_system(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<WeatherConfig>,
    quality: Res<VfxQuality>,
    ceiling: Res<SkyCeilingMap>,
    assets: Option<Res<WeatherAssets>>,
    cameras: Query<
        (&Camera, &GlobalTransform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut splashes: Query<(&mut Transform, &mut EffectSpawner), With<RainSplash>>,
    occlusion: Option<Res<WorldViewOcclusion>>,
    mut state: Local<RainSplashState>,
) {
    let rate = rain_splash_rate(config.kind, *quality, config.intensity);
    let hidden = occlusion
        .as_deref()
        .is_some_and(WorldViewOcclusion::is_occluded);
    if rate <= 0.0 || hidden {
        if config.kind != WeatherKind::Rain {
            for e in state.ring.drain(..) {
                commands.entity(e).try_despawn();
            }
        }
        state.accum = 0.0;
        return;
    }
    let Some(assets) = assets else {
        return;
    };
    let Some(viewer) = cameras
        .iter()
        .find(|(camera, _)| camera.is_active)
        .map(|(_, tf)| tf.translation())
    else {
        return;
    };
    // Cap per-frame dt and fractional accumulator so a frame hitch / alt-tab cannot trigger
    // hundreds of splash resets in a single frame or poison the accumulator on non-finite dt.
    let dt = crate::vfx::clamp_visual_dt(time.delta_secs());
    state.accum = (state.accum + rate * dt).min(4.0);
    let radius = config.spawn_radius.clamp(64.0, 600.0) * 0.6;
    while state.accum >= 1.0 {
        state.accum -= 1.0;
        let a = crate::vfx::routing::next_roll(&mut state.rng) * std::f32::consts::TAU;
        let r = crate::vfx::routing::next_roll(&mut state.rng).sqrt() * radius;
        let (x, z) = (viewer.x + a.cos() * r, viewer.z + a.sin() * r);
        let Some(y) = ceiling.ceiling_height_at(x, z) else {
            continue;
        };
        let pos = Vec3::new(x, y + 1.0, z);
        if state.ring.len() < MAX_RAIN_SPLASHES {
            let e = commands
                .spawn((
                    Name::new("RainSplash"),
                    RainSplash,
                    ParticleEffect::new(assets.rain_splash.clone()),
                    EffectSpawner::new(&SpawnerSettings::once(5.0.into())),
                    Transform::from_translation(pos),
                ))
                .id();
            state.ring.push(e);
            continue;
        }
        let slot = state.cursor % state.ring.len();
        state.cursor = state.cursor.wrapping_add(1);
        if let Ok((mut tf, mut spawner)) = splashes.get_mut(state.ring[slot]) {
            tf.translation = pos;
            spawner.reset();
        }
    }
}

/// Synchronizes [`MapFogSettings`] to world [`Camera3d`] entities when fog configuration changes,
/// leaving [`SkyPortalCamera`] and [`MultiviewCamera`] (including UI preview cameras) untouched.
pub fn sync_map_fog_to_cameras(
    mut commands: Commands,
    fog_settings: Res<MapFogSettings>,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    if !fog_settings.is_changed() {
        return;
    }
    for camera in &cameras {
        if let Some(ref fog) = fog_settings.fog {
            commands.entity(camera).insert(fog.clone());
        } else {
            commands.entity(camera).remove::<DistanceFog>();
        }
    }
}
