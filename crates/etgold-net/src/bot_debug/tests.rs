use glam::Vec3;

use super::*;

fn sample_snapshot() -> BotDebugSnapshot {
    BotDebugSnapshot {
        seq: 42,
        server_time_ms: 123_450,
        active_layers: BotDebugLayers::ALL,
        camera_origin: Vec3::new(1024.25, -512.5, 192.0),
        inspect_radius: 1_800.0,
        selected_bot: Some(3),
        nav_generation: 7,
        nav_polys: vec![DebugNavPoly {
            verts: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(128.0, 0.0, 0.0),
                Vec3::new(128.0, 128.0, 8.0),
                Vec3::new(0.0, 128.0, 8.0),
            ],
            area_flags: 1 | (1 << 9),
            clearance_radius: 18.0,
            tile_idx: 2,
            poly_idx: 15,
        }],
        gates: vec![DebugDynamicGate {
            mins: Vec3::new(256.0, -64.0, 0.0),
            maxs: Vec3::new(320.0, 64.0, 96.0),
            gate_id: 14,
            state: DebugGateState::TeamAxisCovertOk,
            area_flags: 1 << 13,
        }],
        offmesh_links: vec![DebugOffMeshLink {
            start: Vec3::new(64.0, 32.0, 0.0),
            end: Vec3::new(64.0, 32.0, 144.0),
            radius: 24.0,
            area_flags: 1 << 4,
            bidirectional: true,
        }],
        route_edges: vec![DebugRouteEdge {
            from: Vec3::new(0.0, 0.0, 16.0),
            to: Vec3::new(512.0, 256.0, 16.0),
            weight: 3.5,
            enabled: true,
            team: DebugGoalTeam::Allies,
            label: "ROUTE_west_flank".to_owned(),
        }],
        goals: vec![DebugMapGoal {
            id: 0xDEAD_BEEF_1234_5678,
            name: "PLANT_Old_City_Wall".to_owned(),
            kind_tag: "PLANT".to_owned(),
            pos: Vec3::new(800.0, -128.0, 24.0),
            radius: 96.0,
            aim_dir: Some(Vec3::new(1.0, 0.0, 0.0)),
            active: true,
            team: DebugGoalTeam::Allies,
            priority: 0.95,
            users_in_progress: 2,
            max_in_progress: 3,
            users_in_use: 1,
            max_in_use: 1,
        }],
        selected_path: vec![
            DebugPathWaypoint {
                pos: Vec3::new(100.0, 50.0, 0.0),
                area_flags: 1,
                is_offmesh: false,
            },
            DebugPathWaypoint {
                pos: Vec3::new(350.0, 100.0, 24.0),
                area_flags: 1 << 4,
                is_offmesh: true,
            },
        ],
        selected_steer_target: Some(Vec3::new(350.0, 100.0, 24.0)),
        los_rays: vec![
            DebugLosRay {
                start: Vec3::new(100.0, 50.0, 48.0),
                end: Vec3::new(400.0, 50.0, 48.0),
                clear: true,
                target_slot: 5,
            },
            DebugLosRay {
                start: Vec3::new(100.0, 50.0, 48.0),
                end: Vec3::new(220.0, -120.0, 48.0),
                clear: false,
                target_slot: 8,
            },
        ],
        bots: vec![DebugBotSummary {
            slot: 3,
            name: "[BOT]Hans".to_owned(),
            team: 1,
            class: 2,
            origin: Vec3::new(100.0, 50.0, 0.0),
            health: 120,
            vital: DebugBotVital::Alive,
            stalled_ms: 450,
            job: "PlantExplosive".to_owned(),
            goal_pos: Some(Vec3::new(800.0, -128.0, 24.0)),
            steer_target: Some(Vec3::new(350.0, 100.0, 24.0)),
            path_waypoints: 2,
            path_partial: false,
            perceived_targets: 2,
        }],
        truncated: false,
    }
}

#[test]
fn binary_snapshot_roundtrips_all_primitives_with_exact_quantization() {
    let original = sample_snapshot();
    let encoded = encode_bot_debug_snapshot(&original).expect("encode snapshot");
    assert!(encoded.len() <= MAX_BOT_DEBUG_PAYLOAD_BYTES);

    let decoded = decode_bot_debug_snapshot(&encoded).expect("decode snapshot");
    assert_eq!(decoded.seq, original.seq);
    assert_eq!(decoded.server_time_ms, original.server_time_ms);
    assert_eq!(decoded.active_layers, original.active_layers);
    assert!((decoded.camera_origin - original.camera_origin).length() < 0.01);
    assert_eq!(decoded.selected_bot, original.selected_bot);
    assert_eq!(decoded.nav_generation, original.nav_generation);
    assert_eq!(decoded.nav_polys.len(), 1);
    assert_eq!(decoded.nav_polys[0].verts.len(), 4);
    assert_eq!(decoded.gates, original.gates);
    assert_eq!(decoded.offmesh_links, original.offmesh_links);
    assert_eq!(decoded.route_edges, original.route_edges);
    assert_eq!(decoded.goals.len(), 1);
    assert_eq!(decoded.goals[0].name, "PLANT_Old_City_Wall");
    assert_eq!(decoded.goals[0].users_in_progress, 2);
    assert_eq!(decoded.goals[0].users_in_use, 1);
    assert!(
        (decoded.goals[0].aim_dir.unwrap() - Vec3::X).length() < 1e-3,
        "aim_dir should survive unit quantization"
    );
    assert_eq!(decoded.selected_path, original.selected_path);
    assert_eq!(
        decoded.selected_steer_target,
        original.selected_steer_target
    );
    assert_eq!(decoded.los_rays, original.los_rays);
    assert_eq!(decoded.bots, original.bots);
}

#[test]
fn chunked_server_commands_reassemble_out_of_order_and_drop_stale_sequences() {
    // Build a large snapshot that forces multiple `bdbg` server-command chunks.
    let mut snap = sample_snapshot();
    for i in 0..48u16 {
        let x = f32::from(i) * 32.0;
        snap.nav_polys.push(DebugNavPoly {
            verts: vec![
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x + 24.0, 0.0, 0.0),
                Vec3::new(x + 24.0, 24.0, 0.0),
                Vec3::new(x, 24.0, 0.0),
            ],
            area_flags: 1,
            clearance_radius: 18.0,
            tile_idx: 0,
            poly_idx: i,
        });
    }
    let cmds = encode_server_commands(&snap).expect("chunk encode");
    assert!(cmds.len() >= 2, "expected multi-chunk encoding");
    for cmd in &cmds {
        assert!(
            cmd.len() < 1024,
            "command length {} must stay below MAX_STRING_CHARS",
            cmd.len()
        );
    }

    let mut asm = BotDebugChunkAssembler::new();
    // Feed non-bdbg server command -> ignored cleanly.
    assert_eq!(asm.ingest_server_command("print \"hello\"").unwrap(), None);

    // Deliver chunks in reverse order.
    let mut decoded = None;
    for cmd in cmds.iter().rev() {
        if let Some(s) = asm.ingest_server_command(cmd).expect("ingest chunk") {
            decoded = Some(s);
        }
    }
    let decoded = decoded.expect("multi-chunk snapshot should reassemble");
    assert_eq!(decoded.seq, snap.seq);
    assert_eq!(decoded.nav_polys.len(), snap.nav_polys.len());

    // Start seq=50, feed a stale seq=42 chunk -> stale chunk must not clobber seq=50.
    let mut newer = snap.clone();
    newer.seq = 50;
    let newer_cmds = encode_server_commands(&newer).expect("newer chunk encode");
    assert!(asm.ingest_server_command(&newer_cmds[0]).unwrap().is_none());
    assert!(asm.ingest_server_command(&cmds[0]).unwrap().is_none());
    let mut finished = None;
    for cmd in &newer_cmds[1..] {
        if let Some(s) = asm.ingest_server_command(cmd).unwrap() {
            finished = Some(s);
        }
    }
    assert_eq!(finished.expect("seq 50 completes").seq, 50);
}

#[test]
fn decoder_rejects_malformed_truncated_and_oversized_untrusted_inputs() {
    assert!(matches!(
        decode_bot_debug_snapshot(&[]),
        Err(BotDebugWireError::Truncated { .. })
    ));
    assert!(matches!(
        decode_bot_debug_snapshot(b"NOPE\x01\x00\x00\x00"),
        Err(BotDebugWireError::InvalidMagic(_))
    ));
    assert!(matches!(
        decode_bot_debug_snapshot(b"BDBG\x09\x00\x00\x00"),
        Err(BotDebugWireError::UnsupportedVersion { found: 9, .. })
    ));
    assert!(matches!(
        decode_bot_debug_snapshot(&vec![0u8; MAX_BOT_DEBUG_PAYLOAD_BYTES + 1]),
        Err(BotDebugWireError::TooLarge { .. })
    ));

    // Corrupt a valid payload by truncating at every byte offset and appending trailing junk.
    let valid = encode_bot_debug_snapshot(&sample_snapshot()).unwrap();
    for cut in 0..valid.len() {
        assert!(
            decode_bot_debug_snapshot(&valid[..cut]).is_err(),
            "truncated payload at {cut} must fail cleanly"
        );
    }
    let mut with_trailing = valid.clone();
    with_trailing.push(0xAA);
    assert!(matches!(
        decode_bot_debug_snapshot(&with_trailing),
        Err(BotDebugWireError::TrailingBytes(1))
    ));

    // Non-finite floats are sanitized during encode rather than panicking.
    let mut nan_snap = sample_snapshot();
    nan_snap.camera_origin = Vec3::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
    nan_snap.inspect_radius = f32::NAN;
    let bytes = encode_bot_debug_snapshot(&nan_snap).unwrap();
    let decoded = decode_bot_debug_snapshot(&bytes).unwrap();
    assert!(decoded.camera_origin.is_finite());
    assert_eq!(decoded.inspect_radius, DEFAULT_DEBUG_INSPECT_RADIUS);

    // Assembler rejects bad base64 and absurd chunk counts without panicking.
    let mut asm = BotDebugChunkAssembler::new();
    assert!(
        asm.ingest_server_command("bdbg 1 1/1 !!!invalid!!!")
            .is_err()
    );
    assert!(asm.ingest_server_command("bdbg 1 1/999999 AAAA").is_err());
    assert!(asm.ingest_server_command("bdbg 1 0/2 AAAA").is_err());
}

#[test]
fn layer_specs_client_requests_and_draw_commands_parse_cleanly() {
    assert_eq!(
        BotDebugLayers::parse_spec("off").unwrap(),
        BotDebugLayers::NONE
    );
    assert_eq!(
        BotDebugLayers::parse_spec("all").unwrap(),
        BotDebugLayers::ALL
    );
    let combo = BotDebugLayers::parse_spec("nav|goals|routes|paths").unwrap();
    assert!(combo.contains(BotDebugLayers::NAV));
    assert!(combo.contains(BotDebugLayers::GOALS));
    assert!(combo.contains(BotDebugLayers::ROUTES));
    assert!(combo.contains(BotDebugLayers::PATHS));
    assert!(!combo.contains(BotDebugLayers::GATES));
    assert!(BotDebugLayers::parse_spec("bogus_layer").is_err());

    let sub = BotDebugClientRequest::SetSubscription {
        layers: combo,
        selected_bot: Some(12),
        radius: 2_048.0,
    };
    let wire = sub.format_client_command();
    assert_eq!(
        BotDebugClientRequest::parse_client_command(&wire).unwrap(),
        sub
    );

    let author = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::AddGoal {
        kind: "defend".to_owned(),
        name: "DEFEND_north_gate".to_owned(),
        radius: 96.0,
    });
    let author_wire = author.format_client_command();
    assert_eq!(
        BotDebugClientRequest::parse_client_command(&author_wire).unwrap(),
        author
    );

    assert_eq!(
        parse_bot_draw_command(&["draw_nav", "1"]),
        Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::NAV | BotDebugLayers::OFFMESH,
            enable: Some(true),
        })
    );
    assert_eq!(
        parse_bot_draw_command(&["draw_goals"]),
        Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::GOALS,
            enable: None,
        })
    );
    assert_eq!(
        parse_bot_draw_command(&["debugbot", "7"]),
        Some(BotDebugDrawToggle::SelectBot {
            slot: Some(7),
            enable_overlay: true,
        })
    );
    assert_eq!(
        parse_bot_draw_command(&["debugbot", "off"]),
        Some(BotDebugDrawToggle::SelectBot {
            slot: None,
            enable_overlay: false,
        })
    );
}
