use super::helpers::{
    apply_script_setstate, boost_matching_goal_priority, set_spawn_active_by_name, team_slot,
};
use super::{
    LAYER1_MAIN_OBJECTIVE_PRIORITY, StageApplyTargets, StageFrameEffects, StageProgressionEngine,
};
use crate::bots::classic_modes::configstrings::ClassicConfigstringState;
use crate::bots::classic_modes::events::BotTriggerEvent;
use crate::bots::classic_modes::hints::SpawnTargetSpec;
use crate::bots::classic_modes::map_script::{InferredStageTransition, MapScriptAnalysis};
use crate::bots::classic_modes::types::GoalTeamMask;
use crate::bots::path::BotTeam;

impl StageProgressionEngine {
    pub(super) fn step_layer1(
        &mut self,
        events: &[BotTriggerEvent],
        configstrings: Option<&ClassicConfigstringState>,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        let Some(analysis) = self.map_script.clone() else {
            // Even without a `.script` file, track live `CS_MAIN_*_OBJECTIVE` shifts so
            // `current_stage` stays synchronized with `qagame`.
            if let Some(cs) = configstrings {
                self.sync_stage_from_configstrings_only(cs);
            }
            return;
        };

        for ev in events {
            for tr in analysis.match_trigger_event(ev) {
                self.apply_script_transition(&analysis, tr, targets, effects);
            }
        }

        if let Some(cs) = configstrings {
            let pairs = [
                (0usize, BotTeam::Axis, cs.main_axis_objective),
                (1usize, BotTeam::Allies, cs.main_allies_objective),
            ];
            for (slot, team, obj_num) in pairs {
                if obj_num > 0 && obj_num != self.last_main_objectives[slot] {
                    self.last_main_objectives[slot] = obj_num;
                    if let Some(stage_idx) = analysis.stage_index_for_objective(obj_num) {
                        self.current_stage = self.current_stage.max(stage_idx);
                    }
                    if let Some(tr) = analysis.transition_for_main_objective(team, obj_num) {
                        self.apply_script_transition(&analysis, tr, targets, effects);
                    }
                    let oid_idx = usize::from(obj_num.saturating_sub(1));
                    let oid_name = cs.oid_display_name(oid_idx);
                    if !oid_name.is_empty() {
                        boost_matching_goal_priority(
                            targets.goals,
                            oid_name,
                            GoalTeamMask::from_team(team),
                            LAYER1_MAIN_OBJECTIVE_PRIORITY,
                        );
                    }
                }
            }
        }
    }

    fn sync_stage_from_configstrings_only(&mut self, cs: &ClassicConfigstringState) {
        let pairs = [
            (0usize, cs.main_axis_objective),
            (1usize, cs.main_allies_objective),
        ];
        for (slot, obj_num) in pairs {
            if obj_num > 0 && obj_num != self.last_main_objectives[slot] {
                self.last_main_objectives[slot] = obj_num;
                self.current_stage = self.current_stage.max(u32::from(obj_num - 1));
            }
        }
    }

    fn apply_script_transition(
        &mut self,
        analysis: &MapScriptAnalysis,
        tr: &InferredStageTransition,
        targets: &mut StageApplyTargets<'_>,
        effects: &mut StageFrameEffects,
    ) {
        let key = (
            tr.source_block.to_ascii_lowercase(),
            tr.source_event.to_ascii_lowercase(),
        );
        if !self.fired_script_transitions.insert(key) {
            return;
        }

        for (target, state) in &tr.entity_states {
            apply_script_setstate(targets.goals, target, *state);
        }
        for (team, spawn_name) in &tr.auto_spawns {
            // Also mark any matching spawn active so `select_optimal_spawn` sees it immediately.
            set_spawn_active_by_name(targets.goals, spawn_name, Some(*team), true);
            self.record_spawn_update(
                *team,
                SpawnTargetSpec::Name(spawn_name.clone()),
                None,
                effects,
            );
        }
        for unlocked in &tr.unlocked_spawns {
            set_spawn_active_by_name(targets.goals, unlocked, None, true);
        }
        for locked in &tr.locked_spawns {
            set_spawn_active_by_name(targets.goals, locked, None, false);
        }
        for &(team, obj_num) in &tr.main_objectives {
            if let Some(slot) = team_slot(team) {
                self.last_main_objectives[slot] = obj_num;
            }
            if let Some(stage_idx) = analysis.stage_index_for_objective(obj_num) {
                self.current_stage = self.current_stage.max(stage_idx);
            }
        }
    }
}
