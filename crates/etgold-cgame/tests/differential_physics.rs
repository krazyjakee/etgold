//! Differential physics & client-side prediction verification harness (Issue #23).
//!
//! Verifies that scripted movement trajectories (strafe-jumping, 16u climbable stairs, 30° ramps,
//! crouch/prone ceiling clearance, and `SURF_LADDER` climbing) match between a server-stepped
//! simulation and `etgold_cgame::PredictionState` (replaying buffered `UserCmd`s over simulated
//! network latency) to within `< 0.01` Quake units.
//!
//! Issue #67/#68 extend the comparison to the full predicted playerstate (pm_flags, predictable
//! events, bob cycle, weapon state / time, ammo and aim spread), prone body traces, mover riding
//! (`CG_AdjustPositionForMover`), predictable-event reconciliation under latency, and
//! `cg_optimizePrediction`.
//!
//! Issue #161 closes the blind spots of a server that is the same Rust `bg_pmove` port:
//! snapshots also travel through Protocol 84 `playerState_t` delta encoding (unsigned 16-bit
//! `delta_angles`, server animation changes under `cg_optimizePrediction`), prediction replays
//! after a server correction (`oldpmext` history), player-vs-player capsule contact, spline and
//! rotating movers, unrounded `pmove_fixed` command times, grenade / rifle-grenade / scoped
//! weapon cycles and Medic adrenaline sprint.
//!
//! Bit-exact parity against a real ET:Legacy server is the job of `tests/live_etlded.rs`
//! (`ETGOLD_LIVE=1` / `ETGOLD_REQUIRE_LIVE=1`): it loads the real stock BSP clipmap and asserts
//! origin, `pm_flags`, weapon state, ammo and predictable events for every compared snapshot.

use std::collections::VecDeque;
use std::sync::Arc;

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspFace, BspHeader, BspLeaf, BspMap, BspModel,
    BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_cgame::events::{PlayerEventWindow, check_playerstate_events};
use etgold_cgame::interp::{ET_MOVER, SOLID_BMODEL, bg_evaluate_trajectory};
use etgold_cgame::predict::{PredictionConfig, PredictionFrame};
use etgold_cgame::{
    CGameOutput, EF_TELEPORT_BIT, EventContext, EventDispatcher, PredictionState, SplinePaths,
    apply_pmove_to_player_state, entity_angles_at, entity_origin_at, player_state_to_pmove,
    pmove_input_to_usercmd, shortest_angle_delta, usercmd_to_pmove_input,
};
use etgold_net::{
    EntityState, MsgReader, MsgWriter, PlayerState, ProtocolProfile, Trajectory, TrajectoryType,
    UserCmd, read_delta_playerstate, write_delta_playerstate,
};
use etgold_physics::{
    Buttons, CONTENTS_BODY, CONTENTS_SOLID, ClipMap, CompositeWorld, DynamicEntityCollider,
    ENTITYNUM_NONE, EV_FALL_SHORT, EV_FOOTSTEP, MAX_SPRINT_TIME, PW_ADRENALINE, PmoveConfig,
    PmoveInput, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_HEALTH, STAT_SPRINTTIME,
    SURF_LADDER, WButtons, WeaponState, pmove,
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
    inline_models: Vec<BspModel>,
}

impl TestMapBuilder {
    fn new() -> Self {
        let mut b = Self {
            shaders: Vec::new(),
            planes: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            world_brushes: Vec::new(),
            inline_models: Vec::new(),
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

    /// Add an inline brush model (`*1`, `*2`, ...) after all world brushes; returns its index.
    fn add_inline_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> usize {
        self.add_box(mins, maxs, shader_num);
        let brush_idx = self.world_brushes.pop().expect("brush just added");
        self.inline_models.push(BspModel {
            mins,
            maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: brush_idx,
            num_brushes: 1,
        });
        self.inline_models.len()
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
        let mut models = vec![BspModel {
            mins: Vec3::splat(-4096.0),
            maxs: Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes,
        }];
        models.extend(self.inline_models);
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

/// Server time of the first command; well past `PM_JUMP_DELAY` and the 750ms prone delay.
const T0: i32 = 10_000;

fn make_initial_player_state(origin: Vec3) -> PlayerState {
    let mut ps = PlayerState {
        origin,
        command_time: T0,
        mins: STAND_MINS,
        maxs: STAND_MAXS,
        viewheight: STAND_VIEWHEIGHT,
        speed: 320,
        gravity: 800,
        ground_entity_num: ENTITYNUM_NONE,
        ..PlayerState::default()
    };
    ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
    ps.stats[STAT_HEALTH] = 100;
    ps
}

fn cmd_at(tick: i32, input: PmoveInput, weapon: u8) -> UserCmd {
    pmove_input_to_usercmd(
        &PmoveInput {
            server_time: T0 + tick * 8,
            ..input
        },
        weapon,
    )
}

fn fixed_config() -> PmoveConfig {
    PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    }
}

/// Options for [`run_differential`].
#[derive(Clone, Copy, Default)]
struct DiffOptions {
    /// `cg_optimizePrediction`.
    optimize: bool,
    /// Allowed `aimSpreadScale` difference (`aimSpreadScaleFloat` is not networked).
    spread_tolerance: i32,
}

/// Per-tick results of a differential run.
struct DiffRun {
    server: Vec<PlayerState>,
    predicted: Vec<PlayerState>,
    predictor: PredictionState,
}

/// Compare every predicted playerstate field `bg_pmove` owns against the server.
fn assert_ps_match(label: &str, t: i32, pred: &PlayerState, srv: &PlayerState, spread_tol: i32) {
    let origin_err = (pred.origin - srv.origin).length();
    let vel_err = (pred.velocity - srv.velocity).length();
    assert!(
        origin_err < MAX_DIFF_ERROR_UNITS,
        "[{label}] tick t={t}ms origin drift={origin_err:.6} (pred={:?}, srv={:?})",
        pred.origin,
        srv.origin
    );
    assert!(
        vel_err < MAX_DIFF_ERROR_UNITS,
        "[{label}] tick t={t}ms velocity drift={vel_err:.6} (pred={:?}, srv={:?})",
        pred.velocity,
        srv.velocity
    );
    let same = |what: &str, a: i32, b: i32| {
        assert_eq!(a, b, "[{label}] tick t={t}ms {what} pred={a} srv={b}");
    };
    same("pm_flags", pred.pm_flags, srv.pm_flags);
    same("pm_time", pred.pm_time, srv.pm_time);
    same("e_flags", pred.e_flags, srv.e_flags);
    same("event_sequence", pred.event_sequence, srv.event_sequence);
    assert_eq!(pred.events, srv.events, "[{label}] tick t={t}ms events");
    assert_eq!(
        pred.event_parms, srv.event_parms,
        "[{label}] tick t={t}ms event_parms"
    );
    same("bob_cycle", pred.bob_cycle, srv.bob_cycle);
    same("movement_dir", pred.movement_dir, srv.movement_dir);
    same("weapon", pred.weapon, srv.weapon);
    same("weaponstate", pred.weaponstate, srv.weaponstate);
    same("weapon_time", pred.weapon_time, srv.weapon_time);
    same("weapon_delay", pred.weapon_delay, srv.weapon_delay);
    assert_eq!(pred.ammo, srv.ammo, "[{label}] tick t={t}ms ammo");
    assert_eq!(
        pred.ammoclip, srv.ammoclip,
        "[{label}] tick t={t}ms ammoclip"
    );
    assert!(
        (pred.aim_spread_scale - srv.aim_spread_scale).abs() <= spread_tol,
        "[{label}] tick t={t}ms aimSpreadScale pred={} srv={}",
        pred.aim_spread_scale,
        srv.aim_spread_scale
    );
}

/// Run a headless differential test over a scripted sequence of `UserCmd`s with simulated
/// snapshot latency (`latency_ticks` delayed server acknowledgments) and assert that the
/// client-predicted playerstate matches the authoritative server state at every tick.
fn run_differential(
    label: &str,
    clipmap: &ClipMap,
    initial_ps: PlayerState,
    commands: &[UserCmd],
    latency_ticks: usize,
    opts: DiffOptions,
) -> DiffRun {
    let config = fixed_config();

    let mut server_pm = player_state_to_pmove(&initial_ps);
    let mut server_ps = initial_ps.clone();
    let mut predictor = PredictionState::new(config);
    predictor.config = PredictionConfig {
        optimize_prediction: opts.optimize,
        ..PredictionConfig::default()
    };
    let mut snapshot_pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut latest_acked = initial_ps;
    let mut run = DiffRun {
        server: Vec::new(),
        predicted: Vec::new(),
        predictor: PredictionState::default(),
    };

    // Seed initial authoritative snapshot.
    predictor.predict_player_state(&latest_acked, T0, clipmap, &[]);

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
        let predicted = predictor
            .predict_player_state(&latest_acked, cmd.server_time, clipmap, &[])
            .clone();

        assert_ps_match(
            label,
            cmd.server_time,
            &predicted,
            &server_ps,
            opts.spread_tolerance,
        );
        run.server.push(server_ps.clone());
        run.predicted.push(predicted);
    }

    run.predictor = predictor;
    run
}

/// Backwards-compatible wrapper used by the Issue #23 trajectories.
fn run_differential_trajectory(
    label: &str,
    clipmap: &ClipMap,
    initial_ps: PlayerState,
    commands: &[UserCmd],
    latency_ticks: usize,
) -> (PlayerState, PredictionState) {
    let mut run = run_differential(
        label,
        clipmap,
        initial_ps,
        commands,
        latency_ticks,
        DiffOptions::default(),
    );
    (
        run.server.pop().expect("at least one command"),
        run.predictor,
    )
}

fn flat_floor() -> ClipMap {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-4096.0, -4096.0, -64.0),
        Vec3::new(4096.0, 4096.0, 0.0),
        solid,
    );
    b.build()
}

fn strafe_jump_commands() -> Vec<UserCmd> {
    let mut cmds = Vec::new();
    let mut yaw = 0.0_f32;
    for tick in 1..=240 {
        // Run forward, jump every 120 ticks (beyond PM_JUMP_DELAY) and sweep yaw for air strafe.
        let jump = if tick % 120 == 8 { 127 } else { 0 };
        yaw += 0.75;
        let input = PmoveInput {
            forward_move: 127,
            right_move: 127,
            up_move: jump,
            angles: Vec3::new(0.0, yaw, 0.0),
            ..PmoveInput::default()
        };
        cmds.push(cmd_at(tick, input, 0));
    }
    cmds
}

#[test]
fn differential_strafe_jump_trajectory_matches_within_0_01_units() {
    let cm = flat_floor();
    let (final_srv, _) = run_differential_trajectory(
        "strafe_jump",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &strafe_jump_commands(),
        6, // 48ms simulated snapshot latency
    );
    assert!(
        final_srv.origin.length() > 150.0,
        "expected meaningful strafe-jump travel"
    );
    assert!(
        final_srv.event_sequence > 0,
        "running and landing must raise predictable events"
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
            cmd_at(
                tick,
                PmoveInput {
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                0,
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
    for tick in 1..=300 {
        let mut input = PmoveInput {
            forward_move: 127,
            ..PmoveInput::default()
        };
        if tick == 2 || tick == 280 {
            // Toggle prone to crawl beneath the z=44 tunnel ceiling, then stand back up after
            // clearing it (the reference keeps prone for at least `pronedelay` = 750ms).
            input.wbuttons = WButtons::PRONE;
        }
        cmds.push(cmd_at(tick, input, 0));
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
fn differential_prone_legs_against_wall_match() {
    // Back wall 100 units behind the player: crawling backwards stops when the legs (32 units
    // behind the origin; ET's capsule trace turns the 13.5-wide, 4.8-high legs box into a sphere
    // of radius 4.8) reach the wall, long before the body would.
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-512.0, -512.0, -64.0),
        Vec3::new(512.0, 512.0, 0.0),
        solid,
    );
    b.add_box(
        Vec3::new(-164.0, -512.0, 0.0),
        Vec3::new(-100.0, 512.0, 256.0),
        solid,
    );
    let cm = b.build();

    let cmds: Vec<UserCmd> = (1..=200)
        .map(|tick| {
            let input = if tick == 2 {
                PmoveInput {
                    wbuttons: WButtons::PRONE,
                    ..PmoveInput::default()
                }
            } else if tick > 20 {
                PmoveInput {
                    forward_move: -127,
                    ..PmoveInput::default()
                }
            } else {
                PmoveInput::default()
            };
            cmd_at(tick, input, 0)
        })
        .collect();

    let (final_srv, _) = run_differential_trajectory(
        "prone_wall",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &cmds,
        6,
    );
    let prone = etgold_physics::EntityFlags::PRONE.bits() as i32;
    assert_ne!(final_srv.e_flags & prone, 0, "player is prone");
    assert!(
        final_srv.origin.x - 32.0 - 4.8 >= -100.0 - 0.01,
        "legs stay out of the wall, got {:?}",
        final_srv.origin
    );
    assert!(
        final_srv.origin.x < -50.0,
        "crawled back to the wall, got {:?}",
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
            cmd_at(
                tick,
                PmoveInput {
                    forward_move: 127,
                    angles: Vec3::new(-60.0, 0.0, 0.0),
                    ..PmoveInput::default()
                },
                0,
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

fn armed_player(weapon: i32, clip: i16, reserve: i16) -> PlayerState {
    let mut ps = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    ps.weapon = weapon;
    ps.weapons[0] = (1 << weapon) | (1 << 2);
    ps.ammoclip[weapon as usize] = clip;
    ps.ammo[weapon as usize] = reserve;
    ps.ammoclip[2] = 8;
    ps.ammo[2] = 24;
    ps
}

#[test]
fn differential_weapon_fire_reload_and_switch_match() {
    let cm = flat_floor();
    // MP40: fire through a clip (auto reload), then switch to the Luger and fire it.
    let cmds: Vec<UserCmd> = (1..=1000)
        .map(|tick| {
            let (buttons, weapon) = match tick {
                1..=600 => (Buttons::ATTACK, 3),
                601..=900 => (Buttons::empty(), 3),
                901..=950 => (Buttons::empty(), 2),
                _ => (Buttons::ATTACK, 2),
            };
            cmd_at(
                tick,
                PmoveInput {
                    buttons,
                    forward_move: if tick % 200 < 100 { 127 } else { 0 },
                    ..PmoveInput::default()
                },
                weapon,
            )
        })
        .collect();

    let run = run_differential(
        "weapon",
        &cm,
        armed_player(3, 30, 60),
        &cmds,
        10,
        DiffOptions {
            optimize: false,
            spread_tolerance: 2,
        },
    );
    let last = run.server.last().expect("ran");
    assert_eq!(last.weapon, 2, "switched to the luger");
    assert_eq!(last.ammoclip[3], 30, "mp40 reloaded");
    assert_eq!(last.ammo[3], 30);
    assert!(last.ammoclip[2] < 8, "luger fired");
    assert!(
        run.server
            .iter()
            .any(|ps| ps.weaponstate == WeaponState::Reloading as i32),
        "reload predicted"
    );
}

#[test]
fn optimize_prediction_reproduces_full_prediction() {
    let cm = flat_floor();
    let cmds = strafe_jump_commands();
    let initial = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));

    let full = run_differential(
        "full",
        &cm,
        initial.clone(),
        &cmds,
        8,
        DiffOptions::default(),
    );
    let optimized = run_differential(
        "optimized",
        &cm,
        initial,
        &cmds,
        8,
        DiffOptions {
            optimize: true,
            spread_tolerance: 0,
        },
    );
    for (a, b) in full.predicted.iter().zip(&optimized.predicted) {
        assert_eq!(
            a, b,
            "cg_optimizePrediction must not change the predicted state"
        );
    }
    assert!(
        optimized.predictor.stats.num_played_back > 0,
        "saved states were reused"
    );
    assert_eq!(
        optimized.predictor.stats.num_predicted, 1,
        "only the newest command is simulated"
    );

    // Weapon fire too (aim spread may differ by the non-networked fraction).
    let fire: Vec<UserCmd> = (1..=300)
        .map(|tick| {
            cmd_at(
                tick,
                PmoveInput {
                    buttons: Buttons::ATTACK,
                    ..PmoveInput::default()
                },
                3,
            )
        })
        .collect();
    let opts = DiffOptions {
        optimize: true,
        spread_tolerance: 2,
    };
    run_differential(
        "optimized_fire",
        &cm,
        armed_player(3, 30, 60),
        &fire,
        8,
        opts,
    );
}

#[test]
fn jump_and_land_events_fire_once_under_100ms_latency() {
    let cm = flat_floor();
    let config = fixed_config();
    let latency_ticks = 13; // 104ms

    let cmds: Vec<UserCmd> = (1..=400)
        .map(|tick| {
            let up = if tick == 10 || tick == 200 { 127 } else { 0 };
            cmd_at(
                tick,
                PmoveInput {
                    forward_move: 127,
                    up_move: up,
                    ..PmoveInput::default()
                },
                0,
            )
        })
        .collect();

    let initial = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut predictor = PredictionState::new(config);
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut acked = initial;
    let mut dispatcher = EventDispatcher::new();
    let sounds = Default::default();
    let names = Default::default();

    let mut ops = PlayerEventWindow::of(predictor.predict_player_state(&acked, T0, &cm, &[]));
    dispatcher.dispatch_player_events(
        predictor.predicted_player_state(),
        &EventContext {
            sound_table: &sounds,
            players: &names,
            server_time_ms: T0,
            target_effect: "",
            ..EventContext::default()
        },
        &mut CGameOutput::new(),
    );

    let mut issued: Vec<(i32, i32)> = Vec::new();
    let mut first_footstep_tick = None;
    let mut first_server_footstep_tick = None;
    for (tick, &cmd) in cmds.iter().enumerate() {
        pmove(&mut server_pm, &usercmd_to_pmove_input(&cmd), &cm, &config);
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
            if first_server_footstep_tick.is_none() && acked.events.contains(&EV_FOOTSTEP) {
                first_server_footstep_tick = Some(tick);
            }
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict_player_state(&acked, cmd.server_time, &cm, &[])
            .clone();
        let window = PlayerEventWindow::of(&predicted);
        let (ps_events, ps_events_len) = check_playerstate_events(&window, &ops);
        for &(seq, event, _) in &ps_events[..ps_events_len] {
            issued.push((seq, event));
            if event == EV_FOOTSTEP && first_footstep_tick.is_none() {
                first_footstep_tick = Some(tick);
            }
        }
        ops = window;
        dispatcher.dispatch_player_events(
            &predicted,
            &EventContext {
                sound_table: &sounds,
                players: &names,
                server_time_ms: cmd.server_time,
                target_effect: "",
                ..EventContext::default()
            },
            &mut CGameOutput::new(),
        );
    }

    // Every server event is issued exactly once, in order, with no duplicates.
    let seqs: Vec<i32> = issued.iter().map(|(s, _)| *s).collect();
    let expected: Vec<i32> = (0..server_ps.event_sequence).collect();
    assert_eq!(seqs, expected, "each predictable event fires exactly once");
    assert_eq!(
        issued.iter().filter(|(_, e)| *e == EV_FALL_SHORT).count(),
        2,
        "one landing per jump: {issued:?}"
    );
    assert_eq!(
        dispatcher.issued_player_event_count(),
        server_ps.event_sequence,
        "EventDispatcher agrees"
    );

    // Local footsteps play from prediction, a full latency window before the snapshot has them.
    let local = first_footstep_tick.expect("footsteps predicted");
    let remote = first_server_footstep_tick.expect("server footsteps");
    assert!(
        local + latency_ticks <= remote + 1,
        "predicted footstep at tick {local}, snapshot at tick {remote}"
    );
}

/// Snapshot entity for a lift (`ET_MOVER`, inline model `*1`) rising at 40 units/s from `T0`.
fn lift_entity(model: usize) -> EntityState {
    EntityState {
        number: 100,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: T0,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(0.0, 0.0, 40.0),
        },
        ..EntityState::default()
    }
}

fn lift_collider(lift: &EntityState, model: usize, time: i32) -> DynamicEntityCollider {
    DynamicEntityCollider::InlineModel {
        entity_num: lift.number,
        model_idx: model,
        origin: bg_evaluate_trajectory(&lift.pos, time),
        angles_deg: Vec3::ZERO,
    }
}

#[test]
fn riding_a_moving_lift_has_zero_prediction_error() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-1024.0, -1024.0, -64.0),
        Vec3::new(1024.0, 1024.0, -32.0),
        solid,
    );
    let model = b.add_inline_box(
        Vec3::new(-64.0, -64.0, 0.0),
        Vec3::new(64.0, 64.0, 16.0),
        solid,
    );
    let cm = b.build();
    let lift = lift_entity(model);
    let entities = vec![lift];
    let config = fixed_config();
    let latency_ticks = 12; // 96ms

    // Server: the mover pushes its rider (`G_MoverPush`), then the command runs against the
    // lift at its new position.
    let mut initial = make_initial_player_state(Vec3::new(0.0, 0.0, 16.0 + 24.125));
    initial.ground_entity_num = lift.number;
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut acked = initial.clone();

    let mut predictor = PredictionState::new(config);
    let mut naive = PredictionState::new(config);
    let mut naive_max_error = 0.0_f32;
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &entities,
    };
    predictor.predict(&acked, &frame(T0, T0), &cm, &[]);
    naive.predict_player_state(&acked, T0, &cm, &[lift_collider(&lift, model, T0)]);

    for tick in 1..=200 {
        let cmd = cmd_at(tick, PmoveInput::default(), 0);
        let now = cmd.server_time;

        let push =
            bg_evaluate_trajectory(&lift.pos, now) - bg_evaluate_trajectory(&lift.pos, now - 8);
        if server_pm.ground_entity_num == lift.number {
            server_pm.origin += push;
        }
        let colliders = [lift_collider(&lift, model, now)];
        let world = CompositeWorld {
            clipmap: &cm,
            entities: &colliders,
        };
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&cmd),
            &world,
            &config,
        );
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict(&acked, &frame(acked.command_time, now), &cm, &[])
            .clone();
        let err = (predicted.origin - server_ps.origin).length();
        assert!(
            err < MAX_DIFF_ERROR_UNITS,
            "tick {tick}: predicted {:?} vs server {:?}",
            predicted.origin,
            server_ps.origin
        );
        assert!(
            predictor.last_prediction_error < MAX_DIFF_ERROR_UNITS,
            "tick {tick}: prediction error {}",
            predictor.last_prediction_error
        );
        assert_eq!(predicted.ground_entity_num, lift.number);

        // Without mover adjustment the prediction lags the lift by the latency.
        naive.record_usercmd(cmd);
        let colliders = [lift_collider(&lift, model, acked.command_time)];
        let naive_ps = naive.predict_player_state(&acked, now, &cm, &colliders);
        naive_max_error = naive_max_error.max((naive_ps.origin - server_ps.origin).length());
    }
    assert!(
        server_ps.origin.z > 40.0 + 24.125,
        "the lift carried the player up"
    );
    assert!(
        naive_max_error > 1.0,
        "control: unadjusted prediction lags ({naive_max_error})"
    );
}

#[test]
fn differential_reconciliation_handles_server_knockback_and_teleport_cleanly() {
    let cm = ClipMap::empty();
    let cfg = fixed_config();
    let mut predictor = PredictionState::new(cfg);
    let mut base = make_initial_player_state(Vec3::new(0.0, 0.0, 500.0));
    base.command_time = 0;
    predictor.predict_player_state(&base, 0, &cm, &[]);

    let cmd = pmove_input_to_usercmd(
        &PmoveInput {
            server_time: 16,
            forward_move: 127,
            ..PmoveInput::default()
        },
        0,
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

/// Send `ps` through Protocol 84 `MSG_WriteDeltaPlayerstate` / `MSG_ReadDeltaPlayerstate`
/// against the previous snapshot's playerstate, exactly as the client receives it.
fn wire_round_trip(from: Option<&PlayerState>, ps: &PlayerState) -> PlayerState {
    let profile = ProtocolProfile::EtLegacy;
    let mut w = MsgWriter::new(16_384);
    write_delta_playerstate(&mut w, from, ps, profile).expect("encode playerState_t");
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    read_delta_playerstate(&mut r, from, profile).expect("decode playerState_t")
}

#[test]
fn wire_round_trip_snapshots_keep_optimized_prediction_in_sync() {
    let cm = flat_floor();
    let config = fixed_config();
    let latency_ticks = 6;
    // Server and client both start from what the gamestate's first snapshot carries.
    let spawn = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    let initial = wire_round_trip(None, &spawn);
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut last_wire = Some(initial.clone());
    let mut acked = initial;
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut predictor = PredictionState::new(config);
    predictor.config.optimize_prediction = true;
    predictor.predict_player_state(&acked, T0, &cm, &[]);
    let mut wrapped_delta = false;

    for tick in 1..=240 {
        // Looking past straight down: `PM_UpdateViewAngles` clamps the pitch at 16000 by
        // pushing `delta_angles[PITCH]` negative, i.e. above 32767 on the unsigned wire.
        let input = PmoveInput {
            forward_move: 127,
            right_move: if tick % 60 < 30 { 64 } else { -64 },
            angles: Vec3::new(110.0, tick as f32 * 0.5, 0.0),
            ..PmoveInput::default()
        };
        let cmd = cmd_at(tick, input, 0);
        pmove(&mut server_pm, &usercmd_to_pmove_input(&cmd), &cm, &config);
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        // The server's animation scripts move on; client `Pmove` does not simulate them.
        server_ps.legs_anim = tick / 20;
        server_ps.torso_anim = tick / 15;
        server_ps.legs_timer = (tick * 7) % 300;
        let wire = wire_round_trip(last_wire.as_ref(), &server_ps);
        assert!(
            wire.delta_angles.iter().all(|d| (0..=0xffff).contains(d)),
            "unsigned 16-bit delta_angles on the wire: {:?}",
            wire.delta_angles
        );
        wrapped_delta |= wire.delta_angles[0] > 0x7fff;
        last_wire = Some(wire.clone());
        pipe.push_back(wire);
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict_player_state(&acked, cmd.server_time, &cm, &[])
            .clone();
        assert_ps_match("wire", cmd.server_time, &predicted, &server_ps, 0);
        assert_eq!(
            predictor.stats.last_mismatch, 0,
            "tick {tick}: CG_PredictionOk rejected a correct saved state"
        );
        assert_eq!(
            predictor.stats.num_predicted, 1,
            "tick {tick}: only the newest command is simulated"
        );
    }
    assert!(
        wrapped_delta,
        "the pitch clamp produced a negative delta_angles[PITCH]"
    );
}

#[test]
fn replay_after_a_server_correction_matches_the_server_again() {
    let cm = flat_floor();
    let config = fixed_config();
    let latency_ticks = 10;
    let kick_tick = 40;
    let initial = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut acked = initial;
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut predictor = PredictionState::new(config);
    predictor.predict_player_state(&acked, T0, &cm, &[]);
    let mut jumps = 0;

    for tick in 1..=420 {
        // Tap jump every 160 ms: `PM_JUMP_DELAY` (`pmext->jumpTime`) rejects most taps, so
        // the replay must start from the jump time the first prediction of each command saw.
        let up_move = if tick % 20 == 5 { 127 } else { 0 };
        let cmd = cmd_at(
            tick,
            PmoveInput {
                forward_move: 127,
                up_move,
                ..PmoveInput::default()
            },
            0,
        );
        let before = server_pm.velocity.z;
        pmove(&mut server_pm, &usercmd_to_pmove_input(&cmd), &cm, &config);
        if server_pm.velocity.z > before + 100.0 {
            jumps += 1;
        }
        if tick == kick_tick {
            // Knockback the client cannot predict (`G_Damage` on the server).
            server_pm.velocity += Vec3::new(0.0, 250.0, 300.0);
            server_pm.ground_entity_num = ENTITYNUM_NONE;
        }
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict_player_state(&acked, cmd.server_time, &cm, &[])
            .clone();
        // Until the corrected snapshot arrives the prediction cannot know about the kick.
        if tick < kick_tick || tick >= kick_tick + latency_ticks as i32 {
            assert_ps_match("post_miss", cmd.server_time, &predicted, &server_ps, 0);
        }
    }
    assert!(jumps >= 2, "jumped again after the correction ({jumps})");
}

#[test]
fn diagonal_player_contact_matches_and_never_overlaps() {
    let cm = flat_floor();
    let config = fixed_config();
    let latency_ticks = 8;
    // Another player stands just off the 45 degree line of the walk (`CG_ClipMoveToEntities`:
    // capsule trace against the other player's temp box), so the walker hits a face of it and
    // slides along.
    let other = Vec3::new(64.0, 48.0, 24.125);
    let others = [DynamicEntityCollider::TempBox {
        entity_num: 5,
        origin: other,
        mins: STAND_MINS,
        maxs: STAND_MAXS,
        contents: CONTENTS_BODY,
    }];
    let world = CompositeWorld {
        clipmap: &cm,
        entities: &others,
    };
    let initial = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut acked = initial;
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut predictor = PredictionState::new(config);
    predictor.predict_player_state(&acked, T0, &cm, &others);
    let mut closest = f32::MAX;

    for tick in 1..=150 {
        let input = PmoveInput {
            forward_move: 127,
            angles: Vec3::new(0.0, 45.0, 0.0),
            ..PmoveInput::default()
        };
        let cmd = cmd_at(tick, input, 0);
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&cmd),
            &world,
            &config,
        );
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }
        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict_player_state(&acked, cmd.server_time, &cm, &others)
            .clone();
        assert_ps_match("pvp", cmd.server_time, &predicted, &server_ps, 0);

        // Horizontal distance from the capsule axis to the other player's box.
        let p = server_ps.origin;
        let dx = (other.x - 18.0 - p.x).max(p.x - other.x - 18.0).max(0.0);
        let dy = (other.y - 18.0 - p.y).max(p.y - other.y - 18.0).max(0.0);
        closest = closest.min(dx.hypot(dy));
    }
    assert!(closest < 20.0, "walked into the other player ({closest})");
    assert!(
        closest > 17.5,
        "the 18-unit capsule never overlaps the box ({closest})"
    );
}

/// Stand still on `mover` (inline model `model`) for 200 ticks under 96 ms latency. The server
/// pushes the rider like `G_MoverPush` (the mover's translation, and its yaw onto
/// `delta_angles`); the client predicts with movers at the snapshot time and carries the result
/// to `cg.time` (`CG_AdjustPositionForMover`). Returns the last server playerstate.
fn ride_mover(
    label: &str,
    cm: &ClipMap,
    mover: &EntityState,
    model: usize,
    splines: &Arc<SplinePaths>,
    start: Vec3,
) -> PlayerState {
    let config = fixed_config();
    let latency_ticks = 12;
    let pose = |t: i32| {
        (
            entity_origin_at(mover, t, splines),
            entity_angles_at(mover, t, splines),
        )
    };
    let mut initial = make_initial_player_state(start);
    initial.ground_entity_num = mover.number;
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut acked = initial;
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let entities = vec![*mover];
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &entities,
    };
    let mut predictor = PredictionState::new(config);
    predictor.splines = Arc::clone(splines);
    predictor.predict(&acked, &frame(T0, T0), cm, &[]);

    for tick in 1..=200 {
        let cmd = cmd_at(tick, PmoveInput::default(), 0);
        let now = cmd.server_time;
        let (old_origin, old_angles) = pose(now - 8);
        let (origin, angles) = pose(now);
        if server_pm.ground_entity_num == mover.number {
            server_pm.origin += origin - old_origin;
            server_pm.delta_angles.y += angles.y - old_angles.y;
        }
        let colliders = [DynamicEntityCollider::InlineModel {
            entity_num: mover.number,
            model_idx: model,
            origin,
            angles_deg: angles,
        }];
        let world = CompositeWorld {
            clipmap: cm,
            entities: &colliders,
        };
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&cmd),
            &world,
            &config,
        );
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict(&acked, &frame(acked.command_time, now), cm, &[])
            .clone();
        let err = (predicted.origin - server_ps.origin).length();
        assert!(
            err < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick {tick}: predicted {:?} vs server {:?}",
            predicted.origin,
            server_ps.origin
        );
        let yaw_err = shortest_angle_delta(server_ps.viewangles.y, predicted.viewangles.y).abs();
        assert!(
            yaw_err < 0.05,
            "[{label}] tick {tick}: view yaw {} vs server {}",
            predicted.viewangles.y,
            server_ps.viewangles.y
        );
        assert!(
            predictor.last_prediction_error < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick {tick}: prediction error {}",
            predictor.last_prediction_error
        );
        assert_eq!(
            predicted.ground_entity_num, mover.number,
            "[{label}] tick {tick}"
        );
    }
    server_ps
}

/// A 128x128 platform brush model plus a floor far below it.
fn platform_map() -> (ClipMap, usize) {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -96.0),
        Vec3::new(2048.0, 2048.0, -64.0),
        solid,
    );
    let model = b.add_inline_box(
        Vec3::new(-64.0, -64.0, 0.0),
        Vec3::new(64.0, 64.0, 16.0),
        solid,
    );
    (b.build(), model)
}

#[test]
fn riding_a_spline_train_has_zero_prediction_error() {
    let (cm, model) = platform_map();
    let lump: [&[(&str, &str)]; 2] = [
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "a"),
            ("target", "b"),
            ("origin", "0 0 0"),
        ],
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "b"),
            ("origin", "0 256 0"),
        ],
    ];
    let paths = SplinePaths::from_map_entities(lump.iter().map(|e| e.iter().copied()));
    let splines = Arc::new(paths);
    // `TR_SPLINE` along `a -> b` over 2 s (`effect2Time` selects the path).
    let train = EntityState {
        number: 100,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        effect2_time: 1,
        pos: Trajectory {
            tr_type: TrajectoryType::Spline,
            tr_type_raw: TrajectoryType::Spline.as_i32(),
            tr_time: T0,
            tr_duration: 2000,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(999.0, 0.0, 0.0),
        },
        ..EntityState::default()
    };
    let moved = entity_origin_at(&train, T0 + 1600, &splines);
    assert!(
        moved.y > 100.0,
        "the spline path moves the train: {moved:?}"
    );
    let last = ride_mover(
        "spline",
        &cm,
        &train,
        model,
        &splines,
        Vec3::new(0.0, 0.0, 16.0 + 24.125),
    );
    assert!(
        last.origin.y > 100.0,
        "the train carried the rider: {:?}",
        last.origin
    );
}

#[test]
fn riding_a_rotating_platform_turns_the_view_like_the_server() {
    let (cm, model) = platform_map();
    // `func_rotating`-style platform: 45 degrees a second around its origin.
    let platform = EntityState {
        number: 101,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        apos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: T0,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(0.0, 45.0, 0.0),
        },
        ..EntityState::default()
    };
    let splines = Arc::new(SplinePaths::default());
    // On the rotation axis the rider only turns (`delta_angles[YAW]`).
    let last = ride_mover(
        "rotating",
        &cm,
        &platform,
        model,
        &splines,
        Vec3::new(0.0, 0.0, 16.0 + 24.125),
    );
    // 1.6 s at 45 degrees a second, but each 8 ms push adds the truncated
    // `ANGLE2SHORT(amove[YAW])` (65 shorts, not 65.536) to `delta_angles[YAW]` (`g_mover.c`
    // `G_TryPushingEntity`): 200 * 65 shorts = 71.41 degrees.
    let expected = 200.0 * (45.0_f32 * 0.008 * 65536.0 / 360.0).trunc() * 360.0 / 65536.0;
    assert!(
        (last.viewangles.y - expected).abs() < 0.05,
        "1.6 s at 45 degrees a second: {} (expected {expected})",
        last.viewangles.y
    );
}

#[test]
fn optimize_prediction_matches_full_prediction_with_unrounded_command_times() {
    let cm = flat_floor();
    // 200 fps usercmds (5 ms apart) under `pmove_fixed 1` / `pmove_msec 8`: commands are
    // rounded up to 8 ms slices and some never run `Pmove` at all.
    let cmds: Vec<UserCmd> = (1..=300)
        .map(|tick| {
            pmove_input_to_usercmd(
                &PmoveInput {
                    server_time: T0 + tick * 5,
                    forward_move: 127,
                    right_move: if tick % 80 < 40 { 127 } else { -127 },
                    up_move: if tick % 150 == 20 { 127 } else { 0 },
                    angles: Vec3::new(0.0, tick as f32 * 0.6, 0.0),
                    ..PmoveInput::default()
                },
                0,
            )
        })
        .collect();
    let initial = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    let full = run_differential(
        "unrounded_full",
        &cm,
        initial.clone(),
        &cmds,
        9,
        DiffOptions::default(),
    );
    let optimized = run_differential(
        "unrounded_optimized",
        &cm,
        initial,
        &cmds,
        9,
        DiffOptions {
            optimize: true,
            spread_tolerance: 0,
        },
    );
    for (a, b) in full.predicted.iter().zip(&optimized.predicted) {
        assert_eq!(
            a, b,
            "cg_optimizePrediction must not change the predicted state"
        );
    }
    assert!(optimized.predictor.stats.num_played_back > 0);
    assert_eq!(optimized.predictor.stats.last_mismatch, 0);
}

/// A player carrying `weapons`, holding `weapon`, with `(ammo index, clip, reserve)` ammo.
fn armed_with(weapons: &[i32], weapon: i32, ammo: &[(usize, i16, i16)]) -> PlayerState {
    let mut ps = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    ps.weapon = weapon;
    for &w in weapons {
        ps.weapons[(w / 32) as usize] |= 1 << (w % 32);
    }
    for &(index, clip, reserve) in ammo {
        ps.ammoclip[index] = clip;
        ps.ammo[index] = reserve;
    }
    ps
}

/// `ticks` commands holding `buttons` for the first `hold` ticks of every `period` with
/// `weapon` selected.
fn attack_cycles(ticks: i32, period: i32, hold: i32, weapon: u8) -> Vec<UserCmd> {
    (1..=ticks)
        .map(|tick| {
            let buttons = if tick % period < hold {
                Buttons::ATTACK
            } else {
                Buttons::empty()
            };
            cmd_at(
                tick,
                PmoveInput {
                    buttons,
                    ..PmoveInput::default()
                },
                weapon,
            )
        })
        .collect()
}

/// Weapon differentials: `aimSpreadScaleFloat` is not networked, so a full replay resumes
/// from the integer `aimSpreadScale` exactly like the reference client; that fraction is the
/// only tolerated difference.
const WEAPON_DIFF: DiffOptions = DiffOptions {
    optimize: false,
    spread_tolerance: 2,
};

#[test]
fn differential_multiple_grenade_throws_match() {
    const WP_GRENADE_LAUNCHER: i32 = 4;
    let cm = flat_floor();
    let initial = armed_with(&[WP_GRENADE_LAUNCHER], WP_GRENADE_LAUNCHER, &[(4, 4, 0)]);
    // Cook for 320 ms and release, three times.
    let cmds = attack_cycles(1200, 400, 40, WP_GRENADE_LAUNCHER as u8);
    let run = run_differential("grenades", &cm, initial, &cmds, 10, WEAPON_DIFF);
    let last = run.server.last().expect("ran");
    assert!(
        last.ammoclip[4] <= 2,
        "several grenades thrown: {}",
        last.ammoclip[4]
    );
}

#[test]
fn differential_multiple_rifle_grenades_match() {
    const WP_CARBINE: i32 = 24;
    const WP_M7: i32 = 38;
    let cm = flat_floor();
    let initial = armed_with(&[WP_CARBINE, WP_M7], WP_M7, &[(24, 8, 24), (38, 4, 0)]);
    let cmds = attack_cycles(1200, 300, 30, WP_M7 as u8);
    let run = run_differential("rifle_grenades", &cm, initial, &cmds, 10, WEAPON_DIFF);
    let last = run.server.last().expect("ran");
    assert!(
        last.ammoclip[38] < 4,
        "rifle grenades fired: {}",
        last.ammoclip[38]
    );
}

#[test]
fn differential_empty_clip_scoped_rifle_unscope_timing_matches() {
    const WP_K43: i32 = 31;
    const WP_K43_SCOPE: i32 = 41;
    let cm = flat_floor();
    // Two rounds, no reserve: the scoped rifle runs dry while scoped.
    let initial = armed_with(&[WP_K43, WP_K43_SCOPE], WP_K43_SCOPE, &[(31, 2, 0)]);
    let cmds = attack_cycles(600, 600, 400, WP_K43_SCOPE as u8);
    let run = run_differential("scoped_empty", &cm, initial, &cmds, 10, WEAPON_DIFF);
    assert_eq!(
        run.server.last().expect("ran").ammoclip[31],
        0,
        "clip emptied"
    );
}

#[test]
fn differential_medic_adrenaline_sprint_matches() {
    let cm = flat_floor();
    let sprint: Vec<UserCmd> = (1..=300)
        .map(|tick| {
            cmd_at(
                tick,
                PmoveInput {
                    buttons: Buttons::SPRINT,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                0,
            )
        })
        .collect();
    let mut adrenaline = make_initial_player_state(Vec3::new(0.0, 0.0, 24.125));
    adrenaline.powerups[PW_ADRENALINE] = T0 + 10_000;
    let run = run_differential(
        "adrenaline",
        &cm,
        adrenaline,
        &sprint,
        10,
        DiffOptions::default(),
    );
    let last = run.server.last().expect("ran");
    assert_eq!(
        i32::from(last.stats[STAT_SPRINTTIME]),
        MAX_SPRINT_TIME,
        "adrenaline sprint never tires"
    );
    // Control: the same sprint without adrenaline drains stamina.
    let tired = run_differential(
        "no_adrenaline",
        &cm,
        make_initial_player_state(Vec3::new(0.0, 0.0, 24.125)),
        &sprint,
        10,
        DiffOptions::default(),
    );
    let last = tired.server.last().expect("ran");
    assert!(i32::from(last.stats[STAT_SPRINTTIME]) < MAX_SPRINT_TIME);
}
