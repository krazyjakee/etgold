//! Visual Lab camera orchestration (`#188`, `#190`, `#196`–`#198`, `#310`–`#313`): IBL,
//! volumetric fog (sun + local lights), SSR, SMAA / TAA, manual mip bias, CAS, motion blur,
//! shadow filtering, and depth / motion-vector prepass components, plus the volumetric `FogVolume`.

use std::collections::HashMap;

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::{Smaa, SmaaPreset};
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{
    DeferredPrepass, DepthPrepass, MotionVectorPrepass, NormalPrepass, PreviousViewData,
};
use bevy::light::{
    EnvironmentMapLight, FogVolume, GeneratedEnvironmentMapLight, ShadowFilteringMethod,
    VolumetricFog, VolumetricLight,
};
use bevy::math::Affine3A;
use bevy::pbr::ScreenSpaceReflections;
use bevy::post_process::motion_blur::MotionBlur;
use bevy::prelude::*;
use bevy::render::camera::{MipBias, TemporalJitter};

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, IblProbeMode, VisualLabAaMode, VisualLabConfig,
    VisualLabDiagnostics, VisualLabRuntimeAssets, VisualLabShadowFilter,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::ZoomOverlayState;
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::fog::{FogSpec, GlobalFogState};
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::pipeline_warmup::{RenderPipelinesReady, WarmupPlaceholderIbl};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

/// Number of completed render frames observed after `EnvironmentMapLight` is present and
/// `PipelineCache` has compiled the startup compute pipelines before detaching
/// `GeneratedEnvironmentMapLight` (`#349`).
///
/// Frame 1 uploads new `Image` assets into `RenderAssets<GpuImage>`; Frame 2 extracts
/// `RenderEnvironmentMap` and dispatches all 5 generator compute passes (`copy`,
/// `downsample_first`, `downsample_second`, `radiance`, `irradiance`) into the persistent
/// `EnvironmentMapLight` cubemap targets.
const IBL_BAKE_READY_RENDER_FRAMES: u32 = 2;

/// Tracks one-shot GPU prefiltering of the active sky IBL cubemap so
/// `GeneratedEnvironmentMapLight` is removed once `EnvironmentMapLight` has been populated
/// (`#349`).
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
/// last active local volumetric point light drops out (`#369`), preventing repeated `FogVolume`
/// spawn/despawn and `VolumetricFog` insert/remove thrash across transient combat explosions.
pub const LOCAL_VOLUMETRIC_HOLD_SECS: f32 = 4.0;

/// Tracks the last time local volumetric point lights were active on the current map so transient
/// `1 -> 0 -> 1` combat-light transitions keep [`VolumetricFog`] / [`VisualLabFogVolume`] stable
/// (`#369`).
#[derive(Debug, Default)]
pub struct LocalVolumetricHold {
    last_bsp: Option<usize>,
    last_active_secs: Option<f32>,
}

/// Marker for the Visual Lab volumetric fog volume entity (`#190`).
#[derive(Component, Debug, Clone, Copy)]
pub struct VisualLabFogVolume;

/// Target extinction (per Quake unit) of the volumetric sun-shaft medium at
/// `r_expVolumetricIntensity 1` (`#190`): a thin, purely scattering haze (~6% attenuation over
/// a 1000-unit sight line). The visible effect is the sun light it scatters in (Bevy scales that
/// by the sun's ~30 klx illuminance, so even this thin medium yields clear shafts toward the
/// sun), not the extinction: a denser medium only darkens the frame and the sky.
pub const VOLUMETRIC_TARGET_DENSITY: f32 = 0.000_26;

/// Henyey-Greenstein asymmetry of the haze: strongly forward scattering, so the in-scattered
/// sun light concentrates in shafts toward the sun instead of a uniform wash over the frame.
pub const VOLUMETRIC_SCATTERING_ASYMMETRY: f32 = 0.78;

/// Half edge (Quake units) of the camera-centred volumetric fog cube (`#190`).
///
/// Bevy attenuates the in-scattered sun light by `exp(-density * bounding_radius)` of the whole
/// volume and only in-scatters inside the sun's shadow cascades, so a world-sized volume (radius
/// ~5000+ units on stock maps) extinguished every shaft while still darkening the frame and the
/// sky. A camera-attached cube keeps the radius (`sqrt(3) * 1536 ~= 2660`) inside the shortest
/// preset cascade range (Ultra 3072 units) and bounds the sky's extinction to a few percent.
pub const VOLUMETRIC_VOLUME_HALF_EXTENT: f32 = 1536.0;

/// Fraction of the target density always kept so shafts stay faintly visible on foggy maps.
pub const VOLUMETRIC_MIN_FRACTION: f32 = 0.1;

/// Map-fog extinction (per Quake unit) at which the volumetric medium is backed off to
/// [`VOLUMETRIC_MIN_FRACTION`]: linear fog that is opaque at ~1500 units (`ln 20 / 1500`).
pub const VOLUMETRIC_DENSE_FOG_EXTINCTION: f32 = 0.002;

/// Volumetric `FogVolume::density_factor` (pure scattering, so the extinction) for `intensity`
/// given the view's effective map fog (`#190`).
///
/// The map's own fog (`fogvars` / `fogParms` / server / water fog) is already a participating
/// medium with extinction `k` ([`FogSpec::extinction_coefficient`]). The volumetric haze backs
/// off linearly with `k`, down to [`VOLUMETRIC_MIN_FRACTION`] of the target at
/// [`VOLUMETRIC_DENSE_FOG_EXTINCTION`], so dense-fog maps (radar, fueldump, night maps) never
/// double-fog, while the very light far fog of sunny maps (oasis: opaque at 20480 units) keeps
/// almost the full effect.
#[must_use]
pub fn volumetric_density(intensity: f32, map_fog: Option<FogSpec>) -> f32 {
    let target = VOLUMETRIC_TARGET_DENSITY * intensity.clamp(0.0, 2.0);
    let map_k = map_fog.map_or(0.0, |f| f.extinction_coefficient());
    target * (1.0 - map_k / VOLUMETRIC_DENSE_FOG_EXTINCTION).clamp(VOLUMETRIC_MIN_FRACTION, 1.0)
}

/// Resolves the camera [`MipBias`] value for `eff` (`#311`), composing manual `r_expMipBias`
/// cleanly with TAA's automatic `-1.0` mip bias.
///
/// Returns `None` when neither TAA nor a non-zero manual bias is active so the `MipBias`
/// component is removed cleanly.
#[must_use]
pub fn resolved_mip_bias(eff: &EffectiveVisualLab) -> Option<f32> {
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

/// Resolves the [`ShadowFilteringMethod`] override for `eff` (`#313`).
///
/// Returns `None` when set to `Inherit` or when directional shadows are disabled so the camera
/// restores Bevy's default filtering cleanly.
#[must_use]
pub const fn resolved_shadow_filter(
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

/// Single-frame displacement threshold (Quake units; 1:1 with Bevy world units) above which a
/// camera or dynamic entity is treated as a teleport/hard cut so temporal history and per-object
/// motion vectors reset to zero velocity (`#375`).
pub const TELEPORT_RESET_DISTANCE_UNITS: f32 = 128.0;

/// Horizontal FOV threshold (degrees) below which a perspective view is treated as zoomed/scoped
/// for competitive motion-blur suppression (`#375`). W:ET sniper / binocular zoom caps at `40°`,
/// while Bevy's default `PerspectiveProjection` (`45°`, aspect `1.0`) remains un-suppressed.
pub const SCOPED_FOV_X_THRESHOLD_DEG: f32 = 44.5;

/// Single-frame vertical FOV change (radians, `15°`) treated as an instant scope/zoom cut
/// (`#375`).
const FOV_CUT_THRESHOLD_RAD: f32 = 15.0 * std::f32::consts::PI / 180.0;

/// `persistant[PERS_SPAWN_COUNT]` index in W:ET `playerState_t` (increments on every respawn).
const PERS_SPAWN_COUNT: usize = 4;

/// Maximum per-frame angular smear arc (radians, ~`2.6°`) allowed under motion blur so high-speed
/// competitive flick turns never blur the viewport unreadable (`#375`).
const MOTION_BLUR_MAX_ARC_RAD: f32 = 0.045;

/// Angular speed knee (rad/s, ~`460°/s`) above which motion blur shutter angle smoothly attenuates
/// (`#375`).
const MOTION_BLUR_FLICK_RAD_PER_SEC: f32 = 8.0;

/// Minimum angular-speed attenuation factor when flicking above [`MOTION_BLUR_FLICK_RAD_PER_SEC`].
const MOTION_BLUR_MIN_FLICK_SCALE: f32 = 0.15;

/// Returns `true` when any Visual Lab feature requires the camera `MotionVectorPrepass` and
/// per-object motion vector history tracking (`#375`).
#[must_use]
pub fn motion_vectors_needed(eff: &EffectiveVisualLab) -> bool {
    eff.motion_vectors
        || eff.aa_mode == VisualLabAaMode::Taa
        || (eff.motion_blur.is_finite() && eff.motion_blur > 0.001)
}

/// Returns `true` when every matrix column and translation element of `affine` is finite.
#[must_use]
pub fn affine_is_finite(affine: &Affine3A) -> bool {
    affine.matrix3.x_axis.is_finite()
        && affine.matrix3.y_axis.is_finite()
        && affine.matrix3.z_axis.is_finite()
        && affine.translation.is_finite()
}

/// Returns `true` when the camera is in a zoomed sniper scope or binocular view (`#375`).
#[must_use]
pub fn is_camera_zoomed(zoom: Option<&ZoomOverlayState>, projection: Option<&Projection>) -> bool {
    if zoom.is_some_and(|z| z.scoped || z.binoculars) {
        return true;
    }
    let Some(Projection::Perspective(perspective)) = projection else {
        return false;
    };
    if !perspective.fov.is_finite() || perspective.fov <= 0.0 {
        return false;
    }
    let fov_x = if perspective.aspect_ratio.is_finite() && perspective.aspect_ratio > 0.0 {
        2.0 * ((perspective.fov * 0.5).tan() * perspective.aspect_ratio).atan()
    } else {
        perspective.fov
    };
    fov_x < SCOPED_FOV_X_THRESHOLD_DEG.to_radians()
}

/// Computes the effective [`MotionBlur::shutter_angle`] for the frame (`#375`), suppressing blur
/// completely during scoped/binocular views or hard cuts and clamping extreme angular flick turns
/// for competitive readability.
#[must_use]
pub fn effective_motion_blur_shutter(
    scale: f32,
    scoped_or_zoomed: bool,
    hard_cut: bool,
    delta_angle_rad: f32,
    dt_secs: f32,
) -> f32 {
    if !scale.is_finite() || scale <= 0.001 || scoped_or_zoomed || hard_cut {
        return 0.0;
    }
    let base_shutter = scale.clamp(0.0, 1.0) * 0.5;
    if !delta_angle_rad.is_finite() {
        return 0.0;
    }
    let angle = delta_angle_rad.abs();
    let arc_shutter = if angle > 1e-4 && angle * base_shutter > MOTION_BLUR_MAX_ARC_RAD {
        MOTION_BLUR_MAX_ARC_RAD / angle
    } else {
        base_shutter
    };
    let vel_shutter = if dt_secs.is_finite() && dt_secs > 1e-4 {
        let omega = angle / dt_secs;
        if omega > MOTION_BLUR_FLICK_RAD_PER_SEC {
            let vel_scale =
                (MOTION_BLUR_FLICK_RAD_PER_SEC / omega).clamp(MOTION_BLUR_MIN_FLICK_SCALE, 1.0);
            base_shutter * vel_scale
        } else {
            base_shutter
        }
    } else {
        base_shutter
    };
    arc_shutter.min(vel_shutter).clamp(0.0, base_shutter)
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
    (map_load, pipelines_ready, time): (
        Option<Res<MapLoadState>>,
        Option<Res<RenderPipelinesReady>>,
        Option<Res<Time>>,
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

    // #349: Once Bevy's compute generator has filtered the static sky cubemap into the camera's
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

    // #369: Hold local volumetric fog active across brief `1 -> 0 -> 1` combat-light gaps on the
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

    let has_water = runtime.water_surface_batches > 0;
    let state_key = (
        eff,
        settings.preset,
        runtime.has_sun,
        has_local_volumetric,
        ibl_id,
        has_water,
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

    // Check volumetric eligibility: sun shafts require directional CSM shadows + map sun (#190);
    // local point-light volumetrics (#310) work independently on indoor/night maps without sun.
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

    // Check SSR/TAA MSAA compatibility note (#197, #198).
    let force_msaa_off = profile.ssao_quality.is_some()
        || eff.ssr
        || eff.aa_mode == VisualLabAaMode::Taa
        || eff.aa_mode == VisualLabAaMode::Smaa;
    diag.ssr_note = if eff.ssr && profile.msaa != Msaa::Off {
        "Active (switched MSAA -> post-process AA)".to_owned()
    } else if eff.ssr {
        "Active".to_owned()
    } else {
        String::new()
    };
    diag.ibl_mode = if eff.ibl && runtime.ibl_cubemap.is_some() {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };

    // Synchronize VolumetricLight on MapSunLight (strictly sun-eligible) & camera-attached
    // FogVolume (active for sun shafts OR local volumetric point lights, #190 / #310).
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

    // Apply per-camera Visual Lab components with diff-only updates (#369) so unchanged camera
    // components (especially `TemporalAntiAliasing` history and pipeline-specializing prepasses)
    // are never re-inserted unnecessarily.
    let map_loading = map_load.as_deref().is_some_and(MapLoadState::is_loading);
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

        // #188 / #349 / #10 HDR Sky IBL (one-shot GPU prefilter per 64×64 Rgba16Float cubemap)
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
        } else if eff.ibl && has_placeholder_ibl && map_loading {
            // Keep the zero-intensity pre-allocated `EnvironmentMapLight` while the background map
            // load is still running so prewarmed pipelines keep `ENVIRONMENT_MAP` enabled.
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

        // #190 / #310 VolumetricFog on camera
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

        // #197 ScreenSpaceReflections (strict roughness threshold so matte custom floors stay matte)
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

        // #196 / #200 / #312 / #313 DepthPrepass for depth-aware water, soft particles, motion
        // blur, contact shadows, and kept for SSR / TAA (which require it), high-quality water
        // (`r_waterQuality 2` when the map actually has water), and the preset's SSAO.
        let water_needs_depth = profile.water_quality >= 0.9 && has_water;
        if eff.water_depth
            || eff.soft_particles
            || eff.ssr
            || taa
            || motion_blur_on
            || contact_shadows_on
            || water_needs_depth
        {
            if !depth_inserted {
                ec.insert(DepthPrepass);
            }
        } else if profile.ssao_quality.is_none() && has_depth_prepass {
            ec.remove::<DepthPrepass>();
        }
        if profile.ssao_quality.is_none() {
            ec.remove::<NormalPrepass>();
        }

        // #198 SMAA / TAA override & MSAA coordination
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
                // #369: Never overwrite an existing `TemporalAntiAliasing` with `default()`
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

        // #311 Manual texture mip bias (applied after AA handling so TAA's default MipBias(-1.0)
        // composes cleanly and disabling TAA never strips an active manual mip bias).
        if let Some(bias) = mip_bias {
            if existing_mip_bias.is_none_or(|cur| (cur.0 - bias).abs() > 1e-6) {
                ec.insert(MipBias(bias));
            }
        } else if existing_mip_bias.is_some() {
            ec.remove::<MipBias>();
        }

        // #312 / #375 Opt-in camera & object motion blur and true per-object motion vectors
        // (`r_expMotionVectors`, coordinating `MotionVectorPrepass` across TAA & MotionBlur).
        if let Some(scale) = motion_blur_scale {
            let desired_shutter = scale * 0.5;
            let blur_scale_changed = (prev_motion_blur - eff.motion_blur).abs() > 1e-6;
            if existing_motion_blur.is_none_or(|cur| cur.samples != 2 || blur_scale_changed)
                && existing_motion_blur.is_none_or(|cur| {
                    (cur.shutter_angle - desired_shutter).abs() > 1e-6 || cur.samples != 2
                })
            {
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

        // #313 Shadow softness filtering override (Hardware2x2 / Gaussian / Temporal).
        if let Some(method) = shadow_filter {
            if existing_shadow_filter != Some(&method) {
                ec.insert(method);
            }
        } else if existing_shadow_filter.is_some() {
            ec.remove::<ShadowFilteringMethod>();
        }

        // #198 Contrast Adaptive Sharpening (CAS)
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
/// `DepthPrepass` and `MipBias` are coordinated explicitly by the caller (`#198`, `#311`, `#312`,
/// `#375`).
fn remove_taa_components(ec: &mut EntityCommands<'_>, keep_motion_vectors: bool) {
    ec.remove::<(TemporalAntiAliasing, TemporalJitter)>();
    if !keep_motion_vectors {
        ec.remove::<MotionVectorPrepass>();
    }
}

/// Compact snapshot of live playerstate cut-trigger fields (`#375`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlayerCutSnapshot {
    teleport_bit: i32,
    client_num: i32,
    pm_type: i32,
    team: i32,
    spawn_count: i32,
}

/// Last finite camera pose & zoom state used to detect single-frame hard cuts and flick speeds
/// (`#375`).
#[derive(Debug, Clone, Copy)]
struct PrevCameraPose {
    translation: Vec3,
    rotation: Quat,
    fov_y: Option<f32>,
    zoomed: bool,
}

/// Per-frame temporal camera history tracked by [`sync_camera_motion_history_system`] (`#375`).
#[derive(Debug, Default)]
pub struct CameraMotionHistoryState {
    initialized: bool,
    last_bsp: Option<usize>,
    last_map_name: Option<String>,
    last_live_active: bool,
    last_ps: Option<PlayerCutSnapshot>,
    cameras: HashMap<Entity, PrevCameraPose>,
}

/// `PostUpdate` (after `TransformSystems::Propagate` and `CameraUpdateSystems`):
/// detects camera hard cuts (map changes, `> 128` Quake-unit jumps, `EF_TELEPORT_BIT`, respawns,
/// spectator follow-target switches, scope/FOV cuts, non-finite transforms) to reset
/// [`TemporalAntiAliasing`] history and snap [`PreviousViewData`], and enforces competitive
/// [`MotionBlur`] readability (suppressing blur on scoped/binocular views & cut frames and
/// clamping extreme angular flick turns) (`#375`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_camera_motion_history_system(
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (live_frame, session, zoom, time): (
        Option<Res<LiveFrame>>,
        Option<Res<ClientGameSession>>,
        Option<Res<ZoomOverlayState>>,
        Option<Res<Time>>,
    ),
    mut cameras: Query<
        (
            Entity,
            &GlobalTransform,
            Option<&Camera>,
            Option<&Projection>,
            Option<&mut TemporalAntiAliasing>,
            Option<&mut MotionBlur>,
            Option<&mut PreviousViewData>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut history: Local<CameraMotionHistoryState>,
) {
    let history = &mut *history;
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    if !motion_vectors_needed(&eff) {
        if history.initialized || !history.cameras.is_empty() {
            *history = CameraMotionHistoryState::default();
        }
        return;
    }

    let bsp_ptr = loaded_map
        .bsp
        .as_ref()
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let map_changed = history.initialized
        && (history.last_bsp != bsp_ptr || history.last_map_name != loaded_map.map_name);
    history.last_bsp = bsp_ptr;
    if history.last_map_name != loaded_map.map_name {
        history.last_map_name = loaded_map.map_name.clone();
    }

    let live_active = live_frame.as_deref().is_some_and(|f| f.active);
    let current_ps = if live_active {
        session.as_deref().map(|s| {
            let ps = s.cgame.prediction.predicted_player_state();
            PlayerCutSnapshot {
                teleport_bit: ps.e_flags & etgold_cgame::EF_TELEPORT_BIT,
                client_num: ps.client_num,
                pm_type: ps.pm_type,
                team: i32::from(ps.persistant[etgold_physics::PERS_TEAM]),
                spawn_count: i32::from(ps.persistant[PERS_SPAWN_COUNT]),
            }
        })
    } else {
        None
    };
    let live_cut = history.initialized
        && (history.last_live_active != live_active
            || matches!(
                (history.last_ps, current_ps),
                (Some(prev), Some(curr)) if prev != curr
            ));
    history.last_live_active = live_active;
    history.last_ps = current_ps;
    let global_cut = map_changed || live_cut;

    let dt = time.as_deref().map_or(0.0, Time::delta_secs);
    for (cam_entity, gt, camera_opt, projection, mut taa_opt, mut mb_opt, mut prev_view_opt) in
        &mut cameras
    {
        let affine = gt.affine();
        let finite = affine_is_finite(&affine);
        let (cur_rot, cur_pos) = if finite {
            let (_, rot_raw, pos) = gt.to_scale_rotation_translation();
            let rot = if rot_raw.is_finite() && rot_raw.length_squared() > 1e-6 {
                rot_raw.normalize()
            } else {
                Quat::IDENTITY
            };
            (rot, pos)
        } else {
            (Quat::IDENTITY, Vec3::ZERO)
        };
        let cur_fov_y = match projection {
            Some(Projection::Perspective(p)) if p.fov.is_finite() => Some(p.fov),
            _ => None,
        };
        let cur_zoomed = is_camera_zoomed(zoom.as_deref(), projection);

        let prev = history.cameras.get(&cam_entity).copied();
        let (local_cut, delta_angle) = if !finite {
            (true, 0.0)
        } else if let Some(prev) = prev {
            let jump_sq = cur_pos.distance_squared(prev.translation);
            let dist_cut = !jump_sq.is_finite()
                || jump_sq > TELEPORT_RESET_DISTANCE_UNITS * TELEPORT_RESET_DISTANCE_UNITS;
            let fov_cut = match (prev.fov_y, cur_fov_y) {
                (Some(a), Some(b)) => (a - b).abs() > FOV_CUT_THRESHOLD_RAD,
                _ => false,
            };
            let zoom_cut = prev.zoomed != cur_zoomed;
            let angle = prev.rotation.angle_between(cur_rot);
            (
                dist_cut || fov_cut || zoom_cut,
                if angle.is_finite() { angle } else { 0.0 },
            )
        } else {
            (false, 0.0)
        };
        let hard_cut = global_cut || local_cut;

        if finite {
            history.cameras.insert(
                cam_entity,
                PrevCameraPose {
                    translation: cur_pos,
                    rotation: cur_rot,
                    fov_y: cur_fov_y,
                    zoomed: cur_zoomed,
                },
            );
        } else {
            history.cameras.remove(&cam_entity);
        }

        if hard_cut {
            if let Some(taa) = taa_opt.as_deref_mut()
                && !taa.reset
            {
                taa.reset = true;
            }
            if finite
                && let Some(prev_view) = prev_view_opt.as_deref_mut()
                && let Some(cam) = camera_opt
            {
                let clip_from_view = cam.clip_from_view();
                let view_from_world = Mat4::from(affine.inverse());
                let view_from_clip = clip_from_view.inverse();
                if view_from_world.is_finite()
                    && clip_from_view.is_finite()
                    && view_from_clip.is_finite()
                {
                    *prev_view = PreviousViewData {
                        view_from_world,
                        clip_from_world: clip_from_view * view_from_world,
                        unjittered_clip_from_world: clip_from_view * view_from_world,
                        clip_from_view,
                        world_from_clip: Mat4::from(affine) * view_from_clip,
                        view_from_clip,
                    };
                }
            }
        }

        if let Some(mb) = mb_opt.as_deref_mut() {
            let target_shutter = effective_motion_blur_shutter(
                eff.motion_blur,
                cur_zoomed,
                hard_cut,
                delta_angle,
                dt,
            );
            if (mb.shutter_angle - target_shutter).abs() > 1e-5 {
                mb.shutter_angle = target_shutter;
            }
        }
    }

    if history.cameras.len() > 4 {
        history.cameras.retain(|e, _| cameras.contains(*e));
    }
    history.initialized = true;
}

#[cfg(test)]
mod tests {
    use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
    use bevy::light::DirectionalLightShadowMap;
    use bevy::pbr::ScreenSpaceAmbientOcclusion;

    use super::*;
    use crate::render::fog::FogMode;
    use crate::render::lighting::MapSunLight;
    use crate::render::presets::{RenderAntiAliasing, apply_render_settings_system};

    /// Preset camera system + Visual Lab camera system, in their `EtRenderPlugin` order.
    fn camera_app(preset: VisualPreset) -> App {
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

    fn set_config(app: &mut App, f: impl FnOnce(&mut VisualLabConfig)) {
        f(&mut app.world_mut().resource_mut::<VisualLabConfig>());
    }

    fn fog_volumes(app: &mut App) -> Vec<FogVolume> {
        let mut q = app
            .world_mut()
            .query_filtered::<&FogVolume, With<VisualLabFogVolume>>();
        q.iter(app.world()).cloned().collect()
    }

    #[test]
    fn volumetric_density_backs_off_under_map_fog() {
        let target = VOLUMETRIC_TARGET_DENSITY * 0.6;
        assert!((volumetric_density(0.6, None) - target).abs() < 1e-12);
        // Oasis-like light far fog barely changes the haze; dense fog floors it (never double
        // fog).
        let thin = FogSpec::from_gl(0.0, 20_000.0, Vec3::ONE, 1.1);
        let dense = FogSpec::from_gl(0.0, 900.0, Vec3::ONE, 1.1);
        let thin_d = volumetric_density(0.6, thin);
        assert!(thin_d < target && thin_d > target * 0.9);
        assert!((volumetric_density(0.6, dense) - target * VOLUMETRIC_MIN_FRACTION).abs() < 1e-12);
        // Denser map fog never yields more haze, and the haze never exceeds the target.
        let mut last = f32::INFINITY;
        for end in [20_000.0, 12_000.0, 6000.0, 3000.0, 1500.0, 600.0] {
            let d = volumetric_density(1.0, FogSpec::from_gl(0.0, end, Vec3::ONE, 1.1));
            assert!(d <= last && d <= VOLUMETRIC_TARGET_DENSITY);
            assert!(d >= VOLUMETRIC_TARGET_DENSITY * VOLUMETRIC_MIN_FRACTION - 1e-12);
            last = d;
        }
        assert_eq!(volumetric_density(0.0, None), 0.0);
        // A volume-wide sight line keeps the sky essentially unattenuated at full intensity.
        let max_ray = VOLUMETRIC_VOLUME_HALF_EXTENT * 3.0_f32.sqrt();
        assert!((-volumetric_density(2.0, None) * max_ray).exp() > 0.6);
        assert!(max_ray < crate::render::presets::ULTRA_SHADOW_MAX_DISTANCE);
    }

    #[test]
    fn volumetric_fog_attaches_removes_and_auto_bypasses_live() {
        let mut app = camera_app(VisualPreset::EtGold);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        let sun = app
            .world_mut()
            .spawn((
                DirectionalLight::default(),
                MapSunLight {
                    base_illuminance: 10_000.0,
                },
            ))
            .id();
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_none());

        set_config(&mut app, |c| {
            c.enabled = true;
            c.volumetric_fog = true;
        });
        app.update();
        {
            let w = app.world();
            assert!(w.get::<VolumetricFog>(cam).is_some());
            assert!(w.get::<Hdr>(cam).is_some());
            assert!(w.get::<VolumetricLight>(sun).is_some());
            assert!(w.resource::<VisualLabDiagnostics>().volumetric_active);
        }
        let vols = fog_volumes(&mut app);
        assert_eq!(vols.len(), 1);
        assert!((vols[0].density_factor - volumetric_density(0.6, None)).abs() < 1e-9);
        // Pure scattering haze riding on the camera (bounded radius, inside the cascades).
        assert_eq!((vols[0].absorption, vols[0].scattering), (0.0, 1.0));
        let mut q = app
            .world_mut()
            .query_filtered::<(&ChildOf, &Transform), With<VisualLabFogVolume>>();
        let (parent, tf) = q.single(app.world()).unwrap();
        assert_eq!(parent.parent(), cam);
        assert_eq!(tf.scale, Vec3::splat(2.0 * VOLUMETRIC_VOLUME_HALF_EXTENT));

        // A map change despawns every `MapEntity` (the volume too): it is re-spawned, no panic.
        let mut q = app
            .world_mut()
            .query_filtered::<Entity, With<VisualLabFogVolume>>();
        let old = q.iter(app.world()).next().unwrap();
        app.world_mut().despawn(old);
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("oasis".into());
        app.update();
        app.update();
        assert_eq!(fog_volumes(&mut app).len(), 1);
        assert_ne!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .volumetric_volume,
            Some(old)
        );

        // Dense map fog floors the scattering density of the same volume (no respawn).
        app.world_mut().resource_mut::<GlobalFogState>().map = Some(FogSpec {
            color: Vec3::splat(0.5),
            mode: FogMode::Linear {
                start: 0.0,
                end: 800.0,
            },
        });
        app.update();
        let vols = fog_volumes(&mut app);
        assert_eq!(vols.len(), 1);
        assert!(
            (vols[0].density_factor - VOLUMETRIC_TARGET_DENSITY * 0.6 * VOLUMETRIC_MIN_FRACTION)
                .abs()
                < 1e-9
        );

        // `r_shadowQuality 0` (no directional shadows) auto-bypasses.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        app.update();
        {
            let w = app.world();
            assert!(w.get::<VolumetricFog>(cam).is_none());
            assert!(w.get::<VolumetricLight>(sun).is_none());
            let diag = w.resource::<VisualLabDiagnostics>();
            assert!(!diag.volumetric_active);
            assert!(diag.volumetric_note.contains("shadows"));
        }
        assert!(fog_volumes(&mut app).is_empty());

        // Shadows back, but a map without `q3map_sun` also bypasses.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = None;
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = false;
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_none());
        assert!(
            app.world()
                .resource::<VisualLabDiagnostics>()
                .volumetric_note
                .contains("q3map_sun")
        );

        // Sun again -> on; Classic -> fully removed, HDR handed back to the (SDR) preset.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(fog_volumes(&mut app).is_empty());
        let w = app.world();
        assert!(w.get::<VolumetricFog>(cam).is_none());
        assert!(w.get::<VolumetricLight>(sun).is_none());
        assert!(w.get::<Hdr>(cam).is_none());
    }

    #[test]
    fn ssr_round_trips_msaa_ssao_and_fxaa_camera_state() {
        let configs = [
            (Some(RenderAntiAliasing::Msaa4x), Some(false)),
            (Some(RenderAntiAliasing::Fxaa), Some(false)),
            (Some(RenderAntiAliasing::Off), Some(false)),
            (Some(RenderAntiAliasing::Msaa4x), Some(true)),
            (Some(RenderAntiAliasing::Fxaa), Some(true)),
        ];
        for (aa, ssao) in configs {
            let mut app = camera_app(VisualPreset::EtGold);
            {
                let mut s = app.world_mut().resource_mut::<RenderSettings>();
                s.overrides.anti_aliasing = aa;
                s.overrides.ssao = ssao;
            }
            let profile = app.world().resource::<RenderSettings>().profile();
            let cam = app.world_mut().spawn(Camera3d::default()).id();
            app.update();
            let baseline = |w: &World| {
                (
                    *w.get::<Msaa>(cam).unwrap(),
                    w.get::<Fxaa>(cam).is_some(),
                    w.get::<ScreenSpaceAmbientOcclusion>(cam).is_some(),
                    w.get::<DepthPrepass>(cam).is_some(),
                    w.get::<Hdr>(cam).is_some(),
                )
            };
            let before = baseline(app.world());
            assert_eq!(before.0, profile.msaa, "{aa:?}/{ssao:?}");
            assert_eq!(before.1, profile.fxaa_enabled);
            assert_eq!(before.2, profile.ssao_quality.is_some());

            set_config(&mut app, |c| {
                c.enabled = true;
                c.ssr = true;
            });
            app.update();
            {
                let w = app.world();
                assert_eq!(*w.get::<Msaa>(cam).unwrap(), Msaa::Off);
                assert!(w.get::<ScreenSpaceReflections>(cam).is_some());
                assert!(w.get::<DeferredPrepass>(cam).is_some());
                assert!(w.get::<DepthPrepass>(cam).is_some());
                assert!(w.get::<Hdr>(cam).is_some());
                // MSAA -> post-process AA when SSR forces `Msaa::Off`.
                assert_eq!(
                    w.get::<Fxaa>(cam).is_some(),
                    profile.fxaa_enabled || profile.msaa != Msaa::Off
                );
                assert_eq!(
                    w.get::<ScreenSpaceAmbientOcclusion>(cam).is_some(),
                    profile.ssao_quality.is_some()
                );
                let note = &w.resource::<VisualLabDiagnostics>().ssr_note;
                assert_eq!(note.contains("MSAA"), profile.msaa != Msaa::Off);
            }

            set_config(&mut app, |c| c.ssr = false);
            app.update();
            let w = app.world();
            assert_eq!(
                baseline(w),
                before,
                "SSR off did not restore {aa:?}/{ssao:?}"
            );
            assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
            assert!(w.get::<DeferredPrepass>(cam).is_none());
        }
    }

    #[test]
    fn aa_modes_swap_cleanly_and_classic_forces_its_own_aa() {
        let mut app = camera_app(VisualPreset::EtGold);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        let enhanced = app.world().resource::<RenderSettings>().profile();

        set_config(&mut app, |c| {
            c.enabled = true;
            c.aa_mode = VisualLabAaMode::Smaa;
            c.sharpen = 0.4;
        });
        app.update();
        {
            let w = app.world();
            assert!(w.get::<Smaa>(cam).is_some());
            assert!(w.get::<Fxaa>(cam).is_none());
            assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
            assert_eq!(*w.get::<Msaa>(cam).unwrap(), Msaa::Off);
            let cas = w.get::<ContrastAdaptiveSharpening>(cam).unwrap();
            assert!((cas.sharpening_strength - 0.4).abs() < 1e-6);
        }

        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
        app.update();
        {
            let w = app.world();
            assert!(w.get::<Smaa>(cam).is_none());
            assert!(w.get::<TemporalAntiAliasing>(cam).is_some());
            assert!(w.get::<TemporalJitter>(cam).is_some());
            assert!(w.get::<MotionVectorPrepass>(cam).is_some());
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // TAA -> inherit: no jitter / mip bias / motion vectors / depth left behind.
        set_config(&mut app, |c| {
            c.aa_mode = VisualLabAaMode::Inherit;
            c.sharpen = 0.0;
        });
        app.update();
        {
            let w = app.world();
            for present in [
                w.get::<TemporalAntiAliasing>(cam).is_some(),
                w.get::<TemporalJitter>(cam).is_some(),
                w.get::<MipBias>(cam).is_some(),
                w.get::<MotionVectorPrepass>(cam).is_some(),
                w.get::<Smaa>(cam).is_some(),
                w.get::<ContrastAdaptiveSharpening>(cam).is_some(),
            ] {
                assert!(!present);
            }
            assert_eq!(
                w.get::<DepthPrepass>(cam).is_some(),
                enhanced.ssao_quality.is_some()
            );
            assert_eq!(*w.get::<Msaa>(cam).unwrap(), enhanced.msaa);
            assert_eq!(w.get::<Fxaa>(cam).is_some(), enhanced.fxaa_enabled);
        }

        // Classic overrides any experimental AA mode with its own (SDR, preset AA).
        set_config(&mut app, |c| {
            c.aa_mode = VisualLabAaMode::Taa;
            c.sharpen = 0.8;
        });
        app.update();
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        let classic = VisualPreset::Classic.profile();
        let w = app.world();
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(w.get::<TemporalJitter>(cam).is_none());
        assert!(w.get::<MotionVectorPrepass>(cam).is_none());
        assert!(w.get::<Smaa>(cam).is_none());
        assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_none());
        assert!(w.get::<DepthPrepass>(cam).is_none());
        assert!(w.get::<Hdr>(cam).is_none());
        assert_eq!(*w.get::<Msaa>(cam).unwrap(), classic.msaa);
        assert_eq!(w.get::<Fxaa>(cam).is_some(), classic.fxaa_enabled);
    }

    #[test]
    fn local_volumetric_lights_activate_fog_volume_without_sun_and_teardown_cleanly() {
        let mut app = camera_app(VisualPreset::EtGold);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        let sun = app
            .world_mut()
            .spawn((
                DirectionalLight::default(),
                MapSunLight {
                    base_illuminance: 10_000.0,
                },
            ))
            .id();
        // Indoor / night map: no q3map_sun, r_shadowQuality 0, local volumetric lights active.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        {
            let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
            rt.has_sun = false;
            rt.volumetric_local_lights_active = 2;
        }
        set_config(&mut app, |c| {
            c.enabled = true;
            c.volumetric_local_lights = true;
        });
        app.update();
        {
            let w = app.world();
            assert!(w.get::<VolumetricFog>(cam).is_some());
            assert!(w.get::<Hdr>(cam).is_some());
            // Sun does NOT get VolumetricLight because sun shafts are not eligible.
            assert!(w.get::<VolumetricLight>(sun).is_none());
            assert!(!w.resource::<VisualLabDiagnostics>().volumetric_active);
            assert!(
                w.resource::<VisualLabDiagnostics>()
                    .volumetric_note
                    .contains("local point lights")
            );
        }
        assert_eq!(fog_volumes(&mut app).len(), 1);

        // Dense map fog backs off local volumetric fog volume density cleanly.
        app.world_mut().resource_mut::<GlobalFogState>().map = Some(FogSpec {
            color: Vec3::splat(0.5),
            mode: FogMode::Linear {
                start: 0.0,
                end: 800.0,
            },
        });
        app.update();
        let vols = fog_volumes(&mut app);
        assert_eq!(vols.len(), 1);
        assert!(
            (vols[0].density_factor - VOLUMETRIC_TARGET_DENSITY * 0.6 * VOLUMETRIC_MIN_FRACTION)
                .abs()
                < 1e-9
        );

        // When no local lights remain in PVS/range, fog volume and VolumetricFog are removed.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .volumetric_local_lights_active = 0;
        app.update();
        assert!(fog_volumes(&mut app).is_empty());
        assert!(app.world().get::<VolumetricFog>(cam).is_none());

        // Re-activate, then Classic tears down VolumetricFog, FogVolume and HDR cleanly.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .volumetric_local_lights_active = 1;
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(fog_volumes(&mut app).is_empty());
        let w = app.world();
        assert!(w.get::<VolumetricFog>(cam).is_none());
        assert!(w.get::<Hdr>(cam).is_none());
    }

    #[test]
    fn mip_bias_clamps_composes_with_taa_and_removes_cleanly() {
        let mut eff = EffectiveVisualLab {
            active: true,
            ..Default::default()
        };
        assert_eq!(resolved_mip_bias(&eff), None);
        eff.mip_bias = -0.5;
        assert_eq!(resolved_mip_bias(&eff), Some(-0.5));
        eff.mip_bias = -4.0;
        assert_eq!(resolved_mip_bias(&eff), Some(-1.5));
        eff.mip_bias = 3.0;
        assert_eq!(resolved_mip_bias(&eff), Some(0.5));
        eff.mip_bias = f32::NAN;
        assert_eq!(resolved_mip_bias(&eff), None);

        eff.aa_mode = VisualLabAaMode::Taa;
        eff.mip_bias = 0.0;
        assert_eq!(resolved_mip_bias(&eff), Some(-1.0));
        eff.mip_bias = -0.75;
        assert_eq!(resolved_mip_bias(&eff), Some(-1.75));
        eff.mip_bias = -1.5;
        assert_eq!(resolved_mip_bias(&eff), Some(-2.5));
        eff.mip_bias = 0.5;
        assert_eq!(resolved_mip_bias(&eff), Some(-0.5));

        let mut app = camera_app(VisualPreset::EtGold);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_none());

        // Manual mip bias without TAA.
        set_config(&mut app, |c| {
            c.enabled = true;
            c.mip_bias = -0.75;
        });
        app.update();
        assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-0.75)).abs() < 1e-6);

        // Turning TAA on composes with TAA's -1.0 default (-1.75).
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
        app.update();
        assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-1.75)).abs() < 1e-6);

        // Turning TAA back off preserves the manual -0.75 bias instead of clobbering it.
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
        app.update();
        assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-0.75)).abs() < 1e-6);

        // Resetting mip_bias to 0.0 removes MipBias cleanly.
        set_config(&mut app, |c| c.mip_bias = 0.0);
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_none());

        // Classic / r_expEnabled 0 removes MipBias cleanly.
        set_config(&mut app, |c| c.mip_bias = -0.5);
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_some());
        set_config(&mut app, |c| c.enabled = false);
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_none());

        set_config(&mut app, |c| c.enabled = true);
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<MipBias>(cam).is_none());
    }

    #[test]
    fn motion_blur_coordinates_prepasses_across_taa_ssr_ssao_and_classic() {
        let mut app = camera_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            s.overrides.water_quality = Some(0);
        }
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<MotionBlur>(cam).is_none());
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Enable MotionBlur alone -> shutter_angle = scale * 0.5, samples = 2, plus both prepasses.
        set_config(&mut app, |c| {
            c.enabled = true;
            c.motion_blur = 0.6;
        });
        app.update();
        {
            let w = app.world();
            let mb = w.get::<MotionBlur>(cam).expect("motion blur attached");
            assert!((mb.shutter_angle - 0.3).abs() < 1e-6);
            assert_eq!(mb.samples, 2);
            assert!(w.get::<MotionVectorPrepass>(cam).is_some());
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // Enable TAA alongside MotionBlur, then disable TAA -> MotionVectorPrepass stays for blur.
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
        app.update();
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
        app.update();
        {
            let w = app.world();
            assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
            assert!(w.get::<MotionBlur>(cam).is_some());
            assert!(w.get::<MotionVectorPrepass>(cam).is_some());
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // Enable TAA + SSR, then disable MotionBlur -> TAA keeps MotionVectorPrepass & DepthPrepass.
        set_config(&mut app, |c| {
            c.aa_mode = VisualLabAaMode::Taa;
            c.ssr = true;
        });
        app.update();
        set_config(&mut app, |c| c.motion_blur = 0.0);
        app.update();
        {
            let w = app.world();
            assert!(w.get::<MotionBlur>(cam).is_none());
            assert!(w.get::<MotionVectorPrepass>(cam).is_some());
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // Disable TAA while SSR remains on -> MotionVectorPrepass removed, DepthPrepass kept.
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
        app.update();
        {
            let w = app.world();
            assert!(w.get::<MotionVectorPrepass>(cam).is_none());
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // Disable SSR with SSAO enabled -> DepthPrepass kept for SSAO; Classic removes everything.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .ssao = Some(true);
        set_config(&mut app, |c| {
            c.ssr = false;
            c.motion_blur = 0.5;
        });
        app.update();
        assert!(app.world().get::<MotionBlur>(cam).is_some());
        set_config(&mut app, |c| c.motion_blur = 0.0);
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Classic bypasses motion blur & prepasses completely.
        set_config(&mut app, |c| c.motion_blur = 1.0);
        app.update();
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        let w = app.world();
        assert!(w.get::<MotionBlur>(cam).is_none());
        assert!(w.get::<MotionVectorPrepass>(cam).is_none());
        assert!(w.get::<DepthPrepass>(cam).is_none());
    }

    #[test]
    fn shadow_filter_and_contact_shadow_depth_prepass_switch_and_bypass_cleanly() {
        let mut app = camera_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            s.overrides.water_quality = Some(0);
        }
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;
        app.update();
        // Default ET Gold graduates Gaussian shadow filtering without requiring `r_expEnabled 1`,
        // while deprecated contact shadows stay Off (no DepthPrepass on dry maps).
        assert_eq!(
            app.world().get::<ShadowFilteringMethod>(cam),
            Some(&ShadowFilteringMethod::Gaussian)
        );
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Disabling shadow filtering drops ShadowFilteringMethod cleanly.
        set_config(&mut app, |c| {
            c.shadow_filter = VisualLabShadowFilter::Inherit;
            c.contact_shadows = false;
        });
        app.update();
        assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Switch through Hardware2x2, Gaussian, Temporal, and enable contact shadows.
        for (mode, expected) in [
            (
                VisualLabShadowFilter::Hardware2x2,
                ShadowFilteringMethod::Hardware2x2,
            ),
            (
                VisualLabShadowFilter::Gaussian,
                ShadowFilteringMethod::Gaussian,
            ),
            (
                VisualLabShadowFilter::Temporal,
                ShadowFilteringMethod::Temporal,
            ),
        ] {
            set_config(&mut app, |c| {
                c.enabled = true;
                c.shadow_filter = mode;
                c.contact_shadows = true;
            });
            app.update();
            let w = app.world();
            assert_eq!(w.get::<ShadowFilteringMethod>(cam), Some(&expected));
            assert!(w.get::<DepthPrepass>(cam).is_some());
        }

        // No q3map_sun -> contact shadows drop DepthPrepass, while ShadowFilteringMethod remains.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = false;
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
        assert_eq!(
            app.world().get::<ShadowFilteringMethod>(cam),
            Some(&ShadowFilteringMethod::Temporal)
        );

        // r_shadowQuality 0 -> both ShadowFilteringMethod and contact-shadow DepthPrepass bypass.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        app.update();
        assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Restore shadows, set Inherit -> restores Bevy default (component removed); Classic bypasses.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = None;
        set_config(&mut app, |c| {
            c.shadow_filter = VisualLabShadowFilter::Inherit
        });
        app.update();
        assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        set_config(&mut app, |c| {
            c.shadow_filter = VisualLabShadowFilter::Gaussian;
            c.contact_shadows = true;
        });
        app.update();
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        let w = app.world();
        assert!(w.get::<ShadowFilteringMethod>(cam).is_none());
        assert!(w.get::<DepthPrepass>(cam).is_none());
    }

    #[test]
    fn sky_ibl_detaches_generator_after_bake_and_updates_intensity_in_place() {
        let mut app = camera_app(VisualPreset::EtGold);
        app.init_resource::<Assets<Image>>();
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        let cube1 = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::default());
        let cube2 = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::default());
        let diffuse = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::default());
        let specular = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::default());

        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .ibl_cubemap = Some(cube1.clone());
        set_config(&mut app, |c| {
            c.enabled = true;
            c.ibl = true;
            c.ibl_intensity = 1.0;
        });

        // Frame 0: attaches `GeneratedEnvironmentMapLight` for the new cubemap.
        app.update();
        assert!(
            app.world()
                .get::<GeneratedEnvironmentMapLight>(cam)
                .is_some()
        );

        // Simulate Bevy's `generate_environment_map_light` inserting `EnvironmentMapLight`.
        app.world_mut().entity_mut(cam).insert(EnvironmentMapLight {
            diffuse_map: diffuse.clone(),
            specular_map: specular.clone(),
            intensity: 650.0,
            rotation: Quat::IDENTITY,
            affects_lightmapped_mesh_diffuse: false,
        });

        // After `IBL_BAKE_READY_RENDER_FRAMES` ticks with `EnvironmentMapLight` present,
        // `GeneratedEnvironmentMapLight` is removed while `EnvironmentMapLight` stays attached.
        for _ in 0..IBL_BAKE_READY_RENDER_FRAMES {
            app.update();
        }
        assert!(
            app.world()
                .get::<GeneratedEnvironmentMapLight>(cam)
                .is_none(),
            "static sky IBL generator must be removed after baking"
        );
        assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());

        // Adjusting `r_expIblIntensity` updates `EnvironmentMapLight::intensity` in place
        // without re-attaching `GeneratedEnvironmentMapLight`.
        set_config(&mut app, |c| c.ibl_intensity = 0.5);
        app.update();
        assert!(
            app.world()
                .get::<GeneratedEnvironmentMapLight>(cam)
                .is_none()
        );
        let env = app.world().get::<EnvironmentMapLight>(cam).unwrap();
        assert!((env.intensity - 325.0).abs() < 1e-4);

        // Switching to a new map cubemap re-attaches `GeneratedEnvironmentMapLight`, keeps
        // `EnvironmentMapLight`, and removes the generator again once filtered.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .ibl_cubemap = Some(cube2.clone());
        app.update();
        assert_eq!(
            app.world()
                .get::<GeneratedEnvironmentMapLight>(cam)
                .map(|g| g.environment_map.id()),
            Some(cube2.id())
        );
        assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());
        for _ in 0..IBL_BAKE_READY_RENDER_FRAMES {
            app.update();
        }
        assert!(
            app.world()
                .get::<GeneratedEnvironmentMapLight>(cam)
                .is_none()
        );
        assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());
    }

    #[test]
    fn taa_history_preserved_on_unrelated_updates_and_local_volumetric_holds_transient_gaps() {
        use std::time::Duration;

        let mut app = camera_app(VisualPreset::EtGold);
        app.init_resource::<Time>();
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        set_config(&mut app, |c| {
            c.enabled = true;
            c.aa_mode = VisualLabAaMode::Taa;
            c.volumetric_local_lights = true;
        });
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .volumetric_local_lights_active = 1;
        app.update();

        // Simulate Bevy clearing `TemporalAntiAliasing::reset` after the initial frame.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .expect("TAA attached")
            .reset = false;
        let vol_ent = app
            .world()
            .resource::<VisualLabRuntimeAssets>()
            .volumetric_volume
            .expect("FogVolume spawned");
        assert!(app.world().get::<VolumetricFog>(cam).is_some());

        // Unrelated Visual Lab update (CAS sharpen) must not overwrite TAA with `reset: true`.
        set_config(&mut app, |c| c.sharpen = 0.35);
        app.update();
        assert!(
            !app.world()
                .get::<TemporalAntiAliasing>(cam)
                .expect("TAA still attached")
                .reset,
            "unrelated camera update reset TAA history"
        );

        // Transient 1 -> 0 combat-light gap within `LOCAL_VOLUMETRIC_HOLD_SECS` keeps both
        // `VolumetricFog` and the same `VisualLabFogVolume` entity alive without thrashing.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .volumetric_local_lights_active = 0;
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.5));
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_some());
        assert_eq!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .volumetric_volume,
            Some(vol_ent)
        );
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

        // Once the hold expires with no active local lights, VolumetricFog & FogVolume tear down
        // cleanly without resetting TAA.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(LOCAL_VOLUMETRIC_HOLD_SECS + 0.5));
        app.update();
        assert!(app.world().get::<VolumetricFog>(cam).is_none());
        assert!(fog_volumes(&mut app).is_empty());
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    }

    #[test]
    fn motion_vectors_cvar_attaches_and_detaches_cleanly_across_classic_and_disabled() {
        let mut app = camera_app(VisualPreset::EtGold);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
        assert!(app.world().get::<MotionBlur>(cam).is_none());

        // `r_expMotionVectors 1` alone attaches `MotionVectorPrepass` without TAA or MotionBlur.
        set_config(&mut app, |c| {
            c.enabled = true;
            c.motion_vectors = true;
        });
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
        assert!(app.world().get::<TemporalAntiAliasing>(cam).is_none());
        assert!(app.world().get::<MotionBlur>(cam).is_none());

        // Enabling then disabling TAA keeps `MotionVectorPrepass` while `r_expMotionVectors 1`.
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).is_some());
        set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).is_none());
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());

        // `r_expMotionVectors 0` detaches `MotionVectorPrepass` cleanly.
        set_config(&mut app, |c| c.motion_vectors = false);
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());

        // `r_expEnabled 0` detaches `MotionVectorPrepass` and `MotionBlur`.
        set_config(&mut app, |c| {
            c.motion_vectors = true;
            c.motion_blur = 0.5;
        });
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
        assert!(app.world().get::<MotionBlur>(cam).is_some());
        set_config(&mut app, |c| c.enabled = false);
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
        assert!(app.world().get::<MotionBlur>(cam).is_none());

        // `VisualPreset::Classic` detaches `MotionVectorPrepass` and `MotionBlur`.
        set_config(&mut app, |c| c.enabled = true);
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
        assert!(app.world().get::<MotionBlur>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
        assert!(app.world().get::<MotionBlur>(cam).is_none());
    }

    #[test]
    fn camera_hard_cuts_reset_taa_and_suppress_cut_frame_blur() {
        let mut app = camera_app(VisualPreset::EtGold);
        app.init_resource::<LiveFrame>()
            .init_resource::<ClientGameSession>()
            .init_resource::<ZoomOverlayState>()
            .init_resource::<Time>()
            .add_systems(PostUpdate, sync_camera_motion_history_system);

        let initial_gt = GlobalTransform::from_translation(Vec3::ZERO);
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                initial_gt,
                PreviousViewData {
                    view_from_world: Mat4::from_translation(Vec3::new(999.0, 0.0, 0.0)),
                    clip_from_world: Mat4::IDENTITY,
                    unjittered_clip_from_world: Mat4::IDENTITY,
                    clip_from_view: Mat4::IDENTITY,
                    world_from_clip: Mat4::IDENTITY,
                    view_from_clip: Mat4::IDENTITY,
                },
            ))
            .id();
        set_config(&mut app, |c| {
            c.enabled = true;
            c.motion_vectors = true;
            c.aa_mode = VisualLabAaMode::Taa;
            c.motion_blur = 0.6;
        });
        app.update();

        // Clear initial TAA reset and verify steady frame keeps TAA history + normal blur.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

        // 1. Single-frame camera jump > 128 Quake units resets TAA, snaps PreviousViewData, and
        // suppresses MotionBlur for the cut frame.
        let jumped_gt = GlobalTransform::from_translation(Vec3::new(
            TELEPORT_RESET_DISTANCE_UNITS + 32.0,
            0.0,
            0.0,
        ));
        *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = jumped_gt;
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );
        let snapped_view = app
            .world()
            .get::<PreviousViewData>(cam)
            .unwrap()
            .view_from_world;
        assert_eq!(snapped_view, Mat4::from(jumped_gt.affine().inverse()));

        // Next steady frame restores normal blur and preserves TAA history.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

        // 2. Map change resets TAA and suppresses blur for the cut frame.
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".into());
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );

        // 3. Live `EF_TELEPORT_BIT` flip & spectator follow-target switch trigger hard cuts.
        let clipmap = etgold_physics::ClipMap::empty();
        let mut ps = etgold_net::PlayerState {
            client_num: 1,
            command_time: 100,
            ..Default::default()
        };
        app.world_mut().resource_mut::<LiveFrame>().active = true;
        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .cgame
            .prediction
            .predict_player_state(&ps, 100, &clipmap, &[]);
        app.update();
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

        // Flip `EF_TELEPORT_BIT`: resets TAA and zeroes cut-frame motion blur.
        ps.e_flags ^= etgold_cgame::EF_TELEPORT_BIT;
        ps.command_time = 150;
        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .cgame
            .prediction
            .predict_player_state(&ps, 150, &clipmap, &[]);
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );

        // Switch spectator follow target (`client_num`): resets TAA and zeroes cut-frame blur.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        ps.client_num = 2;
        ps.command_time = 200;
        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .cgame
            .prediction
            .predict_player_state(&ps, 200, &clipmap, &[]);
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );

        // 4. Non-finite camera GlobalTransform triggers hard cut without panicking.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() =
            GlobalTransform::from_translation(Vec3::NAN);
        app.update();
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );
    }

    #[test]
    fn scoped_view_and_extreme_flicks_protect_motion_blur_readability() {
        use std::f32::consts::FRAC_PI_2;
        use std::time::Duration;

        // Pure helper checks: steady pan keeps full shutter, extreme flick clamps aggressively.
        let base = effective_motion_blur_shutter(1.0, false, false, 0.01, 1.0 / 60.0);
        assert!((base - 0.5).abs() < 1e-6);
        let flick = effective_motion_blur_shutter(1.0, false, false, FRAC_PI_2, 1.0 / 60.0);
        assert!(
            flick > 0.0 && flick < 0.05,
            "flick shutter not clamped: {flick}"
        );
        assert_eq!(
            effective_motion_blur_shutter(1.0, true, false, 0.0, 1.0 / 60.0),
            0.0
        );
        assert_eq!(
            effective_motion_blur_shutter(1.0, false, true, 0.0, 1.0 / 60.0),
            0.0
        );

        let mut app = camera_app(VisualPreset::EtGold);
        app.init_resource::<ZoomOverlayState>()
            .init_resource::<Time>()
            .add_systems(PostUpdate, sync_camera_motion_history_system);
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::IDENTITY,
                Projection::Perspective(PerspectiveProjection {
                    fov: 70.0_f32.to_radians(),
                    aspect_ratio: 16.0 / 9.0,
                    ..default()
                }),
            ))
            .id();
        set_config(&mut app, |c| {
            c.enabled = true;
            c.aa_mode = VisualLabAaMode::Taa;
            c.motion_blur = 0.8;
        });
        app.update();
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);

        // Sniper scope suppresses MotionBlur to 0.0 and triggers TAA cut reset on entry.
        app.world_mut().resource_mut::<ZoomOverlayState>().scoped = true;
        app.update();
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );
        assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

        // Holding scope keeps MotionBlur suppressed without re-resetting TAA.
        app.world_mut()
            .get_mut::<TemporalAntiAliasing>(cam)
            .unwrap()
            .reset = false;
        app.update();
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );
        assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

        // Binoculars also suppress MotionBlur cleanly.
        {
            let mut z = app.world_mut().resource_mut::<ZoomOverlayState>();
            z.scoped = false;
            z.binoculars = true;
        }
        app.update();
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );

        // Unscoping restores hipfire blur on the steady frame after the zoom-out cut.
        app.world_mut()
            .resource_mut::<ZoomOverlayState>()
            .binoculars = false;
        app.update();
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );
        app.update();
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);

        // Narrow perspective FOV (< 44.5 deg horizontal) also suppresses MotionBlur even without
        // `ZoomOverlayState` flags.
        *app.world_mut().get_mut::<Projection>(cam).unwrap() =
            Projection::Perspective(PerspectiveProjection {
                fov: 20.0_f32.to_radians(),
                aspect_ratio: 16.0 / 9.0,
                ..default()
            });
        app.update();
        assert_eq!(
            app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
            0.0
        );

        // Restore wide FOV, settle, then simulate a 90-deg flick in 16 ms -> shutter clamped.
        *app.world_mut().get_mut::<Projection>(cam).unwrap() =
            Projection::Perspective(PerspectiveProjection {
                fov: 70.0_f32.to_radians(),
                aspect_ratio: 16.0 / 9.0,
                ..default()
            });
        app.update();
        app.update();
        assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(1.0 / 60.0));
        *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() =
            GlobalTransform::from_rotation(Quat::from_rotation_y(FRAC_PI_2));
        app.update();
        let clamped = app.world().get::<MotionBlur>(cam).unwrap().shutter_angle;
        assert!(
            clamped > 0.0 && clamped < 0.05,
            "expected clamped flick shutter, got {clamped}"
        );
    }
}
