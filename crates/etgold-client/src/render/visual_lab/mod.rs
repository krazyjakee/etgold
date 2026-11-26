//! Visual Lab (M7, Issues #187–#202): opt-in copyright-safe experimental visual enhancements,
//! live custom-map diagnostics, sky-derived IBL cubemap synthesis, adaptive patch tessellation,
//! cosmetic PBR sidecar loading, and camera/lighting/material orchestration.
//!
//! All `r_exp*` cvars default to `0` / `"inherit"` (Off). When `r_expEnabled` is `0`, when
//! `VisualPreset::Classic` is active, or when the current map stem is listed in
//! `r_expDisabledMaps`, [`VisualLabConfig::effective`] returns an all-off [`EffectiveVisualLab`]
//! with zero runtime visual mutation.
//!
//! Submodules: [`config`] (cvars, [`VisualLabConfig`], [`EffectiveVisualLab`]), [`assets`]
//! (map-derived runtime assets, IBL / ceiling textures, patch tessellation, PBR sidecars),
//! [`camera`], [`lights`], [`materials`], [`foliage`], [`underwater`] and [`diagnostics`].

pub mod assets;
pub mod camera;
pub mod config;
pub mod diagnostics;
pub mod foliage;
pub mod lights;
pub mod materials;
pub mod underwater;

#[cfg(test)]
mod tests;

pub use assets::{
    ALLOWED_PBR_SIDECAR_SUFFIXES, MAX_ADAPTIVE_PATCH_VERTICES, PBR_SIDECAR_SUBDIR,
    VisualLabRuntimeAssets, adaptive_patch_subdivisions, build_fallback_hemisphere_cubemap,
    build_sky_ceiling_gpu_texture, build_sky_ibl_cubemap_from_farbox,
    ensure_neutral_fallback_image, refresh_visual_lab_map_assets_system,
    resolve_cosmetic_sidecar_image,
};
pub use camera::{VisualLabFogVolume, apply_visual_lab_camera_system};
pub use config::{
    EffectiveVisualLab, VISUAL_LAB_CVARS, VisualLabAaMode, VisualLabConfig, canonical_map_stem,
    register_visual_lab_cvars_system, reset_all_visual_lab_cvars, sync_visual_lab_cvars_system,
    toggle_map_disabled_in_cvars,
};
pub use diagnostics::{
    FRAME_DELTA_MIN_SAMPLES, FRAME_DELTA_SETTLE_FRAMES, FeatureNoteInputs, FeatureStatus,
    FrameTimeDelta, IblProbeMode, ReloadOnlySnapshot, VisualLabDiagnostics, VisualLabFeatureNote,
    compute_feature_notes, update_visual_lab_diagnostics_system,
};
pub use foliage::{VisualLabFoliageSway, update_foliage_sway_system};
pub use lights::{MAX_DYNAMIC_SHADOW_LIGHTS, update_visual_lab_lights_system};
pub use materials::{
    VISUAL_LAB_SYNC_EXP_FLAGS, VisualLabMaterialSyncState, sync_visual_lab_materials_system,
};
