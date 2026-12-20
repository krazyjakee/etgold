//! Test-only brute-force heightfield trace helpers used to validate the mip-pyramid DDA path.

use super::triangle::trace_through_heightfield_triangle;
use super::{EgwHeightfieldCollider, EgwHeightfieldData};
use crate::clipmap::TraceResult;
use crate::contents::CONTENTS_SOLID;
use crate::egw_collision::brush::EgwTraceWork;

impl EgwHeightfieldCollider {
    pub(in crate::egw_collision) fn from_entry(entry: EgwHeightfieldData) -> Option<Self> {
        let layer_flags = entry.tile.layer_surface_flags.clone();
        Self::from_entry_with_layer_flags(entry, layer_flags)
    }

    pub(in crate::egw_collision) fn trace_brute_force(
        &self,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
    ) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 {
            return;
        }
        let Some((cx0, cx1, cy0, cy1)) =
            self.overlapping_cell_range(tw.bounds_mins, tw.bounds_maxs)
        else {
            return;
        };

        let prev_frac = trace.fraction;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                if self.is_cell_cutout(cx, cy) {
                    continue;
                }
                let v00 = self.vertex(cx, cy);
                let v10 = self.vertex(cx + 1, cy);
                let v01 = self.vertex(cx, cy + 1);
                let v11 = self.vertex(cx + 1, cy + 1);

                let quad_max_z = v00.z.max(v10.z).max(v01.z).max(v11.z);
                let quad_min_z = v00.z.min(v10.z).min(v01.z).min(v11.z);
                if tw.bounds_mins.z > quad_max_z
                    || tw.bounds_maxs.z < quad_min_z - super::TERRAIN_THICKNESS
                {
                    continue;
                }

                let tri_a_bottom_z = v00.z.min(v10.z).min(v11.z) - super::TERRAIN_THICKNESS;
                let mut xy_planes = self.quad_xy_planes_a(v00, v11);
                let mut xy_dists = [(0.0_f32, 0.0_f32); 5];
                let mut quad_rejected = false;
                for (slot, edge_plane) in xy_dists[..4].iter_mut().zip(xy_planes[..4].iter()) {
                    let (e_dist, e_start, e_end) = tw.clip_plane(edge_plane);
                    let d1 = e_start.dot(edge_plane.normal) - e_dist;
                    let d2 = e_end.dot(edge_plane.normal) - e_dist;
                    if d1 > 0.0 && (d2 > 0.0 || d2 >= d1) {
                        quad_rejected = true;
                        break;
                    }
                    *slot = (d1, d2);
                }
                if quad_rejected {
                    continue;
                }
                let (da_dist, da_start, da_end) = tw.clip_plane(&xy_planes[4]);
                let d1_da = da_start.dot(xy_planes[4].normal) - da_dist;
                let d2_da = da_end.dot(xy_planes[4].normal) - da_dist;
                if !(d1_da > 0.0 && (d2_da > 0.0 || d2_da >= d1_da)) {
                    xy_dists[4] = (d1_da, d2_da);
                    trace_through_heightfield_triangle(
                        v00,
                        v10,
                        v11,
                        tri_a_bottom_z,
                        self.surface_flags,
                        &xy_planes,
                        &xy_dists,
                        tw,
                        trace,
                    );
                    if trace.fraction == 0.0 {
                        break;
                    }
                }
                let tri_b_bottom_z = v00.z.min(v11.z).min(v01.z) - super::TERRAIN_THICKNESS;
                xy_planes[4] = self.diag_b_plane(xy_planes[4].dist);
                let (db_dist, db_start, db_end) = tw.clip_plane(&xy_planes[4]);
                let d1_db = db_start.dot(xy_planes[4].normal) - db_dist;
                let d2_db = db_end.dot(xy_planes[4].normal) - db_dist;
                if !(d1_db > 0.0 && (d2_db > 0.0 || d2_db >= d1_db)) {
                    xy_dists[4] = (d1_db, d2_db);
                    trace_through_heightfield_triangle(
                        v00,
                        v11,
                        v01,
                        tri_b_bottom_z,
                        self.surface_flags,
                        &xy_planes,
                        &xy_dists,
                        tw,
                        trace,
                    );
                    if trace.fraction == 0.0 {
                        break;
                    }
                }
            }
            if trace.fraction == 0.0 {
                break;
            }
        }
        if trace.fraction < prev_frac && self.has_per_layer_surface_flags() {
            let hit_x = tw.start.x + (tw.end.x - tw.start.x) * trace.fraction;
            let hit_y = tw.start.y + (tw.end.y - tw.start.y) * trace.fraction;
            trace.surface_flags = self.surface_flags_at_xy(hit_x, hit_y);
        }
    }
}
