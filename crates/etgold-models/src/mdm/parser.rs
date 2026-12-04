use etgold_vfs::Vfs;
use glam::{Mat3, Vec3};

use crate::error::ModelError;
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, MAX_QPATH, checked_offset, checked_span, checked_vert_index, non_negative_count,
};

use super::cpu_skin::top_four_weights;

/// `.mdm` magic identifier (`"MDMW"`).
pub const MDM_MAGIC: &[u8; 4] = b"MDMW";

/// Supported `.mdm` format version (`3`).
pub const MDM_VERSION: i32 = 3;

pub(super) const MDM_HEADER_SIZE: usize = 100;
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
    /// Computed at parse time by [`MdmModel::from_bytes`] so [`super::skin_surface_into`] can
    /// validate bone bounds in O(1) before the vertex loop. Callers constructing `MdmSurface`
    /// manually must keep this at least as large as every `w.bone_index` in `weights`.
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
