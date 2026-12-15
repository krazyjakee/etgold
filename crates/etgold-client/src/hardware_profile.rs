//! Passive GPU/display/host hardware capability profiling and automatic graphics configuration
//! tuning (`#17`).
//!
//! - Captures [`RenderAdapterInfo`] (`name`, `device_type`, `vendor`, `backend`) and
//!   [`RenderDevice::limits`] once during [`RenderStartup`] without modifying `WgpuSettings` or
//!   requesting extra `wgpu` features.
//! - Combines adapter metadata with primary display resolution/scale and host CPU/RAM capacity
//!   into a pure, deterministic [`classify_hardware`] classifier mapping machines to
//!   [`HardwareTier::High`], [`HardwareTier::Mid`], [`HardwareTier::Low`], or
//!   [`HardwareTier::Software`].
//! - Runs automatic first-run tuning **once** on fresh installs (tracked by the archived
//!   `r_autoConfigVersion` cvar) without ever clobbering existing `etconfig.cfg` setups, user
//!   graphics overrides, or explicit `--preset` CLI launches.
//! - Exposes the detected profile and recommendation to **Options -> SYSTEM -> Graphics** (with
//!   an on-demand **Auto-Detect Recommended Settings** trigger) and `/versionInfo`.

mod classify;
mod compat;
mod snapshot;

use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use bevy::render::{RenderApp, RenderStartup};
use bevy::window::{Monitor, PrimaryMonitor, PrimaryWindow};
use etgold_cvar::{CvarFlags, CvarRegistry};
use tracing::{info, warn};

use crate::config::{ConfigState, StartupCommands};
use crate::render::RenderSettings;
use crate::ui::{CvarStore, GraphicsPreset};
use crate::vfx::{VfxQuality, vfx_quality_from_particle_cvar};

use classify::classify_hardware;
pub use classify::{HardwareRecommendation, HardwareTier};
pub use compat::{
    ALLOW_LOW_VRAM_ENV, ALLOW_SOFTWARE_GPU_ENV, CRITICAL_FREE_VRAM_MB, GpuAdapterCandidate,
    GpuCompatibilityDecision, GpuIncompatibilityReason, INSUFFICIENT_VRAM_DIALOG_TITLE,
    LOW_FREE_VRAM_WARN_MB, PRIMARY_GPU_BACKENDS, SMALL_GPU_LOW_FREE_VRAM_WARN_MB,
    UNSUPPORTED_GPU_DIALOG_TEXT, UNSUPPORTED_GPU_DIALOG_TITLE, VramBudgetSnapshot,
    VramHeadroomDecision, allow_low_vram_from_env, allow_software_gpu_from_env,
    enforce_and_take_startup_render_resources, evaluate_gpu_compatibility,
    evaluate_gpu_compatibility_with_policy, evaluate_vram_headroom,
    format_insufficient_vram_message, format_low_vram_warning, is_primary_backend_label,
    parse_nvidia_smi_vram_csv, primary_wgpu_settings, probe_discrete_gpu_vram,
    probe_startup_gpu_compatibility_with_resources, resolve_primary_backends,
    show_native_error_dialog, take_startup_vram_warning,
};
use snapshot::{
    DisplaySnapshot, GpuAdapterSnapshot, GpuDeviceLimits, GpuDeviceType, HardwareSnapshot,
    HostCapacitySnapshot,
};

/// Persisted archive cvar recording whether first-run hardware auto-configuration has run.
pub const AUTO_CONFIG_VERSION_CVAR: &str = "r_autoConfigVersion";

/// Current schema version written to [`AUTO_CONFIG_VERSION_CVAR`] once first-run auto-config
/// runs (or is skipped because pre-existing user configuration was already present).
pub const CURRENT_AUTO_CONFIG_VERSION: i32 = 1;

/// Graphics cvars managed by hardware auto-configuration.
pub const MANAGED_GRAPHICS_CVARS: &[&str] = &[
    "r_visualPreset",
    "r_shadowQuality",
    "r_ssao",
    "r_bloomIntensity",
    "r_antialiasing",
    "r_waterQuality",
    "r_particleQuality",
    "r_scale",
    "r_expIbl",
    "r_expDirLightgrid",
    "r_expMicroDetail",
    "r_expWeatherSurfaces",
    "r_expSkyAtmosphere",
    "r_expPbrSidecars",
    "r_expAlphaShadows",
    "r_expShadowFilter",
    "r_expLightmapAo",
    "r_expHybridSun",
    "r_expAerialPerspective",
    "r_expInteriorLights",
    "r_expNightLighting",
    "r_ext_max_anisotropy",
    "r_picmip",
    "r_textureStreaming",
    "r_textureVramBudgetMb",
];

/// Registers [`AUTO_CONFIG_VERSION_CVAR`] (`"0"`, archived) if not already defined.
pub fn register_hardware_profile_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register(AUTO_CONFIG_VERSION_CVAR, "0", CvarFlags::ARCHIVE);
}

/// Applies all graphics cvars in `rec` (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`,
/// `r_antialiasing`, `r_waterQuality`, `r_particleQuality`, `r_scale`, graduated `ET Gold`
/// enhancements, and `r_visualPreset`).
pub fn apply_recommendation_to_cvars(rec: &HardwareRecommendation, cvars: &mut CvarRegistry) {
    let _ = cvars.set_i32("r_shadowQuality", rec.shadow_quality.clamp(0, 3));
    let _ = cvars.set_bool("r_ssao", rec.ssao);
    let _ = cvars.set(
        "r_bloomIntensity",
        &format!("{:.2}", rec.bloom_intensity.clamp(0.0, 1.0)),
    );
    let _ = cvars.set("r_antialiasing", rec.anti_aliasing.cvar_value());
    let _ = cvars.set_i32("r_waterQuality", rec.water_quality.clamp(0, 2));
    let _ = cvars.set_i32("r_particleQuality", rec.particle_quality.clamp(0, 3));
    set_or_archive(
        cvars,
        "r_textureStreaming",
        if rec.texture_streaming { "1" } else { "0" },
    );
    set_or_archive(
        cvars,
        "r_textureVramBudgetMb",
        &rec.texture_vram_budget_mb.to_string(),
    );
    set_or_archive(
        cvars,
        "r_ext_max_anisotropy",
        &rec.recommended_max_anisotropy().to_string(),
    );
    set_or_archive(cvars, "r_picmip", &rec.recommended_picmip().to_string());
    rec.graduated.write_to_cvars(cvars);

    let scale = rec.clamped_render_scale();
    let scale_str = if (scale - 1.0).abs() < 1e-3 {
        "1".to_owned()
    } else {
        format!("{scale:.2}")
    };
    set_or_archive(cvars, "r_scale", &scale_str);

    let _ = cvars.set("r_visualPreset", rec.graphics_preset().cvar_value());
}

/// Sets `name`, registering it archived when no subsystem has registered it yet.
fn set_or_archive(cvars: &mut CvarRegistry, name: &str, value: &str) {
    if cvars.get(name).is_some() {
        let _ = cvars.set(name, value);
    } else {
        let _ = cvars.set_with_flags(name, value, CvarFlags::ARCHIVE);
    }
}

/// Synchronizes [`RenderSettings`] immediately to match `rec`.
pub fn apply_recommendation_to_render_settings(
    rec: &HardwareRecommendation,
    settings: &mut RenderSettings,
) {
    settings.preset = rec.base_preset;
    settings.overrides = rec.graphics_overrides();
    settings.render_scale = rec.clamped_render_scale();
}

/// Returns `true` when any managed graphics cvar was explicitly set via `+set` or modified
/// away from its registered default (e.g., by `etconfig.cfg` or `autoexec.cfg`).
#[must_use]
pub fn has_user_graphics_overrides(
    cvars: &CvarRegistry,
    startup: Option<&StartupCommands>,
) -> bool {
    if let Some(startup) = startup
        && MANAGED_GRAPHICS_CVARS
            .iter()
            .any(|name| startup.variable(name).is_some())
    {
        return true;
    }
    MANAGED_GRAPHICS_CVARS.iter().any(|name| {
        cvars
            .get(name)
            .is_some_and(|c| c.modification_count() > 0 || c.value() != c.reset_value())
    })
}

/// Inputs governing whether first-run automatic hardware tuning should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoConfigInputs {
    /// Persisted `r_autoConfigVersion` value (`0` = never configured).
    pub auto_config_version: i32,
    /// `true` once `RenderStartup` delivered a GPU adapter snapshot.
    pub hardware_probed: bool,
    /// `true` when an existing `etconfig.cfg` was already on disk at startup.
    pub had_existing_config: bool,
    /// `true` when any managed graphics cvar was modified by config scripts or `+set`.
    pub has_user_graphics_overrides: bool,
    /// `true` when `--preset` was explicitly passed on the command line for this launch.
    pub explicit_preset_cli: bool,
}

/// Decision produced by [`decide_first_run_auto_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoConfigDecision {
    /// Fresh install: apply the hardware recommendation and set `r_autoConfigVersion = 1`.
    ApplyAndMark,
    /// Existing user setup: leave graphics cvars untouched and set `r_autoConfigVersion = 1`.
    MarkOnly,
    /// Do not modify any cvars on this launch.
    Skip,
}

/// Pure first-run auto-configuration gate guaranteeing returning users, imported configs, and
/// explicit `--preset` CLI launches are never overwritten.
#[must_use]
pub const fn decide_first_run_auto_config(inputs: AutoConfigInputs) -> AutoConfigDecision {
    if !inputs.hardware_probed || inputs.auto_config_version >= CURRENT_AUTO_CONFIG_VERSION {
        return AutoConfigDecision::Skip;
    }
    if inputs.explicit_preset_cli {
        return AutoConfigDecision::Skip;
    }
    if inputs.had_existing_config || inputs.has_user_graphics_overrides {
        return AutoConfigDecision::MarkOnly;
    }
    AutoConfigDecision::ApplyAndMark
}

/// Compact hardware summary shared with console commands (`/versionInfo`) outside Bevy ECS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareVersionSummary {
    /// Adapter description (`"<name> (<backend>)"`).
    pub adapter: String,
    /// Active graphics backend label (`"Vulkan"`, `"Metal"`, `"Dx12"`, ...).
    pub backend: String,
    /// Classified [`HardwareTier`].
    pub tier: HardwareTier,
    /// Short recommendation summary string.
    pub recommendation_summary: String,
}

static LATEST_SUMMARY: Mutex<Option<HardwareVersionSummary>> = Mutex::new(None);

/// Stores the latest probed summary for `/versionInfo`.
pub fn set_latest_version_summary(summary: Option<HardwareVersionSummary>) {
    if let Ok(mut slot) = LATEST_SUMMARY.lock() {
        *slot = summary;
    }
}

/// Returns a copy of the latest probed [`HardwareVersionSummary`], if any.
#[must_use]
pub fn latest_version_summary() -> Option<HardwareVersionSummary> {
    LATEST_SUMMARY.lock().ok().and_then(|slot| slot.clone())
}

/// Startup CLI policy telling [`HardwareProfilePlugin`] whether `--preset` or
/// `--hardware-tier` was passed explicitly.
#[derive(Resource, Debug, Clone, Default, PartialEq, Eq)]
pub struct HardwareAutoConfigPolicy {
    /// `true` when the user explicitly passed `--preset <value>` on the command line.
    pub explicit_preset_override: bool,
    /// Optional `--hardware-tier <high|mid|low|low-classic|software>` override for reproducible
    /// cross-tier benchmarking and testing without mutating `etconfig.cfg`.
    pub cli_tier_override: Option<String>,
}

/// Shared one-shot channel delivering the [`GpuAdapterSnapshot`] from `RenderApp` (`RenderStartup`)
/// into the main world without blocking startup or mutating `WgpuSettings`.
#[derive(Resource, Debug, Clone, Default)]
pub struct HardwareProbeSlot(pub Arc<OnceLock<GpuAdapterSnapshot>>);

/// Live main-world hardware profile and recommendation state.
#[derive(Resource, Debug, Clone)]
pub struct HardwareProfileState {
    /// Latest probed hardware snapshot (GPU, display, host).
    pub snapshot: HardwareSnapshot,
    /// Deterministic recommendation derived from [`Self::snapshot`].
    pub recommendation: HardwareRecommendation,
    /// Whether the first-run auto-config check has been evaluated this session.
    pub auto_config_evaluated: bool,
    /// Whether automatic tuning was applied on this launch (fresh install).
    pub applied_on_first_run: bool,
}

impl HardwareProfileState {
    /// Returns `true` when the probed primary GPU adapter uses the Metal backend.
    #[must_use]
    pub fn is_metal_backend(&self) -> bool {
        self.snapshot.gpu.backend.eq_ignore_ascii_case("metal")
    }

    /// Whether the active adapter is an NVIDIA GPU using Vulkan.
    #[must_use]
    pub fn is_nvidia_vulkan(&self) -> bool {
        let gpu = &self.snapshot.gpu;
        gpu.vendor == compat::PCI_VENDOR_NVIDIA && gpu.backend.eq_ignore_ascii_case("vulkan")
    }

    /// Returns `true` when the probed primary GPU adapter is an integrated GPU.
    #[must_use]
    pub const fn is_integrated_gpu(&self) -> bool {
        matches!(self.snapshot.gpu.device_type, GpuDeviceType::IntegratedGpu)
    }
}

impl Default for HardwareProfileState {
    fn default() -> Self {
        let snapshot = HardwareSnapshot {
            host: HostCapacitySnapshot::detect(),
            ..HardwareSnapshot::default()
        };
        let recommendation = classify_hardware(&snapshot);
        Self {
            snapshot,
            recommendation,
            auto_config_evaluated: false,
            applied_on_first_run: false,
        }
    }
}

/// Passively probes GPU adapter metadata and limits once in [`RenderStartup`], keeps
/// [`HardwareProfileState`] updated in the main world, and applies first-run auto-configuration
/// on fresh installs.
#[derive(Debug, Default, Clone, Copy)]
pub struct HardwareProfilePlugin;

impl Plugin for HardwareProfilePlugin {
    fn build(&self, app: &mut App) {
        let slot = HardwareProbeSlot::default();
        app.insert_resource(slot.clone())
            .init_resource::<HardwareProfileState>()
            .init_resource::<HardwareAutoConfigPolicy>()
            .add_systems(
                Startup,
                (
                    register_hardware_profile_cvars_system,
                    emit_startup_vram_warning_system,
                ),
            )
            .add_systems(
                Update,
                (
                    sync_hardware_profile_system,
                    apply_first_run_auto_config_system.after(sync_hardware_profile_system),
                ),
            );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .insert_resource(slot)
            .add_systems(RenderStartup, probe_gpu_hardware_system);
    }
}

fn register_hardware_profile_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_hardware_profile_cvars(&mut cvars.0);
    }
}

/// Replays any preemptive startup low-VRAM warning through Bevy's `LogPlugin` so it also reaches
/// the in-game console and crash log ring.
fn emit_startup_vram_warning_system() {
    if let Some(warning) = take_startup_vram_warning() {
        warn!("{warning}");
    }
}

/// Render-world startup probe capturing `RenderAdapterInfo` and `RenderDevice::limits()` passively.
fn probe_gpu_hardware_system(
    render_device: Option<Res<RenderDevice>>,
    adapter_info: Option<Res<RenderAdapterInfo>>,
    slot: Res<HardwareProbeSlot>,
) {
    let snapshot = match adapter_info {
        Some(info) => {
            let limits = render_device
                .as_ref()
                .map_or_else(GpuDeviceLimits::default, |dev| {
                    GpuDeviceLimits::from_wgpu_limits(&dev.limits())
                });
            GpuAdapterSnapshot {
                probed: true,
                name: info.name.trim().to_owned(),
                device_type: GpuDeviceType::from_debug_label(&format!("{:?}", info.device_type)),
                vendor: info.vendor,
                backend: format!("{:?}", info.backend),
                limits,
            }
        }
        None => GpuAdapterSnapshot::default(),
    };
    let _ = slot.0.set(snapshot);
}

fn current_display_snapshot(
    windows: &Query<&Window, With<PrimaryWindow>>,
    monitors: &Query<(&Monitor, Has<PrimaryMonitor>)>,
) -> DisplaySnapshot {
    let primary_monitor = monitors
        .iter()
        .find(|(_, is_primary)| *is_primary)
        .or_else(|| monitors.iter().next())
        .map(|(m, _)| m);

    if let Some(monitor) = primary_monitor
        && monitor.physical_width > 0
        && monitor.physical_height > 0
    {
        return DisplaySnapshot {
            physical_width: monitor.physical_width,
            physical_height: monitor.physical_height,
            scale_factor: snapshot::sane_scale(monitor.scale_factor as f32),
        };
    }

    if let Ok(window) = windows.single()
        && window.physical_width() > 0
        && window.physical_height() > 0
    {
        return DisplaySnapshot {
            physical_width: window.physical_width(),
            physical_height: window.physical_height(),
            scale_factor: snapshot::sane_scale(window.resolution.base_scale_factor()),
        };
    }

    DisplaySnapshot::default()
}

/// Copies the one-shot [`HardwareProbeSlot`] and primary display metadata into
/// [`HardwareProfileState`], only mutating when the snapshot actually changes.
pub fn sync_hardware_profile_system(
    slot: Option<Res<HardwareProbeSlot>>,
    policy: Option<Res<HardwareAutoConfigPolicy>>,
    mut state: ResMut<HardwareProfileState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    monitors: Query<(&Monitor, Has<PrimaryMonitor>)>,
    mut gpu_applied: Local<bool>,
    mut override_applied: Local<bool>,
) {
    let mut changed = false;
    if !*gpu_applied && let Some(gpu) = slot.as_deref().and_then(|s| s.0.get()) {
        *gpu_applied = true;
        if state.snapshot.gpu != *gpu {
            state.snapshot.gpu = gpu.clone();
            changed = true;
        }
    }

    let display = current_display_snapshot(&windows, &monitors);
    if state.snapshot.display != display {
        state.snapshot.display = display;
        changed = true;
    }

    let cli_override = policy
        .as_deref()
        .and_then(|p| p.cli_tier_override.as_deref());
    if cli_override.is_some() && !*override_applied {
        *override_applied = true;
        changed = true;
    }

    if changed {
        state.recommendation = cli_override
            .and_then(|mode| {
                HardwareRecommendation::for_cli_override(mode, &state.snapshot.display)
            })
            .unwrap_or_else(|| classify_hardware(&state.snapshot));
        if state.snapshot.gpu.probed {
            set_latest_version_summary(Some(HardwareVersionSummary {
                adapter: state.snapshot.gpu.adapter_summary(),
                backend: state.snapshot.gpu.backend.clone(),
                tier: state.recommendation.tier,
                recommendation_summary: state.recommendation.summary.clone(),
            }));
        }
    }
}

/// Evaluates first-run automatic graphics tuning once after configs have finished loading and
/// the passive GPU probe has completed.
#[allow(clippy::too_many_arguments)]
pub fn apply_first_run_auto_config_system(
    mut state: ResMut<HardwareProfileState>,
    policy: Option<Res<HardwareAutoConfigPolicy>>,
    startup: Option<Res<StartupCommands>>,
    mut config: Option<ResMut<ConfigState>>,
    mut cvars: Option<ResMut<CvarStore>>,
    mut render_settings: Option<ResMut<RenderSettings>>,
    mut vfx_quality: Option<ResMut<VfxQuality>>,
) {
    if state.auto_config_evaluated || !state.snapshot.gpu.probed {
        return;
    }
    let Some(config) = config.as_deref_mut() else {
        return;
    };
    if !config.is_loaded() {
        return;
    }
    let Some(cvars) = cvars.as_deref_mut() else {
        return;
    };

    state.auto_config_evaluated = true;

    if let Some(mode) = policy
        .as_deref()
        .and_then(|p| p.cli_tier_override.as_deref())
        && let Some(rec) = HardwareRecommendation::for_cli_override(mode, &state.snapshot.display)
    {
        state.recommendation = rec.clone();
        apply_recommendation_to_cvars(&rec, &mut cvars.0);
        if let Some(settings) = render_settings.as_deref_mut() {
            apply_recommendation_to_render_settings(&rec, settings);
        }
        if let Some(vfx) = vfx_quality.as_deref_mut() {
            *vfx = vfx_quality_from_particle_cvar(rec.particle_quality);
        }
        crate::vfx::gore::apply_gore_preset(
            &mut cvars.0,
            rec.graphics_preset() == GraphicsPreset::Classic,
        );
        state.applied_on_first_run = true;
        info!(
            cli_tier = mode,
            tier = rec.tier.label(),
            preset = rec.graphics_preset().label(),
            render_scale = rec.render_scale,
            "Applied CLI --hardware-tier recommendation"
        );
        return;
    }

    let inputs = AutoConfigInputs {
        auto_config_version: cvars.0.get_i32(AUTO_CONFIG_VERSION_CVAR).unwrap_or(0),
        hardware_probed: state.snapshot.gpu.probed,
        had_existing_config: config.had_existing_config(),
        has_user_graphics_overrides: has_user_graphics_overrides(&cvars.0, startup.as_deref()),
        explicit_preset_cli: policy
            .as_deref()
            .is_some_and(|p| p.explicit_preset_override),
    };

    match decide_first_run_auto_config(inputs) {
        AutoConfigDecision::ApplyAndMark => {
            let rec = state.recommendation.clone();
            apply_recommendation_to_cvars(&rec, &mut cvars.0);
            let _ = cvars
                .0
                .set_i32(AUTO_CONFIG_VERSION_CVAR, CURRENT_AUTO_CONFIG_VERSION);
            if let Some(settings) = render_settings.as_deref_mut() {
                apply_recommendation_to_render_settings(&rec, settings);
            }
            if let Some(vfx) = vfx_quality.as_deref_mut() {
                *vfx = vfx_quality_from_particle_cvar(rec.particle_quality);
            }
            crate::vfx::gore::apply_gore_preset(
                &mut cvars.0,
                rec.graphics_preset() == GraphicsPreset::Classic,
            );
            config.request_write();
            state.applied_on_first_run = true;
            info!(
                adapter = %state.snapshot.gpu.adapter_summary(),
                tier = rec.tier.label(),
                preset = rec.graphics_preset().label(),
                render_scale = rec.render_scale,
                "Applied first-run hardware-recommended graphics settings"
            );
        }
        AutoConfigDecision::MarkOnly => {
            let _ = cvars
                .0
                .set_i32(AUTO_CONFIG_VERSION_CVAR, CURRENT_AUTO_CONFIG_VERSION);
            config.request_write();
            info!(
                adapter = %state.snapshot.gpu.adapter_summary(),
                tier = state.recommendation.tier.label(),
                "Preserved existing user graphics configuration; marked r_autoConfigVersion=1"
            );
        }
        AutoConfigDecision::Skip => {}
    }
}

#[cfg(test)]
mod tests;
