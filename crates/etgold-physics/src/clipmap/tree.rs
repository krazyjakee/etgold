//! BSP tree traversal and convex brush tests (`cm_trace.c` / `cm_test.c`).

use glam::Vec3;

use super::{
    ClipBrush, ClipLeaf, ClipPlane, IbspClipData, TraceCheckCounts, TraceResult, TraceWork,
};
use crate::contents::SURFACE_CLIP_EPSILON;

/// Hoisted per-brush plane clipping mode eliminating per-side point/box/capsule branches.
#[derive(Clone, Copy)]
pub(crate) enum BrushClipMode<'a> {
    Point {
        start: Vec3,
        end: Vec3,
    },
    Box {
        start: Vec3,
        end: Vec3,
        offsets: &'a [Vec3; 8],
    },
    Capsule {
        radius: f32,
        offset: Vec3,
        upright: bool,
        start_minus_off: Vec3,
        start_plus_off: Vec3,
        end_minus_off: Vec3,
        end_plus_off: Vec3,
    },
}

#[inline(always)]
fn eval_side_start_point(plane: &ClipPlane, start: Vec3) -> f32 {
    match plane.plane_type {
        0 => start.x - plane.dist,
        1 => start.y - plane.dist,
        2 => start.z - plane.dist,
        _ => start.dot(plane.normal) - plane.dist,
    }
}

#[inline(always)]
fn eval_side_start_box(plane: &ClipPlane, start: Vec3, offsets: &[Vec3; 8]) -> f32 {
    match plane.plane_type {
        0 => {
            let dist = plane.dist - offsets[0].x;
            start.x - dist
        }
        1 => {
            let dist = plane.dist - offsets[0].y;
            start.y - dist
        }
        2 => {
            let dist = plane.dist - offsets[0].z;
            start.z - dist
        }
        _ => {
            let dist = plane.dist - offsets[(plane.signbits & 7) as usize].dot(plane.normal);
            start.dot(plane.normal) - dist
        }
    }
}

#[inline(always)]
fn eval_side_start_capsule(
    plane: &ClipPlane,
    radius: f32,
    offset: Vec3,
    upright: bool,
    start_minus_off: Vec3,
    start_plus_off: Vec3,
) -> f32 {
    let dist = plane.dist + radius;
    match plane.plane_type {
        0 => {
            let sp = if !upright && offset.x > 0.0 {
                start_minus_off.x
            } else {
                start_plus_off.x
            };
            sp - dist
        }
        1 => {
            let sp = if !upright && offset.y > 0.0 {
                start_minus_off.y
            } else {
                start_plus_off.y
            };
            sp - dist
        }
        2 => {
            let sp = if upright || offset.z > 0.0 {
                start_minus_off.z
            } else {
                start_plus_off.z
            };
            sp - dist
        }
        _ => {
            let use_minus = if upright {
                plane.normal.z > 0.0
            } else {
                plane.normal.dot(offset) > 0.0
            };
            let startp = if use_minus {
                start_minus_off
            } else {
                start_plus_off
            };
            startp.dot(plane.normal) - dist
        }
    }
}

#[inline(always)]
fn eval_side_sweep_point(plane: &ClipPlane, start: Vec3, end: Vec3) -> (f32, f32) {
    match plane.plane_type {
        0 => (start.x - plane.dist, end.x - plane.dist),
        1 => (start.y - plane.dist, end.y - plane.dist),
        2 => (start.z - plane.dist, end.z - plane.dist),
        _ => (
            start.dot(plane.normal) - plane.dist,
            end.dot(plane.normal) - plane.dist,
        ),
    }
}

#[inline(always)]
fn eval_side_sweep_box(
    plane: &ClipPlane,
    start: Vec3,
    end: Vec3,
    offsets: &[Vec3; 8],
) -> (f32, f32) {
    match plane.plane_type {
        0 => {
            let dist = plane.dist - offsets[0].x;
            (start.x - dist, end.x - dist)
        }
        1 => {
            let dist = plane.dist - offsets[0].y;
            (start.y - dist, end.y - dist)
        }
        2 => {
            let dist = plane.dist - offsets[0].z;
            (start.z - dist, end.z - dist)
        }
        _ => {
            let dist = plane.dist - offsets[(plane.signbits & 7) as usize].dot(plane.normal);
            (
                start.dot(plane.normal) - dist,
                end.dot(plane.normal) - dist,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn eval_side_sweep_capsule(
    plane: &ClipPlane,
    radius: f32,
    offset: Vec3,
    upright: bool,
    start_minus_off: Vec3,
    start_plus_off: Vec3,
    end_minus_off: Vec3,
    end_plus_off: Vec3,
) -> (f32, f32) {
    let dist = plane.dist + radius;
    match plane.plane_type {
        0 => {
            let (sp, ep) = if !upright && offset.x > 0.0 {
                (start_minus_off.x, end_minus_off.x)
            } else {
                (start_plus_off.x, end_plus_off.x)
            };
            (sp - dist, ep - dist)
        }
        1 => {
            let (sp, ep) = if !upright && offset.y > 0.0 {
                (start_minus_off.y, end_minus_off.y)
            } else {
                (start_plus_off.y, end_plus_off.y)
            };
            (sp - dist, ep - dist)
        }
        2 => {
            let (sp, ep) = if upright || offset.z > 0.0 {
                (start_minus_off.z, end_minus_off.z)
            } else {
                (start_plus_off.z, end_plus_off.z)
            };
            (sp - dist, ep - dist)
        }
        _ => {
            let use_minus = if upright {
                plane.normal.z > 0.0
            } else {
                plane.normal.dot(offset) > 0.0
            };
            let (startp, endp) = if use_minus {
                (start_minus_off, end_minus_off)
            } else {
                (start_plus_off, end_plus_off)
            };
            (
                startp.dot(plane.normal) - dist,
                endp.dot(plane.normal) - dist,
            )
        }
    }
}

/// Shared id Tech 3 `CM_TestBoxInBrush` over any convex brush's plane iterator with mode dispatch
/// hoisted outside the per-side loop.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn test_box_in_brush_planes<'a>(
    brush_mins: Vec3,
    brush_maxs: Vec3,
    brush_contents: u32,
    bounds_mins: Vec3,
    bounds_maxs: Vec3,
    mode: BrushClipMode<'_>,
    sides: impl ExactSizeIterator<Item = &'a ClipPlane>,
    trace: &mut TraceResult,
) {
    if sides.len() == 0 {
        return;
    }
    if bounds_maxs.x < brush_mins.x
        || bounds_mins.x > brush_maxs.x
        || bounds_maxs.y < brush_mins.y
        || bounds_mins.y > brush_maxs.y
        || bounds_maxs.z < brush_mins.z
        || bounds_mins.z > brush_maxs.z
    {
        return;
    }

    match mode {
        BrushClipMode::Point { start, .. } => {
            for plane in sides {
                if eval_side_start_point(plane, start) > 0.0 {
                    return;
                }
            }
        }
        BrushClipMode::Box { start, offsets, .. } => {
            for plane in sides {
                if eval_side_start_box(plane, start, offsets) > 0.0 {
                    return;
                }
            }
        }
        BrushClipMode::Capsule {
            radius,
            offset,
            upright,
            start_minus_off,
            start_plus_off,
            ..
        } => {
            for plane in sides {
                if eval_side_start_capsule(
                    plane,
                    radius,
                    offset,
                    upright,
                    start_minus_off,
                    start_plus_off,
                ) > 0.0
                {
                    return;
                }
            }
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = brush_contents;
}

/// Inner monomorphized loop for [`trace_through_brush_planes`].
#[inline(always)]
fn trace_through_brush_planes_loop<'a>(
    brush_contents: u32,
    sides: impl Iterator<Item = (&'a ClipPlane, u32)>,
    mut eval: impl FnMut(&ClipPlane) -> (f32, f32),
    trace: &mut TraceResult,
) {
    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut hit_surface_flags = 0_u32;
    let mut getout = false;
    let mut startout = false;

    for (plane, surface_flags) in sides {
        let (d1, d2) = eval(plane);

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
                hit_surface_flags = surface_flags;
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
        trace.contents = brush_contents;
    }
}

/// Shared id Tech 3 `CM_TraceThroughBrush` over any convex brush's `(plane, surface_flags)`
/// iterator with mode dispatch hoisted outside the per-side loop.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn trace_through_brush_planes<'a>(
    brush_mins: Vec3,
    brush_maxs: Vec3,
    brush_contents: u32,
    bounds_mins: Vec3,
    bounds_maxs: Vec3,
    mode: BrushClipMode<'_>,
    sides: impl ExactSizeIterator<Item = (&'a ClipPlane, u32)>,
    trace: &mut TraceResult,
) {
    if sides.len() == 0 {
        return;
    }
    if bounds_maxs.x < brush_mins.x
        || bounds_mins.x > brush_maxs.x
        || bounds_maxs.y < brush_mins.y
        || bounds_mins.y > brush_maxs.y
        || bounds_maxs.z < brush_mins.z
        || bounds_mins.z > brush_maxs.z
    {
        return;
    }

    match mode {
        BrushClipMode::Point { start, end } => {
            trace_through_brush_planes_loop(
                brush_contents,
                sides,
                |plane| eval_side_sweep_point(plane, start, end),
                trace,
            );
        }
        BrushClipMode::Box {
            start,
            end,
            offsets,
        } => {
            trace_through_brush_planes_loop(
                brush_contents,
                sides,
                |plane| eval_side_sweep_box(plane, start, end, offsets),
                trace,
            );
        }
        BrushClipMode::Capsule {
            radius,
            offset,
            upright,
            start_minus_off,
            start_plus_off,
            end_minus_off,
            end_plus_off,
        } => {
            trace_through_brush_planes_loop(
                brush_contents,
                sides,
                |plane| {
                    eval_side_sweep_capsule(
                        plane,
                        radius,
                        offset,
                        upright,
                        start_minus_off,
                        start_plus_off,
                        end_minus_off,
                        end_plus_off,
                    )
                },
                trace,
            );
        }
    }
}

impl IbspClipData {
    pub(super) fn find_leaf(&self, point: Vec3) -> Option<usize> {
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
            if node.plane.plane_type == u8::MAX {
                return None;
            }
            let d = node.plane.signed_distance(point);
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

    pub(super) fn leaf_point_contents(&self, leaf: &ClipLeaf, point: Vec3) -> u32 {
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
            let first = brush.first_side as usize;
            let sides = &self.brush_sides[first..first + brush.num_sides as usize];
            for side in sides {
                if side.plane.signed_distance(point) > 0.0 {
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

    /// Maximum BSP tree recursion depth for `trace_through_tree` and `position_test_tree`,
    /// preventing stack overflows from cyclic or pathologically deep untrusted `.bsp` node graphs.
    const MAX_BSP_TREE_DEPTH: usize = 1024;

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trace_through_tree(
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
        self.trace_through_tree_depth(
            num,
            p1f,
            p2f,
            p1,
            p2,
            tw,
            trace,
            check_counts,
            checkcount,
            0,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_through_tree_depth(
        &self,
        mut num: i32,
        mut p1f: f32,
        p2f: f32,
        mut p1: Vec3,
        p2: Vec3,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
        mut depth: usize,
    ) {
        loop {
            if trace.fraction <= p1f || depth >= Self::MAX_BSP_TREE_DEPTH {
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
            let plane = &node.plane;
            if plane.plane_type == u8::MAX {
                return;
            }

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

            // Entire segment lies strictly on one side of the splitting plane: descend iteratively.
            if t1 >= offset + 1.0 && t2 >= offset + 1.0 {
                num = node.children[0];
                depth += 1;
                continue;
            }
            if t1 < -offset - 1.0 && t2 < -offset - 1.0 {
                num = node.children[1];
                depth += 1;
                continue;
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
            self.trace_through_tree_depth(
                node.children[side],
                p1f,
                midf,
                p1,
                mid,
                tw,
                trace,
                check_counts,
                checkcount,
                depth + 1,
            );

            // Tail-iterate into the far side without pushing another stack frame.
            let midf2 = p1f + (p2f - p1f) * frac2;
            let mid2 = Vec3::new(
                p1.x + frac2 * (p2.x - p1.x),
                p1.y + frac2 * (p2.y - p1.y),
                p1.z + frac2 * (p2.z - p1.z),
            );
            num = node.children[side ^ 1];
            p1f = midf2;
            p1 = mid2;
            depth += 1;
        }
    }

    pub(super) fn position_test_tree(
        &self,
        num: i32,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
    ) {
        self.position_test_tree_depth(num, tw, trace, check_counts, checkcount, 0);
    }

    fn position_test_tree_depth(
        &self,
        num: i32,
        tw: &TraceWork,
        trace: &mut TraceResult,
        check_counts: &mut TraceCheckCounts,
        checkcount: u32,
        depth: usize,
    ) {
        if trace.all_solid || depth >= Self::MAX_BSP_TREE_DEPTH {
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
        let plane = &node.plane;
        if plane.plane_type == u8::MAX {
            return;
        }

        // `CM_PositionTest` gathers leaves with `BoxOnPlaneSide` on the box grown by 1 unit
        // per axis, i.e. a half-extent of `(extents + 1)·|n|` along the plane normal.
        let dist = plane.signed_distance(tw.start);
        let offset = if plane.plane_type < 3 {
            tw.extents[plane.plane_type as usize]
        } else {
            (tw.extents + Vec3::ONE).dot(plane.normal.abs()) - 1.0
        };

        if dist >= -offset - 1.0 {
            self.position_test_tree_depth(
                node.children[0],
                tw,
                trace,
                check_counts,
                checkcount,
                depth + 1,
            );
        }
        if !trace.all_solid && dist <= offset + 1.0 {
            self.position_test_tree_depth(
                node.children[1],
                tw,
                trace,
                check_counts,
                checkcount,
                depth + 1,
            );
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
    pub(super) fn trace_through_leaf_unique(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
    ) {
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
    pub(super) fn position_test_leaf_unique(
        &self,
        leaf: &ClipLeaf,
        tw: &TraceWork,
        trace: &mut TraceResult,
    ) {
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
        let first = brush.first_side as usize;
        let sides = &self.brush_sides[first..first + brush.num_sides as usize];
        test_box_in_brush_planes(
            brush.mins,
            brush.maxs,
            brush.contents,
            tw.bounds_mins,
            tw.bounds_maxs,
            tw.brush_clip_mode(),
            sides.iter().map(|side| &side.plane),
            trace,
        );
    }

    fn trace_through_brush(&self, brush: &ClipBrush, tw: &TraceWork, trace: &mut TraceResult) {
        let first = brush.first_side as usize;
        let sides = &self.brush_sides[first..first + brush.num_sides as usize];
        trace_through_brush_planes(
            brush.mins,
            brush.maxs,
            brush.contents,
            tw.bounds_mins,
            tw.bounds_maxs,
            tw.brush_clip_mode(),
            sides.iter().map(|side| (&side.plane, side.surface_flags)),
            trace,
        );
    }
}
