//! `lerpFrame_t` playback (`CG_RunLerpFrameRate`, `CG_SetLerpFrameAnimationRate`).

use crate::animscript::{
    ANIM_TOGGLEBIT, ANIMFL_FIRINGANIM, ANIMFL_LADDERANIM, ANIMFL_REVERSED, CharacterAnimations,
    movetype,
};

/// Which body part a [`LerpFrame`] drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LerpPart {
    /// `cent->pe.legs`.
    Legs,
    /// `cent->pe.torso`.
    Torso,
}

/// `lerpFrame_t` (the fields used by `CG_RunLerpFrameRate`).
#[derive(Debug, Clone, PartialEq)]
pub struct LerpFrame {
    /// Networked animation number (with toggle bit); `-1` = none yet.
    pub animation_number: i32,
    /// Animation number at the previous frame advance.
    pub old_animation_number: i32,
    /// Current animation index.
    pub animation: Option<usize>,
    /// Start time of the current animation (ms).
    pub animation_time: i32,
    /// Target frame.
    pub frame: i32,
    /// Time the target frame is reached (ms).
    pub frame_time: i32,
    /// `.mdx` index of `frame`.
    pub frame_model: usize,
    /// Previous frame.
    pub old_frame: i32,
    /// Time of the previous frame (ms).
    pub old_frame_time: i32,
    /// `.mdx` index of `old_frame`.
    pub old_frame_model: usize,
    /// `1.0` = fully `old_frame`, `0.0` = fully `frame`.
    pub backlerp: f32,
    /// Playback speed multiplier.
    pub anim_speed_scale: f32,
}

impl Default for LerpFrame {
    fn default() -> Self {
        Self {
            animation_number: -1,
            old_animation_number: -1,
            animation: None,
            animation_time: 0,
            frame: 0,
            frame_time: 0,
            frame_model: 0,
            old_frame: 0,
            old_frame_time: 0,
            old_frame_model: 0,
            backlerp: 0.0,
            anim_speed_scale: 1.0,
        }
    }
}

const ANIM_SCALEMAX_LOW: f32 = 1.1;
const ANIM_SCALEMAX_HIGH: f32 = 1.6;
const ANIM_SPEEDMAX_LOW: i32 = 100;
const ANIM_SPEEDMAX_HIGH: i32 = 20;

fn is_crouching_anim(anims: &CharacterAnimations, num: i32) -> bool {
    const CR: u32 = (1 << movetype::IDLECR) | (1 << movetype::WALKCR) | (1 << movetype::WALKCRBK);
    anims.get(num).is_some_and(|a| a.movetype & CR != 0)
}

impl LerpFrame {
    /// `CG_SetLerpFrameAnimationRate`.
    fn set_animation_rate(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        part: LerpPart,
        time: i32,
    ) {
        let old_anim = self.animation.and_then(|i| anims.animations.get(i));
        let old_num = self.animation_number;
        let first = old_anim.is_none();
        let Some(anim) = anims.get(new_animation) else {
            return;
        };
        self.animation_number = new_animation;
        self.animation = Some((new_animation & !ANIM_TOGGLEBIT) as usize);
        self.animation_time = self.frame_time + anim.initial_lerp;

        if anim.flags & ANIMFL_FIRINGANIM == 0 || part != LerpPart::Torso {
            let turn = (1 << movetype::TURNLEFT) | (1 << movetype::TURNRIGHT);
            let transition_min = if part == LerpPart::Legs
                && is_crouching_anim(anims, new_animation) != is_crouching_anim(anims, old_num)
            {
                if anim.move_speed != 0 || anim.movetype & turn != 0 {
                    self.frame_time + 200
                } else {
                    self.frame_time + 350
                }
            } else if anim.move_speed != 0 {
                self.frame_time + 120
            } else {
                self.frame_time + 170
            };
            match old_anim {
                Some(old) if old.anim_blend != 0 => {
                    self.animation_time = self.frame_time + old.anim_blend;
                }
                _ => {
                    if anim.move_speed != 0 && self.anim_speed_scale < 1.0 {
                        self.animation_time += anim.initial_lerp;
                    }
                    self.animation_time = self.animation_time.max(transition_min);
                }
            }
        }
        if first {
            self.frame_time = time - 1;
            self.animation_time = time - 1;
            self.frame = anim.first_frame;
            self.frame_model = anim.mdx_index;
        }
    }

    /// Restart on `animation` at `time` (`CG_ClearLerpFrameRate`).
    pub fn clear(
        &mut self,
        anims: &CharacterAnimations,
        animation: i32,
        part: LerpPart,
        time: i32,
    ) {
        self.frame_time = time;
        self.old_frame_time = time;
        self.set_animation_rate(anims, animation, part, time);
        if let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) {
            self.frame = anim.first_frame;
            self.old_frame = anim.first_frame;
            self.frame_model = anim.mdx_index;
            self.old_frame_model = anim.mdx_index;
        }
    }

    /// Jump to the final frame of the current animation and hold it from `time` (a
    /// non-looping clip then stays there until the networked animation changes). Used to put a
    /// body straight into the end pose of its death animation (lying down) when a ragdoll hands
    /// back to the animation.
    pub fn hold_last_frame(&mut self, anims: &CharacterAnimations, time: i32) {
        let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) else {
            return;
        };
        if anim.num_frames <= 0 {
            return;
        }
        let last = if anim.flags & ANIMFL_REVERSED != 0 {
            anim.first_frame
        } else {
            anim.first_frame + anim.num_frames - 1
        };
        self.frame = last;
        self.old_frame = last;
        self.frame_model = anim.mdx_index;
        self.old_frame_model = anim.mdx_index;
        self.frame_time = time;
        self.old_frame_time = time;
        self.old_animation_number = self.animation_number;
        self.backlerp = 0.0;
    }

    /// `CG_RunLerpFrameRate`: advance to `time` (ms) for `new_animation` (networked index).
    ///
    /// `move_speed` is the entity's measured ground speed (units/s) used to scale locomotion
    /// animations; `other` is the opposite body part for legs/torso synchronisation.
    pub fn run(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
    ) {
        self.run_sub_ms(anims, new_animation, time, 0.0, part, move_speed, other);
    }

    /// [`Self::run`] evaluated at `time + sub_ms` (`sub_ms` in `[0.0, 1.0)`), keeping `backlerp`
    /// continuous at high frame rates (> 100 FPS) instead of stepping on integer milliseconds.
    #[allow(clippy::too_many_arguments)]
    pub fn run_sub_ms(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        sub_ms: f32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
    ) {
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 0.9999)
        } else {
            0.0
        };
        self.run_inner(anims, new_animation, time, sub, part, move_speed, other, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &mut self,
        anims: &CharacterAnimations,
        new_animation: i32,
        time: i32,
        sub_ms: f32,
        part: LerpPart,
        move_speed: Option<f32>,
        other: Option<&LerpFrame>,
        recursion: u32,
    ) {
        let is_ladder = self
            .animation
            .and_then(|i| anims.animations.get(i))
            .is_some_and(|a| a.flags & ANIMFL_LADDERANIM != 0);
        let old_anim = self.animation.and_then(|i| anims.animations.get(i));
        if new_animation != self.animation_number || self.animation.is_none() {
            self.set_animation_rate(anims, new_animation, part, time);
        }
        let Some(anim) = self.animation.and_then(|i| anims.animations.get(i)) else {
            return;
        };

        self.anim_speed_scale = match move_speed {
            Some(speed) if anim.move_speed != 0 => speed / anim.move_speed as f32,
            _ => 1.0,
        };

        if time >= self.frame_time {
            self.old_frame = self.frame;
            self.old_frame_time = self.frame_time;
            self.old_frame_model = self.frame_model;

            if self.anim_speed_scale < 0.25 {
                self.anim_speed_scale = if self.anim_speed_scale < 0.01 && is_ladder {
                    0.0
                } else {
                    0.25
                };
            } else if self.anim_speed_scale > ANIM_SCALEMAX_LOW {
                if anim.flags & ANIMFL_LADDERANIM == 0 {
                    if anim.move_speed > ANIM_SPEEDMAX_LOW {
                        self.anim_speed_scale = ANIM_SCALEMAX_LOW;
                    } else if anim.move_speed < ANIM_SPEEDMAX_HIGH {
                        self.anim_speed_scale = self.anim_speed_scale.min(ANIM_SCALEMAX_HIGH);
                    } else {
                        self.anim_speed_scale = ANIM_SCALEMAX_HIGH
                            - (ANIM_SCALEMAX_HIGH - ANIM_SCALEMAX_LOW)
                                * (anim.move_speed - ANIM_SPEEDMAX_HIGH) as f32
                                / (ANIM_SPEEDMAX_LOW - ANIM_SPEEDMAX_HIGH) as f32;
                    }
                } else if self.anim_speed_scale > 4.0 {
                    self.anim_speed_scale = 4.0;
                }
            }

            let other_anim = other
                .and_then(|o| o.animation)
                .and_then(|i| anims.animations.get(i));
            let same_anim = other.is_some_and(|o| {
                (self.animation_number & !ANIM_TOGGLEBIT) == (o.animation_number & !ANIM_TOGGLEBIT)
            });
            let frame_lerp = anim.frame_lerp.max(1);
            let mut f;
            if self.anim_speed_scale == 0.0 {
                f = self.frame - anim.first_frame;
                self.frame_time += frame_lerp;
            } else if self.old_animation_number != self.animation_number
                && (anim.move_speed == 0
                    || self.old_frame < anim.first_frame
                    || self.old_frame >= anim.first_frame + anim.num_frames)
            {
                self.frame_time = self.animation_time;
                f = match old_anim {
                    Some(old) if anim.move_speed != 0 => {
                        let mut f = (self.frame - old.first_frame) + 1;
                        while f < 0 && anim.num_frames > 0 {
                            f += anim.num_frames;
                        }
                        f
                    }
                    _ => 0,
                };
            } else if let (LerpPart::Legs, Some(oa), Some(o)) = (part, other_anim, other)
                && anim.flags & ANIMFL_FIRINGANIM == 0
                && same_anim
                && anim.move_speed == 0
                && o.frame_time >= time
            {
                f = o.frame - oa.first_frame;
                if f >= anim.num_frames || f < 0 {
                    f = 0;
                }
                self.frame_time = o.frame_time;
            } else if let (LerpPart::Torso, Some(oa), Some(o)) = (part, other_anim, other)
                && anim.flags & ANIMFL_FIRINGANIM == 0
                && same_anim
                && oa.move_speed != 0
                && o.frame_time >= time
            {
                f = o.frame - oa.first_frame;
                if f >= anim.num_frames || f < 0 {
                    f = 0;
                }
                self.frame_time = o.frame_time;
            } else {
                let next_time = self.old_frame_time
                    + (frame_lerp as f32 * (1.0 / self.anim_speed_scale)) as i32;
                let skip = if time > next_time && anim.move_speed == 0 {
                    (time - next_time) / frame_lerp
                } else {
                    0
                };
                self.frame_time = next_time.max(time);
                f = if anim.flags & ANIMFL_REVERSED != 0 {
                    (anim.num_frames - 1) - ((self.frame - anim.first_frame) - (1 + skip))
                } else {
                    (self.frame - anim.first_frame) + 1 + skip
                };
                f = f.max(0);
            }

            if f >= anim.num_frames {
                let loop_frames = anim.calc_loop_frames();
                f -= anim.num_frames;
                if loop_frames > 0 {
                    f %= loop_frames;
                    f += anim.num_frames - loop_frames;
                } else {
                    f = anim.num_frames - 1;
                    self.frame_time = time;
                }
            }
            self.frame = if anim.flags & ANIMFL_REVERSED != 0 {
                anim.first_frame + anim.num_frames - 1 - f
            } else {
                anim.first_frame + f
            };
            self.frame_model = anim.mdx_index;

            if time > self.frame_time {
                if recursion > 4 {
                    self.frame_time = time;
                } else {
                    self.run_inner(
                        anims,
                        new_animation,
                        time,
                        sub_ms,
                        part,
                        move_speed,
                        other,
                        recursion + 1,
                    );
                }
            }
            self.old_animation_number = self.animation_number;
        }

        if self.frame_time > time + 5000 {
            self.frame_time = time;
        }
        if self.old_frame_time > time {
            self.old_frame_time = time;
        }
        self.backlerp = if self.frame_time <= self.old_frame_time {
            0.0
        } else {
            let elapsed = (i64::from(time) - i64::from(self.old_frame_time)) as f32 + sub_ms;
            let span = (i64::from(self.frame_time) - i64::from(self.old_frame_time)) as f32;
            (1.0 - elapsed / span).clamp(0.0, 1.0)
        };
    }
}
