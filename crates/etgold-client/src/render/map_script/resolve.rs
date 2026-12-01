//! Final match-start poses: `attatchtotrain` cars and `attachtotag` chains.

use std::collections::{HashMap, HashSet};

use etgold_cgame::attach_to_tag;
use etgold_cgame::bg_public::EF_PATH_LINK;
use etgold_models::{Md3Model, TagFile, angles_to_axis};
use etgold_net::{EntityState, TrajectoryType};
use etgold_vfs::Vfs;
use glam::{Mat3, Vec3};

use super::{MAX_ATTACH_DEPTH, MapScriptInitialState, MapScriptSim, ResolvedEntityState};

impl MapScriptSim {
    pub(super) fn resolve_final_states(&self, vfs: Option<&Vfs>) -> MapScriptInitialState {
        // 1. Resolve `attatchtotrain` (`EF_PATH_LINK`) linked cars using `SplinePaths`.
        let mut base_poses: Vec<(Vec3, Vec3, bool)> = self
            .entities
            .iter()
            .map(|e| (e.origin, e.angles, e.has_angles))
            .collect();

        let has_any_train = self.entities.iter().any(|e| e.train_parent.is_some());
        if has_any_train {
            let synthetic: Vec<EntityState> = self
                .entities
                .iter()
                .enumerate()
                .map(|(idx, e)| {
                    let mut es = EntityState {
                        number: idx as i32,
                        ..EntityState::default()
                    };
                    es.pos.tr_base = e.origin;
                    es.apos.tr_base = e.angles;
                    if let Some(sp) = e.spline_end
                        && sp.is_linear_path
                    {
                        es.pos.tr_type = TrajectoryType::LinearPath;
                        es.pos.tr_type_raw = TrajectoryType::LinearPath.as_i32();
                        es.pos.tr_time = 0;
                        es.pos.tr_duration = 1;
                        es.apos.tr_base.x = sp.length;
                        es.effect2_time = sp.spline_path_signed;
                    }
                    if let Some((parent_idx, car_len)) = e.train_parent {
                        es.e_flags |= EF_PATH_LINK;
                        es.torso_anim = parent_idx as i32;
                        es.angles2.x = car_len;
                    }
                    es
                })
                .collect();

            for (idx, es) in synthetic.iter().enumerate() {
                if es.e_flags & EF_PATH_LINK != 0
                    && let Some((origin, angles)) =
                        self.splines
                            .linked_entity_transform(es, 1, |n| synthetic.get(n as usize))
                    && origin.is_finite()
                    && angles.is_finite()
                {
                    base_poses[idx] = (origin, angles, true);
                }
            }
        }

        // 2. Resolve `attachtotag` chains (parents first, with cycle detection).
        let mut tag_cache = TagModelCache::default();
        let mut resolved_tag: Vec<Option<(Vec3, Vec3)>> = vec![None; self.entities.len()];
        let mut visiting = HashSet::new();
        for idx in 0..self.entities.len() {
            if self.entities[idx].tag_parent.is_some() {
                visiting.clear();
                let _ = self.resolve_tag_pose(
                    idx,
                    &base_poses,
                    vfs,
                    &mut tag_cache,
                    &mut resolved_tag,
                    &mut visiting,
                    0,
                );
            }
        }

        let entities = self
            .entities
            .iter()
            .enumerate()
            .map(|(idx, e)| {
                let (origin, angles, has_angles) = if let Some((o, a)) = resolved_tag[idx] {
                    (o, a, true)
                } else {
                    base_poses[idx]
                };
                // Tag / train children follow their parent's pose; only free movers spin.
                let free = resolved_tag[idx].is_none()
                    && e.tag_parent.is_none()
                    && e.train_parent.is_none();
                let angular_velocity = if free && e.angular_velocity.is_finite() {
                    e.angular_velocity
                } else {
                    Vec3::ZERO
                };
                ResolvedEntityState {
                    origin,
                    angles,
                    visible: e.visible && !e.removed,
                    has_angles,
                    angular_velocity,
                }
            })
            .collect();

        MapScriptInitialState { entities }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_tag_pose(
        &self,
        idx: usize,
        base_poses: &[(Vec3, Vec3, bool)],
        vfs: Option<&Vfs>,
        tag_cache: &mut TagModelCache,
        resolved: &mut [Option<(Vec3, Vec3)>],
        visiting: &mut HashSet<usize>,
        depth: usize,
    ) -> (Vec3, Vec3) {
        if let Some(pose) = resolved[idx] {
            return pose;
        }
        let own = (base_poses[idx].0, base_poses[idx].1);
        let Some((parent_idx, tag_name)) = &self.entities[idx].tag_parent else {
            return own;
        };
        let parent_idx = *parent_idx;
        if parent_idx == idx || depth >= MAX_ATTACH_DEPTH || !visiting.insert(idx) {
            return own;
        }
        let (parent_origin, parent_angles) = self.resolve_tag_pose(
            parent_idx,
            base_poses,
            vfs,
            tag_cache,
            resolved,
            visiting,
            depth + 1,
        );
        let tag = vfs.and_then(|v| self.lookup_entity_tag(parent_idx, tag_name, v, tag_cache));
        let pose = attach_to_tag(
            parent_origin,
            angles_to_axis(parent_angles),
            tag,
            own.1,
            false,
            false,
        );
        let pose = if pose.0.is_finite() && pose.1.is_finite() {
            pose
        } else {
            own
        };
        resolved[idx] = Some(pose);
        visiting.remove(&idx);
        pose
    }

    fn lookup_entity_tag(
        &self,
        entity_idx: usize,
        tag_name: &str,
        vfs: &Vfs,
        cache: &mut TagModelCache,
    ) -> Option<(Vec3, Mat3)> {
        let ent = self.entities.get(entity_idx)?;
        if let Some(path) = ent.tag_model.as_deref()
            && let Some(pose) = cache.lookup(vfs, path, tag_name)
        {
            return Some(pose);
        }
        if let Some(tagent_name) = ent.tagent.as_deref()
            && let Some(&te_idx) = self.by_targetname.get(tagent_name).and_then(|v| v.first())
            && let Some(path) = self
                .entities
                .get(te_idx)
                .and_then(|e| e.tag_model.as_deref())
            && let Some(pose) = cache.lookup(vfs, path, tag_name)
        {
            return Some(pose);
        }
        None
    }
}

/// Lightweight per-evaluation cache of `.md3`/`.mdc` models and sibling `.tag` files used while
/// resolving `attachtotag` chains.
#[derive(Default)]
struct TagModelCache {
    md3s: HashMap<String, Option<Md3Model>>,
    tag_files: HashMap<String, Option<TagFile>>,
}

impl TagModelCache {
    fn lookup(&mut self, vfs: &Vfs, model_path: &str, tag_name: &str) -> Option<(Vec3, Mat3)> {
        if tag_name.is_empty() {
            return None;
        }
        let key = model_path.to_ascii_lowercase();
        let md3 = self
            .md3s
            .entry(key)
            .or_insert_with(|| Md3Model::load_from_vfs(vfs, model_path).ok());
        if let Some(model) = md3.as_ref()
            && let Some(pose) = model.interpolate_tag_pose(tag_name, 0, 0, 0.0)
        {
            return Some((pose.origin, pose.axis));
        }
        let stem = model_path.rsplit_once('.').map_or(model_path, |(s, _)| s);
        let sibling = format!("{stem}.tag");
        let tag_key = sibling.to_ascii_lowercase();
        let tag_file = self
            .tag_files
            .entry(tag_key)
            .or_insert_with(|| TagFile::load_from_vfs(vfs, &sibling).ok());
        tag_file
            .as_ref()
            .and_then(|tf| tf.get(tag_name))
            .map(|p| (p.origin, p.axis))
    }
}
