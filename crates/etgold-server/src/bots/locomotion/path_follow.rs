//! Path-following state machine, Pure Pursuit vehicle lookahead, and physics-true [`UserCmd`]
//! synthesis.

use etgold_bsp::{
    NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_PRONE,
    NAV_AREA_TELEPORT, NAV_AREA_WALKABLE, NAV_AREA_WATER,
};
use etgold_net::{UserCmd, buttons};
use etgold_physics::shortest_deg_delta;
use glam::{Vec2, Vec3};

use super::skill::BotDifficulty;
use super::stuck::{BotStuckDetector, STUCK_TIER1_MS, STUCK_TIER2_MS, StuckRecoveryAction};
use super::{
    BotLocomotionObservation, DOOR_ACTIVATE_RADIUS, LocalObstacle, OFFMESH_REACH_RADIUS,
    PARTIAL_CONTINUE_INTERVAL_MS, SPRINT_RESUME_STAMINA_MS, SPRINT_STOP_STAMINA_MS,
    WAYPOINT_REACH_RADIUS,
};
use crate::bots::path::{NavPath, NavWaypoint};
use crate::bots::traversal::{
    BotTraversalState, DuctPosture, LadderPhase, LadderStepInput, LadderStepOutput,
    OffMeshStepInput, WaterNavMode, WaterStepInput, duct_posture_for_area_flags,
};

/// Output of one locomotion synthesis tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocomotionStepResult {
    /// Synthesized Protocol 84 [`UserCmd`] ready for `bg_pmove`.
    pub cmd: UserCmd,
    /// Active stuck-recovery action for this tick.
    pub stuck_action: StuckRecoveryAction,
    /// `true` when the caller should re-run A* pathfinding.
    pub repath_requested: bool,
    /// `true` when the bot reached the final waypoint of its current path.
    pub reached_goal: bool,
}

/// Per-bot locomotion, path-following, sprint-hysteresis, traversal, and stuck-recovery state.
#[derive(Debug, Clone)]
pub struct BotLocomotionState {
    path: Option<NavPath>,
    waypoint_index: usize,
    smoothed_angles: Vec3,
    angles_initialized: bool,
    sprinting: bool,
    door_pulse_toggle: bool,
    stuck: BotStuckDetector,
    /// Replanning or shuffling sideways at the same obstacle must not rearm a recovery hop.
    recovery_jump_origin: Option<Vec2>,
    traversal: BotTraversalState,
    /// Level time (ms) of the last partial-path continuation request (rate limit).
    last_partial_continue_ms: Option<i32>,
}

impl Default for BotLocomotionState {
    fn default() -> Self {
        Self::new()
    }
}

impl BotLocomotionState {
    /// Create an idle locomotion controller with no active path.
    #[must_use]
    pub fn new() -> Self {
        Self {
            path: None,
            waypoint_index: 0,
            smoothed_angles: Vec3::ZERO,
            angles_initialized: false,
            sprinting: false,
            door_pulse_toggle: false,
            stuck: BotStuckDetector::new(),
            recovery_jump_origin: None,
            traversal: BotTraversalState::new(),
            last_partial_continue_ms: None,
        }
    }

    /// Read-only access to the bot's Classic traversal & world-interaction controllers.
    #[inline]
    #[must_use]
    pub const fn traversal(&self) -> &BotTraversalState {
        &self.traversal
    }

    /// Mutable access to the bot's Classic traversal & world-interaction controllers.
    #[inline]
    #[must_use]
    pub fn traversal_mut(&mut self) -> &mut BotTraversalState {
        &mut self.traversal
    }

    /// Pause stuck-recovery escalation for the upcoming [`Self::step`] tick (e.g. while waiting
    /// for a lift/tram, flipping a `func_button`, or waiting for a manual door to slide open).
    #[inline]
    pub fn set_interaction_pause_stuck(&mut self, paused: bool) {
        self.traversal.interaction_pause_stuck = paused;
    }

    /// Assign a newly planned [`NavPath`] and reset waypoint index & stuck anchor.
    pub fn set_path(&mut self, path: NavPath) {
        self.waypoint_index = if path.waypoints.len() > 1 { 1 } else { 0 };
        self.path = Some(path);
        self.stuck.reset();
        self.traversal.offmesh.reset();
        self.traversal.breakable.reset();
    }

    /// Assign a replanned [`NavPath`] without clearing accumulated stuck timers, so a bot whose
    /// repaths keep running into the same obstacle still escalates to Tier-3 recovery.
    pub fn set_path_keeping_stuck(&mut self, path: NavPath) {
        self.waypoint_index = if path.waypoints.len() > 1 { 1 } else { 0 };
        self.path = Some(path);
        self.traversal.offmesh.reset();
    }

    /// `true` once the bot has stalled past the Tier-1 stuck threshold.
    #[inline]
    #[must_use]
    pub const fn is_stalled(&self) -> bool {
        self.stuck.stalled_ms() >= STUCK_TIER1_MS
    }

    /// Clear the active path and reset stuck/traversal state (e.g. on death, limbo, or map
    /// change).
    pub fn clear_path(&mut self) {
        self.path = None;
        self.waypoint_index = 0;
        self.sprinting = false;
        self.stuck.reset();
        self.recovery_jump_origin = None;
        self.traversal.reset();
    }

    /// Currently assigned path, if any.
    #[inline]
    #[must_use]
    pub fn path(&self) -> Option<&NavPath> {
        self.path.as_ref()
    }

    /// `true` once the bot is on the last leg of a partial path (A* hit its expansion cap or the
    /// goal was unreachable): the rest of the route must be planned from here, or the bot walks to
    /// the partial end and stands there with nothing left to follow.
    #[must_use]
    pub fn partial_path_nearly_consumed(&self) -> bool {
        self.path
            .as_ref()
            .is_some_and(|p| p.partial && self.waypoint_index + 2 >= p.waypoints.len())
    }

    /// Returns `true` (at most once per [`PARTIAL_CONTINUE_INTERVAL_MS`]) when the caller should
    /// queue a continuation path query because [`Self::partial_path_nearly_consumed`]. The rate
    /// limit keeps a bot at a genuine dead end from re-running a capped A* every server frame.
    pub fn take_partial_continuation(&mut self, now_ms: i32) -> bool {
        if !self.partial_path_nearly_consumed() {
            return false;
        }
        if self
            .last_partial_continue_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < PARTIAL_CONTINUE_INTERVAL_MS)
        {
            return false;
        }
        self.last_partial_continue_ms = Some(now_ms);
        true
    }

    /// Active target waypoint along [`Self::path`], if any.
    #[inline]
    #[must_use]
    pub fn current_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        path.waypoints.get(self.waypoint_index).copied()
    }

    /// Lookahead waypoint immediately following [`Self::current_waypoint`], if any.
    #[inline]
    #[must_use]
    pub fn next_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        path.waypoints.get(self.waypoint_index + 1).copied()
    }

    /// Previous waypoint immediately preceding [`Self::current_waypoint`], if any.
    #[inline]
    #[must_use]
    fn previous_waypoint(&self) -> Option<NavWaypoint> {
        let path = self.path.as_ref()?;
        self.waypoint_index
            .checked_sub(1)
            .and_then(|idx| path.waypoints.get(idx).copied())
    }

    /// Advance past upcoming waypoints matching `blocked` (never the final waypoint or an
    /// off-mesh transition), e.g. path corners that fall under a parked vehicle hull the static
    /// navmesh knows nothing about.
    pub fn skip_waypoints_while(&mut self, mut blocked: impl FnMut(&NavWaypoint) -> bool) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        while self.waypoint_index + 1 < path.waypoints.len()
            && path
                .waypoints
                .get(self.waypoint_index)
                .is_some_and(|wp| wp.offmesh_link.is_none() && !wp.is_offmesh_exit && blocked(wp))
        {
            self.waypoint_index += 1;
        }
    }

    /// Splice `points` into the active path ahead of the current waypoint (e.g. a local detour
    /// around a wall the navmesh path runs through) and restart stuck detection.
    pub fn insert_detour(&mut self, points: &[Vec3]) {
        let Some(path) = self.path.as_mut() else {
            return;
        };
        let idx = self.waypoint_index.min(path.waypoints.len());
        let template = path
            .waypoints
            .get(idx)
            .copied()
            .or_else(|| path.waypoints.last().copied());
        let Some(template) = template else {
            return;
        };
        let inserted = points.iter().map(|&pos| NavWaypoint {
            pos,
            area_flags: NAV_AREA_WALKABLE,
            poly: template.poly,
            offmesh_link: None,
            is_offmesh_exit: false,
        });
        path.waypoints.splice(idx..idx, inserted);
        self.waypoint_index = idx;
        if self.stuck.stalled_ms() < STUCK_TIER2_MS {
            self.stuck.reset();
        }
    }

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

    /// Sync locomotion's internal smoothed angles with the host's live `ps.viewangles`
    /// (preventing snaps back to stale pre-combat angles after aiming or spawn).
    #[inline]
    pub fn sync_view_angles(&mut self, view_angles: Vec3) {
        if view_angles.is_finite() {
            self.smoothed_angles = view_angles;
            self.angles_initialized = true;
        }
    }

    /// Computes a smooth ground-walking lookahead point along the remaining polyline at horizontal
    /// arc-length `lookahead_dist` ahead of `origin`, stopping at sharp corners (`> 45°`) or
    /// special traversal waypoints (doors, ladders, water, off-mesh links) so the bot smoothly
    /// leads turns without staring through walls.
    #[must_use]
    fn foot_lookahead_point(&self, origin: Vec3, lookahead_dist: f32) -> Option<Vec3> {
        let path = self.path.as_ref()?;
        let first_wp = path.waypoints.get(self.waypoint_index)?;
        let lookahead = lookahead_dist.max(32.0);
        let is_special = |wp: NavWaypoint| {
            wp.offmesh_link.is_some()
                || wp.is_offmesh_exit
                || (wp.area_flags
                    & (NAV_AREA_LADDER
                        | NAV_AREA_WATER
                        | NAV_AREA_DOORWAY
                        | NAV_AREA_PRONE
                        | NAV_AREA_DROP
                        | NAV_AREA_JUMP_PAD
                        | NAV_AREA_TELEPORT))
                    != 0
        };
        if is_special(*first_wp) {
            return Some(first_wp.pos);
        }

        let mut accum = 0.0_f32;
        // Anchor starting Z at the floor waypoint's height so flat ground stays strictly level.
        let mut prev = Vec3::new(origin.x, origin.y, first_wp.pos.z);

        for idx in self.waypoint_index..path.waypoints.len() {
            let wp = path.waypoints[idx];
            let seg_xy = Vec2::new(wp.pos.x - prev.x, wp.pos.y - prev.y);
            let seg_len = seg_xy.length();

            if seg_len > 1e-3 && accum + seg_len >= lookahead {
                let t = ((lookahead - accum) / seg_len).clamp(0.0, 1.0);
                return Some(prev.lerp(wp.pos, t));
            }

            if let Some(next_wp) = path.waypoints.get(idx + 1) {
                if is_special(*next_wp) {
                    return Some(wp.pos);
                }
                let next_xy = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                let next_len = next_xy.length();
                if seg_len > 1e-3 && next_len > 1e-3 {
                    let dot = (seg_xy / seg_len).dot(next_xy / next_len).clamp(-1.0, 1.0);
                    if dot.acos().to_degrees() > 45.0 {
                        return Some(wp.pos);
                    }
                }
            }

            accum += seg_len;
            prev = wp.pos;
        }

        Some(path.waypoints.last().map_or(first_wp.pos, |last| last.pos))
    }

    /// Synthesize one physics-true [`UserCmd`] steering the bot along its active [`NavPath`],
    /// handling crouch/prone/ladder/water/door traversal, local obstacle avoidance, stamina
    /// conservation, and tiered stuck recovery.
    pub fn step(
        &mut self,
        obs: &BotLocomotionObservation,
        difficulty: BotDifficulty,
        obstacles: &[LocalObstacle],
        allow_kill_fallback: bool,
    ) -> LocomotionStepResult {
        if !self.angles_initialized {
            self.smoothed_angles = if obs.view_angles.is_finite() {
                obs.view_angles
            } else {
                Vec3::ZERO
            };
            self.angles_initialized = true;
        }

        let is_water_portal = |wp: NavWaypoint| {
            wp.area_flags & NAV_AREA_WATER != 0
                && wp.area_flags & NAV_AREA_LADDER == 0
                && wp.offmesh_link.is_none()
                && !wp.is_offmesh_exit
        };
        let mut reached_goal = false;
        while let Some(wp) = self.current_waypoint() {
            let delta = wp.pos - obs.origin;
            // Water portals are sampled on the riverbed. A surface swimmer need only
            // pass the crossing in XY. Keep 3D precision for explicit dives and links.
            let crossing = is_water_portal(wp) && self.next_waypoint().is_some();
            let reached = if crossing {
                delta.truncate().length_squared() <= WAYPOINT_REACH_RADIUS * WAYPOINT_REACH_RADIUS
            } else if wp.area_flags & NAV_AREA_LADDER != 0
                && !wp.is_offmesh_exit
                && wp.offmesh_link.is_some()
                && self.next_waypoint().is_some_and(|next| {
                    next.is_offmesh_exit && next.offmesh_link == wp.offmesh_link
                })
            {
                // The entry is on the floor, about 24 units below the player origin.
                // Once attached, steer at the exit even if we missed the entry by a step.
                delta.truncate().length_squared() <= OFFMESH_REACH_RADIUS.powi(2)
                    && (obs.on_ladder || delta.z.abs() <= 48.0)
            } else if wp.area_flags & NAV_AREA_LADDER != 0 && delta.z > 14.0 {
                // Stay on the ladder through the top lip. Switching to a flat
                // approach one hull height early can drop the bot back down.
                false
            } else if wp.offmesh_link.is_some()
                || (wp.area_flags & (NAV_AREA_LADDER | NAV_AREA_WATER)) != 0
            {
                delta.length_squared() <= OFFMESH_REACH_RADIUS * OFFMESH_REACH_RADIUS
            } else {
                let horiz_sq = delta.x * delta.x + delta.y * delta.y;
                horiz_sq <= WAYPOINT_REACH_RADIUS * WAYPOINT_REACH_RADIUS && delta.z.abs() <= 72.0
            };
            if !reached {
                let plain_ground = !is_water_portal(wp)
                    && wp.offmesh_link.is_none()
                    && !wp.is_offmesh_exit
                    && (wp.area_flags
                        & (NAV_AREA_LADDER
                            | NAV_AREA_WATER
                            | NAV_AREA_DOORWAY
                            | NAV_AREA_PRONE
                            | NAV_AREA_DROP
                            | NAV_AREA_JUMP_PAD
                            | NAV_AREA_TELEPORT))
                        == 0;
                // If bumped slightly wide past an intermediate plain-ground corner and already
                // beside the outgoing leg, advance instead of spinning back to touch the vertex.
                if plain_ground
                    && delta.z.abs() <= 72.0
                    && let Some(next_wp) = self.next_waypoint()
                {
                    let seg = Vec2::new(next_wp.pos.x - wp.pos.x, next_wp.pos.y - wp.pos.y);
                    let seg_len = seg.length();
                    let pass_lat_max = WAYPOINT_REACH_RADIUS * 2.5;
                    if seg_len > 16.0 {
                        let seg_dir = seg / seg_len;
                        let rel = Vec2::new(obs.origin.x - wp.pos.x, obs.origin.y - wp.pos.y);
                        let along = rel.dot(seg_dir);
                        let lateral = seg_dir.perp_dot(rel).abs();
                        if along > 0.0 && along < seg_len && lateral <= pass_lat_max {
                            self.waypoint_index += 1;
                            continue;
                        }
                    }
                }
                break;
            }
            if let Some(path) = &self.path {
                if self.waypoint_index + 1 < path.waypoints.len() {
                    self.waypoint_index += 1;
                } else {
                    reached_goal = true;
                    break;
                }
            }
        }

        let target_wp = if reached_goal {
            None
        } else {
            self.current_waypoint()
        };
        let next_wp = if reached_goal {
            None
        } else {
            self.next_waypoint()
        };
        let prev_wp = self.previous_waypoint();

        let mut cmd = UserCmd {
            server_time: obs.server_time_ms,
            weapon: obs.weapon,
            ..UserCmd::default()
        };

        // Determine local obstacle responses ahead of the bot before updating stuck detection so
        // actively clearing a blocking breakable (`func_explosive` glass/wood/grate) pauses stuck
        // recovery instead of triggering jump-strafe / repath / `/kill` loops.
        let mut jump_over_prone = false;
        let mut sidestep_sign: f32 = 0.0;
        let mut breakable_aim: Option<Vec3> = None;
        let mut breakable_id: Option<i32> = None;
        let mut near_closed_door = false;

        let travel_dir_xy = target_wp
            .map(|wp| Vec2::new(wp.pos.x - obs.origin.x, wp.pos.y - obs.origin.y))
            .filter(|v| v.length_squared() > 1e-4)
            .map(Vec2::normalize);

        for &obstacle in obstacles {
            match obstacle {
                LocalObstacle::PronePlayer { pos, radius } => {
                    let rel = pos - obs.origin;
                    let horiz_d = Vec2::new(rel.x, rel.y).length();
                    let threshold = radius.max(24.0) + 42.0;
                    if horiz_d <= threshold
                        && rel.z.abs() <= 40.0
                        && travel_dir_xy.is_none_or(|dir| {
                            Vec2::new(rel.x, rel.y).normalize_or_zero().dot(dir) > 0.35
                        })
                    {
                        jump_over_prone = true;
                    }
                }
                LocalObstacle::BlockingTeammate { pos, radius } => {
                    let rel = pos - obs.origin;
                    let rel_xy = Vec2::new(rel.x, rel.y);
                    let horiz_d = rel_xy.length();
                    let threshold = radius.max(18.0) + 36.0;
                    if horiz_d > 1e-3 && horiz_d <= threshold && rel.z.abs() <= 64.0 {
                        if let Some(dir) = travel_dir_xy {
                            let fwd_dot = (rel_xy / horiz_d).dot(dir);
                            if fwd_dot > 0.4 {
                                // Positive cross product: teammate on left -> strafe right (+1).
                                let cross = dir.x * rel_xy.y - dir.y * rel_xy.x;
                                sidestep_sign = if cross >= 0.0 { 1.0 } else { -1.0 };
                            }
                        } else {
                            sidestep_sign = 1.0;
                        }
                    }
                }
                LocalObstacle::BreakableBarrier { pos, aim_point } => {
                    if pos.distance_squared(obs.origin) <= 220.0 * 220.0 {
                        breakable_aim = Some(aim_point);
                        let qx = (pos.x * 0.125).round() as i32;
                        let qy = (pos.y * 0.125).round() as i32;
                        let qz = (pos.z * 0.125).round() as i32;
                        breakable_id = Some(
                            qx.wrapping_mul(73_856_093)
                                ^ qy.wrapping_mul(19_349_663)
                                ^ qz.wrapping_mul(83_492_791),
                        );
                    }
                }
                LocalObstacle::ClosedDoor { pos } => {
                    let door_r2 = DOOR_ACTIVATE_RADIUS * DOOR_ACTIVATE_RADIUS;
                    if pos.distance_squared(obs.origin) <= door_r2 {
                        near_closed_door = true;
                    }
                }
            }
        }

        let clearing_breakable = self.traversal.breakable.update(breakable_id, obs.dt_ms);

        let wp_area_flags = target_wp.map_or(0, |wp| wp.area_flags);
        let target_is_ladder = (wp_area_flags & NAV_AREA_LADDER) != 0;
        let target_is_water = (wp_area_flags & NAV_AREA_WATER) != 0;

        let ladder_out = if let Some(wp) = target_wp {
            // On a downward link the top landing is usually behind the ladder.
            // Face back toward it before the lip clears and the face can be probed.
            if target_is_ladder
                && wp.is_offmesh_exit
                && !obs.on_ladder
                && obs.velocity.z >= -1.0
                && let Some(entry) = prev_wp.filter(|p| p.offmesh_link == wp.offmesh_link)
                && entry.pos.z > wp.pos.z
            {
                let outward = (wp.pos - entry.pos).truncate().normalize_or_zero();
                self.traversal
                    .ladder
                    .set_probed_normal(Some(outward.extend(0.0)));
            }
            self.traversal.ladder.step(&LadderStepInput {
                dt_ms: obs.dt_ms,
                origin: obs.origin,
                velocity: obs.velocity,
                on_ladder: obs.on_ladder,
                target_pos: wp.pos,
                next_walkable_pos: next_wp.map(|n| n.pos),
                ladder_normal: None,
                waypoint_is_ladder: target_is_ladder,
            })
        } else {
            self.traversal.ladder.reset();
            LadderStepOutput {
                phase: LadderPhase::Inactive,
                active: false,
                desired_pitch: 0.0,
                desired_yaw: self.smoothed_angles.y,
                forward_move: 0,
                right_move: 0,
                up_move: 0,
                dismount_complete: false,
            }
        };
        if ladder_out.dismount_complete
            && let Some(path) = &self.path
            && self.waypoint_index + 1 < path.waypoints.len()
        {
            self.waypoint_index += 1;
        }

        // Keep intermediate river crossings at the surface, even if the next portal
        // is far below us. The final underwater destination can still require a dive.
        let water_target = target_wp.map(|wp| {
            let mut pos = wp.pos;
            if is_water_portal(wp) && next_wp.is_some() {
                pos.z = obs.origin.z + if obs.water_level >= 3 { 32.0 } else { 0.0 };
            }
            pos
        });
        let water_out = self.traversal.water.step(&WaterStepInput {
            origin: obs.origin,
            water_level: obs.water_level,
            air_left_ms: obs.air_left_ms,
            weapon: obs.weapon,
            target_pos: water_target,
            target_is_water,
            target_is_ladder,
        });

        let is_offmesh_special = target_wp.is_some_and(|wp| {
            !target_is_ladder
                && (wp.offmesh_link.is_some()
                    || (wp.area_flags
                        & (NAV_AREA_DROP | NAV_AREA_PRONE | NAV_AREA_JUMP_PAD | NAV_AREA_TELEPORT))
                        != 0)
        });
        let offmesh_out = if is_offmesh_special && let Some(wp) = target_wp {
            let (om_start, om_end) = if !wp.is_offmesh_exit
                && let Some(nwp) = next_wp
                && nwp.is_offmesh_exit
            {
                (wp.pos, nwp.pos)
            } else {
                (prev_wp.map_or(obs.origin, |p| p.pos), wp.pos)
            };
            let link_id = wp.offmesh_link.unwrap_or(self.waypoint_index);
            let out = self.traversal.offmesh.step(&OffMeshStepInput {
                dt_ms: obs.dt_ms,
                origin: obs.origin,
                velocity: obs.velocity,
                is_prone: obs.is_prone,
                sprint_time_ms: obs.sprint_time_ms,
                link_id,
                start: om_start,
                end: om_end,
                area_flags: wp.area_flags,
                current_yaw: self.smoothed_angles.y,
            });
            if out.teleport_completed
                && let Some(path) = &self.path
                && self.waypoint_index + 1 < path.waypoints.len()
            {
                self.waypoint_index += 1;
            }
            Some(out)
        } else {
            self.traversal.offmesh.tick_cooldowns(obs.dt_ms);
            None
        };

        let wants_to_move = target_wp.is_some();
        let interaction_paused = self.traversal.interaction_pause_stuck;
        self.traversal.interaction_pause_stuck = false;
        let stuck_paused = !obs.match_active
            || obs.post_revive_grace_ms > 0
            || clearing_breakable
            || interaction_paused
            || offmesh_out.is_some_and(|o| o.pause_stuck);
        // Combat can deliberately strafe or retreat. Keep displacement-based recovery
        // for that and for traversal controllers that steer independently of the path.
        let vertical_progress = obs.on_ladder || ladder_out.active || obs.water_level >= 2;
        let ground_target = target_wp
            .filter(|_| !vertical_progress && !obs.in_combat && offmesh_out.is_none())
            .map(|wp| wp.pos.truncate());
        let stuck_action = self.stuck.track(
            obs.origin,
            obs.dt_ms,
            wants_to_move && !stuck_paused,
            allow_kill_fallback,
            vertical_progress,
            ground_target,
        );
        let repath_requested = matches!(stuck_action, StuckRecoveryAction::Repath);

        let mut desired_pitch = 0.0_f32;
        let mut desired_yaw = self.smoothed_angles.y;

        let on_ladder_mode = ladder_out.active;
        let in_water_mode = water_out.active;
        let needs_surface = water_out.mode == WaterNavMode::Surfacing;
        let duct_posture = duct_posture_for_area_flags(wp_area_flags);
        let crouch_area = duct_posture == DuctPosture::Crouched;
        let prone_area = duct_posture == DuctPosture::Prone;
        let door_r2 = DOOR_ACTIVATE_RADIUS * DOOR_ACTIVATE_RADIUS;
        let doorway_area = target_wp.is_some_and(|wp| {
            (wp.area_flags & NAV_AREA_DOORWAY) != 0
                && wp.pos.distance_squared(obs.origin) <= door_r2
        });

        if let Some(aim_pt) = breakable_aim {
            let (p, y) = look_angles_to(obs.origin, aim_pt);
            desired_pitch = p;
            desired_yaw = y;
        } else if on_ladder_mode {
            desired_pitch = ladder_out.desired_pitch;
            desired_yaw = ladder_out.desired_yaw;
        } else if let Some(wp) = target_wp {
            if in_water_mode {
                let (_, y) = look_angles_to(obs.origin, wp.pos);
                desired_yaw = y;
                desired_pitch = water_out.desired_pitch;
            } else {
                let look_pt = self
                    .foot_lookahead_point(obs.origin, 160.0)
                    .unwrap_or(wp.pos);
                let (_, y) = look_angles_to(obs.origin, look_pt);
                desired_yaw = y;
                // Keep ground walking view level at eye height. Navmesh waypoints sit on the
                // floor (~24u below `obs.origin`), while `.way` points sit near player origin:
                // applying a ±28u deadzone around `floor + 24u` eliminates waypoint-approach
                // pitch bobbing while still gently tilting on genuine ramps and stairs.
                let dz = (look_pt.z + 24.0) - obs.origin.z;
                let deadzone = 28.0;
                let eff_dz = if dz.abs() <= deadzone {
                    0.0
                } else {
                    dz - dz.signum() * deadzone
                };
                let horiz = (look_pt - obs.origin).truncate().length().max(192.0);
                desired_pitch = (-eff_dz.atan2(horiz).to_degrees()).clamp(-15.0, 15.0);
            }
        } else if needs_surface {
            desired_pitch = water_out.desired_pitch;
        }

        let dt_sec = (obs.dt_ms as f32) * 0.001;
        let max_step = (difficulty.max_turn_deg_per_sec() * dt_sec).max(0.0);
        let next_pitch = approach_angle_clamped(self.smoothed_angles.x, desired_pitch, max_step);
        self.smoothed_angles.x = next_pitch.clamp(-89.0, 89.0);
        self.smoothed_angles.y =
            approach_angle_wrapped(self.smoothed_angles.y, desired_yaw, max_step);
        self.smoothed_angles.z = 0.0;

        cmd.set_view_angles(
            self.smoothed_angles.x - obs.delta_angles.x,
            self.smoothed_angles.y - obs.delta_angles.y,
            -obs.delta_angles.z,
        );

        if let Some(wp) = target_wp {
            let to_wp = wp.pos - obs.origin;
            let horiz = Vec2::new(to_wp.x, to_wp.y);
            let horiz_len = horiz.length();

            if ladder_out.phase == LadderPhase::Aligning && to_wp.z < 0.0 {
                // A full-speed forward command while yaw catches up makes the bot
                // circle a hatch. Steer in world space and brake over the opening.
                let yaw = self.smoothed_angles.y.to_radians();
                let fwd = Vec2::new(yaw.cos(), yaw.sin());
                let right = Vec2::new(fwd.y, -fwd.x);
                let wish = (horiz * 2.0 - obs.velocity.truncate() * 0.15).clamp_length_max(127.0);
                cmd.forward_move = wish.dot(fwd).round() as i8;
                cmd.right_move = wish.dot(right).round() as i8;
                if obs.velocity.z < -32.0 && horiz_len < 40.0 {
                    // Once through the lip, move into the face to catch the ladder.
                    cmd.forward_move = 127;
                    cmd.right_move = 0;
                }
            } else if on_ladder_mode {
                cmd.forward_move = ladder_out.forward_move;
                cmd.right_move = ladder_out.right_move;
                cmd.up_move = ladder_out.up_move;
            } else if horiz_len > 1e-3 {
                let wish_xy = horiz / horiz_len;
                let yaw_rad = self.smoothed_angles.y.to_radians();
                let fwd = Vec2::new(yaw_rad.cos(), yaw_rad.sin());
                // Right-handed Z-up: `right = forward × +Z = (sin(yaw), -cos(yaw))`.
                let right = Vec2::new(yaw_rad.sin(), -yaw_rad.cos());

                let mut f_val = wish_xy.dot(fwd);
                let mut r_val = wish_xy.dot(right);
                if sidestep_sign != 0.0 {
                    r_val = (r_val + sidestep_sign * 0.95).clamp(-1.0, 1.0);
                }
                if breakable_aim.is_some() && horiz_len < 64.0 {
                    f_val *= 0.25;
                }
                cmd.forward_move = (f_val * 127.0).round().clamp(-127.0, 127.0) as i8;
                cmd.right_move = (r_val * 127.0).round().clamp(-127.0, 127.0) as i8;
            }

            if prone_area && !in_water_mode && !on_ladder_mode {
                let om_toggled = offmesh_out.is_some_and(|om| om.toggle_prone);
                if om_toggled || (!obs.is_prone && self.traversal.offmesh.request_prone_toggle()) {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if crouch_area && !in_water_mode && !on_ladder_mode {
                cmd.up_move = -127;
                if obs.is_prone && self.traversal.offmesh.request_prone_toggle() {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if in_water_mode && !on_ladder_mode {
                cmd.up_move = water_out.up_move;
                if water_out.water_jump_exit {
                    cmd.forward_move = 127;
                }
            } else if let Some(om) = offmesh_out {
                if om.up_move != 0 {
                    cmd.up_move = om.up_move;
                }
                if om.toggle_prone {
                    cmd.wbuttons |= buttons::WBUTTON_PRONE;
                }
            } else if jump_over_prone && !on_ladder_mode {
                cmd.up_move = 127;
            }

            // Stand up from prone on normal ground before running (rate-limited rising edge).
            if obs.is_prone
                && !crouch_area
                && !prone_area
                && self.traversal.offmesh.request_prone_toggle()
            {
                cmd.wbuttons |= buttons::WBUTTON_PRONE;
            }

            let remaining_dist = self.remaining_path_distance(obs.origin);
            let offmesh_sprint = offmesh_out.is_some_and(|o| o.sprint);
            let sprint_allowed = !crouch_area
                && !prone_area
                && !on_ladder_mode
                && obs.water_level < 2
                && !obs.is_prone
                && cmd.forward_move > 64
                && (obs.urgent
                    || offmesh_sprint
                    || (!obs.in_combat && remaining_dist >= difficulty.sprint_min_distance()));

            if sprint_allowed {
                if (obs.urgent || offmesh_sprint) && obs.sprint_time_ms > 500 {
                    self.sprinting = true;
                } else if self.sprinting {
                    if obs.sprint_time_ms <= SPRINT_STOP_STAMINA_MS {
                        self.sprinting = false;
                    }
                } else if obs.sprint_time_ms >= SPRINT_RESUME_STAMINA_MS {
                    self.sprinting = true;
                }
            } else {
                self.sprinting = false;
            }

            if self.sprinting {
                cmd.buttons |= buttons::BUTTON_SPRINT;
            }
        } else if needs_surface {
            cmd.up_move = 127;
        }

        // Door activation (`+activate` pulsed every other tick so edge-triggered doors respond).
        if near_closed_door || doorway_area {
            self.door_pulse_toggle = !self.door_pulse_toggle;
            if self.door_pulse_toggle {
                cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
        } else {
            self.door_pulse_toggle = false;
        }

        if breakable_aim.is_some() && !water_out.suppress_non_waterproof_fire {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        } else if obs.ammo_in_clip <= 0 && obs.ammo_reserve > 0 && !obs.in_combat {
            cmd.wbuttons |= buttons::WBUTTON_RELOAD;
        }

        // The repath tick releases jump, so holding it on every other recovery tick
        // would trigger another hop on the same spot. Keep strafing and probing for
        // detours, but wait until we have left the obstacle before jumping again.
        let xy = obs.origin.truncate();
        if self.recovery_jump_origin.is_some_and(|start| {
            start.distance_squared(xy) >= (2.0 * WAYPOINT_REACH_RADIUS).powi(2)
        }) {
            self.recovery_jump_origin = None;
        }
        if let StuckRecoveryAction::JumpAndStrafe { strafe_sign } = stuck_action
            && !on_ladder_mode
        {
            cmd.right_move = strafe_sign.saturating_mul(127);
            if !crouch_area && !prone_area && !in_water_mode && self.recovery_jump_origin.is_none()
            {
                cmd.up_move = 127;
                self.recovery_jump_origin = Some(xy);
            }
            cmd.buttons &= !buttons::BUTTON_SPRINT;
        }

        if water_out.suppress_non_waterproof_fire {
            cmd.buttons &= !buttons::BUTTON_ATTACK;
        }

        LocomotionStepResult {
            cmd,
            stuck_action,
            repath_requested,
            reached_goal,
        }
    }

    fn remaining_path_distance(&self, origin: Vec3) -> f32 {
        let Some(path) = &self.path else {
            return 0.0;
        };
        let Some(first) = path.waypoints.get(self.waypoint_index) else {
            return 0.0;
        };
        let mut total = origin.distance(first.pos);
        for win in path.waypoints[self.waypoint_index..].windows(2) {
            total += win[0].pos.distance(win[1].pos);
        }
        total
    }
}

/// Computes id Tech 3 Z-up `(pitch_deg, yaw_deg)` looking from `from` toward `to`.
///
/// In id Tech 3, negative pitch looks upward (`+Z`) and positive pitch looks downward (`-Z`).
#[inline]
#[must_use]
pub fn look_angles_to(from: Vec3, to: Vec3) -> (f32, f32) {
    let d = to - from;
    let horiz = (d.x * d.x + d.y * d.y).sqrt();
    let yaw = if horiz > 1e-4 {
        d.y.atan2(d.x).to_degrees()
    } else {
        0.0
    };
    let pitch = if horiz > 1e-4 || d.z.abs() > 1e-4 {
        (-d.z.atan2(horiz).to_degrees()).clamp(-89.0, 89.0)
    } else {
        0.0
    };
    (pitch, yaw)
}

#[inline]
fn approach_angle_wrapped(current: f32, target: f32, max_step: f32) -> f32 {
    let delta = shortest_deg_delta(current, target);
    if delta.abs() <= max_step {
        target
    } else {
        current + delta.signum() * max_step
    }
}

#[inline]
fn approach_angle_clamped(current: f32, target: f32, max_step: f32) -> f32 {
    let delta = target - current;
    if delta.abs() <= max_step {
        target
    } else {
        current + delta.signum() * max_step
    }
}
