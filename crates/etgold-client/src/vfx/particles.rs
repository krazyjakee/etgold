//! GPU particle presets (`bevy_hanabi 0.20.0`), VFX quality settings, and combat event spawning.

use std::collections::HashMap;

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy_hanabi::EffectAsset;
use serde::{Deserialize, Serialize};

use crate::vfx::decals::DecalKind;
use crate::vfx::effects::EffectLibrary;
use crate::vfx::sprites::VfxSpriteTextures;

mod gib_meshes;
mod gibs;
mod pools;
mod presets;
mod spawn;
#[cfg(test)]
mod tests;
mod tick;
mod water;

pub use pools::{
    MAX_GIB_BLOOD_TRAILS, MAX_GIB_CHUNKS, MAX_SHELL_CASINGS, MAX_TRACERS, TransientVfxRings,
    VfxEntityRing, VfxSpawnState,
};
pub use presets::init_vfx_presets;
pub use spawn::handle_spawn_vfx_events;
pub use tick::{
    sync_local_muzzle_vfx_system, tick_ephemeral_vfx, tick_shell_casings, tick_tracers,
    tick_underwater_bubbles_system,
};
pub use water::{FollowPlayerVfx, follow_player_vfx_system};

/// Global VFX fidelity tier controlling particle density, soft-fade blending,
/// combat dynamic-light budgets, and weather density.
///
/// Crucially, tactical smoke ([`SmokeKind::CovertSmoke`]) maintains identical
/// occlusion radius and core opacity across all tiers so lower settings never
/// grant a competitive visibility advantage.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VfxQuality {
    /// High-density GPU particles, soft edge fades, up to 16 combat lights (ET Gold default).
    #[default]
    Ultra,
    /// Medium/high modernized particles with soft fades and up to 8 dynamic lights.
    Enhanced,
    /// Authentic lightweight preset with lower particle density, hard-edge billboards,
    /// and up to 2 dynamic combat lights.
    Classic,
}

impl VfxQuality {
    /// Multiplier applied to non-gameplay-critical decorative particle emission counts.
    #[must_use]
    pub const fn particle_density_scale(self) -> f32 {
        match self {
            Self::Ultra => 1.5,
            Self::Enhanced => 1.0,
            Self::Classic => 0.45,
        }
    }

    /// Whether soft-faded particle rendering is enabled (disabled in [`Self::Classic`]).
    #[must_use]
    pub const fn soft_particles_enabled(self) -> bool {
        match self {
            Self::Ultra | Self::Enhanced => true,
            Self::Classic => false,
        }
    }

    /// Maximum concurrent dynamic combat [`PointLight`]s permitted by this preset.
    #[must_use]
    pub const fn max_combat_lights(self) -> usize {
        match self {
            Self::Ultra => 16,
            Self::Enhanced => 8,
            Self::Classic => 2,
        }
    }

    /// Budget of active ceiling-clipped rain/snow particles spawned around the viewer (snow
    /// keeps `SNOW_FLAKES_PER_BUDGET` fine flakes airborne per unit).
    #[must_use]
    pub const fn weather_particle_budget(self) -> usize {
        match self {
            Self::Ultra => 2400,
            Self::Enhanced => 1400,
            Self::Classic => 400,
        }
    }
}

/// Explosive ordnance categories with distinct blast anatomy, lighting, and debris profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExplosionKind {
    /// Small airstrike smoke-marker canister pop (`WP_SMOKE_MARKER` non-large event).
    SmokeMarkerPop,
    /// High-velocity impact rifle grenade (`WP_GPG40`, `WP_M7`, `EV_MISSILE_MISS_SMALL`).
    RifleGrenade,
    /// Hand grenade (`WP_GRENADE_LAUNCHER` stick / `WP_GRENADE_PINEAPPLE` frag).
    Grenade,
    /// Buried anti-personnel / anti-vehicle landmine (`WP_LANDMINE`).
    Landmine,
    /// Anti-armor rocket / shaped charge (`WP_PANZERFAUST`, `WP_BAZOOKA`, tank shells).
    Panzerfaust,
    /// Demolition satchel breach charge (`WP_SATCHEL`).
    Satchel,
    /// Heavy objective demolition dynamite (`WP_DYNAMITE`).
    Dynamite,
    /// Secondary vehicle hull / ammo-rack cook-off detonation.
    VehicleCookoff,
    /// Steep-trajectory mortar shell (`WP_MORTAR*`, `WP_MAPMORTAR`).
    Mortar,
    /// Field Ops heavy artillery barrage shell (`WP_ARTY`).
    Artillery,
    /// Field Ops aerial carpet-bomb detonation (`WP_AIRSTRIKE`, `EV_MISSILE_MISS_LARGE`).
    Airstrike,
}

impl ExplosionKind {
    /// Every ordnance kind, smallest blast first.
    pub const ALL: [Self; 11] = [
        Self::SmokeMarkerPop,
        Self::RifleGrenade,
        Self::Grenade,
        Self::Landmine,
        Self::Panzerfaust,
        Self::Satchel,
        Self::Dynamite,
        Self::VehicleCookoff,
        Self::Mortar,
        Self::Artillery,
        Self::Airstrike,
    ];

    /// Visual blast scale relative to a standard hand grenade.
    #[must_use]
    pub const fn scale_factor(self) -> f32 {
        match self {
            Self::SmokeMarkerPop => 0.70,
            Self::RifleGrenade => 0.85,
            Self::Grenade => 1.0,
            Self::Landmine => 1.1,
            Self::Panzerfaust => 1.25,
            Self::Satchel => 1.5,
            Self::Dynamite => 1.75,
            Self::VehicleCookoff => 1.85,
            Self::Mortar => 1.9,
            Self::Artillery => 2.05,
            Self::Airstrike => 2.25,
        }
    }

    /// Ordnance whose cgame blast multiplier (`CGameVfxEvent::scale`) is closest to `scale`.
    /// The cgame emits [`Self::scale_factor`] per `es->weapon`; unknown multipliers snap to the
    /// nearest ordnance (ties go to the smaller blast).
    #[must_use]
    pub fn from_cgame_scale(scale: f32) -> Self {
        let mut best = Self::SmokeMarkerPop;
        for kind in Self::ALL {
            if (kind.scale_factor() - scale).abs() < (best.scale_factor() - scale).abs() - 1e-4 {
                best = kind;
            }
        }
        best
    }

    /// Heavy ordnance that throws up a shockwave, a dirt geyser and a lingering smoke column
    /// (`CG_MissileHitWall` `VERYBIGEXPLOSION` / dynamite / mortar / artillery / airstrike /
    /// satchel / vehicle cook-off).
    #[must_use]
    pub const fn is_major(self) -> bool {
        !matches!(
            self,
            Self::SmokeMarkerPop | Self::RifleGrenade | Self::Grenade | Self::Landmine
        )
    }

    /// Peak dynamic combat light luminous power in lumens.
    #[must_use]
    pub const fn light_intensity(self) -> f32 {
        match self {
            Self::SmokeMarkerPop => 65_000.0,
            Self::RifleGrenade => 115_000.0,
            Self::Grenade => 150_000.0,
            Self::Landmine => 170_000.0,
            Self::Panzerfaust => 230_000.0,
            Self::Satchel => 310_000.0,
            Self::Dynamite => 380_000.0,
            Self::VehicleCookoff => 400_000.0,
            Self::Mortar => 360_000.0,
            Self::Artillery => 440_000.0,
            Self::Airstrike => 520_000.0,
        }
    }

    /// Dynamic combat light cutoff range in world units.
    #[must_use]
    pub const fn light_range(self) -> f32 {
        match self {
            Self::SmokeMarkerPop => 180.0,
            Self::RifleGrenade => 240.0,
            Self::Grenade => 280.0,
            Self::Landmine => 300.0,
            Self::Panzerfaust => 360.0,
            Self::Satchel => 440.0,
            Self::Dynamite => 520.0,
            Self::VehicleCookoff => 540.0,
            Self::Mortar => 500.0,
            Self::Artillery => 580.0,
            Self::Airstrike => 640.0,
        }
    }

    /// Dynamic combat light tint (hot incandescent flash, not muddy orange).
    #[must_use]
    pub const fn light_color(self) -> Color {
        match self {
            Self::SmokeMarkerPop | Self::RifleGrenade | Self::Grenade | Self::Landmine => {
                Color::srgb(1.0, 0.76, 0.42)
            }
            Self::Panzerfaust | Self::Satchel => Color::srgb(1.0, 0.82, 0.50),
            Self::Dynamite | Self::VehicleCookoff => Color::srgb(1.0, 0.72, 0.34),
            Self::Mortar | Self::Artillery | Self::Airstrike => Color::srgb(1.0, 0.68, 0.30),
        }
    }

    /// Dynamic combat light decay duration in seconds.
    #[must_use]
    pub const fn light_duration_sec(self) -> f32 {
        match self {
            Self::SmokeMarkerPop | Self::RifleGrenade => 0.22,
            Self::Grenade | Self::Landmine => 0.28,
            Self::Panzerfaust => 0.32,
            Self::Satchel => 0.38,
            Self::Mortar => 0.42,
            Self::Dynamite | Self::Artillery => 0.48,
            Self::VehicleCookoff | Self::Airstrike => 0.55,
        }
    }
}

/// Physical surface material struck by bullets or shrapnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImpactSurface {
    Metal,
    Wood,
    Stone,
    Snow,
    Flesh,
    /// `SURF_GLASS`.
    Glass,
    /// `SURF_GRASS` / `SURF_GRAVEL` (dirt clods).
    Dirt,
    /// `SURF_CARPET` (fabric dust).
    Carpet,
}

impl ImpactSurface {
    /// Associated persistent decal kind (`cg_weapons[].impactMark[soundSurface]`).
    #[must_use]
    pub const fn decal_kind(self) -> DecalKind {
        match self {
            Self::Flesh => DecalKind::Blood,
            Self::Metal => DecalKind::BulletHoleMetal,
            Self::Wood => DecalKind::BulletHoleWood,
            Self::Glass => DecalKind::BulletHoleGlass,
            Self::Stone | Self::Snow | Self::Dirt | Self::Carpet => DecalKind::BulletHole,
        }
    }
}

/// Scales a decorative combat burst count by [`VfxQuality::particle_density_scale`], clamped to
/// `[1.0, max_capacity]`.
#[must_use]
pub fn scaled_burst_count(base_count: f32, quality: VfxQuality, max_capacity: u32) -> f32 {
    (base_count * quality.particle_density_scale())
        .round()
        .clamp(1.0, max_capacity.max(1) as f32)
}

/// Quantizes a tracer [`Color`] into an 8-bit linear RGBA cache key.
#[must_use]
pub fn quantize_tracer_color(color: Color) -> [u8; 4] {
    let linear = color.to_linear();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [
        q(linear.red),
        q(linear.green),
        q(linear.blue),
        q(linear.alpha),
    ]
}

/// Cache of emissive tracer [`StandardMaterial`] handles keyed by quantized color so combat
/// tracers reuse cached materials instead of allocating a fresh material per bullet.
#[derive(Debug, Default, Clone)]
pub struct TracerMaterialCache {
    entries: HashMap<[u8; 4], Handle<StandardMaterial>>,
}

impl TracerMaterialCache {
    /// Returns a cached emissive tracer material for `color`, creating it once on first use.
    pub fn get_or_insert(
        &mut self,
        color: Color,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        let key = quantize_tracer_color(color);
        self.entries
            .entry(key)
            .or_insert_with(|| {
                let linear = color.to_linear();
                materials.add(StandardMaterial {
                    base_color: color,
                    emissive: LinearRgba::new(
                        linear.red * 4.0,
                        linear.green * 4.0,
                        linear.blue * 4.0,
                        1.0,
                    ),
                    unlit: true,
                    alpha_mode: AlphaMode::Add,
                    ..default()
                })
            })
            .clone()
    }
}

/// Smoke plume archetype distinguishing gameplay-critical Covert Ops smoke from map/vehicle smoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SmokeKind {
    /// Covert Ops smoke grenade — strictly visibility-fair across all [`VfxQuality`] tiers.
    CovertSmoke,
    /// Persistent dark smoke rising from a damaged/destroyed tank or objective.
    BurningTank,
}

/// One pre-resolved gib chunk launched by `CG_GibPlayer` / `CG_LaunchGib` (Bevy Y-up space).
#[derive(Debug, Clone)]
pub struct PlayerGibChunk {
    /// `.md3` / `.mdc` model path from `<mesh>.gibs` (or stock `models/gibs/*`).
    pub model: String,
    /// Spawn position in Bevy Y-up coordinates (from posed skeletal `gibTags[]`).
    pub pos: Vec3,
    /// Initial orientation in Bevy Y-up coordinates (`AxisToAngles(axis, angles)`).
    pub rotation: Quat,
    /// Initial launch velocity in Bevy Y-up coordinates.
    pub velocity: Vec3,
    /// Initial tumbling angular velocity in Bevy local radians/second (`CG_LaunchGib`).
    pub angular_velocity: Vec3,
    /// Lifetime in seconds (`20 + crandom() * 5` = `15..=25` s).
    pub lifetime_sec: f32,
    /// Uniform model scale (`1.0` for the `CG_GibPlayer` chunks, smaller for shredded scraps).
    pub scale: f32,
    /// `true` for primary body-tag chunks (eligible for a capped [`GibBloodTrail`] / fire GPU
    /// emitter), `false` for shredded scraps.
    pub is_main_chunk: bool,
}

/// Buffered Bevy message requesting a transient or persistent combat VFX in Bevy Y-up space.
#[derive(Message, Debug, Clone)]
pub enum SpawnVfxEvent {
    Explosion {
        pos: Vec3,
        /// Impact surface normal in Bevy Y-up space (defaults to `+Y` for ground blasts).
        normal: Vec3,
        radius: f32,
        kind: ExplosionKind,
        /// Struck BSP surface material driving dirt/stone/snow/wood/metal ejecta tint.
        surface: ImpactSurface,
    },
    /// Underwater detonation: quenched flame flash, cavitation shockwave, dense rising bubble
    /// plume, frothy ocean foam cloud, 3D rising bubbles and refracted underwater light.
    /// `surface_y` is the Bevy Y height of the open water surface above `pos`, if any, clamping
    /// GPU bubble rise to the waterline.
    UnderwaterExplosion {
        pos: Vec3,
        radius: f32,
        kind: ExplosionKind,
        surface_y: Option<f32>,
    },
    MuzzleFlash {
        pos: Vec3,
        dir: Vec3,
        weapon_id: u16,
        /// When `true`, anchors the flash burst to the live first-person viewmodel `tag_flash`
        /// across its short lifetime so strafing never leaves the flash behind in mid-air.
        follow_local_muzzle: bool,
    },
    /// Standalone map mortar / cannon muzzle flash (`EV_MORTAREFX`, `density & 2`): visible
    /// bright additive blast flare + 320-unit white dlight (`cg_weapons.c:4629`).
    MortarFlash {
        pos: Vec3,
        normal: Vec3,
        scale: f32,
    },
    /// Subtle metallic tool / repair sparks for `WP_PLIERS` (emits no dynamic combat light).
    ToolSparks {
        pos: Vec3,
        normal: Vec3,
    },
    /// Subtle melee knife ground/wall impact (`melee.particle` / `CG_AddBulletParticles`):
    /// emits a tiny dust puff (plus a few delicate sparks on metal) with no explosion,
    /// no 3D debris chunks, and no dynamic combat light.
    MeleeImpact {
        pos: Vec3,
        normal: Vec3,
        surface: ImpactSurface,
    },
    ImpactSparks {
        pos: Vec3,
        normal: Vec3,
        surface: ImpactSurface,
    },
    BloodPuff {
        pos: Vec3,
        normal: Vec3,
        scale: f32,
    },
    /// Limb-junction blood cloud emitted during player gibbing (`CG_ParticleBloodCloud`).
    GibBloodCloud {
        pos: Vec3,
        normal: Vec3,
        scale: f32,
    },
    GibBurst {
        pos: Vec3,
        normal: Vec3,
        scale: f32,
    },
    /// Skeletal-tag player gib chunks launched by `CG_GibPlayer` (`EV_GIB_PLAYER`).
    PlayerGibs {
        chunks: Vec<PlayerGibChunk>,
        /// `CG_EntOnFire(cent)`: attach flaming-gib fire emitters while the body was burning.
        on_fire: bool,
    },
    FlamethrowerJet {
        pos: Vec3,
        dir: Vec3,
        /// When `true`, snaps the jet's spawn transform to the live first-person viewmodel
        /// `tag_flash` in `PostUpdate` so strafing never leaves the flame nozzle behind.
        follow_local_muzzle: bool,
    },
    /// An ejected casing (`LE_FRAGMENT` brass with `LEF_TUMBLE`).
    ShellCasing {
        pos: Vec3,
        vel: Vec3,
        model: BrassModel,
    },
    SmokePlume {
        pos: Vec3,
        radius: f32,
        duration_sec: f32,
        kind: SmokeKind,
    },
    Tracer {
        start: Vec3,
        end: Vec3,
        color: Color,
        /// When `Some(left_hand)`, this tracer belongs to the local first-person viewmodel
        /// (`left_hand = true` selects the akimbo `EV_FIRE_WEAPONB` hand) and snaps its
        /// initial spawn frame to the live `PostUpdate` `tag_flash` anchor before rendering.
        local_muzzle_hand: Option<bool>,
    },
    /// Non-occluding tinted smoke puff (`CG_SmokePuff`: overheat steam, dust, target smoke);
    /// `radius` is the puff size in world units, `drift` its initial velocity.
    SmokePuff {
        pos: Vec3,
        drift: Vec3,
        radius: f32,
        color: Color,
        duration_sec: f32,
    },
    /// Material-coloured rubble / shard / junk burst (`EV_RUBBLE`, `EV_DEBRIS`, `EV_SHARD`).
    Debris {
        pos: Vec3,
        normal: Vec3,
        color: Color,
        scale: f32,
    },
    /// Underwater bubble trail along a bullet / projectile path (`CG_BubbleTrail`).
    BubbleTrail {
        start: Vec3,
        end: Vec3,
    },
    /// A body breaking a water surface (`EV_WATER_TOUCH` / `_UNDER` on the way in,
    /// `EV_WATER_LEAVE` / `_CLEAR` on the way out): a crown of droplets leaning along the
    /// body's travel and a puff of mist, plus a rebound jet and entrained bubbles on hard
    /// entries. `pos` is the point on the surface, `vel` the body's velocity and `intensity`
    /// (about `0.25` wading .. `2.0` a long fall) how hard the surface was hit. `around_viewer`
    /// marks the first-person viewer's own splash, which leaves out the centre jet that would
    /// otherwise shoot up through the camera.
    WaterSplash {
        pos: Vec3,
        vel: Vec3,
        intensity: f32,
        exit: bool,
        around_viewer: bool,
    },
    /// Bullet or small projectile piercing a water surface: crisp vertical Worthington plume,
    /// directional droplet crown, fine spray mist and entrained entry bubbles.
    WaterBulletSplash {
        pos: Vec3,
        normal: Vec3,
        dir: Vec3,
        scale: f32,
    },
    /// Towering surface geyser, wide splash crown and spray mist erupting on the waterline above
    /// an underwater or near-water explosion.
    WaterBlastPlume {
        pos: Vec3,
        normal: Vec3,
        intensity: f32,
    },
    /// Water running off a body that just came out of the water, for `duration_sec` at `rate`
    /// drips per second. `follow` is the player entity the emitter rides (`offset` above its
    /// origin); without one it stays at `pos`.
    WaterDrips {
        pos: Vec3,
        vel: Vec3,
        follow: Option<i32>,
        offset: Vec3,
        duration_sec: f32,
        rate: f32,
    },
    /// Fine sea spray and mist kicked outward from a moving boat's bow cheeks or stern prop wash.
    BoatWakeSpray {
        pos: Vec3,
        vel: Vec3,
        outward: Vec3,
        intensity: f32,
    },
    /// A player picked up health (`health`) or ammo at `pos` (the player's origin). Stock ET
    /// draws nothing; server `.etgfx` bindings ([`crate::vfx::modfx`]) can hook it.
    ItemPickup {
        pos: Vec3,
        health: bool,
    },
}

/// Casing model of an ejected shell (`cgs.media.smallgunBrassModel` / `machinegunBrassModel` /
/// `panzerfaustBrassModel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrassModel {
    /// Pistols and SMGs.
    #[default]
    SmallGun,
    /// `WEAPON_TYPE_MG | WEAPON_TYPE_RIFLE` and mounted guns.
    MachineGun,
    /// The spent panzerfaust tube (`CG_PanzerFaustEjectBrass`).
    Panzerfaust,
}

impl BrassModel {
    /// All three brass casing variants.
    pub const ALL: [Self; 3] = [Self::SmallGun, Self::MachineGun, Self::Panzerfaust];

    /// Dense array index in `0..3`.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::SmallGun => 0,
            Self::MachineGun => 1,
            Self::Panzerfaust => 2,
        }
    }

    /// Model path (`.md3`, the stock assets ship `.mdc`).
    #[must_use]
    pub const fn model_path(self) -> &'static str {
        match self {
            Self::SmallGun => "models/weapons2/shells/sm_shell.md3",
            Self::MachineGun => "models/weapons2/shells/m_shell.md3",
            Self::Panzerfaust => "models/weapons2/shells/pf_shell.md3",
        }
    }

    /// `le->sizeScale` (the panzerfaust tube is drawn 2.5x).
    #[must_use]
    pub const fn size_scale(self) -> f32 {
        match self {
            Self::Panzerfaust => 2.5,
            _ => 1.0,
        }
    }

    /// `le->endTime - le->startTime` for `cg_brassTime` `brass_secs` (`roll` in `0.0..1.0`):
    /// `brassTime + brassTime / 4 * random` (machine-gun brass), `brassTime * 8 + brassTime *
    /// random` (panzerfaust).
    #[must_use]
    pub fn lifetime_secs(self, brass_secs: f32, roll: f32) -> f32 {
        match self {
            Self::Panzerfaust => brass_secs * 8.0 + brass_secs * roll,
            _ => brass_secs + brass_secs / 4.0 * roll,
        }
    }
}

/// Pre-built `bevy_hanabi` [`EffectAsset`] handles and shared meshes/materials for combat VFX.
#[derive(Resource, Clone)]
pub struct VfxEffectPresets {
    pub explosion_fireball: Handle<EffectAsset>,
    pub explosion_fireball_classic: Handle<EffectAsset>,
    pub explosion_flash: Handle<EffectAsset>,
    pub explosion_flash_soft_depth: Handle<EffectAsset>,
    pub explosion_pressure_ring: Handle<EffectAsset>,
    pub explosion_embers: Handle<EffectAsset>,
    pub impact_sparks: Handle<EffectAsset>,
    pub tool_sparks: Handle<EffectAsset>,
    pub blood_puff: Handle<EffectAsset>,
    pub blood_puff_classic: Handle<EffectAsset>,
    pub blood_droplets: Handle<EffectAsset>,
    pub blood_charred_bits: Handle<EffectAsset>,
    pub gib_burst: Handle<EffectAsset>,
    pub gib_burst_classic: Handle<EffectAsset>,
    pub gib_droplets: Handle<EffectAsset>,
    pub gib_burnt_bits: Handle<EffectAsset>,
    pub gib_burnt_soot: Handle<EffectAsset>,
    pub gib_junction_blood: Handle<EffectAsset>,
    pub gib_junction_blood_classic: Handle<EffectAsset>,
    pub flamethrower_jet: Handle<EffectAsset>,
    pub flamethrower_jet_classic: Handle<EffectAsset>,
    /// Depth-soft variants (scene-depth fade, used on every quality with `r_expSoftParticles 1`).
    pub explosion_fireball_soft_depth: Handle<EffectAsset>,
    pub flamethrower_jet_soft_depth: Handle<EffectAsset>,
    pub shell_casing_mesh: Handle<Mesh>,
    pub shell_casing_cylinder_mesh: Handle<Mesh>,
    pub shell_casing_material: Handle<StandardMaterial>,
    pub debris_wood_mesh: Handle<Mesh>,
    pub debris_wood_material: Handle<StandardMaterial>,
    pub debris_stone_mesh: Handle<Mesh>,
    pub debris_stone_material: Handle<StandardMaterial>,
    pub debris_snow_material: Handle<StandardMaterial>,
    pub bubble_mesh: Handle<Mesh>,
    pub bubble_material: Handle<StandardMaterial>,
    pub gib_chunk_mesh: Handle<Mesh>,
    pub gib_chunk_material: Handle<StandardMaterial>,
    /// Procedural anatomical bloody-stump and charred-scrap meshes for player gibs.
    pub gib_stumps: gib_meshes::GibStumpMeshes,
    pub tracer_mesh: Handle<Mesh>,
    pub tracer_materials: TracerMaterialCache,
    /// Surface impacts, explosion stages, puffs, trails, fire and bubbles.
    pub fx: EffectLibrary,
    /// Persistent stock W:ET sprite texture handles updated in-place on VFS mount.
    pub sprites: VfxSpriteTextures,
}

/// Hard cap on simultaneously active experimental 3D shell casings / combat debris.
pub const MAX_EXP_COMBAT_DEBRIS: usize = 64;

/// Marker for ring-capped experimental 3D brass casings and surface-matched impact debris.
#[derive(Component, Debug, Clone, Copy)]
pub struct ExpCombatDebris {
    pub bounces_remaining: u8,
}

/// Default world collision for brass and gibs (`LE_FRAGMENT` `CG_ReflectVelocity`): bounces off
/// BSP floors / walls with `bounce_factor`, independent of the Visual Lab combat-debris pool.
#[derive(Component, Debug, Clone, Copy)]
pub struct WorldBounce {
    pub bounces_remaining: u8,
    pub bounce_factor: f32,
}

/// Gib chunk marker (`LE_FRAGMENT` with `LEBS_BLOOD` / `LEMT_BLOOD`): simulates `TR_GRAVITY`
/// (`DEFAULT_GRAVITY = 800`), removes chunks that enter `CONTENTS_NODROP`, settles only on
/// upward-facing surfaces (`n.y > 0.0 && vel.y < 40.0`), and stamps at most one `16..=47` u
/// blood mark upon settling (globally rate-limited to 100 ms).
#[derive(Component, Debug, Clone, Copy)]
pub struct GibChunk {
    /// `le->leMarkType == LEMT_BLOOD` (cleared after stamping a mark on rest).
    pub can_leave_mark: bool,
    /// `le->pos.trType == TR_STATIONARY` (resting on a floor).
    pub stationary: bool,
}

impl Default for GibChunk {
    fn default() -> Self {
        Self {
            can_leave_mark: true,
            stationary: false,
        }
    }
}

/// Marker on the child blood-trail particle emitter of a [`GibChunk`], deactivated on rest
/// without extinguishing a flaming gib's fire emitter.
#[derive(Component, Debug, Clone, Copy)]
pub struct GibBloodTrail;

/// Concurrent property-tinted one-shot puffs / debris bursts (unpooled: per-instance tint).
pub const MAX_TINTED_BURSTS: usize = 48;

/// Marker for rising underwater bubbles and drifting suspended motes.
#[derive(Component, Debug, Clone, Copy)]
pub struct UnderwaterBubble {
    pub rise_speed: f32,
    pub wobble_phase: f32,
    pub wobble_amp: f32,
}

/// Uniform `0.0..1.0` triple for the `seq`-th decorative spawn (bubble placement).
fn hash3(seq: u32) -> (f32, f32, f32) {
    let s = seq as f32;
    (
        ((s * 12.9898).sin() * 43_758.547).fract().abs(),
        ((s * 78.233).sin() * 23_421.63).fract().abs(),
        ((s * 39.425).sin() * 17_813.29).fract().abs(),
    )
}

/// Lifetime tracker for temporary VFX entities (burst emitters, tracers, brass casings).
#[derive(Component, Debug, Clone, Copy)]
pub struct EphemeralVfx {
    pub remaining_sec: f32,
}

/// Lightweight ballistic simulation state for ejected weapon shell casings.
#[derive(Component, Debug, Clone, Copy)]
pub struct ShellCasingPhysics {
    pub velocity: Vec3,
    pub angular_velocity: Vec3,
}

/// Marker component for tracer streak meshes.
#[derive(Component, Debug, Clone, Copy)]
pub struct TracerBeam;

/// Tracer streak velocity (`cg_tracerSpeed` along the bullet path).
#[derive(Component, Debug, Clone, Copy)]
pub struct TracerFlight {
    pub velocity: Vec3,
    /// One-shot spawn-frame snap `(end_bevy, left_hand)` consumed by
    /// `sync_local_muzzle_vfx_system` in `PostUpdate` so local first-person tracers start on
    /// the rendered frame's exact live viewmodel `tag_flash`, then fly freely on later frames.
    pub snap_local_muzzle: Option<(Vec3, bool)>,
}

/// Lifetime and active state for pooled [`TracerBeam`] entities reused in place.
#[derive(Component, Debug, Clone, Copy)]
pub struct PooledTracer {
    pub remaining_sec: f32,
    pub active: bool,
}

/// Active state for pooled ejected brass casing entities reused in place.
#[derive(Component, Debug, Clone, Copy)]
pub struct PooledShellCasing {
    pub active: bool,
}

/// Pooled one-shot `bevy_hanabi` burst emitter, restarted in place via
/// `EffectSpawner::reset` to avoid GPU slab reallocation churn. [`tick_ephemeral_vfx`] hides it
/// once `expires_at_secs` passes; reuse shows it again.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PooledBurstEffect {
    pub expires_at_secs: f64,
}

/// Keeps a local first-person muzzle flash burst (`SimulationSpace::Local`) anchored to the
/// live viewmodel `tag_flash` across its short lifetime so strafing does not leave it behind.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct LocalMuzzleFollow {
    pub active: bool,
    pub remaining_sec: f32,
}

/// `CG_AddPlayerWeapon` `shouldDrawMuzzleFlash` (`cg_weapons.c:1356`):
/// `cg_muzzleFlash 0` hides all muzzle flashes, `1` (default) draws in both 1P and 3P, and
/// `2` hides only the local player's first-person flash.
#[must_use]
pub const fn should_draw_muzzle_flash(cg_muzzle_flash: i32, is_self_first_person: bool) -> bool {
    cg_muzzle_flash != 0 && !(cg_muzzle_flash == 2 && is_self_first_person)
}

/// `CG_AddPlayerWeapon` `shouldDrawMuzzleFlashDlight` (`cg_weapons.c:1357`):
/// `cg_muzzleFlashDlight 0` (default) follows `cg_muzzleFlash`, `1` disables all muzzle flash
/// dlights, `2` forces them on, and `3` disables only the local first-person muzzle dlight.
#[must_use]
pub const fn should_draw_muzzle_flash_dlight(
    cg_muzzle_flash: i32,
    cg_muzzle_flash_dlight: i32,
    is_self_first_person: bool,
) -> bool {
    let flash = should_draw_muzzle_flash(cg_muzzle_flash, is_self_first_person);
    (flash && cg_muzzle_flash_dlight == 0)
        || (cg_muzzle_flash_dlight > 1 && !(cg_muzzle_flash_dlight == 3 && is_self_first_person))
}

/// Whether `weap` defines a muzzle flash model for the active perspective (`cg_weapons.c:2567`:
/// weapons without `flashModel` emit neither flash sprites nor muzzle dlights).
#[must_use]
pub fn weapon_has_flash_model(weap: &etgold_models::WeaponFile, is_first_person: bool) -> bool {
    if is_first_person {
        weap.first_person.flash_model.is_some()
    } else {
        weap.third_person.flash_model.is_some()
    }
}

/// Converts a finite, non-zero `.weap` `flashDlightColor` RGB triple into a Bevy [`Color`];
/// returns `None` for zero RGB (`[0, 0, 0]`) or non-finite values.
#[must_use]
fn sanitize_flash_dlight_rgb(rgb: [f32; 3]) -> Option<Color> {
    let [r, g, b] = rgb;
    if !r.is_finite() || !g.is_finite() || !b.is_finite() || (r <= 0.0 && g <= 0.0 && b <= 0.0) {
        return None;
    }
    Some(Color::srgb(
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
    ))
}

/// Resolves the muzzle flash dynamic light [`Color`] (`cg_weapons.c:2557-2642`): `None` when
/// the weapon has no `flashModel` for the perspective, when the muzzle is underwater
/// (`MASK_WATER`), when `cg_muzzleFlash` / `cg_muzzleFlashDlight` disables the light, or when
/// `flash_dlight_color` is unset or zero RGB.
#[must_use]
pub fn muzzle_flash_dlight_color(
    has_flash_model: bool,
    flash_dlight_color: Option<[f32; 3]>,
    is_first_person: bool,
    (cg_muzzle_flash, cg_muzzle_flash_dlight): (i32, i32),
    underwater: bool,
) -> Option<Color> {
    if !has_flash_model || underwater {
        return None;
    }
    if !should_draw_muzzle_flash_dlight(cg_muzzle_flash, cg_muzzle_flash_dlight, is_first_person) {
        return None;
    }
    flash_dlight_color.and_then(sanitize_flash_dlight_rgb)
}

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2617-2629`): resolves the world Z-up muzzle dlight origin.
/// When `muzzle_et` pokes into solid geometry (`start_solid`), pulls back `42` units along
/// `-forward_et`, traces forward to `muzzle_et` with `MASK_SHOT | MASK_WATER`, and backs off
/// slightly from the hit plane so the dynamic light never spawns embedded inside a wall.
#[must_use]
pub fn resolve_muzzle_dlight_origin_et(
    clip: Option<&etgold_physics::ClipMap>,
    muzzle_et: glam::Vec3,
    forward_et: glam::Vec3,
) -> glam::Vec3 {
    let Some(clip) = clip else {
        return muzzle_et;
    };
    let mask = etgold_physics::MASK_SHOT | etgold_physics::MASK_WATER;
    let check = clip.box_trace(
        muzzle_et,
        muzzle_et,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        mask,
    );
    if !check.start_solid {
        return muzzle_et;
    }
    let dir = forward_et.normalize_or_zero();
    if dir == glam::Vec3::ZERO {
        return muzzle_et;
    }
    let backed = muzzle_et - dir * 42.0;
    let trace = clip.box_trace(
        backed,
        muzzle_et,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        mask,
    );
    if trace.fraction < 1.0 {
        let normal = trace.plane_normal.normalize_or_zero();
        if normal != glam::Vec3::ZERO {
            trace.end_pos + normal * 2.0
        } else {
            trace.end_pos - dir * 2.0
        }
    } else {
        trace.end_pos
    }
}

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2519-2553`): `(alpha, radius, duration_sec)` of the
/// barrel smoke puff emitted on firing for weapons that produce muzzle smoke (Sten / MP34,
/// deployed Mortar, Panzerfaust / Bazooka).
#[must_use]
pub const fn barrel_smoke_puff_spec(
    weapon_id: u16,
    is_first_person: bool,
) -> Option<(f32, f32, f32)> {
    match weapon_id {
        // `WP_STEN` (10) / `WP_MP34` (54): `500 ms`, alpha `0.13` (1P) / `0.11` (3P), size `7` / `5`.
        10 | 54 => Some(if is_first_person {
            (0.13, 7.0, 0.5)
        } else {
            (0.11, 5.0, 0.5)
        }),
        // `WP_MORTAR_SET` (43) / `WP_MORTAR2_SET` (52): `700 ms`, alpha `0.12`, size `4`.
        43 | 52 => Some((0.12, 4.0, 0.7)),
        // `WP_PANZERFAUST` (5) / `WP_BAZOOKA` (53): `1000 ms`, alpha `0.25`, size `8`.
        5 | 53 => Some((0.25, 8.0, 1.0)),
        _ => None,
    }
}

/// The local first-person viewmodel `tag_flash` `(position, direction)` for an explicit firing
/// hand (`left_hand = true` selects the akimbo `EV_FIRE_WEAPONB` hand), if any.
fn live_first_person_muzzle_for_hand(
    anchors: Option<&crate::render::weapons::MuzzleAnchors>,
    left_hand: bool,
) -> Option<(Vec3, Vec3)> {
    anchors.and_then(|a| {
        a.first_person
            .and_then(|(c, _, _)| a.anchor_for_hand(c, left_hand))
    })
}

/// The local first-person viewmodel `tag_flash` `(position, direction)` this frame, if any.
fn live_first_person_muzzle(
    anchors: Option<&crate::render::weapons::MuzzleAnchors>,
) -> Option<(Vec3, Vec3)> {
    anchors.and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
}

/// Emitter pose at a muzzle: local `+Z` along `dir`.
fn muzzle_transform(pos: Vec3, dir: Vec3) -> Transform {
    Transform::from_translation(pos)
        .with_rotation(Quat::from_rotation_arc(Vec3::Z, dir.normalize_or(Vec3::Z)))
}

/// Spawns one rising underwater bubble (`CG_BubbleTrail` / submersion bubbles).
fn spawn_bubble(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    pos: Vec3,
    scale: f32,
    bubble: UnderwaterBubble,
    lifetime_sec: f32,
) {
    commands.spawn((
        Mesh3d(presets.bubble_mesh.clone()),
        MeshMaterial3d(presets.bubble_material.clone()),
        Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
        NotShadowCaster,
        NotShadowReceiver,
        bubble,
        EphemeralVfx {
            remaining_sec: lifetime_sec,
        },
    ));
}
