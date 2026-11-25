//! Exact native Z-up id Tech 3 / W:ET BSP ClipMap (`CM_BoxTrace`, `CM_TransformedBoxTrace`,
//! `CM_PointContents`, `CM_TempBoxModel`).

use etgold_bsp::{BspMap, FaceType};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::contents::{ENTITYNUM_NONE, ENTITYNUM_WORLD, SURF_NONSOLID, SURFACE_CLIP_EPSILON};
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

/// Leaf node referencing brush and patch indices.
#[derive(Debug, Clone, Default)]
struct ClipLeaf {
    cluster: i32,
    area: i32,
    brushes: Vec<usize>,
    patches: Vec<usize>,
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
#[derive(Debug, Clone)]
struct ClipModel {
    mins: Vec3,
    maxs: Vec3,
    leaf: ClipLeaf,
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
}

impl TraceWork {
    fn new(start: Vec3, end: Vec3, size_mins: Vec3, size_maxs: Vec3, brush_mask: u32) -> Self {
        let is_point = size_mins == Vec3::ZERO && size_maxs == Vec3::ZERO;
        let extents = Vec3::new(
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

        let bounds_mins = start.min(end) + size_mins - Vec3::splat(1.0);
        let bounds_maxs = start.max(end) + size_maxs + Vec3::splat(1.0);

        Self {
            start,
            end,
            extents,
            bounds_mins,
            bounds_maxs,
            offsets,
            is_point,
            brush_mask,
        }
    }

    #[inline]
    pub(crate) fn offset_for_plane(&self, plane: &ClipPlane) -> Vec3 {
        self.offsets[(plane.signbits & 7) as usize]
    }
}

/// Small inline deduplication set avoiding per-trace heap allocations for typical traces.
struct VisitedSet {
    inline: [u32; 32],
    len: usize,
    overflow: Vec<u32>,
}

impl VisitedSet {
    #[inline]
    fn new() -> Self {
        Self {
            inline: [0; 32],
            len: 0,
            overflow: Vec::new(),
        }
    }

    /// Insert `id`; returns `true` if newly inserted, `false` if already visited.
    #[inline]
    fn insert(&mut self, id: usize) -> bool {
        let key = id as u32;
        for &existing in &self.inline[..self.len] {
            if existing == key {
                return false;
            }
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = key;
            self.len += 1;
            return true;
        }
        if self.overflow.contains(&key) {
            return false;
        }
        self.overflow.push(key);
        true
    }
}

/// Native Z-up BSP collision map built from an [`etgold_bsp::BspMap`].
///
/// All query methods take `&self` and are safe to share across threads.
#[derive(Debug, Clone)]
pub struct ClipMap {
    planes: Vec<ClipPlane>,
    nodes: Vec<ClipNode>,
    leaves: Vec<ClipLeaf>,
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
                let first_side = usize::try_from(b.first_side).unwrap_or(0);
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

        // Generate PatchCollide facets for every solid FaceType::Patch surface and map face -> patch index.
        let mut patches = Vec::new();
        let mut face_to_patch: Vec<Option<usize>> = vec![None; bsp.faces.len()];
        let subdivisions = patch_subdivisions.max(1);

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
            if contents == 0 || (surface_flags & SURF_NONSOLID) != 0 {
                continue;
            }

            if let Ok(mesh) = bsp.tessellate_face(face_idx, subdivisions) {
                let positions: Vec<Vec3> = mesh.vertices.iter().map(|v| v.position).collect();
                if let Some(patch) = PatchCollide::from_indexed_triangles(
                    &positions,
                    &mesh.indices,
                    contents,
                    surface_flags,
                ) {
                    let patch_idx = patches.len();
                    patches.push(patch);
                    face_to_patch[face_idx] = Some(patch_idx);
                }
            }
        }

        // Populate BSP leaves with their referenced brushes and patches.
        let leaves: Vec<ClipLeaf> = bsp
            .leaves
            .iter()
            .map(|leaf| {
                let mut leaf_brushes = Vec::new();
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_brush),
                    usize::try_from(leaf.num_leaf_brushes),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_brushes.len());
                    for &raw_idx in &bsp.leaf_brushes[first..end] {
                        if let Ok(idx) = usize::try_from(raw_idx)
                            && idx < brushes.len()
                        {
                            leaf_brushes.push(idx);
                        }
                    }
                }

                let mut leaf_patches = Vec::new();
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_face),
                    usize::try_from(leaf.num_leaf_faces),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_faces.len());
                    for &raw_face in &bsp.leaf_faces[first..end] {
                        if let Ok(face_idx) = usize::try_from(raw_face)
                            && let Some(Some(patch_idx)) = face_to_patch.get(face_idx)
                        {
                            leaf_patches.push(*patch_idx);
                        }
                    }
                }

                ClipLeaf {
                    cluster: leaf.cluster,
                    area: leaf.area,
                    brushes: leaf_brushes,
                    patches: leaf_patches,
                }
            })
            .collect();

        // Populate worldspawn (*0) and inline brush models (*1, *2, ...).
        let models: Vec<ClipModel> = bsp
            .models
            .iter()
            .map(|m| {
                let mut model_brushes = Vec::new();
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(m.first_brush),
                    usize::try_from(m.num_brushes),
                ) {
                    let end = first.saturating_add(count).min(brushes.len());
                    model_brushes.extend(first..end);
                }

                let mut model_patches = Vec::new();
                if let (Ok(first), Ok(count)) =
                    (usize::try_from(m.first_face), usize::try_from(m.num_faces))
                {
                    let end = first.saturating_add(count).min(face_to_patch.len());
                    for slot in &face_to_patch[first..end] {
                        if let Some(patch_idx) = *slot {
                            model_patches.push(patch_idx);
                        }
                    }
                }

                ClipModel {
                    mins: m.mins,
                    maxs: m.maxs,
                    leaf: ClipLeaf {
                        cluster: -1,
                        area: -1,
                        brushes: model_brushes,
                        patches: model_patches,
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
        let mut trace = TraceResult::clear(end);
        if brush_mask == 0 {
            return trace;
        }

        // Symmetrize the bounding box around its center, shifting start/end by the offset.
        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw_start = start + offset;
        let tw_end = end + offset;
        let tw = TraceWork::new(tw_start, tw_end, size_mins, size_maxs, brush_mask);

        let mut visited_brushes = VisitedSet::new();
        let mut visited_patches = VisitedSet::new();
        let is_position_test = start == end;

        if model_idx > 0 {
            if let Some(model) = self.models.get(model_idx) {
                if is_position_test {
                    self.position_test_leaf(
                        &model.leaf,
                        &tw,
                        &mut trace,
                        &mut visited_brushes,
                        &mut visited_patches,
                    );
                } else {
                    self.trace_through_leaf(
                        &model.leaf,
                        &tw,
                        &mut trace,
                        &mut visited_brushes,
                        &mut visited_patches,
                    );
                }
            }
        } else if !self.nodes.is_empty() {
            if is_position_test {
                self.position_test_tree(
                    0,
                    &tw,
                    &mut trace,
                    &mut visited_brushes,
                    &mut visited_patches,
                );
            } else {
                self.trace_through_tree(
                    0,
                    0.0,
                    1.0,
                    tw.start,
                    tw.end,
                    &tw,
                    &mut trace,
                    &mut visited_brushes,
                    &mut visited_patches,
                );
            }
        } else if let Some(model0) = self.models.first() {
            // Fallback for degenerate maps without BSP nodes.
            if is_position_test {
                self.position_test_leaf(
                    &model0.leaf,
                    &tw,
                    &mut trace,
                    &mut visited_brushes,
                    &mut visited_patches,
                );
            } else {
                self.trace_through_leaf(
                    &model0.leaf,
                    &tw,
                    &mut trace,
                    &mut visited_brushes,
                    &mut visited_patches,
                );
            }
        }

        if trace.fraction == 1.0 {
            trace.end_pos = end;
            if trace.start_solid {
                trace.entity_num = ENTITYNUM_WORLD;
            }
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
        // Shift into symmetric box space around the model's world origin.
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;

        let rel_start = start + offset - origin;
        let rel_end = end + offset - origin;

        let rotated = angles_deg != Vec3::ZERO;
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

        let mut trace = self.box_trace(start_l, end_l, sym_mins, sym_maxs, model_idx, brush_mask);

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

    fn leaf_point_contents(&self, leaf: &ClipLeaf, point: Vec3) -> u32 {
        let mut contents = 0_u32;
        for &brush_idx in &leaf.brushes {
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
        visited_brushes: &mut VisitedSet,
        visited_patches: &mut VisitedSet,
    ) {
        if trace.fraction <= p1f {
            return;
        }

        if num < 0 {
            let leaf_idx = (!num) as usize;
            if let Some(leaf) = self.leaves.get(leaf_idx) {
                self.trace_through_leaf(leaf, tw, trace, visited_brushes, visited_patches);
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
            let off = if tw.is_point {
                0.0
            } else {
                tw.extents.dot(plane.normal.abs())
            };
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
                visited_brushes,
                visited_patches,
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
                visited_brushes,
                visited_patches,
            );
            return;
        }

        // Segment straddles the splitting plane: visit the near side first, then far side.
        let (side, frac, frac2) = if t1 < t2 {
            let idist = 1.0 / (t1 - t2);
            (
                1_usize,
                ((t1 + offset + SURFACE_CLIP_EPSILON) * idist).clamp(0.0, 1.0),
                ((t1 - offset - SURFACE_CLIP_EPSILON) * idist).clamp(0.0, 1.0),
            )
        } else if t1 > t2 {
            let idist = 1.0 / (t1 - t2);
            (
                0_usize,
                ((t1 - offset - SURFACE_CLIP_EPSILON) * idist).clamp(0.0, 1.0),
                ((t1 + offset + SURFACE_CLIP_EPSILON) * idist).clamp(0.0, 1.0),
            )
        } else {
            (0_usize, 0.0, 1.0)
        };

        let midf = p1f + (p2f - p1f) * frac2;
        let mid = p1 + (p2 - p1) * frac2;
        self.trace_through_tree(
            node.children[side],
            p1f,
            midf,
            p1,
            mid,
            tw,
            trace,
            visited_brushes,
            visited_patches,
        );

        let midf2 = p1f + (p2f - p1f) * frac;
        let mid2 = p1 + (p2 - p1) * frac;
        self.trace_through_tree(
            node.children[side ^ 1],
            midf2,
            p2f,
            mid2,
            p2,
            tw,
            trace,
            visited_brushes,
            visited_patches,
        );
    }

    fn position_test_tree(
        &self,
        num: i32,
        tw: &TraceWork,
        trace: &mut TraceResult,
        visited_brushes: &mut VisitedSet,
        visited_patches: &mut VisitedSet,
    ) {
        if trace.all_solid {
            return;
        }

        if num < 0 {
            let leaf_idx = (!num) as usize;
            if let Some(leaf) = self.leaves.get(leaf_idx) {
                self.position_test_leaf(leaf, tw, trace, visited_brushes, visited_patches);
            }
            return;
        }

        let Some(node) = self.nodes.get(num as usize) else {
            return;
        };
        let Some(plane) = self.planes.get(node.plane_num) else {
            return;
        };

        let dist = plane.signed_distance(tw.start);
        let offset = if plane.plane_type < 3 {
            tw.extents[plane.plane_type as usize]
        } else {
            tw.extents.dot(plane.normal.abs())
        };

        if dist >= -offset - 1.0 {
            self.position_test_tree(
                node.children[0],
                tw,
                trace,
                visited_brushes,
                visited_patches,
            );
        }
        if !trace.all_solid && dist <= offset + 1.0 {
            self.position_test_tree(
                node.children[1],
                tw,
                trace,
                visited_brushes,
                visited_patches,
            );
        }
    }

    fn trace_through_leaf(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
        visited_brushes: &mut VisitedSet,
        visited_patches: &mut VisitedSet,
    ) {
        for &brush_idx in &leaf.brushes {
            if !visited_brushes.insert(brush_idx) {
                continue;
            }
            let Some(brush) = self.brushes.get(brush_idx) else {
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

        for &patch_idx in &leaf.patches {
            if !visited_patches.insert(patch_idx) {
                continue;
            }
            let Some(patch) = self.patches.get(patch_idx) else {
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

    fn position_test_leaf(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
        visited_brushes: &mut VisitedSet,
        visited_patches: &mut VisitedSet,
    ) {
        for &brush_idx in &leaf.brushes {
            if !visited_brushes.insert(brush_idx) {
                continue;
            }
            let Some(brush) = self.brushes.get(brush_idx) else {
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

        for &patch_idx in &leaf.patches {
            if !visited_patches.insert(patch_idx) {
                continue;
            }
            let Some(patch) = self.patches.get(patch_idx) else {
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
            let dist = plane.dist - tw.offset_for_plane(plane).dot(plane.normal);
            let d1 = tw.start.dot(plane.normal) - dist;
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

            // Expand brush plane outward by the box's half-extents along this normal.
            let dist = plane.dist - tw.offset_for_plane(plane).dot(plane.normal);
            let d1 = tw.start.dot(plane.normal) - dist;
            let d2 = tw.end.dot(plane.normal) - dist;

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

        if !startout {
            trace.start_solid = true;
            trace.contents = brush.contents;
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

/// Compute id Tech 3 `(forward, right, up)` unit basis vectors from Euler `angles_deg`
/// (`[pitch, yaw, roll]` in degrees) in native right-handed Z-up coordinates.
///
/// Exact port of `AngleVectors` in `q_math.c`:
/// - `angles_deg.x` = pitch (positive looks down, tilting `+X` toward `-Z`)
/// - `angles_deg.y` = yaw (positive turns left/CCW around `+Z`, tilting `+X` toward `+Y`)
/// - `angles_deg.z` = roll (positive rolls clockwise around `+X`, tilting right `-Y` toward `-Z`)
#[must_use]
pub fn angle_vectors(angles_deg: Vec3) -> (Vec3, Vec3, Vec3) {
    let (sp, cp) = angles_deg.x.to_radians().sin_cos();
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let (sr, cr) = angles_deg.z.to_radians().sin_cos();

    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let right = Vec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);

    (forward, right, up)
}
