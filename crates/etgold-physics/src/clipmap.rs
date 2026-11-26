//! Exact native Z-up id Tech 3 / W:ET BSP ClipMap (`CM_BoxTrace`, `CM_TransformedBoxTrace`,
//! `CM_PointContents`, `CM_TempBoxModel`), including ET's capsule traces (`capsule = qtrue`:
//! `trap_TraceCapsule`, `trap_CM_CapsuleTrace`, `trap_CM_TransformedCapsuleTrace`).

use std::cell::RefCell;

use etgold_bsp::{BspMap, FaceType};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::contents::{CONTENTS_BODY, ENTITYNUM_NONE, ENTITYNUM_WORLD, SURFACE_CLIP_EPSILON};
use crate::patch_collide::{DEFAULT_COLLISION_PATCH_SUBDIVISIONS, PatchCollide};

/// Result of a swept box/ray trace matching id Tech 3 `trace_t`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TraceResult {
    /// `true` if the entire trace segment remained inside solid geometry.
    pub all_solid: bool,
    /// `true` if the trace began inside solid geometry.
    pub start_solid: bool,
    /// Fraction of travel completed in `[0.0, 1.0]` (`1.0` = no collision).
    pub fraction: f32,
    /// Final world-space Z-up position of the swept box origin.
    pub end_pos: Vec3,
    /// Outward unit normal of the impacted plane (zero if `fraction == 1.0`).
    pub plane_normal: Vec3,
    /// Signed plane distance (`plane_normal.dot(p) == plane_dist`).
    pub plane_dist: f32,
    /// Surface flags (`SURF_*`) of the impacted brush side or patch.
    pub surface_flags: u32,
    /// Content flags (`CONTENTS_*`) of the impacted brush or patch.
    pub contents: u32,
    /// Entity number hit (`ENTITYNUM_WORLD` for world geometry, `ENTITYNUM_NONE` if no hit).
    pub entity_num: i32,
}

impl TraceResult {
    /// Construct an unobstructed trace result reaching `end` with `fraction = 1.0`.
    #[must_use]
    pub const fn clear(end: Vec3) -> Self {
        Self {
            all_solid: false,
            start_solid: false,
            fraction: 1.0,
            end_pos: end,
            plane_normal: Vec3::ZERO,
            plane_dist: 0.0,
            surface_flags: 0,
            contents: 0,
            entity_num: ENTITYNUM_NONE,
        }
    }
}

impl Default for TraceResult {
    fn default() -> Self {
        Self::clear(Vec3::ZERO)
    }
}

/// Collision plane with precomputed axial type and signbits matching id Tech 3 `cplane_t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipPlane {
    /// Unit plane normal in native Z-up space.
    pub normal: Vec3,
    /// Signed plane distance (`normal.dot(p) == dist`).
    pub dist: f32,
    /// Axial classification: `0 = +X`, `1 = +Y`, `2 = +Z`, `3 = non-axial`.
    pub plane_type: u8,
    /// Bitmask of negative normal components: bit 0 (`x < 0`), bit 1 (`y < 0`), bit 2 (`z < 0`).
    pub signbits: u8,
}

impl ClipPlane {
    /// Construct a [`ClipPlane`] and precompute its axial classification and signbits.
    #[must_use]
    pub fn new(normal: Vec3, dist: f32) -> Self {
        let plane_type = if normal.x == 1.0 {
            0
        } else if normal.y == 1.0 {
            1
        } else if normal.z == 1.0 {
            2
        } else {
            3
        };

        let mut signbits = 0_u8;
        if normal.x < 0.0 {
            signbits |= 1;
        }
        if normal.y < 0.0 {
            signbits |= 2;
        }
        if normal.z < 0.0 {
            signbits |= 4;
        }

        Self {
            normal,
            dist,
            plane_type,
            signbits,
        }
    }

    /// Signed distance from `point` to this plane.
    #[inline]
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        match self.plane_type {
            0 => point.x - self.dist,
            1 => point.y - self.dist,
            2 => point.z - self.dist,
            _ => self.normal.dot(point) - self.dist,
        }
    }
}

/// Internal BSP node in the collision tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClipNode {
    plane_num: usize,
    children: [i32; 2],
}

/// Leaf node referencing contiguous slices in [`ClipMap::leaf_brushes`] and [`ClipMap::leaf_patches`].
#[derive(Debug, Clone, Copy, Default)]
struct ClipLeaf {
    cluster: i32,
    area: i32,
    first_brush: u32,
    num_brushes: u32,
    first_patch: u32,
    num_patches: u32,
}

/// Single side of a convex collision brush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClipBrushSide {
    plane_num: usize,
    surface_flags: u32,
}

/// Convex collision brush with tight axial bounds (when axial sides are present).
#[derive(Debug, Clone)]
struct ClipBrush {
    contents: u32,
    mins: Vec3,
    maxs: Vec3,
    first_side: usize,
    num_sides: usize,
}

/// Worldspawn (`0`) or inline brush model (`1..`) collision entry.
#[derive(Debug, Clone, Copy)]
struct ClipModel {
    mins: Vec3,
    maxs: Vec3,
    /// Precomputed `RadiusFromBounds(mins, maxs)` (`mins.abs().max(maxs.abs()).length()`) so
    /// rotated conservative world-space AABB broadphase checks never invoke `sqrt` per query.
    radius: f32,
    /// Precomputed `mins.cmple(maxs).all()` (whether `[mins, maxs]` is a non-inverted AABB).
    bounds_valid: bool,
    leaf: ClipLeaf,
}

impl ClipModel {
    /// Conservative world-space AABB `(mins, maxs)` for this model placed at `origin` with Euler
    /// angles `angles_deg`, using the precomputed bounding-sphere `radius` when rotated.
    #[inline]
    fn conservative_world_bounds(&self, origin: Vec3, angles_deg: Vec3) -> (Vec3, Vec3) {
        if angles_deg == Vec3::ZERO {
            (origin + self.mins, origin + self.maxs)
        } else {
            let ext = Vec3::splat(self.radius);
            (origin - ext, origin + ext)
        }
    }
}

/// Broadphase lookup result for an inline model's conservative world-space AABB.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ModelWorldBounds {
    /// Valid conservative world-space AABB `(mins, maxs)`.
    Bounds(Vec3, Vec3),
    /// Model exists (or `model_idx == 0` on an empty map) but has no valid AABB to cull with.
    Unbounded,
    /// `model_idx > 0` does not exist in `ClipMap::models` or has no brushes/patches to collide.
    Missing,
}

/// `RADIUS_EPSILON` from `cm_trace.c`: extra radius used when solving capsule/sphere and
/// capsule/cylinder intersections.
pub const RADIUS_EPSILON: f32 = 1.0;

/// Oriented capsule description matching id Tech 3 / ET `sphere_t` (`cm_local.h`).
///
/// The capsule is the set of points within `radius` of the segment
/// `[center - offset, center + offset]`; for an upright capsule
/// `offset = (0, 0, halfheight - radius)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TraceSphere {
    /// Sphere radius (`min(halfwidth, halfheight)` of the symmetric box).
    pub radius: f32,
    /// Half height of the capsule (`size[1][2]` of the symmetric box).
    pub half_height: f32,
    /// Offset from the capsule centre to the centre of the top sphere (bottom sphere is `-offset`).
    pub offset: Vec3,
}

impl TraceSphere {
    /// Upright capsule for a symmetric box with half sizes `size_maxs` (`CM_Trace` default sphere):
    /// `radius = min(size[1][0], size[1][2])`, `offset = (0, 0, size[1][2] - radius)`.
    #[must_use]
    pub fn from_symmetric_size(size_maxs: Vec3) -> Self {
        let radius = if size_maxs.x > size_maxs.z {
            size_maxs.z
        } else {
            size_maxs.x
        };
        Self {
            radius,
            half_height: size_maxs.z,
            offset: Vec3::new(0.0, 0.0, size_maxs.z - radius),
        }
    }
}

/// How `CM_Trace` sweeps the volume: plain box, default upright capsule, or an explicit
/// (possibly rotated) sphere from `CM_TransformedBoxTrace`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SphereMode {
    Box,
    Capsule,
    Explicit(TraceSphere),
}

/// Per-trace working state (stack-allocated, zero heap allocations in common cases).
pub(crate) struct TraceWork {
    pub(crate) start: Vec3,
    pub(crate) end: Vec3,
    pub(crate) extents: Vec3,
    pub(crate) bounds_mins: Vec3,
    pub(crate) bounds_maxs: Vec3,
    /// Precomputed AABB corner offsets indexed by `plane.signbits` (`0..8`).
    offsets: [Vec3; 8],
    pub(crate) is_point: bool,
    brush_mask: u32,
    /// Capsule used instead of the box when set (`tw->sphere.use`).
    pub(crate) sphere: Option<TraceSphere>,
    /// `tw->maxOffset = size[1][0] + size[1][1] + size[1][2]`: `CM_TraceThroughTree` expands
    /// every non-axial node plane by this (not by the projected extents).
    pub(crate) max_offset: f32,
}

impl TraceWork {
    fn new(start: Vec3, end: Vec3, size_mins: Vec3, size_maxs: Vec3, brush_mask: u32) -> Self {
        Self::with_sphere(start, end, size_mins, size_maxs, brush_mask, None)
    }

    fn with_sphere(
        start: Vec3,
        end: Vec3,
        size_mins: Vec3,
        size_maxs: Vec3,
        brush_mask: u32,
        sphere: Option<TraceSphere>,
    ) -> Self {
        let is_point = size_mins == Vec3::ZERO && size_maxs == Vec3::ZERO;
        let mut extents = Vec3::new(
            (-size_mins.x).max(size_maxs.x),
            (-size_mins.y).max(size_maxs.y),
            (-size_mins.z).max(size_maxs.z),
        );

        let mut offsets = [Vec3::ZERO; 8];
        for (bits, slot) in offsets.iter_mut().enumerate() {
            *slot = Vec3::new(
                if (bits & 1) != 0 {
                    size_maxs.x
                } else {
                    size_mins.x
                },
                if (bits & 2) != 0 {
                    size_maxs.y
                } else {
                    size_mins.y
                },
                if (bits & 4) != 0 {
                    size_maxs.z
                } else {
                    size_mins.z
                },
            );
        }

        let (bounds_mins, bounds_maxs) = if let Some(s) = sphere {
            // `CM_CalcTraceBounds` capsule branch (conservative: whole sweep, +1 epsilon).
            let half = s.offset.abs() + Vec3::splat(s.radius);
            // Tree traversal / broadphase must enclose both the box and the capsule.
            extents = extents.max(half);
            (
                start.min(end) - half - Vec3::splat(1.0),
                start.max(end) + half + Vec3::splat(1.0),
            )
        } else {
            (
                start.min(end) + size_mins - Vec3::splat(1.0),
                start.max(end) + size_maxs + Vec3::splat(1.0),
            )
        };

        Self {
            start,
            end,
            extents,
            bounds_mins,
            bounds_maxs,
            offsets,
            is_point,
            brush_mask,
            sphere,
            max_offset: size_maxs.x + size_maxs.y + size_maxs.z,
        }
    }

    #[inline]
    pub(crate) fn offset_for_plane(&self, plane: &ClipPlane) -> Vec3 {
        self.offsets[(plane.signbits & 7) as usize]
    }

    /// Expanded plane distance and the (possibly capsule-offset) start/end points to test against
    /// `plane`, exactly as `CM_TraceThroughBrush` / `CM_TestBoxInBrush` / patch facets do:
    ///
    /// - box: `dist = plane.dist - offsets[signbits]·normal`, points are `tw.start`/`tw.end`;
    /// - capsule: `dist = plane.dist + sphere.radius`, points are shifted by `∓sphere.offset`
    ///   (the capsule end closest to the plane, chosen by `sign(normal·offset)`).
    #[inline]
    pub(crate) fn plane_clip(
        &self,
        normal: Vec3,
        plane_dist: f32,
        signbits: u8,
    ) -> (f32, Vec3, Vec3) {
        if let Some(s) = self.sphere {
            let dist = plane_dist + s.radius;
            let t = normal.dot(s.offset);
            if t > 0.0 {
                (dist, self.start - s.offset, self.end - s.offset)
            } else {
                (dist, self.start + s.offset, self.end + s.offset)
            }
        } else {
            let dist = plane_dist - self.offsets[(signbits & 7) as usize].dot(normal);
            (dist, self.start, self.end)
        }
    }

    /// [`Self::plane_clip`] for a [`ClipPlane`].
    #[inline]
    pub(crate) fn clip_plane(&self, plane: &ClipPlane) -> (f32, Vec3, Vec3) {
        self.plane_clip(plane.normal, plane.dist, plane.signbits)
    }
}

/// Thread-local monotonic checkcount table replacing per-trace visited sets (`cm.checkcount`).
struct TraceCheckCounts {
    brush_checkcounts: Vec<u32>,
    patch_checkcounts: Vec<u32>,
    checkcount: u32,
}

impl TraceCheckCounts {
    const fn new() -> Self {
        Self {
            brush_checkcounts: Vec::new(),
            patch_checkcounts: Vec::new(),
            checkcount: 0,
        }
    }

    /// Advance the monotonic checkcount for a new trace, resetting tables on `u32` wraparound,
    /// and ensure both tables cover `num_brushes` and `num_patches`.
    #[inline]
    fn begin_trace(&mut self, num_brushes: usize, num_patches: usize) -> u32 {
        self.checkcount = self.checkcount.wrapping_add(1);
        if self.checkcount == 0 {
            self.brush_checkcounts.fill(0);
            self.patch_checkcounts.fill(0);
            self.checkcount = 1;
        }
        if self.brush_checkcounts.len() < num_brushes {
            self.brush_checkcounts.resize(num_brushes, 0);
        }
        if self.patch_checkcounts.len() < num_patches {
            self.patch_checkcounts.resize(num_patches, 0);
        }
        self.checkcount
    }

    /// Mark `brush_idx` as visited for `checkcount`; returns `true` on first visit.
    #[inline]
    fn mark_brush(&mut self, brush_idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.brush_checkcounts[brush_idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    /// Mark `patch_idx` as visited for `checkcount`; returns `true` on first visit.
    #[inline]
    fn mark_patch(&mut self, patch_idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.patch_checkcounts[patch_idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }
}

thread_local! {
    static TRACE_CHECK_COUNTS: RefCell<TraceCheckCounts> = const { RefCell::new(TraceCheckCounts::new()) };
}

/// Native Z-up BSP collision map built from an [`etgold_bsp::BspMap`].
///
/// All query methods take `&self` and are safe to share across threads.
#[derive(Debug, Clone)]
pub struct ClipMap {
    planes: Vec<ClipPlane>,
    nodes: Vec<ClipNode>,
    leaves: Vec<ClipLeaf>,
    leaf_brushes: Vec<u32>,
    leaf_patches: Vec<u32>,
    brushes: Vec<ClipBrush>,
    brush_sides: Vec<ClipBrushSide>,
    patches: Vec<PatchCollide>,
    models: Vec<ClipModel>,
}

impl ClipMap {
    /// Construct an empty [`ClipMap`] containing no solid geometry.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_brushes: Vec::new(),
            leaf_patches: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            patches: Vec::new(),
            models: Vec::new(),
        }
    }

    /// Build a [`ClipMap`] from a parsed IBSP v47 [`BspMap`], generating convex brush
    /// structures, inline submodel leaves, and Bezier [`PatchCollide`] facets.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap) -> Self {
        Self::from_bsp_with_patch_subdivisions(bsp, DEFAULT_COLLISION_PATCH_SUBDIVISIONS)
    }

    /// Build a [`ClipMap`] from a [`BspMap`] with a custom Bezier patch subdivision level.
    #[must_use]
    pub fn from_bsp_with_patch_subdivisions(bsp: &BspMap, patch_subdivisions: usize) -> Self {
        Self::from_bsp_with_options(bsp, patch_subdivisions, false)
    }

    /// Build a [`ClipMap`] the way a client connected to a server with the given patch-plane
    /// mode does: `vanilla_patch_planes` is `CM_UseVanillaOptimization()`, i.e. the server's
    /// `cm_optimizePatchPlanes` ([`vanilla_patch_planes_for_server`]). Vanilla 2.60b servers
    /// dedupe the patch bevel planes differently, and prediction must collide with the same
    /// curved surfaces as the server.
    #[must_use]
    pub fn from_bsp_for_server(bsp: &BspMap, vanilla_patch_planes: bool) -> Self {
        Self::from_bsp_with_options(
            bsp,
            DEFAULT_COLLISION_PATCH_SUBDIVISIONS,
            vanilla_patch_planes,
        )
    }

    fn from_bsp_with_options(
        bsp: &BspMap,
        patch_subdivisions: usize,
        vanilla_patch_planes: bool,
    ) -> Self {
        let planes: Vec<ClipPlane> = bsp
            .planes
            .iter()
            .map(|p| ClipPlane::new(p.normal, p.dist))
            .collect();

        let nodes: Vec<ClipNode> = bsp
            .nodes
            .iter()
            .map(|n| ClipNode {
                plane_num: usize::try_from(n.plane).unwrap_or(0),
                children: n.children,
            })
            .collect();

        let brush_sides: Vec<ClipBrushSide> = bsp
            .brush_sides
            .iter()
            .map(|bs| {
                let plane_num = usize::try_from(bs.plane_num).unwrap_or(0);
                let surface_flags = usize::try_from(bs.shader_num)
                    .ok()
                    .and_then(|idx| bsp.shaders.get(idx))
                    .map_or(0, |s| s.surface_flags as u32);
                ClipBrushSide {
                    plane_num,
                    surface_flags,
                }
            })
            .collect();

        let brushes: Vec<ClipBrush> = bsp
            .brushes
            .iter()
            .map(|b| {
                let contents = usize::try_from(b.shader_num)
                    .ok()
                    .and_then(|idx| bsp.shaders.get(idx))
                    .map_or(0, |s| s.content_flags as u32);
                // Malformed lumps may point past the side array; clamp so every later
                // `brush_sides[first_side..first_side + num_sides]` slice stays in bounds.
                let first_side = usize::try_from(b.first_side)
                    .unwrap_or(0)
                    .min(brush_sides.len());
                let num_sides = usize::try_from(b.num_sides)
                    .unwrap_or(0)
                    .min(brush_sides.len().saturating_sub(first_side));

                let (mins, maxs) = compute_brush_axial_bounds(
                    &brush_sides[first_side..first_side + num_sides],
                    &planes,
                );

                ClipBrush {
                    contents,
                    mins,
                    maxs,
                    first_side,
                    num_sides,
                }
            })
            .collect();

        // `CMod_LoadPatches`: build a `CM_GeneratePatchCollide` structure for every
        // FaceType::Patch surface from its raw control points (`firstVert`, `patchWidth x
        // patchHeight`) and map face -> patch index. The engine uses adaptive subdivision, so
        // `patch_subdivisions` is ignored. SURF_NONSOLID patches are NOT skipped (the engine
        // only filters on `patch->contents & tw->contents` at trace time); contents == 0
        // patches can never pass that filter, so they are skipped here as a pure optimisation.
        let _ = patch_subdivisions;
        let mut patches = Vec::new();
        let mut face_to_patch: Vec<Option<usize>> = vec![None; bsp.faces.len()];
        let mut points: Vec<Vec3> = Vec::new();

        for (face_idx, face) in bsp.faces.iter().enumerate() {
            if face.face_type != FaceType::Patch {
                continue;
            }
            let Some(shader) = usize::try_from(face.shader_num)
                .ok()
                .and_then(|idx| bsp.shaders.get(idx))
            else {
                continue;
            };
            let surface_flags = shader.surface_flags as u32;
            let contents = shader.content_flags as u32;
            if contents == 0 {
                continue;
            }

            let (Ok(width), Ok(height), Ok(first_vert)) = (
                usize::try_from(face.patch_width),
                usize::try_from(face.patch_height),
                usize::try_from(face.first_vert),
            ) else {
                continue;
            };
            let Some(control_verts) = width
                .checked_mul(height)
                .and_then(|count| first_vert.checked_add(count))
                .and_then(|end| bsp.draw_verts.get(first_vert..end))
            else {
                continue;
            };
            points.clear();
            points.extend(control_verts.iter().map(|v| v.position));

            if let Some(patch) = PatchCollide::generate(
                &points,
                width,
                height,
                true,
                vanilla_patch_planes,
                contents,
                surface_flags,
            ) {
                let patch_idx = patches.len();
                patches.push(patch);
                face_to_patch[face_idx] = Some(patch_idx);
            }
        }

        // Flatten per-leaf and per-model brush/patch indices into contiguous arrays.
        let mut leaf_brushes: Vec<u32> = Vec::with_capacity(bsp.leaf_brushes.len());
        let mut leaf_patches: Vec<u32> = Vec::new();

        // Populate BSP leaves with their referenced brushes and patches.
        let leaves: Vec<ClipLeaf> = bsp
            .leaves
            .iter()
            .map(|leaf| {
                let first_brush = leaf_brushes.len() as u32;
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_brush),
                    usize::try_from(leaf.num_leaf_brushes),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_brushes.len());
                    for &raw_idx in bsp.leaf_brushes.get(first..end).unwrap_or_default() {
                        if let Ok(idx) = usize::try_from(raw_idx)
                            && idx < brushes.len()
                        {
                            leaf_brushes.push(idx as u32);
                        }
                    }
                }
                let num_brushes = (leaf_brushes.len() as u32) - first_brush;

                let first_patch = leaf_patches.len() as u32;
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_face),
                    usize::try_from(leaf.num_leaf_faces),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_faces.len());
                    for &raw_face in bsp.leaf_faces.get(first..end).unwrap_or_default() {
                        if let Ok(face_idx) = usize::try_from(raw_face)
                            && let Some(Some(patch_idx)) = face_to_patch.get(face_idx)
                        {
                            leaf_patches.push(*patch_idx as u32);
                        }
                    }
                }
                let num_patches = (leaf_patches.len() as u32) - first_patch;

                ClipLeaf {
                    cluster: leaf.cluster,
                    area: leaf.area,
                    first_brush,
                    num_brushes,
                    first_patch,
                    num_patches,
                }
            })
            .collect();

        // Populate worldspawn (*0) and inline brush models (*1, *2, ...).
        let models: Vec<ClipModel> = bsp
            .models
            .iter()
            .map(|m| {
                let first_brush = leaf_brushes.len() as u32;
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(m.first_brush),
                    usize::try_from(m.num_brushes),
                ) {
                    let end = first.saturating_add(count).min(brushes.len());
                    leaf_brushes.extend((first..end).map(|idx| idx as u32));
                }
                let num_brushes = (leaf_brushes.len() as u32) - first_brush;

                let first_patch = leaf_patches.len() as u32;
                if let (Ok(first), Ok(count)) =
                    (usize::try_from(m.first_face), usize::try_from(m.num_faces))
                {
                    let end = first.saturating_add(count).min(face_to_patch.len());
                    for slot in face_to_patch.get(first..end).unwrap_or_default() {
                        if let Some(patch_idx) = *slot {
                            leaf_patches.push(patch_idx as u32);
                        }
                    }
                }
                let num_patches = (leaf_patches.len() as u32) - first_patch;

                let bounds_valid = m.mins.cmple(m.maxs).all();
                let radius = if bounds_valid {
                    m.mins.abs().max(m.maxs.abs()).length()
                } else {
                    0.0
                };

                ClipModel {
                    mins: m.mins,
                    maxs: m.maxs,
                    radius,
                    bounds_valid,
                    leaf: ClipLeaf {
                        cluster: -1,
                        area: -1,
                        first_brush,
                        num_brushes,
                        first_patch,
                        num_patches,
                    },
                }
            })
            .collect();

        tracing::debug!(
            planes = planes.len(),
            nodes = nodes.len(),
            leaves = leaves.len(),
            brushes = brushes.len(),
            patches = patches.len(),
            models = models.len(),
            "built BSP ClipMap"
        );

        Self {
            planes,
            nodes,
            leaves,
            leaf_brushes,
            leaf_patches,
            brushes,
            brush_sides,
            patches,
            models,
        }
    }

    /// Number of collision brushes stored in this clip map.
    #[must_use]
    pub fn brush_count(&self) -> usize {
        self.brushes.len()
    }

    /// Number of collision Bezier patches stored in this clip map.
    #[must_use]
    pub fn patch_count(&self) -> usize {
        self.patches.len()
    }

    /// Number of clip models (`*0` worldspawn + inline models `*1..`).
    #[must_use]
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// Return the local-space AABB `(mins, maxs)` for `model_idx`, if present.
    #[must_use]
    pub fn model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.models.get(model_idx).map(|m| (m.mins, m.maxs))
    }

    /// Return the conservative world-space broadphase AABB status for `model_idx` placed at
    /// `origin` with Euler angles `angles_deg`, using precomputed model bounds/radius with no
    /// per-query `sqrt`.
    #[inline]
    #[must_use]
    pub(crate) fn model_conservative_world_bounds(
        &self,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> ModelWorldBounds {
        match self.models.get(model_idx) {
            Some(model)
                if model_idx > 0
                    && model.leaf.num_brushes == 0
                    && model.leaf.num_patches == 0 =>
            {
                ModelWorldBounds::Missing
            }
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    /// Return the leaf cluster and area containing `point` in model `0`, if available.
    #[must_use]
    pub fn point_leaf_info(&self, point: Vec3) -> Option<(i32, i32)> {
        let leaf_idx = self.find_leaf(point)?;
        let leaf = self.leaves.get(leaf_idx)?;
        Some((leaf.cluster, leaf.area))
    }

    /// Sweep an axial bounding box `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn BSP tree, `1..` = inline brush submodels) filtering by `brush_mask`.
    ///
    /// Exact native Z-up port of id Tech 3 `CM_BoxTrace`.
    #[must_use]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            SphereMode::Box,
        )
    }

    /// Sweep the capsule fitted to `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn BSP tree, `1..` = inline brush submodels) filtering by `brush_mask`.
    ///
    /// Exact native Z-up port of ET `CM_BoxTrace(..., capsule = qtrue)` (`trap_CM_CapsuleTrace`):
    /// the box is symmetrized around its centre and replaced by an upright capsule with
    /// `radius = min(halfwidth, halfheight)` and sphere centres at `±(halfheight - radius)`.
    #[must_use]
    pub fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
    ) -> TraceResult {
        self.trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            SphereMode::Capsule,
        )
    }

    /// Shared `CM_Trace` body for box, capsule and explicit-sphere (transformed) traces.
    #[allow(clippy::too_many_arguments)]
    fn trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        sphere_mode: SphereMode,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if brush_mask == 0 {
            return trace;
        }

        let inline_model = if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return trace;
            };
            if model.leaf.num_brushes == 0 && model.leaf.num_patches == 0 {
                return trace;
            }
            Some(model)
        } else {
            None
        };

        // Symmetrize the bounding box around its center, shifting start/end by the offset.
        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw_start = start + offset;
        let tw_end = end + offset;
        let sphere = match sphere_mode {
            SphereMode::Box => None,
            SphereMode::Capsule => Some(TraceSphere::from_symmetric_size(size_maxs)),
            SphereMode::Explicit(s) => Some(s),
        };
        let tw = TraceWork::with_sphere(tw_start, tw_end, size_mins, size_maxs, brush_mask, sphere);

        let is_position_test = start == end;

        if let Some(model) = inline_model {
            // Inline brush models (`*1`, `*2`, ...) store strictly unique brush and patch indices
            // directly from `bsp.models[model_idx]`, so they need neither TLS `RefCell` access nor
            // `brush_checkcounts` / `patch_checkcounts` writes.
            if is_position_test {
                self.position_test_leaf_unique(&model.leaf, &tw, &mut trace);
            } else {
                self.trace_through_leaf_unique(&model.leaf, &tw, &mut trace);
            }
        } else if !self.nodes.is_empty() {
            TRACE_CHECK_COUNTS.with_borrow_mut(|check_counts| {
                let checkcount = check_counts.begin_trace(self.brushes.len(), self.patches.len());
                if is_position_test {
                    self.position_test_tree(0, &tw, &mut trace, check_counts, checkcount);
                } else {
                    self.trace_through_tree(
                        0,
                        0.0,
                        1.0,
                        tw.start,
                        tw.end,
                        &tw,
                        &mut trace,
                        check_counts,
                        checkcount,
                    );
                }
            });
        } else if let Some(model0) = self.models.first() {
            // Fallback for degenerate maps without BSP nodes: `model0.leaf` also contains strictly
            // unique brush and patch indices directly from `bsp.models[0]`.
            if is_position_test {
                self.position_test_leaf_unique(&model0.leaf, &tw, &mut trace);
            } else {
                self.trace_through_leaf_unique(&model0.leaf, &tw, &mut trace);
            }
        }

        // `CG_Trace` / `SV_Trace`: `entityNum = fraction != 1.0 ? ENTITYNUM_WORLD :
        // ENTITYNUM_NONE`, even when the trace started (but did not stay) in solid.
        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            trace.entity_num = ENTITYNUM_WORLD;
        }

        trace
    }

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated inline brush
    /// model (`*1`, `*2`, ...).
    ///
    /// Exact native Z-up port of id Tech 3 `CM_TransformedBoxTrace`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start, end, mins, maxs, model_idx, brush_mask, origin, angles_deg, false, true,
        )
    }

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated inline brush
    /// model (`*1`, `*2`, ...).
    ///
    /// Exact native Z-up port of ET `CM_TransformedBoxTrace(..., capsule = qtrue)`
    /// (`trap_CM_TransformedCapsuleTrace`): the capsule's sphere offset is rotated into the
    /// model frame together with the trace line.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start, end, mins, maxs, model_idx, brush_mask, origin, angles_deg, true, true,
        )
    }

    /// Transformed box/capsule trace when the caller has already tested the model's conservative
    /// world-space AABB broadphase.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[must_use]
    pub(crate) fn transformed_trace_unchecked_bounds(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start, end, mins, maxs, model_idx, brush_mask, origin, angles_deg, capsule, false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        if brush_mask == 0 {
            return TraceResult::clear(end);
        }

        // Shift into symmetric box space around the model's world origin.
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;

        let rotated = angles_deg != Vec3::ZERO;

        // Conservative world-space AABB broadphase check before computing rotation basis & trace.
        if check_broadphase && model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return TraceResult::clear(end);
            };
            if model.leaf.num_brushes == 0 && model.leaf.num_patches == 0 {
                return TraceResult::clear(end);
            }
            if model.bounds_valid {
                let (model_wmins, model_wmaxs) =
                    model.conservative_world_bounds(origin, angles_deg);
                let start_c = start + offset;
                let end_c = end + offset;
                let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
                let trace_ext = if rotated {
                    Vec3::splat(sym_mins.abs().max(sym_maxs.abs()).length()) + pad
                } else {
                    let mut ext = sym_mins.abs().max(sym_maxs.abs());
                    if capsule {
                        let s = TraceSphere::from_symmetric_size(sym_maxs);
                        ext = ext.max(Vec3::new(s.radius, s.radius, s.half_height));
                    }
                    ext + pad
                };
                let trace_mins = start_c.min(end_c) - trace_ext;
                let trace_maxs = start_c.max(end_c) + trace_ext;
                if trace_maxs.x < model_wmins.x
                    || trace_mins.x > model_wmaxs.x
                    || trace_maxs.y < model_wmins.y
                    || trace_mins.y > model_wmaxs.y
                    || trace_maxs.z < model_wmins.z
                    || trace_mins.z > model_wmaxs.z
                {
                    return TraceResult::clear(end);
                }
            }
        }

        let rel_start = start + offset - origin;
        let rel_end = end + offset - origin;

        let (forward, left, up) = if rotated {
            let (fwd, right, up) = angle_vectors(angles_deg);
            (fwd, -right, up)
        } else {
            (Vec3::X, Vec3::Y, Vec3::Z)
        };

        let (start_l, end_l) = if rotated {
            (
                Vec3::new(
                    rel_start.dot(forward),
                    rel_start.dot(left),
                    rel_start.dot(up),
                ),
                Vec3::new(rel_end.dot(forward), rel_end.dot(left), rel_end.dot(up)),
            )
        } else {
            (rel_start, rel_end)
        };

        let sphere_mode = if capsule {
            // `sphere.radius = min(halfwidth, halfheight)`, `t = halfheight - radius`; the
            // offset is rotated with `CreateRotationMatrix` rows (forward, left, up):
            // `offset = (matrix[0][2] * t, -matrix[1][2] * t, matrix[2][2] * t)`.
            let mut sphere = TraceSphere::from_symmetric_size(sym_maxs);
            let t = sphere.half_height - sphere.radius;
            sphere.offset = if rotated {
                Vec3::new(forward.z * t, -left.z * t, up.z * t)
            } else {
                Vec3::new(0.0, 0.0, t)
            };
            SphereMode::Explicit(sphere)
        } else {
            SphereMode::Box
        };

        let mut trace = self.trace_internal(
            start_l,
            end_l,
            sym_mins,
            sym_maxs,
            model_idx,
            brush_mask,
            sphere_mode,
        );

        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            if trace.plane_normal.length_squared() > 0.0 {
                if rotated {
                    let n = trace.plane_normal;
                    trace.plane_normal =
                        (forward * n.x + left * n.y + up * n.z).normalize_or_zero();
                }
                trace.plane_dist += trace.plane_normal.dot(origin);
            }
        }

        trace
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside `model_idx`.
    ///
    /// Exact native Z-up port of id Tech 3 `CM_PointContents`.
    #[must_use]
    pub fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            return self.leaf_point_contents(&model.leaf, point);
        }

        if let Some(leaf_idx) = self.find_leaf(point)
            && let Some(leaf) = self.leaves.get(leaf_idx)
        {
            return self.leaf_point_contents(leaf, point);
        }

        if let Some(model0) = self.models.first() {
            return self.leaf_point_contents(&model0.leaf, point);
        }

        0
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated inline model.
    #[must_use]
    pub fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            if model.leaf.num_brushes == 0 {
                return 0;
            }
            if model.bounds_valid {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                let pad = 1.0 + RADIUS_EPSILON;
                if point.x < wmin.x - pad
                    || point.x > wmax.x + pad
                    || point.y < wmin.y - pad
                    || point.y > wmax.y + pad
                    || point.z < wmin.z - pad
                    || point.z > wmax.z + pad
                {
                    return 0;
                }
            }
        }

        self.transformed_point_contents_unchecked_bounds(point, model_idx, origin, angles_deg)
    }

    /// [`Self::transformed_point_contents`] when the caller has already tested the model's
    /// conservative world-space AABB broadphase.
    #[inline]
    #[must_use]
    pub(crate) fn transformed_point_contents_unchecked_bounds(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        let rel = point - origin;
        let local = if angles_deg != Vec3::ZERO {
            let (fwd, right, up) = angle_vectors(angles_deg);
            let left = -right;
            Vec3::new(rel.dot(fwd), rel.dot(left), rel.dot(up))
        } else {
            rel
        };
        self.point_contents(local, model_idx)
    }

    /// Sweep `[mins, maxs]` from `start` to `end` against a dynamic axis-aligned bounding box
    /// positioned at `box_origin` with local bounds `[box_mins, box_maxs]` (`CM_TempBoxModel`).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_box(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        box_origin: Vec3,
        box_mins: Vec3,
        box_maxs: Vec3,
        contents: u32,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if contents == 0 {
            return trace;
        }

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw = TraceWork::new(start + offset, end + offset, size_mins, size_maxs, contents);

        let world_mins = box_origin + box_mins;
        let world_maxs = box_origin + box_maxs;

        let planes = [
            ClipPlane::new(Vec3::X, world_maxs.x),
            ClipPlane::new(-Vec3::X, -world_mins.x),
            ClipPlane::new(Vec3::Y, world_maxs.y),
            ClipPlane::new(-Vec3::Y, -world_mins.y),
            ClipPlane::new(Vec3::Z, world_maxs.z),
            ClipPlane::new(-Vec3::Z, -world_mins.z),
        ];

        if start == end {
            for plane in &planes {
                let dist = plane.dist - tw.offset_for_plane(plane).dot(plane.normal);
                if tw.start.dot(plane.normal) - dist > 0.0 {
                    return trace;
                }
            }
            trace.start_solid = true;
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.end_pos = start;
            trace.contents = contents;
            return trace;
        }

        let mut enter_frac = -1.0_f32;
        let mut leave_frac = 1.0_f32;
        let mut clip_plane: Option<ClipPlane> = None;
        let mut getout = false;
        let mut startout = false;

        for plane in &planes {
            let dist = plane.dist - tw.offset_for_plane(plane).dot(plane.normal);
            let d1 = tw.start.dot(plane.normal) - dist;
            let d2 = tw.end.dot(plane.normal) - dist;

            if d2 > 0.0 {
                getout = true;
            }
            if d1 > 0.0 {
                startout = true;
            }

            if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
                return trace;
            }
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }

            if d1 > d2 {
                let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                if f > enter_frac {
                    enter_frac = f;
                    clip_plane = Some(*plane);
                }
            } else {
                let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                if f < leave_frac {
                    leave_frac = f;
                }
            }
        }

        if !startout {
            trace.start_solid = true;
            if !getout {
                trace.all_solid = true;
                trace.fraction = 0.0;
                trace.contents = contents;
            }
            trace.end_pos = start + (end - start) * trace.fraction;
            return trace;
        }

        if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
            trace.fraction = enter_frac.max(0.0);
            if let Some(plane) = clip_plane {
                trace.plane_normal = plane.normal;
                trace.plane_dist = plane.dist;
            }
            trace.contents = contents;
            trace.end_pos = start + (end - start) * trace.fraction;
        }

        trace
    }

    /// Sweep the capsule fitted to `[mins, maxs]` from `start` to `end` against a dynamic
    /// axis-aligned temp box at `box_origin` with local bounds `[box_mins, box_maxs]`.
    ///
    /// Exact native Z-up port of ET `CM_TransformedBoxTrace(BOX_MODEL_HANDLE, capsule = qtrue)`
    /// as used by `trap_TraceCapsule` / `CG_ClipMoveToEntities(capsule)` against players and
    /// other box entities: the trace runs in box-local space through the 6-sided temp box brush
    /// using the capsule branch of `CM_TraceThroughBrush`; position tests use
    /// `CM_TestBoxInBrush`, whose only test for the all-axial box brush is the capsule's trace
    /// bounds against the brush bounds.
    ///
    /// `plane_dist` is returned in world space (like [`Self::trace_temp_box`]).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_box_capsule(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        box_origin: Vec3,
        box_mins: Vec3,
        box_maxs: Vec3,
        contents: u32,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if contents == 0 {
            return trace;
        }

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let start_l = start + offset - box_origin;
        let end_l = end + offset - box_origin;
        let sphere = TraceSphere::from_symmetric_size(size_maxs);

        if start_l == end_l {
            // `CM_CalcTraceBounds(tw, qfalse)` capsule branch, then the axial bounds rejection of
            // `CM_TestBoxInBrush` (the temp box brush has no non-axial sides).
            let (lo, hi) =
                et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, Some(sphere), false);
            if lo.x > box_maxs.x
                || lo.y > box_maxs.y
                || lo.z > box_maxs.z
                || hi.x < box_mins.x
                || hi.y < box_mins.y
                || hi.z < box_mins.z
            {
                return trace;
            }
            trace.start_solid = true;
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.contents = contents;
            trace.end_pos = start;
            return trace;
        }

        let tw =
            TraceWork::with_sphere(start_l, end_l, size_mins, size_maxs, contents, Some(sphere));
        let planes = temp_box_planes(box_mins, box_maxs);
        if let Some(plane) = sweep_convex_planes(&tw, &planes, contents, &mut trace) {
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist + plane.normal.dot(box_origin);
        }

        trace.end_pos = if trace.fraction == 1.0 {
            end
        } else {
            start + (end - start) * trace.fraction
        };
        trace
    }

    /// Sweep `[mins, maxs]` (as a capsule when `trace_capsule`, else as a box) from `start` to
    /// `end` against a temp *capsule* model (`CM_TempBoxModel(mins, maxs, qtrue)`, i.e. an
    /// `SVF_CAPSULE` entity) at `capsule_origin` with local bounds `[capsule_mins, capsule_maxs]`.
    ///
    /// Exact native Z-up port of the `CAPSULE_MODEL_HANDLE` paths of ET `CM_Trace`:
    /// `CM_TraceCapsuleThroughCapsule` / `CM_TestCapsuleInCapsule` for capsule traces and
    /// `CM_TraceBoundingBoxThroughCapsule` / `CM_TestBoundingBoxInCapsule` for box traces
    /// (including the reference's culling quirks). `box_contents` is the temp box brush
    /// contents used by the box-vs-capsule path (`CONTENTS_BODY` in the engine).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_capsule(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        capsule_origin: Vec3,
        capsule_mins: Vec3,
        capsule_maxs: Vec3,
        brush_mask: u32,
        box_contents: u32,
        trace_capsule: bool,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let start_l = start + offset - capsule_origin;
        let end_l = end + offset - capsule_origin;
        let position_test = start_l == end_l;
        let tracer = TraceSphere::from_symmetric_size(size_maxs);

        if trace_capsule {
            if position_test {
                test_capsule_in_capsule(start_l, &tracer, capsule_mins, capsule_maxs, &mut trace);
            } else {
                let (lo, hi) =
                    et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, Some(tracer), true);
                trace_capsule_through_capsule(
                    start_l,
                    end_l,
                    &tracer,
                    (lo, hi),
                    capsule_mins,
                    capsule_maxs,
                    capsule_origin,
                    &mut trace,
                );
            }
        } else if (box_contents & brush_mask) != 0 {
            if position_test {
                // `CM_TestBoundingBoxInCapsule`: the trace bounds (box branch, computed before
                // the start is shifted) are tested against a temp box of the tracer's own size;
                // the box brush has only axial sides, so nothing else is tested.
                let (lo, hi) =
                    et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, None, false);
                let outside = lo.x > size_maxs.x
                    || lo.y > size_maxs.y
                    || lo.z > size_maxs.z
                    || hi.x < size_mins.x
                    || hi.y < size_mins.y
                    || hi.z < size_mins.z;
                if !outside {
                    trace.start_solid = true;
                    trace.all_solid = true;
                    trace.fraction = 0.0;
                    trace.contents = box_contents;
                }
            } else {
                trace_bounding_box_through_capsule(
                    start_l,
                    end_l,
                    size_mins,
                    size_maxs,
                    capsule_mins,
                    capsule_maxs,
                    box_contents,
                    &mut trace,
                );
            }
        }

        trace.end_pos = if trace.fraction == 1.0 {
            end
        } else {
            start + (end - start) * trace.fraction
        };
        trace
    }

    // -----------------------------------------------------------------------
    // Internal BSP tree traversal & convex brush tests
    // -----------------------------------------------------------------------

    fn find_leaf(&self, point: Vec3) -> Option<usize> {
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return None;
        }

        let mut num: i32 = 0;
        for _ in 0..=self.nodes.len() {
            if num < 0 {
                let leaf_idx = (!num) as usize;
                return (leaf_idx < self.leaves.len()).then_some(leaf_idx);
            }
            let node = self.nodes.get(num as usize)?;
            let plane = self.planes.get(node.plane_num)?;
            let d = plane.signed_distance(point);
            num = if d < 0.0 {
                node.children[1]
            } else {
                node.children[0]
            };
        }

        None
    }

    #[inline]
    fn leaf_brush_slice(&self, leaf: &ClipLeaf) -> &[u32] {
        let start = leaf.first_brush as usize;
        let end = start + leaf.num_brushes as usize;
        &self.leaf_brushes[start..end]
    }

    #[inline]
    fn leaf_patch_slice(&self, leaf: &ClipLeaf) -> &[u32] {
        let start = leaf.first_patch as usize;
        let end = start + leaf.num_patches as usize;
        &self.leaf_patches[start..end]
    }

    fn leaf_point_contents(&self, leaf: &ClipLeaf, point: Vec3) -> u32 {
        let mut contents = 0_u32;
        for &raw_idx in self.leaf_brush_slice(leaf) {
            let brush_idx = raw_idx as usize;
            let Some(brush) = self.brushes.get(brush_idx) else {
                continue;
            };
            if brush.num_sides == 0 || brush.contents == 0 {
                continue;
            }
            if point.x < brush.mins.x
                || point.x > brush.maxs.x
                || point.y < brush.mins.y
                || point.y > brush.maxs.y
                || point.z < brush.mins.z
                || point.z > brush.maxs.z
            {
                continue;
            }

            let mut inside = true;
            let sides = &self.brush_sides[brush.first_side..brush.first_side + brush.num_sides];
            for side in sides {
                let Some(plane) = self.planes.get(side.plane_num) else {
                    inside = false;
                    break;
                };
                if plane.signed_distance(point) > 0.0 {
                    inside = false;
                    break;
                }
            }
            if inside {
                contents |= brush.contents;
            }
        }
        contents
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_through_tree(
        &self,
        num: i32,
        p1f: f32,
        p2f: f32,
        p1: Vec3,
        p2: Vec3,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
    ) {
        if trace.fraction <= p1f {
            return;
        }

        if num < 0 {
            let leaf_idx = (!num) as usize;
            if let Some(leaf) = self.leaves.get(leaf_idx) {
                self.trace_through_leaf(leaf, tw, trace, check_counts, checkcount);
            }
            return;
        }

        let Some(node) = self.nodes.get(num as usize) else {
            return;
        };
        let Some(plane) = self.planes.get(node.plane_num) else {
            return;
        };

        let (t1, t2, offset) = if plane.plane_type < 3 {
            let axis = plane.plane_type as usize;
            (
                p1[axis] - plane.dist,
                p2[axis] - plane.dist,
                tw.extents[axis],
            )
        } else {
            let d1 = plane.normal.dot(p1) - plane.dist;
            let d2 = plane.normal.dot(p2) - plane.dist;
            let off = if tw.is_point { 0.0 } else { tw.max_offset };
            (d1, d2, off)
        };

        // Entire segment lies strictly on one side of the splitting plane.
        if t1 >= offset + 1.0 && t2 >= offset + 1.0 {
            self.trace_through_tree(
                node.children[0],
                p1f,
                p2f,
                p1,
                p2,
                tw,
                trace,
                check_counts,
                checkcount,
            );
            return;
        }
        if t1 < -offset - 1.0 && t2 < -offset - 1.0 {
            self.trace_through_tree(
                node.children[1],
                p1f,
                p2f,
                p1,
                p2,
                tw,
                trace,
                check_counts,
                checkcount,
            );
            return;
        }

        // Put the crosspoint SURFACE_CLIP_EPSILON on the near side (`CM_TraceThroughTree`):
        // `frac` bounds the near-side recursion, `frac2` starts the far-side one.
        let (side, frac, frac2) = if t1 < t2 {
            let idist = 1.0 / (t1 - t2);
            (
                1_usize,
                (t1 - offset + SURFACE_CLIP_EPSILON) * idist,
                (t1 + offset + SURFACE_CLIP_EPSILON) * idist,
            )
        } else if t1 > t2 {
            let idist = 1.0 / (t1 - t2);
            (
                0_usize,
                (t1 + offset + SURFACE_CLIP_EPSILON) * idist,
                (t1 - offset - SURFACE_CLIP_EPSILON) * idist,
            )
        } else {
            (0_usize, 1.0, 0.0)
        };
        let frac = frac.clamp(0.0, 1.0);
        let frac2 = frac2.clamp(0.0, 1.0);

        let midf = p1f + (p2f - p1f) * frac;
        let mid = Vec3::new(
            p1.x + frac * (p2.x - p1.x),
            p1.y + frac * (p2.y - p1.y),
            p1.z + frac * (p2.z - p1.z),
        );
        self.trace_through_tree(
            node.children[side],
            p1f,
            midf,
            p1,
            mid,
            tw,
            trace,
            check_counts,
            checkcount,
        );

        let midf2 = p1f + (p2f - p1f) * frac2;
        let mid2 = Vec3::new(
            p1.x + frac2 * (p2.x - p1.x),
            p1.y + frac2 * (p2.y - p1.y),
            p1.z + frac2 * (p2.z - p1.z),
        );
        self.trace_through_tree(
            node.children[side ^ 1],
            midf2,
            p2f,
            mid2,
            p2,
            tw,
            trace,
            check_counts,
            checkcount,
        );
    }

    fn position_test_tree(
        &self,
        num: i32,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
    ) {
        if trace.all_solid {
            return;
        }

        if num < 0 {
            let leaf_idx = (!num) as usize;
            if let Some(leaf) = self.leaves.get(leaf_idx) {
                self.position_test_leaf(leaf, tw, trace, check_counts, checkcount);
            }
            return;
        }

        let Some(node) = self.nodes.get(num as usize) else {
            return;
        };
        let Some(plane) = self.planes.get(node.plane_num) else {
            return;
        };

        // `CM_PositionTest` gathers leaves with `BoxOnPlaneSide` on the box grown by 1 unit
        // per axis, i.e. a half-extent of `(extents + 1)·|n|` along the plane normal.
        let dist = plane.signed_distance(tw.start);
        let offset = if plane.plane_type < 3 {
            tw.extents[plane.plane_type as usize]
        } else {
            (tw.extents + Vec3::ONE).dot(plane.normal.abs()) - 1.0
        };

        if dist >= -offset - 1.0 {
            self.position_test_tree(node.children[0], tw, trace, check_counts, checkcount);
        }
        if !trace.all_solid && dist <= offset + 1.0 {
            self.position_test_tree(node.children[1], tw, trace, check_counts, checkcount);
        }
    }

    fn trace_through_leaf(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
    ) {
        for &raw_idx in self.leaf_brush_slice(leaf) {
            let brush_idx = raw_idx as usize;
            let Some(brush) = self.brushes.get(brush_idx) else {
                continue;
            };
            if (brush.contents & tw.brush_mask) == 0 {
                continue;
            }
            if !check_counts.mark_brush(brush_idx, checkcount) {
                continue;
            }
            self.trace_through_brush(brush, tw, trace);
            if trace.fraction == 0.0 {
                return;
            }
        }

        for &raw_idx in self.leaf_patch_slice(leaf) {
            let patch_idx = raw_idx as usize;
            let Some(patch) = self.patches.get(patch_idx) else {
                continue;
            };
            if (patch.contents & tw.brush_mask) == 0 {
                continue;
            }
            if !check_counts.mark_patch(patch_idx, checkcount) {
                continue;
            }
            patch.trace(tw, trace);
            if trace.fraction == 0.0 {
                return;
            }
        }
    }

    fn position_test_leaf(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
    ) {
        for &raw_idx in self.leaf_brush_slice(leaf) {
            let brush_idx = raw_idx as usize;
            let Some(brush) = self.brushes.get(brush_idx) else {
                continue;
            };
            if (brush.contents & tw.brush_mask) == 0 {
                continue;
            }
            if !check_counts.mark_brush(brush_idx, checkcount) {
                continue;
            }
            self.test_box_in_brush(brush, tw, trace);
            if trace.all_solid {
                return;
            }
        }

        for &raw_idx in self.leaf_patch_slice(leaf) {
            let patch_idx = raw_idx as usize;
            let Some(patch) = self.patches.get(patch_idx) else {
                continue;
            };
            if (patch.contents & tw.brush_mask) == 0 {
                continue;
            }
            if !check_counts.mark_patch(patch_idx, checkcount) {
                continue;
            }
            patch.position_test(tw, trace);
            if trace.all_solid {
                return;
            }
        }
    }

    /// Direct leaf sweep for `ClipModel::leaf` (inline brush models and degenerate node-less
    /// worldspawn), whose brush and patch slices are strictly unique by construction — avoiding
    /// TLS `RefCell` borrows and `brush_checkcounts` / `patch_checkcounts` writes.
    fn trace_through_leaf_unique(&self, leaf: &ClipLeaf, tw: &TraceWork, trace: &mut TraceResult) {
        for &raw_idx in self.leaf_brush_slice(leaf) {
            let Some(brush) = self.brushes.get(raw_idx as usize) else {
                continue;
            };
            if (brush.contents & tw.brush_mask) == 0 {
                continue;
            }
            self.trace_through_brush(brush, tw, trace);
            if trace.fraction == 0.0 {
                return;
            }
        }

        for &raw_idx in self.leaf_patch_slice(leaf) {
            let Some(patch) = self.patches.get(raw_idx as usize) else {
                continue;
            };
            if (patch.contents & tw.brush_mask) == 0 {
                continue;
            }
            patch.trace(tw, trace);
            if trace.fraction == 0.0 {
                return;
            }
        }
    }

    /// Direct leaf position test for `ClipModel::leaf`, whose brush and patch slices are strictly
    /// unique by construction — avoiding TLS `RefCell` borrows and checkcount writes.
    fn position_test_leaf_unique(&self, leaf: &ClipLeaf, tw: &TraceWork, trace: &mut TraceResult) {
        for &raw_idx in self.leaf_brush_slice(leaf) {
            let Some(brush) = self.brushes.get(raw_idx as usize) else {
                continue;
            };
            if (brush.contents & tw.brush_mask) == 0 {
                continue;
            }
            self.test_box_in_brush(brush, tw, trace);
            if trace.all_solid {
                return;
            }
        }

        for &raw_idx in self.leaf_patch_slice(leaf) {
            let Some(patch) = self.patches.get(raw_idx as usize) else {
                continue;
            };
            if (patch.contents & tw.brush_mask) == 0 {
                continue;
            }
            patch.position_test(tw, trace);
            if trace.all_solid {
                return;
            }
        }
    }

    fn test_box_in_brush(&self, brush: &ClipBrush, tw: &TraceWork, trace: &mut TraceResult) {
        if brush.num_sides == 0 {
            return;
        }
        if tw.bounds_maxs.x < brush.mins.x
            || tw.bounds_mins.x > brush.maxs.x
            || tw.bounds_maxs.y < brush.mins.y
            || tw.bounds_mins.y > brush.maxs.y
            || tw.bounds_maxs.z < brush.mins.z
            || tw.bounds_mins.z > brush.maxs.z
        {
            return;
        }

        let sides = &self.brush_sides[brush.first_side..brush.first_side + brush.num_sides];
        for side in sides {
            let Some(plane) = self.planes.get(side.plane_num) else {
                return;
            };
            // Box: expand by the corner offset; capsule: expand by the radius and test the
            // capsule end closest to the plane (`CM_TestBoxInBrush` sphere branch).
            let (dist, startp, _) = tw.clip_plane(plane);
            let d1 = startp.dot(plane.normal) - dist;
            if d1 > 0.0 {
                return;
            }
        }

        trace.start_solid = true;
        trace.all_solid = true;
        trace.fraction = 0.0;
        trace.contents = brush.contents;
    }

    fn trace_through_brush(&self, brush: &ClipBrush, tw: &TraceWork, trace: &mut TraceResult) {
        if brush.num_sides == 0 {
            return;
        }
        if tw.bounds_maxs.x < brush.mins.x
            || tw.bounds_mins.x > brush.maxs.x
            || tw.bounds_maxs.y < brush.mins.y
            || tw.bounds_mins.y > brush.maxs.y
            || tw.bounds_maxs.z < brush.mins.z
            || tw.bounds_mins.z > brush.maxs.z
        {
            return;
        }

        let mut enter_frac = -1.0_f32;
        let mut leave_frac = 1.0_f32;
        let mut clip_plane: Option<ClipPlane> = None;
        let mut hit_surface_flags = 0_u32;
        let mut getout = false;
        let mut startout = false;

        let sides = &self.brush_sides[brush.first_side..brush.first_side + brush.num_sides];
        for side in sides {
            let Some(plane) = self.planes.get(side.plane_num) else {
                return;
            };

            // Expand brush plane outward by the box's half-extents along this normal, or by the
            // capsule radius with the closest capsule end (`CM_TraceThroughBrush` sphere branch).
            let (dist, startp, endp) = tw.clip_plane(plane);
            let d1 = startp.dot(plane.normal) - dist;
            let d2 = endp.dot(plane.normal) - dist;

            if d2 > 0.0 {
                getout = true;
            }
            if d1 > 0.0 {
                startout = true;
            }

            // Completely in front of face -> no intersection with the entire brush.
            if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
                return;
            }

            // Completely behind plane -> doesn't clip this trace.
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }

            if d1 > d2 {
                // Entering brush.
                let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                if f > enter_frac {
                    enter_frac = f;
                    clip_plane = Some(*plane);
                    hit_surface_flags = side.surface_flags;
                }
            } else {
                // Leaving brush.
                let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                if f < leave_frac {
                    leave_frac = f;
                }
            }
        }

        // ET `CM_TraceThroughBrush` reports no contents for a sweep that starts inside a brush
        // (only an entering hit or a position test does); an earlier hit's contents survive.
        if !startout {
            trace.start_solid = true;
            if !getout {
                trace.all_solid = true;
                trace.fraction = 0.0;
            }
            return;
        }

        if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
            trace.fraction = enter_frac.max(0.0);
            if let Some(plane) = clip_plane {
                trace.plane_normal = plane.normal;
                trace.plane_dist = plane.dist;
            }
            trace.surface_flags = hit_surface_flags;
            trace.contents = brush.contents;
        }
    }
}

/// Tighten axial AABB bounds from any axial planes present on a convex brush.
///
/// Half-spaces or non-axial synthetic brushes retain `±INFINITY` on unbounded axes so
/// broadphase checks remain exact and never falsely cull valid collisions.
fn compute_brush_axial_bounds(sides: &[ClipBrushSide], planes: &[ClipPlane]) -> (Vec3, Vec3) {
    let mut mins = Vec3::splat(f32::NEG_INFINITY);
    let mut maxs = Vec3::splat(f32::INFINITY);

    for side in sides {
        let Some(plane) = planes.get(side.plane_num) else {
            continue;
        };
        if plane.normal == Vec3::X {
            maxs.x = maxs.x.min(plane.dist);
        } else if plane.normal == -Vec3::X {
            mins.x = mins.x.max(-plane.dist);
        } else if plane.normal == Vec3::Y {
            maxs.y = maxs.y.min(plane.dist);
        } else if plane.normal == -Vec3::Y {
            mins.y = mins.y.max(-plane.dist);
        } else if plane.normal == Vec3::Z {
            maxs.z = maxs.z.min(plane.dist);
        } else if plane.normal == -Vec3::Z {
            mins.z = mins.z.max(-plane.dist);
        }
    }

    (mins, maxs)
}

// ---------------------------------------------------------------------------
// Capsule helpers (ET `cm_trace.c`)
// ---------------------------------------------------------------------------

/// The 6 sides of the temp box brush in `CM_InitBoxHull` order (`+X, -X, +Y, -Y, +Z, -Z`).
fn temp_box_planes(mins: Vec3, maxs: Vec3) -> [ClipPlane; 6] {
    [
        ClipPlane::new(Vec3::X, maxs.x),
        ClipPlane::new(-Vec3::X, -mins.x),
        ClipPlane::new(Vec3::Y, maxs.y),
        ClipPlane::new(-Vec3::Y, -mins.y),
        ClipPlane::new(Vec3::Z, maxs.z),
        ClipPlane::new(-Vec3::Z, -mins.z),
    ]
}

/// `CM_TraceThroughBrush` against an explicit convex plane set (box or capsule per `tw`).
///
/// Returns the clip plane when the trace fraction was lowered.
fn sweep_convex_planes(
    tw: &TraceWork,
    planes: &[ClipPlane],
    contents: u32,
    trace: &mut TraceResult,
) -> Option<ClipPlane> {
    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut getout = false;
    let mut startout = false;

    for plane in planes {
        let (dist, startp, endp) = tw.clip_plane(plane);
        let d1 = startp.dot(plane.normal) - dist;
        let d2 = endp.dot(plane.normal) - dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return None;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }
        if d1 > d2 {
            let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f > enter_frac {
                enter_frac = f;
                clip_plane = Some(*plane);
            }
        } else {
            let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
            if f < leave_frac {
                leave_frac = f;
            }
        }
    }

    if !startout {
        trace.start_solid = true;
        if !getout {
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.contents = contents;
        }
        return None;
    }

    if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
        trace.fraction = enter_frac.max(0.0);
        trace.surface_flags = 0;
        trace.contents = contents;
        return clip_plane;
    }
    None
}

/// `CM_CalcTraceBounds` at `trace.fraction == 1` (`tw->dir = end - start`; zero for position
/// tests, where `tw->dir` stays cleared).
fn et_calc_trace_bounds(
    start: Vec3,
    end: Vec3,
    size_mins: Vec3,
    size_maxs: Vec3,
    sphere: Option<TraceSphere>,
    expand: bool,
) -> (Vec3, Vec3) {
    let dir = if start == end {
        Vec3::ZERO
    } else {
        end - start
    };
    let axis = |s: f32, e: f32, d: f32, smin: f32, smax: f32, off: f32| -> (f32, f32) {
        // `start + trace.fraction * dir` with `fraction == 1`.
        let moved = s + d;
        if let Some(sp) = sphere {
            let off = off.abs();
            if s < e {
                (s - off - sp.radius, moved + off + sp.radius)
            } else {
                (moved - off - sp.radius, s + off + sp.radius)
            }
        } else if s < e {
            (s + smin, moved + smax)
        } else {
            (moved + smin, s + smax)
        }
    };
    let off = sphere.map_or(Vec3::ZERO, |sp| sp.offset);
    let (lx, hx) = axis(start.x, end.x, dir.x, size_mins.x, size_maxs.x, off.x);
    let (ly, hy) = axis(start.y, end.y, dir.y, size_mins.y, size_maxs.y, off.y);
    let (lz, hz) = axis(start.z, end.z, dir.z, size_mins.z, size_maxs.z, off.z);
    let mut lo = Vec3::new(lx, ly, lz);
    let mut hi = Vec3::new(hx, hy, hz);
    if expand {
        lo -= Vec3::splat(1.0);
        hi += Vec3::splat(1.0);
    }
    (lo, hi)
}

/// `vec3_norm`: normalize in place (unless zero length) and return the original length.
fn vec3_norm(v: &mut Vec3) -> f32 {
    let length = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if length != 0.0 {
        let ilength = 1.0 / length;
        *v *= ilength;
    }
    length
}

/// `SquareRootFloat`: `number * Q_rsqrt(number)` with two Newton iterations.
fn square_root_float(number: f32) -> f32 {
    const F: f32 = 1.5;
    let x = number * 0.5;
    let i = 0x5f37_59df_i32.wrapping_sub((number.to_bits() as i32) >> 1);
    let mut y = f32::from_bits(i as u32);
    y *= F - (x * y * y);
    y *= F - (x * y * y);
    number * y
}

/// `CM_DistanceFromLineSquared`: squared distance from `p` to the segment `[lp1, lp2]`
/// (`dir` is the normalized segment direction).
fn distance_from_line_squared(p: Vec3, lp1: Vec3, lp2: Vec3, dir: Vec3) -> f32 {
    // CM_ProjectPointOntoVector
    let proj = lp1 + dir * (p - lp1).dot(dir);
    let axes = [
        (proj.x, lp1.x, lp2.x),
        (proj.y, lp1.y, lp2.y),
        (proj.z, lp1.z, lp2.z),
    ];
    for (pj, a, b) in axes {
        // The projection lies outside the segment on this axis: use the nearest end point.
        if (pj > a && pj > b) || (pj < a && pj < b) {
            let t = if (pj - a).abs() < (pj - b).abs() {
                p - lp1
            } else {
                p - lp2
            };
            return t.length_squared();
        }
    }
    (p - proj).length_squared()
}

/// `CM_TraceThroughSphere`: first intersection of the segment `start -> end` with the sphere at
/// `origin` (model-local); the hit plane distance is converted with `model_origin`.
fn trace_through_sphere(
    trace: &mut TraceResult,
    model_origin: Vec3,
    origin: Vec3,
    radius: f32,
    start: Vec3,
    end: Vec3,
) {
    let r2 = radius * radius;

    // If inside the sphere.
    if (start - origin).length_squared() < r2 {
        trace.fraction = 0.0;
        trace.start_solid = true;
        if (end - origin).length_squared() < r2 {
            trace.all_solid = true;
        }
        return;
    }

    let mut dir = end - start;
    let length = vec3_norm(&mut dir);

    let l1 = distance_from_line_squared(origin, start, end, dir);
    let l2 = (end - origin).length_squared();
    // No intersection with the sphere and the end point is at least an epsilon away.
    let re = radius + SURFACE_CLIP_EPSILON;
    if l1 >= r2 && l2 > re * re {
        return;
    }

    let v1 = start - origin;
    let b = 2.0 * (dir.x * v1.x + dir.y * v1.y + dir.z * v1.z);
    let rr = radius + RADIUS_EPSILON;
    let c = v1.x * v1.x + v1.y * v1.y + v1.z * v1.z - rr * rr;

    let d = b * b - 4.0 * c;
    if d > 0.0 {
        let sqrtd = square_root_float(d);
        let mut fraction = (-b - sqrtd) * 0.5;
        if fraction < 0.0 {
            fraction = 0.0;
        } else {
            fraction /= length;
        }
        if fraction < trace.fraction {
            trace.fraction = fraction;
            let mut intersection = start + (end - start) * fraction;
            let scale = 1.0 / rr;
            let normal = (intersection - origin) * scale;
            trace.plane_normal = normal;
            intersection += model_origin;
            trace.plane_dist = normal.dot(intersection);
            trace.contents = CONTENTS_BODY;
        }
    }
}

/// `CM_TraceThroughVerticalCylinder`: first intersection of the segment with the vertical
/// cylinder at `origin` extending `half_height` above and below it (model-local).
#[allow(clippy::too_many_arguments)]
fn trace_through_vertical_cylinder(
    trace: &mut TraceResult,
    model_origin: Vec3,
    origin: Vec3,
    radius: f32,
    half_height: f32,
    start: Vec3,
    end: Vec3,
) {
    let r2 = radius * radius;
    let start2d = Vec3::new(start.x, start.y, 0.0);
    let end2d = Vec3::new(end.x, end.y, 0.0);
    let org2d = Vec3::new(origin.x, origin.y, 0.0);

    // If between lower and upper cylinder bounds.
    if start.z <= origin.z + half_height && start.z >= origin.z - half_height {
        // If inside the cylinder.
        if (start2d - org2d).length_squared() < r2 {
            trace.fraction = 0.0;
            trace.start_solid = true;
            if (end2d - org2d).length_squared() < r2 {
                trace.all_solid = true;
            }
            return;
        }
    }

    let mut dir = end2d - start2d;
    let length = vec3_norm(&mut dir);

    let l1 = distance_from_line_squared(org2d, start2d, end2d, dir);
    let l2 = (end2d - org2d).length_squared();
    let re = radius + SURFACE_CLIP_EPSILON;
    if l1 >= r2 && l2 > re * re {
        return;
    }

    let v1 = start - origin;
    let b = 2.0 * (v1.x * dir.x + v1.y * dir.y);
    let rr = radius + RADIUS_EPSILON;
    let c = v1.x * v1.x + v1.y * v1.y - rr * rr;

    let d = b * b - 4.0 * c;
    if d > 0.0 {
        let sqrtd = square_root_float(d);
        let mut fraction = (-b - sqrtd) * 0.5;
        if fraction < 0.0 {
            fraction = 0.0;
        } else {
            fraction /= length;
        }
        if fraction < trace.fraction {
            let mut intersection = start + (end - start) * fraction;
            // If the intersection is between the cylinder lower and upper bound.
            if intersection.z <= origin.z + half_height && intersection.z >= origin.z - half_height
            {
                trace.fraction = fraction;
                let mut radial = intersection - origin;
                radial.z = 0.0;
                let scale = 1.0 / rr;
                let normal = radial * scale;
                trace.plane_normal = normal;
                intersection += model_origin;
                trace.plane_dist = normal.dot(intersection);
                trace.contents = CONTENTS_BODY;
            }
        }
    }
}

/// Upright capsule `(centre, radius, half_height, offs)` fitted to the temp capsule model bounds
/// (`radius = min(halfwidth, halfheight)`, sphere centres at `centre.z ± offs`).
fn capsule_model_shape(mins: Vec3, maxs: Vec3) -> (Vec3, f32, f32, f32) {
    let offset = (mins + maxs) * 0.5;
    let sym_maxs = maxs - offset;
    let half_width = sym_maxs.x;
    let half_height = sym_maxs.z;
    let radius = if half_width > half_height {
        half_height
    } else {
        half_width
    };
    (offset, radius, half_height, half_height - radius)
}

/// `CM_TraceCapsuleThroughCapsule` (not rotated). `bounds` are the expanded capsule trace bounds.
#[allow(clippy::too_many_arguments)]
fn trace_capsule_through_capsule(
    start: Vec3,
    end: Vec3,
    sphere: &TraceSphere,
    bounds: (Vec3, Vec3),
    mins: Vec3,
    maxs: Vec3,
    model_origin: Vec3,
    trace: &mut TraceResult,
) {
    let (lo, hi) = bounds;
    // Test trace bounds vs. capsule bounds.
    if lo.x > maxs.x + RADIUS_EPSILON
        || lo.y > maxs.y + RADIUS_EPSILON
        || lo.z > maxs.z + RADIUS_EPSILON
        || hi.x < mins.x - RADIUS_EPSILON
        || hi.y < mins.y - RADIUS_EPSILON
        || hi.z < mins.z - RADIUS_EPSILON
    {
        return;
    }

    // Top and bottom origin of each sphere at start and end of the trace.
    let starttop = start + sphere.offset;
    let startbottom = start - sphere.offset;
    let endtop = end + sphere.offset;
    let endbottom = end - sphere.offset;

    // Top and bottom of the capsule spheres to collide with.
    let (offset, model_radius, half_height, offs) = capsule_model_shape(mins, maxs);
    let mut top = offset;
    top.z += offs;
    let mut bottom = offset;
    bottom.z -= offs;
    // Expand radius of spheres.
    let radius = model_radius + sphere.radius;

    // If there is horizontal movement.
    if start.x != end.x || start.y != end.y {
        // Height of the expanded cylinder is the height of both cylinders minus the radius of
        // both spheres.
        let h = half_height + sphere.half_height - radius;
        if h > 0.0 {
            trace_through_vertical_cylinder(trace, model_origin, offset, radius, h, start, end);
        }
    }
    // Test for collision between the spheres.
    trace_through_sphere(trace, model_origin, top, radius, startbottom, endbottom);
    trace_through_sphere(trace, model_origin, bottom, radius, starttop, endtop);
}

/// `CM_TestCapsuleInCapsule`.
fn test_capsule_in_capsule(
    start: Vec3,
    sphere: &TraceSphere,
    mins: Vec3,
    maxs: Vec3,
    trace: &mut TraceResult,
) {
    let mut top = start + sphere.offset;
    let bottom = start - sphere.offset;
    let (offset, radius, _half_height, offs) = capsule_model_shape(mins, maxs);

    let sum = sphere.radius + radius;
    let r = sum * sum;
    let mut solid = false;

    // Check if any of the spheres overlap.
    let mut p1 = offset;
    p1.z += offs;
    if (p1 - top).length_squared() < r {
        solid = true;
    }
    if (p1 - bottom).length_squared() < r {
        solid = true;
    }
    let mut p2 = offset;
    p2.z -= offs;
    if (p2 - top).length_squared() < r {
        solid = true;
    }
    if (p2 - bottom).length_squared() < r {
        solid = true;
    }
    // If between cylinder up and lower bounds (reference condition kept verbatim).
    if (top.z >= p1.z && top.z <= p2.z) || (bottom.z >= p1.z && bottom.z <= p2.z) {
        // 2d coordinates
        top.z = 0.0;
        p1.z = 0.0;
        // If the cylinders overlap.
        if (top - p1).length_squared() < r {
            solid = true;
        }
    }

    if solid {
        trace.start_solid = true;
        trace.all_solid = true;
        trace.fraction = 0.0;
    }
}

/// `MakeNormalVectors`: two unit vectors perpendicular to `forward` (and each other).
fn make_normal_vectors(forward: Vec3) -> (Vec3, Vec3) {
    // This rotate and negate guarantees a vector not colinear with the original.
    let mut right = Vec3::new(forward.z, -forward.x, forward.y);
    let d = right.dot(forward);
    right += forward * -d;
    vec3_norm(&mut right);
    let up = right.cross(forward);
    (right, up)
}

/// `CM_BoxDistanceFromPlane`.
fn box_distance_from_plane(center: Vec3, extents: Vec3, normal: Vec3, dist: f32) -> f32 {
    let d1 = center.dot(normal) - dist;
    let d2 =
        (extents.x * normal.x).abs() + (extents.y * normal.y).abs() + (extents.z * normal.z).abs();
    if d1 - d2 > 0.0 {
        return d1 - d2;
    }
    if d1 + d2 < 0.0 {
        return d1 + d2;
    }
    0.0
}

/// `CM_TraceBoundingBoxThroughCapsule`, including `CM_TraceThroughLeaf`'s `cm_optimize`
/// culling (`CM_TraceThroughBounds`) which uses the trace bounds/planes computed *before* the
/// start/end are shifted to the capsule centre, exactly as the reference does.
#[allow(clippy::too_many_arguments)]
fn trace_bounding_box_through_capsule(
    start: Vec3,
    end: Vec3,
    size_mins: Vec3,
    size_maxs: Vec3,
    capsule_mins: Vec3,
    capsule_maxs: Vec3,
    box_contents: u32,
    trace: &mut TraceResult,
) {
    // Trace work state as set up by `CM_Trace` for the (box) tracer.
    let (lo, hi) = et_calc_trace_bounds(start, end, size_mins, size_maxs, None, true);
    let mut dir = end - start;
    vec3_norm(&mut dir);
    let (n1, n2) = make_normal_vectors(dir);
    let dist1 = n1.dot(start);
    let dist2 = n2.dot(start);
    let (trace_dist1, trace_dist2) = if size_mins == Vec3::ZERO {
        (1.0_f32, 1.0_f32)
    } else {
        let mut t1 = 0.0_f32;
        let mut t2 = 0.0_f32;
        for bits in 0..8_usize {
            let corner = Vec3::new(
                if (bits & 1) != 0 {
                    size_maxs.x
                } else {
                    size_mins.x
                },
                if (bits & 2) != 0 {
                    size_maxs.y
                } else {
                    size_mins.y
                },
                if (bits & 4) != 0 {
                    size_maxs.z
                } else {
                    size_mins.z
                },
            );
            t1 = t1.max((n1.dot(corner) - dist1).abs());
            t2 = t2.max((n2.dot(corner) - dist2).abs());
        }
        (t1 + 1.0, t2 + 1.0)
    };

    // Replace the bounding box with the capsule (centred) and the capsule with a temp box of
    // the tracer's size.
    let offset = (capsule_mins + capsule_maxs) * 0.5;
    let sphere = TraceSphere::from_symmetric_size(capsule_maxs - offset);
    let s = start - offset;
    let e = end - offset;

    // `CM_TraceThroughBounds(tw, box_brush->bounds)`.
    let (bmins, bmaxs) = (size_mins, size_maxs);
    if bmins.x > hi.x
        || bmaxs.x < lo.x
        || bmins.y > hi.y
        || bmaxs.y < lo.y
        || bmins.z > hi.z
        || bmaxs.z < lo.z
    {
        return;
    }
    let center = (bmins + bmaxs) * 0.5;
    let extents = bmaxs - center;
    if box_distance_from_plane(center, extents, n1, dist1).abs() > trace_dist1 {
        return;
    }
    if box_distance_from_plane(center, extents, n2, dist2).abs() > trace_dist2 {
        return;
    }

    let tw = TraceWork::with_sphere(s, e, size_mins, size_maxs, box_contents, Some(sphere));
    let planes = temp_box_planes(size_mins, size_maxs);
    if let Some(plane) = sweep_convex_planes(&tw, &planes, box_contents, trace) {
        // The reference keeps the temp box plane in its local frame.
        trace.plane_normal = plane.normal;
        trace.plane_dist = plane.dist;
    }
}

/// `cl_optimizedPatchServer` (ET:Legacy `CL_SystemInfoChanged`): a client assumes the
/// vanilla 2.60b patch-plane optimization unless the server's `CS_SYSTEMINFO` carries
/// `cm_optimizePatchPlanes 0` (ET:Legacy servers always send the key). `systeminfo` is the
/// raw `\key\value` info string.
#[must_use]
pub fn vanilla_patch_planes_for_server(systeminfo: &str) -> bool {
    let mut parts = systeminfo
        .strip_prefix('\\')
        .unwrap_or(systeminfo)
        .split('\\');
    while let (Some(key), Some(value)) = (parts.next(), parts.next()) {
        if key.eq_ignore_ascii_case("cm_optimizePatchPlanes") {
            return value.trim().parse::<i32>().unwrap_or(0) != 0;
        }
    }
    true
}

/// Compute id Tech 3 `(forward, right, up)` unit basis vectors from Euler `angles_deg`
/// (`[pitch, yaw, roll]` in degrees) in native right-handed Z-up coordinates.
///
/// Exact port of `AngleVectors` in `q_math.c`:
/// - `angles_deg.x` = pitch (positive looks down, tilting `+X` toward `-Z`)
/// - `angles_deg.y` = yaw (positive turns left/CCW around `+Z`, tilting `+X` toward `+Y`)
/// - `angles_deg.z` = roll (positive rolls clockwise around `+X`, tilting right `-Y` toward `-Z`)
#[must_use]
pub fn angle_vectors(angles_deg: Vec3) -> (Vec3, Vec3, Vec3) {
    // `angle = (float)((double)a * (M_TAU_F / 360)); s = (float)sin((double)angle)`.
    const K: f32 = std::f32::consts::TAU / 360.0;
    let sc = |a: f32| {
        let angle = f64::from(a * K);
        (angle.sin() as f32, angle.cos() as f32)
    };
    let (sp, cp) = sc(angles_deg.x);
    let (sy, cy) = sc(angles_deg.y);
    let (sr, cr) = sc(angles_deg.z);

    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let right = Vec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);

    (forward, right, up)
}
