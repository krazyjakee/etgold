//! First-person weapon viewmodel (`CG_AddViewWeapon` / `CG_AddPlayerWeapon` with `ps`) driven by
//! `CGameRenderEvent::ViewModelUpdate`.
//!
//! The animated hands model (`handsModel`, frames from `weapon.cfg` and `ps->weapAnim`) is placed
//! at the view origin plus the cgame's bob / recoil `offset` and sway `angles_deg`; the gun hangs
//! on the hands' `tag_weapon`, the `weaponLink` parts on their hand tags and the flash model on
//! the gun's `tag_flash`.
//!
//! Depth handling (`RF_DEPTHHACK`): the whole rig is uniformly scaled toward the eye by
//! `VIEWMODEL_DEPTH_SCALE`. A perspective projection is invariant under scaling about the eye,
//! so the gun looks identical within a few units of the camera. While leaning, the rifle can
//! compress further to clear nearby walls. The live camera's near plane is lowered to
//! [`LIVE_CAMERA_NEAR`] (`r_znear` 3 scaled the same way). This avoids a second `Camera3d`, which
//! would break the many single-camera queries (audio listener, PVS, fog, sky portal, overlays).

mod assets;
mod pose;
mod rig;
mod sync;
#[cfg(test)]
mod tests;

pub(crate) use assets::{ET_CAMERA_NEAR, VIEWMODEL_DEPTH_SCALE};
pub use assets::{LIVE_CAMERA_NEAR, ViewModelRig, ViewModelScratch};
pub use pose::{flash_scale, flash_scale_with_old, is_set_mortar, mounted_tank_uses_browning};
pub use sync::sync_viewmodel_system;
