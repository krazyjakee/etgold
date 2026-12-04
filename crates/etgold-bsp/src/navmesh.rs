//! Versioned, bounded binary tiled navigation mesh format (`ENAV1`, `maps/<name>.egwnav`).
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units (`glam::Vec3`) across all tile bounds, convex polygons, portal links,
//! off-mesh connections, and spatial queries.

use std::collections::BTreeSet;

use etgold_vfs::Vfs;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::egw::EGW_HARD_COORD_BOUND;

/// Magic header bytes for binary ETGold Tiled Navigation Mesh (`ENAV1`) files.
pub const ENAV_MAGIC: [u8; 4] = *b"ENAV";

/// Supported `ENAV` binary navigation mesh format version.
pub const ENAV_FORMAT_VERSION: u32 = 1;

/// Hard upper bound on an encoded `.egwnav` payload in bytes (32 MiB).
pub const MAX_NAV_BYTES: usize = 32 * 1024 * 1024;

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
pub const MAX_NAV_OFFMESH_LINKS: usize = 4_096;

// Surface / area traversal bitmask flags (`NAV_AREA_*`).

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
/// Bitmask of all currently defined `NAV_AREA_*` flags.
pub const NAV_AREA_KNOWN_MASK: u32 = NAV_AREA_WALKABLE
    | NAV_AREA_WATER
    | NAV_AREA_ROAD_VEHICLE
    | NAV_AREA_CROUCH
    | NAV_AREA_LADDER
    | NAV_AREA_STAIR
    | NAV_AREA_DOORWAY
    | NAV_AREA_DROP;

/// Fixed byte length of the `ENAV1` file header.
const ENAV_HEADER_BYTES: usize = 76;
/// Fixed byte length of a per-tile header inside `ENAV1`.
const TILE_HEADER_BYTES: usize = 40;
/// Fixed byte length of a single vertex (`3 * f32`).
const VERT_BYTES: usize = 12;
/// Minimum byte length of a serialized [`NavPoly`] (`vert_len = 3`).
const MIN_POLY_BYTES: usize = 69;
/// Fixed byte length of a serialized [`NavLink`].
const LINK_BYTES: usize = 29;
/// Fixed byte length of a serialized [`NavOffMeshLink`].
const OFFMESH_BYTES: usize = 41;
/// Sentinel value encoding `Option::<NavPolyRef>::None` on disk.
const SENTINEL_POLY_REF: u16 = u16::MAX;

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

/// Convex walkable polygon inside a [`NavTile`] (CCW vertex winding viewed from `+Z`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NavPoly {
    /// Indices into [`NavTile::verts`] (`3..=MAX_NAV_VERTS_PER_POLY`).
    pub verts: Vec<u16>,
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

/// Off-mesh traversal connection (ladders, steep stairs, doorways, drops).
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

impl EgwNavMesh {
    /// Canonical VFS path for `map_name`'s navigation mesh (`maps/<name>.egwnav`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let trimmed = map_name.trim().replace('\\', "/");
        let stripped = trimmed.trim_start_matches('/');
        let with_prefix = if stripped.to_ascii_lowercase().starts_with("maps/") {
            stripped.to_owned()
        } else {
            format!("maps/{stripped}")
        };
        let lower = with_prefix.to_ascii_lowercase();
        if lower.ends_with(".egwnav") {
            with_prefix
        } else if lower.ends_with(".egw") {
            format!("{with_prefix}nav")
        } else {
            format!("{with_prefix}.egwnav")
        }
    }

    /// Load and validate `maps/<map_name>.egwnav` from `vfs`: returns `None` when no navmesh
    /// exists, or `Some(Result)` when the asset exists.
    pub fn load_from_vfs(vfs: &Vfs, map_name: &str) -> Option<Result<Self, NavMeshError>> {
        let path = Self::vfs_path(map_name);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| NavMeshError::Vfs(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| Self::decode(&bytes)),
        )
    }

    /// Total number of walkable polygons across all tiles.
    #[must_use]
    pub fn total_polys(&self) -> usize {
        self.tiles.iter().map(|t| t.polys.len()).sum()
    }

    /// Total number of directed neighbour portal links across all tiles.
    #[must_use]
    pub fn total_links(&self) -> usize {
        self.tiles.iter().map(|t| t.links.len()).sum()
    }

    /// Look up a tile and polygon by [`NavPolyRef`].
    #[inline]
    #[must_use]
    pub fn get_poly(&self, poly_ref: NavPolyRef) -> Option<(&NavTile, &NavPoly)> {
        let tile = self.tiles.get(usize::from(poly_ref.tile_idx))?;
        let poly = tile.polys.get(usize::from(poly_ref.poly_idx))?;
        Some((tile, poly))
    }

    /// Return all outgoing neighbour portal links for `poly_ref` (empty if invalid).
    #[inline]
    #[must_use]
    pub fn poly_links(&self, poly_ref: NavPolyRef) -> &[NavLink] {
        self.tiles
            .get(usize::from(poly_ref.tile_idx))
            .map_or(&[], |tile| tile.poly_links(usize::from(poly_ref.poly_idx)))
    }

    /// Look up the tile covering world-space XY coordinate `(x, y)`.
    #[must_use]
    pub fn tile_at_xy(&self, x: f32, y: f32) -> Option<(usize, &NavTile)> {
        if !x.is_finite()
            || !y.is_finite()
            || !self.tile_size.is_finite()
            || self.tile_size <= 0.0
            || self.grid_dims[0] == 0
            || self.grid_dims[1] == 0
        {
            return None;
        }
        let fx = ((x - self.origin_xy[0]) / self.tile_size).floor();
        let fy = ((y - self.origin_xy[1]) / self.tile_size).floor();
        if !fx.is_finite() || !fy.is_finite() || fx < 0.0 || fy < 0.0 {
            return None;
        }
        let cols = usize::from(self.grid_dims[0]);
        let rows = usize::from(self.grid_dims[1]);
        let tx = fx as usize;
        let ty = fy as usize;
        if tx >= cols || ty >= rows {
            return None;
        }
        let tx_u16 = tx as u16;
        let ty_u16 = ty as u16;

        // O(1) fast path when tiles are stored densely in row-major `(ty, tx)` order.
        if let Some(direct_idx) = ty.checked_mul(cols).and_then(|r| r.checked_add(tx))
            && let Some(tile) = self.tiles.get(direct_idx)
            && tile.tx == tx_u16
            && tile.ty == ty_u16
        {
            return Some((direct_idx, tile));
        }

        self.tiles
            .iter()
            .enumerate()
            .find(|(_, tile)| tile.tx == tx_u16 && tile.ty == ty_u16)
    }

    /// Find the nearest walkable polygon within Euclidean distance `max_dist` of `pos`.
    ///
    /// Returns `Some((poly_ref, closest_point_on_poly, distance))`.
    #[must_use]
    pub fn find_nearest_poly(&self, pos: Vec3, max_dist: f32) -> Option<(NavPolyRef, Vec3, f32)> {
        self.find_nearest_poly_filtered(pos, max_dist, 0, 0.0)
    }

    /// Find the nearest polygon within Euclidean distance `max_dist` of `pos` matching
    /// `required_area_mask` (all set bits must be present on `poly.area_flags`) and
    /// `poly.clearance_radius >= min_clearance`.
    ///
    /// Returns `Some((poly_ref, closest_point_on_poly, distance))`.
    #[must_use]
    pub fn find_nearest_poly_filtered(
        &self,
        pos: Vec3,
        max_dist: f32,
        required_area_mask: u32,
        min_clearance: f32,
    ) -> Option<(NavPolyRef, Vec3, f32)> {
        if !pos.is_finite() || !max_dist.is_finite() || max_dist < 0.0 || !min_clearance.is_finite()
        {
            return None;
        }

        let mut best_dist_sq = max_dist * max_dist;
        let mut best: Option<(NavPolyRef, Vec3, f32)> = None;

        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            if tile.polys.is_empty() {
                continue;
            }
            if aabb_distance_squared(pos, tile.mins, tile.maxs) > best_dist_sq {
                continue;
            }
            let Ok(tile_u16) = u16::try_from(tile_idx) else {
                break;
            };
            for (poly_idx, poly) in tile.polys.iter().enumerate() {
                if (poly.area_flags & required_area_mask) != required_area_mask {
                    continue;
                }
                if poly.clearance_radius < min_clearance {
                    continue;
                }
                if aabb_distance_squared(pos, poly.mins, poly.maxs) > best_dist_sq {
                    continue;
                }
                let closest = closest_point_on_poly(tile, poly, pos);
                let dist_sq = pos.distance_squared(closest);
                if dist_sq <= best_dist_sq
                    && (best.is_none() || dist_sq < best_dist_sq)
                    && let Ok(poly_u16) = u16::try_from(poly_idx)
                {
                    best_dist_sq = dist_sq;
                    best = Some((NavPolyRef::new(tile_u16, poly_u16), closest, dist_sq.sqrt()));
                }
            }
        }

        best
    }

    /// Validate all structural, numeric, cap, index, and link invariants on this navmesh.
    pub fn validate(&self) -> Result<(), NavMeshError> {
        if self.version != ENAV_FORMAT_VERSION {
            return Err(NavMeshError::UnsupportedVersion {
                found: self.version,
                expected: ENAV_FORMAT_VERSION,
            });
        }
        if !is_valid_coord(self.origin_xy[0]) || !is_valid_coord(self.origin_xy[1]) {
            return Err(NavMeshError::OutOfBounds(format!(
                "origin_xy {:?} exceeds hard coordinate bound ±{EGW_HARD_COORD_BOUND}",
                self.origin_xy
            )));
        }
        if !self.tile_size.is_finite()
            || self.tile_size <= 0.0
            || self.tile_size > EGW_HARD_COORD_BOUND * 2.0
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "tile_size {} must be finite and positive",
                self.tile_size
            )));
        }
        if !self.agent_radius.is_finite()
            || self.agent_radius <= 0.0
            || self.agent_radius > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_radius {} must be finite and positive",
                self.agent_radius
            )));
        }
        if !self.agent_height.is_finite()
            || self.agent_height <= 0.0
            || self.agent_height > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_height {} must be finite and positive",
                self.agent_height
            )));
        }
        if !self.agent_crouch_height.is_finite()
            || self.agent_crouch_height <= 0.0
            || self.agent_crouch_height > self.agent_height
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "agent_crouch_height {} must be in (0, agent_height={}]",
                self.agent_crouch_height, self.agent_height
            )));
        }
        if !self.max_step_height.is_finite()
            || self.max_step_height < 0.0
            || self.max_step_height > EGW_HARD_COORD_BOUND
        {
            return Err(NavMeshError::OutOfBounds(format!(
                "max_step_height {} must be finite and non-negative",
                self.max_step_height
            )));
        }
        validate_bounds3("world", self.world_mins, self.world_maxs)?;

        if self.tiles.len() > MAX_NAV_TILES {
            return Err(NavMeshError::LimitExceeded(format!(
                "tile count {} exceeds MAX_NAV_TILES ({MAX_NAV_TILES})",
                self.tiles.len()
            )));
        }
        if self.offmesh_links.len() > MAX_NAV_OFFMESH_LINKS {
            return Err(NavMeshError::LimitExceeded(format!(
                "offmesh_links count {} exceeds MAX_NAV_OFFMESH_LINKS ({MAX_NAV_OFFMESH_LINKS})",
                self.offmesh_links.len()
            )));
        }

        let mut seen_tiles = BTreeSet::new();
        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            if tile.tx >= self.grid_dims[0] || tile.ty >= self.grid_dims[1] {
                return Err(NavMeshError::OutOfBounds(format!(
                    "tiles[{tile_idx}] coords ({}, {}) exceed grid_dims {:?}",
                    tile.tx, tile.ty, self.grid_dims
                )));
            }
            if !seen_tiles.insert((tile.tx, tile.ty)) {
                return Err(NavMeshError::InvalidGeometry(format!(
                    "duplicate tile grid coordinate ({}, {})",
                    tile.tx, tile.ty
                )));
            }
            validate_bounds3("tile", tile.mins, tile.maxs)?;
            if tile.verts.len() > MAX_NAV_VERTS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].verts count {} exceeds MAX_NAV_VERTS_PER_TILE \
                     ({MAX_NAV_VERTS_PER_TILE})",
                    tile.verts.len()
                )));
            }
            if tile.polys.len() > MAX_NAV_POLYS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].polys count {} exceeds MAX_NAV_POLYS_PER_TILE \
                     ({MAX_NAV_POLYS_PER_TILE})",
                    tile.polys.len()
                )));
            }
            if tile.links.len() > MAX_NAV_LINKS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tiles[{tile_idx}].links count {} exceeds MAX_NAV_LINKS_PER_TILE \
                     ({MAX_NAV_LINKS_PER_TILE})",
                    tile.links.len()
                )));
            }
            for (v_idx, &v) in tile.verts.iter().enumerate() {
                if !is_valid_vec3(v) {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].verts[{v_idx}] {v:?} is invalid"
                    )));
                }
            }
            for (poly_idx, poly) in tile.polys.iter().enumerate() {
                if !(3..=MAX_NAV_VERTS_PER_POLY).contains(&poly.verts.len()) {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}] vertex count {} must be in \
                         3..={MAX_NAV_VERTS_PER_POLY}",
                        poly.verts.len()
                    )));
                }
                for &v_idx in &poly.verts {
                    if usize::from(v_idx) >= tile.verts.len() {
                        return Err(NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}] vertex index {v_idx} >= {}",
                            tile.verts.len()
                        )));
                    }
                }
                validate_bounds3("poly", poly.mins, poly.maxs)?;
                if !is_valid_vec3(poly.center) {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].center {:?} is invalid",
                        poly.center
                    )));
                }
                if !poly.normal.is_finite()
                    || poly.normal.length_squared() <= 0.25
                    || poly.normal.z <= 0.0
                {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].normal {:?} must be a finite upward \
                         normal",
                        poly.normal
                    )));
                }
                if !poly.clearance_radius.is_finite()
                    || poly.clearance_radius < 0.0
                    || poly.clearance_radius > EGW_HARD_COORD_BOUND
                {
                    return Err(NavMeshError::OutOfBounds(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}].clearance_radius {} is invalid",
                        poly.clearance_radius
                    )));
                }
                let start = poly.first_link as usize;
                let end = start
                    .checked_add(usize::from(poly.link_count))
                    .ok_or_else(|| {
                        NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}] link range overflow"
                        ))
                    })?;
                if end > tile.links.len() {
                    return Err(NavMeshError::InvalidIndex(format!(
                        "tiles[{tile_idx}].polys[{poly_idx}] links {start}..{end} exceed {}",
                        tile.links.len()
                    )));
                }
                for (l_off, link) in tile.links[start..end].iter().enumerate() {
                    if usize::from(link.edge) >= poly.verts.len() {
                        return Err(NavMeshError::InvalidIndex(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}].links[{l_off}].edge {} >= {}",
                            link.edge,
                            poly.verts.len()
                        )));
                    }
                    self.validate_poly_ref(link.target, "portal link target")?;
                    if !is_valid_vec3(link.portal_left) || !is_valid_vec3(link.portal_right) {
                        return Err(NavMeshError::OutOfBounds(format!(
                            "tiles[{tile_idx}].polys[{poly_idx}].links[{l_off}] portal endpoints \
                             are invalid"
                        )));
                    }
                }
            }
        }

        for (i, link) in self.offmesh_links.iter().enumerate() {
            if !is_valid_vec3(link.start) || !is_valid_vec3(link.end) {
                return Err(NavMeshError::OutOfBounds(format!(
                    "offmesh_links[{i}] endpoints are invalid"
                )));
            }
            if !link.radius.is_finite() || link.radius <= 0.0 || link.radius > EGW_HARD_COORD_BOUND
            {
                return Err(NavMeshError::OutOfBounds(format!(
                    "offmesh_links[{i}].radius {} must be finite and positive",
                    link.radius
                )));
            }
            if let Some(r) = link.start_poly {
                self.validate_poly_ref(r, "offmesh start_poly")?;
            }
            if let Some(r) = link.end_poly {
                self.validate_poly_ref(r, "offmesh end_poly")?;
            }
        }

        Ok(())
    }

    fn validate_poly_ref(&self, r: NavPolyRef, context: &str) -> Result<(), NavMeshError> {
        let Some(tile) = self.tiles.get(usize::from(r.tile_idx)) else {
            return Err(NavMeshError::InvalidIndex(format!(
                "{context} tile_idx {} >= {}",
                r.tile_idx,
                self.tiles.len()
            )));
        };
        if usize::from(r.poly_idx) >= tile.polys.len() {
            return Err(NavMeshError::InvalidIndex(format!(
                "{context} poly_idx {} >= {} in tile {}",
                r.poly_idx,
                tile.polys.len(),
                r.tile_idx
            )));
        }
        Ok(())
    }

    /// Deterministically encode this validated navmesh into little-endian `ENAV1` binary bytes.
    pub fn encode(&self) -> Result<Vec<u8>, NavMeshError> {
        self.validate()?;

        let mut total_bytes = ENAV_HEADER_BYTES;
        for tile in &self.tiles {
            let mut tile_bytes = TILE_HEADER_BYTES;
            tile_bytes = tile_bytes.saturating_add(tile.verts.len().saturating_mul(VERT_BYTES));
            for poly in &tile.polys {
                let poly_bytes = 1 + poly.verts.len() * 2 + 48 + 4 + 4 + 4 + 2;
                tile_bytes = tile_bytes.saturating_add(poly_bytes);
            }
            tile_bytes = tile_bytes.saturating_add(tile.links.len().saturating_mul(LINK_BYTES));
            total_bytes = total_bytes.saturating_add(tile_bytes);
        }
        let offmesh_bytes = self.offmesh_links.len().saturating_mul(OFFMESH_BYTES);
        total_bytes = total_bytes.saturating_add(offmesh_bytes);
        if total_bytes > MAX_NAV_BYTES {
            return Err(NavMeshError::TooLarge {
                actual: total_bytes,
                max: MAX_NAV_BYTES,
            });
        }

        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&ENAV_MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&self.origin_xy[0].to_le_bytes());
        out.extend_from_slice(&self.origin_xy[1].to_le_bytes());
        out.extend_from_slice(&self.tile_size.to_le_bytes());
        out.extend_from_slice(&self.grid_dims[0].to_le_bytes());
        out.extend_from_slice(&self.grid_dims[1].to_le_bytes());
        out.extend_from_slice(&self.agent_radius.to_le_bytes());
        out.extend_from_slice(&self.agent_height.to_le_bytes());
        out.extend_from_slice(&self.agent_crouch_height.to_le_bytes());
        out.extend_from_slice(&self.max_step_height.to_le_bytes());
        push_vec3(&mut out, self.world_mins);
        push_vec3(&mut out, self.world_maxs);
        out.extend_from_slice(&(self.tiles.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.offmesh_links.len() as u32).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());

        for tile in &self.tiles {
            out.extend_from_slice(&tile.tx.to_le_bytes());
            out.extend_from_slice(&tile.ty.to_le_bytes());
            push_vec3(&mut out, tile.mins);
            push_vec3(&mut out, tile.maxs);
            out.extend_from_slice(&(tile.verts.len() as u32).to_le_bytes());
            out.extend_from_slice(&(tile.polys.len() as u32).to_le_bytes());
            out.extend_from_slice(&(tile.links.len() as u32).to_le_bytes());

            for &v in &tile.verts {
                push_vec3(&mut out, v);
            }
            for poly in &tile.polys {
                out.push(poly.verts.len() as u8);
                for &v_idx in &poly.verts {
                    out.extend_from_slice(&v_idx.to_le_bytes());
                }
                push_vec3(&mut out, poly.mins);
                push_vec3(&mut out, poly.maxs);
                push_vec3(&mut out, poly.center);
                push_vec3(&mut out, poly.normal);
                out.extend_from_slice(&poly.area_flags.to_le_bytes());
                out.extend_from_slice(&poly.clearance_radius.to_le_bytes());
                out.extend_from_slice(&poly.first_link.to_le_bytes());
                out.extend_from_slice(&poly.link_count.to_le_bytes());
            }
            for link in &tile.links {
                out.extend_from_slice(&link.target.tile_idx.to_le_bytes());
                out.extend_from_slice(&link.target.poly_idx.to_le_bytes());
                out.push(link.edge);
                push_vec3(&mut out, link.portal_left);
                push_vec3(&mut out, link.portal_right);
            }
        }

        for link in &self.offmesh_links {
            push_vec3(&mut out, link.start);
            push_vec3(&mut out, link.end);
            out.extend_from_slice(&link.radius.to_le_bytes());
            out.extend_from_slice(&link.area_flags.to_le_bytes());
            out.push(u8::from(link.bidirectional));
            push_opt_poly_ref(&mut out, link.start_poly);
            push_opt_poly_ref(&mut out, link.end_poly);
        }

        Ok(out)
    }

    /// Strictly decode and validate a binary `ENAV1` payload with bounded memory and zero panics
    /// on untrusted or fuzzed inputs.
    pub fn decode(bytes: &[u8]) -> Result<Self, NavMeshError> {
        if bytes.len() > MAX_NAV_BYTES {
            return Err(NavMeshError::TooLarge {
                actual: bytes.len(),
                max: MAX_NAV_BYTES,
            });
        }
        if bytes.len() < ENAV_HEADER_BYTES {
            return Err(NavMeshError::Truncated {
                context: "header",
                expected: ENAV_HEADER_BYTES,
                actual: bytes.len(),
            });
        }

        let mut reader = ByteReader::new(bytes);
        let magic = reader.read_bytes::<4>("magic")?;
        if magic != ENAV_MAGIC {
            return Err(NavMeshError::InvalidMagic(magic));
        }
        let version = reader.read_u32("version")?;
        if version != ENAV_FORMAT_VERSION {
            return Err(NavMeshError::UnsupportedVersion {
                found: version,
                expected: ENAV_FORMAT_VERSION,
            });
        }
        let origin_xy = [reader.read_f32("origin_x")?, reader.read_f32("origin_y")?];
        let tile_size = reader.read_f32("tile_size")?;
        let grid_dims = [reader.read_u16("grid_cols")?, reader.read_u16("grid_rows")?];
        let agent_radius = reader.read_f32("agent_radius")?;
        let agent_height = reader.read_f32("agent_height")?;
        let agent_crouch_height = reader.read_f32("agent_crouch_height")?;
        let max_step_height = reader.read_f32("max_step_height")?;
        let world_mins = reader.read_vec3("world_mins")?;
        let world_maxs = reader.read_vec3("world_maxs")?;
        let tile_count = reader.read_u32("tile_count")? as usize;
        let offmesh_count = reader.read_u32("offmesh_count")? as usize;
        let reserved_flags = reader.read_u32("reserved_flags")?;
        if reserved_flags != 0 {
            return Err(NavMeshError::InvalidGeometry(format!(
                "non-zero reserved header flags 0x{reserved_flags:08x}"
            )));
        }

        if tile_count > MAX_NAV_TILES {
            return Err(NavMeshError::LimitExceeded(format!(
                "tile count {tile_count} exceeds MAX_NAV_TILES ({MAX_NAV_TILES})"
            )));
        }
        if offmesh_count > MAX_NAV_OFFMESH_LINKS {
            return Err(NavMeshError::LimitExceeded(format!(
                "offmesh_links count {offmesh_count} exceeds MAX_NAV_OFFMESH_LINKS \
                 ({MAX_NAV_OFFMESH_LINKS})"
            )));
        }
        let min_tiles_bytes = tile_count.checked_mul(TILE_HEADER_BYTES).ok_or_else(|| {
            NavMeshError::LimitExceeded("tile header byte length overflow".to_owned())
        })?;
        let min_offmesh_bytes = offmesh_count.checked_mul(OFFMESH_BYTES).ok_or_else(|| {
            NavMeshError::LimitExceeded("offmesh byte length overflow".to_owned())
        })?;
        let min_needed = min_tiles_bytes
            .checked_add(min_offmesh_bytes)
            .ok_or_else(|| {
                NavMeshError::LimitExceeded("section byte length overflow".to_owned())
            })?;
        if reader.remaining() < min_needed {
            return Err(NavMeshError::Truncated {
                context: "tiles/offmesh sections",
                expected: min_needed,
                actual: reader.remaining(),
            });
        }

        let mut tiles = Vec::with_capacity(tile_count);
        for _ in 0..tile_count {
            let tx = reader.read_u16("tile.tx")?;
            let ty = reader.read_u16("tile.ty")?;
            let mins = reader.read_vec3("tile.mins")?;
            let maxs = reader.read_vec3("tile.maxs")?;
            let vert_count = reader.read_u32("tile.vert_count")? as usize;
            let poly_count = reader.read_u32("tile.poly_count")? as usize;
            let link_count = reader.read_u32("tile.link_count")? as usize;

            if vert_count > MAX_NAV_VERTS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tile vert count {vert_count} exceeds MAX_NAV_VERTS_PER_TILE \
                     ({MAX_NAV_VERTS_PER_TILE})"
                )));
            }
            if poly_count > MAX_NAV_POLYS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tile poly count {poly_count} exceeds MAX_NAV_POLYS_PER_TILE \
                     ({MAX_NAV_POLYS_PER_TILE})"
                )));
            }
            if link_count > MAX_NAV_LINKS_PER_TILE {
                return Err(NavMeshError::LimitExceeded(format!(
                    "tile link count {link_count} exceeds MAX_NAV_LINKS_PER_TILE \
                     ({MAX_NAV_LINKS_PER_TILE})"
                )));
            }

            let min_tile_payload = vert_count
                .checked_mul(VERT_BYTES)
                .and_then(|v| poly_count.checked_mul(MIN_POLY_BYTES)?.checked_add(v))
                .and_then(|v| link_count.checked_mul(LINK_BYTES)?.checked_add(v))
                .ok_or_else(|| {
                    NavMeshError::LimitExceeded("tile payload byte length overflow".to_owned())
                })?;
            if reader.remaining() < min_tile_payload {
                return Err(NavMeshError::Truncated {
                    context: "tile payload",
                    expected: min_tile_payload,
                    actual: reader.remaining(),
                });
            }

            let mut verts = Vec::with_capacity(vert_count);
            for _ in 0..vert_count {
                verts.push(reader.read_vec3("tile.vert")?);
            }

            let mut polys = Vec::with_capacity(poly_count);
            for _ in 0..poly_count {
                let vert_len = usize::from(reader.read_u8("poly.vert_len")?);
                if !(3..=MAX_NAV_VERTS_PER_POLY).contains(&vert_len) {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "poly vertex count {vert_len} must be in 3..={MAX_NAV_VERTS_PER_POLY}"
                    )));
                }
                let mut poly_verts = Vec::with_capacity(vert_len);
                for _ in 0..vert_len {
                    poly_verts.push(reader.read_u16("poly.vert_idx")?);
                }
                let p_mins = reader.read_vec3("poly.mins")?;
                let p_maxs = reader.read_vec3("poly.maxs")?;
                let center = reader.read_vec3("poly.center")?;
                let normal = reader.read_vec3("poly.normal")?;
                let area_flags = reader.read_u32("poly.area_flags")?;
                let clearance_radius = reader.read_f32("poly.clearance_radius")?;
                let first_link = reader.read_u32("poly.first_link")?;
                let poly_link_count = reader.read_u16("poly.link_count")?;
                polys.push(NavPoly {
                    verts: poly_verts,
                    mins: p_mins,
                    maxs: p_maxs,
                    center,
                    normal,
                    area_flags,
                    clearance_radius,
                    first_link,
                    link_count: poly_link_count,
                });
            }

            let mut links = Vec::with_capacity(link_count);
            for _ in 0..link_count {
                let target_tile = reader.read_u16("link.target_tile")?;
                let target_poly = reader.read_u16("link.target_poly")?;
                let edge = reader.read_u8("link.edge")?;
                let portal_left = reader.read_vec3("link.portal_left")?;
                let portal_right = reader.read_vec3("link.portal_right")?;
                links.push(NavLink {
                    target: NavPolyRef::new(target_tile, target_poly),
                    edge,
                    portal_left,
                    portal_right,
                });
            }

            tiles.push(NavTile {
                tx,
                ty,
                mins,
                maxs,
                verts,
                polys,
                links,
            });
        }

        if reader.remaining() < min_offmesh_bytes {
            return Err(NavMeshError::Truncated {
                context: "offmesh_links",
                expected: min_offmesh_bytes,
                actual: reader.remaining(),
            });
        }
        let mut offmesh_links = Vec::with_capacity(offmesh_count);
        for _ in 0..offmesh_count {
            let start = reader.read_vec3("offmesh.start")?;
            let end = reader.read_vec3("offmesh.end")?;
            let radius = reader.read_f32("offmesh.radius")?;
            let area_flags = reader.read_u32("offmesh.area_flags")?;
            let bidir_byte = reader.read_u8("offmesh.bidirectional")?;
            let bidirectional = match bidir_byte {
                0 => false,
                1 => true,
                other => {
                    return Err(NavMeshError::InvalidGeometry(format!(
                        "invalid offmesh bidirectional flag {other} (expected 0 or 1)"
                    )));
                }
            };
            let start_poly = reader.read_opt_poly_ref("offmesh.start_poly")?;
            let end_poly = reader.read_opt_poly_ref("offmesh.end_poly")?;
            offmesh_links.push(NavOffMeshLink {
                start,
                end,
                radius,
                area_flags,
                bidirectional,
                start_poly,
                end_poly,
            });
        }

        if reader.remaining() != 0 {
            return Err(NavMeshError::TrailingBytes(reader.remaining()));
        }

        let mesh = Self {
            version,
            origin_xy,
            tile_size,
            grid_dims,
            agent_radius,
            agent_height,
            agent_crouch_height,
            max_step_height,
            world_mins,
            world_maxs,
            tiles,
            offmesh_links,
        };
        mesh.validate()?;
        Ok(mesh)
    }
}

/// Returns `true` if `(x, y)` lies inside the XY projection of convex CCW polygon `poly`.
#[must_use]
pub fn point_in_poly_xy(tile: &NavTile, poly: &NavPoly, x: f32, y: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || poly.verts.len() < 3 {
        return false;
    }
    let count = poly.verts.len();
    for i in 0..count {
        let Some(&a) = tile.verts.get(usize::from(poly.verts[i])) else {
            return false;
        };
        let Some(&b) = tile.verts.get(usize::from(poly.verts[(i + 1) % count])) else {
            return false;
        };
        let cross = (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
        if cross < -1e-4 {
            return false;
        }
    }
    true
}

/// Closest point in 3D on convex polygon `poly` to query point `pos`.
#[must_use]
pub fn closest_point_on_poly(tile: &NavTile, poly: &NavPoly, pos: Vec3) -> Vec3 {
    let count = poly.verts.len();
    if count < 3 {
        return poly.center;
    }
    let Some(&v0) = tile.verts.get(usize::from(poly.verts[0])) else {
        return poly.center;
    };
    let normal = poly.normal.normalize_or_zero();
    if normal != Vec3::ZERO {
        let proj = pos - normal * (pos - v0).dot(normal);
        let mut inside = true;
        for i in 0..count {
            let Some(&a) = tile.verts.get(usize::from(poly.verts[i])) else {
                inside = false;
                break;
            };
            let Some(&b) = tile.verts.get(usize::from(poly.verts[(i + 1) % count])) else {
                inside = false;
                break;
            };
            let inward = normal.cross(b - a);
            if (proj - a).dot(inward) < -1e-4 {
                inside = false;
                break;
            }
        }
        if inside {
            return proj;
        }
    }

    let mut best_pt = v0;
    let mut best_dist_sq = f32::INFINITY;
    for i in 0..count {
        let Some(&a) = tile.verts.get(usize::from(poly.verts[i])) else {
            continue;
        };
        let Some(&b) = tile.verts.get(usize::from(poly.verts[(i + 1) % count])) else {
            continue;
        };
        let ab = b - a;
        let len_sq = ab.length_squared();
        let t = if len_sq > 1e-12 {
            ((pos - a).dot(ab) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cand = a + ab * t;
        let dist_sq = pos.distance_squared(cand);
        if dist_sq < best_dist_sq {
            best_dist_sq = dist_sq;
            best_pt = cand;
        }
    }
    best_pt
}

#[inline]
fn aabb_distance_squared(point: Vec3, mins: Vec3, maxs: Vec3) -> f32 {
    let clamped = point.clamp(mins, maxs);
    point.distance_squared(clamped)
}

#[inline]
fn is_valid_coord(v: f32) -> bool {
    v.is_finite() && (-EGW_HARD_COORD_BOUND..=EGW_HARD_COORD_BOUND).contains(&v)
}

#[inline]
fn is_valid_vec3(v: Vec3) -> bool {
    is_valid_coord(v.x) && is_valid_coord(v.y) && is_valid_coord(v.z)
}

fn validate_bounds3(label: &str, mins: Vec3, maxs: Vec3) -> Result<(), NavMeshError> {
    if !is_valid_vec3(mins) || !is_valid_vec3(maxs) {
        return Err(NavMeshError::OutOfBounds(format!(
            "{label} bounds [{mins:?}, {maxs:?}] exceed hard coordinate bound \
             ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    if mins.x > maxs.x || mins.y > maxs.y || mins.z > maxs.z {
        return Err(NavMeshError::OutOfBounds(format!(
            "{label} bounds are inverted: mins={mins:?} > maxs={maxs:?}"
        )));
    }
    Ok(())
}

#[inline]
fn push_vec3(buf: &mut Vec<u8>, v: Vec3) {
    buf.extend_from_slice(&v.x.to_le_bytes());
    buf.extend_from_slice(&v.y.to_le_bytes());
    buf.extend_from_slice(&v.z.to_le_bytes());
}

#[inline]
fn push_opt_poly_ref(buf: &mut Vec<u8>, r: Option<NavPolyRef>) {
    match r {
        Some(p) => {
            buf.extend_from_slice(&p.tile_idx.to_le_bytes());
            buf.extend_from_slice(&p.poly_idx.to_le_bytes());
        }
        None => {
            buf.extend_from_slice(&SENTINEL_POLY_REF.to_le_bytes());
            buf.extend_from_slice(&SENTINEL_POLY_REF.to_le_bytes());
        }
    }
}

struct ByteReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> ByteReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    fn read_bytes<const N: usize>(
        &mut self,
        context: &'static str,
    ) -> Result<[u8; N], NavMeshError> {
        let end = self.offset.checked_add(N).ok_or(NavMeshError::Truncated {
            context,
            expected: N,
            actual: self.remaining(),
        })?;
        let slice = self
            .data
            .get(self.offset..end)
            .ok_or(NavMeshError::Truncated {
                context,
                expected: N,
                actual: self.remaining(),
            })?;
        self.offset = end;
        let mut out = [0_u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self, context: &'static str) -> Result<u8, NavMeshError> {
        Ok(self.read_bytes::<1>(context)?[0])
    }

    fn read_u16(&mut self, context: &'static str) -> Result<u16, NavMeshError> {
        Ok(u16::from_le_bytes(self.read_bytes::<2>(context)?))
    }

    fn read_u32(&mut self, context: &'static str) -> Result<u32, NavMeshError> {
        Ok(u32::from_le_bytes(self.read_bytes::<4>(context)?))
    }

    fn read_f32(&mut self, context: &'static str) -> Result<f32, NavMeshError> {
        Ok(f32::from_le_bytes(self.read_bytes::<4>(context)?))
    }

    fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, NavMeshError> {
        let x = self.read_f32(context)?;
        let y = self.read_f32(context)?;
        let z = self.read_f32(context)?;
        Ok(Vec3::new(x, y, z))
    }

    fn read_opt_poly_ref(
        &mut self,
        context: &'static str,
    ) -> Result<Option<NavPolyRef>, NavMeshError> {
        let tile_idx = self.read_u16(context)?;
        let poly_idx = self.read_u16(context)?;
        if tile_idx == SENTINEL_POLY_REF && poly_idx == SENTINEL_POLY_REF {
            Ok(None)
        } else if tile_idx == SENTINEL_POLY_REF || poly_idx == SENTINEL_POLY_REF {
            Err(NavMeshError::InvalidIndex(format!(
                "{context} has partial sentinel ({tile_idx}, {poly_idx})"
            )))
        } else {
            Ok(Some(NavPolyRef::new(tile_idx, poly_idx)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_two_tile_navmesh() -> EgwNavMesh {
        // Tile (0, 0): [0..256, 0..256, z=0], 1 quad poly linked East to tile (1, 0).
        let t0 = NavTile {
            tx: 0,
            ty: 0,
            mins: Vec3::new(0.0, 0.0, 0.0),
            maxs: Vec3::new(256.0, 256.0, 0.0),
            verts: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(256.0, 0.0, 0.0),
                Vec3::new(256.0, 256.0, 0.0),
                Vec3::new(0.0, 256.0, 0.0),
            ],
            polys: vec![NavPoly {
                verts: vec![0, 1, 2, 3],
                mins: Vec3::new(0.0, 0.0, 0.0),
                maxs: Vec3::new(256.0, 256.0, 0.0),
                center: Vec3::new(128.0, 128.0, 0.0),
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE | NAV_AREA_ROAD_VEHICLE,
                clearance_radius: 128.0,
                first_link: 0,
                link_count: 1,
            }],
            links: vec![NavLink {
                target: NavPolyRef::new(1, 0),
                edge: 1,
                portal_left: Vec3::new(256.0, 256.0, 0.0),
                portal_right: Vec3::new(256.0, 0.0, 0.0),
            }],
        };

        // Tile (1, 0): [256..512, 0..256, z=0..32] gently sloped ramp linked West to tile (0, 0).
        let t1 = NavTile {
            tx: 1,
            ty: 0,
            mins: Vec3::new(256.0, 0.0, 0.0),
            maxs: Vec3::new(512.0, 256.0, 32.0),
            verts: vec![
                Vec3::new(256.0, 0.0, 0.0),
                Vec3::new(512.0, 0.0, 32.0),
                Vec3::new(512.0, 256.0, 32.0),
                Vec3::new(256.0, 256.0, 0.0),
            ],
            polys: vec![NavPoly {
                verts: vec![0, 1, 2, 3],
                mins: Vec3::new(256.0, 0.0, 0.0),
                maxs: Vec3::new(512.0, 256.0, 32.0),
                center: Vec3::new(384.0, 128.0, 16.0),
                normal: Vec3::new(-32.0, 0.0, 256.0).normalize(),
                area_flags: NAV_AREA_WALKABLE | NAV_AREA_CROUCH,
                clearance_radius: 24.0,
                first_link: 0,
                link_count: 1,
            }],
            links: vec![NavLink {
                target: NavPolyRef::new(0, 0),
                edge: 3,
                portal_left: Vec3::new(256.0, 0.0, 0.0),
                portal_right: Vec3::new(256.0, 256.0, 0.0),
            }],
        };

        EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [0.0, 0.0],
            tile_size: 256.0,
            grid_dims: [2, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::new(0.0, 0.0, 0.0),
            world_maxs: Vec3::new(512.0, 256.0, 32.0),
            tiles: vec![t0, t1],
            offmesh_links: vec![NavOffMeshLink {
                start: Vec3::new(64.0, 64.0, 0.0),
                end: Vec3::new(64.0, 64.0, 128.0),
                radius: 18.0,
                area_flags: NAV_AREA_LADDER,
                bidirectional: true,
                start_poly: Some(NavPolyRef::new(0, 0)),
                end_poly: None,
            }],
        }
    }

    #[test]
    fn encode_decode_roundtrip_and_queries() {
        let mesh = sample_two_tile_navmesh();
        let bytes = mesh.encode().expect("encode valid ENAV1");
        let decoded = EgwNavMesh::decode(&bytes).expect("decode valid ENAV1");
        assert_eq!(decoded, mesh);

        // Encoding twice produces byte-identical output.
        let bytes2 = decoded.encode().expect("re-encode");
        assert_eq!(bytes, bytes2);

        // Spatial tile lookup.
        let (idx0, t0) = decoded.tile_at_xy(64.0, 128.0).expect("tile 0");
        assert_eq!((idx0, t0.tx, t0.ty), (0, 0, 0));
        let (idx1, t1) = decoded.tile_at_xy(300.0, 200.0).expect("tile 1");
        assert_eq!((idx1, t1.tx, t1.ty), (1, 1, 0));
        assert!(decoded.tile_at_xy(-1.0, 10.0).is_none());
        assert!(decoded.tile_at_xy(600.0, 10.0).is_none());
        assert!(decoded.tile_at_xy(f32::NAN, 10.0).is_none());

        // Cross-tile links.
        let links0 = decoded.poly_links(NavPolyRef::new(0, 0));
        assert_eq!(links0.len(), 1);
        assert_eq!(links0[0].target, NavPolyRef::new(1, 0));
        let links1 = decoded.poly_links(NavPolyRef::new(1, 0));
        assert_eq!(links1.len(), 1);
        assert_eq!(links1[0].target, NavPolyRef::new(0, 0));

        // Nearest polygon queries (unfiltered & clearance/area filtered).
        let (p_ref, closest, dist) = decoded
            .find_nearest_poly(Vec3::new(128.0, 128.0, 10.0), 64.0)
            .expect("nearest poly on tile 0");
        assert_eq!(p_ref, NavPolyRef::new(0, 0));
        assert!((closest - Vec3::new(128.0, 128.0, 0.0)).length() < 1e-4);
        assert!((dist - 10.0).abs() < 1e-4);

        // Sloped polygon on tile 1 (midpoint z = 16.0).
        let (p_ref1, closest1, _) = decoded
            .find_nearest_poly(Vec3::new(384.0, 128.0, 26.0), 64.0)
            .expect("nearest poly on tile 1");
        assert_eq!(p_ref1, NavPolyRef::new(1, 0));
        assert!((closest1.z - 16.0).abs() < 1.5);

        // Vehicle clearance filter rejects narrow tile 1 (clearance 24) and finds tile 0 (128).
        let (veh_ref, _, _) = decoded
            .find_nearest_poly_filtered(
                Vec3::new(300.0, 128.0, 0.0),
                200.0,
                NAV_AREA_ROAD_VEHICLE,
                96.0,
            )
            .expect("vehicle poly");
        assert_eq!(veh_ref, NavPolyRef::new(0, 0));

        // Out-of-range and NaN queries return None without panicking.
        assert!(
            decoded
                .find_nearest_poly(Vec3::new(5000.0, 5000.0, 0.0), 64.0)
                .is_none()
        );
        assert!(decoded.find_nearest_poly(Vec3::NAN, 64.0).is_none());

        // VFS path canonicalization.
        let p0 = EgwNavMesh::vfs_path("iron_valley");
        assert_eq!(p0, "maps/iron_valley.egwnav");
        let p1 = EgwNavMesh::vfs_path("maps/iron_valley.egw");
        assert_eq!(p1, "maps/iron_valley.egwnav");
        let p2 = EgwNavMesh::vfs_path("maps/iron_valley.egwnav");
        assert_eq!(p2, "maps/iron_valley.egwnav");
    }

    #[test]
    fn rejects_malformed_truncated_oversized_nan_and_oob_inputs_without_panicking() {
        let valid = sample_two_tile_navmesh().encode().expect("encode");

        // Every prefix truncation must error cleanly without panicking.
        for cut in [0, 3, 4, 20, 75, 76, 100, valid.len() - 1] {
            let err = EgwNavMesh::decode(&valid[..cut]).expect_err("truncated payload must fail");
            assert!(
                matches!(err, NavMeshError::Truncated { .. }),
                "cut {cut}: unexpected error {err:?}"
            );
        }

        // Trailing garbage bytes rejected.
        let mut with_tail = valid.clone();
        with_tail.push(0xAA);
        let err = EgwNavMesh::decode(&with_tail).expect_err("trailing byte must fail");
        assert!(matches!(err, NavMeshError::TrailingBytes(1)));

        // Bad magic.
        let mut bad_magic = valid.clone();
        bad_magic[0..4].copy_from_slice(b"NOPE");
        let err = EgwNavMesh::decode(&bad_magic).expect_err("bad magic must fail");
        assert!(matches!(err, NavMeshError::InvalidMagic(_)));

        // Unsupported version.
        let mut bad_ver = valid.clone();
        bad_ver[4..8].copy_from_slice(&99_u32.to_le_bytes());
        let err = EgwNavMesh::decode(&bad_ver).expect_err("bad version must fail");
        assert!(matches!(
            err,
            NavMeshError::UnsupportedVersion {
                found: 99,
                expected: 1
            }
        ));

        // Oversized declared tile count (OOM protection: tiny buffer claiming u32::MAX tiles).
        let mut huge_tiles = valid[..ENAV_HEADER_BYTES].to_vec();
        huge_tiles[64..68].copy_from_slice(&u32::MAX.to_le_bytes());
        let err = EgwNavMesh::decode(&huge_tiles).expect_err("huge tile count must fail");
        assert!(matches!(err, NavMeshError::LimitExceeded(_)));

        // Claiming MAX_NAV_TILES in a short buffer must fail Truncated before allocating.
        let mut short_max_tiles = valid[..ENAV_HEADER_BYTES].to_vec();
        short_max_tiles[64..68].copy_from_slice(&(MAX_NAV_TILES as u32).to_le_bytes());
        let err = EgwNavMesh::decode(&short_max_tiles).expect_err("short max tiles must fail");
        assert!(matches!(err, NavMeshError::Truncated { .. }));

        // NaN coordinate in header rejected.
        let mut nan_hdr = valid.clone();
        nan_hdr[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        let err = EgwNavMesh::decode(&nan_hdr).expect_err("NaN header must fail");
        assert!(matches!(err, NavMeshError::OutOfBounds(_)));

        // Out-of-bounds cross-tile link target rejected by validate().
        let mut bad_link_mesh = sample_two_tile_navmesh();
        bad_link_mesh.tiles[0].links[0].target = NavPolyRef::new(9, 0);
        let err = bad_link_mesh
            .validate()
            .expect_err("oob link target must fail");
        assert!(matches!(err, NavMeshError::InvalidIndex(_)));

        // Out-of-bounds vertex index rejected by validate().
        let mut bad_vert_mesh = sample_two_tile_navmesh();
        bad_vert_mesh.tiles[0].polys[0].verts[0] = 999;
        let err = bad_vert_mesh
            .validate()
            .expect_err("oob vert index must fail");
        assert!(matches!(err, NavMeshError::InvalidIndex(_)));

        // Downward-facing normal rejected by validate().
        let mut bad_norm_mesh = sample_two_tile_navmesh();
        bad_norm_mesh.tiles[0].polys[0].normal = Vec3::NEG_Z;
        let err = bad_norm_mesh
            .validate()
            .expect_err("downward normal must fail");
        assert!(matches!(err, NavMeshError::InvalidGeometry(_)));

        // Duplicate tile grid coordinate rejected.
        let mut dup_tile_mesh = sample_two_tile_navmesh();
        dup_tile_mesh.tiles[1].tx = 0;
        let err = dup_tile_mesh
            .validate()
            .expect_err("duplicate tile must fail");
        assert!(matches!(err, NavMeshError::InvalidGeometry(_)));

        // Deterministic byte-flip fuzz smoke across every byte offset (must never panic).
        for pos in 0..valid.len() {
            let mut mutated = valid.clone();
            mutated[pos] ^= 0xFF;
            let _ = EgwNavMesh::decode(&mutated);
        }
    }
}
