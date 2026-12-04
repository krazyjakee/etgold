//! O(1) incremental reverse index from `AssetId<Image>` to referencing materials.

use std::collections::{HashMap, HashSet};

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;

use crate::render::material::Q3EnhancedMaterial;

fn collect_q3_images(mat: &Q3EnhancedMaterial) -> ([AssetId<Image>; 8], usize) {
    let raw = [
        mat.base.base_color_texture.as_ref().map(Handle::id),
        mat.base.normal_map_texture.as_ref().map(Handle::id),
        mat.base.metallic_roughness_texture.as_ref().map(Handle::id),
        mat.base.occlusion_texture.as_ref().map(Handle::id),
        mat.extension.layer0_texture.as_ref().map(Handle::id),
        mat.extension.layer1_texture.as_ref().map(Handle::id),
        mat.extension.layer2_texture.as_ref().map(Handle::id),
        mat.extension.height_texture.as_ref().map(Handle::id),
    ];
    let mut out = [AssetId::default(); 8];
    let mut len = 0usize;
    for id in raw.into_iter().flatten() {
        if !out[..len].contains(&id) {
            out[len] = id;
            len += 1;
        }
    }
    (out, len)
}

fn collect_std_images(mat: &StandardMaterial) -> ([AssetId<Image>; 4], usize) {
    let raw = [
        mat.base_color_texture.as_ref().map(Handle::id),
        mat.normal_map_texture.as_ref().map(Handle::id),
        mat.metallic_roughness_texture.as_ref().map(Handle::id),
        mat.occlusion_texture.as_ref().map(Handle::id),
    ];
    let mut out = [AssetId::default(); 4];
    let mut len = 0usize;
    for id in raw.into_iter().flatten() {
        if !out[..len].contains(&id) {
            out[len] = id;
            len += 1;
        }
    }
    (out, len)
}

/// O(1) reverse index mapping `AssetId<Image>` -> referencing [`Q3EnhancedMaterial`] and
/// [`StandardMaterial`] asset IDs, kept incrementally in sync via [`AssetEvent`]s.
#[derive(Default)]
pub(super) struct ImageMaterialIndex {
    q3_initialized: bool,
    std_initialized: bool,
    image_to_q3: HashMap<AssetId<Image>, Vec<AssetId<Q3EnhancedMaterial>>>,
    q3_to_images: HashMap<AssetId<Q3EnhancedMaterial>, Vec<AssetId<Image>>>,
    image_to_std: HashMap<AssetId<Image>, Vec<AssetId<StandardMaterial>>>,
    std_to_images: HashMap<AssetId<StandardMaterial>, Vec<AssetId<Image>>>,
    dirty_q3: Vec<AssetId<Q3EnhancedMaterial>>,
    dirty_std: Vec<AssetId<StandardMaterial>>,
    seen_q3: HashSet<AssetId<Q3EnhancedMaterial>>,
    seen_std: HashSet<AssetId<StandardMaterial>>,
}

impl ImageMaterialIndex {
    fn upsert_q3(&mut self, mat_id: AssetId<Q3EnhancedMaterial>, mat: &Q3EnhancedMaterial) {
        let (buf, len) = collect_q3_images(mat);
        let new_slice = &buf[..len];
        if let Some(existing) = self.q3_to_images.get(&mat_id)
            && existing.as_slice() == new_slice
        {
            return;
        }
        self.remove_q3(mat_id);
        for &img_id in new_slice {
            self.image_to_q3.entry(img_id).or_default().push(mat_id);
        }
        self.q3_to_images.insert(mat_id, new_slice.to_vec());
    }

    fn remove_q3(&mut self, mat_id: AssetId<Q3EnhancedMaterial>) {
        let Some(old_imgs) = self.q3_to_images.remove(&mat_id) else {
            return;
        };
        for img_id in old_imgs {
            if let Some(mats) = self.image_to_q3.get_mut(&img_id) {
                if let Some(pos) = mats.iter().position(|&m| m == mat_id) {
                    mats.swap_remove(pos);
                }
                if mats.is_empty() {
                    self.image_to_q3.remove(&img_id);
                }
            }
        }
    }

    fn upsert_std(&mut self, mat_id: AssetId<StandardMaterial>, mat: &StandardMaterial) {
        let (buf, len) = collect_std_images(mat);
        let new_slice = &buf[..len];
        if let Some(existing) = self.std_to_images.get(&mat_id)
            && existing.as_slice() == new_slice
        {
            return;
        }
        self.remove_std(mat_id);
        for &img_id in new_slice {
            self.image_to_std.entry(img_id).or_default().push(mat_id);
        }
        self.std_to_images.insert(mat_id, new_slice.to_vec());
    }

    fn remove_std(&mut self, mat_id: AssetId<StandardMaterial>) {
        let Some(old_imgs) = self.std_to_images.remove(&mat_id) else {
            return;
        };
        for img_id in old_imgs {
            if let Some(mats) = self.image_to_std.get_mut(&img_id) {
                if let Some(pos) = mats.iter().position(|&m| m == mat_id) {
                    mats.swap_remove(pos);
                }
                if mats.is_empty() {
                    self.image_to_std.remove(&img_id);
                }
            }
        }
    }

    /// Incrementally updates the Q3 material reverse index from `AssetEvent<Q3EnhancedMaterial>`
    /// (falling back to a count-change rescan only when `AssetEvent` messages are absent).
    pub(super) fn sync_q3(
        &mut self,
        q3_mats: &Assets<Q3EnhancedMaterial>,
        events: Option<&Messages<AssetEvent<Q3EnhancedMaterial>>>,
        cursor: &mut MessageCursor<AssetEvent<Q3EnhancedMaterial>>,
    ) {
        if !self.q3_initialized {
            for (id, mat) in q3_mats.iter() {
                self.upsert_q3(id, mat);
            }
            if let Some(msgs) = events {
                let _ = cursor.read(msgs).count();
            }
            self.q3_initialized = true;
            return;
        }
        if let Some(msgs) = events {
            for ev in cursor.read(msgs) {
                match *ev {
                    AssetEvent::Added { id }
                    | AssetEvent::Modified { id }
                    | AssetEvent::LoadedWithDependencies { id } => {
                        if let Some(mat) = q3_mats.get(id) {
                            self.upsert_q3(id, mat);
                        } else {
                            self.remove_q3(id);
                        }
                    }
                    AssetEvent::Removed { id } | AssetEvent::Unused { id } => {
                        self.remove_q3(id);
                    }
                }
            }
        } else if q3_mats.len() != self.q3_to_images.len() {
            self.image_to_q3.clear();
            self.q3_to_images.clear();
            for (id, mat) in q3_mats.iter() {
                self.upsert_q3(id, mat);
            }
        }
    }

    /// Incrementally updates the standard material reverse index from
    /// `AssetEvent<StandardMaterial>` (falling back to a count-change rescan when absent).
    pub(super) fn sync_std(
        &mut self,
        std_mats: &Assets<StandardMaterial>,
        events: Option<&Messages<AssetEvent<StandardMaterial>>>,
        cursor: &mut MessageCursor<AssetEvent<StandardMaterial>>,
    ) {
        if !self.std_initialized {
            for (id, mat) in std_mats.iter() {
                self.upsert_std(id, mat);
            }
            if let Some(msgs) = events {
                let _ = cursor.read(msgs).count();
            }
            self.std_initialized = true;
            return;
        }
        if let Some(msgs) = events {
            for ev in cursor.read(msgs) {
                match *ev {
                    AssetEvent::Added { id }
                    | AssetEvent::Modified { id }
                    | AssetEvent::LoadedWithDependencies { id } => {
                        if let Some(mat) = std_mats.get(id) {
                            self.upsert_std(id, mat);
                        } else {
                            self.remove_std(id);
                        }
                    }
                    AssetEvent::Removed { id } | AssetEvent::Unused { id } => {
                        self.remove_std(id);
                    }
                }
            }
        } else if std_mats.len() != self.std_to_images.len() {
            self.image_to_std.clear();
            self.std_to_images.clear();
            for (id, mat) in std_mats.iter() {
                self.upsert_std(id, mat);
            }
        }
    }

    /// Marks only materials referencing an image in `mutated_images` as modified (`O(affected)`),
    /// deduplicating materials that reference multiple mutated images on one frame.
    pub(super) fn rebind_for_images(
        &mut self,
        mutated_images: &HashSet<AssetId<Image>>,
        q3_materials: Option<&mut Assets<Q3EnhancedMaterial>>,
        std_materials: Option<&mut Assets<StandardMaterial>>,
    ) -> usize {
        if mutated_images.is_empty() {
            return 0;
        }
        let mut rebound = 0usize;
        if let Some(q3_mats) = q3_materials {
            self.dirty_q3.clear();
            self.seen_q3.clear();
            for img_id in mutated_images {
                if let Some(mat_ids) = self.image_to_q3.get(img_id) {
                    for &mat_id in mat_ids {
                        if self.seen_q3.insert(mat_id) {
                            self.dirty_q3.push(mat_id);
                        }
                    }
                }
            }
            for &mat_id in &self.dirty_q3 {
                if let Some(mat) = q3_mats.get_mut(mat_id) {
                    let _ = mat.into_inner();
                    rebound += 1;
                }
            }
        }
        if let Some(std_mats) = std_materials {
            self.dirty_std.clear();
            self.seen_std.clear();
            for img_id in mutated_images {
                if let Some(mat_ids) = self.image_to_std.get(img_id) {
                    for &mat_id in mat_ids {
                        if self.seen_std.insert(mat_id) {
                            self.dirty_std.push(mat_id);
                        }
                    }
                }
            }
            for &mat_id in &self.dirty_std {
                if let Some(mat) = std_mats.get_mut(mat_id) {
                    let _ = mat.into_inner();
                    rebound += 1;
                }
            }
        }
        rebound
    }
}
