use etgold_bsp::{
    NAV_AREA_CROUCH, NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_PRONE, NAV_AREA_TELEPORT,
    NAV_AREA_WALKABLE,
};
use etgold_net::{buttons, short2angle};
use etgold_physics::bg_classes::{WP_KNIFE, WP_LUGER, WP_MP40, WP_PANZERFAUST};
use etgold_physics::{CollisionWorld, LinkedEntity, SURF_LADDER, TraceResult};
use glam::{Vec2, Vec3};

use super::*;
use crate::bots::combat::OwnedWeaponAmmo;
use crate::bots::lifecycle::BotClass;
use crate::bots::locomotion::{
    BotDifficulty, BotLocomotionObservation, BotLocomotionState, LocalObstacle, StuckRecoveryAction,
};
use crate::bots::path::{BotTeam, NavPath, NavWaypoint};

/// Minimal mock [`CollisionWorld`] returning a configurable `SURF_LADDER` wall along `+X`.
struct MockLadderWorld {
    ladder_x: f32,
}

impl CollisionWorld for MockLadderWorld {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        _mins: Vec3,
        maxs: Vec3,
        _model_idx: usize,
        _content_mask: u32,
    ) -> TraceResult {
        if end.x + maxs.x >= self.ladder_x && start.x < self.ladder_x {
            let mut tr = TraceResult::clear(Vec3::new(self.ladder_x - maxs.x, start.y, start.z));
            tr.fraction = 0.25;
            tr.plane_normal = Vec3::NEG_X;
            tr.surface_flags = SURF_LADDER;
            return tr;
        }
        TraceResult::clear(end)
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        _origin: Vec3,
        _angles_deg: Vec3,
    ) -> TraceResult {
        self.box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        _origin: Vec3,
        _angles_deg: Vec3,
    ) -> TraceResult {
        self.box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn point_contents(&self, _point: Vec3, _model_idx: usize) -> u32 {
        0
    }

    fn transformed_point_contents(
        &self,
        _point: Vec3,
        _model_idx: usize,
        _origin: Vec3,
        _angles_deg: Vec3,
    ) -> u32 {
        0
    }

    fn num_inline_models(&self) -> usize {
        0
    }

    fn inline_model_bounds(&self, _model_idx: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn entity_string(&self) -> &str {
        ""
    }

    fn point_leafnum(&self, _point: Vec3) -> usize {
        0
    }

    fn box_leafnums(&self, _mins: Vec3, _maxs: Vec3, _max_leaves: usize) -> Vec<usize> {
        Vec::new()
    }

    fn leaf_cluster(&self, _leaf_num: usize) -> i32 {
        0
    }

    fn leaf_area(&self, _leaf_num: usize) -> i32 {
        0
    }

    fn num_clusters(&self) -> usize {
        1
    }

    fn in_pvs(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }

    fn in_pvs_ignore_portals(&self, _p1: Vec3, _p2: Vec3) -> bool {
        true
    }

    fn cluster_pvs(&self, _cluster: i32) -> Option<&[u8]> {
        None
    }

    fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}

    fn areas_connected(&self, _area1: i32, _area2: i32) -> bool {
        true
    }

    fn write_area_bits(&self, _area: i32, _out: &mut [u8]) -> usize {
        0
    }

    fn link_entity(&mut self, _entity: LinkedEntity) {}

    fn unlink_entity(&mut self, _entity_num: i32) {}

    fn entities_in_box(&self, _mins: Vec3, _maxs: Vec3, _max_count: usize) -> Vec<i32> {
        Vec::new()
    }

    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        _pass_entity_num: i32,
        content_mask: u32,
        _capsule: bool,
    ) -> TraceResult {
        self.box_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents_world_and_entities(&self, _point: Vec3, _pass_entity_num: i32) -> u32 {
        0
    }
}

#[test]
fn script_mover_escort_avoids_crush_zone_and_stays_inside_escort_radius() {
    let tank = ScriptMoverKinematics {
        origin: Vec3::new(500.0, 200.0, 0.0),
        velocity: Vec3::new(120.0, 0.0, 0.0),
        yaw_deg: 0.0,
        hull_mins: Vec3::new(-96.0, -56.0, 0.0),
        hull_maxs: Vec3::new(96.0, 56.0, 96.0),
        escort_radius: 220.0,
    };

    // Point directly ahead of moving tank tracks lies inside the crush corridor.
    let in_front = Vec3::new(660.0, 200.0, 24.0);
    assert!(is_point_in_mover_crush_zone(in_front, &tank));
    // Point directly underneath/inside hull lies inside the crush zone.
    assert!(is_point_in_mover_crush_zone(
        Vec3::new(500.0, 200.0, 16.0),
        &tank
    ));

    // Bot caught ahead of the tracks gets an immediate urgent evade target outside crush zone
    // and still inside escort radius.
    let evade = solve_script_mover_escort_pos(in_front, 0, &tank, None);
    assert!(evade.urgent_evade);
    assert!(
        !is_point_in_mover_crush_zone(evade.target_pos, &tank),
        "evade target {:?} must be outside crush zone",
        evade.target_pos
    );
    assert!(
        evade.target_pos.distance(tank.origin) <= tank.escort_radius,
        "evade target must remain inside escort radius"
    );

    // Multiple bots fan out to distinct safe escort slots behind/beside the moving tank.
    let mut positions = Vec::new();
    for slot in 0..4 {
        let bot_pos = Vec3::new(340.0, 200.0, 0.0);
        let plan = solve_script_mover_escort_pos(bot_pos, slot, &tank, None);
        assert!(!plan.urgent_evade);
        assert!(!is_point_in_mover_crush_zone(plan.target_pos, &tank));
        assert!(plan.target_pos.distance(tank.origin) <= tank.escort_radius);
        assert!(
            plan.target_pos.x < tank.origin.x + tank.hull_maxs.x,
            "forward-moving tank escort should stay behind or beside hull, got {:?}",
            plan.target_pos
        );
        positions.push(plan.target_pos);
    }
    assert!(
        positions[0].distance(positions[1]) > 40.0,
        "distinct bot slots should spread around hull"
    );

    // Reversing tank shifts the crush corridor behind the rear bumper and places escorts ahead
    // or on flanks.
    let reversing_tank = ScriptMoverKinematics {
        velocity: Vec3::new(-110.0, 0.0, 0.0),
        ..tank
    };
    assert!(is_point_in_mover_crush_zone(
        Vec3::new(345.0, 200.0, 24.0),
        &reversing_tank
    ));
    let rev_plan =
        solve_script_mover_escort_pos(Vec3::new(500.0, 320.0, 0.0), 0, &reversing_tank, None);
    assert!(!is_point_in_mover_crush_zone(
        rev_plan.target_pos,
        &reversing_tank
    ));
}

#[test]
fn tank_top_mg_mount_arc_gunnery_overheat_hysteresis_and_dismount() {
    let mut ctrl = TankMountController::new();
    let spec = TankMountSpec {
        mount_origin: Vec3::new(100.0, 0.0, 40.0),
        hull_yaw_deg: 90.0, // Tank facing +Y
        arc_offset_yaw_deg: 0.0,
        half_h_arc_deg: 55.0,
        min_pitch_deg: -35.0,
        max_pitch_deg: 25.0,
        mount_radius: TANK_TOP_MG_MOUNT_RADIUS,
    };

    // 1. Unmounted within reach pulses `+activate` to mount.
    let unmounted_in = TankMountStepInput {
        now_ms: 1_000,
        dt_ms: 50,
        bot_origin: Vec3::new(100.0, -40.0, 0.0),
        eye_height: 40.0,
        is_mounted: false,
        barrel_heat: 0.0,
        health_fraction: 1.0,
        tank_damaged: false,
        at_destination: false,
        spec,
        visible_enemies: &[],
        incoming_damage_dir: None,
    };
    let m1 = ctrl.step(&unmounted_in);
    assert!(m1.press_activate);
    assert!(!m1.fire);

    // 2. Mounted: enemy in front of +Y hull arc is engaged; enemy behind (-Y) is ignored.
    let enemy_in_arc = Vec3::new(120.0, 420.0, 40.0);
    let enemy_behind = Vec3::new(100.0, -350.0, 40.0);
    let mounted_in = TankMountStepInput {
        now_ms: 1_100,
        is_mounted: true,
        bot_origin: spec.mount_origin,
        visible_enemies: &[enemy_behind, enemy_in_arc],
        ..unmounted_in
    };
    let g1 = ctrl.step(&mounted_in);
    assert!(g1.fire);
    assert!(g1.dismount_reason.is_none());
    assert!(
        (g1.aim_angles_deg[1] - 90.0).abs() < 15.0,
        "should aim at enemy inside +Y arc, got yaw {}",
        g1.aim_angles_deg[1]
    );

    // 3. Barrel heat hysteresis: pauses at >= 0.80, stays cooling at 0.60, resumes at <= 0.42.
    let hot = ctrl.step(&TankMountStepInput {
        barrel_heat: 0.85,
        ..mounted_in
    });
    assert!(!hot.fire);
    assert!(ctrl.is_cooling());

    let mid = ctrl.step(&TankMountStepInput {
        barrel_heat: 0.60,
        ..mounted_in
    });
    assert!(
        !mid.fire,
        "must remain cooling until below resume threshold"
    );

    let cool = ctrl.step(&TankMountStepInput {
        barrel_heat: 0.40,
        ..mounted_in
    });
    assert!(cool.fire);
    assert!(!ctrl.is_cooling());

    // 4. Flanked from outside arc triggers dismount + cooldown.
    let flanked = ctrl.step(&TankMountStepInput {
        now_ms: 2_000,
        incoming_damage_dir: Some(Vec3::NEG_Y),
        ..mounted_in
    });
    assert!(flanked.press_activate);
    assert_eq!(
        flanked.dismount_reason,
        Some(TankMountDismountReason::FlankedOutsideArc)
    );
    let remount_blocked = ctrl.step(&TankMountStepInput {
        now_ms: 2_500,
        is_mounted: false,
        ..unmounted_in
    });
    assert!(remount_blocked.in_cooldown);
    assert!(!remount_blocked.press_activate);
}

#[test]
fn ride_mover_calls_distant_lift_then_waits_boards_rides_and_disembarks() {
    let mut ride = RideMoverController::new();
    let mut spec = RideMoverSpec::new(
        Vec3::new(0.0, 0.0, 0.0),     // board station
        Vec3::new(-96.0, 0.0, 0.0),   // safe wait pos
        Vec3::new(0.0, 0.0, 320.0),   // upper station
        Vec3::new(112.0, 0.0, 320.0), // exit walkable polygon
    );
    spec.call_button_pos = Some(Vec3::new(-80.0, 48.0, 32.0));
    spec.ride_button_pos = Some(Vec3::new(20.0, 0.0, 32.0));
    ride.begin(spec, 1_000);

    // 1. Lift starts at top floor -> bot walks to call button and presses `+activate`.
    let c1 = ride.step(&RideMoverObservation {
        now_ms: 1_050,
        bot_origin: Vec3::new(-75.0, 40.0, 0.0),
        mover_origin: Vec3::new(0.0, 0.0, 320.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c1.phase, RideMoverPhase::CallingMover { .. }));
    assert!(c1.press_activate);
    assert_eq!(c1.aim_target, spec.call_button_pos);

    // 2. Lift begins descending -> transitions to `WaitingAtStation` and pauses stuck detection.
    let c2 = ride.step(&RideMoverObservation {
        now_ms: 1_300,
        bot_origin: spec.wait_pos,
        mover_origin: Vec3::new(0.0, 0.0, 220.0),
        mover_velocity: Vec3::new(0.0, 0.0, -100.0),
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c2.phase, RideMoverPhase::WaitingAtStation { .. }));
    assert!(c2.pause_stuck_detection);
    assert_eq!(c2.move_target, Some(spec.wait_pos));

    // 3. Lift arrives and stops at board station -> `Boarding` onto deck.
    let c3 = ride.step(&RideMoverObservation {
        now_ms: 4_500,
        bot_origin: spec.wait_pos,
        mover_origin: Vec3::new(0.0, 0.0, 0.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c3.phase, RideMoverPhase::Boarding { .. }));
    assert_eq!(c3.move_target, Some(Vec3::ZERO));

    // 4. Bot steps onto deck -> `Riding`, presses in-cab start button, pauses stuck while riding.
    let c4 = ride.step(&RideMoverObservation {
        now_ms: 5_000,
        bot_origin: Vec3::new(8.0, 0.0, 0.0),
        mover_origin: Vec3::new(0.0, 0.0, 0.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c4.phase, RideMoverPhase::Riding { .. }));
    assert!(c4.pause_stuck_detection);

    let c5 = ride.step(&RideMoverObservation {
        now_ms: 5_050,
        bot_origin: Vec3::new(10.0, 0.0, 0.0),
        mover_origin: Vec3::new(0.0, 0.0, 0.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(c5.press_activate);
    assert!(matches!(
        c5.phase,
        RideMoverPhase::Riding {
            ride_button_pressed: true,
            ..
        }
    ));

    // 5. Lift ascends mid-shaft -> keeps centered on moving deck with stuck paused.
    let c6 = ride.step(&RideMoverObservation {
        now_ms: 6_500,
        bot_origin: Vec3::new(0.0, 0.0, 160.0),
        mover_origin: Vec3::new(0.0, 0.0, 160.0),
        mover_velocity: Vec3::new(0.0, 0.0, 100.0),
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c6.phase, RideMoverPhase::Riding { .. }));
    assert!(c6.pause_stuck_detection);
    assert_eq!(c6.move_target, Some(Vec3::new(0.0, 0.0, 160.0)));

    // 6. Lift docks at top floor -> `Disembarking` toward exit polygon -> `Completed`.
    let c7 = ride.step(&RideMoverObservation {
        now_ms: 8_500,
        bot_origin: Vec3::new(0.0, 0.0, 320.0),
        mover_origin: Vec3::new(0.0, 0.0, 320.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert!(matches!(c7.phase, RideMoverPhase::Disembarking { .. }));
    assert_eq!(c7.move_target, Some(spec.exit_walkable_pos));

    let c8 = ride.step(&RideMoverObservation {
        now_ms: 9_100,
        bot_origin: spec.exit_walkable_pos,
        mover_origin: Vec3::new(0.0, 0.0, 320.0),
        mover_velocity: Vec3::ZERO,
        mover_yaw_deg: 0.0,
        mover_available: true,
    });
    assert_eq!(c8.phase, RideMoverPhase::Completed);
    assert!(!ride.is_active());
}

#[test]
fn switch_controller_verifies_state_change_for_activate_and_shootable_buttons() {
    // 1. Standard `+activate` `func_button`.
    let mut sw = SwitchInteractionController::new();
    let spec = SwitchSpec {
        goal_id: 77,
        approach_pos: Vec3::new(80.0, 0.0, 0.0),
        face_pos: Vec3::new(112.0, 0.0, 40.0),
        kind: SwitchKind::Activate,
    };
    sw.begin(spec);

    // Too far away -> Approaching.
    let s0 = sw.step(&SwitchObservation {
        now_ms: 100,
        bot_origin: Vec3::ZERO,
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: false,
    });
    assert_eq!(s0.phase, SwitchPhase::Approaching);
    assert!(!s0.press_activate);

    // In reach but facing away (yaw = 180) -> Aiming (does not press prematurely).
    let s1 = sw.step(&SwitchObservation {
        now_ms: 200,
        bot_origin: Vec3::new(80.0, 0.0, 0.0),
        eye_height: 40.0,
        view_angles: Vec3::new(0.0, 180.0, 0.0),
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: false,
    });
    assert_eq!(s1.phase, SwitchPhase::Aiming);
    assert!(!s1.press_activate);
    assert_eq!(s1.aim_target, Some(spec.face_pos));

    // Aligned directly at switch face -> pulses `+activate` and enters Verifying.
    let s2 = sw.step(&SwitchObservation {
        now_ms: 300,
        bot_origin: Vec3::new(80.0, 0.0, 0.0),
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: false,
    });
    assert!(s2.press_activate);
    assert!(!s2.release_goal);
    assert!(matches!(s2.phase, SwitchPhase::Verifying { .. }));

    // Until state changes, holds in Verifying without releasing.
    let s3 = sw.step(&SwitchObservation {
        now_ms: 400,
        bot_origin: Vec3::new(80.0, 0.0, 0.0),
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: false,
    });
    assert!(!s3.release_goal);

    // State change confirmed -> Completed & release_goal.
    let s4 = sw.step(&SwitchObservation {
        now_ms: 450,
        bot_origin: Vec3::new(80.0, 0.0, 0.0),
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: true,
    });
    assert_eq!(s4.phase, SwitchPhase::Completed);
    assert!(s4.release_goal);

    // 2. Shootable `func_button` fires weapon once aligned and verifies state change.
    let mut shoot_sw = SwitchInteractionController::new();
    shoot_sw.begin(SwitchSpec {
        goal_id: 88,
        approach_pos: Vec3::new(0.0, 0.0, 0.0),
        face_pos: Vec3::new(180.0, 0.0, 40.0),
        kind: SwitchKind::Shootable,
    });
    let sh1 = shoot_sw.step(&SwitchObservation {
        now_ms: 1_000,
        bot_origin: Vec3::ZERO,
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: false,
    });
    assert!(sh1.fire_weapon);
    assert!(!sh1.press_activate);
    let sh2 = shoot_sw.step(&SwitchObservation {
        now_ms: 1_100,
        bot_origin: Vec3::ZERO,
        eye_height: 40.0,
        view_angles: Vec3::ZERO,
        water_level: 0,
        weapon: WP_MP40 as u8,
        state_changed: true,
    });
    assert_eq!(sh2.phase, SwitchPhase::Completed);
    assert!(sh2.release_goal);
}

#[test]
fn team_doors_respect_covert_ops_disguise_and_manual_activate() {
    let axis_door = DoorAccessSpec {
        pos: Vec3::new(48.0, 0.0, 24.0),
        manual_activate: true,
        team_owner: Some(BotTeam::Axis),
        allow_disguised_covert: true,
        is_open: false,
    };

    // Axis soldier can activate own team door.
    let ax = evaluate_door_interaction(
        Vec3::ZERO,
        BotTeam::Axis,
        BotClass::Soldier,
        false,
        &axis_door,
        true,
    );
    assert!(matches!(
        ax,
        DoorInteractionDecision::Activate {
            press_activate: true,
            pause_stuck: true,
            ..
        }
    ));

    // Undisguised Allied Covert Ops is blocked.
    let al_undisg = evaluate_door_interaction(
        Vec3::ZERO,
        BotTeam::Allies,
        BotClass::CovertOps,
        false,
        &axis_door,
        true,
    );
    assert_eq!(al_undisg, DoorInteractionDecision::BlockedTeamOnly);

    // Disguised Allied Covert Ops can open Axis team door.
    let al_disg = evaluate_door_interaction(
        Vec3::ZERO,
        BotTeam::Allies,
        BotClass::CovertOps,
        true,
        &axis_door,
        true,
    );
    assert!(matches!(
        al_disg,
        DoorInteractionDecision::Activate {
            press_activate: true,
            ..
        }
    ));

    // Duct posture helper distinguishes prone vs crouch vs standing.
    assert_eq!(
        duct_posture_for_area_flags(NAV_AREA_PRONE),
        DuctPosture::Prone
    );
    assert_eq!(
        duct_posture_for_area_flags(NAV_AREA_CROUCH),
        DuctPosture::Crouched
    );
    assert_eq!(
        duct_posture_for_area_flags(NAV_AREA_WALKABLE),
        DuctPosture::Standing
    );
}

#[test]
fn breakable_detection_weapon_choice_and_no_stuck_kill_loop() {
    let grate = BreakableObstacle::from_aabb(
        14,
        Vec3::new(90.0, -32.0, 0.0),
        Vec3::new(106.0, 32.0, 72.0),
        true,
    );
    let side_glass = BreakableObstacle::from_aabb(
        15,
        Vec3::new(90.0, 220.0, 0.0),
        Vec3::new(106.0, 260.0, 72.0),
        true,
    );
    let hit = detect_blocking_breakable(
        Vec3::ZERO,
        Vec3::new(200.0, 0.0, 0.0),
        None,
        &[side_glass, grate],
    )
    .expect("must detect grate on active path segment");
    assert_eq!(hit.id, 14);

    let inv = [
        OwnedWeaponAmmo {
            weapon_id: WP_PANZERFAUST as u8,
            clip: 1,
            reserve: 3,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_MP40 as u8,
            clip: 32,
            reserve: 64,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_LUGER as u8,
            clip: 8,
            reserve: 24,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_KNIFE as u8,
            clip: 0,
            reserve: 0,
        },
    ];
    // Melee distance or underwater chooses knife; mid-range chooses pistol/SMG (never Panzer).
    assert_eq!(
        select_breakable_weapon(48.0, 0, WP_PANZERFAUST as u8, &inv),
        WP_KNIFE as u8
    );
    assert_eq!(
        select_breakable_weapon(140.0, 3, WP_MP40 as u8, &inv),
        WP_KNIFE as u8
    );
    assert_eq!(
        select_breakable_weapon(140.0, 0, WP_PANZERFAUST as u8, &inv),
        WP_LUGER as u8
    );

    // Shooting a blocking breakable for 2.5 seconds must NOT trigger stuck recovery.
    let mut loco = BotLocomotionState::new();
    loco.set_path(NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(200.0, 0.0, 0.0),
            area_flags: NAV_AREA_WALKABLE,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 200.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    });
    let obs = BotLocomotionObservation {
        dt_ms: 100,
        origin: Vec3::ZERO,
        weapon: WP_LUGER as u8,
        ..Default::default()
    };
    let barrier = [LocalObstacle::BreakableBarrier {
        pos: grate.aim_point,
        aim_point: grate.aim_point,
    }];
    for step_idx in 0..25 {
        let mut step_obs = obs;
        step_obs.server_time_ms = step_idx * 100;
        let res = loco.step(&step_obs, BotDifficulty::Hard, &barrier, true);
        assert_eq!(
            res.stuck_action,
            StuckRecoveryAction::None,
            "clearing breakable must pause stuck escalation at tick {step_idx}"
        );
        assert_ne!(res.cmd.buttons & buttons::BUTTON_ATTACK, 0);
    }

    // Once breakable disappears, bot immediately stops firing and resumes moving forward.
    let resumed = loco.step(&obs, BotDifficulty::Hard, &[], true);
    assert_eq!(resumed.cmd.buttons & buttons::BUTTON_ATTACK, 0);
    assert_eq!(resumed.cmd.forward_move, 127);
}

#[test]
fn ladder_normal_probe_climb_descend_and_anti_oscillation_dismount() {
    let world = MockLadderWorld { ladder_x: 24.0 };
    let normal = probe_ladder_normal(&world, Vec3::new(0.0, 0.0, 48.0), Some(Vec2::X))
        .expect("must detect SURF_LADDER normal");
    assert!((normal - Vec3::NEG_X).length() < 1e-3);

    let mut ladder = LadderTraversalState::new();
    ladder.set_probed_normal(Some(normal));

    // 1. Mid-ladder climb up: faces +X (-normal), pitches upward at -50 deg, holds forward=127.
    let climb = ladder.step(&LadderStepInput {
        dt_ms: 50,
        origin: Vec3::new(4.0, 0.0, 48.0),
        velocity: Vec3::new(0.0, 0.0, 120.0),
        on_ladder: true,
        target_pos: Vec3::new(24.0, 0.0, 200.0),
        next_walkable_pos: Some(Vec3::new(96.0, 0.0, 200.0)),
        ladder_normal: Some(normal),
        waypoint_is_ladder: true,
    });
    assert_eq!(climb.phase, LadderPhase::ClimbingUp);
    assert_eq!(climb.desired_pitch, LADDER_CLIMB_PITCH_DEG);
    assert_eq!(climb.forward_move, 127);
    assert_eq!(climb.up_move, 0);

    // 2. Reaching top lip triggers DismountingTop with level pitch + hysteresis cooldown.
    let dismount = ladder.step(&LadderStepInput {
        dt_ms: 50,
        origin: Vec3::new(8.0, 0.0, 192.0),
        velocity: Vec3::new(0.0, 0.0, 40.0),
        on_ladder: true,
        target_pos: Vec3::new(24.0, 0.0, 200.0),
        next_walkable_pos: Some(Vec3::new(96.0, 0.0, 200.0)),
        ladder_normal: Some(normal),
        waypoint_is_ladder: true,
    });
    assert_eq!(dismount.phase, LadderPhase::DismountingTop);
    assert_eq!(dismount.desired_pitch, 0.0);
    assert_eq!(dismount.forward_move, 127);
    assert!(ladder.dismount_cooldown_ms() > 0);

    // 3. Stepping off top lip onto walkable polygon completes dismount and keeps hysteresis so
    //    the bot does not oscillate back onto the ladder.
    let mut done = false;
    for _ in 0..5 {
        let out = ladder.step(&LadderStepInput {
            dt_ms: 50,
            origin: Vec3::new(44.0, 0.0, 200.0),
            velocity: Vec3::new(150.0, 0.0, 0.0),
            on_ladder: false,
            target_pos: Vec3::new(24.0, 0.0, 200.0),
            next_walkable_pos: Some(Vec3::new(96.0, 0.0, 200.0)),
            ladder_normal: Some(normal),
            waypoint_is_ladder: true,
        });
        if out.dismount_complete {
            done = true;
            break;
        }
    }
    assert!(done, "top dismount must complete cleanly");
    assert!(
        ladder.dismount_cooldown_ms() > 0,
        "anti-oscillation cooldown must remain active after dismount"
    );

    // 4. Descending ladder uses steep positive pitch (+72 deg) for full-speed W:ET descent.
    let mut descender = LadderTraversalState::new();
    let desc = descender.step(&LadderStepInput {
        dt_ms: 50,
        origin: Vec3::new(4.0, 0.0, 180.0),
        velocity: Vec3::new(0.0, 0.0, -80.0),
        on_ladder: true,
        target_pos: Vec3::new(24.0, 0.0, 0.0),
        next_walkable_pos: Some(Vec3::new(-64.0, 0.0, 0.0)),
        ladder_normal: Some(Vec3::NEG_X),
        waypoint_is_ladder: true,
    });
    assert_eq!(desc.phase, LadderPhase::Descending);
    assert_eq!(desc.desired_pitch, LADDER_DESCEND_PITCH_DEG);
    assert_eq!(desc.forward_move, 127);
}

#[test]
fn underwater_breathing_hysteresis_waterproof_guard_and_ledge_exit() {
    let mut water = WaterTraversalState::new();

    // Submerged with plenty of breath diving to a deeper waypoint -> Swimming down.
    let dive = water.step(&WaterStepInput {
        origin: Vec3::new(0.0, 0.0, -40.0),
        water_level: 3,
        air_left_ms: 11_000,
        weapon: WP_MP40 as u8,
        target_pos: Some(Vec3::new(200.0, 0.0, -120.0)),
        target_is_water: true,
        target_is_ladder: false,
    });
    assert_eq!(dive.mode, WaterNavMode::Swimming);
    assert_eq!(dive.up_move, -127);
    assert!(dive.suppress_non_waterproof_fire);

    // Low air triggers Surfacing hysteresis.
    let low_air = water.step(&WaterStepInput {
        origin: Vec3::new(0.0, 0.0, -100.0),
        water_level: 3,
        air_left_ms: 4_500,
        weapon: WP_MP40 as u8,
        target_pos: Some(Vec3::new(200.0, 0.0, -140.0)),
        target_is_water: true,
        target_is_ladder: false,
    });
    assert_eq!(low_air.mode, WaterNavMode::Surfacing);
    assert_eq!(low_air.up_move, 127);
    assert!(low_air.desired_pitch < -30.0);

    // Mid-recovery air while still submerged keeps Surfacing (hysteresis avoids bobbing).
    let still_surfacing = water.step(&WaterStepInput {
        origin: Vec3::new(0.0, 0.0, -40.0),
        water_level: 3,
        air_left_ms: 7_500,
        weapon: WP_KNIFE as u8,
        target_pos: Some(Vec3::new(200.0, 0.0, -140.0)),
        target_is_water: true,
        target_is_ladder: false,
    });
    assert_eq!(still_surfacing.mode, WaterNavMode::Surfacing);
    assert!(!still_surfacing.suppress_non_waterproof_fire);

    // Waist-deep at surface aiming onto a higher dock/ramp triggers water-jump exit.
    let exit_ledge = water.step(&WaterStepInput {
        origin: Vec3::new(0.0, 0.0, 0.0),
        water_level: 2,
        air_left_ms: 12_000,
        weapon: WP_MP40 as u8,
        target_pos: Some(Vec3::new(48.0, 0.0, 24.0)),
        target_is_water: false,
        target_is_ladder: false,
    });
    assert_eq!(exit_ledge.mode, WaterNavMode::ExitingToRampOrLedge);
    assert!(exit_ledge.water_jump_exit);
    assert_eq!(exit_ledge.up_move, 127);
}

#[test]
fn offmesh_jump_sprint_jump_crouch_jump_drop_prone_jumppad_and_teleport() {
    // Classification accuracy across all ENAV1/.way off-mesh archetypes.
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(80.0, 0.0, 32.0), NAV_AREA_WALKABLE),
        OffMeshMoveKind::Jump
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(200.0, 0.0, 0.0), NAV_AREA_WALKABLE),
        OffMeshMoveKind::SprintJump
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(48.0, 0.0, 56.0), NAV_AREA_WALKABLE),
        OffMeshMoveKind::CrouchJump
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(64.0, 0.0, -96.0), NAV_AREA_DROP),
        OffMeshMoveKind::LedgeDrop
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(96.0, 0.0, 0.0), NAV_AREA_PRONE),
        OffMeshMoveKind::ProneTunnel
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(200.0, 0.0, 240.0), NAV_AREA_JUMP_PAD),
        OffMeshMoveKind::JumpPad
    );
    assert_eq!(
        classify_offmesh_link(Vec3::ZERO, Vec3::new(900.0, 0.0, 0.0), NAV_AREA_TELEPORT),
        OffMeshMoveKind::Teleport
    );

    // Crouch-jump sequence: tick 0 jumps (`up_move = 127`), tick 1 mid-air tucks
    // (`up_move = -127`).
    let mut om = OffMeshTraversalState::new();
    let cj_takeoff = om.step(&OffMeshStepInput {
        dt_ms: 50,
        origin: Vec3::ZERO,
        velocity: Vec3::ZERO,
        is_prone: false,
        sprint_time_ms: 15_000,
        link_id: 1,
        start: Vec3::ZERO,
        end: Vec3::new(48.0, 0.0, 56.0),
        area_flags: NAV_AREA_WALKABLE,
        current_yaw: 0.0,
    });
    assert_eq!(cj_takeoff.kind, Some(OffMeshMoveKind::CrouchJump));
    assert_eq!(cj_takeoff.up_move, 127);

    let cj_air = om.step(&OffMeshStepInput {
        dt_ms: 100,
        origin: Vec3::new(16.0, 0.0, 32.0),
        velocity: Vec3::new(180.0, 0.0, 140.0),
        is_prone: false,
        sprint_time_ms: 15_000,
        link_id: 1,
        start: Vec3::ZERO,
        end: Vec3::new(48.0, 0.0, 56.0),
        area_flags: NAV_AREA_WALKABLE,
        current_yaw: 0.0,
    });
    assert_eq!(cj_air.up_move, -127, "crouch-jump must tuck mid-air");

    // Sprint-jump engages sprint + jump at takeoff edge.
    let sj = om.step(&OffMeshStepInput {
        dt_ms: 50,
        origin: Vec3::ZERO,
        velocity: Vec3::new(220.0, 0.0, 0.0),
        is_prone: false,
        sprint_time_ms: 12_000,
        link_id: 2,
        start: Vec3::ZERO,
        end: Vec3::new(210.0, 0.0, 0.0),
        area_flags: NAV_AREA_WALKABLE,
        current_yaw: 0.0,
    });
    assert_eq!(sj.kind, Some(OffMeshMoveKind::SprintJump));
    assert!(sj.sprint);
    assert_eq!(sj.up_move, 127);

    // Ledge-drop walks smoothly off without jumping.
    let drop = om.step(&OffMeshStepInput {
        dt_ms: 50,
        origin: Vec3::ZERO,
        velocity: Vec3::ZERO,
        is_prone: false,
        sprint_time_ms: 12_000,
        link_id: 3,
        start: Vec3::ZERO,
        end: Vec3::new(64.0, 0.0, -96.0),
        area_flags: NAV_AREA_DROP,
        current_yaw: 0.0,
    });
    assert_eq!(drop.kind, Some(OffMeshMoveKind::LedgeDrop));
    assert_eq!(drop.up_move, 0);
    assert!(!drop.sprint);

    // Teleporter detects spatial discontinuity and completes immediately.
    let _tp_enter = om.step(&OffMeshStepInput {
        dt_ms: 50,
        origin: Vec3::new(10.0, 0.0, 0.0),
        velocity: Vec3::ZERO,
        is_prone: false,
        sprint_time_ms: 12_000,
        link_id: 4,
        start: Vec3::new(16.0, 0.0, 0.0),
        end: Vec3::new(1_200.0, 0.0, 0.0),
        area_flags: NAV_AREA_TELEPORT,
        current_yaw: 0.0,
    });
    let tp_exit = om.step(&OffMeshStepInput {
        dt_ms: 50,
        origin: Vec3::new(1_205.0, 0.0, 0.0),
        velocity: Vec3::ZERO,
        is_prone: false,
        sprint_time_ms: 12_000,
        link_id: 4,
        start: Vec3::new(16.0, 0.0, 0.0),
        end: Vec3::new(1_200.0, 0.0, 0.0),
        area_flags: NAV_AREA_TELEPORT,
        current_yaw: 0.0,
    });
    assert!(tp_exit.teleport_completed);

    // End-to-end locomotion check for `NAV_AREA_PRONE`: rising-edge toggle without oscillation.
    let mut loco = BotLocomotionState::new();
    loco.set_path(NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(180.0, 0.0, 0.0),
            area_flags: NAV_AREA_PRONE,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 180.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    });
    let r_p1 = loco.step(
        &BotLocomotionObservation {
            dt_ms: 50,
            is_prone: false,
            ..Default::default()
        },
        BotDifficulty::Hard,
        &[],
        false,
    );
    assert_ne!(r_p1.cmd.wbuttons & buttons::WBUTTON_PRONE, 0);
    assert_eq!(r_p1.cmd.buttons & buttons::BUTTON_SPRINT, 0);

    // Next tick immediately after toggle must NOT spam WBUTTON_PRONE while prone transition runs.
    let r_p2 = loco.step(
        &BotLocomotionObservation {
            dt_ms: 50,
            is_prone: false,
            ..Default::default()
        },
        BotDifficulty::Hard,
        &[],
        false,
    );
    assert_eq!(r_p2.cmd.wbuttons & buttons::WBUTTON_PRONE, 0);
    let yaw = short2angle(r_p2.cmd.angles[1] as i16);
    assert!(yaw.abs() < 1.0, "expected forward yaw ~0 deg, got {yaw}");
}
