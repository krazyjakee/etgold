//! Loader and evaluator for W:ET compressed `.mdc` models (`R_LoadMDC` / `tr_surface.c`
//! `LerpCMeshVertexes`).
//!
//! An `.mdc` stores a handful of full-precision `.md3`-style *base frames* plus per-vertex
//! 8-bit-per-axis *compressed offsets* for every other frame. [`MdcModel::to_md3`] decompresses
//! the model into an [`Md3Model`] so it can use the shared `.md3` mesh path; the exact float
//! decode is available through [`MdcSurface::decode_vertex`] / [`MdcModel::evaluate_surface`].

use etgold_vfs::Vfs;
use glam::{Vec2, Vec3};

use crate::anorms::MDC_ANORMALS;
use crate::error::ModelError;
use crate::md3::{Md3Frame, Md3Model, Md3Shader, Md3Surface, Md3Vertex};
use crate::types::{
    BinReader, EvaluatedMesh, MAX_QPATH, MD3_XYZ_SCALE, TagTransform, angles_to_axis,
    checked_offset, checked_span, checked_vert_index, decode_md3_normal, encode_md3_normal,
    non_negative_count,
};

/// `.mdc` magic identifier (`"IDPC"`).
pub const MDC_MAGIC: &[u8; 4] = b"IDPC";
/// Supported `.mdc` format version (`2`).
pub const MDC_VERSION: i32 = 2;
/// Compressed tag angle scale (`MDC_TAG_ANGLE_SCALE = 360 / 32700`).
pub const MDC_TAG_ANGLE_SCALE: f32 = 360.0 / 32700.0;
/// Compressed offset bias (`MDC_MAX_OFS`).
pub const MDC_MAX_OFS: f32 = 127.0;
/// Compressed offset scale in world units (`MDC_DIST_SCALE`).
pub const MDC_DIST_SCALE: f32 = 0.05;

const MDC_HEADER_SIZE: usize = 112;
const MDC_SURFACE_HEADER_SIZE: usize = 124;
const MD3_FRAME_SIZE: usize = 56;
const MDC_TAG_SIZE: usize = 12;
const MD3_SHADER_SIZE: usize = 68;
const MD3_TRIANGLE_SIZE: usize = 12;
const MD3_UV_SIZE: usize = 8;
const MD3_VERTEX_SIZE: usize = 8;

/// Decode a packed `mdcXyzCompressed_t::ofsVec` into `(offset, normal)`
/// (`R_MDC_DecodeXyzCompressed`).
#[must_use]
pub fn decode_mdc_offset(ofs_vec: u32) -> (Vec3, Vec3) {
    let axis = |shift: u32| (((ofs_vec >> shift) & 255) as f32 - MDC_MAX_OFS) * MDC_DIST_SCALE;
    let n = MDC_ANORMALS[(ofs_vec >> 24) as usize];
    (
        Vec3::new(axis(0), axis(8), axis(16)),
        Vec3::new(n[0], n[1], n[2]),
    )
}

/// Compressed `.mdc` tag (`mdcTag_t`): `1/64` origin and `MDC_TAG_ANGLE_SCALE` Euler angles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MdcTag {
    /// Origin in `1/64` units.
    pub xyz: [i16; 3],
    /// `(pitch, yaw, roll)` in `MDC_TAG_ANGLE_SCALE` units.
    pub angles: [i16; 3],
}

impl MdcTag {
    /// Decompress into a named [`TagTransform`] (`R_GetTag` MDC branch).
    #[must_use]
    pub fn to_transform(&self, name: &str) -> TagTransform {
        let origin = Vec3::new(
            f32::from(self.xyz[0]),
            f32::from(self.xyz[1]),
            f32::from(self.xyz[2]),
        ) * MD3_XYZ_SCALE;
        let angles = Vec3::new(
            f32::from(self.angles[0]),
            f32::from(self.angles[1]),
            f32::from(self.angles[2]),
        ) * MDC_TAG_ANGLE_SCALE;
        TagTransform {
            name: name.to_owned(),
            origin,
            axis: angles_to_axis(angles),
        }
    }
}

/// One `.mdc` surface with base frames and compressed frame offsets.
#[derive(Debug, Clone, PartialEq)]
pub struct MdcSurface {
    /// Lower-cased surface name with any trailing `_N` stripped (as `R_LoadMDC`).
    pub name: String,
    /// Surface flags.
    pub flags: i32,
    /// Vertices per frame.
    pub num_verts: usize,
    /// Embedded shaders.
    pub shaders: Vec<Md3Shader>,
    /// Validated triangle indices.
    pub triangles: Vec<[u32; 3]>,
    /// Texture coordinates (`num_verts`).
    pub uvs: Vec<[f32; 2]>,
    /// Full-precision base frames (`num_base_frames * num_verts`).
    pub base_vertices: Vec<Md3Vertex>,
    /// Packed compressed offsets (`num_comp_frames * num_verts`).
    pub comp_vertices: Vec<u32>,
    /// Base frame index for every model frame.
    pub frame_base_frames: Vec<u16>,
    /// Compressed frame index for every model frame (`None` when the frame is a base frame).
    pub frame_comp_frames: Vec<Option<u16>>,
}

impl MdcSurface {
    /// Number of model frames this surface can evaluate.
    #[must_use]
    pub fn num_frames(&self) -> usize {
        self.frame_base_frames.len()
    }

    /// Exact float decode of `(position, normal)` for `vert` at `frame`, mirroring
    /// `LerpCMeshVertexes` with `backlerp = 0`.
    #[must_use]
    pub fn decode_vertex(&self, frame: usize, vert: usize) -> Option<(Vec3, Vec3)> {
        if vert >= self.num_verts {
            return None;
        }
        let base = usize::from(*self.frame_base_frames.get(frame)?);
        let base_v = self.base_vertices.get(base * self.num_verts + vert)?;
        let mut pos = base_v.position();
        match self.frame_comp_frames.get(frame).copied().flatten() {
            Some(comp) => {
                let packed = *self
                    .comp_vertices
                    .get(usize::from(comp) * self.num_verts + vert)?;
                let (ofs, normal) = decode_mdc_offset(packed);
                pos += ofs;
                Some((pos, normal))
            }
            None => Some((pos, decode_md3_normal(base_v.normal_encoded))),
        }
    }

    /// Decode every vertex of `frame`.
    #[must_use]
    pub fn decode_frame(&self, frame: usize) -> Option<Vec<(Vec3, Vec3)>> {
        (0..self.num_verts)
            .map(|v| self.decode_vertex(frame, v))
            .collect()
    }
}

/// Parsed W:ET `.mdc` model.
#[derive(Debug, Clone, PartialEq)]
pub struct MdcModel {
    /// Header model name.
    pub name: String,
    /// Model flags.
    pub flags: i32,
    /// Per-frame bounds (shared layout with `.md3`).
    pub frames: Vec<Md3Frame>,
    /// Tag names (listed once, version 2).
    pub tag_names: Vec<String>,
    /// Frame-major compressed tags (`frame * num_tags + tag`).
    pub tags: Vec<MdcTag>,
    /// Surfaces.
    pub surfaces: Vec<MdcSurface>,
}

impl MdcModel {
    /// Parse an `.mdc` payload with bounds validation on every offset and count.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        if bytes.len() < MDC_HEADER_SIZE {
            return Err(ModelError::UnexpectedEof {
                context: "mdc.header",
                required: MDC_HEADER_SIZE,
                available: bytes.len(),
            });
        }
        let mut r = BinReader::new(bytes);
        let magic = r.read_array::<4>("mdc.ident")?;
        if &magic != MDC_MAGIC {
            return Err(ModelError::InvalidMagic {
                format: "MDC",
                expected: "IDPC",
                found: magic,
            });
        }
        let version = r.read_i32("mdc.version")?;
        if version != MDC_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "MDC",
                expected: MDC_VERSION,
                found: version,
            });
        }
        let name = r.read_cstr(MAX_QPATH, "mdc.name")?;
        let flags = r.read_i32("mdc.flags")?;
        let num_frames_raw = r.read_i32("mdc.num_frames")?;
        let num_frames = non_negative_count(num_frames_raw, "mdc.num_frames")?;
        if num_frames == 0 {
            return Err(ModelError::InvalidCount {
                context: "mdc.num_frames",
                count: num_frames_raw,
            });
        }
        let num_tags = non_negative_count(r.read_i32("mdc.num_tags")?, "mdc.num_tags")?;
        let num_surfaces = non_negative_count(r.read_i32("mdc.num_surfaces")?, "mdc.num_surfaces")?;
        let _num_skins = r.read_i32("mdc.num_skins")?;
        let ofs_frames_raw = r.read_i32("mdc.ofs_frames")?;
        let ofs_tag_names_raw = r.read_i32("mdc.ofs_tag_names")?;
        let ofs_tags_raw = r.read_i32("mdc.ofs_tags")?;
        let ofs_surfaces_raw = r.read_i32("mdc.ofs_surfaces")?;
        let ofs_end = checked_offset(0, r.read_i32("mdc.ofs_end")?, bytes.len(), "mdc.ofs_end")?;

        let ofs_frames = checked_offset(0, ofs_frames_raw, ofs_end, "mdc.ofs_frames")?;
        checked_span(
            ofs_frames,
            num_frames,
            MD3_FRAME_SIZE,
            ofs_end,
            "mdc.frames",
        )?;
        let mut fr = BinReader::at(bytes, ofs_frames, "mdc.frames")?;
        let mut frames = Vec::with_capacity(num_frames);
        for _ in 0..num_frames {
            frames.push(Md3Frame {
                mins: fr.read_vec3("mdc.frame.mins")?,
                maxs: fr.read_vec3("mdc.frame.maxs")?,
                local_origin: fr.read_vec3("mdc.frame.local_origin")?,
                radius: fr.read_f32("mdc.frame.radius")?,
                name: fr.read_cstr(16, "mdc.frame.name")?,
            });
        }

        let ofs_tag_names = checked_offset(0, ofs_tag_names_raw, ofs_end, "mdc.ofs_tag_names")?;
        checked_span(ofs_tag_names, num_tags, MAX_QPATH, ofs_end, "mdc.tag_names")?;
        let mut tnr = BinReader::at(bytes, ofs_tag_names, "mdc.tag_names")?;
        let mut tag_names = Vec::with_capacity(num_tags);
        for _ in 0..num_tags {
            tag_names.push(tnr.read_cstr(MAX_QPATH, "mdc.tag_name")?);
        }

        let total_tags = num_frames
            .checked_mul(num_tags)
            .ok_or(ModelError::InvalidCount {
                context: "mdc.tags",
                count: num_frames_raw,
            })?;
        let ofs_tags = checked_offset(0, ofs_tags_raw, ofs_end, "mdc.ofs_tags")?;
        checked_span(ofs_tags, total_tags, MDC_TAG_SIZE, ofs_end, "mdc.tags")?;
        let mut tr = BinReader::at(bytes, ofs_tags, "mdc.tags")?;
        let mut tags = Vec::with_capacity(total_tags);
        for _ in 0..total_tags {
            let xyz = [
                tr.read_i16("mdc.tag.xyz")?,
                tr.read_i16("mdc.tag.xyz")?,
                tr.read_i16("mdc.tag.xyz")?,
            ];
            let angles = [
                tr.read_i16("mdc.tag.angles")?,
                tr.read_i16("mdc.tag.angles")?,
                tr.read_i16("mdc.tag.angles")?,
            ];
            tags.push(MdcTag { xyz, angles });
        }

        let mut surfaces = Vec::with_capacity(num_surfaces);
        let mut surf_start = checked_offset(0, ofs_surfaces_raw, ofs_end, "mdc.ofs_surfaces")?;
        for _ in 0..num_surfaces {
            let (surface, next) = parse_mdc_surface(bytes, surf_start, ofs_end, num_frames)?;
            surfaces.push(surface);
            surf_start = next;
        }

        Ok(Self {
            name,
            flags,
            frames,
            tag_names,
            tags,
            surfaces,
        })
    }

    /// Load and parse an `.mdc` from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        Self::from_bytes(&vfs.read_bytes(path)?)
    }

    /// Number of animation frames.
    #[must_use]
    pub fn num_frames(&self) -> usize {
        self.frames.len()
    }

    /// Decompressed tag `name` at `frame` (case-insensitive).
    #[must_use]
    pub fn tag(&self, name: &str, frame: usize) -> Option<TagTransform> {
        let idx = self
            .tag_names
            .iter()
            .position(|t| t.eq_ignore_ascii_case(name))?;
        let tag = self.tags.get(frame * self.tag_names.len() + idx)?;
        Some(tag.to_transform(&self.tag_names[idx]))
    }

    /// Exact float evaluation of `surface_idx` between `old_frame` and `frame`
    /// (`backlerp = 0` -> 100% `frame`, `1` -> 100% `old_frame`).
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
        let num_frames = surface.num_frames();
        let bad = |f| ModelError::InvalidFrameIndex {
            frame: f,
            num_frames,
        };
        let old = surface
            .decode_frame(old_frame)
            .ok_or_else(|| bad(old_frame))?;
        let new = surface.decode_frame(frame).ok_or_else(|| bad(frame))?;
        let back = backlerp.clamp(0.0, 1.0);
        let front = 1.0 - back;
        let (positions, normals): (Vec<Vec3>, Vec<Vec3>) = old
            .iter()
            .zip(&new)
            .map(|(&(op, on), &(np, nn))| {
                let n = (on * back + nn * front).normalize_or_zero();
                (op * back + np * front, if n == Vec3::ZERO { nn } else { n })
            })
            .unzip();
        Ok(EvaluatedMesh {
            positions,
            normals,
            uvs: surface.uvs.iter().map(|&[u, v]| Vec2::new(u, v)).collect(),
            indices: surface.triangles.iter().flatten().copied().collect(),
        })
    }

    /// Decompress into an [`Md3Model`] (positions re-quantized to `1/64`, error `<= 1/128`;
    /// normals re-encoded to `.md3` lat/long) so the shared `.md3` render path can be used.
    #[must_use]
    pub fn to_md3(&self) -> Md3Model {
        let num_frames = self.frames.len();
        let num_tags = self.tag_names.len();
        let mut tags = Vec::with_capacity(num_frames * num_tags);
        for frame in 0..num_frames {
            for (idx, name) in self.tag_names.iter().enumerate() {
                let tag = self.tags.get(frame * num_tags + idx).map_or_else(
                    || TagTransform {
                        name: name.clone(),
                        origin: Vec3::ZERO,
                        axis: glam::Mat3::IDENTITY,
                    },
                    |t| t.to_transform(name),
                );
                tags.push(tag);
            }
        }
        let surfaces = self
            .surfaces
            .iter()
            .map(|s| {
                let frames = s.num_frames();
                let mut vertices = Vec::with_capacity(frames * s.num_verts);
                for f in 0..frames {
                    for v in 0..s.num_verts {
                        let (p, n) = s.decode_vertex(f, v).unwrap_or((Vec3::ZERO, Vec3::Z));
                        let q =
                            |x: f32| (x / MD3_XYZ_SCALE).round().clamp(-32768.0, 32767.0) as i16;
                        vertices.push(Md3Vertex {
                            xyz: [q(p.x), q(p.y), q(p.z)],
                            normal_encoded: encode_md3_normal(n),
                        });
                    }
                }
                Md3Surface {
                    name: s.name.clone(),
                    flags: s.flags,
                    num_frames: frames,
                    num_verts: s.num_verts,
                    shaders: s.shaders.clone(),
                    triangles: s.triangles.clone(),
                    uvs: s.uvs.clone(),
                    vertices,
                }
            })
            .collect();
        Md3Model {
            name: self.name.clone(),
            flags: self.flags,
            num_tags,
            frames: self.frames.clone(),
            tags,
            surfaces,
        }
    }
}

/// Bounds-checked reader over `count * size` bytes at `start + rel` inside a surface.
fn surface_section<'b>(
    bytes: &'b [u8],
    start: usize,
    end: usize,
    rel: i32,
    count: usize,
    size: usize,
    ctx: &'static str,
) -> Result<BinReader<'b>, ModelError> {
    let ofs = checked_offset(start, rel, end, ctx)?;
    checked_span(ofs, count, size, end, ctx)?;
    BinReader::at(bytes, ofs, ctx)
}

fn parse_mdc_surface(
    bytes: &[u8],
    start: usize,
    file_end: usize,
    num_frames: usize,
) -> Result<(MdcSurface, usize), ModelError> {
    if start
        .checked_add(MDC_SURFACE_HEADER_SIZE)
        .is_none_or(|end| end > file_end)
    {
        return Err(ModelError::UnexpectedEof {
            context: "mdc.surface.header",
            required: MDC_SURFACE_HEADER_SIZE,
            available: file_end.saturating_sub(start),
        });
    }
    let mut r = BinReader::at(bytes, start, "mdc.surface.header")?;
    let _ident = r.read_array::<4>("mdc.surface.ident")?;
    let mut name = r
        .read_cstr(MAX_QPATH, "mdc.surface.name")?
        .to_ascii_lowercase();
    // R_LoadMDC: "strip off a trailing _1 or _2" (crutch for q3data).
    if name.len() > 2 && name.as_bytes()[name.len() - 2] == b'_' {
        name.truncate(name.len() - 2);
    }
    let flags = r.read_i32("mdc.surface.flags")?;
    let num_comp_frames = non_negative_count(
        r.read_i32("mdc.surface.num_comp_frames")?,
        "mdc.surface.num_comp_frames",
    )?;
    let num_base_frames = non_negative_count(
        r.read_i32("mdc.surface.num_base_frames")?,
        "mdc.surface.num_base_frames",
    )?;
    let num_shaders = non_negative_count(
        r.read_i32("mdc.surface.num_shaders")?,
        "mdc.surface.num_shaders",
    )?;
    let num_verts = non_negative_count(
        r.read_i32("mdc.surface.num_verts")?,
        "mdc.surface.num_verts",
    )?;
    let num_triangles = non_negative_count(
        r.read_i32("mdc.surface.num_triangles")?,
        "mdc.surface.num_triangles",
    )?;
    let ofs_triangles = r.read_i32("mdc.surface.ofs_triangles")?;
    let ofs_shaders = r.read_i32("mdc.surface.ofs_shaders")?;
    let ofs_st = r.read_i32("mdc.surface.ofs_st")?;
    let ofs_xyz = r.read_i32("mdc.surface.ofs_xyz_normals")?;
    let ofs_comp = r.read_i32("mdc.surface.ofs_xyz_compressed")?;
    let ofs_base_frames = r.read_i32("mdc.surface.ofs_frame_base_frames")?;
    let ofs_comp_frames = r.read_i32("mdc.surface.ofs_frame_comp_frames")?;
    let ofs_end_rel = r.read_i32("mdc.surface.ofs_end")?;
    if ofs_end_rel < MDC_SURFACE_HEADER_SIZE as i32 {
        return Err(ModelError::InvalidOffset {
            context: "mdc.surface.ofs_end",
            offset: i64::from(ofs_end_rel),
            size: file_end.saturating_sub(start),
        });
    }
    let end = checked_offset(start, ofs_end_rel, file_end, "mdc.surface.ofs_end")?;
    let section = |rel: i32, count: usize, size: usize, ctx: &'static str| {
        surface_section(bytes, start, end, rel, count, size, ctx)
    };

    let mut sr = section(
        ofs_shaders,
        num_shaders,
        MD3_SHADER_SIZE,
        "mdc.surface.shaders",
    )?;
    let mut shaders = Vec::with_capacity(num_shaders);
    for _ in 0..num_shaders {
        shaders.push(Md3Shader {
            name: sr.read_cstr(MAX_QPATH, "mdc.shader.name")?,
            shader_index: sr.read_i32("mdc.shader.index")?,
        });
    }

    let mut trr = section(
        ofs_triangles,
        num_triangles,
        MD3_TRIANGLE_SIZE,
        "mdc.surface.triangles",
    )?;
    let mut triangles = Vec::with_capacity(num_triangles);
    for _ in 0..num_triangles {
        triangles.push([
            checked_vert_index(trr.read_i32("mdc.tri")?, num_verts, &name)?,
            checked_vert_index(trr.read_i32("mdc.tri")?, num_verts, &name)?,
            checked_vert_index(trr.read_i32("mdc.tri")?, num_verts, &name)?,
        ]);
    }

    let mut ur = section(ofs_st, num_verts, MD3_UV_SIZE, "mdc.surface.st")?;
    let mut uvs = Vec::with_capacity(num_verts);
    for _ in 0..num_verts {
        uvs.push([ur.read_f32("mdc.st")?, ur.read_f32("mdc.st")?]);
    }

    let overflow = |ctx: &'static str| ModelError::InvalidOffset {
        context: ctx,
        offset: num_verts as i64,
        size: end,
    };
    let total_base = num_base_frames
        .checked_mul(num_verts)
        .ok_or_else(|| overflow("mdc.surface.xyz_normals"))?;
    let mut xr = section(
        ofs_xyz,
        total_base,
        MD3_VERTEX_SIZE,
        "mdc.surface.xyz_normals",
    )?;
    let mut base_vertices = Vec::with_capacity(total_base);
    for _ in 0..total_base {
        base_vertices.push(Md3Vertex {
            xyz: [
                xr.read_i16("mdc.xyz")?,
                xr.read_i16("mdc.xyz")?,
                xr.read_i16("mdc.xyz")?,
            ],
            normal_encoded: xr.read_u16("mdc.normal")?,
        });
    }

    let total_comp = num_comp_frames
        .checked_mul(num_verts)
        .ok_or_else(|| overflow("mdc.surface.xyz_compressed"))?;
    let mut cr = section(ofs_comp, total_comp, 4, "mdc.surface.xyz_compressed")?;
    let mut comp_vertices = Vec::with_capacity(total_comp);
    for _ in 0..total_comp {
        comp_vertices.push(cr.read_i32("mdc.ofs_vec")? as u32);
    }

    let mut br = section(
        ofs_base_frames,
        num_frames,
        2,
        "mdc.surface.frame_base_frames",
    )?;
    let mut frame_base_frames = Vec::with_capacity(num_frames);
    for _ in 0..num_frames {
        let b = br.read_i16("mdc.frame_base_frame")?;
        if b < 0 || b as usize >= num_base_frames {
            return Err(ModelError::InvalidFrameIndex {
                frame: b.max(0) as usize,
                num_frames: num_base_frames,
            });
        }
        frame_base_frames.push(b as u16);
    }

    let mut frame_comp_frames = Vec::with_capacity(num_frames);
    if num_comp_frames > 0 {
        let mut cfr = section(
            ofs_comp_frames,
            num_frames,
            2,
            "mdc.surface.frame_comp_frames",
        )?;
        for _ in 0..num_frames {
            let c = cfr.read_i16("mdc.frame_comp_frame")?;
            if c >= 0 && c as usize >= num_comp_frames {
                return Err(ModelError::InvalidFrameIndex {
                    frame: c as usize,
                    num_frames: num_comp_frames,
                });
            }
            frame_comp_frames.push((c >= 0).then_some(c as u16));
        }
    } else {
        frame_comp_frames.resize(num_frames, None);
    }

    Ok((
        MdcSurface {
            name,
            flags,
            num_verts,
            shaders,
            triangles,
            uvs,
            base_vertices,
            comp_vertices,
            frame_base_frames,
            frame_comp_frames,
        },
        end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i32s(buf: &mut Vec<u8>, vals: &[i32]) {
        for v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    fn i16s(buf: &mut Vec<u8>, vals: &[i16]) {
        for v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    fn f32s(buf: &mut Vec<u8>, vals: &[f32]) {
        for v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    }
    fn fixed(buf: &mut Vec<u8>, s: &str, len: usize) {
        let mut raw = vec![0u8; len];
        raw[..s.len()].copy_from_slice(s.as_bytes());
        buf.extend_from_slice(&raw);
    }

    fn pack(dx: i32, dy: i32, dz: i32, normal: u32) -> u32 {
        ((127 + dx) as u32)
            | (((127 + dy) as u32) << 8)
            | (((127 + dz) as u32) << 16)
            | (normal << 24)
    }

    /// 3 frames: frame 0 = base 0, frame 1 = base 0 + compressed 0, frame 2 = base 1.
    fn build_mdc(base_frame_for_frame2: i16) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(MDC_MAGIC);
        i32s(&mut b, &[MDC_VERSION]);
        fixed(&mut b, "models/test.mdc", MAX_QPATH);
        // flags, numFrames, numTags, numSurfaces, numSkins
        i32s(&mut b, &[0, 3, 1, 1, 0]);
        // ofsFrames, ofsTagNames, ofsTags, ofsSurfaces, ofsEnd
        i32s(&mut b, &[112, 280, 344, 380, 680]);
        assert_eq!(b.len(), 112);
        for f in 0..3 {
            f32s(
                &mut b,
                &[-8.0, -8.0, 0.0, 8.0, 8.0, 16.0, 0.0, 0.0, 0.0, 12.0],
            );
            fixed(&mut b, &format!("frame{f}"), 16);
        }
        fixed(&mut b, "tag_a", MAX_QPATH);
        // tags: xyz (1/64), angles (MDC_TAG_ANGLE_SCALE)
        let yaw90 = (90.0 / MDC_TAG_ANGLE_SCALE).round() as i16;
        for f in 0..3i16 {
            i16s(&mut b, &[64 * f, 0, 128, 0, yaw90, 0]);
        }
        assert_eq!(b.len(), 380);
        // surface header
        b.extend_from_slice(MDC_MAGIC);
        fixed(&mut b, "Body_1", MAX_QPATH);
        // flags, numComp, numBase, numShaders, numVerts, numTris
        i32s(&mut b, &[0, 1, 2, 1, 3, 1]);
        // ofsTri, ofsShaders, ofsSt, ofsXyz, ofsComp, ofsBase, ofsCompF, ofsEnd
        i32s(&mut b, &[124, 136, 204, 228, 276, 288, 294, 300]);
        i32s(&mut b, &[0, 1, 2]);
        fixed(&mut b, "textures/test/body", MAX_QPATH);
        i32s(&mut b, &[0]);
        f32s(&mut b, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        // base frame 0 and 1: xyz (1/64) + lat/long normal
        for base in 0..2i16 {
            for v in 0..3i16 {
                i16s(&mut b, &[64 * v + base * 640, 32 * v, -16 * v, 0]);
            }
        }
        for (v, n) in [(0, 0u32), (1, 5), (2, 255)] {
            let packed = pack(20 * (v + 1), -10, 0, n);
            b.extend_from_slice(&packed.to_le_bytes());
        }
        i16s(&mut b, &[0, 0, base_frame_for_frame2]);
        i16s(&mut b, &[-1, 0, -1]);
        assert_eq!(b.len(), 680);
        b
    }

    #[test]
    fn decodes_compressed_offsets_like_the_reference_macro() {
        let (ofs, n) = decode_mdc_offset(pack(20, -10, 0, 5));
        assert!((ofs - Vec3::new(1.0, -0.5, 0.0)).length() < 1e-6);
        assert_eq!(n.to_array(), MDC_ANORMALS[5]);
        let (ofs, _) = decode_mdc_offset(0);
        assert!((ofs - Vec3::splat(-127.0 * 0.05)).length() < 1e-5);
        assert!((ofs.x + 6.35).abs() < 1e-5);
    }

    #[test]
    fn parses_mdc_and_decodes_frames() {
        let model = MdcModel::from_bytes(&build_mdc(1)).expect("parse mdc");
        assert_eq!(model.num_frames(), 3);
        let s = &model.surfaces[0];
        assert_eq!(s.name, "body");
        assert_eq!(s.frame_comp_frames, vec![None, Some(0), None]);
        // frame 0: base 0 exactly
        let (p, n) = s.decode_vertex(0, 1).unwrap();
        assert!((p - Vec3::new(1.0, 0.5, -0.25)).length() < 1e-6);
        assert!((n - Vec3::Z).length() < 1e-6);
        // frame 1: base 0 + compressed offset (2.0, -0.5, 0) with an anorm normal
        let (p, n) = s.decode_vertex(1, 1).unwrap();
        assert!((p - Vec3::new(3.0, 0.0, -0.25)).length() < 1e-6);
        assert_eq!(n.to_array(), MDC_ANORMALS[5]);
        // frame 2: base 1
        let (p, _) = s.decode_vertex(2, 0).unwrap();
        assert!((p - Vec3::new(10.0, 0.0, 0.0)).length() < 1e-6);
        // tags
        let tag = model.tag("TAG_A", 2).unwrap();
        assert!((tag.origin - Vec3::new(2.0, 0.0, 2.0)).length() < 1e-6);
        assert!((tag.axis.x_axis - Vec3::Y).length() < 1e-3);
        // evaluation halfway between frame 0 and frame 1
        let mesh = model.evaluate_surface(0, 0, 1, 0.5).unwrap();
        assert!((mesh.positions[1] - Vec3::new(2.0, 0.25, -0.25)).length() < 1e-6);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
    }

    #[test]
    fn md3_conversion_matches_reference_decode_within_a_64th() {
        let bytes = build_mdc(1);
        let model = MdcModel::from_bytes(&bytes).unwrap();
        let md3 = model.to_md3();
        assert_eq!(md3.frames.len(), 3);
        assert_eq!(md3.num_tags, 1);
        assert_eq!(md3.surfaces[0].num_frames, 3);
        for frame in 0..3 {
            let reference = model.surfaces[0].decode_frame(frame).unwrap();
            let verts = md3.surfaces[0].frame_vertices(frame).unwrap();
            for ((p, n), v) in reference.iter().zip(verts) {
                assert!((v.position() - *p).abs().max_element() <= 1.0 / 128.0 + 1e-6);
                assert!(v.normal().dot(*n) > 0.99);
            }
        }
        let tag = md3.interpolate_tag("tag_a", 1, 1, 0.0).unwrap();
        assert!((tag.origin - Vec3::new(1.0, 0.0, 2.0)).length() < 1e-6);
        // magic dispatch through the shared .md3 entry point
        let via_any = Md3Model::from_bytes_any(&bytes).unwrap();
        assert_eq!(via_any, md3);
    }

    #[test]
    fn rejects_malformed_mdc() {
        let bytes = build_mdc(1);
        assert!(MdcModel::from_bytes(&bytes[..200]).is_err());
        assert!(MdcModel::from_bytes(&build_mdc(7)).is_err());
        let mut wrong = bytes.clone();
        wrong[4] = 3;
        assert!(matches!(
            MdcModel::from_bytes(&wrong),
            Err(ModelError::UnsupportedVersion { .. })
        ));
        let mut bad_magic = bytes.clone();
        bad_magic[..4].copy_from_slice(b"IDP3");
        assert!(matches!(
            MdcModel::from_bytes(&bad_magic),
            Err(ModelError::InvalidMagic { .. })
        ));
    }
}
