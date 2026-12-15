use super::*;
use crate::ui::PlayerClass;
use etgold_cvar::CmdArgs;

#[test]
fn norddal_camera_precedes_debriefing_without_changing_other_intermission_snapshots() {
    let mut session = ClientGameSession::default();
    session
        .cgame
        .interpolator
        .push_snapshot(etgold_net::Snapshot {
            valid: true,
            player_state: etgold_net::PlayerState {
                pm_type: etgold_cgame::bg_public::PM_INTERMISSION,
                ..default()
            },
            ..default()
        });
    assert!(session.ready_for_debriefing());
    let state = &mut session.cgame.state;
    state.apply_configstring(CS_SERVERINFO, r"\mapname\norddal");
    mission::fixture(state);
    state.apply_configstring(922, "norddal 0 0 0 0");
    assert!(session.in_intermission());
    assert!(!session.ready_for_debriefing());
    session
        .cgame
        .state
        .apply_configstring(etgold_cgame::CS_WOLFINFO, r"\gamestate\3");
    assert!(session.ready_for_debriefing());
}

#[test]
fn cgame_cvars_register_without_clobbering_and_uinfo_is_userinfo() {
    let mut reg = CvarRegistry::new();
    let _ = reg.register("cg_fov", "100", CvarFlags::ARCHIVE);
    register_cgame_cvars(&mut reg);
    assert_eq!(reg.get_str("cg_fov"), Some("100"));
    assert_eq!(reg.get_str("cg_zoomDefaultSniper"), Some("20"));
    assert!(
        reg.get("cg_thirdPerson")
            .unwrap()
            .flags()
            .contains(CvarFlags::CHEAT)
    );
    let uinfo = reg.get("cg_uinfo").unwrap();
    assert!(uinfo.flags().contains(CvarFlags::USERINFO));
    assert!(reg.force_set("cg_uinfo", "0 0 125").is_ok());
    assert_eq!(reg.get_str("cg_uinfo"), Some("0 0 125"));
}

#[test]
fn menu_commands_tokenize_back_to_their_arguments() {
    let say = CmdArgs::tokenize(&format!("say {}", quote_arg("hi; \"there\"\n")));
    assert_eq!(say.tokens(), ["say", "hi; there"]);
    assert_eq!(team_letter(Team::Allies), "b");
}

#[test]
fn limbo_deploy_builds_team_class_and_both_weapons() {
    let limbo = LimboViewModel {
        selected_team: Team::Axis,
        selected_class: PlayerClass::Engineer,
        selected_weapon: "K43 Rifle Grenade".to_owned(),
        selected_spawn_id: 2,
        ..LimboViewModel::default()
    };
    // `team r 2 <K43 rifle (23)> <Luger (2)>`; `setspawnpt` went out on the map click.
    assert_eq!(
        limbo_commit_commands(&limbo, ServerGame::Etmain, &[], Some(Team::Allies)),
        vec!["team r 2 23 2".to_owned()]
    );
    let spectator = LimboViewModel {
        selected_team: Team::Spectator,
        ..LimboViewModel::default()
    };
    assert_eq!(
        limbo_commit_commands(&spectator, ServerGame::Legacy, &[], Some(Team::Axis)),
        vec!["team s 0 0 0".to_owned()]
    );
    // Already spectating: nothing to send.
    assert!(
        limbo_commit_commands(&spectator, ServerGame::Legacy, &[], Some(Team::Spectator))
            .is_empty()
    );
}

#[test]
fn limbo_secondary_offers_akimbo_and_soldier_smg_at_level_four() {
    use etgold_cgame::{SK_NUM_SKILLS, SkillCategory};
    let mut skills = [0u8; SK_NUM_SKILLS];
    let mut limbo = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::Medic,
        selected_weapon: "Thompson".to_owned(),
        ..LimboViewModel::default()
    };
    let sent = |limbo: &LimboViewModel, skills: &[u8]| {
        limbo_commit_commands(limbo, ServerGame::Legacy, skills, Some(Team::Allies)).remove(0)
    };
    // No skills: the Colt (7).
    assert_eq!(sent(&limbo, &skills), "team b 1 8 7");
    // Light Weapons 4: the best default becomes the akimbo Colts (ET:Legacy 35).
    skills[SkillCategory::LightWeapons as usize] = 4;
    assert_eq!(sent(&limbo, &skills), "team b 1 8 35");
    // A hand-picked single Colt is kept.
    limbo.selected_secondary = WeaponId::Colt;
    limbo.secondary_manually_set = true;
    assert_eq!(sent(&limbo, &skills), "team b 1 8 7");
    // Soldier with Heavy Weapons 4 and a heavy primary: the Thompson as secondary.
    skills[SkillCategory::HeavyWeapons as usize] = 4;
    let soldier = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::Soldier,
        selected_weapon: "Bazooka".to_owned(),
        selected_secondary: WeaponId::Thompson,
        secondary_manually_set: true,
        ..LimboViewModel::default()
    };
    assert_eq!(sent(&soldier, &skills), "team b 0 53 8");
    // ... but never the primary itself.
    let smg = LimboViewModel {
        selected_weapon: "Thompson".to_owned(),
        ..soldier
    };
    assert_ne!(sent(&smg, &skills), "team b 0 8 8");
}

#[test]
fn limbo_deploy_sends_the_legacy_mods_weapon_numbers() {
    let deploy = |team, class, weapon: &str, game| {
        let limbo = LimboViewModel {
            selected_team: team,
            selected_class: class,
            selected_weapon: weapon.to_owned(),
            ..LimboViewModel::default()
        };
        let cmd = limbo_commit_commands(&limbo, game, &[], None).remove(0);
        // Drop the secondary: this test is about the primary numbering.
        cmd.rsplit_once(' ')
            .map_or(cmd.clone(), |(head, _)| head.to_owned())
    };
    let (ax, al) = (Team::Axis, Team::Allies);
    let (sol, cov) = (PlayerClass::Soldier, PlayerClass::CovertOps);
    let (leg, et) = (ServerGame::Legacy, ServerGame::Etmain);
    for (team, class, weapon, game, sent) in [
        // `bg_classes.c`: WP_MOBILE_BROWNING, WP_BAZOOKA, WP_MORTAR2, WP_MP34.
        (al, sol, "Mobile Browning", leg, "team b 0 49"),
        (al, sol, "Bazooka", leg, "team b 0 53"),
        (ax, sol, "Granatwerfer", leg, "team r 0 51"),
        (ax, cov, "MP 34", leg, "team r 4 54"),
        // Unchanged slots, and selections made before the server's game was known.
        (al, cov, "Sten", leg, "team b 4 10"),
        (ax, sol, "Panzerfaust", leg, "team r 0 5"),
        (al, sol, "Panzerfaust", leg, "team b 0 53"),
        (ax, sol, "Mortar", leg, "team r 0 51"),
        // Vanilla servers get vanilla `weapon_t` numbers: 2.60b still has WP_TRIPMINE (29)
        // and WP_LOCKPICK (36), so WP_MORTAR is 35 there (34 in ET:Legacy, #227).
        (al, sol, "Panzerfaust", et, "team b 0 5"),
        (ax, sol, "Mortar", et, "team r 0 35"),
        (al, sol, "Bazooka", et, "team b 0 5"),
    ] {
        assert_eq!(deploy(team, class, weapon, game), sent, "{weapon}");
    }
}

#[test]
fn server_game_falls_back_to_fs_game_without_serverinfo() {
    let mut cvars = CvarRegistry::new();
    let _ = cvars.register("fs_game", "legacy", CvarFlags::INIT);
    let session = ClientGameSession::default();
    assert_eq!(server_game(&session, Some(&cvars)), ServerGame::Legacy);
    assert_eq!(server_game(&session, None), ServerGame::Etmain);
}

#[test]
fn vote_action_event_dispatches_console_vote_commands() {
    #[derive(Resource, Default)]
    struct CapturedCommands(Vec<String>);

    fn collect(mut reader: MessageReader<ConsoleCommandEvent>, mut out: ResMut<CapturedCommands>) {
        for ev in reader.read() {
            out.0.push(ev.0.clone());
        }
    }

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LimboViewModel>()
        .init_resource::<MasterRefresh>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<CvarStore>()
        .init_resource::<CapturedCommands>()
        .add_message::<ServerBrowserActionEvent>()
        .add_message::<LimboActionEvent>()
        .add_message::<VoteActionEvent>()
        .add_message::<ChatSubmitEvent>()
        .add_message::<ConsoleCommandEvent>()
        .add_systems(
            Update,
            (handle_browser_and_match_actions_system, collect).chain(),
        );

    app.world_mut().write_message(VoteActionEvent::Yes);
    app.world_mut().write_message(VoteActionEvent::No);
    app.update();

    assert_eq!(
        app.world().resource::<CapturedCommands>().0,
        vec!["vote yes".to_owned(), "vote no".to_owned()]
    );
}

#[test]
fn cl_www_download_is_userinfo_and_overrides_default_in_net_config() {
    let mut reg = CvarRegistry::new();
    register_cgame_cvars(&mut reg);
    assert!(
        reg.get("cl_wwwDownload")
            .unwrap()
            .flags()
            .contains(CvarFlags::USERINFO)
    );
    reg.set("cl_wwwDownload", "0").unwrap();
    let cfg = etgold_net::NetClientConfig::from_cvars(&reg);
    assert_eq!(cfg.userinfo.get("cl_wwwDownload"), Some("0"));
    assert!(!cfg.www_download_enabled());

    assert!(
        reg.get("cl_punkbuster")
            .unwrap()
            .flags()
            .contains(CvarFlags::USERINFO)
    );
    reg.set("cl_punkbuster", "1").unwrap();
    let pb_cfg = etgold_net::NetClientConfig::from_cvars(&reg);
    assert_eq!(pb_cfg.userinfo.get("cl_punkbuster"), Some("1"));
    assert!(pb_cfg.punkbuster_enabled());
}

#[test]
fn graphics_preset_change_updates_render_vfx_and_six_granular_cvars() {
    let mut app = App::new();
    app.init_resource::<CvarStore>()
        .init_resource::<RenderSettings>()
        .init_resource::<VfxQuality>()
        .add_message::<GraphicsPresetChangedEvent>()
        .add_systems(Update, sync_graphics_preset_system);

    app.world_mut()
        .write_message(GraphicsPresetChangedEvent(GraphicsPreset::EtGold));
    app.update();

    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );
    assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Ultra);
    let reg = &app.world().resource::<CvarStore>().0;
    assert_eq!(reg.get_i32("r_shadowQuality"), Some(3));
    assert_eq!(reg.get_bool("r_ssao"), Some(false));
    assert_eq!(reg.get_f32("r_bloomIntensity"), Some(0.0));
    assert_eq!(reg.get_str("r_antialiasing"), Some("fxaa"));
    assert_eq!(reg.get_i32("r_waterQuality"), Some(2));
    assert_eq!(reg.get_i32("r_particleQuality"), Some(3));

    app.world_mut()
        .write_message(GraphicsPresetChangedEvent(GraphicsPreset::Classic));
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::Classic
    );
    assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Classic);
    let reg = &app.world().resource::<CvarStore>().0;
    assert_eq!(reg.get_i32("r_shadowQuality"), Some(0));
    assert_eq!(reg.get_bool("r_ssao"), Some(false));
    assert_eq!(reg.get_f32("r_bloomIntensity"), Some(0.0));
    assert_eq!(reg.get_str("r_antialiasing"), Some("off"));
    assert_eq!(reg.get_i32("r_waterQuality"), Some(0));
    assert_eq!(reg.get_i32("r_particleQuality"), Some(0));

    // `Custom` never overwrites granular cvars or forces a preset reset.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_shadowQuality", 2)
        .unwrap();
    app.world_mut()
        .write_message(GraphicsPresetChangedEvent(GraphicsPreset::Custom));
    app.update();
    let reg = &app.world().resource::<CvarStore>().0;
    assert_eq!(reg.get_i32("r_shadowQuality"), Some(2));
}

#[test]
fn scene_shot_command_reproduces_camera_view() {
    let orig_pos = glam::Vec3::new(1234.0, -560.0, 420.0);
    let orig_look = glam::Vec3::new(1450.0, -480.0, 390.0);
    let orig_tf = crate::render::launch_view_transform(orig_pos, Some(orig_look));
    let orig_fov_deg = 100.0_f32;
    let orig_proj = Projection::Perspective(PerspectiveProjection {
        fov: etgold_cgame::hor_plus_fov(orig_fov_deg, 1600.0, 900.0)
            .1
            .to_radians(),
        ..default()
    });

    let mut app = App::new();
    app.add_message::<LocalCommandEvent>()
        .add_message::<ConsolePrintEvent>()
        .add_systems(Update, handle_scene_shot_command_system);
    app.world_mut().spawn((
        Camera3d::default(),
        crate::render::FreeCamController::default(),
        orig_tf,
        orig_proj,
    ));

    app.world_mut()
        .write_message(LocalCommandEvent(CmdArgs::tokenize("scene_shot wall_view")));
    app.update();

    let prints: Vec<String> = app
        .world_mut()
        .resource_mut::<Messages<ConsolePrintEvent>>()
        .drain()
        .map(|ev| ev.0)
        .collect();
    assert_eq!(prints.len(), 1);
    let toml = format!("map = \"oasis\"\n\n{}", prints[0]);
    let plan = etgold_cgame::ScenePlan::parse_str(&toml).expect("scene_shot output must parse");
    assert_eq!(plan.shots.len(), 1);
    let shot = &plan.shots[0];
    assert_eq!(shot.name, "wall_view");

    let rebuilt_tf = crate::render::launch_view_transform(shot.pos, shot.look);
    assert!((rebuilt_tf.translation - orig_tf.translation).length() < 0.05);
    let orig_fwd = orig_tf.rotation * Vec3::NEG_Z;
    let rebuilt_fwd = rebuilt_tf.rotation * Vec3::NEG_Z;
    assert!((rebuilt_fwd - orig_fwd).length() < 1e-3);
    assert!((shot.fov.expect("fov") - orig_fov_deg).abs() < 0.05);
}

mod download_system_tests {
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
}
