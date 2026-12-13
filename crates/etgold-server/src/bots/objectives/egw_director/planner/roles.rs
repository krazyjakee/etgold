//! Class-specialist (Engineer, Covert Ops, Fire Support), hint-spot, and escort/assault/defense
//! perimeter allocation passes for [`TeamPlanState`].

use std::collections::HashMap;

use etgold_physics::bg_classes::{WP_BINOCULARS, WP_MORTAR, WP_SMOKE_MARKER};
use glam::{Vec2, Vec3};

use super::{AssignedSapper, TeamPlanState};
use crate::bots::classes::DYNAMITE_SAFE_DISTANCE;
use crate::bots::classic_modes::{BotHintSpot, BotHintSpotKind};
use crate::bots::lifecycle::BotClass;
use crate::bots::objectives::egw_director::{
    EgwObjectiveAssignment, EgwObjectiveDirective, ObjectiveTeamPosture,
};
use crate::bots::objectives::scoring::{BotStrategicProfile, TacticalRole};

/// Golden angle in radians (~137.5°) for uniform low-discrepancy angular distribution around an
/// objective assault or defensive perimeter ring.
const GOLDEN_ANGLE_RAD: f32 = 2.399_963_2;

impl TeamPlanState<'_> {
    /// Assign Engineers to active build/destroy objectives (cross-map, no 6000u blind spot).
    pub(super) fn assign_engineer_tasks(&mut self) {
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
    pub(super) fn assign_covert_satchels(&mut self) {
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
    pub(super) fn assign_fire_support(&mut self) {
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
    pub(super) fn assign_hint_spots(&mut self) {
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
    pub(super) fn assign_escort_assault_defense(&mut self) {
        let mut remaining: Vec<&BotStrategicProfile> = self
            .team_bots
            .iter()
            .copied()
            .filter(|b| !self.assigned.contains_key(&b.client_num))
            .collect();
        // Sort Medics first so Medics naturally take Engineer escort slots before other classes.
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
