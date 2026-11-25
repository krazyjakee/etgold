//! Persistent surface-oriented BSP decals backed by a ring-buffered [`DecalPool`].

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::ecs::message::MessageCursor;
use bevy::image::ImageSampler;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use image::RgbaImage;
use serde::{Deserialize, Serialize};

use crate::render::{LoadMapRequest, LoadedMapAssets, MapVfsResource, PvsCluster, bevy_to_et_pos};
use crate::ui::vfs_assets::{decode_rgba, resolve_image_path};
use crate::vfx::gore::GoreSettings;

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
    ScorchMark,
    Footprint,
    Blood,
}

impl DecalKind {
    /// All persistent decal categories for material caching and preloading.
    pub const ALL: [Self; 5] = [
        Self::BulletHole,
        Self::BulletHoleMetal,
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

    /// Removes and returns every decal whose expiry is at or before `now_secs`.
    pub fn expire(&mut self, now_secs: f64) -> Vec<DecalSlot> {
        if self.active_count == 0 {
            return Vec::new();
        }
        let mut removed = Vec::new();
        for slot in &mut self.slots {
            if slot
                .as_ref()
                .and_then(|s| s.expires_at_secs)
                .is_some_and(|t| t <= now_secs)
                && let Some(entry) = slot.take()
            {
                removed.push(entry);
            }
        }
        self.active_count -= removed.len();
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
        removed
    }
}

/// Shared unit quad mesh and cached per-kind textured [`StandardMaterial`] handles for decals.
#[derive(Resource, Clone)]
pub struct DecalAssets {
    pub quad_mesh: Handle<Mesh>,
    pub bullet_hole_mat: Handle<StandardMaterial>,
    pub bullet_hole_metal_mat: Handle<StandardMaterial>,
    pub scorch_mark_mat: Handle<StandardMaterial>,
    pub footprint_mat: Handle<StandardMaterial>,
    pub blood_mat: Handle<StandardMaterial>,
    vfs_source: Option<usize>,
    cached_materials: HashMap<DecalKind, Handle<StandardMaterial>>,
}

impl DecalAssets {
    /// Returns the cached textured material handle for `kind`.
    #[must_use]
    pub fn material_for(&self, kind: DecalKind) -> Handle<StandardMaterial> {
        if let Some(handle) = self.cached_materials.get(&kind) {
            return handle.clone();
        }
        match kind {
            DecalKind::BulletHole => self.bullet_hole_mat.clone(),
            DecalKind::BulletHoleMetal => self.bullet_hole_metal_mat.clone(),
            DecalKind::ScorchMark => self.scorch_mark_mat.clone(),
            DecalKind::Footprint => self.footprint_mat.clone(),
            DecalKind::Blood => self.blood_mat.clone(),
        }
    }

    /// Number of cached per-kind decal materials.
    #[must_use]
    pub fn cached_material_count(&self) -> usize {
        self.cached_materials.len()
    }

    /// Refreshes cached decal materials from `vfs` whenever the mounted VFS instance changes.
    /// Returns `true` if materials were rebuilt.
    pub fn sync_vfs(
        &mut self,
        vfs: Option<&MapVfsResource>,
        images: &mut Assets<Image>,
        materials: &mut Assets<StandardMaterial>,
    ) -> bool {
        let ptr = vfs.map(|v| Arc::as_ptr(&v.vfs) as usize);
        if ptr == self.vfs_source {
            return false;
        }
        self.vfs_source = ptr;
        self.cached_materials.clear();

        for kind in DecalKind::ALL {
            let mat = build_decal_material(kind, vfs, Some(images), materials);
            self.cached_materials.insert(kind, mat.clone());
            match kind {
                DecalKind::BulletHole => self.bullet_hole_mat = mat,
                DecalKind::BulletHoleMetal => self.bullet_hole_metal_mat = mat,
                DecalKind::ScorchMark => self.scorch_mark_mat = mat,
                DecalKind::Footprint => self.footprint_mat = mat,
                DecalKind::Blood => self.blood_mat = mat,
            }
        }
        true
    }
}

/// Converts stock opaque luminance-masked decal textures (e.g. `burn_med_mrk.jpg` and
/// `shadow_foot.jpg`, which stock Q3/W:ET shaders blend via `GL_ZERO GL_ONE_MINUS_SRC_COLOR`)
/// into proper alpha-blended RGBA decals. Alpha-bearing TGA decals are left untouched.
pub fn prepare_decal_rgba(rgba: &mut RgbaImage, kind: DecalKind) {
    let has_alpha = rgba.pixels().any(|p| p[3] < 250);
    if has_alpha {
        return;
    }
    let tint: [u8; 3] = match kind {
        DecalKind::BulletHole => [22, 22, 24],
        DecalKind::BulletHoleMetal => [48, 52, 56],
        DecalKind::ScorchMark => [14, 12, 10],
        DecalKind::Footprint => [36, 32, 28],
        DecalKind::Blood => [128, 12, 12],
    };
    for pixel in rgba.pixels_mut() {
        let lum = ((u16::from(pixel[0]) * 77
            + u16::from(pixel[1]) * 150
            + u16::from(pixel[2]) * 29)
            >> 8) as u8;
        pixel.0 = [tint[0], tint[1], tint[2], lum];
    }
}

/// Builds a clean alpha-masked procedural fallback texture for `kind` so decals never render
/// as solid flat colored squares when VFS art is absent.
#[must_use]
pub fn procedural_decal_image(kind: DecalKind) -> Image {
    const SIZE: u32 = 32;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let angle = dy.atan2(dx);
            let px = match kind {
                DecalKind::BulletHole => {
                    let rim_jitter = 0.08 * (angle * 7.0).sin() + 0.05 * (angle * 13.0).cos();
                    let eff_r = r + rim_jitter;
                    if eff_r > 0.82 {
                        [0, 0, 0, 0]
                    } else if eff_r < 0.42 {
                        [14, 14, 16, 240]
                    } else {
                        let t = ((0.82 - eff_r) / 0.40).clamp(0.0, 1.0);
                        [54, 52, 50, (t * 200.0) as u8]
                    }
                }
                DecalKind::BulletHoleMetal => {
                    let rim_jitter = 0.05 * (angle * 9.0).cos();
                    let eff_r = r + rim_jitter;
                    if eff_r > 0.78 {
                        [0, 0, 0, 0]
                    } else if eff_r < 0.36 {
                        [10, 12, 14, 245]
                    } else {
                        let t = ((0.78 - eff_r) / 0.42).clamp(0.0, 1.0);
                        [130, 136, 144, (t * 210.0) as u8]
                    }
                }
                DecalKind::ScorchMark => {
                    let wobble = 0.08 * (angle * 5.0).sin();
                    let eff_r = (r + wobble).clamp(0.0, 1.0);
                    let falloff = (1.0 - eff_r * eff_r).max(0.0).powi(2);
                    [16, 14, 12, (falloff * 225.0) as u8]
                }
                DecalKind::Footprint => {
                    // Elongated boot silhouette (heel + forefoot).
                    let heel = ((dx * 2.3).powi(2) + ((dy + 0.42) * 3.0).powi(2)).sqrt();
                    let sole = ((dx * 2.0).powi(2) + ((dy - 0.25) * 2.2).powi(2)).sqrt();
                    let d = heel.min(sole);
                    if d > 0.95 {
                        [0, 0, 0, 0]
                    } else {
                        let a = ((0.95 - d) / 0.35).clamp(0.0, 1.0);
                        [44, 38, 34, (a * 155.0) as u8]
                    }
                }
                DecalKind::Blood => {
                    let splat = 0.14 * (angle * 6.0).sin() + 0.08 * (angle * 11.0).cos();
                    let eff_r = r + splat;
                    if eff_r > 0.88 {
                        [0, 0, 0, 0]
                    } else {
                        let a = ((0.88 - eff_r) / 0.32).clamp(0.0, 1.0);
                        [132, 10, 10, (a * 228.0) as u8]
                    }
                }
            };
            data.extend_from_slice(&px);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        // GPU-only: decal textures are never read back on the CPU after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

fn load_vfs_decal_texture(
    kind: DecalKind,
    vfs: &MapVfsResource,
    images: &mut Assets<Image>,
) -> Option<Handle<Image>> {
    for candidate in kind.vfs_candidates() {
        let Some(resolved) = resolve_image_path(candidate, |p| vfs.vfs.exists(p)) else {
            continue;
        };
        let Ok(bytes) = vfs.vfs.read_bytes(&resolved) else {
            continue;
        };
        let Some(mut rgba) = decode_rgba(&bytes, &resolved) else {
            continue;
        };
        prepare_decal_rgba(&mut rgba, kind);
        let width = rgba.width().max(1);
        let height = rgba.height().max(1);
        let mut image = Image::new(
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            rgba.into_raw(),
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::linear();
        return Some(images.add(image));
    }
    None
}

fn build_decal_material(
    kind: DecalKind,
    vfs: Option<&MapVfsResource>,
    images: Option<&mut Assets<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    let texture = images.map(|imgs| {
        vfs.and_then(|v| load_vfs_decal_texture(kind, v, imgs))
            .unwrap_or_else(|| imgs.add(procedural_decal_image(kind)))
    });
    let (base_color, perceptual_roughness, metallic) = match kind {
        DecalKind::BulletHole => (Color::srgba(1.0, 1.0, 1.0, 0.94), 0.95, 0.0),
        DecalKind::BulletHoleMetal => (Color::srgba(1.0, 1.0, 1.0, 0.95), 0.45, 0.65),
        DecalKind::ScorchMark => (Color::srgba(1.0, 1.0, 1.0, 0.90), 0.98, 0.0),
        DecalKind::Footprint => (Color::srgba(1.0, 1.0, 1.0, 0.62), 0.90, 0.0),
        DecalKind::Blood => (Color::srgba(1.0, 1.0, 1.0, 0.90), 0.35, 0.0),
    };
    materials.add(StandardMaterial {
        base_color,
        base_color_texture: texture,
        perceptual_roughness,
        metallic,
        alpha_mode: AlphaMode::Blend,
        ..default()
    })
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

/// Startup system creating the shared decal quad mesh and cached textured decal materials.
pub fn init_decal_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
    vfs: Option<Res<MapVfsResource>>,
) {
    let quad_mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)));
    let vfs_ref = vfs.as_deref();
    let vfs_source = vfs_ref.map(|v| Arc::as_ptr(&v.vfs) as usize);

    let mut cached_materials = HashMap::with_capacity(DecalKind::ALL.len());
    for kind in DecalKind::ALL {
        let mat = build_decal_material(kind, vfs_ref, images.as_deref_mut(), &mut materials);
        cached_materials.insert(kind, mat);
    }

    let bullet_hole_mat = cached_materials[&DecalKind::BulletHole].clone();
    let bullet_hole_metal_mat = cached_materials[&DecalKind::BulletHoleMetal].clone();
    let scorch_mark_mat = cached_materials[&DecalKind::ScorchMark].clone();
    let footprint_mat = cached_materials[&DecalKind::Footprint].clone();
    let blood_mat = cached_materials[&DecalKind::Blood].clone();

    commands.insert_resource(DecalAssets {
        quad_mesh,
        bullet_hole_mat,
        bullet_hole_metal_mat,
        scorch_mark_mat,
        footprint_mat,
        blood_mat,
        vfs_source,
        cached_materials,
    });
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
    time: Res<Time>,
    mut events: MessageReader<SpawnDecalEvent>,
    mut pool: ResMut<DecalPool>,
    mut assets: Option<ResMut<DecalAssets>>,
    vfs: Option<Res<MapVfsResource>>,
    mut images: Option<ResMut<Assets<Image>>>,
    mut materials: Option<ResMut<Assets<StandardMaterial>>>,
    gore: Option<Res<GoreSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut decals: Query<(
        &mut Transform,
        &mut Visibility,
        &mut MeshMaterial3d<StandardMaterial>,
        &mut PvsCluster,
        &mut PooledDecal,
    )>,
) {
    let Some(assets) = assets.as_deref_mut() else {
        events.clear();
        return;
    };
    if let (Some(imgs), Some(mats)) = (images.as_deref_mut(), materials.as_deref_mut()) {
        assets.sync_vfs(vfs.as_deref(), imgs, mats);
    }
    let gore = gore.map(|g| *g).unwrap_or_default();
    let now = time.elapsed_secs_f64();
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    // Decals spawned during this run: their spawn commands are still deferred, so the query
    // cannot see them yet; same-frame reuse overwrites their (identical) components instead.
    let mut spawned_this_run: Vec<Entity> = Vec::new();

    for event in events.read() {
        let Some(lifetime) = gore.decal_lifetime_secs(event.kind) else {
            continue;
        };
        let slot_index = pool.write_cursor();
        let transform = compute_decal_transform(event.pos, event.normal, event.radius, slot_index);
        let mat = assets.material_for(event.kind);
        // Cluster `-1` (no BSP loaded) is always PVS-visible, matching an unculled decal while
        // keeping the component (and therefore the archetype) stable.
        let cluster = bsp.map_or(-1, |map| {
            map.point_cluster(bevy_to_et_pos(transform.translation))
        });
        let pvs = PvsCluster::single(cluster);

        let reuse_candidate = pool
            .get(slot_index)
            .and_then(|s| s.entity)
            .or_else(|| pool.pop_free_entity());

        let entity = match reuse_candidate {
            Some(reused) => {
                if let Ok((mut tf, mut vis, mut mat_handle, mut existing_pvs, mut state)) =
                    decals.get_mut(reused)
                {
                    *tf = transform;
                    vis.set_if_neq(Visibility::Inherited);
                    if mat_handle.0 != mat {
                        mat_handle.0 = mat;
                    }
                    // Always written so change detection flags the recycled decal for
                    // `Changed<PvsCluster>`-driven PVS updates; never removed/re-inserted.
                    *existing_pvs = pvs;
                    state.set_if_neq(PooledDecal { active: true });
                    reused
                } else if spawned_this_run.contains(&reused) {
                    commands.entity(reused).insert((
                        MeshMaterial3d(mat),
                        transform,
                        Visibility::Inherited,
                        pvs,
                        PooledDecal { active: true },
                    ));
                    reused
                } else {
                    commands.entity(reused).try_despawn();
                    let fresh = spawn_decal_entity(&mut commands, assets, mat, transform, pvs);
                    spawned_this_run.push(fresh);
                    fresh
                }
            }
            None => {
                let fresh = spawn_decal_entity(&mut commands, assets, mat, transform, pvs);
                spawned_this_run.push(fresh);
                fresh
            }
        };

        let (_, evicted) = pool.push_with_expiry(
            event.pos,
            event.normal,
            event.radius,
            event.kind,
            Some(entity),
            Some(now + f64::from(lifetime)),
        );
        if let Some(old) = evicted
            && let Some(old_entity) = old.entity
            && old_entity != entity
        {
            if let Ok((_, mut vis, _, _, mut state)) = decals.get_mut(old_entity) {
                vis.set_if_neq(Visibility::Hidden);
                state.set_if_neq(PooledDecal { active: false });
                pool.push_free_entity(old_entity);
            } else if spawned_this_run.contains(&old_entity) {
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

/// Spawns a decal quad with its complete, archetype-stable component set.
fn spawn_decal_entity(
    commands: &mut Commands,
    assets: &DecalAssets,
    mat: Handle<StandardMaterial>,
    transform: Transform,
    pvs: PvsCluster,
) -> Entity {
    commands
        .spawn((
            Mesh3d(assets.quad_mesh.clone()),
            MeshMaterial3d(mat),
            transform,
            Visibility::Inherited,
            NotShadowCaster,
            pvs,
            PooledDecal { active: true },
        ))
        .id()
}

/// Hides and recycles decals past their `cg_markTime` / `cg_bloodTime` lifetime and clears
/// [`DecalPool`] automatically on map changes (`LoadMapRequest` or [`LoadedMapAssets`] transitions).
#[allow(clippy::too_many_arguments)]
pub fn expire_decals(
    mut commands: Commands,
    time: Res<Time>,
    mut pool: ResMut<DecalPool>,
    map_requests: Option<Res<Messages<LoadMapRequest>>>,
    mut map_req_cursor: Local<MessageCursor<LoadMapRequest>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut last_map_bsp: Local<Option<usize>>,
    mut decal_vis: Query<(&mut Visibility, &mut PooledDecal)>,
) {
    let mut map_changed = false;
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

    if pool.is_empty() {
        return;
    }

    for slot in pool.expire(time.elapsed_secs_f64()) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decals_expire_after_their_lifetime() {
        let mut pool = DecalPool::new(4);
        let gore = GoreSettings {
            mark_time_ms: 5000,
            ..GoreSettings::default()
        };
        let life = f64::from(gore.decal_lifetime_secs(DecalKind::BulletHole).unwrap());
        pool.push_with_expiry(
            Vec3::ZERO,
            Vec3::Y,
            3.0,
            DecalKind::BulletHole,
            None,
            Some(life),
        );
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Footprint, None);
        assert!(pool.expire(4.99).is_empty());
        let removed = pool.expire(5.0);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].kind, DecalKind::BulletHole);
        assert_eq!(pool.len(), 1);
        // Expired slots no longer count as live decals.
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
        pool.push(Vec3::ONE, Vec3::Y, 3.0, DecalKind::Blood, None);
        assert_eq!(pool.len(), 3);
    }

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

    #[test]
    fn decal_assets_cache_textured_alpha_materials_per_kind() {
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_systems(Startup, init_decal_assets);
        app.update();

        let assets = app.world().resource::<DecalAssets>();
        assert_eq!(assets.cached_material_count(), DecalKind::ALL.len());
        let materials = app.world().resource::<Assets<StandardMaterial>>();
        let images = app.world().resource::<Assets<Image>>();

        for kind in DecalKind::ALL {
            let h1 = assets.material_for(kind);
            let h2 = assets.material_for(kind);
            assert_eq!(h1, h2, "material handle for {kind:?} must be cached");
            let mat = materials.get(&h1).expect("material exists");
            assert_eq!(mat.alpha_mode, AlphaMode::Blend);
            let tex_handle = mat
                .base_color_texture
                .as_ref()
                .expect("decal must carry an alpha-masked texture, not a solid square");
            let img = images.get(tex_handle).expect("texture image exists");
            let data = img.data.as_ref().expect("image pixel buffer");
            // Corner pixel (0, 0) must be transparent so the quad never renders as a flat square.
            assert_eq!(data[3], 0, "corner pixel for {kind:?} must be transparent");
        }

        // Opaque luminance-masked JPEGs (e.g. burn_med_mrk.jpg) convert luminance into alpha.
        let mut jpg = RgbaImage::from_fn(2, 2, |x, _| {
            if x == 0 {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([240, 240, 240, 255])
            }
        });
        prepare_decal_rgba(&mut jpg, DecalKind::ScorchMark);
        assert_eq!(jpg.get_pixel(0, 0)[3], 0);
        assert!(jpg.get_pixel(1, 0)[3] > 200);
    }

    #[derive(Resource, Default)]
    struct PvsChurn {
        added: usize,
        removed: usize,
    }

    fn count_pvs_churn(
        added: Query<(), Added<PvsCluster>>,
        mut removed: RemovedComponents<PvsCluster>,
        mut churn: ResMut<PvsChurn>,
    ) {
        churn.added += added.iter().count();
        churn.removed += removed.read().count();
    }

    /// Stand-in for `pvs_visibility_system` re-showing every PVS-visible batch.
    fn force_pvs_visible(mut q: Query<&mut Visibility, With<PvsCluster>>) {
        for mut vis in &mut q {
            vis.set_if_neq(Visibility::Inherited);
        }
    }

    fn setup_decal_pool_app(capacity: usize) -> App {
        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(DecalPool::new(capacity))
            .insert_resource(GoreSettings {
                mark_time_ms: 1000,
                ..GoreSettings::default()
            })
            .init_resource::<PvsChurn>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Startup, init_decal_assets)
            .add_systems(
                Update,
                (
                    count_pvs_churn,
                    handle_spawn_decal_events,
                    expire_decals,
                    force_pvs_visible,
                    hide_inactive_decals,
                )
                    .chain(),
            );
        app.update();
        app
    }

    fn write_decals(app: &mut App, count: usize) {
        let mut messages = app.world_mut().resource_mut::<Messages<SpawnDecalEvent>>();
        for i in 0..count {
            messages.write(SpawnDecalEvent {
                pos: Vec3::new(i as f32 * 8.0, 0.0, 0.0),
                normal: Vec3::Y,
                radius: 3.0,
                kind: DecalKind::BulletHole,
            });
        }
    }

    fn decal_entities(app: &mut App) -> Vec<(Entity, PooledDecal, Visibility, bool)> {
        let mut q = app
            .world_mut()
            .query::<(Entity, &PooledDecal, &Visibility, Option<&PvsCluster>)>();
        q.iter(app.world())
            .map(|(e, state, vis, pvs)| (e, *state, *vis, pvs.is_some()))
            .collect()
    }

    #[test]
    fn pooled_decal_reuse_never_churns_pvs_cluster() {
        let mut app = setup_decal_pool_app(4);
        write_decals(&mut app, 4);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<PvsChurn>().added, 4);

        // Ring wrap reuses the four pooled entities in place for many more gunshots.
        for _ in 0..5 {
            write_decals(&mut app, 3);
            app.update();
        }
        app.update();
        let churn = app.world().resource::<PvsChurn>();
        assert_eq!(churn.added, 4, "pooled reuse must not re-add PvsCluster");
        assert_eq!(churn.removed, 0, "pooled reuse must not remove PvsCluster");
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        let all_active = decals.iter().all(|(_, s, _, pvs)| s.active && *pvs);
        assert!(all_active);

        // Expired decals stay hidden with PvsCluster attached even after a PVS re-show.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(2));
        app.update();
        app.update();
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        assert!(app.world().resource::<DecalPool>().is_empty());
        for (_, state, vis, has_pvs) in &decals {
            assert!(!state.active);
            assert_eq!(*vis, Visibility::Hidden);
            assert!(*has_pvs);
        }

        // Re-activating idle pooled decals still avoids any PvsCluster churn.
        write_decals(&mut app, 2);
        app.update();
        app.update();
        let churn = app.world().resource::<PvsChurn>();
        assert_eq!((churn.added, churn.removed), (4, 0));
        let decals = decal_entities(&mut app);
        assert_eq!(decals.len(), 4);
        assert_eq!(decals.iter().filter(|(_, s, _, _)| s.active).count(), 2);
        let idle_hidden = decals
            .iter()
            .all(|(_, s, vis, _)| s.active || *vis == Visibility::Hidden);
        assert!(idle_hidden);
    }

    #[test]
    fn same_frame_decal_wrap_reuses_pending_entities_without_respawn() {
        let mut app = setup_decal_pool_app(2);
        // Five decals in one frame wrap a two-slot ring before any spawn command is applied.
        write_decals(&mut app, 5);
        app.update();
        app.update();
        let decals = decal_entities(&mut app);
        assert_eq!(
            decals.len(),
            2,
            "same-frame wrap must not spawn extra decals"
        );
        let all_live = decals
            .iter()
            .all(|(_, s, vis, pvs)| s.active && *vis == Visibility::Inherited && *pvs);
        assert!(all_live);
        assert_eq!(app.world().resource::<PvsChurn>().added, 2);
        assert_eq!(app.world().resource::<DecalPool>().len(), 2);
    }

    #[test]
    fn decals_clear_across_map_transitions() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<DecalPool>()
            .init_resource::<GoreSettings>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<LoadMapRequest>()
            .add_systems(Startup, init_decal_assets)
            .add_systems(Update, (handle_spawn_decal_events, expire_decals).chain());

        app.update();
        app.world_mut()
            .resource_mut::<Messages<SpawnDecalEvent>>()
            .write(SpawnDecalEvent {
                pos: Vec3::new(10.0, 2.0, -5.0),
                normal: Vec3::Y,
                radius: 4.0,
                kind: DecalKind::BulletHoleMetal,
            });
        app.update();

        assert_eq!(app.world().resource::<DecalPool>().len(), 1);
        let decal_entity = app
            .world()
            .resource::<DecalPool>()
            .get(0)
            .and_then(|s| s.entity)
            .expect("spawned decal entity");
        assert!(app.world().get_entity(decal_entity).is_ok());

        // Switching maps via LoadMapRequest clears the pool and despawns old decal entities.
        app.world_mut()
            .resource_mut::<Messages<LoadMapRequest>>()
            .write(LoadMapRequest::new("goldrush"));
        app.update();

        assert!(app.world().resource::<DecalPool>().is_empty());
        assert!(app.world().get_entity(decal_entity).is_err());
    }
}
