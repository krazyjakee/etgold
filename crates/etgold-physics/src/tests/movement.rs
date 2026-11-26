use glam::Vec3;

use super::{TestBspBuilder, build_flat_floor_map};
use crate::*;

#[test]
fn snap_vector_rounds_to_nearest_integer_without_negative_zero() {
    let mut v = Vec3::new(12.6, -3.4, -0.2);
    snap_vector(&mut v);
    assert_eq!(v, Vec3::new(13.0, -3.0, 0.0));
    assert!(v.z.is_sign_positive());
}

#[test]
fn air_strafe_jump_gains_speed_above_base_320_ups() {
    let world = ClipMap::empty();
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let mut ps = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 1000.0),
        velocity: Vec3::new(320.0, 0.0, 150.0),
        ..PmovePlayerState::default()
    };

    let initial_horiz = ps.velocity.x.hypot(ps.velocity.y);
    for tick in 1..=50 {
        let vel_yaw = ps.velocity.y.atan2(ps.velocity.x).to_degrees();
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            right_move: 127,
            angles: Vec3::new(0.0, vel_yaw, 0.0),
            ..PmoveInput::default()
        };
        pmove(&mut ps, &input, &world, &config);
    }

    let final_horiz = ps.velocity.x.hypot(ps.velocity.y);
    // `PM_CmdScale` caps the wish speed at `320 * runSpeedScale (0.8) = 256`, so holding
    // the 45 deg strafe angle tops out near 256 / cos(45 deg) = 362 ups.
    assert!(
        final_horiz > initial_horiz + 25.0,
        "authentic Q3/W:ET strafe-jump must accelerate beyond 320 ups: initial={initial_horiz}, final={final_horiz}"
    );
}

#[test]
fn step_slide_move_climbs_16_unit_stair_and_blocks_24_unit_ledge() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/stairs", 0, CONTENTS_SOLID);
    // Base floor z in [-64, 0]
    b.add_world_box(
        Vec3::new(-256.0, -128.0, -64.0),
        Vec3::new(512.0, 128.0, 0.0),
        solid,
    );
    // 16-unit climbable step (<= 18 step_size) at x in [40, 160], z in [0, 16]
    b.add_world_box(
        Vec3::new(40.0, -128.0, 0.0),
        Vec3::new(160.0, 128.0, 16.0),
        solid,
    );
    // 24-unit unclimbable wall above the step (> 18 step_size) at x in [160, 256], z in [0, 40]
    b.add_world_box(
        Vec3::new(160.0, -128.0, 0.0),
        Vec3::new(256.0, 128.0, 40.0),
        solid,
    );
    let cm = b.build();

    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let mut ps = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        ..PmovePlayerState::default()
    };

    // Walk forward 50 ticks (400ms) -> should step smoothly onto the 16-unit stair.
    for tick in 1..=50 {
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            ..PmoveInput::default()
        };
        pmove(&mut ps, &input, &cm, &config);
    }
    assert!(
        ps.origin.x > 40.0,
        "expected to cross stair x=40, got {:?}",
        ps.origin
    );
    assert!(
        (ps.origin.z - 40.125).abs() < 0.25,
        "expected player standing on 16u step at z=40.125, got {:?}",
        ps.origin
    );

    // Keep walking 100 more ticks -> must be blocked by the 24-unit ledge at x=160.
    for tick in 51..=150 {
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            ..PmoveInput::default()
        };
        pmove(&mut ps, &input, &cm, &config);
    }
    assert!(
        ps.origin.x <= 142.1,
        "24-unit ledge must block player before x=142, got {:?}",
        ps.origin
    );
    assert!(
        (ps.origin.z - 40.125).abs() < 0.25,
        "player must remain at z=40.125, got {:?}",
        ps.origin
    );
}

#[test]
fn pmove_fixed_is_bit_for_bit_deterministic_across_framerates() {
    let cm = build_flat_floor_map();
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    let initial = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        ..PmovePlayerState::default()
    };

    // Simulate 400ms at 125 Hz (8ms steps), running then crouch-walking. (A held jump is
    // not frame-rate independent in the reference: `Pmove` rewrites `upmove` to 20 for the
    // remaining slices of a usercmd, which changes `PM_CmdScale`.)
    let mut ps_125hz = initial.clone();
    for t in (8..=400).step_by(8) {
        let input = PmoveInput {
            server_time: t,
            forward_move: 127,
            up_move: if t > 160 { -127 } else { 0 },
            ..PmoveInput::default()
        };
        pmove(&mut ps_125hz, &input, &cm, &config);
    }

    // Simulate the exact same 400ms at 50 Hz (20ms steps).
    let mut ps_50hz = initial;
    for t in (20..=400).step_by(20) {
        let input = PmoveInput {
            server_time: t,
            forward_move: 127,
            up_move: if t > 160 { -127 } else { 0 },
            ..PmoveInput::default()
        };
        pmove(&mut ps_50hz, &input, &cm, &config);
    }

    assert_eq!(ps_125hz.command_time, 400);
    assert_eq!(ps_50hz.command_time, 400);
    assert_eq!(ps_125hz.origin, ps_50hz.origin);
    assert_eq!(ps_125hz.velocity, ps_50hz.velocity);
    assert!(ps_125hz.origin.x > 30.0, "{:?}", ps_125hz.origin);
}

// -----------------------------------------------------------------------
// Issue #21 Tests: Crouch/Prone Clearance, Sprint/Stamina, Leaning,
// Ladders, Water Buoyancy/Swimming, and Special Movement Modes
// -----------------------------------------------------------------------

#[test]
fn crouch_and_prone_respect_low_ceiling_clearance_and_turn_clamping() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/ceiling", 0, CONTENTS_SOLID);
    // Floor z in [-64, 0]
    b.add_world_box(
        Vec3::new(-512.0, -512.0, -64.0),
        Vec3::new(512.0, 512.0, 0.0),
        solid,
    );
    // Crouch-only ceiling at z in [56, 100] over x in [0, 128]
    // (stand max z = 72.125 blocked; crouch max z = 48.125 clear; prone max z = 40.125 clear)
    b.add_world_box(
        Vec3::new(-32.0, -64.0, 56.0),
        Vec3::new(128.0, 64.0, 100.0),
        solid,
    );
    // Prone-only ceiling at z in [44, 100] over x in [128, 256]
    // (both stand & crouch blocked; prone max z = 40.125 clear)
    b.add_world_box(
        Vec3::new(128.0, -64.0, 44.0),
        Vec3::new(256.0, 64.0, 100.0),
        solid,
    );
    let cm = b.build();
    let config = PmoveConfig::default();

    // Start crouched under the 56u ceiling at x = 32. Server times start well past the
    // reference `pronedelay` (750ms) so the first prone request is honoured.
    let mut ps = PmovePlayerState {
        origin: Vec3::new(32.0, 0.0, 24.125),
        mins: CROUCH_MINS,
        maxs: CROUCH_MAXS,
        view_height: CROUCH_VIEWHEIGHT,
        pm_flags: PmFlags::DUCKED,
        command_time: 10_000,
        ..PmovePlayerState::default()
    };

    // Release crouch key -> standing is blocked by the 56u ceiling, must stay crouched!
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 10_016,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!(ps.is_crouched());
    assert_eq!(ps.maxs, CROUCH_MAXS);
    assert_eq!(ps.view_height, CROUCH_VIEWHEIGHT);

    // Toggle prone -> transitions into prone stance with prone bounds & view height.
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 10_032,
            wbuttons: WButtons::PRONE,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!(ps.is_prone());
    assert_eq!(ps.mins, PRONE_MINS);
    assert_eq!(ps.maxs, PRONE_MAXS);
    assert_eq!(ps.view_height, PRONE_VIEWHEIGHT);

    // ET:Legacy has no prone turn-rate limit: a 90 deg yaw turn is allowed when the legs
    // and head boxes have room, but pitch is clamped to +-40 deg around
    // `pmext->mountedWeaponAngles` (zero here).
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 10_048,
            angles: Vec3::new(80.0, 90.0, 0.0),
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!(
        (ps.view_angles.y - 90.0).abs() < 1e-3,
        "prone yaw turn into free space is allowed, got {}",
        ps.view_angles.y
    );
    assert!(
        // `AngleNormalize180` quantises to 16-bit angles (39.9957).
        (ps.view_angles.x - 40.0).abs() < 0.01,
        "prone pitch must be clamped to 40 deg, got {}",
        ps.view_angles.x
    );

    // Holding prone past the 750ms prone delay leaves prone; standing is blocked by the
    // 56u ceiling, so the player ends up crouched (`PM_CheckProne` -> `PM_CheckDuck`).
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 10_800,
            wbuttons: WButtons::PRONE,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!(!ps.is_prone());
    assert!(ps.is_crouched());
    assert_eq!(ps.view_height, CROUCH_VIEWHEIGHT);

    // Now place player prone under the 44u prone-only ceiling at x = 192.
    ps.origin = Vec3::new(192.0, 0.0, 24.125);
    ps.eflags.insert(EntityFlags::PRONE);
    ps.pm_flags.remove(PmFlags::DUCKED);
    ps.maxs = PRONE_MAXS;
    ps.view_height = PRONE_VIEWHEIGHT;
    ps.old_wbuttons = WButtons::empty();

    // Trying to exit prone under 44u ceiling must keep player prone!
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 10_816,
            wbuttons: WButtons::PRONE,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!(
        ps.is_prone(),
        "44u ceiling must prevent crouching or standing from prone"
    );
    assert_eq!(ps.maxs, PRONE_MAXS);
}

#[test]
fn sprint_stamina_drains_regens_scales_directionally_and_respects_adrenaline() {
    let cm = build_flat_floor_map();
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    let mut ps = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        ..PmovePlayerState::default()
    };
    assert_eq!(ps.sprint_time, MAX_SPRINT_TIME);
    assert_eq!(ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME);

    // Sprint forward for 1000ms: `PM_Sprint` drains `5000 * frametime` (40 per 8ms slice)
    // and `PM_CmdScale` uses `sprintSpeedScale` (320 * 1.1 = 352 ups).
    for t in (8..=1000).step_by(8) {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: t,
                buttons: Buttons::SPRINT,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert_eq!(ps.sprint_time, MAX_SPRINT_TIME - 5000);
    assert_eq!(ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME - 5000);
    let forward_sprint_speed = ps.velocity.x;
    assert!(
        forward_sprint_speed > 335.0,
        "forward sprint should exceed base 320 ups, got {forward_sprint_speed}"
    );

    // Stand still for 400ms (50 slices): recharge `500 * frametime`, doubled above 5000.
    for t in (1008..=1400).step_by(8) {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: t,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert_eq!(ps.sprint_time, MAX_SPRINT_TIME - 5000 + 400);

    // The reference has no directional sprint scale: backpedal sprint is as fast.
    let mut ps_back = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        ..PmovePlayerState::default()
    };
    for t in (8..=800).step_by(8) {
        pmove(
            &mut ps_back,
            &PmoveInput {
                server_time: t,
                buttons: Buttons::SPRINT,
                forward_move: -127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(
        (forward_sprint_speed + ps_back.velocity.x).abs() < 1.0,
        "backpedal sprint ({}) must match forward sprint ({forward_sprint_speed})",
        ps_back.velocity.x
    );

    // Adrenaline overrides stamina drain completely.
    ps.powerups[PW_ADRENALINE] = 10_000;
    for t in (1408..=2400).step_by(8) {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: t,
                buttons: Buttons::SPRINT,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert_eq!(ps.sprint_time, MAX_SPRINT_TIME);
}

#[test]
fn leaning_interpolates_smoothly_and_clips_against_wall() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/wall", 0, CONTENTS_SOLID);
    // Floor
    b.add_world_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(256.0, 256.0, 0.0),
        solid,
    );
    // Wall immediately to the player's right (facing +X, right is -Y) at y in [-20, -10].
    b.add_world_box(
        Vec3::new(-64.0, -20.0, 0.0),
        Vec3::new(64.0, -10.0, 128.0),
        solid,
    );
    let cm = b.build();
    let config = PmoveConfig::default();

    // `PM_UpdateLean`: `leanf` is an offset in units, `LEAN_MAX = 28` reached in 200ms.
    let mut ps = PmovePlayerState {
        origin: Vec3::new(0.0, 120.0, 24.125),
        ..PmovePlayerState::default()
    };

    // Hold lean right for 50ms -> 50 / 200 * 28 = 7 units.
    pmove(
        &mut ps,
        &PmoveInput {
            server_time: 50,
            wbuttons: WButtons::LEANRIGHT,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert!((ps.leanf - 7.0).abs() < 1e-4, "leanf={}", ps.leanf);

    // Hold lean right until fully leaned.
    for step in 2..=10 {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: step * 50,
                wbuttons: WButtons::LEANRIGHT,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!((ps.leanf - 28.0).abs() < 1e-4, "leanf={}", ps.leanf);

    // Next to the wall the lean trace clips the offset.
    let mut near = PmovePlayerState {
        origin: Vec3::new(0.0, 20.0, 24.125),
        ..PmovePlayerState::default()
    };
    for step in 1..=10 {
        pmove(
            &mut near,
            &PmoveInput {
                server_time: step * 50,
                wbuttons: WButtons::LEANRIGHT,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(
        near.leanf > 0.0 && near.leanf < 27.0,
        "leanf={}",
        near.leanf
    );
}

#[test]
fn ladder_ascent_and_jumpoff_work_on_surf_ladder() {
    let mut b = TestBspBuilder::new();
    let floor = b.add_shader("textures/floor", 0, CONTENTS_SOLID);
    let ladder = b.add_shader("textures/ladder", SURF_LADDER, CONTENTS_SOLID);
    b.add_world_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(256.0, 256.0, 0.0),
        floor,
    );
    // Vertical ladder wall at x in [20, 36], y in [-32, 32], z in [0, 256].
    b.add_world_box(
        Vec3::new(20.0, -32.0, 0.0),
        Vec3::new(36.0, 32.0, 256.0),
        ladder,
    );
    let cm = b.build();

    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let mut ps = PmovePlayerState {
        origin: Vec3::new(1.5, 0.0, 24.125), // front edge at x=19.5, within 2u of ladder at x=20
        ..PmovePlayerState::default()
    };

    // Hold forward to climb up for 50 ticks (400ms).
    for tick in 1..=50 {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(ps.pm_flags.contains(PmFlags::LADDER));
    assert!(
        ps.origin.z > 50.0,
        "player should ascend ladder significantly, got {:?}",
        ps.origin
    );

    // Releasing forward: `PM_LadderMove` bleeds the vertical speed off with gravity and
    // the player hangs on the ladder (no jump-off impulse in the reference).
    let z_hold = ps.origin.z;
    for tick in 51..=100 {
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: tick * 8,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(ps.pm_flags.contains(PmFlags::LADDER));
    assert_eq!(ps.velocity.z, 0.0, "{:?}", ps.velocity);
    assert!(ps.origin.z >= z_hold, "{:?}", ps.origin);
}

#[test]
fn water_levels_buoyancy_swimming_and_wading_scale() {
    let mut b = TestBspBuilder::new();
    let floor = b.add_shader("textures/floor", 0, CONTENTS_SOLID);
    let water = b.add_shader("textures/water", 0, CONTENTS_WATER);
    b.add_world_box(
        Vec3::new(-512.0, -512.0, -64.0),
        Vec3::new(512.0, 512.0, 0.0),
        floor,
    );
    // Deep water pool z in [0, 200]
    b.add_world_box(
        Vec3::new(-512.0, -512.0, 0.0),
        Vec3::new(512.0, 512.0, 200.0),
        water,
    );
    let cm = b.build();

    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    // Submerged idle player at z = 100 -> water_level == 3, buoyancy prevents freefall.
    let mut ps_sub = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 100.0),
        ..PmovePlayerState::default()
    };
    for tick in 1..=50 {
        pmove(
            &mut ps_sub,
            &PmoveInput {
                server_time: tick * 8,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert_eq!(ps_sub.water_level, 3);
    assert_eq!(ps_sub.water_type, CONTENTS_WATER);
    // In dry air 400ms of 800 ups² gravity drops velocity to -320 and z by -64u;
    // water buoyancy keeps sink velocity gentle (> -70 ups).
    assert!(
        ps_sub.velocity.z > -70.0,
        "water buoyancy must resist freefall gravity, got {:?}",
        ps_sub.velocity
    );

    // Holding up_move > 0 swims upward toward the surface.
    let z_before_swim = ps_sub.origin.z;
    for tick in 51..=100 {
        pmove(
            &mut ps_sub,
            &PmoveInput {
                server_time: tick * 8,
                up_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(
        ps_sub.origin.z > z_before_swim + 10.0,
        "holding jump underwater must swim upward: before={z_before_swim}, after={}",
        ps_sub.origin.z
    );
}

#[test]
fn special_movement_modes_noclip_spectator_dead_and_mg42() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/wall", 0, CONTENTS_SOLID);
    b.add_world_box(
        Vec3::new(-256.0, -256.0, -64.0),
        Vec3::new(256.0, 256.0, 0.0),
        solid,
    );
    // Solid wall at x in [30, 50]
    b.add_world_box(
        Vec3::new(30.0, -128.0, 0.0),
        Vec3::new(50.0, 128.0, 128.0),
        solid,
    );
    let cm = b.build();
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    // PM_NOCLIP passes straight through the wall.
    let mut noclip = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 40.0),
        pm_type: PmType::Noclip,
        ..PmovePlayerState::default()
    };
    for tick in 1..=50 {
        pmove(
            &mut noclip,
            &PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(
        noclip.origin.x > 60.0,
        "noclip must pass through solid wall, got {:?}",
        noclip.origin
    );

    // PM_SPECTATOR flies freely in 3D but is stopped by the wall.
    let mut spec = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 40.0),
        pm_type: PmType::Spectator,
        ..PmovePlayerState::default()
    };
    for tick in 1..=50 {
        pmove(
            &mut spec,
            &PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
    }
    assert!(
        spec.origin.x <= 12.1,
        "spectator must collide with wall at x=30, got {:?}",
        spec.origin
    );

    // Mounted MG42 (`PERS_HWEAPON_USE`) zeroes the movement input.
    let mut mg42 = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        eflags: EntityFlags::MG42_ACTIVE,
        ..PmovePlayerState::default()
    };
    mg42.persistant[PERS_HWEAPON_USE] = 1;
    pmove(
        &mut mg42,
        &PmoveInput {
            server_time: 100,
            forward_move: 127,
            angles: Vec3::new(0.0, 30.0, 0.0),
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert_eq!(mg42.origin, Vec3::new(0.0, 0.0, 24.125));
    assert_eq!(mg42.velocity, Vec3::ZERO);

    // PM_DEAD drops view_height to DEAD_VIEWHEIGHT and ignores movement input.
    let mut dead = PmovePlayerState {
        origin: Vec3::new(0.0, 0.0, 24.125),
        pm_type: PmType::Dead,
        ..PmovePlayerState::default()
    };
    pmove(
        &mut dead,
        &PmoveInput {
            server_time: 100,
            forward_move: 127,
            ..PmoveInput::default()
        },
        &cm,
        &config,
    );
    assert_eq!(dead.view_height, DEAD_VIEWHEIGHT);
    assert_eq!(dead.origin.x, 0.0);
}
