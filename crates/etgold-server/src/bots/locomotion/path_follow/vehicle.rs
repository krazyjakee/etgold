//! Vehicle waypoint advancement and Pure Pursuit steering.

use glam::{Vec2, Vec3};

use super::BotLocomotionState;

impl BotLocomotionState {
    /// Advance the active path past every waypoint within `reach_radius` (horizontal) of a
    /// driven vehicle at `origin`, or intermediate waypoints the hull has already driven past along
    /// the outgoing segment. Returns `true` once the final waypoint is reached.
    ///
    /// Seated drivers never run [`Self::step`], so without this the vehicle kept steering at the
    /// path's first waypoint (and the driver's 16u arrival test is far tighter than a hull).
    pub fn advance_vehicle_waypoints(&mut self, origin: Vec3, reach_radius: f32) -> bool {
        let Some(path) = self.path.as_ref() else {
            return false;
        };
        let reach_sq = reach_radius * reach_radius;
        let pass_lat_max = reach_radius * 2.0;
        while let Some(wp) = path.waypoints.get(self.waypoint_index) {
            let dx = wp.pos.x - origin.x;
            let dy = wp.pos.y - origin.y;
            let horiz_sq = dx * dx + dy * dy;
            if horiz_sq <= reach_sq {
                if self.waypoint_index + 1 >= path.waypoints.len() {
                    return true;
                }
                self.waypoint_index += 1;
                continue;
            }
            // If an intermediate non-offmesh corner was clipped slightly wide and the hull is now
            // beside the outgoing leg, advance rather than looping back to touch the vertex.
            if wp.offmesh_link.is_none()
                && !wp.is_offmesh_exit
                && let Some(next_wp) = path.waypoints.get(self.waypoint_index + 1)
            {
                let seg = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                let seg_len = seg.length();
                if seg_len > 16.0 {
                    let seg_dir = seg / seg_len;
                    let rel = Vec2::new(origin.x - wp.pos.x, origin.y - wp.pos.y);
                    let along = rel.dot(seg_dir);
                    let lateral = seg_dir.perp_dot(rel).abs();
                    if along > 0.0 && along < seg_len && lateral <= pass_lat_max {
                        self.waypoint_index += 1;
                        continue;
                    }
                }
            }
            return false;
        }
        false
    }

    /// Computes a Pure Pursuit lookahead target along the remaining vehicle polyline at horizontal
    /// arc-length `lookahead_dist` ahead of `origin`, plus the most constraining upcoming corner
    /// `(distance_along_path, turn_angle_deg)` within `preview_dist` for anticipatory braking.
    ///
    /// Never pulls the lookahead point past a sharp corner (`> 35°`) or off-mesh transition so wide
    /// hulls don't cut across building corners.
    #[must_use]
    pub fn vehicle_lookahead_and_corner(
        &self,
        origin: Vec3,
        lookahead_dist: f32,
        preview_dist: f32,
    ) -> Option<(Vec3, Option<(f32, f32)>)> {
        let path = self.path.as_ref()?;
        let first_wp = path.waypoints.get(self.waypoint_index)?;
        let lookahead = lookahead_dist.max(16.0);
        let preview = preview_dist.max(lookahead);

        let mut lookahead_pt: Option<Vec3> = None;
        let mut best_corner: Option<(f32, f32, f32)> = None; // (severity, dist, angle_deg)
        let mut accum = 0.0_f32;
        let mut prev = origin;

        for idx in self.waypoint_index..path.waypoints.len() {
            let wp = path.waypoints[idx];
            let seg_xy = Vec2::new(wp.pos.x - prev.x, wp.pos.y - prev.y);
            let seg_len = seg_xy.length();

            if lookahead_pt.is_none() && seg_len > 1e-3 && accum + seg_len >= lookahead {
                let t = ((lookahead - accum) / seg_len).clamp(0.0, 1.0);
                lookahead_pt = Some(prev.lerp(wp.pos, t));
            }

            let dist_to_wp = accum + seg_len;
            if let Some(next_wp) = path.waypoints.get(idx + 1) {
                let next_xy = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                let next_len = next_xy.length();
                if seg_len > 1e-3 && next_len > 1e-3 {
                    let dot = (seg_xy / seg_len).dot(next_xy / next_len).clamp(-1.0, 1.0);
                    let turn_deg = dot.acos().to_degrees();
                    if dist_to_wp <= preview && turn_deg > 18.0 {
                        let severity = (turn_deg - 15.0) / (dist_to_wp + 150.0);
                        if best_corner.is_none_or(|(best_s, _, _)| severity > best_s) {
                            best_corner = Some((severity, dist_to_wp, turn_deg));
                        }
                    }
                    // Anchor lookahead at sharp corners or off-mesh transitions so hulls round the
                    // vertex rather than cutting diagonally into inner walls.
                    if lookahead_pt.is_none()
                        && (turn_deg > 35.0 || wp.offmesh_link.is_some() || wp.is_offmesh_exit)
                    {
                        lookahead_pt = Some(wp.pos);
                    }
                }
            }

            accum = dist_to_wp;
            prev = wp.pos;
            if lookahead_pt.is_some() && accum >= preview {
                break;
            }
        }

        let target = lookahead_pt
            .unwrap_or_else(|| path.waypoints.last().map_or(first_wp.pos, |last| last.pos));
        let corner = best_corner.map(|(_, d, ang)| (d, ang));
        Some((target, corner))
    }
}
