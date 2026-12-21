//! Bot-visible snapshots of live map objectives, constructible bridges, capture flags, and
//! carryable delivery tasks.

use glam::Vec3;

use super::{CarryableState, MapObjectives, ObjectiveEffect, ObjectiveState};
use crate::interest::EntityTeam;

impl MapObjectives {
    /// Engineer bot targets: every objective that some team can build or destroy now.
    #[must_use]
    pub fn bot_targets(&self) -> Vec<BotMapObjective> {
        let mut out = Vec::new();
        self.bot_targets_into(&mut out);
        out
    }

    /// Reusable-buffer variant of [`Self::bot_targets`].
    pub fn bot_targets_into(&self, out: &mut Vec<BotMapObjective>) {
        out.clear();
        for i in 0..self.objectives.len() {
            let builder = self.builder_team(i);
            let buildable_by = if self.can_build(i, builder) {
                builder
            } else {
                EntityTeam::Neutral
            };
            let destroyable_by = [
                self.can_destroy(i, EntityTeam::Axis, false),
                self.can_destroy(i, EntityTeam::Allies, false),
            ];
            if buildable_by != EntityTeam::Neutral || destroyable_by.contains(&true) {
                let def = &self.objectives[i].def;
                out.push(BotMapObjective {
                    pos: def.origin,
                    radius: def.radius,
                    yaw_deg: def.yaw_deg,
                    solid_boxes: def.solid_boxes.clone(),
                    buildable_by,
                    destroyable_by,
                });
            }
        }
    }

    /// Live state of every `effect "bridge"` objective for dynamic navmesh gating.
    #[must_use]
    pub fn bot_dynamic_bridges(&self) -> Vec<BotDynamicBridge> {
        let mut out = Vec::new();
        self.bot_dynamic_bridges_into(&mut out);
        out
    }

    /// Reusable-buffer variant of [`Self::bot_dynamic_bridges`].
    pub fn bot_dynamic_bridges_into(&self, out: &mut Vec<BotDynamicBridge>) {
        out.clear();
        for o in &self.objectives {
            if o.def.effect == ObjectiveEffect::Bridge && !o.def.solid_boxes.is_empty() {
                out.push(BotDynamicBridge {
                    origin: o.def.origin,
                    yaw_deg: o.def.yaw_deg,
                    solid_boxes: o.def.solid_boxes.clone(),
                    built: o.state == ObjectiveState::Built,
                });
            }
        }
    }

    /// Unlocked, non-locked `egw_capture_flag` forward spawns bots can contest or defend.
    #[must_use]
    pub fn bot_capture_flags(&self) -> Vec<BotCaptureFlag> {
        let mut out = Vec::new();
        self.bot_capture_flags_into(&mut out);
        out
    }

    /// Reusable-buffer variant of [`Self::bot_capture_flags`].
    pub fn bot_capture_flags_into(&self, out: &mut Vec<BotCaptureFlag>) {
        out.clear();
        for (i, f) in self.capture_flags.iter().enumerate() {
            if !f.locked && self.capture_flag_unlocked(i) {
                out.push(BotCaptureFlag {
                    id: f.def.id.clone(),
                    pos: f.def.origin,
                    radius: f.def.radius,
                    owner: f.owner,
                });
            }
        }
    }

    /// Unlocked, uncaptured `egw_carryable` items paired with an unlocked, incomplete matching
    /// `egw_dropoff_zone` for carry/deliver/return bot AI.
    #[must_use]
    pub fn bot_carryable_tasks(&self) -> Vec<BotCarryableTask> {
        let mut out = Vec::new();
        self.bot_carryable_tasks_into(&mut out);
        out
    }

    /// Reusable-buffer variant of [`Self::bot_carryable_tasks`].
    pub fn bot_carryable_tasks_into(&self, out: &mut Vec<BotCarryableTask>) {
        out.clear();
        for (i, c) in self.carryables.iter().enumerate() {
            if c.is_captured() || !self.carryable_unlocked(i) {
                continue;
            }
            let team_for_match = c
                .carrier()
                .map(|(_, t)| t)
                .or(c.def.team)
                .unwrap_or(EntityTeam::Allies);
            let Some(zone) = self
                .dropoff_zones
                .iter()
                .enumerate()
                .filter(|&(zi, z)| !z.is_complete() && self.dropoff_unlocked(zi))
                .map(|(_, z)| z)
                .find(|z| {
                    z.accepts(&c.def, team_for_match)
                        || (c.def.team.is_none()
                            && (z.accepts(&c.def, EntityTeam::Axis)
                                || z.accepts(&c.def, EntityTeam::Allies)))
                })
            else {
                continue;
            };
            let (carrier_client_num, carrier_team) = match c.carrier() {
                Some((cid, team)) => (Some(cid), Some(team)),
                None => (None, None),
            };
            out.push(BotCarryableTask {
                id: c.def.id.clone(),
                carryable_id: c.def.carryable_id.clone(),
                pos: c.world_origin(),
                carrier_client_num,
                carrier_team,
                dropped: matches!(c.state, CarryableState::Dropped { .. }),
                allowed_team: c.def.team.or(zone.def.team),
                dropoff_id: zone.def.id.clone(),
                dropoff_pos: zone.def.origin,
            });
        }
    }
}

/// Live bot-visible snapshot of one unlocked `egw_capture_flag` forward spawn.
#[derive(Debug, Clone, PartialEq)]
pub struct BotCaptureFlag {
    pub id: String,
    pub pos: Vec3,
    pub radius: f32,
    pub owner: EntityTeam,
}

/// Live bot-visible snapshot of one active `egw_carryable` and its target `egw_dropoff_zone`.
#[derive(Debug, Clone, PartialEq)]
pub struct BotCarryableTask {
    pub id: String,
    pub carryable_id: String,
    pub pos: Vec3,
    pub carrier_client_num: Option<i32>,
    pub carrier_team: Option<EntityTeam>,
    pub dropped: bool,
    pub allowed_team: Option<EntityTeam>,
    pub dropoff_id: String,
    pub dropoff_pos: Vec3,
}

/// Live state of one constructible/destructible bridge objective used to toggle baked navmesh
/// bridge deck polygons in [`crate::bots::DynamicNavState`].
#[derive(Debug, Clone, PartialEq)]
pub struct BotDynamicBridge {
    /// Bridge objective origin in Z-up world coordinates.
    pub origin: Vec3,
    /// Bridge yaw angle in degrees.
    pub yaw_deg: f32,
    /// Local-space solid boxes of the intact bridge span.
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// `true` when the bridge span is currently standing and passable.
    pub built: bool,
}

impl BotDynamicBridge {
    /// Conservative world-space AABB enclosing all solid boxes of this bridge.
    #[must_use]
    pub fn world_aabb(&self) -> Option<(Vec3, Vec3)> {
        if self.solid_boxes.is_empty() {
            return None;
        }
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &(mins, maxs) in &self.solid_boxes {
            for corner in 0..8 {
                let p = Vec3::new(
                    if corner & 1 == 0 { mins.x } else { maxs.x },
                    if corner & 2 == 0 { mins.y } else { maxs.y },
                    if corner & 4 == 0 { mins.z } else { maxs.z },
                );
                let w = self.origin + Vec3::new(p.x * c - p.y * s, p.x * s + p.y * c, p.z);
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// Returns `true` when a navmesh polygon with bounds `[poly_mins, poly_maxs]` and centroid
    /// `poly_center` rests on this bridge's deck span (not on the riverbed or abutment stubs).
    #[must_use]
    pub fn overlaps_deck_poly(&self, poly_mins: Vec3, poly_maxs: Vec3, poly_center: Vec3) -> bool {
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let p_center = (poly_mins + poly_maxs) * 0.5;
        let p_half = ((poly_maxs - poly_mins) * 0.5).max(Vec3::ZERO);
        let ax = glam::Vec2::new(c, s);
        let ay = glam::Vec2::new(-s, c);

        for &(bmins, bmaxs) in &self.solid_boxes {
            let deck_top_z = self.origin.z + bmaxs.z;
            if (poly_center.z - deck_top_z).abs() > 28.0 {
                continue;
            }
            let bcenter_local = (bmins + bmaxs) * 0.5;
            // Slightly inset along the span's local X so permanent abutment stubs touching the
            // ends stay open for engineers repairing a destroyed bridge.
            let bhalf_x = ((bmaxs.x - bmins.x) * 0.5 - 4.0).max(1.0);
            let bhalf_y = ((bmaxs.y - bmins.y) * 0.5).max(1.0);
            let bcenter = self.origin
                + Vec3::new(
                    bcenter_local.x * c - bcenter_local.y * s,
                    bcenter_local.x * s + bcenter_local.y * c,
                    bcenter_local.z,
                );
            let d = glam::Vec2::new(bcenter.x - p_center.x, bcenter.y - p_center.y);
            let axes = [glam::Vec2::X, glam::Vec2::Y, ax, ay];
            let separated = axes.iter().any(|&axis| {
                let ra = p_half.x * axis.x.abs() + p_half.y * axis.y.abs();
                let rb = bhalf_x * ax.dot(axis).abs() + bhalf_y * ay.dot(axis).abs();
                d.dot(axis).abs() > ra + rb
            });
            if !separated {
                return true;
            }
        }
        false
    }
}

/// Map objective work available to engineer bots.
#[derive(Debug, Clone, PartialEq)]
pub struct BotMapObjective {
    /// Objective origin (center / reference point).
    pub pos: Vec3,
    /// Interaction radius (matches [`super::ObjectiveDef::radius`]).
    pub radius: f32,
    /// Yaw angle in degrees (matches [`super::ObjectiveDef::yaw_deg`]).
    pub yaw_deg: f32,
    /// Local-space solid boxes used by [`super::ObjectiveDef::distance_to`] /
    /// [`super::ObjectiveDef::in_reach`].
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// Team whose engineers can build / rebuild it right now (`Neutral` = nobody).
    pub buildable_by: EntityTeam,
    /// `[Axis, Allies]`: the team can destroy it with dynamite right now.
    pub destroyable_by: [bool; 2],
}

impl BotMapObjective {
    /// Distance from `pos` to this objective's origin or closest solid-box surface (matches
    /// [`super::ObjectiveDef::distance_to`]).
    #[must_use]
    pub fn distance_to(&self, pos: Vec3) -> f32 {
        self.closest_point(pos).distance(pos)
    }

    /// `true` when `pos` is within the server's interaction radius for this objective.
    #[must_use]
    pub fn in_reach(&self, pos: Vec3) -> bool {
        pos.is_finite() && self.distance_to(pos) <= self.radius
    }

    /// Closest point on this objective (origin or rotated solid box surface) to `pos`, in world
    /// space. Used so engineers approach the nearest abutment/edge of wide objectives (bridges,
    /// command posts) instead of walking into the middle of a river or solid stack.
    #[must_use]
    pub fn closest_point(&self, pos: Vec3) -> Vec3 {
        let mut best_pt = self.pos;
        let mut best_dist_sq = pos.distance_squared(self.pos);
        if self.solid_boxes.is_empty() {
            return best_pt;
        }
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let rel = pos - self.pos;
        let local = Vec3::new(rel.x * c + rel.y * s, -rel.x * s + rel.y * c, rel.z);
        for &(mins, maxs) in &self.solid_boxes {
            let closest_local = local.clamp(mins, maxs);
            let dist_sq = closest_local.distance_squared(local);
            if dist_sq < best_dist_sq {
                best_dist_sq = dist_sq;
                best_pt = self.pos
                    + Vec3::new(
                        closest_local.x * c - closest_local.y * s,
                        closest_local.x * s + closest_local.y * c,
                        closest_local.z,
                    );
            }
        }
        best_pt
    }
}
