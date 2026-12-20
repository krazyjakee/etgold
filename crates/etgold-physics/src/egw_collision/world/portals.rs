//! Portal area volume lookups and PVS queries for [`super::EgwCollisionWorld`].

use glam::Vec3;

use super::EgwCollisionWorld;

/// Portal area bounding box entry for point/box area lookups.
#[derive(Debug, Clone, Copy)]
pub(super) struct EgwPortalVolume {
    pub(super) area_id: i32,
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
}

impl EgwCollisionWorld {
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
        let mut out = Vec::with_capacity(max_leaves.min(self.portal_areas.len()));
        self.box_leafnums_into_internal(mins, maxs, max_leaves, &mut out);
        out
    }

    pub(super) fn box_leafnums_into_internal(
        &self,
        mins: Vec3,
        maxs: Vec3,
        max_leaves: usize,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        if max_leaves == 0 || self.portal_areas.is_empty() {
            return;
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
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
    }

    pub(super) fn leaf_area_internal(&self, leaf_num: usize) -> i32 {
        self.portal_areas
            .get(leaf_num)
            .map_or(-1, |area| area.area_id)
    }

    pub(super) fn in_pvs_internal(&self, p1: Vec3, p2: Vec3) -> bool {
        if self.portals.num_areas() == 0 {
            return true;
        }
        let area1 = self.leaf_area_internal(self.point_leafnum_internal(p1));
        let area2 = self.leaf_area_internal(self.point_leafnum_internal(p2));
        if area1 < 0 || area2 < 0 {
            return true;
        }
        self.portals.areas_connected(area1, area2)
    }
}
