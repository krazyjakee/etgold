//! `CS_TAGCONNECTS` parent-tag attachment resolution (`CG_AddEntityToTag`) and mounted-tank
//! cupola positioning (`CG_AttachBitsToTank`).

use std::collections::HashMap;

use etgold_cgame::entity_const::{
    EF_TAGCONNECT, ET_ALARMBOX, ET_CONSTRUCTIBLE_MARKER, ET_EXPLOSIVE, ET_MOVER, ET_PLAYER,
    SOLID_BMODEL,
};
use etgold_cgame::objectives::MAX_CLIENTS;
use etgold_cgame::{CGameRenderEvent, InterpolatedEntity, angles_to_axis, attach_to_tag};
use etgold_net::EntityState;

use super::classify::{is_renderable_model_path, is_tag_file_path};
use super::spawn::LiveAssets;
use crate::bridge::ClientGameSession;

/// Inputs of [`resolve_tag_attachment`].
pub(super) struct TagAttachCtx<'a> {
    pub(super) render: &'a [CGameRenderEvent],
    pub(super) session: &'a ClientGameSession,
    pub(super) interp: &'a [InterpolatedEntity],
    pub(super) interp_index: &'a HashMap<i32, usize>,
    pub(super) syncs: &'a HashMap<i32, usize>,
    pub(super) vfs: Option<&'a etgold_vfs::Vfs>,
    /// `(old_frame, frame, backlerp)` animated parents were last drawn with.
    pub(super) frames: &'a HashMap<i32, (i32, i32, f32)>,
}

/// Deepest `CS_TAGCONNECTS` chain followed (cycles and runaway chains render nothing).
const MAX_TAG_DEPTH: usize = 8;

/// Renderable model or `.tag` path for a `CS_MODELS` index (for `CS_TAGCONNECTS` tag lookup).
fn cs_tag_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p) || is_tag_file_path(p))
}

/// Candidate tag-bearing model/tag paths on `entity` (preferring `modelindex2` even when
/// `density & 2 != 0` hides `modelindex2` visually on an `ET_MOVER`, then `model_path`, then
/// `modelindex`).
fn entity_tag_model_paths<'a>(
    session: &'a ClientGameSession,
    state: Option<&EntityState>,
    model_path: Option<&'a str>,
) -> [Option<&'a str>; 3] {
    let m2 = state
        .filter(|s| {
            s.solid == SOLID_BMODEL
                || matches!(
                    s.e_type,
                    ET_MOVER | ET_EXPLOSIVE | ET_ALARMBOX | ET_CONSTRUCTIBLE_MARKER
                )
        })
        .and_then(|s| cs_tag_model_ref(session, s.modelindex2));
    let mp = model_path.filter(|p| is_renderable_model_path(p) || is_tag_file_path(p));
    let m1 = state.and_then(|s| cs_tag_model_ref(session, s.modelindex));
    [m2, mp, m1]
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

/// Evaluates `tank->mountedMG42Player.origin` (`CG_AttachBitsToTank`, `cg_ents.c:3341-3386`):
/// chains `tank`'s `tag_player` -> `mg42nestbase.md3` (`tag_mg42nest`) -> rotated `mg42nest.md3`
/// (`tag_playerpo`) so mounted gunners sit in the cupola ~31 units above `tag_player` instead of
/// inside the tank hull.
pub(super) fn mounted_tank_player_origin(
    vfs: Option<&etgold_vfs::Vfs>,
    assets: &mut LiveAssets,
    tank_pose: (glam::Vec3, glam::Vec3),
    tag_player: (glam::Vec3, glam::Mat3),
    player_angles: glam::Vec3,
) -> glam::Vec3 {
    let tank_axis = angles_to_axis(tank_pose.1);
    // 1. `CG_PositionEntityOnTag(mg42base, &ent, tagName, 0, NULL)`
    let base_origin = tank_pose.0 + tank_axis * tag_player.0;
    let base_axis = tank_axis * tag_player.1;

    // 2. `CG_PositionRotatedEntityOnTag(mg42upper, mg42base, "tag_mg42nest")`
    let (nest_origin, nest_axis) = vfs
        .and_then(|vfs| assets.tag_pose(vfs, MOUNTED_MG42_BASE_MODEL, (0, 0, 0.0), "tag_mg42nest"))
        .unwrap_or((MOUNTED_MG42_NEST_FALLBACK_ORIGIN, glam::Mat3::IDENTITY));
    let upper_angles = glam::Vec3::new(-tank_pose.1.x, player_angles.y - tank_pose.1.y, 0.0);
    let upper_origin = base_origin + base_axis * nest_origin;
    let upper_axis = base_axis * nest_axis * angles_to_axis(upper_angles);

    // 3. `CG_PositionEntityOnTag(player, mg42upper, "tag_playerpo", 0, NULL)`
    let (playerpo_origin, _) = vfs
        .and_then(|vfs| assets.tag_pose(vfs, MOUNTED_MG42_NEST_MODEL, (0, 0, 0.0), "tag_playerpo"))
        .unwrap_or((MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN, glam::Mat3::IDENTITY));
    upper_origin + upper_axis * playerpo_origin
}

/// Evaluates `tag_name` on `target`'s render model / `.tag` file at its animated frame.
fn lookup_entity_tag_pose(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    target: i32,
    tag_name: &str,
) -> Option<(glam::Vec3, glam::Mat3)> {
    let vfs = ctx.vfs?;
    let &sync_idx = ctx.syncs.get(&target)?;
    let CGameRenderEvent::EntitySync { model_path, .. } = &ctx.render[sync_idx] else {
        return None;
    };
    let target_state = ctx.interp_index.get(&target).map(|&i| &ctx.interp[i].state);
    let frame = ctx.frames.get(&target).copied().unwrap_or_else(|| {
        let f = target_state.map_or(0, |s| s.frame);
        (f, f, 0.0)
    });
    let candidates = entity_tag_model_paths(ctx.session, target_state, model_path.as_deref());
    let mut tried = [None::<&str>; 3];
    let mut n = 0;
    for path in candidates.into_iter().flatten() {
        if tried[..n].contains(&Some(path)) {
            continue;
        }
        tried[n] = Some(path);
        n += 1;
        if let Some(pose) = assets.tag_pose(vfs, path, frame, tag_name) {
            return Some(pose);
        }
    }
    None
}

/// The render pose `(origin, angles)` of `entity_num` this frame: its `EntitySync` pose, or
/// the pose on its parent's tag when it is `EF_TAGCONNECT`ed (`CG_AddEntityToTag`, parents
/// first so chains resolve).
///
/// For `ET_PLAYER` riders (`EF_MOUNTEDTANK`), missing/out-of-snapshot parents or missing
/// client-side tag geometry fall back to the server-computed networked pose (`origin`, `angles`)
/// instead of hiding the player or collapsing them inside the tank hull. Non-player attachments
/// return `None` when their parent is missing, a client (`tagParent < MAX_CLIENTS`), or cyclic.
pub(super) fn resolve_tag_attachment(
    ctx: &TagAttachCtx<'_>,
    assets: &mut LiveAssets,
    out: &mut HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    entity_num: i32,
    depth: usize,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let max_clients = i32::from(MAX_CLIENTS);
    let &sync_idx = ctx.syncs.get(&entity_num)?;
    let CGameRenderEvent::EntitySync {
        origin,
        angles_deg,
        e_type,
        ..
    } = &ctx.render[sync_idx]
    else {
        return None;
    };
    let own_pose = (*origin, *angles_deg);
    let is_player = *e_type == ET_PLAYER;
    let cg_state = &ctx.session.cgame.state;
    let ent = ctx.interp_index.get(&entity_num).map(|&i| &ctx.interp[i]);
    let tag_parent = cg_state.tag_parents.get(&entity_num).copied();
    let (Some(ent), Some(parent)) = (ent, tag_parent) else {
        return Some(own_pose);
    };
    if ent.e_flags & EF_TAGCONNECT == 0 {
        return Some(own_pose);
    }
    if let Some(resolved) = out.get(&entity_num) {
        return *resolved;
    }
    // Placeholder first: a cycle back to this entity resolves as hidden.
    out.insert(entity_num, None);
    if parent < max_clients || parent == entity_num || depth >= MAX_TAG_DEPTH {
        if is_player {
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        }
        return None;
    }
    let Some((parent_origin, parent_angles)) =
        resolve_tag_attachment(ctx, assets, out, parent, depth + 1)
    else {
        if is_player {
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        }
        return None;
    };

    // `trap_R_LerpTag` on the parent's model (including `modelindex2` with `density & 2` and
    // companion `.tag` files), falling back to tag-attached children of `parent` (e.g. a tank
    // turret/shell whose model carries `tag_player` when `parent` is a clip-only `script_mover`).
    let tag_name = cg_state.tag_names.get(&entity_num).map(String::as_str);
    let mut anchor = (parent_origin, parent_angles);
    let mut tag = tag_name.and_then(|name| lookup_entity_tag_pose(ctx, assets, parent, name));
    if tag.is_none()
        && let Some(name) = tag_name
        && !name.is_empty()
        && depth + 1 < MAX_TAG_DEPTH
    {
        for child in ctx.interp {
            if child.number == entity_num
                || child.number == parent
                || child.e_flags & EF_TAGCONNECT == 0
                || cg_state.tag_parents.get(&child.number).copied() != Some(parent)
            {
                continue;
            }
            if let Some(child_tag) = lookup_entity_tag_pose(ctx, assets, child.number, name)
                && let Some(child_pose) =
                    resolve_tag_attachment(ctx, assets, out, child.number, depth + 1)
            {
                anchor = child_pose;
                tag = Some(child_tag);
                break;
            }
        }
    }
    let pose = if is_player {
        let Some(tag_pose) = tag else {
            // Never collapse a mounted player into `parent_origin` inside the solid tank hull:
            // W:ET's server already networks the mounted gunner world position in `origin`.
            out.insert(entity_num, Some(own_pose));
            return Some(own_pose);
        };
        // `CG_Player` (`cg_players.c:2868`): third-person `EF_MOUNTEDTANK` gunners stand at
        // `mountedMG42Player.origin` (`tag_player` -> `mg42nestbase` -> `mg42nest`), not raw
        // `tag_player`.
        (
            mounted_tank_player_origin(ctx.vfs, assets, anchor, tag_pose, *angles_deg),
            *angles_deg,
        )
    } else {
        attach_to_tag(
            anchor.0,
            angles_to_axis(anchor.1),
            tag,
            *angles_deg,
            ent.state.density != 0,
            false,
        )
    };
    out.insert(entity_num, Some(pose));
    Some(pose)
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
    if parent < i32::from(MAX_CLIENTS) || parent == client_num {
        return None;
    }
    let tag_name = cg_state
        .tag_names
        .get(&client_num)
        .map(String::as_str)
        .filter(|n| !n.is_empty())?;
    let mut anchor = resolve_tag_attachment(ctx, assets, out, parent, 0)?;
    let mut tag = lookup_entity_tag_pose(ctx, assets, parent, tag_name);
    if tag.is_none() {
        for child in ctx.interp {
            if child.number == client_num
                || child.number == parent
                || child.e_flags & EF_TAGCONNECT == 0
                || cg_state.tag_parents.get(&child.number).copied() != Some(parent)
            {
                continue;
            }
            if let Some(child_tag) = lookup_entity_tag_pose(ctx, assets, child.number, tag_name)
                && let Some(child_pose) = resolve_tag_attachment(ctx, assets, out, child.number, 1)
            {
                anchor = child_pose;
                tag = Some(child_tag);
                break;
            }
        }
    }
    let tag_pose = tag?;
    Some(mounted_tank_player_origin(
        ctx.vfs,
        assets,
        anchor,
        tag_pose,
        player_angles,
    ))
}
