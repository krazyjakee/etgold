//! `CM_LoadMap` (`cm_load.c`): building the collision structures from a parsed BSP.

use etgold_bsp::{BspMap, FaceType};
use glam::Vec3;

use super::{
    ClipBrush, ClipBrushSide, ClipLeaf, ClipMap, ClipMapBackend, ClipModel, ClipNode, ClipPlane,
    INVALID_CLIP_PLANE, IbspClipData,
};
use crate::patch_collide::PatchCollide;

/// Maximum patch control points, summed over every patch face, turned into collision structures
/// for one map. Each patch is subdivided by [`PatchCollide::generate`], so an untrusted BSP with
/// an enormous number of patch faces could otherwise stall map load on client and server alike
/// (stock maps use well under 100k). Patch faces past the budget are skipped (not solid); both
/// sides build the same clip map deterministically, so prediction stays consistent.
const MAX_TOTAL_PATCH_CONTROL_POINTS: usize = 4 * 1024 * 1024;

impl ClipMap {
    /// Build a [`ClipMap`] the way a client connected to a server with the given patch-plane
    /// mode does: `vanilla_patch_planes` is `CM_UseVanillaOptimization()`, i.e. the server's
    /// `cm_optimizePatchPlanes` ([`vanilla_patch_planes_for_server`]). Vanilla 2.60b servers
    /// dedupe the patch bevel planes differently, and prediction must collide with the same
    /// curved surfaces as the server.
    #[must_use]
    pub fn from_bsp_for_server(bsp: &BspMap, vanilla_patch_planes: bool) -> Self {
        let planes: Vec<ClipPlane> = bsp
            .planes
            .iter()
            .map(|p| ClipPlane::new(p.normal, p.dist))
            .collect();

        let nodes: Vec<ClipNode> = bsp
            .nodes
            .iter()
            .map(|n| {
                let plane_num = usize::try_from(n.plane).unwrap_or(0);
                let plane = planes
                    .get(plane_num)
                    .copied()
                    .unwrap_or(INVALID_CLIP_PLANE);
                ClipNode {
                    plane,
                    children: n.children,
                }
            })
            .collect();

        let mut brush_sides: Vec<ClipBrushSide> = Vec::with_capacity(bsp.brush_sides.len());
        let mut side_plane_valid: Vec<bool> = Vec::with_capacity(bsp.brush_sides.len());
        for bs in &bsp.brush_sides {
            let plane_num = usize::try_from(bs.plane_num).unwrap_or(0);
            let surface_flags = usize::try_from(bs.shader_num)
                .ok()
                .and_then(|idx| bsp.shaders.get(idx))
                .map_or(0, |s| s.surface_flags as u32);
            let (plane, valid) = match planes.get(plane_num) {
                Some(&p) => (p, true),
                None => (INVALID_CLIP_PLANE, false),
            };
            brush_sides.push(ClipBrushSide {
                plane,
                surface_flags,
            });
            side_plane_valid.push(valid);
        }

        let brushes: Vec<ClipBrush> = bsp
            .brushes
            .iter()
            .map(|b| {
                let contents = usize::try_from(b.shader_num)
                    .ok()
                    .and_then(|idx| bsp.shaders.get(idx))
                    .map_or(0, |s| s.content_flags as u32);
                // Malformed lumps may point past the side array or reference out-of-range planes;
                // validate once here so trace-time inner loops need zero plane-table lookups.
                let first_side = usize::try_from(b.first_side)
                    .unwrap_or(0)
                    .min(brush_sides.len());
                let num_sides = usize::try_from(b.num_sides)
                    .unwrap_or(0)
                    .min(brush_sides.len().saturating_sub(first_side));
                let all_planes_valid = side_plane_valid[first_side..first_side + num_sides]
                    .iter()
                    .all(|&v| v);

                let (first_u32, count_u32, mins, maxs) = if all_planes_valid
                    && let (Ok(first_u32), Ok(count_u32)) =
                        (u32::try_from(first_side), u32::try_from(num_sides))
                {
                    let (mins, maxs) = compute_brush_axial_bounds(
                        &brush_sides[first_side..first_side + num_sides],
                    );
                    (first_u32, count_u32, mins, maxs)
                } else {
                    (
                        0,
                        0,
                        Vec3::splat(f32::NEG_INFINITY),
                        Vec3::splat(f32::INFINITY),
                    )
                };

                ClipBrush {
                    contents,
                    mins,
                    maxs,
                    first_side: first_u32,
                    num_sides: count_u32,
                }
            })
            .collect();

        // `CMod_LoadPatches`: build a `CM_GeneratePatchCollide` structure for every
        // FaceType::Patch surface from its raw control points (`firstVert`, `patchWidth x
        // patchHeight`) and map face -> patch index, using the engine's adaptive subdivision.
        // SURF_NONSOLID patches are NOT skipped (the engine only filters on
        // `patch->contents & tw->contents` at trace time); contents == 0 patches can never pass
        // that filter, so they are skipped here as a pure optimisation.
        let mut patches = Vec::new();
        let mut face_to_patch: Vec<Option<usize>> = vec![None; bsp.faces.len()];
        let mut points: Vec<Vec3> = Vec::new();
        let mut patch_control_points = 0usize;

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
            let Some(total_points) = patch_control_points
                .checked_add(control_verts.len())
                .filter(|&total| total <= MAX_TOTAL_PATCH_CONTROL_POINTS)
            else {
                tracing::warn!(
                    face = face_idx,
                    budget = MAX_TOTAL_PATCH_CONTROL_POINTS,
                    "patch control-point budget exceeded; skipping remaining patch collision"
                );
                break;
            };
            patch_control_points = total_points;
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

        // Maximum total flattened leaf/model brush or patch reference entries (bounds quadratic
        // OOM amplification from crafted IBSP leaves referencing overlapping full-lump slices).
        const MAX_FLATTENED_LEAF_REFS: usize = 2_000_000;

        // Flatten per-leaf and per-model brush/patch indices into contiguous arrays.
        let mut leaf_brushes: Vec<u32> =
            Vec::with_capacity(bsp.leaf_brushes.len().min(MAX_FLATTENED_LEAF_REFS));
        let mut leaf_patches: Vec<u32> = Vec::new();

        // Populate BSP leaves with their referenced brushes and patches.
        let leaves: Vec<ClipLeaf> = bsp
            .leaves
            .iter()
            .map(|leaf| {
                let first_brush = u32::try_from(leaf_brushes.len()).unwrap_or(u32::MAX);
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_brush),
                    usize::try_from(leaf.num_leaf_brushes),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_brushes.len());
                    for &raw_idx in bsp.leaf_brushes.get(first..end).unwrap_or_default() {
                        if leaf_brushes.len() >= MAX_FLATTENED_LEAF_REFS {
                            break;
                        }
                        if let Ok(idx) = usize::try_from(raw_idx)
                            && idx < brushes.len()
                            && let Ok(idx_u32) = u32::try_from(idx)
                        {
                            leaf_brushes.push(idx_u32);
                        }
                    }
                }
                let num_brushes = u32::try_from(leaf_brushes.len())
                    .unwrap_or(u32::MAX)
                    .saturating_sub(first_brush);

                let first_patch = u32::try_from(leaf_patches.len()).unwrap_or(u32::MAX);
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(leaf.first_leaf_face),
                    usize::try_from(leaf.num_leaf_faces),
                ) {
                    let end = first.saturating_add(count).min(bsp.leaf_faces.len());
                    for &raw_face in bsp.leaf_faces.get(first..end).unwrap_or_default() {
                        if leaf_patches.len() >= MAX_FLATTENED_LEAF_REFS {
                            break;
                        }
                        if let Ok(face_idx) = usize::try_from(raw_face)
                            && let Some(Some(patch_idx)) = face_to_patch.get(face_idx)
                            && let Ok(patch_u32) = u32::try_from(*patch_idx)
                        {
                            leaf_patches.push(patch_u32);
                        }
                    }
                }
                let num_patches = u32::try_from(leaf_patches.len())
                    .unwrap_or(u32::MAX)
                    .saturating_sub(first_patch);

                ClipLeaf {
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
                let first_brush = u32::try_from(leaf_brushes.len()).unwrap_or(u32::MAX);
                if let (Ok(first), Ok(count)) = (
                    usize::try_from(m.first_brush),
                    usize::try_from(m.num_brushes),
                ) {
                    let end = first.saturating_add(count).min(brushes.len());
                    let room = MAX_FLATTENED_LEAF_REFS.saturating_sub(leaf_brushes.len());
                    leaf_brushes.extend(
                        (first..end)
                            .take(room)
                            .filter_map(|idx| u32::try_from(idx).ok()),
                    );
                }
                let num_brushes = u32::try_from(leaf_brushes.len())
                    .unwrap_or(u32::MAX)
                    .saturating_sub(first_brush);

                let first_patch = u32::try_from(leaf_patches.len()).unwrap_or(u32::MAX);
                if let (Ok(first), Ok(count)) =
                    (usize::try_from(m.first_face), usize::try_from(m.num_faces))
                {
                    let end = first.saturating_add(count).min(face_to_patch.len());
                    for slot in face_to_patch.get(first..end).unwrap_or_default() {
                        if leaf_patches.len() >= MAX_FLATTENED_LEAF_REFS {
                            break;
                        }
                        if let Some(patch_idx) = *slot
                            && let Ok(patch_u32) = u32::try_from(patch_idx)
                        {
                            leaf_patches.push(patch_u32);
                        }
                    }
                }
                let num_patches = u32::try_from(leaf_patches.len())
                    .unwrap_or(u32::MAX)
                    .saturating_sub(first_patch);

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
            backend: ClipMapBackend::Ibsp(Box::new(IbspClipData {
                nodes,
                leaves,
                leaf_brushes,
                leaf_patches,
                brushes,
                brush_sides,
                patches,
                models,
            })),
            cache_id: super::next_clipmap_cache_id(),
        }
    }
}

/// Tighten axial AABB bounds from any axial planes present on a convex brush.
///
/// Half-spaces or non-axial synthetic brushes retain `±INFINITY` on unbounded axes so
/// broadphase checks remain exact and never falsely cull valid collisions.
fn compute_brush_axial_bounds(sides: &[ClipBrushSide]) -> (Vec3, Vec3) {
    let mut mins = Vec3::splat(f32::NEG_INFINITY);
    let mut maxs = Vec3::splat(f32::INFINITY);

    for side in sides {
        let plane = &side.plane;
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
