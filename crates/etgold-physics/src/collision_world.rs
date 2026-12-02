//! Server-side and generic collision world abstraction ([`CollisionWorld`]) plus the IBSP v47
//! implementation ([`IbspCollisionWorld`]).
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

use std::collections::BTreeMap;

use etgold_bsp::{BspMap, BspPlane};
use glam::Vec3;

use crate::clipmap::{ClipMap, TraceResult};
use crate::contents::ENTITYNUM_NONE;
use crate::pmove::PmoveWorld;

/// Maximum byte length of the area visibility bitmask (`MAX_MAP_AREA_BYTES` in id Tech 3).
pub const MAX_MAP_AREA_BYTES: usize = 32;

/// Maximum number of distinct BSP areas supported for area-portal flood fill
/// (`MAX_MAP_AREA_BYTES * 8 = 256`).
pub const MAX_AREA_PORTALS: usize = 256;

/// Dynamic entity collider registered in a [`CollisionWorld`] (`svEntity_t` / `entityShared_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkedEntity {
    /// Entity slot number (`0..MAX_GENTITIES`).
    pub entity_num: i32,
    /// Current world-space origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Current Euler angles `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Local bounding box minimum relative to `origin`.
    pub mins: Vec3,
    /// Local bounding box maximum relative to `origin`.
    pub maxs: Vec3,
    /// Conservative world-space AABB minimum (`r.absmin`).
    pub abs_mins: Vec3,
    /// Conservative world-space AABB maximum (`r.absmax`).
    pub abs_maxs: Vec3,
    /// Combined `CONTENTS_*` flags for this entity (`r.contents`).
    pub contents: u32,
    /// Inline BSP brush submodel index (`*1`, `*2`, ...), or `None` for an axial temp box.
    pub inline_model: Option<usize>,
    /// Owning entity number for projectile/owner trace filtering, or [`ENTITYNUM_NONE`].
    pub owner_num: i32,
    /// Whether this entity is currently linked into spatial queries.
    pub linked: bool,
}

impl LinkedEntity {
    /// Construct a linked entity and compute conservative world-space bounds (`abs_mins`,
    /// `abs_maxs`) from `origin`, `angles_deg`, `mins`, and `maxs`.
    ///
    /// Matches id Tech 3 `SV_LinkEntity`: expands to the bounding-sphere radius
    /// (`RadiusFromBounds`) when `angles_deg` is non-zero, and adds a `1.0`-unit pad on all sides
    /// so epsilon-clipped traces never miss an adjacent entity.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn with_world_bounds(
        entity_num: i32,
        origin: Vec3,
        angles_deg: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
        inline_model: Option<usize>,
        owner_num: i32,
    ) -> Self {
        let (abs_mins, abs_maxs) = compute_world_bounds(origin, angles_deg, mins, maxs);
        Self {
            entity_num,
            origin,
            angles_deg,
            mins,
            maxs,
            abs_mins,
            abs_maxs,
            contents,
            inline_model,
            owner_num,
            linked: true,
        }
    }
}

/// Compute conservative world-space AABB `(abs_mins, abs_maxs)` matching `SV_LinkEntity`.
fn compute_world_bounds(origin: Vec3, angles_deg: Vec3, mins: Vec3, maxs: Vec3) -> (Vec3, Vec3) {
    let lo = mins.min(maxs);
    let hi = mins.max(maxs);
    let (base_min, base_max) = if angles_deg != Vec3::ZERO {
        let radius = lo.abs().max(hi.abs()).length();
        let ext = Vec3::splat(radius);
        (origin - ext, origin + ext)
    } else {
        (origin + lo, origin + hi)
    };
    (base_min - Vec3::ONE, base_max + Vec3::ONE)
}

/// Abstract collision, visibility (PVS), area-portal, and linked-entity spatial query world
/// matching the id Tech 3 / W:ET `CM_*` and `SV_*` collision surface.
pub trait CollisionWorld: Send + Sync {
    /// Sweep an axial bounding box `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn, `1..` = inline brush submodels) filtering by `content_mask`.
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep the upright capsule fitted to `[mins, maxs]` from `start` to `end` against
    /// `model_idx` filtering by `content_mask`.
    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated model.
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
    ) -> TraceResult;

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated model.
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
    ) -> TraceResult;

    /// Return the combined `CONTENTS_*` flags at `point` inside `model_idx`.
    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32;

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model.
    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32;

    /// Total number of BSP models (`*0` worldspawn plus `*1`, `*2`, ... inline submodels).
    fn num_inline_models(&self) -> usize;

    /// Local-space AABB `(mins, maxs)` for `model_idx`, if present.
    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)>;

    /// Raw BSP entity definition text (Lump 0).
    fn entity_string(&self) -> &str;

    /// BSP leaf index containing `point` (`CM_PointLeafnum`).
    fn point_leafnum(&self, point: Vec3) -> usize;

    /// BSP leaf indices overlapped by `[mins, maxs]`, capped at `max_leaves` (`CM_BoxLeafnums`).
    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize>;

    /// PVS visibility cluster index for `leaf_num`, or `-1` if solid / out of bounds.
    fn leaf_cluster(&self, leaf_num: usize) -> i32;

    /// Area-portal area index for `leaf_num`, or `-1` if unassigned / out of bounds.
    fn leaf_area(&self, leaf_num: usize) -> i32;

    /// Number of PVS clusters stored in the map (`0` when unvised).
    fn num_clusters(&self) -> usize;

    /// Returns `true` if `p2` is potentially visible from `p1`, respecting both PVS and open
    /// area portals (`SV_inPVS`).
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Returns `true` if `p2` is potentially visible from `p1` according to PVS alone, ignoring
    /// closed area portals (`SV_inPVSIgnorePortals`).
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Raw PVS bitvector slice for `cluster`, or `None` if unvised or out of bounds.
    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]>;

    /// Open or close an area portal connecting `area1` and `area2` (reference-counted) and
    /// recompute connected area components (`CM_AdjustAreaPortalState`).
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool);

    /// Returns `true` if `area1` and `area2` are valid and currently connected through open
    /// area portals (`CM_AreasConnected`).
    fn areas_connected(&self, area1: i32, area2: i32) -> bool;

    /// Write the area visibility bitmask for `area` into `out` and return the number of bytes
    /// written (`<= MAX_MAP_AREA_BYTES`).
    ///
    /// Uses the inverted id Tech 3 wire `areamask` convention: bit `i` is `0` when area `i` is
    /// connected (visible) and `1` when area `i` is NOT connected (occluded). Negative or
    /// out-of-range `area` values fill the output with `0x00` (all areas visible).
    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize;

    /// Insert or update a dynamic entity in the spatial query table (`SV_LinkEntity`).
    fn link_entity(&mut self, entity: LinkedEntity);

    /// Remove a dynamic entity from the spatial query table (`SV_UnlinkEntity`).
    fn unlink_entity(&mut self, entity_num: i32);

    /// Return entity numbers (in deterministic ascending order) whose `abs_mins..=abs_maxs`
    /// overlap `[mins, maxs]`, capped at `max_count` (`SV_AreaEntities`).
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32>;

    /// Sweep a box or capsule against the static world (`*0`) and all matching linked entities,
    /// honoring `pass_entity_num` and `owner_num` exclusions (`SV_Trace`).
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
    ) -> TraceResult;

    /// Return combined `CONTENTS_*` flags at `point` from the static world and all linked
    /// entities except `pass_entity_num` (`SV_PointContents`).
    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32;
}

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
    entities: BTreeMap<i32, LinkedEntity>,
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
            entities: BTreeMap::new(),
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
            } else if vs > 0 {
                let safe_rows = bsp.vis_data.vecs.len() / vs;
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
            entities: BTreeMap::new(),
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
        self.entities.get(&entity_num)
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

    fn link_entity(&mut self, mut entity: LinkedEntity) {
        entity.linked = true;
        self.entities.insert(entity.entity_num, entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.entities.remove(&entity_num);
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        if max_count == 0 || self.entities.is_empty() {
            return Vec::new();
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let mut out = Vec::with_capacity(max_count.min(self.entities.len()));

        for ent in self.entities.values() {
            if !ent.linked {
                continue;
            }
            if ent.abs_mins.x > hi.x
                || ent.abs_mins.y > hi.y
                || ent.abs_mins.z > hi.z
                || ent.abs_maxs.x < lo.x
                || ent.abs_maxs.y < lo.y
                || ent.abs_maxs.z < lo.z
            {
                continue;
            }
            out.push(ent.entity_num);
            if out.len() >= max_count {
                break;
            }
        }

        out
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
                .get(&pass_entity_num)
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
            .max(Vec3::new(radius, radius, sym_maxs.z));
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext - Vec3::splat(2.0);
        let trace_maxs = start_c.max(end_c) + half_ext + Vec3::splat(2.0);

        for ent in self.entities.values() {
            if !ent.linked || (ent.contents & content_mask) == 0 {
                continue;
            }
            if pass_entity_num != ENTITYNUM_NONE {
                if ent.entity_num == pass_entity_num || ent.owner_num == pass_entity_num {
                    continue;
                }
                if pass_owner_num != ENTITYNUM_NONE
                    && (ent.entity_num == pass_owner_num || ent.owner_num == pass_owner_num)
                {
                    continue;
                }
            }

            if trace_maxs.x < ent.abs_mins.x
                || trace_mins.x > ent.abs_maxs.x
                || trace_maxs.y < ent.abs_mins.y
                || trace_mins.y > ent.abs_maxs.y
                || trace_maxs.z < ent.abs_mins.z
                || trace_mins.z > ent.abs_maxs.z
            {
                continue;
            }

            let mut candidate = if let Some(model_idx) = ent.inline_model {
                if capsule {
                    self.clipmap.transformed_capsule_trace(
                        start,
                        end,
                        mins,
                        maxs,
                        model_idx,
                        content_mask,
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
                        content_mask,
                        ent.origin,
                        ent.angles_deg,
                    )
                }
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
                return candidate;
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
        }

        best
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() {
            return contents;
        }

        for ent in self.entities.values() {
            if !ent.linked {
                continue;
            }
            if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
                continue;
            }
            if point.x < ent.abs_mins.x
                || point.x > ent.abs_maxs.x
                || point.y < ent.abs_mins.y
                || point.y > ent.abs_maxs.y
                || point.z < ent.abs_mins.z
                || point.z > ent.abs_maxs.z
            {
                continue;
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
        }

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

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel,
        BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use glam::Vec3;

    use super::{
        CollisionWorld, IbspCollisionWorld, LinkedEntity, MAX_AREA_PORTALS, MAX_MAP_AREA_BYTES,
    };
    use crate::contents::{
        CONTENTS_BODY, CONTENTS_SOLID, CONTENTS_WATER, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SHOT,
        MASK_SOLID,
    };
    use crate::pmove::PmoveWorld;

    fn make_axial_box_brush(
        planes: &mut Vec<BspPlane>,
        brush_sides: &mut Vec<BspBrushSide>,
        brushes: &mut Vec<BspBrush>,
        mins: Vec3,
        maxs: Vec3,
        shader_num: i32,
    ) -> i32 {
        let first_side = brush_sides.len() as i32;
        let faces = [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ];
        for (normal, dist) in faces {
            let plane_num = planes.len() as i32;
            planes.push(BspPlane { normal, dist });
            brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = brushes.len() as i32;
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        brush_idx
    }

    /// Build a synthetic 3-leaf BSP split by `x = 0` and `x = 100`:
    /// - Leaf 0 (`x < 0`): cluster 0, area 0
    /// - Leaf 1 (`0 <= x < 100`): cluster 1, area 1
    /// - Leaf 2 (`x >= 100`): cluster 2, area 2
    ///
    /// Includes a solid world floor brush (`z in [-64, 0]`) and inline model `*1` (`[-16, -8, -8]`
    /// to `[16, 8, 8]`, solid) plus inline model `*2` (`[-10, -10, -10]` to `[10, 10, 10]`, water).
    fn make_three_area_bsp(vis_data: BspVisData) -> BspMap {
        let shaders = vec![
            BspShader {
                name: "textures/test/solid".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            },
            BspShader {
                name: "textures/test/water".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_WATER as i32,
            },
        ];

        // Plane 0: x = 0, Plane 1: x = 100
        let mut planes = vec![
            BspPlane {
                normal: Vec3::X,
                dist: 0.0,
            },
            BspPlane {
                normal: Vec3::X,
                dist: 100.0,
            },
        ];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();

        // World brush 0: solid floor z in [-64, 0].
        let floor_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            Vec3::new(-512.0, -512.0, -64.0),
            Vec3::new(512.0, 512.0, 0.0),
            0,
        );

        // Inline model *1: asymmetric box (32x16x16) to make 90-degree rotation observable.
        let door_mins = Vec3::new(-16.0, -8.0, -8.0);
        let door_maxs = Vec3::new(16.0, 8.0, 8.0);
        let door_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            door_mins,
            door_maxs,
            0,
        );

        // Inline model *2: water volume.
        let water_mins = Vec3::new(-10.0, -10.0, -10.0);
        let water_maxs = Vec3::new(10.0, 10.0, 10.0);
        let water_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            water_mins,
            water_maxs,
            1,
        );

        // Node 0: x >= 0 -> Node 1, x < 0 -> Leaf 0 (!0 = -1)
        // Node 1: x >= 100 -> Leaf 2 (!2 = -3), x < 100 -> Leaf 1 (!1 = -2)
        let nodes = vec![
            BspNode {
                plane: 0,
                children: [1, -1],
                mins: [-512, -512, -512],
                maxs: [512, 512, 512],
            },
            BspNode {
                plane: 1,
                children: [-3, -2],
                mins: [0, -512, -512],
                maxs: [512, 512, 512],
            },
        ];

        let leaf_brushes = vec![floor_brush];
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-512, -512, -512],
                maxs: [0, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 1,
                area: 1,
                mins: [0, -512, -512],
                maxs: [100, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 2,
                area: 2,
                mins: [100, -512, -512],
                maxs: [512, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ];

        let models = vec![
            BspModel {
                mins: Vec3::new(-512.0, -512.0, -64.0),
                maxs: Vec3::new(512.0, 512.0, 512.0),
                first_face: 0,
                num_faces: 0,
                first_brush: floor_brush,
                num_brushes: 1,
            },
            BspModel {
                mins: door_mins,
                maxs: door_maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: door_brush,
                num_brushes: 1,
            },
            BspModel {
                mins: water_mins,
                maxs: water_maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: water_brush,
                num_brushes: 1,
            },
        ];

        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders,
            planes,
            nodes,
            leaves,
            leaf_faces: Vec::new(),
            leaf_brushes,
            models,
            brushes,
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data,
        }
    }

    #[test]
    fn empty_world_is_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<IbspCollisionWorld>();

        let mut world = IbspCollisionWorld::empty();
        let dyn_world: &dyn CollisionWorld = &world;
        assert_eq!(dyn_world.entity_string(), "");
        assert_eq!(dyn_world.num_inline_models(), 0);
        assert_eq!(dyn_world.inline_model_bounds(0), None);
        assert_eq!(dyn_world.point_leafnum(Vec3::ZERO), 0);
        assert!(
            dyn_world
                .box_leafnums(Vec3::splat(-10.0), Vec3::splat(10.0), 16)
                .is_empty()
        );
        assert_eq!(dyn_world.leaf_cluster(0), -1);
        assert_eq!(dyn_world.leaf_area(0), -1);
        assert_eq!(dyn_world.num_clusters(), 0);
        assert_eq!(dyn_world.cluster_pvs(0), None);
        assert_eq!(dyn_world.cluster_pvs(-1), None);
        assert!(!dyn_world.areas_connected(0, 0));
        assert!(!dyn_world.areas_connected(-1, -1));
        assert!(!dyn_world.in_pvs(Vec3::ZERO, Vec3::X));
        assert!(dyn_world.in_pvs_ignore_portals(Vec3::ZERO, Vec3::X));

        let mut area_bits = [0xAA_u8; MAX_MAP_AREA_BYTES];
        assert_eq!(dyn_world.write_area_bits(0, &mut area_bits), 0);

        let tr = dyn_world.box_trace(
            Vec3::ZERO,
            Vec3::X * 64.0,
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(tr.fraction, 1.0);
        assert_eq!(tr.entity_num, ENTITYNUM_NONE);
        assert_eq!(dyn_world.point_contents(Vec3::ZERO, 0), 0);
        assert_eq!(
            dyn_world.point_contents_world_and_entities(Vec3::ZERO, ENTITYNUM_NONE),
            0
        );
        assert!(
            dyn_world
                .entities_in_box(Vec3::splat(-100.0), Vec3::splat(100.0), usize::MAX)
                .is_empty()
        );

        // Mutating area portals on an empty world must be a safe no-op.
        world.adjust_area_portal_state(0, 1, true);
        world.adjust_area_portal_state(-1, 2, false);
        world.adjust_area_portal_state(0, MAX_AREA_PORTALS as i32, true);
    }

    #[test]
    fn entity_linking_box_query_and_traces_with_owner_filtering() {
        let bsp = make_three_area_bsp(BspVisData::default());
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "{\"classname\" \"worldspawn\"}");
        assert_eq!(world.entity_string(), "{\"classname\" \"worldspawn\"}");

        let player1 = LinkedEntity::with_world_bounds(
            1,
            Vec3::new(0.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        let player2 = LinkedEntity::with_world_bounds(
            2,
            Vec3::new(120.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        let rocket_a = LinkedEntity::with_world_bounds(
            10,
            Vec3::new(60.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            CONTENTS_BODY,
            None,
            1, // owned by player 1
        );
        let rocket_b = LinkedEntity::with_world_bounds(
            11,
            Vec3::new(90.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            CONTENTS_BODY,
            None,
            1, // also owned by player 1
        );

        world.link_entity(player2);
        world.link_entity(rocket_b);
        world.link_entity(player1);
        world.link_entity(rocket_a);
        assert_eq!(world.linked_entity(1), Some(&player1));

        // `entities_in_box` returns deterministic ascending order and respects `max_count`.
        let q_min = Vec3::new(-50.0, -50.0, 0.0);
        let q_max = Vec3::new(200.0, 50.0, 90.0);
        assert_eq!(world.entities_in_box(q_min, q_max, 16), vec![1, 2, 10, 11]);
        assert_eq!(world.entities_in_box(q_min, q_max, 2), vec![1, 2]);

        // Unfiltered box trace from x = -50 to x = 200 hits player 1 first.
        let hit_p1 = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SHOT,
            false,
        );
        assert_eq!(hit_p1.entity_num, 1);
        assert!(hit_p1.fraction < 1.0);

        // Pass player 1 -> skips player 1 and both rockets owned by player 1, hitting player 2.
        for capsule in [false, true] {
            let hit_p2 = world.trace_world_and_entities(
                Vec3::new(-50.0, 0.0, 32.0),
                Vec3::new(200.0, 0.0, 32.0),
                Vec3::splat(-4.0),
                Vec3::splat(4.0),
                1,
                MASK_SHOT,
                capsule,
            );
            assert_eq!(hit_p2.entity_num, 2);
            assert!(hit_p2.fraction < 1.0);
        }

        // Pass rocket_a (owner = 1) -> skips rocket_a, player 1, and sibling rocket_b.
        let rocket_tr = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::splat(-2.0),
            Vec3::splat(2.0),
            10,
            MASK_SHOT,
            true,
        );
        assert_eq!(rocket_tr.entity_num, 2);

        // Unlinking player 2 lets the trace pass straight through to the end.
        world.unlink_entity(2);
        assert_eq!(world.linked_entity(2), None);
        let clear = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            1,
            MASK_SHOT,
            false,
        );
        assert_eq!(clear.fraction, 1.0);
        assert_eq!(clear.entity_num, ENTITYNUM_NONE);

        // Point contents includes linked temp-box entities unless excluded by `pass_entity_num`.
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), ENTITYNUM_NONE),
            CONTENTS_BODY
        );
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), 1),
            0
        );
        // World floor solid check + PmoveWorld delegation.
        let floor_hit = PmoveWorld::trace(
            &world,
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(0.0, 0.0, -32.0),
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            MASK_SOLID,
        );
        assert_eq!(floor_hit.entity_num, ENTITYNUM_WORLD);
        assert!(floor_hit.fraction < 1.0);
        assert_eq!(
            PmoveWorld::point_contents(&world, Vec3::new(0.0, 0.0, -10.0)),
            CONTENTS_SOLID
        );
    }

    #[test]
    fn area_portals_pvs_and_write_area_bits() {
        // 3 clusters, 1 byte per row:
        // cluster 0 sees {0, 1} (NOT 2)
        // cluster 1 sees {0, 1, 2}
        // cluster 2 sees {1, 2} (NOT 0)
        let vis = BspVisData {
            num_vecs: 3,
            vec_size: 1,
            vecs: vec![0b0000_0011, 0b0000_0111, 0b0000_0110],
        };
        let bsp = make_three_area_bsp(vis);
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

        let p_area0 = Vec3::new(-50.0, 0.0, 32.0);
        let p_area1 = Vec3::new(50.0, 0.0, 32.0);
        let p_area2 = Vec3::new(150.0, 0.0, 32.0);

        assert_eq!(world.num_clusters(), 3);
        assert_eq!(world.point_leafnum(p_area0), 0);
        assert_eq!(world.point_leafnum(p_area1), 1);
        assert_eq!(world.point_leafnum(p_area2), 2);
        assert_eq!(world.leaf_cluster(0), 0);
        assert_eq!(world.leaf_area(0), 0);
        assert_eq!(world.leaf_cluster(2), 2);
        assert_eq!(world.leaf_area(2), 2);
        assert_eq!(world.cluster_pvs(0), Some(&[0b0000_0011_u8][..]));
        assert_eq!(world.cluster_pvs(3), None);

        let leaves = world.box_leafnums(
            Vec3::new(-10.0, -10.0, 0.0),
            Vec3::new(120.0, 10.0, 64.0),
            16,
        );
        assert_eq!(leaves.len(), 3);
        assert!(leaves.contains(&0) && leaves.contains(&1) && leaves.contains(&2));

        // Initially all portals are closed: each area is connected only to itself.
        assert!(world.areas_connected(0, 0));
        assert!(!world.areas_connected(0, 1));
        assert!(!world.areas_connected(1, 2));
        assert!(!world.in_pvs(p_area0, p_area1));
        assert!(world.in_pvs_ignore_portals(p_area0, p_area1));
        assert!(!world.in_pvs_ignore_portals(p_area0, p_area2));

        // `write_area_bits`: bit i is 0 when connected (visible), 1 when occluded.
        let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0110); // area 0 visible; areas 1 & 2 occluded.

        // Open portal (0, 1) twice (reference counted).
        world.adjust_area_portal_state(0, 1, true);
        world.adjust_area_portal_state(0, 1, true);
        assert!(world.areas_connected(0, 1));
        assert!(world.in_pvs(p_area0, p_area1));
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0100); // areas 0 & 1 visible; area 2 occluded.

        // Open portal (1, 2) -> transitive area connection 0 <-> 1 <-> 2,
        // yet `in_pvs(p_area0, p_area2)` remains false because cluster 2 is not in cluster 0's PVS.
        world.adjust_area_portal_state(1, 2, true);
        assert!(world.areas_connected(0, 2));
        assert!(!world.in_pvs(p_area0, p_area2));
        assert!(world.in_pvs(p_area1, p_area2));
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0000);

        // Close portal (0, 1) once -> still open due to reference count 2 -> 1.
        world.adjust_area_portal_state(0, 1, false);
        assert!(world.areas_connected(0, 1));

        // Second close drops refcount to 0 -> disconnected; extra close saturates safely.
        world.adjust_area_portal_state(0, 1, false);
        world.adjust_area_portal_state(0, 1, false);
        assert!(!world.areas_connected(0, 1));
        assert!(!world.areas_connected(0, 2));
        assert!(!world.in_pvs(p_area0, p_area1));
        assert!(world.in_pvs_ignore_portals(p_area0, p_area1));

        // Negative area writes all-zeroes (all visible).
        assert_eq!(world.write_area_bits(-1, &mut bits), 1);
        assert_eq!(bits[0], 0x00);
    }

    #[test]
    fn inline_models_and_transformed_queries() {
        let bsp = make_three_area_bsp(BspVisData::default());
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

        assert_eq!(world.num_inline_models(), 3);
        let (mins, maxs) = world.inline_model_bounds(1).expect("inline model *1");
        assert_eq!(mins, Vec3::new(-16.0, -8.0, -8.0));
        assert_eq!(maxs, Vec3::new(16.0, 8.0, 8.0));
        assert_eq!(world.inline_model_bounds(99), None);

        // Rotate inline model *1 by 90 deg yaw at origin (200, 0, 40):
        // local X [-16, 16] maps to world Y [-16, 16]; local Y [-8, 8] maps to world X [-8, 8].
        let origin = Vec3::new(200.0, 0.0, 40.0);
        let angles = Vec3::new(0.0, 90.0, 0.0);

        // Point at (200, 12, 40) is inside the rotated box (outside if unrotated).
        assert_eq!(
            world.transformed_point_contents(Vec3::new(200.0, 12.0, 40.0), 1, origin, angles),
            CONTENTS_SOLID
        );
        assert_eq!(
            world.transformed_point_contents(Vec3::new(212.0, 0.0, 40.0), 1, origin, angles),
            0
        );

        // Transformed box & capsule traces along +X hit the rotated face at x = 192 (origin.x - 8).
        let box_hit = world.transformed_box_trace(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::ZERO,
            Vec3::ZERO,
            1,
            MASK_SOLID,
            origin,
            angles,
        );
        assert!(box_hit.fraction < 1.0);
        assert!((box_hit.end_pos.x - 192.0).abs() < 0.25);

        let cap_hit = world.transformed_capsule_trace(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::new(-4.0, -4.0, -8.0),
            Vec3::new(4.0, 4.0, 8.0),
            1,
            MASK_SOLID,
            origin,
            angles,
        );
        assert!(cap_hit.fraction < 1.0);
        assert!((cap_hit.end_pos.x - 188.0).abs() < 0.25);

        // Link the rotated inline model and verify `with_world_bounds` + `trace_world_and_entities`.
        let door = LinkedEntity::with_world_bounds(
            42,
            origin,
            angles,
            mins,
            maxs,
            CONTENTS_SOLID,
            Some(1),
            ENTITYNUM_NONE,
        );
        let radius = mins.abs().max(maxs.abs()).length();
        assert!((door.abs_maxs.x - (origin.x + radius + 1.0)).abs() < 1e-4);
        assert!((door.abs_mins.x - (origin.x - radius - 1.0)).abs() < 1e-4);

        world.link_entity(door);
        let ent_hit = world.trace_world_and_entities(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        assert_eq!(ent_hit.entity_num, 42);
        assert!((ent_hit.end_pos.x - 192.0).abs() < 0.25);

        // Linked water inline model *2 contributes to `point_contents_world_and_entities`.
        let (wmins, wmaxs) = world.inline_model_bounds(2).expect("inline model *2");
        let water_ent = LinkedEntity::with_world_bounds(
            43,
            Vec3::new(-200.0, 0.0, 40.0),
            Vec3::ZERO,
            wmins,
            wmaxs,
            CONTENTS_WATER,
            Some(2),
            ENTITYNUM_NONE,
        );
        world.link_entity(water_ent);
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), ENTITYNUM_NONE),
            CONTENTS_WATER
        );
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), 43),
            0
        );
    }

    #[test]
    fn corrupt_bsp_tree_and_vis_data_never_panic_or_oom() {
        let mut bsp = make_three_area_bsp(BspVisData {
            num_vecs: 100_000,
            vec_size: 16,
            vecs: vec![0xFF; 10], // truncated shorter than even 1 row
        });
        // Introduce cyclic node references and an extreme area index.
        bsp.nodes = vec![BspNode {
            plane: 0,
            children: [0, 0],
            mins: [-100, -100, -100],
            maxs: [100, 100, 100],
        }];
        bsp.leaves[0].area = i32::MAX;

        let world = IbspCollisionWorld::from_bsp(&bsp, "");
        assert_eq!(world.num_clusters(), 0);
        assert_eq!(world.cluster_pvs(0), None);
        assert_eq!(world.point_leafnum(Vec3::ZERO), 0);
        assert!(
            world
                .box_leafnums(Vec3::splat(-50.0), Vec3::splat(50.0), usize::MAX)
                .is_empty()
        );

        let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
        let written = world.write_area_bits(0, &mut bits);
        assert!(written <= MAX_MAP_AREA_BYTES);
    }
}
