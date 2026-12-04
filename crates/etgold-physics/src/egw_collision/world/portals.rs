//! Portal area flood-fill, PVS queries, and dynamic linked-entity sweeps for
//! [`super::EgwCollisionWorld`].

use glam::Vec3;

use super::EgwCollisionWorld;
use crate::clipmap::{ClipMap, TraceResult};
use crate::collision_world::{CollisionWorld, MAX_MAP_AREA_BYTES};
use crate::contents::ENTITYNUM_NONE;
use crate::vehicle::{is_oriented_hull_entity, point_in_oriented_box, trace_oriented_box};

/// Portal area bounding box entry for point/box area lookups.
#[derive(Debug, Clone, Copy)]
pub(super) struct EgwPortalVolume {
    pub(super) area_id: i32,
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
}

impl EgwCollisionWorld {
    /// Recompute connected area components via iterative flood fill (`CM_FloodAreaConnections`).
    pub(super) fn flood_area_connections(&mut self) {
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

    pub(super) fn point_leafnum_internal(&self, point: Vec3) -> usize {
        for (idx, area) in self.portal_areas.iter().enumerate() {
            if (area.mins.x..=area.maxs.x).contains(&point.x)
                && (area.mins.y..=area.maxs.y).contains(&point.y)
                && (area.mins.z..=area.maxs.z).contains(&point.z)
            {
                return idx;
            }
        }
        self.portal_areas.len()
    }

    pub(super) fn box_leafnums_internal(
        &self,
        mins: Vec3,
        maxs: Vec3,
        max_leaves: usize,
    ) -> Vec<usize> {
        if max_leaves == 0 || self.portal_areas.is_empty() {
            return Vec::new();
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let mut out = Vec::with_capacity(max_leaves.min(self.portal_areas.len()));
        for (idx, area) in self.portal_areas.iter().enumerate() {
            if area.maxs.x < lo.x
                || area.mins.x > hi.x
                || area.maxs.y < lo.y
                || area.mins.y > hi.y
                || area.maxs.z < lo.z
                || area.mins.z > hi.z
            {
                continue;
            }
            out.push(idx);
            if out.len() >= max_leaves {
                break;
            }
        }
        out
    }

    pub(super) fn leaf_area_internal(&self, leaf_num: usize) -> i32 {
        self.portal_areas
            .get(leaf_num)
            .map_or(-1, |area| area.area_id)
    }

    pub(super) fn in_pvs_internal(&self, p1: Vec3, p2: Vec3) -> bool {
        if self.num_areas == 0 {
            return true;
        }
        let area1 = self.leaf_area_internal(self.point_leafnum_internal(p1));
        let area2 = self.leaf_area_internal(self.point_leafnum_internal(p2));
        if area1 < 0 || area2 < 0 {
            return true;
        }
        self.areas_connected_internal(area1, area2)
    }

    pub(super) fn adjust_area_portal_state_internal(&mut self, area1: i32, area2: i32, open: bool) {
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

    pub(super) fn areas_connected_internal(&self, area1: i32, area2: i32) -> bool {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return false;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas {
            return false;
        }
        self.area_flood_num[a1] == self.area_flood_num[a2]
    }

    pub(super) fn write_area_bits_internal(&self, area: i32, out: &mut [u8]) -> usize {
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trace_world_and_entities_internal(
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
            self.capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.box_trace(start, end, mins, maxs, 0, content_mask)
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
                    if capsule {
                        self.transformed_capsule_trace(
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
                        self.transformed_box_trace(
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
                } else if is_oriented_hull_entity(ent) {
                    // Vehicle hulls rotate with their angles instead of using the axial temp-box
                    // collider.
                    trace_oriented_box(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.angles_deg,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                        capsule,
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
                }
                best.fraction
            });

        best
    }

    pub(super) fn point_contents_world_and_entities_internal(
        &self,
        point: Vec3,
        pass_entity_num: i32,
    ) -> u32 {
        let mut contents = self.point_contents_internal(point, 0);
        if self.entities.is_empty() {
            return contents;
        }

        self.entities.for_each_at_point(point, |ent| {
            if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
                return;
            }
            if let Some(model_idx) = ent.inline_model {
                contents |=
                    self.transformed_point_contents(point, model_idx, ent.origin, ent.angles_deg);
            } else if is_oriented_hull_entity(ent) {
                if ent.contents != 0
                    && point_in_oriented_box(point, ent.origin, ent.angles_deg, ent.mins, ent.maxs)
                {
                    contents |= ent.contents;
                }
            } else if ent.contents != 0 {
                let wmin = ent.origin + ent.mins;
                let wmax = ent.origin + ent.maxs;
                if (wmin.x..=wmax.x).contains(&point.x)
                    && (wmin.y..=wmax.y).contains(&point.y)
                    && (wmin.z..=wmax.z).contains(&point.z)
                {
                    contents |= ent.contents;
                }
            }
        });

        contents
    }
}
