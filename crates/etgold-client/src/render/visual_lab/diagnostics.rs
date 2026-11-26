//! Visual Lab live custom-map diagnostics (`#187`) shown on the Visual Lab Options screen.

use bevy::prelude::*;

use super::{VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalState;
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
}

/// Updates smoothed FPS / frame-time and live bypass notes for the Visual Lab Options screen (`#187`).
#[allow(clippy::too_many_arguments)]
pub fn update_visual_lab_diagnostics_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    weather: Option<Res<WeatherConfig>>,
    portal_state: Res<SkyPortalState>,
    runtime: Res<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
) {
    let dt = time.delta_secs();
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

    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let w_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.weather_kind = w_kind;
    diag.sky_ceiling_valid = runtime.ceiling_valid;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.sidecar_hits = runtime.sidecar_hits;

    diag.weather_note = if !eff.weather_surfaces {
        String::new()
    } else if w_kind == WeatherKind::None {
        "Idle: current map has no Rain/Snow weather".to_owned()
    } else if !runtime.ceiling_valid {
        "Auto-bypassed: SkyCeilingMap unavailable".to_owned()
    } else {
        format!("Active ({w_kind:?} surface modulation)")
    };

    diag.sky_atmosphere_note = if !eff.sky_atmosphere {
        String::new()
    } else if diag.has_sky_portal {
        "Auto-bypassed: 3D sky portal active".to_owned()
    } else if !diag.has_sun {
        "Horizon blend only (no q3map_sun halo)".to_owned()
    } else {
        "Active (horizon + sun halo)".to_owned()
    };
}
