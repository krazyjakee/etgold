use super::display::*;
use super::*;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets, VrrBypassReason,
    VrrTelemetry,
};
use bevy::window::{MonitorSelection, VideoModeSelection, WindowMode, WindowPosition};
use std::num::NonZeroU32;

#[test]
fn vsync_at_or_below_the_cap_skips_the_cpu_wait() {
    let interval = |r_maxfps, mode, refresh| {
        render_target_interval_us(r_maxfps, -1, -1, true, false, mode, refresh, false)
    };
    let hz60 = Some(60_000);
    // VSync at 60 Hz already holds frames at or below the cap: no CPU wait.
    assert_eq!(interval(125, PresentMode::Fifo, hz60), 0);
    assert_eq!(interval(60, PresentMode::Fifo, hz60), 0);
    assert_eq!(interval(60, PresentMode::AutoVsync, Some(59_940)), 0);
    assert_eq!(interval(60, PresentMode::FifoRelaxed, hz60), 0);
    // A faster display than the cap still needs the wait.
    assert_eq!(interval(125, PresentMode::Fifo, Some(144_000)), 8_000);
    assert_eq!(interval(30, PresentMode::Fifo, hz60), 33_333);
    // No VSync, or an unknown refresh rate: the cap stays.
    assert_eq!(interval(125, PresentMode::AutoNoVsync, hz60), 8_000);
    assert_eq!(interval(125, PresentMode::Immediate, hz60), 8_000);
    assert_eq!(interval(125, PresentMode::Fifo, None), 8_000);
    assert_eq!(interval(125, PresentMode::Fifo, Some(0)), 8_000);
}

#[test]
fn auto_follows_refresh_and_allows_vrr_headroom() {
    let interval = |refresh, mode, vrr| {
        render_target_interval_us(AUTO_FPS, -1, -1, true, false, mode, refresh, vrr)
    };
    let mode = PresentMode::AutoNoVsync;
    for missing in [None, Some(0), Some(999)] {
        assert_eq!(interval(missing, mode, false), 16_667);
        assert_eq!(interval(missing, PresentMode::Fifo, false), 0);
    }
    assert_eq!(interval(Some(59_940), mode, false), 16_684);
    assert_eq!(interval(Some(120_000), mode, false), 8_334);
    assert_eq!(interval(Some(144_000), PresentMode::Fifo, false), 0);
    assert_eq!(
        interval(Some(144_000), PresentMode::AutoVsync, true),
        1_000_000 / 141
    );

    let background = |refresh, minimized| {
        render_target_interval_us(
            AUTO_FPS,
            -1,
            -1,
            false,
            minimized,
            mode,
            Some(refresh),
            false,
        )
    };
    assert_eq!(background(30_000, false), 33_334);
    assert_eq!(background(144_000, false), 16_667);
    assert_eq!(background(144_000, true), 100_000);
    assert_eq!(background(5_000, true), 200_000);
}

#[test]
fn auto_skips_visible_warmup_and_benchmarks_without_changing_settings() {
    // Inspect requests before extraction so the test does not need to sleep or run a renderer.
    let mut app = App::new();
    let mut store = CvarStore::default();
    crate::input::cvars::register_input_cvars(&mut store.0);
    app.add_plugins(bevy::time::TimePlugin)
        .add_message::<WindowOccluded>()
        .insert_resource(store)
        .init_resource::<FramePacer>()
        .init_resource::<PipelineWarmupState>()
        .init_resource::<RenderPaceBridge>()
        .add_systems(Last, prepare_render_pace_system);
    let interval = |app: &mut App| {
        app.update();
        let state = lock(&app.world().resource::<RenderPaceBridge>().0);
        let Some(RenderPaceRequest::Pace { target_us, .. }) = state.request else {
            panic!("expected a frame pacing request");
        };
        target_us
    };
    assert_eq!(interval(&mut app), 16_667);
    assert_eq!(
        app.world().resource::<FramePacer>().auto_cap_fps(),
        Some(60)
    );
    app.world_mut()
        .resource_mut::<PipelineWarmupState>()
        .set_map_proxies_active_for_test(true);
    assert_eq!(interval(&mut app), 0);
    app.world_mut()
        .resource_mut::<PipelineWarmupState>()
        .set_map_proxies_active_for_test(false);
    assert_eq!(interval(&mut app), 16_667);

    app.insert_resource(DemoPlayback {
        timedemo: Some(crate::demo_play::player::TimedemoStats::new(
            std::time::Instant::now(),
        )),
        ..Default::default()
    });
    assert_eq!(interval(&mut app), 0);
    app.world_mut().remove_resource::<DemoPlayback>();

    app.insert_resource(State::new(UiScreen::MainMenu));
    app.insert_resource(FrameBenchmark);
    assert_eq!(interval(&mut app), 0);
    assert_eq!(
        app.world().resource::<CvarStore>().0.get_i32("r_maxfps"),
        Some(AUTO_FPS)
    );
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_maxfps", 125)
        .unwrap();
    assert_eq!(interval(&mut app), 8_000);
}

#[test]
fn match_monitor_preserves_fractional_rates_and_yields_to_vsync() {
    let interval = |refresh, mode, vrr| {
        render_target_interval_us(MATCH_MONITOR, -1, -1, true, false, mode, refresh, vrr)
    };
    let mode = PresentMode::AutoNoVsync;
    assert_eq!(interval(Some(59_940), mode, false), 16_684);
    assert_eq!(interval(Some(60_000), mode, false), 16_667);
    assert_eq!(interval(Some(360_000), mode, false), 2_778);
    assert_eq!(interval(None, mode, false), 0);
    assert_eq!(interval(Some(0), mode, false), 0);
    assert_eq!(interval(Some(144_000), PresentMode::Fifo, false), 0);
    assert_eq!(interval(Some(144_000), PresentMode::AutoVsync, true), 0);
    assert_eq!(
        vrr_target_fps(Some(144_000), MATCH_MONITOR, true),
        (None, VrrBypassReason::ExplicitMaxFps)
    );
    // Unlimited still means no CPU cap even when the refresh rate is known.
    assert_eq!(
        render_target_interval_us(0, -1, -1, true, false, mode, Some(144_000), false),
        0
    );
}

#[test]
fn match_monitor_respects_background_caps() {
    let interval = |unfocused, minimized| {
        render_target_interval_us(
            MATCH_MONITOR,
            unfocused,
            -1,
            false,
            minimized,
            PresentMode::AutoNoVsync,
            Some(144_000),
            false,
        )
    };
    assert_eq!(interval(-1, false), 16_666);
    assert_eq!(interval(30, false), 33_333);
    assert_eq!(interval(0, false), 6_945);
    assert_eq!(interval(-1, true), 100_000);
}

#[test]
fn idle_front_end_paces_to_the_display_refresh_rate() {
    // Unknown or implausible refresh rates fall back to 60 fps.
    assert_eq!(front_end_interval_us(None), 16_666);
    assert_eq!(front_end_interval_us(Some(0)), 16_666);
    assert_eq!(front_end_interval_us(Some(30_000)), 16_666);
    assert_eq!(front_end_interval_us(Some(60_000)), 16_666);
    assert_eq!(front_end_interval_us(Some(59_940)), 16_666);
    assert_eq!(front_end_interval_us(Some(144_000)), 6_944);
    // Very fast panels stop at 240 fps.
    assert_eq!(front_end_interval_us(Some(480_000)), 4_166);
}

#[test]
fn limiter_owns_unfocused_pacing() {
    // Without this an unfocused window runs Bevy's 60 Hz low-power loop whatever
    // `com_maxfpsUnfocused` says (measured: every unfocused benchmark sat at 16.7 ms).
    use bevy::winit::{UpdateMode, WinitSettings};
    let mut app = App::new();
    app.add_plugins(FramePacingPlugin);
    let settings = app.world().resource::<WinitSettings>();
    assert_eq!(settings.focused_mode, UpdateMode::Continuous);
    assert_eq!(settings.unfocused_mode, UpdateMode::Continuous);
}

#[test]
fn swap_interval_maps_to_present_mode() {
    assert_eq!(present_mode_for_swap_interval(0), PresentMode::AutoNoVsync);
    assert_eq!(present_mode_for_swap_interval(1), PresentMode::Fifo);
    assert_eq!(present_mode_for_swap_interval(2), PresentMode::Fifo);
    assert_eq!(present_mode_for_swap_interval(-1), PresentMode::AutoVsync);
}

#[test]
fn decoupled_render_pacing_and_tick_interval() {
    assert_eq!(tick_interval_msec(125), 8);
    assert_eq!(tick_interval_msec(333), 3);
    assert_eq!(tick_interval_msec(0), 1);

    // Focused uncapped (`r_maxfps 0`): 0 us target (no CPU sleep / no 1 ms quantization).
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoNoVsync,
            None,
            false
        ),
        0
    );
    // Focused capped at 240 FPS: exact microsecond interval (~4166 us).
    assert_eq!(
        render_target_interval_us(
            240,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoNoVsync,
            None,
            false
        ),
        4_166
    );
    // VSync at 60 Hz skips CPU sleep when `r_maxfps 144` is faster than refresh.
    assert_eq!(
        render_target_interval_us(
            144,
            -1,
            -1,
            true,
            false,
            PresentMode::Fifo,
            Some(60_000),
            false
        ),
        0
    );
    // Unfocused with `r_maxfps 0` and `com_maxfpsUnfocused -1` defaults to 60 FPS; `0` stays
    // uncapped.
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            false,
            false,
            PresentMode::AutoNoVsync,
            None,
            false
        ),
        16_666
    );
    assert_eq!(
        render_target_interval_us(
            0,
            0,
            -1,
            false,
            false,
            PresentMode::AutoNoVsync,
            None,
            false
        ),
        0
    );
    // Minimized defaults to 10 FPS (100_000 us).
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            false,
            true,
            PresentMode::AutoNoVsync,
            None,
            false
        ),
        100_000
    );
}

#[test]
fn vrr_target_fps_computes_headroom_and_bypass_reasons() {
    assert_eq!(
        vrr_target_fps(Some(144_000), 0, true),
        (Some(141), VrrBypassReason::Disabled)
    );
    assert_eq!(
        vrr_target_fps(Some(143_856), 0, true),
        (Some(141), VrrBypassReason::Disabled)
    );
    assert_eq!(
        vrr_target_fps(Some(165_000), 0, true),
        (Some(162), VrrBypassReason::Disabled)
    );
    assert_eq!(
        vrr_target_fps(Some(240_000), 0, true),
        (Some(237), VrrBypassReason::Disabled)
    );
    assert_eq!(
        vrr_target_fps(Some(360_000), 0, true),
        (Some(357), VrrBypassReason::Disabled)
    );
    // 60 Hz and lower displays bypass cleanly without imposing an unintended cap.
    assert_eq!(
        vrr_target_fps(Some(60_000), 0, true),
        (None, VrrBypassReason::LowRefreshRate)
    );
    assert_eq!(
        vrr_target_fps(Some(59_940), 0, true),
        (None, VrrBypassReason::LowRefreshRate)
    );
    // Missing or zero monitor refresh metadata bypasses cleanly (headless / Xwayland).
    assert_eq!(
        vrr_target_fps(None, 0, true),
        (None, VrrBypassReason::NoMonitorMetadata)
    );
    assert_eq!(
        vrr_target_fps(Some(0), 0, true),
        (None, VrrBypassReason::NoMonitorMetadata)
    );
    // Explicit `r_maxfps > 0` takes precedence over the automatic VRR cap.
    assert_eq!(
        vrr_target_fps(Some(240_000), 125, true),
        (None, VrrBypassReason::ExplicitMaxFps)
    );
    // Disabled VRR returns `Disabled`.
    assert_eq!(
        vrr_target_fps(Some(144_000), 0, false),
        (None, VrrBypassReason::Disabled)
    );
}

#[test]
fn vrr_render_interval_is_not_zeroed_by_vsync() {
    // 144 Hz -> 141 FPS (~7092 us), preserved under AutoVsync, Fifo, and FifoRelaxed.
    for mode in [
        PresentMode::AutoVsync,
        PresentMode::Fifo,
        PresentMode::FifoRelaxed,
    ] {
        assert_eq!(
            render_target_interval_us(0, -1, -1, true, false, mode, Some(144_000), true,),
            1_000_000 / 141
        );
    }
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoVsync,
            Some(240_000),
            true,
        ),
        1_000_000 / 237
    );
    // Disabled VRR or 60 Hz display stays uncapped (0 us) when `r_maxfps == 0`.
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoVsync,
            Some(144_000),
            false,
        ),
        0
    );
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoVsync,
            Some(60_000),
            true,
        ),
        0
    );
    // Explicit `r_maxfps > 0` takes precedence over VRR cap.
    assert_eq!(
        render_target_interval_us(
            125,
            -1,
            -1,
            true,
            false,
            PresentMode::AutoVsync,
            Some(240_000),
            true,
        ),
        8_000
    );
    // Unfocused / minimized caps and physics `tick_interval_msec` remain untouched.
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            false,
            false,
            PresentMode::AutoVsync,
            Some(144_000),
            true,
        ),
        16_666
    );
    assert_eq!(
        render_target_interval_us(
            0,
            -1,
            -1,
            false,
            true,
            PresentMode::AutoVsync,
            Some(144_000),
            true,
        ),
        100_000
    );
    assert_eq!(tick_interval_msec(125), 8);
}

#[test]
fn active_monitor_resolution_tracks_window_across_multimonitor_layout() {
    let mut world = World::new();
    let primary_entity = world.spawn_empty().id();
    let secondary_entity = world.spawn_empty().id();
    let monitors = [
        MonitorSnapshot {
            entity: primary_entity,
            position: IVec2::new(0, 0),
            size: UVec2::new(1920, 1080),
            refresh_millihertz: Some(240_000),
            is_primary: true,
        },
        MonitorSnapshot {
            entity: secondary_entity,
            position: IVec2::new(1920, 0),
            size: UVec2::new(2560, 1440),
            refresh_millihertz: Some(144_000),
            is_primary: false,
        },
    ];

    // Window residing on the 144 Hz secondary monitor resolves 144 Hz, not 240 Hz primary.
    let interval = |win: &Window| {
        let refresh = resolve_active_monitor_refresh_millihertz(Some(win), None, &monitors);
        let cap = |fps| {
            render_target_interval_us(
                fps,
                -1,
                -1,
                true,
                false,
                PresentMode::AutoNoVsync,
                refresh,
                false,
            )
        };
        assert_eq!(cap(AUTO_FPS), cap(MATCH_MONITOR));
        cap(AUTO_FPS)
    };
    let mut win = Window::default();
    win.resolution.set_physical_resolution(1280, 720);
    win.position = WindowPosition::At(IVec2::new(2100, 120));
    assert_eq!(interval(&win), 6_945);
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
        Some(144_000)
    );

    // Moving back onto the 240 Hz primary resolves 240 Hz.
    win.position = WindowPosition::At(IVec2::new(100, 80));
    assert_eq!(interval(&win), 4_167);
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
        Some(240_000)
    );

    // Borderless fullscreen on an explicit monitor entity resolves that monitor's rate.
    win.mode = WindowMode::BorderlessFullscreen(MonitorSelection::Entity(secondary_entity));
    win.position = WindowPosition::Automatic;
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
        Some(144_000)
    );

    // Exclusive fullscreen with an explicit video mode uses the video mode's refresh rate.
    let vm_120 = bevy::window::VideoMode {
        physical_size: UVec2::new(1920, 1080),
        bit_depth: 32,
        refresh_rate_millihertz: 120_000,
    };
    win.mode = WindowMode::Fullscreen(
        MonitorSelection::Entity(primary_entity),
        VideoModeSelection::Specific(vm_120),
    );
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
        Some(120_000)
    );

    // Wayland / Automatic position falls back to `OnMonitor`, then `PrimaryMonitor`.
    win.mode = WindowMode::Windowed;
    win.position = WindowPosition::Automatic;
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), Some(secondary_entity), &monitors,),
        Some(144_000)
    );
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &monitors),
        Some(240_000)
    );

    // Single-monitor fallback when monitor positions/sizes are unavailable.
    let single = [MonitorSnapshot {
        entity: secondary_entity,
        position: IVec2::ZERO,
        size: UVec2::ZERO,
        refresh_millihertz: Some(165_000),
        is_primary: false,
    }];
    assert_eq!(
        resolve_active_monitor_refresh_millihertz(Some(&win), None, &single),
        Some(165_000)
    );
}

#[test]
fn vrr_swapchain_diff_only_and_restores_defaults_on_disable_or_classic() {
    #[derive(Resource, Default)]
    struct ChangeCounts {
        window: usize,
        runtime: usize,
    }

    fn record_changes(
        windows: Query<Ref<Window>, With<PrimaryWindow>>,
        runtime: Res<VisualLabRuntimeAssets>,
        mut counts: ResMut<ChangeCounts>,
    ) {
        counts.window += windows.iter().filter(|w| w.is_changed()).count();
        if runtime.is_changed() {
            counts.runtime += 1;
        }
    }

    let mut app = App::new();
    let mut store = CvarStore::default();
    let _ = store
        .0
        .register("r_swapInterval", "0", etgold_cvar::CvarFlags::ARCHIVE);
    let _ = store
        .0
        .register("r_maxfps", "0", etgold_cvar::CvarFlags::ARCHIVE);
    app.insert_resource(store)
        .insert_resource(VisualLabConfig::default())
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .insert_resource(LoadedMapAssets {
            map_name: Some("maps/oasis.bsp".to_owned()),
            ..Default::default()
        })
        .init_resource::<CachedEffectiveVisualLab>()
        .init_resource::<VisualLabRuntimeAssets>()
        .init_resource::<ChangeCounts>()
        .add_systems(
            Update,
            crate::render::visual_lab::refresh_effective_visual_lab_system,
        )
        .add_systems(
            PostUpdate,
            (apply_swap_interval_system, record_changes).chain(),
        );

    // Primary 240 Hz monitor + secondary 144 Hz monitor where the window lives.
    app.world_mut().spawn((
        Monitor {
            name: Some("Primary240".to_owned()),
            physical_width: 1920,
            physical_height: 1080,
            physical_position: IVec2::new(0, 0),
            refresh_rate_millihertz: Some(240_000),
            scale_factor: 1.0,
            video_modes: Vec::new(),
        },
        PrimaryMonitor,
    ));
    app.world_mut().spawn(Monitor {
        name: Some("Secondary144".to_owned()),
        physical_width: 2560,
        physical_height: 1440,
        physical_position: IVec2::new(1920, 0),
        refresh_rate_millihertz: Some(144_000),
        scale_factor: 1.0,
        video_modes: Vec::new(),
    });

    let mut initial_win = Window {
        present_mode: PresentMode::AutoNoVsync,
        position: WindowPosition::At(IVec2::new(2040, 100)),
        ..Default::default()
    };
    initial_win.resolution.set_physical_resolution(1280, 720);
    let win = app.world_mut().spawn((initial_win, PrimaryWindow)).id();

    // Startup frame (VRR off): window keeps AutoNoVsync / platform latency, telemetry records 144 Hz off.
    app.update();
    let w = app.world().get::<Window>(win).unwrap();
    assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
    assert_eq!(w.desired_maximum_frame_latency, DEFAULT_FRAME_LATENCY);
    assert_eq!(
        app.world().resource::<VisualLabRuntimeAssets>().vrr_status,
        VrrTelemetry {
            active: false,
            refresh_hz: 144,
            target_fps: 0,
            present_mode: PresentMode::AutoNoVsync,
            bypass_reason: VrrBypassReason::Disabled,
        }
    );

    // Steady frames must incur zero Window or VisualLabRuntimeAssets mutation.
    *app.world_mut().resource_mut::<ChangeCounts>() = ChangeCounts::default();
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().resource::<ChangeCounts>().window, 0);
    assert_eq!(app.world().resource::<ChangeCounts>().runtime, 0);

    // Enable Visual Lab VRR -> switches to AutoVsync + max latency 1 + 141 FPS telemetry.
    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.vrr = true;
    }
    app.update();
    let w = app.world().get::<Window>(win).unwrap();
    assert_eq!(w.present_mode, PresentMode::AutoVsync);
    assert_eq!(w.desired_maximum_frame_latency, NonZeroU32::new(1));
    assert_eq!(app.world().resource::<ChangeCounts>().window, 1);
    assert_eq!(app.world().resource::<ChangeCounts>().runtime, 1);
    assert_eq!(
        app.world().resource::<VisualLabRuntimeAssets>().vrr_status,
        VrrTelemetry {
            active: true,
            refresh_hz: 144,
            target_fps: 141,
            present_mode: PresentMode::AutoVsync,
            bypass_reason: VrrBypassReason::Disabled,
        }
    );

    // Steady frames while VRR is active: zero Window or RuntimeAssets churn.
    *app.world_mut().resource_mut::<ChangeCounts>() = ChangeCounts::default();
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().resource::<ChangeCounts>().window, 0);
    assert_eq!(app.world().resource::<ChangeCounts>().runtime, 0);

    // Classic preset bypasses VRR and restores default swapchain latency & present mode.
    app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
    app.update();
    let w = app.world().get::<Window>(win).unwrap();
    assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
    assert_eq!(w.desired_maximum_frame_latency, DEFAULT_FRAME_LATENCY);
    assert!(
        !app.world()
            .resource::<VisualLabRuntimeAssets>()
            .vrr_status
            .active
    );

    // Return to Enhanced, then opt out current map via `r_expDisabledMaps` -> bypassed cleanly.
    app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::EtGold;
    app.update();
    assert_eq!(
        app.world()
            .get::<Window>(win)
            .unwrap()
            .desired_maximum_frame_latency,
        NonZeroU32::new(1)
    );
    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .disabled_maps = "oasis".to_owned();
    app.update();
    let w = app.world().get::<Window>(win).unwrap();
    assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
    assert_eq!(w.desired_maximum_frame_latency, DEFAULT_FRAME_LATENCY);

    // Clear disabled_maps, then turn `r_expVrr` off -> restores defaults cleanly.
    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .disabled_maps
        .clear();
    app.update();
    assert_eq!(
        app.world().get::<Window>(win).unwrap().present_mode,
        PresentMode::AutoVsync
    );
    app.world_mut().resource_mut::<VisualLabConfig>().vrr = false;
    app.update();
    let w = app.world().get::<Window>(win).unwrap();
    assert_eq!(w.present_mode, PresentMode::AutoNoVsync);
    assert_eq!(w.desired_maximum_frame_latency, DEFAULT_FRAME_LATENCY);
    assert!(
        !app.world()
            .resource::<VisualLabRuntimeAssets>()
            .vrr_status
            .active
    );
}

#[test]
fn pipelined_cap_waits_after_extraction_and_before_next_update() {
    use bevy::app::SubApp;
    let mut app = App::new();
    app.add_plugins(bevy::time::TimePlugin)
        .add_message::<WindowOccluded>();
    let mut extract = SubApp::new();
    extract.set_extract(|main, _| {
        let state = lock(&main.resource::<RenderPaceBridge>().0);
        // A request must still be pending when the frame reaches extraction.
        assert!(state.request.is_some());
        assert!(state.result.is_none());
    });
    app.insert_sub_app(RenderExtractApp, extract);
    app.add_plugins(FramePacingPlugin);
    for _ in 0..2 {
        app.update();
        let state = lock(&app.world().resource::<RenderPaceBridge>().0);
        assert!(state.request.is_none());
        assert!(state.result.is_some());
    }
}
