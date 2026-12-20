//! Mounted guns: MG42 / AA gunners, tank-top MG nests (`CG_AttachBitsToTank`) and 3D muzzle flashes.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK};
use etgold_cgame::{EF_TAGCONNECT, InterpolatedEntity, angles_to_axis};
use etgold_models::TagPose;
use etgold_net::NATIVE_MAX_CLIENTS;

use super::assets::{LiveAssets, model_parts_q3};
use super::spawn::spawn_model_children;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::tags::{
    TagAttachCtx, is_client_tag_parent, lookup_entity_tag_pose, resolve_tag_attachment,
};
use super::{ET_AAGUN, ET_MG42_BARREL, ET_MOVER, ET_PLAYER, LiveEntity, LiveWorld, MAX_CLIENTS};
use crate::render::bsp_loader::PvsCluster;
use crate::render::et_to_bevy_pos;
use crate::render::models::tag_model_deform_entity;
use crate::render::models::{Q3ModelAssetCtx, tag_pose_to_bevy};
use crate::render::weapons::MuzzleAnchor;
use crate::render::weapons::entity_fired_this_frame;
use crate::render::weapons::{MountedGunAnchor, WeaponAssetCache};
use bevy::light::NotShadowCaster;
use etgold_cgame::CGameOutput;

/// Spawned `mg42nestbase` / `mg42nest` / gun model roots of one tank's mounted MG.
#[derive(Debug, Clone, Copy)]
pub(super) struct TankBitsNodes {
    pub(super) base: Entity,
    pub(super) upper: Entity,
    pub(super) gun: Entity,
    /// Mesh holders under `upper` / `gun`: the first-person hide toggles these, because
    /// `pvs_visibility_system` owns the roots' `Visibility` (they carry the tank's `PvsCluster`).
    top_meshes: [Entity; 2],
    browning: bool,
    /// Nest and gun hidden for the first-person gunner (the viewmodel replaces them).
    top_hidden: bool,
    /// Gunner recorded on the gun's [`MountedGunAnchor`].
    gunner: Option<i32>,
}

/// One mounted-gun `script_mover`'s tank-top MG nest this frame (`CG_Mover_PostProcess`).
#[derive(Debug, Clone, Copy)]
pub(super) struct TankBitsFrame {
    pub(super) mover: i32,
    tank: i32,
    pub(super) gunner: Option<i32>,
    browning: bool,
    poses: TankBitsPoses,
    /// Gun-model `tag_flash` (`mountedMG42Flash` relative to `mountedMG42`).
    pub(super) flash_tag: (glam::Vec3, glam::Mat3),
}

/// Stock 3D muzzle flash model for mounted MG42 / AA / tank MGs (`cgs.media.mg42muzzleflash`).
pub(super) const MG42_MUZZLE_FLASH_MODEL: &str = "models/weapons2/machinegun/mg42_flash.md3";

/// Tracked child node for a mounted gun's 3D `mg42muzzleflash` and [`MuzzleAnchor`] (#399).
#[derive(Debug, Clone, Copy)]
pub(super) struct MountedFlashState {
    pub(super) parent: Entity,
    pub(super) node: Entity,
    pub(super) anchor_entity: i32,
    pub(super) visible: bool,
    pub(super) local: Transform,
    pub(super) fired_ms: Option<i32>,
}

/// Placement, scale, and gunner/anchor ownership for a mounted 3D `mg42muzzleflash` (#399).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MountedFlashSpec {
    /// Server entity number written to [`MuzzleAnchor::entity_num`].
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
/// spectated gunner) is viewlocked onto the gun (#399).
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

/// Render origin of a stationary MG42 / AA gunner (`CG_Player`, `cg_players.c:2860-2894`): the
/// body is clamped `36` (`40` on the AA gun) units behind the gun they man along their view
/// `angles_deg`, keeping their height, so it stays glued behind the barrel between the server's
/// `clamp_playerbehindgun` updates. Other players (and tank gunners) keep `origin`.
#[must_use]
pub fn mounted_gunner_origin(
    entity_num: i32,
    e_flags: i32,
    origin: glam::Vec3,
    angles_deg: glam::Vec3,
    entities: &[InterpolatedEntity],
) -> glam::Vec3 {
    if e_flags & EF_MOUNTEDTANK != 0 || e_flags & (EF_MG42_ACTIVE | EF_AAGUN_ACTIVE) == 0 {
        return origin;
    }
    let Some(gun) = entities.iter().find(|g| {
        matches!(g.e_type, ET_MG42_BARREL | ET_AAGUN) && g.state.other_entity_num == entity_num
    }) else {
        return origin;
    };
    let back = if e_flags & EF_AAGUN_ACTIVE != 0 {
        -40.0
    } else {
        -36.0
    };
    let mut clamped = gun.origin + angles_to_axis(angles_deg).x_axis * back;
    clamped.z = origin.z;
    if clamped.is_finite() { clamped } else { origin }
}

/// `BG_AdjustAAGunMuzzleForBarrel` (`bg_misc.c:4189`) as a local Z-up offset (`+X` forward,
/// `+Y` left): the AA gun fires its four barrels in turn, and `modelindex2` has already advanced
/// past the barrel that just fired (`(modelindex2 + 3) % 4`).
#[must_use]
pub fn aa_gun_barrel_offset(barrel: i32) -> glam::Vec3 {
    match barrel.rem_euclid(4) {
        0 => glam::Vec3::new(64.0, -20.0, 40.0),
        1 => glam::Vec3::new(64.0, -20.0, 20.0),
        2 => glam::Vec3::new(64.0, 20.0, 40.0),
        _ => glam::Vec3::new(64.0, 20.0, 20.0),
    }
}

/// Resolves a mounted gun's `other_entity_num` to a player slot (`0..128`), ignoring
/// self-referential unmanned guns (`other_entity_num == entity_num`) and sentinels.
fn mounted_gunner_slot(entity_num: i32, other_entity_num: i32) -> Option<i32> {
    ((0..NATIVE_MAX_CLIENTS as i32).contains(&other_entity_num) && other_entity_num != entity_num)
        .then_some(other_entity_num)
}

/// Resolves whether a live entity carries a mounted 3D `mg42muzzleflash` + [`MuzzleAnchor`]
/// (`CG_AddPlayerWeapon`, `cg_weapons.c:1380-1460`, #399).
#[must_use]
pub fn mounted_flash_spec(
    entity_num: i32,
    e_type: i32,
    e_flags: i32,
    other_entity_num: i32,
    modelindex2: i32,
    ps_client_num: i32,
    third_person: bool,
) -> Option<MountedFlashSpec> {
    if e_type == ET_MG42_BARREL {
        let gunner = mounted_gunner_slot(entity_num, other_entity_num);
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
        let gunner = mounted_gunner_slot(entity_num, other_entity_num);
        let anchor_entity = gunner.unwrap_or(entity_num);
        return Some(MountedFlashSpec {
            anchor_entity,
            shooter_entity: anchor_entity,
            local_pos_et: aa_gun_barrel_offset((modelindex2 + 3).rem_euclid(4)),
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
            scale: MOUNTED_TANK_FLASH_SCALE_3P,
        });
    }
    None
}

/// Stock W:ET tank-top MG42 base (`cgs.media.hMountedMG42Base`), whose `"tag_mg42nest"` elevates
/// the gunner mount ~28 units above `tag_player`.
const MOUNTED_MG42_BASE_MODEL: &str = "models/mapobjects/tanks_sd/mg42nestbase.md3";
/// Stock W:ET tank-top MG42 nest (`cgs.media.hMountedMG42Nest`), whose `"tag_playerpo"` places
/// the gunner behind the tank gun (~3 units above `tag_mg42nest`).
const MOUNTED_MG42_NEST_MODEL: &str = "models/mapobjects/tanks_sd/mg42nest.md3";
/// Exact `"tag_mg42nest"` origin from ET:Legacy `G_PositionEntityOnTag` (`g_main.c:3974`), used
/// when `mg42nestbase.md3` is unavailable in the VFS.
pub(super) const MOUNTED_MG42_NEST_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(0.03125, -1.171875, 27.984375);
/// Exact `"tag_playerpo"` origin from ET:Legacy `G_PositionEntityOnTag` (`g_main.c:3976`), used
/// when `mg42nest.md3` is unavailable in the VFS.
pub(super) const MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(3.265625, -1.359375, 2.96875);

/// Stock W:ET tank-top MG42 gun (`cgs.media.hMountedMG42`), riding the nest's `"tag_mg42"`.
const MOUNTED_MG42_GUN_MODEL: &str = "models/mapobjects/tanks_sd/mg42.md3";
/// Stock W:ET tank-top Browning (`cgs.media.hMountedBrowning`, tanks spawned with `gun browning`).
const MOUNTED_BROWNING_GUN_MODEL: &str = "models/multiplayer/browning/thirdperson.md3";
/// `mg42nest.md3` `"tag_mg42"` origin, used when the model is unavailable in the VFS.
const MOUNTED_MG42_GUN_TAG_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(35.421_875, -3.1875, 21.656_25);
/// `tanks_sd/mg42.md3` `"tag_flash"` origin, used when the model is unavailable in the VFS.
pub(super) const MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(26.406_25, 0.0, 0.0);
/// `browning/thirdperson.md3` `"tag_flash"` origin, used when the model is unavailable.
const MOUNTED_BROWNING_FLASH_TAG_FALLBACK_ORIGIN: glam::Vec3 =
    glam::Vec3::new(38.421_875, -0.265_625, -2.515_625);
/// `CG_Scale(&flash, 0.85)`: third-person tank MG muzzle flash scale (`cg_weapons.c:1398`).
const MOUNTED_TANK_FLASH_SCALE_3P: f32 = 0.85;

/// Model-space tags chaining a tank's mounted MG nest (`CG_AttachBitsToTank`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankBitsTags {
    /// `mg42nestbase.md3` `"tag_mg42nest"`.
    pub nest: (glam::Vec3, glam::Mat3),
    /// `mg42nest.md3` `"tag_mg42"`.
    pub gun: (glam::Vec3, glam::Mat3),
    /// `mg42nest.md3` `"tag_playerpo"`.
    pub player: (glam::Vec3, glam::Mat3),
    /// Gun model `"tag_flash"`.
    pub flash: (glam::Vec3, glam::Mat3),
}

impl TankBitsTags {
    /// Stock W:ET tag values (no VFS access).
    #[must_use]
    pub const fn fallback(browning: bool) -> Self {
        Self {
            nest: (MOUNTED_MG42_NEST_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            gun: (MOUNTED_MG42_GUN_TAG_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            player: (MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN, glam::Mat3::IDENTITY),
            flash: (
                if browning {
                    MOUNTED_BROWNING_FLASH_TAG_FALLBACK_ORIGIN
                } else {
                    MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN
                },
                glam::Mat3::IDENTITY,
            ),
        }
    }

    /// Loads the nest / gun tags from the VFS (cached per `browning` in [`LiveAssets`] until map
    /// or VFS change), keeping [`Self::fallback`] for missing ones (#123).
    fn load(vfs: Option<&etgold_vfs::Vfs>, assets: &mut LiveAssets, browning: bool) -> Self {
        let Some(vfs) = vfs else {
            return Self::fallback(browning);
        };
        let slot = usize::from(browning);
        if let Some(cached) = assets.tank_bits_tags[slot] {
            return cached;
        }
        let mut tags = Self::fallback(browning);
        let frame = (0, 0, 0.0);
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_BASE_MODEL, frame, "tag_mg42nest") {
            tags.nest = t;
        }
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_NEST_MODEL, frame, "tag_mg42") {
            tags.gun = t;
        }
        if let Some(t) = assets.tag_pose(vfs, MOUNTED_MG42_NEST_MODEL, frame, "tag_playerpo") {
            tags.player = t;
        }
        if let Some(t) = assets.tag_pose(vfs, mounted_tank_gun_model(browning), frame, "tag_flash")
        {
            tags.flash = t;
        }
        assets.tank_bits_tags[slot] = Some(tags);
        tags
    }
}

/// Third-person tank-top gun model (`hMountedBrowning` / `hMountedMG42`).
#[must_use]
pub const fn mounted_tank_gun_model(browning: bool) -> &'static str {
    if browning {
        MOUNTED_BROWNING_GUN_MODEL
    } else {
        MOUNTED_MG42_GUN_MODEL
    }
}

/// World-space (ET Z-up) poses of a tank's mounted MG nest (`tank->mountedMG42*`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankBitsPoses {
    /// `mountedMG42Base` (`mg42nestbase.md3` on the tank's `tag_player`).
    pub base: (glam::Vec3, glam::Mat3),
    /// `mountedMG42Nest` (`mg42nest.md3`, yawed toward the gunner's aim).
    pub upper: (glam::Vec3, glam::Mat3),
    /// `mountedMG42` (the gun, pitched with the gunner's aim).
    pub gun: (glam::Vec3, glam::Mat3),
    /// `mountedMG42Player.origin`: where the gunner stands.
    pub player: glam::Vec3,
    /// `mountedMG42Flash`: the gun's `tag_flash`.
    pub flash: (glam::Vec3, glam::Mat3),
}

/// `CG_AttachBitsToTank` (`cg_ents.c:3288-3400`): chains the tank's `tag_player` ->
/// `mg42nestbase.md3` (`tag_mg42nest`) -> `mg42nest.md3` rotated by the gunner's yaw relative to
/// the tank (`tag_mg42` / `tag_playerpo`) -> the gun pitched by the gunner's pitch (`tag_flash`).
/// Unmanned nests (`manned = false`) face the tank's forward with a level gun.
#[must_use]
pub fn tank_bits_poses(
    tank_pose: (glam::Vec3, glam::Vec3),
    tag_player: (glam::Vec3, glam::Mat3),
    player_angles: glam::Vec3,
    manned: bool,
    tags: &TankBitsTags,
) -> TankBitsPoses {
    let player_angles = if manned {
        player_angles
    } else {
        glam::Vec3::ZERO
    };
    let tank_axis = angles_to_axis(tank_pose.1);
    // 1. `CG_PositionEntityOnTag(mg42base, &ent, tagName, 0, NULL)`
    let base = (
        tank_pose.0 + tank_axis * tag_player.0,
        tank_axis * tag_player.1,
    );
    // 2. `CG_PositionRotatedEntityOnTag(mg42upper, mg42base, "tag_mg42nest")`: player angles
    // with no pitch, made relative to the tank when someone mans it.
    let mut upper_angles = glam::Vec3::new(0.0, player_angles.y, player_angles.z);
    if manned {
        upper_angles.y -= tank_pose.1.y;
        upper_angles.x -= tank_pose.1.x;
    }
    let upper = (
        base.0 + base.1 * tags.nest.0,
        base.1 * tags.nest.1 * angles_to_axis(upper_angles),
    );
    // 3. `CG_PositionRotatedEntityOnTag(mg42gun, mg42upper, "tag_mg42")`: pitch only.
    let gun = (
        upper.0 + upper.1 * tags.gun.0,
        upper.1 * tags.gun.1 * angles_to_axis(glam::Vec3::new(player_angles.x, 0.0, 0.0)),
    );
    // 4. `CG_PositionEntityOnTag(player, mg42upper, "tag_playerpo", 0, NULL)`
    let player = upper.0 + upper.1 * tags.player.0;
    // 5. `CG_PositionEntityOnTag(flash, mg42gun, "tag_flash", 0, NULL)`
    let flash = (gun.0 + gun.1 * tags.flash.0, gun.1 * tags.flash.1);
    TankBitsPoses {
        base,
        upper,
        gun,
        player,
        flash,
    }
}

/// Evaluates `tank->mountedMG42Player.origin` (`CG_AttachBitsToTank`, `cg_ents.c:3341-3386`)
/// so mounted gunners sit in the cupola ~31 units above `tag_player` instead of inside the hull.
pub(super) fn mounted_tank_player_origin(
    vfs: Option<&etgold_vfs::Vfs>,
    assets: &mut LiveAssets,
    tank_pose: (glam::Vec3, glam::Vec3),
    tag_player: (glam::Vec3, glam::Mat3),
    player_angles: glam::Vec3,
) -> glam::Vec3 {
    // The player tag lives on the nest, so the gun model (and its `tag_flash`) is irrelevant.
    let tags = TankBitsTags::load(vfs, assets, false);
    tank_bits_poses(tank_pose, tag_player, player_angles, true, &tags).player
}

/// World-space `mountedMG42Player` origin of a mounted tank gunner (`EF_MOUNTEDTANK`) from their
/// `CS_TAGCONNECTS` parent tank (or an `EF_TAGCONNECT` turret/shell child carrying `tag_player`),
/// matching ET:Legacy `CG_AttachBitsToTank` / `CG_CalcViewValues`.
pub(super) fn resolve_mounted_tank_tag_origin(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    client_num: i32,
    player_angles: glam::Vec3,
) -> Option<glam::Vec3> {
    let cg_state = &ctx.session.cgame.state;
    let parent = cg_state.tag_parents.get(&client_num).copied()?;
    if is_client_tag_parent(ctx, parent) || parent == client_num {
        return None;
    }
    let tag_name = cg_state
        .tag_names
        .get(&client_num)
        .map(String::as_str)
        .filter(|n| !n.is_empty())?;
    let (anchor, tag_pose) = tank_tag_anchor(ctx, assets, out, parent, tag_name, client_num)?;
    Some(mounted_tank_player_origin(
        ctx.vfs,
        assets,
        anchor,
        tag_pose,
        player_angles,
    ))
}

/// Render pose of `tank` and its `tag_name` (model space), falling back to an `EF_TAGCONNECT`
/// child of `tank` carrying the tag (a turret/shell over a clip-only `script_mover`). `exclude`
/// is skipped while searching children (the gunner riding the tag).
fn tank_tag_anchor(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    tank: i32,
    tag_name: &str,
    exclude: i32,
) -> Option<((glam::Vec3, glam::Vec3), (glam::Vec3, glam::Mat3))> {
    let cg_state = &ctx.session.cgame.state;
    let mut anchor = resolve_tag_attachment(ctx, assets, out, tank, 0)?;
    let mut tag = lookup_entity_tag_pose(ctx, assets, tank, tag_name);
    if tag.is_none() {
        let mut children = [0i32; 16];
        let mut count = 0usize;
        for (&child_num, &parent_num) in &cg_state.tag_parents {
            if parent_num != tank || child_num == exclude || child_num == tank {
                continue;
            }
            if let Some(idx) = ctx.interp_index.get(child_num)
                && ctx.interp[idx].e_flags & EF_TAGCONNECT != 0
                && count < children.len()
            {
                children[count] = child_num;
                count += 1;
            }
        }
        children[..count].sort_unstable();
        for &child_num in &children[..count] {
            if let Some(child_tag) = lookup_entity_tag_pose(ctx, assets, child_num, tag_name)
                && let Some(child_pose) = resolve_tag_attachment(ctx, assets, out, child_num, 1)
            {
                anchor = child_pose;
                tag = Some(child_tag);
                break;
            }
        }
    }
    Some((anchor, tag?))
}

/// `CG_Mover_PostProcess` (`cg_ents.c:2026-2104`): resolves the tank-top MG nest of every
/// mounted-gun `script_mover` (`density & 4`) on its `effect3Time` tank, aimed by the gunner
/// riding that tank (the predicted local view for the local gunner).
pub(super) fn collect_tank_bits(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    local: (i32, i32, glam::Vec3),
    frames: &mut Vec<TankBitsFrame>,
) {
    frames.clear();
    let (local_client, local_e_flags, local_angles) = local;
    let tag_parents = &ctx.session.cgame.state.tag_parents;
    let max_clients = ctx.session.cgame.events.profile().max_clients() as i32;
    for mover in ctx.interp {
        if mover.e_type != ET_MOVER || mover.state.density & 4 == 0 {
            continue;
        }
        let tank = mover.state.effect3_time;
        // `tank->currentState.number == 0`: the tank was not received yet.
        if tank <= 0 || !ctx.syncs.contains_key(&tank) {
            continue;
        }
        let gunner = if local_e_flags & EF_MOUNTEDTANK != 0
            && tag_parents.get(&local_client).copied() == Some(tank)
        {
            Some((local_client, local_angles))
        } else {
            tag_parents
                .iter()
                .filter(|&(&child_num, &parent_num)| {
                    parent_num == tank && child_num != local_client
                })
                .filter_map(|(&child_num, _)| {
                    ctx.interp_index.get(child_num).map(|i| &ctx.interp[i])
                })
                .filter(|p| {
                    ((0..max_clients.max(MAX_CLIENTS)).contains(&p.number)
                        || ((0..NATIVE_MAX_CLIENTS as i32).contains(&p.number)
                            && p.e_type == ET_PLAYER))
                        && p.e_flags & EF_MOUNTEDTANK != 0
                })
                .min_by_key(|p| p.number)
                .map(|p| (p.number, p.angles))
        };
        let exclude = gunner.map_or(-1, |(n, _)| n);
        let Some((tank_pose, tag_player)) =
            tank_tag_anchor(ctx, assets, out, tank, "tag_player", exclude)
        else {
            continue;
        };
        let browning = mover.state.density & 8 != 0;
        let tags = TankBitsTags::load(ctx.vfs, assets, browning);
        let angles = gunner.map_or(glam::Vec3::ZERO, |(_, a)| a);
        let poses = tank_bits_poses(tank_pose, tag_player, angles, gunner.is_some(), &tags);
        if !(poses.base.0.is_finite() && poses.gun.0.is_finite() && poses.flash.0.is_finite()) {
            continue;
        }
        frames.push(TankBitsFrame {
            mover: mover.number,
            tank,
            gunner: gunner.map(|(n, _)| n),
            browning,
            poses,
            flash_tag: tags.flash,
        });
    }
}

/// Spawns, moves, and despawns the tank-top MG nest models resolved this frame
/// (`CG_Mover_PostProcess`): the base always, the nest and gun unless the viewed client mans them
/// in first person (the mounted MG viewmodel replaces them).
pub(super) fn sync_tank_bits(
    commands: &mut Commands,
    world: &mut LiveWorld,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    frames: &[TankBitsFrame],
    (view_client, third_person): (i32, bool),
) {
    let pose_transform = |pose: (glam::Vec3, glam::Mat3)| {
        tag_pose_to_bevy(&TagPose {
            origin: pose.0,
            axis: pose.1,
        })
    };
    for bits in frames {
        let tank_pvs = world
            .spawned
            .get(&bits.tank)
            .and_then(|(e, _)| transforms.get(*e).ok())
            .map(|(_, pvs)| pvs.clone())
            .unwrap_or_else(|| PvsCluster::from_clusters(Vec::new()));
        let top_hidden = bits.gunner == Some(view_client) && !third_person;
        let poses = [bits.poses.base, bits.poses.upper, bits.poses.gun];
        let existing = world
            .tank_bits
            .get(&bits.mover)
            .copied()
            .filter(|n| n.browning == bits.browning);
        let mut nodes = if let Some(nodes) = existing {
            for (node, pose) in [nodes.base, nodes.upper, nodes.gun].into_iter().zip(poses) {
                if let Ok((mut t, mut pvs)) = transforms.get_mut(node) {
                    t.set_if_neq(pose_transform(pose));
                    pvs.set_if_neq(tank_pvs.clone());
                }
            }
            nodes
        } else {
            if let Some(old) = world.tank_bits.remove(&bits.mover) {
                for node in [old.base, old.upper, old.gun] {
                    commands.entity(node).try_despawn();
                }
            }
            let models = [
                MOUNTED_MG42_BASE_MODEL,
                MOUNTED_MG42_NEST_MODEL,
                mounted_tank_gun_model(bits.browning),
            ];
            let mut spawned = [Entity::PLACEHOLDER; 3];
            let mut top_meshes = [Entity::PLACEHOLDER; 2];
            for (i, (path, pose)) in models.into_iter().zip(poses).enumerate() {
                let root = commands
                    .spawn((
                        Name::new(format!("TankMountedMg_{}_{i}", bits.mover)),
                        LiveEntity {
                            entity_num: bits.mover,
                        },
                        pose_transform(pose),
                        Visibility::Inherited,
                        tank_pvs.clone(),
                        crate::render::multiview::dynamic_scene_layers(),
                    ))
                    .id();
                // The nest and gun meshes hang off a holder whose `Visibility` the first-person
                // hide owns.
                let holder = if i == 0 {
                    root
                } else {
                    let holder = commands
                        .spawn((Transform::IDENTITY, Visibility::Inherited, ChildOf(root)))
                        .id();
                    top_meshes[i - 1] = holder;
                    holder
                };
                let parts = model_parts_q3(&mut world.assets, weapons, ctx, path, None, None);
                spawn_model_children(
                    commands,
                    holder,
                    ctx,
                    &parts,
                    Transform::IDENTITY,
                    Vec3::ONE,
                    true,
                );
                spawned[i] = root;
            }
            TankBitsNodes {
                base: spawned[0],
                upper: spawned[1],
                gun: spawned[2],
                top_meshes,
                browning: bits.browning,
                top_hidden: false,
                gunner: None,
            }
        };
        if nodes.top_hidden != top_hidden {
            nodes.top_hidden = top_hidden;
            let vis = if top_hidden {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            };
            for holder in nodes.top_meshes {
                commands.entity(holder).insert(vis);
            }
        }
        if nodes.gunner != bits.gunner {
            nodes.gunner = bits.gunner;
            match bits.gunner {
                Some(gunner) => {
                    commands
                        .entity(nodes.gun)
                        .insert(MountedGunAnchor { gunner });
                }
                None => {
                    commands.entity(nodes.gun).remove::<MountedGunAnchor>();
                }
            }
        }
        world.tank_bits.insert(bits.mover, nodes);
    }
    world.tank_bits.retain(|mover, nodes| {
        let keep = frames.iter().any(|b| b.mover == *mover);
        if !keep {
            for node in [nodes.base, nodes.upper, nodes.gun] {
                commands.entity(node).try_despawn();
            }
        }
        keep
    });
}

/// #399: keeps the `mg42muzzleflash` and [`MuzzleAnchor`] of `ET_MG42_BARREL`, `ET_AAGUN`, and
/// third-person `EF_MOUNTEDTANK` gunners (`e_flags`), so 3D flashes and muzzle anchors work even
/// though handheld weapons are hidden while mounted.
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_mounted_flash(
    commands: &mut Commands,
    world: &mut LiveWorld,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    output: &CGameOutput,
    tank_bits: &[TankBitsFrame],
    view: &FrameView<'_>,
    e: &SyncedEntity<'_>,
    e_flags: i32,
) {
    let spec = mounted_flash_spec(
        e.num,
        e.e_type,
        e_flags,
        e.state.map_or(-1, |s| s.other_entity_num),
        e.state.map_or(0, |s| s.modelindex2),
        view.ps.client_num,
        view.third_person,
    );
    // Third-person tank gunners flash at the tank-top gun's `tag_flash` (`mountedMG42Flash`);
    // without a resolved nest, fall back to the gunner's facing.
    let mount = spec.and_then(|spec| {
        let tank_gun = (e.e_type == ET_PLAYER && e_flags & EF_MOUNTEDTANK != 0)
            .then(|| tank_bits.iter().find(|b| b.gunner == Some(e.num)))
            .flatten()
            .and_then(|b| world.tank_bits.get(&b.mover).map(|n| (n.gun, b.flash_tag)));
        if let Some((gun, flash_tag)) = tank_gun {
            let local = tag_pose_to_bevy(&TagPose {
                origin: flash_tag.0,
                axis: flash_tag.1,
            })
            .with_scale(Vec3::splat(spec.scale));
            return Some((spec, gun, local));
        }
        let &(parent, _) = world.spawned.get(&e.num)?;
        let local = if e.e_type == ET_PLAYER {
            // Character roots carry no rotation: orient the offset by the gunner's aim.
            let axis = angles_to_axis(e.angles_deg);
            tag_pose_to_bevy(&TagPose {
                origin: axis * spec.local_pos_et,
                axis,
            })
        } else {
            Transform::from_translation(et_to_bevy_pos(spec.local_pos_et))
        }
        .with_scale(Vec3::splat(spec.scale));
        Some((spec, parent, local))
    });
    let Some((spec, parent, local)) = mount else {
        if let Some(old) = world.mounted_flashes.remove(&e.num) {
            commands.entity(old.node).try_despawn();
        }
        return;
    };
    let now = view.cg_time_ms;
    let fired_now = entity_fired_this_frame(output, spec.shooter_entity)
        || entity_fired_this_frame(output, e.num);
    let is_self_first_person = !view.third_person && spec.shooter_entity == view.ps.client_num;
    let allow_flash =
        crate::vfx::particles::should_draw_muzzle_flash(view.muzzle_flash, is_self_first_person);
    let anchor = MuzzleAnchor {
        entity_num: spec.anchor_entity,
        left_hand: false,
    };
    let rolled_local = |base: Transform| {
        let roll = crate::render::weapons::muzzle_flash_roll_deg(now, e.num);
        Transform {
            translation: base.translation,
            rotation: base.rotation * Quat::from_rotation_x(roll.to_radians()),
            scale: base.scale,
        }
    };
    if let Some(entry) = world
        .mounted_flashes
        .get_mut(&e.num)
        .filter(|f| f.parent == parent)
    {
        if fired_now {
            entry.fired_ms = Some(now);
        }
        let want_vis =
            allow_flash && crate::render::weapons::muzzle_flash_active(entry.fired_ms, now);
        if entry.visible != want_vis {
            entry.visible = want_vis;
            commands.entity(entry.node).insert(if want_vis {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
        if entry.anchor_entity != spec.anchor_entity {
            entry.anchor_entity = spec.anchor_entity;
            commands.entity(entry.node).insert(anchor);
        }
        let next_local = if want_vis { rolled_local(local) } else { local };
        if entry.local != next_local {
            entry.local = next_local;
            commands.entity(entry.node).insert(next_local);
        }
        return;
    }
    if let Some(old) = world.mounted_flashes.remove(&e.num) {
        commands.entity(old.node).try_despawn();
    }
    let show_now = allow_flash && fired_now;
    let spawn_local = if show_now { rolled_local(local) } else { local };
    let visibility = if show_now {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    };
    let node = commands
        .spawn((
            Name::new("MountedMuzzleFlash"),
            spawn_local,
            visibility,
            anchor,
            ChildOf(parent),
        ))
        .id();
    if let Some(parts) = weapons.static_parts(MG42_MUZZLE_FLASH_MODEL, None, ctx) {
        for (mesh, material) in parts.iter() {
            let child = material
                .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, node)
                .insert(NotShadowCaster)
                .id();
            tag_model_deform_entity(commands, child, mesh, ctx.material_animations);
        }
    }
    world.mounted_flashes.insert(
        e.num,
        MountedFlashState {
            parent,
            node,
            anchor_entity: spec.anchor_entity,
            visible: show_now,
            local: spawn_local,
            fired_ms: fired_now.then_some(now),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::ClientGameSession;
    use etgold_cgame::CGameRenderEvent;
    use etgold_models::{TAG_MAGIC_WET, TAG_VERSION};
    use etgold_net::EntityState;

    #[test]
    fn native_gunners_in_slots_64_to_127_resolve_mounted_flashes_and_tank_bits() {
        let mg_1p =
            mounted_flash_spec(180, ET_MG42_BARREL, 0, 75, 0, 75, false).expect("1P Native MG42");
        assert_eq!((mg_1p.anchor_entity, mg_1p.shooter_entity), (75, 75));
        assert!((mg_1p.scale - 0.45).abs() < 1e-4);

        let aa_3p = mounted_flash_spec(190, ET_AAGUN, 0, 127, 1, 2, false).expect("3P Native AA");
        assert_eq!((aa_3p.anchor_entity, aa_3p.shooter_entity), (127, 127));

        let unmanned = mounted_flash_spec(80, ET_MG42_BARREL, 0, 80, 0, 2, false)
            .expect("self-referenced unmanned MG42");
        assert_eq!(unmanned.anchor_entity, 80);

        let tank_ent = InterpolatedEntity {
            number: 200,
            e_type: ET_MOVER,
            e_flags: 0,
            origin: glam::Vec3::new(100.0, 0.0, 0.0),
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number: 200,
                e_type: ET_MOVER,
                ..EntityState::default()
            },
        };
        let mover_ent = InterpolatedEntity {
            number: 201,
            e_type: ET_MOVER,
            e_flags: 0,
            origin: glam::Vec3::ZERO,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number: 201,
                e_type: ET_MOVER,
                density: 4,
                effect3_time: 200,
                ..EntityState::default()
            },
        };
        let gunner_ent = InterpolatedEntity {
            number: 75,
            e_type: ET_PLAYER,
            e_flags: EF_MOUNTEDTANK,
            origin: glam::Vec3::new(100.0, 0.0, 64.0),
            angles: glam::Vec3::new(0.0, 90.0, 0.0),
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 75,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number: 75,
                e_type: ET_PLAYER,
                e_flags: EF_MOUNTEDTANK,
                ..EntityState::default()
            },
        };
        let root = std::env::temp_dir().join(format!("etgold_mnt_tag_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tag_rel = "models/mapobjects/tanks_sd/test_native_tank.tag";
        let tag_full = root.join("etmain").join(tag_rel);
        std::fs::create_dir_all(tag_full.parent().expect("parent")).expect("mkdir");
        let mut tag_bytes = Vec::new();
        tag_bytes.extend_from_slice(TAG_MAGIC_WET);
        tag_bytes.extend_from_slice(&TAG_VERSION.to_le_bytes());
        tag_bytes.extend_from_slice(&1_i32.to_le_bytes());
        tag_bytes.extend_from_slice(&(16_i32 + 112_i32).to_le_bytes());
        let mut tag_name = [0_u8; 64];
        tag_name[..10].copy_from_slice(b"tag_player");
        tag_bytes.extend_from_slice(&tag_name);
        for v in [0.0_f32, 0.0, 64.0] {
            tag_bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1.0_f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            tag_bytes.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&tag_full, &tag_bytes).expect("write .tag");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
            .expect("mount temp VFS");

        let render = vec![CGameRenderEvent::EntitySync {
            entity_num: 200,
            origin: glam::Vec3::new(100.0, 0.0, 0.0),
            angles_deg: glam::Vec3::ZERO,
            inline_model: None,
            model_path: Some(tag_rel.into()),
            weapon: None,
            e_type: ET_MOVER,
        }];
        let entities = vec![tank_ent, mover_ent, gunner_ent];
        let mut session = ClientGameSession::default();
        session.cgame.state.tag_parents.insert(75, 200);
        let interp_index: super::super::EntityIndexMap = entities
            .iter()
            .enumerate()
            .map(|(i, e)| (e.number, i))
            .collect();
        let syncs: super::super::EntityIndexMap = [(200, 0)].into_iter().collect();
        let ctx = TagAttachCtx {
            render: &render,
            session: &session,
            interp: &entities,
            interp_index: &interp_index,
            syncs: &syncs,
            vfs: Some(&vfs),
            frames: &HashMap::new(),
        };
        let mut assets = LiveAssets::default();
        let mut out = HashMap::new();
        let mut frames = Vec::new();
        collect_tank_bits(
            &ctx,
            &mut assets,
            &mut out,
            (2, 0, glam::Vec3::ZERO),
            &mut frames,
        );
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].gunner, Some(75));
        assert!(assets.tank_bits_tags[0].is_some());
        assert!(assets.tank_bits_tags[1].is_none());

        // Cached entries serve repeated lookups without re-querying, and clear on map change.
        let cached_mg42 = TankBitsTags::load(Some(&vfs), &mut assets, false);
        assert_eq!(Some(cached_mg42), assets.tank_bits_tags[0]);
        let cached_browning = TankBitsTags::load(Some(&vfs), &mut assets, true);
        assert_eq!(Some(cached_browning), assets.tank_bits_tags[1]);
        assert_ne!(cached_mg42.flash, cached_browning.flash);
        assets.map_id = 1;
        assets.sync_map(None);
        assert_eq!(assets.tank_bits_tags, [None, None]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
