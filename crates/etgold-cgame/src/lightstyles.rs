//! Scripted map visuals driven by configstrings: `CS_DLIGHTS` light styles
//! (`CG_SetupDlightstyles` / `CG_AddLightstyle`) and the `CS_SCREENFADE` fade
//! (`CG_DrawFlashFade`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::objectives::{DlightStyle, MAX_DLIGHT_CONFIGSTRINGS, ScreenFade};

/// `LS_FRAMETIME`: a light style advances one character every 100 ms.
pub const LS_FRAMETIME: i32 = 100;

/// Radius of a light-style dlight (`trap_R_AddLightToScene(..., 256, ...)`).
pub const DLIGHT_STYLE_RADIUS: f32 = 256.0;

/// Per-entity light style animation (`centity_t::dl_*`).
#[derive(Debug, Clone, PartialEq)]
struct StyleRuntime {
    style: Vec<u8>,
    sound: i32,
    frame: usize,
    old_frame: usize,
    backlerp: f32,
    time: i32,
}

/// One frame of a light-style dlight ([`LightStyles::light`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyledLight {
    /// Style brightness (`lightval`, `0.0..=20.0`).
    pub intensity: f32,
    /// Linear RGB colour from `entityState.constantLight`.
    pub color: [f32; 3],
    /// `CS_SOUNDS` index to start because the style wrapped (`dl_sound`).
    pub sound: Option<i32>,
}

/// Light-style animation state of every `CS_DLIGHTS` entity.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LightStyles {
    entities: BTreeMap<i32, StyleRuntime>,
}

impl LightStyles {
    /// Forget every style (map change / disconnect).
    pub fn reset(&mut self) {
        self.entities.clear();
    }

    /// Whether `entity_num` has a light style.
    #[must_use]
    pub fn has_style(&self, entity_num: i32) -> bool {
        self.entities.contains_key(&entity_num)
    }

    /// `CG_SetupDlightstyles`: (re)start every style from its configstring offset at `time`.
    /// Slots are read from `1` up to the first empty one, like the reference.
    pub fn setup(&mut self, styles: &BTreeMap<u16, DlightStyle>, time: i32) {
        self.entities.clear();
        for slot in 1..MAX_DLIGHT_CONFIGSTRINGS {
            let Some(style) = styles.get(&slot) else {
                break;
            };
            let len = style.style.len();
            if len == 0 {
                continue;
            }
            let frame = style.offset.max(0) as usize % len;
            // `dl_oldframe = dl_frame - 1`, wrapping to the string end (read modulo its length).
            let old_frame = (frame + len - 1) % len;
            self.entities.insert(
                style.entity_num,
                StyleRuntime {
                    style: style.style.as_bytes().to_vec(),
                    sound: style.sound,
                    frame,
                    old_frame,
                    backlerp: 0.0,
                    time,
                },
            );
        }
    }

    /// `CG_AddLightstyle` for `entity_num` at `time`: advance its style (10 characters a
    /// second, interpolated) and return the light, or `None` without a style.
    ///
    /// Directional global dlights (non-zero angles) are drawn as point lights.
    pub fn light(
        &mut self,
        entity_num: i32,
        constant_light: i32,
        time: i32,
    ) -> Option<StyledLight> {
        let st = self.entities.get_mut(&entity_num)?;
        let len = st.style.len();
        let mut otime = time - st.time;
        // A long time since the last update (back in the snapshot): assume a reset.
        if otime > 2 * LS_FRAMETIME {
            otime = 0;
            st.frame = 0;
            st.old_frame = 0;
            st.backlerp = 0.0;
        }
        st.time = time;
        st.backlerp += otime as f32 / LS_FRAMETIME as f32;

        let mut sound = None;
        if st.backlerp > 1.0 {
            let whole = st.backlerp as usize;
            st.old_frame += whole;
            st.frame = st.old_frame + 1;
            if st.old_frame >= len {
                st.old_frame %= len;
                // `< 3`: only start the sound when it will be closely synced with the light.
                if st.old_frame < 3 && st.sound != 0 {
                    sound = Some(st.sound);
                }
            }
            st.frame %= len;
            st.backlerp -= whole as f32;
        }

        let level = |frame: usize| f32::from(st.style[frame % len]) - f32::from(b'a');
        let lightval = level(st.old_frame) * (1.0 - st.backlerp) + level(st.frame) * st.backlerp;
        let channel = |shift: i32| ((constant_light >> shift) & 0xff) as f32 / 255.0;
        Some(StyledLight {
            intensity: (lightval * 0.071_429).clamp(0.0, 20.0),
            color: [channel(0), channel(8), channel(16)],
            sound,
        })
    }
}

/// `cgs.fadeAlphaCurrent`: the `CS_SCREENFADE` fade as drawn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ScreenFadeState {
    current: f32,
}

impl ScreenFadeState {
    /// Current fade alpha.
    #[must_use]
    pub const fn alpha(&self) -> f32 {
        self.current
    }

    /// `CG_DrawFlashFade`: once the fade has ended at `time` the alpha is the target; before
    /// that it moves toward it by `elapsed_ms / duration` per frame (real time; frames 500 ms
    /// or more apart do not advance it).
    pub fn update(&mut self, fade: &ScreenFade, time: i32, elapsed_ms: i32) -> f32 {
        if fade.start_time.saturating_add(fade.duration) < time {
            self.current = fade.alpha;
        } else if self.current != fade.alpha && elapsed_ms > 0 && elapsed_ms < 500 {
            let step = if fade.duration > 0 {
                elapsed_ms as f32 / fade.duration as f32
            } else {
                f32::INFINITY
            };
            self.current = if self.current > fade.alpha {
                (self.current - step).max(fade.alpha)
            } else {
                (self.current + step).min(fade.alpha)
            };
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles(value: &str) -> BTreeMap<u16, DlightStyle> {
        [(1, DlightStyle::parse(value).expect("style"))].into()
    }

    #[test]
    fn light_styles_step_ten_characters_a_second_and_wrap_with_sound() {
        let mut ls = LightStyles::default();
        // 'a' dark, 'z' bright; red constant light.
        ls.setup(&styles("70 az 0 5 0"), 1000);
        assert!(ls.has_style(70));
        assert!(!ls.has_style(71));
        assert_eq!(ls.light(71, 0xff, 1000), None);

        let l = ls.light(70, 0xff, 1000).expect("light");
        assert_eq!(l.color, [1.0, 0.0, 0.0]);
        // Starts between the last character ('z') and the offset ('a').
        assert!((l.intensity - 25.0 * 0.071_429).abs() < 1e-3, "{l:?}");
        // Half way to the next character.
        let l = ls.light(70, 0xff, 1050).expect("light");
        assert!((l.intensity - 12.5 * 0.071_429).abs() < 1e-3, "{l:?}");
        // One character on: 'a' -> 'z' half way, and the wrap starts the style sound.
        let l = ls.light(70, 0xff, 1150).expect("light");
        assert!((l.intensity - 12.5 * 0.071_429).abs() < 1e-3, "{l:?}");
        assert_eq!(l.sound, Some(5));

        // Out of the snapshot for a while: the style restarts at its first character.
        let l = ls.light(70, 0xff, 5000).expect("light");
        assert_eq!(l.intensity, 0.0);
        assert_eq!(l.sound, None);
    }

    #[test]
    fn styles_stop_at_the_first_empty_slot_and_reset_clears_them() {
        let mut map = styles("70 m 0 0 0");
        map.insert(3, DlightStyle::parse("72 m 0 0 0").expect("style"));
        let mut ls = LightStyles::default();
        ls.setup(&map, 0);
        assert!(ls.has_style(70));
        assert!(!ls.has_style(72), "slot 2 is empty");
        ls.reset();
        assert!(!ls.has_style(70));
    }

    #[test]
    fn screen_fade_moves_toward_the_target_over_its_duration() {
        let mut fade = ScreenFadeState::default();
        let to_black = ScreenFade {
            alpha: 1.0,
            start_time: 1000,
            duration: 1000,
        };
        assert!((fade.update(&to_black, 1000, 250) - 0.25).abs() < 1e-6);
        assert!((fade.update(&to_black, 1250, 250) - 0.5).abs() < 1e-6);
        // Hitches of 500 ms or more do not advance the fade.
        assert!((fade.update(&to_black, 1800, 600) - 0.5).abs() < 1e-6);
        // Once the fade ended, the target holds.
        assert_eq!(fade.update(&to_black, 2001, 16), 1.0);

        // A fade that already ended applies at once.
        let mut fade = ScreenFadeState::default();
        let clear = ScreenFade {
            alpha: 0.5,
            start_time: 0,
            duration: 100,
        };
        assert_eq!(fade.update(&clear, 5000, 16), 0.5);
        assert_eq!(fade.alpha(), 0.5);
    }
}
