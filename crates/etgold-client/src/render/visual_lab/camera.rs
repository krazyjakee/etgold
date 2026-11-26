//! Visual Lab camera orchestration (`#188`, `#190`, `#196`–`#198`): IBL, volumetric fog, SSR,
//! SMAA / TAA, CAS and depth prepass components, plus the volumetric `FogVolume`.

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::{Smaa, SmaaPreset};
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass, MotionVectorPrepass};
use bevy::light::{FogVolume, GeneratedEnvironmentMapLight, VolumetricFog, VolumetricLight};
use bevy::pbr::ScreenSpaceReflections;
use bevy::prelude::*;
use bevy::render::camera::{MipBias, TemporalJitter};

use super::{
    EffectiveVisualLab, IblProbeMode, VisualLabAaMode, VisualLabConfig, VisualLabDiagnostics,
    VisualLabRuntimeAssets,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

/// Marker for the Visual Lab volumetric fog volume entity (`#190`).
#[derive(Component, Debug, Clone, Copy)]
pub struct VisualLabFogVolume;

/// Applies Visual Lab camera components (`GeneratedEnvironmentMapLight`, `VolumetricFog`,
/// `ScreenSpaceReflections`, `Smaa`, `TemporalAntiAliasing`, `ContrastAdaptiveSharpening`,
/// `DepthPrepass`) and directional `VolumetricLight` + `FogVolume` live without restart.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn apply_visual_lab_camera_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    fog_state: Res<GlobalFogState>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    cameras: Query<
        (Entity, Ref<Camera3d>),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    sun_lights: Query<(Entity, &DirectionalLight), With<MapSunLight>>,
    mut last_applied: Local<
        Option<(
            EffectiveVisualLab,
            VisualPreset,
            bool,
            Option<AssetId<Image>>,
        )>,
    >,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let profile = settings.profile();
    let ibl_id = runtime.ibl_cubemap.as_ref().map(Handle::id);
    let state_key = (eff, settings.preset, runtime.has_sun, ibl_id);
    let has_new_camera = cameras.iter().any(|(_, cam)| cam.is_added());
    let needs_apply = *last_applied != Some(state_key)
        || has_new_camera
        || settings.is_changed()
        || fog_state.is_changed();
    if !needs_apply {
        return;
    }
    *last_applied = Some(state_key);

    // Check volumetric eligibility: requires directional CSM shadows + map sun (#190).
    let volumetric_eligible = eff.volumetric_fog && profile.directional_shadows && runtime.has_sun;
    diag.volumetric_active = volumetric_eligible;
    diag.volumetric_note = if !eff.volumetric_fog {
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

    // Synchronize VolumetricLight on MapSunLight & world-sized FogVolume (#190).
    for (sun_entity, _) in &sun_lights {
        let mut ec = commands.entity(sun_entity);
        if volumetric_eligible {
            ec.insert(VolumetricLight);
        } else {
            ec.remove::<VolumetricLight>();
        }
    }
    if volumetric_eligible {
        // Clamp scattering density against dense map fog so foggy custom maps never wash out.
        let fog_attenuation = match fog_state.effective().map(|f| f.mode) {
            Some(crate::render::fog::FogMode::Linear { end, .. }) if end < 2000.0 => 0.45,
            Some(crate::render::fog::FogMode::Exponential { density }) if density > 0.001 => 0.45,
            _ => 1.0,
        };
        let density = (0.0025 * eff.volumetric_intensity * fog_attenuation).clamp(0.0002, 0.01);
        let fog_color = Color::LinearRgba(LinearRgba::rgb(
            runtime.sun_color_linear.x,
            runtime.sun_color_linear.y,
            runtime.sun_color_linear.z,
        ));
        let volume = FogVolume {
            fog_color,
            density_factor: density,
            ..default()
        };
        let tf = Transform::from_translation(runtime.world_center_bevy)
            .with_scale(runtime.world_extents_bevy);
        if let Some(existing) = runtime.volumetric_volume {
            commands.entity(existing).insert((volume, tf));
        } else {
            let ent = commands
                .spawn((
                    Name::new("VisualLabFogVolume"),
                    MapEntity,
                    VisualLabFogVolume,
                    volume,
                    tf,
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
    let needs_hdr = volumetric_eligible || eff.ssr;
    let taa = eff.aa_mode == VisualLabAaMode::Taa;

    // Apply per-camera Visual Lab components cleanly.
    for (cam_entity, _) in &cameras {
        let mut ec = commands.entity(cam_entity);

        if needs_hdr {
            ec.insert(Hdr);
        } else if !profile.hdr_enabled {
            ec.remove::<Hdr>();
        }

        // #188 Sky-derived IBL
        if eff.ibl
            && let Some(cubemap) = runtime.ibl_cubemap.clone()
        {
            // Calibrated for Quake-unit exposure (~300–1200 cd/m^2).
            let intensity = (eff.ibl_intensity * 650.0).clamp(0.0, 2000.0);
            ec.insert(GeneratedEnvironmentMapLight {
                environment_map: cubemap,
                intensity,
                rotation: Quat::IDENTITY,
                affects_lightmapped_mesh_diffuse: false,
            });
        } else {
            ec.remove::<GeneratedEnvironmentMapLight>();
        }

        // #190 VolumetricFog on camera
        if volumetric_eligible {
            ec.insert(VolumetricFog {
                ambient_color: Color::LinearRgba(LinearRgba::rgb(
                    runtime.sky_reflect_tint.x,
                    runtime.sky_reflect_tint.y,
                    runtime.sky_reflect_tint.z,
                )),
                ambient_intensity: 0.02 * eff.volumetric_intensity,
                jitter: if eff.aa_mode == VisualLabAaMode::Taa {
                    0.5
                } else {
                    0.0
                },
                step_count: 32,
            });
        } else {
            ec.remove::<VolumetricFog>();
        }

        // #197 ScreenSpaceReflections (strict roughness threshold so matte custom floors stay matte)
        if eff.ssr {
            ec.insert(ScreenSpaceReflections {
                min_perceptual_roughness: 0.02..0.06,
                max_perceptual_roughness: 0.28..0.44,
                thickness: 10.0,
                linear_steps: 24,
                linear_march_exponent: 1.5,
                edge_fadeout: 0.04..0.12,
                bisection_steps: 4,
                use_secant: true,
            });
        } else {
            // `ScreenSpaceReflections` requires (auto-inserts) `DeferredPrepass`: drop it with SSR
            // so the depth-prepass cleanup below never leaves a deferred-without-depth camera.
            ec.remove::<(ScreenSpaceReflections, DeferredPrepass)>();
        }

        // #196 / #200 DepthPrepass for depth-aware water / soft depth particles, and kept for
        // SSR / TAA (which require it) and the preset's SSAO.
        if eff.water_depth || eff.soft_particles || eff.ssr || taa {
            ec.insert(DepthPrepass);
        } else if profile.ssao_quality.is_none() {
            ec.remove::<DepthPrepass>();
        }

        // #198 SMAA / TAA override & MSAA coordination
        if force_msaa_off {
            ec.insert(Msaa::Off);
        } else {
            ec.insert(profile.msaa);
        }
        match eff.aa_mode {
            VisualLabAaMode::Smaa => {
                ec.insert(Smaa {
                    preset: SmaaPreset::High,
                });
                ec.remove::<Fxaa>();
                remove_taa_components(&mut ec);
            }
            VisualLabAaMode::Taa => {
                ec.insert(TemporalAntiAliasing::default());
                ec.remove::<Fxaa>();
                ec.remove::<Smaa>();
            }
            VisualLabAaMode::Inherit => {
                ec.remove::<Smaa>();
                remove_taa_components(&mut ec);
                if profile.fxaa_enabled || (eff.ssr && profile.msaa != Msaa::Off) {
                    ec.insert(Fxaa::default());
                } else {
                    ec.remove::<Fxaa>();
                }
            }
        }

        // #198 Contrast Adaptive Sharpening (CAS)
        if eff.sharpen > 0.001 {
            ec.insert(ContrastAdaptiveSharpening {
                enabled: true,
                sharpening_strength: eff.sharpen.clamp(0.0, 1.0),
                denoise: false,
            });
        } else {
            ec.remove::<ContrastAdaptiveSharpening>();
        }
    }
}

/// Removes `TemporalAntiAliasing` together with the components it requires (auto-inserts):
/// `TemporalJitter`, `MipBias` and `MotionVectorPrepass` (its `DepthPrepass` is handled by the
/// caller), so switching TAA off leaves no jittered projection, mip bias or motion-vector pass.
fn remove_taa_components(ec: &mut EntityCommands<'_>) {
    ec.remove::<(
        TemporalAntiAliasing,
        TemporalJitter,
        MipBias,
        MotionVectorPrepass,
    )>();
}
