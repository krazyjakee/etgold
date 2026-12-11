use std::net::{IpAddr, Ipv4Addr};

use etgold_cgame::{PlayerInfo, TeamRestrictions};

use super::*;

fn conn(challenge: i32) -> LiveConnectionId {
    LiveConnectionId {
        server_addr: Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10)),
            27960,
        )),
        local_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000),
        challenge,
    }
}

fn base_snap(connection: Option<LiveConnectionId>) -> JoinFlowSnapshot {
    JoinFlowSnapshot {
        screen: UiScreen::InGame,
        connection,
        server_id: 1,
        demo_active: false,
        match_ready: true,
        intermission: false,
        local_team: Some(Team::Spectator),
        local_class: Some(PlayerClass::Soldier),
        shoutcaster: false,
        local_alive: false,
        local_reinforce_secs: 0,
        limbo_open: false,
        interrupted: false,
        now_secs: 10.0,
    }
}

fn state_with(players: &[(i32, &str)], local: i32, restrictions: &str) -> CGameState {
    let mut state = CGameState::default();
    for &(num, info) in players {
        let p = PlayerInfo::parse_configstring(num, info).expect("valid player configstring");
        state.players.insert(num, p);
    }
    state.local_client_num = local;
    state.team_restrictions = TeamRestrictions::parse(restrictions);
    state
}

#[test]
fn fresh_live_connection_auto_opens_once_and_skips_respawns_and_map_transitions() {
    let mut flow = JoinFlowState::default();
    let mut limbo = LimboViewModel::default();
    let c1 = conn(1001);

    // Menus / loading screen: stays closed.
    let mut loading = base_snap(Some(c1));
    loading.screen = UiScreen::Connecting;
    loading.match_ready = false;
    flow.sync_lifecycle(&loading, &mut limbo, None);
    assert!(!flow.open);
    assert_eq!(flow.handled_connection, None);

    // Fresh live match ready while spectating: opens at Step 1 (Team).
    let ready = base_snap(Some(c1));
    flow.sync_lifecycle(&ready, &mut limbo, None);
    assert!(flow.open);
    assert_eq!(flow.step, JoinStep::Team);
    assert_eq!(flow.handled_connection, Some(c1));

    // Player chooses Spectator: closes immediately and does NOT re-open on next frame.
    assert!(!flow.choose_spectator(&mut limbo, Some(Team::Spectator)));
    assert!(!flow.open);
    flow.sync_lifecycle(&ready, &mut limbo, None);
    assert!(!flow.open);

    // Normal respawn cycle while playing: stays closed.
    let mut dead = ready;
    dead.local_team = Some(Team::Allies);
    dead.local_alive = false;
    flow.sync_lifecycle(&dead, &mut limbo, None);
    assert!(!flow.open);
    let mut alive = dead;
    alive.local_alive = true;
    flow.sync_lifecycle(&alive, &mut limbo, None);
    assert!(!flow.open);

    // Re-entering InGame on the same round (`server_id` unchanged) does not re-open.
    let mut map_load = base_snap(Some(c1));
    map_load.screen = UiScreen::Connecting;
    map_load.match_ready = false;
    flow.sync_lifecycle(&map_load, &mut limbo, None);
    assert!(!flow.open);
    assert_eq!(flow.handled_connection, Some(c1));

    flow.sync_lifecycle(&ready, &mut limbo, None);
    assert!(!flow.open, "same round transition must not re-open");

    // New round via `map_restart` or post-intermission re-opens onboarding when unassigned,
    // while keeping it closed if the server preserved a playable team.
    flow.on_server_command("map_restart");
    flow.sync_lifecycle(&ready, &mut limbo, None);
    assert!(flow.open, "map_restart into spectator must open onboarding");
    assert_eq!(flow.step, JoinStep::Team);
    assert!(!flow.choose_spectator(&mut limbo, Some(Team::Spectator)));
    assert!(!flow.open);

    // Exiting intermission into a new round re-opens onboarding when unassigned.
    let mut inter = base_snap(Some(c1));
    inter.intermission = true;
    flow.sync_lifecycle(&inter, &mut limbo, None);
    assert!(!flow.open);
    let mut next_round = base_snap(Some(c1));
    next_round.server_id = 2;
    flow.sync_lifecycle(&next_round, &mut limbo, None);
    assert!(
        flow.open,
        "new round after intermission must open onboarding"
    );
    assert_eq!(flow.step, JoinStep::Team);

    // Disconnect resets connection tracking; a fresh connection auto-opens again.
    let disconnected = base_snap(None);
    flow.sync_lifecycle(&disconnected, &mut limbo, None);
    assert_eq!(flow.handled_connection, None);

    let c2 = conn(2002);
    flow.sync_lifecycle(&base_snap(Some(c2)), &mut limbo, None);
    assert!(flow.open);
    assert_eq!(flow.step, JoinStep::Team);
    assert_eq!(flow.handled_connection, Some(c2));
}

#[test]
fn never_auto_opens_in_demos_intermission_shoutcaster_or_assigned_team() {
    let mut limbo = LimboViewModel::default();

    // Demo playback.
    let mut flow = JoinFlowState::default();
    let mut demo = base_snap(Some(conn(1)));
    demo.demo_active = true;
    flow.sync_lifecycle(&demo, &mut limbo, None);
    assert!(!flow.open);

    // Intermission.
    let mut flow = JoinFlowState::default();
    let mut inter = base_snap(Some(conn(2)));
    inter.intermission = true;
    flow.sync_lifecycle(&inter, &mut limbo, None);
    assert!(!flow.open);

    // Shoutcaster.
    let mut flow = JoinFlowState::default();
    let mut caster = base_snap(Some(conn(3)));
    caster.shoutcaster = true;
    flow.sync_lifecycle(&caster, &mut limbo, None);
    assert!(!flow.open);

    // Already on a playable team on first ready snapshot.
    let mut flow = JoinFlowState::default();
    let mut playing = base_snap(Some(conn(4)));
    playing.local_team = Some(Team::Axis);
    flow.sync_lifecycle(&playing, &mut limbo, None);
    assert!(!flow.open);
    assert_eq!(flow.handled_connection, Some(conn(4)));
}

#[test]
fn guided_four_step_flow_and_back_navigation_preserve_valid_choices() {
    let mut flow = JoinFlowState::default();
    let mut limbo = LimboViewModel::default();
    let state = state_with(&[(0, "\\n\\me\\t\\3\\c\\0\\w\\0")], 0, "");
    let avail = TeamJoinAvailability::compute(&state, 0, false);

    flow.open = true;
    assert_eq!(flow.step, JoinStep::Team);

    // Step 1 -> Step 2 (Allies).
    assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
    assert_eq!(flow.step, JoinStep::Class);
    assert_eq!(flow.chosen_team, Some(Team::Allies));
    assert_eq!(limbo.selected_team, Team::Allies);

    // Step 2 -> Step 3 (Engineer).
    assert!(flow.select_class(PlayerClass::Engineer, &mut limbo, Some(&state)));
    assert!(flow.advance_step(&mut limbo, Some(&state), &avail));
    assert_eq!(flow.step, JoinStep::Weapon);
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);

    // Step 3 -> Step 4 (M1 Garand Rifle Grenade).
    assert!(flow.select_weapon("M1 Garand Rifle Grenade", &mut limbo, Some(&state)));
    assert!(flow.advance_step(&mut limbo, Some(&state), &avail));
    assert_eq!(flow.step, JoinStep::Deploy);
    assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");

    // Back navigation across all steps preserves team, class, and weapon.
    flow.go_back();
    assert_eq!(flow.step, JoinStep::Weapon);
    assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");

    flow.go_back();
    assert_eq!(flow.step, JoinStep::Class);
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);

    flow.go_back();
    assert_eq!(flow.step, JoinStep::Team);
    assert_eq!(flow.chosen_team, Some(Team::Allies));
    assert_eq!(limbo.selected_class, PlayerClass::Engineer);
    assert_eq!(limbo.selected_weapon, "M1 Garand Rifle Grenade");
}

#[test]
fn changing_team_or_class_refreshes_loadout_for_etmain_and_legacy() {
    let mut flow = JoinFlowState::default();
    let mut limbo = LimboViewModel {
        server_game: ServerGame::Legacy,
        ..LimboViewModel::default()
    };
    let state = state_with(&[(0, "\\n\\me\\t\\3\\c\\0\\w\\0")], 0, "");
    let avail = TeamJoinAvailability::compute(&state, 0, false);

    flow.open = true;
    // Allies Soldier -> Bazooka + manual secondary Colt.
    assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
    assert!(flow.select_class(PlayerClass::Soldier, &mut limbo, Some(&state)));
    assert!(flow.select_weapon("Bazooka", &mut limbo, Some(&state)));
    flow.select_secondary(WeaponId::Colt, &mut limbo);
    assert!(limbo.secondary_manually_set);

    // Switch team to Axis: Bazooka is Allies-only, so weapon refreshes to Axis Soldier default
    // (MP40) and manual Allies pistol selection resets.
    flow.go_to_step(JoinStep::Team);
    assert!(flow.select_team_and_advance(Team::Axis, &mut limbo, Some(&state), &avail));
    assert_eq!(limbo.selected_weapon, "MP40");
    assert!(!limbo.secondary_manually_set);
    assert_eq!(limbo.selected_secondary, WeaponId::None);

    // Switch class to Covert Ops on ET:Legacy Axis: weapon refreshes to MP 34.
    assert!(flow.select_class(PlayerClass::CovertOps, &mut limbo, Some(&state)));
    assert_eq!(limbo.selected_weapon, "MP 34");
}

#[test]
fn server_team_class_and_weapon_restrictions_block_and_explain_choices() {
    // 2 Axis players vs 1 Allies player, max 2 players/team, 1 Soldier max, 1 Panzerfaust max.
    let state = state_with(
        &[
            (0, "\\n\\me\\t\\3\\c\\0\\w\\0"),
            (1, "\\n\\ax1\\t\\1\\c\\0\\w\\5"),
            (2, "\\n\\ax2\\t\\1\\c\\1\\w\\3"),
            (3, "\\n\\al1\\t\\2\\c\\0\\w\\5"),
        ],
        0,
        "\\m\\2\\c0\\1\\w3\\1",
    );

    // Axis is full (2/2) while Allies has room (1/2).
    let avail = TeamJoinAvailability::compute(&state, 0, false);
    assert_eq!(avail.axis.count, 2);
    assert_eq!(avail.allies.count, 1);
    assert_eq!(avail.spectator_count, 1);
    assert!(avail.axis.blocked);
    assert!(
        avail
            .axis
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("full"))
    );
    assert!(!avail.allies.blocked);

    let mut flow = JoinFlowState {
        open: true,
        ..JoinFlowState::default()
    };
    let mut limbo = LimboViewModel::default();
    assert!(!flow.select_team_and_advance(Team::Axis, &mut limbo, Some(&state), &avail));
    assert_eq!(flow.step, JoinStep::Team);

    // Selecting Allies succeeds and auto-skips disabled Soldier class (1/1 taken by al1).
    assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, Some(&state), &avail));
    assert_ne!(limbo.selected_class, PlayerClass::Soldier);

    // Balanced teams (`CV_SVS_BALANCEDTEAMS`) blocks the larger team even without `m`.
    let uncap = state_with(
        &[
            (0, "\\n\\me\\t\\3\\c\\0\\w\\0"),
            (1, "\\n\\ax1\\t\\1\\c\\0\\w\\3"),
            (2, "\\n\\ax2\\t\\1\\c\\1\\w\\3"),
            (3, "\\n\\al1\\t\\2\\c\\1\\w\\8"),
        ],
        0,
        "",
    );
    let balanced = TeamJoinAvailability::compute(&uncap, CV_SVS_BALANCEDTEAMS, false);
    assert!(balanced.axis.blocked);
    assert!(
        balanced
            .axis
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("balance"))
    );
    assert!(!balanced.allies.blocked);

    // Locked teams flag is surfaced as an advisory notice.
    let locked = TeamJoinAvailability::compute(&uncap, CV_SVS_LOCKTEAMS, false);
    assert!(locked.teams_locked);
}

#[test]
fn deploy_waiting_for_spawn_wave_and_auto_close_on_spawn() {
    let c1 = conn(55);
    let mut flow = JoinFlowState {
        open: true,
        step: JoinStep::Deploy,
        chosen_team: Some(Team::Allies),
        handled_connection: Some(c1),
        handled_server_id: Some(1),
        ..JoinFlowState::default()
    };
    let mut limbo = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::Medic,
        selected_weapon: "Thompson".to_owned(),
        ..LimboViewModel::default()
    };
    let avail = TeamJoinAvailability::default();

    assert!(flow.begin_deploy(&mut limbo, None, &avail, 10.0));
    assert!(matches!(
        flow.deploy_status,
        DeployStatus::Submitting {
            requested_team: Team::Allies,
            requested_class: PlayerClass::Medic,
            ..
        }
    ));

    // Server puts player on Allies in limbo wave (12s countdown).
    let mut queued = base_snap(Some(c1));
    queued.local_team = Some(Team::Allies);
    queued.local_class = Some(PlayerClass::Medic);
    queued.local_alive = false;
    queued.local_reinforce_secs = 12;
    queued.now_secs = 10.4;
    flow.sync_lifecycle(&queued, &mut limbo, None);
    assert!(flow.open);
    assert_eq!(
        flow.deploy_status,
        DeployStatus::WaitingToSpawn {
            team: Team::Allies,
            class: PlayerClass::Medic,
            reinforce_secs: 12,
        }
    );

    // Wave spawns and player becomes alive: join flow auto-closes.
    let mut spawned = queued;
    spawned.local_alive = true;
    spawned.now_secs = 22.4;
    flow.sync_lifecycle(&spawned, &mut limbo, None);
    assert!(!flow.open);
}

#[test]
fn server_rejection_surfaces_reason_and_allows_revising() {
    let c1 = conn(77);
    let mut flow = JoinFlowState {
        open: true,
        step: JoinStep::Deploy,
        chosen_team: Some(Team::Axis),
        handled_connection: Some(c1),
        handled_server_id: Some(1),
        ..JoinFlowState::default()
    };
    let mut limbo = LimboViewModel {
        selected_team: Team::Axis,
        selected_class: PlayerClass::Soldier,
        selected_weapon: "MP40".to_owned(),
        ..LimboViewModel::default()
    };
    let avail = TeamJoinAvailability::default();

    assert!(flow.begin_deploy(&mut limbo, None, &avail, 20.0));

    // Server rejects with a color-coded centerprint.
    flow.on_server_command("cp \"^1Axis has too many players.\n\"");
    assert_eq!(
        flow.deploy_status,
        DeployStatus::Rejected {
            reason: "Axis has too many players.".to_owned(),
        }
    );
    assert!(flow.open);

    // Player revises back to Step 1 and picks Allies.
    flow.go_to_step(JoinStep::Team);
    assert_eq!(flow.step, JoinStep::Team);
    assert!(flow.select_team_and_advance(Team::Allies, &mut limbo, None, &avail));
    assert_eq!(flow.deploy_status, DeployStatus::Ready);
    assert_eq!(flow.last_rejection, None);

    // Silent rejection / timeout recovery also unlocks Deploy cleanly.
    flow.step = JoinStep::Deploy;
    assert!(flow.begin_deploy(&mut limbo, None, &avail, 30.0));
    let mut timed_out = base_snap(Some(c1));
    timed_out.now_secs = 30.0 + DEPLOY_SUBMIT_TIMEOUT_SECS + 0.1;
    flow.sync_lifecycle(&timed_out, &mut limbo, None);
    assert!(matches!(flow.deploy_status, DeployStatus::Rejected { .. }));
}

#[test]
fn spectator_reopen_and_classic_limbo_coexistence() {
    let c1 = conn(99);
    let mut flow = JoinFlowState::default();
    let mut limbo = LimboViewModel::default();

    // Initial auto-open, then Spectator dismisses immediately.
    flow.sync_lifecycle(&base_snap(Some(c1)), &mut limbo, None);
    assert!(flow.open);
    assert!(!flow.choose_spectator(&mut limbo, Some(Team::Spectator)));
    assert!(!flow.open);

    // Spectator Deploy button reopens Step 1.
    flow.reopen_for_deploy();
    assert!(flow.open);
    assert_eq!(flow.step, JoinStep::Team);

    // Opening classic Limbo Menu (`L`) immediately yields without fighting.
    let mut limbo_open = base_snap(Some(c1));
    limbo_open.limbo_open = true;
    flow.sync_lifecycle(&limbo_open, &mut limbo, None);
    assert!(!flow.open);

    // Choosing Spectator while on a playable team signals `team s 0 0 0` commit.
    flow.reopen_for_deploy();
    assert!(flow.choose_spectator(&mut limbo, Some(Team::Allies)));
    assert_eq!(limbo.selected_team, Team::Spectator);
    assert!(!flow.open);
}

#[test]
fn rejection_classifier_ignores_normal_messages_and_catches_server_denials() {
    assert_eq!(
        classify_deploy_rejection("[lon]^1Axis team is locked![lof]\n"),
        Some("Axis team is locked!".to_owned())
    );
    assert_eq!(
        classify_deploy_rejection("^3Too many Panzerfausts on this team."),
        Some("Too many Panzerfausts on this team.".to_owned())
    );
    assert_eq!(classify_deploy_rejection("Player joined the Allies."), None);
    assert_eq!(
        classify_deploy_rejection("You will spawn as an Allies Medic with a Thompson."),
        None
    );
    assert_eq!(classify_deploy_rejection("Objective destroyed!"), None);
}

#[test]
fn fixed_grid_widths_never_overflow_and_cover_every_class_loadout() {
    for win_w in [JOIN_FLOW_MIN_WIDTH, 630.0, JOIN_FLOW_MAX_WIDTH] {
        let content_w = win_w - JOIN_FLOW_WINDOW_INSET;
        let sub_w = content_w - 8.0;

        for (avail, cols, gap) in [
            (content_w, JoinStep::ALL.len(), 6.0),
            (sub_w, 3, CARD_GRID_GAP),
            (sub_w, WEAPON_GRID_COLS, CARD_GRID_GAP),
            (sub_w, 2, 12.0),
        ] {
            let card_w = fixed_grid_card_width(avail, cols, gap);
            let row_w = card_w * (cols as f32) + gap * ((cols - 1) as f32);
            assert!(
                row_w <= avail,
                "row width {row_w} must not exceed available width {avail}"
            );
        }
    }

    // Exact pixel alignment at min and max modal widths.
    let max_sub_w = JOIN_FLOW_MAX_WIDTH - JOIN_FLOW_WINDOW_INSET - 8.0;
    let max_card_w = fixed_grid_card_width(max_sub_w, WEAPON_GRID_COLS, CARD_GRID_GAP);
    assert_eq!(
        max_card_w * (WEAPON_GRID_COLS as f32) + CARD_GRID_GAP * ((WEAPON_GRID_COLS - 1) as f32),
        max_sub_w
    );

    // Every class/team/game loadout fits cleanly into 1..=2 primary rows and 1 secondary row.
    for game in [ServerGame::Etmain, ServerGame::Legacy] {
        for team in [Team::Allies, Team::Axis] {
            for class in PlayerClass::ALL {
                let primaries = class.primary_weapons_in(team, game);
                assert!(!primaries.is_empty());
                assert!(primaries.chunks(WEAPON_GRID_COLS).count() <= 2);

                let secondaries = secondary_weapons_for(cg_team(team), cg_class(class));
                assert!(!secondaries.is_empty());
                assert_eq!(secondaries.chunks(WEAPON_GRID_COLS).count(), 1);
            }
        }
    }
}

#[test]
fn joining_outside_the_flow_closes_it_once_spawned() {
    let mut flow = JoinFlowState::default();
    let mut limbo = LimboViewModel::default();
    let ready = base_snap(Some(conn(2002)));
    flow.sync_lifecycle(&ready, &mut limbo, None);
    assert!(flow.open);

    // Console `team r 1`: on Axis but still waiting to spawn, the flow stays up.
    let mut joined = ready;
    joined.local_team = Some(Team::Axis);
    flow.sync_lifecycle(&joined, &mut limbo, None);
    assert!(flow.open);

    // Spawned: the flow gets out of the way and does not come back.
    joined.local_alive = true;
    flow.sync_lifecycle(&joined, &mut limbo, None);
    assert!(!flow.open);
    flow.sync_lifecycle(&joined, &mut limbo, None);
    assert!(!flow.open);
}

#[test]
fn connection_interrupted_pauses_deploy_submit_timeout() {
    let c1 = conn(88);
    let mut flow = JoinFlowState {
        open: true,
        step: JoinStep::Deploy,
        chosen_team: Some(Team::Allies),
        handled_connection: Some(c1),
        handled_server_id: Some(1),
        ..JoinFlowState::default()
    };
    let mut limbo = LimboViewModel {
        selected_team: Team::Allies,
        selected_class: PlayerClass::CovertOps,
        selected_weapon: "FG42".to_owned(),
        ..LimboViewModel::default()
    };
    let avail = TeamJoinAvailability::default();
    assert!(flow.begin_deploy(&mut limbo, None, &avail, 10.0));

    // Past the 3s timeout while `Connection Interrupted`: stays Submitting instead of
    // fabricating a loadout rejection, and refreshes the timer so link recovery gets a full
    // confirmation window.
    let mut interrupted = base_snap(Some(c1));
    interrupted.interrupted = true;
    interrupted.now_secs = 10.0 + DEPLOY_SUBMIT_TIMEOUT_SECS + 5.0;
    flow.sync_lifecycle(&interrupted, &mut limbo, None);
    assert!(matches!(
        flow.deploy_status,
        DeployStatus::Submitting { .. }
    ));

    // Right after recovery (1s later), still waiting; only times out 3s after recovery.
    let mut recovered = interrupted;
    recovered.interrupted = false;
    recovered.now_secs = interrupted.now_secs + 1.0;
    flow.sync_lifecycle(&recovered, &mut limbo, None);
    assert!(matches!(
        flow.deploy_status,
        DeployStatus::Submitting { .. }
    ));

    recovered.now_secs = interrupted.now_secs + DEPLOY_SUBMIT_TIMEOUT_SECS + 0.1;
    flow.sync_lifecycle(&recovered, &mut limbo, None);
    assert!(matches!(flow.deploy_status, DeployStatus::Rejected { .. }));
}

#[test]
fn resolve_local_team_and_alive_uses_pers_team_fallback_and_excludes_follow_cam() {
    // Player spawned as Allies Covert Ops (`PERS_TEAM = 2`, `110 HP`), even when `CS_PLAYERS`
    // was cleared (e.g. mid-drop) or still lags on Spectator.
    let mut ps = PlayerState {
        client_num: 0,
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = 2;
    ps.stats[STAT_HEALTH] = 110;

    let cleared_state = state_with(&[], 0, "");
    assert_eq!(
        resolve_local_team_and_alive(Some(&cleared_state), Some(&ps)),
        (Some(Team::Allies), true)
    );

    let stale_spec = state_with(&[(0, "\\n\\Player\\t\\3\\c\\0\\w\\0")], 0, "");
    assert_eq!(
        resolve_local_team_and_alive(Some(&stale_spec), Some(&ps)),
        (Some(Team::Allies), true)
    );

    // Spectator following a living Allies player (`PMF_FOLLOW`, another `client_num`): must stay
    // Spectator and not alive.
    let mut following_ps = ps;
    following_ps.client_num = 4;
    following_ps.pm_flags = PmFlags::FOLLOW.bits() as i32;
    assert_eq!(
        resolve_local_team_and_alive(Some(&stale_spec), Some(&following_ps)),
        (Some(Team::Spectator), false)
    );
}
