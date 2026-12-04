//! Far-field battle audio for `EtGoldNative` servers (#171): distant gunfire, explosions, tank
//! cannon and vehicle engines heard across a large `.egw` world.
//!
//! The native interest manager omits occluded enemies and anything past the view distance from
//! the snapshot, and stock ET only plays echo / far clips a few thousand units out, so a big
//! battle used to fall silent a short walk away. Native servers broadcast coarse far noise cues
//! (`etgold_net::far_noise`): this module plays each as the stock `*_far.wav` variant, lowpassed
//! by air absorption (and further when the source is hidden from us), delayed by the speed of
//! sound, with a gentle inverse-distance rolloff out to many thousand units. Running vehicles get
//! a far engine loop that takes over as the near loop (`vehicle_engine`) fades out.
//!
//! Sounds the normal snapshot path already plays (a visible shooter within the stock echo
//! distance, a blast within the stock far-explosion distance) are never doubled. Stock servers
//! never send far noise cues, so this stays idle there.

mod model;
mod system;
#[cfg(test)]
mod tests;

pub use model::{
    FAR_ENGINE_RANGE, FAR_EXPLOSION_RANGE, FAR_GUNFIRE_RANGE, SPEED_OF_SOUND_UPS, SourceView,
    covered_by_snapshot, far_distance_gain, far_engine_gain,
};
pub use system::{DistantAudio, DistantEngineEmitter, update_distant_audio};
