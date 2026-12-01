//! Visual Lab hardware ray-tracing capability probe (`r_expRayTracing`).
//!
//! Passively inspects the active GPU adapter's [`RenderDevice::features`] and
//! [`RenderAdapterInfo`] once during [`RenderStartup`] without modifying `WgpuSettings` or
//! requesting extra device features — guaranteeing zero startup or rendering regressions on
//! non-RT GPUs, integrated graphics, macOS Intel, and headless/CI software adapters.
//!
//! Per `docs/adr-ray-tracing-solari.md`, Bevy 0.20's experimental `bevy_solari` ray-tracing
//! pipeline is deferred because it is incompatible with `Q3EnhancedMaterial` custom WGSL shaders,
//! baked IBSP v47 lightmaps, alpha-masked foliage/grates, and ETGold's `< 7 ms` P99 budget.
//! Enabling `r_expRayTracing 1` therefore auto-bypasses cleanly while surfacing the probed
//! adapter capability and ADR decision in Visual Lab diagnostics.

use std::sync::{Arc, OnceLock};

use bevy::prelude::*;
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use bevy::render::settings::WgpuFeatures;
use bevy::render::{RenderApp, RenderStartup};

use super::VisualLabRuntimeAssets;

/// One-shot channel carrying the probed hardware ray-query support from `RenderApp` into the
/// main world without blocking startup or mutating device creation flags.
#[derive(Resource, Debug, Clone, Default)]
pub struct RayTracingProbeSlot(pub Arc<OnceLock<bool>>);

/// Returns `true` for known CPU/software rasterizers (e.g. Mesa `llvmpipe` / `lavapipe`,
/// SwiftShader, WARP) that may advertise Vulkan ray-query extensions in software without real-time
/// hardware RT acceleration.
fn is_software_adapter_name(adapter_name: &str) -> bool {
    let lower = adapter_name.to_ascii_lowercase();
    lower.contains("llvmpipe")
        || lower.contains("lavapipe")
        || lower.contains("swiftshader")
        || lower.contains("microsoft basic render")
        || lower.contains("software")
}

/// Whether a hardware adapter exposes [`WgpuFeatures::EXPERIMENTAL_RAY_QUERY`] (the `wgpu`
/// feature required for shader ray queries / BLAS-TLAS traversal); CPU software adapters never
/// count.
#[must_use]
fn evaluate_rt_capability(features: WgpuFeatures, adapter_name: &str) -> bool {
    features.contains(WgpuFeatures::EXPERIMENTAL_RAY_QUERY)
        && !is_software_adapter_name(adapter_name)
}

fn probe_gpu_rt_capability_system(
    render_device: Option<Res<RenderDevice>>,
    adapter_info: Option<Res<RenderAdapterInfo>>,
    slot: Res<RayTracingProbeSlot>,
) {
    let supported = match (render_device, adapter_info) {
        (Some(device), Some(info)) => evaluate_rt_capability(device.features(), &info.name),
        _ => false,
    };
    let _ = slot.0.set(supported);
}

/// Passively probes GPU ray-query support once at [`RenderStartup`] and forwards the result into
/// the main world via [`RayTracingProbeSlot`].
///
/// Never requests additional `wgpu` device features or limits, so builds and startup cannot fail
/// on non-RT GPUs or headless CI adapters.
#[derive(Debug, Default, Clone, Copy)]
pub struct RayTracingProbePlugin;

impl Plugin for RayTracingProbePlugin {
    fn build(&self, app: &mut App) {
        let slot = RayTracingProbeSlot::default();
        app.insert_resource(slot.clone());

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .insert_resource(slot)
            .add_systems(RenderStartup, probe_gpu_rt_capability_system);
    }
}

/// Copies the one-shot [`RayTracingProbeSlot`] result into [`VisualLabRuntimeAssets`] once when
/// available, never dirtying `VisualLabRuntimeAssets` on subsequent frames.
pub fn sync_ray_tracing_capability_system(
    slot: Option<Res<RayTracingProbeSlot>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut applied: Local<bool>,
) {
    if *applied {
        return;
    }
    let Some(&supported) = slot.as_deref().and_then(|s| s.0.get()) else {
        return;
    };
    *applied = true;
    if runtime.rt_supported != supported {
        runtime.rt_supported = supported;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::presets::VisualPreset;
    use crate::render::visual_lab::config::VisualLabConfig;
    use crate::render::visual_lab::diagnostics::{
        FeatureNoteInputs, FeatureStatus, compute_feature_notes,
    };

    #[test]
    fn absent_rt_features_and_software_adapters_report_unsupported() {
        assert!(!evaluate_rt_capability(
            WgpuFeatures::empty(),
            "Intel UHD Graphics 630"
        ));
        assert!(!evaluate_rt_capability(
            WgpuFeatures::EXPERIMENTAL_RAY_QUERY,
            "llvmpipe (LLVM 20.1.2, 256 bits)"
        ));
    }

    #[test]
    fn present_rt_features_report_supported_and_still_auto_bypass_per_adr() {
        let supported = evaluate_rt_capability(
            WgpuFeatures::EXPERIMENTAL_RAY_QUERY,
            "NVIDIA GeForce RTX 3090",
        );
        assert!(supported);

        let cfg = VisualLabConfig {
            enabled: true,
            ray_tracing: true,
            ..Default::default()
        };
        let eff = cfg.effective(VisualPreset::EtGold, Some("oasis"));
        let inputs = FeatureNoteInputs {
            preset: VisualPreset::EtGold,
            map_loaded: true,
            rt_supported: supported,
            ..Default::default()
        };
        let notes = compute_feature_notes(&cfg, &eff, &inputs);
        let rt_note = notes
            .iter()
            .find(|n| n.cvar == "r_expRayTracing")
            .expect("RT diagnostic note");
        assert_eq!(rt_note.status, FeatureStatus::Bypassed);
        assert!(rt_note.note.contains("Solari"));
        assert!(rt_note.note.contains("adr-ray-tracing-solari.md"));
    }

    #[test]
    fn sync_system_populates_runtime_once_without_per_frame_churn_and_zero_impact_when_off() {
        #[derive(Resource, Default)]
        struct RuntimeChanged(bool);

        fn record_changed(runtime: Res<VisualLabRuntimeAssets>, mut flag: ResMut<RuntimeChanged>) {
            flag.0 = runtime.is_changed();
        }

        let mut app = App::new();
        app.add_plugins(RayTracingProbePlugin)
            .init_resource::<VisualLabRuntimeAssets>()
            .init_resource::<RuntimeChanged>()
            .add_systems(
                Update,
                (sync_ray_tracing_capability_system, record_changed).chain(),
            );

        // Headless without RenderApp: no panic, runtime stays default.
        app.update();
        assert!(
            !app.world()
                .resource::<VisualLabRuntimeAssets>()
                .rt_supported
        );
        // Frame 2 before probe arrives: no dirtying of runtime.
        app.update();
        assert!(!app.world().resource::<RuntimeChanged>().0);

        // Deliver a simulated hardware RT probe result into the slot.
        let _ = app.world().resource::<RayTracingProbeSlot>().0.set(true);

        app.update();
        assert!(app.world().resource::<RuntimeChanged>().0);
        assert!(
            app.world()
                .resource::<VisualLabRuntimeAssets>()
                .rt_supported
        );

        // Subsequent frames never re-dirty `VisualLabRuntimeAssets`.
        app.update();
        assert!(!app.world().resource::<RuntimeChanged>().0);

        // Verify zero impact when `r_expRayTracing 0`, `r_expEnabled 0`, or standard presets.
        for preset in [VisualPreset::Classic, VisualPreset::EtGold] {
            let default_cfg = VisualLabConfig::default();
            let eff = default_cfg.effective(preset, Some("oasis"));
            assert!(!eff.ray_tracing);
            let inputs = FeatureNoteInputs {
                preset,
                map_loaded: true,
                rt_supported: true,
                ..Default::default()
            };
            let notes = compute_feature_notes(&default_cfg, &eff, &inputs);
            assert!(
                notes.iter().all(|n| n.cvar != "r_expRayTracing"),
                "r_expRayTracing=0 must emit no note on {preset:?}"
            );
        }

        let disabled_master = VisualLabConfig {
            enabled: false,
            ray_tracing: true,
            ..Default::default()
        };
        assert!(
            !disabled_master
                .effective(VisualPreset::EtGold, Some("oasis"))
                .ray_tracing
        );
        let classic_enabled = VisualLabConfig {
            enabled: true,
            ray_tracing: true,
            ..Default::default()
        };
        assert!(
            !classic_enabled
                .effective(VisualPreset::Classic, Some("oasis"))
                .ray_tracing
        );
    }
}
