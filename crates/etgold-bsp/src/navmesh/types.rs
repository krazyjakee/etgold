use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut, Index, IndexMut};

use glam::Vec3;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Magic header bytes for binary ETGold Tiled Navigation Mesh (`ENAV1`) files.
pub const ENAV_MAGIC: [u8; 4] = *b"ENAV";

/// Supported `ENAV` binary navigation mesh format version.
pub const ENAV_FORMAT_VERSION: u32 = 1;

/// Hard upper bound on an encoded `.egwnav` payload in bytes (128 MiB; a 64-unit-cell bake of a
/// ~49k-unit terrain world encodes to ~45 MB).
pub const MAX_NAV_BYTES: usize = 128 * 1024 * 1024;

/// Maximum number of tiles accepted in a single [`EgwNavMesh`].
pub const MAX_NAV_TILES: usize = 256;

/// Maximum number of vertices accepted in a single [`NavTile`].
pub const MAX_NAV_VERTS_PER_TILE: usize = 32_768;

/// Maximum number of convex walkable polygons accepted in a single [`NavTile`].
pub const MAX_NAV_POLYS_PER_TILE: usize = 16_384;

/// Maximum number of vertices per convex [`NavPoly`].
pub const MAX_NAV_VERTS_PER_POLY: usize = 8;

/// Maximum number of directed neighbour portal links accepted in a single [`NavTile`].
pub const MAX_NAV_LINKS_PER_TILE: usize = 65_536;

/// Maximum number of off-mesh traversal links accepted in a single [`EgwNavMesh`].
pub const MAX_NAV_OFFMESH_LINKS: usize = 65_536;

/// Standard walkable ground/floor polygon.
pub const NAV_AREA_WALKABLE: u32 = 1 << 0;
/// Shallow or wading water surface (`CONTENTS_WATER`).
pub const NAV_AREA_WATER: u32 = 1 << 1;
/// Wide, gently sloped surface suitable for wheeled/tracked vehicles.
pub const NAV_AREA_ROAD_VEHICLE: u32 = 1 << 2;
/// Low-headroom area passable only while crouching (`48u <= headroom < 72u`).
pub const NAV_AREA_CROUCH: u32 = 1 << 3;
/// Climbable ladder traversal (`SURF_LADDER`).
pub const NAV_AREA_LADDER: u32 = 1 << 4;
/// Stairway or step-up transition.
pub const NAV_AREA_STAIR: u32 = 1 << 5;
/// Doorway / dynamic brush threshold (`func_door` / `func_door_rotating`).
pub const NAV_AREA_DOORWAY: u32 = 1 << 6;
/// One-way ledge drop-down transition.
pub const NAV_AREA_DROP: u32 = 1 << 7;
/// Very-low-headroom area passable only while prone (`40u <= headroom < 48u`).
pub const NAV_AREA_PRONE: u32 = 1 << 8;
/// Open sky (`SURF_SKY`) directly overhead (eligible for airstrikes, artillery, and mortars).
pub const NAV_AREA_OUTDOOR: u32 = 1 << 9;
/// Soft ground surface (`SURF_LANDMINE` / grass / gravel / snow) suitable for Engineer landmines.
pub const NAV_AREA_MINEABLE: u32 = 1 << 10;
/// Jump pad launch off-mesh link (`trigger_push` / `CONTENTS_JUMPPAD`).
pub const NAV_AREA_JUMP_PAD: u32 = 1 << 11;
/// Teleporter off-mesh link (`trigger_teleport` / `CONTENTS_TELEPORTER`).
pub const NAV_AREA_TELEPORT: u32 = 1 << 12;
/// Polygon intersecting a dynamic inline brush model (`*N`: doors, constructibles, explosives).
pub const NAV_AREA_DYNAMIC_GATE: u32 = 1 << 13;
/// Bit shift of the optional 16-bit dynamic inline brush model gate ID (`*N`, `1..=65535`) packed
/// in the upper half of [`NavPoly::area_flags`] (`0` = no dynamic gate).
pub const NAV_AREA_GATE_ID_SHIFT: u32 = 16;
/// Bitmask covering the packed 16-bit dynamic inline brush model gate ID (`0xFFFF_0000`).
pub const NAV_AREA_GATE_ID_MASK: u32 = 0xFFFF_0000;
/// Bitmask of all currently defined `NAV_AREA_*` traversal flags (excluding the packed gate ID).
pub const NAV_AREA_KNOWN_MASK: u32 = NAV_AREA_WALKABLE
    | NAV_AREA_WATER
    | NAV_AREA_ROAD_VEHICLE
    | NAV_AREA_CROUCH
    | NAV_AREA_LADDER
    | NAV_AREA_STAIR
    | NAV_AREA_DOORWAY
    | NAV_AREA_DROP
    | NAV_AREA_PRONE
    | NAV_AREA_OUTDOOR
    | NAV_AREA_MINEABLE
    | NAV_AREA_JUMP_PAD
    | NAV_AREA_TELEPORT
    | NAV_AREA_DYNAMIC_GATE;

/// Pack a dynamic inline brush model gate ID (`*N`, `model_idx >= 1`) into `area_flags`, setting
/// [`NAV_AREA_DYNAMIC_GATE`]. Passing `model_idx == 0` clears both the packed ID and the gate bit.
#[inline]
#[must_use]
pub const fn nav_area_with_gate_id(area_flags: u32, model_idx: u16) -> u32 {
    let cleared = area_flags & !NAV_AREA_GATE_ID_MASK;
    if model_idx == 0 {
        cleared & !NAV_AREA_DYNAMIC_GATE
    } else {
        cleared | NAV_AREA_DYNAMIC_GATE | ((model_idx as u32) << NAV_AREA_GATE_ID_SHIFT)
    }
}

/// Extract the dynamic inline brush model gate ID (`*N`, `1..=65535`) packed in `area_flags`,
/// returning `None` when no dynamic gate ID is present.
#[inline]
#[must_use]
pub const fn nav_area_gate_id(area_flags: u32) -> Option<u16> {
    let id = (area_flags >> NAV_AREA_GATE_ID_SHIFT) as u16;
    if id == 0 { None } else { Some(id) }
}

/// Fixed byte length of the `ENAV1` file header.
pub(super) const ENAV_HEADER_BYTES: usize = 76;
/// Fixed byte length of a per-tile header inside `ENAV1`.
pub(super) const TILE_HEADER_BYTES: usize = 40;
/// Fixed byte length of a single vertex (`3 * f32`).
pub(super) const VERT_BYTES: usize = 12;
/// Minimum byte length of a serialized [`NavPoly`] (`vert_len = 3`).
pub(super) const MIN_POLY_BYTES: usize = 69;
/// Fixed byte length of a serialized [`NavLink`].
pub(super) const LINK_BYTES: usize = 29;
/// Fixed byte length of a serialized [`NavOffMeshLink`].
pub(super) const OFFMESH_BYTES: usize = 41;
/// Sentinel value encoding `Option::<NavPolyRef>::None` on disk.
pub(super) const SENTINEL_POLY_REF: u16 = u16::MAX;

/// Errors returned while decoding, validating, encoding, or loading an `.egwnav` file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NavMeshError {
    /// Input or encoded payload exceeds [`MAX_NAV_BYTES`].
    #[error("ENAV payload size {actual} exceeds maximum of {max} bytes")]
    TooLarge {
        /// Actual byte length.
        actual: usize,
        /// Hard cap in bytes.
        max: usize,
    },

    /// Payload ended before all declared header/tile/polygon/link bytes could be read.
    #[error("truncated ENAV {context}: needed {expected} bytes, got {actual}")]
    Truncated {
        /// Section being decoded.
        context: &'static str,
        /// Required remaining byte count.
        expected: usize,
        /// Actual remaining byte count.
        actual: usize,
    },

    /// File magic bytes did not match [`ENAV_MAGIC`].
    #[error("invalid ENAV magic bytes: {0:?}")]
    InvalidMagic([u8; 4]),

    /// Format version did not match [`ENAV_FORMAT_VERSION`].
    #[error("unsupported ENAV version {found} (expected {expected})")]
    UnsupportedVersion {
        /// Version decoded from input.
        found: u32,
        /// Supported version.
        expected: u32,
    },

    /// Unexpected trailing bytes remained after decoding the declared sections.
    #[error("ENAV payload has {0} unexpected trailing bytes")]
    TrailingBytes(usize),

    /// A declared collection count exceeded its hard safety cap.
    #[error("ENAV limit exceeded: {0}")]
    LimitExceeded(String),

    /// A coordinate, bound, or scalar dimension was non-finite, inverted, or out of range.
    #[error("ENAV coordinate or scalar out of bounds: {0}")]
    OutOfBounds(String),

    /// Polygon winding, vertex count, normal, or flags failed structural validation.
    #[error("invalid ENAV geometry: {0}")]
    InvalidGeometry(String),

    /// A vertex, link range, tile, or polygon index was out of range.
    #[error("invalid ENAV index: {0}")]
    InvalidIndex(String),

    /// Reading the `.egwnav` asset from the VFS failed.
    #[error("ENAV VFS error: {0}")]
    Vfs(String),
}

/// Stable reference identifying a single polygon inside an [`EgwNavMesh`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NavPolyRef {
    /// Zero-based index into [`EgwNavMesh::tiles`].
    pub tile_idx: u16,
    /// Zero-based index into [`NavTile::polys`].
    pub poly_idx: u16,
}

impl NavPolyRef {
    /// Construct a [`NavPolyRef`] from tile and polygon indices.
    #[inline]
    #[must_use]
    pub const fn new(tile_idx: u16, poly_idx: u16) -> Self {
        Self { tile_idx, poly_idx }
    }
}

/// Directed portal link from a source polygon to an adjacent polygon (intra-tile or cross-tile).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NavLink {
    /// Neighbouring destination polygon.
    pub target: NavPolyRef,
    /// Edge index (`0..source_poly.verts.len()`) crossed by this portal.
    pub edge: u8,
    /// Left endpoint of the shared traversable portal segment in Z-up world coordinates
    /// (oriented relative to crossing from the source polygon into `target`).
    pub portal_left: Vec3,
    /// Right endpoint of the shared traversable portal segment in Z-up world coordinates.
    pub portal_right: Vec3,
}

/// Inline fixed-capacity vertex index list for a convex [`NavPoly`] (at most
/// [`MAX_NAV_VERTS_PER_POLY`] vertices, stored inline with zero heap allocation).
#[derive(Clone, Copy, Eq)]
pub struct NavPolyVerts {
    data: [u16; MAX_NAV_VERTS_PER_POLY],
    len: u8,
}

impl NavPolyVerts {
    /// Construct an empty inline vertex list.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            data: [0; MAX_NAV_VERTS_PER_POLY],
            len: 0,
        }
    }

    /// Construct from a slice, returning `None` if `slice.len() > MAX_NAV_VERTS_PER_POLY`.
    #[inline]
    #[must_use]
    pub fn try_from_slice(slice: &[u16]) -> Option<Self> {
        if slice.len() > MAX_NAV_VERTS_PER_POLY {
            return None;
        }
        let mut data = [0_u16; MAX_NAV_VERTS_PER_POLY];
        data[..slice.len()].copy_from_slice(slice);
        Some(Self {
            data,
            len: slice.len() as u8,
        })
    }

    /// Number of stored vertex indices (`<= MAX_NAV_VERTS_PER_POLY`).
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Returns `true` when no vertex indices are stored.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Borrow the active vertex indices as a contiguous slice.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[u16] {
        &self.data[..usize::from(self.len)]
    }

    /// Mutably borrow the active vertex indices as a contiguous slice.
    #[inline]
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [u16] {
        &mut self.data[..usize::from(self.len)]
    }

    /// Append `vert_idx` if below [`MAX_NAV_VERTS_PER_POLY`], returning `true` on success.
    #[inline]
    pub fn push(&mut self, vert_idx: u16) -> bool {
        let idx = usize::from(self.len);
        if idx >= MAX_NAV_VERTS_PER_POLY {
            return false;
        }
        self.data[idx] = vert_idx;
        self.len += 1;
        true
    }
}

impl Default for NavPolyVerts {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for NavPolyVerts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl PartialEq for NavPolyVerts {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Hash for NavPolyVerts {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl Deref for NavPolyVerts {
    type Target = [u16];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for NavPolyVerts {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl AsRef<[u16]> for NavPolyVerts {
    #[inline]
    fn as_ref(&self) -> &[u16] {
        self.as_slice()
    }
}

impl AsMut<[u16]> for NavPolyVerts {
    #[inline]
    fn as_mut(&mut self) -> &mut [u16] {
        self.as_mut_slice()
    }
}

impl Index<usize> for NavPolyVerts {
    type Output = u16;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.as_slice()[index]
    }
}

impl IndexMut<usize> for NavPolyVerts {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.as_mut_slice()[index]
    }
}

impl<'a> IntoIterator for &'a NavPolyVerts {
    type Item = &'a u16;
    type IntoIter = std::slice::Iter<'a, u16>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a> IntoIterator for &'a mut NavPolyVerts {
    type Item = &'a mut u16;
    type IntoIter = std::slice::IterMut<'a, u16>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl IntoIterator for NavPolyVerts {
    type Item = u16;
    type IntoIter = std::iter::Take<std::array::IntoIter<u16, MAX_NAV_VERTS_PER_POLY>>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.data.into_iter().take(usize::from(self.len))
    }
}

impl From<&[u16]> for NavPolyVerts {
    #[inline]
    fn from(slice: &[u16]) -> Self {
        debug_assert!(slice.len() <= MAX_NAV_VERTS_PER_POLY);
        let count = slice.len().min(MAX_NAV_VERTS_PER_POLY);
        let mut data = [0_u16; MAX_NAV_VERTS_PER_POLY];
        data[..count].copy_from_slice(&slice[..count]);
        Self {
            data,
            len: count as u8,
        }
    }
}

impl From<Vec<u16>> for NavPolyVerts {
    #[inline]
    fn from(vec: Vec<u16>) -> Self {
        Self::from(vec.as_slice())
    }
}

impl<const N: usize> From<[u16; N]> for NavPolyVerts {
    #[inline]
    fn from(arr: [u16; N]) -> Self {
        Self::from(arr.as_slice())
    }
}

impl Serialize for NavPolyVerts {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for NavPolyVerts {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NavPolyVertsVisitor;

        impl<'de> Visitor<'de> for NavPolyVertsVisitor {
            type Value = NavPolyVerts;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(
                    formatter,
                    "a sequence of at most {MAX_NAV_VERTS_PER_POLY} vertex indices"
                )
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut verts = NavPolyVerts::new();
                while let Some(v) = seq.next_element::<u16>()? {
                    if !verts.push(v) {
                        return Err(serde::de::Error::invalid_length(
                            MAX_NAV_VERTS_PER_POLY + 1,
                            &self,
                        ));
                    }
                }
                Ok(verts)
            }
        }

        deserializer.deserialize_seq(NavPolyVertsVisitor)
    }
}

/// Convex walkable polygon inside a [`NavTile`] (CCW vertex winding viewed from `+Z`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavPoly {
    /// Indices into [`NavTile::verts`] (`3..=MAX_NAV_VERTS_PER_POLY`).
    pub verts: NavPolyVerts,
    /// Conservative axial AABB minimum in Z-up world coordinates.
    pub mins: Vec3,
    /// Conservative axial AABB maximum in Z-up world coordinates.
    pub maxs: Vec3,
    /// Centroid of the polygon in Z-up world coordinates.
    pub center: Vec3,
    /// Outward unit surface normal in Z-up world coordinates (`normal.z > 0.0`).
    pub normal: Vec3,
    /// Bitmask of `NAV_AREA_*` traversal flags.
    pub area_flags: u32,
    /// Conservative horizontal clearance radius (in Quake units) to the nearest obstacle boundary
    /// (`18.0` matches infantry hull radius; larger values allow wider vehicles).
    pub clearance_radius: f32,
    /// First index into [`NavTile::links`] belonging to this polygon.
    pub first_link: u32,
    /// Number of consecutive neighbour portal links in [`NavTile::links`] for this polygon.
    pub link_count: u16,
}

impl NavPoly {
    /// Dynamic inline brush model gate ID (`*N`, `1..=65535`) associated with this polygon, if any.
    #[inline]
    #[must_use]
    pub const fn dynamic_gate_id(&self) -> Option<u16> {
        nav_area_gate_id(self.area_flags)
    }
}

/// Off-mesh traversal connection (ladders, steep stairs, doorways, drops, jump pads, teleporters).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NavOffMeshLink {
    /// Start position in Z-up world coordinates.
    pub start: Vec3,
    /// End position in Z-up world coordinates.
    pub end: Vec3,
    /// Capture radius around `start` and `end` in Quake units.
    pub radius: f32,
    /// Bitmask of `NAV_AREA_*` traversal flags (e.g. [`NAV_AREA_LADDER`], [`NAV_AREA_DROP`]).
    pub area_flags: u32,
    /// Whether agents may traverse both `start -> end` and `end -> start`.
    pub bidirectional: bool,
    /// Resolved polygon at `start`, if attached to a walkable polygon.
    pub start_poly: Option<NavPolyRef>,
    /// Resolved polygon at `end`, if attached to a walkable polygon.
    pub end_poly: Option<NavPolyRef>,
}

impl NavOffMeshLink {
    /// Dynamic inline brush model gate ID (`*N`, `1..=65535`) associated with this link, if any.
    #[inline]
    #[must_use]
    pub const fn dynamic_gate_id(&self) -> Option<u16> {
        nav_area_gate_id(self.area_flags)
    }
}

/// Single spatial tile of convex walkable polygons inside an [`EgwNavMesh`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavTile {
    /// Tile grid column index (`0..grid_dims[0]`).
    pub tx: u16,
    /// Tile grid row index (`0..grid_dims[1]`).
    pub ty: u16,
    /// World-space Z-up minimum bound of this tile.
    pub mins: Vec3,
    /// World-space Z-up maximum bound of this tile.
    pub maxs: Vec3,
    /// Shared vertex pool for all polygons in this tile (Z-up world coordinates).
    pub verts: Vec<Vec3>,
    /// Convex walkable polygons contained in this tile.
    pub polys: Vec<NavPoly>,
    /// Flat CSR neighbour portal link buffer indexed by [`NavPoly::first_link`] and
    /// [`NavPoly::link_count`].
    pub links: Vec<NavLink>,
}

impl NavTile {
    /// Returns the slice of neighbour portal links for `poly_idx`, or an empty slice if out of
    /// bounds.
    #[inline]
    #[must_use]
    pub fn poly_links(&self, poly_idx: usize) -> &[NavLink] {
        let Some(poly) = self.polys.get(poly_idx) else {
            return &[];
        };
        let start = poly.first_link as usize;
        let Some(end) = start.checked_add(usize::from(poly.link_count)) else {
            return &[];
        };
        self.links.get(start..end).unwrap_or(&[])
    }
}

/// Versioned, tiled convex-polygon navigation mesh (`ENAV1`, `maps/<name>.egwnav`) in native
/// id Tech 3 right-handed Z-up `f32` Quake units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwNavMesh {
    /// Format version (must equal [`ENAV_FORMAT_VERSION`]).
    pub version: u32,
    /// World-space Z-up XY origin of tile `(0, 0)` (`[origin_x, origin_y]`).
    pub origin_xy: [f32; 2],
    /// Uniform square tile side length along X and Y in Quake units (`> 0.0`).
    pub tile_size: f32,
    /// Number of tiles along X and Y (`[cols, rows]`).
    pub grid_dims: [u16; 2],
    /// Nominal agent collision radius used when baking (Quake units, e.g. `18.0`).
    pub agent_radius: f32,
    /// Nominal standing agent height used when baking (Quake units, e.g. `72.0`).
    pub agent_height: f32,
    /// Nominal crouching agent height used when baking (Quake units, e.g. `48.0`).
    pub agent_crouch_height: f32,
    /// Maximum climbable step height used when baking (`STEPSIZE = 18.0`).
    pub max_step_height: f32,
    /// World-space Z-up minimum bound across all tiles.
    pub world_mins: Vec3,
    /// World-space Z-up maximum bound across all tiles.
    pub world_maxs: Vec3,
    /// Tiled convex walkable geometry.
    pub tiles: Vec<NavTile>,
    /// Off-mesh traversal connections (ladders, stairs, doorways, drops).
    pub offmesh_links: Vec<NavOffMeshLink>,
}
