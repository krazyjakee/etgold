//! Bezier patch collision facets (`PatchCollide`) matching id Tech 3 `cm_patch.c`.
//!
//! Tessellates `FaceType::Patch` surfaces into convex triangle bevel facets so swept AABBs
//! and rays collide cleanly against curved arches, domes, and terrain in native Z-up space.

use etgold_bsp::{BspDrawVert, tessellate_patch};
use glam::Vec3;

use crate::clipmap::{ClipPlane, TraceResult, TraceWork};
use crate::contents::SURFACE_CLIP_EPSILON;

/// Default Bezier subdivision level used when generating collision facets.
pub const DEFAULT_COLLISION_PATCH_SUBDIVISIONS: usize = 4;

/// A single convex triangle bevel facet belonging to a [`PatchCollide`].
#[derive(Debug, Clone)]
pub struct PatchFacet {
    /// Tight axis-aligned minimum bounds of the triangle.
    pub mins: Vec3,
    /// Tight axis-aligned maximum bounds of the triangle.
    pub maxs: Vec3,
    /// Front-facing plane of the triangle (`(b - a) × (c - a)`).
    pub surface_plane: ClipPlane,
    /// Back-facing plane of the triangle (`-surface_plane`).
    pub back_plane: ClipPlane,
    /// Outward-pointing edge border planes and axial bevel planes (all satisfied by `n·v <= dist`).
    pub border_planes: Vec<ClipPlane>,
}

/// Precomputed collision structure for a single IBSP `FaceType::Patch` surface.
#[derive(Debug, Clone)]
pub struct PatchCollide {
    /// Tight axis-aligned minimum bounds enclosing all facets of this patch.
    pub mins: Vec3,
    /// Tight axis-aligned maximum bounds enclosing all facets of this patch.
    pub maxs: Vec3,
    /// Content flags (`CONTENTS_*`) inherited from the patch's shader.
    pub contents: u32,
    /// Surface flags (`SURF_*`) inherited from the patch's shader.
    pub surface_flags: u32,
    /// Convex collision facets generated from the tessellated Bezier surface.
    pub facets: Vec<PatchFacet>,
}

impl PatchCollide {
    /// Generate a [`PatchCollide`] directly from Bezier control points and grid dimensions.
    ///
    /// Returns `None` if the patch dimensions are invalid or produce zero non-degenerate facets.
    #[must_use]
    pub fn from_control_points(
        control_points: &[BspDrawVert],
        width: usize,
        height: usize,
        subdivisions: usize,
        contents: u32,
        surface_flags: u32,
    ) -> Option<Self> {
        let mesh = tessellate_patch(control_points, width, height, subdivisions).ok()?;
        let positions: Vec<Vec3> = mesh.vertices.iter().map(|v| v.position).collect();
        Self::from_indexed_triangles(&positions, &mesh.indices, contents, surface_flags)
    }

    /// Generate a [`PatchCollide`] from an indexed triangle list in native Z-up space.
    #[must_use]
    pub fn from_indexed_triangles(
        positions: &[Vec3],
        indices: &[u32],
        contents: u32,
        surface_flags: u32,
    ) -> Option<Self> {
        let mut mins = Vec3::splat(f32::INFINITY);
        let mut maxs = Vec3::splat(f32::NEG_INFINITY);
        let mut facets = Vec::with_capacity(indices.len() / 3);

        for tri in indices.as_chunks::<3>().0 {
            let Some(&a) = positions.get(tri[0] as usize) else {
                continue;
            };
            let Some(&b) = positions.get(tri[1] as usize) else {
                continue;
            };
            let Some(&c) = positions.get(tri[2] as usize) else {
                continue;
            };

            let Some(facet) = build_triangle_facet(a, b, c) else {
                continue;
            };

            mins = mins.min(facet.mins);
            maxs = maxs.max(facet.maxs);
            facets.push(facet);
        }

        if facets.is_empty() {
            return None;
        }

        Some(Self {
            mins,
            maxs,
            contents,
            surface_flags,
            facets,
        })
    }

    /// Sweep a box/ray described by `tw` against all facets of this patch, updating `trace`.
    pub(crate) fn trace(&self, tw: &TraceWork, trace: &mut TraceResult) {
        if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, self.mins, self.maxs) {
            return;
        }

        for facet in &self.facets {
            if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, facet.mins, facet.maxs) {
                continue;
            }
            trace_through_facet(facet, self.contents, self.surface_flags, tw, trace);
            if trace.all_solid {
                return;
            }
        }
    }

    /// Point/box overlap test at `tw.start` against all facets of this patch.
    pub(crate) fn position_test(&self, tw: &TraceWork, trace: &mut TraceResult) {
        if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, self.mins, self.maxs) {
            return;
        }

        for facet in &self.facets {
            if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, facet.mins, facet.maxs) {
                continue;
            }
            if point_or_box_in_facet(facet, tw) {
                trace.start_solid = true;
                trace.all_solid = true;
                trace.fraction = 0.0;
                trace.contents = self.contents;
                trace.surface_flags = self.surface_flags;
                return;
            }
        }
    }
}

/// Build a convex triangle bevel facet with front/back planes, 3 edge planes, and 6 axial bevels.
fn build_triangle_facet(a: Vec3, b: Vec3, c: Vec3) -> Option<PatchFacet> {
    let ab = b - a;
    let ac = c - a;
    let raw_normal = ab.cross(ac);
    let area2 = raw_normal.length();
    if area2 <= 1e-4 {
        return None;
    }

    let normal = raw_normal / area2;
    let dist = normal.dot(a);
    let surface_plane = ClipPlane::new(normal, dist);
    let back_plane = ClipPlane::new(-normal, -dist);

    let mins = a.min(b).min(c);
    let maxs = a.max(b).max(c);

    let mut border_planes = Vec::with_capacity(9);

    // 3 outward edge planes perpendicular to the triangle surface.
    let edges = [(a, b), (b, c), (c, a)];
    for (p0, p1) in edges {
        let edge_out = (p1 - p0).cross(normal);
        let len = edge_out.length();
        if len > 1e-5 {
            let n = edge_out / len;
            let d = n.dot(p0);
            push_unique_plane(&mut border_planes, ClipPlane::new(n, d));
        }
    }

    // 6 axial AABB bevel planes (prevents AABB corner snagging along curved patch edges).
    let axial_bevels = [
        ClipPlane::new(Vec3::X, maxs.x),
        ClipPlane::new(-Vec3::X, -mins.x),
        ClipPlane::new(Vec3::Y, maxs.y),
        ClipPlane::new(-Vec3::Y, -mins.y),
        ClipPlane::new(Vec3::Z, maxs.z),
        ClipPlane::new(-Vec3::Z, -mins.z),
    ];
    for plane in axial_bevels {
        push_unique_plane(&mut border_planes, plane);
    }

    Some(PatchFacet {
        mins,
        maxs,
        surface_plane,
        back_plane,
        border_planes,
    })
}

/// Append `plane` unless an almost-identical plane is already present in `planes`.
fn push_unique_plane(planes: &mut Vec<ClipPlane>, plane: ClipPlane) {
    for existing in planes.iter() {
        if existing.normal.dot(plane.normal) > 0.9999 && (existing.dist - plane.dist).abs() < 0.01 {
            return;
        }
    }
    planes.push(plane);
}

#[inline]
fn aabb_overlaps(a_mins: Vec3, a_maxs: Vec3, b_mins: Vec3, b_maxs: Vec3) -> bool {
    a_maxs.x >= b_mins.x
        && a_mins.x <= b_maxs.x
        && a_maxs.y >= b_mins.y
        && a_mins.y <= b_maxs.y
        && a_maxs.z >= b_mins.z
        && a_mins.z <= b_maxs.z
}

/// Test whether the static box at `tw.start` overlaps a zero-thickness triangle facet.
fn point_or_box_in_facet(facet: &PatchFacet, tw: &TraceWork) -> bool {
    let front_dist = facet.surface_plane.dist
        - tw.offset_for_plane(&facet.surface_plane)
            .dot(facet.surface_plane.normal);
    if tw.start.dot(facet.surface_plane.normal) - front_dist > 0.0 {
        return false;
    }

    let back_dist = facet.back_plane.dist
        - tw.offset_for_plane(&facet.back_plane)
            .dot(facet.back_plane.normal);
    if tw.start.dot(facet.back_plane.normal) - back_dist > 0.0 {
        return false;
    }

    for plane in &facet.border_planes {
        let dist = plane.dist - tw.offset_for_plane(plane).dot(plane.normal);
        if tw.start.dot(plane.normal) - dist > 0.0 {
            return false;
        }
    }

    true
}

/// Exact convex slab + bevel-plane sweep against a zero-thickness Bezier patch facet.
fn trace_through_facet(
    facet: &PatchFacet,
    contents: u32,
    surface_flags: u32,
    tw: &TraceWork,
    trace: &mut TraceResult,
) {
    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut getout = false;
    let mut startout = false;

    // Evaluate both front and back surface planes, followed by edge & axial bevel planes.
    let surface_planes = [(facet.surface_plane, true), (facet.back_plane, true)];
    let all_planes = surface_planes
        .into_iter()
        .chain(facet.border_planes.iter().map(|&p| (p, false)));

    for (plane, is_surface) in all_planes {
        let dist = plane.dist - tw.offset_for_plane(&plane).dot(plane.normal);
        let d1 = tw.start.dot(plane.normal) - dist;
        let d2 = tw.end.dot(plane.normal) - dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }

        // Completely in front of this plane -> misses the entire facet.
        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return;
        }

        // Completely behind this plane -> does not constrain the segment.
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }

        if d1 > d2 {
            // Entering the facet.
            let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f > enter_frac {
                enter_frac = f;
                clip_plane = Some(plane);
            }
        } else {
            // Leaving the facet. For zero-thickness surface planes, use the exact crossing
            // time on exit so point rays still satisfy `enter_frac < leave_frac`.
            let f = if is_surface {
                (d1 / (d1 - d2)).min(1.0)
            } else {
                ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0)
            };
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
            trace.surface_flags = surface_flags;
        }
        return;
    }

    if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
        trace.fraction = enter_frac.max(0.0);
        if let Some(plane) = clip_plane {
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist;
        }
        trace.surface_flags = surface_flags;
        trace.contents = contents;
    }
}
