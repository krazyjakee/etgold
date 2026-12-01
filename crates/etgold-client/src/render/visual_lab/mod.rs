//! Visual Lab (M7, Issues #187–#202, #13): copyright-safe visual enhancements, live custom-map
//! diagnostics, sky-derived IBL cubemap synthesis, adaptive patch tessellation, cosmetic PBR
//! sidecar loading, and camera/lighting/material orchestration.
//!
//! Calibrated core enhancements graduated into `VisualPreset::EtGold` (`#13`) default On and run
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
pub mod tinted_glass;
pub mod underwater;
pub mod water_waves;

#[cfg(test)]
mod tests;

pub use alpha_shadows::{
    ALPHA_SHADOW_MAX_DISTANCE, AlphaCutoutShadowBatch, compute_batch_bounds_sphere,
    is_alpha_cutout_shadow_eligible, update_alpha_shadows_system,
};
pub use assets::{
    ALLOWED_PBR_SIDECAR_SUFFIXES, DEFAULT_INTERIOR_PROBE_RADIANCE, IBL_CUBEMAP_FACE_SIZE,
    MAX_ADAPTIVE_PATCH_VERTICES, PBR_SIDECAR_SUBDIR, VisualLabRuntimeAssets,
    adaptive_patch_subdivisions, build_fallback_hemisphere_cubemap,
    build_fallback_hemisphere_cubemap_hdr, build_sky_ceiling_gpu_texture,
    build_sky_ibl_cubemap_from_farbox, build_sky_ibl_cubemap_from_farbox_hdr,
    derive_interior_probe_radiance, ensure_neutral_fallback_image, hdr_sun_radiance_scale,
    refresh_visual_lab_map_assets_system, resolve_cosmetic_sidecar_image,
};
pub use camera::{
    IblBakeState, VisualLabFogVolume, apply_visual_lab_camera_system, resolved_mip_bias,
};
pub use config::{
    CachedEffectiveVisualLab, EffectiveVisualLab, GRADUATED_VISUAL_LAB_CVARS,
    GraduatedEnhancements, VISUAL_LAB_CVARS, VisualLabAaMode, VisualLabConfig, VisualLabMoodPreset,
    VisualLabShadowFilter, VisualLabTonemap, canonical_map_stem, is_graduated_visual_lab_cvar,
    refresh_effective_visual_lab_system, register_visual_lab_cvars_system,
    reset_all_visual_lab_cvars, sync_visual_lab_cvars_system, toggle_map_disabled_in_cvars,
    write_graduated_visual_lab_cvars,
};
pub use contact_shadows::{
    ContactShadowsPlugin, ContactShadowsSettings, contact_shadows_for, sync_contact_shadows_system,
};
pub use crt::{
    CRT_DEFAULT_BEAM_LINES, CRT_DEFAULT_CURVATURE, CRT_DEFAULT_SCANLINES, CRT_MAX_CURVATURE,
    CrtMonitor, CrtMonitorPlugin, crt_monitor_for, sync_crt_monitor_system,
};
pub use diagnostics::{
    FRAME_DELTA_MIN_SAMPLES, FRAME_DELTA_SETTLE_FRAMES, FeatureNoteInputs, FeatureStatus,
    FrameTimeDelta, IblProbeMode, ReloadOnlySnapshot, VisualLabDiagnostics, VisualLabFeatureNote,
    VrrBypassReason, VrrTelemetry, compute_feature_notes, update_visual_lab_diagnostics_system,
};
pub use foliage::{
    ATTRIBUTE_FOLIAGE_SWAY_WEIGHT, FOLIAGE_SWAY_MAX_OFFSET, Q3_FOLIAGE_SWAY_SHADER_HANDLE,
    VisualLabFoliageSway, foliage_sway_offset, foliage_sway_shader_source, foliage_sway_vector,
    foliage_sway_vertex_attribute, foliage_sway_weights,
};
pub use lights::{
    MAX_DYNAMIC_SHADOW_LIGHTS, MAX_VOLUMETRIC_LOCAL_LIGHTS, update_visual_lab_lights_system,
};
pub use materials::{
    VISUAL_LAB_SYNC_EXP_FLAGS, VisualLabMaterialSyncState, sync_visual_lab_materials_system,
};
pub use mood::{
    MoodAtmosphereParams, apply_mood_to_fog_color, apply_mood_to_sky_horizon,
    apply_mood_to_sun_color, compose_color_grading, mood_params,
};
pub use ray_tracing::{
    RayTracingCapability, RayTracingProbePlugin, RayTracingProbeSlot, evaluate_rt_capability,
    sync_ray_tracing_capability_system,
};
pub use tinted_glass::{
    MAX_TINTED_GLASS_COOKIES, TintedGlassCookieEntity, TintedGlassProjectionSpec,
    TintedGlassProjections, extract_tinted_glass_projections, update_tinted_glass_shadows_system,
};
pub use water_waves::{
    MAX_ADAPTIVE_WATER_VERTICES, VisualLabWaterWaves, WaterSubdivGeometry, evaluate_water_wave,
    subdivide_horizontal_water_mesh, update_water_waves_system, water_tessellation_target_edge,
};
