//! [`CollisionWorld`] trait, [`LinkedEntity`] descriptor, and shared collision constants.

use glam::Vec3;

use crate::clipmap::TraceResult;

/// Maximum byte length of the area visibility bitmask (`MAX_MAP_AREA_BYTES` in id Tech 3).
pub const MAX_MAP_AREA_BYTES: usize = 32;

/// Maximum number of distinct BSP areas supported for area-portal flood fill
/// (`MAX_MAP_AREA_BYTES * 8 = 256`).
pub const MAX_AREA_PORTALS: usize = 256;

/// Maximum entity slot index accepted by [`crate::collision_world::IbspCollisionWorld`] and
/// [`crate::egw_collision::EgwCollisionWorld`].
///
/// Covers vanilla W:ET (`MAX_GENTITIES = 1024`), large-scale Native matches (`4096` entities),
/// and vehicle/prefab slots while bounding dense slot storage against untrusted entity numbers.
pub const MAX_LINKED_ENTITY_INDEX: usize = 8192;

/// Dynamic entity collider registered in a [`CollisionWorld`] (`svEntity_t` / `entityShared_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkedEntity {
    /// Entity slot number (`0..MAX_GENTITIES`).
    pub entity_num: i32,
    /// Current world-space origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Current Euler angles `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Local bounding box minimum relative to `origin`.
    pub mins: Vec3,
    /// Local bounding box maximum relative to `origin`.
    pub maxs: Vec3,
    /// Conservative world-space AABB minimum (`r.absmin`).
    pub abs_mins: Vec3,
    /// Conservative world-space AABB maximum (`r.absmax`).
    pub abs_maxs: Vec3,
    /// Combined `CONTENTS_*` flags for this entity (`r.contents`).
    pub contents: u32,
    /// Inline BSP brush submodel index (`*1`, `*2`, ...), or `None` for an axial temp box.
    pub inline_model: Option<usize>,
    /// Owning entity number for projectile/owner trace filtering, or [`crate::contents::ENTITYNUM_NONE`].
    pub owner_num: i32,
    /// Whether this entity is currently linked into spatial queries.
    pub linked: bool,
}

impl LinkedEntity {
    /// Construct a linked entity and compute conservative world-space bounds (`abs_mins`,
    /// `abs_maxs`) from `origin`, `angles_deg`, `mins`, and `maxs`.
    ///
    /// Matches id Tech 3 `SV_LinkEntity`: expands to the bounding-sphere radius
    /// (`RadiusFromBounds`) when `angles_deg` is non-zero, and adds a `1.0`-unit pad on all sides
    /// so epsilon-clipped traces never miss an adjacent entity.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn with_world_bounds(
        entity_num: i32,
        origin: Vec3,
        angles_deg: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
        inline_model: Option<usize>,
        owner_num: i32,
    ) -> Self {
        let (abs_mins, abs_maxs) = compute_world_bounds(origin, angles_deg, mins, maxs);
        Self {
            entity_num,
            origin,
            angles_deg,
            mins,
            maxs,
            abs_mins,
            abs_maxs,
            contents,
            inline_model,
            owner_num,
            linked: true,
        }
    }
}

/// Compute conservative world-space AABB `(abs_mins, abs_maxs)` matching `SV_LinkEntity`.
fn compute_world_bounds(origin: Vec3, angles_deg: Vec3, mins: Vec3, maxs: Vec3) -> (Vec3, Vec3) {
    let lo = mins.min(maxs);
    let hi = mins.max(maxs);
    let (base_min, base_max) = if angles_deg != Vec3::ZERO {
        let radius = lo.abs().max(hi.abs()).length();
        let ext = Vec3::splat(radius);
        (origin - ext, origin + ext)
    } else {
        (origin + lo, origin + hi)
    };
    (base_min - Vec3::ONE, base_max + Vec3::ONE)
}

/// Abstract collision, visibility (PVS), area-portal, and linked-entity spatial query world
/// matching the id Tech 3 / W:ET `CM_*` and `SV_*` collision surface.
pub trait CollisionWorld: Send + Sync {
    /// Sweep an axial bounding box `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn, `1..` = inline brush submodels) filtering by `content_mask`.
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep the upright capsule fitted to `[mins, maxs]` from `start` to `end` against
    /// `model_idx` filtering by `content_mask`.
    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated model.
    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult;

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated model,
    /// optionally reusing a precomputed `[forward, left, up]` basis (`left = -right`).
    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        _basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_box_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated model.
    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult;

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated model,
    /// optionally reusing a precomputed `[forward, left, up]` basis (`left = -right`).
    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        _basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_capsule_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside `model_idx`.
    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32;

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model.
    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32;

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model,
    /// optionally reusing a precomputed `[forward, left, up]` basis (`left = -right`).
    fn transformed_point_contents_with_basis(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
        _basis: Option<[Vec3; 3]>,
    ) -> u32 {
        self.transformed_point_contents(point, model_idx, origin, angles_deg)
    }

    /// Total number of BSP models (`*0` worldspawn plus `*1`, `*2`, ... inline submodels).
    fn num_inline_models(&self) -> usize;

    /// Local-space AABB `(mins, maxs)` for `model_idx`, if present.
    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)>;

    /// Raw BSP entity definition text (Lump 0).
    fn entity_string(&self) -> &str;

    /// BSP leaf index containing `point` (`CM_PointLeafnum`).
    fn point_leafnum(&self, point: Vec3) -> usize;

    /// BSP leaf indices overlapped by `[mins, maxs]`, capped at `max_leaves` (`CM_BoxLeafnums`).
    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize>;

    /// Populate `out` with BSP leaf indices overlapped by `[mins, maxs]`, capped at `max_leaves`
    /// (`CM_BoxLeafnums`).
    ///
    /// Clears `out` before writing so callers can reuse a scratch buffer across queries without
    /// per-call heap allocations.
    fn box_leafnums_into(
        &self,
        mins: Vec3,
        maxs: Vec3,
        max_leaves: usize,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        if max_leaves == 0 {
            return;
        }
        out.extend(self.box_leafnums(mins, maxs, max_leaves));
    }

    /// PVS visibility cluster index for `leaf_num`, or `-1` if solid / out of bounds.
    fn leaf_cluster(&self, leaf_num: usize) -> i32;

    /// Area-portal area index for `leaf_num`, or `-1` if unassigned / out of bounds.
    fn leaf_area(&self, leaf_num: usize) -> i32;

    /// Number of PVS clusters stored in the map (`0` when unvised).
    fn num_clusters(&self) -> usize;

    /// Returns `true` if `p2` is potentially visible from `p1`, respecting both PVS and open
    /// area portals (`SV_inPVS`).
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Returns `true` if `p2` is potentially visible from `p1` according to PVS alone, ignoring
    /// closed area portals (`SV_inPVSIgnorePortals`).
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Raw PVS bitvector slice for `cluster`, or `None` if unvised or out of bounds.
    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]>;

    /// Open or close an area portal connecting `area1` and `area2` (reference-counted) and
    /// recompute connected area components (`CM_AdjustAreaPortalState`).
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool);

    /// Returns `true` if `area1` and `area2` are valid and currently connected through open
    /// area portals (`CM_AreasConnected`).
    fn areas_connected(&self, area1: i32, area2: i32) -> bool;

    /// Write the area visibility bitmask for `area` into `out` and return the number of bytes
    /// written (`<= MAX_MAP_AREA_BYTES`).
    ///
    /// Uses the inverted id Tech 3 wire `areamask` convention: bit `i` is `0` when area `i` is
    /// connected (visible) and `1` when area `i` is NOT connected (occluded). Negative or
    /// out-of-range `area` values fill the output with `0x00` (all areas visible).
    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize;

    /// Insert or update a dynamic entity in the spatial query table (`SV_LinkEntity`).
    fn link_entity(&mut self, entity: LinkedEntity);

    /// Remove a dynamic entity from the spatial query table (`SV_UnlinkEntity`).
    fn unlink_entity(&mut self, entity_num: i32);

    /// Return entity numbers (in deterministic ascending order) whose `abs_mins..=abs_maxs`
    /// overlap `[mins, maxs]`, capped at `max_count` (`SV_AreaEntities`).
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32>;

    /// Populate `out` with entity numbers (in deterministic ascending order) whose
    /// `abs_mins..=abs_maxs` overlap `[mins, maxs]`, capped at `max_count` (`SV_AreaEntities`).
    ///
    /// Clears `out` before writing so callers can reuse a scratch buffer across queries without
    /// per-call heap allocations.
    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        out.clear();
        if max_count == 0 {
            return;
        }
        out.extend(self.entities_in_box(mins, maxs, max_count));
    }

    /// Sweep a box or capsule against the static world (`*0`) and all matching linked entities,
    /// honoring `pass_entity_num` and `owner_num` exclusions (`SV_Trace`).
    #[allow(clippy::too_many_arguments)]
    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult;

    /// Return combined `CONTENTS_*` flags at `point` from the static world and all linked
    /// entities except `pass_entity_num` (`SV_PointContents`).
    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32;

    /// Fast opaque line-of-sight query for a zero-extent ray from `start` to `end`.
    ///
    /// Returns:
    /// - `Some(true)` when no surface matching `content_mask` blocks the ray before
    ///   `clear_fraction` (and the ray does not start in solid).
    /// - `Some(false)` when an opaque surface (neither `translucent_contents` nor
    ///   `translucent_surface_flags`) blocks the ray before `clear_fraction`, or starts/remains in
    ///   opaque solid.
    /// - `None` when no fast path is available or a translucent surface was encountered and the
    ///   caller should fall back to full step-through penetration tracing.
    fn los_ray_clear(
        &self,
        _start: Vec3,
        _end: Vec3,
        _content_mask: u32,
        _translucent_contents: u32,
        _translucent_surface_flags: u32,
        _clear_fraction: f32,
    ) -> Option<bool> {
        None
    }
}
