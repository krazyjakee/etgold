//! Visual Lab live custom-map diagnostics (`#187`) shown on the Visual Lab Options screen:
//! detected map traits, a measured before/after frame-time delta ([`FrameTimeDelta`]) and
//! per-feature bypass / compatibility notes ([`VisualLabFeatureNote`]) for every `r_exp*` feature.

use bevy::ecs::change_detection::Tick;
use bevy::prelude::*;

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, MAX_ADAPTIVE_PATCH_VERTICES,
    MAX_DYNAMIC_SHADOW_LIGHTS, VisualLabAaMode, VisualLabConfig, VisualLabFoliageSway,
    VisualLabMoodPreset, VisualLabRuntimeAssets, VisualLabShadowFilter,
    is_graduated_visual_lab_cvar,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::MapPointLight;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalState;
use crate::vfx::particles::MAX_EXP_COMBAT_DEBRIS;
use crate::vfx::{WeatherConfig, WeatherKind};

/// Which IBL probe source was generated for the currently loaded map (`#188`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IblProbeMode {
    #[default]
    Off,
    FarboxCubemap,
    FallbackHemisphere,
}

impl IblProbeMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::FarboxCubemap => "Farbox Cubemap",
            Self::FallbackHemisphere => "Fallback Hemisphere Probe",
        }
    }
}

/// Frames skipped after Visual Lab state / map / preset changes before frame times are sampled
/// again, so pipeline compilation and asset upload hitches don't pollute the delta (`#187`).
pub const FRAME_DELTA_SETTLE_FRAMES: u32 = 30;
/// Minimum samples per side before [`FrameTimeDelta`] reports a value.
pub const FRAME_DELTA_MIN_SAMPLES: u32 = 30;
/// Exponential moving-average weight of a new frame-time sample.
const FRAME_DELTA_EMA_ALPHA: f32 = 0.05;

/// Measured before/after frame-time delta (`#187`): `baseline` is sampled while Visual Lab is
/// effectively off (master switch off, Classic preset or per-map opt-out), `current` while it is
/// active. Both reset on map / preset changes so the comparison always refers to the same map
/// and preset; spikes after toggles are skipped for [`FRAME_DELTA_SETTLE_FRAMES`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameTimeDelta {
    /// Smoothed frame time (ms) with Visual Lab effectively off.
    pub baseline_ms: f32,
    /// Smoothed frame time (ms) with Visual Lab active.
    pub current_ms: f32,
    /// Samples accumulated into [`Self::baseline_ms`].
    pub baseline_samples: u32,
    /// Samples accumulated into [`Self::current_ms`].
    pub current_samples: u32,
    /// Frames still skipped before sampling resumes.
    pub settle_frames: u32,
}

impl FrameTimeDelta {
    /// Clears both sides (new map or preset).
    pub fn reset(&mut self) {
        *self = Self {
            settle_frames: FRAME_DELTA_SETTLE_FRAMES,
            ..Self::default()
        };
    }

    /// Skips the next [`FRAME_DELTA_SETTLE_FRAMES`] samples and restarts the side that is about
    /// to be measured (its settings changed), keeping the other side's measurement.
    pub fn restart_side(&mut self, active: bool) {
        self.settle_frames = FRAME_DELTA_SETTLE_FRAMES;
        if active {
            self.current_ms = 0.0;
            self.current_samples = 0;
        } else {
            self.baseline_ms = 0.0;
            self.baseline_samples = 0;
        }
    }

    /// Accumulates one frame time (`dt_ms`) into the side selected by `active`. Non-finite,
    /// non-positive and `>= 1 s` frames are ignored; single-frame spikes are clamped to 4x the
    /// running average.
    pub fn sample(&mut self, dt_ms: f32, active: bool) {
        if !dt_ms.is_finite() || dt_ms <= 0.0 || dt_ms >= 1000.0 {
            return;
        }
        if self.settle_frames > 0 {
            self.settle_frames -= 1;
            return;
        }
        let (avg, n) = if active {
            (&mut self.current_ms, &mut self.current_samples)
        } else {
            (&mut self.baseline_ms, &mut self.baseline_samples)
        };
        if *n == 0 {
            *avg = dt_ms;
        } else {
            let clamped = dt_ms.min(*avg * 4.0);
            // Warm-up uses a cumulative mean so the first samples converge quickly.
            let alpha = (1.0 / (*n as f32 + 1.0)).max(FRAME_DELTA_EMA_ALPHA);
            *avg += (clamped - *avg) * alpha;
        }
        *n = n.saturating_add(1);
    }

    /// Whether the baseline side has enough samples.
    #[must_use]
    pub const fn has_baseline(&self) -> bool {
        self.baseline_samples >= FRAME_DELTA_MIN_SAMPLES
    }

    /// Whether the active side has enough samples.
    #[must_use]
    pub const fn has_current(&self) -> bool {
        self.current_samples >= FRAME_DELTA_MIN_SAMPLES
    }

    /// `current - baseline` in ms once both sides are measured.
    #[must_use]
    pub fn delta_ms(&self) -> Option<f32> {
        (self.has_baseline() && self.has_current()).then_some(self.current_ms - self.baseline_ms)
    }

    /// Relative delta in percent of the baseline once both sides are measured.
    #[must_use]
    pub fn delta_percent(&self) -> Option<f32> {
        let d = self.delta_ms()?;
        (self.baseline_ms > 1e-3).then(|| d / self.baseline_ms * 100.0)
    }

    /// Human-readable readout for the Options screen.
    #[must_use]
    pub fn summary(&self, active: bool) -> String {
        let fmt_side = |ms: f32, ok: bool| {
            if ok {
                format!("{ms:.2} ms")
            } else {
                "measuring...".to_owned()
            }
        };
        match (self.delta_ms(), self.delta_percent()) {
            (Some(d), pct) => format!(
                "Off {:.2} ms -> On {:.2} ms = {d:+.2} ms ({})",
                self.baseline_ms,
                self.current_ms,
                pct.map_or_else(|| "n/a".to_owned(), |p| format!("{p:+.0}%")),
            ),
            (None, _) if active && !self.has_baseline() => format!(
                "On {}  |  baseline pending: turn the master switch off for ~1 s to sample",
                fmt_side(self.current_ms, self.has_current()),
            ),
            (None, _) if !active && !self.has_current() => format!(
                "Off {}  |  turn the master switch on to measure the Visual Lab cost",
                fmt_side(self.baseline_ms, self.has_baseline()),
            ),
            (None, _) => format!(
                "Off {}  |  On {}",
                fmt_side(self.baseline_ms, self.has_baseline()),
                fmt_side(self.current_ms, self.has_current()),
            ),
        }
    }
}

/// Status of one Visual Lab feature on the current map (`#187`).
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

/// Bypass / compatibility note for one enabled Visual Lab feature (`#187`).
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

/// Live VRR smart frame pacing telemetry (`#374`) reported by `input::pacing` and surfaced in
/// the Visual Lab diagnostics panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VrrBypassReason {
    /// VRR smart cap is disabled or not evaluated yet.
    #[default]
    Disabled,
    /// Monitor refresh rate metadata is unavailable (headless / Xwayland / virtual display).
    NoMonitorMetadata,
    /// Active monitor refreshes at `<= 60 Hz`, so no VRR headroom cap is imposed.
    LowRefreshRate,
    /// Explicit `r_maxfps > 0` user cap takes precedence over the automatic `refresh_hz - 3` cap.
    ExplicitMaxFps,
}

/// Compact `Copy` snapshot of live VRR pacing state (`#374`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VrrTelemetry {
    /// Whether the automatic VRR low-latency cap is currently active.
    pub active: bool,
    /// Detected refresh rate of the window's active monitor in Hz (`0` when unknown).
    pub refresh_hz: u32,
    /// Effective VRR render FPS ceiling (`0` when bypassed / uncapped).
    pub target_fps: u32,
    /// Active swapchain present mode applied to the primary window.
    pub present_mode: bevy::window::PresentMode,
    /// Bypass reason when [`Self::active`] is `false`.
    pub bypass_reason: VrrBypassReason,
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
    // run whenever their own cvar is enabled under `VisualPreset::EtGold` (#13).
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
    push(
        cfg.deluxemaps,
        "BSP Deluxemaps",
        "r_expDeluxemaps",
        &|| {
            (
                Active,
                "Load-time raytraced directional lightmaps (map reload)".to_owned(),
            )
        },
    );
    push(
        cfg.tonemap != super::VisualLabTonemap::Inherit,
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
    out
}

/// Live custom-map capability & auto-bypass diagnostics displayed in the Visual Lab UI (`#187`).
#[derive(Resource, Debug, Clone, Default)]
pub struct VisualLabDiagnostics {
    pub map_name: String,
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
    pub volumetric_note: String,
    pub ssr_note: String,
    pub weather_note: String,
    pub sky_atmosphere_note: String,
    pub sidecar_dir: String,
    pub sidecar_hits: usize,
    pub smoothed_fps: f32,
    pub frame_time_ms: f32,
    /// Whether Visual Lab is effectively active this frame (after all bypass rules).
    pub effective_active: bool,
    /// Measured frame-time delta between Visual Lab off and on on the current map.
    pub frame_delta: FrameTimeDelta,
    /// Per-feature bypass / compatibility notes for every enabled feature.
    pub feature_notes: Vec<VisualLabFeatureNote>,
}

impl VisualLabDiagnostics {
    /// Note for the feature controlled by `cvar`, if it is enabled.
    #[must_use]
    pub fn feature_note(&self, cvar: &str) -> Option<&VisualLabFeatureNote> {
        self.feature_notes
            .iter()
            .find(|n| n.cvar.eq_ignore_ascii_case(cvar))
    }
}

/// Minimum interval (seconds) between periodic entity-count / feature-note refreshes while
/// Visual Lab is active and no config/map/runtime resources changed (`#337`). Any state change
/// still refreshes notes immediately on the same frame.
const DIAGNOSTICS_NOTES_INTERVAL: f32 = 0.25;

/// Change-tracking state of [`update_visual_lab_diagnostics_system`].
pub struct DiagnosticsTracker {
    last_map: Option<usize>,
    last_preset: Option<VisualPreset>,
    last_eff: Option<EffectiveVisualLab>,
    loaded_with: Option<ReloadOnlySnapshot>,
    last_inputs: Option<(FeatureNoteInputs, Tick)>,
    last_notes_time: f32,
}

impl Default for DiagnosticsTracker {
    fn default() -> Self {
        Self {
            last_map: None,
            last_preset: None,
            last_eff: None,
            loaded_with: None,
            last_inputs: None,
            last_notes_time: f32::NEG_INFINITY,
        }
    }
}

/// Lightweight per-frame FPS / frame-time EMA smoothing and before/after [`FrameTimeDelta`]
/// tracking, separated from [`FeatureNoteInputs`] rebuilds (`#337`).
fn update_diagnostics_frame_timing(
    dt: f32,
    map_ptr: Option<usize>,
    preset: VisualPreset,
    eff: EffectiveVisualLab,
    diag: &mut VisualLabDiagnostics,
    tracker: &mut DiagnosticsTracker,
) {
    if dt > 1e-5 && dt < 1.0 {
        let inst_ms = dt * 1000.0;
        let inst_fps = 1.0 / dt;
        if diag.frame_time_ms <= 0.0 {
            diag.frame_time_ms = inst_ms;
            diag.smoothed_fps = inst_fps;
        } else {
            diag.frame_time_ms = diag.frame_time_ms * 0.92 + inst_ms * 0.08;
            diag.smoothed_fps = diag.smoothed_fps * 0.92 + inst_fps * 0.08;
        }
    }

    if diag.effective_active != eff.active {
        diag.effective_active = eff.active;
    }

    // Frame-time delta: reset per map / preset, restart the measured side on any change.
    if tracker.last_map != map_ptr || tracker.last_preset != Some(preset) {
        if tracker.last_map != map_ptr {
            tracker.loaded_with = map_ptr.map(|_| ReloadOnlySnapshot::from_effective(&eff));
        }
        tracker.last_map = map_ptr;
        tracker.last_preset = Some(preset);
        tracker.last_eff = Some(eff);
        diag.frame_delta.reset();
    } else if tracker.last_eff != Some(eff) {
        tracker.last_eff = Some(eff);
        diag.frame_delta.restart_side(eff.active);
    }
    if map_ptr.is_some() {
        diag.frame_delta.sample(dt * 1000.0, eff.active);
    }
}

/// Updates smoothed FPS / frame-time, the measured Visual Lab frame-time delta, and live
/// per-feature bypass notes for the Visual Lab Options screen (`#187`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_visual_lab_diagnostics_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    weather: Option<Res<WeatherConfig>>,
    portal_state: Res<SkyPortalState>,
    runtime: Res<VisualLabRuntimeAssets>,
    fog_state: Option<Res<GlobalFogState>>,
    ui_overlays: Option<Res<crate::ui::UiOverlays>>,
    point_lights: Query<(&MapPointLight, &PointLight)>,
    foliage: Query<(), With<VisualLabFoliageSway>>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut tracker: Local<DiagnosticsTracker>,
) {
    // Only refresh diagnostics & heap-allocated feature notes while the Options menu is open
    // (or in headless tests where `UiOverlays` is absent).
    if ui_overlays.as_deref().is_some_and(|ov| !ov.show_settings) {
        return;
    }
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let map_ptr = loaded_map
        .bsp
        .as_ref()
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let state_changed = tracker.last_inputs.is_none()
        || tracker.last_map != map_ptr
        || tracker.last_preset != Some(settings.preset)
        || tracker.last_eff != Some(eff)
        || config.is_changed()
        || settings.is_changed()
        || loaded_map.is_changed()
        || runtime.is_changed()
        || weather.as_ref().is_some_and(|w| w.is_changed())
        || portal_state.is_changed()
        || fog_state.as_ref().is_some_and(|f| f.is_changed())
        || cached_eff.as_ref().is_some_and(|c| c.is_changed());

    if !eff.active && !state_changed {
        // Visual Lab is off and no diagnostic inputs changed: avoid mutating
        // `ResMut<VisualLabDiagnostics>` or scanning `MapPointLight`/`foliage` every frame.
        return;
    }

    let dt = time.delta_secs();
    let needs_timing_update = (dt > 1e-5 && dt < 1.0)
        || diag.effective_active != eff.active
        || tracker.last_map != map_ptr
        || tracker.last_preset != Some(settings.preset)
        || tracker.last_eff != Some(eff)
        || (map_ptr.is_some() && dt > 0.0 && dt < 1.0);
    if needs_timing_update {
        update_diagnostics_frame_timing(dt, map_ptr, settings.preset, eff, &mut diag, &mut tracker);
    }

    let now = time.elapsed_secs();
    let notes_due =
        state_changed || (now - tracker.last_notes_time).abs() >= DIAGNOSTICS_NOTES_INTERVAL;
    if !notes_due {
        return;
    }
    tracker.last_notes_time = now;

    let w_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    let has_sky_portal = portal_state.effective().is_some();
    if diag.weather_kind != w_kind {
        diag.weather_kind = w_kind;
    }
    if diag.sky_ceiling_valid != runtime.ceiling_valid {
        diag.sky_ceiling_valid = runtime.ceiling_valid;
    }
    if diag.has_sky_portal != has_sky_portal {
        diag.has_sky_portal = has_sky_portal;
    }
    if diag.sidecar_hits != runtime.sidecar_hits {
        diag.sidecar_hits = runtime.sidecar_hits;
    }

    let profile = settings.profile();
    let mut fire_lights = 0;
    let mut shadow_casters = 0;
    let mut n_point = 0;
    for (map_light, light) in &point_lights {
        n_point += 1;
        fire_lights += usize::from(map_light.is_fire);
        shadow_casters += usize::from(light.shadow_maps_enabled);
    }
    let inputs = FeatureNoteInputs {
        preset: settings.preset,
        map_loaded: map_ptr.is_some(),
        map_opted_out: config.is_map_disabled(loaded_map.map_name.as_deref()),
        has_sky_shader: diag.has_sky_shader,
        has_farbox: diag.has_farbox,
        has_sky_portal,
        has_sun: diag.has_sun,
        has_fog: diag.has_fog,
        has_water_fog: diag.has_water_fog,
        has_lightgrid: diag.has_lightgrid,
        weather_kind: w_kind,
        sky_ceiling_valid: runtime.ceiling_valid,
        patch_count: diag.patch_count,
        patch_subdivisions_used: diag.patch_subdivisions_used,
        ibl_mode: if eff.ibl {
            runtime.ibl_mode
        } else {
            IblProbeMode::Off
        },
        volumetric_active: diag.volumetric_active,
        directional_shadows: profile.directional_shadows,
        shadow_quality_zero: settings.overrides.shadow_quality == Some(0),
        water_quality_zero: settings.water_quality() <= 0.05,
        msaa_on: profile.msaa != Msaa::Off,
        underwater: fog_state.as_ref().is_some_and(|f| f.underwater),
        fire_lights,
        point_lights: n_point,
        shadow_casters,
        foliage_meshes: foliage.iter().count(),
        sidecar_hits: runtime.sidecar_hits,
        water_batches: runtime.water_batches,
        water_subdivided_vertices: runtime.water_subdivided_vertices,
        alpha_shadow_batches: runtime.alpha_shadow_batches,
        alpha_shadow_active: runtime.alpha_shadow_active,
        volumetric_local_lights_active: runtime.volumetric_local_lights_active,
        tinted_glass_surfaces: runtime.tinted_glass_surfaces,
        tinted_glass_cookies: runtime.tinted_glass_cookies,
        rt_supported: runtime.rt_supported,
        vrr_status: runtime.vrr_status,
        loaded_with: tracker.loaded_with,
    };
    let key = (inputs, config.last_changed());
    if tracker.last_inputs != Some(key) {
        tracker.last_inputs = Some(key);
        diag.feature_notes = compute_feature_notes(&config, &eff, &inputs);
        diag.weather_note = diag
            .feature_note("r_expWeatherSurfaces")
            .filter(|_| eff.weather_surfaces)
            .map(|n| n.note.clone())
            .unwrap_or_default();
        diag.sky_atmosphere_note = diag
            .feature_note("r_expSkyAtmosphere")
            .filter(|_| eff.sky_atmosphere)
            .map(|n| n.note.clone())
            .unwrap_or_default();
    }
}
