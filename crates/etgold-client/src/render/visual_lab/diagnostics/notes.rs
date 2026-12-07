//! Per-feature bypass / compatibility notes shown for every enabled Visual Lab feature.

use super::{IblProbeMode, VrrBypassReason, VrrTelemetry};
use crate::render::presets::VisualPreset;
use crate::render::visual_lab::{
    EffectiveVisualLab, MAX_ADAPTIVE_PATCH_VERTICES, MAX_DYNAMIC_SHADOW_LIGHTS, VisualLabAaMode,
    VisualLabConfig, VisualLabMoodPreset, VisualLabShadowFilter, VisualLabTonemap,
    is_graduated_visual_lab_cvar,
};
use crate::vfx::WeatherKind;
use crate::vfx::ambient::AmbientBiome;
use crate::vfx::particles::MAX_EXP_COMBAT_DEBRIS;

/// Status of one Visual Lab feature on the current map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureStatus {
    /// Enabled and running on this map.
    Active,
    /// Enabled but automatically bypassed (master switch, Classic, opt-out or missing map data).
    Bypassed,
    /// Enabled and eligible, but nothing on this map currently triggers it.
    Idle,
    /// Enabled, but only takes effect after the map is reloaded.
    PendingReload,
}

impl FeatureStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Bypassed => "Bypassed",
            Self::Idle => "Idle",
            Self::PendingReload => "Reload map",
        }
    }
}

/// Bypass / compatibility note for one enabled Visual Lab feature.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualLabFeatureNote {
    /// Short feature name.
    pub label: &'static str,
    /// Controlling cvar.
    pub cvar: &'static str,
    pub status: FeatureStatus,
    /// Why the feature is (not) active and what the custom-map fallback is.
    pub note: String,
}

/// Effective values of reload-only features at the time the current map was loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReloadOnlySnapshot {
    pub multi_scale_normals: bool,
    pub patch_subdivisions: u8,
    pub pbr_sidecars: bool,
    pub water_tessellation: u8,
}

impl ReloadOnlySnapshot {
    #[must_use]
    pub const fn from_effective(eff: &EffectiveVisualLab) -> Self {
        Self {
            multi_scale_normals: eff.multi_scale_normals,
            patch_subdivisions: eff.patch_subdivisions,
            pbr_sidecars: eff.pbr_sidecars,
            water_tessellation: eff.water_tessellation,
        }
    }
}

/// Map traits and live counts the per-feature notes depend on.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FeatureNoteInputs {
    pub preset: VisualPreset,
    pub map_loaded: bool,
    pub map_opted_out: bool,
    pub has_sky_shader: bool,
    pub has_farbox: bool,
    pub has_sky_portal: bool,
    pub has_sun: bool,
    pub has_fog: bool,
    pub has_water_fog: bool,
    pub has_lightgrid: bool,
    pub weather_kind: WeatherKind,
    pub sky_ceiling_valid: bool,
    pub patch_count: usize,
    pub patch_subdivisions_used: usize,
    pub ibl_mode: IblProbeMode,
    pub volumetric_active: bool,
    pub directional_shadows: bool,
    pub shadow_quality_zero: bool,
    pub water_quality_zero: bool,
    pub msaa_on: bool,
    pub underwater: bool,
    pub fire_lights: usize,
    pub point_lights: usize,
    pub shadow_casters: usize,
    pub foliage_meshes: usize,
    pub sidecar_hits: usize,
    pub water_batches: usize,
    pub water_subdivided_vertices: usize,
    pub alpha_shadow_batches: usize,
    pub alpha_shadow_active: usize,
    pub volumetric_local_lights_active: usize,
    pub tinted_glass_surfaces: usize,
    pub tinted_glass_cookies: usize,
    pub rt_supported: bool,
    pub vrr_status: VrrTelemetry,
    pub loaded_with: Option<ReloadOnlySnapshot>,
    /// Effective night lighting strength on this map ([`NightLighting::effective_amount`]).
    ///
    /// [`NightLighting::effective_amount`]: crate::render::night::NightLighting::effective_amount
    pub night_amount: f32,
    /// Active ambient micro-atmosphere biome on this map.
    pub ambient_biome: AmbientBiome,
    /// Active nearby fire/torch ambient ember emitters.
    pub ambient_embers: usize,
    /// Active visible screen-space thermal shimmer plumes.
    pub thermal_plumes: usize,
    /// Whether subtle distant desert horizon shimmer is active.
    pub thermal_desert_horizon: bool,
}

/// Builds the per-feature bypass / compatibility notes for every enabled Visual Lab feature.
#[must_use]
pub fn compute_feature_notes(
    cfg: &VisualLabConfig,
    eff: &EffectiveVisualLab,
    inp: &FeatureNoteInputs,
) -> Vec<VisualLabFeatureNote> {
    use FeatureStatus::{Active, Bypassed, Idle, PendingReload};

    // Preset and per-map opt-out bypass every feature (both graduated and experimental).
    // `r_expEnabled == 0` only bypasses opt-in experimental features; graduated ET Gold features
    // run whenever their own cvar is enabled under `VisualPreset::EtGold`.
    let preset_or_map_bypass = if inp.preset == VisualPreset::Classic {
        Some("Classic preset keeps stock parity")
    } else if inp.map_opted_out {
        Some("map listed in r_expDisabledMaps")
    } else {
        None
    };
    let mut out = Vec::new();
    let mut push = |enabled: bool,
                    label: &'static str,
                    cvar: &'static str,
                    compute: &dyn Fn() -> (FeatureStatus, String)| {
        if !enabled {
            return;
        }
        let bypass = preset_or_map_bypass.or_else(|| {
            (!cfg.enabled && !is_graduated_visual_lab_cvar(cvar))
                .then_some("master switch r_expEnabled is 0")
        });
        let (status, note) = if let Some(reason) = bypass {
            (Bypassed, format!("Bypassed: {reason}"))
        } else if !inp.map_loaded {
            (Idle, "Waiting for a map".to_owned())
        } else {
            compute()
        };
        out.push(VisualLabFeatureNote {
            label,
            cvar,
            status,
            note,
        });
    };
    let reload = |now: bool, loaded: Option<bool>| loaded.is_some_and(|l| l != now);
    let loaded = inp.loaded_with;

    push(cfg.ibl, "Sky IBL", "r_expIbl", &|| match inp.ibl_mode {
        IblProbeMode::FarboxCubemap => (
            Active,
            format!(
                "Farbox cubemap from skyParms (intensity {:.2})",
                eff.ibl_intensity
            ),
        ),
        IblProbeMode::FallbackHemisphere if !inp.has_sky_shader => (
            Active,
            "Fallback: no sky shader -> fog/lightgrid hemisphere probe".to_owned(),
        ),
        IblProbeMode::FallbackHemisphere => (
            Active,
            "Fallback: no skyParms farbox -> fog/lightgrid hemisphere probe".to_owned(),
        ),
        IblProbeMode::Off => (Idle, "Probe not generated yet".to_owned()),
    });
    push(
        cfg.dir_lightgrid,
        "Directional Lightgrid",
        "r_expDirLightgrid",
        &|| {
            if inp.has_lightgrid {
                (Active, "Directional lightgrid shading on models".to_owned())
            } else {
                (
                    Bypassed,
                    "Fallback: empty lightgrid -> flat ambient tint".to_owned(),
                )
            }
        },
    );
    push(
        cfg.volumetric_fog,
        "Volumetric Sun Shafts",
        "r_expVolumetricFog",
        &|| {
            if !inp.has_sun {
                (Bypassed, "Auto-bypassed: map has no q3map_sun".to_owned())
            } else if !inp.directional_shadows {
                (
                    Bypassed,
                    "Auto-bypassed: dynamic sun shadows are Off".to_owned(),
                )
            } else if inp.volumetric_active {
                let fog = if inp.has_fog {
                    " (adds only what the map fog lacks)"
                } else {
                    ""
                };
                (Active, format!("Sun shafts{fog}"))
            } else {
                (Idle, "Waiting for the map sun light".to_owned())
            }
        },
    );
    push(
        cfg.light_flicker,
        "Flame Flicker",
        "r_expLightFlicker",
        &|| {
            if inp.fire_lights == 0 {
                (Idle, "Idle: map has no fire/torch lights".to_owned())
            } else {
                (
                    Active,
                    format!("Flickering {} fire/torch light(s)", inp.fire_lights),
                )
            }
        },
    );
    push(
        cfg.dynamic_shadows,
        "Budgeted Local Shadows",
        "r_expDynamicShadows",
        &|| {
            if inp.point_lights == 0 {
                (Idle, "Idle: map has no point lights".to_owned())
            } else {
                (
                    Active,
                    format!(
                        "{} of {} point light(s) cast shadows (cap {MAX_DYNAMIC_SHADOW_LIGHTS})",
                        inp.shadow_casters, inp.point_lights
                    ),
                )
            }
        },
    );
    push(
        cfg.micro_detail,
        "Micro-Detail",
        "r_expMicroDetail",
        &|| {
            (
                Active,
                format!(
                    "Strength {:.2}; skips decals, signs, water, glass & >=1024px textures",
                    eff.micro_detail_strength
                ),
            )
        },
    );
    push(
        cfg.multi_scale_normals,
        "Multi-Scale Normals",
        "r_expMultiScaleNormals",
        &|| {
            if reload(
                eff.multi_scale_normals,
                loaded.map(|l| l.multi_scale_normals),
            ) {
                (
                    PendingReload,
                    "Generated at map load: reload the map to apply".to_owned(),
                )
            } else {
                (
                    Active,
                    "Generated at map load (inputs capped at 512px)".to_owned(),
                )
            }
        },
    );
    push(cfg.pom, "Parallax Occlusion", "r_expPom", &|| {
        (
            Active,
            "Live; height maps generated lazily; opaque static walls only, grazing/distance fade"
                .to_owned(),
        )
    });
    push(
        cfg.weather_surfaces,
        "Weather Wetness / Frost",
        "r_expWeatherSurfaces",
        &|| {
            if inp.weather_kind == WeatherKind::None {
                (Idle, "Idle: map has no Rain/Snow weather".to_owned())
            } else if !inp.sky_ceiling_valid {
                (
                    Bypassed,
                    "Auto-bypassed: SkyCeilingMap unavailable".to_owned(),
                )
            } else {
                (Active, format!("{:?} surface modulation", inp.weather_kind))
            }
        },
    );
    push(cfg.foliage, "Foliage Sway", "r_expFoliage", &|| {
        if inp.foliage_meshes == 0 {
            (
                Idle,
                "Idle: no non-solid foliage/banner surfaces on this map".to_owned(),
            )
        } else {
            let sun = if inp.has_sun {
                ""
            } else {
                "; backlight uses default sun (no q3map_sun)"
            };
            (
                Active,
                format!("Swaying {} foliage mesh(es){sun}", inp.foliage_meshes),
            )
        }
    });
    push(
        cfg.water_depth,
        "Depth-Aware Water",
        "r_expWaterDepth",
        &|| {
            if inp.has_water_fog {
                (Active, "Absorption tint from map waterfogvars".to_owned())
            } else {
                (
                    Active,
                    "Default absorption tint (no waterfogvars)".to_owned(),
                )
            }
        },
    );
    push(
        cfg.underwater_fx,
        "Underwater FX",
        "r_expUnderwaterFx",
        &|| {
            if inp.underwater {
                (
                    Active,
                    "Camera submerged: lens ripple + bubbles (caustics disabled)".to_owned(),
                )
            } else {
                (Idle, "Idle: camera is not underwater".to_owned())
            }
        },
    );
    push(cfg.ssr, "Screen-Space Reflections", "r_expSsr", &|| {
        let msaa = if inp.msaa_on {
            "; MSAA switched to post-process AA"
        } else {
            ""
        };
        (
            Active,
            format!("Smooth water/ice/metal/wet only (roughness cutoff){msaa}"),
        )
    });
    push(
        cfg.aa_mode != VisualLabAaMode::Inherit,
        "Experimental AA",
        "r_expAaMode",
        &|| {
            let msaa = if inp.msaa_on {
                " (MSAA forced Off)"
            } else {
                ""
            };
            (Active, format!("{}{msaa}", eff.aa_mode.label()))
        },
    );
    push(
        cfg.sharpen > 0.001,
        "CAS Sharpening",
        "r_expSharpen",
        &|| (Active, format!("Strength {:.2}", eff.sharpen)),
    );
    push(
        cfg.patch_subdivisions > 0,
        "Patch Tessellation",
        "r_expPatchSubdivisions",
        &|| {
            if reload(
                eff.patch_subdivisions > 0,
                loaded.map(|l| l.patch_subdivisions > 0),
            ) || loaded.is_some_and(|l| l.patch_subdivisions != eff.patch_subdivisions)
            {
                (
                    PendingReload,
                    "Tessellated at map load: reload the map to apply".to_owned(),
                )
            } else if inp.patch_count == 0 {
                (Idle, "Idle: map has no curved patches".to_owned())
            } else {
                (
                    Active,
                    format!(
                        "{} patches at subdiv {} (capped at {MAX_ADAPTIVE_PATCH_VERTICES} verts)",
                        inp.patch_count, inp.patch_subdivisions_used
                    ),
                )
            }
        },
    );
    push(
        cfg.soft_particles,
        "Soft Particles",
        "r_expSoftParticles",
        &|| {
            (
                Active,
                "Depth-blended smoke/fire/explosions; Covert Ops smoke keeps >=60% opacity"
                    .to_owned(),
            )
        },
    );
    push(
        cfg.combat_debris,
        "Brass & Impact Debris",
        "r_expCombatDebris",
        &|| {
            (
                Active,
                format!("Spawns on combat events (pool cap {MAX_EXP_COMBAT_DEBRIS})"),
            )
        },
    );
    push(
        cfg.sky_atmosphere,
        "Sky Atmosphere",
        "r_expSkyAtmosphere",
        &|| {
            if !inp.has_sky_shader {
                (
                    Bypassed,
                    "Auto-bypassed: map has no sky surfaces".to_owned(),
                )
            } else if inp.has_sky_portal {
                (Bypassed, "Auto-bypassed: 3D sky portal active".to_owned())
            } else if !inp.has_sun {
                (Active, "Horizon blend only (no q3map_sun halo)".to_owned())
            } else {
                (Active, "Horizon blend + sun halo".to_owned())
            }
        },
    );
    push(
        cfg.pbr_sidecars,
        "PBR Sidecars",
        "r_expPbrSidecars",
        &|| {
            if reload(eff.pbr_sidecars, loaded.map(|l| l.pbr_sidecars)) {
                (
                    PendingReload,
                    "Resolved at map load: reload the map to apply".to_owned(),
                )
            } else if inp.sidecar_hits == 0 {
                (
                    Idle,
                    "Idle: no matching *_n/*_r/*_m/*_h sidecars installed".to_owned(),
                )
            } else {
                (
                    Active,
                    format!("{} cosmetic sidecar map(s) loaded", inp.sidecar_hits),
                )
            }
        },
    );
    push(
        cfg.particle_lighting,
        "Lit Smoke & Particles",
        "r_expParticleLighting",
        &|| {
            let lg = if inp.has_lightgrid {
                "BSP lightgrid"
            } else {
                "neutral fallback (no lightgrid)"
            };
            let sun = if inp.has_sun { " + sun" } else { "" };
            (
                Active,
                format!("{lg}{sun} + combat lights; Covert Ops smoke keeps >=60% opacity"),
            )
        },
    );
    push(
        cfg.water_tessellation > 0,
        "Water Tessellation",
        "r_expWaterTessellation",
        &|| {
            if inp.water_quality_zero {
                (
                    Bypassed,
                    "Auto-bypassed: r_waterQuality is 0 (Classic water)".to_owned(),
                )
            } else if reload(
                eff.water_tessellation > 0,
                loaded.map(|l| l.water_tessellation > 0),
            ) || loaded.is_some_and(|l| l.water_tessellation != eff.water_tessellation)
            {
                (
                    PendingReload,
                    "Subdivided at map load: reload the map to apply".to_owned(),
                )
            } else if inp.water_batches == 0 {
                (
                    Idle,
                    "Idle: map has no horizontal water surfaces".to_owned(),
                )
            } else {
                (
                    Active,
                    format!(
                        "{} water batch(es), +{} visual-only verts (ClipMap unchanged)",
                        inp.water_batches, inp.water_subdivided_vertices
                    ),
                )
            }
        },
    );
    push(cfg.water_waves, "Water Waves", "r_expWaterWaves", &|| {
        if inp.water_quality_zero {
            (
                Bypassed,
                "Auto-bypassed: r_waterQuality is 0 (Classic water)".to_owned(),
            )
        } else if inp.water_batches == 0 {
            (
                Idle,
                "Idle: map has no horizontal water surfaces".to_owned(),
            )
        } else {
            let subdiv_hint = if eff.water_tessellation == 0 {
                " (enable r_expWaterTessellation for geometric vertex waves)"
            } else {
                ""
            };
            (
                Active,
                format!(
                    "Multi-octave waves on {} water batch(es){subdiv_hint}",
                    inp.water_batches
                ),
            )
        }
    });
    push(
        cfg.alpha_shadows,
        "Alpha-Cutout Sun Shadows",
        "r_expAlphaShadows",
        &|| {
            if !inp.has_sun {
                (Bypassed, "Auto-bypassed: map has no q3map_sun".to_owned())
            } else if !inp.directional_shadows || inp.shadow_quality_zero {
                (
                    Bypassed,
                    "Auto-bypassed: dynamic sun shadows are Off".to_owned(),
                )
            } else if inp.alpha_shadow_batches == 0 {
                (
                    Idle,
                    "Idle: map has no eligible alpha-masked world batches".to_owned(),
                )
            } else {
                (
                    Active,
                    format!(
                        "{} of {} alpha-masked batch(es) casting sun shadows",
                        inp.alpha_shadow_active, inp.alpha_shadow_batches
                    ),
                )
            }
        },
    );
    push(
        cfg.volumetric_local_lights,
        "Local Volumetric Lights",
        "r_expVolumetricLocalLights",
        &|| {
            if inp.point_lights == 0 && inp.volumetric_local_lights_active == 0 {
                (
                    Idle,
                    "Idle: no eligible fire/torch/combat point lights on this map".to_owned(),
                )
            } else {
                (
                    Active,
                    format!(
                        "{} PVS-budgeted local light(s) scattering in fog volume",
                        inp.volumetric_local_lights_active
                    ),
                )
            }
        },
    );
    push(
        cfg.mip_bias.abs() > 0.001,
        "Texture Mip Bias",
        "r_expMipBias",
        &|| {
            let taa = if eff.aa_mode == VisualLabAaMode::Taa {
                " (composed with TAA)"
            } else {
                ""
            };
            (Active, format!("Camera LOD bias {:+.2}{taa}", eff.mip_bias))
        },
    );
    push(
        cfg.motion_blur > 0.001,
        "Motion Blur",
        "r_expMotionBlur",
        &|| {
            (
                Active,
                format!(
                    "Scale {:.2} (shutter {:.2}; HUD & viewmodel clear)",
                    eff.motion_blur,
                    eff.motion_blur * 0.5
                ),
            )
        },
    );
    push(
        cfg.shadow_filter != VisualLabShadowFilter::Inherit,
        "Shadow Filtering",
        "r_expShadowFilter",
        &|| {
            if !inp.directional_shadows || inp.shadow_quality_zero {
                (Bypassed, "Auto-bypassed: shadows are Off".to_owned())
            } else {
                (Active, eff.shadow_filter.label().to_owned())
            }
        },
    );
    push(
        cfg.contact_shadows,
        "Screen-Space Contact Shadows",
        "r_expContactShadows",
        &|| {
            if !inp.has_sun {
                (Bypassed, "Auto-bypassed: map has no q3map_sun".to_owned())
            } else if !inp.directional_shadows || inp.shadow_quality_zero {
                (
                    Bypassed,
                    "Auto-bypassed: dynamic sun shadows are Off".to_owned(),
                )
            } else {
                (
                    Active,
                    "Short depth-prepass sun contact raymarch (<=10 steps, distance-faded)"
                        .to_owned(),
                )
            }
        },
    );
    push(
        cfg.tinted_glass_shadows,
        "Tinted Glass Projections",
        "r_expTintedGlassShadows",
        &|| {
            if !inp.has_sun {
                (Bypassed, "Auto-bypassed: map has no q3map_sun".to_owned())
            } else if !inp.directional_shadows || inp.shadow_quality_zero {
                (
                    Bypassed,
                    "Auto-bypassed: dynamic sun shadows are Off".to_owned(),
                )
            } else if inp.tinted_glass_surfaces == 0 {
                (
                    Idle,
                    "Idle: map has no sunlit colored/stained-glass surfaces".to_owned(),
                )
            } else {
                (
                    Active,
                    format!(
                        "{} stained-glass projection(s) from {} tinted surface(s)",
                        inp.tinted_glass_cookies, inp.tinted_glass_surfaces
                    ),
                )
            }
        },
    );
    push(
        cfg.mood_preset != VisualLabMoodPreset::Map,
        "Atmosphere / Mood Override",
        "r_expMoodPreset",
        &|| {
            (
                Active,
                format!(
                    "{} (composed with r_gamma / r_intensity; lightmap direction preserved)",
                    eff.mood_preset.label()
                ),
            )
        },
    );
    push(
        cfg.ray_tracing,
        "Hardware Ray Tracing (Spike)",
        "r_expRayTracing",
        &|| {
            if !inp.rt_supported {
                (
                    Bypassed,
                    "Auto-bypassed: GPU/backend lacks hardware ray-query capability (see docs/adr-ray-tracing-solari.md)".to_owned(),
                )
            } else {
                (
                    Bypassed,
                    "Auto-bypassed: Bevy 0.20 Solari incompatible with Q3EnhancedMaterial / lightmaps (see docs/adr-ray-tracing-solari.md)".to_owned(),
                )
            }
        },
    );
    push(cfg.vrr, "VRR Smart Frame Pacing", "r_expVrr", &|| {
        let v = inp.vrr_status;
        if v.active {
            (
                Active,
                format!(
                    "{} Hz display -> {} FPS low-latency cap ({:?}, max latency 1)",
                    v.refresh_hz, v.target_fps, v.present_mode
                ),
            )
        } else {
            match v.bypass_reason {
                VrrBypassReason::ExplicitMaxFps => (
                    Active,
                    format!(
                        "Present mode {:?} (explicit r_maxfps overrides auto VRR cap)",
                        v.present_mode
                    ),
                ),
                VrrBypassReason::LowRefreshRate => (
                    Bypassed,
                    format!("Bypassed: active display is {} Hz (<= 60 Hz)", v.refresh_hz),
                ),
                VrrBypassReason::NoMonitorMetadata | VrrBypassReason::Disabled => (
                    Bypassed,
                    "Bypassed: active monitor refresh metadata unavailable".to_owned(),
                ),
            }
        }
    });
    push(
        cfg.motion_vectors,
        "Per-Object Motion Vectors",
        "r_expMotionVectors",
        &|| {
            let blur = if eff.motion_blur > 0.001 {
                format!(" + motion blur {:.2}", eff.motion_blur)
            } else {
                String::new()
            };
            (
                Active,
                format!("MotionVectorPrepass active with teleport/cut history resets{blur}"),
            )
        },
    );
    push(
        cfg.smooth_animations,
        "Smooth Sub-Frame Animations",
        "r_expSmoothAnimations",
        &|| {
            (
                Active,
                "Continuous sub-frame viewmodel, near-field character, shader & VFX timing"
                    .to_owned(),
            )
        },
    );
    push(cfg.crt, "CRT Monitor", "r_expCrt", &|| {
        (
            Active,
            format!(
                "Curvature {:.0}%, scanlines {:.0}% (phosphor beam, aperture grille & rounded glass)",
                eff.crt_curvature * 100.0,
                eff.crt_scanlines * 100.0
            ),
        )
    });
    push(
        cfg.lightmap_ao > 0.001,
        "Lightmapped SSAO + Cavity AO",
        "r_expLightmapAo",
        &|| {
            (
                Active,
                format!("Strength {:.2} (48u SSAO + ORM cavity AO)", eff.lightmap_ao),
            )
        },
    );
    push(
        cfg.hybrid_sun > 0.001,
        "Hybrid CSM Sun + Baked GI",
        "r_expHybridSun",
        &|| {
            if !inp.has_sun {
                (Bypassed, "Auto-bypassed: map has no q3map_sun".to_owned())
            } else if !inp.directional_shadows || inp.shadow_quality_zero {
                (
                    Bypassed,
                    "Auto-bypassed: dynamic sun shadows are Off".to_owned(),
                )
            } else {
                (
                    Active,
                    format!(
                        "Strength {:.2} (shelter-masked outdoor CSM sun + cool sky GI)",
                        eff.hybrid_sun
                    ),
                )
            }
        },
    );
    push(
        cfg.material_realism,
        "Material Realism",
        "r_expMaterialRealism",
        &|| {
            (
                Active,
                "Snow crust/glints, concrete weathering, extended POM/micro-detail & foliage rim"
                    .to_owned(),
            )
        },
    );
    push(
        cfg.aerial_perspective > 0.001,
        "Aerial Perspective Haze",
        "r_expAerialPerspective",
        &|| {
            (
                Active,
                format!(
                    "Strength {:.2} (distance/height scattering, fog-backed off)",
                    eff.aerial_perspective
                ),
            )
        },
    );
    push(
        cfg.interior_lights,
        "Warm Interior Point Lights",
        "r_expInteriorLights",
        &|| {
            (
                Active,
                "Static BSP point lights illuminate nearby walls & doorways".to_owned(),
            )
        },
    );
    push(cfg.deluxemaps, "BSP Deluxemaps", "r_expDeluxemaps", &|| {
        (
            Active,
            "Load-time raytraced directional lightmaps (map reload)".to_owned(),
        )
    });
    push(
        cfg.tonemap != VisualLabTonemap::Inherit,
        "Tonemapping Override",
        "r_expTonemap",
        &|| (Active, format!("Operator: {}", eff.tonemap.cvar_value())),
    );
    push(
        (cfg.contrast - 1.0).abs() > 0.001,
        "Filmic Contrast",
        "r_expContrast",
        &|| (Active, format!("Factor {:.2}", 1.0 + eff.contrast_delta)),
    );
    push(
        (cfg.saturation - 1.0).abs() > 0.001,
        "Post Saturation",
        "r_expSaturation",
        &|| (Active, format!("Factor {:.2}", 1.0 + eff.saturation_delta)),
    );
    push(
        cfg.night_lighting > 0.001,
        "Night Lighting",
        "r_expNightLighting",
        &|| {
            if inp.night_amount > 0.0 {
                (
                    Active,
                    format!(
                        "Night strength {:.2} (lamp glow, night vision)",
                        inp.night_amount
                    ),
                )
            } else {
                (
                    Idle,
                    "Not a night map (or HDR off): daylight lighting".to_owned(),
                )
            }
        },
    );
    push(
        cfg.lamp_shadows,
        "Night Lamp Shadows",
        "r_expLampShadows",
        &|| {
            if inp.night_amount > 0.0 {
                (Active, "Nearest street lamps cast model shadows".to_owned())
            } else {
                (Idle, "Only runs on night maps".to_owned())
            }
        },
    );
    push(
        cfg.water_splashes,
        "Realistic Water Splashes",
        "r_expWaterSplashes",
        &|| {
            if inp.water_batches > 0 || inp.has_water_fog {
                (
                    Active,
                    "Shader ripples, lacy foam, 3D liquid crowns & droplet sprites".to_owned(),
                )
            } else {
                (Idle, "No water surfaces detected on this map".to_owned())
            }
        },
    );
    push(
        cfg.ambient_particles,
        "Ambient Biome Particles",
        "r_expAmbientParticles",
        &|| {
            if inp.underwater {
                (Idle, "Paused while submerged underwater".to_owned())
            } else if inp.ambient_biome != AmbientBiome::None {
                let embers = if inp.ambient_embers > 0 {
                    format!(" + {} fire ember source(s)", inp.ambient_embers)
                } else {
                    String::new()
                };
                (Active, format!("{}{embers}", inp.ambient_biome.label()))
            } else {
                (Idle, "Waiting for map traits / SkyCeilingMap".to_owned())
            }
        },
    );
    push(
        cfg.thermal_shimmer,
        "Thermal Shimmer",
        "r_expThermalShimmer",
        &|| {
            if inp.underwater {
                (Idle, "Paused while submerged underwater".to_owned())
            } else if inp.thermal_plumes > 0 || inp.thermal_desert_horizon {
                let mut parts = Vec::new();
                if inp.thermal_plumes > 0 {
                    parts.push(format!("{} visible heat plume(s)", inp.thermal_plumes));
                }
                if inp.thermal_desert_horizon {
                    parts.push("desert horizon mirage".to_owned());
                }
                (Active, parts.join(" + "))
            } else {
                (
                    Idle,
                    "Idle (zero GPU cost until fire, blast, or desert vista in view)".to_owned(),
                )
            }
        },
    );
    out
}
