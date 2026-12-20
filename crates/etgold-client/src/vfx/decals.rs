//! Persistent surface-oriented BSP decals backed by a ring-buffered [`DecalPool`].

mod assets;
mod images;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::message::MessageCursor;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use serde::{Deserialize, Serialize};

pub use assets::{BLOOD_VFS_VARIANTS, DecalAssets, init_decal_assets};

use crate::render::coords::et_to_bevy_pos;
use crate::render::{LoadMapRequest, LoadedMapAssets, MapVfsResource, PvsCluster, bevy_to_et_pos};
use crate::vfx::gore::GoreSettings;
use crate::vfx::mark_fragments::{
    DecalProjectScratch, MarkFragments, MarkProjector, PatchCache, flat_mark_into,
    project_egw_mark_into, project_mark_into,
};

/// Default ring-buffer capacity for persistent world decals.
pub const DEFAULT_DECAL_CAP: usize = 256;

/// Base offset along the surface normal (in world units) preventing BSP z-fighting.
pub const DECAL_SURFACE_OFFSET: f32 = 0.25;

/// Small per-slot stagger along the normal so overlapping decals do not z-fight each other.
const DECAL_SLOT_STAGGER: f32 = 0.002;

/// Persistent world decal surface categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DecalKind {
    BulletHole,
    BulletHoleMetal,
    /// `SURF_WOOD` bullet hole (`gfx/damage/wood_mrk`).
    BulletHoleWood,
    /// `SURF_GLASS` bullet hole (`gfx/damage/glass_mrk`).
    BulletHoleGlass,
    ScorchMark,
    Footprint,
    Blood,
}

impl DecalKind {
    /// All persistent decal categories for material caching and preloading.
    pub const ALL: [Self; 7] = [
        Self::BulletHole,
        Self::BulletHoleMetal,
        Self::BulletHoleWood,
        Self::BulletHoleGlass,
        Self::ScorchMark,
        Self::Footprint,
        Self::Blood,
    ];

    /// Stock W:ET / ET:Legacy VFS decal image candidates (extension-less) in priority order.
    #[must_use]
    pub const fn vfs_candidates(self) -> &'static [&'static str] {
        match self {
            Self::BulletHole => &["gfx/damage/bullet_mrk", "gfx/damage/wood_mrk"],
            Self::BulletHoleMetal => &["gfx/damage/metal_mrk", "gfx/damage/bullet_mrk"],
            Self::BulletHoleWood => &["gfx/damage/wood_mrk", "gfx/damage/bullet_mrk"],
            Self::BulletHoleGlass => &["gfx/damage/glass_mrk", "gfx/damage/bullet_mrk"],
            Self::ScorchMark => &["gfx/damage/burn_med_mrk"],
            Self::Footprint => &["sprites/shadow_foot"],
            Self::Blood => &[
                "sprites/blood_dot1",
                "models/weaphits/blood201",
                "gfx/damage/blood_stain",
                "gfx/damage/blood_spurt",
            ],
        }
    }
}

/// Buffered Bevy message requesting a persistent surface decal in Bevy Y-up space.
#[derive(Message, Debug, Clone)]
pub struct SpawnDecalEvent {
    pub pos: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub kind: DecalKind,
    /// In-plane orientation (radians); `None` picks a random spin (`CG_ImpactMark`
    /// `random() * 360`). Footprints pass the player's heading.
    pub rotation: Option<f32>,
}

/// Stable pooled-decal state carried by every decal entity for its whole lifetime.
///
/// Recycled decals keep [`PvsCluster`] permanently (updated in place) so pooling never migrates
/// the entity's archetype or retriggers `Added<PvsCluster>` full-map PVS re-scans (#215).
/// Idle decals are flagged `active == false` and kept [`Visibility::Hidden`] by
/// [`hide_inactive_decals`] even when the PVS pass re-shows their cluster.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PooledDecal {
    pub active: bool,
}

/// Metadata for a single slot inside [`DecalPool`].
#[derive(Debug, Clone)]
pub struct DecalSlot {
    pub entity: Option<Entity>,
    pub pos: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub kind: DecalKind,
    pub generation: u64,
    /// Elapsed time (seconds) at which the decal is removed (`cg_markTime` / `cg_bloodTime`).
    pub expires_at_secs: Option<f64>,
    /// Elapsed time at which the alpha fade-out starts (`fadeStartTime = time + life - life/16`).
    pub fade_start_secs: Option<f64>,
    /// Last vertex-alpha bucket written by [`fade_decals`] (`FADE_BUCKETS` = opaque).
    pub fade_bucket: u8,
}

/// Alpha quantization of the decal fade-out (cached materials are swapped per bucket).
/// Quantized fade-out steps per decal (8 steps eliminates GPU vertex buffer re-uploads while
/// keeping the 1/16-lifetime fade-out visually smooth, #371).
pub const FADE_BUCKETS: u8 = 8;

/// Total cached material buckets (`0..=FADE_BUCKETS`, where `FADE_BUCKETS` is full opacity).
const FADE_BUCKET_COUNT: usize = FADE_BUCKETS as usize + 1;

/// `R_ProjectDecal` fade window: the last 1/16 of the mark's lifetime (`lifeTime >> 4`).
#[must_use]
pub fn decal_fade_window_secs(lifetime_secs: f32) -> f32 {
    lifetime_secs / 16.0
}

/// Fade alpha in `0..=1` of a decal at `now` (`tr_decals.c`: linear over the fade window).
#[must_use]
pub fn decal_fade_alpha(now: f64, fade_start: f64, expires_at: f64) -> f32 {
    if now <= fade_start || expires_at <= fade_start {
        return 1.0;
    }
    (((expires_at - now) / (expires_at - fade_start)) as f32).clamp(0.0, 1.0)
}

/// Ring-buffered pool capping persistent BSP decals (default: 256).
#[derive(Resource, Debug, Clone)]
pub struct DecalPool {
    slots: Vec<Option<DecalSlot>>,
    free_entities: Vec<Entity>,
    capacity: usize,
    write_cursor: usize,
    active_count: usize,
    generation: u64,
    /// Conservative lower bound on the earliest `fade_start_secs` among active unfaded slots.
    next_fade_secs: f64,
    /// Conservative lower bound on the earliest `expires_at_secs` among active slots.
    next_expire_secs: f64,
}

impl Default for DecalPool {
    fn default() -> Self {
        Self::new(DEFAULT_DECAL_CAP)
    }
}

impl DecalPool {
    /// Creates a new ring-buffered decal pool with the given `capacity` (minimum 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            slots: vec![None; cap],
            free_entities: Vec::new(),
            capacity: cap,
            write_cursor: 0,
            active_count: 0,
            generation: 0,
            next_fade_secs: f64::INFINITY,
            next_expire_secs: f64::INFINITY,
        }
    }

    /// Pops an idle hidden pooled decal entity for reuse, if one is available.
    pub fn pop_free_entity(&mut self) -> Option<Entity> {
        self.free_entities.pop()
    }

    /// Returns a hidden decal entity to the idle pool for reuse.
    pub fn push_free_entity(&mut self, entity: Entity) {
        self.free_entities.push(entity);
    }

    /// Drains all idle pooled decal entities (e.g. on map transition cleanup).
    pub fn take_free_entities(&mut self) -> Vec<Entity> {
        std::mem::take(&mut self.free_entities)
    }

    /// Configured ring-buffer capacity.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of currently occupied decal slots (`<= capacity`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.active_count
    }

    /// Returns `true` when no decals are currently stored.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.active_count == 0
    }

    /// Next write cursor index in `0..capacity`.
    #[must_use]
    pub const fn write_cursor(&self) -> usize {
        self.write_cursor
    }

    /// Inserts a decal into the ring buffer, overwriting and returning the oldest slot
    /// once full. Returns `(slot_index, evicted_slot)`.
    pub fn push(
        &mut self,
        pos: Vec3,
        normal: Vec3,
        radius: f32,
        kind: DecalKind,
        entity: Option<Entity>,
    ) -> (usize, Option<DecalSlot>) {
        self.push_with_expiry(pos, normal, radius, kind, entity, None)
    }

    /// [`Self::push`] with an expiry time (seconds on the clock passed to [`Self::expire`]).
    pub fn push_with_expiry(
        &mut self,
        pos: Vec3,
        normal: Vec3,
        radius: f32,
        kind: DecalKind,
        entity: Option<Entity>,
        expires_at_secs: Option<f64>,
    ) -> (usize, Option<DecalSlot>) {
        let idx = self.write_cursor;
        self.generation += 1;
        let new_slot = DecalSlot {
            entity,
            pos,
            normal: normal.normalize_or(Vec3::Y),
            radius: radius.max(0.5),
            kind,
            generation: self.generation,
            expires_at_secs,
            fade_start_secs: expires_at_secs,
            fade_bucket: FADE_BUCKETS,
        };

        let evicted = self.slots[idx].replace(new_slot);
        if evicted.is_none() {
            self.active_count += 1;
        }
        if let Some(t) = expires_at_secs {
            self.next_expire_secs = self.next_expire_secs.min(t);
            self.next_fade_secs = self.next_fade_secs.min(t);
        }
        self.write_cursor = (self.write_cursor + 1) % self.capacity;
        (idx, evicted)
    }

    /// Sets the fade-out start of the most recently pushed decal at `index`.
    pub fn set_fade_start(&mut self, index: usize, fade_start_secs: f64) {
        if let Some(Some(slot)) = self.slots.get_mut(index) {
            slot.fade_start_secs = Some(fade_start_secs);
            self.next_fade_secs = self.next_fade_secs.min(fade_start_secs);
        }
    }

    /// Returns `true` when at least one active decal may need a fade-bucket update at `now_secs`.
    #[must_use]
    pub const fn has_pending_fade(&self, now_secs: f64) -> bool {
        self.active_count > 0 && now_secs > self.next_fade_secs
    }

    /// Returns `true` when at least one active decal may have expired at `now_secs`.
    #[must_use]
    pub const fn has_pending_expiry(&self, now_secs: f64) -> bool {
        self.active_count > 0 && now_secs >= self.next_expire_secs
    }

    /// Mutable access to every occupied slot together with its ring slot index.
    pub fn slots_enumerated_mut(&mut self) -> impl Iterator<Item = (usize, &mut DecalSlot)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_mut().map(|s| (i, s)))
    }

    /// Returns the decal slot at `index`, if occupied.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&DecalSlot> {
        self.slots.get(index).and_then(Option::as_ref)
    }

    /// Removes every decal whose expiry is at or before `now_secs`, appending them into `out`
    /// (cleared first) to avoid per-frame allocations.
    pub fn expire_into(&mut self, now_secs: f64, out: &mut Vec<DecalSlot>) {
        out.clear();
        if self.active_count == 0 || now_secs < self.next_expire_secs {
            return;
        }
        let mut next_expire = f64::INFINITY;
        for slot in &mut self.slots {
            if let Some(expires_at) = slot.as_ref().and_then(|s| s.expires_at_secs) {
                if expires_at <= now_secs {
                    if let Some(entry) = slot.take() {
                        out.push(entry);
                    }
                } else {
                    next_expire = next_expire.min(expires_at);
                }
            }
        }
        self.active_count -= out.len();
        self.next_expire_secs = next_expire;
        if self.active_count == 0 {
            self.next_fade_secs = f64::INFINITY;
        }
    }

    /// Removes and returns every decal whose expiry is at or before `now_secs`.
    pub fn expire(&mut self, now_secs: f64) -> Vec<DecalSlot> {
        let mut removed = Vec::new();
        self.expire_into(now_secs, &mut removed);
        removed
    }

    /// Removes all tracked decal slots and returns them for entity cleanup (e.g. map change).
    pub fn clear(&mut self) -> Vec<DecalSlot> {
        let mut removed = Vec::with_capacity(self.active_count);
        for slot in &mut self.slots {
            if let Some(entry) = slot.take() {
                removed.push(entry);
            }
        }
        self.write_cursor = 0;
        self.active_count = 0;
        self.next_fade_secs = f64::INFINITY;
        self.next_expire_secs = f64::INFINITY;
        removed
    }
}

/// Computes a surface-offset, normal-aligned [`Transform`] for a unit `+Y` decal quad so it
/// sits cleanly above the BSP face and never z-fights.
#[must_use]
pub fn compute_decal_transform(
    pos: Vec3,
    normal: Vec3,
    radius: f32,
    slot_index: usize,
) -> Transform {
    let n = normal.normalize_or(Vec3::Y);
    let offset = DECAL_SURFACE_OFFSET + ((slot_index % 16) as f32) * DECAL_SLOT_STAGGER;
    let base_rot = Quat::from_rotation_arc(Vec3::Y, n);
    // Deterministic in-plane twist derived from slot index so repeated decals look natural.
    let twist = ((slot_index as f32) * 2.399_963_1) % std::f32::consts::TAU;
    let rotation = Quat::from_axis_angle(n, twist) * base_rot;
    let diameter = (radius.max(0.5)) * 2.0;

    Transform {
        translation: pos + n * offset,
        rotation,
        scale: Vec3::new(diameter, 1.0, diameter),
    }
}

/// Despawns every active and idle pooled decal entity tracked by `pool` and resets the ring buffer.
pub fn clear_decal_pool(commands: &mut Commands, pool: &mut DecalPool) {
    for slot in pool.clear() {
        if let Some(entity) = slot.entity {
            commands.entity(entity).try_despawn();
        }
    }
    for entity in pool.take_free_entities() {
        commands.entity(entity).try_despawn();
    }
}

/// Reusable local scratch buffers owned by [`handle_spawn_decal_events`] so burst gunfire avoids
/// allocating temporary projection/clipping containers per bullet impact.
#[derive(Debug, Default)]
pub struct DecalSpawnScratch {
    project: DecalProjectScratch,
    spawned_this_run: Vec<Entity>,
}

/// Spawns oriented, surface-offset decal quads and reuses pooled entities in place when
/// [`DecalPool`] wraps or recycles expired slots.
///
/// Every decal is spawned with its full component set ([`PvsCluster`] included) and pooled
/// reuse only overwrites those components in place, so the decal archetype never changes after
/// spawn — including entities spawned earlier in the same frame whose spawn commands have not
/// been applied yet (#215).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_spawn_decal_events(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut events: MessageReader<SpawnDecalEvent>,
    mut pool: ResMut<DecalPool>,
    mut assets: Option<ResMut<DecalAssets>>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut materials: Option<ResMut<Assets<StandardMaterial>>>,
    (gore, modfx): (Option<Res<GoreSettings>>, Option<Res<super::modfx::ModFx>>),
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut meshes: Option<ResMut<Assets<Mesh>>>,
    (mut patches, mut scratch): (Local<PatchCache>, Local<DecalSpawnScratch>),
    mut decals: Query<(
        &mut Transform,
        &mut Visibility,
        &mut MeshMaterial3d<StandardMaterial>,
        &mut PvsCluster,
        &mut PooledDecal,
        &mut Mesh3d,
        &mut bevy::camera::primitives::Aabb,
    )>,
) {
    let vfs_changed = vfs.as_ref().is_some_and(Res::is_changed);
    if events.is_empty() && !vfs_changed {
        return;
    }
    let Some(assets) = assets.as_deref_mut() else {
        events.clear();
        return;
    };
    if vfs_changed
        && let (Some(imgs), Some(mats)) = (images.as_deref_mut(), materials.as_deref_mut())
    {
        assets.sync_vfs(vfs.as_deref(), imgs, mats);
    }
    if events.is_empty() {
        return;
    }
    let gore = gore.map(|g| *g).unwrap_or_default();
    let now = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let clip = loaded_map.as_deref().and_then(|m| m.clip.as_deref());
    let scratch = &mut *scratch;
    // Decals spawned during this run: their spawn commands are still deferred, so the query
    // cannot see them yet; same-frame reuse overwrites their (identical) components instead.
    scratch.spawned_this_run.clear();

    for event in events.read() {
        if !event.pos.is_finite()
            || !event.normal.is_finite()
            || !event.radius.is_finite()
            || event.radius <= 0.0
            || event.rotation.is_some_and(|r| !r.is_finite())
        {
            continue;
        }
        let Some(lifetime) = gore.decal_lifetime_secs(event.kind) else {
            continue;
        };
        // A server `.etgfx` binding that fired here hides this stock decal (#32).
        if modfx
            .as_deref()
            .is_some_and(|m| m.suppresses_decal(event.kind, event.pos))
        {
            continue;
        }
        let slot_index = pool.write_cursor();
        let mat = assets.material_for_slot(event.kind, slot_index);
        // World-space projected mark mesh (identity transform) with exact bounds, or the shared
        // unit quad when no mesh storage exists (headless tests without `Assets<Mesh>`).
        let (transform, mesh, aabb) = match meshes.as_deref_mut() {
            Some(meshes) => {
                project_decal_into(
                    bsp,
                    clip,
                    &mut patches,
                    &mut scratch.project,
                    event,
                    slot_index,
                );
                let (decal_mesh, aabb) =
                    build_decal_mesh_with_aabb(&scratch.project.fragments, slot_index);
                (
                    Transform::IDENTITY,
                    MeshSlot::Fresh(meshes, Box::new(decal_mesh)),
                    aabb,
                )
            }
            None => (
                compute_decal_transform(event.pos, event.normal, event.radius, slot_index),
                MeshSlot::Shared(assets.quad_mesh.clone()),
                bevy::camera::primitives::Aabb::from_min_max(Vec3::splat(-1.0), Vec3::splat(1.0)),
            ),
        };
        // Cluster `-1` (no BSP loaded) is always PVS-visible, matching an unculled decal while
        // keeping the component (and therefore the archetype) stable.
        let cluster = bsp.map_or(-1, |map| {
            map.point_cluster(bevy_to_et_pos(
                event.pos + event.normal.normalize_or(Vec3::Y),
            ))
        });
        let pvs = PvsCluster::single(cluster);

        let reuse_candidate = pool
            .get(slot_index)
            .and_then(|s| s.entity)
            .or_else(|| pool.pop_free_entity());

        let entity = match reuse_candidate {
            Some(reused) => {
                if let Ok((
                    mut tf,
                    mut vis,
                    mut mat_handle,
                    mut existing_pvs,
                    mut state,
                    mut m,
                    mut existing_aabb,
                )) = decals.get_mut(reused)
                {
                    // Rewrite the pooled entity's own mesh asset in place.
                    let handle = mesh.into_handle_reusing(&m.0, &assets.quad_mesh);
                    if m.0 != handle {
                        m.0 = handle;
                    }
                    *tf = transform;
                    *existing_aabb = aabb;
                    vis.set_if_neq(Visibility::Inherited);
                    if mat_handle.0 != mat {
                        mat_handle.0 = mat;
                    }
                    // Always written so change detection flags the recycled decal for
                    // `Changed<PvsCluster>`-driven PVS updates; never removed/re-inserted.
                    *existing_pvs = pvs;
                    state.set_if_neq(PooledDecal { active: true });
                    reused
                } else if scratch.spawned_this_run.contains(&reused) {
                    commands.entity(reused).insert((
                        Mesh3d(mesh.into_handle()),
                        MeshMaterial3d(mat),
                        transform,
                        aabb,
                        Visibility::Inherited,
                        pvs,
                        PooledDecal { active: true },
                    ));
                    reused
                } else {
                    commands.entity(reused).try_despawn();
                    let fresh = spawn_decal_entity(
                        &mut commands,
                        mesh.into_handle(),
                        mat,
                        transform,
                        pvs,
                        aabb,
                    );
                    scratch.spawned_this_run.push(fresh);
                    fresh
                }
            }
            None => {
                let fresh = spawn_decal_entity(
                    &mut commands,
                    mesh.into_handle(),
                    mat,
                    transform,
                    pvs,
                    aabb,
                );
                scratch.spawned_this_run.push(fresh);
                fresh
            }
        };

        let (pushed, evicted) = pool.push_with_expiry(
            event.pos,
            event.normal,
            event.radius,
            event.kind,
            Some(entity),
            Some(now + f64::from(lifetime)),
        );
        pool.set_fade_start(
            pushed,
            now + f64::from(lifetime - decal_fade_window_secs(lifetime)),
        );
        if let Some(old) = evicted
            && let Some(old_entity) = old.entity
            && old_entity != entity
        {
            if let Ok((_, mut vis, _, _, mut state, _, _)) = decals.get_mut(old_entity) {
                vis.set_if_neq(Visibility::Hidden);
                state.set_if_neq(PooledDecal { active: false });
                pool.push_free_entity(old_entity);
            } else if scratch.spawned_this_run.contains(&old_entity) {
                commands
                    .entity(old_entity)
                    .insert((Visibility::Hidden, PooledDecal { active: false }));
                pool.push_free_entity(old_entity);
            } else {
                commands.entity(old_entity).try_despawn();
            }
        }
    }
}

/// Spawns a decal with its complete, archetype-stable component set. Uses a conservative
/// world-space [`Aabb`] (updated on pooled reuse) so off-screen decals are frustum-culled and
/// `NotShadowReceiver` so decals don't redundantly sample 3-cascade CSM shadows.
fn spawn_decal_entity(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    pvs: PvsCluster,
    aabb: bevy::camera::primitives::Aabb,
) -> Entity {
    commands
        .spawn((
            Mesh3d(mesh),
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            bevy::light::NotShadowReceiver,
            aabb,
            bevy::camera::visibility::NoAutoAabb,
            pvs,
            PooledDecal { active: true },
        ))
        .id()
}

/// Mesh destination for one decal: a freshly built world-space mark, or the shared quad.
enum MeshSlot<'a> {
    Fresh(&'a mut Assets<Mesh>, Box<Mesh>),
    Shared(Handle<Mesh>),
}

impl MeshSlot<'_> {
    /// Stores the mesh as a new asset.
    fn into_handle(self) -> Handle<Mesh> {
        match self {
            Self::Fresh(meshes, mesh) => meshes.add(*mesh),
            Self::Shared(handle) => handle,
        }
    }

    /// Overwrites `current` in place unless it is the shared quad (then adds a new asset).
    fn into_handle_reusing(self, current: &Handle<Mesh>, shared: &Handle<Mesh>) -> Handle<Mesh> {
        match self {
            Self::Fresh(meshes, mesh) if current != shared => {
                if meshes.insert(current, *mesh).is_ok() {
                    current.clone()
                } else {
                    meshes.add(Mesh::from(Plane3d::default()))
                }
            }
            other => other.into_handle(),
        }
    }
}

/// Refines a decal's `(origin, normal)` in ET Z-up space against the map's collision geometry so
/// explosions or quantized wire normals align cleanly to the actual slope underneath.
fn refine_decal_surface(
    clip: Option<&etgold_physics::ClipMap>,
    origin: Vec3,
    normal: Vec3,
) -> (Vec3, Vec3) {
    let Some(clip) = clip else {
        return (origin, normal);
    };
    let n = normal.normalize_or(Vec3::Z);
    let mask = etgold_physics::contents::CONTENTS_SOLID;
    let probe = |start: Vec3, end: Vec3| {
        let tr = clip.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, mask);
        (!tr.start_solid
            && !tr.all_solid
            && tr.fraction < 1.0
            && tr.plane_normal.length_squared() > 0.25)
            .then(|| (tr.end_pos, tr.plane_normal.normalize()))
    };
    // First probe inward along the reported normal; if that misses (e.g. a blast hovering just
    // above a hillside with a quantized `+Z` normal), probe straight down onto the ground below.
    if let Some(hit) = probe(origin + n * 8.0, origin - n * 24.0) {
        return hit;
    }
    if n.z > 0.25
        && let Some(hit) = probe(
            origin + Vec3::new(0.0, 0.0, 12.0),
            origin - Vec3::new(0.0, 0.0, 32.0),
        )
    {
        return hit;
    }
    (origin, n)
}

/// Projects `event` onto `.egw` terrain or `.bsp` world faces (`R_ProjectDecal`) into
/// `scratch.fragments`, falling back to a surface-aligned flat quad when no triangles are hit.
fn project_decal_into(
    bsp: Option<&etgold_bsp::BspMap>,
    clip: Option<&etgold_physics::ClipMap>,
    patches: &mut PatchCache,
    scratch: &mut DecalProjectScratch,
    event: &SpawnDecalEvent,
    slot_index: usize,
) {
    scratch.fragments.clear();
    // `CG_ImpactMark` spins marks randomly; footprints keep the player's heading.
    let rotation = event
        .rotation
        .unwrap_or(((slot_index as f32) * 2.399_963_1) % std::f32::consts::TAU);
    let (origin, normal) = refine_decal_surface(
        clip,
        bevy_to_et_pos(event.pos),
        bevy_to_et_pos(event.normal),
    );
    let Some(projector) = MarkProjector::new(origin, normal, event.radius, rotation) else {
        return;
    };
    if let Some(egw) = clip.and_then(|c| c.egw_world()) {
        project_egw_mark_into(egw, &projector, scratch);
        if !scratch.fragments.is_empty() {
            return;
        }
    }
    if let Some(map) = bsp {
        project_mark_into(map, patches, &projector, scratch);
        if !scratch.fragments.is_empty() {
            return;
        }
    }
    flat_mark_into(&projector, &mut scratch.fragments);
}

/// Bevy mesh and exact world-space [`bevy::camera::primitives::Aabb`] for a projected mark:
/// lifted off the surface (z-fight offset + per-slot stagger), counter-clockwise towards the
/// viewer, uploaded GPU-only (`RenderAssetUsages::RENDER_WORLD`, `#371`).
#[must_use]
pub fn build_decal_mesh_with_aabb(
    fragments: &MarkFragments,
    slot_index: usize,
) -> (Mesh, bevy::camera::primitives::Aabb) {
    let offset = DECAL_SURFACE_OFFSET + ((slot_index % 16) as f32) * DECAL_SLOT_STAGGER;
    let positions: Vec<[f32; 3]> = fragments
        .positions
        .iter()
        .zip(&fragments.normals)
        .map(|(p, n)| et_to_bevy_pos(*p + *n * offset).to_array())
        .collect();
    let aabb = if positions.is_empty() {
        bevy::camera::primitives::Aabb::default()
    } else {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &p in &positions {
            let v = Vec3::from_array(p);
            min = min.min(v);
            max = max.max(v);
        }
        bevy::camera::primitives::Aabb::from_min_max(min, max)
    };
    let normals: Vec<[f32; 3]> = fragments
        .normals
        .iter()
        .map(|n| et_to_bevy_pos(*n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = fragments.uvs.iter().map(|uv| uv.to_array()).collect();
    let mut indices = fragments.indices.clone();
    for tri in indices.as_chunks_mut::<3>().0 {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(positions[i as usize]));
        let n = Vec3::from_array(normals[tri[0] as usize]);
        if (b - a).cross(c - a).dot(n) < 0.0 {
            tri.swap(1, 2);
        }
    }
    let mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices));
    (mesh, aabb)
}

/// `Update`: fades marks out over the final 1/16 of their lifetime (`R_ProjectDecal`
/// `fadeTime = lifeTime >> 4`) by swapping cached quantized-alpha materials instead of mutating
/// decal meshes on the CPU (`#371`).
pub fn fade_decals(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut pool: ResMut<DecalPool>,
    mut decal_materials: Query<&mut MeshMaterial3d<StandardMaterial>, With<PooledDecal>>,
    assets: Option<Res<DecalAssets>>,
) {
    let Some(assets) = assets else {
        return;
    };
    if pool.is_empty() {
        return;
    }
    let now = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    if !pool.has_pending_fade(now) {
        return;
    }
    let mut next_fade = f64::INFINITY;
    for (slot_index, slot) in pool.slots_enumerated_mut() {
        let (Some(fade_start), Some(expires), Some(entity)) =
            (slot.fade_start_secs, slot.expires_at_secs, slot.entity)
        else {
            continue;
        };
        if now <= fade_start {
            next_fade = next_fade.min(fade_start);
            continue;
        }
        let alpha = decal_fade_alpha(now, fade_start, expires);
        let bucket = (alpha * f32::from(FADE_BUCKETS)).round() as u8;
        if bucket > 0 {
            let next_alpha = (f32::from(bucket) - 0.5).max(0.0) / f32::from(FADE_BUCKETS);
            let next_step_at = expires - f64::from(next_alpha) * (expires - fade_start);
            next_fade = next_fade.min(next_step_at);
        }
        if bucket >= slot.fade_bucket {
            continue;
        }
        slot.fade_bucket = bucket;
        let Ok(mut mat) = decal_materials.get_mut(entity) else {
            continue;
        };
        let next = assets.faded_material_for_slot(slot.kind, slot_index, bucket);
        if mat.0 != next {
            mat.0 = next;
        }
    }
    pool.next_fade_secs = next_fade;
}

/// Hides and recycles decals past their `cg_markTime` / `cg_bloodTime` lifetime and clears
/// [`DecalPool`] automatically on map changes (`LoadMapRequest` or [`LoadedMapAssets`] transitions).
#[allow(clippy::too_many_arguments)]
pub fn expire_decals(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut pool: ResMut<DecalPool>,
    map_requests: Option<Res<Messages<LoadMapRequest>>>,
    mut map_req_cursor: Local<MessageCursor<LoadMapRequest>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    (mut last_map_bsp, mut last_clock_epoch, mut expired_scratch): (
        Local<Option<usize>>,
        Local<u64>,
        Local<Vec<DecalSlot>>,
    ),
    mut decal_vis: Query<(&mut Visibility, &mut PooledDecal)>,
) {
    let mut map_changed =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if let Some(requests) = map_requests.as_deref()
        && map_req_cursor.read(requests).next().is_some()
    {
        map_changed = true;
    }
    if let Some(loaded) = loaded_map.as_deref() {
        let bsp_ptr = loaded.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
        if bsp_ptr != *last_map_bsp {
            if last_map_bsp.is_some() {
                map_changed = true;
            }
            *last_map_bsp = bsp_ptr;
        }
    }
    if map_changed {
        clear_decal_pool(&mut commands, &mut pool);
        return;
    }

    let now = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    if !pool.has_pending_expiry(now) {
        return;
    }

    pool.expire_into(now, &mut expired_scratch);
    for slot in expired_scratch.drain(..) {
        if let Some(entity) = slot.entity {
            if let Ok((mut vis, mut state)) = decal_vis.get_mut(entity) {
                vis.set_if_neq(Visibility::Hidden);
                state.set_if_neq(PooledDecal { active: false });
                pool.push_free_entity(entity);
            } else {
                commands.entity(entity).try_despawn();
            }
        }
    }
}

/// Keeps idle pooled decals hidden after `pvs_visibility_system` re-shows their (permanent)
/// [`PvsCluster`]. Only entities whose [`Visibility`] changed since the last run are visited.
pub fn hide_inactive_decals(
    mut decals: Query<(&PooledDecal, &mut Visibility), Changed<Visibility>>,
) {
    for (state, mut vis) in &mut decals {
        if !state.active {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
}
