//! `CG_PyroSmokeTrail` smoke: the Field Ops airstrike canister and artillery spotter plumes, the
//! spotter round's flying smoke trails (`WP_SMOKETRAIL`), falling artillery shells and the
//! triggered-landmine warning puff.
//!
//! ET:Legacy (`cg_weapons.c`) emits one `smokePuffShader` puff every 30 ms along the evaluated
//! trajectory, `25 + rnd * 110` units in radius, living 4.8-7.6 s, tinted between the team
//! colour and white (`rnd * 0.5 + 0.5`), at 0.5 alpha, growing from 8 units to full size
//! (`CG_AddScaleFade`). This effect keeps those proportions with a few additions so the column
//! reads as one billowing cloud instead of separate dots:
//!
//! - per-puff final size (`50..270` diameter, scaled by `size`), with an ease-out growth (fast
//!   bloom, slow spread);
//! - per-puff random roll and slow spin;
//! - `streak` (`Vec3`, Bevy space): how far the emitter moved since the last frame. New puffs
//!   are spread back along that segment, matching the 30 ms trajectory stepping of the stock
//!   trail, so a fast missile leaves a continuous ribbon instead of per-frame clumps;
//! - soft fade in / out over the lifetime instead of popping.
//!
//! Properties: `tint` (team colour RGB + peak alpha), `size` (diameter scale), `drift` (rise +
//! wind velocity), `life` (lifetime scale), `streak`, plus the shared particle light.

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, ExprWriter, Gradient, LinearDragModifier, OrientMode,
    OrientModifier, SetAttributeModifier, SimulationSpace, SpawnerSettings,
};

use crate::vfx::particle_lighting::{
    add_particle_light_property, particle_light_color_writer_expr,
};
use crate::vfx::soft_particles::{AlphaDiscardModifier, SoftDepthParams};
use crate::vfx::sprites::{VfxSpriteKind, attach_sprite_slot, build_flipbook_animation};

/// Particle budget of one emitter: a fast trail spawns up to [`PYRO_MAX_RATE`] puffs a second
/// living up to 7.6 s.
pub const PYRO_SMOKE_CAPACITY: u32 = 2048;
/// Stock puff rate (one every 30 ms).
pub const PYRO_BASE_RATE: f32 = 33.0;
/// Highest puff rate of a fast-moving emitter.
pub const PYRO_MAX_RATE: f32 = 240.0;
/// Extra puffs per second per unit/second of emitter speed (one puff every ~12 units).
pub const PYRO_RATE_PER_SPEED: f32 = 1.0 / 12.0;
/// Longest streak honoured (units): anything longer is a teleport / respawn, not motion.
pub const PYRO_MAX_STREAK: f32 = 512.0;

/// Diameter of a fresh puff (`CG_AddScaleFade` starts at radius 8).
const START_DIAMETER: f32 = 16.0;
/// Final puff diameter range (`2 * (25 + rnd * 110)`).
const END_DIAMETER: (f32, f32) = (50.0, 270.0);
/// Puff lifetime range (seconds, `4800 + rand() % 2800` ms).
const LIFETIME: (f32, f32) = (4.8, 7.6);

/// Puffs per second for an emitter moving at `speed` units/second.
#[must_use]
pub fn pyro_rate_for_speed(speed: f32) -> f32 {
    if !speed.is_finite() || speed <= 0.0 {
        return PYRO_BASE_RATE;
    }
    (PYRO_BASE_RATE + speed * PYRO_RATE_PER_SPEED).min(PYRO_MAX_RATE)
}

/// Streak property for an emitter that moved from `prev` to `cur` (Bevy space): the vector
/// back along the path, or zero for a jump.
#[must_use]
pub fn pyro_streak(prev: Vec3, cur: Vec3) -> Vec3 {
    let back = prev - cur;
    if back.is_finite() && back.length() <= PYRO_MAX_STREAK {
        back
    } else {
        Vec3::ZERO
    }
}

/// Builds the pyro smoke effect, optionally with the `#200` scene-depth soft fade.
#[must_use]
pub fn build_pyro_smoke_effect(depth: Option<SoftDepthParams>) -> EffectAsset {
    let writer = ExprWriter::new();
    let tint = writer.add_property("tint", Vec4::new(0.5, 0.5, 1.0, 0.5).into());
    let size = writer.add_property("size", 1.0_f32.into());
    let drift = writer.add_property("drift", Vec3::ZERO.into());
    let life = writer.add_property("life", 1.0_f32.into());
    let streak = writer.add_property("streak", Vec3::ZERO.into());
    let light = add_particle_light_property(&writer);

    // Spread back along this frame's motion, with a little jitter around the nozzle.
    let jitter = writer
        .lit(Vec3::new(-6.0, -2.0, -6.0))
        .uniform(writer.lit(Vec3::new(6.0, 6.0, 6.0)));
    let along = writer.prop(streak) * writer.lit(0.0).uniform(writer.lit(1.0));
    let init_pos = SetAttributeModifier::new(Attribute::POSITION, (jitter + along).expr());
    // Rising / wind-blown drift plus a gentle billow outward.
    let billow = writer
        .lit(Vec3::new(-14.0, -4.0, -14.0))
        .uniform(writer.lit(Vec3::new(14.0, 10.0, 14.0)));
    let init_vel =
        SetAttributeModifier::new(Attribute::VELOCITY, (billow + writer.prop(drift)).expr());
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_life = SetAttributeModifier::new(
        Attribute::LIFETIME,
        (writer.lit(LIFETIME.0).uniform(writer.lit(LIFETIME.1)) * writer.prop(life)).expr(),
    );
    // F32_0: final diameter; F32_1: white mix (`rnd`); F32_2: roll phase; F32_3: spin rate.
    let init_end = SetAttributeModifier::new(
        Attribute::F32_0,
        (writer
            .lit(END_DIAMETER.0)
            .uniform(writer.lit(END_DIAMETER.1))
            * writer.prop(size))
        .expr(),
    );
    let init_mix = SetAttributeModifier::new(
        Attribute::F32_1,
        writer.lit(0.0).uniform(writer.lit(1.0)).expr(),
    );
    let init_phase = SetAttributeModifier::new(
        Attribute::F32_2,
        writer
            .lit(0.0)
            .uniform(writer.lit(std::f32::consts::TAU))
            .expr(),
    );
    let init_spin = SetAttributeModifier::new(
        Attribute::F32_3,
        writer.lit(-0.35).uniform(writer.lit(0.35)).expr(),
    );

    // `rnd * 0.5 + 0.5` on the non-team channels: lerp the team colour toward white, keep alpha.
    let white_rgb = (writer.lit(Vec4::ONE) - writer.prop(tint))
        * writer.lit(Vec4::new(1.0, 1.0, 1.0, 0.0))
        * writer.attr(Attribute::F32_1);
    let base = writer.prop(tint) + white_rgb;
    let lit = particle_light_color_writer_expr(&writer, light, None);
    let color = (base * lit).expr();
    let init_color = SetAttributeModifier::new(Attribute::HDR_COLOR, color);
    let update_color = SetAttributeModifier::new(Attribute::HDR_COLOR, color);

    // Ease-out growth: `start + (end - start) * t * (2 - t)`, the puff blooming quickly then
    // spreading slowly.
    let t = writer.attr(Attribute::AGE) / writer.attr(Attribute::LIFETIME);
    let ease = t.clone() * (writer.lit(2.0) - t);
    let start = writer.lit(START_DIAMETER) * writer.prop(size).max(writer.lit(0.25));
    let grown = start.clone() + (writer.attr(Attribute::F32_0) - start) * ease;
    let update_size = SetAttributeModifier::new(Attribute::SIZE, grown.expr());
    let rotation = (writer.attr(Attribute::F32_2)
        + writer.attr(Attribute::F32_3) * writer.attr(Attribute::AGE))
    .expr();
    let drag = LinearDragModifier::new(writer.lit(0.35).expr());
    let buoyancy = AccelModifier::new(writer.lit(Vec3::new(0.0, 3.0, 0.0)).expr());
    let flipbook = build_flipbook_animation(&writer, VfxSpriteKind::SmokePuff);

    let mut module = writer.finish();
    let depth_fade = depth.map(|d| d.attach(&mut module, false));
    let sprite = attach_sprite_slot(&mut module, VfxSpriteKind::SmokePuff);

    let mut alpha = Gradient::new();
    alpha.add_key(0.0, Vec4::new(1.0, 1.0, 1.0, 0.0));
    alpha.add_key(0.06, Vec4::new(1.0, 1.0, 1.0, 1.0));
    alpha.add_key(0.45, Vec4::new(1.0, 1.0, 1.0, 0.7));
    alpha.add_key(1.0, Vec4::new(1.0, 1.0, 1.0, 0.0));

    let name = if depth_fade.is_some() {
        "et_pyro_smoke_soft_depth"
    } else {
        "et_pyro_smoke"
    };
    let mut asset = EffectAsset::new(
        PYRO_SMOKE_CAPACITY,
        SpawnerSettings::rate(PYRO_BASE_RATE.into()),
        module,
    )
    .with_name(name)
    .with_simulation_space(SimulationSpace::Global)
    .with_alpha_mode(HanabiAlphaMode::Blend)
    .init(init_pos)
    .init(init_vel)
    .init(init_age)
    .init(init_life)
    .init(init_end)
    .init(init_mix)
    .init(init_phase)
    .init(init_spin)
    .init(init_color);
    let (flipbook_update, flipbook_render) = if let Some(fb) = flipbook {
        if let Some(m) = fb.init_offset {
            asset = asset.init(m);
        }
        asset = asset.init(fb.init_index);
        (Some(fb.update_index), Some(fb.render))
    } else {
        (None, None)
    };
    asset = asset
        .update(drag)
        .update(buoyancy)
        .update(update_size)
        .update(update_color);
    if let Some(m) = flipbook_update {
        asset = asset.update(m);
    }
    asset = asset
        .render(ColorOverLifetimeModifier {
            gradient: alpha,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition).with_rotation(rotation))
        .render(sprite);
    if let Some(fb) = flipbook_render {
        asset = asset.render(fb);
    }
    asset = asset.render(AlphaDiscardModifier);
    if let Some(fade) = depth_fade {
        asset.render(fade)
    } else {
        asset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_scales_with_speed_and_caps() {
        assert_eq!(pyro_rate_for_speed(0.0), PYRO_BASE_RATE);
        assert_eq!(pyro_rate_for_speed(f32::NAN), PYRO_BASE_RATE);
        assert!((pyro_rate_for_speed(1200.0) - (PYRO_BASE_RATE + 100.0)).abs() < 1e-3);
        assert_eq!(pyro_rate_for_speed(100_000.0), PYRO_MAX_RATE);
    }

    #[test]
    fn streak_points_back_and_ignores_jumps() {
        let s = pyro_streak(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO);
        assert_eq!(s, Vec3::new(0.0, 10.0, 0.0));
        assert_eq!(pyro_streak(Vec3::ZERO, Vec3::X * 5000.0), Vec3::ZERO);
    }

    #[test]
    fn effect_declares_the_entity_fx_properties() {
        for depth in [None, Some(SoftDepthParams::FIRE)] {
            let asset = build_pyro_smoke_effect(depth);
            let props: Vec<String> = asset
                .properties()
                .iter()
                .map(|p| p.name().to_owned())
                .collect();
            for name in [
                "tint",
                "size",
                "drift",
                "life",
                "streak",
                crate::vfx::particle_lighting::PARTICLE_LIGHT_PROP,
            ] {
                assert!(props.iter().any(|p| p == name), "{name}");
            }
        }
    }
}
