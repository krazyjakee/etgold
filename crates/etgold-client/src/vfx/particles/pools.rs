//! Fixed-capacity entity rings and in-place reusable pools for combat bursts, tracers, and brass.

use std::collections::{HashMap, VecDeque};

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::{
    BrassModel, EphemeralVfx, ExpCombatDebris, MAX_EXP_COMBAT_DEBRIS, MAX_TINTED_BURSTS,
    PooledShellCasing, PooledTracer, ShellCasingPhysics, TracerBeam, TracerFlight,
    VfxEffectPresets, WorldBounce,
};
use crate::vfx::VfxResetWatch;
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::smoke::MAX_ACTIVE_SMOKE_PLUMES;
use crate::vfx::soft_particles::SoftDepthParticle;
use crate::vfx::sprites::VfxSpriteTextures;

/// Marker component for pooled one-shot `bevy_hanabi` burst emitter entities reused across
/// combat events via [`EffectSpawner::reset`] to avoid GPU slab reallocation churn.
///
/// Tracks `expires_at_secs` so idle burst emitters are hidden by [`tick_ephemeral_vfx`] once
/// their particles expire and restored on [`emit_pooled_burst`] reuse.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct PooledBurstEffect {
    pub expires_at_secs: f64,
}

/// Keeps a local first-person muzzle flash burst (`SimulationSpace::Local`) anchored to the
/// live viewmodel `tag_flash` across its short lifetime so strafing does not leave it behind.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct LocalMuzzleFollow {
    pub active: bool,
    pub remaining_sec: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BurstArchetype {
    ExplosionFireball,
    ExplosionEmbers,
    MuzzleFlash,
    ImpactSparks,
    ToolSparks,
    BloodPuff,
    BloodDroplets,
    GibBurst,
    FlamethrowerJet,
    ImpactDust,
    ImpactDirt,
    ImpactWood,
    ImpactSnow,
    ImpactGlass,
    Shockwave,
    BlastSmoke,
    BlastDirt,
    Bubbles,
}

impl BurstArchetype {
    pub(super) const fn ring_capacity(self) -> usize {
        match self {
            Self::ExplosionFireball
            | Self::ExplosionEmbers
            | Self::MuzzleFlash
            | Self::ToolSparks => 8,
            Self::ImpactSparks | Self::ImpactDust | Self::Bubbles => 16,
            Self::BloodPuff | Self::BloodDroplets | Self::FlamethrowerJet => 12,
            Self::ImpactDirt | Self::ImpactWood | Self::ImpactSnow | Self::ImpactGlass => 12,
            Self::GibBurst | Self::Shockwave | Self::BlastSmoke | Self::BlastDirt => 6,
        }
    }

    pub(super) const fn lit_kind(self) -> Option<LitParticleKind> {
        match self {
            Self::BlastSmoke => Some(LitParticleKind::ExplosionSmoke),
            Self::BlastDirt
            | Self::Shockwave
            | Self::ImpactDust
            | Self::ImpactDirt
            | Self::ImpactWood
            | Self::ImpactSnow
            | Self::BloodPuff
            | Self::BloodDroplets
            | Self::GibBurst => Some(LitParticleKind::DustOrDebris),
            Self::ExplosionFireball
            | Self::ExplosionEmbers
            | Self::MuzzleFlash
            | Self::ImpactSparks
            | Self::ToolSparks
            | Self::FlamethrowerJet
            | Self::ImpactGlass
            | Self::Bubbles => None,
        }
    }

    pub(super) const fn sprite(self, sprites: &VfxSpriteTextures) -> Option<&Handle<Image>> {
        match self {
            Self::ExplosionFireball => Some(&sprites.explosion_fire),
            Self::ExplosionEmbers | Self::ImpactSparks | Self::ToolSparks => Some(&sprites.spark),
            Self::BloodPuff | Self::GibBurst => Some(&sprites.blood_cloud),
            Self::BloodDroplets => Some(&sprites.blood_splat),
            Self::ImpactDust | Self::ImpactSnow | Self::Shockwave | Self::BlastSmoke => {
                Some(&sprites.smoke_puff)
            }
            Self::ImpactDirt | Self::BlastDirt => Some(&sprites.ground_splash),
            Self::MuzzleFlash
            | Self::FlamethrowerJet
            | Self::ImpactWood
            | Self::ImpactGlass
            | Self::Bubbles => None,
        }
    }

    /// Maximum particle lifetime (with a small margin) before the pooled burst emitter becomes
    /// idle and can be hidden.
    pub(super) const fn max_lifetime_secs(self) -> f32 {
        match self {
            Self::ExplosionFireball => 1.1,
            Self::ExplosionEmbers => 1.5,
            Self::MuzzleFlash => 0.15,
            Self::ImpactSparks => 0.55,
            Self::ToolSparks => 0.4,
            Self::BloodPuff | Self::BloodDroplets => 0.65,
            Self::GibBurst => 0.95,
            Self::FlamethrowerJet => 0.8,
            Self::ImpactDust => 1.2,
            Self::ImpactDirt => 1.1,
            Self::ImpactWood => 0.9,
            Self::ImpactSnow => 1.3,
            Self::ImpactGlass => 1.0,
            Self::Shockwave => 0.6,
            Self::BlastSmoke => 4.8,
            Self::BlastDirt => 1.85,
            Self::Bubbles => 1.65,
        }
    }
}

struct BurstRing {
    entities: Vec<Entity>,
    cursor: usize,
    capacity: usize,
}

impl BurstRing {
    fn new(capacity: usize) -> Self {
        Self {
            entities: Vec::with_capacity(capacity),
            cursor: 0,
            capacity: capacity.max(1),
        }
    }
}

/// Fixed-cap per-archetype ring pool of reusable `bevy_hanabi` [`ParticleEffect`] entities.
#[derive(Default)]
pub struct BurstEffectPool {
    rings: HashMap<BurstArchetype, BurstRing>,
}

impl BurstEffectPool {
    /// Total pooled emitter entities across every archetype ring.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rings.values().map(|r| r.entities.len()).sum()
    }

    /// Returns `true` when no pooled emitter has been spawned yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Empties every ring (map change / disconnect), returning the emitters to despawn so their
    /// GPU particle slabs are released instead of lingering into the next level.
    pub fn drain_entities(&mut self) -> Vec<Entity> {
        self.rings
            .drain()
            .flat_map(|(_, ring)| ring.entities)
            .collect()
    }
}

/// Concurrent ejected brass cap (`cg_brassTime` local entities; ET:Legacy shares one
/// `MAX_LOCAL_ENTITIES = 768` pool and frees the oldest when full).
pub const MAX_SHELL_CASINGS: usize = 128;

/// Concurrent ballistic gib chunk cap (`CG_AllocLocalEntity` shares `MAX_LOCAL_ENTITIES` =
/// 512–768 in W:ET / ET:Legacy; 128 chunks holds ~14 simultaneous gibbed players across
/// 15–25 s lifetimes).
pub const MAX_GIB_CHUNKS: usize = 128;

/// Concurrent tracer streak cap.
pub const MAX_TRACERS: usize = 64;

/// Fixed-capacity FIFO of live transient VFX entities. Pushing past capacity evicts the oldest
/// entry, mirroring `CG_AllocLocalEntity` freeing the oldest active local entity.
#[derive(Debug, Clone)]
pub struct VfxEntityRing {
    entities: VecDeque<Entity>,
    capacity: usize,
}

impl VfxEntityRing {
    /// Creates an empty ring holding at most `capacity` (minimum 1) live entities.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            entities: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Configured maximum number of live entities.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of tracked entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Returns `true` when no entity is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Forgets entities that already despawned on their own (expired lifetimes).
    pub fn retain_alive(&mut self, mut alive: impl FnMut(Entity) -> bool) {
        self.entities.retain(|&e| alive(e));
    }

    /// Tracks `entity` as the newest entry, returning the evicted oldest entry once full.
    pub fn push(&mut self, entity: Entity) -> Option<Entity> {
        let evicted = if self.entities.len() >= self.capacity {
            self.entities.pop_front()
        } else {
            None
        };
        self.entities.push_back(entity);
        evicted
    }

    /// Removes and returns every tracked entity.
    pub fn drain(&mut self) -> Vec<Entity> {
        self.entities.drain(..).collect()
    }
}

/// Fixed-cap rings for unpooled transient combat VFX entity kinds (gibs, smoke plumes, tinted
/// bursts). Tracers and shell casings use dedicated in-place pools ([`TracerPool`],
/// [`ShellCasingPool`]).
#[derive(Debug, Clone)]
pub struct TransientVfxRings {
    pub gib_chunks: VfxEntityRing,
    pub smoke_plumes: VfxEntityRing,
    pub tinted: VfxEntityRing,
}

impl Default for TransientVfxRings {
    fn default() -> Self {
        Self {
            gib_chunks: VfxEntityRing::new(MAX_GIB_CHUNKS),
            smoke_plumes: VfxEntityRing::new(MAX_ACTIVE_SMOKE_PLUMES),
            tinted: VfxEntityRing::new(MAX_TINTED_BURSTS),
        }
    }
}

impl TransientVfxRings {
    pub(super) fn retain_alive(&mut self, mut alive: impl FnMut(Entity) -> bool) {
        self.gib_chunks.retain_alive(&mut alive);
        self.smoke_plumes.retain_alive(&mut alive);
        self.tinted.retain_alive(&mut alive);
    }

    pub(super) fn drain_all(&mut self) -> Vec<Entity> {
        let mut all = self.gib_chunks.drain();
        all.extend(self.smoke_plumes.drain());
        all.extend(self.tinted.drain());
        all
    }
}

/// Fixed-cap ring pool of reusable [`TracerBeam`] entities.
#[derive(Debug)]
pub(super) struct TracerPool {
    entities: Vec<Entity>,
    cursor: usize,
    capacity: usize,
}

impl Default for TracerPool {
    fn default() -> Self {
        Self {
            entities: Vec::with_capacity(MAX_TRACERS),
            cursor: 0,
            capacity: MAX_TRACERS,
        }
    }
}

impl TracerPool {
    pub(super) fn drain_entities(&mut self) -> Vec<Entity> {
        self.cursor = 0;
        std::mem::take(&mut self.entities)
    }
}

/// Archetype identity for a pooled shell casing entity (matching slots reuse components in place
/// with zero archetype transitions or mesh/child churn).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ShellArchetypeKey {
    model: BrassModel,
    combat_debris: bool,
    vfs_id: usize,
}

#[derive(Debug, Clone, Copy)]
struct ShellPoolEntry {
    entity: Entity,
    key: ShellArchetypeKey,
}

/// Fixed-cap FIFO pool of reusable shell casing entities capped at [`MAX_SHELL_CASINGS`].
#[derive(Debug, Default)]
pub(super) struct ShellCasingPool {
    /// Ordered oldest-to-newest by most recent activation.
    entries: VecDeque<ShellPoolEntry>,
}

impl ShellCasingPool {
    pub(super) fn drain_entities(&mut self) -> Vec<Entity> {
        self.entries.drain(..).map(|e| e.entity).collect()
    }
}

/// Per-system pooling state of [`handle_spawn_vfx_events`].
#[derive(Default)]
pub struct VfxSpawnState {
    pub(super) bursts: BurstEffectPool,
    pub(super) tracers: TracerPool,
    pub(super) shells: ShellCasingPool,
    pub(super) rings: TransientVfxRings,
    pub(super) reset: VfxResetWatch,
    pub(super) spawned_tracers_this_run: Vec<Entity>,
    pub(super) spawned_shells_this_run: Vec<Entity>,
}

pub(super) type PooledBurstQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static ParticleEffect,
        &'static mut EffectSpawner,
        &'static mut Transform,
        &'static mut PooledBurstEffect,
        &'static mut Visibility,
        Option<&'static mut LocalMuzzleFollow>,
    ),
    (Without<TracerBeam>, Without<PooledShellCasing>),
>;

pub(super) type TracerPoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut MeshMaterial3d<StandardMaterial>,
        &'static mut TracerFlight,
        &'static mut PooledTracer,
        &'static mut Visibility,
    ),
    (
        With<TracerBeam>,
        Without<PooledBurstEffect>,
        Without<PooledShellCasing>,
    ),
>;

pub(super) type ShellPoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut Visibility,
        &'static mut ShellCasingPhysics,
        &'static mut EphemeralVfx,
        &'static mut PooledShellCasing,
        Option<&'static mut ExpCombatDebris>,
        Option<&'static mut WorldBounce>,
    ),
    (
        With<PooledShellCasing>,
        Without<PooledBurstEffect>,
        Without<TracerBeam>,
    ),
>;

/// Pushes `entity` into `ring`, despawning the evicted oldest entry when the ring is full.
pub(super) fn track_capped(commands: &mut Commands, ring: &mut VfxEntityRing, entity: Entity) {
    if let Some(oldest) = ring.push(entity) {
        commands.entity(oldest).try_despawn();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pooled_burst(
    commands: &mut Commands,
    pool: &mut BurstEffectPool,
    pooled: &mut PooledBurstQuery<'_, '_>,
    archetype: BurstArchetype,
    handle: Handle<EffectAsset>,
    sprites: &VfxSpriteTextures,
    depth_material: Option<&EffectMaterial>,
    count: f32,
    transform: Transform,
    muzzle_follow: Option<LocalMuzzleFollow>,
    now_secs: f64,
) {
    let settings = SpawnerSettings::once(count.into());
    let expires_at_secs = now_secs + f64::from(archetype.max_lifetime_secs());
    // Deferred so the pooled-reuse fast path avoids allocating `EffectMaterial::images`.
    let build_material = || match (archetype.sprite(sprites), depth_material) {
        (Some(sprite), depth) => Some(VfxSpriteTextures::material(sprite, depth)),
        (None, Some(depth)) => Some(depth.clone()),
        (None, None) => None,
    };
    let ring = pool
        .rings
        .entry(archetype)
        .or_insert_with(|| BurstRing::new(archetype.ring_capacity()));

    if ring.entities.len() < ring.capacity {
        let mut ec = commands.spawn((
            ParticleEffect::new(handle),
            EffectSpawner::new(&settings),
            transform,
            Visibility::Inherited,
            PooledBurstEffect { expires_at_secs },
        ));
        if let Some(follow) = muzzle_follow {
            ec.insert(follow);
        }
        if let Some(material) = build_material() {
            ec.insert(material);
        }
        if depth_material.is_some() {
            ec.insert(SoftDepthParticle);
        }
        if let Some(lit_kind) = archetype.lit_kind() {
            ec.insert((
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(lit_kind),
            ));
        }
        ring.entities.push(ec.id());
        return;
    }

    let slot = ring.cursor;
    ring.cursor = (ring.cursor + 1) % ring.capacity;
    let entity = ring.entities[slot];
    // Same effect asset: restart the pooled emitter in place. A different asset (the
    // `r_expSoftParticles` depth-soft / hard variant or a VFX quality change) gets a fresh
    // entity instead: swapping `ParticleEffect::handle` in place while the deferred
    // `EffectMaterial` insert / remove lands a frame apart let Hanabi dispatch the old
    // pipeline with the new material's bind group (wgpu validation error, client quits).
    if let Ok((pe, mut spawner, mut tf, mut burst, mut vis, existing_follow)) =
        pooled.get_mut(entity)
        && pe.handle == handle
    {
        if spawner.settings != settings {
            spawner.settings = settings;
        }
        spawner.active = true;
        spawner.reset();
        *tf = transform;
        burst.expires_at_secs = expires_at_secs;
        vis.set_if_neq(Visibility::Inherited);
        if let Some(follow) = muzzle_follow {
            if let Some(mut existing) = existing_follow {
                *existing = follow;
            } else {
                commands.entity(entity).insert(follow);
            }
        }
    } else {
        commands.entity(entity).try_despawn();
        let mut ec = commands.spawn((
            ParticleEffect::new(handle),
            EffectSpawner::new(&settings),
            transform,
            Visibility::Inherited,
            PooledBurstEffect { expires_at_secs },
        ));
        if let Some(follow) = muzzle_follow {
            ec.insert(follow);
        }
        if let Some(material) = build_material() {
            ec.insert(material);
        }
        if depth_material.is_some() {
            ec.insert(SoftDepthParticle);
        }
        if let Some(lit_kind) = archetype.lit_kind() {
            ec.insert((
                EffectProperties::default()
                    .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                LitParticleEmitter::new(lit_kind),
            ));
        }
        ring.entities[slot] = ec.id();
    }
}

fn spawn_tracer_entity(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    velocity: Vec3,
    flight_sec: f32,
) -> Entity {
    commands
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            NotShadowReceiver,
            TracerBeam,
            TracerFlight { velocity },
            PooledTracer {
                remaining_sec: flight_sec,
                active: true,
            },
        ))
        .id()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pooled_tracer(
    commands: &mut Commands,
    pool: &mut TracerPool,
    spawned_this_run: &mut Vec<Entity>,
    tracers: &mut TracerPoolQuery<'_, '_>,
    mesh: &Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    velocity: Vec3,
    flight_sec: f32,
) {
    // 1. Prefer an expired (hidden) slot so steady gunfire reuses a small set of entities.
    let len = pool.entities.len();
    for offset in 0..len {
        let idx = (pool.cursor + offset) % len;
        let entity = pool.entities[idx];
        if let Ok((mut tf, mut mat_handle, mut flight, mut pooled, mut vis)) =
            tracers.get_mut(entity)
            && !pooled.active
        {
            *tf = transform;
            if mat_handle.0 != mat {
                mat_handle.0 = mat;
            }
            flight.velocity = velocity;
            pooled.remaining_sec = flight_sec;
            pooled.active = true;
            vis.set_if_neq(Visibility::Inherited);
            pool.cursor = (idx + 1) % len;
            return;
        }
    }

    // 2. Grow lazily up to `pool.capacity`.
    if pool.entities.len() < pool.capacity {
        let entity =
            spawn_tracer_entity(commands, mesh.clone(), mat, transform, velocity, flight_sec);
        pool.entities.push(entity);
        spawned_this_run.push(entity);
        return;
    }

    // 3. Full and all active: reuse the oldest slot in place.
    let slot = pool.cursor;
    pool.cursor = (pool.cursor + 1) % pool.capacity;
    let entity = pool.entities[slot];
    if let Ok((mut tf, mut mat_handle, mut flight, mut pooled, mut vis)) = tracers.get_mut(entity) {
        *tf = transform;
        if mat_handle.0 != mat {
            mat_handle.0 = mat;
        }
        flight.velocity = velocity;
        pooled.remaining_sec = flight_sec;
        pooled.active = true;
        vis.set_if_neq(Visibility::Inherited);
    } else if spawned_this_run.contains(&entity) {
        commands.entity(entity).insert((
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            TracerFlight { velocity },
            PooledTracer {
                remaining_sec: flight_sec,
                active: true,
            },
        ));
    } else {
        commands.entity(entity).try_despawn();
        let fresh =
            spawn_tracer_entity(commands, mesh.clone(), mat, transform, velocity, flight_sec);
        pool.entities[slot] = fresh;
        spawned_this_run.push(fresh);
    }
}

#[allow(clippy::too_many_arguments)]
fn reset_shell_casing_in_place(
    tf: &mut Transform,
    vis: &mut Mut<'_, Visibility>,
    phys: &mut ShellCasingPhysics,
    vfx: &mut EphemeralVfx,
    pooled: &mut PooledShellCasing,
    debris: Option<Mut<'_, ExpCombatDebris>>,
    bounce: Option<Mut<'_, WorldBounce>>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
) {
    *tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
    vis.set_if_neq(Visibility::Inherited);
    phys.velocity = vel;
    phys.angular_velocity = Vec3::new(14.0, 9.0, 18.0);
    vfx.remaining_sec = lifetime;
    pooled.active = true;
    if let Some(mut d) = debris {
        d.bounces_remaining = 3;
    }
    if let Some(mut b) = bounce {
        b.bounces_remaining = 3;
        b.bounce_factor = 0.4;
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_shell_casing_entity(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    brass_parts: Option<&crate::render::weapons::ModelParts>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
    combat_debris: bool,
) -> Entity {
    let tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
    let phys = ShellCasingPhysics {
        velocity: vel,
        angular_velocity: Vec3::new(14.0, 9.0, 18.0),
    };
    let vfx = EphemeralVfx {
        remaining_sec: lifetime,
    };
    let pooled = PooledShellCasing { active: true };

    match brass_parts.map(|p| p.as_slice()) {
        Some([(mesh, crate::render::models::ModelMaterial::Standard(mat))]) => {
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
        Some([(mesh, crate::render::models::ModelMaterial::Enhanced(mat))]) => {
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
        Some(parts) if !parts.is_empty() => {
            let root = if combat_debris {
                commands
                    .spawn((
                        tf,
                        Visibility::Inherited,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        tf,
                        Visibility::Inherited,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            };
            for (mesh, material) in parts {
                material
                    .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, root)
                    .insert((NotShadowCaster, NotShadowReceiver));
            }
            root
        }
        _ => {
            let mesh = if combat_debris {
                presets.shell_casing_cylinder_mesh.clone()
            } else {
                presets.shell_casing_mesh.clone()
            };
            let mat = presets.shell_casing_material.clone();
            if combat_debris {
                commands
                    .spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(mat),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        ExpCombatDebris {
                            bounces_remaining: 3,
                        },
                    ))
                    .id()
            } else {
                commands
                    .spawn((
                        Mesh3d(mesh),
                        MeshMaterial3d(mat),
                        tf,
                        Visibility::Inherited,
                        NotShadowCaster,
                        NotShadowReceiver,
                        phys,
                        vfx,
                        pooled,
                        WorldBounce {
                            bounces_remaining: 3,
                            bounce_factor: 0.4,
                        },
                    ))
                    .id()
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pooled_shell_casing(
    commands: &mut Commands,
    pool: &mut ShellCasingPool,
    spawned_this_run: &mut Vec<Entity>,
    shells: &mut ShellPoolQuery<'_, '_>,
    presets: &VfxEffectPresets,
    brass_parts: Option<&crate::render::weapons::ModelParts>,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
    lifetime: f32,
    combat_debris: bool,
    vfs_id: usize,
    debris_count: &mut usize,
) {
    let key = ShellArchetypeKey {
        model,
        combat_debris,
        vfs_id,
    };

    // 1. Prefer an expired (hidden) casing slot with the same archetype key.
    if let Some(idx) = pool.entries.iter().position(|entry| {
        entry.key == key
            && shells
                .get(entry.entity)
                .is_ok_and(|(_, _, _, _, pooled, _, _)| !pooled.active)
    }) {
        if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS {
            return;
        }
        let entry = pool.entries.remove(idx).expect("checked index");
        if let Ok((mut tf, mut vis, mut phys, mut vfx, mut pooled, debris, bounce)) =
            shells.get_mut(entry.entity)
        {
            reset_shell_casing_in_place(
                &mut tf,
                &mut vis,
                &mut phys,
                &mut vfx,
                &mut pooled,
                debris,
                bounce,
                pos,
                vel,
                model,
                lifetime,
            );
            pool.entries.push_back(entry);
            if combat_debris {
                *debris_count += 1;
            }
            return;
        }
        commands.entity(entry.entity).try_despawn();
    }

    // 2. Grow lazily up to `MAX_SHELL_CASINGS`.
    if pool.entries.len() < MAX_SHELL_CASINGS {
        if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS {
            return;
        }
        let entity = spawn_shell_casing_entity(
            commands,
            presets,
            brass_parts,
            pos,
            vel,
            model,
            lifetime,
            combat_debris,
        );
        pool.entries.push_back(ShellPoolEntry { entity, key });
        spawned_this_run.push(entity);
        if combat_debris {
            *debris_count += 1;
        }
        return;
    }

    // 3. Full: evict/reuse the oldest casing (FIFO).
    let Some(&oldest) = pool.entries.front() else {
        return;
    };
    let oldest_is_active_debris = oldest.key.combat_debris
        && (spawned_this_run.contains(&oldest.entity)
            || shells
                .get(oldest.entity)
                .is_ok_and(|(_, _, _, _, pooled, _, _)| pooled.active));
    if combat_debris && *debris_count >= MAX_EXP_COMBAT_DEBRIS && !oldest_is_active_debris {
        return;
    }

    let oldest = pool.entries.pop_front().expect("checked non-empty");
    if oldest.key == key {
        if let Ok((mut tf, mut vis, mut phys, mut vfx, mut pooled, debris, bounce)) =
            shells.get_mut(oldest.entity)
        {
            let was_active = pooled.active;
            reset_shell_casing_in_place(
                &mut tf,
                &mut vis,
                &mut phys,
                &mut vfx,
                &mut pooled,
                debris,
                bounce,
                pos,
                vel,
                model,
                lifetime,
            );
            pool.entries.push_back(oldest);
            if combat_debris && !was_active {
                *debris_count += 1;
            }
            return;
        }
        if spawned_this_run.contains(&oldest.entity) {
            let tf = Transform::from_translation(pos).with_scale(Vec3::splat(model.size_scale()));
            let phys = ShellCasingPhysics {
                velocity: vel,
                angular_velocity: Vec3::new(14.0, 9.0, 18.0),
            };
            let vfx = EphemeralVfx {
                remaining_sec: lifetime,
            };
            if combat_debris {
                commands.entity(oldest.entity).insert((
                    tf,
                    Visibility::Inherited,
                    phys,
                    vfx,
                    PooledShellCasing { active: true },
                    ExpCombatDebris {
                        bounces_remaining: 3,
                    },
                ));
            } else {
                commands.entity(oldest.entity).insert((
                    tf,
                    Visibility::Inherited,
                    phys,
                    vfx,
                    PooledShellCasing { active: true },
                    WorldBounce {
                        bounces_remaining: 3,
                        bounce_factor: 0.4,
                    },
                ));
            }
            pool.entries.push_back(oldest);
            return;
        }
    }

    commands.entity(oldest.entity).try_despawn();
    if oldest_is_active_debris {
        *debris_count = debris_count.saturating_sub(1);
    }
    let entity = spawn_shell_casing_entity(
        commands,
        presets,
        brass_parts,
        pos,
        vel,
        model,
        lifetime,
        combat_debris,
    );
    pool.entries.push_back(ShellPoolEntry { entity, key });
    spawned_this_run.push(entity);
    if combat_debris {
        *debris_count += 1;
    }
}
