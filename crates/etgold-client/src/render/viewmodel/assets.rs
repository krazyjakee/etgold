use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::weapons::WeaponId;
use etgold_models::{Md3Model, TagPose, WeapLerpFrame};
use etgold_physics::weapon::WP_AMMO;
use etgold_physics::{PmFlags, WeaponState};

use super::pose::ProneCrawlTracker;
use crate::render::material::LightgridVariantKey;
use crate::render::models::ModelMaterial;
use crate::render::presets::VisualPreset;
use crate::render::weapons::{
    EjectBrassFunc, RifleBounds, WeaponAssets, held_ammo_custom_shader, syringe_custom_shader,
};

/// Uniform scale toward the eye applied to the viewmodel (depth compression).
pub(crate) const VIEWMODEL_DEPTH_SCALE: f32 = 0.125;
/// ET's `r_znear` for unscaled world geometry.
pub(crate) const ET_CAMERA_NEAR: f32 = 3.0;
/// Near plane for the depth-compressed first-person rig.
pub const LIVE_CAMERA_NEAR: f32 = ET_CAMERA_NEAR * VIEWMODEL_DEPTH_SCALE;

pub(super) const TEAM_AXIS: i32 = 1;
pub(super) const TEAM_ALLIES: i32 = 2;
pub(super) const PMF_FOLLOW: i32 = PmFlags::FOLLOW.bits() as i32;
pub(super) const WEAPON_RAISING: i32 = WeaponState::Raising as i32;
pub(super) const WP_PANZERFAUST: i32 = WeaponId::Panzerfaust.as_i32();
pub(super) const WP_MEDIC_SYRINGE: i32 = WeaponId::MedicSyringe.as_i32();
pub(super) const WP_KAR98: i32 = WeaponId::Kar98.as_i32();
pub(super) const WP_CARBINE: i32 = WeaponId::Carbine.as_i32();
pub(super) const WP_GARAND: i32 = WeaponId::Garand.as_i32();
pub(super) const WP_GPG40: i32 = WeaponId::Gpg40.as_i32();
pub(super) const WP_M7: i32 = WeaponId::M7.as_i32();
pub(super) const WP_GARAND_SCOPE: i32 = WeaponId::GarandScope.as_i32();
/// Default `cg_gunFovOffset` value (stock W:ET reference FOV).
pub(super) const DEFAULT_GUN_FOV_OFFSET: i32 = 75;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank MG42 (`EF_MOUNTEDTANK`).
pub(super) const MOUNTED_TANK_MG42_KEY: i32 = -100;
/// Synthetic [`ViewModelRig`] cache key for a mounted tank Browning (`EF_MOUNTEDTANK`).
pub(super) const MOUNTED_TANK_BROWNING_KEY: i32 = -101;
/// `CG_Scale(&flash, 0.6)`: first-person mounted tank MG flash scale (`cg_weapons.c:2928`).
pub(super) const MOUNTED_TANK_FLASH_SCALE: f32 = 0.6;

/// Per-surface CPU-animated vertex model.
#[derive(Debug, Clone)]
pub(super) struct AnimatedModel {
    pub(super) model: Arc<Md3Model>,
    pub(super) surfaces: Vec<(usize, Handle<Mesh>)>,
    pub(super) last: Option<(usize, usize, u32, bool)>,
}

#[derive(Debug, Clone)]
pub(super) struct PartRig {
    pub(super) index: usize,
    /// Index of the part's hand tag in the hands model (resolved once at build).
    pub(super) hands_tag: Option<usize>,
    /// Deployed mortar `W_PART_3` tag indices `[tag_barrel4, tag_barrel5]` for attaching bipod
    /// legs `W_PART_4` / `W_PART_5` (`cg_weapons.c:2165-2171`).
    pub(super) mortar_leg_tags: [Option<usize>; 2],
    pub(super) node: Entity,
    pub(super) anim: AnimatedModel,
}

/// First-person `WP_SATCHEL_DET` range indicator lights and distance dial needle attached on
/// `W_PART_1` (`cg_weapons.c:2099-2153`).
#[derive(Debug, Clone, Copy)]
pub(super) struct SatchelDetParts {
    pub(super) tag_rlight: Option<usize>,
    pub(super) tag_glight: Option<usize>,
    pub(super) tag_needle: Option<usize>,
    /// `(in_range: modModels[2], out_of_range: modModels[3])`.
    pub(super) rlight_nodes: Option<(Entity, Entity)>,
    /// `(in_range: modModels[5], out_of_range: modModels[4])`.
    pub(super) glight_nodes: Option<(Entity, Entity)>,
    /// Dial needle (`modModels[1]` with shader `modModels[2]`).
    pub(super) needle_node: Option<Entity>,
}

/// The built entities, models and materials of one `(weapon, team, shader_variant)` viewmodel.
pub(super) struct ViewModelContent {
    pub(super) entity: Entity,
    pub(super) assets: Arc<WeaponAssets>,
    pub(super) hands: Option<AnimatedModel>,
    /// Index of `tag_weapon` in the hands model.
    pub(super) hands_tag_weapon: Option<usize>,
    pub(super) gun_node: Entity,
    pub(super) rifle_bounds: Option<RifleBounds>,
    /// The gun's (static) `tag_flash` pose.
    pub(super) flash_tag: Option<TagPose>,
    pub(super) flash_node: Entity,
    /// Whether this viewmodel loaded a valid `flashModel` (`cg_weapons.c:2567`).
    pub(super) has_flash_model: bool,
    /// Akimbo pistols: both muzzles are hands tags (`tag_flash2` for `EV_FIRE_WEAPON`,
    /// `tag_flash` for `EV_FIRE_WEAPONB`) with one flash node each, children of the content.
    pub(super) akimbo: Option<AkimboFlashes>,
    /// Hands `tag_brass` indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    pub(super) hands_tag_brass: [Option<usize>; 2],
    /// Mounted tank MG brass point in gun space (`tag_brass` + 6 forward, `cg_weapons.c:226-235`).
    pub(super) mounted_brass: Option<glam::Vec3>,
    /// `ejectBrassFunc` and `firstPerson.ejectBrassOffset` (forward, right, up).
    pub(super) brass: Option<(EjectBrassFunc, glam::Vec3)>,
    /// Rifle grenade (`modModels[0]` on hands' animated `tag_scope` or gun's `tag_flash`) for
    /// `WP_M7` / `WP_GPG40` / `WP_CARBINE` / `WP_KAR98`.
    pub(super) rifle_grenade: Option<(Option<usize>, Entity)>,
    /// Satchel detonator range lights and dial needle on `W_PART_1` (`WP_SATCHEL_DET`).
    pub(super) satchel_det: Option<SatchelDetParts>,
    pub(super) parts: Vec<PartRig>,
    /// Lit viewmodel surface materials (hands, gun, parts; excludes additive flashes) paired
    /// with their base albedo tint for per-frame BSP lightgrid modulation.
    pub(super) lit_materials: Vec<(ModelMaterial, Color)>,
    pub(super) last_lightgrid: Option<LightgridVariantKey>,
    /// Last quantized barrel-heat level applied to mounted tank MG materials (`0..=31`).
    pub(super) last_heat_q: Option<u8>,
    /// Last quantized muzzle-flash dynamic light intensity applied to viewmodel materials.
    pub(super) last_muzzle_dlight_q: Option<u8>,
}

/// First-person akimbo muzzles on the hands model (`CG_AddPlayerWeapon`: `tag_flash2` /
/// `tag_flash` of `parent`).
#[derive(Debug, Clone, Copy)]
pub(super) struct AkimboFlashes {
    /// Hands tag indices by fire hand (`[EV_FIRE_WEAPON, EV_FIRE_WEAPONB]`).
    pub(super) tags: [Option<usize>; 2],
    pub(super) nodes: [Entity; 2],
}

/// Cache key `(weapon, team, shader_variant)` where `shader_variant` is `0` (default),
/// `1` (`modModels[0]`), or `2` (`modModels[1]`).
pub(super) type ViewModelKey = (i32, i32, u8);

/// The spawned viewmodel and its animation state.
#[derive(Resource, Default)]
pub struct ViewModelRig {
    pub(super) root: Option<Entity>,
    pub(super) key: Option<ViewModelKey>,
    pub(super) content: Option<ViewModelContent>,
    /// Previously built viewmodels by `(weapon, team, shader_variant)`, hidden under the root:
    /// switching back re-shows it instead of rebuilding its meshes and materials.
    pub(super) cached: std::collections::HashMap<ViewModelKey, ViewModelContent>,
    pub(super) life: Option<(i32, i16)>,
    pub(super) lerp: WeapLerpFrame,
    pub(super) fired_ms: Option<i32>,
    /// Spectated set-weapon `mountedWeaponAngles` initialized once from `snap.viewangles`.
    pub(super) spectated_mounted: Option<(i32, glam::Vec3)>,
    /// Prone-crawl 200 ms retraction/extension state.
    pub(super) prone_crawl: ProneCrawlTracker,
    /// VFS the content was built from (rebuilt on a new mount).
    pub(super) vfs_id: usize,
    /// Loaded map identity the content was built against (rebuilt on map change so `animMap`
    /// animations re-register after `Q3MaterialAnimations::clear`).
    pub(super) map_ptr: usize,
    /// [`TextureCache::epoch`] the content was built with (rebuilt after `vid_restart`).
    pub(super) texture_epoch: u32,
    /// Active visual preset the content was built with (rebuilt on `Classic` <-> `ET Gold` toggle).
    pub(super) preset: VisualPreset,
    /// Active server game profile the content was built with (rebuilt across mod switches).
    pub(super) game_profile: etgold_physics::GameProfile,
}

/// Reusable scratch buffers and cached cvar state for [`super::sync_viewmodel_system`].
pub struct ViewModelScratch {
    pub(super) positions: Vec<glam::Vec3>,
    pub(super) normals: Vec<glam::Vec3>,
    pub(super) last_cvar_gen: Option<u64>,
    pub(super) draw_gun: i32,
    /// `cg_gun_x` / `cg_gun_y` / `cg_gun_z` (forward, left, up).
    pub(super) gun_offset: glam::Vec3,
    /// `cg_gunFovOffset` (`75` stock default; `0` enables ET:Legacy dynamic gun FOV).
    pub(super) gun_fov_offset: i32,
    /// `cg_fov` cvar value if registered (`None` falls back to `session.cgame.view.settings.fov`).
    pub(super) cg_fov: Option<f32>,
    /// `cg_muzzleFlash` (`0` off, `1` 1P+3P, `2` 3P only).
    pub(super) muzzle_flash: i32,
    /// `cg_muzzleFlashDlight` (`0` follow `cg_muzzleFlash`, `1` off, `2` on, `3` 3P only).
    pub(super) muzzle_flash_dlight: i32,
    /// `cg_muzzleFlashOld` (`0` ET:Legacy `.weap` `flashScale`, `1` unscaled 2.60b).
    pub(super) muzzle_flash_old: i32,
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
            muzzle_flash: 1,
            muzzle_flash_dlight: 0,
            muzzle_flash_old: 0,
        }
    }
}

/// Selects the cached first-person custom shader variant (`0` default, `1` `modModels[0]`,
/// `2` `modModels[1]`) for `WP_AMMO` and `WP_MEDIC_SYRINGE`.
pub(super) fn viewmodel_shader_variant(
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
