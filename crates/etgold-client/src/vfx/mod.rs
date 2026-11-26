//! GPU particle VFX, tactical smoke, dynamic combat lighting, persistent decals,
//! and ceiling-clipped weather/fog for the ETGold Bevy 0.20 client.
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`). Callers holding native id Tech 3 / W:ET **Z-up**
//! coordinates (`glam::Vec3`) can convert them with [`et_pos_to_bevy`] and
//! [`et_dir_to_bevy`].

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
    BrassModel, EphemeralVfx, ExplosionKind, ImpactSurface, MAX_GIB_CHUNKS, MAX_SHELL_CASINGS,
    MAX_TRACERS, ShellCasingPhysics, SmokeKind, SpawnVfxEvent, TracerBeam, VfxEffectPresets,
    VfxEntityRing, VfxQuality,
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
    WeatherParticle, build_map_fog_settings, build_map_fog_settings_with_shaders,
    detect_map_weather,
};

/// Converts a native Wolfenstein: Enemy Territory **Z-up** position (`glam::Vec3`)
/// into Bevy's right-handed **Y-up** coordinate space (`(x, z, -y)`).
#[inline]
#[must_use]
pub fn et_pos_to_bevy(v: glam::Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// Converts a native Wolfenstein: Enemy Territory **Z-up** direction or normal
/// (`glam::Vec3`) into Bevy's right-handed **Y-up** coordinate space (`(x, z, -y)`).
#[inline]
#[must_use]
pub fn et_dir_to_bevy(v: glam::Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// Detects level teardown for transient VFX pools: a BSP swap/unload (map change) or a
/// connected -> disconnected session transition (#215).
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
            level: 2,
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

    /// Decorative particle emission density multiplier for this tier.
    #[must_use]
    pub const fn density_scale(self) -> f32 {
        match self.level {
            0 => 0.45,
            1 => 0.75,
            2 => 1.0,
            _ => 1.5,
        }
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
                    // cluster, before visibility propagation (#214 / #215).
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
                        .after(crate::bridge::net_loop::net_frame_system),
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
}
