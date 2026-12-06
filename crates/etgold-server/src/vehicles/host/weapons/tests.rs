use std::collections::BTreeMap;

use etgold_net::{InlineAreaMask, PlayerState, PlayerVehicleSeat, ProtocolProfile, Snapshot};
use etgold_physics::bg_classes::{WP_GARAND_SCOPE, WP_K43_SCOPE, WP_KAR98, WP_MP40};
use etgold_physics::bg_rules::{
    ZOOM_PITCH_MIN_AMPLITUDE, ZOOM_YAW_AMPLITUDE, ZOOM_YAW_MIN_AMPLITUDE, scoped_sway_angles,
};
use etgold_physics::{IbspCollisionWorld, PmovePlayerState, STAND_VIEWHEIGHT, STAT_HEALTH};

use super::*;
use crate::interest::{
    ClientInterestState, DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE,
    DEFAULT_SNAPSHOT_MTU_BUDGET, DynamicMtuBudget, ObserverView, SpatialGrid,
    select_entities_with_dynamic_mtu,
};
use crate::timing::MAX_ANTILAG_REWIND_MS;
use crate::vehicles::player::NativePlayer;
use crate::vehicles::spawns::parse_vehicle_spawns;
use crate::vehicles::vehicle_state::{ServerVehicle, VEHICLE_ENTITY_BASE};

/// Largest lateral offset (at `BULLET_RANGE`) over 400 shots looking down +X.
fn max_spread(
    host: &mut NativeVehicleGameHost,
    weapon: i32,
    aim_spread: i32,
    airborne: bool,
) -> f32 {
    let bw = bullet_weapon_params(weapon).expect("bullet weapon");
    (0..400)
        .filter_map(|_| {
            host.bullet_direction(weapon, bw, Vec3::ZERO, aim_spread, airborne, false, 0)
        })
        .map(|d| (d.y / d.x).abs().max((d.z / d.x).abs()) * BULLET_RANGE)
        .fold(0.0, f32::max)
}

#[test]
fn rifles_use_fixed_spread_while_smgs_scale_with_aim_spread() {
    let mut host = NativeVehicleGameHost::new();
    // Settled: SMGs tighten to `0.15 * spread`, rifles keep the full 250.
    assert!(max_spread(&mut host, WP_MP40, 0, false) <= 400.0 * 0.15 + 0.5);
    assert!(max_spread(&mut host, WP_KAR98, 0, false) > 200.0);
    // Airborne doubles SMG spread but not rifle spread (the rifle rule is applied last).
    assert!(max_spread(&mut host, WP_MP40, 0, true) > 600.0);
    assert!(max_spread(&mut host, WP_KAR98, 255, true) <= 250.0 + 0.5);
    assert!(bullet_weapon_params(WP_KAR98).is_some_and(|b| b.rifle));
    assert!(bullet_weapon_params(WP_MOBILE_MG42).is_some_and(|b| !b.rifle));
}

#[test]
fn scoped_shots_follow_the_scope_sway() {
    // `sin(0) == 0`: no sway at level time 0.
    assert_eq!(scoped_sway_angles(Vec3::ZERO, 255, 0), Vec3::ZERO);
    // A quarter yaw period (1 / (4 * 0.12) s): full yaw amplitude, settled vs. unsettled.
    let quarter = 2_083;
    let settled = scoped_sway_angles(Vec3::ZERO, 0, quarter);
    let moving = scoped_sway_angles(Vec3::ZERO, 255, quarter);
    assert!(
        (settled.y - ZOOM_YAW_MIN_AMPLITUDE).abs() < 1e-3,
        "{settled:?}"
    );
    assert!((moving.y - ZOOM_YAW_AMPLITUDE).abs() < 1e-3, "{moving:?}");
    assert!(settled.x.abs() <= ZOOM_PITCH_MIN_AMPLITUDE + 1e-6);

    // The shot itself leaves along the swayed view, without random spread.
    let mut host = NativeVehicleGameHost::new();
    for weapon in [WP_K43_SCOPE, WP_GARAND_SCOPE] {
        let bw = bullet_weapon_params(weapon).expect("scoped");
        let dir = host
            .bullet_direction(weapon, bw, Vec3::ZERO, 255, false, false, quarter)
            .expect("dir");
        let (forward, _, _) = angle_vectors(moving);
        assert!(dir.distance(forward.normalize()) < 1e-5);
    }
}

#[test]
fn backstab_needs_the_target_facing_away() {
    let yaw = |y: f32| Vec3::new(0.0, y, 0.0);
    assert!(knife_from_behind(yaw(0.0), yaw(0.0)));
    assert!(
        knife_from_behind(yaw(10.0), Vec3::new(-60.0, 40.0, 0.0)),
        "pitch ignored"
    );
    assert!(
        !knife_from_behind(yaw(0.0), yaw(60.0)),
        "cos 60 = 0.5 is side-on"
    );
    assert!(!knife_from_behind(yaw(0.0), yaw(180.0)), "face to face");
}

fn make_foot_player(
    client_num: i32,
    origin: Vec3,
    velocity: Vec3,
    team: EntityTeam,
) -> NativePlayer {
    let pm_ps = PmovePlayerState {
        origin,
        velocity,
        view_height: STAND_VIEWHEIGHT,
        ..Default::default()
    };
    let mut wire_ps = PlayerState {
        client_num,
        origin,
        velocity,
        viewheight: STAND_VIEWHEIGHT,
        team_num: i32::from(team.wire_id()),
        ..Default::default()
    };
    wire_ps.stats[STAT_HEALTH] = 100;
    NativePlayer::new(pm_ps, wire_ps, team, 0, Vec3::ZERO)
}

fn set_player_motion(host: &mut NativeVehicleGameHost, client_num: i32, pos: Vec3, vel: Vec3) {
    if let Some(p) = host.players.get_mut(&client_num) {
        p.pm_ps.origin = pos;
        p.pm_ps.velocity = vel;
        p.wire_ps.origin = pos;
        p.wire_ps.velocity = vel;
    }
}

fn close_patrol_y_and_vel(tick: i32) -> (f32, f32) {
    // Triangle wave across `[-160, 160]` at 320 u/s (16 u per 50 ms tick) so the close target
    // stays well inside `NEAR_ENTITY_DISTANCE` (1024 u) and runs linearly over ticks 61..=80.
    let phase = (tick - 1).rem_euclid(40);
    if phase < 20 {
        let y = -160.0 + (phase + 1) as f32 * 16.0;
        (y, 320.0)
    } else {
        let y = 160.0 - (phase - 19) as f32 * 16.0;
        (y, -320.0)
    }
}

#[test]
fn distant_throttled_moving_player_rewinds_by_ping_plus_sparse_interp_delay() {
    let world = IbspCollisionWorld::empty();
    let mut host = NativeVehicleGameHost::new();
    host.players.insert(
        0,
        make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
    );
    host.players.insert(
        1,
        make_foot_player(
            1,
            Vec3::new(3200.0, -640.0, 0.0),
            Vec3::new(0.0, 320.0, 0.0),
            EntityTeam::Allies,
        ),
    );
    host.players.insert(
        2,
        make_foot_player(
            2,
            Vec3::new(400.0, -160.0, 0.0),
            Vec3::new(0.0, 320.0, 0.0),
            EntityTeam::Allies,
        ),
    );

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(0.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Axis,
        view_distance: 6000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let baselines = BTreeMap::new();
    let mut grid = SpatialGrid::default();
    let mut interest_state = ClientInterestState::new();
    let mut prev_snap: Option<Snapshot> = None;

    for tick in 1..=80_i32 {
        let t = tick * 50;
        let far_y = -640.0 + 320.0 * (t as f32 / 1000.0);
        set_player_motion(
            &mut host,
            1,
            Vec3::new(3200.0, far_y, 0.0),
            Vec3::new(0.0, 320.0, 0.0),
        );
        let (close_y, close_vy) = close_patrol_y_and_vel(tick);
        set_player_motion(
            &mut host,
            2,
            Vec3::new(400.0, close_y, 0.0),
            Vec3::new(0.0, close_vy, 0.0),
        );
        host.last_frame_time = t;
        host.record_player_antilag(t);

        let tracked = host.tracked_entities(t);
        grid.rebuild(&tracked);
        let budget = DynamicMtuBudget {
            old_snap: prev_snap.as_ref(),
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
            max_entities: usize::MAX,
        };
        let assembled = select_entities_with_dynamic_mtu(
            &world,
            &grid,
            &tracked,
            &observer,
            &mut interest_state,
            &budget,
        );
        prev_snap = Some(Snapshot {
            server_time: t,
            message_num: tick,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities,
            server_command_num: 0,
            valid: true,
        });
    }

    let now = 4_000;
    let ping_ms = 100;
    host.players.get_mut(&0).expect("shooter").ping_ms = ping_ms;
    host.sync_client_sparse_interp_delays(0, &interest_state);

    let far_delay = host.sparse_interp_delay_ms(0, 1);
    assert!(
        (95..=105).contains(&far_delay),
        "distant throttled player should have ~100 ms sparse delay, got {far_delay}"
    );
    assert_eq!(
        host.sparse_interp_delay_ms(0, 2),
        0,
        "close unthrottled player must keep zero extra delay"
    );

    let eye = Vec3::new(0.0, 0.0, 40.0);
    let shot = HitscanShot {
        damage: 20,
        range: BULLET_RANGE,
        falloff: false,
        headshot_bonus: false,
        antilag: true,
        cause: DamageCause::default(),
    };

    // Firing at the ping-only rewound position misses the distant target because the client
    // rendered it `far_delay` (~100 ms = 32 u) further back.
    let far_ping_only_y = -640.0 + 320.0 * ((now - ping_ms) as f32 / 1000.0);
    let dir_ping_only = (Vec3::new(3200.0, far_ping_only_y, 20.0) - eye).normalize();
    host.apply_hitscan_shot(0, 0, eye, dir_ping_only, shot, now, &world);
    assert_eq!(
        host.player_health(1),
        Some(100),
        "ping-only aim must miss the distant target rewound by ping + sparse delay"
    );

    // Firing where the shooter rendered the distant target (`now - ping - far_delay`) hits.
    let far_rendered_y = -640.0 + 320.0 * ((now - ping_ms - far_delay) as f32 / 1000.0);
    let dir_rendered = (Vec3::new(3200.0, far_rendered_y, 20.0) - eye).normalize();
    host.apply_hitscan_shot(0, 0, eye, dir_rendered, shot, now, &world);
    assert_eq!(
        host.player_health(1),
        Some(80),
        "shot aimed at `now - ping - sparse_delay` must hit distant throttled target"
    );

    // Close unthrottled target keeps zero extra delay: extra-delayed aim misses, ping hits.
    let close_extra_y = 160.0 - 320.0 * ((now - ping_ms - 100 - 3000) as f32 / 1000.0);
    let dir_close_extra = (Vec3::new(400.0, close_extra_y, 20.0) - eye).normalize();
    host.apply_hitscan_shot(0, 0, eye, dir_close_extra, shot, now, &world);
    assert_eq!(
        host.player_health(2),
        Some(100),
        "close target must not receive extra sparse interpolation rewind"
    );

    let close_ping_y = 160.0 - 320.0 * ((now - ping_ms - 3000) as f32 / 1000.0);
    let dir_close_ping = (Vec3::new(400.0, close_ping_y, 20.0) - eye).normalize();
    host.apply_hitscan_shot(0, 0, eye, dir_close_ping, shot, now, &world);
    assert_eq!(
        host.player_health(2),
        Some(80),
        "close target must hit at exact ping-only rewind"
    );

    // Even a 0 ms ping (LAN) shooter still rewinds a distant throttled target by `far_delay`.
    {
        let shooter = host.players.get_mut(&0).expect("shooter");
        shooter.ping_ms = 0;
        shooter.last_cmd_time = now;
    }
    let far_lan_y = -640.0 + 320.0 * ((now - far_delay) as f32 / 1000.0);
    let dir_lan = (Vec3::new(3200.0, far_lan_y, 20.0) - eye).normalize();
    host.apply_hitscan_shot(0, 0, eye, dir_lan, shot, now, &world);
    assert_eq!(
        host.player_health(1),
        Some(60),
        "0-ping shooter must still rewind distant throttled target by sparse delay"
    );
}

#[test]
fn distant_throttled_moving_vehicle_and_occupant_rewind_with_sparse_delay() {
    let world = IbspCollisionWorld::empty();
    let mut host = NativeVehicleGameHost::new();
    host.players.insert(
        0,
        make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
    );
    let spawns = parse_vehicle_spawns(
        r#"{
            "classname" "vehicle_spawn"
            "vehicle_type" "transport_truck"
            "team" "allies"
            "origin" "3200 -1600 0"
            "angle" "90"
        }"#,
    );
    let truck = ServerVehicle::from_spawn(VEHICLE_ENTITY_BASE, spawns[0].clone(), 0);
    host.vehicles.push(truck);

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(0.0, 0.0, 50.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Axis,
        view_distance: 6000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let baselines = BTreeMap::new();
    let mut grid = SpatialGrid::default();
    let mut interest_state = ClientInterestState::new();
    let mut prev_snap: Option<Snapshot> = None;

    for tick in 1..=80_i32 {
        let t = tick * 50;
        let y = -1600.0 + 400.0 * (t as f32 / 1000.0);
        host.vehicles[0].move_state.origin = Vec3::new(3200.0, y, 0.0);
        host.vehicles[0].move_state.velocity = Vec3::new(0.0, 400.0, 0.0);
        host.vehicles[0].move_state.command_time = t;
        host.vehicles[0].record_antilag_sample(t);
        host.last_frame_time = t;

        let tracked = host.tracked_entities(t);
        grid.rebuild(&tracked);
        let budget = DynamicMtuBudget {
            old_snap: prev_snap.as_ref(),
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
            max_entities: usize::MAX,
        };
        let assembled = select_entities_with_dynamic_mtu(
            &world,
            &grid,
            &tracked,
            &observer,
            &mut interest_state,
            &budget,
        );
        prev_snap = Some(Snapshot {
            server_time: t,
            message_num: tick,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities,
            server_command_num: 0,
            valid: true,
        });
    }

    let now = 4_000;
    let ping_ms = 100;
    host.players.get_mut(&0).expect("shooter").ping_ms = ping_ms;
    host.sync_client_sparse_interp_delays(0, &interest_state);

    let veh_delay = host.sparse_interp_delay_ms(0, VEHICLE_ENTITY_BASE);
    assert!(
        (95..=105).contains(&veh_delay),
        "distant throttled vehicle should have ~100 ms sparse delay, got {veh_delay}"
    );

    let eye = Vec3::new(0.0, 0.0, 50.0);
    let hp_before = host.vehicles[0].health;
    // Aim at the rear tail of the hull as rendered at `now - ping - veh_delay`:
    // truck hull half-length along Y (yaw 90) is 140 u, so `y_rendered - 120` sits inside the
    // rendered hull while lying behind the ping-only hull (`400 u/s * 0.1 s = 40 u` ahead).
    let y_rendered = -1600.0 + 400.0 * ((now - ping_ms - veh_delay) as f32 / 1000.0);
    let rear_tail = Vec3::new(3200.0, y_rendered - 120.0, 50.0);
    let dir_rear = (rear_tail - eye).normalize();
    host.apply_hitscan_ray(0, 0, eye, dir_rear, 40, now, &world);
    assert_eq!(
        host.vehicles[0].health,
        hp_before - 20,
        "hitscan aimed at rendered distant vehicle tail must register damage"
    );

    // Clearing sparse delays (Classic / unthrottled behavior) makes the same tail shot miss.
    host.set_client_sparse_interp_delays(0, &[]);
    host.apply_hitscan_ray(0, 0, eye, dir_rear, 40, now, &world);
    assert_eq!(
        host.vehicles[0].health,
        hp_before - 20,
        "without sparse delay, ping-only rewind must not hit the extra-delayed tail"
    );

    // Exposed seated passenger rewinds using the parent vehicle's sparse delay.
    let mut passenger = make_foot_player(3, Vec3::ZERO, Vec3::ZERO, EntityTeam::Allies);
    passenger.seat = Some(PlayerVehicleSeat {
        vehicle_entity_num: VEHICLE_ENTITY_BASE,
        seat_index: 1,
    });
    host.players.insert(3, passenger);
    host.vehicles[0].occupants[1] = Some(3);
    host.vehicles[0].antilag_history.clear();
    for tick in 1..=10_i32 {
        let t = 4_000 + tick * 50;
        let y = 400.0 * ((t - 4_000) as f32 / 1000.0);
        host.vehicles[0].move_state.origin = Vec3::new(3200.0, y, 0.0);
        host.vehicles[0].move_state.velocity = Vec3::new(0.0, 400.0, 0.0);
        host.vehicles[0].move_state.command_time = t;
        host.sync_vehicle_occupants(0);
        host.vehicles[0].record_antilag_sample(t);
    }
    let occ_now = 4_500;
    host.last_frame_time = occ_now;
    host.set_client_sparse_interp_delays(0, &[(VEHICLE_ENTITY_BASE, 100)]);
    // Rendered passenger origin at `occ_now - ping(100) - sparse(100) = 4_300`.
    let occ_rendered =
        rewound_vehicle_occupant_origin(&host.vehicles[0], 3, 1, occ_now, occ_now - 200, 200)
            .expect("occupant sample at 4300");
    let occ_ping_only =
        rewound_vehicle_occupant_origin(&host.vehicles[0], 3, 1, occ_now, occ_now - 100, 100)
            .expect("occupant sample at 4400");

    let dir_occ_ping = (occ_ping_only + Vec3::new(0.0, 0.0, 20.0) - eye).normalize();
    host.apply_hitscan_ray(0, 0, eye, dir_occ_ping, 20, occ_now, &world);
    assert_eq!(
        host.player_health(3),
        Some(100),
        "ping-only aim must miss exposed passenger on sparsely delayed vehicle"
    );

    let dir_occ_rendered = (occ_rendered + Vec3::new(0.0, 0.0, 20.0) - eye).normalize();
    host.apply_hitscan_ray(0, 0, eye, dir_occ_rendered, 20, occ_now, &world);
    assert_eq!(
        host.player_health(3),
        Some(80),
        "rendered aim must hit exposed passenger rewound by vehicle ping + sparse delay"
    );
}

#[test]
fn sparse_interp_antilag_clamps_extreme_values_safely() {
    let mut host = NativeVehicleGameHost::new();
    host.players.insert(
        0,
        make_foot_player(0, Vec3::ZERO, Vec3::ZERO, EntityTeam::Axis),
    );

    // Negative and extreme values are clamped strictly to `[0, MAX_SPARSE_INTERP_DELAY_MS]`.
    host.set_client_sparse_interp_delays(0, &[(1, -50), (2, 0), (3, 99_999)]);
    assert_eq!(host.sparse_interp_delay_ms(0, 1), 0);
    assert_eq!(host.sparse_interp_delay_ms(0, 2), 0);
    assert_eq!(
        host.sparse_interp_delay_ms(0, 3),
        ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS
    );

    // Total rewind is strictly bounded to `MAX_ANTILAG_REWIND_MS + MAX_SPARSE_INTERP_DELAY_MS`.
    let max_total = MAX_ANTILAG_REWIND_MS + ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS;
    assert_eq!(
        host.target_antilag_rewind(0, 3, 10_000, 1_000),
        (max_total, 1_000 - max_total)
    );
    // Unthrottled close target remains bounded to `MAX_ANTILAG_REWIND_MS` (250 ms).
    assert_eq!(
        host.target_antilag_rewind(0, 2, 10_000, 1_000),
        (MAX_ANTILAG_REWIND_MS, 1_000 - MAX_ANTILAG_REWIND_MS)
    );
    // Negative ping never rewinds into the future.
    assert_eq!(host.target_antilag_rewind(0, 2, -500, 1_000), (0, 1_000));

    // Cleanup helpers remove both viewer and target entries.
    host.clear_client_sparse_interp_delays(3);
    assert_eq!(host.sparse_interp_delay_ms(0, 3), 0);
    assert!(!host.shooter_has_sparse_interp_delays(0));

    host.set_client_sparse_interp_delays(0, &[(5, 100)]);
    host.clear_all_sparse_interp_delays();
    assert_eq!(host.sparse_interp_delay_ms(0, 5), 0);
}
