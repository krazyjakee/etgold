use std::collections::HashSet;

use super::helpers::{apply_nav_gate_update, trigger_event_to_gm_text};
use super::{
    NavGateUpdate, StageApplyTargets, StageEntityObservation, StageFrameEffects,
    StageProgressionEngine,
};
use crate::bots::classic_modes::events::BotTriggerEvent;
use crate::bots::classic_modes::gm_runtime::{GmCommand, GmMaxUsersMode, GmRegionEntity};
use crate::bots::classic_modes::hints::{NavGateTargetSpec, SpawnTargetSpec};
use crate::bots::classic_modes::mutations::goal_name_matches_pattern;
use crate::bots::classic_modes::routes::RouteBranch;
use crate::bots::classic_modes::types::MAX_GOAL_USE_POINTS;
use crate::bots::path::DynamicGateKind;

impl StageProgressionEngine {
    pub(super) fn step_layer2b(
        &mut self,
        now_ms: u64,
        events: &[BotTriggerEvent],
        entities: &[StageEntityObservation],
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        let Some(mut gm) = self.gm_runtime.take() else {
            return;
        };

        // The observer may emit both an announcement and a typed event for one command;
        // deduplicate trigger texts so each matching callback runs only once per frame.
        let mut dispatched = HashSet::new();
        for ev in events {
            if let Some((text, info)) = trigger_event_to_gm_text(ev)
                && dispatched.insert(text.clone())
            {
                match gm.dispatch_trigger(&text, Some(&info), now_ms) {
                    Ok(cmds) => {
                        for cmd in cmds {
                            self.apply_gm_command(cmd, targets, effects);
                        }
                    }
                    Err(err) => {
                        effects.warnings.push(format!("gm OnTrigger error: {err}"));
                    }
                }
            }
        }

        if gm.region_count() > 0 {
            for ent in entities {
                let gm_ent = GmRegionEntity {
                    entity_num: ent.entity_num,
                    name: ent.name.clone(),
                    team: ent.team,
                    class: ent.class,
                    pos: ent.pos,
                };
                match gm.observe_region_entity(&gm_ent, now_ms) {
                    Ok(cmds) => {
                        for cmd in cmds {
                            self.apply_gm_command(cmd, targets, effects);
                        }
                    }
                    Err(err) => {
                        effects
                            .warnings
                            .push(format!("gm OnTriggerRegion error: {err}"));
                    }
                }
            }
        }

        match gm.tick(now_ms) {
            Ok(cmds) => {
                for cmd in cmds {
                    self.apply_gm_command(cmd, targets, effects);
                }
            }
            Err(err) => {
                effects.warnings.push(format!("gm tick error: {err}"));
            }
        }

        self.gm_runtime = Some(gm);
    }

    pub(super) fn apply_gm_command(
        &mut self,
        cmd: GmCommand,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        match cmd {
            GmCommand::SetAvailableMapGoals {
                team,
                available,
                pattern,
            } => {
                targets
                    .goals
                    .set_available_map_goals(team, available, &pattern);
            }
            GmCommand::SetGoalPriority {
                pattern,
                priority,
                team,
                class,
            } => {
                targets
                    .goals
                    .set_goal_priority(&pattern, priority, team, class);
            }
            GmCommand::SetGoalProperties {
                pattern,
                stance,
                min_camp_ms,
                max_camp_ms,
                radius,
                role_priority_bonus,
                aim_vectors,
            } => {
                for goal in &mut targets.goals.goals {
                    if !goal_name_matches_pattern(&goal.name, &pattern) {
                        continue;
                    }
                    if let Some(s) = stance {
                        goal.props.stance = s;
                    }
                    if let Some(min_ms) = min_camp_ms {
                        goal.props.min_camp_time_ms = min_ms;
                    }
                    if let Some(max_ms) = max_camp_ms {
                        goal.props.max_camp_time_ms = max_ms;
                    }
                    if let Some(r) = radius {
                        goal.props.radius = r.clamp(8.0, 512.0);
                    }
                    if let Some(bonus) = role_priority_bonus {
                        goal.props.role_priority_bonus = bonus;
                    }
                    if !aim_vectors.is_empty() {
                        goal.props.aim_vectors = aim_vectors
                            .iter()
                            .copied()
                            .take(MAX_GOAL_USE_POINTS)
                            .collect();
                    }
                }
            }
            GmCommand::SetGoalRole { pattern, roles } => {
                targets.goals.set_goal_role(&pattern, roles);
            }
            GmCommand::ClearGoalRole { pattern, roles } => {
                targets.goals.clear_goal_role(&pattern, roles);
            }
            GmCommand::SetRoleQuotas { team, quotas } => {
                targets.goals.roles.set_team_quotas(team, quotas);
                effects.roles_dirty = true;
            }
            GmCommand::ChangeSpawn {
                team,
                spawn_index,
                role,
            } => {
                self.record_spawn_update(team, SpawnTargetSpec::Index(spawn_index), role, effects);
            }
            GmCommand::AddUsePoint { pattern, point } => {
                targets.goals.add_use_point(&pattern, point);
            }
            GmCommand::SetMaxUsers {
                pattern,
                count,
                mode,
            } => match mode {
                GmMaxUsersMode::Both => {
                    targets.goals.set_max_users(count, &pattern);
                }
                GmMaxUsersMode::InProgress => {
                    targets.goals.set_max_users_in_progress(count, &pattern);
                }
                GmMaxUsersMode::InUse => {
                    targets.goals.set_max_users_in_use(count, &pattern);
                }
            },
            GmCommand::LimitToClass {
                pattern,
                team,
                classes,
            } => {
                targets.goals.limit_to_class(&pattern, team, &classes);
            }
            GmCommand::LimitToWeapon { pattern, weapons } => {
                targets.goals.limit_to_weapon(&pattern, &weapons);
            }
            GmCommand::SetGoalGroup { pattern, group } => {
                let key = group.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    let entry = self.goal_groups.entry(key).or_default();
                    if !entry.iter().any(|p| p.eq_ignore_ascii_case(&pattern)) {
                        entry.push(pattern);
                    }
                }
            }
            GmCommand::SetGroupEnabled {
                group,
                team,
                enabled,
            } => {
                let key = group.trim().to_ascii_lowercase();
                if let Some(patterns) = self.goal_groups.get(&key) {
                    for pat in patterns {
                        targets.goals.set_available_map_goals(team, enabled, pat);
                    }
                }
            }
            GmCommand::SetGoalPosition { pattern, pos } => {
                if pos.is_finite() {
                    for goal in &mut targets.goals.goals {
                        if goal_name_matches_pattern(&goal.name, &pattern) {
                            goal.pos = pos;
                        }
                    }
                }
            }
            GmCommand::SetGoalOffset { pattern, offset } => {
                if offset.is_finite() {
                    for goal in &mut targets.goals.goals {
                        if goal_name_matches_pattern(&goal.name, &pattern) {
                            goal.pos += offset;
                        }
                    }
                }
            }
            GmCommand::RegisterRouteBranch {
                goal_pattern,
                parent_node,
                target_node,
                weight,
            } => {
                if let Some(parent) = parent_node {
                    if targets.goals.routes.node(&parent).is_some() {
                        targets
                            .goals
                            .routes
                            .add_sub_route(&parent, RouteBranch::new(&target_node, weight));
                    } else if targets.goals.routes.node(&target_node).is_some() {
                        // Virtual spawn root (e.g. `ROUTE_AlliedSpawn` not present as a physical
                        // waypoint): attach child flank branch directly onto `goal_pattern`.
                        if !targets.goals.routes.set_goal_branch_weight(
                            &goal_pattern,
                            &target_node,
                            weight,
                        ) {
                            targets.goals.routes.add_goal_branch(
                                &goal_pattern,
                                RouteBranch::new(target_node, weight),
                            );
                        }
                    }
                } else if targets.goals.routes.node(&target_node).is_some()
                    && !targets.goals.routes.set_goal_branch_weight(
                        &goal_pattern,
                        &target_node,
                        weight,
                    )
                {
                    targets
                        .goals
                        .routes
                        .add_goal_branch(&goal_pattern, RouteBranch::new(target_node, weight));
                }
            }
            GmCommand::SetRouteNodeEnabled { node_name, enabled } => {
                targets.goals.routes.set_node_enabled(&node_name, enabled);
            }
            GmCommand::SetNavGate { name, open } => {
                let target = NavGateTargetSpec::ByName(name);
                let gate = DynamicGateKind::Locked { open };
                apply_nav_gate_update(&target, gate, targets);
                effects
                    .nav_gate_updates
                    .push(NavGateUpdate { target, gate });
                effects.dynamic_paths_updated = true;
            }
            GmCommand::DynamicPathsUpdated => {
                effects.dynamic_paths_updated = true;
            }
            GmCommand::SetWeaponAvailability {
                team,
                class,
                weapon_id,
                available,
            } => {
                if let Some(wr) = targets.weapon_restrictions.as_deref_mut() {
                    if available {
                        wr.enable_weapon(team, class, weapon_id);
                    } else {
                        wr.disable_weapon(team, class, weapon_id);
                    }
                }
                effects
                    .weapon_toggles
                    .push((team, class, weapon_id, available));
            }
            GmCommand::SetMinClassCount { team, class, min } => {
                if let Some(cm) = targets.class_manager.as_deref_mut() {
                    cm.set_min_class_count(team, class, min);
                }
                effects.class_min_updates.push((team, class, min));
            }
            GmCommand::MapDebugPrint { message } => {
                effects.debug_messages.push(message);
            }
        }
    }
}
