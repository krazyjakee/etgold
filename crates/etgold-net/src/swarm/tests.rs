use std::collections::HashSet;
use std::net::SocketAddr;

use glam::Vec3;

use super::*;
use crate::error::NetError;
use crate::msg::short2angle;
use crate::protocol::{PlayerState, ProtocolProfile, UserCmd, buttons};
use crate::snapshot::Snapshot;
use crate::systeminfo::{EtGoldCapabilities, parse_userinfo_etgold};
use crate::vehicle::{
    PlayerVehicleSeat, VehicleNetState, WIRE_MAX_VEHICLE_SEATS, encode_player_vehicle_seat,
};

fn angular_diff_deg(a: f32, b: f32) -> f32 {
    ((a - b + 540.0).rem_euclid(360.0) - 180.0).abs()
}

fn cmd_yaw_deg(cmd: &UserCmd) -> f32 {
    short2angle(cmd.angles[1] as i16).rem_euclid(360.0)
}

fn cmd_pitch_deg(cmd: &UserCmd) -> f32 {
    short2angle(cmd.angles[0] as i16)
}

#[test]
fn swarm_config_validation_supports_up_to_128_clients() {
    let base = SwarmConfig::default();
    assert!(base.validate().is_ok());

    for count in [1usize, 64, 128] {
        let cfg = SwarmConfig {
            client_count: count,
            ..base.clone()
        };
        assert!(cfg.validate().is_ok(), "client_count={count}");
    }

    for bad_count in [0usize, 129, 256] {
        let cfg = SwarmConfig {
            client_count: bad_count,
            ..base.clone()
        };
        assert!(
            matches!(cfg.validate(), Err(NetError::Protocol(_))),
            "bad client_count={bad_count}"
        );
    }

    for bad_tick in [0, -1, -50] {
        let cfg = SwarmConfig {
            tick_ms: bad_tick,
            ..base.clone()
        };
        assert!(
            matches!(cfg.validate(), Err(NetError::Protocol(_))),
            "bad tick_ms={bad_tick}"
        );
    }
}

#[test]
fn vehicle_config_validation_rejects_invalid_settings() {
    let base = SwarmConfig {
        vehicle: SwarmVehicleConfig::enabled(),
        ..SwarmConfig::default()
    };
    assert!(base.validate().is_ok());

    let zero_pulse = SwarmConfig {
        vehicle: SwarmVehicleConfig {
            activate_pulse_ticks: 0,
            ..SwarmVehicleConfig::enabled()
        },
        ..base.clone()
    };
    assert!(matches!(zero_pulse.validate(), Err(NetError::Protocol(_))));

    let zero_switch = SwarmConfig {
        vehicle: SwarmVehicleConfig {
            seat_switch_interval_ticks: Some(0),
            ..SwarmVehicleConfig::enabled()
        },
        ..base.clone()
    };
    assert!(matches!(zero_switch.validate(), Err(NetError::Protocol(_))));

    for bad_seat in [0u8, (WIRE_MAX_VEHICLE_SEATS as u8) + 1] {
        let cfg = SwarmConfig {
            vehicle: SwarmVehicleConfig {
                preferred_seat: Some(bad_seat),
                ..SwarmVehicleConfig::enabled()
            },
            ..base.clone()
        };
        assert!(
            matches!(cfg.validate(), Err(NetError::Protocol(_))),
            "bad preferred_seat={bad_seat}"
        );
    }
}

#[test]
fn scripted_usercmd_is_deterministic_and_covers_all_behaviors() {
    let seed = 0xDEAD_BEEF_1234_5678;
    let mut saw_jump = false;
    let mut saw_attack = false;
    let mut saw_strafe_left = false;
    let mut saw_strafe_right = false;

    for (idx, behavior) in SwarmBehavior::ALL.iter().copied().enumerate() {
        assert_eq!(SwarmBehavior::from_index(idx), behavior);
        for tick in 0..80u64 {
            let server_time = (tick as i32) * 50;
            let a = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
            let b = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
            assert_eq!(
                a, b,
                "non-deterministic command for {behavior:?} tick {tick}"
            );
            assert_eq!(a.server_time, server_time);
            assert!((-127..=127).contains(&a.forward_move));
            assert!((-127..=127).contains(&a.right_move));
            assert!((-127..=127).contains(&a.up_move));
            assert!((0..=65535).contains(&a.angles[0]));
            assert!((0..=65535).contains(&a.angles[1]));
            assert!((0..=65535).contains(&a.angles[2]));

            if a.up_move > 0 {
                saw_jump = true;
            }
            if (a.buttons & buttons::BUTTON_ATTACK) != 0 {
                saw_attack = true;
            }
            if a.right_move < 0 {
                saw_strafe_left = true;
            }
            if a.right_move > 0 {
                saw_strafe_right = true;
            }
        }
    }

    assert!(saw_jump);
    assert!(saw_attack);
    assert!(saw_strafe_left);
    assert!(saw_strafe_right);

    // Different clients produce distinct trajectories.
    let c0 = generate_scripted_usercmd(SwarmBehavior::Circle, 0, 5, 250, seed);
    let c1 = generate_scripted_usercmd(SwarmBehavior::Circle, 1, 5, 250, seed);
    assert_ne!(c0.angles, c1.angles);
}

#[test]
fn load_test_swarm_spawns_native_and_classic_bots_and_steps() {
    let cfg = SwarmConfig {
        client_count: 5,
        server_addr: SocketAddr::from(([127, 0, 0, 1], 27960)),
        tick_ms: 50,
        etgold_native: true,
        seed: 42,
        ..SwarmConfig::default()
    };
    let mut swarm = LoadTestSwarm::new(cfg).unwrap();
    assert_eq!(swarm.clients().len(), 5);

    let mut qports = HashSet::new();
    for (i, bot) in swarm.clients().iter().enumerate() {
        assert_eq!(bot.index(), i);
        assert_eq!(bot.behavior(), SwarmBehavior::from_index(i));
        assert_eq!(bot.client().config().profile, ProtocolProfile::EtGoldNative);
        assert!(!bot.client().config().detect_profile);
        assert!(qports.insert(bot.client().config().qport));
        let etgold = parse_userinfo_etgold(&bot.client().config().userinfo).unwrap();
        assert!(
            etgold
                .capabilities
                .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
        );
    }

    let stats = swarm.step_all();
    assert_eq!(stats.total_clients, 5);
    assert_eq!(stats.connected_clients, 0);
    assert_eq!(stats.active_clients, 0);
    assert_eq!(stats.ticks_executed, 1);
    assert_eq!(stats.seated_clients_observed, 0);
    assert_eq!(stats.vehicle_cmds_sent, 0);
    assert_eq!(stats.activate_pulses_sent, 0);

    // Classic mode configures EtLegacy and omits NATIVE_PROTOCOL.
    let classic = LoadTestSwarm::new(SwarmConfig {
        client_count: 2,
        etgold_native: false,
        ..SwarmConfig::default()
    })
    .unwrap();
    assert_eq!(
        classic.clients()[0].client().config().profile,
        ProtocolProfile::EtLegacy
    );
    let etgold = parse_userinfo_etgold(&classic.clients()[0].client().config().userinfo).unwrap();
    assert!(
        !etgold
            .capabilities
            .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
    );
}

#[test]
fn unseated_vehicle_crew_steers_toward_target_and_pulses_activate() {
    let seed = 0x1234_5678_9ABC_DEF0;
    let ctx = SwarmVehicleContext {
        seat: None,
        vehicle_type_id: None,
        player_origin: Some(Vec3::new(0.0, 0.0, 16.0)),
        target_origin: Some(Vec3::new(0.0, 500.0, 16.0)),
        activate_pulse_ticks: 8,
    };

    let mut pulse_ticks = Vec::new();
    for tick in 0..40u64 {
        let cmd = generate_vehicle_usercmd(&ctx, 2, tick, (tick as i32) * 50, seed);
        assert_eq!(cmd.forward_move, 127);
        assert_ne!(cmd.buttons & buttons::BUTTON_SPRINT, 0);
        assert_eq!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
        assert!(
            angular_diff_deg(cmd_yaw_deg(&cmd), 90.0) < 0.1,
            "expected yaw toward +Y target, got {}",
            cmd_yaw_deg(&cmd)
        );
        if (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0 {
            pulse_ticks.push(tick);
        }
    }

    assert_eq!(pulse_ticks.len(), 5);
    for pair in pulse_ticks.windows(2) {
        assert_eq!(pair[1] - pair[0], 8);
    }

    // Verify SwarmClient prefers an intact vehicle with an open seat over a closer wreck.
    let cfg = SwarmConfig {
        client_count: 1,
        vehicle: SwarmVehicleConfig::enabled()
            .with_target_positions(&[Vec3::new(-900.0, 0.0, 16.0)]),
        ..SwarmConfig::default()
    };
    let mut bot = SwarmClient::new(0, &cfg).unwrap();
    assert_eq!(bot.behavior(), SwarmBehavior::VehicleCrew);
    bot.observe_player_state(&PlayerState {
        origin: Vec3::new(0.0, 0.0, 16.0),
        ..PlayerState::default()
    });
    let wreck = VehicleNetState {
        entity_num: 200,
        vehicle_type_id: VEHICLE_TYPE_TANK,
        origin: Vec3::new(100.0, 0.0, 16.0),
        health: 0,
        max_health: 500,
        seat_count: 2,
        destroyed: true,
        ..VehicleNetState::default()
    };
    let intact_open = VehicleNetState {
        entity_num: 201,
        vehicle_type_id: VEHICLE_TYPE_TANK,
        origin: Vec3::new(-300.0, 0.0, 16.0),
        health: 500,
        max_health: 500,
        seat_count: 2,
        destroyed: false,
        ..VehicleNetState::default()
    };
    bot.observe_vehicles(&[wreck, intact_open]);
    let cmd = bot.next_usercmd(100);
    assert!(
        angular_diff_deg(cmd_yaw_deg(&cmd), 180.0) < 0.1,
        "expected bot to steer toward intact -X vehicle, got {}",
        cmd_yaw_deg(&cmd)
    );
}

#[test]
fn seated_driver_generates_smooth_throttle_steer_turret_aim_and_cannon_fire() {
    let seed = 0xCAFE_BABE_0000_0058;
    let tank_ctx = SwarmVehicleContext {
        seat: Some(PlayerVehicleSeat {
            vehicle_entity_num: 300,
            seat_index: 0,
        }),
        vehicle_type_id: Some(VEHICLE_TYPE_TANK),
        activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
        ..SwarmVehicleContext::default()
    };

    let mut prev: Option<UserCmd> = None;
    let mut saw_positive_throttle = false;
    let mut saw_left_steer = false;
    let mut saw_right_steer = false;
    let mut cannon_fires = 0usize;

    for tick in 0..120u64 {
        let cmd = generate_vehicle_usercmd(&tank_ctx, 0, tick, (tick as i32) * 50, seed);
        assert_eq!(
            cmd.buttons & buttons::BUTTON_ACTIVATE,
            0,
            "seated driver must not pulse +activate"
        );
        assert!((-127..=127).contains(&cmd.forward_move));
        assert!((-127..=127).contains(&cmd.right_move));
        assert!(cmd_pitch_deg(&cmd) >= -11.0 && cmd_pitch_deg(&cmd) <= 7.0);

        if cmd.forward_move > 90 {
            saw_positive_throttle = true;
        }
        if cmd.right_move < -50 {
            saw_left_steer = true;
        }
        if cmd.right_move > 50 {
            saw_right_steer = true;
        }
        if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
            cannon_fires += 1;
        }

        if let Some(last) = prev {
            let throttle_delta = cmd.forward_move.abs_diff(last.forward_move);
            let steer_delta = cmd.right_move.abs_diff(last.right_move);
            let yaw_delta = angular_diff_deg(cmd_yaw_deg(&cmd), cmd_yaw_deg(&last));
            assert!(
                throttle_delta <= 8,
                "abrupt throttle jump {throttle_delta} at tick {tick}"
            );
            assert!(
                steer_delta <= 14,
                "abrupt steering jump {steer_delta} at tick {tick}"
            );
            assert!(
                (yaw_delta - 3.0).abs() < 0.25,
                "expected smooth 3 deg/tick turret traverse, got {yaw_delta}"
            );
        }
        prev = Some(cmd);
    }

    assert!(saw_positive_throttle);
    assert!(saw_left_steer);
    assert!(saw_right_steer);
    assert!(cannon_fires > 0 && cannon_fires < 20);

    // Transport truck drivers drive/steer smoothly without firing a non-existent cannon.
    let truck_ctx = SwarmVehicleContext {
        vehicle_type_id: Some(VEHICLE_TYPE_TRANSPORT_TRUCK),
        ..tank_ctx
    };
    for tick in 0..60u64 {
        let cmd = generate_vehicle_usercmd(&truck_ctx, 0, tick, (tick as i32) * 50, seed);
        assert_eq!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
        assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);
    }
}

#[test]
fn seated_top_mg_gunner_sweeps_aim_and_burst_fires() {
    let seed = 0x5858_5858_AAAA_BBBB;
    let ctx = SwarmVehicleContext {
        seat: Some(PlayerVehicleSeat {
            vehicle_entity_num: 300,
            seat_index: 1,
        }),
        vehicle_type_id: Some(VEHICLE_TYPE_TANK),
        activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
        ..SwarmVehicleContext::default()
    };

    let mut fire_ticks = 0usize;
    let mut cool_ticks = 0usize;
    let mut min_pitch = f32::INFINITY;
    let mut max_pitch = f32::NEG_INFINITY;
    let mut distinct_yaw_buckets = HashSet::new();

    for tick in 0..96u64 {
        let cmd = generate_vehicle_usercmd(&ctx, 1, tick, (tick as i32) * 50, seed);
        assert_eq!(cmd.forward_move, 0);
        assert_eq!(cmd.right_move, 0);
        assert_eq!(cmd.up_move, 0);
        assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);

        if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
            fire_ticks += 1;
        } else {
            cool_ticks += 1;
        }
        let pitch = cmd_pitch_deg(&cmd);
        min_pitch = min_pitch.min(pitch);
        max_pitch = max_pitch.max(pitch);
        distinct_yaw_buckets.insert((cmd_yaw_deg(&cmd) / 30.0).floor() as i32);
    }

    // 6-on / 10-off burst cadence over 96 ticks = 36 fire ticks, 60 cooling ticks.
    assert_eq!(fire_ticks, 36);
    assert_eq!(cool_ticks, 60);
    assert!(
        max_pitch - min_pitch > 25.0,
        "expected vertical MG aim sweep"
    );
    assert!(
        distinct_yaw_buckets.len() >= 6,
        "expected wide horizontal MG aim sweep, got {} buckets",
        distinct_yaw_buckets.len()
    );
}

#[test]
fn seated_rear_bed_passenger_fires_personal_weapon() {
    let seed = 0x7777_8888_9999_0001;
    let truck_passenger_ctx = SwarmVehicleContext {
        seat: Some(PlayerVehicleSeat {
            vehicle_entity_num: 310,
            seat_index: 1,
        }),
        vehicle_type_id: Some(VEHICLE_TYPE_TRANSPORT_TRUCK),
        activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
        ..SwarmVehicleContext::default()
    };
    assert_eq!(
        SwarmVehicleRole::from_seat(1, Some(VEHICLE_TYPE_TRANSPORT_TRUCK)),
        SwarmVehicleRole::Passenger
    );
    assert_eq!(
        SwarmVehicleRole::from_seat(2, None),
        SwarmVehicleRole::Passenger
    );

    let mut fire_ticks = 0usize;
    let mut distinct_yaws = HashSet::new();
    for tick in 0..48u64 {
        let cmd = generate_vehicle_usercmd(&truck_passenger_ctx, 3, tick, (tick as i32) * 50, seed);
        assert_eq!(cmd.forward_move, 0);
        assert_eq!(cmd.right_move, 0);
        assert_eq!(cmd.up_move, 0);
        assert_eq!(cmd.weapon, 3);
        assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);
        if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
            fire_ticks += 1;
        }
        distinct_yaws.insert(cmd.angles[1]);
    }

    assert_eq!(fire_ticks, 20);
    assert!(distinct_yaws.len() >= 15);
}

#[test]
fn seat_observation_from_player_state_and_snapshot_updates_telemetry() {
    let cfg = SwarmConfig {
        client_count: 3,
        vehicle: SwarmVehicleConfig {
            enabled: true,
            activate_pulse_ticks: 5,
            seat_switch_interval_ticks: Some(4),
            preferred_seat: Some(2),
            vehicle_targets: vec![[400, 0, 16]],
        },
        ..SwarmConfig::default()
    };
    let mut swarm = LoadTestSwarm::new(cfg).unwrap();
    assert_eq!(swarm.stats().seated_clients_observed, 0);

    // Unseated ticks emit periodic +activate boarding pulses and zero vehicle_cmds_sent.
    for tick in 0..10i32 {
        for bot in swarm.clients_mut() {
            let _ = bot.next_scripted_tick(tick * 50);
        }
    }
    let pre_stats = swarm.stats();
    assert_eq!(pre_stats.seated_clients_observed, 0);
    assert_eq!(pre_stats.vehicle_cmds_sent, 0);
    assert_eq!(pre_stats.activate_pulses_sent, 6);

    // Bot 0 boards Tank seat 0 (Driver) via Snapshot; Bot 1 boards Truck seat 1 (Passenger).
    let tank = VehicleNetState {
        entity_num: 400,
        vehicle_type_id: VEHICLE_TYPE_TANK,
        origin: Vec3::new(400.0, 0.0, 16.0),
        health: 500,
        max_health: 500,
        seat_count: 2,
        ..VehicleNetState::default()
    };
    let truck = VehicleNetState {
        entity_num: 401,
        vehicle_type_id: VEHICLE_TYPE_TRANSPORT_TRUCK,
        origin: Vec3::new(-400.0, 0.0, 16.0),
        health: 300,
        max_health: 300,
        seat_count: 6,
        ..VehicleNetState::default()
    };
    let mut ps_driver = PlayerState {
        origin: tank.origin,
        ..PlayerState::default()
    };
    let driver_seat = PlayerVehicleSeat {
        vehicle_entity_num: 400,
        seat_index: 0,
    };
    encode_player_vehicle_seat(&mut ps_driver, Some(driver_seat));
    let snap = Snapshot {
        server_time: 1000,
        player_state: ps_driver,
        entities: vec![
            tank.to_entity_state(1000, 0),
            truck.to_entity_state(1000, 0),
        ],
        valid: true,
        ..Snapshot::default()
    };
    assert_eq!(
        swarm.clients_mut()[0].observe_snapshot(&snap),
        Some(driver_seat)
    );
    assert_eq!(
        swarm.clients()[0].vehicle_role(),
        Some(SwarmVehicleRole::Driver)
    );
    assert_eq!(swarm.clients()[0].observed_vehicles().len(), 2);

    let mut ps_passenger = PlayerState {
        origin: truck.origin,
        ..PlayerState::default()
    };
    let passenger_seat = PlayerVehicleSeat {
        vehicle_entity_num: 401,
        seat_index: 1,
    };
    encode_player_vehicle_seat(&mut ps_passenger, Some(passenger_seat));
    swarm.clients_mut()[1].observe_vehicles(&[tank, truck]);
    assert_eq!(
        swarm.clients_mut()[1].observe_player_state(&ps_passenger),
        Some(passenger_seat)
    );
    assert_eq!(
        swarm.clients()[1].vehicle_role(),
        Some(SwarmVehicleRole::Passenger)
    );

    assert_eq!(swarm.stats().seated_clients_observed, 2);

    // Advance seated bots 4 ticks -> seat_switch_interval_ticks triggers `"seat 2"` for Bot 0,
    // while Bot 1 is already in seat index 1 (1-based seat 2) so it stays put.
    for tick in 10..14i32 {
        let _ = swarm.clients_mut()[0].next_scripted_tick(tick * 50);
        let _ = swarm.clients_mut()[1].next_scripted_tick(tick * 50);
    }
    assert_eq!(
        swarm.clients()[0].next_seat_switch_command().as_deref(),
        Some("seat 2")
    );
    assert_eq!(swarm.clients()[1].next_seat_switch_command(), None);

    assert!(swarm.clients_mut()[0].queue_seat_command(Some(2)).is_ok());
    assert!(matches!(
        swarm.clients_mut()[0].queue_seat_command(Some(0)),
        Err(NetError::Protocol(_))
    ));

    let mid_stats = swarm.stats();
    assert_eq!(mid_stats.vehicle_cmds_sent, 8);
    assert_eq!(mid_stats.seat_switch_cmds_sent, 1);

    // Exiting the vehicle clears seat observation and decrements seated_clients_observed.
    let mut ps_exit = PlayerState::default();
    encode_player_vehicle_seat(&mut ps_exit, None);
    assert_eq!(swarm.clients_mut()[0].observe_player_state(&ps_exit), None);
    assert!(!swarm.clients()[0].is_seated());
    assert_eq!(swarm.stats().seated_clients_observed, 1);
}

#[test]
fn vehicle_crew_seeded_replay_is_deterministic() {
    let make_swarm = |seed: u64| {
        LoadTestSwarm::new(SwarmConfig {
            client_count: 4,
            seed,
            vehicle: SwarmVehicleConfig::enabled()
                .with_target_positions(&[Vec3::new(500.0, -200.0, 16.0)]),
            ..SwarmConfig::default()
        })
        .unwrap()
    };

    let run_trace = |swarm: &mut LoadTestSwarm| -> (Vec<UserCmd>, SwarmStats) {
        let tank = VehicleNetState {
            entity_num: 500,
            vehicle_type_id: VEHICLE_TYPE_TANK,
            origin: Vec3::new(500.0, -200.0, 16.0),
            health: 500,
            max_health: 500,
            seat_count: 2,
            ..VehicleNetState::default()
        };
        let truck = VehicleNetState {
            entity_num: 501,
            vehicle_type_id: VEHICLE_TYPE_TRANSPORT_TRUCK,
            origin: Vec3::new(-500.0, 200.0, 16.0),
            health: 300,
            max_health: 300,
            seat_count: 6,
            ..VehicleNetState::default()
        };
        let mut cmds = Vec::new();
        for tick in 0..30i32 {
            if tick == 10 {
                // Seat bots: Driver, Top MG Gunner, Truck Passenger; leave bot 3 on foot.
                let seats = [
                    Some(PlayerVehicleSeat {
                        vehicle_entity_num: 500,
                        seat_index: 0,
                    }),
                    Some(PlayerVehicleSeat {
                        vehicle_entity_num: 500,
                        seat_index: 1,
                    }),
                    Some(PlayerVehicleSeat {
                        vehicle_entity_num: 501,
                        seat_index: 1,
                    }),
                    None,
                ];
                for (bot, seat) in swarm.clients_mut().iter_mut().zip(seats) {
                    bot.observe_vehicles(&[tank, truck]);
                    let mut ps = PlayerState {
                        origin: Vec3::new(100.0, 50.0, 16.0),
                        ..PlayerState::default()
                    };
                    encode_player_vehicle_seat(&mut ps, seat);
                    bot.observe_player_state(&ps);
                }
            }
            for bot in swarm.clients_mut() {
                cmds.push(bot.next_scripted_tick(tick * 50));
            }
        }
        (cmds, swarm.stats())
    };

    let mut swarm_a = make_swarm(0xABCD_EF01_2345_6789);
    let mut swarm_b = make_swarm(0xABCD_EF01_2345_6789);
    let mut swarm_c = make_swarm(0x0000_0000_0000_0001);

    let (cmds_a, stats_a) = run_trace(&mut swarm_a);
    let (cmds_b, stats_b) = run_trace(&mut swarm_b);
    let (cmds_c, _stats_c) = run_trace(&mut swarm_c);

    assert_eq!(cmds_a, cmds_b);
    assert_eq!(stats_a, stats_b);
    assert_eq!(stats_a.seated_clients_observed, 3);
    assert_eq!(stats_a.vehicle_cmds_sent, 60);
    assert!(stats_a.activate_pulses_sent > 0);
    assert_ne!(cmds_a, cmds_c);
}
