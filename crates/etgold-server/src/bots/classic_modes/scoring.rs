use glam::Vec3;

use super::types::{
    CabinetKind, CarryableState, ClassicActionDecision, ClassicActionKind, ClassicBotContext,
    ClassicGameMode, ClassicGoal, ClassicGoalKind, ClassicMapGoals, ClassicSpawnPoint, SwitchMode,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalReservationPhase, TeamBlackboard, blackboard_goal_id};

impl ClassicMapGoals {
    /// Install recommended per-goal `MaxUsers_InProgress` / `MaxUsers_InUse` caps into
    /// `blackboard` for both teams (honoring per-team overrides on `goal.props`).
    pub fn configure_blackboard_caps(&self, blackboard: &mut TeamBlackboard) {
        for goal in &self.goals {
            let axis_caps = goal.props.slot_caps_for(BotTeam::Axis, goal.slot_caps);
            let allies_caps = goal.props.slot_caps_for(BotTeam::Allies, goal.slot_caps);
            blackboard.set_goal_caps(BotTeam::Axis, goal.id, axis_caps);
            blackboard.set_goal_caps(BotTeam::Allies, goal.id, allies_caps);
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
            .filter(|g| {
                g.active && g.props.is_available_for(team) && goal_relevant_to_team(g, team)
            })
            .max_by(|a, b| {
                let pa = a
                    .props
                    .priority_for(team, BotClass::Soldier, a.base_priority);
                let pb = b
                    .props
                    .priority_for(team, BotClass::Soldier, b.base_priority);
                pa.total_cmp(&pb)
            })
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

    /// Evaluate all active classic W:ET goals (including the full Omni-Bot MapGoal taxonomy, armed
    /// dynamite, cabinets, emplacements, vehicles, `.bot.toml` hints, and LMS roaming) and pick
    /// the highest-utility action for `ctx` while respecting [`TeamBlackboard`] slot caps,
    /// `BlackboardDelay` cooldowns, role masks, class/weapon allowlists, and per-team priority
    /// overrides.
    #[must_use]
    pub fn select_goal(
        &self,
        ctx: &ClassicBotContext,
        blackboard: &TeamBlackboard,
        mode: ClassicGameMode,
    ) -> Option<ClassicActionDecision> {
        self.select_goal_continuing(ctx, blackboard, mode, None)
    }

    pub(crate) fn select_goal_continuing(
        &self,
        ctx: &ClassicBotContext,
        blackboard: &TeamBlackboard,
        mode: ClassicGameMode,
        previous: Option<u64>,
    ) -> Option<ClassicActionDecision> {
        if !matches!(ctx.team, BotTeam::Axis | BotTeam::Allies) {
            return None;
        }

        if mode == ClassicGameMode::LastManStanding {
            return self.roam_target(ctx, Some(blackboard));
        }

        let bot_role = if !ctx.role_mask.is_empty() {
            ctx.role_mask
        } else {
            self.roles.role_of(ctx.client_num)
        };

        let mut best: Option<ClassicActionDecision> = None;
        let mut consider = |mut decision: ClassicActionDecision| {
            // Recheck eligibility and caps every pass. Avoid abandoning a long
            // route for a marginally nearer objective at each junction.
            if Some(decision.goal_id) == previous {
                decision.score += match decision.action {
                    ClassicActionKind::BuildConstructible | ClassicActionKind::PlantExplosive => {
                        0.16
                    }
                    _ => 0.04,
                };
            }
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
                target_pos: dropoff.props.select_use_point(dropoff.pos, ctx.client_num),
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
            if !goal.active || !goal.props.is_available_for(ctx.team) {
                continue;
            }
            if !goal.props.allows_class(ctx.team, ctx.class) {
                continue;
            }
            if !goal.props.allows_weapons(ctx.owned_weapons_mask) {
                continue;
            }
            if !goal.props.allows_role(bot_role) {
                continue;
            }

            let raw_prio = goal
                .props
                .priority_for(ctx.team, ctx.class, goal.base_priority);
            if raw_prio <= 0.0 {
                continue;
            }
            let role_bonus = if !goal.props.role_mask.is_empty() {
                let matched = bot_role & goal.props.role_mask;
                goal.props
                    .role_priority_bonus
                    .max(self.roles.priority_bonus_for(ctx.team, matched))
            } else {
                0.0
            };
            let eff_priority = raw_prio + role_bonus;
            let use_pos = goal.props.select_use_point(goal.pos, ctx.client_num);
            let dist_pen = distance_falloff(ctx.origin, use_pos, 3_500.0);
            let has_explicit_classes = goal.props.has_class_allowlist(ctx.team);
            let default_phase = reservation_phase_for(ctx.origin, use_pos, goal.props.radius);

            match &goal.kind {
                ClassicGoalKind::CarryableFlag {
                    owner_team,
                    home_pos,
                    state,
                    ..
                } => match *state {
                    CarryableState::AtHome if *owner_team != ctx.team => {
                        let target = goal.props.select_use_point(*home_pos, ctx.client_num);
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PickupCarryable,
                            goal_id: goal.id,
                            target_pos: target,
                            score: eff_priority + 0.15 - dist_pen,
                            reservation_phase: reservation_phase_for(
                                ctx.origin,
                                target,
                                goal.props.radius,
                            ),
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
                            score: eff_priority + bonus - d_pen,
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
                            score: eff_priority + 0.28 - d_pen,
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
                            target_pos: use_pos,
                            score: eff_priority + 0.20 - dist_pen,
                            reservation_phase: default_phase,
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
                            target_pos: use_pos,
                            score: eff_priority + 0.16 - dist_pen,
                            reservation_phase: default_phase,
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
                                target_pos: use_pos,
                                score: eff_priority + 0.22 - dist_pen,
                                reservation_phase: default_phase,
                            });
                        }
                    }
                }
                ClassicGoalKind::CheckpointFlag { owner, locked } => {
                    if !*locked {
                        if *owner != Some(ctx.team) {
                            // Keep the capture bonus meaningful on the far side of a map.
                            // Otherwise an equal-priority post along the approach can
                            // repeatedly pull the bot off the route to the flag.
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::CaptureCheckpoint,
                                goal_id: goal.id,
                                target_pos: use_pos,
                                score: eff_priority + 0.12 - dist_pen.min(0.10),
                                reservation_phase: default_phase,
                            });
                        } else {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::DefendCheckpoint,
                                goal_id: goal.id,
                                target_pos: use_pos,
                                score: eff_priority * 0.58 - dist_pen,
                                reservation_phase: default_phase,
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
                                target_pos: use_pos,
                                score: eff_priority + 0.16 - dist_pen,
                                reservation_phase: default_phase,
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
                                target_pos: use_pos,
                                score: eff_priority + class_bonus - dist_pen,
                                reservation_phase: default_phase,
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
                                    target_pos: use_pos,
                                    score: eff_priority + need - dist_pen,
                                    reservation_phase: default_phase,
                                });
                            }
                            CabinetKind::Ammo if ctx.ammo_fraction < 0.35 => {
                                let need = (1.0 - ctx.ammo_fraction) * 0.55;
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::UseAmmoCabinet,
                                    goal_id: goal.id,
                                    target_pos: use_pos,
                                    score: eff_priority + need - dist_pen,
                                    reservation_phase: default_phase,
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
                    mode,
                    ..
                } => {
                    let mode_allows = match *mode {
                        SwitchMode::OneShot | SwitchMode::PressAndHold { .. } => true,
                        SwitchMode::TeamConditional { active_for } => active_for.includes(ctx.team),
                    };
                    if *ready && team_mask.includes(ctx.team) && mode_allows {
                        let action = if *is_tram_or_lift {
                            ClassicActionKind::RideLiftOrTram
                        } else {
                            ClassicActionKind::ActivateSwitch
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority - dist_pen,
                            reservation_phase: default_phase,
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
                                    target_pos: use_pos,
                                    score: eff_priority + 0.32 - dist_pen,
                                    reservation_phase: default_phase,
                                });
                            } else if !*damaged
                                && *has_turret
                                && gunner_slot.is_none_or(|s| s == ctx.client_num)
                                && ctx.class == BotClass::Soldier
                            {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::MountVehicleTurret,
                                    goal_id: goal.id,
                                    target_pos: use_pos,
                                    score: eff_priority + 0.14 - dist_pen,
                                    reservation_phase: default_phase,
                                });
                            } else if !*damaged {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::EscortVehicle,
                                    goal_id: goal.id,
                                    target_pos: use_pos,
                                    score: eff_priority + 0.10 - dist_pen,
                                    reservation_phase: default_phase,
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
                                target_pos: use_pos,
                                score: eff_priority + av_bonus - dist_pen,
                                reservation_phase: default_phase,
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
                            target_pos: use_pos,
                            score: eff_priority + class_match - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Attack { team_mask } => {
                    if team_mask.includes(ctx.team) {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::AttackPosition,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Defend { team_mask } => {
                    if team_mask.includes(ctx.team) {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::DefendPosition,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Camp { team_mask } => {
                    if team_mask.includes(ctx.team) {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::CampPosition,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Snipe { team_mask } => {
                    if team_mask.includes(ctx.team)
                        && (has_explicit_classes || ctx.class == BotClass::CovertOps)
                    {
                        let class_bonus = if ctx.class == BotClass::CovertOps {
                            0.12
                        } else {
                            0.0
                        };
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::SnipePosition,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + class_bonus - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Patrol {
                    team_mask,
                    waypoints,
                } => {
                    if team_mask.includes(ctx.team) {
                        let target = if waypoints.is_empty() {
                            use_pos
                        } else {
                            let step =
                                ((ctx.now_ms / 8_000) as usize + ctx.client_num) % waypoints.len();
                            waypoints[step]
                        };
                        let d_pen = distance_falloff(ctx.origin, target, 3_500.0);
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PatrolRoute,
                            goal_id: goal.id,
                            target_pos: target,
                            score: eff_priority - d_pen,
                            reservation_phase: reservation_phase_for(
                                ctx.origin,
                                target,
                                goal.props.radius,
                            ),
                        });
                    }
                }
                ClassicGoalKind::MobileMg42 { team_mask } => {
                    if team_mask.includes(ctx.team)
                        && (has_explicit_classes || ctx.class == BotClass::Soldier)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::DeployMobileMg42,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.08 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::MobileMortar {
                    team_mask,
                    target_vectors,
                } => {
                    let has_targets =
                        !target_vectors.is_empty() || !goal.props.aim_vectors.is_empty();
                    if team_mask.includes(ctx.team)
                        && has_targets
                        && (has_explicit_classes || ctx.class == BotClass::Soldier)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::FireMobileMortar,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.10 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::CallArtillery {
                    team_mask,
                    target_goal_ids,
                } => {
                    let has_active_target = target_goal_ids.is_empty()
                        || target_goal_ids.iter().any(|&tid| {
                            self.goal(tid).is_some_and(|t| {
                                t.active
                                    && t.props.is_available_for(ctx.team)
                                    && matches!(
                                        t.kind,
                                        ClassicGoalKind::ArtilleryTarget {
                                            team_mask: t_mask,
                                            ..
                                        } if t_mask.includes(ctx.team)
                                    )
                            })
                        });
                    if team_mask.includes(ctx.team)
                        && has_active_target
                        && (has_explicit_classes || ctx.class == BotClass::FieldOps)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::CallArtillery,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.10 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Airstrike { team_mask } => {
                    if team_mask.includes(ctx.team)
                        && (has_explicit_classes || ctx.class == BotClass::FieldOps)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::ThrowAirstrike,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.08 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::SmokeBomb { team_mask } => {
                    if team_mask.includes(ctx.team)
                        && (has_explicit_classes || ctx.class == BotClass::CovertOps)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::ThrowSmokeBomb,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.06 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Grenade { team_mask, .. } => {
                    if team_mask.includes(ctx.team) {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::ThrowGrenade,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::PlantMine {
                    team_mask,
                    mine_radius,
                    max_mines,
                    planted_mines,
                } => {
                    if team_mask.includes(ctx.team)
                        && *planted_mines < *max_mines
                        && ctx.active_landmines < *max_mines
                        && (has_explicit_classes || ctx.class == BotClass::Engineer)
                    {
                        let target = mine_scatter_pos(
                            use_pos,
                            *mine_radius,
                            *planted_mines as usize + ctx.client_num,
                        );
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PlantLandmine,
                            goal_id: goal.id,
                            target_pos: target,
                            score: eff_priority + 0.06 - dist_pen,
                            reservation_phase: reservation_phase_for(
                                ctx.origin,
                                target,
                                goal.props.radius,
                            ),
                        });
                    }
                }
                ClassicGoalKind::Satchel {
                    team_mask,
                    detonated,
                    ..
                } => {
                    if team_mask.includes(ctx.team)
                        && !*detonated
                        && ctx.has_satchel
                        && (has_explicit_classes || ctx.class == BotClass::CovertOps)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PlantSatchel,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.14 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::Tripmine { team_mask, armed } => {
                    if team_mask.includes(ctx.team)
                        && !*armed
                        && (has_explicit_classes || ctx.class == BotClass::Engineer)
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PlantTripmine,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + 0.05 - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::MoverRide {
                    team_mask,
                    board_pos,
                    exit_pos,
                    moving,
                    boardable,
                } => {
                    if team_mask.includes(ctx.team) && (*boardable || *moving) {
                        let target = if *boardable { *board_pos } else { *exit_pos };
                        let d_pen = distance_falloff(ctx.origin, target, 3_500.0);
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::RideMover,
                            goal_id: goal.id,
                            target_pos: target,
                            score: eff_priority - d_pen,
                            reservation_phase: reservation_phase_for(
                                ctx.origin,
                                target,
                                goal.props.radius,
                            ),
                        });
                    }
                }
                ClassicGoalKind::Escort {
                    escort_team,
                    offsets,
                    vehicle_pos,
                    vehicle_yaw_deg,
                    active_escort,
                } => {
                    if *active_escort && *escort_team == ctx.team {
                        let target = if offsets.is_empty() {
                            *vehicle_pos
                        } else {
                            let local = offsets[ctx.client_num % offsets.len()];
                            *vehicle_pos + rotate_offset_z(local, *vehicle_yaw_deg)
                        };
                        let d_pen = distance_falloff(ctx.origin, target, 3_500.0);
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::EscortSlot,
                            goal_id: goal.id,
                            target_pos: target,
                            score: eff_priority + 0.10 - d_pen,
                            reservation_phase: reservation_phase_for(
                                ctx.origin,
                                target,
                                goal.props.radius,
                            ),
                        });
                    }
                }
                ClassicGoalKind::Mount {
                    team_mask,
                    occupied_by,
                    ..
                } => {
                    if team_mask.includes(ctx.team)
                        && occupied_by.is_none_or(|s| s == ctx.client_num)
                    {
                        let class_bonus = if ctx.class == BotClass::Soldier {
                            0.12
                        } else {
                            0.0
                        };
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::MountVehicleTurret,
                            goal_id: goal.id,
                            target_pos: use_pos,
                            score: eff_priority + class_bonus - dist_pen,
                            reservation_phase: default_phase,
                        });
                    }
                }
                ClassicGoalKind::FlagDropoff { .. } | ClassicGoalKind::ArtilleryTarget { .. } => {}
            }
        }

        best.or_else(|| self.roam_target(ctx, Some(blackboard)))
    }

    /// Cohesive squad roaming/hunting target selection for Last Man Standing (`LMS`) or maps with
    /// no currently active objectives.
    #[must_use]
    pub fn select_lms_roam_target(&self, ctx: &ClassicBotContext) -> Option<ClassicActionDecision> {
        self.roam_target(ctx, None)
    }

    fn roam_target(
        &self,
        ctx: &ClassicBotContext,
        blackboard: Option<&TeamBlackboard>,
    ) -> Option<ClassicActionDecision> {
        if self.roam_anchors.is_empty() {
            return None;
        }
        let available = |id| {
            blackboard.is_none_or(|bb| !bb.is_delayed(ctx.client_num, id, ctx.now_ms))
        };
        // Stay cohesive with squad_anchor when far away; otherwise cycle deterministically across
        // roam anchors so squads sweep the map instead of camping spawn.
        if let Some(anchor) = ctx.squad_anchor
            && ctx.origin.distance(anchor) > 640.0
            && available(blackboard_goal_id("lms:squad_regroup"))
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
        let (idx, goal_id) = (0..self.roam_anchors.len()).find_map(|offset| {
            let idx = (phase + team_offset + offset) % self.roam_anchors.len();
            let id = blackboard_goal_id(&format!("lms:roam:{idx}"));
            available(id).then_some((idx, id))
        })?;
        let target = self.roam_anchors[idx];
        Some(ClassicActionDecision {
            action: ClassicActionKind::LmsSquadRoam,
            goal_id,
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
        ClassicGoalKind::Escort {
            escort_team,
            active_escort,
            ..
        } => *active_escort && *escort_team == team,
        ClassicGoalKind::Attack { team_mask } | ClassicGoalKind::Defend { team_mask } => {
            team_mask.includes(team)
        }
        _ => false,
    }
}

#[inline]
fn reservation_phase_for(origin: Vec3, target: Vec3, radius: f32) -> GoalReservationPhase {
    let r = if radius.is_finite() {
        radius.clamp(16.0, 256.0)
    } else {
        64.0
    };
    if origin.distance_squared(target) <= r * r {
        GoalReservationPhase::InUse
    } else {
        GoalReservationPhase::InProgress
    }
}

/// Rotate an escort offset around the id Tech 3 +Z up axis by `yaw_deg`.
#[inline]
fn rotate_offset_z(local: Vec3, yaw_deg: f32) -> Vec3 {
    let (sin, cos) = yaw_deg.to_radians().sin_cos();
    Vec3::new(
        local.x * cos - local.y * sin,
        local.x * sin + local.y * cos,
        local.z,
    )
}

/// Deterministic XY scatter point within `radius` around `center` for `PLANTMINE` zones.
fn mine_scatter_pos(center: Vec3, radius: f32, index: usize) -> Vec3 {
    if !radius.is_finite() || radius <= 8.0 {
        return center;
    }
    let clamped_r = radius.clamp(8.0, 512.0);
    // Golden-angle spiral distributes mines evenly across the circle without overlap.
    let angle = (index as f32) * 2.399_963_1;
    let frac = (((index % 6) as f32) + 1.0) / 6.0;
    let r = clamped_r * frac.sqrt();
    let (sin, cos) = angle.sin_cos();
    Vec3::new(center.x + r * cos, center.y + r * sin, center.z)
}

fn distance_falloff(a: Vec3, b: Vec3, scale: f32) -> f32 {
    if !a.is_finite() || !b.is_finite() || scale <= 1.0 {
        return 0.0;
    }
    (a.distance(b) / scale).clamp(0.0, 0.35)
}
