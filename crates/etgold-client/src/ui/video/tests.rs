use super::*;

fn monitor() -> MonitorTarget {
    MonitorTarget {
        selection: MonitorSelection::Index(0),
        origin: IVec2::new(1920, 0),
        desktop: Some((2560, 1440)),
        video_modes: vec![VideoMode {
            physical_size: UVec2::new(1024, 768),
            bit_depth: 32,
            refresh_rate_millihertz: 60_000,
        }],
    }
}

fn settings(text: &str) -> VideoSettings {
    let mut reg = CvarRegistry::new();
    register_video_cvars(&mut reg);
    for cmd in etgold_cvar::parse_cfg(text) {
        if let etgold_cvar::ConfigCommand::SetA { name, value }
        | etgold_cvar::ConfigCommand::Set { name, value } = cmd
        {
            reg.set(&name, &value).unwrap();
        }
    }
    // Startup applies the latched config values.
    apply_latched_video_cvars(&mut reg);
    VideoSettings::from_cvars(&reg)
}

#[test]
fn r_mode_table_resolves_resolutions() {
    assert_eq!(mode_resolution(3, (1, 1), None), (640, 480));
    assert_eq!(mode_resolution(16, (1, 1), None), (1920, 1080));
    assert_eq!(mode_resolution(20, (1, 1), None), (3840, 2160));
    assert_eq!(mode_resolution(99, (1, 1), None), FALLBACK_RESOLUTION);
    assert_eq!(mode_resolution(-1, (1600, 900), None), (1600, 900));
    assert_eq!(mode_resolution(-1, (10, 10), None), (320, 240));
    assert_eq!(
        mode_resolution(-2, (1280, 720), Some((2560, 1440))),
        (2560, 1440)
    );
    assert_eq!(mode_resolution(-2, (1280, 720), None), (1280, 720));
    assert_eq!(mode_label(6), "Mode 6: 1024x768");
}

#[test]
fn noborder_always_uses_borderless_fullscreen() {
    let settings = |text: &str| settings(&format!("seta r_fullscreen 0\n{text}"));
    let plan = plan_window(&settings("seta r_mode -2\nseta r_noborder 1\n"), &monitor());
    assert_eq!(
        plan.mode,
        WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
    );
    assert!(!plan.decorations);
    assert_eq!(plan.size, None);
    assert_eq!(plan.position, WindowPosition::At(IVec2::new(1920, 0)));

    // Matching the desktop resolution via a numbered mode with `r_noborder 1` uses
    // borderless fullscreen.
    let plan = plan_window(&settings("seta r_mode 18\nseta r_noborder 1\n"), &monitor());
    assert_eq!(
        plan.mode,
        WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
    );
    assert_eq!(plan.size, None);

    // Smaller configured resolutions still promote to borderless fullscreen whenever
    // borderless mode (`r_noborder 1`) is enabled; only explicit windowed mode stays windowed.
    let plan = plan_window(
        &settings(
            "seta r_mode -1\nseta r_customwidth 1280\nseta r_customheight 720\nseta r_noborder 1\n",
        ),
        &monitor(),
    );
    assert_eq!(
        plan.mode,
        WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
    );
    assert!(!plan.decorations);
    assert_eq!(plan.size, None);

    // Explicitly windowed mode (`r_fullscreen 0`, `r_noborder 0`) uses a decorated window.
    let plan = plan_window(
        &settings(
            "seta r_mode -1\nseta r_customwidth 1280\nseta r_customheight 720\nseta r_noborder 0\n",
        ),
        &monitor(),
    );
    assert_eq!(plan.mode, WindowMode::Windowed);
    assert!(plan.decorations);
    assert_eq!(plan.size, Some((1280, 720)));
}

#[test]
fn r_display_refresh_picks_the_fullscreen_refresh_rate() {
    let mut target = monitor();
    target.video_modes = [60_000, 143_856, 120_000]
        .into_iter()
        .map(|refresh_rate_millihertz| VideoMode {
            physical_size: UVec2::new(1024, 768),
            bit_depth: 32,
            refresh_rate_millihertz,
        })
        .collect();
    let rate = |text: &str| match plan_window(&settings(text), &target).mode {
        WindowMode::Fullscreen(_, VideoModeSelection::Specific(vm)) => vm.refresh_rate_millihertz,
        other => panic!("expected exclusive fullscreen, got {other:?}"),
    };
    let base = "seta r_mode 6\nseta r_fullscreen 1\n";
    assert_eq!(rate(base), 143_856, "0 = highest");
    assert_eq!(rate(&format!("{base}set r_displayRefresh 120\n")), 120_000);
    assert_eq!(rate(&format!("{base}set r_displayRefresh 144\n")), 143_856);
    assert_eq!(
        rate(&format!("{base}set r_displayRefresh 75\n")),
        143_856,
        "an unavailable rate falls back to the highest"
    );
    let mut reg = CvarRegistry::new();
    register_video_cvars(&mut reg);
    let flags = reg.get("r_displayRefresh").unwrap().flags();
    assert!(flags.contains(CvarFlags::LATCH) && !flags.contains(CvarFlags::ARCHIVE));
    let _ = reg.set("r_displayRefresh", "9999");
    apply_latched_video_cvars(&mut reg);
    assert_eq!(VideoSettings::from_cvars(&reg).display_refresh, 480);
}

#[test]
fn fullscreen_and_windowed_plans() {
    let defaults = settings("");
    assert!(defaults.fullscreen);
    assert_eq!(defaults.mode, -2);
    let plan = plan_window(&defaults, &monitor());
    assert_eq!(
        plan.mode,
        WindowMode::BorderlessFullscreen(MonitorSelection::Index(0))
    );
    let plan = plan_window(
        &settings("seta r_mode 6\nseta r_fullscreen 1\n"),
        &monitor(),
    );
    assert!(
        matches!(plan.mode, WindowMode::Fullscreen(_, VideoModeSelection::Specific(m)) if m.physical_size == UVec2::new(1024, 768))
    );
    let plan = plan_window(
        &settings("seta r_fullscreen 0\nseta r_mode 3\nseta r_windowLocation \"1,100,50\"\n"),
        &monitor(),
    );
    assert_eq!(plan.size, Some((640, 480)));
    assert!(plan.decorations);
    assert_eq!(plan.position, WindowPosition::At(IVec2::new(100, 50)));
    let plan = plan_window(
        &settings("seta r_fullscreen 0\nseta r_mode -1\n"),
        &monitor(),
    );
    assert_eq!(plan.size, Some((1280, 720)));
    assert_eq!(
        plan.position,
        WindowPosition::Centered(MonitorSelection::Index(0))
    );
    assert_eq!(parse_window_location("2,-1,-1"), (2, -1, -1));
    assert_eq!(parse_window_location("garbage"), (0, -1, -1));
    assert_eq!(
        order_monitors(vec![
            (1, IVec2::new(0, 0), false),
            (2, IVec2::new(-1920, 0), true),
            (3, IVec2::new(-1920, 0), false)
        ]),
        vec![2, 3, 1]
    );
}

#[test]
fn unconfirmed_change_reverts_after_timeout() {
    let mut reg = CvarRegistry::new();
    register_video_cvars(&mut reg);
    let mut state = VideoState::default();
    let previous = snapshot_video_cvars(&reg);
    reg.set("r_mode", "6").unwrap();
    assert_eq!(
        reg.get_i32("r_mode"),
        Some(-2),
        "CVAR_LATCH until vid_restart"
    );
    state.begin_change(&mut reg, previous, 10.0);
    assert_eq!(
        reg.get_i32("r_mode"),
        Some(6),
        "the menu apply is a vid_restart"
    );
    assert!(state.restart_requested && state.pending.is_some());
    state.restart_requested = false;
    assert!(!state.tick(&mut reg, 10.0 + CONFIRM_SECONDS - 1.0));
    assert_eq!(reg.get_i32("r_mode"), Some(6));
    assert!(state.tick(&mut reg, 10.0 + CONFIRM_SECONDS));
    assert_eq!(reg.get_i32("r_mode"), Some(-2), "reverted");
    assert!(state.restart_requested);

    // Confirmed changes stay.
    let previous = snapshot_video_cvars(&reg);
    reg.set("r_mode", "16").unwrap();
    state.begin_change(&mut reg, previous, 0.0);
    state.confirm();
    assert!(!state.tick(&mut reg, 100.0));
    assert_eq!(reg.get_i32("r_mode"), Some(16));
}

#[test]
fn r_scale_preserves_native_window_dpi_and_emits_vid_restart_event() {
    assert_eq!(scale_factor_override_for(1.0, 1.0), None);
    assert_eq!(scale_factor_override_for(2.0, 1.5), Some(3.0));
    assert_eq!(scale_factor_override_for(1.0, 0.5), Some(0.5));
    assert_eq!(scale_factor_override_for(1.0, 0.01), Some(0.2));

    #[derive(Resource, Default)]
    struct RestartCount(usize);

    fn count_restarts(mut reader: MessageReader<VidRestartEvent>, mut count: ResMut<RestartCount>) {
        count.0 += reader.read().count();
    }

    let mut app = App::new();
    let mut store = CvarStore::default();
    register_video_cvars(&mut store.0);
    let initial = VideoSettings::from_cvars(&store.0);
    store.0.set("r_scale", "1.5").unwrap();
    let video_state = VideoState {
        startup_done: true,
        restart_requested: true,
        monitor_wait_frames: 120,
        applied: Some(initial),
        ..Default::default()
    };

    app.insert_resource(store)
        .insert_resource(video_state)
        .init_resource::<RestartCount>()
        .add_message::<VidRestartEvent>()
        .add_systems(
            Update,
            (apply_video_settings_system, count_restarts).chain(),
        );

    let win = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    app.update();

    let window = app.world().get::<Window>(win).unwrap();
    assert_eq!(window.resolution.scale_factor_override(), None);
    assert_eq!(app.world().resource::<RestartCount>().0, 1);

    // Resetting r_scale back to 1.0 keeps native DPI and still emits VidRestartEvent.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_scale", "1")
        .unwrap();
    app.world_mut()
        .resource_mut::<VideoState>()
        .restart_requested = true;
    app.update();
    let window = app.world().get::<Window>(win).unwrap();
    assert_eq!(window.resolution.scale_factor_override(), None);
    assert_eq!(app.world().resource::<RestartCount>().0, 2);
}

#[test]
fn reapplying_unchanged_settings_leaves_the_window_untouched() {
    #[derive(Resource, Default)]
    struct WindowChanges(usize);

    fn record_window_changes(
        windows: Query<Ref<Window>, With<PrimaryWindow>>,
        mut changes: ResMut<WindowChanges>,
    ) {
        changes.0 += windows.iter().filter(|w| w.is_changed()).count();
    }

    let mut app = App::new();
    let mut store = CvarStore::default();
    register_video_cvars(&mut store.0);
    store.0.set("r_fullscreen", "0").unwrap();
    store.0.set("r_mode", "6").unwrap();
    apply_latched_video_cvars(&mut store.0);
    app.insert_resource(store)
        .insert_resource(VideoState {
            startup_done: true,
            restart_requested: true,
            monitor_wait_frames: 120,
            ..Default::default()
        })
        .init_resource::<WindowChanges>()
        .add_message::<VidRestartEvent>()
        .add_systems(
            Update,
            (apply_video_settings_system, record_window_changes).chain(),
        );
    let win = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    app.update();
    let applied = app.world().get::<Window>(win).unwrap().clone();

    // `vid_restart` with the same cvars must not write a single window field.
    app.world_mut().resource_mut::<WindowChanges>().0 = 0;
    app.world_mut()
        .resource_mut::<VideoState>()
        .restart_requested = true;
    app.update();
    assert!(!app.world().resource::<VideoState>().restart_requested);
    assert_eq!(app.world().resource::<WindowChanges>().0, 0);
    let window = app.world().get::<Window>(win).unwrap();
    assert_eq!(window.mode, applied.mode);
    assert_eq!(window.position, applied.position);
    assert_eq!(window.resolution, applied.resolution);

    // A real display-mode change is still applied.
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        store.0.set("r_mode", "4").unwrap();
        apply_latched_video_cvars(&mut store.0);
    }
    app.world_mut()
        .resource_mut::<VideoState>()
        .restart_requested = true;
    app.update();
    assert_eq!(app.world().resource::<WindowChanges>().0, 1);
    let window = app.world().get::<Window>(win).unwrap();
    assert_eq!(
        (window.physical_width(), window.physical_height()),
        (800, 600)
    );
}

#[test]
fn monitor_index_and_vid_restart_preserve_vrr_swapchain_state() {
    let monitors = [
        (IVec2::new(1920, 0), UVec2::new(2560, 1440), false),
        (IVec2::new(0, 0), UVec2::new(1920, 1080), true),
    ];
    // `order_monitors` puts primary (index 0) first, secondary at index 1.
    assert_eq!(
        monitor_index_for_rect(IVec2::new(100, 100), UVec2::new(1280, 720), &monitors),
        Some(0)
    );
    assert_eq!(
        monitor_index_for_rect(IVec2::new(2100, 100), UVec2::new(1280, 720), &monitors),
        Some(1)
    );

    let mut app = App::new();
    let mut store = CvarStore::default();
    register_video_cvars(&mut store.0);
    store.0.set("r_scale", "1.25").unwrap();
    app.insert_resource(store)
        .insert_resource(VideoState {
            startup_done: true,
            restart_requested: true,
            monitor_wait_frames: 120,
            ..Default::default()
        })
        .add_message::<VidRestartEvent>()
        .add_systems(Update, apply_video_settings_system);

    let latency = std::num::NonZeroU32::new(1);
    let win = app
        .world_mut()
        .spawn((
            Window {
                present_mode: bevy::window::PresentMode::AutoVsync,
                desired_maximum_frame_latency: latency,
                ..Default::default()
            },
            PrimaryWindow,
        ))
        .id();
    app.update();

    let window = app.world().get::<Window>(win).unwrap();
    assert_eq!(window.present_mode, bevy::window::PresentMode::AutoVsync);
    assert_eq!(window.desired_maximum_frame_latency, latency);
}
