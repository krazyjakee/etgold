//! GPU particle presets (`bevy_hanabi 0.20.0`), VFX quality settings, and combat event spawning.

mod pools;
mod presets;
mod spawn;
#[cfg(test)]
mod tests;
mod tick;

use std::collections::HashMap;

use bevy::prelude::*;

use crate::vfx::decals::DecalKind;
use crate::vfx::smoke::{SmokeFairnessSpec, smoke_fairness_spec};

pub use pools::{
    BurstEffectPool, LocalMuzzleFollow, MAX_GIB_CHUNKS, MAX_SHELL_CASINGS, MAX_TRACERS,
    PooledBurstEffect, TransientVfxRings, VfxEntityRing, VfxSpawnState,
};
pub use presets::{
    VfxEffectPresets, build_blood_droplets_effect, build_blood_puff_effect,
    build_explosion_embers_effect, build_explosion_fireball_effect_variant,
    build_flamethrower_jet_effect_variant, build_gib_burst_effect, build_impact_sparks_effect,
    build_tool_sparks_effect, init_vfx_presets,
};
pub use spawn::{
    gib_lifetime_secs, handle_spawn_vfx_events, muzzle_flash_dlight_color,
    should_draw_muzzle_flash, should_draw_muzzle_flash_dlight, weapon_has_flash_model,
};
pub use tick::{
    sync_local_muzzle_vfx_system, tick_ephemeral_vfx, tick_shell_casings, tick_tracers,
    tick_underwater_bubbles_system,
};

/// Global VFX fidelity tier controlling particle density, soft-fade blending,
/// combat dynamic-light budgets, and weather density.
///
/// Crucially, tactical smoke ([`SmokeKind::CovertSmoke`]) maintains identical
/// occlusion radius and core opacity across all tiers so lower settings never
/// grant a competitive visibility advantage.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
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

    /// Maximum active ceiling-clipped rain/snow particles spawned around the viewer.
    #[must_use]
    pub const fn weather_particle_budget(self) -> usize {
        match self {
            Self::Ultra => 2400,
            Self::Enhanced => 1400,
            Self::Classic => 400,
        }
    }

    /// Returns the gameplay-fair smoke specification for `kind` at this quality tier.
    #[must_use]
    pub const fn smoke_spec(self, kind: SmokeKind) -> SmokeFairnessSpec {
        smoke_fairness_spec(self, kind)
    }
}

/// Explosive ordnance categories with distinct blast radius, lighting, and ember scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExplosionKind {
    Grenade,
    Landmine,
    Panzerfaust,
    Satchel,
    Dynamite,
    Artillery,
    Airstrike,
}

impl ExplosionKind {
    /// Every ordnance kind, smallest blast first.
    pub const ALL: [Self; 7] = [
        Self::Grenade,
        Self::Landmine,
        Self::Panzerfaust,
        Self::Satchel,
        Self::Dynamite,
        Self::Artillery,
        Self::Airstrike,
    ];

    /// Visual blast scale relative to a standard hand grenade.
    #[must_use]
    pub const fn scale_factor(self) -> f32 {
        match self {
            Self::Grenade => 1.0,
            Self::Landmine => 1.1,
            Self::Panzerfaust => 1.25,
            Self::Satchel => 1.5,
            Self::Dynamite => 1.75,
            Self::Artillery => 2.0,
            Self::Airstrike => 2.25,
        }
    }

    /// Ordnance whose cgame blast multiplier (`CGameVfxEvent::scale`) is closest to `scale`.
    /// The cgame emits [`Self::scale_factor`] per `es->weapon`; unknown multipliers snap to the
    /// nearest ordnance (ties go to the smaller blast).
    #[must_use]
    pub fn from_cgame_scale(scale: f32) -> Self {
        let mut best = Self::Grenade;
        for kind in Self::ALL {
            if (kind.scale_factor() - scale).abs() < (best.scale_factor() - scale).abs() - 1e-4 {
                best = kind;
            }
        }
        best
    }

    /// Heavy ordnance that throws up a shockwave, a dirt geyser and a lingering smoke column
    /// (`CG_MissileHitWall` `VERYBIGEXPLOSION` / dynamite / artillery / airstrike / satchel).
    #[must_use]
    pub const fn is_major(self) -> bool {
        !matches!(self, Self::Grenade | Self::Landmine)
    }

    /// Peak dynamic combat light luminous power in lumens.
    #[must_use]
    pub const fn light_intensity(self) -> f32 {
        match self {
            Self::Grenade => 120_000.0,
            Self::Landmine => 140_000.0,
            Self::Panzerfaust => 180_000.0,
            Self::Satchel => 260_000.0,
            Self::Dynamite => 320_000.0,
            Self::Artillery => 360_000.0,
            Self::Airstrike => 420_000.0,
        }
    }

    /// Dynamic combat light cutoff range in world units.
    #[must_use]
    pub const fn light_range(self) -> f32 {
        match self {
            Self::Grenade => 260.0,
            Self::Landmine => 280.0,
            Self::Panzerfaust => 340.0,
            Self::Satchel => 420.0,
            Self::Dynamite => 480.0,
            Self::Artillery => 520.0,
            Self::Airstrike => 560.0,
        }
    }

    /// Dynamic combat light tint.
    #[must_use]
    pub const fn light_color(self) -> Color {
        match self {
            Self::Grenade | Self::Landmine | Self::Panzerfaust => Color::srgb(1.0, 0.58, 0.18),
            Self::Satchel | Self::Dynamite => Color::srgb(1.0, 0.68, 0.25),
            Self::Artillery | Self::Airstrike => Color::srgb(1.0, 0.45, 0.12),
        }
    }
}

/// Physical surface material struck by bullets or shrapnel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

    /// Number of cached tracer material handles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no tracer materials have been cached yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Smoke plume archetype distinguishing gameplay-critical Covert Ops smoke from map/vehicle smoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
}

/// Buffered Bevy message requesting a transient or persistent combat VFX in Bevy Y-up space.
#[derive(Message, Debug, Clone)]
pub enum SpawnVfxEvent {
    Explosion {
        pos: Vec3,
        radius: f32,
        kind: ExplosionKind,
    },
    MuzzleFlash {
        pos: Vec3,
        dir: Vec3,
        weapon_id: u16,
        /// When `true`, anchors the flash burst to the live first-person viewmodel `tag_flash`
        /// across its short lifetime so strafing never leaves the flash behind in mid-air.
        follow_local_muzzle: bool,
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
