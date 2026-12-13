use glam::Vec3;

use super::roles::{BotRoleMask, RoleQuota};
use super::routes::{RouteBranch, RouteNode};
use super::types::{
    BotHintSpotKind, ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalProperties, GoalTeamMask,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::{BotTeam, DynamicGateKind};
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

mod action_parse;
mod parser;
mod toml_prim;

#[cfg(test)]
mod tests;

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

impl ClassicMapGoals {
    /// Augment auto-discovered BSP goals with optional `.bot.toml` declarative hints without
    /// modifying or breaking existing auto-discovered goals.
    pub fn apply_hints(&mut self, hints: &ClassicBotHints) {
        for (idx, spot) in hints.spots.iter().enumerate() {
            let id = blackboard_goal_id(&format!("hint:{idx}:{}", spot.name));
            self.roam_anchors.push(spot.pos);
            if let Some(pattern) = spot.route_for.as_deref()
                && self.routes.add_node(RouteNode::new(&spot.name, spot.pos))
            {
                self.routes
                    .add_goal_branch(pattern, RouteBranch::new(&spot.name, 1.0));
                self.routes
                    .add_goal_branch(pattern, RouteBranch::direct(1.0));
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
