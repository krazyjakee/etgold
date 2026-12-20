use std::cell::RefCell;
use std::collections::BTreeSet;

thread_local! {
    static LEAFNUM_SCRATCH: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

use etgold_physics::{
    CONTENTS_BODY, CONTENTS_SOLID, ClipMap, CollisionWorld, ENTITYNUM_NONE, LinkedEntity,
    TraceResult, compute_sweep_aabb,
};
use glam::Vec3;

use super::{
    CachedEntityPvs, LocatedGameData, NativeHostContext, SVF_CAPSULE, validated_strided_ptr,
};
use crate::game_abi::ffi_types::CSharedEntity;
use crate::game_abi::traits::GameEngineBridge;

/// Collect deduplicated `(cluster, area)` pairs overlapped by `[absmin, absmax]` into `out`.
pub(crate) fn collect_box_cluster_areas(
    world: &dyn CollisionWorld,
    absmin: Vec3,
    absmax: Vec3,
    out: &mut Vec<(i32, i32)>,
) {
    let start = out.len();
    LEAFNUM_SCRATCH.with(|cell| {
        let mut leaves = cell.borrow_mut();
        world.box_leafnums_into(absmin, absmax, 128, &mut leaves);
        for &leaf in leaves.iter() {
            let pair = (world.leaf_cluster(leaf), world.leaf_area(leaf));
            if !out[start..].contains(&pair) {
                out.push(pair);
            }
        }
    });
}

/// Check PVS + area-portal visibility for an entity using precomputed `(cluster, area)` pairs,
/// falling back to `world.in_pvs(view_origin, fallback_origin)` when `cluster_areas` is empty.
pub(crate) fn cluster_areas_visible_in_pvs(
    world: &dyn CollisionWorld,
    view_origin: Vec3,
    view_area: i32,
    view_pvs: Option<&[u8]>,
    fallback_origin: Vec3,
    cluster_areas: &[(i32, i32)],
) -> bool {
    if world.num_clusters() == 0 && view_area < 0 {
        return true;
    }
    if cluster_areas.is_empty() {
        return world.in_pvs(view_origin, fallback_origin);
    }
    if let Some(pvs) = view_pvs {
        cluster_areas.iter().any(|&(cluster, area)| {
            if cluster < 0 {
                return false;
            }
            if view_area >= 0 && area >= 0 && !world.areas_connected(view_area, area) {
                return false;
            }
            let byte_idx = (cluster as usize) >> 3;
            let bit = 1u8 << ((cluster as usize) & 7);
            pvs.get(byte_idx).is_some_and(|&b| (b & bit) != 0)
        })
    } else {
        cluster_areas.iter().any(|&(_cluster, area)| {
            view_area < 0 || area < 0 || world.areas_connected(view_area, area)
        })
    }
}

/// Compute the first two distinct BSP area indices touched by `[absmin, absmax]` matching
/// `SV_LinkEntity` (`areanum`, `areanum2`).
pub(super) fn compute_entity_areas(
    world: &dyn CollisionWorld,
    absmin: Vec3,
    absmax: Vec3,
) -> (i32, i32) {
    collect_box_areas_impl(world, absmin, absmax, None)
}

/// Compute the first two distinct BSP area indices touched by `[absmin, absmax]` matching
/// `SV_LinkEntity` (`areanum`, `areanum2`) while populating deduplicated `(cluster, area)` pairs.
fn collect_box_areas_and_clusters(
    world: &dyn CollisionWorld,
    absmin: Vec3,
    absmax: Vec3,
    cluster_areas_out: &mut Vec<(i32, i32)>,
) -> (i32, i32) {
    collect_box_areas_impl(world, absmin, absmax, Some(cluster_areas_out))
}

fn collect_box_areas_impl(
    world: &dyn CollisionWorld,
    absmin: Vec3,
    absmax: Vec3,
    mut cluster_areas_out: Option<&mut Vec<(i32, i32)>>,
) -> (i32, i32) {
    LEAFNUM_SCRATCH.with(|cell| {
        let mut leaves = cell.borrow_mut();
        world.box_leafnums_into(absmin, absmax, 128, &mut leaves);
        let start = cluster_areas_out.as_ref().map_or(0, |v| v.len());
        let mut area1 = -1i32;
        let mut area2 = -1i32;
        for &leaf in leaves.iter() {
            let area = world.leaf_area(leaf);
            if let Some(out) = cluster_areas_out.as_deref_mut() {
                let pair = (world.leaf_cluster(leaf), area);
                if !out[start..].contains(&pair) {
                    out.push(pair);
                }
            }
            if area < 0 {
                continue;
            }
            if area1 < 0 {
                area1 = area;
            } else if area != area1 && area2 < 0 {
                area2 = area;
                if cluster_areas_out.is_none() {
                    break;
                }
            }
        }
        if area1 >= 0 && area2 >= 0 {
            (area1.min(area2), area1.max(area2))
        } else {
            (area1, area2)
        }
    })
}

pub(super) fn link_shared_entity(
    ent: &mut CSharedEntity,
    engine: &mut dyn GameEngineBridge,
    host: &mut NativeHostContext,
) {
    let origin = Vec3::from_array(ent.r.current_origin);
    let angles = Vec3::from_array(ent.r.current_angles);
    let mins = Vec3::from_array(ent.r.mins);
    let maxs = Vec3::from_array(ent.r.maxs);

    // Match `SV_LinkEntity` in ET:Legacy `sv_world.c`: compute world AABB (radius-expanded if rotated).
    let (absmin, absmax) = if ent.r.bmodel != 0 && angles != Vec3::ZERO {
        let r = mins.abs().max(maxs.abs()).length();
        (origin - Vec3::splat(r + 1.0), origin + Vec3::splat(r + 1.0))
    } else {
        (origin + mins - Vec3::ONE, origin + maxs + Vec3::ONE)
    };
    ent.r.absmin = absmin.to_array();
    ent.r.absmax = absmax.to_array();
    ent.r.linked = 1;
    ent.r.linkcount = ent.r.linkcount.wrapping_add(1);

    // Cache `(areanum, areanum2)` and `(cluster, area)` PVS leaves per entity on link (areas are
    // preserved across `G_UNLINKENTITY` so destructible walls can open portals right after unlinking).
    let cached_pvs = host
        .entity_pvs
        .entry(ent.s.number)
        .or_insert_with(|| CachedEntityPvs {
            absmin: [0.0; 3],
            absmax: [0.0; 3],
            cluster_areas: Vec::new(),
        });
    cached_pvs.absmin = ent.r.absmin;
    cached_pvs.absmax = ent.r.absmax;
    cached_pvs.cluster_areas.clear();
    let areas = collect_box_areas_and_clusters(
        engine.collision_world(),
        absmin,
        absmax,
        &mut cached_pvs.cluster_areas,
    );
    host.entity_areas.insert(ent.s.number, areas);
    host.linked_entities.insert(ent.s.number);

    // Encode `s.solid` for client prediction (`SV_LinkEntity`: `SOLID_BMODEL` for brush models,
    // packed bbox only when `CONTENTS_SOLID | CONTENTS_BODY` is set).
    if ent.r.bmodel != 0 {
        ent.s.solid = 0x00ff_ffff; // SOLID_BMODEL
    } else if (ent.r.contents as u32 & (CONTENTS_SOLID | CONTENTS_BODY)) != 0 {
        let x = (maxs.x as i32).clamp(1, 255);
        let zd = ((-mins.z) as i32).clamp(1, 255);
        let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
        ent.s.solid = (zu << 16) | (zd << 8) | x;
    } else {
        ent.s.solid = 0;
    }

    let bmodel_index =
        (ent.r.bmodel != 0 && ent.s.modelindex > 0).then_some(ent.s.modelindex as usize);
    let linked = LinkedEntity {
        entity_num: ent.s.number,
        origin,
        angles_deg: angles,
        mins,
        maxs,
        abs_mins: absmin,
        abs_maxs: absmax,
        contents: ent.r.contents as u32,
        inline_model: bmodel_index,
        owner_num: ent.r.owner_num,
        linked: true,
    };
    engine.link_entity(linked);
}

fn live_shared_entity_from_located(loc: &LocatedGameData, ent_num: i32) -> Option<&CSharedEntity> {
    let idx = usize::try_from(ent_num).ok()?;
    if loc.gentities == 0
        || loc.gentity_size < std::mem::size_of::<CSharedEntity>()
        || idx >= loc.num_gentities.min(8192)
    {
        return None;
    }
    let ptr = validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)?;
    // SAFETY: `G_LOCATE_GAME_DATA` registered `gentities` with `num_gentities` entries of stride
    // `gentity_size >= size_of::<CSharedEntity>()` in the loaded `qagame` module's static array,
    // which stays valid and unaliased for the duration of this synchronous `syscall` invocation.
    Some(unsafe { &*ptr })
}

fn live_shared_entity(host: &NativeHostContext, ent_num: i32) -> Option<&CSharedEntity> {
    live_shared_entity_from_located(&host.located, ent_num)
}

/// Live `SV_AreaEntities` query reading `ent->r.linked` and `ent->r.absmin`/`absmax` directly
/// from `qagame`'s `g_entities` memory into a reusable scratch buffer so in-place toggles
/// (e.g. `G_TempTraceIgnoreEntities`) take effect immediately without per-call heap allocations.
pub(super) fn sv_entities_in_box_live_into(
    loc: LocatedGameData,
    linked_entities: &BTreeSet<i32>,
    mins: Vec3,
    maxs: Vec3,
    max_count: usize,
    out: &mut Vec<i32>,
) {
    out.clear();
    if max_count == 0 {
        return;
    }
    for &ent_num in linked_entities {
        let Some(ent) = live_shared_entity_from_located(&loc, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if maxs.x < ent.r.absmin[0]
            || mins.x > ent.r.absmax[0]
            || maxs.y < ent.r.absmin[1]
            || mins.y > ent.r.absmax[1]
            || maxs.z < ent.r.absmin[2]
            || mins.z > ent.r.absmax[2]
        {
            continue;
        }
        out.push(ent_num);
        if out.len() >= max_count {
            break;
        }
    }
}

/// Live `SV_Trace` / `SV_ClipMoveToEntities` matching ET:Legacy `sv_world.c`: traces world `*0`
/// first, honors `pass_entity_num == -2` (world-only), and clips against linked entities using
/// their live `sharedEntity_t` fields (`r.linked`, `r.contents`, `r.ownerNum`, `r.absmin`/`absmax`,
/// `r.currentOrigin`/`currentAngles`, `r.mins`/`maxs`, `r.bmodel`, `r.svFlags & SVF_CAPSULE`).
#[allow(clippy::too_many_arguments)]
pub(super) fn sv_trace_live(
    host: &NativeHostContext,
    world: &dyn CollisionWorld,
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    pass_entity_num: i32,
    content_mask: u32,
    capsule: bool,
) -> TraceResult {
    let mut best = if capsule {
        world.capsule_trace(start, end, mins, maxs, 0, content_mask)
    } else {
        world.box_trace(start, end, mins, maxs, 0, content_mask)
    };
    if best.all_solid
        || best.fraction == 0.0
        || pass_entity_num == -2
        || host.linked_entities.is_empty()
        || content_mask == 0
    {
        return best;
    }

    let pass_owner_num = if pass_entity_num >= 0 && pass_entity_num != ENTITYNUM_NONE {
        live_shared_entity(host, pass_entity_num).map_or(ENTITYNUM_NONE, |e| e.r.owner_num)
    } else {
        ENTITYNUM_NONE
    };

    let (trace_mins, trace_maxs) = compute_sweep_aabb(start, end, mins, maxs);

    for &ent_num in &host.linked_entities {
        let Some(ent) = live_shared_entity(host, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if trace_maxs.x < ent.r.absmin[0]
            || trace_mins.x > ent.r.absmax[0]
            || trace_maxs.y < ent.r.absmin[1]
            || trace_mins.y > ent.r.absmax[1]
            || trace_maxs.z < ent.r.absmin[2]
            || trace_mins.z > ent.r.absmax[2]
        {
            continue;
        }
        if pass_entity_num != ENTITYNUM_NONE {
            if ent_num == pass_entity_num || ent.r.owner_num == pass_entity_num {
                continue;
            }
            if pass_owner_num >= 0
                && pass_owner_num != ENTITYNUM_NONE
                && (ent_num == pass_owner_num || ent.r.owner_num == pass_owner_num)
            {
                continue;
            }
        }

        let ent_contents = ent.r.contents as u32;
        if (ent_contents & content_mask) == 0 {
            continue;
        }

        let ent_origin = Vec3::from_array(ent.r.current_origin);
        let mut candidate = if ent.r.bmodel != 0 && ent.s.modelindex > 0 {
            let model_idx = ent.s.modelindex as usize;
            let ent_angles = Vec3::from_array(ent.r.current_angles);
            // `SV_SetBrushModel` sets `r.contents = -1` so mixed-brush models filter each brush by
            // `content_mask`. When `qagame` explicitly overrides `r.contents` (e.g.
            // `CONTENTS_TRIGGER` on `trigger_objective_info` whose `textures/common/trigger` BSP
            // brush only carries `CONTENTS_SOLID | CONTENTS_TRANSLUCENT`), the entity gate above
            // already matched `content_mask`, so trace its brushes with `u32::MAX` and report
            // `ent_contents` on hit.
            let bmodel_mask = if ent.r.contents == -1 {
                content_mask
            } else {
                u32::MAX
            };
            let mut tr = if capsule {
                world.transformed_capsule_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent_origin,
                    ent_angles,
                )
            } else {
                world.transformed_box_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent_origin,
                    ent_angles,
                )
            };
            if ent.r.contents != -1 && (tr.fraction < 1.0 || tr.all_solid) {
                tr.contents = ent_contents;
            }
            tr
        } else {
            let ent_mins = Vec3::from_array(ent.r.mins);
            let ent_maxs = Vec3::from_array(ent.r.maxs);
            if (ent.r.sv_flags & SVF_CAPSULE) != 0 {
                ClipMap::trace_temp_capsule(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                    content_mask,
                    capsule,
                )
            } else if capsule {
                ClipMap::trace_temp_box_capsule(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                )
            } else {
                ClipMap::trace_temp_box(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                )
            }
        };

        if candidate.all_solid {
            candidate.start_solid = true;
            candidate.entity_num = ent_num;
            return candidate;
        }
        if candidate.start_solid {
            best.start_solid = true;
        }
        if candidate.fraction < best.fraction {
            let old_start_solid = best.start_solid;
            candidate.entity_num = ent_num;
            best = candidate;
            best.start_solid |= old_start_solid;
        }
    }

    best
}

/// Live `SV_PointContents` matching ET:Legacy `sv_world.c`, honoring live `ent->r.linked` and
/// entity transforms in `g_entities`.
pub(super) fn sv_point_contents_live(
    host: &NativeHostContext,
    world: &dyn CollisionWorld,
    point: Vec3,
    pass_entity_num: i32,
) -> u32 {
    let mut contents = world.point_contents(point, 0);
    for &ent_num in &host.linked_entities {
        if ent_num == pass_entity_num {
            continue;
        }
        let Some(ent) = live_shared_entity(host, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if point.x < ent.r.absmin[0]
            || point.x > ent.r.absmax[0]
            || point.y < ent.r.absmin[1]
            || point.y > ent.r.absmax[1]
            || point.z < ent.r.absmin[2]
            || point.z > ent.r.absmax[2]
        {
            continue;
        }
        let ent_origin = Vec3::from_array(ent.r.current_origin);
        if ent.r.bmodel != 0 && ent.s.modelindex > 0 {
            if ent.r.contents == 0 {
                continue;
            }
            let ent_angles = Vec3::from_array(ent.r.current_angles);
            let bmodel_contents = world.transformed_point_contents(
                point,
                ent.s.modelindex as usize,
                ent_origin,
                ent_angles,
            );
            if bmodel_contents != 0 {
                contents |= if ent.r.contents == -1 {
                    bmodel_contents
                } else {
                    ent.r.contents as u32
                };
            }
        } else {
            let bmin = ent_origin + Vec3::from_array(ent.r.mins);
            let bmax = ent_origin + Vec3::from_array(ent.r.maxs);
            if point.x >= bmin.x
                && point.x <= bmax.x
                && point.y >= bmin.y
                && point.y <= bmax.y
                && point.z >= bmin.z
                && point.z <= bmax.z
            {
                contents |= ent.r.contents as u32;
            }
        }
    }
    contents
}
