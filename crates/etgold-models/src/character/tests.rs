use super::angles::{angle_mod, swing_angles};
use super::*;
use crate::anim::AnimGroup;
use crate::animscript::ANIM_TOGGLEBIT;

#[test]
fn gib_models_parse_like_cg_parse_gib_models() {
    // ET:Legacy `models/players/temperate/axis/soldier/body.gibs` (tab separated).
    let text = "models/gibs/foot.md3\tmodels/gibs/foot.md3\tmodels/gibs/leg.md3\n\
                \"models/gibs/skull.md3\"\r\n";
    assert_eq!(
        parse_gib_models(text),
        [
            "models/gibs/foot.md3",
            "models/gibs/foot.md3",
            "models/gibs/leg.md3",
            "models/gibs/skull.md3"
        ]
    );
    assert!(parse_gib_models("").is_empty());
    let many = "a.md3 ".repeat(40);
    assert_eq!(parse_gib_models(&many).len(), MAX_GIB_MODELS);
    assert_eq!(
        gibs_path("models/players/temperate/axis/soldier/body.mdm"),
        "models/players/temperate/axis/soldier/body.gibs"
    );
}

fn anims() -> CharacterAnimations {
    let group = AnimGroup::parse(
        r#"animgroup
{
    animfile "a.mdx"
    {
        idle    0   10  10  20  0   0   0   0
        once    20  5   0   10  0   0   0   0
        walk    40  8   8   20  100 0   0   5
    }
    animfile "b.mdx"
    {
        rev     0   4   4   20  0   0   1   0
    }
}"#,
        None,
    )
    .unwrap();
    CharacterAnimations::from_group(&group)
}

#[test]
fn character_files_follow_class_order() {
    assert_eq!(
        character_file(true, 4).as_deref(),
        Some("characters/temperate/axis/cvops.char")
    );
    assert_eq!(
        character_file(false, 0).as_deref(),
        Some("characters/temperate/allied/soldier.char")
    );
    assert!(character_file(false, 5).is_none());
    assert_eq!(strip_extension("models/a.b/body.mdm"), "models/a.b/body");
    assert_eq!(strip_extension("models/a.b/body"), "models/a.b/body");
}

#[test]
fn char_file_parses_and_derives_skin_paths() {
    let text = "characterDef\n{\n\tskin\t\t\t\t\t\"soldier\"\n\n\tmesh\t\t\t\t\t\"models/players/temperate/allied/soldier/body.mdm\"\n\tanimationgroup\t\t\t\"animations/human_base.anim\"\n\tanimationscript\t\t\t\"animations/scripts/human_base.script\"\n\tundressedCorpseModel\t\"models/players/temperate/common/naked.mdm\" // corpse\n\thudhead\t\t\t\t\t\"models/players/hud/head.md3\"\n\thudheadskin\t\t\t\t\"models/players/hud/allied_soldier.skin\"\n}\n";
    let def = CharacterDef::parse(text).unwrap();
    assert_eq!(def.skin.as_deref(), Some("soldier"));
    assert_eq!(
        def.animation_script.as_deref(),
        Some("animations/scripts/human_base.script")
    );
    assert_eq!(
        def.undressed_corpse_model.as_deref(),
        Some("models/players/temperate/common/naked.mdm")
    );
    let mesh = def.mesh.as_deref().unwrap();
    assert_eq!(
        format!(
            "{}_{}.skin",
            strip_extension(mesh),
            def.skin.as_deref().unwrap()
        ),
        "models/players/temperate/allied/soldier/body_soldier.skin"
    );
    assert_eq!(AccessoryKind::Back.tag(), "tag_back");
    assert!(AccessoryKind::Hat.on_head() && !AccessoryKind::Belt.on_head());
}

#[test]
fn lerp_frame_advances_and_interpolates() {
    let a = anims();
    let mut lf = LerpFrame::default();
    // first animation starts immediately on its first frame
    lf.run(&a, 0, 1000, LerpPart::Legs, None, None);
    assert_eq!(lf.animation, Some(0));
    assert_eq!(lf.frame, 0);
    assert_eq!(lf.frame_model, 0);
    lf.run(&a, 0, 1001, LerpPart::Legs, None, None);
    assert_eq!(lf.frame, 1);
    assert_eq!(lf.old_frame, 0);
    // 20 fps -> 50 ms per frame; half-way between frames gives backlerp 0.5
    let t0 = lf.old_frame_time;
    let t1 = lf.frame_time;
    assert_eq!(t1 - t0, 50);
    lf.run(&a, 0, t0 + 25, LerpPart::Legs, None, None);
    assert!((lf.backlerp - 0.5).abs() < 1e-5, "backlerp {}", lf.backlerp);
    // run far ahead: looping animation stays within [0, 10)
    for t in (t1..t1 + 3000).step_by(16) {
        lf.run(&a, 0, t, LerpPart::Legs, None, None);
        assert!((0..10).contains(&lf.frame), "frame {}", lf.frame);
        assert!((0.0..=1.0).contains(&lf.backlerp));
    }
}

#[test]
fn non_looping_animation_clamps_to_last_frame_and_switches_mdx() {
    let a = anims();
    let mut lf = LerpFrame::default();
    lf.clear(&a, 1, LerpPart::Torso, 0);
    for t in (0..5000).step_by(20) {
        lf.run(&a, 1, t, LerpPart::Torso, None, None);
    }
    assert_eq!(lf.frame, 24);
    // switching (with toggle bit) to the reversed clip in b.mdx
    for t in (5000..6000).step_by(20) {
        lf.run(&a, 3 | ANIM_TOGGLEBIT, t, LerpPart::Torso, None, None);
    }
    assert_eq!(lf.frame_model, 1);
    assert!((0..4).contains(&lf.frame));
    assert_eq!(lf.animation, Some(3));
}

#[test]
fn locomotion_speed_scales_playback() {
    let a = anims();
    let mut slow = LerpFrame::default();
    let mut fast = LerpFrame::default();
    let mut slow_frames = 0;
    let mut fast_frames = 0;
    let (mut ls, mut lf) = (-1, -1);
    for t in (0..2000).step_by(10) {
        slow.run(&a, 2, t, LerpPart::Legs, Some(30.0), None);
        fast.run(&a, 2, t, LerpPart::Legs, Some(100.0), None);
        if slow.frame != ls {
            slow_frames += 1;
            ls = slow.frame;
        }
        if fast.frame != lf {
            fast_frames += 1;
            lf = fast.frame;
        }
    }
    assert!(fast_frames > slow_frames, "{fast_frames} vs {slow_frames}");
}

#[test]
fn swing_angles_converge_and_clamp() {
    let mut angle = 0.0;
    let mut swinging = Swing::None;
    // within tolerance: no swing
    swing_angles(10.0, 20.0, 90.0, 0.3, 16.0, &mut angle, &mut swinging);
    assert_eq!(swinging, Swing::None);
    assert_eq!(angle, 0.0);
    // beyond tolerance: swings left (positive) and eventually reaches the destination
    for _ in 0..200 {
        swing_angles(60.0, 20.0, 90.0, 0.3, 16.0, &mut angle, &mut swinging);
    }
    assert!((angle_subtract(angle, 60.0)).abs() < 0.01);
    assert_eq!(swinging, Swing::None);
    // clamp tolerance: never more than clamp-1 away
    let mut angle = 0.0;
    let mut swinging = Swing::None;
    swing_angles(170.0, 0.0, 30.0, 0.1, 1.0, &mut angle, &mut swinging);
    assert!(angle_subtract(170.0, angle).abs() <= 29.01);
    assert!((angle_mod(-90.0) - 270.0).abs() < 0.01);
}

#[test]
fn player_angles_follow_view_when_moving() {
    let mut pa = PlayerAngles::default();
    let input = PlayerAngleInput {
        view_angles: Vec3::new(0.0, 90.0, 0.0),
        swing_speed: 0.3,
        frametime_ms: 16.0,
        ..Default::default()
    };
    let mut out = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
    for _ in 0..300 {
        out = pa.update(&input);
    }
    assert!(angle_subtract(out.0.y, 90.0).abs() < 0.5);
    assert!(angle_subtract(out.1.y, 90.0).abs() < 0.5);
    let dead = PlayerAngleInput {
        view_angles: Vec3::new(0.0, 200.0, 0.0),
        locked: true,
        ..input
    };
    let (legs, torso, _) = pa.update(&dead);
    assert!((legs.y - torso.y).abs() < 1e-3);
}

#[test]
fn lerp_frame_sub_ms_interpolates_continuously_and_syncs_idle_legs_to_torso() {
    let a = anims();
    let mut torso = LerpFrame::default();
    let mut legs = LerpFrame::default();
    // Start both on the same non-locomotion clip (`idle`, move_speed == 0).
    torso.run_sub_ms(&a, 0, 1000, 0.0, LerpPart::Torso, None, Some(&legs));
    legs.run_sub_ms(&a, 0, 1000, 0.0, LerpPart::Legs, None, Some(&torso));
    // Advance past the initial frame boundary in 4.167 ms (240 Hz) steps: torso and legs
    // must stay locked on identical frames and sub-ms `backlerp` with zero 1-frame stall.
    let mut prev_t = 1000.0_f64;
    for step in 1..=60 {
        let now = 1000.0 + f64::from(step) * (1000.0 / 240.0);
        let ms = now.floor() as i32;
        let sub = (now - now.floor()) as f32;
        torso.run_sub_ms(&a, 0, ms, sub, LerpPart::Torso, None, Some(&legs));
        legs.run_sub_ms(&a, 0, ms, sub, LerpPart::Legs, None, Some(&torso));
        assert_eq!(legs.frame, torso.frame, "step {step} t={now}");
        assert_eq!(legs.frame_time, torso.frame_time, "step {step} t={now}");
        assert!(
            (legs.backlerp - torso.backlerp).abs() < 1e-5,
            "step {step}: legs={} torso={}",
            legs.backlerp,
            torso.backlerp
        );
        assert!(now > prev_t);
        prev_t = now;
    }
    // Within the same integer millisecond, increasing `sub_ms` strictly decreases `backlerp`.
    let t_mid = torso.old_frame_time + 20;
    torso.run_sub_ms(&a, 0, t_mid, 0.1, LerpPart::Torso, None, None);
    let b1 = torso.backlerp;
    torso.run_sub_ms(&a, 0, t_mid, 0.9, LerpPart::Torso, None, None);
    let b2 = torso.backlerp;
    assert!(b2 < b1, "expected b2 ({b2}) < b1 ({b1})");
}

#[test]
fn idle_player_angles_complete_turn_without_strobing() {
    let mut pa = PlayerAngles::default();
    // Turn view past the 20° idle threshold and hold it at 25°: legs must stay swinging
    // continuously until they reach 25° instead of halting at 20° and strobing.
    let input = PlayerAngleInput {
        view_angles: Vec3::new(0.0, 25.0, 0.0),
        idle: true,
        swing_speed: 0.2,
        frametime_ms: 10.0,
        ..Default::default()
    };
    let mut saw_swing = false;
    let mut stopped_at = None;
    for step in 0..400 {
        let (legs, _, _) = pa.update(&input);
        if pa.legs_yawing != Swing::None {
            assert!(
                stopped_at.is_none(),
                "legs_yawing strobed back on after stopping at step {stopped_at:?}"
            );
            saw_swing = true;
        } else if saw_swing && stopped_at.is_none() {
            stopped_at = Some((step, legs.y));
        }
    }
    let (_, final_yaw) = stopped_at.expect("idle legs should finish swinging to destination");
    assert!(
        angle_subtract(final_yaw, 25.0).abs() < 0.05,
        "idle legs stopped early at {final_yaw}° instead of completing turn to 25°"
    );
}
