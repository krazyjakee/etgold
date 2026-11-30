//! Wolfenstein: Enemy Territory entity event decoding (`entity_event_t`), means-of-death
//! (`MeansOfDeath`), and stateful deduplicated dispatch (`EventDispatcher`) into typed
//! [`CGameOutput`](crate::engine_api::CGameOutput) commands.
//!
//! The [`EntityEvent`] and [`MeansOfDeath`] tables are generated from ET:Legacy
//! `src/game/bg_public.h` (`etlegacy/etlegacy@9a1318e`) and pinned by the golden test
//! `tests/reference_tables.rs` against a vendored dump of that header.
//!
//! ETGold's internal event numbering is ET:Legacy's, plus the vanilla W:ET 2.60b events
//! ET:Legacy no longer defines: at the slots ET:Legacy kept for them (`EV_DEATH1 = 65`, ...)
//! and, for `EV_JUMP` / `EV_VENOM` (dropped without a slot), past ET:Legacy's
//! `EV_MAX_EVENTS` ([`etgold_physics::GameProfile::event_from_wire`]).
//! [`crate::normalize_snapshot`] converts a vanilla server's events to it on ingest, so the
//! [`EventDispatcher`] the cgame runs only ever sees internal numbers.

mod dispatch;
mod muzzle;
mod sounds;
mod target_fx;
#[cfg(test)]
mod tests;
mod types;

pub use dispatch::EventDispatcher;
pub use sounds::{GAMESOUND_MAX, bg_surface_for_footstep, game_sound, sound_surface_from_flags};
pub use target_fx::{DebrisMaterial, decode_byte_dir};
pub use types::{
    ET_EVENTS_ETMAIN, ET_EVENTS_LEGACY, EV_EVENT_BITS, EV_EVENT_MASK, EV_MAX_EVENTS_ETMAIN,
    EV_MAX_EVENTS_LEGACY, EntityEvent, EventContext, MAX_PREDICTED_EVENTS, MeansOfDeath,
    PlayerEventRecord, PlayerEventWindow, check_playerstate_events, et_events_base,
};
