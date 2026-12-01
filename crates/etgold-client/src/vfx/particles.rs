//! GPU particle presets (`bevy_hanabi 0.20.0`), VFX quality settings, and combat event spawning.

use std::collections::{HashMap, VecDeque};

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, EffectMaterial, EffectProperties, EffectSpawner,
    ExprWriter, Gradient, LinearDragModifier, OrientMode, OrientModifier, ParticleEffect,
    RoundModifier, SetAttributeModifier, SetPositionSphereModifier, SetVelocitySphereModifier,
    ShapeDimension, SimulationSpace, SizeOverLifetimeModifier, SpawnerSettings,
};
use etgold_cgame::CGameModule;
use serde::{Deserialize, Serialize};

use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::{GlobalFogState, MapCollision, SubmersionMedium, is_submerged};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::VfxResetWatch;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::effects::{EffectLibrary, tint_value};
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    SpawnCombatLightEvent,
};
use crate::vfx::particle_lighting::{
    LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP, add_particle_light_property,
    build_particle_light_color_expr,
};
use crate::vfx::smoke::{
    ActiveSmokePlume, MAX_ACTIVE_SMOKE_PLUMES, SmokeFairnessSpec,
    build_burning_tank_smoke_effect_with_depth, build_covert_smoke_effect_with_depth,
    smoke_fairness_spec, smoke_pvs_cluster, spawn_smoke_plume_with,
};
use crate::vfx::soft_particles::{
    AlphaDiscardModifier, SoftDepthParams, SoftDepthParticle, SoftParticleDepth, SoftPuffModifier,
};
use crate::vfx::sprites::{VfxSpriteKind, VfxSpriteTextures, attach_sprite_slot};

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

    /// Returns the gameplay-fair smoke specification for `kind` at this quality tier.
    #[must_use]
    pub const fn smoke_spec(self, kind: SmokeKind) -> SmokeFairnessSpec {
        smoke_fairness_spec(self, kind)
    }
}

/// Explosive ordnance categories with distinct blast radius, lighting, and ember scaling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// A player picked up health (`health`) or ammo at `pos` (the player's origin). Stock ET
    /// draws nothing; [`crate::vfx::seasonal`] bursts presents open on it.
    ItemPickup { pos: Vec3, health: bool },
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
    pub explosion_embers: Handle<EffectAsset>,
    pub muzzle_flash: Handle<EffectAsset>,
    pub muzzle_flash_classic: Handle<EffectAsset>,
    pub impact_sparks: Handle<EffectAsset>,
    pub tool_sparks: Handle<EffectAsset>,
    pub blood_puff: Handle<EffectAsset>,
    pub blood_puff_classic: Handle<EffectAsset>,
    pub blood_droplets: Handle<EffectAsset>,
    pub gib_burst: Handle<EffectAsset>,
    pub gib_burst_classic: Handle<EffectAsset>,
    pub flamethrower_jet: Handle<EffectAsset>,
    pub flamethrower_jet_classic: Handle<EffectAsset>,
    pub smoke_covert_enhanced: Handle<EffectAsset>,
    pub smoke_covert_classic: Handle<EffectAsset>,
    pub smoke_burning_tank: Handle<EffectAsset>,
    /// `#200` depth-soft variants (scene-depth fade, used on every quality with
    /// `r_expSoftParticles 1`).
    pub explosion_fireball_soft_depth: Handle<EffectAsset>,
    pub flamethrower_jet_soft_depth: Handle<EffectAsset>,
    pub smoke_covert_enhanced_soft_depth: Handle<EffectAsset>,
    pub smoke_covert_classic_soft_depth: Handle<EffectAsset>,
    pub smoke_burning_tank_soft_depth: Handle<EffectAsset>,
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
    pub tracer_mesh: Handle<Mesh>,
    pub tracer_materials: TracerMaterialCache,
    /// Surface impacts, explosion stages, puffs, trails, fire and bubbles.
    pub fx: EffectLibrary,
    /// Persistent stock W:ET sprite texture handles updated in-place on VFS mount.
    pub sprites: VfxSpriteTextures,
}

/// Hard cap on simultaneously active experimental 3D shell casings / combat debris (`#200`).
pub const MAX_EXP_COMBAT_DEBRIS: usize = 64;

/// Marker for ring-capped experimental 3D brass casings and surface-matched impact debris (`#200`).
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

/// Marker for rising underwater bubbles and drifting suspended motes (`#196`).
#[derive(Component, Debug, Clone, Copy)]
pub struct UnderwaterBubble {
    pub rise_speed: f32,
    pub wobble_phase: f32,
    pub wobble_amp: f32,
}

/// Keeps a continuous emitter riding player entity `entity_num` (`offset` from its origin, Bevy
/// space) while it lives, e.g. the drips of a body that just left the water.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct FollowPlayerVfx {
    pub entity_num: i32,
    pub offset: Vec3,
}

/// Share of the body's own velocity its drips leave with.
const DRIP_INHERIT_VELOCITY: f32 = 0.85;

/// Vertical stretch of the drip emitter volume (a standing body is taller than it is wide).
const DRIP_VOLUME_STRETCH: f32 = 1.7;

/// `drift` property of a drip emitter for a body moving at `vel` (Bevy space), undoing the
/// emitter's vertical stretch so the drips leave at the body's real speed.
fn drip_drift(vel: Vec3) -> Vec3 {
    if !vel.is_finite() {
        return Vec3::ZERO;
    }
    let v = vel.clamp_length_max(600.0) * DRIP_INHERIT_VELOCITY;
    Vec3::new(v.x, v.y / DRIP_VOLUME_STRETCH, v.z)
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

impl VfxEffectPresets {
    /// Test helper: the `#200` depth-soft handles `(fireball, flamethrower, covert enhanced,
    /// covert classic, burning tank)`.
    #[cfg(test)]
    fn clone_handles(
        &self,
    ) -> (
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
        Handle<EffectAsset>,
    ) {
        (
            self.explosion_fireball_soft_depth.clone(),
            self.flamethrower_jet_soft_depth.clone(),
            self.smoke_covert_enhanced_soft_depth.clone(),
            self.smoke_covert_classic_soft_depth.clone(),
            self.smoke_burning_tank_soft_depth.clone(),
        )
    }

    /// Selects the soft or classic hard-edge fireball preset according to `quality`.
    #[must_use]
    pub fn fireball_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.explosion_fireball.clone()
        } else {
            self.explosion_fireball_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge muzzle flash preset according to `quality`.
    #[must_use]
    pub fn muzzle_flash_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.muzzle_flash.clone()
        } else {
            self.muzzle_flash_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge flamethrower preset according to `quality`.
    #[must_use]
    pub fn flamethrower_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.flamethrower_jet.clone()
        } else {
            self.flamethrower_jet_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge crimson blood puff preset according to `quality`.
    #[must_use]
    pub fn blood_puff_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.blood_puff.clone()
        } else {
            self.blood_puff_classic.clone()
        }
    }

    /// Selects the soft or classic hard-edge crimson gib burst preset according to `quality`.
    #[must_use]
    pub fn gib_burst_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.gib_burst.clone()
        } else {
            self.gib_burst_classic.clone()
        }
    }

    /// Maps a hard smoke/fire/explosion effect handle to its `#200` scene-depth soft variant.
    #[must_use]
    pub fn soft_depth_variant_for(
        &self,
        handle: &Handle<EffectAsset>,
    ) -> Option<Handle<EffectAsset>> {
        if *handle == self.smoke_covert_enhanced {
            Some(self.smoke_covert_enhanced_soft_depth.clone())
        } else if *handle == self.smoke_covert_classic {
            Some(self.smoke_covert_classic_soft_depth.clone())
        } else if *handle == self.smoke_burning_tank {
            Some(self.smoke_burning_tank_soft_depth.clone())
        } else if *handle == self.explosion_fireball || *handle == self.explosion_fireball_classic {
            Some(self.explosion_fireball_soft_depth.clone())
        } else if *handle == self.flamethrower_jet || *handle == self.flamethrower_jet_classic {
            Some(self.flamethrower_jet_soft_depth.clone())
        } else if *handle == self.fx.blast_smoke {
            Some(self.fx.blast_smoke_soft_depth.clone())
        } else if *handle == self.fx.smoke_puff {
            Some(self.fx.smoke_puff_soft_depth.clone())
        } else if *handle == self.fx.smoke_column {
            Some(self.fx.smoke_column_soft_depth.clone())
        } else if *handle == self.fx.smoker {
            Some(self.fx.smoker_soft_depth.clone())
        } else if *handle == self.fx.pyro_smoke {
            Some(self.fx.pyro_smoke_soft_depth.clone())
        } else if *handle == self.fx.fire {
            Some(self.fx.fire_soft_depth.clone())
        } else if *handle == self.fx.flame_stream {
            Some(self.fx.flame_stream_soft_depth.clone())
        } else {
            None
        }
    }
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

/// Lifetime and active state for pooled [`TracerBeam`] entities reused in place (#340).
#[derive(Component, Debug, Clone, Copy)]
pub struct PooledTracer {
    pub remaining_sec: f32,
    pub active: bool,
}

/// Active state for pooled ejected brass casing entities reused in place (#340).
#[derive(Component, Debug, Clone, Copy)]
pub struct PooledShellCasing {
    pub active: bool,
}

/// Startup system registering all `bevy_hanabi` [`EffectAsset`] presets and helper meshes.
pub fn init_vfx_presets(
    mut commands: Commands,
    mut effects: ResMut<Assets<EffectAsset>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
) {
    let explosion_fireball = effects.add(build_explosion_fireball_effect_with_soft(true));
    let explosion_fireball_classic = effects.add(build_explosion_fireball_effect_with_soft(false));
    let explosion_fireball_soft_depth = effects.add(build_explosion_fireball_effect_variant(
        true,
        Some(SoftDepthParams::FIRE),
    ));
    let flamethrower_jet_soft_depth = effects.add(build_flamethrower_jet_effect_variant(
        true,
        Some(SoftDepthParams::FIRE),
    ));
    let smoke_covert_enhanced_soft_depth = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Enhanced,
        Some(SoftDepthParams::COVERT_SMOKE),
    ));
    let smoke_covert_classic_soft_depth = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Classic,
        Some(SoftDepthParams::COVERT_SMOKE),
    ));
    let smoke_burning_tank_soft_depth = effects.add(build_burning_tank_smoke_effect_with_depth(
        Some(SoftDepthParams::FIRE),
    ));
    let explosion_embers = effects.add(build_explosion_embers_effect());
    let muzzle_flash = effects.add(build_muzzle_flash_effect_with_soft(true));
    let muzzle_flash_classic = effects.add(build_muzzle_flash_effect_with_soft(false));
    let impact_sparks = effects.add(build_impact_sparks_effect());
    let tool_sparks = effects.add(build_tool_sparks_effect());
    let blood_puff = effects.add(build_blood_puff_effect(true));
    let blood_puff_classic = effects.add(build_blood_puff_effect(false));
    let blood_droplets = effects.add(build_blood_droplets_effect());
    let gib_burst = effects.add(build_gib_burst_effect(true));
    let gib_burst_classic = effects.add(build_gib_burst_effect(false));
    let flamethrower_jet = effects.add(build_flamethrower_jet_effect_with_soft(true));
    let flamethrower_jet_classic = effects.add(build_flamethrower_jet_effect_with_soft(false));
    let smoke_covert_enhanced = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Enhanced,
        None,
    ));
    let smoke_covert_classic = effects.add(build_covert_smoke_effect_with_depth(
        VfxQuality::Classic,
        None,
    ));
    let smoke_burning_tank = effects.add(build_burning_tank_smoke_effect_with_depth(None));

    let shell_casing_mesh = meshes.add(Cuboid::new(0.8, 0.8, 2.2));
    let shell_casing_cylinder_mesh =
        meshes.add(Cylinder::new(0.36, 2.2).mesh().resolution(8).build());
    let shell_casing_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.88, 0.71, 0.28),
        metallic: 0.92,
        perceptual_roughness: 0.24,
        ..default()
    });
    let debris_wood_mesh = meshes.add(Cuboid::new(0.55, 0.35, 3.2));
    let debris_wood_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.48, 0.32, 0.18),
        perceptual_roughness: 0.85,
        ..default()
    });
    let debris_stone_mesh = meshes.add(Cuboid::new(1.1, 0.9, 1.0));
    let debris_stone_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.54, 0.52, 0.49),
        perceptual_roughness: 0.90,
        ..default()
    });
    let debris_snow_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.88, 0.92, 0.96),
        perceptual_roughness: 0.72,
        ..default()
    });
    let bubble_mesh = meshes.add(Sphere::new(0.85).mesh().ico(1).expect("ico(1) sphere mesh"));
    let bubble_material = materials.add(StandardMaterial {
        base_color: Color::srgba(0.80, 0.95, 1.0, 0.38),
        emissive: LinearRgba::rgb(0.24, 0.44, 0.54),
        alpha_mode: AlphaMode::Blend,
        unlit: true,
        ..default()
    });
    let gib_chunk_mesh = meshes.add(Cuboid::new(3.2, 2.4, 3.8));
    let gib_chunk_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.18, 0.015, 0.015),
        perceptual_roughness: 0.88,
        reflectance: 0.08,
        ..default()
    });
    let tracer_mesh = meshes.add(Cuboid::new(0.45, 0.45, 1.0));

    commands.insert_resource(VfxEffectPresets {
        explosion_fireball,
        explosion_fireball_classic,
        explosion_embers,
        muzzle_flash,
        muzzle_flash_classic,
        impact_sparks,
        tool_sparks,
        blood_puff,
        blood_puff_classic,
        blood_droplets,
        gib_burst,
        gib_burst_classic,
        flamethrower_jet,
        flamethrower_jet_classic,
        smoke_covert_enhanced,
        smoke_covert_classic,
        smoke_burning_tank,
        explosion_fireball_soft_depth,
        flamethrower_jet_soft_depth,
        smoke_covert_enhanced_soft_depth,
        smoke_covert_classic_soft_depth,
        smoke_burning_tank_soft_depth,
        shell_casing_mesh,
        shell_casing_cylinder_mesh,
        shell_casing_material,
        debris_wood_mesh,
        debris_wood_material,
        debris_stone_mesh,
        debris_stone_material,
        debris_snow_material,
        bubble_mesh,
        bubble_material,
        gib_chunk_mesh,
        gib_chunk_material,
        tracer_mesh,
        tracer_materials: TracerMaterialCache::default(),
        fx: EffectLibrary::new(&mut effects),
        sprites: images
            .as_deref_mut()
            .map_or_else(VfxSpriteTextures::default, VfxSpriteTextures::new),
    });
}

/// Builds the GPU fireball burst effect for grenades, panzerfausts, dynamite, and artillery.
#[must_use]
pub fn build_explosion_fireball_effect() -> EffectAsset {
    build_explosion_fireball_effect_with_soft(true)
}

fn build_explosion_fireball_effect_with_soft(soft: bool) -> EffectAsset {
    build_explosion_fireball_effect_variant(soft, None)
}

/// Fireball burst; `depth` adds the `#200` scene-depth soft fade.
#[must_use]
pub fn build_explosion_fireball_effect_variant(
    soft: bool,
    depth: Option<SoftDepthParams>,
) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(4.0, 3.2, 1.6, 1.0));
    color_gradient.add_key(0.22, Vec4::new(2.8, 1.1, 0.2, 0.95));
    color_gradient.add_key(
        0.55,
        Vec4::new(0.55, 0.22, 0.08, if soft { 0.65 } else { 0.8 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.12, 0.12, 0.12, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(6.0));
    size_gradient.add_key(0.35, Vec3::splat(22.0));
    size_gradient.add_key(1.0, Vec3::splat(34.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(12.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(45.0).uniform(writer.lit(150.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.45).uniform(writer.lit(0.95)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(3.2).expr());
    let update_buoyancy = AccelModifier::new(writer.lit(Vec3::new(0.0, 65.0, 0.0)).expr());
    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, false));
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::ExplosionFire);

    let asset = EffectAsset::new(256, SpawnerSettings::once(72.0.into()), module)
        .with_name(match (soft, depth.is_some()) {
            (_, true) => "et_explosion_fireball_soft_depth",
            (true, false) => "et_explosion_fireball",
            (false, false) => "et_explosion_fireball_classic",
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_drag)
        .update(update_buoyancy)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite_tex)
        .render(AlphaDiscardModifier);

    if let Some(fade) = depth_fade {
        asset.render(fade)
    } else {
        asset
    }
}

/// Builds the glowing ballistic embers burst accompanying explosions.
#[must_use]
pub fn build_explosion_embers_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(4.0, 2.4, 0.7, 1.0));
    color_gradient.add_key(0.6, Vec4::new(2.0, 0.65, 0.1, 0.9));
    color_gradient.add_key(1.0, Vec4::new(0.4, 0.08, 0.02, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.5, 1.1, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.8, 0.4, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(8.0).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(120.0).uniform(writer.lit(340.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.6).uniform(writer.lit(1.35)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -320.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(1.2).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(256, SpawnerSettings::once(96.0.into()), module)
        .with_name("et_explosion_embers")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .update(update_drag)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds a crisp, short-lived weapon muzzle flash burst.
#[must_use]
pub fn build_muzzle_flash_effect() -> EffectAsset {
    build_muzzle_flash_effect_with_soft(true)
}

fn build_muzzle_flash_effect_with_soft(soft: bool) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.8, 2.9, 1.2, 1.0));
    color_gradient.add_key(
        0.5,
        Vec4::new(2.2, 1.0, 0.25, if soft { 0.7 } else { 0.85 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.5, 0.18, 0.05, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(5.5));
    size_gradient.add_key(1.0, Vec3::splat(1.2));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-18.0, -18.0, 65.0))
            .uniform(writer.lit(Vec3::new(18.0, 18.0, 140.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.04).uniform(writer.lit(0.075)).expr(),
    );
    let roundness = soft.then(|| writer.lit(1.0).expr());

    let asset = EffectAsset::new(64, SpawnerSettings::once(18.0.into()), writer.finish())
        .with_name(if soft {
            "et_muzzle_flash"
        } else {
            "et_muzzle_flash_classic"
        })
        .with_simulation_space(SimulationSpace::Local)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition));

    if let Some(roundness) = roundness {
        asset.render(RoundModifier { roundness })
    } else {
        asset
    }
}

/// Builds a directional impact spark spray oriented along the emitter's local `+Y` axis.
#[must_use]
pub fn build_impact_sparks_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.5, 2.7, 1.3, 1.0));
    color_gradient.add_key(0.55, Vec4::new(2.2, 1.1, 0.25, 0.85));
    color_gradient.add_key(1.0, Vec4::new(0.8, 0.25, 0.05, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.0, 0.7, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.6, 0.3, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.0).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-70.0, 40.0, -70.0))
            .uniform(writer.lit(Vec3::new(70.0, 165.0, 70.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.18).uniform(writer.lit(0.42)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -340.0, 0.0)).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(96, SpawnerSettings::once(24.0.into()), module)
        .with_name("et_impact_sparks")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds subtle, fine metallic repair/construction sparks for `WP_PLIERS` oriented along `+Y`
/// (delicate warm streaks without blinding flashes or dynamic lights).
#[must_use]
pub fn build_tool_sparks_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(2.4, 1.9, 1.0, 0.95));
    color_gradient.add_key(0.5, Vec4::new(1.6, 0.85, 0.25, 0.75));
    color_gradient.add_key(1.0, Vec4::new(0.5, 0.15, 0.03, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(1.4, 0.35, 1.0));
    size_gradient.add_key(1.0, Vec3::new(0.35, 0.15, 1.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.5).expr(),
        dimension: ShapeDimension::Surface,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-35.0, 15.0, -35.0))
            .uniform(writer.lit(Vec3::new(35.0, 75.0, 35.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.12).uniform(writer.lit(0.28)).expr(),
    );
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -280.0, 0.0)).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(32, SpawnerSettings::once(7.0.into()), module)
        .with_name("et_tool_sparks")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_gravity)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Builds a deep arterial-crimson blood mist burst for flesh impacts (feathered alpha-blended
/// mist with scene lighting, never flat cutout discs or additive metallic sparks).
#[must_use]
pub fn build_blood_puff_effect(soft: bool) -> EffectAsset {
    // Linear RGB: deep arterial crimson darkening as the mist disperses (avoids neon-pink sRGB
    // blow-out when rendered in Bevy's linear pipeline).
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.22, 0.006, 0.006, 0.0));
    color_gradient.add_key(
        0.10,
        Vec4::new(0.19, 0.005, 0.005, if soft { 0.78 } else { 0.86 }),
    );
    color_gradient.add_key(
        0.52,
        Vec4::new(0.10, 0.003, 0.003, if soft { 0.46 } else { 0.60 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.04, 0.001, 0.001, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(3.4));
    size_gradient.add_key(0.35, Vec3::splat(9.5));
    size_gradient.add_key(1.0, Vec3::splat(14.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(2.4).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-32.0, 14.0, -32.0))
            .uniform(writer.lit(Vec3::new(32.0, 72.0, 32.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.24).uniform(writer.lit(0.52)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -140.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(3.2).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodCloud);

    EffectAsset::new(96, SpawnerSettings::once(18.0.into()), module)
        .with_name(if soft {
            "et_blood_puff"
        } else {
            "et_blood_puff_classic"
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .init(init_light)
        .update(update_gravity)
        .update(update_drag)
        .update(update_light)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite_tex)
}

/// Builds fast, velocity-aligned arterial blood droplets spraying out of flesh impacts and gibs.
#[must_use]
pub fn build_blood_droplets_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.25, 0.007, 0.007, 0.96));
    color_gradient.add_key(0.55, Vec4::new(0.12, 0.003, 0.003, 0.84));
    color_gradient.add_key(1.0, Vec4::new(0.055, 0.001, 0.001, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::new(3.2, 1.8, 1.0));
    size_gradient.add_key(0.5, Vec3::new(2.2, 1.3, 1.0));
    size_gradient.add_key(1.0, Vec3::new(1.3, 0.8, 1.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(1.6).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-78.0, 35.0, -78.0))
            .uniform(writer.lit(Vec3::new(78.0, 175.0, 78.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.22).uniform(writer.lit(0.50)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -560.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(0.6).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodSplat);

    EffectAsset::new(128, SpawnerSettings::once(22.0.into()), module)
        .with_name("et_blood_droplets")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Blend)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .init(init_light)
        .update(update_gravity)
        .update(update_drag)
        .update(update_light)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::AlongVelocity))
        .render(sprite_tex)
}

/// Particle capacity of the gib gore cloud.
const GIB_BURST_CAPACITY: u32 = 320;
/// Base particle count of the gib gore cloud (before quality density scaling).
const GIB_BURST_COUNT: f32 = 110.0;
/// Base arterial droplet count thrown with a gib gore cloud.
const GIB_DROPLET_COUNT: f32 = 110.0;

/// Builds a heavier crimson gore spray burst for player gibbing (`EV_GIB_PLAYER`).
#[must_use]
pub fn build_gib_burst_effect(soft: bool) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(0.21, 0.006, 0.006, 0.0));
    color_gradient.add_key(
        0.08,
        Vec4::new(0.18, 0.005, 0.005, if soft { 0.88 } else { 0.94 }),
    );
    color_gradient.add_key(
        0.52,
        Vec4::new(0.095, 0.003, 0.003, if soft { 0.56 } else { 0.72 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.035, 0.001, 0.001, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(9.0));
    size_gradient.add_key(0.45, Vec3::splat(26.0));
    size_gradient.add_key(1.0, Vec3::splat(38.0));

    let writer = ExprWriter::new();
    let light_prop = add_particle_light_property(&writer);
    let light_expr = build_particle_light_color_expr(&writer, light_prop, None);
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(12.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: writer.lit(90.0).uniform(writer.lit(340.0)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.5).uniform(writer.lit(1.15)).expr(),
    );
    let init_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_light = SetAttributeModifier::new(Attribute::HDR_COLOR, light_expr);
    let update_gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -340.0, 0.0)).expr());
    let update_drag = LinearDragModifier::new(writer.lit(2.4).expr());
    let mut module = writer.finish();
    let sprite_tex = attach_sprite_slot(&mut module, VfxSpriteKind::BloodCloud);

    EffectAsset::new(
        GIB_BURST_CAPACITY,
        SpawnerSettings::once(GIB_BURST_COUNT.into()),
        module,
    )
    .with_name(if soft {
        "et_gib_burst"
    } else {
        "et_gib_burst_classic"
    })
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_vel)
    .init(init_age)
    .init(init_lifetime)
    .init(init_light)
    .update(update_gravity)
    .update(update_drag)
    .update(update_light)
    .render(ColorOverLifetimeModifier {
        gradient: color_gradient,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(SizeOverLifetimeModifier {
        gradient: size_gradient,
        screen_space_size: false,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition))
    .render(sprite_tex)
}

/// Builds a directional flamethrower fire stream projected along the emitter's local `+Z` axis.
#[must_use]
pub fn build_flamethrower_jet_effect() -> EffectAsset {
    build_flamethrower_jet_effect_with_soft(true)
}

fn build_flamethrower_jet_effect_with_soft(soft: bool) -> EffectAsset {
    build_flamethrower_jet_effect_variant(soft, None)
}

/// Flamethrower jet; `depth` adds the `#200` scene-depth soft fade (additive: colour fades).
#[must_use]
pub fn build_flamethrower_jet_effect_variant(
    soft: bool,
    depth: Option<SoftDepthParams>,
) -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.2, 2.4, 1.1, 0.95));
    color_gradient.add_key(0.3, Vec4::new(2.5, 0.95, 0.15, 0.85));
    color_gradient.add_key(
        0.75,
        Vec4::new(0.9, 0.22, 0.04, if soft { 0.45 } else { 0.65 }),
    );
    color_gradient.add_key(1.0, Vec4::new(0.18, 0.14, 0.12, 0.0));

    let mut size_gradient = Gradient::new();
    size_gradient.add_key(0.0, Vec3::splat(4.5));
    size_gradient.add_key(0.5, Vec3::splat(14.0));
    size_gradient.add_key(1.0, Vec3::splat(22.0));

    let writer = ExprWriter::new();
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(2.0).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetAttributeModifier::new(
        Attribute::VELOCITY,
        writer
            .lit(Vec3::new(-24.0, -14.0, 260.0))
            .uniform(writer.lit(Vec3::new(24.0, 28.0, 380.0)))
            .expr(),
    );
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(0.35).uniform(writer.lit(0.65)).expr(),
    );
    let update_drag = LinearDragModifier::new(writer.lit(1.6).expr());
    let update_lift = AccelModifier::new(writer.lit(Vec3::new(0.0, 85.0, 0.0)).expr());
    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, true));

    let asset = EffectAsset::new(128, SpawnerSettings::once(22.0.into()), module)
        .with_name(match (soft, depth.is_some()) {
            (_, true) => "et_flamethrower_jet_soft_depth",
            (true, false) => "et_flamethrower_jet",
            (false, false) => "et_flamethrower_jet_classic",
        })
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(HanabiAlphaMode::Add)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(update_drag)
        .update(update_lift)
        .render(ColorOverLifetimeModifier {
            gradient: color_gradient,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size_gradient,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition));

    let asset = if soft || depth_fade.is_some() {
        asset.render(SoftPuffModifier {
            inner: 0.25,
            additive: true,
        })
    } else {
        asset
    };
    if let Some(fade) = depth_fade {
        asset.render(fade)
    } else {
        asset
    }
}

/// Marker component for pooled one-shot `bevy_hanabi` burst emitter entities reused across
/// combat events via [`EffectSpawner::reset`] to avoid GPU slab reallocation churn.
///
/// Tracks `expires_at_secs` so idle burst emitters are hidden by [`tick_ephemeral_vfx`] once
/// their particles expire and restored on [`emit_pooled_burst`] reuse (#371).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum BurstArchetype {
    ExplosionFireball,
    ExplosionEmbers,
    MuzzleFlash,
    ImpactSparks,
    ToolSparks,
    BloodPuff,
    BloodDroplets,
    GibBurst,
    FlamethrowerJet,
    ImpactDust,
    ImpactDirt,
    ImpactWood,
    ImpactSnow,
    ImpactGlass,
    Shockwave,
    BlastSmoke,
    BlastDirt,
    Bubbles,
    WaterSpray,
    WaterColumn,
    WaterMist,
}

impl BurstArchetype {
    const fn ring_capacity(self) -> usize {
        match self {
            Self::ExplosionFireball
            | Self::ExplosionEmbers
            | Self::MuzzleFlash
            | Self::ToolSparks
            | Self::WaterSpray
            | Self::WaterMist => 8,
            Self::WaterColumn => 4,
            Self::ImpactSparks | Self::ImpactDust | Self::Bubbles => 16,
            Self::BloodPuff | Self::BloodDroplets | Self::FlamethrowerJet => 12,
            Self::ImpactDirt | Self::ImpactWood | Self::ImpactSnow | Self::ImpactGlass => 12,
            Self::GibBurst | Self::Shockwave | Self::BlastSmoke | Self::BlastDirt => 6,
        }
    }

    const fn lit_kind(self) -> Option<LitParticleKind> {
        match self {
            Self::BlastSmoke => Some(LitParticleKind::ExplosionSmoke),
            Self::BlastDirt
            | Self::Shockwave
            | Self::ImpactDust
            | Self::ImpactDirt
            | Self::ImpactWood
            | Self::ImpactSnow
            | Self::BloodPuff
            | Self::BloodDroplets
            | Self::GibBurst
            | Self::WaterSpray
            | Self::WaterColumn
            | Self::WaterMist => Some(LitParticleKind::DustOrDebris),
            Self::ExplosionFireball
            | Self::ExplosionEmbers
            | Self::MuzzleFlash
            | Self::ImpactSparks
            | Self::ToolSparks
            | Self::FlamethrowerJet
            | Self::ImpactGlass
            | Self::Bubbles => None,
        }
    }

    const fn sprite(self, sprites: &VfxSpriteTextures) -> Option<&Handle<Image>> {
        match self {
            Self::ExplosionFireball => Some(&sprites.explosion_fire),
            Self::ExplosionEmbers | Self::ImpactSparks | Self::ToolSparks => Some(&sprites.spark),
            Self::BloodPuff | Self::GibBurst => Some(&sprites.blood_cloud),
            Self::BloodDroplets => Some(&sprites.blood_splat),
            Self::ImpactDust
            | Self::ImpactSnow
            | Self::Shockwave
            | Self::BlastSmoke
            | Self::WaterMist => Some(&sprites.smoke_puff),
            Self::ImpactDirt | Self::BlastDirt => Some(&sprites.ground_splash),
            Self::MuzzleFlash
            | Self::FlamethrowerJet
            | Self::ImpactWood
            | Self::ImpactGlass
            | Self::Bubbles
            | Self::WaterSpray
            | Self::WaterColumn => None,
        }
    }

    /// Maximum particle lifetime (with a small margin) before the pooled burst emitter becomes
    /// idle and can be hidden (#371).
    const fn max_lifetime_secs(self) -> f32 {
        match self {
            Self::ExplosionFireball => 1.1,
            Self::ExplosionEmbers => 1.5,
            Self::MuzzleFlash => 0.15,
            Self::ImpactSparks => 0.55,
            Self::ToolSparks => 0.4,
            Self::BloodPuff | Self::BloodDroplets => 0.65,
            Self::GibBurst => 1.25,
            Self::FlamethrowerJet => 0.8,
            Self::ImpactDust => 1.2,
            Self::ImpactDirt => 1.1,
            Self::ImpactWood => 0.9,
            Self::ImpactSnow => 1.3,
            Self::ImpactGlass => 1.0,
            Self::Shockwave => 0.6,
            Self::BlastSmoke => 4.8,
            Self::BlastDirt => 1.85,
            Self::Bubbles => 1.65,
            Self::WaterSpray => 0.9,
            Self::WaterColumn => 1.05,
            Self::WaterMist => 1.0,
        }
    }
}

struct BurstRing {
    entities: Vec<Entity>,
    cursor: usize,
    capacity: usize,
}

impl BurstRing {
    fn new(capacity: usize) -> Self {
        Self {
            entities: Vec::with_capacity(capacity),
            cursor: 0,
            capacity: capacity.max(1),
        }
    }
}

/// Fixed-cap per-archetype ring pool of reusable `bevy_hanabi` [`ParticleEffect`] entities.
#[derive(Default)]
pub struct BurstEffectPool {
    rings: HashMap<BurstArchetype, BurstRing>,
}

impl BurstEffectPool {
    /// Total pooled emitter entities across every archetype ring.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rings.values().map(|r| r.entities.len()).sum()
    }

    /// Returns `true` when no pooled emitter has been spawned yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Empties every ring (map change / disconnect), returning the emitters to despawn so their
    /// GPU particle slabs are released instead of lingering into the next level.
    pub fn drain_entities(&mut self) -> Vec<Entity> {
        self.rings
            .drain()
            .flat_map(|(_, ring)| ring.entities)
            .collect()
    }
}

/// Concurrent ejected brass cap (`cg_brassTime` local entities; ET:Legacy shares one
/// `MAX_LOCAL_ENTITIES = 768` pool and frees the oldest when full).
pub const MAX_SHELL_CASINGS: usize = 128;

/// Concurrent ballistic gib chunk cap (`CG_AllocLocalEntity` shares `MAX_LOCAL_ENTITIES` =
/// 512–768 in W:ET / ET:Legacy; 384 chunks holds ~10 simultaneous gibbed players, each
/// throwing its body-tag chunks plus shredded scraps, across 15–25 s lifetimes).
pub const MAX_GIB_CHUNKS: usize = 384;

/// Concurrent tracer streak cap.
pub const MAX_TRACERS: usize = 64;

/// Fixed-capacity FIFO of live transient VFX entities. Pushing past capacity evicts the oldest
/// entry, mirroring `CG_AllocLocalEntity` freeing the oldest active local entity (#215).
#[derive(Debug, Clone)]
pub struct VfxEntityRing {
    entities: VecDeque<Entity>,
    capacity: usize,
}

impl VfxEntityRing {
    /// Creates an empty ring holding at most `capacity` (minimum 1) live entities.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entities: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Configured maximum number of live entities.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of tracked entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Returns `true` when no entity is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Forgets entities that already despawned on their own (expired lifetimes).
    pub fn retain_alive(&mut self, mut alive: impl FnMut(Entity) -> bool) {
        self.entities.retain(|&e| alive(e));
    }

    /// Tracks `entity` as the newest entry, returning the evicted oldest entry once full.
    pub fn push(&mut self, entity: Entity) -> Option<Entity> {
        let evicted = if self.entities.len() >= self.capacity {
            self.entities.pop_front()
        } else {
            None
        };
        self.entities.push_back(entity);
        evicted
    }

    /// Removes and returns every tracked entity.
    pub fn drain(&mut self) -> Vec<Entity> {
        self.entities.drain(..).collect()
    }
}

/// Fixed-cap rings for unpooled transient combat VFX entity kinds (gibs, smoke plumes, tinted
/// bursts). Tracers and shell casings use dedicated in-place pools ([`TracerPool`],
/// [`ShellCasingPool`]).
#[derive(Debug, Clone)]
pub struct TransientVfxRings {
    pub gib_chunks: VfxEntityRing,
    pub smoke_plumes: VfxEntityRing,
    pub tinted: VfxEntityRing,
}

impl Default for TransientVfxRings {
    fn default() -> Self {
        Self {
            gib_chunks: VfxEntityRing::new(MAX_GIB_CHUNKS),
            smoke_plumes: VfxEntityRing::new(MAX_ACTIVE_SMOKE_PLUMES),
            tinted: VfxEntityRing::new(MAX_TINTED_BURSTS),
        }
    }
}

impl TransientVfxRings {
    fn retain_alive(&mut self, mut alive: impl FnMut(Entity) -> bool) {
        self.gib_chunks.retain_alive(&mut alive);
        self.smoke_plumes.retain_alive(&mut alive);
        self.tinted.retain_alive(&mut alive);
    }

    fn drain_all(&mut self) -> Vec<Entity> {
        let mut all = self.gib_chunks.drain();
        all.extend(self.smoke_plumes.drain());
        all.extend(self.tinted.drain());
        all
    }
}

/// Fixed-cap ring pool of reusable [`TracerBeam`] entities (#340).
#[derive(Debug)]
struct TracerPool {
    entities: Vec<Entity>,
    cursor: usize,
    capacity: usize,
}

impl Default for TracerPool {
    fn default() -> Self {
        Self {
            entities: Vec::with_capacity(MAX_TRACERS),
            cursor: 0,
            capacity: MAX_TRACERS,
        }
    }
}

impl TracerPool {
    fn drain_entities(&mut self) -> Vec<Entity> {
        self.cursor = 0;
        std::mem::take(&mut self.entities)
    }
}

/// Archetype identity for a pooled shell casing entity (matching slots reuse components in place
/// with zero archetype transitions or mesh/child churn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShellArchetypeKey {
    model: BrassModel,
    combat_debris: bool,
    vfs_id: usize,
}

#[derive(Debug, Clone, Copy)]
struct ShellPoolEntry {
    entity: Entity,
    key: ShellArchetypeKey,
}

/// Fixed-cap FIFO pool of reusable shell casing entities capped at [`MAX_SHELL_CASINGS`] (#340).
#[derive(Debug, Default)]
struct ShellCasingPool {
    /// Ordered oldest-to-newest by most recent activation.
    entries: VecDeque<ShellPoolEntry>,
}

impl ShellCasingPool {
    fn drain_entities(&mut self) -> Vec<Entity> {
        self.entries.drain(..).map(|e| e.entity).collect()
    }
}

/// Per-system pooling state of [`handle_spawn_vfx_events`].
#[derive(Default)]
pub struct VfxSpawnState {
    bursts: BurstEffectPool,
    tracers: TracerPool,
    shells: ShellCasingPool,
    rings: TransientVfxRings,
    reset: VfxResetWatch,
    spawned_tracers_this_run: Vec<Entity>,
    spawned_shells_this_run: Vec<Entity>,
    /// Running counter seeding the placement of decorative one-off spawns (splash bubbles).
    decor_seq: u32,
}

type PooledBurstQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static ParticleEffect,
        &'static mut EffectSpawner,
        &'static mut Transform,
        &'static mut PooledBurstEffect,
        &'static mut Visibility,
        Option<&'static mut LocalMuzzleFollow>,
    ),
    (Without<TracerBeam>, Without<PooledShellCasing>),
>;

type TracerPoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut MeshMaterial3d<StandardMaterial>,
        &'static mut TracerFlight,
        &'static mut PooledTracer,
        &'static mut Visibility,
    ),
    (
        With<TracerBeam>,
        Without<PooledBurstEffect>,
        Without<PooledShellCasing>,
    ),
>;

type ShellPoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut Visibility,
        &'static mut ShellCasingPhysics,
        &'static mut EphemeralVfx,
        &'static mut PooledShellCasing,
        Option<&'static mut ExpCombatDebris>,
        Option<&'static mut WorldBounce>,
    ),
    (
        With<PooledShellCasing>,
        Without<PooledBurstEffect>,
        Without<TracerBeam>,
    ),
>;

/// Pushes `entity` into `ring`, despawning the evicted oldest entry when the ring is full.
fn track_capped(commands: &mut Commands, ring: &mut VfxEntityRing, entity: Entity) {
    if let Some(oldest) = ring.push(entity) {
        commands.entity(oldest).try_despawn();
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_pooled_burst(
    commands: &mut Commands,
    pool: &mut BurstEffectPool,
    pooled: &mut PooledBurstQuery<'_, '_>,
    archetype: BurstArchetype,
    handle: Handle<EffectAsset>,
    sprites: &VfxSpriteTextures,
    depth_material: Option<&EffectMaterial>,
    count: f32,
    transform: Transform,
    muzzle_follow: Option<LocalMuzzleFollow>,
    now_secs: f64,
) {
    let settings = SpawnerSettings::once(count.into());
    let expires_at_secs = now_secs + f64::from(archetype.max_lifetime_secs());
    // Deferred so the pooled-reuse fast path avoids allocating `EffectMaterial::images`.
    let build_material = || match (archetype.sprite(sprites), depth_material) {
        (Some(sprite), depth) => Some(VfxSpriteTextures::material(sprite, depth)),
        (None, Some(depth)) => Some(depth.clone()),
        (None, None) => None,
    };
    let ring = pool
        .rings
        .entry(archetype)
        .or_insert_with(|| BurstRing::new(archetype.ring_capacity()));

    if ring.entities.len() < ring.capacity {
        let mut ec = commands.spawn((
            ParticleEffect::new(handle),
            EffectSpawner::new(&settings),
            transform,
            Visibility::Inherited,
            PooledBurstEffect { expires_at_secs },
        ));
        if let Some(follow) = muzzle_follow {
            ec.insert(follow);
        }
        if let Some(material) = build_material() {
            ec.insert(material);
        }
        if depth_material.is_some() {
            ec.insert(SoftDepthParticle);
        }
        if let Some(lit_kind) = archetype.lit_kind() {
            ec.insert((
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(lit_kind),
            ));
        }
        ring.entities.push(ec.id());
        return;
    }

    let slot = ring.cursor;
    ring.cursor = (ring.cursor + 1) % ring.capacity;
    let entity = ring.entities[slot];
    // Same effect asset: restart the pooled emitter in place. A different asset (the
    // `r_expSoftParticles` depth-soft / hard variant or a VFX quality change) gets a fresh
    // entity instead: swapping `ParticleEffect::handle` in place while the deferred
    // `EffectMaterial` insert / remove lands a frame apart let Hanabi dispatch the old
    // pipeline with the new material's bind group (wgpu validation error, client quits).
    if let Ok((pe, mut spawner, mut tf, mut burst, mut vis, existing_follow)) =
        pooled.get_mut(entity)
        && pe.handle == handle
    {
        if spawner.settings != settings {
            spawner.settings = settings;
        }
        spawner.active = true;
        spawner.reset();
        *tf = transform;
        burst.expires_at_secs = expires_at_secs;
        vis.set_if_neq(Visibility::Inherited);
        if let Some(follow) = muzzle_follow {
            if let Some(mut existing) = existing_follow {
                *existing = follow;
            } else {
                commands.entity(entity).insert(follow);
            }
        }
    } else {
        commands.entity(entity).try_despawn();
        let mut ec = commands.spawn((
            ParticleEffect::new(handle),
            EffectSpawner::new(&settings),
            transform,
            Visibility::Inherited,
            PooledBurstEffect { expires_at_secs },
        ));
        if let Some(follow) = muzzle_follow {
            ec.insert(follow);
        }
        if let Some(material) = build_material() {
            ec.insert(material);
        }
        if depth_material.is_some() {
            ec.insert(SoftDepthParticle);
        }
        if let Some(lit_kind) = archetype.lit_kind() {
            ec.insert((
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(lit_kind),
            ));
        }
        ring.entities[slot] = ec.id();
    }
}

fn spawn_tracer_entity(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    velocity: Vec3,
    flight_sec: f32,
) -> Entity {
    commands
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            NotShadowReceiver,
            TracerBeam,
            TracerFlight { velocity },
            PooledTracer {
                remaining_sec: flight_sec,
                active: true,
            },
        ))
        .id()
}

#[allow(clippy::too_many_arguments)]
fn emit_pooled_tracer(
    commands: &mut Commands,
    pool: &mut TracerPool,
    spawned_this_run: &mut Vec<Entity>,
    tracers: &mut TracerPoolQuery<'_, '_>,
    mesh: &Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    velocity: Vec3,
    flight_sec: f32,
) {
    // 1. Prefer an expired (hidden) slot so steady gunfire reuses a small set of entities.
    let len = pool.entities.len();
    for offset in 0..len {
        let idx = (pool.cursor + offset) % len;
        let entity = pool.entities[idx];
        if let Ok((mut tf, mut mat_handle, mut flight, mut pooled, mut vis)) =
            tracers.get_mut(entity)
            && !pooled.active
        {
            *tf = transform;
            if mat_handle.0 != mat {
                mat_handle.0 = mat;
            }
            flight.velocity = velocity;
            pooled.remaining_sec = flight_sec;
            pooled.active = true;
            vis.set_if_neq(Visibility::Inherited);
            pool.cursor = (idx + 1) % len;
            return;
        }
    }

    // 2. Grow lazily up to `pool.capacity`.
    if pool.entities.len() < pool.capacity {
        let entity =
            spawn_tracer_entity(commands, mesh.clone(), mat, transform, velocity, flight_sec);
        pool.entities.push(entity);
        spawned_this_run.push(entity);
        return;
    }

    // 3. Full and all active: reuse the oldest slot in place.
    let slot = pool.cursor;
    pool.cursor = (pool.cursor + 1) % pool.capacity;
    let entity = pool.entities[slot];
    if let Ok((mut tf, mut mat_handle, mut flight, mut pooled, mut vis)) = tracers.get_mut(entity) {
        *tf = transform;
        if mat_handle.0 != mat {
            mat_handle.0 = mat;
        }
        flight.velocity = velocity;
        pooled.remaining_sec = flight_sec;
        pooled.active = true;
        vis.set_if_neq(Visibility::Inherited);
    } else if spawned_this_run.contains(&entity) {
        commands.entity(entity).insert((
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            TracerFlight { velocity },
            PooledTracer {
                remaining_sec: flight_sec,
                active: true,
            },
        ));
    } else {
        commands.entity(entity).try_despawn();
        let fresh =
            spawn_tracer_entity(commands, mesh.clone(), mat, transform, velocity, flight_sec);
        pool.entities[slot] = fresh;
        spawned_this_run.push(fresh);
    }
}

#[allow(clippy::too_many_arguments)]
fn reset_shell_casing_in_place(
    tf: &mut Transform,
    vis: &mut Mut<'_, Visibility>,
    phys: &mut ShellCasingPhysics,
    vfx: &mut EphemeralVfx,
    pooled: &mut PooledShellCasing,
    debris: Option<Mut<'_, ExpCombatDebris>>,
    bounce: Option<Mut<'_, WorldBounce>>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
) {
    *tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
    vis.set_if_neq(Visibility::Inherited);
    phys.velocity = vel;
    phys.angular_velocity = Vec3::new(14.0, 9.0, 18.0);
    vfx.remaining_sec = lifetime;
    pooled.active = true;
    if let Some(mut d) = debris {
        d.bounces_remaining = 3;
    }
    if let Some(mut b) = bounce {
        b.bounces_remaining = 3;
        b.bounce_factor = 0.4;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_shell_casing_entity(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    brass_parts: Option<&crate::render::weapons::ModelParts>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
    combat_debris: bool,
) -> Entity {
    let tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
    let phys = ShellCasingPhysics {
        velocity: vel,
        angular_velocity: Vec3::new(14.0, 9.0, 18.0),
    };
    let vfx = EphemeralVfx {
        remaining_sec: lifetime,
    };
    let pooled = PooledShellCasing { active: true };

    match brass_parts.map(|p| p.as_slice()) {
        Some([(mesh, crate::render::models::ModelMaterial::Standard(mat))]) => {
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
        Some([(mesh, crate::render::models::ModelMaterial::Enhanced(mat))]) => {
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
        Some(parts) if !parts.is_empty() => {
            let root = if combat_debris {
                commands
                    .spawn((
                        tf,
                        Visibility::Inherited,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        tf,
                        Visibility::Inherited,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            };
            for (mesh, material) in parts {
                material
                    .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, root)
                    .insert((NotShadowCaster, NotShadowReceiver));
            }
            root
        }
        _ => {
            let mesh = if combat_debris {
                presets.shell_casing_cylinder_mesh.clone()
            } else {
                presets.shell_casing_mesh.clone()
            };
            let mat = presets.shell_casing_material.clone();
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(mat),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(mat),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_pooled_shell_casing(
    commands: &mut Commands,
    pool: &mut ShellCasingPool,
    spawned_this_run: &mut Vec<Entity>,
    shells: &mut ShellPoolQuery<'_, '_>,
    presets: &VfxEffectPresets,
    brass_parts: Option<&crate::render::weapons::ModelParts>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
    combat_debris: bool,
    vfs_id: usize,
    debris_count: &mut usize,
) {
    let key = ShellArchetypeKey {
        model,
        combat_debris,
        vfs_id,
    };

    // 1. Prefer an expired (hidden) casing slot with the same archetype key.
    if let Some(idx) = pool.entries.iter().position(|entry| {
        entry.key == key
            && shells
                .get(entry.entity)
                .is_ok_and(|(_, _, _, _, pooled, _, _)| !pooled.active)
    }) {
        if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS {
            return;
        }
        let entry = pool.entries.remove(idx).expect("checked index");
        if let Ok((mut tf, mut vis, mut phys, mut vfx, mut pooled, debris, bounce)) =
            shells.get_mut(entry.entity)
        {
            reset_shell_casing_in_place(
                &mut tf,
                &mut vis,
                &mut phys,
                &mut vfx,
                &mut pooled,
                debris,
                bounce,
                pos,
                vel,
                model,
                lifetime,
            );
            pool.entries.push_back(entry);
            if combat_debris {
                *debris_count += 1;
            }
            return;
        }
        commands.entity(entry.entity).try_despawn();
    }

    // 2. Grow lazily up to `MAX_SHELL_CASINGS`.
    if pool.entries.len() < MAX_SHELL_CASINGS {
        if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS {
            return;
        }
        let entity = spawn_shell_casing_entity(
            commands,
            presets,
            brass_parts,
            pos,
            vel,
            model,
            lifetime,
            combat_debris,
        );
        pool.entries.push_back(ShellPoolEntry { entity, key });
        spawned_this_run.push(entity);
        if combat_debris {
            *debris_count += 1;
        }
        return;
    }

    // 3. Full: evict/reuse the oldest casing (FIFO).
    let Some(&oldest) = pool.entries.front() else {
        return;
    };
    let oldest_is_active_debris = oldest.key.combat_debris
        && (spawned_this_run.contains(&oldest.entity)
            || shells
                .get(oldest.entity)
                .is_ok_and(|(_, _, _, _, pooled, _, _)| pooled.active));
    if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS && !oldest_is_active_debris {
        return;
    }

    let oldest = pool.entries.pop_front().expect("checked non-empty");
    if oldest.key == key {
        if let Ok((mut tf, mut vis, mut phys, mut vfx, mut pooled, debris, bounce)) =
            shells.get_mut(oldest.entity)
        {
            let was_active = pooled.active;
            reset_shell_casing_in_place(
                &mut tf,
                &mut vis,
                &mut phys,
                &mut vfx,
                &mut pooled,
                debris,
                bounce,
                pos,
                vel,
                model,
                lifetime,
            );
            pool.entries.push_back(oldest);
            if combat_debris && !was_active {
                *debris_count += 1;
            }
            return;
        }
        if spawned_this_run.contains(&oldest.entity) {
            let tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
            let phys = ShellCasingPhysics {
                velocity: vel,
                angular_velocity: Vec3::new(14.0, 9.0, 18.0),
            };
            let vfx = EphemeralVfx {
                remaining_sec: lifetime,
            };
            if combat_debris {
                commands.entity(oldest.entity).insert((
                    tf,
                    Visibility::Inherited,
                    phys,
                    vfx,
                    PooledShellCasing { active: true },
                    ExpCombatDebris {
                        bounces_remaining: 3,
                    },
                ));
            } else {
                commands.entity(oldest.entity).insert((
                    tf,
                    Visibility::Inherited,
                    phys,
                    vfx,
                    PooledShellCasing { active: true },
                    WorldBounce {
                        bounces_remaining: 3,
                        bounce_factor: 0.4,
                    },
                ));
            }
            pool.entries.push_back(oldest);
            return;
        }
    }

    commands.entity(oldest.entity).try_despawn();
    if oldest_is_active_debris {
        *debris_count = debris_count.saturating_sub(1);
    }
    let entity = spawn_shell_casing_entity(
        commands,
        presets,
        brass_parts,
        pos,
        vel,
        model,
        lifetime,
        combat_debris,
    );
    pool.entries.push_back(ShellPoolEntry { entity, key });
    spawned_this_run.push(entity);
    if combat_debris {
        *debris_count += 1;
    }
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

/// Resolves the muzzle flash dynamic light [`Color`] for `weap` (`cg_weapons.c:2557-2642`):
/// returns `None` when the weapon has no `flashModel` for the perspective, when the muzzle is
/// underwater (`MASK_WATER`), when `cg_muzzleFlash` / `cg_muzzleFlashDlight` disables the light,
/// or when `flashDlightColor` is unset or zero RGB.
#[must_use]
pub fn muzzle_flash_dlight_color(
    weap: &etgold_models::WeaponFile,
    is_first_person: bool,
    cg_muzzle_flash: i32,
    cg_muzzle_flash_dlight: i32,
    underwater: bool,
) -> Option<Color> {
    if !weapon_has_flash_model(weap, is_first_person) || underwater {
        return None;
    }
    if !should_draw_muzzle_flash_dlight(cg_muzzle_flash, cg_muzzle_flash_dlight, is_first_person) {
        return None;
    }
    weap.flash_dlight_color.and_then(sanitize_flash_dlight_rgb)
}

/// Consumes [`SpawnVfxEvent`] messages and spawns Hanabi effects, tracers, shell casings,
/// smoke plumes, and companion combat lights.
///
/// Burst emitters, tracers, and shell casings are pooled in place to eliminate per-shot entity
/// and archetype churn (#340); gib chunks, smoke plumes, and tinted bursts stay in fixed-cap
/// rings. Every pool and ring is cleared on map change or disconnect (#215).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_spawn_vfx_events(
    mut commands: Commands,
    mut events: MessageReader<SpawnVfxEvent>,
    quality: Res<VfxQuality>,
    mut presets: Option<ResMut<VfxEffectPresets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut light_writer: MessageWriter<SpawnCombatLightEvent>,
    gore: Option<Res<GoreSettings>>,
    (visual_lab, render_settings, loaded_map, soft_depth, time): (
        Option<Res<VisualLabConfig>>,
        Option<Res<RenderSettings>>,
        Option<Res<LoadedMapAssets>>,
        Option<Res<SoftParticleDepth>>,
        Option<Res<Time>>,
    ),
    session: Option<Res<ClientGameSession>>,
    mut state: Local<VfxSpawnState>,
    (mut weapons, vfs, brass_cache, anchors, collision, cvars): (
        Option<ResMut<crate::render::weapons::WeaponAssetCache>>,
        Option<Res<crate::render::bsp_loader::MapVfsResource>>,
        Option<Res<super::fragments::BrassModelCache>>,
        Option<Res<crate::render::weapons::MuzzleAnchors>>,
        Option<Res<MapCollision>>,
        Option<Res<crate::ui::CvarStore>>,
    ),
    existing_debris: Query<(), (With<ExpCombatDebris>, Without<PooledShellCasing>)>,
    alive: Query<(), Or<(With<EphemeralVfx>, With<ActiveSmokePlume>)>>,
    gib_rigs: Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    mut pooled: PooledBurstQuery<'_, '_>,
    (mut pooled_tracers, mut pooled_shells): (TracerPoolQuery<'_, '_>, ShellPoolQuery<'_, '_>),
) {
    let state = &mut *state;
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    if state.reset.poll(loaded_map.as_deref(), connected) {
        for entity in state
            .bursts
            .drain_entities()
            .into_iter()
            .chain(state.tracers.drain_entities())
            .chain(state.shells.drain_entities())
            .chain(state.rings.drain_all())
        {
            commands.entity(entity).try_despawn();
        }
    }
    // Spawn commands from the previous run are applied by now, so anything missing from
    // `alive` already expired on its own.
    state.rings.retain_alive(|e| alive.contains(e));
    if events.is_empty() {
        return;
    }

    let burst_pool = &mut state.bursts;
    let tracer_pool = &mut state.tracers;
    let shell_pool = &mut state.shells;
    let rings = &mut state.rings;
    state.spawned_tracers_this_run.clear();
    state.spawned_shells_this_run.clear();
    let spawned_tracers_this_run = &mut state.spawned_tracers_this_run;
    let spawned_shells_this_run = &mut state.spawned_shells_this_run;
    let decor_seq = &mut state.decor_seq;

    let gore = gore.map(|g| *g).unwrap_or_default();
    let Some(presets) = presets.as_deref_mut() else {
        // Drain messages even before startup presets exist so nothing piles up.
        events.clear();
        return;
    };
    let preset = render_settings
        .as_deref()
        .map_or(VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let eff_vl = visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(preset, map_name))
        .unwrap_or_default();
    let eff_quality = if eff_vl.soft_particles && *quality == VfxQuality::Classic {
        VfxQuality::Enhanced
    } else {
        *quality
    };
    // `#200`: real scene-depth soft fading on every quality once the depth copy exists.
    let depth_material = soft_depth
        .as_deref()
        .filter(|_| eff_vl.soft_particles)
        .and_then(SoftParticleDepth::material);
    let mut debris_count = if eff_vl.combat_debris {
        existing_debris.iter().count()
            + pooled_shells
                .iter()
                .filter(|(_, _, _, _, pooled, debris, _)| pooled.active && debris.is_some())
                .count()
    } else {
        0
    };
    let brass_cache = brass_cache.as_deref();
    let brass_vfs_id = brass_cache.map_or(0, super::fragments::BrassModelCache::vfs_id);
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);

    for event in events.read() {
        match event {
            SpawnVfxEvent::Explosion { pos, radius, kind } => {
                let scale = (*radius / 128.0).clamp(0.45, 3.0) * kind.scale_factor();
                let fireball_count = scaled_burst_count(72.0, *quality, 256);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::ExplosionFireball,
                    if depth_material.is_some() {
                        presets.explosion_fireball_soft_depth.clone()
                    } else {
                        presets.fireball_for(eff_quality)
                    },
                    &presets.sprites,
                    depth_material.as_ref(),
                    fireball_count,
                    Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                    None,
                    now_secs,
                );
                if *quality != VfxQuality::Classic
                    || matches!(
                        kind,
                        ExplosionKind::Dynamite
                            | ExplosionKind::Artillery
                            | ExplosionKind::Airstrike
                    )
                {
                    let ember_count = scaled_burst_count(96.0, *quality, 256);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::ExplosionEmbers,
                        presets.explosion_embers.clone(),
                        &presets.sprites,
                        None,
                        ember_count,
                        Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                        None,
                        now_secs,
                    );
                }
                // Layered blast stages (`CG_MissileHitWall` impact particles): heavy ordnance
                // throws a dusty shockwave ring, a dirt geyser and a lingering dark smoke
                // column; grenades get a lighter smoke / dirt kick outside Classic.
                if kind.is_major() || *quality != VfxQuality::Classic {
                    let weight = if kind.is_major() { 1.0 } else { 0.45 };
                    let tf = Transform::from_translation(*pos).with_scale(Vec3::splat(scale));
                    let mut stages = vec![
                        (
                            BurstArchetype::BlastSmoke,
                            if depth_material.is_some() {
                                presets.fx.blast_smoke_soft_depth.clone()
                            } else {
                                presets.fx.blast_smoke.clone()
                            },
                            depth_material.as_ref(),
                            scaled_burst_count(24.0 * weight, *quality, 64),
                        ),
                        (
                            BurstArchetype::BlastDirt,
                            presets.fx.blast_dirt.clone(),
                            None,
                            scaled_burst_count(64.0 * weight, *quality, 128),
                        ),
                    ];
                    if kind.is_major() {
                        stages.push((
                            BurstArchetype::Shockwave,
                            presets.fx.shockwave.clone(),
                            None,
                            scaled_burst_count(56.0, *quality, 96),
                        ));
                    }
                    for (archetype, handle, mat, count) in stages {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            archetype,
                            handle,
                            &presets.sprites,
                            mat,
                            count,
                            tf,
                            None,
                            now_secs,
                        );
                    }
                }
                light_writer.write(SpawnCombatLightEvent {
                    pos: *pos + Vec3::new(0.0, 12.0, 0.0),
                    color: kind.light_color(),
                    intensity: kind.light_intensity(),
                    range: kind.light_range().max(*radius * 2.0),
                    duration_sec: EXPLOSION_DECAY_SEC,
                    kind: CombatLightKind::Explosion,
                });
            }
            SpawnVfxEvent::MuzzleFlash {
                pos,
                dir,
                weapon_id,
                follow_local_muzzle,
            } => {
                // Defense-in-depth: non-firearm tools (including `WP_PLIERS`, which only emits
                // `ToolSparks` via `vfx::routing` during an active interaction) never emit gunfire
                // flashes or dynamic muzzle lights.
                if crate::vfx::routing::is_non_firearm_weapon(*weapon_id) {
                    continue;
                }
                let cg_muzzle_flash = cvars
                    .as_deref()
                    .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
                    .unwrap_or(1);
                let cg_muzzle_flash_dlight = cvars
                    .as_deref()
                    .and_then(|c| c.0.get_i32("cg_muzzleFlashDlight"))
                    .unwrap_or(0);
                // `CG_AddPlayerWeapon` (`cg_weapons.c:2557-2642`): weapons without `flashModel`
                // (silenced / flashless weapons) emit neither flash sprites nor dlights, and
                // missing / zero `flashDlightColor` never falls back to bright orange (#396).
                let (has_flash_model, raw_dlight_color) = if *weapon_id == 0 {
                    // Mounted stationary / tank MG42 (`cg_weapons.c:1407, 1460`).
                    (true, Some([1.0, 0.6, 0.23]))
                } else if let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref()) {
                    cache.sync_vfs(&vfs.vfs);
                    let weap = cache.weapon(&vfs.vfs, i32::from(*weapon_id));
                    (
                        weapon_has_flash_model(&weap.file, *follow_local_muzzle),
                        weap.file.flash_dlight_color,
                    )
                } else {
                    let fallback =
                        crate::render::weapons::fallback_weapon_file(i32::from(*weapon_id));
                    (
                        weapon_has_flash_model(&fallback, *follow_local_muzzle),
                        fallback.flash_dlight_color,
                    )
                };
                if !has_flash_model {
                    continue;
                }
                let (spawn_pos, spawn_dir) = if *follow_local_muzzle
                    && let Some(live) = anchors
                        .as_deref()
                        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
                {
                    live
                } else {
                    (*pos, *dir)
                };
                let forward = spawn_dir.normalize_or(Vec3::Z);
                if should_draw_muzzle_flash(cg_muzzle_flash, *follow_local_muzzle) {
                    let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                    let flash_count = scaled_burst_count(18.0, *quality, 64);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::MuzzleFlash,
                        presets.muzzle_flash_for(*quality),
                        &presets.sprites,
                        None,
                        flash_count,
                        Transform::from_translation(spawn_pos).with_rotation(rot),
                        Some(LocalMuzzleFollow {
                            active: *follow_local_muzzle,
                            remaining_sec: if *follow_local_muzzle { 0.15 } else { 0.0 },
                        }),
                        now_secs,
                    );
                }
                let underwater = collision
                    .as_deref()
                    .and_then(|c| c.clip.as_deref())
                    .is_some_and(|clip| {
                        clip.point_contents(bevy_to_et_pos(spawn_pos), 0)
                            & etgold_physics::contents::MASK_WATER
                            != 0
                    });
                if !underwater
                    && should_draw_muzzle_flash_dlight(
                        cg_muzzle_flash,
                        cg_muzzle_flash_dlight,
                        *follow_local_muzzle,
                    )
                    && let Some(flash_color) = raw_dlight_color.and_then(sanitize_flash_dlight_rgb)
                {
                    light_writer.write(SpawnCombatLightEvent {
                        pos: spawn_pos + forward * 8.0,
                        color: flash_color,
                        intensity: 45_000.0,
                        range: 140.0,
                        duration_sec: MUZZLE_FLASH_DECAY_SEC,
                        kind: CombatLightKind::MuzzleFlash,
                    });
                }
            }
            SpawnVfxEvent::ToolSparks { pos, normal } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::ToolSparks,
                    presets.tool_sparks.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(7.0, *quality, 32),
                    Transform::from_translation(*pos).with_rotation(rot),
                    None,
                    now_secs,
                );
            }
            SpawnVfxEvent::MeleeImpact {
                pos,
                normal,
                surface,
            } => {
                // `melee.particle` (`CG_ParticleImpactSmokePuff` + `CG_AddBulletParticles` at
                // speed 20, count 3..8): tiny low-energy dust puff, optional delicate sparks on
                // metal, never an explosion, 3D debris burst, or dynamic light.
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                match surface {
                    ImpactSurface::Flesh => {}
                    ImpactSurface::Metal => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ToolSparks,
                            presets.tool_sparks.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.55)),
                            None,
                            now_secs,
                        );
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(2.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.4)),
                            None,
                            now_secs,
                        );
                    }
                    ImpactSurface::Snow => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactSnow,
                            presets.fx.impact_snow.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.45)),
                            None,
                            now_secs,
                        );
                    }
                    ImpactSurface::Stone
                    | ImpactSurface::Dirt
                    | ImpactSurface::Wood
                    | ImpactSurface::Glass
                    | ImpactSurface::Carpet => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.45)),
                            None,
                            now_secs,
                        );
                    }
                }
            }
            SpawnVfxEvent::ImpactSparks {
                pos,
                normal,
                surface,
            } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                if *surface == ImpactSurface::Flesh {
                    if !gore.blood_puff_enabled() {
                        continue;
                    }
                    let tf = Transform::from_translation(*pos).with_rotation(rot);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::BloodPuff,
                        presets.blood_puff_for(*quality),
                        &presets.sprites,
                        None,
                        scaled_burst_count(18.0, *quality, 96),
                        tf,
                        None,
                        now_secs,
                    );
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::BloodDroplets,
                        presets.blood_droplets.clone(),
                        &presets.sprites,
                        None,
                        scaled_burst_count(22.0, *quality, 128),
                        tf,
                        None,
                        now_secs,
                    );
                    continue;
                }
                // Surface-matched impact particles (`CG_AddCommonImpact` per sound surface):
                // only metal sparks; stone puffs dust, wood splinters, dirt throws clods,
                // snow puffs white, glass shatters.
                for (archetype, handle, base) in impact_bursts(&presets.fx, presets, *surface) {
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        archetype,
                        handle,
                        &presets.sprites,
                        None,
                        scaled_burst_count(base, *quality, 96),
                        Transform::from_translation(*pos).with_rotation(rot),
                        None,
                        now_secs,
                    );
                }
                // #200 Surface-matched 3D impact debris bursts (wood splinters, stone chips, snow).
                if eff_vl.combat_debris && debris_count < MAX_EXP_COMBAT_DEBRIS {
                    let (mesh, mat, chips) = match surface {
                        ImpactSurface::Wood => (
                            presets.debris_wood_mesh.clone(),
                            presets.debris_wood_material.clone(),
                            3usize,
                        ),
                        ImpactSurface::Snow => (
                            presets.debris_stone_mesh.clone(),
                            presets.debris_snow_material.clone(),
                            3usize,
                        ),
                        ImpactSurface::Stone
                        | ImpactSurface::Metal
                        | ImpactSurface::Glass
                        | ImpactSurface::Dirt
                        | ImpactSurface::Carpet => (
                            presets.debris_stone_mesh.clone(),
                            presets.debris_stone_material.clone(),
                            2usize,
                        ),
                        ImpactSurface::Flesh => unreachable!(),
                    };
                    let tangent = if up.y.abs() < 0.9 {
                        up.cross(Vec3::Y).normalize_or(Vec3::X)
                    } else {
                        up.cross(Vec3::X).normalize_or(Vec3::Z)
                    };
                    let bitangent = up.cross(tangent).normalize_or(Vec3::Z);
                    for i in 0..chips {
                        if debris_count >= MAX_EXP_COMBAT_DEBRIS {
                            break;
                        }
                        let a = (i as f32) * std::f32::consts::TAU / (chips as f32) + pos.x * 0.1;
                        let spread =
                            (tangent * a.cos() + bitangent * a.sin()) * (55.0 + i as f32 * 18.0);
                        let vel = up * (95.0 + i as f32 * 24.0) + spread;
                        commands.spawn((
                            Mesh3d(mesh.clone()),
                            MeshMaterial3d(mat.clone()),
                            Transform::from_translation(*pos + up * 1.5),
                            NotShadowCaster,
                            NotShadowReceiver,
                            ShellCasingPhysics {
                                velocity: vel,
                                angular_velocity: Vec3::new(11.0, 8.0 + i as f32 * 2.0, 14.0),
                            },
                            ExpCombatDebris {
                                bounces_remaining: 2,
                            },
                            EphemeralVfx { remaining_sec: 1.1 },
                        ));
                        debris_count += 1;
                    }
                }
            }
            SpawnVfxEvent::BloodPuff { pos, normal, scale } => {
                if !gore.blood_puff_enabled() {
                    continue;
                }
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.4, 2.5);
                let tf = Transform::from_translation(*pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(s));
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::BloodPuff,
                    presets.blood_puff_for(*quality),
                    &presets.sprites,
                    None,
                    scaled_burst_count(18.0, *quality, 96),
                    tf,
                    None,
                    now_secs,
                );
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::BloodDroplets,
                    presets.blood_droplets.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(22.0, *quality, 128),
                    tf,
                    None,
                    now_secs,
                );
            }
            SpawnVfxEvent::GibBurst { pos, normal, scale } => {
                if !gore.gibs_enabled() {
                    continue;
                }
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.5, 2.5);
                let tf = Transform::from_translation(*pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(s));
                emit_gore_spray(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    presets,
                    *quality,
                    tf,
                    now_secs,
                );

                // `CG_GibPlayer`: the gibbed character's `.gibs` models from its body tags,
                // falling back to the stock `models/gibs/*.md3` (`.mdc`) set whenever the dead
                // player's rig is already gone or carries no `.gibs` file; `FragmentModel` keeps
                // the matte placeholder chunk only if the VFS has no gib models at all.
                let fallback_models: Vec<String> = super::fragments::STOCK_GIB_MODELS
                    .iter()
                    .map(|p| (*p).to_owned())
                    .collect();
                let models: &[String] = nearest_gib_models(&gib_rigs, *pos)
                    .filter(|m| !m.is_empty())
                    .unwrap_or(&fallback_models);
                let mut seed = (pos.x.abs() * 13.7 + pos.z.abs() * 5.3).to_bits();
                let launched: Vec<PlayerGibChunk> = super::fragments::launch_character_gibs(
                    models,
                    bevy_to_et_pos(*pos),
                    bevy_to_et_pos(up),
                    || super::routing::next_roll(&mut seed),
                )
                .into_iter()
                .enumerate()
                .map(|(i, (model, p, v))| PlayerGibChunk {
                    model,
                    pos: super::et_pos_to_bevy(p),
                    rotation: Quat::IDENTITY,
                    velocity: super::et_dir_to_bevy(v),
                    angular_velocity: super::fragments::gib_angular_velocity_bevy(|| {
                        let _ = super::routing::next_roll(&mut seed);
                        seed
                    }),
                    lifetime_sec: gib_lifetime_secs(i),
                    scale: super::fragments::GORE_CHUNK_SCALE,
                })
                .collect();
                for chunk in launched {
                    spawn_gib_chunk(&mut commands, presets, rings, &chunk, false);
                }
            }
            SpawnVfxEvent::PlayerGibs { chunks, on_fire } => {
                if !gore.gibs_enabled() {
                    continue;
                }
                // A thick cloud of blood and arterial spray bursting out of the body's centre,
                // thrown along the average chunk flight direction.
                if !chunks.is_empty() {
                    let n = chunks.len() as f32;
                    let center = chunks.iter().map(|c| c.pos).sum::<Vec3>() / n;
                    let up =
                        (chunks.iter().map(|c| c.velocity).sum::<Vec3>() / n).normalize_or(Vec3::Y);
                    let tf = Transform::from_translation(center)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Y, up))
                        .with_scale(Vec3::splat(GIB_SPRAY_SCALE));
                    emit_gore_spray(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        presets,
                        *quality,
                        tf,
                        now_secs,
                    );
                }
                for chunk in chunks {
                    spawn_gib_chunk(&mut commands, presets, rings, chunk, *on_fire);
                }
            }
            SpawnVfxEvent::FlamethrowerJet {
                pos,
                dir,
                follow_local_muzzle,
            } => {
                let (spawn_pos, spawn_dir) = if *follow_local_muzzle
                    && let Some(live) = anchors
                        .as_deref()
                        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
                {
                    live
                } else {
                    (*pos, *dir)
                };
                let forward = spawn_dir.normalize_or(Vec3::Z);
                let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                let count = scaled_burst_count(22.0, *quality, 128);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::FlamethrowerJet,
                    if depth_material.is_some() {
                        presets.flamethrower_jet_soft_depth.clone()
                    } else {
                        presets.flamethrower_for(*quality)
                    },
                    &presets.sprites,
                    depth_material.as_ref(),
                    count,
                    Transform::from_translation(spawn_pos).with_rotation(rot),
                    Some(LocalMuzzleFollow {
                        active: *follow_local_muzzle,
                        remaining_sec: if *follow_local_muzzle { 0.05 } else { 0.0 },
                    }),
                    now_secs,
                );
                light_writer.write(SpawnCombatLightEvent {
                    pos: spawn_pos + forward * 32.0,
                    color: Color::srgb(1.0, 0.52, 0.14),
                    intensity: 85_000.0,
                    range: 200.0,
                    duration_sec: FLAMETHROWER_DECAY_SEC,
                    kind: CombatLightKind::Flamethrower,
                });
            }
            SpawnVfxEvent::ShellCasing { pos, vel, model } => {
                let Some(brass_secs) = gore.brass_lifetime_secs() else {
                    continue;
                };
                // Spread the lifetimes like `random()` without a shared RNG.
                let roll = (pos.x.abs() * 7.31 + pos.z.abs() * 3.17).fract();
                let lifetime = model.lifetime_secs(brass_secs, roll);
                // `cg_brassTime > 0` ejects brass on every preset (Classic included).
                let brass_parts = brass_cache.and_then(|cache| cache.parts(*model));
                emit_pooled_shell_casing(
                    &mut commands,
                    shell_pool,
                    spawned_shells_this_run,
                    &mut pooled_shells,
                    presets,
                    brass_parts,
                    *pos,
                    *vel,
                    *model,
                    lifetime,
                    eff_vl.combat_debris,
                    brass_vfs_id,
                    &mut debris_count,
                );
            }
            SpawnVfxEvent::SmokePlume {
                pos,
                radius,
                duration_sec,
                kind,
            } => {
                let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
                let plume = spawn_smoke_plume_with(
                    &mut commands,
                    presets,
                    *quality,
                    *pos,
                    *radius,
                    *duration_sec,
                    *kind,
                    smoke_pvs_cluster(bsp, *pos, *radius, *kind),
                    depth_material.as_ref(),
                );
                track_capped(&mut commands, &mut rings.smoke_plumes, plume);
            }
            SpawnVfxEvent::Tracer { start, end, color } => {
                let delta = *end - *start;
                let length = delta.length();
                if length <= 1e-3 {
                    continue;
                }
                let dir = delta / length;
                // `CG_SpawnTracer`: a `cg_tracerLength` streak flying at `cg_tracerSpeed`;
                // paths too short for a streak keep the instant full-length beam.
                let (streak, flight_sec, velocity) = match gore.tracer_flight(length) {
                    Some((streak, secs)) => (streak, secs, dir * gore.tracer_speed),
                    None => (length, 0.05, Vec3::ZERO),
                };
                let midpoint = *start + dir * (streak * 0.5);
                let width = (gore.tracer_width / 0.8).max(0.05);
                let rot = Quat::from_rotation_arc(Vec3::Z, dir);
                let mat = presets
                    .tracer_materials
                    .get_or_insert(*color, &mut materials);
                let transform = Transform::from_translation(midpoint)
                    .with_rotation(rot)
                    .with_scale(Vec3::new(width, width, streak));
                emit_pooled_tracer(
                    &mut commands,
                    tracer_pool,
                    spawned_tracers_this_run,
                    &mut pooled_tracers,
                    &presets.tracer_mesh,
                    mat,
                    transform,
                    velocity,
                    flight_sec,
                );
            }
            SpawnVfxEvent::SmokePuff {
                pos,
                drift,
                radius,
                color,
                duration_sec,
            } => {
                let life = duration_sec.clamp(0.2, 10.0);
                let props = EffectProperties::default().with_properties([
                    ("tint".to_owned(), tint_value(*color).into()),
                    ("size".to_owned(), radius.clamp(2.0, 256.0).into()),
                    ("drift".to_owned(), (*drift).into()),
                    ("life".to_owned(), life.into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    if depth_material.is_some() {
                        presets.fx.smoke_puff_soft_depth.clone()
                    } else {
                        presets.fx.smoke_puff.clone()
                    },
                    Some(&presets.sprites.smoke_puff),
                    depth_material.as_ref(),
                    scaled_burst_count(6.0, *quality, 48),
                    Transform::from_translation(*pos),
                    props,
                    life * 1.25 + 0.1,
                    Some(LitParticleKind::DustOrDebris),
                );
            }
            SpawnVfxEvent::Debris {
                pos,
                normal,
                color,
                scale,
            } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.5, 3.0);
                let chunks = EffectProperties::default().with_properties([
                    ("tint".to_owned(), tint_value(*color).into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    presets.fx.debris_tinted.clone(),
                    Some(&presets.sprites.ground_splash),
                    None,
                    scaled_burst_count(14.0 * s, *quality, 96),
                    Transform::from_translation(*pos).with_rotation(rot),
                    chunks,
                    1.8,
                    Some(LitParticleKind::DustOrDebris),
                );
                let dust = color.to_srgba().mix(&Srgba::new(0.7, 0.68, 0.64, 1.0), 0.5);
                let puff = EffectProperties::default().with_properties([
                    (
                        "tint".to_owned(),
                        tint_value(Color::Srgba(dust.with_alpha(0.6))).into(),
                    ),
                    ("size".to_owned(), (18.0 * s).into()),
                    ("drift".to_owned(), (up * 12.0).into()),
                    ("life".to_owned(), 1.6_f32.into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    if depth_material.is_some() {
                        presets.fx.smoke_puff_soft_depth.clone()
                    } else {
                        presets.fx.smoke_puff.clone()
                    },
                    Some(&presets.sprites.smoke_puff),
                    depth_material.as_ref(),
                    scaled_burst_count(5.0, *quality, 48),
                    Transform::from_translation(*pos),
                    puff,
                    2.2,
                    Some(LitParticleKind::DustOrDebris),
                );
            }
            SpawnVfxEvent::BubbleTrail { start, end } => {
                let delta = *end - *start;
                let steps = ((delta.length() / 48.0).ceil() as usize).clamp(1, 8);
                for i in 0..steps {
                    let t = (i as f32 + 0.5) / steps as f32;
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::Bubbles,
                        presets.fx.bubbles.clone(),
                        &presets.sprites,
                        None,
                        scaled_burst_count(3.0, *quality, 16),
                        Transform::from_translation(*start + delta * t),
                        None,
                        now_secs,
                    );
                }
            }
            SpawnVfxEvent::WaterSplash {
                pos,
                vel,
                intensity,
                exit,
                around_viewer,
            } => {
                if !pos.is_finite() {
                    continue;
                }
                let k = if intensity.is_finite() {
                    intensity.clamp(0.1, 2.0)
                } else {
                    0.5
                };
                // The crown leans the way the body is travelling (more so on the way out,
                // when the body drags the water along with it).
                let travel = if vel.is_finite() {
                    Vec3::new(vel.x, 0.0, vel.z)
                } else {
                    Vec3::ZERO
                };
                let lean = (travel / 700.0).clamp_length_max(if *exit { 0.55 } else { 0.4 });
                let rot = Quat::from_rotation_arc(Vec3::Y, (Vec3::Y + lean).normalize_or(Vec3::Y));
                let surface = Transform::from_translation(*pos + Vec3::Y);
                let (spray_count, spray_scale, mist_count) = if *exit {
                    (8.0 + 14.0 * k, 0.4 + 0.3 * k, 1.0 + 3.0 * k)
                } else {
                    (16.0 + 44.0 * k, 0.55 + 0.5 * k, 2.0 + 5.0 * k)
                };
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::WaterSpray,
                    presets.fx.water_spray.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(spray_count, *quality, 256),
                    surface
                        .with_rotation(rot)
                        .with_scale(Vec3::splat(spray_scale)),
                    None,
                    now_secs,
                );
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::WaterMist,
                    presets.fx.water_mist.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(mist_count, *quality, 64),
                    surface.with_scale(Vec3::splat(0.6 + 0.5 * k)),
                    None,
                    now_secs,
                );
                if *exit {
                    continue;
                }
                // Hard entries close the cavity behind the body: a jet rebounds straight up.
                if k >= 0.75 && !*around_viewer {
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::WaterColumn,
                        presets.fx.water_column.clone(),
                        &presets.sprites,
                        None,
                        scaled_burst_count(4.0 + 9.0 * k, *quality, 96),
                        surface.with_scale(Vec3::splat(0.5 + 0.45 * k)),
                        None,
                        now_secs,
                    );
                }
                // Air dragged under with the body rises back as bubbles; they pop at the
                // surface (and at once where the water is too shallow to hold them).
                if k >= 0.5 {
                    let bubbles = scaled_burst_count(3.0 + 7.0 * k, *quality, 24) as u32;
                    for _ in 0..bubbles {
                        *decor_seq = decor_seq.wrapping_add(1);
                        let (h1, h2, h3) = hash3(*decor_seq);
                        let angle = h1 * std::f32::consts::TAU;
                        let ring = (3.0 + 13.0 * h2) * (0.6 + 0.4 * k);
                        let depth = 6.0 + h3 * (12.0 + 26.0 * k);
                        let at = *pos + Vec3::new(angle.cos() * ring, -depth, angle.sin() * ring);
                        commands.spawn((
                            Mesh3d(presets.bubble_mesh.clone()),
                            MeshMaterial3d(presets.bubble_material.clone()),
                            Transform::from_translation(at)
                                .with_scale(Vec3::splat(0.35 + 0.6 * h2)),
                            NotShadowCaster,
                            NotShadowReceiver,
                            UnderwaterBubble {
                                rise_speed: 26.0 + 26.0 * h1,
                                wobble_phase: angle,
                                wobble_amp: 5.0 + 5.0 * h3,
                            },
                            EphemeralVfx {
                                remaining_sec: 0.7 + 0.9 * h2,
                            },
                        ));
                    }
                }
            }
            SpawnVfxEvent::WaterDrips {
                pos,
                vel,
                follow,
                offset,
                duration_sec,
                rate,
            } => {
                let at = *pos + *offset;
                if !at.is_finite() {
                    continue;
                }
                let duration = if duration_sec.is_finite() {
                    duration_sec.clamp(0.2, 4.0)
                } else {
                    1.0
                };
                let rate = if rate.is_finite() {
                    rate.clamp(2.0, 60.0)
                } else {
                    20.0
                };
                let props = EffectProperties::default().with_properties([
                    ("drift".to_owned(), drip_drift(*vel).into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                // One cycle shedding the whole count evenly over `duration`.
                let spawner = SpawnerSettings::new(
                    scaled_burst_count(rate * duration, *quality, 128).into(),
                    duration.into(),
                    duration.into(),
                    1,
                );
                let mut ec = commands.spawn((
                    ParticleEffect::new(presets.fx.water_drips.clone()),
                    EffectSpawner::new(&spawner),
                    props,
                    Transform::from_translation(at).with_scale(Vec3::new(
                        1.0,
                        DRIP_VOLUME_STRETCH,
                        1.0,
                    )),
                    EphemeralVfx {
                        remaining_sec: duration + 0.7,
                    },
                    LitParticleEmitter::new(LitParticleKind::DustOrDebris),
                ));
                if let Some(entity_num) = follow {
                    ec.insert(FollowPlayerVfx {
                        entity_num: *entity_num,
                        offset: *offset,
                    });
                }
                let entity = ec.id();
                track_capped(&mut commands, &mut rings.tinted, entity);
            }
            // Presentation-only hook for `vfx::seasonal`; stock ET draws nothing on a pickup.
            SpawnVfxEvent::ItemPickup { .. } => {}
        }
    }
}

/// Moves [`FollowPlayerVfx`] emitters with the player they ride (the predicted local player or
/// an interpolated remote one) and hands their drips the player's current velocity. An emitter
/// whose player left the snapshot stays where it was.
pub fn follow_player_vfx_system(
    session: Option<Res<ClientGameSession>>,
    mut followers: Query<(
        &FollowPlayerVfx,
        &mut Transform,
        Option<&mut EffectProperties>,
    )>,
) {
    if followers.is_empty() {
        return;
    }
    let Some(session) = session.as_deref() else {
        return;
    };
    let ps = session.cgame.prediction.predicted_player_state();
    let entities = session.cgame.interpolated_entities();
    for (follow, mut tf, props) in &mut followers {
        let (origin, velocity) = if follow.entity_num == ps.client_num {
            (ps.origin, ps.velocity)
        } else if let Some(ent) = entities.iter().find(|e| e.number == follow.entity_num) {
            (ent.origin, ent.velocity)
        } else {
            continue;
        };
        let pos = crate::vfx::et_pos_to_bevy(origin) + follow.offset;
        if !pos.is_finite() {
            continue;
        }
        if tf.translation != pos {
            tf.translation = pos;
        }
        if let Some(props) = props {
            let drift = drip_drift(crate::vfx::et_dir_to_bevy(velocity));
            let _ = EffectProperties::set_if_changed(props, "drift", drift.into());
        }
    }
}

/// Scale of the central gore cloud thrown when a player is gibbed (`EV_GIB_PLAYER`).
const GIB_SPRAY_SCALE: f32 = 1.8;

/// Emits the gib gore cloud plus a dense arterial droplet spray at `tf`.
fn emit_gore_spray(
    commands: &mut Commands,
    burst_pool: &mut BurstEffectPool,
    pooled: &mut PooledBurstQuery<'_, '_>,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    tf: Transform,
    now_secs: f64,
) {
    emit_pooled_burst(
        commands,
        burst_pool,
        pooled,
        BurstArchetype::GibBurst,
        presets.gib_burst_for(quality),
        &presets.sprites,
        None,
        scaled_burst_count(GIB_BURST_COUNT, quality, GIB_BURST_CAPACITY),
        tf,
        None,
        now_secs,
    );
    emit_pooled_burst(
        commands,
        burst_pool,
        pooled,
        BurstArchetype::BloodDroplets,
        presets.blood_droplets.clone(),
        &presets.sprites,
        None,
        scaled_burst_count(GIB_DROPLET_COUNT, quality, 128),
        tf,
        None,
        now_secs,
    );
}

/// Spawns one ballistic gib chunk (`CG_LaunchGib`) tracked by `rings.gib_chunks`.
fn spawn_gib_chunk(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    rings: &mut TransientVfxRings,
    chunk: &PlayerGibChunk,
    on_fire: bool,
) {
    let mut ec = commands.spawn((
        Mesh3d(presets.gib_chunk_mesh.clone()),
        MeshMaterial3d(presets.gib_chunk_material.clone()),
        Transform::from_translation(chunk.pos)
            .with_rotation(chunk.rotation)
            .with_scale(Vec3::splat(chunk.scale.clamp(0.1, 4.0))),
        NotShadowCaster,
        ShellCasingPhysics {
            velocity: chunk.velocity,
            angular_velocity: chunk.angular_velocity,
        },
        WorldBounce {
            bounces_remaining: 3,
            bounce_factor: 0.35,
        },
        GibChunk::default(),
        EphemeralVfx {
            remaining_sec: chunk.lifetime_sec,
        },
        super::fragments::FragmentFade::new(super::fragments::FRAGMENT_FADE_SECS),
        super::fragments::FragmentModel {
            path: chunk.model.clone(),
            skin: None,
        },
    ));
    ec.with_children(|child| {
        child.spawn((
            GibBloodTrail,
            ParticleEffect::new(presets.fx.blood_trail.clone()),
            EffectMaterial {
                images: vec![presets.sprites.blood_splat.clone()],
            },
            EffectSpawner::new(&SpawnerSettings::rate(64.0.into())),
            EffectProperties::default()
                .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
            LitParticleEmitter::new(LitParticleKind::DustOrDebris),
            Transform::default(),
        ));
        if on_fire {
            child.spawn((
                ParticleEffect::new(presets.fx.fire.clone()),
                EffectSpawner::new(&SpawnerSettings::rate(18.0.into())),
                EffectProperties::default().with_properties([
                    ("size".to_owned(), 10.0_f32.into()),
                    ("drift".to_owned(), Vec3::ZERO.into()),
                ]),
                Transform::default(),
            ));
        }
    });
    let entity = ec.id();
    track_capped(commands, &mut rings.gib_chunks, entity);
}

/// Gib chunk lifetime (`CG_LaunchGib`: `endTime = startTime + 20000 + crandom() * 5000`,
/// `15..=25` s), spread deterministically per chunk for non-RNG callers.
#[must_use]
pub fn gib_lifetime_secs(index: usize) -> f32 {
    15.0 + ((index * 3) % 11) as f32
}

/// `character->gibModels` of the character rig nearest to a gib burst at `pos` (Bevy space,
/// within 96 units), if its `.char` has a `.gibs` file.
fn nearest_gib_models<'a>(
    rigs: &'a Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    pos: Vec3,
) -> Option<&'a [String]> {
    rigs.iter()
        .map(|(rig, tf)| (rig, tf.translation().distance_squared(pos)))
        .filter(|(rig, d)| *d < 96.0 * 96.0 && !rig.character.gib_models.is_empty())
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(rig, _)| rig.character.gib_models.as_slice())
}

/// Pooled bursts for a non-flesh bullet impact on `surface` (`(archetype, effect, base count)`).
fn impact_bursts(
    fx: &EffectLibrary,
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
) -> Vec<(BurstArchetype, Handle<EffectAsset>, f32)> {
    let dust = |n: f32| (BurstArchetype::ImpactDust, fx.impact_dust.clone(), n);
    match surface {
        ImpactSurface::Metal => vec![
            (
                BurstArchetype::ImpactSparks,
                presets.impact_sparks.clone(),
                28.0,
            ),
            dust(4.0),
        ],
        ImpactSurface::Stone | ImpactSurface::Flesh => vec![dust(10.0)],
        ImpactSurface::Wood => vec![
            (BurstArchetype::ImpactWood, fx.impact_wood.clone(), 10.0),
            dust(4.0),
        ],
        ImpactSurface::Dirt => vec![
            (BurstArchetype::ImpactDirt, fx.impact_dirt.clone(), 12.0),
            dust(6.0),
        ],
        ImpactSurface::Snow => vec![(BurstArchetype::ImpactSnow, fx.impact_snow.clone(), 12.0)],
        ImpactSurface::Glass => vec![(BurstArchetype::ImpactGlass, fx.impact_glass.clone(), 14.0)],
        ImpactSurface::Carpet => vec![dust(6.0)],
    }
}

/// Spawns an unpooled one-shot burst carrying per-instance [`EffectProperties`] (tint / size),
/// ring-capped by [`MAX_TINTED_BURSTS`].
#[allow(clippy::too_many_arguments)]
fn spawn_tinted_burst(
    commands: &mut Commands,
    ring: &mut VfxEntityRing,
    handle: Handle<EffectAsset>,
    sprite: Option<&Handle<Image>>,
    depth_material: Option<&EffectMaterial>,
    count: f32,
    transform: Transform,
    props: EffectProperties,
    lifetime_sec: f32,
    lit_kind: Option<LitParticleKind>,
) {
    let material = match (sprite, depth_material) {
        (Some(sprite), depth) => Some(VfxSpriteTextures::material(sprite, depth)),
        (None, Some(depth)) => Some(depth.clone()),
        (None, None) => None,
    };
    let mut ec = commands.spawn((
        ParticleEffect::new(handle),
        EffectSpawner::new(&SpawnerSettings::once(count.into())),
        props,
        transform,
        EphemeralVfx {
            remaining_sec: lifetime_sec,
        },
    ));
    if let Some(material) = material {
        ec.insert(material);
    }
    if depth_material.is_some() {
        ec.insert(SoftDepthParticle);
    }
    if let Some(kind) = lit_kind {
        ec.insert(LitParticleEmitter::new(kind));
    }
    let entity = ec.id();
    track_capped(commands, ring, entity);
}

/// `PostUpdate` (after `viewmodel::sync_viewmodel_system`, before `TransformSystems::Propagate`):
/// locks active local first-person muzzle emitters (`LocalMuzzleFollow`) to this frame's exact
/// viewmodel `tag_flash` (falling back to the live first-person camera pose when the viewmodel is
/// hidden, e.g. `cg_drawGun 0`), preventing 1-frame lateral strafe lag between `Update` and
/// `PostUpdate`.
pub fn sync_local_muzzle_vfx_system(
    mut muzzle_followers: Query<(&mut Transform, &LocalMuzzleFollow)>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
    frame: Option<Res<crate::bridge::net_loop::LiveFrame>>,
) {
    let live_muzzle = anchors
        .as_deref()
        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
        .or_else(|| {
            let f = frame.as_deref().filter(|f| f.active)?;
            f.output.render.iter().rev().find_map(|ev| match ev {
                etgold_cgame::CGameRenderEvent::CameraUpdate {
                    origin,
                    angles_deg,
                    third_person: false,
                    ..
                } => Some(crate::vfx::routing::fallback_local_muzzle_pose(
                    *origin,
                    *angles_deg,
                )),
                _ => None,
            })
        });
    let Some((pos, dir)) = live_muzzle else {
        return;
    };
    let forward = dir.normalize_or(Vec3::Z);
    let next =
        Transform::from_translation(pos).with_rotation(Quat::from_rotation_arc(Vec3::Z, forward));
    for (mut tf, follow) in &mut muzzle_followers {
        if follow.active {
            tf.set_if_neq(next);
        }
    }
}

/// Despawns transient VFX entities once their [`EphemeralVfx::remaining_sec`] timer expires,
/// hides idle [`PooledBurstEffect`] emitters once their burst expires (#371), and keeps active
/// local first-person muzzle flashes anchored to the live viewmodel `tag_flash`.
/// Pooled shell casings ([`PooledShellCasing`]) are retired by [`tick_shell_casings`] instead of
/// despawned.
pub fn tick_ephemeral_vfx(
    mut commands: Commands,
    time: Res<Time>,
    mut query: Query<(Entity, &mut EphemeralVfx), Without<PooledShellCasing>>,
    mut muzzle_followers: Query<(&mut Transform, &mut LocalMuzzleFollow), Without<EphemeralVfx>>,
    mut pooled_bursts: Query<(&PooledBurstEffect, &mut Visibility), Without<EphemeralVfx>>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
) {
    let dt = crate::vfx::sanitize_nonneg_dt(time.delta_secs());
    let now_secs = time.elapsed_secs_f64();
    for (entity, mut vfx) in &mut query {
        vfx.remaining_sec -= dt;
        if vfx.remaining_sec <= 0.0 {
            // `try_despawn`: ring-cap eviction or a level reset may despawn it the same frame.
            commands.entity(entity).try_despawn();
        }
    }
    for (burst, mut vis) in &mut pooled_bursts {
        if now_secs >= burst.expires_at_secs {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    let live_muzzle = anchors
        .as_deref()
        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)));
    for (mut tf, mut follow) in &mut muzzle_followers {
        if !follow.active {
            continue;
        }
        follow.remaining_sec -= dt;
        if follow.remaining_sec <= 0.0 {
            follow.active = false;
            continue;
        }
        if let Some((pos, dir)) = live_muzzle {
            let forward = dir.normalize_or(Vec3::Z);
            let next = Transform::from_translation(pos)
                .with_rotation(Quat::from_rotation_arc(Vec3::Z, forward));
            tf.set_if_neq(next);
        }
    }
}

/// Moves tracer streaks along their bullet path and hides expired pooled tracers in place.
/// Instant full-length beams (zero velocity) and inactive pooled tracers are skipped so their
/// [`Transform`] is never marked changed.
pub fn tick_tracers(
    time: Res<Time>,
    mut query: Query<(
        &mut Transform,
        &TracerFlight,
        Option<&mut PooledTracer>,
        Option<&mut Visibility>,
    )>,
) {
    let raw_dt = time.delta_secs();
    let lifetime_dt = crate::vfx::sanitize_nonneg_dt(raw_dt);
    let sim_dt = crate::vfx::clamp_visual_dt(raw_dt);
    if lifetime_dt <= 0.0 {
        return;
    }
    for (mut transform, flight, pooled, vis) in &mut query {
        if let Some(mut pooled) = pooled {
            if !pooled.active {
                continue;
            }
            pooled.remaining_sec -= lifetime_dt;
            if pooled.remaining_sec <= 0.0 {
                pooled.active = false;
                if let Some(mut vis) = vis {
                    vis.set_if_neq(Visibility::Hidden);
                }
                continue;
            }
        }
        if flight.velocity != Vec3::ZERO && sim_dt > 0.0 {
            transform.translation += flight.velocity * sim_dt;
        }
    }
}

/// Integrates ballistic gravity, spin, and world-bounce physics (`#200`, `CG_AddFragment` /
/// `CG_ReflectVelocity`) for ejected shell casings, gib chunks, lost hats, and combat debris,
/// hiding expired pooled casings in place.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn tick_shell_casings(
    mut commands: Commands,
    time: Res<Time>,
    collision: Option<Res<MapCollision>>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut query: Query<(
        Entity,
        &mut Transform,
        &mut ShellCasingPhysics,
        Option<&mut ExpCombatDebris>,
        Option<&mut WorldBounce>,
        Option<&mut GibChunk>,
        Option<(&mut PooledShellCasing, &mut EphemeralVfx, &mut Visibility)>,
    )>,
    children: Query<&Children>,
    mut spawners: Query<&mut EffectSpawner, With<GibBloodTrail>>,
    mut last_blood_mark: Local<Option<f64>>,
    mut gib_rng: Local<u32>,
) {
    let raw_dt = time.delta_secs();
    let lifetime_dt = crate::vfx::sanitize_nonneg_dt(raw_dt);
    let dt = crate::vfx::clamp_visual_dt(raw_dt);
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    for (entity, mut transform, mut phys, debris, world_bounce, gib, pooled_shell) in &mut query {
        if let Some((mut pooled, mut vfx, mut vis)) = pooled_shell {
            if !pooled.active {
                continue;
            }
            vfx.remaining_sec -= lifetime_dt;
            if vfx.remaining_sec <= 0.0 {
                pooled.active = false;
                vis.set_if_neq(Visibility::Hidden);
                phys.velocity = Vec3::ZERO;
                phys.angular_velocity = Vec3::ZERO;
                continue;
            }
        }
        if dt <= 0.0 {
            continue;
        }
        if gib.as_ref().is_some_and(|g| g.stationary) {
            continue;
        }
        // A non-gib fragment that used up its bounces rests where it landed until it expires.
        if gib.is_none()
            && (world_bounce
                .as_ref()
                .is_some_and(|b| b.bounces_remaining == 0)
                || debris.as_ref().is_some_and(|d| d.bounces_remaining == 0))
            && phys.velocity == Vec3::ZERO
        {
            continue;
        }
        // Exact constant-acceleration midpoint step (`x + v*dt - 0.5*g*dt^2`) so ballistic arcs
        // are frame-rate-independent across 60 / 125 / 144 / 240 / 360+ FPS (#376).
        // Gibs match `TR_GRAVITY` (`DEFAULT_GRAVITY = 800`); shell casings keep `640`.
        let gravity = if gib.is_some() {
            etgold_cgame::DEFAULT_GRAVITY
        } else {
            640.0
        };
        let prev_vel = phys.velocity;
        phys.velocity.y -= gravity * dt;
        let next_pos = transform.translation + (prev_vel + phys.velocity) * (0.5 * dt);
        if let Some(mut gib) = gib {
            if let Some(clip) = clip {
                let start_et = bevy_to_et_pos(transform.translation);
                let end_et = bevy_to_et_pos(next_pos);
                let tr = clip.box_trace(
                    start_et,
                    end_et,
                    glam::Vec3::ZERO,
                    glam::Vec3::ZERO,
                    0,
                    etgold_physics::CONTENTS_SOLID,
                );
                if tr.fraction < 1.0 || tr.all_solid {
                    let hit_et = if tr.all_solid {
                        start_et
                    } else {
                        start_et.lerp(end_et, tr.fraction)
                    };
                    // `CG_AddFragment`: remove gibs that hit or enter a `CONTENTS_NODROP` pit.
                    if (tr.contents | clip.point_contents(hit_et, 0))
                        & etgold_physics::CONTENTS_NODROP
                        != 0
                    {
                        commands.entity(entity).try_despawn();
                        continue;
                    }
                    let hit_pos = super::et_pos_to_bevy(hit_et);
                    let n = Vec3::new(tr.plane_normal.x, tr.plane_normal.z, -tr.plane_normal.y)
                        .normalize_or(Vec3::Y);
                    let bounce_factor = world_bounce.as_ref().map_or(0.3, |b| b.bounce_factor);
                    // `CG_ReflectVelocity`: evaluate velocity at impact fraction and reflect.
                    let hit_vel = prev_vel.lerp(phys.velocity, tr.fraction.clamp(0.0, 1.0));
                    let reflected = (hit_vel - 2.0 * hit_vel.dot(n) * n) * bounce_factor;
                    phys.velocity = reflected;
                    transform.translation = if tr.all_solid {
                        hit_pos
                    } else {
                        hit_pos + n * 0.5
                    };
                    // `CG_ReflectVelocity`: settle only on `allsolid` or an upward-facing surface
                    // (`plane.normal.z > 0` -> `n.y > 0`) with low upward rebound (`< 40` u/s).
                    // Never freeze mid-air against a vertical wall.
                    if tr.all_solid || (n.y > 0.0 && phys.velocity.y < 40.0) {
                        gib.stationary = true;
                        if let Some(mut bounce) = world_bounce {
                            bounce.bounces_remaining = 0;
                        }
                        phys.velocity = Vec3::ZERO;
                        phys.angular_velocity = Vec3::ZERO;
                        if let Ok(kids) = children.get(entity) {
                            for kid in kids.iter() {
                                if let Ok(mut spawner) = spawners.get_mut(kid) {
                                    spawner.active = false;
                                    // Despawn the idle blood-trail emitter shortly after landing so
                                    // resting gibs do not retain zombie GPU emitters for 15–25s.
                                    commands
                                        .entity(kid)
                                        .insert(EphemeralVfx { remaining_sec: 0.6 });
                                }
                            }
                        }
                        // `CG_AddFragment` + `CG_FragmentBounceMark`: stamp at most one blood
                        // decal (`16 + (rand & 31)` u) when settling, rate-limited to 100 ms.
                        if gib.can_leave_mark {
                            gib.can_leave_mark = false;
                            if !tr.all_solid && tr.plane_normal.length_squared() > 0.0 {
                                let now = time.elapsed_secs_f64();
                                let can_stamp = last_blood_mark.is_none_or(|prev| {
                                    !prev.is_finite() || now < prev || now - prev >= 0.1
                                });
                                if can_stamp {
                                    *last_blood_mark = Some(now);
                                    let mut x = if *gib_rng == 0 { 0x6D2B_79F5 } else { *gib_rng };
                                    x ^= x << 13;
                                    x ^= x >> 17;
                                    x ^= x << 5;
                                    *gib_rng = x;
                                    let radius = 16.0 + f32::from((x & 31) as u8);
                                    decals.write(SpawnDecalEvent {
                                        pos: hit_pos,
                                        normal: n,
                                        radius,
                                        kind: DecalKind::Blood,
                                        rotation: None,
                                    });
                                }
                            }
                        }
                    }
                    continue;
                }
            }
        } else if let Some(mut bounce) = world_bounce
            && bounce.bounces_remaining > 0
            && let Some(clip) = clip
            && let Some((hit_pos, n)) = trace_bounce(clip, transform.translation, next_pos)
        {
            let reflected = phys.velocity - 2.0 * phys.velocity.dot(n) * n;
            phys.velocity = reflected * bounce.bounce_factor;
            phys.angular_velocity *= 0.6;
            transform.translation = hit_pos + n * 0.8;
            bounce.bounces_remaining = bounce.bounces_remaining.saturating_sub(1);
            if bounce.bounces_remaining == 0 || phys.velocity.length_squared() < 400.0 {
                // Come to rest instead of sinking through the floor.
                bounce.bounces_remaining = 0;
                phys.velocity = Vec3::ZERO;
                phys.angular_velocity = Vec3::ZERO;
            }
            continue;
        }
        if let Some(mut debris) = debris
            && debris.bounces_remaining > 0
            && let Some(clip) = clip
        {
            let start_et = bevy_to_et_pos(transform.translation);
            let end_et = bevy_to_et_pos(next_pos);
            let tr = clip.box_trace(
                start_et,
                end_et,
                glam::Vec3::splat(-1.0),
                glam::Vec3::splat(1.0),
                0,
                etgold_physics::MASK_SOLID,
            );
            if tr.fraction < 1.0 && !tr.start_solid {
                let hit_pos = transform.translation.lerp(next_pos, tr.fraction);
                let n = Vec3::new(tr.plane_normal.x, tr.plane_normal.z, -tr.plane_normal.y)
                    .normalize_or(Vec3::Y);
                let reflected = phys.velocity - 2.0 * phys.velocity.dot(n) * n;
                phys.velocity = reflected * 0.42;
                phys.angular_velocity *= 0.6;
                transform.translation = hit_pos + n * 0.8;
                debris.bounces_remaining = debris.bounces_remaining.saturating_sub(1);
                if debris.bounces_remaining == 0 || phys.velocity.length_squared() < 400.0 {
                    // Come to rest on the last bounce instead of falling through the floor.
                    debris.bounces_remaining = 0;
                    phys.velocity = Vec3::ZERO;
                    phys.angular_velocity = Vec3::ZERO;
                }
                continue;
            }
        }
        transform.translation = next_pos;
        let spin = phys.angular_velocity * dt;
        if spin.length_squared() > 1e-12 && spin.is_finite() {
            transform.rotation = (transform.rotation * Quat::from_scaled_axis(spin)).normalize();
        }
    }
}

/// Point-size world trace from `from` to `to` (Bevy Y-up): `(hit position, Y-up plane normal)`.
fn trace_bounce(clip: &etgold_physics::ClipMap, from: Vec3, to: Vec3) -> Option<(Vec3, Vec3)> {
    let tr = clip.box_trace(
        bevy_to_et_pos(from),
        bevy_to_et_pos(to),
        glam::Vec3::splat(-1.0),
        glam::Vec3::splat(1.0),
        0,
        etgold_physics::MASK_SOLID,
    );
    (tr.fraction < 1.0 && !tr.start_solid).then(|| {
        let n = Vec3::new(tr.plane_normal.x, tr.plane_normal.z, -tr.plane_normal.y)
            .normalize_or(Vec3::Y);
        (from.lerp(to, tr.fraction), n)
    })
}

/// Spawns and animates rising underwater bubbles, plunge bursts, and suspended underwater motes
/// around the camera when submerged in `Enhanced` / `Ultra` (`r_waterQuality > 0`, boosted by
/// Visual Lab `r_expUnderwaterFx`, `#196`). Bubbles pop immediately upon breaching the surface.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_underwater_bubbles_system(
    mut commands: Commands,
    time: Res<Time>,
    fog_state: Option<Res<GlobalFogState>>,
    collision: Option<Res<MapCollision>>,
    visual_lab: Option<Res<VisualLabConfig>>,
    render_settings: Option<Res<RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    presets: Option<Res<VfxEffectPresets>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut bubbles: Query<(Entity, &mut Transform, &UnderwaterBubble)>,
    mut spawn_accum: Local<f32>,
    mut rng_seq: Local<u32>,
    mut was_underwater: Local<bool>,
) {
    const BUBBLE_SPAWN_INTERVAL_SEC: f32 = 0.095;
    const BASE_MAX_UNDERWATER_BUBBLES: usize = 38;

    let dt = crate::vfx::clamp_visual_dt(time.delta_secs());
    let clip = collision.as_deref().and_then(|c| c.clip.as_ref());
    let t_f64 = time.elapsed_secs_f64();
    let phase_x = if t_f64.is_finite() {
        (t_f64 * 3.1).rem_euclid(std::f64::consts::TAU) as f32
    } else {
        0.0
    };
    let phase_z = if t_f64.is_finite() {
        (t_f64 * 2.7).rem_euclid(std::f64::consts::TAU) as f32
    } else {
        0.0
    };
    if dt > 0.0 {
        for (entity, mut tf, b) in &mut bubbles {
            tf.translation.y += b.rise_speed * dt;
            tf.translation.x += (phase_x + b.wobble_phase).sin() * b.wobble_amp * dt;
            tf.translation.z += (phase_z + b.wobble_phase).cos() * b.wobble_amp * dt;
            if let Some(clip) = clip
                && !is_submerged(clip.point_contents(bevy_to_et_pos(tf.translation), 0))
            {
                commands.entity(entity).despawn();
            }
        }
    }

    let underwater = fog_state.as_deref().is_some_and(|f| f.underwater);
    let medium = fog_state
        .as_deref()
        .map_or(SubmersionMedium::None, GlobalFogState::active_medium);
    let just_submerged = underwater && !*was_underwater;
    *was_underwater = underwater;

    if !underwater || medium == SubmersionMedium::Lava {
        *spawn_accum = 0.0;
        return;
    }

    let water_quality = render_settings
        .as_deref()
        .map_or(0.55, RenderSettings::water_quality);
    if water_quality <= 0.0 {
        *spawn_accum = 0.0;
        return;
    }

    let preset = render_settings
        .as_deref()
        .map_or(VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let vl_boost = visual_lab
        .as_deref()
        .is_some_and(|cfg| cfg.effective(preset, map_name).underwater_fx);
    let (Some(presets), Some(cam_tf)) = (presets.as_deref(), cameras.iter().next()) else {
        return;
    };

    let q_scale = (0.60 + 0.40 * water_quality.clamp(0.0, 1.0)) * if vl_boost { 1.18 } else { 1.0 };
    let max_bubbles = ((BASE_MAX_UNDERWATER_BUBBLES as f32) * q_scale).round() as usize;
    let active_bubbles = bubbles.iter().count();
    let remaining_slots = max_bubbles.saturating_sub(active_bubbles);
    if remaining_slots == 0 {
        return;
    }

    let mut next_rand = || -> (f32, f32, f32) {
        *rng_seq = rng_seq.wrapping_add(1);
        let s = *rng_seq as f32;
        let h1 = ((s * 12.9898).sin() * 43_758.547).fract().abs();
        let h2 = ((s * 78.233).sin() * 23_421.63).fract().abs();
        let h3 = ((s * 39.425).sin() * 17_813.29).fract().abs();
        (h1, h2, h3)
    };

    let cam_pos = cam_tf.translation();
    let forward = *cam_tf.forward();
    let right = *cam_tf.right();
    let up = *cam_tf.up();

    let mut spawned = 0usize;

    // Dramatic plunge burst on entering water/slime.
    if just_submerged {
        let burst = (((16.0 * q_scale).round() as usize).min(remaining_slots)).min(22);
        for _ in 0..burst {
            let (h1, h2, h3) = next_rand();
            let angle = h1 * std::f32::consts::TAU;
            let ring_r = 12.0 + h2 * 38.0;
            let depth_fwd = 26.0 + h3 * 46.0;
            let pos = cam_pos
                + forward * depth_fwd
                + right * (angle.cos() * ring_r)
                + up * (angle.sin() * ring_r * 0.7 - 12.0);
            if let Some(clip) = clip
                && !is_submerged(clip.point_contents(bevy_to_et_pos(pos), 0))
            {
                continue;
            }
            let scale = 0.35 + h3 * 0.75;
            commands.spawn((
                Mesh3d(presets.bubble_mesh.clone()),
                MeshMaterial3d(presets.bubble_material.clone()),
                Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
                NotShadowCaster,
                NotShadowReceiver,
                UnderwaterBubble {
                    rise_speed: 30.0 + h2 * 28.0,
                    wobble_phase: h1 * std::f32::consts::TAU,
                    wobble_amp: 9.5 + h3 * 6.0,
                },
                EphemeralVfx {
                    remaining_sec: 1.0 + h2 * 0.9,
                },
            ));
            spawned += 1;
        }
    }

    let steady_slots = remaining_slots.saturating_sub(spawned);
    if steady_slots == 0 {
        return;
    }

    let interval = BUBBLE_SPAWN_INTERVAL_SEC / q_scale.max(0.5);
    let to_spawn = crate::vfx::advance_spawn_accumulator(
        &mut spawn_accum,
        dt,
        interval,
        steady_slots.min(4) as u32,
    );
    for _ in 0..to_spawn {
        let (h1, h2, h3) = next_rand();
        // Micro-motes are already rendered cheaply by `underwater_ripple.wgsl`; only spawn real
        // rising 3D bubbles here.
        if h3 < 0.42 {
            continue;
        }
        let lateral = (h1 - 0.5) * 125.0;
        let depth_fwd = 28.0 + h2 * 96.0;
        let vertical = -26.0 - h2 * 18.0;
        let pos = cam_pos + forward * depth_fwd + right * lateral + Vec3::Y * vertical;
        if let Some(clip) = clip
            && !is_submerged(clip.point_contents(bevy_to_et_pos(pos), 0))
        {
            continue;
        }
        let (scale, rise_speed, wobble_amp, life) =
            (0.38 + h1 * 0.68, 22.0 + h2 * 20.0, 6.8, 1.5 + h2 * 1.0);
        commands.spawn((
            Mesh3d(presets.bubble_mesh.clone()),
            MeshMaterial3d(presets.bubble_material.clone()),
            Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
            NotShadowCaster,
            NotShadowReceiver,
            UnderwaterBubble {
                rise_speed,
                wobble_phase: h1 * std::f32::consts::TAU,
                wobble_amp,
            },
            EphemeralVfx {
                remaining_sec: life,
            },
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vfx_quality_presets_scale_decorations_but_keep_covert_smoke_fair() {
        assert!(
            VfxQuality::Ultra.particle_density_scale()
                > VfxQuality::Enhanced.particle_density_scale()
        );
        assert!(
            VfxQuality::Enhanced.particle_density_scale()
                > VfxQuality::Classic.particle_density_scale()
        );
        assert!(VfxQuality::Ultra.soft_particles_enabled());
        assert!(VfxQuality::Enhanced.soft_particles_enabled());
        assert!(!VfxQuality::Classic.soft_particles_enabled());

        let ultra = VfxQuality::Ultra.smoke_spec(SmokeKind::CovertSmoke);
        let enhanced = VfxQuality::Enhanced.smoke_spec(SmokeKind::CovertSmoke);
        let classic = VfxQuality::Classic.smoke_spec(SmokeKind::CovertSmoke);

        // Competitive fairness invariant: occlusion radius & core opacity MUST be identical.
        assert!((ultra.occlusion_radius_scale - enhanced.occlusion_radius_scale).abs() < 1e-6);
        assert!((enhanced.occlusion_radius_scale - classic.occlusion_radius_scale).abs() < 1e-6);
        assert!((ultra.core_opacity - enhanced.core_opacity).abs() < 1e-6);
        assert!((enhanced.core_opacity - classic.core_opacity).abs() < 1e-6);

        // Classic uses larger hard-edge puffs to maintain identical silhouette with lower count.
        assert!(!classic.soft_edge_fade);
        assert!(enhanced.soft_edge_fade);
        assert!(classic.particle_size >= enhanced.particle_size);
    }

    fn setup_vfx_test_app(quality: VfxQuality, gore: GoreSettings) -> App {
        let mut app = App::new();
        app.insert_resource(quality)
            .insert_resource(gore)
            .init_resource::<Assets<EffectAsset>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .add_message::<SpawnVfxEvent>()
            .add_message::<SpawnCombatLightEvent>()
            .add_systems(Startup, init_vfx_presets)
            .add_systems(Update, handle_spawn_vfx_events);
        app.update();
        app
    }

    #[test]
    fn tracer_material_cache_reuses_handles_across_many_bullets() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        let before_mats = app.world().resource::<Assets<StandardMaterial>>().len();

        let gold = Color::srgba(1.0, 0.9, 0.6, 0.8);
        let red = Color::srgba(1.0, 0.2, 0.1, 0.8);
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..25 {
                msgs.write(SpawnVfxEvent::Tracer {
                    start: Vec3::new(0.0, 0.0, i as f32),
                    end: Vec3::new(0.0, 0.0, i as f32 + 500.0),
                    color: gold,
                });
            }
            for i in 0..10 {
                msgs.write(SpawnVfxEvent::Tracer {
                    start: Vec3::new(10.0, 0.0, i as f32),
                    end: Vec3::new(10.0, 0.0, i as f32 + 500.0),
                    color: red,
                });
            }
        }
        app.update();

        let after_mats = app.world().resource::<Assets<StandardMaterial>>().len();
        assert_eq!(
            after_mats - before_mats,
            2,
            "35 tracers across 2 colors must allocate only 2 cached materials"
        );
        assert_eq!(
            app.world()
                .resource::<VfxEffectPresets>()
                .tracer_materials
                .len(),
            2
        );
    }

    #[test]
    fn combat_bursts_apply_vfx_quality_density_and_soft_particles() {
        let mut classic_app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
        let mut ultra_app = setup_vfx_test_app(VfxQuality::Ultra, GoreSettings::default());

        for app in [&mut classic_app, &mut ultra_app] {
            app.world_mut()
                .resource_mut::<Messages<SpawnVfxEvent>>()
                .write(SpawnVfxEvent::Explosion {
                    pos: Vec3::ZERO,
                    radius: 128.0,
                    kind: ExplosionKind::Grenade,
                });
            app.update();
        }

        let classic_expected = classic_app
            .world()
            .resource::<VfxEffectPresets>()
            .explosion_fireball_classic
            .clone();
        let ultra_expected = ultra_app
            .world()
            .resource::<VfxEffectPresets>()
            .explosion_fireball
            .clone();

        let mut q_classic = classic_app
            .world_mut()
            .query::<(&ParticleEffect, &EffectSpawner)>();
        let classic_effects: Vec<_> = q_classic.iter(classic_app.world()).collect();
        assert_eq!(classic_effects.len(), 1);
        assert_eq!(classic_effects[0].0.handle, classic_expected);
        assert_eq!(
            classic_effects[0].1.settings.count(),
            scaled_burst_count(72.0, VfxQuality::Classic, 256).into()
        );

        let mut q_ultra = ultra_app
            .world_mut()
            .query::<(&ParticleEffect, &EffectSpawner)>();
        let ultra_fireball = q_ultra
            .iter(ultra_app.world())
            .find(|(pe, _)| pe.handle == ultra_expected)
            .expect("ultra fireball uses soft preset");
        assert_eq!(
            ultra_fireball.1.settings.count(),
            scaled_burst_count(72.0, VfxQuality::Ultra, 256).into()
        );
    }

    #[test]
    fn blood_and_gibs_spawn_crimson_effects_respecting_gore_and_never_orange_sparks() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        let sparks_handle = app
            .world()
            .resource::<VfxEffectPresets>()
            .impact_sparks
            .clone();
        let blood_handle = app
            .world()
            .resource::<VfxEffectPresets>()
            .blood_puff
            .clone();
        let droplets_handle = app
            .world()
            .resource::<VfxEffectPresets>()
            .blood_droplets
            .clone();
        let gib_handle = app.world().resource::<VfxEffectPresets>().gib_burst.clone();

        // Blood mist, droplets, and gib bursts declare scene-lighting properties so they react
        // naturally to map shadows instead of glowing flat red in dark rooms.
        {
            let effects = app.world().resource::<Assets<EffectAsset>>();
            for h in [&blood_handle, &droplets_handle, &gib_handle] {
                let asset = effects.get(h).expect("blood/gib effect asset");
                assert!(
                    asset
                        .properties()
                        .iter()
                        .any(|p| p.name() == PARTICLE_LIGHT_PROP),
                    "{}: missing {PARTICLE_LIGHT_PROP}",
                    asset.name
                );
            }
        }

        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::GibBurst {
                pos: Vec3::X * 20.0,
                normal: Vec3::Y,
                scale: 1.2,
            });
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::ImpactSparks {
                pos: Vec3::Z * 10.0,
                normal: Vec3::Y,
                surface: ImpactSurface::Flesh,
            });
        app.update();

        let mut q = app.world_mut().query::<&ParticleEffect>();
        let handles: Vec<_> = q.iter(app.world()).map(|e| e.handle.clone()).collect();
        assert!(handles.contains(&blood_handle));
        assert!(handles.contains(&droplets_handle));
        assert!(handles.contains(&gib_handle));
        assert!(
            !handles.contains(&sparks_handle),
            "flesh/blood/gibs must NEVER emit orange metallic impact sparks"
        );

        // Disabling blood/gibs suppresses both BloodPuff and GibBurst.
        let mut no_gore_app = setup_vfx_test_app(
            VfxQuality::Enhanced,
            GoreSettings {
                show_blood: false,
                gibs: false,
                ..GoreSettings::default()
            },
        );
        no_gore_app
            .world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::BloodPuff {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        no_gore_app
            .world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::GibBurst {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        no_gore_app.update();

        let mut q_off = no_gore_app.world_mut().query::<&ParticleEffect>();
        assert_eq!(q_off.iter(no_gore_app.world()).count(), 0);
    }

    fn count_with<T: Component>(app: &mut App) -> usize {
        let mut q = app.world_mut().query_filtered::<(), With<T>>();
        q.iter(app.world()).count()
    }

    fn empty_bsp() -> etgold_bsp::BspMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspMap, BspVisData, LUMP_COUNT, LightGrid,
            LumpDirEntry,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }

    #[test]
    fn vfx_entity_ring_evicts_oldest_and_forgets_expired() {
        let mut world = World::new();
        let ids: Vec<Entity> = (0..5).map(|_| world.spawn_empty().id()).collect();
        let mut ring = VfxEntityRing::new(3);
        assert_eq!(ring.push(ids[0]), None);
        assert_eq!(ring.push(ids[1]), None);
        assert_eq!(ring.push(ids[2]), None);
        assert_eq!(ring.push(ids[3]), Some(ids[0]));
        assert_eq!(ring.len(), 3);
        ring.retain_alive(|e| e != ids[1]);
        assert_eq!(ring.len(), 2);
        // Room freed by an expired entry means no eviction on the next push.
        assert_eq!(ring.push(ids[4]), None);
        assert_eq!(ring.drain(), vec![ids[2], ids[3], ids[4]]);
        assert!(ring.is_empty());
    }

    #[test]
    fn shells_gibs_tracers_and_smoke_stay_within_fixed_caps() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());

        // Sustained automatic fire: 3 frames x 70 brass casings.
        let total_shells = 210;
        for frame in 0..3 {
            {
                let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
                for i in 0..70 {
                    msgs.write(SpawnVfxEvent::ShellCasing {
                        pos: Vec3::new((frame * 70 + i) as f32, 0.0, 0.0),
                        vel: Vec3::Y,
                        model: BrassModel::SmallGun,
                    });
                }
            }
            app.update();
        }
        app.update();
        let mut shells = app
            .world_mut()
            .query_filtered::<&Transform, With<ShellCasingPhysics>>();
        let xs: Vec<f32> = shells
            .iter(app.world())
            .map(|tf| tf.translation.x)
            .collect();
        assert_eq!(xs.len(), MAX_SHELL_CASINGS);
        let oldest_kept = xs.iter().copied().fold(f32::INFINITY, f32::min);
        assert_eq!(
            oldest_kept,
            (total_shells - MAX_SHELL_CASINGS) as f32,
            "the oldest casings must be the ones evicted"
        );

        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..(MAX_TRACERS + 36) {
                msgs.write(SpawnVfxEvent::Tracer {
                    start: Vec3::new(0.0, 0.0, i as f32),
                    end: Vec3::new(0.0, 0.0, i as f32 + 900.0),
                    color: Color::WHITE,
                });
            }
            for i in 0..(MAX_ACTIVE_SMOKE_PLUMES + 3) {
                msgs.write(SpawnVfxEvent::SmokePlume {
                    pos: Vec3::new(i as f32 * 100.0, 0.0, 0.0),
                    radius: 0.0,
                    duration_sec: 15.0,
                    kind: SmokeKind::CovertSmoke,
                });
            }
        }
        app.update();
        app.update();
        assert_eq!(count_with::<TracerBeam>(&mut app), MAX_TRACERS);
        assert_eq!(
            count_with::<ActiveSmokePlume>(&mut app),
            MAX_ACTIVE_SMOKE_PLUMES
        );
        let mut plumes = app.world_mut().query::<(
            &ActiveSmokePlume,
            Option<&crate::render::bsp_loader::PvsCluster>,
        )>();
        for (plume, pvs) in plumes.iter(app.world()) {
            assert!(pvs.is_some(), "smoke plumes spawn with a PvsCluster");
            assert!(
                plume.center.x >= 300.0,
                "the oldest smoke plumes must be evicted first"
            );
        }

        // Gib chunks (4 per burst at Enhanced) are capped independently of brass.
        let mut gib_app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        {
            let mut msgs = gib_app
                .world_mut()
                .resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..60 {
                msgs.write(SpawnVfxEvent::GibBurst {
                    pos: Vec3::new(i as f32, 0.0, 0.0),
                    normal: Vec3::Y,
                    scale: 1.0,
                });
            }
        }
        gib_app.update();
        gib_app.update();
        assert_eq!(
            count_with::<ShellCasingPhysics>(&mut gib_app),
            MAX_GIB_CHUNKS
        );
    }

    #[test]
    fn map_change_clears_pooled_bursts_and_transient_vfx() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        app.insert_resource(LoadedMapAssets {
            bsp: Some(std::sync::Arc::new(empty_bsp())),
            ..Default::default()
        });
        app.update();

        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
            });
            msgs.write(SpawnVfxEvent::ShellCasing {
                pos: Vec3::ZERO,
                vel: Vec3::Y,
                model: BrassModel::SmallGun,
            });
            msgs.write(SpawnVfxEvent::SmokePlume {
                pos: Vec3::ZERO,
                radius: 0.0,
                duration_sec: 15.0,
                kind: SmokeKind::CovertSmoke,
            });
        }
        app.update();
        assert!(count_with::<PooledBurstEffect>(&mut app) > 0);
        assert_eq!(count_with::<ShellCasingPhysics>(&mut app), 1);
        assert_eq!(count_with::<ActiveSmokePlume>(&mut app), 1);

        // Loading a different BSP releases every pooled emitter and transient entity.
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp =
            Some(std::sync::Arc::new(empty_bsp()));
        app.update();
        assert_eq!(count_with::<PooledBurstEffect>(&mut app), 0);
        assert_eq!(count_with::<ShellCasingPhysics>(&mut app), 0);
        assert_eq!(count_with::<ActiveSmokePlume>(&mut app), 0);

        // The pool rebuilds lazily on the new map.
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
            });
        app.update();
        assert!(count_with::<PooledBurstEffect>(&mut app) > 0);
    }

    #[derive(Resource, Default)]
    struct ChangedTransforms(usize);

    fn count_changed_transforms(
        q: Query<(), (Changed<Transform>, With<TracerFlight>)>,
        mut n: ResMut<ChangedTransforms>,
    ) {
        n.0 = q.iter().count();
    }

    #[test]
    fn tick_tracers_skips_stationary_beams() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<ChangedTransforms>()
            .add_systems(Update, (tick_tracers, count_changed_transforms).chain());
        let still = app
            .world_mut()
            .spawn((
                Transform::from_xyz(1.0, 2.0, 3.0),
                TracerFlight {
                    velocity: Vec3::ZERO,
                },
            ))
            .id();
        let moving = app
            .world_mut()
            .spawn((
                Transform::default(),
                TracerFlight {
                    velocity: Vec3::new(0.0, 0.0, 4500.0),
                },
            ))
            .id();
        app.update();
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(16));
        app.update();
        assert_eq!(app.world().resource::<ChangedTransforms>().0, 1);
        assert_eq!(
            app.world().get::<Transform>(still).unwrap().translation,
            Vec3::new(1.0, 2.0, 3.0)
        );
        assert!(app.world().get::<Transform>(moving).unwrap().translation.z > 0.0);
    }

    /// `r_expEnabled 1` + the given Visual Lab toggles, optionally with the scene-depth copy.
    fn enable_visual_lab(app: &mut App, soft: bool, debris: bool, depth_target: bool) {
        app.insert_resource(VisualLabConfig {
            enabled: true,
            soft_particles: soft,
            combat_debris: debris,
            ..Default::default()
        });
        if depth_target {
            app.insert_resource(SoftParticleDepth {
                image: Some(Handle::default()),
                size: UVec2::new(640, 480),
            });
        }
    }

    #[test]
    fn soft_particles_use_depth_variants_on_every_quality_and_keep_smoke_fair() {
        for quality in [VfxQuality::Classic, VfxQuality::Enhanced, VfxQuality::Ultra] {
            let mut app = setup_vfx_test_app(quality, GoreSettings::default());
            enable_visual_lab(&mut app, true, false, true);
            {
                let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
                msgs.write(SpawnVfxEvent::Explosion {
                    pos: Vec3::ZERO,
                    radius: 128.0,
                    kind: ExplosionKind::Grenade,
                });
                msgs.write(SpawnVfxEvent::FlamethrowerJet {
                    pos: Vec3::ZERO,
                    dir: Vec3::Z,
                    follow_local_muzzle: false,
                });
                msgs.write(SpawnVfxEvent::SmokePlume {
                    pos: Vec3::new(500.0, 0.0, 0.0),
                    radius: 0.0,
                    duration_sec: 15.0,
                    kind: SmokeKind::CovertSmoke,
                });
            }
            app.update();
            let presets = app.world().resource::<VfxEffectPresets>().clone_handles();
            let mut q = app.world_mut().query::<(
                &ParticleEffect,
                Option<&EffectMaterial>,
                Has<SoftDepthParticle>,
            )>();
            let effects: Vec<_> = q
                .iter(app.world())
                .map(|(pe, m, soft)| (pe.handle.clone(), m.is_some(), soft))
                .collect();
            for h in [
                &presets.0, // fireball
                &presets.1, // flamethrower
            ] {
                let (_, has_mat, soft) = effects
                    .iter()
                    .find(|(eh, _, _)| eh == h)
                    .unwrap_or_else(|| panic!("{quality:?}: depth-soft burst missing"));
                assert!(*has_mat && *soft);
            }
            let covert_soft = if quality.smoke_spec(SmokeKind::CovertSmoke).soft_edge_fade {
                &presets.2
            } else {
                &presets.3
            };
            assert!(
                effects.iter().any(|(h, m, s)| h == covert_soft && *m && *s),
                "{quality:?}: covert smoke not depth-soft"
            );
            // Gameplay occlusion of the plume is identical to the stock (non-soft) spec.
            let mut plumes = app.world_mut().query::<&ActiveSmokePlume>();
            let plume = *plumes.single(app.world()).unwrap();
            let spec = smoke_fairness_spec(quality, SmokeKind::CovertSmoke);
            assert_eq!(plume.core_opacity, crate::vfx::COVERT_SMOKE_CORE_OPACITY);
            assert_eq!(spec.core_opacity, crate::vfx::COVERT_SMOKE_CORE_OPACITY);
            assert_eq!(
                plume.occlusion_radius,
                crate::vfx::COVERT_SMOKE_DEFAULT_RADIUS * spec.occlusion_radius_scale
            );
        }

        // Feature on but no depth copy yet (no camera): the old hard/round presets are used
        // (sprite-only `EffectMaterial` with 1 image, no depth texture slot or `SoftDepthParticle`).
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        enable_visual_lab(&mut app, true, false, false);
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                radius: 128.0,
                kind: ExplosionKind::Grenade,
            });
        app.update();
        assert_eq!(count_with::<SoftDepthParticle>(&mut app), 0);
        {
            let mut mats = app.world_mut().query::<&EffectMaterial>();
            assert!(
                mats.iter(app.world()).all(|m| m.images.len() <= 1),
                "hard explosion emitters must not bind a depth texture"
            );
        }
    }

    #[test]
    fn pooled_bursts_drop_the_depth_material_when_soft_particles_turn_off() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        enable_visual_lab(&mut app, true, false, true);
        let explode = |app: &mut App| {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..BurstArchetype::ExplosionFireball.ring_capacity() {
                msgs.write(SpawnVfxEvent::Explosion {
                    pos: Vec3::new(i as f32, 0.0, 0.0),
                    radius: 128.0,
                    kind: ExplosionKind::Grenade,
                });
            }
        };
        explode(&mut app);
        app.update();
        let soft_count = count_with::<SoftDepthParticle>(&mut app);
        assert!(soft_count > 0);

        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .soft_particles = false;
        explode(&mut app);
        app.update();
        app.update();
        let fireball = app
            .world()
            .resource::<VfxEffectPresets>()
            .explosion_fireball
            .clone();
        let mut q = app
            .world_mut()
            .query_filtered::<(&ParticleEffect, Option<&EffectMaterial>), With<PooledBurstEffect>>(
            );
        for (pe, mat) in q.iter(app.world()) {
            if pe.handle == fireball {
                assert!(
                    mat.is_none_or(|m| m.images.len() <= 1),
                    "recycled hard burst kept the depth material"
                );
            }
        }
        assert_eq!(count_with::<SoftDepthParticle>(&mut app), 0);
    }

    /// `#200` regression: turning `r_expSoftParticles` on mid-match recycled hard pooled
    /// bursts by swapping their effect handle in place, and Hanabi dispatched the old pipeline
    /// with the new depth material's bind group (wgpu validation error, the client quit). A
    /// variant change must respawn the emitter: no entity ever changes its effect asset.
    #[test]
    fn pooled_bursts_respawn_instead_of_swapping_the_effect_variant_in_place() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        enable_visual_lab(&mut app, false, false, false);
        let explode = |app: &mut App| {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for i in 0..BurstArchetype::ExplosionFireball.ring_capacity() {
                msgs.write(SpawnVfxEvent::Explosion {
                    pos: Vec3::new(i as f32, 0.0, 0.0),
                    radius: 128.0,
                    kind: ExplosionKind::Grenade,
                });
            }
        };
        let snapshot = |app: &mut App| {
            let mut q = app
                .world_mut()
                .query_filtered::<(Entity, &ParticleEffect), With<PooledBurstEffect>>();
            q.iter(app.world())
                .map(|(e, pe)| (e, pe.handle.id()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        explode(&mut app);
        app.update();
        let hard = snapshot(&mut app);
        assert!(!hard.is_empty());

        for soft in [true, false] {
            enable_visual_lab(&mut app, soft, false, soft);
            app.update();
            explode(&mut app);
            app.update();
            app.update();
            let now = snapshot(&mut app);
            for (entity, handle) in &now {
                if let Some(before) = hard.get(entity) {
                    assert_eq!(
                        before, handle,
                        "pooled burst {entity} changed its effect asset"
                    );
                }
            }
            let mut q = app.world_mut().query_filtered::<(
                &ParticleEffect,
                Option<&EffectMaterial>,
                Has<SoftDepthParticle>,
            ), With<PooledBurstEffect>>();
            let fireball = app
                .world()
                .resource::<VfxEffectPresets>()
                .explosion_fireball
                .clone();
            for (pe, mat, tagged) in q.iter(app.world()) {
                if pe.handle == fireball {
                    assert!(
                        mat.is_none_or(|m| m.images.len() <= 1) && !tagged,
                        "hard burst with a depth material"
                    );
                }
            }
        }
    }

    #[test]
    fn combat_debris_pool_is_capped_and_unknown_surfaces_fall_back_to_neutral_chips() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        enable_visual_lab(&mut app, false, true, false);
        for frame in 0..4 {
            {
                let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
                for i in 0..40 {
                    msgs.write(SpawnVfxEvent::ImpactSparks {
                        pos: Vec3::new((frame * 40 + i) as f32, 0.0, 0.0),
                        normal: Vec3::Y,
                        surface: ImpactSurface::Stone,
                    });
                    msgs.write(SpawnVfxEvent::ShellCasing {
                        pos: Vec3::new(i as f32, 5.0, 0.0),
                        vel: Vec3::Y,
                        model: BrassModel::SmallGun,
                    });
                }
            }
            app.update();
            assert!(
                count_with::<ExpCombatDebris>(&mut app) <= MAX_EXP_COMBAT_DEBRIS,
                "frame {frame}: debris pool exceeded its cap"
            );
            assert!(
                count_with::<ShellCasingPhysics>(&mut app)
                    <= MAX_EXP_COMBAT_DEBRIS + MAX_SHELL_CASINGS
            );
        }
        assert_eq!(
            count_with::<ExpCombatDebris>(&mut app),
            MAX_EXP_COMBAT_DEBRIS
        );

        // Custom brushes without SURF_*STEPS map to stone: neutral stone chips (never wood /
        // snow), using the shared stone debris material.
        let surface = crate::bridge::net_loop::impact_surface_from_flags(0);
        assert_eq!(surface, ImpactSurface::Stone);
        let mut fresh = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        enable_visual_lab(&mut fresh, false, true, false);
        fresh
            .world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::ImpactSparks {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                surface,
            });
        fresh.update();
        let stone = fresh
            .world()
            .resource::<VfxEffectPresets>()
            .debris_stone_material
            .clone();
        let mut q = fresh
            .world_mut()
            .query_filtered::<&MeshMaterial3d<StandardMaterial>, With<ExpCombatDebris>>();
        let mats: Vec<_> = q.iter(fresh.world()).map(|m| m.0.clone()).collect();
        assert!(!mats.is_empty());
        assert!(mats.iter().all(|m| *m == stone));
    }

    fn effect_handles(app: &mut App) -> Vec<Handle<EffectAsset>> {
        let mut q = app.world_mut().query::<&ParticleEffect>();
        q.iter(app.world()).map(|pe| pe.handle.clone()).collect()
    }

    #[test]
    fn non_metal_impacts_never_emit_orange_sparks() {
        for (surface, expected) in [
            (ImpactSurface::Stone, "dust"),
            (ImpactSurface::Wood, "wood"),
            (ImpactSurface::Dirt, "dirt"),
            (ImpactSurface::Snow, "snow"),
            (ImpactSurface::Glass, "glass"),
            (ImpactSurface::Metal, "sparks"),
        ] {
            let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
            app.world_mut()
                .resource_mut::<Messages<SpawnVfxEvent>>()
                .write(SpawnVfxEvent::ImpactSparks {
                    pos: Vec3::ZERO,
                    normal: Vec3::Y,
                    surface,
                });
            app.update();
            let presets = app.world().resource::<VfxEffectPresets>().clone();
            let want = match expected {
                "dust" => presets.fx.impact_dust.clone(),
                "wood" => presets.fx.impact_wood.clone(),
                "dirt" => presets.fx.impact_dirt.clone(),
                "snow" => presets.fx.impact_snow.clone(),
                "glass" => presets.fx.impact_glass.clone(),
                _ => presets.impact_sparks.clone(),
            };
            let handles = effect_handles(&mut app);
            assert!(
                handles.contains(&want),
                "{surface:?} uses its {expected} burst"
            );
            assert_eq!(
                handles.contains(&presets.impact_sparks),
                surface == ImpactSurface::Metal,
                "{surface:?}: only metal sparks"
            );
        }
    }

    #[test]
    fn major_blasts_add_shockwave_smoke_and_dirt_stages() {
        let mut app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::Explosion {
                pos: Vec3::ZERO,
                radius: 128.0,
                kind: ExplosionKind::Dynamite,
            });
        app.update();
        let fx = app.world().resource::<VfxEffectPresets>().fx.clone();
        let handles = effect_handles(&mut app);
        for stage in [fx.shockwave, fx.blast_smoke, fx.blast_dirt] {
            assert!(handles.contains(&stage));
        }
    }

    #[test]
    fn brass_ejects_on_classic_and_gibs_bounce_and_linger() {
        let mut app = setup_vfx_test_app(VfxQuality::Classic, GoreSettings::default());
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::ShellCasing {
                pos: Vec3::ZERO,
                vel: Vec3::X * 60.0 + Vec3::Y * 100.0,
                model: BrassModel::SmallGun,
            });
            msgs.write(SpawnVfxEvent::GibBurst {
                pos: Vec3::ZERO,
                normal: Vec3::Y,
                scale: 1.0,
            });
        }
        app.update();
        let mut q = app
            .world_mut()
            .query::<(&WorldBounce, &EphemeralVfx, Has<GibChunk>)>();
        let all: Vec<_> = q
            .iter(app.world())
            .map(|(b, e, g)| (b.bounces_remaining, e.remaining_sec, g))
            .collect();
        assert!(
            all.iter().any(|&(b, _, gib)| !gib && b > 0),
            "Classic brass spawns and bounces by default"
        );
        let gibs: Vec<_> = all.iter().filter(|(_, _, g)| *g).collect();
        assert!(!gibs.is_empty());
        assert!(gibs.iter().all(|(b, life, _)| *b > 0 && *life >= 5.0));
    }

    /// Clip map of one solid floor slab whose top is at ET `z = 0`.
    fn floor_clip() -> etgold_physics::ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
            BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let (mins, maxs) = (
            glam::Vec3::new(-512.0, -512.0, -64.0),
            glam::Vec3::splat(512.0),
        );
        let maxs = glam::Vec3::new(maxs.x, maxs.y, 0.0);
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        };
        let bsp = etgold_bsp::BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/common/stone".to_owned(),
                surface_flags: 0,
                content_flags: etgold_physics::CONTENTS_SOLID as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096; 3]),
                leaf(1, [-4096; 3], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins: glam::Vec3::splat(-4096.0),
                maxs: glam::Vec3::splat(4096.0),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        etgold_physics::ClipMap::from_bsp(&bsp)
    }

    /// `#200` regression: Visual Lab brass / impact debris used to keep falling after its last
    /// bounce and sink through the floor; it must come to rest on it like default brass.
    #[test]
    fn combat_debris_comes_to_rest_on_the_floor_after_its_bounces() {
        let mut app = App::new();
        app.add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .insert_resource(MapCollision {
                clip: Some(std::sync::Arc::new(floor_clip())),
            })
            .add_systems(Update, tick_shell_casings);
        let debris = app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(60.0, 120.0, 0.0),
                    angular_velocity: Vec3::new(14.0, 9.0, 18.0),
                },
                ExpCombatDebris {
                    bounces_remaining: 3,
                },
            ))
            .id();
        for _ in 0..360 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(8));
            app.update();
        }
        let default_brass = app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(60.0, 120.0, 0.0),
                    angular_velocity: Vec3::ZERO,
                },
                WorldBounce {
                    bounces_remaining: 3,
                    bounce_factor: 0.4,
                },
            ))
            .id();
        for _ in 0..360 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(8));
            app.update();
        }
        let brass_y = app
            .world()
            .get::<Transform>(default_brass)
            .unwrap()
            .translation
            .y;
        assert!(
            (0.0..4.0).contains(&brass_y),
            "default brass rests (y = {brass_y})"
        );
        let y = app.world().get::<Transform>(debris).unwrap().translation.y;
        let phys = app.world().get::<ShellCasingPhysics>(debris).unwrap();
        assert!(
            (0.0..4.0).contains(&y),
            "debris rests on the floor (y = {y})"
        );
        assert_eq!(phys.velocity, Vec3::ZERO);
        assert_eq!(
            app.world()
                .get::<ExpCombatDebris>(debris)
                .unwrap()
                .bounces_remaining,
            0
        );
    }

    #[test]
    fn ordnance_snaps_to_the_nearest_cgame_multiplier() {
        for kind in ExplosionKind::ALL {
            assert_eq!(ExplosionKind::from_cgame_scale(kind.scale_factor()), kind);
        }
        assert_eq!(ExplosionKind::from_cgame_scale(0.2), ExplosionKind::Grenade);
        assert_eq!(
            ExplosionKind::from_cgame_scale(9.0),
            ExplosionKind::Airstrike
        );
        assert!(ExplosionKind::Dynamite.is_major() && !ExplosionKind::Grenade.is_major());
    }

    #[test]
    fn pliers_and_tools_emit_no_muzzle_light_while_firearms_do() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        let tool_sparks = app
            .world()
            .resource::<VfxEffectPresets>()
            .tool_sparks
            .clone();
        let muzzle_flash = app
            .world()
            .resource::<VfxEffectPresets>()
            .muzzle_flash
            .clone();

        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::ToolSparks {
                pos: Vec3::new(10.0, 20.0, 30.0),
                normal: Vec3::Y,
            });
            msgs.write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(10.0, 20.0, 30.0),
                dir: Vec3::NEG_Z,
                weapon_id: crate::vfx::routing::WP_PLIERS,
                follow_local_muzzle: true,
            });
            // Knife (1) and Syringe (11) must emit neither flash nor combat light.
            msgs.write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::ZERO,
                dir: Vec3::NEG_Z,
                weapon_id: 1,
                follow_local_muzzle: true,
            });
            msgs.write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::ZERO,
                dir: Vec3::NEG_Z,
                weapon_id: 11,
                follow_local_muzzle: true,
            });
        }
        app.update();

        let handles = effect_handles(&mut app);
        assert!(
            handles.contains(&tool_sparks),
            "WP_PLIERS must spawn subtle tool sparks"
        );
        assert!(
            !handles.contains(&muzzle_flash),
            "WP_PLIERS and tools must never spawn gunfire muzzle flash"
        );
        let lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            lights.is_empty(),
            "WP_PLIERS and tools must emit zero dynamic combat lights, got {lights:?}"
        );

        // Real firearm (MP40 = 3) emits both muzzle flash and its combat light.
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(5.0, 10.0, 15.0),
                dir: Vec3::NEG_Z,
                weapon_id: 3,
                follow_local_muzzle: false,
            });
        app.update();
        assert!(effect_handles(&mut app).contains(&muzzle_flash));
        let firearm_lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert_eq!(firearm_lights.len(), 1);
        assert_eq!(firearm_lights[0].kind, CombatLightKind::MuzzleFlash);
    }

    #[test]
    fn local_muzzle_flash_tracks_live_viewmodel_anchor_while_strafing() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        app.init_resource::<Time>()
            .init_resource::<crate::render::weapons::MuzzleAnchors>()
            .add_systems(Update, tick_ephemeral_vfx.after(handle_spawn_vfx_events));

        let initial_muzzle = Vec3::new(10.0, 50.0, -20.0);
        app.world_mut()
            .resource_mut::<crate::render::weapons::MuzzleAnchors>()
            .first_person = Some((0, initial_muzzle, Vec3::NEG_Z));
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(-100.0, 0.0, 0.0),
                dir: Vec3::X,
                weapon_id: 3,
                follow_local_muzzle: true,
            });
        app.update();

        // Player strafes laterally during the muzzle flash's short lifetime.
        let strafed_muzzle = Vec3::new(32.0, 50.0, -20.0);
        app.world_mut()
            .resource_mut::<crate::render::weapons::MuzzleAnchors>()
            .first_person = Some((0, strafed_muzzle, Vec3::NEG_Z));
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(16));
        app.update();

        let mut q = app.world_mut().query::<(&Transform, &LocalMuzzleFollow)>();
        let (tf, follow) = q
            .single(app.world())
            .expect("one active local muzzle flash emitter");
        assert!(follow.active);
        assert!(
            (tf.translation - strafed_muzzle).length() < 1e-4,
            "local muzzle flash must stay locked to live viewmodel anchor while strafing"
        );

        // `PostUpdate` sync snaps to the same-frame strafed anchor even when `MuzzleAnchors`
        // moves after `Update` (matching `sync_viewmodel_system` -> `TransformSystems::Propagate`).
        let post_update_muzzle = Vec3::new(48.0, 50.0, -20.0);
        app.add_systems(PostUpdate, sync_local_muzzle_vfx_system);
        app.world_mut()
            .resource_mut::<crate::render::weapons::MuzzleAnchors>()
            .first_person = Some((0, post_update_muzzle, Vec3::NEG_Z));
        app.update();
        let mut q = app.world_mut().query::<(&Transform, &LocalMuzzleFollow)>();
        let (tf, follow) = q
            .single(app.world())
            .expect("one active local muzzle flash emitter");
        assert!(follow.active);
        assert!(
            (tf.translation - post_update_muzzle).length() < 1e-4,
            "PostUpdate muzzle sync must lock emitter to same-frame viewmodel anchor"
        );
    }

    #[test]
    fn pooled_tracers_and_shells_reuse_entities_in_place_and_clear_on_map_change() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        app.init_resource::<Time>()
            .add_message::<SpawnDecalEvent>()
            .insert_resource(LoadedMapAssets {
                bsp: Some(std::sync::Arc::new(empty_bsp())),
                ..Default::default()
            })
            .add_systems(
                Update,
                (tick_tracers, tick_shell_casings, tick_ephemeral_vfx)
                    .after(handle_spawn_vfx_events),
            );
        app.update();

        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::Tracer {
                start: Vec3::ZERO,
                end: Vec3::new(0.0, 0.0, 50.0),
                color: Color::WHITE,
            });
            msgs.write(SpawnVfxEvent::ShellCasing {
                pos: Vec3::new(1.0, 2.0, 3.0),
                vel: Vec3::Y * 40.0,
                model: BrassModel::SmallGun,
            });
        }
        app.update();

        let tracer_id = app
            .world_mut()
            .query_filtered::<Entity, With<PooledTracer>>()
            .single(app.world())
            .expect("one pooled tracer");
        let shell_id = app
            .world_mut()
            .query_filtered::<Entity, With<PooledShellCasing>>()
            .single(app.world())
            .expect("one pooled shell casing");
        assert!(
            app.world()
                .get::<crate::vfx::fragments::FragmentModel>(shell_id)
                .is_none(),
            "pooled shell casings must not queue FragmentModel placeholder replacement"
        );

        // Expire both: they hide in place rather than despawning.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(10));
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(tracer_id),
            Some(&Visibility::Hidden)
        );
        assert!(!app.world().get::<PooledTracer>(tracer_id).unwrap().active);
        assert_eq!(
            app.world().get::<Visibility>(shell_id),
            Some(&Visibility::Hidden)
        );
        assert!(
            !app.world()
                .get::<PooledShellCasing>(shell_id)
                .unwrap()
                .active
        );

        // Next shot reuses the exact same entities in place.
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            msgs.write(SpawnVfxEvent::Tracer {
                start: Vec3::X * 10.0,
                end: Vec3::new(10.0, 0.0, 80.0),
                color: Color::srgb(1.0, 0.5, 0.2),
            });
            msgs.write(SpawnVfxEvent::ShellCasing {
                pos: Vec3::new(20.0, 30.0, 40.0),
                vel: Vec3::X * 50.0,
                model: BrassModel::SmallGun,
            });
        }
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(1));
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<PooledTracer>>()
                .single(app.world())
                .unwrap(),
            tracer_id
        );
        assert_eq!(
            app.world().get::<Visibility>(tracer_id),
            Some(&Visibility::Inherited)
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<PooledShellCasing>>()
                .single(app.world())
                .unwrap(),
            shell_id
        );
        assert_eq!(
            app.world().get::<Visibility>(shell_id),
            Some(&Visibility::Inherited)
        );

        // Map swap despawns pooled tracers and pooled shell casings cleanly.
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp =
            Some(std::sync::Arc::new(empty_bsp()));
        app.update();
        assert_eq!(count_with::<TracerBeam>(&mut app), 0);
        assert_eq!(count_with::<PooledShellCasing>(&mut app), 0);
    }

    #[test]
    fn idle_vfx_frame_does_not_mark_presets_changed() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        app.update();
        let before = app
            .world()
            .resource_ref::<VfxEffectPresets>()
            .last_changed();
        app.update();
        let after = app
            .world()
            .resource_ref::<VfxEffectPresets>()
            .last_changed();
        assert_eq!(
            before, after,
            "empty SpawnVfxEvent frames must not dereference ResMut<VfxEffectPresets>"
        );
    }

    #[test]
    fn shell_casing_ballistics_are_frame_rate_independent_across_60_240_360_fps() {
        let simulate = |fps: u32| -> (Vec3, Vec3, Quat) {
            let mut app = App::new();
            app.add_message::<SpawnDecalEvent>()
                .init_resource::<Time>()
                .add_systems(Update, tick_shell_casings);
            let shell = app
                .world_mut()
                .spawn((
                    Transform::from_translation(Vec3::new(0.0, 200.0, 0.0)),
                    ShellCasingPhysics {
                        velocity: Vec3::new(80.0, 140.0, -45.0),
                        angular_velocity: Vec3::new(6.0, 10.0, -4.0),
                    },
                ))
                .id();
            let step = std::time::Duration::from_secs_f64(1.0 / f64::from(fps));
            for _ in 0..fps {
                app.world_mut().resource_mut::<Time>().advance_by(step);
                app.update();
            }
            let tf = *app.world().get::<Transform>(shell).unwrap();
            let vel = app
                .world()
                .get::<ShellCasingPhysics>(shell)
                .unwrap()
                .velocity;
            (tf.translation, vel, tf.rotation)
        };

        let (p60, v60, r60) = simulate(60);
        let (p240, v240, r240) = simulate(240);
        let (p360, v360, r360) = simulate(360);

        // Exact closed-form kinematics after 1.0 s: y = 200 + 140*1 - 0.5*640*1^2 = 20.0.
        for (p, v, r) in [(p60, v60, r60), (p240, v240, r240), (p360, v360, r360)] {
            assert!((p.y - 20.0).abs() < 1e-2, "ballistic y={}", p.y);
            assert!((p - p60).length() < 1e-2, "pos diverged: {p:?} vs {p60:?}");
            assert!((v - v60).length() < 1e-2, "vel diverged: {v:?} vs {v60:?}");
            assert!(
                r.angle_between(r60) < 1e-2,
                "spin diverged: {} rad",
                r.angle_between(r60)
            );
        }

        // Huge single-frame hitch (5 s) is clamped to MAX_VISUAL_DT_SEC (0.1 s) for motion.
        let mut hitch_app = App::new();
        hitch_app
            .add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .add_systems(Update, tick_shell_casings);
        let shell = hitch_app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 200.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::ZERO,
                    angular_velocity: Vec3::ZERO,
                },
            ))
            .id();
        hitch_app
            .world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(5));
        hitch_app.update();
        let hitch_y = hitch_app
            .world()
            .get::<Transform>(shell)
            .unwrap()
            .translation
            .y;
        // 0.1 s drop from rest: 200 - 0.5 * 640 * 0.01 = 196.8 (not -7800).
        assert!((hitch_y - 196.8).abs() < 1e-2, "hitch y={hitch_y}");
    }

    fn water_clip() -> etgold_physics::ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
            BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mins = glam::Vec3::new(-4096.0, -4096.0, -4096.0);
        let maxs = glam::Vec3::new(4096.0, 4096.0, 4096.0);
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        };
        let bsp = etgold_bsp::BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/liquids/water".to_owned(),
                surface_flags: 0,
                content_flags: etgold_physics::contents::CONTENTS_WATER as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096; 3]),
                leaf(1, [-4096; 3], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins,
                maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        etgold_physics::ClipMap::from_bsp(&bsp)
    }

    #[test]
    fn silenced_flashless_underwater_and_cvar_gated_muzzle_dlights() {
        // Pure `.weap` rules: missing `flashModel`, missing `flashDlightColor`, zero RGB,
        // underwater (`MASK_WATER`), and `cg_muzzleFlash` / `cg_muzzleFlashDlight`.
        let silenced = etgold_models::WeaponFile {
            flash_dlight_color: Some([1.0, 0.6, 0.23]),
            ..etgold_models::WeaponFile::default()
        };
        assert!(
            muzzle_flash_dlight_color(&silenced, true, 1, 0, false).is_none(),
            "silenced weapon without flashModel must emit no muzzle dlight"
        );

        let mut no_color = etgold_models::WeaponFile {
            first_person: etgold_models::WeaponViewModel {
                flash_model: Some("models/weapons2/mp40/v_mp40_flash.mdc".into()),
                ..etgold_models::WeaponViewModel::default()
            },
            ..etgold_models::WeaponFile::default()
        };
        assert!(
            muzzle_flash_dlight_color(&no_color, true, 1, 0, false).is_none(),
            "missing flashDlightColor must not fall back to bright orange"
        );
        no_color.flash_dlight_color = Some([0.0, 0.0, 0.0]);
        assert!(
            muzzle_flash_dlight_color(&no_color, true, 1, 0, false).is_none(),
            "zero RGB flashDlightColor must emit no muzzle dlight"
        );

        no_color.flash_dlight_color = Some([1.0, 0.6, 0.23]);
        assert!(muzzle_flash_dlight_color(&no_color, true, 1, 0, false).is_some());
        assert!(
            muzzle_flash_dlight_color(&no_color, true, 1, 0, true).is_none(),
            "underwater muzzle must emit no dlight"
        );
        assert!(muzzle_flash_dlight_color(&no_color, true, 0, 0, false).is_none());
        assert!(muzzle_flash_dlight_color(&no_color, true, 2, 0, false).is_none());
        assert!(muzzle_flash_dlight_color(&no_color, true, 1, 1, false).is_none());
        assert!(muzzle_flash_dlight_color(&no_color, true, 0, 2, false).is_some());
        assert!(muzzle_flash_dlight_color(&no_color, true, 0, 3, false).is_none());
        no_color.third_person.flash_model = Some("models/weapons2/mp40/mp40_flash.mdc".into());
        assert!(muzzle_flash_dlight_color(&no_color, false, 2, 0, false).is_some());
        assert!(muzzle_flash_dlight_color(&no_color, false, 0, 3, false).is_some());

        // End-to-end Bevy app: silenced weapons (Sten = 10, Silenced Luger = 14,
        // Silenced Colt = 39, MP34 = 54) emit neither flash nor combat light.
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        {
            let mut msgs = app.world_mut().resource_mut::<Messages<SpawnVfxEvent>>();
            for weapon_id in [10_u16, 14, 39, 45, 46, 54] {
                msgs.write(SpawnVfxEvent::MuzzleFlash {
                    pos: Vec3::new(0.0, 20.0, 0.0),
                    dir: Vec3::NEG_Z,
                    weapon_id,
                    follow_local_muzzle: true,
                });
            }
        }
        app.update();
        let lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            lights.is_empty(),
            "silenced weapons must emit zero muzzle dlights, got {lights:?}"
        );

        // Underwater MP40 shot emits no muzzle dlight.
        app.insert_resource(MapCollision {
            clip: Some(std::sync::Arc::new(water_clip())),
        });
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(0.0, 20.0, 0.0),
                dir: Vec3::NEG_Z,
                weapon_id: 3,
                follow_local_muzzle: true,
            });
        app.update();
        let underwater_lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            underwater_lights.is_empty(),
            "underwater muzzle flash must emit no dlight"
        );

        // Dry MP40 shot with `cg_muzzleFlashDlight 1` suppresses muzzle dlight.
        app.world_mut().remove_resource::<MapCollision>();
        let mut store = crate::ui::CvarStore::default();
        let _ = store
            .0
            .register("cg_muzzleFlashDlight", "1", etgold_cvar::CvarFlags::ARCHIVE);
        app.insert_resource(store);
        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::MuzzleFlash {
                pos: Vec3::new(0.0, 20.0, 0.0),
                dir: Vec3::NEG_Z,
                weapon_id: 3,
                follow_local_muzzle: true,
            });
        app.update();
        let cvar_lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            cvar_lights.is_empty(),
            "cg_muzzleFlashDlight 1 must suppress muzzle dlight"
        );
    }

    #[test]
    fn melee_impact_spawns_subtle_dust_without_explosion_debris_or_light() {
        let mut app = setup_vfx_test_app(VfxQuality::Enhanced, GoreSettings::default());
        let impact_dust = app
            .world()
            .resource::<VfxEffectPresets>()
            .fx
            .impact_dust
            .clone();
        let fireball = app
            .world()
            .resource::<VfxEffectPresets>()
            .explosion_fireball
            .clone();

        app.world_mut()
            .resource_mut::<Messages<SpawnVfxEvent>>()
            .write(SpawnVfxEvent::MeleeImpact {
                pos: Vec3::new(10.0, 0.0, 20.0),
                normal: Vec3::Y,
                surface: ImpactSurface::Dirt,
            });
        app.update();

        let handles = effect_handles(&mut app);
        assert!(
            handles.contains(&impact_dust),
            "melee ground hit must spawn a subtle dust puff"
        );
        assert!(
            !handles.contains(&fireball),
            "melee ground hit must never spawn an explosion fireball"
        );
        let lights: Vec<_> = app
            .world()
            .resource::<Messages<SpawnCombatLightEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            lights.is_empty(),
            "melee ground hit must emit zero dynamic combat lights, got {lights:?}"
        );
        let mut debris_q = app.world_mut().query::<&ExpCombatDebris>();
        let debris_count = debris_q.iter(app.world()).count();
        assert_eq!(
            debris_count, 0,
            "melee ground hit must not spawn 3D bouncing debris chunks"
        );
    }

    /// Clip map of one brush box with configurable `content_flags` (ET Z-up mins/maxs).
    fn box_clip(mins: glam::Vec3, maxs: glam::Vec3, content_flags: u32) -> etgold_physics::ClipMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
            BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        for (normal, dist) in [
            (glam::Vec3::X, maxs.x),
            (-glam::Vec3::X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (-glam::Vec3::Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (-glam::Vec3::Z, -mins.z),
        ] {
            brush_sides.push(BspBrushSide {
                plane_num: planes.len() as i32,
                shader_num: 0,
            });
            planes.push(BspPlane { normal, dist });
        }
        let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins: lmins,
            maxs: lmaxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        };
        let bsp = etgold_bsp::BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![BspShader {
                name: "textures/common/box".to_owned(),
                surface_flags: 0,
                content_flags: content_flags as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096; 3]),
                leaf(1, [-4096; 3], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: vec![0],
            models: vec![BspModel {
                mins: glam::Vec3::splat(-4096.0),
                maxs: glam::Vec3::splat(4096.0),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            }],
            brushes: vec![BspBrush {
                first_side: 0,
                num_sides: 6,
                shader_num: 0,
            }],
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        etgold_physics::ClipMap::from_bsp(&bsp)
    }

    #[test]
    fn gib_chunk_settles_on_floor_with_single_blood_mark_and_bounces_off_walls() {
        // 1. Floor settling: DEFAULT_GRAVITY (800), stops blood trail, stamps 1 mark (16..=47 u).
        let mut app = App::new();
        app.add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .insert_resource(MapCollision {
                clip: Some(std::sync::Arc::new(floor_clip())),
            })
            .add_systems(Update, tick_shell_casings);
        let mut trail_id = Entity::PLACEHOLDER;
        let gib = app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 40.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(20.0, 120.0, 0.0),
                    angular_velocity: Vec3::new(0.2, 2.0, 0.1),
                },
                WorldBounce {
                    bounces_remaining: 1,
                    bounce_factor: 0.3,
                },
                GibChunk::default(),
            ))
            .with_children(|c| {
                trail_id = c
                    .spawn((
                        GibBloodTrail,
                        EffectSpawner::new(&SpawnerSettings::rate(36.0.into())),
                    ))
                    .id();
            })
            .id();

        let mut stamped = Vec::new();
        for _ in 0..240 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(8));
            app.update();
            stamped.extend(
                app.world()
                    .resource::<Messages<SpawnDecalEvent>>()
                    .iter_current_update_messages()
                    .cloned(),
            );
        }
        let gib_state = app.world().get::<GibChunk>(gib).unwrap();
        assert!(gib_state.stationary, "gib must settle on the floor");
        assert!(!gib_state.can_leave_mark, "LEMT_BLOOD cleared after mark");
        assert_eq!(
            app.world().get::<ShellCasingPhysics>(gib).unwrap().velocity,
            Vec3::ZERO
        );
        assert!(
            !app.world().get::<EffectSpawner>(trail_id).unwrap().active,
            "blood trail must stop on rest"
        );
        assert_eq!(stamped.len(), 1, "gib must stamp exactly one blood mark");
        assert_eq!(stamped[0].kind, DecalKind::Blood);
        assert!((16.0..=47.0).contains(&stamped[0].radius));

        // 2. Vertical wall bounce: never freezes against a vertical wall (n.y == 0).
        let wall = box_clip(
            glam::Vec3::new(20.0, -256.0, -256.0),
            glam::Vec3::new(64.0, 256.0, 256.0),
            etgold_physics::CONTENTS_SOLID,
        );
        let mut wall_app = App::new();
        wall_app
            .add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .insert_resource(MapCollision {
                clip: Some(std::sync::Arc::new(wall)),
            })
            .add_systems(Update, tick_shell_casings);
        let wall_gib = wall_app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(10.0, 100.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(150.0, 0.0, 0.0),
                    angular_velocity: Vec3::ZERO,
                },
                WorldBounce {
                    bounces_remaining: 1,
                    bounce_factor: 0.3,
                },
                GibChunk::default(),
            ))
            .id();
        for _ in 0..20 {
            wall_app
                .world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(10));
            wall_app.update();
        }
        let wg = wall_app.world().get::<GibChunk>(wall_gib).unwrap();
        let wp = wall_app
            .world()
            .get::<ShellCasingPhysics>(wall_gib)
            .unwrap();
        assert!(!wg.stationary, "wall hit must not freeze gib mid-air");
        assert!(wp.velocity.x < 0.0, "must reflect away from wall");
        assert!(wp.velocity.y < 0.0, "must continue falling under gravity");

        // 3. CONTENTS_NODROP pit: despawns immediately on contact (`CG_AddFragment`).
        let nodrop = box_clip(
            glam::Vec3::new(-512.0, -512.0, -64.0),
            glam::Vec3::new(512.0, 512.0, 0.0),
            etgold_physics::CONTENTS_SOLID | etgold_physics::CONTENTS_NODROP,
        );
        let mut pit_app = App::new();
        pit_app
            .add_message::<SpawnDecalEvent>()
            .init_resource::<Time>()
            .insert_resource(MapCollision {
                clip: Some(std::sync::Arc::new(nodrop)),
            })
            .add_systems(Update, tick_shell_casings);
        let pit_gib = pit_app
            .world_mut()
            .spawn((
                Transform::from_translation(Vec3::new(0.0, 4.0, 0.0)),
                ShellCasingPhysics {
                    velocity: Vec3::new(0.0, -200.0, 0.0),
                    angular_velocity: Vec3::ZERO,
                },
                WorldBounce {
                    bounces_remaining: 1,
                    bounce_factor: 0.3,
                },
                GibChunk::default(),
            ))
            .id();
        for _ in 0..10 {
            pit_app
                .world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(10));
            pit_app.update();
        }
        assert!(
            pit_app.world().get_entity(pit_gib).is_err(),
            "gib hitting CONTENTS_NODROP must despawn"
        );
    }
}
