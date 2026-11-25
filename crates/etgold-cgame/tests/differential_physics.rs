//! Differential physics & client-side prediction verification harness (Issue #23).
//!
//! Verifies that scripted movement trajectories (strafe-jumping, 16u climbable stairs, 30° ramps,
//! crouch/prone ceiling clearance, and `SURF_LADDER` climbing) match between a server-stepped
//! simulation and `etgold_cgame::PredictionState` (replaying buffered `UserCmd`s over simulated
//! network latency) to within `< 0.01` Quake units.
//!
//! Also includes an optional live `etlded` integration check that runs when `ETGOLD_TEST_SERVER`
//! (e.g. `127.0.0.1:27960`) is set in the environment.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspFace, BspHeader, BspLeaf, BspMap, BspModel,
    BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_cgame::{
    EF_TELEPORT_BIT, PredictionState, apply_pmove_to_player_state, player_state_to_pmove,
    pmove_input_to_usercmd, usercmd_to_pmove_input,
};
use etgold_net::{ClientEvent, ConnectionState, NetClient, NetClientConfig, PlayerState, UserCmd};
use etgold_physics::{
    CONTENTS_SOLID, ClipMap, ENTITYNUM_NONE, MAX_SPRINT_TIME, PmoveConfig, PmoveInput, STAND_MAXS,
    STAND_MINS, STAND_VIEWHEIGHT, STAT_SPRINTTIME, SURF_LADDER, WButtons, pmove,
};
use glam::Vec3;

/// Maximum allowable divergence between server-stepped and client-predicted positions (Quake units).
const MAX_DIFF_ERROR_UNITS: f32 = 0.01;

/// Minimal synthetic IBSP v47 builder for differential physics test worlds.
struct TestMapBuilder {
    shaders: Vec<BspShader>,
    planes: Vec<BspPlane>,
    brushes: Vec<BspBrush>,
    brush_sides: Vec<BspBrushSide>,
    world_brushes: Vec<i32>,
}

impl TestMapBuilder {
    fn new() -> Self {
        let mut b = Self {
            shaders: Vec::new(),
            planes: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            world_brushes: Vec::new(),
        };
        b.add_plane(Vec3::X, 0.0);
        b
    }

    fn add_shader(&mut self, name: &str, surface_flags: u32, content_flags: u32) -> i32 {
        let idx = self.shaders.len() as i32;
        self.shaders.push(BspShader {
            name: name.to_owned(),
            surface_flags: surface_flags as i32,
            content_flags: content_flags as i32,
        });
        idx
    }

    fn add_plane(&mut self, normal: Vec3, dist: f32) -> i32 {
        let idx = self.planes.len() as i32;
        self.planes.push(BspPlane { normal, dist });
        idx
    }

    fn add_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) {
        let first_side = self.brush_sides.len() as i32;
        let sides = [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ];
        for (normal, dist) in sides {
            let plane_num = self.add_plane(normal, dist);
            self.brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = self.brushes.len() as i32;
        self.brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        self.world_brushes.push(brush_idx);
    }

    fn add_convex_brush(&mut self, planes: &[(Vec3, f32)], shader_num: i32) {
        let first_side = self.brush_sides.len() as i32;
        for &(normal, dist) in planes {
            let plane_num = self.add_plane(normal.normalize(), dist);
            self.brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = self.brushes.len() as i32;
        self.brushes.push(BspBrush {
            first_side,
            num_sides: planes.len() as i32,
            shader_num,
        });
        self.world_brushes.push(brush_idx);
    }

    fn build(self) -> ClipMap {
        let num_brushes = self.world_brushes.len() as i32;
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -4096, -4096],
                maxs: [4096, 4096, 4096],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: num_brushes,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-4096, -4096, -4096],
                maxs: [0, 4096, 4096],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: num_brushes,
            },
        ];
        let nodes = vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096, -4096, -4096],
            maxs: [4096, 4096, 4096],
        }];
        let models = vec![BspModel {
            mins: Vec3::splat(-4096.0),
            maxs: Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes,
        }];
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: self.shaders,
            planes: self.planes,
            nodes,
            leaves,
            leaf_faces: Vec::new(),
            leaf_brushes: self.world_brushes,
            models,
            brushes: self.brushes,
            brush_sides: self.brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::<BspFace>::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        ClipMap::from_bsp(&bsp)
    }
}

fn make_initial_player_state(origin: Vec3) -> PlayerState {
    let mut ps = PlayerState {
        origin,
        mins: STAND_MINS,
        maxs: STAND_MAXS,
        viewheight: STAND_VIEWHEIGHT,
        speed: 320,
        gravity: 800,
        ground_entity_num: ENTITYNUM_NONE,
        ..PlayerState::default()
    };
    ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
    ps
}

/// Run a headless differential test over a scripted sequence of `UserCmd`s with simulated
/// snapshot latency (`latency_ticks` delayed server acknowledgments) and assert that the client
/// predicted origin matches the authoritative server origin within `< 0.01` Quake units at every
/// tick!
fn run_differential_trajectory(
    label: &str,
    clipmap: &ClipMap,
    initial_ps: PlayerState,
    commands: &[UserCmd],
    latency_ticks: usize,
) -> (PlayerState, PredictionState) {
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    let mut server_pm = player_state_to_pmove(&initial_ps);
    let mut server_ps = initial_ps.clone();
    let mut predictor = PredictionState::new(config);
    let mut snapshot_pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut latest_acked = initial_ps;

    // Seed initial authoritative snapshot.
    predictor.predict_player_state(&latest_acked, 0, clipmap, &[]);

    for &cmd in commands {
        // 1. Server steps the exact quantized UserCmd.
        let server_input = usercmd_to_pmove_input(&cmd);
        pmove(&mut server_pm, &server_input, clipmap, &config);
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        snapshot_pipe.push_back(server_ps.clone());

        // Deliver delayed snapshot to client.
        if snapshot_pipe.len() > latency_ticks
            && let Some(arrived) = snapshot_pipe.pop_front()
        {
            latest_acked = arrived;
        }

        // 2. Client records cmd and runs prediction reconciliation.
        predictor.record_usercmd(cmd);
        let predicted =
            predictor.predict_player_state(&latest_acked, cmd.server_time, clipmap, &[]);

        let origin_err = (predicted.origin - server_ps.origin).length();
        let vel_err = (predicted.velocity - server_ps.velocity).length();
        assert!(
            origin_err < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick t={}ms origin drift={origin_err:.6} (pred={:?}, srv={:?})",
            cmd.server_time,
            predicted.origin,
            server_ps.origin
        );
        assert!(
            vel_err < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick t={}ms velocity drift={vel_err:.6} (pred={:?}, srv={:?})",
            cmd.server_time,
            predicted.velocity,
            server_ps.velocity
        );
    }

    (server_ps, predictor)
}

#[test]
fn differential_strafe_jump_trajectory_matches_within_0_01_units() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-4096.0, -4096.0, -64.0),
        Vec3::new(4096.0, 4096.0, 0.0),
        solid,
    );
    let cm = b.build();

    let mut cmds = Vec::new();
    let mut yaw = 0.0_f32;
    for tick in 1..=120 {
        // Run forward, jump every 32 ticks, and smoothly sweep yaw for air strafe acceleration.
        let jump = if tick % 32 == 8 { 127 } else { 0 };
        yaw += 0.75;
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            right_move: 127,
            up_move: jump,
            angles: Vec3::new(0.0, yaw, 0.0),
            ..PmoveInput::default()
        };
        cmds.push(pmove_input_to_usercmd(&input, 3));
    }

    let (final_srv, _) = run_differential_trajectory(
        "strafe_jump",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &cmds,
        6, // 48ms simulated snapshot latency
    );
    assert!(
        final_srv.origin.length() > 150.0,
        "expected meaningful strafe-jump travel"
    );
}

#[test]
fn differential_stairs_and_ramps_match_within_0_01_units() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    // Floor z in [-64, 0]
    b.add_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(1024.0, 256.0, 0.0),
        solid,
    );
    // Three 16-unit climbable stairs (z=16, z=32, z=48)
    b.add_box(
        Vec3::new(40.0, -128.0, 0.0),
        Vec3::new(96.0, 128.0, 16.0),
        solid,
    );
    b.add_box(
        Vec3::new(96.0, -128.0, 0.0),
        Vec3::new(152.0, 128.0, 32.0),
        solid,
    );
    b.add_box(
        Vec3::new(152.0, -128.0, 0.0),
        Vec3::new(240.0, 128.0, 48.0),
        solid,
    );
    // Walkable 30° ramp rising from x=240 (z=48) to x=640
    let angle = 30.0_f32.to_radians();
    let ramp_normal = Vec3::new(-angle.sin(), 0.0, angle.cos());
    let ramp_dist = ramp_normal.dot(Vec3::new(240.0, 0.0, 48.0));
    b.add_convex_brush(
        &[
            (Vec3::X, 640.0),
            (-Vec3::X, -240.0),
            (Vec3::Y, 128.0),
            (-Vec3::Y, 128.0),
            (-Vec3::Z, 0.0),
            (ramp_normal, ramp_dist),
        ],
        solid,
    );
    let cm = b.build();

    let cmds: Vec<UserCmd> = (1..=180)
        .map(|tick| {
            pmove_input_to_usercmd(
                &PmoveInput {
                    server_time: tick * 8,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                3,
            )
        })
        .collect();

    let (final_srv, _) = run_differential_trajectory(
        "stairs_and_ramps",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &cmds,
        8, // 64ms simulated latency
    );
    assert!(
        final_srv.origin.z > 80.0,
        "expected player to climb stairs and 30 deg ramp, got {:?}",
        final_srv.origin
    );
}

#[test]
fn differential_crouch_and_prone_clearance_match_within_0_01_units() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);

    // Base floor
    b.add_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(512.0, 256.0, 0.0),
        solid,
    );
    // Low prone-only tunnel ceiling z in [44, 96] over x in [32, 96]
    b.add_box(
        Vec3::new(32.0, -128.0, 44.0),
        Vec3::new(96.0, 128.0, 96.0),
        solid,
    );
    let cm = b.build();

    let mut cmds = Vec::new();
    for tick in 1..=260 {
        let mut input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            ..PmoveInput::default()
        };
        if tick == 2 {
            // Toggle prone to crawl beneath the z=44 tunnel ceiling.
            input.wbuttons = WButtons::PRONE;
        } else if tick == 220 {
            // Stand back up after clearing the tunnel.
            input.wbuttons = WButtons::PRONE;
        }
        cmds.push(pmove_input_to_usercmd(&input, 3));
    }

    let (final_srv, _) = run_differential_trajectory(
        "crouch_prone",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &cmds,
        5,
    );
    assert!(
        final_srv.origin.x > 120.0,
        "expected player to crawl through low ceiling tunnel and exit past x=120, got {:?}",
        final_srv.origin
    );
}

#[test]
fn differential_ladder_climb_matches_within_0_01_units() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    let ladder = b.add_shader("textures/common/ladder", SURF_LADDER, CONTENTS_SOLID);

    // Base floor
    b.add_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(512.0, 256.0, 0.0),
        solid,
    );
    // Vertical SURF_LADDER face at x = 40, z in [0, 256]
    b.add_box(
        Vec3::new(40.0, -64.0, 0.0),
        Vec3::new(72.0, 64.0, 256.0),
        ladder,
    );
    let cm = b.build();

    let cmds: Vec<UserCmd> = (1..=140)
        .map(|tick| {
            pmove_input_to_usercmd(
                &PmoveInput {
                    server_time: tick * 8,
                    forward_move: 127,
                    angles: Vec3::new(-60.0, 0.0, 0.0),
                    ..PmoveInput::default()
                },
                3,
            )
        })
        .collect();

    let (final_srv, _) = run_differential_trajectory(
        "ladder_climb",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &cmds,
        5,
    );
    assert!(
        final_srv.origin.z > 120.0,
        "expected player to climb SURF_LADDER above z=120, got {:?}",
        final_srv.origin
    );
}

#[test]
fn differential_reconciliation_handles_server_knockback_and_teleport_cleanly() {
    let cm = ClipMap::empty();
    let cfg = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let mut predictor = PredictionState::new(cfg);
    let base = make_initial_player_state(Vec3::new(0.0, 0.0, 500.0));
    predictor.predict_player_state(&base, 0, &cm, &[]);

    let cmd = pmove_input_to_usercmd(
        &PmoveInput {
            server_time: 16,
            forward_move: 127,
            ..PmoveInput::default()
        },
        3,
    );
    predictor.record_usercmd(cmd);
    let pred_before = predictor.predict_player_state(&base, 16, &cm, &[]).origin;

    // Server applies a 32-unit lateral explosion knockback.
    let mut knocked = predictor.predicted_player_state().clone();
    knocked.origin.y += 32.0;
    predictor.predict_player_state(&knocked, 16, &cm, &[]);
    assert!((predictor.last_prediction_error - 32.0).abs() < 0.01);
    // At t=16ms, smoothed origin preserves continuity with pred_before.
    assert!((predictor.smoothed_origin(16) - pred_before).length() < 0.01);
    // After 100ms (`cg_errordecay`), smoothed origin converges exactly to server position.
    assert!((predictor.smoothed_origin(116) - knocked.origin).length() < 0.01);

    // Server teleports player with EF_TELEPORT_BIT toggled -> immediate snap.
    let mut teleported = knocked.clone();
    teleported.command_time = 24;
    teleported.origin = Vec3::new(1024.0, -512.0, 256.0);
    teleported.e_flags ^= EF_TELEPORT_BIT;
    predictor.predict_player_state(&teleported, 24, &cm, &[]);
    assert_eq!(predictor.smoothed_origin(24), teleported.origin);
}

/// Optional live `etlded` differential prediction smoke test.
///
/// Skips immediately unless `ETGOLD_TEST_SERVER` (e.g. `127.0.0.1:27960`) is set.
#[test]
fn optional_live_etlded_prediction_smoke() {
    let Ok(addr_str) = std::env::var("ETGOLD_TEST_SERVER") else {
        return;
    };
    let server_addr: SocketAddr = addr_str
        .parse()
        .expect("ETGOLD_TEST_SERVER must be a valid host:port SocketAddr");

    let mut client =
        NetClient::bind_ephemeral(NetClientConfig::default()).expect("bind ephemeral UDP socket");
    client.connect(server_addr).expect("initiate handshake");

    let mut predictor = PredictionState::new(PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    });
    let empty_cm = ClipMap::empty();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut snapshots_seen = 0usize;

    while Instant::now() < deadline && snapshots_seen < 15 {
        for event in client.poll().expect("poll UDP socket") {
            if let ClientEvent::Snapshot(snap) = event
                && snap.valid
            {
                snapshots_seen += 1;
                let cmd = UserCmd {
                    server_time: snap.server_time + 16,
                    ..UserCmd::default()
                };
                predictor.record_usercmd(cmd);
                let _ = client.push_usercmd(cmd);
                let _ = client.send_packet(false);
                predictor.predict_player_state(
                    &snap.player_state,
                    snap.server_time,
                    &empty_cm,
                    &[],
                );
            }
        }
        if client.state() == ConnectionState::Disconnected {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let _ = client.disconnect();
    assert!(
        snapshots_seen > 0,
        "expected at least one valid snapshot from live etlded at {server_addr}"
    );
}
