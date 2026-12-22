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
        let legs = anims.get(state.legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs.is_none_or(|a| a.movetype & idle_bits != 0);
        if state.e_flags & EF_DEAD == 0 && !state.corpse && !state.vehicle_seated {
            let speed = state.smoothed_velocity.truncate().length();
            let unscripted = state.legs_anim == 0 && state.torso_anim == 0;
            // Native can send a torso action while the legs still point at default_animation
            // or a standing pose. Resolve before distance LOD can freeze that pose. Leave
            // other server clips (including one-shot jumps and landings) in control.
            let needs_stride = state.native_remote
                && state.on_ground == Some(true)
                && state.e_flags & (EF_MG42_ACTIVE | EF_MOUNTEDTANK | EF_AAGUN_ACTIVE) == 0
                && speed > MIN_STRIDE_SPEED
                && (idle
                    || state.legs_anim & !ANIM_TOGGLEBIT == 0
                    || legs.is_some_and(|a| a.movetype & (1 << movetype::IDLEPRONE) != 0));
            if unscripted || needs_stride {
                let mut clips = local_clips(
                    anims,
                    script,
                    state.weapon,
                    state.client_num,
                    state.e_flags,
                    speed,
                );
                if state.torso_anim & !ANIM_TOGGLEBIT != 0 && anims.get(state.torso_anim).is_some()
                {
                    clips.torso = state.torso_anim;
                }
                return clips;
            }
        }
        Self {
            legs: state.legs_anim,
            torso: state.torso_anim,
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
        if let Some(legs) = ["alert_run_2h", "run", "walk"]
            .into_iter()
            .filter_map(|name| anims.index_of(name))
            .find(loops)
        {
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
    fn native_runner_recovers_a_stride_without_restarting_the_torso() {
        let mut anims = animations();
        anims.animations[1].movetype = 1 << movetype::IDLE;
        let mut state = CharacterAnimState::new("player.char", 83);
        state.native_remote = true;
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
            state.native_remote = native;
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
