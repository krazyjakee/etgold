use bevy::render::settings::Backends;

use super::snapshot::parse_proc_meminfo_mib;
use super::*;
use crate::config::ConfigPhase;
use crate::render::visual_lab::GraduatedEnhancements;
use crate::render::{RenderAntiAliasing, VisualPreset};
use crate::ui::settings::SettingsDraft;

fn snapshot_with(
    name: &str,
    device_type: GpuDeviceType,
    vendor: u32,
    backend: &str,
    display: DisplaySnapshot,
    host: HostCapacitySnapshot,
    limits: GpuDeviceLimits,
) -> HardwareSnapshot {
    HardwareSnapshot {
        gpu: GpuAdapterSnapshot {
            probed: true,
            name: name.to_owned(),
            device_type,
            vendor,
            backend: backend.to_owned(),
            limits,
        },
        display,
        host,
    }
}

fn standard_1080p() -> DisplaySnapshot {
    DisplaySnapshot {
        physical_width: 1920,
        physical_height: 1080,
        scale_factor: 1.0,
    }
}

fn hidpi_4k() -> DisplaySnapshot {
    DisplaySnapshot {
        physical_width: 3840,
        physical_height: 2160,
        scale_factor: 2.0,
    }
}

fn desktop_host() -> HostCapacitySnapshot {
    HostCapacitySnapshot {
        cpu_threads: 16,
        system_memory_mib: Some(32_768),
    }
}

#[test]
fn classifies_modern_discrete_gpus_as_high_et_gold() {
    for (name, vendor, backend) in [
        ("NVIDIA GeForce RTX 4070", 0x10DE, "Vulkan"),
        ("NVIDIA GeForce GTX 1660 SUPER", 0x10DE, "Dx12"),
        ("AMD Radeon RX 6700 XT", 0x1002, "Vulkan"),
        ("AMD Radeon RX 7900 XTX", 0x1002, "Vulkan"),
        ("Intel(R) Arc(TM) A770 Graphics", 0x8086, "Vulkan"),
        ("Intel(R) Arc(TM) B580 Graphics", 0x8086, "Dx12"),
    ] {
        let snap = snapshot_with(
            name,
            GpuDeviceType::DiscreteGpu,
            vendor,
            backend,
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        let rec = classify_hardware(&snap);
        assert_eq!(rec.tier, HardwareTier::High, "GPU: {name}");
        assert_eq!(rec.base_preset, VisualPreset::EtGold);
        assert_eq!(rec.graphics_preset(), GraphicsPreset::EtGold);
        assert_eq!(rec.shadow_quality, 3);
        assert!(!rec.ssao);
        assert!(rec.bloom_intensity.abs() < 1e-4);
        assert_eq!(rec.anti_aliasing, RenderAntiAliasing::Fxaa);
        assert_eq!(rec.water_quality, 2);
        assert_eq!(rec.particle_quality, 3);
        assert!((rec.render_scale - 1.0).abs() < 1e-4);
        assert_eq!(rec.graduated, GraduatedEnhancements::et_gold());
    }
}

#[test]
fn classifies_apple_silicon_m1_to_m4_as_high_et_gold() {
    let retina = DisplaySnapshot {
        physical_width: 3024,
        physical_height: 1964,
        scale_factor: 2.0,
    };
    for name in ["Apple M1", "Apple M2 Pro", "Apple M3 Max", "Apple M4"] {
        let snap = snapshot_with(
            name,
            GpuDeviceType::IntegratedGpu,
            0x106B,
            "Metal",
            retina,
            HostCapacitySnapshot {
                cpu_threads: 10,
                system_memory_mib: Some(16_384),
            },
            GpuDeviceLimits::default(),
        );
        let rec = classify_hardware(&snap);
        assert_eq!(rec.tier, HardwareTier::High, "Apple Silicon: {name}");
        assert_eq!(rec.graphics_preset(), GraphicsPreset::EtGold);
        assert_eq!(rec.shadow_quality, 3);
        assert!(!rec.ssao);
        assert!((rec.render_scale - 1.0).abs() < 1e-4);
    }
}

#[test]
fn classifies_older_intel_mac_and_uhd_igpus_as_low() {
    let retina = DisplaySnapshot {
        physical_width: 2880,
        physical_height: 1800,
        scale_factor: 2.0,
    };
    let intel_mac = snapshot_with(
        "Intel(R) Iris(TM) Plus Graphics 640",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Metal",
        retina,
        HostCapacitySnapshot {
            cpu_threads: 4,
            system_memory_mib: Some(8_192),
        },
        GpuDeviceLimits::default(),
    );
    let rec_mac = classify_hardware(&intel_mac);
    assert_eq!(rec_mac.tier, HardwareTier::Low);
    assert_eq!(rec_mac.base_preset, VisualPreset::Classic);
    assert!(!rec_mac.ssao);
    assert_eq!(rec_mac.shadow_quality, 1);
    assert_eq!(rec_mac.water_quality, 0);
    assert_eq!(rec_mac.particle_quality, 1);
    assert_eq!(rec_mac.anti_aliasing, RenderAntiAliasing::Off);
    assert!((rec_mac.bloom_intensity - 0.0).abs() < 1e-4);
    // Low-tier Retina panels render 3D at half resolution (exact 2x pixel doubling), not 75%.
    assert!((rec_mac.render_scale - 0.5).abs() < 1e-4);
    assert!(rec_mac.summary.contains("50% scale"));
    assert_eq!(rec_mac.graduated, GraduatedEnhancements::lightweight_low());
    assert_eq!(rec_mac.graduated.night_lighting_pct, 0);

    // 2019 MacBook Air: UHD 617 on a 2560x1600 Retina panel stays near one megapixel of 3D.
    let air_2019 = snapshot_with(
        "Intel(R) UHD Graphics 617",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Metal",
        DisplaySnapshot {
            physical_width: 2560,
            physical_height: 1600,
            scale_factor: 2.0,
        },
        HostCapacitySnapshot {
            cpu_threads: 4,
            system_memory_mib: Some(8_192),
        },
        GpuDeviceLimits::default(),
    );
    let rec_air = classify_hardware(&air_2019);
    assert_eq!(rec_air.tier, HardwareTier::Low);
    assert!((rec_air.render_scale - 0.5).abs() < 1e-4);
    // Y-series (7 W) GT2 graphics start on the Classic SDR fast path, not lightweight ET Gold.
    assert_eq!(rec_air.base_preset, VisualPreset::Classic);
    assert_eq!(rec_air.graphics_preset(), GraphicsPreset::Classic);

    // A 150%-scaled 1080p laptop panel only needs a mild reduction to fit the same budget.
    let scaled_1080p = snapshot_with(
        "Intel(R) UHD Graphics 620",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        DisplaySnapshot {
            physical_width: 1920,
            physical_height: 1080,
            scale_factor: 1.5,
        },
        HostCapacitySnapshot {
            cpu_threads: 8,
            system_memory_mib: Some(16_384),
        },
        GpuDeviceLimits::default(),
    );
    let rec_scaled = classify_hardware(&scaled_1080p);
    assert_eq!(rec_scaled.tier, HardwareTier::Low);
    assert!((rec_scaled.render_scale - 0.70).abs() < 1e-4);

    // Standard 1080p exceeds the 1.1M Low-tier pixel budget -> auto-scales to 0.70.
    let uhd_1080p = snapshot_with(
        "Intel(R) UHD Graphics 630",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        standard_1080p(),
        HostCapacitySnapshot {
            cpu_threads: 8,
            system_memory_mib: Some(16_384),
        },
        GpuDeviceLimits::default(),
    );
    let rec_uhd = classify_hardware(&uhd_1080p);
    assert_eq!(rec_uhd.tier, HardwareTier::Low);
    assert_eq!(rec_uhd.base_preset, VisualPreset::Classic);
    assert!((rec_uhd.render_scale - 0.70).abs() < 1e-4);

    // 720p stays at native 1.0 on Low tier.
    let uhd_720p = snapshot_with(
        "Intel(R) UHD Graphics 630",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        DisplaySnapshot {
            physical_width: 1280,
            physical_height: 720,
            scale_factor: 1.0,
        },
        HostCapacitySnapshot {
            cpu_threads: 8,
            system_memory_mib: Some(16_384),
        },
        GpuDeviceLimits::default(),
    );
    assert!((classify_hardware(&uhd_720p).render_scale - 1.0).abs() < 1e-4);

    // Ivy Bridge / Haswell integrated GPUs step straight to Classic SDR even with 8+ GB RAM.
    for legacy_name in [
        "Intel(R) HD Graphics 4000",
        "Intel(R) HD Graphics 4400",
        "Intel(R) HD Graphics 4600",
    ] {
        let legacy = snapshot_with(
            legacy_name,
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        let rec_legacy = classify_hardware(&legacy);
        assert_eq!(rec_legacy.tier, HardwareTier::Low, "{legacy_name}");
        assert_eq!(
            rec_legacy.base_preset,
            VisualPreset::Classic,
            "{legacy_name}"
        );
        assert_eq!(
            rec_legacy.graphics_preset(),
            GraphicsPreset::Classic,
            "{legacy_name}"
        );
    }
}

#[test]
fn classifies_mid_tier_igpus_and_modest_discrete_with_hidpi_scaling() {
    let iris_xe = snapshot_with(
        "Intel(R) Iris(R) Xe Graphics",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        standard_1080p(),
        HostCapacitySnapshot {
            cpu_threads: 8,
            system_memory_mib: Some(16_384),
        },
        GpuDeviceLimits::default(),
    );
    let rec_1080 = classify_hardware(&iris_xe);
    assert_eq!(rec_1080.tier, HardwareTier::Mid);
    assert_eq!(rec_1080.base_preset, VisualPreset::EtGold);
    assert_eq!(rec_1080.graphics_preset(), GraphicsPreset::Custom);
    assert_eq!(rec_1080.shadow_quality, 2);
    assert!(!rec_1080.ssao);
    assert_eq!(rec_1080.water_quality, 1);
    assert_eq!(rec_1080.particle_quality, 2);
    assert!((rec_1080.render_scale - 1.0).abs() < 1e-4);
    assert_eq!(rec_1080.graduated, GraduatedEnhancements::balanced_mid());

    let radeon_780m_4k = snapshot_with(
        "AMD Radeon 780M Graphics",
        GpuDeviceType::IntegratedGpu,
        0x1002,
        "Vulkan",
        hidpi_4k(),
        HostCapacitySnapshot {
            cpu_threads: 16,
            system_memory_mib: Some(32_768),
        },
        GpuDeviceLimits::default(),
    );
    let rec_4k = classify_hardware(&radeon_780m_4k);
    assert_eq!(rec_4k.tier, HardwareTier::Mid);
    assert!((rec_4k.render_scale - 0.75).abs() < 1e-4);

    // Polaris 10 RX 470 / 480 / 580 are modest discrete -> Mid (must not be swept into Low).
    for mid_rx in [
        "AMD Radeon RX 470 Graphics",
        "AMD Radeon RX 480 Graphics",
        "AMD Radeon RX 580 Series",
    ] {
        let rx = snapshot_with(
            mid_rx,
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        assert_eq!(classify_hardware(&rx).tier, HardwareTier::Mid, "{mid_rx}");
    }
}

#[test]
fn classifies_unknown_and_constrained_adapters_gracefully() {
    let unknown_solid = snapshot_with(
        "Mystery Vendor GPU 9000",
        GpuDeviceType::Other,
        0x9999,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits::default(),
    );
    let rec = classify_hardware(&unknown_solid);
    assert_eq!(rec.tier, HardwareTier::Mid);
    assert_eq!(rec.graphics_preset(), GraphicsPreset::Custom);

    let constrained = snapshot_with(
        "Mystery Vendor GPU 9000",
        GpuDeviceType::DiscreteGpu,
        0x9999,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits {
            max_texture_dimension_2d: 2048,
            ..GpuDeviceLimits::default()
        },
    );
    let rec_low = classify_hardware(&constrained);
    assert_eq!(rec_low.tier, HardwareTier::Low);
    assert_eq!(rec_low.graphics_preset(), GraphicsPreset::Classic);

    // Unprobed fallback never panics.
    let unprobed = HardwareSnapshot::default();
    assert_eq!(classify_hardware(&unprobed).tier, HardwareTier::Mid);
}

#[test]
fn classifies_software_and_virtualized_adapters_as_classic() {
    for (name, device_type) in [
        ("llvmpipe (LLVM 20.1.2, 256 bits)", GpuDeviceType::Cpu),
        ("lavapipe", GpuDeviceType::Other),
        ("SwiftShader Device (Subzero)", GpuDeviceType::Cpu),
        ("Microsoft Basic Render Driver", GpuDeviceType::Cpu),
        ("Microsoft WARP", GpuDeviceType::Other),
        ("softpipe", GpuDeviceType::Other),
        ("virgl (AMD Radeon)", GpuDeviceType::VirtualGpu),
        ("QEMU VirtIO GPU", GpuDeviceType::VirtualGpu),
    ] {
        let snap = snapshot_with(
            name,
            device_type,
            0,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        let rec = classify_hardware(&snap);
        assert_eq!(rec.tier, HardwareTier::Software, "adapter: {name}");
        assert_eq!(rec.base_preset, VisualPreset::Classic);
        assert_eq!(rec.graphics_preset(), GraphicsPreset::Classic);
        assert_eq!(rec.shadow_quality, 0);
        assert!(!rec.ssao);
        assert_eq!(rec.anti_aliasing, RenderAntiAliasing::Off);
        assert_eq!(rec.water_quality, 0);
        assert_eq!(rec.particle_quality, 0);
        assert_eq!(rec.graduated, GraduatedEnhancements::classic());
    }
}

#[test]
fn first_run_auto_config_gating_respects_returning_users_and_cli_preset() {
    // Fresh install -> apply and mark.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: 0,
            hardware_probed: true,
            had_existing_config: false,
            has_user_graphics_overrides: false,
            explicit_preset_cli: false,
        }),
        AutoConfigDecision::ApplyAndMark
    );

    // Returning user with existing etconfig.cfg -> mark only, never clobber.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: 0,
            hardware_probed: true,
            had_existing_config: true,
            has_user_graphics_overrides: false,
            explicit_preset_cli: false,
        }),
        AutoConfigDecision::MarkOnly
    );

    // Fresh install with autoexec / +set graphics override -> mark only.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: 0,
            hardware_probed: true,
            had_existing_config: false,
            has_user_graphics_overrides: true,
            explicit_preset_cli: false,
        }),
        AutoConfigDecision::MarkOnly
    );

    // Explicit --preset CLI flag -> skip without modifying cvars.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: 0,
            hardware_probed: true,
            had_existing_config: false,
            has_user_graphics_overrides: false,
            explicit_preset_cli: true,
        }),
        AutoConfigDecision::Skip
    );

    // Already configured on an earlier launch -> skip.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: CURRENT_AUTO_CONFIG_VERSION,
            hardware_probed: true,
            had_existing_config: false,
            has_user_graphics_overrides: false,
            explicit_preset_cli: false,
        }),
        AutoConfigDecision::Skip
    );

    // Headless without GPU probe -> skip.
    assert_eq!(
        decide_first_run_auto_config(AutoConfigInputs {
            auto_config_version: 0,
            hardware_probed: false,
            had_existing_config: false,
            has_user_graphics_overrides: false,
            explicit_preset_cli: false,
        }),
        AutoConfigDecision::Skip
    );
}

#[test]
fn settings_draft_detected_preset_aligns_with_every_hardware_tier() {
    let cases = [
        (
            snapshot_with(
                "NVIDIA GeForce RTX 4080",
                GpuDeviceType::DiscreteGpu,
                0x10DE,
                "Vulkan",
                standard_1080p(),
                desktop_host(),
                GpuDeviceLimits::default(),
            ),
            GraphicsPreset::EtGold,
        ),
        (
            snapshot_with(
                "Intel(R) Iris(R) Xe Graphics",
                GpuDeviceType::IntegratedGpu,
                0x8086,
                "Vulkan",
                hidpi_4k(),
                desktop_host(),
                GpuDeviceLimits::default(),
            ),
            GraphicsPreset::Custom,
        ),
        (
            snapshot_with(
                "Intel(R) UHD Graphics 620",
                GpuDeviceType::IntegratedGpu,
                0x8086,
                "Vulkan",
                standard_1080p(),
                desktop_host(),
                GpuDeviceLimits::default(),
            ),
            GraphicsPreset::Custom,
        ),
        (
            snapshot_with(
                "llvmpipe",
                GpuDeviceType::Cpu,
                0,
                "Vulkan",
                standard_1080p(),
                desktop_host(),
                GpuDeviceLimits::default(),
            ),
            GraphicsPreset::Classic,
        ),
    ];

    for (snap, expected_preset) in cases {
        let mut cvars = CvarStore::default().0;
        crate::ui::video::register_video_cvars(&mut cvars);
        register_hardware_profile_cvars(&mut cvars);

        let rec = classify_hardware(&snap);
        let mut draft = SettingsDraft::default();
        let applied = draft.apply_hardware_recommendation(&rec, &mut cvars);
        assert_eq!(applied, expected_preset, "adapter: {}", snap.gpu.name);
        assert_eq!(draft.detected_preset(), expected_preset);
        assert_eq!(rec.graphics_preset(), expected_preset);
        assert_eq!(
            cvars.get_str("r_visualPreset"),
            Some(expected_preset.cvar_value())
        );
        assert!(
            (cvars.get_f32("r_scale").unwrap() - rec.render_scale).abs() < 1e-3,
            "r_scale synced for {}",
            snap.gpu.name
        );
    }
}

#[test]
fn headless_plugin_degrades_gracefully_and_applies_once_on_fresh_install() {
    let mut app = App::new();
    app.add_plugins(HardwareProfilePlugin)
        .init_resource::<CvarStore>()
        .init_resource::<ConfigState>()
        .init_resource::<StartupCommands>()
        .init_resource::<RenderSettings>()
        .init_resource::<VfxQuality>();

    // Without RenderApp, startup and updates never panic and keep probed=false.
    app.update();
    assert!(
        !app.world()
            .resource::<HardwareProfileState>()
            .snapshot
            .gpu
            .probed
    );
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_i32(AUTO_CONFIG_VERSION_CVAR),
        Some(0)
    );

    // Simulate a probed software adapter + finished fresh-install config load.
    let _ = app
        .world()
        .resource::<HardwareProbeSlot>()
        .0
        .set(GpuAdapterSnapshot {
            probed: true,
            name: "llvmpipe".to_owned(),
            device_type: GpuDeviceType::Cpu,
            vendor: 0,
            backend: "Vulkan".to_owned(),
            limits: GpuDeviceLimits::default(),
        });
    app.world_mut().resource_mut::<ConfigState>().phase = ConfigPhase::Loaded;

    app.update();
    {
        let state = app.world().resource::<HardwareProfileState>();
        assert!(state.snapshot.gpu.probed);
        assert!(state.auto_config_evaluated);
        assert!(state.applied_on_first_run);
        assert_eq!(state.recommendation.tier, HardwareTier::Software);
    }
    {
        let cvars = &app.world().resource::<CvarStore>().0;
        assert_eq!(cvars.get_str("r_visualPreset"), Some("classic"));
        assert_eq!(cvars.get_i32("r_shadowQuality"), Some(0));
        assert_eq!(
            cvars.get_i32(AUTO_CONFIG_VERSION_CVAR),
            Some(CURRENT_AUTO_CONFIG_VERSION)
        );
    }
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::Classic
    );
    assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Classic);

    // Manual user tweak after first-run auto-config is preserved on subsequent frames.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_shadowQuality", 2)
        .unwrap();
    app.update();
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_i32("r_shadowQuality"),
        Some(2)
    );
}

#[test]
fn parse_proc_meminfo_extracts_total_mib() {
    let sample = "MemTotal:       16384000 kB\nMemFree:         4000000 kB\n";
    assert_eq!(parse_proc_meminfo_mib(sample), Some(16_000));
    assert_eq!(parse_proc_meminfo_mib("MemFree: 100 kB\n"), None);
}

#[test]
fn device_type_debug_label_parsing_round_trips() {
    assert_eq!(
        GpuDeviceType::from_debug_label("DiscreteGpu"),
        GpuDeviceType::DiscreteGpu
    );
    assert_eq!(
        GpuDeviceType::from_debug_label("IntegratedGpu"),
        GpuDeviceType::IntegratedGpu
    );
    assert_eq!(
        GpuDeviceType::from_debug_label("VirtualGpu"),
        GpuDeviceType::VirtualGpu
    );
    assert_eq!(GpuDeviceType::from_debug_label("Cpu"), GpuDeviceType::Cpu);
    assert_eq!(
        GpuDeviceType::from_debug_label("Other"),
        GpuDeviceType::Other
    );
}

#[test]
fn explicit_preset_cli_policy_prevents_first_run_override() {
    let mut app = App::new();
    app.add_plugins(HardwareProfilePlugin)
        .insert_resource(HardwareAutoConfigPolicy {
            explicit_preset_override: true,
            ..Default::default()
        })
        .init_resource::<CvarStore>()
        .init_resource::<ConfigState>()
        .init_resource::<StartupCommands>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<VfxQuality>();

    let _ = app
        .world()
        .resource::<HardwareProbeSlot>()
        .0
        .set(GpuAdapterSnapshot {
            probed: true,
            name: "llvmpipe".to_owned(),
            device_type: GpuDeviceType::Cpu,
            vendor: 0,
            backend: "Vulkan".to_owned(),
            limits: GpuDeviceLimits::default(),
        });
    app.world_mut().resource_mut::<ConfigState>().phase = ConfigPhase::Loaded;

    app.update();
    let state = app.world().resource::<HardwareProfileState>();
    assert!(state.auto_config_evaluated);
    assert!(!state.applied_on_first_run);
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_i32(AUTO_CONFIG_VERSION_CVAR),
        Some(0)
    );

    let startup = StartupCommands {
        lines: vec!["set r_ssao 0".to_owned()],
    };
    assert!(has_user_graphics_overrides(
        &CvarStore::default().0,
        Some(&startup)
    ));
    assert!(!has_user_graphics_overrides(&CvarStore::default().0, None));
}

#[test]
fn hardware_tiers_auto_tune_texture_streaming_and_vram_budget() {
    assert_eq!(HardwareTier::High.auto_texture_vram_budget_mb(), 3072);
    assert_eq!(HardwareTier::Mid.auto_texture_vram_budget_mb(), 512);
    assert_eq!(HardwareTier::Low.auto_texture_vram_budget_mb(), 256);
    assert_eq!(HardwareTier::Software.auto_texture_vram_budget_mb(), 256);

    let high = classify_hardware(&snapshot_with(
        "NVIDIA GeForce RTX 4070",
        GpuDeviceType::DiscreteGpu,
        0x10DE,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits::default(),
    ));
    assert!(high.texture_streaming);
    assert_eq!(high.texture_vram_budget_mb, 0);
    assert_eq!(high.graphics_preset(), GraphicsPreset::EtGold);

    let mid = classify_hardware(&snapshot_with(
        "Intel(R) Iris(R) Xe Graphics",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits::default(),
    ));
    assert!(mid.texture_streaming);
    assert_eq!(mid.texture_vram_budget_mb, 512);
    assert_eq!(mid.graphics_preset(), GraphicsPreset::Custom);

    let low = classify_hardware(&snapshot_with(
        "Intel(R) UHD Graphics 630",
        GpuDeviceType::IntegratedGpu,
        0x8086,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits::default(),
    ));
    assert!(low.texture_streaming);
    assert_eq!(low.texture_vram_budget_mb, 256);
    assert_eq!(low.graphics_preset(), GraphicsPreset::Custom);

    let sw = classify_hardware(&snapshot_with(
        "llvmpipe",
        GpuDeviceType::Cpu,
        0,
        "Vulkan",
        standard_1080p(),
        desktop_host(),
        GpuDeviceLimits::default(),
    ));
    assert!(!sw.texture_streaming);
    assert_eq!(sw.texture_vram_budget_mb, 0);
    assert_eq!(sw.graphics_preset(), GraphicsPreset::Classic);

    // Persisting Mid recommendation writes both streaming cvars with ARCHIVE.
    let mut cvars = CvarStore::default().0;
    apply_recommendation_to_cvars(&mid, &mut cvars);
    assert_eq!(cvars.get_bool("r_textureStreaming"), Some(true));
    assert_eq!(cvars.get_i32("r_textureVramBudgetMb"), Some(512));
    assert!(
        cvars
            .get("r_textureVramBudgetMb")
            .unwrap()
            .flags()
            .contains(CvarFlags::ARCHIVE)
    );
}

#[test]
fn classifies_2012_reference_class_gpus_as_low() {
    let ref_720p = DisplaySnapshot {
        physical_width: 1280,
        physical_height: 720,
        scale_factor: 1.0,
    };
    let ref_2012_host = HostCapacitySnapshot {
        cpu_threads: 4,
        system_memory_mib: Some(4_096),
    };
    let mid_host = HostCapacitySnapshot {
        cpu_threads: 4,
        system_memory_mib: Some(8_192),
    };

    for (name, device_type, vendor, backend) in [
        (
            "NVIDIA GeForce GTX 650",
            GpuDeviceType::DiscreteGpu,
            0x10DE,
            "Vulkan",
        ),
        (
            "NVIDIA GeForce GTX 660",
            GpuDeviceType::DiscreteGpu,
            0x10DE,
            "Vulkan",
        ),
        (
            "NVIDIA GeForce GT 640",
            GpuDeviceType::DiscreteGpu,
            0x10DE,
            "Vulkan",
        ),
        (
            "NVIDIA GeForce 610M",
            GpuDeviceType::DiscreteGpu,
            0x10DE,
            "Vulkan",
        ),
        (
            "AMD Radeon HD 7750",
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
        ),
        (
            "AMD Radeon HD 7700 Series",
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
        ),
        (
            "AMD Radeon HD 7850 (RADV PITCAIRN)",
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
        ),
        (
            "AMD Radeon R9 270",
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
        ),
        (
            "Intel(R) HD Graphics 4400",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Dx12",
        ),
        (
            "Intel(R) HD Graphics 4600",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Dx12",
        ),
        (
            "Mesa Intel(R) HD Graphics 4600 (HSW GT2)",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
        ),
        (
            "Intel(R) Iris(TM) Pro Graphics 5200",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
        ),
    ] {
        for host in [ref_2012_host, mid_host] {
            let snap = snapshot_with(
                name,
                device_type,
                vendor,
                backend,
                ref_720p,
                host,
                GpuDeviceLimits::default(),
            );
            let rec = classify_hardware(&snap);
            assert_eq!(rec.tier, HardwareTier::Low, "2012 GPU: {name}");
        }
    }

    // Even if a driver reports `GpuDeviceType::Other`, 2012 reference GPUs must stay `Low`.
    for (name, vendor, backend) in [
        ("NVIDIA GeForce GTX 650", 0x10DE, "Vulkan"),
        ("AMD Radeon HD 7750", 0x1002, "Vulkan"),
        ("Intel(R) HD Graphics 4600", 0x8086, "Dx12"),
    ] {
        let snap = snapshot_with(
            name,
            GpuDeviceType::Other,
            vendor,
            backend,
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        assert_eq!(
            classify_hardware(&snap).tier,
            HardwareTier::Low,
            "Other GPU: {name}"
        );
    }
}

#[test]
fn primary_backends_exclude_opengl_and_preserve_primary_overrides() {
    assert!(PRIMARY_GPU_BACKENDS.contains(Backends::VULKAN));
    assert!(PRIMARY_GPU_BACKENDS.contains(Backends::DX12));
    assert!(PRIMARY_GPU_BACKENDS.contains(Backends::METAL));
    assert!(!PRIMARY_GPU_BACKENDS.contains(Backends::GL));
    assert!(!PRIMARY_GPU_BACKENDS.contains(Backends::NOOP));

    assert_eq!(resolve_primary_backends(None), PRIMARY_GPU_BACKENDS);
    assert_eq!(
        resolve_primary_backends(Some(Backends::GL)),
        PRIMARY_GPU_BACKENDS
    );
    assert_eq!(
        resolve_primary_backends(Some(Backends::VULKAN | Backends::GL)),
        Backends::VULKAN
    );
    assert_eq!(
        resolve_primary_backends(Some(Backends::DX12)),
        Backends::DX12
    );
    assert_eq!(
        resolve_primary_backends(Some(Backends::METAL)),
        Backends::METAL
    );
}

fn candidate(name: &str, backend: &str, device_type: GpuDeviceType) -> GpuAdapterCandidate {
    GpuAdapterCandidate {
        name: name.to_owned(),
        backend: backend.to_owned(),
        device_type,
        vendor: 0x10DE,
        device: 0x0FC6,
        driver: "test-driver".to_owned(),
        driver_info: "1.0".to_owned(),
        supports_compute_shaders: true,
        max_compute_workgroups_per_dimension: 65535,
        max_compute_invocations_per_workgroup: 256,
        max_storage_buffers_per_shader_stage: 8,
    }
}

#[test]
fn evaluate_gpu_compatibility_enforces_primary_backend_and_compute_shaders() {
    assert_eq!(
        UNSUPPORTED_GPU_DIALOG_TEXT,
        "ETGold needs a graphics card with Vulkan, DirectX 12 or Metal support \
         (roughly 2012 or newer). Your system was not detected as compatible."
    );

    // No adapters at all -> unsupported.
    assert!(matches!(
        evaluate_gpu_compatibility(&[], Some("Unable to find a GPU!")),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoPrimaryBackendAdapter { detail }
        ) if detail == "Unable to find a GPU!"
    ));
    assert!(matches!(
        evaluate_gpu_compatibility(&[], None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoPrimaryBackendAdapter { .. }
        )
    ));

    // OpenGL-only adapter (pre-2012 GPU) -> rejected even if limits are non-zero.
    let gl_only = candidate("NVIDIA GeForce GTX 560", "Gl", GpuDeviceType::DiscreteGpu);
    assert!(matches!(
        evaluate_gpu_compatibility(std::slice::from_ref(&gl_only), None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoPrimaryBackendAdapter { .. }
        )
    ));

    // Primary backend missing compute flag or compute/storage limits -> rejected.
    let mut no_compute_flag = candidate("Legacy Vulkan GPU", "Vulkan", GpuDeviceType::DiscreteGpu);
    no_compute_flag.supports_compute_shaders = false;
    assert!(matches!(
        evaluate_gpu_compatibility(&[no_compute_flag], None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoComputeShaderSupport { .. }
        )
    ));

    let mut zero_workgroups = candidate("Legacy DX12 GPU", "Dx12", GpuDeviceType::IntegratedGpu);
    zero_workgroups.max_compute_workgroups_per_dimension = 0;
    assert!(matches!(
        evaluate_gpu_compatibility(&[zero_workgroups], None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoComputeShaderSupport { .. }
        )
    ));

    let mut zero_invocations = candidate("Legacy Metal GPU", "Metal", GpuDeviceType::IntegratedGpu);
    zero_invocations.max_compute_invocations_per_workgroup = 0;
    assert!(matches!(
        evaluate_gpu_compatibility(&[zero_invocations], None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoComputeShaderSupport { .. }
        )
    ));

    let mut zero_storage = candidate("No Storage Buffers", "Vulkan", GpuDeviceType::DiscreteGpu);
    zero_storage.max_storage_buffers_per_shader_stage = 0;
    assert!(matches!(
        evaluate_gpu_compatibility(&[zero_storage], None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoComputeShaderSupport { .. }
        )
    ));

    // 2012 baseline hardware GPUs pass.
    for ok in [
        candidate(
            "NVIDIA GeForce GTX 650",
            "Vulkan",
            GpuDeviceType::DiscreteGpu,
        ),
        candidate("AMD Radeon HD 7750", "Vulkan", GpuDeviceType::DiscreteGpu),
        candidate(
            "Intel(R) HD Graphics 4600",
            "Dx12",
            GpuDeviceType::IntegratedGpu,
        ),
        candidate("Apple M1", "Metal", GpuDeviceType::IntegratedGpu),
    ] {
        assert_eq!(
            evaluate_gpu_compatibility(std::slice::from_ref(&ok), None),
            GpuCompatibilityDecision::Compatible(Box::new(ok))
        );
    }

    // CPU software rasterizers (WARP / llvmpipe) are rejected by default, allowed only with
    // explicit software opt-in (`ETGOLD_ALLOW_SOFTWARE_GPU=1`).
    let llvmpipe = candidate(
        "llvmpipe (LLVM 20.1.2, 256 bits)",
        "Vulkan",
        GpuDeviceType::Cpu,
    );
    assert!(matches!(
        evaluate_gpu_compatibility(std::slice::from_ref(&llvmpipe), None),
        GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::SoftwareRasterizerOnly { .. }
        )
    ));
    assert_eq!(
        evaluate_gpu_compatibility_with_policy(std::slice::from_ref(&llvmpipe), None, true),
        GpuCompatibilityDecision::Compatible(Box::new(llvmpipe))
    );

    // Mixed list picks the compatible primary-backend adapter over an OpenGL adapter.
    let gtx650 = candidate(
        "NVIDIA GeForce GTX 650",
        "Vulkan",
        GpuDeviceType::DiscreteGpu,
    );
    assert_eq!(
        evaluate_gpu_compatibility(&[gl_only, gtx650.clone()], None),
        GpuCompatibilityDecision::Compatible(Box::new(gtx650))
    );
}

#[test]
fn vram_headroom_classifies_ok_low_and_critical_thresholds() {
    // 24 GiB card with plenty of free VRAM.
    assert_eq!(
        evaluate_vram_headroom(VramBudgetSnapshot {
            total_mb: 24576,
            free_mb: 16384,
        }),
        VramHeadroomDecision::Ok
    );
    // 24 GiB card mostly occupied by another GPU app (~2 GiB free) warns preemptively.
    assert_eq!(
        evaluate_vram_headroom(VramBudgetSnapshot {
            total_mb: 24576,
            free_mb: 2017,
        }),
        VramHeadroomDecision::Low
    );
    // 1 GiB 2012 reference card with ~900 MiB free stays Ok, only warning when tight.
    assert_eq!(
        evaluate_vram_headroom(VramBudgetSnapshot {
            total_mb: 1024,
            free_mb: 900,
        }),
        VramHeadroomDecision::Ok
    );
    assert_eq!(
        evaluate_vram_headroom(VramBudgetSnapshot {
            total_mb: 1024,
            free_mb: 640,
        }),
        VramHeadroomDecision::Low
    );
    // Below 512 MiB free triggers the critical startup error gate.
    assert_eq!(
        evaluate_vram_headroom(VramBudgetSnapshot {
            total_mb: 24576,
            free_mb: 256,
        }),
        VramHeadroomDecision::Critical
    );
}

#[test]
fn parse_nvidia_smi_vram_csv_matches_adapter_or_single_gpu() {
    let single = "NVIDIA GeForce RTX 3090, 24576, 2034\n";
    assert_eq!(
        parse_nvidia_smi_vram_csv(single, "NVIDIA GeForce RTX 3090"),
        Some(VramBudgetSnapshot {
            total_mb: 24576,
            free_mb: 2034,
        })
    );
    assert_eq!(
        parse_nvidia_smi_vram_csv(single, "Unknown Adapter"),
        Some(VramBudgetSnapshot {
            total_mb: 24576,
            free_mb: 2034,
        })
    );

    let multi = "\
NVIDIA GeForce RTX 3090, 24576, 2034
NVIDIA GeForce RTX 4060, 8192, 7600
";
    assert_eq!(
        parse_nvidia_smi_vram_csv(multi, "NVIDIA GeForce RTX 4060"),
        Some(VramBudgetSnapshot {
            total_mb: 8192,
            free_mb: 7600,
        })
    );
    assert_eq!(parse_nvidia_smi_vram_csv(multi, "Unrelated GPU"), None);
    assert_eq!(parse_nvidia_smi_vram_csv("", "RTX 3090"), None);
}
