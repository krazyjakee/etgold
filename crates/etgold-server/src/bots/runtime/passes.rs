mod tactical;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use etgold_physics::bg_classes::{WP_MORTAR, WP_MORTAR2};
use etgold_physics::{CollisionWorld, WeaponState};
use glam::Vec3;

use super::observation::{BotPlayerObservation, BotWorldContext};
use super::vfs_load::{build_enemy_clusters, directive_target_pos};
use super::{AssistTarget, BotRuntime, HUMAN_ASSIST_DURATION_MS, HumanSquadRequest, SlotIndexMap};
use crate::bots::locomotion::LocalObstacle;
use crate::bots::objectives::{
    BotStrategicProfile, EgwObjectiveAssignment, EgwObjectiveDirective, ObjectiveDirectiveKind,
    SectorDefenseAsset,
};
use crate::bots::path::BotTeam;
use crate::bots::perception::{
    BotPosture, CollisionWorldLos, LosChecker, PerceptionObserver, VisibleCandidate,
};
use crate::bots::scheduler::{SpatialEntry, spatial_flags};
use crate::bots::squad::{
    FireteamSyncStatus, HumanRequestAction, VoiceMacro, evaluate_human_request_response,
};
use crate::bots::vehicles::TRUCK_DISMOUNT_DIST;
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

/// Budgeted [`LosChecker`] capping per-bot traces to the count allocated by
/// [`crate::bots::scheduler::BotScheduler`].
struct BudgetedLos<'a> {
    inner: CollisionWorldLos<'a>,
    remaining: Cell<usize>,
}

impl<'a> BudgetedLos<'a> {
    fn new(world: &'a dyn CollisionWorld, pass_entity_num: i32, budget: usize) -> Self {
        Self {
            inner: CollisionWorldLos::with_pass_entity(world, pass_entity_num),
            remaining: Cell::new(budget),
        }
    }
}

impl LosChecker for BudgetedLos<'_> {
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
        let left = self.remaining.get();
        if left == 0 {
            return false;
        }
        self.remaining.set(left - 1);
        self.inner.has_clear_los(start, end)
    }
}

impl BotRuntime {
    pub(super) fn rebuild_spatial_grid(&mut self, ctx: &BotWorldContext<'_>) {
        self.spatial_grid.clear();
        self.max_hazard_radius = 0.0;
        self.max_vehicle_hull_radius = 0.0;
        for p in ctx.players {
            let mut flags = 0u32;
            if p.alive {
                flags |= spatial_flags::PLAYER_ALIVE;
            } else if p.wounded {
                flags |= spatial_flags::PLAYER_WOUNDED;
            } else {
                continue;
            }
            self.spatial_grid.insert(SpatialEntry {
                id: p.slot_idx,
                team: p.team,
                pos: p.origin,
                flags,
            });
        }
        for (idx, v) in ctx.vehicles.iter().enumerate() {
            if !v.move_state.destroyed && v.health > 0 {
                let hull_r = v.spec.hull_mins.abs().max(v.spec.hull_maxs.abs()).length();
                if hull_r.is_finite() && hull_r > self.max_vehicle_hull_radius {
                    self.max_vehicle_hull_radius = hull_r;
                }
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::from_entity_team(v.team),
                    pos: v.move_state.origin,
                    flags: spatial_flags::VEHICLE,
                });
            }
        }
        for (idx, h) in ctx.hazards.iter().enumerate() {
            let r = h.effective_radius();
            if r.is_finite() && r > self.max_hazard_radius {
                self.max_hazard_radius = r;
            }
            self.spatial_grid.insert(SpatialEntry {
                id: idx,
                team: BotTeam::Spectator,
                pos: h.origin,
                flags: spatial_flags::HAZARD,
            });
        }
        for (idx, pk) in ctx.pickups.iter().enumerate() {
            if pk.available {
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::Spectator,
                    pos: pk.origin,
                    flags: spatial_flags::PICKUP,
                });
            }
        }
    }

    pub(super) fn run_territory_strategic_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        engine: &TerritoryEngine,
        player_by_slot: &SlotIndexMap,
    ) {
        let mut profiles = std::mem::take(&mut self.strategic_profiles_scratch);
        profiles.clear();
        for agent in self.manager.agents() {
            let Some(p_idx) = player_by_slot.get(agent.client_num) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if !obs.alive {
                continue;
            }
            let cid = agent.client_num as i32;
            let ft = engine.fireteams.fireteam_of(cid);
            let has_mortar = obs.has_weapon(WP_MORTAR) || obs.has_weapon(WP_MORTAR2);
            profiles.push(BotStrategicProfile {
                client_num: cid,
                team: agent.team,
                class: obs.class,
                origin: obs.origin,
                fireteam_id: ft.map(|f| f.id),
                is_fireteam_leader: ft.is_some_and(|f| f.leader_client_num == cid),
                has_mortar,
            });
        }

        for team in [BotTeam::Axis, BotTeam::Allies] {
            let Some(enemy_team) = team.opposite() else {
                continue;
            };
            let enemy_clusters = build_enemy_clusters(engine, enemy_team, ctx.players);
            // MG42 emplacements are crewed by `mg42.plan_team` below (feeding them here too would
            // double-assign gunners); maps carry no overwatch / mine-approach data yet.
            let defense_assets: [SectorDefenseAsset; 0] = [];
            let mut assignments = self.territory_director.plan_team(
                engine,
                team,
                ctx.level_time_ms,
                &profiles,
                &defense_assets,
                &enemy_clusters,
            );
            // Native MG42 gunner jobs for idle defenders (R4); rewrites gunners' assignments.
            self.mg42.plan_team(
                engine,
                team,
                ctx.level_time_ms,
                &profiles,
                ctx.players,
                ctx.mg42_emplacements,
                &mut assignments,
            );
            let entity_team = team.to_entity_team();
            for assignment in assignments {
                if let Ok(slot) = usize::try_from(assignment.client_num) {
                    let driver_origin = player_by_slot.get(slot).and_then(|p_idx| {
                        let obs = &ctx.players[p_idx];
                        (obs.alive && obs.seat.is_some_and(|s| s.seat_index == 0))
                            .then_some(obs.origin)
                    });
                    let brain = self.brains.entry(slot).or_default();
                    let keep_prev = driver_origin
                        .zip(brain.territory_assignment.as_ref())
                        .is_some_and(|(origin, prev)| {
                            assignment.priority <= prev.priority + 35.0
                                && directive_target_pos(&prev.directive).distance(origin)
                                    > TRUCK_DISMOUNT_DIST
                                && match prev.directive {
                                    ObjectiveDirectiveKind::CapturePoint {
                                        region_index,
                                        point_index,
                                        ..
                                    } => engine.region(region_index).is_some_and(|r| {
                                        r.active
                                            && r.owner != entity_team
                                            && r.capture_points
                                                .iter()
                                                .find(|pt| pt.point_index == point_index)
                                                .is_none_or(|pt| pt.owner != entity_team)
                                    }),
                                    ObjectiveDirectiveKind::DefendSector {
                                        region_index, ..
                                    } => engine
                                        .region(region_index)
                                        .is_some_and(|r| r.active && r.owner == entity_team),
                                    _ => false,
                                }
                        });
                    if !keep_prev {
                        brain.territory_assignment = Some(assignment);
                    }
                }
            }
        }
        self.strategic_profiles_scratch = profiles;
    }

    pub(super) fn run_egw_objective_strategic_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &SlotIndexMap,
    ) {
        let Some(obj_map) = self.egw_objective_map.as_ref() else {
            return;
        };

        let mut profiles = std::mem::take(&mut self.strategic_profiles_scratch);
        profiles.clear();
        for agent in self.manager.agents() {
            let Some(p_idx) = player_by_slot.get(agent.client_num) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if !obs.alive {
                continue;
            }
            let has_mortar = obs.has_weapon(WP_MORTAR) || obs.has_weapon(WP_MORTAR2);
            profiles.push(BotStrategicProfile {
                client_num: agent.client_num as i32,
                team: agent.team,
                class: obs.class,
                origin: obs.origin,
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar,
            });
        }

        let mut prev_driver_assigns: HashMap<usize, EgwObjectiveAssignment> = HashMap::new();
        for (&slot, brain) in &mut self.brains {
            let is_driver = player_by_slot.get(slot).is_some_and(|p_idx| {
                let obs = &ctx.players[p_idx];
                obs.alive && obs.seat.is_some_and(|s| s.seat_index == 0)
            });
            if is_driver
                && let Some(prev) = brain.objective_assignment.take()
                && matches!(
                    prev.directive,
                    EgwObjectiveDirective::AssaultObjective { .. }
                        | EgwObjectiveDirective::DefendObjective { .. }
                        | EgwObjectiveDirective::CaptureFlag { .. }
                        | EgwObjectiveDirective::CollectCarryable { .. }
                        | EgwObjectiveDirective::DeliverCarryable { .. }
                )
            {
                prev_driver_assigns.insert(slot, prev);
            } else {
                brain.objective_assignment = None;
            }
        }

        for team in [BotTeam::Axis, BotTeam::Allies] {
            let Some(enemy_team) = team.opposite() else {
                continue;
            };
            let enemy_positions: Vec<Vec3> = ctx
                .players
                .iter()
                .filter(|p| p.alive && p.team == enemy_team)
                .map(|p| p.origin)
                .collect();
            let assignments = self.egw_objective_director.plan_team_with_world(
                obj_map,
                team,
                &profiles,
                ctx.map_objectives,
                ctx.armed_dynamite,
                &enemy_positions,
                ctx.capture_flags,
                ctx.carryable_tasks,
            );
            let active_labels: HashSet<String> = assignments
                .iter()
                .map(|a| a.directive.target_label().to_owned())
                .collect();
            for assignment in assignments {
                if let Ok(slot) = usize::try_from(assignment.client_num) {
                    let chosen = if let Some(prev) = prev_driver_assigns.remove(&slot)
                        && let Some(p_idx) = player_by_slot.get(slot)
                        && assignment.priority <= prev.priority + 35.0
                        && prev
                            .directive
                            .target_pos()
                            .distance(ctx.players[p_idx].origin)
                            > TRUCK_DISMOUNT_DIST
                        && active_labels.contains(prev.directive.target_label())
                    {
                        prev
                    } else {
                        assignment
                    };
                    let brain = self.brains.entry(slot).or_default();
                    brain.objective_assignment = Some(chosen);
                }
            }
        }
        self.strategic_profiles_scratch = profiles;
    }

    pub(super) fn sync_bot_fireteams(
        &mut self,
        ctx: &BotWorldContext<'_>,
        fireteams: &mut ExpandedFireteamManager,
    ) -> bool {
        let mut connected_humans_dense = [false; crate::config::NATIVE_MAX_CLIENTS];
        let mut has_overflow_human = false;
        for p in ctx.players {
            if !p.is_bot {
                if let Some(flag) = connected_humans_dense.get_mut(p.slot_idx) {
                    *flag = true;
                } else {
                    has_overflow_human = true;
                }
            }
        }
        let mut changed = false;
        for (&slot, brain) in &mut self.brains {
            if brain.fireteam.fireteam_id.is_some() {
                let status = brain
                    .fireteam
                    .sync_membership(fireteams, slot as i32, |cid| {
                        usize::try_from(cid).ok().is_some_and(|idx| {
                            if let Some(&present) = connected_humans_dense.get(idx) {
                                present
                            } else {
                                has_overflow_human
                                    && ctx.players.iter().any(|p| !p.is_bot && p.slot_idx == idx)
                            }
                        })
                    });
                if !matches!(
                    status,
                    FireteamSyncStatus::NotInFireteam | FireteamSyncStatus::Active { .. }
                ) {
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn process_human_requests(
        &mut self,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &SlotIndexMap,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        let requests = std::mem::take(&mut self.pending_human_requests);
        if requests.is_empty() {
            return;
        }
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        for (team, req) in requests {
            let mut best_slot: Option<(f32, usize, HumanRequestAction)> = None;
            for agent in self.manager.agents() {
                if agent.team != team {
                    continue;
                }
                let Some(p_idx) = player_by_slot.get(agent.client_num) else {
                    continue;
                };
                let obs = &ctx.players[p_idx];
                if !obs.alive {
                    continue;
                }
                let allow_switch = !agent.manually_added
                    && self
                        .brains
                        .get(&agent.client_num)
                        .is_none_or(|b| b.pending_class.is_none());
                if let Some(action) =
                    evaluate_human_request_response(obs.class, obs.origin, &req, allow_switch)
                {
                    let dist = match action {
                        HumanRequestAction::AssistTeammate { target_pos, .. } => {
                            obs.origin.distance(target_pos)
                        }
                        HumanRequestAction::QueueClassSwitch { .. } => 0.0,
                    };
                    if best_slot.is_none_or(|(best_d, _, _)| dist < best_d) {
                        best_slot = Some((dist, agent.client_num, action));
                    }
                }
            }

            if let Some((_, slot, action)) = best_slot {
                match action {
                    HumanRequestAction::AssistTeammate {
                        target_client_num,
                        target_pos,
                        ack_macro,
                    } => {
                        let target = match req {
                            HumanSquadRequest::FollowMe { .. }
                            | HumanSquadRequest::CoverMe { .. } => {
                                AssistTarget::Escort(target_client_num as usize)
                            }
                            _ => AssistTarget::Support(target_pos),
                        };
                        let brain = self.brains.entry(slot).or_default();
                        brain.pending_human_assist = Some((
                            target,
                            ctx.level_time_ms.saturating_add(HUMAN_ASSIST_DURATION_MS),
                        ));
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                    HumanRequestAction::QueueClassSwitch {
                        target_class,
                        ack_macro,
                    } => {
                        self.brains.entry(slot).or_default().pending_class = Some(target_class);
                        extra_commands
                            .entry(slot)
                            .or_default()
                            .push(format!("class {}", target_class.et_class_cmd_arg()));
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn run_perception_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        perception_bots: &[usize],
        player_by_slot: &SlotIndexMap,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        if perception_bots.is_empty() {
            return;
        }
        let difficulty = self.manager.config.difficulty;
        let total_players = ctx.players.len();
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        // Collect broadphase candidate counts first so `allocate_los_budgets` distributes traces
        // fairly across scheduled bots, reusing flat contiguous scratch buffers.
        let mut cands_flat = std::mem::take(&mut self.perception_cands_flat_scratch);
        cands_flat.clear();
        let mut spans = std::mem::take(&mut self.perception_spans_scratch);
        spans.clear();
        let mut los_requests = std::mem::take(&mut self.los_requests_scratch);
        los_requests.clear();

        for &slot in perception_bots {
            let Some(p_idx) = player_by_slot.get(slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if !obs.alive {
                self.release_vehicle_seat_reservation(slot);
                continue;
            }
            let view_range = if obs.zoomed { 5_200.0 } else { 2_400.0 };
            self.spatial_grid.query_radius_any(
                obs.origin,
                view_range,
                spatial_flags::PLAYER_ALIVE | spatial_flags::VEHICLE,
                &mut self.spatial_scratch,
            );

            let start_idx = cands_flat.len();
            for entry in &self.spatial_scratch {
                if entry.team == obs.team || entry.team == BotTeam::Spectator {
                    continue;
                }
                if (entry.flags & spatial_flags::PLAYER_ALIVE) != 0 {
                    if entry.id == slot {
                        continue;
                    }
                    let Some(other_idx) = player_by_slot.get(entry.id) else {
                        continue;
                    };
                    let other = &ctx.players[other_idx];
                    if !other.alive {
                        continue;
                    }
                    // Enclosed vehicle crew (e.g. Tank driver seat 0) cannot be shot with small
                    // arms; the vehicle hull itself is emitted as the `is_vehicle: true` candidate
                    // below so bots use explosives/grenades or avoid armored hulls instead of
                    // spraying bullets.
                    if let Some(seat) = other.seat
                        && ctx
                            .vehicles
                            .iter()
                            .find(|v| {
                                v.entity_num == seat.vehicle_entity_num && !v.move_state.destroyed
                            })
                            .and_then(|v| v.spec.seats.get(usize::from(seat.seat_index)))
                            .is_some_and(|s| !s.exposed)
                    {
                        continue;
                    }
                    cands_flat.push(VisibleCandidate {
                        entity_id: other.slot_idx as i32,
                        team: other.team,
                        origin: other.origin,
                        velocity: other.velocity,
                        posture: other.posture,
                        is_vehicle: false,
                        disguised_as_friendly: other.disguised_covert,
                        suspicious_action: other.weaponstate == WeaponState::Firing as i32,
                        carrying_objective: false,
                        near_primary_objective: false,
                        invulnerable: other.invulnerable,
                        fired_since_spawn: !other.invulnerable,
                        health: other.health,
                    });
                } else if (entry.flags & spatial_flags::VEHICLE) != 0
                    && let Some(v) = ctx.vehicles.get(entry.id)
                    && !v.move_state.destroyed
                    && v.health > 0
                {
                    cands_flat.push(VisibleCandidate {
                        entity_id: v.entity_num,
                        team: entry.team,
                        origin: v.move_state.origin,
                        velocity: v.move_state.velocity,
                        posture: BotPosture::Standing,
                        is_vehicle: true,
                        disguised_as_friendly: false,
                        suspicious_action: true,
                        carrying_objective: false,
                        near_primary_objective: false,
                        invulnerable: false,
                        fired_since_spawn: true,
                        health: v.health,
                    });
                }
            }
            let end_idx = cands_flat.len();

            los_requests.push((slot, end_idx - start_idx));
            spans.push((slot, start_idx, end_idx));
        }

        let mut granted = std::mem::take(&mut self.los_granted_scratch);
        self.scheduler
            .allocate_los_budgets_into(&los_requests, &mut granted);
        self.los_requests_scratch = los_requests;
        let mut budget_dense = [0usize; crate::config::NATIVE_MAX_CLIENTS];
        for &(slot, budget) in &granted {
            if let Some(entry) = budget_dense.get_mut(slot) {
                *entry = budget;
            }
        }
        // Hoist `make_contiguous` above the per-bot perception loop so `sensory_events` is
        // linearized at most once per tick.
        let _ = self.sensory_events.make_contiguous();

        for &(slot, start_idx, end_idx) in &spans {
            let Some(p_idx) = player_by_slot.get(slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let los_budget = budget_dense.get(slot).copied().unwrap_or_else(|| {
                granted
                    .iter()
                    .find_map(|&(s, b)| (s == slot).then_some(b))
                    .unwrap_or(0)
            });
            let los = BudgetedLos::new(ctx.world, slot as i32, los_budget);
            let perc_obs = PerceptionObserver {
                server_time_ms: ctx.level_time_ms,
                entity_id: slot as i32,
                team: obs.team,
                origin: obs.origin,
                view_angles: obs.view_angles,
                posture: obs.posture,
                zoomed: obs.zoomed,
                difficulty,
                total_players,
            };
            // Deterministic pseudo-random roll in [0.0, 1.0) without global RNG state.
            let hash = (ctx.tick.wrapping_mul(6364136223846793005))
                ^ ((slot as u64).wrapping_mul(1442695040888963407));
            let disguise_roll = ((hash >> 40) as f32) / ((1u32 << 24) as f32);

            let prev_blown_count = self
                .brains
                .get(&slot)
                .map_or(0, |b| b.perception.targets().len());
            let (sensory_slice, _) = self.sensory_events.as_slices();
            let brain = self.brains.entry(slot).or_default();
            let unread = self.sensory_sequence.wrapping_sub(brain.sensory_cursor);
            let start = sensory_slice.len().saturating_sub(unread as usize);
            brain.sensory_cursor = self.sensory_sequence;
            let best = brain.perception.update(
                &perc_obs,
                &cands_flat[start_idx..end_idx],
                ctx.smoke_clouds,
                &sensory_slice[start..],
                &los,
                disguise_roll,
            );
            if let Some(target) = best
                && brain.perception.is_disguise_blown(target.entity_id)
                && brain.perception.targets().len() > prev_blown_count
            {
                self.try_queue_voice_macro(
                    slot,
                    obs.team,
                    active_bots,
                    VoiceMacro::EnemyDisguised,
                    ctx.level_time_ms,
                    now_u64,
                    true,
                    extra_commands,
                );
            }
        }
        self.los_granted_scratch = granted;
        self.perception_spans_scratch = spans;
        self.perception_cands_flat_scratch = cands_flat;
    }

    pub(super) fn collect_local_obstacles_into(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        player_by_slot: &SlotIndexMap,
        players: &[BotPlayerObservation],
        out: &mut Vec<LocalObstacle>,
    ) {
        out.clear();
        self.spatial_grid.query_radius(
            obs.origin,
            128.0,
            spatial_flags::PLAYER_ALIVE,
            &mut self.spatial_scratch,
        );
        for entry in &self.spatial_scratch {
            if entry.id == slot {
                continue;
            }
            let Some(other_idx) = player_by_slot.get(entry.id) else {
                continue;
            };
            let other = &players[other_idx];
            if other.posture == BotPosture::Prone {
                out.push(LocalObstacle::PronePlayer {
                    pos: other.origin,
                    radius: 24.0,
                });
            } else if other.team == obs.team {
                out.push(LocalObstacle::BlockingTeammate {
                    pos: other.origin,
                    radius: 18.0,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_voice_macro(
        &mut self,
        slot: usize,
        team: BotTeam,
        active_bots: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        now_u64: u64,
        urgent: bool,
    ) -> Option<&'static str> {
        let team_bots = match team {
            BotTeam::Axis => self.manager.team_counts().0,
            BotTeam::Allies => self.manager.team_counts().1,
            BotTeam::Spectator => 0,
        };
        if !self.voice_throttle.try_emit(team, slot, team_bots, now_u64) {
            return None;
        }
        self.voice_limiter
            .try_emit(slot, team, active_bots, macro_kind, now_ms, urgent)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_queue_voice_macro(
        &mut self,
        slot: usize,
        team: BotTeam,
        active_bots: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        now_u64: u64,
        urgent: bool,
        out: &mut HashMap<usize, Vec<String>>,
    ) {
        if let Some(cmd) =
            self.try_emit_voice_macro(slot, team, active_bots, macro_kind, now_ms, now_u64, urgent)
        {
            out.entry(slot).or_default().push(cmd.to_owned());
        }
    }
}
