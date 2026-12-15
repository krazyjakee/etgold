use etgold_bsp::{EGW_FORMAT_VERSION, EgwManifest, EgwTerritoryRegion};
use etgold_net::CS_PLAYERS_EXT;
use glam::Vec3;

use super::*;
use crate::interest::EntityTeam;

fn make_region(
    id: &str,
    name: &str,
    cx: f32,
    cy: f32,
    hq_team: Option<EntityTeam>,
    initial_owner: EntityTeam,
    point_names: &[&str],
) -> TerritoryRegionDef {
    let mins = Vec3::new(cx - 512.0, cy - 512.0, -64.0);
    let maxs = Vec3::new(cx + 512.0, cy + 512.0, 256.0);
    let capture_points = point_names
        .iter()
        .enumerate()
        .map(|(i, &pname)| {
            let offset = (i as f32) * 200.0;
            CapturePointDef::spherical(pname, Vec3::new(cx + offset, cy, 32.0), 128.0)
        })
        .collect();
    TerritoryRegionDef {
        id: id.to_owned(),
        name: name.to_owned(),
        mins,
        maxs,
        hq_team,
        initial_owner,
        capture_points,
        spawns: vec![RegionSpawnPoint {
            origin: Vec3::new(cx, cy - 256.0, 32.0),
            yaw_deg: 0.0,
            preferred_team: EntityTeam::Neutral,
        }],
    }
}

fn player(
    client_num: i32,
    team: EntityTeam,
    origin: Vec3,
    alive: bool,
    last_input_ms: i32,
) -> PlayerPresence {
    PlayerPresence {
        client_num,
        team,
        origin,
        alive,
        last_input_ms,
    }
}

#[test]
fn territory_lattice_adjacency_and_hq_cutoff_bfs() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -4000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "bridge",
            "Bridge",
            -2000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "hill",
            "Radar Hill",
            0.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "bunker",
            "East Bunker",
            2000.0,
            0.0,
            None,
            EntityTeam::Allies,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            4000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "bridge".to_owned()),
        ("bridge".to_owned(), "hill".to_owned()),
        ("hill".to_owned(), "bunker".to_owned()),
        ("bunker".to_owned(), "allies_hq".to_owned()),
        ("bunker".to_owned(), "bridge".to_owned()),
    ];

    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 50.0,
        max_capture_rate_pct_per_sec: 50.0,
        dominance_hold_fraction: 0.0,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

    assert!(engine.can_spawn_in_region(EntityTeam::Axis, 1));
    assert!(engine.can_spawn_in_region(EntityTeam::Axis, 2));
    assert!(engine.can_resupply_in_region(EntityTeam::Axis, 2));

    assert!(!engine.can_team_capture_region(EntityTeam::Allies, 0));
    assert!(engine.can_team_capture_region(EntityTeam::Allies, 1));

    let cap_pos = Vec3::new(-2000.0, 0.0, 32.0);
    for step in 1..=5 {
        let now = step * 1000;
        let p = [player(0, EntityTeam::Allies, cap_pos, true, now)];
        engine.tick(now, 1000, &p);
    }

    assert_eq!(engine.regions()[1].owner, EntityTeam::Allies);
    assert!(engine.regions()[1].supplied);

    assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
    assert!(!engine.regions()[2].supplied);
    assert!(!engine.can_spawn_in_region(EntityTeam::Axis, 2));
    assert!(!engine.can_resupply_in_region(EntityTeam::Axis, 2));

    let events = engine.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        TerritoryEvent::RegionCutOff {
            region_idx: 2,
            team: EntityTeam::Axis
        }
    )));

    assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

    for step in 6..=10 {
        let now = step * 1000;
        let p = [player(1, EntityTeam::Axis, cap_pos, true, now)];
        engine.tick(now, 1000, &p);
    }
    assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
    assert!(engine.regions()[2].supplied);
    assert!(engine.can_spawn_in_region(EntityTeam::Axis, 2));
    assert!(engine.can_resupply_in_region(EntityTeam::Axis, 2));
    let reconnect_events = engine.drain_events();
    assert!(reconnect_events.iter().any(|e| matches!(
        e,
        TerritoryEvent::RegionReconnected {
            region_idx: 2,
            team: EntityTeam::Axis
        }
    )));
    assert!(
        !reconnect_events
            .iter()
            .any(|e| matches!(e, TerritoryEvent::RegionReconnected { region_idx: 1, .. })),
        "newly captured region must not emit a spurious RegionReconnected for itself"
    );
}

#[test]
fn non_idle_living_capture_scaling_and_multipoint_rules() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -2000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "town",
            "Town Center",
            0.0,
            0.0,
            None,
            EntityTeam::Neutral,
            &["A", "B", "C"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            2000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "town".to_owned()),
        ("town".to_owned(), "allies_hq".to_owned()),
    ];

    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 10.0,
        extra_player_rate_pct_per_sec: 5.0,
        max_capture_advantage: 3,
        max_capture_rate_pct_per_sec: 20.0,
        idle_timeout_ms: 10_000,
        multi_point_rule: RegionCaptureRule::Majority,
        dominance_hold_fraction: 0.0,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

    let pt_a = Vec3::new(0.0, 0.0, 32.0);
    let pt_b = Vec3::new(200.0, 0.0, 32.0);

    let non_qualifying = [
        player(0, EntityTeam::Axis, pt_a, true, 0),
        player(1, EntityTeam::Axis, pt_a, false, 20_000),
        player(2, EntityTeam::Neutral, pt_a, true, 20_000),
    ];
    engine.tick(20_000, 1000, &non_qualifying);
    assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 0);

    let equal_fight = [
        player(0, EntityTeam::Axis, pt_a, true, 21_000),
        player(1, EntityTeam::Allies, pt_a, true, 21_000),
    ];
    engine.tick(21_000, 1000, &equal_fight);
    assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 0);
    assert!(engine.regions()[1].capture_points[0].contested);

    let axis_push = [
        player(0, EntityTeam::Axis, pt_a, true, 22_000),
        player(1, EntityTeam::Axis, pt_a, true, 22_000),
        player(2, EntityTeam::Axis, pt_a, true, 22_000),
        player(3, EntityTeam::Axis, pt_a, true, 22_000),
        player(4, EntityTeam::Allies, pt_a, true, 22_000),
    ];
    engine.tick(22_000, 1000, &axis_push);
    assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 20);

    for step in 1..=5 {
        let now = 22_000 + step * 1000;
        let p = [
            player(0, EntityTeam::Axis, pt_a, true, now),
            player(1, EntityTeam::Axis, pt_a, true, now),
            player(2, EntityTeam::Axis, pt_a, true, now),
            player(3, EntityTeam::Axis, pt_b, true, now),
            player(4, EntityTeam::Axis, pt_b, true, now),
            player(5, EntityTeam::Axis, pt_b, true, now),
        ];
        engine.tick(now, 1000, &p);
    }
    assert_eq!(
        engine.regions()[1].capture_points[0].owner,
        EntityTeam::Axis
    );
    assert_eq!(
        engine.regions()[1].capture_points[1].owner,
        EntityTeam::Axis
    );
    assert_eq!(
        engine.regions()[1].capture_points[2].owner,
        EntityTeam::Neutral
    );
    assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
}

#[test]
fn frontline_linear_progression_and_hq_capture_win() {
    let regions = vec![
        make_region(
            "s0",
            "Axis Base",
            -3000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "s1",
            "West Ridge",
            -1000.0,
            0.0,
            None,
            EntityTeam::Neutral,
            &["A"],
        ),
        make_region(
            "s2",
            "East Ridge",
            1000.0,
            0.0,
            None,
            EntityTeam::Allies,
            &["A"],
        ),
        make_region(
            "s3",
            "Allies Base",
            3000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("s0".to_owned(), "s1".to_owned()),
        ("s1".to_owned(), "s2".to_owned()),
        ("s2".to_owned(), "s3".to_owned()),
    ];

    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 100.0,
        max_capture_rate_pct_per_sec: 100.0,
        dominance_hold_fraction: 0.0,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Frontline, cfg, regions, links).expect("init");

    assert_eq!(engine.frontline_chain(), &[0, 1, 2, 3]);
    assert_eq!(engine.active_front_index(), Some(1));
    assert!(engine.can_team_capture_region(EntityTeam::Axis, 1));
    assert!(!engine.can_team_capture_region(EntityTeam::Axis, 2));
    assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

    engine.tick(
        1000,
        1000,
        &[player(
            0,
            EntityTeam::Axis,
            Vec3::new(-1000.0, 0.0, 32.0),
            true,
            1000,
        )],
    );
    assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
    assert!(engine.can_team_capture_region(EntityTeam::Axis, 2));
    assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

    for step in 2..=3 {
        let now = step * 1000;
        engine.tick(
            now,
            1000,
            &[player(
                0,
                EntityTeam::Axis,
                Vec3::new(1000.0, 0.0, 32.0),
                true,
                now,
            )],
        );
    }
    assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
    assert!(engine.can_team_capture_region(EntityTeam::Axis, 3));

    for step in 4..=5 {
        let now = step * 1000;
        engine.tick(
            now,
            1000,
            &[player(
                0,
                EntityTeam::Axis,
                Vec3::new(3000.0, 0.0, 32.0),
                true,
                now,
            )],
        );
    }
    assert_eq!(
        engine.outcome(),
        Some(MatchOutcome {
            winner: Some(EntityTeam::Axis),
            reason: WinReason::EnemyHqCaptured,
        })
    );
}

#[test]
fn conquest_free_capture_and_ticket_bleed_victory() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -2000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "north",
            "North Farm",
            0.0,
            1000.0,
            None,
            EntityTeam::Neutral,
            &["A"],
        ),
        make_region(
            "south",
            "South Mill",
            0.0,
            -1000.0,
            None,
            EntityTeam::Neutral,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            2000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];

    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 100.0,
        max_capture_rate_pct_per_sec: 100.0,
        conquest_initial_tickets: 10,
        conquest_bleed_per_region_per_sec: 2.0,
        conquest_ticket_loss_per_death: 2,
        dominance_hold_fraction: 0.0,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Conquest, cfg, regions, Vec::new()).expect("init");

    assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));
    assert!(!engine.can_team_capture_region(EntityTeam::Allies, 0));
    assert!(engine.can_team_capture_region(EntityTeam::Axis, 1));
    assert!(engine.can_team_capture_region(EntityTeam::Axis, 2));

    engine.tick(
        1000,
        1000,
        &[
            player(
                0,
                EntityTeam::Axis,
                Vec3::new(0.0, 1000.0, 32.0),
                true,
                1000,
            ),
            player(
                1,
                EntityTeam::Axis,
                Vec3::new(0.0, -1000.0, 32.0),
                true,
                1000,
            ),
        ],
    );
    assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
    assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
    assert_eq!(engine.allies_tickets(), 6);
    assert_eq!(engine.axis_tickets(), 10);

    engine.record_player_death(EntityTeam::Allies);
    assert_eq!(engine.allies_tickets(), 4);

    engine.tick(2000, 1000, &[]);
    assert_eq!(engine.allies_tickets(), 0);
    assert_eq!(
        engine.outcome(),
        Some(MatchOutcome {
            winner: Some(EntityTeam::Axis),
            reason: WinReason::TicketsExhausted,
        })
    );
}

#[test]
fn forward_spawn_rally_point_and_128_player_fireteams_lifecycle() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -2000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region("mid", "Midfield", 0.0, 0.0, None, EntityTeam::Axis, &["A"]),
        make_region(
            "allies_hq",
            "Allies HQ",
            2000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "mid".to_owned()),
        ("mid".to_owned(), "allies_hq".to_owned()),
    ];
    let mut engine = TerritoryEngine::new(
        TerritoryMode::Territory,
        TerritoryConfig::default(),
        regions,
        links,
    )
    .expect("init");

    assert!(
        engine
            .start_forward_spawn(EntityTeam::Axis, 1, Vec3::new(0.0, 100.0, 32.0), 0.0, false)
            .is_err()
    );

    let fs_id = engine
        .start_forward_spawn(EntityTeam::Axis, 1, Vec3::new(0.0, 100.0, 32.0), 90.0, true)
        .expect("engineer starts forward spawn");
    assert!(
        !engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 60.0)
            .expect("build 60%")
    );
    assert!(
        engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 50.0)
            .expect("build 100%")
    );

    let spawns = engine.available_spawns_for_player(10, EntityTeam::Axis, 1000);
    assert!(spawns.iter().any(|s| matches!(
        s.kind,
        SpawnOptionKind::ForwardSpawn {
            forward_spawn_id,
            region_idx: 1
        } if forward_spawn_id == fs_id
    )));

    assert!(engine.damage_forward_spawn(fs_id, EntityTeam::Allies, 300, true));
    assert!(engine.forward_spawns().is_empty());

    for sq in 0..MAX_NATIVE_FIRETEAMS_PER_TEAM {
        let leader = (sq * 4) as i32;
        let ft_id = engine
            .fireteams
            .create_fireteam(EntityTeam::Axis, leader, false)
            .expect("create expanded fireteam");
        for offset in 1..4 {
            engine
                .fireteams
                .join_fireteam(ft_id, leader + offset, EntityTeam::Axis)
                .expect("join fireteam");
        }
    }
    assert_eq!(engine.fireteams.count_for_team(EntityTeam::Axis), 16);
    let allies_ft = engine
        .fireteams
        .create_fireteam(EntityTeam::Allies, 120, false)
        .expect("slot 120 fireteam");
    engine
        .fireteams
        .join_fireteam(allies_ft, 127, EntityTeam::Allies)
        .expect("slot 127 joins fireteam");

    assert!(
        engine
            .place_squad_rally_point(127, Vec3::new(300.0, 0.0, 32.0), 180.0, 5000, &[])
            .is_err()
    );
    engine
        .place_squad_rally_point(120, Vec3::new(300.0, 0.0, 32.0), 180.0, 5000, &[])
        .expect("leader places rally");

    assert!(
        engine
            .place_squad_rally_point(120, Vec3::new(350.0, 0.0, 32.0), 180.0, 10_000, &[])
            .is_err()
    );

    assert!(
        engine
            .available_spawns_for_player(127, EntityTeam::Allies, 6000)
            .iter()
            .any(|s| s.kind
                == SpawnOptionKind::SquadRally {
                    fireteam_id: allies_ft
                })
    );

    let nearby_enemy = [player(
        0,
        EntityTeam::Axis,
        Vec3::new(600.0, 0.0, 32.0),
        true,
        7000,
    )];
    engine.tick(7000, 500, &nearby_enemy);
    assert!(engine.rally_points()[&allies_ft].enemy_blocked);
    assert!(engine.consume_rally_spawn(127, 7000).is_none());

    let overrun_enemy = [player(
        0,
        EntityTeam::Axis,
        Vec3::new(350.0, 0.0, 32.0),
        true,
        8000,
    )];
    engine.tick(8000, 500, &overrun_enemy);
    assert!(!engine.rally_points().contains_key(&allies_ft));
}

#[test]
fn from_egw_manifest_and_wire_configstrings_stay_within_protocol_budget() {
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "valley_lattice".to_owned(),
        world_mins: [-4096.0, -4096.0, -256.0],
        world_maxs: [4096.0, 4096.0, 1024.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: concat!(
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
            "\"point_name\" \"A\"\n\"origin\" \"0 0 64\"\n\"radius\" \"200\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-3000 0 32\"\n",
            "\"angle\" \"0\"\n}\n",
        )
        .to_owned(),
        territory_links: vec![
            ("axis_hq".to_owned(), "mid".to_owned()),
            ("mid".to_owned(), "allies_hq".to_owned()),
        ],
        interior_lightmaps: Vec::new(),
        sun: Default::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: vec![
            EgwTerritoryRegion {
                id: "axis_hq".to_owned(),
                name: "Axis Base".to_owned(),
                mins: [-4000.0, -1000.0, -64.0],
                maxs: [-2000.0, 1000.0, 512.0],
                is_hq_team: Some("axis".to_owned()),
            },
            EgwTerritoryRegion {
                id: "mid".to_owned(),
                name: "Central Bridge".to_owned(),
                mins: [-1000.0, -1000.0, -64.0],
                maxs: [1000.0, 1000.0, 512.0],
                is_hq_team: None,
            },
            EgwTerritoryRegion {
                id: "allies_hq".to_owned(),
                name: "Allies Base".to_owned(),
                mins: [2000.0, -1000.0, -64.0],
                maxs: [4000.0, 1000.0, 512.0],
                is_hq_team: Some("allies".to_owned()),
            },
        ],
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };

    let engine = TerritoryEngine::from_egw_manifest(
        &manifest,
        TerritoryMode::Territory,
        TerritoryConfig::default(),
    )
    .expect("load from EgwManifest");

    assert_eq!(engine.regions().len(), 3);
    assert_eq!(engine.regions()[0].spawns.len(), 1);
    assert_eq!(engine.regions()[1].capture_points.len(), 1);
    assert!((engine.regions()[1].capture_points[0].capture_radius - 200.0).abs() < 1e-4);

    let configstrings = engine.encode_configstrings(12_345);
    assert_eq!(
        configstrings.len(),
        1 + MAX_TERRITORY_REGION_SLOTS + MAX_TERRITORY_LINK_SLOTS + MAX_TERRITORY_CAPPOINT_SLOTS
    );
    for (slot, payload) in &configstrings {
        assert!(
            (*slot >= CS_TERRITORY_META) && (*slot < CS_PLAYERS_EXT),
            "slot {slot} out of reserved range"
        );
        assert!(
            payload.len() <= MAX_TERRITORY_CONFIGSTRING_BYTES,
            "slot {slot} exceeded budget: {} bytes",
            payload.len()
        );
    }
    let parsed_meta = parse_territory_meta_wire(&configstrings[0].1).expect("meta wire must parse");
    assert_eq!(parsed_meta.version, TERRITORY_WIRE_VERSION);
    assert_eq!(parsed_meta.mode, TerritoryMode::Territory);
    assert_eq!(parsed_meta.region_count, 3);
    assert_eq!(parsed_meta.link_count, 2);
    assert_eq!(parsed_meta.winner, None);
    assert!(configstrings[1].1.contains("axis_hq,Axis Base,1,1,100,"));
    assert_eq!(configstrings[1 + MAX_TERRITORY_REGION_SLOTS].1, "0-1,1-2");
}

#[test]
fn all_points_rule_and_timelimit_win_condition() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -2000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "fort",
            "Hill Fort",
            0.0,
            0.0,
            None,
            EntityTeam::Neutral,
            &["A", "B"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            2000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "fort".to_owned()),
        ("fort".to_owned(), "allies_hq".to_owned()),
    ];

    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 100.0,
        max_capture_rate_pct_per_sec: 100.0,
        multi_point_rule: RegionCaptureRule::AllPoints,
        dominance_hold_fraction: 0.0,
        time_limit_ms: 3000,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

    engine.tick(
        1000,
        1000,
        &[player(
            0,
            EntityTeam::Axis,
            Vec3::new(0.0, 0.0, 32.0),
            true,
            1000,
        )],
    );
    assert_eq!(
        engine.regions()[1].capture_points[0].owner,
        EntityTeam::Axis
    );
    assert_eq!(engine.regions()[1].owner, EntityTeam::Neutral);

    engine.tick(
        2000,
        1000,
        &[player(
            0,
            EntityTeam::Axis,
            Vec3::new(200.0, 0.0, 32.0),
            true,
            2000,
        )],
    );
    assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);

    engine.tick(3000, 1000, &[]);
    assert_eq!(
        engine.outcome(),
        Some(MatchOutcome {
            winner: Some(EntityTeam::Axis),
            reason: WinReason::TimeLimit,
        })
    );
}

#[test]
fn revision_and_dirty_configstrings_skip_idle_ticks_and_throttle_smooth_capture() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -2000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "mid",
            "Town Square",
            0.0,
            0.0,
            None,
            EntityTeam::Neutral,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            2000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "mid".to_owned()),
        ("mid".to_owned(), "allies_hq".to_owned()),
    ];
    let cfg = TerritoryConfig {
        base_capture_rate_pct_per_sec: 20.0,
        max_capture_rate_pct_per_sec: 20.0,
        dominance_hold_fraction: 0.0,
        time_limit_ms: 0,
        ..Default::default()
    };
    let mut engine =
        TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

    let rev0 = engine.revision();
    assert!(engine.encode_configstrings_if_dirty(0, 250).is_some());

    for step in 1..=5 {
        let t = step * 50;
        engine.tick(t, 50, &[]);
        assert_eq!(engine.revision(), rev0);
        assert!(engine.encode_configstrings_if_dirty(t, 250).is_none());
    }

    let cap_player = [player(
        0,
        EntityTeam::Axis,
        Vec3::new(0.0, 0.0, 32.0),
        true,
        300,
    )];
    engine.tick(300, 50, &cap_player);
    assert!(engine.revision() > rev0);
    assert!(engine.encode_configstrings_if_dirty(300, 250).is_some());

    for t in [350, 400, 450, 500] {
        let before = engine.revision();
        engine.tick(t, 50, &cap_player);
        assert!(engine.revision() > before);
        assert!(engine.encode_configstrings_if_dirty(t, 250).is_none());
    }

    engine.tick(550, 50, &cap_player);
    assert!(engine.encode_configstrings_if_dirty(550, 250).is_some());
}

#[test]
fn discrete_territory_changes_flush_configstrings_immediately() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -3000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "bridge",
            "Bridge",
            -1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "outpost",
            "Outpost",
            1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            3000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "bridge".to_owned()),
        ("bridge".to_owned(), "outpost".to_owned()),
        ("outpost".to_owned(), "allies_hq".to_owned()),
    ];
    let mut engine = TerritoryEngine::new(
        TerritoryMode::Territory,
        TerritoryConfig::default(),
        regions,
        links,
    )
    .expect("init");
    assert!(engine.encode_configstrings_if_dirty(1000, 250).is_some());

    let fs_id = engine
        .start_forward_spawn(EntityTeam::Axis, 2, Vec3::new(1000.0, 0.0, 32.0), 0.0, true)
        .expect("start fs");
    assert!(
        engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
            .unwrap()
    );
    assert!(engine.encode_configstrings_if_dirty(1050, 250).is_some());

    let _ = engine
        .fireteams
        .create_fireteam(EntityTeam::Axis, 0, false)
        .expect("create fireteam");
    engine
        .place_squad_rally_point(0, Vec3::new(-1000.0, 0.0, 32.0), 0.0, 1100, &[])
        .expect("place rally");
    assert!(engine.encode_configstrings_if_dirty(1100, 250).is_some());

    engine
        .set_region_owner(1, EntityTeam::Allies)
        .expect("flip bridge");
    assert!(engine.encode_configstrings_if_dirty(1150, 250).is_some());
    assert!(engine.encode_configstrings_if_dirty(1200, 250).is_none());
}

#[test]
fn team_base_spawns_cache_matches_available_spawns_and_invalidates_on_revision() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -3000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "bridge",
            "Bridge",
            -1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "outpost",
            "Outpost",
            1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            3000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "bridge".to_owned()),
        ("bridge".to_owned(), "outpost".to_owned()),
        ("outpost".to_owned(), "allies_hq".to_owned()),
    ];
    let mut engine = TerritoryEngine::new(
        TerritoryMode::Territory,
        TerritoryConfig::default(),
        regions,
        links,
    )
    .expect("init");

    assert!(engine.team_base_spawns(EntityTeam::Neutral).is_empty());
    let expected0 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1000);
    assert_eq!(
        engine.team_base_spawns(EntityTeam::Axis),
        expected0.as_slice()
    );

    let rev_before = engine.revision();
    let fs_id = engine
        .start_forward_spawn(
            EntityTeam::Axis,
            2,
            Vec3::new(1040.0, 0.0, 32.0),
            90.0,
            true,
        )
        .expect("start fs");
    assert!(
        engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
            .unwrap()
    );
    assert!(engine.revision() > rev_before);
    let expected1 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1100);
    assert_eq!(
        engine.team_base_spawns(EntityTeam::Axis),
        expected1.as_slice()
    );
    assert_eq!(expected1.len(), 4);

    engine
        .set_region_owner(1, EntityTeam::Allies)
        .expect("flip bridge");
    let expected2 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1200);
    assert_eq!(
        engine.team_base_spawns(EntityTeam::Axis),
        expected2.as_slice()
    );
    assert_eq!(expected2.len(), 1);
}

#[test]
fn resolve_client_sync_cached_matches_selection_fallback_and_supply_rules() {
    let regions = vec![
        make_region(
            "axis_hq",
            "Axis HQ",
            -3000.0,
            0.0,
            Some(EntityTeam::Axis),
            EntityTeam::Axis,
            &["HQ"],
        ),
        make_region(
            "bridge",
            "Bridge",
            -1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "outpost",
            "Outpost",
            1000.0,
            0.0,
            None,
            EntityTeam::Axis,
            &["A"],
        ),
        make_region(
            "allies_hq",
            "Allies HQ",
            3000.0,
            0.0,
            Some(EntityTeam::Allies),
            EntityTeam::Allies,
            &["HQ"],
        ),
    ];
    let links = vec![
        ("axis_hq".to_owned(), "bridge".to_owned()),
        ("bridge".to_owned(), "outpost".to_owned()),
        ("outpost".to_owned(), "allies_hq".to_owned()),
    ];
    let mut engine = TerritoryEngine::new(
        TerritoryMode::Territory,
        TerritoryConfig::default(),
        regions,
        links,
    )
    .expect("init");

    let fs_pos = Vec3::new(1040.0, 0.0, 32.0);
    let fs_id = engine
        .start_forward_spawn(EntityTeam::Axis, 2, fs_pos, 45.0, true)
        .expect("start fs");
    assert!(
        engine
            .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
            .unwrap()
    );

    let rally_pos = Vec3::new(-960.0, 0.0, 32.0);
    let _ = engine
        .fireteams
        .create_fireteam(EntityTeam::Axis, 0, false)
        .expect("create fireteam");
    engine
        .place_squad_rally_point(0, rally_pos, 180.0, 1000, &[])
        .expect("place rally");

    let fs_sync = engine.resolve_client_sync_cached(
        0,
        EntityTeam::Axis,
        Vec3::new(1000.0, 0.0, 32.0),
        1050,
        Some(TerritorySpawnChoice::ForwardSpawn(fs_id)),
    );
    assert!(fs_sync.supplied);
    assert_eq!(fs_sync.preferred_spawn, Some((fs_pos, 45.0, false)));

    let rally_sync = engine.resolve_client_sync_cached(
        0,
        EntityTeam::Axis,
        Vec3::new(-1000.0, 0.0, 32.0),
        1050,
        Some(TerritorySpawnChoice::SquadRally),
    );
    assert!(rally_sync.supplied);
    assert_eq!(rally_sync.preferred_spawn, Some((rally_pos, 180.0, true)));

    engine
        .set_region_owner(1, EntityTeam::Allies)
        .expect("cut off outpost");
    let cutoff_sync = engine.resolve_client_sync_cached(
        0,
        EntityTeam::Axis,
        Vec3::new(1000.0, 0.0, 32.0),
        1100,
        Some(TerritorySpawnChoice::ForwardSpawn(fs_id)),
    );
    assert!(!cutoff_sync.supplied);
    assert_eq!(
        cutoff_sync.preferred_spawn,
        Some((Vec3::new(-3000.0, -256.0, 32.0), 0.0, false))
    );

    let spec_sync =
        engine.resolve_client_sync_cached(1, EntityTeam::Neutral, Vec3::ZERO, 1100, None);
    assert!(!spec_sync.supplied);
    assert_eq!(spec_sync.preferred_spawn, None);
}
