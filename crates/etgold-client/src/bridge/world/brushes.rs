//! Inline BSP brush models of live movers, explosives and constructibles (`cgs.inlineDrawModel`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_net::EntityState;

use super::lights::ScriptedDlight;
use super::{CONSTRUCTION_SHADER, LiveEntity, LiveWorld, STATE_UNDERCONSTRUCTION};
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, spawn_inline_model_part};
use crate::render::models::{Q3ModelAssetCtx, model_material_q3};
use crate::render::{InlineBrushModel, OfflineSpin};

/// `CG_Constructible` brush stages `(inline model, drawn with CONSTRUCTION_SHADER)`: the
/// built stage `modelindex` as is, the next stage `modelindex2` as the translucent blueprint
/// while `STATE_UNDERCONSTRUCTION` (and as is otherwise).
#[must_use]
pub fn constructible_stages(s: &EntityState) -> [Option<(usize, bool)>; 2] {
    let stage = |index: i32, blueprint: bool| (index > 0).then_some((index as usize, blueprint));
    [
        stage(s.modelindex, false),
        stage(s.modelindex2, s.powerups == STATE_UNDERCONSTRUCTION),
    ]
}

/// Marker of a live-only inline brush submodel part spawned by [`sync_live_brush_instances`].
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveBrushInstance {
    /// Server entity number drawing the submodel.
    pub entity_num: i32,
    /// Inline model index (`*N`).
    pub model_index: usize,
}

/// Transforms of [`LiveBrushInstance`] parts (disjoint from every other live query).
pub(super) type LiveBrushInstanceQuery<'w, 's> = Query<
    'w,
    's,
    (&'static LiveBrushInstance, &'static mut Transform),
    (
        Without<LiveEntity>,
        Without<InlineBrushModel>,
        Without<ScriptedDlight>,
    ),
>;

/// Inline BSP brush queries bundled so [`sync_live_entities_system`] stays within Bevy's
/// 16-parameter system tuple limit while tracking newly spawned [`InlineBrushModel`]s.
#[derive(SystemParam)]
pub struct LiveBrushQueries<'w, 's> {
    pub(super) placed: Query<
        'w,
        's,
        (
            &'static InlineBrushModel,
            &'static mut Transform,
            &'static mut Visibility,
        ),
        Without<LiveEntity>,
    >,
    pub(super) added: Query<'w, 's, (), (Added<InlineBrushModel>, Without<LiveEntity>)>,
    pub(super) instances: LiveBrushInstanceQuery<'w, 's>,
}

/// Spins BSP-placed brush movers left rotating at match start (`setrotation` / `START_ON`
/// `func_rotating`: Battery's lighthouse beam, radar dish and fans) while no live server or demo
/// drives entity poses (offline `/map`, Map Explore). Live snapshots own the pose otherwise.
pub fn spin_offline_brushes_system(
    frame: Res<LiveFrame>,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut spinners: Query<
        (&OfflineSpin, &mut Transform),
        (With<InlineBrushModel>, Without<LiveEntity>),
    >,
) {
    if frame.active && !frame.synthetic {
        return;
    }
    let elapsed =
        crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    for (spin, mut transform) in &mut spinners {
        transform.rotation = spin.rotation_at(elapsed);
    }
}

/// Spawns / places / despawns the [`CONSTRUCTION_SHADER`] overlays of `poses` (`CG_Mover` /
/// `CG_Constructible` `customShader` while `STATE_UNDERCONSTRUCTION`): the brush's own surfaces
/// are replaced by the translucent blueprint, never drawn opaquely underneath it.
pub(super) fn sync_construction_brushes(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    poses: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    if !world.construction_brushes.is_empty() {
        if poses.is_empty() {
            for (_, overlay) in world.construction_brushes.drain() {
                commands.entity(overlay).try_despawn();
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(poses.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.construction_brushes.retain(|key, overlay| {
                let keep = active.contains(key);
                if !keep {
                    commands.entity(*overlay).try_despawn();
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in poses {
        if let Some(&overlay) = world.construction_brushes.get(&(entity_num, model_index)) {
            if let Ok((_, mut transform)) = instances.get_mut(overlay) {
                transform.set_if_neq(pose);
            }
            continue;
        }
        let Some(parts) = loaded_map.and_then(|m| m.inline_models.get(&model_index)) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, CONSTRUCTION_SHADER) else {
            continue;
        };
        let overlay = commands
            .spawn((
                Name::new(format!("Construction_{entity_num}_{model_index}")),
                LiveBrushInstance {
                    entity_num,
                    model_index,
                },
                pose,
                Visibility::Inherited,
            ))
            .id();
        for part in parts {
            if part.shadow_only_material.is_some() {
                continue;
            }
            material
                .spawn_mesh(commands, part.mesh.clone(), Transform::IDENTITY, overlay)
                .insert(NotShadowCaster);
        }
        world
            .construction_brushes
            .insert((entity_num, model_index), overlay);
    }
}

/// Sorts `poses` by `(model index, entity number)` (deduplicated) and splits them: the first
/// entity of every model in `placed` is written to `placed_poses`; the remaining poses (extra
/// instances and unplaced models) are moved to the front of `poses`. Returns their count.
pub(super) fn assign_brush_poses(
    poses: &mut Vec<(usize, i32, Transform)>,
    placed: &HashSet<usize>,
    placed_poses: &mut HashMap<usize, Transform>,
) -> usize {
    poses.sort_by_key(|(model, entity, _)| (*model, *entity));
    poses.dedup_by_key(|(model, entity, _)| (*model, *entity));
    placed_poses.clear();
    let mut extra = 0;
    for i in 0..poses.len() {
        let (model, _, pose) = poses[i];
        if placed.contains(&model) && !placed_poses.contains_key(&model) {
            placed_poses.insert(model, pose);
        } else {
            poses.swap(extra, i);
            extra += 1;
        }
    }
    extra
}

/// Spawns / places / despawns the live-only inline brush instances of `extra` from
/// [`LoadedMapAssets::inline_models`] (#281).
pub(super) fn sync_live_brush_instances(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    extra: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    let map_key = loaded_map
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.brush_instances_map != map_key {
        // The previous map's parts were despawned with its `MapEntity`s.
        world.brush_instances.clear();
        world.brush_instances_map = map_key;
    }
    if !world.brush_instances.is_empty() {
        if extra.is_empty() {
            for (_, mut parts) in world.brush_instances.drain() {
                for part in parts.drain(..) {
                    commands.entity(part).try_despawn();
                }
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(extra.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.brush_instances.retain(|key, parts| {
                let keep = active.contains(key);
                if !keep {
                    for part in parts.drain(..) {
                        commands.entity(part).try_despawn();
                    }
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in extra {
        let key = (entity_num, model_index);
        if let Some(parts) = world.brush_instances.get(&key) {
            for &part in parts {
                if let Ok((_, mut transform)) = instances.get_mut(part) {
                    transform.set_if_neq(pose);
                }
            }
            continue;
        }
        let parts = loaded_map
            .and_then(|m| m.inline_models.get(&model_index))
            .map(|parts| {
                parts
                    .iter()
                    .enumerate()
                    .map(|(part_idx, part)| {
                        let mut ec = spawn_inline_model_part(
                            commands,
                            meshes,
                            model_index,
                            part_idx,
                            part,
                            pose,
                        );
                        ec.insert(LiveBrushInstance {
                            entity_num,
                            model_index,
                        });
                        ec.id()
                    })
                    .collect()
            })
            .unwrap_or_default();
        world.brush_instances.insert(key, parts);
    }
}

/// Brush entities only render while present in the snapshot, at their networked pose
/// (`CG_Mover` draws `cgs.inlineDrawModel[modelindex]` once per entity, #281): the first entity
/// of a BSP-placed `*N` drives the pre-spawned parts, every other one gets its own live
/// instance. `poses` / `construction` are `(model index, entity number, pose)`.
pub(super) fn place_brush_entities(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    (poses, placed_poses, construction): (
        &mut Vec<(usize, i32, Transform)>,
        &mut HashMap<usize, Transform>,
        &[(usize, i32, Transform)],
    ),
    brushes: &mut LiveBrushQueries<'_, '_>,
) {
    let bsp_key = loaded_map
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.placed_brushes_map != Some(bsp_key) || !brushes.added.is_empty() {
        world.placed_brushes.clear();
        world
            .placed_brushes
            .extend(brushes.placed.iter().map(|(brush, _, _)| brush.model_index));
        world.placed_brushes_map = Some(bsp_key);
    }
    let extra = assign_brush_poses(poses, &world.placed_brushes, placed_poses);
    for (brush, mut transform, mut vis) in &mut brushes.placed {
        if let Some(pose) = placed_poses.get(&brush.model_index) {
            transform.set_if_neq(*pose);
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    sync_construction_brushes(
        commands,
        ctx,
        loaded_map,
        world,
        construction,
        &mut brushes.instances,
    );
    sync_live_brush_instances(
        commands,
        ctx.meshes,
        loaded_map,
        world,
        &poses[..extra],
        &mut brushes.instances,
    );
}
