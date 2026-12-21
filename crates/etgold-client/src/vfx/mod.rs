//! GPU particle VFX, tactical smoke, dynamic combat lighting, persistent decals,
//! and ceiling-clipped weather/fog for the ETGold Bevy 0.20 client.
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`). Callers holding native id Tech 3 / W:ET **Z-up**
//! coordinates (`glam::Vec3`) convert them with [`et_to_bevy_pos`].

pub mod arty_flight;
pub mod decals;
pub mod effects;
pub mod entity_fx;
pub mod explosions;
pub mod fragments;
pub mod gore;
pub mod lights;
pub mod mark_fragments;
pub mod modfx;
pub mod particle_lighting;
pub mod particles;
pub mod pyro_smoke;
pub mod routing;
pub mod smoke;
pub mod soft_particles;
pub mod sorted_smoke;
pub mod sprites;
pub mod weather;

use std::sync::Arc;

use bevy::camera::visibility::VisibilitySystems;
use bevy::prelude::*;
use bevy::render::extract_resource::{ExtractResource, ExtractResourcePlugin};
use bevy::render::{Render, RenderApp, RenderSystems};
use bevy_hanabi::{EffectSpawner, EffectSystems, HanabiPlugin, ParticleEffect};

use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::ui::CvarStore;

pub use decals::{DecalKind, DecalPool, SpawnDecalEvent};
pub use gore::GoreSettings;
pub use lights::{AllocationOutcome, CombatLightKind, CombatLightPool, SpawnCombatLightEvent};
pub use particles::{ImpactSurface, SmokeKind, SpawnVfxEvent, VfxQuality};
pub use smoke::{ActiveSmokePlume, COVERT_SMOKE_CORE_OPACITY, COVERT_SMOKE_DEFAULT_RADIUS};
pub use weather::{
    DEFAULT_SKY_CELL_SIZE, MapFogSettings, SceneWeatherOverride, SkyCeilingMap, WeatherConfig,
    WeatherKind, detect_map_weather,
};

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

/// Detects level teardown for transient VFX pools: a BSP / EGW swap/unload (map change) or a
/// connected -> disconnected session transition.
#[derive(Debug, Default, Clone, Copy)]
pub struct VfxResetWatch {
    last_bsp: Option<usize>,
    last_egw: Option<usize>,
    was_connected: bool,
}

impl VfxResetWatch {
    /// Immutable check for whether [`Self::poll`] would update internal state (used to avoid
    /// mutably dereferencing pool resources on steady idle frames).
    #[must_use]
    pub fn state_changed(&self, loaded_map: Option<&LoadedMapAssets>, connected: bool) -> bool {
        let bsp = loaded_map
            .and_then(|m| m.bsp.as_ref())
            .map(|b| Arc::as_ptr(b) as usize);
        let egw = loaded_map
            .and_then(|m| m.egw.as_ref())
            .map(|e| Arc::as_ptr(e) as usize);
        bsp != self.last_bsp || egw != self.last_egw || connected != self.was_connected
    }

    /// Returns `true` once per map change (previous BSP/EGW replaced or unloaded) or disconnect.
    /// The very first map load does not count as a reset.
    pub fn poll(&mut self, loaded_map: Option<&LoadedMapAssets>, connected: bool) -> bool {
        let bsp = loaded_map
            .and_then(|m| m.bsp.as_ref())
            .map(|b| Arc::as_ptr(b) as usize);
        let egw = loaded_map
            .and_then(|m| m.egw.as_ref())
            .map(|e| Arc::as_ptr(e) as usize);
        let map_changed = (self.last_bsp.is_some() && bsp != self.last_bsp)
            || (self.last_egw.is_some() && egw != self.last_egw);
        self.last_bsp = bsp;
        self.last_egw = egw;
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
/// or updated in place (`sprites`, `weather`, `soft_particles`, `#352`).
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

/// `PostUpdate` (before [`EffectSystems::CompileEffects`] and [`EffectSystems::TickSpawners`]):
/// assigns deterministic `bevy_hanabi` [`ParticleEffect::prng_seed`] values derived from
/// [`PresentationClock`] whenever deterministic capture timing or `--seed` is active (#42).
///
/// On a [`PresentationClock::reset`] epoch boundary (between `--scene` shots/variants), existing
/// persistent emitters are re-seeded in spatially sorted order and their [`EffectSpawner`]s are
/// reset so every shot starts from identical PRNG and spawner state. Normal unseeded gameplay
/// early-returns with zero mutations.
#[allow(clippy::type_complexity)]
pub fn seed_deterministic_hanabi_effects_system(
    clock: Option<ResMut<PresentationClock>>,
    mut effects: Query<(
        Entity,
        &mut ParticleEffect,
        Option<&mut EffectSpawner>,
        Option<&Transform>,
    )>,
    mut last_epoch: Local<Option<u64>>,
) {
    let Some(mut clock) = clock else {
        return;
    };
    if clock.effective_seed().is_none() {
        return;
    }

    let epoch = clock.epoch();
    if *last_epoch != Some(epoch) {
        *last_epoch = Some(epoch);
        // Sort by quantized world position so seed assignment order is independent of Bevy entity
        // allocation order across runs.
        let mut ordered: Vec<([i32; 3], Entity)> = effects
            .iter()
            .map(|(entity, _, _, tf)| {
                let p = tf.map_or(Vec3::ZERO, |t| t.translation);
                let q = |v: f32| {
                    if v.is_finite() {
                        (v * 4.0).round() as i32
                    } else {
                        0
                    }
                };
                ([q(p.x), q(p.y), q(p.z)], entity)
            })
            .collect();
        ordered.sort();

        for (ordinal, (qpos, entity)) in ordered.into_iter().enumerate() {
            if let Ok((_, mut pe, spawner, _)) = effects.get_mut(entity) {
                let pos_hash = ((qpos[0] as u64).wrapping_mul(0x9E37_79B9))
                    ^ ((qpos[1] as u64).wrapping_mul(0x85EB_CA6B))
                    ^ ((qpos[2] as u64).wrapping_mul(0xC2B2_AE35))
                    ^ (ordinal as u64);
                pe.prng_seed = clock.derive_seed_u32("hanabi_effect", pos_hash);
                if let Some(mut spawner) = spawner {
                    spawner.reset();
                }
            }
        }
        return;
    }

    for (_, mut pe, _, _) in &mut effects {
        if pe.is_added() && pe.prng_seed.is_none() {
            pe.prng_seed = clock.next_effect_seed("hanabi_spawn");
        }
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
        sorted_smoke::register_sorted_smoke_shader(app);
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<MaterialPlugin<sorted_smoke::SortedSmokeMaterial>>()
        {
            app.add_plugins(MaterialPlugin::<sorted_smoke::SortedSmokeMaterial>::default());
        }
        app.add_plugins(soft_particles::SoftParticleDepthPlugin)
            .add_plugins(ExtractResourcePlugin::<HanabiTextureBindGeneration>::default());

        app.init_resource::<HanabiTextureBindGeneration>()
            .init_resource::<sorted_smoke::SortedSmokePool>()
            .init_resource::<sorted_smoke::SortedSmokeRenderer>()
            .init_resource::<particles::UnderwaterBubblePool>()
            .init_resource::<VfxQuality>()
            .init_resource::<ParticleQualityBudget>()
            .init_resource::<CombatLightPool>()
            .init_resource::<DecalPool>()
            .init_resource::<fragments::BrassModelCache>()
            .init_resource::<fragments::GibModelCache>()
            .init_resource::<fragments::LostHatRing>()
            .init_resource::<GoreSettings>()
            .init_resource::<WeatherConfig>()
            .init_resource::<SkyCeilingMap>()
            .init_resource::<arty_flight::ArtyFlights>()
            .init_resource::<MapFogSettings>()
            .init_resource::<weather::AtmosphereState>()
            .init_resource::<weather::SceneWeatherOverride>()
            .init_resource::<modfx::ModFx>()
            .add_message::<SpawnVfxEvent>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<SpawnCombatLightEvent>()
            .add_systems(
                Startup,
                (
                    particles::init_vfx_presets,
                    sorted_smoke::init_sorted_smoke_renderer_system
                        .after(particles::init_vfx_presets),
                    decals::init_decal_assets,
                    weather::init_weather_assets,
                    gore::register_gore_cvars_system,
                    weather::register_weather_cvars_system,
                    modfx::register_mod_fx_cvars_system,
                ),
            )
            .add_systems(
                Update,
                (
                    lights::sync_light_budget_from_quality,
                    sync_particle_quality_system
                        .after(lights::sync_light_budget_from_quality)
                        .before(particles::handle_spawn_vfx_events)
                        .run_if(
                            resource_exists_and_changed::<crate::render::RenderSettings>
                                .or_eager(resource_exists_and_changed::<CvarStore>)
                                .or_eager(resource_changed::<VfxQuality>)
                                .or_eager(resource_changed::<ParticleQualityBudget>),
                        ),
                    gore::sync_gore_settings_system.before(particles::handle_spawn_vfx_events),
                    sprites::sync_vfx_sprite_textures_system
                        .before(particles::handle_spawn_vfx_events),
                    particles::handle_spawn_vfx_events,
                    entity_fx::sync_entity_fx_system
                        .before(lights::handle_combat_light_events)
                        .before(smoke::tick_smoke_plumes),
                    arty_flight::update_arty_flights_system
                        .before(entity_fx::sync_entity_fx_system),
                    // Tick existing tracers before spawning/re-arming new ones so pooled tracers
                    // render their first frame starting at the muzzle instead of advancing
                    // `cg_tracerSpeed * dt` downrange before ever being drawn.
                    particles::tick_tracers.before(particles::handle_spawn_vfx_events),
                    particles::tick_ephemeral_vfx,
                    fragments::tick_fragment_fade_system.after(particles::tick_ephemeral_vfx),
                    particles::tick_shell_casings,
                    particles::tick_underwater_bubbles_system,
                    particles::follow_player_vfx_system.after(particles::handle_spawn_vfx_events),
                    smoke::tick_smoke_plumes,
                    lights::handle_combat_light_events,
                    lights::tick_combat_light_pool,
                    particle_lighting::update_particle_lighting_system
                        .after(particles::handle_spawn_vfx_events)
                        .after(entity_fx::sync_entity_fx_system)
                        .after(lights::handle_combat_light_events)
                        .after(lights::tick_combat_light_pool),
                    sorted_smoke::simulate_sorted_smoke_system
                        .after(particles::handle_spawn_vfx_events)
                        .after(entity_fx::sync_entity_fx_system)
                        .after(smoke::tick_smoke_plumes)
                        .after(particle_lighting::update_particle_lighting_system),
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
                    // Server `.etgfx` content (#31-#33): bindings fire (and open their
                    // `suppress` windows) before the stock VFX / decal handlers run.
                    modfx::reload_mod_fx_system,
                    modfx::spawn_mod_fx_system
                        .after(modfx::reload_mod_fx_system)
                        .before(particles::handle_spawn_vfx_events)
                        .before(decals::handle_spawn_decal_events),
                    weather::update_atmosphere_system
                        .after(modfx::reload_mod_fx_system)
                        .before(weather::tick_weather_particles),
                    weather::tick_weather_particles,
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
                    // `sync_viewmodel_system` updates `MuzzleAnchors::first_person` in
                    // `PostUpdate`; syncing `LocalMuzzleFollow` right after it (before
                    // propagation) removes the 1-frame strafe lag of first-person flashes / jets.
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
                        .after(crate::bridge::net_loop::LiveFrameSet::Produce)
                        .before(crate::bridge::net_loop::route_cgame_output_system),
                    fragments::spawn_lost_hats_system
                        .after(crate::bridge::net_loop::LiveFrameSet::Produce)
                        .before(crate::bridge::world::sync_live_entities_system)
                        .before(fragments::attach_fragment_models_system),
                    fragments::spawn_player_gibs_system
                        .after(crate::bridge::net_loop::LiveFrameSet::Produce)
                        .before(crate::bridge::world::sync_live_entities_system)
                        .before(fragments::attach_fragment_models_system),
                    fragments::attach_fragment_models_system,
                    seed_deterministic_hanabi_effects_system
                        .after(soft_particles::attach_soft_depth_to_new_effects_system)
                        .before(EffectSystems::CompileEffects)
                        .before(EffectSystems::TickSpawners),
                    sorted_smoke::build_sorted_smoke_meshes_system
                        .after(TransformSystems::Propagate)
                        .after(soft_particles::sync_soft_particle_depth_system),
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

        let sim = |fps: u32| -> (u32, f32, f32) {
            let dt = 1.0 / (fps as f32);
            let mut accum = 0.0_f32;
            let mut total_spawns = 0u32;
            let mut light_pool = CombatLightPool::new(4);
            let _ = light_pool.try_allocate(
                SpawnCombatLightEvent {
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
                total_spawns += advance_spawn_accumulator(&mut accum, dt, 0.14, 4);
                let _ = light_pool.tick(dt);
            }
            let light_intensity = light_pool.active_lights()[0].current_intensity;
            (total_spawns, accum, light_intensity)
        };

        let (s60, r60, l60) = sim(60);
        let (s240, r240, l240) = sim(240);
        let (s360, r360, l360) = sim(360);

        // 1.0 / 0.14 = 7.142857 -> exactly 7 spawns at every refresh rate with identical remainder.
        assert_eq!(s60, 7);
        assert_eq!(s240, 7);
        assert_eq!(s360, 7);
        assert!((r60 - r240).abs() < 1e-4, "accum remainder {r60} vs {r240}");
        assert!((r60 - r360).abs() < 1e-4, "accum remainder {r60} vs {r360}");

        // Combat light decay converges identically across 60/240/360 FPS.
        assert!((l60 - l240).abs() < 1e-1, "light {l60} vs {l240}");
        assert!((l60 - l360).abs() < 1e-1, "light {l60} vs {l360}");

        // Huge hitch dt is clamped cleanly by `advance_spawn_accumulator` (never spawns hundreds).
        let mut hitch_accum = 0.0_f32;
        let burst = advance_spawn_accumulator(&mut hitch_accum, 10.0, 0.05, 4);
        assert_eq!(burst, 2, "0.1s clamped hitch / 0.05s interval = 2 spawns");
    }

    #[test]
    fn deterministic_hanabi_seeding_is_reproducible_and_resets_on_epoch() {
        let mut app = App::new();
        app.insert_resource(PresentationClock::frozen(12_000, Some(7)))
            .add_systems(PostUpdate, seed_deterministic_hanabi_effects_system);

        let e1 = app
            .world_mut()
            .spawn((
                ParticleEffect::new(Handle::default()),
                EffectSpawner::new(&bevy_hanabi::SpawnerSettings::rate(10.0.into())),
                Transform::from_xyz(10.0, 20.0, 30.0),
            ))
            .id();
        let e2 = app
            .world_mut()
            .spawn((
                ParticleEffect::new(Handle::default()),
                EffectSpawner::new(&bevy_hanabi::SpawnerSettings::rate(10.0.into())),
                Transform::from_xyz(-5.0, 0.0, 12.0),
            ))
            .id();

        app.update();
        let s1_a = app.world().get::<ParticleEffect>(e1).unwrap().prng_seed;
        let s2_a = app.world().get::<ParticleEffect>(e2).unwrap().prng_seed;
        assert!(s1_a.is_some());
        assert!(s2_a.is_some());
        assert_ne!(s1_a, s2_a);

        // Resetting the presentation clock epoch re-seeds identically.
        app.world_mut().resource_mut::<PresentationClock>().reset();
        app.update();
        let s1_b = app.world().get::<ParticleEffect>(e1).unwrap().prng_seed;
        let s2_b = app.world().get::<ParticleEffect>(e2).unwrap().prng_seed;
        assert_eq!(s1_a, s1_b);
        assert_eq!(s2_a, s2_b);

        // Unseeded live mode leaves `prng_seed` untouched (`None`).
        let mut live_app = App::new();
        live_app
            .insert_resource(PresentationClock::live())
            .add_systems(PostUpdate, seed_deterministic_hanabi_effects_system);
        let live_e = live_app
            .world_mut()
            .spawn(ParticleEffect::new(Handle::default()))
            .id();
        live_app.update();
        assert_eq!(
            live_app
                .world()
                .get::<ParticleEffect>(live_e)
                .unwrap()
                .prng_seed,
            None
        );
    }
}
