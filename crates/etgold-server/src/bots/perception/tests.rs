use super::*;

struct WallLos {
    wall_x: Option<f32>,
}

impl LosChecker for WallLos {
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
        let Some(wx) = self.wall_x else {
            return true;
        };
        !((start.x < wx && end.x > wx) || (start.x > wx && end.x < wx))
    }
}

fn base_observer() -> PerceptionObserver {
    PerceptionObserver {
        server_time_ms: 1_000,
        entity_id: 0,
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        view_angles: Vec3::ZERO, // looking along +X
        posture: BotPosture::Standing,
        zoomed: false,
        difficulty: BotDifficulty::Hard,
        total_players: 16,
    }
}

fn enemy(id: i32, x: f32) -> VisibleCandidate {
    VisibleCandidate {
        entity_id: id,
        team: BotTeam::Allies,
        origin: Vec3::new(x, 0.0, 0.0),
        velocity: Vec3::ZERO,
        posture: BotPosture::Standing,
        is_vehicle: false,
        disguised_as_friendly: false,
        suspicious_action: false,
        carrying_objective: false,
        near_primary_objective: false,
        invulnerable: false,
        fired_since_spawn: false,
        health: 100,
    }
}

#[test]
fn los_smoke_fov_zoom_and_et_posture_heights_are_enforced() {
    assert_eq!(BotPosture::Standing.eye_height(), 48.0);
    assert_eq!(BotPosture::Crouched.eye_height(), 24.0);
    assert_eq!(BotPosture::Prone.eye_height(), 16.0);

    let mut perc = BotPerception::new();
    let obs = base_observer();

    // Wall at x = 200 blocks enemy at x = 400.
    let blocked = perc.update(
        &obs,
        &[enemy(1, 400.0)],
        &[],
        &[],
        &WallLos {
            wall_x: Some(200.0),
        },
        0.5,
    );
    assert!(blocked.is_none());

    // Smoke bomb centered between bot and enemy occludes sight.
    let smoke = [SmokeCloud {
        center: Vec3::new(200.0, 0.0, 48.0),
        radius: 120.0,
    }];
    let smoked = perc.update(
        &obs,
        &[enemy(1, 400.0)],
        &smoke,
        &[],
        &WallLos { wall_x: None },
        0.5,
    );
    assert!(smoked.is_none());

    // Clear LOS acquires enemy; zooming extends sight range past DEFAULT_VIEW_RANGE.
    let far_enemy = enemy(2, 3_600.0);
    assert!(
        perc.update(&obs, &[far_enemy], &[], &[], &WallLos { wall_x: None }, 0.5)
            .is_none()
    );
    let zoomed_obs = PerceptionObserver {
        zoomed: true,
        ..obs
    };
    let seen_zoomed = perc
        .update(
            &zoomed_obs,
            &[far_enemy],
            &[],
            &[],
            &WallLos { wall_x: None },
            0.5,
        )
        .expect("zoomed sniper should spot distant target");
    assert_eq!(seen_zoomed.entity_id, 2);
}

#[test]
fn disguised_covert_ops_and_spawn_shield_and_short_term_memory() {
    let mut perc = BotPerception::new();
    let obs = base_observer();
    let clear = WallLos { wall_x: None };

    // Far calm disguised Covert Ops beyond DISGUISE_MAX_DETECT_DIST is never omnisciently seen.
    let mut covert = enemy(7, 1_400.0);
    covert.disguised_as_friendly = true;
    assert!(
        perc.update(&obs, &[covert], &[], &[], &clear, 0.0)
            .is_none()
    );

    // Disguised Covert Ops near primary objective is automatically detected.
    covert.near_primary_objective = true;
    let spotted = perc
        .update(&obs, &[covert], &[], &[], &clear, 0.99)
        .expect("disguised enemy at objective must be detected");
    assert_eq!(spotted.entity_id, 7);
    assert!(perc.is_disguise_blown(7));

    // Enemy ducking behind cover stays in short-term memory, then decays past TARGET_MEMORY_MS.
    let later_obs = PerceptionObserver {
        server_time_ms: obs.server_time_ms + 2_000,
        ..obs
    };
    let remembered = perc
        .update(&later_obs, &[], &[], &[], &clear, 0.5)
        .expect("target should stay in short-term memory");
    assert!(!remembered.currently_visible);

    let expired_obs = PerceptionObserver {
        server_time_ms: obs.server_time_ms + TARGET_MEMORY_MS + 100,
        ..obs
    };
    assert!(
        perc.update(&expired_obs, &[], &[], &[], &clear, 0.5)
            .is_none()
    );

    // Spawn/revive shield (`PW_INVULNERABLE`) is flagged until first shot.
    let mut shielded = enemy(9, 300.0);
    shielded.invulnerable = true;
    let seen = perc
        .update(&obs, &[shielded], &[], &[], &clear, 0.5)
        .expect("shielded target tracked");
    assert!(seen.is_shielded);
    shielded.fired_since_spawn = true;
    let unshielded = perc
        .update(&obs, &[shielded], &[], &[], &clear, 0.5)
        .expect("fired target no longer shielded");
    assert!(!unshielded.is_shielded);
}

#[test]
fn hazard_avoidance_computes_sprint_escape_and_imminent_crouch() {
    let hazards = [
        WorldHazard {
            kind: HazardKind::LiveGrenade,
            origin: Vec3::new(64.0, 0.0, 0.0),
            radius: 256.0,
            fuse_remaining_ms: Some(400),
        },
        WorldHazard {
            kind: HazardKind::AirstrikeMarker,
            origin: Vec3::new(120.0, 40.0, 0.0),
            radius: 420.0,
            fuse_remaining_ms: Some(2_500),
        },
    ];
    let avoid = evaluate_hazard_avoidance(Vec3::ZERO, &hazards).expect("must evade grenade");
    assert!(avoid.should_sprint);
    assert!(avoid.should_crouch, "imminent grenade fuse triggers crouch");
    assert!(
        avoid.escape_dir.x < -0.5,
        "escape vector points away from +X grenade"
    );
    assert!(avoid.safe_point.distance(hazards[0].origin) > hazards[0].radius);

    // Far outside all hazard radii -> no evasion needed.
    assert!(evaluate_hazard_avoidance(Vec3::new(-2000.0, 0.0, 0.0), &hazards).is_none());
}

#[test]
fn difficulty_0_to_6_scales_fov_view_range_memory_span_and_disguise_detection() {
    let profiles: Vec<DifficultyPerceptionProfile> = BotDifficulty::ALL
        .iter()
        .map(|&d| DifficultyPerceptionProfile::for_difficulty(d))
        .collect();
    for pair in profiles.windows(2) {
        assert!(pair[1].fov_deg > pair[0].fov_deg);
        assert!(pair[1].view_range > pair[0].view_range);
        assert!(pair[1].target_memory_ms > pair[0].target_memory_ms);
        assert!(pair[1].disguise_detect_scale > pair[0].disguise_detect_scale);
        assert!(pair[1].hearing_scale > pair[0].hearing_scale);
    }

    let clear = WallLos { wall_x: None };
    // Target at ~55 degrees off forward (+X): outside Novice FOV (82 deg -> half 41 deg),
    // inside Insane FOV (135 deg -> half 67.5 deg).
    let flanker = VisibleCandidate {
        origin: Vec3::new(300.0, 430.0, 0.0),
        ..enemy(11, 0.0)
    };
    let novice_obs = PerceptionObserver {
        difficulty: BotDifficulty::Novice,
        ..base_observer()
    };
    let insane_obs = PerceptionObserver {
        difficulty: BotDifficulty::Insane,
        ..base_observer()
    };
    let mut novice_perc = BotPerception::new();
    let mut insane_perc = BotPerception::new();
    assert!(
        novice_perc
            .update(&novice_obs, &[flanker], &[], &[], &clear, 0.5)
            .is_none()
    );
    assert!(
        insane_perc
            .update(&insane_obs, &[flanker], &[], &[], &clear, 0.5)
            .is_some()
    );

    // Target memory expires earlier on Novice (2000ms) than on Insane (7500ms).
    let straight = enemy(12, 400.0);
    assert!(
        novice_perc
            .update(&novice_obs, &[straight], &[], &[], &clear, 0.5)
            .is_some()
    );
    assert!(
        insane_perc
            .update(&insane_obs, &[straight], &[], &[], &clear, 0.5)
            .is_some()
    );
    let at_3500ms = novice_obs.server_time_ms + 3_500;
    assert!(
        novice_perc
            .update(
                &PerceptionObserver {
                    server_time_ms: at_3500ms,
                    ..novice_obs
                },
                &[],
                &[],
                &[],
                &clear,
                0.5,
            )
            .is_none()
    );
    assert!(
        insane_perc
            .update(
                &PerceptionObserver {
                    server_time_ms: at_3500ms,
                    ..insane_obs
                },
                &[],
                &[],
                &[],
                &clear,
                0.5,
            )
            .is_some()
    );

    // Moveskill 0 disables sprint/crouch hazard evasion while moveskill 4 sprints & crouches.
    let grenade = [WorldHazard {
        kind: HazardKind::LiveGrenade,
        origin: Vec3::new(64.0, 0.0, 0.0),
        radius: 256.0,
        fuse_remaining_ms: Some(450),
    }];
    let ms0 = evaluate_hazard_avoidance_with_skill(Vec3::ZERO, &grenade, BotMoveSkill::None)
        .expect("still computes walk-out direction");
    let ms4 = evaluate_hazard_avoidance_with_skill(Vec3::ZERO, &grenade, BotMoveSkill::Evasive)
        .expect("evasive bot sprints and crouches");
    assert!(!ms0.should_sprint && !ms0.should_crouch);
    assert!(ms4.should_sprint && ms4.should_crouch);
    assert!(ms4.safe_point.length() > ms0.safe_point.length());
}

#[test]
fn sensory_events_ignore_self_and_teammates_and_scope_incoming_damage_to_victim() {
    let mut perc = BotPerception::new();
    let obs = base_observer(); // entity_id: 0, team: Axis
    let clear = WallLos { wall_x: None };

    // Own gunfire and friendly gunfire/hits must never become perceived targets.
    let self_and_friendly = [
        SensoryEvent {
            server_time_ms: 1_000,
            source_id: Some(0),
            source_team: Some(BotTeam::Axis),
            victim_id: None,
            origin: Vec3::new(-40.0, 0.0, 0.0),
            kind: SensoryEventKind::Gunfire,
        },
        SensoryEvent {
            server_time_ms: 1_000,
            source_id: Some(3),
            source_team: Some(BotTeam::Axis),
            victim_id: Some(9),
            origin: Vec3::new(-120.0, 50.0, 0.0),
            kind: SensoryEventKind::IncomingDamage,
        },
        // Far enemy hitting someone else (2,500u > 1,600u gunfire range) must not trigger
        // the 4,096u IncomingDamage alert on a bystander.
        SensoryEvent {
            server_time_ms: 1_000,
            source_id: Some(8),
            source_team: Some(BotTeam::Allies),
            victim_id: Some(3),
            origin: Vec3::new(2_500.0, 0.0, 0.0),
            kind: SensoryEventKind::IncomingDamage,
        },
    ];
    assert!(
        perc.update(&obs, &[], &[], &self_and_friendly, &clear, 0.5)
            .is_none()
    );

    // Enemy hitting THIS bot from 2,500u away triggers a high-threat IncomingDamage alert.
    let direct_hit = [SensoryEvent {
        server_time_ms: 1_000,
        source_id: Some(8),
        source_team: Some(BotTeam::Allies),
        victim_id: Some(0),
        origin: Vec3::new(2_500.0, 0.0, 0.0),
        kind: SensoryEventKind::IncomingDamage,
    }];
    let alert = perc
        .update(&obs, &[], &[], &direct_hit, &clear, 0.5)
        .expect("victim must detect direct incoming damage");
    assert_eq!(alert.entity_id, 8);
    assert!(alert.threat_score >= 1.2);
}
