//! ET sound channel semantics (`CHAN_*`, `SND_*` cut flags) and the linear distance falloff of
//! `S_SpatializeOrigin` (ET:Legacy `qcommon/q_shared.h`, `client/snd_dma.c`).

use bevy_seedling::firewheel::dsp::distance_attenuation::{DistanceAttenuation, DistanceModel};
use bevy_seedling::prelude::SpatialBasicNode;

/// `SOUND_RANGE_DEFAULT` (`snd_dma.c`): audible range of one-shot channel sounds.
pub const SOUND_RANGE_DEFAULT: f32 = 1250.0;

/// Fraction of the range heard at full volume (`dist_fullvol = range * 0.064f`).
pub const FULL_VOLUME_RANGE_FRACTION: f32 = 0.064;

/// Entity number used for client-local sounds (`S_StartLocalSound`, `listener_number`).
pub const LOCAL_SOUND_ENTITY: i32 = -1;

/// Sound channels (`soundChannel_t`). Non-[`SoundChannel::Auto`] channels hold one sound per
/// entity: a new sound on the same `(entity, channel)` slot replaces the old one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SoundChannel {
    /// `CHAN_AUTO`: never overrides.
    #[default]
    Auto,
    /// `CHAN_LOCAL`: menu sounds.
    Local,
    /// `CHAN_WEAPON`.
    Weapon,
    /// `CHAN_VOICE`.
    Voice,
    /// `CHAN_ITEM`.
    Item,
    /// `CHAN_BODY`.
    Body,
    /// `CHAN_LOCAL_SOUND`: chat messages, etc.
    LocalSound,
    /// `CHAN_ANNOUNCER`: announcer voices.
    Announcer,
}

impl SoundChannel {
    /// Decodes a `soundChannel_t` integer (unknown values map to [`SoundChannel::Auto`]).
    #[must_use]
    pub const fn from_i32(value: i32) -> Self {
        match value {
            1 => Self::Local,
            2 => Self::Weapon,
            3 => Self::Voice,
            4 => Self::Item,
            5 => Self::Body,
            6 => Self::LocalSound,
            7 => Self::Announcer,
            _ => Self::Auto,
        }
    }

    /// Channel keyword used by `.sounds` scripts (`CG_SoundParseSounds`).
    #[must_use]
    pub fn from_script_keyword(word: &str) -> Option<Self> {
        Some(match word.to_ascii_lowercase().as_str() {
            "local" => Self::Local,
            "announcer" => Self::Announcer,
            "body" => Self::Body,
            "voice" => Self::Voice,
            "weapon" => Self::Weapon,
            "item" => Self::Item,
            "auto" => Self::Auto,
            _ => return None,
        })
    }
}

/// `SND_*` start flags controlling channel cut-off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SoundFlags(pub u8);

impl SoundFlags {
    /// No flags: the sound replaces whatever plays on its `(entity, channel)` slot.
    pub const NONE: Self = Self(0);
    /// `SND_OKTOCUT`: may be cut by any following sound on this channel.
    pub const OK_TO_CUT: Self = Self(1);
    /// `SND_REQUESTCUT`: may be cut only by sounds that request [`SoundFlags::CUTOFF`].
    pub const REQUEST_CUT: Self = Self(1 << 1);
    /// `SND_CUTOFF`: cuts sounds on this channel flagged [`SoundFlags::REQUEST_CUT`].
    pub const CUTOFF: Self = Self(1 << 2);
    /// `SND_CUTOFF_ALL`: cuts every sound on this channel, even [`SoundFlags::NO_CUT`].
    pub const CUTOFF_ALL: Self = Self(1 << 3);
    /// `SND_NOCUT`: never cut (except by [`SoundFlags::CUTOFF_ALL`]).
    pub const NO_CUT: Self = Self(1 << 4);

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    /// Bitwise union.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Whether a sound already playing with `old` flags is stopped by a new sound with `new` flags
/// started on the same entity and non-auto channel (`S_Base_StartSoundEx`).
///
/// Unflagged sounds follow the Quake III channel rule: the new sound replaces the old one.
#[must_use]
pub const fn new_sound_cuts(old: SoundFlags, new: SoundFlags) -> bool {
    if new.contains(SoundFlags::CUTOFF_ALL) {
        return true;
    }
    if old.contains(SoundFlags::NO_CUT) {
        return false;
    }
    if old.contains(SoundFlags::REQUEST_CUT) {
        return new.contains(SoundFlags::CUTOFF);
    }
    true
}

/// A playing sound tracked in a [`ChannelSlots`] table.
#[derive(Debug, Clone, PartialEq)]
pub struct ChannelSound<H> {
    /// Owning entity (`-1` = local).
    pub entity_num: i32,
    /// Channel.
    pub channel: SoundChannel,
    /// Start flags.
    pub flags: SoundFlags,
    /// Resolved sound file.
    pub sound: String,
    /// Frame the sound started on.
    pub frame: u64,
    /// Whether the sound is spatialized and follows its entity.
    pub spatial: bool,
    /// Playback handle (a Bevy `Entity` at runtime).
    pub handle: H,
}

/// Outcome of [`ChannelSlots::begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelStart<H> {
    /// The same sound already started on this entity this frame (`S_Base_StartSoundEx` drops it
    /// so it does not play at double volume).
    Duplicate,
    /// Start the sound after stopping `cut`.
    Play {
        /// Sounds replaced by the new one.
        cut: Vec<H>,
    },
}

/// `(entity, channel)` slot table implementing ET channel override rules.
#[derive(Debug, Clone)]
pub struct ChannelSlots<H> {
    active: Vec<ChannelSound<H>>,
}

impl<H> Default for ChannelSlots<H> {
    fn default() -> Self {
        Self { active: Vec::new() }
    }
}

impl<H: Clone + PartialEq> ChannelSlots<H> {
    /// Decides whether a sound may start and removes the sounds it replaces.
    pub fn begin(
        &mut self,
        entity_num: i32,
        channel: SoundChannel,
        flags: SoundFlags,
        sound: &str,
        frame: u64,
    ) -> ChannelStart<H> {
        if self
            .active
            .iter()
            .any(|s| s.entity_num == entity_num && s.frame == frame && s.sound == sound)
        {
            return ChannelStart::Duplicate;
        }
        let mut cut = Vec::new();
        if channel != SoundChannel::Auto {
            self.active.retain(|s| {
                let replaced = s.entity_num == entity_num
                    && s.channel == channel
                    && new_sound_cuts(s.flags, flags);
                if replaced {
                    cut.push(s.handle.clone());
                }
                !replaced
            });
        }
        ChannelStart::Play { cut }
    }

    /// Records a started sound.
    pub fn insert(&mut self, sound: ChannelSound<H>) {
        self.active.push(sound);
    }

    /// Removes every sound of `entity_num` (`S_StopEntStreamingSound` / stop-by-entity).
    pub fn stop_entity(&mut self, entity_num: i32) -> Vec<H> {
        let mut stopped = Vec::new();
        self.active.retain(|s| {
            let hit = s.entity_num == entity_num;
            if hit {
                stopped.push(s.handle.clone());
            }
            !hit
        });
        stopped
    }

    /// Removes and returns every tracked sound.
    pub fn drain(&mut self) -> Vec<H> {
        self.active.drain(..).map(|s| s.handle).collect()
    }

    /// Drops entries whose playback ended.
    pub fn retain_alive(&mut self, mut alive: impl FnMut(&H) -> bool) {
        self.active.retain(|s| alive(&s.handle));
    }

    /// Tracked sounds.
    pub fn iter(&self) -> impl Iterator<Item = &ChannelSound<H>> {
        self.active.iter()
    }

    /// Number of tracked sounds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// Whether no sound is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }
}

/// Normalizes a requested range (`0` / invalid = [`SOUND_RANGE_DEFAULT`]).
#[must_use]
pub fn effective_range(range: f32) -> f32 {
    if range.is_finite() && range > 1.0 {
        range
    } else {
        SOUND_RANGE_DEFAULT
    }
}

/// Distance gain of `S_SpatializeOrigin`: full volume inside `range * 0.064`, then linear falloff
/// reaching silence at `range * 1.064`.
#[must_use]
pub fn et_distance_gain(distance: f32, range: f32) -> f32 {
    let range = effective_range(range);
    let dist = distance - range * FULL_VOLUME_RANGE_FRACTION;
    if dist <= 0.0 {
        1.0
    } else {
        (1.0 - dist / range).clamp(0.0, 1.0)
    }
}

/// Firewheel distance attenuation reproducing [`et_distance_gain`] exactly (world units, so the
/// emitter must use a unit `SpatialScale`).
#[must_use]
pub fn et_distance_attenuation(range: f32) -> DistanceAttenuation {
    let range = effective_range(range);
    DistanceAttenuation {
        distance_model: DistanceModel::Linear,
        distance_gain_factor: 1.0,
        reference_distance: range * FULL_VOLUME_RANGE_FRACTION,
        max_distance: range * (1.0 + FULL_VOLUME_RANGE_FRACTION),
        distance_muffle_factor: 0.0,
        ..DistanceAttenuation::default()
    }
}

/// Spatial node using ET attenuation and full stereo separation (`S_SpatializeOrigin`).
#[must_use]
pub fn et_spatial_node(range: f32, volume: f32) -> SpatialBasicNode {
    let mut node = SpatialBasicNode {
        distance_attenuation: et_distance_attenuation(range),
        panning_threshold: 1.0,
        ..SpatialBasicNode::default()
    };
    node.set_volume_linear(volume.clamp(0.0, 1.0));
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of `S_SpatializeOrigin`'s distance term for a source straight ahead (`vec[1] = 0`).
    fn s_spatialize_origin(dist: f32, range: f32, master_vol: i32) -> i32 {
        let dist_fullvol = range * 0.064;
        let mut d = dist - dist_fullvol;
        if d < 0.0 {
            d = 0.0;
        } else {
            d /= range;
        }
        let scale = 1.0f32.sqrt() * (1.0 - d);
        ((master_vol as f32 * scale) as i32).max(0)
    }

    /// Firewheel `DistanceModel::Linear` evaluated with the given parameters.
    fn firewheel_linear(distance: f32, att: &DistanceAttenuation) -> f32 {
        if distance <= att.reference_distance {
            return 1.0;
        }
        (1.0 - att.distance_gain_factor * (distance - att.reference_distance)
            / (att.max_distance - att.reference_distance))
            .clamp(0.0, 1.0)
    }

    fn db(x: f32) -> f32 {
        20.0 * x.max(1e-9).log10()
    }

    #[test]
    fn attenuation_matches_s_spatialize_origin() {
        for range in [1250.0f32, 2000.0, 500.0] {
            let att = et_distance_attenuation(range);
            for frac in [0.0f32, 0.05, 0.25, 0.5, 0.75, 0.9] {
                let d = range * frac;
                let et = s_spatialize_origin(d, range, 127) as f32 / 127.0;
                let ours = et_distance_gain(d, range);
                let fw = firewheel_linear(d, &att);
                assert!((db(ours) - db(et)).abs() < 1.0, "range {range} frac {frac}");
                assert!((fw - ours).abs() < 1e-5, "range {range} frac {frac}");
            }
        }
        // Acceptance: gain at range * 0.5 within 1 dB of the ET formula (exactly 0.564).
        let g = et_distance_gain(625.0, 1250.0);
        assert!((g - 0.564).abs() < 1e-4);
        assert_eq!(et_distance_gain(10.0, 1250.0), 1.0);
        assert_eq!(et_distance_gain(5000.0, 1250.0), 0.0);
        assert_eq!(effective_range(0.0), SOUND_RANGE_DEFAULT);
    }

    #[test]
    fn same_entity_and_channel_replaces() {
        let mut slots = ChannelSlots::<u32>::default();
        let start = |slots: &mut ChannelSlots<u32>, ent, ch, flags, snd: &str, frame, h| {
            let r = slots.begin(ent, ch, flags, snd, frame);
            if let ChannelStart::Play { .. } = &r {
                slots.insert(ChannelSound {
                    entity_num: ent,
                    channel: ch,
                    flags,
                    sound: snd.to_owned(),
                    frame,
                    spatial: true,
                    handle: h,
                });
            }
            r
        };
        let w = SoundChannel::Weapon;
        assert_eq!(
            start(&mut slots, 3, w, SoundFlags::NONE, "a.wav", 1, 10),
            ChannelStart::Play { cut: vec![] }
        );
        // Second CHAN_WEAPON sound on the same entity stops the first.
        assert_eq!(
            start(&mut slots, 3, w, SoundFlags::NONE, "b.wav", 2, 11),
            ChannelStart::Play { cut: vec![10] }
        );
        // Other entity / other channel / CHAN_AUTO do not interfere.
        start(&mut slots, 4, w, SoundFlags::NONE, "b.wav", 2, 12);
        start(
            &mut slots,
            3,
            SoundChannel::Body,
            SoundFlags::NONE,
            "c.wav",
            2,
            13,
        );
        assert_eq!(
            start(
                &mut slots,
                3,
                SoundChannel::Auto,
                SoundFlags::NONE,
                "d.wav",
                3,
                14
            ),
            ChannelStart::Play { cut: vec![] }
        );
        assert_eq!(
            start(
                &mut slots,
                3,
                SoundChannel::Auto,
                SoundFlags::NONE,
                "e.wav",
                3,
                15
            ),
            ChannelStart::Play { cut: vec![] }
        );
        // Same sound twice in one frame on one entity is dropped.
        assert_eq!(
            slots.begin(3, SoundChannel::Auto, SoundFlags::NONE, "e.wav", 3),
            ChannelStart::Duplicate
        );
        assert_eq!(slots.len(), 5);
        let mut stopped = slots.stop_entity(3);
        stopped.sort_unstable();
        assert_eq!(stopped, vec![11, 13, 14, 15]);
    }

    #[test]
    fn cut_flags_follow_s_start_sound_ex() {
        assert!(new_sound_cuts(SoundFlags::NONE, SoundFlags::NONE));
        assert!(!new_sound_cuts(SoundFlags::NO_CUT, SoundFlags::NONE));
        assert!(new_sound_cuts(SoundFlags::NO_CUT, SoundFlags::CUTOFF_ALL));
        assert!(new_sound_cuts(SoundFlags::OK_TO_CUT, SoundFlags::NONE));
        assert!(!new_sound_cuts(SoundFlags::REQUEST_CUT, SoundFlags::NONE));
        assert!(new_sound_cuts(SoundFlags::REQUEST_CUT, SoundFlags::CUTOFF));
        assert_eq!(SoundChannel::from_i32(2), SoundChannel::Weapon);
        assert_eq!(
            SoundChannel::from_script_keyword("ANNOUNCER"),
            Some(SoundChannel::Announcer)
        );
    }
}
