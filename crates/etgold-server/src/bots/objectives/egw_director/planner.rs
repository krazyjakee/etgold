//! Stateless strategic objective planner for non-territory `.egw` maps.

use std::collections::{BTreeMap, HashMap};

use etgold_physics::bg_classes::{WP_BINOCULARS, WP_MORTAR, WP_SMOKE_MARKER};
use glam::{Vec2, Vec3};

use super::super::scoring::{BotStrategicProfile, FIRE_SUPPORT_MIN_CLUSTER, TacticalRole};
use super::{
    EgwObjectiveAssignment, EgwObjectiveDirective, EgwObjectiveMap, EgwObjectiveSpec,
    ObjectiveTeamPosture,
};
use crate::bots::classes::DYNAMITE_SAFE_DISTANCE;
use crate::bots::classic_modes::{ArmedDynamite, BotHintSpot, BotHintSpotKind};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::objectives::{
    BotCaptureFlag, BotCarryableTask, BotMapObjective, ObjectiveEffect, ObjectiveKind,
};

/// Golden angle in radians (~137.5°) for uniform low-discrepancy angular distribution around an
/// objective assault or defensive perimeter ring.
const GOLDEN_ANGLE_RAD: f32 = 2.399_963_2;

/// Stateless strategic director fallback for non-territory `.egw` objective maps.
#[derive(Debug, Default, Clone)]
pub struct EgwObjectiveDirector;

struct ActiveObjectiveEval<'a> {
    spec: &'a EgwObjectiveSpec,
    live: &'a BotMapObjective,
    team_can_build: bool,
    team_can_destroy: bool,
    enemy_can_build: bool,
    enemy_can_destroy: bool,
    friendly_dynamite: Option<Vec3>,
    has_enemy_dynamite: bool,
    enemy_count_near: usize,
    enemy_cluster_center: Option<Vec3>,
    attack_score: f32,
    defend_score: f32,
}

#[derive(Debug, Clone)]
struct AssignedSapper {
    client_num: i32,
    origin: Vec3,
    objective_index: usize,
    objective_id: String,
    objective_origin: Vec3,
    perimeter_radius: f32,
    is_win_objective: bool,
    escort_count: usize,
}

struct TeamPlanState<'a> {
    map: &'a EgwObjectiveMap,
    team: BotTeam,
    posture: ObjectiveTeamPosture,
    team_bots: Vec<&'a BotStrategicProfile>,
    active: Vec<ActiveObjectiveEval<'a>>,
    attack_indices: Vec<usize>,
    defend_indices: Vec<usize>,
    win_defense_threatened: bool,
    assigned: BTreeMap<i32, EgwObjectiveAssignment>,
    sappers: Vec<AssignedSapper>,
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
        let Some(enemy_bot_team) = team.opposite() else {
            return Vec::new();
        };
        let team_idx = match team {
            BotTeam::Axis => 0,
            BotTeam::Allies => 1,
            BotTeam::Spectator => return Vec::new(),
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
        state.assign_engineer_tasks();
        state.assign_covert_satchels();
        state.assign_carryable_pickups(carryable_tasks);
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

        let order_penalty = if spec.is_win_objective {
            (spec.order.min(32) as f32) * 8.0
        } else if spec.is_stage_prerequisite {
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

    fn assign_single_engineer(&mut self, eval_idx: usize) -> bool {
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
                let mut candidates: Vec<&BotStrategicProfile> = self
                    .team_bots
                    .iter()
                    .copied()
                    .filter(|b| !self.assigned.contains_key(&b.client_num))
                    .collect();
                candidates.sort_by(|a, b| {
                    a.origin
                        .distance_squared(task.pos)
                        .total_cmp(&b.origin.distance_squared(task.pos))
                });
                for bot in candidates.into_iter().take(2) {
                    self.assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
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
    fn assign_carryable_pickups(&mut self, carryable_tasks: &[BotCarryableTask]) {
        let my_entity_team = self.team.to_entity_team();
        for task in carryable_tasks {
            if task.carrier_client_num.is_some() {
                continue;
            }
            if task.allowed_team.is_some_and(|t| t != my_entity_team) {
                continue;
            }
            let is_win = self.map.is_win_id(&task.dropoff_id) || self.map.is_win_id(&task.id);
            let mut candidates: Vec<&BotStrategicProfile> = self
                .team_bots
                .iter()
                .copied()
                .filter(|b| !self.assigned.contains_key(&b.client_num))
                .collect();
            candidates.sort_by(|a, b| {
                a.origin
                    .distance_squared(task.pos)
                    .total_cmp(&b.origin.distance_squared(task.pos))
            });
            for bot in candidates.into_iter().take(2) {
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Attack,
                        posture: self.posture,
                        priority: if is_win { 158.0 } else { 115.0 },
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
            let mut candidates: Vec<&BotStrategicProfile> = self
                .team_bots
                .iter()
                .copied()
                .filter(|b| !self.assigned.contains_key(&b.client_num))
                .collect();
            if candidates.is_empty() {
                break;
            }
            candidates.sort_by(|a, b| {
                a.origin
                    .distance_squared(flag.pos)
                    .total_cmp(&b.origin.distance_squared(flag.pos))
            });
            let count = if candidates.len() >= 4 { 2 } else { 1 };
            for bot in candidates.into_iter().take(count) {
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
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

    /// Assign Engineers to active build/destroy objectives (cross-map, no 6000u blind spot).
    fn assign_engineer_tasks(&mut self) {
        let win_eng_targets: Vec<usize> = self
            .attack_indices
            .iter()
            .copied()
            .filter(|&i| {
                let a = &self.active[i];
                a.spec.is_primary() && !(a.team_can_destroy && a.friendly_dynamite.is_some())
            })
            .collect();
        let support_eng_targets: Vec<usize> = self
            .attack_indices
            .iter()
            .copied()
            .filter(|&i| {
                let a = &self.active[i];
                !a.spec.is_primary() && !(a.team_can_destroy && a.friendly_dynamite.is_some())
            })
            .collect();

        let free_engineer_count = self
            .team_bots
            .iter()
            .filter(|b| !self.assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer)
            .count();
        if free_engineer_count == 0 {
            return;
        }

        if self.posture == ObjectiveTeamPosture::Defender {
            // Defenders first rebuild destroyed win objectives / counter-destroy built attacker
            // win objectives, then optionally build defensive supporting objectives if win
            // objectives aren't under immediate attack.
            for &eval_idx in &win_eng_targets {
                self.assign_single_engineer(eval_idx);
            }
            let remaining_engs = self
                .team_bots
                .iter()
                .filter(|b| {
                    !self.assigned.contains_key(&b.client_num) && b.class == BotClass::Engineer
                })
                .count();
            let keep_for_defense = usize::from(
                !self.defend_indices.is_empty()
                    && (remaining_engs >= 2 || self.win_defense_threatened),
            );
            let mut support_budget = remaining_engs.saturating_sub(keep_for_defense);
            for &eval_idx in &support_eng_targets {
                if support_budget == 0 {
                    break;
                }
                if self.assign_single_engineer(eval_idx) {
                    support_budget -= 1;
                }
            }
        } else {
            // Attackers / Balanced: prioritize active win objectives (tackling earliest stage /
            // highest priority first), allocating surplus engineers to supporting objectives
            // when >= 2 engineers are available.
            let min_win_order = win_eng_targets
                .iter()
                .map(|&i| self.active[i].spec.order)
                .min()
                .unwrap_or(0);
            let focused_win: Vec<usize> = win_eng_targets
                .iter()
                .copied()
                .filter(|&i| self.active[i].spec.order == min_win_order)
                .collect();

            let support_slots = if !win_eng_targets.is_empty()
                && !support_eng_targets.is_empty()
                && free_engineer_count >= 2
            {
                1
            } else {
                0
            };
            let win_slots = free_engineer_count.saturating_sub(support_slots);

            if !win_eng_targets.is_empty() {
                let pool = if focused_win.len() < win_eng_targets.len() && win_slots <= 2 {
                    &focused_win
                } else {
                    &win_eng_targets
                };
                for slot_i in 0..win_slots {
                    let eval_idx = pool[slot_i % pool.len()];
                    if !self.assign_single_engineer(eval_idx) {
                        break;
                    }
                }
            }
            if support_slots > 0 || win_eng_targets.is_empty() {
                let max_support = if win_eng_targets.is_empty() {
                    free_engineer_count
                } else {
                    support_slots
                };
                for slot_i in 0..max_support {
                    if support_eng_targets.is_empty() {
                        break;
                    }
                    let eval_idx = support_eng_targets[slot_i % support_eng_targets.len()];
                    if !self.assign_single_engineer(eval_idx) {
                        break;
                    }
                }
            }
        }
    }

    /// Assign satchel-capable Covert Ops to satchel-destroyable objectives (max 1 per objective).
    fn assign_covert_satchels(&mut self) {
        for &eval_idx in &self.attack_indices {
            let eval = &self.active[eval_idx];
            if !eval.team_can_destroy || !eval.spec.satchel || eval.friendly_dynamite.is_some() {
                continue;
            }
            let best_cov = self
                .team_bots
                .iter()
                .filter(|b| {
                    !self.assigned.contains_key(&b.client_num) && b.class == BotClass::CovertOps
                })
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(eval.spec.origin)
                        .total_cmp(&b.origin.distance_squared(eval.spec.origin))
                });
            if let Some(bot) = best_cov {
                let work_pos = eval.live.closest_point(bot.origin);
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Sabotage,
                        posture: self.posture,
                        priority: eval.attack_score + 15.0,
                        directive: EgwObjectiveDirective::DestroyObjective {
                            objective_id: eval.spec.id.clone(),
                            objective_index: eval.spec.index,
                            work_pos,
                            is_win_objective: eval.spec.is_primary(),
                            satchel_ok: true,
                        },
                    },
                );
            }
        }
    }

    /// Assign Field Ops / Mortar Soldiers to enemy clusters near active objectives.
    fn assign_fire_support(&mut self) {
        let mut cluster_targets: Vec<(f32, usize, Vec3)> = self
            .active
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                let center = a.enemy_cluster_center?;
                let prio = a.attack_score.max(a.defend_score) + (a.enemy_count_near as f32) * 5.0;
                Some((prio, i, center))
            })
            .collect();
        cluster_targets.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        for (prio, eval_idx, center) in cluster_targets {
            let eval = &self.active[eval_idx];
            let best_support = self
                .team_bots
                .iter()
                .filter(|b| {
                    !self.assigned.contains_key(&b.client_num)
                        && (b.class == BotClass::FieldOps
                            || (b.class == BotClass::Soldier && b.has_mortar))
                })
                .min_by(|a, b| {
                    a.origin
                        .distance_squared(center)
                        .total_cmp(&b.origin.distance_squared(center))
                });
            if let Some(bot) = best_support {
                let weapon = if bot.class == BotClass::FieldOps {
                    if bot.origin.distance(center) > 900.0 {
                        WP_BINOCULARS
                    } else {
                        WP_SMOKE_MARKER
                    }
                } else {
                    WP_MORTAR
                };
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::FireSupport,
                        posture: self.posture,
                        priority: prio,
                        directive: EgwObjectiveDirective::FireSupportObjective {
                            objective_id: eval.spec.id.clone(),
                            objective_index: eval.spec.index,
                            target_pos: center,
                            weapon,
                        },
                    },
                );
            }
        }
    }

    /// Assign optional `.bot.toml` `[[spot]]` positions (capped so hint spots never starve the
    /// main objective push / defense perimeter).
    fn assign_hint_spots(&mut self) {
        if self.map.hint_spots.is_empty() {
            return;
        }
        let mut eligible_spots: Vec<&BotHintSpot> = self
            .map
            .hint_spots
            .iter()
            .filter(|s| s.team.includes(self.team))
            .collect();
        eligible_spots.sort_by(|a, b| {
            b.priority
                .total_cmp(&a.priority)
                .then_with(|| a.name.cmp(&b.name))
        });
        let max_spot_bots = (self.team_bots.len() / 3).max(1);
        let mut spot_bots_assigned = 0usize;
        for spot in eligible_spots {
            if spot_bots_assigned >= max_spot_bots {
                break;
            }
            let spot_cap = spot.max_users.min(max_spot_bots - spot_bots_assigned);
            for _ in 0..spot_cap {
                let best_bot = self
                    .team_bots
                    .iter()
                    .filter(|b| {
                        !self.assigned.contains_key(&b.client_num)
                            && spot.preferred_class.is_none_or(|c| c == b.class)
                    })
                    .min_by(|a, b| {
                        let a_exact = usize::from(spot.preferred_class != Some(a.class));
                        let b_exact = usize::from(spot.preferred_class != Some(b.class));
                        a_exact.cmp(&b_exact).then_with(|| {
                            a.origin
                                .distance_squared(spot.pos)
                                .total_cmp(&b.origin.distance_squared(spot.pos))
                        })
                    });
                let Some(bot) = best_bot else {
                    break;
                };
                let role = match spot.kind {
                    BotHintSpotKind::Mortar | BotHintSpotKind::Airstrike => {
                        TacticalRole::FireSupport
                    }
                    BotHintSpotKind::Camp | BotHintSpotKind::Snipe | BotHintSpotKind::Defense => {
                        if self.posture == ObjectiveTeamPosture::Attacker
                            && self.defend_indices.is_empty()
                        {
                            TacticalRole::Attack
                        } else {
                            TacticalRole::Defend
                        }
                    }
                };
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role,
                        posture: self.posture,
                        priority: 70.0 + spot.priority * 30.0,
                        directive: EgwObjectiveDirective::HoldHintSpot {
                            spot_name: spot.name.clone(),
                            kind: spot.kind,
                            position: spot.pos,
                            aim_dir: spot.aim_dir,
                        },
                    },
                );
                spot_bots_assigned += 1;
            }
        }
    }

    /// Split remaining bots across Escort / Assault / Defend Perimeter according to team posture.
    fn assign_escort_assault_defense(&mut self) {
        let mut remaining: Vec<&BotStrategicProfile> = self
            .team_bots
            .iter()
            .copied()
            .filter(|b| !self.assigned.contains_key(&b.client_num))
            .collect();
        // Sort Medics first among remaining so Medics naturally take Engineer escort slots before
        // other classes.
        remaining.sort_by_key(|b| (usize::from(b.class != BotClass::Medic), b.client_num));

        let has_attack = !self.attack_indices.is_empty() || !self.sappers.is_empty();
        let has_defend = !self.defend_indices.is_empty();
        let target_attackers = if !has_attack {
            0
        } else if !has_defend {
            remaining.len()
        } else {
            let ratio = match self.posture {
                ObjectiveTeamPosture::Attacker => {
                    if remaining.len() <= 2 && self.map.offense_ratio_override.is_none() {
                        1.0
                    } else {
                        self.map.offense_ratio_override.unwrap_or(0.85)
                    }
                }
                ObjectiveTeamPosture::Defender => {
                    if remaining.len() <= 2 && self.map.defense_ratio_override.is_none() {
                        0.0
                    } else {
                        1.0 - self.map.defense_ratio_override.unwrap_or(0.85)
                    }
                }
                ObjectiveTeamPosture::Balanced => self.map.offense_ratio_override.unwrap_or(0.55),
            };
            ((remaining.len() as f32 * ratio).round() as usize).min(remaining.len())
        };

        let win_attack_indices: Vec<usize> = self
            .attack_indices
            .iter()
            .copied()
            .filter(|&i| self.active[i].spec.is_primary())
            .collect();
        let assault_pool = if !win_attack_indices.is_empty() {
            &win_attack_indices
        } else {
            &self.attack_indices
        };

        let win_defend_indices: Vec<usize> = self
            .defend_indices
            .iter()
            .copied()
            .filter(|&i| self.active[i].spec.is_primary())
            .collect();

        let mut attackers_assigned = 0usize;
        let mut assault_slots: HashMap<usize, usize> = HashMap::new();
        let mut defend_slots: HashMap<usize, usize> = HashMap::new();
        let mut defend_cursor = 0usize;

        for bot in remaining {
            let choose_attack =
                has_attack && (!has_defend || attackers_assigned < target_attackers);
            if choose_attack {
                attackers_assigned += 1;

                // Medics (and up to 1 non-medic escort per unescorted win-objective sapper)
                // escort attacking engineers pushing active objectives.
                let wants_escort = !self.sappers.is_empty()
                    && (bot.class == BotClass::Medic
                        || self
                            .sappers
                            .iter()
                            .any(|s| s.is_win_objective && s.escort_count == 0));
                if wants_escort
                    && let Some(sapper_idx) = pick_sapper_to_escort(&self.sappers, bot.origin)
                {
                    let sapper = &mut self.sappers[sapper_idx];
                    let escort_slot = sapper.escort_count;
                    sapper.escort_count += 1;
                    let target_pos = compute_escort_position(sapper, escort_slot);
                    self.assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
                            role: TacticalRole::Attack,
                            posture: self.posture,
                            priority: if sapper.is_win_objective { 145.0 } else { 90.0 },
                            directive: EgwObjectiveDirective::EscortEngineer {
                                engineer_client_num: sapper.client_num,
                                objective_id: sapper.objective_id.clone(),
                                objective_index: sapper.objective_index,
                                target_pos,
                                is_win_objective: sapper.is_win_objective,
                            },
                        },
                    );
                    continue;
                }

                if !assault_pool.is_empty() {
                    let eval_idx = assault_pool[(attackers_assigned - 1) % assault_pool.len()];
                    let eval = &self.active[eval_idx];
                    let slot_entry = assault_slots.entry(eval.spec.index).or_insert(0);
                    let slot_i = *slot_entry;
                    *slot_entry += 1;
                    let stand_pos = if let Some(dyna_pos) = eval.friendly_dynamite {
                        compute_objective_ring_slot(dyna_pos, DYNAMITE_SAFE_DISTANCE + 80.0, slot_i)
                    } else {
                        compute_objective_ring_slot(
                            eval.spec.origin,
                            (eval.spec.perimeter_radius * 0.72).max(160.0),
                            slot_i,
                        )
                    };
                    self.assigned.insert(
                        bot.client_num,
                        EgwObjectiveAssignment {
                            client_num: bot.client_num,
                            role: TacticalRole::Attack,
                            posture: self.posture,
                            priority: eval.attack_score,
                            directive: EgwObjectiveDirective::AssaultObjective {
                                objective_id: eval.spec.id.clone(),
                                objective_index: eval.spec.index,
                                stand_pos,
                                objective_pos: eval.spec.origin,
                                is_win_objective: eval.spec.is_primary(),
                            },
                        },
                    );
                    continue;
                }
            }

            if has_defend {
                let defend_pool = if !win_defend_indices.is_empty()
                    && (self.win_defense_threatened || !(defend_cursor + 1).is_multiple_of(6))
                {
                    &win_defend_indices
                } else {
                    &self.defend_indices
                };
                let eval_idx = defend_pool[defend_cursor % defend_pool.len()];
                defend_cursor += 1;
                let eval = &self.active[eval_idx];
                let slot_entry = defend_slots.entry(eval.spec.index).or_insert(0);
                let slot_i = *slot_entry;
                *slot_entry += 1;
                let position = compute_objective_ring_slot(
                    eval.spec.origin,
                    eval.spec.perimeter_radius,
                    slot_i,
                );
                self.assigned.insert(
                    bot.client_num,
                    EgwObjectiveAssignment {
                        client_num: bot.client_num,
                        role: TacticalRole::Defend,
                        posture: self.posture,
                        priority: eval.defend_score,
                        directive: EgwObjectiveDirective::DefendObjective {
                            objective_id: eval.spec.id.clone(),
                            objective_index: eval.spec.index,
                            position,
                            watch_pos: eval.spec.origin,
                            is_win_objective: eval.spec.is_primary(),
                        },
                    },
                );
            }
        }
    }
}

fn pick_sapper_to_escort(sappers: &[AssignedSapper], bot_origin: Vec3) -> Option<usize> {
    sappers
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            a.escort_count
                .cmp(&b.escort_count)
                .then_with(|| b.is_win_objective.cmp(&a.is_win_objective))
                .then_with(|| {
                    a.origin
                        .distance_squared(bot_origin)
                        .total_cmp(&b.origin.distance_squared(bot_origin))
                })
        })
        .map(|(idx, _)| idx)
}

fn compute_escort_position(sapper: &AssignedSapper, escort_slot: usize) -> Vec3 {
    let dist_to_obj = sapper.origin.distance(sapper.objective_origin);
    if dist_to_obj <= sapper.perimeter_radius {
        return compute_objective_ring_slot(
            sapper.objective_origin,
            (sapper.perimeter_radius * 0.78).max(160.0),
            escort_slot,
        );
    }
    let to_obj = Vec2::new(
        sapper.objective_origin.x - sapper.origin.x,
        sapper.objective_origin.y - sapper.origin.y,
    )
    .normalize_or(Vec2::X);
    let side = Vec2::new(-to_obj.y, to_obj.x);
    let lateral = match escort_slot % 3 {
        0 => 110.0,
        1 => -110.0,
        _ => 0.0,
    };
    let forward = if escort_slot % 3 == 2 { 130.0 } else { -80.0 };
    let offset = to_obj * forward + side * lateral;
    Vec3::new(
        sapper.origin.x + offset.x,
        sapper.origin.y + offset.y,
        sapper.origin.z,
    )
}

fn compute_objective_ring_slot(center: Vec3, radius: f32, slot_index: usize) -> Vec3 {
    let angle = (slot_index as f32) * GOLDEN_ANGLE_RAD;
    let ring_t = ((slot_index % 3) as f32) / 2.0;
    let r = (radius * (0.65 + 0.35 * ring_t)).max(96.0);
    Vec3::new(
        center.x + angle.cos() * r,
        center.y + angle.sin() * r,
        center.z,
    )
}
