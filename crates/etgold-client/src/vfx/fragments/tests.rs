use super::*;
use etgold_net::EntityState;

fn test_entity(
    number: i32,
    origin: glam::Vec3,
    state: etgold_net::EntityState,
) -> InterpolatedEntity {
    InterpolatedEntity {
        number,
        e_type: 1,
        e_flags: 0,
        origin,
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: number,
        team_num: 0,
        teleported: false,
        state,
    }
}

#[test]
fn character_gibs_follow_cg_gib_player() {
    let models: Vec<String> = ["foot", "foot", "leg", "leg", "abdomen", "intestine"]
        .iter()
        .map(|m| format!("models/gibs/{m}.md3"))
        .collect();
    let origin = glam::Vec3::new(100.0, 0.0, 40.0);
    let gibs = launch_character_gibs(&models, origin, glam::Vec3::Z, || 0.5);
    // One gib per tag that has a model (6 models < 9 tags).
    assert_eq!(gibs.len(), 6);
    assert_eq!(gibs[0].0, "models/gibs/foot.md3");
    assert_eq!(gibs[0].1, origin + glam::Vec3::new(0.0, -6.0, -20.0));
    for (_, pos, vel) in &gibs {
        // Upward launch `GIB_JUMP + GIB_VELOCITY` plus a small spread away from the body.
        let spread = (*pos - origin).normalize() * (0.225 * GIB_VELOCITY);
        assert!((vel.z - (GIB_JUMP + GIB_VELOCITY + spread.z)).abs() < 1e-3);
        assert!(vel.truncate().length() < 0.3 * GIB_VELOCITY);
    }
    // No launch direction: the outward / upward fallback spray.
    let gibs = launch_character_gibs(&models, origin, glam::Vec3::ZERO, || 0.5);
    assert!(gibs.iter().all(|(_, _, v)| v.z > GIB_JUMP - 40.0));
    // Stock 2.60b has no `.gibs`: nothing launches (the burst keeps its fallback chunks).
    assert!(launch_character_gibs(&[], origin, glam::Vec3::Z, || 0.5).is_empty());
}

#[test]
fn lost_hat_flies_like_cg_lose_hat() {
    let v = lose_hat_velocity(glam::Vec3::X, || 0.25);
    assert!((v.x - GIB_VELOCITY).abs() < 1e-4);
    assert_eq!(v.y, 0.0);
    assert!((v.z - (GIB_JUMP - 50.0)).abs() < 1e-4);
    assert_eq!(mouth_height(0), 36.0);
    assert!(mouth_height(EF_CROUCHING) < mouth_height(0));
    assert!(mouth_height(EF_DEAD) < mouth_height(EF_CROUCHING));
}

#[test]
fn entity_event_changes_fire_once() {
    let ent = |number: i32, event: i32, parm: i32| {
        test_entity(
            number,
            glam::Vec3::ZERO,
            EntityState {
                event,
                event_parm: parm,
                ..EntityState::default()
            },
        )
    };
    let collect = |prev: &mut [Option<i32>; MAX_CLIENTS], frame: &[InterpolatedEntity]| {
        let mut fired = Vec::new();
        for_each_client_event(prev, frame, EntityEvent::LoseHat, |e| {
            fired.push((e.number, e.state.event_parm));
        });
        fired
    };
    let lose_hat = EntityEvent::LoseHat.as_raw();
    let mut prev = [None; MAX_CLIENTS];
    // Non-client entities (>= MAX_CLIENTS or < 0) are safely ignored.
    let frame = [
        ent(3, lose_hat, 7),
        ent(4, 0, 0),
        ent(64, lose_hat, 11),
        ent(-1, lose_hat, 12),
    ];
    assert_eq!(collect(&mut prev, &frame), [(3, 7)]);
    // The same event value on later frames is not re-fired.
    assert!(collect(&mut prev, &frame).is_empty());
    // A new occurrence toggles `EV_EVENT_BITS`.
    let frame = [ent(3, lose_hat | 0x100, 9)];
    assert_eq!(collect(&mut prev, &frame), [(3, 9)]);
    // Client 4 disappeared from the previous frame, so its slot was cleared by the bitmask.
    assert_eq!(prev[4], None);
    // Other events do not launch hats.
    let frame = [ent(3, EntityEvent::FireWeapon.as_raw(), 0)];
    assert!(collect(&mut prev, &frame).is_empty());
    // Client 3 leaves and later returns with the original raw value: fires again.
    assert!(collect(&mut prev, &[]).is_empty());
    assert_eq!(prev[3], None);
    let frame = [ent(3, lose_hat, 5)];
    assert_eq!(collect(&mut prev, &frame), [(3, 5)]);
}

#[test]
fn gib_launch_matches_vanilla_260b_and_etlegacy_formulas() {
    let origin = glam::Vec3::new(0.0, 0.0, 32.0);
    let head = origin + glam::Vec3::new(0.0, 0.0, 28.0);

    // Vanilla 2.60b: always adds `GIB_JUMP` on Z plus `GIB_VELOCITY * gdir`.
    let v_vanilla = gib_launch_velocity(head, origin, glam::Vec3::X, false, false, || 0.5);
    assert!((v_vanilla.x - GIB_VELOCITY).abs() < 1e-3);
    assert!((v_vanilla.z - (GIB_JUMP + 0.5 * GIB_VELOCITY)).abs() < 1e-3);

    // ET:Legacy: scales along `launch_dir`; `heavy_direct_gib` multiplies by 1.75x.
    let v_norm = gib_launch_velocity(head, origin, glam::Vec3::X, true, false, || 0.5);
    let v_heavy = gib_launch_velocity(head, origin, glam::Vec3::X, true, true, || 0.5);
    assert!(v_heavy.x > v_norm.x * 1.7 && v_heavy.x < v_norm.x * 1.8);

    // Lifetime (`15..=25` s) and angular velocity bounds (`CG_LaunchGib`).
    assert!((gib_lifetime_secs_rand(|| 0.0) - 15.0).abs() < 1e-4);
    assert!((gib_lifetime_secs_rand(|| 1.0) - 25.0).abs() < 1e-4);
    let mut s = 1u32;
    for _ in 0..32 {
        let w = gib_angular_velocity_bevy(|| next_u32(&mut s));
        let (wx, wy, wz) = (w.x.to_degrees(), w.y.to_degrees(), w.z.to_degrees());
        assert!((-20.001..=30.001).contains(&wx), "wx={wx}");
        assert!((-200.001..=300.001).contains(&wy), "wy={wy}");
        assert!((-30.001..=20.001).contains(&wz), "wz={wz}");
    }

    // Blood dot rays: ray 0 straight down `-64`, rays 1..6 diagonal `±(40..=80), ±40`.
    let dots = gib_blood_dot_endpoints(origin, || 0.5);
    assert_eq!(dots[0], origin + glam::Vec3::new(0.0, 0.0, -64.0));
    for p in &dots[1..] {
        let d = *p - origin;
        assert!((d.x.abs() - 60.0).abs() < 1e-3);
        assert!((d.y.abs() - 60.0).abs() < 1e-3);
        assert!((d.z.abs() - 40.0).abs() < 1e-3);
    }

    // Prone fallback poses lie near ground height rather than standing `z = +28`.
    let prone = fallback_gib_tag_poses(origin, 0.0, EF_DEAD);
    assert!(prone[8].unwrap().origin.z < origin.z);
}

#[test]
fn fragment_fade_shrinks_transform_only_during_final_second() {
    let mut app = App::new();
    app.add_systems(Update, tick_fragment_fade_system);

    let frag = app
        .world_mut()
        .spawn((
            Transform::from_scale(Vec3::splat(2.0)),
            EphemeralVfx { remaining_sec: 2.0 },
            FragmentFade::new(1.0),
        ))
        .id();

    // Above fade threshold: scale stays untouched.
    app.update();
    assert_eq!(
        app.world().get::<Transform>(frag).unwrap().scale,
        Vec3::splat(2.0)
    );

    // Halfway through final second: shrinks to half its original scale with zero material churn.
    app.world_mut()
        .get_mut::<EphemeralVfx>(frag)
        .unwrap()
        .remaining_sec = 0.5;
    app.update();
    let scale = app.world().get::<Transform>(frag).unwrap().scale;
    assert!((scale - Vec3::splat(1.0)).length() < 1e-4);
}
