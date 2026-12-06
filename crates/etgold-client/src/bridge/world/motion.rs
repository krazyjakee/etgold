//! Motion-vector history resets for dynamic world entities and the viewmodel (#375).

use std::collections::{HashMap, HashSet};

use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::math::Affine3A;
use bevy::pbr::PreviousGlobalTransform;
use bevy::prelude::*;
use etgold_cgame::{CGameModule, EF_TELEPORT_BIT};

use super::brushes::LiveBrushInstance;
use super::{FirstPersonViewModel, LiveEntity};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::camera::{
    TELEPORT_RESET_DISTANCE_UNITS, affine_is_finite, motion_vectors_needed,
};
use crate::render::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::render::{InlineBrushModel, SkyPortalCamera};

/// Reusable per-frame scratch buffers for [`sync_dynamic_motion_vectors_system`] (`#375`).
#[derive(Default)]
pub struct DynamicMotionHistoryState {
    last_teleport_bits: HashMap<i32, i32>,
    active_nums: HashSet<i32>,
    teleported_nums: HashSet<i32>,
    /// Reusable DFS stack so hierarchy walks never allocate a `DescendantIter` `VecDeque`.
    desc_stack: Vec<Entity>,
}

/// Sanitizes or snaps a single mesh entity's [`PreviousGlobalTransform`] to its current finite
/// [`GlobalTransform`] when newly spawned, teleported (`EF_TELEPORT_BIT`), jumped further than
/// [`TELEPORT_RESET_DISTANCE_UNITS`], or carrying a non-finite previous transform (`#375`).
fn sanitize_or_snap_previous_transform(
    entity: Entity,
    gt: &GlobalTransform,
    prev_gt: Option<Mut<'_, PreviousGlobalTransform>>,
    force_snap: bool,
    commands: &mut Commands,
) {
    let cur_affine = gt.affine();
    if !affine_is_finite(&cur_affine) {
        if let Some(mut prev) = prev_gt
            && !affine_is_finite(&prev.0)
        {
            prev.0 = Affine3A::IDENTITY;
        }
        return;
    }
    match prev_gt {
        None => {
            commands
                .entity(entity)
                .try_insert(PreviousGlobalTransform(cur_affine));
        }
        Some(mut prev) => {
            let prev_finite = affine_is_finite(&prev.0);
            let jumped = if prev_finite {
                let delta_sq = Vec3::from(cur_affine.translation)
                    .distance_squared(Vec3::from(prev.0.translation));
                !delta_sq.is_finite()
                    || delta_sq > TELEPORT_RESET_DISTANCE_UNITS * TELEPORT_RESET_DISTANCE_UNITS
            } else {
                true
            };
            if (force_snap || !prev_finite || jumped) && prev.0 != cur_affine {
                prev.0 = cur_affine;
            }
        }
    }
}

/// `PostUpdate` (after `TransformSystems::Propagate` and `sync_camera_motion_history_system`):
/// maintains per-object [`PreviousGlobalTransform`] cut resets for dynamic world entities
/// (`LiveEntity` hierarchies, `InlineBrushModel` / `LiveBrushInstance` movers) and keeps
/// `FirstPersonViewModel` child meshes camera-coherent so iron sights and scopes never smear
/// (`#375`).
///
/// Bevy 0.20's `PrepassPlugin` copies last frame's `GlobalTransform` into
/// `PreviousGlobalTransform` during `PreUpdate`, so running after `TransformSystems::Propagate`
/// sees both the previous-frame transform and the freshly propagated current-frame transform
/// before `ExtractSchedule` uploads them to the render world.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_dynamic_motion_vectors_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (live_frame, session): (Option<Res<LiveFrame>>, Option<Res<ClientGameSession>>),
    live_roots: Query<(Entity, &LiveEntity, Ref<LiveEntity>)>,
    brush_roots: Query<
        (Entity, Option<&LiveBrushInstance>, Ref<Visibility>),
        (
            Or<(With<InlineBrushModel>, With<LiveBrushInstance>)>,
            Without<LiveEntity>,
        ),
    >,
    viewmodel_roots: Query<Entity, With<FirstPersonViewModel>>,
    cameras: Query<
        (&GlobalTransform, Option<&PreviousViewData>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    children_q: Query<&Children>,
    mut meshes: Query<(
        &GlobalTransform,
        Option<&mut PreviousGlobalTransform>,
        Has<Mesh3d>,
    )>,
    mut state: Local<DynamicMotionHistoryState>,
) {
    let state = &mut *state;
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    if !motion_vectors_needed(&eff) {
        if !state.last_teleport_bits.is_empty() {
            state.last_teleport_bits.clear();
            state.active_nums.clear();
            state.teleported_nums.clear();
        }
        return;
    }

    // Track `EF_TELEPORT_BIT` flips (and first appearance) across interpolated live entities.
    state.teleported_nums.clear();
    let live_active = live_frame.as_deref().is_some_and(|f| f.active);
    if live_active && let Some(session) = session.as_deref() {
        state.active_nums.clear();
        for ent in session.cgame.interpolated_entities() {
            let bit = ent.e_flags & EF_TELEPORT_BIT;
            state.active_nums.insert(ent.number);
            match state.last_teleport_bits.insert(ent.number, bit) {
                Some(prev_bit) if prev_bit != bit => {
                    state.teleported_nums.insert(ent.number);
                }
                None => {
                    state.teleported_nums.insert(ent.number);
                }
                _ => {}
            }
        }
        state
            .last_teleport_bits
            .retain(|num, _| state.active_nums.contains(num));
    } else if !state.last_teleport_bits.is_empty() {
        state.last_teleport_bits.clear();
    }

    // 1. Dynamic `LiveEntity` hierarchies (characters, projectiles, items, props, vehicles).
    // Walk hierarchies with a reusable scratch stack instead of `iter_descendants` (which
    // allocates a `VecDeque` per root) while still sanitizing newly enabled motion vectors
    // and moving/teleported child meshes under stationary roots.
    for (root, live, live_ref) in &live_roots {
        let force_snap = live_ref.is_added() || state.teleported_nums.contains(&live.entity_num);
        state.desc_stack.clear();
        state.desc_stack.push(root);
        while let Some(ent) = state.desc_stack.pop() {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(ent)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(ent, gt, prev_gt, force_snap, &mut commands);
            }
            if let Ok(children) = children_q.get(ent) {
                state.desc_stack.extend_from_slice(children);
            }
        }
    }

    // 2. Inline BSP brush movers (`ET_MOVER`, doors, elevators, tanks, constructibles).
    for (root, brush_inst, vis) in &brush_roots {
        let unhidden_or_new = vis.is_changed() && *vis != Visibility::Hidden;
        let teleported =
            brush_inst.is_some_and(|inst| state.teleported_nums.contains(&inst.entity_num));
        let force_snap = unhidden_or_new || teleported;
        state.desc_stack.clear();
        state.desc_stack.push(root);
        while let Some(ent) = state.desc_stack.pop() {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(ent)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(ent, gt, prev_gt, force_snap, &mut commands);
            }
            if let Ok(children) = children_q.get(ent) {
                state.desc_stack.extend_from_slice(children);
            }
        }
    }

    // 3. `FirstPersonViewModel` child meshes: map current mesh world pose back through the
    // camera's `cam_prev * cam_cur^-1` so viewmodel screen-space velocity stays zero across
    // smooth turns, weapon switches, and hard cuts (when `PreviousViewData` was snapped).
    let vm_prev_from_cur: Option<Affine3A> =
        cameras.iter().next().and_then(|(cam_gt, prev_view)| {
            let cam_cur = cam_gt.affine();
            if !affine_is_finite(&cam_cur) {
                return None;
            }
            let prev_view = prev_view?;
            if !prev_view.view_from_world.is_finite() {
                return None;
            }
            let cam_prev_mat = prev_view.view_from_world.inverse();
            if !cam_prev_mat.is_finite() {
                return None;
            }
            let delta = Affine3A::from_mat4(cam_prev_mat) * cam_cur.inverse();
            affine_is_finite(&delta).then_some(delta)
        });
    let mut update_viewmodel_mesh = |ent: Entity| {
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(ent)
            && has_mesh
        {
            let cur_affine = gt.affine();
            if !affine_is_finite(&cur_affine) {
                if let Some(mut prev) = prev_gt
                    && !affine_is_finite(&prev.0)
                {
                    prev.0 = Affine3A::IDENTITY;
                }
            } else {
                let target_prev = vm_prev_from_cur
                    .map(|delta| delta * cur_affine)
                    .filter(affine_is_finite)
                    .unwrap_or(cur_affine);
                match prev_gt {
                    Some(mut prev) => {
                        if prev.0 != target_prev {
                            prev.0 = target_prev;
                        }
                    }
                    None => {
                        commands
                            .entity(ent)
                            .try_insert(PreviousGlobalTransform(target_prev));
                    }
                }
            }
        }
    };
    for root in &viewmodel_roots {
        state.desc_stack.clear();
        state.desc_stack.push(root);
        while let Some(ent) = state.desc_stack.pop() {
            update_viewmodel_mesh(ent);
            if let Ok(children) = children_q.get(ent) {
                state.desc_stack.extend_from_slice(children);
            }
        }
    }
}
