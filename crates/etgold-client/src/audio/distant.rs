//! Far-field battle audio for both classic Protocol 84 / ET:Legacy servers (#229) and
//! `EtGoldNative` servers (#171): distant gunfire, heavy weapons, explosions, tank cannon, loud
//! world events, and far vehicle engines.
//!
//! - **Open-LOS / outdoor distant loud sounds (#229):** When a loud spatial sound arrives beyond
//!   close audible range (`SOUND_RANGE_DEFAULT` / ~1330 u cutoff), `audio/playback` checks
//!   outdoor / line-of-sight visibility against `MapCollision` and schedules a delayed distant
//!   version through [`DistantAudio`] rather than dropping it to silence — preferring existing
//!   `*_far.wav` / `flashEchoSound` clips and falling back to a lowpassed, distance-attenuated
//!   source sample, while deduplicating against stock stick echoes and Native `FarNoise` cues.
//! - **Native server far noise cues (#171):** Native servers also broadcast coarse far noise temp
//!   events (`etgold_net::far_noise`) for enemies and battles beyond the snapshot view distance
//!   and for running vehicles outside near-engine earshot.

mod model;
mod system;
#[cfg(test)]
mod tests;

pub use model::{
    DistantDedupKind, DistantShotEval, FAR_ENGINE_RANGE, FAR_EXPLOSION_RANGE, FAR_GUNFIRE_RANGE,
    LineOfSight, LoudSoundCategory, SPEED_OF_SOUND_UPS, SourceView, category_for_paired_echo,
    classify_loud_sound, covered_by_snapshot, evaluate_distant_sound, far_distance_gain,
    far_engine_gain, is_far_sample_path, is_paired_stock_echo, preferred_far_sample,
    probe_distant_los,
};
pub(crate) use system::{EXPLOSION_PRIORITY_BOOST, LocalDistantRequest};
pub use system::{DistantAudio, DistantEngineEmitter, update_distant_audio};
