//! Writer for static (single-frame) id Tech 3 / W:ET `.md3` models.
//!
//! The output is laid out like `q3data`'s: header, one frame, tags, then each surface as
//! header, shaders, triangles, texture coordinates and vertices. Every field is validated
//! against the format and the target renderer's limits ([`Md3Limits`]) before anything is
//! written, so a model that loads in ETGold also loads in the stock renderers.

use glam::Vec3;

use crate::md3::{MD3_MAGIC, MD3_VERSION};
use crate::types::{MAX_QPATH, MD3_XYZ_SCALE, TagPose, encode_md3_normal};

const HEADER_SIZE: usize = 108;
const FRAME_SIZE: usize = 56;
const TAG_SIZE: usize = 112;
const SURFACE_HEADER_SIZE: usize = 108;
const SHADER_SIZE: usize = 68;
const TRIANGLE_SIZE: usize = 12;
const ST_SIZE: usize = 8;
const XYZ_NORMAL_SIZE: usize = 8;
/// `md3Frame_t::name` is `char name[16]`.
const FRAME_NAME_LEN: usize = 16;

/// Renderer limits a written `.md3` must respect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Md3Limits {
    /// Vertices per surface.
    pub max_surface_vertices: usize,
    /// Triangles per surface.
    pub max_surface_triangles: usize,
    /// Surfaces per model.
    pub max_surfaces: usize,
    /// Tags per frame.
    pub max_tags: usize,
}

impl Md3Limits {
    /// W:ET 2.60b (id's GPL source release), the strictest supported renderer.
    ///
    /// * `src/qcommon/qfiles.h`: `SHADER_MAX_VERTEXES 1025` ("1024+1 (1 buffer for
    ///   RB_EndSurface overflow check)") and `SHADER_MAX_INDEXES (6 * SHADER_MAX_VERTEXES)`
    ///   = 6150. `R_LoadMD3` (`src/renderer/tr_model.c`) drops models with
    ///   `numVerts > tess.maxShaderVerts` or `numTriangles * 3 > tess.maxShaderIndicies`, but
    ///   `RB_CheckOverflow` (`src/renderer/tr_surface.c`) errors when a single surface has
    ///   `verts >= maxShaderVerts` or `indexes >= maxShaderIndicies`, so the usable maxima are
    ///   **1024 vertices** and **2049 triangles** (6147 indices) per surface.
    /// * `qfiles.h`: `MD3_MAX_SURFACES 32` per model and `MD3_MAX_TAGS 16` per frame.
    pub const ET_260B: Self = Self {
        max_surface_vertices: 1024,
        max_surface_triangles: 2049,
        max_surfaces: 32,
        max_tags: 16,
    };

    /// ET:Legacy: `SHADER_MAX_VERTEXES 10000` and `SHADER_MAX_INDEXES (6 * 10000)` in
    /// `src/qcommon/qfiles.h` with the same `>=` overflow check, so 9999 vertices and 19999
    /// triangles per surface. Its `MD3_MAX_SURFACES` / `MD3_MAX_TAGS` are commented out as
    /// unused; the 2.60b values are kept so models stay portable.
    pub const ET_LEGACY: Self = Self {
        max_surface_vertices: 9999,
        max_surface_triangles: 19999,
        max_surfaces: 32,
        max_tags: 16,
    };
}

impl Default for Md3Limits {
    fn default() -> Self {
        Self::ET_260B
    }
}

/// Errors from [`Md3StaticModel::to_bytes`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Md3WriteError {
    /// A name or shader path cannot be stored.
    #[error("invalid {what} '{name}': {reason}")]
    InvalidName {
        /// Kind of name (`"model name"`, `"surface name"`, `"shader"`, `"tag name"`).
        what: &'static str,
        /// Offending name.
        name: String,
        /// Why it is rejected.
        reason: &'static str,
    },
    /// Too many surfaces or tags.
    #[error("{what}: {count} exceeds the limit of {max}")]
    TooMany {
        /// What overflowed (`"surfaces"`, `"tags"`).
        what: &'static str,
        /// Count requested.
        count: usize,
        /// Limit.
        max: usize,
    },
    /// A surface exceeds the per-surface vertex or triangle limit.
    #[error("surface '{surface}' has {count} {what}, the limit is {max} (split the mesh)")]
    SurfaceTooLarge {
        /// Surface name.
        surface: String,
        /// `"vertices"` or `"triangles"`.
        what: &'static str,
        /// Count in the surface.
        count: usize,
        /// Limit.
        max: usize,
    },
    /// A surface has no vertices or no triangles.
    #[error("surface '{surface}' is empty")]
    EmptySurface {
        /// Surface name.
        surface: String,
    },
    /// Attribute arrays disagree or an index is out of range.
    #[error("surface '{surface}': {detail}")]
    Inconsistent {
        /// Surface name.
        surface: String,
        /// What is wrong.
        detail: String,
    },
    /// A position or tag origin cannot be quantised to `1/64` unit in an `i16`.
    #[error(
        "{context}: coordinate {value} is outside the MD3 range [-512, 511.98] \
         (positions are stored as i16 in 1/64 units)"
    )]
    OutOfRange {
        /// Where the value came from.
        context: String,
        /// Offending coordinate.
        value: f32,
    },
    /// A value is NaN or infinite.
    #[error("{context}: non-finite value")]
    NonFinite {
        /// Where the value came from.
        context: String,
    },
    /// The file would exceed the `i32` offsets of the format.
    #[error("model too large for 32-bit MD3 offsets")]
    TooLarge,
}

/// One surface of a [`Md3StaticModel`].
#[derive(Debug, Clone, PartialEq)]
pub struct Md3StaticSurface {
    /// Surface name (what `.skin` files reference). Lowercase ASCII, at most 63 bytes, and not
    /// ending in `_` plus one character (the renderer strips such suffixes).
    pub name: String,
    /// Shader (or texture path without extension) drawn on the surface.
    pub shader: String,
    /// Model-space positions (id Tech 3 axes, game units).
    pub positions: Vec<Vec3>,
    /// Unit normals, one per position.
    pub normals: Vec<Vec3>,
    /// Texture coordinates, one per position (origin at the top-left of the image).
    pub uvs: Vec<[f32; 2]>,
    /// Triangles in id Tech 3 order (clockwise when seen from the front).
    pub triangles: Vec<[u32; 3]>,
}

/// One tag of a [`Md3StaticModel`].
#[derive(Debug, Clone, PartialEq)]
pub struct Md3StaticTag {
    /// Tag name (e.g. `tag_flash`), at most 63 bytes.
    pub name: String,
    /// Tag origin and basis (columns forward, left, up).
    pub pose: TagPose,
}

/// A static single-frame `.md3` model to be written.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Md3StaticModel {
    /// Internal model name (conventionally its path), at most 63 bytes.
    pub name: String,
    /// Surfaces in draw order.
    pub surfaces: Vec<Md3StaticSurface>,
    /// Tags.
    pub tags: Vec<Md3StaticTag>,
}

/// Frame-0 bounds, local origin and radius as written by [`Md3StaticModel::to_bytes`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Md3FrameBounds {
    /// Minimum corner of the quantised vertices.
    pub mins: Vec3,
    /// Maximum corner of the quantised vertices.
    pub maxs: Vec3,
    /// Radius of the bounding sphere around the model origin.
    pub radius: f32,
}

fn check_name(what: &'static str, name: &str) -> Result<(), Md3WriteError> {
    let reason = if name.is_empty() {
        Some("empty")
    } else if name.len() >= MAX_QPATH {
        Some("longer than 63 bytes")
    } else if !name.is_ascii() || name.bytes().any(|b| b.is_ascii_control()) {
        Some("must be printable ASCII")
    } else {
        None
    };
    match reason {
        Some(reason) => Err(Md3WriteError::InvalidName {
            what,
            name: name.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

fn quantise(value: f32, context: impl FnOnce() -> String) -> Result<i16, Md3WriteError> {
    if !value.is_finite() {
        return Err(Md3WriteError::NonFinite { context: context() });
    }
    let q = (value / MD3_XYZ_SCALE).round();
    if !(f32::from(i16::MIN)..=f32::from(i16::MAX)).contains(&q) {
        return Err(Md3WriteError::OutOfRange {
            context: context(),
            value,
        });
    }
    Ok(q as i16)
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_f32(out: &mut Vec<u8>, v: f32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_vec3(out: &mut Vec<u8>, v: Vec3) {
    for c in v.to_array() {
        put_f32(out, c);
    }
}

fn put_str(out: &mut Vec<u8>, s: &str, len: usize) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(len - 1);
    out.extend_from_slice(&bytes[..n]);
    out.resize(out.len() + (len - n), 0);
}

fn offset(n: usize) -> Result<i32, Md3WriteError> {
    i32::try_from(n).map_err(|_| Md3WriteError::TooLarge)
}

/// Validated, quantised surface ready for serialisation.
struct PackedSurface<'a> {
    src: &'a Md3StaticSurface,
    xyz: Vec<([i16; 3], u16)>,
}

impl Md3StaticModel {
    /// Validates the model against the format and `limits` and serialises it.
    ///
    /// # Errors
    /// [`Md3WriteError`] describing the first violation.
    pub fn to_bytes(&self, limits: &Md3Limits) -> Result<Vec<u8>, Md3WriteError> {
        let (packed, bounds) = self.pack(limits)?;

        let surfaces_size = packed.iter().try_fold(0usize, |acc, s| {
            acc.checked_add(surface_size(s.src))
                .ok_or(Md3WriteError::TooLarge)
        })?;
        let ofs_frames = HEADER_SIZE;
        let ofs_tags = ofs_frames + FRAME_SIZE;
        let ofs_surfaces = ofs_tags + TAG_SIZE * self.tags.len();
        let ofs_end = ofs_surfaces
            .checked_add(surfaces_size)
            .ok_or(Md3WriteError::TooLarge)?;
        offset(ofs_end)?;

        let mut out = Vec::with_capacity(ofs_end);
        out.extend_from_slice(MD3_MAGIC);
        put_i32(&mut out, MD3_VERSION);
        put_str(&mut out, &self.name, MAX_QPATH);
        put_i32(&mut out, 0); // flags
        put_i32(&mut out, 1); // numFrames
        put_i32(&mut out, offset(self.tags.len())?);
        put_i32(&mut out, offset(packed.len())?);
        put_i32(&mut out, 0); // numSkins
        put_i32(&mut out, offset(ofs_frames)?);
        put_i32(&mut out, offset(ofs_tags)?);
        put_i32(&mut out, offset(ofs_surfaces)?);
        put_i32(&mut out, offset(ofs_end)?);

        // Frame 0. `localOrigin` stays at the model origin (like q3data), and the radius bounds
        // every vertex around it, which is what `R_CullModel` tests against.
        put_vec3(&mut out, bounds.mins);
        put_vec3(&mut out, bounds.maxs);
        put_vec3(&mut out, Vec3::ZERO);
        put_f32(&mut out, bounds.radius);
        put_str(&mut out, "etgold-modkit", FRAME_NAME_LEN);

        for tag in &self.tags {
            put_str(&mut out, &tag.name, MAX_QPATH);
            put_vec3(&mut out, tag.pose.origin);
            put_vec3(&mut out, tag.pose.axis.x_axis);
            put_vec3(&mut out, tag.pose.axis.y_axis);
            put_vec3(&mut out, tag.pose.axis.z_axis);
        }

        for surface in &packed {
            write_surface(&mut out, surface)?;
        }
        debug_assert_eq!(out.len(), ofs_end);
        Ok(out)
    }

    /// Frame-0 bounds the written file will carry.
    ///
    /// # Errors
    /// Same as [`Md3StaticModel::to_bytes`].
    pub fn frame_bounds(&self, limits: &Md3Limits) -> Result<Md3FrameBounds, Md3WriteError> {
        self.pack(limits).map(|(_, bounds)| bounds)
    }

    fn pack(
        &self,
        limits: &Md3Limits,
    ) -> Result<(Vec<PackedSurface<'_>>, Md3FrameBounds), Md3WriteError> {
        check_name("model name", &self.name)?;
        if self.surfaces.len() > limits.max_surfaces {
            return Err(Md3WriteError::TooMany {
                what: "surfaces",
                count: self.surfaces.len(),
                max: limits.max_surfaces,
            });
        }
        if self.tags.len() > limits.max_tags {
            return Err(Md3WriteError::TooMany {
                what: "tags",
                count: self.tags.len(),
                max: limits.max_tags,
            });
        }
        for tag in &self.tags {
            check_name("tag name", &tag.name)?;
            let finite = tag.pose.origin.is_finite() && tag.pose.axis.is_finite();
            if !finite {
                return Err(Md3WriteError::NonFinite {
                    context: format!("tag '{}'", tag.name),
                });
            }
        }

        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut radius = 0.0f32;
        let mut packed = Vec::with_capacity(self.surfaces.len());
        for (i, surface) in self.surfaces.iter().enumerate() {
            check_surface(surface, limits)?;
            if self.surfaces[..i].iter().any(|s| s.name == surface.name) {
                return Err(Md3WriteError::InvalidName {
                    what: "surface name",
                    name: surface.name.clone(),
                    reason: "used by two surfaces",
                });
            }
            let mut xyz = Vec::with_capacity(surface.positions.len());
            for (v, (&p, &n)) in surface.positions.iter().zip(&surface.normals).enumerate() {
                let context =
                    |axis: char| move || format!("surface '{}' vertex {v} {axis}", surface.name);
                let q = [
                    quantise(p.x, context('x'))?,
                    quantise(p.y, context('y'))?,
                    quantise(p.z, context('z'))?,
                ];
                if !n.is_finite() {
                    return Err(Md3WriteError::NonFinite {
                        context: format!("surface '{}' vertex {v} normal", surface.name),
                    });
                }
                let stored =
                    Vec3::new(f32::from(q[0]), f32::from(q[1]), f32::from(q[2])) * MD3_XYZ_SCALE;
                lo = lo.min(stored);
                hi = hi.max(stored);
                radius = radius.max(stored.length());
                xyz.push((q, encode_md3_normal(n)));
            }
            packed.push(PackedSurface { src: surface, xyz });
        }
        if packed.is_empty() {
            lo = Vec3::ZERO;
            hi = Vec3::ZERO;
        }
        // `R_LoadMD3` treats a radius of exactly 1 as a broken exporter and replaces the bounds.
        if radius == 1.0 {
            radius = f32::from_bits(1.0f32.to_bits() + 1);
        }
        Ok((
            packed,
            Md3FrameBounds {
                mins: lo,
                maxs: hi,
                radius,
            },
        ))
    }
}

fn check_surface(surface: &Md3StaticSurface, limits: &Md3Limits) -> Result<(), Md3WriteError> {
    let name = &surface.name;
    check_name("surface name", name)?;
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(Md3WriteError::InvalidName {
            what: "surface name",
            name: name.clone(),
            reason: "must be lowercase (the renderer lowercases it for .skin lookups)",
        });
    }
    if name.len() > 2 && name.as_bytes()[name.len() - 2] == b'_' {
        return Err(Md3WriteError::InvalidName {
            what: "surface name",
            name: name.clone(),
            reason: "ends in '_' plus one character, which R_LoadMD3 strips",
        });
    }
    check_name("shader", &surface.shader)?;
    let verts = surface.positions.len();
    if verts == 0 || surface.triangles.is_empty() {
        return Err(Md3WriteError::EmptySurface {
            surface: name.clone(),
        });
    }
    if verts > limits.max_surface_vertices {
        return Err(Md3WriteError::SurfaceTooLarge {
            surface: name.clone(),
            what: "vertices",
            count: verts,
            max: limits.max_surface_vertices,
        });
    }
    if surface.triangles.len() > limits.max_surface_triangles {
        return Err(Md3WriteError::SurfaceTooLarge {
            surface: name.clone(),
            what: "triangles",
            count: surface.triangles.len(),
            max: limits.max_surface_triangles,
        });
    }
    if surface.normals.len() != verts || surface.uvs.len() != verts {
        return Err(Md3WriteError::Inconsistent {
            surface: name.clone(),
            detail: format!(
                "{verts} positions, {} normals, {} uvs",
                surface.normals.len(),
                surface.uvs.len()
            ),
        });
    }
    if let Some(i) = surface
        .triangles
        .iter()
        .flatten()
        .find(|&&i| i as usize >= verts)
    {
        return Err(Md3WriteError::Inconsistent {
            surface: name.clone(),
            detail: format!("triangle index {i} >= {verts} vertices"),
        });
    }
    if surface.uvs.iter().flatten().any(|c| !c.is_finite()) {
        return Err(Md3WriteError::NonFinite {
            context: format!("surface '{name}' texture coordinates"),
        });
    }
    Ok(())
}

fn surface_size(surface: &Md3StaticSurface) -> usize {
    SURFACE_HEADER_SIZE
        + SHADER_SIZE
        + TRIANGLE_SIZE * surface.triangles.len()
        + (ST_SIZE + XYZ_NORMAL_SIZE) * surface.positions.len()
}

fn write_surface(out: &mut Vec<u8>, surface: &PackedSurface<'_>) -> Result<(), Md3WriteError> {
    let src = surface.src;
    let ofs_shaders = SURFACE_HEADER_SIZE;
    let ofs_triangles = ofs_shaders + SHADER_SIZE;
    let ofs_st = ofs_triangles + TRIANGLE_SIZE * src.triangles.len();
    let ofs_xyz = ofs_st + ST_SIZE * src.positions.len();
    let ofs_end = surface_size(src);

    out.extend_from_slice(MD3_MAGIC);
    put_str(out, &src.name, MAX_QPATH);
    put_i32(out, 0); // flags
    put_i32(out, 1); // numFrames
    put_i32(out, 1); // numShaders
    put_i32(out, offset(src.positions.len())?);
    put_i32(out, offset(src.triangles.len())?);
    put_i32(out, offset(ofs_triangles)?);
    put_i32(out, offset(ofs_shaders)?);
    put_i32(out, offset(ofs_st)?);
    put_i32(out, offset(ofs_xyz)?);
    put_i32(out, offset(ofs_end)?);

    put_str(out, &src.shader, MAX_QPATH);
    put_i32(out, 0); // shaderIndex (filled in by the renderer)

    for tri in &src.triangles {
        for &i in tri {
            put_i32(out, offset(i as usize)?);
        }
    }
    for uv in &src.uvs {
        put_f32(out, uv[0]);
        put_f32(out, uv[1]);
    }
    for (xyz, normal) in &surface.xyz {
        for c in xyz {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&normal.to_le_bytes());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::md3::Md3Model;
    use glam::Mat3;

    fn cube_surface(name: &str, shader: &str, half: f32) -> Md3StaticSurface {
        let mut positions = Vec::new();
        for i in 0..8u32 {
            positions.push(Vec3::new(
                if i & 1 == 0 { -half } else { half },
                if i & 2 == 0 { -half } else { half },
                if i & 4 == 0 { 0.0 } else { 2.0 * half },
            ));
        }
        let normals = positions
            .iter()
            .map(|p| (*p - Vec3::new(0.0, 0.0, half)).normalize())
            .collect();
        let uvs = (0..8)
            .map(|i| [i as f32 / 8.0, 1.0 - i as f32 / 8.0])
            .collect();
        let triangles = vec![
            [0, 1, 2],
            [1, 3, 2],
            [4, 6, 5],
            [5, 6, 7],
            [0, 4, 1],
            [1, 4, 5],
        ];
        Md3StaticSurface {
            name: name.to_owned(),
            shader: shader.to_owned(),
            positions,
            normals,
            uvs,
            triangles,
        }
    }

    #[test]
    fn round_trips_through_the_parser() {
        let model = Md3StaticModel {
            name: "models/test/cube.md3".to_owned(),
            surfaces: vec![
                cube_surface("box", "models/test/box", 13.0),
                cube_surface("lid", "models/test/lid", 4.25),
            ],
            tags: vec![Md3StaticTag {
                name: "tag_top".to_owned(),
                pose: TagPose {
                    origin: Vec3::new(1.0, 2.0, 26.0),
                    axis: Mat3::from_rotation_z(0.5),
                },
            }],
        };
        let bytes = model.to_bytes(&Md3Limits::ET_260B).expect("write");
        let parsed = Md3Model::from_bytes(&bytes).expect("parse");

        assert_eq!(parsed.name, model.name);
        assert_eq!(parsed.frames.len(), 1);
        assert_eq!(parsed.surfaces.len(), 2);
        let frame = &parsed.frames[0];
        assert_eq!(frame.mins, Vec3::new(-13.0, -13.0, 0.0));
        assert_eq!(frame.maxs, Vec3::new(13.0, 13.0, 26.0));
        assert_eq!(frame.local_origin, Vec3::ZERO);
        assert!((frame.radius - Vec3::new(13.0, 13.0, 26.0).length()).abs() < 1e-4);

        assert_eq!(parsed.tag_names, vec!["tag_top".to_owned()]);
        assert_eq!(parsed.tag_poses[0], model.tags[0].pose);

        for (written, read) in model.surfaces.iter().zip(&parsed.surfaces) {
            assert_eq!(read.name, written.name);
            assert_eq!(read.default_shader(), Some(written.shader.as_str()));
            assert_eq!(read.num_frames, 1);
            assert_eq!(read.num_verts, written.positions.len());
            assert_eq!(read.triangles, written.triangles);
            assert_eq!(read.uvs, written.uvs);
            let verts = read.frame_vertices(0).expect("frame 0");
            for ((v, p), n) in verts.iter().zip(&written.positions).zip(&written.normals) {
                assert!(
                    (v.position() - *p).length() <= MD3_XYZ_SCALE,
                    "{p} vs {v:?}"
                );
                // 8-bit lat/long angles: within a few degrees.
                assert!(v.normal().dot(*n) > 0.99, "{n} vs {}", v.normal());
            }
        }
        // The parsed model reports the same bounds the writer computed.
        let bounds = model.frame_bounds(&Md3Limits::ET_260B).expect("bounds");
        assert_eq!((bounds.mins, bounds.maxs), (frame.mins, frame.maxs));
    }

    #[test]
    fn rejects_out_of_range_and_oversized_surfaces() {
        let mut model = Md3StaticModel {
            name: "m".to_owned(),
            surfaces: vec![cube_surface("box", "s", 600.0)],
            tags: Vec::new(),
        };
        assert!(matches!(
            model.to_bytes(&Md3Limits::ET_260B),
            Err(Md3WriteError::OutOfRange { .. })
        ));

        model.surfaces[0] = cube_surface("box", "s", 8.0);
        let limits = Md3Limits {
            max_surface_vertices: 7,
            ..Md3Limits::ET_260B
        };
        assert!(matches!(
            model.to_bytes(&limits),
            Err(Md3WriteError::SurfaceTooLarge {
                what: "vertices",
                ..
            })
        ));

        model.surfaces[0].name = "box_1".to_owned();
        assert!(matches!(
            model.to_bytes(&Md3Limits::ET_260B),
            Err(Md3WriteError::InvalidName { .. })
        ));

        model.surfaces[0].name = "box".to_owned();
        model.surfaces[0].triangles.push([0, 1, 99]);
        assert!(matches!(
            model.to_bytes(&Md3Limits::ET_260B),
            Err(Md3WriteError::Inconsistent { .. })
        ));
    }

    #[test]
    fn limits_match_the_renderers() {
        assert_eq!(Md3Limits::default(), Md3Limits::ET_260B);
        // 2.60b: SHADER_MAX_VERTEXES 1025, SHADER_MAX_INDEXES 6 * 1025 with a `>=` check.
        assert_eq!(Md3Limits::ET_260B.max_surface_vertices, 1025 - 1);
        assert_eq!(Md3Limits::ET_260B.max_surface_triangles, (6 * 1025 - 1) / 3);
        assert_eq!(
            Md3Limits::ET_LEGACY.max_surface_triangles,
            (6 * 10000 - 1) / 3
        );
    }
}
