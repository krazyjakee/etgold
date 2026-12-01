use super::parse::tokenize;
use super::*;
use crate::error::ModelError;
use crate::anim::AnimGroup;

const GROUP: &str = r#"animgroup
{
    animfile "animations/human/base/body.mdx"
    {
        default_animation   0   32  0   20  0   0   0   0
        stand_mg            40  10  10  20  0   0   0   0
        stand_pistol        50  10  10  20  0   0   0   0
        walk_mg             60  12  12  20  -1  0   0   5
        crouch_mg           80  10  10  20  0   0   0   0
        firing_mg           100 4   -1  25  0   100 0   20
        legs_turn           120 8   0   20  0   0   0   0
        relaxed_idle_1      130 4   4   20  0   0   0   0
    }
    animfile "animations/human/base/prone_rifle.mdx"
    {
        prone_mg            0   20  20  15  0   0   0   0
    }
}"#;

const SCRIPT: &str = r#"
// comment
DEFINES
set weapons guns = MP 40 AND Thompson AND Sten gun
set weapons pistols = Luger AND Colt
set movetype crouching = idlecr AND walkcr

ANIMATIONS
STATE COMBAT
{
    idle
    {
        weapons guns, firing
        {
            both firing_mg
        }
        weapons guns MINUS Sten gun, movetype crouching
        {
            legs crouch_mg torso default_animation
        }
        weapons pistols
        {
            both stand_pistol
        }
        weapons all, NOT crouching
        {
            both stand_mg
        }
        default
        {
            both relaxed_idle_1
        }
    }
    walk
    {
        default
        {
            legs walk_mg duration 300
        }
    }
    turnright
    {
        default
        {
            legs legs_turn
        }
    }
}
CANNED_ANIMATIONS
STATECHANGES
EVENTS
fireweapon
{
    weapons guns
    {
        torso firing_mg sound weaponFire
    }
}
"#;

fn setup() -> (CharacterAnimations, AnimScript) {
    let group = AnimGroup::parse(GROUP, None).expect("group");
    let mut anims = CharacterAnimations::from_group(&group);
    let script = AnimScript::parse(SCRIPT, &mut anims).expect("script");
    (anims, script)
}

fn conds(weapon: i32, movetype: usize) -> AnimConditions {
    let mut c = AnimConditions::default();
    c.set(cond::WEAPON, weapon);
    c.set(cond::MOVETYPE, movetype as i32);
    c
}

#[test]
fn tokenizer_tracks_newlines_comments_and_quotes() {
    let toks = tokenize("a b // c d\n  \"e f\" /* x\n y */ g\n");
    let texts: Vec<_> = toks.iter().map(|t| t.text).collect();
    assert_eq!(texts, ["a", "b", "e f", "g"]);
    assert!(toks[0].newline_before && !toks[1].newline_before && toks[2].newline_before);
    assert!(!toks[3].newline_before);
}

#[test]
fn animation_table_flattens_group_order_and_lerps() {
    let (anims, _) = setup();
    assert_eq!(anims.len(), 9);
    assert_eq!(anims.index_of("prone_mg"), Some(8));
    let prone = &anims.animations[8];
    assert_eq!(prone.mdx_index, 1);
    assert_eq!(prone.frame_lerp, 66);
    let firing = &anims.animations[5];
    assert_eq!(firing.loop_frames, -1);
    assert_eq!(firing.calc_loop_frames(), 4);
    assert_eq!(firing.initial_lerp, 40);
    assert_eq!(firing.priority, 20);
    assert!(firing.flags & ANIMFL_FIRINGANIM != 0);
    // duration = lerp(40) + 40*4 + 100.
    assert_eq!(firing.duration, 40 + 160 + 100);
    assert_eq!(
        anims.get(5 | ANIM_TOGGLEBIT).map(|a| a.name.as_str()),
        Some("firing_mg")
    );
}

#[test]
fn script_parses_defines_conditions_and_commands() {
    let (anims, script) = setup();
    assert!(script.warnings.is_empty(), "{:?}", script.warnings);
    let guns = &script.defines[cond::WEAPON][0];
    assert_eq!(guns.0, "guns");
    assert_eq!(guns.1, (1 << 3) | (1 << 8) | (1 << 10));
    assert_eq!(script.defines[cond::ENEMY_WEAPON].len(), 2);
    let idle = &script.anims[3][movetype::IDLE];
    assert_eq!(idle.len(), 5);
    // `weapons guns MINUS Sten gun, movetype crouching`
    assert_eq!(idle[1].conditions[0].value, (1 << 3) | (1 << 8));
    assert_eq!(
        idle[1].conditions[1].value,
        (1 << movetype::IDLECR) | (1 << movetype::WALKCR)
    );
    assert_eq!(
        idle[1].commands[0].parts[0].unwrap().body_part,
        BodyPart::Legs
    );
    assert_eq!(idle[1].commands[0].parts[1].unwrap().anim_index, 0);
    // NOT crouching
    assert!(idle[3].conditions[1].negative);
    assert_eq!(idle[3].conditions[0].value, !0);
    assert!(idle[4].conditions.is_empty());
    // explicit duration
    let walk = &script.anims[3][movetype::WALK][0].commands[0];
    assert_eq!(walk.parts[0].unwrap().duration, 300);
    // locomotion movetype bits learned from the script.
    assert!(anims.animations[3].movetype & (1 << movetype::WALK) != 0);
    // torso-only parts do not get movetype bits
    assert_eq!(anims.animations[0].movetype, 0);
    assert!(anims.animations[4].movetype & (1 << movetype::IDLE) != 0);
    // events
    let fire = &script.events[event::FIREWEAPON][0].commands[0];
    assert_eq!(fire.sound.as_deref(), Some("weaponFire"));
    assert_eq!(fire.parts[0].unwrap().body_part, BodyPart::Torso);
}

#[test]
fn condition_evaluation_picks_first_matching_item() {
    let (anims, script) = setup();
    let name = |c: &AnimConditions, mt| {
        let idx = script.script_animation(c, 0, mt, 0).unwrap().parts[0]
            .unwrap()
            .anim_index;
        anims.animations[idx].name.clone()
    };
    let mut c = conds(3, movetype::IDLE);
    assert_eq!(name(&c, movetype::IDLE), "stand_mg");
    c.set(cond::FIRING, 1);
    assert_eq!(name(&c, movetype::IDLE), "firing_mg");
    let c = conds(3, movetype::IDLECR);
    assert_eq!(name(&c, movetype::IDLE), "crouch_mg");
    // Sten is subtracted from the crouch item; falls to `all, NOT crouching`.
    let c = conds(10, movetype::IDLECR);
    assert_eq!(name(&c, movetype::IDLE), "stand_mg");
    let mut c = conds(10, movetype::IDLECR);
    c.set(cond::CROUCHING, 1);
    assert_eq!(name(&c, movetype::IDLE), "relaxed_idle_1");
    let c = conds(7, movetype::IDLE);
    assert_eq!(name(&c, movetype::IDLE), "stand_pistol");
    assert_eq!(script.get_animation(&c, 0, movetype::TURNRIGHT, 3), Some(6));
    assert!(script.script_animation(&c, 0, movetype::SWIM, 0).is_none());
}

#[test]
fn play_anim_flips_togglebit_and_respects_priority() {
    let (anims, script) = setup();
    let mut ps = PlayerAnimState::default();
    let mut c = conds(3, movetype::IDLE);
    assert_eq!(
        ps.script_animation(&script, &anims, &mut c, 0, movetype::WALK, 0, true),
        1
    );
    assert_eq!(ps.legs_anim, 3 | ANIM_TOGGLEBIT);
    assert!(c.has_bit(cond::MOVETYPE, movetype::WALK as u32));
    // continuing the same animation does not flip the bit again
    assert_eq!(
        ps.script_animation(&script, &anims, &mut c, 0, movetype::WALK, 0, true),
        0
    );
    assert_eq!(ps.legs_anim, 3 | ANIM_TOGGLEBIT);
    // fire event sets the torso with a timer
    let d = ps.script_event(&script, &anims, &c, event::FIREWEAPON, 0, false);
    assert_eq!(d, -1, "torso-only events report no legs animation");
    assert_eq!(ps.torso_anim & !ANIM_TOGGLEBIT, 5);
    assert_eq!(ps.torso_timer, 300 + 50);
    // a lower priority torso animation cannot interrupt while the timer runs
    ps.weapon_firing = true;
    let before = ps.torso_anim;
    assert_eq!(
        ps.play_anim(&anims, 1, BodyPart::Torso, 0, false, false),
        -1
    );
    assert_eq!(ps.torso_anim, before);
    // dead players only accept death movetypes
    ps.dead = true;
    assert_eq!(
        ps.script_animation(&script, &anims, &mut c, 0, movetype::IDLE, 0, false),
        -1
    );
}

#[test]
fn parse_errors_are_reported_with_lines() {
    let group = AnimGroup::parse(GROUP, None).unwrap();
    let mut anims = CharacterAnimations::from_group(&group);
    let bad = "ANIMATIONS\nSTATE COMBAT\n{\n idle\n {\n default\n {\n both nope\n }\n }\n}\n";
    match AnimScript::parse(bad, &mut anims) {
        Err(ModelError::ParseText { line, message, .. }) => {
            assert_eq!(line, 8);
            assert!(message.contains("nope"));
        }
        other => panic!("expected parse error, got {other:?}"),
    }
    let unterminated = "ANIMATIONS\nSTATE COMBAT\n{\n idle\n {\n";
    assert!(AnimScript::parse(unterminated, &mut anims).is_err());
    // unknown weapons are only warnings
    let s =
        AnimScript::parse("DEFINES\nset weapons x = Raygun AND Luger\n", &mut anims).unwrap();
    assert_eq!(s.warnings.len(), 1);
    assert_eq!(s.defines[cond::WEAPON][0].1, 1 << 2);
}
