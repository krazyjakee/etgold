//! Decal projection onto world geometry (ET:Legacy renderer `tr_decals.c`
//! `R_ProjectDecalOntoSurface` / `ProjectDecalOntoWinding`, the successor of Q3 `R_MarkFragments`).
//!
//! A mark is a box projector: a square of half-size `radius` on the plane through the impact
//! point with normal `normal`, extruded `depth` units in front of and behind it. Every BSP face
//! (planar polygons, triangle soups and tessellated Bezier patches) touched by the box that faces
//! the projector is chopped by the box's six planes; the surviving polygons are the mark, so it
//! wraps around corners and curved geometry instead of overhanging into the air.
//!
//! Everything here works in native Z-up space and is Bevy-free apart from the output mesh.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use etgold_bsp::{BspMap, FaceType, TessellatedPatch};
use etgold_physics::EgwCollisionWorld;
use etgold_physics::contents::{CONTENTS_FOG, SURF_NODRAW, SURF_NOIMPACT, SURF_NOMARKS, SURF_SKY};
use glam::{Vec2, Vec3};

/// Surfaces that never take marks.
const NO_MARK_SURFACES: u32 = SURF_SKY | SURF_NOIMPACT | SURF_NOMARKS | SURF_NODRAW;
/// Patch subdivisions used for mark projection (matches the render tessellation density).
const PATCH_SUBDIVISIONS: usize = 6;
/// Fragment triangle budget per mark (`MAX_DECAL_VERTS` style bound).
const MAX_MARK_TRIANGLES: usize = 384;

/// A projected, clipped mark in Z-up world space.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MarkFragments {
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub uvs: Vec<Vec2>,
    pub indices: Vec<u32>,
}

impl MarkFragments {
    /// Clears all vertices and indices while preserving heap allocations for reuse.
    pub fn clear(&mut self) {
        self.positions.clear();
        self.normals.clear();
        self.uvs.clear();
        self.indices.clear();
    }

    /// `true` when no geometry received the mark.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Number of triangles.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

/// Reusable scratch buffers for decal projection so bullet impacts avoid allocating temporary
/// `Vec`/`HashSet` buffers on every hit.
#[derive(Debug, Default)]
pub struct DecalProjectScratch {
    pub(crate) faces: Vec<usize>,
    pub(crate) seen: HashSet<usize>,
    pub(crate) stack: Vec<i32>,
    pub(crate) poly: Vec<Vec3>,
    pub(crate) scratch: Vec<Vec3>,
    pub(crate) fragments: MarkFragments,
}

/// Mark projector box.
#[derive(Debug, Clone, Copy)]
pub struct MarkProjector {
    pub origin: Vec3,
    /// Unit surface normal (the projector looks along `-normal`).
    pub normal: Vec3,
    /// In-plane texture `u` axis.
    pub axis_u: Vec3,
    /// In-plane texture `v` axis.
    pub axis_v: Vec3,
    pub radius: f32,
    pub depth: f32,
}

impl MarkProjector {
    /// Projector for a mark of `radius` at `origin` facing `normal`, spun `rotation` radians.
    ///
    /// Returns `None` when any input is non-finite or `radius <= 0.0` (#361).
    #[must_use]
    pub fn new(origin: Vec3, normal: Vec3, radius: f32, rotation: f32) -> Option<Self> {
        if !origin.is_finite()
            || !normal.is_finite()
            || !radius.is_finite()
            || !rotation.is_finite()
            || radius <= 0.0
        {
            return None;
        }
        let n = normal.normalize_or(Vec3::Z);
        // `PerpendicularVector` then `RotatePointAroundVector` (`CG_ImpactMark`).
        let reference = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
        let base_u = reference.cross(n).normalize_or(Vec3::X);
        let base_v = n.cross(base_u);
        let (s, c) = rotation.sin_cos();
        let axis_u = base_u * c + base_v * s;
        let axis_v = n.cross(axis_u);
        let radius = radius.max(0.5);
        Some(Self {
            origin,
            normal: n,
            axis_u,
            axis_v,
            radius,
            depth: radius.clamp(6.0, 48.0),
        })
    }

    /// The six inward-facing clip planes `(normal, dist)`: keep `normal . p >= dist`.
    fn planes(&self) -> [(Vec3, f32); 6] {
        let o = self.origin;
        let r = self.radius;
        let d = self.depth;
        [
            (self.axis_u, self.axis_u.dot(o) - r),
            (-self.axis_u, -self.axis_u.dot(o) - r),
            (self.axis_v, self.axis_v.dot(o) - r),
            (-self.axis_v, -self.axis_v.dot(o) - r),
            (self.normal, self.normal.dot(o) - d),
            (-self.normal, -self.normal.dot(o) - d),
        ]
    }

    fn bounds(&self) -> (Vec3, Vec3) {
        let extent = self.axis_u.abs() * self.radius
            + self.axis_v.abs() * self.radius
            + self.normal.abs() * self.depth;
        (self.origin - extent, self.origin + extent)
    }

    fn uv(&self, p: Vec3) -> Vec2 {
        let rel = p - self.origin;
        Vec2::new(
            rel.dot(self.axis_u) / (2.0 * self.radius) + 0.5,
            0.5 - rel.dot(self.axis_v) / (2.0 * self.radius),
        )
    }
}

/// Tessellated patches, built lazily per face and reused for every mark on the same map.
#[derive(Debug, Default)]
pub struct PatchCache {
    map: usize,
    patches: HashMap<usize, Option<Arc<TessellatedPatch>>>,
}

impl PatchCache {
    fn get(&mut self, bsp: &BspMap, face: usize) -> Option<Arc<TessellatedPatch>> {
        let key = std::ptr::from_ref(bsp) as usize;
        if self.map != key {
            self.map = key;
            self.patches.clear();
        }
        self.patches
            .entry(face)
            .or_insert_with(|| {
                bsp.tessellate_face(face, PATCH_SUBDIVISIONS)
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }
}

/// World faces (`*0` and the leaves' face lists) whose leaves touch `mins..=maxs`, written into
/// reusable scratch buffers.
fn faces_in_box_into(
    bsp: &BspMap,
    mins: Vec3,
    maxs: Vec3,
    faces: &mut Vec<usize>,
    seen: &mut HashSet<usize>,
    stack: &mut Vec<i32>,
) {
    faces.clear();
    seen.clear();
    stack.clear();
    if bsp.nodes.is_empty() || bsp.leaves.is_empty() {
        return;
    }
    stack.push(0_i32);
    let mut budget = (bsp.nodes.len() + bsp.leaves.len()).saturating_mul(2);
    while let Some(index) = stack.pop() {
        if budget == 0 {
            break;
        }
        budget -= 1;
        if index < 0 {
            let Some(leaf) = bsp.leaves.get((!index) as usize) else {
                continue;
            };
            let start = usize::try_from(leaf.first_leaf_face).unwrap_or(0);
            let count = usize::try_from(leaf.num_leaf_faces).unwrap_or(0);
            for &face in bsp.leaf_faces.iter().skip(start).take(count) {
                if let Ok(face) = usize::try_from(face)
                    && seen.insert(face)
                {
                    faces.push(face);
                }
            }
            continue;
        }
        let Some(node) = bsp.nodes.get(index as usize) else {
            continue;
        };
        let Some(plane) = usize::try_from(node.plane)
            .ok()
            .and_then(|p| bsp.planes.get(p))
        else {
            continue;
        };
        let pick = |pos: bool, lo: f32, hi: f32| if pos { hi } else { lo };
        let far = Vec3::new(
            pick(plane.normal.x >= 0.0, mins.x, maxs.x),
            pick(plane.normal.y >= 0.0, mins.y, maxs.y),
            pick(plane.normal.z >= 0.0, mins.z, maxs.z),
        );
        let near = Vec3::new(
            pick(plane.normal.x < 0.0, mins.x, maxs.x),
            pick(plane.normal.y < 0.0, mins.y, maxs.y),
            pick(plane.normal.z < 0.0, mins.z, maxs.z),
        );
        if plane.signed_distance(far) >= 0.0 {
            stack.push(node.children[0]);
        }
        if plane.signed_distance(near) < 0.0 {
            stack.push(node.children[1]);
        }
    }
}

/// Sutherland-Hodgman: keeps the part of `poly` with `normal . p >= dist`.
fn chop(poly: &[Vec3], normal: Vec3, dist: f32, out: &mut Vec<Vec3>) {
    out.clear();
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let da = normal.dot(a) - dist;
        let db = normal.dot(b) - dist;
        if da >= 0.0 {
            out.push(a);
        }
        if (da >= 0.0) != (db >= 0.0) {
            let t = da / (da - db);
            out.push(a + (b - a) * t);
        }
    }
}

/// Clips triangles against one [`MarkProjector`] box, accumulating into reusable scratch buffers.
struct MarkClipper<'a> {
    proj: &'a MarkProjector,
    planes: [(Vec3, f32); 6],
    bounds_min: Vec3,
    bounds_max: Vec3,
    poly: &'a mut Vec<Vec3>,
    scratch: &'a mut Vec<Vec3>,
    out: &'a mut MarkFragments,
}

impl<'a> MarkClipper<'a> {
    fn new(
        proj: &'a MarkProjector,
        poly: &'a mut Vec<Vec3>,
        scratch: &'a mut Vec<Vec3>,
        out: &'a mut MarkFragments,
    ) -> Self {
        let (bounds_min, bounds_max) = proj.bounds();
        out.clear();
        Self {
            proj,
            planes: proj.planes(),
            bounds_min,
            bounds_max,
            poly,
            scratch,
            out,
        }
    }

    fn add_triangle(&mut self, tri: [Vec3; 3]) {
        let proj = self.proj;
        if self.out.triangle_count() >= MAX_MARK_TRIANGLES {
            return;
        }
        // Cheap per-triangle AABB rejection before normal/plane clipping (avoids clipping
        // thousands of distant triangles sharing an outdoor BSP leaf).
        let tri_min = tri[0].min(tri[1]).min(tri[2]);
        let tri_max = tri[0].max(tri[1]).max(tri[2]);
        if tri_max.cmplt(self.bounds_min).any() || tri_min.cmpgt(self.bounds_max).any() {
            return;
        }
        let face_normal = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
        let Some(face_normal) = face_normal.try_normalize() else {
            return;
        };
        // Faces seen from either winding: orient towards the projector, then backface-cull
        // surfaces turned away from it (`pd < -0.0001` in `ProjectDecalOntoWinding`, with a small
        // grazing margin so marks do not smear along perpendicular walls).
        let facing = face_normal.dot(proj.normal);
        let face_normal = if facing < 0.0 {
            -face_normal
        } else {
            face_normal
        };
        if facing.abs() < 0.1 {
            return;
        }
        // Only the side of the surface that faces the impact takes the mark.
        if face_normal.dot(proj.origin - tri[0]) < -proj.depth {
            return;
        }
        self.poly.clear();
        self.poly.extend_from_slice(&tri);
        for &(n, d) in &self.planes {
            chop(self.poly, n, d, self.scratch);
            std::mem::swap(self.poly, self.scratch);
            if self.poly.len() < 3 {
                return;
            }
        }
        let out = &mut *self.out;
        let base = out.positions.len() as u32;
        for &p in self.poly.iter() {
            out.positions.push(p);
            out.normals.push(face_normal);
            out.uvs.push(proj.uv(p));
        }
        for i in 1..(self.poly.len() as u32 - 1) {
            out.indices
                .extend_from_slice(&[base, base + i, base + i + 1]);
        }
    }
}

/// Projects `proj` onto the world faces of `bsp`, writing clipped mark polygons into
/// `scratch.fragments` and reusing all intermediate buffers.
pub fn project_mark_into(
    bsp: &BspMap,
    patches: &mut PatchCache,
    proj: &MarkProjector,
    scratch: &mut DecalProjectScratch,
) {
    let (bounds_min, bounds_max) = proj.bounds();
    faces_in_box_into(
        bsp,
        bounds_min,
        bounds_max,
        &mut scratch.faces,
        &mut scratch.seen,
        &mut scratch.stack,
    );
    let mut clipper = MarkClipper::new(
        proj,
        &mut scratch.poly,
        &mut scratch.scratch,
        &mut scratch.fragments,
    );
    for &face_index in &scratch.faces {
        let Some(face) = bsp.faces.get(face_index) else {
            continue;
        };
        if let Some(shader) = usize::try_from(face.shader_num)
            .ok()
            .and_then(|s| bsp.shaders.get(s))
            && (shader.surface_flags as u32 & NO_MARK_SURFACES != 0
                || shader.content_flags as u32 & CONTENTS_FOG != 0)
        {
            continue;
        }
        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                for tri in indices.as_chunks::<3>().0 {
                    let vert = |i: i32| usize::try_from(i).ok().and_then(|i| verts.get(i));
                    if let (Some(a), Some(b), Some(c)) = (vert(tri[0]), vert(tri[1]), vert(tri[2]))
                    {
                        clipper.add_triangle([a.position, b.position, c.position]);
                    }
                }
            }
            FaceType::Patch => {
                let Some(patch) = patches.get(bsp, face_index) else {
                    continue;
                };
                for tri in patch.indices.as_chunks::<3>().0 {
                    let vert = |i: u32| patch.vertices.get(i as usize).map(|v| v.position);
                    if let (Some(a), Some(b), Some(c)) = (vert(tri[0]), vert(tri[1]), vert(tri[2]))
                    {
                        clipper.add_triangle([a, b, c]);
                    }
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }
}

/// Projects `proj` onto the world faces of `bsp`, returning the clipped mark polygons.
#[must_use]
pub fn project_mark(bsp: &BspMap, patches: &mut PatchCache, proj: &MarkProjector) -> MarkFragments {
    let mut scratch = DecalProjectScratch::default();
    project_mark_into(bsp, patches, proj, &mut scratch);
    scratch.fragments
}

/// Projects `proj` onto the heightfield terrain triangles of an `.egw` world into
/// `scratch.fragments`, reusing intermediate clipping buffers.
pub fn project_egw_mark_into(
    egw: &EgwCollisionWorld,
    proj: &MarkProjector,
    scratch: &mut DecalProjectScratch,
) {
    let mut terrain_proj = *proj;
    // Hills and ridges curve relative to the tangent plane across large blast radii; use a
    // slightly deeper box than flat BSP walls so the downhill side of a scorch mark is not
    // clipped away prematurely.
    terrain_proj.depth = (proj.radius * 1.25).clamp(16.0, 96.0);
    let mut clipper = MarkClipper::new(
        &terrain_proj,
        &mut scratch.poly,
        &mut scratch.scratch,
        &mut scratch.fragments,
    );
    let (mins, maxs) = (clipper.bounds_min, clipper.bounds_max);
    egw.for_each_terrain_triangle_in_box(mins, maxs, |tri, surface_flags| {
        if surface_flags & NO_MARK_SURFACES != 0 {
            return;
        }
        clipper.add_triangle(tri);
    });
}

/// Projects `proj` onto the heightfield terrain triangles of an `.egw` world, draping
/// explosion scorch marks and impacts smoothly over hills and slopes.
#[must_use]
pub fn project_egw_mark(egw: &EgwCollisionWorld, proj: &MarkProjector) -> MarkFragments {
    let mut scratch = DecalProjectScratch::default();
    project_egw_mark_into(egw, proj, &mut scratch);
    scratch.fragments
}

/// Writes an unclipped single quad for `proj` into `out` (reusing its allocations).
pub fn flat_mark_into(proj: &MarkProjector, out: &mut MarkFragments) {
    out.clear();
    let r = proj.radius;
    let corners = [(-r, -r), (r, -r), (r, r), (-r, r)];
    for (u, v) in corners {
        let p = proj.origin + proj.axis_u * u + proj.axis_v * v;
        out.positions.push(p);
        out.normals.push(proj.normal);
        out.uvs.push(proj.uv(p));
    }
    out.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
}

/// Unclipped single quad for `proj` (no BSP loaded, or nothing received the mark).
#[must_use]
pub fn flat_mark(proj: &MarkProjector) -> MarkFragments {
    let mut out = MarkFragments::default();
    flat_mark_into(proj, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chopping_keeps_the_inside_of_the_plane() {
        let square = [
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(-1.0, 1.0, 0.0),
        ];
        let mut out = Vec::new();
        chop(&square, Vec3::X, 0.0, &mut out);
        assert_eq!(out.len(), 4);
        assert!(out.iter().all(|p| p.x >= -1e-6));
    }

    #[test]
    fn a_mark_on_a_wall_edge_is_clipped_to_the_wall() {
        let proj = MarkProjector::new(Vec3::new(0.0, 0.0, 0.0), Vec3::Z, 16.0, 0.0)
            .expect("valid projector");
        let mut scratch = DecalProjectScratch::default();
        let mut floor = MarkClipper::new(
            &proj,
            &mut scratch.poly,
            &mut scratch.scratch,
            &mut scratch.fragments,
        );
        // A floor that ends at x = 4: the mark must not overhang past it.
        let a = Vec3::new(-100.0, -100.0, 0.0);
        let b = Vec3::new(4.0, -100.0, 0.0);
        let c = Vec3::new(4.0, 100.0, 0.0);
        let d = Vec3::new(-100.0, 100.0, 0.0);
        floor.add_triangle([a, b, c]);
        floor.add_triangle([a, c, d]);
        let out = &scratch.fragments;
        assert!(!out.is_empty());
        assert!(
            out.positions
                .iter()
                .all(|p| p.x <= 4.0 + 1e-4 && p.x >= -16.0 - 1e-4)
        );
        assert!(out.positions.iter().all(|p| p.y.abs() <= 16.0 + 1e-4));
        assert!(
            out.uvs.iter().all(
                |uv| (0.0..=1.0 + 1e-4).contains(&uv.x) && (-1e-4..=1.0 + 1e-4).contains(&uv.y)
            )
        );
        // A wall perpendicular to the projector takes no mark.
        let mut side = MarkClipper::new(
            &proj,
            &mut scratch.poly,
            &mut scratch.scratch,
            &mut scratch.fragments,
        );
        side.add_triangle([
            Vec3::new(4.0, -10.0, -10.0),
            Vec3::new(4.0, 10.0, -10.0),
            Vec3::new(4.0, 10.0, 10.0),
        ]);
        assert!(scratch.fragments.is_empty());
    }

    #[test]
    fn flat_fallback_is_a_textured_quad() {
        let proj = MarkProjector::new(Vec3::new(5.0, 5.0, 5.0), Vec3::X, 4.0, 1.0)
            .expect("valid projector");
        let quad = flat_mark(&proj);
        assert_eq!(quad.triangle_count(), 2);
        for p in &quad.positions {
            assert!((p.x - 5.0).abs() < 1e-4, "quad lies in the impact plane");
        }
    }

    #[test]
    fn projector_rejects_non_finite_or_non_positive_inputs() {
        assert!(MarkProjector::new(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::Z, 8.0, 0.0).is_none());
        assert!(
            MarkProjector::new(Vec3::ZERO, Vec3::new(0.0, f32::INFINITY, 0.0), 8.0, 0.0).is_none()
        );
        assert!(MarkProjector::new(Vec3::ZERO, Vec3::Z, f32::NAN, 0.0).is_none());
        assert!(MarkProjector::new(Vec3::ZERO, Vec3::Z, 8.0, f32::NEG_INFINITY).is_none());
        assert!(MarkProjector::new(Vec3::ZERO, Vec3::Z, 0.0, 0.0).is_none());
        assert!(MarkProjector::new(Vec3::ZERO, Vec3::Z, -4.0, 0.0).is_none());
    }

    #[test]
    fn egw_mark_drapes_along_sloped_heightfield_hill() {
        use etgold_bsp::{
            EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest,
            EgwSunLight,
        };
        use etgold_physics::EgwHeightfieldData;

        // 17x17 heightfield over [0, 512]^2 with a steady 0.5 slope along +X (z = 0.5 * x).
        let res = 17_u32;
        let min_z = 0.0_f32;
        let max_z = 256.0_f32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for _gy in 0..res {
            for gx in 0..res {
                let norm = (gx as f32) / ((res - 1) as f32);
                samples.push((norm * f32::from(u16::MAX)).round() as u16);
            }
        }
        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 512.0,
            resolution: res,
            min_z,
            max_z,
            height_path: "maps/test/hill.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z,
            max_z,
            samples,
        };
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            scenario: None,
            name: "hill_test".to_owned(),
            world_mins: [0.0, 0.0, -64.0],
            world_maxs: [512.0, 512.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: vec![tile.clone()],
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        let egw =
            EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)]);
        let slope_normal = Vec3::new(-0.5, 0.0, 1.0).normalize();
        let proj = MarkProjector::new(Vec3::new(256.0, 256.0, 128.0), slope_normal, 64.0, 0.0)
            .expect("valid projector");
        let mark = project_egw_mark(&egw, &proj);
        assert!(
            mark.triangle_count() >= 4,
            "blast mark should span multiple terrain triangles, got {}",
            mark.triangle_count()
        );
        for (&p, &n) in mark.positions.iter().zip(&mark.normals) {
            let expected_z = 0.5 * p.x;
            assert!(
                (p.z - expected_z).abs() < 0.25,
                "vertex {p:?} should lie on sloped terrain z={expected_z}"
            );
            assert!(
                n.dot(slope_normal) > 0.999,
                "normal {n:?} should align with slope {slope_normal:?}"
            );
        }
    }
}
