//! IBSP v47 [`CollisionWorld`] implementation ([`IbspCollisionWorld`]).

use etgold_bsp::{BspMap, BspPlane};
use glam::Vec3;

use super::entity_index::LinkedEntityIndex;
use super::trait_def::{CollisionWorld, LinkedEntity, MAX_AREA_PORTALS, MAX_MAP_AREA_BYTES};
use crate::clipmap::{ClipMap, TraceResult};
use crate::contents::ENTITYNUM_NONE;
use crate::pmove::PmoveWorld;

/// Internal BSP node for leaf and box-leaf traversal.
#[derive(Debug, Clone, Copy)]
struct VisNode {
    plane_num: Option<usize>,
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
    planes: Vec<BspPlane>,
    nodes: Vec<VisNode>,
    leaves: Vec<VisLeaf>,
    num_clusters: usize,
    cluster_bytes: usize,
    vis_bytes: Option<Vec<u8>>,
    num_areas: usize,
    area_portals: Vec<i32>,
    area_flood_num: Vec<i32>,
    entity_string: String,
    entities: LinkedEntityIndex,
}

impl IbspCollisionWorld {
    /// Construct an empty [`IbspCollisionWorld`] with no geometry, leaves, PVS, or entities.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            clipmap: ClipMap::empty(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            num_clusters: 0,
            cluster_bytes: 0,
            vis_bytes: None,
            num_areas: 0,
            area_portals: Vec::new(),
            area_flood_num: Vec::new(),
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
        let planes = bsp.planes.clone();
        let nodes = bsp
            .nodes
            .iter()
            .map(|n| VisNode {
                plane_num: usize::try_from(n.plane).ok(),
                children: n.children,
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

        let mut world = Self {
            clipmap,
            planes,
            nodes,
            leaves,
            num_clusters,
            cluster_bytes,
            vis_bytes,
            num_areas,
            area_portals: vec![0; num_areas * num_areas],
            area_flood_num: vec![0; num_areas],
            entity_string: entity_string.into(),
            entities: LinkedEntityIndex::new(),
        };
        world.flood_area_connections();
        world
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

    /// Recompute connected area component IDs via iterative flood fill (`CM_FloodAreaConnections`).
    fn flood_area_connections(&mut self) {
        self.area_flood_num.fill(0);
        let mut flood_num = 0_i32;
        let mut stack: Vec<usize> = Vec::with_capacity(self.num_areas.min(64));

        for start in 0..self.num_areas {
            if self.area_flood_num[start] != 0 {
                continue;
            }
            flood_num += 1;
            self.area_flood_num[start] = flood_num;
            stack.clear();
            stack.push(start);

            while let Some(area) = stack.pop() {
                let row_start = area * self.num_areas;
                let row = &self.area_portals[row_start..row_start + self.num_areas];
                for (neighbor, &portal_count) in row.iter().enumerate() {
                    if portal_count > 0 && self.area_flood_num[neighbor] == 0 {
                        self.area_flood_num[neighbor] = flood_num;
                        stack.push(neighbor);
                    }
                }
            }
        }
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
            let Some(plane) = node.plane_num.and_then(|p| self.planes.get(p)) else {
                return 0;
            };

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
        if max_leaves == 0 || self.nodes.is_empty() || self.leaves.is_empty() {
            return Vec::new();
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let mut out = Vec::with_capacity(max_leaves.min(self.leaves.len()).min(256));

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
            let Some(plane) = node.plane_num.and_then(|p| self.planes.get(p)) else {
                continue;
            };

            let pos = plane.normal.cmpge(Vec3::ZERO);
            let far = Vec3::select(pos, hi, lo);
            let near = Vec3::select(pos, lo, hi);

            // Push back child first so front child is popped first (matching `CM_BoxLeafnums_r`).
            if plane.signed_distance(near) < 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[1];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[1]);
                }
            }
            if plane.signed_distance(far) >= 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[0];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[0]);
                }
            }
        }

        out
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
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas || a1 == a2 {
            return;
        }

        let idx12 = a1 * self.num_areas + a2;
        let idx21 = a2 * self.num_areas + a1;
        if open {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_add(1);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_add(1);
        } else {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_sub(1).max(0);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_sub(1).max(0);
        }
        self.flood_area_connections();
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return false;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas {
            return false;
        }
        self.area_flood_num[a1] == self.area_flood_num[a2]
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        let bytes = self
            .num_areas
            .div_ceil(8)
            .min(MAX_MAP_AREA_BYTES)
            .min(out.len());
        if bytes == 0 {
            return 0;
        }

        let Ok(area_idx) = usize::try_from(area) else {
            out[..bytes].fill(0x00);
            return bytes;
        };
        if area_idx >= self.num_areas {
            out[..bytes].fill(0x00);
            return bytes;
        }

        // Inverted id Tech 3 `areamask`: bit `i` is `1` when NOT connected, `0` when visible.
        out[..bytes].fill(0xFF);
        let flood_num = self.area_flood_num[area_idx];
        let max_area = (bytes * 8).min(self.num_areas);
        for (i, &other_flood) in self.area_flood_num[..max_area].iter().enumerate() {
            if other_flood == flood_num {
                out[i >> 3] &= !(1_u8 << (i & 7));
            }
        }
        bytes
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
        let mut best = if capsule {
            self.clipmap
                .capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.clipmap
                .box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || best.fraction == 0.0 || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        let pass_owner_num = if pass_entity_num != ENTITYNUM_NONE {
            self.entities
                .get(pass_entity_num)
                .map_or(ENTITYNUM_NONE, |e| e.owner_num)
        } else {
            ENTITYNUM_NONE
        };

        // Conservative world-space sweep AABB enclosing the traced box/capsule plus padding.
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z))
            + Vec3::splat(2.0);
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext;
        let trace_maxs = start_c.max(end_c) + half_ext;

        self.entities
            .for_each_in_sweep(start_c, end_c, half_ext, best.fraction, |ent| {
                if (ent.contents & content_mask) == 0 {
                    return best.fraction;
                }
                if pass_entity_num != ENTITYNUM_NONE {
                    if ent.entity_num == pass_entity_num || ent.owner_num == pass_entity_num {
                        return best.fraction;
                    }
                    if pass_owner_num != ENTITYNUM_NONE
                        && (ent.entity_num == pass_owner_num || ent.owner_num == pass_owner_num)
                    {
                        return best.fraction;
                    }
                }

                if trace_maxs.x < ent.abs_mins.x
                    || trace_mins.x > ent.abs_maxs.x
                    || trace_maxs.y < ent.abs_mins.y
                    || trace_mins.y > ent.abs_maxs.y
                    || trace_maxs.z < ent.abs_mins.z
                    || trace_mins.z > ent.abs_maxs.z
                {
                    return best.fraction;
                }

                let mut candidate = if let Some(model_idx) = ent.inline_model {
                    // When an inline bmodel's `contents` was overridden by game logic (e.g.
                    // `CONTENTS_TRIGGER` on a `textures/common/trigger` brush whose BSP shader
                    // only has `CONTENTS_SOLID | CONTENTS_TRANSLUCENT`), trace with `u32::MAX`
                    // after the entity-level `(ent.contents & content_mask)` gate.
                    let bmodel_mask = if ent.contents == u32::MAX {
                        content_mask
                    } else {
                        u32::MAX
                    };
                    let mut tr = if capsule {
                        self.clipmap.transformed_capsule_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            bmodel_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    } else {
                        self.clipmap.transformed_box_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            bmodel_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    };
                    if ent.contents != u32::MAX && (tr.fraction < 1.0 || tr.all_solid) {
                        tr.contents = ent.contents;
                    }
                    tr
                } else if capsule {
                    ClipMap::trace_temp_box_capsule(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                } else {
                    ClipMap::trace_temp_box(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                };

                if candidate.all_solid {
                    candidate.start_solid = true;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    return -1.0;
                }
                if candidate.start_solid {
                    best.start_solid = true;
                }
                if candidate.fraction < best.fraction {
                    let old_start_solid = best.start_solid;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    best.start_solid |= old_start_solid;
                }
                best.fraction
            });

        best
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() {
            return contents;
        }

        self.entities.for_each_at_point(point, |ent| {
            if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
                return;
            }
            if let Some(model_idx) = ent.inline_model {
                contents |= self.clipmap.transformed_point_contents(
                    point,
                    model_idx,
                    ent.origin,
                    ent.angles_deg,
                );
            } else if ent.contents != 0 {
                let wmin = ent.origin + ent.mins;
                let wmax = ent.origin + ent.maxs;
                if point.x >= wmin.x
                    && point.x <= wmax.x
                    && point.y >= wmin.y
                    && point.y <= wmax.y
                    && point.z >= wmin.z
                    && point.z <= wmax.z
                {
                    contents |= ent.contents;
                }
            }
        });

        contents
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
