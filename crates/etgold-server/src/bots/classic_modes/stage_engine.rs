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

use etgold_bsp::EgwNavMesh;
use glam::Vec3;

use super::configstrings::ClassicConfigstringState;
use super::events::BotTriggerEvent;
use super::gm_runtime::{GmError, GmRuntime};
use super::hints::{
    ClassicBotHints, NavGateTargetSpec, SpawnTargetSpec, TriggerAction, TriggerEntityState,
    TriggerMatcher,
};
use super::map_script::MapScriptAnalysis;
use super::observer::ClassicWorldObserver;
use super::roles::BotRoleMask;
use super::types::ClassicMapGoals;
use crate::bots::classes::ClassManager;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind, DynamicNavState};
use crate::bots::weapon_restrictions::WeaponRestrictions;

mod helpers;
mod layer1_script;
mod layer2a_hints;
mod layer2b_gm;

#[cfg(test)]
mod tests;

use helpers::{apply_script_setstate, resolve_spawn_spec, team_slot};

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

        // Layer 1 runs first so Layer 2A hints and Layer 2B `.gm` scripts can override it.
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

        // Flush expired delayed actions first, then execute Layer 1 -> Layer 2A -> Layer 2B in
        // ascending precedence order so higher layers cleanly override lower ones.
        self.flush_delayed_actions(now_ms, targets, &mut effects);
        self.step_layer1(events, configstrings, targets, &mut effects);
        self.step_layer2a(now_ms, events, entities, prev_stage, targets, &mut effects);
        self.step_layer2b(now_ms, events, entities, targets, &mut effects);

        effects.stage_index = self.current_stage;
        effects.stage_changed = self.current_stage != prev_stage;
        effects
    }

    pub(super) fn record_spawn_update(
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
