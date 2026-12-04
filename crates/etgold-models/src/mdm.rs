//! Loader and CPU skinning/tag evaluator for Wolfenstein: Enemy Territory `.mdm` skinned meshes.

use etgold_vfs::Vfs;
use glam::{Mat3, Vec2, Vec3};

use crate::error::ModelError;
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, SkeletonPose, TagPose, TagTransform, checked_offset,
    checked_span, checked_vert_index, non_negative_count,
};

/// `.mdm` magic identifier (`"MDMW"`).
pub const MDM_MAGIC: &[u8; 4] = b"MDMW";

/// Supported `.mdm` format version (`3`).
pub const MDM_VERSION: i32 = 3;

const MDM_HEADER_SIZE: usize = 100;
const MDM_SURFACE_HEADER_SIZE: usize = 176;
const MDM_TAG_HEADER_SIZE: usize = 128;
const MDM_TRIANGLE_SIZE: usize = 12;
const MDM_VERTEX_HEADER_SIZE: usize = 24;
const MDM_WEIGHT_SIZE: usize = 20;
const MAX_WEIGHTS_PER_VERTEX: usize = 64;

/// Single skeletal influence weight on an `.mdm` / `.mds` vertex.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MdmWeight {
    /// Index into the active skeleton's bone array.
    pub bone_index: u32,
    /// Blend weight (typically summing to `1.0` across a vertex's weights).
    pub weight: f32,
    /// Vertex position in this bone's local coordinate frame.
    pub offset: Vec3,
}

/// Skinned vertex inside an `.mdm` surface.
///
/// Influence weights are stored contiguously in [`MdmSurface::weights`] at
/// `first_weight..first_weight + num_weights`; use [`MdmSurface::vertex_weights`] to access them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MdmVertex {
    /// Unit reference normal in the primary bone's local space (or [`Vec3::ZERO`] if degenerate).
    pub normal: Vec3,
    /// Texture coordinates `[u, v]`.
    pub uv: [f32; 2],
    /// Starting index into [`MdmSurface::weights`].
    pub first_weight: u32,
    /// Number of bone influence weights for this vertex (typically 1–4 in stock W:ET models).
    pub num_weights: u16,
}

/// Maximum number of skeletal bones supported by the GPU `.mdm` skinning bone palette
/// (matches ET:Legacy `MDX_MAX_BONES = 128`, #91, #121).
pub const MDM_MAX_GPU_BONES: usize = 128;

/// Discrete `collapse_map` LOD fractions precomputed per GPU-skinned `.mdm` surface so LOD
/// transitions swap immutable `Indices::U16` mesh handles instead of mutating index buffers
/// (#91, #121).
pub const MDM_DISCRETE_LOD_FRACTIONS: [f32; 4] = [1.0, 0.70, 0.45, 0.0];

/// Exact 4-influence GPU skinning data for one `.mdm` vertex in id Tech 3 Z-up space (#91, #121).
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
/// `1..4`, renormalized so the kept weights sum to `1.0` (#91, #121).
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
/// strictly below `max_bones` (eligible for the GPU bone-palette skinning path, #91, #121).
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

/// Single skinned surface inside an `.mdm` model (supports continuous LOD via `collapse_map`).
#[derive(Debug, Clone, PartialEq)]
pub struct MdmSurface {
    /// Surface identifier (e.g. `"u_body"`, `"l_legs"`).
    pub name: String,
    /// Default shader path (may be overridden by a `.skin` file).
    pub shader: String,
    /// Runtime shader handle slot from the binary.
    pub shader_index: i32,
    /// Minimum vertex count permitted by continuous LOD decimation.
    pub min_lod: usize,
    /// Skinned vertices.
    pub vertices: Vec<MdmVertex>,
    /// Contiguous flat array of bone influence weights referenced by [`MdmVertex::first_weight`].
    pub weights: Vec<MdmWeight>,
    /// Triangle index triples `[i0, i1, i2]`.
    pub triangles: Vec<[u32; 3]>,
    /// Continuous LOD vertex collapse map (`collapse_map[v] = target_v` when collapsing `v`).
    pub collapse_map: Vec<u32>,
    /// Bone indices referenced by vertices in this surface.
    pub bone_references: Vec<u32>,
    /// Maximum `bone_index` across [`MdmSurface::weights`] (`None` when `weights` is empty).
    ///
    /// Computed at parse time by [`MdmModel::from_bytes`] so [`skin_surface_into`] can validate
    /// bone bounds in O(1) before the vertex loop. Callers constructing `MdmSurface` manually must
    /// keep this at least as large as every `w.bone_index` in `weights`.
    pub max_bone_index: Option<u32>,
}

impl MdmSurface {
    /// Slice of bone influence weights belonging to `vert`.
    #[inline]
    #[must_use]
    pub fn vertex_weights(&self, vert: &MdmVertex) -> &[MdmWeight] {
        let start = vert.first_weight as usize;
        let end = start.saturating_add(usize::from(vert.num_weights));
        self.weights.get(start..end).unwrap_or(&[])
    }

    /// Extract up to 4 highest-weight bone influences for `vert`, renormalized so their weights
    /// sum to `1.0` (zero heap allocations).
    #[must_use]
    pub fn top_four_weights(&self, vert: &MdmVertex) -> [MdmWeight; 4] {
        top_four_weights(self.vertex_weights(vert))
    }

    /// `R_MDM` surface `render_count`: vertices kept by continuous LOD at `lod_fraction`
    /// (see [`MdmModel::lod_fraction`]), `round(num_verts * lod_fraction)` clamped to
    /// `[min_lod, num_verts]`.
    #[must_use]
    pub fn lod_vertex_count(&self, lod_fraction: f32) -> usize {
        let total = self.vertices.len();
        let frac = if lod_fraction.is_nan() {
            1.0
        } else {
            lod_fraction.clamp(0.0, 1.0)
        };
        let count = (total as f32 * frac).round() as usize;
        count.clamp(self.min_lod.min(total), total)
    }
}

/// Bone-attached tag defined in an `.mdm` model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdmTag {
    /// Tag name (e.g. `"tag_weapon"`, `"tag_head"`, `"tag_footleft"`).
    pub name: String,
    /// Local orientation basis relative to `bone_index`.
    pub axis: Mat3,
    /// Bone index this tag is attached to.
    pub bone_index: u32,
    /// Local position offset relative to `bone_index`.
    pub offset: Vec3,
    /// Chain of bone indices from root to `bone_index`.
    pub bone_list: Vec<u32>,
}

/// Parsed Wolfenstein: Enemy Territory `.mdm` skinned mesh model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdmModel {
    /// Internal model path stored in the header.
    pub name: String,
    /// Distance-based LOD scale factor.
    pub lod_scale: f32,
    /// Distance-based LOD bias.
    pub lod_bias: f32,
    /// Skinned surfaces.
    pub surfaces: Vec<MdmSurface>,
    /// Skeletal attachment tags.
    pub tags: Vec<MdmTag>,
}

impl MdmModel {
    /// Parse a binary `.mdm` model with strict bounds validation on all offsets and counts.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.len() < MDM_HEADER_SIZE {
            return Err(ModelError::UnexpectedEof {
                context: "mdm.header",
                required: MDM_HEADER_SIZE,
                available: bytes.len(),
            });
        }

        let mut reader = BinReader::new(bytes);
        let magic = reader.read_array::<4>("mdm.ident")?;
        if &magic != MDM_MAGIC {
            return Err(ModelError::InvalidMagic {
                format: "MDM",
                expected: "MDMW",
                found: magic,
            });
        }

        let version = reader.read_i32("mdm.version")?;
        if version != MDM_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "MDM",
                expected: MDM_VERSION,
                found: version,
            });
        }

        let name = reader.read_cstr(MAX_QPATH, "mdm.name")?;
        let lod_scale = reader.read_f32("mdm.lod_scale")?;
        let lod_bias = reader.read_f32("mdm.lod_bias")?;
        let num_surfaces =
            non_negative_count(reader.read_i32("mdm.num_surfaces")?, "mdm.num_surfaces")?;
        let ofs_surfaces_raw = reader.read_i32("mdm.ofs_surfaces")?;
        let num_tags = non_negative_count(reader.read_i32("mdm.num_tags")?, "mdm.num_tags")?;
        let ofs_tags_raw = reader.read_i32("mdm.ofs_tags")?;
        let ofs_end = checked_offset(
            0,
            reader.read_i32("mdm.ofs_end")?,
            bytes.len(),
            "mdm.ofs_end",
        )?;

        let ofs_surfaces = checked_offset(0, ofs_surfaces_raw, ofs_end, "mdm.ofs_surfaces")?;
        let ofs_tags = checked_offset(0, ofs_tags_raw, ofs_end, "mdm.ofs_tags")?;

        checked_span(
            ofs_surfaces,
            num_surfaces,
            MDM_SURFACE_HEADER_SIZE,
            ofs_end,
            "mdm.surfaces",
        )?;
        let mut surfaces = Vec::with_capacity(num_surfaces);
        let mut surf_start = ofs_surfaces;
        for _ in 0..num_surfaces {
            let (surface, next_offset) = parse_mdm_surface(bytes, surf_start, ofs_end)?;
            surfaces.push(surface);
            surf_start = next_offset;
        }

        checked_span(ofs_tags, num_tags, MDM_TAG_HEADER_SIZE, ofs_end, "mdm.tags")?;
        let mut tags = Vec::with_capacity(num_tags);
        let mut tag_start = ofs_tags;
        for _ in 0..num_tags {
            let (tag, next_offset) = parse_mdm_tag(bytes, tag_start, ofs_end)?;
            tags.push(tag);
            tag_start = next_offset;
        }

        Ok(Self {
            name,
            lod_scale,
            lod_bias,
            surfaces,
            tags,
        })
    }

    /// Load and parse an `.mdm` model from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        Self::from_bytes(&bytes)
    }

    /// Find a surface by name (case-insensitive).
    #[must_use]
    pub fn find_surface(&self, name: &str) -> Option<&MdmSurface> {
        self.surfaces
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Find a skeletal tag by name (case-insensitive).
    #[must_use]
    pub fn find_tag(&self, name: &str) -> Option<&MdmTag> {
        self.tags.iter().find(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Find a skeletal tag index by name (case-insensitive).
    #[must_use]
    pub fn find_tag_index(&self, name: &str) -> Option<usize> {
        self.tags
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Resolve the active shader path for `surface_idx`, applying an optional `.skin` override.
    #[must_use]
    pub fn resolve_shader<'a>(
        &'a self,
        surface_idx: usize,
        skin: Option<&'a SkinMapping>,
    ) -> Option<&'a str> {
        let surface = self.surfaces.get(surface_idx)?;
        if let Some(skin) = skin
            && let Some(override_shader) = skin.get(&surface.name)
        {
            return Some(override_shader);
        }
        (!surface.shader.is_empty()).then_some(surface.shader.as_str())
    }

    /// `RB_CalcMDMLod`: continuous-LOD fraction in `0.0..=1.0` (`1.0` = full detail) for a
    /// projected bounding-sphere radius (`0.0` = intersects the near plane or lies behind the
    /// view, i.e. full detail), `r_lodscale` and `r_lodbias`, applying this model's header
    /// `lod_scale` / `lod_bias`.
    #[must_use]
    pub fn lod_fraction(&self, projected_radius: f32, r_lod_scale: f32, r_lod_bias: f32) -> f32 {
        let flod = if projected_radius != 0.0 {
            projected_radius * r_lod_scale * self.lod_scale
        } else {
            1.0
        };
        let flod = flod - (0.25 * r_lod_bias + self.lod_bias);
        if flod.is_nan() {
            1.0
        } else {
            flod.clamp(0.0, 1.0)
        }
    }

    /// Vertex count kept by continuous LOD for `surface` at `lod_fraction`
    /// (see [`MdmSurface::lod_vertex_count`]).
    #[must_use]
    pub fn lod_vertex_count(&self, surface: &MdmSurface, lod_fraction: f32) -> usize {
        surface.lod_vertex_count(lod_fraction)
    }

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
    for &[i0, i1, i2] in &surface.triangles {
        let i0 = collapse_vertex(i0, render_count, &surface.collapse_map);
        let i1 = collapse_vertex(i1, render_count, &surface.collapse_map);
        let i2 = collapse_vertex(i2, render_count, &surface.collapse_map);
        if i0 != i1 && i1 != i2 && i0 != i2 {
            out.extend_from_slice(&[i0, i1, i2]);
        }
    }
}

fn collapse_vertex(mut idx: u32, max_verts: usize, collapse_map: &[u32]) -> u32 {
    // Guard against malformed cycles in collapse_map with a bounded iteration count.
    let mut guard = collapse_map.len();
    while (idx as usize) >= max_verts && guard > 0 {
        let Some(&next) = collapse_map.get(idx as usize) else {
            break;
        };
        if next == idx {
            break;
        }
        idx = next;
        guard -= 1;
    }
    if (idx as usize) >= max_verts && max_verts > 0 {
        (max_verts - 1) as u32
    } else {
        idx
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

fn parse_mdm_surface(
    bytes: &[u8],
    surf_start: usize,
    file_end: usize,
) -> Result<(MdmSurface, usize), ModelError> {
    if surf_start
        .checked_add(MDM_SURFACE_HEADER_SIZE)
        .is_none_or(|end| end > file_end)
    {
        return Err(ModelError::UnexpectedEof {
            context: "mdm.surface.header",
            required: MDM_SURFACE_HEADER_SIZE,
            available: file_end.saturating_sub(surf_start),
        });
    }

    let mut reader = BinReader::at(bytes, surf_start, "mdm.surface.header")?;
    let _ident = reader.read_i32("mdm.surface.ident")?;
    let name = reader.read_cstr(MAX_QPATH, "mdm.surface.name")?;
    let shader = reader.read_cstr(MAX_QPATH, "mdm.surface.shader")?;
    let shader_index = reader.read_i32("mdm.surface.shader_index")?;
    let min_lod = non_negative_count(
        reader.read_i32("mdm.surface.min_lod")?,
        "mdm.surface.min_lod",
    )?;
    let _ofs_header = reader.read_i32("mdm.surface.ofs_header")?;
    let num_verts = non_negative_count(
        reader.read_i32("mdm.surface.num_verts")?,
        "mdm.surface.num_verts",
    )?;
    let ofs_verts_rel = reader.read_i32("mdm.surface.ofs_verts")?;
    let num_triangles = non_negative_count(
        reader.read_i32("mdm.surface.num_triangles")?,
        "mdm.surface.num_triangles",
    )?;
    let ofs_triangles_rel = reader.read_i32("mdm.surface.ofs_triangles")?;
    let ofs_collapse_rel = reader.read_i32("mdm.surface.ofs_collapse_map")?;
    let num_bone_refs = non_negative_count(
        reader.read_i32("mdm.surface.num_bone_references")?,
        "mdm.surface.num_bone_references",
    )?;
    let ofs_bone_refs_rel = reader.read_i32("mdm.surface.ofs_bone_references")?;
    let ofs_end_rel = reader.read_i32("mdm.surface.ofs_end")?;

    if ofs_end_rel < MDM_SURFACE_HEADER_SIZE as i32 {
        return Err(ModelError::InvalidOffset {
            context: "mdm.surface.ofs_end",
            offset: i64::from(ofs_end_rel),
            size: file_end.saturating_sub(surf_start),
        });
    }
    let surf_end = checked_offset(surf_start, ofs_end_rel, file_end, "mdm.surface.ofs_end")?;

    // Variable-length vertices within [ofs_verts..surf_end], flattened into one contiguous weights Vec
    let ofs_verts = checked_offset(surf_start, ofs_verts_rel, surf_end, "mdm.surface.ofs_verts")?;
    checked_span(
        ofs_verts,
        num_verts,
        MDM_VERTEX_HEADER_SIZE,
        surf_end,
        "mdm.surface.verts",
    )?;
    let mut vert_reader = BinReader::at(&bytes[..surf_end], ofs_verts, "mdm.surface.verts")?;
    let mut vertices = Vec::with_capacity(num_verts);
    let mut weights = Vec::with_capacity(num_verts);
    let mut max_bone_index: Option<u32> = None;
    for _ in 0..num_verts {
        let normal = vert_reader
            .read_vec3("mdm.vert.normal")?
            .normalize_or_zero();
        let u = vert_reader.read_f32("mdm.vert.u")?;
        let v = vert_reader.read_f32("mdm.vert.v")?;
        let num_weights_raw = vert_reader.read_i32("mdm.vert.num_weights")?;
        let num_weights = non_negative_count(num_weights_raw, "mdm.vert.num_weights")?;
        if num_weights > MAX_WEIGHTS_PER_VERTEX {
            return Err(ModelError::InvalidCount {
                context: "mdm.vert.num_weights",
                count: num_weights_raw,
            });
        }
        checked_span(
            vert_reader.pos(),
            num_weights,
            MDM_WEIGHT_SIZE,
            surf_end,
            "mdm.vert.weights",
        )?;

        let first_weight = u32::try_from(weights.len()).map_err(|_| ModelError::InvalidCount {
            context: "mdm.vert.weights",
            count: i32::MAX,
        })?;
        for _ in 0..num_weights {
            let bone_index = non_negative_count(
                vert_reader.read_i32("mdm.weight.bone_index")?,
                "mdm.weight.bone_index",
            )? as u32;
            max_bone_index = Some(max_bone_index.map_or(bone_index, |m| m.max(bone_index)));
            let weight = vert_reader.read_f32("mdm.weight.weight")?;
            let offset = vert_reader.read_vec3("mdm.weight.offset")?;
            weights.push(MdmWeight {
                bone_index,
                weight,
                offset,
            });
        }

        vertices.push(MdmVertex {
            normal,
            uv: [u, v],
            first_weight,
            num_weights: num_weights as u16,
        });
    }

    // Triangles
    let ofs_triangles = checked_offset(
        surf_start,
        ofs_triangles_rel,
        surf_end,
        "mdm.surface.ofs_triangles",
    )?;
    checked_span(
        ofs_triangles,
        num_triangles,
        MDM_TRIANGLE_SIZE,
        surf_end,
        "mdm.surface.triangles",
    )?;
    let mut tri_reader = BinReader::at(bytes, ofs_triangles, "mdm.surface.triangles")?;
    let mut triangles = Vec::with_capacity(num_triangles);
    for _ in 0..num_triangles {
        let i0 = checked_vert_index(tri_reader.read_i32("mdm.tri.i0")?, num_verts, &name)?;
        let i1 = checked_vert_index(tri_reader.read_i32("mdm.tri.i1")?, num_verts, &name)?;
        let i2 = checked_vert_index(tri_reader.read_i32("mdm.tri.i2")?, num_verts, &name)?;
        triangles.push([i0, i1, i2]);
    }

    // Collapse map (1 i32 per vertex)
    let ofs_collapse = checked_offset(
        surf_start,
        ofs_collapse_rel,
        surf_end,
        "mdm.surface.ofs_collapse_map",
    )?;
    checked_span(
        ofs_collapse,
        num_verts,
        4,
        surf_end,
        "mdm.surface.collapse_map",
    )?;
    let mut collapse_reader = BinReader::at(bytes, ofs_collapse, "mdm.surface.collapse_map")?;
    let mut collapse_map = Vec::with_capacity(num_verts);
    for _ in 0..num_verts {
        let raw = collapse_reader.read_i32("mdm.collapse_map.entry")?;
        let target = checked_vert_index(raw, num_verts, &name)?;
        collapse_map.push(target);
    }

    // Bone references
    let ofs_bone_refs = checked_offset(
        surf_start,
        ofs_bone_refs_rel,
        surf_end,
        "mdm.surface.ofs_bone_references",
    )?;
    checked_span(
        ofs_bone_refs,
        num_bone_refs,
        4,
        surf_end,
        "mdm.surface.bone_references",
    )?;
    let mut bone_ref_reader = BinReader::at(bytes, ofs_bone_refs, "mdm.surface.bone_references")?;
    let mut bone_references = Vec::with_capacity(num_bone_refs);
    for _ in 0..num_bone_refs {
        let idx =
            non_negative_count(bone_ref_reader.read_i32("mdm.bone_ref")?, "mdm.bone_ref")? as u32;
        bone_references.push(idx);
    }

    Ok((
        MdmSurface {
            name,
            shader,
            shader_index,
            min_lod,
            vertices,
            weights,
            triangles,
            collapse_map,
            bone_references,
            max_bone_index,
        },
        surf_end,
    ))
}

fn parse_mdm_tag(
    bytes: &[u8],
    tag_start: usize,
    file_end: usize,
) -> Result<(MdmTag, usize), ModelError> {
    if tag_start
        .checked_add(MDM_TAG_HEADER_SIZE)
        .is_none_or(|end| end > file_end)
    {
        return Err(ModelError::UnexpectedEof {
            context: "mdm.tag.header",
            required: MDM_TAG_HEADER_SIZE,
            available: file_end.saturating_sub(tag_start),
        });
    }

    let mut reader = BinReader::at(bytes, tag_start, "mdm.tag.header")?;
    let name = reader.read_cstr(MAX_QPATH, "mdm.tag.name")?;
    let axis = reader.read_axis("mdm.tag.axis")?;
    let bone_index =
        non_negative_count(reader.read_i32("mdm.tag.bone_index")?, "mdm.tag.bone_index")? as u32;
    let offset = reader.read_vec3("mdm.tag.offset")?;
    let num_bone_list = non_negative_count(
        reader.read_i32("mdm.tag.num_bone_list")?,
        "mdm.tag.num_bone_list",
    )?;
    let ofs_bone_list_rel = reader.read_i32("mdm.tag.ofs_bone_list")?;
    let ofs_end_rel = reader.read_i32("mdm.tag.ofs_end")?;

    if ofs_end_rel < MDM_TAG_HEADER_SIZE as i32 {
        return Err(ModelError::InvalidOffset {
            context: "mdm.tag.ofs_end",
            offset: i64::from(ofs_end_rel),
            size: file_end.saturating_sub(tag_start),
        });
    }
    let tag_end = checked_offset(tag_start, ofs_end_rel, file_end, "mdm.tag.ofs_end")?;

    let ofs_bone_list = checked_offset(
        tag_start,
        ofs_bone_list_rel,
        tag_end,
        "mdm.tag.ofs_bone_list",
    )?;
    checked_span(
        ofs_bone_list,
        num_bone_list,
        4,
        tag_end,
        "mdm.tag.bone_list",
    )?;
    let mut list_reader = BinReader::at(bytes, ofs_bone_list, "mdm.tag.bone_list")?;
    let mut bone_list = Vec::with_capacity(num_bone_list);
    for _ in 0..num_bone_list {
        let b = non_negative_count(
            list_reader.read_i32("mdm.tag.bone_list.entry")?,
            "mdm.tag.bone_list.entry",
        )? as u32;
        bone_list.push(b);
    }

    Ok((
        MdmTag {
            name,
            axis,
            bone_index,
            offset,
            bone_list,
        },
        tag_end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn forged_mdm_header(num_surfaces: i32, num_tags: i32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MDM_HEADER_SIZE);
        bytes.extend_from_slice(MDM_MAGIC);
        bytes.extend_from_slice(&MDM_VERSION.to_le_bytes());
        bytes.extend_from_slice(&[0u8; MAX_QPATH]);
        bytes.extend_from_slice(&1.0f32.to_le_bytes());
        bytes.extend_from_slice(&0.0f32.to_le_bytes());
        for field in [num_surfaces, 100, num_tags, 100, 100] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        assert_eq!(bytes.len(), MDM_HEADER_SIZE);
        bytes
    }

    #[test]
    fn rejects_forged_counts_without_allocating() {
        assert!(MdmModel::from_bytes(&forged_mdm_header(i32::MAX, 0)).is_err());
        assert!(MdmModel::from_bytes(&forged_mdm_header(0, i32::MAX)).is_err());
    }

    #[test]
    fn skin_surface_into_validates_max_bone_and_handles_edge_normals() {
        use glam::Mat4;

        let surface = MdmSurface {
            name: "edge".to_owned(),
            shader: String::new(),
            shader_index: 0,
            min_lod: 0,
            vertices: vec![
                // Zero-weight vertex with unit normal.
                MdmVertex {
                    normal: Vec3::Z,
                    uv: [0.0, 0.0],
                    first_weight: 0,
                    num_weights: 0,
                },
                // Zero-weight vertex with zero normal.
                MdmVertex {
                    normal: Vec3::ZERO,
                    uv: [0.0, 0.0],
                    first_weight: 0,
                    num_weights: 0,
                },
                // Weighted vertex with zero normal.
                MdmVertex {
                    normal: Vec3::ZERO,
                    uv: [0.0, 0.0],
                    first_weight: 0,
                    num_weights: 1,
                },
                // Weighted vertex on a degenerate (zero) bone matrix falls back to vert.normal.
                MdmVertex {
                    normal: Vec3::Y,
                    uv: [0.0, 0.0],
                    first_weight: 1,
                    num_weights: 1,
                },
            ],
            weights: vec![
                MdmWeight {
                    bone_index: 0,
                    weight: 1.0,
                    offset: Vec3::X,
                },
                MdmWeight {
                    bone_index: 1,
                    weight: 1.0,
                    offset: Vec3::X,
                },
            ],
            triangles: Vec::new(),
            collapse_map: Vec::new(),
            bone_references: vec![0, 1],
            max_bone_index: Some(1),
        };

        // Too few bone matrices rejected before skinning.
        let short_pose = SkeletonPose {
            bone_matrices: vec![Mat4::IDENTITY],
        };
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        assert!(matches!(
            skin_surface_into(&surface, &short_pose, None, &mut positions, &mut normals),
            Err(ModelError::InvalidBoneIndex {
                context: "mdm.skin_surface.weight",
                index: 1,
                num_bones: 1,
            })
        ));

        let pose = SkeletonPose {
            bone_matrices: vec![Mat4::IDENTITY, Mat4::ZERO],
        };
        skin_surface_into(&surface, &pose, None, &mut positions, &mut normals)
            .expect("valid skinning");
        assert_eq!(positions, vec![Vec3::ZERO, Vec3::ZERO, Vec3::X, Vec3::ZERO]);
        assert_eq!(normals, vec![Vec3::Z, Vec3::ZERO, Vec3::ZERO, Vec3::Y]);
    }

    #[test]
    fn gpu_skin_pack_matches_cpu_skinning_including_out_of_order_primary_bone() {
        use glam::{Mat4, Quat};

        // Bone 0 is rotated + translated; Bone 1 is differently rotated + translated; Bone 2
        // carries a third influence. Vertex 0 has weights[0] smaller than weights[1] to verify
        // slot 0 preserves `weights[0]`'s bone frame for `vert.normal`!
        let m0 = Mat4::from_rotation_translation(
            Quat::from_rotation_z(0.75),
            Vec3::new(10.0, -4.0, 22.0),
        );
        let m1 = Mat4::from_rotation_translation(
            Quat::from_rotation_x(-0.6),
            Vec3::new(-3.0, 12.0, 8.0),
        );
        let m2 = Mat4::from_rotation_translation(
            Quat::from_rotation_y(0.45),
            Vec3::new(2.0, 5.0, -6.0),
        );
        let pose = SkeletonPose {
            bone_matrices: vec![m0, m1, m2],
        };

        let surface = MdmSurface {
            name: "u_body".to_owned(),
            shader: String::new(),
            shader_index: 0,
            min_lod: 1,
            vertices: vec![
                MdmVertex {
                    normal: Vec3::new(0.0, 1.0, 0.0),
                    uv: [0.25, 0.5],
                    first_weight: 0,
                    num_weights: 3,
                },
                MdmVertex {
                    normal: Vec3::new(1.0, 0.0, 0.0),
                    uv: [0.75, 0.5],
                    first_weight: 3,
                    num_weights: 1,
                },
            ],
            weights: vec![
                // Vertex 0: primary weight is 0.25 (smaller than weight 1 = 0.55).
                MdmWeight {
                    bone_index: 0,
                    weight: 0.25,
                    offset: Vec3::new(3.0, -2.0, 5.0),
                },
                MdmWeight {
                    bone_index: 1,
                    weight: 0.55,
                    offset: Vec3::new(-4.0, 6.0, 1.5),
                },
                MdmWeight {
                    bone_index: 2,
                    weight: 0.20,
                    offset: Vec3::new(1.0, 2.0, -3.0),
                },
                // Vertex 1: single-weight vertex on bone 2.
                MdmWeight {
                    bone_index: 2,
                    weight: 1.0,
                    offset: Vec3::new(7.0, -1.0, 2.0),
                },
            ],
            triangles: vec![[0, 1, 0]],
            collapse_map: vec![0, 0],
            bone_references: vec![0, 1, 2],
            max_bone_index: Some(2),
        };

        let mut cpu_pos = Vec::new();
        let mut cpu_nrm = Vec::new();
        skin_surface_into(&surface, &pose, None, &mut cpu_pos, &mut cpu_nrm)
            .expect("cpu skinning");

        assert!(surface_supports_gpu_skinning(&surface, MDM_MAX_GPU_BONES));
        assert!(!surface_supports_gpu_skinning(&surface, 2));

        for (i, vert) in surface.vertices.iter().enumerate() {
            let skin = pack_vertex_gpu_skin(surface.vertex_weights(vert));
            let (gpu_pos, gpu_nrm) = skin_gpu_vertex_cpu_ref(&skin, vert.normal, &pose);
            assert!(
                (gpu_pos - cpu_pos[i]).length() < 1e-4,
                "vertex {i} pos mismatch: gpu={gpu_pos:?} cpu={:?}",
                cpu_pos[i]
            );
            assert!(
                (gpu_nrm - cpu_nrm[i]).length() < 1e-4,
                "vertex {i} normal mismatch: gpu={gpu_nrm:?} cpu={:?}",
                cpu_nrm[i]
            );
        }

        // >4 weights keep weights[0] in slot 0 and top 3 of remaining weights renormalized to 1.0.
        let five_weights = [
            MdmWeight {
                bone_index: 5,
                weight: 0.10,
                offset: Vec3::X,
            },
            MdmWeight {
                bone_index: 1,
                weight: 0.05,
                offset: Vec3::Y,
            },
            MdmWeight {
                bone_index: 2,
                weight: 0.40,
                offset: Vec3::Z,
            },
            MdmWeight {
                bone_index: 3,
                weight: 0.25,
                offset: Vec3::NEG_X,
            },
            MdmWeight {
                bone_index: 4,
                weight: 0.20,
                offset: Vec3::NEG_Y,
            },
        ];
        let packed = pack_vertex_gpu_skin(&five_weights);
        assert_eq!(packed.bone_indices, [5, 2, 3, 4]);
        let sum: f32 = packed.weights.iter().sum();
        assert!((sum - 1.0).abs() < 1e-5, "sum={sum}");
    }

    #[test]
    fn discrete_lod_tiers_deduplicate_and_select_coarsest_sufficient_tier() {
        let verts = vec![
            MdmVertex {
                normal: Vec3::Z,
                uv: [0.0, 0.0],
                first_weight: 0,
                num_weights: 0,
            };
            100
        ];
        let surface = MdmSurface {
            name: "lod".to_owned(),
            shader: String::new(),
            shader_index: 0,
            min_lod: 25,
            vertices: verts,
            weights: Vec::new(),
            triangles: Vec::new(),
            collapse_map: vec![0; 100],
            bone_references: Vec::new(),
            max_bone_index: None,
        };
        let tiers = discrete_lod_vertex_counts(&surface);
        assert_eq!(tiers, vec![100, 70, 45, 25]);
        assert_eq!(select_discrete_lod_tier(&tiers, 100), 0);
        assert_eq!(select_discrete_lod_tier(&tiers, 85), 0);
        assert_eq!(select_discrete_lod_tier(&tiers, 70), 1);
        assert_eq!(select_discrete_lod_tier(&tiers, 50), 1);
        assert_eq!(select_discrete_lod_tier(&tiers, 45), 2);
        assert_eq!(select_discrete_lod_tier(&tiers, 30), 2);
        assert_eq!(select_discrete_lod_tier(&tiers, 25), 3);
        assert_eq!(select_discrete_lod_tier(&tiers, 10), 3);
    }
}
