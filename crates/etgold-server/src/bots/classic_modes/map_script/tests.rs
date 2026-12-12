use super::*;
use crate::bots::classic_modes::events::ServerCommandChannel;

const SAMPLE_GOLDRUSH_LIKE_SCRIPT: &str = r#"
// Sample multi-stage Goldrush/Oasis hybrid W:ET map script
game_manager
{
    spawn
    {
        wm_set_defending_team 0
        wm_number_of_objectives 4
        wm_set_main_objective 1 0
        wm_set_main_objective 1 1
        setautospawn "Allied Courtyard" 1
        setautospawn "Axis Depot" 0
        setstate bank_doors_toi invisible
        setstate truck_barrier_1 underconstruction
        setstate tank_depot_wobj invisible
    }

    trigger tank_past_barrier1
    {
        wm_objective_status 2 1 1
        wm_set_main_objective 3 0
        wm_set_main_objective 3 1
        setautospawn "Tank Depot" 1
        setstate tank_depot_wobj default
        setstate bank_doors_toi default
        wm_announce "The Tank is past the first barrier!"
    }
}

old_city_wall
{
    spawn
    {
        wait 200
    }

    death
    {
        wm_announce "^3Allies have breached the Old City wall!"
        wm_objective_status 1 1 1
        wm_set_main_objective 2 0
        wm_set_main_objective 2 1
        setautospawn "Old City" 1
        setstate old_city_spawns default
        setstate tank_barrier_1 default
    }
}

tank
{
    trigger at_barrier1
    {
        trigger game_manager tank_past_barrier1
    }
}
"#;

#[test]
fn parses_multi_stage_wet_script_objective_chains_spawns_and_transitive_triggers() {
    let analysis = MapScriptAnalysis::parse(SAMPLE_GOLDRUSH_LIKE_SCRIPT);
    assert_eq!(analysis.defending_team, Some(BotTeam::Axis));
    assert_eq!(analysis.num_objectives, 4);
    assert_eq!(analysis.initial_main_objectives, [Some(1), Some(1)]);
    assert_eq!(
        analysis.initial_auto_spawns,
        [
            Some("Axis Depot".to_owned()),
            Some("Allied Courtyard".to_owned())
        ]
    );
    assert!(
        analysis
            .initial_states
            .contains(&("bank_doors_toi".to_owned(), MapScriptEntityState::Invisible))
    );
    assert!(analysis.initial_states.contains(&(
        "truck_barrier_1".to_owned(),
        MapScriptEntityState::UnderConstruction
    )));

    // Objective chain inferred in script progression order: 1 -> 3 / 2.
    assert_eq!(analysis.stage_index_for_objective(1), Some(0));
    assert!(analysis.objective_chain.contains(&2));
    assert!(analysis.objective_chain.contains(&3));

    // Live announcement matches `old_city_wall::death`.
    let wall_ev = BotTriggerEvent::ObjectiveAnnouncement {
        channel: ServerCommandChannel::WmAnnounce,
        raw_text: "^3Allies have breached the Old City wall!".to_owned(),
        clean_text: "Allies have breached the Old City wall!".to_owned(),
        level_time_ms: 45_000,
    };
    let matched = analysis.match_trigger_event(&wall_ev);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].source_block, "old_city_wall");
    assert!(matched[0].main_objectives.contains(&(BotTeam::Allies, 2)));
    assert!(
        matched[0]
            .auto_spawns
            .contains(&(BotTeam::Allies, "Old City".to_owned()))
    );
    assert!(
        matched[0]
            .unlocked_spawns
            .iter()
            .any(|s| s == "old_city_spawns")
    );

    // Transitive `tank::trigger at_barrier1 -> trigger game_manager tank_past_barrier1`
    // resolves `bank_doors_toi default` and `setautospawn "Tank Depot" 1`.
    let tank_tr = analysis
        .transitions
        .iter()
        .find(|t| t.source_block == "tank")
        .expect("transitive tank transition");
    assert!(tank_tr.main_objectives.contains(&(BotTeam::Allies, 3)));
    assert!(
        tank_tr
            .auto_spawns
            .contains(&(BotTeam::Allies, "Tank Depot".to_owned()))
    );
    assert!(
        tank_tr
            .entity_states
            .contains(&("bank_doors_toi".to_owned(), MapScriptEntityState::Default))
    );
}

#[test]
fn cyclic_triggers_and_malformed_scripts_never_panic_or_loop() {
    let evil = r#"
a {
    trigger loop_a {
        wm_announce "ping"
        trigger b loop_b
    }
}
b {
    trigger loop_b {
        wm_announce "pong"
        trigger a loop_a
    }
}
broken_block { {{{{{{{{{{{{{{{{{{{{{{{{{{ "unterminated string
"#;
    let analysis = MapScriptAnalysis::parse(evil);
    assert!(analysis.transitions.len() >= 2);
    let a_tr = analysis
        .transitions
        .iter()
        .find(|t| t.source_block == "a")
        .expect("block a");
    assert!(a_tr.announcements.contains(&"ping".to_owned()));
    assert!(a_tr.announcements.contains(&"pong".to_owned()));
}
