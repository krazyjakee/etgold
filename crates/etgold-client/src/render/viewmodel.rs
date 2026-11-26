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
    Md3Model, SkinMapping, TagPose, TagTransform, WeapLerpFrame, angles_to_axis, part_frame,
};
use etgold_physics::weapon::{
    ATTRIBUT_AKIMBO, WEAPON_TYPE_GRENADE, WEAPON_TYPE_MELEE, WEAPON_TYPE_RIFLE,
    WEAPON_TYPE_SCOPABLE, WEAPON_TYPE_SCOPED, WEAPON_TYPE_SYRINGUE, WP_SATCHEL,
};
use etgold_physics::{PERS_HWEAPON_USE, PERS_TEAM, weapon_entry};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource};
use super::lighting::{lightgrid_et_tint, sample_viewmodel_lightgrid_et};
use super::material::{LightgridVariantKey, Q3EnhancedMaterial, Q3MaterialAnimations};
use super::models::{
    ModelMaterial, Q3ModelAssetCtx, et_axis_to_bevy_rotation, evaluated_mesh_to_bevy_mesh,
    md3_parts_q3, model_material_q3, tag_model_deform_entity, tag_pose_to_bevy,
    update_bevy_mesh_positions_normals_in_place,
};
use super::presets::RenderSettings;
use super::weapons::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING, EjectBrassFunc, FirstPersonBrass,
    MUZZLE_FLASH_TIME_MS, MuzzleAnchors, WeaponAssetCache, WeaponAssets, entity_fired_this_frame,
    et_anchor_to_bevy, weapon_draws_muzzle_flash_model,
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
/// `PMF_FOLLOW` (spectator following another player).
const PMF_FOLLOW: i32 = 0x1000;
/// `PMF_LIMBO`.
const PMF_LIMBO: i32 = 0x4000;
/// `EF_DEAD`.
const EF_DEAD: i32 = 0x0000_0001;
/// `EF_FIRING`.
const EF_FIRING: i32 = 0x0000_0080;
/// `WEAPON_DROPPING`.
const WEAPON_DROPPING: i32 = 3;
/// `WEAPON_RELOADING`.
const WEAPON_RELOADING: i32 = 9;
/// `PW_OPS_DISGUISED`.
const PW_OPS_DISGUISED: usize = 7;
/// `WP_MOBILE_MG42` (muzzle flash / weapon defaults for Axis mounted tank MG42).
const WP_MOBILE_MG42: i32 = 30;
/// `WP_MOBILE_BROWNING` (muzzle flash / weapon defaults for Allied mounted tank Browning).
const WP_MOBILE_BROWNING: i32 = 49;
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

/// Whether `weapon` uses `modModels[0]` attached to the hands model's animated `tag_scope`
/// for its first-person rifle grenade (`WP_KAR98` / `WP_CARBINE` / `WP_GPG40` / `WP_M7`).
#[must_use]
pub const fn carries_rifle_grenade_mod(weapon: i32) -> bool {
    matches!(weapon, 23 | 24 | 37 | 38)
}

/// Whether the first-person rifle grenade (`modModels[0]` on hands' `tag_scope`) should be visible
/// for `weapon` during `weapAnim` `anim`:
/// - On `WP_GPG40` (`37`) and `WP_M7` (`38`), visible in all animations except `ATTACK2` (when the
///   grenade has just launched).
/// - On `WP_KAR98` (`23`) and `WP_CARBINE` (`24`), visible only during `ALTSWITCHTO` /
///   `ALTSWITCHFROM` while detaching or attaching the grenade.
#[must_use]
pub const fn rifle_grenade_visible(weapon: i32, anim: usize) -> bool {
    match weapon {
        37 | 38 => anim != weap_anim::ATTACK2,
        23 | 24 => matches!(anim, weap_anim::ALTSWITCHTO | weap_anim::ALTSWITCHFROM),
        _ => false,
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

/// Ordered VFS `.md3`/`.mdc` model candidates for the first-person mounted tank MG, with clean
/// fallbacks across stock W:ET (`pak0`) and ET:Legacy (`pak3`).
#[must_use]
pub const fn mounted_tank_mg_model_candidates(browning: bool) -> &'static [&'static str] {
    if browning {
        &[
            "models/mapobjects/tanks_sd/browning.md3",
            "models/weapons2/browning/v_browning.md3",
            "models/weapons2/browning/v_brown30cal.md3",
            "models/weapons2/browning/brown30cal_3rd.md3",
            "models/mapobjects/tanks_sd/mg42.md3",
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/weapons_sd/mg42_b.md3",
        ]
    } else {
        &[
            "models/mapobjects/tanks_sd/mg42.md3",
            "models/multiplayer/mg42/v_mg42.md3",
            "models/mapobjects/weapons_sd/mg42_b.md3",
            "models/multiplayer/mg42/mg42_3rd.md3",
            "models/weapons2/browning/v_brown30cal.md3",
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

/// Hand pose in ET world space (`CG_CalculateWeaponPosition`): the view origin moved by the
/// view-space `offset` (`x` forward, `y` left, `z` up) and the view angles plus `angles_deg`.
#[must_use]
pub fn viewmodel_hand_pose(
    eye: glam::Vec3,
    view_angles: glam::Vec3,
    offset: glam::Vec3,
    angles_deg: glam::Vec3,
) -> TagTransform {
    let view_axis = angles_to_axis(view_angles);
    TagTransform {
        name: String::new(),
        origin: eye + view_axis * offset,
        axis: angles_to_axis(view_angles + angles_deg),
    }
}

/// `point` scaled toward `eye` by `scale` (projection-invariant depth compression).
#[must_use]
pub fn depth_compress(eye: glam::Vec3, point: glam::Vec3, scale: f32) -> glam::Vec3 {
    eye + (point - eye) * scale
}

/// Hand / magazine blend-outs of `CG_AddPlayerWeapon` for first-person `weaponLink` parts.
#[must_use]
pub fn part_hidden(weapon: i32, part: usize, weaponstate: i32, anim: usize, frame: usize) -> bool {
    let reloading = weaponstate == WEAPON_RELOADING;
    match weapon {
        // Panzerfaust: right hand only while dropping.
        5 => part == 4 && weaponstate != WEAPON_DROPPING,
        // Pistols: left hand only while reloading; silencer-screwing hands.
        2 | 7 | 14 | 39 => {
            (part == 3 && !reloading)
                || (weapon == 14 && part == 5 && frame < 55)
                || (weapon == 39 && part == 6 && (frame < 55 || (frame > 79 && frame < 82)))
        }
        // Garand / Kar98: right hand while reloading or detaching the rifle grenade.
        23 | 24 => {
            part == 2
                && ((frame > 57 && frame < 65) || (!reloading && anim != weap_anim::ALTSWITCHTO))
        }
        // Rifle grenade launchers: right hand only while attaching the grenade.
        37 | 38 => part == 2 && ((frame > 130 && frame < 136) || anim != weap_anim::ALTSWITCHFROM),
        // Scoped rifles: right hand only while reloading.
        25 | 31 => part == 2 && ((frame > 58 && frame < 65) || !reloading),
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

fn spawn_animated(
    commands: &mut Commands,
    parent: Entity,
    model: Arc<Md3Model>,
    skin: Option<&SkinMapping>,
    ctx: &mut Q3ModelAssetCtx<'_>,
    lit_materials: &mut Vec<(ModelMaterial, Color)>,
) -> AnimatedModel {
    let mut surfaces = Vec::new();
    for idx in 0..model.surfaces.len() {
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(material) = model
            .resolve_shader(idx, skin)
            .and_then(|shader| model_material_q3(ctx, shader))
        else {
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
    node: Entity,
    anim: AnimatedModel,
}

/// The built entities, models and materials of one `(weapon, team)` viewmodel.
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
    /// `ejectBrassFunc` and `firstPerson.ejectBrassOffset` (forward, right, up).
    brass: Option<(EjectBrassFunc, glam::Vec3)>,
    /// Rifle grenade (`modModels[0]` on hands' animated `tag_scope`) for `WP_M7` / `WP_GPG40` /
    /// `WP_CARBINE` / `WP_KAR98`.
    rifle_grenade: Option<(Option<usize>, Entity)>,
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

/// The spawned viewmodel and its animation state.
#[derive(Resource, Default)]
pub struct ViewModelRig {
    root: Option<Entity>,
    key: Option<(i32, i32)>,
    content: Option<ViewModelContent>,
    /// Previously built viewmodels by `(weapon, team)`, hidden under the root (#218): switching
    /// back to a weapon re-shows it instead of rebuilding its meshes and materials.
    cached: std::collections::HashMap<(i32, i32), ViewModelContent>,
    lerp: WeapLerpFrame,
    fired_ms: Option<i32>,
    /// VFS the content was built from (rebuilt on a new mount, #204).
    vfs_id: usize,
    /// [`TextureCache::epoch`] the content was built with (rebuilt after `vid_restart`).
    texture_epoch: u32,
}

fn team_skin<'a>(
    team: i32,
    skin: Option<&'a str>,
    axis: Option<&'a str>,
    allied: Option<&'a str>,
) -> Option<&'a str> {
    match team {
        TEAM_AXIS => axis.or(skin),
        TEAM_ALLIES => allied.or(skin),
        _ => skin,
    }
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
        key: (i32, i32),
        fallback_model: &str,
    ) {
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
        self.lerp = WeapLerpFrame::default();
        self.fired_ms = None;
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
        self.content = self.build(commands, cache, ctx, assets, fallback_model, key.0, key.1);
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
            }));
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
        let flash_model = assets
            .file
            .first_person
            .flash_model
            .as_deref()
            .and_then(|p| cache.model(vfs, p))
            .or_else(|| cache.model(vfs, "models/weapons2/machinegun/mg42_flash.md3"))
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
        let brass = Some(mounted_tank_mg_brass(&assets.file));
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
            brass,
            rifle_grenade: None,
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
            .map(|m| spawn_animated(commands, content, m, None, ctx, &mut lit_materials));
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
        let gun_skin = team_skin(
            team,
            fp.skin.as_deref(),
            fp.axis_skin.as_deref(),
            fp.allied_skin.as_deref(),
        )
        .and_then(|s| cache.skin(vfs, s));
        let gun_model = gun_path.as_deref().and_then(|p| cache.model(vfs, p));
        if let Some(model) = &gun_model {
            let parts = md3_parts_q3(model, 0, gun_skin.as_deref(), ctx);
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
        for part in &fp.parts {
            let Some(model) = cache.model(vfs, &part.model) else {
                continue;
            };
            let skin = team_skin(
                team,
                part.skin.as_deref(),
                part.axis_skin.as_deref(),
                part.allied_skin.as_deref(),
            )
            .and_then(|s| cache.skin(vfs, s));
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
                ctx,
                &mut lit_materials,
            );
            parts.push(PartRig {
                index: part.index,
                hands_tag: hands_tag(&part.tag),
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
            brass,
            rifle_grenade,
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
}

impl Default for ViewModelScratch {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            last_cvar_gen: None,
            draw_gun: 1,
            gun_offset: glam::Vec3::ZERO,
        }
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
    let draw_gun = if let Some(c) = cvars.as_deref() {
        let cvar_gen = c.0.generation();
        if scratch.last_cvar_gen != Some(cvar_gen) {
            scratch.draw_gun = c.0.get_i32("cg_drawGun").unwrap_or(1);
            scratch.gun_offset = gun_offset_cvars(&c.0);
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
        weapon: vm.map_or(0, |v| v.0),
    };
    let mounted_tank = mounted_tank_viewmodel_visible(&hide_input);
    let Some((weapon, fallback_model, offset, sway)) =
        vm.filter(|_| !viewmodel_hidden(&hide_input))
    else {
        rig.hide(&mut nodes);
        return;
    };

    cache.sync_vfs(&vfs.vfs);
    let root = *rig
        .root
        .get_or_insert_with(|| spawn_viewmodel_root(&mut commands));
    let following = ps.pm_flags & PMF_FOLLOW != 0;
    let viewed_team = session
        .cgame
        .state
        .players
        .get(&ps.client_num)
        .map(|p| p.team as i32)
        .filter(|&t| t == TEAM_AXIS || t == TEAM_ALLIES)
        .unwrap_or(hide_input.team);
    let (rig_weapon, team) = if mounted_tank {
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
            (MOUNTED_TANK_BROWNING_KEY, TEAM_ALLIES)
        } else {
            (MOUNTED_TANK_MG42_KEY, TEAM_AXIS)
        }
    } else {
        // Sleeves, gloves and team gun skins follow the followed player's team and stolen uniform.
        let skin_base_team = if following {
            viewed_team
        } else {
            hide_input.team
        };
        (
            weapon,
            viewmodel_skin_team(skin_base_team, weapon, &ps.powerups),
        )
    };
    let vfs_id = Arc::as_ptr(&vfs.vfs) as usize;
    let texture_epoch = asset_params.textures.epoch();
    if rig.vfs_id != vfs_id || rig.texture_epoch != texture_epoch {
        rig.despawn_content(&mut commands);
        rig.vfs_id = vfs_id;
        rig.texture_epoch = texture_epoch;
    }
    if rig.key != Some((rig_weapon, team)) {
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
            (rig_weapon, team),
            if mounted_tank { "" } else { fallback_model },
        );
    }
    let ViewModelRig {
        content,
        lerp,
        fired_ms,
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

    // `CG_WeaponAnimation`: hands frames from `ps->weapAnim` (skipped for mounted tank MG).
    let now_ms = frame.cg_time_ms;
    let (old, cur, backlerp) = if mounted_tank {
        (0, 0, 0.0)
    } else {
        lerp.run(&assets.anims, ps.weap_anim, now_ms);
        (lerp.old_frame, lerp.frame, lerp.backlerp)
    };
    let anim_index = (ps.weap_anim & !etgold_models::ANIM_TOGGLEBIT).max(0) as usize;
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
    if let Some(tag) = tag_weapon.as_ref()
        && let Ok((mut t, _)) = nodes.get_mut(content.gun_node)
    {
        t.set_if_neq(tag_pose_to_bevy(tag));
    }
    let has_hands = content.hands.is_some();
    for part in &mut content.parts {
        let tag = content
            .hands
            .as_ref()
            .and_then(|h| h.tag(part.hands_tag, old, cur, backlerp));
        let hidden = current_anim.is_some_and(|a| a.hides_part(part.index))
            || part_hidden(weapon, part.index, ps.weaponstate, anim_index, cur);
        if let Ok((mut t, mut v)) = nodes.get_mut(part.node) {
            if let Some(tag) = &tag {
                t.set_if_neq(tag_pose_to_bevy(tag));
            }
            v.set_if_neq(if hidden || (tag.is_none() && has_hands) {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            });
        }
        if !hidden {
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
    if let Some((tag_idx, node)) = content.rifle_grenade {
        let tag = content
            .hands
            .as_ref()
            .and_then(|h| h.tag(tag_idx, old, cur, backlerp));
        let visible = !mounted_tank && rifle_grenade_visible(weapon, anim_index) && tag.is_some();
        if let Ok((mut t, mut v)) = nodes.get_mut(node) {
            if let Some(tag) = &tag {
                t.set_if_neq(tag_pose_to_bevy(tag));
            }
            v.set_if_neq(if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
    }

    // Muzzle flash on the gun's `tag_flash` for `MUZZLE_FLASH_TIME` after firing (#387 direct
    // shot handoff, #401 flamethrower flash MD3 exemption).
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
    let flash_tag = content.flash_tag;
    let flash_on = (mounted_tank || weapon_draws_muzzle_flash_model(weapon))
        && fired_ms
            .is_some_and(|t| t == now_ms || now_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS);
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
        let scale = flash_scale(assets.file.first_person.flash_scale);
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

    // Root: hand / mounted tank MG pose compressed toward the eye. `cg_gun_x/y/z` (ET:Legacy
    // `cg_gunX/Y/Z`) push the gun along the view axes (`gunoff`).
    let (effective_offset, effective_sway) = if mounted_tank {
        let (mg_offset, mg_sway, _) = mounted_tank_mg_motion(
            now_ms,
            *fired_ms,
            ps.e_flags & EF_FIRING != 0,
            ps.cur_weap_heat,
        );
        (mg_offset, mg_sway)
    } else {
        (offset, sway)
    };
    let view_axis = angles_to_axis(*view_angles);
    let hand = TagPose {
        origin: *eye + view_axis * (effective_offset + scratch.gun_offset),
        axis: angles_to_axis(*view_angles + effective_sway),
    };
    if let Ok((mut t, mut v)) = nodes.get_mut(root) {
        t.set_if_neq(Transform {
            translation: et_to_bevy_pos(depth_compress(*eye, hand.origin, VIEWMODEL_DEPTH_SCALE)),
            rotation: et_axis_to_bevy_rotation(hand.axis),
            scale: Vec3::splat(VIEWMODEL_DEPTH_SCALE),
        });
        v.set_if_neq(Visibility::Inherited);
    }

    // Uncompressed muzzle for the muzzle flash VFX / dynamic light.
    let gun = match &tag_weapon {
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
    fn rifle_grenade_mod_visibility_follows_m7_and_gpg40_animations() {
        for w in [23, 24, 37, 38] {
            assert!(carries_rifle_grenade_mod(w));
        }
        assert!(!carries_rifle_grenade_mod(3));
        assert!(!carries_rifle_grenade_mod(25));

        // M7 / GPG40 show the attached grenade during equip, idle, reload, raise, drop,
        // and hide it once launched on ATTACK2.
        for launcher in [37, 38] {
            assert!(rifle_grenade_visible(launcher, weap_anim::ALTSWITCHFROM));
            assert!(rifle_grenade_visible(launcher, weap_anim::IDLE2));
            assert!(rifle_grenade_visible(launcher, weap_anim::RELOAD2));
            assert!(!rifle_grenade_visible(launcher, weap_anim::ATTACK2));
        }
        // Base rifles (Kar98 / Carbine) only show the grenade while detaching/attaching it.
        for rifle in [23, 24] {
            assert!(rifle_grenade_visible(rifle, weap_anim::ALTSWITCHTO));
            assert!(rifle_grenade_visible(rifle, weap_anim::ALTSWITCHFROM));
            assert!(!rifle_grenade_visible(rifle, weap_anim::IDLE1));
            assert!(!rifle_grenade_visible(rifle, weap_anim::ATTACK1));
            assert!(!rifle_grenade_visible(rifle, weap_anim::RELOAD1));
        }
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
    fn hand_pose_composes_offset_in_view_space() {
        let eye = glam::Vec3::new(100.0, 200.0, 64.0);
        let rest = viewmodel_hand_pose(eye, glam::Vec3::ZERO, glam::Vec3::ZERO, glam::Vec3::ZERO);
        assert!((rest.origin - eye).length() < 1e-4);
        assert!((rest.axis.x_axis - glam::Vec3::X).length() < 1e-5);
        // Facing north (yaw 90): view-forward is world +Y, view-left is world -X.
        let pose = viewmodel_hand_pose(
            eye,
            glam::Vec3::new(0.0, 90.0, 0.0),
            glam::Vec3::new(-2.0, 1.0, 0.5),
            glam::Vec3::new(0.0, 5.0, 0.0),
        );
        assert!((pose.origin - (eye + glam::Vec3::new(-1.0, -2.0, 0.5))).length() < 1e-4);
        let fwd = pose.axis.x_axis;
        let yaw = fwd.y.atan2(fwd.x).to_degrees();
        assert!((yaw - 95.0).abs() < 1e-3);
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
        assert!(part_hidden(7, 3, 0, weap_anim::IDLE1, 0));
        assert!(!part_hidden(7, 3, WEAPON_RELOADING, weap_anim::RELOAD1, 20));
        assert!(!part_hidden(7, 0, 0, weap_anim::IDLE1, 0));
        // Panzerfaust right hand only while dropping.
        assert!(part_hidden(5, 4, 0, weap_anim::IDLE1, 0));
        assert!(!part_hidden(5, 4, WEAPON_DROPPING, weap_anim::DROP, 0));
        // Thompson reload pop.
        assert!(part_hidden(8, 1, WEAPON_RELOADING, weap_anim::RELOAD1, 30));
        assert!(!part_hidden(8, 1, WEAPON_RELOADING, weap_anim::RELOAD1, 40));
        assert!(!part_hidden(3, 2, 0, weap_anim::IDLE1, 0));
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
            overheat: 0.0,
            reload_progress: None,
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
}
