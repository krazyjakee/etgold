//! `CS_TAGCONNECTS` attachments (`CG_AddEntityToTag`): riders placed on their parent's tag.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::{
    CGameRenderEvent, EF_TAGCONNECT, InterpolatedEntity, angles_to_axis, attach_to_tag,
};
use etgold_net::EntityState;

use super::assets::{LiveAssets, is_renderable_model_path, is_tag_file_path};
use super::configstrings::cs_tag_model_ref;
use super::mounted::mounted_tank_player_origin;
use super::{
    ET_ALARMBOX, ET_CONSTRUCTIBLE_MARKER, ET_EXPLOSIVE, ET_MOVER, ET_PLAYER, MAX_CLIENTS,
    SOLID_BMODEL,
};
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

/// Evaluates `tag_name` on `target`'s render model / `.tag` file at its animated frame.
pub(super) fn lookup_entity_tag_pose(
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
/// For `ET_PLAYER` riders (`EF_MOUNTEDTANK`, #318), missing/out-of-snapshot parents or missing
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
    if parent < MAX_CLIENTS || parent == entity_num || depth >= MAX_TAG_DEPTH {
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
