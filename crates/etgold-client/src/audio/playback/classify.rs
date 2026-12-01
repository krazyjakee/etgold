//! Path-based classification of stock sound files: fallback channel, mixing bus and pitch
//! variation.

use crate::audio::buses::AudioBus;
use crate::audio::cache::normalize_sound_path_cow;
use crate::audio::channels::SoundChannel;

/// Gunshot playback-speed deviation (`1.0 ± 3%`, about half a semitone): enough to break up
/// automatic fire without changing a weapon's recognisable character.
pub(super) const GUNSHOT_PITCH_VARIATION: f64 = 0.03;
/// Footstep playback-speed deviation (`1.0 ± 5%`).
pub(super) const FOOTSTEP_PITCH_VARIATION: f64 = 0.05;
/// Explosion playback-speed deviation (`1.0 ± 5%`).
pub(super) const EXPLOSION_PITCH_VARIATION: f64 = 0.05;
/// Bullet impact / bounce playback-speed deviation (`1.0 ± 4%`).
pub(super) const IMPACT_PITCH_VARIATION: f64 = 0.04;

fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Player vocalisation file names (`CG_PainEvent`, death / drown / gasp cues).
fn is_vocal_file(file: &str) -> bool {
    ["pain", "death", "drown", "gasp", "gurp", "burn", "scream"]
        .iter()
        .any(|k| file.starts_with(k))
}

/// Fallback channel for a stock sound file when the cgame does not report one, following the
/// `trap_S_StartSound*` channels of ET:Legacy `cg_event.c`: footsteps on `CHAN_BODY`; landing,
/// water transitions, gibs, bullet impacts, helmet pings, overheat, grenade bounces,
/// explosions and medic calls on `CHAN_AUTO`; pain / death / drowning vocals on `CHAN_VOICE`;
/// other weapon sounds (fire, reload, switch) on `CHAN_WEAPON`.
#[must_use]
pub fn infer_channel(path: &str) -> SoundChannel {
    let p = normalize_sound_path_cow(path);
    let file = file_name(&p);
    if let Some(rest) = p.strip_prefix("sound/weapons/") {
        let world_fx = rest.starts_with("impact/")
            || ["bounce", "expl", "heat"].iter().any(|k| file.contains(k));
        if world_fx {
            SoundChannel::Auto
        } else {
            SoundChannel::Weapon
        }
    } else if p.starts_with("sound/player/footsteps/") {
        SoundChannel::Body
    } else if p.starts_with("sound/player/") && is_vocal_file(file) {
        SoundChannel::Voice
    } else {
        SoundChannel::Auto
    }
}

/// Random playback-speed deviation for highly repetitive one-shot SFX (gunshots, distant
/// fire, footsteps, explosions, bullet impacts, grenade bounces) so back-to-back repeats of
/// the same sample do not sound machine-identical. `None` keeps native pitch (speech, music,
/// UI, reloads, ambience).
#[must_use]
pub fn pitch_variation(path: &str) -> Option<f64> {
    let p = normalize_sound_path_cow(path);
    if p.starts_with("sound/player/footsteps/") {
        return Some(FOOTSTEP_PITCH_VARIATION);
    }
    let rest = p.strip_prefix("sound/weapons/")?;
    let file = file_name(rest);
    if file.contains("expl") {
        Some(EXPLOSION_PITCH_VARIATION)
    } else if rest.starts_with("impact/") || file.contains("bounce") {
        Some(IMPACT_PITCH_VARIATION)
    } else if file.contains("fire") || file.contains("_far") || file.contains("_silence") {
        Some(GUNSHOT_PITCH_VARIATION)
    } else {
        None
    }
}

/// Whether a sound file is speech: voice chats and medic calls (`sound/chat/`), HQ / announcer
/// voice-overs (`sound/vo/`, `sound/osp/`), and player vocals. Speech mixes on
/// [`AudioBus::Voice`] (`s_voiceVolume`); everything else stays on the effects bus.
#[must_use]
pub fn is_speech_sound(path: &str) -> bool {
    let p = normalize_sound_path_cow(path);
    p.starts_with("sound/chat/")
        || p.starts_with("sound/vo/")
        || p.starts_with("sound/osp/")
        || (p.starts_with("sound/player/")
            && !p.starts_with("sound/player/footsteps/")
            && is_vocal_file(file_name(&p)))
}

/// Mixing bus of a sound requested on the effects bus: `CHAN_ANNOUNCER` and speech
/// ([`is_speech_sound`]) mix on [`AudioBus::Voice`]; everything else — including world sounds
/// the cgame plays on `CHAN_VOICE` (`EV_GENERAL_SOUND`) and landing / water / gib cues — stays on
/// [`AudioBus::Effects`], so `s_voiceVolume` only scales speech. Other requested buses are kept.
pub(super) fn bus_for(channel: SoundChannel, file: &str, requested: AudioBus) -> AudioBus {
    if requested == AudioBus::Effects
        && (channel == SoundChannel::Announcer || is_speech_sound(file))
    {
        AudioBus::Voice
    } else {
        requested
    }
}
