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

/// `SND_*` start flags controlling channel cut-off (`q_shared.h`, same bit values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SoundFlags(pub u8);

impl SoundFlags {
    /// `SND_NORMAL`: only a restart of the same sound on this channel cuts it.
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
    /// `SND_NO_ATTENUATION`: played without distance attenuation.
    pub const NO_ATTENUATION: Self = Self(1 << 5);

    /// Whether every bit of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }
}

/// Whether a sound already playing with `old` flags is stopped by a new sound with `new` flags
/// started on the same entity and channel: the cut loop of `S_Base_StartSoundEx` (applies to
/// `CHAN_AUTO` too). Unflagged (`SND_NORMAL`) sounds are not cut by a *different* sound; see
/// [`ChannelSlots::begin`] for the same-sound restart.
#[must_use]
pub const fn new_sound_cuts(old: SoundFlags, new: SoundFlags) -> bool {
    if new.contains(SoundFlags::CUTOFF_ALL) {
        return true;
    }
    if old.contains(SoundFlags::NO_CUT) {
        return false;
    }
    if old.contains(SoundFlags::OK_TO_CUT) {
        return true;
    }
    old.contains(SoundFlags::REQUEST_CUT) && new.contains(SoundFlags::CUTOFF)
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
    /// Decides whether a sound may start and removes the sounds it replaces
    /// (`S_Base_StartSoundEx`): the flag cut rules of [`new_sound_cuts`] on the same
    /// `(entity, channel)`, then the channel re-use rule — the *same* sound restarted on a
    /// non-auto channel replaces its previous instance unless that one is `SND_NOCUT`.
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
        self.active.retain(|s| {
            if s.entity_num != entity_num || s.channel != channel {
                return true;
            }
            let restarted = channel != SoundChannel::Auto
                && s.sound == sound
                && !s.flags.contains(SoundFlags::NO_CUT);
            let replaced = new_sound_cuts(s.flags, flags) || restarted;
            if replaced {
                cut.push(s.handle.clone());
            }
            !replaced
        });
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

/// Audible cutoff distance (world units) at which [`et_distance_gain`] reaches silence
/// (`effective_range(range) * (1.0 + FULL_VOLUME_RANGE_FRACTION)`).
#[inline]
#[must_use]
pub fn audible_cutoff_distance(range: f32) -> f32 {
    effective_range(range) * (1.0 + FULL_VOLUME_RANGE_FRACTION)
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
        max_distance: audible_cutoff_distance(range),
        distance_muffle_factor: 0.0,
        ..DistanceAttenuation::default()
    }
}

/// Lowpass cutoff (Hz) applied to a source directly behind the listener: a cheap stand-in for
/// head shadow / pinna filtering so front and back are distinguishable on stereo output.
pub const REAR_SHADOW_CUTOFF_HZ: f32 = 5_500.0;

/// Cutoff meaning "no muffling" for [`SpatialBasicNode::muffle_cutoff_hz`].
pub const NO_MUFFLE_CUTOFF_HZ: f32 = 20_480.0;

/// Head-shadow lowpass cutoff for a listener-local emitter offset (Bevy camera space, `-Z`
/// forward). Sources in front of or beside the listener are untouched; the cutoff slides
/// (log-frequency) toward [`REAR_SHADOW_CUTOFF_HZ`] as the source moves directly behind.
#[must_use]
pub fn rear_shadow_cutoff_hz(offset: [f32; 3]) -> f32 {
    let [x, y, z] = offset;
    let len = (x * x + y * y + z * z).sqrt();
    if !len.is_finite() || len < 1e-3 {
        return NO_MUFFLE_CUTOFF_HZ;
    }
    let behind = (z / len).clamp(0.0, 1.0);
    NO_MUFFLE_CUTOFF_HZ * (REAR_SHADOW_CUTOFF_HZ / NO_MUFFLE_CUTOFF_HZ).powf(behind)
}

/// Spatial node using ET attenuation and full stereo separation (`S_SpatializeOrigin`).
#[must_use]
pub fn et_spatial_node(range: f32, volume: f32) -> SpatialBasicNode {
    let mut node = SpatialBasicNode {
        distance_attenuation: et_distance_attenuation(range),
        panning_threshold: 1.0,
        ..SpatialBasicNode::default()
    };
    let clamped = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    node.set_volume_linear(clamped);
    node
}

/// Mild air-absorption muffling factor applied to spatial vehicle engine emitters so distant
/// tanks and trucks roll off high-frequency buzz into a deeper low-end rumble.
pub const VEHICLE_DISTANCE_MUFFLE_FACTOR: f32 = 0.35;

/// Minimum lowpass cutoff (Hz) reached at full audible range for distant vehicle engines.
/// Keeps far engines audible as a warm diesel rumble instead of Firewheel's 20 Hz default.
pub const VEHICLE_MAX_DISTANCE_MUFFLE_CUTOFF_HZ: f32 = 1_400.0;

/// Firewheel distance attenuation for exterior vehicle engines: matches ET linear falloff while
/// gently low-passing distant engines across the full audible range (`max_muffle_distance`).
#[must_use]
pub fn et_vehicle_distance_attenuation(range: f32) -> DistanceAttenuation {
    let base = et_distance_attenuation(range);
    DistanceAttenuation {
        distance_muffle_factor: VEHICLE_DISTANCE_MUFFLE_FACTOR,
        max_muffle_distance: base.max_distance,
        max_distance_muffle_cutoff_hz: VEHICLE_MAX_DISTANCE_MUFFLE_CUTOFF_HZ,
        ..base
    }
}

/// Firewheel distance attenuation for the vehicle the local listener is currently seated in:
/// full presence with zero distance rolloff or air-absorption muffling even in third-person
/// chase camera behind the hull.
#[must_use]
pub fn et_local_vehicle_distance_attenuation() -> DistanceAttenuation {
    DistanceAttenuation {
        distance_model: DistanceModel::Linear,
        distance_gain_factor: 0.0,
        reference_distance: SOUND_RANGE_DEFAULT,
        max_distance: SOUND_RANGE_DEFAULT * 2.0,
        distance_muffle_factor: 0.0,
        max_muffle_distance: SOUND_RANGE_DEFAULT * 2.0,
        max_distance_muffle_cutoff_hz: NO_MUFFLE_CUTOFF_HZ,
    }
}

/// Spatial node configured for continuous vehicle engine/mechanical emitters with custom
/// `panning_threshold` (narrowed for local/interior seats) and distance air-absorption.
#[must_use]
pub fn et_vehicle_spatial_node(
    range: f32,
    volume: f32,
    panning_threshold: f32,
    cutoff_hz: f32,
    is_local_vehicle: bool,
) -> SpatialBasicNode {
    let mut node = SpatialBasicNode {
        distance_attenuation: if is_local_vehicle {
            et_local_vehicle_distance_attenuation()
        } else {
            et_vehicle_distance_attenuation(range)
        },
        panning_threshold: if panning_threshold.is_finite() {
            panning_threshold.clamp(0.0, 1.0)
        } else {
            1.0
        },
        muffle_cutoff_hz: if cutoff_hz.is_finite() {
            cutoff_hz.clamp(120.0, NO_MUFFLE_CUTOFF_HZ)
        } else {
            NO_MUFFLE_CUTOFF_HZ
        },
        ..SpatialBasicNode::default()
    };
    let clamped = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    node.set_volume_linear(clamped);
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
    fn rear_shadow_only_muffles_sources_behind() {
        let front = rear_shadow_cutoff_hz([0.0, 0.0, -100.0]);
        let side = rear_shadow_cutoff_hz([100.0, 0.0, 0.0]);
        let back = rear_shadow_cutoff_hz([0.0, 0.0, 100.0]);
        let back_diag = rear_shadow_cutoff_hz([100.0, 0.0, 100.0]);
        assert!((front - NO_MUFFLE_CUTOFF_HZ).abs() < 1.0);
        assert!((side - NO_MUFFLE_CUTOFF_HZ).abs() < 1.0);
        assert!((back - REAR_SHADOW_CUTOFF_HZ).abs() < 1.0);
        assert!(back_diag < NO_MUFFLE_CUTOFF_HZ && back_diag > REAR_SHADOW_CUTOFF_HZ);
        assert_eq!(rear_shadow_cutoff_hz([0.0; 3]), NO_MUFFLE_CUTOFF_HZ);
        assert_eq!(
            rear_shadow_cutoff_hz([f32::NAN, 0.0, 1.0]),
            NO_MUFFLE_CUTOFF_HZ
        );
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

    fn start(
        slots: &mut ChannelSlots<u32>,
        ent: i32,
        ch: SoundChannel,
        flags: SoundFlags,
        snd: &str,
        frame: u64,
        h: u32,
    ) -> ChannelStart<u32> {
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
    }

    #[test]
    fn channel_slots_follow_s_base_start_sound_ex() {
        let mut slots = ChannelSlots::<u32>::default();
        let w = SoundChannel::Weapon;
        let n = SoundFlags::NONE;
        assert_eq!(
            start(&mut slots, 3, w, n, "a.wav", 1, 10),
            ChannelStart::Play { cut: vec![] }
        );
        // SND_NORMAL: a different sound on the same slot does not cut the first...
        assert_eq!(
            start(&mut slots, 3, w, n, "b.wav", 2, 11),
            ChannelStart::Play { cut: vec![] }
        );
        // ...but restarting the same sound re-uses (replaces) its channel.
        assert_eq!(
            start(&mut slots, 3, w, n, "a.wav", 3, 12),
            ChannelStart::Play { cut: vec![10] }
        );
        // SND_OKTOCUT sounds are cut by any following sound on the channel, even CHAN_AUTO.
        let a = SoundChannel::Auto;
        start(&mut slots, 4, a, SoundFlags::OK_TO_CUT, "fall.wav", 3, 20);
        assert_eq!(
            start(&mut slots, 4, a, n, "other.wav", 4, 21),
            ChannelStart::Play { cut: vec![20] }
        );
        // CHAN_AUTO never re-uses: the same sound twice (other frames) overlaps.
        assert_eq!(
            start(&mut slots, 4, a, n, "other.wav", 5, 22),
            ChannelStart::Play { cut: vec![] }
        );
        // Same sound twice in one frame on one entity is dropped.
        assert_eq!(
            slots.begin(4, a, n, "other.wav", 5),
            ChannelStart::Duplicate
        );
        // SND_NOCUT survives restarts; SND_CUTOFF_ALL (EV_FIRE_WEAPON reload kill) clears all.
        start(&mut slots, 5, w, SoundFlags::NO_CUT, "echo.wav", 1, 30);
        assert_eq!(
            start(&mut slots, 5, w, n, "echo.wav", 2, 31),
            ChannelStart::Play { cut: vec![] }
        );
        let ChannelStart::Play { mut cut } = slots.begin(5, w, SoundFlags::CUTOFF_ALL, "", 3)
        else {
            panic!("cutoff-all must play");
        };
        cut.sort_unstable();
        assert_eq!(cut, vec![30, 31]);
        // SND_REQUESTCUT is cut only by SND_CUTOFF.
        start(
            &mut slots,
            6,
            w,
            SoundFlags::REQUEST_CUT,
            "reload.wav",
            1,
            40,
        );
        assert_eq!(
            start(&mut slots, 6, w, n, "x.wav", 2, 41),
            ChannelStart::Play { cut: vec![] }
        );
        assert_eq!(
            start(&mut slots, 6, w, SoundFlags::CUTOFF, "y.wav", 3, 42),
            ChannelStart::Play { cut: vec![40] }
        );
        let mut stopped = slots.stop_entity(3);
        stopped.sort_unstable();
        assert_eq!(stopped, vec![11, 12]);
    }

    #[test]
    fn cut_flags_follow_s_start_sound_ex() {
        assert!(!new_sound_cuts(SoundFlags::NONE, SoundFlags::NONE));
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
