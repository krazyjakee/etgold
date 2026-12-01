use super::*;

const FOLLOW: i32 = 0x1000;
const LIMBO: i32 = 0x4000;

fn keys() -> SpectatorKeys {
    SpectatorKeys::default()
}

fn view() -> SpectatorView {
    SpectatorView {
        local_client_num: 0,
        ps_client_num: 0,
        health: 100,
        ps_team: 1,
        local_team: CgTeam::Axis,
        followed_name: "^1Bob".to_owned(),
        respawns_left: -1,
        respawns_penalty: -1,
        local_reinf_secs: 7,
        followed_reinf_secs: 5,
        followed_deploy_secs: 30,
        ..SpectatorView::default()
    }
}

#[test]
fn alive_player_sees_nothing() {
    assert_eq!(
        spectator_hud_text(&view(), &keys(), true),
        SpectatorHudText::default()
    );
}

#[test]
fn spectator_following_shows_name_and_help() {
    let v = SpectatorView {
        ps_client_num: 4,
        pm_flags: FOLLOW,
        local_team: CgTeam::Spectator,
        ..view()
    };
    let t = spectator_hud_text(&v, &keys(), true);
    assert_eq!(t.follow, ["Following ^1Bob"]);
    // The followed player's ps carries their team, so the spectator help is hidden.
    assert!(t.help.is_empty());
    assert!(t.limbo.is_empty());

    let free = SpectatorView {
        ps_team: TEAM_SPECTATOR,
        local_team: CgTeam::Spectator,
        ..view()
    };
    let t = spectator_hud_text(&free, &keys(), true);
    assert_eq!(t.status.as_deref(), Some("SPECTATOR"));
    assert_eq!(t.help.len(), 3);
    assert_eq!(t.help[1], "Press MOUSE1 to follow next player");
}

#[test]
fn spec_help_zero_hides_the_help() {
    let free = SpectatorView {
        ps_team: TEAM_SPECTATOR,
        ..view()
    };
    assert!(spectator_hud_text(&free, &keys(), false).help.is_empty());
}

#[test]
fn wounded_shows_tapout_prompt_and_countdown() {
    let v = SpectatorView {
        health: 0,
        ..view()
    };
    let t = spectator_hud_text(&v, &keys(), true);
    assert_eq!(t.limbo, ["Waiting for medic · Deploying in ^37s"]);
    assert_eq!(
        t.limbo_hint,
        Some(("SPACE".to_owned(), "Reinforce".to_owned()))
    );

    let urgent = SpectatorView {
        health: 0,
        local_reinf_secs: 2,
        ..view()
    };
    assert_eq!(
        spectator_hud_text(&urgent, &keys(), true).limbo,
        ["Waiting for medic · Deploying in ^12s"]
    );

    let last = SpectatorView {
        health: 0,
        respawns_left: 0,
        ..view()
    };
    let t = spectator_hud_text(&last, &keys(), true);
    assert_eq!(t.limbo, ["Waiting for medic · No reinforcements"]);
    assert_eq!(
        t.limbo_hint,
        Some(("SPACE".to_owned(), "Tap out".to_owned()))
    );

    let lms = SpectatorView {
        health: 0,
        lms: true,
        ..view()
    };
    let t = spectator_hud_text(&lms, &keys(), true);
    assert_eq!(t.limbo, ["Waiting for medic"]);
    assert_eq!(t.limbo_hint, None);
}

#[test]
fn limbo_follow_shows_deploy_countdown() {
    let v = SpectatorView {
        health: 0,
        ps_client_num: 3,
        pm_flags: FOLLOW | LIMBO,
        ..view()
    };
    let t = spectator_hud_text(&v, &keys(), true);
    assert_eq!(
        t.follow,
        ["Deploying in ^35 ^*seconds", "(Following ^1Bob^*)"]
    );
    assert!(t.limbo.is_empty());
    assert_eq!(t.help.len(), 3);

    let bonus = SpectatorView {
        respawns_left: 0,
        respawns_penalty: 1,
        ..v.clone()
    };
    assert_eq!(
        spectator_hud_text(&bonus, &keys(), true).follow[0],
        "Bonus Life! Deploying in ^335 ^*seconds"
    );
    let none = SpectatorView {
        respawns_left: 0,
        ..v
    };
    assert_eq!(
        spectator_hud_text(&none, &keys(), true).follow[0],
        "No more deployments this round"
    );
}

#[test]
fn multiview_help_and_viewing_line() {
    let free = SpectatorView {
        ps_team: TEAM_SPECTATOR,
        local_team: CgTeam::Spectator,
        mv_allowed: true,
        ..view()
    };
    let t = spectator_hud_text(&free, &keys(), true);
    assert_eq!(t.help.len(), 4);
    assert_eq!(t.help[3], "Press (mvactivate) to activate multiview mode");
    let mv = SpectatorView {
        mv_active: true,
        mv_viewing: Some("^1Bob".to_owned()),
        pm_flags: FOLLOW,
        ..free
    };
    let t = spectator_hud_text(&mv, &keys(), true);
    assert_eq!(t.help[3], "Press (mvactivate) to disable multiview mode");
    assert_eq!(t.follow, ["Viewing ^1Bob"]);
}

#[test]
fn shoutcasters_get_no_help_but_float_health() {
    let caster = SpectatorView {
        ps_client_num: 4,
        pm_flags: FOLLOW,
        local_team: CgTeam::Spectator,
        shoutcaster: true,
        ..view()
    };
    let t = spectator_hud_text(&caster, &keys(), true);
    assert!(t.help.is_empty());
    assert!(t.follow.is_empty());
    // Following as a shoutcaster still draws floating info; plain followers do not.
    assert!(draw_float_info(&caster));
    assert!(!draw_float_info(&SpectatorView {
        shoutcaster: false,
        ..caster
    }));

    assert_eq!(
        float_text("^1Bob", 2, 0, CgTeam::Axis, 80).as_deref(),
        Some("^1Bob")
    );
    assert_eq!(
        float_text("^1Bob", 1, 1, CgTeam::Axis, 80).as_deref(),
        Some("Bob ^180hp")
    );
    assert_eq!(
        float_text("Al", 0, 1, CgTeam::Allies, 55).as_deref(),
        Some("^$55hp")
    );
    assert_eq!(float_text("Al", 0, 2, CgTeam::Allies, 55), None);
    assert_eq!(float_text("Al", 0, 0, CgTeam::Allies, 55), None);
}

#[test]
fn nameplates_follow_cg_draw_spectator_names() {
    assert_eq!(nameplate_text("^1Bo^7b", 1), "Bob");
    assert_eq!(nameplate_text("^1Bo^7b", 2), "^1Bo^7b");
}

#[test]
fn spectator_deploy_prompt_shows_only_for_live_non_shoutcaster_spectators() {
    let free_spec = SpectatorView {
        ps_team: TEAM_SPECTATOR,
        local_team: CgTeam::Spectator,
        ..view()
    };
    let follow_spec = SpectatorView {
        ps_client_num: 4,
        pm_flags: FOLLOW,
        ps_team: 1,
        local_team: CgTeam::Spectator,
        ..view()
    };
    assert!(show_spectator_deploy_prompt(&free_spec, true, false));
    assert!(show_spectator_deploy_prompt(&follow_spec, true, false));
    assert!(!show_spectator_deploy_prompt(&free_spec, false, false));
    assert!(!show_spectator_deploy_prompt(&free_spec, true, true));

    let caster = SpectatorView {
        shoutcaster: true,
        ..free_spec
    };
    assert!(!show_spectator_deploy_prompt(&caster, true, false));
    assert!(!show_spectator_deploy_prompt(&view(), true, false));
}
