//! Visual Lab camera orchestration (`#188`, `#190`, `#196`–`#198`): IBL, volumetric fog, SSR,
//! SMAA / TAA, CAS and depth prepass components, plus the volumetric `FogVolume`.

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::{Smaa, SmaaPreset};
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass, MotionVectorPrepass};
use bevy::light::{
    EnvironmentMapLight, FogVolume, GeneratedEnvironmentMapLight, VolumetricFog, VolumetricLight,
};
use bevy::pbr::ScreenSpaceReflections;
use bevy::prelude::*;
use bevy::render::camera::{MipBias, TemporalJitter};

use super::{
    EffectiveVisualLab, IblProbeMode, VisualLabAaMode, VisualLabConfig, VisualLabDiagnostics,
    VisualLabRuntimeAssets,
};
use crate::render::bsp_loader::{LoadedMapAssets, MapLoadState};
use crate::render::fog::{FogSpec, GlobalFogState};
use crate::render::lighting::{MapEntity, MapSunLight};
use crate::render::pipeline_warmup::WarmupPlaceholderIbl;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

/// Marker for the Visual Lab volumetric fog volume entity (`#190`).
#[derive(Component, Debug, Clone, Copy)]
pub struct VisualLabFogVolume;

/// Target extinction (per Quake unit) of the volumetric sun-shaft medium at
/// `r_expVolumetricIntensity 1` (`#190`): a thin, purely scattering haze (~6% attenuation over
/// a 1000-unit sight line). The visible effect is the sun light it scatters in (Bevy scales that
/// by the sun's ~30 klx illuminance, so even this thin medium yields clear shafts toward the
/// sun), not the extinction: a denser medium only darkens the frame and the sky.
pub const VOLUMETRIC_TARGET_DENSITY: f32 = 0.000_06;

/// Henyey-Greenstein asymmetry of the haze: strongly forward scattering, so the in-scattered
/// sun light concentrates in shafts toward the sun instead of a uniform wash over the frame.
pub const VOLUMETRIC_SCATTERING_ASYMMETRY: f32 = 0.7;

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

/// Applies Visual Lab camera components (`GeneratedEnvironmentMapLight`, `VolumetricFog`,
/// `ScreenSpaceReflections`, `Smaa`, `TemporalAntiAliasing`, `ContrastAdaptiveSharpening`,
/// `DepthPrepass`) and directional `VolumetricLight` + `FogVolume` live without restart.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn apply_visual_lab_camera_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    map_load: Option<Res<MapLoadState>>,
    fog_state: Res<GlobalFogState>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut cameras: Query<
        (
            Entity,
            Ref<Camera3d>,
            Has<WarmupPlaceholderIbl>,
            Option<&mut EnvironmentMapLight>,
        ),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    sun_lights: Query<(Entity, &DirectionalLight), With<MapSunLight>>,
    fog_volumes: Query<(), With<VisualLabFogVolume>>,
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
    let has_new_camera = cameras.iter().any(|(_, cam, _, _)| cam.is_added());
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
            ec.try_insert(VolumetricLight);
        } else {
            ec.try_remove::<VolumetricLight>();
        }
    }
    // The volume rides on the (first) game camera so it always surrounds the view.
    let fog_anchor = cameras.iter().next().map(|(e, _, _, _)| e);
    if volumetric_eligible && let Some(anchor) = fog_anchor {
        let density = volumetric_density(eff.volumetric_intensity, fog_state.effective());
        // Pure scattering (air): out-scattering only, white albedo (the sun's own colour tints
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
            commands
                .entity(existing)
                .try_insert((volume, tf, ChildOf(anchor)));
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
    let needs_hdr = volumetric_eligible || eff.ssr;
    let taa = eff.aa_mode == VisualLabAaMode::Taa;

    // Apply per-camera Visual Lab components cleanly.
    let map_loading = map_load.as_deref().is_some_and(MapLoadState::is_loading);
    for (cam_entity, _, has_placeholder_ibl, mut env_map_light) in &mut cameras {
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
            // Keep pre-allocated 32x32 `EnvironmentMapLight` targets in place so Bevy never drops
            // `ENVIRONMENT_MAP` for a frame while waiting for fresh GPU cubemap images; just update
            // intensity so `extract_generated_environment_map_entities` filters directly into them.
            if has_placeholder_ibl {
                ec.remove::<WarmupPlaceholderIbl>();
            }
            if let Some(env) = env_map_light.as_deref_mut() {
                env.intensity = intensity;
                env.rotation = Quat::IDENTITY;
                env.affects_lightmapped_mesh_diffuse = false;
            }
            ec.insert(GeneratedEnvironmentMapLight {
                environment_map: cubemap,
                intensity,
                rotation: Quat::IDENTITY,
                affects_lightmapped_mesh_diffuse: false,
            });
        } else if eff.ibl && has_placeholder_ibl && map_loading {
            // Keep the zero-intensity pre-allocated `EnvironmentMapLight` while the background map
            // load is still running so prewarmed pipelines keep `ENVIRONMENT_MAP` enabled.
            ec.remove::<GeneratedEnvironmentMapLight>();
        } else {
            ec.remove::<(
                GeneratedEnvironmentMapLight,
                EnvironmentMapLight,
                WarmupPlaceholderIbl,
            )>();
        }

        // #190 VolumetricFog on camera
        if volumetric_eligible {
            ec.insert(VolumetricFog {
                // Bevy's ambient term ignores the density (`exp(-length * extinction)` of the
                // unscaled coefficients): with a scattering coefficient of 1 it is always ~0.
                ambient_color: Color::BLACK,
                ambient_intensity: 0.0,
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
        let mut app = camera_app(VisualPreset::Enhanced);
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
            let mut app = camera_app(VisualPreset::Enhanced);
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
        let mut app = camera_app(VisualPreset::Enhanced);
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
}
