//! GPU particle presets (`bevy_hanabi 0.20.0`), VFX quality settings, and combat event spawning.

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, ExprWriter, Gradient, LinearDragModifier, OrientMode,
    OrientModifier, ParticleEffect, RoundModifier, SetAttributeModifier, SetPositionSphereModifier,
    SetVelocitySphereModifier, ShapeDimension, SimulationSpace, SizeOverLifetimeModifier,
    SpawnerSettings,
};
use serde::{Deserialize, Serialize};

use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    SpawnCombatLightEvent,
};
use crate::vfx::smoke::{
    SmokeFairnessSpec, build_burning_tank_smoke_effect, build_covert_smoke_effect,
    smoke_fairness_spec, spawn_smoke_plume,
};

/// Global VFX fidelity tier controlling particle density, soft-fade blending,
/// combat dynamic-light budgets, and weather density.
///
/// Crucially, tactical smoke ([`SmokeKind::CovertSmoke`]) maintains identical
/// occlusion radius and core opacity across all tiers so lower settings never
/// grant a competitive visibility advantage.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VfxQuality {
    /// High-density GPU particles, soft edge fades, up to 16 dynamic combat lights.
    Ultra,
    /// Default modernized W:ET visual preset with soft particles and up to 8 dynamic lights.
    #[default]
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
            Self::Ultra => 900,
            Self::Enhanced => 450,
            Self::Classic => 160,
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
    Panzerfaust,
    Dynamite,
    Artillery,
    Airstrike,
}

impl ExplosionKind {
    /// Visual blast scale relative to a standard hand grenade.
    #[must_use]
    pub const fn scale_factor(self) -> f32 {
        match self {
            Self::Grenade => 1.0,
            Self::Panzerfaust => 1.25,
            Self::Dynamite => 1.75,
            Self::Artillery => 2.0,
            Self::Airstrike => 2.25,
        }
    }

    /// Peak dynamic combat light luminous power in lumens.
    #[must_use]
    pub const fn light_intensity(self) -> f32 {
        match self {
            Self::Grenade => 120_000.0,
            Self::Panzerfaust => 180_000.0,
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
            Self::Panzerfaust => 340.0,
            Self::Dynamite => 480.0,
            Self::Artillery => 520.0,
            Self::Airstrike => 560.0,
        }
    }

    /// Dynamic combat light tint.
    #[must_use]
    pub const fn light_color(self) -> Color {
        match self {
            Self::Grenade | Self::Panzerfaust => Color::srgb(1.0, 0.58, 0.18),
            Self::Dynamite => Color::srgb(1.0, 0.68, 0.25),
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
}

impl ImpactSurface {
    /// Associated persistent decal kind, if any.
    #[must_use]
    pub const fn decal_kind(self) -> DecalKind {
        match self {
            Self::Flesh => DecalKind::Blood,
            Self::Metal | Self::Wood | Self::Stone | Self::Snow => DecalKind::BulletHole,
        }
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
    },
    ImpactSparks {
        pos: Vec3,
        normal: Vec3,
        surface: ImpactSurface,
    },
    FlamethrowerJet {
        pos: Vec3,
        dir: Vec3,
    },
    ShellCasing {
        pos: Vec3,
        vel: Vec3,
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
}

/// Pre-built `bevy_hanabi` [`EffectAsset`] handles and shared meshes/materials for combat VFX.
#[derive(Resource, Clone)]
pub struct VfxEffectPresets {
    pub explosion_fireball: Handle<EffectAsset>,
    pub explosion_embers: Handle<EffectAsset>,
    pub muzzle_flash: Handle<EffectAsset>,
    pub impact_sparks: Handle<EffectAsset>,
    pub flamethrower_jet: Handle<EffectAsset>,
    pub smoke_covert_enhanced: Handle<EffectAsset>,
    pub smoke_covert_classic: Handle<EffectAsset>,
    pub smoke_burning_tank: Handle<EffectAsset>,
    pub shell_casing_mesh: Handle<Mesh>,
    pub shell_casing_material: Handle<StandardMaterial>,
    pub tracer_mesh: Handle<Mesh>,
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

/// Startup system registering all `bevy_hanabi` [`EffectAsset`] presets and helper meshes.
pub fn init_vfx_presets(
    mut commands: Commands,
    mut effects: ResMut<Assets<EffectAsset>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let explosion_fireball = effects.add(build_explosion_fireball_effect());
    let explosion_embers = effects.add(build_explosion_embers_effect());
    let muzzle_flash = effects.add(build_muzzle_flash_effect());
    let impact_sparks = effects.add(build_impact_sparks_effect());
    let flamethrower_jet = effects.add(build_flamethrower_jet_effect());
    let smoke_covert_enhanced = effects.add(build_covert_smoke_effect(VfxQuality::Enhanced));
    let smoke_covert_classic = effects.add(build_covert_smoke_effect(VfxQuality::Classic));
    let smoke_burning_tank = effects.add(build_burning_tank_smoke_effect());

    let shell_casing_mesh = meshes.add(Cuboid::new(0.8, 0.8, 2.2));
    let shell_casing_material = materials.add(StandardMaterial {
        base_color: Color::srgb(0.86, 0.69, 0.28),
        metallic: 0.9,
        perceptual_roughness: 0.28,
        ..default()
    });
    let tracer_mesh = meshes.add(Cuboid::new(0.45, 0.45, 1.0));

    commands.insert_resource(VfxEffectPresets {
        explosion_fireball,
        explosion_embers,
        muzzle_flash,
        impact_sparks,
        flamethrower_jet,
        smoke_covert_enhanced,
        smoke_covert_classic,
        smoke_burning_tank,
        shell_casing_mesh,
        shell_casing_material,
        tracer_mesh,
    });
}

/// Builds the GPU fireball burst effect for grenades, panzerfausts, dynamite, and artillery.
#[must_use]
pub fn build_explosion_fireball_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(4.0, 3.2, 1.6, 1.0));
    color_gradient.add_key(0.22, Vec4::new(2.8, 1.1, 0.2, 0.95));
    color_gradient.add_key(0.55, Vec4::new(0.55, 0.22, 0.08, 0.65));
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
    let roundness = writer.lit(1.0).expr();

    EffectAsset::new(256, SpawnerSettings::once(72.0.into()), writer.finish())
        .with_name("et_explosion_fireball")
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
        .render(RoundModifier { roundness })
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

    EffectAsset::new(256, SpawnerSettings::once(96.0.into()), writer.finish())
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
}

/// Builds a crisp, short-lived weapon muzzle flash burst.
#[must_use]
pub fn build_muzzle_flash_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.8, 2.9, 1.2, 1.0));
    color_gradient.add_key(0.5, Vec4::new(2.2, 1.0, 0.25, 0.7));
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
    let roundness = writer.lit(1.0).expr();

    EffectAsset::new(64, SpawnerSettings::once(18.0.into()), writer.finish())
        .with_name("et_muzzle_flash")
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
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(RoundModifier { roundness })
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

    EffectAsset::new(96, SpawnerSettings::once(24.0.into()), writer.finish())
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
}

/// Builds a directional flamethrower fire stream projected along the emitter's local `+Z` axis.
#[must_use]
pub fn build_flamethrower_jet_effect() -> EffectAsset {
    let mut color_gradient = Gradient::new();
    color_gradient.add_key(0.0, Vec4::new(3.2, 2.4, 1.1, 0.95));
    color_gradient.add_key(0.3, Vec4::new(2.5, 0.95, 0.15, 0.85));
    color_gradient.add_key(0.75, Vec4::new(0.9, 0.22, 0.04, 0.45));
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
    let roundness = writer.lit(1.0).expr();

    EffectAsset::new(128, SpawnerSettings::once(22.0.into()), writer.finish())
        .with_name("et_flamethrower_jet")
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
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(RoundModifier { roundness })
}

/// Consumes [`SpawnVfxEvent`] messages and spawns Hanabi effects, tracers, shell casings,
/// smoke plumes, and companion combat lights/decals.
#[allow(clippy::too_many_arguments)]
pub fn handle_spawn_vfx_events(
    mut commands: Commands,
    mut events: MessageReader<SpawnVfxEvent>,
    quality: Res<VfxQuality>,
    presets: Option<Res<VfxEffectPresets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut light_writer: MessageWriter<SpawnCombatLightEvent>,
    mut decal_writer: MessageWriter<SpawnDecalEvent>,
    gore: Option<Res<GoreSettings>>,
) {
    let gore = gore.map(|g| *g).unwrap_or_default();
    let Some(presets) = presets else {
        // Drain messages even before startup presets exist so nothing piles up.
        events.clear();
        return;
    };

    for event in events.read() {
        match event {
            SpawnVfxEvent::Explosion { pos, radius, kind } => {
                let scale = (*radius / 128.0).clamp(0.45, 3.0) * kind.scale_factor();
                commands.spawn((
                    ParticleEffect::new(presets.explosion_fireball.clone()),
                    Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                    EphemeralVfx { remaining_sec: 1.5 },
                ));
                if *quality != VfxQuality::Classic
                    || matches!(
                        kind,
                        ExplosionKind::Dynamite
                            | ExplosionKind::Artillery
                            | ExplosionKind::Airstrike
                    )
                {
                    commands.spawn((
                        ParticleEffect::new(presets.explosion_embers.clone()),
                        Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                        EphemeralVfx { remaining_sec: 1.8 },
                    ));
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
                weapon_id: _,
            } => {
                let forward = dir.normalize_or(Vec3::Z);
                let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                commands.spawn((
                    ParticleEffect::new(presets.muzzle_flash.clone()),
                    Transform::from_translation(*pos).with_rotation(rot),
                    EphemeralVfx {
                        remaining_sec: 0.12,
                    },
                ));
                light_writer.write(SpawnCombatLightEvent {
                    pos: *pos + forward * 8.0,
                    color: Color::srgb(1.0, 0.78, 0.36),
                    intensity: 45_000.0,
                    range: 140.0,
                    duration_sec: MUZZLE_FLASH_DECAY_SEC,
                    kind: CombatLightKind::MuzzleFlash,
                });
            }
            SpawnVfxEvent::ImpactSparks {
                pos,
                normal,
                surface,
            } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                commands.spawn((
                    ParticleEffect::new(presets.impact_sparks.clone()),
                    Transform::from_translation(*pos).with_rotation(rot),
                    EphemeralVfx { remaining_sec: 0.6 },
                ));
                decal_writer.write(SpawnDecalEvent {
                    pos: *pos,
                    normal: up,
                    radius: match surface {
                        ImpactSurface::Flesh => 6.0,
                        _ => 3.5,
                    },
                    kind: surface.decal_kind(),
                });
            }
            SpawnVfxEvent::FlamethrowerJet { pos, dir } => {
                let forward = dir.normalize_or(Vec3::Z);
                let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                commands.spawn((
                    ParticleEffect::new(presets.flamethrower_jet.clone()),
                    Transform::from_translation(*pos).with_rotation(rot),
                    EphemeralVfx { remaining_sec: 0.8 },
                ));
                light_writer.write(SpawnCombatLightEvent {
                    pos: *pos + forward * 32.0,
                    color: Color::srgb(1.0, 0.52, 0.14),
                    intensity: 85_000.0,
                    range: 200.0,
                    duration_sec: FLAMETHROWER_DECAY_SEC,
                    kind: CombatLightKind::Flamethrower,
                });
            }
            SpawnVfxEvent::ShellCasing { pos, vel } => {
                let Some(lifetime) = gore.brass_lifetime_secs() else {
                    continue;
                };
                if *quality == VfxQuality::Classic {
                    continue;
                }
                commands.spawn((
                    Mesh3d(presets.shell_casing_mesh.clone()),
                    MeshMaterial3d(presets.shell_casing_material.clone()),
                    Transform::from_translation(*pos),
                    ShellCasingPhysics {
                        velocity: *vel,
                        angular_velocity: Vec3::new(14.0, 9.0, 18.0),
                    },
                    EphemeralVfx {
                        remaining_sec: lifetime,
                    },
                ));
            }
            SpawnVfxEvent::SmokePlume {
                pos,
                radius,
                duration_sec,
                kind,
            } => {
                spawn_smoke_plume(
                    &mut commands,
                    &presets,
                    *quality,
                    *pos,
                    *radius,
                    *duration_sec,
                    *kind,
                );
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
                let linear = color.to_linear();
                let mat = materials.add(StandardMaterial {
                    base_color: *color,
                    emissive: LinearRgba::new(
                        linear.red * 4.0,
                        linear.green * 4.0,
                        linear.blue * 4.0,
                        1.0,
                    ),
                    unlit: true,
                    alpha_mode: AlphaMode::Add,
                    ..default()
                });
                commands.spawn((
                    Mesh3d(presets.tracer_mesh.clone()),
                    MeshMaterial3d(mat),
                    Transform::from_translation(midpoint)
                        .with_rotation(rot)
                        .with_scale(Vec3::new(width, width, streak)),
                    TracerBeam,
                    TracerFlight { velocity },
                    EphemeralVfx {
                        remaining_sec: flight_sec,
                    },
                ));
            }
        }
    }
}

/// Despawns transient VFX entities once their [`EphemeralVfx::remaining_sec`] timer expires.
pub fn tick_ephemeral_vfx(
    mut commands: Commands,
    time: Res<Time>,
    mut query: Query<(Entity, &mut EphemeralVfx)>,
) {
    let dt = time.delta_secs();
    for (entity, mut vfx) in &mut query {
        vfx.remaining_sec -= dt;
        if vfx.remaining_sec <= 0.0 {
            commands.entity(entity).despawn();
        }
    }
}

/// Moves tracer streaks along their bullet path.
pub fn tick_tracers(time: Res<Time>, mut query: Query<(&mut Transform, &TracerFlight)>) {
    let dt = time.delta_secs();
    for (mut transform, flight) in &mut query {
        transform.translation += flight.velocity * dt;
    }
}

/// Integrates ballistic gravity and spin for ejected shell casings.
pub fn tick_shell_casings(
    time: Res<Time>,
    mut query: Query<(&mut Transform, &mut ShellCasingPhysics)>,
) {
    let dt = time.delta_secs();
    for (mut transform, mut phys) in &mut query {
        phys.velocity.y -= 640.0 * dt;
        transform.translation += phys.velocity * dt;
        let spin = phys.angular_velocity * dt;
        transform.rotate_x(spin.x);
        transform.rotate_y(spin.y);
        transform.rotate_z(spin.z);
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
}
