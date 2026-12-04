//! Visual Lab camera orchestration: IBL,
//! volumetric fog (sun + local lights), SSR, SMAA / TAA, manual mip bias, CAS, motion blur,
//! shadow filtering, and depth / motion-vector prepass components, plus the volumetric `FogVolume`.

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::{Smaa, SmaaPreset};
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{
    DeferredPrepass, DepthPrepass, MotionVectorPrepass, NormalPrepass,
};
use bevy::light::{
    EnvironmentMapLight, FogVolume, GeneratedEnvironmentMapLight, ShadowFilteringMethod,
    VolumetricFog, VolumetricLight,
};
use bevy::pbr::ScreenSpaceReflections;
use bevy::post_process::motion_blur::MotionBlur;
use bevy::prelude::*;
use bevy::render::camera::{MipBias, TemporalJitter};

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, IblProbeMode, VisualLabAaMode, VisualLabConfig,
    VisualLabDiagnostics, VisualLabRuntimeAssets, VisualLabShadowFilter,
};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::fog::{FogSpec, GlobalFogState};
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::pipeline_warmup::{
    PipelineWarmupState, RenderPipelinesReady, WarmupPlaceholderIbl,
};
use crate::render::presets::{PresetProfile, RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

mod motion;
#[cfg(test)]
mod tests;

pub use motion::{
    TELEPORT_RESET_DISTANCE_UNITS, affine_is_finite, effective_motion_blur_shutter,
    motion_vectors_needed, sync_camera_motion_history_system,
};

/// Number of completed render frames observed after `EnvironmentMapLight` is present and
/// `PipelineCache` has compiled the startup compute pipelines before detaching
/// `GeneratedEnvironmentMapLight`.
///
/// Frame 1 uploads new `Image` assets into `RenderAssets<GpuImage>`; Frame 2 extracts
/// `RenderEnvironmentMap` and dispatches all 5 generator compute passes (`copy`,
/// `downsample_first`, `downsample_second`, `radiance`, `irradiance`) into the persistent
/// `EnvironmentMapLight` cubemap targets.
const IBL_BAKE_READY_RENDER_FRAMES: u32 = 2;

/// Tracks one-shot GPU prefiltering of the active sky IBL cubemap so
/// `GeneratedEnvironmentMapLight` is removed once `EnvironmentMapLight` has been populated.
#[derive(Debug, Default)]
pub struct IblBakeState {
    cubemap_id: Option<AssetId<Image>>,
    pending_bake: bool,
    env_present_render_frame: Option<u64>,
    saw_pipelines_ready: bool,
    completed_ready_frames: u32,
    last_render_frame: u64,
}

/// Grace period (seconds) to keep [`VolumetricFog`] and [`VisualLabFogVolume`] attached after the
/// last active local volumetric point light drops out, preventing repeated `FogVolume`
/// spawn/despawn and `VolumetricFog` insert/remove thrash across transient combat explosions.
const LOCAL_VOLUMETRIC_HOLD_SECS: f32 = 4.0;

/// Tracks the last time local volumetric point lights were active on the current map so transient
/// `1 -> 0 -> 1` combat-light transitions keep [`VolumetricFog`] / [`VisualLabFogVolume`] stable.
#[derive(Debug, Default)]
pub struct LocalVolumetricHold {
    last_bsp: Option<usize>,
    last_active_secs: Option<f32>,
}

/// Marker for the Visual Lab volumetric fog volume entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct VisualLabFogVolume;

/// Target extinction (per Quake unit) of the volumetric sun-shaft medium at
/// `r_expVolumetricIntensity 1`: a thin, purely scattering haze (~23% attenuation over
/// a 1000-unit sight line). The visible effect is the sun light it scatters in (Bevy scales that
/// by the sun's ~30 klx illuminance, so even this thin medium yields clear shafts toward the
/// sun), not the extinction: a denser medium only darkens the frame and the sky.
const VOLUMETRIC_TARGET_DENSITY: f32 = 0.000_26;

/// Henyey-Greenstein asymmetry of the haze: strongly forward scattering, so the in-scattered
/// sun light concentrates in shafts toward the sun instead of a uniform wash over the frame.
const VOLUMETRIC_SCATTERING_ASYMMETRY: f32 = 0.78;

/// Half edge (Quake units) of the camera-centred volumetric fog cube.
///
/// Bevy attenuates the in-scattered sun light by `exp(-density * bounding_radius)` of the whole
/// volume and only in-scatters inside the sun's shadow cascades, so a world-sized volume (radius
/// ~5000+ units on stock maps) extinguished every shaft while still darkening the frame and the
/// sky. A camera-attached cube keeps the radius (`sqrt(3) * 1536 ~= 2660`) inside the shortest
/// preset cascade range (Ultra 3072 units) and bounds the sky's extinction to a few percent.
const VOLUMETRIC_VOLUME_HALF_EXTENT: f32 = 1536.0;

/// Fraction of the target density always kept so shafts stay faintly visible on foggy maps.
const VOLUMETRIC_MIN_FRACTION: f32 = 0.1;

/// Map-fog extinction (per Quake unit) at which the volumetric medium is backed off to
/// [`VOLUMETRIC_MIN_FRACTION`]: linear fog that is opaque at ~1500 units (`ln 20 / 1500`).
const VOLUMETRIC_DENSE_FOG_EXTINCTION: f32 = 0.002;

/// Volumetric `FogVolume::density_factor` (pure scattering, so the extinction) for `intensity`
/// given the view's effective map fog.
///
/// The map's own fog (`fogvars` / `fogParms` / server / water fog) is already a participating
/// medium with extinction `k` ([`FogSpec::extinction_coefficient`]). The volumetric haze backs
/// off linearly with `k`, down to [`VOLUMETRIC_MIN_FRACTION`] of the target at
/// [`VOLUMETRIC_DENSE_FOG_EXTINCTION`], so dense-fog maps (radar, fueldump, night maps) never
/// double-fog, while the very light far fog of sunny maps (oasis: opaque at 20480 units) keeps
/// almost the full effect.
#[must_use]
fn volumetric_density(intensity: f32, map_fog: Option<FogSpec>) -> f32 {
    let target = VOLUMETRIC_TARGET_DENSITY * intensity.clamp(0.0, 2.0);
    let map_k = map_fog.map_or(0.0, |f| f.extinction_coefficient());
    target * (1.0 - map_k / VOLUMETRIC_DENSE_FOG_EXTINCTION).clamp(VOLUMETRIC_MIN_FRACTION, 1.0)
}

/// Resolves the camera [`MipBias`] value for `eff`, composing manual `r_expMipBias`
/// cleanly with TAA's automatic `-1.0` mip bias.
///
/// Returns `None` when neither TAA nor a non-zero manual bias is active so the `MipBias`
/// component is removed cleanly.
#[must_use]
fn resolved_mip_bias(eff: &EffectiveVisualLab) -> Option<f32> {
    let manual = if eff.mip_bias.is_finite() && eff.mip_bias.abs() > 0.001 {
        Some(eff.mip_bias.clamp(-1.5, 0.5))
    } else {
        None
    };
    if eff.aa_mode == VisualLabAaMode::Taa {
        Some(match manual {
            Some(bias) => (-1.0 + bias).clamp(-2.5, 0.5),
            None => -1.0,
        })
    } else {
        manual
    }
}

/// Resolves the [`ShadowFilteringMethod`] override for `eff`.
///
/// Returns `None` when set to `Inherit` or when directional shadows are disabled so the camera
/// restores Bevy's default filtering cleanly.
#[must_use]
const fn resolved_shadow_filter(
    eff: &EffectiveVisualLab,
    directional_shadows: bool,
    shadow_quality: Option<u8>,
) -> Option<ShadowFilteringMethod> {
    if !directional_shadows || matches!(shadow_quality, Some(0)) {
        return None;
    }
    match eff.shadow_filter {
        VisualLabShadowFilter::Inherit => None,
        VisualLabShadowFilter::Hardware2x2 => Some(ShadowFilteringMethod::Hardware2x2),
        VisualLabShadowFilter::Gaussian => Some(ShadowFilteringMethod::Gaussian),
        VisualLabShadowFilter::Temporal => Some(ShadowFilteringMethod::Temporal),
    }
}

/// Minimum BSP PVS cluster count at which an interior-heavy map enables the early-Z
/// [`DepthPrepass`] under [`VisualPreset::EtGold`] when hardware probing has not classified the
/// GPU tier yet (#101).
pub(crate) const INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS: usize = 256;

/// Policy for enabling the early-Z [`DepthPrepass`] on dry maps to reject occluded
/// `q3_enhanced.wgsl` fragments (#101).
///
/// - [`VisualPreset::Classic`]: always `false` (lightweight SDR fast path).
/// - [`HardwareTier::Low`] / [`HardwareTier::Software`]: always `false` so 2012 iGPUs and
///   software rasterizers skip the extra full-scene geometry pass on dry maps (depth-dependent
///   features like SSAO, SSR, TAA, motion blur, soft particles, contact shadows, or
///   `r_waterQuality 2` still enable `DepthPrepass` independently).
/// - [`VisualPreset::EtGold`] on [`HardwareTier::Mid`] / [`HardwareTier::High`]: `true` across
///   both dry and wet maps so `q3_enhanced.wgsl` avoids interior overdraw without flipping
///   `MeshPipelineKey::DEPTH_PREPASS` at map commit.
/// - [`VisualPreset::EtGold`] with no probed hardware tier (`None`): `true` on interior-heavy
///   BSP maps (`bsp_clusters >= INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS`).
#[must_use]
pub(crate) const fn early_z_depth_prepass_enabled(
    preset: VisualPreset,
    tier: Option<HardwareTier>,
    bsp_clusters: usize,
) -> bool {
    if !matches!(preset, VisualPreset::EtGold) {
        return false;
    }
    match tier {
        Some(HardwareTier::High | HardwareTier::Mid) => true,
        Some(HardwareTier::Low | HardwareTier::Software) => false,
        None => bsp_clusters >= INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS,
    }
}

/// Returns `true` when the primary 3D camera requires [`DepthPrepass`] for either an active
/// depth-sampling effect or the ET Gold early-Z overdraw policy (#101).
#[must_use]
pub(crate) fn camera_needs_depth_prepass(
    eff: &EffectiveVisualLab,
    preset: VisualPreset,
    profile: &PresetProfile,
    tier: Option<HardwareTier>,
    bsp_clusters: usize,
    contact_shadows_on: bool,
) -> bool {
    let taa = eff.aa_mode == VisualLabAaMode::Taa;
    let motion_blur_on = eff.motion_blur.is_finite() && eff.motion_blur > 0.001;
    let water_needs_depth = profile.water_quality >= 0.9;
    let early_z = early_z_depth_prepass_enabled(preset, tier, bsp_clusters);
    eff.water_depth
        || eff.soft_particles
        || eff.ssr
        || taa
        || motion_blur_on
        || contact_shadows_on
        || water_needs_depth
        || early_z
}

/// Returns `true` when `cur` already matches the desired [`VolumetricFog`] parameters.
fn volumetric_fog_matches(cur: &VolumetricFog, want: &VolumetricFog) -> bool {
    cur.ambient_color == want.ambient_color
        && (cur.ambient_intensity - want.ambient_intensity).abs() <= 1e-6
        && (cur.jitter - want.jitter).abs() <= 1e-6
        && cur.step_count == want.step_count
}

/// Returns `true` when `cur` already matches the desired [`ScreenSpaceReflections`] parameters.
fn ssr_matches(cur: &ScreenSpaceReflections, want: &ScreenSpaceReflections) -> bool {
    (cur.min_perceptual_roughness.start - want.min_perceptual_roughness.start).abs() <= 1e-6
        && (cur.min_perceptual_roughness.end - want.min_perceptual_roughness.end).abs() <= 1e-6
        && (cur.max_perceptual_roughness.start - want.max_perceptual_roughness.start).abs() <= 1e-6
        && (cur.max_perceptual_roughness.end - want.max_perceptual_roughness.end).abs() <= 1e-6
        && (cur.thickness - want.thickness).abs() <= 1e-6
        && cur.linear_steps == want.linear_steps
        && (cur.linear_march_exponent - want.linear_march_exponent).abs() <= 1e-6
        && (cur.edge_fadeout.start - want.edge_fadeout.start).abs() <= 1e-6
        && (cur.edge_fadeout.end - want.edge_fadeout.end).abs() <= 1e-6
        && cur.bisection_steps == want.bisection_steps
        && cur.use_secant == want.use_secant
}

/// Returns `true` when `cur` already matches the desired [`Fxaa`] parameters.
fn fxaa_matches(cur: &Fxaa, want: &Fxaa) -> bool {
    cur.enabled == want.enabled
        && cur.edge_threshold == want.edge_threshold
        && cur.edge_threshold_min == want.edge_threshold_min
}

/// Applies Visual Lab camera components (`GeneratedEnvironmentMapLight`, `VolumetricFog`,
/// `ScreenSpaceReflections`, `Smaa`, `TemporalAntiAliasing`, `MipBias`, `MotionBlur`,
/// `ContrastAdaptiveSharpening`, `ShadowFilteringMethod`, `DepthPrepass`, `MotionVectorPrepass`)
/// and directional `VolumetricLight` + `FogVolume` live without restart.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn apply_visual_lab_camera_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (map_load, warmup, pipelines_ready, time, hw_profile): (
        Option<Res<MapLoadState>>,
        Option<Res<PipelineWarmupState>>,
        Option<Res<RenderPipelinesReady>>,
        Option<Res<Time>>,
        Option<Res<HardwareProfileState>>,
    ),
    fog_state: Res<GlobalFogState>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut cameras: Query<
        (
            (
                Entity,
                Ref<Camera3d>,
                Has<Hdr>,
                Has<WarmupPlaceholderIbl>,
                Option<&mut EnvironmentMapLight>,
                Has<GeneratedEnvironmentMapLight>,
            ),
            (
                Option<&VolumetricFog>,
                Option<&ScreenSpaceReflections>,
                Has<DeferredPrepass>,
                Has<DepthPrepass>,
                Has<MotionVectorPrepass>,
                Option<&ShadowFilteringMethod>,
            ),
            (
                Option<&Msaa>,
                Option<&Smaa>,
                Option<&Fxaa>,
                Option<&TemporalAntiAliasing>,
                Has<TemporalJitter>,
                Option<&MipBias>,
                Option<&MotionBlur>,
                Option<&ContrastAdaptiveSharpening>,
            ),
        ),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    sun_lights: Query<(Entity, &DirectionalLight, Has<VolumetricLight>), With<MapSunLight>>,
    fog_volumes: Query<(&FogVolume, Option<&ChildOf>), With<VisualLabFogVolume>>,
    mut last_applied: Local<
        Option<(
            EffectiveVisualLab,
            VisualPreset,
            bool,
            bool,
            Option<AssetId<Image>>,
            bool,
        )>,
    >,
    mut ibl_bake: Local<IblBakeState>,
    mut local_vol_hold: Local<LocalVolumetricHold>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let profile = settings.profile();
    let ibl_id = runtime.ibl_cubemap.as_ref().map(Handle::id);
    let current_render_frame = pipelines_ready
        .as_deref()
        .map_or(0, RenderPipelinesReady::frames_rendered);
    if pipelines_ready
        .as_deref()
        .is_some_and(|r| r.frames_rendered() > 0 && r.is_ready())
    {
        ibl_bake.saw_pipelines_ready = true;
    }

    // Once Bevy's compute generator has filtered the static sky cubemap into the camera's
    // persistent `EnvironmentMapLight` targets, detach `GeneratedEnvironmentMapLight` so Bevy
    // stops running 5 compute passes and allocating 7 placeholder textures every frame.
    if ibl_bake.pending_bake
        && eff.ibl
        && ibl_id.is_some()
        && ibl_id == ibl_bake.cubemap_id
        && !cameras.is_empty()
        && cameras
            .iter()
            .all(|((_, _, _, _, env, _), ..)| env.is_some())
    {
        let bake_complete = if pipelines_ready.is_some() {
            let env_rf = *ibl_bake
                .env_present_render_frame
                .get_or_insert(current_render_frame);
            if current_render_frame > ibl_bake.last_render_frame {
                ibl_bake.last_render_frame = current_render_frame;
                if ibl_bake.saw_pipelines_ready && current_render_frame > env_rf {
                    ibl_bake.completed_ready_frames =
                        ibl_bake.completed_ready_frames.saturating_add(1);
                }
            }
            ibl_bake.completed_ready_frames >= IBL_BAKE_READY_RENDER_FRAMES
        } else {
            // Headless / test world without `PipelineWarmupPlugin`: advance once per update tick
            // after `EnvironmentMapLight` is present.
            ibl_bake.completed_ready_frames = ibl_bake.completed_ready_frames.saturating_add(1);
            ibl_bake.completed_ready_frames >= IBL_BAKE_READY_RENDER_FRAMES
        };
        if bake_complete {
            for ((cam_entity, _, _, _, _, has_gen_env), ..) in &cameras {
                if has_gen_env {
                    commands
                        .entity(cam_entity)
                        .remove::<GeneratedEnvironmentMapLight>();
                }
            }
            ibl_bake.pending_bake = false;
        }
    }

    // Hold local volumetric fog active across brief `1 -> 0 -> 1` combat-light gaps on the
    // same map so transient explosions don't repeatedly despawn/respawn `VisualLabFogVolume` and
    // re-insert `VolumetricFog`. Clears immediately on map change, feature disable, or Classic.
    let bsp_ptr = loaded_map
        .bsp
        .as_ref()
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    if local_vol_hold.last_bsp != bsp_ptr || !eff.volumetric_local_lights {
        local_vol_hold.last_bsp = bsp_ptr;
        local_vol_hold.last_active_secs = None;
    }
    let now_secs = time.as_deref().map(Time::elapsed_secs);
    let has_local_volumetric = if !eff.volumetric_local_lights {
        false
    } else if runtime.volumetric_local_lights_active > 0 {
        if let Some(now) = now_secs {
            local_vol_hold.last_active_secs = Some(now);
        }
        true
    } else if let (Some(now), Some(last)) = (now_secs, local_vol_hold.last_active_secs) {
        if (now - last) < LOCAL_VOLUMETRIC_HOLD_SECS {
            true
        } else {
            local_vol_hold.last_active_secs = None;
            false
        }
    } else {
        false
    };

    let hw_tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let bsp_clusters = loaded_map
        .bsp
        .as_deref()
        .map_or(0, |b| usize::try_from(b.vis_data.num_vecs).unwrap_or(0));
    let early_z_depth_prepass =
        early_z_depth_prepass_enabled(settings.preset, hw_tier, bsp_clusters);

    let state_key = (
        eff,
        settings.preset,
        runtime.has_sun,
        has_local_volumetric,
        ibl_id,
        early_z_depth_prepass,
    );
    let has_new_camera = cameras.iter().any(|((_, cam, ..), ..)| cam.is_added());
    // The volume is a `MapEntity`: a map change despawns it (and spawns a new sun).
    let volume_lost = runtime
        .volumetric_volume
        .is_some_and(|e| !fog_volumes.contains(e));
    if volume_lost {
        runtime.volumetric_volume = None;
    }
    let needs_apply = *last_applied != Some(state_key)
        || has_new_camera
        || volume_lost
        || settings.is_changed()
        || loaded_map.is_changed()
        || hw_profile.as_ref().is_some_and(|hp| hp.is_changed())
        || (eff.active && fog_state.is_changed());
    if !needs_apply {
        return;
    }
    let prev_active = last_applied.is_some_and(|(prev_eff, ..)| prev_eff.active);
    let prev_motion_blur = last_applied.map_or(0.0, |(prev_eff, ..)| prev_eff.motion_blur);
    *last_applied = Some(state_key);
    if !eff.active && !prev_active && !has_new_camera {
        return;
    }

    // Check volumetric eligibility: sun shafts require directional CSM shadows + map sun;
    // local point-light volumetrics work independently on indoor/night maps without sun.
    let volumetric_eligible = eff.volumetric_fog && profile.directional_shadows && runtime.has_sun;
    let local_volumetric_eligible = eff.volumetric_local_lights && has_local_volumetric;
    let any_volumetric_eligible = volumetric_eligible || local_volumetric_eligible;
    diag.volumetric_active = volumetric_eligible;
    diag.volumetric_note = if volumetric_eligible && local_volumetric_eligible {
        "Active (sun shafts + local lights)".to_owned()
    } else if volumetric_eligible {
        "Active (sun shafts)".to_owned()
    } else if !eff.volumetric_fog && local_volumetric_eligible {
        "Active (local point lights)".to_owned()
    } else if !eff.volumetric_fog {
        String::new()
    } else if !runtime.has_sun {
        "Auto-bypassed: map has no q3map_sun".to_owned()
    } else if !profile.directional_shadows {
        "Auto-bypassed: dynamic sun shadows are Off".to_owned()
    } else {
        "Active (sun shafts)".to_owned()
    };

    // Check SSR/TAA MSAA compatibility note.
    let force_msaa_off = profile.ssao_quality.is_some()
        || eff.ssr
        || eff.aa_mode == VisualLabAaMode::Taa
        || eff.aa_mode == VisualLabAaMode::Smaa;
    diag.ibl_mode = if eff.ibl && runtime.ibl_cubemap.is_some() {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };

    // Synchronize VolumetricLight on MapSunLight (strictly sun-eligible) & camera-attached
    // FogVolume (active for sun shafts OR local volumetric point lights).
    for (sun_entity, _, has_volumetric_light) in &sun_lights {
        if volumetric_eligible {
            if !has_volumetric_light {
                commands.entity(sun_entity).try_insert(VolumetricLight);
            }
        } else if has_volumetric_light {
            commands.entity(sun_entity).try_remove::<VolumetricLight>();
        }
    }
    // The volume rides on the (first) game camera so it always surrounds the view.
    let fog_anchor = cameras.iter().next().map(|((e, ..), ..)| e);
    if any_volumetric_eligible && let Some(anchor) = fog_anchor {
        let density = volumetric_density(eff.volumetric_intensity, fog_state.effective());
        // Pure scattering (air): out-scattering only, white albedo (each light's own colour tints
        // the in-scattered light).
        let volume = FogVolume {
            fog_color: Color::WHITE,
            absorption: 0.0,
            scattering: 1.0,
            density_factor: density,
            scattering_asymmetry: VOLUMETRIC_SCATTERING_ASYMMETRY,
            ..default()
        };
        let tf = Transform::from_scale(Vec3::splat(2.0 * VOLUMETRIC_VOLUME_HALF_EXTENT));
        if let Some(existing) = runtime.volumetric_volume {
            let needs_update = fog_volumes.get(existing).is_ok_and(|(cur, parent)| {
                (cur.density_factor - density).abs() > 1e-9
                    || cur.fog_color != volume.fog_color
                    || (cur.absorption - volume.absorption).abs() > 1e-9
                    || (cur.scattering - volume.scattering).abs() > 1e-9
                    || (cur.scattering_asymmetry - volume.scattering_asymmetry).abs() > 1e-9
                    || parent.map(ChildOf::parent) != Some(anchor)
            });
            if needs_update {
                commands
                    .entity(existing)
                    .try_insert((volume, tf, ChildOf(anchor)));
            }
        } else {
            let ent = commands
                .spawn((
                    Name::new("VisualLabFogVolume"),
                    MapEntity,
                    VisualLabFogVolume,
                    volume,
                    tf,
                    ChildOf(anchor),
                ))
                .id();
            runtime.volumetric_volume = Some(ent);
        }
    } else if runtime.volumetric_volume.is_some()
        && let Some(existing) = runtime.volumetric_volume.take()
    {
        commands.entity(existing).try_despawn();
    }

    // HDR is only Visual Lab's while volumetric fog or SSR needs it; otherwise it belongs to the
    // preset (`apply_preset_to_camera`), so switching Visual Lab off restores the preset's choice.
    let needs_hdr = any_volumetric_eligible || eff.ssr;
    let taa = eff.aa_mode == VisualLabAaMode::Taa;
    let motion_blur_scale = if eff.motion_blur.is_finite() && eff.motion_blur > 0.001 {
        Some(eff.motion_blur.clamp(0.0, 1.0))
    } else {
        None
    };
    let motion_blur_on = motion_blur_scale.is_some();
    let motion_vectors_on = motion_vectors_needed(&eff);
    let keep_motion_vectors = eff.motion_vectors || motion_blur_on;
    let contact_shadows_on = eff.contact_shadows
        && runtime.has_sun
        && profile.directional_shadows
        && settings.overrides.shadow_quality != Some(0);
    let shadow_filter = resolved_shadow_filter(
        &eff,
        profile.directional_shadows,
        settings.overrides.shadow_quality,
    );
    let mip_bias = resolved_mip_bias(&eff);

    // Apply per-camera Visual Lab components with diff-only updates so unchanged camera
    // components (especially `TemporalAntiAliasing` history and pipeline-specializing prepasses)
    // are never re-inserted unnecessarily.
    let map_loading = map_load.as_deref().is_some_and(MapLoadState::is_loading);
    let startup_warming = warmup
        .as_deref()
        .is_some_and(PipelineWarmupState::is_startup_warming);
    let new_cubemap = ibl_id.is_some() && ibl_bake.cubemap_id != ibl_id;
    let mut ibl_cubemap_applied = false;
    let mut any_camera_needs_bake = false;
    for (
        (cam_entity, _, has_hdr, has_placeholder_ibl, mut env_map_light, has_gen_env),
        (
            existing_vf,
            existing_ssr,
            has_deferred_prepass,
            has_depth_prepass,
            has_motion_vector_prepass,
            existing_shadow_filter,
        ),
        (
            existing_msaa,
            existing_smaa,
            existing_fxaa,
            existing_taa,
            has_temporal_jitter,
            existing_mip_bias,
            existing_motion_blur,
            existing_cas,
        ),
    ) in &mut cameras
    {
        let mut ec = commands.entity(cam_entity);

        if needs_hdr {
            if !has_hdr {
                ec.insert(Hdr);
            }
        } else if !profile.hdr_enabled && has_hdr {
            ec.remove::<Hdr>();
        }

        // HDR Sky IBL (one-shot GPU prefilter per 64×64 Rgba16Float cubemap)
        if eff.ibl
            && let Some(cubemap) = runtime.ibl_cubemap.clone()
        {
            ibl_cubemap_applied = true;
            // Calibrated for Quake-unit exposure (~300–1200 cd/m^2) with Rgba16Float HDR sky
            // cubemaps (sun disk peaks up to ~10x linear while sky dome stays ~0.1–0.6 linear).
            let intensity = (eff.ibl_intensity * 650.0).clamp(0.0, 2000.0);
            // Keep pre-allocated 64x64 `EnvironmentMapLight` targets in place so Bevy never drops
            // `ENVIRONMENT_MAP` for a frame while waiting for fresh GPU cubemap images; just update
            // intensity so `extract_generated_environment_map_entities` filters directly into them.
            if has_placeholder_ibl {
                ec.remove::<WarmupPlaceholderIbl>();
            }
            let camera_needs_bake = new_cubemap || ibl_bake.pending_bake || env_map_light.is_none();
            if let Some(env) = env_map_light.as_deref_mut()
                && ((env.intensity - intensity).abs() > 1e-4
                    || env.rotation != Quat::IDENTITY
                    || env.affects_lightmapped_mesh_diffuse)
            {
                env.intensity = intensity;
                env.rotation = Quat::IDENTITY;
                env.affects_lightmapped_mesh_diffuse = false;
            }
            if camera_needs_bake {
                if !has_gen_env || new_cubemap || env_map_light.is_none() {
                    ec.insert(GeneratedEnvironmentMapLight {
                        environment_map: cubemap,
                        intensity,
                        rotation: Quat::IDENTITY,
                        affects_lightmapped_mesh_diffuse: false,
                    });
                }
                any_camera_needs_bake = true;
            } else if has_gen_env {
                ec.remove::<GeneratedEnvironmentMapLight>();
            }
        } else if eff.ibl && has_placeholder_ibl && (map_loading || startup_warming) {
            // Keep the zero-intensity pre-allocated `EnvironmentMapLight` while startup warmup or
            // a background map load is running so prewarmed pipelines keep `ENVIRONMENT_MAP`
            // enabled.
            if has_gen_env {
                ec.remove::<GeneratedEnvironmentMapLight>();
            }
        } else if has_gen_env || env_map_light.is_some() || has_placeholder_ibl {
            ec.remove::<(
                GeneratedEnvironmentMapLight,
                EnvironmentMapLight,
                WarmupPlaceholderIbl,
            )>();
        }

        // VolumetricFog on camera
        if any_volumetric_eligible {
            let desired_vf = VolumetricFog {
                // Bevy's ambient term ignores the density (`exp(-length * extinction)` of the
                // unscaled coefficients): with a scattering coefficient of 1 it is always ~0.
                ambient_color: Color::BLACK,
                ambient_intensity: 0.0,
                jitter: if taa { 0.5 } else { 0.0 },
                step_count: 32,
            };
            if existing_vf.is_none_or(|cur| !volumetric_fog_matches(cur, &desired_vf)) {
                ec.insert(desired_vf);
            }
        } else if existing_vf.is_some() {
            ec.remove::<VolumetricFog>();
        }

        // ScreenSpaceReflections (strict roughness threshold so matte custom floors stay matte)
        let mut depth_inserted = has_depth_prepass;
        if eff.ssr {
            let desired_ssr = ScreenSpaceReflections {
                min_perceptual_roughness: 0.02..0.06,
                max_perceptual_roughness: 0.28..0.44,
                thickness: 10.0,
                linear_steps: 24,
                linear_march_exponent: 1.5,
                edge_fadeout: 0.04..0.12,
                bisection_steps: 4,
                use_secant: true,
            };
            if existing_ssr.is_none_or(|cur| !ssr_matches(cur, &desired_ssr)) {
                ec.insert(desired_ssr);
                depth_inserted = true;
            } else if !has_deferred_prepass {
                ec.insert(DeferredPrepass);
            }
        } else if existing_ssr.is_some() || has_deferred_prepass {
            // `ScreenSpaceReflections` requires (auto-inserts) `DeferredPrepass`: drop it with SSR
            // so the depth-prepass cleanup below never leaves a deferred-without-depth camera.
            ec.remove::<(ScreenSpaceReflections, DeferredPrepass)>();
        }

        // DepthPrepass for depth-aware water, soft particles, motion blur, contact shadows,
        // SSR / TAA (which require it), high-quality water (`r_waterQuality 2`), the preset's
        // SSAO, and the ET Gold early-Z overdraw policy on Mid+ GPUs / interior-heavy maps (#101).
        if camera_needs_depth_prepass(
            &eff,
            settings.preset,
            &profile,
            hw_tier,
            bsp_clusters,
            contact_shadows_on,
        ) {
            if !depth_inserted {
                ec.insert(DepthPrepass);
            }
        } else if profile.ssao_quality.is_none() && has_depth_prepass {
            ec.remove::<DepthPrepass>();
        }
        if profile.ssao_quality.is_none() {
            ec.remove::<NormalPrepass>();
        }

        // SMAA / TAA override & MSAA coordination
        let desired_msaa = if force_msaa_off {
            Msaa::Off
        } else {
            profile.msaa
        };
        if existing_msaa != Some(&desired_msaa) {
            ec.insert(desired_msaa);
        }
        let mut has_mv_prepass = has_motion_vector_prepass;
        match eff.aa_mode {
            VisualLabAaMode::Smaa => {
                if existing_smaa.is_none_or(|s| s.preset != SmaaPreset::High) {
                    ec.insert(Smaa {
                        preset: SmaaPreset::High,
                    });
                }
                if existing_fxaa.is_some() {
                    ec.remove::<Fxaa>();
                }
                if existing_taa.is_some()
                    || has_temporal_jitter
                    || (!keep_motion_vectors && has_mv_prepass)
                {
                    remove_taa_components(&mut ec, keep_motion_vectors);
                    if !keep_motion_vectors {
                        has_mv_prepass = false;
                    }
                }
            }
            VisualLabAaMode::Taa => {
                // Never overwrite an existing `TemporalAntiAliasing` with `default()`
                // (which sets `reset: true` and discards accumulated TAA history).
                if existing_taa.is_none() {
                    ec.insert(TemporalAntiAliasing::default());
                    has_mv_prepass = true;
                } else {
                    if !has_temporal_jitter {
                        ec.insert(TemporalJitter::default());
                    }
                    if !has_mv_prepass {
                        ec.insert(MotionVectorPrepass);
                        has_mv_prepass = true;
                    }
                }
                if existing_fxaa.is_some() {
                    ec.remove::<Fxaa>();
                }
                if existing_smaa.is_some() {
                    ec.remove::<Smaa>();
                }
            }
            VisualLabAaMode::Inherit => {
                if existing_smaa.is_some() {
                    ec.remove::<Smaa>();
                }
                if existing_taa.is_some()
                    || has_temporal_jitter
                    || (!keep_motion_vectors && has_mv_prepass)
                {
                    remove_taa_components(&mut ec, keep_motion_vectors);
                    if !keep_motion_vectors {
                        has_mv_prepass = false;
                    }
                }
                if profile.fxaa_enabled || (eff.ssr && profile.msaa != Msaa::Off) {
                    let desired_fxaa = Fxaa::default();
                    if existing_fxaa.is_none_or(|cur| !fxaa_matches(cur, &desired_fxaa)) {
                        ec.insert(desired_fxaa);
                    }
                } else if existing_fxaa.is_some() {
                    ec.remove::<Fxaa>();
                }
            }
        }

        // Manual texture mip bias (applied after AA handling so TAA's default MipBias(-1.0)
        // composes cleanly and disabling TAA never strips an active manual mip bias).
        if let Some(bias) = mip_bias {
            if existing_mip_bias.is_none_or(|cur| (cur.0 - bias).abs() > 1e-6) {
                ec.insert(MipBias(bias));
            }
        } else if existing_mip_bias.is_some() {
            ec.remove::<MipBias>();
        }

        // Opt-in camera & object motion blur and true per-object motion vectors
        // (`r_expMotionVectors`, coordinating `MotionVectorPrepass` across TAA & MotionBlur).
        if let Some(scale) = motion_blur_scale {
            let desired_shutter = scale * 0.5;
            let blur_scale_changed = (prev_motion_blur - eff.motion_blur).abs() > 1e-6;
            // The shutter angle is clamped per frame by `sync_camera_motion_history_system`: only
            // reset it when the configured scale itself changed.
            if existing_motion_blur.is_none_or(|cur| {
                cur.samples != 2
                    || (blur_scale_changed && (cur.shutter_angle - desired_shutter).abs() > 1e-6)
            }) {
                ec.insert(MotionBlur {
                    shutter_angle: desired_shutter,
                    samples: 2,
                });
            }
        } else if existing_motion_blur.is_some() {
            ec.remove::<MotionBlur>();
        }

        if motion_vectors_on {
            if !has_mv_prepass {
                ec.insert(MotionVectorPrepass);
            }
        } else if has_mv_prepass {
            ec.remove::<MotionVectorPrepass>();
        }

        // Shadow softness filtering override (Hardware2x2 / Gaussian / Temporal).
        if let Some(method) = shadow_filter {
            if existing_shadow_filter != Some(&method) {
                ec.insert(method);
            }
        } else if existing_shadow_filter.is_some() {
            ec.remove::<ShadowFilteringMethod>();
        }

        // Contrast Adaptive Sharpening (CAS)
        if eff.sharpen > 0.001 {
            let strength = eff.sharpen.clamp(0.0, 1.0);
            if existing_cas.is_none_or(|cur| {
                !cur.enabled || (cur.sharpening_strength - strength).abs() > 1e-6 || cur.denoise
            }) {
                ec.insert(ContrastAdaptiveSharpening {
                    enabled: true,
                    sharpening_strength: strength,
                    denoise: false,
                });
            }
        } else if existing_cas.is_some() {
            ec.remove::<ContrastAdaptiveSharpening>();
        }
    }

    if !eff.ibl || ibl_id.is_none() {
        ibl_bake.cubemap_id = None;
        ibl_bake.pending_bake = false;
        ibl_bake.env_present_render_frame = None;
        ibl_bake.completed_ready_frames = 0;
    } else if ibl_cubemap_applied
        && any_camera_needs_bake
        && (new_cubemap || !ibl_bake.pending_bake)
    {
        ibl_bake.cubemap_id = ibl_id;
        ibl_bake.pending_bake = true;
        ibl_bake.env_present_render_frame = None;
        ibl_bake.completed_ready_frames = 0;
        ibl_bake.last_render_frame = current_render_frame;
    }
}

/// Removes `TemporalAntiAliasing` together with `TemporalJitter`, and removes
/// `MotionVectorPrepass` only when neither `r_expMotionVectors` nor motion blur still needs it.
/// `DepthPrepass` and `MipBias` are coordinated explicitly by the caller.
fn remove_taa_components(ec: &mut EntityCommands<'_>, keep_motion_vectors: bool) {
    ec.remove::<(TemporalAntiAliasing, TemporalJitter)>();
    if !keep_motion_vectors {
        ec.remove::<MotionVectorPrepass>();
    }
}

#[cfg(test)]
mod depth_prepass_tests {
    use std::sync::Arc;

    use bevy::light::DirectionalLightShadowMap;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspMap, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };

    use super::*;
    use crate::render::presets::apply_render_settings_system;

    fn profile_for(tier: HardwareTier) -> HardwareProfileState {
        let mut state = HardwareProfileState::default();
        state.recommendation.tier = tier;
        state
    }

    fn bsp_with_clusters(num_clusters: i32) -> Arc<BspMap> {
        Arc::new(BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData {
                num_vecs: num_clusters,
                vec_size: 1,
                vecs: Vec::new(),
            },
        })
    }

    fn depth_policy_app(preset: VisualPreset) -> App {
        let mut app = App::new();
        app.insert_resource(RenderSettings::with_preset(preset))
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<GlobalFogState>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<VisualLabDiagnostics>()
            .init_resource::<VisualLabRuntimeAssets>()
            .add_systems(
                Update,
                (
                    apply_render_settings_system,
                    apply_visual_lab_camera_system.after(apply_render_settings_system),
                ),
            );
        app
    }

    #[test]
    fn early_z_policy_respects_preset_hardware_tier_and_interior_cluster_threshold() {
        let early_z = early_z_depth_prepass_enabled;
        let below = INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS - 1;
        let at_threshold = INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS;

        // ET Gold keeps early-Z active on Mid+ GPUs even on dry / empty scenes.
        assert!(early_z(VisualPreset::EtGold, Some(HardwareTier::High), 0));
        assert!(early_z(VisualPreset::EtGold, Some(HardwareTier::Mid), 0));

        // Low / Software tiers intentionally skip early-Z on dry maps (2012 iGPU budget).
        assert!(!early_z(
            VisualPreset::EtGold,
            Some(HardwareTier::Low),
            1024
        ));
        assert!(!early_z(
            VisualPreset::EtGold,
            Some(HardwareTier::Software),
            1024
        ));

        // Unprobed hardware falls back to the interior-heavy BSP cluster threshold.
        assert!(!early_z(VisualPreset::EtGold, None, below));
        assert!(early_z(VisualPreset::EtGold, None, at_threshold));

        // Classic never forces early-Z regardless of hardware tier or map complexity.
        for tier in [
            None,
            Some(HardwareTier::High),
            Some(HardwareTier::Mid),
            Some(HardwareTier::Low),
            Some(HardwareTier::Software),
        ] {
            assert!(!early_z(VisualPreset::Classic, tier, 1024));
        }
    }

    #[test]
    fn camera_depth_prepass_tracks_mid_high_low_tiers_and_classic_on_dry_maps() {
        let mut app = depth_policy_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            // Mid-tier default reflective water (`r_waterQuality 1`): previously stripped
            // DepthPrepass on dry maps.
            s.overrides.water_quality = Some(1);
        }
        app.insert_resource(profile_for(HardwareTier::Mid));
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Switching to Low tier + Classic water on a dry map removes DepthPrepass for 2012 iGPUs.
        app.world_mut()
            .resource_mut::<HardwareProfileState>()
            .recommendation
            .tier = HardwareTier::Low;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(0);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Explicitly enabling high-quality water (`r_waterQuality 2`) still enables DepthPrepass
        // even on Low tier because water depth sampling requires it.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(2);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Classic strips DepthPrepass even on High tier.
        app.world_mut()
            .resource_mut::<HardwareProfileState>()
            .recommendation
            .tier = HardwareTier::High;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
    }

    #[test]
    fn unprobed_interior_heavy_bsp_enables_depth_prepass_under_et_gold_only() {
        let mut app = depth_policy_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            s.overrides.water_quality = Some(0);
        }
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Loading an interior-heavy BSP (>= 256 PVS clusters) activates early-Z DepthPrepass.
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(bsp_with_clusters(512));
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Switching to Classic disables DepthPrepass cleanly on the same map.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
    }
}
