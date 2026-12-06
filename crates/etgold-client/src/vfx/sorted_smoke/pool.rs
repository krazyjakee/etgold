//! Bounded O(1)-eviction smoke particle pool, deterministic PRNG, and simulation system.

use std::collections::HashMap;

use bevy::prelude::*;

use super::presets::{
    SmokeParticle, SortedSmokeEmitter, SortedSmokeEmitterKind, StagedParticleSpec,
};
use crate::bridge::ClientGameSession;
use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::vfx::VfxResetWatch;
use crate::vfx::smoke::COVERT_SMOKE_DEFAULT_RADIUS;

/// Hard global cap on concurrent depth-sorted smoke/blast particles so untrusted server entity
/// spam can never cause unbounded memory growth or OOM (`6144 * 4 = 24576 <= u16::MAX`).
pub const MAX_SORTED_SMOKE_PARTICLES: usize = 6144;

/// Maximum particles a single continuous emitter can emit in one frame (guards dt spikes).
const MAX_EMIT_PER_FRAME: u32 = 32;

/// Fast deterministic SplitMix64 PRNG (zero external crate dependency, reproducible under
/// `--seed`).
#[derive(Debug, Clone)]
struct SmokeRng {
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
    fn reseed(&mut self, seed: u64) {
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

/// Sentinel index representing an empty link in [`SortedSmokePool`]'s O(1) FIFO lists.
const FIFO_NONE: usize = usize::MAX;

/// Doubly-linked FIFO pointers kept in 1-to-1 lockstep with `SortedSmokePool::particles` so
/// both cap eviction and `swap_remove` expiry run in strict O(1) time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParticleLink {
    prev: usize,
    next: usize,
}

impl ParticleLink {
    const EMPTY: Self = Self {
        prev: FIFO_NONE,
        next: FIFO_NONE,
    };
}

impl Default for ParticleLink {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Head/tail cursor pair for an O(1) intrusive FIFO queue over `SortedSmokePool::particles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParticleFifo {
    head: usize,
    tail: usize,
}

impl ParticleFifo {
    const EMPTY: Self = Self {
        head: FIFO_NONE,
        tail: FIFO_NONE,
    };
}

impl Default for ParticleFifo {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Global bounded pool of simulated smoke particles shared across all sorted smoke emitters.
#[derive(Resource, Debug, Default)]
pub struct SortedSmokePool {
    pub(super) particles: Vec<SmokeParticle>,
    /// Intrusive FIFO links parallel to `particles` (`links.len() == particles.len()`).
    links: Vec<ParticleLink>,
    /// Oldest-to-newest O(1) FIFO of decorative (`!is_tactical()`) particle indices.
    deco_fifo: ParticleFifo,
    /// Oldest-to-newest O(1) FIFO of tactical (`CovertSmoke`) particle indices.
    tactical_fifo: ParticleFifo,
    rng: SmokeRng,
    next_spawn_id: u64,
    reset: VfxResetWatch,
    /// Scratch sort indices per atlas bucket (reused every frame to avoid allocations).
    pub(super) sort_scratch: [Vec<(f32, u64, usize)>; 4],
    /// Scratch GPU particle buffer (`1` header `vec4<f32>` + `3` `vec4<f32>` per active puff).
    pub(super) gpu_particles: Vec<[f32; 4]>,
    /// Last observed per-emitter `light_rgb` so steady frames skip per-particle light sync.
    emitter_light_cache: HashMap<Entity, Vec3>,
    /// Emitters whose `light_rgb` changed this frame (reused scratch map).
    pub(super) changed_emitter_lights: HashMap<Entity, Vec3>,
}

impl SortedSmokePool {
    /// Returns the number of currently alive smoke particles across all atlases.
    #[must_use]
    pub fn len(&self) -> usize {
        self.particles.len()
    }

    /// Returns `true` when no depth-sorted smoke particles are alive.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.particles.is_empty()
    }

    /// Read-only slice of alive particles (for diagnostics / tests).
    #[must_use]
    pub fn particles(&self) -> &[SmokeParticle] {
        &self.particles
    }

    /// Drops every active smoke particle (level teardown, disconnect, or capture epoch reset).
    pub fn clear(&mut self) {
        self.particles.clear();
        self.links.clear();
        self.deco_fifo = ParticleFifo::EMPTY;
        self.tactical_fifo = ParticleFifo::EMPTY;
        self.emitter_light_cache.clear();
        self.changed_emitter_lights.clear();
    }

    #[inline]
    fn fifo_mut(&mut self, tactical: bool) -> &mut ParticleFifo {
        if tactical {
            &mut self.tactical_fifo
        } else {
            &mut self.deco_fifo
        }
    }

    #[inline]
    fn fifo_push_back(&mut self, tactical: bool, idx: usize) {
        let prev_tail = self.fifo_mut(tactical).tail;
        self.links[idx] = ParticleLink {
            prev: prev_tail,
            next: FIFO_NONE,
        };
        if prev_tail != FIFO_NONE {
            self.links[prev_tail].next = idx;
        } else {
            self.fifo_mut(tactical).head = idx;
        }
        self.fifo_mut(tactical).tail = idx;
    }

    #[inline]
    fn fifo_unlink(&mut self, tactical: bool, idx: usize) {
        let link = self.links[idx];
        if link.prev != FIFO_NONE {
            self.links[link.prev].next = link.next;
        } else {
            self.fifo_mut(tactical).head = link.next;
        }
        if link.next != FIFO_NONE {
            self.links[link.next].prev = link.prev;
        } else {
            self.fifo_mut(tactical).tail = link.prev;
        }
        self.links[idx] = ParticleLink::EMPTY;
    }

    #[inline]
    fn fifo_pop_front(&mut self, tactical: bool) -> Option<usize> {
        let head = self.fifo_mut(tactical).head;
        if head == FIFO_NONE {
            return None;
        }
        self.fifo_unlink(tactical, head);
        Some(head)
    }

    /// Removes expired particle `idx` in O(1) while keeping both FIFO queues intact.
    pub(super) fn swap_remove_particle(&mut self, idx: usize) {
        let tactical = self.particles[idx].kind.is_tactical();
        self.fifo_unlink(tactical, idx);
        let last = self.particles.len() - 1;
        self.particles.swap_remove(idx);
        self.links.swap_remove(idx);
        if idx != last {
            let moved_tactical = self.particles[idx].kind.is_tactical();
            let moved_link = self.links[idx];
            if moved_link.prev != FIFO_NONE {
                self.links[moved_link.prev].next = idx;
            } else {
                self.fifo_mut(moved_tactical).head = idx;
            }
            if moved_link.next != FIFO_NONE {
                self.links[moved_link.next].prev = idx;
            } else {
                self.fifo_mut(moved_tactical).tail = idx;
            }
        }
    }

    /// Pushes a newly spawned particle in O(1), enforcing [`MAX_SORTED_SMOKE_PARTICLES`] while
    /// keeping tactical [`SortedSmokeEmitterKind::CovertSmoke`] puffs prioritized over decorative
    /// smoke.
    pub(super) fn push_particle(&mut self, particle: SmokeParticle) {
        let tactical = particle.kind.is_tactical();
        if self.particles.len() < MAX_SORTED_SMOKE_PARTICLES {
            let idx = self.particles.len();
            self.particles.push(particle);
            self.links.push(ParticleLink::EMPTY);
            self.fifo_push_back(tactical, idx);
            return;
        }
        if tactical {
            // Evict the oldest decorative puff first, else the oldest tactical puff.
            let victim = self
                .fifo_pop_front(false)
                .or_else(|| self.fifo_pop_front(true));
            if let Some(idx) = victim {
                self.particles[idx] = particle;
                self.fifo_push_back(true, idx);
            }
        } else if let Some(idx) = self.fifo_pop_front(false) {
            self.particles[idx] = particle;
            self.fifo_push_back(false, idx);
        }
    }

    /// Spawns one particle from `emitter` located at `gtf`.
    pub(super) fn spawn_from_emitter(
        &mut self,
        entity: Entity,
        emitter: &SortedSmokeEmitter,
        gtf: &GlobalTransform,
    ) {
        let origin = gtf.translation();
        let (scale_vec, rot, _) = gtf.to_scale_rotation_translation();
        let scale = scale_vec.x.abs().clamp(0.1, 8.0);
        let atlas = emitter.kind.atlas();
        let frame_offset = self.rng.range(0.0, atlas.frame_count());
        let spawn_id = self.next_spawn_id;
        self.next_spawn_id = self.next_spawn_id.wrapping_add(1);

        let particle = match emitter.kind {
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
                    emitter: Some(entity),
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
                // Keep Covert Ops smoke compact and ground-hugging like W:ET's
                // `CG_SpawnSmokeSprite` instead of compounding `scale` (up to 3.0 at max
                // `effect1_time`) across spawn radius, puff diameter, and outward speed (#212).
                let spread_scale = scale.clamp(0.35, 1.60);
                let puff_scale = (0.72 + 0.22 * scale).clamp(0.60, 1.20);
                let raw_offset = self.rng.unit_sphere_volume();
                let offset = Vec3::new(
                    raw_offset.x * (COVERT_SMOKE_DEFAULT_RADIUS * 0.44 * spread_scale),
                    raw_offset.y.abs() * (COVERT_SMOKE_DEFAULT_RADIUS * 0.16 * spread_scale) - 8.0,
                    raw_offset.z * (COVERT_SMOKE_DEFAULT_RADIUS * 0.44 * spread_scale),
                );
                let horiz = Vec3::new(offset.x, 0.0, offset.z);
                let vel_dir = horiz.normalize_or_zero();
                let vel_dir = if vel_dir.length_squared() > 1e-6 {
                    vel_dir
                } else {
                    let s = self.rng.unit_sphere_surface();
                    Vec3::new(s.x, 0.0, s.z).normalize_or(Vec3::X)
                };
                let speed = self.rng.range(10.0, 22.0) * spread_scale.sqrt();
                let vel = Vec3::new(
                    vel_dir.x * speed,
                    self.rng.range(2.0, 8.0),
                    vel_dir.z * speed,
                );
                SmokeParticle {
                    spawn_id,
                    atlas,
                    kind: emitter.kind,
                    emitter: Some(entity),
                    pos: origin + offset,
                    vel,
                    accel: Vec3::new(0.0, 2.5, 0.0),
                    drag: 2.2,
                    drag_first: false,
                    age: 0.0,
                    lifetime: self.rng.range(1.9, 2.9),
                    start_size: particle_size * 0.45 * puff_scale,
                    end_size: particle_size * 1.05 * puff_scale,
                    scale: puff_scale,
                    roll_phase: self.rng.range(0.0, std::f32::consts::TAU),
                    spin_rate: self.rng.range(-0.22, 0.22),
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
                    emitter: Some(entity),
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
            SortedSmokeEmitterKind::Smoker => {
                let offset = self.rng.unit_sphere_volume() * 0.5;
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
                    emitter: Some(entity),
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
                    emitter: Some(entity),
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
                    emitter: Some(entity),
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
                    emitter: Some(entity),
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
                    emitter: Some(entity),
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
        self.push_particle(particle);
    }

    /// Spawns one pre-choreographed staged particle (fireball lobe, dirt spear, dust skirt, smoke)
    /// from a [`SortedSmokeEmitterKind::StagedBurst`] emitter.
    pub(super) fn spawn_staged(
        &mut self,
        entity: Entity,
        light_rgb: Vec3,
        spec: StagedParticleSpec,
    ) {
        let spawn_id = self.next_spawn_id;
        self.next_spawn_id = self.next_spawn_id.wrapping_add(1);
        self.push_particle(SmokeParticle {
            spawn_id,
            atlas: spec.atlas,
            kind: SortedSmokeEmitterKind::StagedBurst,
            emitter: Some(entity),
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

/// `Update` (after `entity_fx`, `handle_spawn_vfx_events`, `tick_smoke_plumes`, and
/// `update_particle_lighting_system`): integrates alive smoke particles, spawns new puffs from
/// active [`SortedSmokeEmitter`]s, and syncs live per-emitter lighting in O(E) per frame.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn simulate_sorted_smoke_system(
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
    (loaded_map, session): (Option<Res<LoadedMapAssets>>, Option<Res<ClientGameSession>>),
    mut pool: ResMut<SortedSmokePool>,
    mut emitters: Query<(
        Entity,
        &mut SortedSmokeEmitter,
        Option<&GlobalTransform>,
        Option<&Transform>,
        Option<&InheritedVisibility>,
    )>,
    mut last_clock_epoch: Local<u64>,
    mut seeded_for_clock: Local<Option<u64>>,
) {
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let epoch_reset = PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if pool.reset.poll(loaded_map.as_deref(), connected) || epoch_reset {
        pool.clear();
        if epoch_reset {
            *seeded_for_clock = None;
        }
    }

    if let Some(seed) = clock.as_deref().and_then(PresentationClock::effective_seed)
        && *seeded_for_clock != Some(seed)
    {
        *seeded_for_clock = Some(seed);
        pool.rng.reseed(seed ^ 0x534D_4F4B_455F_5631);
        pool.next_spawn_id = 0;
    }

    let dt = crate::vfx::clamp_visual_dt(PresentationClock::resolve_delta_secs(
        clock.as_deref(),
        &time,
    ));

    // 1. Refresh per-emitter lighting once per frame in O(E) so the particle loop performs zero
    //    ECS `emitters.get(...)` lookups.
    let pool = &mut *pool;
    pool.changed_emitter_lights.clear();
    if !pool.particles.is_empty() {
        let mut emitter_count = 0usize;
        for (entity, em, _, _, _) in &emitters {
            emitter_count += 1;
            let changed = pool
                .emitter_light_cache
                .get(&entity)
                .is_none_or(|&prev| prev != em.light_rgb);
            if changed {
                pool.emitter_light_cache.insert(entity, em.light_rgb);
                pool.changed_emitter_lights.insert(entity, em.light_rgb);
            }
        }
        if pool.emitter_light_cache.len() > emitter_count.saturating_mul(2) + 16 {
            pool.emitter_light_cache
                .retain(|entity, _| emitters.contains(*entity));
        }
    }

    // 2. Advance existing particles, apply any changed emitter lighting, and reap expired puffs.
    let has_light_updates = !pool.changed_emitter_lights.is_empty();
    if dt > 0.0 {
        let mut i = 0;
        while i < pool.particles.len() {
            if pool.particles[i].age + dt >= pool.particles[i].lifetime {
                pool.swap_remove_particle(i);
                continue;
            }
            let p = &mut pool.particles[i];
            if p.age < 0.0 {
                let next_age = p.age + dt;
                if next_age <= 0.0 {
                    p.age = next_age;
                    if has_light_updates
                        && let Some(emitter_ent) = p.emitter
                        && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
                    {
                        p.light_rgb = rgb;
                    }
                    i += 1;
                    continue;
                }
                let active_dt = next_age;
                p.age = active_dt;
                if p.drag_first {
                    if p.drag > 0.0 {
                        p.vel *= (1.0 - p.drag * active_dt).max(0.0);
                    }
                    p.vel += p.accel * active_dt;
                } else {
                    p.vel += p.accel * active_dt;
                    if p.drag > 0.0 {
                        p.vel *= (1.0 - p.drag * active_dt).max(0.0);
                    }
                }
                p.pos += p.vel * active_dt;
            } else {
                p.age += dt;
                if p.drag_first {
                    if p.drag > 0.0 {
                        p.vel *= (1.0 - p.drag * dt).max(0.0);
                    }
                    p.vel += p.accel * dt;
                } else {
                    p.vel += p.accel * dt;
                    if p.drag > 0.0 {
                        p.vel *= (1.0 - p.drag * dt).max(0.0);
                    }
                }
                p.pos += p.vel * dt;
            }
            if has_light_updates
                && let Some(emitter_ent) = p.emitter
                && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
            {
                p.light_rgb = rgb;
            }
            i += 1;
        }
    } else if has_light_updates {
        for p in &mut pool.particles {
            if let Some(emitter_ent) = p.emitter
                && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
            {
                p.light_rgb = rgb;
            }
        }
    }

    // 3. Spawn new particles from active emitters in deterministic order when seeded.
    let mut spawn_list: Vec<(Entity, GlobalTransform, u32)> = Vec::new();
    let mut staged_spawns: Vec<(Entity, GlobalTransform, Vec3, Vec<StagedParticleSpec>)> =
        Vec::new();
    for (entity, mut em, gtf, tf, inh_vis) in &mut emitters {
        let hidden = inh_vis.is_some_and(|v| !v.get());
        if hidden && !em.simulate_when_culled {
            continue;
        }
        let world_gtf = gtf
            .copied()
            .or_else(|| tf.map(|t| GlobalTransform::from(*t)))
            .unwrap_or(GlobalTransform::IDENTITY);

        if !em.staged.is_empty() {
            let payload = std::mem::take(&mut em.staged);
            staged_spawns.push((entity, world_gtf, em.light_rgb, payload));
            continue;
        }

        let mut count = 0u32;
        if em.burst_remaining > 0 {
            count = count.saturating_add(em.burst_remaining.min(MAX_SORTED_SMOKE_PARTICLES as u32));
            em.burst_remaining = 0;
        }
        if em.active && em.rate > 0.0 && dt > 0.0 {
            let interval = 1.0 / em.rate;
            count = count.saturating_add(crate::vfx::advance_spawn_accumulator(
                &mut em.accum,
                dt,
                interval,
                MAX_EMIT_PER_FRAME,
            ));
        }
        if count > 0 {
            spawn_list.push((entity, world_gtf, count));
        }
    }

    if clock
        .as_deref()
        .and_then(PresentationClock::effective_seed)
        .is_some()
    {
        let quantize_pos = |gtf: &GlobalTransform| {
            let p = gtf.translation();
            let q = |v: f32| {
                if v.is_finite() {
                    (v * 4.0).round() as i32
                } else {
                    0
                }
            };
            (q(p.x), q(p.y), q(p.z))
        };
        if spawn_list.len() > 1 {
            spawn_list.sort_by_key(|(_, gtf, _)| quantize_pos(gtf));
        }
        if staged_spawns.len() > 1 {
            staged_spawns.sort_by_key(|(_, gtf, _, _)| quantize_pos(gtf));
        }
    }

    for (entity, _world_gtf, light_rgb, specs) in staged_spawns {
        pool.emitter_light_cache.insert(entity, light_rgb);
        for spec in specs {
            pool.spawn_staged(entity, light_rgb, spec);
        }
    }

    for (entity, world_gtf, count) in spawn_list {
        if let Ok((_, em, _, _, _)) = emitters.get(entity) {
            let em_snapshot = em.clone();
            pool.emitter_light_cache
                .insert(entity, em_snapshot.light_rgb);
            for _ in 0..count {
                pool.spawn_from_emitter(entity, &em_snapshot, &world_gtf);
            }
        }
    }
}
