use super::helpers::{apply_nav_gate_update, event_matches_hint_rule, point_in_aabb};
use super::{
    MAX_PENDING_DELAYED_ACTIONS, NavGateUpdate, StageApplyTargets, StageEntityObservation,
    StageFrameEffects, StageProgressionEngine,
};
use crate::bots::classic_modes::events::BotTriggerEvent;
use crate::bots::classic_modes::hints::{TriggerAction, TriggerEntityState, TriggerMatcher};
use crate::bots::classic_modes::map_script::normalize_match_text;
use crate::bots::classic_modes::mutations::goal_name_matches_pattern;
use crate::bots::classic_modes::routes::RouteBranch;
use crate::bots::path::BotTeam;

impl StageProgressionEngine {
    pub(super) fn step_layer2a(
        &mut self,
        now_ms: u64,
        events: &[BotTriggerEvent],
        entities: &[StageEntityObservation],
        prev_stage: u32,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        let Some(hints) = self.hints.clone() else {
            return;
        };

        let mut changed_states: Vec<(String, TriggerEntityState)> = Vec::new();
        for ent in entities {
            if let Some(st) = ent.state {
                let key = ent.name.trim().to_ascii_lowercase();
                if !key.is_empty() && self.last_entity_states.get(&key) != Some(&st) {
                    self.last_entity_states.insert(key, st);
                    changed_states.push((ent.name.clone(), st));
                }
            }
        }

        for stage in &hints.stages {
            if self.fired_hint_stages.contains(&stage.index) {
                continue;
            }
            if let Some(ref matcher) = stage.enter_on
                && self.matcher_matches(
                    matcher,
                    usize::MAX - (stage.index as usize).min(1024),
                    events,
                    &changed_states,
                    entities,
                    prev_stage,
                )
            {
                self.fired_hint_stages.insert(stage.index);
                self.current_stage = stage.index;
                self.apply_trigger_actions(&stage.actions, now_ms, 0, targets, effects);
            }
        }

        for (idx, tr) in hints.triggers.iter().enumerate() {
            if tr.once && self.fired_hint_triggers.contains(&idx) {
                continue;
            }
            if self.matcher_matches(
                &tr.matcher,
                idx,
                events,
                &changed_states,
                entities,
                prev_stage,
            ) {
                if tr.once {
                    self.fired_hint_triggers.insert(idx);
                }
                self.apply_trigger_actions(&tr.actions, now_ms, tr.delay_ms, targets, effects);
            }
        }

        // Fire any `on_stage = N` triggers if stage advanced during this tick.
        if self.current_stage != prev_stage {
            let new_stage = self.current_stage;
            for (idx, tr) in hints.triggers.iter().enumerate() {
                if tr.once && self.fired_hint_triggers.contains(&idx) {
                    continue;
                }
                if tr.matcher == TriggerMatcher::StageEntered(new_stage) {
                    if tr.once {
                        self.fired_hint_triggers.insert(idx);
                    }
                    self.apply_trigger_actions(&tr.actions, now_ms, tr.delay_ms, targets, effects);
                }
            }
        }
    }

    fn matcher_matches(
        &mut self,
        matcher: &TriggerMatcher,
        rule_key: usize,
        events: &[BotTriggerEvent],
        changed_states: &[(String, TriggerEntityState)],
        entities: &[StageEntityObservation],
        prev_stage: u32,
    ) -> bool {
        match matcher {
            TriggerMatcher::OnMapLoad => false,
            TriggerMatcher::Announcement { pattern } => {
                let norm_pat = normalize_match_text(pattern);
                if norm_pat.is_empty() {
                    return false;
                }
                events.iter().any(|ev| {
                    if let BotTriggerEvent::ObjectiveAnnouncement { clean_text, .. } = ev {
                        let norm_txt = normalize_match_text(clean_text);
                        norm_txt.contains(&norm_pat)
                            || goal_name_matches_pattern(clean_text, pattern)
                    } else {
                        false
                    }
                })
            }
            TriggerMatcher::Event {
                kind,
                target_pattern,
                team,
            } => events
                .iter()
                .any(|ev| event_matches_hint_rule(ev, *kind, target_pattern.as_deref(), *team)),
            TriggerMatcher::EntityState { entity, state } => {
                let norm_ent = normalize_match_text(entity);
                changed_states.iter().any(|(name, st)| {
                    *st == *state
                        && (normalize_match_text(name).contains(&norm_ent)
                            || goal_name_matches_pattern(name, entity))
                })
            }
            TriggerMatcher::RegionEnter {
                mins,
                maxs,
                team,
                entity_pattern,
            } => {
                let inside_set = self.hint_region_inside.entry(rule_key).or_default();
                let mut entered = false;
                for ent in entities {
                    if !team.includes(ent.team) && ent.team != BotTeam::Spectator {
                        continue;
                    }
                    if let Some(pat) = entity_pattern
                        && !ent
                            .name
                            .to_ascii_lowercase()
                            .contains(&pat.to_ascii_lowercase())
                        && !goal_name_matches_pattern(&ent.name, pat)
                    {
                        continue;
                    }
                    let inside = point_in_aabb(ent.pos, *mins, *maxs);
                    if inside {
                        if inside_set.insert(ent.entity_num) {
                            entered = true;
                        }
                    } else {
                        inside_set.remove(&ent.entity_num);
                    }
                }
                entered
            }
            TriggerMatcher::RegionExit {
                mins,
                maxs,
                team,
                entity_pattern,
            } => {
                let inside_set = self.hint_region_inside.entry(rule_key).or_default();
                let mut exited = false;
                for ent in entities {
                    if !team.includes(ent.team) && ent.team != BotTeam::Spectator {
                        continue;
                    }
                    if let Some(pat) = entity_pattern
                        && !ent
                            .name
                            .to_ascii_lowercase()
                            .contains(&pat.to_ascii_lowercase())
                        && !goal_name_matches_pattern(&ent.name, pat)
                    {
                        continue;
                    }
                    let inside = point_in_aabb(ent.pos, *mins, *maxs);
                    if inside {
                        inside_set.insert(ent.entity_num);
                    } else if inside_set.remove(&ent.entity_num) {
                        exited = true;
                    }
                }
                exited
            }
            TriggerMatcher::StageEntered(stage) => {
                self.current_stage == *stage && prev_stage != *stage
            }
        }
    }

    pub(super) fn apply_trigger_actions(
        &mut self,
        actions: &[TriggerAction],
        now_ms: u64,
        delay_ms: u32,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        if delay_ms > 0 {
            if self.pending_delayed.len() < MAX_PENDING_DELAYED_ACTIONS {
                self.pending_delayed
                    .push((now_ms.saturating_add(u64::from(delay_ms)), actions.to_vec()));
            }
            return;
        }
        for action in actions {
            self.apply_single_trigger_action(action, targets, effects);
        }
    }

    pub(super) fn flush_delayed_actions(
        &mut self,
        now_ms: u64,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        let mut ready = Vec::new();
        let mut remaining = Vec::new();
        for (fire_at, actions) in self.pending_delayed.drain(..) {
            if fire_at <= now_ms {
                ready.push(actions);
            } else {
                remaining.push((fire_at, actions));
            }
        }
        self.pending_delayed = remaining;
        for batch in ready {
            for action in &batch {
                self.apply_single_trigger_action(action, targets, effects);
            }
        }
    }

    fn apply_single_trigger_action(
        &mut self,
        action: &TriggerAction,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        match action {
            TriggerAction::SetGoalAvailable {
                team,
                available,
                pattern,
            } => {
                targets
                    .goals
                    .set_available_map_goals(*team, *available, pattern);
            }
            TriggerAction::SetGoalPriority {
                pattern,
                priority,
                team,
                class,
            } => {
                targets
                    .goals
                    .set_goal_priority(pattern, *priority, *team, *class);
            }
            TriggerAction::SetRouteNodeEnabled {
                route_node,
                enabled,
            } => {
                targets.goals.routes.set_node_enabled(route_node, *enabled);
            }
            TriggerAction::SetRouteWeight {
                goal_pattern,
                route_node,
                weight,
            } => {
                if !targets
                    .goals
                    .routes
                    .set_goal_branch_weight(goal_pattern, route_node, *weight)
                {
                    targets
                        .goals
                        .routes
                        .add_goal_branch(goal_pattern, RouteBranch::new(route_node, *weight));
                }
            }
            TriggerAction::SetNavGate { target, gate } => {
                apply_nav_gate_update(target, *gate, targets);
                effects.nav_gate_updates.push(NavGateUpdate {
                    target: target.clone(),
                    gate: *gate,
                });
                effects.dynamic_paths_updated = true;
            }
            TriggerAction::SetGoalRole { pattern, role } => {
                targets.goals.set_goal_role(pattern, *role);
            }
            TriggerAction::ClearGoalRole { pattern, role } => {
                targets.goals.clear_goal_role(pattern, *role);
            }
            TriggerAction::SetRoleQuota { team, quota } => {
                targets.goals.roles.add_role_quota(*team, *quota);
                effects.roles_dirty = true;
            }
            TriggerAction::SetSpawn { team, spawn, role } => {
                self.record_spawn_update(*team, spawn.clone(), *role, effects);
            }
            TriggerAction::SetMinClass { team, class, min } => {
                if let Some(cm) = targets.class_manager.as_deref_mut() {
                    cm.set_min_class_count(*team, *class, *min);
                }
                effects.class_min_updates.push((*team, *class, *min));
            }
            TriggerAction::SetMaxClass { team, class, max } => {
                if let Some(cm) = targets.class_manager.as_deref_mut() {
                    cm.set_max_class_count(*team, *class, *max);
                }
                effects.class_max_updates.push((*team, *class, *max));
            }
            TriggerAction::SetMaxUsers { pattern, count } => {
                targets.goals.set_max_users(*count, pattern);
            }
            TriggerAction::LimitToClass {
                pattern,
                team,
                classes,
            } => {
                targets.goals.limit_to_class(pattern, *team, classes);
            }
            TriggerAction::SetStage(stage) => {
                self.current_stage = *stage;
            }
        }
    }
}
