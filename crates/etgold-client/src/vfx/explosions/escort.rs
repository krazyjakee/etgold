//! Finite world-space effects for the escort finale and the avalanche.
use super::*;

fn billow(
    rng: &mut BlastRng,
    pos: Vec3,
    vel: Vec3,
    delay_sec: f32,
    diameter: f32,
    snow: bool,
) -> StagedParticleSpec {
    let wisp = rng.f01() < 0.3;
    let phase = rng.range(0., 64.);
    let tint = if snow {
        Vec3::new(0.78, 0.86, 0.98)
    } else {
        Vec3::new(0.31, 0.29, 0.27)
    } * rng.range(0.75, 1.);
    let opacity = if wisp { 0.32 } else { 0.7 };
    StagedParticleSpec {
        atlas: if wisp {
            SmokeAtlas::Wispy
        } else {
            SmokeAtlas::Cloud
        },
        delay_sec,
        pos,
        vel,
        accel: Vec3::NEG_Y * if snow { 48. } else { 90. },
        drag: rng.range(0.8, 1.6),
        drag_first: true,
        lifetime: rng.range(1.6, 3.2),
        start_size: diameter * 0.18,
        end_size: diameter * 1.3,
        stretch: rng.range(0.7, 1.4),
        end_stretch: 1.,
        align_dir: Vec3::ZERO,
        roll_phase: rng.range(0., std::f32::consts::TAU),
        spin_rate: rng.range(-1., 1.),
        soft_fade_dist: 56.,
        curve: StagedParticleCurve {
            mid_size: diameter,
            mid_t: 0.42,
            frame_start: phase,
            frame_end: phase + rng.range(32., 62.),
            color_keys: [
                (0., tint.extend(0.).to_array()),
                (0.09, tint.extend(opacity).to_array()),
                (0.48, tint.extend(opacity * 0.74).to_array()),
                (1., tint.extend(0.).to_array()),
            ],
            lit_start_t: 0.,
            lit_end_t: 0.15,
            lit_max: 0.5,
        },
    }
}

/// A dense leading edge fans out downhill. The flanks lag behind the centre,
/// then run out over the deposited bank instead of continuing to rise like smoke.
pub(crate) fn avalanche(
    start: Vec3,
    end: Vec3,
    duration: f32,
    elapsed: f32,
    quality: VfxQuality,
) -> Vec<StagedParticleSpec> {
    let mut rng = BlastRng::from_detonation(start, ExplosionKind::Landmine, 0);
    let forward = (end - start).with_y(0.).normalize_or_zero();
    let side = Vec3::Y.cross(forward);
    let count = scaled_count(210, quality, 48);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = (i as f32 + rng.f01()) / count as f32;
        let delay = t * duration - elapsed;
        if delay < -0.15 {
            continue;
        }
        let lateral = rng.range(-1., 1.);
        let travel = (t * (0.6 + 0.4 * t) - 0.12 * lateral * lateral).max(0.);
        let width = 145. + 470. * travel;
        let pos = start.lerp(end, travel)
            + side * (width * lateral)
            + forward * rng.range(-92., 68.)
            + Vec3::Y * rng.range(0., 90.);
        let vel = forward * rng.range(175., 490.)
            + side * lateral * rng.range(60., 235.)
            + Vec3::Y * rng.range(-92., 162.);
        let size = rng.range(164., 390.) * (0.75 + 0.65 * travel);
        out.push(billow(&mut rng, pos, vel, delay.max(0.), size, true));
    }
    out
}

/// The office sits between two truss joints. Cut them in sequence, then throw
/// a separate skirt of dust out from the valley floor when the deck hits.
pub(crate) fn demolition(
    office: Vec3,
    floor: Vec3,
    quality: VfxQuality,
) -> Vec<StagedParticleSpec> {
    let mut out = Vec::new();
    for (seq, (offset, delay, radius)) in [
        (Vec3::new(-560., 130., 190.), 0., 230.),
        (Vec3::new(538., 84., -162.), 0.17, 205.),
        (Vec3::new(60., 274., 42.), 0.46, 280.),
    ]
    .into_iter()
    .enumerate()
    {
        let (blast, _) = build_staged_explosion_particles(
            office + offset,
            Vec3::Y,
            radius,
            ExplosionKind::Dynamite,
            ImpactSurface::Metal,
            quality,
            quality.soft_particles_enabled(),
            seq as u32,
        );
        out.extend(blast.into_iter().map(|mut p| {
            p.delay_sec += delay;
            p
        }));
    }
    // Same 800 u/s² gravity as the authoritative falling span.
    let impact = ((office.y - floor.y).max(0.) / 400.).sqrt().min(2.15);
    let mut rng = BlastRng::from_detonation(floor, ExplosionKind::Dynamite, 4);
    for _ in 0..scaled_count(68, quality, 24) {
        let angle = rng.range(0., std::f32::consts::TAU);
        let dir = Vec3::new(angle.cos(), 0., angle.sin());
        let pos = floor + dir * Vec3::new(495., 0., 186.) * rng.f01();
        let vel = dir * rng.range(180., 670.) + Vec3::Y * rng.range(120., 520.);
        let delay = impact + rng.range(0., 0.42);
        let size = rng.range(280., 670.);
        out.push(billow(&mut rng, pos, vel, delay, size, false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slide_fans_out_and_late_joins_skip_the_summit() {
        let end = Vec3::new(0., -800., 2200.);
        let snow = avalanche(Vec3::ZERO, end, 5., 3., VfxQuality::Classic);
        assert!(snow.iter().all(|p| p.pos.z > 500. && p.vel.z > 0.));
        assert!(snow.iter().any(|p| p.pos.x > 150.));
        assert!(snow.iter().any(|p| p.pos.x < -150.));
    }

    #[test]
    fn charges_precede_valley_impact() {
        let blast = demolition(Vec3::Y * 1500., Vec3::ZERO, VfxQuality::Classic);
        assert!(
            blast
                .iter()
                .any(|p| p.atlas == SmokeAtlas::Explosion && p.pos.y > 1400.)
        );
        assert!(blast.iter().any(|p| p.pos.y == 0. && p.delay_sec > 1.8));
    }
}
