//! Data structures and constants for Wolfenstein: Enemy Territory IBSP v47 lumps.
//!
//! All spatial coordinates remain in native id Tech 3 **Z-up `f32`** (`glam::Vec3`).

use std::ops::Range;
use std::sync::OnceLock;

use glam::{Vec2, Vec3};

use crate::error::BspError;

/// Required 4-byte IBSP magic signature.
pub const BSP_MAGIC: [u8; 4] = *b"IBSP";

/// Required IBSP format version for Wolfenstein: Enemy Territory.
pub const BSP_VERSION: i32 = 47;

/// Number of lump directory entries in an IBSP v47 header.
pub const LUMP_COUNT: usize = 17;

/// Exact byte length of an IBSP v47 header (`4 + 4 + 17 * 8`).
pub const BSP_HEADER_SIZE: usize = 8 + LUMP_COUNT * 8;

/// Width in pixels of each internal lightmap slab.
pub const LIGHTMAP_WIDTH: usize = 128;

/// Height in pixels of each internal lightmap slab.
pub const LIGHTMAP_HEIGHT: usize = 128;

/// Byte size of a single 128×128 RGB8 lightmap slab (`49_152` bytes).
pub const LIGHTMAP_BYTES: usize = LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * 3;

/// Default worldspawn `gridsize` when not overridden by the `worldspawn` entity.
pub const DEFAULT_LIGHTGRID_SIZE: Vec3 = Vec3::new(64.0, 64.0, 128.0);

/// Struct byte strides for fixed-size IBSP v47 lumps.
pub mod strides {
    /// `dshader_t`: 64-byte name + `surface_flags: i32` + `content_flags: i32`.
    pub const SHADER: usize = 72;
    /// `dplane_t`: `normal: [f32; 3]` + `dist: f32`.
    pub const PLANE: usize = 16;
    /// `dnode_t`: `plane: i32` + `children: [i32; 2]` + `mins: [i32; 3]` + `maxs: [i32; 3]`.
    pub const NODE: usize = 36;
    /// `dleaf_t`: `cluster`, `area`, `mins[3]`, `maxs[3]`, `first/num` leaf faces & brushes.
    pub const LEAF: usize = 48;
    /// `leafface`: `i32`.
    pub const LEAF_FACE: usize = 4;
    /// `leafbrush`: `i32`.
    pub const LEAF_BRUSH: usize = 4;
    /// `dmodel_t`: `mins[3]`, `maxs[3]`, `first/num` faces & brushes.
    pub const MODEL: usize = 40;
    /// `dbrush_t`: `first_side`, `num_sides`, `shader_num`.
    pub const BRUSH: usize = 12;
    /// `dbrushside_t`: `plane_num`, `shader_num`.
    pub const BRUSH_SIDE: usize = 8;
    /// `drawVert_t`: `xyz[3]`, `st[2]`, `lightmap[2]`, `normal[3]`, `color[4]`.
    pub const DRAW_VERT: usize = 44;
    /// `drawIndex`: `i32`.
    pub const DRAW_INDEX: usize = 4;
    /// `dfog_t`: 64-byte shader + `brush_num: i32` + `visible_side: i32`.
    pub const FOG: usize = 72;
    /// `dsurface_t`: 104-byte surface record.
    pub const FACE: usize = 104;
    /// Internal 128×128 RGB8 lightmap slab.
    pub const LIGHTMAP: usize = super::LIGHTMAP_BYTES;
    /// `dlightgrid_t`: `ambient[3]`, `directed[3]`, `latLong[2]`.
    pub const LIGHT_GRID: usize = 8;
}

/// Identifies each of the 17 IBSP v47 lumps by index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum LumpKind {
    /// Lump 0: ASCII entity key-value definitions.
    Entities = 0,
    /// Lump 1: Shaders / textures (`dshader_t`, 72 bytes).
    Shaders = 1,
    /// Lump 2: BSP splitting and brush planes (`dplane_t`, 16 bytes).
    Planes = 2,
    /// Lump 3: BSP tree internal nodes (`dnode_t`, 36 bytes).
    Nodes = 3,
    /// Lump 4: BSP tree leaves (`dleaf_t`, 48 bytes).
    Leaves = 4,
    /// Lump 5: Leaf-to-face index table (`i32`, 4 bytes).
    LeafFaces = 5,
    /// Lump 6: Leaf-to-brush index table (`i32`, 4 bytes).
    LeafBrushes = 6,
    /// Lump 7: Inline brush models (`dmodel_t`, 40 bytes).
    Models = 7,
    /// Lump 8: Convex brushes (`dbrush_t`, 12 bytes).
    Brushes = 8,
    /// Lump 9: Brush sides (`dbrushside_t`, 8 bytes).
    BrushSides = 9,
    /// Lump 10: Surface draw vertices (`drawVert_t`, 44 bytes).
    DrawVerts = 10,
    /// Lump 11: Surface draw/mesh vertex indices (`i32`, 4 bytes).
    DrawIndexes = 11,
    /// Lump 12: Fog volumes (`dfog_t`, 72 bytes).
    Fogs = 12,
    /// Lump 13: Renderable surfaces/faces (`dsurface_t`, 104 bytes).
    Faces = 13,
    /// Lump 14: Internal 128×128 RGB8 lightmap slabs (49,152 bytes each).
    Lightmaps = 14,
    /// Lump 15: Volumetric entity lighting grid cells (`dlightgrid_t`, 8 bytes).
    LightGrid = 15,
    /// Lump 16: Cluster-to-cluster PVS bitvector table.
    VisData = 16,
}

impl LumpKind {
    /// All 17 lump kinds in canonical directory order (`0..17`).
    pub const ALL: [Self; LUMP_COUNT] = [
        Self::Entities,
        Self::Shaders,
        Self::Planes,
        Self::Nodes,
        Self::Leaves,
        Self::LeafFaces,
        Self::LeafBrushes,
        Self::Models,
        Self::Brushes,
        Self::BrushSides,
        Self::DrawVerts,
        Self::DrawIndexes,
        Self::Fogs,
        Self::Faces,
        Self::Lightmaps,
        Self::LightGrid,
        Self::VisData,
    ];

    /// Zero-based lump directory index.
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// A single `(offset, length)` entry in the IBSP header lump directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LumpDirEntry {
    /// Byte offset from the start of the BSP file.
    pub offset: i32,
    /// Byte length of the lump payload.
    pub length: i32,
}

/// Parsed 144-byte IBSP v47 file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BspHeader {
    /// 4-byte signature (`b"IBSP"`).
    pub magic: [u8; 4],
    /// Format version (`47` for Wolfenstein: Enemy Territory).
    pub version: i32,
    /// Directory entries for all 17 lumps.
    pub lumps: [LumpDirEntry; LUMP_COUNT],
}

/// Lump 1: Shader / texture reference (`dshader_t`, 72 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BspShader {
    /// NUL-terminated shader or texture path (up to 64 bytes on disk).
    pub name: String,
    /// Surface flags bitmask (`SURF_*`).
    pub surface_flags: i32,
    /// Contents flags bitmask (`CONTENTS_*`).
    pub content_flags: i32,
}

/// Lump 2: Splitting or brush plane (`dplane_t`, 16 bytes) in Z-up space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BspPlane {
    /// Unit plane normal.
    pub normal: Vec3,
    /// Signed distance along `normal` from the origin (`normal.dot(p) == dist`).
    pub dist: f32,
}

impl BspPlane {
    /// Signed distance from `point` to this plane (`normal.dot(point) - dist`).
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        self.normal.dot(point) - self.dist
    }
}

/// Lump 3: BSP tree internal node (`dnode_t`, 36 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BspNode {
    /// Index into `planes`.
    pub plane: i32,
    /// Child indices: non-negative refers to `nodes[child]`, negative refers to `leaves[(!child) as usize]`.
    pub children: [i32; 2],
    /// Integer AABB minimum bounds `[x, y, z]`.
    pub mins: [i32; 3],
    /// Integer AABB maximum bounds `[x, y, z]`.
    pub maxs: [i32; 3],
}

/// Lump 4: BSP tree leaf (`dleaf_t`, 48 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BspLeaf {
    /// PVS visibility cluster index, or `-1` for solid / outside-world leaves.
    pub cluster: i32,
    /// Areaportal area index, or `-1` if unassigned.
    pub area: i32,
    /// Integer AABB minimum bounds `[x, y, z]`.
    pub mins: [i32; 3],
    /// Integer AABB maximum bounds `[x, y, z]`.
    pub maxs: [i32; 3],
    /// Starting index in `leaf_faces`.
    pub first_leaf_face: i32,
    /// Number of entries in `leaf_faces`.
    pub num_leaf_faces: i32,
    /// Starting index in `leaf_brushes`.
    pub first_leaf_brush: i32,
    /// Number of entries in `leaf_brushes`.
    pub num_leaf_brushes: i32,
}

/// Lump 7: Worldspawn (`*0`) or inline brush submodel (`*1`, `*2`, ...) (`dmodel_t`, 40 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BspModel {
    /// Axis-aligned bounding box minimum in native Z-up world units.
    pub mins: Vec3,
    /// Axis-aligned bounding box maximum in native Z-up world units.
    pub maxs: Vec3,
    /// Starting index in `faces`.
    pub first_face: i32,
    /// Number of contiguous faces belonging to this model.
    pub num_faces: i32,
    /// Starting index in `brushes`.
    pub first_brush: i32,
    /// Number of contiguous brushes belonging to this model.
    pub num_brushes: i32,
}

/// Metadata summary for a worldspawn (`*0`) or inline brush model (`*1`, `*2`, ...).
#[derive(Debug, Clone, PartialEq)]
pub struct SubmodelInfo {
    /// Zero-based model index (`0` = worldspawn, `1..` = inline brush models `*1`, `*2`, ...).
    pub index: usize,
    /// `true` for the worldspawn model (`*0`), `false` for inline brush submodels.
    pub is_worldspawn: bool,
    /// Axis-aligned bounding box minimum in native Z-up coordinates.
    pub mins: Vec3,
    /// Axis-aligned bounding box maximum in native Z-up coordinates.
    pub maxs: Vec3,
    /// Validated face slice range inside `BspMap::faces`.
    pub face_range: Range<usize>,
    /// Validated brush slice range inside `BspMap::brushes`.
    pub brush_range: Range<usize>,
}

/// Lump 8: Convex collision brush (`dbrush_t`, 12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BspBrush {
    /// Starting index in `brush_sides`.
    pub first_side: i32,
    /// Number of brush sides forming this convex volume.
    pub num_sides: i32,
    /// Index into `shaders` providing surface and content flags.
    pub shader_num: i32,
}

/// Lump 9: Brush side plane/shader pair (`dbrushside_t`, 8 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BspBrushSide {
    /// Index into `planes`.
    pub plane_num: i32,
    /// Index into `shaders`.
    pub shader_num: i32,
}

/// Lump 10: Surface vertex (`drawVert_t`, 44 bytes) in Z-up coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BspDrawVert {
    /// Vertex position in native id Tech 3 Z-up space.
    pub position: Vec3,
    /// Primary diffuse/shader texture coordinates (`UV_0`).
    pub uv0: Vec2,
    /// Lightmap texture coordinates (`UV_1`).
    pub uv1: Vec2,
    /// Surface normal in native Z-up space.
    pub normal: Vec3,
    /// Vertex RGBA8 color.
    pub color: [u8; 4],
}

/// Lump 12: Fog volume (`dfog_t`, 72 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BspFog {
    /// Shader name defining fog density, color, and distance.
    pub shader: String,
    /// Brush index defining the fog volume.
    pub brush_num: i32,
    /// Visible side index (or `-1` if all sides are visible).
    pub visible_side: i32,
}

/// Surface type discriminant stored in `dsurface_t::surfaceType` (IBSP v47).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum FaceType {
    /// Planar polygon face (`MST_PLANAR = 1`).
    Planar = 1,
    /// Biquadratic Bezier curved patch (`MST_PATCH = 2`).
    Patch = 2,
    /// Arbitrary triangle soup / static mesh (`MST_TRIANGLE_SOUP = 3`).
    Mesh = 3,
    /// Lens flare billboard (`MST_FLARE = 4`).
    Flare = 4,
    /// Wolfenstein: Enemy Territory instanced foliage (`MST_FOLIAGE = 5`).
    Foliage = 5,
}

impl FaceType {
    /// Convert a raw `i32` surface type from a face record.
    pub fn from_raw(raw: i32, face_index: usize) -> Result<Self, BspError> {
        match raw {
            1 => Ok(Self::Planar),
            2 => Ok(Self::Patch),
            3 => Ok(Self::Mesh),
            4 => Ok(Self::Flare),
            5 => Ok(Self::Foliage),
            _ => Err(BspError::InvalidFaceType { face_index, raw }),
        }
    }
}

/// Lump 13: Renderable surface / face (`dsurface_t`, 104 bytes).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BspFace {
    /// Index into `shaders`.
    pub shader_num: i32,
    /// Index into `fogs`, or `-1` when not affected by fog.
    pub fog_num: i32,
    /// Geometry type of this face.
    pub face_type: FaceType,
    /// Starting vertex index in `draw_verts`.
    pub first_vert: i32,
    /// Number of vertices in `draw_verts`.
    pub num_verts: i32,
    /// Starting index in `draw_indexes`.
    pub first_index: i32,
    /// Number of indices in `draw_indexes`.
    pub num_indexes: i32,
    /// Lightmap index (negative for vertex-lit or external lightmaps).
    pub lightmap_num: i32,
    /// Sub-rectangle X offset inside the lightmap atlas.
    pub lightmap_x: i32,
    /// Sub-rectangle Y offset inside the lightmap atlas.
    pub lightmap_y: i32,
    /// Sub-rectangle width inside the lightmap atlas.
    pub lightmap_width: i32,
    /// Sub-rectangle height inside the lightmap atlas.
    pub lightmap_height: i32,
    /// World-space lightmap origin (or flare origin for `FaceType::Flare`).
    pub lightmap_origin: Vec3,
    /// Lightmap world-space projection vectors `[s_vec, t_vec, normal]`.
    pub lightmap_vecs: [Vec3; 3],
    /// Control-point grid width for `FaceType::Patch` (odd, `>= 3`).
    pub patch_width: i32,
    /// Control-point grid height for `FaceType::Patch` (odd, `>= 3`).
    pub patch_height: i32,
}

/// Lump 14: Internal 128×128 RGB8 lightmap slab (`49_152` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BspLightmap {
    /// Raw row-major RGB8 texel buffer of length [`LIGHTMAP_BYTES`].
    pub data: Vec<u8>,
}

impl BspLightmap {
    /// Read the RGB8 texel at `(x, y)` if within `0..128`.
    #[must_use]
    pub fn pixel(&self, x: usize, y: usize) -> Option<[u8; 3]> {
        if x >= LIGHTMAP_WIDTH || y >= LIGHTMAP_HEIGHT {
            return None;
        }
        let base = (y * LIGHTMAP_WIDTH + x) * 3;
        if base + 3 > self.data.len() {
            return None;
        }
        Some([self.data[base], self.data[base + 1], self.data[base + 2]])
    }
}

/// Lump 15: Single 8-byte volumetric lightgrid cell (`dlightgrid_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LightGridCell {
    /// Ambient RGB8 lighting.
    pub ambient: [u8; 3],
    /// Directed (sun/key light) RGB8 lighting.
    pub directed: [u8; 3],
    /// Spherical direction angles `[lat, lng]` encoded in `0..=255` (`2π / 256` steps).
    pub lat_long: [u8; 2],
}

/// Precomputed 256-entry `(sin, cos)` table for `(i as f32) * (TAU / 256.0)`.
#[inline]
fn light_direction_sin_cos_lut() -> &'static [(f32, f32); 256] {
    static LUT: OnceLock<[(f32, f32); 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        const SCALE: f32 = std::f32::consts::TAU / 256.0;
        std::array::from_fn(|i| {
            let angle = (i as f32) * SCALE;
            (angle.sin(), angle.cos())
        })
    })
}

impl LightGridCell {
    /// Returns `true` if both ambient and directed RGB channels are all zero.
    #[must_use]
    pub const fn is_unlit(self) -> bool {
        self.ambient[0] == 0
            && self.ambient[1] == 0
            && self.ambient[2] == 0
            && self.directed[0] == 0
            && self.directed[1] == 0
            && self.directed[2] == 0
    }

    /// Decode `lat_long` into a unit direction vector in native Z-up coordinates.
    #[must_use]
    pub fn light_direction(self) -> Vec3 {
        let lut = light_direction_sin_cos_lut();
        let (sin_lat, cos_lat) = lut[usize::from(self.lat_long[0])];
        let (sin_lng, cos_lng) = lut[usize::from(self.lat_long[1])];
        Vec3::new(sin_lat * cos_lng, sin_lat * sin_lng, cos_lat)
    }
}

/// Result of trilinearly sampling the volumetric [`LightGrid`] at a world position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightGridSample {
    /// Normalized ambient RGB lighting in `[0.0, 1.0]`.
    pub ambient: Vec3,
    /// Normalized directed RGB lighting in `[0.0, 1.0]`.
    pub directed: Vec3,
    /// Unit light direction vector in native Z-up coordinates.
    pub direction: Vec3,
}

impl Default for LightGridSample {
    fn default() -> Self {
        Self {
            ambient: Vec3::ZERO,
            directed: Vec3::ZERO,
            direction: Vec3::Z,
        }
    }
}

/// Volumetric lighting grid constructed from Lump 15, `models[0]` bounds, and worldspawn `gridsize`.
#[derive(Debug, Clone, PartialEq)]
pub struct LightGrid {
    /// Snapped grid origin in native Z-up coordinates.
    pub origin: Vec3,
    /// Cell spacing along `[X, Y, Z]` (defaults to `[64, 64, 128]`).
    pub cell_size: Vec3,
    /// Number of grid cells along `[X, Y, Z]`.
    pub bounds: [usize; 3],
    /// Flat cell array indexed as `x + y * bounds[0] + z * bounds[0] * bounds[1]`.
    pub cells: Vec<LightGridCell>,
}

impl LightGrid {
    /// Construct a [`LightGrid`] from `models[0]` bounds, desired `cell_size`, and parsed cells.
    ///
    /// Uses the exact id Tech 3 / W:ET snapping rules (`ceil(mins / size)` and `floor(maxs / size)`).
    #[must_use]
    pub fn from_world_bounds(
        world_mins: Vec3,
        world_maxs: Vec3,
        cell_size: Vec3,
        cells: Vec<LightGridCell>,
    ) -> Self {
        let safe_size = Vec3::new(
            if cell_size.x > 0.0 {
                cell_size.x
            } else {
                DEFAULT_LIGHTGRID_SIZE.x
            },
            if cell_size.y > 0.0 {
                cell_size.y
            } else {
                DEFAULT_LIGHTGRID_SIZE.y
            },
            if cell_size.z > 0.0 {
                cell_size.z
            } else {
                DEFAULT_LIGHTGRID_SIZE.z
            },
        );

        let min_x = safe_size.x * (world_mins.x / safe_size.x).ceil();
        let min_y = safe_size.y * (world_mins.y / safe_size.y).ceil();
        let min_z = safe_size.z * (world_mins.z / safe_size.z).ceil();

        let max_x = safe_size.x * (world_maxs.x / safe_size.x).floor();
        let max_y = safe_size.y * (world_maxs.y / safe_size.y).floor();
        let max_z = safe_size.z * (world_maxs.z / safe_size.z).floor();

        let count = |min_v: f32, max_v: f32, step: f32| -> usize {
            let span = (max_v - min_v) / step;
            if !span.is_finite() || max_v < min_v {
                0
            } else {
                (span.round().max(0.0) as usize).saturating_add(1)
            }
        };

        let bounds = [
            count(min_x, max_x, safe_size.x),
            count(min_y, max_y, safe_size.y),
            count(min_z, max_z, safe_size.z),
        ];

        Self {
            origin: Vec3::new(min_x, min_y, min_z),
            cell_size: safe_size,
            bounds,
            cells,
        }
    }

    /// Returns an empty lightgrid with default spacing.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            origin: Vec3::ZERO,
            cell_size: DEFAULT_LIGHTGRID_SIZE,
            bounds: [0, 0, 0],
            cells: Vec::new(),
        }
    }

    /// Returns `true` if the lightgrid has no cells or any zero dimension.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty() || self.bounds[0] == 0 || self.bounds[1] == 0 || self.bounds[2] == 0
    }

    /// Fetch the cell at integer grid coordinates `(x, y, z)`.
    #[must_use]
    pub fn get(&self, x: usize, y: usize, z: usize) -> Option<LightGridCell> {
        if x >= self.bounds[0] || y >= self.bounds[1] || z >= self.bounds[2] {
            return None;
        }
        let xy = self.bounds[0].checked_mul(self.bounds[1])?;
        let idx = x
            .checked_add(y.checked_mul(self.bounds[0])?)?
            .checked_add(z.checked_mul(xy)?)?;
        self.cells.get(idx).copied()
    }

    /// Trilinearly sample ambient light, directed light, and light direction at `pos` (Z-up).
    ///
    /// Out-of-bounds positions are clamped to the valid grid volume; unlit void cells are
    /// weighted out during interpolation matching id Tech 3 `R_SetupEntityLightingGrid`.
    #[must_use]
    pub fn sample(&self, pos: Vec3) -> LightGridSample {
        if self.is_empty() {
            return LightGridSample::default();
        }
        let dim_x = self.bounds[0];
        let Some(xy) = dim_x.checked_mul(self.bounds[1]) else {
            return LightGridSample::default();
        };

        let rel = (pos - self.origin) / self.cell_size;

        let clamp_axis = |v: f32, dim: usize| -> (usize, usize, f32) {
            if dim <= 1 {
                return (0, 0, 0.0);
            }
            let max_f = (dim - 1) as f32;
            let clamped = v.clamp(0.0, max_f);
            let i0 = (clamped.floor() as usize).min(dim - 1);
            let i1 = (i0 + 1).min(dim - 1);
            let frac = (clamped - i0 as f32).clamp(0.0, 1.0);
            (i0, i1, frac)
        };

        let (x0, x1, fx) = clamp_axis(rel.x, dim_x);
        let (y0, y1, fy) = clamp_axis(rel.y, self.bounds[1]);
        let (z0, z1, fz) = clamp_axis(rel.z, self.bounds[2]);

        let xs = [(x0, 1.0 - fx), (x1, fx)];
        let ys = [(y0, 1.0 - fy), (y1, fy)];
        let zs = [(z0, 1.0 - fz), (z1, fz)];

        let mut total_weight = 0.0_f32;
        let mut ambient_sum = Vec3::ZERO;
        let mut directed_sum = Vec3::ZERO;
        let mut dir_sum = Vec3::ZERO;

        for (z, wz) in zs {
            let Some(z_off) = z.checked_mul(xy) else {
                continue;
            };
            for (y, wy) in ys {
                let Some(yz_off) = z_off.checked_add(y * dim_x) else {
                    continue;
                };
                for (x, wx) in xs {
                    let weight = wx * wy * wz;
                    if weight <= 0.0 {
                        continue;
                    }
                    let Some(&cell) = yz_off.checked_add(x).and_then(|idx| self.cells.get(idx))
                    else {
                        continue;
                    };
                    if cell.is_unlit() {
                        continue;
                    }
                    let amb = Vec3::new(
                        f32::from(cell.ambient[0]),
                        f32::from(cell.ambient[1]),
                        f32::from(cell.ambient[2]),
                    ) / 255.0;
                    let dir_col = Vec3::new(
                        f32::from(cell.directed[0]),
                        f32::from(cell.directed[1]),
                        f32::from(cell.directed[2]),
                    ) / 255.0;

                    ambient_sum += amb * weight;
                    directed_sum += dir_col * weight;
                    dir_sum += cell.light_direction() * weight;
                    total_weight += weight;
                }
            }
        }

        if total_weight <= 0.0 {
            return LightGridSample::default();
        }

        let inv = 1.0 / total_weight;
        let direction = if dir_sum.length_squared() > 1e-8 {
            dir_sum.normalize()
        } else {
            Vec3::Z
        };

        LightGridSample {
            ambient: ambient_sum * inv,
            directed: directed_sum * inv,
            direction,
        }
    }
}

/// Lump 16: Potentially Visible Set (PVS) cluster bitvector table.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BspVisData {
    /// Number of visibility clusters.
    pub num_vecs: i32,
    /// Byte length of each cluster's visibility bitvector.
    pub vec_size: i32,
    /// Packed bitvectors (`num_vecs * vec_size` bytes).
    pub vecs: Vec<u8>,
}

impl BspVisData {
    /// Returns `true` if no PVS visibility data is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.num_vecs <= 0 || self.vec_size <= 0 || self.vecs.is_empty()
    }

    /// Returns `true` if `test_cluster` is potentially visible from `from_cluster`.
    ///
    /// Negative clusters (outside-world / void) and empty/unvised maps safely return `true`.
    #[must_use]
    pub fn is_cluster_visible(&self, from_cluster: i32, test_cluster: i32) -> bool {
        if from_cluster < 0 || test_cluster < 0 || self.is_empty() {
            return true;
        }
        if from_cluster >= self.num_vecs || test_cluster >= self.num_vecs {
            return true;
        }

        let from = from_cluster as usize;
        let test = test_cluster as usize;
        let vec_size = self.vec_size as usize;

        let Some(offset) = from
            .checked_mul(vec_size)
            .and_then(|base| base.checked_add(test >> 3))
        else {
            return true;
        };

        let Some(&byte) = self.vecs.get(offset) else {
            return true;
        };

        (byte & (1_u8 << (test & 7))) != 0
    }
}
