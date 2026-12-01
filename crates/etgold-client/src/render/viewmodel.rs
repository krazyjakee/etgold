//! First-person weapon viewmodel (`CG_AddViewWeapon` / `CG_AddPlayerWeapon` with `ps`) driven by
//! `CGameRenderEvent::ViewModelUpdate` (#109).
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

use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::{CGameModule, CGameRenderEvent};
use etgold_models::weap::weap_anim;
use etgold_models::{
    Md3Model, SkinMapping, TagPose, WeapLerpFrame, WeaponAnimation, angles_to_axis, part_frame,
};
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, WEAPON_TYPE_GRENADE, WEAPON_TYPE_MELEE, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR,
    WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED,
    WEAPON_TYPE_SET, WEAPON_TYPE_SYRINGUE, WP_SATCHEL,
};
use etgold_physics::{PERS_HWEAPON_USE, PERS_TEAM, weapon_entry};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource};
use super::lighting::{lightgrid_et_tint, sample_viewmodel_lightgrid_et};
use super::material::{LightgridVariantKey, Q3EnhancedMaterial, Q3MaterialAnimations};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, evaluated_mesh_to_bevy_mesh,
    md3_parts_q3, md3_parts_q3_custom, model_material_q3, tag_model_deform_entity,
    tag_pose_to_bevy, update_bevy_mesh_positions_normals_in_place,
};
use super::presets::RenderSettings;
use super::weapons::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_PRONE_MOVING, EF_ZOOMING, EjectBrassFunc,
    FirstPersonBrass, MUZZLE_FLASH_TIME_MS, MuzzleAnchors, WeaponAssetCache, WeaponAssets,
    entity_fired_this_frame, et_anchor_to_bevy, held_ammo_custom_shader, select_team_skin,
    syringe_custom_shader, third_person_skin, weapon_draws_muzzle_flash_model,
};
use super::{TextureCache, et_to_bevy_pos};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::FirstPersonViewModel;
use crate::ui::CvarStore;

/// Uniform scale toward the eye applied to the viewmodel (depth compression).
pub const VIEWMODEL_DEPTH_SCALE: f32 = 0.125;
/// Live camera near plane: ET's `r_znear` (3 units) under [`VIEWMODEL_DEPTH_SCALE`].
pub const LIVE_CAMERA_NEAR: f32 = 3.0 * VIEWMODEL_DEPTH_SCALE;

/// `TEAM_SPECTATOR`.
const TEAM_SPECTATOR: i32 = 3;
/// `TEAM_AXIS`.
const TEAM_AXIS: i32 = 1;
/// `TEAM_ALLIES`.
const TEAM_ALLIES: i32 = 2;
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
/// `EF_DEAD`.
const EF_DEAD: i32 = 0x0000_0001;
/// `EF_FIRING`.
const EF_FIRING: i32 = 0x0000_0080;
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
/// `PW_OPS_DISGUISED`.
const PW_OPS_DISGUISED: usize = 7;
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
/// Maximum detonation range (Quake units) for `WP_SATCHEL_DET` (`cg_weapons.c:2114`, #394).
pub const SATCHEL_DET_MAX_RANGE: f32 = 2000.0;
/// Default `cg_gunFovOffset` value (stock W:ET reference FOV, #403).
const DEFAULT_GUN_FOV_OFFSET: i32 = 75;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank MG42 (`EF_MOUNTEDTANK`).
const MOUNTED_TANK_MG42_KEY: i32 = -100;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank Browning (`EF_MOUNTEDTANK`).
const MOUNTED_TANK_BROWNING_KEY: i32 = -101;
/// Tank `script_mover` `entityState_t::density` bit selecting the Allied Browning 30cal.
const TANK_BROWNING_DENSITY_BIT: i32 = 8;
/// Base view-space offset (`x` forward, `y` left, `z` up) of the first-person mounted tank MG
/// (`CG_AddViewWeapon`, `cg_weapons.c:2884-2895`: `gunoff[0] = 20`, `-10 * viewaxis[1]`,
/// `-8 * viewaxis[2]`).
const MOUNTED_TANK_MG_OFFSET: glam::Vec3 = glam::Vec3::new(20.0, -10.0, -8.0);
/// Recoil kick decay window (ms) for the mounted tank MG.
const MOUNTED_TANK_MG_RECOIL_MS: i32 = 85;
/// Fallback muzzle pose (ET model space) when a mounted MG model has no `tag_flash`
/// (`v_mg42.md3`'s `tag_flash`).
const MOUNTED_TANK_FALLBACK_FLASH: glam::Vec3 = glam::Vec3::new(70.3, 1.1, -9.6);
/// `VectorMA(flash.origin, 22, flash.axis[0], flash.origin)`: the first-person mounted tank MG
/// flash sits 22 units past the gun's `tag_flash` (`cg_weapons.c:2925`).
const MOUNTED_TANK_FLASH_FORWARD: f32 = 22.0;
/// `CG_Scale(&flash, 0.6)`: first-person mounted tank MG flash scale (`cg_weapons.c:2928`).
const MOUNTED_TANK_FLASH_SCALE: f32 = 0.6;

/// Team whose gun / sleeve skins the first-person weapon wears (`CG_AddPlayerWeapon`): the
/// player's team, flipped while disguised (`PW_OPS_DISGUISED`), except for the satchel.
#[must_use]
pub fn viewmodel_skin_team(team: i32, weapon: i32, powerups: &[i32]) -> i32 {
    let disguised = powerups.get(PW_OPS_DISGUISED).is_some_and(|p| *p != 0);
    match team {
        TEAM_AXIS if disguised && weapon != WP_SATCHEL => TEAM_ALLIES,
        TEAM_ALLIES if disguised && weapon != WP_SATCHEL => TEAM_AXIS,
        _ => team,
    }
}

/// First-person `modModel` attachments of `weapon` on gun tags (`CG_AddPlayerWeapon` "add the
/// scope model to the rifle"): scopable / scoped rifles carry `modModels[0]` on `tag_scope`
/// (`tag_scope2` on the Garand) and `modModels[1]` (silencer) on `tag_flash`.
#[must_use]
pub fn mod_model_attachments(weapon: i32) -> [(usize, &'static str); 2] {
    let garand = matches!(weapon, 25 | 40);
    [
        (0, if garand { "tag_scope2" } else { "tag_scope" }),
        (1, "tag_flash"),
    ]
}

/// Whether `weapon` is a scopable or scoped rifle (`WEAPON_TYPE_RIFLE | SCOPABLE / SCOPED`).
#[must_use]
pub fn carries_scope_mods(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & WEAPON_TYPE_RIFLE != 0 && kind & (WEAPON_TYPE_SCOPABLE | WEAPON_TYPE_SCOPED) != 0
}

/// Whether `weapon` carries a first-person rifle grenade (`modModels[0]` on `WP_KAR98` /
/// `WP_CARBINE` / `WP_GPG40` / `WP_M7`).
#[must_use]
pub const fn carries_rifle_grenade_mod(weapon: i32) -> bool {
    matches!(weapon, WP_KAR98 | WP_CARBINE | WP_GPG40 | WP_M7)
}

/// First-person rifle grenade attachment state (`cg_weapons.c:2249-2326`, #389).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RifleGrenadeAttachment {
    /// Hidden (no rifle-grenade ammo, respawned, non-visible anim, or empty launcher dropping).
    Hidden,
    /// Attached to the animated hands' `tag_scope` during `WEAP_ALTSWITCHFROM` / `WEAP_ALTSWITCHTO`.
    HandsScope {
        /// Whether Carbine / M7 `WEAP_ALTSWITCHTO` carried-over frames should be clamped to
        /// `WEAP_IDLE2.firstFrame` so detachment starts at the muzzle.
        clamp_detach_frames: bool,
    },
    /// Attached to the gun's `tag_flash` with muzzle-space offset `[forward, left, up]`.
    GunMuzzle { offset: glam::Vec3 },
}

/// Selects rifle-grenade visibility and attachment (`tag_scope` vs gun `tag_flash`) from ammo,
/// switch state, respawn flag, and weapon animation (`cg_weapons.c:2249-2326`, #389).
#[must_use]
pub fn rifle_grenade_attachment(
    weapon: i32,
    anim: usize,
    ps: &etgold_net::PlayerState,
    snap_ps: &etgold_net::PlayerState,
) -> RifleGrenadeAttachment {
    if !carries_rifle_grenade_mod(weapon) {
        return RifleGrenadeAttachment::Hidden;
    }
    let gpg40_ammo = weapon_entry(WP_GPG40).ammo_index.max(0) as usize;
    let m7_ammo = weapon_entry(WP_M7).ammo_index.max(0) as usize;
    let has_any_ammo = snap_ps.ammo.get(gpg40_ammo).copied().unwrap_or(0) != 0
        || snap_ps.ammo.get(m7_ammo).copied().unwrap_or(0) != 0
        || snap_ps.ammoclip.get(gpg40_ammo).copied().unwrap_or(0) != 0
        || snap_ps.ammoclip.get(m7_ammo).copied().unwrap_or(0) != 0;
    if !has_any_ammo {
        return RifleGrenadeAttachment::Hidden;
    }
    let is_attach_detach = matches!(anim, weap_anim::ALTSWITCHFROM | weap_anim::ALTSWITCHTO);
    let is_riflenade = weapon_entry(weapon).kind & WEAPON_TYPE_RIFLENADE != 0;
    let is_loaded_pose = is_riflenade
        && matches!(
            anim,
            weap_anim::IDLE1 | weap_anim::IDLE2 | weap_anim::RAISE | weap_anim::DROP
        );
    if !is_attach_detach && !is_loaded_pose {
        return RifleGrenadeAttachment::Hidden;
    }
    if (is_attach_detach && weapon != ps.next_weapon) || (ps.pm_flags & PMF_RESPAWNED != 0) {
        return RifleGrenadeAttachment::Hidden;
    }
    let clip_idx = weapon_entry(weapon).clip_index.max(0) as usize;
    let dropping = matches!(ps.weaponstate, WEAPON_DROPPING | WEAPON_DROPPING_TORELOAD);
    if dropping && ps.ammoclip.get(clip_idx).copied().unwrap_or(0) == 0 {
        return RifleGrenadeAttachment::Hidden;
    }
    if is_attach_detach {
        let clamp_detach_frames =
            matches!(weapon, WP_CARBINE | WP_M7) && anim == weap_anim::ALTSWITCHTO;
        RifleGrenadeAttachment::HandsScope {
            clamp_detach_frames,
        }
    } else {
        let offset = if weapon == WP_GPG40 {
            glam::Vec3::new(-0.63, 0.06, -0.74)
        } else {
            glam::Vec3::new(14.06, 0.31, 0.91)
        };
        RifleGrenadeAttachment::GunMuzzle { offset }
    }
}

/// Replaces carried-over Carbine / M7 frames outside `WEAP_ALTSWITCHTO` with
/// `WEAP_IDLE2.first_frame` so rifle-grenade detachment starts at the muzzle (`cg_weapons.c:2279-2298`).
#[must_use]
pub fn clamp_rifle_grenade_detach_frames(
    anims: &[WeaponAnimation],
    old: usize,
    cur: usize,
) -> (usize, usize) {
    let (Some(detach), Some(idle2)) = (
        anims.get(weap_anim::ALTSWITCHTO),
        anims.get(weap_anim::IDLE2),
    ) else {
        return (old, cur);
    };
    let end = detach.first_frame.saturating_add(detach.num_frames);
    let clamp = |f: usize| {
        if f < detach.first_frame || f >= end {
            idle2.first_frame
        } else {
            f
        }
    };
    (clamp(old), clamp(cur))
}

/// Composes a loaded rifle grenade onto the gun's `tag_flash` with muzzle-space `offset`
/// (`cg_weapons.c:2320-2323`).
#[must_use]
pub fn rifle_grenade_muzzle_pose(
    gun_local: TagPose,
    flash_tag: TagPose,
    offset: glam::Vec3,
) -> TagPose {
    let muzzle = gun_local.compose(&flash_tag);
    TagPose {
        origin: muzzle.origin + muzzle.axis * offset,
        axis: muzzle.axis,
    }
}

/// Computes `(in_range, needle_yaw_deg)` for `WP_SATCHEL_DET` (`cg_weapons.c:2105-2147`, #394).
///
/// Within `2000u`, `in_range` is `true` and the dial needle sweeps continuously from `-30°` at
/// `0u` to `+30°` at `2000u` proportional to `range^2 / 2000^2`. Beyond `2000u` or with no
/// planted satchel, `in_range` is `false` and the needle pegs at `+30°`.
#[must_use]
pub fn satchel_det_indicator(
    satchel_origin: Option<glam::Vec3>,
    player_origin: glam::Vec3,
) -> (bool, f32) {
    const MAX_SQ: f32 = SATCHEL_DET_MAX_RANGE * SATCHEL_DET_MAX_RANGE;
    let range_sq = satchel_origin.map_or((SATCHEL_DET_MAX_RANGE + 1.0).powi(2), |s| {
        s.distance_squared(player_origin)
    });
    if range_sq <= MAX_SQ {
        (true, -30.0 + 60.0 * (range_sq / MAX_SQ))
    } else {
        (false, 30.0)
    }
}

/// Normalizes an angle in degrees to `(-180, 180]` (`AngleNormalize180`).
#[must_use]
pub fn angle_normalize_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let a = deg.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Whether `weapon` is a deployed `WEAPON_TYPE_SET` weapon (mortar or bipod MG).
#[must_use]
pub fn is_set_weapon(weapon: i32) -> bool {
    weapon_entry(weapon).kind & WEAPON_TYPE_SET != 0
}

/// Whether `weapon` is a deployed mortar (`WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET`).
#[must_use]
pub fn is_set_mortar(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & (WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) == (WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
}

/// Whether `weapon` is a deployed bipod MG (`WEAPON_TYPE_MG | WEAPON_TYPE_SET`).
#[must_use]
pub fn is_set_mg(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & (WEAPON_TYPE_MG | WEAPON_TYPE_SET) == (WEAPON_TYPE_MG | WEAPON_TYPE_SET)
}

/// Resolves `mountedWeaponAngles` for a deployed `WEAPON_TYPE_SET` weapon (`cg_weapons.c:1724-1744`,
/// #400): local play reads `pmext.mounted_weapon_angles`, while spectating initializes once from
/// `snap.viewangles` (mod 360) upon entering a set weapon and clears when leaving.
pub fn resolve_mounted_weapon_angles(
    spectated_cache: &mut Option<(i32, glam::Vec3)>,
    spectating: bool,
    client_num: i32,
    weapon: i32,
    local_mounted: glam::Vec3,
    snap_viewangles: glam::Vec3,
) -> Option<glam::Vec3> {
    if !is_set_weapon(weapon) {
        *spectated_cache = None;
        return None;
    }
    if spectating {
        if let Some((cached_client, angles)) = *spectated_cache
            && cached_client == client_num
        {
            return Some(angles);
        }
        let angles = glam::Vec3::new(
            (360.0 + snap_viewangles.x).rem_euclid(360.0),
            (360.0 + snap_viewangles.y).rem_euclid(360.0),
            0.0,
        );
        *spectated_cache = Some((client_num, angles));
        Some(angles)
    } else {
        *spectated_cache = None;
        Some(local_mounted)
    }
}

/// Applies `CG_AddPlayerWeapon` counter-pitch/yaw to the gun on `tag_weapon` for deployed set
/// weapons (`cg_weapons.c:1747-1769`, #400).
#[must_use]
pub fn set_weapon_gun_pose(tag_weapon: TagPose, weapon: i32, delta_pitch: f32) -> TagPose {
    let rot_angles = if is_set_mortar(weapon) {
        glam::Vec3::new(-0.4 * delta_pitch, 0.0, 0.0)
    } else if is_set_mg(weapon) {
        glam::Vec3::new(-0.75 * delta_pitch, -0.075 * delta_pitch, 0.0)
    } else {
        return tag_weapon;
    };
    tag_weapon.compose(&TagPose {
        origin: glam::Vec3::ZERO,
        axis: angles_to_axis(rot_angles),
    })
}

/// Applies deployed mortar / bipod MG articulation to a first-person `weaponLink` part in
/// hand-local space (`cg_weapons.c:1950-1970`, `2052-2068`, #400).
#[must_use]
pub fn set_weapon_part_pose(
    tag: TagPose,
    weapon: i32,
    part_index: usize,
    delta_pitch: f32,
    delta_yaw: f32,
    hand_axis: glam::Mat3,
    view_axis: glam::Mat3,
) -> TagPose {
    if is_set_mortar(weapon) {
        match part_index {
            // `W_PART_1` / `W_PART_2`: counter-pitch and shift along `viewaxis[0]`.
            0 | 1 => {
                let pitch = -0.4 * delta_pitch;
                let mut pose = tag.compose(&TagPose {
                    origin: glam::Vec3::ZERO,
                    axis: angles_to_axis(glam::Vec3::new(pitch, 0.0, 0.0)),
                });
                let world_delta = view_axis.x_axis * (0.5 * pitch);
                pose.origin += hand_axis.transpose() * world_delta;
                pose
            }
            // `W_PART_3`: roll by `0.8 * deltaYaw`.
            2 => tag.compose(&TagPose {
                origin: glam::Vec3::ZERO,
                axis: angles_to_axis(glam::Vec3::new(0.0, 0.0, 0.8 * delta_yaw)),
            }),
            _ => tag,
        }
    } else if is_set_mg(weapon) && matches!(part_index, 1..=4) {
        // Deployed MG tripod `W_PART_2..=W_PART_5`: realign along `viewaxis[2]`.
        let world_delta = view_axis.z_axis * (0.6 * delta_pitch);
        TagPose {
            origin: tag.origin + hand_axis.transpose() * world_delta,
            axis: tag.axis,
        }
    } else {
        tag
    }
}

/// Stock `fovOffset` (`cg_weapons.c:2862-2869`, #403): drops the gun lower at higher `cg_fov`.
/// When `gun_fov_offset_cvar == 0` (ET:Legacy dynamic mode), uses `90` as reference FOV;
/// otherwise uses `gun_fov_offset_cvar` (stock default `75`).
#[must_use]
pub fn gun_fov_z_offset(effective_fov: f32, gun_fov_offset_cvar: i32) -> f32 {
    if !effective_fov.is_finite() || effective_fov < 75.0 {
        return 0.0;
    }
    let reference = if gun_fov_offset_cvar != 0 {
        gun_fov_offset_cvar as f32
    } else {
        90.0
    };
    -0.2 * (effective_fov - reference)
}

/// ET:Legacy dynamic gun FOV shift (`CG_ApplyETLDynamicGunFovOffset` / `CG_ApplyViewWeaponShift`,
/// `cg_weapons.c:2682-2752`, #403), applied when `cg_gunFovOffset == 0`.
///
/// `.weap` `dynFov90` / `dynFov120` store `[up, forward, right]` shifts; `hand_axis` columns are
/// `(forward, left, up)` so `right = -hand_axis.y_axis`.
#[must_use]
pub fn etl_dynamic_gun_fov_shift(
    effective_fov: f32,
    dyn_fov_90: Option<[f32; 3]>,
    dyn_fov_120: Option<[f32; 3]>,
    hand_axis: glam::Mat3,
) -> glam::Vec3 {
    let forward = hand_axis.x_axis;
    let right = -hand_axis.y_axis;
    let up = hand_axis.z_axis;
    let s90 = dyn_fov_90.unwrap_or([0.0; 3]);
    if s90[0] == 0.0 && s90[1] == 0.0 && s90[2] == 0.0 {
        return up * -3.0;
    }
    let s120 = dyn_fov_120.unwrap_or([0.0; 3]);
    let fov = if effective_fov.is_finite() {
        effective_fov
    } else {
        90.0
    };
    let fov_int = fov as i32;
    let [u, f, r] = if fov_int == 120 {
        s120
    } else if fov_int == 90 {
        s90
    } else {
        let clamped = fov.max(90.0);
        let factor = (120.0 - clamped) / 30.0;
        [
            s120[0] - factor * (s120[0] - s90[0]),
            s120[1] - factor * (s120[1] - s90[1]),
            s120[2] - factor * (s120[2] - s90[2]),
        ]
    };
    up * u + forward * f + right * r
}

/// Tracks prone-crawl (`EF_PRONE_MOVING`) 200 ms retraction/extension factor (`cg_weapons.c:1223-1246`,
/// #403).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProneCrawlTracker {
    /// Not crawling and fully extended.
    #[default]
    Idle,
    /// Crawling since `start_ms` (`factor` ramps `0 -> 1` over 200 ms).
    Retracting { start_ms: i32 },
    /// Stopped crawling at `stop_ms` (`factor` ramps `1 -> 0` over 200 ms).
    Extending { stop_ms: i32 },
}

impl ProneCrawlTracker {
    /// Updates state for `(prone_moving, now_ms)` and returns the retraction factor in `0.0..=1.0`.
    pub fn update(&mut self, prone_moving: bool, now_ms: i32) -> f32 {
        if prone_moving {
            let start_ms = match *self {
                Self::Retracting { start_ms } => start_ms,
                Self::Idle | Self::Extending { .. } => {
                    *self = Self::Retracting { start_ms: now_ms };
                    now_ms
                }
            };
            let elapsed = now_ms.wrapping_sub(start_ms);
            if elapsed <= 0 {
                0.0
            } else if elapsed > 200 {
                1.0
            } else {
                elapsed as f32 / 200.0
            }
        } else {
            match *self {
                Self::Idle => 0.0,
                Self::Retracting { .. } => {
                    *self = Self::Extending { stop_ms: now_ms };
                    1.0
                }
                Self::Extending { stop_ms } => {
                    let elapsed = now_ms.wrapping_sub(stop_ms);
                    if elapsed <= 0 {
                        1.0
                    } else if elapsed < 200 {
                        1.0 - (elapsed as f32 / 200.0)
                    } else {
                        *self = Self::Idle;
                        0.0
                    }
                }
            }
        }
    }
}

/// View-space prone-crawl retraction offset `[forward, left, up]` (`cg_weapons.c:1231-1232`).
#[must_use]
pub fn prone_crawl_retraction_offset(factor: f32) -> glam::Vec3 {
    let f = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        0.0
    };
    glam::Vec3::new(-20.0 * f, 3.0 * f, 0.0)
}

/// Applies `CG_CalculateWeaponPosition` lean counter-roll, downward pitch, and peek shift
/// (`cg_weapons.c:1248-1265`, stock `myfrac` divisors, #403).
pub fn apply_lean_weapon_adjust(
    origin: &mut glam::Vec3,
    angles: &mut glam::Vec3,
    view_angles: glam::Vec3,
    leanf: f32,
    weapon: i32,
) {
    if leanf == 0.0 || !leanf.is_finite() {
        return;
    }
    let roll_div = match weapon {
        6 | WP_KAR98 | WP_CARBINE | 31 | WP_GPG40 | WP_M7 => 2.0,
        WP_GARAND => 3.0,
        _ => 1.0,
    };
    angles.z -= leanf / (roll_div * 2.0);
    let weapon_right = -angles_to_axis(*angles).y_axis;
    *origin += weapon_right * angles.z;

    angles.x += leanf.abs() / 2.0;

    let view_right = -angles_to_axis(view_angles).y_axis;
    *origin += view_right * (-leanf / 4.0);
}

/// `CG_ContinueWeaponAnim` (`cg_weapons.c:160-168`, `2996-3029`, #403): overrides `ps.weap_anim`
/// with the binocular raise/lower animation (`WEAP_ALTSWITCHTO` / `WEAP_IDLE2` /
/// `WEAP_ALTSWITCHFROM`) while alive and not raising/dropping.
#[must_use]
pub const fn effective_weap_anim(
    ps_weap_anim: i32,
    weapon: i32,
    pm_type: i32,
    weaponstate: i32,
    binoc_override: Option<i32>,
) -> i32 {
    let Some(anim) = binoc_override else {
        return ps_weap_anim;
    };
    if pm_type >= PM_DEAD
        || weapon != WP_BINOCULARS
        || matches!(weaponstate, WEAPON_RAISING | WEAPON_DROPPING)
    {
        return ps_weap_anim;
    }
    let cur = ps_weap_anim & !etgold_models::ANIM_TOGGLEBIT;
    if cur == anim {
        ps_weap_anim
    } else {
        ((ps_weap_anim & etgold_models::ANIM_TOGGLEBIT) ^ etgold_models::ANIM_TOGGLEBIT) | anim
    }
}

/// Repositions `WP_GARAND` / `WP_GARAND_SCOPE` reload clip/bullet parts `3` and `5`
/// (`cg_weapons.c:1996-2027`, #403).
#[must_use]
pub fn garand_reload_part_pose(
    tag: TagPose,
    weapon: i32,
    part_index: usize,
    weaponstate: i32,
) -> TagPose {
    if !matches!(weapon, WP_GARAND | WP_GARAND_SCOPE)
        || weaponstate != WEAPON_RELOADING
        || !matches!(part_index, 3 | 5)
    {
        return tag;
    }
    // `AngleVectors(angles, forward, up_var, left_var)` binds `up_var = right = -axis.y_axis`
    // and `left_var = up = axis.z_axis`.
    let local_offset = match part_index {
        3 => glam::Vec3::new(-1.0, 0.2, 0.7),
        5 => glam::Vec3::new(-0.3, -0.2, 0.7),
        _ => glam::Vec3::ZERO,
    };
    let rotated = tag.compose(&TagPose {
        origin: glam::Vec3::ZERO,
        axis: angles_to_axis(glam::Vec3::new(-8.0, -1.0, 0.0)),
    });
    TagPose {
        origin: tag.origin + tag.axis * local_offset,
        axis: rotated.axis,
    }
}

/// The reference's hand-tuned re-alignment of a scope (`slot 0`) / silencer (`slot 1`) on its
/// gun tag, as `(yaw degrees, right, up)` offsets in the tag frame.
fn mod_model_adjust(weapon: i32, slot: usize) -> (f32, f32, f32) {
    match (weapon, slot) {
        (25 | 40, 0) => (3.5, 0.2, 0.4),
        (31 | 41, 1) => (3.4, -0.5, -0.05),
        (25 | 40, 1) => (1.6, 0.0, -0.1),
        _ => (0.0, 0.0, 0.0),
    }
}

/// [`mod_model_adjust`] applied to a tag pose (`AxisToAngles` / `AngleVectors` / `VectorMA`).
fn adjusted_mod_tag(tag: TagPose, weapon: i32, slot: usize) -> TagPose {
    let (yaw, right, up) = mod_model_adjust(weapon, slot);
    if yaw == 0.0 && right == 0.0 && up == 0.0 {
        return tag;
    }
    // ET axis columns: forward, left, up.
    let origin = tag.origin - tag.axis.y_axis * right + tag.axis.z_axis * up;
    let rotated = tag.compose(&TagPose {
        origin: glam::Vec3::ZERO,
        axis: angles_to_axis(glam::Vec3::new(0.0, yaw, 0.0)),
    });
    TagPose {
        origin,
        axis: rotated.axis,
    }
}

/// `gunoff` from `cg_gun_x` / `cg_gun_y` / `cg_gun_z` (vanilla) or `cg_gunX` / `cg_gunY` /
/// `cg_gunZ` (ET:Legacy), all `0` by default.
#[must_use]
pub fn gun_offset_cvars(cvars: &etgold_cvar::CvarRegistry) -> glam::Vec3 {
    let axis = |vanilla: &str, legacy: &str| {
        cvars
            .get_f32(vanilla)
            .or_else(|| cvars.get_f32(legacy))
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    };
    glam::Vec3::new(
        axis("cg_gun_x", "cg_gunX"),
        axis("cg_gun_y", "cg_gunY"),
        axis("cg_gun_z", "cg_gunZ"),
    )
}

/// `flashScale` applied to a muzzle flash node (`0` and `1` leave it unscaled).
#[must_use]
pub fn flash_scale(scale: Option<f32>) -> f32 {
    match scale {
        Some(s) if s != 0.0 && s.is_finite() => s,
        _ => 1.0,
    }
}

/// Inputs of the `CG_AddViewWeapon` / `CG_AddPlayerWeapon` early-outs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewModelHideInput {
    /// A `ViewModelUpdate` was emitted this frame (the cgame skips it in third person).
    pub has_update: bool,
    /// `cg.renderingThirdPerson` (`cg_thirdPerson`, death cam).
    pub third_person: bool,
    /// Sniper scope up (`cg.zoomed`).
    pub scoped: bool,
    /// Binocular view (`cg.zoomedBinoc`).
    pub binoculars: bool,
    /// `ps->persistant[PERS_TEAM]`.
    pub team: i32,
    /// `ps->pm_type`.
    pub pm_type: i32,
    /// `ps->pm_flags`.
    pub pm_flags: i32,
    /// `ps->eFlags`.
    pub e_flags: i32,
    /// `ps->persistant[PERS_HWEAPON_USE]` (manning a stationary gun).
    pub hweapon_use: bool,
    /// `cg_drawGun` (`0` none, `1` all, `2` melee / throwables / syringe only).
    pub draw_gun: i32,
    /// `ps->weapon`.
    pub weapon: i32,
}

/// Whether `cg_drawGun 2` still draws `weapon` (grenades, melee, syringes).
#[must_use]
pub fn draw_gun_2_keeps(weapon: i32) -> bool {
    weapon_entry(weapon).kind & (WEAPON_TYPE_GRENADE | WEAPON_TYPE_MELEE | WEAPON_TYPE_SYRINGUE)
        != 0
}

/// Whether the first-person mounted tank MG (`EF_MOUNTEDTANK`) should be rendered this frame
/// (`CG_AddViewWeapon` / `CG_DrawMountedMG`, #318).
#[must_use]
pub fn mounted_tank_viewmodel_visible(i: &ViewModelHideInput) -> bool {
    let following = i.pm_flags & PMF_FOLLOW != 0;
    let spectator_or_limbo =
        !following && (i.team == TEAM_SPECTATOR || i.pm_flags & PMF_LIMBO != 0);
    i.has_update
        && !i.third_person
        && !i.scoped
        && !i.binoculars
        && !spectator_or_limbo
        && i.pm_type != PM_INTERMISSION
        && i.pm_type != PM_DEAD
        && i.e_flags & (EF_DEAD | EF_ZOOMING) == 0
        && i.e_flags & EF_MOUNTEDTANK != 0
        && i.draw_gun != 0
}

/// First-person brass ejection configuration for a mounted tank MG (#399): defaults to
/// [`EjectBrassFunc::MachineGun`] when the weapon file does not specify one.
#[must_use]
pub fn mounted_tank_mg_brass(file: &etgold_models::WeaponFile) -> (EjectBrassFunc, glam::Vec3) {
    let func = EjectBrassFunc::parse(file.eject_brass_func.as_deref())
        .unwrap_or(EjectBrassFunc::MachineGun);
    let offset = file
        .first_person
        .eject_brass_offset
        .map_or(glam::Vec3::ZERO, glam::Vec3::from);
    (func, offset)
}

/// Whether the tank mounted by the local gunner carries an Allied Browning 30cal rather than an
/// Axis MG42 (`tank->currentState.density & 8`, falling back to the gunner's team).
#[must_use]
pub fn mounted_tank_uses_browning(tank_density: Option<i32>, team: i32) -> bool {
    match tank_density {
        Some(d) => (d & TANK_BROWNING_DENSITY_BIT) != 0,
        None => team == TEAM_ALLIES,
    }
}

/// Ordered VFS `.md3`/`.mdc` model candidates for the first-person mounted tank MG: ET:Legacy
/// `cgs.media.hMountedFPBrowning` (`models/multiplayer/browning/tankmounted.md3`) /
/// `hMountedFPMG42` (`models/multiplayer/mg42/v_mg42.md3`, `cg_main.c:1496-1497`) first, then
/// clean fallbacks when a pack lacks them.
#[must_use]
pub const fn mounted_tank_mg_model_candidates(browning: bool) -> &'static [&'static str] {
    if browning {
        &[
            "models/multiplayer/browning/tankmounted.md3",
            "models/weapons2/browning/v_brown30cal.md3",
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/tanks_sd/mg42.md3",
        ]
    } else {
        &[
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/tanks_sd/mg42.md3",
            "models/mapobjects/weapons_sd/mg42_b.md3",
        ]
    }
}

/// Normalized barrel overheat glow (`0.0..=1.0`) from `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub fn barrel_heat_glow(heat_raw: i32) -> f32 {
    let heat = (heat_raw.clamp(0, 255) as f32) / 255.0;
    ((heat - 0.35) / 0.65).clamp(0.0, 1.0).powi(2)
}

/// First-person mounted tank MG `(offset, sway_deg, heat_glow)` driven by firing recoil and
/// `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub fn mounted_tank_mg_motion(
    now_ms: i32,
    fired_ms: Option<i32>,
    firing: bool,
    heat_raw: i32,
) -> (glam::Vec3, glam::Vec3, f32) {
    let recoil_frac = fired_ms
        .map(|t| now_ms.wrapping_sub(t))
        .filter(|&dt| (0..MOUNTED_TANK_MG_RECOIL_MS).contains(&dt))
        .map_or(0.0, |dt| {
            1.0 - (dt as f32 / MOUNTED_TANK_MG_RECOIL_MS as f32)
        });
    let kick = if firing {
        recoil_frac.max(0.45)
    } else {
        recoil_frac
    };
    let heat = (heat_raw.clamp(0, 255) as f32) / 255.0;
    let heat_glow = barrel_heat_glow(heat_raw);
    let (jitter_pitch, jitter_roll) = if kick > 0.05 {
        let phase = (now_ms.wrapping_mul(3137)).rem_euclid(1000) as f32 / 500.0 - 1.0;
        let phase2 = (now_ms.wrapping_mul(6271)).rem_euclid(1000) as f32 / 500.0 - 1.0;
        let amp = (0.45 + 0.35 * heat) * kick;
        (-0.6 * kick + phase * amp, phase2 * amp)
    } else {
        (0.0, 0.0)
    };
    let offset = MOUNTED_TANK_MG_OFFSET + glam::Vec3::new(-2.2 * kick, 0.0, 0.35 * kick);
    let sway = glam::Vec3::new(jitter_pitch, 0.0, jitter_roll);
    (offset, sway, heat_glow)
}

/// Shifts a lightgrid-only viewmodel albedo tint toward glowing red-orange as the mounted tank
/// barrel heats up (unlit viewmodel materials output `base_color` rather than `emissive`).
fn heated_base_color(base: Color, heat_glow: f32) -> Color {
    if heat_glow <= 0.001 {
        return base;
    }
    let c = base.to_srgba();
    Color::srgba(
        (c.red + heat_glow * 0.95).min(2.0),
        (c.green * (1.0 - 0.35 * heat_glow) + heat_glow * 0.18).max(0.0),
        (c.blue * (1.0 - 0.65 * heat_glow)).max(0.0),
        c.alpha,
    )
}

/// Whether the first-person viewmodel is hidden this frame.
#[must_use]
pub fn viewmodel_hidden(i: &ViewModelHideInput) -> bool {
    if mounted_tank_viewmodel_visible(i) {
        return false;
    }
    let following = i.pm_flags & PMF_FOLLOW != 0;
    let spectator_or_limbo =
        !following && (i.team == TEAM_SPECTATOR || i.pm_flags & PMF_LIMBO != 0);
    !i.has_update
        || i.third_person
        || i.scoped
        || i.binoculars
        || i.weapon <= 0
        || spectator_or_limbo
        || i.pm_type == PM_INTERMISSION
        || i.pm_type == PM_DEAD
        || i.e_flags & EF_DEAD != 0
        || i.hweapon_use
        || i.e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK | EF_ZOOMING) != 0
        || i.draw_gun == 0
        || (i.draw_gun == 2 && !draw_gun_2_keeps(i.weapon))
}

/// `point` scaled toward `eye` by `scale` (projection-invariant depth compression).
#[must_use]
pub fn depth_compress(eye: glam::Vec3, point: glam::Vec3, scale: f32) -> glam::Vec3 {
    eye + (point - eye) * scale
}

/// Hand / magazine / visor blend-outs of `CG_AddPlayerWeapon` for first-person `weaponLink` parts
/// (`cg_weapons.c:1869-2027`, #403).
#[must_use]
pub fn part_hidden(
    weapon: i32,
    part: usize,
    weaponstate: i32,
    anim: usize,
    frame: usize,
    fired_elapsed_ms: Option<i32>,
) -> bool {
    let reloading = weaponstate == WEAPON_RELOADING;
    match weapon {
        // Panzerfaust: right hand only while dropping; visor part 1 hides 700 ms after firing.
        WP_PANZERFAUST => {
            (part == 4 && weaponstate != WEAPON_DROPPING)
                || (part == 1
                    && weaponstate == WEAPON_FIRING
                    && fired_elapsed_ms.is_some_and(|dt| dt > 700))
        }
        // Pistols: left hand only while reloading; silencer-screwing hands.
        2 | 7 | 14 | 39 => {
            (part == 3 && !reloading)
                || (weapon == 14 && part == 5 && frame < 55)
                || (weapon == 39 && part == 6 && (frame < 55 || (frame > 79 && frame < 82)))
        }
        // Carbine / Kar98: right hand while reloading or detaching the rifle grenade.
        WP_KAR98 | WP_CARBINE => {
            part == 2
                && ((frame > 57 && frame < 65) || (!reloading && anim != weap_anim::ALTSWITCHTO))
        }
        // Rifle grenade launchers: right hand only while attaching the grenade.
        WP_GPG40 | WP_M7 => {
            part == 2 && ((frame > 130 && frame < 136) || anim != weap_anim::ALTSWITCHFROM)
        }
        // Garand (Covert Ops): right hand + reload clip/bullet parts 3 & 5 only while reloading.
        WP_GARAND => {
            (part == 2 && ((frame > 58 && frame < 65) || !reloading))
                || ((part == 3 || part == 5) && !reloading)
        }
        // Scoped Garand: reload clip/bullet parts 3 & 5 only while reloading.
        WP_GARAND_SCOPE => (part == 3 || part == 5) && !reloading,
        // K43: right hand only while reloading.
        31 => part == 2 && ((frame > 58 && frame < 65) || !reloading),
        // Thompson: magazine + hand pop during reload.
        8 => (part == 1 || part == 2) && frame > 28 && frame < 32,
        _ => false,
    }
}

/// Per-surface CPU-animated vertex model.
#[derive(Debug, Clone)]
struct AnimatedModel {
    model: Arc<Md3Model>,
    surfaces: Vec<(usize, Handle<Mesh>)>,
    last: Option<(usize, usize, u32, bool)>,
}

impl AnimatedModel {
    fn clamp(&self, frame: usize) -> usize {
        frame.min(self.model.frames.len().saturating_sub(1))
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        meshes: &mut Assets<Mesh>,
        old: usize,
        frame: usize,
        backlerp: f32,
        smooth: bool,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) {
        let (ko, kf, kq) = pose_key_with_smooth(old, frame, backlerp, smooth);
        let key = (ko, kf, kq, smooth);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        for (idx, handle) in &self.surfaces {
            let Some(surface) = self.model.surfaces.get(*idx) else {
                continue;
            };
            let n = surface.num_frames.saturating_sub(1);
            if self
                .model
                .evaluate_surface_into(*idx, old.min(n), frame.min(n), backlerp, positions, normals)
                .is_ok()
                && let Some(mut mesh) = meshes.get_mut(handle)
            {
                update_bevy_mesh_positions_normals_in_place(&mut mesh, positions, normals);
            }
        }
    }

    fn tag(
        &self,
        index: Option<usize>,
        old: usize,
        frame: usize,
        backlerp: f32,
    ) -> Option<TagPose> {
        self.model.interpolate_tag_pose_by_index(
            index?,
            self.clamp(old),
            self.clamp(frame),
            backlerp,
        )
    }
}

/// Quantization steps for viewmodel MD3 `backlerp` (12 substeps per keyframe keeps animations
/// fluid while cutting per-frame CPU vertex interpolation + GPU mesh re-uploads).
const VIEWMODEL_BACKLERP_STEPS: f32 = 12.0;

/// Fine sub-frame quantization for first-person viewmodel MD3 `backlerp` when Visual Lab
/// `r_expSmoothAnimations` is enabled (1024 substeps per keyframe gives continuous per-frame
/// updates on 144–360+ Hz displays while still skipping stationary/held frames, #376).
const SMOOTH_VIEWMODEL_BACKLERP_STEPS: f32 = 1024.0;

/// Vertex-pose cache key of an `(old, frame, backlerp)` lerp: lerps that evaluate to the same
/// single frame (`old == frame`, `backlerp` 0 or 1) share one key, and intermediate blends are
/// quantized to [`VIEWMODEL_BACKLERP_STEPS`] so a held or slowly moving frame is not re-uploaded
/// on every single render tick (#218).
#[cfg(test)]
fn pose_key(old: usize, frame: usize, backlerp: f32) -> (usize, usize, u32) {
    pose_key_with_smooth(old, frame, backlerp, false)
}

/// Vertex-pose cache key supporting continuous sub-frame resolution when `smooth`
/// (`r_expSmoothAnimations`) is enabled (#376).
fn pose_key_with_smooth(
    old: usize,
    frame: usize,
    backlerp: f32,
    smooth: bool,
) -> (usize, usize, u32) {
    let steps = if smooth {
        SMOOTH_VIEWMODEL_BACKLERP_STEPS
    } else {
        VIEWMODEL_BACKLERP_STEPS
    };
    let back = if backlerp.is_finite() {
        backlerp.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let q = (back * steps).round() as u32;
    let max_q = steps as u32;
    if old == frame || q == 0 {
        (frame, frame, 0)
    } else if q >= max_q {
        (old, old, 0)
    } else {
        (old, frame, q)
    }
}

/// Records a lit viewmodel surface material with its base albedo tint and makes it
/// lightgrid-only ([`ModelMaterial::make_lightgrid_only`]): ET lights the first-person weapon
/// and hands from the BSP lightgrid at the eye, never from the world sun or specular.
fn collect_lit_material(
    material: &ModelMaterial,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) {
    if material.receives_lightgrid(ctx.materials, ctx.q3_materials) {
        let base = material.base_color(ctx.materials, ctx.q3_materials);
        material.make_lightgrid_only(ctx.materials, ctx.q3_materials);
        lit_materials.push((material.clone(), base));
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_animated(
    commands: &mut Commands,
    parent: Entity,
    model: Arc<Md3Model>,
    skin: Option<&SkinMapping>,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> AnimatedModel {
    let mut surfaces = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(resolved) = model.resolve_shader(idx, skin) else {
            continue;
        };
        let material = custom_shader
            .and_then(|s| model_material_q3(ctx, s))
            .or_else(|| model_material_q3(ctx, resolved));
        let Some(material) = material else {
            continue;
        };
        collect_lit_material(&material, ctx, lit_materials);
        let mesh = ctx.meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
        let child = material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            parent,
            false,
            None,
        );
        // Viewmodel meshes are updated in place every animation substep and always stay near
        // the camera: skip Bevy's automatic per-mutation AABB recomputation. Keep them on
        // layer 0 so multiview PIP tagging never leaks first-person arms/weapons into PIPs (#357).
        commands.entity(child).insert((
            bevy::camera::primitives::Aabb::from_min_max(Vec3::splat(-64.0), Vec3::splat(64.0)),
            bevy::camera::visibility::NoAutoAabb,
            RenderLayers::layer(0),
        ));
        surfaces.push((idx, mesh));
    }
    AnimatedModel {
        model,
        surfaces,
        last: None,
    }
}

/// Spawns a static `modModel` subpart node under `parent` with an optional `customShader`
/// override (gracefully falling back to the model's default surface shaders if unavailable).
#[allow(clippy::too_many_arguments)]
fn spawn_static_mod_node(
    commands: &mut Commands,
    parent: Entity,
    name: &'static str,
    model: &Md3Model,
    custom_shader: Option<&str>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> Entity {
    let node = commands
        .spawn((
            Name::new(name),
            Transform::IDENTITY,
            Visibility::Hidden,
            ChildOf(parent),
        ))
        .id();
    let parts: Vec<_> = if let Some(shader) = custom_shader {
        let custom: Vec<_> = md3_parts_q3_custom(model, 0, None, Some(shader), ctx)
            .into_iter()
            .map(|(_, mesh, material)| (mesh, material))
            .collect();
        if custom.is_empty() {
            md3_parts_q3(model, 0, None, ctx)
        } else {
            custom
        }
    } else {
        md3_parts_q3(model, 0, None, ctx)
    };
    for (mesh, material) in parts {
        collect_lit_material(&material, ctx, lit_materials);
        let child = material.spawn_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            node,
            false,
            None,
        );
        commands.entity(child).insert(RenderLayers::layer(0));
        tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
    }
    node
}

/// Spawns the root first-person viewmodel entity tagged with [`FirstPersonViewModel`] so
/// `With<FirstPersonViewModel>` / `Without<FirstPersonViewModel>` queries match in
/// `bridge::world` and `render::multiview`.
pub fn spawn_viewmodel_root(commands: &mut Commands) -> Entity {
    commands
        .spawn((
            Name::new("FirstPersonViewModel"),
            FirstPersonViewModel,
            Transform::IDENTITY,
            Visibility::Hidden,
        ))
        .id()
}

/// Bundled asset resources for [`sync_viewmodel_system`].
#[derive(SystemParam)]
pub struct ViewModelAssetParams<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    material_animations: ResMut<'w, Q3MaterialAnimations>,
    images: ResMut<'w, Assets<Image>>,
    textures: ResMut<'w, TextureCache>,
    settings: Res<'w, RenderSettings>,
}

#[derive(Debug, Clone)]
struct PartRig {
    index: usize,
    /// Index of the part's hand tag in the hands model (resolved once at build).
    hands_tag: Option<usize>,
    /// Deployed mortar `W_PART_3` tag indices `[tag_barrel4, tag_barrel5]` for attaching bipod
    /// legs `W_PART_4` / `W_PART_5` (`cg_weapons.c:2165-2171`, #400).
    mortar_leg_tags: [Option<usize>; 2],
    node: Entity,
    anim: AnimatedModel,
}

/// First-person `WP_SATCHEL_DET` range indicator lights and distance dial needle attached on
/// `W_PART_1` (`cg_weapons.c:2099-2153`, #394).
#[derive(Debug, Clone, Copy)]
struct SatchelDetParts {
    tag_rlight: Option<usize>,
    tag_glight: Option<usize>,
    tag_needle: Option<usize>,
    /// `(in_range: modModels[2], out_of_range: modModels[3])`.
    rlight_nodes: Option<(Entity, Entity)>,
    /// `(in_range: modModels[5], out_of_range: modModels[4])`.
    glight_nodes: Option<(Entity, Entity)>,
    /// Dial needle (`modModels[1]` with shader `modModels[2]`).
    needle_node: Option<Entity>,
}

/// The built entities, models and materials of one `(weapon, team, shader_variant)` viewmodel.
struct ViewModelContent {
    entity: Entity,
    assets: Arc<WeaponAssets>,
    hands: Option<AnimatedModel>,
    /// Index of `tag_weapon` in the hands model.
    hands_tag_weapon: Option<usize>,
    gun_node: Entity,
    /// The gun's (static) `tag_flash` pose.
    flash_tag: Option<TagPose>,
    flash_node: Entity,
    /// Akimbo pistols: both muzzles are hands tags (`tag_flash2` for `EV_FIRE_WEAPON`,
    /// `tag_flash` for `EV_FIRE_WEAPONB`) with one flash node each, children of the content.
    akimbo: Option<AkimboFlashes>,
    /// Hands `tag_brass` indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    hands_tag_brass: [Option<usize>; 2],
    /// Mounted tank MG brass point in gun space (`tag_brass` + 6 forward, `cg_weapons.c:226-235`).
    mounted_brass: Option<glam::Vec3>,
    /// `ejectBrassFunc` and `firstPerson.ejectBrassOffset` (forward, right, up).
    brass: Option<(EjectBrassFunc, glam::Vec3)>,
    /// Rifle grenade (`modModels[0]` on hands' animated `tag_scope` or gun's `tag_flash`) for
    /// `WP_M7` / `WP_GPG40` / `WP_CARBINE` / `WP_KAR98`.
    rifle_grenade: Option<(Option<usize>, Entity)>,
    /// Satchel detonator range lights and dial needle on `W_PART_1` (`WP_SATCHEL_DET`, #394).
    satchel_det: Option<SatchelDetParts>,
    parts: Vec<PartRig>,
    /// Lit viewmodel surface materials (hands, gun, parts; excludes additive flashes) paired
    /// with their base albedo tint for per-frame BSP lightgrid modulation.
    lit_materials: Vec<(ModelMaterial, Color)>,
    last_lightgrid: Option<LightgridVariantKey>,
    /// Last quantized barrel-heat level applied to mounted tank MG materials (`0..=31`).
    last_heat_q: Option<u8>,
}

/// First-person akimbo muzzles on the hands model (`CG_AddPlayerWeapon`: `tag_flash2` /
/// `tag_flash` of `parent`).
#[derive(Debug, Clone, Copy)]
struct AkimboFlashes {
    /// Hands tag indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    tags: [Option<usize>; 2],
    nodes: [Entity; 2],
}

/// Hands tags of the first-person muzzle / brass ejection by fire hand
/// (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`, i.e. indexed by `cent->akimboFire`): akimbo pistols
/// flash `tag_flash2` and eject from `tag_brass2` on `EV_FIRE_WEAPON`; every other weapon ejects
/// from the hands' `tag_brass` (its flash rides the gun's own `tag_flash`).
#[must_use]
pub const fn first_person_hand_tags(akimbo: bool) -> ([&'static str; 2], [&'static str; 2]) {
    if akimbo {
        (["tag_flash2", "tag_flash"], ["tag_brass2", "tag_brass"])
    } else {
        (["tag_flash", "tag_flash"], ["tag_brass", "tag_brass"])
    }
}

/// `CG_MachineGunEjectBrass` first-person origin: the hands' brass tag origin pushed by
/// `firstPerson.ejectBrassOffset` along the view's forward / right / up (`view_axis` columns
/// are forward, left, up).
#[must_use]
pub fn first_person_brass_point(
    tag_origin: glam::Vec3,
    view_axis: glam::Mat3,
    offset: glam::Vec3,
) -> glam::Vec3 {
    tag_origin + view_axis.x_axis * offset.x - view_axis.y_axis * offset.y
        + view_axis.z_axis * offset.z
}

/// Built viewmodels kept (hidden) for quick weapon switches before the cache is flushed.
const MAX_CACHED_VIEWMODELS: usize = 24;

/// Cache key `(weapon, team, shader_variant)` where `shader_variant` is `0` (default),
/// `1` (`modModels[0]`), or `2` (`modModels[1]`) (#395).
type ViewModelKey = (i32, i32, u8);

/// The spawned viewmodel and its animation state.
#[derive(Resource, Default)]
pub struct ViewModelRig {
    root: Option<Entity>,
    key: Option<ViewModelKey>,
    content: Option<ViewModelContent>,
    /// Previously built viewmodels by `(weapon, team, shader_variant)`, hidden under the root
    /// (#218): switching back re-shows it instead of rebuilding its meshes and materials.
    cached: std::collections::HashMap<ViewModelKey, ViewModelContent>,
    lerp: WeapLerpFrame,
    fired_ms: Option<i32>,
    /// Spectated set-weapon `mountedWeaponAngles` initialized once from `snap.viewangles` (#400).
    spectated_mounted: Option<(i32, glam::Vec3)>,
    /// Prone-crawl 200 ms retraction/extension state (#403).
    prone_crawl: ProneCrawlTracker,
    /// VFS the content was built from (rebuilt on a new mount, #204).
    vfs_id: usize,
    /// [`TextureCache::epoch`] the content was built with (rebuilt after `vid_restart`).
    texture_epoch: u32,
}

impl ViewModelRig {
    /// Despawns every built viewmodel (active and cached) and drops their models / materials.
    fn despawn_content(&mut self, commands: &mut Commands) {
        if let Some(content) = self.content.take() {
            commands.entity(content.entity).despawn();
        }
        for (_, content) in self.cached.drain() {
            commands.entity(content.entity).despawn();
        }
        self.key = None;
    }

    /// Clears the active viewmodel rig when becoming unarmed (#391): hides and detaches the
    /// active content into the cache and resets `key`, `lerp`, and `fired_ms`.
    fn clear_active(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
    ) {
        if let (Some(old_key), Some(old)) = (self.key.take(), self.content.take()) {
            if let Ok((_, mut v)) = nodes.get_mut(old.entity) {
                v.set_if_neq(Visibility::Hidden);
            } else {
                commands.entity(old.entity).insert(Visibility::Hidden);
            }
            commands.entity(old.entity).remove::<ChildOf>();
            if self.cached.len() >= MAX_CACHED_VIEWMODELS {
                for (_, content) in self.cached.drain() {
                    commands.entity(content.entity).despawn();
                }
            }
            self.cached.insert(old_key, old);
        }
        self.key = None;
        self.lerp = WeapLerpFrame::default();
        self.fired_ms = None;
    }

    /// Despawns the built viewmodels and drops their models / materials (disconnect, #204); the
    /// root entity is kept for the next session.
    fn release(&mut self, commands: &mut Commands) {
        self.despawn_content(commands);
        *self = Self {
            root: self.root,
            ..Self::default()
        };
    }

    fn hide(&self, vis: &mut Query<(&mut Transform, &mut Visibility)>) {
        if let Some(root) = self.root
            && let Ok((_, mut v)) = vis.get_mut(root)
        {
            v.set_if_neq(Visibility::Hidden);
        }
    }

    /// Makes `key` the active viewmodel: the current one is hidden and cached, a cached one is
    /// re-shown, otherwise a new one is built.
    #[allow(clippy::too_many_arguments)]
    fn switch_to(
        &mut self,
        commands: &mut Commands,
        nodes: &mut Query<(&mut Transform, &mut Visibility)>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        vfs: &etgold_vfs::Vfs,
        key: ViewModelKey,
        fallback_model: &str,
    ) {
        let weapon_or_team_changed = self
            .key
            .is_none_or(|prev| prev.0 != key.0 || prev.1 != key.1);
        if let (Some(old_key), Some(old)) = (self.key, self.content.take()) {
            if let Ok((_, mut v)) = nodes.get_mut(old.entity) {
                v.set_if_neq(Visibility::Hidden);
            } else {
                commands.entity(old.entity).insert(Visibility::Hidden);
            }
            // Detach cached hidden weapon trees from the moving camera root so
            // `TransformSystems::Propagate` skips all ~12-20 hidden entities per cached weapon.
            commands.entity(old.entity).remove::<ChildOf>();
            if self.cached.len() >= MAX_CACHED_VIEWMODELS {
                for (_, content) in self.cached.drain() {
                    commands.entity(content.entity).despawn();
                }
            }
            self.cached.insert(old_key, old);
        }
        self.key = Some(key);
        if weapon_or_team_changed {
            self.lerp = WeapLerpFrame::default();
            self.fired_ms = None;
        }
        if let Some(content) = self.cached.remove(&key) {
            if let Some(root) = self.root {
                commands.entity(content.entity).insert(ChildOf(root));
            }
            if let Ok((_, mut v)) = nodes.get_mut(content.entity) {
                v.set_if_neq(Visibility::Inherited);
            }
            self.content = Some(content);
            return;
        }
        if key.0 == MOUNTED_TANK_MG42_KEY || key.0 == MOUNTED_TANK_BROWNING_KEY {
            let browning = key.0 == MOUNTED_TANK_BROWNING_KEY;
            self.content = self.build_mounted_tank_mg(commands, cache, ctx, vfs, browning);
            return;
        }
        let assets = cache.weapon(vfs, key.0);
        self.content = self.build(
            commands,
            cache,
            ctx,
            assets,
            fallback_model,
            key.0,
            key.1,
            key.2,
        );
    }

    fn build_mounted_tank_mg(
        &mut self,
        commands: &mut Commands,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        vfs: &etgold_vfs::Vfs,
        browning: bool,
    ) -> Option<ViewModelContent> {
        let root = self.root?;
        let mut lit_materials = Vec::new();
        let content = commands
            .spawn((
                Name::new("ViewModelMountedTankMg"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        let gun_node = commands
            .spawn((
                Name::new("ViewModelGun"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(content),
            ))
            .id();
        let gun_model = mounted_tank_mg_model_candidates(browning)
            .iter()
            .find_map(|path| cache.model(vfs, path));
        if let Some(model) = &gun_model {
            for (mesh, material) in md3_parts_q3(model, 0, None, ctx) {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        let flash_tag = gun_model
            .as_ref()
            .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0))
            .or(Some(TagPose {
                origin: MOUNTED_TANK_FALLBACK_FLASH,
                axis: glam::Mat3::IDENTITY,
            }))
            .map(|tag| TagPose {
                origin: tag.origin + tag.axis.x_axis * MOUNTED_TANK_FLASH_FORWARD,
                axis: tag.axis,
            });
        let assets = cache.weapon(
            vfs,
            if browning {
                WP_MOBILE_BROWNING
            } else {
                WP_MOBILE_MG42
            },
        );
        let flash_node = commands
            .spawn((
                Name::new("ViewModelFlash"),
                Transform::IDENTITY,
                Visibility::Hidden,
                ChildOf(gun_node),
            ))
            .id();
        // `cgs.media.mg42muzzleflash` (`cg_weapons.c:2918`), not the handheld `.weap` flash.
        let flash_model = cache
            .model(vfs, "models/weapons2/machinegun/mg42_flash.md3")
            .or_else(|| {
                assets
                    .file
                    .first_person
                    .flash_model
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p))
            })
            .or_else(|| cache.model(vfs, "models/multiplayer/mg42/v_mg42_flash.md3"))
            .or_else(|| cache.model(vfs, "models/weapons2/mp40/f_mp40.md3"));
        if let Some(flash_model) = flash_model {
            for (mesh, material) in md3_parts_q3(&flash_model, 0, None, ctx) {
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    flash_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        // `CG_PositionRotatedEntityOnTag(&brass, handRefEnt, "tag_brass")` + 6 along its forward
        // (`browning/tankmounted.md3` has no `tag_brass`: the gun origin).
        let mounted_brass = Some(
            gun_model
                .as_ref()
                .and_then(|m| m.interpolate_tag_pose("tag_brass", 0, 0, 0.0))
                .map_or(glam::Vec3::new(6.0, 0.0, 0.0), |t| {
                    t.origin + t.axis.x_axis * 6.0
                }),
        );
        let brass = Some((mounted_tank_mg_brass(&assets.file).0, glam::Vec3::ZERO));
        Some(ViewModelContent {
            entity: content,
            assets,
            hands: None,
            hands_tag_weapon: None,
            gun_node,
            flash_tag,
            flash_node,
            akimbo: None,
            hands_tag_brass: [None, None],
            mounted_brass,
            brass,
            rifle_grenade: None,
            satchel_det: None,
            parts: Vec::new(),
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        commands: &mut Commands,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
        assets: Arc<WeaponAssets>,
        fallback_model: &str,
        weapon: i32,
        team: i32,
        shader_variant: u8,
    ) -> Option<ViewModelContent> {
        let (Some(root), Some(vfs)) = (self.root, ctx.vfs) else {
            return None;
        };
        let mut lit_materials = Vec::new();

        let content = commands
            .spawn((
                Name::new("ViewModelContent"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(root),
            ))
            .id();
        let file = &assets.file;
        let fp = &file.first_person;

        let hands = file
            .hands_model
            .as_deref()
            .and_then(|p| cache.model(vfs, p))
            .map(|m| spawn_animated(commands, content, m, None, None, ctx, &mut lit_materials));
        let hands_tag = |name: &str| hands.as_ref().and_then(|h| h.model.find_tag_index(name));

        let gun_node = commands
            .spawn((
                Name::new("ViewModelGun"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(content),
            ))
            .id();
        let gun_path = fp
            .model
            .clone()
            .or_else(|| (!fallback_model.is_empty()).then(|| fallback_model.to_owned()));
        let gun_skin = third_person_skin(team, fp).and_then(|s| cache.skin(vfs, s));
        let gun_custom_shader = (weapon == WP_AMMO && shader_variant == 1)
            .then(|| file.mod_models[0].as_deref())
            .flatten();
        let gun_model = gun_path.as_deref().and_then(|p| cache.model(vfs, p));
        if let Some(model) = &gun_model {
            let parts: Vec<_> = if let Some(shader) = gun_custom_shader {
                let custom: Vec<_> =
                    md3_parts_q3_custom(model, 0, gun_skin.as_deref(), Some(shader), ctx)
                        .into_iter()
                        .map(|(_, mesh, material)| (mesh, material))
                        .collect();
                if custom.is_empty() {
                    md3_parts_q3(model, 0, gun_skin.as_deref(), ctx)
                } else {
                    custom
                }
            } else {
                md3_parts_q3(model, 0, gun_skin.as_deref(), ctx)
            };
            for (mesh, material) in parts {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }
        let flash_tag = gun_model
            .as_ref()
            .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0));
        if carries_scope_mods(weapon)
            && let Some(gun) = &gun_model
        {
            for (slot, tag_name) in mod_model_attachments(weapon) {
                let (Some(path), Some(tag)) = (
                    file.mod_models[slot].as_deref(),
                    gun.interpolate_tag_pose(tag_name, 0, 0, 0.0),
                ) else {
                    continue;
                };
                let Some(model) = cache.model(vfs, path) else {
                    continue;
                };
                let node = commands
                    .spawn((
                        Name::new(format!("ViewModelMod{slot}")),
                        tag_pose_to_bevy(&adjusted_mod_tag(tag, weapon, slot)),
                        Visibility::Inherited,
                        ChildOf(gun_node),
                    ))
                    .id();
                for (mesh, material) in md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx) {
                    collect_lit_material(&material, ctx, &mut lit_materials);
                    let child = material.spawn_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        node,
                        false,
                        None,
                    );
                    commands.entity(child).insert(RenderLayers::layer(0));
                    tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
                }
            }
        }

        let flash_node = commands
            .spawn((
                Name::new("ViewModelFlash"),
                Transform::IDENTITY,
                Visibility::Hidden,
                ChildOf(gun_node),
            ))
            .id();
        if weapon_draws_muzzle_flash_model(weapon)
            && let Some(flash_model) = fp.flash_model.as_deref().and_then(|p| cache.model(vfs, p))
        {
            // Muzzle flashes route through Q3EnhancedMaterial (additive blend / animMap / tcMod)
            // and are intentionally excluded from `lit_materials` so they stay fullbright.
            let parts = md3_parts_q3(&flash_model, 0, None, ctx);
            for (mesh, material) in parts {
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    flash_node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
        }

        // Akimbo flashes hang on the hands' `tag_flash` / `tag_flash2`, not the (tagless) gun.
        let is_akimbo = weapon_entry(weapon).attributes & ATTRIBUT_AKIMBO != 0;
        let (flash_tags, brass_tags) = first_person_hand_tags(is_akimbo);
        let akimbo = is_akimbo.then(|| {
            let nodes = [0, 1].map(|hand| {
                let node = commands
                    .spawn((
                        Name::new(format!("ViewModelFlash{hand}")),
                        Transform::IDENTITY,
                        Visibility::Hidden,
                        ChildOf(content),
                    ))
                    .id();
                if let Some(flash_model) =
                    fp.flash_model.as_deref().and_then(|p| cache.model(vfs, p))
                {
                    for (mesh, material) in md3_parts_q3(&flash_model, 0, None, ctx) {
                        let child = material.spawn_child(
                            commands,
                            mesh.clone(),
                            Transform::IDENTITY,
                            node,
                            false,
                            None,
                        );
                        commands.entity(child).insert(RenderLayers::layer(0));
                        tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
                    }
                }
                node
            });
            AkimboFlashes {
                tags: flash_tags.map(hands_tag),
                nodes,
            }
        });
        let hands_tag_brass = brass_tags.map(hands_tag);
        let brass = EjectBrassFunc::parse(file.eject_brass_func.as_deref()).map(|func| {
            (
                func,
                fp.eject_brass_offset
                    .map_or(glam::Vec3::ZERO, glam::Vec3::from),
            )
        });

        let rifle_grenade = if carries_rifle_grenade_mod(weapon)
            && let Some(path) = file.mod_models[0].as_deref()
            && let Some(model) = cache.model(vfs, path)
        {
            let node = commands
                .spawn((
                    Name::new("ViewModelRifleGrenade"),
                    Transform::IDENTITY,
                    Visibility::Hidden,
                    ChildOf(content),
                ))
                .id();
            for (mesh, material) in md3_parts_q3(&model, 0, gun_skin.as_deref(), ctx) {
                collect_lit_material(&material, ctx, &mut lit_materials);
                let child = material.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    node,
                    false,
                    None,
                );
                commands.entity(child).insert(RenderLayers::layer(0));
                tag_model_deform_entity(commands, child, &mesh, ctx.material_animations);
            }
            Some((hands_tag("tag_scope"), node))
        } else {
            None
        };

        let mut parts = Vec::new();
        let mut satchel_det = None;
        for part in &fp.parts {
            let Some(model) = cache.model(vfs, &part.model) else {
                continue;
            };
            let skin = select_team_skin(
                team,
                part.skin.as_deref(),
                part.axis_skin.as_deref(),
                part.allied_skin.as_deref(),
            )
            .and_then(|s| cache.skin(vfs, s));
            // `WP_MEDIC_SYRINGE` `W_PART_1` (`part.index == 0`): recovery (`modModels[1]`) or
            // First Aid Lv4 (`modModels[0]`) custom shader (`cg_weapons.c:2085-2095`, #395).
            let part_custom_shader = (weapon == WP_MEDIC_SYRINGE && part.index == 0)
                .then(|| match shader_variant {
                    1 => file.mod_models[0].as_deref(),
                    2 => file.mod_models[1].as_deref(),
                    _ => None,
                })
                .flatten();
            let node = commands
                .spawn((
                    Name::new(format!("ViewModelPart{}", part.index)),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    ChildOf(content),
                ))
                .id();
            let anim = spawn_animated(
                commands,
                node,
                model,
                skin.as_deref(),
                part_custom_shader,
                ctx,
                &mut lit_materials,
            );
            // `WP_GARAND` part 5 is re-parented onto `tag_barrel4` (`cg_weapons.c:1982`, #403).
            let part_hands_tag = if matches!(weapon, WP_GARAND | WP_GARAND_SCOPE) && part.index == 5
            {
                hands_tag("tag_barrel4").or_else(|| hands_tag(&part.tag))
            } else {
                hands_tag(&part.tag)
            };
            // Deployed mortar `W_PART_3` carries `tag_barrel4` / `tag_barrel5` for bipod legs
            // (`cg_weapons.c:2165-2171`, #400).
            let mortar_leg_tags = if is_set_mortar(weapon) && part.index == 2 {
                [
                    anim.model.find_tag_index("tag_barrel4"),
                    anim.model.find_tag_index("tag_barrel5"),
                ]
            } else {
                [None, None]
            };
            // `WP_SATCHEL_DET` `W_PART_1` (`part.index == 0`): range lights and dial needle
            // (`cg_weapons.c:2099-2153`, #394).
            if weapon == WP_SATCHEL_DET && part.index == 0 {
                let tag_rlight = anim.model.find_tag_index("tag_rlight");
                let tag_glight = anim.model.find_tag_index("tag_glight");
                let tag_needle = anim.model.find_tag_index("tag_needle");
                let light_model = file.mod_models[0]
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p));
                let rlight_nodes = light_model.as_ref().map(|m| {
                    let in_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetRLightIn",
                        m,
                        file.mod_models[2].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    let out_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetRLightOut",
                        m,
                        file.mod_models[3].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    (in_node, out_node)
                });
                let glight_nodes = light_model.as_ref().map(|m| {
                    let in_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetGLightIn",
                        m,
                        file.mod_models[5].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    let out_node = spawn_static_mod_node(
                        commands,
                        node,
                        "SatchelDetGLightOut",
                        m,
                        file.mod_models[4].as_deref(),
                        ctx,
                        &mut lit_materials,
                    );
                    (in_node, out_node)
                });
                let needle_node = file.mod_models[1]
                    .as_deref()
                    .and_then(|p| cache.model(vfs, p))
                    .map(|m| {
                        spawn_static_mod_node(
                            commands,
                            node,
                            "SatchelDetNeedle",
                            &m,
                            file.mod_models[2].as_deref(),
                            ctx,
                            &mut lit_materials,
                        )
                    });
                satchel_det = Some(SatchelDetParts {
                    tag_rlight,
                    tag_glight,
                    tag_needle,
                    rlight_nodes,
                    glight_nodes,
                    needle_node,
                });
            }
            parts.push(PartRig {
                index: part.index,
                hands_tag: part_hands_tag,
                mortar_leg_tags,
                node,
                anim,
            });
        }
        Some(ViewModelContent {
            entity: content,
            hands_tag_weapon: hands_tag("tag_weapon"),
            hands,
            assets,
            gun_node,
            flash_tag,
            flash_node,
            akimbo,
            hands_tag_brass,
            mounted_brass: None,
            brass,
            rifle_grenade,
            satchel_det,
            parts,
            lit_materials,
            last_lightgrid: None,
            last_heat_q: None,
        })
    }
}

/// Reusable scratch buffers and cached cvar state for [`sync_viewmodel_system`].
pub struct ViewModelScratch {
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
    last_cvar_gen: Option<u64>,
    draw_gun: i32,
    /// `cg_gun_x` / `cg_gun_y` / `cg_gun_z` (forward, left, up).
    gun_offset: glam::Vec3,
    /// `cg_gunFovOffset` (`75` stock default; `0` enables ET:Legacy dynamic gun FOV, #403).
    gun_fov_offset: i32,
    /// `cg_fov` cvar value if registered (`None` falls back to `session.cgame.view.settings.fov`).
    cg_fov: Option<f32>,
}

impl Default for ViewModelScratch {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            last_cvar_gen: None,
            draw_gun: 1,
            gun_offset: glam::Vec3::ZERO,
            gun_fov_offset: DEFAULT_GUN_FOV_OFFSET,
            cg_fov: None,
        }
    }
}

/// Selects the cached first-person custom shader variant (`0` default, `1` `modModels[0]`,
/// `2` `modModels[1]`) for `WP_AMMO` and `WP_MEDIC_SYRINGE` (#395).
fn viewmodel_shader_variant(
    weapon: i32,
    file: &etgold_models::WeaponFile,
    last_revive_ms: Option<i32>,
    now_ms: i32,
    skills: &[u8; 7],
    skill_table: Option<&etgold_cgame::SkillLevelTable>,
) -> u8 {
    let shader = if weapon == WP_AMMO {
        held_ammo_custom_shader(file, skills, skill_table)
    } else if weapon == WP_MEDIC_SYRINGE {
        syringe_custom_shader(file, last_revive_ms, now_ms, skills, skill_table)
    } else {
        None
    };
    match shader {
        Some(s) if file.mod_models[1].as_deref() == Some(s) => 2,
        Some(s) if file.mod_models[0].as_deref() == Some(s) => 1,
        _ => 0,
    }
}

/// `PostUpdate`: spawns / animates / hides the first-person viewmodel from the frame's
/// `ViewModelUpdate` + `CameraUpdate`, samples the BSP lightgrid at the eye position, and
/// publishes the muzzle (`tag_flash`) position.
#[allow(clippy::too_many_arguments)]
pub fn sync_viewmodel_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    mut rig: ResMut<ViewModelRig>,
    mut cache: ResMut<WeaponAssetCache>,
    mut anchors: ResMut<MuzzleAnchors>,
    mut asset_params: ViewModelAssetParams,
    mut nodes: Query<(&mut Transform, &mut Visibility)>,
    mut scratch: Local<ViewModelScratch>,
) {
    let rig = &mut *rig;
    let scratch = &mut *scratch;
    let (Some(frame), Some(session), Some(vfs)) = (frame, session, vfs) else {
        return;
    };
    anchors.first_person = None;
    anchors.first_person_b = None;
    anchors.first_person_brass = None;
    if !frame.active {
        if rig.content.is_some() {
            rig.release(&mut commands);
        }
        rig.hide(&mut nodes);
        return;
    }
    let mut camera = None;
    let mut update = None;
    for ev in frame.output.render.iter().rev() {
        match ev {
            CGameRenderEvent::CameraUpdate { .. } if camera.is_none() => camera = Some(ev),
            CGameRenderEvent::ViewModelUpdate { .. } if update.is_none() => update = Some(ev),
            _ => {}
        }
        if camera.is_some() && update.is_some() {
            break;
        }
    }
    let Some(CGameRenderEvent::CameraUpdate {
        origin: eye,
        angles_deg: view_angles,
        scoped,
        binoculars,
        third_person,
        ..
    }) = camera
    else {
        rig.hide(&mut nodes);
        return;
    };
    let ps = session.cgame.prediction.predicted_player_state();
    let snap_ps = session
        .cgame
        .interpolator
        .snap()
        .map_or(ps, |s| &s.player_state);
    let draw_gun = if let Some(c) = cvars.as_deref() {
        let cvar_gen = c.0.generation();
        if scratch.last_cvar_gen != Some(cvar_gen) {
            scratch.draw_gun = c.0.get_i32("cg_drawGun").unwrap_or(1);
            scratch.gun_offset = gun_offset_cvars(&c.0);
            scratch.gun_fov_offset =
                c.0.get_i32("cg_gunFovOffset")
                    .unwrap_or(DEFAULT_GUN_FOV_OFFSET);
            scratch.cg_fov = c.0.get_f32("cg_fov").filter(|v| v.is_finite());
            scratch.last_cvar_gen = Some(cvar_gen);
        }
        scratch.draw_gun
    } else {
        1
    };
    let vm = match update {
        Some(CGameRenderEvent::ViewModelUpdate {
            weapon,
            model_path,
            offset,
            angles_deg,
            ..
        }) => Some((*weapon as i32, model_path.as_str(), *offset, *angles_deg)),
        _ => None,
    };
    let has_snap = session.cgame.interpolator.snap().is_some();
    let effective_weapon = if has_snap {
        ps.weapon
    } else {
        vm.map_or(0, |v| v.0)
    };
    let hide_input = ViewModelHideInput {
        has_update: vm.is_some(),
        third_person: *third_person,
        scoped: *scoped,
        binoculars: *binoculars,
        team: i32::from(ps.persistant[PERS_TEAM]),
        pm_type: ps.pm_type,
        pm_flags: ps.pm_flags,
        e_flags: ps.e_flags,
        hweapon_use: ps.persistant[PERS_HWEAPON_USE] != 0,
        draw_gun,
        weapon: effective_weapon,
    };
    let mounted_tank = mounted_tank_viewmodel_visible(&hide_input);
    // #391: clear stale weapon rigs and anchors when unarmed (preserving explicit mounted-tank).
    let unarmed = !mounted_tank && (effective_weapon <= 0 || vm.is_some_and(|v| v.0 <= 0));
    if unarmed {
        rig.clear_active(&mut commands, &mut nodes);
        rig.spectated_mounted = None;
        rig.hide(&mut nodes);
        return;
    }
    let Some((_, fallback_model, offset, sway)) = vm.filter(|_| !viewmodel_hidden(&hide_input))
    else {
        if !mounted_tank && !is_set_weapon(effective_weapon) {
            rig.spectated_mounted = None;
        }
        rig.hide(&mut nodes);
        return;
    };
    let weapon = effective_weapon;

    cache.sync_vfs(&vfs.vfs);
    let root = *rig
        .root
        .get_or_insert_with(|| spawn_viewmodel_root(&mut commands));
    let following = ps.pm_flags & PMF_FOLLOW != 0;
    let spectating = snap_ps.client_num != session.cgame.state.local_client_num || following;
    let viewed_team = session
        .cgame
        .state
        .players
        .get(&ps.client_num)
        .map(|p| p.team as i32)
        .filter(|&t| t == TEAM_AXIS || t == TEAM_ALLIES)
        .unwrap_or(hide_input.team);
    let now_ms = frame.cg_time_ms;
    let (rig_weapon, team, shader_variant) = if mounted_tank {
        let tank_density = session
            .cgame
            .state
            .tag_parents
            .get(&ps.client_num)
            .and_then(|&parent| {
                session
                    .cgame
                    .interpolated_entities()
                    .iter()
                    .find(|e| e.number == parent)
            })
            .map(|e| e.state.density);
        let browning = mounted_tank_uses_browning(tank_density, viewed_team);
        if browning {
            (MOUNTED_TANK_BROWNING_KEY, TEAM_ALLIES, 0)
        } else {
            (MOUNTED_TANK_MG42_KEY, TEAM_AXIS, 0)
        }
    } else {
        // Sleeves, gloves and team gun skins follow the followed player's team and stolen uniform.
        let skin_base_team = if following {
            viewed_team
        } else {
            hide_input.team
        };
        let variant = if weapon == WP_AMMO || weapon == WP_MEDIC_SYRINGE {
            let assets = cache.weapon(&vfs.vfs, weapon);
            let gs = &session.cgame.state;
            let skills = gs
                .players
                .get(&ps.client_num)
                .map_or([0; 7], |p| p.skill_levels);
            viewmodel_shader_variant(
                weapon,
                &assets.file,
                gs.last_revive_time_ms,
                now_ms,
                &skills,
                gs.skill_levels.as_ref(),
            )
        } else {
            0
        };
        (
            weapon,
            viewmodel_skin_team(skin_base_team, weapon, &ps.powerups),
            variant,
        )
    };
    let vfs_id = Arc::as_ptr(&vfs.vfs) as usize;
    let texture_epoch = asset_params.textures.epoch();
    if rig.vfs_id != vfs_id || rig.texture_epoch != texture_epoch {
        rig.despawn_content(&mut commands);
        rig.vfs_id = vfs_id;
        rig.texture_epoch = texture_epoch;
    }
    if rig.key != Some((rig_weapon, team, shader_variant)) {
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut asset_params.meshes,
            materials: &mut asset_params.materials,
            q3_materials: &mut asset_params.q3_materials,
            material_animations: &mut asset_params.material_animations,
            images: &mut asset_params.images,
            textures: &mut asset_params.textures,
            vfs: Some(&*vfs.vfs),
            shaders: Some(&*vfs.shaders),
            settings: &asset_params.settings,
            // The viewmodel tints its own (uncached) materials in place from the eye position.
            material_cache: None,
        };
        rig.switch_to(
            &mut commands,
            &mut nodes,
            &mut cache,
            &mut ctx,
            &vfs.vfs,
            (rig_weapon, team, shader_variant),
            if mounted_tank { "" } else { fallback_model },
        );
    }

    // Resolve `mountedWeaponAngles` for deployed mortars & bipod MGs (`cg_weapons.c:1724-1744`,
    // #400).
    let local_mounted = session
        .cgame
        .prediction
        .predicted_pmove_state()
        .ext
        .mounted_weapon_angles;
    let mounted_angles = (!mounted_tank)
        .then(|| {
            resolve_mounted_weapon_angles(
                &mut rig.spectated_mounted,
                spectating,
                snap_ps.client_num,
                weapon,
                local_mounted,
                snap_ps.viewangles,
            )
        })
        .flatten();
    let set_active = !mounted_tank && mounted_angles.is_some() && ps.weaponstate != WEAPON_RAISING;
    let (delta_pitch, delta_yaw) = mounted_angles.map_or((0.0, 0.0), |m| {
        (
            angle_normalize_180(m.x - ps.viewangles.x),
            angle_normalize_180(m.y - ps.viewangles.y),
        )
    });

    let ViewModelRig {
        content,
        lerp,
        fired_ms,
        prone_crawl,
        ..
    } = rig;
    let Some(content) = content.as_mut() else {
        return;
    };
    let assets = Arc::clone(&content.assets);

    // Sample the BSP lightgrid at the player's eye position to shade viewmodel hands and weapon
    // (their only lighting: ET's `rgbGen lightingDiffuse` ambient + directed shading, falling
    // back to the flat tint on maps without a lightgrid). Mounted tank MGs also add barrel heat.
    let heat_glow = if mounted_tank {
        barrel_heat_glow(ps.cur_weap_heat)
    } else {
        0.0
    };
    let heat_q = (heat_glow * 31.0).round().clamp(0.0, 31.0) as u8;
    if let Some(bsp) = loaded_map.as_ref().and_then(|m| m.bsp.as_deref()) {
        let dir_sample =
            sample_viewmodel_lightgrid_et(bsp, *eye, asset_params.settings.lightmap_overbright);
        let key = match dir_sample {
            Some((ambient, directed, dir)) => {
                LightgridVariantKey::directional(ambient, directed, dir)
            }
            None => LightgridVariantKey::flat(lightgrid_et_tint(bsp, *eye)),
        };
        if content.last_lightgrid != Some(key) || content.last_heat_q != Some(heat_q) {
            let tint = lightgrid_et_tint(bsp, *eye);
            let heated_dir = dir_sample.map(|(ambient, directed, dir)| {
                (
                    ambient + Vec3::new(heat_glow * 1.1, heat_glow * 0.22, heat_glow * 0.03),
                    directed,
                    dir,
                )
            });
            for (mat, base_tint) in &content.lit_materials {
                mat.apply_lightgrid(
                    heated_base_color(*base_tint, heat_glow),
                    tint,
                    heated_dir,
                    &mut asset_params.materials,
                    &mut asset_params.q3_materials,
                );
            }
            content.last_lightgrid = Some(key);
            content.last_heat_q = Some(heat_q);
        }
    } else if mounted_tank && content.last_heat_q != Some(heat_q) {
        for (mat, base_tint) in &content.lit_materials {
            mat.apply_lightgrid(
                heated_base_color(*base_tint, heat_glow),
                Color::WHITE,
                None,
                &mut asset_params.materials,
                &mut asset_params.q3_materials,
            );
        }
        content.last_heat_q = Some(heat_q);
    }

    // Track `fired_ms` before evaluating parts so `WP_PANZERFAUST` visor part 1 hides after
    // `firedTime + 700 ms` (`cg_weapons.c:1942-1948`, #403) and muzzle flash triggers cleanly.
    let direct_shot = frame
        .output
        .shots
        .iter()
        .rev()
        .find(|s| s.shooter_entity_num == ps.client_num && s.e_flags & EF_ZOOMING == 0);
    let fired_event = if direct_shot.is_some() {
        true
    } else if !frame.output.shots.is_empty() {
        false
    } else if anchors.frame_shooters_recorded {
        anchors.frame_shooters.contains(&ps.client_num)
    } else {
        entity_fired_this_frame(&frame.output, ps.client_num)
    };
    let tank_firing = mounted_tank && (ps.e_flags & EF_FIRING != 0);
    if fired_event
        || (tank_firing
            && fired_ms.is_none_or(|t| now_ms.wrapping_sub(t) >= MUZZLE_FLASH_TIME_MS * 2))
    {
        *fired_ms = Some(now_ms);
    }
    let fired_elapsed_ms = fired_ms.map(|t| now_ms.wrapping_sub(t));

    // Hand / mounted tank MG pose (`CG_CalculateWeaponPosition` / `CG_AddViewWeapon`, #400/#403).
    let view_axis = angles_to_axis(*view_angles);
    let effective_fov = scratch.cg_fov.unwrap_or(session.cgame.view.settings.fov);
    let fov_z = gun_fov_z_offset(effective_fov, scratch.gun_fov_offset);
    let hand = if mounted_tank {
        let (mg_offset, mg_sway, _) = mounted_tank_mg_motion(
            now_ms,
            *fired_ms,
            ps.e_flags & EF_FIRING != 0,
            ps.cur_weap_heat,
        );
        TagPose {
            origin: *eye
                + view_axis * (mg_offset + scratch.gun_offset + glam::Vec3::new(0.0, 0.0, fov_z)),
            axis: angles_to_axis(*view_angles + mg_sway),
        }
    } else {
        let mut hand_origin = *eye;
        let mut hand_angles = *view_angles;
        if set_active && let Some(mounted) = mounted_angles {
            hand_angles.x = mounted.x;
        }
        let prone_factor = prone_crawl.update(ps.e_flags & EF_PRONE_MOVING != 0, now_ms);
        hand_origin += view_axis * prone_crawl_retraction_offset(prone_factor);
        apply_lean_weapon_adjust(
            &mut hand_origin,
            &mut hand_angles,
            *view_angles,
            ps.leanf,
            weapon,
        );
        hand_origin += view_axis * (offset + scratch.gun_offset + glam::Vec3::new(0.0, 0.0, fov_z));
        hand_angles += sway;
        let hand_axis = angles_to_axis(hand_angles);
        if scratch.gun_fov_offset == 0 {
            hand_origin += etl_dynamic_gun_fov_shift(
                effective_fov,
                assets.file.first_person.dyn_fov_90,
                assets.file.first_person.dyn_fov_120,
                hand_axis,
            );
        }
        TagPose {
            origin: hand_origin,
            axis: hand_axis,
        }
    };

    // `CG_WeaponAnimation`: hands frames from `ps->weapAnim` (with binocular raise/lower
    // override, #403; skipped for mounted tank MG).
    let anim_raw = effective_weap_anim(
        ps.weap_anim,
        weapon,
        ps.pm_type,
        ps.weaponstate,
        session.cgame.weapon_selection.binoc_anim_override,
    );
    let (old, cur, backlerp) = if mounted_tank {
        (0, 0, 0.0)
    } else {
        lerp.run(&assets.anims, anim_raw, now_ms);
        (lerp.old_frame, lerp.frame, lerp.backlerp)
    };
    let anim_index = (anim_raw & !etgold_models::ANIM_TOGGLEBIT).max(0) as usize;
    let current_anim = (!mounted_tank)
        .then(|| lerp.animation.and_then(|a| assets.anims.get(a)).copied())
        .flatten();

    let smooth_animations = cached_vl.as_deref().is_some_and(|c| c.0.smooth_animations);
    let mut tag_weapon = None;
    if !mounted_tank && let Some(hands) = content.hands.as_mut() {
        hands.update(
            &mut asset_params.meshes,
            old,
            cur,
            backlerp,
            smooth_animations,
            &mut scratch.positions,
            &mut scratch.normals,
        );
        tag_weapon = hands.tag(content.hands_tag_weapon, old, cur, backlerp);
    }
    let gun_local_pose = tag_weapon.map(|tag| {
        if set_active {
            set_weapon_gun_pose(tag, weapon, delta_pitch)
        } else {
            tag
        }
    });
    if let Some(tag) = gun_local_pose.as_ref()
        && let Ok((mut t, _)) = nodes.get_mut(content.gun_node)
    {
        t.set_if_neq(tag_pose_to_bevy(tag));
    }

    let has_hands = content.hands.is_some();
    let set_mortar_active = set_active && is_set_mortar(weapon);
    let mut mortar_part3_legs: Option<(TagPose, Option<TagPose>, Option<TagPose>)> = None;
    for part in &mut content.parts {
        // Deployed mortar `W_PART_4` / `W_PART_5` attach to `W_PART_3`'s `tag_barrel4` /
        // `tag_barrel5` after `W_PART_3` is posed (`cg_weapons.c:1860-1866`, `2154-2173`, #400).
        if set_mortar_active && matches!(part.index, 3 | 4) {
            continue;
        }
        let raw_tag = content
            .hands
            .as_ref()
            .and_then(|h| h.tag(part.hands_tag, old, cur, backlerp));
        let tag = raw_tag.map(|t| {
            let t = if set_active {
                set_weapon_part_pose(
                    t,
                    weapon,
                    part.index,
                    delta_pitch,
                    delta_yaw,
                    hand.axis,
                    view_axis,
                )
            } else {
                t
            };
            garand_reload_part_pose(t, weapon, part.index, ps.weaponstate)
        });
        let hidden = current_anim.is_some_and(|a| a.hides_part(part.index))
            || part_hidden(
                weapon,
                part.index,
                ps.weaponstate,
                anim_index,
                cur,
                fired_elapsed_ms,
            );
        let visible = !hidden && (tag.is_some() || !has_hands);
        if let Ok((mut t, mut v)) = nodes.get_mut(part.node) {
            if let Some(tag) = &tag {
                t.set_if_neq(tag_pose_to_bevy(tag));
            }
            v.set_if_neq(if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
        if visible {
            let anim = lerp.animation.unwrap_or(weap_anim::IDLE1);
            let (po, pf) = (
                part_frame(&assets.anims, anim, part.index, old),
                part_frame(&assets.anims, anim, part.index, cur),
            );
            part.anim.update(
                &mut asset_params.meshes,
                po,
                pf,
                backlerp,
                smooth_animations,
                &mut scratch.positions,
                &mut scratch.normals,
            );
            if set_mortar_active
                && part.index == 2
                && let Some(part3_pose) = tag
            {
                let leg4 = part.anim.tag(part.mortar_leg_tags[0], po, pf, backlerp);
                let leg5 = part.anim.tag(part.mortar_leg_tags[1], po, pf, backlerp);
                mortar_part3_legs = Some((part3_pose, leg4, leg5));
            }
            if weapon == WP_SATCHEL_DET
                && part.index == 0
                && let Some(sd) = content.satchel_det
            {
                let (in_range, needle_yaw) =
                    satchel_det_indicator(session.cgame.state.satchel_charge_origin, ps.origin);
                if let Some((in_node, out_node)) = sd.rlight_nodes {
                    let rtag = part.anim.tag(sd.tag_rlight, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(in_node) {
                        if let Some(rtag) = &rtag {
                            t.set_if_neq(tag_pose_to_bevy(rtag));
                        }
                        v.set_if_neq(if rtag.is_some() && in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                    if let Ok((mut t, mut v)) = nodes.get_mut(out_node) {
                        if let Some(rtag) = &rtag {
                            t.set_if_neq(tag_pose_to_bevy(rtag));
                        }
                        v.set_if_neq(if rtag.is_some() && !in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                }
                if let Some((in_node, out_node)) = sd.glight_nodes {
                    let gtag = part.anim.tag(sd.tag_glight, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(in_node) {
                        if let Some(gtag) = &gtag {
                            t.set_if_neq(tag_pose_to_bevy(gtag));
                        }
                        v.set_if_neq(if gtag.is_some() && in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                    if let Ok((mut t, mut v)) = nodes.get_mut(out_node) {
                        if let Some(gtag) = &gtag {
                            t.set_if_neq(tag_pose_to_bevy(gtag));
                        }
                        v.set_if_neq(if gtag.is_some() && !in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                }
                if let Some(needle_node) = sd.needle_node {
                    let ntag = part.anim.tag(sd.tag_needle, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(needle_node) {
                        if let Some(ntag) = ntag {
                            let rotated = ntag.compose(&TagPose {
                                origin: glam::Vec3::ZERO,
                                axis: angles_to_axis(glam::Vec3::new(0.0, needle_yaw, 0.0)),
                            });
                            t.set_if_neq(tag_pose_to_bevy(&rotated));
                            v.set_if_neq(Visibility::Inherited);
                        } else {
                            v.set_if_neq(Visibility::Hidden);
                        }
                    }
                }
            }
        }
    }
    if set_mortar_active {
        for part in &mut content.parts {
            if !matches!(part.index, 3 | 4) {
                continue;
            }
            let leg_pose = mortar_part3_legs.and_then(|(part3_pose, leg4, leg5)| {
                let leg_tag = if part.index == 3 { leg4 } else { leg5 };
                leg_tag.map(|lt| part3_pose.compose(&lt)).or_else(|| {
                    content
                        .hands
                        .as_ref()
                        .and_then(|h| h.tag(part.hands_tag, old, cur, backlerp))
                })
            });
            let visible = leg_pose.is_some();
            if let Ok((mut t, mut v)) = nodes.get_mut(part.node) {
                if let Some(pose) = &leg_pose {
                    t.set_if_neq(tag_pose_to_bevy(pose));
                }
                v.set_if_neq(if visible {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if visible {
                let anim = lerp.animation.unwrap_or(weap_anim::IDLE1);
                let (po, pf) = (
                    part_frame(&assets.anims, anim, part.index, old),
                    part_frame(&assets.anims, anim, part.index, cur),
                );
                part.anim.update(
                    &mut asset_params.meshes,
                    po,
                    pf,
                    backlerp,
                    smooth_animations,
                    &mut scratch.positions,
                    &mut scratch.normals,
                );
            }
        }
    }

    // Rifle grenade (`modModels[0]`): hands' `tag_scope` during attach/detach, gun's `tag_flash`
    // with muzzle offset when loaded outside attach/detach (`cg_weapons.c:2249-2326`, #389).
    if let Some((tag_idx, node)) = content.rifle_grenade {
        let attachment = if mounted_tank {
            RifleGrenadeAttachment::Hidden
        } else {
            rifle_grenade_attachment(weapon, anim_index, ps, snap_ps)
        };
        let pose = match attachment {
            RifleGrenadeAttachment::Hidden => None,
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames,
            } => {
                let (g_old, g_cur) = if clamp_detach_frames {
                    clamp_rifle_grenade_detach_frames(&assets.anims, old, cur)
                } else {
                    (old, cur)
                };
                content
                    .hands
                    .as_ref()
                    .and_then(|h| h.tag(tag_idx, g_old, g_cur, backlerp))
            }
            RifleGrenadeAttachment::GunMuzzle { offset } => content
                .flash_tag
                .map(|ft| {
                    rifle_grenade_muzzle_pose(
                        gun_local_pose.unwrap_or(TagPose::IDENTITY),
                        ft,
                        offset,
                    )
                })
                .or_else(|| {
                    content
                        .hands
                        .as_ref()
                        .and_then(|h| h.tag(tag_idx, old, cur, backlerp))
                }),
        };
        if let Ok((mut t, mut v)) = nodes.get_mut(node) {
            if let Some(pose) = &pose {
                t.set_if_neq(tag_pose_to_bevy(pose));
            }
            v.set_if_neq(if pose.is_some() {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
    }

    let flash_tag = content.flash_tag;
    let flash_on = (mounted_tank || weapon_draws_muzzle_flash_model(weapon))
        && fired_ms.is_some_and(|t| t == now_ms || now_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS);
    // `cent->akimboFire`: `EV_FIRE_WEAPONB` fired the hands' `tag_flash` / `tag_brass`.
    let fire_hand = match direct_shot {
        Some(shot) if shot.hand == etgold_cgame::ShotHand::AkimboLeft => 1,
        Some(shot) if shot.hand == etgold_cgame::ShotHand::Main && !shot.last_shot => 0,
        _ => usize::from(anchors.akimbo_fire(ps.client_num)),
    };
    // `angles[ROLL] = crandom() * 10`.
    let roll = ((now_ms.wrapping_mul(7919)).rem_euclid(2001) as f32) / 100.0 - 10.0;
    let flash_pose = |tag: &TagPose| {
        let rolled = tag.compose(&TagPose {
            origin: glam::Vec3::ZERO,
            axis: angles_to_axis(glam::Vec3::new(0.0, 0.0, roll)),
        });
        let scale = if mounted_tank {
            MOUNTED_TANK_FLASH_SCALE
        } else {
            flash_scale(assets.file.first_person.flash_scale)
        };
        tag_pose_to_bevy(&rolled).with_scale(Vec3::splat(scale))
    };
    let akimbo_tags = content.akimbo.map(|a| {
        a.tags.map(|i| {
            content
                .hands
                .as_ref()
                .and_then(|h| h.tag(i, old, cur, backlerp))
        })
    });
    if let (Some(akimbo), Some(tags)) = (content.akimbo, akimbo_tags) {
        for hand in 0..2 {
            if let Ok((mut t, mut v)) = nodes.get_mut(akimbo.nodes[hand]) {
                match &tags[hand] {
                    Some(tag) if flash_on && hand == fire_hand => {
                        t.set_if_neq(flash_pose(tag));
                        v.set_if_neq(Visibility::Inherited);
                    }
                    _ => {
                        v.set_if_neq(Visibility::Hidden);
                    }
                }
            }
        }
    } else if let Some(tag) = flash_tag.as_ref()
        && let Ok((mut t, mut v)) = nodes.get_mut(content.flash_node)
    {
        if flash_on {
            t.set_if_neq(flash_pose(tag));
            v.set_if_neq(Visibility::Inherited);
        } else {
            v.set_if_neq(Visibility::Hidden);
        }
    }

    // Root: hand / mounted tank MG pose compressed toward the eye.
    if let Ok((mut t, mut v)) = nodes.get_mut(root) {
        t.set_if_neq(Transform {
            translation: et_to_bevy_pos(depth_compress(*eye, hand.origin, VIEWMODEL_DEPTH_SCALE)),
            rotation: et_axis_to_bevy_rotation(hand.axis),
            scale: Vec3::splat(VIEWMODEL_DEPTH_SCALE),
        });
        v.set_if_neq(Visibility::Inherited);
    }

    // Uncompressed muzzle for the muzzle flash VFX / dynamic light.
    let gun = match &gun_local_pose {
        Some(tag) => hand.compose(tag),
        None => hand,
    };
    let bevy_muzzle = |pose: TagPose| et_anchor_to_bevy(pose.origin, pose.axis.x_axis);
    if let Some(tags) = &akimbo_tags {
        if let Some(tag) = &tags[0] {
            let (pos, dir) = bevy_muzzle(hand.compose(tag));
            anchors.first_person = Some((ps.client_num, pos, dir));
        }
        anchors.first_person_b = tags[1].as_ref().map(|tag| bevy_muzzle(hand.compose(tag)));
    } else if let Some(tag) = &flash_tag {
        let (pos, dir) = bevy_muzzle(gun.compose(tag));
        anchors.first_person = Some((ps.client_num, pos, dir));
    }
    // `CG_MachineGunEjectBrass` (`isSelfFirstPerson`): the hands' `tag_brass` (`tag_brass2` for
    // the akimbo `EV_FIRE_WEAPON` hand) plus `firstPerson.ejectBrassOffset`.
    if let Some((func, offset)) = content.brass {
        let points = content.hands_tag_brass.map(|i| {
            if let Some(local) = content.mounted_brass {
                return hand.origin + hand.axis * local;
            }
            let tag = content
                .hands
                .as_ref()
                .and_then(|h| h.tag(i, old, cur, backlerp));
            let origin = tag.map_or(hand.origin, |t| hand.compose(&t).origin);
            first_person_brass_point(origin, view_axis, offset)
        });
        let brass_weapon = if mounted_tank {
            if rig_weapon == MOUNTED_TANK_BROWNING_KEY {
                WP_MOBILE_BROWNING
            } else {
                WP_MOBILE_MG42
            }
        } else {
            weapon
        };
        anchors.first_person_brass = Some(FirstPersonBrass {
            client: ps.client_num,
            func,
            weapon: brass_weapon,
            e_flags: ps.e_flags,
            points,
            axis: view_axis,
            velocity: ps.velocity,
            origin: ps.origin,
            third_person_offset: assets
                .file
                .third_person
                .eject_brass_offset
                .map_or(glam::Vec3::ZERO, glam::Vec3::from),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible() -> ViewModelHideInput {
        ViewModelHideInput {
            has_update: true,
            team: TEAM_AXIS,
            draw_gun: 1,
            weapon: 3,
            ..ViewModelHideInput::default()
        }
    }

    #[test]
    fn first_person_flash_and_brass_tags_follow_cg_add_player_weapon() {
        // Akimbos: `EV_FIRE_WEAPON` (slot 0) uses `tag_flash2` / `tag_brass2`.
        assert_eq!(
            first_person_hand_tags(true),
            (["tag_flash2", "tag_flash"], ["tag_brass2", "tag_brass"])
        );
        assert_eq!(first_person_hand_tags(false).1, ["tag_brass", "tag_brass"]);
        // `firstPerson.ejectBrassOffset` is forward / right / up of the view.
        let axis = angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0));
        let p = first_person_brass_point(glam::Vec3::ZERO, axis, glam::Vec3::new(2.0, 3.0, 4.0));
        assert!((p - glam::Vec3::new(3.0, 2.0, 4.0)).length() < 1e-4, "{p}");
        assert!(weapon_entry(35).attributes & ATTRIBUT_AKIMBO != 0);
        assert!(weapon_entry(2).attributes & ATTRIBUT_AKIMBO == 0);
    }

    #[test]
    fn disguise_flips_first_person_skins_except_for_the_satchel() {
        let mut powerups = [0; 16];
        assert_eq!(viewmodel_skin_team(TEAM_AXIS, 8, &powerups), TEAM_AXIS);
        powerups[PW_OPS_DISGUISED] = 1;
        assert_eq!(viewmodel_skin_team(TEAM_AXIS, 8, &powerups), TEAM_ALLIES);
        assert_eq!(viewmodel_skin_team(TEAM_ALLIES, 3, &powerups), TEAM_AXIS);
        assert_eq!(
            viewmodel_skin_team(TEAM_ALLIES, WP_SATCHEL, &powerups),
            TEAM_ALLIES
        );
        assert_eq!(
            viewmodel_skin_team(TEAM_SPECTATOR, 8, &powerups),
            TEAM_SPECTATOR
        );
    }

    #[test]
    fn rifle_grenade_visibility_and_attachment_follow_ammo_switch_and_animation() {
        // #389: match `cg_weapons.c:2249-2326` for both Carbine/M7 and Kar98/GPG40.
        for w in [WP_KAR98, WP_CARBINE, WP_GPG40, WP_M7] {
            assert!(carries_rifle_grenade_mod(w));
        }
        assert!(!carries_rifle_grenade_mod(3));
        assert!(!carries_rifle_grenade_mod(WP_GARAND));

        let loaded_ps = |weapon: i32| {
            let mut ps = etgold_net::PlayerState {
                weapon,
                next_weapon: weapon,
                ..etgold_net::PlayerState::default()
            };
            let ammo_idx = weapon_entry(WP_GPG40).ammo_index as usize;
            let m7_idx = weapon_entry(WP_M7).ammo_index as usize;
            ps.ammo[ammo_idx] = 2;
            ps.ammo[m7_idx] = 2;
            ps.ammoclip[weapon_entry(WP_GPG40).clip_index as usize] = 1;
            ps.ammoclip[weapon_entry(WP_M7).clip_index as usize] = 1;
            ps
        };

        // Loaded launchers attach to gun `tag_flash` during IDLE1/IDLE2/RAISE/DROP, and to hands
        // `tag_scope` during ALTSWITCHFROM/ALTSWITCHTO; hide during ATTACK2 and when empty dropping.
        for launcher in [WP_GPG40, WP_M7] {
            let ps = loaded_ps(launcher);
            assert!(matches!(
                rifle_grenade_attachment(launcher, weap_anim::IDLE2, &ps, &ps),
                RifleGrenadeAttachment::GunMuzzle { .. }
            ));
            assert!(matches!(
                rifle_grenade_attachment(launcher, weap_anim::RAISE, &ps, &ps),
                RifleGrenadeAttachment::GunMuzzle { .. }
            ));
            assert!(matches!(
                rifle_grenade_attachment(launcher, weap_anim::DROP, &ps, &ps),
                RifleGrenadeAttachment::GunMuzzle { .. }
            ));
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::ATTACK2, &ps, &ps),
                RifleGrenadeAttachment::Hidden
            );
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHFROM, &ps, &ps),
                RifleGrenadeAttachment::HandsScope {
                    clamp_detach_frames: false,
                }
            );
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHTO, &ps, &ps),
                RifleGrenadeAttachment::HandsScope {
                    clamp_detach_frames: launcher == WP_M7,
                }
            );

            // Empty launcher dropping after fire hides the grenade.
            let mut empty_drop = ps.clone();
            empty_drop.weaponstate = WEAPON_DROPPING;
            empty_drop.ammoclip[weapon_entry(launcher).clip_index as usize] = 0;
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::DROP, &empty_drop, &ps),
                RifleGrenadeAttachment::Hidden
            );

            // Respawned flag hides the grenade.
            let mut respawned = ps.clone();
            respawned.pm_flags |= PMF_RESPAWNED;
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::IDLE2, &respawned, &ps),
                RifleGrenadeAttachment::Hidden
            );

            // No rifle-grenade ammo at all hides the grenade.
            let empty_snap = etgold_net::PlayerState::default();
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::IDLE2, &ps, &empty_snap),
                RifleGrenadeAttachment::Hidden
            );

            // Outgoing switch away from launcher keeps loaded grenade on DROP, but guards attach/detach.
            let mut switching = ps.clone();
            switching.next_weapon = 3;
            assert!(matches!(
                rifle_grenade_attachment(launcher, weap_anim::DROP, &switching, &ps),
                RifleGrenadeAttachment::GunMuzzle { .. }
            ));
            assert_eq!(
                rifle_grenade_attachment(launcher, weap_anim::ALTSWITCHFROM, &switching, &ps),
                RifleGrenadeAttachment::Hidden
            );
        }

        // Base rifles (Kar98 / Carbine) only show the grenade on hands `tag_scope` during
        // attach/detach, with Carbine clamping carried-over detach frames to `IDLE2`.
        for rifle in [WP_KAR98, WP_CARBINE] {
            let ps = loaded_ps(rifle);
            assert_eq!(
                rifle_grenade_attachment(rifle, weap_anim::ALTSWITCHTO, &ps, &ps),
                RifleGrenadeAttachment::HandsScope {
                    clamp_detach_frames: rifle == WP_CARBINE,
                }
            );
            assert_eq!(
                rifle_grenade_attachment(rifle, weap_anim::ALTSWITCHFROM, &ps, &ps),
                RifleGrenadeAttachment::HandsScope {
                    clamp_detach_frames: false,
                }
            );
            assert_eq!(
                rifle_grenade_attachment(rifle, weap_anim::IDLE1, &ps, &ps),
                RifleGrenadeAttachment::Hidden
            );
            assert_eq!(
                rifle_grenade_attachment(rifle, weap_anim::RAISE, &ps, &ps),
                RifleGrenadeAttachment::Hidden
            );
        }

        // Verify muzzle-space offsets differ for GPG40 vs M7 and frame clamping targets IDLE2.
        let gpg_ps = loaded_ps(WP_GPG40);
        let RifleGrenadeAttachment::GunMuzzle { offset: gpg_off } =
            rifle_grenade_attachment(WP_GPG40, weap_anim::IDLE2, &gpg_ps, &gpg_ps)
        else {
            panic!("expected GunMuzzle for GPG40");
        };
        let m7_ps = loaded_ps(WP_M7);
        let RifleGrenadeAttachment::GunMuzzle { offset: m7_off } =
            rifle_grenade_attachment(WP_M7, weap_anim::IDLE2, &m7_ps, &m7_ps)
        else {
            panic!("expected GunMuzzle for M7");
        };
        assert!((gpg_off - glam::Vec3::new(-0.63, 0.06, -0.74)).length() < 1e-5);
        assert!((m7_off - glam::Vec3::new(14.06, 0.31, 0.91)).length() < 1e-5);
        let pose = rifle_grenade_muzzle_pose(
            TagPose::IDENTITY,
            TagPose {
                origin: glam::Vec3::new(10.0, 0.0, 0.0),
                axis: glam::Mat3::IDENTITY,
            },
            m7_off,
        );
        assert!((pose.origin - (glam::Vec3::new(10.0, 0.0, 0.0) + m7_off)).length() < 1e-5);

        let mut anims = vec![WeaponAnimation::default(); 13];
        anims[weap_anim::IDLE2].first_frame = 40;
        anims[weap_anim::ALTSWITCHTO].first_frame = 80;
        anims[weap_anim::ALTSWITCHTO].num_frames = 20;
        assert_eq!(clamp_rifle_grenade_detach_frames(&anims, 10, 85), (40, 85));
        assert_eq!(clamp_rifle_grenade_detach_frames(&anims, 82, 120), (82, 40));
    }

    #[test]
    fn scope_mods_gun_offsets_and_flash_scale() {
        // K43 / Garand (scopable, scoped) carry the scope and silencer `modModel`s.
        assert!(carries_scope_mods(31));
        assert!(carries_scope_mods(41));
        assert!(carries_scope_mods(25));
        assert!(!carries_scope_mods(8), "Thompson");
        assert_eq!(mod_model_attachments(25)[0].1, "tag_scope2");
        assert_eq!(mod_model_attachments(31)[0].1, "tag_scope");
        assert_eq!(mod_model_attachments(31)[1].1, "tag_flash");
        // The adjustment keeps the tag frame for untouched slots.
        let tag = TagPose {
            origin: glam::Vec3::new(1.0, 2.0, 3.0),
            axis: glam::Mat3::IDENTITY,
        };
        assert_eq!(adjusted_mod_tag(tag, 31, 0).origin, tag.origin);
        let shifted = adjusted_mod_tag(tag, 25, 0);
        assert!((shifted.origin - glam::Vec3::new(1.0, 1.8, 3.4)).length() < 1e-5);
        assert_eq!(flash_scale(None), 1.0);
        assert_eq!(flash_scale(Some(0.0)), 1.0);
        assert_eq!(flash_scale(Some(0.6)), 0.6);
        let mut cvars = etgold_cvar::CvarRegistry::default();
        assert_eq!(gun_offset_cvars(&cvars), glam::Vec3::ZERO);
        cvars
            .register("cg_gun_x", "2", etgold_cvar::CvarFlags::empty())
            .unwrap();
        cvars
            .register("cg_gunZ", "-1.5", etgold_cvar::CvarFlags::empty())
            .unwrap();
        assert_eq!(gun_offset_cvars(&cvars), glam::Vec3::new(2.0, 0.0, -1.5));
    }

    #[test]
    fn hide_rules_follow_cg_add_view_weapon() {
        assert!(!viewmodel_hidden(&visible()));
        let cases: [fn(&mut ViewModelHideInput); 12] = [
            |i: &mut ViewModelHideInput| i.has_update = false,
            |i: &mut ViewModelHideInput| i.third_person = true,
            |i: &mut ViewModelHideInput| i.scoped = true,
            |i: &mut ViewModelHideInput| i.binoculars = true,
            |i: &mut ViewModelHideInput| i.team = TEAM_SPECTATOR,
            |i: &mut ViewModelHideInput| i.pm_type = PM_INTERMISSION,
            |i: &mut ViewModelHideInput| i.pm_flags = PMF_LIMBO,
            |i: &mut ViewModelHideInput| i.hweapon_use = true,
            |i: &mut ViewModelHideInput| i.e_flags = EF_MG42_ACTIVE,
            |i: &mut ViewModelHideInput| i.e_flags = EF_ZOOMING,
            |i: &mut ViewModelHideInput| i.draw_gun = 0,
            |i: &mut ViewModelHideInput| i.weapon = 0,
        ];
        for f in cases {
            let mut i = visible();
            f(&mut i);
            assert!(viewmodel_hidden(&i), "{i:?}");
        }
        // `cg_drawGun 2`: knife and grenades stay, the MP40 goes.
        let mut i = visible();
        i.draw_gun = 2;
        assert!(viewmodel_hidden(&i));
        i.weapon = 1;
        assert!(!viewmodel_hidden(&i));
        i.weapon = 4;
        assert!(!viewmodel_hidden(&i));
    }

    #[test]
    fn depth_compression_preserves_view_direction() {
        let eye = glam::Vec3::new(10.0, -5.0, 40.0);
        let p = glam::Vec3::new(30.0, 0.0, 30.0);
        let c = depth_compress(eye, p, VIEWMODEL_DEPTH_SCALE);
        assert!(((c - eye).normalize() - (p - eye).normalize()).length() < 1e-5);
        assert!(((c - eye).length() - (p - eye).length() * VIEWMODEL_DEPTH_SCALE).abs() < 1e-4);
        // The nearest geometry ET draws (r_znear 3) stays in front of the near plane.
        const { assert!(3.0 * VIEWMODEL_DEPTH_SCALE >= LIVE_CAMERA_NEAR - 1e-6) };
    }

    #[test]
    fn part_blend_outs() {
        // Pistol left hand only while reloading.
        assert!(part_hidden(7, 3, 0, weap_anim::IDLE1, 0, None));
        assert!(!part_hidden(
            7,
            3,
            WEAPON_RELOADING,
            weap_anim::RELOAD1,
            20,
            None
        ));
        assert!(!part_hidden(7, 0, 0, weap_anim::IDLE1, 0, None));
        // Panzerfaust right hand only while dropping; visor part 1 hides 700 ms after firing (#403).
        assert!(part_hidden(5, 4, 0, weap_anim::IDLE1, 0, None));
        assert!(!part_hidden(
            5,
            4,
            WEAPON_DROPPING,
            weap_anim::DROP,
            0,
            None
        ));
        assert!(!part_hidden(
            WP_PANZERFAUST,
            1,
            WEAPON_FIRING,
            weap_anim::ATTACK1,
            0,
            Some(700)
        ));
        assert!(part_hidden(
            WP_PANZERFAUST,
            1,
            WEAPON_FIRING,
            weap_anim::ATTACK1,
            0,
            Some(701)
        ));
        assert!(!part_hidden(
            WP_PANZERFAUST,
            1,
            0,
            weap_anim::IDLE1,
            0,
            Some(1200)
        ));
        // Garand / Garand Scope parts 3 & 5 hidden outside `WEAPON_RELOADING` (#403).
        for garand in [WP_GARAND, WP_GARAND_SCOPE] {
            for part in [3, 5] {
                assert!(part_hidden(garand, part, 0, weap_anim::IDLE1, 0, None));
                assert!(!part_hidden(
                    garand,
                    part,
                    WEAPON_RELOADING,
                    weap_anim::RELOAD1,
                    10,
                    None
                ));
            }
        }
        // Thompson reload pop.
        assert!(part_hidden(
            8,
            1,
            WEAPON_RELOADING,
            weap_anim::RELOAD1,
            30,
            None
        ));
        assert!(!part_hidden(
            8,
            1,
            WEAPON_RELOADING,
            weap_anim::RELOAD1,
            40,
            None
        ));
        assert!(!part_hidden(3, 2, 0, weap_anim::IDLE1, 0, None));
    }

    /// Regression: the first-person Thompson and gloves rendered untextured white / grey because
    /// Bevy's sun + PBR specular (and the gun's hint-derived metallic) swamped their dark stock
    /// textures. Lit viewmodel surfaces are lightgrid-only (ET `rgbGen lightingDiffuse`): unlit,
    /// textures kept, shaded from the lightgrid sample at the eye.
    #[test]
    fn lit_viewmodel_materials_are_lightgrid_only_and_keep_their_textures() {
        use super::super::material::{Q3_EXP_DIR_LIGHTGRID, Q3EnhancedKey};
        use super::super::models::model_material_q3;
        use etgold_shader::ShaderLibrary;

        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r"
            models/weapons2/thompson/thompson_la
            {
                {
                    map textures/effects/envmap_slate.tga
                    rgbGen lightingdiffuse
                    tcGen environment
                }
                {
                    map models/weapons2/thompson/thompson_la_yd.tga
                    blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                    rgbGen lightingdiffuse
                }
            }
            models/weapons2/mp40/f_mp40
            {
                cull none
                {
                    map models/weapons2/mp40/f_mp40.tga
                    blendFunc GL_ONE GL_ONE
                }
            }
            ",
        );
        let root =
            std::env::temp_dir().join(format!("etgold_viewmodel_lit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for path in [
            "textures/effects/envmap_slate.png",
            "models/weapons2/thompson/thompson_la_yd.png",
            "models/weapons2/mp40/hand16.png",
            "models/weapons2/mp40/f_mp40.png",
        ] {
            let full = root.join("etmain").join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            image::RgbaImage::from_pixel(4, 4, image::Rgba([60, 40, 20, 255]))
                .save(&full)
                .expect("write texture fixture");
        }
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
            .expect("mount temp VFS");

        let mut meshes = Assets::<Mesh>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut images = Assets::<Image>::default();
        let mut textures = TextureCache::default();
        let settings = RenderSettings::default();
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut meshes,
            materials: &mut std_mats,
            q3_materials: &mut q3_mats,
            material_animations: &mut anims,
            images: &mut images,
            textures: &mut textures,
            vfs: Some(&vfs),
            shaders: Some(&lib),
            settings: &settings,
            material_cache: None,
        };

        let mut lit = Vec::new();
        for shader in [
            "models/weapons2/thompson/thompson_la.tga",
            "models/weapons2/mp40/hand16.tga",
            "models/weapons2/mp40/f_mp40",
        ] {
            let material = model_material_q3(&mut ctx, shader).expect(shader);
            collect_lit_material(&material, &mut ctx, &mut lit);
        }
        // The additive muzzle flash stays fullbright and untouched.
        assert_eq!(lit.len(), 2);

        let (ambient, directed, dir) = (Vec3::splat(0.3), Vec3::splat(0.5), Vec3::Y);
        for (material, base) in &lit {
            material.apply_lightgrid(
                *base,
                Color::srgb(0.5, 0.5, 0.5),
                Some((ambient, directed, dir)),
                ctx.materials,
                ctx.q3_materials,
            );
            let ModelMaterial::Enhanced(h) = material else {
                panic!("expected Q3EnhancedMaterial viewmodel surfaces");
            };
            let mat = ctx.q3_materials.get(h).expect("viewmodel material");
            // No sun / ambient / specular on top of the lightgrid.
            assert!(mat.base.unlit);
            let base_texture = mat.base.base_color_texture.as_ref().expect("base texture");
            assert!(ctx.images.get(base_texture).is_some());
            // Lightgrid shading is active via uniform flags without splitting shader permutations.
            assert_ne!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
            assert_eq!(
                mat.extension.params.exp_lg_ambient,
                Vec4::new(0.3, 0.3, 0.3, 1.0)
            );
            assert_eq!(
                Q3EnhancedKey::from(&mat.extension),
                Q3EnhancedKey::default()
            );
        }
        // The scripted gun keeps its composited texture stage.
        let ModelMaterial::Enhanced(gun) = &lit[0].0 else {
            unreachable!()
        };
        let gun = ctx.q3_materials.get(gun).expect("gun");
        assert!(gun.extension.layer0_texture.is_some());
        assert!(gun.extension.params.light_params.y > 0.5);

        // Maps without a lightgrid fall back to the flat tint (still lightgrid-only).
        let (hands, base) = &lit[1];
        hands.apply_lightgrid(
            *base,
            Color::srgb(0.5, 0.5, 0.5),
            None,
            ctx.materials,
            ctx.q3_materials,
        );
        let ModelMaterial::Enhanced(h) = hands else {
            unreachable!()
        };
        let mat = ctx.q3_materials.get(h).expect("hands");
        assert!(mat.base.unlit);
        assert_eq!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
        assert!((mat.base.base_color.to_srgba().red - 0.5).abs() < 1e-4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pose_key_merges_lerps_that_evaluate_to_one_frame() {
        // #218: a held frame keeps one vertex cache key however `backlerp` drifts.
        assert_eq!(pose_key(4, 4, 0.3), pose_key(4, 4, 0.7));
        assert_eq!(pose_key(2, 5, 0.0), pose_key(5, 5, 0.42));
        assert_eq!(pose_key(2, 5, 1.0), pose_key(2, 2, 0.0));
        assert_ne!(pose_key(2, 5, 0.25), pose_key(2, 5, 0.5));
    }

    #[test]
    fn smooth_viewmodel_pose_key_resolves_subframe_backlerp_and_skips_held_frames() {
        // Two 360 Hz frames (~2.78 ms apart inside a 50 ms keyframe -> backlerp delta ~0.055)
        // collapse in coarse 12-step quantization (~0.083 step), but resolve cleanly when
        // `r_expSmoothAnimations` is enabled.
        let b0 = 0.50;
        let b1 = 0.52;
        assert_eq!(
            pose_key_with_smooth(2, 3, b0, false),
            pose_key_with_smooth(2, 3, b1, false)
        );
        assert_ne!(
            pose_key_with_smooth(2, 3, b0, true),
            pose_key_with_smooth(2, 3, b1, true)
        );
        // Held single-frame poses still deduplicate cleanly, and NaN degrades safely to frame.
        assert_eq!(
            pose_key_with_smooth(4, 4, 0.25, true),
            pose_key_with_smooth(4, 4, 0.75, true)
        );
        assert_eq!(pose_key_with_smooth(2, 5, f32::NAN, true), (5, 5, 0));
    }

    #[derive(Resource, Default)]
    struct RootVisibilityChanges(usize);

    #[test]
    fn hidden_viewmodel_visibility_is_not_rewritten_every_frame() {
        // #218: `sync_live_camera_system` no longer forces `Inherited` before
        // `sync_viewmodel_system` hides a scoped viewmodel again, every frame.
        use crate::bridge::world::{ZoomOverlayState, sync_live_camera_system};
        use etgold_cgame::WeaponId;
        use etgold_shader::ShaderLibrary;

        let root_dir =
            std::env::temp_dir().join(format!("etgold_viewmodel_vis_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_dir);
        std::fs::create_dir_all(root_dir.join("etmain")).expect("mkdir");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root_dir, "", "etmain"))
            .expect("mount temp VFS");

        let mut frame = LiveFrame {
            active: true,
            ..Default::default()
        };
        frame.output.render.push(CGameRenderEvent::CameraUpdate {
            origin: glam::Vec3::ZERO,
            angles_deg: glam::Vec3::ZERO,
            fov_x_deg: 90.0,
            fov_y_deg: 73.7,
            leanf: 0.0,
            scoped: true,
            binoculars: false,
            zoom_sensitivity: 1.0,
            third_person: false,
        });
        frame.output.render.push(CGameRenderEvent::ViewModelUpdate {
            weapon: WeaponId::Mp40,
            model_path: String::new(),
            offset: glam::Vec3::ZERO,
            angles_deg: glam::Vec3::ZERO,
            crosshair_spread: 0.0,
        });

        let mut app = App::new();
        app.insert_resource(frame)
            .insert_resource(MapVfsResource {
                vfs: Arc::new(vfs),
                shaders: Arc::new(ShaderLibrary::default()),
            })
            .init_resource::<ClientGameSession>()
            .init_resource::<ZoomOverlayState>()
            .init_resource::<ViewModelRig>()
            .init_resource::<WeaponAssetCache>()
            .init_resource::<MuzzleAnchors>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<Assets<Image>>()
            .init_resource::<TextureCache>()
            .init_resource::<RenderSettings>()
            .init_resource::<RootVisibilityChanges>()
            .add_systems(
                Update,
                (
                    sync_live_camera_system,
                    sync_viewmodel_system,
                    |q: Query<Ref<Visibility>, With<FirstPersonViewModel>>,
                     mut changes: ResMut<RootVisibilityChanges>| {
                        changes.0 += q.iter().filter(|v| v.is_changed()).count();
                    },
                )
                    .chain(),
            );
        let root = app
            .world_mut()
            .spawn((
                FirstPersonViewModel,
                Transform::IDENTITY,
                Visibility::Hidden,
            ))
            .id();
        app.world_mut().resource_mut::<ViewModelRig>().root = Some(root);
        app.update();
        let after_first = app.world().resource::<RootVisibilityChanges>().0;
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(
            *app.world().get::<Visibility>(root).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            app.world().resource::<RootVisibilityChanges>().0,
            after_first,
            "a scoped viewmodel must stay hidden without per-frame visibility writes"
        );
        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[test]
    fn spawn_viewmodel_root_inserts_first_person_viewmodel_marker() {
        let mut app = App::new();
        app.add_systems(Startup, |mut commands: Commands| {
            let _ = spawn_viewmodel_root(&mut commands);
        });
        app.update();
        let world = app.world_mut();
        let mut q = world.query_filtered::<Entity, With<FirstPersonViewModel>>();
        assert_eq!(q.iter(world).count(), 1);
    }

    #[test]
    fn mounted_tank_viewmodel_is_visible_and_animates_recoil_and_heat() {
        // #318 item 21: `EF_MOUNTEDTANK` renders the first-person mounted tank MG even when the
        // handheld weapon is 0 or `cg_drawGun 2` is set.
        let mut i = visible();
        i.e_flags = EF_MOUNTEDTANK;
        i.weapon = 0;
        i.draw_gun = 2;
        assert!(mounted_tank_viewmodel_visible(&i));
        assert!(!viewmodel_hidden(&i));

        // Still hidden in third person, dead, scoped, binoculars, or `cg_drawGun 0`.
        for hide in [
            |x: &mut ViewModelHideInput| x.third_person = true,
            |x: &mut ViewModelHideInput| x.pm_type = PM_DEAD,
            |x: &mut ViewModelHideInput| x.e_flags |= EF_DEAD,
            |x: &mut ViewModelHideInput| x.scoped = true,
            |x: &mut ViewModelHideInput| x.binoculars = true,
            |x: &mut ViewModelHideInput| x.draw_gun = 0,
        ] {
            let mut c = i;
            hide(&mut c);
            assert!(!mounted_tank_viewmodel_visible(&c), "{c:?}");
            assert!(viewmodel_hidden(&c), "{c:?}");
        }

        // Tank `density & 8` selects Browning; team fallback picks Allied Browning / Axis MG42.
        assert!(mounted_tank_uses_browning(Some(8), TEAM_AXIS));
        assert!(!mounted_tank_uses_browning(Some(0), TEAM_ALLIES));
        assert!(mounted_tank_uses_browning(None, TEAM_ALLIES));
        assert!(!mounted_tank_uses_browning(None, TEAM_AXIS));
        assert!(!mounted_tank_mg_model_candidates(true).is_empty());
        assert!(!mounted_tank_mg_model_candidates(false).is_empty());

        // Firing kicks the gun backward and adds pitch/roll jitter; high heat produces glow.
        let (rest_off, rest_sway, cold_glow) = mounted_tank_mg_motion(1000, None, false, 0);
        assert_eq!(rest_off, MOUNTED_TANK_MG_OFFSET);
        assert_eq!(rest_sway, glam::Vec3::ZERO);
        assert_eq!(cold_glow, 0.0);

        let (fire_off, fire_sway, hot_glow) = mounted_tank_mg_motion(1010, Some(1000), true, 255);
        assert!(fire_off.x < rest_off.x, "firing must recoil backward");
        assert!(fire_sway.length() > 0.0, "firing must jitter the gun");
        assert!((hot_glow - 1.0).abs() < 1e-4, "max heat glow: {hot_glow}");
    }

    #[test]
    fn pmf_follow_shows_followed_players_viewmodel_when_alive() {
        // #318 item 23: spectators and limbo players following a live player see their weapon.
        let mut spec_follow = visible();
        spec_follow.team = TEAM_SPECTATOR;
        spec_follow.pm_flags = PMF_FOLLOW;
        assert!(!viewmodel_hidden(&spec_follow));

        let mut limbo_follow = visible();
        limbo_follow.pm_flags = PMF_LIMBO | PMF_FOLLOW;
        assert!(!viewmodel_hidden(&limbo_follow));

        // Following a player manning a tank also renders the mounted tank MG.
        let mut tank_follow = spec_follow;
        tank_follow.e_flags = EF_MOUNTEDTANK;
        tank_follow.weapon = 0;
        assert!(mounted_tank_viewmodel_visible(&tank_follow));
        assert!(!viewmodel_hidden(&tank_follow));

        // Free-roaming spectators and unfollowed limbo players remain hidden.
        let mut free_spec = visible();
        free_spec.team = TEAM_SPECTATOR;
        assert!(viewmodel_hidden(&free_spec));
        let mut unfollowed_limbo = visible();
        unfollowed_limbo.pm_flags = PMF_LIMBO;
        assert!(viewmodel_hidden(&unfollowed_limbo));

        // Following a dead or intermission target still hides the viewmodel.
        let mut dead_follow = spec_follow;
        dead_follow.pm_type = PM_DEAD;
        assert!(viewmodel_hidden(&dead_follow));
        let mut ef_dead_follow = spec_follow;
        ef_dead_follow.e_flags = EF_DEAD;
        assert!(viewmodel_hidden(&ef_dead_follow));
        let mut intermission_follow = spec_follow;
        intermission_follow.pm_type = PM_INTERMISSION;
        assert!(viewmodel_hidden(&intermission_follow));
    }

    #[test]
    fn mounted_tank_mg_populates_brass_and_flamethrower_exempts_flash_model() {
        // #399: mounted tank MG populates `EjectBrassFunc::MachineGun` brass anchor.
        let empty = etgold_models::WeaponFile::default();
        assert_eq!(
            mounted_tank_mg_brass(&empty),
            (EjectBrassFunc::MachineGun, glam::Vec3::ZERO)
        );
        let mut custom = etgold_models::WeaponFile::default();
        custom.first_person.eject_brass_offset = Some([2.0, -3.0, 1.0]);
        assert_eq!(
            mounted_tank_mg_brass(&custom),
            (EjectBrassFunc::MachineGun, glam::Vec3::new(2.0, -3.0, 1.0))
        );

        // #401: `WP_FLAMETHROWER` (6) is exempt from drawing a muzzle flash MD3 model.
        assert!(!weapon_draws_muzzle_flash_model(6));
        assert!(weapon_draws_muzzle_flash_model(3));
    }

    #[test]
    fn unarmed_clears_rig_and_anchors_while_preserving_mounted_tank_transitions() {
        // #391: armed -> unarmed -> different weapon and entering/leaving a mounted tank.
        use etgold_cgame::WeaponId;
        use etgold_shader::ShaderLibrary;

        let root_dir =
            std::env::temp_dir().join(format!("etgold_viewmodel_unarmed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root_dir);
        std::fs::create_dir_all(root_dir.join("etmain")).expect("mkdir");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root_dir, "", "etmain"))
            .expect("mount temp VFS");

        let mut app = App::new();
        app.insert_resource(LiveFrame {
            active: true,
            ..Default::default()
        })
        .insert_resource(MapVfsResource {
            vfs: Arc::new(vfs),
            shaders: Arc::new(ShaderLibrary::default()),
        })
        .init_resource::<ClientGameSession>()
        .init_resource::<ViewModelRig>()
        .init_resource::<WeaponAssetCache>()
        .init_resource::<MuzzleAnchors>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<Assets<Image>>()
        .init_resource::<TextureCache>()
        .init_resource::<RenderSettings>()
        .add_systems(Update, sync_viewmodel_system);

        let mut seq = 0;
        let mut set_frame = |app: &mut App, weapon: WeaponId, e_flags: i32| {
            seq += 1;
            let time = 1000 + seq * 50;
            let mut ps = etgold_net::PlayerState {
                command_time: time,
                weapon: weapon.as_i32(),
                e_flags,
                ..etgold_net::PlayerState::default()
            };
            ps.persistant[PERS_TEAM] = TEAM_AXIS as i16;
            ps.stats[0] = 100;
            let out = {
                let mut session = app.world_mut().resource_mut::<ClientGameSession>();
                session
                    .cgame
                    .on_snapshot(etgold_net::Snapshot {
                        server_time: time,
                        message_num: seq,
                        valid: true,
                        player_state: ps,
                        ..etgold_net::Snapshot::default()
                    })
                    .expect("snap");
                session
                    .cgame
                    .tick_frame(
                        &etgold_physics::ClipMap::empty(),
                        etgold_cgame::CGameFrameInput {
                            cg_time_ms: time,
                            dt_sec: 0.016,
                            ..etgold_cgame::CGameFrameInput::default()
                        },
                    )
                    .expect("tick")
            };

            let mut frame = app.world_mut().resource_mut::<LiveFrame>();
            frame.active = true;
            frame.cg_time_ms = time;
            frame.output = out;
        };

        // 1. Armed with MP40 -> active rig key matches MP40.
        set_frame(&mut app, WeaponId::Mp40, 0);
        app.update();
        assert_eq!(
            app.world().resource::<ViewModelRig>().key,
            Some((WeaponId::Mp40.as_i32(), TEAM_AXIS, 0))
        );

        // 2. Unarmed -> clears active rig key/content and muzzle/brass anchors.
        app.world_mut().resource_mut::<MuzzleAnchors>().first_person = Some((0, Vec3::X, Vec3::Y));
        set_frame(&mut app, WeaponId::None, 0);
        app.update();
        let rig = app.world().resource::<ViewModelRig>();
        assert_eq!(rig.key, None);
        assert!(rig.content.is_none());
        let anchors = app.world().resource::<MuzzleAnchors>();
        assert!(anchors.first_person.is_none());
        assert!(anchors.first_person_b.is_none());
        assert!(anchors.first_person_brass.is_none());

        // 3. Re-armed with a different weapon (Luger) -> active rig switches cleanly.
        set_frame(&mut app, WeaponId::Luger, 0);
        app.update();
        assert_eq!(
            app.world().resource::<ViewModelRig>().key,
            Some((WeaponId::Luger.as_i32(), TEAM_AXIS, 0))
        );

        // 4. Enter mounted tank while unarmed -> mounted-gun path stays active.
        set_frame(&mut app, WeaponId::None, EF_MOUNTEDTANK);
        app.update();
        assert_eq!(
            app.world().resource::<ViewModelRig>().key,
            Some((MOUNTED_TANK_MG42_KEY, TEAM_AXIS, 0))
        );

        // 5. Leave mounted tank into unarmed -> clears mounted rig cleanly.
        set_frame(&mut app, WeaponId::None, 0);
        app.update();
        assert_eq!(app.world().resource::<ViewModelRig>().key, None);
        assert!(app.world().resource::<ViewModelRig>().content.is_none());

        let _ = std::fs::remove_dir_all(&root_dir);
    }

    #[test]
    fn satchel_det_indicator_flips_at_2000u_and_sweeps_needle() {
        // #394: range lights flip at 2000u and needle sweeps -30..+30 proportional to d^2/2000^2.
        let player = glam::Vec3::ZERO;
        assert_eq!(satchel_det_indicator(None, player), (false, 30.0));
        let (in_zero, yaw_zero) = satchel_det_indicator(Some(glam::Vec3::ZERO), player);
        assert!(in_zero);
        assert!((yaw_zero - (-30.0)).abs() < 1e-4);

        let (in_half, yaw_half) =
            satchel_det_indicator(Some(glam::Vec3::new(1000.0, 0.0, 0.0)), player);
        assert!(in_half);
        assert!((yaw_half - (-15.0)).abs() < 1e-4);

        let (in_edge, yaw_edge) =
            satchel_det_indicator(Some(glam::Vec3::new(2000.0, 0.0, 0.0)), player);
        assert!(in_edge);
        assert!((yaw_edge - 30.0).abs() < 1e-4);

        let (in_far, yaw_far) =
            satchel_det_indicator(Some(glam::Vec3::new(2001.0, 0.0, 0.0)), player);
        assert!(!in_far);
        assert!((yaw_far - 30.0).abs() < 1e-4);
    }

    #[test]
    fn viewmodel_shader_variant_covers_syringe_recovery_and_skill_upgrades() {
        // #395: 1P syringe recovery (650 ms -> variant 2), First Aid Lv4 (variant 1),
        // and Signals Lv1 ammo pack (variant 1).
        let mut syringe = etgold_models::WeaponFile::default();
        syringe.mod_models[0] = Some("models/multiplayer/syringe/adrenaline".to_owned());
        syringe.mod_models[1] = Some("models/multiplayer/syringe/recovery".to_owned());
        let mut skills = [0u8; 7];
        assert_eq!(
            viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, None, 1000, &skills, None),
            0
        );
        assert_eq!(
            viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1500, &skills, None),
            2
        );
        assert_eq!(
            viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1650, &skills, None),
            0
        );
        skills[etgold_cgame::SkillCategory::FirstAid as usize] = 4;
        assert_eq!(
            viewmodel_shader_variant(WP_MEDIC_SYRINGE, &syringe, Some(1000), 1650, &skills, None),
            1
        );

        let mut ammo = etgold_models::WeaponFile::default();
        ammo.mod_models[0] = Some("models/multiplayer/ammopack/ammopack_2".to_owned());
        assert_eq!(
            viewmodel_shader_variant(WP_AMMO, &ammo, None, 1000, &skills, None),
            0
        );
        skills[etgold_cgame::SkillCategory::Signals as usize] = 1;
        assert_eq!(
            viewmodel_shader_variant(WP_AMMO, &ammo, None, 1000, &skills, None),
            1
        );
    }

    #[test]
    fn deployed_mortar_and_bipod_mg_articulate_from_mounted_weapon_angles() {
        // #400: mortar gun counter-pitches (-0.4 * dPitch), W_PART_3 rolls (0.8 * dYaw);
        // set MG counter-pitches (-0.75 * dPitch) & yaws (-0.075 * dPitch) and shifts tripod
        // parts W_PART_2..=W_PART_5 along viewaxis[2] by 0.6 * dPitch.
        let delta_pitch = 20.0;
        let delta_yaw = 15.0;
        let mortar_gun = set_weapon_gun_pose(TagPose::IDENTITY, 43, delta_pitch);
        let expected_mortar = angles_to_axis(glam::Vec3::new(-8.0, 0.0, 0.0));
        assert!((mortar_gun.axis.x_axis - expected_mortar.x_axis).length() < 1e-4);

        let mg_gun = set_weapon_gun_pose(TagPose::IDENTITY, 47, delta_pitch);
        let expected_mg = angles_to_axis(glam::Vec3::new(-15.0, -1.5, 0.0));
        assert!((mg_gun.axis.x_axis - expected_mg.x_axis).length() < 1e-4);

        let part3 = set_weapon_part_pose(
            TagPose::IDENTITY,
            43,
            2,
            delta_pitch,
            delta_yaw,
            glam::Mat3::IDENTITY,
            glam::Mat3::IDENTITY,
        );
        let expected_roll = angles_to_axis(glam::Vec3::new(0.0, 0.0, 12.0));
        assert!((part3.axis.y_axis - expected_roll.y_axis).length() < 1e-4);

        let part1 = set_weapon_part_pose(
            TagPose::IDENTITY,
            43,
            0,
            delta_pitch,
            delta_yaw,
            glam::Mat3::IDENTITY,
            glam::Mat3::IDENTITY,
        );
        assert!((part1.origin.x - (-4.0)).abs() < 1e-4);

        for tripod_part in 1..=4 {
            let shifted = set_weapon_part_pose(
                TagPose::IDENTITY,
                47,
                tripod_part,
                delta_pitch,
                delta_yaw,
                glam::Mat3::IDENTITY,
                glam::Mat3::IDENTITY,
            );
            assert!((shifted.origin.z - 12.0).abs() < 1e-4);
        }

        // Spectated set weapon initializes mountedWeaponAngles once from snap.viewangles.
        let mut cache = None;
        let first = resolve_mounted_weapon_angles(
            &mut cache,
            true,
            5,
            43,
            glam::Vec3::ZERO,
            glam::Vec3::new(-40.0, 90.0, 0.0),
        );
        assert_eq!(first, Some(glam::Vec3::new(320.0, 90.0, 0.0)));
        let second = resolve_mounted_weapon_angles(
            &mut cache,
            true,
            5,
            43,
            glam::Vec3::ZERO,
            glam::Vec3::new(-55.0, 110.0, 0.0),
        );
        assert_eq!(second, first);
        assert_eq!(
            resolve_mounted_weapon_angles(
                &mut cache,
                true,
                5,
                3,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO
            ),
            None
        );
    }

    #[test]
    fn fov_offsets_prone_crawl_lean_binoc_anim_and_garand_reload_pose() {
        // #403: stock fovOffset and ET:Legacy dynamic gun FOV shift.
        assert_eq!(gun_fov_z_offset(70.0, 75), 0.0);
        assert!((gun_fov_z_offset(90.0, 75) - (-3.0)).abs() < 1e-5);
        assert!((gun_fov_z_offset(110.0, 75) - (-7.0)).abs() < 1e-5);
        assert!((gun_fov_z_offset(90.0, 0) - 0.0).abs() < 1e-5);
        assert!((gun_fov_z_offset(105.0, 0) - (-3.0)).abs() < 1e-5);

        let fallback = etl_dynamic_gun_fov_shift(105.0, None, None, glam::Mat3::IDENTITY);
        assert!((fallback - glam::Vec3::new(0.0, 0.0, -3.0)).length() < 1e-5);
        let interp = etl_dynamic_gun_fov_shift(
            105.0,
            Some([-2.0, 2.0, 1.0]),
            Some([-4.0, 6.0, 3.0]),
            glam::Mat3::IDENTITY,
        );
        // [up=-3, forward=4, right=2] with identity axis (forward=+X, left=+Y => right=-Y, up=+Z).
        assert!((interp - glam::Vec3::new(4.0, -2.0, -3.0)).length() < 1e-5);

        // Prone crawl retraction ramps 0 -> 1 over 200 ms and extends 1 -> 0 over 200 ms.
        let mut prone = ProneCrawlTracker::default();
        assert_eq!(prone.update(false, 100), 0.0);
        assert_eq!(prone.update(true, 1000), 0.0);
        assert!((prone.update(true, 1100) - 0.5).abs() < 1e-5);
        assert_eq!(prone.update(true, 1250), 1.0);
        let retracted = prone_crawl_retraction_offset(1.0);
        assert_eq!(retracted, glam::Vec3::new(-20.0, 3.0, 0.0));
        assert_eq!(prone.update(false, 1300), 1.0);
        assert!((prone.update(false, 1400) - 0.5).abs() < 1e-5);
        assert_eq!(prone.update(false, 1500), 0.0);

        // Lean counter-roll cancels view roll on standard guns, pitches down, and shifts opposite
        // lean.
        let mut origin = glam::Vec3::ZERO;
        let mut angles = glam::Vec3::new(0.0, 0.0, 14.0);
        apply_lean_weapon_adjust(&mut origin, &mut angles, glam::Vec3::ZERO, 28.0, 3);
        assert!(angles.z.abs() < 1e-4, "counter-rolled level: {}", angles.z);
        assert!((angles.x - 14.0).abs() < 1e-4, "pitched down: {}", angles.x);
        assert!(
            origin.y > 0.0,
            "peek shift moves left (+Y) when leaning right"
        );

        // Binocular zoom override toggles `weap_anim` cleanly and ignores non-binoc / dead states.
        let raised = effective_weap_anim(
            weap_anim::IDLE1 as i32,
            WP_BINOCULARS,
            0,
            0,
            Some(weap_anim::ALTSWITCHTO as i32),
        );
        assert_eq!(
            raised & !etgold_models::ANIM_TOGGLEBIT,
            weap_anim::ALTSWITCHTO as i32
        );
        assert_eq!(
            effective_weap_anim(
                weap_anim::IDLE1 as i32,
                WP_BINOCULARS,
                PM_DEAD,
                0,
                Some(weap_anim::ALTSWITCHTO as i32)
            ),
            weap_anim::IDLE1 as i32
        );

        // Garand reload clip/bullet pose shifts parts 3 & 5 only during `WEAPON_RELOADING`.
        let p3 = garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND, 3, WEAPON_RELOADING);
        assert!((p3.origin - glam::Vec3::new(-1.0, 0.2, 0.7)).length() < 1e-5);
        let p5 = garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND_SCOPE, 5, WEAPON_RELOADING);
        assert!((p5.origin - glam::Vec3::new(-0.3, -0.2, 0.7)).length() < 1e-5);
        assert_eq!(
            garand_reload_part_pose(TagPose::IDENTITY, WP_GARAND, 3, 0).origin,
            glam::Vec3::ZERO
        );
    }
}
