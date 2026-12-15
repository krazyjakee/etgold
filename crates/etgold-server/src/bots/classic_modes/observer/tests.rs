use etgold_bsp::{
    ENAV_FORMAT_VERSION, NAV_AREA_WALKABLE, NavPoly, NavPolyVerts, NavTile, parse_entities,
};
use etgold_net::PlayerState;
use etgold_physics::{IbspCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH};

use super::trigger_sync::normalize_identifier;
use super::*;
use crate::bots::classic_modes::configstrings::CS_MULTI_SPAWNTARGETS;
use crate::bots::classic_modes::discover_classic_goals;
use crate::bots::classic_modes::types::{CarryableState, ClassicGoalKind};

fn make_single_poly_navmesh(mins: Vec3, maxs: Vec3) -> EgwNavMesh {
    EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [-2048.0, -2048.0],
        tile_size: 4096.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::splat(-2048.0),
        world_maxs: Vec3::splat(2048.0),
        tiles: vec![NavTile {
            tx: 0,
            ty: 0,
            mins,
            maxs,
            verts: vec![
                Vec3::new(mins.x, mins.y, mins.z),
                Vec3::new(maxs.x, mins.y, mins.z),
                Vec3::new(maxs.x, maxs.y, mins.z),
                Vec3::new(mins.x, maxs.y, mins.z),
            ],
            polys: vec![NavPoly {
                verts: NavPolyVerts::from([0, 1, 2, 3]),
                mins,
                maxs,
                center: (mins + maxs) * 0.5,
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE,
                clearance_radius: 32.0,
                first_link: 0,
                link_count: 0,
            }],
            links: Vec::new(),
        }],
        offmesh_links: Vec::new(),
    }
}

fn make_shared_bmodel(
    entity_num: i32,
    modelindex: i32,
    linked: bool,
    solid: bool,
    mins: Vec3,
    maxs: Vec3,
) -> ObservedSharedEntity {
    let mut es = EntityState {
        number: entity_num,
        modelindex,
        solid: if solid { 0x00FF_FFFF } else { 0 },
        e_flags: if solid { 0 } else { EF_NONSOLID_BMODEL },
        ..EntityState::default()
    };
    es.pos.tr_base = (mins + maxs) * 0.5;
    ObservedSharedEntity {
        entity: es,
        linked,
        bmodel: true,
        contents: if solid { CONTENTS_SOLID } else { 0 },
        sv_flags: 0,
        absmin: mins,
        absmax: maxs,
        current_origin: (mins + maxs) * 0.5,
        current_angles: Vec3::ZERO,
        owner_num: 1023,
    }
}

#[test]
fn inline_brush_correlation_toggles_dynamic_nav_gates_and_syncs_classic_goals() {
    let ent_str = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"func_constructible\"\n\"scriptname\" \"river_bridge\"\n\
         \"model\" \"*5\"\n\"origin\" \"100 100 0\"\n\"spawnflags\" \"8\"\n}\n",
        "{\n\"classname\" \"func_explosive\"\n\"scriptname\" \"old_city_wall\"\n\
         \"model\" \"*6\"\n\"origin\" \"500 100 0\"\n}\n",
        "{\n\"classname\" \"script_mover\"\n\"scriptname\" \"tank\"\n\
         \"model\" \"*7\"\n\"origin\" \"0 0 0\"\n\"spawnflags\" \"2\"\n}\n",
        "{\n\"classname\" \"team_CTF_redflag\"\n\"targetname\" \"gold_crate\"\n\
         \"origin\" \"800 0 0\"\n}\n",
        "{\n\"classname\" \"team_WOLF_objective\"\n\"description\" \"Old City\"\n\
         \"origin\" \"400 0 0\"\n\"spawnflags\" \"1\"\n}\n",
    );
    let parsed = parse_entities(ent_str).expect("parse entities");
    let mut goals = discover_classic_goals(&parsed);
    let mut observer = ClassicWorldObserver::from_bsp_entities(&parsed);
    let mut dyn_nav = DynamicNavState::new();

    // Navmesh covering the bridge at (50..150, 50..150, -16..32).
    let bridge_mins = Vec3::new(50.0, 50.0, -16.0);
    let bridge_maxs = Vec3::new(150.0, 150.0, 32.0);
    let nav = make_single_poly_navmesh(bridge_mins, bridge_maxs);
    let poly = NavPolyRef::new(0, 0);

    // Tick 1: bridge unbuilt, wall intact, tank at (200, 0, 0).
    let wall_mins = Vec3::new(450.0, 50.0, -16.0);
    let wall_maxs = Vec3::new(550.0, 150.0, 64.0);
    let tank_mins = Vec3::new(150.0, -40.0, 0.0);
    let tank_maxs = Vec3::new(250.0, 40.0, 80.0);
    let shared_t1 = vec![
        make_shared_bmodel(100, 5, false, false, bridge_mins, bridge_maxs),
        make_shared_bmodel(101, 6, true, true, wall_mins, wall_maxs),
        make_shared_bmodel(102, 7, true, true, tank_mins, tank_maxs),
    ];

    observer.observe_frame(
        1_000,
        &shared_t1,
        &[],
        &[],
        Some(&nav),
        &mut dyn_nav,
        Some(&mut goals),
    );
    assert!(!dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));
    assert!(!dyn_nav.is_poly_passable(poly, BotTeam::Axis, false));
    // Wall *6 overlaps 0 nav polys and should still be negatively cached.
    assert!(
        observer
            .gate_poly_cache
            .as_ref()
            .expect("gate cache")
            .polys_by_model
            .get(&6)
            .is_some_and(Vec::is_empty)
    );
    let gen1 = dyn_nav.generation();
    assert!(goals.goals.iter().any(|g| {
        g.name == "river_bridge"
            && matches!(
                g.kind,
                ClassicGoalKind::BuildConstructible { built: false, .. }
            )
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "old_city_wall"
            && matches!(
                g.kind,
                ClassicGoalKind::PlantExplosive {
                    destroyed: false,
                    ..
                }
            )
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "tank"
            && matches!(g.kind, ClassicGoalKind::EscortVehicle { .. })
            && g.pos.distance(Vec3::new(200.0, 0.0, 40.0)) < 1.0
    }));

    // Tick 2: bridge gets built (solid), wall blows (unlinked), Allies steal gold & flip spawn!
    let mut carrier_ps = PlayerState {
        pm_type: PmType::Normal as i32,
        origin: Vec3::new(900.0, 50.0, 0.0),
        ..PlayerState::default()
    };
    carrier_ps.stats[STAT_HEALTH] = 100;
    carrier_ps.persistant[PERS_TEAM] = 2;
    carrier_ps.powerups[5] = 99_000; // PW_REDFLAG
    let carrier = BotPlayerObservation::from_player_state(
        3,
        false,
        carrier_ps,
        None,
        &IbspCollisionWorld::empty(),
    );
    observer.ingest_configstring(CS_MULTI_SPAWNTARGETS + 1, r"\s\Old City\t\2", 1_050);

    let shared_t2 = vec![
        make_shared_bmodel(100, 5, true, true, bridge_mins, bridge_maxs),
        make_shared_bmodel(101, 6, false, false, wall_mins, wall_maxs),
        make_shared_bmodel(102, 7, true, true, tank_mins, tank_maxs),
    ];
    observer.observe_frame(
        1_050,
        &shared_t2,
        &[carrier],
        &[],
        Some(&nav),
        &mut dyn_nav,
        Some(&mut goals),
    );

    // Dynamic nav gate flips within 1 tick and bumps generation.
    assert!(dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));
    assert!(dyn_nav.is_poly_passable(poly, BotTeam::Axis, false));
    assert!(dyn_nav.generation() > gen1);

    // Bridge built, wall destroyed, gold carried by slot 3, forward spawn flipped to Allies!
    assert!(goals.goals.iter().any(|g| {
        g.name == "river_bridge"
            && matches!(
                g.kind,
                ClassicGoalKind::BuildConstructible { built: true, .. }
            )
    }));
    assert!(goals.goals.iter().any(|g| {
        g.name == "old_city_wall"
            && matches!(
                g.kind,
                ClassicGoalKind::PlantExplosive {
                    destroyed: true,
                    ..
                }
            )
    }));
    assert!(goals.goals.iter().any(|g| {
        matches!(
            g.kind,
            ClassicGoalKind::CarryableFlag {
                state: CarryableState::Carried {
                    carrier_slot: 3,
                    carrier_team: BotTeam::Allies,
                    ..
                },
                ..
            }
        )
    }));
    let old_city_spawn = goals
        .spawns
        .iter()
        .find(|s| s.name == "Old City")
        .expect("Old City spawn");
    assert_eq!(old_city_spawn.owner, BotTeam::Allies);
    assert_eq!(old_city_spawn.entity_index, 2);
    assert!(old_city_spawn.active);
}

#[test]
fn normalize_identifier_trims_in_place() {
    assert_eq!(normalize_identifier("  Old_City-Wall!!  "), "old city wall");
    assert_eq!(normalize_identifier("___"), "");
    assert_eq!(normalize_identifier("tank"), "tank");
}
