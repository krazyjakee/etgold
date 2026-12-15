use etgold_bsp::{
    ENAV_FORMAT_VERSION, EgwNavMesh, NAV_AREA_LADDER, NAV_AREA_OUTDOOR, NAV_AREA_WALKABLE,
    NavOffMeshLink, NavPoly, NavPolyRef, NavPolyVerts, NavTile, nav_area_with_gate_id,
};
use etgold_net::bot_debug::{BotDebugChunkAssembler, BotDebugLayers, DebugGateState, DebugLosRay};
use glam::Vec3;

use super::*;
use crate::bots::classic_modes::{
    ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalTeamMask, RouteBranch, RouteNode,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicNavState, NavPath, NavWaypoint};
use crate::bots::scheduler::{
    GoalReservationPhase, GoalSlotCaps, TeamBlackboard, blackboard_goal_id,
};

fn sample_navmesh() -> EgwNavMesh {
    let gate_flags = nav_area_with_gate_id(NAV_AREA_WALKABLE, 7);
    let tile = NavTile {
        tx: 0,
        ty: 0,
        mins: Vec3::new(0.0, 0.0, 0.0),
        maxs: Vec3::new(512.0, 512.0, 64.0),
        verts: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(128.0, 0.0, 0.0),
            Vec3::new(128.0, 128.0, 0.0),
            Vec3::new(0.0, 128.0, 0.0),
            Vec3::new(256.0, 0.0, 0.0),
            Vec3::new(256.0, 128.0, 0.0),
        ],
        polys: vec![
            NavPoly {
                verts: NavPolyVerts::from([0, 1, 2, 3]),
                mins: Vec3::new(0.0, 0.0, 0.0),
                maxs: Vec3::new(128.0, 128.0, 0.0),
                center: Vec3::new(64.0, 64.0, 0.0),
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE | NAV_AREA_OUTDOOR,
                clearance_radius: 18.0,
                first_link: 0,
                link_count: 0,
            },
            NavPoly {
                verts: NavPolyVerts::from([1, 4, 5, 2]),
                mins: Vec3::new(128.0, 0.0, 0.0),
                maxs: Vec3::new(256.0, 128.0, 0.0),
                center: Vec3::new(192.0, 64.0, 0.0),
                normal: Vec3::Z,
                area_flags: gate_flags,
                clearance_radius: 18.0,
                first_link: 0,
                link_count: 0,
            },
        ],
        links: Vec::new(),
    };
    EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size: 512.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::new(0.0, 0.0, 0.0),
        world_maxs: Vec3::new(512.0, 512.0, 160.0),
        tiles: vec![tile],
        offmesh_links: vec![NavOffMeshLink {
            start: Vec3::new(64.0, 64.0, 0.0),
            end: Vec3::new(64.0, 64.0, 128.0),
            radius: 24.0,
            area_flags: NAV_AREA_LADDER,
            bidirectional: true,
            start_poly: Some(NavPolyRef::new(0, 0)),
            end_poly: None,
        }],
    }
}

#[test]
fn disabled_publisher_is_strictly_noop_and_gates_classic_and_unauthorized_clients() {
    let mut publisher = BotDebugPublisher::new();
    assert!(!publisher.has_active_subscribers());

    let runtime = BotRuntime::new();
    let dyn_nav = DynamicNavState::new();
    let bb = TeamBlackboard::new();
    let view = BotDebugWorldView {
        server_time_ms: 1_000,
        navmesh: None,
        dynamic_nav: &dyn_nav,
        classic_goals: None,
        blackboard: &bb,
        runtime: &runtime,
        bot_inputs: &[],
        extra_route_edges: &[],
    };
    let mut cam_called = false;
    let published = publisher.publish_due_snapshots(&view, |_| {
        cam_called = true;
        Some(BotDebugCamera::default())
    });
    assert!(published.is_empty());
    assert!(!cam_called, "disabled publisher must never query cameras");

    // Classic / non-ETGold client must always be rejected even with sv_cheats 1.
    let classic_auth = BotDebugAuthContext {
        is_etgold_client: false,
        is_bot: false,
        sv_cheats: true,
        is_admin_or_dev: true,
    };
    assert!(
        publisher
            .set_subscription(0, classic_auth, BotDebugLayers::ALL, None, 1600.0)
            .is_err()
    );

    // Unauthorized ETGold client (no sv_cheats, not admin) must be rejected.
    let unauth = BotDebugAuthContext {
        is_etgold_client: true,
        is_bot: false,
        sv_cheats: false,
        is_admin_or_dev: false,
    };
    assert!(
        publisher
            .set_subscription(1, unauth, BotDebugLayers::NAV, None, 1600.0)
            .is_err()
    );
    assert!(!publisher.has_active_subscribers());
}

#[test]
fn authorized_subscriber_receives_full_bounded_zup_snapshot_and_chunk_roundtrip() {
    let nav = sample_navmesh();
    let mut runtime = BotRuntime::new();
    runtime
        .manager
        .dynamic_nav
        .set_team_door(NavPolyRef::new(0, 1), BotTeam::Axis, true);
    runtime
        .manager
        .register_bot_slot(2, BotTeam::Allies, Some(BotClass::Engineer), None, true)
        .expect("register bot");
    let nav_generation = runtime.manager.dynamic_nav.generation();
    if let Some(agent) = runtime.manager.agent_mut(2) {
        agent.goal = Some(Vec3::new(220.0, 64.0, 0.0));
        agent.locomotion.set_path(NavPath {
            waypoints: vec![
                NavWaypoint {
                    pos: Vec3::new(32.0, 32.0, 0.0),
                    area_flags: NAV_AREA_WALKABLE,
                    poly: Some(NavPolyRef::new(0, 0)),
                    offmesh_link: None,
                    is_offmesh_exit: false,
                },
                NavWaypoint {
                    pos: Vec3::new(220.0, 64.0, 0.0),
                    area_flags: NAV_AREA_WALKABLE,
                    poly: Some(NavPolyRef::new(0, 1)),
                    offmesh_link: None,
                    is_offmesh_exit: false,
                },
            ],
            corridor: vec![NavPolyRef::new(0, 0), NavPolyRef::new(0, 1)],
            total_cost: 190.0,
            partial: false,
            expansions: 2,
            nav_generation,
        });
    }

    let mut goals = ClassicMapGoals::default();
    let mut plant_goal = ClassicGoal::new(
        blackboard_goal_id("PLANT_Gate"),
        "PLANT_Gate",
        Vec3::new(200.0, 64.0, 16.0),
        0.9,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::PlantExplosive {
            attacker_team: GoalTeamMask::AlliesOnly,
            covert_satchel_ok: false,
            destroyed: false,
        },
    );
    plant_goal.props.aim_vectors.push(Vec3::X);
    goals.goals.push(plant_goal);
    goals.routes.add_node(
        RouteNode::new("ROUTE_flank_a", Vec3::new(100.0, 160.0, 0.0))
            .with_branch(RouteBranch::new("ROUTE_flank_b", 2.5)),
    );
    goals.routes.add_node(RouteNode::new(
        "ROUTE_flank_b",
        Vec3::new(180.0, 140.0, 0.0),
    ));
    goals
        .routes
        .add_goal_route("PLANT_Gate", vec![RouteBranch::new("ROUTE_flank_a", 3.0)]);

    let mut bb = TeamBlackboard::new();
    bb.set_goal_caps(BotTeam::Allies, goals.goals[0].id, GoalSlotCaps::new(2, 1));
    bb.reserve(
        BotTeam::Allies,
        2,
        goals.goals[0].id,
        GoalReservationPhase::InUse,
        1_000,
    );

    let bot_inputs = vec![BotDebugBotInput {
        slot: 2,
        origin: Vec3::new(40.0, 40.0, 0.0),
        health: 100,
        stalled_ms: Some(0),
        perceived_targets: 1,
        los_rays: vec![DebugLosRay {
            start: Vec3::new(40.0, 40.0, 48.0),
            end: Vec3::new(200.0, 64.0, 48.0),
            clear: true,
            target_slot: 5,
        }],
    }];

    let mut publisher = BotDebugPublisher::new();
    let auth = BotDebugAuthContext {
        is_etgold_client: true,
        is_bot: false,
        sv_cheats: true,
        is_admin_or_dev: false,
    };
    publisher
        .set_subscription(0, auth, BotDebugLayers::ALL, Some(2), 1_024.0)
        .expect("subscribe");

    let view = BotDebugWorldView {
        server_time_ms: 5_000,
        navmesh: Some(&nav),
        dynamic_nav: &runtime.manager.dynamic_nav,
        classic_goals: Some(&goals),
        blackboard: &bb,
        runtime: &runtime,
        bot_inputs: &bot_inputs,
        extra_route_edges: &[],
    };
    let packets = publisher.publish_due_snapshots(&view, |_| {
        Some(BotDebugCamera {
            origin: Vec3::new(64.0, 64.0, 64.0),
            forward: Vec3::X,
        })
    });
    assert_eq!(packets.len(), 1);
    assert_eq!(packets[0].0, 0);

    let mut asm = BotDebugChunkAssembler::new();
    let mut decoded = None;
    for cmd in &packets[0].1 {
        if let Some(s) = asm.ingest_server_command(cmd).expect("decode chunk") {
            decoded = Some(s);
        }
    }
    let snap = decoded.expect("snapshot decoded");
    assert_eq!(snap.nav_polys.len(), 2);
    assert_eq!(snap.gates.len(), 1);
    assert_eq!(snap.gates[0].gate_id, 7);
    assert_eq!(snap.gates[0].state, DebugGateState::TeamAxisCovertOk);
    assert_eq!(snap.offmesh_links.len(), 1);
    assert!(snap.route_edges.len() >= 2);
    assert_eq!(snap.goals.len(), 1);
    assert_eq!(snap.goals[0].users_in_use, 1);
    assert_eq!(snap.goals[0].max_in_use, 1);
    assert_eq!(snap.selected_path.len(), 2);
    assert_eq!(snap.los_rays.len(), 1);
    assert_eq!(snap.bots.len(), 1);
    assert_eq!(snap.bots[0].slot, 2);

    // Immediately publishing again within publish_interval_ms emits nothing.
    let second = publisher.publish_due_snapshots(&view, |_| {
        Some(BotDebugCamera {
            origin: Vec3::new(64.0, 64.0, 64.0),
            forward: Vec3::X,
        })
    });
    assert!(second.is_empty());
}

#[test]
fn interactive_authoring_adds_goals_and_routes_at_admin_camera() {
    let mut publisher = BotDebugPublisher::new();
    let mut goals = ClassicMapGoals::default();
    let auth = BotDebugAuthContext {
        is_etgold_client: true,
        is_bot: false,
        sv_cheats: false,
        is_admin_or_dev: true,
    };
    let cam = BotDebugCamera {
        origin: Vec3::new(320.0, -160.0, 48.0),
        forward: Vec3::Y,
    };

    let msg = publisher
        .handle_client_command(
            0,
            auth,
            "botdebug author addgoal defend DEFEND_Courtyard 96",
            cam,
            Some(&mut goals),
        )
        .expect("addgoal");
    assert!(msg.contains("DEFEND_Courtyard"));
    assert_eq!(goals.goals.len(), 1);
    assert_eq!(goals.goals[0].props.radius, 96.0);
    assert_eq!(goals.goals[0].props.aim_vectors, vec![Vec3::Y]);

    publisher
        .handle_client_command(
            0,
            auth,
            "botdebug author addroute ROUTE_Courtyard",
            cam,
            Some(&mut goals),
        )
        .expect("addroute");
    publisher
        .handle_client_command(
            0,
            auth,
            "botdebug author linkroute DEFEND_Courtyard ROUTE_Courtyard 2.5",
            cam,
            Some(&mut goals),
        )
        .expect("linkroute");
    assert!(goals.routes.node("ROUTE_Courtyard").is_some());
    assert!(!goals.routes.is_empty());

    publisher
        .handle_client_command(
            0,
            auth,
            "botdebug author toggle DEFEND_Courtyard 0",
            cam,
            Some(&mut goals),
        )
        .expect("toggle off");
    assert!(!goals.goals[0].active);
}
