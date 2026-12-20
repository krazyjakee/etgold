//! Stateless strategic objective planner for non-territory `.egw` maps.

mod roles;

use std::collections::BTreeMap;

use glam::Vec3;

use super::super::scoring::{BotStrategicProfile, FIRE_SUPPORT_MIN_CLUSTER, TacticalRole};
use super::{
    EgwObjectiveAssignment, EgwObjectiveDirective, EgwObjectiveMap, EgwObjectiveSpec,
    ObjectiveTeamPosture,
};
use crate::bots::classic_modes::ArmedDynamite;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::objectives::{
    BotCaptureFlag, BotCarryableTask, BotMapObjective, ObjectiveEffect, ObjectiveKind,
};

/// Stateless strategic director fallback for non-territory `.egw` objective maps.
#[derive(Debug, Default, Clone)]
pub struct EgwObjectiveDirector;

pub(super) struct ActiveObjectiveEval<'a> {
    pub(super) spec: &'a EgwObjectiveSpec,
    pub(super) live: &'a BotMapObjective,
    pub(super) team_can_build: bool,
    pub(super) team_can_destroy: bool,
    pub(super) enemy_can_build: bool,
    pub(super) enemy_can_destroy: bool,
    pub(super) friendly_dynamite: Option<Vec3>,
    pub(super) has_enemy_dynamite: bool,
    pub(super) enemy_count_near: usize,
    pub(super) enemy_cluster_center: Option<Vec3>,
    pub(super) attack_score: f32,
    pub(super) defend_score: f32,
}

#[derive(Debug, Clone)]
pub(super) struct AssignedSapper {
    pub(super) client_num: i32,
    pub(super) origin: Vec3,
    pub(super) objective_index: usize,
    pub(super) objective_id: String,
    pub(super) objective_origin: Vec3,
    pub(super) perimeter_radius: f32,
    pub(super) is_win_objective: bool,
    pub(super) escort_count: usize,
}

pub(super) struct TeamPlanState<'a> {
    pub(super) map: &'a EgwObjectiveMap,
    pub(super) team: BotTeam,
    pub(super) posture: ObjectiveTeamPosture,
    pub(super) team_bots: Vec<&'a BotStrategicProfile>,
    pub(super) active: Vec<ActiveObjectiveEval<'a>>,
    pub(super) attack_indices: Vec<usize>,
    pub(super) defend_indices: Vec<usize>,
    pub(super) win_defense_threatened: bool,
    pub(super) assigned: BTreeMap<i32, EgwObjectiveAssignment>,
    pub(super) sappers: Vec<AssignedSapper>,
}

impl EgwObjectiveDirector {
    /// Plan coordinated attacker/defender assignments across all classes for every bot in `bots`
    /// belonging to `team` on a non-territory `.egw` objective map.
    #[must_use]
    pub fn plan_team(
        &self,
        map: &EgwObjectiveMap,
        team: BotTeam,
        bots: &[BotStrategicProfile],
        live_objectives: &[BotMapObjective],
        armed_dynamite: &[ArmedDynamite],
        enemy_positions: &[Vec3],
    ) -> Vec<EgwObjectiveAssignment> {
        self.plan_team_with_world(
            map,
            team,
            bots,
            live_objectives,
            armed_dynamite,
            enemy_positions,
            &[],
            &[],
        )
    }

    /// Full `.egw` objective strategic planner incorporating unlocked forward capture flags
    /// (`egw_capture_flag`) and carryable/dropoff objectives (`egw_carryable` -> `egw_dropoff_zone`).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn plan_team_with_world(
        &self,
        map: &EgwObjectiveMap,
        team: BotTeam,
        bots: &[BotStrategicProfile],
        live_objectives: &[BotMapObjective],
        armed_dynamite: &[ArmedDynamite],
        enemy_positions: &[Vec3],
        capture_flags: &[BotCaptureFlag],
        carryable_tasks: &[BotCarryableTask],
    ) -> Vec<EgwObjectiveAssignment> {
        let (Some(enemy_bot_team), Some(team_idx)) = (team.opposite(), team.team_index()) else {
            return Vec::new();
        };

        let mut team_bots: Vec<&BotStrategicProfile> =
            bots.iter().filter(|b| b.team == team).collect();
        if team_bots.is_empty()
            || (!map.has_objectives() && capture_flags.is_empty() && carryable_tasks.is_empty())
        {
            return Vec::new();
        }
        team_bots.sort_by_key(|b| b.client_num);

        let active = evaluate_active_objectives(
            map,
            team,
            team_idx,
            enemy_bot_team,
            live_objectives,
            armed_dynamite,
            enemy_positions,
        );
        if active.is_empty()
            && capture_flags.is_empty()
            && carryable_tasks.is_empty()
            && armed_dynamite.iter().all(|d| d.planter_team == team)
        {
            return Vec::new();
        }

        let attack_indices = sorted_attack_indices(&active);
        let defend_indices = sorted_defend_indices(&active);
        let win_defense_threatened = defend_indices.iter().any(|&i| {
            let a = &active[i];
            a.spec.is_primary() && (a.has_enemy_dynamite || a.enemy_count_near > 0)
        });

        let mut state = TeamPlanState {
            map,
            team,
            posture: map.team_posture(team),
            team_bots,
            active,
            attack_indices,
            defend_indices,
            win_defense_threatened,
            assigned: BTreeMap::new(),
            sappers: Vec::new(),
        };

        state.assign_defuse_interrupts(armed_dynamite);
        state.assign_carryable_carriers_and_returns(carryable_tasks);
        // A dropped item can time out. Send one runner before allocating specialists
        // or sending both nearest attackers to the first item still at home.
        state.assign_carryable_pickups(carryable_tasks, true);
        state.assign_engineer_tasks();
        state.assign_covert_satchels();
        state.assign_carryable_pickups(carryable_tasks, false);
        state.assign_capture_flags(capture_flags);
        state.assign_fire_support();
        state.assign_hint_spots();
        state.assign_escort_assault_defense();

        state.assigned.into_values().collect()
    }
}

fn evaluate_active_objectives<'a>(
    map: &'a EgwObjectiveMap,
    team: BotTeam,
    team_idx: usize,
    enemy_bot_team: BotTeam,
    live_objectives: &'a [BotMapObjective],
    armed_dynamite: &[ArmedDynamite],
    enemy_positions: &[Vec3],
) -> Vec<ActiveObjectiveEval<'a>> {
    let entity_team = team.to_entity_team();
    let enemy_entity_team = enemy_bot_team.to_entity_team();
    let enemy_idx = 1 - team_idx;
    let matched_live = map.match_live_objectives(live_objectives);

    let mut active: Vec<ActiveObjectiveEval<'a>> = Vec::new();
    for (spec, live_opt) in map.objectives.iter().zip(matched_live) {
        if !spec.enabled {
            continue;
        }
        let Some(live) = live_opt else {
            continue;
        };
        let team_can_build = live.buildable_by == entity_team;
        let team_can_destroy = live.destroyable_by[team_idx];
        let enemy_can_build = live.buildable_by == enemy_entity_team;
        let enemy_can_destroy = live.destroyable_by[enemy_idx];
        if !team_can_build && !team_can_destroy && !enemy_can_build && !enemy_can_destroy {
            continue;
        }

        let dyna_reach = live.radius + 256.0;
        let friendly_dynamite = armed_dynamite
            .iter()
            .find(|d| d.planter_team == team && live.distance_to(d.pos) <= dyna_reach)
            .map(|d| d.pos);
        let has_enemy_dynamite = armed_dynamite
            .iter()
            .any(|d| d.planter_team != team && live.distance_to(d.pos) <= dyna_reach);

        let threat_radius = spec.perimeter_radius + 400.0;
        let threat_radius_sq = threat_radius * threat_radius;
        let mut enemy_sum = Vec3::ZERO;
        let mut enemy_count_near = 0usize;
        for &epos in enemy_positions {
            if epos.is_finite() && epos.distance_squared(spec.origin) <= threat_radius_sq {
                enemy_sum += epos;
                enemy_count_near += 1;
            }
        }
        let enemy_cluster_center = (enemy_count_near >= FIRE_SUPPORT_MIN_CLUSTER)
            .then(|| enemy_sum / (enemy_count_near as f32));

        let order_penalty = if spec.is_stage_prerequisite && !spec.is_win_objective {
            (spec.order.saturating_sub(100).min(16) as f32) * 2.0
        } else {
            (spec.order.min(32) as f32) * 8.0
        };
        let attack_score = if team_can_build || team_can_destroy {
            let mut base = if spec.is_primary() {
                let is_primary_completion = (spec.kind == ObjectiveKind::Constructible
                    && team_can_build)
                    || (spec.kind == ObjectiveKind::Destructible && team_can_destroy);
                if is_primary_completion { 160.0 } else { 150.0 }
            } else {
                match spec.effect {
                    ObjectiveEffect::Bridge => 88.0,
                    ObjectiveEffect::CommandPost => 78.0,
                    ObjectiveEffect::VehicleDepot => 74.0,
                    ObjectiveEffect::RadarIntel => 70.0,
                    ObjectiveEffect::None => 65.0,
                }
            };
            if friendly_dynamite.is_some() && team_can_destroy {
                base *= 0.85;
            }
            (base - order_penalty).max(10.0) * spec.priority_weight
        } else {
            0.0
        };

        let defend_score = if enemy_can_destroy || enemy_can_build {
            let mut base = if spec.is_primary() { 160.0 } else { 65.0 };
            if has_enemy_dynamite {
                base += 65.0;
            }
            base += (enemy_count_near.min(6) as f32) * 10.0;
            (base - order_penalty).max(10.0) * spec.priority_weight
        } else {
            0.0
        };

        active.push(ActiveObjectiveEval {
            spec,
            live,
            team_can_build,
            team_can_destroy,
            enemy_can_build,
            enemy_can_destroy,
            friendly_dynamite,
            has_enemy_dynamite,
            enemy_count_near,
            enemy_cluster_center,
            attack_score,
            defend_score,
        });
    }
    active
}

fn sorted_attack_indices(active: &[ActiveObjectiveEval<'_>]) -> Vec<usize> {
    let mut indices: Vec<usize> = active
        .iter()
        .enumerate()
        .filter(|(_, a)| a.team_can_build || a.team_can_destroy)
        .map(|(i, _)| i)
        .collect();
    indices.sort_by(|&a, &b| {
        active[b]
            .attack_score
            .total_cmp(&active[a].attack_score)
            .then_with(|| active[a].spec.order.cmp(&active[b].spec.order))
            .then_with(|| active[a].spec.index.cmp(&active[b].spec.index))
    });
    indices
}

fn sorted_defend_indices(active: &[ActiveObjectiveEval<'_>]) -> Vec<usize> {
    let mut indices: Vec<usize> = active
        .iter()
        .enumerate()
        .filter(|(_, a)| a.enemy_can_destroy || a.enemy_can_build)
        .map(|(i, _)| i)
        .collect();
    indices.sort_by(|&a, &b| {
        active[b]
            .defend_score
            .total_cmp(&active[a].defend_score)
            .then_with(|| active[a].spec.order.cmp(&active[b].spec.order))
            .then_with(|| active[a].spec.index.cmp(&active[b].spec.index))
    });
    indices
}

impl TeamPlanState<'_> {
    /// Highest-priority Engineer defuse interrupt for hostile armed dynamite (no 6000u cap).
    fn assign_defuse_interrupts(&mut self, armed_dynamite: &[ArmedDynamite]) {
        let mut hostile_dyna: Vec<&ArmedDynamite> = armed_dynamite
            .iter()
            .filter(|d| d.planter_team != self.team)
            .collect();
        hostile_dyna.sort_by_key(|d| d.fuse_remaining_ms);
        for dyna in hostile_dyna {
            let best_eng = self
                .team_bots
                .iter()
                .filter(|b| {
                    !self.assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer
                })
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(dyna.pos)
                        .total_cmp(&b.origin.distance_squared(dyna.pos))
                });
            if let Some(bot) = best_eng {
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Defend,
                        posture: self.posture,
                        priority: 220.0,
                        directive: EgwObjectiveDirective::DefuseDynamite {
                            dynamite_pos: dyna.pos,
                            fuse_remaining_ms: dyna.fuse_remaining_ms,
                        },
                    },
                );
            }
        }
    }

    pub(super) fn assign_single_engineer(&mut self, eval_idx: usize) -> bool {
        let eval = &self.active[eval_idx];
        let best_eng = self
            .team_bots
            .iter()
            .filter(|b| !self.assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
            .min_by(|a, b| {
                a.origin
                    .distance_squared(eval.spec.origin)
                    .total_cmp(&b.origin.distance_squared(eval.spec.origin))
            });
        let Some(bot) = best_eng else {
            return false;
        };
        let work_pos = eval.live.closest_point(bot.origin);
        let (role, directive) = if eval.team_can_build {
            let role = if eval.spec.is_primary() && eval.spec.kind == ObjectiveKind::Constructible {
                TacticalRole::Attack
            } else {
                TacticalRole::EngineerSupport
            };
            (
                role,
                EgwObjectiveDirective::BuildObjective {
                    objective_id: eval.spec.id.clone(),
                    objective_index: eval.spec.index,
                    work_pos,
                    is_win_objective: eval.spec.is_primary(),
                },
            )
        } else {
            (
                TacticalRole::Sabotage,
                EgwObjectiveDirective::DestroyObjective {
                    objective_id: eval.spec.id.clone(),
                    objective_index: eval.spec.index,
                    work_pos,
                    is_win_objective: eval.spec.is_primary(),
                    satchel_ok: eval.spec.satchel,
                },
            )
        };
        self.assigned.insert(
            bot.client_num,
            EgwObjectiveAssignment {
                client_num: bot.client_num,
                role,
                posture: self.posture,
                priority: eval.attack_score + 20.0,
                directive,
            },
        );
        self.sappers.push(AssignedSapper {
            client_num: bot.client_num,
            origin: bot.origin,
            objective_index: eval.spec.index,
            objective_id: eval.spec.id.clone(),
            objective_origin: eval.spec.origin,
            perimeter_radius: eval.spec.perimeter_radius,
            is_win_objective: eval.spec.is_primary(),
            escort_count: 0,
        });
        true
    }

    /// Return the closest two unassigned clients and the total number available.
    fn nearest_unassigned(&self, pos: Vec3) -> ([Option<i32>; 2], usize) {
        let mut nearest: [Option<(f32, i32)>; 2] = [None; 2];
        let mut available = 0;
        for bot in &self.team_bots {
            if self.assigned.contains_key(&bot.client_num) {
                continue;
            }
            available += 1;
            let dist = bot.origin.distance_squared(pos);
            // Team order is by client number. A strict comparison preserves ties.
            if nearest[0].is_none_or(|(d, _)| dist.total_cmp(&d).is_lt()) {
                nearest[1] = nearest[0];
                nearest[0] = Some((dist, bot.client_num));
            } else if nearest[1].is_none_or(|(d, _)| dist.total_cmp(&d).is_lt()) {
                nearest[1] = Some((dist, bot.client_num));
            }
        }
        (nearest.map(|entry| entry.map(|(_, id)| id)), available)
    }

    /// Assign active friendly carryable holders to deliver immediately, and nearby defenders to
    /// return dropped or stolen enemy carryables.
    fn assign_carryable_carriers_and_returns(&mut self, carryable_tasks: &[BotCarryableTask]) {
        let my_entity_team = self.team.to_entity_team();
        for task in carryable_tasks {
            let is_win = self.map.is_win_id(&task.dropoff_id) || self.map.is_win_id(&task.id);
            if let Some(carrier_cid) = task.carrier_client_num
                && task.carrier_team == Some(my_entity_team)
                && self.team_bots.iter().any(|b| b.client_num == carrier_cid)
            {
                self.assigned.insert(
                    carrier_cid,
                    EgwObjectiveAssignment {
                        client_num: carrier_cid,
                        role: TacticalRole::Attack,
                        posture: self.posture,
                        priority: 215.0,
                        directive: EgwObjectiveDirective::DeliverCarryable {
                            carryable_id: task.id.clone(),
                            dropoff_id: task.dropoff_id.clone(),
                            dropoff_pos: task.dropoff_pos,
                            is_win_objective: is_win,
                        },
                    },
                );
                continue;
            }
            let enemy_carrying = task.carrier_team.is_some_and(|t| t != my_entity_team);
            let defend_dropped =
                task.dropped && task.allowed_team.is_some_and(|t| t != my_entity_team);
            if enemy_carrying || defend_dropped {
                let (candidates, _) = self.nearest_unassigned(task.pos);
                for client_num in candidates.into_iter().flatten() {
                    self.assigned.insert(
                        client_num,
                        EgwObjectiveAssignment {
                            client_num,
                            role: TacticalRole::Defend,
                            posture: self.posture,
                            priority: if defend_dropped { 195.0 } else { 180.0 },
                            directive: EgwObjectiveDirective::ReturnCarryable {
                                carryable_id: task.id.clone(),
                                item_pos: task.pos,
                                is_win_objective: is_win,
                            },
                        },
                    );
                }
            }
        }
    }

    /// Assign unassigned attackers to pick up unlocked, uncarried `egw_carryable` items.
    fn assign_carryable_pickups(&mut self, carryable_tasks: &[BotCarryableTask], dropped: bool) {
        let my_entity_team = self.team.to_entity_team();
        let mut pickups: Vec<_> = carryable_tasks
            .iter()
            .filter(|t| {
                t.dropped == dropped
                    && t.carrier_client_num.is_none()
                    && t.allowed_team.is_none_or(|team| team == my_entity_team)
            })
            .collect();
        if dropped && pickups.len() > 1 {
            let distance = |task: &BotCarryableTask| {
                self.team_bots
                    .iter()
                    .filter(|bot| !self.assigned.contains_key(&bot.client_num))
                    .map(|bot| bot.origin.distance_squared(task.pos))
                    .fold(f32::INFINITY, f32::min)
            };
            pickups.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
        }
        for task in pickups {
            let is_win = self.map.is_win_id(&task.dropoff_id) || self.map.is_win_id(&task.id);
            let (candidates, _) = self.nearest_unassigned(task.pos);
            let runners = if dropped { 1 } else { 2 };
            for client_num in candidates.into_iter().flatten().take(runners) {
                self.assigned.insert(
                    client_num,
                    EgwObjectiveAssignment {
                        client_num,
                        role: TacticalRole::Attack,
                        posture: self.posture,
                        priority: if dropped {
                            195.0
                        } else if is_win {
                            158.0
                        } else {
                            115.0
                        },
                        directive: EgwObjectiveDirective::CollectCarryable {
                            carryable_id: task.id.clone(),
                            pickup_pos: task.pos,
                            is_win_objective: is_win,
                        },
                    },
                );
            }
        }
    }

    /// Assign 1–2 unassigned bots to contest unlocked `egw_capture_flag` forward spawns not owned
    /// by this team.
    fn assign_capture_flags(&mut self, capture_flags: &[BotCaptureFlag]) {
        let my_entity_team = self.team.to_entity_team();
        for flag in capture_flags {
            if flag.owner == my_entity_team {
                continue;
            }
            let (candidates, available) = self.nearest_unassigned(flag.pos);
            if available == 0 {
                break;
            }
            let count = if available >= 4 { 2 } else { 1 };
            for client_num in candidates.into_iter().flatten().take(count) {
                self.assigned.insert(
                    client_num,
                    EgwObjectiveAssignment {
                        client_num,
                        role: TacticalRole::Attack,
                        posture: self.posture,
                        priority: 122.0,
                        directive: EgwObjectiveDirective::CaptureFlag {
                            flag_id: flag.id.clone(),
                            position: flag.pos,
                        },
                    },
                );
            }
        }
    }
}
