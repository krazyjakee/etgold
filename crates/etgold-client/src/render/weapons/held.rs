//! Third-person held weapons on a character's `tag_weapon` / `tag_weapon2`
//! (`CG_AddPlayerWeapon` with `ps == NULL`): `modModels` attachments, custom upgrade shaders,
//! post-throw hiding and the third-person muzzle flash.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, EF_ZOOMING};
use etgold_cgame::weapons::WeaponId;
use etgold_cgame::{SkillCategory, SkillLevelTable};
use etgold_models::{TagPose, WeaponFile, angles_to_axis};
use etgold_physics::weapon::{
    WEAPON_TYPE_MG, WEAPON_TYPE_RIFLE, WEAPON_TYPE_RIFLENADE, WEAPON_TYPE_SCOPABLE,
    WEAPON_TYPE_SCOPED, WEAPON_TYPE_SET, weapon_entry,
};
use etgold_vfs::Vfs;

use super::fire::{
    EjectBrassFunc, MuzzleAnchor, MuzzleAnchors, ThirdPersonBrass, collect_frame_shooters_into,
};
use super::{
    EF_PRONE_MOVING, ModelParts, RifleBounds, SYRINGE_VISUAL_RECOVERY_TIME_MS, WeaponAssetCache,
    muzzle_flash_active, muzzle_flash_roll_deg, weapon_draws_muzzle_flash_model,
};
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::LiveEntity;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::characters::{CharacterAnimState, CharacterRig, EF_DEAD};
use crate::render::fog::MapCollision;
use crate::render::material::ModelMaterialCache;
use crate::render::missing_model::{SMALL_MARKER_WIDTH, spawn_missing_model_marker};
use crate::render::models::{
    Q3ModelAssetCtx, Q3ModelAssetParams, tag_model_deform_entity, tag_pose_to_bevy,
};
use crate::ui::CvarStore;
use crate::ui::hud_extras::skill_available;
use crate::vfx::particles::should_draw_muzzle_flash;

/// Cached visibility state of third-person muzzle flash nodes to skip redundant ECS lookups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlashVisState {
    Off,
    OnAll,
    OnHand(bool),
}

/// Third-person held weapon state on a character root.
#[derive(Component, Debug, Clone, Default)]
pub struct HeldWeapon {
    weapon: i32,
    /// Uniform team the skins were chosen for.
    team: i32,
    /// Active custom shader override (`WP_AMMO` Signals Lv1, `WP_MEDIC_SYRINGE` recovery / First
    /// Aid Lv4).
    custom_shader: Option<String>,
    holders: Vec<Entity>,
    rifle_bounds: Option<RifleBounds>,
    /// Flash nodes: `(entity, left_hand, base_tag_pose)` where `left_hand` rides `tag_weapon2`.
    flashes: Vec<(Entity, bool, TagPose)>,
    /// `.weap` `thirdPerson.flashScale` (`None` -> unscaled `1.0`).
    flash_scale: Option<f32>,
    /// Socketed rifle-grenade projectile nodes (`WP_GPG40` / `WP_M7` on `tag_prj`), hidden once
    /// fired (`cent->firedTime != 0`).
    socketed_grenades: Vec<Entity>,
    /// Both hands hold a gun (akimbo pistols): only the firing hand flashes.
    akimbo: bool,
    /// `.weap` brass ejection of the held weapon.
    brass: Option<ThirdPersonBrass>,
    fired_ms: Option<i32>,
    /// Last synced holder visibility (`None` until applied to spawned entities).
    last_hidden: Option<bool>,
    /// Last synced socketed-grenade visibility (`None` until applied to spawned entities).
    last_grenade_on: Option<bool>,
    /// Last synced muzzle-flash visibility state (`None` until applied to spawned entities).
    last_flash_vis: Option<FlashVisState>,
}

/// Returns `true` for weapons whose third-person custom shader can change dynamically while held
/// (`WP_AMMO` Signals Lv1, `WP_MEDIC_SYRINGE` recovery / First Aid Lv4) (#123).
#[must_use]
pub(super) const fn weapon_has_dynamic_custom_shader(weapon: i32) -> bool {
    weapon == WeaponId::AmmoPack.as_i32() || weapon == WeaponId::MedicSyringe.as_i32()
}

/// Whether a third-person weapon is hidden (`CG_AddPlayerWeapon` early returns): binoculars
/// up, manning a mounted gun, dead, or crawling with anything but a heavy MG.
#[must_use]
pub(super) const fn held_weapon_hidden(weapon: i32, e_flags: i32) -> bool {
    if weapon <= 0 {
        return true;
    }
    if e_flags & (EF_ZOOMING | EF_MG42_ACTIVE | EF_AAGUN_ACTIVE | EF_MOUNTEDTANK | EF_DEAD) != 0 {
        return true;
    }
    e_flags & EF_PRONE_MOVING != 0 && !matches!(weapon, 30 | 47 | 49 | 50)
}

/// Post-throw hide window `(start_ms, end_ms)` after `cent->firedTime` (`CG_AddPlayerWeapon`,
/// `cg_weapons.c:1606-1658`): hides throwables in third person while the hands are empty.
#[must_use]
pub(super) const fn post_throw_hide_window_ms(weapon: i32) -> Option<(i32, i32)> {
    Some(match weapon {
        // `WP_GRENADE_LAUNCHER`, `WP_GRENADE_PINEAPPLE`, `WP_LANDMINE`.
        4 | 9 | 26 => (80, 700),
        // `WP_AMMO`, `WP_MEDKIT`, `WP_SATCHEL`.
        12 | 19 | 27 => (60, 700),
        // `WP_DYNAMITE`, `WP_SMOKE_BOMB`.
        15 | 29 => (100, 1900),
        // `WP_SMOKE_MARKER`.
        22 => (200, 1900),
        _ => return None,
    })
}

/// Whether `weapon` is inside its third-person post-throw hide window (`cg.time > fired + start`
/// and `cg.time < fired + end`).
#[must_use]
pub(super) const fn post_throw_hidden(weapon: i32, fired_ms: Option<i32>, now_ms: i32) -> bool {
    let (Some((start, end)), Some(fired)) = (post_throw_hide_window_ms(weapon), fired_ms) else {
        return false;
    };
    let elapsed = now_ms.wrapping_sub(fired);
    elapsed > start && elapsed < end
}

/// Local Bevy [`Transform`] for a third-person held weapon on `tag_weapon`
/// (`CG_AddPlayerWeapon`, `cg_weapons.c:1788-1817`).
///
/// `WP_LANDMINE` is rotated (`yaw + 270`, `pitch - 20`), shifted `-4.0` along its rotated forward
/// axis, and scaled to `0.8x`; all other weapons sit at identity.
#[must_use]
pub(super) fn third_person_weapon_local_transform(weapon: i32) -> Transform {
    if weapon == 26 {
        let axis = angles_to_axis(glam::Vec3::new(-20.0, 270.0, 0.0));
        let origin = -4.0 * axis.x_axis;
        return tag_pose_to_bevy(&TagPose { origin, axis }).with_scale(Vec3::splat(0.8));
    }
    Transform::IDENTITY
}

/// Third-person `modModels` attachment specification (`CG_AddPlayerWeapon`,
/// `cg_weapons.c:2334-2381`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThirdPersonMod {
    /// Rifle-grenade launcher holder (`modModels[1]` on `tag_flash`) plus an optional socketed
    /// grenade (`missileModel` on `tag_prj` for `WP_M7` / `WP_GPG40`, hidden once fired).
    RifleGrenade {
        /// Whether the weapon carries a socketed rifle grenade before firing (`WP_GPG40`/`WP_M7`).
        socketed_grenade: bool,
        /// `WP_GPG40` `0.6x` scale + origin fixup (`cg_weapons.c:2342-2355`).
        gpg40_scale_fixup: bool,
    },
    /// Third-person rifle scope (`modModels[2]` on `tag_scope`).
    RifleScope,
    /// Third-person MG42 / Browning bipod (`modModels[0]` on `tag_bipod`; frame `0` when deployed,
    /// frame `1` when stowed).
    MgBipod { frame: usize },
}

/// Resolves the third-person `modModels` attachment for `weapon` (`cg_weapons.c:2334-2381`).
#[must_use]
pub(super) fn third_person_mod(weapon: i32) -> Option<ThirdPersonMod> {
    let kind = weapon_entry(weapon).kind;
    if kind & WEAPON_TYPE_RIFLENADE != 0 {
        Some(ThirdPersonMod::RifleGrenade {
            socketed_grenade: matches!(weapon, 37 | 38),
            gpg40_scale_fixup: weapon == 37,
        })
    } else if kind & WEAPON_TYPE_RIFLE != 0
        && kind & (WEAPON_TYPE_SCOPABLE | WEAPON_TYPE_SCOPED) != 0
    {
        Some(ThirdPersonMod::RifleScope)
    } else if kind & WEAPON_TYPE_MG != 0 {
        Some(ThirdPersonMod::MgBipod {
            frame: usize::from(kind & WEAPON_TYPE_SET == 0),
        })
    } else {
        None
    }
}

/// Launcher-local Bevy [`Transform`] for the socketed `WP_GPG40` rifle grenade on `tag_prj`
/// (`cg_weapons.c:2342-2355`: `0.6x` scale and `0.12` forward / `0.15` right / `0.3` up shift).
#[must_use]
pub(super) fn gpg40_socketed_grenade_transform(tag_prj: &TagPose) -> Transform {
    // ET axis convention: +X forward, +Y left (`right = -Y`), +Z up.
    let pose = TagPose {
        origin: tag_prj.origin * 0.6 + glam::Vec3::new(0.12, -0.15, 0.3),
        axis: tag_prj.axis,
    };
    tag_pose_to_bevy(&pose).with_scale(Vec3::splat(0.6))
}

/// Spawns the meshes of a third-person weapon (or attachment) under `parent`: they never cast
/// shadows (they vanish inside the character's own) and sample the character root's
/// `LightgridLit` via `LightgridTemplate`.
fn spawn_attachment_meshes(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    parts: &ModelParts,
) {
    for (mesh, material) in parts.iter() {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        let entity = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            parent,
            false,
            lit,
        );
        tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
    }
}

/// Spawns a single non-shadow-casting attachment mesh directly under `parent` at `local`,
/// collapsing the empty wrapper entity that would otherwise sit above single-surface weapons and
/// weapon mods (#122).
fn spawn_single_attachment_mesh(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    name: &'static str,
    local: Transform,
    mesh: &Handle<Mesh>,
    material: &crate::render::models::ModelMaterial,
) -> Entity {
    let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
    let entity = material.spawn_lightgrid_child(commands, mesh.clone(), local, parent, false, lit);
    commands
        .entity(entity)
        .insert((Name::new(name), Visibility::Inherited));
    tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
    entity
}

/// Spawns `parts` under `parent` at `local`, collapsing the wrapper node when `parts.len() == 1`
/// (#122).
fn spawn_attachment_node(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    name: &'static str,
    local: Transform,
    parts: &ModelParts,
) -> Entity {
    if let [(mesh, material)] = parts.as_slice() {
        return spawn_single_attachment_mesh(commands, ctx, parent, name, local, mesh, material);
    }
    let node = commands
        .spawn((
            Name::new(name),
            local,
            Visibility::Inherited,
            ChildOf(parent),
        ))
        .id();
    spawn_attachment_meshes(commands, ctx, node, parts);
    node
}

/// Spawns third-person `modModels` attachments (`cg_weapons.c:2334-2381`) as children of
/// `holder`, returning any socketed rifle-grenade node so it can hide after firing.
#[allow(clippy::too_many_arguments)]
fn spawn_third_person_weapon_mods(
    commands: &mut Commands,
    cache: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    vfs: &Vfs,
    holder: Entity,
    gun_model_path: &str,
    weapon: i32,
    weap: &WeaponFile,
) -> Option<Entity> {
    let spec = third_person_mod(weapon)?;
    let gun_model = cache.model(vfs, gun_model_path)?;
    match spec {
        ThirdPersonMod::RifleGrenade {
            socketed_grenade,
            gpg40_scale_fixup,
        } => {
            let launcher_path = weap.mod_models[1].as_deref()?;
            let tag_flash = gun_model.interpolate_tag_pose("tag_flash", 0, 0, 0.0)?;
            let launcher_parts = cache.static_parts(launcher_path, None, ctx)?;
            let launcher = spawn_attachment_node(
                commands,
                ctx,
                holder,
                "WeaponModLauncher",
                tag_pose_to_bevy(&tag_flash),
                &launcher_parts,
            );
            if !socketed_grenade {
                return None;
            }
            let missile_path = weap.missile_model.as_deref()?;
            let launcher_model = cache.model(vfs, launcher_path)?;
            let tag_prj = launcher_model.interpolate_tag_pose("tag_prj", 0, 0, 0.0)?;
            let grenade_parts = cache.static_parts(missile_path, None, ctx)?;
            let grenade_tf = if gpg40_scale_fixup {
                gpg40_socketed_grenade_transform(&tag_prj)
            } else {
                tag_pose_to_bevy(&tag_prj)
            };
            let grenade = spawn_attachment_node(
                commands,
                ctx,
                launcher,
                "WeaponModRifleGrenade",
                grenade_tf,
                &grenade_parts,
            );
            Some(grenade)
        }
        ThirdPersonMod::RifleScope => {
            let scope_path = weap.mod_models[2].as_deref()?;
            let tag_scope = gun_model.interpolate_tag_pose("tag_scope", 0, 0, 0.0)?;
            let scope_parts = cache.static_parts(scope_path, None, ctx)?;
            spawn_attachment_node(
                commands,
                ctx,
                holder,
                "WeaponModScope",
                tag_pose_to_bevy(&tag_scope),
                &scope_parts,
            );
            None
        }
        ThirdPersonMod::MgBipod { frame } => {
            let bipod_path = weap.mod_models[0].as_deref()?;
            let tag_bipod = gun_model.interpolate_tag_pose("tag_bipod", 0, 0, 0.0)?;
            let bipod_parts =
                cache.static_parts_frame_custom(bipod_path, frame, None, None, ctx)?;
            spawn_attachment_node(
                commands,
                ctx,
                holder,
                "WeaponModBipod",
                tag_pose_to_bevy(&tag_bipod),
                &bipod_parts,
            );
            None
        }
    }
}

/// Custom shader override (`modModels[slot]`) for `WP_MEDIC_SYRINGE` (`cg_weapons.c:1709-1720`,
/// `2085-2095`):
/// - `modModels[1]` during the `650 ms` (`SYRINGE_VISUAL_RECOVERY_TIME`) post-revive recovery
///   window,
/// - else `modModels[0]` when First Aid level 4 (`SK_MEDIC_FULL_REVIVE`) is unlocked.
#[must_use]
pub fn syringe_custom_shader<'a>(
    file: &'a WeaponFile,
    last_revive_ms: Option<i32>,
    now_ms: i32,
    skills: &[u8; 7],
    skill_table: Option<&SkillLevelTable>,
) -> Option<&'a str> {
    let recovering = last_revive_ms.is_some_and(|t| {
        let elapsed = now_ms.wrapping_sub(t);
        (0..SYRINGE_VISUAL_RECOVERY_TIME_MS).contains(&elapsed)
    });
    if recovering {
        file.mod_models[1].as_deref()
    } else if skill_available(skills, skill_table, SkillCategory::FirstAid as i32, 4) {
        file.mod_models[0].as_deref()
    } else {
        None
    }
}

/// Custom shader override (`modModels[0]`) for held `WP_AMMO` (`cg_weapons.c:1699-1705`)
/// when Signals level 1 (`SK_FIELDOPS_RESOURCES`) is unlocked.
#[must_use]
pub fn held_ammo_custom_shader<'a>(
    file: &'a WeaponFile,
    skills: &[u8; 7],
    skill_table: Option<&SkillLevelTable>,
) -> Option<&'a str> {
    if skill_available(skills, skill_table, SkillCategory::Signals as i32, 1) {
        file.mod_models[0].as_deref()
    } else {
        None
    }
}

/// Resolves the third-person custom shader override for a held weapon (`WP_AMMO` /
/// `WP_MEDIC_SYRINGE`, `cg_weapons.c:1698-1721`).
#[must_use]
pub(super) fn third_person_weapon_custom_shader<'a>(
    weapon: i32,
    file: &'a WeaponFile,
    last_revive_ms: Option<i32>,
    now_ms: i32,
    skills: &[u8; 7],
    skill_table: Option<&SkillLevelTable>,
) -> Option<&'a str> {
    if weapon == WeaponId::AmmoPack.as_i32() {
        held_ammo_custom_shader(file, skills, skill_table)
    } else if weapon == WeaponId::MedicSyringe.as_i32() {
        syringe_custom_shader(file, last_revive_ms, now_ms, skills, skill_table)
    } else {
        None
    }
}

/// Selects the team-specific `.skin` (`axis` for Axis, `allied` for Allies) with fallback to the
/// default `skin`.
#[must_use]
pub fn select_team_skin<'a>(
    team: i32,
    skin: Option<&'a str>,
    axis: Option<&'a str>,
    allied: Option<&'a str>,
) -> Option<&'a str> {
    match team {
        1 => axis.or(skin),
        2 => allied.or(skin),
        _ => skin,
    }
}

/// Team `.skin` of a held weapon (`weaponModel[W_TP_MODEL].skin[team]`, else the default).
#[must_use]
pub fn third_person_skin(team: i32, view: &etgold_models::WeaponViewModel) -> Option<&str> {
    select_team_skin(
        team,
        view.skin.as_deref(),
        view.axis_skin.as_deref(),
        view.allied_skin.as_deref(),
    )
}

/// Third-person sockets for `weapon`: `(tag_weapon, tag_weapon2)` usage (mortars ride on
/// `tag_weapon2`, akimbo pistols on both hands).
#[must_use]
pub(super) const fn held_weapon_sockets(weapon: i32) -> (bool, bool) {
    match weapon {
        34 | 43 | 51 | 52 => (false, true),
        35 | 36 | 45 | 46 => (true, true),
        _ => (true, false),
    }
}

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2484-2501`): third-person mortar flash offset
/// (`+1.0 forward, +8.5 left, +9.0 up` along `flash.axis`).
#[must_use]
fn third_person_flash_tag_pose(weapon: i32, tag: TagPose) -> TagPose {
    if matches!(
        WeaponId::from_i32(weapon),
        Some(WeaponId::Mortar | WeaponId::MortarSet | WeaponId::Mortar2 | WeaponId::Mortar2Set)
    ) {
        TagPose {
            origin: tag.origin
                + tag.axis.x_axis * 1.0
                + tag.axis.y_axis * 8.5
                + tag.axis.z_axis * 9.0,
            axis: tag.axis,
        }
    } else {
        tag
    }
}

/// Spawns a static model (and its `tag_flash` flash model, scaled by `flashScale`) under
/// `parent` with an optional `customShader` override (`WP_AMMO` / `WP_MEDIC_SYRINGE` upgrade and
/// recovery shaders); returns `(holder, (flash node, base tag pose))`. `anchor` is
/// `(entity number, left hand)`.
#[allow(clippy::too_many_arguments)]
fn spawn_weapon_model(
    commands: &mut Commands,
    cache: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parent: Entity,
    weapon: i32,
    model_path: &str,
    skin: Option<&str>,
    custom_shader: Option<&str>,
    flash_path: Option<&str>,
    flash_scale: f32,
    anchor: Option<(i32, bool)>,
) -> Option<(Entity, Option<(Entity, TagPose)>)> {
    let vfs = ctx.vfs?;
    let parts = cache.static_parts_frame_custom(model_path, 0, skin, custom_shader, ctx);
    // A held model that failed to load shows the "ERROR" marker (#27); one that loaded without
    // drawable surfaces still draws nothing.
    let missing = parts.is_none() && cache.model(vfs, model_path).is_none();
    if parts.is_none() && !missing {
        return None;
    }
    let holder = if !missing && let Some([(mesh, material)]) = parts.as_deref().map(Vec::as_slice) {
        spawn_single_attachment_mesh(
            commands,
            ctx,
            parent,
            "HeldWeapon",
            Transform::IDENTITY,
            mesh,
            material,
        )
    } else {
        let holder = commands
            .spawn((
                Name::new("HeldWeapon"),
                Transform::IDENTITY,
                Visibility::Inherited,
                ChildOf(parent),
            ))
            .id();
        if missing {
            let local = Transform::IDENTITY;
            spawn_missing_model_marker(commands, ctx, holder, local, SMALL_MARKER_WIDTH);
        }
        if let Some(parts) = &parts {
            spawn_attachment_meshes(commands, ctx, holder, parts);
        }
        holder
    };
    let model = cache.model(vfs, model_path);
    let tag = model
        .and_then(|m| m.interpolate_tag_pose("tag_flash", 0, 0, 0.0))
        .map(|t| third_person_flash_tag_pose(weapon, t));
    let flash = tag.map(|tag| {
        let flash_tf = tag_pose_to_bevy(&tag).with_scale(Vec3::splat(flash_scale));
        let flash_parts = flash_path.and_then(|p| cache.static_parts(p, None, ctx));
        let node = if let Some([(mesh, material)]) = flash_parts.as_deref().map(Vec::as_slice) {
            let entity = material
                .spawn_mesh(commands, mesh.clone(), flash_tf, holder)
                .insert((
                    Name::new("MuzzleFlash"),
                    Visibility::Hidden,
                    NotShadowCaster,
                ))
                .id();
            tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
            entity
        } else {
            let node = commands
                .spawn((
                    Name::new("MuzzleFlash"),
                    flash_tf,
                    Visibility::Hidden,
                    ChildOf(holder),
                ))
                .id();
            if let Some(parts) = &flash_parts {
                for (mesh, material) in parts.iter() {
                    let entity = material
                        .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, node)
                        .insert(NotShadowCaster)
                        .id();
                    tag_model_deform_entity(commands, entity, mesh, ctx.material_animations);
                }
            }
            node
        };
        if let Some((entity_num, left_hand)) = anchor {
            commands.entity(node).insert(MuzzleAnchor {
                entity_num,
                left_hand,
            });
        }
        (node, tag)
    });
    Some((holder, flash))
}

/// Asset resources for [`update_held_weapons_system`].
#[derive(bevy::ecs::system::SystemParam)]
pub struct HeldWeaponAssetParams<'w> {
    assets: Q3ModelAssetParams<'w>,
    material_cache: Option<ResMut<'w, ModelMaterialCache>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
}

impl HeldWeaponAssetParams<'_> {
    /// Model asset context over these resources and `vfs` (shared material templates).
    pub fn ctx<'a>(&'a mut self, vfs: &'a MapVfsResource) -> Q3ModelAssetCtx<'a> {
        self.assets
            .ctx(Some(vfs), self.material_cache.as_deref_mut())
    }
}

/// Reusable scratch collections for [`update_held_weapons_system`].
#[derive(Default)]
pub struct HeldWeaponScratch {
    shooters: HashSet<i32>,
    spatial_origins: HashMap<[u32; 3], i32>,
}

/// `PostUpdate`: (re)spawns the held third-person weapon on every character's `tag_weapon`
/// when `CharacterAnimState::weapon` changes, hides it per [`held_weapon_hidden`], and shows the
/// third-person flash model for [`MUZZLE_FLASH_TIME_MS`] after the entity fires.
#[allow(clippy::too_many_arguments)]
pub fn update_held_weapons_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    mut cache: ResMut<WeaponAssetCache>,
    mut asset_params: HeldWeaponAssetParams,
    mut rigs: Query<(
        Entity,
        &CharacterAnimState,
        &CharacterRig,
        Option<&InheritedVisibility>,
        Option<&mut HeldWeapon>,
    )>,
    mut nodes: Query<(&mut Transform, &mut Visibility)>,
    mut scratch: Local<HeldWeaponScratch>,
    mut anchors: Option<ResMut<MuzzleAnchors>>,
) {
    let Some(vfs) = vfs else {
        return;
    };
    let cg_muzzle_flash = cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
        .unwrap_or(1);
    let cg_muzzle_flash_old = cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_muzzleFlashOld"))
        .unwrap_or(0);
    let allow_3p_flash = should_draw_muzzle_flash(cg_muzzle_flash, false);
    cache.sync_vfs(&vfs.vfs);
    if let Some(session) = session.as_deref() {
        cache.sync_game_profile(session.cgame.game_profile());
    }
    let map_ptr = asset_params
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    cache.sync_gpu_state(
        map_ptr,
        u64::from(asset_params.assets.textures.epoch()),
        asset_params.assets.settings.preset,
    );
    if let Some(anchors) = anchors.as_deref_mut() {
        anchors.third_person_brass.clear();
    }
    if rigs.is_empty() {
        return;
    }
    let scratch = &mut *scratch;
    let active_frame = frame.as_deref().filter(|f| f.active);
    let use_recorded_shooters = active_frame.is_some()
        && anchors
            .as_deref()
            .is_some_and(|a| a.frame_shooters_recorded);
    let now_ms = if let Some(f) = active_frame {
        if !use_recorded_shooters {
            collect_frame_shooters_into(
                &f.output,
                &mut scratch.shooters,
                &mut scratch.spatial_origins,
            );
        }
        f.cg_time_ms
    } else {
        if !use_recorded_shooters {
            scratch.shooters.clear();
        }
        0
    };
    let any_shooters = if use_recorded_shooters {
        anchors
            .as_deref()
            .is_some_and(|a| !a.frame_shooters.is_empty())
    } else {
        !scratch.shooters.is_empty()
    };
    let viewed_client = session.as_deref().map(|s| {
        s.cgame
            .interpolator
            .snap()
            .map_or(s.cgame.state.local_client_num, |snap| {
                snap.player_state.client_num
            })
    });

    for (root, state, rig, inh_vis, held) in &mut rigs {
        let mut fresh = HeldWeapon {
            weapon: -1,
            ..HeldWeapon::default()
        };
        let is_new = held.is_none();
        let mut held = held;
        let held: &mut HeldWeapon = match held.as_deref_mut() {
            Some(h) => h,
            None => &mut fresh,
        };
        let rig_visible = inh_vis.is_none_or(|v| v.get());
        let effective_weapon = if state.vehicle_hide_weapon {
            0
        } else {
            state.weapon
        };
        let weapon_or_team_changed = held.weapon != effective_weapon || held.team != state.team;
        let dynamic_shader = weapon_has_dynamic_custom_shader(effective_weapon);

        // Fast path (#123): skip weapon-cache lookups, player skill queries, and holder respawns
        // whenever `!is_new` and `weapon` / `team` are unchanged (except `WP_AMMO` and
        // `WP_MEDIC_SYRINGE`, whose custom shader can change dynamically while held).
        if is_new || weapon_or_team_changed || (rig_visible && dynamic_shader) {
            let assets_opt =
                (effective_weapon > 0).then(|| cache.weapon(&vfs.vfs, effective_weapon));
            let want_shader = if dynamic_shader {
                assets_opt.as_deref().and_then(|assets| {
                    session.as_deref().and_then(|s| {
                        let gs = &s.cgame.state;
                        let skills = gs
                            .players
                            .get(&state.client_num)
                            .map_or([0; 7], |p| p.skill_levels);
                        let last_revive_ms = (viewed_client == Some(state.client_num))
                            .then_some(gs.last_revive_time_ms)
                            .flatten();
                        third_person_weapon_custom_shader(
                            effective_weapon,
                            &assets.file,
                            last_revive_ms,
                            now_ms,
                            &skills,
                            gs.skill_levels.as_ref(),
                        )
                    })
                })
            } else {
                None
            };
            if weapon_or_team_changed || held.custom_shader.as_deref() != want_shader {
                for entity in held.holders.drain(..) {
                    commands.entity(entity).try_despawn();
                }
                held.flashes.clear();
                held.rifle_bounds = None;
                held.flash_scale = None;
                held.socketed_grenades.clear();
                if weapon_or_team_changed {
                    held.fired_ms = None;
                }
                held.weapon = effective_weapon;
                held.team = state.team;
                held.custom_shader = want_shader.map(str::to_owned);
                held.akimbo = false;
                held.brass = None;
                held.last_hidden = None;
                held.last_grenade_on = None;
                held.last_flash_vis = None;
                if let Some(assets) = assets_opt.as_deref() {
                    let tp = &assets.file.third_person;
                    held.brass = EjectBrassFunc::parse(assets.file.eject_brass_func.as_deref())
                        .map(|func| ThirdPersonBrass {
                            func,
                            weapon: effective_weapon,
                            offset: tp
                                .eject_brass_offset
                                .map_or(glam::Vec3::ZERO, glam::Vec3::from),
                        });
                    let flash_path = weapon_draws_muzzle_flash_model(effective_weapon)
                        .then(|| tp.flash_model.clone())
                        .flatten();
                    // `CG_AddPlayerWeapon`: team gun skins of the (disguise-flipped) uniform team.
                    let skin = third_person_skin(state.team, tp).map(str::to_owned);
                    held.flash_scale = tp.flash_scale;
                    let flash_scale = crate::render::viewmodel::flash_scale_with_old(
                        tp.flash_scale,
                        cg_muzzle_flash_old,
                    );
                    let local_tf = third_person_weapon_local_transform(effective_weapon);
                    if let Some(model) = assets.third_person_model().map(str::to_owned) {
                        if let Some(mesh) = cache.model(&vfs.vfs, &model) {
                            held.rifle_bounds = cache.rifle_bounds(effective_weapon, &mesh);
                        }
                        // Construct `Q3ModelAssetCtx` lazily only when actually spawning/rebuilding
                        // a held weapon so steady gameplay frames never mut-deref 7 `Assets<*>` stores.
                        let mut ctx = asset_params.ctx(&vfs);
                        let (right, left) = held_weapon_sockets(effective_weapon);
                        held.akimbo = right && left;
                        let sockets = [
                            (right, rig.weapon_slot, false),
                            (left, rig.weapon_slot2, held.akimbo),
                        ];
                        for (_, slot, left_hand) in sockets.into_iter().filter(|(used, ..)| *used) {
                            if let Some((holder, flash)) = spawn_weapon_model(
                                &mut commands,
                                &mut cache,
                                &mut ctx,
                                slot,
                                effective_weapon,
                                &model,
                                skin.as_deref(),
                                want_shader,
                                flash_path.as_deref(),
                                flash_scale,
                                Some((state.client_num, left_hand)),
                            ) {
                                if local_tf != Transform::IDENTITY {
                                    commands.entity(holder).insert(local_tf);
                                }
                                if let Some(grenade) = spawn_third_person_weapon_mods(
                                    &mut commands,
                                    &mut cache,
                                    &mut ctx,
                                    &vfs.vfs,
                                    holder,
                                    &model,
                                    effective_weapon,
                                    &assets.file,
                                ) {
                                    held.socketed_grenades.push(grenade);
                                }
                                held.holders.push(holder);
                                held.flashes
                                    .extend(flash.map(|(f, tag)| (f, left_hand, tag)));
                            }
                        }
                    }
                }
            }
        }
        let fired = any_shooters
            && if use_recorded_shooters {
                anchors
                    .as_deref()
                    .is_some_and(|a| a.frame_shooters.contains(&state.client_num))
            } else {
                scratch.shooters.contains(&state.client_num)
            };
        if fired {
            held.fired_ms = Some(now_ms);
        }
        if let (Some(anchors), Some(brass)) = (anchors.as_deref_mut(), held.brass) {
            anchors.third_person_brass.insert(state.client_num, brass);
        }
        if !rig_visible && !is_new {
            continue;
        }
        // Akimbos flash only the firing hand: `EV_FIRE_WEAPONB` the left (`tag_weapon2`) gun.
        let fire_left = anchors
            .as_deref()
            .is_some_and(|a| a.akimbo_fire(state.client_num));
        let hidden = held_weapon_hidden(effective_weapon, state.e_flags)
            || post_throw_hidden(effective_weapon, held.fired_ms, now_ms);
        if held.last_hidden != Some(hidden) {
            let want = if hidden {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            };
            let mut all_ok = true;
            for &holder in &held.holders {
                if let Ok((_, mut vis)) = nodes.get_mut(holder) {
                    vis.set_if_neq(want);
                } else {
                    all_ok = false;
                }
            }
            if all_ok {
                held.last_hidden = Some(hidden);
            }
        }
        let grenade_on = !hidden && held.fired_ms.is_none();
        if !held.socketed_grenades.is_empty() && held.last_grenade_on != Some(grenade_on) {
            let want = if grenade_on {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            let mut all_ok = true;
            for &grenade in &held.socketed_grenades {
                if let Ok((_, mut vis)) = nodes.get_mut(grenade) {
                    vis.set_if_neq(want);
                } else {
                    all_ok = false;
                }
            }
            if all_ok {
                held.last_grenade_on = Some(grenade_on);
            }
        }
        let flash_on = allow_3p_flash
            && !hidden
            && weapon_draws_muzzle_flash_model(effective_weapon)
            && muzzle_flash_active(held.fired_ms, now_ms);
        let flash_vis = if !flash_on {
            FlashVisState::Off
        } else if held.akimbo {
            FlashVisState::OnHand(fire_left)
        } else {
            FlashVisState::OnAll
        };
        if !held.flashes.is_empty() && (flash_on || held.last_flash_vis != Some(flash_vis)) {
            let scale = crate::render::viewmodel::flash_scale_with_old(
                held.flash_scale,
                cg_muzzle_flash_old,
            );
            let mut all_ok = true;
            for &(flash, left_hand, base_tag) in &held.flashes {
                let this_hand = match flash_vis {
                    FlashVisState::Off => false,
                    FlashVisState::OnAll => true,
                    FlashVisState::OnHand(left) => left_hand == left,
                };
                if let Ok((mut tf, mut vis)) = nodes.get_mut(flash) {
                    if this_hand {
                        let roll = muzzle_flash_roll_deg(
                            now_ms,
                            state.client_num.wrapping_add(i32::from(left_hand)),
                        );
                        let rolled = base_tag.compose(&TagPose {
                            origin: glam::Vec3::ZERO,
                            axis: angles_to_axis(glam::Vec3::new(0.0, 0.0, roll)),
                        });
                        tf.set_if_neq(tag_pose_to_bevy(&rolled).with_scale(Vec3::splat(scale)));
                    }
                    vis.set_if_neq(if this_hand {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                } else {
                    all_ok = false;
                }
            }
            if all_ok {
                held.last_flash_vis = Some(flash_vis);
            }
        }
        if is_new {
            commands.entity(root).insert(fresh);
        }
    }
}

/// Run after skinning so we see this frame's socket. The holder is a separate child, so
/// adjusting it never feeds back into the cached pose, including on skipped skinning frames.
pub(crate) fn position_leaning_rifles_system(
    collision: Option<Res<MapCollision>>,
    rigs: Query<(Entity, &CharacterAnimState, &CharacterRig, &HeldWeapon), With<LiveEntity>>,
    mut transforms: Query<&mut Transform>,
) {
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    for (root, state, rig, held) in &rigs {
        let (Some(bounds), Some(&holder)) = (held.rifle_bounds, held.holders.first()) else {
            continue;
        };
        let mut local = Vec3::ZERO;
        if state.lean.abs() > 0.0
            && let Some(clip) = clip
            && let Ok([body, pivot, slot]) = transforms.get_many([root, rig.pivot, rig.weapon_slot])
        {
            let socket = body.mul_transform(*pivot).mul_transform(*slot);
            // Anchor at chest height on the player's centreline. The animated hand itself
            // may already be across the wall during a lean.
            let anchor = body.translation.with_y(socket.translation.y);
            let offset = bounds.clearance(clip, anchor, socket).offset;
            if socket.scale.abs().min_element() > 1e-4 {
                local = (socket.rotation.inverse() * offset) / socket.scale;
            }
        }
        if let Ok(mut transform) = transforms.get_mut(holder) {
            transform.set_if_neq(Transform::from_translation(local));
        }
    }
}
