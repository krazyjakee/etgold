//! PVS clusters of live entities (#214).

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_net::EntityState;

use super::{ET_CORPSE, ET_PLAYER, SOLID_BMODEL};
use crate::render::bsp_loader::PvsCluster;

/// Unions two [`PvsCluster`] sets: an empty set means "outside clustered BSP / always visible",
/// so unioning with it stays visible everywhere.
pub(super) fn merge_pvs_clusters(mut base: PvsCluster, extra: PvsCluster) -> PvsCluster {
    if base.clusters.is_empty() || extra.clusters.is_empty() {
        return PvsCluster::from_clusters(Vec::new());
    }
    base.clusters.extend(extra.clusters);
    base.clusters.sort_unstable();
    base.clusters.dedup();
    PvsCluster::from_clusters(base.clusters)
}

/// Padding (Quake units) of a live entity's PVS box: its clusters stay conservative while it
/// drifts up to [`LIVE_PVS_REFRESH_DIST`] from where they were computed.
const LIVE_PVS_PAD: f32 = 64.0;
/// Distance a live entity moves before its [`PvsCluster`] is recomputed.
const LIVE_PVS_REFRESH_DIST: f32 = 32.0;

/// PVS clusters of a live entity at ET `origin` with local `(mins, maxs)` (#214), padded by
/// [`LIVE_PVS_PAD`]; outside the clustered world it stays visible from everywhere.
fn live_pvs_cluster(
    bsp: &BspMap,
    origin: glam::Vec3,
    (mins, maxs): (glam::Vec3, glam::Vec3),
) -> PvsCluster {
    let pad = glam::Vec3::splat(LIVE_PVS_PAD);
    PvsCluster::from_clusters(bsp.box_clusters(origin + mins - pad, origin + maxs + pad))
}

/// PVS clusters of a live entity, unioned with its `CS_TAGCONNECTS` parent's PVS clusters so a
/// rider (e.g. a player manning a tank) stays visible whenever its parent is visible (#318).
pub(super) fn live_pvs_with_parent(
    bsp: &BspMap,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
) -> PvsCluster {
    let own = live_pvs_cluster(bsp, origin, bounds);
    match parent_box {
        Some((p_origin, p_bounds)) => {
            merge_pvs_clusters(own, live_pvs_cluster(bsp, p_origin, p_bounds))
        }
        None => own,
    }
}

/// Recomputes `pvs` in place once the entity moved [`LIVE_PVS_REFRESH_DIST`] from its anchor,
/// writing (and so flagging `Changed<PvsCluster>`) only when the clusters differ.
pub(super) fn refresh_live_pvs(
    bsp: &BspMap,
    anchors: &mut HashMap<i32, glam::Vec3>,
    entity_num: i32,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
    pvs: &mut Mut<PvsCluster>,
) {
    let anchor = anchors.entry(entity_num).or_insert(origin);
    if anchor.distance_squared(origin) <= LIVE_PVS_REFRESH_DIST * LIVE_PVS_REFRESH_DIST {
        return;
    }
    *anchor = origin;
    let next = live_pvs_with_parent(bsp, origin, bounds, parent_box);
    if pvs.clusters != next.clusters {
        **pvs = next;
    }
}

/// Unpack an entity's local ET Z-up bounding box `(mins, maxs)` from `entityState_t::solid`
/// (`SOLID_BMODEL` looks up the inline BSP model bounds; positive `solid` unpacks the standard
/// Quake 3 / W:ET 24-bit bbox encoding).
#[must_use]
pub fn unpack_entity_bbox(state: &EntityState, bsp: Option<&BspMap>) -> (glam::Vec3, glam::Vec3) {
    if state.solid == SOLID_BMODEL
        && let Some(bsp) = bsp
        && let Ok(idx) = usize::try_from(state.modelindex)
        && let Some(model) = bsp.models.get(idx)
    {
        return (model.mins, model.maxs);
    }
    if state.solid > 0 && state.solid != SOLID_BMODEL {
        let s = state.solid as u32;
        let x = (s & 255) as f32;
        let zd = ((s >> 8) & 255) as f32;
        let zu = ((s >> 16) & 255) as f32 - 32.0;
        if x > 0.0 {
            return (glam::Vec3::new(-x, -x, -zd), glam::Vec3::new(x, x, zu));
        }
    }
    if state.e_type == ET_PLAYER || state.e_type == ET_CORPSE {
        return (
            glam::Vec3::new(-18.0, -18.0, -24.0),
            glam::Vec3::new(18.0, 18.0, 48.0),
        );
    }
    (glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0))
}
