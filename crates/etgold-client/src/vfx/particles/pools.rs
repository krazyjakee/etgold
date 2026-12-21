//! In-place pools and fixed-cap rings for burst emitters, tracers, shell casings and other
//! transient combat VFX entities.

use std::collections::{HashMap, VecDeque};

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::*;
use crate::vfx::VfxResetWatch;
use crate::vfx::effects::WATERLINE_Y_PROP;
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::smoke::MAX_ACTIVE_SMOKE_PLUMES;
use crate::vfx::soft_particles::SoftDepthParticle;
use crate::vfx::sprites::VfxSpriteTextures;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BurstArchetype {
    ExplosionFlash,
    ExplosionPressureRing,
    ExplosionEmbers,
    ImpactSparks,
    ToolSparks,
    BloodPuff,
    BloodDroplets,
    BloodCharredBits,
    GibBurst,
    GibDroplets,
    GibBurntBits,
    GibBurntSoot,
    GibJunctionBlood,
    FlamethrowerJet,
    ImpactDust,
    ImpactDirt,
    ImpactWood,
    ImpactSnow,
    ImpactGlass,
    BlastDirt,
    Bubbles,
    WaterSpray,
    WaterColumn,
    WaterMist,
    WaterBulletPlume,
    WaterBlastPlume,
}

impl BurstArchetype {
    pub(super) const fn ring_capacity(self) -> usize {
        match self {
            Self::ExplosionFlash | Self::ExplosionPressureRing | Self::ExplosionEmbers => 24,
            Self::ToolSparks | Self::WaterColumn => 8,
            Self::ImpactSparks
            | Self::ImpactDust
            | Self::Bubbles
            | Self::WaterSpray
            | Self::WaterMist
            | Self::WaterBulletPlume => 16,
            Self::BloodPuff
            | Self::BloodDroplets
            | Self::BloodCharredBits
            | Self::GibDroplets
            | Self::GibBurntBits
            | Self::GibJunctionBlood
            | Self::FlamethrowerJet => 12,
            Self::ImpactDirt | Self::ImpactWood | Self::ImpactSnow | Self::ImpactGlass => 12,
            Self::GibBurst | Self::GibBurntSoot | Self::WaterBlastPlume => 6,
            Self::BlastDirt => 16,
        }
    }

    const fn lit_kind(self) -> Option<LitParticleKind> {
        match self {
            Self::BlastDirt
            | Self::ImpactDust
            | Self::ImpactDirt
            | Self::ImpactWood
            | Self::ImpactSnow
            | Self::BloodPuff
            | Self::BloodDroplets
            | Self::BloodCharredBits
            | Self::GibBurst
            | Self::GibDroplets
            | Self::GibBurntBits
            | Self::GibBurntSoot
            | Self::GibJunctionBlood
            | Self::WaterSpray
            | Self::WaterColumn
            | Self::WaterMist
            | Self::WaterBulletPlume
            | Self::WaterBlastPlume => Some(LitParticleKind::DustOrDebris),
            Self::ExplosionFlash
            | Self::ExplosionPressureRing
            | Self::ExplosionEmbers
            | Self::ImpactSparks
            | Self::ToolSparks
            | Self::FlamethrowerJet
            | Self::ImpactGlass
            | Self::Bubbles => None,
        }
    }

    const fn sprite(self, sprites: &VfxSpriteTextures) -> Option<&Handle<Image>> {
        match self {
            Self::ExplosionFlash => Some(&sprites.blast_flash),
            Self::ExplosionPressureRing => Some(&sprites.shockwave_ring),
            Self::FlamethrowerJet => Some(&sprites.flame_fire),
            Self::ExplosionEmbers | Self::ImpactSparks | Self::ToolSparks => Some(&sprites.spark),
            Self::BloodPuff | Self::GibBurst | Self::GibBurntSoot | Self::GibJunctionBlood => {
                Some(&sprites.blood_cloud)
            }
            Self::BloodDroplets
            | Self::BloodCharredBits
            | Self::GibDroplets
            | Self::GibBurntBits => Some(&sprites.blood_splat),
            Self::ImpactDust | Self::ImpactSnow | Self::WaterMist => Some(&sprites.smoke_puff),
            Self::ImpactDirt | Self::BlastDirt => Some(&sprites.ground_splash),
            Self::WaterSpray => Some(&sprites.water_droplet),
            Self::WaterColumn | Self::WaterBulletPlume | Self::WaterBlastPlume => {
                Some(&sprites.water_sheet)
            }
            Self::ImpactWood | Self::ImpactGlass | Self::Bubbles => None,
        }
    }

    /// Whether falling particles from this archetype clip cleanly upon re-entering the waterline.
    const fn clips_at_waterline(self) -> bool {
        matches!(
            self,
            Self::WaterSpray | Self::WaterColumn | Self::WaterBulletPlume | Self::WaterBlastPlume
        )
    }

    /// Maximum particle lifetime (with a small margin) before the pooled burst emitter becomes
    /// idle and can be hidden.
    const fn max_lifetime_secs(self) -> f32 {
        match self {
            Self::ExplosionFlash => 0.14,
            Self::ExplosionPressureRing => 0.22,
            Self::ExplosionEmbers => 1.35,
            Self::ImpactSparks => 0.55,
            Self::ToolSparks => 0.4,
            Self::BloodPuff
            | Self::BloodDroplets
            | Self::BloodCharredBits
            | Self::GibDroplets
            | Self::GibJunctionBlood => 0.65,
            Self::GibBurntBits => 1.15,
            Self::GibBurst | Self::GibBurntSoot => 1.25,
            Self::FlamethrowerJet => 0.8,
            Self::ImpactDust => 1.2,
            Self::ImpactDirt => 1.1,
            Self::ImpactWood => 0.9,
            Self::ImpactSnow => 1.3,
            Self::ImpactGlass => 1.0,
            Self::BlastDirt => 1.85,
            Self::Bubbles => 1.65,
            Self::WaterSpray => 0.9,
            Self::WaterColumn => 1.05,
            Self::WaterMist => 1.0,
            Self::WaterBulletPlume => 0.85,
            Self::WaterBlastPlume => 1.5,
        }
    }
}

pub(super) struct BurstRing {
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

/// Concurrent ballistic gib chunk cap (`CG_AllocLocalEntity` shares `MAX_LOCAL_ENTITIES` in
/// W:ET / ET:Legacy; 80 chunks holds ~2 full gibbed players with shredded scraps without letting
/// multi-kill airstrikes flood the ECS or GPU with hundreds of persistent gib fragments, #124).
pub const MAX_GIB_CHUNKS: usize = 80;

/// Global concurrent cap on active [`GibBloodTrail`] `bevy_hanabi` GPU emitters (attached only to
/// main body-tag gib chunks; 18 holds 2 full players' 9 body chunks, #124).
pub const MAX_GIB_BLOOD_TRAILS: usize = 18;

/// Concurrent tracer streak cap.
pub const MAX_TRACERS: usize = 64;

/// Concurrent pooled 3D underwater bubble sphere cap.
pub const MAX_UNDERWATER_BUBBLES: usize = 64;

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

/// Fixed-cap rings for unpooled transient combat VFX entity kinds (gibs, gib blood-trail GPU
/// emitters, smoke plumes, tinted bursts). Tracers and shell casings use dedicated in-place pools
/// instead.
#[derive(Debug, Clone)]
pub struct TransientVfxRings {
    pub gib_chunks: VfxEntityRing,
    pub gib_blood_trails: VfxEntityRing,
    pub smoke_plumes: VfxEntityRing,
    pub tinted: VfxEntityRing,
}

impl Default for TransientVfxRings {
    fn default() -> Self {
        Self {
            gib_chunks: VfxEntityRing::new(MAX_GIB_CHUNKS),
            gib_blood_trails: VfxEntityRing::new(MAX_GIB_BLOOD_TRAILS),
            smoke_plumes: VfxEntityRing::new(MAX_ACTIVE_SMOKE_PLUMES),
            tinted: VfxEntityRing::new(MAX_TINTED_BURSTS),
        }
    }
}

impl TransientVfxRings {
    pub(super) fn retain_alive(&mut self, mut alive: impl FnMut(Entity) -> bool) {
        self.gib_chunks.retain_alive(&mut alive);
        self.gib_blood_trails.retain_alive(&mut alive);
        self.smoke_plumes.retain_alive(&mut alive);
        self.tinted.retain_alive(&mut alive);
    }

    pub(super) fn drain_all(&mut self) -> Vec<Entity> {
        let mut all = self.gib_chunks.drain();
        all.extend(self.gib_blood_trails.drain());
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
pub(super) struct ShellArchetypeKey {
    model: BrassModel,
    combat_debris: bool,
    vfs_id: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ShellPoolEntry {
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

/// Fixed-cap FIFO pool of reusable 3D [`ExpCombatDebris`] chunk entities capped at
/// [`MAX_EXP_COMBAT_DEBRIS`].
#[derive(Debug, Default)]
pub(super) struct CombatDebrisPool {
    entries: VecDeque<Entity>,
}

impl CombatDebrisPool {
    pub(super) fn drain_entities(&mut self) -> Vec<Entity> {
        self.entries.drain(..).collect()
    }
}

/// Fixed-cap ring pool of reusable 3D [`UnderwaterBubble`] sphere entities shared between
/// combat water events (`handle_spawn_vfx_events`) and ambient submersion bubbles
/// (`tick_underwater_bubbles_system`).
#[derive(Resource, Debug)]
pub struct UnderwaterBubblePool {
    entities: Vec<Entity>,
    cursor: usize,
    capacity: usize,
}

impl Default for UnderwaterBubblePool {
    fn default() -> Self {
        Self {
            entities: Vec::with_capacity(MAX_UNDERWATER_BUBBLES),
            cursor: 0,
            capacity: MAX_UNDERWATER_BUBBLES,
        }
    }
}

impl UnderwaterBubblePool {
    pub(super) fn drain_entities(&mut self) -> Vec<Entity> {
        self.cursor = 0;
        std::mem::take(&mut self.entities)
    }
}

/// Per-system pooling state of [`handle_spawn_vfx_events`].
#[derive(Default)]
pub struct VfxSpawnState {
    pub(super) bursts: BurstEffectPool,
    pub(super) tracers: TracerPool,
    pub(super) shells: ShellCasingPool,
    pub(super) debris: CombatDebrisPool,
    /// Fallback bubble pool used only in minimal unit tests without the [`UnderwaterBubblePool`]
    /// resource registered.
    pub(super) local_bubbles: UnderwaterBubblePool,
    pub(super) rings: TransientVfxRings,
    pub(super) reset: VfxResetWatch,
    pub(super) spawned_tracers_this_run: Vec<Entity>,
    pub(super) spawned_shells_this_run: Vec<Entity>,
    pub(super) spawned_debris_this_run: Vec<Entity>,
    pub(super) spawned_bubbles_this_run: Vec<Entity>,
    /// Running counter seeding the placement of decorative one-off spawns (splash bubbles).
    pub(super) decor_seq: u32,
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
        Option<&'static mut EffectProperties>,
    ),
    (
        Without<TracerBeam>,
        Without<PooledShellCasing>,
        Without<PooledCombatDebris>,
        Without<PooledUnderwaterBubble>,
    ),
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
        Without<PooledCombatDebris>,
        Without<PooledUnderwaterBubble>,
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
        Without<PooledCombatDebris>,
        Without<PooledUnderwaterBubble>,
    ),
>;

pub(super) type DebrisPoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Mesh3d,
        &'static mut MeshMaterial3d<StandardMaterial>,
        &'static mut Transform,
        &'static mut Visibility,
        &'static mut ShellCasingPhysics,
        &'static mut ExpCombatDebris,
        &'static mut EphemeralVfx,
        &'static mut PooledCombatDebris,
    ),
    (
        With<PooledCombatDebris>,
        Without<PooledBurstEffect>,
        Without<TracerBeam>,
        Without<PooledShellCasing>,
        Without<PooledUnderwaterBubble>,
    ),
>;

pub(super) type BubblePoolQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static mut Transform,
        &'static mut Visibility,
        &'static mut UnderwaterBubble,
        &'static mut PooledUnderwaterBubble,
    ),
    (
        With<PooledUnderwaterBubble>,
        Without<PooledBurstEffect>,
        Without<TracerBeam>,
        Without<PooledShellCasing>,
        Without<PooledCombatDebris>,
    ),
>;

/// Pushes `entity` into `ring`, despawning the evicted oldest entry when the ring is full.
pub(super) fn track_capped(commands: &mut Commands, ring: &mut VfxEntityRing, entity: Entity) {
    if let Some(oldest) = ring.push(entity) {
        commands.entity(oldest).try_despawn();
    }
}

/// Pooled burst emission shared by every event arm of [`handle_spawn_vfx_events`].
pub(super) struct BurstEmitter<'a, 'w, 's> {
    pub(super) pool: &'a mut BurstEffectPool,
    pub(super) query: &'a mut PooledBurstQuery<'w, 's>,
    pub(super) sprites: &'a VfxSpriteTextures,
    /// Density tier scaling every burst count ([`scaled_burst_count`]).
    pub(super) quality: VfxQuality,
    pub(super) now_secs: f64,
}

impl BurstEmitter<'_, '_, '_> {
    /// Emits `base` particles (quality-scaled, capped at `cap`) of `handle` at `transform`.
    pub(super) fn emit(
        &mut self,
        commands: &mut Commands,
        archetype: BurstArchetype,
        handle: Handle<EffectAsset>,
        base: f32,
        cap: u32,
        transform: Transform,
    ) {
        self.emit_with(
            commands, archetype, handle, base, cap, transform, None, None,
        );
    }

    /// [`Self::emit`] with an optional `#200` scene-depth material and first-person muzzle
    /// following.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_with(
        &mut self,
        commands: &mut Commands,
        archetype: BurstArchetype,
        handle: Handle<EffectAsset>,
        base: f32,
        cap: u32,
        transform: Transform,
        depth_material: Option<&EffectMaterial>,
        muzzle_follow: Option<LocalMuzzleFollow>,
    ) {
        let settings = SpawnerSettings::once(scaled_burst_count(base, self.quality, cap).into());
        let expires_at_secs = self.now_secs + f64::from(archetype.max_lifetime_secs());
        let ring = self
            .pool
            .rings
            .entry(archetype)
            .or_insert_with(|| BurstRing::new(archetype.ring_capacity()));

        let slot = if ring.entities.len() < ring.capacity {
            None
        } else {
            let slot = ring.cursor;
            ring.cursor = (ring.cursor + 1) % ring.capacity;
            let entity = ring.entities[slot];
            // Same effect asset: restart the pooled emitter in place. A different asset (the
            // `r_expSoftParticles` depth-soft / hard variant or a VFX quality change) gets a
            // fresh entity instead: swapping `ParticleEffect::handle` in place while the deferred
            // `EffectMaterial` insert / remove lands a frame apart let Hanabi dispatch the old
            // pipeline with the new material's bind group (wgpu validation error, client quits).
            if let Ok((pe, mut spawner, mut tf, mut burst, mut vis, existing_follow, props)) =
                self.query.get_mut(entity)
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
                if archetype.clips_at_waterline()
                    && let Some(props) = props
                {
                    let water_y = transform.translation.y - 1.5;
                    let _ =
                        EffectProperties::set_if_changed(props, WATERLINE_Y_PROP, water_y.into());
                }
                if let Some(follow) = muzzle_follow {
                    if let Some(mut existing) = existing_follow {
                        *existing = follow;
                    } else {
                        commands.entity(entity).insert(follow);
                    }
                }
                return;
            }
            commands.entity(entity).try_despawn();
            Some(slot)
        };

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
        if let Some(material) = effect_material(archetype.sprite(self.sprites), depth_material) {
            ec.insert(material);
        }
        if depth_material.is_some() {
            ec.insert(SoftDepthParticle);
        }
        if let Some(lit_kind) = archetype.lit_kind() {
            let mut props = EffectProperties::default()
                .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]);
            if archetype.clips_at_waterline() {
                props.set(WATERLINE_Y_PROP, (transform.translation.y - 1.5).into());
            }
            ec.insert((props, LitParticleEmitter::new(lit_kind)));
        } else if archetype.clips_at_waterline() {
            ec.insert(EffectProperties::default().with_properties([(
                WATERLINE_Y_PROP.to_owned(),
                (transform.translation.y - 1.5).into(),
            )]));
        }
        let entity = ec.id();
        match slot {
            Some(slot) => ring.entities[slot] = entity,
            None => ring.entities.push(entity),
        }
    }
}

/// Texture bindings of an emitter: its particle sprite and / or the `#200` scene-depth slot.
pub(super) fn effect_material(
    sprite: Option<&Handle<Image>>,
    depth_material: Option<&EffectMaterial>,
) -> Option<EffectMaterial> {
    match (sprite, depth_material) {
        (Some(sprite), depth) => Some(VfxSpriteTextures::material(sprite, depth)),
        (None, Some(depth)) => Some(depth.clone()),
        (None, None) => None,
    }
}

/// Tracer pose and flight handed to [`emit_pooled_tracer`].
pub(super) struct TracerShot {
    pub(super) material: Handle<StandardMaterial>,
    pub(super) transform: Transform,
    pub(super) velocity: Vec3,
    pub(super) flight_sec: f32,
    pub(super) snap_local_muzzle: Option<(Vec3, bool)>,
}

impl TracerShot {
    fn flight(&self) -> (TracerFlight, PooledTracer) {
        (
            TracerFlight {
                velocity: self.velocity,
                snap_local_muzzle: self.snap_local_muzzle,
            },
            PooledTracer {
                remaining_sec: self.flight_sec,
                active: true,
            },
        )
    }

    fn spawn(self, commands: &mut Commands, mesh: &Handle<Mesh>) -> Entity {
        let (flight, pooled) = self.flight();
        commands
            .spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(self.material),
                self.transform,
                Visibility::Inherited,
                NotShadowCaster,
                NotShadowReceiver,
                TracerBeam,
                flight,
                pooled,
            ))
            .id()
    }
}

/// Re-arms pooled tracer `entity` in place; `false` when it is not (yet) a live pooled tracer.
fn rearm_tracer(
    tracers: &mut TracerPoolQuery<'_, '_>,
    entity: Entity,
    shot: &TracerShot,
    only_idle: bool,
) -> bool {
    let Ok((mut tf, mut mat_handle, mut flight, mut pooled, mut vis)) = tracers.get_mut(entity)
    else {
        return false;
    };
    if only_idle && pooled.active {
        return false;
    }
    *tf = shot.transform;
    if mat_handle.0 != shot.material {
        mat_handle.0 = shot.material.clone();
    }
    (*flight, *pooled) = shot.flight();
    vis.set_if_neq(Visibility::Inherited);
    true
}

pub(super) fn emit_pooled_tracer(
    commands: &mut Commands,
    pool: &mut TracerPool,
    spawned_this_run: &mut Vec<Entity>,
    tracers: &mut TracerPoolQuery<'_, '_>,
    mesh: &Handle<Mesh>,
    shot: TracerShot,
) {
    let len = pool.entities.len();
    for offset in 0..len {
        let idx = (pool.cursor + offset) % len;
        if rearm_tracer(tracers, pool.entities[idx], &shot, true) {
            pool.cursor = (idx + 1) % len;
            return;
        }
    }

    if pool.entities.len() < pool.capacity {
        let entity = shot.spawn(commands, mesh);
        pool.entities.push(entity);
        spawned_this_run.push(entity);
        return;
    }

    let slot = pool.cursor;
    pool.cursor = (pool.cursor + 1) % pool.capacity;
    let entity = pool.entities[slot];
    if rearm_tracer(tracers, entity, &shot, false) {
        return;
    }
    if spawned_this_run.contains(&entity) {
        // Spawned earlier this run: its components are not queryable until commands apply.
        let (flight, pooled) = shot.flight();
        commands.entity(entity).insert((
            MeshMaterial3d(shot.material),
            shot.transform,
            Visibility::Inherited,
            flight,
            pooled,
        ));
    } else {
        commands.entity(entity).try_despawn();
        let fresh = shot.spawn(commands, mesh);
        pool.entities[slot] = fresh;
        spawned_this_run.push(fresh);
    }
}

/// One ejected casing handed to [`emit_pooled_shell_casing`].
#[derive(Debug, Clone, Copy)]
pub(super) struct ShellShot {
    pub(super) pos: Vec3,
    pub(super) vel: Vec3,
    pub(super) model: BrassModel,
    pub(super) lifetime: f32,
    /// Visual Lab `#200` combat-debris casing (ring-capped, own collision) instead of the
    /// default world-bouncing brass.
    pub(super) combat_debris: bool,
}

/// Tumble rate of freshly ejected brass (`LEF_TUMBLE`).
const SHELL_SPIN: Vec3 = Vec3::new(14.0, 9.0, 18.0);
const SHELL_BOUNCES: u8 = 3;
const SHELL_BOUNCE_FACTOR: f32 = 0.4;

impl ShellShot {
    #[allow(clippy::type_complexity)]
    fn state(
        &self,
    ) -> (
        Transform,
        Visibility,
        ShellCasingPhysics,
        EphemeralVfx,
        PooledShellCasing,
    ) {
        (
            Transform::from_translation(self.pos).with_scale(Vec3::splat(self.model.size_scale())),
            Visibility::Inherited,
            ShellCasingPhysics {
                velocity: self.vel,
                angular_velocity: SHELL_SPIN,
            },
            EphemeralVfx {
                remaining_sec: self.lifetime,
            },
            PooledShellCasing { active: true },
        )
    }

    /// Inserts `bundle` plus the casing's collision component on `ec`.
    fn insert_with_bounce(&self, mut ec: EntityCommands<'_>, bundle: impl Bundle) -> Entity {
        if self.combat_debris {
            ec.insert((
                bundle,
                ExpCombatDebris {
                    bounces_remaining: SHELL_BOUNCES,
                },
            ));
        } else {
            ec.insert((
                bundle,
                WorldBounce {
                    bounces_remaining: SHELL_BOUNCES,
                    bounce_factor: SHELL_BOUNCE_FACTOR,
                },
            ));
        }
        ec.id()
    }

    fn spawn(
        &self,
        commands: &mut Commands,
        presets: &VfxEffectPresets,
        brass_parts: Option<&crate::render::weapons::ModelParts>,
    ) -> Entity {
        use crate::render::models::ModelMaterial;
        let shadowless = (NotShadowCaster, NotShadowReceiver);
        match brass_parts.map(|p| p.as_slice()) {
            Some([(mesh, ModelMaterial::Standard(mat))]) => self.insert_with_bounce(
                commands.spawn_empty(),
                (
                    self.state(),
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(mat.clone()),
                    shadowless,
                ),
            ),
            Some([(mesh, ModelMaterial::Enhanced(mat))]) => self.insert_with_bounce(
                commands.spawn_empty(),
                (
                    self.state(),
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(mat.clone()),
                    shadowless,
                ),
            ),
            Some(parts) if !parts.is_empty() => {
                let root = self.insert_with_bounce(commands.spawn_empty(), self.state());
                for (mesh, material) in parts {
                    material
                        .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, root)
                        .insert((NotShadowCaster, NotShadowReceiver));
                }
                root
            }
            _ => {
                let mesh = if self.combat_debris {
                    &presets.shell_casing_cylinder_mesh
                } else {
                    &presets.shell_casing_mesh
                };
                self.insert_with_bounce(
                    commands.spawn_empty(),
                    (
                        self.state(),
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(presets.shell_casing_material.clone()),
                        shadowless,
                    ),
                )
            }
        }
    }
}

/// Re-arms a pooled casing in place, reporting whether it was still active.
fn rearm_shell(
    shells: &mut ShellPoolQuery<'_, '_>,
    entity: Entity,
    shot: &ShellShot,
) -> Option<bool> {
    let (mut tf, mut vis, mut phys, mut vfx, mut pooled, debris, bounce) =
        shells.get_mut(entity).ok()?;
    let was_active = pooled.active;
    let (transform, _, physics, lifetime, active) = shot.state();
    *tf = transform;
    vis.set_if_neq(Visibility::Inherited);
    *phys = physics;
    *vfx = lifetime;
    *pooled = active;
    if let Some(mut d) = debris {
        d.bounces_remaining = SHELL_BOUNCES;
    }
    if let Some(mut b) = bounce {
        b.bounces_remaining = SHELL_BOUNCES;
        b.bounce_factor = SHELL_BOUNCE_FACTOR;
    }
    Some(was_active)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pooled_shell_casing(
    commands: &mut Commands,
    pool: &mut ShellCasingPool,
    spawned_this_run: &mut Vec<Entity>,
    shells: &mut ShellPoolQuery<'_, '_>,
    presets: &VfxEffectPresets,
    brass_parts: Option<&crate::render::weapons::ModelParts>,
    shot: ShellShot,
    vfs_id: usize,
    debris_count: &mut usize,
) {
    let combat_debris = shot.combat_debris;
    let key = ShellArchetypeKey {
        model: shot.model,
        combat_debris,
        vfs_id,
    };
    let debris_full = |count: usize| combat_debris && count >= MAX_EXP_COMBAT_DEBRIS;

    if let Some(idx) = pool.entries.iter().position(|entry| {
        entry.key == key
            && shells
                .get(entry.entity)
                .is_ok_and(|(_, _, _, _, pooled, _, _)| !pooled.active)
    }) {
        // Re-arming an already-existing slot with matching `key` keeps total `ExpCombatDebris`
        // entity count unchanged.
        let entry = pool.entries.remove(idx).expect("checked index");
        if rearm_shell(shells, entry.entity, &shot).is_some() {
            pool.entries.push_back(entry);
            return;
        }
        commands.entity(entry.entity).try_despawn();
        if combat_debris {
            *debris_count = debris_count.saturating_sub(1);
        }
    }

    if pool.entries.len() < MAX_SHELL_CASINGS {
        if debris_full(*debris_count) {
            return;
        }
        let entity = shot.spawn(commands, presets, brass_parts);
        pool.entries.push_back(ShellPoolEntry { entity, key });
        spawned_this_run.push(entity);
        if combat_debris {
            *debris_count += 1;
        }
        return;
    }

    let Some(&oldest) = pool.entries.front() else {
        return;
    };
    let oldest_has_debris = oldest.key.combat_debris;
    if debris_full(*debris_count) && !oldest_has_debris {
        return;
    }

    let oldest = pool.entries.pop_front().expect("checked non-empty");
    if oldest.key == key {
        if rearm_shell(shells, oldest.entity, &shot).is_some() {
            pool.entries.push_back(oldest);
            return;
        }
        if spawned_this_run.contains(&oldest.entity) {
            // Spawned earlier this run: its components are not queryable until commands apply.
            shot.insert_with_bounce(commands.entity(oldest.entity), shot.state());
            pool.entries.push_back(oldest);
            return;
        }
    }

    commands.entity(oldest.entity).try_despawn();
    if oldest_has_debris {
        *debris_count = debris_count.saturating_sub(1);
    }
    let entity = shot.spawn(commands, presets, brass_parts);
    pool.entries.push_back(ShellPoolEntry { entity, key });
    spawned_this_run.push(entity);
    if combat_debris {
        *debris_count += 1;
    }
}

/// One 3D bouncing combat debris chunk handed to [`emit_pooled_combat_debris`].
pub(super) struct DebrisShot {
    pub(super) mesh: Handle<Mesh>,
    pub(super) material: Handle<StandardMaterial>,
    pub(super) transform: Transform,
    pub(super) velocity: Vec3,
    pub(super) angular_velocity: Vec3,
    pub(super) bounces_remaining: u8,
    pub(super) lifetime_sec: f32,
}

impl DebrisShot {
    fn spawn(self, commands: &mut Commands) -> Entity {
        commands
            .spawn((
                Mesh3d(self.mesh),
                MeshMaterial3d(self.material),
                self.transform,
                Visibility::Inherited,
                NotShadowCaster,
                NotShadowReceiver,
                ShellCasingPhysics {
                    velocity: self.velocity,
                    angular_velocity: self.angular_velocity,
                },
                ExpCombatDebris {
                    bounces_remaining: self.bounces_remaining,
                },
                EphemeralVfx {
                    remaining_sec: self.lifetime_sec,
                },
                PooledCombatDebris { active: true },
            ))
            .id()
    }
}

fn rearm_debris(debris: &mut DebrisPoolQuery<'_, '_>, entity: Entity, shot: &DebrisShot) -> bool {
    let Ok((mut mesh, mut mat, mut tf, mut vis, mut phys, mut exp, mut vfx, mut pooled)) =
        debris.get_mut(entity)
    else {
        return false;
    };
    if mesh.0 != shot.mesh {
        mesh.0 = shot.mesh.clone();
    }
    if mat.0 != shot.material {
        mat.0 = shot.material.clone();
    }
    *tf = shot.transform;
    vis.set_if_neq(Visibility::Inherited);
    phys.velocity = shot.velocity;
    phys.angular_velocity = shot.angular_velocity;
    exp.bounces_remaining = shot.bounces_remaining;
    vfx.remaining_sec = shot.lifetime_sec;
    pooled.active = true;
    true
}

/// Pooled 3D combat debris emission shared by bullet impact chips and explosion chunks.
pub(super) struct DebrisEmitter<'a, 'w, 's> {
    pub(super) pool: &'a mut CombatDebrisPool,
    pub(super) spawned_this_run: &'a mut Vec<Entity>,
    pub(super) query: &'a mut DebrisPoolQuery<'w, 's>,
    pub(super) count: &'a mut usize,
}

impl DebrisEmitter<'_, '_, '_> {
    pub(super) fn emit(&mut self, commands: &mut Commands, shot: DebrisShot) {
        if let Some(idx) = self.pool.entries.iter().position(|&e| {
            self.query
                .get(e)
                .is_ok_and(|(_, _, _, _, _, _, _, pooled)| !pooled.active)
        }) {
            let entity = self.pool.entries.remove(idx).expect("checked index");
            if rearm_debris(self.query, entity, &shot) {
                self.pool.entries.push_back(entity);
                return;
            }
            commands.entity(entity).try_despawn();
            *self.count = self.count.saturating_sub(1);
        }

        if *self.count < MAX_EXP_COMBAT_DEBRIS {
            let entity = shot.spawn(commands);
            self.pool.entries.push_back(entity);
            self.spawned_this_run.push(entity);
            *self.count += 1;
            return;
        }

        let Some(oldest) = self.pool.entries.pop_front() else {
            return;
        };
        if rearm_debris(self.query, oldest, &shot) {
            self.pool.entries.push_back(oldest);
            return;
        }
        if self.spawned_this_run.contains(&oldest) {
            commands.entity(oldest).insert((
                Mesh3d(shot.mesh),
                MeshMaterial3d(shot.material),
                shot.transform,
                Visibility::Inherited,
                ShellCasingPhysics {
                    velocity: shot.velocity,
                    angular_velocity: shot.angular_velocity,
                },
                ExpCombatDebris {
                    bounces_remaining: shot.bounces_remaining,
                },
                EphemeralVfx {
                    remaining_sec: shot.lifetime_sec,
                },
                PooledCombatDebris { active: true },
            ));
            self.pool.entries.push_back(oldest);
            return;
        }
        commands.entity(oldest).try_despawn();
        let fresh = shot.spawn(commands);
        self.pool.entries.push_back(fresh);
        self.spawned_this_run.push(fresh);
    }
}

/// Re-arms a pooled 3D underwater bubble in place; `false` when not queryable or busy (`only_idle`).
fn rearm_bubble(
    bubbles: &mut BubblePoolQuery<'_, '_>,
    entity: Entity,
    pos: Vec3,
    scale: f32,
    bubble: UnderwaterBubble,
    lifetime_sec: f32,
    only_idle: bool,
) -> bool {
    let Ok((mut tf, mut vis, mut b, mut pooled)) = bubbles.get_mut(entity) else {
        return false;
    };
    if only_idle && pooled.active {
        return false;
    }
    *tf = Transform::from_translation(pos).with_scale(Vec3::splat(scale));
    vis.set_if_neq(Visibility::Inherited);
    *b = bubble;
    pooled.active = true;
    pooled.remaining_sec = lifetime_sec;
    true
}

/// Spawns or reuses a pooled 3D [`UnderwaterBubble`] sphere entity from `pool`.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_pooled_bubble(
    commands: &mut Commands,
    pool: &mut UnderwaterBubblePool,
    spawned_this_run: &mut Vec<Entity>,
    bubbles: &mut BubblePoolQuery<'_, '_>,
    presets: &VfxEffectPresets,
    pos: Vec3,
    scale: f32,
    bubble: UnderwaterBubble,
    lifetime_sec: f32,
) {
    let len = pool.entities.len();
    for offset in 0..len {
        let idx = (pool.cursor + offset) % len;
        if rearm_bubble(
            bubbles,
            pool.entities[idx],
            pos,
            scale,
            bubble,
            lifetime_sec,
            true,
        ) {
            pool.cursor = (idx + 1) % len;
            return;
        }
    }

    if pool.entities.len() < pool.capacity {
        let entity = commands
            .spawn((
                Mesh3d(presets.bubble_mesh.clone()),
                MeshMaterial3d(presets.bubble_material.clone()),
                Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
                Visibility::Inherited,
                NotShadowCaster,
                NotShadowReceiver,
                bubble,
                PooledUnderwaterBubble {
                    active: true,
                    remaining_sec: lifetime_sec,
                },
            ))
            .id();
        pool.entities.push(entity);
        spawned_this_run.push(entity);
        return;
    }

    let slot = pool.cursor;
    pool.cursor = (pool.cursor + 1) % pool.capacity;
    let entity = pool.entities[slot];
    if rearm_bubble(bubbles, entity, pos, scale, bubble, lifetime_sec, false) {
        return;
    }
    if spawned_this_run.contains(&entity) {
        commands.entity(entity).insert((
            Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
            Visibility::Inherited,
            bubble,
            PooledUnderwaterBubble {
                active: true,
                remaining_sec: lifetime_sec,
            },
        ));
    } else {
        commands.entity(entity).try_despawn();
        let fresh = commands
            .spawn((
                Mesh3d(presets.bubble_mesh.clone()),
                MeshMaterial3d(presets.bubble_material.clone()),
                Transform::from_translation(pos).with_scale(Vec3::splat(scale)),
                Visibility::Inherited,
                NotShadowCaster,
                NotShadowReceiver,
                bubble,
                PooledUnderwaterBubble {
                    active: true,
                    remaining_sec: lifetime_sec,
                },
            ))
            .id();
        pool.entities[slot] = fresh;
        spawned_this_run.push(fresh);
    }
}

/// Pooled 3D underwater bubble emitter passed to water VFX helpers.
pub(super) struct BubbleEmitter<'a, 'w, 's> {
    pub(super) pool: &'a mut UnderwaterBubblePool,
    pub(super) spawned_this_run: &'a mut Vec<Entity>,
    pub(super) query: &'a mut BubblePoolQuery<'w, 's>,
}

impl BubbleEmitter<'_, '_, '_> {
    pub(super) fn emit(
        &mut self,
        commands: &mut Commands,
        presets: &VfxEffectPresets,
        pos: Vec3,
        scale: f32,
        bubble: UnderwaterBubble,
        lifetime_sec: f32,
    ) {
        emit_pooled_bubble(
            commands,
            self.pool,
            self.spawned_this_run,
            self.query,
            presets,
            pos,
            scale,
            bubble,
            lifetime_sec,
        );
    }
}
