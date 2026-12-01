//! Shared decal quad mesh and cached per-kind / per-fade-bucket decal materials.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;

use super::images::{
    load_vfs_decal_texture, load_vfs_image_candidate, procedural_blood_decal_image,
    procedural_decal_image,
};
use super::{DecalKind, FADE_BUCKET_COUNT, FADE_BUCKETS};
use crate::render::MapVfsResource;

/// Stock W:ET blood splatter decal variants (`sprites/blood_dot1..5`), loaded as a set so
/// consecutive flesh impacts vary organically instead of repeating a single stamp.
pub const BLOOD_VFS_VARIANTS: [&str; 5] = [
    "sprites/blood_dot1",
    "sprites/blood_dot2",
    "sprites/blood_dot3",
    "sprites/blood_dot4",
    "sprites/blood_dot5",
];

/// Fallback stock W:ET blood mark variants (`models/weaphits/blood201..205`).
const BLOOD_VFS_FALLBACK_VARIANTS: [&str; 5] = [
    "models/weaphits/blood201",
    "models/weaphits/blood202",
    "models/weaphits/blood203",
    "models/weaphits/blood204",
    "models/weaphits/blood205",
];

/// Number of distinct procedural blood splatter variants generated when VFS art is absent.
pub(super) const PROCEDURAL_BLOOD_VARIANTS: usize = 4;

/// Shared unit quad mesh and cached per-kind textured [`StandardMaterial`] handles for decals.
#[derive(Resource, Clone)]
pub struct DecalAssets {
    pub quad_mesh: Handle<Mesh>,
    blood_variants: Vec<Handle<StandardMaterial>>,
    blood_fade_variants: Vec<[Handle<StandardMaterial>; FADE_BUCKET_COUNT]>,
    vfs_source: Option<usize>,
    cached_materials: HashMap<DecalKind, Handle<StandardMaterial>>,
    cached_fade_materials: HashMap<DecalKind, [Handle<StandardMaterial>; FADE_BUCKET_COUNT]>,
}

impl DecalAssets {
    /// Builds the per-kind textured materials (and their fade buckets) from `vfs`, falling back
    /// to procedural textures for missing art (or untextured materials without `images`).
    fn build(
        quad_mesh: Handle<Mesh>,
        vfs: Option<&MapVfsResource>,
        mut images: Option<&mut Assets<Image>>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Self {
        let blood_variants = build_blood_decal_materials(vfs, images.as_deref_mut(), materials);
        let blood_fade_variants: Vec<_> = blood_variants
            .iter()
            .map(|h| build_fade_material_buckets(h.clone(), materials))
            .collect();

        let mut cached_materials = HashMap::with_capacity(DecalKind::ALL.len());
        let mut cached_fade_materials = HashMap::with_capacity(DecalKind::ALL.len());
        for kind in DecalKind::ALL {
            let (mat, fade_buckets) = if kind == DecalKind::Blood {
                (blood_variants[0].clone(), blood_fade_variants[0].clone())
            } else {
                let mat = build_decal_material(kind, vfs, images.as_deref_mut(), materials);
                let buckets = build_fade_material_buckets(mat.clone(), materials);
                (mat, buckets)
            };
            cached_materials.insert(kind, mat);
            cached_fade_materials.insert(kind, fade_buckets);
        }

        Self {
            quad_mesh,
            blood_variants,
            blood_fade_variants,
            vfs_source: vfs.map(|v| Arc::as_ptr(&v.vfs) as usize),
            cached_materials,
            cached_fade_materials,
        }
    }

    /// Returns the cached textured material handle for `kind`.
    #[must_use]
    pub fn material_for(&self, kind: DecalKind) -> Handle<StandardMaterial> {
        self.cached_materials
            .get(&kind)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns a deterministic material variant for `(kind, slot_index)` so repeated blood
    /// splatters cycle through distinct textures instead of stamping one identical shape.
    #[must_use]
    pub fn material_for_slot(
        &self,
        kind: DecalKind,
        slot_index: usize,
    ) -> Handle<StandardMaterial> {
        if kind == DecalKind::Blood && !self.blood_variants.is_empty() {
            return self.blood_variants[slot_index % self.blood_variants.len()].clone();
        }
        self.material_for(kind)
    }

    /// Returns the cached quantized-alpha material handle for `(kind, slot_index)` at fade
    /// `bucket` (`0` = transparent, [`FADE_BUCKETS`] = full base opacity, `#371`).
    #[must_use]
    pub fn faded_material_for_slot(
        &self,
        kind: DecalKind,
        slot_index: usize,
        bucket: u8,
    ) -> Handle<StandardMaterial> {
        let idx = usize::from(bucket.min(FADE_BUCKETS));
        if idx == FADE_BUCKETS as usize {
            return self.material_for_slot(kind, slot_index);
        }
        if kind == DecalKind::Blood && !self.blood_fade_variants.is_empty() {
            return self.blood_fade_variants[slot_index % self.blood_fade_variants.len()][idx]
                .clone();
        }
        if let Some(buckets) = self.cached_fade_materials.get(&kind) {
            return buckets[idx].clone();
        }
        self.material_for_slot(kind, slot_index)
    }

    /// Number of cached per-kind decal materials.
    #[cfg(test)]
    #[must_use]
    pub fn cached_material_count(&self) -> usize {
        self.cached_materials.len()
    }

    /// Number of cached blood splatter material variants (`>= 1`).
    #[cfg(test)]
    #[must_use]
    pub fn blood_variant_count(&self) -> usize {
        self.blood_variants.len()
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
        *self = Self::build(self.quad_mesh.clone(), vfs, Some(images), materials);
        true
    }
}

/// Allocates `FADE_BUCKETS` quantized-alpha clones of `base_handle` (bucket `FADE_BUCKETS` reuses
/// `base_handle` directly), sharing its `base_color_texture` so `fade_decals` swaps materials
/// without touching GPU mesh buffers (#371).
fn build_fade_material_buckets(
    base_handle: Handle<StandardMaterial>,
    materials: &mut Assets<StandardMaterial>,
) -> [Handle<StandardMaterial>; FADE_BUCKET_COUNT] {
    let template = materials.get(&base_handle).cloned();
    let base_srgba = template
        .as_ref()
        .map_or(Srgba::WHITE, |m| m.base_color.to_srgba());
    std::array::from_fn(|bucket| {
        if bucket == FADE_BUCKETS as usize {
            base_handle.clone()
        } else if let Some(mut mat) = template.clone() {
            let scale = bucket as f32 / f32::from(FADE_BUCKETS);
            mat.base_color = Color::Srgba(base_srgba.with_alpha(base_srgba.alpha * scale));
            materials.add(mat)
        } else {
            base_handle.clone()
        }
    })
}

fn build_blood_material_from_texture(
    texture: Option<Handle<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    materials.add(StandardMaterial {
        base_color: Color::srgba(1.0, 1.0, 1.0, 0.94),
        base_color_texture: texture,
        // Matte dark crimson matching stock W:ET blood marks; glossy specular highlights on red
        // albedo read as shiny pink under directional/ambient PBR lighting.
        perceptual_roughness: 0.92,
        metallic: 0.0,
        reflectance: 0.08,
        alpha_mode: AlphaMode::Blend,
        ..default()
    })
}

fn build_blood_decal_materials(
    vfs: Option<&MapVfsResource>,
    images: Option<&mut Assets<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<Handle<StandardMaterial>> {
    let Some(imgs) = images else {
        return vec![build_blood_material_from_texture(None, materials)];
    };
    let mut out = Vec::new();
    if let Some(vfs) = vfs {
        for candidate in BLOOD_VFS_VARIANTS {
            if let Some(tex) = load_vfs_image_candidate(candidate, DecalKind::Blood, vfs, imgs) {
                out.push(build_blood_material_from_texture(Some(tex), materials));
            }
        }
        if out.is_empty() {
            for candidate in BLOOD_VFS_FALLBACK_VARIANTS {
                if let Some(tex) = load_vfs_image_candidate(candidate, DecalKind::Blood, vfs, imgs)
                {
                    out.push(build_blood_material_from_texture(Some(tex), materials));
                }
            }
        }
    }
    if out.is_empty() {
        for variant in 0..PROCEDURAL_BLOOD_VARIANTS {
            let tex = imgs.add(procedural_blood_decal_image(variant));
            out.push(build_blood_material_from_texture(Some(tex), materials));
        }
    }
    out
}

fn build_decal_material(
    kind: DecalKind,
    vfs: Option<&MapVfsResource>,
    images: Option<&mut Assets<Image>>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    if kind == DecalKind::Blood {
        let tex = images.map(|imgs| {
            vfs.and_then(|v| load_vfs_decal_texture(kind, v, imgs))
                .unwrap_or_else(|| imgs.add(procedural_blood_decal_image(0)))
        });
        return build_blood_material_from_texture(tex, materials);
    }
    let texture = images.map(|imgs| {
        vfs.and_then(|v| load_vfs_decal_texture(kind, v, imgs))
            .unwrap_or_else(|| imgs.add(procedural_decal_image(kind)))
    });
    let (base_color, perceptual_roughness, metallic) = match kind {
        DecalKind::BulletHole | DecalKind::BulletHoleWood => {
            (Color::srgba(1.0, 1.0, 1.0, 0.94), 0.95, 0.0)
        }
        DecalKind::BulletHoleMetal => (Color::srgba(1.0, 1.0, 1.0, 0.95), 0.45, 0.65),
        DecalKind::BulletHoleGlass => (Color::srgba(1.0, 1.0, 1.0, 0.9), 0.1, 0.0),
        DecalKind::ScorchMark => (Color::srgba(1.0, 1.0, 1.0, 0.90), 0.98, 0.0),
        DecalKind::Footprint => (Color::srgba(1.0, 1.0, 1.0, 0.62), 0.90, 0.0),
        DecalKind::Blood => unreachable!(),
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

/// Startup system creating the shared decal quad mesh and cached textured decal materials.
pub fn init_decal_assets(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: Option<ResMut<Assets<Image>>>,
    vfs: Option<Res<MapVfsResource>>,
) {
    let quad_mesh = meshes.add(Plane3d::new(Vec3::Y, Vec2::splat(0.5)));
    commands.insert_resource(DecalAssets::build(
        quad_mesh,
        vfs.as_deref(),
        images.as_deref_mut(),
        &mut materials,
    ));
}
