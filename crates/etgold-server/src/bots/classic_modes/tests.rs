use std::collections::HashMap;

use etgold_bsp::BspEntity;
use glam::Vec3;

use super::*;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::TeamBlackboard;

fn ent(pairs: &[(&str, &str)]) -> BspEntity {
    let mut properties = HashMap::new();
    for &(k, v) in pairs {
        properties.insert(k.to_owned(), v.to_owned());
    }
    BspEntity { properties }
}

fn base_ctx(team: BotTeam, class: BotClass) -> ClassicBotContext {
    ClassicBotContext {
        client_num: 1,
        team,
        class,
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        ammo_fraction: 1.0,
        carrying_goal_id: None,
        has_dynamite: true,
        has_satchel: true,
        squad_anchor: None,
        now_ms: 10_000,
    }
}

#[test]
fn zero_script_discovery_synthesizes_goldrush_and_radar_style_entities() {
    let entities = vec![
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "tank_body"),
            ("track", "Allied Tank"),
            ("spawnflags", "18"),
            ("origin", "200 0 0"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("targetname", "tank_body"),
            ("scriptname", "tank"),
        ]),
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "allied_cp"),
            ("track", "Command Post"),
            ("spawnflags", "4"),
            ("origin", "400 100 0"),
        ]),
        ent(&[
            ("classname", "func_constructible"),
            ("targetname", "allied_cp"),
        ]),
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "main_radar"),
            ("track", "West Radar"),
            ("spawnflags", "1"),
            ("origin", "900 300 0"),
        ]),
        ent(&[
            ("classname", "func_explosive"),
            ("targetname", "main_radar"),
            ("spawnflags", "16"),
        ]),
        ent(&[
            ("classname", "team_WOLF_checkpoint"),
            ("targetname", "forward_flag"),
            ("spawnflags", "1"),
            ("origin", "500 -200 0"),
        ]),
        ent(&[
            ("classname", "team_WOLF_objective"),
            ("description", "Allied Base"),
            ("spawnflags", "2"),
            ("origin", "-1000 0 0"),
        ]),
        ent(&[
            ("classname", "team_WOLF_objective"),
            ("description", "Forward Bunker"),
            ("spawnflags", "2"),
            ("origin", "480 -180 0"),
        ]),
        ent(&[
            ("classname", "team_CTF_redflag"),
            ("message", "Gold Crate"),
            ("origin", "1200 0 0"),
        ]),
        ent(&[
            ("classname", "trigger_flagonly_multiple"),
            ("targetname", "truck_dropoff"),
            ("spawnflags", "2"),
            ("origin", "1500 0 0"),
        ]),
        ent(&[
            ("classname", "misc_mg42"),
            ("targetname", "axis_mg42"),
            ("origin", "700 400 64"),
            ("angle", "180"),
            ("harc", "60"),
        ]),
        ent(&[
            ("classname", "trigger_heal"),
            ("targetname", "health_cab"),
            ("origin", "100 100 0"),
            ("healthtotal", "25"),
        ]),
        ent(&[
            ("classname", "trigger_ammo"),
            ("targetname", "ammo_cab"),
            ("origin", "140 100 0"),
            ("ammototal", "25"),
        ]),
        ent(&[
            ("classname", "func_button"),
            ("target", "depot_gate"),
            ("origin", "300 -100 32"),
        ]),
    ];

    let map_goals = discover_classic_goals(&entities);
    assert_eq!(map_goals.spawns.len(), 2);
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::EscortVehicle { .. }))
    );
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::BuildConstructible {
            is_command_post: true,
            ..
        }
    )));
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::PlantExplosive {
            covert_satchel_ok: true,
            ..
        }
    )));
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::CarryableFlag {
            paired_dropoff_id: Some(_),
            ..
        }
    )));
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::StaticEmplacement { .. }))
    );
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::Cabinet {
            kind: CabinetKind::Health,
            ..
        }
    )));
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::InteractiveSwitch { .. }))
    );

    let spawn = map_goals
        .select_optimal_spawn(BotTeam::Allies)
        .expect("allied spawn");
    assert_eq!(spawn.name, "Forward Bunker");
}

#[test]
fn bot_toml_hints_augment_zero_script_goals_cleanly() {
    let toml = r#"
        # Custom hints for a community map
        [[spot]]
        name = "church_snipe"
        kind = "snipe"
        team = "axis"
        class = "covertops"
        pos = [128.0, 256.0, 96.0]
        aim = [1.0, 0.0, 0.0]
        priority = 0.95
        max_users = 1

        [[spot]]
        name = "bridge_mortar"
        kind = "mortar"
        team = "allies"
        class = "soldier"
        pos = [-512.0, 64.0, 32.0]
        priority = 0.80
    "#;
    let hints = ClassicBotHints::parse_toml(toml).expect("parse .bot.toml");
    assert_eq!(hints.spots.len(), 2);
    assert_eq!(hints.spots[0].kind, BotHintSpotKind::Snipe);
    assert_eq!(hints.spots[0].preferred_class, Some(BotClass::CovertOps));

    let mut map_goals = ClassicMapGoals::default();
    map_goals.apply_hints(&hints);
    let mut bb = TeamBlackboard::new();
    map_goals.configure_blackboard_caps(&mut bb);

    let ctx = base_ctx(BotTeam::Axis, BotClass::CovertOps);
    let decision = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::Objective)
        .expect("snipe spot decision");
    assert_eq!(decision.action, ClassicActionKind::HoldTacticalSpot);
    assert_eq!(decision.target_pos, Vec3::new(128.0, 256.0, 96.0));
}

#[test]
fn carryable_lifecycle_pickup_deliver_escort_and_return() {
    let entities = vec![
        ent(&[
            ("classname", "team_CTF_redflag"),
            ("message", "Secret Docs"),
            ("origin", "100 0 0"),
        ]),
        ent(&[
            ("classname", "trigger_flagonly_multiple"),
            ("targetname", "transmitter"),
            ("spawnflags", "2"),
            ("origin", "800 0 0"),
        ]),
    ];
    let mut map_goals = discover_classic_goals(&entities);
    let bb = TeamBlackboard::new();

    let allied_ctx = base_ctx(BotTeam::Allies, BotClass::Medic);
    let pick = map_goals
        .select_goal(&allied_ctx, &bb, ClassicGameMode::Objective)
        .expect("pickup");
    assert_eq!(pick.action, ClassicActionKind::PickupCarryable);

    let mut carrier_ctx = allied_ctx;
    carrier_ctx.carrying_goal_id = Some(pick.goal_id);
    let deliver = map_goals
        .select_goal(&carrier_ctx, &bb, ClassicGameMode::Objective)
        .expect("deliver");
    assert_eq!(deliver.action, ClassicActionKind::DeliverCarryable);
    assert_eq!(deliver.target_pos, Vec3::new(800.0, 0.0, 0.0));

    if let Some(goal) = map_goals.goal_mut(pick.goal_id)
        && let ClassicGoalKind::CarryableFlag { state, .. } = &mut goal.kind
    {
        *state = CarryableState::Carried {
            carrier_slot: 1,
            carrier_team: BotTeam::Allies,
            pos: Vec3::new(400.0, 0.0, 0.0),
        };
    }
    let mut teammate_ctx = base_ctx(BotTeam::Allies, BotClass::Soldier);
    teammate_ctx.client_num = 2;
    let escort = map_goals
        .select_goal(&teammate_ctx, &bb, ClassicGameMode::Objective)
        .expect("escort");
    assert_eq!(escort.action, ClassicActionKind::EscortCarrier);

    let mut axis_ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
    axis_ctx.client_num = 3;
    let chase = map_goals
        .select_goal(&axis_ctx, &bb, ClassicGameMode::Objective)
        .expect("chase");
    assert_eq!(chase.action, ClassicActionKind::ReturnDroppedCarryable);
}

#[test]
fn engineer_defuses_hostile_dynamite_repairs_tank_and_uses_cabinets() {
    let entities = vec![
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "tank_body"),
            ("track", "Allied Tank"),
            ("spawnflags", "18"),
            ("origin", "200 0 0"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("targetname", "tank_body"),
            ("scriptname", "tank"),
        ]),
        ent(&[
            ("classname", "trigger_heal"),
            ("origin", "50 0 0"),
            ("healthtotal", "20"),
        ]),
    ];
    let mut map_goals = discover_classic_goals(&entities);
    let bb = TeamBlackboard::new();

    let tank_id = map_goals
        .goals
        .iter_mut()
        .find_map(|g| {
            if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut g.kind {
                *damaged = true;
                Some(g.id)
            } else {
                None
            }
        })
        .expect("tank");
    let eng_ctx = base_ctx(BotTeam::Allies, BotClass::Engineer);
    let repair = map_goals
        .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
        .expect("repair");
    assert_eq!(repair.action, ClassicActionKind::RepairVehicle);

    map_goals.armed_dynamite.push(ArmedDynamite {
        goal_id: tank_id,
        planter_team: BotTeam::Axis,
        pos: Vec3::new(150.0, 0.0, 0.0),
        fuse_remaining_ms: 8_000,
    });
    let defuse = map_goals
        .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
        .expect("defuse");
    assert_eq!(defuse.action, ClassicActionKind::DefuseHostileDynamite);

    map_goals.armed_dynamite.clear();
    let mut hurt_axis = base_ctx(BotTeam::Axis, BotClass::Medic);
    hurt_axis.health = 25;
    let cab = map_goals
        .select_goal(&hurt_axis, &bb, ClassicGameMode::Campaign)
        .expect("health cabinet");
    assert_eq!(cab.action, ClassicActionKind::UseHealthCabinet);
}

#[test]
fn mg42_controller_scans_arc_manages_heat_and_dismounts_when_flanked() {
    let mut ctrl = EmplacementController::new(EmplacementArcParams {
        center_yaw_deg: 0.0,
        half_h_arc_deg: 55.0,
        min_pitch_deg: -30.0,
        max_pitch_deg: 30.0,
    });

    let idle = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 500,
        barrel_heat: 0.0,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[],
        incoming_damage_dir: None,
    });
    assert!(!idle.fire);
    assert!(!idle.dismount);
    assert!(
        ctrl.arc
            .contains_angles(idle.aim_angles_deg[0], idle.aim_angles_deg[1])
    );

    let engage = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.4,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
        incoming_damage_dir: None,
    });
    assert!(engage.fire);
    assert!(!engage.dismount);

    let hot = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.90,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
        incoming_damage_dir: None,
    });
    assert!(!hot.fire);
    assert!(!hot.dismount);

    let flanked = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.2,
        intact: true,
        health_fraction: 0.8,
        visible_enemies: &[],
        incoming_damage_dir: Some(Vec3::new(-1.0, 0.0, 0.0)),
    });
    assert!(flanked.dismount);
    assert_eq!(
        flanked.dismount_reason,
        Some(EmplacementDismountReason::FlankedOutsideArc)
    );
}

#[test]
fn lms_mode_uses_cohesive_squad_roaming() {
    let map_goals = ClassicMapGoals {
        roam_anchors: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1024.0, 0.0, 0.0),
            Vec3::new(1024.0, 1024.0, 0.0),
        ],
        ..ClassicMapGoals::default()
    };
    let bb = TeamBlackboard::new();
    let mut ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
    ctx.squad_anchor = Some(Vec3::new(900.0, 0.0, 0.0));

    let regroup = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
        .expect("lms regroup");
    assert_eq!(regroup.action, ClassicActionKind::LmsSquadRoam);
    assert_eq!(regroup.target_pos, Vec3::new(900.0, 0.0, 0.0));

    ctx.origin = Vec3::new(850.0, 0.0, 0.0);
    let roam = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
        .expect("lms roam");
    assert_eq!(roam.action, ClassicActionKind::LmsSquadRoam);
    assert!(map_goals.roam_anchors.contains(&roam.target_pos));
}

#[test]
fn world_observer_trigger_bus_and_player_transitions_sync_goals_in_one_tick() {
    use etgold_bsp::parse_entities;
    use etgold_net::PlayerState;
    use etgold_physics::{IbspCollisionWorld, PERS_TEAM, PmFlags, PmType, STAT_HEALTH};

    use crate::bots::runtime::BotPlayerObservation;

    let ent_str = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"func_constructible\"\n\"scriptname\" \"command_post\"\n\
         \"origin\" \"0 0 0\"\n\"spawnflags\" \"0\"\n}\n",
        "{\n\"classname\" \"func_explosive\"\n\"scriptname\" \"fuel_depot_gate\"\n\
         \"origin\" \"200 0 0\"\n}\n",
        "{\n\"classname\" \"team_WOLF_checkpoint\"\n\"scriptname\" \"old_city_flag\"\n\
         \"origin\" \"400 0 0\"\n\"spawnflags\" \"1\"\n}\n",
        "{\n\"classname\" \"script_mover\"\n\"scriptname\" \"tank\"\n\
         \"origin\" \"600 0 0\"\n\"spawnflags\" \"2\"\n}\n",
    );
    let parsed = parse_entities(ent_str).expect("parse entities");
    let mut goals = discover_classic_goals(&parsed);
    let mut observer = ClassicWorldObserver::from_bsp_entities(&parsed);
    let mut dyn_nav = crate::bots::DynamicNavState::new();
    let empty_world = IbspCollisionWorld::empty();

    let make_player = |alive: bool, wounded: bool, limbo: bool| {
        let mut ps = PlayerState {
            pm_type: if alive {
                PmType::Normal as i32
            } else {
                PmType::Dead as i32
            },
            pm_flags: if limbo {
                PmFlags::LIMBO.bits() as i32
            } else {
                0
            },
            origin: Vec3::new(100.0, 200.0, 0.0),
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = if alive {
            100
        } else if wounded {
            0
        } else {
            -40
        };
        ps.persistant[PERS_TEAM] = 2;
        BotPlayerObservation::from_player_state(1, false, ps, None, &empty_world)
    };

    // Tick 1: player alive, establish baseline vitals.
    observer.observe_frame(
        1_000,
        &[],
        &[make_player(true, false, false)],
        &[],
        None,
        &mut dyn_nav,
        Some(&mut goals),
    );

    // Tick 2: player gets downed (wounded) + map scripts emit announcements + armed dynamite near
    // fuel_depot_gate.
    observer.ingest_server_command(
        "wm_announce \"Allied Command Post constructed. Charge speed increased!\"",
        1_050,
    );
    observer.ingest_server_command("wm_announce \"Allies have captured the Old City!\"", 1_050);
    observer.ingest_server_command("wm_announce \"The Tank has been damaged!\"", 1_050);

    let dyn_charge = ArmedDynamite {
        goal_id: 0,
        planter_team: BotTeam::Allies,
        pos: Vec3::new(220.0, 10.0, 0.0),
        fuse_remaining_ms: 25_000,
    };
    let events = observer.observe_frame(
        1_050,
        &[],
        &[make_player(false, true, false)],
        &[dyn_charge],
        None,
        &mut dyn_nav,
        Some(&mut goals),
    );

    assert!(
        events
            .iter()
            .any(|e| matches!(e, BotTriggerEvent::PlayerDied { slot_idx: 1, .. }))
    );
    assert!(goals.goals.iter().any(|g| {
        g.name == "command_post"
            && matches!(g.kind, ClassicGoalKind::BuildConstructible { built: true, .. })
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "old_city_flag"
            && matches!(
                g.kind,
                ClassicGoalKind::CheckpointFlag {
                    owner: Some(BotTeam::Allies),
                    ..
                }
            )
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "tank" && matches!(g.kind, ClassicGoalKind::EscortVehicle { damaged: true, .. })
    }));
    let gate_id = goals
        .goals
        .iter()
        .find(|g| g.name == "fuel_depot_gate")
        .expect("gate goal")
        .id;
    assert_eq!(goals.armed_dynamite.len(), 1);
    assert_eq!(goals.armed_dynamite[0].goal_id, gate_id);

    // Tick 3: player revived (wounded -> alive) + tank repaired + gate destroyed.
    observer.ingest_server_command("wm_announce \"The Tank has been repaired!\"", 1_100);
    observer.ingest_server_command(
        "wm_announce \"Allies have destroyed the Fuel Depot Gate!\"",
        1_100,
    );
    let events_t3 = observer.observe_frame(
        1_100,
        &[],
        &[make_player(true, false, false)],
        &[],
        None,
        &mut dyn_nav,
        Some(&mut goals),
    );
    assert!(
        events_t3
            .iter()
            .any(|e| matches!(e, BotTriggerEvent::PlayerRevived { slot_idx: 1, .. }))
    );
    assert!(goals.goals.iter().any(|g| {
        g.name == "tank" && matches!(g.kind, ClassicGoalKind::EscortVehicle { damaged: false, .. })
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "fuel_depot_gate"
            && matches!(
                g.kind,
                ClassicGoalKind::PlantExplosive {
                    destroyed: true,
                    ..
                }
            )
    }));
}

#[test]
fn world_observer_team_door_toggles_covert_and_open_passability() {
    use etgold_bsp::{
        ENAV_FORMAT_VERSION, EgwNavMesh, NAV_AREA_WALKABLE, NavPoly, NavTile, parse_entities,
    };
    use etgold_net::EntityState;
    use etgold_physics::CONTENTS_SOLID;

    let ent_str = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"func_door\"\n\"targetname\" \"axis_team_door\"\n\
         \"allowteams\" \"axis\"\n\"model\" \"*3\"\n\"origin\" \"0 0 0\"\n}\n",
    );
    let parsed = parse_entities(ent_str).expect("parse entities");
    let mut observer = ClassicWorldObserver::from_bsp_entities(&parsed);
    let mut dyn_nav = crate::bots::DynamicNavState::new();

    let mins = Vec3::new(-32.0, -32.0, 0.0);
    let maxs = Vec3::new(32.0, 32.0, 96.0);
    let nav = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [-512.0, -512.0],
        tile_size: 1024.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::splat(-512.0),
        world_maxs: Vec3::splat(512.0),
        tiles: vec![NavTile {
            tx: 0,
            ty: 0,
            mins,
            maxs,
            verts: vec![
                Vec3::new(-32.0, -32.0, 0.0),
                Vec3::new(32.0, -32.0, 0.0),
                Vec3::new(32.0, 32.0, 0.0),
                Vec3::new(-32.0, 32.0, 0.0),
            ],
            polys: vec![NavPoly {
                verts: vec![0, 1, 2, 3],
                mins,
                maxs,
                center: Vec3::ZERO,
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE,
                clearance_radius: 32.0,
                first_link: 0,
                link_count: 0,
            }],
            links: Vec::new(),
        }],
        offmesh_links: Vec::new(),
    };
    let poly = etgold_bsp::NavPolyRef::new(0, 0);

    // Closed Axis door: Axis + disguised Allied Covert Ops pass; undisguised Allies are blocked.
    let closed_door = ObservedSharedEntity {
        entity: EntityState {
            number: 88,
            modelindex: 3,
            solid: 0x00FF_FFFF,
            ..EntityState::default()
        },
        linked: true,
        bmodel: true,
        contents: CONTENTS_SOLID,
        sv_flags: 0,
        absmin: mins,
        absmax: maxs,
        current_origin: Vec3::ZERO,
        current_angles: Vec3::ZERO,
        owner_num: 1023,
    };
    observer.correlate_inline_models(100, &[closed_door], Some(&nav), &mut dyn_nav);
    assert!(dyn_nav.is_poly_passable(poly, BotTeam::Axis, false));
    assert!(dyn_nav.is_poly_passable(poly, BotTeam::Allies, true));
    assert!(!dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));

    // Door slides open (+96 X): everyone can now pass through!
    let open_door = ObservedSharedEntity {
        entity: EntityState {
            number: 88,
            modelindex: 3,
            solid: 0x00FF_FFFF,
            ..EntityState::default()
        },
        linked: true,
        bmodel: true,
        contents: CONTENTS_SOLID,
        sv_flags: 0,
        absmin: mins + Vec3::new(96.0, 0.0, 0.0),
        absmax: maxs + Vec3::new(96.0, 0.0, 0.0),
        current_origin: Vec3::new(96.0, 0.0, 0.0),
        current_angles: Vec3::ZERO,
        owner_num: 1023,
    };
    observer.correlate_inline_models(200, &[open_door], Some(&nav), &mut dyn_nav);
    assert!(dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));
}
