//! Visual Lab: copyright-safe visual enhancements, live custom-map diagnostics, sky-derived IBL
//! cubemap synthesis, adaptive patch tessellation, cosmetic PBR sidecar loading, and
//! camera/lighting/material orchestration.
//!
//! Calibrated core enhancements graduated into `VisualPreset::EtGold` default On and run
//! under `ET Gold` even when `r_expEnabled == 0`. Opt-in experimental features default Off and
//! remain strictly gated behind `r_expEnabled == 1`. When `VisualPreset::Classic` is active or
//! the current map stem is listed in `r_expDisabledMaps`, [`VisualLabConfig::effective`] returns
//! an all-off [`EffectiveVisualLab`] with zero runtime visual mutation.
//!
//! Submodules: [`config`] (cvars, [`GraduatedEnhancements`], [`VisualLabConfig`],
//! [`EffectiveVisualLab`]), [`assets`] (map-derived runtime assets, IBL / ceiling textures, patch
//! tessellation, PBR sidecars), [`camera`], [`lights`], [`materials`], [`foliage`], [`underwater`]
//! and [`diagnostics`].

pub mod alpha_shadows;
pub mod assets;
pub mod camera;
pub mod config;
pub mod contact_shadows;
pub mod crt;
pub mod diagnostics;
pub mod foliage;
pub mod lights;
pub mod materials;
pub mod mood;
pub mod ray_tracing;
pub mod thermal_shimmer;
pub mod tinted_glass;
pub mod underwater;
pub mod water_waves;

#[cfg(test)]
mod tests;

pub use alpha_shadows::update_alpha_shadows_system;
pub use assets::{
    IBL_CUBEMAP_FACE_SIZE, MAX_ADAPTIVE_PATCH_VERTICES, PBR_SIDECAR_SUBDIR,
    SkyCeilingTextureStaging, VisualLabRuntimeAssets, adaptive_patch_subdivisions,
    build_fallback_hemisphere_cubemap_hdr, build_sky_ibl_cubemap_from_farbox_hdr,
    ensure_neutral_fallback_image, hdr_sun_radiance_scale, refresh_visual_lab_map_assets_system,
    resolve_cosmetic_sidecar_image,
};
pub use camera::apply_visual_lab_camera_system;
pub use config::{
    CachedEffectiveVisualLab, EffectiveVisualLab, GRADUATED_VISUAL_LAB_CVARS,
    GraduatedEnhancements, VISUAL_LAB_CVARS, VisualLabAaMode, VisualLabConfig, VisualLabMoodPreset,
    VisualLabShadowFilter, VisualLabTonemap, is_graduated_visual_lab_cvar,
    refresh_effective_visual_lab_system, register_visual_lab_cvars_system,
    reset_all_visual_lab_cvars, sync_visual_lab_cvars_system, toggle_map_disabled_in_cvars,
    write_graduated_visual_lab_cvars,
};
pub use diagnostics::{
    FRAME_DELTA_MIN_SAMPLES, FRAME_DELTA_SETTLE_FRAMES, FeatureNoteInputs, FeatureStatus,
    FrameTimeDelta, IblProbeMode, ReloadOnlySnapshot, VisualLabDiagnostics, VrrBypassReason,
    VrrTelemetry, compute_feature_notes, update_visual_lab_diagnostics_system,
};
pub(crate) use foliage::Q3_FOLIAGE_SWAY_SHADER_BODY;
pub use foliage::{
    ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, Q3_FOLIAGE_SWAY_SHADER_HANDLE, VisualLabFoliageSway,
    foliage_sway_offset, foliage_sway_shader_source, foliage_sway_shader_source_with_body,
    foliage_sway_vector, foliage_sway_vertex_attribute,
};
pub use lights::{MAX_DYNAMIC_SHADOW_LIGHTS, update_visual_lab_lights_system};
pub use materials::sync_visual_lab_materials_system;
pub use ray_tracing::sync_ray_tracing_capability_system;
pub use thermal_shimmer::{
    MAX_THERMAL_SOURCES, ThermalShimmerPlugin, ThermalShimmerPost, ThermalShimmerState,
    sync_thermal_shimmer_system,
};
pub use tinted_glass::{TintedGlassProjections, update_tinted_glass_shadows_system};
pub(crate) use water_waves::Q3_WATER_WAVES_SHADER_BODY;
pub use water_waves::{
    ATTRIBUTE_WATER_WAVE_DAMPING, Q3_WATER_WAVES_SHADER_HANDLE, update_water_waves_system,
    water_waves_shader_source_with_body, water_waves_vertex_attribute,
};
