#[test]
fn norddal_title_preserves_the_map_key_and_unrelated_names() {
    let maps = super::vote_menu::map_names_from_paths(&["maps/Norddal.egw"]);
    assert_eq!(maps[0], "norddal");
    assert_eq!(super::map_label(&maps[0]), "Norddal");
    assert_eq!(super::map_label("norddal_beta"), "norddal_beta");
}

mod ui_scale_tests {
    use super::super::*;

    #[test]
    fn auto_ui_scale_targets_1080p_baseline_and_scales_1440p_and_4k() {
        assert!((auto_ui_scale(1280.0, 720.0) - 1.0).abs() < 1e-4);
        assert!((auto_ui_scale(1920.0, 1080.0) - 1.0).abs() < 1e-4);
        assert!((auto_ui_scale(2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((auto_ui_scale(3440.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((auto_ui_scale(3840.0, 2160.0) - 2.0).abs() < 1e-4);
    }

    #[test]
    fn effective_ui_scale_honors_auto_and_clamps_manual_override() {
        assert!((effective_ui_scale(None, 2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((effective_ui_scale(Some(0.0), 2560.0, 1440.0) - 1.35).abs() < 1e-4);
        assert!((effective_ui_scale(Some(1.25), 1920.0, 1080.0) - 1.25).abs() < 1e-4);
        assert!((effective_ui_scale(Some(0.2), 1920.0, 1080.0) - UI_SCALE_MIN).abs() < 1e-4);
        assert!((effective_ui_scale(Some(5.0), 1920.0, 1080.0) - UI_SCALE_MAX).abs() < 1e-4);
    }
}

mod egui_gate_tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::super::*;

    #[derive(Resource, Default)]
    struct EguiPassCounter(u32);

    fn count_egui_pass_system(mut counter: ResMut<EguiPassCounter>) {
        counter.0 += 1;
    }

    fn pure_gameplay_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<CvarStore>()
            .init_resource::<HudViewModel>()
            .init_resource::<crate::bridge::ClientGameSession>()
            .init_resource::<crate::bridge::net_loop::LiveFrame>()
            .init_resource::<command_map::AutomapState>()
            .init_resource::<fireteam::FireteamUiState>()
            .init_resource::<fireteam::FireteamTable>()
            .init_resource::<FireteamViewModel>()
            .init_resource::<hud_layout::HudLayout>()
            .init_resource::<ingame_menu::IngameMenuState>()
            .init_resource::<debriefing::DebriefingState>()
            .init_resource::<stats::StatsState>()
            .init_resource::<quickmessage::QuickMessageMenu>()
            .init_resource::<server_prompts::ServerPromptState>()
            .init_resource::<credits::CreditsUiState>()
            .init_resource::<EguiPassCounter>()
            .add_systems(
                Update,
                count_egui_pass_system.run_if(any_egui_overlay_visible),
            );

        // Transition into active live gameplay with compass + compact fireteam active.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        {
            let mut frame = app
                .world_mut()
                .resource_mut::<crate::bridge::net_loop::LiveFrame>();
            frame.active = true;
            frame.synthetic = false;
        }
        {
            let mut ft_vm = app.world_mut().resource_mut::<FireteamViewModel>();
            ft_vm.fireteam_name = "Able".to_owned();
            ft_vm.members.push(FireteamMember {
                name: "Alice".to_owned(),
                class: PlayerClass::Medic,
                health: 100,
                max_health: 100,
                location: "Old City".to_owned(),
                is_leader: true,
            });
        }
        // Apply state transition (`UiScreen::InGame`).
        app.update();
        app.world_mut().resource_mut::<EguiPassCounter>().0 = 0;
        app
    }

    fn gate_visible(app: &mut App) -> bool {
        app.world_mut()
            .run_system_once(any_egui_overlay_visible)
            .expect("run any_egui_overlay_visible")
    }

    #[test]
    fn pure_gameplay_with_compass_and_fireteam_executes_zero_egui_passes() {
        let mut app = pure_gameplay_app();
        // Compass visible (`AutomapState::default().visible == true`), fireteam active, and
        // native `bevy_ui` chat input active -> still zero egui work.
        assert!(app.world().resource::<command_map::AutomapState>().visible);
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        assert!(!gate_visible(&mut app));

        for _ in 0..5 {
            app.update();
        }
        assert_eq!(app.world().resource::<EguiPassCounter>().0, 0);
    }

    #[test]
    fn chat_only_needs_egui_for_the_controller_keyboard() {
        let mut app = pure_gameplay_app();
        app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
        app.insert_resource(crate::input::GamepadTelemetry {
            last_input_was_gamepad: true,
            ..Default::default()
        });
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<crate::input::GamepadTelemetry>()
            .last_input_was_gamepad = false;
        assert!(!gate_visible(&mut app));
    }

    #[test]
    fn egui_gate_activates_for_menus_modals_expanded_map_and_fireteam_menu() {
        let mut app = pure_gameplay_app();
        assert!(!gate_visible(&mut app));

        // Limbo menu.
        app.world_mut().resource_mut::<UiOverlays>().show_limbo = true;
        assert!(gate_visible(&mut app));
        app.update();
        assert_eq!(app.world().resource::<EguiPassCounter>().0, 1);
        app.world_mut().resource_mut::<UiOverlays>().show_limbo = false;
        assert!(!gate_visible(&mut app));

        // Expanded automap (`+mapexpand`).
        app.world_mut()
            .resource_mut::<command_map::AutomapState>()
            .expanded = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<command_map::AutomapState>()
            .expanded = false;
        assert!(!gate_visible(&mut app));

        // Fireteam interactive menu & transient status banner.
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .show_menu = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .show_menu = false;
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .status = Some(("Response Sent".to_owned(), 10.0));
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<fireteam::FireteamUiState>()
            .status = None;
        assert!(!gate_visible(&mut app));

        // Scoreboard, console, settings, HUD editor, ingame menu, debriefing, stats, quickmessage.
        app.world_mut().resource_mut::<UiOverlays>().show_scoreboard = true;
        assert!(gate_visible(&mut app));
        app.world_mut().resource_mut::<UiOverlays>().show_scoreboard = false;

        app.world_mut().resource_mut::<UiOverlays>().show_console = true;
        assert!(gate_visible(&mut app));
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;

        app.world_mut()
            .resource_mut::<hud_layout::HudLayout>()
            .editing = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<hud_layout::HudLayout>()
            .editing = false;

        app.world_mut()
            .resource_mut::<ingame_menu::IngameMenuState>()
            .open = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<ingame_menu::IngameMenuState>()
            .open = false;

        app.world_mut()
            .resource_mut::<debriefing::DebriefingState>()
            .show = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<debriefing::DebriefingState>()
            .show = false;

        app.world_mut()
            .resource_mut::<stats::StatsState>()
            .show_stats = true;
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<stats::StatsState>()
            .show_stats = false;

        app.world_mut()
            .resource_mut::<quickmessage::QuickMessageMenu>()
            .open = Some("wm_quickmessage".to_owned());
        assert!(gate_visible(&mut app));
        app.world_mut()
            .resource_mut::<quickmessage::QuickMessageMenu>()
            .open = None;

        // Territory match, active capture zone, and projected capture markers are all native
        // `bevy_ui`, so pure Territory gameplay still executes zero egui passes.
        {
            let state = &mut app
                .world_mut()
                .resource_mut::<crate::bridge::ClientGameSession>()
                .cgame
                .state;
            state.territory.apply_configstring(
                etgold_cgame::territory::CS_TERRITORY_META,
                "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
                1000,
            );
            state.active_capture_zone = Some(etgold_cgame::ActiveCaptureZoneHud {
                region_index: 0,
                point_index: 0,
                region_name: "Depot".to_owned(),
                point_name: "A".to_owned(),
                owner: etgold_cgame::Team::Free,
                capturing_team: etgold_cgame::Team::Allies,
                progress: 0.5,
                progress_pct: 50,
                contested: false,
                cut_off: false,
                rate_pct_per_sec: 10.0,
            });
        }
        assert!(!gate_visible(&mut app));
    }

    #[test]
    fn non_gameplay_screens_always_enable_egui_pass() {
        let mut app = pure_gameplay_app();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        assert!(gate_visible(&mut app));
    }
}

mod frontend_modal_tests {
    use crate::diagnostics::UpdateState;
    use crate::ui::browser::PregameMenuState;

    use super::super::*;

    fn modal_app() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<PregameMenuState>()
            .init_resource::<UpdateState>()
            .add_systems(Update, coordinate_frontend_modals_system);
        app.update();
        app
    }

    fn set_screen(app: &mut App, screen: UiScreen) {
        let mut next = app.world_mut().resource_mut::<NextState<UiScreen>>();
        next.set(screen);
    }

    #[test]
    fn pregame_and_update_modals_enforce_mutual_exclusion() {
        let mut app = modal_app();

        {
            let mut overlays = app.world_mut().resource_mut::<UiOverlays>();
            overlays.show_settings = true;
        }
        app.update();
        assert!(app.world().resource::<UiOverlays>().show_settings);

        {
            let mut pregame = app.world_mut().resource_mut::<PregameMenuState>();
            pregame.mods_open = true;
        }
        app.update();
        assert!(!app.world().resource::<UiOverlays>().show_settings);
        assert!(app.world().resource::<PregameMenuState>().mods_open);

        {
            let mut update = app.world_mut().resource_mut::<UpdateState>();
            update.dialog_open = true;
        }
        app.update();
        assert!(!app.world().resource::<PregameMenuState>().mods_open);
        assert!(app.world().resource::<UpdateState>().dialog_open);

        {
            let mut pregame = app.world_mut().resource_mut::<PregameMenuState>();
            pregame.confirm_quit = true;
        }
        app.update();
        assert!(!app.world().resource::<UpdateState>().dialog_open);
        assert!(app.world().resource::<PregameMenuState>().confirm_quit);
    }

    #[test]
    fn leaving_main_menu_closes_pregame_and_update_modals() {
        let mut app = modal_app();

        {
            let mut pregame = app.world_mut().resource_mut::<PregameMenuState>();
            pregame.mods_open = true;
        }
        app.update();
        assert!(app.world().resource::<PregameMenuState>().mods_open);

        set_screen(&mut app, UiScreen::ServerBrowser);
        app.update();
        assert!(!app.world().resource::<PregameMenuState>().mods_open);

        set_screen(&mut app, UiScreen::MainMenu);
        app.update();
        {
            let mut update = app.world_mut().resource_mut::<UpdateState>();
            update.dialog_open = true;
        }
        app.update();
        assert!(app.world().resource::<UpdateState>().dialog_open);

        set_screen(&mut app, UiScreen::ServerBrowser);
        app.update();
        assert!(!app.world().resource::<UpdateState>().dialog_open);
    }
}
