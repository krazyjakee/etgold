//! Shared reference-counted area-portal connectivity graph (`AreaPortalGraph`) and linked-entity
//! sweep / point-contents queries shared by [`super::IbspCollisionWorld`] and
//! [`crate::egw_collision::EgwCollisionWorld`].

use glam::Vec3;

use super::entity_index::LinkedEntityIndex;
use super::trait_def::{CollisionWorld, MAX_AREA_PORTALS, MAX_MAP_AREA_BYTES};
use crate::clipmap::{ClipMap, TraceResult};
use crate::contents::ENTITYNUM_NONE;
use crate::vehicle::is_oriented_hull_entity;

/// Symmetric reference-counted area-portal adjacency matrix with iterative connected-component
/// flood fill (`CM_FloodAreaConnections`, `CM_AdjustAreaPortalState`, `CM_AreasConnected`,
/// `CM_WriteAreaBits`).
#[derive(Debug, Clone, Default)]
pub(crate) struct AreaPortalGraph {
    num_areas: usize,
    area_portals: Vec<i32>,
    area_flood_num: Vec<i32>,
}

impl AreaPortalGraph {
    /// Construct an empty area-portal graph with zero areas.
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    /// Construct an area-portal graph for `num_areas` (clamped to [`MAX_AREA_PORTALS`]) with all
    /// portals initially closed and connected components flooded.
    #[must_use]
    pub(crate) fn new(num_areas: usize) -> Self {
        let clamped = num_areas.min(MAX_AREA_PORTALS);
        let mut graph = Self {
            num_areas: clamped,
            area_portals: vec![0_i32; clamped * clamped],
            area_flood_num: vec![0_i32; clamped],
        };
        graph.flood_area_connections();
        graph
    }

    /// Mark an undirected portal edge `(a1, a2)` as initially open (`count = 1`) before calling
    /// [`Self::flood_area_connections`]. Out-of-range or self-loop pairs are ignored.
    pub(crate) fn set_initial_open(&mut self, a1: usize, a2: usize) {
        if a1 >= self.num_areas || a2 >= self.num_areas || a1 == a2 {
            return;
        }
        self.area_portals[a1 * self.num_areas + a2] = 1;
        self.area_portals[a2 * self.num_areas + a1] = 1;
    }

    /// Number of areas tracked by this graph.
    #[must_use]
    pub(crate) const fn num_areas(&self) -> usize {
        self.num_areas
    }

    /// Recompute connected area component IDs via iterative flood fill (`CM_FloodAreaConnections`).
    pub(crate) fn flood_area_connections(&mut self) {
        self.area_flood_num.fill(0);
        let mut flood_num = 0_i32;
        let mut stack = [0_u16; MAX_AREA_PORTALS];

        for start in 0..self.num_areas {
            if self.area_flood_num[start] != 0 {
                continue;
            }
            flood_num += 1;
            self.area_flood_num[start] = flood_num;
            stack[0] = start as u16;
            let mut stack_len = 1_usize;

            while stack_len > 0 {
                stack_len -= 1;
                let area = usize::from(stack[stack_len]);
                let row_start = area * self.num_areas;
                let row = &self.area_portals[row_start..row_start + self.num_areas];
                for (neighbor, &portal_count) in row.iter().enumerate() {
                    if portal_count > 0 && self.area_flood_num[neighbor] == 0 {
                        self.area_flood_num[neighbor] = flood_num;
                        stack[stack_len] = neighbor as u16;
                        stack_len += 1;
                    }
                }
            }
        }
    }

    /// Open (`open = true`) or close (`open = false`) a reference-counted portal between `area1`
    /// and `area2`, recomputing connected area components only when open/closed state toggles.
    pub(crate) fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas || a1 == a2 {
            return;
        }

        let idx12 = a1 * self.num_areas + a2;
        let idx21 = a2 * self.num_areas + a1;
        let was_open = self.area_portals[idx12] > 0;
        if open {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_add(1);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_add(1);
        } else {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_sub(1).max(0);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_sub(1).max(0);
        }
        let is_open = self.area_portals[idx12] > 0;
        if was_open != is_open {
            self.flood_area_connections();
        }
    }

    /// Returns `true` when `area1` and `area2` belong to the same open portal component.
    #[must_use]
    pub(crate) fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return false;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas {
            return false;
        }
        self.area_flood_num[a1] == self.area_flood_num[a2]
    }

    /// Write the inverted id Tech 3 `areamask` (`1` = NOT connected, `0` = visible) for `area`.
    pub(crate) fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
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
}

/// Sweep against static world geometry (`model_idx = 0`) followed by every linked entity in
/// `entities`, supporting inline bmodels (with game-overridden entity contents), oriented vehicle
/// hulls, and axis-aligned temp boxes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn trace_world_and_linked_entities<W: CollisionWorld + ?Sized>(
    world: &W,
    entities: &LinkedEntityIndex,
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
    if best.all_solid || best.fraction == 0.0 || entities.is_empty() || content_mask == 0 {
        return best;
    }

    let pass_owner_num = if pass_entity_num != ENTITYNUM_NONE {
        entities
            .get(pass_entity_num)
            .map_or(ENTITYNUM_NONE, |e| e.owner_num)
    } else {
        ENTITYNUM_NONE
    };

    // Conservative world-space sweep AABB enclosing the traced box/capsule plus padding,
    // initially bounded by the world trace hit and tightened whenever a linked entity hits closer.
    let (start_c, end_c, base_ext) =
        crate::spatial_util::sweep_center_and_extents(start, end, mins, maxs);
    let delta_c = end_c - start_c;
    let half_ext = base_ext + Vec3::splat(2.0);
    let eff_end = if best.fraction < 1.0 {
        start_c + delta_c * best.fraction
    } else {
        end_c
    };
    let mut trace_mins = start_c.min(eff_end) - half_ext;
    let mut trace_maxs = start_c.max(eff_end) + half_ext;

    entities.for_each_in_sweep(start_c, end_c, half_ext, best.fraction, |entry| {
        let ent = &entry.entity;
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
                world.transformed_capsule_trace_with_basis(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent.origin,
                    ent.angles_deg,
                    entry.cached_basis,
                )
            } else {
                world.transformed_box_trace_with_basis(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent.origin,
                    ent.angles_deg,
                    entry.cached_basis,
                )
            };
            if ent.contents != u32::MAX && (tr.fraction < 1.0 || tr.all_solid) {
                tr.contents = ent.contents;
            }
            tr
        } else if is_oriented_hull_entity(ent) {
            // Vehicle hulls rotate with their angles instead of using the axial temp-box collider.
            entities.obb(entry.cached_obb).map_or_else(
                || TraceResult::clear(end),
                |obb| obb.trace(start, end, mins, maxs, ent.contents, capsule),
            )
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
            let eff_end = start_c + delta_c * best.fraction;
            trace_mins = start_c.min(eff_end) - half_ext;
            trace_maxs = start_c.max(eff_end) + half_ext;
        }
        best.fraction
    });

    best
}

/// Evaluate combined `CONTENTS_*` flags at `point` across static world geometry and all linked
/// entities in `entities` except `pass_entity_num`.
pub(crate) fn point_contents_world_and_linked_entities<W: CollisionWorld + ?Sized>(
    world: &W,
    entities: &LinkedEntityIndex,
    point: Vec3,
    pass_entity_num: i32,
) -> u32 {
    let mut contents = world.point_contents(point, 0);
    if entities.is_empty() {
        return contents;
    }

    entities.for_each_at_point(point, |entry| {
        let ent = &entry.entity;
        if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
            return;
        }
        if let Some(model_idx) = ent.inline_model {
            contents |= world.transformed_point_contents_with_basis(
                point,
                model_idx,
                ent.origin,
                ent.angles_deg,
                entry.cached_basis,
            );
        } else if is_oriented_hull_entity(ent) {
            if ent.contents != 0
                && point.is_finite()
                && entities
                    .obb(entry.cached_obb)
                    .is_some_and(|obb| obb.contains_point(point))
            {
                contents |= ent.contents;
            }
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
