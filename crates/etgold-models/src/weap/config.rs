//! `weapon.cfg` first-person animation tables (`CG_ParseWeaponConfig`) and their playback
//! (`CG_RunWeapLerpFrame`, `CG_GetPartFramesFromWeap`).

use etgold_vfs::Vfs;

use super::{MAX_WP_ANIMATIONS, tokenize, weap_anim};
use crate::error::ModelError;

/// One `weapon.cfg` animation (`animation_t` with the `newfmt` bits).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WeaponAnimation {
    /// First hands-model frame.
    pub first_frame: usize,
    /// Number of frames.
    pub num_frames: usize,
    /// Milliseconds per frame (`1000 / fps`).
    pub frame_lerp_ms: i32,
    /// Looping frames at the end of the sequence (`0` = hold the last frame).
    pub loop_frames: usize,
    /// Parts animated during this sequence (bit `i` = part `i`).
    pub part_anim_bits: u32,
    /// Whether the gun model itself animates.
    pub animated_weapon: bool,
    /// Parts hidden during this sequence (bit `i` = part `i`).
    pub hide_bits: u32,
}

impl WeaponAnimation {
    /// Whether part `index` is hidden for this sequence (`CG_GetPartFramesFromWeap` draw bits).
    #[must_use]
    pub const fn hides_part(&self, index: usize) -> bool {
        index < 32 && self.hide_bits & (1 << index) != 0
    }

    /// Whether part `index` follows the hands animation for this sequence.
    #[must_use]
    pub const fn animates_part(&self, index: usize) -> bool {
        index < 32 && self.part_anim_bits & (1 << index) != 0
    }
}

/// Part frame for a hands frame (`CG_GetPartFramesFromWeap`): animated parts store their
/// sequences back to back, so the offset is the length of every earlier sequence animating
/// this part. Returns `0` (rest pose) when the part is static in sequence `anim`.
#[must_use]
pub fn part_frame(
    anims: &[WeaponAnimation],
    anim: usize,
    part: usize,
    hands_frame: usize,
) -> usize {
    let Some(current) = anims.get(anim) else {
        return 0;
    };
    if !current.animates_part(part) {
        return 0;
    }
    let offset: usize = anims
        .iter()
        .take(anim)
        .filter(|a| a.animates_part(part))
        .map(|a| a.num_frames)
        .fold(0usize, usize::saturating_add);
    offset.saturating_add(hands_frame.saturating_sub(current.first_frame))
}

/// Parse `weapon.cfg` (`CG_ParseWeaponConfig`). Lenient: returns every animation line found
/// (stock files often stop before `WEAP_DROP2`).
pub fn parse_weapon_config(text: &str) -> Result<Vec<WeaponAnimation>, ModelError> {
    let toks = tokenize(text);
    let mut idx = 0;
    let mut newfmt = false;
    while let Some(tok) = toks.get(idx) {
        if tok.text.eq_ignore_ascii_case("newfmt") {
            newfmt = true;
            idx += 1;
        } else if tok.text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            break;
        } else {
            return Err(ModelError::ParseText {
                format: "weapon.cfg",
                line: tok.line,
                message: format!("unknown token '{}'", tok.text),
            });
        }
    }
    let fields = if newfmt { 7 } else { 4 };
    let num = |s: &str, line: usize| -> Result<f32, ModelError> {
        s.parse::<f32>().map_err(|_| ModelError::ParseText {
            format: "weapon.cfg",
            line,
            message: format!("expected number, found '{s}'"),
        })
    };
    let mut anims = Vec::new();
    while anims.len() < MAX_WP_ANIMATIONS && idx + fields <= toks.len() {
        let mut v = [0.0_f32; 7];
        for (slot, tok) in v.iter_mut().zip(&toks[idx..idx + fields]) {
            *slot = num(tok.text, tok.line)?;
        }
        idx += fields;
        const MAX_WEAPON_FRAMES: f32 = 65_536.0;
        let clamp_frames = |raw: f32| -> usize {
            if raw.is_finite() {
                raw.clamp(0.0, MAX_WEAPON_FRAMES) as usize
            } else {
                0
            }
        };
        let num_frames = clamp_frames(v[1]);
        let fps = if v[2].is_finite() && v[2] > 0.0 {
            v[2].clamp(0.1, 1000.0)
        } else {
            1.0
        };
        let loop_frames = clamp_frames(v[3]).min(num_frames);
        anims.push(WeaponAnimation {
            first_frame: clamp_frames(v[0]),
            num_frames,
            frame_lerp_ms: (1000.0 / fps).clamp(1.0, 10_000.0) as i32,
            loop_frames,
            part_anim_bits: if newfmt && v[4].is_finite() {
                v[4].clamp(0.0, u32::MAX as f32) as u32
            } else {
                0
            },
            animated_weapon: newfmt && v[5] != 0.0,
            hide_bits: if newfmt && v[6].is_finite() {
                v[6].clamp(0.0, u32::MAX as f32) as u32
            } else {
                0
            },
        });
    }
    Ok(anims)
}

/// Load a `weapon.cfg` animation table from the VFS.
pub fn load_weapon_config(vfs: &Vfs, path: &str) -> Result<Vec<WeaponAnimation>, ModelError> {
    let bytes = vfs.read_bytes(path)?;
    parse_weapon_config(&String::from_utf8_lossy(&bytes))
}

/// First-person weapon animation lerp state (`lerpFrame_t` driven by `CG_RunWeapLerpFrame`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WeapLerpFrame {
    /// Active animation index (without the toggle bit).
    pub animation: Option<usize>,
    /// `animationNumber` including `ANIM_TOGGLEBIT`.
    pub animation_number: i32,
    /// Previous frame.
    pub old_frame: usize,
    /// Current frame.
    pub frame: usize,
    /// `oldFrameTime` (ms).
    pub old_frame_time: i32,
    /// `frameTime` (ms).
    pub frame_time: i32,
    /// `animationTime` (ms).
    pub animation_time: i32,
    /// `backlerp` (`1.0` = fully `old_frame`).
    pub backlerp: f32,
}

/// `ANIM_TOGGLEBIT` for weapon animations.
pub(super) const WEAP_TOGGLEBIT: i32 = crate::animscript::ANIM_TOGGLEBIT;

impl WeapLerpFrame {
    fn set_animation(&mut self, anims: &[WeaponAnimation], number: i32) {
        self.animation_number = number;
        let idx = (number & !WEAP_TOGGLEBIT).max(0) as usize;
        let idx = if idx < anims.len() { idx } else { 0 };
        self.animation = Some(idx);
        self.animation_time = self
            .frame_time
            .saturating_add(anims.get(idx).map_or(0, |a| a.frame_lerp_ms));
    }

    fn clear(&mut self, anims: &[WeaponAnimation], number: i32, now_ms: i32) {
        self.frame_time = now_ms;
        self.old_frame_time = now_ms;
        self.set_animation(anims, number);
        let first = self
            .animation
            .and_then(|a| anims.get(a))
            .map_or(0, |a| a.first_frame);
        self.old_frame = first;
        self.frame = first;
    }

    /// Advance to `now_ms` playing `new_animation` (`ps->weapAnim`).
    pub fn run(&mut self, anims: &[WeaponAnimation], new_animation: i32, now_ms: i32) {
        if anims.is_empty() {
            *self = Self::default();
            return;
        }
        if self.animation.is_none() {
            self.clear(anims, new_animation, now_ms);
        } else if new_animation != self.animation_number {
            if (new_animation & !WEAP_TOGGLEBIT) as usize == weap_anim::RAISE {
                self.clear(anims, new_animation, now_ms);
            } else {
                self.set_animation(anims, new_animation);
            }
        }
        let Some(anim) = self.animation.and_then(|a| anims.get(a)).copied() else {
            return;
        };
        if now_ms >= self.frame_time {
            self.old_frame = self.frame;
            self.old_frame_time = self.frame_time;
            if anim.frame_lerp_ms <= 0 {
                return;
            }
            if now_ms < self.animation_time {
                self.frame_time = self.animation_time;
            } else {
                self.frame_time = self.old_frame_time.saturating_add(anim.frame_lerp_ms);
            }
            let mut f = (self.frame_time.saturating_sub(self.animation_time) / anim.frame_lerp_ms)
                .max(0) as usize;
            if f >= anim.num_frames {
                f -= anim.num_frames;
                if anim.loop_frames > 0 {
                    f %= anim.loop_frames;
                    f += anim.num_frames - anim.loop_frames;
                } else {
                    f = anim.num_frames.saturating_sub(1);
                    self.frame_time = now_ms;
                }
            }
            self.frame = anim.first_frame.saturating_add(f);
            if now_ms > self.frame_time {
                self.frame_time = now_ms;
            }
        }
        if self.frame_time > now_ms.saturating_add(200) {
            self.frame_time = now_ms;
        }
        if self.old_frame_time > now_ms {
            self.old_frame_time = now_ms;
        }
        self.backlerp = if self.frame_time == self.old_frame_time {
            0.0
        } else {
            1.0 - (now_ms - self.old_frame_time) as f32
                / (self.frame_time - self.old_frame_time) as f32
        };
    }
}
