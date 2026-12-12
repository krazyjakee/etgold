use super::*;

#[derive(Resource, Default)]
struct ChangeProbe {
    session_changed: bool,
    overlay_changed: bool,
    sysinfo_changed: bool,
}

fn record_changes(
    session: Res<ClientGameSession>,
    overlay: Res<DownloadOverlayState>,
    sysinfo: Option<Res<SystemInfoState>>,
    mut probe: ResMut<ChangeProbe>,
) {
    probe.session_changed = session.is_changed();
    probe.overlay_changed = overlay.is_changed();
    probe.sysinfo_changed = sysinfo.is_some_and(|s| s.is_changed());
}

#[test]
fn idle_download_frame_does_not_mark_session_changed() {
    let mut app = App::new();
    app.init_resource::<Time<Real>>()
        .init_resource::<ClientGameSession>()
        .init_resource::<DownloadOverlayState>()
        .init_resource::<SystemInfoState>()
        .init_resource::<ChangeProbe>()
        .add_message::<ConsoleCommandEvent>()
        .add_systems(Update, (download_frame_system, record_changes).chain());

    // First tick clears initial resource insertion ticks.
    app.update();
    // Second idle tick must not deref_mut `session` or `overlay`.
    app.update();
    let probe = app.world().resource::<ChangeProbe>();
    assert!(!probe.session_changed);
    assert!(!probe.overlay_changed);
    assert!(!probe.sysinfo_changed);
}

#[test]
fn download_complete_defers_vfs_remount_to_sysinfo_without_sync_rebuild() {
    let pid = std::process::id();
    let root = std::env::temp_dir().join(format!("etgold-bridge-dl-remount-{pid}"));
    let _ = std::fs::remove_dir_all(&root);
    let base = root.join("base");
    let home = root.join("home");
    std::fs::create_dir_all(base.join("etmain")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let config = VfsConfig::new(&base, &home, "etmain");
    let vfs = Arc::new(Vfs::mount(config).expect("mount"));

    let mut app = App::new();
    app.init_resource::<Time<Real>>()
        .init_resource::<ClientGameSession>()
        .init_resource::<DownloadOverlayState>()
        .init_resource::<SystemInfoState>()
        .init_resource::<ChangeProbe>()
        .add_message::<ConsoleCommandEvent>()
        .add_systems(Update, (download_frame_system, record_changes).chain());

    app.world_mut().resource_mut::<ClientGameSession>().vfs = Some(Arc::clone(&vfs));
    app.update();

    {
        let mut session = app.world_mut().resource_mut::<ClientGameSession>();
        session.download.complete = true;
        session.download.reconnect_after = true;
    }
    {
        let mut overlay = app.world_mut().resource_mut::<DownloadOverlayState>();
        overlay.active = true;
    }
    app.update();

    let session = app.world().resource::<ClientGameSession>();
    assert!(!session.download.complete);
    assert!(
        Arc::ptr_eq(&vfs, session.vfs.as_ref().expect("vfs still mounted")),
        "download completion must not synchronously rebuild the VFS before sysinfo"
    );
    assert!(
        !app.world().contains_resource::<MapVfsResource>(),
        "sysinfo owns the single remount after downloads"
    );
    assert!(!app.world().resource::<DownloadOverlayState>().active);
    assert!(app.world().resource::<ChangeProbe>().sysinfo_changed);

    let cmds: Vec<String> = app
        .world_mut()
        .resource_mut::<Messages<ConsoleCommandEvent>>()
        .drain()
        .map(|ev| ev.0)
        .collect();
    assert_eq!(cmds, vec!["reconnect".to_owned()]);

    let _ = std::fs::remove_dir_all(&root);
}
