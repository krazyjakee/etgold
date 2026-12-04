//! Shared geometry, transform, skeletal pose, math, and bounds-checked binary reading utilities.

use std::sync::OnceLock;

use glam::{Mat3, Mat4, Quat, Vec2, Vec3};

use crate::error::ModelError;

/// Scale factor converting `.md3` compressed `i16` vertex coordinates into world units (`1.0 / 64.0`).
pub const MD3_XYZ_SCALE: f32 = 1.0 / 64.0;

/// Scale factor converting `.mdx`/`.mds` compressed `i16` angles into degrees (`360.0 / 65536.0`).
pub const SHORT_TO_ANGLE_DEG: f32 = 360.0 / 65536.0;

/// Fixed path/name field length in id Tech 3 / W:ET binary formats (`MAX_QPATH`).
pub const MAX_QPATH: usize = 64;

/// Evaluated triangle mesh ready for upload to a renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedMesh {
    /// Vertex positions in model space.
    pub positions: Vec<Vec3>,
    /// Unit vertex normals in model space.
    pub normals: Vec<Vec3>,
    /// Texture coordinates `(u, v)`.
    pub uvs: Vec<Vec2>,
    /// Flattened triangle index buffer (`3 * num_triangles`).
    pub indices: Vec<u32>,
}

impl EvaluatedMesh {
    /// Returns the number of vertices in the evaluated mesh.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Returns the number of triangles in the evaluated mesh.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

/// Allocation-free attachment pose (origin + orthonormal 3x3 basis) used by `.md3`, `.mdm`,
/// `.mds`, and `.mdc`.
///
/// The columns of `axis` correspond to id Tech 3's `axis[0]` (forward/+X), `axis[1]` (left/+Y),
/// and `axis[2]` (up/+Z), so transforming a local point `p` into parent space is `origin + axis * p`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TagPose {
    /// Tag position in model space.
    pub origin: Vec3,
    /// Tag orientation basis (columns are forward, left, up).
    pub axis: Mat3,
}

impl TagPose {
    /// Identity tag pose at the origin with axis-aligned orientation.
    pub const IDENTITY: Self = Self {
        origin: Vec3::ZERO,
        axis: Mat3::IDENTITY,
    };

    /// Convert this tag pose into a 4x4 affine matrix.
    #[inline]
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_cols(
            self.axis.x_axis.extend(0.0),
            self.axis.y_axis.extend(0.0),
            self.axis.z_axis.extend(0.0),
            self.origin.extend(1.0),
        )
    }

    /// Transform a point from tag-local space into model space.
    #[inline]
    #[must_use]
    pub fn transform_point(&self, point: Vec3) -> Vec3 {
        self.origin + self.axis * point
    }

    /// Compose a child pose onto this parent tag pose.
    #[inline]
    #[must_use]
    pub fn compose(&self, child: &Self) -> Self {
        Self {
            origin: self.origin + self.axis * child.origin,
            axis: self.axis * child.axis,
        }
    }

    /// Interpolate smoothly from `self` (`t = 0.0`) to `other` (`t = 1.0`).
    ///
    /// Uses linear interpolation for `origin` and quaternion SLERP for `axis`, falling back to
    /// linear basis interpolation if either rotation matrix is non-orthonormal/degenerate.
    #[must_use]
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        if t == 0.0 {
            return *self;
        }
        if t == 1.0 {
            return *other;
        }
        let origin = self.origin.lerp(other.origin, t);

        let axis = if self.axis.determinant().abs() > 1e-4 && other.axis.determinant().abs() > 1e-4
        {
            let q0 = Quat::from_mat3(&self.axis).normalize();
            let q1 = Quat::from_mat3(&other.axis).normalize();
            if q0.is_finite() && q1.is_finite() {
                Mat3::from_quat(q0.slerp(q1, t))
            } else {
                lerp_mat3_cols(self.axis, other.axis, t)
            }
        } else {
            lerp_mat3_cols(self.axis, other.axis, t)
        };

        Self { origin, axis }
    }

    /// Attach a tag name, producing a [`TagTransform`].
    #[inline]
    #[must_use]
    pub fn with_name(self, name: impl Into<String>) -> TagTransform {
        TagTransform {
            name: name.into(),
            origin: self.origin,
            axis: self.axis,
        }
    }
}

/// Named attachment transform (origin + orthonormal 3x3 basis) used by `.md3`, `.tag`, `.mdm`, and `.mds`.
///
/// The columns of `axis` correspond to id Tech 3's `axis[0]` (forward/+X), `axis[1]` (left/+Y),
/// and `axis[2]` (up/+Z), so transforming a local point `p` into parent space is `origin + axis * p`.
#[derive(Debug, Clone, PartialEq)]
pub struct TagTransform {
    /// Tag identifier (e.g. `"tag_weapon"`, `"tag_head"`, `"tag_wback"`).
    pub name: String,
    /// Tag position in model space.
    pub origin: Vec3,
    /// Tag orientation basis (columns are forward, left, up).
    pub axis: Mat3,
}

impl TagTransform {
    /// Extract the unnamed [`TagPose`] without allocating.
    #[inline]
    #[must_use]
    pub fn pose(&self) -> TagPose {
        TagPose {
            origin: self.origin,
            axis: self.axis,
        }
    }

    /// Convert this tag transform into a 4x4 affine matrix.
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        self.pose().to_mat4()
    }

    /// Transform a point from tag-local space into model space.
    #[must_use]
    pub fn transform_point(&self, point: Vec3) -> Vec3 {
        self.origin + self.axis * point
    }

    /// Compose a child transform onto this parent tag transform.
    #[must_use]
    pub fn compose(&self, child: &Self) -> Self {
        self.pose()
            .compose(&child.pose())
            .with_name(child.name.clone())
    }

    /// Interpolate smoothly from `self` (`t = 0.0`) to `other` (`t = 1.0`).
    ///
    /// Uses linear interpolation for `origin` and quaternion SLERP for `axis`, falling back to
    /// linear basis interpolation if either rotation matrix is non-orthonormal/degenerate.
    #[must_use]
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        self.pose()
            .lerp(&other.pose(), t)
            .with_name(other.name.clone())
    }
}

fn lerp_mat3_cols(a: Mat3, b: Mat3, t: f32) -> Mat3 {
    Mat3::from_cols(
        a.x_axis.lerp(b.x_axis, t),
        a.y_axis.lerp(b.y_axis, t),
        a.z_axis.lerp(b.z_axis, t),
    )
}

/// Evaluated world/model-space bone transform palette produced by `.mdx` or `.mds` pose evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct SkeletonPose {
    /// Model-space 4x4 transform matrix per bone (`bone_index` -> `Mat4`).
    pub bone_matrices: Vec<Mat4>,
}

impl SkeletonPose {
    /// Returns the number of bones in this pose.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bone_matrices.len()
    }

    /// Returns `true` if this pose has no bones.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bone_matrices.is_empty()
    }

    /// Transform a bone-local point into model space using the specified bone matrix.
    #[must_use]
    pub fn transform_point(&self, bone_index: usize, offset: Vec3) -> Option<Vec3> {
        self.bone_matrices
            .get(bone_index)
            .map(|m| m.transform_point3(offset))
    }
}

fn md3_normal_lut() -> &'static [(f32, f32); 256] {
    static LUT: OnceLock<[(f32, f32); 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        std::array::from_fn(|i| {
            let angle = (i as f32) * (std::f32::consts::TAU / 256.0);
            angle.sin_cos()
        })
    })
}

/// Decode an id Tech 3 `.md3` spherical 16-bit normal into a unit [`Vec3`].
///
/// Low byte is the polar angle (`lng`, zenith from `+Z`); high byte is the azimuthal angle
/// (`lat` in the `XY` plane), matching `R_LoadMD3` / `RB_SurfaceMesh`.
#[inline]
#[must_use]
pub fn decode_md3_normal(encoded: u16) -> Vec3 {
    let lut = md3_normal_lut();
    let (sin_lng, cos_lng) = lut[(encoded & 0xff) as usize];
    let (sin_lat, cos_lat) = lut[((encoded >> 8) & 0xff) as usize];
    Vec3::new(cos_lat * sin_lng, sin_lat * sin_lng, cos_lng)
}

/// Encode a unit normal vector into the id Tech 3 `.md3` 16-bit spherical format.
#[must_use]
pub fn encode_md3_normal(normal: Vec3) -> u16 {
    let n = normal.normalize_or_zero();
    if n.x == 0.0 && n.y == 0.0 {
        let lng: u16 = if n.z >= 0.0 { 0 } else { 128 };
        return lng;
    }
    let scale = 256.0 / std::f32::consts::TAU;
    let lat = (n.y.atan2(n.x) * scale).round().rem_euclid(256.0) as u8;
    let lng = (n.z.clamp(-1.0, 1.0).acos() * scale)
        .round()
        .rem_euclid(256.0) as u8;
    (u16::from(lat) << 8) | u16::from(lng)
}

/// Convert compressed id Tech 3 `i16` angle to degrees.
#[inline]
#[must_use]
pub fn short_to_angle_deg(v: i16) -> f32 {
    f32::from(v) * SHORT_TO_ANGLE_DEG
}

/// Convert id Tech 3 Euler angles `(pitch, yaw, roll)` in degrees into an orthonormal basis `Mat3`.
///
/// Columns are `[forward, left, up]`, matching `AnglesToAxis` in W:ET `q_math.c`.
#[must_use]
pub fn angles_to_axis(angles_deg: Vec3) -> Mat3 {
    let (sp, cp) = angles_deg.x.to_radians().sin_cos();
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let (sr, cr) = angles_deg.z.to_radians().sin_cos();

    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let left = Vec3::new(sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, sr * cp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);

    Mat3::from_cols(forward, left, up)
}

/// Compute the unit forward vector from id Tech 3 `(pitch, yaw)` in degrees.
///
/// Matches `AngleVectors` forward component used for `.mdx`/`.mds` `ofsAngles`.
#[must_use]
pub fn angle_forward(pitch_deg: f32, yaw_deg: f32) -> Vec3 {
    let (sp, cp) = pitch_deg.to_radians().sin_cos();
    let (sy, cy) = yaw_deg.to_radians().sin_cos();
    Vec3::new(cp * cy, cp * sy, -sp)
}

/// Bounds-checked little-endian slice reader that never panics on truncated or malformed inputs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    /// Create a reader starting at offset 0 of `data`.
    #[inline]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Create a reader positioned at `offset` within `data`, validating bounds.
    #[inline]
    pub(crate) fn at(
        data: &'a [u8],
        offset: usize,
        context: &'static str,
    ) -> Result<Self, ModelError> {
        if offset > data.len() {
            return Err(ModelError::InvalidOffset {
                context,
                offset: offset as i64,
                size: data.len(),
            });
        }
        Ok(Self { data, pos: offset })
    }

    /// Current byte position.
    #[inline]
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining unread bytes.
    #[inline]
    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Read an exact slice of `len` bytes.
    #[inline]
    pub(crate) fn read_bytes(
        &mut self,
        len: usize,
        context: &'static str,
    ) -> Result<&'a [u8], ModelError> {
        let end = self.pos.checked_add(len).ok_or(ModelError::UnexpectedEof {
            context,
            required: len,
            available: self.remaining(),
        })?;
        if end > self.data.len() {
            return Err(ModelError::UnexpectedEof {
                context,
                required: len,
                available: self.remaining(),
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Read a fixed 4-byte array (typically magic identifiers).
    #[inline]
    pub(crate) fn read_array<const N: usize>(
        &mut self,
        context: &'static str,
    ) -> Result<[u8; N], ModelError> {
        let bytes = self.read_bytes(N, context)?;
        let mut out = [0u8; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    /// Read a little-endian `i16`.
    #[inline]
    pub(crate) fn read_i16(&mut self, context: &'static str) -> Result<i16, ModelError> {
        Ok(i16::from_le_bytes(self.read_array::<2>(context)?))
    }

    /// Read a little-endian `u16`.
    #[inline]
    pub(crate) fn read_u16(&mut self, context: &'static str) -> Result<u16, ModelError> {
        Ok(u16::from_le_bytes(self.read_array::<2>(context)?))
    }

    /// Read a little-endian `i32`.
    #[inline]
    pub(crate) fn read_i32(&mut self, context: &'static str) -> Result<i32, ModelError> {
        Ok(i32::from_le_bytes(self.read_array::<4>(context)?))
    }

    /// Read a little-endian `f32`.
    #[inline]
    pub(crate) fn read_f32(&mut self, context: &'static str) -> Result<f32, ModelError> {
        Ok(f32::from_le_bytes(self.read_array::<4>(context)?))
    }

    /// Read a 3-component `Vec3` (`[f32; 3]`).
    #[inline]
    pub(crate) fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, ModelError> {
        let x = self.read_f32(context)?;
        let y = self.read_f32(context)?;
        let z = self.read_f32(context)?;
        Ok(Vec3::new(x, y, z))
    }

    /// Read a 3x3 id Tech 3 basis matrix stored as 3 consecutive `vec3_t` rows (`axis[0..3]`),
    /// returning a column-major [`Mat3`] whose columns are `[axis[0], axis[1], axis[2]]`.
    #[inline]
    pub(crate) fn read_axis(&mut self, context: &'static str) -> Result<Mat3, ModelError> {
        let col0 = self.read_vec3(context)?;
        let col1 = self.read_vec3(context)?;
        let col2 = self.read_vec3(context)?;
        Ok(Mat3::from_cols(col0, col1, col2))
    }

    /// Read a fixed-size NUL-terminated ASCII/UTF-8 string field (e.g. `char name[64]`).
    pub(crate) fn read_cstr(
        &mut self,
        len: usize,
        context: &'static str,
    ) -> Result<String, ModelError> {
        let raw = self.read_bytes(len, context)?;
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        Ok(String::from_utf8_lossy(&raw[..end]).into_owned())
    }
}

/// Validate a non-negative `i32` count and convert it to `usize`.
#[inline]
pub(crate) fn non_negative_count(count: i32, context: &'static str) -> Result<usize, ModelError> {
    if count < 0 {
        return Err(ModelError::InvalidCount { context, count });
    }
    Ok(count as usize)
}

/// Validate a non-negative `i32` offset relative to `base` and verify it falls within `total_len`.
#[inline]
pub(crate) fn checked_offset(
    base: usize,
    rel: i32,
    total_len: usize,
    context: &'static str,
) -> Result<usize, ModelError> {
    if rel < 0 {
        return Err(ModelError::InvalidOffset {
            context,
            offset: i64::from(rel),
            size: total_len,
        });
    }
    let abs = base
        .checked_add(rel as usize)
        .ok_or(ModelError::InvalidOffset {
            context,
            offset: base as i64 + i64::from(rel),
            size: total_len,
        })?;
    if abs > total_len {
        return Err(ModelError::InvalidOffset {
            context,
            offset: abs as i64,
            size: total_len,
        });
    }
    Ok(abs)
}

/// Validate that a contiguous array of `count` elements of `elem_size` bytes starting at `offset`
/// fits within `total_len`, returning the byte end offset.
#[inline]
pub(crate) fn checked_span(
    offset: usize,
    count: usize,
    elem_size: usize,
    total_len: usize,
    context: &'static str,
) -> Result<usize, ModelError> {
    let byte_len = count
        .checked_mul(elem_size)
        .ok_or(ModelError::InvalidOffset {
            context,
            offset: offset as i64,
            size: total_len,
        })?;
    let end = offset
        .checked_add(byte_len)
        .ok_or(ModelError::InvalidOffset {
            context,
            offset: offset as i64,
            size: total_len,
        })?;
    if end > total_len {
        return Err(ModelError::UnexpectedEof {
            context,
            required: byte_len,
            available: total_len.saturating_sub(offset),
        });
    }
    Ok(end)
}

/// Validate a non-negative vertex index against `num_verts`.
#[inline]
pub(crate) fn checked_vert_index(
    raw: i32,
    num_verts: usize,
    surface: &str,
) -> Result<u32, ModelError> {
    if raw < 0 || (raw as usize) >= num_verts {
        return Err(ModelError::InvalidVertexIndex {
            surface: surface.to_owned(),
            index: raw,
            num_verts,
        });
    }
    Ok(raw as u32)
}

/// Token emitted by [`tokenize_com`] for id Tech 3 script/config files (`.script`, `.weap`,
/// `weapon.cfg`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ComToken<'a> {
    pub(crate) text: &'a str,
    pub(crate) line: usize,
    pub(crate) newline_before: bool,
    pub(crate) quoted: bool,
}

impl ComToken<'_> {
    pub(crate) fn is_open(&self) -> bool {
        !self.quoted && self.text == "{"
    }

    pub(crate) fn is_close(&self) -> bool {
        !self.quoted && self.text == "}"
    }

    pub(crate) fn is_brace(&self) -> bool {
        !self.quoted && (self.text == "{" || self.text == "}")
    }
}

/// `COM_ParseExt` / `COM_Parse` tokenizer: whitespace separated, `//` and `/* */` comments,
/// quoted strings, and optional standalone `{` / `}` brace tokens when `split_braces` is true.
pub(crate) fn tokenize_com(text: &str, split_braces: bool) -> Vec<ComToken<'_>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut newline = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            newline = true;
            i += 1;
        } else if c <= b' ' {
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if split_braces && (c == b'{' || c == b'}') {
            out.push(ComToken {
                text: &text[i..i + 1],
                line,
                newline_before: newline,
                quoted: false,
            });
            newline = false;
            i += 1;
        } else if c == b'"' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                i += 1;
            }
            out.push(ComToken {
                text: &text[start..i],
                line,
                newline_before: newline,
                quoted: true,
            });
            newline = false;
            if i < b.len() && b[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            if split_braces {
                while i < b.len()
                    && b[i] > b' '
                    && b[i] != b'{'
                    && b[i] != b'}'
                    && b[i] != b'"'
                    && !(b[i] == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*')))
                {
                    i += 1;
                }
            } else {
                while i < b.len() && b[i] > b' ' {
                    i += 1;
                }
            }
            out.push(ComToken {
                text: &text[start..i],
                line,
                newline_before: newline,
                quoted: false,
            });
            newline = false;
        }
    }
    out
}
