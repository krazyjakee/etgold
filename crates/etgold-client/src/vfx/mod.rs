//! GPU particle VFX, tactical smoke, dynamic combat lighting, persistent decals,
//! and ceiling-clipped weather/fog for the ETGold Bevy 0.20 client.
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`). Callers holding native id Tech 3 / W:ET **Z-up**
//! coordinates (`glam::Vec3`) can convert them with [`et_pos_to_bevy`] and
//! [`et_dir_to_bevy`].

pub mod decals;
pub mod gore;
pub mod lights;
pub mod particles;
pub mod smoke;
pub mod weather;

use bevy::prelude::*;
use bevy_hanabi::HanabiPlugin;

pub use decals::{
    DECAL_SURFACE_OFFSET, DEFAULT_DECAL_CAP, DecalAssets, DecalKind, DecalPool, DecalSlot,
    SpawnDecalEvent, compute_decal_transform,
};
pub use gore::{GORE_CVARS, GoreSettings};
pub use lights::{
    ActiveCombatLight, AllocationOutcome, BURNING_TANK_DECAY_SEC, CombatLightKind, CombatLightPool,
    CombatLightRequest, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    ROCKET_DECAY_SEC, SpawnCombatLightEvent,
};
pub use particles::{
    EphemeralVfx, ExplosionKind, ImpactSurface, ShellCasingPhysics, SmokeKind, SpawnVfxEvent,
    TracerBeam, VfxEffectPresets, VfxQuality,
};
pub use smoke::{
    ActiveSmokePlume, BURNING_TANK_CORE_OPACITY, BURNING_TANK_DEFAULT_RADIUS,
    COVERT_SMOKE_CORE_OPACITY, COVERT_SMOKE_DEFAULT_RADIUS, COVERT_SMOKE_FADE_IN_SEC,
    COVERT_SMOKE_FADE_OUT_SEC, COVERT_SMOKE_RADIUS_RATIO, SmokeFairnessSpec, smoke_fairness_spec,
};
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

        app.init_resource::<VfxQuality>()
            .init_resource::<CombatLightPool>()
            .init_resource::<DecalPool>()
            .init_resource::<GoreSettings>()
            .init_resource::<WeatherConfig>()
            .init_resource::<SkyCeilingMap>()
            .init_resource::<MapFogSettings>()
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
                ),
            )
            .add_systems(
                Update,
                (
                    lights::sync_light_budget_from_quality,
                    gore::sync_gore_settings_system.before(particles::handle_spawn_vfx_events),
                    particles::handle_spawn_vfx_events,
                    particles::tick_tracers,
                    particles::tick_ephemeral_vfx,
                    particles::tick_shell_casings,
                    smoke::tick_smoke_plumes,
                    lights::handle_combat_light_events,
                    lights::tick_combat_light_pool,
                    decals::handle_spawn_decal_events
                        .after(gore::sync_gore_settings_system)
                        .after(particles::handle_spawn_vfx_events),
                    decals::expire_decals,
                    weather::tick_weather_particles,
                    weather::sync_map_fog_to_cameras,
                ),
            );
    }
}
