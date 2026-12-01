//! Worldspawn `"atmosphere"` parsing (`CG_EffectParse`) and the gust cycle driving
//! [`WeatherConfig`] (`CG_EffectGust` / `CG_EffectGustCurrent`).

use bevy::prelude::*;
use etgold_bsp::BspMap;

use super::{WeatherConfig, WeatherKind};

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
    pub(super) map_key: usize,
    /// [`crate::vfx::modfx::ModFx::generation`] the params were resolved against (#33).
    pub(super) mod_generation: u64,
    pub(super) base_end: f64,
    pub(super) gust_start: f64,
    pub(super) gust_end: f64,
    pub(super) base_start: f64,
    pub(super) rng: u32,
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
            ATMOSPHERIC_EFFECTS_CVAR,
            "1",
            etgold_cvar::CvarFlags::ARCHIVE,
        );
    }
}

/// Explicit scene-level weather override (`[weather]` in `--scene` files, #43).
///
/// When [`Self::override_weather`] is `Some((kind, intensity))`, [`update_atmosphere_system`]
/// forces [`WeatherConfig`] to the requested precipitation kind and intensity multiplier
/// (`0.0..=2.0`), overriding both BSP worldspawn `atmosphere` and `.etgfx` atmosphere blocks.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Default)]
pub struct SceneWeatherOverride {
    /// Active `(kind, intensity)` override, or `None` to use the map's normal atmosphere.
    pub override_weather: Option<(WeatherKind, f32)>,
}

/// `Update`: parses the loaded map's atmosphere (or a server pk3's `.etgfx` `atmosphere`
/// override, #33), runs the gust cycle, and drives [`WeatherConfig`] density / wind and
/// `cg_atmosphericEffects`.
#[allow(clippy::too_many_arguments)]
pub fn update_atmosphere_system(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    loaded_map: Option<Res<crate::render::bsp_loader::LoadedMapAssets>>,
    cvars: Option<Res<crate::ui::CvarStore>>,
    modfx: Option<Res<crate::vfx::modfx::ModFx>>,
    scene_override: Option<Res<SceneWeatherOverride>>,
    mut state: ResMut<AtmosphereState>,
    mut config: ResMut<WeatherConfig>,
    (mut last_clock_epoch, mut last_override): (Local<u64>, Local<Option<(WeatherKind, f32)>>),
) {
    let now =
        crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    let current_override = scene_override.as_deref().and_then(|o| o.override_weather);
    let override_changed = *last_override != current_override;
    *last_override = current_override;
    if let Some((kind, raw_intensity)) = current_override {
        let intensity = if kind == WeatherKind::None {
            0.0
        } else if raw_intensity.is_finite() {
            raw_intensity.clamp(0.0, 2.0)
        } else {
            1.0
        };
        if config.kind != kind {
            config.kind = kind;
        }
        if (config.intensity - intensity).abs() > 1e-3
            || (config.drop_weight - 1.0).abs() > 1e-3
            || config.wind.length_squared() > 1e-4
        {
            config.intensity = intensity;
            config.drop_weight = 1.0;
            config.wind = Vec3::ZERO;
        }
        return;
    }
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_ref());
    let key = bsp.map_or(0, |b| std::sync::Arc::as_ptr(b) as usize);
    let mod_generation = modfx
        .as_deref()
        .map_or(0, crate::vfx::modfx::ModFx::generation);
    let map_name = loaded_map
        .as_deref()
        .and_then(|m| m.map_name.as_deref())
        .unwrap_or_default();
    if key != state.map_key
        || mod_generation != state.mod_generation
        || epoch_reset
        || override_changed
    {
        let new_map = key != state.map_key;
        state.map_key = key;
        state.mod_generation = mod_generation;
        let own = bsp.and_then(|b| map_atmosphere(b));
        let override_params = modfx
            .as_deref()
            .filter(|_| bsp.is_some())
            .and_then(|m| m.atmosphere_for_map(map_name, own.is_some()))
            .and_then(|def| {
                let parsed = AtmosphereParams::parse(&def.effect);
                if parsed.is_none() {
                    tracing::warn!(source = %def.source, "unusable .etgfx atmosphere effect");
                }
                parsed
            });
        state.params = override_params.or(own);
        // `WeatherConfig::kind` comes from the BSP at map load; an override (or its removal)
        // swaps it here.
        let kind = state.params.map_or(WeatherKind::None, |p| p.kind);
        if bsp.is_some() && config.kind != kind {
            config.kind = kind;
        }
        if new_map || epoch_reset {
            let map_hash = crate::render::clock::fnv1a_64(map_name.as_bytes());
            state.rng = clock
                .as_deref()
                .and_then(|c| c.derive_seed_u32("atmosphere", map_hash))
                .map_or((key as u32) | 1, |s| s | 1);
        }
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
