//! Complete Wolfenstein: Enemy Territory weapon catalog (`WeaponId`, `WeaponDef`),
//! first-person viewmodel animation/recoil/spread state (`ViewModelState`), weapon selection,
//! and `.weap` asset overrides.

mod assets;
mod catalog;
mod selection;
#[cfg(test)]
mod tests;
mod viewmodel;

pub use assets::*;
pub use catalog::*;
pub use etgold_models::{MAX_WEAPON_SOUNDS, SoundSurface, W_MAX_SND_SURF};
pub use selection::*;
pub use viewmodel::*;
