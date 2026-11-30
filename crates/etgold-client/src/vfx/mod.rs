//! GPU particle VFX, tactical smoke, dynamic combat lighting, persistent decals,
//! and ceiling-clipped weather/fog for the ETGold Bevy 0.20 client.
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`). Callers holding native id Tech 3 / W:ET **Z-up**
//! coordinates (`glam::Vec3`) can convert them with [`et_pos_to_bevy`] and
//! [`et_dir_to_bevy`].

/// Implements `bevy_hanabi`'s `Modifier` and `RenderModifier` boilerplate for `Copy`
/// render-only modifiers.
macro_rules! impl_hanabi_render_modifier {
    ($ty:ty, attributes: $attrs:expr, apply_render: |$self_ident:ident, $ctx:ident| $body:block) => {
        impl ::bevy_hanabi::Modifier for $ty {
            fn context(&self) -> ::bevy_hanabi::ModifierContext {
                ::bevy_hanabi::ModifierContext::Render
            }

            fn as_render(&self) -> Option<&dyn ::bevy_hanabi::RenderModifier> {
                Some(self)
            }

            fn as_render_mut(&mut self) -> Option<&mut dyn ::bevy_hanabi::RenderModifier> {
                Some(self)
            }

            fn into_boxed_render(
                self: Box<Self>,
            ) -> Option<Box<dyn ::bevy_hanabi::RenderModifier>> {
                Some(self)
            }

            fn attributes(&self) -> ::std::borrow::Cow<'_, [::bevy_hanabi::Attribute]> {
                ::std::borrow::Cow::Borrowed($attrs)
            }

            fn boxed_clone(&self) -> Box<dyn ::bevy_hanabi::Modifier> {
                Box::new(*self)
            }

            fn apply(
                &self,
                _module: &mut ::bevy_hanabi::Module,
                context: &mut ::bevy_hanabi::ShaderWriter,
            ) -> Result<(), ::bevy_hanabi::ExprError> {
                Err(::bevy_hanabi::ExprError::InvalidModifierContext(
                    ::bevy_hanabi::EvalContext::modifier_context(context),
                    ::bevy_hanabi::ModifierContext::Render,
                    "",
                ))
            }
        }

        impl ::bevy_hanabi::RenderModifier for $ty {
            fn apply_render(
                &self,
                _module: &mut ::bevy_hanabi::Module,
                $ctx: &mut ::bevy_hanabi::RenderContext,
            ) -> Result<(), ::bevy_hanabi::ExprError> {
                let $self_ident = self;
                $body
                Ok(())
            }

            fn boxed_render_clone(&self) -> Box<dyn ::bevy_hanabi::RenderModifier> {
                Box::new(*self)
            }

            fn as_modifier(&self) -> &dyn ::bevy_hanabi::Modifier {
                self
            }
        }
    };
}

pub mod decals;
pub mod effects;
pub mod entity_fx;
pub mod fragments;
pub mod gore;
pub mod lights;
pub mod mark_fragments;
pub mod particle_lighting;
pub mod particles;
pub mod routing;
pub mod smoke;
pub mod soft_particles;
pub mod sprites;
pub mod weather;

use std::sync::Arc;

use bevy::camera::visibility::VisibilitySystems;
use bevy::prelude::*;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy_hanabi::{EffectSystems, HanabiPlugin};

use crate::render::bsp_loader::LoadedMapAssets;
use crate::ui::CvarStore;

pub use decals::{
    DECAL_SURFACE_OFFSET, DEFAULT_DECAL_CAP, DecalAssets, DecalKind, DecalPool, DecalSlot,
    PooledDecal, SpawnDecalEvent, compute_decal_transform,
};
pub use gore::{GORE_CVARS, GoreSettings};
pub use lights::{
    ActiveCombatLight, AllocationOutcome, BURNING_TANK_DECAY_SEC, CombatLightKind, CombatLightPool,
    CombatLightRequest, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    ROCKET_DECAY_SEC, SpawnCombatLightEvent,
};
pub use particle_lighting::{
    LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP, compute_particle_light_tint,
    update_particle_lighting_system,
};
pub use particles::{
    BrassModel, EphemeralVfx, ExplosionKind, GibBloodTrail, GibChunk, ImpactSurface,
    MAX_GIB_CHUNKS, MAX_SHELL_CASINGS, MAX_TRACERS, PlayerGibChunk, ShellCasingPhysics, SmokeKind,
    SpawnVfxEvent, TracerBeam, VfxEffectPresets, VfxEntityRing, VfxQuality,
};
pub use smoke::{
    ActiveSmokePlume, BURNING_TANK_CORE_OPACITY, BURNING_TANK_DEFAULT_RADIUS,
    COVERT_SMOKE_CORE_OPACITY, COVERT_SMOKE_DEFAULT_RADIUS, COVERT_SMOKE_FADE_IN_SEC,
    COVERT_SMOKE_FADE_OUT_SEC, COVERT_SMOKE_RADIUS_RATIO, MAX_ACTIVE_SMOKE_PLUMES,
    SmokeFairnessSpec, smoke_fairness_spec,
};
pub use sprites::{VfxSpriteKind, VfxSpriteTextures};
pub use weather::{
    DEFAULT_SKY_CELL_SIZE, MapFogSettings, SkyCeilingMap, WeatherConfig, WeatherKind,
    detect_map_weather,
};

pub use crate::render::coords::et_to_bevy_pos as et_dir_to_bevy;
pub use crate::render::coords::et_to_bevy_pos as et_pos_to_bevy;

/// Resolves [`EffectiveVisualLab`] from [`CachedEffectiveVisualLab`] when present, falling back
/// to on-the-fly evaluation in minimal unit-test apps where the cache resource is not registered.
#[inline]
pub(crate) fn resolve_effective_visual_lab(
    cached: Option<&crate::render::visual_lab::CachedEffectiveVisualLab>,
    config: Option<&crate::render::visual_lab::VisualLabConfig>,
    settings: Option<&crate::render::presets::RenderSettings>,
    loaded_map: Option<&LoadedMapAssets>,
) -> crate::render::visual_lab::EffectiveVisualLab {
    if let (Some(cfg), Some(s), Some(m)) = (config, settings, loaded_map) {
        return crate::render::visual_lab::CachedEffectiveVisualLab::resolve(cached, cfg, s, m);
    }
    cached.map_or_else(
        || {
            let preset =
                settings.map_or(crate::render::presets::VisualPreset::EtGold, |s| s.preset);
            let map_name = loaded_map.and_then(|m| m.map_name.as_deref());
            config.map_or_else(Default::default, |cfg| cfg.effective(preset, map_name))
        },
        |c| c.0,
    )
}

/// Maximum per-frame delta time (seconds) accepted by visual VFX integrators and spawn
/// accumulators, preventing alt-tab / loading hitches from causing spawn storms or physics
/// tunneling.
pub const MAX_VISUAL_DT_SEC: f32 = 0.1;

/// Clamps a raw frame delta time (`dt_sec`) into `[0.0, MAX_VISUAL_DT_SEC]`, rejecting `NaN`,
/// infinite, and negative values so visual VFX integration stays bounded and
/// frame-rate-independent across 60–360+ Hz displays.
#[inline]
#[must_use]
pub fn clamp_visual_dt(dt_sec: f32) -> f32 {
    if dt_sec.is_finite() {
        dt_sec.clamp(0.0, MAX_VISUAL_DT_SEC)
    } else {
        0.0
    }
}

/// Sanitizes a raw frame delta time (`dt_sec`) for non-negative lifetime/expiration countdowns,
/// rejecting `NaN`, infinite, and negative values while allowing legitimate large elapsed skips
/// to retire already-expired transient effects.
#[inline]
#[must_use]
pub fn sanitize_nonneg_dt(dt_sec: f32) -> f32 {
    if dt_sec.is_finite() && dt_sec > 0.0 {
        dt_sec
    } else {
        0.0
    }
}

/// Frame-rate-independent exponential decay factor `exp(-rate_per_sec * dt)` using
/// [`clamp_visual_dt`].
#[inline]
#[must_use]
pub fn exp_decay_factor(rate_per_sec: f32, dt_sec: f32) -> f32 {
    let dt = clamp_visual_dt(dt_sec);
    if dt <= 0.0 || !rate_per_sec.is_finite() || rate_per_sec <= 0.0 {
        return 1.0;
    }
    (-rate_per_sec * dt).exp()
}

/// Advances a periodic VFX spawn accumulator by `dt_sec` (clamped via [`clamp_visual_dt`]) and
/// returns the integer number of spawns triggered this frame while preserving the exact
/// fractional remainder across frame rates.
pub fn advance_spawn_accumulator(
    accum: &mut f32,
    dt_sec: f32,
    interval_sec: f32,
    max_burst: u32,
) -> u32 {
    if !interval_sec.is_finite() || interval_sec <= 0.0 || max_burst == 0 {
        *accum = 0.0;
        return 0;
    }
    if !accum.is_finite() || *accum < 0.0 {
        *accum = 0.0;
    }
    let dt = clamp_visual_dt(dt_sec);
    let max_accum = interval_sec * (max_burst as f32 + 1.0);
    *accum = (*accum + dt).min(max_accum);
    let mut spawned = 0u32;
    while *accum >= interval_sec && spawned < max_burst {
        *accum -= interval_sec;
        spawned += 1;
    }
    spawned
}

/// Detects level teardown for transient VFX pools: a BSP swap/unload (map change) or a
/// connected -> disconnected session transition.
#[derive(Debug, Default, Clone, Copy)]
pub struct VfxResetWatch {
    last_bsp: Option<usize>,
    was_connected: bool,
}

impl VfxResetWatch {
    /// Returns `true` once per map change (previous BSP replaced or unloaded) or disconnect.
    /// The very first map load does not count as a reset.
    pub fn poll(&mut self, loaded_map: Option<&LoadedMapAssets>, connected: bool) -> bool {
        let bsp = loaded_map
            .and_then(|m| m.bsp.as_ref())
            .map(|b| Arc::as_ptr(b) as usize);
        let map_changed = self.last_bsp.is_some() && bsp != self.last_bsp;
        self.last_bsp = bsp;
        let disconnected = self.was_connected && !connected;
        self.was_connected = connected;
        map_changed || disconnected
    }
}

/// Granular particle quality budget driven by `r_particleQuality` (`0..=3`: Low, Medium, High,
/// Ultra). Keeps [`VfxQuality`] and [`CombatLightPool`] budgets synchronized with the cvar.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParticleQualityBudget {
    /// Active `r_particleQuality` tier (`0` = Low, `1` = Medium, `2` = High, `3` = Ultra).
    pub level: u8,
    /// Whether `r_particleQuality` explicitly drove the current tier (prevents clobbering
    /// standalone `VfxQuality`-only tests).
    pub cvar_driven: bool,
}

impl Default for ParticleQualityBudget {
    fn default() -> Self {
        Self {
            level: 3,
            cvar_driven: false,
        }
    }
}

impl ParticleQualityBudget {
    /// Constructs a budget from a raw `r_particleQuality` cvar integer (clamped to `0..=3`).
    #[must_use]
    pub const fn from_level(level: i32) -> Self {
        let clamped = if level <= 0 {
            0
        } else if level >= 3 {
            3
        } else {
            level as u8
        };
        Self {
            level: clamped,
            cvar_driven: true,
        }
    }

    /// Maps this tier to the engine's [`VfxQuality`] enum.
    #[must_use]
    pub const fn vfx_quality(self) -> VfxQuality {
        vfx_quality_from_particle_cvar(self.level as i32)
    }

    /// Dynamic combat point-light cap for this tier (`0 => 2`, `1 => 4`, `2 => 8`, `3 => 16`).
    #[must_use]
    pub const fn max_combat_lights(self) -> usize {
        match self.level {
            0 => 2,
            1 => 4,
            2 => 8,
            _ => 16,
        }
    }
}

/// Maps `r_particleQuality` (`0` = Low, `1` = Medium, `2` = High, `3` = Ultra) to [`VfxQuality`].
#[must_use]
pub const fn vfx_quality_from_particle_cvar(level: i32) -> VfxQuality {
    if level <= 0 {
        VfxQuality::Classic
    } else if level >= 3 {
        VfxQuality::Ultra
    } else {
        VfxQuality::Enhanced
    }
}

/// Synchronizes `r_particleQuality` (`0..=3`) into [`VfxQuality`], [`ParticleQualityBudget`],
/// and [`CombatLightPool`] without clobbering standalone preset changes.
pub fn sync_particle_quality_system(
    mut commands: Commands,
    cvars: Option<Res<CvarStore>>,
    mut quality: ResMut<VfxQuality>,
    mut budget: ResMut<ParticleQualityBudget>,
    mut pool: ResMut<CombatLightPool>,
    mut last_mc: Local<Option<u64>>,
    mut last_gen: Local<Option<u64>>,
) {
    if let Some(cvars) = cvars {
        let cvar_gen = cvars.0.generation();
        if *last_gen != Some(cvar_gen) {
            *last_gen = Some(cvar_gen);
            if let Some(cvar) = cvars.0.get("r_particleQuality") {
                let mc = cvar.modification_count();
                let should_apply = match *last_mc {
                    None => mc > 0 || cvar.value() != cvar.reset_value(),
                    Some(prev) => prev != mc,
                };
                *last_mc = Some(mc);
                if should_apply {
                    let level = cvar.as_i32().clamp(0, 3);
                    let next_budget = ParticleQualityBudget::from_level(level);
                    if *budget != next_budget {
                        *budget = next_budget;
                    }
                    let target_quality = next_budget.vfx_quality();
                    if *quality != target_quality {
                        *quality = target_quality;
                    }
                }
            }
        }
    }

    if budget.cvar_driven {
        let cap = budget.max_combat_lights();
        if pool.max_lights() != cap {
            for evicted in pool.set_budget(cap, Vec3::ZERO) {
                if let Some(entity) = evicted.entity {
                    commands.entity(entity).try_despawn();
                }
            }
            for extra in pool.drain_excess_free_entities() {
                commands.entity(extra).try_despawn();
            }
        }
    }
}

/// Monotonic generation counter incremented whenever a `bevy_hanabi`-bound [`Image`] is created
/// or updated in place (`sprites`, `weather`, `soft_particles`).
///
/// Extracted into `RenderApp` and observed before [`EffectSystems::PrepareBindGroups`].
/// Note: `bevy_hanabi 0.20` keeps `PropertyBindGroups` private (`pub(crate)` inside its non-public
/// `render` module), so external crates cannot clear it directly; pairing this generation tracker
/// with fixed-descriptor in-place `GpuImage` uploads (`render_queue.write_texture`, reusing the
/// existing `Texture` and `TextureView`) and deferred real-size depth allocation guarantees cached
/// `@group(2)` bind groups never reference a stale or destroyed `TextureView`.
#[derive(Resource, Default, Debug, Clone, Copy, PartialEq, Eq, ExtractResource)]
#[extract_app(RenderApp)]
pub struct HanabiTextureBindGeneration(pub u64);

impl HanabiTextureBindGeneration {
    /// Advances the texture bind generation counter by one.
    #[inline]
    pub fn bump(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

fn observe_hanabi_texture_bind_generation(
    generation: Option<Res<HanabiTextureBindGeneration>>,
    mut last_seen: Local<u64>,
) {
    let Some(generation) = generation else {
        return;
    };
    if generation.0 != *last_seen {
        *last_seen = generation.0;
        tracing::debug!(
            generation = generation.0,
            "hanabi-bound texture generation advanced before PrepareBindGroups"
        );
    }
}

/// Top-level Bevy plugin wiring all ETGold VFX subsystems:
/// - `bevy_hanabi` GPU particles & explosions ([`particles`])
/// - Gameplay-fair tactical smoke plumes ([`smoke`])
/// - Budgeted dynamic combat `PointLight` pool ([`lights`])
/// - Ring-buffered persistent BSP decals ([`decals`])
/// - Volumetric/distance map fog & ceiling-clipped rain/snow ([`weather`])
#[derive(Debug, Default, Clone, Copy)]
pub struct EtVfxPlugin;

impl Plugin for EtVfxPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<HanabiPlugin>() {
            app.add_plugins(HanabiPlugin);
        }
        app.add_plugins(soft_particles::SoftParticleDepthPlugin)
            .add_plugins(ExtractResourcePlugin::<HanabiTextureBindGeneration>::default());

        app.init_resource::<HanabiTextureBindGeneration>()
            .init_resource::<VfxQuality>()
            .init_resource::<ParticleQualityBudget>()
            .init_resource::<CombatLightPool>()
            .init_resource::<DecalPool>()
            .init_resource::<fragments::BrassModelCache>()
            .init_resource::<GoreSettings>()
            .init_resource::<WeatherConfig>()
            .init_resource::<SkyCeilingMap>()
            .init_resource::<MapFogSettings>()
            .init_resource::<weather::AtmosphereState>()
            .add_message::<SpawnVfxEvent>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<SpawnCombatLightEvent>()
            .add_systems(
                Startup,
                (
                    particles::init_vfx_presets,
                    decals::init_decal_assets,
                    weather::init_weather_assets,
                    gore::register_gore_cvars_system,
                    weather::register_weather_cvars_system,
                ),
            )
            .add_systems(
                Update,
                (
                    lights::sync_light_budget_from_quality,
                    sync_particle_quality_system
                        .after(lights::sync_light_budget_from_quality)
                        .before(particles::handle_spawn_vfx_events),
                    gore::sync_gore_settings_system.before(particles::handle_spawn_vfx_events),
                    sprites::sync_vfx_sprite_textures_system
                        .before(particles::handle_spawn_vfx_events),
                    particles::handle_spawn_vfx_events,
                    entity_fx::sync_entity_fx_system.before(lights::handle_combat_light_events),
                    particles::tick_tracers,
                    particles::tick_ephemeral_vfx,
                    fragments::tick_fragment_fade_system.after(particles::tick_ephemeral_vfx),
                    particles::tick_shell_casings,
                    particles::tick_underwater_bubbles_system,
                    smoke::tick_smoke_plumes,
                    lights::handle_combat_light_events,
                    lights::tick_combat_light_pool,
                    particle_lighting::update_particle_lighting_system
                        .after(particles::handle_spawn_vfx_events)
                        .after(entity_fx::sync_entity_fx_system)
                        .after(lights::handle_combat_light_events)
                        .after(lights::tick_combat_light_pool),
                ),
            )
            .add_systems(
                Update,
                (
                    decals::handle_spawn_decal_events
                        .after(gore::sync_gore_settings_system)
                        .after(particles::handle_spawn_vfx_events),
                    decals::expire_decals,
                    decals::fade_decals.after(decals::handle_spawn_decal_events),
                    weather::update_atmosphere_system.before(weather::tick_weather_particles),
                    weather::tick_weather_particles,
                    weather::spawn_rain_splashes_system.after(weather::update_atmosphere_system),
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    // Re-hides idle pooled decals right after the PVS pass re-shows their
                    // cluster, before visibility propagation.
                    decals::hide_inactive_decals
                        .after(crate::render::pvs_visibility_system)
                        .before(VisibilitySystems::VisibilityPropagate),
                    // Same-frame lock for local first-person muzzle flashes & flamethrower jets:
                    // `sync_viewmodel_system` updates `MuzzleAnchors::first_person` in `PostUpdate`,
                    // so syncing `LocalMuzzleFollow` right after it (before `TransformSystems::Propagate`)
                    // eliminates the 1-frame lateral strafe lag from `Update`.
                    particles::sync_local_muzzle_vfx_system
                        .after(crate::render::viewmodel::sync_viewmodel_system)
                        .before(TransformSystems::Propagate),
                    // Same frame as the underwater / map fog resolution.
                    weather::sync_map_fog_to_cameras
                        .after(crate::render::fog::sync_global_fog_system)
                        .before(crate::render::sky::update_sky_portal_camera_system),
                    // `cent->akimboFire` of this frame's shooters, before the VFX routing and
                    // the held / first-person weapons place their flashes and brass.
                    crate::render::weapons::record_fire_hands_system
                        .after(crate::bridge::net_loop::net_frame_system)
                        .before(crate::bridge::net_loop::route_cgame_output_system),
                    fragments::spawn_lost_hats_system
                        .after(crate::bridge::net_loop::net_frame_system)
                        .before(crate::bridge::world::sync_live_entities_system)
                        .before(fragments::attach_fragment_models_system),
                    fragments::spawn_player_gibs_system
                        .after(crate::bridge::net_loop::net_frame_system)
                        .before(crate::bridge::world::sync_live_entities_system)
                        .before(fragments::attach_fragment_models_system),
                    fragments::attach_fragment_models_system,
                ),
            );

        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app.add_systems(
                Render,
                observe_hanabi_texture_bind_generation
                    .in_set(RenderSystems::PrepareBindGroups)
                    .before(EffectSystems::PrepareBindGroups),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_particle_quality_updates_vfx_quality_and_light_budget() {
        let mut app = App::new();
        app.init_resource::<CvarStore>()
            .init_resource::<VfxQuality>()
            .init_resource::<ParticleQualityBudget>()
            .init_resource::<CombatLightPool>()
            .add_systems(
                Update,
                (
                    lights::sync_light_budget_from_quality,
                    sync_particle_quality_system.after(lights::sync_light_budget_from_quality),
                ),
            );

        for (level, expected_q, expected_lights) in [
            (0, VfxQuality::Classic, 2),
            (1, VfxQuality::Enhanced, 4),
            (2, VfxQuality::Enhanced, 8),
            (3, VfxQuality::Ultra, 16),
        ] {
            app.world_mut()
                .resource_mut::<CvarStore>()
                .0
                .set_i32("r_particleQuality", level)
                .unwrap();
            app.update();
            app.update();
            assert_eq!(
                *app.world().resource::<VfxQuality>(),
                expected_q,
                "level={level}"
            );
            assert_eq!(
                app.world().resource::<ParticleQualityBudget>().level,
                level as u8
            );
            assert_eq!(
                app.world().resource::<CombatLightPool>().max_lights(),
                expected_lights,
                "level={level}"
            );
        }
    }

    #[test]
    fn vfx_accumulators_decay_and_combat_lights_are_frame_rate_independent() {
        // Guard NaN, infinite, negative, and huge alt-tab dt spikes.
        assert_eq!(clamp_visual_dt(f32::NAN), 0.0);
        assert_eq!(clamp_visual_dt(f32::INFINITY), 0.0);
        assert_eq!(clamp_visual_dt(-0.25), 0.0);
        assert_eq!(clamp_visual_dt(2.5), MAX_VISUAL_DT_SEC);
        assert_eq!(sanitize_nonneg_dt(f32::NAN), 0.0);
        assert_eq!(sanitize_nonneg_dt(-1.0), 0.0);
        assert_eq!(exp_decay_factor(4.0, f32::NAN), 1.0);

        let sim = |fps: u32| -> (f32, u32, f32, f32) {
            let dt = 1.0 / (fps as f32);
            let mut energy = 1.0_f32;
            let mut accum = 0.0_f32;
            let mut total_spawns = 0u32;
            let mut light_pool = CombatLightPool::new(4);
            let _ = light_pool.try_allocate(
                CombatLightRequest {
                    pos: Vec3::ZERO,
                    color: Color::WHITE,
                    intensity: 100_000.0,
                    range: 250.0,
                    duration_sec: 1.5,
                    kind: CombatLightKind::Explosion,
                },
                Vec3::ZERO,
            );
            for _ in 0..fps {
                energy *= exp_decay_factor(3.5, dt);
                total_spawns += advance_spawn_accumulator(&mut accum, dt, 0.14, 4);
                let _ = light_pool.tick(dt);
            }
            let light_intensity = light_pool.active_lights()[0].current_intensity;
            (energy, total_spawns, accum, light_intensity)
        };

        let (e60, s60, r60, l60) = sim(60);
        let (e240, s240, r240, l240) = sim(240);
        let (e360, s360, r360, l360) = sim(360);

        // 1.0 / 0.14 = 7.142857 -> exactly 7 spawns at every refresh rate with identical remainder.
        assert_eq!(s60, 7);
        assert_eq!(s240, 7);
        assert_eq!(s360, 7);
        assert!((r60 - r240).abs() < 1e-4, "accum remainder {r60} vs {r240}");
        assert!((r60 - r360).abs() < 1e-4, "accum remainder {r60} vs {r360}");

        // Exponential damping and combat light decay converge identically across 60/240/360 FPS.
        let expected_energy = (-3.5_f32).exp();
        for e in [e60, e240, e360] {
            assert!(
                (e - expected_energy).abs() < 1e-5,
                "{e} vs {expected_energy}"
            );
        }
        assert!((l60 - l240).abs() < 1e-1, "light {l60} vs {l240}");
        assert!((l60 - l360).abs() < 1e-1, "light {l60} vs {l360}");

        // Huge hitch dt is clamped cleanly by `advance_spawn_accumulator` (never spawns hundreds).
        let mut hitch_accum = 0.0_f32;
        let burst = advance_spawn_accumulator(&mut hitch_accum, 10.0, 0.05, 4);
        assert_eq!(burst, 2, "0.1s clamped hitch / 0.05s interval = 2 spawns");
    }
}
