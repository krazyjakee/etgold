//! Player clip selection, Native locomotion fallback and stationary corpse poses.

use etgold_cgame::WeaponId;
use etgold_cgame::bg_public::{
    EF_AAGUN_ACTIVE, EF_CROUCHING, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE,
};
use etgold_models::animscript::{cond, event, movetype};
use etgold_models::{
    ANIM_TOGGLEBIT, AnimConditions, AnimScript, BodyPart, CharacterAnimations, LerpPart,
};

use super::{CharacterAnimState, EF_DEAD};

/// Stock two-handed stance for weapons absent from a character's script.
const WP_MP40: i32 = WeaponId::Mp40.as_i32();
const MIN_STRIDE_SPEED: f32 = 5.0;
const STRIDE_BITS: u32 = (1 << movetype::WALK)
    | (1 << movetype::WALKBK)
    | (1 << movetype::WALKCR)
    | (1 << movetype::WALKCRBK)
    | (1 << movetype::RUN)
    | (1 << movetype::RUNBK)
    | (1 << movetype::STRAFELEFT)
    | (1 << movetype::STRAFERIGHT)
    | (1 << movetype::PRONE)
    | (1 << movetype::PRONEBK);

// ETGold Native servers running the bundled Legacy mod use its 209-entry human_base.anim
// (ET:Legacy v2.86.2). On non-pure servers a client can mount fs_game=legacy but have only
// etmain/pak0.pk3, whose 232-entry group indexes different clips. For example, 12 is a run
// on the host and a non-looping head hit locally. Translate before any idle/stride checks.
//
// Indexed by Legacy clip number, values are etmain clip numbers matched by name. Legacy-only
// variants use the nearest stock action (e.g. fast reload -> ordinary reload). No frame data.
#[rustfmt::skip]
const LEGACY_TO_ETMAIN: [u8; 209] = [
      0,   1,   0,   3,   5, 192,   8,   9,  10,  11, //   0: default_animation
     30,  45,  37,  38,  39,  40,  41,  46,  42,  43, //  10: relaxed_walk_1h_1
     44,  45,  46,  47,  52,  54,  50,  50,  51,  54, //  20: alert_bk_2h
     56,  57,  62,  62, 174,  63,  64,  65,  66,  65, //  30: firing_crbk_1h
     80,  80,  65,  65,  67,  72,  72,  74,  70,  75, //  40: reload_fg42
     76,  78, 131,  79,  80,  82,  83,  83,  84,  83, //  50: firing_pistolb_2
     85,  84,  85,  85,  84,  82,  86,  87,  90,  91, //  60: throw_underhand
     92,  94,  95,  97,  98,  98,  98,  52,  99,  99, //  70: firing_knife
    100, 101, 102, 104, 105, 106, 110, 111, 112, 110, //  80: jump_nostep_1h
    113, 112, 112, 115, 117, 117, 116, 117, 118, 119, //  90: reload_bazooka
    120, 127, 121, 122, 123, 124, 125, 126, 127, 128, // 100: raise_sniper
    129,  79, 131, 129, 138, 139, 141, 142, 143, 143, // 110: firing_srifle
    144, 145, 146, 147, 148, 148, 148, 150, 151,  82, // 120: detach_grenlauncher
     84, 155, 156, 157, 159, 160, 161, 162, 163, 164, // 130: throw_satchel
    164, 165, 166, 167, 168, 169, 173, 174, 175, 175, // 140: prone_pistol_freload
    176, 177, 178, 179, 180, 181, 182, 182, 181, 183, // 150: prone_mg_idle
    184, 184, 185, 186, 187, 188, 189, 190, 191, 187, // 160: throw_proned
    193, 133, 133,  19,  30, 194, 195, 196, 197, 198, // 170: prone_legs
    199, 200, 201, 202, 206, 207, 210, 211, 214, 213, // 180: raise_akimbo
    215, 216, 217, 218, 177, 177, 219, 220, 221, 222, // 190: e_prone_rifle_detach
    223, 224, 225, 226, 227, 228, 229, 230, 231, // 200: e_prone_pistols_reload
];

fn local_animation_numbers(state: &CharacterAnimState, anims: &CharacterAnimations) -> (i32, i32) {
    // Match the stock layout, not merely the mod directory. A matching Legacy client
    // and custom animation groups must keep their original network numbers.
    if !state.native_legacy_anims
        || anims.len() != 232
        || anims.get(12).is_none_or(|a| a.name != "pain_head")
        || anims.get(37).is_none_or(|a| a.name != "alert_run_2h")
        || anims.get(63).is_none_or(|a| a.name != "stand_machinegun")
    {
        return (state.legs_anim, state.torso_anim);
    }
    let translate = |wire: i32| {
        let index = (wire & !ANIM_TOGGLEBIT) as usize;
        LEGACY_TO_ETMAIN
            .get(index)
            .map_or(wire, |&local| i32::from(local) | (wire & ANIM_TOGGLEBIT))
    };
    (translate(state.legs_anim), translate(state.torso_anim))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PlayerClips {
    pub(super) legs: i32,
    pub(super) torso: i32,
    pub(super) idle: bool,
}

impl PlayerClips {
    /// `CG_RunLerpFrameRateCorpse`: skip the transition out of wounded idle and never replay
    /// the death fall, including when the corpse first enters the viewer's snapshot.
    pub(super) fn hold_corpse_pose(
        self,
        state: &mut CharacterAnimState,
        anims: &CharacterAnimations,
        now_ms: i32,
    ) {
        for (lerp, clip, part) in [
            (&mut state.legs, self.legs, LerpPart::Legs),
            (&mut state.torso, self.torso, LerpPart::Torso),
        ] {
            if lerp.animation_number != clip || lerp.animation.is_none() {
                lerp.clear(anims, clip, part, now_ms);
            }
            lerp.hold_last_frame(anims, now_ms);
        }
    }

    pub(super) fn resolve(
        state: &CharacterAnimState,
        anims: &CharacterAnimations,
        script: Option<&AnimScript>,
    ) -> Self {
        // Hosts without a script send zero for both parts. A character's first clip can
        // be a standing pose, so prefer its death event when drawing the corpse.
        if state.corpse && state.legs_anim == 0 && state.torso_anim == 0 {
            let death = script
                .and_then(|s| s.script_event(&AnimConditions::default(), event::DEATH, 0))
                .and_then(|cmd| cmd.parts[0])
                .map(|part| part.anim_index)
                .or_else(|| anims.index_of("death_1"));
            if let Some(index) = death {
                return Self {
                    legs: index as i32,
                    torso: index as i32,
                    idle: false,
                };
            }
        }
        if state.sits_in_vehicle() {
            // The rider's legs are bent separately. Never run at the vehicle's speed.
            let weapon = if state.vehicle_hide_weapon {
                WP_MP40
            } else {
                state.weapon
            };
            return local_clips(anims, script, weapon, state.client_num, EF_CROUCHING, 0.0);
        }
        let (legs_anim, torso_anim) = local_animation_numbers(state, anims);
        let legs = anims.get(legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs.is_none_or(|a| a.movetype & idle_bits != 0);
        if state.e_flags & EF_DEAD == 0 && !state.corpse && !state.vehicle_seated {
            let speed = state.smoothed_velocity.truncate().length();
            let unscripted = state.legs_anim == 0 && state.torso_anim == 0;
            // The host and the client may have different animation groups. A nonzero
            // server index can resolve to a static frame or an untagged standing loop.
            // Keep real strides and one-shot actions (jump, land, pain) under server control.
            let needs_stride = state.native_player
                && state.on_ground == Some(true)
                && state.e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) == 0
                && speed > MIN_STRIDE_SPEED
                && (idle
                    || legs_anim & !ANIM_TOGGLEBIT == 0
                    || legs.is_some_and(|a| {
                        let cycle = a.calc_loop_frames();
                        a.num_frames <= 1
                            || a.movetype & (1 << movetype::IDLEPRONE) != 0
                            || (a.movetype & STRIDE_BITS != 0 && cycle <= 1)
                            || (a.movetype == 0 && cycle > 0 && (a.move_speed == 0 || cycle == 1))
                    }));
            if unscripted || needs_stride {
                let mut clips = local_clips(
                    anims,
                    script,
                    state.weapon,
                    state.client_num,
                    state.e_flags,
                    speed,
                );
                if torso_anim & !ANIM_TOGGLEBIT != 0 && anims.get(torso_anim).is_some() {
                    clips.torso = torso_anim;
                }
                return clips;
            }
        }
        Self {
            legs: legs_anim,
            torso: torso_anim,
            idle,
        }
    }
}

/// The host sends zero for both body parts when it has no animation data. Infer movement
/// from horizontal speed, allowing a little interpolation noise at rest. A movement command
/// may specify only legs, so resolve the torso independently from the stance's idle command.
pub(super) fn local_clips(
    anims: &CharacterAnimations,
    script: Option<&AnimScript>,
    weapon: i32,
    client_num: i32,
    flags: i32,
    speed: f32,
) -> PlayerClips {
    let crouching = flags & EF_CROUCHING != 0;
    let (stance, movement) = if flags & EF_PRONE != 0 {
        (movetype::IDLEPRONE, movetype::PRONE)
    } else if crouching {
        (movetype::IDLECR, movetype::WALKCR)
    } else if speed < 160.0 {
        (movetype::IDLE, movetype::WALK)
    } else {
        (movetype::IDLE, movetype::RUN)
    };

    let lookup = |mt, body| {
        let script = script?;
        let mut conds = AnimConditions::default();
        conds.set(cond::CROUCHING, i32::from(crouching));
        let mut find = |w| {
            conds.set(cond::WEAPON, w);
            let cmd = script.script_animation(&conds, 0, mt, client_num)?;
            cmd.parts
                .iter()
                .flatten()
                .find(|p| p.body_part == body || p.body_part == BodyPart::Both)
                .map(|p| p.anim_index)
        };
        let result = find(weapon);
        if result.is_none() && weapon != WP_MP40 {
            find(WP_MP40)
        } else {
            result
        }
    };
    let idle_clip = |body| {
        if stance != movetype::IDLE
            && let Some(idx) = lookup(stance, body)
        {
            return idx as i32;
        }
        lookup(movetype::IDLE, body)
            .or_else(|| anims.index_of("alert_idle_2h"))
            .or_else(|| anims.index_of("alert_idle_1h"))
            .or_else(|| anims.index_of("idle"))
            .unwrap_or(0) as i32
    };
    if speed > MIN_STRIDE_SPEED {
        // A single frame or a one-shot clip would leave the legs stuck as long as the
        // player keeps moving. Try other gaits, then named clips if the script is absent.
        let loops = |&idx: &usize| {
            anims
                .animations
                .get(idx)
                .is_some_and(|a| a.num_frames > 1 && a.calc_loop_frames() > 1)
        };
        let other_gaits = [movetype::WALK, movetype::RUN]
            .into_iter()
            .filter(|&mt| mt != movement);
        for mt in std::iter::once(movement).chain(other_gaits) {
            if let Some(legs) = lookup(mt, BodyPart::Legs).filter(loops) {
                let torso = lookup(mt, BodyPart::Torso)
                    .map_or_else(|| idle_clip(BodyPart::Torso), |idx| idx as i32);
                return PlayerClips {
                    legs: legs as i32,
                    torso,
                    idle: false,
                };
            }
        }
        // Stock and community packs also use qualified names (walk_slow, run_mg).
        // Prefer the requested gait even when no local animation script parsed.
        let named = |gait: &str| {
            let alert = if gait == "run" {
                "alert_run_2h"
            } else {
                "alert_walk_2h"
            };
            [alert, gait]
                .into_iter()
                .filter_map(|name| anims.index_of(name))
                .find(loops)
                .or_else(|| {
                    anims.animations.iter().enumerate().find_map(|(idx, clip)| {
                        (loops(&idx)
                            && clip
                                .name
                                .split('_')
                                .any(|word| word.eq_ignore_ascii_case(gait)))
                        .then_some(idx)
                    })
                })
        };
        let (preferred, alternate) = if movement == movetype::RUN {
            ("run", "walk")
        } else {
            ("walk", "run")
        };
        if let Some(legs) = named(preferred).or_else(|| named(alternate)) {
            return PlayerClips {
                legs: legs as i32,
                torso: idle_clip(BodyPart::Torso),
                idle: false,
            };
        }
    }
    PlayerClips {
        legs: idle_clip(BodyPart::Legs),
        torso: idle_clip(BodyPart::Torso),
        idle: true,
    }
}

#[cfg(test)]
mod tests {
    use etgold_models::AnimGroup;

    use super::*;

    fn animations() -> CharacterAnimations {
        let group = AnimGroup::parse(
            r#"animgroup
            {
                animfile "body.mdx"
                {
                    default_animation  0  1  0  20  0    0  0  0
                    alert_idle_2h      1  4  4  20  0    0  0  0
                    alert_run_2h       5  8  8  20  250  0  0  0
                    walk_slow         13  8  8  20  50   0  0  0
                    walk_low          21  8  8  20  80   0  0  0
                    crawl             29  8  8  20  30   0  0  0
                    death_1           37  8  0  20  0    0  0  0
                    wounded_idle      45  8  8  20  0    0  0  0
                }
            }"#,
            None,
        )
        .unwrap();
        CharacterAnimations::from_group(&group)
    }

    #[test]
    fn corpse_holds_the_final_frame_from_wounded_idle_or_on_first_sight() {
        let anims = animations();
        let death = anims.index_of("death_1").expect("death") as i32;
        let wounded = anims.index_of("wounded_idle").expect("wounded") as i32;
        let mut state = CharacterAnimState::new("player.char", 7);
        state.e_flags = EF_DEAD;
        state.corpse = true;
        for networked in [0, death | ANIM_TOGGLEBIT] {
            state.legs_anim = networked;
            state.torso_anim = networked;
            if networked != 0 {
                state.legs.clear(&anims, wounded, LerpPart::Legs, 100);
                state.torso.clear(&anims, wounded, LerpPart::Torso, 100);
            }
            let clips = PlayerClips::resolve(&state, &anims, None);
            for now in [150, 1_500] {
                clips.hold_corpse_pose(&mut state, &anims, now);
                for part in [&state.legs, &state.torso] {
                    assert_eq!((part.old_frame, part.frame), (44, 44));
                    assert_eq!(part.backlerp, 0.0);
                }
            }
        }
    }

    #[test]
    fn moving_without_server_or_local_script_advances_the_run_cycle() {
        let anims = animations();
        let mut state = CharacterAnimState::new("player.char", 7);
        state.velocity = glam::Vec3::X * 250.0;
        let mut frames = std::collections::HashSet::new();
        for now in (0..1000).step_by(16) {
            state.update_smoothed_velocity(16.0);
            let clips = PlayerClips::resolve(&state, &anims, None);
            assert!(!clips.idle);
            assert_eq!((clips.legs, clips.torso), (2, 1));
            state
                .legs
                .run(&anims, clips.legs, now, LerpPart::Legs, Some(250.0), None);
            frames.insert(state.legs.frame);
        }
        assert_eq!(frames.len(), 8);
        state.velocity = glam::Vec3::ZERO;
        state.update_smoothed_velocity(300.0);
        let stopped = PlayerClips::resolve(&state, &anims, None);
        assert!(stopped.idle);
        assert_eq!((stopped.legs, stopped.torso), (1, 1));
    }

    #[test]
    fn legacy_run_keeps_cycling_on_a_stock_client_and_stops_at_idle() {
        let mut anims = animations();
        let mut pain = anims.animations[6].clone();
        pain.name = "pain_head".into();
        anims.animations.resize(232, pain);
        anims.animations[37] = anims.animations[2].clone();
        anims.animations[63] = anims.animations[1].clone();
        anims.animations[63].name = "stand_machinegun".into();
        anims.animations[63].movetype = 1 << movetype::IDLE;

        let mut state = CharacterAnimState::new("player.char", 7);
        state.native_player = true;
        state.set_on_ground(Some(true));
        state.velocity = glam::Vec3::X * 250.0;
        state.update_smoothed_velocity(16.0);
        state.legs_anim = 12 | ANIM_TOGGLEBIT;
        state.torso_anim = 35 | ANIM_TOGGLEBIT;
        // Stock servers really do mean pain_head, even when the player is moving.
        let stock = PlayerClips::resolve(&state, &anims, None);
        assert_eq!(
            (stock.legs, stock.torso),
            (state.legs_anim, state.torso_anim)
        );

        state.native_legacy_anims = true;
        let mut frames = std::collections::HashSet::new();
        for now in (0..2000).step_by(16) {
            let clips = PlayerClips::resolve(&state, &anims, None);
            assert_eq!(clips.legs, 37 | ANIM_TOGGLEBIT);
            assert_eq!(clips.torso, 63 | ANIM_TOGGLEBIT);
            state
                .legs
                .run(&anims, clips.legs, now, LerpPart::Legs, Some(250.0), None);
            if now > 1000 {
                frames.insert(state.legs.frame);
            }
        }
        assert_eq!(frames.len(), 8);
        state.velocity = glam::Vec3::ZERO;
        state.update_smoothed_velocity(300.0);
        state.legs_anim = 35;
        state.torso_anim = 36;
        let stopped = PlayerClips::resolve(&state, &anims, None);
        assert!(stopped.idle);
        assert_eq!((stopped.legs, stopped.torso), (63, 64));

        for (wire, stock) in [
            (10, 30),
            (13, 38),
            (15, 40),
            (21, 45),
            (105, 124),
            (511, 511),
        ] {
            state.legs_anim = wire;
            assert_eq!(local_animation_numbers(&state, &anims), (stock, 64));
        }
        // A custom group with the same length, or a matching Legacy group, is already local.
        anims.animations[12].name = "alert_run_2h".into();
        state.legs_anim = 12;
        assert_eq!(local_animation_numbers(&state, &anims), (12, 36));
        anims.animations.truncate(209);
        assert_eq!(local_animation_numbers(&state, &anims), (12, 36));
    }

    #[test]
    fn native_runner_recovers_a_stride_without_restarting_the_torso() {
        let mut anims = animations();
        anims.animations[1].movetype = 1 << movetype::IDLE;
        let mut state = CharacterAnimState::new("player.char", 83);
        state.native_player = true;
        state.set_on_ground(Some(true));
        state.velocity = glam::Vec3::X * 250.0;
        state.torso_anim = ANIM_TOGGLEBIT | 4;
        let mut frames = std::collections::HashSet::new();
        for (i, now) in (0..1000).step_by(16).enumerate() {
            state.legs_anim = [0, ANIM_TOGGLEBIT, ANIM_TOGGLEBIT | 1, 300][i % 4];
            state.update_smoothed_velocity(16.0);
            let clips = PlayerClips::resolve(&state, &anims, None);
            assert!(!clips.idle);
            assert_eq!((clips.legs, clips.torso), (2, state.torso_anim));
            state
                .legs
                .run(&anims, clips.legs, now, LerpPart::Legs, Some(250.0), None);
            frames.insert(state.legs.frame);
        }
        assert_eq!(frames.len(), 8);

        state.legs_anim = ANIM_TOGGLEBIT | 1;
        state.velocity = glam::Vec3::ZERO;
        state.update_smoothed_velocity(300.0);
        let stopped = PlayerClips::resolve(&state, &anims, None);
        assert!(stopped.idle);
        assert_eq!(stopped.legs, state.legs_anim);
    }

    #[test]
    fn native_travel_recovers_untagged_standing_loops_and_static_legs() {
        let mut anims = animations();
        anims.animations[7].num_frames = 1;
        let mut state = CharacterAnimState::new("player.char", 83);
        state.native_player = true;
        state.set_on_ground(Some(true));
        state.torso_anim = ANIM_TOGGLEBIT | 4;
        state.sample_remote_motion(0, glam::Vec3::ZERO);
        let mut x = 0.0;
        for (start, speed, server_legs, expected) in [(0, 80., 1, 3), (1000, 250., 7, 2)] {
            let mut frames = std::collections::HashSet::new();
            for now in (start + 50..=start + 1000).step_by(50) {
                x += speed * 0.05;
                state.velocity = glam::Vec3::ZERO;
                state.legs_anim = server_legs | ANIM_TOGGLEBIT;
                state.sample_remote_motion(now, glam::Vec3::X * x);
                state.update_smoothed_velocity(50.);
                let clips = PlayerClips::resolve(&state, &anims, None);
                if now >= start + 300 {
                    assert_eq!((clips.legs, clips.torso), (expected, state.torso_anim));
                    frames.insert(state.legs.frame);
                }
                state
                    .legs
                    .run(&anims, clips.legs, now, LerpPart::Legs, Some(speed), None);
            }
            assert!(frames.len() > 3);
        }
        state.reset_velocity_smoothing();
        state.velocity = glam::Vec3::ZERO;
        state.sample_remote_motion(2050, glam::Vec3::X * 10000.);
        assert_eq!(state.velocity, glam::Vec3::ZERO);
    }

    #[test]
    fn native_stride_recovery_respects_server_actions_and_other_profiles() {
        let anims = animations();
        let mut state = CharacterAnimState::new("player.char", 7);
        state.velocity = glam::Vec3::X * 250.0;
        state.update_smoothed_velocity(16.0);
        state.torso_anim = 1;
        for (native, grounded, flags, legs) in [
            (false, true, 0, 0),
            (true, false, 0, 0),
            (true, true, EF_MG42_ACTIVE, 0),
            (true, true, EF_DEAD, 0),
            (true, true, 0, ANIM_TOGGLEBIT | 3),
            (true, true, 0, 6),
        ] {
            state.native_player = native;
            state.set_on_ground(Some(grounded));
            state.e_flags = flags;
            state.legs_anim = legs;
            let clips = PlayerClips::resolve(&state, &anims, None);
            assert_eq!((clips.legs, clips.torso), (legs, state.torso_anim));
        }
    }

    #[test]
    fn movement_precedes_idle_and_legs_only_commands_keep_an_upright_torso() {
        let mut anims = animations();
        let script = AnimScript::parse(
            r#"ANIMATIONS
            STATE COMBAT
            {
                idle
                {
                    default
                    {
                        both alert_idle_2h
                    }
                }
                walk
                {
                    default
                    {
                        legs walk_slow
                    }
                }
                walkcr
                {
                    default
                    {
                        torso alert_idle_2h legs walk_low
                    }
                }
                prone
                {
                    default
                    {
                        both crawl
                    }
                }
                run
                {
                    weapons MP 40
                    {
                        legs alert_run_2h
                    }
                }
            }"#,
            &mut anims,
        )
        .unwrap();
        for (speed, flags, expected) in [
            (40.0, 0, (3, 1)),
            (80.0, EF_CROUCHING, (4, 1)),
            (30.0, EF_PRONE | EF_CROUCHING, (5, 5)),
            (250.0, 0, (2, 1)),
        ] {
            let clips = local_clips(&anims, Some(&script), 0, 7, flags, speed);
            assert!(!clips.idle);
            assert_eq!((clips.legs, clips.torso), expected);
        }

        // A broken run command should still produce a stride while the player moves.
        anims.animations[2].loop_frames = 0;
        let clips = local_clips(&anims, Some(&script), WP_MP40, 7, 0, 250.0);
        assert_eq!((clips.legs, clips.torso), (3, 1));
    }

    #[test]
    fn motion_does_not_override_server_animations_death_or_seats() {
        let anims = animations();
        let mut state = CharacterAnimState::new("player.char", 7);
        state.velocity = glam::Vec3::X * 250.0;
        state.update_smoothed_velocity(16.0);
        state.legs_anim = ANIM_TOGGLEBIT | 3;
        state.torso_anim = 4;
        let clips = PlayerClips::resolve(&state, &anims, None);
        assert_eq!((clips.legs, clips.torso), (ANIM_TOGGLEBIT | 3, 4));

        state.legs_anim = 0;
        state.torso_anim = 0;
        state.e_flags = EF_DEAD;
        let clips = PlayerClips::resolve(&state, &anims, None);
        assert_eq!((clips.legs, clips.torso), (0, 0));
        state.e_flags = 0;
        state.corpse = true;
        assert_eq!(
            PlayerClips::resolve(&state, &anims, None).legs,
            anims.index_of("death_1").expect("death") as i32
        );
        state.corpse = false;
        state.vehicle_seated = true;
        assert!(PlayerClips::resolve(&state, &anims, None).idle);
    }
}
