//! Pure-Rust (Bevy-free) loaders and evaluators for Wolfenstein: Enemy Territory models and
//! skeletal animations: `.md3`, `.mdc`, `.skin`, `.tag`, `.mdx`, `.mdm`, `.mds`, animation
//! configs, player animation scripts and runtime `.char` characters, plus a bounded `.glb`
//! reader and a static `.md3` writer for mod tooling.

pub mod anim;
pub mod animscript;
pub mod anorms;
pub mod character;
pub mod error;
pub mod glb;
pub mod lod;
pub mod md3;
pub mod md3_writer;
pub mod mdc;
pub mod mdm;
pub mod mds;
pub mod mdx;
pub mod skin;
pub mod tag;
pub mod types;
pub mod weap;

#[cfg(test)]
mod stock_tests;
#[cfg(test)]
mod tests;

pub use anim::{AnimGroup, AnimGroupFile, AnimationDef, AnimationTable, CharacterDef};
pub use animscript::{
    ANIM_TOGGLEBIT, AnimConditions, AnimScript, BodyPart, CharacterAnimation, CharacterAnimations,
    PlayerAnimState, ScriptCommand, ScriptItem,
};
pub use character::{
    AccessoryKind, CharacterAccessory, LerpFrame, LerpPart, LoadedCharacter, MAX_GIB_MODELS,
    PlayerAngleInput, PlayerAngles, SkeletonCache, Swing, character_file, gibs_path,
    parse_gib_models,
};
pub use error::ModelError;
pub use glb::{
    GlbAlphaMode, GlbError, GlbImage, GlbLimits, GlbMaterial, GlbPrimitive, GlbScene, GlbTag,
    GlbTextureRef, glb_override_path, gltf_to_id_tech,
};
pub use lod::{
    Md3LodSet, compute_lod, compute_lod_at_depth, lod_path, project_radius, radius_from_bounds,
};
pub use md3::{
    MD3_MAGIC, MD3_VERSION, Md3Frame, Md3Model, Md3Shader, Md3Surface, Md3Vertex,
    mesh_path_candidates,
};
pub use md3_writer::{
    Md3FrameBounds, Md3Limits, Md3StaticModel, Md3StaticSurface, Md3StaticTag, Md3WriteError,
};
pub use mdc::{MDC_MAGIC, MDC_VERSION, MdcModel, MdcSurface, MdcTag, decode_mdc_offset};
pub use mdm::{
    MDM_MAGIC, MDM_VERSION, MdmModel, MdmSurface, MdmTag, MdmVertex, MdmWeight, evaluate_tag,
    evaluate_tag_pose, lod_indices_into, skin_surface, skin_surface_into, skin_surface_lod,
    top_four_weights,
};
pub use mds::{MDS_MAGIC, MDS_VERSION, MdsModel, MdsSurface, MdsTag, MdsVertex};
pub use mdx::{
    MDX_MAGIC, MDX_VERSION, MdxBoneInfo, MdxCompressedBone, MdxFrame, MdxFrameSlice, MdxSkeleton,
};
pub use skin::{SkinEntry, SkinMapping};
pub use tag::{TAG_MAGIC, TAG_MAGIC_WET, TAG_VERSION, TagFile};
pub use types::{
    EvaluatedMesh, MAX_QPATH, MD3_XYZ_SCALE, SHORT_TO_ANGLE_DEG, SkeletonPose, TagPose,
    TagTransform, angle_forward, angles_to_axis, decode_md3_normal, encode_md3_normal,
    short_to_angle_deg,
};
pub use weap::{
    MAX_WEAPON_SOUNDS, MAX_WP_ANIMATIONS, ParsedWeaponFile, SoundSurface, W_MAX_PARTS,
    W_MAX_SND_SURF, WeapLerpFrame, WeaponAnimation, WeaponFile, WeaponIcons, WeaponParseDiagnostic,
    WeaponPart, WeaponSounds, WeaponViewModel, load_weapon_config, parse_weapon_config, part_frame,
};
