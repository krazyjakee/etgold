use glam::Vec3;

use crate::types::SkeletonPose;

use super::parser::{MdmSurface, MdmWeight};

/// Maximum number of skeletal bones supported by the GPU `.mdm` skinning bone palette
/// (matches ET:Legacy `MDX_MAX_BONES = 128`).
pub const MDM_MAX_GPU_BONES: usize = 128;

/// Discrete `collapse_map` LOD fractions precomputed per GPU-skinned `.mdm` surface so LOD
/// transitions swap immutable `Indices::U16` mesh handles instead of mutating index buffers.
pub const MDM_DISCRETE_LOD_FRACTIONS: [f32; 4] = [1.0, 0.70, 0.45, 0.0];

/// Exact 4-influence GPU skinning data for one `.mdm` vertex in id Tech 3 Z-up space.
///
/// Unlike standard inverse-bind skinning, Wolf:ET `.mdm` stores an independent bone-local
/// `offset` per weight, and `MdmVertex::normal` lives in `weights[0]`'s bone frame. Slot `0`
/// always preserves `weights[0]` (so normal/tangent rotation matches `RB_MDM_SurfaceAnim`
/// exactly), while slots `1..4` hold up to the 3 highest remaining weights, renormalized so
/// active weights sum to `1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MdmGpuVertexSkin {
    /// Skeleton bone indices (`0..MDM_MAX_GPU_BONES`).
    pub bone_indices: [u16; 4],
    /// Normalized blend weights (`0.0` for unused slots).
    pub weights: [f32; 4],
    /// Per-weight bone-local offsets in id Tech 3 Z-up space.
    pub offsets: [Vec3; 4],
}

impl Default for MdmGpuVertexSkin {
    fn default() -> Self {
        Self {
            bone_indices: [0; 4],
            weights: [0.0; 4],
            offsets: [Vec3::ZERO; 4],
        }
    }
}

/// Pack an `.mdm` vertex's weight slice into an [`MdmGpuVertexSkin`] preserving `weights[0]` in
/// slot `0` (exact `RB_MDM_SurfaceAnim` normal frame) and the top 3 remaining influences in slots
/// `1..4`, renormalized so the kept weights sum to `1.0`.
#[must_use]
pub fn pack_vertex_gpu_skin(weights: &[MdmWeight]) -> MdmGpuVertexSkin {
    let Some((first, rest)) = weights.split_first() else {
        return MdmGpuVertexSkin::default();
    };
    let mut kept = [MdmWeight {
        bone_index: 0,
        weight: 0.0,
        offset: Vec3::ZERO,
    }; 4];
    kept[0] = *first;
    let mut rest_count = 0usize;
    for &w in rest {
        let mut pos = rest_count;
        while pos > 0 && w.weight.total_cmp(&kept[pos].weight).is_gt() {
            if pos < 3 {
                kept[pos + 1] = kept[pos];
            }
            pos -= 1;
        }
        if pos < 3 {
            kept[pos + 1] = w;
            if rest_count < 3 {
                rest_count += 1;
            }
        }
    }
    let count = 1 + rest_count;
    let total: f32 = kept[..count].iter().map(|w| w.weight).sum();
    if total > 1e-6 {
        let inv = 1.0 / total;
        for w in &mut kept[..count] {
            w.weight *= inv;
        }
    }
    MdmGpuVertexSkin {
        bone_indices: kept.map(|w| w.bone_index.min(u32::from(u16::MAX)) as u16),
        weights: kept.map(|w| w.weight),
        offsets: kept.map(|w| w.offset),
    }
}

/// Pure-CPU reference of the GPU `.mdm` vertex skinning formula in id Tech 3 Z-up space:
/// evaluates position across `skin`'s 4 weighted bone-local offsets and rotates `normal` by slot
/// `0`'s bone matrix (matching `RB_MDM_SurfaceAnim`).
#[must_use]
pub fn skin_gpu_vertex_cpu_ref(
    skin: &MdmGpuVertexSkin,
    normal: Vec3,
    pose: &SkeletonPose,
) -> (Vec3, Vec3) {
    let total_w: f32 = skin.weights.iter().sum();
    if total_w <= 1e-6 || pose.bone_matrices.is_empty() {
        return (Vec3::ZERO, normal);
    }
    let last_bone = pose.bone_matrices.len() - 1;
    let mut pos = Vec3::ZERO;
    for i in 0..4 {
        let w = skin.weights[i];
        if w > 0.0 {
            let b = usize::from(skin.bone_indices[i]).min(last_bone);
            pos += pose.bone_matrices[b].transform_point3(skin.offsets[i]) * w;
        }
    }
    let b0 = usize::from(skin.bone_indices[0]).min(last_bone);
    let raw_normal = pose.bone_matrices[b0].transform_vector3(normal);
    let skinned_normal = if raw_normal.length_squared() > 0.0 {
        raw_normal
    } else {
        normal
    };
    (pos, skinned_normal)
}

/// Returns `true` when `surface` has at least one vertex and every bone weight references a bone
/// strictly below `max_bones` (eligible for the GPU bone-palette skinning path).
#[must_use]
pub fn surface_supports_gpu_skinning(surface: &MdmSurface, max_bones: usize) -> bool {
    !surface.vertices.is_empty()
        && max_bones > 0
        && surface
            .max_bone_index
            .is_none_or(|max_b| (max_b as usize) < max_bones)
}

/// Deduplicated descending vertex counts for [`MDM_DISCRETE_LOD_FRACTIONS`] on `surface`
/// (`[full_verts, ..., min_lod]`, always containing at least 1 entry when `surface` is non-empty).
#[must_use]
pub fn discrete_lod_vertex_counts(surface: &MdmSurface) -> Vec<usize> {
    if surface.vertices.is_empty() {
        return Vec::new();
    }
    let mut counts = Vec::with_capacity(MDM_DISCRETE_LOD_FRACTIONS.len());
    for frac in MDM_DISCRETE_LOD_FRACTIONS {
        let count = surface.lod_vertex_count(frac);
        if counts.last().copied() != Some(count) {
            counts.push(count);
        }
    }
    counts
}

/// Picks the coarsest discrete LOD tier index in `tier_vert_counts` (descending) whose vertex
/// count is still `>= target_verts`, returning `0` (full detail) when empty or above all tiers.
#[must_use]
pub fn select_discrete_lod_tier(tier_vert_counts: &[usize], target_verts: usize) -> usize {
    let mut chosen = 0usize;
    for (idx, &verts) in tier_vert_counts.iter().enumerate() {
        if verts >= target_verts {
            chosen = idx;
        } else {
            break;
        }
    }
    chosen
}
