use glam::Vec3;

use super::roles::{BotRoleMask, RoleQuota};
use super::types::{
    BotHintSpotKind, ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalProperties, GoalTeamMask,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind};
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Maximum tactical `[[spot]]` entries accepted from one `.bot.toml` file.
const MAX_HINT_SPOTS: usize = 256;

/// Maximum per-objective `[[objective]]` override entries accepted from one `.bot.toml` file.
const MAX_OBJECTIVE_OVERRIDES: usize = 64;

/// Maximum win-objective IDs accepted in `[objectives] win_objectives = [...]`.
const MAX_HINT_WIN_OBJECTIVES: usize = 64;

/// Maximum declarative `[[trigger]]` rules accepted from one `.bot.toml` v2 file.
pub const MAX_HINT_TRIGGERS: usize = 128;

/// Maximum declarative `[[stage]]` definitions accepted from one `.bot.toml` v2 file.
pub const MAX_HINT_STAGES: usize = 32;

/// Maximum actions allowed inside a single `[[trigger]]` or `[[stage]]` block.
pub const MAX_ACTIONS_PER_TRIGGER: usize = 64;

/// Single tactical spot loaded from an optional `.bot.toml` declarative map hint file.
#[derive(Debug, Clone, PartialEq)]
pub struct BotHintSpot {
    pub name: String,
    pub kind: BotHintSpotKind,
    pub team: GoalTeamMask,
    pub pos: Vec3,
    pub aim_dir: Option<Vec3>,
    pub preferred_class: Option<BotClass>,
    pub priority: f32,
    pub max_users: usize,
    /// Also offer this spot as a via point on the way to matching goals.
    pub route_for: Option<String>,
}

/// Optional `.egw` objective-map defending-team override from `[objectives]` in `.bot.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DefendingTeamOverride {
    Axis,
    Allies,
    /// Explicitly treat both teams as balanced (symmetric offense/defense).
    None,
}

impl DefendingTeamOverride {
    /// Parse `"axis"`, `"allies"`, or `"none"` / `"balanced"` from `.bot.toml`.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "axis" | "r" | "red" => Some(Self::Axis),
            "allies" | "allied" | "b" | "blue" => Some(Self::Allies),
            "none" | "balanced" | "both" | "neutral" => Some(Self::None),
            _ => None,
        }
    }
}

/// Optional per-objective override entry from `[[objective]]` in `.bot.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectiveHintOverride {
    /// Target `egw_objective` `objective_id` (matched case-insensitively).
    pub id: String,
    /// Optional priority weight multiplier (clamped `0.1..=5.0`).
    pub priority: Option<f32>,
    /// Optional override marking whether this objective counts as a win objective.
    pub is_win_objective: Option<bool>,
    /// Optional stage/priority ordering index (lower numbers are tackled first).
    pub order: Option<usize>,
    /// Optional perimeter radius (Quake units, clamped `96.0..=2048.0`) for escort/defense rings.
    pub perimeter_radius: Option<f32>,
    /// Optional enable/disable toggle (`false` instructs bots to ignore this objective).
    pub enabled: Option<bool>,
}

/// Optional `[objectives]` + `[[objective]]` overrides parsed from `maps/<name>.bot.toml` for
/// non-territory `.egw` objective maps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectiveMapHints {
    /// Optional override for `worldspawn`'s `egw_defending_team`.
    pub defending_team: Option<DefendingTeamOverride>,
    /// Optional ordered list overriding `worldspawn`'s `egw_win_objectives`.
    pub win_objectives: Option<Vec<String>>,
    /// Optional attacking-team offense ratio (clamped `0.2..=1.0`).
    pub offense_ratio: Option<f32>,
    /// Optional defending-team defense ratio (clamped `0.2..=1.0`).
    pub defense_ratio: Option<f32>,
    /// Per-objective overrides keyed by `objective_id`.
    pub overrides: Vec<ObjectiveHintOverride>,
}

/// Typed `#217` event kind matched by `.bot.toml` v2 `[[trigger]]` `on_event` rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerEventKind {
    ObjectiveDestroyed,
    ConstructibleBuilt,
    ConstructibleDestroyed,
    DynamitePlanted,
    DynamiteDefused,
    FlagStolen,
    FlagDropped,
    FlagReturned,
    FlagCaptured,
    CheckpointCaptured,
    MoverDamaged,
    MoverRepaired,
}

impl TriggerEventKind {
    /// Parse a `.bot.toml` `on_event` token.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "objective_destroyed" | "destroyed" | "blown" | "breached" => {
                Some(Self::ObjectiveDestroyed)
            }
            "constructible_built" | "built" | "constructed" => Some(Self::ConstructibleBuilt),
            "constructible_destroyed" => Some(Self::ConstructibleDestroyed),
            "dynamite_planted" | "planted" => Some(Self::DynamitePlanted),
            "dynamite_defused" | "defused" => Some(Self::DynamiteDefused),
            "flag_stolen" | "stolen" => Some(Self::FlagStolen),
            "flag_dropped" | "dropped" => Some(Self::FlagDropped),
            "flag_returned" | "returned" => Some(Self::FlagReturned),
            "flag_captured" | "secured" | "captured" => Some(Self::FlagCaptured),
            "checkpoint_captured" | "checkpoint" => Some(Self::CheckpointCaptured),
            "mover_damaged" | "damaged" => Some(Self::MoverDamaged),
            "mover_repaired" | "repaired" => Some(Self::MoverRepaired),
            _ => None,
        }
    }
}

/// Entity or inline brush state matched by `.bot.toml` v2 `on_entity_state` rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerEntityState {
    Default,
    Invisible,
    UnderConstruction,
    Built,
    Destroyed,
    Open,
    Closed,
    Damaged,
}

impl TriggerEntityState {
    /// Parse a `.bot.toml` entity-state keyword.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "default" | "active" | "solid" => Some(Self::Default),
            "invisible" | "hidden" | "disabled" => Some(Self::Invisible),
            "underconstruction" | "under_construction" => Some(Self::UnderConstruction),
            "built" | "constructed" => Some(Self::Built),
            "destroyed" | "blown" | "broken" => Some(Self::Destroyed),
            "open" | "opened" => Some(Self::Open),
            "closed" | "locked" => Some(Self::Closed),
            "damaged" => Some(Self::Damaged),
            _ => None,
        }
    }
}

/// Condition determining when a declarative `.bot.toml` v2 `[[trigger]]` or `[[stage]]` fires.
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerMatcher {
    /// Fire once on map load / round start.
    OnMapLoad,
    /// Match a server announcement (`wm_announce`, `cp`, `cpm`, `bp`) case-insensitively.
    Announcement { pattern: String },
    /// Match a typed [`super::events::BotTriggerEvent`] with optional target/team filters.
    Event {
        kind: TriggerEventKind,
        target_pattern: Option<String>,
        team: Option<BotTeam>,
    },
    /// Match a live entity / brush state transition (`<entity>:<state>`).
    EntityState {
        entity: String,
        state: TriggerEntityState,
    },
    /// Match a player or scripted mover entering an id Tech 3 Z-up AABB volume.
    RegionEnter {
        mins: Vec3,
        maxs: Vec3,
        team: GoalTeamMask,
        entity_pattern: Option<String>,
    },
    /// Match a player or scripted mover exiting an id Tech 3 Z-up AABB volume.
    RegionExit {
        mins: Vec3,
        maxs: Vec3,
        team: GoalTeamMask,
        entity_pattern: Option<String>,
    },
    /// Fire when the stage progression engine transitions into `stage_index`.
    StageEntered(u32),
}

/// Spawn target selector for `.bot.toml` `setspawnpt` rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpawnTargetSpec {
    /// Explicit 1-based W:ET `setspawnpt <N>` index (`1..=16`).
    Index(u8),
    /// Human-readable spawn description resolved against `ClassicMapGoals::spawns`.
    Name(String),
}

impl SpawnTargetSpec {
    /// Parse an integer spawn index (`"1".."16"`) or spawn description string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(n) = trimmed.parse::<u8>()
            && (1..=16).contains(&n)
        {
            return Some(Self::Index(n));
        }
        Some(Self::Name(trimmed.to_owned()))
    }
}

/// Target selector for a dynamic navmesh gate update inside `.bot.toml`.
#[derive(Debug, Clone, PartialEq)]
pub enum NavGateTargetSpec {
    /// Match an inline BSP entity/brush name in [`super::ClassicWorldObserver`].
    ByName(String),
    /// Match every navmesh polygon overlapping an explicit Z-up world AABB.
    ByAabb { mins: Vec3, maxs: Vec3 },
}

/// Concrete gameplay mutation executed when a `.bot.toml` v2 `[[trigger]]` or `[[stage]]` fires.
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerAction {
    /// Toggle per-team availability on all goals matching `pattern`.
    SetGoalAvailable {
        team: GoalTeamMask,
        available: bool,
        pattern: String,
    },
    /// Override priority on matching goals for `team` (and optional `class`).
    SetGoalPriority {
        pattern: String,
        priority: f32,
        team: GoalTeamMask,
        class: Option<BotClass>,
    },
    /// Enable or disable a [`super::RouteNode`] in [`super::RouteTable`].
    SetRouteNodeEnabled { route_node: String, enabled: bool },
    /// Adjust the weight of a branch `(goal_pattern -> route_node)` in [`super::RouteTable`].
    SetRouteWeight {
        goal_pattern: String,
        route_node: String,
        weight: f32,
    },
    /// Update a dynamic navmesh gate in [`crate::bots::path::DynamicNavState`].
    SetNavGate {
        target: NavGateTargetSpec,
        gate: DynamicGateKind,
    },
    /// Add Omni-Bot `ROLE.*` bits onto matching goals.
    SetGoalRole { pattern: String, role: BotRoleMask },
    /// Clear Omni-Bot `ROLE.*` bits from matching goals.
    ClearGoalRole { pattern: String, role: BotRoleMask },
    /// Append or update a team [`RoleQuota`] in [`super::RoleManager`].
    SetRoleQuota { team: BotTeam, quota: RoleQuota },
    /// Issue a team (and optional role) `setspawnpt` preference.
    SetSpawn {
        team: BotTeam,
        spawn: SpawnTargetSpec,
        role: Option<BotRoleMask>,
    },
    /// Adjust minimum class quota in [`crate::bots::classes::ClassManager`].
    SetMinClass {
        team: BotTeam,
        class: BotClass,
        min: usize,
    },
    /// Adjust maximum class cap in [`crate::bots::classes::ClassManager`].
    SetMaxClass {
        team: BotTeam,
        class: BotClass,
        max: Option<usize>,
    },
    /// Update `max_in_progress` / `max_in_use` caps on matching goals.
    SetMaxUsers { pattern: String, count: usize },
    /// Restrict matching goals to `classes` for `team`.
    LimitToClass {
        pattern: String,
        team: GoalTeamMask,
        classes: Vec<BotClass>,
    },
    /// Advance or jump the active map stage index.
    SetStage(u32),
}

/// Declarative `.bot.toml` v2 `[[trigger]]` rule matching announcements, events, entity state
/// transitions, or AABB region entry/exit.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerHintRule {
    pub name: String,
    pub matcher: TriggerMatcher,
    pub once: bool,
    pub delay_ms: u32,
    pub actions: Vec<TriggerAction>,
}

/// Declarative `.bot.toml` v2 `[[stage]]` definition bundling stage-entry triggers and actions.
#[derive(Debug, Clone, PartialEq)]
pub struct StageHintRule {
    pub index: u32,
    pub name: String,
    pub enter_on: Option<TriggerMatcher>,
    pub actions: Vec<TriggerAction>,
}

/// Lightweight declarative `.bot.toml` hints augmenting zero-script entity auto-discovery,
/// non-territory `.egw` objective maps, and v2 multi-stage `[[stage]]` / `[[trigger]]` rules.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicBotHints {
    pub spots: Vec<BotHintSpot>,
    pub objectives: ObjectiveMapHints,
    pub stages: Vec<StageHintRule>,
    pub triggers: Vec<TriggerHintRule>,
}

impl ClassicBotHints {
    /// Parse a `.bot.toml` declarative hint document containing optional `[[spot]]`,
    /// `[objectives]`, `[[objective]]`, and v2 `[[stage]]` / `[[trigger]]` blocks.
    ///
    /// Fully backwards-compatible with existing `.bot.toml` v1 files.
    pub fn parse_toml(input: &str) -> Result<Self, String> {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum HintSection {
            None,
            Spot,
            Objectives,
            ObjectiveOverride,
            Trigger,
            Stage,
        }

        #[derive(Default)]
        struct PartialSpot {
            name: Option<String>,
            kind: Option<BotHintSpotKind>,
            team: Option<GoalTeamMask>,
            pos: Option<Vec3>,
            aim: Option<Vec3>,
            class: Option<BotClass>,
            priority: Option<f32>,
            max_users: Option<usize>,
            route_for: Option<String>,
        }

        #[derive(Default)]
        struct PartialObjectiveOverride {
            id: Option<String>,
            priority: Option<f32>,
            is_win_objective: Option<bool>,
            order: Option<usize>,
            perimeter_radius: Option<f32>,
            enabled: Option<bool>,
        }

        #[derive(Default)]
        struct PartialTriggerOrStage {
            name: Option<String>,
            stage_index: Option<u32>,
            once: bool,
            delay_ms: u32,
            on_map_load: bool,
            on_announce: Option<String>,
            on_event: Option<TriggerEventKind>,
            event_target: Option<String>,
            event_team: Option<BotTeam>,
            on_entity_state: Option<(String, TriggerEntityState)>,
            entity_name: Option<String>,
            entity_state: Option<TriggerEntityState>,
            region_mins: Option<Vec3>,
            region_maxs: Option<Vec3>,
            region_exit: bool,
            region_team: Option<GoalTeamMask>,
            region_entity: Option<String>,
            on_stage: Option<u32>,
            nav_gate_mins: Option<Vec3>,
            nav_gate_maxs: Option<Vec3>,
            nav_gate_state: Option<DynamicGateKind>,
            actions: Vec<TriggerAction>,
        }

        impl PartialTriggerOrStage {
            fn push_action(&mut self, action: TriggerAction) {
                if self.actions.len() < MAX_ACTIONS_PER_TRIGGER {
                    self.actions.push(action);
                }
            }

            fn finalize_nav_gate_aabb(&mut self, line_no: usize) -> Result<(), String> {
                if let (Some(mins), Some(maxs), Some(gate)) =
                    (self.nav_gate_mins, self.nav_gate_maxs, self.nav_gate_state)
                {
                    if !mins.is_finite() || !maxs.is_finite() {
                        return Err(format!("line {line_no}: non-finite nav_gate AABB"));
                    }
                    let lo = mins.min(maxs);
                    let hi = mins.max(maxs);
                    self.push_action(TriggerAction::SetNavGate {
                        target: NavGateTargetSpec::ByAabb { mins: lo, maxs: hi },
                        gate,
                    });
                }
                Ok(())
            }

            fn build_matcher(&self, line_no: usize) -> Result<Option<TriggerMatcher>, String> {
                if self.on_map_load {
                    return Ok(Some(TriggerMatcher::OnMapLoad));
                }
                if let Some(ref pat) = self.on_announce {
                    return Ok(Some(TriggerMatcher::Announcement {
                        pattern: pat.clone(),
                    }));
                }
                if let Some(kind) = self.on_event {
                    return Ok(Some(TriggerMatcher::Event {
                        kind,
                        target_pattern: self.event_target.clone(),
                        team: self.event_team,
                    }));
                }
                if let Some((ref entity, state)) = self.on_entity_state {
                    return Ok(Some(TriggerMatcher::EntityState {
                        entity: entity.clone(),
                        state,
                    }));
                }
                if let (Some(entity), Some(state)) = (&self.entity_name, self.entity_state) {
                    return Ok(Some(TriggerMatcher::EntityState {
                        entity: entity.clone(),
                        state,
                    }));
                }
                if let (Some(mins), Some(maxs)) = (self.region_mins, self.region_maxs) {
                    if !mins.is_finite() || !maxs.is_finite() {
                        return Err(format!("line {line_no}: non-finite region AABB"));
                    }
                    let lo = mins.min(maxs);
                    let hi = mins.max(maxs);
                    let team = self.region_team.unwrap_or(GoalTeamMask::Both);
                    let entity_pattern = self.region_entity.clone();
                    return Ok(Some(if self.region_exit {
                        TriggerMatcher::RegionExit {
                            mins: lo,
                            maxs: hi,
                            team,
                            entity_pattern,
                        }
                    } else {
                        TriggerMatcher::RegionEnter {
                            mins: lo,
                            maxs: hi,
                            team,
                            entity_pattern,
                        }
                    }));
                }
                if let Some(stage) = self.on_stage {
                    return Ok(Some(TriggerMatcher::StageEntered(stage)));
                }
                Ok(None)
            }
        }

        fn flush_spot(
            current: &mut Option<PartialSpot>,
            out: &mut Vec<BotHintSpot>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(p) = current.take() else {
                return Ok(());
            };
            if out.len() >= MAX_HINT_SPOTS {
                return Ok(());
            }
            let kind = p
                .kind
                .ok_or_else(|| format!("line {line_no}: [[spot]] missing 'kind'"))?;
            let pos = p
                .pos
                .ok_or_else(|| format!("line {line_no}: [[spot]] missing 'pos'"))?;
            if !pos.is_finite() {
                return Err(format!("line {line_no}: [[spot]] has non-finite 'pos'"));
            }
            let name = p
                .name
                .unwrap_or_else(|| format!("hint_spot_{}", out.len() + 1));
            let team = p.team.unwrap_or(GoalTeamMask::Both);
            let priority = p.priority.unwrap_or(0.55).clamp(0.1, 1.5);
            let max_users = p.max_users.unwrap_or(1).clamp(1, 8);
            let aim_dir = p.aim.filter(|v| v.is_finite() && v.length_squared() > 1e-6);
            out.push(BotHintSpot {
                name,
                kind,
                team,
                pos,
                aim_dir: aim_dir.map(|v| v.normalize()),
                preferred_class: p.class,
                priority,
                max_users,
                route_for: p.route_for,
            });
            Ok(())
        }

        fn flush_objective(
            current: &mut Option<PartialObjectiveOverride>,
            out: &mut Vec<ObjectiveHintOverride>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(p) = current.take() else {
                return Ok(());
            };
            if out.len() >= MAX_OBJECTIVE_OVERRIDES {
                return Ok(());
            }
            let id =
                p.id.map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .ok_or_else(|| format!("line {line_no}: [[objective]] missing valid 'id'"))?;
            out.push(ObjectiveHintOverride {
                id,
                priority: p.priority.map(|v| v.clamp(0.1, 5.0)),
                is_win_objective: p.is_win_objective,
                order: p.order,
                perimeter_radius: p.perimeter_radius.map(|v| v.clamp(96.0, 2_048.0)),
                enabled: p.enabled,
            });
            Ok(())
        }

        fn flush_trigger(
            current: &mut Option<PartialTriggerOrStage>,
            out: &mut Vec<TriggerHintRule>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(mut p) = current.take() else {
                return Ok(());
            };
            if out.len() >= MAX_HINT_TRIGGERS {
                return Ok(());
            }
            p.finalize_nav_gate_aabb(line_no)?;
            let matcher = p.build_matcher(line_no)?.ok_or_else(|| {
                format!(
                    "line {line_no}: [[trigger]] missing condition \
                     (on_announce / on_event / on_entity_state / on_region_mins / on_map_load)"
                )
            })?;
            let name = p
                .name
                .unwrap_or_else(|| format!("trigger_{}", out.len() + 1));
            out.push(TriggerHintRule {
                name,
                matcher,
                once: p.once,
                delay_ms: p.delay_ms,
                actions: p.actions,
            });
            Ok(())
        }

        fn flush_stage(
            current: &mut Option<PartialTriggerOrStage>,
            out: &mut Vec<StageHintRule>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(mut p) = current.take() else {
                return Ok(());
            };
            if out.len() >= MAX_HINT_STAGES {
                return Ok(());
            }
            p.finalize_nav_gate_aabb(line_no)?;
            let index = p.stage_index.unwrap_or(out.len() as u32);
            let enter_on = p.build_matcher(line_no)?;
            let name = p.name.unwrap_or_else(|| format!("stage_{index}"));
            out.push(StageHintRule {
                index,
                name,
                enter_on,
                actions: p.actions,
            });
            Ok(())
        }

        fn parse_trigger_or_stage_kv(
            target: &mut PartialTriggerOrStage,
            key: &str,
            val: &str,
            line_no: usize,
        ) -> Result<(), String> {
            match key {
                "name" => target.name = Some(parse_toml_string(val, line_no)?),
                "index" => {
                    let idx = val
                        .parse::<u32>()
                        .map_err(|_| format!("line {line_no}: invalid stage index '{val}'"))?;
                    target.stage_index = Some(idx);
                }
                "once" => target.once = parse_toml_bool(val, line_no)?,
                "delay_ms" => {
                    target.delay_ms = val
                        .parse::<u32>()
                        .map_err(|_| format!("line {line_no}: invalid delay_ms '{val}'"))?;
                }
                "on_map_load" => target.on_map_load = parse_toml_bool(val, line_no)?,
                "on_announce" | "enter_on_announce" => {
                    target.on_announce = Some(parse_toml_string(val, line_no)?);
                }
                "on_event" | "enter_on_event" => {
                    let raw = parse_toml_string(val, line_no)?;
                    if let Some((ev_part, target_part)) = raw.split_once(':') {
                        let kind = TriggerEventKind::parse(ev_part).ok_or_else(|| {
                            format!("line {line_no}: invalid trigger event '{ev_part}'")
                        })?;
                        target.on_event = Some(kind);
                        let clean = target_part.trim();
                        if !clean.is_empty() {
                            target.event_target = Some(clean.to_owned());
                        }
                    } else {
                        let kind = TriggerEventKind::parse(&raw).ok_or_else(|| {
                            format!("line {line_no}: invalid trigger event '{raw}'")
                        })?;
                        target.on_event = Some(kind);
                    }
                }
                "target" | "event_target" => {
                    target.event_target = Some(parse_toml_string(val, line_no)?);
                }
                "event_team" => {
                    let s = parse_toml_string(val, line_no)?;
                    let team = BotTeam::parse(&s)
                        .ok_or_else(|| format!("line {line_no}: invalid event_team '{s}'"))?;
                    target.event_team = Some(team);
                }
                "on_entity_state" | "enter_on_entity_state" => {
                    let raw = parse_toml_string(val, line_no)?;
                    let Some((ent, st)) = raw.split_once(':') else {
                        return Err(format!(
                            "line {line_no}: expected 'entity:state' in on_entity_state"
                        ));
                    };
                    let state = TriggerEntityState::parse(st)
                        .ok_or_else(|| format!("line {line_no}: invalid entity state '{st}'"))?;
                    target.on_entity_state = Some((ent.trim().to_owned(), state));
                }
                "entity" => target.entity_name = Some(parse_toml_string(val, line_no)?),
                "state" => {
                    let s = parse_toml_string(val, line_no)?;
                    target.entity_state = Some(
                        TriggerEntityState::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid state '{s}'"))?,
                    );
                }
                "on_region_mins" | "region_mins" => {
                    target.region_mins = Some(parse_toml_vec3(val, line_no)?);
                }
                "on_region_maxs" | "region_maxs" => {
                    target.region_maxs = Some(parse_toml_vec3(val, line_no)?);
                }
                "region_exit" => target.region_exit = parse_toml_bool(val, line_no)?,
                "region_team" => {
                    let s = parse_toml_string(val, line_no)?;
                    target.region_team = Some(
                        GoalTeamMask::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid region_team '{s}'"))?,
                    );
                }
                "region_entity" => {
                    target.region_entity = Some(parse_toml_string(val, line_no)?);
                }
                "on_stage" => {
                    let s = val
                        .parse::<u32>()
                        .map_err(|_| format!("line {line_no}: invalid on_stage '{val}'"))?;
                    target.on_stage = Some(s);
                }
                "set_stage" => {
                    let s = val
                        .parse::<u32>()
                        .map_err(|_| format!("line {line_no}: invalid set_stage '{val}'"))?;
                    target.push_action(TriggerAction::SetStage(s));
                }
                "enable_goals" | "disable_goals" => {
                    let available = key == "enable_goals";
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let (team, pattern) = parse_team_prefixed_pattern(&item);
                        target.push_action(TriggerAction::SetGoalAvailable {
                            team,
                            available,
                            pattern,
                        });
                    }
                }
                "enable_axis" | "disable_axis" | "enable_allies" | "disable_allies" => {
                    let available = key.starts_with("enable_");
                    let team = if key.ends_with("axis") {
                        GoalTeamMask::AxisOnly
                    } else {
                        GoalTeamMask::AlliesOnly
                    };
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for pattern in items {
                        target.push_action(TriggerAction::SetGoalAvailable {
                            team,
                            available,
                            pattern,
                        });
                    }
                }
                "set_priority" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let action = parse_priority_action(&item, line_no)?;
                        target.push_action(action);
                    }
                }
                "enable_routes" | "disable_routes" => {
                    let enabled = key == "enable_routes";
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        128,
                    )?;
                    for route_node in items {
                        target.push_action(TriggerAction::SetRouteNodeEnabled {
                            route_node,
                            enabled,
                        });
                    }
                }
                "set_route_weight" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let action = parse_route_weight_action(&item, line_no)?;
                        target.push_action(action);
                    }
                }
                "nav_gate" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let action = parse_named_nav_gate_action(&item, line_no)?;
                        target.push_action(action);
                    }
                }
                "open_nav_gate" => {
                    let name = parse_toml_string(val, line_no)?;
                    target.push_action(TriggerAction::SetNavGate {
                        target: NavGateTargetSpec::ByName(name),
                        gate: DynamicGateKind::Locked { open: true },
                    });
                }
                "close_nav_gate" => {
                    let name = parse_toml_string(val, line_no)?;
                    target.push_action(TriggerAction::SetNavGate {
                        target: NavGateTargetSpec::ByName(name),
                        gate: DynamicGateKind::Locked { open: false },
                    });
                }
                "nav_gate_mins" => target.nav_gate_mins = Some(parse_toml_vec3(val, line_no)?),
                "nav_gate_maxs" => target.nav_gate_maxs = Some(parse_toml_vec3(val, line_no)?),
                "nav_gate_state" => {
                    let s = parse_toml_string(val, line_no)?;
                    target.nav_gate_state = Some(parse_nav_gate_kind(&s, line_no)?);
                }
                "set_goal_role" | "clear_goal_role" => {
                    let is_set = key == "set_goal_role";
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let (pattern, role) = parse_goal_role_spec(&item, line_no)?;
                        if is_set {
                            target.push_action(TriggerAction::SetGoalRole { pattern, role });
                        } else {
                            target.push_action(TriggerAction::ClearGoalRole { pattern, role });
                        }
                    }
                }
                "set_role_quota" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let (team, quota) = parse_role_quota_spec(&item, line_no)?;
                        target.push_action(TriggerAction::SetRoleQuota { team, quota });
                    }
                }
                "axis_spawn" | "allies_spawn" => {
                    let team = if key == "axis_spawn" {
                        BotTeam::Axis
                    } else {
                        BotTeam::Allies
                    };
                    let raw = parse_toml_string(val, line_no)?;
                    let spawn = SpawnTargetSpec::parse(&raw)
                        .ok_or_else(|| format!("line {line_no}: empty {key}"))?;
                    target.push_action(TriggerAction::SetSpawn {
                        team,
                        spawn,
                        role: None,
                    });
                }
                "set_spawn" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        128,
                    )?;
                    for item in items {
                        let action = parse_set_spawn_action(&item, line_no)?;
                        target.push_action(action);
                    }
                }
                "min_class" | "max_class" => {
                    let is_min = key == "min_class";
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        128,
                    )?;
                    for item in items {
                        let action = parse_class_quota_action(&item, is_min, line_no)?;
                        target.push_action(action);
                    }
                }
                "set_max_users" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        128,
                    )?;
                    for item in items {
                        let Some((pat, cnt_str)) = item.split_once('=') else {
                            return Err(format!(
                                "line {line_no}: expected 'pattern=count' in set_max_users"
                            ));
                        };
                        let count = cnt_str.trim().parse::<usize>().map_err(|_| {
                            format!("line {line_no}: invalid max_users '{cnt_str}'")
                        })?;
                        target.push_action(TriggerAction::SetMaxUsers {
                            pattern: pat.trim().to_owned(),
                            count,
                        });
                    }
                }
                "limit_class" => {
                    let items = parse_toml_string_array_bounded(
                        val,
                        line_no,
                        MAX_ACTIONS_PER_TRIGGER,
                        160,
                    )?;
                    for item in items {
                        let action = parse_limit_class_action(&item, line_no)?;
                        target.push_action(action);
                    }
                }
                _ => {}
            }
            Ok(())
        }

        let mut spots = Vec::new();
        let mut objectives = ObjectiveMapHints::default();
        let mut stages = Vec::new();
        let mut triggers = Vec::new();
        let mut current_spot: Option<PartialSpot> = None;
        let mut current_obj: Option<PartialObjectiveOverride> = None;
        let mut current_trigger: Option<PartialTriggerOrStage> = None;
        let mut current_stage: Option<PartialTriggerOrStage> = None;
        let mut section = HintSection::None;

        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("[[") && line.ends_with("]]") {
                flush_spot(&mut current_spot, &mut spots, line_no)?;
                flush_objective(&mut current_obj, &mut objectives.overrides, line_no)?;
                flush_trigger(&mut current_trigger, &mut triggers, line_no)?;
                flush_stage(&mut current_stage, &mut stages, line_no)?;
                let name = line[2..line.len() - 2].trim().to_ascii_lowercase();
                match name.as_str() {
                    "spot" => {
                        current_spot = Some(PartialSpot::default());
                        section = HintSection::Spot;
                    }
                    "objective" => {
                        current_obj = Some(PartialObjectiveOverride::default());
                        section = HintSection::ObjectiveOverride;
                    }
                    "trigger" => {
                        current_trigger = Some(PartialTriggerOrStage::default());
                        section = HintSection::Trigger;
                    }
                    "stage" => {
                        current_stage = Some(PartialTriggerOrStage::default());
                        section = HintSection::Stage;
                    }
                    _ => section = HintSection::None,
                }
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                flush_spot(&mut current_spot, &mut spots, line_no)?;
                flush_objective(&mut current_obj, &mut objectives.overrides, line_no)?;
                flush_trigger(&mut current_trigger, &mut triggers, line_no)?;
                flush_stage(&mut current_stage, &mut stages, line_no)?;
                let name = line[1..line.len() - 1].trim().to_ascii_lowercase();
                section = if name == "objectives" {
                    HintSection::Objectives
                } else {
                    HintSection::None
                };
                continue;
            }
            if section == HintSection::None {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                return Err(format!("line {line_no}: expected 'key = value'"));
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            match section {
                HintSection::Spot => {
                    let Some(spot) = current_spot.as_mut() else {
                        continue;
                    };
                    match key.as_str() {
                        "route_for" => spot.route_for = Some(parse_toml_string(val, line_no)?),
                        "name" => spot.name = Some(parse_toml_string(val, line_no)?),
                        "kind" => {
                            let s = parse_toml_string(val, line_no)?;
                            let kind = BotHintSpotKind::parse(&s).ok_or_else(|| {
                                format!("line {line_no}: invalid spot kind '{s}'")
                            })?;
                            spot.kind = Some(kind);
                        }
                        "team" => {
                            let s = parse_toml_string(val, line_no)?;
                            let team = GoalTeamMask::parse(&s)
                                .ok_or_else(|| format!("line {line_no}: invalid team '{s}'"))?;
                            spot.team = Some(team);
                        }
                        "class" => {
                            let s = parse_toml_string(val, line_no)?;
                            let class = BotClass::parse(&s)
                                .ok_or_else(|| format!("line {line_no}: invalid class '{s}'"))?;
                            spot.class = Some(class);
                        }
                        "pos" => spot.pos = Some(parse_toml_vec3(val, line_no)?),
                        "aim" => spot.aim = Some(parse_toml_vec3(val, line_no)?),
                        "priority" => {
                            let p = parse_toml_f32(val, line_no, "priority")?;
                            spot.priority = Some(p);
                        }
                        "max_users" => {
                            let u = val
                                .parse::<usize>()
                                .map_err(|_| format!("line {line_no}: invalid integer '{val}'"))?;
                            spot.max_users = Some(u);
                        }
                        _ => {}
                    }
                }
                HintSection::Objectives => match key.as_str() {
                    "defending_team" => {
                        let s = parse_toml_string(val, line_no)?;
                        let def = DefendingTeamOverride::parse(&s).ok_or_else(|| {
                            format!("line {line_no}: invalid defending_team '{s}'")
                        })?;
                        objectives.defending_team = Some(def);
                    }
                    "attacking_team" => {
                        let s = parse_toml_string(val, line_no)?;
                        let parsed = DefendingTeamOverride::parse(&s).ok_or_else(|| {
                            format!("line {line_no}: invalid attacking_team '{s}'")
                        })?;
                        let def = match parsed {
                            DefendingTeamOverride::Axis => DefendingTeamOverride::Allies,
                            DefendingTeamOverride::Allies => DefendingTeamOverride::Axis,
                            DefendingTeamOverride::None => DefendingTeamOverride::None,
                        };
                        objectives.defending_team = Some(def);
                    }
                    "win_objectives" => {
                        objectives.win_objectives = Some(parse_toml_string_array_bounded(
                            val,
                            line_no,
                            MAX_HINT_WIN_OBJECTIVES,
                            64,
                        )?);
                    }
                    "offense_ratio" => {
                        let r = parse_toml_f32(val, line_no, "offense_ratio")?;
                        objectives.offense_ratio = Some(r.clamp(0.2, 1.0));
                    }
                    "defense_ratio" => {
                        let r = parse_toml_f32(val, line_no, "defense_ratio")?;
                        objectives.defense_ratio = Some(r.clamp(0.2, 1.0));
                    }
                    _ => {}
                },
                HintSection::ObjectiveOverride => {
                    let Some(ov) = current_obj.as_mut() else {
                        continue;
                    };
                    match key.as_str() {
                        "id" => ov.id = Some(parse_toml_string(val, line_no)?),
                        "priority" => {
                            ov.priority = Some(parse_toml_f32(val, line_no, "priority")?);
                        }
                        "win" | "is_win" | "win_objective" => {
                            ov.is_win_objective = Some(parse_toml_bool(val, line_no)?);
                        }
                        "order" => {
                            let o = val
                                .parse::<usize>()
                                .map_err(|_| format!("line {line_no}: invalid integer '{val}'"))?;
                            ov.order = Some(o);
                        }
                        "perimeter_radius" => {
                            ov.perimeter_radius =
                                Some(parse_toml_f32(val, line_no, "perimeter_radius")?);
                        }
                        "enabled" => {
                            ov.enabled = Some(parse_toml_bool(val, line_no)?);
                        }
                        _ => {}
                    }
                }
                HintSection::Trigger => {
                    if let Some(tr) = current_trigger.as_mut() {
                        parse_trigger_or_stage_kv(tr, &key, val, line_no)?;
                    }
                }
                HintSection::Stage => {
                    if let Some(st) = current_stage.as_mut() {
                        parse_trigger_or_stage_kv(st, &key, val, line_no)?;
                    }
                }
                HintSection::None => {}
            }
        }
        let end_line = input.lines().count();
        flush_spot(&mut current_spot, &mut spots, end_line)?;
        flush_objective(&mut current_obj, &mut objectives.overrides, end_line)?;
        flush_trigger(&mut current_trigger, &mut triggers, end_line)?;
        flush_stage(&mut current_stage, &mut stages, end_line)?;
        Ok(Self {
            spots,
            objectives,
            stages,
            triggers,
        })
    }
}

impl ClassicMapGoals {
    /// Augment auto-discovered BSP goals with optional `.bot.toml` declarative hints without
    /// modifying or breaking existing auto-discovered goals.
    pub fn apply_hints(&mut self, hints: &ClassicBotHints) {
        for (idx, spot) in hints.spots.iter().enumerate() {
            let id = blackboard_goal_id(&format!("hint:{idx}:{}", spot.name));
            self.roam_anchors.push(spot.pos);
            if let Some(pattern) = spot.route_for.as_deref() {
                use super::routes::{RouteBranch, RouteNode};
                if self.routes.add_node(RouteNode::new(&spot.name, spot.pos)) {
                    self.routes
                        .add_goal_branch(pattern, RouteBranch::new(&spot.name, 1.0));
                    self.routes
                        .add_goal_branch(pattern, RouteBranch::direct(1.0));
                }
            }
            self.goals.push(ClassicGoal {
                id,
                name: spot.name.clone(),
                entity_index: None,
                pos: spot.pos,
                base_priority: spot.priority,
                slot_caps: GoalSlotCaps::new(spot.max_users, spot.max_users),
                active: true,
                kind: ClassicGoalKind::TacticalSpot {
                    kind: spot.kind,
                    team_mask: spot.team,
                    aim_dir: spot.aim_dir,
                    preferred_class: spot.preferred_class,
                },
                props: GoalProperties::default(),
            });
        }
    }
}

fn parse_team_prefixed_pattern(raw: &str) -> (GoalTeamMask, String) {
    if let Some((prefix, rest)) = raw.split_once(':')
        && let Some(mask) = GoalTeamMask::parse(prefix)
    {
        return (mask, rest.trim().to_owned());
    }
    (GoalTeamMask::Both, raw.trim().to_owned())
}

fn parse_priority_action(raw: &str, line_no: usize) -> Result<TriggerAction, String> {
    let Some((lhs, prio_str)) = raw.rsplit_once('=') else {
        return Err(format!(
            "line {line_no}: expected '[team:][class:]pattern=priority', got '{raw}'"
        ));
    };
    let priority = parse_toml_f32(prio_str.trim(), line_no, "priority")?.clamp(0.0, 2.0);
    let parts: Vec<&str> = lhs.split(':').map(str::trim).collect();
    let (team, class, pattern) = match parts.as_slice() {
        [pat] => (GoalTeamMask::Both, None, (*pat).to_owned()),
        [first, pat] => {
            if let Some(t) = GoalTeamMask::parse(first) {
                (t, None, (*pat).to_owned())
            } else if let Some(c) = BotClass::parse(first) {
                (GoalTeamMask::Both, Some(c), (*pat).to_owned())
            } else {
                (GoalTeamMask::Both, None, lhs.trim().to_owned())
            }
        }
        [first, second, rest @ ..] => {
            let t = GoalTeamMask::parse(first)
                .ok_or_else(|| format!("line {line_no}: invalid team '{first}' in set_priority"))?;
            let c = BotClass::parse(second).ok_or_else(|| {
                format!("line {line_no}: invalid class '{second}' in set_priority")
            })?;
            (t, Some(c), rest.join(":"))
        }
        [] => return Err(format!("line {line_no}: empty set_priority entry")),
    };
    Ok(TriggerAction::SetGoalPriority {
        pattern,
        priority,
        team,
        class,
    })
}

fn parse_route_weight_action(raw: &str, line_no: usize) -> Result<TriggerAction, String> {
    let Some((lhs, weight_str)) = raw.rsplit_once('=') else {
        return Err(format!(
            "line {line_no}: expected 'goal:route_node=weight', got '{raw}'"
        ));
    };
    let Some((goal, route_node)) = lhs.split_once(':') else {
        return Err(format!(
            "line {line_no}: expected 'goal:route_node=weight', got '{raw}'"
        ));
    };
    let weight = parse_toml_f32(weight_str.trim(), line_no, "route weight")?.max(0.0);
    Ok(TriggerAction::SetRouteWeight {
        goal_pattern: goal.trim().to_owned(),
        route_node: route_node.trim().to_owned(),
        weight,
    })
}

fn parse_named_nav_gate_action(raw: &str, line_no: usize) -> Result<TriggerAction, String> {
    let Some((name, state_str)) = raw.split_once(':') else {
        return Err(format!(
            "line {line_no}: expected 'gate_name:state', got '{raw}'"
        ));
    };
    let gate = parse_nav_gate_kind(state_str, line_no)?;
    Ok(TriggerAction::SetNavGate {
        target: NavGateTargetSpec::ByName(name.trim().to_owned()),
        gate,
    })
}

fn parse_nav_gate_kind(raw: &str, line_no: usize) -> Result<DynamicGateKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "open" | "unlocked" => Ok(DynamicGateKind::Locked { open: true }),
        "closed" | "locked" => Ok(DynamicGateKind::Locked { open: false }),
        "bridge_built" | "built" => Ok(DynamicGateKind::ConstructibleBridge { built: true }),
        "bridge_unbuilt" | "unbuilt" => Ok(DynamicGateKind::ConstructibleBridge { built: false }),
        "barricade_destroyed" | "destroyed" => {
            Ok(DynamicGateKind::ExplosiveBarricade { destroyed: true })
        }
        "barricade_intact" | "intact" => {
            Ok(DynamicGateKind::ExplosiveBarricade { destroyed: false })
        }
        "door_axis" | "team_axis" => Ok(DynamicGateKind::TeamDoor {
            owner: BotTeam::Axis,
            allow_disguised_covert: true,
        }),
        "door_allies" | "team_allies" => Ok(DynamicGateKind::TeamDoor {
            owner: BotTeam::Allies,
            allow_disguised_covert: true,
        }),
        other => Err(format!("line {line_no}: invalid nav_gate state '{other}'")),
    }
}

fn parse_goal_role_spec(raw: &str, line_no: usize) -> Result<(String, BotRoleMask), String> {
    let Some((pattern, role_str)) = raw.rsplit_once('=') else {
        return Err(format!(
            "line {line_no}: expected 'pattern=ROLE1|ROLE2', got '{raw}'"
        ));
    };
    let mut mask = BotRoleMask::NONE;
    for tok in role_str.split('|') {
        let parsed = BotRoleMask::parse(tok)
            .ok_or_else(|| format!("line {line_no}: invalid role '{tok}'"))?;
        mask.insert(parsed);
    }
    Ok((pattern.trim().to_owned(), mask))
}

fn parse_role_quota_spec(raw: &str, line_no: usize) -> Result<(BotTeam, RoleQuota), String> {
    // Format: `team:ROLE:ratio[:min=N][:max=M][:class=C]`
    let parts: Vec<&str> = raw.split(':').map(str::trim).collect();
    if parts.len() < 3 {
        return Err(format!(
            "line {line_no}: expected 'team:ROLE:ratio[:min=N][:max=M]', got '{raw}'"
        ));
    }
    let team = BotTeam::parse(parts[0])
        .filter(|t| matches!(t, BotTeam::Axis | BotTeam::Allies))
        .ok_or_else(|| {
            format!(
                "line {line_no}: invalid team '{}' in set_role_quota",
                parts[0]
            )
        })?;
    let role = BotRoleMask::parse(parts[1]).ok_or_else(|| {
        format!(
            "line {line_no}: invalid role '{}' in set_role_quota",
            parts[1]
        )
    })?;
    let ratio = parse_toml_f32(parts[2], line_no, "role ratio")?.max(0.0);
    let mut quota = RoleQuota::new(role, ratio);
    for opt in &parts[3..] {
        let Some((k, v)) = opt.split_once('=') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "min" => {
                let n = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("line {line_no}: invalid role min '{v}'"))?;
                quota = quota.with_min_bots(n);
            }
            "max" => {
                let n = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("line {line_no}: invalid role max '{v}'"))?;
                quota = quota.with_max_bots(n);
            }
            "class" => {
                let c = BotClass::parse(v)
                    .ok_or_else(|| format!("line {line_no}: invalid role class '{v}'"))?;
                quota = quota.with_preferred_class(c);
            }
            "bonus" => {
                let b = parse_toml_f32(v.trim(), line_no, "role priority bonus")?;
                quota = quota.with_priority_bonus(b);
            }
            _ => {}
        }
    }
    Ok((team, quota))
}

fn parse_set_spawn_action(raw: &str, line_no: usize) -> Result<TriggerAction, String> {
    // Format: `team[:ROLE]=spawn_index_or_name`
    let Some((lhs, rhs)) = raw.split_once('=') else {
        return Err(format!(
            "line {line_no}: expected 'team[:ROLE]=spawn', got '{raw}'"
        ));
    };
    let (team_str, role) = if let Some((t, r)) = lhs.split_once(':') {
        let mask = BotRoleMask::parse(r)
            .ok_or_else(|| format!("line {line_no}: invalid role '{r}' in set_spawn"))?;
        (t, Some(mask))
    } else {
        (lhs, None)
    };
    let team = BotTeam::parse(team_str)
        .filter(|t| matches!(t, BotTeam::Axis | BotTeam::Allies))
        .ok_or_else(|| format!("line {line_no}: invalid team '{team_str}' in set_spawn"))?;
    let spawn = SpawnTargetSpec::parse(rhs)
        .ok_or_else(|| format!("line {line_no}: empty spawn target in set_spawn"))?;
    Ok(TriggerAction::SetSpawn { team, spawn, role })
}

fn parse_class_quota_action(
    raw: &str,
    is_min: bool,
    line_no: usize,
) -> Result<TriggerAction, String> {
    // Format: `team:class=count` (`-1` or `none` for unlimited max)
    let Some((lhs, rhs)) = raw.split_once('=') else {
        return Err(format!(
            "line {line_no}: expected 'team:class=count', got '{raw}'"
        ));
    };
    let Some((team_str, class_str)) = lhs.split_once(':') else {
        return Err(format!(
            "line {line_no}: expected 'team:class=count', got '{raw}'"
        ));
    };
    let team = BotTeam::parse(team_str)
        .filter(|t| matches!(t, BotTeam::Axis | BotTeam::Allies))
        .ok_or_else(|| format!("line {line_no}: invalid team '{team_str}'"))?;
    let class = BotClass::parse(class_str)
        .ok_or_else(|| format!("line {line_no}: invalid class '{class_str}'"))?;
    let rhs_trim = rhs.trim();
    if is_min {
        let min = rhs_trim
            .parse::<usize>()
            .map_err(|_| format!("line {line_no}: invalid min_class count '{rhs_trim}'"))?;
        Ok(TriggerAction::SetMinClass { team, class, min })
    } else if rhs_trim == "-1" || rhs_trim.eq_ignore_ascii_case("none") {
        Ok(TriggerAction::SetMaxClass {
            team,
            class,
            max: None,
        })
    } else {
        let cap = rhs_trim
            .parse::<usize>()
            .map_err(|_| format!("line {line_no}: invalid max_class count '{rhs_trim}'"))?;
        Ok(TriggerAction::SetMaxClass {
            team,
            class,
            max: Some(cap),
        })
    }
}

fn parse_limit_class_action(raw: &str, line_no: usize) -> Result<TriggerAction, String> {
    // Format: `pattern=[team:]class1|class2`
    let Some((pattern, rhs)) = raw.split_once('=') else {
        return Err(format!(
            "line {line_no}: expected 'pattern=[team:]class1|class2', got '{raw}'"
        ));
    };
    let (team, class_list_str) = if let Some((t_str, rest)) = rhs.split_once(':') {
        let mask = GoalTeamMask::parse(t_str)
            .ok_or_else(|| format!("line {line_no}: invalid team '{t_str}' in limit_class"))?;
        (mask, rest)
    } else {
        (GoalTeamMask::Both, rhs)
    };
    let mut classes = Vec::new();
    for tok in class_list_str.split('|') {
        let clean = tok.trim();
        if clean.is_empty() {
            continue;
        }
        let c = BotClass::parse(clean)
            .ok_or_else(|| format!("line {line_no}: invalid class '{clean}' in limit_class"))?;
        classes.push(c);
    }
    Ok(TriggerAction::LimitToClass {
        pattern: pattern.trim().to_owned(),
        team,
        classes,
    })
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..i],
            _ => {}
        }
    }
    line
}

fn parse_toml_string(val: &str, line_no: usize) -> Result<String, String> {
    let trimmed = val.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        Ok(trimmed[1..trimmed.len() - 1].to_owned())
    } else {
        Err(format!(
            "line {line_no}: expected quoted string, got '{val}'"
        ))
    }
}

fn parse_toml_f32(val: &str, line_no: usize, field: &str) -> Result<f32, String> {
    let parsed = val
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid float '{val}'"))?;
    if !parsed.is_finite() {
        return Err(format!("line {line_no}: non-finite {field}"));
    }
    Ok(parsed)
}

fn parse_toml_bool(val: &str, line_no: usize) -> Result<bool, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("line {line_no}: expected boolean, got '{val}'")),
    }
}

fn parse_toml_string_array_bounded(
    val: &str,
    line_no: usize,
    max_items: usize,
    max_item_len: usize,
) -> Result<Vec<String>, String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(format!(
            "line {line_no}: expected string array [...], got '{val}'"
        ));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut raw_parts: Vec<&str> = Vec::new();

    for (idx, ch) in inner.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match in_quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escaped = true;
                } else if ch == q {
                    in_quote = None;
                }
            }
            None => match ch {
                '"' | '\'' => in_quote = Some(ch),
                ',' => {
                    raw_parts.push(&inner[start..idx]);
                    start = idx + 1;
                }
                _ => {}
            },
        }
    }
    raw_parts.push(&inner[start..]);

    for raw_item in raw_parts {
        let item = raw_item.trim();
        if item.is_empty() {
            continue;
        }
        let s = parse_toml_string(item, line_no)?;
        let clean = s.trim();
        if !clean.is_empty() && clean.len() <= max_item_len && out.len() < max_items {
            out.push(clean.to_owned());
        }
    }
    Ok(out)
}

fn parse_toml_vec3(val: &str, line_no: usize) -> Result<Vec3, String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(format!(
            "line {line_no}: expected [x, y, z] array, got '{val}'"
        ));
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!("line {line_no}: expected 3 floats in [x, y, z]"));
    }
    let x = parts[0]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid x float"))?;
    let y = parts[1]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid y float"))?;
    let z = parts[2]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid z float"))?;
    Ok(Vec3::new(x, y, z))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_toml_v1_remains_100_percent_backwards_compatible() {
        let v1 = r#"
            [objectives]
            defending_team = "axis"
            win_objectives = ["wall", "north_pak", "south_pak"]
            offense_ratio = 0.85
            defense_ratio = 0.80

            [[objective]]
            id = "wall"
            priority = 1.5
            win = true
            order = 0

            [[spot]]
            name = "tower_snipe"
            kind = "snipe"
            team = "axis"
            class = "covertops"
            pos = [100.0, 200.0, 64.0]
            aim = [1.0, 0.0, 0.0]
            priority = 0.9
            max_users = 1
        "#;
        let parsed = ClassicBotHints::parse_toml(v1).expect("parse v1 .bot.toml");
        assert_eq!(parsed.spots.len(), 1);
        assert_eq!(
            parsed.objectives.defending_team,
            Some(DefendingTeamOverride::Axis)
        );
        assert_eq!(parsed.objectives.overrides.len(), 1);
        assert!(parsed.stages.is_empty());
        assert!(parsed.triggers.is_empty());
    }

    #[test]
    fn bot_toml_v2_parses_stages_and_all_trigger_matchers_and_actions() {
        let v2 = r#"
            [[stage]]
            index = 0
            name = "old_city"
            enable_allies = ["PLANT_Old_City_Wall", "ATTACK_wall_.*"]
            disable_allies = ["PLANT_North_Pak"]
            axis_spawn = "Old City"
            allies_spawn = "2"
            min_class = ["allies:engineer=2"]
            set_role_quota = ["axis:DEFENDER1:0.5:min=1:max=4", "axis:DEFENDER2:0.5:min=1"]

            [[trigger]]
            name = "wall_breached"
            on_announce = "Allies have breached the Old City wall"
            once = true
            delay_ms = 500
            set_stage = 1
            disable_allies = ["PLANT_Old_City_Wall"]
            enable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
            set_priority = ["allies:engineer:PLANT_North_Pak=1.0", "PLANT_South_Pak=0.95"]
            enable_routes = ["ROUTE_old_city_wall"]
            set_route_weight = ["PLANT_South_Pak:ROUTE_old_city_wall=4.0"]
            nav_gate = ["old_city_wall:barricade_destroyed"]
            set_goal_role = ["DEFEND_north_.*=DEFENDER1", "DEFEND_south_.*=DEFENDER2"]
            clear_goal_role = ["DEFEND_wall_.*=DEFENDER1"]
            set_spawn = ["allies=Old City", "axis:DEFENDER1=3"]
            max_class = ["allies:covertops=1"]
            set_max_users = ["PLANT_North_Pak=2"]
            limit_class = ["SNIPE_tower=axis:covertops"]

            [[trigger]]
            name = "tank_past_barrier"
            on_region_mins = [100.0, -200.0, 0.0]
            on_region_maxs = [400.0, 200.0, 128.0]
            region_entity = "tank"
            once = true
            nav_gate_mins = [300.0, -64.0, 0.0]
            nav_gate_maxs = [364.0, 64.0, 128.0]
            nav_gate_state = "open"
            enable_goals = ["allies:PLANT_Tank_Barrier_2"]

            [[trigger]]
            name = "bank_doors_blown"
            on_entity_state = "bank_doors:destroyed"
            enable_allies = ["FLAG_gold_crate"]
        "#;

        let parsed = ClassicBotHints::parse_toml(v2).expect("parse v2 .bot.toml");
        assert_eq!(parsed.stages.len(), 1);
        assert_eq!(parsed.stages[0].index, 0);
        assert_eq!(parsed.stages[0].name, "old_city");
        assert!(parsed.stages[0].actions.iter().any(|a| matches!(
            a,
            TriggerAction::SetSpawn {
                team: BotTeam::Allies,
                spawn: SpawnTargetSpec::Index(2),
                role: None,
            }
        )));

        assert_eq!(parsed.triggers.len(), 3);
        let wall = &parsed.triggers[0];
        assert_eq!(wall.name, "wall_breached");
        assert!(wall.once);
        assert_eq!(wall.delay_ms, 500);
        assert_eq!(
            wall.matcher,
            TriggerMatcher::Announcement {
                pattern: "Allies have breached the Old City wall".to_owned(),
            }
        );
        assert!(wall.actions.contains(&TriggerAction::SetStage(1)));
        assert!(wall.actions.contains(&TriggerAction::SetRouteWeight {
            goal_pattern: "PLANT_South_Pak".to_owned(),
            route_node: "ROUTE_old_city_wall".to_owned(),
            weight: 4.0,
        }));
        assert!(wall.actions.contains(&TriggerAction::SetNavGate {
            target: NavGateTargetSpec::ByName("old_city_wall".to_owned()),
            gate: DynamicGateKind::ExplosiveBarricade { destroyed: true },
        }));
        assert!(wall.actions.contains(&TriggerAction::SetMaxClass {
            team: BotTeam::Allies,
            class: BotClass::CovertOps,
            max: Some(1),
        }));

        assert!(matches!(
            parsed.triggers[1].matcher,
            TriggerMatcher::RegionEnter {
                entity_pattern: Some(ref e),
                ..
            } if e == "tank"
        ));
        assert!(parsed.triggers[1].actions.iter().any(|a| matches!(
            a,
            TriggerAction::SetNavGate {
                target: NavGateTargetSpec::ByAabb { .. },
                gate: DynamicGateKind::Locked { open: true },
            }
        )));
        assert_eq!(
            parsed.triggers[2].matcher,
            TriggerMatcher::EntityState {
                entity: "bank_doors".to_owned(),
                state: TriggerEntityState::Destroyed,
            }
        );
    }
}
