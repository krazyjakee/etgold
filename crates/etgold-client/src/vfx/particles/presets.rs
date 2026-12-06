//! Combat effect presets: the `bevy_hanabi` assets and helper meshes/materials built at startup.

use bevy::prelude::*;
use bevy_hanabi::EffectAsset;

use super::gib_meshes::GibStumpMeshes;
use super::{TracerMaterialCache, VfxEffectPresets, VfxQuality};
use crate::vfx::effects::{DEFAULT_SPEC, EffectLibrary, FxSpec, Size, Velocity, build_with_depth};
use crate::vfx::soft_particles::SoftDepthParams;
use crate::vfx::sprites::{VfxSpriteKind, VfxSpriteTextures};

impl VfxEffectPresets {
    /// Selects the soft or classic hard-edge fireball preset according to `quality`.
    #[must_use]
    pub fn fireball_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.explosion_fireball.clone()
        } else {
            self.explosion_fireball_classic.clone()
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

    /// Selects the soft or classic hard-edge dark crimson gib junction blood preset according to
    /// `quality`.
    #[must_use]
    pub fn gib_junction_blood_for(&self, quality: VfxQuality) -> Handle<EffectAsset> {
        if quality.soft_particles_enabled() {
            self.gib_junction_blood.clone()
        } else {
            self.gib_junction_blood_classic.clone()
        }
    }

    /// Maps a hard fire/explosion effect handle to its scene-depth soft variant.
    #[must_use]
    pub fn soft_depth_variant_for(
        &self,
        handle: &Handle<EffectAsset>,
    ) -> Option<Handle<EffectAsset>> {
        if *handle == self.explosion_fireball || *handle == self.explosion_fireball_classic {
            Some(self.explosion_fireball_soft_depth.clone())
        } else if *handle == self.explosion_flash {
            Some(self.explosion_flash_soft_depth.clone())
        } else if *handle == self.flamethrower_jet || *handle == self.flamethrower_jet_classic {
            Some(self.flamethrower_jet_soft_depth.clone())
        } else if *handle == self.fx.fire {
            Some(self.fx.fire_soft_depth.clone())
        } else if *handle == self.fx.flame_stream {
            Some(self.fx.flame_stream_soft_depth.clone())
        } else {
            None
        }
    }
}

/// Startup system registering all `bevy_hanabi` [`EffectAsset`] presets and helper meshes.
pub fn init_vfx_presets(
    mut commands: Commands,
    mut effects: ResMut<Assets<EffectAsset>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
) {
    let mut fx = |spec: &FxSpec| effects.add(build_with_depth(spec, None));
    let explosion_fireball = fx(&EXPLOSION_FIREBALL);
    let explosion_fireball_classic = fx(&EXPLOSION_FIREBALL_CLASSIC);
    let explosion_flash = fx(&EXPLOSION_FLASH);
    let explosion_pressure_ring = fx(&EXPLOSION_PRESSURE_RING);
    let explosion_embers = fx(&EXPLOSION_EMBERS);
    let impact_sparks = fx(&IMPACT_SPARKS);
    let tool_sparks = fx(&TOOL_SPARKS);
    let blood_puff = fx(&BLOOD_PUFF);
    let blood_puff_classic = fx(&BLOOD_PUFF_CLASSIC);
    let blood_droplets = fx(&BLOOD_DROPLETS);
    let blood_charred_bits = fx(&BLOOD_CHARRED_BITS);
    let gib_burst = fx(&GIB_BURST);
    let gib_burst_classic = fx(&GIB_BURST_CLASSIC);
    let gib_droplets = fx(&GIB_DROPLETS);
    let gib_burnt_bits = fx(&GIB_BURNT_BITS);
    let gib_burnt_soot = fx(&GIB_BURNT_SOOT);
    let gib_junction_blood = fx(&GIB_JUNCTION_BLOOD);
    let gib_junction_blood_classic = fx(&GIB_JUNCTION_BLOOD_CLASSIC);
    let flamethrower_jet = fx(&FLAMETHROWER_JET);
    let flamethrower_jet_classic = fx(&FLAMETHROWER_JET_CLASSIC);
    let fire = Some(SoftDepthParams::FIRE);
    let explosion_fireball_soft_depth = effects.add(build_with_depth(&EXPLOSION_FIREBALL, fire));
    let explosion_flash_soft_depth = effects.add(build_with_depth(&EXPLOSION_FLASH, fire));
    let flamethrower_jet_soft_depth = effects.add(build_with_depth(&FLAMETHROWER_JET, fire));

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
    let gib_stumps = GibStumpMeshes::build(&mut meshes, &mut materials);
    let gib_chunk_mesh = gib_stumps.leg_stump.clone();
    let gib_chunk_material = gib_stumps.flesh_material.clone();
    let tracer_mesh = meshes.add(Cuboid::new(0.45, 0.45, 1.0));

    commands.insert_resource(VfxEffectPresets {
        explosion_fireball,
        explosion_fireball_classic,
        explosion_flash,
        explosion_flash_soft_depth,
        explosion_pressure_ring,
        explosion_embers,
        impact_sparks,
        tool_sparks,
        blood_puff,
        blood_puff_classic,
        blood_droplets,
        blood_charred_bits,
        gib_burst,
        gib_burst_classic,
        gib_droplets,
        gib_burnt_bits,
        gib_burnt_soot,
        gib_junction_blood,
        gib_junction_blood_classic,
        flamethrower_jet,
        flamethrower_jet_classic,
        explosion_fireball_soft_depth,
        flamethrower_jet_soft_depth,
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
        gib_stumps,
        tracer_mesh,
        tracer_materials: TracerMaterialCache::default(),
        fx: EffectLibrary::new(&mut effects),
        sprites: images
            .as_deref_mut()
            .map_or_else(VfxSpriteTextures::default, VfxSpriteTextures::new),
    });
}

/// Fireball burst for grenades, panzerfausts, dynamite and artillery (Unity Labs CC0
/// `Explosion02HD` 5x5 volumetric flipbook: white-hot ignition -> turbulent fireball -> dark soot).
const EXPLOSION_FIREBALL: FxSpec = FxSpec {
    name: "et_explosion_fireball",
    capacity: 256,
    burst: 72.0,
    colors: &[
        (0.0, [2.4, 2.1, 1.6, 1.0]),
        (0.18, [1.5, 1.3, 1.1, 1.0]),
        (0.42, [1.0, 1.0, 1.0, 0.96]),
        (0.80, [0.95, 0.95, 0.95, 0.72]),
        (1.0, [0.85, 0.85, 0.85, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [10.0, 10.0, 10.0]),
        (0.28, [34.0, 34.0, 34.0]),
        (1.0, [52.0, 52.0, 52.0]),
    ]),
    pos_radius: 16.0,
    velocity: Velocity::Sphere(35.0, 130.0),
    lifetime: (0.65, 1.15),
    accel: Vec3::new(0.0, 55.0, 0.0),
    drag: 3.0,
    drag_first: true,
    sprite: Some(VfxSpriteKind::ExplosionFire),
    ..DEFAULT_SPEC
};

/// Classic fireball (denser late-life smoke alpha).
const EXPLOSION_FIREBALL_CLASSIC: FxSpec = FxSpec {
    name: "et_explosion_fireball_classic",
    colors: &[
        (0.0, [2.4, 2.1, 1.6, 1.0]),
        (0.18, [1.5, 1.3, 1.1, 1.0]),
        (0.42, [1.0, 1.0, 1.0, 0.98]),
        (0.80, [0.95, 0.95, 0.95, 0.85]),
        (1.0, [0.85, 0.85, 0.85, 0.0]),
    ],
    ..EXPLOSION_FIREBALL
};

/// Blinding 1–4 frame additive ignition flash at `t = 0` (`HanabiAlphaMode::Add`, order-independent).
const EXPLOSION_FLASH: FxSpec = FxSpec {
    name: "et_explosion_flash",
    capacity: 16,
    burst: 2.0,
    colors: &[
        (0.0, [6.5, 5.2, 3.0, 1.0]),
        (0.28, [3.6, 2.2, 0.85, 0.85]),
        (0.65, [1.4, 0.55, 0.14, 0.35]),
        (1.0, [0.0, 0.0, 0.0, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [52.0, 52.0, 52.0]),
        (0.32, [112.0, 112.0, 112.0]),
        (1.0, [138.0, 138.0, 138.0]),
    ]),
    pos_radius: 4.0,
    velocity: Velocity::Box(Vec3::new(-8.0, 4.0, -8.0), Vec3::new(8.0, 18.0, 8.0)),
    lifetime: (0.055, 0.090),
    additive: true,
    sprite: Some(VfxSpriteKind::BlastFlash),
    ..DEFAULT_SPEC
};

/// Fast subtle additive air-condensation / concussion shockwave pulse for heavy ordnance.
const EXPLOSION_PRESSURE_RING: FxSpec = FxSpec {
    name: "et_explosion_pressure_ring",
    capacity: 8,
    burst: 1.0,
    colors: &[
        (0.0, [0.55, 0.50, 0.44, 0.36]),
        (0.35, [0.28, 0.26, 0.24, 0.16]),
        (1.0, [0.0, 0.0, 0.0, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [28.0, 28.0, 28.0]),
        (0.45, [155.0, 155.0, 155.0]),
        (1.0, [250.0, 250.0, 250.0]),
    ]),
    pos_radius: 1.0,
    velocity: Velocity::Box(Vec3::ZERO, Vec3::ZERO),
    lifetime: (0.075, 0.115),
    additive: true,
    sprite: Some(VfxSpriteKind::ShockwaveRing),
    ..DEFAULT_SPEC
};

/// Glowing ballistic shrapnel & embers accompanying explosions (emitter `+Y` = impact normal).
const EXPLOSION_EMBERS: FxSpec = FxSpec {
    name: "et_explosion_embers",
    capacity: 256,
    burst: 48.0,
    colors: &[
        (0.0, [5.4, 3.6, 1.25, 1.0]),
        (0.45, [2.8, 0.98, 0.16, 0.94]),
        (0.85, [0.9, 0.20, 0.03, 0.48]),
        (1.0, [0.2, 0.04, 0.01, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [6.4, 1.35, 1.0]),
        (0.5, [4.0, 1.05, 1.0]),
        (1.0, [1.4, 0.55, 1.0]),
    ]),
    pos_radius: 6.0,
    spawn_on_surface: true,
    velocity: Velocity::Box(
        Vec3::new(-280.0, 120.0, -280.0),
        Vec3::new(280.0, 520.0, 280.0),
    ),
    lifetime: (0.38, 1.15),
    accel: Vec3::new(0.0, -540.0, 0.0),
    drag: 1.05,
    additive: true,
    along_velocity: true,
    sprite: Some(VfxSpriteKind::Spark),
    ..DEFAULT_SPEC
};

/// Directional bullet-impact spark spray along the emitter's local `+Y` axis.
const IMPACT_SPARKS: FxSpec = FxSpec {
    name: "et_impact_sparks",
    capacity: 96,
    burst: 24.0,
    colors: &[
        (0.0, [3.5, 2.7, 1.3, 1.0]),
        (0.55, [2.2, 1.1, 0.25, 0.85]),
        (1.0, [0.8, 0.25, 0.05, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.0, 0.7, 1.0]), (1.0, [0.6, 0.3, 1.0])]),
    spawn_on_surface: true,
    velocity: Velocity::Box(Vec3::new(-70.0, 40.0, -70.0), Vec3::new(70.0, 165.0, 70.0)),
    lifetime: (0.18, 0.42),
    accel: Vec3::new(0.0, -340.0, 0.0),
    additive: true,
    along_velocity: true,
    sprite: Some(VfxSpriteKind::Spark),
    ..DEFAULT_SPEC
};

/// Fine metallic repair / construction sparks for `WP_PLIERS` (no blinding flash or light).
const TOOL_SPARKS: FxSpec = FxSpec {
    name: "et_tool_sparks",
    capacity: 32,
    burst: 7.0,
    colors: &[
        (0.0, [2.4, 1.9, 1.0, 0.95]),
        (0.5, [1.6, 0.85, 0.25, 0.75]),
        (1.0, [0.5, 0.15, 0.03, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [1.4, 0.35, 1.0]), (1.0, [0.35, 0.15, 1.0])]),
    pos_radius: 1.5,
    spawn_on_surface: true,
    velocity: Velocity::Box(Vec3::new(-35.0, 15.0, -35.0), Vec3::new(35.0, 75.0, 35.0)),
    lifetime: (0.12, 0.28),
    accel: Vec3::new(0.0, -280.0, 0.0),
    additive: true,
    along_velocity: true,
    sprite: Some(VfxSpriteKind::Spark),
    ..DEFAULT_SPEC
};

/// Deep venous-crimson blood mist for flesh impacts. Linear RGB values are calibrated low so
/// even under sunlit `LitParticleEmitter` gain (`~1.5x`) the mist stays dark, rich blood instead
/// of washing out pink over bright backgrounds.
const BLOOD_PUFF: FxSpec = FxSpec {
    name: "et_blood_puff",
    capacity: 96,
    burst: 18.0,
    colors: &[
        (0.0, [0.068, 0.0012, 0.0012, 0.0]),
        (0.10, [0.058, 0.0010, 0.0010, 0.86]),
        (0.52, [0.028, 0.0005, 0.0005, 0.56]),
        (1.0, [0.010, 0.0002, 0.0002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [3.4, 3.4, 3.4]),
        (0.35, [9.5, 9.5, 9.5]),
        (1.0, [14.0, 14.0, 14.0]),
    ]),
    pos_radius: 2.4,
    velocity: Velocity::Box(Vec3::new(-32.0, 14.0, -32.0), Vec3::new(32.0, 72.0, 32.0)),
    lifetime: (0.24, 0.52),
    accel: Vec3::new(0.0, -140.0, 0.0),
    drag: 3.2,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodCloud),
    ..DEFAULT_SPEC
};

const BLOOD_PUFF_CLASSIC: FxSpec = FxSpec {
    name: "et_blood_puff_classic",
    colors: &[
        (0.0, [0.068, 0.0012, 0.0012, 0.0]),
        (0.10, [0.058, 0.0010, 0.0010, 0.92]),
        (0.52, [0.028, 0.0005, 0.0005, 0.68]),
        (1.0, [0.010, 0.0002, 0.0002, 0.0]),
    ],
    ..BLOOD_PUFF
};

/// Fast, velocity-aligned dark arterial droplets spraying out of flesh impacts.
const BLOOD_DROPLETS: FxSpec = FxSpec {
    name: "et_blood_droplets",
    capacity: 128,
    burst: 22.0,
    colors: &[
        (0.0, [0.085, 0.0015, 0.0015, 0.98]),
        (0.55, [0.036, 0.0007, 0.0007, 0.88]),
        (1.0, [0.014, 0.0003, 0.0003, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [3.2, 1.8, 1.0]),
        (0.5, [2.2, 1.3, 1.0]),
        (1.0, [1.3, 0.8, 1.0]),
    ]),
    pos_radius: 1.6,
    velocity: Velocity::Box(Vec3::new(-78.0, 35.0, -78.0), Vec3::new(78.0, 175.0, 78.0)),
    lifetime: (0.22, 0.50),
    accel: Vec3::new(0.0, -560.0, 0.0),
    drag: 0.6,
    along_velocity: true,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodSplat),
    ..DEFAULT_SPEC
};

/// Base count of black/burnt coagulated bits supplementing a flesh blood impact.
pub(super) const BLOOD_CHARRED_BITS_COUNT: f32 = 10.0;
/// Particle capacity of flesh-impact black/burnt bits.
pub(super) const BLOOD_CHARRED_BITS_CAPACITY: u32 = 64;

/// Dark blackened/burnt tissue clots and scorched flecks supplementing flesh blood hits.
const BLOOD_CHARRED_BITS: FxSpec = FxSpec {
    name: "et_blood_charred_bits",
    capacity: BLOOD_CHARRED_BITS_CAPACITY,
    burst: BLOOD_CHARRED_BITS_COUNT,
    colors: &[
        (0.0, [0.015, 0.005, 0.004, 0.96]),
        (0.55, [0.007, 0.0035, 0.003, 0.88]),
        (1.0, [0.003, 0.002, 0.002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [2.8, 2.0, 1.0]),
        (0.5, [2.1, 1.5, 1.0]),
        (1.0, [1.3, 1.0, 1.0]),
    ]),
    pos_radius: 1.8,
    velocity: Velocity::Box(Vec3::new(-85.0, 28.0, -85.0), Vec3::new(85.0, 165.0, 85.0)),
    lifetime: (0.24, 0.55),
    accel: Vec3::new(0.0, -580.0, 0.0),
    drag: 0.65,
    along_velocity: true,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodSplat),
    ..DEFAULT_SPEC
};

/// Particle capacity of the gib gore cloud.
pub(super) const GIB_BURST_CAPACITY: u32 = 320;
/// Base particle count of the gib gore cloud (before quality density scaling).
pub(super) const GIB_BURST_COUNT: f32 = 110.0;
/// Base arterial droplet count thrown with a gib gore cloud.
pub(super) const GIB_DROPLET_COUNT: f32 = 110.0;
/// Particle capacity of the black/burnt bits bursting out of a gibbed player.
pub(super) const GIB_BURNT_BITS_CAPACITY: u32 = 192;
/// Base count of black/burnt bits thrown with a gib gore cloud.
pub(super) const GIB_BURNT_BITS_COUNT: f32 = 68.0;
/// Particle capacity of dark burnt soot puffs interleaved into a gib gore cloud.
pub(super) const GIB_BURNT_SOOT_CAPACITY: u32 = 160;
/// Base count of dark burnt soot puffs thrown with a gib gore cloud.
pub(super) const GIB_BURNT_SOOT_COUNT: f32 = 48.0;

/// Heavy, dark coagulated-crimson gore cloud for player gibbing (`EV_GIB_PLAYER`).
const GIB_BURST: FxSpec = FxSpec {
    name: "et_gib_burst",
    capacity: GIB_BURST_CAPACITY,
    burst: GIB_BURST_COUNT,
    colors: &[
        (0.0, [0.044, 0.0008, 0.0008, 0.0]),
        (0.08, [0.038, 0.0007, 0.0007, 0.92]),
        (0.52, [0.018, 0.0004, 0.0004, 0.66]),
        (1.0, [0.007, 0.0002, 0.0002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [18.0, 18.0, 18.0]),
        (0.45, [52.0, 52.0, 52.0]),
        (1.0, [76.0, 76.0, 76.0]),
    ]),
    pos_radius: 12.0,
    velocity: Velocity::Sphere(90.0, 340.0),
    lifetime: (0.5, 1.15),
    accel: Vec3::new(0.0, -340.0, 0.0),
    drag: 2.4,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodCloud),
    ..DEFAULT_SPEC
};

const GIB_BURST_CLASSIC: FxSpec = FxSpec {
    name: "et_gib_burst_classic",
    colors: &[
        (0.0, [0.044, 0.0008, 0.0008, 0.0]),
        (0.08, [0.038, 0.0007, 0.0007, 0.96]),
        (0.52, [0.018, 0.0004, 0.0004, 0.78]),
        (1.0, [0.007, 0.0002, 0.0002, 0.0]),
    ],
    ..GIB_BURST
};

/// Larger, dark coagulated blood droplets sprayed out during player gibbing (`EV_GIB_PLAYER`).
const GIB_DROPLETS: FxSpec = FxSpec {
    name: "et_gib_droplets",
    colors: &[
        (0.0, [0.056, 0.0010, 0.0010, 0.98]),
        (0.55, [0.024, 0.0004, 0.0004, 0.88]),
        (1.0, [0.010, 0.0002, 0.0002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [6.4, 3.6, 1.0]),
        (0.5, [4.4, 2.6, 1.0]),
        (1.0, [2.6, 1.6, 1.0]),
    ]),
    ..BLOOD_DROPLETS
};

/// Ballistic black/burnt charred bits and scorched flesh flecks supplementing gib blood sprays.
const GIB_BURNT_BITS: FxSpec = FxSpec {
    name: "et_gib_burnt_bits",
    capacity: GIB_BURNT_BITS_CAPACITY,
    burst: GIB_BURNT_BITS_COUNT,
    colors: &[
        (0.0, [0.016, 0.006, 0.0045, 0.98]),
        (0.55, [0.008, 0.004, 0.0035, 0.92]),
        (1.0, [0.003, 0.002, 0.002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [6.4, 4.4, 1.0]),
        (0.5, [4.8, 3.3, 1.0]),
        (1.0, [2.8, 2.0, 1.0]),
    ]),
    pos_radius: 10.0,
    velocity: Velocity::Sphere(110.0, 380.0),
    lifetime: (0.45, 1.05),
    accel: Vec3::new(0.0, -640.0, 0.0),
    drag: 0.7,
    along_velocity: true,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodSplat),
    ..DEFAULT_SPEC
};

/// Dark black/burnt soot wisps interleaved with the crimson gib cloud for scorched contrast.
const GIB_BURNT_SOOT: FxSpec = FxSpec {
    name: "et_gib_burnt_soot",
    capacity: GIB_BURNT_SOOT_CAPACITY,
    burst: GIB_BURNT_SOOT_COUNT,
    colors: &[
        (0.0, [0.014, 0.006, 0.005, 0.0]),
        (0.10, [0.012, 0.006, 0.005, 0.88]),
        (0.55, [0.006, 0.004, 0.004, 0.58]),
        (1.0, [0.002, 0.002, 0.002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [14.0, 14.0, 14.0]),
        (0.45, [42.0, 42.0, 42.0]),
        (1.0, [64.0, 64.0, 64.0]),
    ]),
    pos_radius: 11.0,
    velocity: Velocity::Sphere(80.0, 300.0),
    lifetime: (0.50, 1.15),
    accel: Vec3::new(0.0, -240.0, 0.0),
    drag: 2.6,
    alpha_discard: false,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodCloud),
    ..DEFAULT_SPEC
};

/// Larger, very dark blood mist emitted at torn limb junctions during player gibbing.
const GIB_JUNCTION_BLOOD: FxSpec = FxSpec {
    name: "et_gib_junction_blood",
    colors: &[
        (0.0, [0.046, 0.0008, 0.0008, 0.0]),
        (0.10, [0.040, 0.0007, 0.0007, 0.86]),
        (0.52, [0.020, 0.0004, 0.0004, 0.56]),
        (1.0, [0.008, 0.0002, 0.0002, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [6.8, 6.8, 6.8]),
        (0.35, [19.0, 19.0, 19.0]),
        (1.0, [28.0, 28.0, 28.0]),
    ]),
    ..BLOOD_PUFF
};

const GIB_JUNCTION_BLOOD_CLASSIC: FxSpec = FxSpec {
    name: "et_gib_junction_blood_classic",
    colors: &[
        (0.0, [0.046, 0.0008, 0.0008, 0.0]),
        (0.10, [0.040, 0.0007, 0.0007, 0.92]),
        (0.52, [0.020, 0.0004, 0.0004, 0.68]),
        (1.0, [0.008, 0.0002, 0.0002, 0.0]),
    ],
    ..GIB_JUNCTION_BLOOD
};

/// Flamethrower fire burst projected along the emitter's local `+Z` axis (per-shot impulse and
/// map flame traps `EV_FLAMETHROWER_EFFECT`). Decelerates strongly and billows into large
/// expanding fireballs at the tail, matching W:ET's `cg_flamethrower.c`.
const FLAMETHROWER_JET: FxSpec = FxSpec {
    name: "et_flamethrower_jet",
    capacity: 128,
    burst: 10.0,
    colors: &[
        (0.0, [2.1, 1.6, 0.78, 0.90]),
        (0.16, [1.7, 0.88, 0.22, 0.86]),
        (0.45, [1.05, 0.34, 0.07, 0.72]),
        (0.78, [0.52, 0.13, 0.025, 0.48]),
        (1.0, [0.0, 0.0, 0.0, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [9.0, 9.0, 9.0]),
        (0.14, [28.0, 28.0, 28.0]),
        (0.40, [78.0, 78.0, 78.0]),
        (0.75, [132.0, 132.0, 132.0]),
        (1.0, [156.0, 156.0, 156.0]),
    ]),
    pos_radius: 1.5,
    velocity: Velocity::Box(Vec3::new(-56.0, -56.0, 620.0), Vec3::new(56.0, 56.0, 940.0)),
    lifetime: (0.75, 1.20),
    accel: Vec3::new(0.0, 65.0, 0.0),
    drag: 2.4,
    drag_first: true,
    additive: true,
    sprite: Some(VfxSpriteKind::FlameFire),
    ..DEFAULT_SPEC
};

const FLAMETHROWER_JET_CLASSIC: FxSpec = FxSpec {
    name: "et_flamethrower_jet_classic",
    colors: &[
        (0.0, [2.1, 1.6, 0.78, 0.90]),
        (0.16, [1.7, 0.88, 0.22, 0.86]),
        (0.45, [1.05, 0.34, 0.07, 0.78]),
        (0.78, [0.52, 0.13, 0.025, 0.60]),
        (1.0, [0.0, 0.0, 0.0, 0.0]),
    ],
    ..FLAMETHROWER_JET
};
