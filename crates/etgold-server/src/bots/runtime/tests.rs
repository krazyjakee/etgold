use etgold_net::PlayerState;
use etgold_physics::{EgwCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH, STAT_PLAYER_CLASS};
use etgold_vfs::{Vfs, VfsConfig};

use super::*;
use crate::objectives::MapObjectives;

pub(super) fn bot_tick<'a>(
    world: &'a EgwCollisionWorld,
    players: &'a [BotPlayerObservation],
    tick: u64,
) -> BotWorldContext<'a> {
    BotWorldContext {
        tick,
        level_time_ms: 1_000 + tick as i32 * 50,
        dt_ms: 50,
        sv_fps: 20,
        human_count: 1,
        friendly_fire: false,
        world,
        navmesh: None,
        players,
        vehicles: &[],
        smoke_clouds: &[],
        hazards: &[],
        pickups: &[],
        armed_dynamite: &[],
        unarmed_dynamite: &[],
        team_landmines: (0, 0),
        map_objectives: &[],
        capture_flags: &[],
        carryable_tasks: &[],
        mg42_emplacements: &[],
    }
}

pub(super) fn auto_soldiers(
    world: &EgwCollisionWorld,
    count: usize,
) -> (BotRuntime, Vec<BotPlayerObservation>) {
    let mut runtime = BotRuntime::new();
    let mut players = Vec::new();
    for slot in 0..count {
        runtime
            .manager
            .register_bot_slot(slot, BotTeam::Allies, Some(BotClass::Soldier), None, false)
            .unwrap();
        runtime.on_bot_added(slot);
        runtime.manager.agent_mut(slot).unwrap().team_class_synced = true;
        let mut ps = PlayerState {
            pm_type: PmType::Normal as i32,
            origin: Vec3::X * (slot * 256) as f32,
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = 100;
        ps.persistant[PERS_TEAM] = 2;
        players.push(BotPlayerObservation::from_player_state(
            slot, true, ps, None, world,
        ));
    }
    (runtime, players)
}

#[test]
fn temporary_escort_tracks_the_player_at_a_distance_and_releases_the_path() {
    let world = EgwCollisionWorld::empty();
    let (mut runtime, mut players) = auto_soldiers(&world, 1);
    let mut leader = players[0].clone();
    leader.slot_idx = 1;
    leader.is_bot = false;
    leader.origin.x = 400.0;
    leader.velocity.x = 200.0;
    players.push(leader);
    runtime.on_human_team_message(
        true,
        1,
        BotTeam::Allies,
        players[1].origin,
        "CoverMe",
        1_000,
        None,
    );
    for tick in 0..2 {
        let _ = runtime.step_tick(&bot_tick(&world, &players, tick), None, None);
        let goal = runtime.manager.agent(0).unwrap().goal.unwrap();
        assert_eq!(
            goal,
            crate::bots::formation_follow_pos(players[1].origin, 0.0, 0)
        );
        players[1].origin.x += 100.0;
    }
    let _ = runtime.step_tick(&bot_tick(&world, &players, 170), None, None);
    let agent = runtime.manager.agent(0).unwrap();
    assert!(agent.goal.is_none() && agent.locomotion.path().is_none());
}

#[test]
fn native_tasks_work_without_static_objectives_and_skip_unavailable_bots() {
    let world = EgwCollisionWorld::empty();
    let (mut runtime, mut players) = auto_soldiers(&world, 3);
    let root = std::env::temp_dir().join(format!("etgold_task_map_{}", std::process::id()));
    let vfs = Vfs::mount(VfsConfig::new(&root, &root, "etmain")).unwrap();
    let flag = r#"{ "classname" "egw_capture_flag" "flag_id" "hill" "origin" "10 0 0" }"#;
    runtime.on_map_change("flag_only", flag, 2, false, &vfs);
    let flags = MapObjectives::from_entity_string(flag).bot_capture_flags();
    players[0].alive = false;
    players[0].wounded = true;
    players[1].alive = false;
    players[1].limbo = true;
    let ctx = BotWorldContext {
        capture_flags: &flags,
        ..bot_tick(&world, &players, 0)
    };
    let _ = runtime.step_tick(&ctx, None, None);
    assert_eq!(runtime.debug_job_label(0), "-");
    assert_eq!(runtime.debug_job_label(1), "-");
    assert_eq!(runtime.debug_job_label(2), "ObjFlag@hill");
    // Release the assignment on death, even between strategic passes.
    players[2].alive = false;
    players[2].wounded = true;
    let _ = runtime.step_tick(&bot_tick(&world, &players, 1), None, None);
    assert_eq!(runtime.debug_job_label(2), "-");
    players[2].alive = true;
    players[2].wounded = false;

    let items = r#"
{ "classname" "egw_carryable" "objective_id" "docs" "team" "allies" "origin" "0 0 0" }
{ "classname" "egw_dropoff_zone" "objective_id" "docs" "team" "allies" "origin" "800 0 0" }
"#;
    runtime.on_map_change("items_only", items, 2, false, &vfs);
    let tasks = MapObjectives::from_entity_string(items).bot_carryable_tasks();
    let ctx = BotWorldContext {
        carryable_tasks: &tasks,
        ..bot_tick(&world, &players, 0)
    };
    let _ = runtime.step_tick(&ctx, None, None);
    assert_eq!(runtime.debug_job_label(2), "ObjSteal@docs");

    let checkpoint = flag.replace("egw_capture_flag", "team_WOLF_checkpoint");
    runtime.on_map_change("classic", &checkpoint, 2, false, &vfs);
    assert!(runtime.egw_objective_map.is_none());
}

#[test]
fn class_request_waits_for_the_observed_class_and_does_not_repeat() {
    let world = EgwCollisionWorld::empty();
    let (mut runtime, mut players) = auto_soldiers(&world, 1);
    for tick in 0..2 {
        runtime.on_human_team_message(
            true,
            7,
            BotTeam::Allies,
            Vec3::ZERO,
            "NeedEngineer",
            1_000,
            None,
        );
        let batch = runtime.step_tick(&bot_tick(&world, &players, tick), None, None);
        let commands = &batch.actions[0].client_commands;
        assert_eq!(commands.iter().any(|cmd| cmd == "class e"), tick == 0);
        assert_eq!(runtime.manager.agent(0).unwrap().class, BotClass::Soldier);
    }
    let mut ps = PlayerState {
        pm_type: PmType::Normal as i32,
        origin: players[0].origin,
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    ps.persistant[PERS_TEAM] = 2;
    ps.stats[STAT_PLAYER_CLASS] = 2;
    players[0] = BotPlayerObservation::from_player_state(0, true, ps, None, &world);
    let _ = runtime.step_tick(&bot_tick(&world, &players, 2), None, None);
    assert_eq!(runtime.manager.agent(0).unwrap().class, BotClass::Engineer);
    assert!(runtime.brains[&0].pending_class.is_none());
}

#[test]
fn staggered_perception_delivers_a_single_event_to_both_batches() {
    use crate::bots::perception::SensoryEventKind;

    let world = EgwCollisionWorld::empty();
    let (mut runtime, players) = auto_soldiers(&world, 2);
    runtime.record_sensory_event(SensoryEvent {
        server_time_ms: 1_000,
        source_id: Some(7),
        source_team: Some(BotTeam::Axis),
        victim_id: None,
        origin: Vec3::X * 128.0,
        kind: SensoryEventKind::Gunfire,
    });
    let _ = runtime.step_tick(&bot_tick(&world, &players, 0), None, None);
    assert_eq!(
        runtime.perception_target_count(0) + runtime.perception_target_count(1),
        1
    );
    assert_eq!(runtime.sensory_events.len(), 1);
    let _ = runtime.step_tick(&bot_tick(&world, &players, 1), None, None);
    assert_eq!(runtime.perception_target_count(0), 1);
    assert_eq!(runtime.perception_target_count(1), 1);
    assert!(runtime.sensory_events.is_empty());
}

#[test]
fn wounded_bot_taps_out_only_in_the_observed_wave_window() {
    let world = EgwCollisionWorld::empty();
    let (mut runtime, mut players) = auto_soldiers(&world, 1);
    players[0].alive = false;
    players[0].wounded = true;
    for (tick, remaining) in [(0, 5_000), (1, 500)] {
        players[0].reinforce_remaining_ms = Some(remaining);
        let batch = runtime.step_tick(&bot_tick(&world, &players, tick), None, None);
        let commands = &batch.actions[0].client_commands;
        assert_eq!(commands.iter().any(|cmd| cmd == "limbo"), tick == 1);
    }
}
