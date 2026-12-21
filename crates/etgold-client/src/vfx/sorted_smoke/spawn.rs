//! Deterministic PRNG and per-emitter particle spawning for [`SortedSmokePool`].

use bevy::prelude::*;
use etgold_physics::{CONTENTS_SOLID, ClipMap};

use super::pool::{MAX_SORTED_SMOKE_PARTICLES, SmokeSimCache, SortedSmokePool, move_marker};
use super::presets::{
    SmokeParticle, SortedSmokeEmitter, SortedSmokeEmitterKind, StagedParticleSpec,
};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::vfx::smoke::{
    COVERT_SMOKE_DEFAULT_RADIUS, SMOKEBOMB_GROWTH_PER_UNIT, SMOKEBOMB_MAX_TRAVEL_RADIUS,
    SMOKEBOMB_MIN_HIT_DIST, SMOKEBOMB_OCCLUSION_TO_TRAVEL_RATIO, SMOKEBOMB_SMOKE_VELOCITY,
    SMOKEBOMB_START_SIZE,
};

/// Fast deterministic SplitMix64 PRNG (zero external crate dependency, reproducible under
/// `--seed`).
#[derive(Debug, Clone)]
pub(super) struct SmokeRng {
    state: u64,
}

impl Default for SmokeRng {
    fn default() -> Self {
        Self {
            state: 0x517C_C1B7_2722_0A95,
        }
    }
}

impl SmokeRng {
    pub(super) fn reseed(&mut self, seed: u64) {
        self.state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    fn f32_01(&mut self) -> f32 {
        // 24-bit mantissa precision.
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    #[inline]
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32_01()
    }

    #[inline]
    fn vec3_box(&mut self, min: Vec3, max: Vec3) -> Vec3 {
        Vec3::new(
            self.range(min.x, max.x),
            self.range(min.y, max.y),
            self.range(min.z, max.z),
        )
    }

    /// Uniform point inside a unit sphere volume (rejection-free cube-root radius).
    fn unit_sphere_volume(&mut self) -> Vec3 {
        let dir = self.unit_sphere_surface();
        let r = self.f32_01().cbrt();
        dir * r
    }

    /// Uniform unit direction on the unit sphere surface.
    fn unit_sphere_surface(&mut self) -> Vec3 {
        let z = self.range(-1.0, 1.0);
        let phi = self.range(0.0, std::f32::consts::TAU);
        let r = (1.0 - z * z).max(0.0).sqrt();
        Vec3::new(r * phi.cos(), z, r * phi.sin())
    }
}

impl SortedSmokePool {
    /// Spawns one particle from `emitter` located at `gtf`.
    pub(super) fn spawn_from_emitter(
        &mut self,
        entity: Entity,
        emitter: &SortedSmokeEmitter,
        gtf: &GlobalTransform,
        clip: Option<&ClipMap>,
    ) {
        self.spawn_from_emitter_opt(Some(entity), emitter, gtf, clip);
    }

    /// Emits a one-shot (`burst_remaining` or `staged`) smoke burst directly into the pool
    /// without spawning an intermediate ECS emitter entity.
    pub fn emit_one_shot_burst(
        &mut self,
        mut emitter: SortedSmokeEmitter,
        transform: Transform,
        light_rgb: Vec3,
        clip: Option<&ClipMap>,
    ) {
        if !emitter.staged.is_empty() {
            for spec in emitter.staged.drain(..) {
                self.spawn_staged_opt(None, light_rgb, spec);
            }
            return;
        }
        let count = emitter
            .burst_remaining
            .min(MAX_SORTED_SMOKE_PARTICLES as u32);
        if count == 0 {
            return;
        }
        emitter.light_rgb = light_rgb;
        let gtf = GlobalTransform::from(transform);
        for _ in 0..count {
            self.spawn_from_emitter_opt(None, &emitter, &gtf, clip);
        }
    }

    fn spawn_from_emitter_opt(
        &mut self,
        entity: Option<Entity>,
        emitter: &SortedSmokeEmitter,
        gtf: &GlobalTransform,
        clip: Option<&ClipMap>,
    ) {
        let origin = gtf.translation();
        let (scale_vec, rot, _) = gtf.to_scale_rotation_translation();
        let scale = scale_vec.x.abs().clamp(0.05, 8.0);
        let atlas = emitter.kind.atlas();
        let frame_offset = self.rng.range(0.0, atlas.frame_count());
        let spawn_id = self.next_spawn_id;
        self.next_spawn_id = self.next_spawn_id.wrapping_add(1);

        let mut particle = match emitter.kind {
            SortedSmokeEmitterKind::PyroSmoke => {
                let jitter = self
                    .rng
                    .vec3_box(Vec3::new(-4.0, -2.0, -4.0), Vec3::new(4.0, 4.0, 4.0));
                let along = emitter.streak * self.rng.f32_01();
                let billow = self
                    .rng
                    .vec3_box(Vec3::new(-7.0, -2.0, -7.0), Vec3::new(7.0, 6.0, 7.0));
                let white_mix = self.rng.f32_01();
                let base_rgb = Vec3::new(
                    emitter.tint.x + (1.0 - emitter.tint.x) * white_mix,
                    emitter.tint.y + (1.0 - emitter.tint.y) * white_mix,
                    emitter.tint.z + (1.0 - emitter.tint.z) * white_mix,
                );
                let start_size = 12.0 * emitter.size.max(0.25);
                let end_size = self.rng.range(36.0, 104.0) * emitter.size.max(0.05);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + jitter + along,
                    vel: billow + emitter.drift,
                    accel: Vec3::new(0.0, 2.0, 0.0),
                    drag: 0.42,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(2.6, 4.2) * emitter.life_scale.max(0.05),
                    start_size,
                    end_size,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::new(base_rgb.x, base_rgb.y, base_rgb.z, emitter.tint.w),
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::CovertSmoke { particle_size, .. } => {
                // Match W:ET `CG_SpawnSmokeSprite` + `CG_SmokeSpritePhysics` (`cg_effects.c`):
                // emit from `origin` (`canister + 32 u`), travel outward at `78 u/s` along a
                // unit-sphere direction with `dir.y *= 0.44` (matching W:ET's flattened oblate
                // dome after accounting for `Cloud01`'s fuller top edge vs `smokepuff.tga`), grow
                // linearly `16 + 1.25 * dist`, and expire at `dist = effect1Time * 0.5` (`320 u`
                // peak). `puff_scale` (`~0.79–0.86`, equal-area ratio `sqrt(0.290 / 0.435)`)
                // calibrates `Cloud01`'s fuller alpha mask to match `smokepuff.tga`'s visual area.
                let travel_radius = (scale * COVERT_SMOKE_DEFAULT_RADIUS
                    / SMOKEBOMB_OCCLUSION_TO_TRAVEL_RATIO)
                    .clamp(8.0, SMOKEBOMB_MAX_TRAVEL_RADIUS);
                let lifetime = (travel_radius / SMOKEBOMB_SMOKE_VELOCITY).max(0.1);
                let puff_scale = (particle_size / 140.0).clamp(0.70, 0.95);
                let mut dir = self.rng.unit_sphere_surface();
                dir.y *= 0.44;
                let vel = dir * SMOKEBOMB_SMOKE_VELOCITY;
                let end_size =
                    (SMOKEBOMB_START_SIZE + SMOKEBOMB_GROWTH_PER_UNIT * travel_radius) * puff_scale;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin,
                    vel,
                    accel: Vec3::ZERO,
                    drag: 0.0,
                    drag_first: false,
                    age: 0.0,
                    lifetime,
                    start_size: SMOKEBOMB_START_SIZE * puff_scale,
                    end_size,
                    scale: puff_scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.18, 0.18),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::BurningTank => {
                let offset = self.rng.unit_sphere_volume() * (18.0 * scale);
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-18.0, 52.0, -18.0), Vec3::new(18.0, 96.0, 18.0));
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(14.0, 18.0, 6.0),
                    drag: 0.45,
                    drag_first: true,
                    age: 0.0,
                    lifetime: self.rng.range(2.8, 4.5),
                    start_size: 22.0 * scale,
                    end_size: 94.0 * scale,
                    scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::Smoker | SortedSmokeEmitterKind::PoolSmoke { .. } => {
                let offset =
                    if let SortedSmokeEmitterKind::PoolSmoke { half_extents } = emitter.kind {
                        self.rng.vec3_box(-half_extents, half_extents)
                    } else {
                        self.rng.unit_sphere_volume() * 0.5
                    };
                let jitter = self.rng.vec3_box(Vec3::NEG_ONE, Vec3::ONE) * emitter.spread;
                let lifetime = emitter.life_scale.max(0.05);
                let spin_rate = self.rng.range(
                    4.0_f32 * 12.5_f32.to_radians(),
                    12.0_f32 * 12.5_f32.to_radians(),
                );
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset,
                    vel: jitter + emitter.drift,
                    accel: Vec3::ZERO,
                    drag: 0.0,
                    drag_first: false,
                    age: 0.0,
                    lifetime,
                    start_size: emitter.size,
                    end_size: emitter.size_end,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate,
                    spin_start_age: emitter.fade_start * lifetime,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: emitter.fade_start,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::SmokeColumn => {
                let offset = self.rng.unit_sphere_volume() * 5.0;
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-8.0, 6.0, -8.0), Vec3::new(8.0, 18.0, 8.0))
                    + emitter.drift;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 6.0, 0.0),
                    drag: 0.25,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 1.3) * emitter.life_scale.max(0.05),
                    start_size: emitter.size * 0.3,
                    end_size: emitter.size,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::RocketTrail => {
                let offset = self.rng.unit_sphere_volume() * 2.0;
                let along = emitter.streak * self.rng.f32_01();
                let vel = self.rng.unit_sphere_surface() * self.rng.range(3.0, 12.0);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset + along,
                    vel,
                    accel: Vec3::new(0.0, 10.0, 0.0),
                    drag: 0.5,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 2.3),
                    start_size: 6.0,
                    end_size: 36.0,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::BlastSmoke => {
                let offset = rot * (self.rng.unit_sphere_volume() * (22.0 * scale));
                let vel =
                    rot * (self.rng.unit_sphere_surface() * self.rng.range(18.0, 72.0) * scale);
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 44.0, 0.0),
                    drag: 0.8,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(2.6, 4.6),
                    start_size: 28.0 * scale,
                    end_size: 126.0 * scale,
                    scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: Vec4::ONE,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::SmokePuff => {
                let offset = self.rng.unit_sphere_volume() * 3.0;
                let vel = self
                    .rng
                    .vec3_box(Vec3::new(-8.0, 4.0, -8.0), Vec3::new(8.0, 16.0, 8.0))
                    + emitter.drift;
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: entity,
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 14.0, 0.0),
                    drag: 0.6,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(0.8, 1.2) * emitter.life_scale.max(0.05),
                    start_size: emitter.size * 0.45,
                    end_size: emitter.size * 1.6,
                    scale: 1.0,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.35, 0.35),
                    spin_start_age: 0.0,
                    frame_offset,
                    base_color: emitter.tint,
                    light_rgb: emitter.light_rgb,
                    fade_start: 0.0,
                    soft_fade_dist: emitter.soft_fade_dist,
                    stretch: 1.0,
                    end_stretch: 1.0,
                    align_dir: Vec3::ZERO,
                    staged: None,
                }
            }
            SortedSmokeEmitterKind::StagedBurst => return,
        };
        let mut sim = SmokeSimCache::default();
        if matches!(particle.kind, SortedSmokeEmitterKind::PyroSmoke)
            && let Some(clip) = clip
        {
            let Some(pos) = move_marker(clip, origin, particle.pos, &mut particle.vel) else {
                return;
            };
            particle.pos = pos;
            sim.pyro_last_traced_pos = pos;
            sim.pyro_trace_initialized = true;
        } else if matches!(particle.kind, SortedSmokeEmitterKind::CovertSmoke { .. })
            && let Some(clip) = clip
            && particle.vel.length_squared() > 0.0
        {
            // CovertSmoke travels in a straight line at constant velocity with zero drag/accel,
            // so a single spawn-time ray trace precomputes the exact wall stop point & age
            // (zero `box_trace` calls per frame during simulation).
            let max_lifetime =
                (SMOKEBOMB_MAX_TRAVEL_RADIUS / SMOKEBOMB_SMOKE_VELOCITY).max(particle.lifetime);
            let end_pos = particle.pos + particle.vel * max_lifetime;
            if particle.pos.is_finite() && end_pos.is_finite() {
                let tr = clip.box_trace(
                    bevy_to_et_pos(particle.pos),
                    bevy_to_et_pos(end_pos),
                    glam::Vec3::ZERO,
                    glam::Vec3::ZERO,
                    0,
                    CONTENTS_SOLID,
                );
                if tr.start_solid || tr.all_solid {
                    return;
                }
                if tr.fraction < 1.0 {
                    let hit_age = tr.fraction * max_lifetime;
                    if hit_age * SMOKEBOMB_SMOKE_VELOCITY < SMOKEBOMB_MIN_HIT_DIST {
                        return;
                    }
                    sim.wall_hit_age = hit_age;
                    sim.wall_stop_pos = et_to_bevy_pos(tr.end_pos);
                }
            }
        }
        self.push_particle_with_sim(particle, sim);
    }

    /// Spawns one pre-choreographed staged particle (fireball lobe, dirt spear, dust skirt, smoke)
    /// from a [`SortedSmokeEmitterKind::StagedBurst`] emitter.
    pub(super) fn spawn_staged(
        &mut self,
        entity: Entity,
        light_rgb: Vec3,
        spec: StagedParticleSpec,
    ) {
        self.spawn_staged_opt(Some(entity), light_rgb, spec);
    }

    fn spawn_staged_opt(
        &mut self,
        entity: Option<Entity>,
        light_rgb: Vec3,
        spec: StagedParticleSpec,
    ) {
        let spawn_id = self.next_spawn_id;
        self.next_spawn_id = self.next_spawn_id.wrapping_add(1);
        self.push_particle(SmokeParticle {
            spawn_id,
            atlas: spec.atlas,
            kind: SortedSmokeEmitterKind::StagedBurst,
            emitter: entity,
            pos: spec.pos,
            vel: spec.vel,
            accel: spec.accel,
            drag: spec.drag,
            drag_first: spec.drag_first,
            age: -spec.delay_sec.max(0.0),
            lifetime: spec.lifetime.max(0.02),
            start_size: spec.start_size,
            end_size: spec.end_size,
            scale: 1.0,
            roll_phase: spec.roll_phase,
            spin_rate: spec.spin_rate,
            spin_start_age: 0.0,
            frame_offset: spec.curve.frame_start,
            base_color: Vec4::ONE,
            light_rgb,
            fade_start: 0.0,
            soft_fade_dist: spec.soft_fade_dist,
            stretch: spec.stretch,
            end_stretch: spec.end_stretch,
            align_dir: spec.align_dir,
            staged: Some(spec.curve),
        });
    }
}
