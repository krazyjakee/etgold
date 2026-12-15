//! General prop collision for ETGold Worlds (`.egw`, GitHub #84): glTF nodes named `col_*`
//! compiled into convex [`EgwCollisionBrush`]es for every placed [`EgwInstance`].
//!
//! # The `col_*` convention
//!
//! * Any glTF **node** whose name starts with `col_` (case-insensitive) marks collision-only
//!   geometry. Keep it as an ordinary mesh node so DCC tools and viewers show it; the ETGold
//!   client does not draw `col_*` nodes.
//! * Each triangle **primitive** of such a node becomes **one convex brush**: the convex hull of
//!   its vertices (node transforms applied). Author every piece convex; a concave piece is filled
//!   in by its hull. Split L-shapes, walls with doorways, stairs, etc. into several `col_*` nodes.
//! * Pieces with more than [`MAX_HULL_INPUT_VERTICES`] distinct vertices, or whose hull needs
//!   more than [`MAX_HULL_FACES`] faces, collapse to the oriented box of their local AABB.
//! * Degenerate pieces (an AABB extent below [`MIN_PIECE_EXTENT`], coplanar vertices) or huge
//!   pieces (an extent above [`MAX_PIECE_EXTENT`]) are skipped with a warning; at most
//!   [`MAX_COLLISION_PIECES_PER_MODEL`] pieces are read per model.
//! * An optional surface keyword right after the prefix sets id Tech 3 surface flags on every
//!   face: `col_wood_*`, `col_metal_*`, `col_glass_*`, `col_grass_*`, `col_gravel_*`,
//!   `col_snow_*`, `col_roof_*`, `col_rubble_*`, `col_ladder_*` (climbable) and `col_slick_*`.
//!   All faces also carry `SURF_NODRAW`: the brushes are invisible collision hulls.
//! * **Solid vs clip.** A plain `col_*` piece is `CONTENTS_SOLID`: it stops players, vehicles,
//!   bullets, explosions, impact marks and the server's anti-wallhack line of sight, so it must
//!   hug geometry you can actually see (beams, slats, walls), never the air around it. A
//!   `col_clip_*` piece (`col_clip_wood_*`, `col_clip_metal_*`, ... take the same surface
//!   keywords after `clip_`) is `CONTENTS_PLAYERCLIP`: it only stops movement (`bg_pmove`
//!   infantry, `bg_vmove` vehicles, the bot navmesh) while shots, marks and LOS pass through.
//!   Use it for the coarse movement volume of see-through props (railings, ladders, lattice
//!   masts, tank traps, X-braces, table legs) and add thin solid pieces for the visible parts.
//!
//! * **Stock `.md3` / `.mdc` models** (#138) cannot carry `col_*` nodes: register a
//!   collision-only `.glb` (just `col_*` nodes) under the stock model's VFS path in
//!   `model_sources`. It is only read at compile time and need not be packaged.
//!
//! Each piece is transformed by the instance `origin`, `angles_deg` (`[pitch, yaw, roll]`, id
//! Tech 3 `AngleVectors` convention, model `+X` forward / `+Y` left / `+Z` up) and uniform
//! `scale`, gets its piece's contents (solid or clip, see above), outward face planes and axial
//! bevel planes (q3map `AddBrushBevels` axial pass: box traces are exact against boxes and prisms
//! rotated about Z). Edge bevels are not generated to keep manifests compact, so an axis-aligned
//! box sweeping past an oblique edge of a tilted hull (rocks, roof gables) may stop a few units
//! early.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use etgold_bsp::{
    EGW_HARD_COORD_BOUND, EgwBrushPlane, EgwCollisionBrush, EgwInstance, MAX_EGW_PLANES_PER_BRUSH,
};
use etgold_models::{GlbLimits, GlbScene};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_LADDER,
    SURF_METAL, SURF_NODRAW, SURF_ROOF, SURF_RUBBLE, SURF_SLICK, SURF_SNOW, SURF_WOOD,
    angle_vectors,
};
use glam::Vec3;

/// Node-name prefix marking collision-only glTF geometry.
pub const COLLISION_NODE_PREFIX: &str = "col_";
/// Keyword right after [`COLLISION_NODE_PREFIX`] marking a movement-only
/// (`CONTENTS_PLAYERCLIP`) piece: `col_clip_*`.
pub const COLLISION_CLIP_KEYWORD: &str = "clip";
/// Maximum `col_*` primitives read from a single model.
pub const MAX_COLLISION_PIECES_PER_MODEL: usize = 512;
/// Maximum distinct vertices hulled per piece (more: oriented AABB box).
pub const MAX_HULL_INPUT_VERTICES: usize = 64;
/// Maximum hull faces per piece before falling back to the oriented AABB box.
pub const MAX_HULL_FACES: usize = 40;
/// Minimum model-space AABB extent (id units) of a usable piece.
pub const MIN_PIECE_EXTENT: f32 = 0.5;
/// Maximum model-space AABB extent (id units) of a usable piece.
pub const MAX_PIECE_EXTENT: f32 = 16_384.0;
/// Largest `.glb` read from a model search directory.
const MAX_MODEL_FILE_BYTES: u64 = 64 << 20;
/// Normals within this cosine are the same plane direction.
const SAME_NORMAL_COS: f32 = 0.99999;

/// One planar face of a [`CollisionHull`]: outward unit normal, distance and its vertex loop
/// (indices into [`CollisionHull::vertices`], counter-clockwise around the normal).
#[derive(Debug, Clone, PartialEq)]
pub struct HullFace {
    /// Outward unit normal.
    pub normal: Vec3,
    /// Plane distance (`normal.dot(p) <= dist` inside).
    pub dist: f32,
    /// Boundary vertex loop.
    pub vertices: Vec<usize>,
}

/// A convex collision piece in model space (id Tech 3 Z-up).
#[derive(Debug, Clone, PartialEq)]
pub struct CollisionHull {
    /// Source node name.
    pub name: String,
    /// `SURF_*` flags applied to every face (always includes `SURF_NODRAW`).
    pub surface_flags: u32,
    /// `CONTENTS_*` of the compiled brush ([`collision_contents_for_name`]).
    pub contents: u32,
    /// Hull vertices.
    pub vertices: Vec<Vec3>,
    /// Hull faces.
    pub faces: Vec<HullFace>,
}

/// Result of [`compile_instance_collision`].
#[derive(Debug, Default, Clone)]
pub struct InstanceCollision {
    /// World-space brushes, in instance order.
    pub brushes: Vec<EgwCollisionBrush>,
    /// Distinct models that contributed collision.
    pub models_with_collision: usize,
    /// Instances that produced at least one brush.
    pub instances_with_collision: usize,
    /// Pieces skipped (degenerate transform, out of bounds, or brush budget exhausted).
    pub skipped_pieces: usize,
}

/// Name after `col_`, and whether it carries the `clip_` (movement-only) keyword.
fn split_clip_keyword(name: &str) -> (&str, bool) {
    let rest = name.get(COLLISION_NODE_PREFIX.len()..).unwrap_or("");
    let n = COLLISION_CLIP_KEYWORD.len();
    let is_clip = rest
        .get(..n)
        .is_some_and(|k| k.eq_ignore_ascii_case(COLLISION_CLIP_KEYWORD))
        && rest
            .as_bytes()
            .get(n)
            .is_none_or(|b| !b.is_ascii_alphabetic());
    if is_clip {
        (rest[n..].trim_start_matches('_'), true)
    } else {
        (rest, false)
    }
}

/// `CONTENTS_*` for a `col_*` node name: `CONTENTS_PLAYERCLIP` (movement only) for
/// `col_clip_*`, otherwise `CONTENTS_SOLID`.
#[must_use]
pub fn collision_contents_for_name(name: &str) -> u32 {
    if split_clip_keyword(name).1 {
        CONTENTS_PLAYERCLIP
    } else {
        CONTENTS_SOLID
    }
}

/// `SURF_*` flags for a `col_[clip_]<keyword>...` node name (always includes `SURF_NODRAW`).
#[must_use]
pub fn surface_flags_for_collision_name(name: &str) -> u32 {
    let rest = split_clip_keyword(name).0;
    let keyword: String = rest
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let material = match keyword.as_str() {
        "wood" => SURF_WOOD,
        "metal" => SURF_METAL,
        "glass" => SURF_GLASS,
        "grass" => SURF_GRASS,
        "gravel" => SURF_GRAVEL,
        "snow" => SURF_SNOW,
        "roof" => SURF_ROOF,
        "rubble" => SURF_RUBBLE,
        "ladder" => SURF_LADDER,
        "slick" => SURF_SLICK,
        _ => 0,
    };
    material | SURF_NODRAW
}

/// Whether a glTF node name marks collision-only geometry.
#[must_use]
pub fn is_collision_node_name(name: &str) -> bool {
    name.get(..COLLISION_NODE_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(COLLISION_NODE_PREFIX))
}

/// Read every `col_*` piece of a `.glb` as a model-space [`CollisionHull`].
///
/// # Errors
/// Returns a message when the `.glb` itself cannot be parsed; unusable pieces are skipped.
pub fn collision_hulls_from_glb(bytes: &[u8]) -> Result<Vec<CollisionHull>, String> {
    let mut scene =
        GlbScene::from_bytes(bytes, &GlbLimits::default()).map_err(|e| e.to_string())?;
    scene.convert_to_id_tech_axes();
    let mut hulls = Vec::new();
    for prim in &scene.primitives {
        let Some(name) = prim.node_name.as_deref() else {
            continue;
        };
        if !is_collision_node_name(name) {
            continue;
        }
        if hulls.len() >= MAX_COLLISION_PIECES_PER_MODEL {
            tracing::warn!(
                node = name,
                max = MAX_COLLISION_PIECES_PER_MODEL,
                "too many col_* pieces; ignoring the rest"
            );
            break;
        }
        // Only vertices referenced by triangles count.
        let points: Vec<Vec3> = prim
            .indices
            .iter()
            .filter_map(|&i| prim.positions.get(i as usize).copied())
            .collect();
        match build_convex_hull(&points) {
            Some((vertices, faces)) => hulls.push(CollisionHull {
                name: name.to_owned(),
                surface_flags: surface_flags_for_collision_name(name),
                contents: collision_contents_for_name(name),
                vertices,
                faces,
            }),
            None => tracing::warn!(node = name, "skipping degenerate or oversized col_* piece"),
        }
    }
    Ok(hulls)
}

/// Convex hull of `points` as `(vertices, faces)`; `None` for degenerate, non-finite or huge
/// input. More than [`MAX_HULL_INPUT_VERTICES`] distinct points (or more than
/// [`MAX_HULL_FACES`] faces) yield the AABB box instead.
#[must_use]
pub fn build_convex_hull(points: &[Vec3]) -> Option<(Vec<Vec3>, Vec<HullFace>)> {
    if points.is_empty() || points.iter().any(|p| !p.is_finite()) {
        return None;
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &p in points {
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let ext = hi - lo;
    if ext.min_element() < MIN_PIECE_EXTENT || ext.max_element() > MAX_PIECE_EXTENT {
        return None;
    }

    // Weld near-identical points (1/64 unit grid).
    let mut unique: Vec<Vec3> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for &p in points {
        let key = (p * 64.0).round().as_ivec3().to_array();
        if seen.insert(key) {
            unique.push(p);
            if unique.len() > MAX_HULL_INPUT_VERTICES {
                break;
            }
        }
    }
    let eps = (ext.max_element() * 1e-4).max(0.01);
    if unique.len() <= MAX_HULL_INPUT_VERTICES
        && let Some(hull) = hull_by_support_planes(&unique, eps)
        && hull.1.len() <= MAX_HULL_FACES
    {
        return Some(hull);
    }
    let corners: Vec<Vec3> = (0..8)
        .map(|i| {
            Vec3::new(
                if i & 1 != 0 { hi.x } else { lo.x },
                if i & 2 != 0 { hi.y } else { lo.y },
                if i & 4 != 0 { hi.z } else { lo.z },
            )
        })
        .collect();
    hull_by_support_planes(&corners, eps)
}

/// Brute-force hull for small point sets: every triple spanning a supporting plane is a face.
fn hull_by_support_planes(points: &[Vec3], eps: f32) -> Option<(Vec<Vec3>, Vec<HullFace>)> {
    let n = points.len();
    if n < 4 {
        return None;
    }
    let scale = points
        .iter()
        .fold(0.0f32, |m, p| m.max((*p - points[0]).length()));
    let min_area = (scale * scale * 1e-7).max(1e-6);
    let mut planes: Vec<(Vec3, f32)> = Vec::new();
    for (i, &pi) in points.iter().enumerate() {
        for (j, &pj) in points.iter().enumerate().skip(i + 1) {
            let ej = pj - pi;
            for &pk in &points[j + 1..] {
                let raw = ej.cross(pk - pi);
                let len = raw.length();
                if !len.is_finite() || len <= min_area {
                    continue;
                }
                let nrm = raw / len;
                let d = nrm.dot(pi);
                let mut max_s = 0.0f32;
                let mut min_s = 0.0f32;
                let mut interior = false;
                for p in points {
                    let s = nrm.dot(*p) - d;
                    if s > max_s {
                        max_s = s;
                    } else if s < min_s {
                        min_s = s;
                    }
                    if max_s > eps && min_s < -eps {
                        interior = true;
                        break;
                    }
                }
                if interior {
                    continue;
                }
                if max_s <= eps {
                    push_unique_plane(&mut planes, nrm, d + max_s, eps);
                }
                if min_s >= -eps {
                    push_unique_plane(&mut planes, -nrm, -(d + min_s), eps);
                }
            }
        }
    }
    if planes.len() < 4 {
        return None;
    }

    // Keep only referenced vertices and build counter-clockwise loops.
    let mut used = vec![false; n];
    let mut faces = Vec::with_capacity(planes.len());
    for &(normal, dist) in &planes {
        let mut on: Vec<usize> = (0..n)
            .filter(|&i| (normal.dot(points[i]) - dist).abs() <= eps * 2.0)
            .collect();
        if on.len() < 3 {
            continue;
        }
        let c = on.iter().map(|&i| points[i]).sum::<Vec3>() / on.len() as f32;
        let u = normal.any_orthonormal_vector();
        let v = normal.cross(u);
        on.sort_by(|&a, &b| {
            let pa = points[a] - c;
            let pb = points[b] - c;
            let aa = pa.dot(v).atan2(pa.dot(u));
            let ab = pb.dot(v).atan2(pb.dot(u));
            aa.total_cmp(&ab)
        });
        for &i in &on {
            used[i] = true;
        }
        faces.push(HullFace {
            normal,
            dist,
            vertices: on,
        });
    }
    if faces.len() < 4 {
        return None;
    }
    let mut remap = vec![usize::MAX; n];
    let mut verts = Vec::new();
    for ((&p, &is_used), slot) in points.iter().zip(&used).zip(&mut remap) {
        if is_used {
            *slot = verts.len();
            verts.push(p);
        }
    }
    for face in &mut faces {
        for idx in &mut face.vertices {
            *idx = remap[*idx];
        }
    }
    Some((verts, faces))
}

fn push_unique_plane(planes: &mut Vec<(Vec3, f32)>, n: Vec3, d: f32, eps: f32) {
    if planes
        .iter()
        .any(|&(pn, pd)| pn.dot(n) >= SAME_NORMAL_COS && (pd - d).abs() <= eps * 4.0)
    {
        return;
    }
    planes.push((n, d));
}

/// Snap near-zero normal components (rotation round-off such as `cos(90°)`) and renormalise.
fn clean_normal(n: Vec3) -> Vec3 {
    let snapped = Vec3::new(
        if n.x.abs() < 1e-5 { 0.0 } else { n.x },
        if n.y.abs() < 1e-5 { 0.0 } else { n.y },
        if n.z.abs() < 1e-5 { 0.0 } else { n.z },
    );
    snapped.try_normalize().unwrap_or(n)
}

/// World-space brushes for `hulls` placed by `inst`. Pieces whose transform is non-finite or
/// leaves `±EGW_HARD_COORD_BOUND` are skipped (counted in the returned `usize`).
#[must_use]
pub fn instance_brushes(
    hulls: &[CollisionHull],
    inst: &EgwInstance,
) -> (Vec<EgwCollisionBrush>, usize) {
    let origin = Vec3::from_array(inst.origin);
    let angles = Vec3::from_array(inst.angles_deg);
    let scale = inst.scale;
    if !origin.is_finite() || !angles.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return (Vec::new(), hulls.len());
    }
    let (fwd, right, up) = angle_vectors(angles);
    let left = -right;
    let xf = |v: Vec3| origin + (fwd * v.x + left * v.y + up * v.z) * scale;
    let rot = |n: Vec3| clean_normal(fwd * n.x + left * n.y + up * n.z);

    let mut out = Vec::with_capacity(hulls.len());
    let mut skipped = 0;
    for hull in hulls {
        let verts: Vec<Vec3> = hull.vertices.iter().map(|&v| xf(v)).collect();
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &v in &verts {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        if !lo.is_finite()
            || !hi.is_finite()
            || lo.min_element() < -EGW_HARD_COORD_BOUND
            || hi.max_element() > EGW_HARD_COORD_BOUND
        {
            skipped += 1;
            continue;
        }
        let support = |n: Vec3| {
            verts
                .iter()
                .fold(f32::NEG_INFINITY, |m, v| m.max(n.dot(*v)))
        };

        let mut planes: Vec<(Vec3, f32)> = Vec::with_capacity(hull.faces.len() + 6);
        for face in &hull.faces {
            let n = rot(face.normal);
            planes.push((n, support(n)));
        }
        // Axial bevels (exact for any box trace against yaw-only hulls).
        for (axis, d) in [
            (Vec3::X, hi.x),
            (Vec3::NEG_X, -lo.x),
            (Vec3::Y, hi.y),
            (Vec3::NEG_Y, -lo.y),
            (Vec3::Z, hi.z),
            (Vec3::NEG_Z, -lo.z),
        ] {
            if !planes.iter().any(|(n, _)| n.dot(axis) >= SAME_NORMAL_COS) {
                planes.push((axis, d));
            }
        }
        planes.truncate(MAX_EGW_PLANES_PER_BRUSH);
        out.push(EgwCollisionBrush {
            mins: lo.to_array(),
            maxs: hi.to_array(),
            contents: hull.contents,
            planes: planes
                .into_iter()
                .map(|(n, d)| EgwBrushPlane {
                    normal: n.to_array(),
                    dist: d,
                    surface_flags: hull.surface_flags,
                })
                .collect(),
        });
    }
    (out, skipped)
}

/// Look up the `.glb` bytes of `model_path`: exact (then case-insensitive) key in `sources`,
/// then `<dir>/<model_path>` in each search directory (relative, `..`-free paths only).
fn find_model_bytes<'a>(
    model_path: &str,
    sources: &'a BTreeMap<String, Vec<u8>>,
    search_dirs: &[PathBuf],
) -> Option<std::borrow::Cow<'a, [u8]>> {
    if let Some(bytes) = sources.get(model_path) {
        return Some(std::borrow::Cow::Borrowed(bytes));
    }
    if let Some((_, bytes)) = sources
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(model_path))
    {
        return Some(std::borrow::Cow::Borrowed(bytes));
    }
    let rel = Path::new(model_path);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    for dir in search_dirs {
        let path = dir.join(rel);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_MODEL_FILE_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(path) {
            return Some(std::borrow::Cow::Owned(bytes));
        }
    }
    None
}

/// Compile `col_*` collision for every instance whose `.glb` is available at compile time
/// (`sources` keyed by VFS path, or a file under one of `search_dirs`), emitting at most
/// `max_brushes` brushes. Instances of unavailable or collision-less models get none.
#[must_use]
pub fn compile_instance_collision(
    instances: &[EgwInstance],
    sources: &BTreeMap<String, Vec<u8>>,
    search_dirs: &[PathBuf],
    max_brushes: usize,
) -> InstanceCollision {
    compile_model_collision(instances, sources, search_dirs, max_brushes, false)
}

/// Stock model proxies use only explicit source bytes and the remaining brush budget.
pub(crate) fn compile_proxy_instance_collision(
    instances: &[EgwInstance],
    sources: &BTreeMap<String, Vec<u8>>,
    max_brushes: usize,
) -> InstanceCollision {
    compile_model_collision(instances, sources, &[], max_brushes, true)
}

fn compile_model_collision(
    instances: &[EgwInstance],
    sources: &BTreeMap<String, Vec<u8>>,
    search_dirs: &[PathBuf],
    max_brushes: usize,
    proxy: bool,
) -> InstanceCollision {
    let kind = if proxy { "proxy prop" } else { "prop" };
    let mut cache: BTreeMap<&str, Vec<CollisionHull>> = BTreeMap::new();
    let mut result = InstanceCollision::default();
    for inst in instances {
        let path = inst.model_path.as_str();
        let is_proxy = path
            .rsplit_once('.')
            .is_none_or(|(_, ext)| !ext.eq_ignore_ascii_case("glb"));
        if is_proxy != proxy {
            continue;
        }
        let hulls = cache.entry(path).or_insert_with(|| {
            let Some(bytes) = find_model_bytes(path, sources, search_dirs) else {
                if !proxy {
                    tracing::debug!(model = path, "prop model unavailable at compile time");
                }
                return Vec::new();
            };
            let hulls = collision_hulls_from_glb(&bytes).unwrap_or_else(|err| {
                tracing::warn!(model = path, %err, "cannot read {kind} collision");
                Vec::new()
            });
            if !hulls.is_empty() {
                result.models_with_collision += 1;
            }
            hulls
        });
        if hulls.is_empty() {
            continue;
        }
        let (brushes, skipped) = instance_brushes(hulls, inst);
        result.skipped_pieces += skipped;
        let room = max_brushes.saturating_sub(result.brushes.len());
        if brushes.len() > room {
            result.skipped_pieces += brushes.len() - room;
            tracing::warn!(
                model = path,
                max_brushes,
                "{kind} collision brush budget exhausted; remaining pieces skipped"
            );
        }
        if room > 0 && !brushes.is_empty() {
            result.instances_with_collision += 1;
        }
        result.brushes.extend(brushes.into_iter().take(room));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};

    fn test_prop_glb() -> Vec<u8> {
        let mut b = GlbBuilder::new();
        let mat = b.add_material("stone", [0.5, 0.5, 0.5, 1.0], 0.0, 0.9);
        let mut geo = GeoAccum::default();
        geo.push_box(Vec3::new(-32.0, -16.0, 0.0), Vec3::new(32.0, 16.0, 64.0));
        let render = b.add_mesh("wall", &geo, mat).expect("mesh");
        let (v, t) = oriented_box_mesh(
            Vec3::new(0.0, 0.0, 32.0),
            [Vec3::X, Vec3::Y, Vec3::Z],
            Vec3::new(32.0, 16.0, 32.0),
        );
        let col = b.add_collision_mesh("col_wall", &v, &t).expect("col");
        let flat = b
            .add_collision_mesh(
                "col_flat",
                &[
                    Vec3::ZERO,
                    Vec3::X * 10.0,
                    Vec3::Y * 10.0,
                    Vec3::new(10.0, 10.0, 0.0),
                ],
                &[[0, 1, 2], [1, 3, 2]],
            )
            .expect("flat");
        let n0 = b.add_node("wall", Some(render), Vec3::ZERO, Vec::new());
        let n1 = b.add_node(
            "col_wood_wall",
            Some(col),
            Vec3::new(100.0, 0.0, 0.0),
            Vec::new(),
        );
        let n2 = b.add_node("COL_flat", Some(flat), Vec3::ZERO, Vec::new());
        b.finish(vec![n0, n1, n2]).expect("glb")
    }

    #[test]
    fn clip_keyword_selects_movement_only_contents_and_keeps_surface() {
        assert_eq!(collision_contents_for_name("col_wood_beam"), CONTENTS_SOLID);
        assert_eq!(collision_contents_for_name("col_beam"), CONTENTS_SOLID);
        assert_eq!(
            collision_contents_for_name("col_clip_metal_trap"),
            CONTENTS_PLAYERCLIP
        );
        assert_eq!(
            collision_contents_for_name("COL_Clip_rail"),
            CONTENTS_PLAYERCLIP
        );
        assert_eq!(collision_contents_for_name("col_clip"), CONTENTS_PLAYERCLIP);
        // `clip` must be a whole keyword.
        assert_eq!(collision_contents_for_name("col_clipboard"), CONTENTS_SOLID);
        assert_eq!(
            surface_flags_for_collision_name("col_clip_metal_trap"),
            SURF_METAL | SURF_NODRAW
        );
        assert_eq!(
            surface_flags_for_collision_name("col_clip_ladder_climb"),
            SURF_LADDER | SURF_NODRAW
        );
        assert_eq!(
            surface_flags_for_collision_name("col_clip_rail"),
            SURF_NODRAW
        );

        let mut b = GlbBuilder::new();
        let (v, t) = oriented_box_mesh(Vec3::ZERO, [Vec3::X, Vec3::Y, Vec3::Z], Vec3::splat(8.0));
        let solid = b
            .add_collision_mesh("col_metal_beam", &v, &t)
            .expect("solid");
        let clip = b
            .add_collision_mesh("col_clip_metal_trap", &v, &t)
            .expect("clip");
        let n0 = b.add_node("col_metal_beam", Some(solid), Vec3::ZERO, Vec::new());
        let n1 = b.add_node("col_clip_metal_trap", Some(clip), Vec3::ZERO, Vec::new());
        let hulls = collision_hulls_from_glb(&b.finish(vec![n0, n1]).expect("glb")).expect("hulls");
        let inst = EgwInstance {
            model_path: "models/test.glb".to_owned(),
            origin: [0.0, 0.0, 64.0],
            angles_deg: [0.0, 0.0, 0.0],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        };
        let (brushes, _) = instance_brushes(&hulls, &inst);
        let contents: Vec<u32> = brushes.iter().map(|b| b.contents).collect();
        assert_eq!(contents, [CONTENTS_SOLID, CONTENTS_PLAYERCLIP]);
    }

    #[test]
    fn col_nodes_compile_to_transformed_beveled_brushes() {
        let hulls = collision_hulls_from_glb(&test_prop_glb()).expect("hulls");
        assert_eq!(hulls.len(), 1, "flat piece must be rejected");
        assert_eq!(hulls[0].faces.len(), 6);
        assert_eq!(hulls[0].surface_flags, SURF_WOOD | SURF_NODRAW);

        let inst = EgwInstance {
            model_path: "models/test.glb".to_owned(),
            origin: [1000.0, 0.0, 50.0],
            angles_deg: [0.0, 90.0, 0.0],
            scale: 2.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        };
        let (brushes, skipped) = instance_brushes(&hulls, &inst);
        assert_eq!(skipped, 0);
        let b = &brushes[0];
        // Local x in [68, 132] rotated 90 deg onto +Y and scaled x2 -> y in [136, 264];
        // local y in [-16, 16] lands on -X -> x in 1000 +- 32.
        assert!((b.mins[0] - (1000.0 - 32.0)).abs() < 0.01, "{:?}", b.mins);
        assert!((b.mins[1] - 136.0).abs() < 0.01, "{:?}", b.mins);
        assert!((b.maxs[1] - 264.0).abs() < 0.01, "{:?}", b.maxs);
        assert!((b.maxs[2] - (50.0 + 128.0)).abs() < 0.01);
        assert_eq!(b.contents, CONTENTS_SOLID);
        // Yaw 90 keeps the box axial: exactly 6 planes, all outward.
        assert_eq!(b.planes.len(), 6);
        let center = (Vec3::from_array(b.mins) + Vec3::from_array(b.maxs)) * 0.5;
        for p in &b.planes {
            assert!(Vec3::from_array(p.normal).dot(center) < p.dist);
        }

        // A 30 degree yaw adds 4 axial bevels.
        let mut yawed = inst.clone();
        yawed.angles_deg = [0.0, 30.0, 0.0];
        let (brushes, _) = instance_brushes(&hulls, &yawed);
        assert_eq!(brushes[0].planes.len(), 10);
    }

    #[test]
    fn hull_rejects_degenerate_and_huge_input_and_caps_vertices() {
        assert!(build_convex_hull(&[Vec3::ZERO; 5]).is_none());
        assert!(build_convex_hull(&[Vec3::NAN, Vec3::ONE, Vec3::X, Vec3::Y]).is_none());
        let huge = [Vec3::ZERO, Vec3::X * 1e6, Vec3::Y * 10.0, Vec3::Z * 10.0];
        assert!(build_convex_hull(&huge).is_none());
        // Tetrahedron: 4 faces.
        let tet = [Vec3::ZERO, Vec3::X * 10.0, Vec3::Y * 10.0, Vec3::Z * 10.0];
        let (v, f) = build_convex_hull(&tet).expect("tetrahedron");
        assert_eq!((v.len(), f.len()), (4, 4));
        // Interior points are dropped.
        let mut cube: Vec<Vec3> = (0..8)
            .map(|i| Vec3::new((i & 1) as f32, ((i >> 1) & 1) as f32, (i >> 2) as f32) * 8.0)
            .collect();
        cube.push(Vec3::splat(4.0));
        let (v, f) = build_convex_hull(&cube).expect("cube");
        assert_eq!((v.len(), f.len()), (8, 6));
    }
}
