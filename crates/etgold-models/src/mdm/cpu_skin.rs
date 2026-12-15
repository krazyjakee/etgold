use std::cell::RefCell;

use glam::{Mat3, Vec2, Vec3};

use crate::error::ModelError;
use crate::types::{EvaluatedMesh, SkeletonPose, TagPose, TagTransform};

use super::parser::{MdmModel, MdmSurface, MdmTag, MdmWeight};

impl MdmModel {
    /// Skin `surface_idx` at full detail against `pose`.
    pub fn skin_surface(
        &self,
        surface_idx: usize,
        pose: &SkeletonPose,
    ) -> Result<EvaluatedMesh, ModelError> {
        let surface = self
            .surfaces
            .get(surface_idx)
            .ok_or(ModelError::InvalidSurfaceIndex {
                surface: surface_idx,
                num_surfaces: self.surfaces.len(),
            })?;
        skin_surface(surface, pose)
    }

    /// Skin `surface_idx` at a reduced continuous-LOD vertex budget (`target_verts`) against `pose`.
    pub fn skin_surface_lod(
        &self,
        surface_idx: usize,
        pose: &SkeletonPose,
        target_verts: usize,
    ) -> Result<EvaluatedMesh, ModelError> {
        let surface = self
            .surfaces
            .get(surface_idx)
            .ok_or(ModelError::InvalidSurfaceIndex {
                surface: surface_idx,
                num_surfaces: self.surfaces.len(),
            })?;
        skin_surface_lod(surface, pose, target_verts)
    }

    /// Skin `surface_idx` into caller-provided `positions` and `normals` buffers without
    /// reallocating or copying static UVs/indices.
    pub fn skin_surface_into(
        &self,
        surface_idx: usize,
        pose: &SkeletonPose,
        lod_verts: Option<usize>,
        positions: &mut Vec<Vec3>,
        normals: &mut Vec<Vec3>,
    ) -> Result<(), ModelError> {
        let surface = self
            .surfaces
            .get(surface_idx)
            .ok_or(ModelError::InvalidSurfaceIndex {
                surface: surface_idx,
                num_surfaces: self.surfaces.len(),
            })?;
        skin_surface_into(surface, pose, lod_verts, positions, normals)
    }

    /// Evaluate a named skeletal tag against `pose`.
    pub fn evaluate_tag(
        &self,
        name: &str,
        pose: &SkeletonPose,
    ) -> Result<TagTransform, ModelError> {
        let tag = self.find_tag(name).ok_or_else(|| ModelError::TagNotFound {
            name: name.to_owned(),
        })?;
        evaluate_tag(tag, pose)
    }

    /// Evaluate a named skeletal tag into an allocation-free [`TagPose`].
    #[must_use]
    pub fn evaluate_tag_pose(&self, name: &str, pose: &SkeletonPose) -> Option<TagPose> {
        let idx = self.find_tag_index(name)?;
        self.evaluate_tag_pose_by_index(idx, pose)
    }

    /// Evaluate a skeletal tag by index into an allocation-free [`TagPose`].
    #[must_use]
    pub fn evaluate_tag_pose_by_index(&self, idx: usize, pose: &SkeletonPose) -> Option<TagPose> {
        let tag = self.tags.get(idx)?;
        evaluate_tag_pose(tag, pose)
    }
}

/// Extract up to 4 highest-weight bone influences from `weights`, renormalized so their weights
/// sum to `1.0`, using a stack-allocated insertion pass (zero heap allocations).
///
/// Useful for GPU skinning pipelines limited to 4 bone influences per vertex.
#[must_use]
pub fn top_four_weights(weights: &[MdmWeight]) -> [MdmWeight; 4] {
    let mut out = [MdmWeight {
        bone_index: 0,
        weight: 0.0,
        offset: Vec3::ZERO,
    }; 4];
    let mut count = 0usize;

    for &w in weights {
        let mut pos = count;
        while pos > 0 && w.weight.total_cmp(&out[pos - 1].weight).is_gt() {
            if pos < 4 {
                out[pos] = out[pos - 1];
            }
            pos -= 1;
        }
        if pos < 4 {
            out[pos] = w;
            if count < 4 {
                count += 1;
            }
        }
    }

    let mut total = 0.0f32;
    for w in &out[..count] {
        total += w.weight;
    }
    if total > 1e-6 {
        let inv_total = 1.0 / total;
        for w in &mut out[..count] {
            w.weight *= inv_total;
        }
    }
    out
}

/// CPU-skin an [`MdmSurface`] into caller-provided `positions` and `normals` buffers without
/// reallocating or copying static UVs/indices.
///
/// When `lod_verts` is `Some(target)`, skins the continuous-LOD vertex prefix clamped to
/// `[surface.min_lod, surface.vertices.len()]`; when `None`, skins all vertices.
pub fn skin_surface_into(
    surface: &MdmSurface,
    pose: &SkeletonPose,
    lod_verts: Option<usize>,
    positions: &mut Vec<Vec3>,
    normals: &mut Vec<Vec3>,
) -> Result<(), ModelError> {
    let total_verts = surface.vertices.len();
    let active_verts = match lod_verts {
        Some(target) if total_verts > 0 => {
            target.clamp(surface.min_lod.min(total_verts), total_verts)
        }
        Some(_) => 0,
        None => total_verts,
    };

    positions.clear();
    normals.clear();
    if active_verts == 0 {
        return Ok(());
    }

    let bone_matrices = &pose.bone_matrices;
    if let Some(max_bone) = surface.max_bone_index
        && (max_bone as usize) >= bone_matrices.len()
    {
        return Err(ModelError::InvalidBoneIndex {
            context: "mdm.skin_surface.weight",
            index: max_bone as i32,
            num_bones: bone_matrices.len(),
        });
    }

    positions.reserve(active_verts);
    normals.reserve(active_verts);

    for vert in &surface.vertices[..active_verts] {
        let weights = surface.vertex_weights(vert);
        let (pos, normal) = if let Some((first, rest)) = weights.split_first() {
            let first_mat = &bone_matrices[first.bone_index as usize];
            let mut pos = first_mat.transform_point3(first.offset) * first.weight;
            for w in rest {
                let bone_mat = &bone_matrices[w.bone_index as usize];
                pos += bone_mat.transform_point3(w.offset) * w.weight;
            }

            // `RB_MDM_SurfaceAnim`: `vert.normal` is pre-normalized at parse time and stored in
            // `weights[0]`'s bone-local frame; bone matrices are rigid rotations, so transforming
            // a unit normal preserves unit length.
            let raw_normal = first_mat.transform_vector3(vert.normal);
            let normal = if raw_normal.length_squared() > 0.0 {
                raw_normal
            } else {
                vert.normal
            };
            (pos, normal)
        } else {
            (Vec3::ZERO, vert.normal)
        };

        positions.push(pos);
        normals.push(normal);
    }

    Ok(())
}

/// CPU-skin an [`MdmSurface`] at full detail against an evaluated [`SkeletonPose`].
pub fn skin_surface(
    surface: &MdmSurface,
    pose: &SkeletonPose,
) -> Result<EvaluatedMesh, ModelError> {
    skin_surface_lod(surface, pose, surface.vertices.len())
}

/// CPU-skin an [`MdmSurface`] using continuous LOD decimation down to `target_verts` vertices.
pub fn skin_surface_lod(
    surface: &MdmSurface,
    pose: &SkeletonPose,
    target_verts: usize,
) -> Result<EvaluatedMesh, ModelError> {
    let total_verts = surface.vertices.len();
    let active_verts = if total_verts == 0 {
        0
    } else {
        target_verts.clamp(surface.min_lod.min(total_verts), total_verts)
    };

    let mut positions = Vec::with_capacity(active_verts);
    let mut normals = Vec::with_capacity(active_verts);
    skin_surface_into(
        surface,
        pose,
        Some(active_verts),
        &mut positions,
        &mut normals,
    )?;

    let uvs = surface
        .vertices
        .iter()
        .take(active_verts)
        .map(|vert| Vec2::new(vert.uv[0], vert.uv[1]))
        .collect();

    let mut indices = Vec::new();
    lod_indices_into(surface, active_verts, &mut indices);

    Ok(EvaluatedMesh {
        positions,
        normals,
        uvs,
        indices,
    })
}

thread_local! {
    static COLLAPSE_SCRATCH: RefCell<(Vec<u32>, Vec<usize>)> =
        const { RefCell::new((Vec::new(), Vec::new())) };
}

/// Write the triangle indices of `surface` for the continuous-LOD vertex prefix `render_count`
/// into `out` (reusing its allocation), the `R_MDM` collapse pass: every index at or past
/// `render_count` follows `collapse_map` into the prefix and degenerate triangles are dropped.
/// `render_count >= num_verts` yields the full triangle list; `0` yields no triangles.
pub fn lod_indices_into(surface: &MdmSurface, render_count: usize, out: &mut Vec<u32>) {
    out.clear();
    if render_count == 0 {
        return;
    }
    out.reserve(surface.triangles.len() * 3);
    if render_count >= surface.vertices.len() {
        out.extend_from_slice(surface.triangles.as_flattened());
        return;
    }
    COLLAPSE_SCRATCH.with(|cell| {
        let (resolved, path) = &mut *cell.borrow_mut();
        build_collapse_lut(render_count, &surface.collapse_map, resolved, path);
        let fallback = render_count.saturating_sub(1) as u32;
        let map_vert = |idx: u32| -> u32 {
            let u = idx as usize;
            if u < render_count {
                idx
            } else {
                resolved
                    .get(u - render_count)
                    .copied()
                    .unwrap_or(fallback)
            }
        };
        for &[i0, i1, i2] in &surface.triangles {
            let i0 = map_vert(i0);
            let i1 = map_vert(i1);
            let i2 = map_vert(i2);
            if i0 != i1 && i1 != i2 && i0 != i2 {
                out.extend_from_slice(&[i0, i1, i2]);
            }
        }
    });
}

/// Resolves every vertex `>= max_verts` in `collapse_map` to its final target `< max_verts` in
/// strict `O(V)` time with cycle detection, writing into caller-provided `resolved` (indexed by
/// `v - max_verts`) and `path` scratch buffers to avoid per-call heap allocations.
fn build_collapse_lut(
    max_verts: usize,
    collapse_map: &[u32],
    resolved: &mut Vec<u32>,
    path: &mut Vec<usize>,
) {
    const UNVISITED: u32 = u32::MAX;
    const IN_PROGRESS: u32 = u32::MAX - 1;

    let n = collapse_map.len();
    let tail_len = n.saturating_sub(max_verts);
    resolved.clear();
    resolved.resize(tail_len, UNVISITED);
    if tail_len == 0 {
        return;
    }

    let fallback = max_verts.saturating_sub(1) as u32;

    for start in max_verts..n {
        if resolved[start - max_verts] != UNVISITED {
            continue;
        }
        path.clear();
        let mut cur = start;
        let target = loop {
            if cur < max_verts {
                break cur as u32;
            }
            if cur >= n {
                break fallback;
            }
            let slot = cur - max_verts;
            let state = resolved[slot];
            if state == IN_PROGRESS {
                // Malformed cycle in collapse_map.
                break fallback;
            }
            if state != UNVISITED {
                break state;
            }
            resolved[slot] = IN_PROGRESS;
            path.push(slot);
            let next = collapse_map[cur] as usize;
            if next == cur {
                break fallback;
            }
            cur = next;
        };
        for &slot in path.iter() {
            resolved[slot] = target;
        }
    }
}

/// Evaluate a bone-attached [`MdmTag`] into an allocation-free [`TagPose`] using `pose`.
#[inline]
#[must_use]
pub fn evaluate_tag_pose(tag: &MdmTag, pose: &SkeletonPose) -> Option<TagPose> {
    let bone_mat = pose.bone_matrices.get(tag.bone_index as usize)?;
    let bone_rot = Mat3::from_mat4(*bone_mat);
    Some(TagPose {
        origin: bone_mat.transform_point3(tag.offset),
        axis: bone_rot * tag.axis,
    })
}

/// Evaluate a bone-attached [`MdmTag`] into a model-space [`TagTransform`] using `pose`.
pub fn evaluate_tag(tag: &MdmTag, pose: &SkeletonPose) -> Result<TagTransform, ModelError> {
    let pose_val = evaluate_tag_pose(tag, pose).ok_or(ModelError::InvalidBoneIndex {
        context: "mdm.evaluate_tag",
        index: tag.bone_index as i32,
        num_bones: pose.bone_matrices.len(),
    })?;
    Ok(pose_val.with_name(tag.name.clone()))
}
