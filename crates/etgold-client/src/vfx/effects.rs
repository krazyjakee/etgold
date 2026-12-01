//! Shared `bevy_hanabi` effect library for surface-matched impacts, layered explosion stages,
//! tinted smoke puffs / columns, projectile trails, fire and bubbles (ET:Legacy `cg_effects.c`,
//! `cg_weapons.c` `CG_AddCommonImpact` / `CG_RocketTrail` / `CG_PyroSmokeTrail`,
//! `cg_flamethrower.c`, `cg_localents.c`).
//!
//! Bursts are authored in emitter-local space with `+Y` as the struck surface normal (or `+Z`
//! as the jet direction for [`EffectLibrary::flame_stream`]); global simulation rotates and
//! scales the initial velocity by the emitter [`Transform`].

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, ExprWriter, Gradient, LinearDragModifier, OrientMode,
    OrientModifier, SetAttributeModifier, SetPositionCircleModifier, SetPositionSphereModifier,
    SetVelocityCircleModifier, SetVelocitySphereModifier, ShapeDimension, SimulationSpace,
    SizeOverLifetimeModifier, SpawnerSettings, WriterExpr,
};

use crate::vfx::soft_particles::{AlphaDiscardModifier, SoftDepthParams};
use crate::vfx::sprites::VfxSpriteKind;

/// Initial particle velocity distribution.
#[derive(Debug, Clone, Copy)]
enum Velocity {
    /// Uniform box in emitter-local space.
    Box(Vec3, Vec3),
    /// Radial from the emitter origin with a uniform speed range.
    Sphere(f32, f32),
    /// Radial in the emitter-local `XZ` plane (shockwave ring).
    Ring(f32, f32),
    /// Splash crown: outward from the emitter-local `+Y` axis off a rim of
    /// [`FxSpec::pos_radius`], plus a lift along `+Y` (both uniform speed ranges).
    Crown { out: (f32, f32), up: (f32, f32) },
}

/// Size model: a fixed gradient, `size` property scaled `start..end` over the lifetime, or a
/// per-emitter `size_range` (`Vec2` start / end diameter) property lerped over the lifetime.
#[derive(Debug, Clone, Copy)]
enum Size {
    Gradient(&'static [(f32, [f32; 3])]),
    Property { start: f32, end: f32 },
    Range,
}

/// Declarative description of one effect asset.
#[derive(Debug, Clone, Copy)]
struct FxSpec {
    name: &'static str,
    capacity: u32,
    /// Default spawner (callers override it per entity through `EffectSpawner`).
    spawner_rate: Option<f32>,
    colors: &'static [(f32, [f32; 4])],
    size: Size,
    pos_radius: f32,
    velocity: Velocity,
    lifetime: (f32, f32),
    accel: Vec3,
    drag: f32,
    additive: bool,
    along_velocity: bool,
    round: bool,
    /// `tint` (`Vec4`) property seeds `HDR_COLOR`; [`Self::colors`] then modulates it.
    tinted: bool,
    /// `drift` (`Vec3`) property added to the initial velocity (wind / column direction).
    drift: bool,
    /// `speed` (`f32`) property added along local `+Z` (directional jets).
    speed_prop: bool,
    /// `life` (`f32`) property multiplying the lifetime range.
    life_prop: bool,
    /// `spread` (`Vec3`) property scaling the [`Velocity::Box`] sample before `drift` is added
    /// (per-emitter velocity jitter).
    spread_prop: bool,
    /// `fade` (`f32`, lifetime fraction) property: full alpha until `fade`, then linear to `0`
    /// at death (`CG_ParticleSmoke` `startfade`).
    fade_prop: bool,
    /// Random in-plane orientation that starts rolling (4-12 * 12.5 deg/s) once the particle
    /// begins fading (`P_SMOKE` `accumroll`); requires [`Self::fade_prop`].
    spin: bool,
    /// `#307`: `etgold_particle_light` (`Vec4`) RGB-only lighting multiplier.
    lit: bool,
    /// Bind a stock W:ET particle sprite texture via [`crate::vfx::sprites::attach_sprite_slot`].
    sprite: Option<VfxSpriteKind>,
}

const DEFAULT_SPEC: FxSpec = FxSpec {
    name: "",
    capacity: 64,
    spawner_rate: None,
    colors: &[(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 0.0])],
    size: Size::Gradient(&[(0.0, [2.0, 2.0, 1.0])]),
    pos_radius: 1.0,
    velocity: Velocity::Box(Vec3::ZERO, Vec3::ZERO),
    lifetime: (0.5, 1.0),
    accel: Vec3::ZERO,
    drag: 0.0,
    additive: false,
    along_velocity: false,
    round: true,
    tinted: false,
    drift: false,
    speed_prop: false,
    life_prop: false,
    spread_prop: false,
    fade_prop: false,
    spin: false,
    lit: false,
    sprite: None,
};

fn build(spec: &FxSpec) -> EffectAsset {
    build_with_depth(spec, None)
}

fn build_with_depth(spec: &FxSpec, depth: Option<SoftDepthParams>) -> EffectAsset {
    let mut colors = Gradient::new();
    for &(t, c) in spec.colors {
        colors.add_key(t, Vec4::from_array(c));
    }

    let writer = ExprWriter::new();
    let tint = spec
        .tinted
        .then(|| writer.add_property("tint", Vec4::ONE.into()));
    let light = spec
        .lit
        .then(|| crate::vfx::particle_lighting::add_particle_light_property(&writer));
    let size_prop = matches!(spec.size, Size::Property { .. })
        .then(|| writer.add_property("size", 1.0_f32.into()));
    let size_range = matches!(spec.size, Size::Range)
        .then(|| writer.add_property("size_range", Vec2::ONE.into()));
    let spread = spec
        .spread_prop
        .then(|| writer.add_property("spread", Vec3::ONE.into()));
    let fade = spec
        .fade_prop
        .then(|| writer.add_property("fade", 0.0_f32.into()));
    let drift = spec
        .drift
        .then(|| writer.add_property("drift", Vec3::ZERO.into()));
    let speed = spec
        .speed_prop
        .then(|| writer.add_property("speed", 0.0_f32.into()));
    let life = spec
        .life_prop
        .then(|| writer.add_property("life", 1.0_f32.into()));

    let ring = matches!(spec.velocity, Velocity::Ring(..) | Velocity::Crown { .. });
    let init_pos_sphere = (!ring).then(|| SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: writer.lit(spec.pos_radius).expr(),
        dimension: ShapeDimension::Volume,
    });
    let init_pos_ring = ring.then(|| SetPositionCircleModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        axis: writer.lit(Vec3::Y).expr(),
        radius: writer.lit(spec.pos_radius).expr(),
        dimension: ShapeDimension::Surface,
    });
    let (vel_box, vel_sphere, vel_ring) = match spec.velocity {
        Velocity::Box(min, max) => {
            let mut v = writer.lit(min).uniform(writer.lit(max));
            if let Some(s) = spread {
                v = v * writer.prop(s);
            }
            if let Some(d) = drift {
                v = v + writer.prop(d);
            }
            if let Some(s) = speed {
                v = v + writer.lit(Vec3::Z) * writer.prop(s);
            }
            (
                Some(SetAttributeModifier::new(Attribute::VELOCITY, v.expr())),
                None,
                None,
            )
        }
        Velocity::Sphere(lo, hi) => (
            None,
            Some(SetVelocitySphereModifier {
                center: writer.lit(Vec3::ZERO).expr(),
                speed: writer.lit(lo).uniform(writer.lit(hi)).expr(),
            }),
            None,
        ),
        Velocity::Ring(lo, hi) => (
            None,
            None,
            Some(SetVelocityCircleModifier {
                center: writer.lit(Vec3::ZERO).expr(),
                axis: writer.lit(Vec3::Y).expr(),
                speed: writer.lit(lo).uniform(writer.lit(hi)).expr(),
            }),
        ),
        Velocity::Crown { out, up } => {
            // The particle already sits on the rim (never at the axis), so its flattened
            // position is the outward direction.
            let outward = (writer.attr(Attribute::POSITION) * writer.lit(Vec3::new(1.0, 0.0, 1.0)))
                .normalized();
            let v = outward * writer.lit(out.0).uniform(writer.lit(out.1))
                + writer.lit(Vec3::Y) * writer.lit(up.0).uniform(writer.lit(up.1));
            (
                Some(SetAttributeModifier::new(Attribute::VELOCITY, v.expr())),
                None,
                None,
            )
        }
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let mut lifetime = writer
        .lit(spec.lifetime.0)
        .uniform(writer.lit(spec.lifetime.1));
    if let Some(l) = life {
        lifetime = lifetime * writer.prop(l);
    }
    let init_lifetime = SetAttributeModifier::new(Attribute::LIFETIME, lifetime.expr());
    // `CG_ParticleSmoke` `startfade`: alpha 1 until `fade` of the lifetime, then linear to 0.
    let fade_alpha = fade.map(|f| {
        let t = writer.attr(Attribute::AGE) / writer.attr(Attribute::LIFETIME);
        let a = ((writer.lit(1.0) - t) / (writer.lit(1.0) - writer.prop(f)).max(writer.lit(1e-3)))
            .clamp(writer.lit(0.0), writer.lit(1.0));
        writer.lit(Vec4::new(1.0, 1.0, 1.0, 0.0)) + writer.lit(Vec4::new(0.0, 0.0, 0.0, 1.0)) * a
    });
    let color = match (tint, light) {
        (_, Some(l)) => {
            Some(crate::vfx::particle_lighting::particle_light_color_writer_expr(&writer, l, tint))
        }
        (Some(t), None) => Some(writer.prop(t)),
        (None, None) => None,
    };
    // Lighting and the fade change every frame; a bare tint is only seeded at spawn.
    let animated_color = light.is_some() || fade_alpha.is_some();
    let color = match (color, fade_alpha) {
        (Some(c), Some(a)) => Some(c * a),
        (None, Some(a)) => Some(a),
        (c, None) => c,
    };
    let (init_color, update_color) = match color.map(WriterExpr::expr) {
        Some(expr) => (
            Some(SetAttributeModifier::new(Attribute::HDR_COLOR, expr)),
            animated_color.then(|| SetAttributeModifier::new(Attribute::HDR_COLOR, expr)),
        ),
        None => (None, None),
    };
    // Random starting roll plus a per-particle roll rate (`P_SMOKE` `roll = 8 + crandom() * 4`,
    // `accumroll += roll * frametime / 8`, `ROLL += accumroll * 0.1` degrees) that only turns
    // once fading starts (the pre-fade branch cancels the increment).
    let spin_init = (spec.spin && fade.is_some()).then(|| {
        SetAttributeModifier::new(
            Attribute::F32_0,
            writer
                .lit(4.0_f32 * 12.5_f32.to_radians())
                .uniform(writer.lit(12.0_f32 * 12.5_f32.to_radians()))
                .expr(),
        )
    });
    let spin_phase = (spec.spin && fade.is_some()).then(|| {
        SetAttributeModifier::new(
            Attribute::F32_1,
            writer
                .lit(0.0)
                .uniform(writer.lit(std::f32::consts::TAU))
                .expr(),
        )
    });
    // Age (seconds) at which fading starts. Snapshotted at spawn because the roll feeds the
    // render-stage `OrientModifier`, and hanabi's render shader has no property binding.
    let spin_fade_start = match (spec.spin, fade) {
        (true, Some(f)) => Some(SetAttributeModifier::new(
            Attribute::F32_2,
            (writer.prop(f) * writer.attr(Attribute::LIFETIME)).expr(),
        )),
        _ => None,
    };
    let rotation = match (spec.spin, fade) {
        (true, Some(_)) => {
            let fading_secs = (writer.attr(Attribute::AGE) - writer.attr(Attribute::F32_2))
                .max(writer.lit(0.0));
            Some(
                (writer.attr(Attribute::F32_1) + writer.attr(Attribute::F32_0) * fading_secs)
                    .expr(),
            )
        }
        _ => None,
    };
    let update_size = match (spec.size, size_prop) {
        (Size::Property { start, end }, Some(s)) => {
            let t = writer.attr(Attribute::AGE) / writer.attr(Attribute::LIFETIME);
            let scale = writer.lit(start) + t * writer.lit(end - start);
            Some(SetAttributeModifier::new(
                Attribute::SIZE,
                (writer.prop(s) * scale).expr(),
            ))
        }
        (Size::Range, _) => size_range.map(|r| {
            let t = writer.attr(Attribute::AGE) / writer.attr(Attribute::LIFETIME);
            let start = writer.prop(r).x();
            let end = writer.prop(r).y();
            SetAttributeModifier::new(Attribute::SIZE, (start.clone() + t * (end - start)).expr())
        }),
        _ => None,
    };
    let accel =
        (spec.accel != Vec3::ZERO).then(|| AccelModifier::new(writer.lit(spec.accel).expr()));
    let drag = (spec.drag > 0.0).then(|| LinearDragModifier::new(writer.lit(spec.drag).expr()));

    let spawner = spec.spawner_rate.map_or_else(
        || SpawnerSettings::once(8.0.into()),
        |r| SpawnerSettings::rate(r.into()),
    );
    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, spec.additive));
    let sprite_tex = spec
        .sprite
        .map(|kind| crate::vfx::sprites::attach_sprite_slot(&mut module, kind));
    let name = if depth_fade.is_some() {
        format!("{}_soft_depth", spec.name)
    } else {
        spec.name.to_owned()
    };
    let mut asset = EffectAsset::new(spec.capacity, spawner, module)
        .with_name(name)
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(if spec.additive {
            HanabiAlphaMode::Add
        } else {
            HanabiAlphaMode::Blend
        });
    if let Some(m) = init_pos_sphere {
        asset = asset.init(m);
    }
    if let Some(m) = init_pos_ring {
        asset = asset.init(m);
    }
    if let Some(m) = vel_box {
        asset = asset.init(m);
    }
    if let Some(m) = vel_sphere {
        asset = asset.init(m);
    }
    if let Some(m) = vel_ring {
        asset = asset.init(m);
    }
    asset = asset.init(init_age).init(init_lifetime);
    if let Some(m) = init_color {
        asset = asset.init(m);
    }
    if let Some(m) = spin_init {
        asset = asset.init(m);
    }
    if let Some(m) = spin_phase {
        asset = asset.init(m);
    }
    // After `init_lifetime`, which it reads.
    if let Some(m) = spin_fade_start {
        asset = asset.init(m);
    }
    if let Some(m) = accel {
        asset = asset.update(m);
    }
    if let Some(m) = drag {
        asset = asset.update(m);
    }
    if let Some(m) = update_size {
        asset = asset.update(m);
    }
    if let Some(m) = update_color {
        asset = asset.update(m);
    }
    asset = asset.render(ColorOverLifetimeModifier {
        gradient: colors,
        blend: if spec.tinted || spec.lit {
            ColorBlendMode::Modulate
        } else {
            ColorBlendMode::Overwrite
        },
        mask: ColorBlendMask::RGBA,
    });
    if let Size::Gradient(keys) = spec.size {
        let mut sizes = Gradient::new();
        for &(t, s) in keys {
            sizes.add_key(t, Vec3::from_array(s));
        }
        asset = asset.render(SizeOverLifetimeModifier {
            gradient: sizes,
            screen_space_size: false,
        });
    }
    let mut orient = OrientModifier::new(if spec.along_velocity {
        OrientMode::AlongVelocity
    } else {
        OrientMode::FaceCameraPosition
    });
    if let Some(r) = rotation {
        orient = orient.with_rotation(r);
    }
    asset = asset.render(orient);
    if let Some(tex) = sprite_tex {
        asset = asset.render(tex);
        if !spec.additive {
            asset = asset.render(AlphaDiscardModifier);
        }
    } else if spec.round {
        // Feathered `smokePuff`-like sprites instead of hard-edged discs.
        asset = asset.render(crate::vfx::soft_particles::SoftPuffModifier {
            inner: 0.3,
            additive: spec.additive,
        });
    }
    if let Some(fade) = depth_fade {
        asset = asset.render(fade);
    }
    asset
}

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
    round: true,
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
    round: false,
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
    round: false,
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
    round: true,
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

/// Lingering dark blast smoke rising after the fireball (warm ember core cooling into soot).
const BLAST_SMOKE: FxSpec = FxSpec {
    name: "et_explosion_smoke",
    capacity: 64,
    colors: &[
        (0.0, [0.55, 0.28, 0.14, 0.0]),
        (0.10, [0.24, 0.18, 0.15, 0.78]),
        (0.38, [0.16, 0.15, 0.15, 0.64]),
        (0.75, [0.22, 0.21, 0.20, 0.42]),
        (1.0, [0.26, 0.25, 0.24, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [28.0, 28.0, 1.0]), (1.0, [126.0, 126.0, 1.0])]),
    pos_radius: 22.0,
    velocity: Velocity::Sphere(18.0, 72.0),
    lifetime: (2.6, 4.6),
    accel: Vec3::new(0.0, 44.0, 0.0),
    drag: 0.8,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Dirt / debris geyser thrown up by ground blasts.
const BLAST_DIRT: FxSpec = FxSpec {
    name: "et_explosion_dirt",
    capacity: 128,
    colors: &[
        (0.0, [0.34, 0.27, 0.18, 1.0]),
        (0.85, [0.28, 0.22, 0.15, 0.95]),
        (1.0, [0.26, 0.20, 0.14, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [5.6, 5.6, 1.0]), (1.0, [3.2, 3.2, 1.0])]),
    pos_radius: 12.0,
    velocity: Velocity::Box(
        Vec3::new(-150.0, 260.0, -150.0),
        Vec3::new(150.0, 540.0, 150.0),
    ),
    lifetime: (0.9, 1.7),
    accel: Vec3::new(0.0, -720.0, 0.0),
    round: true,
    lit: true,
    sprite: Some(VfxSpriteKind::GroundSplash),
    ..DEFAULT_SPEC
};

/// Tinted non-occluding smoke puff (`CG_SmokePuff`): overheat steam, dust, target smoke.
const SMOKE_PUFF: FxSpec = FxSpec {
    name: "et_smoke_puff",
    capacity: 48,
    colors: &[
        (0.0, [1.0, 1.0, 1.0, 0.0]),
        (0.15, [1.0, 1.0, 1.0, 1.0]),
        (1.0, [1.0, 1.0, 1.0, 0.0]),
    ],
    size: Size::Property {
        start: 0.45,
        end: 1.6,
    },
    pos_radius: 3.0,
    velocity: Velocity::Box(Vec3::new(-8.0, 4.0, -8.0), Vec3::new(8.0, 16.0, 8.0)),
    lifetime: (0.8, 1.2),
    accel: Vec3::new(0.0, 14.0, 0.0),
    drag: 0.6,
    tinted: true,
    drift: true,
    life_prop: true,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Continuous tinted smoke column (`CG_PyroSmokeTrail`, `CG_Smoker`, `EF_SMOKING`).
const SMOKE_COLUMN: FxSpec = FxSpec {
    name: "et_smoke_column",
    capacity: 384,
    spawner_rate: Some(12.0),
    colors: &[
        (0.0, [1.0, 1.0, 1.0, 0.0]),
        (0.1, [1.0, 1.0, 1.0, 1.0]),
        (0.75, [1.0, 1.0, 1.0, 0.6]),
        (1.0, [1.0, 1.0, 1.0, 0.0]),
    ],
    size: Size::Property {
        start: 0.3,
        end: 1.0,
    },
    pos_radius: 5.0,
    velocity: Velocity::Box(Vec3::new(-8.0, 6.0, -8.0), Vec3::new(8.0, 18.0, 8.0)),
    lifetime: (0.8, 1.3),
    accel: Vec3::new(0.0, 6.0, 0.0),
    drag: 0.25,
    tinted: true,
    drift: true,
    life_prop: true,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// `target_smoke` puffs (`CG_Smoker` -> `CG_ParticleSmoke` `P_SMOKE`): every property comes
/// from the entity (`size_range` diameters, `spread` / `drift` velocity, `life`, `fade`), the
/// puff stays fully opaque until `startfade`, then fades out linearly while it rolls.
const SMOKER: FxSpec = FxSpec {
    name: "et_smoker",
    capacity: 512,
    spawner_rate: Some(10.0),
    colors: &[(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
    size: Size::Range,
    pos_radius: 0.5,
    velocity: Velocity::Box(Vec3::NEG_ONE, Vec3::ONE),
    lifetime: (1.0, 1.0),
    tinted: true,
    drift: true,
    life_prop: true,
    spread_prop: true,
    fade_prop: true,
    spin: true,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Rocket / mortar flight smoke trail (`CG_RocketTrail` `blacksmokeanim`), hot exhaust
/// transitioning into dense expanding grey-black contrail smoke.
const ROCKET_TRAIL: FxSpec = FxSpec {
    name: "et_rocket_trail",
    capacity: 256,
    spawner_rate: Some(70.0),
    colors: &[
        (0.0, [0.85, 0.45, 0.18, 0.0]),
        (0.06, [0.42, 0.28, 0.20, 0.70]),
        (0.20, [0.22, 0.21, 0.20, 0.64]),
        (1.0, [0.30, 0.29, 0.28, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [5.0, 5.0, 1.0]), (1.0, [32.0, 32.0, 1.0])]),
    pos_radius: 2.0,
    velocity: Velocity::Sphere(3.0, 12.0),
    lifetime: (0.8, 2.3),
    accel: Vec3::new(0.0, 10.0, 0.0),
    drag: 0.5,
    lit: true,
    sprite: Some(VfxSpriteKind::SmokePuff),
    ..DEFAULT_SPEC
};

/// Rising fire tongues (flame chunks, burning players, flamebarrels, lingering surface fire).
const FIRE: FxSpec = FxSpec {
    name: "et_fire",
    capacity: 192,
    spawner_rate: Some(40.0),
    colors: &[
        (0.0, [3.4, 2.2, 0.8, 0.0]),
        (0.1, [3.2, 1.9, 0.6, 0.9]),
        (0.55, [1.8, 0.6, 0.1, 0.7]),
        (1.0, [0.4, 0.12, 0.04, 0.0]),
    ],
    size: Size::Property {
        start: 0.6,
        end: 0.25,
    },
    pos_radius: 6.0,
    velocity: Velocity::Box(Vec3::new(-10.0, 30.0, -10.0), Vec3::new(10.0, 80.0, 10.0)),
    lifetime: (0.25, 0.5),
    accel: Vec3::new(0.0, 60.0, 0.0),
    additive: true,
    drift: true,
    ..DEFAULT_SPEC
};

/// Continuous flamethrower jet along the emitter-local `+Z` axis (`CG_FireFlameChunks`).
const FLAME_STREAM: FxSpec = FxSpec {
    name: "et_flame_stream",
    capacity: 512,
    spawner_rate: Some(90.0),
    colors: &[
        (0.0, [3.6, 2.6, 1.2, 0.9]),
        (0.3, [3.0, 1.2, 0.2, 0.85]),
        (0.8, [1.0, 0.25, 0.05, 0.45]),
        (1.0, [0.2, 0.15, 0.12, 0.0]),
    ],
    size: Size::Gradient(&[
        (0.0, [4.0, 4.0, 1.0]),
        (0.5, [20.0, 20.0, 1.0]),
        (1.0, [34.0, 34.0, 1.0]),
    ]),
    pos_radius: 1.5,
    velocity: Velocity::Box(Vec3::new(-28.0, -20.0, 0.0), Vec3::new(28.0, 32.0, 0.0)),
    lifetime: (0.85, 1.0),
    accel: Vec3::new(0.0, 70.0, 0.0),
    drag: 0.4,
    additive: true,
    speed_prop: true,
    life_prop: true,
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
        (0.0, [0.88, 0.93, 0.98, 0.0]),
        (0.08, [0.88, 0.93, 0.98, 0.8]),
        (0.7, [0.82, 0.89, 0.96, 0.6]),
        (1.0, [0.80, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.6, 0.9, 1.0]), (1.0, [2.2, 0.6, 1.0])]),
    pos_radius: 9.0,
    velocity: Velocity::Crown {
        out: (25.0, 110.0),
        up: (90.0, 250.0),
    },
    lifetime: (0.4, 0.8),
    accel: Vec3::new(0.0, -800.0, 0.0),
    drag: 0.3,
    along_velocity: true,
    lit: true,
    ..DEFAULT_SPEC
};

/// Central rebound jet of heavier blobs shooting straight up out of a hard water entry.
const WATER_COLUMN: FxSpec = FxSpec {
    name: "et_water_column",
    capacity: 96,
    colors: &[
        (0.0, [0.90, 0.94, 0.98, 0.0]),
        (0.1, [0.90, 0.94, 0.98, 0.85]),
        (0.75, [0.84, 0.90, 0.96, 0.6]),
        (1.0, [0.80, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [4.4, 1.7, 1.0]), (1.0, [2.6, 1.0, 1.0])]),
    pos_radius: 4.0,
    velocity: Velocity::Box(Vec3::new(-24.0, 190.0, -24.0), Vec3::new(24.0, 420.0, 24.0)),
    lifetime: (0.5, 0.95),
    accel: Vec3::new(0.0, -800.0, 0.0),
    drag: 0.2,
    along_velocity: true,
    lit: true,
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
        (0.15, [0.88, 0.93, 0.98, 0.7]),
        (0.8, [0.82, 0.89, 0.96, 0.55]),
        (1.0, [0.80, 0.87, 0.95, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [2.2, 0.6, 1.0]), (1.0, [3.4, 0.5, 1.0])]),
    pos_radius: 9.0,
    velocity: Velocity::Box(Vec3::new(-16.0, -40.0, -16.0), Vec3::new(16.0, 25.0, 16.0)),
    lifetime: (0.3, 0.6),
    accel: Vec3::new(0.0, -800.0, 0.0),
    along_velocity: true,
    drift: true,
    lit: true,
    ..DEFAULT_SPEC
};

/// Blood drips trailing flying gibs (`LEF_SMOKING` / `leMarkType = LEMT_BLOOD`).
const BLOOD_TRAIL: FxSpec = FxSpec {
    name: "et_blood_trail",
    capacity: 192,
    spawner_rate: Some(64.0),
    colors: &[
        (0.0, [0.19, 0.005, 0.005, 0.94]),
        (0.55, [0.11, 0.003, 0.003, 0.78]),
        (1.0, [0.055, 0.001, 0.001, 0.0]),
    ],
    size: Size::Gradient(&[(0.0, [3.8, 2.1, 1.0]), (1.0, [1.8, 1.1, 1.0])]),
    pos_radius: 1.6,
    velocity: Velocity::Box(Vec3::new(-14.0, -8.0, -14.0), Vec3::new(14.0, 14.0, 14.0)),
    lifetime: (0.28, 0.55),
    accel: Vec3::new(0.0, -480.0, 0.0),
    along_velocity: true,
    round: false,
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
    pub blast_smoke: Handle<EffectAsset>,
    pub blast_smoke_soft_depth: Handle<EffectAsset>,
    pub blast_dirt: Handle<EffectAsset>,
    pub smoke_puff: Handle<EffectAsset>,
    pub smoke_puff_soft_depth: Handle<EffectAsset>,
    pub smoke_column: Handle<EffectAsset>,
    pub smoke_column_soft_depth: Handle<EffectAsset>,
    pub smoker: Handle<EffectAsset>,
    pub smoker_soft_depth: Handle<EffectAsset>,
    /// `CG_PyroSmokeTrail` marker / spotter plumes and smoke trails ([`crate::vfx::pyro_smoke`]).
    pub pyro_smoke: Handle<EffectAsset>,
    pub pyro_smoke_soft_depth: Handle<EffectAsset>,
    pub rocket_trail: Handle<EffectAsset>,
    pub fire: Handle<EffectAsset>,
    pub fire_soft_depth: Handle<EffectAsset>,
    pub flame_stream: Handle<EffectAsset>,
    pub flame_stream_soft_depth: Handle<EffectAsset>,
    pub bubbles: Handle<EffectAsset>,
    pub blood_trail: Handle<EffectAsset>,
    pub water_spray: Handle<EffectAsset>,
    pub water_column: Handle<EffectAsset>,
    pub water_mist: Handle<EffectAsset>,
    pub water_drips: Handle<EffectAsset>,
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
            blast_smoke: add(effects, &BLAST_SMOKE),
            blast_smoke_soft_depth: add_soft(effects, &BLAST_SMOKE),
            blast_dirt: add(effects, &BLAST_DIRT),
            smoke_puff: add(effects, &SMOKE_PUFF),
            smoke_puff_soft_depth: add_soft(effects, &SMOKE_PUFF),
            smoke_column: add(effects, &SMOKE_COLUMN),
            smoke_column_soft_depth: add_soft(effects, &SMOKE_COLUMN),
            smoker: add(effects, &SMOKER),
            smoker_soft_depth: add_soft(effects, &SMOKER),
            pyro_smoke: effects.add(crate::vfx::pyro_smoke::build_pyro_smoke_effect(None)),
            pyro_smoke_soft_depth: effects.add(crate::vfx::pyro_smoke::build_pyro_smoke_effect(
                Some(SoftDepthParams::FIRE),
            )),
            rocket_trail: add(effects, &ROCKET_TRAIL),
            fire: add(effects, &FIRE),
            fire_soft_depth: add_soft(effects, &FIRE),
            flame_stream: add(effects, &FLAME_STREAM),
            flame_stream_soft_depth: add_soft(effects, &FLAME_STREAM),
            bubbles: add(effects, &BUBBLES),
            blood_trail: add(effects, &BLOOD_TRAIL),
            water_spray: add(effects, &WATER_SPRAY),
            water_column: add(effects, &WATER_COLUMN),
            water_mist: add(effects, &WATER_MIST),
            water_drips: add(effects, &WATER_DRIPS),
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
            &BLAST_SMOKE,
            &BLAST_DIRT,
            &SMOKE_PUFF,
            &SMOKE_COLUMN,
            &SMOKER,
            &ROCKET_TRAIL,
            &FIRE,
            &FLAME_STREAM,
            &BUBBLES,
            &BLOOD_TRAIL,
            &WATER_SPRAY,
            &WATER_COLUMN,
            &WATER_MIST,
            &WATER_DRIPS,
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
                props.contains(&"life".to_owned()),
                spec.life_prop,
                "{}",
                spec.name
            );
            for (name, declared) in [
                ("spread", spec.spread_prop),
                ("fade", spec.fade_prop),
                ("size_range", matches!(spec.size, Size::Range)),
            ] {
                assert_eq!(props.contains(&name.to_owned()), declared, "{}", spec.name);
            }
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

        // `#200` depth-soft variants bind the scene-depth slot while keeping their properties.
        for spec in [
            &BLAST_SMOKE,
            &SMOKE_PUFF,
            &SMOKE_COLUMN,
            &SMOKER,
            &FIRE,
            &FLAME_STREAM,
        ] {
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
