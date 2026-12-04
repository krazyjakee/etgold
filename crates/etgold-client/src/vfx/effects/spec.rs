//! Declarative [`FxSpec`] effect descriptions and their `bevy_hanabi` asset builder.

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, ExprWriter, Gradient, LinearDragModifier, OrientMode,
    OrientModifier, RoundModifier, SetAttributeModifier, SetPositionCircleModifier,
    SetPositionSphereModifier, SetVelocityCircleModifier, SetVelocitySphereModifier,
    ShapeDimension, SimulationSpace, SizeOverLifetimeModifier, SpawnerSettings, WriterExpr,
};

use crate::vfx::soft_particles::{AlphaDiscardModifier, SoftDepthParams};
use crate::vfx::sprites::VfxSpriteKind;

/// Initial particle velocity distribution.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Velocity {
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
pub(crate) enum Size {
    Gradient(&'static [(f32, [f32; 3])]),
    Property { start: f32, end: f32 },
    Range,
}

/// Edge treatment of untextured particles.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Edge {
    /// Hard-edged quads.
    Hard,
    /// Fully rounded discs (`RoundModifier`).
    #[allow(dead_code)]
    Round,
    /// Feathered `smokePuff`-like falloff starting at the given inner radius fraction.
    SoftPuff(f32),
}

/// Declarative description of one effect asset.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FxSpec {
    pub(crate) name: &'static str,
    pub(crate) capacity: u32,
    /// Default spawner (callers override it per entity through `EffectSpawner`): a continuous
    /// rate, or a one-shot burst of [`Self::burst`] particles.
    pub(crate) spawner_rate: Option<f32>,
    pub(crate) burst: f32,
    pub(crate) colors: &'static [(f32, [f32; 4])],
    pub(crate) size: Size,
    pub(crate) pos_radius: f32,
    /// Spawn on the [`Self::pos_radius`] sphere surface instead of inside its volume.
    pub(crate) spawn_on_surface: bool,
    pub(crate) velocity: Velocity,
    pub(crate) lifetime: (f32, f32),
    pub(crate) accel: Vec3,
    pub(crate) drag: f32,
    /// Apply [`Self::drag`] before [`Self::accel`] each update (buoyant fire / smoke columns);
    /// otherwise acceleration is integrated first.
    pub(crate) drag_first: bool,
    pub(crate) additive: bool,
    pub(crate) along_velocity: bool,
    /// Simulate in emitter-local space (particles move with the emitter).
    pub(crate) local_space: bool,
    /// Edge of untextured particles (ignored when [`Self::sprite`] is set).
    pub(crate) edge: Edge,
    /// Cut out near-transparent texels of alpha-blended sprites.
    pub(crate) alpha_discard: bool,
    /// `tint` (`Vec4`) property seeds `HDR_COLOR`; [`Self::colors`] then modulates it.
    pub(crate) tinted: bool,
    /// `drift` (`Vec3`) property added to the initial velocity (wind / column direction).
    pub(crate) drift: bool,
    /// `speed` (`f32`) property added along local `+Z` (directional jets).
    pub(crate) speed_prop: bool,
    /// `life` (`f32`) property multiplying the lifetime range.
    pub(crate) life_prop: bool,
    /// `spread` (`Vec3`) property scaling the [`Velocity::Box`] sample before `drift` is added
    /// (per-emitter velocity jitter).
    pub(crate) spread_prop: bool,
    /// `fade` (`f32`, lifetime fraction) property: full alpha until `fade`, then linear to `0`
    /// at death (`CG_ParticleSmoke` `startfade`).
    pub(crate) fade_prop: bool,
    /// Random in-plane orientation that starts rolling (4-12 * 12.5 deg/s) once the particle
    /// begins fading (`P_SMOKE` `accumroll`); requires [`Self::fade_prop`].
    pub(crate) spin: bool,
    /// `#307`: `etgold_particle_light` (`Vec4`) RGB-only lighting multiplier.
    pub(crate) lit: bool,
    /// Bind a stock W:ET particle sprite texture via [`crate::vfx::sprites::attach_sprite_slot`].
    pub(crate) sprite: Option<VfxSpriteKind>,
}

pub(crate) const DEFAULT_SPEC: FxSpec = FxSpec {
    name: "",
    capacity: 64,
    spawner_rate: None,
    burst: 8.0,
    colors: &[(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 0.0])],
    size: Size::Gradient(&[(0.0, [2.0, 2.0, 1.0])]),
    pos_radius: 1.0,
    spawn_on_surface: false,
    velocity: Velocity::Box(Vec3::ZERO, Vec3::ZERO),
    lifetime: (0.5, 1.0),
    accel: Vec3::ZERO,
    drag: 0.0,
    drag_first: false,
    additive: false,
    along_velocity: false,
    local_space: false,
    edge: Edge::SoftPuff(0.3),
    alpha_discard: true,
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

pub(super) fn build(spec: &FxSpec) -> EffectAsset {
    build_with_depth(spec, None)
}

pub(crate) fn build_with_depth(spec: &FxSpec, depth: Option<SoftDepthParams>) -> EffectAsset {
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
        dimension: if spec.spawn_on_surface {
            ShapeDimension::Surface
        } else {
            ShapeDimension::Volume
        },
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
            let fading_secs =
                (writer.attr(Attribute::AGE) - writer.attr(Attribute::F32_2)).max(writer.lit(0.0));
            Some(
                (writer.attr(Attribute::F32_1) + writer.attr(Attribute::F32_0) * fading_secs)
                    .expr(),
            )
        }
        _ => None,
    };
    let flipbook = spec
        .sprite
        .and_then(|kind| crate::vfx::sprites::build_flipbook_animation(&writer, kind));
    // Give volumetric flipbook puffs (smoke, explosions, fire) a random initial roll and gentle
    // spin unless the effect already runs `P_SMOKE` spin or aligns along velocity.
    let (puff_roll_init, puff_spin_init, rotation) = match rotation {
        Some(r) => (None, None, Some(r)),
        None if flipbook.is_some() && !spec.along_velocity => {
            let roll = SetAttributeModifier::new(
                Attribute::F32_5,
                writer
                    .lit(0.0)
                    .uniform(writer.lit(std::f32::consts::TAU))
                    .expr(),
            );
            let spin = SetAttributeModifier::new(
                Attribute::F32_6,
                writer.lit(-0.35).uniform(writer.lit(0.35)).expr(),
            );
            let rot = (writer.attr(Attribute::F32_5)
                + writer.attr(Attribute::F32_6) * writer.attr(Attribute::AGE))
            .expr();
            (Some(roll), Some(spin), Some(rot))
        }
        None => (None, None, None),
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
        || SpawnerSettings::once(spec.burst.into()),
        |r| SpawnerSettings::rate(r.into()),
    );
    let roundness = matches!(spec.edge, Edge::Round).then(|| writer.lit(1.0).expr());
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
        .with_simulation_space(if spec.local_space {
            SimulationSpace::Local
        } else {
            SimulationSpace::Global
        })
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
    if let Some(m) = puff_roll_init {
        asset = asset.init(m);
    }
    if let Some(m) = puff_spin_init {
        asset = asset.init(m);
    }
    let (flipbook_update, flipbook_render) = if let Some(fb) = flipbook {
        if let Some(m) = fb.init_offset {
            asset = asset.init(m);
        }
        asset = asset.init(fb.init_index);
        (Some(fb.update_index), Some(fb.render))
    } else {
        (None, None)
    };
    if let Some(m) = drag.filter(|_| spec.drag_first) {
        asset = asset.update(m);
    }
    if let Some(m) = accel {
        asset = asset.update(m);
    }
    if let Some(m) = drag.filter(|_| !spec.drag_first) {
        asset = asset.update(m);
    }
    if let Some(m) = update_size {
        asset = asset.update(m);
    }
    if let Some(m) = update_color {
        asset = asset.update(m);
    }
    if let Some(m) = flipbook_update {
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
        if let Some(fb) = flipbook_render {
            asset = asset.render(fb);
        }
        if spec.alpha_discard && !spec.additive {
            asset = asset.render(AlphaDiscardModifier);
        }
    } else {
        match spec.edge {
            Edge::Hard => {}
            Edge::Round => {
                if let Some(roundness) = roundness {
                    asset = asset.render(RoundModifier { roundness });
                }
            }
            Edge::SoftPuff(inner) => {
                asset = asset.render(crate::vfx::soft_particles::SoftPuffModifier {
                    inner,
                    additive: spec.additive,
                });
            }
        }
    }
    if let Some(fade) = depth_fade {
        asset = asset.render(fade);
    }
    asset
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_order(drag_first: bool) -> Vec<&'static str> {
        let spec = FxSpec {
            accel: Vec3::Y,
            drag: 1.0,
            drag_first,
            ..DEFAULT_SPEC
        };
        build(&spec)
            .update_modifiers()
            .map(|m| {
                if m.as_any().is::<LinearDragModifier>() {
                    "drag"
                } else if m.as_any().is::<AccelModifier>() {
                    "accel"
                } else {
                    "other"
                }
            })
            .collect()
    }

    #[test]
    fn drag_first_controls_drag_accel_update_order() {
        assert_eq!(update_order(false), ["accel", "drag"]);
        assert_eq!(update_order(true), ["drag", "accel"]);
    }
}
