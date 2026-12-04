use super::*;

/// Pelvis, spine, neck, head, two three-segment arms and two three-segment legs, standing.
fn test_skeleton() -> (Vec<MdxBoneInfo>, Vec<Mat4>) {
    let spec: [(&str, i32, Vec3); 16] = [
        ("pelvis", -1, Vec3::new(0.0, 0.0, 0.0)),
        ("spine", 0, Vec3::new(0.0, 0.0, 10.0)),
        ("neck", 1, Vec3::new(0.0, 0.0, 22.0)),
        ("head", 2, Vec3::new(0.0, 0.0, 28.0)),
        ("l_upperarm", 2, Vec3::new(0.0, 8.0, 20.0)),
        ("l_forearm", 4, Vec3::new(0.0, 8.0, 8.0)),
        ("l_hand", 5, Vec3::new(0.0, 8.0, -2.0)),
        ("r_upperarm", 2, Vec3::new(0.0, -8.0, 20.0)),
        ("r_forearm", 7, Vec3::new(0.0, -8.0, 8.0)),
        ("r_hand", 8, Vec3::new(0.0, -8.0, -2.0)),
        ("l_thigh", 1, Vec3::new(0.0, 5.0, -2.0)),
        ("l_calf", 10, Vec3::new(0.0, 5.0, -18.0)),
        ("l_foot", 11, Vec3::new(0.0, 5.0, -34.0)),
        ("r_thigh", 1, Vec3::new(0.0, -5.0, -2.0)),
        ("r_calf", 13, Vec3::new(0.0, -5.0, -18.0)),
        ("r_foot", 14, Vec3::new(0.0, -5.0, -34.0)),
    ];
    let bones = spec
        .iter()
        .map(|(name, parent, _)| MdxBoneInfo {
            name: (*name).to_owned(),
            parent: *parent,
            torso_weight: 0.0,
            parent_dist: 0.0,
            flags: 0,
        })
        .collect();
    let pose = spec
        .iter()
        .map(|(_, _, pos)| Mat4::from_translation(*pos))
        .collect();
    (bones, pose)
}

fn ctx<'a>(bones: &'a [MdxBoneInfo], origin: Vec3) -> RagdollPose<'a> {
    RagdollPose {
        bones,
        origin,
        axis: Mat3::IDENTITY,
        frametime_ms: 16.0,
        seed: 7,
        clip: None,
        quality: RagdollQuality::Full,
    }
}

fn frame(dead: bool, on_ground: bool, velocity: Vec3, origin: Vec3, now_ms: i32) -> RagdollFrame {
    RagdollFrame {
        enabled: true,
        dead,
        on_ground: Some(on_ground),
        velocity,
        origin,
        now_ms,
        frametime_ms: 16.0,
        quality: RagdollQuality::Full,
    }
}

#[test]
fn classifies_trunk_and_limbs() {
    let (bones, pose) = test_skeleton();
    let rd = Ragdoll::launch(&ctx(&bones, Vec3::ZERO), &pose, Vec3::X * 400.0, 0).unwrap();
    // Every test bone is far enough from its parent to be its own particle.
    let by_bone = |b: usize| &rd.particles[rd.links[b].anchor];
    // Pelvis, spine and neck branch into several limb ends.
    for b in [0, 1, 2] {
        assert!(by_bone(b).trunk_bone, "bone {b}");
    }
    // Shoulders and hips are rigid with the trunk; the head and hands are free.
    for b in [4, 7, 10, 13] {
        assert!(
            by_bone(b).trunk_member && !by_bone(b).trunk_bone,
            "bone {b}"
        );
    }
    for b in [3, 5, 6, 11, 12] {
        assert!(!by_bone(b).trunk_member, "bone {b}");
    }
    assert!(by_bone(0).pinned);
}

#[test]
fn launch_frame_keeps_the_animated_pose_and_root_follows_the_origin() {
    let (bones, pose) = test_skeleton();
    let mut slot = RagdollSlot::default();
    let origin = Vec3::new(100.0, 0.0, 50.0);
    let velocity = Vec3::new(450.0, 0.0, 300.0);
    slot.begin_frame(&frame(true, false, velocity, origin, 1000));
    let mut m = pose.clone();
    assert!(slot.apply(&ctx(&bones, origin), &mut m));
    for (a, b) in m.iter().zip(&pose) {
        assert!(a.abs_diff_eq(*b, 1e-4));
    }

    let mut origin = origin;
    for k in 1..=30 {
        origin += velocity * 0.016;
        let plan = slot.begin_frame(&frame(true, false, velocity, origin, 1000 + k * 16));
        assert!(!plan.hand_back);
        let mut m = pose.clone();
        assert!(slot.apply(&ctx(&bones, origin), &mut m));
        // The pinned root stays at its animated model-space position.
        assert!(m[0].w_axis.truncate().abs_diff_eq(Vec3::ZERO, 1e-3));
        // Limb links keep their length.
        let upper = m[5].w_axis.truncate() - m[6].w_axis.truncate();
        assert!((upper.length() - 10.0).abs() < 0.5, "{}", upper.length());
        assert!(m.iter().all(|x| x.is_finite()));
    }
}

#[test]
fn landing_settles_then_hands_back_and_blends_out() {
    let (bones, pose) = test_skeleton();
    let mut slot = RagdollSlot::default();
    let origin = Vec3::ZERO;
    let velocity = Vec3::new(400.0, 0.0, 200.0);
    slot.begin_frame(&frame(true, false, velocity, origin, 0));
    assert!(slot.apply(&ctx(&bones, origin), &mut pose.clone()));

    let mut hand_backs = 0;
    let mut now = 0;
    let mut ended = false;
    for _ in 0..200 {
        now += 16;
        let plan = slot.begin_frame(&frame(true, true, Vec3::ZERO, origin, now));
        hand_backs += usize::from(plan.hand_back);
        if !slot.apply(&ctx(&bones, origin), &mut pose.clone()) {
            ended = true;
            break;
        }
    }
    assert_eq!(hand_backs, 1);
    assert!(ended);
    assert!(!slot.owns_pose());
    // Still on the ground: no relaunch.
    slot.begin_frame(&frame(true, true, velocity, origin, now + 16));
    assert!(!slot.owns_pose());
}

#[test]
fn revive_cancels_and_slow_or_grounded_bodies_do_not_launch() {
    let (bones, pose) = test_skeleton();
    let mut slot = RagdollSlot::default();
    slot.begin_frame(&frame(true, true, Vec3::X * 600.0, Vec3::ZERO, 0));
    assert!(!slot.owns_pose());
    slot.begin_frame(&frame(true, false, Vec3::X * 100.0, Vec3::ZERO, 16));
    assert!(!slot.owns_pose());
    slot.begin_frame(&frame(false, false, Vec3::X * 600.0, Vec3::ZERO, 32));
    assert!(!slot.owns_pose());

    slot.begin_frame(&frame(true, false, Vec3::X * 600.0, Vec3::ZERO, 48));
    assert!(slot.apply(&ctx(&bones, Vec3::ZERO), &mut pose.clone()));
    slot.begin_frame(&frame(false, false, Vec3::X * 600.0, Vec3::ZERO, 64));
    assert!(!slot.owns_pose());
}

#[test]
fn extract_rotation_recovers_a_rigid_rotation() {
    let rot = Quat::from_euler(glam::EulerRot::XYZ, 0.3, -0.5, 0.6);
    let rest = [
        Vec3::X * 3.0,
        Vec3::Y * 5.0,
        Vec3::new(1.0, 2.0, -4.0),
        Vec3::ZERO,
    ];
    let c0 = rest.iter().sum::<Vec3>() / 4.0;
    let mut a = Mat3::ZERO;
    for q in rest {
        let q = q - c0;
        let d = rot * q;
        a += Mat3::from_cols(d * q.x, d * q.y, d * q.z);
    }
    let got = extract_rotation(&a, Quat::IDENTITY);
    assert!(got.angle_between(rot) < 1e-2);
}

#[test]
fn tier_caps_distance_and_budget_select_nearest_visible() {
    assert!(
        max_active_ragdolls_for_tier(HardwareTier::High)
            > max_active_ragdolls_for_tier(HardwareTier::Mid)
    );
    assert!(
        max_active_ragdolls_for_tier(HardwareTier::Mid)
            > max_active_ragdolls_for_tier(HardwareTier::Low)
    );
    assert_eq!(max_active_ragdolls_for_tier(HardwareTier::Software), 0);
    assert!(
        ragdoll_max_distance_for_tier(HardwareTier::High)
            > ragdoll_max_distance_for_tier(HardwareTier::Low)
    );
    assert_eq!(
        ragdoll_quality_for_distance(RAGDOLL_FULL_DETAIL_DIST),
        RagdollQuality::Full
    );
    assert_eq!(
        ragdoll_quality_for_distance(RAGDOLL_FULL_DETAIL_DIST + 1.0),
        RagdollQuality::Coarse
    );
    assert_eq!(
        ragdoll_quality_for_distance(f32::NAN),
        RagdollQuality::Coarse
    );

    let mut candidates = vec![
        (1u32, 900.0 * 900.0),
        (2u32, 300.0 * 300.0),
        (3u32, 2500.0 * 2500.0),
        (4u32, 500.0 * 500.0),
        (5u32, 100.0 * 100.0),
    ];
    let mut selected = Vec::new();
    crate::render::characters::select_nearest_entities(&mut candidates, 2048.0, 3, &mut selected);
    assert_eq!(selected, vec![5, 2, 4]);
}

#[test]
fn coarse_and_settling_ragdolls_throttle_reskins_and_reuse_pin_targets() {
    let (bones, pose) = test_skeleton();
    let mut slot = RagdollSlot::default();
    let origin = Vec3::ZERO;
    let velocity = Vec3::new(400.0, 0.0, 200.0);
    assert!(slot.eligible_for_budget(true, Some(false), velocity));
    assert!(!slot.eligible_for_budget(false, Some(false), velocity));

    let mut f = frame(true, false, velocity, origin, 0);
    f.quality = RagdollQuality::Coarse;
    f.frametime_ms = 8.0;
    slot.begin_frame(&f);
    assert!(slot.needs_reskin());
    assert!(slot.apply(&ctx(&bones, origin), &mut pose.clone()));

    // First post-launch frame poses once, then 8 ms frames wait until the ~30 Hz interval.
    f.now_ms = 8;
    slot.begin_frame(&f);
    assert!(slot.needs_reskin());
    let mut coarse_ctx = ctx(&bones, origin);
    coarse_ctx.quality = RagdollQuality::Coarse;
    coarse_ctx.frametime_ms = 8.0;
    assert!(slot.apply(&coarse_ctx, &mut pose.clone()));

    f.now_ms = 16;
    slot.begin_frame(&f);
    assert!(!slot.needs_reskin());
    f.now_ms = 24;
    slot.begin_frame(&f);
    assert!(!slot.needs_reskin());
    f.now_ms = 32;
    slot.begin_frame(&f);
    assert!(!slot.needs_reskin());
    f.now_ms = 40;
    slot.begin_frame(&f);
    assert!(slot.needs_reskin());
    assert!(slot.apply(&coarse_ctx, &mut pose.clone()));
    assert_eq!(slot.active.as_deref().unwrap().pin_targets.len(), 1);
}
