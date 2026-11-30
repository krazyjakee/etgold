//! First-person weapon viewmodel (`CG_AddViewWeapon` / `CG_AddPlayerWeapon` with `ps`) driven by
//! `CGameRenderEvent::ViewModelUpdate`.
//!
//! The animated hands model (`handsModel`, frames from `weapon.cfg` and `ps->weapAnim`) is placed
//! at the view origin plus the cgame's bob / recoil `offset` and sway `angles_deg`; the gun hangs
//! on the hands' `tag_weapon`, the `weaponLink` parts on their hand tags and the flash model on
//! the gun's `tag_flash`.
//!
//! Depth handling (`RF_DEPTHHACK`): the whole rig is uniformly scaled toward the eye by
//! [`VIEWMODEL_DEPTH_SCALE`]. A perspective projection is invariant under scaling about the eye,
//! so the gun looks identical but lives within a few units of the camera, inside the player's
//! collision box, and can no longer intersect walls. The live camera's near plane is lowered to
//! [`LIVE_CAMERA_NEAR`] (`r_znear` 3 scaled the same way). This avoids a second `Camera3d`, which
//! would break the many single-camera queries (audio listener, PVS, fog, sky portal, overlays).

mod math;
mod rig;
mod sync;

#[cfg(test)]
mod tests;

pub use math::*;
pub use rig::{
    ViewModelAssetParams, ViewModelRig, first_person_brass_point, first_person_hand_tags,
    spawn_viewmodel_root,
};
pub use sync::{ViewModelScratch, sync_viewmodel_system};

/// Uniform scale toward the eye applied to the viewmodel (depth compression).
pub const VIEWMODEL_DEPTH_SCALE: f32 = 0.125;
/// Live camera near plane: ET's `r_znear` (3 units) under [`VIEWMODEL_DEPTH_SCALE`].
pub const LIVE_CAMERA_NEAR: f32 = 3.0 * VIEWMODEL_DEPTH_SCALE;

/// `PM_DEAD`.
const PM_DEAD: i32 = 3;
/// `PM_INTERMISSION`.
const PM_INTERMISSION: i32 = 5;
/// `PMF_RESPAWNED` (player has not released attack/jump since respawn).
const PMF_RESPAWNED: i32 = 0x0200;
/// `PMF_FOLLOW` (spectator following another player).
const PMF_FOLLOW: i32 = 0x1000;
/// `PMF_LIMBO`.
const PMF_LIMBO: i32 = 0x4000;
/// `WEAPON_RAISING`.
const WEAPON_RAISING: i32 = 1;
/// `WEAPON_DROPPING`.
const WEAPON_DROPPING: i32 = 3;
/// `WEAPON_DROPPING_TORELOAD`.
const WEAPON_DROPPING_TORELOAD: i32 = 4;
/// `WEAPON_FIRING`.
const WEAPON_FIRING: i32 = 7;
/// `WEAPON_RELOADING`.
const WEAPON_RELOADING: i32 = 9;
/// `WP_PANZERFAUST`.
const WP_PANZERFAUST: i32 = 5;
/// `WP_MEDIC_SYRINGE`.
const WP_MEDIC_SYRINGE: i32 = 11;
/// `WP_AMMO`.
const WP_AMMO: i32 = 12;
/// `WP_BINOCULARS`.
const WP_BINOCULARS: i32 = 20;
/// `WP_KAR98`.
const WP_KAR98: i32 = 23;
/// `WP_CARBINE`.
const WP_CARBINE: i32 = 24;
/// `WP_GARAND`.
const WP_GARAND: i32 = 25;
/// `WP_SATCHEL_DET`.
const WP_SATCHEL_DET: i32 = 28;
/// `WP_MOBILE_MG42` (muzzle flash / weapon defaults for Axis mounted tank MG42).
const WP_MOBILE_MG42: i32 = 30;
/// `WP_GPG40`.
const WP_GPG40: i32 = 37;
/// `WP_M7`.
const WP_M7: i32 = 38;
/// `WP_GARAND_SCOPE`.
const WP_GARAND_SCOPE: i32 = 40;
/// `WP_MOBILE_BROWNING` (muzzle flash / weapon defaults for Allied mounted tank Browning).
const WP_MOBILE_BROWNING: i32 = 49;
/// Maximum detonation range (Quake units) for `WP_SATCHEL_DET` (`cg_weapons.c:2114`).
pub const SATCHEL_DET_MAX_RANGE: f32 = 2000.0;
/// Default `cg_gunFovOffset` value (stock W:ET reference FOV).
const DEFAULT_GUN_FOV_OFFSET: i32 = 75;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank MG42 (`EF_MOUNTEDTANK`).
const MOUNTED_TANK_MG42_KEY: i32 = -100;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank Browning (`EF_MOUNTEDTANK`).
const MOUNTED_TANK_BROWNING_KEY: i32 = -101;
/// Tank `script_mover` `entityState_t::density` bit selecting the Allied Browning 30cal.
const TANK_BROWNING_DENSITY_BIT: i32 = 8;
/// Base view-space offset (`x` forward, `y` left, `z` up) of the first-person mounted tank MG.
const MOUNTED_TANK_MG_OFFSET: glam::Vec3 = glam::Vec3::new(12.0, 0.0, -7.5);
/// Recoil kick decay window (ms) for the mounted tank MG.
const MOUNTED_TANK_MG_RECOIL_MS: i32 = 85;
/// Fallback muzzle pose (ET model space) when a mounted MG model has no `tag_flash`.
const MOUNTED_TANK_FALLBACK_FLASH: glam::Vec3 = glam::Vec3::new(26.0, 0.0, 2.0);
