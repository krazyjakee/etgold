//! Unified Classic W:ET Stage Progression Engine (#221).
//!
//! Coordinates all three stage-progression layers with deterministic ascending precedence:
//! 1. **Layer 1** ([`MapScriptAnalysis`] + live `#217` [`BotTriggerEvent`] /
//!    [`ClassicConfigstringState`]): zero-script automatic progression for arbitrary custom `.bsp`
//!    maps.
//! 2. **Layer 2A** ([`ClassicBotHints`] `.bot.toml` v2 `[[stage]]` & `[[trigger]]`): declarative
//!    triggers, delayed rules, region triggers, entity-state triggers, route/nav/role/spawn/class
//!    mutations.
//! 3. **Layer 2B** ([`GmRuntime`] sandboxed Omni-Bot `<map>.gm`): precision Omni-Bot map-script
//!    execution under strict CPU/memory/stack/thread caps.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use etgold_bsp::{EgwNavMesh, NavPolyRef};
use glam::Vec3;

use super::configstrings::ClassicConfigstringState;
use super::events::BotTriggerEvent;
use super::gm_runtime::{
    GmCommand, GmError, GmMaxUsersMode, GmRegionEntity, GmRuntime, GmTriggerInfo,
};
use super::hints::{
    ClassicBotHints, NavGateTargetSpec, SpawnTargetSpec, TriggerAction, TriggerEntityState,
    TriggerEventKind, TriggerMatcher,
};
use super::map_script::{
    InferredStageTransition, MapScriptAnalysis, MapScriptEntityState, normalize_match_text,
};
use super::mutations::goal_name_matches_pattern;
use super::observer::ClassicWorldObserver;
use super::roles::BotRoleMask;
use super::routes::RouteBranch;
use super::types::{ClassicMapGoals, GoalTeamMask, MAX_GOAL_USE_POINTS};
use crate::bots::classes::ClassManager;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind, DynamicNavState};
use crate::bots::weapon_restrictions::WeaponRestrictions;

/// Maximum delayed `.bot.toml` trigger action batches retained concurrently.
const MAX_PENDING_DELAYED_ACTIONS: usize = 128;
/// Default priority boost granted to the inferred active main objective under Layer 1.
const LAYER1_MAIN_OBJECTIVE_PRIORITY: f32 = 1.05;

/// Team (and optional role) `setspawnpt` preference emitted by the stage engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnAssignment {
    pub team: BotTeam,
    pub spawn: SpawnTargetSpec,
    pub role: Option<BotRoleMask>,
}

/// Dynamic navmesh gate update emitted by `.bot.toml` or `.gm` stage rules.
#[derive(Debug, Clone, PartialEq)]
pub struct NavGateUpdate {
    pub target: NavGateTargetSpec,
    pub gate: DynamicGateKind,
}

/// Lightweight live entity observation supplied per tick for region and entity-state triggers.
#[derive(Debug, Clone, PartialEq)]
pub struct StageEntityObservation {
    pub entity_num: i32,
    pub name: String,
    pub team: BotTeam,
    pub class: Option<BotClass>,
    pub pos: Vec3,
    pub state: Option<TriggerEntityState>,
}

/// Mutable subsystem handles updated in place by [`StageProgressionEngine::on_map_load`] and
/// [`StageProgressionEngine::step`].
pub struct StageApplyTargets<'a> {
    pub goals: &'a mut ClassicMapGoals,
    pub class_manager: Option<&'a mut ClassManager>,
    pub weapon_restrictions: Option<&'a mut WeaponRestrictions>,
    pub dynamic_nav: Option<&'a mut DynamicNavState>,
    pub navmesh: Option<&'a EgwNavMesh>,
    pub observer: Option<&'a ClassicWorldObserver>,
}

/// Structured summary of all mutations produced during one map-load or simulation tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StageFrameEffects {
    pub stage_index: u32,
    pub stage_changed: bool,
    pub spawn_updates: Vec<SpawnAssignment>,
    pub nav_gate_updates: Vec<NavGateUpdate>,
    pub dynamic_paths_updated: bool,
    pub class_min_updates: Vec<(BotTeam, BotClass, usize)>,
    pub class_max_updates: Vec<(BotTeam, BotClass, Option<usize>)>,
    pub weapon_toggles: Vec<(Option<BotTeam>, Option<BotClass>, u8, bool)>,
    pub roles_dirty: bool,
    pub debug_messages: Vec<String>,
    pub warnings: Vec<String>,
}

/// Unified Classic W:ET Stage Progression Engine coordinating Layer 1 (`.script`), Layer 2A
/// (`.bot.toml` v2), and Layer 2B (sandboxed `.gm`) scripts.
#[derive(Debug, Clone, Default)]
pub struct StageProgressionEngine {
    map_script: Option<Arc<MapScriptAnalysis>>,
    hints: Option<Arc<ClassicBotHints>>,
    gm_runtime: Option<GmRuntime>,
    gm_source: Option<String>,
    current_stage: u32,
    fired_script_transitions: HashSet<(String, String)>,
    fired_hint_triggers: HashSet<usize>,
    fired_hint_stages: HashSet<u32>,
    hint_region_inside: HashMap<usize, HashSet<i32>>,
    last_entity_states: HashMap<String, TriggerEntityState>,
    pending_delayed: Vec<(u64, Vec<TriggerAction>)>,
    goal_groups: HashMap<String, Vec<String>>,
    team_spawns: [Option<SpawnTargetSpec>; 2],
    role_spawns: Vec<(BotTeam, BotRoleMask, SpawnTargetSpec)>,
    last_main_objectives: [u8; 2],
}

impl StageProgressionEngine {
    /// Create an empty [`StageProgressionEngine`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse and attach a Layer 1 W:ET `maps/<name>.script`.
    pub fn load_map_script(&mut self, raw_script: &str) {
        self.map_script = Some(Arc::new(MapScriptAnalysis::parse(raw_script)));
    }

    /// Builder variant of [`Self::load_map_script`].
    #[must_use]
    pub fn with_map_script(mut self, raw_script: &str) -> Self {
        self.load_map_script(raw_script);
        self
    }

    /// Attach Layer 2A `.bot.toml` hints (including v2 `[[stage]]` and `[[trigger]]` rules).
    pub fn load_hints(&mut self, hints: ClassicBotHints) {
        self.hints = Some(Arc::new(hints));
    }

    /// Builder variant of [`Self::load_hints`].
    #[must_use]
    pub fn with_hints(mut self, hints: ClassicBotHints) -> Self {
        self.load_hints(hints);
        self
    }

    /// Parse and attach a Layer 2B sandboxed Omni-Bot `<map>.gm` script.
    pub fn load_gm_script(&mut self, source: &str) -> Result<(), GmError> {
        let rt = GmRuntime::load_script(source)?;
        self.gm_runtime = Some(rt);
        self.gm_source = Some(source.to_owned());
        Ok(())
    }

    /// Read-only access to the Layer 1 `.script` analysis, if loaded.
    #[inline]
    #[must_use]
    pub fn map_script(&self) -> Option<&MapScriptAnalysis> {
        self.map_script.as_deref()
    }

    /// Read-only access to the Layer 2B `.gm` runtime, if loaded.
    #[inline]
    #[must_use]
    pub const fn gm_runtime(&self) -> Option<&GmRuntime> {
        self.gm_runtime.as_ref()
    }

    /// Current 0-based map stage index (syncs with [`crate::bots::classes::StageObjectiveDemand`]).
    #[inline]
    #[must_use]
    pub const fn current_stage(&self) -> u32 {
        self.current_stage
    }

    /// Reset transient round progression state on `map_restart` (re-initializing the `.gm` VM
    /// cleanly from its cached source if present).
    pub fn reset(&mut self) {
        self.current_stage = 0;
        self.fired_script_transitions.clear();
        self.fired_hint_triggers.clear();
        self.fired_hint_stages.clear();
        self.hint_region_inside.clear();
        self.last_entity_states.clear();
        self.pending_delayed.clear();
        self.goal_groups.clear();
        self.team_spawns = [None, None];
        self.role_spawns.clear();
        self.last_main_objectives = [0, 0];
        if let Some(ref src) = self.gm_source {
            self.gm_runtime = GmRuntime::load_script(src).ok();
        }
    }

    /// Resolve the preferred 1-based W:ET `setspawnpt <N>` index for `(team, role)` against live
    /// `goals.spawns`.
    #[must_use]
    pub fn resolve_spawn_index(
        &self,
        team: BotTeam,
        role: BotRoleMask,
        goals: &ClassicMapGoals,
    ) -> Option<u8> {
        if !matches!(team, BotTeam::Axis | BotTeam::Allies) {
            return None;
        }
        // Role-specific spawn preference takes precedence over team-wide spawn preference.
        if !role.is_empty()
            && let Some((_, _, spec)) = self
                .role_spawns
                .iter()
                .rev()
                .find(|(t, r, _)| *t == team && role.intersects(*r))
        {
            return resolve_spawn_spec(spec, team, goals);
        }
        let slot = team_slot(team)?;
        let spec = self.team_spawns[slot].as_ref()?;
        resolve_spawn_spec(spec, team, goals)
    }

    /// Format a ready-to-send W:ET client command (`"setspawnpt <N>"`) for `(team, role)`.
    #[must_use]
    pub fn resolve_spawn_command(
        &self,
        team: BotTeam,
        role: BotRoleMask,
        goals: &ClassicMapGoals,
    ) -> Option<String> {
        self.resolve_spawn_index(team, role, goals)
            .map(|idx| format!("setspawnpt {idx}"))
    }

    /// Run initial map-load setup across Layer 1 -> Layer 2A -> Layer 2B in deterministic ascending
    /// precedence order.
    pub fn on_map_load(
        &mut self,
        now_ms: u64,
        targets: &mut StageApplyTargets<'_>,
    ) -> StageFrameEffects {
        let mut effects = StageFrameEffects {
            stage_index: self.current_stage,
            ..StageFrameEffects::default()
        };

        // 1. Layer 1: apply initial `spawn` block state from W:ET `.script`.
        if let Some(analysis) = self.map_script.clone() {
            for (target, state) in &analysis.initial_states {
                apply_script_setstate(targets.goals, target, *state);
            }
            for (slot, team) in [(0usize, BotTeam::Axis), (1usize, BotTeam::Allies)] {
                if let Some(ref spawn_name) = analysis.initial_auto_spawns[slot] {
                    self.record_spawn_update(
                        team,
                        SpawnTargetSpec::Name(spawn_name.clone()),
                        None,
                        &mut effects,
                    );
                }
                if let Some(obj_num) = analysis.initial_main_objectives[slot] {
                    self.last_main_objectives[slot] = obj_num;
                }
            }
        }

        // 2. Layer 2A: apply `.bot.toml` v2 stage 0 + `on_map_load = true` triggers.
        if let Some(hints) = self.hints.clone() {
            for stage in &hints.stages {
                if stage.index == 0 && stage.enter_on.is_none() {
                    self.fired_hint_stages.insert(stage.index);
                    self.apply_trigger_actions(&stage.actions, now_ms, 0, targets, &mut effects);
                }
            }
            for (idx, tr) in hints.triggers.iter().enumerate() {
                if tr.matcher == TriggerMatcher::OnMapLoad {
                    if tr.once {
                        self.fired_hint_triggers.insert(idx);
                    }
                    self.apply_trigger_actions(
                        &tr.actions,
                        now_ms,
                        tr.delay_ms,
                        targets,
                        &mut effects,
                    );
                }
            }
        }

        // 3. Layer 2B: execute sandboxed `.gm` `OnMapLoad` + `InitializeRoutes`.
        if let Some(mut gm) = self.gm_runtime.take() {
            match gm.run_on_map_load(now_ms) {
                Ok(cmds) => {
                    for cmd in cmds {
                        self.apply_gm_command(cmd, targets, &mut effects);
                    }
                }
                Err(err) => {
                    effects.warnings.push(format!("gm OnMapLoad error: {err}"));
                }
            }
            self.gm_runtime = Some(gm);
        }

        effects.stage_index = self.current_stage;
        effects
    }

    /// Advance stage progression for one tick using live `#217` trigger events, decoded
    /// configstrings, and live entity positions/states.
    pub fn step(
        &mut self,
        now_ms: u64,
        events: &[BotTriggerEvent],
        configstrings: Option<&ClassicConfigstringState>,
        entities: &[StageEntityObservation],
        targets: &mut StageApplyTargets<'_>,
    ) -> StageFrameEffects {
        let prev_stage = self.current_stage;
        let mut effects = StageFrameEffects {
            stage_index: self.current_stage,
            ..StageFrameEffects::default()
        };

        // 0. Flush any delayed `.bot.toml` trigger batches whose timer expired.
        self.flush_delayed_actions(now_ms, targets, &mut effects);

        // 1. Layer 1: W:ET `.script` + live `#217` events + configstrings.
        self.step_layer1(events, configstrings, targets, &mut effects);

        // 2. Layer 2A: `.bot.toml` v2 triggers & stages (announcements, events, entity states,
        //    AABB regions, and `on_stage` transitions).
        self.step_layer2a(now_ms, events, entities, prev_stage, targets, &mut effects);

        // 3. Layer 2B: sandboxed `.gm` (`OnTrigger`, `OnTriggerRegion`, `sleep`/`thread` tick).
        self.step_layer2b(now_ms, events, entities, targets, &mut effects);

        effects.stage_index = self.current_stage;
        effects.stage_changed = self.current_stage != prev_stage;
        effects
    }

    // -----------------------------------------------------------------------
    // Layer 1 Execution (`.script` + Live Observer / Configstrings)
    // -----------------------------------------------------------------------

    fn step_layer1(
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
                    // Boost matching OID display name goal if published in configstrings.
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

    // -----------------------------------------------------------------------
    // Layer 2A Execution (`.bot.toml` v2 Stages & Triggers)
    // -----------------------------------------------------------------------

    fn step_layer2a(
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

        // Detect newly transitioned entity states once per tick.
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

        // Check `[[stage]]` entry matchers.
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

        // Check `[[trigger]]` rules.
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

    fn apply_trigger_actions(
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

    fn flush_delayed_actions(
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

    // -----------------------------------------------------------------------
    // Layer 2B Execution (Sandboxed Omni-Bot `.gm` Runtime)
    // -----------------------------------------------------------------------

    fn step_layer2b(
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

        // 1. Dispatch announcement & semantic trigger texts to `OnTrigger`.
        // The observer may emit both an announcement and a typed event
        // for one command. Run each matching callback only once per frame.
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

        // 2. Observe live entities against `OnTriggerRegion` AABBs.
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

        // 3. Resume sleeping `sleep`/`thread` fibers.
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

    fn apply_gm_command(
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

    fn record_spawn_update(
        &mut self,
        team: BotTeam,
        spawn: SpawnTargetSpec,
        role: Option<BotRoleMask>,
        effects: &mut StageFrameEffects,
    ) {
        if !matches!(team, BotTeam::Axis | BotTeam::Allies) {
            return;
        }
        if let Some(r) = role {
            if let Some(existing) = self
                .role_spawns
                .iter_mut()
                .find(|(t, existing_r, _)| *t == team && *existing_r == r)
            {
                existing.2 = spawn.clone();
            } else {
                self.role_spawns.push((team, r, spawn.clone()));
            }
        } else if let Some(slot) = team_slot(team) {
            self.team_spawns[slot] = Some(spawn.clone());
        }
        effects
            .spawn_updates
            .push(SpawnAssignment { team, spawn, role });
    }
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

#[inline]
const fn team_slot(team: BotTeam) -> Option<usize> {
    match team {
        BotTeam::Axis => Some(0),
        BotTeam::Allies => Some(1),
        BotTeam::Spectator => None,
    }
}

fn resolve_spawn_spec(
    spec: &SpawnTargetSpec,
    team: BotTeam,
    goals: &ClassicMapGoals,
) -> Option<u8> {
    match spec {
        SpawnTargetSpec::Index(idx) => Some(*idx),
        SpawnTargetSpec::Name(name) => {
            let norm = normalize_match_text(name);
            if norm.is_empty() {
                return None;
            }
            goals
                .spawns
                .iter()
                .find(|sp| sp.active && sp.owner == team && spawn_names_match(&sp.name, &norm))
                .or_else(|| {
                    goals
                        .spawns
                        .iter()
                        .find(|sp| sp.owner == team && spawn_names_match(&sp.name, &norm))
                })
                .and_then(|sp| u8::try_from(sp.entity_index).ok().filter(|&n| n > 0))
        }
    }
}

fn spawn_names_match(spawn_name: &str, norm_query: &str) -> bool {
    let sp_norm = normalize_match_text(spawn_name);
    !sp_norm.is_empty()
        && (sp_norm == norm_query || sp_norm.contains(norm_query) || norm_query.contains(&sp_norm))
}

fn set_spawn_active_by_name(
    goals: &mut ClassicMapGoals,
    raw_name: &str,
    owner_override: Option<BotTeam>,
    active: bool,
) {
    let clean = strip_script_entity_suffixes(raw_name);
    if clean.is_empty() {
        return;
    }
    for sp in &mut goals.spawns {
        if spawn_names_match(&sp.name, &clean) {
            sp.active = active;
            if let Some(team) = owner_override {
                sp.owner = team;
            }
        }
    }
}

fn apply_script_setstate(goals: &mut ClassicMapGoals, target: &str, state: MapScriptEntityState) {
    let clean_target = strip_script_entity_suffixes(target);
    if clean_target.is_empty() {
        return;
    }
    let available = !matches!(state, MapScriptEntityState::Invisible);

    for goal in &mut goals.goals {
        let g_norm = normalize_match_text(&goal.name);
        if g_norm.is_empty() {
            continue;
        }
        if g_norm == clean_target
            || g_norm.contains(&clean_target)
            || clean_target.contains(&g_norm)
        {
            goal.props.set_available_for(BotTeam::Axis, available);
            goal.props.set_available_for(BotTeam::Allies, available);
            goal.active = available;
        }
    }
    set_spawn_active_by_name(goals, target, None, available);
}

fn boost_matching_goal_priority(
    goals: &mut ClassicMapGoals,
    oid_name: &str,
    team: GoalTeamMask,
    priority: f32,
) {
    let norm = normalize_match_text(oid_name);
    if norm.is_empty() {
        return;
    }
    for goal in &mut goals.goals {
        let g_norm = normalize_match_text(&goal.name);
        if !g_norm.is_empty()
            && (g_norm == norm || g_norm.contains(&norm) || norm.contains(&g_norm))
        {
            match team {
                GoalTeamMask::AxisOnly => goal.props.set_priority_for(BotTeam::Axis, priority),
                GoalTeamMask::AlliesOnly => goal.props.set_priority_for(BotTeam::Allies, priority),
                GoalTeamMask::Both => {
                    goal.props.set_priority_for(BotTeam::Axis, priority);
                    goal.props.set_priority_for(BotTeam::Allies, priority);
                }
            }
        }
    }
}

fn strip_script_entity_suffixes(raw: &str) -> String {
    let mut s = normalize_match_text(raw);
    for suffix in [
        " toi",
        " wobj",
        " spawns",
        " spawn",
        " materials",
        " script",
        " trigger",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim().to_owned();
        }
    }
    s
}

fn event_matches_hint_rule(
    ev: &BotTriggerEvent,
    expected_kind: TriggerEventKind,
    target_pattern: Option<&str>,
    team_filter: Option<BotTeam>,
) -> bool {
    let (ev_kind, text, ev_team): (TriggerEventKind, &str, Option<BotTeam>) = match ev {
        BotTriggerEvent::ObjectiveDestroyed {
            target_text, team, ..
        } => (TriggerEventKind::ObjectiveDestroyed, target_text, *team),
        BotTriggerEvent::ConstructibleBuilt {
            target_text, team, ..
        } => (TriggerEventKind::ConstructibleBuilt, target_text, *team),
        BotTriggerEvent::ConstructibleDestroyed {
            target_text, team, ..
        } => (TriggerEventKind::ConstructibleDestroyed, target_text, *team),
        BotTriggerEvent::DynamitePlanted {
            target_text, team, ..
        } => (TriggerEventKind::DynamitePlanted, target_text, *team),
        BotTriggerEvent::DynamiteDefused {
            target_text, team, ..
        } => (TriggerEventKind::DynamiteDefused, target_text, *team),
        BotTriggerEvent::FlagStolen {
            item_text, team, ..
        } => (TriggerEventKind::FlagStolen, item_text, *team),
        BotTriggerEvent::FlagDropped {
            item_text, team, ..
        } => (TriggerEventKind::FlagDropped, item_text, *team),
        BotTriggerEvent::FlagReturned {
            item_text, team, ..
        } => (TriggerEventKind::FlagReturned, item_text, *team),
        BotTriggerEvent::FlagCaptured {
            item_text, team, ..
        } => (TriggerEventKind::FlagCaptured, item_text, *team),
        BotTriggerEvent::CheckpointCaptured {
            target_text, team, ..
        } => (TriggerEventKind::CheckpointCaptured, target_text, *team),
        BotTriggerEvent::MoverDamaged { target_text, .. } => {
            (TriggerEventKind::MoverDamaged, target_text, None)
        }
        BotTriggerEvent::MoverRepaired { target_text, .. } => {
            (TriggerEventKind::MoverRepaired, target_text, None)
        }
        _ => return false,
    };

    if ev_kind != expected_kind {
        return false;
    }
    if let Some(req_team) = team_filter
        && ev_team != Some(req_team)
    {
        return false;
    }
    if let Some(pat) = target_pattern {
        let norm_pat = normalize_match_text(pat);
        let norm_txt = normalize_match_text(text);
        if !norm_pat.is_empty()
            && !norm_txt.contains(&norm_pat)
            && !goal_name_matches_pattern(text, pat)
        {
            return false;
        }
    }
    true
}

fn trigger_event_to_gm_text(ev: &BotTriggerEvent) -> Option<(String, GmTriggerInfo)> {
    match ev {
        BotTriggerEvent::ObjectiveAnnouncement { clean_text, .. } => Some((
            clean_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: None,
                action: clean_text.clone(),
            },
        )),
        BotTriggerEvent::ObjectiveDestroyed { target_text, .. }
        | BotTriggerEvent::ConstructibleBuilt { target_text, .. }
        | BotTriggerEvent::ConstructibleDestroyed { target_text, .. }
        | BotTriggerEvent::DynamitePlanted { target_text, .. }
        | BotTriggerEvent::DynamiteDefused { target_text, .. }
        | BotTriggerEvent::CheckpointCaptured { target_text, .. }
        | BotTriggerEvent::MoverDamaged { target_text, .. }
        | BotTriggerEvent::MoverRepaired { target_text, .. } => Some((
            target_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: Some(target_text.clone()),
                action: target_text.clone(),
            },
        )),
        BotTriggerEvent::FlagStolen { item_text, .. }
        | BotTriggerEvent::FlagDropped { item_text, .. }
        | BotTriggerEvent::FlagReturned { item_text, .. }
        | BotTriggerEvent::FlagCaptured { item_text, .. } => Some((
            item_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: Some(item_text.clone()),
                action: item_text.clone(),
            },
        )),
        _ => None,
    }
}

fn apply_nav_gate_update(
    target: &NavGateTargetSpec,
    gate: DynamicGateKind,
    targets: &mut StageApplyTargets<'_>,
) {
    let (Some(nav), Some(dyn_nav)) = (targets.navmesh, targets.dynamic_nav.as_deref_mut()) else {
        return;
    };
    let bounds_opt: Option<(Vec3, Vec3)> = match target {
        NavGateTargetSpec::ByAabb { mins, maxs } => Some((*mins, *maxs)),
        NavGateTargetSpec::ByName(name) => targets.observer.and_then(|observer| {
            let norm = normalize_match_text(name);
            observer
                .inline_models
                .iter()
                .find_map(|(&model_idx, entry)| {
                    let entry_norm = normalize_match_text(&entry.name);
                    if entry_norm == norm
                        || entry_norm.contains(&norm)
                        || norm.contains(&entry_norm)
                    {
                        let tracked = observer.tracked_brushes.get(&model_idx)?;
                        (tracked.absmin.x < tracked.absmax.x
                            && tracked.absmin.y < tracked.absmax.y
                            && tracked.absmin.z < tracked.absmax.z)
                            .then_some((tracked.absmin, tracked.absmax))
                    } else {
                        None
                    }
                })
        }),
    };
    if let Some((mins, maxs)) = bounds_opt {
        for poly_ref in find_overlapping_nav_polys(nav, mins, maxs) {
            dyn_nav.set_poly_gate(poly_ref, gate);
        }
    }
}

fn find_overlapping_nav_polys(nav: &EgwNavMesh, bmins: Vec3, bmaxs: Vec3) -> Vec<NavPolyRef> {
    let pad = Vec3::new(16.0, 16.0, 32.0);
    let qmins = bmins.min(bmaxs) - pad;
    let qmaxs = bmins.max(bmaxs) + pad;
    let mut polys = Vec::new();
    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if tile.polys.is_empty()
            || tile.maxs.x < qmins.x
            || tile.mins.x > qmaxs.x
            || tile.maxs.y < qmins.y
            || tile.mins.y > qmaxs.y
            || tile.maxs.z < qmins.z
            || tile.mins.z > qmaxs.z
        {
            continue;
        }
        let Ok(tile_u16) = u16::try_from(tile_idx) else {
            break;
        };
        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            if poly.maxs.x < qmins.x
                || poly.mins.x > qmaxs.x
                || poly.maxs.y < qmins.y
                || poly.mins.y > qmaxs.y
                || poly.maxs.z < qmins.z
                || poly.mins.z > qmaxs.z
            {
                continue;
            }
            if let Ok(poly_u16) = u16::try_from(poly_idx) {
                polys.push(NavPolyRef::new(tile_u16, poly_u16));
            }
        }
    }
    polys
}

fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&pos.x)
        && (mins.y..=maxs.y).contains(&pos.y)
        && (mins.z..=maxs.z).contains(&pos.z)
}

#[cfg(test)]
mod tests {
    use etgold_physics::bg_classes::WP_FLAMETHROWER;

    use super::*;
    use crate::bots::classic_modes::configstrings::{CS_MAIN_ALLIES_OBJECTIVE, CS_OID_TRIGGERS};
    use crate::bots::classic_modes::events::ServerCommandChannel;
    use crate::bots::classic_modes::routes::RouteNode;
    use crate::bots::classic_modes::types::{ClassicGoal, ClassicGoalKind, ClassicSpawnPoint};
    use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

    fn make_oasis_test_goals() -> ClassicMapGoals {
        let mut mg = ClassicMapGoals::default();
        mg.add_goal(ClassicGoal::new(
            blackboard_goal_id("PLANT_Old_City_Wall"),
            "PLANT_Old_City_Wall",
            Vec3::new(200.0, 0.0, 0.0),
            0.85,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::PlantExplosive {
                attacker_team: GoalTeamMask::AlliesOnly,
                covert_satchel_ok: false,
                destroyed: false,
            },
        ));
        mg.add_goal(ClassicGoal::new(
            blackboard_goal_id("PLANT_North_Pak"),
            "PLANT_North_Pak",
            Vec3::new(900.0, 200.0, 0.0),
            0.80,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::PlantExplosive {
                attacker_team: GoalTeamMask::AlliesOnly,
                covert_satchel_ok: false,
                destroyed: false,
            },
        ));
        mg.add_goal(ClassicGoal::new(
            blackboard_goal_id("PLANT_South_Pak"),
            "PLANT_South_Pak",
            Vec3::new(900.0, -200.0, 0.0),
            0.80,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::PlantExplosive {
                attacker_team: GoalTeamMask::AlliesOnly,
                covert_satchel_ok: false,
                destroyed: false,
            },
        ));
        mg.add_goal(ClassicGoal::new(
            blackboard_goal_id("DEFEND_north_1"),
            "DEFEND_north_1",
            Vec3::new(850.0, 180.0, 0.0),
            0.60,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::Defend {
                team_mask: GoalTeamMask::AxisOnly,
            },
        ));
        mg.add_goal(ClassicGoal::new(
            blackboard_goal_id("DEFEND_south_1"),
            "DEFEND_south_1",
            Vec3::new(850.0, -180.0, 0.0),
            0.60,
            GoalSlotCaps::new(2, 1),
            ClassicGoalKind::Defend {
                team_mask: GoalTeamMask::AxisOnly,
            },
        ));
        mg.spawns.push(ClassicSpawnPoint {
            id: blackboard_goal_id("sp_allied_camp"),
            entity_index: 1,
            name: "Allied Camp".to_owned(),
            origin: Vec3::new(-500.0, 0.0, 0.0),
            owner: BotTeam::Allies,
            active: true,
        });
        mg.spawns.push(ClassicSpawnPoint {
            id: blackboard_goal_id("sp_old_city"),
            entity_index: 2,
            name: "Old City".to_owned(),
            origin: Vec3::new(300.0, 0.0, 0.0),
            owner: BotTeam::Allies,
            active: false,
        });
        mg.spawns.push(ClassicSpawnPoint {
            id: blackboard_goal_id("sp_garrison"),
            entity_index: 3,
            name: "Garrison".to_owned(),
            origin: Vec3::new(1_200.0, 0.0, 0.0),
            owner: BotTeam::Axis,
            active: true,
        });
        mg.routes.add_node(
            RouteNode::new("ROUTE_old_city_wall", Vec3::new(350.0, 0.0, 0.0)).with_enabled(false),
        );
        mg.routes.add_node(RouteNode::new(
            "ROUTE_tunnel",
            Vec3::new(350.0, -400.0, 0.0),
        ));
        mg.routes.add_goal_route(
            "PLANT_South_Pak",
            vec![
                RouteBranch::new("ROUTE_old_city_wall", 1.0),
                RouteBranch::new("ROUTE_tunnel", 1.0),
            ],
        );
        mg
    }

    #[test]
    fn layer1_zero_script_map_progresses_stages_goals_and_spawns_automatically() {
        let script = r#"
game_manager
{
    spawn
    {
        wm_set_defending_team 0
        wm_number_of_objectives 2
        wm_set_main_objective 1 0
        wm_set_main_objective 1 1
        setautospawn "Allied Camp" 1
        setstate north_pak_toi invisible
        setstate south_pak_toi invisible
    }
}
old_city_wall
{
    death
    {
        wm_announce "Allies have breached the Old City wall!"
        wm_set_main_objective 2 0
        wm_set_main_objective 2 1
        setautospawn "Old City" 1
        setstate old_city_wall_toi invisible
        setstate north_pak_toi default
        setstate south_pak_toi default
    }
}
"#;
        let mut goals = make_oasis_test_goals();
        let mut engine = StageProgressionEngine::new().with_map_script(script);

        let mut targets = StageApplyTargets {
            goals: &mut goals,
            class_manager: None,
            weapon_restrictions: None,
            dynamic_nav: None,
            navmesh: None,
            observer: None,
        };
        engine.on_map_load(0, &mut targets);

        // On load: stage 0, North/South Pak locked invisible, Allies spawn at Allied Camp (1).
        assert_eq!(engine.current_stage(), 0);
        assert!(
            !targets
                .goals
                .goal(blackboard_goal_id("PLANT_North_Pak"))
                .unwrap()
                .active
        );
        assert!(
            targets
                .goals
                .goal(blackboard_goal_id("PLANT_Old_City_Wall"))
                .unwrap()
                .active
        );
        assert_eq!(
            engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
            Some("setspawnpt 1".to_owned())
        );

        // Wall blows -> Layer 1 unlocks North/South Pak, disables Wall, shifts Allies to Old City!
        let mut cs = ClassicConfigstringState::new();
        cs.apply(CS_OID_TRIGGERS + 1, "North Pak");
        cs.apply(CS_MAIN_ALLIES_OBJECTIVE, "2");
        let ev = BotTriggerEvent::ObjectiveAnnouncement {
            channel: ServerCommandChannel::WmAnnounce,
            raw_text: "Allies have breached the Old City wall!".to_owned(),
            clean_text: "Allies have breached the Old City wall!".to_owned(),
            level_time_ms: 20_000,
        };
        let fx = engine.step(20_000, &[ev], Some(&cs), &[], &mut targets);
        assert!(fx.stage_changed);
        assert_eq!(fx.stage_index, 1);
        assert!(
            !targets
                .goals
                .goal(blackboard_goal_id("PLANT_Old_City_Wall"))
                .unwrap()
                .active
        );
        assert!(
            targets
                .goals
                .goal(blackboard_goal_id("PLANT_North_Pak"))
                .unwrap()
                .active
        );
        assert!(
            targets
                .goals
                .goal(blackboard_goal_id("PLANT_South_Pak"))
                .unwrap()
                .active
        );
        assert_eq!(
            engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
            Some("setspawnpt 2".to_owned())
        );
    }

    #[test]
    fn layer2a_bot_toml_v2_drives_full_multi_stage_progression_without_gm() {
        let toml = r#"
[[stage]]
index = 0
name = "wall"
enable_allies = ["PLANT_Old_City_Wall"]
disable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
allies_spawn = "Allied Camp"
min_class = ["allies:engineer=2"]

[[trigger]]
name = "wall_blown"
on_announce = "Allies have breached the Old City wall"
once = true
set_stage = 1
disable_allies = ["PLANT_Old_City_Wall"]
enable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
set_priority = ["allies:engineer:PLANT_North_Pak=1.0"]
enable_routes = ["ROUTE_old_city_wall"]
set_route_weight = ["PLANT_South_Pak:ROUTE_old_city_wall=5.0"]
set_goal_role = ["DEFEND_north_.*=DEFENDER1", "DEFEND_south_.*=DEFENDER2"]
set_role_quota = ["axis:DEFENDER1:0.5:min=1", "axis:DEFENDER2:0.5:min=1"]
allies_spawn = "2"
min_class = ["allies:engineer=3"]
max_class = ["allies:covertops=1"]
"#;
        let hints = ClassicBotHints::parse_toml(toml).expect("parse v2 toml");
        let mut goals = make_oasis_test_goals();
        let mut class_mgr = ClassManager::new();
        let mut engine = StageProgressionEngine::new().with_hints(hints);

        let mut targets = StageApplyTargets {
            goals: &mut goals,
            class_manager: Some(&mut class_mgr),
            weapon_restrictions: None,
            dynamic_nav: None,
            navmesh: None,
            observer: None,
        };
        engine.on_map_load(0, &mut targets);
        assert_eq!(
            targets
                .class_manager
                .as_ref()
                .unwrap()
                .allies_limits
                .engineer
                .min,
            2
        );
        assert!(
            !targets
                .goals
                .goal(blackboard_goal_id("PLANT_North_Pak"))
                .unwrap()
                .props
                .is_available_for(BotTeam::Allies)
        );

        let ev = BotTriggerEvent::ObjectiveAnnouncement {
            channel: ServerCommandChannel::WmAnnounce,
            raw_text: "Allies have breached the Old City wall!".to_owned(),
            clean_text: "Allies have breached the Old City wall!".to_owned(),
            level_time_ms: 15_000,
        };
        let fx = engine.step(15_000, &[ev], None, &[], &mut targets);
        assert!(fx.stage_changed);
        assert_eq!(fx.stage_index, 1);
        assert!(fx.roles_dirty);
        assert!(
            targets
                .goals
                .goal(blackboard_goal_id("PLANT_North_Pak"))
                .unwrap()
                .props
                .is_available_for(BotTeam::Allies)
        );
        assert_eq!(
            targets
                .goals
                .goal(blackboard_goal_id("DEFEND_north_1"))
                .unwrap()
                .props
                .role_mask,
            BotRoleMask::DEFENDER1
        );
        assert!(
            targets
                .goals
                .routes
                .node("ROUTE_old_city_wall")
                .unwrap()
                .enabled
        );
        assert_eq!(
            targets
                .class_manager
                .as_ref()
                .unwrap()
                .allies_limits
                .engineer
                .min,
            3
        );
        assert_eq!(
            targets
                .class_manager
                .as_ref()
                .unwrap()
                .allies_limits
                .covert_ops
                .max,
            Some(1)
        );
        assert_eq!(
            engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
            Some("setspawnpt 2".to_owned())
        );
    }

    #[test]
    fn layer2b_gm_script_drives_goals_routes_roles_spawns_weapons_and_classes_end_to_end() {
        let gm = r#"
global Map =
{
    Roles =
    {
        AXIS =
        {
            DEFENDER1 = { numbots = 3, minbots = 1, spawnpt = 3 },
            DEFENDER2 = { numbots = 3, minbots = 1 },
        },
    },

    Wall_Destroyed = function( trigger )
    {
        SetAvailableMapGoals( TEAM.ALLIES, false, "PLANT_Old_City_Wall" );
        SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_North_Pak", "PLANT_South_Pak" } );
        SetGoalRole( "DEFEND_north_.*", ROLE.DEFENDER1 );
        SetGoalRole( "DEFEND_south_.*", ROLE.DEFENDER2 );
        Util.ChangeSpawn( TEAM.ALLIES, 2 );
        Server.MinClassCount[TEAM.ALLIES][CLASS.ENGINEER] = 3;
        thread( Map.Delayed_Defense );
    },

    Delayed_Defense = function()
    {
        sleep( 1.5 );
        SetGoalPriority( "DEFEND_north_1", 0.92, TEAM.AXIS );
    },
};

global OnMapLoad = function()
{
    SetAvailableMapGoals( TEAM.ALLIES, false, { "PLANT_North_Pak", "PLANT_South_Pak" } );
    WeaponTable.SetWeaponAvailability( CLASS.SOLDIER, WEAPON.FLAMETHROWER, false );
    OnTrigger( "Allies have breached the Old City wall!", Map.Wall_Destroyed );
};

global InitializeRoutes = function()
{
    MapRoutes =
    {
        PLANT_South_Pak =
        {
            ROUTE_AlliedSpawn =
            {
                ROUTE_old_city_wall = { Weight = 6 },
                ROUTE_tunnel = { Weight = 1 },
            },
        },
    };
    Util.Routes( MapRoutes );
};
"#;
        let mut goals = make_oasis_test_goals();
        goals.routes.set_node_enabled("ROUTE_old_city_wall", true);
        let mut class_mgr = ClassManager::new();
        let mut wep_res = WeaponRestrictions::new();
        let mut engine = StageProgressionEngine::new();
        engine.load_gm_script(gm).expect("load gm");

        let mut targets = StageApplyTargets {
            goals: &mut goals,
            class_manager: Some(&mut class_mgr),
            weapon_restrictions: Some(&mut wep_res),
            dynamic_nav: None,
            navmesh: None,
            observer: None,
        };
        let load_fx = engine.on_map_load(1_000, &mut targets);
        assert!(load_fx.warnings.is_empty());
        assert!(load_fx.roles_dirty);
        assert!(
            !targets
                .weapon_restrictions
                .as_ref()
                .unwrap()
                .is_weapon_allowed(BotTeam::Axis, BotClass::Soldier, WP_FLAMETHROWER as u8)
        );
        assert_eq!(
            engine.resolve_spawn_command(BotTeam::Axis, BotRoleMask::DEFENDER1, targets.goals),
            Some("setspawnpt 3".to_owned())
        );

        let ev = BotTriggerEvent::ObjectiveAnnouncement {
            channel: ServerCommandChannel::WmAnnounce,
            raw_text: "Allies have breached the Old City wall!".to_owned(),
            clean_text: "Allies have breached the Old City wall!".to_owned(),
            level_time_ms: 5_000,
        };
        let fx = engine.step(5_000, &[ev], None, &[], &mut targets);
        assert!(fx.warnings.is_empty());
        assert!(
            targets
                .goals
                .goal(blackboard_goal_id("PLANT_North_Pak"))
                .unwrap()
                .props
                .is_available_for(BotTeam::Allies)
        );
        assert_eq!(
            targets
                .class_manager
                .as_ref()
                .unwrap()
                .allies_limits
                .engineer
                .min,
            3
        );

        // Advance past `sleep(1.5)` timer -> priority override executes!
        let _ = engine.step(6_600, &[], None, &[], &mut targets);
        let north_def = targets
            .goals
            .goal(blackboard_goal_id("DEFEND_north_1"))
            .unwrap();
        let eff_prio =
            north_def
                .props
                .priority_for(BotTeam::Axis, BotClass::Soldier, north_def.base_priority);
        assert!((eff_prio - 0.92).abs() < 1e-4);
    }
}
