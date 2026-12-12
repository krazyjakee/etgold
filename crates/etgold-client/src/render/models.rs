//! Bevy 0.20 bridge for `.md3`/`.mdc` props/weapons and `.mdm`/`.mdx` skeletal characters.
//!
//! Converts native id Tech 3 Z-up [`etgold_models::EvaluatedMesh`] and
//! [`etgold_models::TagTransform`] outputs from `etgold-models` into Bevy Y-up [`Mesh`] and
//! [`Transform`] instances so characters, weapons, heads, helmets, and backpacks cast real-time
//! CSM shadows and sample the BSP lightgrid.

use etgold_models::{glb_override_path, mesh_path_candidates};

use crate::render::coords::ends_with_ignore_ascii_case;

mod glb_override;
mod materials;
mod mesh_convert;
mod parts;
#[cfg(test)]
mod tests;

pub(crate) use glb_override::{
    GlbTextureRole, build_glb_standard_material, decode_glb_texture, glb_embedded_mime_hint,
};
pub use glb_override::{
    ResolvedStaticModel, glb_parts_q3, glb_primitive_to_bevy_mesh,
    glb_primitive_to_bevy_mesh_with_tangents, load_static_model_parts,
};
pub use materials::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, model_material_q3, plain_model_material,
    prewarm_model_shader_textures,
};
pub(crate) use mesh_convert::{
    build_compact_indices, ensure_valid_mesh_tangents, fallback_orthogonal_tangent,
};
pub use mesh_convert::{
    et_axis_to_bevy_rotation, et_scale_to_bevy, evaluated_cpu_skinned_mesh_to_bevy_mesh,
    evaluated_mesh_to_bevy_mesh, evaluated_mesh_to_bevy_mesh_with_options,
    evaluated_static_mesh_to_bevy_mesh, flip_q3_triangle_winding, tag_pose_to_bevy,
    tag_transform_to_bevy, update_bevy_mesh_in_place, update_bevy_mesh_positions_normals_in_place,
    update_bevy_mesh_skinned_lod_indices, update_bevy_mesh_skinned_prefix_in_place,
};
pub use parts::{
    HasModelDeform, md3_parts_q3, md3_parts_q3_animated, md3_parts_q3_custom,
    md3_parts_q3_or_custom, mds_parts_q3, missing_model_placeholder, tag_model_deform_entity,
};

/// Whether a server model path is a vertex model the bridge can load (`.md3`, or `.mdc`
/// which `Md3Model::load_from_vfs` falls back to).
#[must_use]
pub(crate) fn is_vertex_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".md3") || ends_with_ignore_ascii_case(path, ".mdc")
}

/// Whether a server model path is a legacy combined skeletal `.mds` model.
#[must_use]
pub(crate) fn is_mds_model_path(path: &str) -> bool {
    ends_with_ignore_ascii_case(path, ".mds")
}

/// Returns `true` when `path` (`.md3`/`.mdc`) has a priority-eligible sibling `.glb` override
/// in `vfs`, using O(1) VFS priority metadata without reading or parsing the `.glb` bytes.
#[must_use]
pub(crate) fn glb_override_available_in_vfs(vfs: &etgold_vfs::Vfs, path: &str) -> bool {
    let Some(glb_path) = glb_override_path(path) else {
        return false;
    };
    let Some([md3_path, mdc_path]) = mesh_path_candidates(path) else {
        return false;
    };
    let Some(override_prio) = vfs.priority(&glb_path) else {
        return false;
    };
    let highest_base = [md3_path.as_str(), mdc_path.as_str()]
        .into_iter()
        .filter_map(|p| vfs.priority(p))
        .min_by_key(|p| p.rank());
    highest_base.is_none_or(|base| override_prio.is_at_least(base))
}
