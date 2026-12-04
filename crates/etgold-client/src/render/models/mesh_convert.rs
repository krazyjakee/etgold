use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, TagPose, TagTransform};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};

/// Bevy rotation for an ET basis (`[forward, left, up]` columns, Z-up model space).
#[must_use]
pub fn et_axis_to_bevy_rotation(axis: glam::Mat3) -> Quat {
    tag_pose_to_bevy(&TagPose {
        origin: glam::Vec3::ZERO,
        axis,
    })
    .rotation
}

/// Bevy local scale for an ET model-space scale (`modelscale_vec`, X/Y/Z in Z-up space).
///
/// Non-finite or near-zero (`< 1e-4`) components fall back to `1.0` so untrusted server/model
/// scales never produce singular or NaN transforms.
#[must_use]
pub fn et_scale_to_bevy(scale: glam::Vec3) -> Vec3 {
    let sanitize = |v: f32| {
        let a = v.abs();
        if a.is_finite() && a >= 1e-4 { a } else { 1.0 }
    };
    Vec3::new(sanitize(scale.x), sanitize(scale.z), sanitize(scale.y))
}

/// Reverse id Tech 3 / W:ET clockwise (`CW`) triangle winding to Bevy's counter-clockwise (`CCW`)
/// front-face convention in place (`[i0, i1, i2]` -> `[i0, i2, i1]`).
///
/// Quake 3 / W:ET `.md3`, `.mdc`, `.mdm`, and `.mds` models are authored with CW front faces
/// (the stock renderer calls `glCullFace(GL_FRONT)`). Because [`et_to_bevy_pos`] is a proper
/// rotation (`det = +1`), keeping raw model indices makes single-sided `CullMode::Front`
/// materials cull the outer shell and render vehicles, props, and characters inside out.
pub fn flip_q3_triangle_winding(indices: &mut [u32]) {
    for tri in indices.as_chunks_mut::<3>().0 {
        tri.swap(1, 2);
    }
}

/// Computes a finite, unit-length tangent orthogonal to `normal` with positive handedness (`+1.0`),
/// used as a fallback when MikkTSpace encounters degenerate UVs or zero-area triangles.
#[inline]
pub(crate) fn fallback_orthogonal_tangent(normal: Vec3) -> [f32; 4] {
    let n = normal.normalize_or(Vec3::Y);
    let ref_axis = if n.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let t = ref_axis.cross(n).normalize_or(Vec3::X);
    [t.x, t.y, t.z, 1.0]
}

/// Ensures `mesh` carries a valid, finite, non-degenerate [`Mesh::ATTRIBUTE_TANGENT`] attribute
/// matching Bevy's MikkTSpace normal-map convention (`T` along `+dP/du`, `B = w * (N × T)` along
/// `-dP/dv`), replacing any zero/degenerate UV vertices with [`fallback_orthogonal_tangent`].
pub(crate) fn ensure_valid_mesh_tangents(mesh: &mut Mesh) {
    let normals: Vec<Vec3> = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(ns)) => ns
            .iter()
            .map(|&n| Vec3::from_array(n).normalize_or(Vec3::Y))
            .collect(),
        _ => return,
    };
    let vert_count = normals.len();
    if vert_count == 0 {
        return;
    }

    let _ = mesh.generate_tangents();
    if let Some(VertexAttributeValues::Float32x4(tangents)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_TANGENT)
        && tangents.len() == vert_count
    {
        for (dst, &n) in tangents.iter_mut().zip(&normals) {
            let t = Vec3::new(dst[0], dst[1], dst[2]);
            let w = dst[3];
            let valid = t.is_finite()
                && w.is_finite()
                && w.abs() >= 0.5
                && t.length_squared() >= 1e-6
                && t.cross(n).length_squared() >= 1e-6;
            if !valid {
                *dst = fallback_orthogonal_tangent(n);
            }
        }
        return;
    }

    let fallback: Vec<[f32; 4]> = normals
        .into_iter()
        .map(fallback_orthogonal_tangent)
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, fallback);
}

/// Pack triangle indices as [`Indices::U16`] whenever `vertex_count <= usize::from(u16::MAX) + 1`
/// (65,536 vertices, indices `0..=u16::MAX`), halving index buffer memory and falling back to
/// [`Indices::U32`] for larger meshes.
#[must_use]
pub(crate) fn build_compact_indices(indices: Vec<u32>, vertex_count: usize) -> Indices {
    let max_u16 = u32::from(u16::MAX);
    if vertex_count <= usize::from(u16::MAX) + 1 && indices.iter().all(|&i| i <= max_u16) {
        Indices::U16(indices.into_iter().map(|i| i as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a Bevy Y-up [`Mesh`] with explicit
/// asset usage (`RENDER_WORLD` for static props vs `MAIN_WORLD | RENDER_WORLD` for CPU-mutated
/// meshes), optional compact `Indices::U16`, and optional MikkTSpace tangent generation.
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh_with_options(
    eval: &EvaluatedMesh,
    usage: RenderAssetUsages,
    compact_indices: bool,
    needs_tangents: bool,
) -> Mesh {
    let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, usage);

    let positions: Vec<[f32; 3]> = eval
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = eval
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = eval.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();
    let mut indices = eval.indices.clone();
    flip_q3_triangle_winding(&mut indices);

    let vert_count = positions.len();
    let colors = vec![[1.0_f32; 4]; vert_count];
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    // Unified `VERTEX_COLORS` attribute shares `q3_enhanced.wgsl` pipelines with world batches.
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    let mesh_indices = if compact_indices {
        build_compact_indices(indices, vert_count)
    } else {
        Indices::U32(indices)
    };
    mesh.insert_indices(mesh_indices);
    if needs_tangents {
        // Generate MikkTSpace tangents (with orthogonal fallback for degenerate UVs) when the
        // surface's material actually samples a normal or height/POM map.
        ensure_valid_mesh_tangents(&mut mesh);
    }
    mesh
}

/// Convert a static Z-up [`EvaluatedMesh`] into a GPU-only (`RENDER_WORLD`) Bevy Y-up [`Mesh`]
/// with compact [`Indices::U16`] when `verts <= 65535` and normal-map-gated MikkTSpace tangents.
#[must_use]
pub fn evaluated_static_mesh_to_bevy_mesh(eval: &EvaluatedMesh, needs_tangents: bool) -> Mesh {
    evaluated_mesh_to_bevy_mesh_with_options(
        eval,
        RenderAssetUsages::RENDER_WORLD,
        true,
        needs_tangents,
    )
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a compact CPU-skinned Bevy Y-up
/// [`Mesh`] (`MAIN_WORLD | RENDER_WORLD`, [`Indices::U16`] when `verts <= 65535`, omitting
/// constant-white `ATTRIBUTE_COLOR` and stale frame-0 `ATTRIBUTE_TANGENT`: 32 B/vert vs 64 B/vert).
#[must_use]
pub fn evaluated_cpu_skinned_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    let positions: Vec<[f32; 3]> = eval
        .positions
        .iter()
        .map(|&p| et_to_bevy_pos(p).to_array())
        .collect();
    let normals: Vec<[f32; 3]> = eval
        .normals
        .iter()
        .map(|&n| et_to_bevy_normal(n).to_array())
        .collect();
    let uvs: Vec<[f32; 2]> = eval.uvs.iter().map(|&uv| [uv.x, uv.y]).collect();
    let mut indices = eval.indices.clone();
    flip_q3_triangle_winding(&mut indices);

    let vert_count = positions.len();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(build_compact_indices(indices, vert_count));
    mesh
}

/// Rebuild a CPU-skinned [`Mesh`]'s index buffer (`Indices::U16` or `Indices::U32`) in place for
/// an `R_MDM` continuous-LOD vertex budget (`lod_verts`), flipping triangle winding to Bevy CCW.
pub fn update_bevy_mesh_skinned_lod_indices(
    mesh: &mut Mesh,
    surface: &etgold_models::MdmSurface,
    lod_verts: usize,
    scratch_indices: &mut Vec<u32>,
) {
    match mesh.indices_mut() {
        Some(Indices::U16(indices)) => {
            etgold_models::lod_indices_into(surface, lod_verts, scratch_indices);
            flip_q3_triangle_winding(scratch_indices);
            indices.clear();
            indices.reserve(scratch_indices.len());
            indices.extend(scratch_indices.iter().map(|&i| i as u16));
        }
        Some(Indices::U32(indices)) => {
            etgold_models::lod_indices_into(surface, lod_verts, indices);
            flip_q3_triangle_winding(indices);
        }
        None => {}
    }
}

/// Convert a Z-up [`EvaluatedMesh`] from `etgold-models` into a CPU-retained Bevy Y-up [`Mesh`]
/// (`MAIN_WORLD | RENDER_WORLD`, `Indices::U32`, with tangents) for CPU-skinned or dynamically
/// mutated models.
#[must_use]
pub fn evaluated_mesh_to_bevy_mesh(eval: &EvaluatedMesh) -> Mesh {
    evaluated_mesh_to_bevy_mesh_with_options(
        eval,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        false,
        true,
    )
}

/// Update an existing Bevy [`Mesh`]'s `ATTRIBUTE_POSITION` and `ATTRIBUTE_NORMAL` vertex buffers
/// directly from Z-up `positions` and `normals` slices with zero intermediate allocations.
///
/// Returns `true` when both buffers were updated in place, or `false` if vertex counts or
/// attribute layouts did not match.
pub fn update_bevy_mesh_positions_normals_in_place(
    mesh: &mut Mesh,
    positions: &[glam::Vec3],
    normals: &[glam::Vec3],
) -> bool {
    let count = positions.len();
    if normals.len() != count {
        return false;
    }
    let updated_pos = if let Some(VertexAttributeValues::Float32x3(buf)) =
        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        && buf.len() == count
    {
        for (dst, &src) in buf.iter_mut().zip(positions) {
            *dst = et_to_bevy_pos(src).to_array();
        }
        true
    } else {
        false
    };

    if !updated_pos {
        return false;
    }

    if let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
        && buf.len() == count
    {
        for (dst, &src) in buf.iter_mut().zip(normals) {
            *dst = et_to_bevy_normal(src).to_array();
        }
        true
    } else {
        false
    }
}

/// Overwrite the leading `positions.len()` vertices of a CPU-skinned [`Mesh`] from Z-up skinned
/// positions and **unit** normals (as returned by [`etgold_models::skin_surface_into`]).
///
/// The slices may be a continuous-LOD vertex prefix: vertices past it are not referenced by the
/// collapsed index buffer and are left untouched. Normals are only swizzled into Y-up (the basis
/// change is orthonormal, so no re-normalisation is needed). Returns `false` when an attribute
/// is missing or shorter than the input.
pub fn update_bevy_mesh_skinned_prefix_in_place(
    mesh: &mut Mesh,
    positions: &[glam::Vec3],
    unit_normals: &[glam::Vec3],
) -> bool {
    let count = positions.len();
    if unit_normals.len() != count {
        return false;
    }
    if count == 0 {
        return true;
    }
    let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
    else {
        return false;
    };
    if buf.len() < count {
        return false;
    }
    for (dst, &src) in buf.iter_mut().zip(positions) {
        *dst = et_to_bevy_pos(src).to_array();
    }
    let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
    else {
        return false;
    };
    if buf.len() < count {
        return false;
    }
    for (dst, &n) in buf.iter_mut().zip(unit_normals) {
        // Unit normals: the `et_to_bevy_pos` swizzle skips `et_to_bevy_normal`'s normalisation.
        *dst = et_to_bevy_pos(n).to_array();
    }
    true
}

/// Update an existing Bevy [`Mesh`]'s `ATTRIBUTE_POSITION` and `ATTRIBUTE_NORMAL` vertex buffers
/// in place from `eval`, eliminating per-frame `Mesh` asset allocations and index/UV rebuilds.
///
/// Falls back to full replacement only when the vertex count changes or an attribute buffer is
/// absent.
pub fn update_bevy_mesh_in_place(mesh: &mut Mesh, eval: &EvaluatedMesh) {
    if !update_bevy_mesh_positions_normals_in_place(mesh, &eval.positions, &eval.normals) {
        *mesh = evaluated_mesh_to_bevy_mesh(eval);
    }
}

/// Convert an allocation-free id Tech 3 Z-up [`TagPose`] into a Bevy Y-up [`Transform`].
#[must_use]
pub fn tag_pose_to_bevy(tag: &TagPose) -> Transform {
    let raw_translation = et_to_bevy_pos(tag.origin);
    let translation = if raw_translation.is_finite() {
        raw_translation
    } else {
        Vec3::ZERO
    };
    // Transform the 3 basis columns from ET Z-up to Bevy Y-up:
    // ET forward (+X), left (+Y), up (+Z) -> Bevy basis columns.
    let col_x = et_to_bevy_normal(tag.axis.x_axis);
    let col_y = et_to_bevy_normal(tag.axis.z_axis);
    let col_z = -et_to_bevy_normal(tag.axis.y_axis);
    let rot_mat = Mat3::from_cols(col_x, col_y, col_z);
    let rotation = if rot_mat.determinant() > f32::EPSILON {
        Vec4::from(Quat::from_mat3(&rot_mat))
            .try_normalize()
            .map_or(Quat::IDENTITY, Quat::from_vec4)
    } else {
        Quat::IDENTITY
    };
    Transform {
        translation,
        rotation,
        scale: Vec3::ONE,
    }
}

/// Convert an id Tech 3 Z-up [`TagTransform`] into a Bevy Y-up [`Transform`].
#[must_use]
pub fn tag_transform_to_bevy(tag: &TagTransform) -> Transform {
    tag_pose_to_bevy(&tag.pose())
}
