//! Pure-Rust (Bevy-free) loaders and evaluators for Wolfenstein: Enemy Territory models and
//! skeletal animations: `.md3`, `.skin`, `.tag`, `.mdx`, `.mdm`, `.mds`, and animation configs.

pub mod anim;
pub mod error;
pub mod md3;
pub mod mdm;
pub mod mds;
pub mod mdx;
pub mod skin;
pub mod tag;
pub mod types;

#[cfg(test)]
mod tests;

pub use anim::{AnimGroup, AnimGroupFile, AnimationDef, AnimationTable, CharacterDef};
pub use error::ModelError;
pub use md3::{MD3_MAGIC, MD3_VERSION, Md3Frame, Md3Model, Md3Shader, Md3Surface, Md3Vertex};
pub use mdm::{
    MDM_MAGIC, MDM_VERSION, MdmModel, MdmSurface, MdmTag, MdmVertex, MdmWeight, evaluate_tag,
    skin_surface, skin_surface_lod,
};
pub use mds::{MDS_MAGIC, MDS_VERSION, MdsModel, MdsSurface, MdsTag, MdsVertex};
pub use mdx::{MDX_MAGIC, MDX_VERSION, MdxBoneInfo, MdxCompressedBone, MdxFrame, MdxSkeleton};
pub use skin::{SkinEntry, SkinMapping};
pub use tag::{TAG_MAGIC, TAG_MAGIC_WET, TAG_VERSION, TagFile};
pub use types::{
    EvaluatedMesh, MAX_QPATH, MD3_XYZ_SCALE, SHORT_TO_ANGLE_DEG, SkeletonPose, TagTransform,
    angle_delta_deg, angle_forward, angles_to_axis, decode_md3_normal, encode_md3_normal,
    lerp_angle_deg, short_to_angle_deg,
};
