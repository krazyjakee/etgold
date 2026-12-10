//! First-person weapon rules and pose math of `CG_AddViewWeapon` / `CG_AddPlayerWeapon`:
//! hide rules, skin team, set-weapon articulation, gun FOV offsets, lean, rifle grenade and
//! satchel detonator states, and `weaponLink` part blend-outs.

use bevy::prelude::*;
use etgold_cgame::bg_public::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, PM_DEAD, PM_INTERMISSION,
    PW_OPS_DISGUISED, WEAPON_FIRING, WEAPON_RELOADING,
};
use etgold_cgame::weapons::WeaponId;
use etgold_models::weap::weap_anim;
use etgold_models::{TagPose, WeaponAnimation, angles_to_axis};
use etgold_physics::weapon::{
    WEAPON_TYPE_GRENADE, WEAPON_TYPE_MELEE, WEAPON_TYPE_MG, WEAPON_TYPE_MORTAR, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET,
    WEAPON_TYPE_SYRINGUE, WP_BINOCULARS, WP_SATCHEL,
};
use etgold_physics::{
    GameProfile, PmFlags, TEAM_SPECTATOR, WeaponState, weapon_entry, weapon_entry_for,
};

use crate::render::characters::EF_DEAD;
use crate::render::weapons::{EjectBrassFunc, WP_FLAMETHROWER};

use super::assets::{
    PMF_FOLLOW, TEAM_ALLIES, TEAM_AXIS, WEAPON_RAISING, WP_CARBINE, WP_GARAND, WP_GARAND_SCOPE,
    WP_GPG40, WP_KAR98, WP_M7, WP_PANZERFAUST,
};

pub(super) const PMF_RESPAWNED: i32 = PmFlags::RESPAWNED.bits() as i32;
pub(super) const PMF_LIMBO: i32 = PmFlags::LIMBO.bits() as i32;
pub(super) const WEAPON_DROPPING: i32 = WeaponState::Dropping as i32;
const WEAPON_DROPPING_TORELOAD: i32 = WeaponState::DroppingToReload as i32;
const WP_LUGER: i32 = WeaponId::Luger.as_i32();
const WP_COLT: i32 = WeaponId::Colt.as_i32();
const WP_THOMPSON: i32 = WeaponId::Thompson.as_i32();
const WP_SILENCER: i32 = WeaponId::SilencedLuger.as_i32();
const WP_K43: i32 = WeaponId::K43.as_i32();
const WP_SILENCED_COLT: i32 = WeaponId::SilencedColt.as_i32();
const WP_K43_SCOPE: i32 = WeaponId::K43Scope.as_i32();
/// Axis mounted tank / mobile MG42 muzzle flash / weapon defaults.
const WP_MOBILE_MG42: i32 = WeaponId::MobileMg42.as_i32();
const WP_MOBILE_MG42_SET: i32 = WeaponId::MobileMg42Set.as_i32();
/// Allied mounted tank / mobile Browning muzzle flash / weapon defaults.
const WP_MOBILE_BROWNING: i32 = WeaponId::MobileBrowning.as_i32();
const WP_MOBILE_BROWNING_SET: i32 = WeaponId::MobileBrowningSet.as_i32();
/// Maximum detonation range (Quake units) for `WP_SATCHEL_DET` (`cg_weapons.c:2114`).
const SATCHEL_DET_MAX_RANGE: f32 = 2000.0;
/// Tank `script_mover` `entityState_t::density` bit selecting the Allied Browning 30cal.
const TANK_BROWNING_DENSITY_BIT: i32 = 8;
/// Recoil kick decay window (ms) for the mounted tank MG.
const MOUNTED_TANK_MG_RECOIL_MS: i32 = 85;
/// Base view-space offset (`x` forward, `y` left, `z` up) of the first-person mounted tank MG
/// (`CG_AddViewWeapon`, `cg_weapons.c:2884-2895`: `gunoff[0] = 20`, `-10 * viewaxis[1]`,
/// `-8 * viewaxis[2]`).
pub(super) const MOUNTED_TANK_MG_OFFSET: glam::Vec3 = glam::Vec3::new(20.0, -10.0, -8.0);

/// Hands tags of the first-person muzzle / brass ejection by fire hand
/// (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`, i.e. indexed by `cent->akimboFire`): akimbo pistols
/// flash `tag_flash2` and eject from `tag_brass2` on `EV_FIRE_WEAPON`; every other weapon ejects
/// from the hands' `tag_brass` (its flash rides the gun's own `tag_flash`).
#[must_use]
pub(super) const fn first_person_hand_tags(akimbo: bool) -> ([&'static str; 2], [&'static str; 2]) {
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
pub(super) fn first_person_brass_point(
    tag_origin: glam::Vec3,
    view_axis: glam::Mat3,
    offset: glam::Vec3,
) -> glam::Vec3 {
    tag_origin + view_axis.x_axis * offset.x - view_axis.y_axis * offset.y
        + view_axis.z_axis * offset.z
}

/// Team whose gun / sleeve skins the first-person weapon wears (`CG_AddPlayerWeapon`): the
/// player's team, flipped while disguised (`PW_OPS_DISGUISED`), except for the satchel.
#[must_use]
pub(super) fn viewmodel_skin_team(team: i32, weapon: i32, powerups: &[i32]) -> i32 {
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
pub(super) fn mod_model_attachments(weapon: i32) -> [(usize, &'static str); 2] {
    let garand = matches!(weapon, WP_GARAND | WP_GARAND_SCOPE);
    [
        (0, if garand { "tag_scope2" } else { "tag_scope" }),
        (1, "tag_flash"),
    ]
}

/// Whether `weapon` is a scopable or scoped rifle (`WEAPON_TYPE_RIFLE | SCOPABLE / SCOPED`).
#[must_use]
pub(super) fn carries_scope_mods(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & WEAPON_TYPE_RIFLE != 0 && kind & (WEAPON_TYPE_SCOPABLE | WEAPON_TYPE_SCOPED) != 0
}

/// Whether `weapon` carries a first-person rifle grenade (`modModels[0]` on `WP_KAR98` /
/// `WP_CARBINE` / `WP_GPG40` / `WP_M7`).
#[must_use]
pub(super) const fn carries_rifle_grenade_mod(weapon: i32) -> bool {
    matches!(weapon, WP_KAR98 | WP_CARBINE | WP_GPG40 | WP_M7)
}

/// First-person rifle grenade attachment state (`cg_weapons.c:2249-2326`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum RifleGrenadeAttachment {
    /// Hidden (no rifle-grenade ammo, respawned, non-visible anim, or empty launcher dropping).
    Hidden,
    /// Attached to the animated hands' `tag_scope` during `WEAP_ALTSWITCHFROM` /
    /// `WEAP_ALTSWITCHTO`.
    HandsScope {
        /// Whether Carbine / M7 `WEAP_ALTSWITCHTO` carried-over frames should be clamped to
        /// `WEAP_IDLE2.firstFrame` so detachment starts at the muzzle.
        clamp_detach_frames: bool,
    },
    /// Attached to the gun's `tag_flash` with muzzle-space offset `[forward, left, up]`.
    GunMuzzle { offset: glam::Vec3 },
}

/// Selects rifle-grenade visibility and attachment (`tag_scope` vs gun `tag_flash`) from ammo,
/// switch state, respawn flag, and weapon animation (`cg_weapons.c:2249-2326`).
#[must_use]
pub(super) fn rifle_grenade_attachment(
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
/// `WEAP_IDLE2.first_frame` so rifle-grenade detachment starts at the muzzle
/// (`cg_weapons.c:2279-2298`).
#[must_use]
pub(super) fn clamp_rifle_grenade_detach_frames(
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
pub(super) fn rifle_grenade_muzzle_pose(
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

/// Computes `(in_range, needle_yaw_deg)` for `WP_SATCHEL_DET` (`cg_weapons.c:2105-2147`).
///
/// Within `2000u`, `in_range` is `true` and the dial needle sweeps continuously from `-30°` at
/// `0u` to `+30°` at `2000u` proportional to `range^2 / 2000^2`. Beyond `2000u` or with no
/// planted satchel, `in_range` is `false` and the needle pegs at `+30°`.
#[must_use]
pub(super) fn satchel_det_indicator(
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
pub(super) fn angle_normalize_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let a = deg.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Whether `weapon` is a deployed `WEAPON_TYPE_SET` weapon (mortar or bipod MG / NQ BAR) on `game`.
#[must_use]
pub(super) fn is_set_weapon_for(game: GameProfile, weapon: i32) -> bool {
    weapon_entry_for(game, weapon).kind & WEAPON_TYPE_SET != 0
}

/// Whether `weapon` is a deployed `WEAPON_TYPE_SET` weapon (mortar or bipod MG).
#[must_use]
#[cfg(test)]
pub(super) fn is_set_weapon(weapon: i32) -> bool {
    is_set_weapon_for(GameProfile::Legacy, weapon)
}

/// Whether `weapon` is a deployed mortar (`CHECKBITWISE(type, WEAPON_TYPE_MORTAR |
/// WEAPON_TYPE_SET)`).
#[must_use]
pub fn is_set_mortar(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & (WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET) == (WEAPON_TYPE_MORTAR | WEAPON_TYPE_SET)
}

/// Whether `weapon` is a deployed bipod MG (`WEAPON_TYPE_MG | WEAPON_TYPE_SET`).
#[must_use]
pub(super) fn is_set_mg(weapon: i32) -> bool {
    let kind = weapon_entry(weapon).kind;
    kind & (WEAPON_TYPE_MG | WEAPON_TYPE_SET) == (WEAPON_TYPE_MG | WEAPON_TYPE_SET)
}

/// Resolves `mountedWeaponAngles` for a deployed `WEAPON_TYPE_SET` weapon on `game`
/// (`cg_weapons.c:1724-1744`): local play reads `pmext.mounted_weapon_angles`, while spectating
/// initializes once from `snap.viewangles` (mod 360) upon entering a set weapon and clears when
/// leaving.
pub(super) fn resolve_mounted_weapon_angles_for(
    game: GameProfile,
    spectated_cache: &mut Option<(i32, glam::Vec3)>,
    spectating: bool,
    client_num: i32,
    weapon: i32,
    local_mounted: glam::Vec3,
    snap_viewangles: glam::Vec3,
) -> Option<glam::Vec3> {
    if !is_set_weapon_for(game, weapon) {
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

#[cfg(test)]
pub(super) fn resolve_mounted_weapon_angles(
    spectated_cache: &mut Option<(i32, glam::Vec3)>,
    spectating: bool,
    client_num: i32,
    weapon: i32,
    local_mounted: glam::Vec3,
    snap_viewangles: glam::Vec3,
) -> Option<glam::Vec3> {
    resolve_mounted_weapon_angles_for(
        GameProfile::Legacy,
        spectated_cache,
        spectating,
        client_num,
        weapon,
        local_mounted,
        snap_viewangles,
    )
}

/// Applies `CG_AddPlayerWeapon` counter-pitch/yaw to the gun on `tag_weapon` for deployed set
/// weapons (`cg_weapons.c:1747-1769`).
#[must_use]
pub(super) fn set_weapon_gun_pose(tag_weapon: TagPose, weapon: i32, delta_pitch: f32) -> TagPose {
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
/// hand-local space (`cg_weapons.c:1950-1970`, `2052-2068`).
#[must_use]
pub(super) fn set_weapon_part_pose(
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

/// Stock `fovOffset` (`cg_weapons.c:2862-2869`): drops the gun lower at higher `cg_fov`.
/// When `gun_fov_offset_cvar == 0` (ET:Legacy dynamic mode), uses `90` as reference FOV;
/// otherwise uses `gun_fov_offset_cvar` (stock default `75`).
#[must_use]
pub(super) fn gun_fov_z_offset(effective_fov: f32, gun_fov_offset_cvar: i32) -> f32 {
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
/// `cg_weapons.c:2682-2752`), applied when `cg_gunFovOffset == 0`.
///
/// `.weap` `dynFov90` / `dynFov120` store `[up, forward, right]` shifts; `hand_axis` columns are
/// `(forward, left, up)` so `right = -hand_axis.y_axis`.
#[must_use]
pub(super) fn etl_dynamic_gun_fov_shift(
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

/// Tracks prone-crawl (`EF_PRONE_MOVING`) 200 ms retraction/extension factor
/// (`cg_weapons.c:1223-1246`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ProneCrawlTracker {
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
pub(super) fn prone_crawl_retraction_offset(factor: f32) -> glam::Vec3 {
    let f = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        0.0
    };
    glam::Vec3::new(-20.0 * f, 3.0 * f, 0.0)
}

/// Applies `CG_CalculateWeaponPosition` lean counter-roll, downward pitch, and peek shift
/// (`cg_weapons.c:1248-1265`, stock `myfrac` divisors).
pub(super) fn apply_lean_weapon_adjust(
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
        WP_FLAMETHROWER | WP_KAR98 | WP_CARBINE | WP_K43 | WP_GPG40 | WP_M7 => 2.0,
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

/// `CG_ContinueWeaponAnim` (`cg_weapons.c:160-168`, `2996-3029`): overrides `ps.weap_anim`
/// with the binocular raise/lower animation (`WEAP_ALTSWITCHTO` / `WEAP_IDLE2` /
/// `WEAP_ALTSWITCHFROM`) while alive and not raising/dropping.
#[must_use]
pub(super) const fn effective_weap_anim(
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
/// (`cg_weapons.c:1996-2027`).
#[must_use]
pub(super) fn garand_reload_part_pose(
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
pub(super) fn mod_model_adjust(weapon: i32, slot: usize) -> (f32, f32, f32) {
    match (weapon, slot) {
        (WP_GARAND | WP_GARAND_SCOPE, 0) => (3.5, 0.2, 0.4),
        (WP_K43 | WP_K43_SCOPE, 1) => (3.4, -0.5, -0.05),
        (WP_GARAND | WP_GARAND_SCOPE, 1) => (1.6, 0.0, -0.1),
        _ => (0.0, 0.0, 0.0),
    }
}

/// [`mod_model_adjust`] applied to a tag pose (`AxisToAngles` / `AngleVectors` / `VectorMA`).
pub(super) fn adjusted_mod_tag(tag: TagPose, weapon: i32, slot: usize) -> TagPose {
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
pub(super) fn gun_offset_cvars(cvars: &etgold_cvar::CvarRegistry) -> glam::Vec3 {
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

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2576-2594`): when `cg_muzzleFlashOld != 0`, ignore `.weap`
/// `flashScale` and draw unscaled classic 2.60b muzzle flashes (`1.0`).
#[must_use]
pub fn flash_scale_with_old(scale: Option<f32>, muzzle_flash_old: i32) -> f32 {
    if muzzle_flash_old != 0 {
        1.0
    } else {
        flash_scale(scale)
    }
}

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2447-2481`): ET:Legacy hardcoded forward `tag_flash`
/// offsets correcting stock first-person weapon muzzle positions.
#[must_use]
pub(super) fn first_person_flash_offset(weapon: i32, fov_y_deg: f32, anim_index: usize) -> f32 {
    match weapon {
        WP_KAR98 => 8.0,
        WP_K43 | WP_K43_SCOPE | WP_GARAND | WP_GARAND_SCOPE | WP_CARBINE => 14.0,
        WP_FLAMETHROWER => {
            let mut offset = (((fov_y_deg / 73.739_784) - 1.0) * -3.0) - 0.4;
            if anim_index == weap_anim::RAISE {
                offset -= 0.5;
            }
            offset
        }
        _ => 0.0,
    }
}

/// Offsets a `TagPose` forward along its local `+X` axis (ET forward).
#[must_use]
pub(super) fn offset_tag_forward(tag: TagPose, forward_offset: f32) -> TagPose {
    if forward_offset == 0.0 {
        tag
    } else {
        TagPose {
            origin: tag.origin + tag.axis.x_axis * forward_offset,
            axis: tag.axis,
        }
    }
}

/// Blends the muzzle flash dynamic light (`R_SetupEntityLighting`, `tr_light.c:458-473`) into a
/// viewmodel's directional lightgrid sample `(ambient, directed, light_dir)` so the gun barrel
/// and hands illuminate warmly from the muzzle on each shot.
#[must_use]
pub(super) fn apply_viewmodel_muzzle_dlight_dir(
    (amb, directed, dir): (Vec3, Vec3, Vec3),
    flash_linear_rgb: Vec3,
    intensity_jitter: f32,
    muzzle_dir_bevy: Vec3,
) -> (Vec3, Vec3, Vec3) {
    let scale = (intensity_jitter / 1.35).clamp(0.5, 1.5);
    let flash_amb = flash_linear_rgb * (0.24 * scale);
    let flash_dir = flash_linear_rgb * (1.25 * scale);
    let old_weight = directed.length();
    let new_weight = flash_dir.length();
    let combined_dir = (dir * old_weight + muzzle_dir_bevy * new_weight)
        .try_normalize()
        .unwrap_or(muzzle_dir_bevy);
    (amb + flash_amb, directed + flash_dir, combined_dir)
}

/// Applies the muzzle flash dynamic light tint to a flat-lightgrid viewmodel fallback color
/// (maps without a BSP lightgrid).
#[must_use]
pub(super) fn apply_viewmodel_muzzle_dlight_flat(
    tint: Color,
    flash_linear_rgb: Vec3,
    intensity_jitter: f32,
) -> Color {
    let scale = (intensity_jitter / 1.35).clamp(0.5, 1.5) * 0.55;
    let lin = tint.to_linear();
    Color::LinearRgba(LinearRgba::new(
        (lin.red + flash_linear_rgb.x * scale).min(2.5),
        (lin.green + flash_linear_rgb.y * scale).min(2.5),
        (lin.blue + flash_linear_rgb.z * scale).min(2.5),
        lin.alpha,
    ))
}

/// Inputs of the `CG_AddViewWeapon` / `CG_AddPlayerWeapon` early-outs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ViewModelHideInput {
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
    /// Manning a Native vehicle's mounted MG (`SeatRole::Gunner`, e.g. the tank cupola MG):
    /// drawn like W:ET's `EF_MOUNTEDTANK` first-person tank MG.
    pub native_gunner: bool,
}

impl ViewModelHideInput {
    /// A free spectator or a limbo player (following another player shows their gun).
    fn spectator_or_limbo(&self) -> bool {
        self.pm_flags & PMF_FOLLOW == 0
            && (self.team == TEAM_SPECTATOR || self.pm_flags & PMF_LIMBO != 0)
    }
}

/// Whether `cg_drawGun 2` still draws `weapon` (grenades, melee, syringes).
#[must_use]
pub(super) fn draw_gun_2_keeps(weapon: i32) -> bool {
    weapon_entry(weapon).kind & (WEAPON_TYPE_GRENADE | WEAPON_TYPE_MELEE | WEAPON_TYPE_SYRINGUE)
        != 0
}

/// Whether the first-person mounted tank MG (`EF_MOUNTEDTANK`) should be rendered this frame
/// (`CG_AddViewWeapon` / `CG_DrawMountedMG`).
#[must_use]
pub(super) fn mounted_tank_viewmodel_visible(i: &ViewModelHideInput) -> bool {
    i.has_update
        && !i.third_person
        && !i.scoped
        && !i.binoculars
        && !i.spectator_or_limbo()
        && i.pm_type != PM_INTERMISSION
        && i.pm_type != PM_DEAD
        && i.e_flags & (EF_DEAD | EF_ZOOMING) == 0
        && (i.e_flags & EF_MOUNTEDTANK != 0 || i.native_gunner)
        && i.draw_gun != 0
}

/// First-person brass ejection configuration for a mounted tank MG: defaults to
/// [`EjectBrassFunc::MachineGun`] when the weapon file does not specify one.
#[must_use]
pub(super) fn mounted_tank_mg_brass(
    file: &etgold_models::WeaponFile,
) -> (EjectBrassFunc, glam::Vec3) {
    let func = EjectBrassFunc::parse(file.eject_brass_func.as_deref())
        .unwrap_or(EjectBrassFunc::MachineGun);
    let offset = file
        .first_person
        .eject_brass_offset
        .map_or(glam::Vec3::ZERO, glam::Vec3::from);
    (func, offset)
}

/// `.weap` defaults (muzzle flash, brass) of the first-person mounted tank gun.
pub(super) const fn mounted_tank_weapon(browning: bool) -> i32 {
    if browning {
        WP_MOBILE_BROWNING
    } else {
        WP_MOBILE_MG42
    }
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
pub(super) const fn mounted_tank_mg_model_candidates(browning: bool) -> &'static [&'static str] {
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

/// Whether a handheld/bipod weapon exhibits glowing barrel heat from `ps->curWeapHeat`
/// (`WP_MOBILE_MG42*` and `WP_MOBILE_BROWNING*`).
#[must_use]
pub(super) const fn has_barrel_heat_glow(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MOBILE_MG42 | WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING | WP_MOBILE_BROWNING_SET
    )
}

/// Normalized barrel overheat glow (`0.0..=1.0`) from `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub(super) fn barrel_heat_glow(heat_raw: i32) -> f32 {
    let heat = (heat_raw.clamp(0, 255) as f32) / 255.0;
    ((heat - 0.35) / 0.65).clamp(0.0, 1.0).powi(2)
}

/// First-person mounted tank MG `(offset, sway_deg, heat_glow)` driven by firing recoil and
/// `ps->curWeapHeat` (`0..=255`).
#[must_use]
pub(super) fn mounted_tank_mg_motion(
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
pub(super) fn heated_base_color(base: Color, heat_glow: f32) -> Color {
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
pub(super) fn viewmodel_hidden(i: &ViewModelHideInput) -> bool {
    if mounted_tank_viewmodel_visible(i) {
        return false;
    }
    !i.has_update
        || i.third_person
        || i.scoped
        || i.binoculars
        || i.weapon <= 0
        || i.spectator_or_limbo()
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
pub(super) fn depth_compress(eye: glam::Vec3, point: glam::Vec3, scale: f32) -> glam::Vec3 {
    eye + (point - eye) * scale
}

/// Hand / magazine / visor blend-outs of `CG_AddPlayerWeapon` for first-person `weaponLink` parts
/// (`cg_weapons.c:1869-2027`).
#[must_use]
pub(super) fn part_hidden(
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
        WP_LUGER | WP_COLT | WP_SILENCER | WP_SILENCED_COLT => {
            (part == 3 && !reloading)
                || (weapon == WP_SILENCER && part == 5 && frame < 55)
                || (weapon == WP_SILENCED_COLT
                    && part == 6
                    && (frame < 55 || (frame > 79 && frame < 82)))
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
        WP_K43 => part == 2 && ((frame > 58 && frame < 65) || !reloading),
        // Thompson: magazine + hand pop during reload.
        WP_THOMPSON => (part == 1 || part == 2) && frame > 28 && frame < 32,
        _ => false,
    }
}
