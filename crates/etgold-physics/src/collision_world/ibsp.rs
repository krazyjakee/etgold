//! IBSP v47 [`CollisionWorld`] implementation ([`IbspCollisionWorld`]).

use etgold_bsp::BspMap;
use glam::Vec3;

use super::entity_index::LinkedEntityIndex;
use super::portals::{
    AreaPortalGraph, point_contents_world_and_linked_entities, trace_world_and_linked_entities,
};
use super::trait_def::{CollisionWorld, LinkedEntity, MAX_AREA_PORTALS};
use crate::clipmap::{ClipMap, ClipPlane, INVALID_CLIP_PLANE, TraceResult, TransformRotation};
use crate::pmove::PmoveWorld;

/// Internal BSP node for leaf and box-leaf traversal with its [`ClipPlane`] embedded inline.
#[derive(Debug, Clone, Copy)]
struct VisNode {
    plane: ClipPlane,
    children: [i32; 2],
}

/// Leaf visibility and area metadata (`cLeaf_t` cluster/area fields).
#[derive(Debug, Clone, Copy, Default)]
struct VisLeaf {
    cluster: i32,
    area: i32,
}

/// Concrete IBSP v47 [`CollisionWorld`] combining a static [`ClipMap`], BSP leaf/PVS tables,
/// reference-counted area-portal connectivity, raw entity string, and linked dynamic entities.
#[derive(Debug, Clone)]
pub struct IbspCollisionWorld {
    clipmap: ClipMap,
    nodes: Vec<VisNode>,
    leaves: Vec<VisLeaf>,
    num_clusters: usize,
    cluster_bytes: usize,
    vis_bytes: Option<Vec<u8>>,
    portals: AreaPortalGraph,
    entity_string: String,
    entities: LinkedEntityIndex,
}

impl IbspCollisionWorld {
    /// Construct an empty [`IbspCollisionWorld`] with no geometry, leaves, PVS, or entities.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            clipmap: ClipMap::empty(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            num_clusters: 0,
            cluster_bytes: 0,
            vis_bytes: None,
            portals: AreaPortalGraph::empty(),
            entity_string: String::new(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Build an [`IbspCollisionWorld`] from a parsed IBSP v47 [`BspMap`] and its raw Lump 0
    /// entity text using standard ET:Legacy patch-plane deduplication.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap, entity_string: impl Into<String>) -> Self {
        Self::from_bsp_with_patch_mode(bsp, entity_string, false)
    }

    /// Build an [`IbspCollisionWorld`] from a parsed IBSP v47 [`BspMap`], raw Lump 0 entity text,
    /// and explicit `vanilla_patch_planes` mode (matching `cm_optimizePatchPlanes`).
    #[must_use]
    pub fn from_bsp_with_patch_mode(
        bsp: &BspMap,
        entity_string: impl Into<String>,
        vanilla_patch_planes: bool,
    ) -> Self {
        let clipmap = ClipMap::from_bsp_for_server(bsp, vanilla_patch_planes);
        let nodes = bsp
            .nodes
            .iter()
            .map(|n| {
                let plane = usize::try_from(n.plane)
                    .ok()
                    .and_then(|p| bsp.planes.get(p))
                    .map_or(INVALID_CLIP_PLANE, |p| ClipPlane::new(p.normal, p.dist));
                VisNode {
                    plane,
                    children: n.children,
                }
            })
            .collect();
        let leaves: Vec<VisLeaf> = bsp
            .leaves
            .iter()
            .map(|l| VisLeaf {
                cluster: l.cluster,
                area: l.area,
            })
            .collect();

        let (num_clusters, cluster_bytes, vis_bytes) = if !bsp.vis_data.is_empty() {
            let nv = usize::try_from(bsp.vis_data.num_vecs).unwrap_or(0);
            let vs = usize::try_from(bsp.vis_data.vec_size).unwrap_or(0);
            if let Some(required) = nv.checked_mul(vs)
                && required <= bsp.vis_data.vecs.len()
            {
                (nv, vs, Some(bsp.vis_data.vecs[..required].to_vec()))
            } else if let Some(safe_rows) = bsp.vis_data.vecs.len().checked_div(vs) {
                let safe_len = safe_rows.saturating_mul(vs);
                if safe_rows > 0 && safe_len > 0 {
                    (safe_rows, vs, Some(bsp.vis_data.vecs[..safe_len].to_vec()))
                } else {
                    (0, 0, None)
                }
            } else {
                (0, 0, None)
            }
        } else {
            (0, 0, None)
        };

        // Clamp area count to `MAX_AREA_PORTALS` so corrupt/untrusted BSPs cannot OOM.
        let num_areas = leaves
            .iter()
            .filter_map(|l| usize::try_from(l.area).ok())
            .map(|a| a.saturating_add(1))
            .max()
            .unwrap_or(0)
            .min(MAX_AREA_PORTALS);

        Self {
            clipmap,
            nodes,
            leaves,
            num_clusters,
            cluster_bytes,
            vis_bytes,
            portals: AreaPortalGraph::new(num_areas),
            entity_string: entity_string.into(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Borrow the underlying static [`ClipMap`].
    #[must_use]
    pub fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    /// Look up a currently linked dynamic entity by entity number.
    #[must_use]
    pub fn linked_entity(&self, entity_num: i32) -> Option<&LinkedEntity> {
        self.entities.get(entity_num)
    }

    /// Test whether `cluster2` is visible from `cluster1` according to PVS alone.
    fn clusters_in_pvs(&self, cluster1: i32, cluster2: i32) -> bool {
        if self.vis_bytes.is_none() {
            return true;
        }
        let Some(mask) = self.cluster_pvs(cluster1) else {
            return false;
        };
        let Ok(c2) = usize::try_from(cluster2) else {
            return false;
        };
        mask.get(c2 >> 3)
            .is_some_and(|&byte| (byte & (1_u8 << (c2 & 7))) != 0)
    }
}

impl CollisionWorld for IbspCollisionWorld {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .capsule_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.clipmap.transformed_box_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_box_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.clipmap.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.clipmap.transformed_capsule_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transformed_capsule_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.clipmap.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
            true,
            true,
        )
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        self.clipmap.point_contents(point, model_idx)
    }

    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        self.clipmap
            .transformed_point_contents(point, model_idx, origin, angles_deg)
    }

    fn transformed_point_contents_with_basis(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> u32 {
        self.clipmap.transformed_point_contents_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_angles_and_basis(angles_deg, basis),
        )
    }

    fn num_inline_models(&self) -> usize {
        self.clipmap.num_models()
    }

    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.clipmap.model_bounds(model_idx)
    }

    fn entity_string(&self) -> &str {
        &self.entity_string
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return 0;
        }

        let mut index: i32 = 0;
        for _ in 0..=self.nodes.len() {
            if index < 0 {
                let leaf_idx = (!index) as usize;
                return if leaf_idx < self.leaves.len() {
                    leaf_idx
                } else {
                    0
                };
            }

            let Some(node) = self.nodes.get(index as usize) else {
                return 0;
            };
            let plane = &node.plane;
            if plane.plane_type == u8::MAX {
                return 0;
            }

            let dist = plane.signed_distance(point);
            index = if dist >= 0.0 {
                node.children[0]
            } else {
                node.children[1]
            };
        }

        0
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        let mut out = Vec::with_capacity(max_leaves.min(self.leaves.len()).min(256));
        self.box_leafnums_into(mins, maxs, max_leaves, &mut out);
        out
    }

    fn box_leafnums_into(
        &self,
        mins: Vec3,
        maxs: Vec3,
        max_leaves: usize,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        if max_leaves == 0 || self.nodes.is_empty() || self.leaves.is_empty() {
            return;
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);

        let mut stack_buf = [0_i32; 64];
        let mut stack_len = 1_usize;
        let mut overflow: Vec<i32> = Vec::new();
        let mut budget = (self.nodes.len() + self.leaves.len()).saturating_mul(2);

        while let Some(index) = overflow.pop().or_else(|| {
            if stack_len > 0 {
                stack_len -= 1;
                Some(stack_buf[stack_len])
            } else {
                None
            }
        }) {
            if budget == 0 || out.len() >= max_leaves {
                break;
            }
            budget -= 1;

            if index < 0 {
                let leaf_idx = (!index) as usize;
                if leaf_idx < self.leaves.len() {
                    out.push(leaf_idx);
                }
                continue;
            }

            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            let plane = &node.plane;
            if plane.plane_type == u8::MAX {
                continue;
            }

            let (near_dist, far_dist) = if plane.plane_type < 3 {
                let axis = plane.plane_type as usize;
                (lo[axis] - plane.dist, hi[axis] - plane.dist)
            } else {
                let pos = plane.normal.cmpge(Vec3::ZERO);
                let far = Vec3::select(pos, hi, lo);
                let near = Vec3::select(pos, lo, hi);
                (
                    plane.normal.dot(near) - plane.dist,
                    plane.normal.dot(far) - plane.dist,
                )
            };

            // Push back child first so front child is popped first (matching `CM_BoxLeafnums_r`).
            if near_dist < 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[1];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[1]);
                }
            }
            if far_dist >= 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[0];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[0]);
                }
            }
        }
    }

    fn leaf_cluster(&self, leaf_num: usize) -> i32 {
        self.leaves.get(leaf_num).map_or(-1, |leaf| leaf.cluster)
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.leaves.get(leaf_num).map_or(-1, |leaf| leaf.area)
    }

    fn num_clusters(&self) -> usize {
        self.num_clusters
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        let leaf1 = self.point_leafnum(p1);
        let leaf2 = self.point_leafnum(p2);
        let c1 = self.leaf_cluster(leaf1);
        let c2 = self.leaf_cluster(leaf2);
        if !self.clusters_in_pvs(c1, c2) {
            return false;
        }
        let area1 = self.leaf_area(leaf1);
        let area2 = self.leaf_area(leaf2);
        self.areas_connected(area1, area2)
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        let c1 = self.leaf_cluster(self.point_leafnum(p1));
        let c2 = self.leaf_cluster(self.point_leafnum(p2));
        self.clusters_in_pvs(c1, c2)
    }

    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
        let vis = self.vis_bytes.as_deref()?;
        let c = usize::try_from(cluster).ok()?;
        if c >= self.num_clusters || self.cluster_bytes == 0 {
            return None;
        }
        let start = c.checked_mul(self.cluster_bytes)?;
        let end = start.checked_add(self.cluster_bytes)?;
        vis.get(start..end)
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        self.portals.adjust_area_portal_state(area1, area2, open);
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.portals.areas_connected(area1, area2)
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        self.portals.write_area_bits(area, out)
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.entities.link(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.entities.unlink(entity_num);
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        let mut out = Vec::new();
        self.entities_in_box_into(mins, maxs, &mut out, max_count);
        out
    }

    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        self.entities.query_box_into(mins, maxs, out, max_count);
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        trace_world_and_linked_entities(
            self,
            &self.entities,
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        point_contents_world_and_linked_entities(self, &self.entities, point, pass_entity_num)
    }
}

impl PmoveWorld for IbspCollisionWorld {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.clipmap.point_contents(point, 0)
    }
}
