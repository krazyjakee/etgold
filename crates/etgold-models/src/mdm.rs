//! Loader and CPU/GPU skinning and tag evaluator for Wolfenstein: Enemy Territory `.mdm`
//! skinned meshes.

mod cpu_skin;
mod gpu_skin;
mod parser;

#[cfg(test)]
mod tests;

pub use cpu_skin::{
    evaluate_tag, evaluate_tag_pose, lod_indices_into, skin_surface, skin_surface_into,
    skin_surface_lod, top_four_weights,
};
pub use gpu_skin::{
    MDM_DISCRETE_LOD_FRACTIONS, MDM_MAX_GPU_BONES, MdmGpuVertexSkin, discrete_lod_vertex_counts,
    pack_vertex_gpu_skin, select_discrete_lod_tier, skin_gpu_vertex_cpu_ref,
    surface_supports_gpu_skinning,
};
pub use parser::{MDM_MAGIC, MDM_VERSION, MdmModel, MdmSurface, MdmTag, MdmVertex, MdmWeight};
