//! Loader and frame-interpolating evaluator for id Tech 3 / W:ET `.md3` models.

use etgold_vfs::Vfs;
use glam::{Vec2, Vec3};

use crate::error::ModelError;
use crate::mdc::{MDC_MAGIC, MdcModel};
use crate::skin::SkinMapping;
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, MD3_XYZ_SCALE, TagPose, TagTransform, checked_offset,
    checked_span, checked_vert_index, decode_md3_normal, non_negative_count,
};

/// `.md3` magic identifier (`"IDP3"`).
pub const MD3_MAGIC: &[u8; 4] = b"IDP3";

/// Supported `.md3` format version (`15`).
pub const MD3_VERSION: i32 = 15;

const MD3_HEADER_SIZE: usize = 108;
pub(crate) const MD3_FRAME_SIZE: usize = 56;
const MD3_TAG_SIZE: usize = 112;
const MD3_SURFACE_HEADER_SIZE: usize = 108;
pub(crate) const MD3_SHADER_SIZE: usize = 68;
pub(crate) const MD3_TRIANGLE_SIZE: usize = 12;
pub(crate) const MD3_UV_SIZE: usize = 8;
pub(crate) const MD3_VERTEX_SIZE: usize = 8;

/// Bounding volume and metadata for a single `.md3` animation frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Md3Frame {
    /// Axis-aligned bounding box minimum corner.
    pub mins: Vec3,
    /// Axis-aligned bounding box maximum corner.
    pub maxs: Vec3,
    /// Local origin offset for this frame.
    pub local_origin: Vec3,
    /// Bounding sphere radius.
    pub radius: f32,
    /// Frame name (up to 16 ASCII bytes in binary).
    pub name: String,
}

/// Shader entry embedded in an `.md3` surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Md3Shader {
    /// Shader or texture path.
    pub name: String,
    /// Runtime shader handle slot from the binary (usually 0 on disk).
    pub shader_index: i32,
}

/// Compressed `.md3` vertex (`1/64` fixed-point XYZ + spherical 16-bit normal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Md3Vertex {
    /// Compressed coordinates scaled by [`MD3_XYZ_SCALE`] (`1.0 / 64.0`).
    pub xyz: [i16; 3],
    /// Spherical `lat`/`long` encoded unit normal.
    pub normal_encoded: u16,
}

impl Md3Vertex {
    /// Unpack compressed coordinates into model-space [`Vec3`].
    #[inline]
    #[must_use]
    pub fn position(&self) -> Vec3 {
        Vec3::new(
            f32::from(self.xyz[0]) * MD3_XYZ_SCALE,
            f32::from(self.xyz[1]) * MD3_XYZ_SCALE,
            f32::from(self.xyz[2]) * MD3_XYZ_SCALE,
        )
    }

    /// Decode spherical `lat`/`long` normal into a unit [`Vec3`].
    #[inline]
    #[must_use]
    pub fn normal(&self) -> Vec3 {
        decode_md3_normal(self.normal_encoded)
    }
}

/// Single drawable mesh surface inside an `.md3` model.
#[derive(Debug, Clone, PartialEq)]
pub struct Md3Surface {
    /// Surface identifier (used by `.skin` shader overrides).
    pub name: String,
    /// Surface flags bitmask.
    pub flags: i32,
    /// Number of animation frames stored for this surface.
    pub num_frames: usize,
    /// Number of vertices per frame.
    pub num_verts: usize,
    /// Embedded shader references.
    pub shaders: Vec<Md3Shader>,
    /// Triangle index triples `[i0, i1, i2]` (all validated `< num_verts`).
    pub triangles: Vec<[u32; 3]>,
    /// Per-vertex texture coordinates `[u, v]` (length = `num_verts`).
    pub uvs: Vec<[f32; 2]>,
    /// Flattened frame-major vertex array (`frame * num_verts + vert_idx`).
    pub vertices: Vec<Md3Vertex>,
}

impl Md3Surface {
    /// Slice of vertices belonging to `frame`.
    #[must_use]
    pub fn frame_vertices(&self, frame: usize) -> Option<&[Md3Vertex]> {
        if frame >= self.num_frames {
            return None;
        }
        let start = frame.checked_mul(self.num_verts)?;
        let end = start.checked_add(self.num_verts)?;
        self.vertices.get(start..end)
    }

    /// Default shader name from this surface's first shader slot, if any.
    #[must_use]
    pub fn default_shader(&self) -> Option<&str> {
        self.shaders
            .first()
            .map(|s| s.name.as_str())
            .filter(|s| !s.is_empty())
    }
}

/// Parsed id Tech 3 / W:ET `.md3` model.
#[derive(Debug, Clone, PartialEq)]
pub struct Md3Model {
    /// Internal model name stored in the header.
    pub name: String,
    /// Model flags bitmask.
    pub flags: i32,
    /// Number of tags per frame.
    pub num_tags: usize,
    /// Per-frame bounding volumes and metadata.
    pub frames: Vec<Md3Frame>,
    /// Deduplicated tag names (length = `num_tags`, from frame 0).
    pub tag_names: Vec<String>,
    /// Flattened frame-major tag poses (`frame * num_tags + tag_idx`).
    pub tag_poses: Vec<TagPose>,
    /// Mesh surfaces.
    pub surfaces: Vec<Md3Surface>,
}

impl Md3Model {
    /// Parse an `.md3` binary payload with strict bounds validation on all offsets and counts.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.len() < MD3_HEADER_SIZE {
            return Err(ModelError::UnexpectedEof {
                context: "md3.header",
                required: MD3_HEADER_SIZE,
                available: bytes.len(),
            });
        }

        let mut reader = BinReader::new(bytes);
        let magic = reader.read_array::<4>("md3.ident")?;
        if &magic != MD3_MAGIC {
            return Err(ModelError::InvalidMagic {
                format: "MD3",
                expected: "IDP3",
                found: magic,
            });
        }

        let version = reader.read_i32("md3.version")?;
        if version != MD3_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "MD3",
                expected: MD3_VERSION,
                found: version,
            });
        }

        let name = reader.read_cstr(MAX_QPATH, "md3.name")?;
        let flags = reader.read_i32("md3.flags")?;
        let num_frames = non_negative_count(reader.read_i32("md3.num_frames")?, "md3.num_frames")?;
        let num_tags = non_negative_count(reader.read_i32("md3.num_tags")?, "md3.num_tags")?;
        let num_surfaces =
            non_negative_count(reader.read_i32("md3.num_surfaces")?, "md3.num_surfaces")?;
        let _num_skins = non_negative_count(reader.read_i32("md3.num_skins")?, "md3.num_skins")?;

        let ofs_frames_raw = reader.read_i32("md3.ofs_frames")?;
        let ofs_tags_raw = reader.read_i32("md3.ofs_tags")?;
        let ofs_surfaces_raw = reader.read_i32("md3.ofs_surfaces")?;
        let ofs_end = checked_offset(
            0,
            reader.read_i32("md3.ofs_end")?,
            bytes.len(),
            "md3.ofs_end",
        )?;

        let ofs_frames = checked_offset(0, ofs_frames_raw, ofs_end, "md3.ofs_frames")?;
        let ofs_tags = checked_offset(0, ofs_tags_raw, ofs_end, "md3.ofs_tags")?;
        let ofs_surfaces = checked_offset(0, ofs_surfaces_raw, ofs_end, "md3.ofs_surfaces")?;

        // Parse frames
        checked_span(
            ofs_frames,
            num_frames,
            MD3_FRAME_SIZE,
            ofs_end,
            "md3.frames",
        )?;
        let mut frame_reader = BinReader::at(bytes, ofs_frames, "md3.frames")?;
        let mut frames = Vec::with_capacity(num_frames);
        for _ in 0..num_frames {
            let mins = frame_reader.read_vec3("md3.frame.mins")?;
            let maxs = frame_reader.read_vec3("md3.frame.maxs")?;
            let local_origin = frame_reader.read_vec3("md3.frame.local_origin")?;
            let radius = frame_reader.read_f32("md3.frame.radius")?;
            let frame_name = frame_reader.read_cstr(16, "md3.frame.name")?;
            frames.push(Md3Frame {
                mins,
                maxs,
                local_origin,
                radius,
                name: frame_name,
            });
        }

        // Parse tags (num_frames * num_tags), deduplicating names from frame 0
        let total_tags = num_frames
            .checked_mul(num_tags)
            .ok_or(ModelError::InvalidOffset {
                context: "md3.tags",
                offset: num_frames as i64,
                size: ofs_end,
            })?;
        checked_span(ofs_tags, total_tags, MD3_TAG_SIZE, ofs_end, "md3.tags")?;
        let mut tag_reader = BinReader::at(bytes, ofs_tags, "md3.tags")?;
        let mut tag_names = Vec::with_capacity(if num_frames > 0 { num_tags } else { 0 });
        let mut tag_poses = Vec::with_capacity(total_tags);
        for i in 0..total_tags {
            if i < num_tags {
                tag_names.push(tag_reader.read_cstr(MAX_QPATH, "md3.tag.name")?);
            } else {
                let _ = tag_reader.read_bytes(MAX_QPATH, "md3.tag.name")?;
            }
            let origin = tag_reader.read_vec3("md3.tag.origin")?;
            let axis = tag_reader.read_axis("md3.tag.axis")?;
            tag_poses.push(TagPose { origin, axis });
        }

        // Parse surfaces chained by ofs_end
        checked_span(
            ofs_surfaces,
            num_surfaces,
            MD3_SURFACE_HEADER_SIZE,
            ofs_end,
            "md3.surfaces",
        )?;
        let mut surfaces = Vec::with_capacity(num_surfaces);
        let mut surf_start = ofs_surfaces;
        for _ in 0..num_surfaces {
            let (surface, next_offset) = parse_md3_surface(bytes, surf_start, ofs_end)?;
            surfaces.push(surface);
            surf_start = next_offset;
        }

        Ok(Self {
            name,
            flags,
            num_tags,
            frames,
            tag_names,
            tag_poses,
            surfaces,
        })
    }

    /// Parse `.md3` (`IDP3`) or compressed `.mdc` (`IDPC`) bytes, dispatching on the magic
    /// number (`RE_RegisterModel`); `.mdc` payloads are decompressed via [`MdcModel::try_to_md3`].
    pub fn from_bytes_any(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.get(..4) == Some(MDC_MAGIC.as_slice()) {
            return MdcModel::from_bytes(bytes)?.try_to_md3();
        }
        Self::from_bytes(bytes)
    }

    /// Load and parse an `.md3` model from the virtual filesystem.
    ///
    /// Mirrors ET:Legacy `RE_RegisterModel` (`tr_model.c`, "try MD3 first (changed order for
    /// 2.76)"): for `.md3`/`.mdc` paths the `.md3` sibling is always tried first and the `.mdc`
    /// second, whichever extension was requested, so a pk3 shipping `foo.md3` overrides a stock
    /// `foo.mdc` (#29). Whichever is found is decoded by its magic number; when neither exists
    /// the error names the requested path.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = match mesh_path_candidates(path) {
            Some([md3, mdc]) => match vfs.read_bytes(&md3) {
                Ok(bytes) => bytes,
                Err(md3_err) => match vfs.read_bytes(&mdc) {
                    Ok(bytes) => bytes,
                    Err(mdc_err) => {
                        let requested_mdc = path.to_ascii_lowercase().ends_with(".mdc");
                        return Err(if requested_mdc { mdc_err } else { md3_err }.into());
                    }
                },
            },
            None => vfs.read_bytes(path)?,
        };
        Self::from_bytes_any(&bytes)
    }

    /// Find a surface index by name (case-insensitive).
    #[must_use]
    pub fn find_surface(&self, name: &str) -> Option<usize> {
        self.surfaces
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(name))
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
        surface.default_shader()
    }

    /// Evaluate and interpolate a surface's positions and normals between `old_frame` and `frame`
    /// directly into caller-provided buffers (reusing capacity, without copying static UVs/indices).
    ///
    /// Follows id Tech 3 `backlerp` convention:
    /// - `backlerp = 0.0` produces 100% `frame`
    /// - `backlerp = 1.0` produces 100% `old_frame`
    pub fn evaluate_surface_into(
        &self,
        surface_idx: usize,
        old_frame: usize,
        frame: usize,
        backlerp: f32,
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

        if old_frame >= surface.num_frames {
            return Err(ModelError::InvalidFrameIndex {
                frame: old_frame,
                num_frames: surface.num_frames,
            });
        }
        if frame >= surface.num_frames {
            return Err(ModelError::InvalidFrameIndex {
                frame,
                num_frames: surface.num_frames,
            });
        }

        let backlerp = backlerp.clamp(0.0, 1.0);
        positions.clear();
        normals.clear();
        positions.reserve(surface.num_verts);
        normals.reserve(surface.num_verts);

        if old_frame == frame || backlerp == 0.0 || backlerp == 1.0 {
            let target_frame = if backlerp == 1.0 { old_frame } else { frame };
            let verts =
                surface
                    .frame_vertices(target_frame)
                    .ok_or(ModelError::InvalidFrameIndex {
                        frame: target_frame,
                        num_frames: surface.num_frames,
                    })?;
            for v in verts {
                positions.push(v.position());
                normals.push(v.normal());
            }
            return Ok(());
        }

        let frontlerp = 1.0 - backlerp;

        let old_verts = surface
            .frame_vertices(old_frame)
            .ok_or(ModelError::InvalidFrameIndex {
                frame: old_frame,
                num_frames: surface.num_frames,
            })?;
        let new_verts = surface
            .frame_vertices(frame)
            .ok_or(ModelError::InvalidFrameIndex {
                frame,
                num_frames: surface.num_frames,
            })?;

        for (old_v, new_v) in old_verts.iter().zip(new_verts.iter()) {
            let pos = old_v.position() * backlerp + new_v.position() * frontlerp;
            let new_n = new_v.normal();
            let blended_n = old_v.normal() * backlerp + new_n * frontlerp;
            let normal = {
                let n = blended_n.normalize_or_zero();
                if n.length_squared() > 0.0 { n } else { new_n }
            };
            positions.push(pos);
            normals.push(normal);
        }

        Ok(())
    }

    /// Evaluate and interpolate a surface mesh between `old_frame` and `frame`.
    ///
    /// Follows id Tech 3 `backlerp` convention:
    /// - `backlerp = 0.0` produces 100% `frame`
    /// - `backlerp = 1.0` produces 100% `old_frame`
    pub fn evaluate_surface(
        &self,
        surface_idx: usize,
        old_frame: usize,
        frame: usize,
        backlerp: f32,
    ) -> Result<EvaluatedMesh, ModelError> {
        let surface = self
            .surfaces
            .get(surface_idx)
            .ok_or(ModelError::InvalidSurfaceIndex {
                surface: surface_idx,
                num_surfaces: self.surfaces.len(),
            })?;

        let mut positions = Vec::with_capacity(surface.num_verts);
        let mut normals = Vec::with_capacity(surface.num_verts);
        self.evaluate_surface_into(
            surface_idx,
            old_frame,
            frame,
            backlerp,
            &mut positions,
            &mut normals,
        )?;

        let uvs = surface.uvs.iter().map(|&[u, v]| Vec2::new(u, v)).collect();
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
        self.tag_names
            .iter()
            .position(|tag_name| tag_name.eq_ignore_ascii_case(name))
    }

    /// Interpolate a tag pose by index between `old_frame` and `frame` without allocating.
    ///
    /// Uses `backlerp = 0.0` for 100% `frame` and `backlerp = 1.0` for 100% `old_frame`.
    #[must_use]
    pub fn interpolate_tag_pose_by_index(
        &self,
        tag_idx: usize,
        old_frame: usize,
        frame: usize,
        backlerp: f32,
    ) -> Option<TagPose> {
        if self.num_tags == 0
            || tag_idx >= self.num_tags
            || old_frame >= self.frames.len()
            || frame >= self.frames.len()
        {
            return None;
        }

        let back = backlerp.clamp(0.0, 1.0);
        if old_frame == frame || back == 0.0 {
            let idx = frame.checked_mul(self.num_tags)?.checked_add(tag_idx)?;
            return self.tag_poses.get(idx).copied();
        }
        if back == 1.0 {
            let idx = old_frame.checked_mul(self.num_tags)?.checked_add(tag_idx)?;
            return self.tag_poses.get(idx).copied();
        }

        let old_idx = old_frame.checked_mul(self.num_tags)?.checked_add(tag_idx)?;
        let new_idx = frame.checked_mul(self.num_tags)?.checked_add(tag_idx)?;
        let old_pose = self.tag_poses.get(old_idx)?;
        let new_pose = self.tag_poses.get(new_idx)?;
        Some(old_pose.lerp(new_pose, 1.0 - back))
    }

    /// Interpolate a named tag pose between `old_frame` and `frame` without allocating.
    ///
    /// Uses `backlerp = 0.0` for 100% `frame` and `backlerp = 1.0` for 100% `old_frame`.
    /// Tag lookup is case-insensitive.
    #[must_use]
    pub fn interpolate_tag_pose(
        &self,
        name: &str,
        old_frame: usize,
        frame: usize,
        backlerp: f32,
    ) -> Option<TagPose> {
        let tag_idx = self.find_tag_index(name)?;
        self.interpolate_tag_pose_by_index(tag_idx, old_frame, frame, backlerp)
    }

    /// Retrieve a named tag transform at `frame` (case-insensitive).
    #[must_use]
    pub fn tag(&self, name: &str, frame: usize) -> Option<TagTransform> {
        let tag_idx = self.find_tag_index(name)?;
        let pose = self.interpolate_tag_pose_by_index(tag_idx, frame, frame, 0.0)?;
        Some(pose.with_name(self.tag_names[tag_idx].clone()))
    }

    /// Interpolate a named tag transform between `old_frame` and `frame`.
    ///
    /// Uses `backlerp = 0.0` for 100% `frame` and `backlerp = 1.0` for 100% `old_frame`.
    /// Tag lookup is case-insensitive. Returns `None` if either frame is out of range or the tag
    /// does not exist.
    #[must_use]
    pub fn interpolate_tag(
        &self,
        name: &str,
        old_frame: usize,
        frame: usize,
        backlerp: f32,
    ) -> Option<TagTransform> {
        let tag_idx = self.find_tag_index(name)?;
        let pose = self.interpolate_tag_pose_by_index(tag_idx, old_frame, frame, backlerp)?;
        Some(pose.with_name(self.tag_names[tag_idx].clone()))
    }
}

/// `[".md3", ".mdc"]` lookup candidates for a mesh path ending in `.md3` or `.mdc`.
#[must_use]
pub fn mesh_path_candidates(path: &str) -> Option<[String; 2]> {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".md3") || lower.ends_with(".mdc")) {
        return None;
    }
    let stem = &path[..path.len() - 1];
    Some([format!("{stem}3"), format!("{stem}c")])
}

fn parse_md3_surface(
    bytes: &[u8],
    surf_start: usize,
    file_end: usize,
) -> Result<(Md3Surface, usize), ModelError> {
    if surf_start
        .checked_add(MD3_SURFACE_HEADER_SIZE)
        .is_none_or(|end| end > file_end)
    {
        return Err(ModelError::UnexpectedEof {
            context: "md3.surface.header",
            required: MD3_SURFACE_HEADER_SIZE,
            available: file_end.saturating_sub(surf_start),
        });
    }

    let mut reader = BinReader::at(bytes, surf_start, "md3.surface.header")?;
    let ident = reader.read_array::<4>("md3.surface.ident")?;
    if &ident != MD3_MAGIC {
        return Err(ModelError::InvalidMagic {
            format: "MD3 surface",
            expected: "IDP3",
            found: ident,
        });
    }

    let name = reader.read_cstr(MAX_QPATH, "md3.surface.name")?;
    let flags = reader.read_i32("md3.surface.flags")?;
    let num_frames = non_negative_count(
        reader.read_i32("md3.surface.num_frames")?,
        "md3.surface.num_frames",
    )?;
    let num_shaders = non_negative_count(
        reader.read_i32("md3.surface.num_shaders")?,
        "md3.surface.num_shaders",
    )?;
    let num_verts = non_negative_count(
        reader.read_i32("md3.surface.num_verts")?,
        "md3.surface.num_verts",
    )?;
    let num_triangles = non_negative_count(
        reader.read_i32("md3.surface.num_triangles")?,
        "md3.surface.num_triangles",
    )?;

    let ofs_triangles_rel = reader.read_i32("md3.surface.ofs_triangles")?;
    let ofs_shaders_rel = reader.read_i32("md3.surface.ofs_shaders")?;
    let ofs_st_rel = reader.read_i32("md3.surface.ofs_st")?;
    let ofs_xyznormal_rel = reader.read_i32("md3.surface.ofs_xyznormal")?;
    let ofs_end_rel = reader.read_i32("md3.surface.ofs_end")?;

    if ofs_end_rel < MD3_SURFACE_HEADER_SIZE as i32 {
        return Err(ModelError::InvalidOffset {
            context: "md3.surface.ofs_end",
            offset: i64::from(ofs_end_rel),
            size: file_end.saturating_sub(surf_start),
        });
    }
    let surf_end = checked_offset(surf_start, ofs_end_rel, file_end, "md3.surface.ofs_end")?;

    // Shaders
    let ofs_shaders = checked_offset(
        surf_start,
        ofs_shaders_rel,
        surf_end,
        "md3.surface.ofs_shaders",
    )?;
    checked_span(
        ofs_shaders,
        num_shaders,
        MD3_SHADER_SIZE,
        surf_end,
        "md3.surface.shaders",
    )?;
    let mut shader_reader = BinReader::at(bytes, ofs_shaders, "md3.surface.shaders")?;
    let mut shaders = Vec::with_capacity(num_shaders);
    for _ in 0..num_shaders {
        let shader_name = shader_reader.read_cstr(MAX_QPATH, "md3.shader.name")?;
        let shader_index = shader_reader.read_i32("md3.shader.index")?;
        shaders.push(Md3Shader {
            name: shader_name,
            shader_index,
        });
    }

    // Triangles
    let ofs_triangles = checked_offset(
        surf_start,
        ofs_triangles_rel,
        surf_end,
        "md3.surface.ofs_triangles",
    )?;
    checked_span(
        ofs_triangles,
        num_triangles,
        MD3_TRIANGLE_SIZE,
        surf_end,
        "md3.surface.triangles",
    )?;
    let mut tri_reader = BinReader::at(bytes, ofs_triangles, "md3.surface.triangles")?;
    let mut triangles = Vec::with_capacity(num_triangles);
    for _ in 0..num_triangles {
        let i0 = checked_vert_index(tri_reader.read_i32("md3.tri.i0")?, num_verts, &name)?;
        let i1 = checked_vert_index(tri_reader.read_i32("md3.tri.i1")?, num_verts, &name)?;
        let i2 = checked_vert_index(tri_reader.read_i32("md3.tri.i2")?, num_verts, &name)?;
        triangles.push([i0, i1, i2]);
    }

    // Texture coordinates
    let ofs_st = checked_offset(surf_start, ofs_st_rel, surf_end, "md3.surface.ofs_st")?;
    checked_span(ofs_st, num_verts, MD3_UV_SIZE, surf_end, "md3.surface.uvs")?;
    let mut uv_reader = BinReader::at(bytes, ofs_st, "md3.surface.uvs")?;
    let mut uvs = Vec::with_capacity(num_verts);
    for _ in 0..num_verts {
        let u = uv_reader.read_f32("md3.uv.u")?;
        let v = uv_reader.read_f32("md3.uv.v")?;
        uvs.push([u, v]);
    }

    // Compressed vertices (num_frames * num_verts)
    let total_verts = num_frames
        .checked_mul(num_verts)
        .ok_or(ModelError::InvalidOffset {
            context: "md3.surface.vertices",
            offset: num_frames as i64,
            size: surf_end,
        })?;
    let ofs_xyz = checked_offset(
        surf_start,
        ofs_xyznormal_rel,
        surf_end,
        "md3.surface.ofs_xyznormal",
    )?;
    checked_span(
        ofs_xyz,
        total_verts,
        MD3_VERTEX_SIZE,
        surf_end,
        "md3.surface.vertices",
    )?;
    let mut vert_reader = BinReader::at(bytes, ofs_xyz, "md3.surface.vertices")?;
    let mut vertices = Vec::with_capacity(total_verts);
    for _ in 0..total_verts {
        let x = vert_reader.read_i16("md3.vert.x")?;
        let y = vert_reader.read_i16("md3.vert.y")?;
        let z = vert_reader.read_i16("md3.vert.z")?;
        let normal_encoded = vert_reader.read_u16("md3.vert.normal")?;
        vertices.push(Md3Vertex {
            xyz: [x, y, z],
            normal_encoded,
        });
    }

    Ok((
        Md3Surface {
            name,
            flags,
            num_frames,
            num_verts,
            shaders,
            triangles,
            uvs,
            vertices,
        },
        surf_end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_forged_surface_count_without_allocating() {
        let mut bytes = Vec::with_capacity(MD3_HEADER_SIZE);
        bytes.extend_from_slice(MD3_MAGIC);
        bytes.extend_from_slice(&MD3_VERSION.to_le_bytes());
        bytes.extend_from_slice(&[0u8; MAX_QPATH]);
        for field in [0i32, 0, 0, i32::MAX, 0, 108, 108, 108, 108] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        assert_eq!(bytes.len(), MD3_HEADER_SIZE);
        assert!(Md3Model::from_bytes(&bytes).is_err());
    }
}
