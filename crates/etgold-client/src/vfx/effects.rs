//! Shared `bevy_hanabi` effect library for surface-matched impacts, layered explosion stages,
//! fire and bubbles (ET:Legacy `cg_effects.c`, `cg_weapons.c`, `cg_flamethrower.c`,
//! `cg_localents.c`).
//!
//! Bursts are authored in emitter-local space with `+Y` as the struck surface normal (or `+Z`
//! as the jet direction for [`EffectLibrary::flame_stream`]); global simulation rotates and
//! scales the initial velocity by the emitter [`Transform`].

use bevy::prelude::*;
use bevy_hanabi::EffectAsset;

use crate::vfx::soft_particles::SoftDepthParams;
use crate::vfx::sprites::VfxSpriteKind;

mod spec;

use spec::build;
pub(crate) use spec::{
    DEFAULT_SPEC, Edge, FxSpec, Size, Velocity, WATERLINE_Y_PROP, build_with_depth,
};

/// Stone / concrete / plaster bullet dust puff (`CG_ParticleImpactSmokePuff`).
const IMPACT_DUST: FxSpec = FxSpec {
    name: "et_impact_dust",
    capacity: 48,
    colors: &[
        (0.0, [0.62, 0.60, 0.56, 0.0]),
        (0.12, [0.60, 0.58, 0.54, 0.55]),
        (1.0, [0.56, 0.54, 0.50, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.0, 3.0, 1.0]), (1.0, [15.0, 15.0, 1.0])]),
    pos_radius: 1.5,
    velocity: Velocity::Box(Vec3::new(-22.0, 18.0, -22.0), Vec3::new(22.0, 62.0, 22.0)),
    lifetime: (0.55, 1.05),
    accel: Vec3::new(0.0, 8.0, 0.0),
    drag: 2.2,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Dirt / grass / gravel clods (`CG_AddDirtBulletParticles`).
const IMPACT_DIRT: FxSpec = FxSpec {
    name: "et_impact_dirt",
    capacity: 64,
    colors: &[
        (0.0, [0.36, 0.28, 0.18, 1.0]),
        (0.8, [0.30, 0.23, 0.15, 0.9]),
        (1.0, [0.28, 0.22, 0.14, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.2, 3.2, 1.0]), (1.0, [2.0, 2.0, 1.0])]),
    pos_radius: 1.0,
    velocity: Velocity::Box(Vec3::new(-45.0, 95.0, -45.0), Vec3::new(45.0, 200.0, 45.0)),
    lifetime: (0.5, 0.95),
    accel: Vec3::new(0.0, -520.0, 0.0),
    lit: true,
    sprite: Some(VfxSpriteKind::GroundSplash),
    ..DEFAULT_SPEC
};

/// Wood splinters (`debWood`).
const IMPACT_WOOD: FxSpec = FxSpec {
    name: "et_impact_wood",
    capacity: 48,
    colors: &[
        (0.0, [0.52, 0.36, 0.20, 1.0]),
        (0.85, [0.44, 0.30, 0.17, 0.95]),
        (1.0, [0.40, 0.28, 0.16, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [2.8, 0.55, 1.0]), (1.0, [2.2, 0.45, 1.0])]),
    pos_radius: 0.8,
    velocity: Velocity::Box(Vec3::new(-60.0, 55.0, -60.0), Vec3::new(60.0, 160.0, 60.0)),
    lifetime: (0.35, 0.75),
    accel: Vec3::new(0.0, -430.0, 0.0),
    along_velocity: true,
    edge: Edge::Hard,
    lit: true,
    ..DEFAULT_SPEC
};

/// Powder-snow puff.
const IMPACT_SNOW: FxSpec = FxSpec {
    name: "et_impact_snow",
    capacity: 48,
    colors: &[
        (0.0, [0.94, 0.96, 1.0, 0.0]),
        (0.1, [0.94, 0.96, 1.0, 0.8]),
        (1.0, [0.92, 0.94, 0.98, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.5, 3.5, 1.0]), (1.0, [16.0, 16.0, 1.0])]),
    pos_radius: 2.0,
    velocity: Velocity::Box(Vec3::new(-30.0, 25.0, -30.0), Vec3::new(30.0, 85.0, 30.0)),
    lifetime: (0.6, 1.15),
    accel: Vec3::new(0.0, -45.0, 0.0),
    drag: 2.6,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Glinting glass shards.
const IMPACT_GLASS: FxSpec = FxSpec {
    name: "et_impact_glass",
    capacity: 48,
    colors: &[
        (0.0, [1.6, 1.8, 2.0, 0.95]),
        (0.6, [0.75, 0.85, 0.95, 0.8]),
        (1.0, [0.7, 0.8, 0.9, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [1.8, 0.7, 1.0]), (1.0, [1.2, 0.5, 1.0])]),
    pos_radius: 1.0,
    velocity: Velocity::Box(Vec3::new(-85.0, 30.0, -85.0), Vec3::new(85.0, 170.0, 85.0)),
    lifetime: (0.4, 0.85),
    accel: Vec3::new(0.0, -540.0, 0.0),
    along_velocity: true,
    edge: Edge::Hard,
    ..DEFAULT_SPEC
};

/// Tinted rubble chunks (`EV_RUBBLE` / `EV_DEBRIS` / `EV_SHARD` / `EV_JUNK` material colour).
const DEBRIS_TINTED: FxSpec = FxSpec {
    name: "et_debris_tinted",
    capacity: 96,
    colors: &[
        (0.0, [1.0, 1.0, 1.0, 1.0]),
        (0.85, [0.9, 0.9, 0.9, 1.0]),
        (1.0, [0.9, 0.9, 0.9, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.2, 3.2, 1.0]), (1.0, [2.0, 2.0, 1.0])]),
    pos_radius: 4.0,
    velocity: Velocity::Box(
        Vec3::new(-120.0, 110.0, -120.0),
        Vec3::new(120.0, 320.0, 120.0),
    ),
    lifetime: (0.8, 1.6),
    accel: Vec3::new(0.0, -620.0, 0.0),
    tinted: true,
    lit: true,
    sprite: Some(VfxSpriteKind::GroundSplash),
    ..DEFAULT_SPEC
};

/// Dusty ground shockwave ring expanding from major blasts.
const SHOCKWAVE: FxSpec = FxSpec {
    name: "et_explosion_shockwave",
    capacity: 96,
    colors: &[
        (0.0, [0.96, 0.88, 0.74, 0.62]),
        (0.35, [0.78, 0.73, 0.66, 0.42]),
        (1.0, [0.68, 0.64, 0.58, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [14.0, 14.0, 1.0]), (1.0, [38.0, 38.0, 1.0])]),
    pos_radius: 8.0,
    velocity: Velocity::Ring(360.0, 480.0),
    lifetime: (0.32, 0.48),
    drag: 3.4,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Ballistic dark earth / masonry clods ejected along the impact normal (`+Y`) by blasts.
const BLAST_DIRT: FxSpec = FxSpec {
    name: "et_explosion_dirt",
    capacity: 128,
    colors: &[
        (0.0, [0.22, 0.18, 0.13, 1.0]),
        (0.82, [0.18, 0.15, 0.11, 0.96]),
        (1.0, [0.16, 0.13, 0.10, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [4.6, 3.0, 1.0]), (1.0, [2.2, 1.6, 1.0])]),
    pos_radius: 10.0,
    velocity: Velocity::Box(
        Vec3::new(-165.0, 260.0, -165.0),
        Vec3::new(165.0, 620.0, 165.0),
    ),
    lifetime: (0.65, 1.45),
    accel: Vec3::new(0.0, -860.0, 0.0),
    drag: 0.35,
    along_velocity: true,
    lit: true,
    sprite: Some(VfxSpriteKind::GroundSplash),
    ..DEFAULT_SPEC
};

/// Rising fire tongues (flame chunks, burning players, flamebarrels, lingering surface fire).
const FIRE: FxSpec = FxSpec {
    name: "et_fire",
    capacity: 192,
    spawner_rate: Some(40.0),
    colors: &[
        (0.0, [2.2, 1.7, 0.9, 0.0]),
        (0.1, [2.0, 1.4, 0.6, 0.92]),
        (0.55, [1.3, 0.55, 0.15, 0.72]),
        (1.0, [0.35, 0.12, 0.04, 0.0]),
    ],
    size: Size::Property {
        start: 0.75,
        end: 0.35,
    },
    pos_radius: 6.0,
    velocity: Velocity::Box(Vec3::new(-10.0, 30.0, -10.0), Vec3::new(10.0, 80.0, 10.0)),
    lifetime: (0.25, 0.5),
    accel: Vec3::new(0.0, 60.0, 0.0),
    additive: true,
    drift: true,
    sprite: Some(VfxSpriteKind::FlameFire),
    ..DEFAULT_SPEC
};

/// A burning pool needs colour even against sunlit sand. Blend the red outer
/// tongues over the ground and keep the hot cores above white for bloom.
const AREA_FIRE: FxSpec = FxSpec {
    name: "et_area_fire",
    capacity: 512,
    box_position: true,
    additive: false,
    drift: false,
    // Keep the long axis on the rising velocity. Cooler fringes go translucent
    // before the particle detaches from the main flame.
    along_velocity: true,
    colors: &[
        (0.0, [2.8, 1.6, 0.55, 0.0]),
        (0.12, [2.8, 1.45, 0.42, 0.76]),
        (0.36, [1.95, 0.55, 0.085, 0.62]),
        (0.68, [0.95, 0.16, 0.025, 0.34]),
        (0.88, [0.32, 0.064, 0.012, 0.12]),
        (1.0, [0.16, 0.045, 0.012, 0.0]),
    ],
    size: Size::FlameTongue,
    velocity: Velocity::Box(Vec3::new(-32., 55., -26.), Vec3::new(42., 125., 26.)),
    lifetime: (0.46, 0.93),
    accel: Vec3::new(28., 135., 0.),
    ..FIRE
};

/// Tight flickering blue-cyan gas pilot / ignition flame at the flamethrower nozzle
/// (`cg_flamethrower.c`: `nozzleFlame1..8`). Runs in `SimulationSpace::Local` along emitter `+Z`
/// so the pilot cone stays razor-locked to the barrel tip with zero lag while turning or strafing.
const FLAME_PILOT: FxSpec = FxSpec {
    name: "et_flame_pilot",
    capacity: 64,
    spawner_rate: Some(95.0),
    colors: &[
        (0.0, [1.45, 2.25, 4.0, 0.95]),
        (0.32, [0.35, 1.05, 3.4, 0.85]),
        (0.72, [0.15, 0.40, 1.8, 0.42]),
        (1.0, [0.04, 0.12, 0.5, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [1.5, 1.5, 1.0]),
        (0.28, [2.7, 2.7, 1.0]),
        (0.70, [1.8, 1.8, 1.0]),
        (1.0, [0.4, 0.4, 1.0]),
    ]),
    pos_radius: 0.18,
    velocity: Velocity::Box(Vec3::new(-5.0, -5.0, -8.0), Vec3::new(5.0, 5.0, 8.0)),
    lifetime: (0.06, 0.095),
    drag: 1.5,
    drag_first: true,
    additive: true,
    local_space: true,
    speed_prop: true,
    sprite: Some(VfxSpriteKind::BlastFlash),
    ..DEFAULT_SPEC
};

/// Continuous flamethrower jet along the emitter-local `+Z` axis (`CG_FireFlameChunks`).
///
/// Mirrors W:ET's `cg_flamethrower.c` kinematics (`FLAME_START_SPEED` -> strong friction braking
/// to a slow billowing tail at ~400 u) and dramatic cone-to-fireball expansion
/// (`FLAME_START_SIZE` -> `FLAME_START_MAX_SIZE = 140`).
const FLAME_STREAM: FxSpec = FxSpec {
    name: "et_flame_stream",
    capacity: 384,
    spawner_rate: Some(75.0),
    colors: &[
        (0.0, [2.1, 1.6, 0.78, 0.90]),
        (0.14, [1.75, 0.92, 0.24, 0.88]),
        (0.42, [1.15, 0.38, 0.075, 0.76]),
        (0.74, [0.62, 0.15, 0.025, 0.56]),
        (0.92, [0.24, 0.05, 0.01, 0.24]),
        (1.0, [0.0, 0.0, 0.0, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [9.0, 9.0, 1.0]),
        (0.10, [24.0, 24.0, 1.0]),
        (0.28, [68.0, 68.0, 1.0]),
        (0.55, [122.0, 122.0, 1.0]),
        (0.82, [156.0, 156.0, 1.0]),
        (1.0, [174.0, 174.0, 1.0]),
    ]),
    pos_radius: 1.5,
    velocity: Velocity::Box(Vec3::new(-72.0, -72.0, -80.0), Vec3::new(72.0, 72.0, 80.0)),
    lifetime: (1.15, 1.55),
    accel: Vec3::new(0.0, 65.0, 0.0),
    drag: 2.6,
    drag_first: true,
    additive: true,
    speed_prop: true,
    life_prop: true,
    sprite: Some(VfxSpriteKind::FlameFire),
    ..DEFAULT_SPEC
};

/// Underwater bubbles (`CG_BubbleTrail`).
const BUBBLES: FxSpec = FxSpec {
    name: "et_bubbles",
    capacity: 128,
    colors: &[
        (0.0, [0.85, 0.95, 1.0, 0.0]),
        (0.1, [0.85, 0.95, 1.0, 0.55]),
        (1.0, [0.85, 0.95, 1.0, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [1.0, 1.0, 1.0]), (1.0, [1.8, 1.8, 1.0])]),
    pos_radius: 3.0,
    velocity: Velocity::Box(Vec3::new(-6.0, 26.0, -6.0), Vec3::new(6.0, 48.0, 6.0)),
    lifetime: (0.8, 1.5),
    ..DEFAULT_SPEC
};

/// Crown of droplets thrown up and outward when a body breaks a water surface. The emitter
/// scale sets how hard the splash is (it scales the launch speed, so the height goes with its
/// square).
const WATER_SPRAY: FxSpec = FxSpec {
    name: "et_water_spray",
    capacity: 256,
    colors: &[
        (0.0, [0.90, 0.95, 0.99, 0.0]),
        (0.08, [0.90, 0.95, 0.99, 0.85]),
        (0.68, [0.84, 0.91, 0.97, 0.62]),
        (1.0, [0.80, 0.88, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [5.2, 1.5, 1.0]), (1.0, [3.4, 0.95, 1.0])]),
    pos_radius: 9.0,
    velocity: Velocity::Crown {
        out: (28.0, 120.0),
        up: (95.0, 265.0),
    },
    lifetime: (0.42, 0.85),
    accel: Vec3::new(0.0, -800.0, 0.0),
    drag: 0.3,
    along_velocity: true,
    lit: true,
    sprite: Some(VfxSpriteKind::WaterDroplet),
    waterline_clip: true,
    ..DEFAULT_SPEC
};

/// Central rebound jet of heavier blobs shooting straight up out of a hard water entry.
const WATER_COLUMN: FxSpec = FxSpec {
    name: "et_water_column",
    capacity: 96,
    colors: &[
        (0.0, [0.92, 0.96, 1.0, 0.0]),
        (0.1, [0.92, 0.96, 1.0, 0.88]),
        (0.72, [0.85, 0.91, 0.97, 0.62]),
        (1.0, [0.80, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [8.0, 4.4, 1.0]), (1.0, [11.5, 5.8, 1.0])]),
    pos_radius: 4.5,
    velocity: Velocity::Box(Vec3::new(-26.0, 195.0, -26.0), Vec3::new(26.0, 430.0, 26.0)),
    lifetime: (0.5, 0.95),
    accel: Vec3::new(0.0, -800.0, 0.0),
    drag: 0.22,
    along_velocity: true,
    lit: true,
    sprite: Some(VfxSpriteKind::WaterSheet),
    waterline_clip: true,
    ..DEFAULT_SPEC
};

/// Fine white spray / foam mist hanging over the surface where a body broke it.
const WATER_MIST: FxSpec = FxSpec {
    name: "et_water_mist",
    capacity: 64,
    colors: &[
        (0.0, [0.92, 0.95, 0.98, 0.0]),
        (0.15, [0.92, 0.95, 0.98, 0.4]),
        (1.0, [0.90, 0.93, 0.97, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [7.0, 7.0, 1.0]), (1.0, [30.0, 30.0, 1.0])]),
    pos_radius: 7.0,
    velocity: Velocity::Box(Vec3::new(-30.0, 25.0, -30.0), Vec3::new(30.0, 95.0, 30.0)),
    lifetime: (0.45, 0.9),
    accel: Vec3::new(0.0, -110.0, 0.0),
    drag: 2.4,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Water running off a body that just came out of the water (the `drift` property carries the
/// body's own velocity so the drips leave with it).
const WATER_DRIPS: FxSpec = FxSpec {
    name: "et_water_drips",
    capacity: 128,
    spawner_rate: Some(30.0),
    colors: &[
        (0.0, [0.88, 0.93, 0.98, 0.0]),
        (0.15, [0.88, 0.93, 0.98, 0.72]),
        (0.8, [0.82, 0.89, 0.96, 0.55]),
        (1.0, [0.80, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.2, 0.95, 1.0]), (1.0, [4.4, 0.85, 1.0])]),
    pos_radius: 9.0,
    velocity: Velocity::Box(Vec3::new(-16.0, -40.0, -16.0), Vec3::new(16.0, 25.0, 16.0)),
    lifetime: (0.3, 0.6),
    accel: Vec3::new(0.0, -800.0, 0.0),
    along_velocity: true,
    drift: true,
    lit: true,
    sprite: Some(VfxSpriteKind::WaterDroplet),
    ..DEFAULT_SPEC
};

/// Narrow vertical Worthington jet of droplets thrown up when a bullet hits water.
const WATER_BULLET_PLUME: FxSpec = FxSpec {
    name: "et_water_bullet_plume",
    capacity: 96,
    colors: &[
        (0.0, [0.92, 0.96, 1.0, 0.0]),
        (0.07, [0.92, 0.96, 1.0, 0.9]),
        (0.68, [0.84, 0.91, 0.97, 0.64]),
        (1.0, [0.80, 0.88, 0.96, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [6.4, 2.8, 1.0]), (1.0, [8.2, 3.6, 1.0])]),
    pos_radius: 1.8,
    velocity: Velocity::Box(Vec3::new(-28.0, 180.0, -28.0), Vec3::new(28.0, 405.0, 28.0)),
    lifetime: (0.38, 0.74),
    accel: Vec3::new(0.0, -800.0, 0.0),
    drag: 0.35,
    along_velocity: true,
    lit: true,
    sprite: Some(VfxSpriteKind::WaterSheet),
    waterline_clip: true,
    ..DEFAULT_SPEC
};

/// Towering vertical water geyser erupting on the surface above an underwater explosion.
const WATER_BLAST_PLUME: FxSpec = FxSpec {
    name: "et_water_blast_plume",
    capacity: 192,
    colors: &[
        (0.0, [0.93, 0.96, 1.0, 0.0]),
        (0.08, [0.93, 0.96, 1.0, 0.92]),
        (0.7, [0.84, 0.91, 0.97, 0.70]),
        (1.0, [0.78, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [13.0, 7.0, 1.0]),
        (0.5, [17.5, 9.2, 1.0]),
        (1.0, [21.0, 10.8, 1.0]),
    ]),
    pos_radius: 15.0,
    velocity: Velocity::Box(Vec3::new(-72.0, 270.0, -72.0), Vec3::new(72.0, 640.0, 72.0)),
    lifetime: (0.65, 1.40),
    accel: Vec3::new(0.0, -780.0, 0.0),
    drag: 0.25,
    along_velocity: true,
    lit: true,
    sprite: Some(VfxSpriteKind::WaterSheet),
    waterline_clip: true,
    ..DEFAULT_SPEC
};

/// Turbulent rising bubble plume from an underwater detonation: blasts radially outward, brakes
/// in water drag, then rises buoyantly toward the surface (`life` property clamps rise to depth).
const UNDERWATER_BLAST_BUBBLES: FxSpec = FxSpec {
    name: "et_underwater_blast_bubbles",
    capacity: 384,
    colors: &[
        (0.0, [0.88, 0.97, 1.0, 0.0]),
        (0.06, [0.90, 0.98, 1.0, 0.78]),
        (0.65, [0.78, 0.93, 0.99, 0.62]),
        (1.0, [0.72, 0.90, 0.98, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [2.0, 2.0, 1.0]),
        (0.3, [4.2, 4.2, 1.0]),
        (1.0, [5.4, 5.4, 1.0]),
    ]),
    pos_radius: 16.0,
    velocity: Velocity::Box(
        Vec3::new(-160.0, -30.0, -160.0),
        Vec3::new(160.0, 195.0, 160.0),
    ),
    lifetime: (1.5, 2.8),
    accel: Vec3::new(0.0, 145.0, 0.0),
    drag: 2.5,
    life_prop: true,
    lit: true,
    ..DEFAULT_SPEC
};

/// Frothy pale-aqua cavitation shockwave ring expanding from an underwater detonation.
const UNDERWATER_SHOCKWAVE: FxSpec = FxSpec {
    name: "et_underwater_shockwave",
    capacity: 96,
    colors: &[
        (0.0, [0.82, 0.94, 0.98, 0.0]),
        (0.12, [0.80, 0.94, 0.98, 0.52]),
        (0.55, [0.68, 0.88, 0.95, 0.28]),
        (1.0, [0.62, 0.84, 0.92, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [10.0, 10.0, 1.0]), (1.0, [32.0, 32.0, 1.0])]),
    pos_radius: 10.0,
    velocity: Velocity::Ring(240.0, 380.0),
    lifetime: (0.35, 0.65),
    accel: Vec3::new(0.0, 35.0, 0.0),
    drag: 4.5,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Blood drips trailing flying gibs (`LEF_SMOKING` / `leMarkType = LEMT_BLOOD`).
const BLOOD_TRAIL: FxSpec = FxSpec {
    name: "et_blood_trail",
    capacity: 192,
    spawner_rate: Some(64.0),
    colors: &[
        (0.0, [0.042, 0.0008, 0.0008, 0.96]),
        (0.55, [0.020, 0.0004, 0.0004, 0.82]),
        (1.0, [0.008, 0.0002, 0.0002, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [7.6, 4.2, 1.0]), (1.0, [3.6, 2.2, 1.0])]),
    pos_radius: 1.6,
    velocity: Velocity::Box(Vec3::new(-14.0, -8.0, -14.0), Vec3::new(14.0, 14.0, 14.0)),
    lifetime: (0.28, 0.55),
    accel: Vec3::new(0.0, -480.0, 0.0),
    along_velocity: true,
    edge: Edge::Hard,
    lit: true,
    sprite: Some(VfxSpriteKind::BloodSplat),
    ..DEFAULT_SPEC
};

/// Handles of the shared effect library (built once by `init_vfx_presets`).
#[derive(Debug, Clone)]
pub struct EffectLibrary {
    pub impact_dust: Handle<EffectAsset>,
    pub impact_dirt: Handle<EffectAsset>,
    pub impact_wood: Handle<EffectAsset>,
    pub impact_snow: Handle<EffectAsset>,
    pub impact_glass: Handle<EffectAsset>,
    pub debris_tinted: Handle<EffectAsset>,
    pub shockwave: Handle<EffectAsset>,
    pub blast_dirt: Handle<EffectAsset>,
    pub fire: Handle<EffectAsset>,
    pub area_fire: Handle<EffectAsset>,
    pub fire_soft_depth: Handle<EffectAsset>,
    pub flame_pilot: Handle<EffectAsset>,
    pub flame_stream: Handle<EffectAsset>,
    pub flame_stream_soft_depth: Handle<EffectAsset>,
    pub bubbles: Handle<EffectAsset>,
    pub blood_trail: Handle<EffectAsset>,
    pub water_spray: Handle<EffectAsset>,
    pub water_column: Handle<EffectAsset>,
    pub water_mist: Handle<EffectAsset>,
    pub water_drips: Handle<EffectAsset>,
    pub water_bullet_plume: Handle<EffectAsset>,
    pub water_blast_plume: Handle<EffectAsset>,
    pub underwater_blast_bubbles: Handle<EffectAsset>,
    pub underwater_shockwave: Handle<EffectAsset>,
}

impl EffectLibrary {
    /// Builds and registers every effect.
    pub fn new(effects: &mut Assets<EffectAsset>) -> Self {
        fn add(effects: &mut Assets<EffectAsset>, spec: &FxSpec) -> Handle<EffectAsset> {
            effects.add(build(spec))
        }
        fn add_soft(effects: &mut Assets<EffectAsset>, spec: &FxSpec) -> Handle<EffectAsset> {
            effects.add(build_with_depth(spec, Some(SoftDepthParams::FIRE)))
        }
        Self {
            impact_dust: add(effects, &IMPACT_DUST),
            impact_dirt: add(effects, &IMPACT_DIRT),
            impact_wood: add(effects, &IMPACT_WOOD),
            impact_snow: add(effects, &IMPACT_SNOW),
            impact_glass: add(effects, &IMPACT_GLASS),
            debris_tinted: add(effects, &DEBRIS_TINTED),
            shockwave: add(effects, &SHOCKWAVE),
            blast_dirt: add(effects, &BLAST_DIRT),
            fire: add(effects, &FIRE),
            area_fire: add(effects, &AREA_FIRE),
            fire_soft_depth: add_soft(effects, &FIRE),
            flame_pilot: add(effects, &FLAME_PILOT),
            flame_stream: add(effects, &FLAME_STREAM),
            flame_stream_soft_depth: add_soft(effects, &FLAME_STREAM),
            bubbles: add(effects, &BUBBLES),
            blood_trail: add(effects, &BLOOD_TRAIL),
            water_spray: add(effects, &WATER_SPRAY),
            water_column: add(effects, &WATER_COLUMN),
            water_mist: add(effects, &WATER_MIST),
            water_drips: add(effects, &WATER_DRIPS),
            water_bullet_plume: add(effects, &WATER_BULLET_PLUME),
            water_blast_plume: add(effects, &WATER_BLAST_PLUME),
            underwater_blast_bubbles: add(effects, &UNDERWATER_BLAST_BUBBLES),
            underwater_shockwave: add(effects, &UNDERWATER_SHOCKWAVE),
        }
    }
}

/// Linear `Color` -> `Vec4` tint property value.
#[must_use]
pub fn tint_value(color: Color) -> Vec4 {
    let c = color.to_linear();
    Vec4::new(c.red, c.green, c.blue, c.alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_builds_with_its_properties() {
        for spec in [
            &IMPACT_DUST,
            &IMPACT_DIRT,
            &IMPACT_WOOD,
            &IMPACT_SNOW,
            &IMPACT_GLASS,
            &DEBRIS_TINTED,
            &SHOCKWAVE,
            &BLAST_DIRT,
            &FIRE,
            &AREA_FIRE,
            &FLAME_PILOT,
            &FLAME_STREAM,
            &BUBBLES,
            &BLOOD_TRAIL,
            &WATER_SPRAY,
            &WATER_COLUMN,
            &WATER_MIST,
            &WATER_DRIPS,
            &WATER_BULLET_PLUME,
            &WATER_BLAST_PLUME,
            &UNDERWATER_BLAST_BUBBLES,
            &UNDERWATER_SHOCKWAVE,
        ] {
            let asset = build(spec);
            assert_eq!(asset.name, spec.name);
            let props: Vec<_> = asset
                .properties()
                .iter()
                .map(|p| p.name().to_owned())
                .collect();
            assert_eq!(
                props.contains(&"tint".to_owned()),
                spec.tinted,
                "{}",
                spec.name
            );
            assert_eq!(
                props.contains(&"drift".to_owned()),
                spec.drift,
                "{}",
                spec.name
            );
            assert_eq!(
                props.contains(&"half_extents".to_owned()),
                spec.box_position,
                "{}",
                spec.name
            );
            assert_eq!(
                props.contains(&"life".to_owned()),
                spec.life_prop,
                "{}",
                spec.name
            );
            assert_eq!(
                props.contains(&crate::vfx::particle_lighting::PARTICLE_LIGHT_PROP.to_owned()),
                spec.lit,
                "{}",
                spec.name
            );
            if let Some(kind) = spec.sprite {
                assert!(
                    asset
                        .module()
                        .texture_layout()
                        .get_slot_by_name(kind.slot_name())
                        .is_some(),
                    "{}: missing sprite texture slot {}",
                    spec.name,
                    kind.slot_name()
                );
            }
        }

        // Depth-soft variants bind the scene-depth slot while keeping their properties.
        for spec in [&FIRE, &FLAME_STREAM] {
            let asset = build_with_depth(spec, Some(SoftDepthParams::FIRE));
            assert!(asset.name.ends_with("_soft_depth"), "{}", asset.name);
            assert!(
                asset
                    .module()
                    .texture_layout()
                    .get_slot_by_name(crate::vfx::soft_particles::SOFT_DEPTH_SLOT)
                    .is_some(),
                "{}: missing scene-depth texture slot",
                asset.name
            );
        }
    }
}
