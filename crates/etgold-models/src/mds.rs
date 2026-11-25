//! Loader and evaluator for legacy RtCW / W:ET `.mds` combined skeleton + skinned mesh models.

use etgold_vfs::Vfs;
use glam::{Mat3, Vec2, Vec3};

use crate::error::ModelError;
use crate::mdm::MdmWeight;
use crate::mdx::{
    MdxBoneInfo, MdxFrame, compute_bone_order, evaluate_skeleton_pose, parse_mdx_bones,
    parse_mdx_frames,
};
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, SkeletonPose, TagTransform, checked_offset, checked_span,
    checked_vert_index, non_negative_count,
};

/// `.mds` magic identifier (`"MDSW"`).
pub const MDS_MAGIC: &[u8; 4] = b"MDSW";

/// Supported `.mds` format version (`4`).
pub const MDS_VERSION: i32 = 4;

const MDS_HEADER_SIZE: usize = 120;
const MDS_SURFACE_HEADER_SIZE: usize = 176;
const MDS_TAG_SIZE: usize = 72;
const MDS_TRIANGLE_SIZE: usize = 12;
const MDS_WEIGHT_SIZE: usize = 20;
const MAX_WEIGHTS_PER_VERTEX: usize = 64;

/// Skinned vertex inside an `.mds` surface (includes legacy fixed-parent constraint fields).
#[derive(Debug, Clone, PartialEq)]
pub struct MdsVertex {
    /// Vertex normal in local bone space.
    pub normal: Vec3,
    /// Texture coordinates `[u, v]`.
    pub uv: [f32; 2],
    /// Optional parent bone index to keep equidistant from (`-1` if unused).
    pub fixed_parent: i32,
    /// Fixed constraint distance from `fixed_parent`.
    pub fixed_dist: f32,
    /// Bone influence weights.
    pub weights: Vec<MdmWeight>,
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
    /// Triangle index triples `[i0, i1, i2]`.
    pub triangles: Vec<[u32; 3]>,
    /// Continuous LOD vertex collapse map.
    pub collapse_map: Vec<u32>,
    /// Referenced bone indices.
    pub bone_references: Vec<u32>,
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
    /// Embedded skeletal animation frames.
    pub frames: Vec<MdxFrame>,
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
        let frames = parse_mdx_frames(bytes, ofs_frames, num_frames, num_bones, ofs_end)?;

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
        evaluate_skeleton_pose(
            &self.bones,
            &self.frames,
            &self.bone_order,
            legs_old,
            legs_frame,
            legs_backlerp,
            torso_old,
            torso_frame,
            torso_backlerp,
            torso_angles_offset,
        )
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

        let num_bones = pose.bone_matrices.len();
        let mut positions = Vec::with_capacity(surface.vertices.len());
        let mut normals = Vec::with_capacity(surface.vertices.len());
        let mut uvs = Vec::with_capacity(surface.vertices.len());

        for vert in &surface.vertices {
            let mut pos = Vec3::ZERO;
            let mut normal = Vec3::ZERO;

            for w in &vert.weights {
                let bone_idx = w.bone_index as usize;
                let bone_mat =
                    pose.bone_matrices
                        .get(bone_idx)
                        .ok_or(ModelError::InvalidBoneIndex {
                            context: "mds.skin_surface.weight",
                            index: w.bone_index as i32,
                            num_bones,
                        })?;
                pos += bone_mat.transform_point3(w.offset) * w.weight;
                let bone_rot = Mat3::from_mat4(*bone_mat);
                normal += (bone_rot * vert.normal) * w.weight;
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
            uvs.push(Vec2::new(vert.uv[0], vert.uv[1]));
        }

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

    /// Evaluate a named `.mds` tag into a model-space [`TagTransform`] using `pose`.
    pub fn evaluate_tag(
        &self,
        name: &str,
        pose: &SkeletonPose,
    ) -> Result<TagTransform, ModelError> {
        let tag = self
            .tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| ModelError::TagNotFound {
                name: name.to_owned(),
            })?;

        let bone_idx = tag.bone_index as usize;
        let bone_mat = pose
            .bone_matrices
            .get(bone_idx)
            .ok_or(ModelError::InvalidBoneIndex {
                context: "mds.evaluate_tag",
                index: tag.bone_index as i32,
                num_bones: pose.bone_matrices.len(),
            })?;

        Ok(TagTransform {
            name: tag.name.clone(),
            origin: bone_mat.w_axis.truncate(),
            axis: Mat3::from_mat4(*bone_mat),
        })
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

    // Variable-length vertices (normal + uv + num_weights + fixed_parent + fixed_dist + weights)
    let ofs_verts = checked_offset(surf_start, ofs_verts_rel, surf_end, "mds.surface.ofs_verts")?;
    let mut vert_reader = BinReader::at(&bytes[..surf_end], ofs_verts, "mds.surface.verts")?;
    let mut vertices = Vec::with_capacity(num_verts);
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

        let mut weights = Vec::with_capacity(num_weights);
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
            weights.push(MdmWeight {
                bone_index: bone_raw as u32,
                weight,
                offset,
            });
        }

        vertices.push(MdsVertex {
            normal,
            uv: [u, v],
            fixed_parent,
            fixed_dist,
            weights,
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
            triangles,
            collapse_map,
            bone_references,
        },
        surf_end,
    ))
}
