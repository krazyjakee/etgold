//! Entity rotation, mounted-gun barrel tracking & flash placement, landmine flag orientation,
//! and missile / mortar / rifle-grenade trajectory alignment.

use std::f32::consts::FRAC_PI_2;

use bevy::prelude::*;
use etgold_cgame::angles_to_axis;
use etgold_cgame::entity_const::{EF_MOUNTEDTANK, ET_AAGUN, ET_MG42_BARREL, ET_PLAYER};
use etgold_cgame::objectives::MAX_CLIENTS;
use etgold_net::{EntityState, TrajectoryType};

use super::classify::{
    WP_GPG40, WP_M7, WP_MAPMORTAR, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET,
};
use crate::render::et_angles_to_bevy_quat;
use crate::render::models::et_axis_to_bevy_rotation;

/// Stock 3D muzzle flash model for mounted MG42 / AA / tank MGs (`cgs.media.mg42muzzleflash`).
pub(super) const MG42_MUZZLE_FLASH_MODEL: &str = "models/weapons2/machinegun/mg42_flash.md3";

/// Tracked child node for a mounted gun's 3D `mg42muzzleflash` and `MuzzleAnchor`.
#[derive(Debug, Clone, Copy)]
pub(super) struct MountedFlashState {
    pub(super) parent: Entity,
    pub(super) node: Entity,
    pub(super) anchor_entity: i32,
    pub(super) visible: bool,
    pub(super) scale: f32,
    pub(super) fired_ms: Option<i32>,
}

/// Placement, scale, and gunner/anchor ownership for a mounted 3D `mg42muzzleflash`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MountedFlashSpec {
    /// Server entity number written to `MuzzleAnchor::entity_num`.
    pub anchor_entity: i32,
    /// Shooter entity number checked for fire events this frame.
    pub shooter_entity: i32,
    /// Local Z-up offset from the parent entity (`+40*X` on `ET_MG42_BARREL`, barrel tip on
    /// `ET_AAGUN`, tank MG flash offset on 3P `EF_MOUNTEDTANK` gunners).
    pub local_pos_et: glam::Vec3,
    /// Uniform scale (`0.45` 1P MG42, `0.9` 3P MG42/AA, `0.85` 3P tank MG; `cg_weapons.c`).
    pub scale: f32,
}

/// Effective render angles for a model entity (`CG_General`, `cg_ents.c:404-429`): `ET_MG42_BARREL`
/// and `ET_AAGUN` track `ps.viewangles` whenever the viewed client (`ps.client_num`, including a
/// spectated gunner) is viewlocked onto the gun.
#[must_use]
pub fn mounted_barrel_render_angles(
    e_type: i32,
    other_entity_num: i32,
    lerp_angles: glam::Vec3,
    ps_client_num: i32,
    ps_viewlocked: i32,
    ps_viewangles: glam::Vec3,
) -> glam::Vec3 {
    if matches!(e_type, ET_MG42_BARREL | ET_AAGUN)
        && other_entity_num == ps_client_num
        && ps_viewlocked != 0
    {
        ps_viewangles
    } else {
        lerp_angles
    }
}

/// Resolves whether a live entity carries a mounted 3D `mg42muzzleflash` + `MuzzleAnchor`
/// (`CG_AddPlayerWeapon`, `cg_weapons.c:1380-1460`).
#[must_use]
pub fn mounted_flash_spec(
    entity_num: i32,
    e_type: i32,
    e_flags: i32,
    other_entity_num: i32,
    ps_client_num: i32,
    third_person: bool,
) -> Option<MountedFlashSpec> {
    let max_clients = i32::from(MAX_CLIENTS);
    if e_type == ET_MG42_BARREL {
        let gunner = (0..max_clients)
            .contains(&other_entity_num)
            .then_some(other_entity_num);
        let anchor_entity = gunner.unwrap_or(entity_num);
        let scale = if gunner == Some(ps_client_num) && !third_person {
            0.45
        } else {
            0.9
        };
        return Some(MountedFlashSpec {
            anchor_entity,
            shooter_entity: anchor_entity,
            local_pos_et: glam::Vec3::new(40.0, 0.0, 0.0),
            scale,
        });
    }
    if e_type == ET_AAGUN {
        let gunner = (0..max_clients)
            .contains(&other_entity_num)
            .then_some(other_entity_num);
        let anchor_entity = gunner.unwrap_or(entity_num);
        return Some(MountedFlashSpec {
            anchor_entity,
            shooter_entity: anchor_entity,
            local_pos_et: glam::Vec3::new(64.0, 0.0, 30.0),
            scale: 0.9,
        });
    }
    if e_type == ET_PLAYER
        && (e_flags & EF_MOUNTEDTANK) != 0
        && (entity_num != ps_client_num || third_person)
    {
        return Some(MountedFlashSpec {
            anchor_entity: entity_num,
            shooter_entity: entity_num,
            local_pos_et: glam::Vec3::new(48.0, -8.0, 40.0),
            scale: 0.85,
        });
    }
    None
}

/// Bevy rotation for a model whose local ET forward (`+X`) should face `angles_deg`.
#[must_use]
pub fn model_rotation(angles_deg: glam::Vec3) -> Quat {
    // `et_angles_to_bevy_quat` faces `-Z`; model space keeps ET forward on Bevy `+X`.
    et_angles_to_bevy_quat(angles_deg) * Quat::from_rotation_y(FRAC_PI_2)
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) for a landmine marker flag
/// (`CG_DrawMineMarkerFlag`): the server encodes `vectoangles(groundNormal)` in the mine's
/// angles so `axis[0]` is `groundNormal` (laying the mine disc flat), while the marker flag
/// stands upright with `axis[2] = groundNormal` and horizontal axes perpendicular to it.
#[must_use]
pub fn mine_flag_axis(angles_deg: glam::Vec3) -> glam::Mat3 {
    let up = angles_to_axis(angles_deg)
        .x_axis
        .normalize_or(glam::Vec3::Z);
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let ref_fwd = glam::Vec3::new(cy, sy, 0.0);
    let left = up.cross(ref_fwd);
    let left = if left.length_squared() > 1e-6 {
        left.normalize()
    } else {
        let fallback = if up.z.abs() < 0.9 {
            glam::Vec3::Z
        } else {
            glam::Vec3::X
        };
        up.cross(fallback).normalize()
    };
    let forward = left.cross(up).normalize();
    glam::Mat3::from_cols(forward, left, up)
}

/// Bevy rotation placing a landmine marker flag upright along the ground normal encoded in
/// `angles_deg` (`CG_DrawMineMarkerFlag`).
#[must_use]
pub fn mine_flag_rotation(angles_deg: glam::Vec3) -> Quat {
    et_axis_to_bevy_rotation(mine_flag_axis(angles_deg))
}

/// Minimum squared magnitude for an ET-space travel direction vector to be considered non-zero.
const MIN_TRAVEL_LEN_SQ: f32 = 1e-6;

/// Whether `weapon` is a mortar shell (`CG_Missile` travel-direction alignment).
#[must_use]
pub const fn is_mortar_weapon(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MAPMORTAR | WP_MORTAR | WP_MORTAR_SET | WP_MORTAR2 | WP_MORTAR2_SET
    )
}

/// Whether `weapon` is a rifle grenade (`WEAPON_TYPE_RIFLENADE`, `CG_LerpRifleGrenadeDir`).
#[must_use]
pub const fn is_riflenade_weapon(weapon: i32) -> bool {
    matches!(weapon, WP_GPG40 | WP_M7)
}

/// Per-entity smoothed travel direction for airborne rifle grenades (`CG_LerpRifleGrenadeDir`):
/// snaps to the new velocity vector whenever `pos.tr_time` changes (launch or bounce) and
/// smoothly tracks gravity curvature in 10 ms steps between bounces.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RifleGrenadeDirState {
    tr_time: i32,
    last_time_ms: i32,
    dir: glam::Vec3,
}

impl RifleGrenadeDirState {
    /// Updates the tracked ET-space unit travel direction and returns it (`None` when no valid
    /// travel vector has been observed).
    pub fn update(
        &mut self,
        tr_time: i32,
        now_ms: i32,
        velocity_et: glam::Vec3,
    ) -> Option<glam::Vec3> {
        const STEP_MS: i32 = 10;
        const STEP_FRAC: f32 = 0.1;
        const MAX_STEPS: i32 = 20;

        let target = (velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ)
            .then(|| velocity_et.normalize());

        let has_dir = self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ;
        if self.tr_time != tr_time || !has_dir {
            self.tr_time = tr_time;
            self.last_time_ms = now_ms;
            if let Some(target_dir) = target {
                self.dir = target_dir;
            }
        }

        let Some(target_dir) = target else {
            return (self.dir.is_finite() && self.dir.length_squared() > MIN_TRAVEL_LEN_SQ)
                .then(|| self.dir.normalize());
        };

        let elapsed = now_ms.saturating_sub(self.last_time_ms);
        if elapsed < 0 {
            self.last_time_ms = now_ms;
            return Some(self.dir);
        }
        if elapsed >= STEP_MS {
            let steps = (elapsed / STEP_MS).min(MAX_STEPS);
            for _ in 0..steps {
                let blended = self.dir * (1.0 - STEP_FRAC) + target_dir * STEP_FRAC;
                if blended.is_finite() && blended.length_squared() > MIN_TRAVEL_LEN_SQ {
                    self.dir = blended.normalize();
                } else {
                    self.dir = target_dir;
                    break;
                }
            }
            self.last_time_ms = now_ms;
        }
        Some(self.dir)
    }
}

/// Orthonormal ET Z-up basis (`[forward, left, up]`) whose local `+X` (`forward`) points along
/// `forward_et`, with an optional axial roll `spin_deg` around `forward_et` (matching Q3 /
/// ET:Legacy `RotateAroundDirection`).
#[must_use]
pub fn missile_axis_from_forward(forward_et: glam::Vec3, spin_deg: f32) -> glam::Mat3 {
    let forward = if forward_et.is_finite() && forward_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        forward_et.normalize()
    } else {
        glam::Vec3::Z
    };
    let ref_up = if forward.z.abs() < 0.99 {
        glam::Vec3::Z
    } else {
        glam::Vec3::X
    };
    let left_base = ref_up.cross(forward).normalize();
    let up_base = forward.cross(left_base).normalize();
    let (left, up) = if spin_deg.is_finite() && spin_deg != 0.0 {
        let (s, c) = spin_deg.to_radians().sin_cos();
        let left = (left_base * c + up_base * s).normalize();
        let up = forward.cross(left).normalize();
        (left, up)
    } else {
        (left_base, up_base)
    };
    glam::Mat3::from_cols(forward, left, up)
}

/// Picks a finite, non-zero ET-space travel direction vector from evaluated trajectory velocity,
/// falling back to `origin - pos.tr_base` (when allowed) and `pos.tr_delta`.
fn pick_travel_vector(
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    origin_et: glam::Vec3,
    allow_origin_delta: bool,
) -> Option<glam::Vec3> {
    if velocity_et.is_finite() && velocity_et.length_squared() > MIN_TRAVEL_LEN_SQ {
        return Some(velocity_et);
    }
    if let Some(s) = state {
        if allow_origin_delta {
            let delta = origin_et - s.pos.tr_base;
            if delta.is_finite() && delta.length_squared() > MIN_TRAVEL_LEN_SQ {
                return Some(delta);
            }
        }
        if s.pos.tr_delta.is_finite() && s.pos.tr_delta.length_squared() > MIN_TRAVEL_LEN_SQ {
            return Some(s.pos.tr_delta);
        }
    }
    None
}

/// Computes the Bevy rotation for a missile entity (`CG_Missile`).
///
/// Airborne mortar shells and rifle grenades align their local `+X` axis to their ET-space travel
/// direction (with smoothed direction tracking and bounce snaps for rifle grenades, and safe
/// fallbacks for unset or near-zero velocity/delta). Any other missile whose networked
/// `lerpAngles` are zero (stationary planted landmines, dynamite, satchels, rockets, grenades)
/// follows `CG_Missile`'s `VectorNormalize2(s1->pos.trDelta, ent.axis[0])` fallback to `+Z` up
/// with `RotateAroundDirection` spin (`cg.time / 4` airborne, `s1->time` stationary), standing
/// `landmine.md3`'s local `+X` height axis upright so buried / triggered mines (`origin.z -= 8`)
/// poke above the ground instead of sinking sideways below it. Missiles with explicit non-zero
/// `angles_deg` keep [`model_rotation`].
#[must_use]
pub fn missile_model_rotation(
    weapon: i32,
    angles_deg: glam::Vec3,
    origin_et: glam::Vec3,
    velocity_et: glam::Vec3,
    state: Option<&EntityState>,
    cg_time_ms: i32,
    riflenade_state: Option<&mut RifleGrenadeDirState>,
) -> Quat {
    let tr_type = state.map_or(TrajectoryType::Stationary, |s| s.pos.tr_type);
    let airborne = tr_type != TrajectoryType::Stationary;

    if is_riflenade_weapon(weapon) {
        let travel = pick_travel_vector(velocity_et, state, origin_et, false);
        let dir = if let Some(rg) = riflenade_state {
            let tr_time = state.map_or(0, |s| s.pos.tr_time);
            rg.update(tr_time, cg_time_ms, travel.unwrap_or(glam::Vec3::ZERO))
        } else {
            travel.map(glam::Vec3::normalize)
        };
        if let Some(dir) = dir {
            let spin = if airborne {
                cg_time_ms as f32 * 0.25
            } else {
                state.map_or(0.0, |s| s.time as f32)
            };
            return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
        }
        return model_rotation(angles_deg);
    }

    if is_mortar_weapon(weapon) && airborne {
        let dir = pick_travel_vector(velocity_et, state, origin_et, true)
            .map(glam::Vec3::normalize)
            .or_else(|| {
                let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > 1e-6;
                if angles_set {
                    None
                } else {
                    Some(glam::Vec3::Z)
                }
            });
        return match dir {
            Some(dir) => {
                let spin = cg_time_ms as f32 * 0.25;
                et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin))
            }
            None => model_rotation(angles_deg),
        };
    }

    let angles_set = angles_deg.is_finite() && angles_deg.length_squared() > MIN_TRAVEL_LEN_SQ;
    if !angles_set {
        let dir = state
            .map(|s| s.pos.tr_delta)
            .filter(|d| d.is_finite() && d.length_squared() > MIN_TRAVEL_LEN_SQ)
            .map_or(glam::Vec3::Z, glam::Vec3::normalize);
        let spin = if airborne {
            cg_time_ms as f32 * 0.25
        } else {
            state.map_or(0.0, |s| s.time as f32)
        };
        return et_axis_to_bevy_rotation(missile_axis_from_forward(dir, spin));
    }

    model_rotation(angles_deg)
}

/// Vertical FOV (radians) for a horizontal FOV (degrees) at `aspect` (width / height).
#[must_use]
pub fn vertical_fov_rad(fov_x_deg: f32, aspect: f32) -> f32 {
    let half_x = (fov_x_deg.clamp(1.0, 179.0) * 0.5).to_radians();
    2.0 * (half_x.tan() / aspect.max(0.01)).atan()
}
