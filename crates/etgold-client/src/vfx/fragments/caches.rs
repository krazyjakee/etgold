//! Per-VFS model caches, lost-hat ring cap, and fragment ECS marker components.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_vfs::Vfs;

use crate::render::lighting::multiply_srgb_colors;
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx};
use crate::render::weapons::{ModelParts, WeaponAssetCache};
use crate::vfx::particles::{BrassModel, VfxEntityRing};

/// Deep dark-crimson blood grading applied to VFS-loaded gib models (`models/gibs/*.md3` / `.mdc`)
/// so pale pinkish stock textures (e.g. ET:Legacy `gibs.jpg`) read as dark, blood-drenched,
/// scorched stumps instead of bright pink under Bevy's PBR lighting.
pub const GIB_VFS_BLOOD_TINT: Color = Color::srgb(0.44, 0.14, 0.12);

/// Clones the materials in `parts` and grades them with [`GIB_VFS_BLOOD_TINT`] plus low
/// dielectric reflectance so VFS gib models never mutate shared templates and never wash out pink
/// in direct sunlight.
pub(crate) fn darken_gib_model_parts(
    parts: &ModelParts,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> ModelParts {
    let graded = parts
        .iter()
        .map(|(mesh, material)| {
            let next_mat = match material {
                ModelMaterial::Standard(h) => {
                    if let Some(mut mat) = ctx.materials.get(h).cloned() {
                        mat.base_color = multiply_srgb_colors(mat.base_color, GIB_VFS_BLOOD_TINT);
                        mat.perceptual_roughness = mat.perceptual_roughness.max(0.80);
                        mat.reflectance = mat.reflectance.min(0.05);
                        ModelMaterial::Standard(ctx.materials.add(mat))
                    } else {
                        material.clone()
                    }
                }
                ModelMaterial::Enhanced(h) => {
                    if let Some(mut mat) = ctx.q3_materials.get(h).cloned() {
                        mat.base.base_color =
                            multiply_srgb_colors(mat.base.base_color, GIB_VFS_BLOOD_TINT);
                        mat.base.perceptual_roughness = mat.base.perceptual_roughness.max(0.80);
                        mat.base.reflectance = mat.base.reflectance.min(0.05);
                        let new_h = ctx.q3_materials.add(mat);
                        ctx.material_animations.clone_entry(h, &new_h);
                        ModelMaterial::Enhanced(new_h)
                    } else {
                        material.clone()
                    }
                }
            };
            (mesh.clone(), next_mat)
        })
        .collect();
    Arc::new(graded)
}

/// Concurrent flying helmet cap (`CG_LoseHat` from `EV_LOSE_HAT` / `CG_GibPlayer`).
pub const MAX_LOST_HATS: usize = 16;

/// Stock ET:Legacy / W:ET gib model paths matching `body.gibs` (`models/gibs/*.mdc`, resolved via
/// `.md3` -> `.mdc` fallback in [`FragmentModel`]), used when a gibbed player's rig has already
/// been removed from the scene or its character definition carries no `.gibs` list.
pub const STOCK_GIB_MODELS: [&str; 9] = [
    "models/gibs/foot.md3",
    "models/gibs/foot.md3",
    "models/gibs/leg.md3",
    "models/gibs/leg.md3",
    "models/gibs/abdomen.md3",
    "models/gibs/intestine.md3",
    "models/gibs/forearm.md3",
    "models/gibs/forearm.md3",
    "models/gibs/skull.md3",
];

/// Cached frame-0 mesh/material parts for the three [`BrassModel`] variants, synced once per
/// mounted VFS so ejected shell casings spawn directly with their final render components instead
/// of going through [`FragmentModel`] placeholder replacement.
#[derive(Resource, Default, Clone)]
pub struct BrassModelCache {
    vfs_id: usize,
    parts: [Option<ModelParts>; 3],
}

impl BrassModelCache {
    /// Mounted VFS identity that populated this cache (`0` when unpopulated).
    #[must_use]
    pub const fn vfs_id(&self) -> usize {
        self.vfs_id
    }

    /// Returns `true` when `vfs` differs from the VFS that populated this cache.
    #[must_use]
    pub fn needs_sync(&self, vfs: &Arc<Vfs>) -> bool {
        Arc::as_ptr(vfs) as usize != self.vfs_id
    }

    /// Clears all cached brass model parts (e.g. when the VFS unmounts).
    pub fn clear(&mut self) {
        self.vfs_id = 0;
        self.parts = [None, None, None];
    }

    /// Loads and caches frame-0 [`ModelParts`] for every [`BrassModel`] variant from `vfs`.
    pub fn sync(
        &mut self,
        vfs: &Arc<Vfs>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) {
        self.vfs_id = Arc::as_ptr(vfs) as usize;
        for model in BrassModel::ALL {
            self.parts[model.index()] = cache.static_parts(model.model_path(), None, ctx);
        }
    }

    /// Returns the cached frame-0 [`ModelParts`] for `model`, or `None` when unavailable.
    #[must_use]
    pub fn parts(&self, model: BrassModel) -> Option<&ModelParts> {
        self.parts[model.index()].as_ref()
    }
}

/// Cached frame-0 mesh/material parts for gib models ([`STOCK_GIB_MODELS`] plus any custom
/// character `.gibs` paths cached on first resolution), synced once per mounted VFS so gib chunks
/// spawn directly with their final render components instead of spawning placeholder
/// `(Mesh3d, MeshMaterial3d)` and migrating archetypes in [`super::attach_fragment_models_system`].
#[derive(Resource, Default, Clone)]
pub struct GibModelCache {
    vfs_id: usize,
    parts: HashMap<String, Option<ModelParts>>,
}

impl GibModelCache {
    /// Mounted VFS identity that populated this cache (`0` when unpopulated).
    #[must_use]
    pub const fn vfs_id(&self) -> usize {
        self.vfs_id
    }

    /// Returns `true` when `vfs` differs from the VFS that populated this cache.
    #[must_use]
    pub fn needs_sync(&self, vfs: &Arc<Vfs>) -> bool {
        Arc::as_ptr(vfs) as usize != self.vfs_id
    }

    /// Clears all cached gib model parts (e.g. when the VFS unmounts).
    pub fn clear(&mut self) {
        self.vfs_id = 0;
        self.parts.clear();
    }

    /// Loads and caches frame-0 [`ModelParts`] for every unique path in [`STOCK_GIB_MODELS`].
    pub fn sync(
        &mut self,
        vfs: &Arc<Vfs>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) {
        self.vfs_id = Arc::as_ptr(vfs) as usize;
        self.parts.clear();
        for path in STOCK_GIB_MODELS {
            let key = path.to_ascii_lowercase();
            self.parts.entry(key).or_insert_with(|| {
                cache
                    .static_parts(path, None, ctx)
                    .map(|parts| darken_gib_model_parts(&parts, ctx))
            });
        }
    }

    /// Records a resolved (or confirmed-missing) gib model entry under `path`.
    pub fn insert(&mut self, path: &str, parts: Option<ModelParts>) {
        self.parts.insert(path.to_ascii_lowercase(), parts);
    }

    /// Looks up `path` in the cache:
    /// - `Some(Some(parts))` when the model is cached and available,
    /// - `Some(None)` when the model was already probed for this VFS and found missing,
    /// - `None` when `path` has not been cached yet.
    #[must_use]
    pub fn lookup(&self, path: &str) -> Option<Option<&ModelParts>> {
        if let Some(entry) = self.parts.get(path) {
            return Some(entry.as_ref());
        }
        if path.bytes().any(|b| b.is_ascii_uppercase()) {
            return self
                .parts
                .get(&path.to_ascii_lowercase())
                .map(Option::as_ref);
        }
        None
    }

    /// Returns the cached frame-0 [`ModelParts`] for `path`, or `None` when uncached or missing.
    #[must_use]
    pub fn parts(&self, path: &str) -> Option<&ModelParts> {
        self.lookup(path).flatten()
    }
}

/// Fixed-cap FIFO ring bounding live flying helmets (`CG_LoseHat`) spawned by
/// [`super::spawn_lost_hats_system`] and [`super::spawn_player_gibs_system`].
#[derive(Resource, Debug, Clone)]
pub struct LostHatRing {
    pub ring: VfxEntityRing,
    last_reset_epoch: Option<u64>,
}

impl Default for LostHatRing {
    fn default() -> Self {
        Self {
            ring: VfxEntityRing::new(MAX_LOST_HATS),
            last_reset_epoch: None,
        }
    }
}

impl LostHatRing {
    /// Tracks `entity` and returns the evicted oldest helmet entity when the ring is full.
    pub fn push(&mut self, entity: Entity) -> Option<Entity> {
        self.ring.push(entity)
    }

    /// Drops references to helmets that already expired on their own.
    pub fn retain_alive(&mut self, alive: impl FnMut(Entity) -> bool) {
        self.ring.retain_alive(alive);
    }

    /// Removes and returns all tracked helmets.
    pub fn drain(&mut self) -> Vec<Entity> {
        self.ring.drain()
    }

    /// Drains all tracked helmets at most once per presentation clock `epoch`.
    pub fn drain_on_epoch(&mut self, epoch: u64) -> Vec<Entity> {
        if self.last_reset_epoch == Some(epoch) {
            return Vec::new();
        }
        self.last_reset_epoch = Some(epoch);
        self.ring.drain()
    }
}

/// A vertex model drawn in place of a fragment's placeholder mesh.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct FragmentModel {
    /// Model path (`.md3`, falling back to `.mdc`).
    pub path: String,
    /// Optional `.skin` path.
    pub skin: Option<String>,
}

/// The [`FragmentModel`] was resolved (loaded and attached, or found missing).
#[derive(Component, Debug, Clone, Copy)]
pub struct FragmentModelResolved;

/// Linearly fades a fragment's meshes out over its final `fade_secs` seconds
/// (`re->fadeStartTime = le->endTime - 1000; re->fadeEndTime = le->endTime`).
#[derive(Component, Debug, Clone, Copy)]
pub struct FragmentFade {
    /// Duration of the shrink-out before expiration (seconds).
    pub fade_secs: f32,
    /// Captured initial transform scale before shrink-out begins.
    pub(super) base_scale: Option<Vec3>,
}

impl FragmentFade {
    /// Creates a shrink-out controller over the final `fade_secs` seconds of an `EphemeralVfx`.
    #[must_use]
    pub const fn new(fade_secs: f32) -> Self {
        Self {
            fade_secs,
            base_scale: None,
        }
    }
}
