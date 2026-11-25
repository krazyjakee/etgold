//! Persistent surface-oriented BSP decals backed by a ring-buffered [`DecalPool`].

use bevy::prelude::*;
use serde::{Deserialize, Serialize};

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
    ScorchMark,
    Footprint,
    Blood,
}

/// Buffered Bevy message requesting a persistent surface decal in Bevy Y-up space.
#[derive(Message, Debug, Clone)]
pub struct SpawnDecalEvent {
    pub pos: Vec3,
    pub normal: Vec3,
    pub radius: f32,
    pub kind: DecalKind,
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
}

/// Ring-buffered pool capping persistent BSP decals (default: 256).
#[derive(Resource, Debug, Clone)]
pub struct DecalPool {
    slots: Vec<Option<DecalSlot>>,
    capacity: usize,
    write_cursor: usize,
    active_count: usize,
    generation: u64,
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
            capacity: cap,
            write_cursor: 0,
            active_count: 0,
            generation: 0,
        }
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

    /// Total decals ever inserted (monotonically increasing).
    #[must_use]
    pub const fn total_inserted(&self) -> u64 {
        self.generation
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
        let idx = self.write_cursor;
        self.generation += 1;
        let new_slot = DecalSlot {
            entity,
            pos,
            normal: normal.normalize_or(Vec3::Y),
            radius: radius.max(0.5),
            kind,
            generation: self.generation,
        };

        let evicted = self.slots[idx].replace(new_slot);
        if evicted.is_none() {
            self.active_count += 1;
        }
        self.write_cursor = (self.write_cursor + 1) % self.capacity;
        (idx, evicted)
    }

    /// Returns the decal slot at `index`, if occupied.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&DecalSlot> {
        self.slots.get(index).and_then(Option::as_ref)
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
        removed
    }
}

/// Shared unit quad mesh and per-kind [`StandardMaterial`] handles for decals.
#[derive(Resource, Clone)]
pub struct DecalAssets {
    pub quad_mesh: Handle<Mesh>,
    pub bullet_hole_mat: Handle<StandardMaterial>,
    pub scorch_mark_mat: Handle<StandardMaterial>,
    pub footprint_mat: Handle<StandardMaterial>,
    pub blood_mat: Handle<StandardMaterial>,
}

impl DecalAssets {
    /// Returns the material handle for `kind`.
    #[must_use]
    pub fn material_for(&self, kind: DecalKind) -> Handle<StandardMaterial> {
        match kind {
            DecalKind::BulletHole => self.bullet_hole_mat.clone(),
            DecalKind::ScorchMark => self.scorch_mark_mat.clone(),
            DecalKind::Footprint => self.footprint_mat.clone(),
            DecalKind::Blood => self.blood_mat.clone(),
        }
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

/// Startup system creating the shared decal quad mesh and default materials.
pub fn init_decal_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let quad_mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)));

    let bullet_hole_mat = materials.add(StandardMaterial {
        base_color: Color::srgba(0.08, 0.08, 0.09, 0.92),
        perceptual_roughness: 0.95,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });
    let scorch_mark_mat = materials.add(StandardMaterial {
        base_color: Color::srgba(0.04, 0.035, 0.03, 0.88),
        perceptual_roughness: 0.98,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });
    let footprint_mat = materials.add(StandardMaterial {
        base_color: Color::srgba(0.18, 0.16, 0.14, 0.55),
        perceptual_roughness: 0.9,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });
    let blood_mat = materials.add(StandardMaterial {
        base_color: Color::srgba(0.42, 0.03, 0.03, 0.85),
        perceptual_roughness: 0.35,
        alpha_mode: AlphaMode::Blend,
        ..default()
    });

    commands.insert_resource(DecalAssets {
        quad_mesh,
        bullet_hole_mat,
        scorch_mark_mat,
        footprint_mat,
        blood_mat,
    });
}

/// Spawns oriented, surface-offset decal quads and evicts oldest decals when [`DecalPool`] wraps.
pub fn handle_spawn_decal_events(
    mut commands: Commands,
    mut events: MessageReader<SpawnDecalEvent>,
    mut pool: ResMut<DecalPool>,
    assets: Option<Res<DecalAssets>>,
) {
    let Some(assets) = assets else {
        events.clear();
        return;
    };

    for event in events.read() {
        let slot_index = pool.write_cursor();
        let transform = compute_decal_transform(event.pos, event.normal, event.radius, slot_index);
        let entity = commands
            .spawn((
                Mesh3d(assets.quad_mesh.clone()),
                MeshMaterial3d(assets.material_for(event.kind)),
                transform,
            ))
            .id();

        let (_, evicted) = pool.push(
            event.pos,
            event.normal,
            event.radius,
            event.kind,
            Some(entity),
        );
        if let Some(old) = evicted
            && let Some(old_entity) = old.entity
        {
            commands.entity(old_entity).despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decal_pool_ring_buffer_wraps_and_evicts_oldest() {
        let mut pool = DecalPool::new(4);
        assert_eq!(pool.capacity(), 4);
        assert!(pool.is_empty());

        for i in 0..4 {
            let (slot, evicted) = pool.push(
                Vec3::new(i as f32, 0.0, 0.0),
                Vec3::Y,
                4.0,
                DecalKind::BulletHole,
                None,
            );
            assert_eq!(slot, i);
            assert!(evicted.is_none());
        }
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.write_cursor(), 0);

        // 5th insertion wraps to slot 0 and evicts generation 1.
        let (slot, evicted) = pool.push(
            Vec3::new(99.0, 0.0, 0.0),
            Vec3::X,
            12.0,
            DecalKind::ScorchMark,
            None,
        );
        assert_eq!(slot, 0);
        let evicted = evicted.expect("slot 0 must be evicted on wrap");
        assert_eq!(evicted.generation, 1);
        assert_eq!(evicted.kind, DecalKind::BulletHole);
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.write_cursor(), 1);
        assert_eq!(pool.get(0).expect("slot 0 occupied").generation, 5);
        assert_eq!(
            pool.get(0).expect("slot 0 occupied").kind,
            DecalKind::ScorchMark
        );
    }

    #[test]
    fn decal_transform_offsets_along_normal_and_aligns_quad() {
        let pos = Vec3::new(10.0, 20.0, 30.0);
        let normal = Vec3::new(0.0, 0.0, -1.0);
        let tf = compute_decal_transform(pos, normal, 8.0, 3);

        // Offset strictly along surface normal to prevent z-fighting.
        let delta = tf.translation - pos;
        assert!(delta.dot(normal) >= DECAL_SURFACE_OFFSET);
        assert!((delta - normal * delta.dot(normal)).length() < 1e-5);

        // Local +Y of Plane3d quad must align with surface normal.
        let aligned_up = tf.rotation * Vec3::Y;
        assert!((aligned_up - normal).length() < 1e-4);
        assert!((tf.scale.x - 16.0).abs() < 1e-5);
        assert!((tf.scale.z - 16.0).abs() < 1e-5);
    }
}
