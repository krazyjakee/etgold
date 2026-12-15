//! Loader and evaluator for legacy RtCW / W:ET `.mds` combined skeleton + skinned mesh models.

use etgold_vfs::Vfs;
use glam::{Mat3, Mat4, Vec2, Vec3};

use crate::error::ModelError;
use crate::mdm::{MdmWeight, top_four_weights};
use crate::mdx::{
    MdxBoneInfo, MdxCompressedBone, MdxFrame, compute_bone_order, evaluate_skeleton_pose_into,
    parse_mdx_bones, parse_mdx_frames,
};
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, SkeletonPose, TagPose, TagTransform, checked_offset,
    checked_span, checked_vert_index, non_negative_count,
};

/// `.mds` magic identifier (`"MDSW"`).
pub const MDS_MAGIC: &[u8; 4] = b"MDSW";

/// Supported `.mds` format version (`4`).
pub const MDS_VERSION: i32 = 4;

const MDS_HEADER_SIZE: usize = 120;
const MDS_SURFACE_HEADER_SIZE: usize = 176;
const MDS_TAG_SIZE: usize = 72;
const MDS_TRIANGLE_SIZE: usize = 12;
const MDS_VERTEX_HEADER_SIZE: usize = 32;
const MDS_WEIGHT_SIZE: usize = 20;
const MAX_WEIGHTS_PER_VERTEX: usize = 64;

/// Skinned vertex inside an `.mds` surface (includes legacy fixed-parent constraint fields).
///
/// Influence weights are stored contiguously in [`MdsSurface::weights`] at
/// `first_weight..first_weight + num_weights`; use [`MdsSurface::vertex_weights`] to access them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MdsVertex {
    /// Vertex normal in local bone space.
    pub normal: Vec3,
    /// Texture coordinates `[u, v]`.
    pub uv: [f32; 2],
    /// Optional parent bone index to keep equidistant from (`-1` if unused).
    pub fixed_parent: i32,
    /// Fixed constraint distance from `fixed_parent`.
    pub fixed_dist: f32,
    /// Starting index into [`MdsSurface::weights`].
    pub first_weight: u32,
    /// Number of bone influence weights for this vertex.
    pub num_weights: u16,
}

/// Skinned mesh surface embedded in an `.mds` model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdsSurface {
    /// Surface identifier.
    pub name: String,
    /// Default shader path.
    pub shader: String,
    /// Runtime shader index slot from the binary.
    pub shader_index: i32,
    /// Minimum vertex count for continuous LOD.
    pub min_lod: usize,
    /// Skinned vertices.
    pub vertices: Vec<MdsVertex>,
    /// Contiguous flat array of bone influence weights referenced by [`MdsVertex::first_weight`].
    pub weights: Vec<MdmWeight>,
    /// Triangle index triples `[i0, i1, i2]`.
    pub triangles: Vec<[u32; 3]>,
    /// Continuous LOD vertex collapse map.
    pub collapse_map: Vec<u32>,
    /// Referenced bone indices.
    pub bone_references: Vec<u32>,
    /// Maximum `bone_index` across [`MdsSurface::weights`] (`None` when `weights` is empty).
    ///
    /// Computed at parse time by [`MdsModel::from_bytes`] so [`MdsModel::skin_surface_into`] can
    /// validate bone bounds in O(1) before the vertex loop.
    pub max_bone_index: Option<u32>,
}

impl MdsSurface {
    /// Slice of bone influence weights belonging to `vert`.
    #[inline]
    #[must_use]
    pub fn vertex_weights(&self, vert: &MdsVertex) -> &[MdmWeight] {
        let start = vert.first_weight as usize;
        let end = start.saturating_add(usize::from(vert.num_weights));
        self.weights.get(start..end).unwrap_or(&[])
    }

    /// Extract up to 4 highest-weight bone influences for `vert`, renormalized so their weights
    /// sum to `1.0` (zero heap allocations).
    #[must_use]
    pub fn top_four_weights(&self, vert: &MdsVertex) -> [MdmWeight; 4] {
        top_four_weights(self.vertex_weights(vert))
    }
}

/// Bone-bound tag definition inside an `.mds` model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdsTag {
    /// Tag identifier (e.g. `"tag_head"`, `"tag_weapon"`).
    pub name: String,
    /// Legacy torso blend weight stored on the tag.
    pub torso_weight: f32,
    /// Bone index providing this tag's transform.
    pub bone_index: u32,
}

/// Parsed legacy `.mds` combined skeleton + skinned mesh model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdsModel {
    /// Internal model name stored in header.
    pub name: String,
    /// LOD distance scale factor.
    pub lod_scale: f32,
    /// LOD distance bias.
    pub lod_bias: f32,
    /// Torso pivot bone index (`-1` if none).
    pub torso_parent: i32,
    /// Embedded skeleton bone table.
    pub bones: Vec<MdxBoneInfo>,
    /// Embedded skeletal animation frame metadata.
    pub frames: Vec<MdxFrame>,
    /// Flattened frame-major compressed bones (`frame * bones.len() + bone_idx`).
    pub frame_bones: Vec<MdxCompressedBone>,
    /// Embedded skinned mesh surfaces.
    pub surfaces: Vec<MdsSurface>,
    /// Embedded bone-bound attachment tags.
    pub tags: Vec<MdsTag>,
    /// Precomputed topological bone evaluation order.
    bone_order: Vec<usize>,
}

impl MdsModel {
    /// Parse a binary `.mds` model with strict bounds and hierarchy validation.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.len() < MDS_HEADER_SIZE {
            return Err(ModelError::UnexpectedEof {
                context: "mds.header",
                required: MDS_HEADER_SIZE,
                available: bytes.len(),
            });
        }

        let mut reader = BinReader::new(bytes);
        let magic = reader.read_array::<4>("mds.ident")?;
        if &magic != MDS_MAGIC {
            return Err(ModelError::InvalidMagic {
                format: "MDS",
                expected: "MDSW",
                found: magic,
            });
        }

        let version = reader.read_i32("mds.version")?;
        if version != MDS_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "MDS",
                expected: MDS_VERSION,
                found: version,
            });
        }

        let name = reader.read_cstr(MAX_QPATH, "mds.name")?;
        let lod_scale = reader.read_f32("mds.lod_scale")?;
        let lod_bias = reader.read_f32("mds.lod_bias")?;
        let num_frames = non_negative_count(reader.read_i32("mds.num_frames")?, "mds.num_frames")?;
        let num_bones = non_negative_count(reader.read_i32("mds.num_bones")?, "mds.num_bones")?;
        let ofs_frames_raw = reader.read_i32("mds.ofs_frames")?;
        let ofs_bones_raw = reader.read_i32("mds.ofs_bones")?;
        let torso_parent = reader.read_i32("mds.torso_parent")?;
        let num_surfaces =
            non_negative_count(reader.read_i32("mds.num_surfaces")?, "mds.num_surfaces")?;
        let ofs_surfaces_raw = reader.read_i32("mds.ofs_surfaces")?;
        let num_tags = non_negative_count(reader.read_i32("mds.num_tags")?, "mds.num_tags")?;
        let ofs_tags_raw = reader.read_i32("mds.ofs_tags")?;
        let ofs_end = checked_offset(
            0,
            reader.read_i32("mds.ofs_end")?,
            bytes.len(),
            "mds.ofs_end",
        )?;

        if torso_parent < -1 || (torso_parent >= 0 && (torso_parent as usize) >= num_bones) {
            return Err(ModelError::InvalidBoneIndex {
                context: "mds.torso_parent",
                index: torso_parent,
                num_bones,
            });
        }

        let ofs_frames = checked_offset(0, ofs_frames_raw, ofs_end, "mds.ofs_frames")?;
        let ofs_bones = checked_offset(0, ofs_bones_raw, ofs_end, "mds.ofs_bones")?;
        let ofs_surfaces = checked_offset(0, ofs_surfaces_raw, ofs_end, "mds.ofs_surfaces")?;
        let ofs_tags = checked_offset(0, ofs_tags_raw, ofs_end, "mds.ofs_tags")?;

        let bones = parse_mdx_bones(bytes, ofs_bones, num_bones, ofs_end)?;
        let bone_order = compute_bone_order(&bones)?;
        let (frames, frame_bones) =
            parse_mdx_frames(bytes, ofs_frames, num_frames, num_bones, ofs_end)?;

        checked_span(
            ofs_surfaces,
            num_surfaces,
            MDS_SURFACE_HEADER_SIZE,
            ofs_end,
            "mds.surfaces",
        )?;
        let mut surfaces = Vec::with_capacity(num_surfaces);
        let mut surf_start = ofs_surfaces;
        for _ in 0..num_surfaces {
            let (surface, next_offset) = parse_mds_surface(bytes, surf_start, ofs_end, num_bones)?;
            surfaces.push(surface);
            surf_start = next_offset;
        }

        checked_span(ofs_tags, num_tags, MDS_TAG_SIZE, ofs_end, "mds.tags")?;
        let mut tag_reader = BinReader::at(bytes, ofs_tags, "mds.tags")?;
        let mut tags = Vec::with_capacity(num_tags);
        for _ in 0..num_tags {
            let tag_name = tag_reader.read_cstr(MAX_QPATH, "mds.tag.name")?;
            let torso_weight = tag_reader.read_f32("mds.tag.torso_weight")?;
            let bone_index_raw = tag_reader.read_i32("mds.tag.bone_index")?;
            if bone_index_raw < 0 || (bone_index_raw as usize) >= num_bones {
                return Err(ModelError::InvalidBoneIndex {
                    context: "mds.tag.bone_index",
                    index: bone_index_raw,
                    num_bones,
                });
            }
            tags.push(MdsTag {
                name: tag_name,
                torso_weight,
                bone_index: bone_index_raw as u32,
            });
        }

        Ok(Self {
            name,
            lod_scale,
            lod_bias,
            torso_parent,
            bones,
            frames,
            frame_bones,
            surfaces,
            tags,
            bone_order,
        })
    }

    /// Load and parse an `.mds` model from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        Self::from_bytes(&bytes)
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

    /// Slice of compressed bone poses belonging to `frame`.
    #[inline]
    #[must_use]
    pub fn frame_bones(&self, frame: usize) -> Option<&[MdxCompressedBone]> {
        let num_bones = self.bones.len();
        if frame >= self.frames.len() {
            return None;
        }
        let start = frame.checked_mul(num_bones)?;
        let end = start.checked_add(num_bones)?;
        self.frame_bones.get(start..end)
    }

    /// Evaluate the embedded skeleton's pose directly into a caller-provided matrix buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_pose_into(
        &self,
        legs_old: usize,
        legs_frame: usize,
        legs_backlerp: f32,
        torso_old: usize,
        torso_frame: usize,
        torso_backlerp: f32,
        torso_angles_offset: Vec3,
        out_matrices: &mut Vec<Mat4>,
    ) -> Result<(), ModelError> {
        evaluate_skeleton_pose_into(
            &self.bones,
            &self.frames,
            &self.frame_bones,
            &self.bone_order,
            legs_old,
            legs_frame,
            legs_backlerp,
            torso_old,
            torso_frame,
            torso_backlerp,
            torso_angles_offset,
            out_matrices,
        )
    }

    /// Evaluate the embedded skeleton's pose with independent lower/upper-body blending.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_pose(
        &self,
        legs_old: usize,
        legs_frame: usize,
        legs_backlerp: f32,
        torso_old: usize,
        torso_frame: usize,
        torso_backlerp: f32,
        torso_angles_offset: Vec3,
    ) -> Result<SkeletonPose, ModelError> {
        let mut bone_matrices = Vec::with_capacity(self.bones.len());
        self.evaluate_pose_into(
            legs_old,
            legs_frame,
            legs_backlerp,
            torso_old,
            torso_frame,
            torso_backlerp,
            torso_angles_offset,
            &mut bone_matrices,
        )?;
        Ok(SkeletonPose { bone_matrices })
    }

    /// CPU-skin `surface_idx` into caller-provided `positions` and `normals` buffers without
    /// reallocating or copying static UVs/indices.
    pub fn skin_surface_into(
        &self,
        surface_idx: usize,
        pose: &SkeletonPose,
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

        positions.clear();
        normals.clear();
        if surface.vertices.is_empty() {
            return Ok(());
        }

        let bone_matrices = &pose.bone_matrices;
        if let Some(max_bone) = surface.max_bone_index
            && (max_bone as usize) >= bone_matrices.len()
        {
            return Err(ModelError::InvalidBoneIndex {
                context: "mds.skin_surface.weight",
                index: max_bone as i32,
                num_bones: bone_matrices.len(),
            });
        }

        positions.reserve(surface.vertices.len());
        normals.reserve(surface.vertices.len());

        for vert in &surface.vertices {
            let mut pos = Vec3::ZERO;
            let mut normal = Vec3::ZERO;

            for w in surface.vertex_weights(vert) {
                let bone_mat = &bone_matrices[w.bone_index as usize];
                pos += bone_mat.transform_point3(w.offset) * w.weight;
                normal += bone_mat.transform_vector3(vert.normal) * w.weight;
            }

            let unit_normal = {
                let n = normal.normalize_or_zero();
                if n.length_squared() > 0.0 {
                    n
                } else {
                    vert.normal.normalize_or_zero()
                }
            };

            positions.push(pos);
            normals.push(unit_normal);
        }

        Ok(())
    }

    /// CPU-skin `surface_idx` against an evaluated [`SkeletonPose`].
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

        let mut positions = Vec::with_capacity(surface.vertices.len());
        let mut normals = Vec::with_capacity(surface.vertices.len());
        self.skin_surface_into(surface_idx, pose, &mut positions, &mut normals)?;

        let uvs = surface
            .vertices
            .iter()
            .map(|vert| Vec2::new(vert.uv[0], vert.uv[1]))
            .collect();

        let mut indices = Vec::with_capacity(surface.triangles.len() * 3);
        for &[i0, i1, i2] in &surface.triangles {
            indices.push(i0);
            indices.push(i1);
            indices.push(i2);
        }

        Ok(EvaluatedMesh {
            positions,
            normals,
            uvs,
            indices,
        })
    }

    /// Find a tag index by name (case-insensitive).
    #[must_use]
    pub fn find_tag_index(&self, name: &str) -> Option<usize> {
        self.tags
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Evaluate a tag by index into an allocation-free [`TagPose`].
    #[must_use]
    pub fn evaluate_tag_pose_by_index(&self, idx: usize, pose: &SkeletonPose) -> Option<TagPose> {
        let tag = self.tags.get(idx)?;
        let bone_mat = pose.bone_matrices.get(tag.bone_index as usize)?;
        Some(TagPose {
            origin: bone_mat.w_axis.truncate(),
            axis: Mat3::from_mat4(*bone_mat),
        })
    }

    /// Evaluate a named `.mds` tag into an allocation-free [`TagPose`].
    #[must_use]
    pub fn evaluate_tag_pose(&self, name: &str, pose: &SkeletonPose) -> Option<TagPose> {
        let idx = self.find_tag_index(name)?;
        self.evaluate_tag_pose_by_index(idx, pose)
    }

    /// Evaluate a named `.mds` tag into a model-space [`TagTransform`] using `pose`.
    pub fn evaluate_tag(
        &self,
        name: &str,
        pose: &SkeletonPose,
    ) -> Result<TagTransform, ModelError> {
        let idx = self
            .find_tag_index(name)
            .ok_or_else(|| ModelError::TagNotFound {
                name: name.to_owned(),
            })?;
        let tag = &self.tags[idx];
        let pose_val =
            self.evaluate_tag_pose_by_index(idx, pose)
                .ok_or(ModelError::InvalidBoneIndex {
                    context: "mds.evaluate_tag",
                    index: tag.bone_index as i32,
                    num_bones: pose.bone_matrices.len(),
                })?;
        Ok(pose_val.with_name(tag.name.clone()))
    }
}

fn parse_mds_surface(
    bytes: &[u8],
    surf_start: usize,
    file_end: usize,
    num_bones: usize,
) -> Result<(MdsSurface, usize), ModelError> {
    if surf_start
        .checked_add(MDS_SURFACE_HEADER_SIZE)
        .is_none_or(|end| end > file_end)
    {
        return Err(ModelError::UnexpectedEof {
            context: "mds.surface.header",
            required: MDS_SURFACE_HEADER_SIZE,
            available: file_end.saturating_sub(surf_start),
        });
    }

    let mut reader = BinReader::at(bytes, surf_start, "mds.surface.header")?;
    let _ident = reader.read_i32("mds.surface.ident")?;
    let name = reader.read_cstr(MAX_QPATH, "mds.surface.name")?;
    let shader = reader.read_cstr(MAX_QPATH, "mds.surface.shader")?;
    let shader_index = reader.read_i32("mds.surface.shader_index")?;
    let min_lod = non_negative_count(
        reader.read_i32("mds.surface.min_lod")?,
        "mds.surface.min_lod",
    )?;
    let _ofs_header = reader.read_i32("mds.surface.ofs_header")?;
    let num_verts = non_negative_count(
        reader.read_i32("mds.surface.num_verts")?,
        "mds.surface.num_verts",
    )?;
    let ofs_verts_rel = reader.read_i32("mds.surface.ofs_verts")?;
    let num_triangles = non_negative_count(
        reader.read_i32("mds.surface.num_triangles")?,
        "mds.surface.num_triangles",
    )?;
    let ofs_triangles_rel = reader.read_i32("mds.surface.ofs_triangles")?;
    let ofs_collapse_rel = reader.read_i32("mds.surface.ofs_collapse_map")?;
    let num_bone_refs = non_negative_count(
        reader.read_i32("mds.surface.num_bone_references")?,
        "mds.surface.num_bone_references",
    )?;
    let ofs_bone_refs_rel = reader.read_i32("mds.surface.ofs_bone_references")?;
    let ofs_end_rel = reader.read_i32("mds.surface.ofs_end")?;

    if ofs_end_rel < MDS_SURFACE_HEADER_SIZE as i32 {
        return Err(ModelError::InvalidOffset {
            context: "mds.surface.ofs_end",
            offset: i64::from(ofs_end_rel),
            size: file_end.saturating_sub(surf_start),
        });
    }
    let surf_end = checked_offset(surf_start, ofs_end_rel, file_end, "mds.surface.ofs_end")?;

    // Variable-length vertices (normal + uv + num_weights + fixed_parent + fixed_dist + weights),
    // flattened into one contiguous weights Vec
    let ofs_verts = checked_offset(surf_start, ofs_verts_rel, surf_end, "mds.surface.ofs_verts")?;
    checked_span(
        ofs_verts,
        num_verts,
        MDS_VERTEX_HEADER_SIZE,
        surf_end,
        "mds.surface.verts",
    )?;
    let mut vert_reader = BinReader::at(&bytes[..surf_end], ofs_verts, "mds.surface.verts")?;
    let mut vertices = Vec::with_capacity(num_verts);
    let mut weights = Vec::with_capacity(num_verts);
    let mut max_bone_index: Option<u32> = None;
    for _ in 0..num_verts {
        let normal = vert_reader.read_vec3("mds.vert.normal")?;
        let u = vert_reader.read_f32("mds.vert.u")?;
        let v = vert_reader.read_f32("mds.vert.v")?;
        let num_weights_raw = vert_reader.read_i32("mds.vert.num_weights")?;
        let num_weights = non_negative_count(num_weights_raw, "mds.vert.num_weights")?;
        if num_weights > MAX_WEIGHTS_PER_VERTEX {
            return Err(ModelError::InvalidCount {
                context: "mds.vert.num_weights",
                count: num_weights_raw,
            });
        }
        let fixed_parent = vert_reader.read_i32("mds.vert.fixed_parent")?;
        let fixed_dist = vert_reader.read_f32("mds.vert.fixed_dist")?;

        checked_span(
            vert_reader.pos(),
            num_weights,
            MDS_WEIGHT_SIZE,
            surf_end,
            "mds.vert.weights",
        )?;

        let first_weight = u32::try_from(weights.len()).map_err(|_| ModelError::InvalidCount {
            context: "mds.vert.weights",
            count: i32::MAX,
        })?;
        for _ in 0..num_weights {
            let bone_raw = vert_reader.read_i32("mds.weight.bone_index")?;
            if bone_raw < 0 || (bone_raw as usize) >= num_bones {
                return Err(ModelError::InvalidBoneIndex {
                    context: "mds.weight.bone_index",
                    index: bone_raw,
                    num_bones,
                });
            }
            let weight = vert_reader.read_f32("mds.weight.weight")?;
            let offset = vert_reader.read_vec3("mds.weight.offset")?;
            let bone_index = bone_raw as u32;
            max_bone_index = Some(max_bone_index.map_or(bone_index, |m| m.max(bone_index)));
            weights.push(MdmWeight {
                bone_index,
                weight,
                offset,
            });
        }

        vertices.push(MdsVertex {
            normal,
            uv: [u, v],
            fixed_parent,
            fixed_dist,
            first_weight,
            num_weights: num_weights as u16,
        });
    }

    // Triangles
    let ofs_triangles = checked_offset(
        surf_start,
        ofs_triangles_rel,
        surf_end,
        "mds.surface.ofs_triangles",
    )?;
    checked_span(
        ofs_triangles,
        num_triangles,
        MDS_TRIANGLE_SIZE,
        surf_end,
        "mds.surface.triangles",
    )?;
    let mut tri_reader = BinReader::at(bytes, ofs_triangles, "mds.surface.triangles")?;
    let mut triangles = Vec::with_capacity(num_triangles);
    for _ in 0..num_triangles {
        let i0 = checked_vert_index(tri_reader.read_i32("mds.tri.i0")?, num_verts, &name)?;
        let i1 = checked_vert_index(tri_reader.read_i32("mds.tri.i1")?, num_verts, &name)?;
        let i2 = checked_vert_index(tri_reader.read_i32("mds.tri.i2")?, num_verts, &name)?;
        triangles.push([i0, i1, i2]);
    }

    // Collapse map
    let ofs_collapse = checked_offset(
        surf_start,
        ofs_collapse_rel,
        surf_end,
        "mds.surface.ofs_collapse_map",
    )?;
    checked_span(
        ofs_collapse,
        num_verts,
        4,
        surf_end,
        "mds.surface.collapse_map",
    )?;
    let mut collapse_reader = BinReader::at(bytes, ofs_collapse, "mds.surface.collapse_map")?;
    let mut collapse_map = Vec::with_capacity(num_verts);
    for _ in 0..num_verts {
        let raw = collapse_reader.read_i32("mds.collapse_map.entry")?;
        let target = checked_vert_index(raw, num_verts, &name)?;
        collapse_map.push(target);
    }

    // Bone references
    let ofs_bone_refs = checked_offset(
        surf_start,
        ofs_bone_refs_rel,
        surf_end,
        "mds.surface.ofs_bone_references",
    )?;
    checked_span(
        ofs_bone_refs,
        num_bone_refs,
        4,
        surf_end,
        "mds.surface.bone_references",
    )?;
    let mut bone_ref_reader = BinReader::at(bytes, ofs_bone_refs, "mds.surface.bone_references")?;
    let mut bone_references = Vec::with_capacity(num_bone_refs);
    for _ in 0..num_bone_refs {
        let raw = bone_ref_reader.read_i32("mds.bone_ref")?;
        if raw < 0 || (raw as usize) >= num_bones {
            return Err(ModelError::InvalidBoneIndex {
                context: "mds.bone_ref",
                index: raw,
                num_bones,
            });
        }
        bone_references.push(raw as u32);
    }

    Ok((
        MdsSurface {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_forged_surface_count_without_allocating() {
        let mut bytes = Vec::with_capacity(MDS_HEADER_SIZE);
        bytes.extend_from_slice(MDS_MAGIC);
        bytes.extend_from_slice(&MDS_VERSION.to_le_bytes());
        bytes.extend_from_slice(&[0u8; MAX_QPATH]);
        bytes.extend_from_slice(&1.0f32.to_le_bytes());
        bytes.extend_from_slice(&0.0f32.to_le_bytes());
        for field in [0i32, 0, 120, 120, -1, i32::MAX, 120, 0, 120, 120] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        assert_eq!(bytes.len(), MDS_HEADER_SIZE);
        assert!(MdsModel::from_bytes(&bytes).is_err());
    }
}
