use etgold_bsp::navmesh::{ENAV_FORMAT_VERSION, NAV_AREA_WALKABLE, NavPoly, NavPolyVerts, NavTile};

use super::codec::{WAY_HEADER_BYTES, push_len8_str, push_vec3};
use super::*;

fn sample_way_graph(version: u8) -> WayGraph {
    let mut props_lift = BTreeMap::new();
    props_lift.insert("paththrough".to_owned(), "Navigation_PT:lift".to_owned());

    WayGraph {
        version,
        comments: "Omni-Bot 0.85 test".to_owned(),
        waypoints: vec![
            WayWaypoint {
                uid: 100,
                position: Vec3::new(64.0, 64.0, 0.0),
                radius: 35.0,
                facing: Vec3::X,
                flags: way_flags::SPRINT,
                name: "spawn_yard".to_owned(),
                properties: BTreeMap::new(),
                connections: vec![
                    WayConnection {
                        target_index: 1,
                        flags: way_flags::JUMP as u32,
                    },
                    WayConnection {
                        target_index: 2,
                        flags: way_flags::CLIMB as u32,
                    },
                    WayConnection {
                        target_index: 3,
                        flags: 0,
                    },
                ],
            },
            WayWaypoint {
                uid: 101,
                position: Vec3::new(192.0, 64.0, 48.0),
                radius: 32.0,
                facing: Vec3::Y,
                flags: way_flags::DOUBLEJUMP | way_flags::CROUCH,
                name: "trick_ledge".to_owned(),
                properties: BTreeMap::new(),
                connections: vec![WayConnection {
                    target_index: 4,
                    flags: way_flags::TELEPORT as u32,
                }],
            },
            WayWaypoint {
                uid: 102,
                position: Vec3::new(64.0, 192.0, 128.0),
                radius: 35.0,
                facing: Vec3::NEG_Y,
                flags: way_flags::CLIMB,
                name: "ladder_top".to_owned(),
                properties: BTreeMap::new(),
                connections: vec![WayConnection {
                    target_index: 0,
                    flags: way_flags::CLIMB as u32,
                }],
            },
            WayWaypoint {
                uid: 103,
                position: Vec3::new(192.0, 192.0, 0.0),
                radius: 40.0,
                facing: Vec3::X,
                flags: way_flags::TEAM1 | way_flags::INFILTRATOR | way_flags::DOOR,
                name: "axis_side_door".to_owned(),
                properties: BTreeMap::new(),
                connections: vec![
                    WayConnection {
                        target_index: 0,
                        flags: 0,
                    },
                    WayConnection {
                        target_index: 4,
                        flags: 0,
                    },
                ],
            },
            WayWaypoint {
                uid: 104,
                position: Vec3::new(320.0, 192.0, 0.0),
                radius: 40.0,
                facing: Vec3::X,
                flags: way_flags::BLOCKABLE | way_flags::CLOSED | way_flags::PATHTHROUGH,
                name: "bridge_lift".to_owned(),
                properties: props_lift,
                connections: vec![WayConnection {
                    target_index: 3,
                    flags: 0,
                }],
            },
        ],
    }
}

fn flat_navmesh_for_way_tests() -> etgold_bsp::navmesh::EgwNavMesh {
    let tile = NavTile {
        tx: 0,
        ty: 0,
        mins: Vec3::new(0.0, 0.0, 0.0),
        maxs: Vec3::new(512.0, 512.0, 128.0),
        verts: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(512.0, 0.0, 0.0),
            Vec3::new(512.0, 512.0, 0.0),
            Vec3::new(0.0, 512.0, 0.0),
        ],
        polys: vec![NavPoly {
            verts: NavPolyVerts::from([0, 1, 2, 3]),
            mins: Vec3::new(0.0, 0.0, 0.0),
            maxs: Vec3::new(512.0, 512.0, 0.0),
            center: Vec3::new(256.0, 256.0, 0.0),
            normal: Vec3::Z,
            area_flags: NAV_AREA_WALKABLE,
            clearance_radius: 128.0,
            first_link: 0,
            link_count: 0,
        }],
        links: Vec::new(),
    };
    etgold_bsp::navmesh::EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size: 512.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::new(0.0, 0.0, 0.0),
        world_maxs: Vec3::new(512.0, 512.0, 128.0),
        tiles: vec![tile],
        offmesh_links: Vec::new(),
    }
}

#[test]
fn encodes_and_decodes_omnibot_way_v7_v8_and_v9_and_remaps_custom_v9_dict() {
    for ver in [7_u8, 8, 9] {
        let graph = sample_way_graph(ver);
        let encoded = graph.encode().expect("encode way");
        let decoded = WayGraph::decode(&encoded).expect("decode way");
        assert_eq!(decoded, graph, "version {ver} round-trip mismatch");
    }

    // Custom V9 dictionary with shifted bit positions must remap into canonical `way_flags`.
    let mut custom = Vec::new();
    custom.push(9_u8);
    custom.extend_from_slice(&1_u32.to_le_bytes());
    custom.extend_from_slice(&[0u8; 32]);
    // 2 dictionary entries using arbitrary bits 1<<40 and 1<<41.
    custom.extend_from_slice(&2_u16.to_le_bytes());
    custom.extend_from_slice(&(1u64 << 40).to_le_bytes());
    push_len8_str(&mut custom, "climb").expect("str");
    custom.extend_from_slice(&(1u64 << 41).to_le_bytes());
    push_len8_str(&mut custom, "infiltrator").expect("str");
    // Single waypoint carrying both shifted bits.
    push_vec3(&mut custom, Vec3::new(10.0, 20.0, 30.0));
    custom.extend_from_slice(&((1u64 << 40) | (1u64 << 41)).to_le_bytes());
    custom.push(0); // 0 props
    custom.extend_from_slice(&35.0_f32.to_le_bytes());
    push_vec3(&mut custom, Vec3::X);
    custom.extend_from_slice(&7_u32.to_le_bytes());
    push_len8_str(&mut custom, "custom_wp").expect("str");
    custom.push(0); // 0 connections

    let parsed = WayGraph::decode(&custom).expect("decode custom V9 dict");
    assert_eq!(parsed.waypoints.len(), 1);
    assert_eq!(
        parsed.waypoints[0].flags,
        way_flags::CLIMB | way_flags::INFILTRATOR
    );
}

#[test]
fn rejects_truncated_corrupt_oversized_and_fuzzed_way_files_without_panicking() {
    let valid = sample_way_graph(9).encode().expect("encode V9");

    for cut in [0, 1, 10, 36, 37, 50, valid.len() - 1] {
        let err = WayGraph::decode(&valid[..cut]).expect_err("truncated must fail");
        assert!(
            matches!(err, WayError::Truncated { .. }),
            "cut {cut}: got {err:?}"
        );
    }

    // Unsupported version.
    let mut bad_ver = valid.clone();
    bad_ver[0] = 42;
    assert!(matches!(
        WayGraph::decode(&bad_ver),
        Err(WayError::UnsupportedVersion { found: 42 })
    ));

    // Oversized waypoint count in tiny buffer (OOM protection).
    let mut oom = valid[..WAY_HEADER_BYTES].to_vec();
    oom[0] = 7;
    oom[1..5].copy_from_slice(&(MAX_WAYPOINTS as u32 + 1).to_le_bytes());
    assert!(matches!(
        WayGraph::decode(&oom),
        Err(WayError::LimitExceeded(_))
    ));

    // Claiming MAX_WAYPOINTS in short payload must fail Truncated before allocating.
    let mut short_max = valid[..WAY_HEADER_BYTES].to_vec();
    short_max[0] = 7;
    short_max[1..5].copy_from_slice(&(MAX_WAYPOINTS as u32).to_le_bytes());
    assert!(matches!(
        WayGraph::decode(&short_max),
        Err(WayError::Truncated { .. })
    ));

    // Deterministic byte-flip smoke across every offset: must never panic.
    for pos in 0..valid.len() {
        let mut mutated = valid.clone();
        mutated[pos] ^= 0xFF;
        let _ = WayGraph::decode(&mutated);
    }
}

#[test]
fn enriches_enav1_navmesh_with_way_offmesh_links_and_dynamic_gates() {
    let way = sample_way_graph(9);
    let mut mesh = flat_navmesh_for_way_tests();
    let report = enrich_navmesh_with_way(&mut mesh, &way, &WayEnrichConfig::default());

    assert!(mesh.validate().is_ok(), "enriched ENAV1 must stay valid");
    assert!(report.added_jumps >= 1);
    assert!(report.added_ladders >= 1);
    assert!(report.added_teleports >= 1);
    assert!(report.added_doorways >= 1);
    assert!(report.dynamic_gates.len() >= 2);

    let team_gate = report
        .dynamic_gates
        .iter()
        .find(|g| g.name == "axis_side_door")
        .expect("axis team door gate");
    assert_eq!(
        team_gate.kind,
        WayGateKind::TeamDoor {
            owner_team: 1,
            allow_infiltrator: true,
        }
    );
    assert!(!team_gate.polys.is_empty());

    let block_gate = report
        .dynamic_gates
        .iter()
        .find(|g| g.name == "bridge_lift")
        .expect("blockable bridge gate");
    assert_eq!(
        block_gate.kind,
        WayGateKind::Blockable {
            initially_open: false
        }
    );

    // Re-running enrichment must not emit duplicate off-mesh links.
    let before = mesh.offmesh_links.len();
    let second = enrich_navmesh_with_way(&mut mesh, &way, &WayEnrichConfig::default());
    assert_eq!(second.added_offmesh_links, 0);
    assert_eq!(mesh.offmesh_links.len(), before);
}

#[test]
fn shared_waypoint_keeps_its_projection_as_both_source_and_destination() {
    let mut way = sample_way_graph(9);
    way.waypoints[0].connections.truncate(1);
    let ledge = way.waypoints[1].position;
    for radius in [32.0, 64.0] {
        let mut mesh = flat_navmesh_for_way_tests();
        let (pos, poly) = match mesh.find_nearest_poly(ledge, radius) {
            Some((poly, pos, _)) => (pos, Some(poly)),
            None => (ledge, None),
        };
        let config = WayEnrichConfig {
            snap_radius: radius,
            ..WayEnrichConfig::default()
        };
        enrich_navmesh_with_way(&mut mesh, &way, &config);
        let incoming = &mesh.offmesh_links[0];
        let outgoing = &mesh.offmesh_links[1];
        assert_eq!((incoming.end, incoming.end_poly), (pos, poly));
        assert_eq!((outgoing.start, outgoing.start_poly), (pos, poly));
    }
}

#[test]
fn waypoint_fallback_astar_respects_team_doors_infiltrators_and_closed_gates() {
    let mut way = sample_way_graph(8);
    // Open waypoint 4 (`bridge_lift`) so Allies/Axis can test team door 3 vs trick jump 1.
    way.waypoints[4].flags &= !way_flags::CLOSED;

    // Axis bot can take direct route through `axis_side_door` (0 -> 3 -> 4).
    let axis_filter = WayPathFilter {
        team_flag: way_flags::TEAM1,
        ..WayPathFilter::default()
    };
    let mut scratch = WaySearchScratch::new();
    let axis_path = find_way_path_with_scratch(
        &way,
        Vec3::new(64.0, 64.0, 0.0),
        Vec3::new(320.0, 192.0, 0.0),
        &axis_filter,
        &mut scratch,
    )
    .expect("axis way path");
    assert!(!axis_path.partial);
    assert_eq!(axis_path.nodes.last().map(|n| n.uid), Some(104));

    // Undisguised Allies bot cannot enter Axis team door (uid 103); routes via trick jump 101.
    let allies_filter = WayPathFilter {
        team_flag: way_flags::TEAM2,
        is_infiltrator: false,
        ..WayPathFilter::default()
    };
    let allies_path = find_way_path_with_scratch(
        &way,
        Vec3::new(64.0, 64.0, 0.0),
        Vec3::new(320.0, 192.0, 0.0),
        &allies_filter,
        &mut scratch,
    )
    .expect("allies way path");
    assert!(!allies_path.partial);
    assert!(
        allies_path.nodes.iter().all(|n| n.uid != 103),
        "undisguised Allies must avoid Axis-only team door"
    );
    assert!(allies_path.nodes.iter().any(|n| n.uid == 101));

    // Disguised Allies Covert Ops (infiltrator) CAN use the Axis team door if trick jump is blocked.
    let mut covert_filter = WayPathFilter {
        team_flag: way_flags::TEAM2,
        is_infiltrator: true,
        ..WayPathFilter::default()
    };
    covert_filter.blocked_uids.insert(101);
    let covert_path = find_way_path(
        &way,
        Vec3::new(64.0, 64.0, 0.0),
        Vec3::new(320.0, 192.0, 0.0),
        &covert_filter,
    )
    .expect("infiltrator way path");
    assert!(!covert_path.partial);
    assert!(covert_path.nodes.iter().any(|n| n.uid == 103));
}
