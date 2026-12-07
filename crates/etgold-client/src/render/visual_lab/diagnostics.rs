//! Visual Lab live custom-map diagnostics shown on the Visual Lab Options screen: detected map
//! traits, a measured before/after frame-time delta ([`FrameTimeDelta`]) and per-feature bypass /
//! compatibility notes ([`notes`]) for every `r_exp*` feature.

use bevy::ecs::change_detection::Tick;
use bevy::prelude::*;

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig, VisualLabFoliageSway,
    VisualLabRuntimeAssets,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::MapPointLight;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalState;
use crate::vfx::{WeatherConfig, WeatherKind};

mod notes;

pub use notes::{
    FeatureNoteInputs, FeatureStatus, ReloadOnlySnapshot, VisualLabFeatureNote,
    compute_feature_notes,
};

/// Which IBL probe source was generated for the currently loaded map.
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
/// again, so pipeline compilation and asset upload hitches don't pollute the delta.
pub const FRAME_DELTA_SETTLE_FRAMES: u32 = 30;
/// Minimum samples per side before [`FrameTimeDelta`] reports a value.
pub const FRAME_DELTA_MIN_SAMPLES: u32 = 30;
/// Exponential moving-average weight of a new frame-time sample.
const FRAME_DELTA_EMA_ALPHA: f32 = 0.05;

/// Measured before/after frame-time delta: `baseline` is sampled while Visual Lab is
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

/// Live VRR smart frame pacing telemetry reported by `input::pacing` and surfaced in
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

/// Compact `Copy` snapshot of live VRR pacing state.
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

/// Live custom-map capability & auto-bypass diagnostics displayed in the Visual Lab UI.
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
    pub patch_count: usize,
    pub patch_subdivisions_used: usize,
    pub ibl_mode: IblProbeMode,
    pub volumetric_active: bool,
    pub volumetric_note: String,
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
/// Visual Lab is active and no config/map/runtime resources changed. Any state change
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
/// tracking, separated from [`FeatureNoteInputs`] rebuilds.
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

/// Optional live effect telemetry resources read by [`update_visual_lab_diagnostics_system`].
#[derive(bevy::ecs::system::SystemParam)]
pub struct DiagnosticsEffectStates<'w> {
    night: Option<Res<'w, crate::render::night::NightLighting>>,
    ambient: Option<Res<'w, crate::vfx::ambient::AmbientParticlesState>>,
    thermal: Option<Res<'w, super::thermal_shimmer::ThermalShimmerState>>,
}

/// Updates smoothed FPS / frame-time, the measured Visual Lab frame-time delta, and live
/// per-feature bypass notes for the Visual Lab Options screen.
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
    fx_states: DiagnosticsEffectStates<'_>,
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
        || cached_eff.as_ref().is_some_and(|c| c.is_changed())
        || fx_states.night.as_ref().is_some_and(|n| n.is_changed());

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
        night_amount: fx_states.night.as_ref().map_or(0.0, |n| n.effective_amount()),
        ambient_biome: fx_states
            .ambient
            .as_deref()
            .map_or(crate::vfx::ambient::AmbientBiome::None, |a| a.active_biome),
        ambient_embers: fx_states
            .ambient
            .as_deref()
            .map_or(0, |a| a.active_ember_sources),
        thermal_plumes: fx_states.thermal.as_deref().map_or(0, |t| t.active_plumes),
        thermal_desert_horizon: fx_states
            .thermal
            .as_deref()
            .is_some_and(|t| t.desert_horizon_active),
    };
    let key = (inputs, config.last_changed());
    if tracker.last_inputs != Some(key) {
        tracker.last_inputs = Some(key);
        diag.feature_notes = compute_feature_notes(&config, &eff, &inputs);
    }
}
