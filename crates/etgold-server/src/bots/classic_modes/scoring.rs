use glam::Vec3;

use super::types::{
    CabinetKind, CarryableState, ClassicActionDecision, ClassicActionKind, ClassicBotContext,
    ClassicGameMode, ClassicGoal, ClassicGoalKind, ClassicMapGoals, ClassicSpawnPoint,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalReservationPhase, TeamBlackboard, blackboard_goal_id};

impl ClassicMapGoals {
    /// Install recommended per-goal `MaxUsers_InProgress` / `MaxUsers_InUse` caps into
    /// `blackboard` for both teams.
    pub fn configure_blackboard_caps(&self, blackboard: &mut TeamBlackboard) {
        for goal in &self.goals {
            blackboard.set_goal_caps(BotTeam::Axis, goal.id, goal.slot_caps);
            blackboard.set_goal_caps(BotTeam::Allies, goal.id, goal.slot_caps);
        }
    }

    /// Look up a goal by its deterministic blackboard `goal_id`.
    #[must_use]
    pub fn goal(&self, goal_id: u64) -> Option<&ClassicGoal> {
        self.goals.iter().find(|g| g.id == goal_id)
    }

    /// Mutably look up a goal by its deterministic blackboard `goal_id`.
    #[must_use]
    pub fn goal_mut(&mut self, goal_id: u64) -> Option<&mut ClassicGoal> {
        self.goals.iter_mut().find(|g| g.id == goal_id)
    }

    /// Select the optimal active `team_WOLF_objective` forward spawn for `team` closest to the
    /// team's highest-priority active objective.
    #[must_use]
    pub fn select_optimal_spawn(&self, team: BotTeam) -> Option<&ClassicSpawnPoint> {
        let team_spawns: Vec<&ClassicSpawnPoint> = self
            .spawns
            .iter()
            .filter(|s| s.active && s.owner == team)
            .collect();
        if team_spawns.is_empty() {
            return None;
        }
        let primary_pos = self
            .goals
            .iter()
            .filter(|g| g.active && goal_relevant_to_team(g, team))
            .max_by(|a, b| a.base_priority.total_cmp(&b.base_priority))
            .map(|g| g.pos);

        let Some(anchor) = primary_pos else {
            return team_spawns.first().copied();
        };
        team_spawns.into_iter().min_by(|a, b| {
            a.origin
                .distance_squared(anchor)
                .total_cmp(&b.origin.distance_squared(anchor))
        })
    }

    /// Evaluate all active classic W:ET goals (plus armed dynamite, cabinets, emplacements,
    /// vehicles, `.bot.toml` hints, and LMS roaming) and pick the highest-utility action for `ctx`
    /// while respecting [`TeamBlackboard`] slot caps and `BlackboardDelay` cooldowns.
    #[must_use]
    pub fn select_goal(
        &self,
        ctx: &ClassicBotContext,
        blackboard: &TeamBlackboard,
        mode: ClassicGameMode,
    ) -> Option<ClassicActionDecision> {
        if !matches!(ctx.team, BotTeam::Axis | BotTeam::Allies) {
            return None;
        }

        if mode == ClassicGameMode::LastManStanding {
            return self.select_lms_roam_target(ctx);
        }

        let mut best: Option<ClassicActionDecision> = None;
        let mut consider = |decision: ClassicActionDecision| {
            let can_take = blackboard.can_reserve(
                ctx.team,
                ctx.client_num,
                decision.goal_id,
                decision.reservation_phase,
                ctx.now_ms,
            );
            if !can_take {
                return;
            }
            if best.is_none_or(|prev| decision.score > prev.score) {
                best = Some(decision);
            }
        };

        if let Some(carry_id) = ctx.carrying_goal_id
            && let Some(ClassicGoal {
                kind:
                    ClassicGoalKind::CarryableFlag {
                        paired_dropoff_id: Some(dropoff_id),
                        ..
                    },
                ..
            }) = self.goal(carry_id)
            && let Some(dropoff) = self.goal(*dropoff_id)
        {
            return Some(ClassicActionDecision {
                action: ClassicActionKind::DeliverCarryable,
                goal_id: dropoff.id,
                target_pos: dropoff.pos,
                score: 2.0,
                reservation_phase: GoalReservationPhase::InProgress,
            });
        }

        for dyna in &self.armed_dynamite {
            let dist_penalty = distance_falloff(ctx.origin, dyna.pos, 2_500.0);
            if dyna.planter_team != ctx.team {
                if ctx.class == BotClass::Engineer {
                    let urgency = if dyna.fuse_remaining_ms <= 12_000 {
                        0.35
                    } else {
                        0.15
                    };
                    consider(ClassicActionDecision {
                        action: ClassicActionKind::DefuseHostileDynamite,
                        goal_id: dyna.goal_id,
                        target_pos: dyna.pos,
                        score: 1.35 + urgency - dist_penalty,
                        reservation_phase: GoalReservationPhase::InProgress,
                    });
                }
            } else {
                consider(ClassicActionDecision {
                    action: ClassicActionKind::GuardArmedDynamite,
                    goal_id: dyna.goal_id,
                    target_pos: dyna.pos,
                    score: 0.92 - dist_penalty,
                    reservation_phase: GoalReservationPhase::InProgress,
                });
            }
        }

        let health_frac = if ctx.max_health > 0 {
            (ctx.health as f32 / ctx.max_health as f32).clamp(0.0, 1.0)
        } else {
            1.0
        };

        for goal in &self.goals {
            if !goal.active {
                continue;
            }
            let dist_pen = distance_falloff(ctx.origin, goal.pos, 3_500.0);
            match &goal.kind {
                ClassicGoalKind::CarryableFlag {
                    owner_team,
                    home_pos,
                    state,
                    ..
                } => match *state {
                    CarryableState::AtHome if *owner_team != ctx.team => {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PickupCarryable,
                            goal_id: goal.id,
                            target_pos: *home_pos,
                            score: goal.base_priority + 0.15 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    CarryableState::Carried {
                        carrier_slot,
                        carrier_team,
                        pos,
                    } if carrier_slot != ctx.client_num => {
                        let d_pen = distance_falloff(ctx.origin, pos, 3_000.0);
                        let (action, bonus) = if carrier_team == ctx.team {
                            (ClassicActionKind::EscortCarrier, 0.12)
                        } else {
                            (ClassicActionKind::ReturnDroppedCarryable, 0.25)
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: pos,
                            score: goal.base_priority + bonus - d_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    CarryableState::Dropped { pos, .. } => {
                        let d_pen = distance_falloff(ctx.origin, pos, 3_000.0);
                        let action = if *owner_team == ctx.team {
                            ClassicActionKind::ReturnDroppedCarryable
                        } else {
                            ClassicActionKind::PickupCarryable
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: pos,
                            score: goal.base_priority + 0.28 - d_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    _ => {}
                },
                ClassicGoalKind::BuildConstructible {
                    owner_team,
                    is_command_post,
                    built,
                    destructible_when_built,
                    ..
                } => {
                    if !*built && owner_team.includes(ctx.team) && ctx.class == BotClass::Engineer {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::BuildConstructible,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + 0.20 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    } else if *built
                        && *destructible_when_built
                        && !owner_team.includes(ctx.team)
                        && ((ctx.class == BotClass::Engineer && ctx.has_dynamite)
                            || (*is_command_post
                                && ctx.class == BotClass::CovertOps
                                && ctx.has_satchel))
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PlantExplosive,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + 0.16 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::PlantExplosive {
                    attacker_team,
                    covert_satchel_ok,
                    destroyed,
                } => {
                    if !*destroyed && attacker_team.includes(ctx.team) {
                        let can_plant = (ctx.class == BotClass::Engineer && ctx.has_dynamite)
                            || (*covert_satchel_ok
                                && ctx.class == BotClass::CovertOps
                                && ctx.has_satchel);
                        if can_plant {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::PlantExplosive,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.22 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::CheckpointFlag { owner, locked } => {
                    if !*locked {
                        if *owner != Some(ctx.team) {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::CaptureCheckpoint,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.12 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        } else {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::DefendCheckpoint,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority * 0.58 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::StaticEmplacement {
                    team_mask,
                    intact,
                    gunner_slot,
                    ..
                } => {
                    if team_mask.includes(ctx.team) {
                        if !*intact && ctx.class == BotClass::Engineer {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::RepairEmplacement,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.16 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        } else if *intact && gunner_slot.is_none_or(|s| s == ctx.client_num) {
                            let class_bonus = if ctx.class == BotClass::Soldier {
                                0.12
                            } else {
                                0.0
                            };
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::MountEmplacement,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + class_bonus - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::Cabinet { kind, stock, .. } => {
                    if *stock > 0 {
                        match kind {
                            CabinetKind::Health if health_frac < 0.65 => {
                                let need = (1.0 - health_frac) * 0.6;
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::UseHealthCabinet,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + need - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                            CabinetKind::Ammo if ctx.ammo_fraction < 0.35 => {
                                let need = (1.0 - ctx.ammo_fraction) * 0.55;
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::UseAmmoCabinet,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + need - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                ClassicGoalKind::InteractiveSwitch {
                    is_tram_or_lift,
                    team_mask,
                    ready,
                    ..
                } => {
                    if *ready && team_mask.includes(ctx.team) {
                        let action = if *is_tram_or_lift {
                            ClassicActionKind::RideLiftOrTram
                        } else {
                            ClassicActionKind::ActivateSwitch
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::EscortVehicle {
                    escort_team,
                    damaged,
                    has_turret,
                    gunner_slot,
                    at_destination,
                    ..
                } => {
                    if !*at_destination {
                        if *escort_team == ctx.team {
                            if *damaged && ctx.class == BotClass::Engineer {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::RepairVehicle,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.32 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            } else if !*damaged
                                && *has_turret
                                && gunner_slot.is_none_or(|s| s == ctx.client_num)
                                && ctx.class == BotClass::Soldier
                            {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::MountVehicleTurret,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.14 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            } else if !*damaged {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::EscortVehicle,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.10 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                        } else if !*damaged {
                            let av_bonus = match ctx.class {
                                BotClass::Soldier | BotClass::FieldOps => 0.18,
                                BotClass::Engineer => 0.10,
                                _ => 0.0,
                            };
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::AttackEnemyVehicle,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + av_bonus - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::TacticalSpot {
                    team_mask,
                    preferred_class,
                    ..
                } => {
                    if team_mask.includes(ctx.team)
                        && preferred_class.is_none_or(|c| c == ctx.class)
                    {
                        let class_match = if *preferred_class == Some(ctx.class) {
                            0.12
                        } else {
                            0.0
                        };
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::HoldTacticalSpot,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + class_match - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::FlagDropoff { .. } => {}
            }
        }

        best.or_else(|| self.select_lms_roam_target(ctx))
    }

    /// Cohesive squad roaming/hunting target selection for Last Man Standing (`LMS`) or maps with
    /// no currently active objectives.
    #[must_use]
    pub fn select_lms_roam_target(&self, ctx: &ClassicBotContext) -> Option<ClassicActionDecision> {
        if self.roam_anchors.is_empty() {
            return None;
        }
        // Stay cohesive with squad_anchor when far away; otherwise cycle deterministically across
        // roam anchors so squads sweep the map instead of camping spawn.
        if let Some(anchor) = ctx.squad_anchor
            && ctx.origin.distance(anchor) > 640.0
        {
            return Some(ClassicActionDecision {
                action: ClassicActionKind::LmsSquadRoam,
                goal_id: blackboard_goal_id("lms:squad_regroup"),
                target_pos: anchor,
                score: 0.45,
                reservation_phase: GoalReservationPhase::InProgress,
            });
        }
        let phase = (ctx.now_ms / 15_000) as usize;
        let team_offset = usize::from(ctx.team == BotTeam::Allies) * 3;
        let idx = (phase + team_offset) % self.roam_anchors.len();
        let target = self.roam_anchors[idx];
        Some(ClassicActionDecision {
            action: ClassicActionKind::LmsSquadRoam,
            goal_id: blackboard_goal_id(&format!("lms:roam:{idx}")),
            target_pos: target,
            score: 0.40,
            reservation_phase: GoalReservationPhase::InProgress,
        })
    }
}

fn goal_relevant_to_team(goal: &ClassicGoal, team: BotTeam) -> bool {
    match &goal.kind {
        ClassicGoalKind::BuildConstructible {
            owner_team, built, ..
        } => (!*built && owner_team.includes(team)) || (*built && !owner_team.includes(team)),
        ClassicGoalKind::PlantExplosive {
            attacker_team,
            destroyed,
            ..
        } => !*destroyed && attacker_team.includes(team),
        ClassicGoalKind::CheckpointFlag { owner, locked } => !*locked && *owner != Some(team),
        ClassicGoalKind::CarryableFlag { owner_team, .. } => *owner_team != team,
        ClassicGoalKind::EscortVehicle {
            escort_team,
            at_destination,
            ..
        } => !*at_destination && *escort_team == team,
        _ => false,
    }
}

fn distance_falloff(a: Vec3, b: Vec3, scale: f32) -> f32 {
    if !a.is_finite() || !b.is_finite() || scale <= 1.0 {
        return 0.0;
    }
    (a.distance(b) / scale).clamp(0.0, 0.35)
}
