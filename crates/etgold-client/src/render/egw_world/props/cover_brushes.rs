use std::collections::BTreeMap;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;
use bevy::prelude::*;
use etgold_bsp::EgwCollisionBrush;

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::models::build_compact_indices;

/// Default spatial chunk width (Quake units) for batching static cover collision brushes.
pub const DEFAULT_COVER_BRUSH_CHUNK_SIZE: f32 = 2048.0;

/// Brush face surface flags that clip adjacent faces but never emit visible triangles.
const NON_DRAWING_BRUSH_FACE: u32 =
    etgold_physics::SURF_NODRAW | etgold_physics::SURF_SKIP | etgold_physics::SURF_HINT;

/// Distance (Quake units) within which a clipped face lies on another brush plane.
const BRUSH_FACE_PLANE_EPSILON: f32 = 0.05;

/// One spatial-grid chunk of merged static cover [`EgwCollisionBrush`] geometry sharing a single
/// `RENDER_WORLD` mesh and draw call.
#[derive(Debug)]
pub struct ChunkedCoverBrushMesh {
    /// Spatial chunk coordinates `(cx, cy)` in id Tech 3 XY space.
    pub chunk: (i32, i32),
    /// Number of solid drawable brushes merged into [`Self::mesh`].
    pub brush_count: usize,
    /// Merged `RENDER_WORLD` mesh in Bevy Y-up world space.
    pub mesh: Mesh,
}

#[derive(Default)]
struct BrushChunkAccum {
    brush_count: usize,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Merge solid static `brushes` into one `RENDER_WORLD` mesh per `chunk_size × chunk_size` XY
/// spatial chunk so cover brushes share one draw call per chunk instead of one entity per brush.
#[must_use]
pub fn build_chunked_cover_brush_meshes(
    brushes: &[EgwCollisionBrush],
    chunk_size: f32,
) -> Vec<ChunkedCoverBrushMesh> {
    build_chunked_cover_brush_meshes_filtered(brushes, chunk_size, |_| false)
}

/// Like [`build_chunked_cover_brush_meshes`], skipping any brush index for which `skip_brush`
/// returns `true` (e.g. brushes already rendered with custom stock Q3 shaders).
#[must_use]
pub fn build_chunked_cover_brush_meshes_filtered(
    brushes: &[EgwCollisionBrush],
    chunk_size: f32,
    mut skip_brush: impl FnMut(usize) -> bool,
) -> Vec<ChunkedCoverBrushMesh> {
    let valid_chunk = if chunk_size.is_finite() && chunk_size >= 64.0 {
        chunk_size
    } else {
        DEFAULT_COVER_BRUSH_CHUNK_SIZE
    };
    let mut chunks: BTreeMap<(i32, i32), BrushChunkAccum> = BTreeMap::new();

    for (brush_index, brush) in brushes.iter().enumerate() {
        if brush.contents & etgold_physics::CONTENTS_SOLID == 0 || skip_brush(brush_index) {
            continue;
        }
        let lo = Vec3::from_array(brush.mins);
        let hi = Vec3::from_array(brush.maxs);
        if !lo.is_finite() || !hi.is_finite() {
            continue;
        }
        let center = (lo + hi) * 0.5;
        let chunk_key = (
            (center.x / valid_chunk).floor() as i32,
            (center.y / valid_chunk).floor() as i32,
        );
        let accum = chunks.entry(chunk_key).or_default();
        if append_brush_geometry(brush, lo, hi, accum) {
            accum.brush_count += 1;
        }
    }

    chunks
        .into_iter()
        .filter_map(|(chunk, accum)| {
            if accum.indices.is_empty() {
                return None;
            }
            let vertex_count = accum.positions.len();
            let mut mesh = Mesh::new(
                PrimitiveTopology::TriangleList,
                RenderAssetUsages::RENDER_WORLD,
            );
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, accum.positions);
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, accum.normals);
            mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, accum.uvs);
            mesh.insert_indices(build_compact_indices(accum.indices, vertex_count));
            Some(ChunkedCoverBrushMesh {
                chunk,
                brush_count: accum.brush_count,
                mesh,
            })
        })
        .collect()
}

fn append_brush_geometry(
    brush: &EgwCollisionBrush,
    lo: Vec3,
    hi: Vec3,
    accum: &mut BrushChunkAccum,
) -> bool {
    let planes: Vec<(Vec3, f32, u32)> = if brush.planes.is_empty() {
        vec![
            (Vec3::X, hi.x, 0),
            (Vec3::NEG_X, -lo.x, 0),
            (Vec3::Y, hi.y, 0),
            (Vec3::NEG_Y, -lo.y, 0),
            (Vec3::Z, hi.z, 0),
            (Vec3::NEG_Z, -lo.z, 0),
        ]
    } else {
        brush
            .planes
            .iter()
            .filter_map(|p| {
                let n = Vec3::from_array(p.normal);
                let len = n.length();
                (n.is_finite() && p.dist.is_finite() && len > 0.7)
                    .then(|| (n / len, p.dist / len, p.surface_flags))
            })
            .collect()
    };
    if planes.len() < 4 || planes.len() > 64 {
        return false;
    }
    if planes
        .iter()
        .all(|&(_, _, flags)| flags & NON_DRAWING_BRUSH_FACE != 0)
    {
        return false;
    }

    let box_center = (lo + hi) * 0.5;
    let extent = (hi - lo).length().clamp(1.0, 262_144.0);
    let before_indices = accum.indices.len();

    for (i, &(n, dist, flags)) in planes.iter().enumerate() {
        if flags & NON_DRAWING_BRUSH_FACE != 0 {
            continue;
        }
        let up = if n.z.abs() > 0.9 { Vec3::X } else { Vec3::Z };
        let right = up.cross(n).normalize();
        let up = n.cross(right);
        let center = box_center - n * (n.dot(box_center) - dist);
        let mut winding = vec![
            center + (right + up) * extent,
            center + (-right + up) * extent,
            center + (-right - up) * extent,
            center + (right - up) * extent,
        ];
        for (j, &(other_n, other_d, _)) in planes.iter().enumerate() {
            if i == j || winding.is_empty() {
                continue;
            }
            winding = clip_brush_winding(&winding, other_n, other_d);
        }
        if winding.len() < 3 || brush_winding_area(&winding) < 0.01 {
            continue;
        }
        let lies_on_other_plane = planes.iter().enumerate().any(|(j, &(m, d, f))| {
            if i == j {
                return false;
            }
            if m.dot(n) > 0.999 && (j > i || f & NON_DRAWING_BRUSH_FACE != 0) {
                return false;
            }
            winding
                .iter()
                .all(|p| (m.dot(*p) - d).abs() <= BRUSH_FACE_PLANE_EPSILON)
        });
        if lies_on_other_plane {
            continue;
        }
        let Ok(base) = u32::try_from(accum.positions.len()) else {
            break;
        };
        let bevy_n = et_to_bevy_normal(n);
        let abs_n = bevy_n.abs();
        for p in &winding {
            let bp = et_to_bevy_pos(*p);
            accum.positions.push(bp.to_array());
            accum.normals.push(bevy_n.to_array());
            accum.uvs.push(if abs_n.y >= abs_n.x && abs_n.y >= abs_n.z {
                [bp.x / 128.0, bp.z / 128.0]
            } else if abs_n.x >= abs_n.z {
                [bp.z / 128.0, -bp.y / 128.0]
            } else {
                [bp.x / 128.0, -bp.y / 128.0]
            });
        }
        let a = winding[0];
        let flip = (winding[1] - a).cross(winding[2] - a).dot(n) < 0.0;
        for k in 1..(winding.len() - 1) {
            if flip {
                accum
                    .indices
                    .extend_from_slice(&[base, base + k as u32 + 1, base + k as u32]);
            } else {
                accum
                    .indices
                    .extend_from_slice(&[base, base + k as u32, base + k as u32 + 1]);
            }
        }
    }

    accum.indices.len() > before_indices
}

fn clip_brush_winding(points: &[Vec3], normal: Vec3, dist: f32) -> Vec<Vec3> {
    const EPS: f32 = 1e-3;
    let mut out = Vec::with_capacity(points.len() + 1);
    let len = points.len();
    for i in 0..len {
        let a = points[i];
        let b = points[(i + 1) % len];
        let da = normal.dot(a) - dist;
        let db = normal.dot(b) - dist;
        if da <= EPS {
            out.push(a);
        }
        if (da > EPS && db < -EPS) || (da < -EPS && db > EPS) {
            let t = da / (da - db);
            out.push(a.lerp(b, t));
        }
    }
    out
}

fn brush_winding_area(points: &[Vec3]) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let a = points[0];
    let mut sum = Vec3::ZERO;
    for i in 1..(points.len() - 1) {
        sum += (points[i] - a).cross(points[i + 1] - a);
    }
    0.5 * sum.length()
}
