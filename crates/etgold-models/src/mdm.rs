//! Loader and CPU skinning/tag evaluator for Wolfenstein: Enemy Territory `.mdm` skinned meshes.

use etgold_vfs::Vfs;
use glam::{Mat3, Vec2, Vec3};

use crate::error::ModelError;
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, SkeletonPose, TagTransform, checked_offset, checked_span,
    checked_vert_index, non_negative_count,
};

/// `.mdm` magic identifier (`"MDMW"`).
pub const MDM_MAGIC: &[u8; 4] = b"MDMW";

/// Supported `.mdm` format version (`3`).
pub const MDM_VERSION: i32 = 3;

const MDM_HEADER_SIZE: usize = 100;
const MDM_SURFACE_HEADER_SIZE: usize = 176;
const MDM_TAG_HEADER_SIZE: usize = 128;
const MDM_TRIANGLE_SIZE: usize = 12;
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
#[derive(Debug, Clone, PartialEq)]
pub struct MdmVertex {
    /// Reference normal in the primary bone's local space.
    pub normal: Vec3,
    /// Texture coordinates `[u, v]`.
    pub uv: [f32; 2],
    /// Bone influence weights (typically 1–4 weights in stock W:ET models).
    pub weights: Vec<MdmWeight>,
}

impl MdmVertex {
    /// Extract up to 4 highest-weight bone influences, renormalized so their weights sum to `1.0`.
    ///
    /// Useful for GPU skinning pipelines limited to 4 bone influences per vertex.
    #[must_use]
    pub fn top_four_weights(&self) -> [MdmWeight; 4] {
        let mut sorted = self.weights.clone();
        sorted.sort_by(|a, b| b.weight.total_cmp(&a.weight));

        let mut out = [MdmWeight {
            bone_index: 0,
            weight: 0.0,
            offset: Vec3::ZERO,
        }; 4];

        let count = sorted.len().min(4);
        let mut total = 0.0f32;
        for (dst, src) in out.iter_mut().take(count).zip(sorted.iter()) {
            *dst = *src;
            total += src.weight;
        }
        if total > 1e-6 {
            for w in out.iter_mut().take(count) {
                w.weight /= total;
            }
        }
        out
    }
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
    /// Triangle index triples `[i0, i1, i2]`.
    pub triangles: Vec<[u32; 3]>,
    /// Continuous LOD vertex collapse map (`collapse_map[v] = target_v` when collapsing `v`).
    pub collapse_map: Vec<u32>,
    /// Bone indices referenced by vertices in this surface.
    pub bone_references: Vec<u32>,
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

        let mut surfaces = Vec::with_capacity(num_surfaces);
        let mut surf_start = ofs_surfaces;
        for _ in 0..num_surfaces {
            let (surface, next_offset) = parse_mdm_surface(bytes, surf_start, ofs_end)?;
            surfaces.push(surface);
            surf_start = next_offset;
        }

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

    /// Compute the target vertex count for a given camera distance using `lod_scale` / `lod_bias`.
    #[must_use]
    pub fn lod_vertex_count(&self, surface: &MdmSurface, lod_fraction: f32) -> usize {
        let frac = (lod_fraction * self.lod_scale + self.lod_bias).clamp(0.0, 1.0);
        let max_v = surface.vertices.len();
        let min_v = surface.min_lod.min(max_v);
        let span = max_v.saturating_sub(min_v) as f32;
        min_v + (span * (1.0 - frac)).round() as usize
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
    let mut uvs = Vec::with_capacity(active_verts);

    let num_bones = pose.bone_matrices.len();

    for vert in surface.vertices.iter().take(active_verts) {
        let mut pos = Vec3::ZERO;
        let mut normal = Vec3::ZERO;

        for w in &vert.weights {
            let bone_idx = w.bone_index as usize;
            let bone_mat =
                pose.bone_matrices
                    .get(bone_idx)
                    .ok_or(ModelError::InvalidBoneIndex {
                        context: "mdm.skin_surface.weight",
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
    if active_verts == total_verts {
        for &[i0, i1, i2] in &surface.triangles {
            indices.push(i0);
            indices.push(i1);
            indices.push(i2);
        }
    } else {
        for &[mut i0, mut i1, mut i2] in &surface.triangles {
            i0 = collapse_vertex(i0, active_verts, &surface.collapse_map);
            i1 = collapse_vertex(i1, active_verts, &surface.collapse_map);
            i2 = collapse_vertex(i2, active_verts, &surface.collapse_map);
            if i0 != i1 && i1 != i2 && i0 != i2 {
                indices.push(i0);
                indices.push(i1);
                indices.push(i2);
            }
        }
    }

    Ok(EvaluatedMesh {
        positions,
        normals,
        uvs,
        indices,
    })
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

/// Evaluate a bone-attached [`MdmTag`] into a model-space [`TagTransform`] using `pose`.
pub fn evaluate_tag(tag: &MdmTag, pose: &SkeletonPose) -> Result<TagTransform, ModelError> {
    let bone_idx = tag.bone_index as usize;
    let bone_mat = pose
        .bone_matrices
        .get(bone_idx)
        .ok_or(ModelError::InvalidBoneIndex {
            context: "mdm.evaluate_tag",
            index: tag.bone_index as i32,
            num_bones: pose.bone_matrices.len(),
        })?;

    let bone_rot = Mat3::from_mat4(*bone_mat);
    let origin = bone_mat.transform_point3(tag.offset);
    let axis = bone_rot * tag.axis;

    Ok(TagTransform {
        name: tag.name.clone(),
        origin,
        axis,
    })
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

    // Variable-length vertices within [ofs_verts..surf_end]
    let ofs_verts = checked_offset(surf_start, ofs_verts_rel, surf_end, "mdm.surface.ofs_verts")?;
    let mut vert_reader = BinReader::at(&bytes[..surf_end], ofs_verts, "mdm.surface.verts")?;
    let mut vertices = Vec::with_capacity(num_verts);
    for _ in 0..num_verts {
        let normal = vert_reader.read_vec3("mdm.vert.normal")?;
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

        let mut weights = Vec::with_capacity(num_weights);
        for _ in 0..num_weights {
            let bone_index = non_negative_count(
                vert_reader.read_i32("mdm.weight.bone_index")?,
                "mdm.weight.bone_index",
            )? as u32;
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
            weights,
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
            triangles,
            collapse_map,
            bone_references,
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
