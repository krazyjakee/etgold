//! Bounded O(1)-eviction smoke particle pool, deterministic PRNG, and simulation system.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_physics::{CONTENTS_SOLID, ClipMap};

use super::presets::{
    SmokeParticle, SortedSmokeEmitter, SortedSmokeEmitterKind, StagedParticleSpec,
};
use super::spawn::SmokeRng;
use crate::bridge::ClientGameSession;
use crate::render::PresentationClock;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::vfx::VfxResetWatch;
use crate::vfx::smoke::{
    COVERT_SMOKE_DEFAULT_RADIUS, SMOKEBOMB_MAX_TRAVEL_RADIUS, SMOKEBOMB_OCCLUSION_TO_TRAVEL_RATIO,
    SMOKEBOMB_SMOKE_VELOCITY,
};

/// Hard global cap on concurrent depth-sorted smoke/blast particles so untrusted server entity
/// spam can never cause unbounded memory growth or OOM (`6144 * 4 = 24576 <= u16::MAX`).
pub const MAX_SORTED_SMOKE_PARTICLES: usize = 6144;

/// Maximum particles a single continuous emitter can emit in one frame (guards dt spikes).
const MAX_EMIT_PER_FRAME: u32 = 32;

/// Fixed cadence (seconds, ~30 Hz) for `PyroSmoke` wall-collision probes on high-FPS frames.
const PYRO_TRACE_INTERVAL_SEC: f32 = 1.0 / 30.0;

/// Squared travel distance (Quake units²) that triggers an immediate `PyroSmoke` collision probe.
const PYRO_TRACE_DIST_SQ: f32 = 6.0 * 6.0;

/// Trace both the initial jitter/streak and subsequent wind drift. Keep the tangential
/// velocity so smoke can continue rising along a wall and spread above its top.
pub(super) fn move_marker(
    clip: &ClipMap,
    from: Vec3,
    to: Vec3,
    velocity: &mut Vec3,
) -> Option<Vec3> {
    if !from.is_finite() || !to.is_finite() {
        return None;
    }
    let hit = clip.box_trace(
        bevy_to_et_pos(from),
        bevy_to_et_pos(to),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        CONTENTS_SOLID,
    );
    if hit.start_solid || hit.all_solid {
        return None;
    }
    if hit.fraction >= 1.0 {
        return Some(to);
    }
    let normal = et_to_bevy_pos(hit.plane_normal);
    *velocity -= normal * velocity.dot(normal).min(0.0);
    Some(et_to_bevy_pos(hit.end_pos))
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

/// Cached per-puff `marker_clip_planes` result for [`SortedSmokeEmitterKind::PyroSmoke`]
/// billboards, kept in 1-to-1 lockstep with `SortedSmokePool::particles` so stationary,
/// open-air, or minimally moved puffs skip `ClipMap::box_trace` calls per frame.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PyroClipCache {
    pub(super) valid: bool,
    pub(super) pos: Vec3,
    pub(super) right: Vec3,
    pub(super) up: Vec3,
    pub(super) clip_planes: [u32; 4],
    /// Padded wall-clearance radius around `pos` when broad-phase is clear (`0.0` near walls).
    pub(super) clear_radius: f32,
    /// Elapsed timestamp (seconds) of the last clip-plane trace evaluation.
    pub(super) last_eval_secs: f64,
}

/// Per-particle simulation collision cache kept in 1-to-1 lockstep with
/// `SortedSmokePool::particles` (`CovertSmoke` precomputed straight-line wall hit and
/// `PyroSmoke` throttled probe accumulator).
#[derive(Debug, Clone, Copy)]
pub(super) struct SmokeSimCache {
    /// Precomputed `CovertSmoke` wall-hit age (`f32::INFINITY` when path is unobstructed).
    pub(super) wall_hit_age: f32,
    /// Precomputed `CovertSmoke` stop position at `wall_hit_age`.
    pub(super) wall_stop_pos: Vec3,
    /// Last `PyroSmoke` position traced against `ClipMap::box_trace`.
    pub(super) pyro_last_traced_pos: Vec3,
    /// Accumulated dt since the last `PyroSmoke` collision probe.
    pub(super) pyro_trace_accum_sec: f32,
    /// Whether `pyro_last_traced_pos` has been initialized.
    pub(super) pyro_trace_initialized: bool,
}

impl Default for SmokeSimCache {
    fn default() -> Self {
        Self {
            wall_hit_age: f32::INFINITY,
            wall_stop_pos: Vec3::ZERO,
            pyro_last_traced_pos: Vec3::ZERO,
            pyro_trace_accum_sec: 0.0,
            pyro_trace_initialized: false,
        }
    }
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
    /// Per-puff cached billboard wall-clip planes parallel to `particles` (`PyroSmoke`).
    pub(super) clip_caches: Vec<PyroClipCache>,
    /// Per-puff collision simulation cache parallel to `particles` (`CovertSmoke` / `PyroSmoke`).
    pub(super) sim_caches: Vec<SmokeSimCache>,
    /// Oldest-to-newest O(1) FIFO of decorative (`!is_tactical()`) particle indices.
    deco_fifo: ParticleFifo,
    /// Oldest-to-newest O(1) FIFO of tactical (`CovertSmoke`) particle indices.
    tactical_fifo: ParticleFifo,
    pub(super) rng: SmokeRng,
    pub(super) next_spawn_id: u64,
    reset: VfxResetWatch,
    last_clock_epoch: u64,
    seeded_for_clock: Option<u64>,
    /// Scratch sort indices per atlas bucket (reused every frame to avoid allocations).
    pub(super) sort_scratch: [Vec<(f32, u64, usize)>; 4],
    /// Scratch GPU particle buffer (`1` header `vec4<f32>` + `4` `vec4<f32>` per active puff).
    pub(super) gpu_particles: Vec<[f32; 4]>,
    /// Last observed per-emitter `light_rgb` so steady frames skip per-particle light sync.
    emitter_light_cache: HashMap<Entity, Vec3>,
    /// Emitters whose `light_rgb` changed this frame (reused scratch map).
    pub(super) changed_emitter_lights: HashMap<Entity, Vec3>,
    /// Live W:ET sprite travel radius (`effect1Time * 0.5`, max `320 u`) per active `CovertSmoke`
    /// emitter so puffs expire dynamically at `dist > travel_radius` (`CG_AddSmokeSprites`).
    covert_travel_radii: HashMap<Entity, f32>,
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
        self.clip_caches.clear();
        self.sim_caches.clear();
        self.deco_fifo = ParticleFifo::EMPTY;
        self.tactical_fifo = ParticleFifo::EMPTY;
        self.emitter_light_cache.clear();
        self.changed_emitter_lights.clear();
        self.covert_travel_radii.clear();
    }

    /// Immutable check for whether [`Self::sync_reset_and_seed`] needs to mutate the pool.
    #[must_use]
    pub(crate) fn needs_reset_or_seed(
        &self,
        loaded_map: Option<&LoadedMapAssets>,
        connected: bool,
        clock: Option<&PresentationClock>,
    ) -> bool {
        let epoch_changed = clock.is_some_and(|c| c.epoch() != self.last_clock_epoch);
        let seed_changed = clock
            .and_then(PresentationClock::effective_seed)
            .is_some_and(|s| self.seeded_for_clock != Some(s));
        self.reset.state_changed(loaded_map, connected) || epoch_changed || seed_changed
    }

    /// Idempotently synchronizes map/disconnect/epoch resets and deterministic PRNG seeding
    /// across both burst emitters (`handle_spawn_vfx_events`) and `simulate_sorted_smoke_system`.
    pub(crate) fn sync_reset_and_seed(
        &mut self,
        loaded_map: Option<&LoadedMapAssets>,
        connected: bool,
        clock: Option<&PresentationClock>,
    ) {
        let epoch_reset = PresentationClock::take_epoch_reset(clock, &mut self.last_clock_epoch);
        if self.reset.state_changed(loaded_map, connected) || epoch_reset {
            let should_clear = self.reset.poll(loaded_map, connected) || epoch_reset;
            if should_clear {
                self.clear();
                if epoch_reset {
                    self.seeded_for_clock = None;
                }
            }
        }
        if let Some(seed) = clock.and_then(PresentationClock::effective_seed)
            && self.seeded_for_clock != Some(seed)
        {
            self.seeded_for_clock = Some(seed);
            self.rng.reseed(seed ^ 0x534D_4F4B_455F_5631);
            self.next_spawn_id = 0;
        }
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
        self.clip_caches.swap_remove(idx);
        self.sim_caches.swap_remove(idx);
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
    pub(crate) fn push_particle(&mut self, particle: SmokeParticle) {
        self.push_particle_with_sim(particle, SmokeSimCache::default());
    }

    /// [`Self::push_particle`] paired with precomputed collision cache `sim`.
    pub(super) fn push_particle_with_sim(&mut self, particle: SmokeParticle, sim: SmokeSimCache) {
        let tactical = particle.kind.is_tactical();
        if self.particles.len() < MAX_SORTED_SMOKE_PARTICLES {
            let idx = self.particles.len();
            self.particles.push(particle);
            self.links.push(ParticleLink::EMPTY);
            self.clip_caches.push(PyroClipCache::default());
            self.sim_caches.push(sim);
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
                self.clip_caches[idx] = PyroClipCache::default();
                self.sim_caches[idx] = sim;
                self.fifo_push_back(true, idx);
            }
        } else if let Some(idx) = self.fifo_pop_front(false) {
            self.particles[idx] = particle;
            self.clip_caches[idx] = PyroClipCache::default();
            self.sim_caches[idx] = sim;
            self.fifo_push_back(false, idx);
        }
    }
}

/// `Update` (after `entity_fx`, `handle_spawn_vfx_events`, `tick_smoke_plumes`, and
/// `update_particle_lighting_system`): integrates alive smoke particles, spawns new puffs from
/// active [`SortedSmokeEmitter`]s, and syncs live per-emitter lighting in O(E) per frame.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn simulate_sorted_smoke_system(
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
    (loaded_map, session, collision): (
        Option<Res<LoadedMapAssets>>,
        Option<Res<ClientGameSession>>,
        Option<Res<MapCollision>>,
    ),
    mut pool: ResMut<SortedSmokePool>,
    mut emitters: Query<(
        Entity,
        &mut SortedSmokeEmitter,
        Option<&GlobalTransform>,
        Option<&Transform>,
        Option<&InheritedVisibility>,
    )>,
    (mut spawn_list, mut staged_spawns): (
        Local<Vec<(Entity, GlobalTransform, u32)>>,
        Local<Vec<(Entity, GlobalTransform, Vec3, Vec<StagedParticleSpec>)>>,
    ),
) {
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    if pool.needs_reset_or_seed(loaded_map.as_deref(), connected, clock.as_deref()) {
        pool.sync_reset_and_seed(loaded_map.as_deref(), connected, clock.as_deref());
    }

    if pool.particles.is_empty() && emitters.is_empty() {
        return;
    }

    let dt = crate::vfx::clamp_visual_dt(PresentationClock::resolve_delta_secs(
        clock.as_deref(),
        &time,
    ));

    // Collect pending spawns from active emitters into reused scratch buffers first so idle
    // frames with no live particles and no spawns return BEFORE mut-dereferencing `ResMut<SortedSmokePool>`.
    spawn_list.clear();
    staged_spawns.clear();
    for (entity, mut em, gtf, tf, inh_vis) in &mut emitters {
        let hidden = inh_vis.is_some_and(|v| !v.get());
        if hidden && !em.simulate_when_culled {
            continue;
        }
        let has_staged = !em.staged.is_empty();
        let has_burst = em.burst_remaining > 0;
        let can_emit = em.active && em.rate > 0.0 && dt > 0.0;
        if !has_staged && !has_burst && !can_emit {
            continue;
        }
        let world_gtf = gtf
            .copied()
            .or_else(|| tf.map(|t| GlobalTransform::from(*t)))
            .unwrap_or(GlobalTransform::IDENTITY);

        if has_staged {
            let payload = std::mem::take(&mut em.staged);
            staged_spawns.push((entity, world_gtf, em.light_rgb, payload));
            continue;
        }

        let mut count = 0u32;
        if has_burst {
            count = count.saturating_add(em.burst_remaining.min(MAX_SORTED_SMOKE_PARTICLES as u32));
            em.burst_remaining = 0;
        }
        if can_emit {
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

    if pool.particles.is_empty() && spawn_list.is_empty() && staged_spawns.is_empty() {
        return;
    }

    // 1. Refresh per-emitter lighting and live `CovertSmoke` travel radii once per frame in O(E)
    //    so the particle loop performs zero ECS `emitters.get(...)` lookups.
    let pool = &mut *pool;
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    pool.changed_emitter_lights.clear();
    pool.covert_travel_radii.clear();
    if !pool.particles.is_empty() {
        let mut emitter_count = 0usize;
        for (entity, em, gtf, tf, _) in &emitters {
            emitter_count += 1;
            let changed = pool
                .emitter_light_cache
                .get(&entity)
                .is_none_or(|&prev| prev != em.light_rgb);
            if changed {
                pool.emitter_light_cache.insert(entity, em.light_rgb);
                pool.changed_emitter_lights.insert(entity, em.light_rgb);
            }
            if matches!(em.kind, SortedSmokeEmitterKind::CovertSmoke { .. }) && em.active {
                let scale_x = gtf
                    .map(|g| g.to_scale_rotation_translation().0.x)
                    .or_else(|| tf.map(|t| t.scale.x))
                    .unwrap_or(1.0)
                    .abs()
                    .clamp(0.05, 4.0);
                let travel_radius = (scale_x * COVERT_SMOKE_DEFAULT_RADIUS
                    / SMOKEBOMB_OCCLUSION_TO_TRAVEL_RATIO)
                    .clamp(8.0, SMOKEBOMB_MAX_TRAVEL_RADIUS);
                pool.covert_travel_radii.insert(entity, travel_radius);
            }
        }
        if pool.emitter_light_cache.len() > emitter_count.saturating_mul(2) + 16 {
            pool.emitter_light_cache
                .retain(|entity, _| emitters.contains(*entity));
        }
    }

    // 2. Advance existing particles, apply any changed emitter lighting, and reap expired puffs.
    let has_light_updates = !pool.changed_emitter_lights.is_empty();
    if dt > 0.0 && !pool.particles.is_empty() {
        let mut i = 0;
        while i < pool.particles.len() {
            let is_covert = matches!(
                pool.particles[i].kind,
                SortedSmokeEmitterKind::CovertSmoke { .. }
            );
            // Sync live `CovertSmoke` expiry distance with `effect1Time * 0.5`
            // (`CG_AddSmokeSprites`: unlinked / fading canisters fall back to `320 u`).
            if is_covert && let Some(emitter_ent) = pool.particles[i].emitter {
                let travel_radius = pool
                    .covert_travel_radii
                    .get(&emitter_ent)
                    .copied()
                    .unwrap_or(SMOKEBOMB_MAX_TRAVEL_RADIUS);
                pool.particles[i].lifetime = (travel_radius / SMOKEBOMB_SMOKE_VELOCITY).max(0.1);
            }
            if pool.particles[i].age + dt >= pool.particles[i].lifetime {
                pool.swap_remove_particle(i);
                continue;
            }
            let mut killed_by_solid = false;
            {
                let p = &mut pool.particles[i];
                let sim = &mut pool.sim_caches[i];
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
                    if is_covert {
                        if p.vel.length_squared() > 0.0 {
                            if p.age >= sim.wall_hit_age {
                                p.pos = sim.wall_stop_pos;
                                p.vel = Vec3::ZERO;
                            } else {
                                p.pos += p.vel * dt;
                            }
                        }
                    } else {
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
                        let next_pos = p.pos + p.vel * dt;
                        if matches!(p.kind, SortedSmokeEmitterKind::PyroSmoke)
                            && let Some(clip) = clip
                        {
                            if !sim.pyro_trace_initialized {
                                sim.pyro_last_traced_pos = p.pos;
                                sim.pyro_trace_accum_sec = 0.0;
                                sim.pyro_trace_initialized = true;
                            }
                            sim.pyro_trace_accum_sec += dt;
                            if sim.pyro_trace_accum_sec >= PYRO_TRACE_INTERVAL_SEC
                                || next_pos.distance_squared(sim.pyro_last_traced_pos)
                                    >= PYRO_TRACE_DIST_SQ
                            {
                                match move_marker(
                                    clip,
                                    sim.pyro_last_traced_pos,
                                    next_pos,
                                    &mut p.vel,
                                ) {
                                    Some(pos) => {
                                        p.pos = pos;
                                        sim.pyro_last_traced_pos = pos;
                                        sim.pyro_trace_accum_sec = 0.0;
                                    }
                                    None => killed_by_solid = true,
                                }
                            } else {
                                p.pos = next_pos;
                            }
                        } else {
                            p.pos = next_pos;
                        }
                    }
                }
                if !killed_by_solid
                    && has_light_updates
                    && let Some(emitter_ent) = p.emitter
                    && let Some(&rgb) = pool.changed_emitter_lights.get(&emitter_ent)
                {
                    p.light_rgb = rgb;
                }
            }
            if killed_by_solid {
                pool.swap_remove_particle(i);
                continue;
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

    // 3. Emit newly spawned particles in deterministic order when seeded.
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

    for (entity, _world_gtf, light_rgb, specs) in staged_spawns.drain(..) {
        pool.emitter_light_cache.insert(entity, light_rgb);
        for spec in specs {
            pool.spawn_staged(entity, light_rgb, spec);
        }
    }

    for (entity, world_gtf, count) in spawn_list.drain(..) {
        if let Ok((_, em, _, _, _)) = emitters.get(entity) {
            pool.emitter_light_cache.insert(entity, em.light_rgb);
            for _ in 0..count {
                pool.spawn_from_emitter(entity, em, &world_gtf, clip);
            }
        }
    }
}
